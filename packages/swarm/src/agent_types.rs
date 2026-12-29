//! Store-free first-class Agent Type (`[agents.<id>]`), Deployment (`[deploy.<name>]`),
//! and deprecation-logged legacy `[roles.*]` / `[swarm.pools.*]` compatibility translator
//! (`specs/agent-types.md` §2, §4, §5, §8 M0.2).

use crate::agent_bundle::{
    discover_nested_bundle_agents, resolve_bundle_path, resolve_imp_agent_type,
    BundleResolveOptions, ResolvedAgentType, ResolvedDeployment,
};
use crate::process::{ENV_STORE_ADMIN_TOKEN, ENV_STORE_AUTH_TOKEN};
use crate::spawn::{
    validate_endpoint_uri, SpawnWorkspace, AGENT_SCHEME, INPROC_SCHEME, PROC_SCHEME, STDIO_SCHEME,
};
use crate::local_io::load_config_json;
use impromptu_core::agent::models_wire::QuotaScope;
use impromptu_core::pkg::runtime::{
    match_role_iter, opt_trimmed, resolve_role_and_swarm_models,
};
use impromptu_core::state::is_human_principal;
use impromptu_core::lock_or_recover;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[path = "agent_types_peer.rs"]
mod agent_types_peer;
pub use agent_types_peer::{
    normalize_peer_channel_scope, normalize_peer_handle, normalize_peer_principal,
    parse_peer_deploy, peer_runtime_of_agent_value, PeerDeploySpec, NATIVE_AGENT_RUNTIMES,
    RESERVED_AGENT_IDS,
};

pub const TAG_PREFIX_ROLE: &str = "role:";
pub const TAG_PREFIX_TYPE: &str = "type:";

/// Maximum length of a single `/`-delimited [`AgentTypeId`] segment (`[a-z][a-z0-9_-]{0,63}`).
pub const MAX_AGENT_TYPE_SEGMENT_LEN: usize = 64;
/// Maximum nesting depth of a `/`-qualified [`AgentTypeId`] (e.g. `cos/workflow-auditor` is 2).
pub const MAX_AGENT_TYPE_DEPTH: usize = 8;
/// Maximum `extends` inheritance chain depth (`specs/agent-types.md` §2.1).
pub const MAX_AGENT_EXTENDS_DEPTH: usize = 8;
/// Maximum total byte length of an [`AgentTypeId`] so `role:<id>` always fits inside the Store's
/// 128-byte canonical tag limit.
pub const MAX_AGENT_TYPE_ID_LEN: usize = 123;
/// Default UI sort rank for agent types without an explicit `ui_order`.
pub const DEFAULT_AGENT_TYPE_UI_ORDER: i64 = 100;

/// Privileged/revocation RBAC role names that must never be assigned as an [`AgentTypeId`].
pub const RESERVED_AGENT_TYPE_IDS: &[&str] = &["owner", "admin", "editor", "revoked"];

pub const DEFAULT_RESTART_MIN_BACKOFF_MS: u64 = 2_000;
pub const DEFAULT_RESTART_MAX_BACKOFF_MS: u64 = 300_000;

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

fn is_default_scope(s: &PoolScope) -> bool {
    *s == PoolScope::Task
}

fn is_default_binding(b: &PoolBinding) -> bool {
    *b == PoolBinding::Role
}

fn is_default_runtime(r: &AgentRuntimeKind) -> bool {
    *r == AgentRuntimeKind::Imp
}

/// Validated, open-ended agent type identifier (`specs/agent-types.md` §2.1 & §2.3).
///
/// Accepts one or more `/`-separated segments matching `[a-z][a-z0-9_-]{0,63}` (such as `worker`,
/// `cos`, or `cos/workflow-auditor`), bounded to [`MAX_AGENT_TYPE_DEPTH`] segments and
/// [`MAX_AGENT_TYPE_ID_LEN`] total bytes. Rejects empty strings, leading/trailing/double `/`,
/// `.`/`..`, uppercase letters, whitespace, `:`, control characters, and reserved RBAC role names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct AgentTypeId(pub(crate) String);

impl AgentTypeId {
    pub const WORKER: &'static str = "worker";
    pub const LEAD: &'static str = "lead";
    pub const REVIEWER: &'static str = "reviewer";
    pub const CHAT: &'static str = "chat";
    pub const SERVICE: &'static str = "service";
    pub const PM: &'static str = "pm";

    /// Built-in agent types retained for seamless compatibility with existing configs and Store
    /// records during the M0.2 config cutover.
    pub const BUILTIN: &'static [&'static str] =
        &[Self::WORKER, Self::LEAD, Self::REVIEWER, Self::CHAT, Self::SERVICE, Self::PM];

    pub fn worker() -> Self {
        Self(Self::WORKER.to_string())
    }

    pub fn lead() -> Self {
        Self(Self::LEAD.to_string())
    }

    pub fn pm() -> Self {
        Self(Self::PM.to_string())
    }

    pub fn reviewer() -> Self {
        Self(Self::REVIEWER.to_string())
    }

    pub fn chat() -> Self {
        Self(Self::CHAT.to_string())
    }

    pub fn service() -> Self {
        Self(Self::SERVICE.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn tag(&self) -> String {
        format!("{TAG_PREFIX_ROLE}{}", self.0)
    }

    pub fn type_tag(&self) -> String {
        format!("{TAG_PREFIX_TYPE}{}", self.0)
    }

    pub fn is_builtin(&self) -> bool {
        Self::BUILTIN.contains(&self.0.as_str())
    }

    pub fn is_nested(&self) -> bool {
        self.0.contains('/')
    }

    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }

    pub fn leaf(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    /// Returns the immediate enclosing parent [`AgentTypeId`] for a nested ID (e.g. `a/b/c` -> `a/b`).
    pub fn parent(&self) -> Option<Self> {
        self.0.rsplit_once('/').map(|(p, _)| Self(p.to_string()))
    }

    /// Constructs a validated direct child [`AgentTypeId`] (`<self>/<segment>`), rejecting `/`
    /// separators, `.`/`..`, and any invalid segment characters.
    pub fn child(&self, segment: &str) -> Result<Self, String> {
        if segment.contains('/') || segment.contains('\\') || segment == "." || segment == ".." {
            return Err(format!(
                "invalid nested agent segment '{segment}' under '{}': must be a single [a-z][a-z0-9_-]{{0,63}} segment",
                self.0
            ));
        }
        Self::parse(&format!("{}/{segment}", self.0))
    }

    /// Returns `true` if `self` equals `scope` or is nested beneath `scope/`.
    pub fn is_within_scope(&self, scope: &Self) -> bool {
        self == scope
            || self.0.strip_prefix(scope.as_str()).is_some_and(|rest| rest.starts_with('/'))
    }

    /// Returns a child-principal-safe prefix (replacing `/` with `-`, bounded so numeric suffixes
    /// stay within `validate_child_id`'s 128-byte cap).
    pub fn principal_prefix(&self) -> String {
        self.0.replace('/', "-").chars().take(112).collect()
    }

    /// Strictly parses and validates an [`AgentTypeId`] without trimming or case-folding.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("agent type id must not be empty".into());
        }
        if raw.len() > MAX_AGENT_TYPE_ID_LEN {
            return Err(format!(
                "invalid agent type id '{raw}': exceeds {MAX_AGENT_TYPE_ID_LEN} bytes"
            ));
        }
        if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(format!(
                "invalid agent type id '{raw}': whitespace and control characters are not allowed"
            ));
        }
        let mut depth = 0usize;
        for seg in raw.split('/') {
            depth += 1;
            if depth > MAX_AGENT_TYPE_DEPTH {
                return Err(format!(
                    "invalid agent type id '{raw}': exceeds maximum nesting depth of {MAX_AGENT_TYPE_DEPTH}"
                ));
            }
            if seg.is_empty() {
                return Err(format!(
                    "invalid agent type id '{raw}': leading, trailing, or empty '/' segments are not allowed"
                ));
            }
            if seg.len() > MAX_AGENT_TYPE_SEGMENT_LEN {
                return Err(format!(
                    "invalid agent type id '{raw}': segment '{seg}' exceeds {MAX_AGENT_TYPE_SEGMENT_LEN} bytes"
                ));
            }
            let bytes = seg.as_bytes();
            if !bytes[0].is_ascii_lowercase() {
                return Err(format!(
                    "invalid agent type id '{raw}': segment '{seg}' must start with a lowercase ASCII letter [a-z]"
                ));
            }
            if !bytes[1..]
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
            {
                return Err(format!(
                    "invalid agent type id '{raw}': segment '{seg}' must match [a-z][a-z0-9_-]{{0,63}}"
                ));
            }
        }
        if RESERVED_AGENT_TYPE_IDS.contains(&raw) {
            return Err(format!("agent type id '{raw}' is reserved"));
        }
        Ok(Self(raw.to_string()))
    }
}

impl std::fmt::Display for AgentTypeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for AgentTypeId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for AgentTypeId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<&str> for AgentTypeId {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl TryFrom<String> for AgentTypeId {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl<'de> Deserialize<'de> for AgentTypeId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Lifecycle policy for a configured `[deploy.<name>]` (or legacy `[swarm.pools.<role>]`) entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoleLifecycle {
    /// Long-lived standing actor (optional `max_forks` burst concurrency wired separately).
    Standing,
    /// Ephemeral instance scoped to a task/thread; resumes the same tape via `--resume` across
    /// clean repeated rounds within the scope and retires once the scope reaches a terminal state.
    #[default]
    Scoped,
    /// Ephemeral fresh process per wake/invocation; retires immediately on exit.
    Oneshot,
}

impl RoleLifecycle {
    pub fn is_ephemeral(self) -> bool {
        !matches!(self, Self::Standing)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standing => "standing",
            Self::Scoped => "scoped",
            Self::Oneshot => "oneshot",
        }
    }
}

/// Scope entity that bounds a [`RoleLifecycle::Scoped`] or [`RoleLifecycle::Oneshot`] instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PoolScope {
    #[default]
    Task,
    Thread,
    Goal,
}

impl PoolScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Thread => "thread",
            Self::Goal => "goal",
        }
    }
}

/// Dispatch trigger binding for a deployment / pooled role.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PoolBinding {
    /// Claims `status:todo` (and review-returned / `needs_redispatch` `status:in_progress`) tasks,
    /// acquires file-scope locks, and transitions the task to `status:in_progress`.
    TaskClaim,
    /// Dispatches on `status:in_review` tasks (supporting multi-seat `required_approvals > 1`,
    /// preserving explicit live standing reviewer pins, and requiring a verdict edge on exit).
    TaskReview,
    /// Dispatches a dedicated `keep_alive` per-task `pm-task-<id>` shepherd for open `goal` nodes
    /// whose `body.owner` names a distinct `agent:pm-<id>` instance, retiring once it closes.
    GoalShepherd,
    /// Generic routing via `role:<name>` tag, `body.role` / `body.roles`, or `role:<name>` events,
    /// optionally gated on `on_status`.
    #[default]
    Role,
}

impl PoolBinding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TaskClaim => "task_claim",
            Self::TaskReview => "task_review",
            Self::GoalShepherd => "goal_shepherd",
            Self::Role => "role",
        }
    }
}

/// Workspace provisioning mode for spawned deployment instances.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    /// Use the supervisor's default `cwd` without provisioning or inheriting a workspace.
    #[default]
    None,
    /// Provision an isolated workspace (reusing the task's existing workspace path on subsequent
    /// rounds/retries when it still exists).
    Isolated,
    /// Inherit the task's `workspace_path` as `cwd` when present and allowed by parent jail rules.
    Inherit,
}

/// Discriminator for `[agents.<id>].runtime`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentRuntimeKind {
    #[default]
    Imp,
    Exec,
    Endpoint,
}

impl AgentRuntimeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Imp => "imp",
            Self::Exec => "exec",
            Self::Endpoint => "endpoint",
        }
    }
}

/// Wire protocol spoken by a `runtime = "exec"` external actor (`specs/agent-types.md` §2.1–§2.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ExecProtocol {
    #[default]
    #[serde(rename = "actor-v1")]
    ActorV1,
    #[serde(rename = "stdio-v1")]
    StdioV1,
}

/// Single-parent or DAG `extends` declaration on `[agents.<id>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ExtendsSpec {
    One(String),
    Many(Vec<String>),
}

impl ExtendsSpec {
    pub fn parents(&self) -> &[String] {
        match self {
            Self::One(s) => std::slice::from_ref(s),
            Self::Many(v) => v.as_slice(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.parents().is_empty()
    }
}

/// Enclosing-scope spawn visibility grant on `[agents.<id>].allow_parent_types`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum AllowParentTypes {
    All(bool),
    List(Vec<String>),
}

impl AllowParentTypes {
    pub fn allows(&self, target: &AgentTypeId) -> bool {
        match self {
            Self::All(v) => *v,
            Self::List(items) => items.iter().any(|item| item == target.as_str()),
        }
    }
}

/// Runtime-specific specification for `runtime = "imp"` (default).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImpAgentSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// Ordinary `imp` config leaf-merge table (`[agents.<id>.config]`).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub config: Map<String, Value>,
    /// Legacy `[roles.<r>].stack` label selector (retained only for the M0.2 shim).
    #[serde(skip)]
    pub legacy_stack: Vec<String>,
}

/// Runtime-specific specification for `runtime = "exec"`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecAgentSpec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_passthrough: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub protocol: ExecProtocol,
    #[serde(default, skip_serializing_if = "is_false")]
    pub supports_fork: bool,
}

/// Runtime-specific specification for `runtime = "endpoint"`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointAgentSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

/// Discriminated union over the three supported agent runtimes (`specs/agent-types.md` §2.1).
#[derive(Debug, Clone, PartialEq)]
pub enum AgentRuntime {
    Imp(ImpAgentSpec),
    Exec(ExecAgentSpec),
    Endpoint(EndpointAgentSpec),
}

impl Default for AgentRuntime {
    fn default() -> Self {
        Self::Imp(ImpAgentSpec::default())
    }
}

impl AgentRuntime {
    pub fn kind(&self) -> AgentRuntimeKind {
        match self {
            Self::Imp(_) => AgentRuntimeKind::Imp,
            Self::Exec(_) => AgentRuntimeKind::Exec,
            Self::Endpoint(_) => AgentRuntimeKind::Endpoint,
        }
    }

    pub fn as_imp(&self) -> Option<&ImpAgentSpec> {
        match self {
            Self::Imp(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_imp_mut(&mut self) -> Option<&mut ImpAgentSpec> {
        match self {
            Self::Imp(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_exec(&self) -> Option<&ExecAgentSpec> {
        match self {
            Self::Exec(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_endpoint(&self) -> Option<&EndpointAgentSpec> {
        match self {
            Self::Endpoint(s) => Some(s),
            _ => None,
        }
    }
}

/// Typed `[agents.<id>]` definition (`specs/agent-types.md` §2.1).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentTypeConfig {
    pub runtime: AgentRuntime,
    pub description: Option<String>,
    pub trust_domain: Option<String>,
    pub ui_order: Option<i64>,
    pub extends: Option<ExtendsSpec>,
    pub exported: bool,
    pub allow_parent_types: Option<AllowParentTypes>,
    pub delegable_env: Vec<String>,
    /// Optional `[agents.<id>.tool_policy]` shorthand (mutually exclusive with
    /// `[agents.<id>.config.tool_policy]` on the same entry).
    pub tool_policy: Option<Value>,
    /// Optional `[agents.<id>.supervisor]` shorthand.
    pub supervisor: Option<Value>,
    /// Optional reasoning effort ceiling (`low`, `medium`, `high`) for this agent type.
    pub effort: Option<impromptu_core::agent::ReasoningEffort>,
    /// Optional default telemetry `token_job` for this agent type.
    pub token_job: Option<impromptu_core::agent::TokenJob>,
    /// Optional fail-closed peer communication ACL (`Some([])` denies all peer messaging).
    pub allowed_peers: Option<Vec<String>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawAgentTypeConfig {
    #[serde(skip_serializing_if = "is_default_runtime")]
    runtime: AgentRuntimeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trust_domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ui_order: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extends: Option<ExtendsSpec>,
    #[serde(skip_serializing_if = "is_false")]
    exported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    allow_parent_types: Option<AllowParentTypes>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    delegable_env: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_policy: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    supervisor: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<impromptu_core::agent::ReasoningEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_job: Option<impromptu_core::agent::TokenJob>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allowed_peers: Option<Vec<String>>,
    // imp
    #[serde(skip_serializing_if = "Option::is_none")]
    bundle: Option<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    layers: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    binary: Option<String>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    config: Map<String, Value>,
    // exec
    #[serde(skip_serializing_if = "Vec::is_empty")]
    command: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    args: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    env_passthrough: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    protocol: Option<ExecProtocol>,
    #[serde(skip_serializing_if = "is_false")]
    supports_fork: bool,
    // endpoint
    #[serde(skip_serializing_if = "Option::is_none")]
    uri: Option<String>,
}

fn validate_env_key(key: &str, label: &str) -> Result<(), String> {
    if key.trim().is_empty() || key.contains('=') || key.contains('\0') {
        return Err(format!("{label} contains invalid env key '{key}'"));
    }
    Ok(())
}

fn validate_passthrough_key(key: &str, label: &str) -> Result<(), String> {
    validate_env_key(key, label)?;
    if key == ENV_STORE_ADMIN_TOKEN || key == ENV_STORE_AUTH_TOKEN {
        return Err(format!("{label} must not forward reserved Store credential '{key}'"));
    }
    Ok(())
}

fn validate_external_endpoint_uri(raw: &str) -> Result<String, String> {
    let canonical = validate_endpoint_uri(raw)?;
    let scheme = canonical
        .split_once("://")
        .map(|(s, _)| s.to_ascii_lowercase())
        .ok_or_else(|| format!("invalid endpoint uri '{raw}': missing scheme"))?;
    if matches!(scheme.as_str(), INPROC_SCHEME | PROC_SCHEME | STDIO_SCHEME | AGENT_SCHEME) {
        return Err(format!(
            "invalid endpoint uri '{raw}': runtime = 'endpoint' requires unix://, http(s)://, or a remote transport scheme (got '{scheme}://')"
        ));
    }
    Ok(canonical)
}

impl TryFrom<RawAgentTypeConfig> for AgentTypeConfig {
    type Error = String;

    fn try_from(raw: RawAgentTypeConfig) -> Result<Self, Self::Error> {
        let has_imp_fields = raw.bundle.is_some()
            || !raw.layers.is_empty()
            || raw.binary.is_some()
            || !raw.config.is_empty();
        let has_exec_fields = !raw.command.is_empty()
            || !raw.args.is_empty()
            || !raw.env.is_empty()
            || !raw.env_passthrough.is_empty()
            || raw.cwd.is_some()
            || raw.protocol.is_some()
            || raw.supports_fork;
        let has_endpoint_fields = raw.uri.is_some();

        if let Some(ref td) = raw.trust_domain {
            if td.trim().is_empty() {
                return Err("trust_domain must be non-empty when set".into());
            }
        }
        if let Some(ref ext) = raw.extends {
            for p in ext.parents() {
                AgentTypeId::parse(p).map_err(|e| format!("invalid extends entry '{p}': {e}"))?;
            }
        }
        if let Some(AllowParentTypes::List(ref items)) = raw.allow_parent_types {
            for item in items {
                AgentTypeId::parse(item)
                    .map_err(|e| format!("invalid allow_parent_types entry '{item}': {e}"))?;
            }
        }
        for k in &raw.delegable_env {
            validate_passthrough_key(k, "delegable_env")?;
        }
        if let Some(ref tp) = raw.tool_policy {
            if !tp.is_object() {
                return Err("tool_policy must be a table".into());
            }
            if raw.config.contains_key("tool_policy") {
                return Err(
                    "cannot specify both tool_policy and config.tool_policy on the same agent type"
                        .into(),
                );
            }
        }
        if let Some(ref sup) = raw.supervisor {
            if !sup.is_object() {
                return Err("supervisor must be a table".into());
            }
        }

        let has_extends = raw.extends.as_ref().is_some_and(|e| !e.is_empty());
        let runtime = match raw.runtime {
            AgentRuntimeKind::Imp => {
                if has_exec_fields {
                    return Err(
                        "runtime = 'imp' cannot set exec fields (command, args, env, env_passthrough, cwd, protocol, supports_fork)"
                            .into(),
                    );
                }
                if has_endpoint_fields {
                    return Err("runtime = 'imp' cannot set endpoint field 'uri'".into());
                }
                if let Some(ref b) = raw.bundle {
                    if b.as_os_str().is_empty() || b.to_string_lossy().trim().is_empty() {
                        return Err("bundle must be non-empty when set".into());
                    }
                }
                for (i, layer) in raw.layers.iter().enumerate() {
                    if layer.as_os_str().is_empty() || layer.to_string_lossy().trim().is_empty() {
                        return Err(format!("layers[{i}] must be non-empty"));
                    }
                }
                if let Some(ref bin) = raw.binary {
                    if bin.trim().is_empty() {
                        return Err("binary must be non-empty when set".into());
                    }
                }
                if let Some(m) = raw.config.get("model").filter(|v| !v.is_null()) {
                    let s = m.as_str().ok_or("config.model must be a string")?;
                    if s.trim().is_empty() {
                        return Err("config.model must not be empty".into());
                    }
                }
                if let Some(tp) = raw.config.get("tool_policy").filter(|v| !v.is_null()) {
                    if !tp.is_object() {
                        return Err("config.tool_policy must be a table".into());
                    }
                }
                AgentRuntime::Imp(ImpAgentSpec {
                    bundle: raw.bundle,
                    layers: raw.layers,
                    binary: raw.binary.map(|s| s.trim().to_string()),
                    config: raw.config,
                    legacy_stack: Vec::new(),
                })
            }
            AgentRuntimeKind::Exec => {
                if has_imp_fields {
                    return Err(
                        "runtime = 'exec' cannot set imp fields (bundle, layers, binary, config)"
                            .into(),
                    );
                }
                if has_endpoint_fields {
                    return Err("runtime = 'exec' cannot set endpoint field 'uri'".into());
                }
                if raw.command.is_empty() && !has_extends {
                    return Err("runtime = 'exec' requires a non-empty 'command'".into());
                }
                if !raw.command.is_empty() && raw.command[0].trim().is_empty() {
                    return Err("runtime = 'exec' command[0] must be non-empty".into());
                }
                for k in raw.env.keys() {
                    validate_env_key(k, "env")?;
                }
                for k in &raw.env_passthrough {
                    validate_passthrough_key(k, "env_passthrough")?;
                }
                if let Some(ref cwd) = raw.cwd {
                    if cwd.as_os_str().is_empty() || cwd.to_string_lossy().trim().is_empty() {
                        return Err("cwd must be non-empty when set".into());
                    }
                }
                AgentRuntime::Exec(ExecAgentSpec {
                    command: raw.command,
                    args: raw.args,
                    env: raw.env,
                    env_passthrough: raw.env_passthrough,
                    cwd: raw.cwd,
                    protocol: raw.protocol.unwrap_or_default(),
                    supports_fork: raw.supports_fork,
                })
            }
            AgentRuntimeKind::Endpoint => {
                if has_imp_fields {
                    return Err(
                        "runtime = 'endpoint' cannot set imp fields (bundle, layers, binary, config)"
                            .into(),
                    );
                }
                if has_exec_fields {
                    return Err(
                        "runtime = 'endpoint' cannot set exec fields (command, args, env, env_passthrough, cwd, protocol, supports_fork)"
                            .into(),
                    );
                }
                let uri = match raw.uri {
                    Some(u) => Some(validate_external_endpoint_uri(&u)?),
                    None if has_extends => None,
                    None => return Err("runtime = 'endpoint' requires 'uri'".into()),
                };
                AgentRuntime::Endpoint(EndpointAgentSpec { uri })
            }
        };

        let allowed_peers =
            crate::spawn::normalize_opt_allowed_peers(raw.allowed_peers, "agent.allowed_peers")?;

        Ok(Self {
            runtime,
            description: raw.description,
            trust_domain: raw.trust_domain.map(|s| s.trim().to_string()),
            ui_order: raw.ui_order,
            extends: raw.extends,
            exported: raw.exported,
            allow_parent_types: raw.allow_parent_types,
            delegable_env: raw.delegable_env,
            tool_policy: raw.tool_policy,
            supervisor: raw.supervisor,
            effort: raw.effort,
            token_job: raw.token_job,
            allowed_peers,
        })
    }
}

impl Serialize for AgentTypeConfig {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut raw = RawAgentTypeConfig {
            runtime: self.runtime.kind(),
            description: self.description.clone(),
            trust_domain: self.trust_domain.clone(),
            ui_order: self.ui_order,
            extends: self.extends.clone(),
            exported: self.exported,
            allow_parent_types: self.allow_parent_types.clone(),
            delegable_env: self.delegable_env.clone(),
            tool_policy: self.tool_policy.clone(),
            supervisor: self.supervisor.clone(),
            effort: self.effort,
            token_job: self.token_job,
            allowed_peers: self.allowed_peers.clone(),
            ..RawAgentTypeConfig::default()
        };
        match &self.runtime {
            AgentRuntime::Imp(imp) => {
                raw.bundle = imp.bundle.clone();
                raw.layers = imp.layers.clone();
                raw.binary = imp.binary.clone();
                raw.config = imp.config.clone();
            }
            AgentRuntime::Exec(exec) => {
                raw.command = exec.command.clone();
                raw.args = exec.args.clone();
                raw.env = exec.env.clone();
                raw.env_passthrough = exec.env_passthrough.clone();
                raw.cwd = exec.cwd.clone();
                raw.protocol = Some(exec.protocol);
                raw.supports_fork = exec.supports_fork;
            }
            AgentRuntime::Endpoint(ep) => {
                raw.uri = ep.uri.clone();
            }
        }
        raw.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AgentTypeConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawAgentTypeConfig::deserialize(deserializer)?;
        Self::try_from(raw).map_err(serde::de::Error::custom)
    }
}

/// Restart policy kind for `[deploy.<name>].restart`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RestartPolicyKind {
    Never,
    #[default]
    OnFailure,
    Always,
}

/// Restart backoff policy for `[deploy.<name>].restart`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RestartPolicy {
    pub policy: RestartPolicyKind,
    pub min_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            policy: RestartPolicyKind::OnFailure,
            min_backoff_ms: DEFAULT_RESTART_MIN_BACKOFF_MS,
            max_backoff_ms: DEFAULT_RESTART_MAX_BACKOFF_MS,
        }
    }
}

/// Access mode for a `[deploy.<name>.stores.<alias>]` attachment.
#[cfg(feature = "store")]
pub use impromptu_core::state::StoreAccessMode;

/// Access mode for a `[deploy.<name>.stores.<alias>]` attachment.
#[cfg(not(feature = "store"))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreAccessMode {
    Ro,
    #[default]
    Rw,
}

#[cfg(not(feature = "store"))]
impl StoreAccessMode {
    pub const fn as_str(self) -> &'static str {
        if self.is_read_only() { "ro" } else { "rw" }
    }
    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::Ro)
    }
}

/// Store attachment declared under `[deploy.<name>.stores.<alias>]` (`specs/agent-types.md` §5).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DeployStoreBinding {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socket: Option<PathBuf>,
    pub mode: StoreAccessMode,
    #[serde(skip_serializing_if = "is_false")]
    pub primary: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub watch: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub watch_targets: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mirror_children: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_scope: Option<QuotaScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_team_key: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controller_principal: Option<String>,
}

pub(crate) fn normalize_controller_principal(raw: &str) -> Option<&str> {
    let t = raw.trim();
    (!t.is_empty() && !t.chars().any(char::is_whitespace) && is_human_principal(t)).then_some(t)
}

impl DeployStoreBinding {
    /// Returns `true` when this binding restricts the attachment to read-only access.
    pub const fn is_read_only(&self) -> bool {
        self.mode.is_read_only()
    }
    /// Combines `base` with `self.mode` monotonically (`Ro` always wins).
    pub const fn effective_mode(&self, base: StoreAccessMode) -> StoreAccessMode {
        if self.mode.is_read_only() || base.is_read_only() {
            StoreAccessMode::Ro
        } else {
            StoreAccessMode::Rw
        }
    }
    /// Returns `true` only when `mirror_children = true` is explicitly set and `mode` is `Rw`.
    pub const fn mirrors_children(&self) -> bool {
        self.mirrors_children_with_mode(StoreAccessMode::Rw)
    }
    /// Returns `true` only when `mirror_children = true` and `effective_mode(base)` is `Rw`.
    pub const fn mirrors_children_with_mode(&self, base: StoreAccessMode) -> bool {
        matches!(self.mirror_children, Some(true)) && !self.effective_mode(base).is_read_only()
    }
}

/// Workspace setting on `[deploy.<name>].workspace`: either a shorthand mode string
/// (`"none"`, `"isolated"`, `"inherit"`) or a full [`SpawnWorkspace`] table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DeployWorkspace {
    Mode(WorkspaceMode),
    Spec(SpawnWorkspace),
}

/// Spec fields preserved when translating a legacy `[swarm.pools.<role>]` table into
/// [`DeployConfig`] so rolling deploys keep 100% identical runtime precedence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyPoolOverrides {
    pub model: Option<String>,
    pub system_prompt: Option<String>,
    pub skills: Vec<String>,
    pub tools: Vec<String>,
    pub stack: Vec<String>,
    pub plugins: Vec<String>,
    pub config_path: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub command: Vec<String>,
    pub args: Vec<String>,
    pub raw_role_key: String,
}

/// Typed `[deploy.<name>]` definition (`specs/agent-types.md` §2.3 & §5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployConfig {
    #[serde(rename = "type")]
    pub agent_type: AgentTypeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default)]
    pub lifecycle: RoleLifecycle,
    #[serde(default, skip_serializing_if = "is_default_scope")]
    pub scope: PoolScope,
    #[serde(default, skip_serializing_if = "is_default_binding")]
    pub binding: PoolBinding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<usize>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub max_forks: usize,
    #[serde(default, skip_serializing_if = "is_false")]
    pub supports_fork: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_consecutive_failures: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_by_tag: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_mode: Option<WorkspaceMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<DeployWorkspace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<RestartPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_grace_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stores: BTreeMap<String, DeployStoreBinding>,
    /// Narrowing-only inline `imp` config override (`[deploy.<name>.config]`).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub config: Map<String, Value>,
    /// Populated only when translated from legacy `[swarm.pools.<role>]`.
    #[serde(skip)]
    pub legacy_pool: Option<LegacyPoolOverrides>,
}

/// Validates a `[deploy.<name>]` key (single lowercase slug `[a-z][a-z0-9_-]{0,63}`).
pub fn validate_deploy_name(raw: &str) -> Result<String, String> {
    if raw.contains('/') {
        return Err(format!(
            "invalid deployment name '{raw}': must be a single segment without '/'"
        ));
    }
    let id =
        AgentTypeId::parse(raw).map_err(|e| format!("invalid deployment name '{raw}': {e}"))?;
    Ok(id.0)
}

/// Extracts and validates the lowercase URI scheme from a `[deploy.<name>].target` string
/// (accepting `"proc://"`, `"ssh://host"`, or bare `"proc"`).
pub fn parse_deploy_target_scheme(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("target must be non-empty when set".into());
    }
    let scheme_part = match trimmed.split_once("://") {
        Some((s, _)) => s,
        None => trimmed,
    };
    let mut chars = scheme_part.chars();
    let Some(first) = chars.next() else {
        return Err(format!("invalid target '{raw}': missing URI scheme"));
    };
    if !first.is_ascii_alphabetic()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return Err(format!("invalid target '{raw}': invalid URI scheme '{scheme_part}'"));
    }
    Ok(scheme_part.to_ascii_lowercase())
}

impl DeployConfig {
    pub fn new(agent_type: AgentTypeId) -> Self {
        Self {
            agent_type,
            principal: None,
            handles: Vec::new(),
            target: None,
            lifecycle: RoleLifecycle::default(),
            scope: PoolScope::default(),
            binding: PoolBinding::default(),
            on_status: None,
            max_concurrent: None,
            max_forks: 0,
            supports_fork: false,
            max_consecutive_failures: None,
            id_prefix: None,
            model_by_tag: BTreeMap::new(),
            sandbox: None,
            read_only: false,
            workspace_mode: None,
            workspace: None,
            restart: None,
            stop_grace_secs: None,
            stores: BTreeMap::new(),
            config: Map::new(),
            legacy_pool: None,
        }
    }

    pub fn is_legacy(&self) -> bool {
        self.legacy_pool.is_some()
    }

    pub fn target_scheme(&self) -> Result<Option<String>, String> {
        self.target.as_deref().map(parse_deploy_target_scheme).transpose()
    }

    pub fn resolved_workspace(
        &self,
    ) -> Result<(Option<WorkspaceMode>, Option<SpawnWorkspace>), String> {
        match (self.workspace_mode, &self.workspace) {
            (Some(m), Some(DeployWorkspace::Mode(wm))) if m != *wm => {
                Err(format!("conflicting workspace_mode ({m:?}) and workspace ({wm:?})"))
            }
            (Some(m), Some(DeployWorkspace::Mode(_))) => Ok((Some(m), None)),
            (None, Some(DeployWorkspace::Mode(wm))) => Ok((Some(*wm), None)),
            (m, Some(DeployWorkspace::Spec(spec))) => Ok((m, Some(spec.clone()))),
            (m, None) => Ok((m, None)),
        }
    }

    pub fn validate(&self, name: &str) -> Result<(), String> {
        let label = format!("deploy.{name}");
        if self.max_concurrent == Some(0) {
            return Err(format!("{label}.max_concurrent must be >= 1"));
        }
        if self.max_consecutive_failures == Some(0) {
            return Err(format!("{label}.max_consecutive_failures must be >= 1"));
        }
        if let Some(ref p) = self.principal {
            if p.trim().is_empty() {
                return Err(format!("{label}.principal must be non-empty when set"));
            }
        }
        if let Some(ref t) = self.target {
            parse_deploy_target_scheme(t).map_err(|e| format!("{label}: {e}"))?;
        }
        if let Some(ref st) = self.on_status {
            if st.trim().is_empty() {
                return Err(format!("{label}.on_status must be non-empty when set"));
            }
        }
        if let Some(ref sb) = self.sandbox {
            if sb.trim().is_empty() {
                return Err(format!("{label}.sandbox must be non-empty when set"));
            }
        }
        if let Some(ref r) = self.restart {
            if r.max_backoff_ms < r.min_backoff_ms {
                return Err(format!(
                    "{label}.restart.max_backoff_ms ({}) must be >= min_backoff_ms ({})",
                    r.max_backoff_ms, r.min_backoff_ms
                ));
            }
        }
        let mut primary_count = 0usize;
        for (alias, binding) in &self.stores {
            if alias.trim().is_empty() {
                return Err(format!("{label}.stores alias must be non-empty"));
            }
            if binding.path.is_none() && binding.socket.is_none() {
                return Err(format!("{label}.stores.{alias} requires 'path' or 'socket'"));
            }
            if binding.is_read_only() && binding.client_only == Some(false) {
                return Err(format!(
                    "{label}.stores.{alias} cannot set client_only = false when mode = 'ro'"
                ));
            }
            if let Some(ref cp) = binding.controller_principal {
                if normalize_controller_principal(cp).is_none() {
                    return Err(format!(
                        "{label}.stores.{alias}.controller_principal must be a valid 'human:<id>' principal"
                    ));
                }
            }
            if binding.primary {
                primary_count += 1;
            }
        }
        if primary_count > 1 {
            return Err(format!("{label}.stores may mark at most one store primary = true"));
        }
        self.resolved_workspace().map_err(|e| format!("{label}: {e}"))?;
        if matches!(self.binding, PoolBinding::TaskClaim | PoolBinding::TaskReview)
            && self.scope != PoolScope::Task
        {
            return Err(format!(
                "{label}: binding '{}' requires scope = 'task'",
                self.binding.as_str()
            ));
        }
        if matches!(self.binding, PoolBinding::TaskClaim | PoolBinding::TaskReview)
            && self.lifecycle == RoleLifecycle::Standing
        {
            return Err(format!(
                "{label}: binding '{}' requires an ephemeral lifecycle ('scoped' or 'oneshot')",
                self.binding.as_str()
            ));
        }
        if self.binding == PoolBinding::GoalShepherd && self.scope != PoolScope::Goal {
            return Err(format!(
                "{label}: binding '{}' requires scope = 'goal'",
                self.binding.as_str()
            ));
        }
        if self.binding == PoolBinding::GoalShepherd && self.lifecycle != RoleLifecycle::Scoped {
            return Err(format!(
                "{label}: binding '{}' requires lifecycle = 'scoped'",
                self.binding.as_str()
            ));
        }
        if self.scope == PoolScope::Goal && self.binding != PoolBinding::GoalShepherd {
            return Err(format!(
                "{label}: scope 'goal' requires binding = 'goal_shepherd' (got '{}')",
                self.binding.as_str()
            ));
        }
        let mut seen_tags = HashSet::new();
        for (raw_tag, raw_model) in &self.model_by_tag {
            let tag = raw_tag.trim().to_ascii_lowercase();
            if tag.is_empty() {
                return Err(format!("{label}.model_by_tag keys must be non-empty"));
            }
            if raw_model.trim().is_empty() {
                return Err(format!(
                    "{label}.model_by_tag['{raw_tag}'] must be a non-empty model id"
                ));
            }
            if !seen_tags.insert(tag.clone()) {
                return Err(format!(
                    "{label}.model_by_tag contains duplicate tag '{tag}' (case-insensitive)"
                ));
            }
        }
        if let Some(m) = self.config.get("model").filter(|v| !v.is_null()) {
            let s = m.as_str().ok_or_else(|| format!("{label}.config.model must be a string"))?;
            if s.trim().is_empty() {
                return Err(format!("{label}.config.model must not be empty"));
            }
        }
        if let Some(tp) = self.config.get("tool_policy").filter(|v| !v.is_null()) {
            if !tp.is_object() {
                return Err(format!("{label}.config.tool_policy must be a table"));
            }
        }
        Ok(())
    }
}

/// Origin of an entry inside [`AgentCatalog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentEntryOrigin {
    /// Declared in root `[agents.<id>]`.
    Config,
    /// Discovered from `agents/<parent>/agents/<child>/` or bundle-local `[agents.<child>]`.
    NestedBundle,
    /// Translated from legacy `[roles.<name>]`.
    LegacyRole,
    /// Synthesized from a legacy `[swarm.pools.<name>]` entry without a matching `[roles.<name>]`.
    LegacyPool,
}

/// Registered agent type entry plus lexical-scope and path-anchoring metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentCatalogEntry {
    pub id: AgentTypeId,
    pub config: AgentTypeConfig,
    pub origin: AgentEntryOrigin,
    /// Enclosing lexical parent for private nested sub-agents (`None` for root/legacy entries).
    pub lexical_parent: Option<AgentTypeId>,
    /// Base directory used to resolve relative `bundle`, `layers`, and inline `config` paths.
    pub base_dir: Option<PathBuf>,
    /// Optional root directory confining nested bundle paths against traversal.
    pub confine_root: Option<PathBuf>,
    /// Optional discovered nested bundle dir when overlaid by a root `[agents."parent/child"]`.
    pub discovered_bundle: Option<PathBuf>,
}

impl AgentCatalogEntry {
    /// Returns `true` when this agent type is visible at the root swarm scope / UI picker.
    pub fn is_root_visible(&self) -> bool {
        self.lexical_parent.is_none() || self.config.exported
    }

    pub fn is_legacy(&self) -> bool {
        matches!(self.origin, AgentEntryOrigin::LegacyRole | AgentEntryOrigin::LegacyPool)
    }
}

/// Error returned by [`AgentCatalog::resolve_id_in_scope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeResolveError {
    Invalid(String),
    Forbidden(String),
    NotFound(String),
}

impl ScopeResolveError {
    pub fn into_message(self) -> String {
        match self {
            Self::Invalid(m) | Self::Forbidden(m) | Self::NotFound(m) => m,
        }
    }
}

impl std::fmt::Display for ScopeResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(m) | Self::Forbidden(m) | Self::NotFound(m) => f.write_str(m),
        }
    }
}

/// Raw legacy `[swarm.pools.<role>]` shape parsed solely by the M0.2 compatibility translator.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawLegacyPool {
    lifecycle: RoleLifecycle,
    scope: PoolScope,
    binding: PoolBinding,
    on_status: Option<String>,
    max_concurrent: Option<usize>,
    max_forks: usize,
    supports_fork: bool,
    max_consecutive_failures: Option<u32>,
    id_prefix: Option<String>,
    target_scheme: Option<String>,
    model: Option<String>,
    model_by_tag: BTreeMap<String, String>,
    system_prompt: Option<String>,
    skills: Vec<String>,
    tools: Vec<String>,
    stack: Vec<String>,
    plugins: Vec<String>,
    config: Option<PathBuf>,
    env: BTreeMap<String, String>,
    sandbox: Option<String>,
    read_only: bool,
    workspace_mode: Option<WorkspaceMode>,
    workspace: Option<SpawnWorkspace>,
    command: Vec<String>,
    args: Vec<String>,
}

/// Unified parsed catalog of `[agents.<id>]` and `[deploy.<name>]`, including nested bundle
/// sub-agents and deprecation-logged legacy `[roles.*]` / `[swarm.pools.*]` translations.
#[derive(Debug, Clone, Default)]
pub struct AgentCatalog {
    pub config_path: Option<PathBuf>,
    pub base_dir: Option<PathBuf>,
    pub agents: BTreeMap<AgentTypeId, AgentCatalogEntry>,
    /// Peer `[contracts] agent_runtime = 1` profiles (`agent_id -> runtime_id`) owned by `packages/agents`.
    pub peer_agents: BTreeMap<String, String>,
    pub deployments: BTreeMap<String, DeployConfig>,
    /// Validated standing peer-runtime `[deploy.<name>]` specs supervised by `packages/agents`.
    pub peer_deployments: BTreeMap<String, PeerDeploySpec>,
    pub warnings: Vec<String>,
    /// Preserves raw `[roles.*]` entries so exact-case legacy lookup (`[roles.Lead]` vs
    /// `[roles.lead]`) retains 100% parity during M0.2.
    legacy_roles_raw: BTreeMap<String, Value>,
    root_stack_value: Option<Value>,
}

fn log_deprecation_once(key: String, msg: &str) {
    static SEEN: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    let set = SEEN.get_or_init(|| Mutex::new(BTreeSet::new()));
    let mut guard = lock_or_recover(set);
    if guard.insert(key) {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "[impromptu] deprecation warning: {msg}");
    }
}

fn parse_legacy_pool_key(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("pool role name must be non-empty".into());
    }
    if trimmed.len() > 32 {
        return Err(format!("pool role name '{trimmed}' exceeds 32 characters"));
    }
    if trimmed.starts_with('-')
        || !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "invalid pool role name '{trimmed}': expected [A-Za-z0-9_-] without leading '-'"
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn translate_legacy_role(
    raw_key: &str,
    val: &Value,
    path: &Path,
) -> Result<AgentTypeConfig, String> {
    let obj = val.as_object().ok_or_else(|| {
        format!("invalid [roles.{raw_key}] in {}: expected table", path.display())
    })?;
    let mut cfg = obj.clone();
    let ui_order = match cfg.remove("ui_order").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_i64().ok_or_else(|| {
            format!(
                "invalid [roles.{raw_key}].ui_order in {}: expected integer, got {v}",
                path.display()
            )
        })?),
    };
    let supervisor = cfg.remove("supervisor").filter(|v| !v.is_null());
    if let Some(ref sup) = supervisor {
        if !sup.is_object() {
            return Err(format!(
                "invalid [roles.{raw_key}.supervisor] in {}: expected table",
                path.display()
            ));
        }
    }
    let tool_policy = cfg.remove("tool_policy").filter(|v| !v.is_null());
    if let Some(ref tp) = tool_policy {
        if !tp.is_object() {
            return Err(format!(
                "invalid [roles.{raw_key}.tool_policy] in {}: expected a table",
                path.display()
            ));
        }
    }
    let mut legacy_stack = Vec::new();
    let role_label = format!("roles.{}", raw_key.trim().to_ascii_lowercase());
    let extracted = extract_economy_topology_from_obj(&cfg, &role_label)?;
    cfg.remove("effort");
    cfg.remove("token_job");
    cfg.remove("allowed_peers");
    if let Some(st) = cfg.remove("stack").filter(|v| !v.is_null()) {
        if let Some(s) = st.as_str() {
            if let Some(clean) = opt_trimmed(Some(s)) {
                legacy_stack.push(clean);
            }
        } else if let Some(arr) = st.as_array() {
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    format!(
                        "invalid roles.{}.stack in {}: expected string items",
                        raw_key.trim().to_ascii_lowercase(),
                        path.display()
                    )
                })?;
                if let Some(clean) = opt_trimmed(Some(s)) {
                    legacy_stack.push(clean);
                }
            }
        } else {
            return Err(format!(
                "invalid roles.{}.stack in {}: expected string or array",
                raw_key.trim().to_ascii_lowercase(),
                path.display()
            ));
        }
    }
    Ok(AgentTypeConfig {
        runtime: AgentRuntime::Imp(ImpAgentSpec {
            config: cfg,
            legacy_stack,
            ..ImpAgentSpec::default()
        }),
        ui_order,
        tool_policy,
        supervisor,
        effort: extracted.effort,
        token_job: extracted.token_job,
        allowed_peers: extracted.allowed_peers,
        ..AgentTypeConfig::default()
    })
}

fn translate_legacy_pool(
    raw_role: &str,
    norm_role: &str,
    raw_cfg: &Value,
    path: &Path,
) -> Result<(DeployConfig, Option<AgentTypeConfig>), String> {
    let parsed: RawLegacyPool = serde_json::from_value(raw_cfg.clone())
        .map_err(|e| format!("invalid [swarm.pools.{raw_role}] in {}: {e}", path.display()))?;
    let agent_type = AgentTypeId::parse(norm_role)
        .map_err(|e| format!("invalid [swarm.pools.{raw_role}] in {}: {e}", path.display()))?;
    if let Some(ref s) = parsed.target_scheme {
        if s.trim().is_empty() {
            return Err(format!(
                "swarm.pools.{norm_role}.target_scheme must be non-empty when set"
            ));
        }
    }
    let target = parsed
        .target_scheme
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| if s.contains("://") { s.to_string() } else { format!("{s}://") });
    let synth_agent = if !parsed.command.is_empty() {
        if parsed.command[0].trim().is_empty() {
            return Err(format!("swarm.pools.{norm_role}.command[0] must be non-empty"));
        }
        Some(AgentTypeConfig {
            runtime: AgentRuntime::Exec(ExecAgentSpec {
                command: parsed.command.clone(),
                args: parsed.args.clone(),
                env: parsed.env.clone(),
                supports_fork: parsed.supports_fork,
                ..ExecAgentSpec::default()
            }),
            ..AgentTypeConfig::default()
        })
    } else {
        let mut cfg = Map::new();
        if let Some(ref m) = parsed.model {
            cfg.insert("model".into(), Value::String(m.clone()));
        }
        if let Some(ref sp) = parsed.system_prompt {
            cfg.insert("system_prompt".into(), Value::String(sp.clone()));
        }
        if !parsed.skills.is_empty() {
            cfg.insert(
                "skills".into(),
                Value::Array(parsed.skills.iter().cloned().map(Value::String).collect()),
            );
        }
        Some(AgentTypeConfig {
            runtime: AgentRuntime::Imp(ImpAgentSpec {
                config: cfg,
                legacy_stack: parsed.stack.clone(),
                ..ImpAgentSpec::default()
            }),
            ..AgentTypeConfig::default()
        })
    };
    let deploy = DeployConfig {
        agent_type,
        principal: None,
        handles: Vec::new(),
        target,
        lifecycle: parsed.lifecycle,
        scope: parsed.scope,
        binding: parsed.binding,
        on_status: parsed.on_status,
        max_concurrent: parsed.max_concurrent,
        max_forks: parsed.max_forks,
        supports_fork: parsed.supports_fork,
        max_consecutive_failures: parsed.max_consecutive_failures,
        id_prefix: parsed.id_prefix,
        model_by_tag: parsed.model_by_tag,
        sandbox: parsed.sandbox,
        read_only: parsed.read_only,
        workspace_mode: parsed.workspace_mode,
        workspace: parsed.workspace.map(DeployWorkspace::Spec),
        restart: None,
        stop_grace_secs: None,
        stores: BTreeMap::new(),
        config: Map::new(),
        legacy_pool: Some(LegacyPoolOverrides {
            model: parsed.model,
            system_prompt: parsed.system_prompt,
            skills: parsed.skills,
            tools: parsed.tools,
            stack: parsed.stack,
            plugins: parsed.plugins,
            config_path: parsed.config,
            env: parsed.env,
            command: parsed.command,
            args: parsed.args,
            raw_role_key: raw_role.to_string(),
        }),
    };
    Ok((deploy, synth_agent))
}

impl AgentCatalog {
    /// Loads and validates an [`AgentCatalog`] from `config_path`.
    pub fn from_config_path(path: &Path) -> Result<Self, String> {
        let root = load_config_json(path)?;
        Self::from_config_root(&root, path)
    }

    /// Parses `[agents.*]` and `[deploy.*]` from a decoded root config `Value`, translating legacy
    /// `[roles.*]` and `[swarm.pools.*]` with a deprecation warning, rejecting duplicate same-ID
    /// definitions across legacy and new sections, discovering nested `agents/<parent>/agents/<c>/`
    /// bundles, and validating the `extends` DAG (cycles, depth <= 8, unknown bases, runtime match).
    pub fn from_config_root(root: &Value, path: &Path) -> Result<Self, String> {
        let base_dir = path.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf);
        let mut catalog = Self {
            config_path: Some(path.to_path_buf()),
            base_dir: base_dir.clone(),
            root_stack_value: root.get("stack").cloned(),
            ..Self::default()
        };

        // 1. Parse canonical native `[agents.<id>]` (`runtime` omitted or `imp`/`exec`/`endpoint`).
        // Peer `[contracts] agent_runtime = 1` profiles (e.g. `runtime = "acp"` / `"claude"`) are
        // owned and validated fail-closed by `packages/agents` (`AgentsConfigSet::from_root_value`),
        // so skip non-empty non-native string `runtime` discriminators here (empty, null, and
        // non-string `runtime` values still fall through and fail closed).
        let mut explicit_agents: BTreeSet<AgentTypeId> = BTreeSet::new();
        if let Some(raw_agents) = root.get("agents").filter(|v| !v.is_null()) {
            let agents_obj = raw_agents
                .as_object()
                .ok_or_else(|| format!("invalid [agents] in {}: expected table", path.display()))?;
            for (raw_id, raw_cfg) in agents_obj {
                if let Some(rt) = peer_runtime_of_agent_value(raw_cfg) {
                    catalog.peer_agents.insert(raw_id.trim().to_string(), rt.to_string());
                    continue;
                }
                let id = AgentTypeId::parse(raw_id)
                    .map_err(|e| format!("invalid [agents.{raw_id}] in {}: {e}", path.display()))?;
                let cfg: AgentTypeConfig = serde_json::from_value(raw_cfg.clone())
                    .map_err(|e| format!("invalid [agents.{raw_id}] in {}: {e}", path.display()))?;
                let lexical_parent = id.parent();
                explicit_agents.insert(id.clone());
                catalog.agents.insert(
                    id.clone(),
                    AgentCatalogEntry {
                        id,
                        config: cfg,
                        origin: AgentEntryOrigin::Config,
                        lexical_parent,
                        base_dir: base_dir.clone(),
                        confine_root: None,
                        discovered_bundle: None,
                    },
                );
            }
        }

        // 2. Translate legacy `[roles.<name>]` (rejecting conflicts with `[agents.<id>]`).
        if let Some(raw_roles) = root.get("roles").filter(|v| !v.is_null()) {
            let roles_obj = raw_roles
                .as_object()
                .ok_or_else(|| format!("invalid [roles] in {}: expected table", path.display()))?;
            if !roles_obj.is_empty() {
                let msg = format!(
                    "[roles.*] in {} is deprecated; migrate entries to [agents.<id>] (scheduled for removal in M0.2b)",
                    path.display()
                );
                log_deprecation_once(format!("roles:{}", path.display()), &msg);
                catalog.warnings.push(msg);
            }
            for (raw_key, raw_val) in roles_obj {
                let folded = raw_key.trim().to_ascii_lowercase();
                let id = AgentTypeId::parse(&folded)
                    .map_err(|e| format!("invalid [roles.{raw_key}] in {}: {e}", path.display()))?;
                if explicit_agents.contains(&id) || catalog.peer_agents.contains_key(id.as_str()) {
                    return Err(format!(
                        "conflicting agent definition in {}: both [roles.{raw_key}] and [agents.{id}] are defined; remove legacy [roles.{raw_key}]",
                        path.display()
                    ));
                }
                let translated = translate_legacy_role(raw_key, raw_val, path)?;
                catalog.legacy_roles_raw.insert(raw_key.clone(), raw_val.clone());
                // Preserve exact-lowercase precedence when both `[roles.Lead]` and `[roles.lead]`
                // exist in a legacy config file.
                let is_exact_lower = raw_key == id.as_str();
                if is_exact_lower || !catalog.agents.contains_key(&id) {
                    catalog.agents.insert(
                        id.clone(),
                        AgentCatalogEntry {
                            id,
                            config: translated,
                            origin: AgentEntryOrigin::LegacyRole,
                            lexical_parent: None,
                            base_dir: base_dir.clone(),
                            confine_root: None,
                            discovered_bundle: None,
                        },
                    );
                }
            }
        }

        // 3. Discover nested `agents/<parent>/agents/<child>/` bundles (and bundle-local
        //    `[agents.*]`) for all explicit `imp` agents whose bundle directory exists on disk.
        let top_ids: Vec<AgentTypeId> = explicit_agents.iter().cloned().collect();
        for id in top_ids {
            let Some(bundle_rel) = catalog
                .agents
                .get(&id)
                .and_then(|e| e.config.runtime.as_imp())
                .and_then(|imp| imp.bundle.clone())
            else {
                continue;
            };
            let bundle_dir = resolve_bundle_path(&bundle_rel, base_dir.as_deref(), None)
                .map_err(|e| format!("invalid [agents.{id}].bundle in {}: {e}", path.display()))?;
            if bundle_dir.is_dir() {
                discover_nested_bundle_agents(&mut catalog, &id, &bundle_dir)?;
            }
        }

        // 4. Parse canonical `[deploy.<name>]`.
        let mut explicit_deploys: BTreeSet<String> = BTreeSet::new();
        if let Some(raw_deploy) = root.get("deploy").filter(|v| !v.is_null()) {
            let deploy_obj = raw_deploy
                .as_object()
                .ok_or_else(|| format!("invalid [deploy] in {}: expected table", path.display()))?;
            for (raw_name, raw_cfg) in deploy_obj {
                let name = validate_deploy_name(raw_name).map_err(|e| {
                    format!("invalid [deploy.{raw_name}] in {}: {e}", path.display())
                })?;
                let peer_rt = raw_cfg
                    .as_object()
                    .and_then(|m| m.get("type"))
                    .and_then(Value::as_str)
                    .and_then(|ty| catalog.peer_agents.get(ty.trim()))
                    .cloned();
                let cfg = if let Some(rt) = peer_rt {
                    let (cfg, spec) = parse_peer_deploy(&name, &rt, raw_cfg).map_err(|e| {
                        format!("invalid [deploy.{name}] in {}: {e}", path.display())
                    })?;
                    catalog.peer_deployments.insert(name.clone(), spec);
                    cfg
                } else {
                    let cfg: DeployConfig = serde_json::from_value(raw_cfg.clone()).map_err(|e| {
                        format!("invalid [deploy.{raw_name}] in {}: {e}", path.display())
                    })?;
                    cfg.validate(&name).map_err(|e| {
                        format!("invalid [deploy.{name}] in {}: {e}", path.display())
                    })?;
                    cfg
                };
                explicit_deploys.insert(name.clone());
                catalog.deployments.insert(name, cfg);
            }
        }

        // 5. Translate legacy `[swarm.pools.<role>]` (rejecting conflicts with `[deploy.<name>]`).
        if let Some(raw_pools) = root.get("swarm").and_then(|s| s.get("pools")) {
            let pools_obj = raw_pools.as_object().ok_or_else(|| {
                format!("invalid [swarm.pools] in {}: expected table", path.display())
            })?;
            if !pools_obj.is_empty() {
                let msg = format!(
                    "[swarm.pools.*] in {} is deprecated; migrate entries to [deploy.<name>] (scheduled for removal in M0.2b)",
                    path.display()
                );
                log_deprecation_once(format!("swarm.pools:{}", path.display()), &msg);
                catalog.warnings.push(msg);
            }
            let mut seen_legacy = BTreeSet::new();
            for (raw_role, raw_cfg) in pools_obj {
                let norm = parse_legacy_pool_key(raw_role).map_err(|e| {
                    format!("invalid [swarm.pools.{raw_role}] in {}: {e}", path.display())
                })?;
                if !seen_legacy.insert(norm.clone()) {
                    return Err(format!(
                        "duplicate [swarm.pools.{raw_role}] in {} (case-insensitive collision on '{norm}')",
                        path.display()
                    ));
                }
                if explicit_deploys.contains(&norm) {
                    return Err(format!(
                        "conflicting deployment definition in {}: both [swarm.pools.{raw_role}] and [deploy.{norm}] are defined; remove legacy [swarm.pools.{raw_role}]",
                        path.display()
                    ));
                }
                let (deploy, synth_agent) = translate_legacy_pool(raw_role, &norm, raw_cfg, path)?;
                if let Some(agent_cfg) = synth_agent {
                    if !catalog.agents.contains_key(&deploy.agent_type) {
                        catalog.agents.insert(
                            deploy.agent_type.clone(),
                            AgentCatalogEntry {
                                id: deploy.agent_type.clone(),
                                config: agent_cfg,
                                origin: AgentEntryOrigin::LegacyPool,
                                lexical_parent: None,
                                base_dir: base_dir.clone(),
                                confine_root: None,
                                discovered_bundle: None,
                            },
                        );
                    }
                }
                catalog.deployments.insert(norm, deploy);
            }
        }

        // 6. Validate `extends` DAG across all registered agent types and check explicit deploys.
        let all_ids: Vec<AgentTypeId> = catalog.agents.keys().cloned().collect();
        for id in &all_ids {
            let order = catalog.extends_order(id)?;
            let entry = &catalog.agents[id];
            match entry.config.runtime.kind() {
                AgentRuntimeKind::Exec => {
                    let has_cmd = order.iter().any(|aid| {
                        catalog.agents[aid]
                            .config
                            .runtime
                            .as_exec()
                            .is_some_and(|e| !e.command.is_empty())
                    });
                    if !has_cmd {
                        return Err(format!(
                            "invalid [agents.{id}] in {}: runtime = 'exec' requires a non-empty 'command' (directly or via extends)",
                            path.display()
                        ));
                    }
                }
                AgentRuntimeKind::Endpoint => {
                    let has_uri = order.iter().any(|aid| {
                        catalog.agents[aid]
                            .config
                            .runtime
                            .as_endpoint()
                            .is_some_and(|e| e.uri.is_some())
                    });
                    if !has_uri {
                        return Err(format!(
                            "invalid [agents.{id}] in {}: runtime = 'endpoint' requires 'uri' (directly or via extends)",
                            path.display()
                        ));
                    }
                }
                AgentRuntimeKind::Imp => {}
            }
        }

        agent_types_peer::validate_explicit_deploys(&catalog, &explicit_deploys, path)?;

        Ok(catalog)
    }

    /// Returns `true` when `[deploy.<name>]` targets a peer-runtime `[agents.<id>]` profile.
    pub fn is_peer_deployment(&self, name: &str) -> bool {
        self.peer_deployments.contains_key(name)
    }

    pub(crate) fn root_stack_value(&self) -> Option<&Value> {
        self.root_stack_value.as_ref()
    }

    /// Returns the raw legacy `[roles.*]` entry matching `role` (exact match before
    /// case-insensitive match), if `role` came from `[roles.*]`.
    pub fn legacy_role_raw(&self, role: Option<&str>) -> Option<&Value> {
        match_role_iter(self.legacy_roles_raw.iter(), role)
    }

    /// Returns `true` if `parent` owns at least one nested sub-agent (`lexical_parent == Some(parent)`).
    pub fn has_nested_children(&self, parent: &AgentTypeId) -> bool {
        self.agents.values().any(|e| e.lexical_parent.as_ref() == Some(parent))
    }

    /// Resolves `raw_parent` referenced by `child`'s `extends` field.
    fn resolve_extends_parent(
        &self,
        child: &AgentTypeId,
        raw_parent: &str,
        chain: &[AgentTypeId],
    ) -> Result<AgentTypeId, String> {
        let parsed = AgentTypeId::parse(raw_parent).map_err(|e| {
            format!("agent type '{child}' has invalid extends target '{raw_parent}': {e}")
        })?;
        if !parsed.is_nested() {
            if let Some(scope) = child.parent() {
                if let Ok(scoped) = scope.child(parsed.as_str()) {
                    if self.agents.contains_key(&scoped) {
                        return Ok(scoped);
                    }
                }
            }
        }
        let Some(target) = self.agents.get(&parsed) else {
            let chain_str = chain
                .iter()
                .map(AgentTypeId::as_str)
                .chain(std::iter::once(raw_parent))
                .collect::<Vec<_>>()
                .join(" -> ");
            return Err(format!(
                "agent type '{child}' extends unknown base type '{raw_parent}' (path: {chain_str})"
            ));
        };
        if let Some(ref owner) = target.lexical_parent {
            if !target.config.exported && !child.is_within_scope(owner) {
                return Err(format!(
                    "agent type '{child}' cannot extend private nested agent type '{parsed}' owned by '{owner}'"
                ));
            }
        }
        Ok(parsed)
    }

    /// Returns the deterministic bottom-to-top topological `extends` order ending with `id`.
    /// Rejects cycles (`a -> a`, `a -> b -> a`), chains deeper than [`MAX_AGENT_EXTENDS_DEPTH`],
    /// unknown bases, and mismatched runtime kinds.
    pub fn extends_order(&self, id: &AgentTypeId) -> Result<Vec<AgentTypeId>, String> {
        fn visit(
            cat: &AgentCatalog,
            cur: &AgentTypeId,
            visiting: &mut Vec<AgentTypeId>,
            visited: &mut BTreeSet<AgentTypeId>,
            out: &mut Vec<AgentTypeId>,
        ) -> Result<(), String> {
            if let Some(pos) = visiting.iter().position(|x| x == cur) {
                let cycle = visiting[pos..]
                    .iter()
                    .map(AgentTypeId::as_str)
                    .chain(std::iter::once(cur.as_str()))
                    .collect::<Vec<_>>()
                    .join(" -> ");
                return Err(format!("agent type extends cycle detected: {cycle}"));
            }
            if visited.contains(cur) {
                return Ok(());
            }
            if visiting.len() > MAX_AGENT_EXTENDS_DEPTH {
                let chain = visiting
                    .iter()
                    .map(AgentTypeId::as_str)
                    .chain(std::iter::once(cur.as_str()))
                    .collect::<Vec<_>>()
                    .join(" -> ");
                return Err(format!(
                    "agent type extends depth exceeds maximum of {MAX_AGENT_EXTENDS_DEPTH}: {chain}"
                ));
            }
            let Some(entry) = cat.agents.get(cur) else {
                return Err(format!("unknown agent type '{cur}'"));
            };
            visiting.push(cur.clone());
            if let Some(ref ext) = entry.config.extends {
                for raw_parent in ext.parents() {
                    let parent_id = cat.resolve_extends_parent(cur, raw_parent, visiting)?;
                    let parent_kind = cat.agents[&parent_id].config.runtime.kind();
                    let cur_kind = entry.config.runtime.kind();
                    if parent_kind != cur_kind {
                        return Err(format!(
                            "agent type '{cur}' (runtime = '{}') cannot extend '{parent_id}' (runtime = '{}')",
                            cur_kind.as_str(),
                            parent_kind.as_str()
                        ));
                    }
                    visit(cat, &parent_id, visiting, visited, out)?;
                }
            }
            visiting.pop();
            visited.insert(cur.clone());
            out.push(cur.clone());
            Ok(())
        }

        let mut visiting = Vec::new();
        let mut visited = BTreeSet::new();
        let mut out = Vec::new();
        visit(self, id, &mut visiting, &mut visited, &mut out)?;
        Ok(out)
    }

    /// Returns `true` if `caller` is permitted to resolve `target` from an enclosing scope.
    pub fn caller_allows_enclosing_type(
        &self,
        caller: Option<&AgentTypeId>,
        target: &AgentTypeId,
    ) -> bool {
        let Some(caller_id) = caller else {
            return true;
        };
        if caller_id == target {
            return true;
        }
        if let Some(entry) = self.agents.get(caller_id) {
            if let Some(ref allow) = entry.config.allow_parent_types {
                return allow.allows(target);
            }
        }
        // Nested sub-agents and parent types owning private nested sub-agents are lexically
        // isolated by default unless `allow_parent_types` explicitly opts in.
        !(caller_id.is_nested() || self.has_nested_children(caller_id))
    }

    /// Resolves a requested agent type name in `caller_role`'s lexical scope
    /// (`specs/agent-types.md` §4.1).
    ///
    /// - Checks `<caller>/<requested>` first when `requested` is a single segment.
    /// - Permits `caller` to reference its own direct nested children (`<caller>/<child>`) and
    ///   itself (e.g. standing warm forks).
    /// - Rejects access to another agent's private nested sub-agent (`exported = false`).
    /// - Gates enclosing-scope lookups on `allow_parent_types` when `caller` is nested, owns
    ///   nested sub-agents, or explicitly declares `allow_parent_types`.
    pub fn resolve_id_in_scope(
        &self,
        caller_role: Option<&str>,
        requested: &str,
    ) -> Result<AgentTypeId, ScopeResolveError> {
        let req_id = AgentTypeId::parse(requested).map_err(ScopeResolveError::Invalid)?;
        let caller_id = match caller_role.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Some(
                AgentTypeId::parse(&raw.to_ascii_lowercase())
                    .map_err(ScopeResolveError::Invalid)?,
            ),
            None => None,
        };

        if let Some(ref cid) = caller_id {
            if !req_id.is_nested() {
                if let Ok(local_id) = cid.child(req_id.as_str()) {
                    if self.agents.contains_key(&local_id) {
                        return Ok(local_id);
                    }
                }
            }
            if &req_id == cid && self.agents.contains_key(&req_id) {
                return Ok(req_id);
            }
        }

        let Some(entry) = self.agents.get(&req_id) else {
            return Err(ScopeResolveError::NotFound(format!(
                "unknown role '{requested}' (not defined in [roles] or [agents])"
            )));
        };

        if let Some(ref owner) = entry.lexical_parent {
            if caller_id.as_ref() == Some(owner) {
                return Ok(req_id);
            }
            if !entry.config.exported {
                return Err(ScopeResolveError::Forbidden(format!(
                    "agent type '{req_id}' is private to lexical parent '{owner}'"
                )));
            }
        }

        if !self.caller_allows_enclosing_type(caller_id.as_ref(), &req_id) {
            let cid = caller_id.as_ref().map(AgentTypeId::as_str).unwrap_or("");
            return Err(ScopeResolveError::Forbidden(format!(
                "agent type '{cid}' is not permitted to resolve enclosing-scope type '{req_id}' (set allow_parent_types to opt in)"
            )));
        }
        Ok(req_id)
    }

    /// Resolves an `AgentTypeId` (with `extends`, flat `Vec<StackEntry>`, bundle prompt, sibling
    /// asset paths, pinned-policy checks, and monotonic `tool_policy` narrowing).
    pub fn resolve_agent(
        &self,
        id: &AgentTypeId,
        opts: &BundleResolveOptions,
    ) -> Result<ResolvedAgentType, String> {
        let order = self.extends_order(id)?;
        let entry = &self.agents[id];
        match entry.config.runtime.kind() {
            AgentRuntimeKind::Imp => resolve_imp_agent_type(self, id, &order, None, opts),
            AgentRuntimeKind::Exec => {
                let mut merged = ExecAgentSpec::default();
                let mut description = None;
                let mut trust_domain = None;
                let mut ui_order = None;
                let mut effort = None;
                let mut token_job = None;
                let mut allowed_peers = None;
                for aid in &order {
                    let e = &self.agents[aid];
                    if e.config.description.is_some() {
                        description = e.config.description.clone();
                    }
                    if e.config.trust_domain.is_some() {
                        trust_domain = e.config.trust_domain.clone();
                    }
                    if e.config.ui_order.is_some() {
                        ui_order = e.config.ui_order;
                    }
                    if let Some(ef) = e.config.effort {
                        effort = crate::spawn::clamp_opt_effort(Some(ef), effort);
                    }
                    if let Some(tj) = e.config.token_job {
                        token_job = Some(tj);
                    }
                    if let Some(ref ap) = e.config.allowed_peers {
                        allowed_peers =
                            crate::spawn::intersect_opt_peers(allowed_peers.as_deref(), Some(ap));
                    }
                    if let Some(ex) = e.config.runtime.as_exec() {
                        if !ex.command.is_empty() {
                            merged.command = ex.command.clone();
                        }
                        if !ex.args.is_empty() {
                            merged.args = ex.args.clone();
                        }
                        for (k, v) in &ex.env {
                            merged.env.insert(k.clone(), v.clone());
                        }
                        for k in &ex.env_passthrough {
                            if !merged.env_passthrough.contains(k) {
                                merged.env_passthrough.push(k.clone());
                            }
                        }
                        if ex.cwd.is_some() {
                            merged.cwd = ex.cwd.clone();
                        }
                        merged.protocol = ex.protocol;
                        merged.supports_fork |= ex.supports_fork;
                    }
                }
                Ok(ResolvedAgentType {
                    id: id.clone(),
                    runtime: AgentRuntime::Exec(merged),
                    origin: entry.origin,
                    description,
                    trust_domain,
                    ui_order,
                    effort,
                    token_job,
                    allowed_peers,
                    extends_chain: order,
                    ..ResolvedAgentType::empty(id.clone(), entry.origin)
                })
            }
            AgentRuntimeKind::Endpoint => {
                let mut uri = None;
                let mut description = None;
                let mut trust_domain = None;
                let mut ui_order = None;
                let mut effort = None;
                let mut token_job = None;
                let mut allowed_peers = None;
                for aid in &order {
                    let e = &self.agents[aid];
                    if e.config.description.is_some() {
                        description = e.config.description.clone();
                    }
                    if e.config.trust_domain.is_some() {
                        trust_domain = e.config.trust_domain.clone();
                    }
                    if e.config.ui_order.is_some() {
                        ui_order = e.config.ui_order;
                    }
                    if let Some(ef) = e.config.effort {
                        effort = crate::spawn::clamp_opt_effort(Some(ef), effort);
                    }
                    if let Some(tj) = e.config.token_job {
                        token_job = Some(tj);
                    }
                    if let Some(ref ap) = e.config.allowed_peers {
                        allowed_peers =
                            crate::spawn::intersect_opt_peers(allowed_peers.as_deref(), Some(ap));
                    }
                    if let Some(ep) = e.config.runtime.as_endpoint() {
                        if ep.uri.is_some() {
                            uri = ep.uri.clone();
                        }
                    }
                }
                Ok(ResolvedAgentType {
                    id: id.clone(),
                    runtime: AgentRuntime::Endpoint(EndpointAgentSpec { uri }),
                    origin: entry.origin,
                    description,
                    trust_domain,
                    ui_order,
                    effort,
                    token_job,
                    allowed_peers,
                    extends_chain: order,
                    ..ResolvedAgentType::empty(id.clone(), entry.origin)
                })
            }
        }
    }

    /// Resolves a named `[deploy.<name>]` entry, applying `[deploy.<name>.config]` as a
    /// narrowing-only top layer over its resolved `AgentType`.
    pub fn resolve_deployment(
        &self,
        name: &str,
        opts: &BundleResolveOptions,
    ) -> Result<ResolvedDeployment, String> {
        let deploy = self
            .deployments
            .get(name)
            .ok_or_else(|| format!("unknown deployment '{name}'"))?
            .clone();
        if let Some(rt) = self.peer_agents.get(deploy.agent_type.as_str()) {
            return Err(format!(
                "deployment '{name}' targets peer-runtime agent '{}' (runtime = '{rt}') managed by packages/agents",
                deploy.agent_type
            ));
        }
        let agent = if let Some(entry) = self.agents.get(&deploy.agent_type) {
            if entry.config.runtime.kind() == AgentRuntimeKind::Imp {
                let order = self.extends_order(&deploy.agent_type)?;
                let overlay = (!deploy.config.is_empty())
                    .then(|| (format!("deploy.{name}.config"), &deploy.config));
                resolve_imp_agent_type(self, &deploy.agent_type, &order, overlay, opts)?
            } else {
                if !deploy.config.is_empty() {
                    return Err(format!(
                        "invalid [deploy.{name}.config]: inline imp config overrides are only supported for runtime = 'imp'"
                    ));
                }
                self.resolve_agent(&deploy.agent_type, opts)?
            }
        } else {
            let mut empty =
                ResolvedAgentType::empty(deploy.agent_type.clone(), AgentEntryOrigin::Config);
            if !deploy.config.is_empty() {
                if let Some(tp) = deploy.config.get("tool_policy").filter(|v| !v.is_null()) {
                    crate::agent_bundle::validate_tool_policy_table(
                        tp,
                        &format!("[deploy.{name}.config.tool_policy]"),
                    )?;
                    empty.tool_policy = Some(tp.clone());
                    empty
                        .tool_policy_layers
                        .push((format!("[deploy.{name}.config.tool_policy]"), tp.clone()));
                }
                empty.config = Value::Object(deploy.config.clone());
            }
            empty
        };
        Ok(ResolvedDeployment { name: name.to_string(), deploy, agent })
    }

    /// Resolves `id` for the current process, applying the narrowing `[deploy.<name>.config]`
    /// layer when spawned under a matching pool deployment (`IMP_POOL_ROLE`).
    pub fn resolve_active_agent(
        &self,
        id: &AgentTypeId,
        opts: &BundleResolveOptions,
    ) -> Result<ResolvedAgentType, String> {
        if let Some(dep_name) =
            std::env::var("IMP_POOL_ROLE").ok().and_then(|s| opt_trimmed(Some(&s)))
        {
            if self.deployments.get(&dep_name).is_some_and(|d| &d.agent_type == id) {
                return Ok(self.resolve_deployment(&dep_name, opts)?.agent);
            }
        }
        self.resolve_agent(id, opts)
    }

    /// Looks up a configured agent type by `role` (strict lookup for `[agents.*]`, case-folded
    /// lookup for legacy `[roles.*]`).
    pub fn lookup_role(&self, role: Option<&str>) -> Option<&AgentCatalogEntry> {
        let r = role.map(str::trim).filter(|s| !s.is_empty())?;
        if let Ok(id) = AgentTypeId::parse(r) {
            if let Some(e) = self.agents.get(&id) {
                return Some(e);
            }
        }
        let folded = r.to_ascii_lowercase();
        let id = AgentTypeId::parse(&folded).ok()?;
        self.agents.get(&id).filter(|e| e.is_legacy())
    }
}

/// Resolves `(agent_model, swarm_model)` across `[agents.<id>]` (including `extends` and bundles)
/// and legacy `[roles.<role>]`, preserving `core::config::resolve_role_and_swarm_models`
/// validation and exact-case precedence for legacy `[roles.*]`.
pub fn resolve_agent_and_swarm_models(
    root: &Value,
    path: &Path,
    role: Option<&str>,
) -> Result<(Option<String>, Option<String>), String> {
    let (legacy_role_m, swarm_m) = resolve_role_and_swarm_models(root, path, role)?;
    if root.get("agents").is_none_or(Value::is_null) {
        return Ok((legacy_role_m, swarm_m));
    }
    let catalog = AgentCatalog::from_config_root(root, path)?;
    let Some(entry) = catalog.lookup_role(role) else {
        return Ok((legacy_role_m, swarm_m));
    };
    if entry.is_legacy() {
        return Ok((legacy_role_m, swarm_m));
    }
    if entry.config.runtime.kind() != AgentRuntimeKind::Imp {
        return Ok((None, swarm_m));
    }
    let resolved = catalog.resolve_agent(&entry.id, &BundleResolveOptions::default())?;
    let model = match resolved.config.get("model").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| {
                format!(
                    "invalid model for agents.{} in {}: expected string",
                    entry.id,
                    path.display()
                )
            })?;
            let clean = s.trim();
            if clean.is_empty() {
                return Err(format!(
                    "invalid model for agents.{} in {}: must not be empty",
                    entry.id,
                    path.display()
                ));
            }
            Some(clean.to_string())
        }
    };
    Ok((model, swarm_m))
}

/// Resolves the effective inline/bundle config object for `role` from either `[agents.<id>]` or
/// legacy `[roles.<role>]` (returning `(label, config_value)`).
pub fn resolve_effective_agent_config(
    root: &Value,
    path: &Path,
    role: &str,
) -> Result<Option<(String, Value)>, String> {
    let catalog = AgentCatalog::from_config_root(root, path)?;
    let Some(entry) = catalog.lookup_role(Some(role)) else {
        return Ok(None);
    };
    if entry.origin == AgentEntryOrigin::LegacyRole {
        if let Some(raw) = catalog.legacy_role_raw(Some(role)) {
            return Ok(Some((format!("roles.{role}"), raw.clone())));
        }
    }
    if entry.origin == AgentEntryOrigin::LegacyPool {
        return Ok(None);
    }
    if entry.config.runtime.kind() != AgentRuntimeKind::Imp {
        return Ok(None);
    }
    let resolved = catalog.resolve_agent(&entry.id, &BundleResolveOptions::default())?;
    let mut cfg = resolved.config;
    if let (Some(obj), Some(sup)) = (cfg.as_object_mut(), resolved.supervisor.as_ref()) {
        obj.insert("supervisor".into(), sup.clone());
    }
    Ok(Some((format!("agents.{}.config", entry.id), cfg)))
}

/// Returns a cloned config root with `[agents.<role>]`'s resolved `config` projected into
/// `roles.<role>` so `core::plugin::resolve_named_plugin_group` honors
/// `[agents.<id>.config.plugins.<group>]` and bundle `[plugins.<group>]` with zero `core/` edits.
pub fn config_root_with_agent_role_overlay(
    root: &Value,
    path: &Path,
    role: Option<&str>,
) -> Result<Value, String> {
    if root.get("agents").is_none_or(Value::is_null) {
        return Ok(root.clone());
    }
    let catalog = AgentCatalog::from_config_root(root, path)?;
    let Some(r) = role.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(root.clone());
    };
    let Some(entry) = catalog.lookup_role(Some(r)) else {
        return Ok(root.clone());
    };
    if entry.is_legacy() || entry.config.runtime.kind() != AgentRuntimeKind::Imp {
        return Ok(root.clone());
    }
    let resolved = catalog.resolve_agent(&entry.id, &BundleResolveOptions::default())?;
    let mut out = root.clone();
    if let Some(obj) = out.as_object_mut() {
        let roles_slot =
            obj.entry("roles".to_string()).or_insert_with(|| Value::Object(Map::new()));
        if let Some(roles_map) = roles_slot.as_object_mut() {
            roles_map.insert(r.to_string(), resolved.config);
        }
    }
    Ok(out)
}

/// Helper converting an optional `DeployConfig` target scheme to a canonical `proc://`-style string.
pub fn format_deploy_target(scheme: Option<&str>) -> String {
    let clean = scheme.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(PROC_SCHEME);
    if clean.contains("://") {
        clean.to_string()
    } else {
        format!("{clean}://")
    }
}

/// Resolved economy & peer-topology bounds (`effort`, `token_job`, `allowed_peers`) for an agent
/// type, role, or root config overlay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoleSpawnBounds {
    pub effort: Option<impromptu_core::agent::ReasoningEffort>,
    pub token_job: Option<impromptu_core::agent::TokenJob>,
    pub allowed_peers: Option<Vec<String>>,
}

pub(crate) fn extract_economy_topology_from_obj(
    obj: &Map<String, Value>,
    label: &str,
) -> Result<RoleSpawnBounds, String> {
    let turn_obj = obj.get("turn").and_then(Value::as_object);
    let plugins_turn_obj = obj
        .get("plugins")
        .and_then(Value::as_object)
        .and_then(|p| p.get("turn"))
        .and_then(Value::as_object);
    let spawn_obj = obj.get("spawn").and_then(Value::as_object);
    let parse_effort = |v: Option<&Value>,
                        field: &str|
     -> Result<Option<impromptu_core::agent::ReasoningEffort>, String> {
        let Some(val) = v.filter(|x| !x.is_null()) else {
            return Ok(None);
        };
        let s = val.as_str().ok_or_else(|| format!("invalid {label}.{field}: expected string"))?;
        impromptu_core::agent::ReasoningEffort::parse(s)
            .map(Some)
            .map_err(|e| format!("invalid {label}.{field}: {e}"))
    };
    let parse_tj = |v: Option<&Value>,
                    field: &str|
     -> Result<Option<impromptu_core::agent::TokenJob>, String> {
        let Some(val) = v.filter(|x| !x.is_null()) else {
            return Ok(None);
        };
        let s = val.as_str().ok_or_else(|| format!("invalid {label}.{field}: expected string"))?;
        impromptu_core::agent::TokenJob::parse(s)
            .map(Some)
            .map_err(|e| format!("invalid {label}.{field}: {e}"))
    };
    let parse_peers = |v: Option<&Value>, field: &str| -> Result<Option<Vec<String>>, String> {
        let Some(val) = v.filter(|x| !x.is_null()) else {
            return Ok(None);
        };
        let arr =
            val.as_array().ok_or_else(|| format!("invalid {label}.{field}: expected array"))?;
        let mut raw = Vec::with_capacity(arr.len());
        for (i, item) in arr.iter().enumerate() {
            let s = item
                .as_str()
                .ok_or_else(|| format!("invalid {label}.{field}[{i}]: expected string"))?;
            raw.push(s.to_string());
        }
        crate::spawn::normalize_allowed_peers_list(&raw, &format!("{label}.{field}")).map(Some)
    };

    let top_effort = parse_effort(obj.get("effort"), "effort")?;
    let turn_effort = parse_effort(turn_obj.and_then(|t| t.get("effort")), "turn.effort")?;
    let plugins_turn_effort =
        parse_effort(plugins_turn_obj.and_then(|t| t.get("effort")), "plugins.turn.effort")?;
    let effort = crate::spawn::clamp_opt_effort(
        crate::spawn::clamp_opt_effort(top_effort, turn_effort),
        plugins_turn_effort,
    );

    let top_tj = parse_tj(obj.get("token_job"), "token_job")?;
    let turn_tj = parse_tj(turn_obj.and_then(|t| t.get("token_job")), "turn.token_job")?;
    let plugins_turn_tj =
        parse_tj(plugins_turn_obj.and_then(|t| t.get("token_job")), "plugins.turn.token_job")?;
    let token_job = top_tj.or(plugins_turn_tj).or(turn_tj);

    let top_peers = parse_peers(obj.get("allowed_peers"), "allowed_peers")?;
    let spawn_peers =
        parse_peers(spawn_obj.and_then(|s| s.get("allowed_peers")), "spawn.allowed_peers")?;
    let allowed_peers =
        crate::spawn::intersect_opt_peers(spawn_peers.as_deref(), top_peers.as_deref());

    Ok(RoleSpawnBounds { effort, token_job, allowed_peers })
}

pub(crate) fn extract_economy_topology_from_config(
    val: &Value,
    label: &str,
) -> Result<RoleSpawnBounds, String> {
    let Some(obj) = val.as_object() else {
        return Ok(RoleSpawnBounds::default());
    };
    extract_economy_topology_from_obj(obj, label)
}

/// Resolves effective `effort`, `token_job`, and `allowed_peers` from root `[turn]`/`[spawn]` and
/// the optional `[agents.<role>]` / `[roles.<role>]` entry in `root`.
pub fn resolve_role_spawn_bounds(
    root: &Value,
    path: &Path,
    role: Option<&str>,
) -> Result<RoleSpawnBounds, String> {
    let root_bounds = extract_economy_topology_from_config(root, &path.display().to_string())?;
    let Some(r) = role.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(root_bounds);
    };
    let catalog = AgentCatalog::from_config_root(root, path)?;
    let resolved = if let Some(entry) = catalog.lookup_role(Some(r)) {
        catalog.resolve_agent(&entry.id, &BundleResolveOptions::default())?
    } else if catalog.deployments.contains_key(r) && !catalog.is_peer_deployment(r) {
        catalog.resolve_deployment(r, &BundleResolveOptions::default())?.agent
    } else {
        return Ok(root_bounds);
    };
    Ok(RoleSpawnBounds {
        effort: crate::spawn::clamp_opt_effort(resolved.effort, root_bounds.effort),
        token_job: resolved.token_job.or(root_bounds.token_job),
        allowed_peers: crate::spawn::intersect_opt_peers(
            root_bounds.allowed_peers.as_deref(),
            resolved.allowed_peers.as_deref(),
        ),
    })
}
