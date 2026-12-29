//! Store context, role system prompts, swarm supervisor/bridge, and net client wiring.

use crate::event_router::{load_net_config_from_path, wire_client, EventRouter};
use crate::widgets::is_ui_enabled;
use crate::{AgentCli, EngineCommand};
use crate::runtime::{
    default_state_dir, is_child_agent_process, resolve_config_path, resolve_path, try_load_config,
};
use impromptu_core::pkg::runtime::{
    append_system_prompt, config_path, match_role_entry, opt_trimmed,
};
use impromptu_core::plugin::{LayoutDescriptor, ModelDecl, TableDecl, WidgetDescriptor};
use impromptu_core::{lock_or_recover, Context, Func, Output};
use impromptu_models::PluginModel;
use impromptu_services::plugin_bridge::StorePluginBridge;
use impromptu_services::services::AgentServices;
use impromptu_store::StoreConfig;
use impromptu_swarm::{
    agent_list, attach_error_escalation, depth_from_env, parent_from_env, register_agent_spec,
    strip_agent_prefix, touch_actor_heartbeat_online_if, wire_store_agent_lifecycle, ActorBridge,
    ActorBridgeConfig, ErrorRelay, Spawn, SpawnConfig, SpawnLimits, StoreAgentSpec,
    StoreWireResult, StoreWiringOpts, MAX_CHILDREN_PER_PARENT, MAX_SPAWN_DEPTH,
};
use impromptu_turn::ContextTurnExt;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const DEFAULT_AGENT_SYSTEM_PROMPT: &str = "\
You are a concise, thorough autonomous agent. Follow these operating habits:
- Search before reading: use `glob` to locate files and `grep` to find symbols, definitions, and callers before calling `read_file`. Avoid sequential small-window `read_file` scans; if `read_file` truncates and reports `total_lines` / `next_offset`, either jump directly to the target `offset` or narrow with `grep`.
- Batch independent calls in parallel: issue independent `glob`, `grep`, and `read_file` calls together in a single turn instead of serial round trips.
- Keep searches and commands bounded: always pass the narrowest target subdirectory in `path` for `glob` and `grep` (avoid `.` or broad top-level directories in large repositories), scope with `glob` and `limit`, and bound recursive scans or output in `run_shell_command`.
- Prove every claim: cite only file paths, symbols, and command results you directly observed. After code or config changes, run the project's build/test/lint checks and report observed outcomes.
- Complete read-only analysis and research: before finalizing an inspection, audit, or research answer, check off every requested item, field, symbol, edge case, and supporting citation/proof so nothing is omitted.
- Discover deferred tools on demand: secondary workspace, store/graph, task, cron, MCP, knowledge, feedback, and elevation tools are available via `tool_search` and executed via `tool_execute`.";

#[derive(Default)]
pub(crate) struct OopWireState {
    pub(crate) has_bg: bool,
    pub(crate) slot: Arc<StorePluginBridge>,
    pub(crate) tables: Vec<(String, Vec<TableDecl>)>,
    pub(crate) widgets: Vec<WidgetDescriptor>,
    pub(crate) layouts: Vec<LayoutDescriptor>,
    pub(crate) models: Vec<(String, ModelDecl, PluginModel)>,
}

fn read_prompt(sp: Option<&str>, path: Option<&str>) -> Result<Option<String>, String> {
    let f = path
        .and_then(resolve_path)
        .map(|q| impromptu_swarm::read_agent_prompt_file(&q))
        .transpose()?;
    let ps: Vec<_> =
        [sp, f.as_deref()].into_iter().flatten().map(str::trim).filter(|s| !s.is_empty()).collect();
    Ok((!ps.is_empty()).then(|| ps.join("\n\n")))
}

fn role_map(root: &Value, p: &Path) -> Result<BTreeMap<String, Value>, String> {
    match root.get("roles") {
        None => Ok(BTreeMap::new()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [roles] in {}: {e}", p.display())),
    }
}

fn resolve_active_agent(
    catalog: &impromptu_swarm::AgentCatalog,
    id: &impromptu_swarm::AgentTypeId,
) -> Result<impromptu_swarm::ResolvedAgentType, String> {
    let opts = impromptu_swarm::BundleResolveOptions::with_default_operator_overlay();
    catalog.resolve_active_agent(id, &opts)
}

/// Thin wiring bridge resolving `RoleToolPolicyConfig` for the active `AgentTypeId` across
/// `[agents.<id>]` bundles, overlays, active deployment narrowing, and legacy `[roles.*]`.
pub(crate) fn load_effective_tool_policy(
    cfg: Option<&Path>,
    role: Option<&str>,
) -> Result<Option<impromptu_services::RoleToolPolicyConfig>, String> {
    let base = impromptu_services::load_role_tool_policy_from_path(cfg, role)?;
    let Some(p) = resolve_config_path(cfg).filter(|p| p.is_file()) else {
        return Ok(base);
    };
    let root: Value = try_load_config(&p)?;
    if root.get("agents").is_none_or(Value::is_null)
        && root.get("deploy").is_none_or(Value::is_null)
    {
        return Ok(base);
    }
    let catalog = impromptu_swarm::AgentCatalog::from_config_root(&root, &p)?;
    let Some(entry) = catalog.lookup_role(role) else {
        return Ok(base);
    };
    if entry.is_legacy() || entry.config.runtime.as_imp().is_none() {
        return Ok(base);
    }
    let resolved = resolve_active_agent(&catalog, &entry.id)?;
    let Some(ref tp) = resolved.tool_policy else {
        return Ok(base);
    };
    impromptu_services::parse_role_tool_policy_value(
        tp,
        &format!("[agents.{}].tool_policy in {}", entry.id, p.display()),
    )
    .map(Some)
}

pub fn wire_store_agent_context(
    ctx: &mut Context,
    cfg: Option<&Path>,
    cli_model: Option<&str>,
    cli_role: Option<&str>,
    cli_principal: Option<&str>,
    opts: StoreWiringOpts<'_>,
) -> Result<StoreWireResult, String> {
    let cfg_p = cfg
        .map(Path::to_path_buf)
        .or_else(|| opts.cfg_path.map(Path::to_path_buf))
        .or_else(|| config_path(&ctx.trusted()));
    let mut role_wt = Vec::new();
    let mut fb_m = None;
    if let Some(p) = cfg_p.as_deref().filter(|p| p.exists()) {
        let root: Value = try_load_config(p)?;
        if let Some(t) =
            read_prompt(root["system_prompt"].as_str(), root["system_prompt_path"].as_str())?
        {
            let mut sp = ctx.system_prompt();
            append_system_prompt(&mut sp, t);
            ctx.set_system_prompt(sp);
        }
        let pre_role = opts.role.or(cli_role).and_then(|s| opt_trimmed(Some(s)));
        let cfg_store = StoreConfig::load_from_path(Some(p))?;
        let eff_role = pre_role.or_else(|| opt_trimmed(cfg_store.role.as_deref())).or_else(|| {
            cfg_store
                .attachments
                .iter()
                .find(|a| a.primary)
                .or_else(|| cfg_store.attachments.first())
                .and_then(|a| opt_trimmed(a.role.as_deref()))
        });
        let (mut role_m, swarm_m) =
            impromptu_swarm::resolve_agent_and_swarm_models(&root, p, eff_role.as_deref())?;
        let catalog = impromptu_swarm::AgentCatalog::from_config_root(&root, p)?;
        let roles = role_map(&root, p)?;
        for c in roles.values() {
            let _ = read_prompt(c["system_prompt"].as_str(), c["system_prompt_path"].as_str())?;
        }
        if let Some(entry) = catalog.lookup_role(eff_role.as_deref()) {
            if entry.origin == impromptu_swarm::AgentEntryOrigin::LegacyRole {
                if let Some(rc) = match_role_entry(&roles, eff_role.as_deref()) {
                    if let Some(t) = read_prompt(
                        rc["system_prompt"].as_str(),
                        rc["system_prompt_path"].as_str(),
                    )? {
                        let mut sp = ctx.system_prompt();
                        append_system_prompt(&mut sp, t);
                        ctx.set_system_prompt(sp);
                    }
                    if let Some(arr) = rc["watch_targets"].as_array() {
                        role_wt.extend(arr.iter().filter_map(|v| v.as_str().map(str::to_string)));
                    }
                }
            } else if !entry.is_legacy() && entry.config.runtime.as_imp().is_some() {
                let resolved = resolve_active_agent(&catalog, &entry.id)?;
                if let Some(t) = resolved.system_prompt {
                    let mut sp = ctx.system_prompt();
                    append_system_prompt(&mut sp, t);
                    ctx.set_system_prompt(sp);
                }
                if let Some(arr) = resolved.config.get("watch_targets").and_then(Value::as_array) {
                    role_wt.extend(arr.iter().filter_map(|v| v.as_str().map(str::to_string)));
                }
                if let Some(m) = opt_trimmed(resolved.config.get("model").and_then(Value::as_str)) {
                    role_m = Some(m);
                }
            }
        }
        fb_m = role_m.or(swarm_m).or_else(|| opt_trimmed(root["models"]["default"].as_str()));

        let bounds = impromptu_swarm::resolve_role_spawn_bounds(&root, p, eff_role.as_deref())?;
        let existing_effort = impromptu_swarm::read_trusted_effort(&ctx.trusted())?;
        if let Some(ef) = impromptu_swarm::clamp_opt_effort(bounds.effort, existing_effort) {
            ctx.set_trusted("effort", json!(ef.as_str()));
        }
        if !ctx.trusted().contains_key("token_job") {
            if let Some(tj) = bounds.token_job {
                ctx.set_trusted("token_job", json!(tj.as_str()));
            }
        }
        let existing_peers = impromptu_swarm::read_trusted_allowed_peers(&ctx.trusted())?;
        if let Some(ref ap) = impromptu_swarm::intersect_opt_peers(
            existing_peers.as_deref(),
            bounds.allowed_peers.as_deref(),
        ) {
            ctx.set_trusted("allowed_peers", json!(ap));
        }
    }
    let mut merged_wt = role_wt;
    merged_wt.extend(opts.watch_targets.iter().cloned());
    let reg_spec = opts.register_spec.clone();
    let store_host: Arc<dyn impromptu_swarm::SwarmStoreHost> = if let Some(h) = opts.store_host.clone() {
        h
    } else if let Some(h) = ctx.extensions.get::<Arc<dyn impromptu_swarm::SwarmStoreHost>>() {
        Arc::clone(&h)
    } else if let Some(raw_scope) = ctx.trusted().get(crate::scope_binding::TRUSTED_SCOPE_ID) {
        let scope_str = raw_scope.as_str().ok_or_else(|| {
            "permission denied: trusted scope_id must be a canonical string".to_string()
        })?;
        let spec = crate::scope_binding::TurnScopeSpec::for_scope(scope_str)?;
        let secret = crate::scope_binding::resolve_store_scope_secret(
            crate::scope_binding::ScopeSecretLookup {
                store_path: opts.store_override,
                store_socket: opts.store_socket,
                ..Default::default()
            },
        )?
        .map_or_else(crate::scope_binding::ScopeSigningSecret::generate_ephemeral, Ok)?;
        let scoped: Arc<dyn impromptu_swarm::SwarmStoreHost> =
            crate::swarm_store_host::ScopedSwarmStoreHost::for_spec(spec, secret);
        ctx.extensions.insert(Arc::clone(&scoped));
        ctx.extensions.insert(crate::scoped_services_turn_host());
        scoped
    } else {
        crate::swarm_store_host::default_swarm_store_host()
    };
    if !ctx
        .extensions
        .contains::<Arc<dyn impromptu_services::services::ServicesTurnHost>>()
    {
        ctx.extensions.insert(crate::default_services_turn_host());
    }
    let mut w = wire_store_agent_lifecycle(
        ctx,
        StoreWiringOpts { watch_targets: &merged_wt, store_host: Some(store_host), ..opts },
    )?;
    if let Some(r) = opt_trimmed(w.resolved_role.as_deref().or(cli_role)) {
        w.resolved_role = Some(r.clone());
        ctx.set_trusted("role", r.as_str());
    }
    if let Some(p) = opt_trimmed(cli_principal).or_else(|| w.effective_principal.clone()) {
        ctx.set_trusted("principal", p.as_str());
    }
    if let Some(sp) = w.resolved_store_path.as_deref() {
        ctx.set_trusted("store_path", sp.to_string_lossy().as_ref());
    }
    let store_rbac = impromptu_services::Rbac::from_config_path(cfg_p.as_deref())?;
    let is_child = is_child_agent_process(&ctx.trusted());
    #[cfg(feature = "pkg-cos")]
    let mut cos_reload_targets: Vec<(impromptu_store::Store, String)> = Vec::new();
    for ws in &w.stores {
        let host_st = crate::swarm_store_host::recover_host_swarm_store(&ws.store);
        if host_st.hooks().is_some() {
            host_st
                .mutate_hook_context(|hctx| impromptu_core::Plugin::register(&store_rbac, hctx))?;
            crate::builtins::configure_builtin_store_schemas(&host_st, cfg_p.as_deref())?;
        }
        AgentServices::ensure_store_tables(&host_st)?;
        #[cfg(feature = "pkg-cos")]
        if !is_child && host_st.scope_token().is_none() {
            let actor = if host_st.hooks().is_some() {
                impromptu_core::state::STORE_PRINCIPAL.to_string()
            } else {
                ws.principal
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| host_st.default_caller().principal.clone())
            };
            let _ = crate::builtins::sync_cos_for_config(&host_st, cfg_p.as_deref(), &actor)?;
            cos_reload_targets.push((host_st, actor));
        }
    }
    #[cfg(not(feature = "pkg-cos"))]
    let _ = is_child;
    #[cfg(feature = "pkg-cos")]
    if !cos_reload_targets.is_empty() {
        let targets = Arc::new(cos_reload_targets);
        let fallback_cfg = cfg_p.clone();
        ctx.func(Func::on("imp.cos.config_reload", ["config.reload"], move |inp, _| {
            let targets = Arc::clone(&targets);
            let child_call = inp.ctx.as_ref().is_some_and(|c| is_child_agent_process(&c.trusted()));
            let reload_cfg = inp
                .ctx
                .as_ref()
                .and_then(|c| config_path(&c.trusted()))
                .or_else(|| fallback_cfg.clone());
            async move {
                if child_call {
                    return Ok(Output::default());
                }
                tokio::task::spawn_blocking(move || {
                    for (st, actor) in targets.iter() {
                        crate::builtins::ensure_cos_store_schemas_if_enabled(
                            st,
                            reload_cfg.as_deref(),
                        )?;
                        let _ = crate::builtins::sync_cos_for_config(
                            st,
                            reload_cfg.as_deref(),
                            actor,
                        )?;
                    }
                    Ok::<(), String>(())
                })
                .await
                .map_err(|e| format!("cos config.reload sweep failed: {e}"))??;
                Ok(Output::default())
            }
        }));
    }
    let hint_v = ctx.plugin_state_get("model_hint");
    let hint_m = opt_trimmed(hint_v.as_ref().and_then(|h| h["model"].as_str()));
    let final_m = opt_trimmed(cli_model).or(w.resolved_model.clone()).or(hint_m).or(fb_m);
    if final_m != w.resolved_model {
        w.resolved_model = final_m.clone();
        if let (Some(s), Some(m)) = (reg_spec.as_ref(), final_m.as_deref()) {
            for ws in &w.stores {
                if let Some(p) = ws.principal.as_deref() {
                    register_agent_spec_for_turn(&ws.store, p, ws.role.as_deref(), s, Some(m))?;
                }
            }
        }
    }
    if let Some(m) = w.resolved_model.as_deref() {
        ctx.set_trusted("model", m);
        let mut obj = hint_v.and_then(|v| v.as_object().cloned()).unwrap_or_default();
        obj.insert("model".into(), json!(m));
        ctx.plugin_state_insert("model_hint", Value::Object(obj));
    }
    Ok(w)
}

pub(crate) fn build_agent_store_spec(
    cli: &AgentCli,
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    role: Option<&str>,
    principal: &str,
    is_keep_alive: bool,
) -> StoreAgentSpec {
    let o = &cli.opts;
    let dp = |x: Option<&Path>| x.map(|q| q.display().to_string());
    let mut args = vec!["--principal".into(), principal.into()];
    for (k, v) in [
        (
            "--store",
            store_path.map(|q| impromptu_store::redact_store_url_secrets(&q.to_string_lossy())),
        ),
        ("--scope-id", o.scope_id.clone()),
        ("--role", role.map(str::to_string)),
        ("--model", cli.model.clone()),
        ("--config", dp(cfg_path)),
        ("--timeout", o.timeout.map(|t| t.to_string())),
        ("--skills", dp(o.skills.as_deref())),
        ("--bashrc", dp(o.bashrc.as_deref())),
        ("--context-tokens", cli.context_tokens.map(|c| c.to_string())),
    ] {
        if let Some(x) = v {
            args.extend([k.into(), x]);
        }
    }
    for spec in &o.stores {
        args.extend(["--stores".into(), spec.clone()]);
    }
    if o.verbose {
        args.push("--verbose".into());
    }
    if is_keep_alive {
        args.extend(["run".into(), "--keep-alive".into()]);
    }
    let cmd =
        std::env::current_exe().ok().map_or_else(|| "imp".into(), |x| x.display().to_string());
    StoreAgentSpec {
        model: cli.model.clone(),
        command: Some(cmd),
        args,
        cwd: std::env::current_dir().ok(),
    }
}

fn register_agent_spec_for_turn(
    st: &Arc<dyn impromptu_core::state::StoreBackend>,
    principal: &str,
    role: Option<&str>,
    spec: &StoreAgentSpec,
    model: Option<&str>,
) -> Result<(), String> {
    let host_st = crate::swarm_store_host::recover_host_swarm_store(st);
    if let Some(tok) = host_st.scope_token() {
        if tok.write_scopes().len() != 1 {
            return Ok(());
        }
        return match register_agent_spec(st.as_ref(), principal, role, spec, model) {
            Ok(()) => Ok(()),
            // An actor node that already lives outside this turn's scope returns the
            // uniform opaque denial; never swallow epoch revocation or token expiry.
            Err(e) if e == impromptu_core::state::OPAQUE_PERMISSION_DENIED => Ok(()),
            Err(e) => Err(e),
        };
    }
    register_agent_spec(st.as_ref(), principal, role, spec, model)
}

pub(crate) fn register_for_run(
    ctx: &mut Context,
    cli: &AgentCli,
    cfg: Option<&Path>,
    w: &StoreWireResult,
    is_ka: bool,
    reg: bool,
    remote: Option<Arc<dyn impromptu_swarm::RemoteTransport>>,
) -> Result<Option<ErrorRelay>, String> {
    // Wire the supervisor before advertising `agent:<principal>` online so `ActorBridge::register`
    // snapshots `boot_seq = head_seq()` before external callers can observe the agent online and
    // emit `supervisor:<principal>` control events (such as `agent.spawn`) that would otherwise
    // sit at `seq <= boot_seq` and be skipped when `spawn_control_loop` starts.
    wire_agent_supervisor(ctx, cli, cfg, w, reg, remote)?;
    if reg {
        if w.stores.is_empty() {
            if let (Some(st), Some(p)) = (w.store.as_ref(), w.effective_principal.as_deref()) {
                let spec = build_agent_store_spec(
                    cli,
                    cfg,
                    w.resolved_store_path.as_deref(),
                    w.resolved_role.as_deref(),
                    p,
                    is_ka,
                );
                register_agent_spec_for_turn(
                    st,
                    p,
                    w.resolved_role.as_deref(),
                    &spec,
                    w.resolved_model.as_deref(),
                )?;
            }
        } else {
            for ws in &w.stores {
                if let Some(p) = ws.principal.as_deref() {
                    let spec = build_agent_store_spec(
                        cli,
                        cfg,
                        ws.path.as_deref(),
                        ws.role.as_deref(),
                        p,
                        is_ka,
                    );
                    register_agent_spec_for_turn(
                        &ws.store,
                        p,
                        ws.role.as_deref(),
                        &spec,
                        w.resolved_model.as_deref(),
                    )?;
                }
            }
        }
    }
    attach_role_error_escalation(ctx, cfg, w, None)
}

/// Periodic `agent:<principal>` heartbeat interval for unwatched single-shot `run -p` turns.
///
/// Matches `ActorBridge`'s 30s in-process child cadence and stays well below the default
/// 120s UI `stale_after_secs` threshold and 300s `ActorLiveness` TTL.
pub(crate) const DEFAULT_RUN_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);

/// Maximum wait for an in-flight heartbeat tick during shutdown (matches `core::shutdown_sources`).
const RUN_HEARTBEAT_STOP_TIMEOUT: Duration = Duration::from_millis(250);

/// Runs before `agent-store-lifecycle` (priority `0`) on `app.shutdown` so an in-flight tick
/// cannot race with `mark_actor_offline`'s non-retrying CAS commit.
const RUN_HEARTBEAT_STOP_PRIORITY: i32 = -100;

/// Owned handle for the background `agent:<principal>` heartbeat task during `run -p`.
///
/// Intentionally not `Clone` so dropping a forked `Context` (which holds only the inner `Arc`
/// inside its `app.shutdown` hook) never cancels the parent's heartbeat.
pub(crate) struct RunHeartbeat {
    inner: Arc<RunHeartbeatInner>,
}

struct RunHeartbeatInner {
    stopped: Arc<AtomicBool>,
    stop_tx: tokio::sync::watch::Sender<bool>,
    handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl RunHeartbeatInner {
    fn signal_stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.stop_tx.send_replace(true);
    }

    fn abort_now(&self) {
        self.signal_stop();
        if let Some(handle) = lock_or_recover(&self.handle).take() {
            handle.abort();
        }
    }

    async fn shutdown(&self) {
        self.signal_stop();
        let handle = lock_or_recover(&self.handle).take();
        if let Some(mut handle) = handle {
            if tokio::time::timeout(RUN_HEARTBEAT_STOP_TIMEOUT, &mut handle).await.is_err() {
                handle.abort();
                let _ = handle.await;
            }
        }
    }
}

impl Drop for RunHeartbeat {
    fn drop(&mut self) {
        self.inner.abort_now();
    }
}

impl RunHeartbeat {
    /// Stops the heartbeat loop and waits (bounded) for any in-flight tick to finish.
    pub(crate) async fn shutdown(&self) {
        self.inner.shutdown().await;
    }

    #[cfg(test)]
    pub(crate) fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::Acquire)
    }
}

fn heartbeat_targets_for_run(
    cmd: &EngineCommand,
    w: &StoreWireResult,
) -> Vec<(impromptu_store::Store, String)> {
    let is_single_shot_prompt = matches!(
        cmd,
        EngineCommand::Run { prompt: Some(p), keep_alive: false, .. } if !p.trim().is_empty()
    );
    // Skip zero-setup unconfigured ephemeral `:memory:` stores (no external observer).
    if !is_single_shot_prompt || (w.ephemeral && w.resolved_store_path.is_none()) {
        return Vec::new();
    }
    let clean_agent_principal = |raw: Option<&str>| -> Option<String> {
        let trimmed = raw?.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("human:")
            || trimmed == impromptu_store::STORE_PRINCIPAL
        {
            return None;
        }
        let bare = strip_agent_prefix(trimmed);
        (!bare.is_empty()).then(|| bare.to_string())
    };
    let can_heartbeat = |st: &impromptu_store::Store| {
        st.scope_token().is_none_or(|t| !t.write_scopes().is_empty())
    };
    if w.stores.is_empty() {
        if w.watcher_bg {
            return Vec::new();
        }
        return match (w.store.as_ref(), clean_agent_principal(w.effective_principal.as_deref())) {
            (Some(st), Some(p)) => {
                let host = crate::swarm_store_host::recover_host_swarm_store(st);
                if can_heartbeat(&host) { vec![(host, p)] } else { Vec::new() }
            }
            _ => Vec::new(),
        };
    }
    w.stores
        .iter()
        .filter(|ws| !ws.watcher_bg)
        .filter_map(|ws| {
            let p = clean_agent_principal(ws.principal.as_deref())?;
            let host = crate::swarm_store_host::recover_host_swarm_store(&ws.store);
            can_heartbeat(&host).then_some((host, p))
        })
        .collect()
}

/// Starts a periodic heartbeat loop for unwatched store-wired single-shot `run -p` turns.
pub(crate) fn start_run_heartbeat(
    cmd: &EngineCommand,
    ctx: &mut Context,
    w: &StoreWireResult,
) -> Option<RunHeartbeat> {
    start_run_heartbeat_with_interval(cmd, ctx, w, DEFAULT_RUN_HEARTBEAT_INTERVAL)
}

pub(crate) fn start_run_heartbeat_with_interval(
    cmd: &EngineCommand,
    ctx: &mut Context,
    w: &StoreWireResult,
    interval: Duration,
) -> Option<RunHeartbeat> {
    if interval.is_zero() {
        return None;
    }
    let targets = heartbeat_targets_for_run(cmd, w);
    if targets.is_empty() {
        return None;
    }
    let targets: Arc<[(impromptu_store::Store, String)]> = targets.into();
    let stopped = Arc::new(AtomicBool::new(false));
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let loop_stopped = Arc::clone(&stopped);
    // Spawn outside `ctx.source` so `Turn`'s background-source `JoinSet` stays empty for
    // unwatched `run -p` turns (preserving EOF-shutdown on unbounded parks and backoff checks).
    // Delay the first tick by `interval` because `register_agent_spec` and `turn.start` already
    // stamp `heartbeat_ms`, avoiding extra Store RPCs on fast CLI turns.
    let handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = stop_rx.wait_for(|&s| s) => break,
                _ = ticker.tick() => {}
            }
            if loop_stopped.load(Ordering::Acquire) {
                break;
            }
            let tick_targets = Arc::clone(&targets);
            let tick_stopped = Arc::clone(&loop_stopped);
            if let Err(err) = tokio::task::spawn_blocking(move || {
                for (store, principal) in tick_targets.iter() {
                    if tick_stopped.load(Ordering::Acquire) {
                        break;
                    }
                    touch_actor_heartbeat_online_if(store, principal, || {
                        !tick_stopped.load(Ordering::Acquire)
                    });
                }
            })
            .await
            {
                eprintln!("[imp] heartbeat tick task failed (continuing): {err}");
            }
        }
    });
    let inner = Arc::new(RunHeartbeatInner { stopped, stop_tx, handle: Mutex::new(Some(handle)) });
    let hook_inner = Arc::clone(&inner);
    ctx.func(
        Func::on("imp.run.heartbeat_stop", ["app.shutdown"], move |inp, _| {
            let hook_inner = Arc::clone(&hook_inner);
            let is_child = inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id"));
            async move {
                if !is_child {
                    hook_inner.shutdown().await;
                }
                Ok(Output::default())
            }
        })
        .with_priority(RUN_HEARTBEAT_STOP_PRIORITY),
    );
    Some(RunHeartbeat { inner })
}

pub(crate) fn attach_role_error_escalation(
    ctx: &mut Context,
    cfg_path: Option<&Path>,
    wire: &StoreWireResult,
    explicit_target: Option<&str>,
) -> Result<Option<ErrorRelay>, String> {
    let cfg_target = match (cfg_path, wire.resolved_role.as_deref()) {
        (Some(cp), Some(r)) => {
            let root: Value = try_load_config(cp)?;
            impromptu_swarm::resolve_effective_agent_config(&root, cp, r)?
                .and_then(|(_, v)| opt_trimmed(v["error_target"].as_str()))
        }
        _ => None,
    };
    let sup_caps = impromptu_swarm::SupervisorConfig::resolve_for_role(
        cfg_path,
        wire.resolved_role.as_deref(),
    )?;
    let control_handle =
        impromptu_swarm::SupervisorConfig::default_control_handle_from_path(cfg_path)?;
    let fallback_handle = control_handle.strip_prefix("supervisor:").unwrap_or("role:lead");
    let lead_fallback = if !sup_caps.is_supervisor() {
        wire.store.as_ref().and_then(|st| {
            let me = wire.effective_principal.as_deref().unwrap_or("");
            agent_list(st.as_ref(), Some(fallback_handle), None)
                .ok()
                .and_then(|agents| agents.into_iter().find(|a| a.id != me))
                .map(|_| fallback_handle.to_string())
        })
    } else {
        None
    };
    let target =
        opt_trimmed(explicit_target).or(cfg_target).or_else(parent_from_env).or(lead_fallback);
    Ok(attach_error_escalation(
        ctx,
        wire.store.as_ref(),
        wire.effective_principal.as_deref(),
        wire.resolved_role.as_deref(),
        target.as_deref(),
    ))
}

fn apply_spawn_file_config(
    cp: &Path,
    spawn_cfg: &mut SpawnConfig,
    limits: &mut SpawnLimits,
) -> Result<bool, String> {
    let mut spawn_limits_enabled = true;
    let root = try_load_config::<Value>(cp)?;
    if let Some(sv) = root.get("spawn") {
        let file_cfg = impromptu_swarm::SpawnFileConfig::from_config_value(sv)
            .map_err(|e| format!("invalid [spawn] in {}: {e}", cp.display()))?;
        spawn_cfg.default_scheme = file_cfg.default_scheme;
        spawn_cfg.inproc = file_cfg.inproc;
        spawn_cfg.escalation = file_cfg.escalation;
        spawn_cfg.stop_grace = std::time::Duration::from_millis(file_cfg.stop_grace_ms);
        spawn_cfg.reload_drain_timeout_secs = file_cfg.reload_drain_timeout_secs;
    }
    if let Some(lv) = root.get("spawn_limits") {
        *limits = SpawnLimits::from_config_value(lv)
            .map_err(|e| format!("invalid [spawn_limits] in {}: {e}", cp.display()))?;
    }
    if let Some(plv) = root.get("plugins").and_then(|p| p.get("spawn_limits")) {
        let obj = plv.as_object().ok_or_else(|| {
            format!("invalid [plugins.spawn_limits] in {}: expected table", cp.display())
        })?;
        if let Some(en) = obj.get("enabled") {
            spawn_limits_enabled = en.as_bool().ok_or_else(|| {
                format!(
                    "invalid [plugins.spawn_limits].enabled in {}: expected boolean",
                    cp.display()
                )
            })?;
        }
        let mut rest = obj.clone();
        rest.remove("enabled");
        if let Some(nested) = rest.remove("config") {
            *limits = SpawnLimits::from_config_value(&nested)
                .map_err(|e| format!("invalid [plugins.spawn_limits] in {}: {e}", cp.display()))?;
        } else if !rest.is_empty() {
            *limits = SpawnLimits::from_config_value(&Value::Object(rest))
                .map_err(|e| format!("invalid [plugins.spawn_limits] in {}: {e}", cp.display()))?;
        }
    }
    Ok(spawn_limits_enabled)
}

pub(crate) fn wire_agent_supervisor(
    ctx: &mut Context,
    cli: &AgentCli,
    cfg: Option<&Path>,
    w: &StoreWireResult,
    reg: bool,
    remote: Option<Arc<dyn impromptu_swarm::RemoteTransport>>,
) -> Result<(), String> {
    if !reg {
        return Ok(());
    }
    let (Some(st), Some(p)) = (w.store.as_ref(), w.effective_principal.as_deref()) else {
        return Ok(());
    };
    let o = &cli.opts;
    let extra_stores =
        w.stores.iter().filter(|ws| !ws.primary).map(|ws| ws.store.clone()).collect();
    let dp = |x: Option<&Path>| x.map(|q| q.display().to_string());
    let active_scope_id = ctx
        .extensions
        .get::<crate::scope_binding::TurnScopeInfo>()
        .map(|i| i.active_scope_id.clone())
        .or_else(|| o.scope_id.clone());
    let is_scope_bound = active_scope_id.is_some()
        || crate::swarm_store_host::recover_host_swarm_store(st)
            .scope_token()
            .is_some();
    let mut child_base_args = Vec::new();
    for (k, v) in [
        (
            "--store",
            w.resolved_store_path
                .as_deref()
                .or(o.store.as_deref())
                .map(|q| impromptu_store::redact_store_url_secrets(&q.to_string_lossy())),
        ),
        ("--scope-id", active_scope_id),
        ("--timeout", o.timeout.map(|t| t.to_string())),
        ("--skills", dp(o.skills.as_deref())),
        ("--bashrc", dp(o.bashrc.as_deref())),
        ("--context-tokens", cli.context_tokens.map(|c| c.to_string())),
    ] {
        if let Some(val) = v {
            child_base_args.extend([k.into(), val]);
        }
    }
    for s in &o.stores {
        child_base_args.extend(["--stores".into(), s.clone()]);
    }
    if o.verbose {
        child_base_args.push("--verbose".into());
    }
    let ui_enabled = o.ui || is_ui_enabled(cfg)?;
    let persistent = w.watcher_bg
        || o.ui_port.is_some()
        || (ui_enabled && !is_child_agent_process(&ctx.trusted()))
        || matches!(
            cli.command,
            None | Some(
                EngineCommand::Run { keep_alive: true, .. }
                    | EngineCommand::Run { prompt: None, .. }
                    | EngineCommand::Repl
                    | EngineCommand::Serve { .. }
            )
        );
    let supervisor =
        impromptu_swarm::SupervisorConfig::resolve_for_role(cfg, w.resolved_role.as_deref())?;
    let base_default_scheme = if w.ephemeral && w.resolved_store_path.is_none() {
        impromptu_swarm::INPROC_SCHEME
    } else {
        impromptu_swarm::DEFAULT_SPAWN_SCHEME
    };
    let mut spawn_cfg = SpawnConfig {
        self_principal: p.to_string(),
        is_lead: supervisor.can_spawn,
        supervisor: Some(supervisor.clone()),
        depth: depth_from_env(),
        default_scheme: base_default_scheme.into(),
        config_path: cfg.map(Path::to_path_buf),
        state_dir: Some(default_state_dir().join("agents")),
        default_process_args: child_base_args,
        persistent,
        shutdown: ctx.cancel.child_token(),
        parent_sink: ctx.event_queue.clone(),
        remotes: remote.into_iter().collect(),
        ..SpawnConfig::default()
    };
    let mut limits = SpawnLimits {
        max_children: MAX_CHILDREN_PER_PARENT,
        max_depth: MAX_SPAWN_DEPTH,
        ..SpawnLimits::default()
    };
    let spawn_limits_enabled = match cfg.filter(|p| p.exists()) {
        Some(cp) => apply_spawn_file_config(cp, &mut spawn_cfg, &mut limits)?,
        None => true,
    };
    if is_scope_bound {
        // Route scope-bound sub-agents through `inproc://` so `ScopedSwarmStoreHost`
        // mints strictly attenuated live-epoch child tokens without exposing the
        // signing secret or letting a `proc://` child re-mint a wider/longer grant.
        spawn_cfg.default_scheme = impromptu_swarm::INPROC_SCHEME.into();
    }
    let child_cfg_p = cfg.map(Path::to_path_buf);
    spawn_cfg.inproc_child_authorizer = Some(Arc::new(move |child_ctx, spec| {
        let child_store =
            child_ctx.extensions.get::<impromptu_store::AttachedStore>().map(|a| a.store.clone());
        let child_w = StoreWireResult {
            store: child_store.as_ref().map(|s| crate::swarm_store_host::wrap_host_swarm_store(s.clone())),
            effective_principal: Some(spec.principal.clone()),
            resolved_role: spec.role.clone(),
            ..StoreWireResult::default()
        };
        impromptu_services::wait_race::rebind_wait_tool(
            child_ctx,
            child_cfg_p.as_deref(),
            child_w.store.clone(),
            &spec.principal,
        )?;
        crate::wiring::wire_tool_access_with_cfg(
            child_ctx,
            &child_w,
            &impromptu_services::GetInput::reject_headless(),
            child_cfg_p.as_deref(),
        )
    }));
    let spawn = Spawn::new(spawn_cfg);
    let handle = spawn.handle();
    if spawn_limits_enabled {
        ctx.install(&limits)?;
    }
    if let Some(hp) =
        impromptu_swarm::HostPlacement::from_config_path_for_role(cfg, w.resolved_role.as_deref())?
    {
        ctx.install(&hp)?;
    }
    if is_scope_bound {
        ctx.func(
            impromptu_core::Func::on(
                "scope_spawn_guard",
                [impromptu_swarm::EVENT_SPAWN_BEFORE],
                |inp: impromptu_core::Input, _| async move {
                    let p = &inp.event.payload;
                    let scheme = p
                        .get("scheme")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let target_scheme = p
                        .get("target")
                        .and_then(serde_json::Value::as_str)
                        .and_then(|t| t.trim().split_once("://"))
                        .map(|(s, _)| s.trim());
                    let ok = scheme
                        .is_none_or(|s| s.eq_ignore_ascii_case(impromptu_swarm::INPROC_SCHEME))
                        && target_scheme.is_none_or(|s| {
                            s.eq_ignore_ascii_case(impromptu_swarm::INPROC_SCHEME)
                        });
                    if !ok {
                        let got = target_scheme.or(scheme).unwrap_or("unknown");
                        return Err(format!(
                            "permission denied: scope-bound turn only allows inproc:// sub-agent spawns (got '{got}') so child ScopeTokens stay strictly attenuated; launch HTTP peers with `imp agent --scope-token-env`"
                        ));
                    }
                    Ok(impromptu_core::Output::default())
                },
            )
            .with_priority(i32::MAX),
        );
    }
    ctx.install(&spawn)?;
    ctx.extensions.insert(handle.clone());
    let host_st = crate::swarm_store_host::recover_host_swarm_store(st);
    impromptu_services::wait_race::register_wait_tool(ctx, cfg, Some(Arc::clone(st)), p)?;
    let control_auth = build_control_authorizer(cfg, host_st)?;
    let mut td_cfg = impromptu_swarm::TaskDispatchConfig::from_config_path(cfg)?;
    if supervisor.dispatch_tasks
        && persistent
        && td_cfg.enabled
        && !td_cfg.auto_clear_circuit_on_upgrade
    {
        let explicitly_disabled = cfg
            .filter(|p| p.exists())
            .and_then(|p| try_load_config::<serde_json::Value>(p).ok())
            .and_then(|root| {
                root.get("swarm")
                    .and_then(|s| s.get("task_dispatch"))
                    .and_then(|t| t.get("auto_clear_circuit_on_upgrade"))
                    .and_then(|v| v.as_bool())
            })
            == Some(false);
        if !explicitly_disabled {
            td_cfg.auto_clear_circuit_on_upgrade = true;
        }
    }
    let mut wd_cfg = impromptu_swarm::CapacityWatchdogConfig::from_config_path(cfg)?;
    let wd_explicit =
        impromptu_swarm::CapacityWatchdogConfig::explicit_enabled_from_config_path(cfg)?;
    if td_cfg.enabled && wd_explicit != Some(false) {
        wd_cfg.enabled = true;
    }
    let bridge_store_host = ctx
        .extensions
        .get::<Arc<dyn impromptu_swarm::SwarmStoreHost>>()
        .map(|h| Arc::clone(&*h))
        .unwrap_or_else(crate::swarm_store_host::default_swarm_store_host);
    let mut bridge = ActorBridge::new(ActorBridgeConfig {
        store: st.clone(),
        store_host: Some(bridge_store_host),
        extra_stores,
        spawn: handle,
        default_model: w.resolved_model.clone().or_else(|| cli.model.clone()),
        config_path: cfg.map(Path::to_path_buf),
        store_socket: w.store_socket.clone(),
        auth_scope: None,
        store_secret: None,
        human_sink: None,
        poll_control_events: persistent,
    })
    .with_control_authorizer(control_auth);
    if supervisor.watchdog && persistent && wd_cfg.enabled {
        bridge = bridge.with_watchdog(wd_cfg);
    }
    if supervisor.dispatch_tasks && persistent && td_cfg.enabled {
        bridge = bridge.with_task_dispatcher(td_cfg);
    }
    ctx.install(&bridge)?;
    Ok(())
}

pub(crate) fn build_control_authorizer(
    cfg: Option<&Path>,
    auth_st: impromptu_store::Store,
) -> Result<impromptu_swarm::ControlAuthorizer, String> {
    let control_rbac = impromptu_services::Rbac::from_config_path(cfg)?;
    Ok(Arc::new(move |ev| {
        if !control_rbac.config.enabled {
            return true;
        }
        let actor = ev.actor.trim();
        if actor == impromptu_store::STORE_PRINCIPAL {
            return true;
        }
        let tenancy = control_rbac
            .config
            .tenancy
            .clone()
            .unwrap_or_else(|| impromptu_services::TenancyMode::single_user("human:owner"));
        let owner = match &tenancy {
            impromptu_services::TenancyMode::SingleUser { owner } => owner.clone(),
            impromptu_services::TenancyMode::MultiUser { owners, .. } => {
                owners.iter().next().cloned().unwrap_or_else(|| "human:owner".into())
            }
        };
        let acting = if actor.is_empty() || actor.eq_ignore_ascii_case("human") {
            owner.clone()
        } else if actor.starts_with("human:") || actor.starts_with("agent:") {
            actor.to_string()
        } else {
            format!("agent:{actor}")
        };
        let initiating = if acting.starts_with("human:") { acting.clone() } else { owner };
        let tctx =
            impromptu_services::TrustedContext::for_turn(acting, initiating, None, false, tenancy);
        impromptu_services::ScopedStoreGuard::new(&auth_st)
            .check(&tctx, &impromptu_services::StoreOperation::ManageAgents, auth_st.now_ms())
            .map(|d| d.is_allowed())
            .unwrap_or(false)
    }))
}

pub(crate) fn wire_net_client(
    ctx: &mut Context,
    cfg_path: Option<&Path>,
    cli_bearer_token: Option<&str>,
    event_router: &Arc<EventRouter>,
) -> Result<(), String> {
    let mut net_cfg = load_net_config_from_path(cfg_path)?;
    if let Some(tok) = cli_bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        net_cfg.outbound_bearer_token = Some(tok.to_string());
    }
    wire_client(ctx, &net_cfg, event_router);
    Ok(())
}
