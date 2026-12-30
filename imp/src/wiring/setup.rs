use super::oop::{
    build_plugin_bootstrap_and_hello, prepare_oop_plugins, register_oop_models, ModelWiringHook,
    OopPluginWireOpts, PluginHelloOpts,
};
use super::store_swarm::{
    register_for_run, wire_net_client, OopWireState, DEFAULT_AGENT_SYSTEM_PROMPT,
};
use super::{
    attach_oop_store, resolve_get_input, store_wiring_opts, wire_store_agent_context,
    wire_tool_access,
};
use crate::{is_headless, AgentCli, EngineCommand, EventRouter, DEFAULT_COMMAND_TIMEOUT_SECS};
use impromptu_core::Context;
use impromptu_core::pkg::runtime::{
    trace_id, TRUSTED_CONFIG_PATH, TRUSTED_TIMEOUT_SECS, TRUSTED_TRACE_ID,
};
use impromptu_core::plugin::PluginSpec;
use impromptu_turn::ContextTurnExt;
use impromptu_services::services::AgentServices;
use impromptu_services::GetInput;
use impromptu_swarm::StoreWireResult;
use impromptu_turn::{Turn, TurnRetry};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static NEXT_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) type PluginHook = Box<dyn FnOnce(&mut Context) + Send>;

pub(crate) struct PluginSetupHooks<'a> {
    pub(crate) bin: &'a str,
    pub(crate) plugin_env: &'a BTreeMap<String, BTreeMap<String, String>>,
    pub(crate) extra_plugins: Vec<PluginSpec>,
    pub(crate) model_wiring: Option<ModelWiringHook>,
    pub(crate) reg_plugins: Vec<PluginHook>,
    pub(crate) remote_transport: Option<Arc<dyn impromptu_swarm::RemoteTransport>>,
}

pub(crate) struct AgentContextInitOpts<'a> {
    pub(crate) cli: &'a AgentCli,
    pub(crate) cmd: &'a EngineCommand,
    pub(crate) cfg: Option<&'a Path>,
    pub(crate) bin: &'a str,
    pub(crate) services: &'a AgentServices,
    pub(crate) fallback_principal: Option<&'a str>,
    pub(crate) headless_ui_daemon: bool,
    pub(crate) init_plugin_state: BTreeMap<String, Value>,
    pub(crate) input_handler: Option<impromptu_services::InputHandler>,
    pub(crate) event_router: &'a Arc<EventRouter>,
    pub(crate) turn_scope: Option<crate::scope_binding::TurnScopeSpec>,
    pub(crate) scope_secret: Option<crate::scope_binding::ScopeSigningSecret>,
}

pub(crate) struct BootstrapBuildOpts<'a> {
    pub(crate) cli: &'a AgentCli,
    pub(crate) cmd: &'a EngineCommand,
    pub(crate) cfg: Option<&'a Path>,
    pub(crate) w: &'a StoreWireResult,
    pub(crate) dir: &'a Path,
    pub(crate) sess: &'a str,
    pub(crate) bin: &'a str,
    pub(crate) headless: bool,
    pub(crate) cmd_timeout: u64,
}

pub(crate) struct PluginModelWireOpts<'a> {
    pub(crate) cli: &'a AgentCli,
    pub(crate) cmd: &'a EngineCommand,
    pub(crate) cfg: Option<&'a Path>,
    pub(crate) services: &'a AgentServices,
    pub(crate) w: &'a StoreWireResult,
    pub(crate) get_input: &'a GetInput,
    pub(crate) bootstrap_opts: PluginHelloOpts<'a>,
    pub(crate) headless: bool,
    pub(crate) hooks: PluginSetupHooks<'a>,
}

pub(crate) fn init_agent_context(
    opts: AgentContextInitOpts<'_>,
) -> Result<(Context, StoreWireResult, GetInput, String, u64), String> {
    let AgentContextInitOpts {
        cli,
        cmd,
        cfg,
        bin,
        services,
        fallback_principal,
        headless_ui_daemon,
        init_plugin_state,
        input_handler,
        event_router,
        turn_scope,
        scope_secret,
    } = opts;
    let o = &cli.opts;
    let is_ka = matches!(cmd, EngineCommand::Run { keep_alive: true, .. });
    let cli_bearer = match cmd {
        EngineCommand::Emit { bearer_token_env: Some(var), .. } => {
            Some(crate::cli::read_cli_token_from_env("--bearer-token-env", var)?)
        }
        _ => None,
    };
    let mut ctx = Context::default();
    impromptu_core::child::arm_parent_death_signal(&ctx.cancel);
    impromptu_turn::install_host_hooks(&mut ctx);
    ctx.set_system_prompt(DEFAULT_AGENT_SYSTEM_PROMPT);
    services.apply_diagnostics(bin, &mut ctx);
    let cmd_timeout = o.timeout.unwrap_or(DEFAULT_COMMAND_TIMEOUT_SECS).max(1);
    ctx.set_trusted(TRUSTED_TIMEOUT_SECS, cmd_timeout);
    cfg.map(|p| ctx.set_trusted(TRUSTED_CONFIG_PATH, p.to_string_lossy().as_ref()));
    if matches!(cmd, EngineCommand::Emit { stdio: false, .. }) {
        ctx.set_trusted("operator_cli_emit", "true");
    }
    wire_net_client(&mut ctx, cfg, cli_bearer.as_deref(), event_router)?;
    for (k, v) in init_plugin_state {
        ctx.plugin_state_insert(k, v);
    }
    if cli.model.is_some() || cli.context_tokens.is_some() {
        let v = json!({ "model": cli.model, "context_tokens": cli.context_tokens });
        if ctx.plugin_state_get("model_hint").is_none() {
            ctx.plugin_state_insert("model_hint", v);
        }
    }
    {
        let mut cli_ov = impromptu_services::settings::CliSettingsOverrides::default();
        if let Some(ref m) = cli.model {
            cli_ov.push("models.default", json!(m), "--model");
        }
        if let Some(t) = o.timeout {
            cli_ov.push("plugins.shell.timeout_secs", json!(t), "--timeout");
        }
        if let Some(ref s) = o.skills {
            cli_ov.push("skills.skills_cli", json!(s.display().to_string()), "--skills");
        }
        if let Some(ref b) = o.bashrc {
            cli_ov.push("plugins.shell.bashrc", json!(b.display().to_string()), "--bashrc");
        }
        if let Some(ref p) = o.principal {
            cli_ov.push("store.principal", json!(p), "--principal");
        }
        if let Some(ref r) = cli.role {
            cli_ov.push("store.role", json!(r), "--role");
        }
        if let Some(ref sp) = o.store {
            cli_ov.push(
                "store.path",
                json!(impromptu_store::redact_store_url_secrets(&sp.to_string_lossy())),
                "--store",
            );
        }
        if let Some(port) = o.ui_port {
            cli_ov.push("ui.port", json!(port), "--ui-port");
        }
        if o.ui {
            cli_ov.push("ui.enabled", json!(true), "--ui");
        }
        if o.verbose {
            cli_ov.push("telemetry.verbose", json!(true), "--verbose");
        }
        if !cli_ov.is_empty() {
            ctx.extensions.insert(cli_ov);
        }
    }
    let resolved_store_override = super::resolve_cli_store_override(cli, cfg)?;
    let mut sw_opts = store_wiring_opts(cli, cfg, fallback_principal, is_ka, headless_ui_daemon);
    sw_opts.store_override = resolved_store_override.as_deref();
    // `init_services_for_cli_with_builtins_and_daemon` already ran shared-store daemon startup
    // inside `AgentServices::init`; prevent `wire_store_agent_lifecycle` from retrying if
    // best-effort `auto_shared_store` returned `None`.
    sw_opts.host_shared_store = false;
    sw_opts.auto_shared_store = false;
    if sw_opts.store_socket.is_none() {
        sw_opts.store_socket = services.store_socket.as_deref();
    }
    let scope_requested =
        turn_scope.is_some() || o.scope_id.is_some() || o.scope_token_env.is_some();
    if scope_requested {
        let store_path_hint = o.store.as_deref().or(services.store_path.as_deref());
        let lookup = crate::scope_binding::ScopeSecretLookup {
            store_path: store_path_hint,
            store_socket: sw_opts.store_socket,
            ..Default::default()
        };
        let resolved_secret = match scope_secret {
            Some(s) => Some(s),
            None => crate::scope_binding::resolve_store_scope_secret(lookup)?,
        };
        let cli_scope = o
            .scope_id
            .as_deref()
            .map(|s| impromptu_store::validate_scope_id(s.trim()).map(str::to_string))
            .transpose()
            .map_err(|e| e.to_string())?;
        let scoped_host: Arc<dyn impromptu_swarm::SwarmStoreHost> =
            if let Some(ref token_var) = o.scope_token_env {
                if turn_scope.is_some() {
                    return Err(
                        "cannot combine --scope-token-env with an explicit Agent::with_turn_scope"
                            .into(),
                    );
                }
                let raw_tok = crate::scope_binding::read_scope_token_from_env(
                    "--scope-token-env",
                    token_var,
                )?;
                let secret = resolved_secret.ok_or_else(|| {
                    format!(
                        "--scope-token-env requires a Store signing secret (set {} or provide a 0600 .token sidecar) to verify in-process tokens",
                        impromptu_store::STORE_ADMIN_TOKEN_ENV
                    )
                })?;
                crate::swarm_store_host::ScopedSwarmStoreHost::for_signed_token(
                    raw_tok, cli_scope, secret,
                )
            } else {
                let spec = match (turn_scope, cli_scope) {
                    (Some(ts), Some(cs)) if ts.scope_id != cs => {
                        return Err(format!(
                            "conflicting turn scope_id '{}' vs --scope-id '{cs}'",
                            ts.scope_id
                        ));
                    }
                    (Some(ts), _) => ts,
                    (None, Some(cs)) => crate::scope_binding::TurnScopeSpec::for_scope(&cs)?,
                    (None, None) => return Err("missing turn scope_id".into()),
                };
                let secret = match resolved_secret {
                    Some(s) => s,
                    None => crate::scope_binding::ScopeSigningSecret::generate_ephemeral()?,
                };
                crate::swarm_store_host::ScopedSwarmStoreHost::for_spec(spec, secret)
            };
        ctx.extensions.insert(Arc::clone(&scoped_host));
        ctx.extensions.insert(crate::scoped_services_turn_host());
        sw_opts.store_host = Some(scoped_host);
    }
    let w = wire_store_agent_context(
        &mut ctx,
        cfg,
        cli.model.as_deref(),
        cli.role.as_deref(),
        o.principal.as_deref(),
        sw_opts,
    )?;
    if scope_requested && w.store.is_none() {
        return Err(
            "--scope-id / --scope-token-env requires an attached Store (pass --store or configure [store])"
                .into(),
        );
    }
    let seq = NEXT_SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    let sess = format!("{bin}-{}-{seq}", std::process::id());
    let headless = is_headless(cmd, o.output_format);
    let eff_role = w.resolved_role.as_deref().or(cli.role.as_deref());
    let role_tool_policy = super::store_swarm::load_effective_tool_policy(cfg, eff_role)?;
    let base_tool_policy = impromptu_services::ToolPolicy::from_role_and_env(
        eff_role,
        role_tool_policy.as_ref(),
        false,
    )
    .apply_config_path(cfg)?;
    ctx.install(&base_tool_policy)?;
    let imp_headless = matches!(
        std::env::var("IMP_HEADLESS").as_deref().map(str::trim),
        Ok("1" | "true" | "TRUE")
    );
    let get_input = resolve_get_input(&ctx, &w, input_handler, headless, imp_headless);
    get_input.register(&mut ctx);
    Ok((ctx, w, get_input, sess, cmd_timeout))
}

pub(crate) fn build_bootstrap_opts<'a>(opts: BootstrapBuildOpts<'a>) -> PluginHelloOpts<'a> {
    let BootstrapBuildOpts { cli, cmd, cfg, w, dir, sess, bin, headless, cmd_timeout } = opts;
    PluginHelloOpts {
        bin_name: bin,
        cfg_path: cfg,
        store_path: w.resolved_store_path.as_deref(),
        store_socket: w.store_socket.as_deref(),
        state_dir_path: dir,
        session: sess,
        headless,
        record_tape: !matches!(cmd, EngineCommand::Serve { .. } | EngineCommand::Emit { .. }),
        verbose: cli.opts.verbose,
        output_format: cli.opts.output_format,
        cmd_timeout,
    }
}

pub(crate) async fn wire_plugins_and_models(
    ctx: &mut Context,
    opts: PluginModelWireOpts<'_>,
) -> Result<(OopWireState, Option<impromptu_swarm::ErrorRelay>), String> {
    let PluginModelWireOpts {
        cli,
        cmd,
        cfg,
        services,
        w,
        get_input,
        bootstrap_opts,
        headless,
        hooks,
    } = opts;
    if trace_id(&ctx.trusted()).is_none() {
        static NEXT_TRACE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let seq = NEXT_TRACE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tid = format!("imp-{}-{ts_ms}-{seq}", std::process::id());
        ctx.set_trusted(TRUSTED_TRACE_ID, serde_json::json!(tid));
    }
    let bootstrap = build_plugin_bootstrap_and_hello(ctx, cli, bootstrap_opts);
    let has_custom_model_wiring = hooks.model_wiring.is_some();
    let oop_wire = prepare_oop_plugins(
        ctx,
        services,
        cmd,
        bootstrap,
        OopPluginWireOpts {
            bin: hooks.bin,
            plugin_env: hooks.plugin_env,
            extra_plugins: hooks.extra_plugins,
            has_custom_model_wiring,
        },
    )
    .await?;
    attach_oop_store(&oop_wire, w)?;
    let is_ka = matches!(cmd, EngineCommand::Run { keep_alive: true, .. });
    let reg = !matches!(cmd, EngineCommand::Emit { .. });
    let err_relay = register_for_run(ctx, cli, cfg, w, is_ka, reg, hooks.remote_transport)?;
    Turn::from_config_path(cfg)?.register(ctx);
    if let Some(retry) = TurnRetry::from_config_path_for_role(cfg, cli.role.as_deref())? {
        retry.register(ctx);
    }
    hooks.reg_plugins.into_iter().for_each(|r| r(ctx));
    if let Some(hook) = hooks.model_wiring {
        let recovered = w.store.as_ref().map(crate::swarm_store_host::recover_host_swarm_store);
        hook(
            ctx,
            &oop_wire.models,
            &services.config.root,
            w.resolved_model.as_deref(),
            recovered.as_ref(),
            !headless,
        );
    } else {
        register_oop_models(ctx, &oop_wire, services, w, headless).await;
    }
    wire_tool_access(ctx, w, get_input)?;
    Ok((oop_wire, err_relay))
}
