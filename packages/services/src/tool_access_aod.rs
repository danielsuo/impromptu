//! Dynamic Access-on-Demand (`request_tool_access`), runtime `ToolGrant` evaluation,
//! and `Inbox` fallback/resolution.

use super::{
    allocate_grant_id_candidate, ensure_tool_grant_table, grant_tool_access,
    list_active_tool_grants, tool_node_id, GrantToolAccessReq, PreflightRefusalCode,
    PreflightVerdict, ToolAccessPolicy, ToolGrant, ToolGrantEffect, MAX_GRANT_ALLOC_ATTEMPTS,
    TIER3_OWNER_ONLY_TAG, TOOL_GRANTS_TABLE,
};
use crate::elevations::{
    eval_rbac_runtime_allow_at, sql_text, tenancy_has_human_admin,
    tenancy_has_human_member_or_above, tenancy_has_human_owner_or_admin, RuntimeAllowEval,
    DEFAULT_ELEVATION_TTL_MS, MAX_ELEVATION_TTL_MS,
};
use crate::rbac::TenancyMode;
use crate::inbox::{
    create_inbox_node_and_emit, event_targets_inbox, wait_for_inbox_resolution_with_policy,
    InboxCreateSpec, InboxItemKind, InboxItemStatus, InboxNode, InboxTimeoutPolicy, InboxWaitOpts,
    InboxWaitOutcome, InboxWaitPolicy, InboxWaitResult, INBOX_EVENTS_PAGE_LIMIT,
    INBOX_KIND_TOOL_ACCESS_REQUEST, INBOX_NODE_KIND, TOOL_ACCESS_REQUESTED_EVENT,
    TOOL_ACCESS_RESOLVED_EVENT,
};
use crate::input::{run_get_input, GetInput, InputRequest, InputResponse, NO_TTY};
use crate::input_bridge::DEFAULT_INPUT_TIMEOUT_MS;
use crate::policy::{
    anti_circumvention_hard_denial, any_rule_denies_access, extract_shell_command_hosts,
    is_effectively_tainted, net_deny_matches_target, net_grant_covers_target,
    normalize_net_grant_target, scrub_url_userinfo, ContextPolicyExt, ResourceAction,
    ResourceScopeRule, ResourceTarget, RuntimeAllowFn, RuntimeGrantQuery, ToolResourceAccess,
};
use crate::services::{resolve_turn_store, ResolvedTurnStore};
use impromptu_core::{annotate_contract, lock_or_recover, Context, Func, Output};
use impromptu_core::state::{
    canonical_caller_principal, effective_controller_backend, effective_controller_state,
    human_caller, is_agent_principal, is_effective_multi_user_backend, is_human_principal,
    is_multi_user_backend, is_multi_user_state, redact_uri_passwords_in_text, validate_id,
    validate_non_empty, Caller, CommitError, CommitOp, Node, NodeQuery, Precondition, SqlVal,
    StoreAccessKind, StoreBackend, StoreBackendExt, StoreEvent, VersionedRow,
    DEFAULT_HUMAN_PRINCIPAL, DEFAULT_STORE_ALIAS,
};
use impromptu_core::agent::model::{light_turn_snapshot, read_turn_state, register_turn_tool};
use impromptu_core::agent::ToolCall;
use impromptu_core::tool::{scope_tool_auth_context, DoorClass, FuncToolExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub const DEFAULT_AOD_TTL_SECS: u64 = (DEFAULT_ELEVATION_TTL_MS / 1000) as u64;
pub const MAX_NET_GRANT_TTL_SECS: u64 = (MAX_ELEVATION_TTL_MS / 1000) as u64;
pub const NET_ALLOW_ONCE_TTL_MS: i64 = DEFAULT_INPUT_TIMEOUT_MS as i64;
pub const DEFAULT_ALLOW_ONCE_TTL_MS: i64 = 60_000;
pub const MAX_AOD_COMMAND_CHARS: usize = 512;

const AOD_INBOX_ID_PREFIX: &str = "inbox_aod";
const AOD_NET_OBSERVER_FUNC: &str = "request_tool_access.net_observer";
const AOD_CHOICES: &[&str] = &["allow_once", "allow_session", "amend", "deny"];
const GRANT_KIND_ONCE: &str = "once";
const GRANT_KIND_SESSION: &str = "session";
const HUMAN_DENIED_REASON: &str = "human denied request_tool_access";
const MAX_TRACKED_SHELL_CALLS: usize = 256;
const MAX_TRACKED_SHELL_HOSTS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AoDDecision {
    AllowOnce,
    AllowSession,
    Amend,
    Deny,
}

impl AoDDecision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::AllowSession => "allow_session",
            Self::Amend => "amend",
            Self::Deny => "deny",
        }
    }

    pub const fn grant_kind(self) -> Option<&'static str> {
        match self {
            Self::AllowOnce => Some(GRANT_KIND_ONCE),
            Self::AllowSession | Self::Amend => Some(GRANT_KIND_SESSION),
            Self::Deny => None,
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow_once" | "once" | "1" => Ok(Self::AllowOnce),
            "allow_session" | "allow" | "session" | "yes" | "y" | "2" => Ok(Self::AllowSession),
            "amend" | "3" => Ok(Self::Amend),
            "deny" | "no" | "n" | "4" => Ok(Self::Deny),
            other => Err(format!(
                "invalid AoD decision '{other}' (expected allow_once|allow_session|amend|deny)"
            )),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionGrant {
    pub principal: String,
    pub scope: String,
    pub target: Option<String>,
    pub one_shot: bool,
    pub consumed: bool,
    pub grant_id: Option<String>,
    pub store_alias: Option<String>,
}

fn session_grant_matches_alias(g: &SessionGrant, alias: &str) -> bool {
    g.store_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_STORE_ALIAS)
        == alias
}

pub type SessionGrantCache = Arc<Mutex<Vec<SessionGrant>>>;

pub fn new_session_grant_cache() -> SessionGrantCache {
    Arc::new(Mutex::new(Vec::new()))
}

#[derive(Debug, Clone)]
struct PendingShellCall {
    started_ms: i64,
    hosts: BTreeSet<String>,
}

/// Tracks completed shell calls referencing network hosts so Store-persisted `one_shot` `net:`
/// grants (which remain `revoked = false` until TTL expiry because `tool_grants` is human-only
/// write) are treated as spent-for-preflight once a matching shell call started at or after
/// `grant.created_at` completes. Never widens privilege.
#[derive(Debug, Default)]
pub(crate) struct NetOneShotTracker {
    pending: BTreeMap<String, PendingShellCall>,
    last_shell_started_ms: BTreeMap<String, BTreeMap<String, i64>>,
}

impl NetOneShotTracker {
    fn record_call_start(&mut self, key: String, started_ms: i64, hosts: BTreeSet<String>) {
        if hosts.is_empty() {
            return;
        }
        if self.pending.len() >= MAX_TRACKED_SHELL_CALLS && !self.pending.contains_key(&key) {
            if let Some(oldest) = self
                .pending
                .iter()
                .min_by_key(|(_, v)| v.started_ms)
                .map(|(k, _)| k.clone())
            {
                self.pending.remove(&oldest);
            }
        }
        self.pending.insert(key, PendingShellCall { started_ms, hosts });
    }

    fn commit_hosts(&mut self, alias: &str, started_ms: i64, hosts: BTreeSet<String>) {
        super::commit_tracked_shell_hosts(
            &mut self.last_shell_started_ms,
            alias,
            started_ms,
            hosts,
            MAX_TRACKED_SHELL_HOSTS,
        );
    }

    fn record_call_done(
        &mut self,
        alias: &str,
        key: &str,
        fallback_started_ms: i64,
        fallback_cmd: Option<&str>,
    ) {
        if let Some(pending) = self.pending.remove(key) {
            self.commit_hosts(alias, pending.started_ms, pending.hosts);
            return;
        }
        if let Some(cmd) = fallback_cmd {
            let hosts = extract_shell_command_hosts(cmd);
            if !hosts.is_empty() {
                self.commit_hosts(alias, fallback_started_ms, hosts);
            }
        }
    }

    fn is_one_shot_spent(&self, alias: &str, grant_pattern: &str, created_at: i64) -> bool {
        self.last_shell_started_ms.get(alias).is_some_and(|hosts| {
            hosts.iter().any(|(host, &started_ms)| {
                created_at <= started_ms && net_grant_covers_target(grant_pattern, host)
            })
        })
    }
}

fn is_shell_tool_name(name: &str) -> bool {
    matches!(name, "run_shell_command" | "shell" | "bash")
}

fn shell_event_tool_name<'a>(kind: &str, payload: &'a Value) -> Option<&'a str> {
    let raw = match kind {
        "tool.call" => payload.get("name"),
        "tool.done" => payload
            .get("call")
            .unwrap_or(payload)
            .get("name")
            .or_else(|| payload.get("name")),
        _ => None,
    };
    raw.and_then(Value::as_str).map(str::trim).filter(|n| is_shell_tool_name(n))
}

fn shell_call_key(id: Option<&str>, name: &str, cmd: Option<&str>) -> Option<String> {
    if let Some(clean_id) = id.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(clean_id.to_string());
    }
    cmd.map(|c| format!("__anon__:{name}:{c}"))
}

fn shell_cmd_from_args(args: Option<&Value>) -> Option<&str> {
    args.and_then(|a| a.get("command").or_else(|| a.get("cmd")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn observe_shell_event(
    tracker: &Mutex<NetOneShotTracker>,
    store: &dyn StoreBackend,
    alias: &str,
    kind: &str,
    payload: &Value,
) {
    let Some(name) = shell_event_tool_name(kind, payload) else {
        return;
    };
    match kind {
        "tool.call" => {
            let Some(cmd) = shell_cmd_from_args(payload.get("args")) else {
                return;
            };
            let Some(key) = shell_call_key(payload.get("id").and_then(Value::as_str), name, Some(cmd))
            else {
                return;
            };
            let hosts = extract_shell_command_hosts(cmd);
            if hosts.is_empty() {
                return;
            }
            let started_ms = store.now_ms();
            lock_or_recover(tracker).record_call_start(format!("{alias}\0{key}"), started_ms, hosts);
        }
        "tool.done" => {
            let call_obj = payload.get("call").unwrap_or(payload);
            let cmd = shell_cmd_from_args(call_obj.get("args"));
            let id = call_obj
                .get("id")
                .or_else(|| payload.get("id"))
                .or_else(|| payload.get("result").and_then(|r| r.get("id")))
                .and_then(Value::as_str);
            let Some(key) = shell_call_key(id, name, cmd) else {
                return;
            };
            let elapsed_ms = payload
                .get("ms")
                .and_then(Value::as_u64)
                .and_then(|ms| i64::try_from(ms).ok())
                .unwrap_or(0);
            let fallback_started_ms = store.now_ms().saturating_sub(elapsed_ms);
            lock_or_recover(tracker).record_call_done(alias, &format!("{alias}\0{key}"), fallback_started_ms, cmd);
        }
        _ => {}
    }
}

fn clamp_net_ttl_secs(ttl_secs: Option<u64>) -> u64 {
    ttl_secs
        .unwrap_or(DEFAULT_AOD_TTL_SECS)
        .clamp(1, MAX_NET_GRANT_TTL_SECS)
}

fn clamp_general_ttl_ms(ttl_secs: Option<u64>) -> i64 {
    let secs = ttl_secs.unwrap_or(DEFAULT_AOD_TTL_SECS).max(1);
    i64::try_from(secs).unwrap_or(i64::MAX).saturating_mul(1000)
}

fn parse_net_scope_pattern(scope: &str) -> Option<String> {
    let rule = ResourceScopeRule::parse(scope.trim()).ok()?;
    match (rule.action, rule.target) {
        (ResourceAction::Net, ResourceTarget::Domain { pattern }) => Some(pattern),
        _ => None,
    }
}

/// Trims, collapses control characters to single spaces, scrubs URL userinfo, and caps a command
/// preview to [`MAX_AOD_COMMAND_CHARS`] characters (with a trailing `…`). Returns `None` if empty.
pub fn sanitize_aod_command(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_control() {
            if !collapsed.is_empty() && !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch);
            prev_space = ch.is_whitespace();
        }
    }
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return None;
    }
    let scrubbed = scrub_url_userinfo(trimmed);
    let clean = scrubbed.trim();
    if clean.is_empty() {
        return None;
    }
    if clean.chars().count() <= MAX_AOD_COMMAND_CHARS {
        return Some(clean.to_string());
    }
    let mut out: String = clean.chars().take(MAX_AOD_COMMAND_CHARS - 1).collect();
    out.push('…');
    Some(out)
}

fn same_grant_principal(a: &str, b: &str, case_insensitive: bool) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let (ca, cb) = match (canonical_caller_principal(a), canonical_caller_principal(b)) {
        (Ok(ca), Ok(cb)) => (ca, cb),
        _ => (a.to_string(), b.to_string()),
    };
    if case_insensitive {
        ca.eq_ignore_ascii_case(&cb)
    } else {
        ca == cb
    }
}

fn target_matches_access(
    action: ResourceAction,
    pattern: &str,
    tool_name: &str,
    acc: &ToolResourceAccess,
    allow_mode: bool,
) -> bool {
    let target = match action {
        ResourceAction::Read | ResourceAction::Write => {
            ResourceTarget::Path { pattern: pattern.to_string() }
        }
        ResourceAction::Exec => ResourceTarget::CommandPrefix { prefix: pattern.to_string() },
        ResourceAction::Net => ResourceTarget::Domain { pattern: pattern.to_string() },
    };
    let rule = ResourceScopeRule { action, target, tool: Some(tool_name.to_string()) };
    rule.validate().is_ok() && rule.matches(tool_name, acc, allow_mode)
}

pub(crate) fn grant_matches_query(
    scope: &str,
    target: Option<&str>,
    q: &RuntimeGrantQuery<'_>,
    allow_mode: bool,
) -> bool {
    let raw_scope = scope.trim();
    // Parse ResourceScopeRule directly without lowercasing so case-sensitive paths are preserved.
    if let Ok(rule) = ResourceScopeRule::parse(raw_scope) {
        // `net:<domain>` Allow grants authorize only `ResourceAction::Net` at `DoorClass::Read`
        // (never `Exec` or bypassing `OneWay` confirmation / `AutoMode`); Deny matches any door.
        if rule.action == ResourceAction::Net && allow_mode && q.door != DoorClass::Read {
            return false;
        }
        return q
            .resource
            .is_some_and(|acc| rule.matches(&q.call.name, acc, allow_mode));
    }
    let clean_scope = raw_scope.to_ascii_lowercase();
    let tool_lc = q.call.name.trim().to_ascii_lowercase();
    let scope_ok = clean_scope == "*"
        || clean_scope == format!("tool:{tool_lc}")
        || clean_scope == format!("door:{}", q.door.as_str());
    if !scope_ok {
        return false;
    }
    match target.map(str::trim).filter(|s| !s.is_empty()) {
        None => true,
        Some(pat) => q
            .resource
            .is_some_and(|acc| target_matches_access(acc.action, pat, &q.call.name, acc, allow_mode)),
    }
}

pub(crate) fn is_tool_tier3_in_store(store: &dyn StoreBackend, tool_name: &str) -> bool {
    if crate::tool_access::is_roster_admin_tier3_tool(tool_name) {
        return true;
    }
    let nid = tool_node_id(tool_name);
    store
        .node_get(&nid)
        .ok()
        .flatten()
        .is_some_and(|node| {
            node.body["tier3_owner_only"].as_bool() == Some(true)
                || node.has_tag(TIER3_OWNER_ONLY_TAG)
        })
}

pub(crate) fn active_grants_for_principal(
    store: &dyn StoreBackend,
    principal: &str,
    now_ms: i64,
) -> Result<Vec<VersionedRow<ToolGrant>>, String> {
    let p = principal.trim();
    if p.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows = list_active_tool_grants(store, Some(p), now_ms)?;
    if let Some(bare) = p.strip_prefix("agent:") {
        if !bare.is_empty() {
            rows.extend(list_active_tool_grants(store, Some(bare), now_ms)?);
        }
    } else if !p.contains(':') {
        rows.extend(list_active_tool_grants(store, Some(&format!("agent:{p}")), now_ms)?);
    }
    Ok(rows)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GrantEvalVerdict {
    Allowed,
    ExplicitDeny { reason: String },
    NoMatch,
}

fn track_persisted_one_shot(cache: &SessionGrantCache, store_alias: &str, grant: &ToolGrant) {
    if !grant.one_shot {
        return;
    }
    let mut guard = lock_or_recover(cache);
    if guard.iter().any(|g| {
        session_grant_matches_alias(g, store_alias) && g.grant_id.as_deref() == Some(grant.id.as_str())
    }) {
        return;
    }
    guard.push(SessionGrant {
        principal: grant.principal.clone(),
        scope: grant.scope.clone(),
        target: grant.target.clone(),
        one_shot: true,
        consumed: false,
        grant_id: Some(grant.id.clone()),
        store_alias: Some(store_alias.to_string()),
    });
}

fn resolve_one_shot_and_session_allow(
    has_store: bool,
    matched_one_shot_rows: &[VersionedRow<ToolGrant>],
    session_grants: Option<(&SessionGrantCache, &str)>,
    principal: &str,
    consume_one_shot: bool,
    matches_session: impl Fn(&SessionGrant) -> bool,
) -> GrantEvalVerdict {
    let Some((cache, store_alias)) = session_grants else {
        return if matched_one_shot_rows.is_empty() {
            GrantEvalVerdict::NoMatch
        } else {
            GrantEvalVerdict::Allowed
        };
    };
    let mut guard = lock_or_recover(cache);
    // Prefer persistent in-memory session grants before consuming any one-shot grant.
    // When a Store is attached, entries linked to a `grant_id` are evaluated strictly through
    // the live `matched_one_shot_rows` so revoked/expired/spent Store grants never stay alive.
    if guard.iter().any(|g| {
        !g.consumed
            && !g.one_shot
            && session_grant_matches_alias(g, store_alias)
            && (g.grant_id.is_none() || !has_store)
            && same_grant_principal(&g.principal, principal, true)
            && matches_session(g)
    }) {
        return GrantEvalVerdict::Allowed;
    }
    for row in matched_one_shot_rows {
        let existing_idx = guard.iter().position(|g| {
            session_grant_matches_alias(g, store_alias) && g.grant_id.as_deref() == Some(row.id.as_str())
        });
        if existing_idx.is_some_and(|idx| guard[idx].consumed) {
            continue;
        }
        if consume_one_shot {
            if let Some(idx) = existing_idx {
                guard[idx].consumed = true;
            } else {
                guard.push(SessionGrant {
                    principal: row.principal.clone(),
                    scope: row.scope.clone(),
                    target: row.target.clone(),
                    one_shot: true,
                    consumed: true,
                    grant_id: Some(row.id.clone()),
                    store_alias: Some(store_alias.to_string()),
                });
            }
        }
        return GrantEvalVerdict::Allowed;
    }
    for g in guard.iter_mut() {
        if g.consumed
            || !g.one_shot
            || !session_grant_matches_alias(g, store_alias)
            || (has_store && g.grant_id.is_some())
            || !same_grant_principal(&g.principal, principal, true)
        {
            continue;
        }
        if matches_session(g) {
            if consume_one_shot {
                g.consumed = true;
            }
            return GrantEvalVerdict::Allowed;
        }
    }
    GrantEvalVerdict::NoMatch
}

/// Evaluates explicit `Deny` [`ToolGrant`]s against preloaded active rows for `principal`.
pub(crate) fn check_explicit_deny_in_grants(
    rows: &[VersionedRow<ToolGrant>],
    principal: &str,
    q: &RuntimeGrantQuery<'_>,
) -> Option<String> {
    for row in rows {
        if matches!(ToolGrantEffect::parse(&row.effect), Ok(ToolGrantEffect::Deny))
            && grant_matches_query(&row.scope, row.target.as_deref(), q, false)
        {
            return Some(format!(
                "explicit deny ToolGrant '{}' blocks '{}' for '{}'",
                row.id,
                q.call.name,
                principal.trim()
            ));
        }
    }
    None
}

/// Evaluates active persisted [`ToolGrant`]s and session/one-shot grants for a tool call at `now_ms`.
///
/// `Deny` grants always win over `Allow`, and persistent grants are preferred before consuming
/// `one_shot` grants. When `consume_one_shot` is `false`, `allow_once` grants are checked without
/// setting `consumed = true`.
pub(crate) fn eval_tool_grants_at(
    store: Option<&dyn StoreBackend>,
    session_grants: Option<(&SessionGrantCache, &str)>,
    principal: &str,
    q: &RuntimeGrantQuery<'_>,
    now_ms: i64,
    consume_one_shot: bool,
) -> GrantEvalVerdict {
    let mut matched_persistent_allow = false;
    let mut matched_one_shot_rows = Vec::new();
    if let Some(store) = store {
        let rows = match active_grants_for_principal(store, principal, now_ms) {
            Ok(r) => r,
            Err(err) => {
                return GrantEvalVerdict::ExplicitDeny {
                    reason: format!("failed to query active tool grants (fail closed): {err}"),
                };
            }
        };
        for row in rows {
            match ToolGrantEffect::parse(&row.effect) {
                Ok(ToolGrantEffect::Deny) => {
                    if grant_matches_query(&row.scope, row.target.as_deref(), q, false) {
                        return GrantEvalVerdict::ExplicitDeny {
                            reason: format!(
                                "explicit deny ToolGrant '{}' blocks '{}' for '{}'",
                                row.id,
                                q.call.name,
                                principal.trim()
                            ),
                        };
                    }
                }
                Ok(ToolGrantEffect::Allow) => {
                    if grant_matches_query(&row.scope, row.target.as_deref(), q, true) {
                        if row.one_shot {
                            matched_one_shot_rows.push(row);
                        } else {
                            matched_persistent_allow = true;
                        }
                    }
                }
                Err(_) => {}
            }
        }
    }
    if matched_persistent_allow {
        return GrantEvalVerdict::Allowed;
    }
    resolve_one_shot_and_session_allow(
        store.is_some(),
        &matched_one_shot_rows,
        session_grants,
        principal,
        consume_one_shot,
        |g| grant_matches_query(&g.scope, g.target.as_deref(), q, true),
    )
}

/// Evaluates active `net:<domain>` grants only (never `tool:*`, `door:*`, or `*`) for
/// `(principal, normalized_target)` at `now_ms`.
///
/// Explicit `Deny` grants always win over `Allow`. When `consume_one_shot` is `false`,
/// `allow_once` grants are inspected without marking them consumed.
pub(crate) fn eval_net_grants_at(
    store: Option<&dyn StoreBackend>,
    session_grants: Option<(&SessionGrantCache, &str)>,
    tracker: Option<(&Mutex<NetOneShotTracker>, &str)>,
    principal: &str,
    normalized_target: &str,
    now_ms: i64,
    consume_one_shot: bool,
) -> GrantEvalVerdict {
    let mut matched_persistent_allow = false;
    let mut matched_one_shot_rows = Vec::new();
    if let Some(store) = store {
        let rows = match active_grants_for_principal(store, principal, now_ms) {
            Ok(r) => r,
            Err(err) => {
                return GrantEvalVerdict::ExplicitDeny {
                    reason: format!("failed to query active tool grants (fail closed): {err}"),
                };
            }
        };
        for row in rows {
            let Some(pat) = parse_net_scope_pattern(&row.scope) else {
                continue;
            };
            match ToolGrantEffect::parse(&row.effect) {
                Ok(ToolGrantEffect::Deny) => {
                    if net_deny_matches_target(&pat, normalized_target) {
                        return GrantEvalVerdict::ExplicitDeny {
                            reason: format!(
                                "explicit deny ToolGrant '{}' blocks 'net:{normalized_target}' for '{}'",
                                row.id,
                                principal.trim()
                            ),
                        };
                    }
                }
                Ok(ToolGrantEffect::Allow) => {
                    if net_grant_covers_target(&pat, normalized_target) {
                        if row.one_shot {
                            let spent = tracker.is_some_and(|(t, alias)| {
                                lock_or_recover(t).is_one_shot_spent(alias, &pat, row.created_at)
                            });
                            if !spent {
                                matched_one_shot_rows.push(row);
                            }
                        } else {
                            matched_persistent_allow = true;
                        }
                    }
                }
                Err(_) => {}
            }
        }
    }
    if matched_persistent_allow {
        return GrantEvalVerdict::Allowed;
    }
    resolve_one_shot_and_session_allow(
        store.is_some(),
        &matched_one_shot_rows,
        session_grants,
        principal,
        consume_one_shot,
        |g| {
            parse_net_scope_pattern(&g.scope)
                .is_some_and(|pat| net_grant_covers_target(&pat, normalized_target))
        },
    )
}

/// Evaluates active persisted [`ToolGrant`]s and session/one-shot grants for a tool call.
///
/// Never grants Tier 3 (`tier3_owner_only`) tools; `Deny` grants always win over `Allow`.
pub fn eval_tool_grants(
    store: &dyn StoreBackend,
    session_grants: Option<&SessionGrantCache>,
    principal: &str,
    q: &RuntimeGrantQuery<'_>,
) -> bool {
    let live_ctx = crate::rbac::members::refresh_trusted_context_for_store(store, None, principal);
    matches!(
        eval_rbac_runtime_allow_at(
            Some(store),
            session_grants.map(|c| (c, DEFAULT_STORE_ALIAS)),
            live_ctx.as_ref(),
            principal,
            q,
            store.now_ms(),
            true,
        ),
        RuntimeAllowEval::Allowed
    )
}

/// Builds a [`RuntimeAllowFn`] backed by Store `tool_grants` and optional [`SessionGrantCache`].
pub fn store_runtime_allow(
    store: impl Into<Arc<dyn StoreBackend>>,
    session_grants: Option<SessionGrantCache>,
    principal: impl Into<String>,
) -> RuntimeAllowFn {
    let store: Arc<dyn StoreBackend> = store.into();
    let principal = principal.into();
    Arc::new(move |q| {
        super::eval_scoped_rbac_runtime_allow(
            Some(&store),
            session_grants.as_ref().map(|c| (c, DEFAULT_STORE_ALIAS)),
            None,
            &principal,
            None,
            q,
            true,
        )
    })
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RequestToolAccessArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub tool: String,
    #[serde(default)]
    pub action: Option<ResourceAction>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
}

#[derive(Debug, Clone)]
struct NormalizedAodRequest {
    tool: String,
    action: Option<ResourceAction>,
    scope: String,
    target: Option<String>,
    command: Option<String>,
    reason: String,
    ttl_secs: Option<u64>,
}

impl NormalizedAodRequest {
    fn is_net(&self) -> bool {
        self.action == Some(ResourceAction::Net)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct AoDInputPayload {
    decision: String,
    #[serde(default)]
    amended_target: Option<String>,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

fn parse_aod_input_value(v: &Value) -> Result<AoDInputPayload, String> {
    if let Some(s) = v.as_str() {
        return Ok(AoDInputPayload {
            decision: s.to_string(),
            amended_target: None,
            ttl_secs: None,
        });
    }
    serde_json::from_value::<AoDInputPayload>(v.clone())
        .map_err(|e| format!("invalid AoD input payload: {e}"))
}

fn resolve_aod_scope_and_target(
    is_net: bool,
    base_scope: &str,
    base_target: Option<&str>,
    decision: AoDDecision,
    amended_target: Option<&str>,
) -> Result<(String, Option<String>), String> {
    if is_net {
        let domain = if decision == AoDDecision::Amend {
            if let Some(raw) = amended_target {
                normalize_net_grant_target(raw)?
            } else {
                let fallback = parse_net_scope_pattern(base_scope)
                    .or_else(|| base_target.map(str::to_string))
                    .ok_or("invalid net target: target cannot be empty")?;
                normalize_net_grant_target(&fallback)?
            }
        } else {
            let existing = parse_net_scope_pattern(base_scope)
                .or_else(|| base_target.map(str::to_string))
                .ok_or("invalid net target: target cannot be empty")?;
            normalize_net_grant_target(&existing)?
        };
        return Ok((format!("net:{domain}"), Some(domain)));
    }
    let eff_target = if decision == AoDDecision::Amend {
        amended_target
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(base_target)
            .map(str::to_string)
    } else {
        base_target.map(str::to_string)
    };
    Ok((base_scope.to_string(), eff_target))
}

struct AodGrantParams<'a> {
    principal: &'a str,
    scope: &'a str,
    target: Option<&'a str>,
    is_net: bool,
    decision: AoDDecision,
    ttl_secs: Option<u64>,
    reason: &'a str,
}

fn record_aod_grant(
    store: &dyn StoreBackend,
    store_alias: &str,
    session_grants: &SessionGrantCache,
    p: AodGrantParams<'_>,
) -> Result<Value, String> {
    let AodGrantParams {
        principal,
        scope,
        target,
        is_net,
        decision,
        ttl_secs,
        reason,
    } = p;
    let grant_caller = match canonical_caller_principal(principal) {
        Ok(c) => match effective_controller_backend(store, &c)? {
            Some(ctrl) => Caller::raw(ctrl),
            None => human_caller(),
        },
        Err(_) => human_caller(),
    };
    match decision {
        AoDDecision::Deny => Err(anti_circumvention_hard_denial(HUMAN_DENIED_REASON)),
        AoDDecision::AllowOnce if is_net => {
            let row = grant_tool_access(
                store,
                &grant_caller,
                GrantToolAccessReq {
                    id: None,
                    principal: principal.to_string(),
                    scope: scope.to_string(),
                    target: target.map(str::to_string),
                    effect: Some(ToolGrantEffect::Allow),
                    reason: Some(reason.to_string()),
                    ttl_ms: Some(NET_ALLOW_ONCE_TTL_MS),
                    one_shot: true,
                },
            )?;
            track_persisted_one_shot(session_grants, store_alias, &row.record);
            Ok(json!({
                "status": "granted",
                "decision": decision.as_str(),
                "grant_id": row.id,
                "scope": row.scope,
                "target": row.target,
                "one_shot": true,
                "expires_at": row.expires_at,
            }))
        }
        AoDDecision::AllowOnce => {
            lock_or_recover(session_grants).push(SessionGrant {
                principal: principal.to_string(),
                scope: scope.to_string(),
                target: target.map(str::to_string),
                one_shot: true,
                consumed: false,
                grant_id: None,
                store_alias: Some(store_alias.to_string()),
            });
            Ok(json!({
                "status": "granted",
                "decision": decision.as_str(),
                "scope": scope,
                "target": target,
                "one_shot": true,
            }))
        }
        AoDDecision::AllowSession | AoDDecision::Amend => {
            let ttl_ms = if is_net {
                (clamp_net_ttl_secs(ttl_secs) as i64).saturating_mul(1000)
            } else {
                clamp_general_ttl_ms(ttl_secs)
            };
            let row = grant_tool_access(
                store,
                &grant_caller,
                GrantToolAccessReq {
                    id: None,
                    principal: principal.to_string(),
                    scope: scope.to_string(),
                    target: target.map(str::to_string),
                    effect: Some(ToolGrantEffect::Allow),
                    reason: Some(reason.to_string()),
                    ttl_ms: Some(ttl_ms),
                    one_shot: false,
                },
            )?;
            Ok(json!({
                "status": "granted",
                "decision": decision.as_str(),
                "grant_id": row.id,
                "scope": row.scope,
                "target": row.target,
                "one_shot": false,
                "expires_at": row.expires_at,
            }))
        }
    }
}

fn pending_approval_response(
    inbox_id: &str,
    req: &NormalizedAodRequest,
    since_seq: u64,
) -> Value {
    json!({
        "status": "pending_human_approval",
        "inbox_node_id": inbox_id,
        "scope": req.scope,
        "target": req.target,
        "ttl_secs": req.ttl_secs,
        "since_seq": since_seq,
        "message": format!(
            "Awaiting human approval. Continue offline work, or call wait(kinds=[\"{TOOL_ACCESS_RESOLVED_EVENT}\"], targets=[\"node:{inbox_id}\"], since_seq={since_seq}) to pause at zero tokens; do not retry the blocked host or bypass the sandbox."
        ),
    })
}

fn persist_aod_inbox_node(
    store: &dyn StoreBackend,
    principal: &str,
    req: &NormalizedAodRequest,
) -> Result<(String, u64), String> {
    let actor_handle = canonical_caller_principal(principal)?;
    let controller = effective_controller_backend(store, &actor_handle)?;
    let handles = if let Some(ref ctrl) = controller {
        vec![ctrl.clone(), actor_handle]
    } else if is_effective_multi_user_backend(store)? {
        vec!["role:owner".into(), actor_handle]
    } else {
        vec!["role:human".into(), actor_handle]
    };
    let body_handles = handles.clone();
    create_inbox_node_and_emit(
        store,
        InboxCreateSpec {
            id_prefix: AOD_INBOX_ID_PREFIX,
            node_owner: principal.to_string(),
            event_kind: TOOL_ACCESS_REQUESTED_EVENT.to_string(),
            event_actor: principal.to_string(),
            handles,
        },
        |_id| {
            let mut body = json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "blocked_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": InboxItemStatus::Pending.as_str(),
                "principal": principal,
                "tool": req.tool,
                "scope": req.scope,
                "action": req.action,
                "target": req.target,
                "reason": req.reason,
                "ttl_secs": req.ttl_secs,
                "choices": AOD_CHOICES,
            });
            if controller.is_some() {
                body["handles"] = json!(body_handles);
            }
            if req.is_net() {
                if let Some(domain) = req.target.as_deref() {
                    body["domain"] = json!(domain);
                }
            }
            if let Some(cmd) = req.command.as_deref() {
                body["command"] = json!(cmd);
            }
            body
        },
    )
}

fn find_or_create_pending_aod_inbox_node(
    store: &dyn StoreBackend,
    principal: &str,
    req: &NormalizedAodRequest,
) -> Result<(String, u64), String> {
    // Capture `head_seq` before querying so any resolution committed concurrently after we observe
    // an existing pending node is strictly after `head_before`.
    let head_before = store.head_seq()?;
    let existing = store.node_query(NodeQuery {
        tags: vec![INBOX_NODE_KIND.into()],
        ..Default::default()
    })?;
    for node in existing {
        if node.deleted || !same_grant_principal(&node.owner, principal, false) {
            continue;
        }
        let Ok(inbox) = InboxNode::from_node_compat(&node) else {
            continue;
        };
        if inbox.inbox_kind != InboxItemKind::ToolAccessRequest || !inbox.status.is_pending() {
            continue;
        }
        let node_principal = inbox.payload.get("principal").and_then(Value::as_str).unwrap_or("");
        let node_tool = inbox.payload.get("tool").and_then(Value::as_str).unwrap_or("");
        let node_scope = inbox.payload.get("scope").and_then(Value::as_str).unwrap_or("");
        let node_target = inbox
            .payload
            .get("target")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if same_grant_principal(node_principal, principal, false)
            && node_tool.trim().eq_ignore_ascii_case(&req.tool)
            && node_scope.trim() == req.scope
            && node_target == req.target.as_deref()
        {
            return Ok((node.id, head_before));
        }
    }
    persist_aod_inbox_node(store, principal, req)
}

fn validate_inbox_aod_scope(
    store: &dyn StoreBackend,
    scope: &str,
    tool_hint: Option<&str>,
) -> Result<String, String> {
    let clean = scope.trim();
    if clean.is_empty() || clean == "*" {
        return Err("inbox tool_access scope cannot be empty or wildcard '*'".into());
    }
    if let Some(t) = tool_hint.map(str::trim).filter(|s| !s.is_empty()) {
        if is_tool_tier3_in_store(store, t) {
            return Err(format!("Tier 3 owner-only tool '{t}' cannot be escalated via inbox"));
        }
    }
    if let Some(rest) = clean.strip_prefix("tool:") {
        let name = validate_id("tool scope", rest)?.to_ascii_lowercase();
        if is_tool_tier3_in_store(store, &name) {
            return Err(format!("Tier 3 owner-only tool '{name}' cannot be escalated via inbox"));
        }
        return Ok(format!("tool:{name}"));
    }
    if let Ok(rule) = ResourceScopeRule::parse(clean) {
        if let Some(t) = rule.tool.as_deref() {
            if is_tool_tier3_in_store(store, t) {
                return Err(format!("Tier 3 owner-only tool '{t}' cannot be escalated via inbox"));
            }
        }
        if let (ResourceAction::Net, ResourceTarget::Domain { pattern }) =
            (rule.action, &rule.target)
        {
            let norm = normalize_net_grant_target(pattern)?;
            return Ok(format!("net:{norm}"));
        }
        return Ok(clean.to_string());
    }
    Err(format!("invalid inbox tool_access scope '{clean}'"))
}

struct AodResolutionMeta<'a> {
    inbox_node_id: &'a str,
    decision: AoDDecision,
    one_shot: Option<bool>,
    grant_id: Option<&'a str>,
    expires_at: Option<i64>,
    resolved_by: &'a str,
    resolved_at: i64,
}

fn stamp_aod_resolution_payload(inbox: &mut InboxNode, meta: AodResolutionMeta<'_>) {
    inbox.payload.insert("decision".into(), json!(meta.decision.as_str()));
    inbox.payload.insert("grant_kind".into(), json!(meta.decision.grant_kind()));
    inbox.payload.insert("one_shot".into(), json!(meta.one_shot));
    inbox.payload.insert("grant_id".into(), json!(meta.grant_id));
    inbox.payload.insert("expires_at".into(), json!(meta.expires_at));
    inbox.payload.insert("resolved_by".into(), json!(meta.resolved_by));
    inbox.payload.insert("resolved_at".into(), json!(meta.resolved_at));
    inbox.payload.insert("node_id".into(), json!(meta.inbox_node_id));
    inbox.payload.insert("inbox_node_id".into(), json!(meta.inbox_node_id));
}

/// Resolves the `O(1)` human controller of a `tool_access_request` runner (`None` for team runners).
pub fn tool_access_runner_controller(store: &dyn StoreBackend, node: &Node) -> Result<Option<String>, String> {
    let raw_p = node
        .body
        .get("principal")
        .or_else(|| node.body.get("agent"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let owner = node.owner.trim();
    let owner_ctrl = if is_agent_principal(owner) {
        effective_controller_backend(store, owner)?
    } else {
        None
    };
    let body_ctrl = match raw_p.and_then(|p| canonical_caller_principal(p).ok()) {
        Some(canon) => effective_controller_backend(store, &canon)?,
        None => None,
    };
    if is_agent_principal(owner) && raw_p.is_some() {
        let same = match (&owner_ctrl, &body_ctrl) {
            (Some(oc), Some(bc)) => oc.eq_ignore_ascii_case(bc),
            (None, None) => true,
            _ => false,
        };
        if !same {
            return Err(format!(
                "permission denied: tool_access_request '{}' owner controller {:?} mismatches principal controller {:?}",
                node.id, owner_ctrl, body_ctrl
            ));
        }
        return Ok(owner_ctrl);
    }
    if let (Some(oc), Some(bc)) = (&owner_ctrl, &body_ctrl) {
        if !oc.eq_ignore_ascii_case(bc) {
            return Err(format!(
                "permission denied: tool_access_request '{}' owner controller '{oc}' mismatches principal controller '{bc}'",
                node.id
            ));
        }
    }
    if let Some(ctrl) = owner_ctrl.or(body_ctrl) {
        return Ok(Some(ctrl));
    }
    if raw_p.is_none() {
        return effective_controller_backend(store, owner);
    }
    Ok(None)
}

/// Enforces host-local `tool_access_request` visibility and approval scoping: strictly the runner's
/// controller for user-owned agents, or Store `Owner`/`Admin` for team runners in `MultiUser`.
pub fn check_tool_access_approver(
    store: &dyn StoreBackend,
    node: &Node,
    viewer: &str,
    tenancy: Option<&TenancyMode>,
) -> Result<(), String> {
    let v = viewer.trim();
    if !is_human_principal(v) {
        return Err(format!(
            "permission denied: caller '{v}' cannot access tool_access_request '{}'",
            node.id
        ));
    }
    super::check_eligible_aod_approver(node, v)?;
    let flags = crate::rbac::inbox_guard::read_human_actor_flags_in_store(store, v)?;
    if flags.blocked {
        return Err(format!(
            "permission denied: caller '{v}' is deleted, suspended, or revoked for tool_access_request '{}'",
            node.id
        ));
    }
    let ctrl = tool_access_runner_controller(store, node)?;
    if let Some(ref ctrl) = ctrl {
        if !v.eq_ignore_ascii_case(ctrl) {
            return Err(format!(
                "permission denied: caller '{v}' cannot access host-local tool_access_request '{}' controlled by '{ctrl}'",
                node.id
            ));
        }
    }
    let resolved = crate::rbac::resolve_store_tenancy(store, tenancy)?;
    let is_default_owner = v.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL);
    if ctrl.is_some() {
        let denied = if let Some(t @ TenancyMode::MultiUser { .. }) = resolved.as_ref() {
            is_default_owner || !tenancy_has_human_member_or_above(t, v)
        } else if is_multi_user_backend(store)? {
            is_default_owner || flags.is_guest_only()
        } else {
            false
        };
        if denied {
            return Err(format!(
                "permission denied: caller '{v}' is not an active member for tool_access_request '{}'",
                node.id
            ));
        }
        return Ok(());
    }
    if let Some(t @ TenancyMode::MultiUser { .. }) = resolved.as_ref() {
        if is_default_owner || !tenancy_has_human_owner_or_admin(t, v) {
            return Err(format!(
                "permission denied: caller '{v}' cannot access team tool_access_request '{}' (requires Store Owner or Admin)",
                node.id
            ));
        }
        return Ok(());
    }
    if is_multi_user_backend(store)? && (is_default_owner || !(flags.is_owner || flags.is_admin)) {
        return Err(format!(
            "permission denied: caller '{v}' cannot access team tool_access_request '{}' (requires Store Owner or Admin)",
            node.id
        ));
    }
    Ok(())
}

/// Returns `true` iff `viewer` may inspect (and approve) `tool_access_request` `node`.
pub fn is_tool_access_visible(
    store: &dyn StoreBackend,
    node: &Node,
    viewer: &str,
    tenancy: Option<&TenancyMode>,
) -> bool {
    check_tool_access_approver(store, node, viewer, tenancy).is_ok()
}

pub(crate) struct ToolGrantCheckCtx<'a> {
    pub tenancy: &'a Option<TenancyMode>,
    pub caller: &'a str,
    pub is_owner: bool,
    pub is_human_admin: bool,
    pub state: &'a Option<impromptu_core::StateFn>,
    pub prior_ops: &'a [CommitOp],
    pub ops: &'a [CommitOp],
}

async fn authorize_tool_grant_principal_async(
    ctx: &ToolGrantCheckCtx<'_>,
    raw_p: &str,
    granted_by: Option<&str>,
) -> Result<(), String> {
    let ToolGrantCheckCtx { tenancy, caller, is_owner, is_human_admin, state, ops, .. } = *ctx;
    let is_multi_user = matches!(tenancy, Some(TenancyMode::MultiUser { .. }))
        || is_multi_user_state(state).await?;
    let ctrl = match canonical_caller_principal(raw_p) {
        Ok(canon) if is_agent_principal(&canon) => {
            effective_controller_state(state, &canon, ops).await?
        }
        Ok(canon) if is_human_principal(&canon) && is_multi_user => {
            Some(canon.to_ascii_lowercase())
        }
        _ => None,
    };
    if let Some(ctrl) = ctrl {
        if !is_human_principal(caller) || !caller.eq_ignore_ascii_case(&ctrl) {
            return Err(format!(
                "caller '{caller}' cannot write tool_grants for '{raw_p}' (controlled by '{ctrl}')"
            ));
        }
        if !is_owner {
            let member_ok = matches!(tenancy, Some(TenancyMode::MultiUser { .. }))
                && tenancy.as_ref().is_some_and(|t| {
                    crate::elevations::tenancy_has_human_member_or_above(t, caller)
                });
            if !member_ok {
                return Err(format!(
                    "caller '{caller}' cannot modify tool_grants table (owner-only)"
                ));
            }
        }
        if granted_by.is_some_and(|g| !g.eq_ignore_ascii_case(caller)) {
            return Err(format!(
                "caller '{caller}' must record itself as granted_by on tool_grants"
            ));
        }
        return Ok(());
    }
    if is_owner {
        return Ok(());
    }
    if let Some(t @ TenancyMode::MultiUser { .. }) = tenancy.as_ref() {
        if is_human_admin
            && !raw_p.trim().is_empty()
            && is_human_principal(caller)
            && tenancy_has_human_admin(t, caller)
            && granted_by.is_none_or(|g| g.eq_ignore_ascii_case(caller))
        {
            return Ok(());
        }
    }
    Err(format!("caller '{caller}' cannot modify tool_grants table (owner-only)"))
}

fn tool_grant_pk_str(pk: &SqlVal) -> Result<&str, String> {
    match pk {
        SqlVal::Text(s) if !s.trim().is_empty() => Ok(s.trim()),
        _ => Err("tool_grants primary key must be a non-empty text id".into()),
    }
}

pub(crate) async fn check_rbac_tool_grant_put_async(
    ctx: &ToolGrantCheckCtx<'_>,
    pk: &SqlVal,
    values: &BTreeMap<String, SqlVal>,
) -> Result<(), String> {
    let id = tool_grant_pk_str(pk)?;
    if sql_text(values, "id").is_some_and(|r| r != id) {
        return Err(format!(
            "caller '{}' tool_grants row id must match primary key '{id}'",
            ctx.caller
        ));
    }
    let need_prev = !ctx.is_owner
        || ctx.state.is_some()
        || matches!(ctx.tenancy, Some(TenancyMode::MultiUser { .. }));
    if need_prev {
        if let Some(prev) = crate::elevations::effective_table_row_before_op_async(
            ctx.state,
            TOOL_GRANTS_TABLE,
            id,
            ctx.prior_ops,
        )
        .await?
        {
            authorize_tool_grant_principal_async(
                ctx,
                sql_text(&prev, "principal").unwrap_or(""),
                None,
            )
            .await?;
        }
    }
    authorize_tool_grant_principal_async(
        ctx,
        sql_text(values, "principal").unwrap_or(""),
        sql_text(values, "granted_by"),
    )
    .await
}

pub(crate) async fn check_rbac_tool_grant_patch_async(
    ctx: &ToolGrantCheckCtx<'_>,
    pk: &SqlVal,
    fields: &BTreeMap<String, SqlVal>,
) -> Result<(), String> {
    let id = tool_grant_pk_str(pk)?;
    let prev = crate::elevations::effective_table_row_before_op_async(
        ctx.state,
        TOOL_GRANTS_TABLE,
        id,
        ctx.prior_ops,
    )
    .await?
    .ok_or_else(|| format!("cannot verify existing tool_grants row '{id}' for patch"))?;
    let gb = sql_text(fields, "granted_by");
    authorize_tool_grant_principal_async(ctx, sql_text(&prev, "principal").unwrap_or(""), gb)
        .await?;
    if let Some(next_p) = sql_text(fields, "principal") {
        authorize_tool_grant_principal_async(ctx, next_p, gb).await?;
    }
    Ok(())
}

pub(crate) async fn check_rbac_tool_grant_delete_async(
    ctx: &ToolGrantCheckCtx<'_>,
    pk: &SqlVal,
) -> Result<(), String> {
    let id = tool_grant_pk_str(pk)?;
    if let Some(prev) = crate::elevations::effective_table_row_before_op_async(
        ctx.state,
        TOOL_GRANTS_TABLE,
        id,
        ctx.prior_ops,
    )
    .await?
    {
        authorize_tool_grant_principal_async(
            ctx,
            sql_text(&prev, "principal").unwrap_or(""),
            None,
        )
        .await?;
    }
    Ok(())
}

/// Resolves a pending `kind = "inbox"` tool-access approval node atomically into a persisted [`ToolGrant`].
pub fn resolve_tool_access_inbox_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    inbox_node_id: &str,
    decision: AoDDecision,
    amended_target: Option<&str>,
    ttl_secs: Option<u64>,
) -> Result<Value, String> {
    resolve_tool_access_inbox_node_scoped(
        store,
        caller,
        inbox_node_id,
        decision,
        amended_target,
        ttl_secs,
        None,
    )
}

/// Like [`resolve_tool_access_inbox_node`], enforcing `MultiUser` team-runner `Owner`/`Admin`
/// scoping from `tenancy` in addition to strict user-owned controller confinement.
pub fn resolve_tool_access_inbox_node_scoped(
    store: &dyn StoreBackend,
    caller: &Caller,
    inbox_node_id: &str,
    decision: AoDDecision,
    amended_target: Option<&str>,
    ttl_secs: Option<u64>,
    tenancy: Option<&TenancyMode>,
) -> Result<Value, String> {
    if !caller.is_human() {
        return Err(format!(
            "permission denied: caller '{}' cannot resolve tool_access inbox node",
            caller.principal
        ));
    }
    let node = store
        .node_get(inbox_node_id)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("inbox node '{inbox_node_id}' not found"))?;
    if !node.has_tag(INBOX_NODE_KIND) || node.has_tag("task") {
        return Err(format!("node '{inbox_node_id}' is not an inbox approval node"));
    }
    let mut inbox = InboxNode::from_node_compat(&node)?;
    if inbox.inbox_kind != InboxItemKind::ToolAccessRequest {
        return Err(format!("inbox node '{inbox_node_id}' is not a tool_access_request"));
    }
    check_tool_access_approver(store, &node, &caller.principal, tenancy)?;
    if !inbox.status.is_pending() {
        return Err(format!("inbox node '{inbox_node_id}' is already resolved"));
    }
    let principal = validate_non_empty(
        "principal",
        inbox
            .payload
            .get("principal")
            .and_then(Value::as_str)
            .ok_or("inbox node missing principal")?,
    )?
    .to_string();
    let raw_scope = inbox
        .payload
        .get("scope")
        .and_then(Value::as_str)
        .ok_or("inbox node missing scope")?;
    let base_scope = validate_inbox_aod_scope(
        store,
        raw_scope,
        inbox.payload.get("tool").and_then(Value::as_str),
    )?;
    let action_is_net = inbox
        .payload
        .get("action")
        .and_then(Value::as_str)
        .is_some_and(|a| a.trim().eq_ignore_ascii_case(ResourceAction::Net.as_str()));
    let is_net = action_is_net || parse_net_scope_pattern(&base_scope).is_some();
    let base_target = inbox
        .payload
        .get("target")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let (scope, target) = resolve_aod_scope_and_target(
        is_net,
        &base_scope,
        base_target.as_deref(),
        decision,
        amended_target,
    )?;
    let reason = inbox
        .payload
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("approved via inbox")
        .to_string();
    let resolved_by = caller.principal.trim().to_string();
    let now = store.now_ms();
    if let Some(pending_resp) = super::record_aod_quorum_vote(
        store,
        caller,
        &mut inbox,
        &node,
        decision,
        tenancy,
        now,
    )? {
        return Ok(pending_resp);
    }

    if is_net {
        inbox.payload.insert("action".into(), json!(ResourceAction::Net.as_str()));
        inbox.payload.insert("scope".into(), json!(scope));
        inbox.payload.insert("target".into(), json!(target));
        inbox.payload.insert("domain".into(), json!(target));
    } else if decision == AoDDecision::Amend {
        inbox.payload.insert("target".into(), json!(target));
    }

    if decision == AoDDecision::Deny {
        stamp_aod_resolution_payload(
            &mut inbox,
            AodResolutionMeta {
                inbox_node_id,
                decision,
                one_shot: None,
                grant_id: None,
                expires_at: None,
                resolved_by: &resolved_by,
                resolved_at: now,
            },
        );
        let (next_tags, next_body) =
            inbox.transition_tags_and_body(&node.tags, InboxItemStatus::Denied)?;
        let ops = [
            CommitOp::PutNode {
                id: Some(inbox_node_id.to_string()),
                tags: next_tags,
                owner: node.owner.clone(),
                body: next_body.clone(),
            },
            CommitOp::EmitEvent {
                kind: TOOL_ACCESS_RESOLVED_EVENT.into(),
                actor: resolved_by.clone(),
                target: inbox_node_id.to_string(),
                payload: next_body,
            },
        ];
        store
            .commit_as(
                caller,
                &[Precondition::NodeVersion {
                    id: inbox_node_id.to_string(),
                    expected: node.version,
                }],
                &ops,
            )
            .map_err(String::from)?;
        return Ok(json!({
            "status": InboxItemStatus::Denied.as_str(),
            "decision": decision.as_str(),
            "grant_kind": Value::Null,
            "one_shot": Value::Null,
            "grant_id": Value::Null,
            "expires_at": Value::Null,
            "inbox_node_id": inbox_node_id,
            "resolved_by": resolved_by,
            "resolved_at": now,
        }));
    }

    ensure_tool_grant_table(store)?;
    let one_shot = decision == AoDDecision::AllowOnce;
    let ttl_ms = match decision {
        AoDDecision::AllowOnce => {
            if is_net {
                NET_ALLOW_ONCE_TTL_MS
            } else {
                DEFAULT_ALLOW_ONCE_TTL_MS
            }
        }
        AoDDecision::AllowSession | AoDDecision::Amend => {
            let raw_secs = ttl_secs.or_else(|| inbox.payload.get("ttl_secs").and_then(Value::as_u64));
            if is_net {
                let clamped = clamp_net_ttl_secs(raw_secs);
                inbox.payload.insert("ttl_secs".into(), json!(clamped));
                (clamped as i64).saturating_mul(1000)
            } else {
                clamp_general_ttl_ms(raw_secs)
            }
        }
        AoDDecision::Deny => unreachable!(),
    };
    let expires_at = now.saturating_add(ttl_ms);

    for attempt in 0..MAX_GRANT_ALLOC_ATTEMPTS {
        let grant_id = allocate_grant_id_candidate(store, attempt)?;
        let grant = ToolGrant {
            id: grant_id.clone(),
            principal: principal.clone(),
            scope: scope.clone(),
            target: target.clone(),
            effect: ToolGrantEffect::Allow.as_str().to_string(),
            granted_by: resolved_by.clone(),
            reason: Some(reason.clone()),
            expires_at: Some(expires_at),
            one_shot,
            revoked: false,
            created_at: now,
        };
        stamp_aod_resolution_payload(
            &mut inbox,
            AodResolutionMeta {
                inbox_node_id,
                decision,
                one_shot: Some(one_shot),
                grant_id: Some(&grant_id),
                expires_at: Some(expires_at),
                resolved_by: &resolved_by,
                resolved_at: now,
            },
        );
        let (next_tags, next_body) =
            inbox.transition_tags_and_body(&node.tags, InboxItemStatus::Approved)?;
        let ops = [
            CommitOp::PutNode {
                id: Some(inbox_node_id.to_string()),
                tags: next_tags,
                owner: node.owner.clone(),
                body: next_body.clone(),
            },
            CommitOp::table_put(&resolved_by, &grant, false)?,
            CommitOp::EmitEvent {
                kind: TOOL_ACCESS_RESOLVED_EVENT.into(),
                actor: resolved_by.clone(),
                target: inbox_node_id.to_string(),
                payload: next_body,
            },
        ];
        let pre = [
            Precondition::NodeVersion {
                id: inbox_node_id.to_string(),
                expected: node.version,
            },
            Precondition::TableVersion {
                table: TOOL_GRANTS_TABLE.to_string(),
                pk: SqlVal::Text(grant_id),
                expected: 0,
            },
        ];
        let meta = crate::rbac::members::caller_commit_meta_for_tenancy(store, &caller.principal, tenancy)?;
        match store.commit_with_meta(&caller.principal, &pre, &ops, &meta) {
            Ok(_) => {
                return Ok(json!({
                    "status": InboxItemStatus::Approved.as_str(),
                    "decision": decision.as_str(),
                    "grant_kind": decision.grant_kind(),
                    "one_shot": one_shot,
                    "inbox_node_id": inbox_node_id,
                    "grant_id": grant.id,
                    "scope": grant.scope,
                    "target": grant.target,
                    "expires_at": grant.expires_at,
                    "resolved_by": resolved_by,
                    "resolved_at": now,
                }));
            }
            Err(CommitError::PreconditionFailed(msg)) => {
                // Retry only when `grant_id` collided; surface inbox node CAS conflicts immediately.
                let node_unchanged = store
                    .node_get(inbox_node_id)
                    .ok()
                    .flatten()
                    .is_some_and(|cur| !cur.deleted && cur.version == node.version);
                if node_unchanged && attempt + 1 < MAX_GRANT_ALLOC_ATTEMPTS {
                    continue;
                }
                return Err(msg);
            }
            Err(err) => return Err(String::from(err)),
        }
    }
    Err(format!(
        "exhausted {MAX_GRANT_ALLOC_ATTEMPTS} attempts allocating unique tool grant id"
    ))
}

#[derive(Debug, Clone)]
struct AodApprovedEvent {
    grant_id: String,
    decision: AoDDecision,
    event_scope: String,
}

fn evaluate_aod_wait(
    inbox_id: &str,
    principal: &str,
    requested_scope: &str,
    node: Option<&Node>,
    events: &[StoreEvent],
) -> InboxWaitOutcome<AodApprovedEvent> {
    for ev in events {
        if !ev.kind.eq_ignore_ascii_case(TOOL_ACCESS_RESOLVED_EVENT)
            || !event_targets_inbox(ev, inbox_id)
        {
            continue;
        }
        let status = ev
            .payload
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if status.eq_ignore_ascii_case(InboxItemStatus::Approved.as_str()) {
            if !is_human_principal(&ev.actor) {
                continue;
            }
            let Some(grant_id) = ev
                .payload
                .get("grant_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return InboxWaitOutcome::Rejected(format!(
                    "approved {TOOL_ACCESS_RESOLVED_EVENT} for '{inbox_id}' is missing grant_id"
                ));
            };
            let decision = match ev.payload.get("decision").and_then(Value::as_str) {
                Some(raw) => match AoDDecision::parse(raw) {
                    Ok(AoDDecision::Deny) => {
                        return InboxWaitOutcome::Rejected(format!(
                            "approved {TOOL_ACCESS_RESOLVED_EVENT} for '{inbox_id}' carried decision 'deny'"
                        ));
                    }
                    Ok(dec) => dec,
                    Err(err) => return InboxWaitOutcome::Rejected(err),
                },
                None if ev.payload.get("one_shot").and_then(Value::as_bool) == Some(true) => {
                    AoDDecision::AllowOnce
                }
                None => AoDDecision::AllowSession,
            };
            let event_scope = ev
                .payload
                .get("scope")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(requested_scope)
                .to_string();
            return InboxWaitOutcome::Resolved(AodApprovedEvent {
                grant_id: grant_id.to_string(),
                decision,
                event_scope,
            });
        }
        if status.eq_ignore_ascii_case(InboxItemStatus::Denied.as_str()) {
            if !is_human_principal(&ev.actor) {
                continue;
            }
            return InboxWaitOutcome::Rejected(HUMAN_DENIED_REASON.into());
        }
        let trusted_terminal_actor =
            is_human_principal(&ev.actor) || same_grant_principal(&ev.actor, principal, false);
        if status.eq_ignore_ascii_case(InboxItemStatus::Cancelled.as_str())
            || status.eq_ignore_ascii_case("canceled")
        {
            if trusted_terminal_actor {
                return InboxWaitOutcome::Rejected("cancelled".into());
            }
            continue;
        }
        if status.eq_ignore_ascii_case(InboxItemStatus::Expired.as_str()) && trusted_terminal_actor
        {
            return InboxWaitOutcome::Rejected("inbox approval request expired".into());
        }
    }

    // Wait until any full event page finishes draining before judging a terminal node snapshot,
    // so an atomic `(PutNode, EmitEvent)` resolution is never mistaken for an unverified edit.
    if events.len() >= INBOX_EVENTS_PAGE_LIMIT {
        return InboxWaitOutcome::Pending;
    }

    let Some(n) = node.filter(|n| !n.deleted) else {
        return InboxWaitOutcome::Rejected(format!("inbox node '{inbox_id}' was deleted"));
    };
    let Ok(inbox) = InboxNode::from_node_compat(n) else {
        return InboxWaitOutcome::Rejected(format!("inbox node '{inbox_id}' is malformed"));
    };
    match inbox.status {
        InboxItemStatus::Pending => InboxWaitOutcome::Pending,
        InboxItemStatus::Cancelled => InboxWaitOutcome::Rejected("cancelled".into()),
        InboxItemStatus::Expired => {
            InboxWaitOutcome::Rejected("inbox approval request expired".into())
        }
        other => InboxWaitOutcome::Rejected(format!(
            "inbox node '{inbox_id}' marked '{}' without a verified human {TOOL_ACCESS_RESOLVED_EVENT} event",
            other.as_str()
        )),
    }
}

fn verify_approved_aod_grant(
    store: &dyn StoreBackend,
    inbox_id: &str,
    principal: &str,
    requested_scope: &str,
    is_net: bool,
    approved: &AodApprovedEvent,
) -> Result<ToolGrant, String> {
    let node = store
        .node_get(inbox_id)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("inbox node '{inbox_id}' missing after approval"))?;
    let inbox = InboxNode::from_node_compat(&node)?;
    if inbox.inbox_kind != InboxItemKind::ToolAccessRequest
        || inbox.status != InboxItemStatus::Approved
        || inbox.payload.get("grant_id").and_then(Value::as_str) != Some(approved.grant_id.as_str())
    {
        return Err(format!(
            "inbox node '{inbox_id}' does not match approved grant '{}'",
            approved.grant_id
        ));
    }
    let grant = store
        .try_table_get::<ToolGrant>(approved.grant_id.as_str())?
        .ok_or_else(|| {
            format!(
                "approved ToolGrant '{}' for '{inbox_id}' was not found in {TOOL_GRANTS_TABLE}",
                approved.grant_id
            )
        })?;
    let now_ms = store.now_ms();
    if grant.revoked || grant.expires_at.is_some_and(|exp| exp <= now_ms) {
        return Err(format!(
            "approved ToolGrant '{}' is revoked or expired",
            grant.id
        ));
    }
    if !matches!(ToolGrantEffect::parse(&grant.effect), Ok(ToolGrantEffect::Allow)) {
        return Err(format!(
            "approved ToolGrant '{}' does not have effect 'allow'",
            grant.id
        ));
    }
    if !is_human_principal(&grant.granted_by) {
        return Err(format!(
            "approved ToolGrant '{}' was not granted by a human principal",
            grant.id
        ));
    }
    super::verify_aod_quorum_commits(store, inbox_id, &inbox.payload)?;
    if let Some(ctrl) = tool_access_runner_controller(store, &node)? {
        if !grant.granted_by.trim().eq_ignore_ascii_case(&ctrl) {
            return Err(format!(
                "permission denied: approved ToolGrant '{}' for '{inbox_id}' was granted by '{}', expected controller '{ctrl}'",
                grant.id, grant.granted_by
            ));
        }
    }
    if !same_grant_principal(&grant.principal, principal, false) {
        return Err(format!(
            "approved ToolGrant '{}' principal '{}' does not match '{principal}'",
            grant.id, grant.principal
        ));
    }
    let scope_ok = if is_net && approved.decision == AoDDecision::Amend {
        grant.scope == approved.event_scope
            && parse_net_scope_pattern(&grant.scope)
                .and_then(|p| normalize_net_grant_target(&p).ok())
                .is_some_and(|norm| grant.scope == format!("net:{norm}"))
    } else {
        grant.scope == requested_scope && grant.scope == approved.event_scope
    };
    if !scope_ok {
        return Err(format!(
            "approved ToolGrant '{}' scope '{}' does not match expected scope '{requested_scope}'",
            grant.id, grant.scope
        ));
    }
    Ok(grant)
}

async fn request_aod_via_store_inbox(
    store: &Arc<dyn StoreBackend>,
    store_alias: &str,
    session_grants: &SessionGrantCache,
    principal: &str,
    req: &NormalizedAodRequest,
    gi: &GetInput,
    ctx_cancel: Option<&CancellationToken>,
) -> Result<Value, String> {
    if gi.cancel_token().is_some_and(CancellationToken::is_cancelled)
        || ctx_cancel.is_some_and(CancellationToken::is_cancelled)
    {
        return Err(anti_circumvention_hard_denial("request_tool_access cancelled"));
    }
    let started = Instant::now();
    let timeout = gi
        .aod_wait_timeout()
        .unwrap_or_else(|| Duration::from_millis(DEFAULT_INPUT_TIMEOUT_MS));
    let deadline = started + timeout;

    let store_create = store.clone();
    let principal_create = principal.to_string();
    let req_create = req.clone();
    let (inbox_id, since_seq) = tokio::task::spawn_blocking(move || {
        find_or_create_pending_aod_inbox_node(store_create.as_ref(), &principal_create, &req_create)
    })
    .await
    .map_err(|e| format!("tool_access inbox create task failed: {e}"))??;

    let caller = Caller::new(principal);
    let wait_res = wait_for_inbox_resolution_with_policy(
        store,
        InboxWaitOpts {
            caller: &caller,
            inbox_id: &inbox_id,
            since_seq,
            timeout,
            cancel: gi.cancel_token(),
        },
        deadline,
        InboxWaitPolicy {
            timeout_policy: InboxTimeoutPolicy::KeepPending,
            terminal_event_kind: Some(TOOL_ACCESS_RESOLVED_EVENT),
            extra_cancel: ctx_cancel,
        },
        |node, events| evaluate_aod_wait(&inbox_id, principal, &req.scope, node, events),
    )
    .await;

    match wait_res {
        Ok(InboxWaitResult::TimedOut { last_seq }) => {
            Ok(pending_approval_response(&inbox_id, req, last_seq))
        }
        Ok(InboxWaitResult::Resolved(approved)) => {
            let store_verify = store.clone();
            let inbox_verify = inbox_id.clone();
            let principal_verify = principal.to_string();
            let scope_verify = req.scope.clone();
            let is_net = req.is_net();
            let approved_verify = approved.clone();
            let grant = tokio::task::spawn_blocking(move || {
                verify_approved_aod_grant(
                    store_verify.as_ref(),
                    &inbox_verify,
                    &principal_verify,
                    &scope_verify,
                    is_net,
                    &approved_verify,
                )
            })
            .await
            .map_err(|e| {
                anti_circumvention_hard_denial(&format!(
                    "request_tool_access grant verification task failed: {e}"
                ))
            })?
            .map_err(|e| {
                anti_circumvention_hard_denial(&format!("request_tool_access failed: {e}"))
            })?;
            track_persisted_one_shot(session_grants, store_alias, &grant);
            Ok(json!({
                "status": "granted",
                "decision": approved.decision.as_str(),
                "inbox_node_id": inbox_id,
                "grant_id": grant.id,
                "scope": grant.scope,
                "target": grant.target,
                "one_shot": grant.one_shot,
                "expires_at": grant.expires_at,
            }))
        }
        Err(err) if err == HUMAN_DENIED_REASON => Err(anti_circumvention_hard_denial(&err)),
        Err(err) if err == "cancelled" => {
            Err(anti_circumvention_hard_denial("request_tool_access cancelled"))
        }
        Err(err) => Err(anti_circumvention_hard_denial(&format!(
            "request_tool_access failed: {err}"
        ))),
    }
}

fn build_aod_probe_args(
    tool_name: &str,
    action: Option<ResourceAction>,
    target: Option<&str>,
    raw_command: Option<&str>,
) -> Value {
    if action == Some(ResourceAction::Net) {
        return match tool_name {
            "run_shell_command" | "shell" | "bash" => raw_command
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(|| json!({}), |cmd| json!({ "command": scrub_url_userinfo(cmd) })),
            "fetch" | "http_get" | "http_request" | "web_fetch" | "computer_navigate"
            | "computer_session" => target
                .filter(|t| !t.starts_with("*."))
                .map_or_else(|| json!({}), |t| json!({ "url": t })),
            _ => json!({}),
        };
    }
    let Some(t) = target else {
        return json!({});
    };
    match tool_name {
        "run_shell_command" | "shell" | "bash" => json!({ "command": t }),
        "fetch" | "http_get" | "http_request" | "web_fetch" | "computer_navigate"
        | "computer_session" => json!({ "url": t }),
        _ => match action {
            Some(ResourceAction::Exec) => json!({ "command": t }),
            Some(ResourceAction::Net) => json!({ "url": t }),
            Some(ResourceAction::Read | ResourceAction::Write) | None => json!({ "path": t }),
        },
    }
}

fn policy_has_allow_resource_rules_for(
    policy: &crate::policy::ToolPolicy,
    action: Option<ResourceAction>,
) -> bool {
    let matches_action =
        |r: &crate::policy::ResourceScopeRule| action.is_none_or(|a| r.action == a);
    policy.allow_resources.iter().any(matches_action)
        || policy.allow_resource_ceilings.iter().flatten().any(matches_action)
}

fn is_hard_preflight_refusal(code: PreflightRefusalCode) -> bool {
    matches!(
        code,
        PreflightRefusalCode::TaintedTurn
            | PreflightRefusalCode::UntrustedProvenance
            | PreflightRefusalCode::SharedStoreClamped
            | PreflightRefusalCode::Tier3OwnerOnly
            | PreflightRefusalCode::ToolDisabled
            | PreflightRefusalCode::RoleNotAllowed
            | PreflightRefusalCode::PolicyDenyList
            | PreflightRefusalCode::ResourceDenied
            | PreflightRefusalCode::ExplicitDenyGrant
    )
}

fn net_grant_verdict_to_preflight(
    verdict: GrantEvalVerdict,
    scope: &str,
    domain: &str,
) -> Result<Option<Value>, String> {
    match verdict {
        GrantEvalVerdict::ExplicitDeny { reason } => Err(anti_circumvention_hard_denial(&reason)),
        GrantEvalVerdict::Allowed => Ok(Some(json!({
            "status": "already_allowed",
            "scope": scope,
            "target": domain,
        }))),
        GrantEvalVerdict::NoMatch => Ok(None),
    }
}

struct AodPreflightReq<'a> {
    req: &'a NormalizedAodRequest,
    raw_command: Option<&'a str>,
    resolved: &'a ResolvedTurnStore,
    session_grants: &'a SessionGrantCache,
    tracker: &'a Mutex<NetOneShotTracker>,
}

/// Side-effect-free preflight before emitting a blocking human approval prompt:
/// rejects self-escalation and unregistered tools (where a `ToolGrant` can never load a missing
/// plugin), fails fast on hard non-escalatable denials (explicit deny lists/grants, disabled
/// tools, role/provenance/Tier-3 ceilings), and short-circuits with `already_allowed` when the
/// requested action is already permitted, while forwarding every genuinely escalatable
/// policy/resource/one-way gate to human approval.
async fn preflight_aod_in_context(
    ctx: &Context,
    pf: AodPreflightReq<'_>,
) -> Result<Option<Value>, String> {
    let AodPreflightReq { req, raw_command, resolved, session_grants, tracker } = pf;
    let (store, principal, alias) =
        (&resolved.store, resolved.caller.principal.as_str(), resolved.alias.as_str());
    let tool = req.tool.as_str();
    let action = req.action;
    let target = req.target.as_deref();
    let scope = req.scope.as_str();

    if tool == "request_tool_access" {
        return Err(anti_circumvention_hard_denial(
            "request_tool_access is always available and cannot escalate itself",
        ));
    }
    let Some(registered_name) = ctx
        .funcs
        .iter()
        .find_map(|f| (f.is_tool() && f.name.eq_ignore_ascii_case(tool)).then(|| f.name.clone()))
    else {
        return Err(format!(
            "request_tool_access rejected: tool '{tool}' is not registered in this agent session (check [plugins] configuration); human approval cannot load unregistered tools"
        ));
    };

    if req.is_net() {
        let domain = target.ok_or("invalid net target: target cannot be empty")?;
        let net_access = ToolResourceAccess {
            action: ResourceAction::Net,
            raw_target: domain.to_string(),
        };
        let access_policy_opt = ctx
            .extensions
            .get::<ToolAccessPolicy>()
            .map(|ap| ap.for_resolved_store(resolved));
        let (eval_store, eval_cache, eval_principal, now_ms) =
            if let Some(ref access_policy) = access_policy_opt {
                let probe = ToolCall {
                    id: String::new(),
                    name: registered_name.clone(),
                    args: build_aod_probe_args(&registered_name, action, Some(domain), raw_command),
                    signature: None,
                };
                if let PreflightVerdict::WouldRefuse { reason, code, .. } =
                    access_policy.preflight_call_scoped(&read_turn_state(ctx), &probe).await
                {
                    if is_hard_preflight_refusal(code) {
                        return Err(anti_circumvention_hard_denial(&reason));
                    }
                }
                if access_policy.policy.enabled
                    && any_rule_denies_access(
                        &access_policy.policy.deny_resources,
                        &registered_name,
                        &net_access,
                    )
                {
                    return Err(anti_circumvention_hard_denial(&format!(
                        "tool '{registered_name}' target '{domain}' blocked by deny_resources"
                    )));
                }
                let st = access_policy.runtime.store.as_ref().unwrap_or(store);
                let cache = access_policy
                    .runtime
                    .session_grants
                    .as_ref()
                    .unwrap_or(session_grants);
                let rt_p = access_policy.runtime.effective_principal().trim();
                let eff_p = if rt_p.is_empty() { principal } else { rt_p };
                let now = access_policy.runtime.now_ms.unwrap_or_else(|| st.now_ms());
                (st, cache, eff_p, now)
            } else {
                let pol = ctx.tool_policy();
                if pol.enabled
                    && any_rule_denies_access(&pol.deny_resources, &registered_name, &net_access)
                {
                    return Err(anti_circumvention_hard_denial(&format!(
                        "tool '{registered_name}' target '{domain}' blocked by deny_resources"
                    )));
                }
                (store, session_grants, principal, store.now_ms())
            };
        let verdict = eval_net_grants_at(
            Some(eval_store.as_ref()),
            Some((eval_cache, alias)),
            Some((tracker, alias)),
            eval_principal,
            domain,
            now_ms,
            false,
        );
        return net_grant_verdict_to_preflight(verdict, scope, domain);
    }

    let Some(access_policy) = ctx
        .extensions
        .get::<ToolAccessPolicy>()
        .map(|ap| ap.for_resolved_store(resolved))
    else {
        return Ok(None);
    };
    let probe = ToolCall {
        id: String::new(),
        name: registered_name.clone(),
        args: build_aod_probe_args(&registered_name, action, target, raw_command),
        signature: None,
    };
    let extracted = crate::policy::extract_tool_resource_access(&probe);
    let inferred_action = extracted.as_ref().map(|a| a.action).or(action).or_else(|| {
        let sentinel = ToolCall {
            id: String::new(),
            name: registered_name.clone(),
            args: build_aod_probe_args(&registered_name, None, Some("__aod_probe__"), None),
            signature: None,
        };
        crate::policy::extract_tool_resource_access(&sentinel).map(|a| a.action)
    });
    let no_allow_resource_rules =
        !policy_has_allow_resource_rules_for(&access_policy.policy, inferred_action);
    let target_is_glob = matches!(
        inferred_action,
        Some(ResourceAction::Read | ResourceAction::Write | ResourceAction::Net) | None
    ) && target.is_some_and(|t| t.contains(['*', '?', '[']));
    let target_covered = match target {
        Some(_) => no_allow_resource_rules || (!target_is_glob && extracted.is_some()),
        None => no_allow_resource_rules,
    };
    match access_policy.preflight_call_scoped(&read_turn_state(ctx), &probe).await {
        PreflightVerdict::Allowed if target_covered => Ok(Some(json!({
            "status": "already_allowed",
            "scope": scope,
            "target": target,
        }))),
        PreflightVerdict::WouldRefuse { code: PreflightRefusalCode::ResourceDenied, .. }
            if target_is_glob || target.is_none() =>
        {
            Ok(None)
        }
        PreflightVerdict::WouldRefuse { reason, code, .. } if is_hard_preflight_refusal(code) => {
            Err(anti_circumvention_hard_denial(&reason))
        }
        PreflightVerdict::Allowed
        | PreflightVerdict::WouldPrompt { .. }
        | PreflightVerdict::WouldRefuse { .. } => Ok(None),
    }
}

/// Registers the read-only `request_tool_access` AoD escalation tool on `ctx`.
pub fn register_request_tool_access(
    ctx: &mut Context,
    store: impl Into<Arc<dyn StoreBackend>>,
    session_grants: SessionGrantCache,
    principal: impl Into<String>,
    get_input: GetInput,
    tier3_tools: BTreeSet<String>,
) {
    let store: Arc<dyn StoreBackend> = store.into();
    let principal = principal.into();
    let tracker = Arc::new(Mutex::new(NetOneShotTracker::default()));
    let obs_tracker = Arc::clone(&tracker);
    let obs_store = Arc::clone(&store);
    let obs_principal = principal.clone();
    ctx.funcs.retain(|f| f.name != AOD_NET_OBSERVER_FUNC);
    let observer = annotate_contract(
        Func::on(AOD_NET_OBSERVER_FUNC, ["tool.call", "tool.done"], move |inp, _| {
            let tracker = Arc::clone(&obs_tracker);
            let store = obs_store.clone();
            let caller = Caller::raw(obs_principal.clone());
            async move {
                if shell_event_tool_name(&inp.event.kind, &inp.event.payload).is_none() {
                    return Ok(Output::default());
                }
                if let Ok(res) = resolve_turn_store(
                    inp.ctx(),
                    None,
                    Some(&store),
                    &caller,
                    StoreAccessKind::Read,
                ) {
                    observe_shell_event(
                        &tracker,
                        res.store.as_ref(),
                        &res.alias,
                        &inp.event.kind,
                        &inp.event.payload,
                    );
                }
                Ok(Output::default())
            }
        })
        .with_priority(100),
        "Track completed shell calls referencing network hosts so spent one-shot net grants re-prompt on preflight",
        &[],
        &[],
        &[],
        &[],
    )
    .with_meta_field("scope", json!("agent"));
    ctx.func(observer);

    let schema = json!({
        "name": "request_tool_access",
        "description": "Request temporary human approval for a blocked tool or resource target (allow_once, allow_session, amend, or deny).",
        "parameters": {
            "type": "object",
            "properties": {
                "store": { "type": "string", "description": "Optional Store attachment alias (defaults to the active turn's origin Store)." },
                "tool": { "type": "string", "description": "Tool name requested." },
                "action": { "type": "string", "enum": ["read", "write", "exec", "net"] },
                "target": { "type": "string", "description": "Scoped file path, command prefix, or domain (required for action='net': host, '*.suffix', or http(s):// URL)." },
                "command": { "type": "string", "description": "Optional blocked command preview shown to the human reviewer (trimmed, URL userinfo scrubbed, capped at 512 chars)." },
                "reason": { "type": "string", "description": "Why this escalation is needed." },
                "ttl_secs": { "type": "integer", "minimum": 1, "description": "Requested session grant duration in seconds (default 1800; clamped to 1..=14400 for action='net')." }
            },
            "required": ["tool", "reason"]
        }
    });
    let func = Func::tool(schema, move |inp| {
        let store = store.clone();
        let session_grants = session_grants.clone();
        let tracker = Arc::clone(&tracker);
        let principal = principal.clone();
        let gi = get_input.clone();
        let tier3_tools = tier3_tools.clone();
        async move {
            let raw_req: RequestToolAccessArgs = serde_json::from_value(inp.event.payload.clone())
                .map_err(|e| {
                    format!("invalid request_tool_access args: {}", redact_uri_passwords_in_text(&e.to_string()))
                })?;
            let tool = validate_non_empty("tool", &raw_req.tool)?.to_ascii_lowercase();
            let _ = validate_non_empty("reason", &raw_req.reason)?;
            super::check_shared_turn_aod_request(
                inp.ctx(),
                &tool,
                raw_req.action,
                raw_req.target.as_deref(),
                raw_req.command.as_deref(),
            )?;
            let resolved = resolve_turn_store(
                inp.ctx(),
                raw_req.store.as_deref(),
                Some(&store),
                &Caller::raw(&principal),
                StoreAccessKind::Write,
            )?;
            let store = resolved.store.clone();
            let store_alias = resolved.alias.clone();
            let principal = resolved.caller.principal.clone();
            if inp.ctx().is_some_and(|c| is_effectively_tainted(&read_turn_state(c)))
                || crate::rbac::members::is_untrusted_or_revoked_in_store(store.as_ref(), &principal)
            {
                return Err(anti_circumvention_hard_denial(
                    "cannot escalate non-read tools during a tainted turn",
                ));
            }
            if tier3_tools.contains(&tool) || is_tool_tier3_in_store(store.as_ref(), &tool) {
                return Err(anti_circumvention_hard_denial(
                    "Tier 3 owner-only tool cannot be escalated to agents",
                ));
            }

            let (scope, target, ttl_secs) = if raw_req.action == Some(ResourceAction::Net) {
                let domain = normalize_net_grant_target(raw_req.target.as_deref().unwrap_or(""))?;
                (
                    format!("net:{domain}"),
                    Some(domain),
                    Some(clamp_net_ttl_secs(raw_req.ttl_secs)),
                )
            } else {
                (
                    format!("tool:{tool}"),
                    raw_req
                        .target
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    raw_req.ttl_secs,
                )
            };
            let norm_req = NormalizedAodRequest {
                tool,
                action: raw_req.action,
                scope,
                target,
                command: sanitize_aod_command(raw_req.command.as_deref()),
                reason: raw_req.reason,
                ttl_secs,
            };

            if let Some(ctx) = inp.ctx() {
                let snap = light_turn_snapshot(ctx, &ctx.cancel);
                let pf = AodPreflightReq {
                    req: &norm_req,
                    raw_command: raw_req.command.as_deref(),
                    resolved: &resolved,
                    session_grants: &session_grants,
                    tracker: &tracker,
                };
                if let Some(already) = scope_tool_auth_context(
                    snap,
                    preflight_aod_in_context(ctx, pf),
                )
                .await?
                {
                    return Ok(Output::text(already.to_string()));
                }
            } else if norm_req.is_net() {
                let domain = norm_req.target.as_deref().unwrap_or("");
                let verdict = eval_net_grants_at(
                    Some(store.as_ref()),
                    Some((&session_grants, &store_alias)),
                    Some((&tracker, &store_alias)),
                    &principal,
                    domain,
                    store.now_ms(),
                    false,
                );
                if let Some(already) =
                    net_grant_verdict_to_preflight(verdict, &norm_req.scope, domain)?
                {
                    return Ok(Output::text(already.to_string()));
                }
            }

            if gi.is_store_backed() {
                let ctx_cancel = inp.ctx().map(|c| c.cancel.clone());
                let res = request_aod_via_store_inbox(
                    &store,
                    &store_alias,
                    &session_grants,
                    &principal,
                    &norm_req,
                    &gi,
                    ctx_cancel.as_ref(),
                )
                .await?;
                return Ok(Output::text(res.to_string()));
            }

            let cmd_note = norm_req
                .command
                .as_deref()
                .map_or_else(String::new, |c| format!(" Command: {c}."));
            let prompt = format!(
                "Agent '{principal}' requests tool '{}' (action={:?}, target={:?}, ttl_secs={:?}).{cmd_note} Reason: {}. Choose allow_once | allow_session | amend | deny.",
                norm_req.tool,
                norm_req.action.map(ResourceAction::as_str),
                norm_req.target.as_deref(),
                norm_req.ttl_secs,
                norm_req.reason
            );
            let input_req = InputRequest {
                prompt,
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "decision": {
                            "type": "string",
                            "enum": AOD_CHOICES
                        },
                        "amended_target": { "type": "string" },
                        "ttl_secs": { "type": "integer", "minimum": 1 }
                    },
                    "required": ["decision"]
                })),
                accept_media: None,
                timeout_ms: None,
            };

            match run_get_input(input_req, inp, gi.input_handler()).await {
                Ok(out) => {
                    let resp: InputResponse = serde_json::from_str(out.as_text().unwrap_or("{}"))
                        .map_err(|e| format!("invalid AoD input response: {e}"))?;
                    let payload = parse_aod_input_value(&resp.value)?;
                    let decision = AoDDecision::parse(&payload.decision)?;
                    let (eff_scope, eff_target) = resolve_aod_scope_and_target(
                        norm_req.is_net(),
                        &norm_req.scope,
                        norm_req.target.as_deref(),
                        decision,
                        payload.amended_target.as_deref(),
                    )?;
                    let eff_ttl = payload.ttl_secs.or(norm_req.ttl_secs);
                    let res = record_aod_grant(
                        store.as_ref(),
                        &store_alias,
                        &session_grants,
                        AodGrantParams {
                            principal: &principal,
                            scope: &eff_scope,
                            target: eff_target.as_deref(),
                            is_net: norm_req.is_net(),
                            decision,
                            ttl_secs: eff_ttl,
                            reason: &norm_req.reason,
                        },
                    )?;
                    Ok(Output::text(res.to_string()))
                }
                Err(err) if err == NO_TTY => {
                    let (inbox_id, since_seq) =
                        persist_aod_inbox_node(store.as_ref(), &principal, &norm_req)?;
                    Ok(Output::text(
                        pending_approval_response(&inbox_id, &norm_req, since_seq).to_string(),
                    ))
                }
                Err(err) => Err(anti_circumvention_hard_denial(&format!(
                    "request_tool_access failed: {err}"
                ))),
            }
        }
    })
    .with_door(DoorClass::Read);
    register_turn_tool(ctx, func);
}
