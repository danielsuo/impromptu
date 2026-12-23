//! Audited, time-boxed [`Elevation`] grants and the agent-scope [`Elevations`] capability group
//! stored in `Store` (`"elevations"`) and integrated with [`TrustedContext`] and [`RuntimeAllowFn`].
//!
//! Actors run least-privilege by default and temporarily unlock sensitive tools or Store scopes
//! via an explicit CAS-guarded lifecycle (`Pending` -> `Active` -> `Dropped` | `Expired`),
//! optional lead `self_serve_groups`, single-use `(target_agent, target_host, action)` one-shot
//! delegations (`<= 30m`), and periodic `cron.tick` expiry sweeps. Every state transition emits an
//! atomic Store audit event (`elevation.*`).

use crate::inbox::{
    InboxItemKind, InboxItemStatus, InboxNode, InboxSubjectEdge, INBOX_KIND_ELEVATION_REQUEST,
};
use crate::rbac::{InstructionProvenance, TenancyMode, TrustedContext};
use crate::tool_access::tool_access_aod::{
    eval_tool_grants_at, is_tool_tier3_in_store, GrantEvalVerdict, SessionGrantCache,
};
use crate::policy::{RuntimeAllowFn, RuntimeGrantQuery};
use impromptu_turn::DoorClass;
use impromptu_store::{
    next_numbered_id, store_table, Caller, CommitOp, Filter, Handle, Precondition, SqlVal, Store,
    StoreRecord, TableQuery, VersionedRow,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

#[path = "elevations_capability.rs"]
mod capability;
pub use capability::{ElevationClock, Elevations};

pub const ELEVATIONS_NAME: &str = "elevations";
pub const ELEVATIONS_TABLE: &str = "elevations";
pub const ELEVATIONS_POLICY_NODE_ID: &str = "policy:elevations";
pub const MAX_ELEVATION_TTL_MS: i64 = 4 * 60 * 60 * 1000; // 4 hours hard ceiling
pub const DEFAULT_ELEVATION_TTL_MS: i64 = 30 * 60 * 1000; // 30 minutes default
pub const MAX_ONE_SHOT_ELEVATION_TTL_MS: i64 = 30 * 60 * 1000; // 30 minutes one-shot ceiling
pub const DEFAULT_ONE_SHOT_ELEVATION_TTL_MS: i64 = 10 * 60 * 1000; // 10 minutes one-shot default
pub const DEFAULT_ONE_SHOT_POWER_GROUP: &str = "ops_deploy";

pub const ELEVATION_REQUEST_TOOL: &str = "elevation_request";
pub const ELEVATION_DROP_TOOL: &str = "elevation_drop";
pub const ELEVATION_LIST_TOOL: &str = "elevation_list";
const CITED_MESSAGE_TAG: &str = "message";
const RESERVED_PRINCIPAL_TOKENS: &[&str] =
    &["store", "system", "plugin", "agent", "role", "human"];

pub const ELEVATION_REQUESTED_EVENT: &str = "elevation.requested";
pub const ELEVATION_APPROVED_EVENT: &str = "elevation.approved";
pub const ELEVATION_DROPPED_EVENT: &str = "elevation.dropped";
pub const ELEVATION_EXPIRED_EVENT: &str = "elevation.expired";
pub const ELEVATION_CONSUMED_EVENT: &str = "elevation.consumed";
pub const ELEVATION_POLICY_UPDATED_EVENT: &str = "elevation.policy_updated";
pub const EVENT_CRON_TICK: &str = "cron.tick";
pub const EVENT_MODEL_SWAP: &str = "model.swap";

fn default_true() -> bool {
    true
}

pub(crate) fn default_lead_roles() -> BTreeSet<String> {
    BTreeSet::from(["lead".to_string()])
}

fn default_ttl_ms() -> i64 {
    DEFAULT_ELEVATION_TTL_MS
}

fn default_one_shot_ttl_ms() -> i64 {
    DEFAULT_ONE_SHOT_ELEVATION_TTL_MS
}

pub(super) fn validate_token<'a>(field: &str, raw: &'a str) -> Result<&'a str, String> {
    let clean = raw.trim();
    if clean.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if clean == "*" || clean.contains('*') {
        return Err(format!("{field} '{clean}' must not contain wildcards"));
    }
    if clean.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "{field} '{clean}' must not contain whitespace or control characters"
        ));
    }
    Ok(clean)
}

pub(crate) fn is_reserved_principal_token(raw: &str) -> bool {
    raw.eq_ignore_ascii_case(impromptu_store::STORE_PRINCIPAL)
        || RESERVED_PRINCIPAL_TOKENS
            .iter()
            .any(|tok| raw.eq_ignore_ascii_case(tok))
}

/// True for any empty, reserved, or non-`human:` schemed principal (`agent:*`, `plugin:*`,
/// `role:*`, `system:*`, `store:*`, arbitrary `<scheme>:*`, or nested `human:<scheme>:*`).
pub(crate) fn is_non_human_principal(principal: &str) -> bool {
    let p = principal.trim();
    if p.is_empty() {
        return true;
    }
    if let Some(bare) = p.strip_prefix("human:") {
        return bare.is_empty() || bare.contains(':') || is_reserved_principal_token(bare);
    }
    p.contains(':') || is_reserved_principal_token(p)
}

/// Canonicalizes an agent principal (`"agent:<bare>"` or bare `"<bare>"`) to `"agent:<bare>"`,
/// rejecting reserved principals and any non-`agent:` or nested `<scheme>:*` (`role:*`, `human:*`,
/// `plugin:*`, `agent:role:*`, etc.).
pub(crate) fn canonicalize_agent_principal(field: &str, raw: &str) -> Result<String, String> {
    let clean = validate_token(field, raw)?;
    let bare = clean.strip_prefix("agent:").unwrap_or(clean);
    if bare.is_empty() || bare.contains(':') || is_reserved_principal_token(bare) {
        return Err(format!(
            "{field} '{clean}' must be a valid agent principal ('agent:<name>' or '<name>')"
        ));
    }
    Ok(format!("agent:{bare}"))
}

/// Compares two agent principals across bare (`"worker1"`) and canonical (`"agent:worker1"`) forms
/// without ever equating human/plugin/role/reserved principals.
pub(crate) fn same_agent_principal(a: &str, b: &str) -> bool {
    let (Ok(ca), Ok(cb)) = (
        canonicalize_agent_principal("principal", a),
        canonicalize_agent_principal("principal", b),
    ) else {
        return false;
    };
    ca == cb
}

/// Compares two principals, treating `"alice"` and `"human:alice"` as the same human identity
/// while keeping distinct or non-human principals strictly separate.
pub(crate) fn same_human_or_exact_principal(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    !is_non_human_principal(a)
        && !is_non_human_principal(b)
        && a.strip_prefix("human:").unwrap_or(a) == b.strip_prefix("human:").unwrap_or(b)
}

pub(crate) fn tenancy_has_human_owner(tenancy: &TenancyMode, principal: &str) -> bool {
    let p = principal.trim();
    if is_non_human_principal(p) {
        return false;
    }
    let bare = p.strip_prefix("human:").unwrap_or(p);
    tenancy.is_owner(p) || tenancy.is_owner(bare) || tenancy.is_owner(&format!("human:{bare}"))
}

/// True iff `ctx` is a direct `Directive` issued and acted upon by a human board `Owner`.
pub fn is_human_owner_directive(ctx: &TrustedContext) -> bool {
    ctx.is_owner_directive()
        && !is_non_human_principal(ctx.acting_principal())
        && !is_non_human_principal(ctx.initiating_principal())
}

pub(crate) fn normalize_role_name(raw: &str) -> Result<String, String> {
    let clean = raw.trim().to_ascii_lowercase();
    let stripped = clean.strip_prefix("role:").unwrap_or(&clean);
    if stripped.contains(':') {
        return Err(format!("role '{clean}' must not contain ':'"));
    }
    validate_token("role", stripped)?;
    Ok(stripped.to_string())
}

/// Typed capability bundle unlocked by an [`Elevation`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerGroup {
    ShellAndFiles,
    KanbanWrites,
    ChannelsAdmin,
    BoardConfig,
    RosterAdmin,
    Custom(String),
}

impl PowerGroup {
    pub fn as_key(&self) -> String {
        match self {
            Self::ShellAndFiles => "shell_and_files".into(),
            Self::KanbanWrites => "kanban_writes".into(),
            Self::ChannelsAdmin => "channels_admin".into(),
            Self::BoardConfig => "board_config".into(),
            Self::RosterAdmin => "roster_admin".into(),
            Self::Custom(s) => format!("custom:{}", s.trim()),
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key.trim() {
            "shell_and_files" => Self::ShellAndFiles,
            "kanban_writes" => Self::KanbanWrites,
            "channels_admin" => Self::ChannelsAdmin,
            "board_config" => Self::BoardConfig,
            "roster_admin" => Self::RosterAdmin,
            other => Self::Custom(other.strip_prefix("custom:").unwrap_or(other).to_string()),
        }
    }

    /// Strict boundary parser rejecting empty, wildcard, and malformed group identifiers.
    pub fn parse_key(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let body = trimmed.strip_prefix("custom:").unwrap_or(trimmed);
        validate_token("power_group", body)?;
        Ok(Self::from_key(trimmed))
    }

    /// Returns whether this power group may cover a given tool name (when no narrower `scopes`
    /// filter restricts it further).
    pub fn matches_tool(&self, tool_name: &str) -> bool {
        match self {
            Self::ShellAndFiles => matches!(
                tool_name,
                "run_shell_command" | "edit_file" | "read_file" | "glob" | "grep" | "fs_watch"
            ),
            Self::KanbanWrites => tool_name.starts_with("task_") || tool_name.starts_with("goal_"),
            Self::ChannelsAdmin => tool_name.starts_with("channel_"),
            Self::BoardConfig => tool_name.starts_with("board_config_"),
            Self::RosterAdmin => matches!(
                tool_name,
                "agent_spawn"
                    | "agent_start"
                    | "agent_stop"
                    | "agent_reload"
                    | "agent_upsert"
                    | "model_swap"
                    | "add_agent"
                    | "set_model"
                    | "retire_idle_agent"
                    | "pm_kill_worker"
            ),
            Self::Custom(prefix) => !prefix.is_empty() && tool_name == prefix,
        }
    }

    /// True if approving a pending elevation for this group strictly requires a human `Owner`
    /// directive. Fails closed for all non-self-serve pending elevations (including `Custom(_)`).
    pub fn requires_owner_approval(&self) -> bool {
        true
    }

    /// Returns the built-in [`PowerGroup`] governing `tool_name`, if any.
    pub fn required_for_tool(tool_name: &str) -> Option<Self> {
        const KNOWN: [PowerGroup; 5] = [
            PowerGroup::ShellAndFiles,
            PowerGroup::KanbanWrites,
            PowerGroup::ChannelsAdmin,
            PowerGroup::BoardConfig,
            PowerGroup::RosterAdmin,
        ];
        KNOWN.into_iter().find(|g| g.matches_tool(tool_name))
    }
}

/// Lifecycle state of an [`Elevation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElevationStatus {
    Pending,
    Active,
    Dropped,
    Expired,
}

impl ElevationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Dropped => "dropped",
            Self::Expired => "expired",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "pending" => Ok(Self::Pending),
            "active" => Ok(Self::Active),
            "dropped" => Ok(Self::Dropped),
            "expired" => Ok(Self::Expired),
            other => Err(format!(
                "invalid elevation status '{other}' (expected pending|active|dropped|expired)"
            )),
        }
    }
}

store_table! {
    /// Persisted time-boxed elevation record stored in `"elevations"`.
    #[derive(Serialize, Deserialize)]
    pub struct Elevation {
        table: "elevations",
        pk: id,
        versioned: true,
        columns: {
            id: Text,
            principal: Text,
            initiating_principal: Text,
            power_group: Text,
            scopes: Json,
            reason: Text,
            request_message_id: Option<Text>,
            target_host: Option<Text>,
            one_shot_action: Option<Text>,
            consumed_at: Option<Int>,
            status: Text,
            ttl_ms: Int,
            requested_by: Text,
            approved_by: Option<Text>,
            dropped_by: Option<Text>,
            drop_reason: Option<Text>,
            created_at: Int,
            approved_at: Option<Int>,
            expires_at: Option<Int>,
            dropped_at: Option<Int>,
        },
        indexes: [
            idx_elevations_principal_status(principal, status),
            idx_elevations_status(status),
        ],
    }
}

impl Elevation {
    /// Parses persisted status strictly; unknown/corrupted strings return `None` (fail closed).
    pub fn parsed_status(&self) -> Option<ElevationStatus> {
        ElevationStatus::parse(&self.status).ok()
    }

    pub fn parsed_power_group(&self) -> PowerGroup {
        PowerGroup::from_key(&self.power_group)
    }

    /// True if this record represents a single-use `(target_agent, target_host, action)` grant.
    pub fn is_one_shot(&self) -> bool {
        self.one_shot_action.is_some() || self.target_host.is_some()
    }

    /// Parses persisted `scopes` strictly as a JSON array of strings. Returns `None` on
    /// corrupted / non-array JSON so callers fail closed instead of treating it as wildcard.
    pub fn parsed_scopes(&self) -> Option<Vec<String>> {
        let arr = self.scopes.as_array()?;
        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            out.push(v.as_str()?.to_owned());
        }
        Some(out)
    }

    /// True if the elevation is currently active, unconsumed, and strictly unexpired at `now_ms`.
    pub fn is_effective_at(&self, now_ms: i64) -> bool {
        self.parsed_status() == Some(ElevationStatus::Active)
            && self.consumed_at.is_none()
            && self.expires_at.is_some_and(|exp| exp > now_ms)
    }

    /// True if this elevation is effective at `now_ms` AND bound to both `ctx.acting_principal()`
    /// and `ctx.initiating_principal()` (preventing confused-deputy cross-initiator hijacking).
    pub fn matches_context(&self, ctx: &TrustedContext, now_ms: i64) -> bool {
        if !self.is_effective_at(now_ms) {
            return false;
        }
        if ctx.provenance() == InstructionProvenance::UntrustedData {
            return false;
        }
        let actor = ctx.acting_principal().trim();
        let principal_matches = self.principal.trim() == actor
            || (self.is_one_shot() && same_agent_principal(&self.principal, actor));
        if !principal_matches {
            return false;
        }
        if !same_human_or_exact_principal(&self.initiating_principal, ctx.initiating_principal())
            && !ctx.is_owner_directive()
        {
            return false;
        }
        true
    }

    /// True if this is an active, unconsumed one-shot delegation matching `ctx`, `target_host`,
    /// and `action` at `now_ms`. Partially populated one-shot rows fail closed.
    pub fn matches_one_shot(
        &self,
        ctx: &TrustedContext,
        target_host: &str,
        action: &str,
        now_ms: i64,
    ) -> bool {
        let host = target_host.trim();
        let act = action.trim();
        if host.is_empty() || act.is_empty() || !self.matches_context(ctx, now_ms) {
            return false;
        }
        let (Some(granted_host), Some(granted_action)) = (
            self.target_host.as_deref().map(str::trim),
            self.one_shot_action.as_deref().map(str::trim),
        ) else {
            return false;
        };
        !granted_host.is_empty()
            && !granted_action.is_empty()
            && granted_host == host
            && granted_action == act
            && self.covers_scope(Some(act))
    }

    pub fn covers_scope(&self, scope: Option<&str>) -> bool {
        let Some(scopes) = self.parsed_scopes() else {
            return false;
        };
        if scopes.is_empty() || scopes.iter().any(|s| s == "*") {
            return true;
        }
        scope.is_some_and(|s| scopes.iter().any(|allowed| allowed == s))
    }

    /// `scopes` may only narrow the [`PowerGroup`] allowlist, never widen it.
    pub fn covers_tool(&self, tool_name: &str) -> bool {
        self.parsed_power_group().matches_tool(tool_name) && self.covers_scope(Some(tool_name))
    }
}

/// Request payload for [`request_elevation`].
#[derive(Debug, Clone)]
pub struct ElevationRequest {
    pub power_group: PowerGroup,
    pub scopes: Vec<String>,
    pub reason: String,
    pub ttl_ms: i64,
}

/// Single-use delegation bound to `(target_agent, target_host, action)` and capped at
/// [`MAX_ONE_SHOT_ELEVATION_TTL_MS`] (`30m`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneShotDelegation {
    pub target_agent: String,
    pub target_host: String,
    pub action: String,
}

impl OneShotDelegation {
    fn validate(&self, issuer: &TrustedContext) -> Result<Self, String> {
        let raw_target = validate_token("target_agent", &self.target_agent)?;
        let target_host = validate_token("target_host", &self.target_host)?;
        let action = validate_token("action", &self.action)?;
        let canon_agent = canonicalize_agent_principal("target_agent", raw_target)?;
        let bare_target = canon_agent.strip_prefix("agent:").unwrap_or(&canon_agent);
        if issuer.tenancy().is_owner(raw_target)
            || issuer.tenancy().is_owner(&canon_agent)
            || (!raw_target.starts_with("agent:")
                && tenancy_has_human_owner(issuer.tenancy(), bare_target))
        {
            return Err(format!(
                "one-shot target_agent '{raw_target}' must be a non-owner agent principal"
            ));
        }
        let issuer_actor = issuer.acting_principal().trim();
        if canon_agent == issuer_actor || same_agent_principal(&canon_agent, issuer_actor) {
            return Err(format!(
                "permission denied: '{issuer_actor}' cannot self-delegate a one-shot elevation"
            ));
        }
        Ok(Self {
            target_agent: canon_agent,
            target_host: target_host.to_string(),
            action: action.to_string(),
        })
    }
}

/// Request payload for [`submit_elevation_request`] and the `elevation_request` tool.
#[derive(Debug, Clone)]
pub struct AodElevationRequest {
    pub power_group: Option<PowerGroup>,
    pub scopes: Vec<String>,
    pub reason: String,
    pub request_message_id: Option<String>,
    pub ttl_ms: Option<i64>,
    pub one_shot: Option<OneShotDelegation>,
}

/// Operator-trusted `[plugins.elevations]` configuration.
///
/// `self_serve_groups` defaults to empty (fail closed) and may only be mutated at runtime by an
/// untainted direct human `Owner` directive ([`set_self_serve_groups`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ElevationsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_lead_roles")]
    pub lead_roles: BTreeSet<String>,
    /// Explicit self-serve & bounded one-shot delegation capability override for this agent.
    /// When `None`, falls back to checking whether the actor's role is in `lead_roles`.
    #[serde(default)]
    pub self_serve: Option<bool>,
    #[serde(default)]
    pub self_serve_groups: BTreeSet<String>,
    #[serde(default = "default_ttl_ms")]
    pub default_ttl_ms: i64,
    #[serde(default = "default_one_shot_ttl_ms")]
    pub default_one_shot_ttl_ms: i64,
}

impl Default for ElevationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            lead_roles: default_lead_roles(),
            self_serve: None,
            self_serve_groups: BTreeSet::new(),
            default_ttl_ms: DEFAULT_ELEVATION_TTL_MS,
            default_one_shot_ttl_ms: DEFAULT_ONE_SHOT_ELEVATION_TTL_MS,
        }
    }
}

impl ElevationsConfig {
    /// Validates and canonicalizes role names, self-serve power-group keys, and default TTLs.
    pub fn validate(mut self) -> Result<Self, String> {
        let mut roles = BTreeSet::new();
        for raw in &self.lead_roles {
            roles.insert(normalize_role_name(raw)?);
        }
        let mut groups = BTreeSet::new();
        for raw in &self.self_serve_groups {
            groups.insert(PowerGroup::parse_key(raw)?.as_key());
        }
        validate_ttl("default_ttl_ms", self.default_ttl_ms, MAX_ELEVATION_TTL_MS)?;
        validate_ttl(
            "default_one_shot_ttl_ms",
            self.default_one_shot_ttl_ms,
            MAX_ONE_SHOT_ELEVATION_TTL_MS,
        )?;
        self.lead_roles = roles;
        self.self_serve_groups = groups;
        Ok(self)
    }

    pub fn from_config_value(val: &Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        let cfg: Self = serde_json::from_value(val.clone())
            .map_err(|e| format!("invalid [plugins.{ELEVATIONS_NAME}] config: {e}"))?;
        cfg.validate()
    }

    pub(crate) fn from_root_json(
        root_obj: Option<&serde_json::Map<String, Value>>,
        source: Option<&Path>,
    ) -> Result<Self, String> {
        let entry = impromptu_core::plugin::resolve_named_plugin_group(
            root_obj,
            "agent",
            ELEVATIONS_NAME,
            true,
            None,
            None,
        )?;
        let mut cfg = if entry.config.is_null() {
            Self::default()
        } else {
            serde_json::from_value::<Self>(entry.config).map_err(|e| match source {
                Some(p) => {
                    format!("invalid [plugins.{ELEVATIONS_NAME}] config in {}: {e}", p.display())
                }
                None => format!("invalid [plugins.{ELEVATIONS_NAME}] config: {e}"),
            })?
        };
        cfg.enabled = entry.enabled;
        cfg.validate()
    }

    pub fn from_config_path(config_path: Option<&Path>) -> Result<Self, String> {
        let Some(p) = config_path.filter(|p| p.exists()) else {
            return Ok(Self::default());
        };
        let root_val = impromptu_core::config::load_config_json(p)?;
        let root_obj = root_val.as_object();
        if let Some(obj) = root_obj {
            impromptu_core::config::reject_legacy_plugin_config_keys(obj, Some(p))?;
        }
        Self::from_root_json(root_obj, Some(p))
    }

    pub fn is_lead_role(&self, actor_role: Option<&str>) -> bool {
        actor_role
            .and_then(|r| normalize_role_name(r).ok())
            .is_some_and(|norm| self.lead_roles.contains(&norm))
    }

    /// Returns whether an actor with `actor_role` may activate `self_serve_groups` and grant
    /// bounded one-shot delegations, honoring explicit `[plugins.elevations].self_serve` before
    /// falling back to `lead_roles`.
    pub fn can_self_serve(&self, actor_role: Option<&str>) -> bool {
        self.self_serve.unwrap_or_else(|| self.is_lead_role(actor_role))
    }

    pub fn is_self_serve(&self, group: &PowerGroup) -> bool {
        self.self_serve_groups.contains(&group.as_key())
    }
}

fn validate_ttl(label: &str, ttl_ms: i64, max_ms: i64) -> Result<i64, String> {
    if ttl_ms <= 0 || ttl_ms > max_ms {
        return Err(format!("{label} {ttl_ms} must be in 1..={max_ms}"));
    }
    Ok(ttl_ms)
}

fn parse_group_set<I, S>(groups: I) -> Result<BTreeSet<String>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = BTreeSet::new();
    for raw in groups {
        out.insert(PowerGroup::parse_key(raw.as_ref())?.as_key());
    }
    Ok(out)
}

/// Persists the authoritative `self_serve_groups` allowlist on `policy:elevations` via CAS and
/// emits `elevation.policy_updated`. Strictly limited to untainted direct human `Owner` directives.
pub fn set_self_serve_groups<I, S>(
    store: &Store,
    caller: &TrustedContext,
    tainted: bool,
    groups: I,
    now_ms: i64,
) -> Result<BTreeSet<String>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    if tainted {
        return Err("permission denied: tainted turn cannot modify self_serve_groups".into());
    }
    if !is_human_owner_directive(caller) {
        return Err(format!(
            "permission denied: non-owner '{}' ({:?}) cannot modify self_serve_groups",
            caller.acting_principal(),
            caller.provenance()
        ));
    }
    let normalized = parse_group_set(groups)?;
    let existing = store
        .node_get(ELEVATIONS_POLICY_NODE_ID)
        .map_err(|e| e.to_string())?;
    let expected = existing.as_ref().map_or(0, |n| n.version);
    let mut body = existing
        .and_then(|n| (!n.deleted).then_some(n.body))
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let list: Vec<&str> = normalized.iter().map(String::as_str).collect();
    body["self_serve_groups"] = json!(list);
    body["updated_by"] = json!(caller.acting_principal());
    body["updated_at"] = json!(now_ms);

    let actor = caller.acting_principal().to_string();
    let ops = [
        CommitOp::PutNode {
            id: Some(ELEVATIONS_POLICY_NODE_ID.into()),
            tags: vec!["kind:policy".into()],
            owner: actor.clone(),
            body,
        },
        CommitOp::EmitEvent {
            kind: ELEVATION_POLICY_UPDATED_EVENT.into(),
            actor: actor.clone(),
            target: ELEVATIONS_POLICY_NODE_ID.into(),
            payload: json!({
                "self_serve_groups": list,
                "updated_by": actor,
                "updated_at": now_ms,
            }),
        },
    ];
    store
        .commit_as(
            &Caller::new(caller.acting_principal()),
            &[Precondition::NodeVersion {
                id: ELEVATIONS_POLICY_NODE_ID.into(),
                expected,
            }],
            &ops,
        )
        .map_err(String::from)?;
    Ok(normalized)
}

/// Resolves the active `self_serve_groups` allowlist, honoring an owner-authored
/// `policy:elevations` Store override and failing closed if that node was written by any
/// non-owner principal or carries malformed data.
pub fn effective_self_serve_groups(
    store: &Store,
    tenancy: &TenancyMode,
    config: &ElevationsConfig,
) -> Result<BTreeSet<String>, String> {
    let node = store
        .node_get(ELEVATIONS_POLICY_NODE_ID)
        .map_err(|e| e.to_string())?;
    let Some(node) = node.filter(|n| !n.deleted) else {
        return parse_group_set(&config.self_serve_groups);
    };
    let owner = node.owner.trim();
    if !tenancy_has_human_owner(tenancy, owner) {
        return Err(format!(
            "permission denied: tampered {ELEVATIONS_POLICY_NODE_ID} owned by non-owner '{owner}'"
        ));
    }
    let Some(arr) = node.body.get("self_serve_groups").and_then(Value::as_array) else {
        return Err(format!(
            "invalid {ELEVATIONS_POLICY_NODE_ID}: self_serve_groups must be a JSON string array"
        ));
    };
    let mut out = BTreeSet::new();
    for entry in arr {
        let raw = entry.as_str().ok_or_else(|| {
            format!("invalid {ELEVATIONS_POLICY_NODE_ID}: self_serve_groups entries must be strings")
        })?;
        out.insert(PowerGroup::parse_key(raw)?.as_key());
    }
    Ok(out)
}

fn verify_cited_message(store: &Store, raw_id: &str) -> Result<String, String> {
    let msg_id = validate_token("request_message_id", raw_id)?;
    let node = store
        .node_get(msg_id)
        .map_err(|e| format!("failed to verify request_message_id '{msg_id}': {e}"))?
        .ok_or_else(|| format!("cited request_message_id '{msg_id}' not found in Store"))?;
    if node.deleted || !node.has_tag(CITED_MESSAGE_TAG) {
        return Err(format!(
            "cited request_message_id '{msg_id}' is not an active message node"
        ));
    }
    Ok(msg_id.to_string())
}

fn lookup_actor_node(store: &Store, principal: &str) -> Result<Option<impromptu_store::Node>, String> {
    let p = principal.trim();
    if let Some(node) = store.node_get(p).map_err(|e| e.to_string())?.filter(|n| !n.deleted) {
        return Ok(Some(node));
    }
    if !p.contains(':') && !is_reserved_principal_token(p) {
        if let Some(node) = store
            .node_get(&format!("agent:{p}"))
            .map_err(|e| e.to_string())?
            .filter(|n| !n.deleted)
        {
            return Ok(Some(node));
        }
    }
    Ok(None)
}

fn reject_if_principal_revoked(store: &Store, principal: &str) -> Result<(), String> {
    let p = principal.trim();
    if let Some(node) = lookup_actor_node(store, p)? {
        if ["status:suspended", "role:revoked", "rbac:denied"]
            .iter()
            .any(|tag| node.has_tag(tag))
        {
            return Err(format!(
                "permission denied: principal '{p}' is suspended or revoked"
            ));
        }
    }
    Ok(())
}

fn store_actor_allows_lead_role(
    store: &Store,
    principal: &str,
    config: &ElevationsConfig,
) -> Result<bool, String> {
    if let Some(explicit) = config.self_serve {
        return Ok(explicit);
    }
    let Some(node) = lookup_actor_node(store, principal)? else {
        return Ok(true);
    };
    let roles: Vec<&str> = node
        .tags
        .iter()
        .filter_map(|t| t.trim().strip_prefix("role:"))
        .collect();
    Ok(roles.is_empty() || roles.into_iter().any(|r| config.can_self_serve(Some(r))))
}

pub fn ensure_elevations_table(store: &Store) -> Result<(), String> {
    store.ensure_table(&Elevation::SCHEMA)
}

/// Canonical Store inbox node ID tracking a pending human-approval wait for `elevation_id`.
pub fn elevation_inbox_node_id(elevation_id: &str) -> String {
    format!("inbox_elev_{elevation_id}")
}

fn append_elevation_inbox_resolution(
    store: &Store,
    elevation_id: &str,
    actor: &str,
    status: &str,
    now_ms: i64,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> Result<(), String> {
    let inbox_id = elevation_inbox_node_id(elevation_id);
    let Some(node) = store
        .node_get(&inbox_id)
        .map_err(|e| e.to_string())?
        .filter(|n| !n.deleted)
    else {
        return Ok(());
    };
    if node.body["status"].as_str() != Some("pending") {
        return Ok(());
    }
    pre.push(Precondition::NodeVersion {
        id: node.id.clone(),
        expected: node.version,
    });
    let mut inbox = InboxNode::from_node_compat(&node)?;
    let next_status = InboxItemStatus::parse(status)?;
    inbox.payload.insert("resolved_by".into(), json!(actor));
    inbox.payload.insert("resolved_at".into(), json!(now_ms));
    let (next_tags, next_body) = inbox.transition_tags_and_body(&node.tags, next_status)?;
    ops.push(CommitOp::PutNode {
        id: Some(node.id.clone()),
        tags: next_tags,
        owner: node.owner.clone(),
        body: next_body,
    });
    Ok(())
}

fn tenancy_owner_handles(tenancy: &TenancyMode) -> Vec<String> {
    match tenancy {
        TenancyMode::SingleUser { owner } => vec![owner.clone()],
        TenancyMode::MultiUser { owners, .. } => owners.iter().cloned().collect(),
    }
}

fn insert_elevation_record(
    store: &Store,
    actor: &str,
    tenancy: &TenancyMode,
    mut rec: Elevation,
    self_serve: bool,
) -> Result<Elevation, String> {
    const MAX_CAS_RETRIES: usize = 8;

    ensure_elevations_table(store)?;
    let caller = Caller::new(actor);
    let one_shot = rec.is_one_shot();
    let is_pending = rec.parsed_status() == Some(ElevationStatus::Pending);
    for _ in 0..MAX_CAS_RETRIES {
        let existing = store
            .table_query::<Elevation>(TableQuery::new())
            .map_err(|e| e.to_string())?;
        let id = next_numbered_id("el-", existing.iter().map(|e| e.id.as_str()));
        rec.id = id.clone();
        let pending_inbox = is_pending.then(|| {
            let inbox_id = elevation_inbox_node_id(&id);
            let owner_handles = tenancy_owner_handles(tenancy);
            (inbox_id, owner_handles)
        });
        let mut event_payload = json!({
            "id": rec.id,
            "principal": rec.principal,
            "initiating_principal": rec.initiating_principal,
            "power_group": rec.power_group,
            "scopes": rec.scopes,
            "status": rec.status,
            "ttl_ms": rec.ttl_ms,
            "reason": rec.reason,
            "request_message_id": rec.request_message_id,
            "self_serve": self_serve,
            "one_shot": one_shot,
            "target_host": rec.target_host,
            "action": rec.one_shot_action,
            "approved_by": rec.approved_by,
            "expires_at": rec.expires_at,
        });
        if let Some((ref inbox_id, ref owner_handles)) = pending_inbox {
            let mut handles = owner_handles.clone();
            handles.push(format!("node:{inbox_id}"));
            event_payload["inbox_node_id"] = json!(inbox_id);
            event_payload["handles"] = json!(handles);
        }
        let mut ops = vec![
            CommitOp::table_put(actor, &rec, false)?,
            CommitOp::EmitEvent {
                kind: ELEVATION_REQUESTED_EVENT.into(),
                actor: actor.to_string(),
                target: id.clone(),
                payload: event_payload,
            },
        ];
        let mut pre = vec![Precondition::TableVersion {
            table: ELEVATIONS_TABLE.into(),
            pk: SqlVal::Text(id.clone()),
            expected: 0,
        }];
        if let Some((inbox_id, owner_handles)) = pending_inbox {
            pre.push(Precondition::NodeVersion {
                id: inbox_id.clone(),
                expected: 0,
            });
            let inbox = InboxNode::pending(InboxItemKind::ElevationRequest)
                .with_field("kind", json!(INBOX_KIND_ELEVATION_REQUEST))
                .with_field("elevation_id", json!(rec.id))
                .with_field("principal", json!(rec.principal))
                .with_field("requested_by", json!(rec.requested_by))
                .with_field("initiating_principal", json!(rec.initiating_principal))
                .with_field("power_group", json!(rec.power_group))
                .with_field("scopes", rec.scopes.clone())
                .with_field("reason", json!(rec.reason))
                .with_field("ttl_ms", json!(rec.ttl_ms))
                .with_field("request_message_id", json!(rec.request_message_id))
                .with_field("handles", json!(owner_handles))
                .with_field("created_at", json!(rec.created_at));
            ops.push(CommitOp::put_typed_node(
                Some(inbox_id.clone()),
                &caller.principal,
                &inbox,
            )?);
            if let Some(ref msg_id) = rec.request_message_id {
                if store.node_get(msg_id)?.is_some_and(|n| !n.deleted) {
                    ops.push(CommitOp::put_typed_edge::<InboxSubjectEdge>(
                        &caller.principal,
                        inbox_id,
                        Handle::Node(msg_id.clone()),
                    )?);
                }
            }
        }
        match store.commit_as(&caller, &pre, &ops) {
            Ok(_) => return Ok(rec),
            Err(impromptu_store::CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(String::from(e)),
        }
    }
    Err("failed to allocate unique elevation id after concurrent CAS retries".into())
}

fn pending_record(
    ctx: &TrustedContext,
    power_group: String,
    scopes: Value,
    reason: String,
    ttl_ms: i64,
    now_ms: i64,
) -> Elevation {
    let actor = ctx.acting_principal().to_string();
    Elevation {
        id: String::new(),
        principal: actor.clone(),
        initiating_principal: ctx.initiating_principal().to_string(),
        power_group,
        scopes,
        reason,
        request_message_id: None,
        target_host: None,
        one_shot_action: None,
        consumed_at: None,
        status: ElevationStatus::Pending.as_str().into(),
        ttl_ms,
        requested_by: actor,
        approved_by: None,
        dropped_by: None,
        drop_reason: None,
        created_at: now_ms,
        approved_at: None,
        expires_at: None,
        dropped_at: None,
    }
}

/// Creates a `Pending` time-boxed [`Elevation`] and atomically appends an `elevation.requested`
/// audit event. Rejects `UntrustedData` provenance and out-of-bounds TTLs.
pub fn request_elevation(
    store: &Store,
    ctx: &TrustedContext,
    req: ElevationRequest,
    now_ms: i64,
) -> Result<Elevation, String> {
    if ctx.provenance() == InstructionProvenance::UntrustedData {
        return Err("untrusted data provenance cannot request elevations".into());
    }
    let reason = req.reason.trim();
    if reason.is_empty() {
        return Err("elevation request requires a non-empty reason".into());
    }
    validate_ttl("elevation ttl_ms", req.ttl_ms, MAX_ELEVATION_TTL_MS)?;
    let pg = PowerGroup::parse_key(&req.power_group.as_key())?;
    let rec = pending_record(
        ctx,
        pg.as_key(),
        json!(req.scopes),
        reason.to_string(),
        req.ttl_ms,
        now_ms,
    );
    insert_elevation_record(store, ctx.acting_principal(), ctx.tenancy(), rec, false)
}

/// Submits a message-cited AoD elevation request or bounded one-shot delegation under `config`:
/// - Standard requests require a live Store `message` node in `request_message_id` and
///   `ttl_ms in 1..=MAX_ELEVATION_TTL_MS` (`4h`). Groups in effective `self_serve_groups` activate
///   immediately only for configured `lead_roles` under untainted owner-directive provenance; all
///   other requests open `pending` awaiting human-owner [`approve_elevation`].
/// - One-shot `(target_agent, target_host, action)` delegations require a configured lead role
///   (under owner directive) or direct human owner, enforce `ttl_ms in 1..=MAX_ONE_SHOT_ELEVATION_TTL_MS`
///   (`30m`), treat `request_message_id` as optional (verified when supplied), and may be consumed
///   strictly once via [`consume_one_shot_elevation`].
pub fn submit_elevation_request(
    store: &Store,
    ctx: &TrustedContext,
    tainted: bool,
    actor_role: Option<&str>,
    config: &ElevationsConfig,
    req: AodElevationRequest,
    now_ms: i64,
) -> Result<Elevation, String> {
    if tainted {
        return Err(
            "permission denied: tainted turn cannot request or delegate elevations".into(),
        );
    }
    if ctx.provenance() == InstructionProvenance::UntrustedData {
        return Err(
            "permission denied: untrusted data provenance cannot request elevations".into(),
        );
    }
    let reason = req.reason.trim();
    if reason.is_empty() {
        return Err("elevation request requires a non-empty reason".into());
    }
    let cfg = config.clone().validate()?;
    let actor = ctx.acting_principal();
    reject_if_principal_revoked(store, actor)?;

    let mut clean_scopes = Vec::with_capacity(req.scopes.len());
    for raw_scope in &req.scopes {
        let s = raw_scope.trim();
        if s.is_empty() || s.contains('*') {
            return Err("elevation scopes must be non-empty and must not contain '*'".into());
        }
        clean_scopes.push(s.to_string());
    }

    let is_lead = cfg.can_self_serve(actor_role) && store_actor_allows_lead_role(store, actor, &cfg)?;

    if let Some(raw_one_shot) = req.one_shot {
        let can_delegate =
            (is_lead && ctx.has_owner_provenance()) || is_human_owner_directive(ctx);
        if !can_delegate {
            return Err(format!(
                "permission denied: '{}' is not authorized to grant one-shot elevations",
                actor
            ));
        }
        let delegation = raw_one_shot.validate(ctx)?;
        reject_if_principal_revoked(store, &delegation.target_agent)?;
        let ttl_ms = validate_ttl(
            "one-shot elevation ttl_ms",
            req.ttl_ms.unwrap_or(cfg.default_one_shot_ttl_ms),
            MAX_ONE_SHOT_ELEVATION_TTL_MS,
        )?;
        let cited = match req.request_message_id.as_deref() {
            None => None,
            Some(raw) => Some(verify_cited_message(store, raw)?),
        };
        let pg = match req.power_group {
            Some(group) => PowerGroup::parse_key(&group.as_key())?,
            None => PowerGroup::parse_key(DEFAULT_ONE_SHOT_POWER_GROUP)?,
        };
        if clean_scopes.iter().any(|s| s != &delegation.action) {
            return Err(format!(
                "one-shot elevation scopes may only contain delegated action '{}'",
                delegation.action
            ));
        }
        let expires_at = now_ms
            .checked_add(ttl_ms)
            .ok_or_else(|| "one-shot elevation expires_at overflow".to_string())?;
        let mut rec = pending_record(
            ctx,
            pg.as_key(),
            json!([delegation.action]),
            reason.to_string(),
            ttl_ms,
            now_ms,
        );
        rec.principal = delegation.target_agent;
        rec.request_message_id = cited;
        rec.target_host = Some(delegation.target_host);
        rec.one_shot_action = Some(delegation.action);
        rec.status = ElevationStatus::Active.as_str().into();
        rec.approved_by = Some(actor.to_string());
        rec.approved_at = Some(now_ms);
        rec.expires_at = Some(expires_at);
        return insert_elevation_record(store, actor, ctx.tenancy(), rec, false);
    }

    let raw_pg = req
        .power_group
        .ok_or_else(|| "elevation request requires power_group".to_string())?;
    let pg = PowerGroup::parse_key(&raw_pg.as_key())?;
    let ttl_ms = validate_ttl(
        "elevation ttl_ms",
        req.ttl_ms.unwrap_or(cfg.default_ttl_ms),
        MAX_ELEVATION_TTL_MS,
    )?;
    let raw_msg_id = req
        .request_message_id
        .as_deref()
        .ok_or_else(|| "elevation request requires a non-empty request_message_id".to_string())?;
    let cited = verify_cited_message(store, raw_msg_id)?;

    let self_serve_set = effective_self_serve_groups(store, ctx.tenancy(), &cfg)?;
    let group_key = pg.as_key();
    let self_serve = is_lead && ctx.has_owner_provenance() && self_serve_set.contains(&group_key);
    let mut rec = pending_record(
        ctx,
        group_key,
        json!(clean_scopes),
        reason.to_string(),
        ttl_ms,
        now_ms,
    );
    rec.request_message_id = Some(cited);
    if self_serve {
        let exp = now_ms
            .checked_add(ttl_ms)
            .ok_or_else(|| "elevation expires_at overflow".to_string())?;
        rec.status = ElevationStatus::Active.as_str().into();
        rec.approved_by = Some(actor.to_string());
        rec.approved_at = Some(now_ms);
        rec.expires_at = Some(exp);
    }
    insert_elevation_record(store, actor, ctx.tenancy(), rec, self_serve)
}

/// Approves a `Pending` elevation via CAS (`Pending` -> `Active`), sets `expires_at = now_ms +
/// ttl_ms`, and atomically appends an `elevation.approved` audit event.
///
/// Strictly requires a direct human `Owner` directive ([`is_human_owner_directive`]).
pub fn approve_elevation(
    store: &Store,
    approver: &TrustedContext,
    elevation_id: &str,
    now_ms: i64,
) -> Result<Elevation, String> {
    if !is_human_owner_directive(approver) {
        return Err(format!(
            "permission denied: non-owner '{}' ({:?}) cannot approve elevation '{}'",
            approver.acting_principal(),
            approver.provenance(),
            elevation_id
        ));
    }
    ensure_elevations_table(store)?;
    let Some(cur) = store
        .table_get_versioned::<Elevation>(elevation_id)
        .map_err(|e| e.to_string())?
    else {
        return Err(format!("elevation '{elevation_id}' not found"));
    };
    if cur.record.parsed_status() != Some(ElevationStatus::Pending) {
        return Err(format!(
            "elevation '{}' is '{}' (expected 'pending')",
            elevation_id, cur.record.status
        ));
    }
    if cur.record.is_one_shot() || cur.record.consumed_at.is_some() {
        return Err(format!(
            "elevation '{elevation_id}' carries unexpected one-shot fields on pending record"
        ));
    }
    reject_if_principal_revoked(store, &cur.record.principal)?;
    validate_ttl("elevation ttl_ms", cur.record.ttl_ms, MAX_ELEVATION_TTL_MS)?;
    let expires_at = now_ms
        .checked_add(cur.record.ttl_ms)
        .ok_or_else(|| "elevation expires_at overflow".to_string())?;
    let mut next = cur.record.clone();
    next.status = ElevationStatus::Active.as_str().into();
    next.approved_by = Some(approver.acting_principal().to_string());
    next.approved_at = Some(now_ms);
    next.expires_at = Some(expires_at);

    let commit_caller = impromptu_store::Caller::new(approver.acting_principal());
    let mut pre = vec![Precondition::TableVersion {
        table: ELEVATIONS_TABLE.into(),
        pk: SqlVal::Text(next.id.clone()),
        expected: cur.version,
    }];
    let mut ops = vec![
        CommitOp::table_put(approver.acting_principal(), &next, false)?,
        CommitOp::EmitEvent {
            kind: ELEVATION_APPROVED_EVENT.into(),
            actor: approver.acting_principal().to_string(),
            target: next.id.clone(),
            payload: json!({
                "id": next.id,
                "inbox_node_id": elevation_inbox_node_id(&next.id),
                "principal": next.principal,
                "power_group": next.power_group,
                "approved_by": next.approved_by,
                "expires_at": next.expires_at,
            }),
        },
    ];
    append_elevation_inbox_resolution(
        store,
        &next.id,
        &commit_caller.principal,
        "approved",
        now_ms,
        &mut pre,
        &mut ops,
    )?;
    store.commit_as(&commit_caller, &pre, &ops).map_err(String::from)?;
    Ok(next)
}

/// Drops a `Pending` or `Active` elevation early via CAS and emits `elevation.dropped`.
/// Permitted only for the holding principal (with non-untrusted provenance) or an `Owner`
/// directive.
pub fn drop_elevation(
    store: &Store,
    caller: &TrustedContext,
    elevation_id: &str,
    reason: &str,
    now_ms: i64,
) -> Result<Elevation, String> {
    ensure_elevations_table(store)?;
    let Some(cur) = store
        .table_get_versioned::<Elevation>(elevation_id)
        .map_err(|e| e.to_string())?
    else {
        return Err(format!("elevation '{elevation_id}' not found"));
    };
    let actor = caller.acting_principal();
    let trusted_turn = caller.provenance() != InstructionProvenance::UntrustedData;
    let is_holder = trusted_turn
        && (actor == cur.record.principal
            || (cur.record.is_one_shot() && same_agent_principal(actor, &cur.record.principal)));
    let is_one_shot_issuer = trusted_turn
        && cur.record.is_one_shot()
        && cur.record.consumed_at.is_none()
        && same_agent_principal(actor, &cur.record.requested_by)
        && cur
            .record
            .approved_by
            .as_deref()
            .is_some_and(|a| same_agent_principal(actor, a));
    let is_owner = is_human_owner_directive(caller);
    if !is_holder && !is_one_shot_issuer && !is_owner {
        return Err(format!(
            "permission denied: '{actor}' cannot drop elevation '{elevation_id}'"
        ));
    }
    if !is_owner {
        reject_if_principal_revoked(store, actor)?;
    }
    if !matches!(
        cur.record.parsed_status(),
        Some(ElevationStatus::Pending | ElevationStatus::Active)
    ) {
        return Err(format!(
            "elevation '{}' is already '{}'",
            elevation_id, cur.record.status
        ));
    }
    let mut next = cur.record.clone();
    next.status = ElevationStatus::Dropped.as_str().into();
    next.dropped_by = Some(caller.acting_principal().to_string());
    next.drop_reason = Some(reason.trim().to_string());
    next.dropped_at = Some(now_ms);

    let commit_caller = impromptu_store::Caller::new(caller.acting_principal());
    let mut pre = vec![Precondition::TableVersion {
        table: ELEVATIONS_TABLE.into(),
        pk: SqlVal::Text(next.id.clone()),
        expected: cur.version,
    }];
    let mut ops = vec![
        CommitOp::table_put(caller.acting_principal(), &next, false)?,
        CommitOp::EmitEvent {
            kind: ELEVATION_DROPPED_EVENT.into(),
            actor: caller.acting_principal().to_string(),
            target: next.id.clone(),
            payload: json!({
                "id": next.id,
                "inbox_node_id": elevation_inbox_node_id(&next.id),
                "principal": next.principal,
                "power_group": next.power_group,
                "dropped_by": next.dropped_by,
                "reason": next.drop_reason,
            }),
        },
    ];
    append_elevation_inbox_resolution(
        store,
        &next.id,
        &commit_caller.principal,
        "dropped",
        now_ms,
        &mut pre,
        &mut ops,
    )?;
    store.commit_as(&commit_caller, &pre, &ops).map_err(String::from)?;
    Ok(next)
}

/// Transitions any `Active` elevations with `expires_at <= now_ms` to `Expired` via CAS and emits
/// `elevation.expired` audit events. Returns the IDs transitioned (zero writes when idle).
pub fn sweep_expired_elevations(store: &Store, now_ms: i64) -> Result<Vec<String>, String> {
    let rows: Vec<VersionedRow<Elevation>> = store
        .try_table_query_versioned::<Elevation>(
            TableQuery::new().filter(Filter::eq("status", "active")),
        )
        .map_err(|e| e.to_string())?;
    let mut expired_ids = Vec::new();
    for cur in rows {
        if cur.record.expires_at.is_some_and(|exp| exp <= now_ms) {
            let mut next = cur.record.clone();
            next.status = ElevationStatus::Expired.as_str().into();
            let sweeper = impromptu_store::store_caller();
            let mut pre = vec![Precondition::TableVersion {
                table: ELEVATIONS_TABLE.into(),
                pk: SqlVal::Text(next.id.clone()),
                expected: cur.version,
            }];
            let mut ops = vec![
                CommitOp::table_put(&sweeper.principal, &next, false)?,
                CommitOp::EmitEvent {
                    kind: ELEVATION_EXPIRED_EVENT.into(),
                    actor: sweeper.principal.clone(),
                    target: next.id.clone(),
                    payload: json!({
                        "id": next.id,
                        "inbox_node_id": elevation_inbox_node_id(&next.id),
                        "principal": next.principal,
                        "power_group": next.power_group,
                        "expires_at": next.expires_at,
                    }),
                },
            ];
            let base_pre_len = pre.len();
            let base_ops_len = ops.len();
            let _ = append_elevation_inbox_resolution(
                store,
                &next.id,
                &sweeper.principal,
                "expired",
                now_ms,
                &mut pre,
                &mut ops,
            );
            let has_inbox_ops = ops.len() > base_ops_len;
            let committed = match store.commit_as(&sweeper, &pre, &ops) {
                Ok(_) => true,
                Err(
                    impromptu_store::CommitError::PermissionDenied(_)
                    | impromptu_store::CommitError::PreconditionFailed(_),
                ) if has_inbox_ops => store
                    .commit_as(&sweeper, &pre[..base_pre_len], &ops[..base_ops_len])
                    .is_ok(),
                Err(_) => false,
            };
            if committed {
                expired_ids.push(next.id);
            }
        }
    }
    Ok(expired_ids)
}

/// Lists elevations (optionally filtered by status), reflecting real-time expiry at `now_ms`.
/// Strictly read-only (never creates tables on an untouched Store).
pub fn list_elevations(
    store: &Store,
    status_filter: Option<ElevationStatus>,
    now_ms: i64,
) -> Result<Vec<Elevation>, String> {
    let rows = store
        .try_table_query::<Elevation>(TableQuery::new())
        .map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(rows.len());
    for mut el in rows {
        if el.parsed_status() == Some(ElevationStatus::Active)
            && el.expires_at.is_some_and(|exp| exp <= now_ms)
        {
            el.status = ElevationStatus::Expired.as_str().into();
        }
        if status_filter.is_none_or(|want| el.parsed_status() == Some(want)) {
            out.push(el);
        }
    }
    Ok(out)
}

/// Returns true iff `ctx` holds an `Active`, unexpired, initiator-bound elevation for
/// `power_group` covering `scope` at `now_ms`. Strictly read-only.
pub fn has_active_elevation(
    store: &Store,
    ctx: &TrustedContext,
    power_group: &PowerGroup,
    scope: Option<&str>,
    now_ms: i64,
) -> Result<bool, String> {
    if ctx.provenance() == InstructionProvenance::UntrustedData {
        return Ok(false);
    }
    let group_key = power_group.as_key();
    let rows = store
        .try_table_query::<Elevation>(
            TableQuery::new()
                .filter(Filter::eq("principal", ctx.acting_principal()))
                .filter(Filter::eq("status", "active"))
                .filter(Filter::eq("power_group", group_key.as_str())),
        )
        .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .any(|el| !el.is_one_shot() && el.matches_context(ctx, now_ms) && el.covers_scope(scope)))
}

fn query_active_one_shot_rows(
    store: &Store,
    acting_principal: &str,
) -> Result<Vec<VersionedRow<Elevation>>, String> {
    let Ok(canon) = canonicalize_agent_principal("acting_principal", acting_principal) else {
        return Ok(Vec::new());
    };
    let mut rows = store
        .try_table_query_versioned::<Elevation>(
            TableQuery::new()
                .filter(Filter::eq("principal", canon.as_str()))
                .filter(Filter::eq("status", "active")),
        )
        .map_err(|e| e.to_string())?;
    let trimmed = acting_principal.trim();
    if trimmed != canon {
        for extra in store
            .try_table_query_versioned::<Elevation>(
                TableQuery::new()
                    .filter(Filter::eq("principal", trimmed))
                    .filter(Filter::eq("status", "active")),
            )
            .map_err(|e| e.to_string())?
        {
            if !rows.iter().any(|r| r.record.id == extra.record.id) {
                rows.push(extra);
            }
        }
    }
    Ok(rows)
}

/// Pure-read check returning true iff `ctx` holds an active, unexpired, unconsumed one-shot
/// delegation bound to `(target_host, action)` at `now_ms`.
pub fn has_active_one_shot_elevation(
    store: &Store,
    ctx: &TrustedContext,
    target_host: &str,
    action: &str,
    now_ms: i64,
) -> Result<bool, String> {
    if ctx.provenance() == InstructionProvenance::UntrustedData {
        return Ok(false);
    }
    let rows = query_active_one_shot_rows(store, ctx.acting_principal())?;
    Ok(rows
        .iter()
        .any(|row| row.record.matches_one_shot(ctx, target_host, action, now_ms)))
}

/// Atomically consumes an active, unexpired one-shot delegation bound to
/// `(ctx.acting_principal(), target_host, action)` via CAS and emits `elevation.consumed`.
///
/// Strictly single-use: any subsequent call (or expired/mismatched/tainted/untrusted call) fails
/// closed.
pub fn consume_one_shot_elevation(
    store: &Store,
    ctx: &TrustedContext,
    tainted: bool,
    target_host: &str,
    action: &str,
    now_ms: i64,
) -> Result<Elevation, String> {
    if tainted {
        return Err("permission denied: tainted turn cannot consume one-shot elevation".into());
    }
    if ctx.provenance() == InstructionProvenance::UntrustedData {
        return Err(
            "permission denied: untrusted data provenance cannot consume one-shot elevation".into(),
        );
    }
    let host = validate_token("target_host", target_host)?;
    let act = validate_token("action", action)?;
    let actor = ctx.acting_principal();
    reject_if_principal_revoked(store, actor)?;
    let rows = query_active_one_shot_rows(store, actor)?;
    let Some(cur) = rows
        .into_iter()
        .find(|row| row.record.matches_one_shot(ctx, host, act, now_ms))
    else {
        return Err(format!(
            "permission denied: no active one-shot elevation for '{actor}' on host '{host}' action '{act}'"
        ));
    };
    let mut next = cur.record.clone();
    next.status = ElevationStatus::Dropped.as_str().into();
    next.consumed_at = Some(now_ms);
    next.dropped_by = Some(actor.to_string());
    next.drop_reason = Some(format!("one-shot consumed ({act}@{host})"));
    next.dropped_at = Some(now_ms);

    let ops = [
        CommitOp::table_put(actor, &next, false)?,
        CommitOp::EmitEvent {
            kind: ELEVATION_CONSUMED_EVENT.into(),
            actor: actor.to_string(),
            target: next.id.clone(),
            payload: json!({
                "id": next.id,
                "inbox_node_id": elevation_inbox_node_id(&next.id),
                "principal": next.principal,
                "power_group": next.power_group,
                "target_host": next.target_host,
                "action": next.one_shot_action,
                "consumed_at": now_ms,
            }),
        },
    ];
    store
        .commit_as(
            &Caller::new(actor),
            &[Precondition::TableVersion {
                table: ELEVATIONS_TABLE.into(),
                pk: SqlVal::Text(next.id.clone()),
                expected: cur.version,
            }],
            &ops,
        )
        .map_err(String::from)?;
    Ok(next)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuntimeAllowDenialKind {
    UntrustedProvenance,
    TaintedTurn,
    Tier3OwnerOnly,
    ExplicitDenyGrant,
    NoActiveGrantOrElevation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RuntimeAllowEval {
    Allowed,
    Denied { kind: RuntimeAllowDenialKind, reason: String },
}

/// Pure-read runtime grant & elevation evaluator shared by live [`rbac_runtime_allow`] /
/// [`crate::tool_access::store_runtime_allow`] and dry-run preflight checks.
///
/// When `consume_one_shot` is `false`, `allow_once` grants are inspected without mutation.
/// `net:<domain>` `Allow` grants authorize only `ResourceAction::Net` at `DoorClass::Read` (never
/// `ResourceAction::Exec` or bypassing `DoorClass::OneWay` confirmation), while `net:<domain>`
/// `Deny` grants block `ResourceAction::Net` at any `DoorClass`.
pub(crate) fn eval_rbac_runtime_allow_at(
    store: Option<&Store>,
    session_grants: Option<&SessionGrantCache>,
    ctx: Option<&TrustedContext>,
    principal: &str,
    q: &RuntimeGrantQuery<'_>,
    now_ms: i64,
    consume_one_shot: bool,
) -> RuntimeAllowEval {
    // 1. Untrusted data provenance can NEVER unlock non-Read tools.
    if ctx.is_some_and(|c| c.provenance() == InstructionProvenance::UntrustedData)
        && q.door != DoorClass::Read
    {
        return RuntimeAllowEval::Denied {
            kind: RuntimeAllowDenialKind::UntrustedProvenance,
            reason: format!(
                "untrusted data provenance cannot unlock '{}' ({})",
                q.call.name,
                q.door.as_str()
            ),
        };
    }
    // 2. Tainted app state can NEVER unlock non-Read tools.
    if q.app.tainted && q.door != DoorClass::Read {
        return RuntimeAllowEval::Denied {
            kind: RuntimeAllowDenialKind::TaintedTurn,
            reason: format!(
                "tainted turn restricts '{}' ({}) to read-only tools",
                q.call.name,
                q.door.as_str()
            ),
        };
    }
    // 3. Generic Tier 3 owner-only tools can NEVER be unlocked by runtime grants or elevations;
    //    `RosterAdmin` Tier 3 tools may ONLY be unlocked via an active owner-approved
    //    `PowerGroup::RosterAdmin` elevation (never via `ToolGrant`s).
    let is_tier3 = store.is_some_and(|s| is_tool_tier3_in_store(s, &q.call.name));
    let is_roster_tier3 = crate::tool_access::is_roster_admin_tier3_tool(&q.call.name);
    if is_tier3 && !is_roster_tier3 {
        return RuntimeAllowEval::Denied {
            kind: RuntimeAllowDenialKind::Tier3OwnerOnly,
            reason: format!(
                "Tier 3 owner-only tool '{}' cannot be unlocked via runtime grant or elevation",
                q.call.name
            ),
        };
    }
    // 4. Explicit `Deny` ToolGrant ALWAYS beats both Allow grants and active Elevations.
    let can_consume = consume_one_shot && !is_tier3 && !is_roster_tier3;
    match eval_tool_grants_at(store, session_grants, principal, q, now_ms, can_consume) {
        GrantEvalVerdict::ExplicitDeny { reason } => {
            return RuntimeAllowEval::Denied {
                kind: RuntimeAllowDenialKind::ExplicitDenyGrant,
                reason,
            };
        }
        GrantEvalVerdict::Allowed if !is_tier3 && !is_roster_tier3 => {
            return RuntimeAllowEval::Allowed;
        }
        GrantEvalVerdict::Allowed | GrantEvalVerdict::NoMatch => {}
    }
    // 5. Active, unexpired, initiator-bound time-boxed `Elevation` for the acting principal.
    if let (Some(store), Some(ctx)) = (store, ctx) {
        let elevations = match store.try_table_query::<Elevation>(
            TableQuery::new()
                .filter(Filter::eq("principal", ctx.acting_principal()))
                .filter(Filter::eq("status", "active")),
        ) {
            Ok(rows) => rows,
            Err(err) => {
                return RuntimeAllowEval::Denied {
                    kind: RuntimeAllowDenialKind::NoActiveGrantOrElevation,
                    reason: format!("failed to query elevations: {err}"),
                };
            }
        };
        if elevations.iter().any(|el| {
            !el.is_one_shot()
                && (!(is_tier3 || is_roster_tier3)
                    || (el.parsed_power_group() == PowerGroup::RosterAdmin
                        && ctx.has_owner_provenance()
                        && ctx.provenance() == InstructionProvenance::Directive))
                && el.matches_context(ctx, now_ms)
                && el.covers_tool(&q.call.name)
        }) {
            return RuntimeAllowEval::Allowed;
        }
    }
    if is_tier3 || is_roster_tier3 {
        return RuntimeAllowEval::Denied {
            kind: RuntimeAllowDenialKind::Tier3OwnerOnly,
            reason: format!(
                "Tier 3 tool '{}' requires Owner directive or active RosterAdmin elevation",
                q.call.name
            ),
        };
    }
    RuntimeAllowEval::Denied {
        kind: RuntimeAllowDenialKind::NoActiveGrantOrElevation,
        reason: format!(
            "no active ToolGrant or Elevation authorizes '{}' for '{}'",
            principal.trim(),
            q.call.name
        ),
    }
}

/// Composes [`TrustedContext`] provenance, immutable Tier 3 protection, explicit `Deny`-wins
/// [`ToolGrant`] rules, existing [`eval_tool_grants`], and active time-boxed [`Elevation`] grants
/// into a [`RuntimeAllowFn`] for `impromptu_turn::ToolPolicy`.
pub fn rbac_runtime_allow(store: Store, ctx: TrustedContext) -> RuntimeAllowFn {
    let store = Arc::new(store);
    let ctx = Arc::new(ctx);
    Arc::new(move |q: &RuntimeGrantQuery<'_>| {
        matches!(
            eval_rbac_runtime_allow_at(
                Some(&store),
                None,
                Some(&ctx),
                ctx.acting_principal(),
                q,
                store.now_ms(),
                true,
            ),
            RuntimeAllowEval::Allowed
        )
    })
}

