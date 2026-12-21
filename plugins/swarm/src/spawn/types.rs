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
    async fn send(&self, principal: &str, handle: &RemoteHandle, event: Event)
        -> Result<(), String>;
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
    async fn before_spawn(
        &self,
        _parent: &str,
        _spec: &ChildSpec,
        _child_depth: u32,
        _is_reload: bool,
    ) -> Result<BeforeSpawnPatch, String> {
        Ok(BeforeSpawnPatch::default())
    }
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
    async fn before_external_register(
        &self,
        _parent: &str,
        _spec: &ChildSpec,
        _endpoint: &str,
        _is_reload: bool,
    ) -> Result<(), String> {
        Ok(())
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
    fn reload_candidates(&self, _parent: &str) -> Result<Vec<(String, Option<String>, bool)>, String> {
        Ok(Vec::new())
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
        }
    }
}

impl SpawnFileConfig {
    pub fn from_config_value(val: &serde_json::Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        let mut parsed: Self =
            serde_json::from_value(val.clone()).map_err(|e| format!("invalid spawn config: {e}"))?;
        parsed.default_scheme = validate_default_scheme(&parsed.default_scheme)
            .map_err(|e| format!("invalid spawn config: {e}"))?;
        Ok(parsed)
    }
}

/// Runtime configuration for [`super::Spawn`].
pub type InprocChildAuthorizer =
    Arc<dyn Fn(&mut Context, &ChildSpec) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct SpawnConfig {
    pub self_principal: String,
    pub is_lead: bool,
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

impl Default for SpawnConfig {
    fn default() -> Self {
        Self {
            self_principal: default_self_principal(),
            is_lead: false,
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
