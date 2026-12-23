//! Dynamic Access-on-Demand (`request_tool_access`), runtime `ToolGrant` evaluation,
//! `Inbox` fallback/resolution, and workspace `OneWay` reversibility classification.

use impromptu_turn::{ContextTurnExt, ContextToolExt, FuncToolExt};
use super::{
    ensure_tool_grant_table, grant_tool_access, list_active_tool_grants, tool_node_id,
    GrantToolAccessReq, PreflightRefusalCode, PreflightVerdict, ToolAccessPolicy, ToolGrant,
    ToolGrantEffect, TIER3_OWNER_ONLY_TAG,
};
use crate::elevations::{eval_rbac_runtime_allow_at, RuntimeAllowEval};
use crate::inbox::{
    create_inbox_node_and_emit, InboxCreateSpec, InboxItemKind, InboxItemStatus, InboxNode,
    INBOX_KIND_TOOL_ACCESS_REQUEST, INBOX_NODE_KIND,
};
use impromptu_shell::path_guard::{extract_shell_clauses, tokenize_clause, unquote_word};
use impromptu_core::{lock_or_recover, Context, Func, Output};
use crate::input::{run_get_input, GetInput, InputRequest, InputResponse, NO_TTY};
use crate::policy::{
    anti_circumvention_denial, has_unquoted_redirection_or_unclosed_quote, ResourceAction,
    ResourceScopeRule, ResourceTarget, RuntimeAllowFn, RuntimeGrantQuery, ToolResourceAccess,
};
use impromptu_turn::DoorClass;
use impromptu_store::{
    human_caller, next_numbered_id, validate_id, validate_non_empty, Caller, CommitOp,
    Precondition, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AoDDecision {
    AllowOnce,
    AllowSession,
    Amend,
    Deny,
}

impl AoDDecision {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionGrant {
    pub principal: String,
    pub scope: String,
    pub target: Option<String>,
    pub one_shot: bool,
    pub consumed: bool,
}

pub type SessionGrantCache = Arc<Mutex<Vec<SessionGrant>>>;

pub fn new_session_grant_cache() -> SessionGrantCache {
    Arc::new(Mutex::new(Vec::new()))
}

fn target_matches_access(
    action: ResourceAction,
    pattern: &str,
    tool_name: &str,
    acc: &ToolResourceAccess,
) -> bool {
    let target = match action {
        ResourceAction::Read | ResourceAction::Write => {
            ResourceTarget::Path { pattern: pattern.to_string() }
        }
        ResourceAction::Exec => ResourceTarget::CommandPrefix { prefix: pattern.to_string() },
        ResourceAction::Net => ResourceTarget::Domain { pattern: pattern.to_string() },
    };
    let rule = ResourceScopeRule { action, target, tool: Some(tool_name.to_string()) };
    rule.validate().is_ok() && rule.matches(tool_name, acc, true)
}

pub(crate) fn grant_matches_query(
    scope: &str,
    target: Option<&str>,
    q: &RuntimeGrantQuery<'_>,
) -> bool {
    let raw_scope = scope.trim();
    // Parse ResourceScopeRule directly without lowercasing so case-sensitive paths are preserved.
    if let Ok(rule) = ResourceScopeRule::parse(raw_scope) {
        return q.resource.is_some_and(|acc| rule.matches(&q.call.name, acc, true));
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
        Some(pat) => q.resource.is_some_and(|acc| target_matches_access(acc.action, pat, &q.call.name, acc)),
    }
}

pub(crate) fn is_tool_tier3_in_store(store: &Store, tool_name: &str) -> bool {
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

fn active_grants_for_principal(
    store: &Store,
    principal: &str,
    now_ms: i64,
) -> Result<Vec<impromptu_store::VersionedRow<ToolGrant>>, String> {
    let p = principal.trim();
    let mut rows = list_active_tool_grants(store, Some(p), now_ms)?;
    if let Some(bare) = p.strip_prefix("agent:") {
        rows.extend(list_active_tool_grants(store, Some(bare), now_ms)?);
    } else if !p.is_empty() && !p.contains(':') {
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

/// Checks only persisted explicit `Deny` [`ToolGrant`]s for `(principal, q)` at `now_ms`.
pub(crate) fn check_explicit_deny_tool_grant(
    store: &Store,
    principal: &str,
    q: &RuntimeGrantQuery<'_>,
    now_ms: i64,
) -> Option<String> {
    let rows = match active_grants_for_principal(store, principal, now_ms) {
        Ok(r) => r,
        Err(err) => {
            return Some(format!(
                "failed to query active tool grants (fail closed): {err}"
            ));
        }
    };
    for row in rows {
        if grant_matches_query(&row.scope, row.target.as_deref(), q)
            && matches!(ToolGrantEffect::parse(&row.effect), Ok(ToolGrantEffect::Deny))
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
/// `Deny` grants always win over `Allow`. When `consume_one_shot` is `false`, `allow_once` session
/// grants are checked without setting `consumed = true`.
pub(crate) fn eval_tool_grants_at(
    store: Option<&Store>,
    session_grants: Option<&SessionGrantCache>,
    principal: &str,
    q: &RuntimeGrantQuery<'_>,
    now_ms: i64,
    consume_one_shot: bool,
) -> GrantEvalVerdict {
    let mut matched_allow = false;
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
            if !grant_matches_query(&row.scope, row.target.as_deref(), q) {
                continue;
            }
            match ToolGrantEffect::parse(&row.effect) {
                Ok(ToolGrantEffect::Deny) => {
                    return GrantEvalVerdict::ExplicitDeny {
                        reason: format!(
                            "explicit deny ToolGrant '{}' blocks '{}' for '{}'",
                            row.id,
                            q.call.name,
                            principal.trim()
                        ),
                    };
                }
                Ok(ToolGrantEffect::Allow) => matched_allow = true,
                Err(_) => {}
            }
        }
    }
    if matched_allow {
        return GrantEvalVerdict::Allowed;
    }
    if let Some(cache) = session_grants {
        let mut guard = lock_or_recover(cache);
        for g in guard.iter_mut() {
            if g.consumed || !g.principal.eq_ignore_ascii_case(principal.trim()) {
                continue;
            }
            if grant_matches_query(&g.scope, g.target.as_deref(), q) {
                if g.one_shot && consume_one_shot {
                    g.consumed = true;
                }
                return GrantEvalVerdict::Allowed;
            }
        }
    }
    GrantEvalVerdict::NoMatch
}

/// Evaluates active persisted [`ToolGrant`]s and session/one-shot grants for a tool call.
///
/// Never grants Tier 3 (`tier3_owner_only`) tools; `Deny` grants always win over `Allow`.
pub fn eval_tool_grants(
    store: &Store,
    session_grants: Option<&SessionGrantCache>,
    principal: &str,
    q: &RuntimeGrantQuery<'_>,
) -> bool {
    matches!(
        eval_rbac_runtime_allow_at(
            Some(store),
            session_grants,
            None,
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
    store: Store,
    session_grants: Option<SessionGrantCache>,
    principal: impl Into<String>,
) -> RuntimeAllowFn {
    let principal = principal.into();
    Arc::new(move |q| eval_tool_grants(&store, session_grants.as_ref(), &principal, q))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RequestToolAccessArgs {
    pub tool: String,
    #[serde(default)]
    pub action: Option<ResourceAction>,
    #[serde(default)]
    pub target: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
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

struct AodGrantParams<'a> {
    principal: &'a str,
    scope: &'a str,
    target: Option<&'a str>,
    decision: AoDDecision,
    ttl_secs: Option<u64>,
    reason: &'a str,
}

fn record_aod_grant(
    store: &Store,
    session_grants: &SessionGrantCache,
    p: AodGrantParams<'_>,
) -> Result<Value, String> {
    let AodGrantParams { principal, scope, target, decision, ttl_secs, reason } = p;
    match decision {
        AoDDecision::Deny => Err(anti_circumvention_denial("human denied request_tool_access")),
        AoDDecision::AllowOnce => {
            lock_or_recover(session_grants).push(SessionGrant {
                principal: principal.to_string(),
                scope: scope.to_string(),
                target: target.map(str::to_string),
                one_shot: true,
                consumed: false,
            });
            Ok(json!({
                "status": "granted",
                "decision": "allow_once",
                "scope": scope,
                "target": target,
                "one_shot": true,
            }))
        }
        AoDDecision::AllowSession | AoDDecision::Amend => {
            let effective_ttl = ttl_secs.unwrap_or(1800).max(1);
            let row = grant_tool_access(
                store,
                &human_caller(),
                GrantToolAccessReq {
                    id: None,
                    principal: principal.to_string(),
                    scope: scope.to_string(),
                    target: target.map(str::to_string),
                    effect: Some(ToolGrantEffect::Allow),
                    reason: Some(reason.to_string()),
                    ttl_ms: Some((effective_ttl as i64).saturating_mul(1000)),
                },
            )?;
            Ok(json!({
                "status": "granted",
                "decision": if decision == AoDDecision::Amend { "amend" } else { "allow_session" },
                "grant_id": row.id,
                "scope": row.scope,
                "target": row.target,
                "expires_at": row.expires_at,
            }))
        }
    }
}

fn persist_aod_inbox_node(
    store: &Store,
    principal: &str,
    scope: &str,
    req: &RequestToolAccessArgs,
) -> Result<String, String> {
    let (inbox_id, _) = create_inbox_node_and_emit(
        store,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: principal.to_string(),
            event_kind: "tool_access.requested".to_string(),
            event_actor: principal.to_string(),
            handles: vec!["role:human".into(), format!("agent:{principal}")],
        },
        |_id| {
            json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "blocked_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": "pending",
                "principal": principal,
                "tool": req.tool,
                "scope": scope,
                "action": req.action,
                "target": req.target,
                "reason": req.reason,
                "ttl_secs": req.ttl_secs,
                "choices": ["allow_once", "allow_session", "amend", "deny"],
            })
        },
    )?;
    Ok(inbox_id)
}

fn validate_inbox_aod_scope(store: &Store, scope: &str, tool_hint: Option<&str>) -> Result<String, String> {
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
        return Ok(clean.to_string());
    }
    Err(format!("invalid inbox tool_access scope '{clean}'"))
}

/// Resolves a pending `kind = "inbox"` tool-access approval node atomically into a persisted [`ToolGrant`].
pub fn resolve_tool_access_inbox_node(
    store: &Store,
    caller: &Caller,
    inbox_node_id: &str,
    decision: AoDDecision,
    amended_target: Option<&str>,
    ttl_secs: Option<u64>,
) -> Result<Value, String> {
    if !caller.is_human() {
        return Err(format!(
            "permission denied: caller '{}' cannot resolve tool_access inbox node",
            caller.principal
        ));
    }
    let node = store
        .node_get(inbox_node_id)?
        .ok_or_else(|| format!("inbox node '{inbox_node_id}' not found"))?;
    if !node.has_tag(INBOX_NODE_KIND) || node.has_tag("task") {
        return Err(format!("node '{inbox_node_id}' is not an inbox approval node"));
    }
    let mut inbox = InboxNode::from_node_compat(&node)?;
    if inbox.inbox_kind != InboxItemKind::ToolAccessRequest {
        return Err(format!("inbox node '{inbox_node_id}' is not a tool_access_request"));
    }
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
    let scope = validate_inbox_aod_scope(
        store,
        raw_scope,
        inbox.payload.get("tool").and_then(Value::as_str),
    )?;
    let target = amended_target
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| inbox.payload.get("target").and_then(Value::as_str))
        .map(str::to_string);
    let reason = inbox
        .payload
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("approved via inbox")
        .to_string();

    if decision == AoDDecision::Deny {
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
                kind: "tool_access.resolved".into(),
                actor: caller.principal.clone(),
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
        return Ok(json!({ "status": "denied", "inbox_node_id": inbox_node_id }));
    }

    ensure_tool_grant_table(store)?;
    let now = store.now_ms();
    let existing: Vec<String> =
        store.try_table_list::<ToolGrant>()?.into_iter().map(|g| g.id).collect();
    let grant_id = next_numbered_id("grant", existing.iter().map(String::as_str));
    let ttl_ms = match decision {
        AoDDecision::AllowOnce => 60_000i64,
        AoDDecision::AllowSession | AoDDecision::Amend => {
            let secs = ttl_secs
                .or_else(|| inbox.payload.get("ttl_secs").and_then(Value::as_u64))
                .unwrap_or(1800)
                .max(1);
            (secs as i64).saturating_mul(1000)
        }
        AoDDecision::Deny => unreachable!(),
    };
    let grant = ToolGrant {
        id: grant_id.clone(),
        principal,
        scope,
        target,
        effect: ToolGrantEffect::Allow.as_str().to_string(),
        granted_by: caller.principal.trim().to_string(),
        reason: Some(reason),
        expires_at: Some(now.saturating_add(ttl_ms)),
        revoked: false,
        created_at: now,
    };
    inbox.payload.insert("grant_id".into(), json!(grant_id));
    let (next_tags, next_body) =
        inbox.transition_tags_and_body(&node.tags, InboxItemStatus::Approved)?;
    let ops = [
        CommitOp::PutNode {
            id: Some(inbox_node_id.to_string()),
            tags: next_tags,
            owner: node.owner.clone(),
            body: next_body.clone(),
        },
        CommitOp::table_put(&caller.principal, &grant, false)?,
        CommitOp::EmitEvent {
            kind: "tool_access.resolved".into(),
            actor: caller.principal.clone(),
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
    Ok(json!({
        "status": "approved",
        "grant_id": grant.id,
        "expires_at": grant.expires_at,
    }))
}

fn build_aod_probe_args(
    tool_name: &str,
    action: Option<ResourceAction>,
    target: Option<&str>,
) -> Value {
    let Some(t) = target else {
        return json!({});
    };
    match tool_name {
        "run_shell_command" | "shell" | "bash" => json!({ "command": t }),
        "fetch" | "http_get" | "http_request" | "web_fetch" => json!({ "url": t }),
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

/// Side-effect-free preflight before emitting a blocking human approval prompt:
/// rejects self-escalation and unregistered tools (where a `ToolGrant` can never load a missing
/// plugin), fails fast on hard non-escalatable denials (explicit deny lists/grants, disabled
/// tools, role/provenance/Tier-3 ceilings), and short-circuits with `already_allowed` when the
/// requested action is already permitted, while forwarding every genuinely escalatable
/// policy/resource/one-way gate to human approval.
async fn preflight_aod_in_context(
    ctx: &Context,
    tool: &str,
    action: Option<ResourceAction>,
    target: Option<&str>,
    scope: &str,
) -> Result<Option<Value>, String> {
    if tool == "request_tool_access" {
        return Err(anti_circumvention_denial(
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
    let Some(access_policy) = ctx.extensions.get::<ToolAccessPolicy>() else {
        return Ok(None);
    };
    let probe = impromptu_turn::ToolCall {
        id: String::new(),
        name: registered_name.clone(),
        args: build_aod_probe_args(&registered_name, action, target),
        signature: None,
    };
    let extracted = crate::policy::extract_tool_resource_access(&probe);
    let inferred_action = extracted.as_ref().map(|a| a.action).or(action).or_else(|| {
        let sentinel = impromptu_turn::ToolCall {
            id: String::new(),
            name: registered_name.clone(),
            args: build_aod_probe_args(&registered_name, None, Some("__aod_probe__")),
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
    match access_policy.preflight_call(&ctx.turn_state(), &probe).await {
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
        PreflightVerdict::WouldRefuse {
            reason,
            code:
                PreflightRefusalCode::TaintedTurn
                | PreflightRefusalCode::UntrustedProvenance
                | PreflightRefusalCode::Tier3OwnerOnly
                | PreflightRefusalCode::ToolDisabled
                | PreflightRefusalCode::RoleNotAllowed
                | PreflightRefusalCode::PolicyDenyList
                | PreflightRefusalCode::ResourceDenied
                | PreflightRefusalCode::ExplicitDenyGrant,
            ..
        } => Err(if reason.starts_with("[tool_policy]") {
            reason
        } else {
            anti_circumvention_denial(&reason)
        }),
        PreflightVerdict::Allowed
        | PreflightVerdict::WouldPrompt { .. }
        | PreflightVerdict::WouldRefuse { .. } => Ok(None),
    }
}

/// Registers the read-only `request_tool_access` AoD escalation tool on `ctx`.
pub fn register_request_tool_access(
    ctx: &mut Context,
    store: Store,
    session_grants: SessionGrantCache,
    principal: impl Into<String>,
    get_input: GetInput,
    tier3_tools: BTreeSet<String>,
) {
    let principal = principal.into();
    let schema = json!({
        "name": "request_tool_access",
        "description": "Request temporary human approval for a blocked tool or resource target (allow_once, allow_session, amend, or deny).",
        "parameters": {
            "type": "object",
            "properties": {
                "tool": { "type": "string", "description": "Tool name requested." },
                "action": { "type": "string", "enum": ["read", "write", "exec", "net"] },
                "target": { "type": "string", "description": "Scoped file path, command prefix, or domain." },
                "reason": { "type": "string", "description": "Why this escalation is needed." },
                "ttl_secs": { "type": "integer", "minimum": 1 }
            },
            "required": ["tool", "reason"]
        }
    });
    let func = Func::tool(schema, move |inp| {
        let store = store.clone();
        let session_grants = session_grants.clone();
        let principal = principal.clone();
        let gi = get_input.clone();
        let tier3_tools = tier3_tools.clone();
        async move {
            let req: RequestToolAccessArgs = serde_json::from_value(inp.event.payload.clone())
                .map_err(|e| format!("invalid request_tool_access args: {e}"))?;
            let tool = validate_non_empty("tool", &req.tool)?.to_ascii_lowercase();
            let _ = validate_non_empty("reason", &req.reason)?;
            if inp.ctx().is_some_and(|c| c.turn_state().tainted) {
                return Err(anti_circumvention_denial(
                    "cannot escalate non-read tools during a tainted turn",
                ));
            }
            if tier3_tools.contains(&tool) || is_tool_tier3_in_store(&store, &tool) {
                return Err(anti_circumvention_denial(
                    "Tier 3 owner-only tool cannot be escalated to agents",
                ));
            }

            let scope = format!("tool:{tool}");
            let tgt_str = req.target.as_deref().map(str::trim).filter(|s| !s.is_empty());
            if let Some(ctx) = inp.ctx() {
                if let Some(already) =
                    preflight_aod_in_context(ctx, &tool, req.action, tgt_str, &scope).await?
                {
                    return Ok(Output::text(already.to_string()));
                }
            }
            let prompt = format!(
                "Agent '{principal}' requests tool '{tool}' (action={:?}, target={:?}, ttl_secs={:?}). Reason: {}. Choose allow_once | allow_session | amend | deny.",
                req.action.map(ResourceAction::as_str),
                tgt_str,
                req.ttl_secs,
                req.reason
            );
            let input_req = InputRequest {
                prompt,
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "decision": {
                            "type": "string",
                            "enum": ["allow_once", "allow_session", "amend", "deny"]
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
                    let resp: InputResponse = serde_json::from_str(
                        out.as_text().unwrap_or("{}"),
                    )
                    .map_err(|e| format!("invalid AoD input response: {e}"))?;
                    let payload = parse_aod_input_value(&resp.value)?;
                    let decision = AoDDecision::parse(&payload.decision)?;
                    let eff_target = payload
                        .amended_target
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or(tgt_str);
                    let eff_ttl = payload.ttl_secs.or(req.ttl_secs);
                    let res = record_aod_grant(
                        &store,
                        &session_grants,
                        AodGrantParams {
                            principal: &principal,
                            scope: &scope,
                            target: eff_target,
                            decision,
                            ttl_secs: eff_ttl,
                            reason: &req.reason,
                        },
                    )?;
                    Ok(Output::text(res.to_string()))
                }
                Err(err) if err == NO_TTY => {
                    let inbox_id = persist_aod_inbox_node(&store, &principal, &scope, &req)?;
                    Ok(Output::text(
                        json!({
                            "status": "pending_human_approval",
                            "inbox_node_id": inbox_id,
                            "scope": scope,
                            "target": tgt_str,
                        })
                        .to_string(),
                    ))
                }
                Err(err) => Err(anti_circumvention_denial(&format!(
                    "request_tool_access failed: {err}"
                ))),
            }
        }
    })
    .with_door(DoorClass::Read);
    ctx.tool(func);
}

/// Deterministic reversibility classifier for workspace `OneWay` shell commands.
pub fn workspace_one_way_is_reversible(cmd: &str) -> bool {
    const SAFE_CMDS: &[&str] = &[
        "ls", "pwd", "cat", "head", "tail", "wc", "which", "echo", "stat", "file",
    ];
    const SAFE_MULTI: &[&str] = &[
        "git status",
        "git diff",
        "git log",
        "git show",
        "cargo check",
        "cargo test",
        "bazel test",
        "bazel query",
    ];
    const UNSAFE_GIT_FLAGS: &[&str] = &[
        "--output",
        "--ext-diff",
        "-c",
        "--exec-path",
        "--git-dir",
        "--work-tree",
    ];
    if has_unquoted_redirection_or_unclosed_quote(cmd) {
        return false;
    }
    let (clauses, nested) = extract_shell_clauses(cmd);
    if clauses.is_empty() || !nested.is_empty() {
        return false;
    }
    clauses.into_iter().all(|clause| {
        let words: Vec<String> = tokenize_clause(clause)
            .into_iter()
            .map(|w| unquote_word(&w))
            .filter(|w| !w.is_empty())
            .collect();
        let Some(first) = words.first().map(String::as_str) else {
            return false;
        };
        if SAFE_CMDS.contains(&first) {
            return true;
        }
        let Some(second) = words.get(1).map(String::as_str) else {
            return false;
        };
        if !SAFE_MULTI.contains(&format!("{first} {second}").as_str()) {
            return false;
        }
        if first == "git" {
            for arg in &words[2..] {
                if UNSAFE_GIT_FLAGS.iter().any(|f| {
                    arg == f
                        || arg.starts_with(&format!("{f}="))
                        || (*f == "-c" && arg.starts_with("-c") && !arg.starts_with("--"))
                }) {
                    return false;
                }
            }
        }
        true
    })
}
