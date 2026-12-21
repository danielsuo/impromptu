//! In-process registration of all 17 first-party OSS plugins over the `core::rpc` boundary.
//!
//! Each entry wraps the plugin's existing `serve_io` / `run_plugin_io` entrypoint over a
//! `tokio::io::duplex` stream so `imp` (and downstream binaries built atop `impromptu`) host
//! first-party OSS plugins without spawning standalone child binaries, while keeping the
//! `core::rpc` contract and external third-party OOP spawning intact.

use impromptu_core::config::resolve_config_path;
use impromptu_core::plugin::{register_builtin_plugins, BuiltinEntry, InprocLaunch};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};

// Non-unifying build graphs compile the SQLite-enabled store as a separate
// `impromptu_store_sqlite` target (`--cfg=split_store_sqlite`), whereas Cargo
// unifies the `sqlite` feature onto `impromptu_store` directly.
#[cfg(not(split_store_sqlite))]
use impromptu_store::rpc_server as store_sqlite_rpc;
#[cfg(split_store_sqlite)]
use impromptu_store_sqlite::rpc_server as store_sqlite_rpc;

/// Canonical names of all 20 first-party OSS plugins linked in-process into `impromptu`.
pub const OSS_BUILTIN_PLUGIN_NAMES: &[&str] = &[
    "compaction",
    "cron",
    "feedback",
    "flywheel",
    "fs",
    "knowledge",
    "mcp",
    "models",
    "net",
    "rbac",
    "shell",
    "skills",
    "speech2text",
    "store",
    "swarm",
    "tape",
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

/// Builds the [`BuiltinEntry`] list for all 17 first-party OSS plugins.
pub fn oss_builtin_entries() -> Vec<BuiltinEntry> {
    vec![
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
                impromptu_services::rbac::build_rbac_oop_plugin().serve_io(r, w).await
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
            "store",
            "impromptu-store",
            Some(include_str!("../../plugins/store/plugin.toml")),
            |launch, r, w| async move {
                let opener = Arc::new(store_sqlite_rpc::SharedStoreOpener::new(
                    store_sqlite_rpc::SqliteStoreOpener,
                ));
                store_sqlite_rpc::run_io_store_server_with_env(
                    "store",
                    Some(env!("CARGO_PKG_VERSION")),
                    opener,
                    &launch.spec.env,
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
                impromptu_swarm::attach_oop_swarm_domain_tools(builder).serve_io(r, w).await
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
        (impromptu_workbench::PLUGIN_NAME, impromptu_workbench::EMBEDDED_UI_ASSETS),
        (impromptu_speech2text::PLUGIN_NAME, impromptu_speech2text::EMBEDDED_UI_ASSETS),
        (impromptu_models::PLUGIN_NAME, impromptu_models::embedded_ui_assets()),
        (impromptu_swarm::PLUGIN_NAME, impromptu_swarm::embedded_ui_assets()),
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

/// Idempotently registers all 19 first-party OSS plugins in `impromptu_core`'s process-wide
/// in-process built-in registry.
pub fn register_oss_builtins() {
    static INIT: Once = Once::new();
    INIT.call_once(|| register_builtin_plugins(oss_builtin_entries()));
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

/// Runs the embedded SQLite WAL + memory `core::rpc` store server over a Unix domain socket
/// (`Some(sock)`) or stdio (`None`), with all 18 OSS built-in plugins (including store-scoped
/// `rbac`, `swarm`, and `feedback`) registered in-process.
pub async fn run_store_server(listen: Option<&Path>) -> Result<(), String> {
    register_oss_builtins();
    let opener =
        Arc::new(store_sqlite_rpc::SharedStoreOpener::new(store_sqlite_rpc::SqliteStoreOpener));
    match listen {
        Some(sock) => {
            store_sqlite_rpc::run_unix_store_server(
                "store",
                Some(env!("CARGO_PKG_VERSION")),
                opener,
                sock,
            )
            .await
        }
        None => {
            store_sqlite_rpc::run_stdio_store_server(
                "store",
                Some(env!("CARGO_PKG_VERSION")),
                opener,
            )
            .await
        }
    }
}
