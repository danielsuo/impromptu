//! In-process `Context::fork()` launch, role tool stripping, jail containment, and event loop.

use super::launch::{validate_non_flag_path, ExitWatcherGate};
use super::types::{ChildExitInfo, ChildSpec, ProvisionedWorkspace, SpawnConfig};
use super::uri::{InprocForkMode, InprocLifetime, InprocOptions};
use super::{
    ActiveRuntime, ManagedEntry, SpawnHandle, EVENT_AGENT_MESSAGE, EVENT_AGENT_REPLY,
    INPROC_SCHEME, SUPERVISOR_TOOL_NAMES,
};
use crate::process::{
    ENV_PARENT_AGENT_ID, ENV_SPAWN_DEPTH, ENV_STORE_ADMIN_TOKEN, ENV_STORE_AUTH_TOKEN,
};
use crate::local_io::{is_sensitive_env_var, load_config_json, resolve_path};
use impromptu_core::pkg::runtime::{
    append_system_prompt, config_path, match_role_entry, match_role_iter, RuntimeExecPlugins,
    SlotLifecycleState, TRUSTED_TRACE_ID,
};
// Retained alongside `impromptu_core::plugin::ExecPlugins` until W4.1b switches host bootstrap to
// insert `Arc<dyn RuntimeExecPlugins>` and exposes a live-reloaded config/group snapshot (since
// `RuntimeExecPlugins::mounted_slots()` reflects mount-time specs only).
use impromptu_core::agent::model::{
    light_turn_snapshot, mark_tool_specs_explicit, read_turn_state, write_turn_state,
};
use impromptu_core::agent::{
    ActiveModelSlot, PinnedWireToolSpecs, RuntimeBridgeFactory, SystemPrompt, TurnDirective,
    TurnMutation, TurnState,
};
use impromptu_core::plugin::{DefaultRuntimeBridge, ExecPlugins, InstalledPluginSpecs};
use impromptu_core::tool::{
    allows_tool_patterns, scope_tool_auth_context, ContextToolExt, FuncToolExt, RolePolicyHook,
    RoleToolFilter,
};
use impromptu_core::{
    lock_or_recover, matches_event, Context, Event, EventQueue, Func, Input, Output,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy)]
pub(super) struct ForkedInproc;

pub(super) struct InprocLaunch<'a> {
    pub(super) options: InprocOptions,
    pub(super) child_depth: u32,
    pub(super) hook_env: BTreeMap<String, String>,
    pub(super) hook_cwd: Option<PathBuf>,
    pub(super) ext_env: BTreeMap<String, String>,
    pub(super) provisioned_workspace: Option<&'a ProvisionedWorkspace>,
    pub(super) caller_ctx: Option<&'a Context>,
}

/// Parent-scoped supervisor & presence hooks that must never run inside a forked `inproc://` child.
const PARENT_ONLY_INPROC_FUNCS: &[&str] = &[
    "spawn.lifecycle",
    "spawn.escalation",
    "spawn.inproc_reply",
    "spawn_limits",
    "agent-store-lifecycle",
    "agent-store-cursor",
    "store:error_escalation",
    "store:error_escalation_turn_start",
    "actor_bridge",
    "net-events.lifecycle",
    "imp.run.idle",
    "imp.run.usage",
];

impl SpawnHandle {
    pub(super) async fn launch_inproc(
        &self,
        cfg: &SpawnConfig,
        spec: &ChildSpec,
        launch: InprocLaunch<'_>,
    ) -> Result<(Option<u32>, String, tokio::sync::oneshot::Sender<ExitWatcherGate>), String> {
        let InprocLaunch {
            options,
            child_depth,
            hook_env,
            hook_cwd,
            ext_env,
            provisioned_workspace,
            caller_ctx,
        } = launch;
        let base = match caller_ctx {
            Some(c) => c.clone(),
            None => {
                self.shared.base_ctx.read().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(
                    || "Spawn has no registered parent Context for inproc:// fork".to_string(),
                )?
            }
        };
        let explicit_cwd = spec.cwd.clone().or(hook_cwd);
        if let Some(ref cwd) = explicit_cwd {
            validate_non_flag_path("child cwd", cwd)?;
            if !cwd.is_dir() {
                return Err(format!("child cwd '{}' does not exist", cwd.display()));
            }
            if provisioned_workspace.is_none() {
                enforce_parent_jail_containment(Some(&base), "child cwd", cwd)?;
            }
        }
        let cancel = match options.lifetime {
            InprocLifetime::ParentScoped => cfg.shutdown.child_token(),
            InprocLifetime::Detached => CancellationToken::new(),
        };
        let spawn_env = build_inproc_spawn_env(cfg, spec, child_depth, hook_env, ext_env);
        let queue = EventQueue::default();
        let (child_ctx, child_plugins) = configure_inproc_child_context(InprocCtxArgs {
            cfg,
            spec,
            base: &base,
            options,
            child_depth,
            spawn_env,
            explicit_cwd: explicit_cwd.as_deref(),
            provisioned_workspace,
            queue: &queue,
            cancel: &cancel,
        })
        .await?;

        let principal = spec.principal.clone();
        let parent_id = cfg.self_principal.clone();
        let keep_alive = spec.keep_alive.unwrap_or(true);
        if let Some(ref prompt) = spec.prompt {
            queue.push(Event::new(
                EVENT_AGENT_MESSAGE,
                json!({
                    "from": parent_id,
                    "to": principal,
                    "text": prompt,
                    "turn": true,
                }),
            ));
        }

        let endpoint = format!("{INPROC_SCHEME}://{principal}");
        let started_at = Instant::now();
        lock_or_recover(&self.shared.active).insert(
            principal.clone(),
            ManagedEntry {
                spec: spec.clone(),
                depth: child_depth,
                runtime: ActiveRuntime::Inproc {
                    queue: queue.clone(),
                    cancel: cancel.clone(),
                    options,
                    started_at,
                },
            },
        );

        let (exit_gate_tx, exit_gate_rx) = tokio::sync::oneshot::channel();
        self.spawn_inproc_monitor(InprocMonitorArgs {
            child_ctx,
            child_plugins,
            queue,
            cancel,
            parent_id,
            principal,
            endpoint: endpoint.clone(),
            spec: spec.clone(),
            keep_alive,
            started_at,
            exit_gate_rx,
        });
        Ok((None, endpoint, exit_gate_tx))
    }

    fn spawn_inproc_monitor(&self, m: InprocMonitorArgs) {
        let monitor_handle = self.clone();
        let principal_task = m.principal.clone();
        let child_cancel_on_done = m.cancel.clone();
        let child_plugins = m.child_plugins;
        let join = tokio::spawn(async move {
            let res = run_inproc_loop(
                m.child_ctx,
                m.queue,
                m.cancel,
                m.parent_id,
                principal_task,
                m.keep_alive,
            )
            .await;
            child_cancel_on_done.cancel();
            res
        });
        let principal = m.principal;
        let endpoint = m.endpoint;
        let spec = m.spec;
        let started_at = m.started_at;
        let exit_gate_rx = m.exit_gate_rx;
        tokio::spawn(async move {
            let (clean, summary) = match join.await {
                Ok(Ok(())) => (true, "exit_code=0".to_string()),
                Ok(Err(e)) => (false, format!("error: {e}")),
                Err(join_err) => {
                    if join_err.is_cancelled() {
                        (true, "cancelled".to_string())
                    } else {
                        (false, format!("panic: {join_err}"))
                    }
                }
            };
            if let Some(shutdown) = child_plugins {
                shutdown().await;
            }
            if matches!(exit_gate_rx.await, Ok(ExitWatcherGate::Abort)) {
                return;
            }
            let removed = {
                let mut g = lock_or_recover(&monitor_handle.shared.active);
                let same = matches!(
                    g.get(&principal).map(|e| &e.runtime),
                    Some(ActiveRuntime::Inproc { started_at: cur_started, .. })
                        if *cur_started == started_at
                );
                if same {
                    g.remove(&principal);
                }
                same
            };
            if removed {
                let uptime_ms = started_at.elapsed().as_millis() as i64;
                monitor_handle
                    .finalize_exit(ChildExitInfo {
                        principal,
                        scheme: INPROC_SCHEME.into(),
                        endpoint,
                        pid: None,
                        exit_code: Some(if clean { 0 } else { 1 }),
                        summary,
                        clean,
                        stopped_by_parent: false,
                        stop_reason: None,
                        delete_actor: false,
                        uptime_ms,
                        log_tail: None,
                        spec,
                    })
                    .await;
            }
        });
    }
}

type ChildPluginsShutdown = Box<dyn FnOnce() -> impromptu_core::BoxFut<()> + Send>;

struct InprocMonitorArgs {
    child_ctx: Context,
    child_plugins: Option<ChildPluginsShutdown>,
    queue: EventQueue,
    cancel: CancellationToken,
    parent_id: String,
    principal: String,
    endpoint: String,
    spec: ChildSpec,
    keep_alive: bool,
    started_at: Instant,
    exit_gate_rx: tokio::sync::oneshot::Receiver<ExitWatcherGate>,
}

struct InprocCtxArgs<'a> {
    cfg: &'a SpawnConfig,
    spec: &'a ChildSpec,
    base: &'a Context,
    options: InprocOptions,
    child_depth: u32,
    spawn_env: BTreeMap<String, String>,
    explicit_cwd: Option<&'a Path>,
    provisioned_workspace: Option<&'a ProvisionedWorkspace>,
    queue: &'a EventQueue,
    cancel: &'a CancellationToken,
}

async fn configure_inproc_child_context(
    a: InprocCtxArgs<'_>,
) -> Result<(Context, Option<ChildPluginsShutdown>), String> {
    let InprocCtxArgs {
        cfg,
        spec,
        base,
        options,
        child_depth,
        spawn_env,
        explicit_cwd,
        provisioned_workspace,
        queue,
        cancel,
    } = a;
    let parent_role = base
        .trusted()
        .get("role")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let parent_cfg_path =
        cfg.config_path.clone().or_else(|| config_path(&base.trusted()));
    let parent_can_spawn = cfg.can_spawn()
        || (cfg.supervisor.is_none()
            && super::types::SupervisorConfig::resolve_for_role(
                parent_cfg_path.as_deref(),
                parent_role.as_deref(),
            )?
            .can_spawn);
    let parent_wire_tool_specs: Vec<Value> =
        if options.fork_mode == InprocForkMode::Warm && spec.tools.is_none() {
            let ts = read_turn_state(base);
            if !ts.tool_specs.is_empty() {
                ts.tool_specs
            } else {
                base.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect()
            }
        } else {
            Vec::new()
        };
    let mut child_ctx = base.fork();
    child_ctx.extensions.insert(ForkedInproc);
    child_ctx.funcs.retain(|f| !PARENT_ONLY_INPROC_FUNCS.contains(&f.name.as_str()));

    if options.fork_mode == InprocForkMode::Cold {
        reset_child_context_cold(&mut child_ctx);
    }

    child_ctx.cancel = cancel.clone();
    child_ctx.set_trusted("spawn_id", json!(spec.principal));
    child_ctx.set_trusted("principal", json!(spec.principal));
    child_ctx.set_trusted("agent_id", json!(spec.principal));
    child_ctx.set_trusted("parent_agent_id", json!(cfg.self_principal));
    child_ctx.set_trusted("spawn_depth", json!(child_depth));
    child_ctx.set_trusted("spawn_env", json!(spawn_env));
    child_ctx.set_trusted("inproc_options", json!(options));
    if let Some(tid) =
        spec.meta.get("trace_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    {
        child_ctx.set_trusted(TRUSTED_TRACE_ID, json!(tid));
    }
    match spec.role.as_deref() {
        Some(r) => child_ctx.set_trusted("role", json!(r)),
        None => child_ctx.set_trusted("role", Value::Null),
    };
    if let Some(ws) = provisioned_workspace {
        let ws_canon = std::fs::canonicalize(&ws.path).unwrap_or_else(|_| ws.path.clone());
        let cwd_s = ws.path.to_string_lossy().into_owned();
        let canon_s = ws_canon.to_string_lossy().into_owned();
        child_ctx.set_trusted("cwd", json!(cwd_s));
        child_ctx.set_trusted("workspace_cwd", json!(cwd_s));
        child_ctx.set_trusted("spawn_cwd", Value::Null);
        let parent_trusted = base.trusted();
        if parent_trusted
            .get("fs_jail_roots")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            child_ctx.set_trusted("fs_jail_roots", json!([canon_s]));
        }
        if parent_trusted
            .get("shell_jail_root")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            child_ctx.set_trusted("shell_jail_root", json!(canon_s));
        }
        child_ctx.set_trusted("workspace_id", json!(ws.id));
        child_ctx.set_trusted("workspace_uri", json!(ws.uri));
        child_ctx.set_trusted("workspace_backend", json!(ws.backend));
    } else if let Some(cwd) = explicit_cwd {
        let cwd_s = cwd.to_string_lossy().into_owned();
        child_ctx.set_trusted("cwd", json!(cwd_s));
        child_ctx.set_trusted("spawn_cwd", json!(cwd_s));
    }
    if let Some(ref m) = spec.model {
        child_ctx.set_trusted("model", json!(m));
    }
    let eff_effort = super::types::clamp_opt_effort(
        spec.effort,
        super::types::read_trusted_effort(&base.trusted())?,
    );
    if let Some(ef) = eff_effort {
        child_ctx.set_trusted("effort", json!(ef.as_str()));
    }
    let eff_token_job = spec.token_job.or_else(|| {
        let inferred = impromptu_core::agent::TokenJob::infer_from_role_or_agent(
            spec.role.as_deref(),
            Some(&spec.principal),
        );
        (inferred != impromptu_core::agent::TokenJob::Other).then_some(inferred)
    });
    if let Some(tj) = eff_token_job {
        child_ctx.set_trusted("token_job", json!(tj.as_str()));
    }
    let eff_peers = super::types::intersect_opt_peers(
        super::types::read_trusted_allowed_peers(&base.trusted())?.as_deref(),
        spec.allowed_peers.as_deref(),
    );
    if let Some(ref ap) = eff_peers {
        child_ctx.set_trusted("allowed_peers", json!(ap));
    }
    if let Some(ref sys) = spec.system_prompt {
        apply_inproc_system_prompt(&mut child_ctx, sys.clone());
    } else if let Some(role_sys) =
        resolve_inproc_role_system_prompt(cfg, spec, base, &child_ctx, options.fork_mode)?
    {
        apply_inproc_system_prompt(&mut child_ctx, role_sys);
    }

    if let Some(ref ext) = cfg.extension {
        ext.attach_inproc_child(&cfg.self_principal, spec, &options, &mut child_ctx, cancel)
            .await?;
    }
    if let Some(ref target_model) = spec.model {
        apply_inproc_child_model(&mut child_ctx, target_model, queue, cancel).await?;
    }
    if options.strip_role_tools {
        apply_inproc_role_tool_stripping(cfg, spec, parent_can_spawn, &mut child_ctx)?;
    }
    if let Some(ref allow) = spec.tools {
        let allow_set: BTreeSet<&str> = allow.iter().map(String::as_str).collect();
        child_ctx.funcs.retain(|f| !f.is_tool() || allow_set.contains(f.name.as_str()));
    }
    if let Some(ref auth) = cfg.inproc_child_authorizer {
        auth(&mut child_ctx, spec)?;
    }
    if options.fork_mode == InprocForkMode::Warm && spec.tools.is_none() {
        install_warm_inproc_tool_guard(&mut child_ctx, spec, &parent_wire_tool_specs);
        pin_inproc_wire_tool_specs(&mut child_ctx, parent_wire_tool_specs);
    }
    // Rebind `oop.tape` last so earlier validation errors cannot leak a per-child plugin handle.
    let effective_cwd = provisioned_workspace.map(|ws| ws.path.as_path()).or(explicit_cwd);
    let child_plugins =
        rebind_inproc_child_tape(base, spec, child_depth, effective_cwd, &mut child_ctx).await?;
    Ok((child_ctx, child_plugins))
}

fn build_inproc_spawn_env(
    cfg: &SpawnConfig,
    spec: &ChildSpec,
    child_depth: u32,
    hook_env: BTreeMap<String, String>,
    ext_env: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env = cfg.default_env.clone();
    for (k, v) in &spec.env {
        env.insert(k.clone(), v.clone());
    }
    for (k, v) in hook_env {
        env.insert(k, v);
    }
    for (k, v) in ext_env {
        env.insert(k, v);
    }
    // Strip store tokens and sensitive credentials: inproc children receive their own Store via
    // `SpawnExtension::attach_inproc_child`, and `spawn_env` is forwarded to shell/oneshot tools.
    env.retain(|k, _| {
        !k.eq_ignore_ascii_case(ENV_STORE_ADMIN_TOKEN)
            && !k.eq_ignore_ascii_case(ENV_STORE_AUTH_TOKEN)
            && !is_sensitive_env_var(k)
    });
    env.insert("IMP_PRINCIPAL".into(), spec.principal.clone());
    env.insert("IMP_AGENT_ID".into(), spec.principal.clone());
    if !spec.principal.trim().is_empty() {
        let session_affinity = env
            .get("IMP_SESSION_ID")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| spec.principal.clone());
        env.entry("IMP_SESSION_ID".into()).or_insert_with(|| session_affinity.clone());
        env.entry(crate::process::ENV_SWARM_AGENT.into()).or_insert(session_affinity);
    }
    env.insert(ENV_PARENT_AGENT_ID.into(), cfg.self_principal.clone());
    env.insert(ENV_SPAWN_DEPTH.into(), child_depth.to_string());
    env
}

fn update_ctx_turn_state(ctx: &mut Context, f: impl FnOnce(&mut TurnState)) {
    let mut st = read_turn_state(ctx);
    f(&mut st);
    write_turn_state(ctx, st);
}

fn pin_inproc_wire_tool_specs(child_ctx: &mut Context, specs: Vec<Value>) {
    child_ctx.extensions.insert(PinnedWireToolSpecs(Arc::new(specs.clone())));
    update_ctx_turn_state(child_ctx, |st| {
        st.tool_specs = specs;
        st.preserve_wire_tool_specs = true;
    });
    mark_tool_specs_explicit(child_ctx);
}

/// Applies `prompt` to `child_ctx` across `SystemPrompt`, `TurnState::system_prompt`, any cached
/// `turn.system_prompt` memory-KV entry, and a leading `role == "system"` message.
pub(crate) fn apply_inproc_system_prompt(child_ctx: &mut Context, prompt: String) {
    child_ctx.extensions.insert(SystemPrompt(prompt.clone()));
    update_ctx_turn_state(child_ctx, |st| st.system_prompt = prompt.clone());
    if child_ctx.memory_kv().contains_key("turn.system_prompt") {
        let mut kv = (**child_ctx.memory_kv()).clone();
        kv.insert("turn.system_prompt".into(), json!(prompt));
        child_ctx.set_memory_kv(kv);
    }
    update_ctx_turn_state(child_ctx, |st| {
        if st.messages.first().is_some_and(|m| m.role == "system") {
            Arc::make_mut(&mut st.messages)[0].content = prompt;
        }
    });
}

fn read_prompt_fields(obj: &Value, label: &str) -> Result<Option<String>, String> {
    let mut parts = Vec::new();
    if let Some(val) = obj.get("system_prompt").filter(|v| !v.is_null()) {
        let s = val
            .as_str()
            .ok_or_else(|| format!("invalid {label}.system_prompt: expected string"))?;
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    }
    if let Some(val) = obj.get("system_prompt_path").filter(|v| !v.is_null()) {
        let raw = val
            .as_str()
            .ok_or_else(|| format!("invalid {label}.system_prompt_path: expected string"))?;
        if let Some(path) = resolve_path(raw) {
            let text = std::fs::read_to_string(&path).map_err(|e| {
                format!("failed to read system_prompt_path '{}': {e}", path.display())
            })?;
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
    }
    Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
}

fn load_root_and_role_prompts(
    cp: &Path,
    role: &str,
) -> Result<(Option<String>, Option<String>), String> {
    let root = load_config_json(cp)?;
    let root_prompt = read_prompt_fields(&root, "config")?;
    if root.get("agents").is_some_and(|v| !v.is_null()) {
        let catalog = crate::agent_types::AgentCatalog::from_config_root(&root, cp)?;
        if let Some(entry) = catalog.lookup_role(Some(role)) {
            if entry.origin == crate::agent_types::AgentEntryOrigin::LegacyRole {
                let rp = match catalog.legacy_role_raw(Some(role)) {
                    Some(raw) => read_prompt_fields(raw, &format!("[roles.{role}]"))?,
                    None => None,
                };
                return Ok((root_prompt, rp));
            }
            if entry.origin == crate::agent_types::AgentEntryOrigin::LegacyPool
                || entry.config.runtime.as_imp().is_none()
            {
                return Ok((root_prompt, None));
            }
            let resolved = catalog
                .resolve_agent(&entry.id, &crate::agent_bundle::BundleResolveOptions::default())?;
            return Ok((root_prompt, resolved.system_prompt));
        }
        return Ok((root_prompt, None));
    }
    let Some(raw_roles) = root.get("roles") else {
        return Ok((root_prompt, None));
    };
    let Some(roles) = raw_roles.as_object() else {
        return Err("invalid config.toml 'roles': expected table".into());
    };
    let role_prompt = match match_role_iter(roles.iter(), Some(role)) {
        Some(entry) => read_prompt_fields(entry, &format!("[roles.{role}]"))?,
        None => None,
    };
    Ok((root_prompt, role_prompt))
}

fn resolve_inproc_role_system_prompt(
    cfg: &SpawnConfig,
    spec: &ChildSpec,
    base: &Context,
    child_ctx: &Context,
    fork_mode: InprocForkMode,
) -> Result<Option<String>, String> {
    let Some(role) = spec.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parent_role = base
        .trusted()
        .get("role")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| (cfg.supervisor.is_none() && cfg.is_lead).then(|| "lead".to_string()));
    if parent_role.as_deref().is_some_and(|pr| pr.eq_ignore_ascii_case(role)) {
        return Ok(None);
    }
    let cfg_path_owned = cfg
        .config_path
        .clone()
        .or_else(|| config_path(&child_ctx.trusted()));
    let (root_prompt, role_prompt) = match cfg_path_owned.as_deref().filter(|p| p.is_file()) {
        Some(cp) => load_root_and_role_prompts(cp, role)?,
        None => (None, None),
    };
    if let Some(rp) = role_prompt {
        let mut out = root_prompt.unwrap_or_default();
        append_system_prompt(&mut out, rp);
        return Ok(Some(out));
    }
    let base_ts = read_turn_state(base);
    let base_sys =
        base.extensions.get::<SystemPrompt>().map(|s| s.0.clone()).unwrap_or_default();
    let parent_has_sys = !base_sys.trim().is_empty()
        || !base_ts.system_prompt.trim().is_empty()
        || base
            .memory_kv()
            .get("turn.system_prompt")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || base_ts.messages.first().is_some_and(|m| m.role == "system");
    if parent_has_sys || root_prompt.is_some() || fork_mode == InprocForkMode::Cold {
        let mut out = root_prompt.unwrap_or_default();
        append_system_prompt(&mut out, format!("Role: {role}."));
        return Ok(Some(out));
    }
    Ok(None)
}

/// Spawns an isolated per-child `tape` plugin instance when the parent `Context` has a live
/// `oop.tape` callback so the child writes its own tape session and records `agent_id = principal`
/// in `traces.db` instead of attributing events to the parent (e.g. `lead`).
async fn rebind_inproc_child_tape(
    base: &Context,
    spec: &ChildSpec,
    child_depth: u32,
    effective_cwd: Option<&Path>,
    child_ctx: &mut Context,
) -> Result<Option<ChildPluginsShutdown>, String> {
    const TAPE_PLUGIN: &str = "tape";
    const TAPE_FUNC: &str = "oop.tape";
    if !child_ctx.funcs.iter().any(|f| f.name == TAPE_FUNC) {
        return Ok(None);
    }
    let Some(mut tape_spec) = base
        .extensions
        .get::<InstalledPluginSpecs>()
        .and_then(|s| s.spec_snapshot(TAPE_PLUGIN))
        .or_else(|| {
            base.extensions.get::<Arc<dyn RuntimeExecPlugins>>().and_then(|exec| {
                exec.mounted_slots().iter().find_map(|slot| {
                    (slot.enabled
                        && slot.spec.name == TAPE_PLUGIN
                        && exec
                            .slot_status(&slot.slot_name)
                            .is_none_or(|st| st.state != SlotLifecycleState::Shutdown))
                    .then(|| slot.spec.clone())
                })
            })
        })
    else {
        return Ok(None);
    };
    if !tape_spec.allow_in_subagent
        || (!tape_spec.groups.is_empty() && !tape_spec.has_any_enabled_group())
    {
        return Ok(None);
    }
    tape_spec.host.principal = Some(spec.principal.clone());
    tape_spec.host.is_subagent = true;
    tape_spec.host.spawn_depth = child_depth as usize;
    tape_spec.host.trace_id = spec
        .meta
        .get("trace_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref m) = spec.model {
        tape_spec.host.model = Some(m.clone());
        tape_spec.env.insert("IMP_TAPE_MODEL".into(), m.clone());
    }
    if let Some(cwd) = effective_cwd {
        tape_spec.host.cwd = Some(cwd.to_path_buf());
    }
    tape_spec.env.insert("IMP_PRINCIPAL".into(), spec.principal.clone());
    tape_spec.env.insert("IMP_AGENT_ID".into(), spec.principal.clone());
    if tape_spec.config.is_null() {
        tape_spec.config = json!({});
    }
    let resume_target = extract_extra_arg_value(&spec.extra_args, "--resume");
    if let Some(obj) = tape_spec.config.as_object_mut() {
        obj.insert("session".into(), json!(&spec.principal));
        obj.insert("prune".into(), json!(false));
        for key in ["resume", "fork", "tape_path", "mode", "restore_on_turn_start"] {
            obj.remove(key);
        }
        if let Some(target) = resume_target {
            obj.insert("resume".into(), json!(target));
        } else {
            obj.insert("restore_on_turn_start".into(), json!(false));
        }
    }
    let bridge = base
        .extensions
        .get::<RuntimeBridgeFactory>()
        .map(|make| make())
        .unwrap_or_else(|| Arc::new(DefaultRuntimeBridge));
    let mut exec = ExecPlugins::new(vec![tape_spec], bridge)
        .with_agent_id(&spec.principal)
        .with_subagent(true);
    exec.prepare().await?;
    let reload = exec.reload_handle();
    child_ctx.funcs.retain(|f| f.name != TAPE_FUNC);
    exec.register(child_ctx);
    Ok(Some(Box::new(move || Box::pin(async move { reload.shutdown_all().await }))))
}

fn extract_extra_arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let mut it = args.iter();
    let mut found = None;
    while let Some(arg) = it.next() {
        if arg == flag {
            found = it.next().map(String::as_str).map(str::trim).filter(|s| !s.is_empty());
        } else if let Some(rest) = arg.strip_prefix(flag).and_then(|s| s.strip_prefix('=')) {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                found = Some(trimmed);
            }
        }
    }
    found
}

fn install_warm_inproc_tool_guard(
    child_ctx: &mut Context,
    spec: &ChildSpec,
    parent_wire_tool_specs: &[Value],
) {
    let kept_tools: BTreeSet<String> = child_ctx
        .funcs
        .iter()
        .filter(|f| f.is_tool() && !f.name.is_empty())
        .map(|f| f.name.clone())
        .collect();
    let restricted: BTreeSet<String> = parent_wire_tool_specs
        .iter()
        .filter_map(|v| v.get("name").and_then(Value::as_str))
        .map(str::trim)
        .filter(|n| !n.is_empty() && !kept_tools.contains(*n))
        .map(str::to_string)
        .collect();
    child_ctx.funcs.retain(|f| f.name != "inproc.warm_tool_guard");
    if restricted.is_empty() {
        return;
    }
    let principal = spec.principal.clone();
    let role_desc = spec
        .role
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("child")
        .to_string();
    let restricted = Arc::new(restricted);
    child_ctx.func(
        impromptu_core::Func::on("inproc.warm_tool_guard", ["tool.call"], move |inp, _| {
            let restricted = Arc::clone(&restricted);
            let principal = principal.clone();
            let role_desc = role_desc.clone();
            async move {
                if let Some(name) =
                    inp.event.payload.get("name").and_then(Value::as_str).map(str::trim)
                {
                    if restricted.contains(name) {
                        return Err(format!(
                            "tool '{name}' is restricted for role '{role_desc}' in warm inproc fork '{principal}'"
                        ));
                    }
                }
                Ok(impromptu_core::Output::default())
            }
        })
        .with_priority(i32::MIN),
    );
}

/// Resets an `inproc://` child `Context` for `InprocForkMode::Cold`: clears inherited conversation
/// messages, prompt-cache continuity key, and per-turn counters while keeping warm provider/model
/// connections, system prompt, tools, and registered plugins.
fn reset_child_context_cold(child_ctx: &mut Context) {
    let preserved_trusted = child_ctx.trusted();
    update_ctx_turn_state(child_ctx, |st| {
        st.turns = 0;
        st.shutting_down = false;
        st.preserve_wire_tool_specs = false;
        st.messages = Arc::default();
        st.plugin_state.clear();
    });
    let _ = child_ctx.extensions.remove::<PinnedWireToolSpecs>();
    let mut clean_kv = BTreeMap::new();
    if let Some(sys) = child_ctx.memory_kv().get("turn.system_prompt").cloned() {
        clean_kv.insert("turn.system_prompt".into(), sys);
    }
    child_ctx.set_memory_kv(clean_kv);
    for (k, v) in preserved_trusted.iter() {
        if !matches!(k.as_str(), "prompt_cache_key" | "tape_forked_from") {
            child_ctx.set_trusted(k.clone(), v.clone());
        }
    }
}

/// Enforces child-role tool scoping when `InprocOptions::strip_role_tools` is `true` (default).
fn apply_inproc_role_tool_stripping(
    cfg: &SpawnConfig,
    spec: &ChildSpec,
    parent_can_spawn: bool,
    child_ctx: &mut Context,
) -> Result<(), String> {
    use allows_tool_patterns as matches_pat;

    let role = spec.role.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let cfg_path_owned = cfg
        .config_path
        .clone()
        .or_else(|| config_path(&child_ctx.trusted()));
    let cfg_file = cfg_path_owned.as_deref().filter(|p| p.is_file());

    let mut explicit_sup_allow: BTreeSet<&'static str> = BTreeSet::new();
    let mut sup_deny: BTreeSet<&'static str> = BTreeSet::new();

    if let Some(r) = role {
        if let Some(allow_list) = match_role_entry(&cfg.role_tools, Some(r))
        {
            let non_wild: Vec<String> =
                allow_list.iter().filter(|p| p.trim() != "*").cloned().collect();
            if !non_wild.is_empty() {
                for st in SUPERVISOR_TOOL_NAMES {
                    if matches_pat(&non_wild, st) {
                        explicit_sup_allow.insert(st);
                    }
                }
            }
            child_ctx.funcs.retain(|f| !f.is_tool() || matches_pat(allow_list, &f.name));
        }
    }

    let hook = child_ctx.extensions.get::<Arc<dyn RolePolicyHook>>();
    let role_filter = if let Some(hook) = hook {
        if cfg_file.is_some() || role.is_some() {
            hook.load_and_install_role_policy(child_ctx, cfg_file, role)?
        } else {
            None
        }
    } else if let Some(cp) = cfg_file {
        load_role_allow_deny_from_config(cp, role)?
    } else {
        None
    };
    if let Some(rp) = role_filter {
        if !rp.allow.is_empty() {
            let non_wild: Vec<String> =
                rp.allow.iter().filter(|p| p.trim() != "*").cloned().collect();
            if !non_wild.is_empty() {
                for st in SUPERVISOR_TOOL_NAMES {
                    if matches_pat(&non_wild, st) {
                        explicit_sup_allow.insert(st);
                    }
                }
            }
            child_ctx.funcs.retain(|f| !f.is_tool() || matches_pat(&rp.allow, &f.name));
        }
        if !rp.deny.is_empty() {
            for st in SUPERVISOR_TOOL_NAMES {
                if matches_pat(&rp.deny, st) {
                    sup_deny.insert(st);
                }
            }
            child_ctx.funcs.retain(|f| !f.is_tool() || !matches_pat(&rp.deny, &f.name));
        }
    }

    let child_can_spawn =
        super::types::SupervisorConfig::resolve_for_child_role(cfg_file, role)?.can_spawn;
    if !child_can_spawn && (parent_can_spawn || role.is_some()) {
        child_ctx.funcs.retain(|f| {
            if !f.is_tool() || !SUPERVISOR_TOOL_NAMES.contains(&f.name.as_str()) {
                return true;
            }
            explicit_sup_allow.contains(f.name.as_str()) && !sup_deny.contains(f.name.as_str())
        });
    }
    Ok(())
}

fn load_role_allow_deny_from_config(
    cp: &std::path::Path,
    role: Option<&str>,
) -> Result<Option<RoleToolFilter>, String> {
    let root = load_config_json(cp)?;
    let owned_tp: Option<Value> = if root.get("agents").is_some_and(|v| !v.is_null()) {
        let catalog = crate::agent_types::AgentCatalog::from_config_root(&root, cp)?;
        let Some(entry) = catalog.lookup_role(role) else {
            return Ok(None);
        };
        if entry.origin == crate::agent_types::AgentEntryOrigin::LegacyRole {
            catalog.legacy_role_raw(role).and_then(|e| e.get("tool_policy")).cloned()
        } else if entry.config.runtime.as_imp().is_some() {
            catalog
                .resolve_agent(&entry.id, &crate::agent_bundle::BundleResolveOptions::default())?
                .tool_policy
        } else {
            None
        }
    } else {
        let Some(raw_roles) = root.get("roles") else {
            return Ok(None);
        };
        let Some(roles) = raw_roles.as_object() else {
            return Err("invalid config.toml 'roles': expected table".into());
        };
        let Some(entry) = match_role_iter(roles.iter(), role) else {
            return Ok(None);
        };
        entry.get("tool_policy").cloned()
    };
    let Some(raw_tp) = owned_tp.as_ref() else {
        return Ok(None);
    };
    let Some(tp) = raw_tp.as_object() else {
        return Err(format!("invalid role '{}' tool_policy: expected table", role.unwrap_or("")));
    };
    for key in tp.keys() {
        if !matches!(key.as_str(), "allow" | "deny") {
            return Err(format!(
                "role '{}' tool_policy key '{key}' cannot be enforced without RolePolicyHook",
                role.unwrap_or("")
            ));
        }
    }
    let parse_str_list = |k: &str| -> Result<Vec<String>, String> {
        let Some(val) = tp.get(k) else {
            return Ok(Vec::new());
        };
        let Some(arr) = val.as_array() else {
            return Err(format!(
                "invalid role '{}' tool_policy.{k}: expected array of strings",
                role.unwrap_or("")
            ));
        };
        arr.iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    format!(
                        "invalid role '{}' tool_policy.{k}: expected string elements",
                        role.unwrap_or("")
                    )
                })
            })
            .collect()
    };
    Ok(Some(RoleToolFilter {
        allow: parse_str_list("allow")?,
        deny: parse_str_list("deny")?,
    }))
}

pub(super) fn caller_principal_from_ctx(ctx: Option<&Context>) -> Option<String> {
    ctx.and_then(caller_principal_from_ctx_ref)
}

pub(super) fn caller_principal_from_ctx_ref(ctx: &Context) -> Option<String> {
    let trusted = ctx.trusted();
    trusted
        .get("spawn_id")
        .or_else(|| trusted.get("principal"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.strip_prefix("agent:").unwrap_or(s).to_string())
}

pub(super) fn ctx_spawn_depth(ctx: &Context) -> Option<u32> {
    ctx.trusted().get("spawn_depth").and_then(Value::as_u64).and_then(|d| u32::try_from(d).ok())
}

fn resolve_canonical_containment_path(path: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                let _ = normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let mut tail = Vec::new();
    let mut cur = normalized.as_path();
    while !cur.exists() {
        let Some(name) = cur.file_name() else { break };
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else { break };
        cur = parent;
    }
    let mut base = std::fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    base
}

/// Enforces that an explicit `spec.cwd` or `workspace.source_cwd` cannot escape the active
/// `SafeFs` `jail_roots` (`trusted["fs_jail_roots"]`) or `SafeShell` `root_dir`
/// (`trusted["shell_jail_root"]`) of `parent_ctx`.
pub(super) fn enforce_parent_jail_containment(
    parent_ctx: Option<&Context>,
    label: &str,
    path: &Path,
) -> Result<(), String> {
    let Some(ctx) = parent_ctx else {
        return Ok(());
    };
    let trusted = ctx.trusted();
    let fs_roots: Vec<PathBuf> = trusted
        .get("fs_jail_roots")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| resolve_canonical_containment_path(Path::new(s)))
                .collect()
        })
        .unwrap_or_default();
    let shell_root: Option<PathBuf> = trusted
        .get("shell_jail_root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| resolve_canonical_containment_path(Path::new(s)));
    if fs_roots.is_empty() && shell_root.is_none() {
        return Ok(());
    }
    let resolved = resolve_canonical_containment_path(path);
    if !fs_roots.is_empty() && !fs_roots.iter().any(|r| resolved.starts_with(r)) {
        return Err(format!(
            "{label} '{}' escapes parent filesystem jail ({})",
            path.display(),
            fs_roots[0].display()
        ));
    }
    if let Some(ref sr) = shell_root {
        if !resolved.starts_with(sr) {
            return Err(format!(
                "{label} '{}' escapes parent shell jail ({})",
                path.display(),
                sr.display()
            ));
        }
    }
    Ok(())
}

async fn apply_inproc_child_model(
    child_ctx: &mut Context,
    target_model: &str,
    queue: &EventQueue,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let target = target_model.trim();
    if target.is_empty() {
        return Ok(());
    }
    let has_swap_handler =
        child_ctx.funcs.iter().any(|f| !f.is_tool() && matches_event(&f.on, "model.swap"));
    if !has_swap_handler {
        if let Some(slot) = child_ctx.extensions.get::<ActiveModelSlot>() {
            slot.set(Some(target.to_string()));
        }
        return Ok(());
    }
    let slot = child_ctx.extensions.get::<ActiveModelSlot>();
    let current_id = slot.as_ref().and_then(|s| s.get()).or_else(|| {
        read_turn_state(child_ctx)
            .plugin_state
            .get("model_hint")
            .and_then(|v| v.as_str().or_else(|| v.get("model").and_then(Value::as_str)))
            .map(str::to_string)
    });
    if current_id.as_deref() == Some(target) {
        if let Some(slot) = slot.as_ref().filter(|s| s.get().is_none()) {
            slot.set(Some(target.to_string()));
        }
        return Ok(());
    }
    let ev = Event::new("model.swap", json!({ "model": target, "reason": "inproc_spawn" }))
        .with_meta(json!({ "trusted_swap": true }));
    let seq = read_turn_state(child_ctx).turns;
    dispatch_inproc_turn_event(child_ctx, ev, seq, queue, cancel).await.map_err(
        |(func, reason)| format!("inproc model swap to '{target}' failed ({func}): {reason}"),
    )?;
    if let Some(slot) = slot.as_ref().filter(|s| s.get().is_none()) {
        slot.set(Some(target.to_string()));
    }
    Ok(())
}

/// Dispatches a supervisor-initiated turn lifecycle/policy event (`model.swap`, `tool.call`) on
/// `ctx`, committing ordered [`TurnDirective`] mutations and state patches without linking
/// `impromptu_turn`.
///
/// Intentional deltas vs `packages/turn`'s in-loop dispatcher (none apply to `model.swap` /
/// supervisor workspace calls): scoped `ChunkSink` emits and deferred `pending_trace_turn_store`
/// writes are not active outside a model-streaming turn, and any per-step `ToolOutputDirective` or
/// `StepDecision` is stripped (`StepDecision::Fail` surfaces as `Err`) before applying mutations.
pub(super) async fn dispatch_inproc_turn_event(
    ctx: &mut Context,
    ev: Event,
    seq: u64,
    queue: &EventQueue,
    cancel: &CancellationToken,
) -> Result<(), (String, String)> {
    use impromptu_core::agent::model::StepDecision;

    if !ctx.has_state() {
        ctx.enable_memory_state();
    }
    let mut pre_state = read_turn_state(ctx);
    let pre_keys: BTreeSet<String> = pre_state.plugin_state.keys().cloned().collect();
    let mut ordered = TurnDirective::default();
    let mut committed: BTreeMap<String, Option<Value>> = BTreeMap::new();
    let auth_ctx = light_turn_snapshot(ctx, cancel);
    let res = scope_tool_auth_context(
        auth_ctx,
        ctx.dispatch_event_with(ev, seq, queue, cancel, |_, out| {
            let mut dir =
                out.extensions.get::<TurnDirective>().map(|d| (*d).clone()).unwrap_or_default();
            if !out.state_patch.is_empty() {
                dir.mutations.push(TurnMutation::StatePatch(out.state_patch.clone()));
            }
            if !dir.is_noop() {
                ordered = TurnDirective::merge(&ordered, &dir);
            }
            for (k, v) in &out.state_patch {
                committed.insert(k.clone(), v.clone());
            }
        }),
    )
    .await;
    let _ = res?;
    let _ = ctx.extensions.remove::<TurnDirective>();
    let _ = ctx.extensions.remove::<impromptu_core::tool::ToolOutputDirective>();
    let fail_reason = match ordered.decision.take() {
        Some(StepDecision::Fail { reason }) => {
            Some(reason.unwrap_or_else(|| "turn failed".to_string()))
        }
        _ => None,
    };
    if ordered.is_noop() && committed.is_empty() {
        if let Some(reason) = fail_reason {
            return Err(("turn.directive".to_string(), reason));
        }
        return Ok(());
    }
    let kv_diff = ordered.apply_to(&mut pre_state);
    let mut pending: BTreeMap<String, Option<Value>> = BTreeMap::new();
    for (k, v) in kv_diff {
        if committed.get(&k) == Some(&v) {
            continue;
        }
        if v.is_none()
            && !pre_keys.contains(&k)
            && !committed.get(&k).is_some_and(Option::is_some)
        {
            continue;
        }
        pending.insert(k, v);
    }
    if !pending.is_empty() {
        ctx.apply_state_patch(pending.clone())
            .await
            .map_err(|e| ("turn.directive".to_string(), e))?;
    }
    if let Some(opt) = pending.get("model_hint").or_else(|| committed.get("model_hint")) {
        if let Some(slot) = ctx.extensions.get::<ActiveModelSlot>() {
            match opt.as_ref() {
                Some(v) => {
                    if let Some(m) = v
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        slot.set(Some(m.to_string()));
                    }
                }
                None => slot.set(None),
            }
        }
    }
    if !ctx.has_external_state() && ctx.has_state() {
        pre_state.plugin_state = (**ctx.memory_kv()).clone();
    }
    write_turn_state(ctx, pre_state);
    if let Some(reason) = fail_reason {
        return Err(("turn.directive".to_string(), reason));
    }
    Ok(())
}

async fn run_inproc_loop(
    ctx: Context,
    queue: EventQueue,
    cancel: CancellationToken,
    parent_id: String,
    self_id: String,
    keep_alive: bool,
) -> Result<(), String> {
    if ctx.run_driver().is_some() {
        run_inproc_driver_loop(ctx, queue, cancel, parent_id, self_id, keep_alive).await
    } else {
        run_inproc_direct_loop(ctx, queue, cancel, keep_alive).await
    }
}

async fn run_inproc_driver_loop(
    mut ctx: Context,
    queue: EventQueue,
    cancel: CancellationToken,
    parent_id: String,
    self_id: String,
    keep_alive: bool,
) -> Result<(), String> {
    let parent_target = format!("agent://{parent_id}");
    let oneshot_done = Arc::new(tokio::sync::Notify::new());
    let oneshot_sig = Arc::clone(&oneshot_done);
    ctx.func(Func::on("spawn.inproc_reply", ["turn.done"], move |inp: Input, _| {
        let reply_self = self_id.clone();
        let reply_parent = parent_id.clone();
        let reply_target = parent_target.clone();
        let oneshot_sig = Arc::clone(&oneshot_sig);
        async move {
            let status = inp.event.payload.get("status").and_then(Value::as_str);
            if status != Some("completed") {
                oneshot_sig.notify_one();
                return Ok(Output::default());
            }
            let reply_text = inp
                .event
                .payload
                .get("final_text")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    inp.ctx.as_ref().and_then(|c| {
                        read_turn_state(c)
                            .messages
                            .iter()
                            .rev()
                            .find_map(|m| (m.role == "assistant").then(|| m.content.clone()))
                    })
                })
                .unwrap_or_default();
            if let Some(ref c) = inp.ctx {
                let _ = c
                    .emit(
                        Event::new(
                            EVENT_AGENT_REPLY,
                            json!({
                                "from": reply_self,
                                "to": reply_parent,
                                "text": reply_text,
                            }),
                        ),
                        Some(&[reply_target.as_str()]),
                    )
                    .await;
            }
            oneshot_sig.notify_one();
            Ok(Output::default())
        }
    }));

    let inbox = queue.clone();
    let child_stop = cancel.clone();
    ctx.source(move |sink, stop| {
        let inbox = inbox.clone();
        let child_stop = child_stop.clone();
        let oneshot_done = Arc::clone(&oneshot_done);
        async move {
            loop {
                let ev = loop {
                    let notified = inbox.notified();
                    if let Some(ev) = inbox.try_pop() {
                        break ev;
                    }
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = child_stop.cancelled() => return,
                        _ = notified => {}
                    }
                };
                if matches!(ev.kind.as_str(), "app.shutdown" | "shutdown") {
                    sink.push(Event::new("shutdown", Value::Null));
                    return;
                }
                let driver_ev = normalize_inproc_driver_event(ev);
                let ends_after = !keep_alive
                    && driver_ev.payload["turn"]
                        .as_bool()
                        .unwrap_or(matches!(driver_ev.kind.as_str(), "external" | "steer"));
                let turn_finished = oneshot_done.notified();
                sink.push(driver_ev);
                if ends_after {
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = child_stop.cancelled() => return,
                        _ = turn_finished => {}
                    }
                    sink.push(Event::new("shutdown", Value::Null));
                    return;
                }
            }
        }
    });
    ctx.event_queue = Some(EventQueue::default());
    ctx.cancel = cancel;
    let _ = ctx.run().await?;
    Ok(())
}

fn normalize_inproc_driver_event(ev: Event) -> Event {
    if ev.kind != "external"
        && ev.kind != "interrupt"
        && ev.kind != "turn.steer"
        && ev.kind != "steer"
        && ev.payload.get("text").and_then(Value::as_str).is_some()
    {
        let text = ev.payload.get("text").and_then(Value::as_str).unwrap_or_default();
        Event::new(
            "external",
            json!({
                "source": "spawn",
                "event": ev.kind,
                "from": ev.payload.get("from").cloned().unwrap_or(Value::Null),
                "text": text,
            }),
        )
    } else {
        ev
    }
}

async fn run_inproc_direct_loop(
    mut ctx: Context,
    queue: EventQueue,
    cancel: CancellationToken,
    keep_alive: bool,
) -> Result<(), String> {
    ctx.event_queue = Some(queue.clone());
    let mut seq = 0u64;
    loop {
        let ev = loop {
            let notified = queue.notified();
            if let Some(ev) = queue.try_pop() {
                break ev;
            }
            tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                _ = notified => {}
            }
        };
        if matches!(ev.kind.as_str(), "app.shutdown" | "shutdown") {
            return Ok(());
        }
        seq += 1;
        ctx.emit_router().attach(queue.clone(), cancel.child_token());
        let res = ctx.dispatch_event(ev, seq, &queue, &cancel).await;
        ctx.emit_router().detach();
        if let Err((_func, reason)) = res {
            return Err(reason);
        }
        if !keep_alive && !queue.has_pending(|_| true) {
            return Ok(());
        }
    }
}
