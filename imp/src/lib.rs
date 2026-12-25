//! Standalone OSS runnable agent runtime (`impromptu`) composing `core` +
//! `plugins/*` (with [`UiBackend`] inversion for embedded or detached `imp ui`).

pub mod builtins;
pub mod cli;
pub mod default_config;
pub mod event_router;
mod repl;
mod runner;
pub mod widgets;
mod wiring;

pub use builtins::{
    backfill_and_validate_builtin_store, builtin_strict_graph_schema_registry,
    configure_builtin_store_schemas, oss_builtin_entries, register_builtin_graph_schemas,
    register_extra_graph_schemas, register_oss_builtins, register_self_store_daemon,
    resolve_store_server_uses_postgres, run_store_server, run_store_server_with_opts,
    ExtraGraphSchemaFn, StoreServerCliOpts, OSS_BUILTIN_PLUGIN_NAMES,
};
pub use cli::{
    is_headless, parse_output_schema, AgentCli, AgentCliWith, EngineCommand, EngineOpts,
    InspectArgs, InspectCommand, OutputFormat, PluginCommand, UiCommand,
};
pub use event_router::EventRouter;
pub use impromptu_services::services::{
    AgentConfigState, AgentModelsState, AgentOopPluginsState, AgentServices, AgentServicesInitOpts,
    AgentToolsState, DiagnosticSeverity, StartupDiagnostic,
};
pub use impromptu_swarm::{
    attach_error_escalation, register_agent_spec, wire_store_agent_lifecycle, Actor, ActorBridge,
    ActorBridgeConfig, ActorUpsertReq, ErrorRelay, InprocForkMode, InprocLifetime, InprocOptions,
    InprocStateMode, InprocWorkspaceMode, Spawn, SpawnConfig, SpawnHandle, SpawnLimits,
    StoreAgentSpec, StoreWireResult, StoreWiringOpts, WiredStore, DEFAULT_SPAWN_SCHEME,
    INPROC_SCHEME, MAX_CHILDREN_PER_PARENT, MAX_SPAWN_DEPTH, PROC_SCHEME, REPLY_BOUNDARY_PROMPT,
    STDIO_SCHEME, UNIX_SCHEME,
};
pub use impromptu_turn::{
    run_single_turn_prompt, run_turn_loop, Turn, TurnConfig, TurnRetry, TURN_RETRY_NAME,
};
pub use runner::RunOutcome;
pub use widgets::{UiBackend, UiCliArgs, UiHandle, UiWireOpts};
pub use wiring::{
    init_services_for_cli, resolve_effective_oop_specs, wire_store_agent_context,
    DEFAULT_AGENT_SYSTEM_PROMPT,
};

use clap::Parser;
use impromptu_core::config as ic;
use impromptu_core::plugin::{ModelDecl, PluginSpec};
use impromptu_core::Context;
pub use impromptu_services::auto_update::{build_version, set_build_version};
use impromptu_models::PluginModel;
use impromptu_store::Store;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
pub use wiring::ModelWiringHook;
use wiring::{
    build_bootstrap_opts, init_agent_context, wire_plugins_and_models, AgentContextInitOpts,
    BootstrapBuildOpts, PluginHook, PluginModelWireOpts, PluginSetupHooks,
};

pub(crate) const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 120;

pub struct EngineRunOpts<'a> {
    pub bin_name: &'a str,
    pub dir: &'a Path,
    pub cfg_path: Option<&'a Path>,
    pub session: &'a str,
    pub resume: Option<&'a str>,
    pub fork: Option<&'a str>,
    pub output_format: OutputFormat,
    pub output_schema: Option<Value>,
    pub verbose: bool,
    pub has_bg: bool,
    pub print_banner: bool,
}

type DefaultConfigFn = Arc<dyn Fn() -> Result<Option<PathBuf>, String> + Send + Sync>;

#[derive(Default)]
pub struct Agent {
    cli: Option<AgentCli>,
    pub event_router: Arc<EventRouter>,
    pub fallback_principal: Option<String>,
    pub has_bg: bool,
    pub bin_name: Option<String>,
    pub print_banner: Option<bool>,
    pub ui: Option<Box<dyn UiBackend>>,
    pub ui_detached: bool,
    pub builtin_plugin_roots: Vec<std::path::PathBuf>,
    input_handler: Option<impromptu_services::InputHandler>,
    pub init_plugin_state: BTreeMap<String, Value>,
    plugin_env: BTreeMap<String, BTreeMap<String, String>>,
    default_config: Option<DefaultConfigFn>,
    extra_plugins: Vec<PluginSpec>,
    model_wiring: Option<ModelWiringHook>,
    pub(crate) remote_transport: Option<Arc<dyn impromptu_swarm::RemoteTransport>>,
    plugins: Vec<PluginHook>,
}

impl Agent {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_cli(mut self, cli: AgentCli) -> Self {
        self.cli = Some(cli);
        self
    }
    pub fn with_ui<U: UiBackend + 'static>(mut self, ui: U) -> Self {
        self.ui = Some(Box::new(ui));
        self
    }
    pub fn with_detached_ui<U: UiBackend + 'static>(mut self, ui: U) -> Self {
        self.ui = Some(Box::new(ui));
        self.ui_detached = true;
        self
    }
    pub fn with_input_handler(mut self, handler: impromptu_services::InputHandler) -> Self {
        self.input_handler = Some(handler);
        self
    }
    pub fn with_remote_transport(
        mut self,
        remote: Arc<dyn impromptu_swarm::RemoteTransport>,
    ) -> Self {
        self.remote_transport = Some(remote);
        self
    }
    pub fn with_plugin_env(
        mut self,
        plugin: impl Into<String>,
        key: impl Into<String>,
        val: impl Into<String>,
    ) -> Self {
        self.plugin_env.entry(plugin.into()).or_default().insert(key.into(), val.into());
        self
    }
    pub fn with_plugin_envs<I, K, V>(mut self, plugin: impl Into<String>, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let entry = self.plugin_env.entry(plugin.into()).or_default();
        for (k, v) in vars {
            entry.insert(k.into(), v.into());
        }
        self
    }
    pub fn with_default_config(
        mut self,
        f: impl Fn() -> Result<Option<PathBuf>, String> + Send + Sync + 'static,
    ) -> Self {
        self.default_config = Some(Arc::new(f));
        self
    }
    pub fn with_plugin_specs(mut self, specs: Vec<PluginSpec>) -> Self {
        self.extra_plugins.extend(specs);
        self
    }
    pub fn with_model_wiring<F>(mut self, hook: F) -> Self
    where
        F: FnOnce(
                &mut Context,
                &[(String, ModelDecl, PluginModel)],
                &Value,
                Option<&str>,
                Option<&Store>,
                bool,
            ) + Send
            + 'static,
    {
        self.model_wiring = Some(Box::new(hook));
        self
    }
    pub fn with_builtin_plugin_roots(
        mut self,
        roots: impl IntoIterator<Item = std::path::PathBuf>,
    ) -> Self {
        self.builtin_plugin_roots.extend(roots);
        self
    }
    pub fn hook(mut self, f: impl FnOnce(&mut Context) + Send + 'static) -> Self {
        self.plugins.push(Box::new(f));
        self
    }
    pub fn with_plugin_state(mut self, key: impl Into<String>, value: Value) -> Self {
        self.init_plugin_state.insert(key.into(), value);
        self
    }
    fn resolve_cfg_path(&self, cli: &AgentCli) -> Result<Option<PathBuf>, String> {
        match ic::resolve_config_path(cli.opts.config.as_deref()) {
            Some(p) => Ok(Some(p)),
            None => match &self.default_config {
                Some(f) => f(),
                None => Ok(None),
            },
        }
    }

    pub async fn run(mut self) -> Result<(), String> {
        if impromptu_core::plugin::maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), build_version())
        {
            return Ok(());
        }
        register_oss_builtins();
        let cli = self.cli.take().unwrap_or_else(AgentCli::parse);
        let bin = self.bin_name.as_deref().unwrap_or("imp");
        let cmd = cli.command.clone().unwrap_or_default();
        if cli.resume.is_some() && cli.opts.fork.is_some() {
            return Err("--resume and --fork are mutually exclusive".into());
        }
        if let Some(res) = cli::dispatch_cli_command(&cli, self.ui.as_deref()).await {
            return res;
        }
        if let EngineCommand::Inspect(ref args) = cmd {
            let ro_cfg = ic::resolve_config_path(cli.opts.config.as_deref());
            return cli::inspect::run_inspect_command(
                &cli,
                args,
                ro_cfg.as_deref(),
                &self.builtin_plugin_roots,
            )
            .await;
        }
        let dir = ic::state_dir();
        let cfg_p = self.resolve_cfg_path(&cli)?;
        let cfg = cfg_p.as_deref();
        let has_br = cli.resume.is_some() || cli.opts.fork.is_some();
        let (ui_preset, ui_detached) = (self.ui, self.ui_detached);
        if let EngineCommand::Ui(a) = cmd {
            return widgets::run_subcommand(
                cli.opts.store.as_deref(),
                cfg,
                has_br,
                a,
                ui_preset.as_deref(),
            )
            .await;
        }
        let headless_ui = ui_preset.is_none() || ui_detached;
        if headless_ui
            && (cli.opts.ui || widgets::is_ui_enabled(cfg)?)
            && cli
                .opts
                .store
                .as_deref()
                .is_some_and(|p| impromptu_store::is_memory_target(&p.to_string_lossy()))
        {
            return Err(
                "detached --ui requires a SQLite or remote --store target (cannot share an in-memory store across processes)"
                    .into(),
            );
        }
        let schema = cli.opts.output_schema.as_deref().map(parse_output_schema).transpose()?;
        let services = wiring::init_services_for_cli_with_builtins_and_daemon(
            &cli,
            cfg,
            &self.builtin_plugin_roots,
            headless_ui,
        )?;
        let (mut ctx, w, get_input, sess, cmd_timeout) =
            init_agent_context(AgentContextInitOpts {
                cli: &cli,
                cmd: &cmd,
                cfg,
                bin,
                services: &services,
                fallback_principal: self.fallback_principal.as_deref(),
                headless_ui_daemon: headless_ui,
                init_plugin_state: self.init_plugin_state,
                input_handler: self.input_handler,
                event_router: &self.event_router,
            })?;
        let headless = is_headless(&cmd, cli.opts.output_format);
        let idle = !cli::is_remote_only_emit(&cmd)
            && matches!(
                cmd,
                EngineCommand::Run { prompt: None, keep_alive: false, .. } | EngineCommand::Repl
            );
        let ui_target = widgets::WireUiTarget {
            resolved_store: w.resolved_store_path.as_deref().or(services.store_path.as_deref()),
            store_socket: w.store_socket.as_deref(),
            builtin_plugin_roots: &self.builtin_plugin_roots,
        };
        // Pre-register a shared `PluginReloadHandle` before `wire_ui` so the embedded UI
        // settings endpoint receives live `config/reload` slots + bootstrap plugin overrides once
        // `wire_plugins_and_models` prepares OOP plugins.
        ctx.extensions.insert(impromptu_core::plugin::PluginReloadHandle::default());
        let (has_ui_bg, ui_srv) = widgets::wire_ui(
            ui_preset.as_deref(),
            ui_detached,
            &cli.opts,
            ui_target,
            idle,
            &mut ctx,
        )
        .await?;
        let bootstrap_opts = build_bootstrap_opts(BootstrapBuildOpts {
            cli: &cli,
            cmd: &cmd,
            cfg,
            w: &w,
            dir: &dir,
            sess: &sess,
            bin,
            headless,
            cmd_timeout,
        });
        let (oop_wire, err_relay) = match wire_plugins_and_models(
            &mut ctx,
            PluginModelWireOpts {
                cli: &cli,
                cmd: &cmd,
                cfg,
                services: &services,
                w: &w,
                get_input: &get_input,
                bootstrap_opts,
                headless,
                hooks: PluginSetupHooks {
                    bin,
                    plugin_env: &self.plugin_env,
                    extra_plugins: self.extra_plugins,
                    model_wiring: self.model_wiring,
                    reg_plugins: self.plugins,
                    remote_transport: self.remote_transport,
                },
            },
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                if let Some(h) = ui_srv {
                    h.shutdown().await;
                }
                return Err(e);
            }
        };
        let spawn_handle = ctx.extensions.get::<SpawnHandle>();
        if let Some(ref sh) = spawn_handle {
            sh.sync_context(&ctx);
        }
        let run_hb = wiring::start_run_heartbeat(&cmd, &mut ctx, &w);
        let opts = EngineRunOpts {
            bin_name: bin,
            dir: &dir,
            cfg_path: cfg,
            session: &sess,
            resume: cli.resume.as_deref(),
            fork: cli.opts.fork.as_deref(),
            output_format: cli.opts.output_format,
            output_schema: schema,
            verbose: cli.opts.verbose,
            has_bg: w.watcher_bg || has_ui_bg || oop_wire.has_bg || self.has_bg,
            print_banner: self.print_banner.unwrap_or(true),
        };
        let res = execute_engine_command(cmd, &mut ctx, opts).await;
        if let Some(hb) = run_hb {
            hb.shutdown().await;
        }
        if let Some(sh) = spawn_handle {
            sh.clear_base_context();
        }
        if let Some(srv) = ui_srv {
            srv.shutdown().await;
        }
        let res = match res {
            Err(ref err) if impromptu_swarm::checkpoint::is_checkpointed_pause_error(&ctx, err) => {
                Ok(())
            }
            other => {
                other.inspect_err(|err| err_relay.iter().for_each(|r| r.notify_fatal_exit(err)))
            }
        };
        drop(err_relay);
        drop(w);
        drop(ctx);
        drop(oop_wire);
        res
    }
}

pub async fn execute_engine_command(
    cmd: EngineCommand,
    ctx: &mut Context,
    opts: EngineRunOpts<'_>,
) -> Result<(), String> {
    if let EngineCommand::Store { listen, backend, database_url, scope } = cmd {
        return run_store_server_with_opts(StoreServerCliOpts {
            listen: listen.as_deref(),
            backend: backend.as_deref(),
            database_url: database_url.as_deref(),
            scope: scope.as_deref(),
            config_path: opts.cfg_path,
        })
        .await;
    }
    if let EngineCommand::Flywheel { args } = cmd {
        return builtins::run_flywheel_cli(&args, opts.output_format == OutputFormat::Json).await;
    }
    if let EngineCommand::Plugin { command } = cmd {
        return cli::plugin::run_plugin_command(&command, opts.cfg_path, opts.output_format, &[])
            .await;
    }
    if let EngineCommand::Inspect(args) = cmd {
        let mut synth = AgentCli::parse_from(["imp"]);
        synth.opts.config = opts.cfg_path.map(Path::to_path_buf);
        synth.opts.output_format = opts.output_format;
        synth.opts.verbose = opts.verbose;
        return cli::inspect::run_inspect_command(&synth, &args, opts.cfg_path, &[]).await;
    }
    if !is_headless(&cmd, opts.output_format) {
        opts.print_banner.then(|| println!("[{}] Harness v{}", opts.bin_name, build_version()));
    }
    runner::dispatch_engine_command(cmd, ctx, opts).await
}
