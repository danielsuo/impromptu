//! Pure non-LLM tool ABI: `DoorClass`, `ToolReplaySafety`, `ToolSpec`, `ToolAuthorizer`,
//! `TrustedConfig`, `FuncToolExt`, `ContextToolExt`, `OutputTurnExt`, and `tool_decl_from_func`.

use crate::plugin::ToolDecl;
use crate::rpc::schema::schema_for;
use crate::{
    BoxFut, Context, Event, EventQueue, Func, Input, Output, Preempted, RefFut, StateFn,
};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub const META_TOOL_SCHEMA: &str = "tool_schema";
pub const META_DOOR: &str = "door";
pub const META_REPLAY_SAFETY: &str = "replay_safety";
pub const META_UI_RENDERER: &str = "ui_renderer";
pub const META_STREAM_COALESCE: &str = "stream_coalesce";

/// Action reversibility class for tool governance and UI confirmation gates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DoorClass {
    Read,
    #[default]
    TwoWay,
    OneWay,
}

impl DoorClass {
    pub const fn as_str(self) -> &'static str {
        match self { Self::Read => "read", Self::TwoWay => "two_way", Self::OneWay => "one_way" }
    }

    /// Parses a validated canonical door slug (`"read"`, `"two_way"`, `"one_way"`).
    pub fn from_slug(slug: &str) -> Result<Self, String> {
        match slug {
            "read" => Ok(Self::Read),
            "two_way" => Ok(Self::TwoWay),
            "one_way" => Ok(Self::OneWay),
            other => Err(format!("invalid tool door '{other}' (expected one of: read, two_way, one_way)")),
        }
    }
}

/// Crash-recovery replay safety classification for a tool invocation (`INV-MP-07`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolReplaySafety {
    Safe,
    #[default]
    Unsafe,
}

impl ToolReplaySafety {
    pub const fn as_str(self) -> &'static str {
        match self { Self::Safe => "safe", Self::Unsafe => "unsafe" }
    }
    pub const fn is_safe(self) -> bool { matches!(self, Self::Safe) }
    pub const fn default_for_door(door: DoorClass) -> Self {
        match door { DoorClass::Read => Self::Safe, DoorClass::TwoWay | DoorClass::OneWay => Self::Unsafe }
    }
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "safe" => Ok(Self::Safe),
            "unsafe" => Ok(Self::Unsafe),
            other => Err(format!("invalid tool replay safety '{other}' (expected 'safe' or 'unsafe')")),
        }
    }
    /// Enforces `INV-MP-07`: `DoorClass::OneWay` MUST never be `Safe`.
    pub fn validate_for_door(self, door: DoorClass) -> Result<Self, String> {
        if door == DoorClass::OneWay && self == Self::Safe {
            return Err("DoorClass::OneWay tools must use ToolReplaySafety::Unsafe".into());
        }
        Ok(self)
    }
    pub const fn effective_for_door(self, door: DoorClass) -> Self {
        match door { DoorClass::OneWay => Self::Unsafe, DoorClass::Read | DoorClass::TwoWay => self }
    }
}

/// Pure tool specification carried by protocol bindings (`Binding.tools`) and adapters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    #[serde(default)]
    pub door: DoorClass,
    #[serde(default)]
    pub replay_safety: ToolReplaySafety,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_renderer: Option<String>,
}

impl ToolSpec {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
            door: DoorClass::TwoWay,
            replay_safety: ToolReplaySafety::Unsafe,
            timeout_ms: None,
            ui_renderer: None,
        }
    }

    pub fn with_door(mut self, door: DoorClass) -> Self {
        self.door = door;
        self.replay_safety = ToolReplaySafety::default_for_door(door);
        self
    }

    pub fn with_replay_safety(mut self, safety: ToolReplaySafety) -> Self {
        self.replay_safety = safety.effective_for_door(self.door);
        self
    }

    pub fn with_timeout_ms(mut self, timeout_ms: Option<u64>) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    pub fn with_ui_renderer(mut self, renderer: impl Into<String>) -> Self {
        let s = renderer.into();
        let trimmed = s.trim();
        self.ui_renderer = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }

    pub fn from_tool_decl(decl: &ToolDecl) -> Self {
        let door = DoorClass::from_slug(decl.effective_door_slug()).unwrap_or_default();
        Self {
            name: decl.name.clone(),
            description: decl.description.clone(),
            parameters: decl.parameters.clone(),
            door,
            replay_safety: ToolReplaySafety::default_for_door(door),
            timeout_ms: decl.timeout_ms,
            ui_renderer: decl.effective_ui_renderer().map(str::to_string),
        }
    }

    pub fn to_tool_decl(&self) -> ToolDecl {
        ToolDecl {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
            timeout_ms: self.timeout_ms,
            door: Some(self.door.as_str().to_string()),
            command: None,
            ui_renderer: self.ui_renderer.clone(),
        }
    }

    pub fn to_wire_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "parameters": self.parameters,
        })
    }
}

/// Pure non-LLM tool invocation passed to [`ToolAuthorizer`] and [`ContextToolExt`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolInvocation {
    pub id: String,
    pub name: String,
    pub args: Value,
}

/// Pure non-LLM tool outcome returned by [`ContextToolExt`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolOutcome {
    pub id: String,
    pub name: String,
    pub output: Result<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Value>,
}

/// Pure non-LLM execution-state slice inspected by [`ToolAuthorizer`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolAuthState {
    pub turns: u64,
    pub shutting_down: bool,
    pub tainted: bool,
    #[serde(default)]
    pub preserve_wire_tool_specs: bool,
    pub plugin_state: BTreeMap<String, Value>,
    pub tool_specs: Vec<Value>,
}

/// Effect of an active `net:<domain>` authorization grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NetGrantEffect {
    Allow,
    Deny,
}

/// Pure decoded `net:<domain>` authorization grant evaluated by [`evaluate_net_grants`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetGrant {
    pub id: String,
    pub pattern: String,
    pub effect: NetGrantEffect,
    pub one_shot: bool,
    pub created_at: i64,
}

/// Pure outbound network-access authorization request passed to [`ToolAuthorizer::check_net_access`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NetAccessRequest {
    /// Normalized candidate target hosts being evaluated.
    pub hosts: BTreeSet<String>,
    /// Effective fallback principal (from `trusted["principal"]` or host metadata).
    pub principal: Option<String>,
    /// Whether the caller may lift network isolation and consume `one_shot` grants on approval.
    pub can_lift: bool,
    /// Whether target extraction observed an ambiguous or dynamic destination.
    pub ambiguous: bool,
}

/// Outcome of checking active `net:<domain>` grants for a single tool invocation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NetGrantDecision {
    pub lifted: bool,
    pub consumed_grant_ids: Vec<String>,
    pub denied_hosts: BTreeSet<String>,
    pub unapproved_hosts: BTreeSet<String>,
    pub ambiguous: bool,
    pub mandatory: bool,
}

impl NetGrantDecision {
    /// Returns a non-escalatable decision for mandatory network isolation.
    pub fn mandatory(ambiguous: bool) -> Self {
        Self {
            ambiguous,
            mandatory: true,
            ..Self::default()
        }
    }

    /// Returns a fail-closed decision leaving every requested host unapproved.
    pub fn fail_closed(hosts: &BTreeSet<String>, ambiguous: bool) -> Self {
        Self {
            unapproved_hosts: hosts.clone(),
            ambiguous,
            ..Self::default()
        }
    }
}

/// Extracts the non-empty target pattern from a `net:<pattern>` or `domain:<pattern>` grant scope.
pub fn parse_net_scope_pattern(scope: &str) -> Option<&str> {
    let (kind, rest) = scope.trim().split_once(':')?;
    let val = rest.trim();
    if val.is_empty() {
        return None;
    }
    matches!(kind.trim().to_ascii_lowercase().as_str(), "net" | "domain").then_some(val)
}

/// Returns the canonical and bare lookup keys for matching a principal's network grants.
pub fn net_grant_principal_keys(principal: &str) -> Vec<String> {
    let p = principal.trim();
    if p.is_empty() {
        return Vec::new();
    }
    let mut keys = vec![p.to_string()];
    if let Some(bare) = p.strip_prefix("agent:") {
        if !bare.is_empty() {
            keys.push(bare.to_string());
        }
    } else if !p.contains(':') {
        keys.push(format!("agent:{p}"));
    }
    keys
}

/// Purely evaluates `req` against active `grants` using caller-supplied `covers` (allow) and
/// `denies` (deny) host-matching predicates.
///
/// Prefers reusable session grants over `one_shot` grants, reuses an already-chosen `one_shot`
/// grant across multiple covered hosts in the same invocation, and records spent `one_shot` IDs
/// under `scope_alias` only when `req.can_lift && !req.ambiguous` and every host is approved.
pub fn evaluate_net_grants(
    req: &NetAccessRequest,
    grants: &[NetGrant],
    scope_alias: &str,
    consumed: &mut BTreeMap<String, BTreeSet<String>>,
    covers: impl Fn(&str, &str) -> bool,
    denies: impl Fn(&str, &str) -> bool,
) -> NetGrantDecision {
    if req.hosts.is_empty() {
        return NetGrantDecision {
            ambiguous: req.ambiguous,
            ..NetGrantDecision::default()
        };
    }
    let mut denied_hosts = BTreeSet::new();
    for host in &req.hosts {
        if grants
            .iter()
            .any(|g| g.effect == NetGrantEffect::Deny && denies(&g.pattern, host))
        {
            denied_hosts.insert(host.clone());
        }
    }

    let mut unapproved_hosts = BTreeSet::new();
    let mut chosen_one_shot = BTreeSet::new();
    for host in &req.hosts {
        if denied_hosts.contains(host) {
            continue;
        }
        let has_session = grants.iter().any(|g| {
            g.effect == NetGrantEffect::Allow && !g.one_shot && covers(&g.pattern, host)
        });
        if has_session {
            continue;
        }
        let already_chosen = grants.iter().any(|g| {
            g.effect == NetGrantEffect::Allow
                && g.one_shot
                && chosen_one_shot.contains(&g.id)
                && covers(&g.pattern, host)
        });
        if already_chosen {
            continue;
        }
        if let Some(pick) = grants.iter().find(|g| {
            g.effect == NetGrantEffect::Allow
                && g.one_shot
                && !consumed.get(scope_alias).is_some_and(|spent| spent.contains(&g.id))
                && covers(&g.pattern, host)
        }) {
            chosen_one_shot.insert(pick.id.clone());
        } else {
            unapproved_hosts.insert(host.clone());
        }
    }

    if req.can_lift && !req.ambiguous && denied_hosts.is_empty() && unapproved_hosts.is_empty() {
        if !chosen_one_shot.is_empty() {
            consumed
                .entry(scope_alias.to_string())
                .or_default()
                .extend(chosen_one_shot.iter().cloned());
        }
        return NetGrantDecision {
            lifted: true,
            consumed_grant_ids: chosen_one_shot.into_iter().collect(),
            denied_hosts,
            unapproved_hosts,
            ambiguous: false,
            mandatory: false,
        };
    }

    NetGrantDecision {
        lifted: false,
        consumed_grant_ids: Vec::new(),
        denied_hosts,
        unapproved_hosts,
        ambiguous: req.ambiguous,
        mandatory: false,
    }
}

tokio::task_local! {
    static ACTIVE_TOOL_AUTH_CTX: Arc<Context>;
}

/// Runs `fut` with `ctx` installed as the task-local active [`Context`] for tool-authorization,
/// runtime-grant, and door-confirmation callbacks.
pub async fn scope_tool_auth_context<F, R>(ctx: Arc<Context>, fut: F) -> R
where
    F: Future<Output = R>,
{
    ACTIVE_TOOL_AUTH_CTX.scope(ctx, fut).await
}

/// Synchronously runs `f` with `ctx` installed as the task-local active [`Context`] for
/// tool-filtering callbacks.
pub fn scope_tool_auth_context_sync<F, R>(ctx: Arc<Context>, f: F) -> R
where
    F: FnOnce() -> R,
{
    ACTIVE_TOOL_AUTH_CTX.sync_scope(ctx, f)
}

/// Returns the active [`Context`] snapshot installed by [`scope_tool_auth_context`] or
/// [`scope_tool_auth_context_sync`], if any. Capture before crossing `tokio::spawn` or
/// `spawn_blocking`, because task-locals do not propagate into spawned tasks.
pub fn current_tool_auth_context() -> Option<Arc<Context>> {
    ACTIVE_TOOL_AUTH_CTX.try_with(Arc::clone).ok()
}

/// Host-installed authorization gate stored in [`Context::extensions`] so `core`-only plugins can
/// invoke the active turn runtime's shared-store clamp and scoped tool authorizer without
/// depending on the turn crate.
pub type ToolCallAuthGate =
    Arc<dyn Fn(Arc<Context>, ToolInvocation, DoorClass) -> BoxFut<Result<(), String>> + Send + Sync>;

/// Allow/deny tool name patterns returned by [`RolePolicyHook::load_and_install_role_policy`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleToolFilter {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

/// Optional host hook stored in [`Context::extensions`] that loads and installs a role-scoped
/// tool authorizer onto a forked child `Context` without coupling sibling plugin crates.
pub trait RolePolicyHook: Send + Sync {
    fn load_and_install_role_policy(
        &self,
        child_ctx: &mut Context,
        config_path: Option<&Path>,
        role: Option<&str>,
    ) -> Result<Option<RoleToolFilter>, String>;
}

/// Optional tool-authorization hook stored in [`Context::extensions`].
pub trait ToolAuthorizer: Send + Sync {
    fn filter_tool_names(
        &self,
        state: &ToolAuthState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>>;

    fn filter_visible_tool_names(
        &self,
        state: &ToolAuthState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        self.filter_tool_names(state, doors)
    }

    fn check_call<'a>(
        &'a self,
        state: &'a ToolAuthState,
        call: &'a ToolInvocation,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>>;

    fn check_call_dry_run<'a>(
        &'a self,
        state: &'a ToolAuthState,
        call: &'a ToolInvocation,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        self.check_call(state, call, door)
    }

    /// Authorizes outbound network access for `req.hosts` within the optional invocation
    /// [`Context`]. Defaults to fail-closed (`lifted = false`, all hosts unapproved).
    fn check_net_access<'a>(
        &'a self,
        _ctx: Option<&'a Context>,
        req: &'a NetAccessRequest,
    ) -> RefFut<'a, NetGrantDecision> {
        let decision = NetGrantDecision::fail_closed(&req.hosts, req.ambiguous);
        Box::pin(async move { decision })
    }
}

/// Baseline fail-closed [`ToolAuthorizer`] restricting tainted invocations to `Read` tools +
/// `return_output`.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultTaintAuthorizer;

impl ToolAuthorizer for DefaultTaintAuthorizer {
    fn filter_tool_names(
        &self,
        state: &ToolAuthState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        if !state.tainted {
            return None;
        }
        if state.tool_specs.is_empty() {
            Some(
                doors
                    .iter()
                    .filter(|(n, d)| *n == "return_output" || **d == DoorClass::Read)
                    .map(|(n, _)| n.clone())
                    .collect(),
            )
        } else {
            Some(
                state
                    .tool_specs
                    .iter()
                    .filter_map(|t| t["name"].as_str())
                    .filter(|n| {
                        *n == "return_output"
                            || doors.get(*n).copied().unwrap_or_default() == DoorClass::Read
                    })
                    .map(str::to_string)
                    .collect(),
            )
        }
    }

    fn check_call<'a>(
        &'a self,
        state: &'a ToolAuthState,
        call: &'a ToolInvocation,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            if state.tainted && door != DoorClass::Read && call.name != "return_output" {
                return Err(format!(
                    "tainted turn restricts '{}' ({}) to read-only tools",
                    call.name,
                    door.as_str()
                ));
            }
            Ok(())
        })
    }
}

/// Trusted host-only configuration map stored in [`Context::extensions`].
#[derive(Debug, Clone, Default)]
pub struct TrustedConfig(pub Arc<BTreeMap<String, Value>>);

/// Host-only scope attached strictly during idle pre-start event tracing/dispatch so `trace.*`
/// and tool authorization observe the triggering event's Store partition while
/// `trusted["turn_store"]` remains absent until the turn actually begins.
#[derive(Clone)]
struct PendingTraceTurnStore(Value);

fn is_valid_segment(raw: &str, max_len: usize) -> bool {
    !raw.is_empty()
        && raw.len() <= max_len
        && raw.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(super) fn validate_turn_store_shape(obj: &Map<String, Value>) -> Result<(), String> {
    for key in ["allowed_read", "allowed_write"] {
        if let Some(v) = obj.get(key) {
            if !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)) {
                return Err(format!("permission denied: malformed turn_store.{key}"));
            }
        }
    }
    for key in ["origin_uid", "initiating_principal", "provenance"] {
        if let Some(v) = obj.get(key) {
            if !v.is_string() {
                return Err(format!("permission denied: malformed turn_store.{key}"));
            }
        }
    }
    if obj.get("origin_remote").is_some_and(|v| !v.is_boolean()) {
        return Err("permission denied: malformed turn_store.origin_remote".into());
    }
    if obj.get("partition_key").is_some_and(|v| !v.is_null() && !v.is_string()) {
        return Err("permission denied: malformed turn_store.partition_key".into());
    }
    Ok(())
}

impl TrustedConfig {
    pub const TRUST_TIER_OWNER: &'static str = "owner";
    pub const TRUST_TIER_SHARED: &'static str = "shared";
    pub const DEFAULT_ACL_HASH: &'static str = "default";
    pub const MAX_STORE_ALIAS_LEN: usize = 64;
    pub const MAX_ACL_HASH_LEN: usize = 128;

    pub fn get_from(ctx: &Context) -> Arc<BTreeMap<String, Value>> {
        ctx.extensions.get::<TrustedConfig>().map(|t| Arc::clone(&t.0)).unwrap_or_default()
    }

    pub fn set_on(ctx: &mut Context, key: impl Into<String>, value: impl Into<Value>) {
        let mut map = Self::get_from(ctx);
        Arc::make_mut(&mut map).insert(key.into(), value.into());
        ctx.extensions.insert(TrustedConfig(map));
    }

    pub fn set_map_on(ctx: &mut Context, map: Arc<BTreeMap<String, Value>>) {
        ctx.extensions.insert(TrustedConfig(map));
    }

    pub fn remove_from(ctx: &mut Context, key: &str) -> Option<Value> {
        let mut map = Self::get_from(ctx);
        let removed = Arc::make_mut(&mut map).remove(key);
        ctx.extensions.insert(TrustedConfig(map));
        removed
    }

    pub fn is_valid_store_alias(alias: &str) -> bool {
        is_valid_segment(alias, Self::MAX_STORE_ALIAS_LEN)
    }

    pub fn validate_trust_tier(raw: &str) -> Result<&'static str, String> {
        match raw {
            Self::TRUST_TIER_OWNER => Ok(Self::TRUST_TIER_OWNER),
            Self::TRUST_TIER_SHARED => Ok(Self::TRUST_TIER_SHARED),
            _ => Err(
                "permission denied: invalid partition trust_tier (expected 'owner' or 'shared')"
                    .into(),
            ),
        }
    }

    pub fn normalize_acl_hash(raw: &str) -> Result<String, String> {
        if raw.is_empty() {
            return Ok(Self::DEFAULT_ACL_HASH.to_string());
        }
        if is_valid_segment(raw, Self::MAX_ACL_HASH_LEN) {
            Ok(raw.to_string())
        } else {
            Err("permission denied: invalid turn_store acl_hash".into())
        }
    }

    pub fn validate_partition(
        store_alias: &str,
        trust_tier: &str,
        acl_hash: &str,
    ) -> Result<(String, &'static str, String), String> {
        if !Self::is_valid_store_alias(store_alias) {
            return Err("permission denied: invalid partition store_alias".into());
        }
        let tier = Self::validate_trust_tier(trust_tier)?;
        let acl = Self::normalize_acl_hash(acl_hash)?;
        Ok((store_alias.to_string(), tier, acl))
    }

    pub fn partition_dir(
        state_dir: &Path,
        store_alias: &str,
        trust_tier: &str,
        acl_hash: &str,
    ) -> Result<PathBuf, String> {
        let (alias, tier, acl) = Self::validate_partition(store_alias, trust_tier, acl_hash)?;
        Ok(state_dir.join("partitions").join(alias).join(tier).join(acl))
    }

    pub fn parse_turn_store_partition(
        raw_scope: Option<&Value>,
        host_stores: Option<&Value>,
    ) -> Result<Option<(String, &'static str, String)>, String> {
        let Some(raw) = raw_scope.filter(|v| !v.is_null()) else { return Ok(None) };
        let obj = raw.as_object().ok_or("permission denied: malformed trusted turn_store scope")?;
        validate_turn_store_shape(obj)?;
        let alias = match obj.get("origin_alias") {
            Some(Value::String(s)) if !s.trim().is_empty() => {
                if !Self::is_valid_store_alias(s) {
                    return Err("permission denied: trusted turn_store scope has invalid origin_alias".into());
                }
                s.as_str()
            }
            Some(Value::String(_)) | None | Some(Value::Null) => {
                return Err("permission denied: trusted turn_store scope missing origin_alias".into());
            }
            Some(_) => return Err("permission denied: trusted turn_store scope has invalid origin_alias".into()),
        };
        let acl = match obj.get("acl_hash") {
            None | Some(Value::Null) => Self::DEFAULT_ACL_HASH.to_string(),
            Some(Value::String(s)) => Self::normalize_acl_hash(s)?,
            Some(_) => return Err("permission denied: invalid turn_store acl_hash".into()),
        };
        let scope_personal = match obj.get("origin_profile") {
            Some(Value::String(p)) => match p.trim() {
                "personal" => true,
                "shared" | "" => false,
                _ => return Err("permission denied: trusted turn_store scope has invalid origin_profile".into()),
            },
            None | Some(Value::Null) => false,
            Some(_) => return Err("permission denied: trusted turn_store scope has invalid origin_profile".into()),
        };
        let host_allows_personal = match host_stores {
            None | Some(Value::Null) => true,
            Some(Value::Object(map)) => {
                for v in map.values() {
                    let Some(obj) = v.as_object() else {
                        return Err("permission denied: malformed trusted store entry".into());
                    };
                    if !matches!(
                        obj.get("primary"),
                        None | Some(Value::Null) | Some(Value::Bool(_))
                    ) {
                        return Err("permission denied: malformed trusted store entry".into());
                    }
                }
                let entry = map
                    .get(alias)
                    .ok_or_else(|| format!("permission denied: unknown store '{alias}'"))?
                    .as_object()
                    .ok_or("permission denied: malformed trusted store entry")?;
                let is_pri = map
                    .iter()
                    .find(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))
                    .or_else(|| map.iter().next())
                    .is_some_and(|(k, _)| k == alias);
                let host_pri = match entry.get("primary") {
                    None | Some(Value::Null) => is_pri,
                    Some(Value::Bool(b)) => *b,
                    Some(_) => {
                        return Err("permission denied: malformed trusted store entry".into());
                    }
                };
                let host_personal = match entry.get("profile") {
                    None | Some(Value::Null) => true,
                    Some(Value::String(p)) => p.trim() == "personal",
                    Some(_) => false,
                };
                host_pri && host_personal
            }
            Some(_) => return Err("permission denied: malformed trusted stores map".into()),
        };
        let tier = if scope_personal && host_allows_personal {
            Self::TRUST_TIER_OWNER
        } else {
            Self::TRUST_TIER_SHARED
        };
        Ok(Some((alias.to_string(), tier, acl)))
    }

    pub fn non_default_turn_partition(
        trusted: &BTreeMap<String, Value>,
    ) -> Result<Option<(String, &'static str, String)>, String> {
        Self::non_default_turn_partition_with_stores(
            trusted.get(super::trust::TRUSTED_TURN_STORE_KEY),
            trusted.get(super::trust::TRUSTED_STORES_KEY),
        )
    }

    pub fn non_default_turn_partition_with_stores(
        raw_scope: Option<&Value>,
        host_stores: Option<&Value>,
    ) -> Result<Option<(String, &'static str, String)>, String> {
        let Some((alias, tier, acl)) = Self::parse_turn_store_partition(raw_scope, host_stores)?
        else {
            return Ok(None);
        };
        if tier == Self::TRUST_TIER_OWNER && acl == Self::DEFAULT_ACL_HASH {
            return Ok(None);
        }
        Ok(Some((alias, tier, acl)))
    }

    /// Reads the host-only pre-start trace `turn_store` scope attached to `ctx`, if any.
    pub fn pending_trace_turn_store(ctx: &Context) -> Option<Value> {
        ctx.extensions.get::<PendingTraceTurnStore>().map(|p| p.0.clone())
    }

    /// Attaches a host-only pre-start trace `turn_store` scope to `ctx` without populating
    /// `trusted["turn_store"]`.
    pub fn set_pending_trace_turn_store(ctx: &mut Context, scope: Value) {
        ctx.extensions.insert(PendingTraceTurnStore(scope));
    }

    /// Removes and returns any host-only pre-start trace `turn_store` scope attached to `ctx`.
    pub fn take_pending_trace_turn_store(ctx: &mut Context) -> Option<Value> {
        ctx.extensions.remove::<PendingTraceTurnStore>().map(|p| p.0.clone())
    }

    /// Returns the active `trusted["turn_store"]` value, or the host-only pre-start trace scope
    /// attached while an idle event is being traced/dispatched before `turn.start`.
    pub fn effective_turn_store(ctx: &Context) -> Option<Value> {
        Self::get_from(ctx)
            .get(super::trust::TRUSTED_TURN_STORE_KEY)
            .filter(|v| !v.is_null())
            .cloned()
            .or_else(|| Self::pending_trace_turn_store(ctx))
    }

    /// Resolves the non-default partition for `trace.*` recording, falling back to the
    /// host-only pre-start trace scope when `trusted["turn_store"]` is not yet installed.
    pub fn non_default_trace_partition(
        ctx: &Context,
    ) -> Result<Option<(String, &'static str, String)>, String> {
        let trusted = Self::get_from(ctx);
        let raw = Self::effective_turn_store(ctx);
        Self::non_default_turn_partition_with_stores(
            raw.as_ref(),
            trusted.get(super::trust::TRUSTED_STORES_KEY),
        )
    }
}

/// Multimodal raw JSON part list carried in [`Output::extensions`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolParts(pub Vec<Value>);

/// Pure turn/tool control directive stored in [`Output::extensions`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolOutputDirective {
    pub tainted: bool,
    pub retry: bool,
    pub compact: bool,
    pub fail_reason: Option<String>,
    pub allow_tools: Vec<String>,
    pub deny_tools: Vec<String>,
}

/// Tool/turn-aware builders & accessors on [`Output`] backed by `state_patch` and `extensions`.
pub trait OutputTurnExt: Sized {
    fn with_plugin_state<T: Serialize>(self, key: impl Into<String>, val: &T) -> Self;
    fn with_parts(self, parts: Vec<Value>) -> Self;
    fn with_tainted(self, tainted: bool) -> Self;
    fn with_allow_tools(self, allow: Vec<String>) -> Self;
    fn with_deny_tools(self, deny: Vec<String>) -> Self;
    fn with_retry(self, retry: bool) -> Self;
    fn with_compact(self, compact: bool) -> Self;
    fn with_fail(self, reason: impl Into<String>) -> Self;
    fn parts(&self) -> Vec<Value>;
    fn set_parts(&mut self, parts: Vec<Value>);
    fn tainted(&self) -> bool;
    fn retry(&self) -> bool;
    fn compact(&self) -> bool;
    fn fail_reason(&self) -> Option<String>;
    fn output_directive(&self) -> Option<Arc<ToolOutputDirective>>;
}

fn update_output_directive(out: &mut Output, f: impl FnOnce(&mut ToolOutputDirective)) {
    let mut dir = out
        .extensions
        .get::<ToolOutputDirective>()
        .map(|d| (*d).clone())
        .unwrap_or_default();
    f(&mut dir);
    out.extensions.insert(dir);
}

impl OutputTurnExt for Output {
    fn with_plugin_state<T: Serialize>(mut self, key: impl Into<String>, val: &T) -> Self {
        if let Ok(v) = serde_json::to_value(val) {
            self.state_patch.insert(key.into(), Some(v));
        }
        self
    }

    fn with_parts(mut self, parts: Vec<Value>) -> Self {
        self.set_parts(parts);
        self
    }

    fn with_tainted(mut self, tainted: bool) -> Self {
        if tainted {
            update_output_directive(&mut self, |d| d.tainted = true);
        }
        self
    }

    fn with_allow_tools(mut self, allow: Vec<String>) -> Self {
        update_output_directive(&mut self, |d| d.allow_tools = allow);
        self
    }

    fn with_deny_tools(mut self, deny: Vec<String>) -> Self {
        update_output_directive(&mut self, |d| {
            for t in deny {
                if !d.deny_tools.contains(&t) {
                    d.deny_tools.push(t);
                }
            }
        });
        self
    }

    fn with_retry(mut self, retry: bool) -> Self {
        if retry {
            update_output_directive(&mut self, |d| d.retry = true);
        }
        self
    }

    fn with_compact(mut self, compact: bool) -> Self {
        if compact {
            update_output_directive(&mut self, |d| d.compact = true);
        }
        self
    }

    fn with_fail(mut self, reason: impl Into<String>) -> Self {
        let r = reason.into();
        update_output_directive(&mut self, |d| d.fail_reason = Some(r));
        self
    }

    fn parts(&self) -> Vec<Value> {
        self.extensions.get::<ToolParts>().map(|p| p.0.clone()).unwrap_or_default()
    }

    fn set_parts(&mut self, parts: Vec<Value>) {
        if parts.is_empty() {
            let _ = self.extensions.remove::<ToolParts>();
        } else {
            self.extensions.insert(ToolParts(parts));
        }
    }

    fn tainted(&self) -> bool {
        self.extensions.get::<ToolOutputDirective>().is_some_and(|d| d.tainted)
    }

    fn retry(&self) -> bool {
        self.extensions.get::<ToolOutputDirective>().is_some_and(|d| d.retry)
    }

    fn compact(&self) -> bool {
        self.extensions.get::<ToolOutputDirective>().is_some_and(|d| d.compact)
    }

    fn fail_reason(&self) -> Option<String> {
        self.extensions
            .get::<ToolOutputDirective>()
            .and_then(|d| d.fail_reason.clone())
    }

    fn output_directive(&self) -> Option<Arc<ToolOutputDirective>> {
        self.extensions.get::<ToolOutputDirective>()
    }
}

/// Parses a `serde_json::Value` into `T`, mapping top-level `Value::Null` to `T::default()`.
pub fn parse_null_default<T: DeserializeOwned + Default>(value: Value) -> Result<T, String> {
    if value.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

/// Sorts and deduplicates `tool_specs` deterministically by tool name (`BTreeMap`).
pub fn sort_tool_specs(specs: &mut Vec<Value>) {
    let mut ordered: BTreeMap<String, Value> = BTreeMap::new();
    let mut unnamed = Vec::new();
    for spec in specs.drain(..) {
        match spec["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => {
                ordered.insert(name.to_string(), spec);
            }
            None => unnamed.push(spec),
        }
    }
    specs.extend(ordered.into_values());
    specs.extend(unnamed);
}

fn parse_char_class(pat: &[char], idx: usize, ch: char) -> Option<(bool, usize)> {
    let mut i = idx + 1;
    if i >= pat.len() {
        return None;
    }
    let negate = matches!(pat[i], '!' | '^');
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < pat.len() {
        if pat[i] == ']' && !first {
            return Some((matched ^ negate, i + 1));
        }
        first = false;
        let lo = pat[i];
        if i + 2 < pat.len() && pat[i + 1] == '-' && pat[i + 2] != ']' {
            let hi = pat[i + 2];
            if lo <= ch && ch <= hi {
                matched = true;
            }
            i += 3;
        } else {
            if ch == lo {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

fn glob_match_chars(pat: &[char], text: &[char], depth: usize) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < text.len() {
        if depth < 16
            && pat[pi..].starts_with(&['*', '*', '/'])
            && (pi == 0 || pat[pi - 1] == '/')
            && (ti == 0 || text[ti - 1] == '/')
        {
            let mut next_pi = pi + 3;
            while pat[next_pi..].starts_with(&['*', '*', '/']) {
                next_pi += 3;
            }
            if glob_match_chars(&pat[next_pi..], &text[ti..], depth + 1) {
                return true;
            }
        }
        if pi < pat.len() && pat[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < pat.len() && pat[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '[' {
            if let Some((ok, next_pi)) = parse_char_class(pat, pi, text[ti]) {
                if ok {
                    pi = next_pi;
                    ti += 1;
                    continue;
                }
            }
            if let Some(sp) = star_pi {
                star_ti += 1;
                ti = star_ti;
                pi = sp + 1;
            } else {
                return false;
            }
        } else if pi < pat.len() && pat[pi] == text[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    loop {
        if depth < 16
            && pat[pi..].starts_with(&['*', '*', '/'])
            && (pi == 0 || pat[pi - 1] == '/')
            && (ti == 0 || text[ti - 1] == '/')
        {
            pi += 3;
            continue;
        }
        if pi < pat.len() && pat[pi] == '*' {
            pi += 1;
            continue;
        }
        break;
    }
    pi == pat.len()
}

fn find_top_level_brace_group(pat: &str) -> Option<(usize, usize, Vec<&str>)> {
    let bytes = pat.as_bytes();
    let mut i = 0;
    let mut in_class = false;
    while i < bytes.len() {
        match bytes[i] {
            b'[' if !in_class => in_class = true,
            b']' if in_class => in_class = false,
            b'{' if !in_class => {
                let start = i;
                let mut depth = 1usize;
                let mut j = i + 1;
                let mut cls = false;
                let mut opts = Vec::new();
                let mut opt_start = i + 1;
                while j < bytes.len() {
                    match bytes[j] {
                        b'[' if !cls => cls = true,
                        b']' if cls => cls = false,
                        b'{' if !cls => depth += 1,
                        b',' if !cls && depth == 1 => {
                            opts.push(&pat[opt_start..j]);
                            opt_start = j + 1;
                        }
                        b'}' if !cls => {
                            depth -= 1;
                            if depth == 0 {
                                opts.push(&pat[opt_start..j]);
                                return Some((start, j, opts));
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                return None;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Returns `true` when `glob` matches `text` (`*`, `?`, `[...]`, zero-segment `**/`, and `{a,b}`).
pub fn glob_match(glob: &str, text: &str) -> bool {
    let mut budget = 256usize;
    glob_match_depth(glob, text, 0, &mut budget)
}

fn glob_match_depth(glob: &str, text: &str, depth: usize, budget: &mut usize) -> bool {
    if depth < 16 && *budget > 0 {
        if let Some((open, close, opts)) = find_top_level_brace_group(glob) {
            if opts.len() > 1 {
                let prefix = &glob[..open];
                let suffix = &glob[close + 1..];
                return opts.into_iter().any(|opt| {
                    if *budget == 0 {
                        return false;
                    }
                    *budget -= 1;
                    glob_match_depth(&format!("{prefix}{opt}{suffix}"), text, depth + 1, budget)
                });
            }
        }
    }
    let p: Vec<char> = glob.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_chars(&p, &t, 0)
}

/// Returns `true` when `patterns` is empty or at least one glob pattern matches `tool`.
pub fn allows_tool_patterns(patterns: &[String], tool: &str) -> bool {
    patterns.is_empty()
        || patterns.iter().any(|p| glob_match(p.trim_matches(['"', '\'', ' ']), tool))
}

/// Tool schema, [`DoorClass`], [`ToolReplaySafety`], UI renderer, and stream-coalescing metadata
/// over [`Func::meta`].
pub trait FuncToolExt: Sized {
    fn tool<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        schema: Value,
        f: impl Fn(Input) -> Fut + Send + Sync + 'static,
    ) -> Func;
    fn tool_with_state<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        schema: Value,
        f: impl Fn(Input, Option<StateFn>) -> Fut + Send + Sync + 'static,
    ) -> Func;
    fn tool_typed<T: JsonSchema + DeserializeOwned + Send + 'static, F: Fn(T, Input) -> Fut + Send + Sync + 'static, Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        name: &str, desc: &str, f: F,
    ) -> Func;
    fn tool_typed_with_door<T: JsonSchema + DeserializeOwned + Send + 'static, F: Fn(T, Input) -> Fut + Send + Sync + 'static, Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        name: &str, desc: &str, door: DoorClass, f: F,
    ) -> Func;
    fn tool_typed_null_safe_with_door<T: JsonSchema + DeserializeOwned + Default + Send + 'static, F: Fn(T, Input) -> Fut + Send + Sync + 'static, Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        name: &str, desc: &str, door: DoorClass, f: F,
    ) -> Func;
    fn with_door(self, door: DoorClass) -> Self;
    fn with_replay_safety(self, safety: ToolReplaySafety) -> Self;
    fn with_ui_renderer(self, renderer: impl Into<String>) -> Self;
    fn with_stream_coalesce(self, coalesce: bool) -> Self;
    fn tool_schema(&self) -> Option<&Value>;
    fn is_tool(&self) -> bool;
    fn door(&self) -> DoorClass;
    fn replay_safety(&self) -> ToolReplaySafety;
    fn ui_renderer(&self) -> Option<&str>;
    fn stream_coalesce(&self) -> bool;
}

fn build_typed_tool<T: JsonSchema + Send + 'static, F: Fn(T, Input) -> Fut + Send + Sync + 'static, Fut: Future<Output = Result<Output, String>> + Send + 'static>(
    name: &str, desc: &str, door: DoorClass, parse: fn(&Input) -> Result<T, String>, f: F,
) -> Func {
    let (tn, f) = (name.to_string(), Arc::new(f));
    let spec = json!({"name": name, "description": desc, "parameters": schema_for::<T>()});
    Func::tool(spec, move |i| {
        let (f, tn) = (Arc::clone(&f), tn.clone());
        async move {
            let parsed = parse(&i).map_err(|e| format!("Invalid arguments for '{tn}': {e}"))?;
            f(parsed, i).await
        }
    })
    .with_door(door)
}

impl FuncToolExt for Func {
    fn tool<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        schema: Value, f: impl Fn(Input) -> Fut + Send + Sync + 'static,
    ) -> Func { Self::tool_with_state(schema, move |i, _| f(i)) }

    fn tool_with_state<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        schema: Value, f: impl Fn(Input, Option<StateFn>) -> Fut + Send + Sync + 'static,
    ) -> Func {
        let name = schema["name"].as_str().unwrap_or("").to_string();
        let meta = json!({ META_TOOL_SCHEMA: schema, META_DOOR: DoorClass::TwoWay.as_str() });
        Func::new(name, std::iter::empty::<&str>(), meta, Arc::new(move |i, s| Box::pin(f(i, s))))
    }

    fn tool_typed<T: JsonSchema + DeserializeOwned + Send + 'static, F: Fn(T, Input) -> Fut + Send + Sync + 'static, Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        name: &str, desc: &str, f: F,
    ) -> Func { Self::tool_typed_with_door(name, desc, DoorClass::TwoWay, f) }

    fn tool_typed_with_door<T: JsonSchema + DeserializeOwned + Send + 'static, F: Fn(T, Input) -> Fut + Send + Sync + 'static, Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        name: &str, desc: &str, door: DoorClass, f: F,
    ) -> Func { build_typed_tool(name, desc, door, |i| i.parse(), f) }

    fn tool_typed_null_safe_with_door<T: JsonSchema + DeserializeOwned + Default + Send + 'static, F: Fn(T, Input) -> Fut + Send + Sync + 'static, Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        name: &str, desc: &str, door: DoorClass, f: F,
    ) -> Func { build_typed_tool(name, desc, door, |i| parse_null_default(i.event.payload.clone()), f) }

    fn with_door(self, door: DoorClass) -> Self {
        let out = self.with_meta_field(META_DOOR, json!(door.as_str()));
        if door == DoorClass::OneWay {
            out.with_meta_field(META_REPLAY_SAFETY, json!(ToolReplaySafety::Unsafe.as_str()))
        } else {
            out
        }
    }

    fn with_replay_safety(self, safety: ToolReplaySafety) -> Self {
        let effective = safety.effective_for_door(self.door());
        self.with_meta_field(META_REPLAY_SAFETY, json!(effective.as_str()))
    }

    fn with_ui_renderer(mut self, renderer: impl Into<String>) -> Self {
        let s = renderer.into();
        let trimmed = s.trim();
        if trimmed.is_empty() {
            if let Some(obj) = self.meta.as_object_mut() {
                obj.remove(META_UI_RENDERER);
            }
            self
        } else {
            self.with_meta_field(META_UI_RENDERER, json!(trimmed))
        }
    }

    fn with_stream_coalesce(self, coalesce: bool) -> Self {
        self.with_meta_field(META_STREAM_COALESCE, json!(coalesce))
    }

    fn tool_schema(&self) -> Option<&Value> {
        self.meta.get(META_TOOL_SCHEMA).filter(|v| !v.is_null())
    }

    fn is_tool(&self) -> bool {
        self.tool_schema().is_some()
    }

    fn door(&self) -> DoorClass {
        self.meta
            .get(META_DOOR)
            .and_then(|v| serde_json::from_value::<DoorClass>(v.clone()).ok())
            .unwrap_or_default()
    }

    fn replay_safety(&self) -> ToolReplaySafety {
        let door = self.door();
        if door == DoorClass::OneWay {
            return ToolReplaySafety::Unsafe;
        }
        self.meta
            .get(META_REPLAY_SAFETY)
            .and_then(Value::as_str)
            .and_then(|raw| ToolReplaySafety::parse(raw).ok())
            .unwrap_or_else(|| ToolReplaySafety::default_for_door(door))
            .effective_for_door(door)
    }

    fn ui_renderer(&self) -> Option<&str> {
        self.meta.get(META_UI_RENDERER).and_then(Value::as_str).filter(|s| !s.is_empty())
    }

    fn stream_coalesce(&self) -> bool {
        self.meta.get(META_STREAM_COALESCE).and_then(Value::as_bool).unwrap_or(false)
    }
}

/// Extracts a [`ToolDecl`] from a [`Func`] (`name`, `description`, `parameters`, `door`, `ui_renderer`).
pub fn tool_decl_from_func(func: &Func, timeout_ms: Option<u64>) -> ToolDecl {
    let schema = func.tool_schema();
    let description = schema
        .as_ref()
        .and_then(|s| s.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let parameters = schema
        .as_ref()
        .and_then(|s| s.get("parameters"))
        .cloned()
        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
    ToolDecl {
        name: func.name.clone(),
        description,
        parameters,
        timeout_ms,
        door: Some(func.door().as_str().to_string()),
        command: None,
        ui_renderer: func.ui_renderer().map(str::to_string),
    }
}

/// Extracts a [`ToolSpec`] from a [`Func`].
pub fn tool_spec_from_func(func: &Func, timeout_ms: Option<u64>) -> ToolSpec {
    ToolSpec::from_tool_decl(&tool_decl_from_func(func, timeout_ms))
        .with_replay_safety(func.replay_safety())
}

/// Tool registration, [`TrustedConfig`] access, policy queries, and checked execution on [`Context`].
pub trait ContextToolExt {
    fn tool(&mut self, func: Func) -> &mut Self;
    fn tool_doors(&self) -> BTreeMap<String, DoorClass>;
    fn tool_replay_safety(&self, name: &str) -> ToolReplaySafety;
    fn tool_replay_safeties(&self) -> BTreeMap<String, ToolReplaySafety>;
    fn tool_registry_entries(&self) -> BTreeMap<String, (DoorClass, ToolReplaySafety)>;
    fn base_tool_specs(&self) -> Vec<Value>;
    fn trusted(&self) -> Arc<BTreeMap<String, Value>>;
    fn set_trusted(&mut self, key: impl Into<String>, value: impl Into<Value>) -> &mut Self;
    fn set_trusted_map(&mut self, map: Arc<BTreeMap<String, Value>>) -> &mut Self;
    fn remove_trusted(&mut self, key: &str) -> Option<Value>;
    fn tool_auth_state(&self) -> ToolAuthState;
    fn set_tool_auth_state(&mut self, state: ToolAuthState) -> &mut Self;
    fn authorized_tool_names(&self) -> Option<Vec<String>>;
    fn visible_tool_names(&self) -> Option<Vec<String>>;
    fn invoke_tools_checked<'a>(
        &'a mut self,
        calls: Vec<ToolInvocation>,
        turn: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<Vec<ToolOutcome>, Preempted>>;
    fn invoke_tool_checked<'a>(
        &'a mut self,
        call: ToolInvocation,
        turn: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<ToolOutcome, Preempted>>;
}

impl ContextToolExt for Context {
    fn tool(&mut self, func: Func) -> &mut Self {
        self.func(func);
        let mut st = self.tool_auth_state();
        st.tool_specs = self.base_tool_specs();
        self.extensions.insert(st);
        self
    }

    fn tool_doors(&self) -> BTreeMap<String, DoorClass> {
        self.funcs
            .iter()
            .filter(|f| f.is_tool())
            .map(|f| (f.name.clone(), f.door()))
            .collect()
    }

    fn tool_replay_safety(&self, name: &str) -> ToolReplaySafety {
        self.funcs
            .iter()
            .find(|f| f.is_tool() && f.name == name)
            .map(FuncToolExt::replay_safety)
            .unwrap_or_default()
    }

    fn tool_replay_safeties(&self) -> BTreeMap<String, ToolReplaySafety> {
        self.funcs
            .iter()
            .filter(|f| f.is_tool())
            .map(|f| (f.name.clone(), f.replay_safety()))
            .collect()
    }

    fn tool_registry_entries(&self) -> BTreeMap<String, (DoorClass, ToolReplaySafety)> {
        self.funcs
            .iter()
            .filter(|f| f.is_tool())
            .map(|f| (f.name.clone(), (f.door(), f.replay_safety())))
            .collect()
    }

    fn base_tool_specs(&self) -> Vec<Value> {
        let mut specs: Vec<Value> =
            self.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect();
        sort_tool_specs(&mut specs);
        specs
    }

    fn trusted(&self) -> Arc<BTreeMap<String, Value>> {
        TrustedConfig::get_from(self)
    }

    fn set_trusted(&mut self, key: impl Into<String>, value: impl Into<Value>) -> &mut Self {
        TrustedConfig::set_on(self, key, value);
        self
    }

    fn set_trusted_map(&mut self, map: Arc<BTreeMap<String, Value>>) -> &mut Self {
        TrustedConfig::set_map_on(self, map);
        self
    }

    fn remove_trusted(&mut self, key: &str) -> Option<Value> {
        TrustedConfig::remove_from(self, key)
    }

    fn tool_auth_state(&self) -> ToolAuthState {
        let mut st = self
            .extensions
            .get::<ToolAuthState>()
            .map(|s| (*s).clone())
            .unwrap_or_default();
        if st.tool_specs.is_empty() {
            st.tool_specs = self.base_tool_specs();
        }
        st.shutting_down |= self.shutting_down;
        st
    }

    fn set_tool_auth_state(&mut self, state: ToolAuthState) -> &mut Self {
        self.extensions.insert(state);
        self
    }

    fn authorized_tool_names(&self) -> Option<Vec<String>> {
        let doors = self.tool_doors();
        let st = self.tool_auth_state();
        if let Some(auth) = self.extensions.get::<Arc<dyn ToolAuthorizer>>() {
            auth.filter_tool_names(&st, &doors)
        } else {
            DefaultTaintAuthorizer.filter_tool_names(&st, &doors)
        }
    }

    fn visible_tool_names(&self) -> Option<Vec<String>> {
        let doors = self.tool_doors();
        let st = self.tool_auth_state();
        if let Some(auth) = self.extensions.get::<Arc<dyn ToolAuthorizer>>() {
            auth.filter_visible_tool_names(&st, &doors)
        } else {
            self.authorized_tool_names()
        }
    }

    fn invoke_tools_checked<'a>(
        &'a mut self,
        calls: Vec<ToolInvocation>,
        turn: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<Vec<ToolOutcome>, Preempted>> {
        Box::pin(async move {
            let st = self.tool_auth_state();
            let auth = self.extensions.get::<Arc<dyn ToolAuthorizer>>();
            let mut slots: Vec<Option<Result<Output, String>>> = vec![None; calls.len()];
            let mut set: JoinSet<(usize, Result<Output, String>)> = JoinSet::new();

            for (idx, call) in calls.iter().enumerate() {
                let found = self.funcs.iter().find(|f| f.is_tool() && f.name == call.name).cloned();
                let door = found.as_ref().map_or(DoorClass::TwoWay, FuncToolExt::door);
                let auth_res = match &auth {
                    Some(a) => a.check_call(&st, call, door).await,
                    None => DefaultTaintAuthorizer.check_call(&st, call, door).await,
                };
                if let Err(err) = auth_res {
                    slots[idx] = Some(Err(err));
                    continue;
                }
                if let Some(f) = found {
                    let mut snap = self.clone();
                    snap.cancel = stop.child_token();
                    let inp = Input::new(&call.name, Event::new("tool.invoke", call.args.clone()), turn)
                        .with_ctx(Arc::new(snap));
                    let state_fn = self.state_fn();
                    set.spawn(async move {
                        let out = f.invoke(inp, state_fn).await;
                        (idx, out)
                    });
                } else {
                    slots[idx] = Some(Err(format!("unknown tool '{}'", call.name)));
                }
            }

            let mut panicked = false;
            while let Some(res) = self.race_preempt(q, stop, set.join_next()).await? {
                match res {
                    Ok((i, out)) => slots[i] = Some(out),
                    Err(e) if e.is_panic() => panicked = true,
                    Err(_) => {}
                }
            }

            let fallback_err = if panicked { "tool worker panicked" } else { "tool task cancelled" };
            let mut outcomes = Vec::with_capacity(calls.len());
            for (idx, call) in calls.into_iter().enumerate() {
                let raw = slots[idx].take().unwrap_or_else(|| Err(fallback_err.into()));
                let mut parts = Vec::new();
                let output = match raw {
                    Ok(mut out) => {
                        parts = out.parts();
                        let val = std::mem::take(&mut out.value);
                        if out.tainted() {
                            let mut next_st = self.tool_auth_state();
                            next_st.tainted = true;
                            self.set_tool_auth_state(next_st);
                        }
                        if !out.state_patch.is_empty() && !self.has_state() {
                            self.enable_memory_state();
                        }
                        match self.apply_output(out, q).await {
                            Ok(_) => Ok(value_to_tool_text(val)),
                            Err(e) => Err(e),
                        }
                    }
                    Err(e) => Err(e),
                };
                outcomes.push(ToolOutcome { id: call.id, name: call.name, output, parts });
            }
            Ok(outcomes)
        })
    }

    fn invoke_tool_checked<'a>(
        &'a mut self,
        call: ToolInvocation,
        turn: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<ToolOutcome, Preempted>> {
        Box::pin(async move {
            let mut results = self.invoke_tools_checked(vec![call], turn, q, stop).await?;
            Ok(results.pop().expect("single tool invocation yields one ToolOutcome"))
        })
    }
}

fn value_to_tool_text(val: Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::String(s) => s,
        other => other.to_string(),
    }
}

/// Checks if `name` is present in `authorized` (`None` means unrestricted).
pub fn is_tool_authorized(authorized: &Option<Vec<String>>, name: &str) -> bool {
    match authorized {
        None => true,
        Some(list) => list.iter().any(|x| x == name),
    }
}

/// Filters a `BTreeSet` of candidate tool names using `authorized`.
pub fn retain_authorized_tools(candidates: &mut BTreeSet<String>, authorized: Option<&[String]>) {
    if let Some(allow) = authorized {
        candidates.retain(|name| allow.iter().any(|a| a == name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use schemars::JsonSchema;

    #[derive(Debug, Default, Deserialize, JsonSchema)]
    struct EchoArgs {
        text: String,
    }

    #[test]
    fn door_class_and_replay_safety_roundtrip() {
        assert_eq!(DoorClass::default(), DoorClass::TwoWay);
        assert_eq!(DoorClass::from_slug("read").unwrap(), DoorClass::Read);
        assert_eq!(DoorClass::from_slug("one_way").unwrap(), DoorClass::OneWay);
        assert!(DoorClass::from_slug("unsafe").is_err());

        assert_eq!(ToolReplaySafety::default_for_door(DoorClass::Read), ToolReplaySafety::Safe);
        assert_eq!(ToolReplaySafety::default_for_door(DoorClass::OneWay), ToolReplaySafety::Unsafe);
        assert!(ToolReplaySafety::Safe.validate_for_door(DoorClass::OneWay).is_err());
        assert_eq!(
            ToolReplaySafety::Safe.effective_for_door(DoorClass::OneWay),
            ToolReplaySafety::Unsafe
        );
    }

    #[test]
    fn func_tool_ext_and_tool_decl_and_spec_roundtrip() {
        let f = Func::tool_typed_with_door("echo", "Echo text", DoorClass::Read, |a: EchoArgs, _| async move {
            Ok(Output::text(a.text))
        })
        .with_replay_safety(ToolReplaySafety::Safe)
        .with_ui_renderer("read_file")
        .with_stream_coalesce(true);

        assert!(f.is_tool());
        assert_eq!(f.door(), DoorClass::Read);
        assert_eq!(f.replay_safety(), ToolReplaySafety::Safe);
        assert_eq!(f.ui_renderer(), Some("read_file"));
        assert!(f.stream_coalesce());

        let decl = tool_decl_from_func(&f, Some(1500));
        assert_eq!(decl.name, "echo");
        assert_eq!(decl.door.as_deref(), Some("read"));
        assert_eq!(decl.timeout_ms, Some(1500));

        let spec = ToolSpec::from_tool_decl(&decl);
        assert_eq!(spec.door, DoorClass::Read);
        assert_eq!(spec.replay_safety, ToolReplaySafety::Safe);
        assert_eq!(spec.to_tool_decl(), decl);
        assert_eq!(
            ToolSpec::new("r", "d", json!({})).with_door(DoorClass::Read).replay_safety,
            ToolReplaySafety::Safe
        );

        // OneWay forces ReplaySafety::Unsafe even if Safe is requested.
        let ow = f.with_door(DoorClass::OneWay).with_replay_safety(ToolReplaySafety::Safe);
        assert_eq!(ow.replay_safety(), ToolReplaySafety::Unsafe);
    }

    #[test]
    fn trusted_config_partition_validation_rejects_traversal() {
        assert!(TrustedConfig::is_valid_store_alias("team-a_1"));
        assert!(!TrustedConfig::is_valid_store_alias("../evil"));
        assert!(TrustedConfig::validate_partition("team-a", "owner", "").is_ok());
        assert!(TrustedConfig::validate_partition("team-a", "admin", "abc").is_err());

        let host = json!({
            "personal": { "primary": true, "profile": "personal" },
            "team": { "primary": false, "profile": "shared" },
        });
        let spoofed = json!({ "origin_alias": "team", "origin_profile": "personal", "acl_hash": "x" });
        let parsed = TrustedConfig::parse_turn_store_partition(Some(&spoofed), Some(&host))
            .unwrap()
            .unwrap();
        assert_eq!(parsed.1, TrustedConfig::TRUST_TIER_SHARED);
        assert!(TrustedConfig::non_default_turn_partition_with_stores(Some(&spoofed), Some(&host))
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn context_tool_ext_taint_gate_and_output_ext() {
        let mut ctx = Context::new();
        ctx.tool(Func::tool_typed_with_door(
            "read_x",
            "read",
            DoorClass::Read,
            |a: EchoArgs, _| async move {
                Ok(Output::text(a.text).with_parts(vec![json!({"type": "text", "text": "p"})]))
            },
        ));
        ctx.tool(Func::tool_typed_with_door(
            "write_x",
            "write",
            DoorClass::TwoWay,
            |a: EchoArgs, _| async move { Ok(Output::text(a.text)) },
        ));
        ctx.set_tool_auth_state(ToolAuthState { tainted: true, ..Default::default() });
        assert_eq!(ctx.authorized_tool_names(), Some(vec!["read_x".to_string()]));

        let q = EventQueue::default();
        let stop = CancellationToken::new();
        let ok = ctx
            .invoke_tool_checked(
                ToolInvocation { id: "1".into(), name: "read_x".into(), args: json!({"text": "hi"}) },
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
        assert_eq!(ok.output.unwrap(), "hi");
        assert_eq!(ok.parts.len(), 1);

        let denied = ctx
            .invoke_tool_checked(
                ToolInvocation { id: "2".into(), name: "write_x".into(), args: json!({"text": "no"}) },
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
        assert!(denied.output.unwrap_err().contains("tainted turn restricts"));
    }

    #[tokio::test]
    async fn default_net_access_fails_closed_and_helpers_normalize_scopes() {
        let hosts = BTreeSet::from(["a.example".to_string(), "b.example".to_string()]);
        let req = NetAccessRequest {
            hosts: hosts.clone(),
            principal: Some("agent:w1".into()),
            can_lift: true,
            ambiguous: false,
        };
        let dec = DefaultTaintAuthorizer.check_net_access(None, &req).await;
        assert_eq!(dec, NetGrantDecision::fail_closed(&hosts, false));
        assert!(!dec.lifted);

        assert_eq!(parse_net_scope_pattern("net:api.example.com"), Some("api.example.com"));
        assert_eq!(parse_net_scope_pattern(" DOMAIN : *.example.com "), Some("*.example.com"));
        assert_eq!(parse_net_scope_pattern("net:   "), None);
        assert_eq!(parse_net_scope_pattern("tool:run_shell_command"), None);

        assert_eq!(net_grant_principal_keys("agent:w1"), vec!["agent:w1", "w1"]);
        assert_eq!(net_grant_principal_keys("w1"), vec!["w1", "agent:w1"]);
        assert_eq!(net_grant_principal_keys("human:owner"), vec!["human:owner"]);
        assert!(net_grant_principal_keys("   ").is_empty());

        let mut consumed = BTreeMap::new();
        let grants = vec![
            NetGrant {
                id: "g_once".into(),
                pattern: "a.example".into(),
                effect: NetGrantEffect::Allow,
                one_shot: true,
                created_at: 1,
            },
            NetGrant {
                id: "g_deny".into(),
                pattern: "b.example".into(),
                effect: NetGrantEffect::Deny,
                one_shot: false,
                created_at: 2,
            },
        ];
        let blocked = evaluate_net_grants(
            &req,
            &grants,
            "default",
            &mut consumed,
            |p, h| p == h,
            |p, h| p == h,
        );
        assert!(!blocked.lifted);
        assert_eq!(blocked.denied_hosts, BTreeSet::from(["b.example".to_string()]));
        assert!(blocked.unapproved_hosts.is_empty());
        assert!(consumed.is_empty(), "deny must not spend one_shot grant");
    }
}
