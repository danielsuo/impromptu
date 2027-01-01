//! Built-in local shell execution ([`Shell`]), [`LoopBreaker`], security guards,
//! bounded spill formatting, and `impromptu-shell` non-native `core::rpc` plugin runtime.

pub mod backend;
pub mod contract;
pub mod dry_run;
mod guard;
mod local_io;
pub mod loop_breaker;
pub mod net_access;
mod net_hosts;
pub mod path_guard;
pub mod policy;
pub mod process_env;
pub mod process_extra;
pub mod remote;
pub mod runtime;
pub mod sandbox;
pub mod scope_policy;
pub mod shell_guard;
mod shell_output;
pub mod spill;

pub use {
    backend::*, contract::*, dry_run::*, policy::*, remote::*, runtime::*, sandbox::*,
    scope_policy::*, shell_guard::*, shell_output::*,
};
pub use loop_breaker::{
    LoopBreaker, LoopBreakerState, PendingCallInfo, LOOP_BREAKER_NAME, STATE_SHELL_LOOP_BREAKER,
};
pub use net_access::{
    extract_command_net_targets, format_network_blocked_hint, scrub_command_preview,
    CommandNetTargets, NetGrantDecision, NetGrantResolver, NetworkBlockedHintInput,
    SAFE_SHELL_NETWORK_BLOCKED_PREFIX,
};

use crate::local_io::{
    asset_allowed, canonical_root_check, discover_assets_from_paths, has_ext_ci,
    is_sensitive_env_var, run_command_pgid, scrub_std_child_env, try_load_config,
    CommandRunOutcome,
};
use crate::scope_policy::{
    apply_tightened_sandbox_hook, evaluate_scope_policy, tighten_sandbox_configs, ScopeEvalRequest,
};
use crate::spill::floor_char_boundary;
use impromptu_core::pkg::runtime::TRUSTED_TIMEOUT_SECS;
use impromptu_core::state::StoreBackend;
use impromptu_core::tool::{ContextToolExt, DoorClass, FuncToolExt, ToolAuthorizer};
use impromptu_core::{Context, Func, Input, Output};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};
use std::{
    future::Future,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio_util::sync::CancellationToken;

static BASH_ENV: OnceLock<PathBuf> = OnceLock::new();
pub fn init_bash_env(path: PathBuf) {
    let _ = BASH_ENV.set(path);
}

/// Budget for blocking `SafeShell` filesystem checks, kept strictly inside the default 5,000ms
/// `event/handle` RPC timeout so a stalled mount returns a fail-closed `Forbidden` error instead
/// of `-32003` (`rpc call timed out`).
pub(crate) const POLICY_CHECK_TIMEOUT: Duration = Duration::from_millis(4_000);
const MAX_INFLIGHT_POLICY_CHECKS: usize = 16;
/// Headroom reserved inside [`SHELL_TOOL_TIMEOUT_MS`] for pre-exec policy checks, PGID kill/reap,
/// and RPC serialization so OOP `run_shell_command` returns a recoverable timeout result.
const SHELL_RPC_TIMEOUT_HEADROOM_SECS: u64 = 15;
pub(crate) const MAX_OOP_COMMAND_TIMEOUT_SECS: u64 =
    (SHELL_TOOL_TIMEOUT_MS / 1_000).saturating_sub(SHELL_RPC_TIMEOUT_HEADROOM_SECS);

static SHELL_POLICY_PERMITS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();

/// Runs a blocking filesystem policy check on a detached OS thread bounded by `permits` and a
/// single wall-clock `timeout` covering both permit acquisition and execution, failing closed on
/// timeout, spawn failure, or panic.
async fn run_bounded_blocking<T, F>(
    label: &'static str,
    permits: &Arc<tokio::sync::Semaphore>,
    timeout: Duration,
    f: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let permit = match tokio::time::timeout_at(deadline, Arc::clone(permits).acquire_owned()).await
    {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) => {
            return Err(format!("{label}: policy-check limiter closed; refusing fail-closed"));
        }
        Err(_) => {
            return Err(format!(
                "{label}: policy-check queue saturated after {}ms (filesystem may be unresponsive); refusing fail-closed",
                timeout.as_millis()
            ));
        }
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name(format!("imp-{label}"))
        .spawn(move || {
            let _permit = permit;
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = tx.send(res);
        })
        .map_err(|e| {
            format!("{label}: failed to spawn policy-check thread ({e}); refusing fail-closed")
        })?;
    match tokio::time::timeout_at(deadline, rx).await {
        Ok(Ok(Ok(val))) => Ok(val),
        Ok(Ok(Err(_))) => Err(format!("{label}: policy check panicked; refusing fail-closed")),
        Ok(Err(_)) => {
            Err(format!("{label}: policy check exited without result; refusing fail-closed"))
        }
        Err(_) => Err(format!(
            "{label}: policy check exceeded {}ms budget (filesystem may be unresponsive); refusing fail-closed",
            timeout.as_millis()
        )),
    }
}

pub(crate) async fn run_shell_policy_check<T, F>(timeout: Duration, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let permits = SHELL_POLICY_PERMITS
        .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_INFLIGHT_POLICY_CHECKS)));
    run_bounded_blocking("safe-shell", permits, timeout, f).await
}

#[derive(Clone)]
pub struct Shell {
    pub root_dir: Option<PathBuf>,
    pub has_bg: Arc<AtomicBool>,
    pub env_passthrough: Vec<String>,
    pub protected_pids: Vec<u32>,
    pub spill_dir: Option<PathBuf>,
    pub workspace_jail: bool,
    pub sandbox: SandboxConfig,
    pub shell_sandbox: Option<Arc<dyn ShellSandbox>>,
    pub sandbox_profile: Option<SandboxProfile>,
    sandbox_profile_error: Option<String>,
    pub backend: Option<Arc<dyn BashOperations>>,
    pub net_grants: NetGrantResolver,
    pub scope_policy: ShellScopePolicyResolver,
}

impl Default for Shell {
    fn default() -> Self {
        Self {
            root_dir: None,
            has_bg: Arc::new(AtomicBool::new(false)),
            env_passthrough: Vec::new(),
            protected_pids: Vec::new(),
            spill_dir: None,
            workspace_jail: false,
            sandbox: SandboxConfig::unconfined(),
            shell_sandbox: None,
            sandbox_profile: None,
            sandbox_profile_error: None,
            backend: None,
            net_grants: NetGrantResolver::default(),
            scope_policy: ShellScopePolicyResolver::default(),
        }
    }
}

impl std::fmt::Debug for Shell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shell")
            .field("root_dir", &self.root_dir)
            .field("has_bg", &self.has_bg)
            .field("env_passthrough", &self.env_passthrough)
            .field("protected_pids", &self.protected_pids)
            .field("spill_dir", &self.spill_dir)
            .field("workspace_jail", &self.workspace_jail)
            .field("sandbox", &self.sandbox)
            .field("sandbox_profile", &self.sandbox_profile)
            .field("sandbox_profile_error", &self.sandbox_profile_error)
            .field("custom_backend", &self.backend.is_some())
            .field("scope_policy", &self.scope_policy)
            .finish()
    }
}

impl Shell {
    pub fn in_dir(root: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: Some(root.into()),
            ..Default::default()
        }
    }
    pub fn with_spill_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.spill_dir = Some(dir.into());
        self
    }
    pub fn with_workspace_jail(mut self, jail: bool) -> Self {
        self.workspace_jail = jail;
        self
    }
    pub fn with_sandbox(mut self, sandbox: SandboxConfig) -> Self {
        self.sandbox = sandbox;
        self
    }
    pub fn with_shell_sandbox(mut self, hook: Arc<dyn ShellSandbox>) -> Self {
        self.shell_sandbox = Some(hook);
        self
    }
    /// Sets a kernel-enforced OS [`SandboxProfile`] (`ReadOnly`, `WriteScoped`,
    /// or `Unsandboxed`) applied to shell commands via
    /// `impromptu_permissions::sandbox::wrap_shell_command`.
    pub fn with_sandbox_profile(mut self, profile: SandboxProfile) -> Self {
        self.sandbox_profile = Some(profile);
        self.sandbox_profile_error = None;
        self
    }
    pub fn with_backend(mut self, backend: Arc<dyn BashOperations>) -> Self {
        self.backend = Some(backend);
        self
    }
    pub fn with_net_authorizer(mut self, authorizer: Arc<dyn ToolAuthorizer>) -> Self {
        self.net_grants = NetGrantResolver::with_authorizer(authorizer);
        self
    }
    pub fn with_net_grant_resolver(mut self, resolver: NetGrantResolver) -> Self {
        self.net_grants = resolver;
        self
    }
    /// Attaches a [`StoreBackend`] used to load `policy:scope:<scope_id>:shell` before execution
    /// (preserving any configured `scope_id`, which defaults to [`DEFAULT_SCOPE_ID`]).
    pub fn with_store(mut self, store: impl Into<Arc<dyn StoreBackend>>) -> Self {
        self.scope_policy = self.scope_policy.set_store(store);
        self
    }
    /// Sets the fallback active `scope_id` for `policy:scope:<scope_id>:shell` lookups when
    /// `ctx.trusted()["scope_id"]` is absent.
    pub fn with_scope_id(mut self, scope_id: impl Into<String>) -> Self {
        self.scope_policy = self.scope_policy.with_scope_id(scope_id);
        self
    }
    /// Replaces the [`ShellScopePolicyResolver`] used at the shell execution boundary.
    pub fn with_scope_policy_resolver(mut self, resolver: ShellScopePolicyResolver) -> Self {
        self.scope_policy = resolver;
        self
    }
    fn would_refuse_host(&self, command: &str) -> DryRunRefusal {
        would_refuse_shell_command(
            command,
            self.root_dir.as_deref(),
            &self.protected_pids,
            self.spill_dir.as_deref(),
            self.workspace_jail,
            &self.sandbox,
        )
    }
    fn scope_dry_run_request(
        &self,
        store: Arc<dyn StoreBackend>,
        scope_id: String,
        command: &str,
    ) -> ScopeEvalRequest {
        let cfg = self.exec_cfg_with_policy(None, None);
        let jail_root = self
            .workspace_jail
            .then_some(self.root_dir.as_deref())
            .flatten();
        cfg.scope_eval_request(
            store,
            scope_id,
            command.to_string(),
            ScopeExecContext {
                active_policy: None,
                sandbox: &self.sandbox,
                ws_cwd: None,
                effective_jail_root: jail_root,
                cwd: jail_root,
            },
        )
    }
    pub fn would_refuse(&self, command: &str) -> DryRunRefusal {
        let mut refusal = self.would_refuse_host(command);
        if self.scope_policy.is_configured() {
            match self.scope_policy.resolve_target(None, None) {
                Ok(Some((store, scope_id))) => {
                    let req = self.scope_dry_run_request(store, scope_id, command);
                    merge_scope_eval_into_refusal(
                        &mut refusal,
                        evaluate_scope_policy(&req).map_err(String::from),
                    );
                }
                Ok(None) => {}
                Err(e) => merge_scope_eval_into_refusal(&mut refusal, Err(e.to_string())),
            }
        }
        refusal
    }
    pub async fn would_refuse_async(&self, command: &str) -> DryRunRefusal {
        let mut refusal = self.would_refuse_host(command);
        if self.scope_policy.is_configured() {
            match self.scope_policy.resolve_target(None, None) {
                Ok(Some((store, scope_id))) => {
                    let req = self.scope_dry_run_request(store, scope_id, command);
                    let res = run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || {
                        evaluate_scope_policy(&req).map_err(String::from)
                    })
                    .await
                    .and_then(|inner| inner);
                    merge_scope_eval_into_refusal(&mut refusal, res);
                }
                Ok(None) => {}
                Err(e) => merge_scope_eval_into_refusal(&mut refusal, Err(e.to_string())),
            }
        }
        if let Some(backend) = &self.backend {
            let extra = backend.would_refuse(command).await;
            refusal.merge_from(extra);
        }
        refusal
    }
    pub fn has_bg(&self) -> bool {
        self.has_bg.load(Ordering::Acquire)
    }
    pub fn with_env_passthrough<I: IntoIterator<Item = S>, S: Into<String>>(
        mut self,
        vars: I,
    ) -> Self {
        self.env_passthrough
            .extend(vars.into_iter().map(Into::into));
        self
    }
    pub fn with_protected_pids<I: IntoIterator<Item = u32>>(mut self, pids: I) -> Self {
        self.protected_pids.extend(pids);
        self
    }

    pub fn to_env(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Some(root) = &self.root_dir {
            out.push(("IMP_SHELL_ROOT".into(), root.display().to_string()));
        }
        if !self.env_passthrough.is_empty() {
            out.push((
                "IMP_SHELL_ENV_PASSTHROUGH".into(),
                json!(self.env_passthrough).to_string(),
            ));
        }
        if !self.protected_pids.is_empty() {
            out.push((
                "IMP_SHELL_PROTECTED_PIDS".into(),
                json!(self.protected_pids).to_string(),
            ));
        }
        if let Some(dir) = &self.spill_dir {
            out.push(("IMP_SHELL_SPILL_DIR".into(), dir.display().to_string()));
        }
        if self.workspace_jail {
            out.push(("IMP_SHELL_WORKSPACE_JAIL".into(), "1".into()));
        }
        if !self.sandbox.is_empty() {
            if let Ok(raw) = serde_json::to_string(&self.sandbox) {
                out.push(("IMP_SHELL_SANDBOX_JSON".into(), raw));
            }
        }
        if let Some(profile) = &self.sandbox_profile {
            let raw = serde_json::to_string(profile)
                .unwrap_or_else(|_| "invalid-non-utf8-sandbox-profile".into());
            out.push(("IMP_SHELL_OS_SANDBOX_JSON".into(), raw));
        } else if self.sandbox_profile_error.is_some() {
            out.push((
                "IMP_SHELL_OS_SANDBOX_JSON".into(),
                "invalid-sandbox-profile".into(),
            ));
        }
        out
    }

    pub fn from_env() -> Self {
        Self::from_env_map(&std::collections::BTreeMap::new())
    }

    pub fn from_env_map(env: &std::collections::BTreeMap<String, String>) -> Self {
        use crate::local_io::env_or_process;
        let mut cfg = Self::default();
        if let Some(r) = env_or_process(env, "IMP_SHELL_ROOT") {
            let t = r.trim();
            if !t.is_empty() {
                cfg.root_dir = Some(PathBuf::from(t));
            }
        }
        if let Some(raw) = env_or_process(env, "IMP_SHELL_ENV_PASSTHROUGH") {
            cfg.env_passthrough = impromptu_core::parse_env_string_list(&raw);
        }
        if let Some(raw) = env_or_process(env, "IMP_SHELL_PROTECTED_PIDS") {
            if let Ok(pids) = serde_json::from_str::<Vec<u32>>(raw.trim()) {
                cfg.protected_pids = pids;
            }
        }
        if let Some(d) = env_or_process(env, "IMP_SHELL_SPILL_DIR") {
            let t = d.trim();
            if !t.is_empty() {
                cfg.spill_dir = Some(PathBuf::from(t));
            }
        }
        if let Some(v) = env_or_process(env, "IMP_SHELL_WORKSPACE_JAIL") {
            cfg.workspace_jail = matches!(v.trim(), "1" | "true" | "TRUE");
        }
        if let Some(raw) = env_or_process(env, "IMP_SHELL_SANDBOX_JSON") {
            if let Ok(sb) = serde_json::from_str::<SandboxConfig>(raw.trim()) {
                cfg.sandbox = sb;
            }
        }
        if let Some(raw) = env_or_process(env, "IMP_SHELL_OS_SANDBOX_JSON") {
            let t = raw.trim();
            if !t.is_empty() {
                match serde_json::from_str::<SandboxProfile>(t) {
                    Ok(profile) => cfg.sandbox_profile = Some(profile),
                    Err(err) => {
                        cfg.sandbox_profile_error =
                            Some(format!("invalid IMP_SHELL_OS_SANDBOX_JSON: {err}"));
                    }
                }
            }
        }
        cfg
    }

    pub fn tools(&self) -> Vec<Func> {
        self.tools_with_policy(None, None)
    }

    pub(crate) fn exec_cfg_with_policy(
        &self,
        policy: Option<SafeShell>,
        max_timeout_secs: Option<u64>,
    ) -> ShellExecCfg {
        let sandbox_hook = self
            .shell_sandbox
            .clone()
            .or_else(|| policy.as_ref().and_then(SafeShell::shell_sandbox));
        ShellExecCfg {
            root: self.root_dir.clone(),
            env_passthrough: self.env_passthrough.clone(),
            spill_dir: self.spill_dir.clone(),
            host_workspace_jail: self.workspace_jail,
            host_sandbox: (!self.sandbox.is_empty()).then(|| self.sandbox.clone()),
            sandbox_hook,
            sandbox_profile: self.sandbox_profile.clone(),
            sandbox_profile_error: self.sandbox_profile_error.clone(),
            attached_policy: policy,
            backend: self.backend.clone(),
            max_timeout_secs,
            net_grants: self.net_grants.clone(),
            scope_policy: self.scope_policy.clone(),
        }
    }

    pub(crate) fn tools_with_policy(
        &self,
        policy: Option<SafeShell>,
        max_timeout_secs: Option<u64>,
    ) -> Vec<Func> {
        let cfg = self.exec_cfg_with_policy(policy, max_timeout_secs);
        let sh = bash_tool_in(cfg.clone());
        let dry = dry_run_tool_in(cfg);
        vec![sh, dry]
    }

    pub fn register(&self, ctx: &mut Context) {
        use impromptu_core::{EntityScope, PluginContractMeta};
        use impromptu_core::contracts::ContextContractExt;
        ctx.declare_plugin_contract(
            PluginContractMeta::new(contract::PLUGIN_NAME, EntityScope::Agent)
                .kind(impromptu_core::contracts::PluginGroupKind::Capability)
                .binary("impromptu-shell"),
        );
        for f in self.tools() {
            ctx.funcs
                .retain(|existing| !existing.is_tool() || existing.name != f.name);
            ctx.tool(f);
        }
    }
}

impl impromptu_core::Plugin for Shell {
    fn name(&self) -> &str {
        contract::PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        Shell::register(self, ctx);
        Ok(())
    }
}

pub(crate) async fn pump_lines<R: AsyncRead + Unpin>(
    reader: R,
    stop: impl Future<Output = ()>,
    mut on_line: impl FnMut(&str) -> bool,
) {
    tokio::pin!(stop);
    let mut lines = BufReader::new(reader).lines();
    while let Some(Ok(Some(l))) =
        tokio::select! { _ = &mut stop => None, r = lines.next_line() => Some(r) }
    {
        let t = l.trim();
        if !t.is_empty() && !on_line(t) {
            break;
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct ToolsSection {
    paths: Vec<String>,
    tools: Vec<ToolConfig>,
    sources: Vec<SourceSpec>,
    env_passthrough: Vec<String>,
    workspace_jail: bool,
    sandbox: Option<SandboxConfig>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum ToolsSlot {
    List(Vec<ToolConfig>),
    Section(ToolsSection),
}
#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct ToolsCfg {
    tools: Option<ToolsSlot>,
    sources: Vec<SourceSpec>,
    env_passthrough: Vec<String>,
    workspace_jail: bool,
    sandbox: Option<SandboxConfig>,
}
pub(crate) struct LoadedToolsCfg {
    pub(crate) inline_tools: Vec<ToolConfig>,
    pub(crate) dropin_paths: Vec<String>,
    pub(crate) sources: Vec<SourceSpec>,
    pub(crate) env_passthrough: Vec<String>,
    pub(crate) workspace_jail: bool,
    pub(crate) sandbox: Option<SandboxConfig>,
}
impl ToolsCfg {
    pub(crate) fn into_parts(self) -> LoadedToolsCfg {
        let (mut sources, mut pass, mut jail, mut sandbox) = (
            self.sources,
            self.env_passthrough,
            self.workspace_jail,
            self.sandbox,
        );
        let (inline_tools, dropin_paths) = match self.tools {
            Some(ToolsSlot::List(list)) => (list, Vec::new()),
            Some(ToolsSlot::Section(sec)) => {
                sources.extend(sec.sources);
                pass.extend(sec.env_passthrough);
                jail |= sec.workspace_jail;
                if sandbox.is_none() {
                    sandbox = sec.sandbox;
                }
                (sec.tools, sec.paths)
            }
            None => (Vec::new(), Vec::new()),
        };
        LoadedToolsCfg {
            inline_tools,
            dropin_paths,
            sources,
            env_passthrough: pass,
            workspace_jail: jail,
            sandbox,
        }
    }
}
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ToolConfig {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) cmd: String,
    pub(crate) parameters: Option<Value>,
    pub(crate) timeout_secs: Option<u64>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum DropInToolSlot {
    One(ToolConfig),
    Many(Vec<ToolConfig>),
}
fn is_tool_asset_file(p: &Path) -> bool {
    has_ext_ci(p, &["json", "jsonc", "toml"])
}
pub(crate) fn load_dropin_tools(
    paths: &[String],
    cfg_dir: Option<&Path>,
) -> Result<Vec<ToolConfig>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let discovered = discover_assets_from_paths(
        paths,
        cfg_dir,
        "tools",
        &canonical_root_check,
        &is_tool_asset_file,
    )?;
    let mut out = Vec::new();
    for asset in discovered {
        canonical_root_check(&asset.path, &asset.root)?;
        let val: Value = try_load_config(&asset.path)?;
        if val
            .as_object()
            .is_some_and(|o| o.contains_key("sources") || o.contains_key("stream"))
        {
            return Err(format!(
                "drop-in tool file '{}' may only define declarative ToolConfig entries, not background sources",
                asset.path.display()
            ));
        }
        let slot: DropInToolSlot = serde_json::from_value(val)
            .map_err(|e| format!("invalid ToolConfig in {}: {e}", asset.path.display()))?;
        let entries = match slot {
            DropInToolSlot::One(tc) => vec![tc],
            DropInToolSlot::Many(list) => list,
        };
        for tc in entries {
            if tc.name.trim().is_empty() || tc.cmd.trim().is_empty() {
                return Err(format!(
                    "invalid ToolConfig in {}: 'name' and 'cmd' must not be empty",
                    asset.path.display()
                ));
            }
            if asset_allowed(&asset.include_only, &asset.exclude, &tc.name, &asset.path) {
                out.push(tc);
            }
        }
    }
    Ok(out)
}
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct SourceSpec {
    pub(crate) name: Option<String>,
    pub(crate) stream: Option<String>,
    pub(crate) kind: String,
}

#[derive(Clone, Default)]
pub(crate) struct ShellExecCfg {
    root: Option<PathBuf>,
    env_passthrough: Vec<String>,
    spill_dir: Option<PathBuf>,
    host_workspace_jail: bool,
    host_sandbox: Option<SandboxConfig>,
    sandbox_hook: Option<Arc<dyn ShellSandbox>>,
    sandbox_profile: Option<SandboxProfile>,
    sandbox_profile_error: Option<String>,
    attached_policy: Option<SafeShell>,
    backend: Option<Arc<dyn BashOperations>>,
    max_timeout_secs: Option<u64>,
    net_grants: NetGrantResolver,
    scope_policy: ShellScopePolicyResolver,
}

pub(crate) struct ScopeExecContext<'a> {
    pub(crate) active_policy: Option<&'a SafeShell>,
    pub(crate) sandbox: &'a SandboxConfig,
    pub(crate) ws_cwd: Option<&'a Path>,
    pub(crate) effective_jail_root: Option<&'a Path>,
    pub(crate) cwd: Option<&'a Path>,
}

impl ShellExecCfg {
    pub(crate) fn scope_eval_request(
        &self,
        store: Arc<dyn StoreBackend>,
        scope_id: String,
        command: String,
        ctx: ScopeExecContext<'_>,
    ) -> ScopeEvalRequest {
        // Precedence contract: when a `SafeShell` is active, it is the authoritative host policy
        // (so `ShellRuntime::apply_reload` can override `shell_base`'s jail/sandbox via the
        // `safe_shell` group config; in-proc callers should derive it with `SafeShell::from_shell`
        // to carry `Shell` settings forward). Without `SafeShell`, `Shell`'s own `workspace_jail`
        // and `sandbox` act as the fallback host ceiling.
        let (workspace_jail, jail_root) = match ctx.active_policy {
            Some(pol) => (
                pol.workspace_jail,
                ctx.effective_jail_root.map(Path::to_path_buf),
            ),
            None => (
                self.host_workspace_jail,
                self.host_workspace_jail
                    .then(|| ctx.ws_cwd.or(self.root.as_deref()).map(Path::to_path_buf))
                    .flatten(),
            ),
        };
        let sandbox = match (ctx.active_policy, &self.host_sandbox) {
            (None, Some(hs)) => tighten_sandbox_configs(ctx.sandbox, hs),
            _ => ctx.sandbox.clone(),
        };
        ScopeEvalRequest {
            store,
            scope_id,
            command,
            ceiling: ShellHostCeiling {
                safe_shell: ctx.active_policy.cloned(),
                sandbox,
                workspace_jail,
                jail_root,
                spill_dir: self.spill_dir.clone(),
                max_timeout_secs: self.max_timeout_secs,
                max_output_bytes: MAX_TOOL_OUTPUT_BYTES,
            },
            cwd: ctx.cwd.map(Path::to_path_buf),
            fallback_root: self.root.clone(),
            backend: self.backend.clone(),
        }
    }
}

pub(crate) fn resolve_effective_jail_root(
    active_policy: Option<&SafeShell>,
    ws_cwd: Option<&Path>,
    shell_root: Option<&Path>,
) -> Option<PathBuf> {
    ws_cwd
        .filter(|_| active_policy.is_some_and(|p| p.workspace_jail))
        .or_else(|| active_policy.and_then(SafeShell::check_root_cwd))
        .or_else(|| {
            active_policy
                .is_some_and(|p| p.workspace_jail)
                .then_some(shell_root)
                .flatten()
        })
        .map(Path::to_path_buf)
}

fn merge_scope_eval_into_refusal(
    refusal: &mut DryRunRefusal,
    res: Result<Option<crate::scope_policy::ApprovedScopeExec>, String>,
) {
    match res {
        Ok(None) => {}
        Ok(Some(_)) => {
            if !refusal.checks.iter().any(|c| c == "scope_policy") {
                refusal.checks.push("scope_policy".into());
            }
        }
        Err(err) => {
            if !refusal.checks.iter().any(|c| c == "scope_policy") {
                refusal.checks.push("scope_policy".into());
            }
            refusal.refused = true;
            refusal.reasons.push(err);
        }
    }
}

#[derive(Clone, Copy)]
struct CmdSpawnCtx<'a> {
    cwd: Option<&'a Path>,
    env: &'a BTreeMap<String, String>,
    sandbox_profile: Option<&'a SandboxProfile>,
    sandbox_backend: Option<&'a SandboxBackend>,
}

async fn resolve_os_sandbox_profile(
    exec_cfg: &ShellExecCfg,
    inp: &Input,
    cwd: Option<&Path>,
) -> Result<Option<SandboxProfile>, String> {
    if let Some(ref err) = exec_cfg.sandbox_profile_error {
        return Err(crate::sandbox::format_os_sandbox_error(
            SandboxError::InvalidArgument {
                reason: err.clone(),
            },
        ));
    }
    let ctx_profile = inp
        .ctx()
        .and_then(|c| c.extensions.get::<SandboxProfile>().map(|p| (*p).clone()));
    let host_profile = exec_cfg.sandbox_profile.clone();
    match (&host_profile, &ctx_profile) {
        (None, None) => Ok(None),
        (Some(p), None) | (None, Some(p)) => Ok(Some(p.clone())),
        (Some(SandboxProfile::Unsandboxed), Some(p))
        | (Some(p), Some(SandboxProfile::Unsandboxed)) => Ok(Some(p.clone())),
        (Some(_), Some(_)) => {
            let base = cwd
                .map(Path::to_path_buf)
                .or_else(|| exec_cfg.root.clone())
                .map_or_else(std::env::current_dir, Ok)
                .map_err(|e| {
                    crate::sandbox::format_os_sandbox_error(SandboxError::SetupFailed {
                        reason: format!("cannot resolve working directory: {e}"),
                    })
                })?;
            run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || {
                crate::sandbox::tighten_os_sandbox_profiles(
                    host_profile.as_ref(),
                    ctx_profile.as_ref(),
                    &base,
                )
                .map_err(crate::sandbox::format_os_sandbox_error)
            })
            .await?
        }
    }
}

/// Rebinds `SafeShell::root_dir` ONLY for a `Spawn`-provisioned `workspace_cwd` (never for an
/// arbitrary caller `spawn_cwd`, which must remain contained within the parent jail).
pub(crate) fn safe_shell_for_workspace(pol: &SafeShell, ws_cwd: Option<&Path>) -> SafeShell {
    let mut next = pol.clone();
    if let Some(wd) = ws_cwd {
        next.root_dir = Some(wd.to_path_buf());
    }
    next
}

fn ctx_trusted_str(inp: &Input, key: &str) -> Option<String> {
    inp.ctx().and_then(|c| {
        c.trusted()
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

pub(crate) fn ctx_trusted_path(inp: &Input, key: &str) -> Option<PathBuf> {
    ctx_trusted_str(inp, key).map(PathBuf::from)
}

fn ctx_spawn_env(inp: &Input) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(ctx) = inp.ctx() else {
        return out;
    };
    let trusted = ctx.trusted();
    let Some(obj) = trusted.get("spawn_env").and_then(Value::as_object) else {
        return out;
    };
    for (k, v) in obj {
        let Some(s) = v.as_str() else { continue };
        if k.is_empty()
            || k.contains('=')
            || k.contains('\0')
            || s.contains('\0')
            || k.eq_ignore_ascii_case("IMP_STORE_ADMIN_TOKEN")
            || k.eq_ignore_ascii_case("IMP_STORE_AUTH_TOKEN")
            || k.eq_ignore_ascii_case("IMP_STORE_SCOPE_TOKEN")
            || is_sensitive_env_var(k)
        {
            continue;
        }
        out.insert(k.clone(), s.to_string());
    }
    out
}

pub(crate) async fn run_exec_request(
    req: &BashExecRequest,
    sandbox_hook: Option<&dyn ShellSandbox>,
    sandbox_backend: Option<&SandboxBackend>,
) -> Result<(i32, String, String), String> {
    let empty = BTreeMap::new();
    run_exec_request_with_env(req, sandbox_hook, &empty, sandbox_backend).await
}

async fn prepare_wrapped_with_os_sandbox(
    command: &str,
    sandbox: &SandboxConfig,
    sandbox_hook: Option<&dyn ShellSandbox>,
    sandbox_profile: Option<&SandboxProfile>,
    sandbox_backend: Option<&SandboxBackend>,
) -> Result<((String, Vec<String>, Vec<String>), Option<SandboxProfile>), String> {
    let Some(profile) = sandbox_profile.filter(|p| p.is_restricted()) else {
        let wrapped = match sandbox_hook {
            Some(hook) => hook.wrap("bash", &["-c", command])?,
            None => wrap_command_in_sandbox_auto("bash", &["-c", command], sandbox)?,
        };
        return Ok((wrapped, sandbox_profile.cloned()));
    };
    let foldable_cfg = match sandbox_hook {
        None => Some(sandbox.clone()),
        Some(hook) => hook.sandbox_config(),
    };
    if let Some(cfg) = foldable_cfg {
        let prof = profile.clone();
        let backend = sandbox_backend.cloned();
        let (folded_cfg, folded_prof) = if cfg.network_namespace {
            run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || {
                crate::sandbox::fold_network_namespace_into_os_profile(
                    &cfg,
                    &prof,
                    backend.as_ref(),
                )
                .map_err(crate::sandbox::format_os_sandbox_error)
            })
            .await??
        } else {
            (cfg, prof)
        };
        let wrapped = wrap_command_in_sandbox_auto("bash", &["-c", command], &folded_cfg)?;
        Ok((wrapped, Some(folded_prof)))
    } else if let Some(hook) = sandbox_hook {
        let wrapped = hook.wrap("bash", &["-c", command])?;
        Ok((wrapped, Some(profile.clone())))
    } else {
        let wrapped = wrap_command_in_sandbox_auto("bash", &["-c", command], sandbox)?;
        Ok((wrapped, Some(profile.clone())))
    }
}

async fn run_exec_request_with_env(
    req: &BashExecRequest,
    sandbox_hook: Option<&dyn ShellSandbox>,
    extra_env: &BTreeMap<String, String>,
    sandbox_backend: Option<&SandboxBackend>,
) -> Result<(i32, String, String), String> {
    let (wrapped, eff_profile) = prepare_wrapped_with_os_sandbox(
        &req.command,
        &req.sandbox,
        sandbox_hook,
        req.sandbox_profile.as_ref(),
        sandbox_backend,
    )
    .await?;
    run_wrapped(
        wrapped,
        None,
        req.timeout_secs,
        req.cancel.as_ref(),
        Some(&req.env_passthrough),
        CmdSpawnCtx {
            cwd: req.cwd.as_deref(),
            env: extra_env,
            sandbox_profile: eff_profile.as_ref(),
            sandbox_backend,
        },
    )
    .await
}

async fn run_cmd(
    c: &str,
    in_: Option<&[u8]>,
    s: u64,
    cancel: Option<&CancellationToken>,
    scrub_passthrough: Option<&[String]>,
    sandbox: &SandboxConfig,
    spawn_ctx: CmdSpawnCtx<'_>,
) -> Result<(i32, String, String), String> {
    let (wrapped, eff_profile) = prepare_wrapped_with_os_sandbox(
        c,
        sandbox,
        None,
        spawn_ctx.sandbox_profile,
        spawn_ctx.sandbox_backend,
    )
    .await?;
    run_wrapped(
        wrapped,
        in_,
        s,
        cancel,
        scrub_passthrough,
        CmdSpawnCtx {
            sandbox_profile: eff_profile.as_ref(),
            ..spawn_ctx
        },
    )
    .await
}

async fn run_wrapped(
    (prog, argv, diags): (String, Vec<String>, Vec<String>),
    in_: Option<&[u8]>,
    s: u64,
    cancel: Option<&CancellationToken>,
    scrub_passthrough: Option<&[String]>,
    spawn_ctx: CmdSpawnCtx<'_>,
) -> Result<(i32, String, String), String> {
    let mut pc = if let Some(profile) = spawn_ctx
        .sandbox_profile
        .filter(|p| p.is_restricted())
    {
        let prof = profile.clone();
        let backend = spawn_ctx.sandbox_backend.cloned();
        let cwd_opt = spawn_ctx.cwd.map(Path::to_path_buf);
        run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || {
            let cwd = cwd_opt
                .map_or_else(std::env::current_dir, Ok)
                .map_err(|e| SandboxError::SetupFailed {
                    reason: format!("cannot resolve working directory: {e}"),
                })?;
            crate::sandbox::build_os_sandboxed_command(&prof, backend.as_ref(), &prog, &argv, &cwd)
        })
        .await?
        .map_err(crate::sandbox::format_os_sandbox_error)?
    } else {
        let mut cmd = Command::new(&prog);
        cmd.args(&argv);
        if let Some(dir) = spawn_ctx.cwd {
            cmd.current_dir(dir);
        }
        cmd
    };
    if let Some(passthrough) = scrub_passthrough {
        scrub_std_child_env(&mut pc, passthrough);
    } else {
        pc.env_remove("IMP_STORE_ADMIN_TOKEN");
        pc.env_remove("IMP_STORE_AUTH_TOKEN");
        pc.env_remove("IMP_STORE_SCOPE_TOKEN");
    }
    if std::env::var_os("BASH_ENV").is_none_or(|v| v.is_empty()) {
        if let Some(rc) = BASH_ENV.get().filter(|p| p.exists()) {
            pc.env("BASH_ENV", rc);
        }
    }
    if let Some(h) = std::env::var_os("HOME").map(PathBuf::from) {
        let cur = std::env::var_os("PATH").unwrap_or_default();
        let mut ps: Vec<_> = [".local/bin", ".cargo/bin"]
            .iter()
            .map(|d| h.join(d))
            .filter(|d| d.is_dir())
            .collect();
        let rest: Vec<_> = std::env::split_paths(&cur)
            .filter(|d| !ps.contains(d))
            .collect();
        ps.extend(rest);
        if let Ok(j) = std::env::join_paths(ps) {
            pc.env("PATH", j);
        }
    }
    for (k, v) in spawn_ctx.env {
        pc.env(k, v);
    }
    let s = s.max(1);
    match run_command_pgid(pc, in_, Duration::from_secs(s), cancel)
        .await
        .map_err(|e| e.to_string())?
    {
        CommandRunOutcome::Exited {
            code,
            stdout,
            stderr,
        } => {
            let mut se = String::from_utf8_lossy(&stderr).into_owned();
            if !diags.is_empty() {
                let mut prefix = String::new();
                for d in &diags {
                    if d.starts_with(crate::sandbox::RING3B_NETNS_DIAG_PREFIX) {
                        crate::sandbox::warn_ring3b_fallback_once(d);
                    } else {
                        prefix.push_str(&format!("[sandbox] {d}\n"));
                    }
                }
                if !prefix.is_empty() {
                    se = format!("{prefix}{se}");
                }
            }
            Ok((code, String::from_utf8_lossy(&stdout).into_owned(), se))
        }
        CommandRunOutcome::TimedOut => {
            Ok((124, String::new(), format!("Command timed out after {s}s.")))
        }
        CommandRunOutcome::Cancelled => Ok((130, String::new(), "Command cancelled.".into())),
    }
}

async fn sh_text(
    c: &str,
    in_: Option<&[u8]>,
    s: u64,
    cancel: Option<&CancellationToken>,
    scrub_passthrough: Option<&[String]>,
    sandbox: &SandboxConfig,
    spawn_ctx: CmdSpawnCtx<'_>,
) -> Result<String, String> {
    let (code, so, se) = run_cmd(c, in_, s, cancel, scrub_passthrough, sandbox, spawn_ctx).await?;
    (code == 0)
        .then_some(so)
        .ok_or_else(|| format!("exited {code}: {}", se.trim()))
}

static DEFAULT_TIMEOUT_OVERRIDE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(crate) fn init_default_timeout_secs(secs: u64) {
    if secs > 0 {
        DEFAULT_TIMEOUT_OVERRIDE.store(secs, Ordering::Release);
    }
}

pub(crate) fn ctx_timeout(inp: &Input) -> u64 {
    let override_secs = DEFAULT_TIMEOUT_OVERRIDE.load(Ordering::Acquire);
    inp.ctx()
        .and_then(|c| {
            c.trusted()
                .get(TRUSTED_TIMEOUT_SECS)
                .and_then(Value::as_u64)
                .filter(|&n| n > 0)
        })
        .or((override_secs > 0).then_some(override_secs))
        .or_else(|| {
            std::env::var("IMP_SHELL_TIMEOUT_SECS")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .filter(|&n| n > 0)
        })
        .unwrap_or(DEFAULT_COMMAND_TIMEOUT_SECS)
}

async fn run_bash(a: BashArgs, inp: Input, exec_cfg: ShellExecCfg) -> Result<Output, String> {
    if a.command.trim().is_empty() {
        return Err("command must not be empty".into());
    }
    if a.timeout_seconds == Some(0) {
        return Err("timeout_seconds must be >= 1".into());
    }
    let ws_cwd = ctx_trusted_path(&inp, "workspace_cwd");
    let attached_policy = exec_cfg
        .attached_policy
        .as_ref()
        .map(|p| safe_shell_for_workspace(p, ws_cwd.as_deref()));
    // In OOP mode, `attached_policy` is `Some` iff `safe_shell.enabled == true`.
    // In in-proc mode, `SafeShell` runs on `tool.call` and supplies `ShellSandbox` via `ctx.extensions`.
    if let Some(ref pol) = attached_policy {
        let pol_chk = pol.clone();
        let cmd_chk = a.command.clone();
        run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || pol_chk.check_command(&cmd_chk))
            .await??;
    }
    if let Some(backend) = &exec_cfg.backend {
        backend.would_refuse(&a.command).await.into_result()?;
    }
    let ctx_policy = inp.ctx().and_then(|c| {
        c.extensions
            .get::<SafeShell>()
            .map(|p| safe_shell_for_workspace(&p, ws_cwd.as_deref()))
    });
    let active_policy = attached_policy.as_ref().or(ctx_policy.as_ref());
    let mut sandbox_hook = exec_cfg.sandbox_hook.clone().or_else(|| {
        inp.ctx()
            .and_then(|c| c.extensions.get::<Arc<dyn ShellSandbox>>().map(|h| Arc::clone(&*h)))
    });
    let hook_sandbox = sandbox_hook.as_deref().and_then(ShellSandbox::sandbox_config);
    let mut can_lift_hook = sandbox_hook.is_none() || hook_sandbox.is_some();
    let mut sandbox = hook_sandbox.clone().unwrap_or_else(SandboxConfig::unconfined);
    let requested_secs = a.timeout_seconds.unwrap_or_else(|| ctx_timeout(&inp));
    let mut secs = exec_cfg
        .max_timeout_secs
        .map_or(requested_secs, |cap| requested_secs.min(cap.max(1)));
    let mut scope_timeout_cap_id: Option<String> = None;
    let mut scope_max_output_bytes: Option<usize> = None;
    let cancel = inp.ctx().map(|c| c.cancel.clone());
    let effective_jail_root =
        resolve_effective_jail_root(active_policy, ws_cwd.as_deref(), exec_cfg.root.as_deref());
    let spawn_cwd = ctx_trusted_path(&inp, "spawn_cwd");
    if let (Some(ref sc), Some(ref jr)) = (&spawn_cwd, &effective_jail_root) {
        let (sc_chk, jr_chk) = (sc.clone(), jr.clone());
        run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || {
            let sc_c = std::fs::canonicalize(&sc_chk).map_err(|e| {
                format!("safe_shell: invalid spawn_cwd '{}': {e}", sc_chk.display())
            })?;
            let jr_c = std::fs::canonicalize(&jr_chk).unwrap_or_else(|_| jr_chk.clone());
            if !sc_c.starts_with(&jr_c) {
                return Err(format!(
                    "safe_shell: spawn_cwd '{}' escapes workspace jail '{}'",
                    sc_chk.display(),
                    jr_c.display()
                ));
            }
            Ok::<(), String>(())
        })
        .await??;
    }
    let mut cwd = spawn_cwd
        .or_else(|| ws_cwd.clone())
        .or_else(|| effective_jail_root.clone());
    let spawn_env = ctx_spawn_env(&inp);
    let command = a.command;
    // Load and enforce `policy:scope:<scope_id>:shell` directly before `net:<domain>` grants and
    // spawn so owner updates/epoch revocations take effect immediately and refused commands never
    // consume a single-use `allow_once` grant.
    if let Some((store, scope_id)) = exec_cfg.scope_policy.resolve_target(inp.ctx(), None)? {
        let eval_req = exec_cfg.scope_eval_request(
            store,
            scope_id,
            command.clone(),
            ScopeExecContext {
                active_policy,
                sandbox: &sandbox,
                ws_cwd: ws_cwd.as_deref(),
                effective_jail_root: effective_jail_root.as_deref(),
                cwd: cwd.as_deref(),
            },
        );
        if let Some(approved) = run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || {
            evaluate_scope_policy(&eval_req)
        })
        .await??
        {
            let (next_hook, next_can_lift) = apply_tightened_sandbox_hook(
                sandbox_hook,
                hook_sandbox.as_ref(),
                &approved.sandbox,
            );
            sandbox_hook = next_hook;
            can_lift_hook = next_can_lift;
            sandbox = approved.sandbox;
            if let Some(cap) = approved.max_timeout_secs {
                let capped = requested_secs.min(cap.max(1));
                if approved.timeout_capped_by_scope && capped < secs {
                    scope_timeout_cap_id = Some(approved.scope_id);
                }
                secs = secs.min(capped);
            }
            scope_max_output_bytes = approved.max_output_bytes;
            if let Some(pinned) = approved.pinned_cwd {
                cwd = Some(pinned);
            }
        }
    }
    let sandbox_profile = resolve_os_sandbox_profile(&exec_cfg, &inp, cwd.as_deref()).await?;
    if sandbox_profile
        .as_ref()
        .is_some_and(SandboxProfile::is_restricted)
    {
        if cwd.is_none() {
            cwd = exec_cfg.root.clone();
        }
        if let Some(backend) = &exec_cfg.backend {
            if !backend.supports_os_sandbox_profile() {
                crate::sandbox::reject_unsupported_os_sandbox(
                    sandbox_profile.as_ref(),
                    "custom_backend",
                )?;
            }
        }
    }
    // Evaluate live `net:<domain>` grants strictly after all `SafeShell`, backend, and `spawn_cwd`
    // jail checks pass so a refused command never consumes a single-use `allow_once` grant.
    let net_ctx = if sandbox.network_namespace {
        let targets = extract_command_net_targets(&command);
        let resolver = inp
            .ctx()
            .and_then(|c| c.extensions.get::<NetGrantResolver>().map(|r| (*r).clone()))
            .unwrap_or_else(|| exec_cfg.net_grants.clone());
        let principal = ctx_trusted_str(&inp, "principal")
            .or_else(|| resolver.host_principal().map(str::to_string));
        let os_denies_network = matches!(
            sandbox_profile,
            Some(
                SandboxProfile::ReadOnly {
                    allow_network: false,
                    ..
                } | SandboxProfile::WriteScoped {
                    allow_network: false,
                    ..
                }
            )
        );
        let decision = if sandbox.require_network_namespace || os_denies_network {
            NetGrantDecision::mandatory(targets.ambiguous)
        } else {
            resolver
                .evaluate_targets(&targets, principal.as_deref(), inp.ctx(), can_lift_hook)
                .await
        };
        if decision.lifted && !sandbox.require_network_namespace && can_lift_hook {
            sandbox.network_namespace = false;
            sandbox_hook = (!sandbox.is_empty())
                .then(|| Arc::new(sandbox.clone()) as Arc<dyn ShellSandbox>);
        }
        Some((targets, decision, resolver, principal))
    } else {
        None
    };
    let netns_applied = sandbox.network_namespace
        && match &exec_cfg.backend {
            Some(backend) => backend.applies_network_namespace(&sandbox),
            None => sandbox_hook.as_deref().map_or_else(
                || network_namespace_active(&sandbox, cached_sandbox_capabilities()),
                ShellSandbox::network_namespace_active,
            ),
        };
    let req = BashExecRequest {
        command: command.clone(),
        timeout_secs: secs,
        cwd,
        env_passthrough: exec_cfg.env_passthrough,
        sandbox,
        sandbox_profile,
        cancel,
    };
    let mut out = match &exec_cfg.backend {
        Some(backend) => backend.exec(req).await?,
        None => {
            let (exit_code, stdout, stderr) =
                run_exec_request_with_env(&req, sandbox_hook.as_deref(), &spawn_env, None).await?;
            BashExecOutput {
                exit_code,
                stdout,
                stderr,
            }
        }
    };
    if requested_secs > secs
        && out.exit_code == 124
        && out.stderr.starts_with("Command timed out after ")
    {
        if let Some(scope_id) = scope_timeout_cap_id {
            out.stderr.push_str(&format!(
                " (capped from requested {requested_secs}s by scope '{scope_id}' shell policy max_timeout_secs={secs})"
            ));
        } else {
            out.stderr.push_str(&format!(
                " (capped from requested {requested_secs}s to fit the {}s shell RPC envelope)",
                SHELL_TOOL_TIMEOUT_MS / 1_000
            ));
        }
    }
    let mut net_hint = None;
    if netns_applied && out.exit_code != 0 {
        if let Some((targets, mut decision, resolver, principal)) = net_ctx {
            if !decision.lifted {
                let (is_net_fail, output_hosts) = net_hosts::detect_network_isolation_failure(
                    &command,
                    &targets,
                    out.exit_code,
                    &out.stdout,
                    &out.stderr,
                );
                if is_net_fail {
                    if !decision.mandatory {
                        let extra: BTreeSet<String> =
                            output_hosts.difference(&targets.hosts).cloned().collect();
                        if !extra.is_empty() {
                            let extra_dec = resolver
                                .evaluate_hosts(
                                    &extra,
                                    principal.as_deref(),
                                    inp.ctx(),
                                    false,
                                    decision.ambiguous,
                                )
                                .await;
                            net_access::merge_extra_output_decision(&mut decision, extra_dec);
                        }
                    }
                    net_hint = Some(net_access::render_network_blocked_hint(&command, &decision));
                }
            }
        }
    }
    Ok(Output::text(format_shell_output(
        out.exit_code,
        &out.stdout,
        &out.stderr,
        exec_cfg.spill_dir.as_deref(),
        net_hint.as_deref(),
        scope_max_output_bytes,
    )))
}
fn bash_tool_in(exec_cfg: ShellExecCfg) -> Func {
    let d = "Execute a shell command via bash -c.";
    Func::tool_typed_with_door(
        TOOL_RUN_SHELL_COMMAND,
        d,
        DoorClass::OneWay,
        move |a, inp| run_bash(a, inp, exec_cfg.clone()),
    )
}
fn dry_run_tool_in(exec_cfg: ShellExecCfg) -> Func {
    let d =
        "Dry-run shell guards, workspace jail, and sandbox capability checks without executing.";
    Func::tool_typed_with_door(
        TOOL_SHELL_DRY_RUN,
        d,
        DoorClass::Read,
        move |a: DryRunArgs, inp| {
            let exec_cfg = exec_cfg.clone();
            async move {
                if a.command.trim().is_empty() {
                    return Err("command must not be empty".into());
                }
                let ws_cwd = ctx_trusted_path(&inp, "workspace_cwd");
                let ctx_policy = inp
                    .ctx()
                    .and_then(|c| c.extensions.get::<SafeShell>().map(|p| (*p).clone()));
                let eff_policy = exec_cfg
                    .attached_policy
                    .as_ref()
                    .or(ctx_policy.as_ref())
                    .map(|pol| safe_shell_for_workspace(pol, ws_cwd.as_deref()));
                let mut refusal = match eff_policy.clone() {
                    Some(eff) => {
                        let cmd_chk = a.command.clone();
                        run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || {
                            eff.would_refuse(&cmd_chk)
                        })
                        .await?
                    }
                    None => DryRunRefusal {
                        refused: false,
                        checks: Vec::new(),
                        reasons: Vec::new(),
                        door: Some(DoorClass::OneWay),
                    },
                };
                match exec_cfg.scope_policy.resolve_target(inp.ctx(), None) {
                    Ok(Some((store, scope_id))) => {
                        let sandbox_hook = exec_cfg.sandbox_hook.clone().or_else(|| {
                            inp.ctx().and_then(|c| {
                                c.extensions
                                    .get::<Arc<dyn ShellSandbox>>()
                                    .map(|h| Arc::clone(&*h))
                            })
                        });
                        let sandbox = sandbox_hook
                            .as_deref()
                            .and_then(ShellSandbox::sandbox_config)
                            .unwrap_or_else(SandboxConfig::unconfined);
                        let effective_jail_root = resolve_effective_jail_root(
                            eff_policy.as_ref(),
                            ws_cwd.as_deref(),
                            exec_cfg.root.as_deref(),
                        );
                        let cwd = ctx_trusted_path(&inp, "spawn_cwd")
                            .or_else(|| ws_cwd.clone())
                            .or_else(|| effective_jail_root.clone());
                        let eval_req = exec_cfg.scope_eval_request(
                            store,
                            scope_id,
                            a.command.clone(),
                            ScopeExecContext {
                                active_policy: eff_policy.as_ref(),
                                sandbox: &sandbox,
                                ws_cwd: ws_cwd.as_deref(),
                                effective_jail_root: effective_jail_root.as_deref(),
                                cwd: cwd.as_deref(),
                            },
                        );
                        let res = run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || {
                            evaluate_scope_policy(&eval_req).map_err(String::from)
                        })
                        .await
                        .and_then(|inner| inner);
                        merge_scope_eval_into_refusal(&mut refusal, res);
                    }
                    Ok(None) => {}
                    Err(e) => merge_scope_eval_into_refusal(&mut refusal, Err(e.to_string())),
                }
                if let Some(backend) = &exec_cfg.backend {
                    refusal.merge_from(backend.would_refuse(&a.command).await);
                }
                let json = serde_json::to_string_pretty(&refusal).map_err(|e| e.to_string())?;
                Ok(Output::text(json))
            }
        },
    )
}

pub(crate) fn exec_tool_in(
    cfg: ToolConfig,
    scrub_passthrough: Option<Vec<String>>,
    sandbox: SandboxConfig,
    exec_cfg: ShellExecCfg,
) -> Func {
    let params = cfg
        .parameters
        .clone()
        .unwrap_or_else(|| json!({"type": "OBJECT", "properties": {}}));
    let spec = json!({"name": cfg.name, "description": cfg.description, "parameters": params});
    Func::tool(spec, move |inp| {
        let (cfg, pass, mut sb, exec_cfg) = (
            cfg.clone(),
            scrub_passthrough.clone(),
            sandbox.clone(),
            exec_cfg.clone(),
        );
        async move {
            let mut secs = cfg.timeout_secs.unwrap_or_else(|| ctx_timeout(&inp));
            let cancel = inp.ctx().map(|c| c.cancel.clone());
            let ws_cwd = ctx_trusted_path(&inp, "workspace_cwd");
            let mut cwd = ctx_trusted_path(&inp, "spawn_cwd").or_else(|| ws_cwd.clone());
            let mut max_output_bytes = None;
            if let Some((store, scope_id)) = exec_cfg.scope_policy.resolve_target(inp.ctx(), None)?
            {
                let ctx_policy = inp
                    .ctx()
                    .and_then(|c| c.extensions.get::<SafeShell>().map(|p| (*p).clone()));
                let eff_policy = exec_cfg
                    .attached_policy
                    .as_ref()
                    .or(ctx_policy.as_ref())
                    .map(|pol| safe_shell_for_workspace(pol, ws_cwd.as_deref()));
                let effective_jail_root = resolve_effective_jail_root(
                    eff_policy.as_ref(),
                    ws_cwd.as_deref(),
                    exec_cfg.root.as_deref(),
                );
                let mut eval_req = exec_cfg.scope_eval_request(
                    store,
                    scope_id,
                    cfg.cmd.clone(),
                    ScopeExecContext {
                        active_policy: eff_policy.as_ref(),
                        sandbox: &sb,
                        ws_cwd: ws_cwd.as_deref(),
                        effective_jail_root: effective_jail_root.as_deref(),
                        cwd: cwd.as_deref(),
                    },
                );
                // Declarative tools always run locally via `sh_text`.
                eval_req.backend = None;
                if let Some(approved) = run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || {
                    evaluate_scope_policy(&eval_req)
                })
                .await??
                {
                    sb = approved.sandbox;
                    if let Some(cap) = approved.max_timeout_secs {
                        secs = secs.min(cap.max(1));
                    }
                    if let Some(pinned) = approved.pinned_cwd {
                        cwd = Some(pinned);
                    }
                    max_output_bytes = approved.max_output_bytes;
                }
            }
            let sandbox_profile =
                resolve_os_sandbox_profile(&exec_cfg, &inp, cwd.as_deref()).await?;
            if cwd.is_none()
                && sandbox_profile
                    .as_ref()
                    .is_some_and(SandboxProfile::is_restricted)
            {
                cwd = exec_cfg.root.clone();
            }
            let spawn_env = ctx_spawn_env(&inp);
            let res = sh_text(
                &cfg.cmd,
                Some(inp.event.payload.to_string().as_bytes()),
                secs,
                cancel.as_ref(),
                pass.as_deref(),
                &sb,
                CmdSpawnCtx {
                    cwd: cwd.as_deref(),
                    env: &spawn_env,
                    sandbox_profile: sandbox_profile.as_ref(),
                    sandbox_backend: None,
                },
            )
            .await;
            let truncate = |mut text: String| {
                if let Some(cap) = max_output_bytes {
                    if text.len() > cap {
                        let cut = floor_char_boundary(&text, cap);
                        text.truncate(cut);
                    }
                }
                text
            };
            res.map(|out| Output::text(truncate(out))).map_err(truncate)
        }
    })
    .with_door(DoorClass::OneWay)
}
