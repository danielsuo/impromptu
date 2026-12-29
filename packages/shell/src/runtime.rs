//! Out-of-process `impromptu-shell` NDJSON runtime and `PluginSpec` builder.

use crate::contract::{
    ShellPluginConfig, EVENT_STEP_START, EVENT_TOOL_CALL, EVENT_TOOL_DONE, EVENT_TURN_DONE,
    EVENT_TURN_START, PLUGIN_NAME, PLUGIN_VERSION, SHELL_CONSUMED_EVENTS, SHELL_PLUGIN_TOML,
    SHELL_TOOL_NAMES, SHELL_TOOL_TIMEOUT_MS, TOOL_RUN_SHELL_COMMAND,
};
use crate::{
    exec_tool_in, load_dropin_tools, pump_lines, LoopBreaker, LoopBreakerState, NetGrantResolver,
    SafeShell, SandboxConfig, Shell, ShellScopePolicyResolver, SourceSpec, ToolConfig, ToolsCfg,
    LOOP_BREAKER_NAME, SAFE_SHELL_NAME, STATE_SHELL_LOOP_BREAKER,
};
use crate::local_io::{
    apply_host_config, env_or_process, find_builtin_plugin_bin, find_builtin_plugin_dir,
    find_builtin_plugin_dir_in, policy_for_plugin, resolve_config_path, try_load_config,
    ChildProcessGroup,
};
use impromptu_core::agent::ToolCall;
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{
    plugin_spec_from_manifest,
    CallbackDecl,
    CallbackMode,
    ConfigReloadResult,
    EmitMsg,
    EventHandleResult,
    EventParams,
    GroupConfigEntry,
    HostContext,
    OnTimeout,
    PluginBuilder,
    PluginManifest,
    PluginPeerSlot,
    PluginSpec,
    StateView,
    ToolCallEnvelope,
    ToolCallResult,
    ToolDecl,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::tool::{
    tool_decl_from_func, ContextToolExt, FuncToolExt, OutputTurnExt, ToolAuthorizer,
};
use impromptu_core::{
    lock_or_recover, CancellationToken, Context, Event, Func, Input, StateFn,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

fn env_bool_in(env: &BTreeMap<String, String>, key: &str, default: bool) -> bool {
    env_or_process(env, key)
        .map(|v| !matches!(v.trim(), "0" | "false" | "FALSE"))
        .unwrap_or(default)
}

fn env_bool(key: &str, default: bool) -> bool {
    env_bool_in(&BTreeMap::new(), key, default)
}

/// Locates the `impromptu-shell` executable from env, Cargo test bin env, or `core::plugin` resolver.
pub fn find_shell_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin(
        "IMP_SHELL_BIN",
        Some("CARGO_BIN_EXE_impromptu-shell"),
        "impromptu-shell",
    )
}

/// Locates the `packages/shell/` manifest directory when available on disk.
pub fn find_shell_plugin_dir() -> Option<PathBuf> {
    find_builtin_plugin_dir(PLUGIN_NAME)
}

/// Locates the `packages/shell/` manifest directory using explicit `manifest_dir` and `cwd` hints.
pub fn find_shell_plugin_dir_in(
    manifest_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    find_builtin_plugin_dir_in(PLUGIN_NAME, manifest_dir, cwd)
}

/// Builds a `PluginSpec` for the built-in `impromptu-shell` OOP plugin if enabled and resolvable.
pub fn builtin_plugin_spec(
    shell_tools: &Shell,
    loop_breaker: &LoopBreaker,
    cfg_path: Option<&Path>,
    bashrc: Option<&Path>,
) -> Option<PluginSpec> {
    let mut plugin_policy = policy_for_plugin(cfg_path, PLUGIN_NAME).ok()?;
    if plugin_policy.enabled == Some(false) {
        return None;
    }
    let has_env_bin = std::env::var_os("IMP_SHELL_BIN").is_some_and(|v| !v.is_empty());
    let use_inproc = plugin_policy.cmd.is_none()
        && !has_env_bin
        && impromptu_core::plugin::has_builtin_plugin(PLUGIN_NAME);
    let bin = if plugin_policy.cmd.is_some() || use_inproc {
        None
    } else {
        Some(find_shell_bin()?)
    };
    let manifest: PluginManifest = parse_toml_str(SHELL_PLUGIN_TOML).ok()?;
    if plugin_policy.allow.is_none() {
        plugin_policy.allow = Some(
            ["tools", "events.blocking", "events.emit"]
                .into_iter()
                .map(String::from)
                .collect(),
        );
    }
    if plugin_policy.emit_allow.is_none() {
        let mut emits = manifest.emits.clone();
        if let Some(cp) = cfg_path {
            if let Ok(cfg) = try_load_config::<Value>(cp) {
                if cfg
                    .get("sources")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                {
                    emits.push("*".into());
                }
            }
        }
        plugin_policy.emit_allow = Some(emits);
    }
    let root_dir = find_shell_plugin_dir().unwrap_or_default();
    let mut spec =
        plugin_spec_from_manifest(PLUGIN_NAME, manifest, root_dir, &plugin_policy).ok()?;
    let mut host_info = spec.host.clone();
    host_info.config_path = cfg_path.map(Path::to_path_buf);
    apply_host_config(&mut spec, &host_info);
    if !spec.has_any_enabled_group() {
        return None;
    }
    if let Some(bin) = bin {
        spec.cmd = vec![bin.display().to_string()];
    }
    spec.cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    spec.allow_in_subagent = true;
    for (k, v) in shell_tools.to_env() {
        spec.env.insert(k, v);
    }
    for (k, v) in loop_breaker.to_env() {
        spec.env.insert(k, v);
    }
    for var in &shell_tools.env_passthrough {
        if let Ok(val) = std::env::var(var) {
            spec.env.insert(var.clone(), val);
        }
    }
    if let Some(cp) = cfg_path {
        spec.env
            .insert("IMP_CONFIG_PATH".into(), cp.display().to_string());
    }
    if let Some(rc) = bashrc {
        spec.env
            .insert("IMP_BASHRC".into(), rc.display().to_string());
    }
    Some(spec)
}

pub struct ShellRuntime {
    pub shell_base: Shell,
    pub(crate) inline_tools: Vec<ToolConfig>,
    pub(crate) dropin_tools: Vec<ToolConfig>,
    pub shell_enabled: bool,
    pub safe_shell: Option<SafeShell>,
    pub loop_breaker_enabled: bool,
    pub tools: BTreeMap<String, Func>,
    pub dynamic_decls: Vec<ToolDecl>,
    pub(crate) sources: Vec<SourceSpec>,
    pub allow_bg: bool,
    pub loop_breaker: LoopBreaker,
    pub lb_base: LoopBreaker,
    pub lb_state: LoopBreakerState,
    pub config_error: Option<String>,
    pub is_subagent: bool,
}

fn resolve_safe_shell(
    shell: &Shell,
    groups: &BTreeMap<String, GroupConfigEntry>,
) -> Result<Option<SafeShell>, String> {
    let enabled = groups.get(SAFE_SHELL_NAME).is_none_or(|g| g.enabled);
    if !enabled {
        return Ok(None);
    }
    let cfg = groups
        .get(SAFE_SHELL_NAME)
        .map(|g| &g.config)
        .filter(|v| !v.is_null());
    SafeShell::from_shell_and_config(shell, cfg).map(Some)
}

fn resolve_loop_breaker(
    base: &LoopBreaker,
    groups: &BTreeMap<String, GroupConfigEntry>,
) -> Result<(bool, LoopBreaker), String> {
    let enabled = groups.get(LOOP_BREAKER_NAME).is_none_or(|g| g.enabled);
    let mut lb = base.clone();
    if enabled {
        if let Some(cfg) = groups
            .get(LOOP_BREAKER_NAME)
            .map(|g| &g.config)
            .filter(|v| !v.is_null())
        {
            lb.apply_config_value(cfg)?;
        }
    }
    Ok((enabled, lb))
}

fn build_shell_tools(
    shell_tools: &Shell,
    inline_tools: &[ToolConfig],
    dropin_tools: &[ToolConfig],
    safe_shell: Option<&SafeShell>,
) -> (BTreeMap<String, Func>, Vec<ToolDecl>) {
    // Apply `ShellSandbox` (`wrap_command_in_sandbox`) iff `safe_shell` is enabled.
    let active_sandbox: SandboxConfig = safe_shell
        .map(|s| s.sandbox.clone())
        .unwrap_or_else(SandboxConfig::unconfined);
    let mut tools = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for f in
        shell_tools.tools_with_policy(safe_shell.cloned(), Some(crate::MAX_OOP_COMMAND_TIMEOUT_SECS))
    {
        seen.insert(f.name.clone());
        tools.insert(f.name.clone(), f);
    }
    let base_exec_cfg = shell_tools
        .exec_cfg_with_policy(safe_shell.cloned(), Some(crate::MAX_OOP_COMMAND_TIMEOUT_SECS));
    let mut dynamic_decls = Vec::new();
    for (tc, pass) in inline_tools
        .iter()
        .cloned()
        .map(|tc| (tc, None))
        .chain(
            dropin_tools
                .iter()
                .cloned()
                .map(|tc| (tc, Some(shell_tools.env_passthrough.clone()))),
        )
    {
        if seen.insert(tc.name.clone()) {
            let func = exec_tool_in(tc, pass, active_sandbox.clone(), base_exec_cfg.clone());
            if FuncToolExt::is_tool(&func) {
                dynamic_decls.push(tool_decl_from_func(&func, None));
            }
            tools.insert(func.name.clone(), func);
        }
    }
    if env_bool("IMP_SHELL_REGISTER_BUILTINS", false) {
        for name in SHELL_TOOL_NAMES {
            if let Some(func) = tools.get(*name) {
                if FuncToolExt::is_tool(func) {
                    dynamic_decls.push(tool_decl_from_func(func, None));
                }
            }
        }
    }
    (tools, dynamic_decls)
}

/// Factory invoked on `plugin/hello` to construct the [`ToolAuthorizer`] backing `net:<domain>`
/// grant checks from `hello.host` metadata and the plugin bootstrap environment.
pub type NetAuthorizerFactory =
    Arc<dyn Fn(&HostContext, &BTreeMap<String, String>) -> Arc<dyn ToolAuthorizer> + Send + Sync>;

impl ShellRuntime {
    pub fn from_hello(
        hello: &impromptu_core::plugin::HelloParams,
        cfg_path: Option<&Path>,
    ) -> Result<Self, String> {
        Self::from_hello_with_opts(hello, cfg_path, &BTreeMap::new(), true, None)
    }

    fn from_hello_with_opts(
        hello: &impromptu_core::plugin::HelloParams,
        cfg_path: Option<&Path>,
        env: &BTreeMap<String, String>,
        allow_chdir: bool,
        net_authorizer: Option<&NetAuthorizerFactory>,
    ) -> Result<Self, String> {
        let shell_cfg_val = hello
            .group_configs
            .get(PLUGIN_NAME)
            .map(|g| &g.config)
            .filter(|v| !v.is_null() && v.as_object().is_some_and(|o| !o.is_empty()))
            .unwrap_or(&hello.config);
        let cfg = ShellPluginConfig::from_plugin_value(shell_cfg_val)?;
        if allow_chdir {
            if let Some(cwd) = hello.host.cwd.as_deref() {
                let _ = std::env::set_current_dir(cwd);
            }
        }
        if let Some(rc) = cfg.bashrc.as_deref() {
            crate::init_bash_env(PathBuf::from(rc));
        }
        if let Some(secs) = cfg.timeout_secs {
            crate::init_default_timeout_secs(secs);
        }
        let is_subagent = hello.host.is_subagent || env_bool_in(env, "IMP_SHELL_SUBAGENT", false);
        let eff_cfg = cfg_path.or(hello.host.config_path.as_deref());
        let mut net_grants = match net_authorizer {
            Some(factory) => NetGrantResolver::with_authorizer(factory(&hello.host, env)),
            None => NetGrantResolver::default(),
        };
        if let Some(principal) = hello.host.principal.as_deref() {
            net_grants = net_grants.with_host_principal(principal);
        }
        let mut rt = Self::from_env_map_config_and_groups(
            eff_cfg,
            is_subagent,
            &hello.group_configs,
            env,
            Some(net_grants),
        )?;
        if let Some(allow_bg) = cfg.allow_bg {
            rt.allow_bg = allow_bg;
        }
        Ok(rt)
    }

    pub fn from_env_and_config(cfg_path: Option<&Path>, is_subagent: bool) -> Self {
        Self::from_env_config_and_groups(cfg_path, is_subagent, &BTreeMap::new())
            .expect("default shell group configuration must parse")
    }

    pub fn from_env_config_and_groups(
        cfg_path: Option<&Path>,
        is_subagent: bool,
        groups: &BTreeMap<String, GroupConfigEntry>,
    ) -> Result<Self, String> {
        Self::from_env_map_config_and_groups(cfg_path, is_subagent, groups, &BTreeMap::new(), None)
    }

    fn from_env_map_config_and_groups(
        cfg_path: Option<&Path>,
        is_subagent: bool,
        groups: &BTreeMap<String, GroupConfigEntry>,
        env: &BTreeMap<String, String>,
        net_grants: Option<NetGrantResolver>,
    ) -> Result<Self, String> {
        if let Some(rc) = env_or_process(env, "IMP_BASHRC") {
            let p = PathBuf::from(rc.trim());
            if !p.as_os_str().is_empty() {
                crate::init_bash_env(p);
            }
        }
        let mut shell_tools = Shell::from_env_map(env);
        if let Some(resolver) = net_grants {
            shell_tools.net_grants = resolver;
        }
        let resolved_cfg = cfg_path
            .map(Path::to_path_buf)
            .or_else(|| {
                env_or_process(env, "IMP_CONFIG_PATH")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| resolve_config_path(None))
            .filter(|p| p.exists());
        let loaded = resolved_cfg.as_deref().map(|p| {
            let cfg = try_load_config::<ToolsCfg>(p)?;
            let parts = cfg.into_parts();
            let dropin = load_dropin_tools(&parts.dropin_paths, p.parent())?;
            Ok::<_, String>((parts, dropin))
        });
        let (inline_tools, dropin_tools, sources, config_error) = match loaded {
            Some(Ok((parts, dropin))) => {
                shell_tools.env_passthrough.extend(parts.env_passthrough);
                if parts.workspace_jail {
                    shell_tools.workspace_jail = true;
                }
                if let Some(sb) = parts.sandbox {
                    shell_tools.sandbox = sb;
                }
                (parts.inline_tools, dropin, parts.sources, None)
            }
            Some(Err(e)) => (Vec::new(), Vec::new(), Vec::new(), Some(e)),
            None => (Vec::new(), Vec::new(), Vec::new(), None),
        };
        let shell_enabled = groups.get(PLUGIN_NAME).is_none_or(|g| g.enabled);
        let safe_shell = resolve_safe_shell(&shell_tools, groups)?;
        let lb_base = LoopBreaker::from_env_map(env);
        let (loop_breaker_enabled, loop_breaker) = resolve_loop_breaker(&lb_base, groups)?;
        let (tools, dynamic_decls) =
            build_shell_tools(&shell_tools, &inline_tools, &dropin_tools, safe_shell.as_ref());
        Ok(Self {
            shell_base: shell_tools,
            inline_tools,
            dropin_tools,
            shell_enabled,
            safe_shell,
            loop_breaker_enabled,
            tools,
            dynamic_decls,
            sources,
            allow_bg: env_bool_in(env, "IMP_SHELL_ALLOW_BG", true),
            loop_breaker,
            lb_base,
            lb_state: LoopBreakerState::default(),
            config_error,
            is_subagent,
        })
    }

    /// Attaches a [`ShellScopePolicyResolver`] to this runtime and rebuilds its registered tools.
    pub fn with_scope_policy_resolver(mut self, resolver: ShellScopePolicyResolver) -> Self {
        self.shell_base.scope_policy = resolver;
        let (tools, dynamic_decls) = build_shell_tools(
            &self.shell_base,
            &self.inline_tools,
            &self.dropin_tools,
            self.safe_shell.as_ref(),
        );
        self.tools = tools;
        self.dynamic_decls = dynamic_decls;
        self
    }

    pub fn apply_reload(
        &mut self,
        groups: &BTreeMap<String, GroupConfigEntry>,
    ) -> Result<Vec<String>, String> {
        let shell_enabled = groups.get(PLUGIN_NAME).is_none_or(|g| g.enabled);
        let safe_shell = resolve_safe_shell(&self.shell_base, groups)?;
        let (lb_enabled, lb) = resolve_loop_breaker(&self.lb_base, groups)?;
        let (tools, dynamic_decls) = build_shell_tools(
            &self.shell_base,
            &self.inline_tools,
            &self.dropin_tools,
            safe_shell.as_ref(),
        );
        self.shell_enabled = shell_enabled;
        self.safe_shell = safe_shell;
        if !lb_enabled {
            self.lb_state = LoopBreakerState::default();
        }
        self.loop_breaker_enabled = lb_enabled;
        self.loop_breaker = lb;
        self.tools = tools;
        self.dynamic_decls = dynamic_decls;
        Ok(self.active_groups())
    }

    pub fn active_groups(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.shell_enabled {
            out.push(PLUGIN_NAME.into());
        }
        if self.safe_shell.is_some() {
            out.push(SAFE_SHELL_NAME.into());
        }
        if self.loop_breaker_enabled {
            out.push(LOOP_BREAKER_NAME.into());
        }
        out
    }

    fn lb_result(&self, emit: Vec<EmitMsg>) -> EventHandleResult {
        let mut patch = serde_json::Map::new();
        let mut state_patch = BTreeMap::new();
        if let Ok(v) = serde_json::to_value(&self.lb_state) {
            patch.insert(
                "plugin_state_patch".into(),
                json!({ PLUGIN_NAME: { "loop_breaker": v.clone() } }),
            );
            state_patch.insert(STATE_SHELL_LOOP_BREAKER.into(), Some(v));
        }
        EventHandleResult {
            patch: Some(Value::Object(patch)),
            state_patch,
            emit,
            ..Default::default()
        }
    }

    pub fn handle_callback(
        &mut self,
        kind: &str,
        payload: &Value,
        state: Option<&Value>,
    ) -> Result<EventHandleResult, RpcError> {
        self.handle_callback_with_trusted(kind, payload, state, &BTreeMap::new())
    }

    pub fn handle_callback_with_trusted(
        &mut self,
        kind: &str,
        payload: &Value,
        state: Option<&Value>,
        trusted: &BTreeMap<String, Value>,
    ) -> Result<EventHandleResult, RpcError> {
        let bad = |msg: String| RpcError::new(RpcErrorCode::InvalidParams, msg);
        match kind {
            EVENT_TURN_START => {
                if let Some(e) = &self.config_error {
                    return Err(bad(e.clone()));
                }
                if !self.loop_breaker_enabled {
                    return Ok(EventHandleResult::default());
                }
                self.lb_state.on_turn_start();
                Ok(self.lb_result(Vec::new()))
            }
            EVENT_STEP_START => {
                if self.loop_breaker_enabled {
                    if let Err(e) = self.lb_state.on_step_start() {
                        return Err(bad(e));
                    }
                }
                Ok(EventHandleResult::default())
            }
            EVENT_TOOL_CALL => {
                let tc_val = payload.get("call").unwrap_or(payload);
                let tc = serde_json::from_value::<ToolCall>(tc_val.clone())
                    .map_err(|e| bad(format!("invalid tool.call payload: {e}")))?;
                let ws_cwd = trusted_workspace_cwd(trusted);
                if let Some(ref policy) = self.safe_shell {
                    crate::safe_shell_for_workspace(policy, ws_cwd)
                        .check_tool_call(&tc)
                        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                }
                if self.shell_base.scope_policy.is_configured() || has_trusted_scope_id(trusted) {
                    check_runtime_scope_tool_call(
                        &self.shell_base,
                        self.safe_shell.as_ref(),
                        &tc,
                        trusted,
                    )
                    .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                }
                Ok(self.record_tool_call(&tc, trusted))
            }
            EVENT_TOOL_DONE => {
                if !self.loop_breaker_enabled {
                    return Ok(EventHandleResult::default());
                }
                let principal = state
                    .and_then(|s| s.get("plugin_state")?.get("agent")?.get("principal")?.as_str());
                let emit = self
                    .lb_state
                    .on_tool_done(&self.loop_breaker, payload, principal)
                    .into_iter()
                    .collect();
                Ok(self.lb_result(emit))
            }
            EVENT_TURN_DONE => {
                if !self.loop_breaker_enabled {
                    return Ok(EventHandleResult::default());
                }
                self.lb_state.on_turn_done();
                Ok(self.lb_result(Vec::new()))
            }
            _ => Ok(EventHandleResult::default()),
        }
    }

    fn record_tool_call(
        &mut self,
        tc: &ToolCall,
        trusted: &BTreeMap<String, Value>,
    ) -> EventHandleResult {
        if !self.loop_breaker_enabled {
            return EventHandleResult::default();
        }
        let workspace_root = trusted_workspace_cwd(trusted)
            .or_else(|| trusted_path(trusted, "spawn_cwd"))
            .or_else(|| self.safe_shell.as_ref().and_then(SafeShell::check_root_cwd));
        self.lb_state.on_tool_call_in(&self.loop_breaker, tc, workspace_root);
        self.lb_result(Vec::new())
    }
}

fn trusted_path<'a>(trusted: &'a BTreeMap<String, Value>, key: &str) -> Option<&'a Path> {
    trusted
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new)
}

fn trusted_workspace_cwd(trusted: &BTreeMap<String, Value>) -> Option<&Path> {
    trusted_path(trusted, "workspace_cwd")
}

fn has_trusted_scope_id(trusted: &BTreeMap<String, Value>) -> bool {
    trusted
        .get(crate::TRUSTED_SCOPE_ID)
        .is_some_and(|v| !v.is_null())
}

fn check_runtime_scope_tool_call(
    shell_base: &Shell,
    safe_shell: Option<&SafeShell>,
    tc: &ToolCall,
    trusted: &BTreeMap<String, Value>,
) -> Result<(), String> {
    if tc.name != TOOL_RUN_SHELL_COMMAND {
        return Ok(());
    }
    let Some(cmd) = tc
        .args
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(());
    };
    let Some((store, scope_id)) = shell_base
        .scope_policy
        .resolve_target(None, Some(trusted))?
    else {
        return Ok(());
    };
    let ws_cwd = trusted_workspace_cwd(trusted);
    let eff_policy = safe_shell.map(|p| crate::safe_shell_for_workspace(p, ws_cwd));
    let exec_cfg = shell_base
        .exec_cfg_with_policy(eff_policy.clone(), Some(crate::MAX_OOP_COMMAND_TIMEOUT_SECS));
    let sandbox = exec_cfg
        .sandbox_hook
        .as_deref()
        .and_then(crate::ShellSandbox::sandbox_config)
        .unwrap_or_else(SandboxConfig::unconfined);
    let effective_jail_root = crate::resolve_effective_jail_root(
        eff_policy.as_ref(),
        ws_cwd,
        shell_base.root_dir.as_deref(),
    );
    let cwd = trusted_path(trusted, "spawn_cwd")
        .or(ws_cwd)
        .or(effective_jail_root.as_deref());
    let eval_req = exec_cfg.scope_eval_request(
        store,
        scope_id,
        cmd.to_string(),
        crate::ScopeExecContext {
            active_policy: eff_policy.as_ref(),
            sandbox: &sandbox,
            ws_cwd,
            effective_jail_root: effective_jail_root.as_deref(),
            cwd,
        },
    );
    crate::scope_policy::evaluate_scope_policy(&eval_req)?;
    Ok(())
}

fn spawn_cfg_source(idx: usize, s: &SourceSpec, slot: &PluginPeerSlot) {
    let Some(cmd) = s.stream.clone() else { return };
    let name = s.name.clone().unwrap_or_else(|| format!("source_{idx}"));
    let kind = if s.kind.is_empty() {
        "external".into()
    } else {
        s.kind.clone()
    };
    let slot = slot.clone();
    tokio::spawn(async move {
        let mut c = Command::new("bash");
        c.args(["-c", &cmd])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let Ok(mut group) = ChildProcessGroup::spawn(c, true) else {
            return;
        };
        let Ok((_, Some(out), _)) = group.take_tokio_pipes() else {
            return;
        };
        pump_lines(out, slot.stop.cancelled(), |t| {
            let (ev_kind, payload, priority) = match serde_json::from_str::<Value>(t) {
                Ok(v) if v.is_object() => {
                    let p = v["priority"].as_i64().unwrap_or(0) as i32;
                    let k = v["kind"].as_str().unwrap_or(&kind).to_owned();
                    (k, v.get("payload").cloned().unwrap_or(v), p)
                }
                _ => (kind.clone(), json!({"source": name, "text": t}), 0),
            };
            slot.try_emit(EmitMsg {
                kind: ev_kind,
                payload,
                parts: Vec::new(),
                priority,
                ..Default::default()
            });
            true
        })
        .await;
        group.kill_group();
        let _ = group.wait();
    });
}

type GuardCheckFn = Arc<dyn Fn(&SafeShell, &ToolCall) -> Result<(), String> + Send + Sync>;

fn default_guard_check(policy: &SafeShell, tc: &ToolCall) -> Result<(), String> {
    policy.check_tool_call(tc)
}

/// Builds the dual-transport [`PluginBuilder`] for `shell`.
pub fn plugin_builder(cfg_path: Option<&Path>) -> PluginBuilder {
    plugin_builder_with_opts(
        cfg_path,
        BTreeMap::new(),
        true,
        Arc::new(default_guard_check),
        crate::POLICY_CHECK_TIMEOUT,
        None,
    )
}

fn plugin_builder_with_opts(
    cfg_path: Option<&Path>,
    env: BTreeMap<String, String>,
    allow_chdir: bool,
    guard_check: GuardCheckFn,
    guard_timeout: std::time::Duration,
    net_authorizer: Option<NetAuthorizerFactory>,
) -> PluginBuilder {
    let cfg_owned = cfg_path.map(Path::to_path_buf);
    let rt_slot: Arc<Mutex<Option<ShellRuntime>>> = Arc::default();
    let (rt_h, rt_tc, rt_ev, rt_rel) = (
        rt_slot.clone(),
        rt_slot.clone(),
        rt_slot.clone(),
        rt_slot,
    );
    let cb = |pattern: &str| CallbackDecl {
        pattern: pattern.to_string(),
        mode: CallbackMode::Blocking,
        priority: 20,
        state: StateView::None,
        on_timeout: if pattern == EVENT_TOOL_CALL {
            OnTimeout::FailClosed
        } else {
            OnTimeout::FailOpen
        },
        ..CallbackDecl::default()
    };
    let mut builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .callbacks(SHELL_CONSUMED_EVENTS.iter().copied().map(cb))
        .config_schema(json!({
            "section": PLUGIN_NAME,
            "title": "Shell Plugin",
            "fields": [
                { "key": "timeout_secs", "type": "integer", "label": "Default command timeout (s)" },
                { "key": "bashrc", "type": "path", "label": "Bashrc init file" }
            ]
        }));
    let mut static_decls = Vec::new();
    for f in Shell::default().tools() {
        let timeout_ms = (f.name == TOOL_RUN_SHELL_COMMAND).then_some(SHELL_TOOL_TIMEOUT_MS);
        let d = tool_decl_from_func(&f, timeout_ms);
        static_decls.push(d.clone());
        builder = builder.tool_decl(d);
    }
    let slot_tc = builder.slot().clone();
    builder
        .on_hello(move |hello, reply, slot_h| {
            let mut initialized = ShellRuntime::from_hello_with_opts(
                &hello,
                cfg_owned.as_deref(),
                &env,
                allow_chdir,
                net_authorizer.as_ref(),
            )
            .map_err(|message| RpcError::new(RpcErrorCode::InvalidParams, message))?;
            let is_subagent = initialized.is_subagent;
            if initialized.loop_breaker.agent_id.is_none() {
                let aid = hello.agent_id.trim();
                if !aid.is_empty() && aid != "agent" {
                    initialized.lb_base.agent_id = Some(aid.to_string());
                    initialized.loop_breaker.agent_id = Some(aid.to_string());
                }
            }
            if !initialized.shell_enabled {
                reply.tools.clear();
                reply.has_background_source = false;
            } else {
                for d in &initialized.dynamic_decls {
                    if !reply.tools.iter().any(|t| t.name == d.name) {
                        reply.tools.push(d.clone());
                    }
                }
                let has_bg =
                    !is_subagent && initialized.allow_bg && !initialized.sources.is_empty();
                reply.has_background_source = has_bg;
                if has_bg {
                    let sources = initialized.sources.clone();
                    let slot = slot_h.clone();
                    tokio::spawn(async move {
                        if slot.wait().await.is_some() {
                            for (idx, s) in sources.iter().enumerate() {
                                spawn_cfg_source(idx, s, &slot);
                            }
                        }
                    });
                }
            }
            *lock_or_recover(&rt_h) = Some(initialized);
            Ok(())
        })
        .on_config_reload(move |params| {
            let rt_rel = rt_rel.clone();
            let static_decls = static_decls.clone();
            async move {
                let mut g = lock_or_recover(&rt_rel);
                let r = g.as_mut().ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::InvalidRequest,
                        "shell plugin config/reload received before hello",
                    )
                })?;
                let active_groups = r
                    .apply_reload(&params.group_configs)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let tools = if r.shell_enabled {
                    let mut out = static_decls;
                    for d in &r.dynamic_decls {
                        if !out.iter().any(|t| t.name == d.name) {
                            out.push(d.clone());
                        }
                    }
                    out
                } else {
                    Vec::new()
                };
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools,
                    events: Vec::new(),
                })
            }
        })
        .on_tool_call(move |env, cancel| {
            let func = lock_or_recover(&rt_tc)
                .as_ref()
                .filter(|r| r.shell_enabled)
                .and_then(|r| r.tools.get(&env.name).cloned());
            let slot = slot_tc.clone();
            invoke_oop_tool(func, env, cancel, slot)
        })
        .on_event_handle_with_trusted(move |ev: EventParams, trusted| {
            let rt_ev = rt_ev.clone();
            let guard_check = guard_check.clone();
            async move {
                let before_hello = || {
                    RpcError::new(
                        RpcErrorCode::InvalidRequest,
                        "shell plugin callback received before hello",
                    )
                };
                if ev.kind == EVENT_TOOL_CALL {
                    let tc_val = ev.payload.get("call").unwrap_or(&ev.payload);
                    let tc = serde_json::from_value::<ToolCall>(tc_val.clone()).map_err(|e| {
                        RpcError::new(
                            RpcErrorCode::InvalidParams,
                            format!("invalid tool.call payload: {e}"),
                        )
                    })?;
                    // Snapshot `SafeShell` and drop `rt_ev` BEFORE running blocking filesystem
                    // checks so `step.start`/`tool.done`/`turn.done` and concurrent `tool.call`
                    // hooks never serialize behind a stalled mount.
                    let trusted_has_scope = has_trusted_scope_id(&trusted);
                    let (policy, scoped_shell) = {
                        let g = lock_or_recover(&rt_ev);
                        let rt = g.as_ref().ok_or_else(before_hello)?;
                        let scoped = (rt.shell_base.scope_policy.is_configured()
                            || trusted_has_scope)
                            .then(|| rt.shell_base.clone());
                        (rt.safe_shell.clone(), scoped)
                    };
                    if tc.name == TOOL_RUN_SHELL_COMMAND
                        && (policy.is_some() || scoped_shell.is_some())
                    {
                        let tc_chk = tc.clone();
                        let trusted_chk = trusted.clone();
                        crate::run_shell_policy_check(guard_timeout, move || {
                            if let Some(ref pol) = policy {
                                let eff = crate::safe_shell_for_workspace(
                                    pol,
                                    trusted_workspace_cwd(&trusted_chk),
                                );
                                guard_check(&eff, &tc_chk)?;
                            }
                            if let Some(ref shell_base) = scoped_shell {
                                check_runtime_scope_tool_call(
                                    shell_base,
                                    policy.as_ref(),
                                    &tc_chk,
                                    &trusted_chk,
                                )?;
                            }
                            Ok::<(), String>(())
                        })
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?
                        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                    }
                    let mut g = lock_or_recover(&rt_ev);
                    let r = g.as_mut().ok_or_else(before_hello)?;
                    return Ok(r.record_tool_call(&tc, &trusted));
                }
                let mut g = lock_or_recover(&rt_ev);
                let r = g.as_mut().ok_or_else(before_hello)?;
                r.handle_callback_with_trusted(&ev.kind, &ev.payload, ev.state.as_ref(), &trusted)
            }
        })
}

async fn invoke_oop_tool(
    func: Option<Func>,
    env: ToolCallEnvelope,
    cancel: CancellationToken,
    slot: PluginPeerSlot,
) -> Result<ToolCallResult, RpcError> {
    let Some(func) = func else {
        return Err(RpcError::new(
            RpcErrorCode::MethodNotFound,
            format!("{PLUGIN_NAME}: unknown tool '{}'", env.name),
        ));
    };
    let mut ctx = Context::default();
    ctx.cancel = cancel;
    if !env.trusted.is_empty() {
        ctx.set_trusted_map(Arc::new(env.trusted));
    }
    let inp = Input::new(env.name, Event::new("tool.call", env.args), env.turn)
        .with_ctx(Arc::new(ctx));
    let state_fn: StateFn = Arc::new(move |key: String| {
        let slot = slot.clone();
        Box::pin(async move { slot.state_get(key).await.map_err(|e| e.message) })
    });
    let out = func
        .invoke(inp, Some(state_fn))
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    let parts = out.parts();
    let text = match &out.value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    };
    Ok(ToolCallResult {
        text,
        parts,
        state_patch: out.state_patch,
    })
}

/// Runs the `impromptu-shell` `core::rpc` plugin server on process stdio.
pub async fn run_stdio_plugin(cfg_path: Option<&Path>) -> Result<(), String> {
    run_stdio_plugin_with_authorizer(cfg_path, None).await
}

/// Runs the `impromptu-shell` `core::rpc` plugin server on process stdio with an optional
/// [`NetAuthorizerFactory`] for `net:<domain>` grant checks.
pub async fn run_stdio_plugin_with_authorizer(
    cfg_path: Option<&Path>,
    net_authorizer: Option<NetAuthorizerFactory>,
) -> Result<(), String> {
    plugin_builder_with_opts(
        cfg_path,
        BTreeMap::new(),
        true,
        Arc::new(default_guard_check),
        crate::POLICY_CHECK_TIMEOUT,
        net_authorizer,
    )
    .serve_stdio()
    .await
}

/// Runs the `impromptu-shell` `core::rpc` plugin server over arbitrary async I/O streams.
pub async fn run_stdio_plugin_with_io<R, W>(
    cfg_path: Option<&Path>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder(cfg_path).serve_io(reader, writer).await
}

/// Runs the `shell` plugin in-process over `(reader, writer)` using per-instance `env` without
/// mutating the host process environment or working directory.
pub async fn run_plugin_io_with_env<R, W>(
    cfg_path: Option<&Path>,
    env: BTreeMap<String, String>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_with_env_and_authorizer(cfg_path, env, None, reader, writer).await
}

/// Runs the `shell` plugin in-process over `(reader, writer)` using per-instance `env` and an
/// optional host-supplied [`NetAuthorizerFactory`] without mutating the host process environment
/// or working directory.
pub async fn run_plugin_io_with_env_and_authorizer<R, W>(
    cfg_path: Option<&Path>,
    env: BTreeMap<String, String>,
    net_authorizer: Option<NetAuthorizerFactory>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder_with_opts(
        cfg_path,
        env,
        false,
        Arc::new(default_guard_check),
        crate::POLICY_CHECK_TIMEOUT,
        net_authorizer,
    )
    .serve_io(reader, writer)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::plugin::{
        HelloParams, HelloReply, ShutdownParams, CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE,
        METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use std::sync::{Condvar, Mutex as StdMutex};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct Gate {
        state: StdMutex<(bool, bool)>,
        cv: Condvar,
    }

    impl Gate {
        fn enter_and_wait(&self, max_wait: Duration) {
            let mut g = lock_or_recover(&self.state);
            g.0 = true;
            self.cv.notify_all();
            let deadline = Instant::now() + max_wait;
            while !g.1 {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (next, _) = self.cv.wait_timeout(g, rem).unwrap_or_else(|e| e.into_inner());
                g = next;
            }
        }

        fn entered(&self) -> bool {
            lock_or_recover(&self.state).0
        }

        fn release(&self) {
            let mut g = lock_or_recover(&self.state);
            g.1 = true;
            self.cv.notify_all();
        }
    }

    struct ReleaseOnDrop(Arc<Gate>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    async fn spawn_shell_peer(
        guard_check: GuardCheckFn,
        guard_timeout: Duration,
    ) -> (RpcPeer, tokio::task::JoinHandle<Result<(), String>>) {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(client_io);
        let (sr, sw) = tokio::io::split(server_io);
        let server = tokio::spawn(async move {
            plugin_builder_with_opts(
                None,
                BTreeMap::new(),
                false,
                guard_check,
                guard_timeout,
                None,
            )
            .serve_io(sr, sw)
            .await
        });
        let peer = RpcPeer::spawn(tokio::io::BufReader::new(cr), cw, RpcRegistry::new());
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: "worker-test".into(),
                    runtime_id: 1,
                    config: Value::Null,
                    ..Default::default()
                },
                Some(Duration::from_secs(2)),
                None,
            )
            .await
            .expect("hello");
        (peer, server)
    }

    fn event_params(kind: &str, payload: Value) -> EventParams {
        EventParams {
            kind: kind.to_string(),
            turn: 1,
            payload,
            state: None,
            state_meta: None,
        }
    }

    async fn assert_stalled_guard_isolated() {
        let gate = Arc::new(Gate::default());
        let _release = ReleaseOnDrop(Arc::clone(&gate));
        let gate_cb = Arc::clone(&gate);
        let check: GuardCheckFn = Arc::new(move |policy, tc| {
            let cmd = tc.args.get("command").and_then(Value::as_str).unwrap_or("");
            if cmd.contains("STALL_FS") {
                gate_cb.enter_and_wait(Duration::from_secs(5));
                return Ok(());
            }
            policy.check_tool_call(tc)
        });

        let (peer, server) = spawn_shell_peer(check, Duration::from_millis(120)).await;
        let peer_stall = peer.clone();
        let stalled_call = tokio::spawn(async move {
            peer_stall
                .call_typed::<EventParams, EventHandleResult>(
                    METHOD_EVENT_HANDLE,
                    &event_params(
                        EVENT_TOOL_CALL,
                        json!({
                            "id": "call-stall",
                            "name": TOOL_RUN_SHELL_COMMAND,
                            "args": {"command": "echo STALL_FS"},
                        }),
                    ),
                    Some(Duration::from_millis(600)),
                    None,
                )
                .await
        });

        let wait_start = Instant::now();
        while !gate.entered() {
            assert!(
                wait_start.elapsed() < Duration::from_secs(2),
                "stalled guard check was never entered"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // While the `tool.call` SafeShell check is wedged (simulating a hung FUSE mount),
        // `step.start`, `tool.done`, `turn.done`, and non-shell `tool.call` must succeed promptly
        // with zero `-32003` RPC timeout, and a concurrent credential-reading `tool.call` must
        // still fail closed with `Forbidden`.
        let step_res: Result<EventHandleResult, RpcError> = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &event_params(EVENT_STEP_START, json!({"turn": 1, "step": 12})),
                Some(Duration::from_millis(250)),
                None,
            )
            .await;
        assert!(step_res.is_ok(), "step.start blocked behind stalled tool.call: {step_res:?}");

        let non_shell_res: Result<EventHandleResult, RpcError> = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &event_params(
                    EVENT_TOOL_CALL,
                    json!({"id": "call-read", "name": "read_file", "args": {"file_path": "a.rs"}}),
                ),
                Some(Duration::from_millis(250)),
                None,
            )
            .await;
        assert!(non_shell_res.is_ok(), "non-shell tool.call blocked: {non_shell_res:?}");

        let cred_err = peer
            .call_typed::<EventParams, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &event_params(
                    EVENT_TOOL_CALL,
                    json!({
                        "id": "call-cred",
                        "name": TOOL_RUN_SHELL_COMMAND,
                        "args": {"command": "cat .env"},
                    }),
                ),
                Some(Duration::from_millis(250)),
                None,
            )
            .await
            .expect_err("credential read must remain fail-closed");
        assert_eq!(cred_err.error_code(), Some(RpcErrorCode::Forbidden), "err={cred_err:?}");

        let tool_done_res: Result<EventHandleResult, RpcError> = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &event_params(
                    EVENT_TOOL_DONE,
                    json!({"call": {"id": "call-read", "name": "read_file"}, "ok": true}),
                ),
                Some(Duration::from_millis(250)),
                None,
            )
            .await;
        assert!(
            tool_done_res.is_ok(),
            "tool.done blocked behind stalled tool.call: {tool_done_res:?}"
        );

        let done_res: Result<EventHandleResult, RpcError> = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &event_params(EVENT_TURN_DONE, json!({"turn": 1, "status": "ok"})),
                Some(Duration::from_millis(250)),
                None,
            )
            .await;
        assert!(done_res.is_ok(), "turn.done blocked behind stalled tool.call: {done_res:?}");

        // The stalled `tool.call` itself must fail closed with `Forbidden` inside the RPC envelope
        // (not `-32003` Timeout and never `Ok`).
        let stall_err = stalled_call
            .await
            .expect("join stalled_call")
            .expect_err("stalled SafeShell check must fail closed");
        assert_eq!(
            stall_err.error_code(),
            Some(RpcErrorCode::Forbidden),
            "expected fail-closed Forbidden before RPC -32003, got {stall_err:?}"
        );
        assert!(stall_err.message.contains("fail-closed"), "err={stall_err:?}");

        // Shutdown must complete cleanly even while the stalled OS thread is still blocked.
        peer.notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams::default()).expect("shutdown params"),
        )
        .await
        .expect("shutdown");
        tokio::time::sleep(Duration::from_millis(25)).await;
        peer.close();
        drop(peer);
        tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .expect("server drain must not hang on stalled guard thread")
            .expect("server join")
            .expect("server ok");
        gate.release();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stalled_safe_shell_tool_call_does_not_block_step_start_multi_thread() {
        assert_stalled_guard_isolated().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stalled_safe_shell_tool_call_does_not_block_step_start_current_thread() {
        assert_stalled_guard_isolated().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn panicking_safe_shell_guard_fails_closed_without_poisoning_runtime() {
        let check: GuardCheckFn = Arc::new(|policy, tc| {
            let cmd = tc.args.get("command").and_then(Value::as_str).unwrap_or("");
            if cmd == "PANIC_GUARD" {
                panic!("simulated guard panic");
            }
            policy.check_tool_call(tc)
        });
        let (peer, server) = spawn_shell_peer(check, Duration::from_secs(1)).await;
        let err = peer
            .call_typed::<EventParams, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &event_params(
                    EVENT_TOOL_CALL,
                    json!({
                        "id": "call-panic",
                        "name": TOOL_RUN_SHELL_COMMAND,
                        "args": {"command": "PANIC_GUARD"},
                    }),
                ),
                Some(Duration::from_secs(1)),
                None,
            )
            .await
            .expect_err("panicking guard must fail closed");
        assert_eq!(err.error_code(), Some(RpcErrorCode::Forbidden), "err={err:?}");
        assert!(err.message.contains("panicked"), "err={err:?}");

        let ok: Result<EventHandleResult, RpcError> = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &event_params(EVENT_STEP_START, json!({"turn": 1, "step": 2})),
                Some(Duration::from_secs(1)),
                None,
            )
            .await;
        assert!(ok.is_ok(), "step.start after guard panic failed: {ok:?}");
        peer.notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams::default()).expect("shutdown params"),
        )
        .await
        .expect("shutdown");
        tokio::time::sleep(Duration::from_millis(25)).await;
        peer.close();
        drop(peer);
        server.await.expect("join").expect("ok");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn oop_run_bash_caps_timeout_inside_rpc_envelope_with_explicit_note() {
        const { assert!(crate::MAX_OOP_COMMAND_TIMEOUT_SECS * 1_000 < SHELL_TOOL_TIMEOUT_MS) };
        assert_eq!(crate::MAX_OOP_COMMAND_TIMEOUT_SECS, 1_785);
        let inp = impromptu_core::Input::new(
            TOOL_RUN_SHELL_COMMAND,
            impromptu_core::Event::new("tool", Value::Null),
            1,
        );
        let out = crate::run_bash(
            crate::BashArgs {
                command: "sleep 10".into(),
                timeout_seconds: Some(3_600),
            },
            inp,
            crate::ShellExecCfg {
                max_timeout_secs: Some(1),
                ..Default::default()
            },
        )
        .await
        .expect("capped timeout must return recoverable tool output");
        let text = out.as_text().unwrap_or("");
        assert!(text.contains("Command timed out after 1s."), "text={text}");
        assert!(
            text.contains("capped from requested 3600s to fit the 1800s shell RPC envelope"),
            "text={text}"
        );
    }
}
