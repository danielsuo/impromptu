//! Pure config-only OOP plugin wiring, Store/role context setup, and tool/input access wiring.

mod oop;
mod setup;
mod store_swarm;
#[cfg(test)]
mod tests;

pub use oop::{resolve_effective_oop_specs, ModelWiringHook};
#[cfg(test)]
pub(crate) use oop::apply_per_plugin_env;
pub(crate) use setup::{
    build_bootstrap_opts, init_agent_context, wire_plugins_and_models, AgentContextInitOpts,
    BootstrapBuildOpts, PluginHook, PluginModelWireOpts, PluginSetupHooks,
};
pub use store_swarm::{wire_store_agent_context, DEFAULT_AGENT_SYSTEM_PROMPT};
pub(crate) use store_swarm::start_run_heartbeat;
use store_swarm::OopWireState;
#[cfg(test)]
pub(crate) use store_swarm::wire_agent_supervisor;

use crate::widgets::is_ui_enabled;
use crate::AgentCli;
use impromptu_core::Context;
#[cfg(test)]
use impromptu_core::plugin::PluginSpec;
use impromptu_turn::{ContextTurnExt, FuncToolExt};
use impromptu_services::GetInput;
use impromptu_services::services::{AgentServices, AgentServicesInitOpts};
use impromptu_services::tool_access::{
    ensure_tool_grant_table, is_roster_admin_tier3_tool, new_session_grant_cache,
    register_request_tool_access, store_runtime_allow, sync_tools_into_store, ToolAccessPolicy,
    ToolAccessRuntime, ToolProjectionSpec,
};
use impromptu_services::{Rbac, StoreRoster, TrustedContext};
use impromptu_swarm::{depth_from_env, parent_from_env, StoreWireResult, StoreWiringOpts};
#[cfg(test)]
use serde_json::json;
#[cfg(test)]
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;

pub fn init_services_for_cli(cli: &AgentCli, cfg: Option<&Path>) -> Result<AgentServices, String> {
    init_services_for_cli_with_builtins_and_daemon(cli, cfg, &[], false)
}

fn reject_argv_store_secret(flag: &str, raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if impromptu_store::is_remote_store_target(trimmed)
        && impromptu_store::redact_store_url_secrets(trimmed) != trimmed
    {
        return Err(format!(
            "E_SECRET_IN_ARGV: {flag} must not embed a password or token in process argv; set {}, {}, or {} (or [store.postgres]) instead",
            impromptu_store::STORE_ENV_URL,
            impromptu_store::STORE_ENV_URL_FILE,
            impromptu_store::STORE_ENV_PASSWORD_FILE,
        ));
    }
    Ok(())
}

/// Validates `--state` / `--states` argv against embedded credentials (allowing already-redacted
/// `<redacted>` placeholders rehydrated by a shared store daemon) and resolves the effective
/// primary store override from `--state`, `IMP_STORE_URL` / `IMP_STORE_URL_FILE`, or extended
/// `[store]` / `[store.sqlite]` / `[store.<backend>]` `url`/`url_file` config fields.
pub(crate) fn resolve_cli_store_override(
    cli: &AgentCli,
    cfg: Option<&Path>,
) -> Result<Option<std::path::PathBuf>, String> {
    for entry in &cli.opts.stores {
        reject_argv_store_secret("--states", entry)?;
        if let Some((_, target)) = entry.split_once('=') {
            reject_argv_store_secret("--states", target)?;
        }
    }
    if let Some(ref sp) = cli.opts.store {
        reject_argv_store_secret("--state", &sp.to_string_lossy())?;
        return Ok(Some(sp.clone()));
    }
    if let Some(env_url) =
        impromptu_store::resolve_store_url_from_env_lookup(|k| std::env::var(k).ok())?
    {
        return Ok(Some(std::path::PathBuf::from(env_url.as_str())));
    }
    if let Some(p) = cfg.filter(|p| p.is_file()) {
        let sec = impromptu_store::CoreStoreSection::load_from_path(Some(p))?;
        let has_extended_cfg = sec.url.is_some()
            || sec.url_file.is_some()
            || sec.plugins.get("sqlite").and_then(|v| v.get("path")).is_some()
            || sec
                .plugins
                .get("http")
                .and_then(|v| v.get("url"))
                .and_then(|x| x.as_str())
                .is_some_and(|s| !s.trim().is_empty())
            || sec.plugins.values().any(|v| {
                v.get("url_file").and_then(|x| x.as_str()).is_some_and(|s| !s.trim().is_empty())
            })
            || sec
                .backend
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|b| {
                    let parsed = impromptu_store::StoreBackendKind::parse(b).ok();
                    let canon = parsed.as_ref().map_or(b, |k| k.as_str());
                    let short = canon
                        .strip_suffix("_store")
                        .or_else(|| canon.strip_suffix("-store"))
                        .unwrap_or(canon);
                    let key = format!("IMP_{}_URL_FILE", short.to_ascii_uppercase().replace('-', "_"));
                    std::env::var(&key).is_ok_and(|s| !s.trim().is_empty())
                });
        if has_extended_cfg {
            let resolved = sec.resolve_primary_target(None)?;
            if let Some(t) = resolved.target {
                return Ok(Some(std::path::PathBuf::from(t)));
            }
        }
    }
    Ok(None)
}

pub(crate) fn init_services_for_cli_with_builtins_and_daemon(
    cli: &AgentCli,
    cfg: Option<&Path>,
    builtin_plugin_roots: &[std::path::PathBuf],
    allow_ui_bin_fallback: bool,
) -> Result<AgentServices, String> {
    let o = &cli.opts;
    let store_override = resolve_cli_store_override(cli, cfg)?;
    let ui_enabled = o.ui || o.ui_port.is_some() || is_ui_enabled(cfg)?;
    let is_child = parent_from_env().is_some() || depth_from_env() > 0;
    let host_shared_store = o.store_listen
        && !is_child
        && std::env::var_os(impromptu_store::STORE_SOCKET_ENV).is_none();
    let auto_shared_store = !host_shared_store
        && allow_ui_bin_fallback
        && (o.ui || o.ui_port.is_some())
        && !is_child
        && std::env::var_os(impromptu_store::STORE_SOCKET_ENV).is_none();
    AgentServices::init(AgentServicesInitOpts {
        cfg_path: cfg.map(Path::to_path_buf),
        store_override,
        store_overrides: o.stores.clone(),
        bashrc_path: o.bashrc.clone(),
        open_store: false,
        open_default_store: ui_enabled,
        ensure_daemon: host_shared_store || auto_shared_store,
        ensure_daemon_required: host_shared_store,
        strict_plugins: true,
        require_config_exists: o.config.is_some(),
        role: cli.role.clone(),
        principal: o.principal.clone(),
        plugin_roots: Vec::new(),
        builtin_plugin_roots: builtin_plugin_roots.to_vec(),
        store_host: Some(crate::default_services_store_host()),
        ..Default::default()
    })
}

pub(crate) fn store_wiring_opts<'a>(
    cli: &'a AgentCli,
    cfg_path: Option<&'a Path>,
    fallback_principal: Option<&'a str>,
    force_keep_alive_watch: bool,
    allow_ui_bin_fallback: bool,
) -> StoreWiringOpts<'a> {
    let o = &cli.opts;
    let is_child = parent_from_env().is_some() || depth_from_env() > 0;
    let host_shared_store = o.store_listen
        && !is_child
        && std::env::var_os(impromptu_store::STORE_SOCKET_ENV).is_none();
    let auto_shared_store = !host_shared_store
        && allow_ui_bin_fallback
        && (o.ui || o.ui_port.is_some())
        && !is_child
        && std::env::var_os(impromptu_store::STORE_SOCKET_ENV).is_none();
    let ephemeral_when_unconfigured = if !host_shared_store
        && !o.ui
        && o.ui_port.is_none()
        && is_store_plugin_enabled_in_config(cfg_path, cli.role.as_deref())
    {
        Some(impromptu_swarm::EphemeralStoreMode::Memory)
    } else {
        None
    };
    StoreWiringOpts {
        cfg_path,
        store_override: o.store.as_deref(),
        store_overrides: &o.stores,
        principal: o.principal.as_deref(),
        fallback_principal,
        role: cli.role.as_deref(),
        force_keep_alive_watch,
        host_shared_store,
        auto_shared_store,
        ephemeral_when_unconfigured,
        store_host: Some(crate::swarm_store_host::default_swarm_store_host()),
        ..Default::default()
    }
}

fn is_store_plugin_enabled_in_config(cfg_path: Option<&Path>, role: Option<&str>) -> bool {
    let Some(path) = cfg_path.filter(|p| p.is_file()) else {
        return true;
    };
    let Ok(root) = crate::runtime::load_config_json(path) else {
        return true;
    };
    impromptu_core::plugin::resolve_named_plugin_group(
        root.as_object(),
        "store",
        "store",
        true,
        role,
        None,
    )
    .map(|g| g.enabled)
    .unwrap_or(true)
}

pub(crate) fn attach_oop_store(oop: &OopWireState, w: &StoreWireResult) -> Result<(), String> {
    if let Some(st) = w.store.as_ref() {
        let actor = w
            .effective_principal
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        let host_st = crate::swarm_store_host::recover_host_swarm_store(st);
        let actor = actor.unwrap_or_else(|| host_st.default_caller().principal.clone());
        oop.slot.attach_rpc_host(crate::default_plugin_bridge_rpc_host(host_st.clone()));
        if host_st.scope_token().is_some() {
            // Scope-bound turns must not publish global `oop_widgets`/`oop_layouts` rows.
            oop.slot.attach(&host_st, &actor, &oop.tables, &[], &[])?;
        } else {
            oop.slot.attach(&host_st, &actor, &oop.tables, &oop.widgets, &oop.layouts)?;
        }
    }
    Ok(())
}

pub(crate) fn resolve_get_input_with_tty(
    ctx: &Context,
    w: &StoreWireResult,
    explicit_handler: Option<impromptu_services::InputHandler>,
    headless: bool,
    imp_headless: bool,
    stdin_is_tty: bool,
) -> GetInput {
    if let Some(handler) = explicit_handler {
        return GetInput::new(handler);
    }
    if imp_headless {
        return GetInput::reject_headless();
    }
    let non_interactive =
        !stdin_is_tty || headless || crate::runtime::is_child_agent_process(&ctx.trusted());
    if non_interactive {
        let externally_reachable =
            !(w.ephemeral && w.resolved_store_path.is_none() && w.store_socket.is_none());
        if externally_reachable {
            if let Some(store) = w.store.as_ref() {
                let principal = w.effective_principal.as_deref().unwrap_or("agent");
                return impromptu_services::store_get_input_handler(
                    crate::swarm_store_host::recover_host_swarm_store(store),
                    principal,
                    Some(ctx.cancel.clone()),
                );
            }
        }
        return GetInput::reject_headless();
    }
    GetInput::default()
}

pub(crate) fn resolve_get_input(
    ctx: &Context,
    w: &StoreWireResult,
    explicit_handler: Option<impromptu_services::InputHandler>,
    headless: bool,
    imp_headless: bool,
) -> GetInput {
    use std::io::IsTerminal;
    resolve_get_input_with_tty(
        ctx,
        w,
        explicit_handler,
        headless,
        imp_headless,
        std::io::stdin().is_terminal(),
    )
}

fn build_agent_trusted_context(
    ctx: &Context,
    configured_roster: Option<StoreRoster>,
    principal: &str,
) -> TrustedContext {
    let roster = configured_roster.unwrap_or_else(|| StoreRoster::solo("human:owner"));
    let owner = roster.owners.iter().next().cloned().unwrap_or_else(|| "human:owner".into());
    let clean = principal.trim();
    let acting = if clean.is_empty() {
        "agent:agent".to_string()
    } else if clean.starts_with("human:") || clean.starts_with("agent:") {
        clean.to_string()
    } else {
        format!("agent:{clean}")
    };
    let initiating = if acting.starts_with("human:") { acting.clone() } else { owner };
    let from_untrusted = ctx.turn_state().tainted
        || ctx.trusted().get("untrusted").and_then(serde_json::Value::as_bool) == Some(true);
    TrustedContext::for_turn(acting, initiating, None, from_untrusted, roster)
}

fn install_model_swap_guard(ctx: &mut Context) {
    ctx.funcs.retain(|f| f.name != "models.swap_guard");
    let swap_guard = impromptu_core::Func::on(
        "models.swap_guard",
        [impromptu_services::EVENT_MODEL_SWAP],
        |inp, _| async move {
            if inp.payload().get("untrusted").and_then(serde_json::Value::as_bool) == Some(true)
                || inp.event.meta.get("untrusted").and_then(serde_json::Value::as_bool)
                    == Some(true)
            {
                return Err("permission denied: untrusted event cannot swap model".into());
            }
            let trusted_swap = inp
                .event
                .meta
                .get("trusted_swap")
                .and_then(serde_json::Value::as_bool)
                == Some(true);
            if !trusted_swap {
                if let Some(c) = inp.ctx() {
                    if let Some(auth) =
                        c.extensions.get::<std::sync::Arc<dyn impromptu_turn::ToolAuthorizer>>()
                    {
                        let call = impromptu_turn::ToolCall {
                            id: String::new(),
                            name: "model_swap".into(),
                            args: inp.payload().clone(),
                            signature: None,
                        };
                        auth.check_call(
                            &c.turn_state(),
                            &call,
                            impromptu_turn::DoorClass::OneWay,
                        )
                        .await?;
                    }
                }
            }
            Ok(impromptu_core::Output::default())
        },
    )
    .with_priority(-100);
    ctx.funcs.push(swap_guard);
}

pub(crate) fn build_auto_mode_judge(
    ctx: &Context,
    auto_mode: &impromptu_services::policy::AutoModeConfig,
) -> Option<impromptu_services::policy::AutoModeJudgeFn> {
    if !auto_mode.enabled {
        return None;
    }
    let handles = impromptu_models::ToollessJudgeHandles::from_context(
        ctx,
        auto_mode.judge_model.as_deref(),
    )?;
    Some(std::sync::Arc::new(move |req: impromptu_services::policy::AutoModeJudgeInput| {
        let handles = handles.clone();
        Box::pin(async move {
            let msgs = [
                impromptu_turn::Message {
                    role: "system".into(),
                    content: req.system_prompt,
                    ..Default::default()
                },
                impromptu_turn::Message::user(req.user_prompt),
            ];
            let started = std::time::Instant::now();
            let cancel = impromptu_core::CancellationToken::new();
            let timeout = std::time::Duration::from_millis(req.timeout_ms.max(1));
            let res = tokio::time::timeout(
                timeout,
                handles.complete_toolless(req.judge_model.as_deref(), &msgs, cancel.clone()),
            )
            .await;
            let (resolved_model, provider_opt, reply) = match res {
                Err(_) => {
                    cancel.cancel();
                    return Err(format!("auto_mode judge timed out after {}ms", req.timeout_ms));
                }
                Ok(Err(e)) => return Err(e),
                Ok(Ok(v)) => v,
            };
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let usage = impromptu_services::policy::usage_from_reply(
                &resolved_model,
                provider_opt.as_deref(),
                &reply,
                elapsed_ms,
            );
            Ok(impromptu_services::policy::AutoModeJudgeOutput { text: reply.text, usage })
        })
    }))
}

pub(crate) fn build_auto_mode_telemetry(
    store: Option<&impromptu_store::Store>,
) -> Option<impromptu_services::policy::AutoModeTelemetryFn> {
    crate::builtins::auto_mode_telemetry_sink(store)
}

pub(crate) fn wire_tool_access(
    ctx: &mut Context,
    w: &StoreWireResult,
    get_input: &GetInput,
) -> Result<(), String> {
    wire_tool_access_with_cfg(ctx, w, get_input, None)
}

pub(crate) fn wire_tool_access_with_cfg(
    ctx: &mut Context,
    w: &StoreWireResult,
    get_input: &GetInput,
    cfg_override: Option<&Path>,
) -> Result<(), String> {
    use impromptu_services::ContextPolicyExt;
    let mut cur_policy = ctx.tool_policy();
    let has_policy_func =
        ctx.funcs.iter().any(|f| f.name == impromptu_services::TOOL_POLICY_NAME);
    let principal = w
        .effective_principal
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            ctx.trusted()
                .get("principal")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "agent".to_string());
    if cur_policy.auto_mode.enabled && cur_policy.auto_mode_judge.is_none() {
        if let Some(judge) = build_auto_mode_judge(ctx, &cur_policy.auto_mode) {
            cur_policy = cur_policy.with_auto_mode_judge(judge);
        }
    }
    if cur_policy.auto_mode.enabled && cur_policy.auto_mode_telemetry.is_none() {
        if let Some(tel) = build_auto_mode_telemetry(w.store.as_ref().map(crate::swarm_store_host::recover_host_swarm_store).as_ref()) {
            cur_policy = cur_policy.with_auto_mode_telemetry(tel);
        }
    }
    let cfg_p = cfg_override
        .map(Path::to_path_buf)
        .or_else(|| impromptu_core::pkg::runtime::config_path(&ctx.trusted()));
    let rbac_cfg = Rbac::from_config_path(cfg_p.as_deref())?.config;
    let rbac_enabled = rbac_cfg.enabled;
    let trusted_ctx = build_agent_trusted_context(ctx, rbac_cfg.roster, &principal);
    let role_opt = w
        .resolved_role
        .clone()
        .or_else(|| {
            ctx.trusted()
                .get("role")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });

    let Some(store) = w.store.as_ref() else {
        let mut policy = cur_policy;
        if policy.require_one_way_confirmation && policy.confirm_one_way.is_none() {
            policy = policy.with_door_confirm(get_input.into_door_confirm());
        }
        if has_policy_func {
            ctx.install(&policy)?;
        } else {
            ctx.set_tool_policy(policy.clone());
        }
        let specs: Vec<ToolProjectionSpec> = ctx
            .funcs
            .iter()
            .filter(|f| f.is_tool() && !f.name.is_empty())
            .map(|f| ToolProjectionSpec::from_func(f, None).with_tier3(is_roster_admin_tier3_tool(&f.name)))
            .collect();
        let mut runtime = ToolAccessRuntime::new(principal)
            .with_trusted_context(trusted_ctx)
            .with_rbac_enabled(rbac_enabled)
            .with_tool_specs(specs);
        if let Some(ref role) = role_opt {
            runtime = runtime.with_role(role);
        }
        let access_policy = ToolAccessPolicy::new(policy, runtime);
        let auth: std::sync::Arc<dyn impromptu_turn::ToolAuthorizer> =
            std::sync::Arc::new(access_policy.clone());
        ctx.extensions.insert(auth);
        ctx.extensions.insert(access_policy);
        if !ctx
            .extensions
            .contains::<std::sync::Arc<dyn impromptu_core::tool::ToolAuthorizer>>()
        {
            let net_auth: std::sync::Arc<dyn impromptu_core::tool::ToolAuthorizer> =
                std::sync::Arc::new(crate::net_authorizer::StoreNetAuthorizer::default());
            ctx.extensions.insert(net_auth);
        }
        install_model_swap_guard(ctx);
        return Ok(());
    };
    let host_store = crate::swarm_store_host::recover_host_swarm_store(store);
    ensure_tool_grant_table(&host_store)?;
    let session_grants = new_session_grant_cache();
    let mut policy = cur_policy.with_runtime_allow(store_runtime_allow(
        host_store.clone(),
        Some(session_grants.clone()),
        principal.clone(),
    ));
    if !policy.is_tool_denied("request_tool_access")
        && !policy.exempt.iter().any(|e| e == "request_tool_access")
    {
        policy.exempt.push("request_tool_access".to_string());
    }
    if policy.require_one_way_confirmation && policy.confirm_one_way.is_none() {
        policy = policy.with_door_confirm(get_input.into_door_confirm());
    }
    if has_policy_func {
        ctx.install(&policy)?;
    } else {
        ctx.set_tool_policy(policy.clone());
    }
    register_request_tool_access(
        ctx,
        host_store.clone(),
        session_grants.clone(),
        principal.clone(),
        get_input.clone(),
        BTreeSet::new(),
    );
    let specs: Vec<ToolProjectionSpec> = ctx
        .funcs
        .iter()
        .filter(|f| f.is_tool() && !f.name.is_empty())
        .map(|f| {
            ToolProjectionSpec::from_func(f, None)
                .with_tier3(is_roster_admin_tier3_tool(&f.name))
        })
        .collect();
    if !specs.is_empty() && host_store.scope_token().is_none() {
        let has_auth_tok = std::env::var_os(impromptu_store::STORE_AUTH_TOKEN_ENV).is_some();
        let sync_caller = if !host_store.backend().is_remote_rpc() {
            Some(impromptu_store::store_caller())
        } else {
            match impromptu_core::state::inspect_sovereign_roster(host_store.backend().as_ref()) {
                Ok(summary) => summary.sole_active_owner().map(impromptu_store::Caller::new),
                Err(e) if e.starts_with("permission denied:") && has_auth_tok => None,
                Err(e) => return Err(e),
            }
        };
        if let Some(sync_caller) = sync_caller {
            if let Err(e) = sync_tools_into_store(&host_store, &sync_caller, &specs) {
                if !e.starts_with("permission denied:") || !has_auth_tok {
                    return Err(e);
                }
            }
        }
    }
    let mut runtime = ToolAccessRuntime::with_store(host_store, principal)
        .with_session_grants(session_grants)
        .with_trusted_context(trusted_ctx)
        .with_rbac_enabled(rbac_enabled)
        .with_tool_specs(specs);
    if let Some(ref role) = role_opt {
        runtime = runtime.with_role(role);
    }
    let access_policy = ToolAccessPolicy::new(policy, runtime);
    let auth: std::sync::Arc<dyn impromptu_turn::ToolAuthorizer> =
        std::sync::Arc::new(access_policy.clone());
    ctx.extensions.insert(auth);
    ctx.extensions.insert(access_policy);
    if !ctx
        .extensions
        .contains::<std::sync::Arc<dyn impromptu_core::tool::ToolAuthorizer>>()
    {
        let net_auth: std::sync::Arc<dyn impromptu_core::tool::ToolAuthorizer> =
            std::sync::Arc::new(crate::net_authorizer::StoreNetAuthorizer::default());
        ctx.extensions.insert(net_auth);
    }
    install_model_swap_guard(ctx);
    Ok(())
}
