//! Public specification, tool argument, configuration, and extension types for `Spawn`.

use super::uri::{parse_emit_scheme, validate_default_scheme, InprocOptions};
use super::{DEFAULT_SPAWN_SCHEME, INPROC_SCHEME, STDIO_SCHEME};
use crate::process::{DEFAULT_RELOAD_DRAIN_TIMEOUT_SECS, DEFAULT_STOP_GRACE_MS};
use async_trait::async_trait;
use impromptu_core::{Context, Event};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn is_false(b: &bool) -> bool {
    !*b
}

/// Parent response when a child emits `loop_breaker.escalate` or `turn.error`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EscalationAction {
    #[default]
    NotifyParent,
    AbortChild,
    RestartChild,
    TraceOnly,
}

/// Explicit, opt-in workspace creation request forwarded to the registered `workspace_create`
/// tool when spawning a child. When omitted (`None`), `Spawn` inherits the parent's working
/// directory (or binds `cwd` directly) and never auto-creates, auto-merges, or auto-deletes a
/// workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SpawnWorkspace {
    /// Optional backend name (e.g. `"git_worktree"`, `"tempdir"`, or any registered backend);
    /// auto-detected when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Optional caller-chosen workspace id (`[A-Za-z0-9][A-Za-z0-9._-]{0,63}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional source working directory; defaults to the parent's working directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_cwd: Option<PathBuf>,
    /// Optional base revision / commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    /// Optional branch name to create in the new workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// When `true`, carry uncommitted working-tree state from `source_cwd` into the new workspace.
    #[serde(default)]
    pub fork: bool,
}

/// Summary of a workspace created via `workspace_create` for a spawned child.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProvisionedWorkspace {
    pub id: String,
    pub uri: String,
    pub backend: String,
    pub path: PathBuf,
}

/// Opaque remote agent descriptor returned by [`RemoteTransport::spawn`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHandle {
    pub endpoint: String,
    #[serde(default)]
    pub metadata: Value,
}

/// Pluggable remote agent spawn/send/stop transport declaring its handled URI scheme(s)
/// (e.g. `&["ssh"]`). Registered onto `SpawnConfig::remotes` or
/// `SpawnHandle::register_remote_transport` with zero hardcoded scheme strings in `Spawn`.
#[async_trait]
pub trait RemoteTransport: Send + Sync {
    /// Lowercase RFC 3986 URI schemes handled by this transport (e.g. `&["ssh"]`).
    fn schemes(&self) -> &[&str];
    async fn spawn(&self, parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String>;
    async fn send(
        &self,
        principal: &str,
        handle: &RemoteHandle,
        event: Event,
    ) -> Result<(), String>;
    async fn stop(
        &self,
        principal: &str,
        handle: &RemoteHandle,
        grace: Duration,
    ) -> Result<(), String>;
}

/// Normalized, reload-preserving child actor specification whose execution and supervision
/// topology is inferred purely from `target`'s URI scheme.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChildSpec {
    /// Canonical target URI (`inproc://<name>[?...]`, `proc://<name>`, `stdio://<cmd>`,
    /// `unix:///path.sock`, `http(s)://...`, `ui://<id>`, `ssh://[user@]<host>/<name>`, ...).
    /// When empty, defaults to `<cfg.default_scheme>://<principal>`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    /// Validated actor short id (auto-inferred from `target` when left empty).
    #[serde(default)]
    pub principal: String,
    /// Optional orthogonal `inproc://` configuration (merged with any `target` query params).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inproc: Option<InprocOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional per-spawn reasoning effort ceiling (`low`, `medium`, `high`), clamped
    /// monotonically against role and parent ceilings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<impromptu_core::agent::ReasoningEffort>,
    /// Optional per-spawn telemetry job classification (`scouting`, `coding`, `review`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_job: Option<impromptu_core::agent::TokenJob>,
    /// Optional fail-closed peer communication ACL (`Some([])` denies all peer messaging,
    /// `Some(["lead", "role:reviewer"])` permits only matching principals/roles, `None` inherits).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_peers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<SpawnWorkspace>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_alive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub meta: Value,
    #[serde(default)]
    pub reset_circuit: bool,
    /// When `true` for a `proc://` child, omits `PR_SET_PDEATHSIG` / `kill_on_drop` and leaves the
    /// child running (and online in Store) across graceful supervisor restarts (`app.shutdown` /
    /// `SpawnHandle::shutdown_for_restart`). Explicit `agent_stop` and `shutdown_all` still reap it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub detach_on_shutdown: bool,
}

impl ChildSpec {
    pub fn is_custom_cmd(&self) -> bool {
        self.cmd.as_ref().is_some_and(|c| !c.is_empty())
            || parse_emit_scheme(&self.target).as_deref() == Some(STDIO_SCHEME)
    }

    pub fn scheme(&self) -> Option<String> {
        parse_emit_scheme(&self.target)
    }
}

/// Result of preparing a spawn via [`SpawnExtension::before_spawn`].
#[derive(Clone, Debug, Default)]
pub struct BeforeSpawnPatch {
    pub env: BTreeMap<String, String>,
    pub extra_args: Vec<String>,
    pub resolved_spec: Option<ChildSpec>,
}

/// Exit observation passed to [`SpawnExtension::after_exit`].
#[derive(Clone, Debug)]
pub struct ChildExitInfo {
    pub principal: String,
    pub scheme: String,
    pub endpoint: String,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub summary: String,
    pub clean: bool,
    pub stopped_by_parent: bool,
    pub stop_reason: Option<String>,
    pub delete_actor: bool,
    pub uptime_ms: i64,
    pub log_tail: Option<String>,
    pub spec: ChildSpec,
}

/// Extension outcome for [`SpawnExtension::after_exit`].
#[derive(Clone, Debug, Default)]
pub struct AfterExitReport {
    pub active_work: Vec<String>,
    pub suppress_wake: bool,
    pub suppress_respawn: bool,
}

/// Optional Store-free extension seam implemented by `ActorBridge` (without coupling `Spawn` to `Store`).
#[async_trait]
pub trait SpawnExtension: Send + Sync {
    fn next_principal(&self, _role: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn load_saved_spec(&self, _principal: &str) -> Result<Option<ChildSpec>, String> {
        Ok(None)
    }
    fn validate_role(&self, _role: &str) -> Result<(), String> {
        Ok(())
    }
    /// Resolves and validates `role` inside `caller_role`'s lexical agent-type scope, returning the
    /// canonical role / `AgentTypeId` string (e.g. `"workflow-auditor"` -> `"cos/workflow-auditor"`).
    fn resolve_role_in_scope(
        &self,
        _caller_role: Option<&str>,
        role: &str,
    ) -> Result<String, String> {
        self.validate_role(role)?;
        Ok(role.to_string())
    }
    async fn before_spawn(
        &self,
        _parent: &str,
        _spec: &ChildSpec,
        _child_depth: u32,
        _is_reload: bool,
    ) -> Result<BeforeSpawnPatch, String> {
        Ok(BeforeSpawnPatch::default())
    }
    async fn before_spawn_with_ctx(
        &self,
        parent: &str,
        spec: &ChildSpec,
        child_depth: u32,
        is_reload: bool,
        _caller_ctx: Option<&Context>,
    ) -> Result<BeforeSpawnPatch, String> {
        self.before_spawn(parent, spec, child_depth, is_reload).await
    }
    /// Prepares a supervisor-initiated reload (`is_reload = true`) or automatic crash respawn
    /// (`is_reload = false`), verifying any `binding_token` returned by
    /// [`Self::pinned_child_token`] so restarts stay pinned to the original child scope without
    /// letting fresh spawns adopt it.
    async fn before_restart(
        &self,
        parent: &str,
        spec: &ChildSpec,
        child_depth: u32,
        is_reload: bool,
        _binding_token: Option<u64>,
    ) -> Result<BeforeSpawnPatch, String> {
        self.before_spawn_with_ctx(parent, spec, child_depth, is_reload, None).await
    }
    /// Returns a monotonic token while `principal` holds a non-default extension-pinned child
    /// binding whose origin must survive reload/respawn and whose `saved_spec` must be dropped on
    /// terminal exit.
    fn pinned_child_token(&self, _principal: &str) -> Option<u64> {
        None
    }
    /// Releases any extension-pinned child binding for `principal` (when `token` is `Some(t)`,
    /// only if the current binding still carries `t`).
    fn release_child_binding(&self, _principal: &str, _token: Option<u64>) {}
    async fn attach_inproc_child(
        &self,
        _parent: &str,
        _spec: &ChildSpec,
        _options: &InprocOptions,
        _child_ctx: &mut Context,
        _child_cancel: &CancellationToken,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn after_started(
        &self,
        _parent: &str,
        _spec: &ChildSpec,
        _pid: Option<u32>,
        _endpoint: &str,
        _child_depth: u32,
        _is_reload: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn rollback_failed_spawn(&self, _parent: &str, _spec: &ChildSpec, _error: &str) {}
    async fn after_exit(&self, _parent: &str, _info: &ChildExitInfo) -> AfterExitReport {
        AfterExitReport::default()
    }
    async fn request_graceful_stop(
        &self,
        _parent: &str,
        _principal: &str,
        _reason: &str,
    ) -> Result<bool, String> {
        Ok(false)
    }
    /// Terminates an identity-verified detached local `proc://` child (e.g. a pool worker,
    /// reviewer, or prefix fork surviving a prior supervisor restart) that is not in the current
    /// `SpawnHandle`'s active map. Returns `Ok(Some(pid))` when a matching process was signaled.
    async fn terminate_detached_child(
        &self,
        _parent: &str,
        _principal: &str,
        _grace: Duration,
    ) -> Result<Option<u32>, String> {
        Ok(None)
    }
    async fn before_external_register(
        &self,
        _parent: &str,
        _spec: &ChildSpec,
        _endpoint: &str,
        _is_reload: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn before_external_register_with_ctx(
        &self,
        parent: &str,
        spec: &ChildSpec,
        endpoint: &str,
        is_reload: bool,
        _caller_ctx: Option<&Context>,
    ) -> Result<(), String> {
        self.before_external_register(parent, spec, endpoint, is_reload).await
    }
    async fn send_fallback(
        &self,
        _sender: &str,
        _target_principal: &str,
        _event: Event,
        _caller_ctx: Option<&Context>,
    ) -> Result<bool, String> {
        Ok(false)
    }
    fn reload_candidates(
        &self,
        _parent: &str,
    ) -> Result<Vec<(String, Option<String>, bool)>, String> {
        Ok(Vec::new())
    }
    fn lookup_actor_role(&self, _principal: &str) -> Option<String> {
        None
    }
    fn lookup_actor_roles(&self, principal: &str) -> Vec<String> {
        self.lookup_actor_role(principal).into_iter().collect()
    }
}

/// Tool arguments for `agent_spawn`. Execution and supervision topology are inferred solely from
/// `target` (e.g. `inproc://worker1`, `proc://worker1`, `stdio://...`, `unix:///...`,
/// `https://...`, `ui://...`, `ssh://...`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSpawnArgs {
    /// Target actor URI (`inproc://<name>[?...]`, `proc://<name>`, `stdio://<cmd>`,
    /// `unix:///path.sock`, `http(s)://...`, `ui://<id>`, `ssh://[user@]<host>/<name>`, ...).
    /// When omitted, resolves to `<default_scheme>://<principal>`.
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub principal: Option<String>,
    #[serde(default)]
    pub inproc: Option<InprocOptions>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// Optional per-spawn reasoning effort (`"low"`, `"medium"`, or `"high"`).
    #[serde(default)]
    pub effort: Option<impromptu_core::agent::ReasoningEffort>,
    /// Optional per-spawn token job label (`"scouting"`, `"coding"`, `"review"`, etc.).
    #[serde(default)]
    pub token_job: Option<impromptu_core::agent::TokenJob>,
    /// Optional fail-closed peer communication ACL (`[]` denies all peer messaging; `"*"` allows all).
    #[serde(default)]
    pub allowed_peers: Option<Vec<String>>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub cmd: Option<Vec<String>>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional explicit workspace creation request (mutually exclusive with `cwd`); invokes
    /// `workspace_create` and binds the created workspace path without auto-merge or auto-cleanup.
    #[serde(default)]
    pub workspace: Option<SpawnWorkspace>,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub keep_alive: Option<bool>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub meta: Option<Value>,
}

/// Tool arguments for `agent_start`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentStartArgs {
    pub principal: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub inproc: Option<InprocOptions>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// Optional per-spawn reasoning effort (`"low"`, `"medium"`, or `"high"`).
    #[serde(default)]
    pub effort: Option<impromptu_core::agent::ReasoningEffort>,
    /// Optional per-spawn token job label (`"scouting"`, `"coding"`, `"review"`, etc.).
    #[serde(default)]
    pub token_job: Option<impromptu_core::agent::TokenJob>,
    /// Optional fail-closed peer communication ACL (`[]` denies all peer messaging; `"*"` allows all).
    #[serde(default)]
    pub allowed_peers: Option<Vec<String>>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub cmd: Option<Vec<String>>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional explicit workspace creation request (mutually exclusive with `cwd`).
    #[serde(default)]
    pub workspace: Option<SpawnWorkspace>,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub keep_alive: Option<bool>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub reset_circuit: Option<bool>,
}

/// Tool arguments for `agent_stop`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct AgentStopArgs {
    pub principal: String,
    #[serde(default)]
    pub delete: Option<bool>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Tool arguments for rolling `agent_reload`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct AgentReloadArgs {
    #[serde(default)]
    pub principals: Option<Vec<String>>,
    #[serde(default)]
    pub roles: Option<Vec<String>>,
    #[serde(default)]
    pub drain_timeout_secs: Option<u64>,
    #[serde(default)]
    pub max_concurrent: Option<usize>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Tool arguments for `agent_send` (`agent://<principal>`).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct AgentSendArgs {
    pub principal: String,
    pub text: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub data: Option<Value>,
}

/// Tool arguments for `agent_list`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentListArgs {
    /// Optional URI scheme filter (e.g. `"inproc"`, `"proc"`, `"stdio"`, `"ssh"`).
    #[serde(default)]
    pub scheme: Option<String>,
    #[serde(default)]
    pub include_stopped: Option<bool>,
}

/// Status code for an individual child in [`AgentReloadReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReloadItemStatus {
    Reloaded,
    Skipped,
    Failed,
    Cancelled,
}

/// Per-agent rolling-reload outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReloadAgentOutcome {
    pub principal: String,
    pub status: ReloadItemStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_pid: Option<u32>,
    pub drained_gracefully: bool,
    pub escalated_sigterm: bool,
    pub escalated_sigkill: bool,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Aggregate report returned by `agent_reload`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentReloadReport {
    pub ok: bool,
    pub cancelled: bool,
    pub drain_timeout_secs: u64,
    pub reloaded: usize,
    pub skipped: usize,
    pub failed: usize,
    pub results: Vec<ReloadAgentOutcome>,
}

/// Summary status of an actor tracked by [`super::Spawn`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChildStatus {
    pub principal: String,
    pub scheme: String,
    pub running: bool,
    pub supervised: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub depth: u32,
}

fn default_self_principal() -> String {
    "root".into()
}
fn default_true() -> bool {
    true
}
fn default_spawn_scheme() -> String {
    DEFAULT_SPAWN_SCHEME.into()
}
fn default_stop_grace_ms() -> u64 {
    DEFAULT_STOP_GRACE_MS
}
fn default_reload_drain_secs() -> u64 {
    DEFAULT_RELOAD_DRAIN_TIMEOUT_SECS
}

/// Declarative `[spawn]` configuration parsed from config files (strictly validated).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnFileConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_spawn_scheme")]
    pub default_scheme: String,
    #[serde(default)]
    pub inproc: InprocOptions,
    #[serde(default)]
    pub allow_custom_cmd: bool,
    #[serde(default)]
    pub escalation: EscalationAction,
    #[serde(default = "default_stop_grace_ms")]
    pub stop_grace_ms: u64,
    #[serde(default = "default_reload_drain_secs")]
    pub reload_drain_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_peers: Option<Vec<String>>,
}

impl Default for SpawnFileConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_scheme: default_spawn_scheme(),
            inproc: InprocOptions::default(),
            allow_custom_cmd: false,
            escalation: EscalationAction::NotifyParent,
            stop_grace_ms: DEFAULT_STOP_GRACE_MS,
            reload_drain_timeout_secs: DEFAULT_RELOAD_DRAIN_TIMEOUT_SECS,
            allowed_peers: None,
        }
    }
}

impl SpawnFileConfig {
    pub fn from_config_value(val: &serde_json::Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        let mut parsed: Self = serde_json::from_value(val.clone())
            .map_err(|e| format!("invalid spawn config: {e}"))?;
        parsed.default_scheme = validate_default_scheme(&parsed.default_scheme)
            .map_err(|e| format!("invalid spawn config: {e}"))?;
        parsed.allowed_peers =
            normalize_opt_allowed_peers(parsed.allowed_peers, "spawn.allowed_peers")?;
        Ok(parsed)
    }
}

/// Validates and canonicalizes a list of peer ACL entries (`"*"`, `"role:<id>"`, or `<principal>`).
pub fn normalize_allowed_peers_list(list: &[String], label: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(list.len());
    for (idx, raw) in list.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(format!(
                "invalid {label}[{idx}] '{raw}': expected '*', 'role:<id>', or non-empty principal"
            ));
        }
        let canonical = if trimmed == "*" {
            "*".to_string()
        } else if let Some(rest) =
            trimmed.get(..5).filter(|p| p.eq_ignore_ascii_case("role:")).map(|_| &trimmed[5..])
        {
            let clean = rest.trim();
            if clean.is_empty() {
                return Err(format!(
                    "invalid {label}[{idx}] '{raw}': role name after 'role:' must not be empty"
                ));
            }
            format!("role:{}", clean.to_ascii_lowercase())
        } else {
            let bare = trimmed
                .strip_prefix("agent://")
                .or_else(|| trimmed.strip_prefix("agent:"))
                .unwrap_or(trimmed);
            crate::process::validate_child_id(bare)
                .map_err(|e| format!("invalid {label}[{idx}] '{raw}': {e}"))?
        };
        if !out.contains(&canonical) {
            out.push(canonical);
        }
    }
    Ok(out)
}

pub fn normalize_opt_allowed_peers(
    peers: Option<Vec<String>>,
    label: &str,
) -> Result<Option<Vec<String>>, String> {
    peers.map(|list| normalize_allowed_peers_list(&list, label)).transpose()
}

pub fn clamp_opt_effort(
    requested: Option<impromptu_core::agent::ReasoningEffort>,
    ceiling: Option<impromptu_core::agent::ReasoningEffort>,
) -> Option<impromptu_core::agent::ReasoningEffort> {
    match (requested, ceiling) {
        (Some(r), Some(c)) => Some(r.min(c)),
        (Some(r), None) => Some(r),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    }
}

/// Monotonic intersection of two optional `allowed_peers` ACLs (`None` means unrestricted;
/// `Some([])` means deny all).
pub fn intersect_opt_peers(
    ceiling: Option<&[String]>,
    requested: Option<&[String]>,
) -> Option<Vec<String>> {
    match (ceiling, requested) {
        (None, None) => None,
        (Some(c), None) => Some(c.to_vec()),
        (None, Some(r)) => Some(r.to_vec()),
        (Some(c), Some(r)) => {
            if c.iter().any(|x| x == "*") {
                return Some(r.to_vec());
            }
            if r.iter().any(|x| x == "*") {
                return Some(c.to_vec());
            }
            let mut out = Vec::new();
            for entry in r {
                if c.iter().any(|ce| ce == entry) && !out.contains(entry) {
                    out.push(entry.clone());
                }
            }
            Some(out)
        }
    }
}

/// Returns `true` iff `target_principal` (bare or `role:...`) or `target_role` is allowed by
/// `allowed_peers`. An empty slice `[]` always fails closed (`false`).
pub fn is_peer_allowed(
    allowed_peers: &[String],
    target_principal: &str,
    target_role: Option<&str>,
) -> bool {
    let roles: Vec<String> = target_role.into_iter().map(str::to_string).collect();
    is_peer_allowed_roles(allowed_peers, target_principal, &roles)
}

/// Multi-role variant of [`is_peer_allowed`], matching when `target_principal` or any role in
/// `target_roles` is permitted by `allowed_peers`.
pub fn is_peer_allowed_roles(
    allowed_peers: &[String],
    target_principal: &str,
    target_roles: &[String],
) -> bool {
    let trimmed = target_principal.trim();
    let bare_target = trimmed
        .strip_prefix("agent://")
        .or_else(|| trimmed.strip_prefix("agent:"))
        .unwrap_or(trimmed);
    let clean_roles: Vec<&str> = target_roles
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.get(..5).filter(|p| p.eq_ignore_ascii_case("role:")).map(|_| &s[5..]).unwrap_or(s)
        })
        .collect();
    allowed_peers.iter().any(|entry| {
        if entry == "*" {
            return true;
        }
        if let Some(allowed_role) =
            entry.get(..5).filter(|p| p.eq_ignore_ascii_case("role:")).map(|_| &entry[5..])
        {
            if bare_target.eq_ignore_ascii_case(entry) {
                return true;
            }
            return clean_roles.iter().any(|r| r.eq_ignore_ascii_case(allowed_role));
        }
        bare_target == entry
    })
}

pub fn read_trusted_effort(
    trusted: &BTreeMap<String, Value>,
) -> Result<Option<impromptu_core::agent::ReasoningEffort>, String> {
    let Some(val) = trusted.get("effort").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let raw =
        val.as_str().ok_or_else(|| "invalid trusted['effort']: expected string".to_string())?;
    impromptu_core::agent::ReasoningEffort::parse(raw).map(Some)
}

pub fn read_trusted_allowed_peers(
    trusted: &BTreeMap<String, Value>,
) -> Result<Option<Vec<String>>, String> {
    let Some(val) = trusted.get("allowed_peers").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = val
        .as_array()
        .ok_or_else(|| "invalid trusted['allowed_peers']: expected array".to_string())?;
    let mut raw = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let s = item
            .as_str()
            .ok_or_else(|| format!("invalid trusted['allowed_peers'][{i}]: expected string"))?;
        raw.push(s.to_string());
    }
    normalize_allowed_peers_list(&raw, "trusted.allowed_peers").map(Some)
}

/// Default shared supervisor control-event handle for legacy `lead` supervisors.
pub const DEFAULT_SUPERVISOR_CONTROL_HANDLE: &str = "supervisor:role:lead";

/// Declarative `[swarm.supervisor]` (or per-role `[roles.<id>.supervisor]`) capability config
/// (`specs/agent-types.md` §2.3).
///
/// Omitted fields (`None`) preserve legacy role defaults during the M0.1 -> M0.2 config cutover
/// (`true` + `"supervisor:role:lead"` for `lead`, `false` + `None` for all other agent types).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SupervisorConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_tasks: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_spawn: Option<bool>,
    /// Shared supervisor control-event handle (e.g. `"supervisor:role:cos"`). Empty string disables
    /// listening on a shared handle while preserving `supervisor:<self_principal>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_handle: Option<String>,
}

/// Resolved concrete supervisor capabilities for a single agent instance.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SupervisorCapabilities {
    pub dispatch_tasks: bool,
    pub watchdog: bool,
    pub can_spawn: bool,
    pub control_handle: Option<String>,
}

impl SupervisorCapabilities {
    pub fn legacy_lead() -> Self {
        Self {
            dispatch_tasks: true,
            watchdog: true,
            can_spawn: true,
            control_handle: Some(DEFAULT_SUPERVISOR_CONTROL_HANDLE.to_string()),
        }
    }

    pub fn is_supervisor(&self) -> bool {
        self.can_spawn || self.dispatch_tasks || self.watchdog || self.control_handle.is_some()
    }
}

fn validate_control_handle(raw: &str, label: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let Some(rest) = trimmed.strip_prefix("supervisor:") else {
        return Err(format!(
            "invalid {label}.control_handle '{trimmed}': must start with 'supervisor:'"
        ));
    };
    if rest.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "invalid {label}.control_handle '{trimmed}': must have a non-empty target without whitespace or control characters"
        ));
    }
    Ok(Some(trimmed.to_string()))
}

impl SupervisorConfig {
    /// Returns legacy omitted-key defaults (`lead` enabled, every other agent type disabled)
    /// until M0.2 completes the `[agents.*]` / `[deploy.*]` cutover.
    pub fn legacy_defaults_for_role(role: Option<&str>) -> SupervisorCapabilities {
        if role.is_some_and(|r| r.trim().eq_ignore_ascii_case("lead")) {
            SupervisorCapabilities::legacy_lead()
        } else {
            SupervisorCapabilities::default()
        }
    }

    pub fn from_config_value(val: &Value, label: &str) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        if !val.is_object() {
            return Err(format!("invalid {label}: expected a table"));
        }
        let mut parsed: Self =
            serde_json::from_value(val.clone()).map_err(|e| format!("invalid {label}: {e}"))?;
        if let Some(ref raw) = parsed.control_handle {
            parsed.control_handle = Some(validate_control_handle(raw, label)?.unwrap_or_default());
        }
        Ok(parsed)
    }

    pub fn apply_to(&self, target: &mut SupervisorCapabilities) {
        if let Some(v) = self.dispatch_tasks {
            target.dispatch_tasks = v;
        }
        if let Some(v) = self.watchdog {
            target.watchdog = v;
        }
        if let Some(v) = self.can_spawn {
            target.can_spawn = v;
        }
        if let Some(ref h) = self.control_handle {
            let trimmed = h.trim();
            target.control_handle = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
    }

    fn apply_role_tables(
        root: &Value,
        path: &std::path::Path,
        role: Option<&str>,
        out: &mut SupervisorCapabilities,
    ) -> Result<(), String> {
        Self::apply_role_tables_inner(root, path, role, out, true)
    }

    fn apply_role_tables_inner(
        root: &Value,
        path: &std::path::Path,
        role: Option<&str>,
        out: &mut SupervisorCapabilities,
        require_bundle_dir: bool,
    ) -> Result<(), String> {
        let Some(r) = role.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        if root.get("agents").is_some_and(|v| !v.is_null()) {
            let catalog = crate::agent_types::AgentCatalog::from_config_root(root, path)?;
            let Some(entry) = catalog.lookup_role(Some(r)) else {
                return Ok(());
            };
            if entry.origin == crate::agent_types::AgentEntryOrigin::LegacyRole {
                if let Some(raw) = catalog.legacy_role_raw(Some(r)) {
                    return Self::apply_supervisor_fields(raw, &format!("roles.{r}"), path, out);
                }
                return Ok(());
            }
            if entry.origin == crate::agent_types::AgentEntryOrigin::LegacyPool
                || entry.config.runtime.as_imp().is_none()
            {
                return Ok(());
            }
            let order = catalog.extends_order(&entry.id)?;
            let missing_bundle = !require_bundle_dir
                && order.iter().any(|aid| {
                    let e = &catalog.agents[aid];
                    e.config.runtime.as_imp().and_then(|i| i.bundle.as_ref()).is_some_and(|b| {
                        crate::agent_bundle::resolve_bundle_path(
                            b,
                            e.base_dir.as_deref(),
                            e.confine_root.as_deref(),
                        )
                        .is_ok_and(|p| !p.is_dir())
                    })
                });
            if missing_bundle {
                for aid in &order {
                    let e = &catalog.agents[aid];
                    if let Some(imp) = e.config.runtime.as_imp() {
                        if let Some(v) = imp
                            .config
                            .get("swarm")
                            .and_then(|s| s.get("supervisor"))
                            .filter(|v| !v.is_null())
                        {
                            let lbl = format!(
                                "[agents.{aid}.config.swarm.supervisor] in {}",
                                path.display()
                            );
                            Self::from_config_value(v, &lbl)?.apply_to(out);
                        }
                    }
                    if let Some(ref v) = e.config.supervisor {
                        let lbl = format!("[agents.{aid}.supervisor] in {}", path.display());
                        Self::from_config_value(v, &lbl)?.apply_to(out);
                    }
                }
                return Ok(());
            }
            let resolved = catalog
                .resolve_agent(&entry.id, &crate::agent_bundle::BundleResolveOptions::default())?;
            Self::apply_supervisor_fields(
                &resolved.config,
                &format!("agents.{}.config", entry.id),
                path,
                out,
            )?;
            if let Some(ref v) = resolved.supervisor {
                let label = format!("[agents.{}.supervisor] in {}", entry.id, path.display());
                Self::from_config_value(v, &label)?.apply_to(out);
            }
            return Ok(());
        }
        let Some(entry) = root
            .get("roles")
            .and_then(Value::as_object)
            .and_then(|roles| impromptu_core::pkg::runtime::match_role_iter(roles.iter(), Some(r)))
        else {
            return Ok(());
        };
        Self::apply_supervisor_fields(entry, &format!("roles.{r}"), path, out)
    }

    fn apply_supervisor_fields(
        entry: &Value,
        prefix: &str,
        path: &std::path::Path,
        out: &mut SupervisorCapabilities,
    ) -> Result<(), String> {
        if let Some(v) =
            entry.get("swarm").and_then(|s| s.get("supervisor")).filter(|v| !v.is_null())
        {
            let label = format!("[{prefix}.swarm.supervisor] in {}", path.display());
            Self::from_config_value(v, &label)?.apply_to(out);
        }
        if let Some(v) = entry.get("supervisor").filter(|v| !v.is_null()) {
            let label = format!("[{prefix}.supervisor] in {}", path.display());
            Self::from_config_value(v, &label)?.apply_to(out);
        }
        Ok(())
    }

    fn load_top_level(root: &Value, path: &std::path::Path) -> Result<Option<Self>, String> {
        let Some(v) = root.get("swarm").and_then(|s| s.get("supervisor")).filter(|v| !v.is_null())
        else {
            return Ok(None);
        };
        let label = format!("[swarm.supervisor] in {}", path.display());
        Self::from_config_value(v, &label).map(Some)
    }

    /// Resolves effective supervisor capabilities for the running agent itself:
    /// legacy role default <- `[swarm.supervisor]` <- `[roles.<role>.swarm.supervisor]` <-
    /// `[roles.<role>.supervisor]`.
    pub fn resolve_for_role(
        config_path: Option<&std::path::Path>,
        role: Option<&str>,
    ) -> Result<SupervisorCapabilities, String> {
        let mut out = Self::legacy_defaults_for_role(role);
        let Some(p) = config_path.filter(|p| p.is_file()) else {
            return Ok(out);
        };
        let root = crate::local_io::load_config_json(p)?;
        if let Some(top) = Self::load_top_level(&root, p)? {
            top.apply_to(&mut out);
        }
        Self::apply_role_tables(&root, p, role, &mut out)?;
        Ok(out)
    }

    /// Resolves supervisor capabilities for a spawned child role without inheriting the parent's
    /// top-level `[swarm.supervisor]` table (preventing implicit `can_spawn` amplification).
    pub fn resolve_for_child_role(
        config_path: Option<&std::path::Path>,
        role: Option<&str>,
    ) -> Result<SupervisorCapabilities, String> {
        let mut out = Self::legacy_defaults_for_role(role);
        let Some(p) = config_path.filter(|p| p.is_file()) else {
            return Ok(out);
        };
        let root = crate::local_io::load_config_json(p)?;
        Self::apply_role_tables(&root, p, role, &mut out)?;
        Ok(out)
    }

    /// Same as [`Self::resolve_for_peer_role`], reusing an already-parsed config JSON `root`.
    pub fn resolve_for_peer_role_from_root(
        root: &Value,
        path: &std::path::Path,
        role: Option<&str>,
    ) -> Result<SupervisorCapabilities, String> {
        let mut out = Self::legacy_defaults_for_role(role);
        if let (Some(r), Some(top)) =
            (role.map(str::trim).filter(|s| !s.is_empty()), Self::load_top_level(root, path)?)
        {
            let expected = format!("supervisor:role:{}", r.to_ascii_lowercase());
            if top.control_handle.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(&expected)) {
                top.apply_to(&mut out);
            }
        }
        Self::apply_role_tables_inner(root, path, role, &mut out, false)?;
        Ok(out)
    }

    /// Resolves supervisor capabilities for a peer actor in a shared Store (e.g. UI routing),
    /// applying per-role tables plus a matching top-level `[swarm.supervisor].control_handle`
    /// (`supervisor:role:<role>`), without marking unrelated peer roles as supervisors.
    pub fn resolve_for_peer_role(
        config_path: Option<&std::path::Path>,
        role: Option<&str>,
    ) -> Result<SupervisorCapabilities, String> {
        let Some(p) = config_path.filter(|p| p.is_file()) else {
            return Ok(Self::legacy_defaults_for_role(role));
        };
        let root = crate::local_io::load_config_json(p)?;
        Self::resolve_for_peer_role_from_root(&root, p, role)
    }

    /// Returns the configured shared `[swarm.supervisor].control_handle`, defaulting to
    /// [`DEFAULT_SUPERVISOR_CONTROL_HANDLE`] when omitted or empty.
    pub fn default_control_handle_from_path(
        config_path: Option<&std::path::Path>,
    ) -> Result<String, String> {
        let Some(p) = config_path.filter(|p| p.is_file()) else {
            return Ok(DEFAULT_SUPERVISOR_CONTROL_HANDLE.to_string());
        };
        let root = crate::local_io::load_config_json(p)?;
        Ok(Self::load_top_level(&root, p)?
            .and_then(|c| c.control_handle)
            .filter(|h| !h.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_SUPERVISOR_CONTROL_HANDLE.to_string()))
    }
}

/// Runtime configuration for [`super::Spawn`].
pub type InprocChildAuthorizer =
    Arc<dyn Fn(&mut Context, &ChildSpec) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct SpawnConfig {
    pub self_principal: String,
    pub is_lead: bool,
    /// Explicit supervisor capabilities (from `[swarm.supervisor]`). When `None`, derived from
    /// the legacy `is_lead` flag so existing callers remain compatible until M0.2.
    pub supervisor: Option<SupervisorCapabilities>,
    pub persistent: bool,
    pub depth: u32,
    /// Fallback URI scheme used when a spawn call omits `target` (default `"inproc"`).
    pub default_scheme: String,
    /// Default [`InprocOptions`] applied to `inproc://` spawns unless overridden by `spec.inproc`
    /// or `inproc://<name>?<query>` parameters.
    pub inproc: InprocOptions,
    pub imp_binary: PathBuf,
    pub config_path: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub cwd: PathBuf,
    pub default_process_args: Vec<String>,
    pub default_env: BTreeMap<String, String>,
    /// Optional programmatic role -> allowed tool names map enforced when `strip_role_tools = true`
    /// (in addition to `[roles.<role>.tool_policy]` from `config_path`).
    pub role_tools: BTreeMap<String, Vec<String>>,
    pub allow_custom_cmd: bool,
    pub register_tools: bool,
    pub escalation: EscalationAction,
    pub stop_grace: Duration,
    pub reload_drain_timeout_secs: u64,
    pub parent_sink: Option<EventQueueRef>,
    pub shutdown: CancellationToken,
    /// Registered remote spawners dispatched strictly by [`RemoteTransport::schemes`].
    pub remotes: Vec<Arc<dyn RemoteTransport>>,
    pub extension: Option<Arc<dyn SpawnExtension>>,
    pub inproc_child_authorizer: Option<InprocChildAuthorizer>,
}

type EventQueueRef = impromptu_core::EventQueue;

impl SpawnConfig {
    /// Returns effective supervisor capabilities, preferring explicit [`Self::supervisor`]
    /// (`[swarm.supervisor]`) and falling back to the legacy `is_lead` flag.
    pub fn supervisor_capabilities(&self) -> SupervisorCapabilities {
        if let Some(ref sup) = self.supervisor {
            sup.clone()
        } else if self.is_lead {
            SupervisorCapabilities::legacy_lead()
        } else {
            SupervisorCapabilities::default()
        }
    }

    pub fn can_spawn(&self) -> bool {
        self.supervisor.as_ref().map_or(self.is_lead, |s| s.can_spawn)
    }

    pub fn control_handle(&self) -> Option<&str> {
        match self.supervisor.as_ref() {
            Some(s) => s.control_handle.as_deref(),
            None if self.is_lead => Some(DEFAULT_SUPERVISOR_CONTROL_HANDLE),
            None => None,
        }
    }
}

impl Default for SpawnConfig {
    fn default() -> Self {
        Self {
            self_principal: default_self_principal(),
            is_lead: false,
            supervisor: None,
            persistent: false,
            depth: 0,
            default_scheme: INPROC_SCHEME.into(),
            inproc: InprocOptions::default(),
            imp_binary: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("imp")),
            config_path: None,
            state_dir: None,
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            default_process_args: Vec::new(),
            default_env: BTreeMap::new(),
            role_tools: BTreeMap::new(),
            allow_custom_cmd: false,
            register_tools: true,
            escalation: EscalationAction::NotifyParent,
            stop_grace: Duration::from_millis(DEFAULT_STOP_GRACE_MS),
            reload_drain_timeout_secs: DEFAULT_RELOAD_DRAIN_TIMEOUT_SECS,
            parent_sink: None,
            shutdown: CancellationToken::new(),
            remotes: Vec::new(),
            extension: None,
            inproc_child_authorizer: None,
        }
    }
}
