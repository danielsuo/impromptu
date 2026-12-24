//! In-process registration of all 29 first-party OSS plugins over the `core::rpc` boundary.
//!
//! Each entry wraps the plugin's existing `serve_io` / `run_plugin_io` entrypoint over a
//! `tokio::io::duplex` stream so `imp` (and downstream binaries built atop `impromptu`) host
//! first-party OSS plugins without spawning standalone child binaries, while keeping the
//! `core::rpc` contract and external third-party OOP spawning intact.

use impromptu_core::config::resolve_config_path;
use impromptu_core::plugin::{register_builtin_plugins, BuiltinEntry, InprocLaunch};
use impromptu_turn::ContextToolExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};

// Non-unifying build graphs compile the SQLite-enabled store as a separate
// `impromptu_store_sqlite` target (`--cfg=split_store_sqlite`), whereas Cargo
// unifies the `sqlite` feature onto `impromptu_store` directly.
#[cfg(not(split_store_sqlite))]
use impromptu_store::rpc_server as store_sqlite_rpc;
#[cfg(split_store_sqlite)]
use impromptu_store_sqlite::rpc_server as store_sqlite_rpc;

/// Canonical names of all 29 first-party OSS plugins linked in-process into `impromptu`.
pub const OSS_BUILTIN_PLUGIN_NAMES: &[&str] = &[
    "acp",
    "agents",
    "claude",
    "codemode",
    "codex",
    "compaction",
    "cron",
    "feedback",
    "flywheel",
    "fs",
    "gemini",
    "github",
    "knowledge",
    "mcp",
    "models",
    "net",
    "postgres_store",
    "rbac",
    "shell",
    "skills",
    "speech2text",
    "store",
    "swarm",
    "tape",
    "tasks",
    "telemetry",
    "turn",
    "workbench",
    "workspace",
];

const SWARM_CONSUMED: &[&str] = &[
    impromptu_store::EVENT_STORE_COMMIT_BEFORE,
    impromptu_store::EVENT_STORE_COMMIT_AFTER,
    impromptu_swarm::EVENT_CRON_TICK,
    impromptu_swarm::EVENT_TASK_UNBLOCKED,
    impromptu_swarm::EVENT_TASK_APPROVED,
    impromptu_swarm::EVENT_REVIEW_CHANGES_REQUESTED,
    impromptu_swarm::EVENT_WAKE_DISPATCH,
];

fn launch_cfg_path(launch: &InprocLaunch) -> Option<PathBuf> {
    launch.config_path().or_else(|| resolve_config_path(None))
}

/// Builds the [`BuiltinEntry`] list for all 29 first-party OSS plugins.
pub fn oss_builtin_entries() -> Vec<BuiltinEntry> {
    vec![
        BuiltinEntry::new(
            "acp",
            "impromptu-acp",
            Some(include_str!("../../plugins/acp/plugin.toml")),
            |launch, r, w| async move {
                impromptu_acp::run_plugin_io_with_scoped_secrets(r, w, launch.spec.scoped_secrets)
                    .await
            },
        ),
        BuiltinEntry::new(
            "agents",
            "impromptu-agents",
            Some(include_str!("../../plugins/agents/plugin.toml")),
            |launch, r, w| async move {
                impromptu_agents::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "claude",
            "impromptu-claude",
            Some(include_str!("../../plugins/claude/plugin.toml")),
            |launch, r, w| async move {
                impromptu_claude::run_plugin_io_with_scoped_secrets(
                    r,
                    w,
                    launch.spec.scoped_secrets,
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "codemode",
            "impromptu-codemode",
            Some(include_str!("../../plugins/codemode/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch_cfg_path(&launch);
                impromptu_codemode::run_stdio_plugin_with_io(cfg.as_deref(), r, w).await
            },
        ),
        BuiltinEntry::new(
            "codex",
            "impromptu-codex",
            Some(include_str!("../../plugins/codex/plugin.toml")),
            |launch, r, w| async move {
                impromptu_codex::run_plugin_io_with_scoped_secrets(r, w, launch.spec.scoped_secrets)
                    .await
            },
        ),
        BuiltinEntry::new(
            "compaction",
            "impromptu-compaction",
            Some(include_str!("../../plugins/compaction/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch_cfg_path(&launch);
                let rt = impromptu_compaction::CompactionRuntime::from_config_path(cfg.as_deref());
                impromptu_compaction::run_plugin_io(r, w, rt).await
            },
        ),
        BuiltinEntry::new(
            "cron",
            "impromptu-cron",
            Some(include_str!("../../plugins/cron/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch_cfg_path(&launch);
                let rt = impromptu_cron::CronRuntime::from_config_path(cfg.as_deref());
                impromptu_cron::run_plugin_io(r, w, rt).await
            },
        ),
        BuiltinEntry::new(
            "feedback",
            "impromptu-feedback",
            Some(include_str!("../../plugins/feedback/plugin.toml")),
            |launch, r, w| async move {
                impromptu_feedback::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "flywheel",
            "impromptu-flywheel",
            Some(include_str!("../../plugins/flywheel/plugin.toml")),
            |launch, r, w| async move {
                impromptu_flywheel::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "fs",
            "impromptu-fs",
            Some(include_str!("../../plugins/fs/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_fs::run_plugin_io_with_env(cfg.as_deref(), launch.spec.env, r, w).await
            },
        ),
        BuiltinEntry::new(
            "gemini",
            "impromptu-gemini",
            Some(include_str!("../../plugins/gemini/plugin.toml")),
            |launch, r, w| async move {
                impromptu_gemini::run_gemini_plugin_io_with_scoped_secrets(
                    r,
                    w,
                    launch.spec.scoped_secrets,
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "github",
            "impromptu-github",
            Some(include_str!("../../plugins/github/plugin.toml")),
            |launch, r, w| async move {
                impromptu_github::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "knowledge",
            "impromptu-knowledge",
            Some(include_str!("../../plugins/knowledge/plugin.toml")),
            |launch, r, w| async move {
                impromptu_knowledge::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "mcp",
            "impromptu-mcp",
            Some(include_str!("../../plugins/mcp/plugin.toml")),
            |_launch, r, w| async move { impromptu_mcp::run_mcp_plugin_io(r, w).await },
        ),
        BuiltinEntry::new(
            "models",
            "impromptu-models",
            Some(include_str!("../../plugins/models/plugin.toml")),
            |_launch, r, w| async move { impromptu_models::oop_bin::run_models_plugin_io(r, w).await },
        ),
        BuiltinEntry::new(
            "net",
            "impromptu-net",
            Some(include_str!("../../plugins/net/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                let defer_listen = launch.has_arg("--defer-listen");
                impromptu_net::run_plugin_io_from_config(r, w, cfg.as_deref(), defer_listen)
                    .await
                    .map_err(|e| e.to_string())
            },
        ),
        BuiltinEntry::new(
            "rbac",
            "impromptu-rbac",
            Some(include_str!("../../plugins/services/plugin.toml")),
            |_launch, r, w| async move {
                impromptu_services::rbac::build_rbac_oop_plugin()
                    .serve_io(r, w)
                    .await
            },
        ),
        BuiltinEntry::new(
            "shell",
            "impromptu-shell",
            Some(include_str!("../../plugins/shell/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_shell::run_plugin_io_with_env(cfg.as_deref(), launch.spec.env, r, w).await
            },
        ),
        BuiltinEntry::new(
            "skills",
            "impromptu-skills",
            Some(include_str!("../../plugins/skills/plugin.toml")),
            |launch, r, w| async move {
                impromptu_skills::plugin::run_plugin_io_with_env(r, w, launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "postgres_store",
            "impromptu-postgres-store",
            Some(include_str!("../../plugins/postgres_store/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_postgres_store::run_plugin_io_with_config_and_env(
                    cfg.as_deref(),
                    &launch.spec.env,
                    r,
                    w,
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "store",
            "impromptu-store",
            Some(include_str!("../../plugins/store/plugin.toml")),
            |launch, r, w| async move {
                let opener = Arc::new(store_sqlite_rpc::SharedStoreOpener::new(
                    store_sqlite_rpc::SqliteStoreOpener,
                ));
                let operator_cfg = launch.config_path();
                let init: store_sqlite_rpc::StoreInitFn = Arc::new(move |store, cfg_path| {
                    configure_sqlite_rpc_store_schemas(store, operator_cfg.as_deref().or(cfg_path))
                });
                store_sqlite_rpc::run_io_store_server_with_env_and_init(
                    "store",
                    Some(env!("CARGO_PKG_VERSION")),
                    opener,
                    &launch.spec.env,
                    Some(init),
                    r,
                    w,
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "swarm",
            "impromptu-swarm",
            Some(include_str!("../../plugins/swarm/plugin.toml")),
            |_launch, r, w| async move {
                let builder = impromptu_swarm::store_util::build_oop_store_plugin_with_host(
                    impromptu_swarm::SWARM_NAME,
                    env!("CARGO_PKG_VERSION"),
                    SWARM_CONSUMED,
                    impromptu_swarm::Swarm::from_config_and_host,
                );
                impromptu_swarm::attach_oop_swarm_domain_tools(builder)
                    .serve_io(r, w)
                    .await
            },
        ),
        BuiltinEntry::new(
            "tape",
            "impromptu-tape",
            Some(include_str!("../../plugins/tape/plugin.toml")),
            |launch, r, w| async move {
                let cfg = impromptu_tape::TapeEnvConfig::from_env_map(&launch.spec.env);
                impromptu_tape::stdio_plugin::run_plugin_io(r, w, cfg).await
            },
        ),
        BuiltinEntry::new(
            "tasks",
            "impromptu-tasks",
            Some(include_str!("../../plugins/tasks/plugin.toml")),
            |launch, r, w| async move {
                impromptu_tasks::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "telemetry",
            "impromptu-telemetry",
            Some(include_str!("../../plugins/telemetry/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_telemetry::run_plugin_io_with_env(r, w, cfg.as_deref(), launch.spec.env)
                    .await
            },
        ),
        BuiltinEntry::new(
            "turn",
            "impromptu-turn",
            Some(include_str!("../../plugins/turn/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch_cfg_path(&launch);
                let rt = impromptu_turn::TurnRuntime::from_config_path(cfg.as_deref());
                impromptu_turn::run_plugin_io(r, w, rt).await
            },
        ),
        BuiltinEntry::new(
            "workbench",
            "impromptu-workbench",
            Some(include_str!("../../plugins/workbench/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_workbench::run_stdio_plugin_with_io(cfg.as_deref(), r, w).await
            },
        ),
        BuiltinEntry::new(
            "speech2text",
            "impromptu-speech2text",
            Some(include_str!("../../plugins/speech2text/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_speech2text::run_stdio_plugin_with_io(cfg.as_deref(), r, w).await
            },
        ),
        BuiltinEntry::new(
            "workspace",
            "impromptu-workspace",
            Some(include_str!("../../plugins/workspace/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_workspace::run_stdio_plugin_with_io(cfg.as_deref(), r, w).await
            },
        ),
    ]
}

/// Static `(relative_path, bytes)` entries embedded by a built-in plugin's UI bundle.
pub type EmbeddedUiAssetList = &'static [(&'static str, &'static [u8])];

/// Static `(plugin_name, assets)` table returned by [`oss_embedded_plugin_ui_assets`].
pub type EmbeddedPluginUiAssetTable = &'static [(&'static str, EmbeddedUiAssetList)];

/// Returns compile-time embedded UI asset bundles `(plugin_name, &[(rel_path, bytes)])` for OSS
/// built-in plugins that ship v2 `/plugin-assets/<plugin>/<sha16>/*` modules.
pub const fn oss_embedded_plugin_ui_assets() -> EmbeddedPluginUiAssetTable {
    const ASSETS: EmbeddedPluginUiAssetTable = &[
        (
            impromptu_workbench::PLUGIN_NAME,
            impromptu_workbench::EMBEDDED_UI_ASSETS,
        ),
        (
            impromptu_speech2text::PLUGIN_NAME,
            impromptu_speech2text::EMBEDDED_UI_ASSETS,
        ),
        (
            impromptu_models::PLUGIN_NAME,
            impromptu_models::embedded_ui_assets(),
        ),
        (
            impromptu_flywheel::PLUGIN_NAME,
            impromptu_flywheel::embedded_ui_assets(),
        ),
        (
            impromptu_tasks::PLUGIN_NAME,
            impromptu_tasks::embedded_ui_assets(),
        ),
        (
            impromptu_swarm::PLUGIN_NAME,
            impromptu_swarm::embedded_ui_assets(),
        ),
        (
            impromptu_agents::PLUGIN_NAME,
            impromptu_agents::embedded_ui_assets(),
        ),
    ];
    ASSETS
}

/// Returns domain `core::rpc` [`impromptu_core::rpc::MethodSpec`] contracts owned by the linked
/// first-party OSS plugin crates (outside the core/turn protocol schema).
pub fn oss_builtin_contract_methods() -> Vec<impromptu_core::rpc::MethodSpec> {
    let mut out = Vec::new();
    out.extend(impromptu_compaction::rpc::compaction_plugin_methods());
    out.extend(impromptu_tape::rpc::tape_contract_methods());
    out.push(impromptu_skills::rpc::skill_read_method_spec());
    out.extend(impromptu_store::rpc::store_host_methods());
    out.extend(impromptu_store::rpc::store_backend_methods());
    out
}

/// Mounts `impromptu_net`'s `emit_event` tool onto `ctx` using the `EmitRouter` extension.
pub(crate) fn register_net_emit_tool(ctx: &mut impromptu_core::Context) {
    if let Some(er) = ctx
        .extensions
        .get::<Arc<impromptu_core::emit::EmitRouter>>()
    {
        ctx.tool(impromptu_net::emit_event_tool(&er));
    }
}

/// Idempotently registers all 29 first-party OSS plugins in `impromptu_core`'s process-wide
/// in-process built-in registry.
pub fn register_oss_builtins() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        register_builtin_plugins(oss_builtin_entries());
        let _ = builtin_strict_graph_schema_registry();
    });
}

/// Registers the current CLI executable (`<current_exe> store --listen <sock>`) as the detached
/// shared-store daemon command used by [`impromptu_store::ensure_store_daemon`].
///
/// Call only from CLI binaries that dispatch [`crate::EngineCommand::Store`] (never from test
/// harnesses whose `current_exe()` does not accept `store --listen`).
pub fn register_self_store_daemon() {
    if let Ok(exe) = std::env::current_exe() {
        impromptu_store::register_store_daemon_command(exe, vec!["store".to_string()]);
    }
}

/// Selected backend and connection options for `imp store` / [`run_store_server_with_opts`].
#[derive(Debug, Clone, Default)]
pub struct StoreServerCliOpts<'a> {
    pub listen: Option<&'a Path>,
    pub backend: Option<&'a str>,
    pub database_url: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub config_path: Option<&'a Path>,
}

/// Resolves whether `opts` selects the embedded SQLite WAL backend (`false`) or the PostgreSQL
/// backend (`true`), failing closed on unknown backend names or conflicting flags.
pub fn resolve_store_server_uses_postgres(opts: &StoreServerCliOpts<'_>) -> Result<bool, String> {
    let raw_backend = opts.backend.map(str::trim).filter(|s| !s.is_empty());
    let db_url = opts.database_url.map(str::trim).filter(|s| !s.is_empty());
    match raw_backend.map(str::to_ascii_lowercase).as_deref() {
        Some("sqlite" | "store" | "memory") => {
            if db_url.is_some() {
                return Err(
                    "--database-url is only valid with --backend postgres (use [store].path or --store for SQLite)".into(),
                );
            }
            if opts.scope.map(str::trim).is_some_and(|s| !s.is_empty()) {
                return Err("--scope is only valid with --backend postgres".into());
            }
            Ok(false)
        }
        Some("postgres" | "postgresql" | "postgres_store" | "postgres-store") => {
            if let Some(u) = db_url {
                let _ = impromptu_postgres_store::PostgresConfig::parse(u)?;
            }
            if let Some(s) = opts.scope.map(str::trim).filter(|s| !s.is_empty()) {
                let _ = impromptu_postgres_store::validate_scope(s)?;
            }
            Ok(true)
        }
        Some(other) => Err(format!(
            "unsupported --backend '{other}' (expected 'sqlite' or 'postgres')"
        )),
        None => {
            if let Some(u) = db_url {
                let _ = impromptu_postgres_store::PostgresConfig::parse(u)?;
                if let Some(s) = opts.scope.map(str::trim).filter(|s| !s.is_empty()) {
                    let _ = impromptu_postgres_store::validate_scope(s)?;
                }
                return Ok(true);
            }
            if opts.scope.map(str::trim).is_some_and(|s| !s.is_empty()) {
                return Err("--scope requires --backend postgres".into());
            }
            Ok(false)
        }
    }
}

/// Runs the embedded SQLite WAL + memory `core::rpc` store server over a Unix domain socket
/// (`Some(sock)`) or stdio (`None`), with all 24 OSS built-in plugins registered in-process and
/// strict `GraphSchemaRegistry` enforcement active by default (overridable via explicit
/// `[store] schema_mode = "warn"`).
pub async fn run_store_server(listen: Option<&Path>) -> Result<(), String> {
    run_store_server_with_opts(StoreServerCliOpts {
        listen,
        ..Default::default()
    })
    .await
}

/// Runs the embedded `core::rpc` store server (`--backend sqlite` default or `--backend postgres`)
/// over a Unix domain socket (`opts.listen = Some(sock)`) or stdio (`None`), with all 24 OSS
/// built-in plugins (including store-scoped `rbac`, `swarm`, and `feedback`) registered in-process.
pub async fn run_store_server_with_opts(opts: StoreServerCliOpts<'_>) -> Result<(), String> {
    let use_postgres = resolve_store_server_uses_postgres(&opts)?;
    register_oss_builtins();
    if use_postgres {
        let mut pg_opts = impromptu_postgres_store::PostgresStoreOptions::from_process_env()
            .with_config_path(opts.config_path.map(Path::to_path_buf));
        if let Some(u) = opts.database_url.map(str::trim).filter(|s| !s.is_empty()) {
            pg_opts.default_target = Some(u.to_string());
        }
        if let Some(s) = opts.scope.map(str::trim).filter(|s| !s.is_empty()) {
            pg_opts.default_scope = Some(s.to_string());
        }
        return match opts.listen {
            Some(sock) => {
                impromptu_postgres_store::run_unix_postgres_store_server_with_options(pg_opts, sock)
                    .await
            }
            None => {
                impromptu_postgres_store::run_stdio_postgres_store_server_with_options(pg_opts)
                    .await
            }
        };
    }
    let opener = Arc::new(store_sqlite_rpc::SharedStoreOpener::new(
        store_sqlite_rpc::SqliteStoreOpener,
    ));
    let operator_cfg = opts.config_path.map(Path::to_path_buf);
    let init: store_sqlite_rpc::StoreInitFn = Arc::new(move |store, cfg_path| {
        configure_sqlite_rpc_store_schemas(store, operator_cfg.as_deref().or(cfg_path))
    });
    match opts.listen {
        Some(sock) => {
            store_sqlite_rpc::run_unix_store_server_with_init(
                "store",
                Some(env!("CARGO_PKG_VERSION")),
                opener,
                sock,
                Some(init),
            )
            .await
        }
        None => {
            store_sqlite_rpc::run_stdio_store_server_with_init(
                "store",
                Some(env!("CARGO_PKG_VERSION")),
                opener,
                Some(init),
            )
            .await
        }
    }
}

/// Forwards `imp flywheel <args...>` verbatim to `impromptu_flywheel`'s CLI (zero policy in `imp/`).
pub async fn run_flywheel_cli(args: &[String], json_default: bool) -> Result<(), String> {
    impromptu_flywheel::ui_fast::run_cli_from_args(args, json_default).await
}

pub const DEFAULT_EFFICIENCY_WINDOW_HOURS: u64 =
    impromptu_flywheel::DEFAULT_EFFICIENCY_WINDOW_HOURS;
pub const DEFAULT_MIN_CALL_SAMPLES: usize = impromptu_flywheel::DEFAULT_MIN_CALL_SAMPLES;
pub const DEFAULT_MIN_TASK_SAMPLES: usize = impromptu_flywheel::DEFAULT_MIN_TASK_SAMPLES;

pub struct InspectEfficiencyArgs<'a> {
    pub window_hours: u64,
    pub min_samples: usize,
    pub min_task_samples: usize,
    pub now_ms: Option<i64>,
    pub ratchet: Option<&'a std::path::Path>,
    pub check: bool,
    pub as_json: bool,
    pub verbose: bool,
}

/// Evaluates `flywheel` runtime efficiency against `store` without exposing `impromptu_flywheel` outside `builtins.rs`.
pub fn run_inspect_efficiency_report(
    store: &impromptu_store::Store,
    args: InspectEfficiencyArgs<'_>,
) -> Result<(), String> {
    let opts = impromptu_flywheel::EfficiencyAuditOptions {
        window_hours: args.window_hours,
        min_samples: args.min_samples,
        min_task_samples: args.min_task_samples,
        now_ms: args.now_ms,
    };
    let mut report = impromptu_flywheel::evaluate_runtime_efficiency(store, &opts)?;
    let ratchet_failures = impromptu_flywheel::health::evaluate_ratchet_with_warn(
        &mut report,
        args.ratchet,
        impromptu_flywheel::DEFAULT_HEALTH_RATCHET_WARN_PCT,
    )?;

    if args.as_json {
        let rendered = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("failed to serialize efficiency HealthReport: {e}"))?;
        println!("{rendered}");
    } else {
        print!(
            "{}",
            impromptu_flywheel::render_efficiency_text(&report, args.verbose)
        );
    }

    if args.check
        && (report.status == impromptu_flywheel::HealthStatus::Fail || !ratchet_failures.is_empty())
    {
        let msg = if ratchet_failures.is_empty() {
            "runtime efficiency check failed (status='fail')".to_string()
        } else {
            format!(
                "runtime efficiency check failed: {}",
                ratchet_failures.join("; ")
            )
        };
        return Err(msg);
    }
    Ok(())
}

/// Persists `AutoMode` judge token/latency usage into `telemetry.db` (`usage_events` table) and emits
/// `"model.judge.completed"` into Store without exposing `impromptu_telemetry` outside `builtins.rs`.
pub fn auto_mode_telemetry_sink(
    store: Option<&impromptu_store::Store>,
) -> Option<impromptu_services::policy::AutoModeTelemetryFn> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static JUDGE_SEQ: AtomicU64 = AtomicU64::new(1);

    let st = store.cloned()?;
    Some(Arc::new(
        move |ev: impromptu_services::policy::AutoModeTelemetryEvent| {
            let st = st.clone();
            Box::pin(async move {
                let caller = impromptu_store::store_caller();
                let model_id = ev.usage.model_id.trim();
                let provider = ev.usage.provider.as_deref().unwrap_or("").trim();
                let ts_ms = ev.ts_ms.max(0);
                let seq = JUDGE_SEQ.fetch_add(1, Ordering::Relaxed);
                let tokens_in = u64::try_from(ev.usage.tokens_in).unwrap_or(0);
                let tokens_cached = u64::try_from(ev.usage.tokens_cached)
                    .unwrap_or(0)
                    .min(tokens_in);
                let tokens_cw = u64::try_from(ev.usage.tokens_cache_write).unwrap_or(0);
                let tokens_out = u64::try_from(ev.usage.tokens_out).unwrap_or(0);
                let tokens_thought = u64::try_from(ev.usage.tokens_thought).unwrap_or(0);
                let cw_other = (tokens_cw > 0).then_some(tokens_cw);
                let input_uncached = tokens_in
                    .saturating_sub(tokens_cached)
                    .saturating_sub(tokens_cw);
                let has_tokens =
                    tokens_in > 0 || tokens_cw > 0 || tokens_out > 0 || tokens_thought > 0;
                let usage_ev = impromptu_telemetry::UsageEvent {
                    event_id: format!("auto_mode_judge:{}:{ts_ms}:{seq}", ev.principal),
                    dedup_key: None,
                    ts_ms,
                    provenance: impromptu_telemetry::ObservationProvenance {
                        source_kind: impromptu_telemetry::SourceKind::LiveTurn,
                        source_id: "auto_mode_judge".to_string(),
                        precedence: impromptu_telemetry::SourceKind::LiveTurn.default_precedence(),
                        agent_id: ev.principal.clone(),
                        ..Default::default()
                    },
                    target: impromptu_telemetry::ModelTargetRef {
                        provider: provider.to_string(),
                        endpoint: "auto_mode.judge".to_string(),
                        bucket_key: if provider.is_empty() {
                            "auto_mode.judge".to_string()
                        } else {
                            provider.to_string()
                        },
                        model: model_id.to_string(),
                        ..Default::default()
                    },
                    tokens: has_tokens.then_some(impromptu_telemetry::TokenUsage {
                        input_uncached: Some(input_uncached),
                        cache_read: Some(tokens_cached),
                        cache_write_other: cw_other,
                        output_visible: Some(tokens_out),
                        output_thought: (tokens_thought > 0).then_some(tokens_thought),
                        ..Default::default()
                    }),
                    cost: None,
                    outcome: impromptu_telemetry::CallOutcome {
                        http_attempts: 1,
                        completed_turns: u64::from(!ev.usage.is_429),
                        errors_429: u64::from(ev.usage.is_429),
                        errors_other: u64::from(ev.error.is_some() && !ev.usage.is_429),
                        requests_429_tracked: 1,
                        latency_ms: Some(ev.usage.latency_ms),
                        http_status: ev.usage.http_status,
                        ..Default::default()
                    },
                };
                let _ = impromptu_telemetry::ingest_usage(&st, &caller, &[usage_ev]);
                let target = if model_id.is_empty() {
                    ev.tool_name.as_str()
                } else {
                    model_id
                };
                let _ = st.emit_event(
                    &caller,
                    "model.judge.completed",
                    target,
                    serde_json::to_value(&ev).ok(),
                );
            })
        },
    ))
}

/// Extension graph-schema registration callback for downstream host overlays (registered via
/// [`register_extra_graph_schemas`]).
pub type ExtraGraphSchemaFn = fn(&mut impromptu_store::GraphSchemaRegistry) -> Result<(), String>;

fn extra_graph_schema_fns() -> &'static std::sync::Mutex<Vec<ExtraGraphSchemaFn>> {
    static EXTRA: std::sync::OnceLock<std::sync::Mutex<Vec<ExtraGraphSchemaFn>>> =
        std::sync::OnceLock::new();
    EXTRA.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// Registers an idempotent downstream graph-schema provider included in
/// [`register_builtin_graph_schemas`] and enforced by [`run_store_server`].
pub fn register_extra_graph_schemas(f: ExtraGraphSchemaFn) {
    let mut guard = extra_graph_schema_fns()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !guard.iter().any(|cur| std::ptr::fn_addr_eq(*cur, f)) {
        guard.push(f);
    }
}

/// Populates `reg` with all first-party built-in plugin [`impromptu_store::NodeSchema`]s and
/// [`impromptu_store::EdgeSchema`]s (plus any registered downstream extensions), leaving
/// `enforce_registered_schemas` control to the caller.
pub fn register_builtin_graph_schemas(
    reg: &mut impromptu_store::GraphSchemaRegistry,
) -> Result<(), String> {
    impromptu_tasks::register_tasks_graph_schemas(reg)?;
    impromptu_swarm::register_swarm_graph_schemas(reg)?;
    impromptu_swarm::register_legacy_goal_graph_schema(reg)?;
    impromptu_flywheel::register_flywheel_graph_schemas(reg)?;
    impromptu_feedback::register_feedback_graph_schemas(reg)?;
    impromptu_services::register_services_graph_schemas(reg)?;
    impromptu_knowledge::register_knowledge_graph_schemas(reg)?;
    impromptu_tape::register_tape_graph_schemas(reg)?;
    impromptu_github::register_github_graph_schemas(reg)?;
    impromptu_agents::register_agent_graph_schemas(reg)?;
    for kind in [
        impromptu_cron::trigger::CRON_TRIGGER_KIND,
        "ui_construction",
        "onboarding_state",
    ] {
        let schema = impromptu_store::NodeSchema::new(impromptu_store::NodeKind::new(kind)?);
        if reg.node_schema(kind).is_none_or(|cur| cur != &schema) {
            reg.register_node(schema)?;
        }
    }
    let extras: Vec<ExtraGraphSchemaFn> = extra_graph_schema_fns()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for extra in extras {
        extra(reg)?;
    }
    impromptu_store::register_known_node_kinds(
        reg.node_schemas().into_iter().map(|s| s.kind.as_str()),
    );
    Ok(())
}

/// Builds a strict first-party [`impromptu_store::GraphSchemaRegistry`] snapshot (used by
/// [`run_store_graph_backfill`] and full-graph strict validation).
pub fn builtin_strict_graph_schema_registry() -> Result<impromptu_store::GraphSchemaRegistry, String>
{
    let mut reg = impromptu_store::GraphSchemaRegistry::new()
        .with_enforce_registered_schemas(true)
        .with_require_non_empty_edge_kinds(true);
    register_builtin_graph_schemas(&mut reg)?;
    Ok(reg)
}

/// Registers all first-party Store graph schemas onto a hooked [`impromptu_store::Store`] and
/// applies `[store].schema_mode` (defaulting to [`impromptu_store::GraphSchemaMode::Strict`];
/// zero extra hooks).
pub fn configure_builtin_store_schemas(
    store: &impromptu_store::Store,
    cfg_path: Option<&Path>,
) -> Result<impromptu_store::GraphSchemaMode, String> {
    let mode = impromptu_store::resolve_store_schema_mode(cfg_path)?;
    if !store.hooks().is_some_and(|h| h.has_schema_registry()) {
        return Ok(mode);
    }
    store.register_graph_schemas(register_builtin_graph_schemas)?;
    let strict = mode.is_strict();
    store.set_enforce_registered_schemas(true)?;
    store.set_require_non_empty_edge_kinds(true)?;
    store.set_schema_warn_only(!strict)?;
    Ok(mode)
}

#[cfg(not(split_store_sqlite))]
fn configure_sqlite_rpc_store_schemas(
    store: &impromptu_store::Store,
    cfg_path: Option<&Path>,
) -> Result<(), String> {
    configure_builtin_store_schemas(store, cfg_path).map(|_| ())
}

#[cfg(split_store_sqlite)]
fn configure_sqlite_rpc_store_schemas(
    store: &impromptu_store_sqlite::Store,
    cfg_path: Option<&Path>,
) -> Result<(), String> {
    let mode = impromptu_store::resolve_store_schema_mode(cfg_path)?;
    if !store.hooks().is_some_and(|h| h.has_schema_registry()) {
        return Ok(());
    }
    let src = builtin_strict_graph_schema_registry()?;
    store.register_graph_schemas(|reg| {
        for ns in src.node_schemas() {
            let v = serde_json::to_value(ns).map_err(|e| e.to_string())?;
            let mapped: impromptu_store_sqlite::NodeSchema =
                serde_json::from_value(v).map_err(|e| e.to_string())?;
            if reg
                .node_schema(mapped.kind.as_str())
                .is_none_or(|cur| cur != &mapped)
            {
                reg.register_node(mapped)?;
            }
        }
        for es in src.edge_schemas() {
            let v = serde_json::to_value(es).map_err(|e| e.to_string())?;
            let mapped: impromptu_store_sqlite::EdgeSchema =
                serde_json::from_value(v).map_err(|e| e.to_string())?;
            if reg
                .edge_schema(mapped.kind.as_str())
                .is_none_or(|cur| cur != &mapped)
            {
                reg.register_edge(mapped)?;
            }
        }
        Ok(())
    })?;
    let strict = mode.is_strict();
    store.set_enforce_registered_schemas(true)?;
    store.set_require_non_empty_edge_kinds(true)?;
    store.set_schema_warn_only(!strict)?;
    Ok(())
}

/// Runs the idempotent first-party typed node/edge backfill (unless `validate_only` is set) and
/// audits the entire graph against [`builtin_strict_graph_schema_registry`].
pub fn backfill_and_validate_builtin_store(
    store: &impromptu_store::Store,
    validate_only: bool,
) -> Result<
    (
        Option<impromptu_swarm::GraphBackfillReport>,
        impromptu_store::GraphValidationReport,
    ),
    String,
> {
    let registry = builtin_strict_graph_schema_registry()?;
    let backfill = if validate_only {
        None
    } else {
        let caller = if store.hooks().is_some() {
            impromptu_store::store_caller()
        } else {
            impromptu_store::human_caller()
        };
        Some(impromptu_swarm::backfill_typed_graph(
            store, &caller, &registry,
        )?)
    };
    let validation = store.validate_graph_against(&registry)?;
    Ok((backfill, validation))
}

/// Installs builtin Store coordination plugins into `ctx` for `imp inspect graph` contract merging.
pub(crate) fn install_builtin_store_contract_plugins(ctx: &mut impromptu_core::Context) {
    let _ = ctx.install(&impromptu_tasks::TaskDag::default());
}
