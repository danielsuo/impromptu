//! Multi-group out-of-process `impromptu-fs` NDJSON runtime (`fs` + `safe_fs`) and `PluginSpec` builder.

use crate::attachments::{
    list_attachments, read_attachment, upload_attachment, AttachmentListParams,
    AttachmentReadParams, AttachmentUploadParams, FsAttachmentScope, METHOD_ATTACHMENTS_LIST,
    METHOD_ATTACHMENTS_READ, METHOD_ATTACHMENTS_UPLOAD,
};
use crate::contract::{
    PLUGIN_NAME, PLUGIN_VERSION, TOOL_EDIT_FILE, TOOL_FS_LIST_WATCHES, TOOL_FS_UNWATCH,
    TOOL_FS_WATCH, TOOL_GLOB, TOOL_GREP, TOOL_READ_FILE,
};
use crate::host_io::{
    apply_host_config_to_spec, find_builtin_plugin_bin, find_builtin_plugin_dir, policy_for_plugin,
};
use crate::policy::{
    decode_read_set, parse_tool_call_payload, SafeFs, SAFE_FS_NAME, STATE_FS_READ_SET,
};
use crate::watcher::{watcher_tool_decls, watcher_tools, FsWatchConfig, FsWatcherManager};
use crate::Fs;
use impromptu_core::agent::ToolCall;
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{
    plugin_spec_from_manifest, CallbackDecl, CallbackMode, ConfigReloadResult, EventHandleResult,
    GroupConfigEntry, PluginBuilder, PluginManifest, PluginPeerSlot, PluginSpec, ToolCallEnvelope,
    ToolCallResult,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::tool::{tool_decl_from_func, ContextToolExt, FuncToolExt, OutputTurnExt};
use impromptu_core::{CancellationToken, Context, Event, Func, Input, StateFn};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{oneshot, Semaphore};

/// Runs a blocking filesystem policy check on a detached OS thread bounded by `permits` and a
/// single wall-clock `timeout` covering both permit acquisition and execution, failing closed on
/// timeout, spawn failure, or panic.
async fn run_bounded_blocking<T, F>(
    label: &'static str,
    permits: &Arc<Semaphore>,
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
    let (tx, rx) = oneshot::channel();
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

/// Budget for blocking `SafeFs` filesystem checks, kept strictly inside the default 5,000ms
/// `event/handle` RPC timeout so a stalled mount cannot wedge Tokio workers or hit `-32003`.
const FS_POLICY_CHECK_TIMEOUT: Duration = Duration::from_millis(4_000);
const MAX_INFLIGHT_FS_POLICY_CHECKS: usize = 16;

fn fs_policy_permits() -> &'static Arc<tokio::sync::Semaphore> {
    static PERMITS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    PERMITS.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_INFLIGHT_FS_POLICY_CHECKS)))
}

const PLUGIN_TOML_STR: &str = include_str!("../plugin.toml");

#[derive(Clone)]
struct FsRuntime {
    fs_base: Fs,
    watcher: FsWatcherManager,
    fs_enabled: bool,
    safe_fs: Option<SafeFs>,
    host_cwd: Option<PathBuf>,
    tools: BTreeMap<String, Func>,
}

fn safe_fs_for_trusted(policy: &SafeFs, trusted: &BTreeMap<String, Value>) -> SafeFs {
    let trusted_path = |key: &str| {
        trusted
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    let mut next = match trusted_path("workspace_cwd") {
        Some(wd) => policy.rebound_to_workspace(&wd),
        None => policy.clone(),
    };
    if let Some(sc) = trusted_path("spawn_cwd") {
        next.working_dir = Some(sc);
    }
    next
}

fn wrap_tool_with_safe_fs(func: Func, safe_fs: SafeFs) -> Func {
    let schema = func
        .meta
        .get("tool")
        .cloned()
        .unwrap_or_else(|| json!({ "name": func.name }));
    let name = func.name.clone();
    let inner = Arc::new(func);
    Func::tool_with_state(schema, move |inp: Input, state: Option<StateFn>| {
        let inner = inner.clone();
        let policy = safe_fs.for_input(&inp);
        let name = name.clone();
        async move {
            let call = ToolCall {
                id: String::new(),
                name: name.clone(),
                args: inp.payload().clone(),
                signature: None,
            };
            let reads: Option<BTreeSet<String>> =
                if policy.require_read_before_edit && name == TOOL_EDIT_FILE {
                    let val = match state.as_ref() {
                        Some(sf) => sf(STATE_FS_READ_SET.to_string()).await.ok().flatten(),
                        None => None,
                    };
                    Some(decode_read_set(val.as_ref()))
                } else {
                    None
                };
            policy.check_call(&call, reads.as_ref())?;
            inner.invoke(inp, state).await
        }
    })
}

fn build_tool_map(
    fs_tools: &Fs,
    watcher: &FsWatcherManager,
    safe_fs: Option<&SafeFs>,
) -> BTreeMap<String, Func> {
    watcher.set_policy(safe_fs.cloned());
    let mut tools = BTreeMap::new();
    for f in fs_tools.tools_with_walk_policy(safe_fs.cloned()) {
        let wrapped = match safe_fs {
            Some(pol) => wrap_tool_with_safe_fs(f, pol.clone()),
            None => f,
        };
        tools.insert(wrapped.name.clone(), wrapped);
    }
    for f in watcher_tools(watcher.clone()) {
        let wrapped = match safe_fs {
            Some(pol) => wrap_tool_with_safe_fs(f, pol.clone()),
            None => f,
        };
        tools.insert(wrapped.name.clone(), wrapped);
    }
    tools
}

fn resolve_safe_fs(
    fs_tools: &Fs,
    groups: &BTreeMap<String, GroupConfigEntry>,
) -> Result<Option<SafeFs>, String> {
    let enabled = groups.get(SAFE_FS_NAME).is_none_or(|g| g.enabled);
    if !enabled {
        return Ok(None);
    }
    let cfg = groups
        .get(SAFE_FS_NAME)
        .map(|g| &g.config)
        .filter(|v| !v.is_null());
    SafeFs::from_fs_and_config(fs_tools, cfg).map(Some)
}

impl FsRuntime {
    fn from_env_and_config(
        cfg_path: Option<&Path>,
        groups: &BTreeMap<String, GroupConfigEntry>,
        slot: &PluginPeerSlot,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let fs_base = Fs::from_env_map(env);
        let fs_enabled = groups.get(PLUGIN_NAME).is_none_or(|g| g.enabled);
        let safe_fs = resolve_safe_fs(&fs_base, groups)?;
        let watch_cfg = FsWatchConfig::from_env_map_and_config(cfg_path, env);
        let watcher = FsWatcherManager::new_with_stop(
            fs_base.root_dir.clone(),
            watch_cfg.debounce(),
            slot.stop.clone(),
        )?;
        watcher.set_policy(safe_fs.clone());
        if fs_enabled {
            watcher.apply_startup_config(&watch_cfg, cfg_path);
        }
        watcher.set_peer(slot.clone());
        let tools = build_tool_map(&fs_base, &watcher, safe_fs.as_ref());
        Ok(Self {
            fs_base,
            watcher,
            fs_enabled,
            safe_fs,
            host_cwd: None,
            tools,
        })
    }

    fn attachment_scope(&self) -> FsAttachmentScope {
        FsAttachmentScope::from_runtime(
            self.fs_enabled,
            &self.fs_base,
            self.safe_fs.as_ref(),
            self.host_cwd.as_deref(),
        )
    }

    fn apply_reload(
        &mut self,
        groups: &BTreeMap<String, GroupConfigEntry>,
    ) -> Result<Vec<String>, String> {
        let fs_enabled = groups.get(PLUGIN_NAME).is_none_or(|g| g.enabled);
        let safe_fs = resolve_safe_fs(&self.fs_base, groups)?;
        self.tools = build_tool_map(&self.fs_base, &self.watcher, safe_fs.as_ref());
        self.fs_enabled = fs_enabled;
        self.safe_fs = safe_fs;
        Ok(self.active_groups())
    }

    fn active_groups(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.fs_enabled {
            out.push(PLUGIN_NAME.to_string());
        }
        if self.safe_fs.is_some() {
            out.push(SAFE_FS_NAME.to_string());
        }
        out
    }
}

fn snapshot_attachment_scope(
    rt_slot: &Arc<Mutex<Option<FsRuntime>>>,
    env: &BTreeMap<String, String>,
) -> FsAttachmentScope {
    if let Some(rt) = impromptu_core::lock_or_recover(rt_slot).as_ref() {
        return rt.attachment_scope();
    }
    // Fail closed until `plugin/hello` supplies `group_configs`, `safe_fs`, and `host.cwd`.
    let fs_base = Fs::from_env_map(env);
    FsAttachmentScope::from_runtime(false, &fs_base, None, None)
}

pub fn find_fs_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin("IMP_FS_BIN", Some("CARGO_BIN_EXE_impromptu-fs"), "impromptu-fs")
}

pub fn find_fs_plugin_dir() -> Option<PathBuf> {
    find_builtin_plugin_dir("fs")
}

pub fn builtin_plugin_spec(fs_tools: &Fs, cfg_path: Option<&Path>) -> Option<PluginSpec> {
    let mut plugin_policy = policy_for_plugin(cfg_path, "fs").ok()?;
    if plugin_policy.enabled == Some(false) {
        return None;
    }
    let has_env_bin = std::env::var_os("IMP_FS_BIN").is_some_and(|v| !v.is_empty());
    let use_inproc = plugin_policy.cmd.is_none()
        && !has_env_bin
        && impromptu_core::plugin::has_builtin_plugin("fs");
    let bin = if plugin_policy.cmd.is_some() || use_inproc {
        None
    } else {
        Some(find_fs_bin()?)
    };
    let manifest: PluginManifest = parse_toml_str(PLUGIN_TOML_STR).ok()?;
    if plugin_policy.allow.is_none() {
        plugin_policy.allow = Some(manifest.capabilities.allow.clone());
    }
    if plugin_policy.emit_allow.is_none() {
        plugin_policy.emit_allow = Some(manifest.emits.clone());
    }
    let root_dir = find_fs_plugin_dir().unwrap_or_default();
    let mut spec = plugin_spec_from_manifest("fs", manifest, root_dir, &plugin_policy).ok()?;
    let mut host_info = spec.host.clone();
    host_info.config_path = cfg_path.map(Path::to_path_buf);
    apply_host_config_to_spec(&mut spec, &host_info);
    if !spec.has_any_enabled_group() {
        return None;
    }
    if let Some(bin) = bin {
        spec.cmd = vec![bin.display().to_string()];
    }
    spec.cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    spec.allow_in_subagent = true;
    for (k, v) in fs_tools.to_env() {
        spec.env.insert(k, v);
    }
    if !spec.cmd_overridden {
        if let Some(cp) = cfg_path {
            spec.cmd.push("--config".into());
            spec.cmd.push(cp.to_string_lossy().into_owned());
        }
    }
    Some(spec)
}

pub fn plugin_builder(cfg_path: Option<&Path>) -> PluginBuilder {
    plugin_builder_with_opts(cfg_path, BTreeMap::new(), true)
}

fn plugin_builder_with_opts(
    cfg_path: Option<&Path>,
    env: BTreeMap<String, String>,
    allow_chdir: bool,
) -> PluginBuilder {
    let env = Arc::new(env);
    let (env_h, env_rel, env_fb, env_att) = (env.clone(), env.clone(), env.clone(), env);
    let cfg_owned = cfg_path.map(Path::to_path_buf);
    let cfg_fb = cfg_owned.clone();
    let rt_slot: Arc<Mutex<Option<FsRuntime>>> = Arc::default();
    let (rt_h, rt_ev, rt_obs, rt_rel, rt_att) = (
        rt_slot.clone(),
        rt_slot.clone(),
        rt_slot.clone(),
        rt_slot.clone(),
        rt_slot.clone(),
    );
    let slot = PluginPeerSlot::new();
    let (slot_fb, slot_ev, slot_obs, slot_rel) =
        (slot.clone(), slot.clone(), slot.clone(), slot.clone());
    let cfg_rel = cfg_owned.clone();

    let mut builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(slot)
        .callback(CallbackDecl {
            pattern: "tool.call".into(),
            mode: CallbackMode::Blocking,
            priority: -50,
            ..Default::default()
        })
        .callback(CallbackDecl {
            pattern: "tool.done".into(),
            mode: CallbackMode::Blocking,
            ..Default::default()
        })
        .config_schema(json!({
            "section": "fs",
            "title": "Filesystem Plugin",
            "fields": [
                { "key": "watch_paths", "type": "string_list", "label": "Watched paths" },
                { "key": "debounce_ms", "type": "integer", "label": "Watch debounce (ms)" }
            ]
        }));
    let mut all_tool_decls = Vec::new();
    for f in Fs::default().tools() {
        let d = tool_decl_from_func(&f, None);
        all_tool_decls.push(d.clone());
        builder = builder.tool_decl(d);
    }
    for decl in watcher_tool_decls() {
        all_tool_decls.push(decl.clone());
        builder = builder.tool_decl(decl);
    }
    let reload_decls = all_tool_decls.clone();
    let (rt_list, rt_read, rt_up) = (rt_att.clone(), rt_att.clone(), rt_att);
    let (env_list, env_read, env_up) = (env_att.clone(), env_att.clone(), env_att);
    builder
        .rpc_method(METHOD_ATTACHMENTS_LIST, move |params: AttachmentListParams| {
            let scope = snapshot_attachment_scope(&rt_list, &env_list);
            async move {
                tokio::task::spawn_blocking(move || list_attachments(&scope, &params))
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))
            }
        })
        .rpc_method(METHOD_ATTACHMENTS_READ, move |params: AttachmentReadParams| {
            let scope = snapshot_attachment_scope(&rt_read, &env_read);
            async move {
                tokio::task::spawn_blocking(move || read_attachment(&scope, &params))
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))
            }
        })
        .rpc_method(METHOD_ATTACHMENTS_UPLOAD, move |params: AttachmentUploadParams| {
            let scope = snapshot_attachment_scope(&rt_up, &env_up);
            async move {
                tokio::task::spawn_blocking(move || upload_attachment(&scope, &params))
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))
            }
        })
        .on_hello(move |hello, reply, slot_h| {
            if allow_chdir {
                if let Some(cwd) = hello.host.cwd.as_deref() {
                    let _ = std::env::set_current_dir(cwd);
                }
            }
            let eff_cfg = cfg_owned.as_deref().or(hello.host.config_path.as_deref());
            let mut initialized =
                FsRuntime::from_env_and_config(eff_cfg, &hello.group_configs, slot_h, &env_h)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            initialized.host_cwd = hello.host.cwd.clone();
            if !initialized.fs_enabled {
                reply.tools.clear();
            }
            *impromptu_core::lock_or_recover(&rt_h) = Some(initialized);
            Ok(())
        })
        .on_event_handle_with_trusted(move |params, trusted| {
            let rt_ev = rt_ev.clone();
            let rt_obs = rt_obs.clone();
            let slot_ev = slot_ev.clone();
            let slot_obs = slot_obs.clone();
            async move {
                match params.kind.as_str() {
                    "tool.call" => {
                        let policy = impromptu_core::lock_or_recover(&rt_ev)
                            .as_ref()
                            .and_then(|rt| rt.safe_fs.clone());
                        let Some(policy) = policy else {
                            return Ok(EventHandleResult::default());
                        };
                        let policy = safe_fs_for_trusted(&policy, &trusted);
                        let Some(call) = parse_tool_call_payload(&params.payload) else {
                            return Ok(EventHandleResult::default());
                        };
                        if !matches!(
                            call.name.as_str(),
                            TOOL_READ_FILE
                                | TOOL_EDIT_FILE
                                | TOOL_GLOB
                                | TOOL_GREP
                                | TOOL_FS_WATCH
                                | TOOL_FS_UNWATCH
                                | TOOL_FS_LIST_WATCHES
                        ) {
                            return Ok(EventHandleResult::default());
                        }
                        let reads = if policy.require_read_before_edit && call.name == TOOL_EDIT_FILE
                        {
                            let val = slot_ev
                                .state_get(STATE_FS_READ_SET)
                                .await
                                .ok()
                                .flatten();
                            Some(decode_read_set(val.as_ref()))
                        } else {
                            None
                        };
                        run_bounded_blocking(
                            "safe-fs",
                            fs_policy_permits(),
                            FS_POLICY_CHECK_TIMEOUT,
                            move || policy.check_call(&call, reads.as_ref()),
                        )
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?
                        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                        Ok(EventHandleResult::default())
                    }
                    "tool.done" => {
                        let policy = impromptu_core::lock_or_recover(&rt_obs)
                            .as_ref()
                            .and_then(|rt| rt.safe_fs.clone());
                        let Some(policy) = policy else {
                            return Ok(EventHandleResult::default());
                        };
                        let policy = safe_fs_for_trusted(&policy, &trusted);
                        let is_read_ok = params
                            .payload
                            .get("ok")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                            && params
                                .payload
                                .get("call")
                                .and_then(|c| c.get("name"))
                                .and_then(Value::as_str)
                                == Some(TOOL_READ_FILE);
                        if !is_read_ok {
                            return Ok(EventHandleResult::default());
                        }
                        let prev: Option<Value> =
                            slot_obs.state_get(STATE_FS_READ_SET).await.ok().flatten();
                        let payload = params.payload;
                        let mut res = EventHandleResult::default();
                        match run_bounded_blocking(
                            "safe-fs",
                            fs_policy_permits(),
                            FS_POLICY_CHECK_TIMEOUT,
                            move || policy.record_read_done(&payload, prev),
                        )
                        .await
                        {
                            Ok(Some(next)) => {
                                res.state_patch
                                    .insert(STATE_FS_READ_SET.to_string(), Some(next));
                            }
                            Ok(None) => {}
                            Err(e) => {
                                // Leaving `STATE_FS_READ_SET` unchanged stays fail-closed for
                                // `require_read_before_edit` without aborting later `tool.done` hooks.
                                eprintln!("[fs] skipping read-set update: {e}");
                            }
                        }
                        Ok(res)
                    }
                    _ => Ok(EventHandleResult::default()),
                }
            }
        })
        .on_config_reload(move |params| {
            let rt_rel = rt_rel.clone();
            let cfg_rel = cfg_rel.clone();
            let slot_rel = slot_rel.clone();
            let reload_decls = reload_decls.clone();
            let env_rel = env_rel.clone();
            async move {
                let mut g = impromptu_core::lock_or_recover(&rt_rel);
                if g.is_none() {
                    let init = FsRuntime::from_env_and_config(
                        cfg_rel.as_deref(),
                        &params.group_configs,
                        &slot_rel,
                        &env_rel,
                    )
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    *g = Some(init);
                }
                let rt = g.as_mut().expect("initialized");
                let active_groups = rt
                    .apply_reload(&params.group_configs)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let tools = if rt.fs_enabled { reload_decls } else { Vec::new() };
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools,
                    events: Vec::new(),
                })
            }
        })
        .on_tool_call(move |env, cancel| {
            let func = {
                let mut g = impromptu_core::lock_or_recover(&rt_slot);
                if g.is_none() {
                    if let Ok(init) = FsRuntime::from_env_and_config(
                        cfg_fb.as_deref(),
                        &BTreeMap::new(),
                        &slot_fb,
                        &env_fb,
                    ) {
                        *g = Some(init);
                    }
                }
                g.as_ref().and_then(|rt| {
                    if rt.fs_enabled {
                        rt.tools.get(&env.name).cloned()
                    } else {
                        None
                    }
                })
            };
            let slot_call = slot_fb.clone();
            async move { invoke_oop_tool(func, env, cancel, slot_call).await }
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

pub async fn run_stdio_plugin(cfg_path: Option<&Path>) -> Result<(), String> {
    plugin_builder(cfg_path).serve_stdio().await
}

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

/// Runs the `fs` plugin in-process over `(reader, writer)` using per-instance `env` without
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
    plugin_builder_with_opts(cfg_path, env, false)
        .serve_io(reader, writer)
        .await
}

pub fn attach_watcher_peer(mgr: &FsWatcherManager, slot: PluginPeerSlot) {
    mgr.set_peer(slot);
}

