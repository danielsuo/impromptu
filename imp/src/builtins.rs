//! In-process registration of all 30 first-party OSS plugins over the `core::rpc` boundary.
//!
//! Each entry wraps the plugin's existing `serve_io` / `run_plugin_io` entrypoint over a
//! `tokio::io::duplex` stream so `imp` (and downstream binaries built atop `impromptu`) host
//! first-party OSS plugins without spawning standalone child binaries, while keeping the
//! `core::rpc` contract and external third-party OOP spawning intact.

use impromptu_core::config::resolve_config_path;
#[cfg(any(feature = "pkg-codemode", feature = "pkg-compaction", feature = "pkg-automations", feature = "pkg-turn"))]
use impromptu_core::plugin::InprocLaunch;
use impromptu_core::plugin::{register_builtin_plugins, BuiltinEntry};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models", feature = "pkg-net"))]
use impromptu_turn::ContextToolExt;
use std::path::{Path, PathBuf};
#[cfg(any(feature = "pkg-store", feature = "pkg-automations"))]
use std::sync::Arc;
use std::sync::Once;

// Non-unifying build graphs compile the SQLite-enabled store as a separate
// `impromptu_store_sqlite` target (`--cfg=split_store_sqlite`), whereas Cargo
// unifies the `sqlite` feature onto `impromptu_store` directly.
#[cfg(all(feature = "pkg-store", not(split_store_sqlite)))]
use impromptu_store::rpc_server as store_sqlite_rpc;
#[cfg(all(feature = "pkg-store", split_store_sqlite))]
use impromptu_store_sqlite::rpc_server as store_sqlite_rpc;

/// Canonical names of all 30 first-party OSS plugins linked in-process into `impromptu`.
pub const OSS_BUILTIN_PLUGIN_NAMES: &[&str] = &[
    #[cfg(feature = "pkg-acp")]
    "acp",
    #[cfg(feature = "pkg-agents")]
    "agents",
    #[cfg(feature = "pkg-automations")]
    "automations",
    #[cfg(feature = "pkg-claude")]
    "claude",
    #[cfg(feature = "pkg-codemode")]
    "codemode",
    #[cfg(feature = "pkg-codex")]
    "codex",
    #[cfg(feature = "pkg-compaction")]
    "compaction",
    #[cfg(feature = "pkg-feedback")]
    "feedback",
    #[cfg(feature = "pkg-flywheel")]
    "flywheel",
    #[cfg(feature = "pkg-fs")]
    "fs",
    #[cfg(feature = "pkg-gemini")]
    "gemini",
    #[cfg(feature = "pkg-github")]
    "github",
    #[cfg(feature = "pkg-grok")]
    "grok",
    #[cfg(feature = "pkg-knowledge")]
    "knowledge",
    #[cfg(feature = "pkg-mcp")]
    "mcp",
    #[cfg(feature = "pkg-models")]
    "models",
    #[cfg(feature = "pkg-net")]
    "net",
    #[cfg(feature = "pkg-postgres-store")]
    "postgres_store",
    #[cfg(feature = "pkg-services")]
    "rbac",
    #[cfg(feature = "pkg-shell")]
    "shell",
    #[cfg(feature = "pkg-skills")]
    "skills",
    #[cfg(feature = "pkg-slack")]
    "slack",
    #[cfg(feature = "pkg-store")]
    "store",
    #[cfg(feature = "pkg-swarm")]
    "swarm",
    #[cfg(feature = "pkg-tape")]
    "tape",
    #[cfg(feature = "pkg-tasks")]
    "tasks",
    #[cfg(feature = "pkg-telemetry")]
    "telemetry",
    #[cfg(feature = "pkg-turn")]
    "turn",
    #[cfg(feature = "pkg-workbench")]
    "workbench",
    #[cfg(feature = "pkg-workspace")]
    "workspace",
];

#[cfg(feature = "pkg-swarm")]
const SWARM_CONSUMED: &[&str] = &[
    impromptu_store::EVENT_STORE_COMMIT_BEFORE,
    impromptu_store::EVENT_STORE_COMMIT_AFTER,
    impromptu_swarm::EVENT_CRON_TICK,
    impromptu_swarm::EVENT_TASK_UNBLOCKED,
    impromptu_swarm::EVENT_TASK_APPROVED,
    impromptu_swarm::EVENT_REVIEW_CHANGES_REQUESTED,
    impromptu_swarm::EVENT_WAKE_DISPATCH,
];

#[cfg(any(feature = "pkg-codemode", feature = "pkg-compaction", feature = "pkg-automations", feature = "pkg-turn"))]
fn launch_cfg_path(launch: &InprocLaunch) -> Option<PathBuf> {
    launch.config_path().or_else(|| resolve_config_path(None))
}

/// True when the turn is bound to a Scope. Such a plugin must not get a [`PluginStoreHost`], which
/// opens the whole Store file by path: without one it can only use the host's Store RPC, which
/// enforces the `ScopeToken`.
///
/// [`PluginStoreHost`]: impromptu_core::state::PluginStoreHost
fn launch_is_scope_bound(launch: &InprocLaunch) -> bool {
    #[cfg(feature = "pkg-store")]
    let bound = launch.env_var(crate::scope_binding::SCOPE_BOUND_TURN_ENV).is_some();
    #[cfg(not(feature = "pkg-store"))]
    let bound = {
        let _ = launch;
        false
    };
    bound
}

/// Builds the [`BuiltinEntry`] list for all 30 first-party OSS plugins.
pub fn oss_builtin_entries() -> Vec<BuiltinEntry> {
    vec![
        #[cfg(feature = "pkg-acp")]
        BuiltinEntry::new(
            "acp",
            "impromptu-acp",
            Some(include_str!("../../packages/acp/plugin.toml")),
            |launch, r, w| async move {
                impromptu_acp::run_plugin_io_with_scoped_secrets(r, w, launch.spec.scoped_secrets)
                    .await
            },
        ),
        #[cfg(feature = "pkg-agents")]
        BuiltinEntry::new(
            "agents",
            "impromptu-agents",
            Some(include_str!("../../agent/plugin.toml")),
            |launch, r, w| async move {
                #[cfg(feature = "pkg-store")]
                if !launch_is_scope_bound(&launch) {
                    return impromptu_agents::run_plugin_io_with_env_and_host(
                        r,
                        w,
                        &launch.spec.env,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                    .await;
                }
                impromptu_agents::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        #[cfg(feature = "pkg-claude")]
        BuiltinEntry::new(
            "claude",
            "impromptu-claude",
            Some(include_str!("../../packages/claude/plugin.toml")),
            |launch, r, w| async move {
                impromptu_claude::run_plugin_io_with_scoped_secrets(
                    r,
                    w,
                    launch.spec.scoped_secrets,
                )
                .await
            },
        ),
        #[cfg(feature = "pkg-codemode")]
        BuiltinEntry::new(
            "codemode",
            "impromptu-codemode",
            Some(include_str!("../../packages/codemode/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch_cfg_path(&launch);
                impromptu_codemode::run_stdio_plugin_with_io(cfg.as_deref(), r, w).await
            },
        ),
        #[cfg(feature = "pkg-codex")]
        BuiltinEntry::new(
            "codex",
            "impromptu-codex",
            Some(include_str!("../../packages/codex/plugin.toml")),
            |launch, r, w| async move {
                impromptu_codex::run_plugin_io_with_scoped_secrets(r, w, launch.spec.scoped_secrets)
                    .await
            },
        ),
        #[cfg(feature = "pkg-compaction")]
        BuiltinEntry::new(
            "compaction",
            "impromptu-compaction",
            Some(include_str!("../../packages/compaction/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch_cfg_path(&launch);
                let rt = impromptu_compaction::CompactionRuntime::from_config_path(cfg.as_deref());
                impromptu_compaction::run_plugin_io(r, w, rt).await
            },
        ),
        #[cfg(feature = "pkg-automations")]
        BuiltinEntry::new(
            "automations",
            "impromptu-cron",
            Some(include_str!("../../packages/automations/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch_cfg_path(&launch);
                let role = launch.spec.host.role.as_deref();
                let rt = if launch_is_scope_bound(&launch) {
                    automation_host::build_scope_bound_cron_runtime(cfg.as_deref(), role)?
                } else {
                    build_builtin_cron_runtime(cfg.as_deref(), role, None)?
                };
                impromptu_automations::run_plugin_io(r, w, rt).await
            },
        ),
        #[cfg(feature = "pkg-feedback")]
        BuiltinEntry::new(
            "feedback",
            "impromptu-feedback",
            Some(include_str!("../../packages/feedback/plugin.toml")),
            |launch, r, w| async move {
                #[cfg(feature = "pkg-store")]
                if !launch_is_scope_bound(&launch) {
                    return impromptu_feedback::run_plugin_io_with_env_and_host(
                        r,
                        w,
                        &launch.spec.env,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                    .await;
                }
                impromptu_feedback::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        #[cfg(feature = "pkg-flywheel")]
        BuiltinEntry::new(
            "flywheel",
            "impromptu-flywheel",
            Some(include_str!("../../packages/flywheel/plugin.toml")),
            |launch, r, w| async move {
                #[cfg(feature = "pkg-store")]
                if !launch_is_scope_bound(&launch) {
                    return impromptu_flywheel::run_plugin_io_with_env_and_host(
                        r,
                        w,
                        &launch.spec.env,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                    .await;
                }
                impromptu_flywheel::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        #[cfg(feature = "pkg-fs")]
        BuiltinEntry::new(
            "fs",
            "impromptu-fs",
            Some(include_str!("../../packages/fs/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_fs::run_plugin_io_with_env(cfg.as_deref(), launch.spec.env, r, w).await
            },
        ),
        #[cfg(feature = "pkg-gemini")]
        BuiltinEntry::new(
            "gemini",
            "impromptu-gemini",
            Some(include_str!("../../packages/gemini/plugin.toml")),
            |launch, r, w| async move {
                impromptu_gemini::run_gemini_plugin_io_with_scoped_secrets(
                    r,
                    w,
                    launch.spec.scoped_secrets,
                )
                .await
            },
        ),
        #[cfg(feature = "pkg-github")]
        BuiltinEntry::new(
            "github",
            "impromptu-github",
            Some(include_str!("../../packages/github/plugin.toml")),
            |launch, r, w| async move {
                #[cfg(feature = "pkg-store")]
                if !launch_is_scope_bound(&launch) {
                    return impromptu_github::run_plugin_io_with_env_and_host(
                        r,
                        w,
                        &launch.spec.env,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                    .await;
                }
                impromptu_github::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        #[cfg(feature = "pkg-grok")]
        BuiltinEntry::new(
            "grok",
            "impromptu-grok",
            Some(include_str!("../../packages/grok/plugin.toml")),
            |launch, r, w| async move {
                impromptu_grok::run_grok_plugin_io_with_scoped_secrets(
                    r,
                    w,
                    launch.spec.scoped_secrets,
                )
                .await
            },
        ),
        #[cfg(feature = "pkg-knowledge")]
        BuiltinEntry::new(
            "knowledge",
            "impromptu-knowledge",
            Some(include_str!("../../packages/knowledge/plugin.toml")),
            |launch, r, w| async move {
                #[cfg(feature = "pkg-store")]
                if !launch_is_scope_bound(&launch) {
                    return impromptu_knowledge::run_plugin_io_with_env_and_host(
                        r,
                        w,
                        &launch.spec.env,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                    .await;
                }
                impromptu_knowledge::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        #[cfg(feature = "pkg-mcp")]
        BuiltinEntry::new(
            "mcp",
            "impromptu-mcp",
            Some(include_str!("../../packages/mcp/plugin.toml")),
            |_launch, r, w| async move { impromptu_mcp::run_mcp_plugin_io(r, w).await },
        ),
        #[cfg(feature = "pkg-models")]
        BuiltinEntry::new(
            "models",
            "impromptu-models",
            Some(include_str!("../../packages/models/plugin.toml")),
            |launch, r, w| async move {
                #[cfg(not(feature = "pkg-store"))]
                let _ = launch;
                #[cfg(feature = "pkg-store")]
                if !launch_is_scope_bound(&launch) {
                    return impromptu_models::oop_bin::run_models_plugin_io_with_host(
                        r,
                        w,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                    .await;
                }
                impromptu_models::oop_bin::run_models_plugin_io(r, w).await
            },
        ),
        #[cfg(feature = "pkg-net")]
        BuiltinEntry::new(
            "net",
            "impromptu-net",
            Some(include_str!("../../packages/net/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                let defer_listen = launch.has_arg("--defer-listen");
                impromptu_net::run_plugin_io_from_config(r, w, cfg.as_deref(), defer_listen)
                    .await
                    .map_err(|e| e.to_string())
            },
        ),
        #[cfg(feature = "pkg-services")]
        BuiltinEntry::new(
            "rbac",
            "impromptu-rbac",
            Some(include_str!("../../packages/services/plugin.toml")),
            |_launch, r, w| async move {
                impromptu_services::rbac::build_rbac_oop_plugin().serve_io(r, w).await
            },
        ),
        #[cfg(feature = "pkg-shell")]
        BuiltinEntry::new(
            "shell",
            "impromptu-shell",
            Some(include_str!("../../packages/shell/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-turn"))]
                let auth_factory: Option<impromptu_shell::NetAuthorizerFactory> =
                    Some(Arc::new(|host, env| {
                        Arc::new(crate::net_authorizer::StoreNetAuthorizer::from_host_and_env(
                            host.store_target.as_deref(),
                            env,
                        ))
                    }));
                #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-turn")))]
                let auth_factory: Option<impromptu_shell::NetAuthorizerFactory> = None;
                impromptu_shell::run_plugin_io_with_env_and_authorizer(
                    cfg.as_deref(),
                    launch.spec.env,
                    auth_factory,
                    r,
                    w,
                )
                .await
            },
        ),
        #[cfg(feature = "pkg-skills")]
        BuiltinEntry::new(
            "skills",
            "impromptu-skills",
            Some(include_str!("../../packages/skills/plugin.toml")),
            |launch, r, w| async move {
                #[cfg(feature = "pkg-store")]
                if !launch_is_scope_bound(&launch) {
                    return impromptu_skills::plugin::run_plugin_io_with_env_and_host(
                        r,
                        w,
                        launch.spec.env,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                    .await;
                }
                impromptu_skills::plugin::run_plugin_io_with_env(r, w, launch.spec.env).await
            },
        ),
        #[cfg(feature = "pkg-slack")]
        BuiltinEntry::new(
            "slack",
            "impromptu-slack",
            Some(include_str!("../../packages/slack/plugin.toml")),
            |launch, r, w| async move {
                #[cfg(feature = "pkg-store")]
                if !launch_is_scope_bound(&launch) {
                    return impromptu_slack::run_plugin_io_with_env_secrets_and_host(
                        r,
                        w,
                        &launch.spec.env,
                        launch.spec.scoped_secrets,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                    .await;
                }
                impromptu_slack::run_plugin_io_with_env_and_secrets(
                    r,
                    w,
                    &launch.spec.env,
                    launch.spec.scoped_secrets,
                )
                .await
            },
        ),
        #[cfg(feature = "pkg-postgres-store")]
        BuiltinEntry::new(
            "postgres_store",
            "impromptu-postgres-store",
            Some(include_str!("../../state/postgres/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                #[cfg(feature = "pkg-store")]
                {
                    let opts = postgres_options_from_env_map(&launch.spec.env)
                        .with_config_path(cfg);
                    let opener: Arc<dyn impromptu_store::StoreServerOpener> =
                        Arc::new(impromptu_store::BackendStoreServerOpener::new(
                            impromptu_postgres_store::PostgresStoreOpener::new(opts),
                        ));
                    impromptu_store::run_io_store_server_with_env(
                        impromptu_postgres_store::PLUGIN_NAME,
                        Some(impromptu_postgres_store::PLUGIN_VERSION),
                        opener,
                        &launch.spec.env,
                        r,
                        w,
                    )
                    .await
                    .map_err(|e| impromptu_core::state::redact_uri_passwords_in_text(&e))
                }
                #[cfg(not(feature = "pkg-store"))]
                {
                    impromptu_postgres_store::run_plugin_io_with_config_and_env(
                        cfg.as_deref(),
                        &launch.spec.env,
                        r,
                        w,
                    )
                    .await
                }
            },
        ),
        #[cfg(feature = "pkg-store")]
        BuiltinEntry::new(
            "store",
            "impromptu-store",
            Some(include_str!("../../state/store/plugin.toml")),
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
        #[cfg(feature = "pkg-swarm")]
        BuiltinEntry::new(
            "swarm",
            "impromptu-swarm",
            Some(include_str!("../../packages/swarm/plugin.toml")),
            |launch, r, w| async move {
                #[cfg(not(feature = "pkg-store"))]
                let _ = launch;
                let builder = impromptu_swarm::store_util::build_oop_store_plugin_with_host(
                    impromptu_swarm::SWARM_NAME,
                    env!("CARGO_PKG_VERSION"),
                    SWARM_CONSUMED,
                    impromptu_swarm::Swarm::from_config_and_host,
                );
                #[cfg(feature = "pkg-store")]
                let builder = if launch_is_scope_bound(&launch) {
                    impromptu_swarm::attach_oop_swarm_domain_tools(builder)
                } else {
                    impromptu_swarm::attach_oop_swarm_domain_tools_with_host(
                        builder,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                };
                #[cfg(not(feature = "pkg-store"))]
                let builder = impromptu_swarm::attach_oop_swarm_domain_tools(builder);
                builder.serve_io(r, w).await
            },
        ),
        #[cfg(feature = "pkg-tape")]
        BuiltinEntry::new(
            "tape",
            "impromptu-tape",
            Some(include_str!("../../packages/tape/plugin.toml")),
            |launch, r, w| async move {
                let cfg = impromptu_tape::TapeEnvConfig::from_env_map(&launch.spec.env);
                impromptu_tape::stdio_plugin::run_plugin_io(r, w, cfg).await
            },
        ),
        #[cfg(feature = "pkg-tasks")]
        BuiltinEntry::new(
            "tasks",
            "impromptu-tasks",
            Some(include_str!("../../packages/tasks/plugin.toml")),
            |launch, r, w| async move {
                #[cfg(feature = "pkg-store")]
                if !launch_is_scope_bound(&launch) {
                    return impromptu_tasks::run_plugin_io_with_env_and_host(
                        r,
                        w,
                        &launch.spec.env,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                    .await;
                }
                impromptu_tasks::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        #[cfg(feature = "pkg-telemetry")]
        BuiltinEntry::new(
            "telemetry",
            "impromptu-telemetry",
            Some(include_str!("../../packages/telemetry/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                #[cfg(feature = "pkg-store")]
                if !launch_is_scope_bound(&launch) {
                    return impromptu_telemetry::run_plugin_io_with_env_and_host(
                        r,
                        w,
                        cfg.as_deref(),
                        launch.spec.env,
                        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                    )
                    .await;
                }
                impromptu_telemetry::run_plugin_io_with_env(
                    r,
                    w,
                    cfg.as_deref(),
                    launch.spec.env,
                )
                .await
            },
        ),
        #[cfg(feature = "pkg-turn")]
        BuiltinEntry::new(
            "turn",
            "impromptu-turn",
            Some(include_str!("../../packages/turn/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch_cfg_path(&launch);
                let rt = impromptu_turn::TurnRuntime::from_config_path(cfg.as_deref());
                impromptu_turn::run_plugin_io(r, w, rt).await
            },
        ),
        #[cfg(feature = "pkg-workbench")]
        BuiltinEntry::new(
            "workbench",
            "impromptu-workbench",
            Some(include_str!("../../packages/workbench/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_workbench::run_stdio_plugin_with_io(cfg.as_deref(), r, w).await
            },
        ),
        #[cfg(feature = "pkg-workspace")]
        BuiltinEntry::new(
            "workspace",
            "impromptu-workspace",
            Some(include_str!("../../packages/workspace/plugin.toml")),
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

/// Manifest-only placeholder for `workbench` (full UI pack lives in `impromptu_ui_assets`).
#[cfg(feature = "pkg-workbench")]
const WORKBENCH_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/workbench/plugin.toml")),
];

/// Manifest-only placeholder for `speech2text` (full UI pack lives in `impromptu_ui_assets`; keeps
/// the `impromptu_speech2text` server crate unlinked from `impromptu`).
#[cfg(feature = "pkg-speech2text")]
const SPEECH2TEXT_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/speech2text/plugin.toml")),
];

/// Manifest-only placeholder for `models` (full UI pack lives in `impromptu_ui_assets`).
#[cfg(feature = "pkg-models")]
const MODELS_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/models/plugin.toml")),
];

/// Manifest-only placeholder for `flywheel` (full UI pack lives in `impromptu_ui_assets`).
#[cfg(feature = "pkg-flywheel")]
const FLYWHEEL_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/flywheel/plugin.toml")),
];

/// Manifest-only placeholder for `tasks` (full UI pack lives in `impromptu_ui_assets`).
#[cfg(feature = "pkg-tasks")]
const TASKS_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/tasks/plugin.toml")),
];

/// Manifest-only placeholder for `swarm` (full UI pack lives in `impromptu_ui_assets`).
#[cfg(feature = "pkg-swarm")]
const SWARM_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/swarm/plugin.toml")),
];

/// Manifest-only placeholder for `agents` (full UI pack lives in `impromptu_ui_assets`).
#[cfg(feature = "pkg-agents")]
const AGENTS_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../agent/plugin.toml")),
];

/// Manifest-only placeholder for `automations` (full UI pack lives in `impromptu_ui_assets`).
#[cfg(feature = "pkg-automations")]
const AUTOMATIONS_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/automations/plugin.toml")),
];

/// Manifest-only placeholder for `permissions` (full UI pack lives in `impromptu_ui_assets`; keeps
/// `impromptu_permissions` free of a direct `impromptu` dependency edge).
#[cfg(feature = "pkg-permissions")]
const PERMISSIONS_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/permissions/plugin.toml")),
];

/// Manifest-only placeholder for opt-in `computer` (full UI pack lives in `impromptu_ui_assets`).
#[cfg(feature = "pkg-computer")]
const COMPUTER_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/computer/plugin.toml")),
];

/// Manifest-only placeholder for the opt-in `cos` package UI slot (full UI pack lives in
/// `impromptu_ui_assets`).
#[cfg(feature = "pkg-cos")]
const COS_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/cos/ui/plugin.toml")),
];

/// Manifest-only placeholder for opt-in `diff` (full UI pack lives in `impromptu_ui_assets`).
#[cfg(feature = "pkg-diff")]
const DIFF_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/diff/plugin.toml")),
];

/// Manifest-only placeholder for opt-in `views` (full UI pack lives in `impromptu_ui_assets`;
/// gated with `workbench`, whose shell hosts it, because `impromptu_views` is not linked here).
#[cfg(feature = "pkg-workbench")]
const VIEWS_MANIFEST_ONLY_ASSETS: EmbeddedUiAssetList = &[
    ("plugin.toml", include_bytes!("../../packages/views/plugin.toml")),
];

/// UI packs that ship in the binary but stay off until the operator turns them on with
/// `[plugins.<name>] enabled = true` (`[packages.cos] enabled = true` for `cos`).
pub const OPT_IN_UI_PACKS: &[&str] = &["computer", "cos", "diff", "views"];

/// Returns whether the operator explicitly enabled opt-in UI pack `plugin`.
fn opt_in_ui_pack_enabled(
    plugin: &str,
    root: Option<&serde_json::Map<String, serde_json::Value>>,
) -> bool {
    use impromptu_core::plugin::is_plugin_name_enabled_in_config as enabled;
    if plugin != "cos" {
        return enabled(root, "agent", plugin, false, None, None);
    }
    // `cos` is a v2 package: its page follows the package switch that also starts its engine.
    let pkg = root.and_then(|r| r.get("packages")?.get("cos"));
    let flag = |v: Option<&serde_json::Value>| v.and_then(serde_json::Value::as_bool);
    flag(pkg.and_then(|p| p.get("enabled"))) == Some(true)
        && flag(pkg.and_then(|p| p.get("slots")?.get("ui"))) != Some(false)
        && enabled(root, "agent", plugin, true, None, None)
}

/// Returns compile-time embedded UI asset entries `(plugin_name, &[(rel_path, bytes)])` for OSS
/// built-in plugins that ship v2 `/plugin-assets/<plugin>/<sha16>/*` modules.
///
/// All first-party OSS UI plugins (`agents`, `automations`, `flywheel`, `models`, `permissions`,
/// `speech2text`, `swarm`, `tasks`, `workbench`, and the opt-in [`OPT_IN_UI_PACKS`]) live in the zero-dependency `impromptu_ui_assets`
/// leaf crate and carry only `plugin.toml` here so `impromptu` stays free of compiled frontend
/// assets while [`resolve_oss_static_plugin_packs`] still evaluates manifest policy; UI hosts
/// hydrate the full compiled pack at the binary boundary via
/// `impromptu_ui_assets::lookup_plugin_pack` or
/// `impromptu_ui::EmbeddedPluginAssetPack::lookup_registered_assets`.
pub const fn oss_embedded_plugin_ui_assets() -> EmbeddedPluginUiAssetTable {
    const ASSETS: EmbeddedPluginUiAssetTable = &[
        #[cfg(feature = "pkg-workbench")]
        (impromptu_workbench::PLUGIN_NAME, WORKBENCH_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-speech2text")]
        ("speech2text", SPEECH2TEXT_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-models")]
        (impromptu_models::PLUGIN_NAME, MODELS_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-flywheel")]
        (impromptu_flywheel::PLUGIN_NAME, FLYWHEEL_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-tasks")]
        (impromptu_tasks::PLUGIN_NAME, TASKS_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-swarm")]
        (impromptu_swarm::PLUGIN_NAME, SWARM_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-agents")]
        (impromptu_agents::PLUGIN_NAME, AGENTS_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-automations")]
        ("automations", AUTOMATIONS_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-permissions")]
        ("permissions", PERMISSIONS_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-computer")]
        ("computer", COMPUTER_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-cos")]
        ("cos", COS_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-diff")]
        ("diff", DIFF_MANIFEST_ONLY_ASSETS),
        #[cfg(feature = "pkg-workbench")]
        ("views", VIEWS_MANIFEST_ONLY_ASSETS),
    ];
    ASSETS
}

/// Enabled first-party (`Ring1a`) embedded UI packs plus explicitly disabled plugin names for
/// stateless `StaticUiHost` construction.
pub type ResolvedStaticPluginPacks = (Vec<(&'static str, EmbeddedUiAssetList)>, Vec<String>);

/// Resolves enabled first-party (`Ring1a`) OSS embedded UI packs and explicitly disabled plugin
/// names against optional operator config (`[plugins.<name>].{enabled,replace,cmd}`,
/// `[plugins].disabled`) for stateless `StaticUiHost` construction without pushing config-file
/// I/O into `StaticUiHost`.
pub fn resolve_oss_static_plugin_packs(
    explicit_config: Option<&Path>,
) -> Result<ResolvedStaticPluginPacks, String> {
    resolve_static_plugin_packs(oss_embedded_plugin_ui_assets(), explicit_config)
}

/// Resolves an arbitrary first-party embedded UI pack slice against optional operator config
/// (`[plugins.<name>].{enabled,replace,cmd}`, `[plugins].disabled`) for `StaticUiHost`.
pub fn resolve_static_plugin_packs(
    packs: &[(&'static str, EmbeddedUiAssetList)],
    explicit_config: Option<&Path>,
) -> Result<ResolvedStaticPluginPacks, String> {
    use impromptu_core::config::load_config_json;
    use impromptu_core::pkg::is_proto_segment;
    use impromptu_core::pkg::runtime::reject_legacy_plugin_config_keys;
    use impromptu_core::plugin::{
        is_plugin_name_enabled_in_config, is_spec_enabled_in_config, plugin_spec_from_manifest_toml,
        PluginPolicyConfig, RESERVED_PLUGINS_TABLE_KEYS,
    };
    use impromptu_core::redact::redact_secrets;
    use std::collections::BTreeSet;

    let mut root_opt: Option<serde_json::Map<String, serde_json::Value>> = None;
    let mut downgraded = BTreeSet::new();
    if let Some(cp) = resolve_config_path(explicit_config) {
        let meta = std::fs::metadata(&cp).map_err(|e| {
            format!("plugin config {}: {}", cp.display(), redact_secrets(&e.to_string()))
        })?;
        if meta.is_dir() {
            return Err(format!("plugin config {} is a directory", cp.display()));
        }
        let val = load_config_json(&cp).map_err(|e| redact_secrets(&e))?;
        let root = val.as_object().cloned().ok_or_else(|| {
            format!("plugin config {} must contain a top-level table", cp.display())
        })?;
        reject_legacy_plugin_config_keys(&root, Some(&cp)).map_err(|e| redact_secrets(&e))?;
        if let Some(plugins_val) = root.get("plugins").filter(|v| !v.is_null()) {
            let plugins_obj = plugins_val
                .as_object()
                .ok_or_else(|| format!("invalid [plugins] in {}: expected table", cp.display()))?;
            if let Some(dis_val) = plugins_obj.get("disabled").filter(|v| !v.is_null()) {
                let arr = dis_val.as_array().ok_or_else(|| {
                    format!("invalid [plugins].disabled in {}: expected array", cp.display())
                })?;
                for item in arr {
                    let s = item.as_str().ok_or_else(|| {
                        format!(
                            "invalid [plugins].disabled entry in {}: expected string",
                            cp.display()
                        )
                    })?;
                    if is_proto_segment(s) {
                        return Err("forbidden plugin name in [plugins].disabled".into());
                    }
                }
            }
            for (name, entry) in plugins_obj {
                if RESERVED_PLUGINS_TABLE_KEYS.contains(&name.as_str()) {
                    continue;
                }
                let Some(tbl) = entry.as_object() else {
                    continue;
                };
                if tbl.get("enabled").is_some_and(|v| !v.is_null() && !v.is_boolean()) {
                    return Err(format!(
                        "invalid [plugins.{name}].enabled in {}: expected boolean",
                        cp.display()
                    ));
                }
                if let Some(rep) = tbl.get("replace") {
                    match rep.as_bool() {
                        Some(true) => {
                            downgraded.insert(name.clone());
                        }
                        Some(false) => {}
                        None => {
                            return Err(format!(
                                "invalid [plugins.{name}].replace in {}: expected boolean",
                                cp.display()
                            ));
                        }
                    }
                }
                if tbl.get("cmd").is_some_and(|v| !v.is_null()) {
                    downgraded.insert(name.clone());
                }
            }
        }
        root_opt = Some(root);
    }

    let policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
    let mut enabled_packs = Vec::new();
    let mut disabled = Vec::new();
    for &(plugin, assets) in packs {
        let raw_toml = assets
            .iter()
            .find(|(k, _)| *k == "plugin.toml")
            .map(|(_, b)| {
                std::str::from_utf8(b)
                    .map_err(|_| format!("embedded plugin '{plugin}' plugin.toml is invalid UTF-8"))
            })
            .transpose()?;
        let enabled = match raw_toml {
            _ if OPT_IN_UI_PACKS.contains(&plugin) => {
                opt_in_ui_pack_enabled(plugin, root_opt.as_ref())
            }
            Some(raw) => {
                let spec = plugin_spec_from_manifest_toml(plugin, raw, PathBuf::new(), &policy)
                    .map_err(|e| redact_secrets(&e))?;
                is_spec_enabled_in_config(&spec, root_opt.as_ref(), None, None)
            }
            None => is_plugin_name_enabled_in_config(
                root_opt.as_ref(),
                "agent",
                plugin,
                true,
                None,
                None,
            ),
        };
        if !enabled {
            disabled.push(plugin.to_string());
        } else if !downgraded.contains(plugin) {
            enabled_packs.push((plugin, assets));
        }
    }
    Ok((enabled_packs, disabled))
}

/// Returns domain `core::rpc` [`impromptu_core::rpc::MethodSpec`] contracts owned by the linked
/// first-party OSS plugin crates (outside the core/turn protocol schema).
pub fn oss_builtin_contract_methods() -> Vec<impromptu_core::rpc::MethodSpec> {
    #[cfg(any(
        feature = "pkg-compaction",
        feature = "pkg-tape",
        feature = "pkg-insights",
        feature = "pkg-skills",
        feature = "pkg-store",
    ))]
    {
        let mut out = Vec::new();
        #[cfg(feature = "pkg-compaction")]
        out.extend(impromptu_compaction::rpc::compaction_plugin_methods());
        #[cfg(feature = "pkg-tape")]
        out.extend(impromptu_tape::rpc::tape_contract_methods());
        #[cfg(feature = "pkg-insights")]
        out.extend(impromptu_insights::insights_contract_methods());
        #[cfg(feature = "pkg-skills")]
        out.push(impromptu_skills::rpc::skill_read_method_spec());
        #[cfg(feature = "pkg-store")]
        {
            out.extend(impromptu_store::rpc::store_host_methods());
            out.extend(impromptu_store::rpc::store_backend_methods());
        }
        out
    }
    #[cfg(not(any(
        feature = "pkg-compaction",
        feature = "pkg-tape",
        feature = "pkg-insights",
        feature = "pkg-skills",
        feature = "pkg-store",
    )))]
    {
        Vec::new()
    }
}

/// Mounts `impromptu_net`'s `emit_event` tool onto `ctx` using the `EmitRouter` extension.
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
pub(crate) fn register_net_emit_tool(ctx: &mut impromptu_core::Context) {
    #[cfg(feature = "pkg-net")]
    if let Some(er) = ctx.extensions.get::<Arc<impromptu_core::emit::EmitRouter>>() {
        ctx.tool(impromptu_net::emit_event_tool(&er));
    }
    #[cfg(not(feature = "pkg-net"))]
    let _ = ctx;
}

/// Idempotently registers all 30 first-party OSS plugins in `impromptu_core`'s process-wide
/// in-process built-in registry.
pub fn register_oss_builtins() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        register_builtin_plugins(oss_builtin_entries());
        #[cfg(feature = "pkg-store")]
        let _ = builtin_strict_graph_schema_registry();
    });
}

/// Registers the current CLI executable (`<current_exe> state --listen <sock>`) as the
/// detached shared-state daemon command used by [`impromptu_store::ensure_store_daemon`].
///
/// Call only from CLI binaries that dispatch `state` (never from test harnesses whose
/// `current_exe()` does not accept `state --listen`).
pub fn register_self_store_daemon() {
    #[cfg(feature = "pkg-store")]
    if let Ok(exe) = std::env::current_exe() {
        impromptu_store::register_store_daemon_command(exe, vec!["state".to_string()]);
    }
}

/// Runs the legacy embedded SQLite WAL + memory `core::rpc` store server over a
/// Unix domain socket (`Some(sock)`) or stdio (`None`) with strict
/// `GraphSchemaRegistry` enforcement active by default (`pure_store = false`).
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub(crate) async fn run_sqlite_rpc_server(
    listen: Option<&Path>,
    operator_cfg: Option<PathBuf>,
) -> Result<(), String> {
    let opener =
        Arc::new(store_sqlite_rpc::SharedStoreOpener::new(store_sqlite_rpc::SqliteStoreOpener));
    let init: store_sqlite_rpc::StoreInitFn = Arc::new(move |store, cfg_path| {
        configure_sqlite_rpc_store_schemas(store, operator_cfg.as_deref().or(cfg_path))
    });
    match listen {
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

#[cfg(all(feature = "pkg-postgres-store", feature = "pkg-store"))]
fn apply_shared_store_env_to_postgres(
    mut opts: impromptu_postgres_store::PostgresStoreOptions,
    lookup: impl Fn(&str) -> Option<String>,
) -> impromptu_postgres_store::PostgresStoreOptions {
    use impromptu_postgres_store::{
        is_postgres_url, ENV_POSTGRES_DATABASE, ENV_POSTGRES_TARGET, ENV_POSTGRES_URL,
        ENV_POSTGRES_URL_FILE,
    };
    use impromptu_store::{
        resolve_store_url_from_env_lookup, STORE_ENV_PASSWORD_FILE, STORE_ENV_URL,
        STORE_ENV_URL_FILE,
    };
    let non_empty = |k: &str| lookup(k).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let has_url = non_empty(STORE_ENV_URL).is_some();
    let has_url_file = non_empty(STORE_ENV_URL_FILE).is_some();
    let has_explicit_pg = non_empty(ENV_POSTGRES_URL).is_some()
        || non_empty(ENV_POSTGRES_URL_FILE).is_some()
        || non_empty(ENV_POSTGRES_DATABASE).is_some()
        || non_empty(ENV_POSTGRES_TARGET).is_some();
    if has_url && has_url_file {
        if opts.env_error.is_none() {
            opts.env_error = Some(format!(
                "{STORE_ENV_URL} and {STORE_ENV_URL_FILE} are mutually exclusive"
            ));
        }
    } else if !has_explicit_pg && (has_url || has_url_file) {
        match resolve_store_url_from_env_lookup(&lookup) {
            Ok(Some(url)) if is_postgres_url(url.as_str()) => {
                opts.default_target = Some(url.as_str().to_string());
            }
            Ok(_) => {}
            Err(e) => {
                if opts.env_error.is_none() {
                    opts.env_error = Some(e);
                }
            }
        }
    }
    if opts.password_file.is_none() {
        opts.password_file = non_empty(STORE_ENV_PASSWORD_FILE).map(std::path::PathBuf::from);
    }
    opts
}

/// Builds [`impromptu_postgres_store::PostgresStoreOptions`] from the process environment,
/// overlaying the canonical `impromptu_store` `IMP_STORE_URL` / `IMP_STORE_URL_FILE` /
/// `IMP_STORE_PASSWORD_FILE` settings via typed fields.
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm"
))]
pub(crate) fn postgres_options_from_process_env() -> impromptu_postgres_store::PostgresStoreOptions
{
    apply_shared_store_env_to_postgres(
        impromptu_postgres_store::PostgresStoreOptions::from_process_env(),
        |k| std::env::var(k).ok(),
    )
}

/// Builds [`impromptu_postgres_store::PostgresStoreOptions`] from an isolated plugin env map,
/// overlaying `IMP_STORE_URL` / `IMP_STORE_URL_FILE` / `IMP_STORE_PASSWORD_FILE` via typed fields.
#[cfg(all(feature = "pkg-postgres-store", feature = "pkg-store"))]
pub(crate) fn postgres_options_from_env_map(
    env: &std::collections::BTreeMap<String, String>,
) -> impromptu_postgres_store::PostgresStoreOptions {
    apply_shared_store_env_to_postgres(
        impromptu_postgres_store::PostgresStoreOptions::from_env_map(env),
        |k| env.get(k).cloned(),
    )
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
const SUPERVISED_WAKE_CRON_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Loads `WakeRouter` and `AttentionCap` strictly when `imp up` marks its supervised
/// `imp state --http` child with `IMP_SUPERVISOR_WAKE_ROUTER=1`, keeping standalone
/// `imp state --http` 100% passive and domain-free.
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub(crate) fn load_supervised_wake_hooks(
    cfg_path: Option<&Path>,
) -> Result<Option<(impromptu_swarm::WakeRouter, impromptu_swarm::AttentionCap)>, String> {
    if std::env::var_os(crate::supervise::ENV_SUPERVISOR_WAKE_ROUTER).is_none_or(|v| v != "1") {
        return Ok(None);
    }
    let Some(p) = cfg_path.filter(|p| p.is_file()) else {
        return Ok(Some((
            impromptu_swarm::WakeRouter::default(),
            impromptu_swarm::AttentionCap::default(),
        )));
    };
    let wake_router = impromptu_core::config::try_load_config_section::<impromptu_swarm::WakeRouter>(
        p,
        "swarm.wake_router",
    )?
    .with_config_path(Some(p.to_path_buf()))?;
    let attention_cap =
        impromptu_core::config::try_load_config_section::<impromptu_swarm::AttentionCap>(
            p,
            "swarm.attention_cap",
        )?;
    Ok(Some((wake_router, attention_cap)))
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub(crate) fn attach_supervised_wake_hooks(
    store: &impromptu_store::Store,
    wake_hooks: Option<(impromptu_swarm::WakeRouter, impromptu_swarm::AttentionCap)>,
) -> Result<(), String> {
    if store.backend().is_remote_rpc() {
        return Ok(());
    }
    if let Some((wake_router, attention_cap)) = wake_hooks {
        impromptu_swarm::ensure_read_marker_table(store)?;
        store.install_hook_plugin(&wake_router)?;
        store.install_hook_plugin(&attention_cap)?;
        if let Some(hooks) = store.hooks() {
            hooks.start_periodic_cron_tick(
                Arc::clone(store.backend()),
                SUPERVISED_WAKE_CRON_INTERVAL,
                None,
            );
        }
    }
    Ok(())
}

/// Blocking counterpart to [`open_sqlite_http_store`] for callers already inside `spawn_blocking`.
///
/// Under `split_store_sqlite`, wraps the shared `impromptu_core::state::StoreBackend` returned by
/// `SqliteStoreOpener` directly via `wrap_opened_http_store` (matching the non-split build) instead
/// of routing through an in-process `RpcStoreBackend`, so authoritative internal `Caller::store()`
/// commits (cloud bootstrap pairing, Tailscale owner claim, solo owner bootstrap) succeed while
/// `StoreHttpServer` still enforces `StoreSessionAuth` on every external HTTP request.
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub(crate) fn open_sqlite_http_store_blocking(
    target: String,
    read_only: bool,
    server_auth: impromptu_store::StoreServerAuth,
) -> Result<impromptu_store::Store, String> {
    use store_sqlite_rpc::StoreServerOpener;
    let wake_hooks = if read_only {
        None
    } else {
        load_supervised_wake_hooks(server_auth.config_path())?
    };
    let raw = store_sqlite_rpc::SqliteStoreOpener
        .open(&impromptu_store::StoreOpenParams { target, read_only, ..Default::default() })
        .map_err(|e| impromptu_store::redact_uri_passwords_in_text(&e.message))?;
    #[cfg(split_store_sqlite)]
    let opened = impromptu_store::OpenedStore {
        backend: raw.backend,
        backend_name: raw.backend_name,
        path: raw.path,
        shared_hooks: None,
    };
    #[cfg(not(split_store_sqlite))]
    let opened = raw;
    let store = crate::store_server::wrap_opened_http_store(opened, &server_auth, read_only)?;
    attach_supervised_wake_hooks(&store, wake_hooks)?;
    Ok(store)
}

/// Opens a passive (`pure_store = true`) SQLite-backed [`impromptu_store::Store`]
/// for `imp store --http`, applying only neutral L1 `store_http` schemas onto
/// the authoritative local store as `Caller::store()` without loading domain
/// plugins or OOP store-plugin background loops.
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub(crate) async fn open_sqlite_http_store(
    target: String,
    read_only: bool,
    server_auth: impromptu_store::StoreServerAuth,
) -> Result<impromptu_store::Store, String> {
    tokio::task::spawn_blocking(move || {
        open_sqlite_http_store_blocking(target, read_only, server_auth)
    })
    .await
    .map_err(|e| format!("sqlite store open task failed: {e}"))?
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", split_store_sqlite))]
pub(crate) fn backup_sqlite_store_file(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> Result<String, String> {
    let report = impromptu_store_sqlite::backup_sqlite_store(src, dst)?;
    Ok(report.sha256)
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", not(split_store_sqlite)))]
pub(crate) fn backup_sqlite_store_file(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> Result<String, String> {
    let report = impromptu_store::backup_sqlite_store(src, dst)?;
    Ok(report.sha256)
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", not(split_store_sqlite)))]
pub(crate) async fn seed_sqlite_store(
    target: String,
    server_auth: impromptu_store::StoreServerAuth,
    docs: std::collections::BTreeMap<String, serde_json::Value>,
    opts: crate::store_seed::SeedApplyOpts,
) -> Result<crate::store_seed::StoreSeedReport, String> {
    let store = open_sqlite_http_store(target, opts.dry_run, server_auth).await?;
    tokio::task::spawn_blocking(move || {
        crate::store_seed::seed_policy_docs_into_store(
            &store,
            &impromptu_store::store_caller(),
            &docs,
            &opts,
        )
    })
    .await
    .map_err(|e| format!("sqlite seed task failed: {e}"))?
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", split_store_sqlite))]
fn seed_split_sqlite_inner(
    store: &impromptu_store_sqlite::Store,
    docs: &std::collections::BTreeMap<String, serde_json::Value>,
    opts: &crate::store_seed::SeedApplyOpts,
) -> Result<crate::store_seed::StoreSeedReport, String> {
    use crate::store_seed::{normalized_tags, SeedItemAction, SeedItemReport, StoreSeedReport};
    use impromptu_services::rbac::{StoreMemberRole, StoreMemberStatus};
    use impromptu_store::policy::ALL_POLICY_NODE_IDS;
    use impromptu_store_sqlite::{ColDef, ColType, IndexDef, TableSchema};

    const STORE_MEMBERS_SCHEMA: TableSchema = TableSchema {
        name: "store_members",
        primary_key: "principal",
        columns: &[
            ColDef::new("principal", ColType::Text),
            ColDef::nullable("external_iss", ColType::Text),
            ColDef::nullable("external_sub", ColType::Text),
            ColDef::new("role", ColType::Text),
            ColDef::new("status", ColType::Text),
            ColDef::nullable("invited_by", ColType::Text),
            ColDef::new("joined_at_ms", ColType::Int),
            ColDef::new("updated_at_ms", ColType::Int),
        ],
        indexes: &[IndexDef::new("idx_store_members_role_status", &["role", "status"])],
        versioned: true,
    };

    if let Some(ref owner) = opts.owner {
        if !impromptu_store::is_human_principal(owner.trim()) {
            return Err(format!("--owner '{owner}' must be a canonical human:* principal"));
        }
    }
    let caller = impromptu_store_sqlite::store_caller();
    let seed_store = store.clone().with_caller(caller.clone());
    let expected_tags = vec!["policy".to_string()];
    let mut items = Vec::with_capacity(ALL_POLICY_NODE_IDS.len());
    let mut preconditions = Vec::new();
    let mut ops = Vec::new();
    let mut created = 0usize;
    let mut updated = 0usize;
    let mut unchanged = 0usize;

    for id in ALL_POLICY_NODE_IDS.iter().copied() {
        let body = docs
            .get(id)
            .ok_or_else(|| format!("missing composed policy document '{id}'"))?;
        let existing = seed_store.node_get(id).map_err(|e| format!("node_get('{id}') failed: {e}"))?;
        let matches = existing.as_ref().is_some_and(|node| {
            !node.deleted && normalized_tags(&node.tags) == expected_tags && &node.body == body
        });
        if matches {
            unchanged += 1;
            items.push(SeedItemReport {
                id: id.to_string(),
                action: SeedItemAction::Unchanged,
                prev_version: existing.as_ref().map(|n| n.version),
            });
            continue;
        }
        let prev_version = existing.as_ref().map(|n| n.version);
        if prev_version.is_some() {
            updated += 1;
            items.push(SeedItemReport {
                id: id.to_string(),
                action: SeedItemAction::Update,
                prev_version,
            });
        } else {
            created += 1;
            items.push(SeedItemReport {
                id: id.to_string(),
                action: SeedItemAction::Create,
                prev_version: None,
            });
        }
        preconditions.push(impromptu_store_sqlite::Precondition::NodeVersion {
            id: id.to_string(),
            expected: prev_version.unwrap_or(0),
        });
        ops.push(impromptu_store_sqlite::CommitOp::PutNode {
            id: Some(id.to_string()),
            tags: expected_tags.clone(),
            owner: impromptu_store_sqlite::OMITTED_ACTOR.to_string(),
            body: body.clone(),
        });
    }

    if !opts.dry_run && !ops.is_empty() {
        seed_store
            .commit_as(&caller, &preconditions, &ops)
            .map_err(|e| format!("policy seed commit failed: {e}"))?;
    }

    let mut owner_seeded = None;
    if let Some(ref raw_owner) = opts.owner {
        let owner = raw_owner.trim();
        if !opts.dry_run {
            seed_store
                .ensure_table(&STORE_MEMBERS_SCHEMA)
                .map_err(|e| e.to_string())?;
            let pk = impromptu_store_sqlite::SqlVal::Text(owner.to_string());
            let cur = seed_store
                .backend()
                .read(impromptu_store_sqlite::StoreRead::TableGet {
                    table: "store_members".to_string(),
                    pk: pk.clone(),
                })
                .map_err(|e| e.to_string())?;
            let (needs_upsert, expected_ver, prev_joined) = match cur {
                impromptu_store_sqlite::StoreReadResult::TableRow(Some(row)) => {
                    let role = row
                        .columns
                        .get("role")
                        .and_then(|v| match v {
                            impromptu_store_sqlite::SqlVal::Text(s) => Some(s.as_str()),
                            _ => None,
                        })
                        .unwrap_or("");
                    let status = row
                        .columns
                        .get("status")
                        .and_then(|v| match v {
                            impromptu_store_sqlite::SqlVal::Text(s) => Some(s.as_str()),
                            _ => None,
                        })
                        .unwrap_or("");
                    let joined = row.columns.get("joined_at_ms").and_then(|v| match v {
                        impromptu_store_sqlite::SqlVal::Int(n) => Some(*n),
                        _ => None,
                    });
                    (
                        role != StoreMemberRole::Owner.as_str()
                            || status != StoreMemberStatus::Active.as_str(),
                        row.version,
                        joined,
                    )
                }
                _ => (true, None, None),
            };
            if needs_upsert {
                let now_ms = seed_store.backend().now_ms();
                let mut cols = std::collections::BTreeMap::new();
                cols.insert(
                    "principal".to_string(),
                    impromptu_store_sqlite::SqlVal::Text(owner.to_string()),
                );
                cols.insert(
                    "role".to_string(),
                    impromptu_store_sqlite::SqlVal::Text(StoreMemberRole::Owner.as_str().to_string()),
                );
                cols.insert(
                    "status".to_string(),
                    impromptu_store_sqlite::SqlVal::Text(StoreMemberStatus::Active.as_str().to_string()),
                );
                cols.insert(
                    "invited_by".to_string(),
                    impromptu_store_sqlite::SqlVal::Text(caller.principal.clone()),
                );
                cols.insert(
                    "joined_at_ms".to_string(),
                    impromptu_store_sqlite::SqlVal::Int(prev_joined.unwrap_or(now_ms)),
                );
                cols.insert(
                    "updated_at_ms".to_string(),
                    impromptu_store_sqlite::SqlVal::Int(now_ms),
                );
                let pre = match expected_ver {
                    Some(v) => vec![impromptu_store_sqlite::Precondition::TableVersion {
                        table: "store_members".to_string(),
                        pk: pk.clone(),
                        expected: v,
                    }],
                    None => Vec::new(),
                };
                seed_store
                    .commit_as(
                        &caller,
                        &pre,
                        &[impromptu_store_sqlite::CommitOp::TablePut {
                            table: "store_members".to_string(),
                            pk,
                            values: cols,
                            actor: caller.principal.clone(),
                            silent: false,
                        }],
                    )
                    .map_err(|e| format!("store_members owner seed failed: {e}"))?;
            }
        }
        owner_seeded = Some(owner.to_string());
    }

    Ok(StoreSeedReport {
        profile: opts.profile.clone(),
        dry_run: opts.dry_run,
        owner_seeded,
        created,
        updated,
        unchanged,
        items,
    })
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", split_store_sqlite))]
pub(crate) async fn seed_sqlite_store(
    target: String,
    server_auth: impromptu_store::StoreServerAuth,
    docs: std::collections::BTreeMap<String, serde_json::Value>,
    opts: crate::store_seed::SeedApplyOpts,
) -> Result<crate::store_seed::StoreSeedReport, String> {
    let secret = match server_auth.secret() {
        Some(s) => *s,
        None => impromptu_store::generate_store_secret()?,
    };
    let scope = server_auth.scope().map(str::to_string);
    let admin_token = hex::encode(secret);
    let read_only = opts.dry_run;
    let report_slot: Arc<std::sync::Mutex<Option<crate::store_seed::StoreSeedReport>>> =
        Arc::new(std::sync::Mutex::new(None));
    let report_slot_cb = Arc::clone(&report_slot);
    tokio::task::spawn_blocking(move || {
        let init: store_sqlite_rpc::StoreInitFn = Arc::new(move |store, _open_cfg| {
            configure_pure_split_sqlite_http_store(store)?;
            let rep = seed_split_sqlite_inner(store, &docs, &opts)?;
            *impromptu_core::lock_or_recover(&report_slot_cb) = Some(rep);
            Ok(())
        });
        let backend = impromptu_store::RpcStoreBackend::connect_in_process_registry_with_token(
            move |shutdown| {
                let auth = store_sqlite_rpc::StoreServerAuth::with_secret(secret, scope)
                    .with_config_path(None)
                    .with_plugin_roots(Vec::new())
                    .with_store_initializer(init);
                store_sqlite_rpc::build_store_registry_with_auth(
                    "store",
                    Some(env!("CARGO_PKG_VERSION")),
                    Arc::new(store_sqlite_rpc::SqliteStoreOpener),
                    auth,
                    shutdown,
                )
            },
            Some(admin_token),
            impromptu_store::StoreOpenParams { target, read_only, ..Default::default() },
        )
        .map_err(|e| impromptu_store::redact_uri_passwords_in_text(&e))?;
        drop(backend);
        let rep = impromptu_core::lock_or_recover(&report_slot)
            .take()
            .ok_or_else(|| "sqlite store seed did not produce report".to_string())?;
        Ok(rep)
    })
    .await
    .map_err(|e| format!("sqlite store seed task failed: {e}"))?
}

#[cfg(feature = "pkg-flywheel")]
pub const DEFAULT_EFFICIENCY_WINDOW_HOURS: u64 =
    impromptu_flywheel::DEFAULT_EFFICIENCY_WINDOW_HOURS;
#[cfg(feature = "pkg-flywheel")]
pub const DEFAULT_MIN_CALL_SAMPLES: usize = impromptu_flywheel::DEFAULT_MIN_CALL_SAMPLES;
#[cfg(feature = "pkg-flywheel")]
pub const DEFAULT_MIN_TASK_SAMPLES: usize = impromptu_flywheel::DEFAULT_MIN_TASK_SAMPLES;

#[cfg(feature = "pkg-flywheel")]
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
#[cfg(all(feature = "pkg-flywheel", feature = "pkg-store"))]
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
        print!("{}", impromptu_flywheel::render_efficiency_text(&report, args.verbose));
    }

    if args.check
        && (report.status == impromptu_flywheel::HealthStatus::Fail || !ratchet_failures.is_empty())
    {
        let msg = if ratchet_failures.is_empty() {
            "runtime efficiency check failed (status='fail')".to_string()
        } else {
            format!("runtime efficiency check failed: {}", ratchet_failures.join("; "))
        };
        return Err(msg);
    }
    Ok(())
}

/// Persists `AutoMode` judge token/latency usage into `telemetry.db` (`usage_events` table) and emits
/// `"model.judge.completed"` into Store without exposing `impromptu_telemetry` outside `builtins.rs`.
#[cfg(all(feature = "pkg-store", feature = "pkg-services", not(feature = "pkg-telemetry")))]
pub fn auto_mode_telemetry_sink(
    _store: Option<&impromptu_store::Store>,
) -> Option<impromptu_services::policy::AutoModeTelemetryFn> {
    None
}

/// Persists `AutoMode` judge token/latency usage when `pkg-telemetry` is compiled in.
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-telemetry"))]
pub fn auto_mode_telemetry_sink(
    store: Option<&impromptu_store::Store>,
) -> Option<impromptu_services::policy::AutoModeTelemetryFn> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static JUDGE_SEQ: AtomicU64 = AtomicU64::new(1);

    let st = store.cloned()?;
    Some(Arc::new(move |ev: impromptu_services::policy::AutoModeTelemetryEvent| {
        let st = st.clone();
        Box::pin(async move {
            let caller = impromptu_store::store_caller();
            let model_id = ev.usage.model_id.trim();
            let provider = ev.usage.provider.as_deref().unwrap_or("").trim();
            let ts_ms = ev.ts_ms.max(0);
            let seq = JUDGE_SEQ.fetch_add(1, Ordering::Relaxed);
            let tokens_in = u64::try_from(ev.usage.tokens_in).unwrap_or(0);
            let tokens_cached = u64::try_from(ev.usage.tokens_cached).unwrap_or(0).min(tokens_in);
            let tokens_cw = u64::try_from(ev.usage.tokens_cache_write).unwrap_or(0);
            let tokens_out = u64::try_from(ev.usage.tokens_out).unwrap_or(0);
            let tokens_thought = u64::try_from(ev.usage.tokens_thought).unwrap_or(0);
            let cw_other = (tokens_cw > 0).then_some(tokens_cw);
            let input_uncached = tokens_in.saturating_sub(tokens_cached).saturating_sub(tokens_cw);
            let has_tokens = tokens_in > 0 || tokens_cw > 0 || tokens_out > 0 || tokens_thought > 0;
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
            let target = if model_id.is_empty() { ev.tool_name.as_str() } else { model_id };
            let _ = st.emit_event(
                &caller,
                "model.judge.completed",
                target,
                serde_json::to_value(&ev).ok(),
            );
        })
    }))
}

/// Extension graph-schema registration callback for downstream host overlays (registered via
/// [`register_extra_graph_schemas`]).
#[cfg(feature = "pkg-store")]
pub type ExtraGraphSchemaFn = fn(&mut impromptu_store::GraphSchemaRegistry) -> Result<(), String>;

#[cfg(feature = "pkg-store")]
fn extra_graph_schema_fns() -> &'static std::sync::Mutex<Vec<ExtraGraphSchemaFn>> {
    static EXTRA: std::sync::OnceLock<std::sync::Mutex<Vec<ExtraGraphSchemaFn>>> =
        std::sync::OnceLock::new();
    EXTRA.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// Registers an idempotent downstream graph-schema provider included in
/// [`register_builtin_graph_schemas`] and enforced by [`crate::run_store_server`].
#[cfg(feature = "pkg-store")]
pub fn register_extra_graph_schemas(f: ExtraGraphSchemaFn) {
    let mut guard = extra_graph_schema_fns().lock().unwrap_or_else(|e| e.into_inner());
    if !guard.iter().any(|cur| std::ptr::fn_addr_eq(*cur, f)) {
        guard.push(f);
    }
}

/// Populates `reg` with all first-party built-in plugin [`impromptu_store::NodeSchema`]s and
/// [`impromptu_store::EdgeSchema`]s (plus any registered downstream extensions), leaving
/// `enforce_registered_schemas` control to the caller.
#[cfg(feature = "pkg-store")]
pub fn register_builtin_graph_schemas(
    reg: &mut impromptu_store::GraphSchemaRegistry,
) -> Result<(), String> {
    #[cfg(feature = "pkg-tasks")]
    impromptu_tasks::register_tasks_graph_schemas(reg)?;
    #[cfg(feature = "pkg-swarm")]
    {
        impromptu_swarm::register_swarm_graph_schemas(reg)?;
        impromptu_swarm::register_legacy_goal_graph_schema(reg)?;
    }
    #[cfg(feature = "pkg-flywheel")]
    impromptu_flywheel::register_flywheel_graph_schemas(reg)?;
    #[cfg(feature = "pkg-feedback")]
    impromptu_feedback::register_feedback_graph_schemas(reg)?;
    #[cfg(feature = "pkg-services")]
    impromptu_services::register_services_graph_schemas(reg)?;
    #[cfg(feature = "pkg-knowledge")]
    impromptu_knowledge::register_knowledge_graph_schemas(reg)?;
    #[cfg(feature = "pkg-insights")]
    impromptu_insights::register_insights_graph_schemas(reg)?;
    #[cfg(feature = "pkg-github")]
    impromptu_github::register_github_graph_schemas(reg)?;
    #[cfg(feature = "pkg-slack")]
    impromptu_slack::register_slack_graph_schemas(reg)?;
    #[cfg(feature = "pkg-agents")]
    impromptu_agents::register_agent_graph_schemas(reg)?;
    #[cfg(feature = "pkg-automations")]
    impromptu_automations::register_automation_graph_schemas(reg)?;
    for kind in [
        #[cfg(feature = "pkg-automations")]
        impromptu_automations::trigger::CRON_TRIGGER_KIND,
        "ui_construction",
        "onboarding_state",
    ]
    {
        let schema = impromptu_store::NodeSchema::new(impromptu_store::NodeKind::new(kind)?);
        if reg.node_schema(kind).is_none_or(|cur| cur != &schema) {
            reg.register_node(schema)?;
        }
    }
    let extras: Vec<ExtraGraphSchemaFn> =
        extra_graph_schema_fns().lock().unwrap_or_else(|e| e.into_inner()).clone();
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
#[cfg(feature = "pkg-store")]
pub fn builtin_strict_graph_schema_registry() -> Result<impromptu_store::GraphSchemaRegistry, String>
{
    let mut reg = impromptu_store::GraphSchemaRegistry::new()
        .with_enforce_registered_schemas(true)
        .with_require_non_empty_edge_kinds(true);
    register_builtin_graph_schemas(&mut reg)?;
    Ok(reg)
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services"))]
fn inbox_response_validator_from_config(
    cfg_path: Option<&Path>,
) -> Result<impromptu_services::InboxResponseValidator, String> {
    let rbac = impromptu_services::Rbac::from_config_path(cfg_path)?;
    Ok(impromptu_services::InboxResponseValidator::new(
        rbac.config.enabled.then_some(rbac.config.roster).flatten(),
    ))
}

/// Registers all first-party Store graph schemas (and, when `pkg-services` is enabled, the
/// idempotent `impromptu_services::InboxResponseValidator` configured with RBAC tenancy from
/// `cfg_path`) onto a hooked [`impromptu_store::Store`] and applies `[store].schema_mode`
/// (defaulting to [`impromptu_store::GraphSchemaMode::Strict`]; zero extra hooks).
#[cfg(feature = "pkg-store")]
pub fn configure_builtin_store_schemas(
    store: &impromptu_store::Store,
    cfg_path: Option<&Path>,
) -> Result<impromptu_store::GraphSchemaMode, String> {
    let mode = impromptu_store::resolve_store_schema_mode(cfg_path)?;
    if !store.hooks().is_some_and(|h| h.has_schema_registry()) {
        return Ok(mode);
    }
    store.register_graph_schemas(register_builtin_graph_schemas)?;
    #[cfg(feature = "pkg-cos")]
    ensure_cos_store_schemas_if_enabled(store, cfg_path)?;
    let strict = mode.is_strict();
    store.set_enforce_registered_schemas(true)?;
    store.set_require_non_empty_edge_kinds(true)?;
    store.set_schema_warn_only(!strict)?;
    #[cfg(feature = "pkg-services")]
    if !store.has_commit_validator(impromptu_services::INBOX_RESPONSE_VALIDATOR_NAME) {
        store.register_commit_validator(Arc::new(inbox_response_validator_from_config(cfg_path)?))?;
    }
    Ok(mode)
}

#[cfg(all(feature = "pkg-store", not(split_store_sqlite)))]
fn configure_sqlite_rpc_store_schemas(
    store: &impromptu_store::Store,
    cfg_path: Option<&Path>,
) -> Result<(), String> {
    configure_builtin_store_schemas(store, cfg_path).map(|_| ())
}

#[cfg(any(
    all(feature = "pkg-store", split_store_sqlite),
    all(feature = "pkg-automations", feature = "pkg-codemode"),
))]
fn split_serde_map<T: serde::Serialize + ?Sized, U: serde::de::DeserializeOwned>(
    value: &T,
) -> Result<U, String> {
    let v = serde_json::to_value(value).map_err(|e| e.to_string())?;
    serde_json::from_value(v).map_err(|e| e.to_string())
}

#[cfg(all(feature = "pkg-store", split_store_sqlite))]
fn copy_schema_registry_to_split_sqlite(
    store: &impromptu_store_sqlite::Store,
    src: &impromptu_store::GraphSchemaRegistry,
) -> Result<(), String> {
    store.register_graph_schemas(|reg| {
        for ns in src.node_schemas() {
            let mapped: impromptu_store_sqlite::NodeSchema = split_serde_map(ns)?;
            if reg.node_schema(mapped.kind.as_str()).is_none_or(|cur| cur != &mapped) {
                reg.register_node(mapped)?;
            }
        }
        for es in src.edge_schemas() {
            let mapped: impromptu_store_sqlite::EdgeSchema = split_serde_map(es)?;
            if reg.edge_schema(mapped.kind.as_str()).is_none_or(|cur| cur != &mapped) {
                reg.register_edge(mapped)?;
            }
        }
        Ok(())
    })
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", split_store_sqlite))]
fn configure_pure_split_sqlite_http_store(
    store: &impromptu_store_sqlite::Store,
) -> Result<(), String> {
    let seed_store = store.clone().with_caller(impromptu_store_sqlite::store_caller());
    if seed_store.hooks().is_some_and(|h| h.has_schema_registry()) {
        let mut src = impromptu_store::GraphSchemaRegistry::new();
        impromptu_store_http::register_store_http_graph_schemas(&mut src)?;
        copy_schema_registry_to_split_sqlite(&seed_store, &src)?;
        seed_store.set_enforce_registered_schemas(false)?;
        seed_store.set_require_non_empty_edge_kinds(false)?;
    }
    Ok(())
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", split_store_sqlite))]
struct SplitSqliteInboxResponseValidator(impromptu_services::InboxResponseValidator);

#[cfg(all(feature = "pkg-store", feature = "pkg-services", split_store_sqlite))]
impl impromptu_store_sqlite::CommitValidator for SplitSqliteInboxResponseValidator {
    fn name(&self) -> &str {
        impromptu_services::INBOX_RESPONSE_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        ctx: &'a impromptu_store_sqlite::CommitValidateContext,
        preconditions: &'a [impromptu_core::state::Precondition],
        ops: &'a [impromptu_core::state::CommitOp],
        state: &'a Option<impromptu_core::StateFn>,
    ) -> impromptu_store_sqlite::PipelineFut<'a, Result<(), impromptu_core::state::CommitError>> {
        Box::pin(async move {
            let mut mapped: impromptu_store::CommitValidateContext =
                split_serde_map(ctx).map_err(impromptu_core::state::CommitError::Validation)?;
            mapped.meta.wake_verified = ctx.meta.wake_verified;
            impromptu_store::CommitValidator::validate(
                &self.0,
                &mapped,
                preconditions,
                ops,
                state,
            )
            .await
        })
    }
}

#[cfg(all(feature = "pkg-store", split_store_sqlite))]
fn configure_sqlite_rpc_store_schemas(
    store: &impromptu_store_sqlite::Store,
    cfg_path: Option<&Path>,
) -> Result<(), String> {
    let mode = impromptu_store::resolve_store_schema_mode(cfg_path)?;
    if !store.hooks().is_some_and(|h| h.has_schema_registry()) {
        return Ok(());
    }
    let src = {
        #[cfg(feature = "pkg-cos")]
        {
            let mut reg = builtin_strict_graph_schema_registry()?;
            if is_cos_enabled_for_config(cfg_path)? {
                register_cos_graph_schemas(&mut reg)?;
            }
            reg
        }
        #[cfg(not(feature = "pkg-cos"))]
        {
            builtin_strict_graph_schema_registry()?
        }
    };
    copy_schema_registry_to_split_sqlite(store, &src)?;
    let strict = mode.is_strict();
    store.set_enforce_registered_schemas(true)?;
    store.set_require_non_empty_edge_kinds(true)?;
    store.set_schema_warn_only(!strict)?;
    #[cfg(feature = "pkg-services")]
    if !store.has_commit_validator(impromptu_services::INBOX_RESPONSE_VALIDATOR_NAME) {
        store.register_commit_validator(Arc::new(SplitSqliteInboxResponseValidator(
            inbox_response_validator_from_config(cfg_path)?,
        )))?;
    }
    Ok(())
}

/// Runs the idempotent first-party typed node/edge backfill (unless `validate_only` is set) and
/// audits the entire graph against [`builtin_strict_graph_schema_registry`].
#[cfg(all(feature = "pkg-store", feature = "pkg-swarm"))]
pub fn backfill_and_validate_builtin_store(
    store: &impromptu_store::Store,
    validate_only: bool,
) -> Result<
    (Option<impromptu_swarm::GraphBackfillReport>, impromptu_store::GraphValidationReport),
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
        Some(impromptu_swarm::backfill_typed_graph(store, &caller, &registry)?)
    };
    let validation = store.validate_graph_against(&registry)?;
    Ok((backfill, validation))
}

/// Installs builtin Store coordination plugins into `ctx` for `imp inspect graph` contract merging.
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
pub(crate) fn install_builtin_store_contract_plugins(ctx: &mut impromptu_core::Context) {
    #[cfg(feature = "pkg-tasks")]
    let _ = ctx.install(&impromptu_tasks::TaskDag::default());
    #[cfg(not(feature = "pkg-tasks"))]
    let _ = ctx;
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
struct PoolCommandLeaseBackend {
    pool: crate::agent_cli::AgentStorePool,
    store_id: String,
    bound: crate::agent_cli::BoundStore,
    _store_binding: impromptu_store::CommandStoreBindingGuard,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
impl PoolCommandLeaseBackend {
    fn to_lease_info(resp: impromptu_store_http::LeaseResponse) -> impromptu_agents::CommandLeaseInfo {
        impromptu_agents::CommandLeaseInfo {
            holder_principal: resp.lease.holder_principal,
            holder_boot_id: resp.lease.holder_boot_id,
            fencing_token: resp.lease.fencing_token,
            acquired_at_ms: resp.lease.acquired_at_ms,
            expires_at_ms: resp.lease.expires_at_ms,
            ttl_ms: resp.lease.ttl_ms,
            completed_at_ms: resp.lease.completed_at_ms,
        }
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
impl impromptu_agents::CommandLeaseBackend for PoolCommandLeaseBackend {
    fn backend(&self) -> &Arc<dyn impromptu_store::StoreBackend> {
        self.bound.store().backend()
    }

    fn caller_principal(&self) -> &str {
        self.bound.caller_principal()
    }

    fn is_read_only(&self) -> bool {
        self.bound.is_read_only()
    }

    fn acquire_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        ttl_ms: i64,
    ) -> impromptu_core::RefFut<'a, Result<impromptu_agents::CommandLeaseOutcome, String>> {
        Box::pin(async move {
            let req = impromptu_store_http::LeaseAcquireRequest {
                namespace: impromptu_agents::AGENT_COMMAND_LEASE_NAMESPACE.to_string(),
                key: cmd_key.to_string(),
                holder_boot_id: boot_id.to_string(),
                ttl_ms: Some(ttl_ms),
            };
            match self.pool.acquire_lease_with_retry(&self.store_id, &req).await {
                Ok(resp) => Ok(impromptu_agents::CommandLeaseOutcome::Acquired(
                    Self::to_lease_info(resp),
                )),
                Err(impromptu_store_http::HttpStoreError::PreconditionFailed(msg)) => {
                    Ok(impromptu_agents::CommandLeaseOutcome::Contended(msg))
                }
                Err(err) => Err(format!("acquire command lease failed: {err}")),
            }
        })
    }

    fn renew_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        fencing_token: u64,
        ttl_ms: i64,
    ) -> impromptu_core::RefFut<'a, Result<impromptu_agents::CommandLeaseOutcome, String>> {
        Box::pin(async move {
            let req = impromptu_store_http::LeaseRenewRequest {
                namespace: impromptu_agents::AGENT_COMMAND_LEASE_NAMESPACE.to_string(),
                key: cmd_key.to_string(),
                holder_boot_id: boot_id.to_string(),
                fencing_token,
                ttl_ms: Some(ttl_ms),
            };
            match self.pool.renew_lease_with_retry(&self.store_id, &req).await {
                Ok(resp) => Ok(impromptu_agents::CommandLeaseOutcome::Acquired(
                    Self::to_lease_info(resp),
                )),
                Err(
                    impromptu_store_http::HttpStoreError::NotFound(msg)
                    | impromptu_store_http::HttpStoreError::PreconditionFailed(msg),
                ) => Ok(impromptu_agents::CommandLeaseOutcome::Contended(msg)),
                Err(err) => Err(format!("renew command lease failed: {err}")),
            }
        })
    }

    fn release_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        fencing_token: u64,
        complete: bool,
    ) -> impromptu_core::RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            let req = impromptu_store_http::LeaseReleaseRequest {
                namespace: impromptu_agents::AGENT_COMMAND_LEASE_NAMESPACE.to_string(),
                key: cmd_key.to_string(),
                holder_boot_id: boot_id.to_string(),
                fencing_token,
                complete,
            };
            let _ = self.pool.release_lease_with_retry(&self.store_id, &req).await;
            Ok(())
        })
    }

    fn commit_with_retry<'a>(
        &'a self,
        preconditions: &'a [impromptu_store::Precondition],
        ops: &'a [impromptu_store::CommitOp],
        meta: &'a impromptu_store::CommitMeta,
    ) -> impromptu_core::RefFut<'a, Result<impromptu_store::CommitResult, impromptu_store::CommitError>> {
        Box::pin(async move {
            self.pool
                .commit_with_retry(&self.store_id, preconditions, ops, meta)
                .await
        })
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
enum AfterCommitWork {
    Event {
        store_id: String,
        event: Box<impromptu_store::StoreEvent>,
    },
    Tick,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
fn emit_command_outcome(
    fmt: crate::cli::OutputFormat,
    agent_name: &str,
    store_id: &str,
    outcome: &impromptu_store::CommandProcessOutcome,
) {
    match outcome {
        impromptu_store::CommandProcessOutcome::Executed {
            command_id,
            op,
            fencing_token,
            deduped,
        } => {
            let v = serde_json::json!({
                "event": "agent_command",
                "store": store_id,
                "command_id": command_id,
                "op": op,
                "status": "succeeded",
                "fencing_token": fencing_token,
                "deduped": deduped,
            });
            let text = format!(
                "[agent:{agent_name}] store={store_id} cmd={command_id} op={op} status=succeeded fence={fencing_token} deduped={deduped}"
            );
            crate::agent_cli::emit_agent_line(fmt, &v, &text);
        }
        impromptu_store::CommandProcessOutcome::Failed {
            command_id,
            code,
            fencing_token,
        } => {
            let v = serde_json::json!({
                "event": "agent_command",
                "store": store_id,
                "command_id": command_id,
                "status": "failed",
                "code": code,
                "fencing_token": fencing_token,
            });
            let text = format!(
                "[agent:{agent_name}] store={store_id} cmd={command_id} status=failed code={code} fence={fencing_token}"
            );
            crate::agent_cli::emit_agent_line(fmt, &v, &text);
        }
        impromptu_store::CommandProcessOutcome::Expired {
            command_id,
            fencing_token,
        } => {
            let v = serde_json::json!({
                "event": "agent_command",
                "store": store_id,
                "command_id": command_id,
                "status": "expired",
                "fencing_token": fencing_token,
            });
            let text = format!(
                "[agent:{agent_name}] store={store_id} cmd={command_id} status=expired fence={fencing_token}"
            );
            crate::agent_cli::emit_agent_line(fmt, &v, &text);
        }
        impromptu_store::CommandProcessOutcome::Contended { .. }
        | impromptu_store::CommandProcessOutcome::Skipped { .. } => {}
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
struct RunnerRuntime {
    executors: std::collections::BTreeMap<String, Arc<impromptu_store::CommandExecutor>>,
    in_flight: Arc<std::sync::Mutex<std::collections::BTreeSet<(String, String)>>>,
    sem: Arc<tokio::sync::Semaphore>,
    tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    shutdown: tokio_util::sync::CancellationToken,
    agent_name: String,
    after_tx: tokio::sync::mpsc::Sender<AfterCommitWork>,
    after_task: tokio::task::JoinHandle<()>,
    standing: Option<impromptu_agents::StandingSupervisor>,
    runtime_host: Option<Arc<BuiltinAgentRuntimeHost>>,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
struct BuiltinsAgentCommandRunner {
    fmt: crate::cli::OutputFormat,
    config_path: Option<PathBuf>,
    explicit_commands: Option<Arc<dyn impromptu_agents::CommandHandlerRegistry>>,
    after_commit: Arc<impromptu_agents::AfterCommitRegistry>,
    state: std::sync::Mutex<Option<RunnerRuntime>>,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
impl BuiltinsAgentCommandRunner {
    fn new(
        fmt: crate::cli::OutputFormat,
        config_path: Option<PathBuf>,
        explicit_commands: Option<Arc<dyn impromptu_agents::CommandHandlerRegistry>>,
        after_commit: Arc<impromptu_agents::AfterCommitRegistry>,
    ) -> Self {
        Self {
            fmt,
            config_path,
            explicit_commands,
            after_commit,
            state: std::sync::Mutex::new(None),
        }
    }

    fn spawn_command(&self, store_id: &str, cmd_id: String) {
        let (exec, in_flight, sem, tasks, shutdown, agent_name) = {
            let guard = impromptu_core::lock_or_recover(&self.state);
            let Some(ref rt) = *guard else { return };
            let Some(exec) = rt.executors.get(store_id).cloned() else { return };
            {
                let mut inflight = impromptu_core::lock_or_recover(&rt.in_flight);
                if !inflight.insert((store_id.to_string(), cmd_id.clone())) {
                    return;
                }
            }
            (
                exec,
                Arc::clone(&rt.in_flight),
                Arc::clone(&rt.sem),
                Arc::clone(&rt.tasks),
                rt.shutdown.clone(),
                rt.agent_name.clone(),
            )
        };
        let fmt = self.fmt;
        let sid = store_id.to_string();
        let handle = tokio::spawn(async move {
            let _permit = match sem.acquire_owned().await {
                Ok(p) => p,
                Err(_) => {
                    impromptu_core::lock_or_recover(&in_flight).remove(&(sid, cmd_id));
                    return;
                }
            };
            if !shutdown.is_cancelled() {
                match exec.process_command(&cmd_id, &shutdown).await {
                    Ok(outcome) => emit_command_outcome(fmt, &agent_name, &sid, &outcome),
                    Err(err) => {
                        eprintln!("[imp agent] command '{cmd_id}' on '{sid}' error: {err}");
                    }
                }
            }
            impromptu_core::lock_or_recover(&in_flight).remove(&(sid, cmd_id));
        });
        let mut tguard = impromptu_core::lock_or_recover(&tasks);
        tguard.retain(|h| !h.is_finished());
        tguard.push(handle);
    }

    fn spawn_catch_up(self: &Arc<Self>, store_id: &str) {
        let (exec, tasks, shutdown) = {
            let guard = impromptu_core::lock_or_recover(&self.state);
            let Some(ref rt) = *guard else { return };
            let Some(exec) = rt.executors.get(store_id).cloned() else { return };
            (exec, Arc::clone(&rt.tasks), rt.shutdown.clone())
        };
        let this = Arc::clone(self);
        let sid = store_id.to_string();
        let handle = tokio::spawn(async move {
            if shutdown.is_cancelled() {
                return;
            }
            let res = tokio::task::spawn_blocking(move || exec.list_queued_command_ids()).await;
            match res {
                Ok(Ok(ids)) => {
                    for cmd_id in ids {
                        if shutdown.is_cancelled() {
                            break;
                        }
                        this.spawn_command(&sid, cmd_id);
                    }
                }
                Ok(Err(err)) => {
                    eprintln!("[imp agent] queued command catch-up on '{sid}' error: {err}");
                }
                Err(err) => {
                    eprintln!("[imp agent] queued command catch-up task panic on '{sid}': {err}");
                }
            }
        });
        let mut tguard = impromptu_core::lock_or_recover(&tasks);
        tguard.retain(|h| !h.is_finished());
        tguard.push(handle);
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
struct RunnerHandle(Arc<BuiltinsAgentCommandRunner>);

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
#[async_trait::async_trait]
impl crate::agent_cli::AgentCommandRunner for RunnerHandle {
    async fn start(
        &self,
        pool: &crate::agent_cli::AgentStorePool,
        boot_id: &str,
        shutdown: &tokio_util::sync::CancellationToken,
    ) {
        #[cfg(feature = "pkg-models")]
        let mut models_refresh_rt: Option<Arc<dyn impromptu_models::ModelsRefreshBackend>> = None;
        #[cfg(feature = "pkg-automations")]
        let mut cron_daemon_rt: Option<(Arc<impromptu_automations::CronRuntime>, bool)> = None;
        let (commands, services_rt, agents_rt): (
            Arc<dyn impromptu_agents::CommandHandlerRegistry>,
            Option<Arc<impromptu_services::PluginCommandRuntime>>,
            Option<StartedAgentsRuntime>,
        ) = match self.0.explicit_commands {
            Some(ref explicit) => (Arc::clone(explicit), None, None),
            None => {
                let store = Arc::new(pool.primary().store().clone());
                let caller = impromptu_store::Caller::new(pool.agent_principal());
                let cfg_path = resolve_config_path(self.0.config_path.as_deref());
                let sync_cfg_path = cfg_path.clone();
                let ws_roots = resolve_default_diff_workspace_roots(cfg_path.as_deref());
                let built = tokio::task::spawn_blocking(move || {
                    build_default_builtin_command_registry_with_services(
                        store, caller, cfg_path, ws_roots,
                    )
                })
                .await
                .map_err(|e| format!("command registry init panicked: {e}"))
                .and_then(|r| r);
                match built {
                    Ok(bundle) => {
                        #[cfg(feature = "pkg-models")]
                        {
                            models_refresh_rt = Some(bundle.models_refresh);
                        }
                        #[cfg(feature = "pkg-automations")]
                        {
                            cron_daemon_rt = Some((bundle.cron, bundle.cron_enabled));
                        }
                        (
                            Arc::new(bundle.registry),
                            Some(bundle.services),
                            Some(StartedAgentsRuntime {
                                coordinator: bundle.coordinator,
                                standing: bundle.standing,
                                cfg_path: sync_cfg_path,
                            }),
                        )
                    }
                    Err(err) => {
                        eprintln!(
                            "[imp agent] failed to initialize builtin command handlers: {err}"
                        );
                        let mut fallback =
                            impromptu_agents::DefaultCommandHandlerRegistry::new();
                        let _ = impromptu_agents::register_builtin_agent_command_handlers(
                            &mut fallback,
                        );
                        (Arc::new(fallback), None, None)
                    }
                }
            }
        };
        let mut executors = std::collections::BTreeMap::new();
        let mut lease_backends: std::collections::BTreeMap<
            String,
            Arc<dyn impromptu_agents::CommandLeaseBackend>,
        > = std::collections::BTreeMap::new();
        for bound in pool.stores() {
            let sid = bound.id().to_string();
            let store_binding = impromptu_store::bind_command_store(bound.store());
            let lease_backend: Arc<dyn impromptu_agents::CommandLeaseBackend> =
                Arc::new(PoolCommandLeaseBackend {
                    pool: pool.clone(),
                    store_id: sid.clone(),
                    bound: bound.clone(),
                    _store_binding: store_binding,
                });
            let cfg = impromptu_store::CommandExecutorConfig::new(
                sid.clone(),
                pool.agent_name(),
                bound.caller_principal(),
                pool.role().map(str::to_string),
                boot_id.to_string(),
            );
            let exec = Arc::new(impromptu_store::CommandExecutor::new(
                cfg,
                Arc::clone(&lease_backend),
                Arc::clone(&commands),
            ));
            lease_backends.insert(sid.clone(), lease_backend);
            if !bound.is_read_only() {
                executors.insert(sid, exec);
            }
        }
        let (after_tx, mut after_rx) = tokio::sync::mpsc::channel::<AfterCommitWork>(256);
        let after_stop = shutdown.clone();
        let after_reg = Arc::clone(&self.0.after_commit);
        let after_boot = boot_id.to_string();
        let after_task = tokio::spawn(async move {
            loop {
                let work = tokio::select! {
                    biased;
                    () = after_stop.cancelled() => break,
                    w = after_rx.recv() => match w {
                        Some(item) => item,
                        None => break,
                    }
                };
                match work {
                    AfterCommitWork::Event { store_id, event } => {
                        let Some(backend) = lease_backends.get(&store_id) else {
                            continue;
                        };
                        let ctx = impromptu_agents::AfterCommitContext {
                            store_id: store_id.clone(),
                            backend: Arc::clone(backend),
                            agent_principal: backend.caller_principal().to_string(),
                            boot_id: after_boot.clone(),
                            now_ms: backend.backend().now_ms(),
                        };
                        for (name, res) in after_reg.dispatch_event(&ctx, &event).await {
                            if let Err(err) = res {
                                eprintln!(
                                    "[imp agent] after-commit '{name}' on '{store_id}' error: {err}"
                                );
                            }
                        }
                    }
                    AfterCommitWork::Tick => {
                        for (store_id, backend) in &lease_backends {
                            if after_stop.is_cancelled() {
                                break;
                            }
                            let ctx = impromptu_agents::AfterCommitContext {
                                store_id: store_id.clone(),
                                backend: Arc::clone(backend),
                                agent_principal: backend.caller_principal().to_string(),
                                boot_id: after_boot.clone(),
                                now_ms: backend.backend().now_ms(),
                            };
                            for (name, res) in after_reg.dispatch_tick(&ctx).await {
                                if let Err(err) = res {
                                    eprintln!(
                                        "[imp agent] after-tick '{name}' on '{store_id}' error: {err}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        });
        let tasks = Arc::new(std::sync::Mutex::new(Vec::new()));
        if let Some(svc) = services_rt {
            let primary = pool.primary();
            let principal = primary.caller_principal().trim().to_string();
            if !primary.is_read_only()
                && principal == impromptu_services::secrets::HOST_SEAL_KEY_WRITER_PRINCIPAL
            {
                let sync_store = primary.store().clone();
                let sync_boot = boot_id.to_string();
                let sync_stop = shutdown.clone();
                let handle = tokio::spawn(async move {
                    let mut published_initial = false;
                    let mut tick = tokio::time::interval(HOST_SEAL_KEY_REFRESH_INTERVAL);
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    tick.tick().await;
                    loop {
                        if sync_stop.is_cancelled() {
                            break;
                        }
                        let t_svc = Arc::clone(&svc);
                        let t_store = sync_store.clone();
                        let t_principal = principal.clone();
                        let t_boot = sync_boot.clone();
                        let need_initial = !published_initial;
                        let ok = tokio::task::spawn_blocking(move || {
                            if need_initial {
                                publish_setup_state_best_effort(
                                    &t_svc,
                                    &t_store,
                                    &t_principal,
                                    &t_boot,
                                    "imp agent",
                                )
                            } else {
                                let caller = impromptu_store::Caller::new(&t_principal);
                                let backend = t_store.backend().as_ref();
                                if let Err(err) = t_svc.ensure_host_seal_key_published(
                                    backend,
                                    &caller,
                                    &t_boot,
                                    backend.now_ms(),
                                ) {
                                    eprintln!("[imp agent] failed to refresh host seal key: {err}");
                                    false
                                } else {
                                    true
                                }
                            }
                        })
                        .await
                        .unwrap_or(false);
                        if need_initial && ok {
                            published_initial = true;
                        }
                        tokio::select! {
                            biased;
                            () = sync_stop.cancelled() => break,
                            _ = tick.tick() => {}
                        }
                    }
                });
                impromptu_core::lock_or_recover(&tasks).push(handle);
                #[cfg(feature = "pkg-models")]
                if let Some(refresh_backend) = models_refresh_rt {
                    let quota_handle = spawn_provider_quota_sync_loop(QuotaSyncLoopSpec {
                        backend: refresh_backend,
                        store_id: primary.id().to_string(),
                        store: primary.store().clone(),
                        agent_name: pool.agent_name().to_string(),
                        principal: primary.caller_principal().trim().to_string(),
                        boot_id: boot_id.to_string(),
                        yield_to_external_lead: false,
                        shutdown: shutdown.clone(),
                    });
                    impromptu_core::lock_or_recover(&tasks).push(quota_handle);
                }
                #[cfg(feature = "pkg-automations")]
                if let Some((cron_rt, true)) = cron_daemon_rt {
                    let cron_store = primary.store().as_hooked_backend();
                    let cron_stop = shutdown.clone();
                    let cron_handle = tokio::spawn(async move {
                        let rt_attach = Arc::clone(&cron_rt);
                        let attached = tokio::task::spawn_blocking(move || {
                            rt_attach.attach_store_without_seed(cron_store)
                        })
                        .await
                        .map_err(|e| format!("cron store attach panicked: {e}"))
                        .and_then(|r| r);
                        if let Err(err) = attached {
                            eprintln!("[imp agent] failed to attach automation store: {err}");
                            return;
                        }
                        if !cron_stop.is_cancelled() {
                            cron_rt.run_automation_daemon(cron_stop).await;
                        }
                    });
                    impromptu_core::lock_or_recover(&tasks).push(cron_handle);
                }
                if let Some(update_handle) = crate::host_commands::spawn_oss_update_check_loop(
                    primary.store().clone(),
                    primary.caller_principal().trim().to_string(),
                    resolve_config_path(self.0.config_path.as_deref()),
                    shutdown.clone(),
                ) {
                    impromptu_core::lock_or_recover(&tasks).push(update_handle);
                }
            }
        }
        let (standing, runtime_host) = match agents_rt {
            Some(StartedAgentsRuntime { coordinator: coord, standing: sup, cfg_path: sync_cfg }) => {
                let host = Arc::new(BuiltinAgentRuntimeHost::new());
                let host_c = Arc::clone(&host);
                let agent_id = pool.agent_name().to_string();
                let sync_stop = shutdown.clone();
                let handle = tokio::spawn(async move {
                    if sync_stop.is_cancelled() {
                        return;
                    }
                    let mut last_stamp = sync_cfg.as_deref().and_then(cfg_file_stamp);
                    sync_enabled_agent_runtimes(
                        &host_c,
                        &coord,
                        sync_cfg.as_deref(),
                        &agent_id,
                        &sync_stop,
                    )
                    .await;
                    if let Some(wp) = sync_cfg {
                        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        loop {
                            tokio::select! {
                                biased;
                                () = sync_stop.cancelled() => break,
                                _ = tick.tick() => {
                                    reload_coordinator_permission_policy(
                                        &wp,
                                        &mut last_stamp,
                                        &coord,
                                        "imp agent",
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                });
                impromptu_core::lock_or_recover(&tasks).push(handle);
                (Some(sup), Some(host))
            }
            None => (None, None),
        };
        {
            let mut guard = impromptu_core::lock_or_recover(&self.0.state);
            *guard = Some(RunnerRuntime {
                executors,
                in_flight: Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new())),
                sem: Arc::new(tokio::sync::Semaphore::new(8)),
                tasks,
                shutdown: shutdown.clone(),
                agent_name: pool.agent_name().to_string(),
                after_tx,
                after_task,
                standing,
                runtime_host,
            });
        }
        for store_id in pool.store_ids() {
            self.0.spawn_catch_up(store_id);
        }
    }

    fn on_hello(&self, store_id: &str) {
        self.0.spawn_catch_up(store_id);
    }

    fn on_resync(&self, store_id: &str) {
        self.0.spawn_catch_up(store_id);
    }

    fn on_event(&self, store_id: &str, event: impromptu_store::StoreEvent) {
        if let Some(cmd_id) = impromptu_agents::extract_candidate_command_id(&event) {
            self.0.spawn_command(store_id, cmd_id);
        }
        let guard = impromptu_core::lock_or_recover(&self.0.state);
        if let Some(ref rt) = *guard {
            let _ = rt.after_tx.try_send(AfterCommitWork::Event {
                store_id: store_id.to_string(),
                event: Box::new(event),
            });
        }
    }

    fn on_tick(&self) {
        let guard = impromptu_core::lock_or_recover(&self.0.state);
        if let Some(ref rt) = *guard {
            let _ = rt.after_tx.try_send(AfterCommitWork::Tick);
        }
    }

    async fn shutdown(&self) {
        let taken = {
            let mut guard = impromptu_core::lock_or_recover(&self.0.state);
            guard.take()
        };
        if let Some(rt) = taken {
            drop(rt.after_tx);
            let _ = rt.after_task.await;
            let handles = {
                let mut tguard = impromptu_core::lock_or_recover(&rt.tasks);
                std::mem::take(&mut *tguard)
            };
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async move {
                for h in handles {
                    let _ = h.await;
                }
            })
            .await;
            if let Some(standing) = rt.standing {
                standing.shutdown().await;
            }
            if let Some(host) = rt.runtime_host {
                host.shutdown().await;
            }
        }
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
struct BuiltinHostCommandHandler {
    op: &'static str,
    config_path: Option<PathBuf>,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
impl impromptu_agents::CommandHandler for BuiltinHostCommandHandler {
    fn op(&self) -> &str {
        self.op
    }

    fn min_door(&self) -> impromptu_turn::DoorClass {
        crate::host_commands::host_command_min_door(self.op)
    }

    fn timeout(&self) -> std::time::Duration {
        crate::host_commands::host_command_timeout(self.op)
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a impromptu_agents::CommandContext,
        params: serde_json::Value,
    ) -> impromptu_core::RefFut<'a, impromptu_agents::AgentCommandResult> {
        Box::pin(async move {
            let hctx = crate::host_commands::HostCommandCtx {
                store_id: ctx.store_id.clone(),
                store: impromptu_store::store_for_command_backend(&ctx.store),
                agent_name: ctx.agent_name.clone(),
                agent_principal: ctx.agent_principal.clone(),
                role: ctx.role.clone(),
                boot_id: ctx.boot_id.clone(),
                command_id: ctx.command_id.clone(),
                door: ctx.door,
                now_ms: ctx.now_ms,
                config_path: self.config_path.clone(),
            };
            crate::host_commands::execute_host_command(self.op, &hctx, params)
                .await
                .map_err(|e| {
                    let code = match e.kind {
                        crate::host_commands::HostCommandErrKind::InvalidCommand => {
                            impromptu_agents::E_INVALID_COMMAND
                        }
                        crate::host_commands::HostCommandErrKind::HandlerFailed => {
                            impromptu_agents::E_HANDLER_FAILED
                        }
                        crate::host_commands::HostCommandErrKind::ApprovalRequired => {
                            impromptu_agents::E_APPROVAL_REQUIRED
                        }
                    };
                    let err = impromptu_agents::AgentCommandError::new(code, e.message);
                    match e.details {
                        Some(details) => err.with_details(details),
                        None => err,
                    }
                })
        })
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
const ENV_DIFF_WORKSPACE_ROOTS: &str = "IMP_DIFF_WORKSPACE_ROOTS";
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
const ENV_WORKSPACE_ROOT: &str = "IMP_WORKSPACE_ROOT";

/// Resolves non-empty explicit workspace roots for `diff.*` `agent_command` handlers.
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub(crate) fn resolve_default_diff_workspace_roots(cfg_path: Option<&Path>) -> Vec<PathBuf> {
    fn push_unique(roots: &mut Vec<PathBuf>, p: PathBuf) {
        let canon = std::fs::canonicalize(&p).unwrap_or(p);
        if !roots.contains(&canon) {
            roots.push(canon);
        }
    }

    let mut roots = Vec::new();
    for key in [ENV_DIFF_WORKSPACE_ROOTS, ENV_WORKSPACE_ROOT] {
        if let Ok(raw) = std::env::var(key) {
            for p in std::env::split_paths(&raw) {
                if !p.as_os_str().is_empty() {
                    push_unique(&mut roots, p);
                }
            }
        }
    }
    if let Some(cfg) = cfg_path {
        if let Ok(root_json) = impromptu_core::config::load_config_json(cfg) {
            if let Ok(entry) = impromptu_core::plugin::resolve_named_plugin_group(
                root_json.as_object(),
                "agent",
                "diff",
                true,
                None,
                None,
            ) {
                if let Some(repo_root) = entry.config.get("repo_root").and_then(|v| v.as_str()) {
                    let p = PathBuf::from(repo_root.trim());
                    if p.is_dir() {
                        push_unique(&mut roots, p);
                    }
                }
            }
        }
        #[cfg(feature = "pkg-workspace")]
        if let Ok(ws_cfg) =
            impromptu_core::config::try_load_config_section::<impromptu_workspace::WorkspaceConfig>(
                cfg,
                "plugins.workspace",
            )
        {
            if ws_cfg.root_dir.is_dir() {
                push_unique(&mut roots, ws_cfg.root_dir);
            }
        }
    }
    if roots.is_empty() {
        if let Ok(cwd) = std::env::current_dir() {
            push_unique(&mut roots, cwd);
        }
    }
    if roots.is_empty() {
        let fallback = impromptu_core::config::state_dir();
        let _ = std::fs::create_dir_all(&fallback);
        push_unique(&mut roots, fallback);
    }
    roots
}

/// Builds the full builtin [`impromptu_agents::DefaultCommandHandlerRegistry`] wiring all
/// `W3b` (`agent.ping`, `session.*`, `models.*`), `W3c` (`flywheel.*`), `W3d` (`computer.*`,
/// `diff.*`), `W3e` (`tasks.*`, `plugin.*`, `skills.*`), `W3f` (`attachments.*`, `inspect.*`,
/// `upgrade.*`), and `automation.run_now` `agent_command` handlers.
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub fn build_default_builtin_command_registry(
    store: Arc<impromptu_store::Store>,
    caller: impromptu_store::Caller,
    cfg_path: Option<PathBuf>,
    allowed_workspace_roots: Vec<PathBuf>,
) -> Result<impromptu_agents::DefaultCommandHandlerRegistry, String> {
    build_default_builtin_command_registry_with_services(
        store,
        caller,
        cfg_path,
        allowed_workspace_roots,
    )
    .map(|bundle| bundle.registry)
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
struct StartedAgentsRuntime {
    coordinator: Arc<impromptu_agents::AgentCoordinator>,
    standing: impromptu_agents::StandingSupervisor,
    cfg_path: Option<PathBuf>,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
struct BuiltinCommandBundle {
    registry: impromptu_agents::DefaultCommandHandlerRegistry,
    services: Arc<impromptu_services::PluginCommandRuntime>,
    coordinator: Arc<impromptu_agents::AgentCoordinator>,
    standing: impromptu_agents::StandingSupervisor,
    #[cfg(feature = "pkg-models")]
    models_refresh: Arc<dyn impromptu_models::ModelsRefreshBackend>,
    #[cfg(feature = "pkg-automations")]
    cron: Arc<impromptu_automations::CronRuntime>,
    #[cfg(feature = "pkg-automations")]
    cron_enabled: bool,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
fn build_default_builtin_command_registry_with_services(
    store: Arc<impromptu_store::Store>,
    caller: impromptu_store::Caller,
    cfg_path: Option<PathBuf>,
    allowed_workspace_roots: Vec<PathBuf>,
) -> Result<BuiltinCommandBundle, String> {
    use impromptu_agents::CommandHandlerRegistry;
    if allowed_workspace_roots.is_empty() {
        return Err(
            "build_default_builtin_command_registry requires non-empty allowed_workspace_roots"
                .to_string(),
        );
    }
    // `imp agent` enters via `try_run_subsystem_cli_from_env` before `main()` registers OSS
    // built-ins; ensure embedded package manifests (including opt-in `[setup]` providers) are
    // registered so `setup.*` and `plugin.*` commands discover them.
    register_oss_builtins();
    let mut reg = impromptu_agents::DefaultCommandHandlerRegistry::new();
    #[cfg(feature = "pkg-automations")]
    let (cron_rt, cron_enabled) = {
        let enabled = is_cron_enabled_for_config(cfg_path.as_deref())?;
        let rt = Arc::new(build_builtin_cron_runtime_for_store(
            cfg_path.as_deref(),
            None,
            (*store).clone(),
            caller.clone(),
        )?);
        impromptu_automations::register_automation_command_handlers(&mut reg, Arc::clone(&rt))?;
        (rt, enabled)
    };
    let coordinator =
        Arc::new(impromptu_agents::AgentCoordinator::new(Arc::clone(&store), caller)?);
    coordinator.set_waiting_handler(Arc::new(SwarmMcpWaitingHandler(store)));
    let standing = impromptu_agents::StandingSupervisor::new(
        Arc::clone(&coordinator),
        impromptu_agents::StandingSupervisorConfig {
            default_cwd: allowed_workspace_roots.first().cloned(),
            config_dir: config_parent_dir(cfg_path.as_deref()),
            ..Default::default()
        },
    );
    impromptu_agents::register_agents_command_handlers(
        &mut reg,
        Arc::clone(&coordinator),
        Some(standing.clone()),
    )?;

    #[cfg(feature = "pkg-computer")]
    {
        let computer_state_dir = impromptu_core::config::state_dir().join("computer");
        let computer_mgr = impromptu_computer::session::SessionManager::new(
            impromptu_computer::ComputerConfig::default(),
            Some(computer_state_dir),
            impromptu_computer::policy::PolicyHandle::default(),
        );
        impromptu_computer::register_computer_command_handlers(
            &mut reg,
            Arc::new(impromptu_computer::ComputerCommandRuntime::new(
                computer_mgr,
                Arc::new(impromptu_store::StoreOneWayApprovalVerifier),
            )),
        )?;
    }

    #[cfg(feature = "pkg-diff")]
    {
        // Diff reads the first configured root that is inside a Git checkout.
        let repo = allowed_workspace_roots
            .iter()
            .find(|r| r.ancestors().any(|a| a.join(".git").exists()))
            .or_else(|| allowed_workspace_roots.first())
            .cloned();
        let git = impromptu_git::Git::from_config_path(cfg_path.as_deref())?;
        git.set_default_cwd(repo.clone());
        let diff_cfg = impromptu_diff::types::DiffConfig {
            repo_root: repo.map(|p| p.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let diff_rt = Arc::new(
            impromptu_diff::DiffCommandRuntime::new(diff_cfg)
                .with_allowed_workspace_roots(allowed_workspace_roots)
                .with_provider_funcs(git.funcs()),
        );
        impromptu_diff::register_diff_command_handlers(&mut reg, diff_rt)?;
    }

    #[cfg(feature = "pkg-flywheel")]
    {
        let flywheel_rt = load_builtin_flywheel_runtime(cfg_path.as_deref())?;
        impromptu_flywheel::register_flywheel_command_handlers(&mut reg, flywheel_rt)?;
    }

    #[cfg(feature = "pkg-swarm")]
    impromptu_swarm::register_swarm_command_handlers(&mut reg, cfg_path.clone())?;
    #[cfg(feature = "pkg-tasks")]
    impromptu_tasks::register_tasks_command_handlers(&mut reg)?;
    #[cfg(feature = "pkg-cos")]
    impromptu_cos::register_cos_command_handlers_with_wait_tag_filter(
        &mut reg,
        impromptu_swarm::is_waiting_tag,
    )?;
    #[cfg(feature = "pkg-knowledge")]
    impromptu_knowledge::register_knowledge_command_handlers(&mut reg)?;

    let services_cfg_path = cfg_path
        .clone()
        .or_else(|| Some(impromptu_core::config::default_config_path()));
    let services_rt = Arc::new(
        impromptu_services::PluginCommandRuntime::default().with_config_path(services_cfg_path),
    );
    impromptu_services::register_services_command_handlers(&mut reg, Arc::clone(&services_rt))?;
    #[cfg(feature = "pkg-models")]
    let models_refresh = build_builtin_models_refresh_backend(Arc::clone(&services_rt));
    #[cfg(feature = "pkg-models")]
    impromptu_models::register_models_command_handlers(&mut reg, Some(Arc::clone(&models_refresh)))?;

    #[cfg(feature = "pkg-skills")]
    {
        let skills_rt = Arc::new(
            impromptu_skills::SkillsCommandRuntime::default().with_config_path(cfg_path.clone()),
        );
        impromptu_skills::register_skills_command_handlers(&mut reg, skills_rt)?;
    }

    for &op in crate::host_commands::HOST_COMMAND_OPS {
        reg.register(Arc::new(BuiltinHostCommandHandler {
            op,
            config_path: cfg_path.clone(),
        }))?;
    }
    Ok(BuiltinCommandBundle {
        registry: reg,
        services: services_rt,
        coordinator,
        standing,
        #[cfg(feature = "pkg-models")]
        models_refresh,
        #[cfg(feature = "pkg-automations")]
        cron: cron_rt,
        #[cfg(feature = "pkg-automations")]
        cron_enabled,
    })
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn", feature = "pkg-flywheel"))]
fn load_builtin_flywheel_runtime(
    cfg_path: Option<&std::path::Path>,
) -> Result<Arc<impromptu_flywheel::FlywheelCommandRuntime>, String> {
    let flywheel_cfg = match cfg_path.filter(|p| p.is_file()) {
        Some(p) => impromptu_flywheel::FlywheelConfig::from_config_path_with_stack(p, None)?,
        None => impromptu_flywheel::FlywheelConfig { enabled: false, ..Default::default() },
    };
    Ok(Arc::new(impromptu_flywheel::FlywheelCommandRuntime::new(flywheel_cfg)))
}

#[cfg(feature = "pkg-automations")]
mod automation_host {
    use super::resolve_config_path;
    use impromptu_core::config::load_config_json;
    use impromptu_core::plugin::{
        inproc::registered_builtin_plugins, is_spec_enabled_in_config,
        plugin_spec_from_manifest_toml, PluginPolicyConfig,
    };
    use impromptu_core::redact::redact_secrets;
    use impromptu_core::tool::{ContextToolExt as _, DoorClass, FuncToolExt as _};
    use impromptu_core::Context;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, OnceLock, RwLock};

    const AUTOMATIONS_PLUGIN_TOML: &str = include_str!("../../packages/automations/plugin.toml");

    type HostCtxSlot = RwLock<Vec<(u64, Arc<Context>)>>;

    fn host_ctx_slot() -> &'static HostCtxSlot {
        static SLOT: OnceLock<HostCtxSlot> = OnceLock::new();
        SLOT.get_or_init(|| RwLock::new(Vec::new()))
    }

    /// RAII guard removing its live automation host [`Context`] entry when the owning run exits,
    /// restoring any still-active outer binding.
    pub struct AutomationHostContextGuard {
        token: u64,
    }

    impl Drop for AutomationHostContextGuard {
        fn drop(&mut self) {
            let mut guard = host_ctx_slot().write().unwrap_or_else(|e| e.into_inner());
            guard.retain(|(tok, _)| *tok != self.token);
        }
    }

    /// Pushes the active `Agent::run` [`Context`] snapshot onto the in-process `automations`
    /// `Callable` dispatch stack (removed automatically when the returned guard drops).
    pub fn bind_automation_host_context(ctx: &Context) -> AutomationHostContextGuard {
        static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        host_ctx_slot()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((token, Arc::new(ctx.clone())));
        AutomationHostContextGuard { token }
    }

    #[cfg(feature = "pkg-codemode")]
    fn current_host_context() -> Option<Arc<Context>> {
        host_ctx_slot()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .map(|(_, ctx)| Arc::clone(ctx))
    }

    fn load_config_root(
        cfg_existing: Option<&Path>,
    ) -> Result<Option<serde_json::Map<String, serde_json::Value>>, String> {
        let Some(cp) = cfg_existing else {
            return Ok(None);
        };
        let val = load_config_json(cp).map_err(|e| redact_secrets(&e))?;
        let root = val.as_object().cloned().ok_or_else(|| {
            format!("plugin config {} must contain a top-level table", cp.display())
        })?;
        Ok(Some(root))
    }

    /// Returns whether the `automations` builtin plugin is enabled in `cfg_path` (default `true`).
    /// Honors both `[plugins.automations]` and legacy `[plugins.cron]` (via `[[groups]] name = "cron"`).
    pub fn is_cron_enabled_for_config(cfg_path: Option<&Path>) -> Result<bool, String> {
        let root = load_config_root(cfg_path.filter(|p| p.is_file()))?;
        let policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
        let spec = plugin_spec_from_manifest_toml(
            "automations",
            AUTOMATIONS_PLUGIN_TOML,
            PathBuf::new(),
            &policy,
        )
        .map_err(|e| redact_secrets(&e))?;
        Ok(is_spec_enabled_in_config(&spec, root.as_ref(), None, None))
    }

    fn is_allowed_ceiling_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= impromptu_automations::automation::MAX_TOOL_NAME_LEN
            && name != "*"
            // Never expose OOP codemode entrypoints inside automation callables (non-reentrancy).
            && !matches!(name, "tool_search" | "tool_execute")
            && !name.chars().any(|c| c.is_whitespace() || c.is_control())
    }

    #[cfg(feature = "pkg-services")]
    fn load_tool_policy(
        cfg_existing: Option<&Path>,
        role: Option<&str>,
    ) -> Result<impromptu_services::ToolPolicy, String> {
        let role_policy = impromptu_services::load_role_tool_policy_from_path(cfg_existing, role)?;
        impromptu_services::ToolPolicy::from_role_and_env(role, role_policy.as_ref(), false)
            .apply_config_path(cfg_existing)
    }

    #[cfg(feature = "pkg-codemode")]
    fn load_codemode_cfg(
        cfg_existing: Option<&Path>,
    ) -> Result<(bool, impromptu_codemode::CodeModeConfig), String> {
        impromptu_codemode::resolve_codemode_config(
            cfg_existing,
            &serde_json::Value::Null,
            &BTreeMap::new(),
        )
    }

    fn resolve_ceiling_inner(
        cfg_existing: Option<&Path>,
        role: Option<&str>,
        explicit_ctx: Option<&Context>,
        program_enabled: bool,
    ) -> Result<BTreeSet<String>, String> {
        let mut candidates: BTreeMap<String, DoorClass> = BTreeMap::new();
        if let Some(ctx) = explicit_ctx {
            let auth = ctx.authorized_tool_names();
            for f in &ctx.funcs {
                if f.is_tool()
                    && auth.as_ref().is_none_or(|names| names.iter().any(|n| n == &f.name))
                {
                    candidates.insert(f.name.clone(), f.door());
                }
            }
        } else {
            let root = load_config_root(cfg_existing)?;
            #[cfg(feature = "pkg-store")]
            {
                let mut scratch = Context::default();
                let router = impromptu_store::StoreRouter::new(
                    impromptu_store::Store::noop(),
                    impromptu_store::Caller::default(),
                );
                router.clone().register(&mut scratch);
                #[cfg(feature = "pkg-swarm")]
                impromptu_swarm::register_agent_tools(&mut scratch, &router);
                for f in &scratch.funcs {
                    if f.is_tool() {
                        candidates.insert(f.name.clone(), f.door());
                    }
                }
            }
            let manifest_policy =
                PluginPolicyConfig { grant_manifest: true, ..Default::default() };
            for entry in registered_builtin_plugins() {
                let Some(raw) = entry.manifest_toml else {
                    continue;
                };
                let spec = plugin_spec_from_manifest_toml(
                    &entry.name,
                    raw,
                    PathBuf::new(),
                    &manifest_policy,
                )
                .map_err(|e| redact_secrets(&e))?;
                if !is_spec_enabled_in_config(&spec, root.as_ref(), None, None) {
                    continue;
                }
                for decl in &spec.tools {
                    let door = DoorClass::from_slug(decl.effective_door_slug())
                        .unwrap_or(DoorClass::OneWay);
                    candidates.insert(decl.name.clone(), door);
                }
            }
        }
        #[cfg(feature = "pkg-codemode")]
        {
            candidates.insert(
                impromptu_codemode::TOOL_AGENT_INVOKE.to_string(),
                DoorClass::TwoWay,
            );
            if program_enabled {
                candidates.insert(
                    impromptu_codemode::DEFAULT_PROGRAM_TOOL_NAME.to_string(),
                    DoorClass::TwoWay,
                );
            }
        }
        #[cfg(not(feature = "pkg-codemode"))]
        let _ = program_enabled;

        #[cfg(feature = "pkg-services")]
        let policy = load_tool_policy(cfg_existing, role)?;
        #[cfg(not(feature = "pkg-services"))]
        let _ = role;

        let mut ceiling = BTreeSet::new();
        for (name, door) in candidates {
            if !is_allowed_ceiling_name(&name) {
                continue;
            }
            #[cfg(feature = "pkg-services")]
            if policy.enabled && !impromptu_services::check_tool_policy(&policy, &name, door).0 {
                continue;
            }
            #[cfg(not(feature = "pkg-services"))]
            let _ = door;
            ceiling.insert(name);
        }
        Ok(ceiling)
    }

    /// Computes the host-authoritative automation tool ceiling from `explicit_ctx` (when supplied)
    /// or from enabled registered builtin/Store tools and the operator's `ToolPolicy`.
    pub fn resolve_automation_tool_ceiling(
        cfg_path: Option<&Path>,
        role: Option<&str>,
        explicit_ctx: Option<&Context>,
    ) -> Result<BTreeSet<String>, String> {
        let cfg_existing = cfg_path.filter(|p| p.is_file());
        #[cfg(feature = "pkg-codemode")]
        let program_enabled = load_codemode_cfg(cfg_existing)?.0;
        #[cfg(not(feature = "pkg-codemode"))]
        let program_enabled = false;
        resolve_ceiling_inner(cfg_existing, role, explicit_ctx, program_enabled)
    }

    #[cfg(all(feature = "pkg-codemode", feature = "pkg-store"))]
    fn build_store_fallback_context(
        store: impromptu_store::Store,
        caller: impromptu_store::Caller,
        cfg_existing: Option<&Path>,
        role: Option<&str>,
    ) -> Result<Arc<Context>, String> {
        let mut ctx = Context::default();
        let router = impromptu_store::StoreRouter::new(store, caller);
        router.clone().register(&mut ctx);
        #[cfg(feature = "pkg-swarm")]
        impromptu_swarm::register_agent_tools(&mut ctx, &router);
        #[cfg(feature = "pkg-services")]
        {
            let policy = load_tool_policy(cfg_existing, role)?;
            ctx.install(&policy)?;
        }
        #[cfg(not(feature = "pkg-services"))]
        let _ = (cfg_existing, role);
        Ok(Arc::new(ctx))
    }

    #[cfg(feature = "pkg-codemode")]
    mod bridge {
        use super::super::split_serde_map;
        use super::current_host_context;
        use impromptu_codemode::{
            AgentInvokeOutput, AgentInvokeRequest, AgentInvoker, BoxFuture, CallContext, CallError,
            CallErrorCode, CallResult, Callable, CallableExecutor, CodeModeConfig, CodeModeError,
            ErrorCode, HostToolClient, RunBudgetLedger, ToolDescriptor,
        };
        use impromptu_core::protocol::ScopeBudget;
        use impromptu_core::{Context, RefFut};
        use impromptu_automations::automation::{
            self as cron_auto, CallableDispatchRequest, CallableDispatcher,
        };
        use std::sync::Arc;
        use tokio_util::sync::CancellationToken;

        #[cfg(feature = "pkg-turn")]
        const PARENT_ONLY_LIFECYCLE_FUNCS: &[&str] = &[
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
            "imp.run.heartbeat_stop",
            "swarm.pause_checkpoint.write",
        ];

        fn tighten_budget(a: &ScopeBudget, b: &ScopeBudget) -> ScopeBudget {
            ScopeBudget {
                tokens: a.tokens.min(b.tokens),
                cost_micros: a.cost_micros.min(b.cost_micros),
                steps: a.steps.min(b.steps),
                agents: a.agents.min(b.agents),
                global_repairs: a.global_repairs.min(b.global_repairs),
                deadline_ms: a.deadline_ms.min(b.deadline_ms),
                max_depth: a.max_depth.min(b.max_depth),
            }
        }

        fn budget_delta_cron(before: &ScopeBudget, after: &ScopeBudget) -> cron_auto::BudgetUsage {
            cron_auto::BudgetUsage {
                tokens: before.tokens.saturating_sub(after.tokens).max(0),
                cost_micros: before.cost_micros.saturating_sub(after.cost_micros).max(0),
                steps: before.steps.saturating_sub(after.steps).max(0),
                agents: before.agents.saturating_sub(after.agents).max(0),
                repairs: before.global_repairs.saturating_sub(after.global_repairs).max(0),
            }
        }

        fn map_cm_error(err: CallError) -> cron_auto::CallError {
            let fallback = err.to_string();
            split_serde_map(&err).unwrap_or_else(|_| {
                cron_auto::CallError::new(cron_auto::CallErrorCode::ExecutionFailed, fallback)
            })
        }

        #[cfg(feature = "pkg-turn")]
        fn fork_scoped_context(
            base: &Context,
            run_id: &str,
            call_ctx: &CallContext,
            cancel: &CancellationToken,
            exclude_agent_invoke: bool,
        ) -> Result<Context, CallError> {
            use impromptu_core::matches_event_pattern;
            use impromptu_core::tool::FuncToolExt as _;
            use impromptu_turn::ContextTurnExt as _;

            let mut child = base.fork();
            child.cancel = cancel.child_token();
            let mut kept = Vec::with_capacity(child.funcs.len());
            for mut f in child.funcs.drain(..) {
                if f.is_tool() {
                    let blocked = matches!(f.name.as_str(), "tool_search" | "tool_execute")
                        || (exclude_agent_invoke
                            && impromptu_codemode::is_reserved_tool(&f.name));
                    if !blocked && call_ctx.allowed_tools.contains(&f.name) {
                        kept.push(f);
                    }
                } else {
                    if PARENT_ONLY_LIFECYCLE_FUNCS.contains(&f.name.as_str()) {
                        continue;
                    }
                    f.on.retain(|p| {
                        !matches_event_pattern(p, "app.start")
                            && !matches_event_pattern(p, "app.shutdown")
                    });
                    if !f.on.is_empty() {
                        kept.push(f);
                    }
                }
            }
            child.funcs = kept;
            let specs: Vec<serde_json::Value> =
                child.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect();
            let mut auth_st = impromptu_core::tool::ContextToolExt::tool_auth_state(&child);
            auth_st.turns = 0;
            auth_st.shutting_down = false;
            auth_st.preserve_wire_tool_specs = false;
            auth_st.tool_specs = specs.clone();
            child.update_turn_state(|st| {
                st.messages = Arc::new(Vec::new());
                st.turns = 0;
                st.shutting_down = false;
                st.preserve_wire_tool_specs = false;
                st.tool_specs = specs;
            });
            impromptu_core::tool::ContextToolExt::set_tool_auth_state(&mut child, auth_st);
            impromptu_codemode::attach_trusted_call_context(&mut child, run_id, call_ctx.clone())?;
            Ok(child)
        }

        #[cfg(feature = "pkg-turn")]
        struct ScopedToolSession {
            ctx: tokio::sync::Mutex<Context>,
            queue: impromptu_core::EventQueue,
            cancel: CancellationToken,
            allowed: std::collections::BTreeSet<String>,
            next_step: std::sync::atomic::AtomicU64,
        }

        struct ScopedContextToolClient {
            #[cfg(feature = "pkg-turn")]
            session: Option<Arc<ScopedToolSession>>,
        }

        impl HostToolClient for ScopedContextToolClient {
            fn list_tools(&self) -> BoxFuture<'_, Result<Vec<ToolDescriptor>, CodeModeError>> {
                #[cfg(feature = "pkg-turn")]
                {
                    let session = self.session.clone();
                    Box::pin(async move {
                        use impromptu_core::tool::FuncToolExt as _;
                        use impromptu_turn::ContextToolExt as _;
                        let Some(sess) = session else {
                            return Ok(Vec::new());
                        };
                        let ctx = sess.ctx.lock().await;
                        let auth = ctx.authorized_tool_names();
                        let mut out: Vec<ToolDescriptor> = ctx
                            .funcs
                            .iter()
                            .filter(|f| f.is_tool() && sess.allowed.contains(&f.name))
                            .filter(|f| !impromptu_codemode::is_reserved_tool(&f.name))
                            .filter(|f| {
                                auth.as_ref().is_none_or(|names| names.iter().any(|n| n == &f.name))
                            })
                            .map(impromptu_codemode::descriptor_from_func)
                            .collect();
                        out.sort_by(|a, b| a.name.cmp(&b.name));
                        Ok(out)
                    })
                }
                #[cfg(not(feature = "pkg-turn"))]
                Box::pin(async { Ok(Vec::new()) })
            }

            fn call_tool(
                &self,
                name: String,
                args: serde_json::Value,
            ) -> BoxFuture<'_, Result<String, CodeModeError>> {
                #[cfg(feature = "pkg-turn")]
                {
                    let session = self.session.clone();
                    Box::pin(async move {
                        use impromptu_core::tool::FuncToolExt as _;
                        use impromptu_turn::{ContextToolExt as _, ToolCall};
                        use std::sync::atomic::Ordering;
                        let tname = name.trim().to_string();
                        if impromptu_codemode::is_reserved_tool(&tname) {
                            return Err(CodeModeError::for_tool(
                                ErrorCode::RecursiveCall,
                                &tname,
                                format!("recursive call to '{tname}' is forbidden"),
                            ));
                        }
                        let Some(sess) = session else {
                            return Err(CodeModeError::for_tool(
                                ErrorCode::UnknownTool,
                                &tname,
                                format!("no host tool context attached for '{tname}'"),
                            ));
                        };
                        if !sess.allowed.contains(&tname) {
                            return Err(CodeModeError::for_tool(
                                ErrorCode::Forbidden,
                                &tname,
                                format!("tool '{tname}' is outside CallContext.allowed_tools"),
                            ));
                        }
                        let mut ctx = sess.ctx.lock().await;
                        if !ctx.funcs.iter().any(|f| f.is_tool() && f.name == tname) {
                            return Err(CodeModeError::for_tool(
                                ErrorCode::UnknownTool,
                                &tname,
                                format!("unknown tool '{tname}'"),
                            ));
                        }
                        let step = sess.next_step.fetch_add(1, Ordering::Relaxed) + 1;
                        let call = ToolCall {
                            id: format!("automation-{step}"),
                            name: tname.clone(),
                            args,
                            signature: None,
                        };
                        let res = ctx
                            .invoke_tool_checked(call, 0, step, &sess.queue, &sess.cancel)
                            .await
                            .map_err(|p| {
                                CodeModeError::for_tool(
                                    ErrorCode::Cancelled,
                                    &tname,
                                    p.reason.halt_error().unwrap_or("tool invocation preempted"),
                                )
                            })?;
                        res.output.map_err(|err| {
                            let lc = err.to_ascii_lowercase();
                            let is_policy = lc.contains("blocked by")
                                || lc.contains("tainted turn")
                                || lc.contains("not allowed")
                                || lc.contains("max_door")
                                || lc.contains("one-way")
                                || lc.contains("denied")
                                || lc.contains("forbidden");
                            let code = if is_policy {
                                ErrorCode::Forbidden
                            } else {
                                ErrorCode::ToolError
                            };
                            CodeModeError::for_tool(code, &tname, err)
                        })
                    })
                }
                #[cfg(not(feature = "pkg-turn"))]
                {
                    let _ = args;
                    Box::pin(async move {
                        Err(CodeModeError::for_tool(
                            ErrorCode::UnknownTool,
                            &name,
                            "host tool execution requires Cargo feature pkg-turn",
                        ))
                    })
                }
            }
        }

        #[cfg(feature = "pkg-turn")]
        struct LedgerReleaseGuard {
            ledger: RunBudgetLedger,
            trace_id: String,
            run_id: String,
        }

        #[cfg(feature = "pkg-turn")]
        impl Drop for LedgerReleaseGuard {
            fn drop(&mut self) {
                self.ledger.release_run(&self.trace_id, &self.run_id);
            }
        }

        #[cfg(feature = "pkg-turn")]
        #[derive(Default)]
        struct NestedCallAcc {
            children: Vec<impromptu_codemode::CallTraceEntry>,
            usage: impromptu_codemode::BudgetUsage,
        }

        #[cfg(feature = "pkg-turn")]
        fn record_nested_output(
            acc: &std::sync::Mutex<NestedCallAcc>,
            out: &impromptu_core::Output,
            child_depth: u32,
        ) {
            use impromptu_codemode::CallableKind;
            let Some(text) = out.as_text() else {
                return;
            };
            let Ok(res) = serde_json::from_str::<CallResult>(text) else {
                return;
            };
            let mut g = impromptu_core::lock_or_recover(acc);
            g.children.push(res.to_trace_entry(child_depth));
            g.usage.tokens = g.usage.tokens.saturating_add(res.usage.tokens);
            g.usage.cost_micros = g.usage.cost_micros.saturating_add(res.usage.cost_micros);
            g.usage.steps = g
                .usage
                .steps
                .saturating_add(res.usage.steps)
                .saturating_add(i64::from(res.kind == CallableKind::Program));
            g.usage.agents = g
                .usage
                .agents
                .saturating_add(res.usage.agents)
                .saturating_add(i64::from(res.kind == CallableKind::Agent));
            g.usage.repairs = g.usage.repairs.saturating_add(res.usage.repairs);
        }

        #[cfg(feature = "pkg-turn")]
        fn format_agent_prompt(spec: &impromptu_codemode::AgentInvokeSpec) -> Result<String, CallError> {
            let mut prompt = spec.prompt.clone();
            if let Some(ref input) = spec.input {
                let raw = serde_json::to_string(input)
                    .map_err(|e| CallError::new(CallErrorCode::InvalidArguments, e.to_string()))?;
                prompt.push_str("\n\nInput (JSON):\n");
                prompt.push_str(&raw);
            }
            if let Some(ref schema) = spec.output_schema {
                let raw = serde_json::to_string(schema)
                    .map_err(|e| CallError::new(CallErrorCode::InvalidSchema, e.to_string()))?;
                prompt.push_str(
                    "\n\nRespond with ONLY a single valid JSON value matching this JSON Schema \
                     (no markdown fences or surrounding prose):\n",
                );
                prompt.push_str(&raw);
            }
            Ok(prompt)
        }

        #[cfg(feature = "pkg-turn")]
        fn u64_to_i64_sat(v: u64) -> i64 {
            i64::try_from(v).unwrap_or(i64::MAX)
        }

        struct ScopedContextAgentInvoker {
            #[cfg(feature = "pkg-turn")]
            dispatcher: HostCallableDispatcher,
            #[cfg(feature = "pkg-turn")]
            base_ctx: Option<Arc<Context>>,
        }

        impl AgentInvoker for ScopedContextAgentInvoker {
            fn invoke(
                &self,
                req: AgentInvokeRequest,
                cancel: CancellationToken,
            ) -> BoxFuture<'_, Result<AgentInvokeOutput, CallError>> {
                #[cfg(feature = "pkg-turn")]
                {
                    let dispatcher = self.dispatcher.clone();
                    let base_ctx = self.base_ctx.clone();
                    Box::pin(async move {
                        run_scoped_agent_hop(dispatcher, base_ctx, req, cancel).await
                    })
                }
                #[cfg(not(feature = "pkg-turn"))]
                {
                    let _ = (req, cancel);
                    Box::pin(async {
                        Err(CallError::new(
                            CallErrorCode::InvokerUnavailable,
                            "automation Agent callable requires Cargo feature pkg-turn",
                        ))
                    })
                }
            }
        }

        #[cfg(feature = "pkg-turn")]
        async fn run_scoped_agent_hop(
            dispatcher: HostCallableDispatcher,
            base_ctx: Option<Arc<Context>>,
            req: AgentInvokeRequest,
            cancel: CancellationToken,
        ) -> Result<AgentInvokeOutput, CallError> {
            use impromptu_codemode::{
                BudgetUsage, ProgramSpec, DEFAULT_PROGRAM_TOOL_NAME, TOOL_AGENT_INVOKE,
            };
            use impromptu_core::{lock_or_recover, Event, EventQueue, Func, Output};
            use impromptu_turn::{
                output_to_tool_text, run_turn_loop_with, ContextToolExt as _, ContextTurnExt as _,
                TurnConfig, TurnRetry,
            };
            use serde_json::{json, Value};
            use std::sync::Mutex;

            let Some(base) = base_ctx else {
                return Err(CallError::new(
                    CallErrorCode::InvokerUnavailable,
                    "no live agent context attached for automation Agent callable",
                ));
            };
            if base.model().is_none() {
                return Err(CallError::new(
                    CallErrorCode::InvokerUnavailable,
                    "no live agent model configured for automation Agent callable",
                ));
            }
            if req.context.budget.is_some_and(|b| b.steps <= 0) {
                return Err(CallError::new(
                    CallErrorCode::BudgetExceeded,
                    "agent callable budget has 0 remaining steps",
                ));
            }

            let mut child =
                fork_scoped_context(&base, &req.run_id, &req.context, &cancel, false)?;
            if let Some(ref model) = req.spec.model {
                child.set_trusted("model", json!(model));
                if let Some(slot) = child.extensions.get::<impromptu_turn::plugin::ActiveModelSlot>()
                {
                    slot.set(Some(model.clone()));
                }
            }

            let _release = LedgerReleaseGuard {
                ledger: dispatcher.ledger.clone(),
                trace_id: req.context.trace_id.clone(),
                run_id: req.run_id.clone(),
            };
            let nested_acc = Arc::new(Mutex::new(NestedCallAcc::default()));
            let child_depth = req.context.remaining_depth.saturating_sub(1);
            let want_prog = dispatcher.program_enabled
                && req.context.allowed_tools.contains(DEFAULT_PROGRAM_TOOL_NAME);
            let want_agent = req.context.allowed_tools.contains(TOOL_AGENT_INVOKE);
            if want_prog || want_agent {
                let mut nested_tool_ctx = req.context.clone();
                nested_tool_ctx.remaining_depth = child_depth;
                nested_tool_ctx.parent_run_id = Some(req.run_id.clone());
                if let Some(ref mut b) = nested_tool_ctx.budget {
                    b.max_depth = b.max_depth.saturating_sub(1).max(0).min(i64::from(child_depth));
                }
                let nested_exec = Arc::new(dispatcher.build_executor_for_hop(
                    Some(Arc::clone(&base)),
                    &req.run_id,
                    &nested_tool_ctx,
                    &cancel,
                )?);
                if want_prog {
                    let proto = nested_exec.program_tool_func(DEFAULT_PROGRAM_TOOL_NAME);
                    let (name, on, meta, prio) =
                        (proto.name.clone(), proto.on.clone(), proto.meta.clone(), proto.priority);
                    let (disp_p, base_p, parent_ctx, parent_run, cancel_p, acc_p) = (
                        dispatcher.clone(),
                        Arc::clone(&base),
                        req.context.clone(),
                        req.run_id.clone(),
                        cancel.clone(),
                        Arc::clone(&nested_acc),
                    );
                    let prog_fn = Func::on(name, on, move |inp, st| {
                        let (proto, disp, base, pctx, prun, tok, acc) = (
                            proto.clone(),
                            disp_p.clone(),
                            Arc::clone(&base_p),
                            parent_ctx.clone(),
                            parent_run.clone(),
                            cancel_p.clone(),
                            Arc::clone(&acc_p),
                        );
                        async move {
                            // Narrow trusted `call_context` inside the nested Program's tool bus
                            // to the exact derived child scope when the spec is valid.
                            let target = match serde_json::from_value::<ProgramSpec>(
                                inp.event.payload.clone(),
                            )
                            .ok()
                            .and_then(|spec| {
                                pctx.derive_child(&prun, &Callable::Program(spec)).ok()
                            }) {
                                Some((derived, _)) => Arc::new(
                                    disp.build_executor_for_hop(Some(base), &prun, &derived, &tok)
                                        .map_err(|e| e.to_json_string())?,
                                )
                                .program_tool_func(DEFAULT_PROGRAM_TOOL_NAME),
                                None => proto,
                            };
                            let out = target.invoke(inp, st).await?;
                            record_nested_output(&acc, &out, child_depth);
                            Ok(out)
                        }
                    })
                    .with_meta(meta)
                    .with_priority(prio);
                    child.tool(prog_fn);
                }
                if want_agent {
                    let acc_a = Arc::clone(&nested_acc);
                    let agent_fn = nested_exec.agent_invoke_tool_func().map_output(move |out| {
                        record_nested_output(&acc_a, &out, child_depth);
                        Ok(out)
                    });
                    child.tool(agent_fn);
                }
            }
            child.apply_tool_policy_now();

            let own_usage = Arc::new(Mutex::new((0u64, 0.0f64, 0u64)));
            let u_obs = Arc::clone(&own_usage);
            child.on("imp.automation.usage", ["step.done"], move |inp, _| {
                let p = &inp.event.payload;
                let mut g = lock_or_recover(&u_obs);
                for key in ["tokens_in", "tokens_out", "tokens_thought"] {
                    g.0 = g.0.saturating_add(p[key].as_u64().unwrap_or(0));
                }
                if let Some(c) = p["cost_usd"].as_f64().filter(|c| c.is_finite() && *c >= 0.0) {
                    g.1 += c;
                }
                g.2 = g.2.saturating_add(1);
                async { Ok(Output::default()) }
            });

            let mut turn_cfg = TurnConfig {
                max_model_retries: child
                    .extensions
                    .get::<TurnRetry>()
                    .map_or(0, |r| r.max_model_retries),
                model_timeout_secs: req.context.timeout_s,
                effort: req.spec.effort,
                ..TurnConfig::default()
            };
            if let Some(b) = req.context.budget {
                turn_cfg.max_steps_per_turn = turn_cfg
                    .max_steps_per_turn
                    .min(u32::try_from(b.steps.max(0)).unwrap_or(u32::MAX));
            }

            let prompt = format_agent_prompt(&req.spec)?;
            let q = child.event_queue.get_or_insert_with(EventQueue::default).clone();
            q.push(Event::new("external", json!({ "source": "automation", "text": prompt })));
            q.push(Event::new("shutdown", Value::Null));

            let run_out = run_turn_loop_with(&mut child, turn_cfg).await.map_err(|err| {
                if cancel.is_cancelled() {
                    CallError::new(CallErrorCode::Cancelled, err)
                } else {
                    CallError::new(CallErrorCode::ExecutionFailed, err)
                }
            })?;
            let text = output_to_tool_text(run_out.value);
            let mut out = if req.spec.output_schema.is_some() {
                AgentInvokeOutput::from_json_text(text.trim())?
            } else {
                let val = serde_json::from_str::<Value>(text.trim())
                    .unwrap_or_else(|_| Value::String(text));
                AgentInvokeOutput::new(val)
            };

            let (tokens, cost_usd, steps) = *lock_or_recover(&own_usage);
            let cost_micros = (cost_usd * 1_000_000.0).ceil();
            let own_cost = if cost_micros.is_finite() && cost_micros >= 0.0 {
                cost_micros.min(i64::MAX as f64) as i64
            } else {
                i64::MAX
            };
            let nested = std::mem::take(&mut *lock_or_recover(&nested_acc));
            let nested_usage = match (
                req.context.budget,
                dispatcher.ledger.remaining(&req.context.trace_id, &req.run_id),
            ) {
                (Some(before), Some(after)) => BudgetUsage {
                    tokens: before.tokens.saturating_sub(after.tokens).max(0),
                    cost_micros: before.cost_micros.saturating_sub(after.cost_micros).max(0),
                    steps: before.steps.saturating_sub(after.steps).max(0),
                    agents: before.agents.saturating_sub(after.agents).max(0),
                    repairs: before.global_repairs.saturating_sub(after.global_repairs).max(0),
                },
                _ => nested.usage,
            };
            out.usage = BudgetUsage {
                tokens: u64_to_i64_sat(tokens).saturating_add(nested_usage.tokens),
                cost_micros: own_cost.saturating_add(nested_usage.cost_micros),
                steps: u64_to_i64_sat(steps).saturating_add(nested_usage.steps),
                agents: nested_usage.agents,
                repairs: nested_usage.repairs,
            };
            out.children = nested.children;
            Ok(out)
        }

        /// L3 host bridge adapting `impromptu_codemode::CallableExecutor` to
        /// `impromptu_automations::CallableDispatcher` with zero L2 sibling crate edges.
        #[derive(Clone)]
        pub(super) struct HostCallableDispatcher {
            program_enabled: bool,
            cfg: CodeModeConfig,
            fallback_ctx: Option<Arc<Context>>,
            use_global_host_ctx: bool,
            ledger: RunBudgetLedger,
        }

        impl HostCallableDispatcher {
            pub(super) fn new(
                program_enabled: bool,
                cfg: CodeModeConfig,
                fallback_ctx: Option<Arc<Context>>,
                use_global_host_ctx: bool,
            ) -> Self {
                Self {
                    program_enabled,
                    cfg,
                    fallback_ctx,
                    use_global_host_ctx,
                    ledger: RunBudgetLedger::default(),
                }
            }

            fn resolve_base_ctx(&self) -> Option<Arc<Context>> {
                if self.use_global_host_ctx {
                    current_host_context().or_else(|| self.fallback_ctx.clone())
                } else {
                    self.fallback_ctx.clone()
                }
            }

            fn build_executor_for_hop(
                &self,
                base_ctx: Option<Arc<Context>>,
                run_id: &str,
                call_ctx: &CallContext,
                cancel: &CancellationToken,
            ) -> Result<CallableExecutor, CallError> {
                #[cfg(feature = "pkg-turn")]
                let tools = {
                    let session = match base_ctx.as_deref() {
                        Some(base) => Some(Arc::new(ScopedToolSession {
                            ctx: tokio::sync::Mutex::new(fork_scoped_context(
                                base, run_id, call_ctx, cancel, true,
                            )?),
                            queue: impromptu_core::EventQueue::default(),
                            cancel: cancel.child_token(),
                            allowed: call_ctx.allowed_tools.clone(),
                            next_step: std::sync::atomic::AtomicU64::new(0),
                        })),
                        None => None,
                    };
                    Arc::new(ScopedContextToolClient { session })
                };
                #[cfg(not(feature = "pkg-turn"))]
                let tools = {
                    let _ = (run_id, call_ctx, cancel);
                    Arc::new(ScopedContextToolClient {})
                };
                let invoker = Arc::new(ScopedContextAgentInvoker {
                    #[cfg(feature = "pkg-turn")]
                    dispatcher: self.clone(),
                    #[cfg(feature = "pkg-turn")]
                    base_ctx,
                });
                #[cfg(not(feature = "pkg-turn"))]
                let _ = base_ctx;
                Ok(CallableExecutor::new(self.cfg.clone(), tools, invoker)?
                    .with_budget_ledger(self.ledger.clone()))
            }
        }

        impl CallableDispatcher for HostCallableDispatcher {
            fn can_dispatch_callable(&self, callable: &cron_auto::Callable) -> bool {
                let global_ctx = if self.use_global_host_ctx {
                    current_host_context()
                } else {
                    None
                };
                let is_fallback_only = self.use_global_host_ctx && global_ctx.is_none();
                let base_ctx = global_ctx.or_else(|| self.fallback_ctx.clone());
                #[cfg(feature = "pkg-turn")]
                let has_live_model = {
                    use impromptu_turn::ContextTurnExt as _;
                    base_ctx.as_ref().is_some_and(|ctx| ctx.model().is_some())
                };
                #[cfg(not(feature = "pkg-turn"))]
                let has_live_model = false;

                match callable {
                    cron_auto::Callable::Agent(_) => has_live_model,
                    cron_auto::Callable::Program(spec) => {
                        if !self.program_enabled {
                            return false;
                        }
                        let needs_agent = spec
                            .allowed_tools
                            .contains(impromptu_codemode::TOOL_AGENT_INVOKE)
                            || spec.code.contains("agent.invoke");
                        if needs_agent && !has_live_model {
                            return false;
                        }
                        if is_fallback_only {
                            use impromptu_core::tool::FuncToolExt as _;
                            for tool in &spec.allowed_tools {
                                if tool == impromptu_codemode::TOOL_AGENT_INVOKE
                                    || tool == impromptu_codemode::DEFAULT_PROGRAM_TOOL_NAME
                                {
                                    continue;
                                }
                                let present = cfg!(feature = "pkg-turn")
                                    && base_ctx.as_ref().is_some_and(|ctx| {
                                        ctx.funcs.iter().any(|f| f.is_tool() && f.name == *tool)
                                    });
                                if !present {
                                    return false;
                                }
                            }
                        }
                        true
                    }
                }
            }

            fn dispatch<'a>(
                &'a self,
                req: CallableDispatchRequest,
                cancel: CancellationToken,
            ) -> RefFut<'a, Result<cron_auto::CallResult, cron_auto::CallError>> {
                Box::pin(async move {
                    if !self.program_enabled
                        && matches!(req.callable, cron_auto::Callable::Program(_))
                    {
                        return Err(cron_auto::CallError::new(
                            cron_auto::CallErrorCode::InvokerUnavailable,
                            "automation Program callable disabled by [codemode].enabled = false",
                        ));
                    }
                    let cm_callable: Callable = split_serde_map(&req.callable).map_err(|e| {
                        cron_auto::CallError::new(cron_auto::CallErrorCode::InvalidArguments, e)
                    })?;
                    let mut cm_ctx: CallContext = split_serde_map(&req.context).map_err(|e| {
                        cron_auto::CallError::new(cron_auto::CallErrorCode::InvalidArguments, e)
                    })?;
                    cm_ctx.budget = match (
                        cm_ctx.budget,
                        req.ledger.remaining(&req.context.trace_id, &req.run_id),
                    ) {
                        (Some(cur), Some(rem)) => Some(tighten_budget(&cur, &rem)),
                        (None, Some(rem)) => Some(rem),
                        (cur, None) => cur,
                    };
                    cm_ctx = cm_ctx.narrow_for_root(&cm_callable).map_err(map_cm_error)?;
                    let base_ctx = self.resolve_base_ctx();
                    let exec = self
                        .build_executor_for_hop(base_ctx, &req.run_id, &cm_ctx, &cancel)
                        .map_err(map_cm_error)?;
                    let cm_res = exec
                        .execute(&cm_callable, &cm_ctx, cancel)
                        .await
                        .map_err(map_cm_error)?;
                    self.ledger.release_run(&cm_res.trace_id, &cm_res.run_id);
                    if let (Some(phase_b), Some(phase_rem)) =
                        (cm_ctx.budget, cm_res.remaining_budget)
                    {
                        let spent = budget_delta_cron(&phase_b, &phase_rem);
                        if let Some(root_rem) =
                            req.ledger.remaining(&req.context.trace_id, &req.run_id)
                        {
                            let next = cron_auto::debit_usage(&root_rem, &spent)?;
                            let _ =
                                req.ledger.seed_run(&req.context.trace_id, &req.run_id, next);
                        }
                    }
                    split_serde_map(&cm_res).map_err(|e| {
                        cron_auto::CallError::new(cron_auto::CallErrorCode::ExecutionFailed, e)
                    })
                })
            }
        }

        #[cfg(all(test, feature = "pkg-turn", feature = "pkg-store"))]
        mod tests {
            use super::*;
            use impromptu_core::agent::{ChunkSink, Message, Model, ModelReply};
            use impromptu_core::tool::FuncToolExt as _;
            use impromptu_core::{Func, Output};
            use impromptu_turn::{ContextToolExt as _, ContextTurnExt as _};
            use serde_json::{json, Value};
            use std::collections::BTreeSet;

            struct StubModel;

            impl Model for StubModel {
                fn complete<'a>(
                    &'a self,
                    _messages: &'a [Message],
                    _tools: &'a [Value],
                    _on_chunk: ChunkSink<'a>,
                ) -> RefFut<'a, Result<ModelReply, String>> {
                    Box::pin(async {
                        Ok(ModelReply {
                            text: r#"{"ok":true}"#.to_string(),
                            ..ModelReply::default()
                        })
                    })
                }
            }

            fn make_tool(name: &str) -> Func {
                Func::tool(
                    json!({
                        "name": name,
                        "description": "test tool",
                        "parameters": { "type": "object", "properties": {} }
                    }),
                    |_| async { Ok(Output::default()) },
                )
            }

            #[test]
            fn fork_scoped_context_syncs_tool_auth_state_with_turn_state() {
                let mut parent = Context::default();
                parent.tool(make_tool("alpha"));
                parent.tool(make_tool("beta"));
                parent.update_turn_state(|st| {
                    st.turns = 5;
                    st.preserve_wire_tool_specs = true;
                });
                let mut parent_auth =
                    impromptu_core::tool::ContextToolExt::tool_auth_state(&parent);
                parent_auth.turns = 5;
                parent_auth.preserve_wire_tool_specs = true;
                impromptu_core::tool::ContextToolExt::set_tool_auth_state(&mut parent, parent_auth);

                let call_ctx = CallContext {
                    remaining_depth: 1,
                    trace_id: "tr-p3".into(),
                    parent_run_id: None,
                    origin_automation_id: Some("auto-1".into()),
                    allowed_tools: BTreeSet::from(["alpha".to_string()]),
                    timeout_s: 30,
                    budget: None,
                };
                let child = fork_scoped_context(
                    &parent,
                    "run-p3",
                    &call_ctx,
                    &CancellationToken::new(),
                    false,
                )
                .expect("fork scoped context");

                let auth = impromptu_core::tool::ContextToolExt::tool_auth_state(&child);
                assert_eq!(auth.turns, 0);
                assert!(!auth.shutting_down);
                assert!(!auth.preserve_wire_tool_specs);
                let auth_names: Vec<&str> =
                    auth.tool_specs.iter().filter_map(|s| s["name"].as_str()).collect();
                assert_eq!(auth_names, vec!["alpha"]);
                assert_eq!(auth.tool_specs, child.turn_state().tool_specs);
                assert_eq!(
                    impromptu_core::tool::ContextToolExt::visible_tool_names(&child),
                    impromptu_turn::ContextToolExt::visible_tool_names(&child)
                );
            }

            #[tokio::test]
            async fn dispatch_guards_negative_steps_and_propagates_ledger_budget_with_narrowing() {
                let mut model_ctx = Context::default();
                model_ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(
                    StubModel,
                ))));
                let disp = HostCallableDispatcher::new(
                    true,
                    CodeModeConfig::default(),
                    Some(Arc::new(model_ctx.clone())),
                    false,
                );

                // Negative `steps` fails closed with BudgetExceeded instead of wrapping to u32::MAX.
                let neg_budget = ScopeBudget {
                    tokens: 100,
                    cost_micros: 100,
                    steps: -1,
                    agents: 1,
                    global_repairs: 0,
                    deadline_ms: i64::MAX,
                    max_depth: 1,
                };
                let req = AgentInvokeRequest {
                    run_id: "run-neg".into(),
                    spec: impromptu_codemode::AgentInvokeSpec {
                        prompt: "hi".into(),
                        model: None,
                        effort: None,
                        input: None,
                        output_schema: None,
                        allowed_tools: BTreeSet::new(),
                        timeout_s: None,
                        budget: None,
                    },
                    context: CallContext {
                        remaining_depth: 1,
                        trace_id: "tr-neg".into(),
                        parent_run_id: None,
                        origin_automation_id: None,
                        allowed_tools: BTreeSet::new(),
                        timeout_s: 10,
                        budget: Some(neg_budget),
                    },
                };
                let err = run_scoped_agent_hop(
                    disp.clone(),
                    Some(Arc::new(model_ctx)),
                    req,
                    CancellationToken::new(),
                )
                .await
                .expect_err("negative steps must fail closed");
                assert_eq!(err.code, CallErrorCode::BudgetExceeded);

                // `(None, Some(rem))` propagates ledger budget and `narrow_for_root` prevents
                // over-debiting the unspent slice difference when a caller omits pre-narrowing.
                let ledger = cron_auto::RunBudgetLedger::default();
                let root_budget = ScopeBudget {
                    tokens: 1_000,
                    cost_micros: 1_000,
                    steps: 10,
                    agents: 2,
                    global_repairs: 0,
                    deadline_ms: i64::MAX,
                    max_depth: 2,
                };
                ledger.seed_run("tr-narrow", "run-narrow", root_budget).expect("seed");
                let slice_budget = ScopeBudget {
                    tokens: 200,
                    cost_micros: 200,
                    steps: 3,
                    agents: 1,
                    global_repairs: 0,
                    deadline_ms: i64::MAX,
                    max_depth: 1,
                };
                let callable: cron_auto::Callable = serde_json::from_value(json!({
                    "kind": "program",
                    "code": "return 7;",
                    "budget": slice_budget,
                }))
                .expect("program callable");
                let res = disp
                    .dispatch(
                        CallableDispatchRequest {
                            run_id: "run-narrow".into(),
                            callable,
                            context: cron_auto::CallContext {
                                remaining_depth: 2,
                                trace_id: "tr-narrow".into(),
                                parent_run_id: None,
                                origin_automation_id: None,
                                allowed_tools: BTreeSet::new(),
                                timeout_s: 10,
                                budget: None,
                            },
                            ledger: ledger.clone(),
                            origin_chain: Vec::new(),
                        },
                        CancellationToken::new(),
                    )
                    .await
                    .expect("dispatch program");
                assert_eq!(res.output, json!(7));
                let after = ledger.remaining("tr-narrow", "run-narrow").expect("remaining");
                assert_eq!(after.tokens, 1_000, "must not debit unspent 1000-200 slice gap");
                assert_eq!(after.steps, 10, "must not debit unspent 10-3 slice gap");

                // Requesting a slice larger than the ledger's `(None, Some(rem))` fails closed.
                let over_callable: cron_auto::Callable = serde_json::from_value(json!({
                    "kind": "program",
                    "code": "return 8;",
                    "budget": ScopeBudget { tokens: 2_000, ..slice_budget },
                }))
                .expect("over callable");
                let over_err = disp
                    .dispatch(
                        CallableDispatchRequest {
                            run_id: "run-narrow".into(),
                            callable: over_callable,
                            context: cron_auto::CallContext {
                                remaining_depth: 2,
                                trace_id: "tr-narrow".into(),
                                parent_run_id: None,
                                origin_automation_id: None,
                                allowed_tools: BTreeSet::new(),
                                timeout_s: 10,
                                budget: None,
                            },
                            ledger,
                            origin_chain: Vec::new(),
                        },
                        CancellationToken::new(),
                    )
                    .await
                    .expect_err("slice exceeding ledger remaining must fail closed");
                assert_eq!(over_err.code, cron_auto::CallErrorCode::BudgetExceeded);
            }

            #[test]
            fn fallback_context_readiness_gates_agent_and_missing_tools_and_stack_restores() {
                let store = impromptu_store::in_memory_store();
                let caller = impromptu_store::Caller::new("agent:lead");
                let fallback =
                    super::super::build_store_fallback_context(store, caller, None, None)
                        .expect("fallback ctx");
                let disp = HostCallableDispatcher::new(
                    true,
                    CodeModeConfig::default(),
                    Some(fallback),
                    true,
                );

                let agent_c: cron_auto::Callable =
                    serde_json::from_value(json!({ "kind": "agent", "prompt": "check" })).unwrap();
                let store_prog: cron_auto::Callable = serde_json::from_value(json!({
                    "kind": "program",
                    "code": "return 1;",
                    "allowed_tools": ["node_get"],
                }))
                .unwrap();
                let shell_prog: cron_auto::Callable = serde_json::from_value(json!({
                    "kind": "program",
                    "code": "return call('shell', {});",
                    "allowed_tools": ["shell"],
                }))
                .unwrap();
                let nested_agent_prog: cron_auto::Callable = serde_json::from_value(json!({
                    "kind": "program",
                    "code": "return await agent.invoke({ prompt: 'hi' });",
                }))
                .unwrap();

                assert!(!disp.can_dispatch_callable(&agent_c));
                assert!(!disp.can_dispatch_callable(&nested_agent_prog));
                assert!(!disp.can_dispatch_callable(&shell_prog));
                assert!(disp.can_dispatch_callable(&store_prog));

                let mut live_ctx = Context::default();
                live_ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(
                    StubModel,
                ))));
                let no_model_ctx = Context::default();
                let g1 = super::super::bind_automation_host_context(&live_ctx);
                assert!(disp.can_dispatch_callable(&agent_c));
                let g2 = super::super::bind_automation_host_context(&no_model_ctx);
                assert!(!disp.can_dispatch_callable(&agent_c));
                drop(g2);
                assert!(
                    disp.can_dispatch_callable(&agent_c),
                    "dropping inner guard must restore outer live-model context"
                );
                drop(g1);
                assert!(!disp.can_dispatch_callable(&agent_c));
            }
        }
    }

    fn build_cron_runtime_inner(
        cfg_path: Option<&Path>,
        role: Option<&str>,
        ceiling_ctx: Option<&Context>,
        fallback_ctx: Option<Arc<Context>>,
        use_global_host_ctx: bool,
        scope_bound: bool,
    ) -> Result<impromptu_automations::CronRuntime, String> {
        let cfg_existing = cfg_path.filter(|p| p.is_file());
        #[cfg(feature = "pkg-codemode")]
        let (program_enabled, codemode_cfg) = load_codemode_cfg(cfg_existing)?;
        #[cfg(not(feature = "pkg-codemode"))]
        let program_enabled = false;
        let ceiling = resolve_ceiling_inner(cfg_existing, role, ceiling_ctx, program_enabled)?;

        #[cfg(feature = "pkg-store")]
        let rt = if scope_bound {
            impromptu_automations::CronRuntime::from_config_path(cfg_path)
        } else {
            impromptu_automations::CronRuntime::from_config_path_with_host(
                cfg_path,
                Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
            )
        };
        #[cfg(not(feature = "pkg-store"))]
        let rt = {
            let _ = scope_bound;
            impromptu_automations::CronRuntime::from_config_path(cfg_path)
        };
        let rt = rt.with_automation_tool_ceiling(ceiling);

        #[cfg(feature = "pkg-codemode")]
        let rt = rt.with_callable_dispatcher(Arc::new(bridge::HostCallableDispatcher::new(
            program_enabled,
            codemode_cfg,
            fallback_ctx,
            use_global_host_ctx,
        )));
        #[cfg(not(feature = "pkg-codemode"))]
        let _ = (fallback_ctx, use_global_host_ctx);
        Ok(rt)
    }

    /// Builds a host-wired [`impromptu_automations::CronRuntime`] with the enforced automation tool
    /// ceiling and (when `pkg-codemode` is enabled) the `CallableExecutor` bridge.
    ///
    /// When `explicit_ctx` is `Some`, both the tool ceiling and callable dispatch bind strictly to
    /// that [`Context`]; when `None`, dispatch reads the active [`bind_automation_host_context`]
    /// snapshot (if any) and the ceiling derives from enabled builtin/Store tools and `ToolPolicy`.
    pub fn build_builtin_cron_runtime(
        cfg_path: Option<&Path>,
        role: Option<&str>,
        explicit_ctx: Option<&Context>,
    ) -> Result<impromptu_automations::CronRuntime, String> {
        let fallback = explicit_ctx.map(|c| Arc::new(c.clone()));
        let use_global = explicit_ctx.is_none();
        build_cron_runtime_inner(cfg_path, role, explicit_ctx, fallback, use_global, false)
    }

    /// [`build_builtin_cron_runtime`] for the in-process plugin of a scope-bound turn: it gets no
    /// direct Store access, only the host's scope-checked Store RPC.
    pub(super) fn build_scope_bound_cron_runtime(
        cfg_path: Option<&Path>,
        role: Option<&str>,
    ) -> Result<impromptu_automations::CronRuntime, String> {
        build_cron_runtime_inner(cfg_path, role, None, None, true, true)
    }

    /// Builds a host-wired [`impromptu_automations::CronRuntime`] backed by `store` and `caller` as the
    /// fallback tool context when no live `Agent::run` [`Context`] is bound.
    #[cfg(feature = "pkg-store")]
    pub(super) fn build_builtin_cron_runtime_for_store(
        cfg_path: Option<&Path>,
        role: Option<&str>,
        store: impromptu_store::Store,
        caller: impromptu_store::Caller,
    ) -> Result<impromptu_automations::CronRuntime, String> {
        #[cfg(feature = "pkg-codemode")]
        let fallback = Some(build_store_fallback_context(
            store,
            caller.clone(),
            cfg_path.filter(|p| p.is_file()),
            role,
        )?);
        #[cfg(not(feature = "pkg-codemode"))]
        let fallback = {
            let _ = store;
            None
        };
        Ok(build_cron_runtime_inner(cfg_path, role, None, fallback, true, false)?
            .with_default_caller(caller))
    }

    /// Executes `imp automation <subcommand>` against a host-wired [`impromptu_automations::CronRuntime`].
    pub(crate) async fn run_automation_cli_command(
        args: &crate::cli::AutomationArgs,
        opts: &crate::cli::EngineOpts,
    ) -> Result<(), String> {
        use crate::cli::OutputFormat;
        let as_json = matches!(opts.output_format, OutputFormat::Json | OutputFormat::Jsonl);
        let cfg_path = resolve_config_path(opts.config.as_deref());

        #[cfg(feature = "pkg-store")]
        let out = {
            use impromptu_core::pkg::runtime::opt_trimmed;
            use impromptu_core::state::{
                redact_uri_passwords_in_text, Caller, PluginStoreHost, StoreTarget,
                STORE_BACKEND_ENV_TARGET, STORE_SOCKET_ENV,
            };
            let explicit_store = opts
                .store
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .or_else(|| opt_trimmed(std::env::var(STORE_BACKEND_ENV_TARGET).ok().as_deref()))
                .or_else(|| opt_trimmed(std::env::var("IMP_STORE_PATH").ok().as_deref()));
            let socket = args.socket.clone().or_else(|| {
                opt_trimmed(std::env::var(STORE_SOCKET_ENV).ok().as_deref()).map(PathBuf::from)
            });
            let principal = opt_trimmed(args.principal.as_deref())
                .or_else(|| opt_trimmed(opts.principal.as_deref()))
                .or_else(|| opt_trimmed(std::env::var("IMP_PRINCIPAL").ok().as_deref()))
                .unwrap_or_else(|| "cron".to_string());
            let argv = args.to_forwarded_argv(as_json);
            let rt = tokio::task::spawn_blocking(move || {
                let cfg_ref = cfg_path.as_deref();
                let raw_target = impromptu_store::resolve_configured_store_target(
                    explicit_store.as_deref(),
                    cfg_ref,
                )
                .map_err(|e| redact_uri_passwords_in_text(&e).replace("--store", "--state"))?;
                let tgt = StoreTarget::parse(&raw_target)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
                let host = impromptu_store::tools::DefaultPluginStoreHost;
                let backend = host
                    .open_from_config_with_socket(&tgt, cfg_ref, socket.as_deref())
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
                let caller = Caller::new(principal);
                let store = impromptu_store::Store::from_backend_unhooked(Arc::clone(&backend));
                let rt = build_builtin_cron_runtime_for_store(cfg_ref, None, store, caller)?;
                rt.attach_store_without_seed(backend)?;
                Ok::<Arc<impromptu_automations::CronRuntime>, String>(Arc::new(rt))
            })
            .await
            .map_err(|e| format!("automation CLI init failed: {e}"))??;
            impromptu_automations::run_automation_cli_with_runtime(&argv, &rt).await?
        };

        #[cfg(not(feature = "pkg-store"))]
        let out = {
            let mut argv = args.to_forwarded_argv(as_json);
            if let Some(ref s) = opts.store {
                argv.extend(["--store".to_string(), s.to_string_lossy().into_owned()]);
            }
            if let Some(ref sock) = args.socket {
                argv.extend(["--socket".to_string(), sock.to_string_lossy().into_owned()]);
            }
            if let Some(ref cfg) = cfg_path {
                argv.extend(["--config".to_string(), cfg.to_string_lossy().into_owned()]);
            }
            impromptu_automations::run_automation_cli(&argv).await?
        };

        println!("{out}");
        Ok(())
    }
}

#[cfg(feature = "pkg-automations")]
pub use automation_host::{
    bind_automation_host_context, build_builtin_cron_runtime, is_cron_enabled_for_config,
    resolve_automation_tool_ceiling, AutomationHostContextGuard,
};
#[cfg(all(feature = "pkg-automations", feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
use automation_host::build_builtin_cron_runtime_for_store;
#[cfg(feature = "pkg-automations")]
pub(crate) use automation_host::run_automation_cli_command;

/// Builds the full builtin [`impromptu_agents::AfterCommitRegistry`] wiring
/// [`impromptu_store::TtlSweepAfterCommitHandler`], `W3c` `PathLocksAfterCommitHandler`, and
/// `W3e` `tasks` / `flywheel` after-commit handlers, loading `FlywheelConfig` from the resolved
/// default config path (matching [`build_default_builtin_command_registry`]).
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub fn build_default_builtin_after_commit_registry(
) -> Result<impromptu_agents::AfterCommitRegistry, String> {
    build_default_builtin_after_commit_registry_with_config(resolve_config_path(None).as_deref())
}

/// Builds the full builtin [`impromptu_agents::AfterCommitRegistry`] loading `FlywheelConfig`
/// from `cfg_path` when present.
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub fn build_default_builtin_after_commit_registry_with_config(
    cfg_path: Option<&std::path::Path>,
) -> Result<impromptu_agents::AfterCommitRegistry, String> {
    let after = impromptu_agents::AfterCommitRegistry::new()
        .with_handler(Arc::new(impromptu_store::TtlSweepAfterCommitHandler))?;
    #[cfg(feature = "pkg-tasks")]
    impromptu_tasks::register_tasks_after_commit(&after)?;
    #[cfg(feature = "pkg-flywheel")]
    {
        let flywheel_rt = load_builtin_flywheel_runtime(cfg_path)?;
        impromptu_flywheel::register_flywheel_after_commit_with_runtime(&after, flywheel_rt)?;
    }
    #[cfg(not(feature = "pkg-flywheel"))]
    let _ = cfg_path;
    impromptu_swarm::path_locks::register_path_locks_after_commit(&after)?;
    Ok(after)
}

/// Feature-gated facade exposing the external-agent MCP server from `agent`
/// solely through `imp/src/builtins.rs` for `imp agent mcp`.
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub(crate) mod agent_mcp {
    pub(crate) use impromptu_agents::mcp_external::{
        format_mcp_endpoint_url, load_token_registry, mint_and_save_agent_entry,
        parse_token_sha256_hex, render_http_client_config, render_stdio_client_config,
        serve_external_mcp_stdio, validate_display_name, validate_external_agent_name,
        ExternalMcpAgent, ExternalMcpConfig, ExternalMcpServer, ExternalMcpStdioConfig,
        McpSessionMode, MintAgentEntryRequest, DEFAULT_EXTERNAL_MCP_BIND,
        DEFAULT_MCP_TOKENS_FILENAME, DEFAULT_SESSION_IDLE_TTL,
    };
    pub(crate) use impromptu_agents::MCP_HTTP_PATH;
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub(crate) fn default_agent_command_runner(
    fmt: crate::cli::OutputFormat,
    config_path: Option<&std::path::Path>,
) -> Result<Arc<dyn crate::agent_cli::AgentCommandRunner>, String> {
    let resolved = resolve_config_path(config_path);
    let after = build_default_builtin_after_commit_registry_with_config(resolved.as_deref())?;
    Ok(Arc::new(RunnerHandle(Arc::new(BuiltinsAgentCommandRunner::new(
        fmt,
        config_path.map(std::path::Path::to_path_buf),
        None,
        Arc::new(after),
    )))))
}

/// Runs `imp agent` with pluggable [`impromptu_agents::CommandHandlerRegistry`] (`W3b–W3f`) and
/// [`impromptu_agents::AfterCommitRegistry`] hooks.
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub async fn run_agent_cli_with(
    opts: crate::agent_cli::AgentCliOpts<'_>,
    commands: Arc<dyn impromptu_agents::CommandHandlerRegistry>,
    after_commit: Arc<impromptu_agents::AfterCommitRegistry>,
) -> Result<(), String> {
    let runner: Arc<dyn crate::agent_cli::AgentCommandRunner> = Arc::new(RunnerHandle(Arc::new(
        BuiltinsAgentCommandRunner::new(
            opts.output_format,
            opts.config_path.map(std::path::Path::to_path_buf),
            Some(commands),
            after_commit,
        ),
    )));
    crate::agent_cli::run_agent_cli_with_runner(opts, Some(runner)).await
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services"))]
const LEAD_ACTOR_LEASE_NODE_ID: &str = "lease:actor:lead";

#[cfg(all(feature = "pkg-store", feature = "pkg-services"))]
const COLOCATED_SETUP_FALLBACK_POLL: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
const HOST_SEAL_KEY_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(all(feature = "pkg-store", feature = "pkg-services"))]
fn has_live_external_lead(store: &impromptu_store::Store) -> bool {
    let now_ms = store.backend().now_ms();
    match store.node_get(LEAD_ACTOR_LEASE_NODE_ID) {
        Ok(Some(node)) if !node.deleted => node
            .body
            .get("expires_at_ms")
            .and_then(serde_json::Value::as_i64)
            .is_some_and(|exp| now_ms < exp),
        _ => false,
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services"))]
fn publish_setup_state_best_effort(
    svc: &impromptu_services::PluginCommandRuntime,
    store: &impromptu_store::Store,
    principal: &str,
    boot_id: &str,
    label: &str,
) -> bool {
    let caller = impromptu_store::Caller::new(principal);
    let backend = store.backend().as_ref();
    let now_ms = backend.now_ms();
    let mut ok = true;
    if let Err(err) = svc.ensure_host_seal_key_published(backend, &caller, boot_id, now_ms) {
        eprintln!("[{label}] failed to publish host seal key: {err}");
        ok = false;
    }
    if let Err(err) = svc.sync_all_setup_nodes(backend, &caller) {
        eprintln!("[{label}] failed to sync package setup nodes: {err}");
        ok = false;
    }
    ok
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-models"))]
const PROVIDER_QUOTA_INITIAL_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-models"))]
const PROVIDER_QUOTA_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-models"))]
struct OssProviderQuotaRefreshBackend {
    collector: impromptu_services::provider_quota::ProviderQuotaCollector,
    services: Arc<impromptu_services::PluginCommandRuntime>,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-models"))]
#[async_trait::async_trait]
impl impromptu_models::ModelsRefreshBackend for OssProviderQuotaRefreshBackend {
    async fn refresh_models(
        &self,
        ctx: &impromptu_models::ModelsCommandContext,
        provider: Option<&str>,
        force: bool,
    ) -> Result<
        impromptu_models::ModelsRefreshBackendOutcome,
        impromptu_models::ModelsCommandError,
    > {
        let store = Arc::clone(&ctx.store);
        let services = Arc::clone(&self.services);
        let hints = tokio::task::spawn_blocking(move || {
            impromptu_services::provider_quota::load_setup_hints_from_host(
                services.as_ref(),
                store.as_ref(),
            )
        })
        .await
        .map_err(|e| {
            impromptu_models::ModelsCommandError::new(
                impromptu_core::state::E_HANDLER_FAILED,
                format!("failed to read provider setup hints: {e}"),
            )
        })?;
        let out = self
            .collector
            .collect(&hints, provider, force, ctx.now_ms, &ctx.cancellation)
            .await;
        Ok(impromptu_models::ModelsRefreshBackendOutcome {
            deltas: out.deltas,
            warnings: out.warnings,
            ..Default::default()
        })
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-models"))]
fn build_builtin_models_refresh_backend(
    services: Arc<impromptu_services::PluginCommandRuntime>,
) -> Arc<dyn impromptu_models::ModelsRefreshBackend> {
    let io = Arc::new(
        impromptu_services::provider_quota::HostQuotaProbeIo::with_secret_store(Arc::clone(
            &services.secret_store,
        )),
    );
    let oss: Arc<dyn impromptu_models::ModelsRefreshBackend> =
        Arc::new(OssProviderQuotaRefreshBackend {
            collector: impromptu_services::provider_quota::ProviderQuotaCollector::new(io),
            services,
        });
    Arc::new(impromptu_models::CompositeModelsRefreshBackend::with_registered_extras(vec![oss]))
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-models"))]
struct QuotaSyncLoopSpec {
    backend: Arc<dyn impromptu_models::ModelsRefreshBackend>,
    store_id: String,
    store: impromptu_store::Store,
    agent_name: String,
    principal: String,
    boot_id: String,
    yield_to_external_lead: bool,
    shutdown: tokio_util::sync::CancellationToken,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-models"))]
async fn run_provider_quota_sync_once(spec: &QuotaSyncLoopSpec) {
    if spec.yield_to_external_lead {
        let check_store = spec.store.clone();
        let yielded = tokio::task::spawn_blocking(move || has_live_external_lead(&check_store))
            .await
            .unwrap_or(true);
        if yielded {
            return;
        }
    }
    let store_backend = Arc::clone(spec.store.backend());
    let now_ms = store_backend.now_ms();
    let ctx = impromptu_models::ModelsCommandContext {
        store_id: spec.store_id.clone(),
        store: Arc::clone(&store_backend),
        agent_name: spec.agent_name.clone(),
        agent_principal: spec.principal.clone(),
        role: Some("lead".to_string()),
        boot_id: spec.boot_id.clone(),
        command_id: format!("bg-quota-sync-{now_ms}"),
        op: impromptu_models::OP_MODELS_REFRESH.to_string(),
        door: impromptu_core::tool::DoorClass::TwoWay,
        fencing_token: 0,
        client_op_id: None,
        cancellation: spec.shutdown.clone(),
        now_ms,
    };
    let Ok(out) = spec.backend.refresh_models(&ctx, None, false).await else {
        return;
    };
    if spec.shutdown.is_cancelled() || (out.deltas.is_empty() && out.payloads.is_empty()) {
        return;
    }
    let caller = impromptu_store::Caller::new(&spec.principal);
    let apply_store = Arc::clone(&store_backend);
    let apply_caller = caller.clone();
    let applied = tokio::task::spawn_blocking(move || {
        let mut total = impromptu_models::CatalogApplyStats::default();
        for delta in &out.deltas {
            match impromptu_models::apply_catalog_delta(apply_store.as_ref(), &apply_caller, delta)
            {
                Ok(st) => {
                    total.models_upserted += st.models_upserted;
                    total.models_deleted += st.models_deleted;
                    total.profiles_upserted += st.profiles_upserted;
                    total.snapshots_upserted += st.snapshots_upserted;
                    total.usage_applied += st.usage_applied;
                }
                Err(err) => {
                    eprintln!(
                        "[imp quota] failed to apply quota delta for '{}': {}",
                        delta.provider,
                        impromptu_core::redact::redact_secrets(&err),
                    );
                }
            }
        }
        for (prov, payload) in &out.payloads {
            match impromptu_models::apply_catalog_delta_value(
                apply_store.as_ref(),
                &apply_caller,
                payload,
            ) {
                Ok(Some(st)) => {
                    total.models_upserted += st.models_upserted;
                    total.models_deleted += st.models_deleted;
                    total.profiles_upserted += st.profiles_upserted;
                    total.snapshots_upserted += st.snapshots_upserted;
                    total.usage_applied += st.usage_applied;
                }
                Ok(None) => {}
                Err(err) => {
                    eprintln!(
                        "[imp quota] failed to apply quota payload for '{prov}': {}",
                        impromptu_core::redact::redact_secrets(&err),
                    );
                }
            }
        }
        total
    })
    .await;
    let Ok(stats) = applied else {
        return;
    };
    let changed = stats.models_upserted
        + stats.models_deleted
        + stats.profiles_upserted
        + stats.snapshots_upserted;
    if changed == 0 || spec.shutdown.is_cancelled() {
        return;
    }
    if let Err(err) = impromptu_models::commit_models_and_quota_summary_nodes(
        &store_backend,
        &caller,
        now_ms,
    )
    .await
    {
        eprintln!(
            "[imp quota] failed to commit quota summary nodes: {}",
            impromptu_core::redact::redact_secrets(&err),
        );
    }
    let _ = tokio::task::spawn_blocking(move || {
        impromptu_models::emit_quota_updated(
            store_backend.as_ref(),
            &caller,
            "models",
            &stats,
            None,
            now_ms,
        );
    })
    .await;
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-models"))]
fn spawn_provider_quota_sync_loop(spec: QuotaSyncLoopSpec) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::select! {
            biased;
            () = spec.shutdown.cancelled() => return,
            () = tokio::time::sleep(PROVIDER_QUOTA_INITIAL_DELAY) => {}
        }
        loop {
            if spec.shutdown.is_cancelled() {
                break;
            }
            run_provider_quota_sync_once(&spec).await;
            tokio::select! {
                biased;
                () = spec.shutdown.cancelled() => break,
                () = tokio::time::sleep(PROVIDER_QUOTA_POLL_INTERVAL) => {}
            }
        }
    })
}

/// Spawns a lightweight, op-filtered background worker for standalone colocated `imp ui` that
/// publishes `system:host_seal_key` and `plugin_setup:<name>` nodes and executes only
/// `packages/services` `plugin.*` / `setup.*`, `models.*`, and host `cloud.*` / `state.*`
/// `agent_command`s (never claiming unrelated ops).
///
/// Yields cleanly whenever an external `imp agent --name lead` holds an unexpired
/// `lease:actor:lead` lease, and leaves `imp store --http` and static-only `imp ui --store`
/// completely untouched.
#[cfg(all(feature = "pkg-store", feature = "pkg-services"))]
pub fn spawn_colocated_setup_worker(
    store_id: String,
    store: impromptu_store::Store,
    config_path: Option<PathBuf>,
    notify: Arc<tokio::sync::Notify>,
    shutdown: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        use impromptu_core::state::{CommandHandlerRegistry, DefaultCommandHandlerRegistry};
        register_oss_builtins();
        let target_cfg = resolve_config_path(config_path.as_deref())
            .unwrap_or_else(impromptu_core::config::default_config_path);
        let svc = Arc::new(
            impromptu_services::PluginCommandRuntime::default()
                .with_config_path(Some(target_cfg)),
        );
        let mut reg = DefaultCommandHandlerRegistry::new();
        if let Err(err) =
            impromptu_services::register_services_command_handlers(&mut reg, Arc::clone(&svc))
        {
            eprintln!("[imp ui] failed to register package setup command handlers: {err}");
            return;
        }
        #[cfg(feature = "pkg-models")]
        let models_refresh = build_builtin_models_refresh_backend(Arc::clone(&svc));
        #[cfg(feature = "pkg-models")]
        if let Err(err) = impromptu_models::register_models_command_handlers(
            &mut reg,
            Some(Arc::clone(&models_refresh)),
        ) {
            eprintln!("[imp ui] failed to register models command handlers: {err}");
            return;
        }
        #[cfg(all(
            feature = "pkg-store-http",
            feature = "pkg-postgres-store",
            feature = "pkg-swarm",
            feature = "pkg-agents",
            feature = "pkg-turn"
        ))]
        for &op in crate::host_commands::HOST_COMMAND_OPS {
            if op.starts_with("cloud.") || op.starts_with("state.") || op.starts_with("upgrade.") {
                if let Err(err) = reg.register(Arc::new(BuiltinHostCommandHandler {
                    op,
                    config_path: config_path.clone(),
                })) {
                    eprintln!("[imp ui] failed to register host command handler '{op}': {err}");
                    return;
                }
            }
        }
        let registry: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
        let principal = impromptu_services::secrets::HOST_SEAL_KEY_WRITER_PRINCIPAL;
        let boot_id = format!(
            "ui-{}-{}",
            std::process::id(),
            impromptu_core::state::epoch_now_ms()
        );
        #[cfg(feature = "pkg-models")]
        let _quota_sync = spawn_provider_quota_sync_loop(QuotaSyncLoopSpec {
            backend: models_refresh,
            store_id: store_id.clone(),
            store: store.clone(),
            agent_name: "lead".to_string(),
            principal: principal.to_string(),
            boot_id: boot_id.clone(),
            yield_to_external_lead: true,
            shutdown: shutdown.clone(),
        });
        let lease_backend = Arc::new(impromptu_store::StoreCommandLeaseBackend::new(
            store.clone(),
            principal,
        ));
        let exec = Arc::new(impromptu_store::CommandExecutor::new(
            impromptu_store::CommandExecutorConfig::new(
                store_id,
                "lead",
                principal,
                Some("lead".to_string()),
                boot_id.clone(),
            ),
            lease_backend,
            Arc::clone(&registry),
        ));

        let mut published_initial = false;
        let mut tick = tokio::time::interval(COLOCATED_SETUP_FALLBACK_POLL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume the immediate first tick; we run the initial pass unconditionally below.
        tick.tick().await;

        loop {
            if shutdown.is_cancelled() {
                break;
            }
            let scan_store = store.clone();
            let scan_svc = Arc::clone(&svc);
            let scan_exec = Arc::clone(&exec);
            let scan_reg = Arc::clone(&registry);
            let scan_boot = boot_id.clone();
            let need_initial = !published_initial;
            let scan = tokio::task::spawn_blocking(move || {
                if has_live_external_lead(&scan_store) {
                    return (false, Vec::new());
                }
                let initial_ok = if need_initial {
                    publish_setup_state_best_effort(
                        &scan_svc,
                        &scan_store,
                        principal,
                        &scan_boot,
                        "imp ui",
                    )
                } else {
                    let caller = impromptu_store::Caller::new(principal);
                    let backend = scan_store.backend().as_ref();
                    if let Err(err) = scan_svc.ensure_host_seal_key_published(
                        backend,
                        &caller,
                        &scan_boot,
                        backend.now_ms(),
                    ) {
                        eprintln!("[imp ui] failed to refresh host seal key: {err}");
                    }
                    true
                };
                let Ok(ids) = scan_exec.list_queued_command_ids() else {
                    return (initial_ok, Vec::new());
                };
                let mut matched = Vec::new();
                for id in ids {
                    if let Ok(Some(node)) = scan_store.node_get(&id) {
                        if !node.deleted
                            && node
                                .body
                                .get("op")
                                .and_then(serde_json::Value::as_str)
                                .is_some_and(|op| scan_reg.resolve(op).is_some())
                        {
                            matched.push(id);
                        }
                    }
                }
                (initial_ok, matched)
            })
            .await;

            if let Ok((initial_ok, cmd_ids)) = scan {
                if initial_ok {
                    published_initial = true;
                }
                for cmd_id in cmd_ids {
                    if shutdown.is_cancelled() {
                        break;
                    }
                    if let Err(err) = exec.process_command(&cmd_id, &shutdown).await {
                        eprintln!("[imp ui] setup command '{cmd_id}' error: {err}");
                    }
                }
            }

            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                () = notify.notified() => {}
                _ = tick.tick() => {}
            }
        }
    })
}

/// Summary returned by [`sync_cos_for_config`] after reconciling the opt-in
/// `packages/cos` catalog (when enabled) and sweeping `cos:managed` triggers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CosSyncSummary {
    pub cos_enabled: bool,
    pub paused_triggers: Vec<String>,
    pub paused_timers: usize,
    pub upserted_loops: usize,
    pub upserted_triggers: usize,
    pub retired_loops: usize,
    pub retired_triggers: usize,
    pub disabled_loops: usize,
    pub disabled_triggers: usize,
    pub drifted_bindings: usize,
    pub paused_runs: usize,
    pub writes_performed: usize,
    pub diagnostics: Vec<String>,
}

#[cfg(feature = "pkg-cos")]
struct CosConfigState {
    paths: crate::pkg::PkgPaths,
    pkg_cfg: crate::pkg::PackagesConfigSection,
    disabled_plugins: std::collections::BTreeSet<String>,
    cos_enabled: bool,
}

#[cfg(feature = "pkg-cos")]
fn load_cos_config_state(cfg_path: Option<&Path>) -> Result<CosConfigState, String> {
    let paths = match cfg_path {
        Some(p) => crate::pkg::PkgPaths::resolve(Some(p)),
        None => {
            let resolved = resolve_config_path(None);
            crate::pkg::PkgPaths::resolve(resolved.as_deref())
        }
    };
    let pkg_cfg =
        crate::pkg::read_packages_config(&paths.config_path).map_err(|e| e.to_string())?;
    let root_val: Option<serde_json::Value> = if paths.config_path.is_file() {
        Some(crate::runtime::try_load_config(&paths.config_path)?)
    } else {
        None
    };
    let root_obj = root_val.as_ref().and_then(serde_json::Value::as_object);
    let mut disabled_plugins =
        crate::runtime::plugin_fs::collect_disabled_group_names(root_obj, "agent");
    disabled_plugins.extend(crate::runtime::plugin_fs::collect_disabled_group_names(
        root_obj, "store",
    ));
    // `packages/cos` is strictly opt-in (`default_enabled = false`).
    let cos_entry = pkg_cfg.packages.get(impromptu_cos::COS_NAMESPACE);
    let cos_pkg_on = cos_entry.and_then(|e| e.enabled) == Some(true);
    let cos_proto_on = cos_entry
        .and_then(|e| e.slots.get("protocol").copied())
        .unwrap_or(true);
    let cos_enabled =
        cos_pkg_on && cos_proto_on && !disabled_plugins.contains(impromptu_cos::COS_NAMESPACE);
    Ok(CosConfigState { paths, pkg_cfg, disabled_plugins, cos_enabled })
}

/// Returns whether opt-in `packages/cos` (and its `protocol` slot) is enabled
/// in `cfg_path` (defaults to `false` when omitted or absent).
#[cfg(feature = "pkg-cos")]
pub fn is_cos_enabled_for_config(cfg_path: Option<&Path>) -> Result<bool, String> {
    Ok(load_cos_config_state(cfg_path)?.cos_enabled)
}

#[cfg(all(feature = "pkg-store", feature = "pkg-cos"))]
fn register_cos_graph_schemas(
    reg: &mut impromptu_store::GraphSchemaRegistry,
) -> Result<(), String> {
    let (nodes, edges) = impromptu_cos::cos_graph_schemas()?;
    for schema in nodes {
        if reg.node_schema(schema.kind.as_str()).is_none_or(|cur| cur != &schema) {
            reg.register_node(schema)?;
        }
    }
    for schema in edges {
        if reg.edge_schema(schema.kind.as_str()).is_none_or(|cur| cur != &schema) {
            reg.register_edge(schema)?;
        }
    }
    Ok(())
}

/// Registers `cos.*` node and edge schemas on `store` only when `packages/cos`
/// is explicitly enabled in `cfg_path`, keeping [`register_builtin_graph_schemas`]
/// unchanged when `cos` is disabled.
#[cfg(all(feature = "pkg-store", feature = "pkg-cos"))]
pub(crate) fn ensure_cos_store_schemas_if_enabled(
    store: &impromptu_store::Store,
    cfg_path: Option<&Path>,
) -> Result<(), String> {
    if store.hooks().is_some_and(|h| h.has_schema_registry())
        && is_cos_enabled_for_config(cfg_path)?
    {
        store.register_graph_schemas(register_cos_graph_schemas)?;
    }
    Ok(())
}

/// Result of binding opt-in `packages/cos` into an [`InboxBinder`].
#[cfg(feature = "pkg-cos")]
pub struct BoundCosProtocol {
    pub bound: crate::runtime::BoundProtocol,
    pub protocol: std::sync::Arc<impromptu_cos::CosProtocol>,
}

/// Binds [`impromptu_cos::CosProtocol`] into `binder` (injecting `store` via
/// [`crate::runtime::InboxBinder::bind_with_store`]) strictly when opt-in
/// `packages/cos` and its `protocol` slot are enabled in `cfg_path`.
///
/// Returns `Ok(None)` with zero DDL and zero Store writes when disabled
/// (`default_enabled = false`).
#[cfg(feature = "pkg-cos")]
pub fn bind_cos_protocol_if_enabled(
    binder: &mut crate::runtime::InboxBinder,
    store: std::sync::Arc<dyn impromptu_core::state::StoreBackend>,
    cfg_path: Option<&Path>,
    config: impromptu_cos::CosProtocolConfig,
) -> Result<Option<BoundCosProtocol>, String> {
    if !is_cos_enabled_for_config(cfg_path)? {
        return Ok(None);
    }
    binder.set_store(store);
    let opts = crate::runtime::BindOptions::new(
        impromptu_cos::COS_NAMESPACE,
        impromptu_core::pkg::TrustRing::Ring1a,
    )
    .with_coordinator(true)
    .with_emit_allow(vec!["cos.*".to_string(), "inbox:cos:*".to_string()]);
    let mut created: Option<std::sync::Arc<impromptu_cos::CosProtocol>> = None;
    let bound = binder.bind_with_store(opts, |injected_store| {
        let proto =
            impromptu_cos::CosProtocol::new(injected_store, config).map_err(|e| e.to_string())?;
        #[cfg(feature = "pkg-store")]
        let proto = proto.with_approval_verifier(std::sync::Arc::new(
            impromptu_store::command_approval::StoreOneWayApprovalVerifier,
        ));
        let proto = std::sync::Arc::new(proto);
        proto.engine().ensure_tables().map_err(|e| e.to_string())?;
        created = Some(std::sync::Arc::clone(&proto));
        Ok(proto as std::sync::Arc<dyn impromptu_core::protocol::Protocol>)
    })?;
    let protocol = created.ok_or_else(|| "CosProtocol factory did not produce instance".to_string())?;
    Ok(Some(BoundCosProtocol { bound, protocol }))
}

/// Reconciles `packages/cos` `cos.toml` sidecars (when `cos` is enabled) and
/// atomically pauses any `cos:managed` triggers (and armed `cos_timers` rows)
/// owned by disabled/invalid/uninstalled packages or when `cos` is disabled.
///
/// When `cos` is disabled and no `cos:managed` triggers or armed `cos_timers`
/// exist, performs zero DDL and zero Store writes.
pub fn sync_cos_for_config(
    store: &dyn impromptu_core::state::StoreBackend,
    cfg_path: Option<&Path>,
    actor: &str,
) -> Result<CosSyncSummary, String> {
    #[cfg(feature = "pkg-cos")]
    {
        use impromptu_core::pkg::{parse_package_manifest_str, TrustRing, PACKAGE_MANIFEST_FILE};
        let state = load_cos_config_state(cfg_path)?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        if !state.cos_enabled {
            let sweep = impromptu_cos::sweep_managed_triggers(
                store,
                actor,
                &impromptu_cos::CosSweepState::cos_disabled(),
                now_ms,
            )
            .map_err(|e| e.to_string())?;
            return Ok(CosSyncSummary {
                cos_enabled: false,
                paused_triggers: sweep.paused_triggers,
                paused_timers: sweep.paused_timers,
                writes_performed: sweep.writes_performed,
                ..CosSyncSummary::default()
            });
        }

        let lock =
            crate::pkg::read_lockfile(&state.paths.lockfile_path).map_err(|e| e.to_string())?;
        let mut seen = std::collections::BTreeSet::new();
        let mut contributors = Vec::new();
        for locked in &lock.package {
            if locked.name == impromptu_cos::COS_NAMESPACE {
                continue;
            }
            seen.insert(locked.name.clone());
            let pkg_dir = state.paths.package_dir(&locked.name);
            let default_enabled = std::fs::read_to_string(pkg_dir.join(PACKAGE_MANIFEST_FILE))
                .ok()
                .and_then(|raw| parse_package_manifest_str(&raw).ok())
                .and_then(|m| m.default_enabled)
                .unwrap_or(true);
            let enabled = state
                .pkg_cfg
                .packages
                .get(&locked.name)
                .and_then(|c| c.enabled)
                .unwrap_or(default_enabled)
                && !state.disabled_plugins.contains(&locked.name);
            let sidecar = pkg_dir.join(impromptu_cos::COS_MANIFEST_FILE);
            let verification_error = if enabled
                && locked.ring != TrustRing::Ring3b
                && std::fs::symlink_metadata(&sidecar).is_ok()
            {
                crate::pkg::verify_installed_package(&state.paths, &locked.name)
                    .err()
                    .map(|e| e.to_string())
            } else {
                None
            };
            contributors.push(impromptu_cos::ContributorSource {
                name: locked.name.clone(),
                version: locked.version.clone(),
                ring: locked.ring,
                pkg_dir: Some(pkg_dir),
                enabled,
                expected_cos_sha256: None,
                verification_error,
            });
        }

        let mut builtin_names: std::collections::BTreeSet<String> =
            OSS_BUILTIN_PLUGIN_NAMES.iter().map(|s| (*s).to_string()).collect();
        for entry in impromptu_core::plugin::inproc::registered_builtin_plugins() {
            builtin_names.insert(entry.name.to_string());
        }
        for name in builtin_names {
            if name == impromptu_cos::COS_NAMESPACE || !seen.insert(name.clone()) {
                continue;
            }
            let enabled = state
                .pkg_cfg
                .packages
                .get(&name)
                .and_then(|c| c.enabled)
                .unwrap_or(true)
                && !state.disabled_plugins.contains(&name);
            contributors.push(impromptu_cos::ContributorSource {
                name,
                version: "builtin".to_string(),
                ring: TrustRing::Ring1a,
                pkg_dir: None,
                enabled,
                expected_cos_sha256: None,
                verification_error: None,
            });
        }

        let rep =
            impromptu_cos::reconcile_catalog(store, actor, true, &contributors, now_ms)
                .map_err(|e| e.to_string())?;
        Ok(CosSyncSummary {
            cos_enabled: true,
            paused_triggers: rep.sweep.paused_triggers,
            paused_timers: rep.sweep.paused_timers,
            upserted_loops: rep.upserted_loops,
            upserted_triggers: rep.upserted_triggers,
            retired_loops: rep.retired_loops,
            retired_triggers: rep.retired_triggers,
            disabled_loops: rep.disabled_loops,
            disabled_triggers: rep.disabled_triggers,
            drifted_bindings: rep.drifted_bindings,
            paused_runs: rep.paused_runs,
            writes_performed: rep.writes_performed,
            diagnostics: rep
                .diagnostics
                .into_iter()
                .map(|d| format!("{}: {}", d.provider_pkg, d.error))
                .collect(),
        })
    }
    #[cfg(not(feature = "pkg-cos"))]
    {
        let _ = (store, cfg_path, actor);
        Ok(CosSyncSummary::default())
    }
}

/// Runs [`sync_cos_for_config`] after `imp pkg disable` when `cfg_path`
/// explicitly points at an existing SQLite Store file (no-op when unconfigured
/// or absent so offline/storeless package toggles stay instant).
pub(crate) async fn sweep_cos_on_configured_store_if_present(
    cfg_path: Option<&Path>,
) -> Result<(), String> {
    #[cfg(all(feature = "pkg-cos", feature = "pkg-store"))]
    {
        let cfg_owned = cfg_path.map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || {
            let resolved_cfg = resolve_config_path(cfg_owned.as_deref());
            let Some(cfg_existing) = resolved_cfg.as_deref().filter(|p| p.is_file()) else {
                return Ok(());
            };
            let store_cfg = impromptu_store::StoreConfig::load_from_path(Some(cfg_existing))?;
            let Some(path) = store_cfg
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_file())
            else {
                return Ok(());
            };
            let sock = std::env::var(impromptu_store::STORE_SOCKET_ENV)
                .ok()
                .and_then(|s| impromptu_core::pkg::runtime::opt_trimmed(Some(&s)))
                .map(PathBuf::from);
            let opener =
                impromptu_store::RpcStoreOpener::from_core_config(store_cfg.to_core_config())
                    .with_config_path(Some(cfg_existing))
                    .with_optional_store_socket(sock.as_deref());
            use impromptu_store::StoreOpener;
            let store = opener.open(&impromptu_store::StoreTarget::Sqlite(path))?;
            let actor = store.default_caller().principal.clone();
            let _ = sync_cos_for_config(&store, Some(cfg_existing), &actor)?;
            Ok(())
        })
        .await
        .map_err(|e| format!("cos disable sweep task failed: {e}"))?
    }
    #[cfg(not(all(feature = "pkg-cos", feature = "pkg-store")))]
    {
        let _ = cfg_path;
        Ok(())
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    any(feature = "pkg-acp", feature = "pkg-agents")
))]
const ACP_RUNTIME_ID: &str = "acp";

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
const CONTRACT_AGENT_RUNTIME_NAME: &str = "agent_runtime";

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    any(feature = "pkg-acp", feature = "pkg-agents")
))]
pub(crate) fn derived_acp_preset_binary_key(provider: &str) -> Option<&'static str> {
    match provider {
        "agy" => Some("agy_binary_path"),
        "opencode" => Some("opencode_binary_path"),
        "muse" => Some("muse_binary_path"),
        _ => None,
    }
}

/// Discovers configured/OOP plugins (from `cfg_p.or(user_cfg_p)`) plus embedded built-in
/// `[setup]` provider specs with merged config overlays applied.
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm"
))]
pub(crate) fn discover_provider_specs(
    cfg_p: Option<&Path>,
    user_cfg_p: Option<&Path>,
) -> std::collections::BTreeMap<String, (impromptu_core::plugin::PluginSpec, bool)> {
    register_oss_builtins();
    let mut by_name = std::collections::BTreeMap::new();
    if let Some(discover_cfg) = cfg_p.or(user_cfg_p) {
        let report = crate::runtime::plugin_fs::discover_config_root_and_builtin_plugins_tolerant(
            Some(discover_cfg),
            &[],
            &[],
        );
        for (spec, enabled, _) in report.plugins {
            by_name.entry(spec.name.clone()).or_insert((spec, enabled));
        }
    }
    let mut entries: Vec<(impromptu_core::plugin::PluginSpec, bool)> =
        by_name.into_values().collect();
    impromptu_services::plugin_setup::append_builtin_setup_entries(
        &mut entries,
        &[],
        cfg_p,
        user_cfg_p,
        &std::collections::BTreeSet::new(),
    );
    entries
        .into_iter()
        .map(|(spec, enabled)| (spec.name.clone(), (spec, enabled)))
        .collect()
}

/// Translates `[plugins.<provider>]` for `acp` or a derived ACP preset (`agy`, `opencode`,
/// `muse`) into an `AcpRuntimeConfig`-compatible JSON object without leaking policy or
/// preset-only `model`/`binary_path` keys into `deny_unknown_fields`.
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    any(feature = "pkg-acp", feature = "pkg-agents")
))]
fn translate_acp_provider_config(
    provider: &str,
    spec: &impromptu_core::plugin::PluginSpec,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    use impromptu_core::plugin::PLUGIN_POLICY_KEYS;
    let mut merged = serde_json::Map::new();
    for layer in [
        Some(&spec.config),
        spec.group_configs.get(provider).map(|g| &g.config),
    ] {
        match layer {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::Object(obj)) => {
                for (k, v) in obj {
                    if !PLUGIN_POLICY_KEYS.contains(&k.as_str()) {
                        merged.insert(k.clone(), v.clone());
                    }
                }
            }
            Some(_) => return Err(format!("plugins.{provider}: expected table/object")),
        }
    }
    if let Some(bin_key) = derived_acp_preset_binary_key(provider) {
        let has_preset = merged
            .get("preset")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !has_preset {
            merged.insert(
                "preset".to_string(),
                serde_json::Value::String(provider.to_string()),
            );
        }
        if let Some(bp) = merged.remove("binary_path") {
            if !bp.is_null() {
                merged.entry(bin_key.to_string()).or_insert(bp);
            }
        }
        merged.remove("model");
        merged.remove("default_model");
    }
    Ok(merged)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    any(feature = "pkg-acp", feature = "pkg-agents")
))]
fn resolve_provider_scoped_secrets(
    provider: &str,
    spec: &impromptu_core::plugin::PluginSpec,
    secret_store: &impromptu_services::secrets::SecretStore,
) -> Result<Vec<impromptu_core::redact::ScopedSecretEnv>, String> {
    let Some(ref setup) = spec.setup else {
        return Ok(Vec::new());
    };
    if setup.secrets.is_empty() {
        return Ok(Vec::new());
    }
    secret_store
        .resolve_scoped_env_for_plugin(provider, setup)
        .map_err(|err| {
            format!(
                "plugin '{provider}' secret resolution failed: {}",
                impromptu_core::redact::redact_secrets(&err)
            )
        })
}

/// Evaluates `agent_runtime/auth_status` directly against the embedded `acp` runtime for
/// `acp` and its derived presets (`agy`, `opencode`, `muse`) when `HostSetupProbe` has no
/// live RPC probe attached. Returns `None` for non-ACP plugins and custom-`command` Generic ACP.
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm"
))]
pub(crate) fn probe_builtin_agent_runtime_auth(
    spec: &impromptu_core::plugin::PluginSpec,
    secret_store: &impromptu_services::secrets::SecretStore,
) -> Option<impromptu_services::plugin_setup::AuthProbeOutcome> {
    #[cfg(not(feature = "pkg-acp"))]
    {
        let _ = (spec, secret_store);
        None
    }
    #[cfg(feature = "pkg-acp")]
    {
        use impromptu_services::plugin_setup::AuthProbeOutcome;
        let provider = spec.name.as_str();
        if provider != ACP_RUNTIME_ID && derived_acp_preset_binary_key(provider).is_none() {
            return None;
        }
        let cfg_map = match translate_acp_provider_config(provider, spec) {
            Ok(m) => m,
            Err(e) => return Some(AuthProbeOutcome::Error(e)),
        };
        if provider == ACP_RUNTIME_ID
            && cfg_map
                .get("command")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        {
            return None;
        }
        let secrets = match resolve_provider_scoped_secrets(provider, spec, secret_store) {
            Ok(s) => s,
            Err(e) => return Some(AuthProbeOutcome::Error(e)),
        };
        let rt = match impromptu_acp::AcpRuntime::new()
            .and_then(|r| r.with_scoped_secrets(secrets))
        {
            Ok(r) => r,
            Err(e) => return Some(AuthProbeOutcome::Error(e)),
        };
        let cfg_val = serde_json::Value::Object(cfg_map.clone());
        if let Err(e) = rt.apply_config_value(&cfg_val, &format!("plugins.{provider}")) {
            return Some(AuthProbeOutcome::Error(e));
        }
        let setup =
            match impromptu_acp::manifest_setup_from_toml(impromptu_acp::ACP_PLUGIN_TOML) {
                Ok(s) => s,
                Err(e) => return Some(AuthProbeOutcome::Error(e)),
            };
        let report = rt.setup_report(&setup, &rt.search_dirs());
        if let Some(preset) = cfg_map
            .get("preset")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(ps) = report.presets.iter().find(|p| {
                p.preset == preset
                    && p.installed
                    && p.mode != "none"
                    && (p.cli_authenticated || p.mode == "enterprise")
            }) {
                return Some(AuthProbeOutcome::Authenticated {
                    detail: Some(format!("{preset} ({})", ps.mode)),
                });
            }
            return Some(AuthProbeOutcome::Unauthenticated { detail: report.detail });
        }
        if report.state == impromptu_acp::AcpSetupState::Ready {
            Some(AuthProbeOutcome::Authenticated { detail: Some(report.mode) })
        } else {
            Some(AuthProbeOutcome::Unauthenticated { detail: report.detail })
        }
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
const AGENT_RUNTIME_RPC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
const AGENT_RUNTIME_SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_millis(800);
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
const AGENT_RUNTIME_TERM_GRACE: std::time::Duration = std::time::Duration::from_millis(1200);
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
const STANDING_LEAD_READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
const STANDING_LEAD_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
const STANDING_LEAD_CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
fn config_parent_dir(cfg_path: Option<&Path>) -> Option<PathBuf> {
    cfg_path
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
struct SwarmMcpWaitingHandler(Arc<impromptu_store::Store>);

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
#[async_trait::async_trait]
impl impromptu_agents::McpWaitingHandler for SwarmMcpWaitingHandler {
    async fn plan_initial_waits(
        &self,
        caller: &impromptu_store::Caller,
        node_id: &str,
        targets: &[String],
    ) -> Result<impromptu_agents::PlannedWaitOps, String> {
        let store = Arc::clone(&self.0);
        let req = serde_json::json!({
            "op": "plan_initial",
            "caller": caller.principal,
            "node_id": node_id,
            "targets": targets,
        });
        let val = tokio::task::spawn_blocking(move || {
            impromptu_swarm::waiting::handle_agent_waiting_rpc(store.as_ref(), req)
        })
        .await
        .map_err(|e| format!("waiting plan task failed: {e}"))??;
        serde_json::from_value(val).map_err(|e| e.to_string())
    }

    async fn set_waiting_on(
        &self,
        _store: &Arc<dyn impromptu_store::StoreBackend>,
        caller: &impromptu_store::Caller,
        request: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let store = Arc::clone(&self.0);
        let req = serde_json::json!({
            "op": "set",
            "caller": caller.principal,
            "request": request,
        });
        tokio::task::spawn_blocking(move || {
            impromptu_swarm::waiting::handle_agent_waiting_rpc(store.as_ref(), req)
        })
        .await
        .map_err(|e| format!("waiting set task failed: {e}"))?
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
struct PreparedRuntimeSpawn {
    runtime_id: String,
    spec: impromptu_core::plugin::PluginSpec,
    config_override: Option<serde_json::Value>,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
fn prepare_runtime_spawn_spec(
    provider: &str,
    spec: &impromptu_core::plugin::PluginSpec,
    secret_store: &impromptu_services::secrets::SecretStore,
) -> Result<PreparedRuntimeSpawn, String> {
    let scoped_secrets = resolve_provider_scoped_secrets(provider, spec, secret_store)?;
    let is_derived_acp = derived_acp_preset_binary_key(provider).is_some();
    if is_derived_acp || provider == ACP_RUNTIME_ID {
        let mut cfg_map = translate_acp_provider_config(provider, spec)?;
        #[cfg(feature = "pkg-acp")]
        if provider == ACP_RUNTIME_ID {
            let has_preset = cfg_map
                .get("preset")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_command = cfg_map
                .get("command")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_preset && !has_command {
                let probe_secrets =
                    resolve_provider_scoped_secrets(provider, spec, secret_store)?;
                let rt = impromptu_acp::AcpRuntime::new()?.with_scoped_secrets(probe_secrets)?;
                rt.apply_config_value(
                    &serde_json::Value::Object(cfg_map.clone()),
                    "plugins.acp",
                )?;
                let setup =
                    impromptu_acp::manifest_setup_from_toml(impromptu_acp::ACP_PLUGIN_TOML)?;
                let report = rt.setup_report(&setup, &rt.search_dirs());
                if let Some(chosen) = report
                    .presets
                    .iter()
                    .find(|p| p.installed && p.mode != "none")
                    .or_else(|| report.presets.iter().find(|p| p.installed))
                {
                    cfg_map.insert(
                        "preset".to_string(),
                        serde_json::Value::String(chosen.preset.clone()),
                    );
                }
            }
        }
        let cfg_val = serde_json::Value::Object(cfg_map);
        let mut spawn_spec = spec.clone();
        spawn_spec.name = ACP_RUNTIME_ID.to_string();
        spawn_spec.config = cfg_val.clone();
        spawn_spec.group_configs.clear();
        spawn_spec.group_config_error = None;
        if is_derived_acp {
            spawn_spec.groups.clear();
            spawn_spec.config_schema = None;
        }
        spawn_spec.scoped_secrets = scoped_secrets;
        return Ok(PreparedRuntimeSpawn {
            runtime_id: ACP_RUNTIME_ID.to_string(),
            spec: spawn_spec,
            config_override: Some(cfg_val),
        });
    }
    let mut spawn_spec = spec.clone();
    spawn_spec.scoped_secrets = scoped_secrets;
    Ok(PreparedRuntimeSpawn {
        runtime_id: provider.to_string(),
        spec: spawn_spec,
        config_override: None,
    })
}

/// Lightweight `core::rpc` v1 host managing embedded and OOP `[contracts] agent_runtime = 1`
/// plugin handles for [`impromptu_agents::AgentCoordinator`], forwarding `agent.event`
/// notifications and reaping every child cleanly on [`Self::shutdown`].
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
struct BuiltinAgentRuntimeHost {
    handles: std::sync::Mutex<
        std::collections::BTreeMap<String, Arc<impromptu_core::plugin::PluginChildHandle>>,
    >,
    closed: std::sync::atomic::AtomicBool,
    session_opens_ok: std::sync::atomic::AtomicU64,
    session_opens_err: std::sync::atomic::AtomicU64,
    session_opens_inflight: std::sync::atomic::AtomicU64,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
impl BuiltinAgentRuntimeHost {
    fn new() -> Self {
        Self {
            handles: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            closed: std::sync::atomic::AtomicBool::new(false),
            session_opens_ok: std::sync::atomic::AtomicU64::new(0),
            session_opens_err: std::sync::atomic::AtomicU64::new(0),
            session_opens_inflight: std::sync::atomic::AtomicU64::new(0),
        }
    }

    async fn spawn_runtime(
        &self,
        provider: &str,
        spec: &impromptu_core::plugin::PluginSpec,
        event_router: &impromptu_agents::AgentEventRouter,
        agent_id: &str,
    ) -> Result<(String, Option<serde_json::Value>), String> {
        use impromptu_core::plugin::{spawn_register_and_filter, EmitInbox, HostBridges};
        use std::sync::atomic::Ordering;

        if self.closed.load(Ordering::Acquire) {
            return Err("agent runtime host is shutting down".to_string());
        }
        let provider_owned = provider.to_string();
        let spec_owned = spec.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            let secret_store = impromptu_services::secrets::SecretStore::default_host();
            let _ = secret_store.warm_redaction_registry();
            prepare_runtime_spawn_spec(&provider_owned, &spec_owned, &secret_store)
        })
        .await
        .map_err(|e| format!("prepare runtime '{provider}' task failed: {e}"))??;

        let runtime_id = prepared.runtime_id;
        let expected_rid = runtime_id.clone();
        let router = event_router.clone();
        let bridges = HostBridges {
            store: None,
            emit_router: None,
            extra_rpcs: Some(Arc::new(move |reg, _spec| {
                let router = router.clone();
                let expected_rid = expected_rid.clone();
                reg.register_notify(
                    impromptu_agents::wire::NOTIFY_AGENT_EVENT.to_string(),
                    move |params: serde_json::Value| {
                        let router = router.clone();
                        let expected_rid = expected_rid.clone();
                        async move {
                            let claimed =
                                params.get("runtime_id").and_then(serde_json::Value::as_str);
                            if claimed != Some(expected_rid.as_str()) {
                                return Ok(());
                            }
                            if let Err(err) = router.dispatch_value(params).await {
                                eprintln!(
                                    "[plugin:{expected_rid}] ignored agent.event: {}",
                                    impromptu_core::redact::redact_secrets(&err)
                                );
                            }
                            Ok(())
                        }
                    },
                )?;
                Ok(())
            })),
            validate_hello: None,
        };
        let prep = spawn_register_and_filter(
            prepared.spec,
            agent_id,
            EmitInbox::default(),
            bridges,
            Some((AGENT_RUNTIME_SHUTDOWN_GRACE, AGENT_RUNTIME_TERM_GRACE)),
            |_| Ok(()),
        )
        .await?;
        let handle = prep
            .handle
            .ok_or_else(|| format!("agent runtime '{provider}' returned no plugin handle"))?;
        let (replaced, reject_new) = {
            let mut guard = impromptu_core::lock_or_recover(&self.handles);
            if self.closed.load(Ordering::Acquire) {
                (None, true)
            } else {
                (guard.insert(runtime_id.clone(), Arc::clone(&handle)), false)
            }
        };
        if reject_new {
            handle
                .shutdown_with_timeouts(
                    "host_shutdown",
                    AGENT_RUNTIME_SHUTDOWN_GRACE,
                    AGENT_RUNTIME_TERM_GRACE,
                )
                .await;
            return Err("agent runtime host is shutting down".to_string());
        }
        if let Some(old) = replaced {
            old.shutdown_with_timeouts(
                "runtime_replaced",
                AGENT_RUNTIME_SHUTDOWN_GRACE,
                AGENT_RUNTIME_TERM_GRACE,
            )
            .await;
        }
        Ok((runtime_id, prepared.config_override))
    }

    fn is_runtime_alive(&self, runtime_id: &str) -> bool {
        impromptu_core::lock_or_recover(&self.handles)
            .get(runtime_id)
            .is_some_and(|h| h.is_alive())
    }

    fn runtime_exit_summary(&self, runtime_id: &str) -> String {
        impromptu_core::lock_or_recover(&self.handles)
            .get(runtime_id)
            .map_or_else(
                || format!("runtime '{runtime_id}' missing"),
                |h| h.exit_error_summary(),
            )
    }

    fn session_open_counts(&self) -> (u64, u64, u64) {
        use std::sync::atomic::Ordering;
        (
            self.session_opens_ok.load(Ordering::Acquire),
            self.session_opens_err.load(Ordering::Acquire),
            self.session_opens_inflight.load(Ordering::Acquire),
        )
    }

    async fn shutdown(&self) {
        let handles: Vec<Arc<impromptu_core::plugin::PluginChildHandle>> = {
            let mut guard = impromptu_core::lock_or_recover(&self.handles);
            self.closed.store(true, std::sync::atomic::Ordering::Release);
            std::mem::take(&mut *guard).into_values().collect()
        };
        for handle in handles {
            handle
                .shutdown_with_timeouts(
                    "host_shutdown",
                    AGENT_RUNTIME_SHUTDOWN_GRACE,
                    AGENT_RUNTIME_TERM_GRACE,
                )
                .await;
        }
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
#[async_trait::async_trait]
impl impromptu_agents::RpcAgentRuntimeCaller for BuiltinAgentRuntimeHost {
    async fn call_runtime_rpc(
        &self,
        plugin_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        use std::sync::atomic::Ordering;
        let handle = impromptu_core::lock_or_recover(&self.handles)
            .get(plugin_id)
            .cloned()
            .ok_or_else(|| format!("agent runtime '{plugin_id}' is not running"))?;
        let is_open = method == impromptu_agents::wire::METHOD_RUNTIME_SESSION_OPEN;
        if is_open {
            self.session_opens_inflight.fetch_add(1, Ordering::AcqRel);
        }
        let res = handle
            .call_raw(method, params, Some(AGENT_RUNTIME_RPC_TIMEOUT))
            .await;
        if is_open {
            if res.is_ok() {
                self.session_opens_ok.fetch_add(1, Ordering::AcqRel);
            } else {
                self.session_opens_err.fetch_add(1, Ordering::AcqRel);
            }
            self.session_opens_inflight.fetch_sub(1, Ordering::AcqRel);
        }
        res
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents",
    feature = "pkg-turn"
))]
async fn sync_enabled_agent_runtimes(
    host: &Arc<BuiltinAgentRuntimeHost>,
    coordinator: &Arc<impromptu_agents::AgentCoordinator>,
    cfg_path: Option<&Path>,
    agent_id: &str,
    shutdown: &tokio_util::sync::CancellationToken,
) {
    let cfg_owned = cfg_path.filter(|p| p.is_file()).map(Path::to_path_buf);
    let discovered = match tokio::task::spawn_blocking(move || {
        let cfg_p = cfg_owned.as_deref();
        let specs = discover_provider_specs(cfg_p, None);
        let root = impromptu_services::plugin_setup::load_merged_config_root(cfg_p, None);
        (specs, root)
    })
    .await
    {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("[imp agent] agent runtime discovery task failed: {err}");
            return;
        }
    };
    let (specs, root_res) = discovered;
    let mut selected: Vec<(String, impromptu_core::plugin::PluginSpec)> = Vec::new();
    let mut fallback_acp: Option<(String, impromptu_core::plugin::PluginSpec)> = None;
    let mut has_direct_acp = false;
    for (name, (spec, enabled)) in specs {
        if !enabled || !spec.contracts.contains_key(CONTRACT_AGENT_RUNTIME_NAME) {
            continue;
        }
        if derived_acp_preset_binary_key(&name).is_some() {
            if fallback_acp.is_none() {
                fallback_acp = Some((name, spec));
            }
            continue;
        }
        if name == ACP_RUNTIME_ID {
            has_direct_acp = true;
        }
        selected.push((name, spec));
    }
    if !has_direct_acp {
        if let Some(entry) = fallback_acp {
            selected.push(entry);
        }
    }
    if selected.is_empty() || shutdown.is_cancelled() {
        return;
    }
    let mut runtime_ids = Vec::with_capacity(selected.len());
    let mut overrides = std::collections::BTreeMap::new();
    for (provider, spec) in selected {
        if shutdown.is_cancelled() {
            return;
        }
        match host
            .spawn_runtime(&provider, &spec, coordinator.event_router(), agent_id)
            .await
        {
            Ok((rid, cfg_ov)) => {
                if let Some(ov) = cfg_ov {
                    overrides.insert(rid.clone(), ov);
                }
                runtime_ids.push(rid);
            }
            Err(err) => {
                eprintln!(
                    "[imp agent] failed to start agent runtime '{provider}': {}",
                    impromptu_core::redact::redact_secrets(&err)
                );
            }
        }
    }
    if runtime_ids.is_empty() || shutdown.is_cancelled() {
        return;
    }
    let caller: Arc<dyn impromptu_agents::RpcAgentRuntimeCaller> = host.clone();
    let warnings = coordinator.sync_rpc_runtimes(&runtime_ids, caller).await;
    for w in warnings {
        eprintln!("[imp agent] agent runtime sync: {}", impromptu_core::redact::redact_secrets(&w));
    }
    if let Ok(Some(root)) = root_res {
        if let Ok(mut cfg) =
            impromptu_agents::AgentsConfigSet::from_root_value(&serde_json::Value::Object(root))
        {
            for (rid, ov) in overrides {
                cfg.plugin_enabled.insert(rid.clone(), true);
                cfg.plugin_configs.insert(rid, ov);
            }
            let reg = coordinator.registry();
            cfg.agents
                .retain(|_, prof| !prof.enabled || reg.runtime(&prof.runtime).is_some());
            if cfg.coordinator.default_agent.as_deref().is_some_and(|def| {
                !cfg.agents.contains_key(def) && reg.runtime(def).is_none()
            }) {
                cfg.coordinator.default_agent = None;
            }
            // `LeadSupervisor` owns the dedicated standing `lead` child (with host-authorized
            // `delegated_tags`); do not auto-deploy `agent:lead` over the HTTP peer session.
            cfg.deployments.clear();
            if let Err(err) = coordinator.apply_config(cfg) {
                eprintln!(
                    "[imp agent] agent runtime config warning: {}",
                    impromptu_core::redact::redact_secrets(&err.to_string())
                );
            }
        }
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
fn normalize_runtime_model(provider: &str, raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .strip_prefix(provider)
        .and_then(|rest| rest.strip_prefix(['/', ':']))
        .unwrap_or(trimmed)
        .trim();
    if stripped.is_empty() {
        return None;
    }
    if (provider == "acp" || derived_acp_preset_binary_key(provider).is_some())
        && stripped == "default"
    {
        return None;
    }
    Some(stripped.to_string())
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
fn build_standing_lead_config(
    provider: &str,
    runtime_id: &str,
    merged_root: Option<&serde_json::Map<String, serde_json::Value>>,
    config_override: Option<serde_json::Value>,
    model_override: Option<&str>,
) -> Result<(impromptu_agents::AgentsConfigSet, Option<String>), String> {
    let mut cfg = match merged_root {
        Some(root) => {
            impromptu_agents::AgentsConfigSet::from_root_value(&serde_json::Value::Object(
                root.clone(),
            ))
            .map_err(|e| e.to_string())?
        }
        None => impromptu_agents::AgentsConfigSet::default(),
    };
    cfg.plugin_enabled.insert(runtime_id.to_string(), true);
    if let Some(ov) = config_override {
        cfg.plugin_configs.insert(runtime_id.to_string(), ov);
    }
    let cfg_model = merged_root.and_then(|root| {
        let tbl = root.get("plugins")?.get(provider)?;
        tbl.get("default_model")
            .or_else(|| tbl.get("model"))
            .and_then(serde_json::Value::as_str)
    });
    let raw_model = model_override
        .or(cfg_model)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let fallback_default = impromptu_services::plugin_setup::default_provider_model(provider);
    let normalized_model =
        normalize_runtime_model(provider, raw_model.or(fallback_default.as_deref()));
    let allowed_caps = cfg.coordinator.allowed_mcp_capabilities.clone();

    cfg.agents.retain(|aid, prof| {
        prof.runtime == runtime_id || (aid == "lead" && prof.runtime == provider)
    });
    // Default standing `lead` to `two_way = allow` so loopback MCP coordination tools
    // (`store_reply`, `set_waiting_on`, `task_create`, `task_update`) never deadlock on an
    // Inbox approval while replying, while keeping `one_way` gated on `ask`. Native shell,
    // file-edit, memory-write, permission-grant, and opaque ACP tools are gated by default
    // inside `InboxBroker` (`KNOWN_SHELL_TOOL_NAMES` / `KNOWN_DEFAULT_GATED_TOOL_NAMES`) so
    // durable human `Allow` rules, session grants, and opt-in Turbo (`auto_allow_all`) take
    // effect immediately without a restart. Explicit `[agents.lead.tool_policy]` overrides
    // (including `always_ask_tools`, which always prompts even in Turbo) always win.
    let default_lead_tool_policy = || impromptu_agents::wire::AgentToolPolicy {
        read_only: impromptu_agents::wire::PolicyAction::Allow,
        two_way: impromptu_agents::wire::PolicyAction::Allow,
        one_way: impromptu_agents::wire::PolicyAction::Ask,
        ..Default::default()
    };
    let lead_agent_id = if let Some(prof) = cfg.agents.get_mut("lead") {
        prof.runtime = runtime_id.to_string();
        prof.enabled = true;
        if raw_model.is_some() || prof.model.is_none() {
            prof.model.clone_from(&normalized_model);
        }
        if prof.mcp_capabilities.is_none() {
            prof.mcp_capabilities = Some(allowed_caps);
        }
        if prof.tool_policy.is_none() {
            prof.tool_policy = Some(default_lead_tool_policy());
        }
        "lead".to_string()
    } else {
        let aid = format!("lead-{provider}");
        cfg.agents.insert(
            aid.clone(),
            impromptu_agents::AgentProfileConfig {
                runtime: runtime_id.to_string(),
                enabled: true,
                display_name: Some("Lead".to_string()),
                model: normalized_model.clone(),
                mcp_capabilities: Some(allowed_caps),
                isolation: Some(impromptu_agents::wire::SessionIsolation::Shared),
                tool_policy: Some(default_lead_tool_policy()),
                ..Default::default()
            },
        );
        aid
    };
    if cfg
        .coordinator
        .default_agent
        .as_deref()
        .is_some_and(|def| !cfg.agents.contains_key(def) && def != runtime_id)
    {
        cfg.coordinator.default_agent = None;
    }
    let effective_model = raw_model
        .or_else(|| cfg.agents.get(&lead_agent_id).and_then(|p| p.model.as_deref()))
        .and_then(|m| {
            impromptu_services::plugin_setup::canonicalize_provider_model_id(provider, m).ok()
        })
        .or(fallback_default)
        .or_else(|| cfg.agents.get(&lead_agent_id).and_then(|p| p.model.clone()));

    let deploy = match cfg.deployments.remove("lead") {
        Some(mut existing)
            if existing.principal == "lead" && cfg.agents.contains_key(&existing.agent_id) =>
        {
            if !existing.handles.iter().any(|h| h == "role:lead") {
                existing.handles.push("role:lead".to_string());
            }
            existing
        }
        _ => impromptu_agents::StandingDeployConfig {
            name: "lead".to_string(),
            agent_id: lead_agent_id,
            principal: "lead".to_string(),
            handles: vec!["role:lead".to_string(), "type:lead".to_string()],
            leads: Vec::new(),
            cwd: None,
            restart: impromptu_agents::StandingRestartPolicy::default(),
            stop_grace_secs: Some(3),
            max_consecutive_failures: None,
        },
    };
    cfg.deployments.clear();
    cfg.deployments.insert("lead".to_string(), deploy);
    Ok((cfg, effective_model))
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
fn stamp_lead_actor_runtime(
    store: &impromptu_store::Store,
    pid: u32,
    canonical_model: Option<&str>,
) -> Result<(), String> {
    use impromptu_store::{Caller, CommitError, CommitOp, Precondition};
    let caller = Caller::agent("lead")?;
    for _ in 0..8 {
        let Some(node) = store.node_get("agent:lead")?.filter(|n| !n.deleted) else {
            return Err("standing lead actor 'agent:lead' missing after startup".to_string());
        };
        let mut body = match node.body {
            serde_json::Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        if let Some(model) = canonical_model.map(str::trim).filter(|s| !s.is_empty()) {
            let spec = body
                .entry("spec".to_string())
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            if !spec.is_object() {
                *spec = serde_json::Value::Object(serde_json::Map::new());
            }
            if let Some(obj) = spec.as_object_mut() {
                obj.insert("model".to_string(), serde_json::json!(model));
            }
            if body.contains_key("model") {
                body.insert("model".to_string(), serde_json::json!(model));
            }
        }
        let meta = body
            .entry("meta".to_string())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if !meta.is_object() {
            *meta = serde_json::Value::Object(serde_json::Map::new());
        }
        if let Some(obj) = meta.as_object_mut() {
            obj.insert("pid".to_string(), serde_json::json!(pid));
            if let Some(model) = canonical_model.map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("model".to_string(), serde_json::json!(model));
            }
        }
        // Empty `tags` preserves existing tags (including `role:lead`) on `PutNode`.
        let res = store.commit_as(
            &caller,
            &[Precondition::NodeVersion {
                id: "agent:lead".to_string(),
                expected: node.version,
            }],
            &[CommitOp::PutNode {
                id: Some("agent:lead".to_string()),
                tags: Vec::new(),
                owner: node.owner,
                body: serde_json::Value::Object(body),
            }],
        );
        match res {
            Ok(_) => return Ok(()),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(format!("failed to record agent:lead pid: {e}")),
        }
    }
    Err("CAS contention recording agent:lead pid".to_string())
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
fn cfg_file_stamp(p: &Path) -> Option<(Option<std::time::SystemTime>, u64)> {
    std::fs::metadata(p)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| (m.modified().ok(), m.len()))
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
async fn reload_coordinator_permission_policy(
    wp: &Path,
    last_stamp: &mut Option<(Option<std::time::SystemTime>, u64)>,
    coordinator: &impromptu_agents::AgentCoordinator,
    label: &str,
) {
    let next_stamp = cfg_file_stamp(wp);
    if next_stamp == *last_stamp {
        return;
    }
    *last_stamp = next_stamp;
    let wp_c = wp.to_path_buf();
    let reloaded = tokio::task::spawn_blocking(move || {
        let p = wp_c.is_file().then_some(wp_c.as_path());
        let root = impromptu_services::plugin_setup::load_merged_config_root(p, None)?;
        let parsed = match root {
            Some(map) => {
                impromptu_agents::AgentsConfigSet::from_root_value(&serde_json::Value::Object(map))
                    .map_err(|e| e.to_string())?
            }
            None => impromptu_agents::AgentsConfigSet::default(),
        };
        Ok::<_, String>((
            parsed.coordinator.permission_policy,
            parsed.coordinator.default_interaction_timeout_ms,
        ))
    })
    .await;
    match reloaded {
        Ok(Ok((perm_policy, timeout_ms))) => {
            let inbox = coordinator.inbox_broker();
            inbox.set_permission_policy(perm_policy);
            inbox.set_default_timeout_ms(timeout_ms);
        }
        Ok(Err(err)) => {
            eprintln!(
                "[{label}] ignoring invalid config reload: {}",
                impromptu_core::redact::redact_secrets(&err)
            );
        }
        Err(_) => {}
    }
}

/// Runs a dedicated supervised `agent:lead` process backed by an `agent_runtime = 1` provider
/// (`claude`, `codex`, `acp`, or derived `agy`/`opencode`/`muse`) against the host-opened local
/// SQLite store so `StandingSupervisor` can register `role:lead` via `delegated_tags` and shut
/// down every runtime child cleanly on `SIGTERM`/`SIGINT`.
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
pub(crate) async fn run_supervised_standing_lead(
    provider: &str,
    store_path: &Path,
    cfg_path: Option<&Path>,
    model_override: Option<&str>,
    output_format: crate::cli::OutputFormat,
) -> Result<(), String> {
    use std::io::Write as _;
    // Arm SIGINT/SIGTERM synchronously before opening the runtime or printing `app.start`.
    let sig_fut = crate::runtime::wait_shutdown_signal();
    tokio::pin!(sig_fut);

    let cfg_owned = cfg_path.filter(|p| p.is_file()).map(Path::to_path_buf);
    let provider_owned = provider.to_string();
    let cfg_for_load = cfg_owned.clone();
    let (spec, merged_root) = tokio::task::spawn_blocking(move || {
        let cfg_p = cfg_for_load.as_deref();
        let root = impromptu_services::plugin_setup::load_merged_config_root(cfg_p, None)?;
        let mut specs = discover_provider_specs(cfg_p, None);
        let (spec, enabled) = specs
            .remove(&provider_owned)
            .ok_or_else(|| format!("unknown agent_runtime provider '{provider_owned}'"))?;
        if !spec.contracts.contains_key(CONTRACT_AGENT_RUNTIME_NAME) {
            return Err(format!(
                "provider '{provider_owned}' does not declare [contracts] agent_runtime"
            ));
        }
        if !enabled {
            return Err(format!("agent_runtime provider '{provider_owned}' is disabled"));
        }
        Ok::<_, String>((spec, root))
    })
    .await
    .map_err(|e| format!("load standing lead config task failed: {e}"))??;

    let store_raw = store_path.to_string_lossy().into_owned();
    let store = if crate::store_server::is_http_store_target(&store_raw) {
        let cfg_for_http = cfg_owned.clone();
        Arc::new(
            tokio::task::spawn_blocking(move || {
                crate::store_server::open_http_store_from_env_or_config(
                    &store_raw,
                    cfg_for_http.as_deref(),
                    false,
                )
            })
            .await
            .map_err(|e| format!("open standing lead HTTP store task failed: {e}"))??,
        )
    } else {
        let server_auth =
            impromptu_store::StoreServerAuth::from_env().with_config_path(cfg_owned.clone());
        let local_store = open_sqlite_http_store(store_raw, false, server_auth).await?;
        if !local_store.backend().is_remote_rpc()
            && !local_store.backend().is_distributed()
            && std::env::var_os(crate::supervise::ENV_SUPERVISOR_WAKE_ROUTER)
                .is_none_or(|v| v != "1")
        {
            // SQLite `.after` hooks run only in the committing process, and the supervised
            // standing lead omits `WakeRouter`; install `WaitingReconcile` so brokered
            // `decision.requested`/`decision.closed` commits emit `waiting:*` and `wait.*`.
            local_store.install_hook_plugin(&impromptu_swarm::WaitingReconcile)?;
        }
        Arc::new(local_store)
    };
    let store_for_coord = Arc::clone(&store);
    let coordinator = tokio::task::spawn_blocking(move || {
        let caller = impromptu_store::Caller::agent("lead")?;
        impromptu_agents::AgentCoordinator::new(store_for_coord, caller).map(Arc::new)
    })
    .await
    .map_err(|e| format!("init AgentCoordinator task failed: {e}"))??;
    coordinator.set_waiting_handler(Arc::new(SwarmMcpWaitingHandler(Arc::clone(&store))));

    let host = Arc::new(BuiltinAgentRuntimeHost::new());
    let (runtime_id, config_override) = host
        .spawn_runtime(provider, &spec, coordinator.event_router(), "lead")
        .await?;

    let caller: Arc<dyn impromptu_agents::RpcAgentRuntimeCaller> = host.clone();
    let sync_warnings = coordinator
        .sync_rpc_runtimes(std::slice::from_ref(&runtime_id), caller)
        .await;
    if coordinator.registry().runtime(&runtime_id).is_none() {
        host.shutdown().await;
        let detail = if sync_warnings.is_empty() {
            "runtime did not register".to_string()
        } else {
            sync_warnings.join("; ")
        };
        return Err(format!(
            "failed to register agent runtime '{provider}' ({runtime_id}): {}",
            impromptu_core::redact::redact_secrets(&detail)
        ));
    }

    let (cfg_set, effective_model) = match build_standing_lead_config(
        provider,
        &runtime_id,
        merged_root.as_ref(),
        config_override,
        model_override,
    ) {
        Ok(pair) => pair,
        Err(err) => {
            host.shutdown().await;
            return Err(err);
        }
    };
    let deployments = cfg_set.deployments.clone();
    if let Err(err) = coordinator.apply_config(cfg_set) {
        host.shutdown().await;
        return Err(format!("invalid standing lead config for '{provider}': {err}"));
    }

    let default_cwd = std::env::current_dir().ok().or_else(|| {
        let dir = impromptu_core::config::state_dir();
        let _ = std::fs::create_dir_all(&dir);
        Some(dir)
    });
    let standing = impromptu_agents::StandingSupervisor::new(
        Arc::clone(&coordinator),
        impromptu_agents::StandingSupervisorConfig {
            poll_interval: STANDING_LEAD_POLL_INTERVAL,
            close_timeout: STANDING_LEAD_CLOSE_TIMEOUT,
            default_cwd,
            config_dir: config_parent_dir(cfg_owned.as_deref()),
            ..Default::default()
        },
    );
    let wake_loop = coordinator.spawn_cron_wake_loop(std::time::Duration::from_secs(2));
    let rec_warnings = standing.reconcile(&deployments).await;

    let run_result: Result<(), String> = async {
        if standing.statuses().is_empty() {
            let detail = if rec_warnings.is_empty() {
                "no standing deployment started".to_string()
            } else {
                rec_warnings.join("; ")
            };
            return Err(format!("standing lead '{provider}' failed to deploy: {detail}"));
        }

        let deadline = std::time::Instant::now() + STANDING_LEAD_READY_TIMEOUT;
        let mut ready_tick = tokio::time::interval(std::time::Duration::from_millis(25));
        ready_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let ready_session = loop {
            tokio::select! {
                biased;
                () = &mut sig_fut => return Ok(()),
                _ = ready_tick.tick() => {
                    if !host.is_runtime_alive(&runtime_id) {
                        return Err(format!(
                            "agent runtime '{provider}' exited during startup: {}",
                            impromptu_core::redact::redact_secrets(&host.runtime_exit_summary(&runtime_id))
                        ));
                    }
                    let (opens_ok, opens_err, opens_inflight) = host.session_open_counts();
                    let status = standing.statuses().into_iter().next();
                    if let Some(ref st) = status {
                        if st.manually_stopped {
                            break st.session_id.clone();
                        }
                        if opens_ok > 0
                            && st.session_id.is_some()
                            && st.runtime_session_id.is_some()
                            && !st.retry_blocked
                        {
                            break st.session_id.clone();
                        }
                        if st.retry_blocked
                            || (opens_err > 0
                                && opens_ok == 0
                                && opens_inflight == 0
                                && st.consecutive_failures > 0)
                        {
                            let diag = st
                                .last_diagnostic
                                .as_deref()
                                .unwrap_or("session open failed");
                            return Err(format!(
                                "standing lead '{provider}' failed to open session: {}",
                                impromptu_core::redact::redact_secrets(diag)
                            ));
                        }
                    }
                    if std::time::Instant::now() >= deadline {
                        let diag = status
                            .and_then(|s| s.last_diagnostic)
                            .unwrap_or_else(|| "waiting for session_open".to_string());
                        return Err(format!(
                            "timed out starting standing lead '{provider}': {}",
                            impromptu_core::redact::redact_secrets(&diag)
                        ));
                    }
                }
            }
        };

        let pid = std::process::id();
        let store_for_pid = Arc::clone(&store);
        let model_for_stamp = effective_model.clone();
        tokio::task::spawn_blocking(move || {
            stamp_lead_actor_runtime(&store_for_pid, pid, model_for_stamp.as_deref())
        })
        .await
        .map_err(|e| format!("stamp agent:lead pid task failed: {e}"))??;

        match output_format {
            crate::cli::OutputFormat::Json | crate::cli::OutputFormat::Jsonl => {
                println!(
                    "{}",
                    serde_json::json!({
                        "event": "app.start",
                        "principal": "lead",
                        "role": "lead",
                        "provider": provider,
                        "runtime": runtime_id,
                        "model": effective_model,
                        "session_id": ready_session,
                        "pid": pid,
                    })
                );
            }
            crate::cli::OutputFormat::Text => {
                println!("standing lead ready (provider={provider}, runtime={runtime_id}, pid={pid})");
            }
        }
        let _ = std::io::stdout().flush();

        let cfg_watch_path = cfg_path.map(Path::to_path_buf);
        let mut last_cfg_stamp = cfg_watch_path.as_deref().and_then(cfg_file_stamp);
        let mut last_cfg_check = std::time::Instant::now();
        let mut health = tokio::time::interval(std::time::Duration::from_millis(250));
        health.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = &mut sig_fut => return Ok(()),
                _ = health.tick() => {
                    if !host.is_runtime_alive(&runtime_id) {
                        return Err(format!(
                            "agent runtime '{provider}' exited unexpectedly: {}",
                            impromptu_core::redact::redact_secrets(&host.runtime_exit_summary(&runtime_id))
                        ));
                    }
                    if let Some(ref wp) = cfg_watch_path {
                        if last_cfg_check.elapsed() >= std::time::Duration::from_secs(1) {
                            last_cfg_check = std::time::Instant::now();
                            reload_coordinator_permission_policy(
                                wp,
                                &mut last_cfg_stamp,
                                &coordinator,
                                "standing lead",
                            )
                            .await;
                        }
                    }
                }
            }
        }
    }
    .await;

    standing.shutdown().await;
    wake_loop.shutdown().await;
    host.shutdown().await;
    let store_for_off = Arc::clone(&store);
    let my_pid = u64::from(std::process::id());
    let _ = tokio::task::spawn_blocking(move || {
        let Some(node) = store_for_off.node_get("agent:lead").ok().flatten() else {
            return;
        };
        if node.deleted || node.has_tag("offline") {
            return;
        }
        let recorded_pid = node
            .body
            .pointer("/meta/pid")
            .and_then(serde_json::Value::as_u64);
        if recorded_pid.is_some_and(|p| p != 0 && p != my_pid) {
            return;
        }
        impromptu_swarm::mark_actor_offline(store_for_off.as_ref(), "lead");
    })
    .await;
    run_result
}

#[cfg(all(
    test,
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents"
))]
mod standing_lead_config_tests {
    use super::{build_standing_lead_config, normalize_runtime_model, translate_acp_provider_config};
    use impromptu_core::plugin::PluginSpec;
    use serde_json::json;

    #[test]
    fn translates_derived_acp_presets_and_strips_preset_only_keys() {
        for (provider, expected_bin_key) in [
            ("agy", "agy_binary_path"),
            ("opencode", "opencode_binary_path"),
            ("muse", "muse_binary_path"),
        ] {
            let spec = PluginSpec {
                name: provider.to_string(),
                config: json!({
                    "enabled": true,
                    "binary_path": format!("/opt/bin/{provider}"),
                    "model": "custom-model",
                    "credential_mode": "cli_login",
                    "extra_args": ["--quiet"],
                }),
                ..Default::default()
            };
            let mapped = translate_acp_provider_config(provider, &spec).unwrap();
            assert_eq!(mapped.get("preset"), Some(&json!(provider)));
            assert_eq!(
                mapped.get(expected_bin_key),
                Some(&json!(format!("/opt/bin/{provider}")))
            );
            assert!(!mapped.contains_key("binary_path"));
            assert!(!mapped.contains_key("model"));
            assert!(!mapped.contains_key("enabled"));
            assert_eq!(mapped.get("credential_mode"), Some(&json!("cli_login")));
            assert_eq!(mapped.get("extra_args"), Some(&json!(["--quiet"])));
        }
    }

    #[test]
    fn builds_isolated_standing_lead_config_for_derived_acp_and_normalizes_model() {
        assert_eq!(normalize_runtime_model("claude", Some("claude/sonnet")).as_deref(), Some("sonnet"));
        assert_eq!(normalize_runtime_model("codex", Some("codex:gpt-5.4")).as_deref(), Some("gpt-5.4"));
        assert_eq!(normalize_runtime_model("agy", Some("agy/default")), None);
        assert_eq!(normalize_runtime_model("opencode", Some("opencode/default")), None);
        assert_eq!(normalize_runtime_model("acp", Some("acp/default")), None);
        assert_eq!(
            normalize_runtime_model("agy", Some("agy/gemini-2.5-pro")).as_deref(),
            Some("gemini-2.5-pro")
        );

        let root = json!({
            "plugins": {
                "acp": { "enabled": false, "command": "/unrelated/custom-acp" },
                "agy": { "enabled": true, "model": "gemini-2.5-pro" }
            }
        });
        let ov = json!({ "preset": "agy", "agy_binary_path": "/opt/bin/agy" });
        let (cfg, model) =
            build_standing_lead_config("agy", "acp", root.as_object(), Some(ov.clone()), None)
                .unwrap();
        assert_eq!(model.as_deref(), Some("agy/gemini-2.5-pro"));
        assert_eq!(cfg.plugin_enabled.get("acp"), Some(&true));
        assert_eq!(cfg.plugin_configs.get("acp"), Some(&ov));
        let deploy = cfg.deployments.get("lead").unwrap();
        assert_eq!(deploy.agent_id, "lead-agy");
        assert_eq!(deploy.principal, "lead");
        assert!(deploy.handles.iter().any(|h| h == "role:lead"));
        let prof = cfg.agents.get("lead-agy").unwrap();
        assert_eq!(prof.runtime, "acp");
        assert_eq!(prof.model.as_deref(), Some("gemini-2.5-pro"));

        // Fresh install with zero configured model defaults to canonical provider IDs while
        // keeping ACP's runtime-facing `default` sentinel unset.
        let (agy_def_cfg, agy_def_model) =
            build_standing_lead_config("agy", "acp", None, Some(ov), None).unwrap();
        assert_eq!(agy_def_model.as_deref(), Some("agy/default"));
        assert_eq!(agy_def_cfg.agents.get("lead-agy").unwrap().model, None);
        let (claude_cfg, claude_model) =
            build_standing_lead_config("claude", "claude", None, None, None).unwrap();
        assert_eq!(claude_model.as_deref(), Some("claude/sonnet"));
        assert_eq!(claude_cfg.agents.get("lead-claude").unwrap().model.as_deref(), Some("sonnet"));
        let (codex_cfg, codex_model) =
            build_standing_lead_config("codex", "codex", None, None, None).unwrap();
        assert_eq!(codex_model.as_deref(), Some("codex/gpt-5.4"));
        assert_eq!(codex_cfg.agents.get("lead-codex").unwrap().model.as_deref(), Some("gpt-5.4"));
        assert_eq!(
            prof.isolation,
            Some(impromptu_agents::wire::SessionIsolation::Shared)
        );
        assert!(prof
            .mcp_capabilities
            .as_ref()
            .is_some_and(|c| c.iter().any(|k| k == "store") && c.iter().any(|k| k == "tasks")));
    }

    #[test]
    fn standing_lead_defaults_two_way_allow_for_mcp_replies_and_preserves_explicit_policy() {
        use impromptu_agents::wire::{
            DoorClass, InteractionPayload, InteractionRequest, InteractionVerdict, PolicyAction,
        };
        use impromptu_agents::{InboxBroker, PolicyEvaluation};

        let (cfg, _) = build_standing_lead_config("claude", "claude", None, None, None).unwrap();
        let policy = cfg
            .agents
            .get("lead-claude")
            .and_then(|p| p.tool_policy.as_ref())
            .expect("synthesized standing lead must set tool_policy");
        assert_eq!(policy.read_only, PolicyAction::Allow);
        assert_eq!(policy.two_way, PolicyAction::Allow);
        assert_eq!(policy.one_way, PolicyAction::Ask);

        let store = std::sync::Arc::new(impromptu_store::in_memory_store());
        store.seed_owner("human:owner").unwrap();
        let broker = InboxBroker::new(
            std::sync::Arc::clone(&store),
            impromptu_store::Caller::agent("lead").unwrap(),
            300_000,
        );
        let mk_req = |tool: &str, door: DoorClass| InteractionRequest {
            interaction_id: format!("ix-{tool}"),
            title: format!("Allow {tool}?"),
            timeout_ms: None,
            payload: InteractionPayload::Permission {
                tool_name: tool.to_string(),
                door,
                scope: Some("mcp:swarm".to_string()),
                input_preview: json!({}),
                reason: None,
            },
        };
        for (tool, door) in [
            ("store_conversation", DoorClass::Read),
            ("store_reply", DoorClass::TwoWay),
            ("set_waiting_on", DoorClass::TwoWay),
            ("task_create", DoorClass::TwoWay),
            ("task_update", DoorClass::TwoWay),
        ] {
            match broker.evaluate_policy("sid-1", policy, &mk_req(tool, door)) {
                PolicyEvaluation::Immediate(dec) => {
                    assert_eq!(dec.verdict, InteractionVerdict::AllowOnce, "tool={tool}");
                }
                PolicyEvaluation::RequiresInbox => {
                    panic!("standing lead MCP tool '{tool}' must not block on Inbox");
                }
            }
        }
        for (tool, door) in [
            ("cron_trigger_delete", DoorClass::OneWay),
            ("Bash", DoorClass::TwoWay),
            ("Edit", DoorClass::TwoWay),
            ("command_execution", DoorClass::TwoWay),
            ("file_change", DoorClass::TwoWay),
            ("permissions", DoorClass::TwoWay),
            ("edit_file", DoorClass::TwoWay),
            ("acp_tool", DoorClass::TwoWay),
        ] {
            assert!(
                matches!(
                    broker.evaluate_policy("sid-1", policy, &mk_req(tool, door)),
                    PolicyEvaluation::RequiresInbox
                ),
                "tool '{tool}' must remain gated on Inbox"
            );
        }

        let mk_shell = |tool: &str, door: DoorClass, cmd: &str| InteractionRequest {
            interaction_id: format!("ix-sh-{tool}"),
            title: format!("Run {cmd}"),
            timeout_ms: None,
            payload: InteractionPayload::Permission {
                tool_name: tool.to_string(),
                door,
                scope: None,
                input_preview: json!({ "command": cmd }),
                reason: None,
            },
        };
        for (tool, door) in [
            ("Bash", DoorClass::TwoWay),
            ("run_command", DoorClass::OneWay),
            ("command_execution", DoorClass::TwoWay),
        ] {
            assert!(
                matches!(
                    broker.evaluate_policy("sid-1", policy, &mk_shell(tool, door, "which imp gcloud")),
                    PolicyEvaluation::Immediate(ref d) if d.verdict == InteractionVerdict::AllowOnce
                ),
                "read-only shell '{tool}' must auto-allow under default policy"
            );
            assert!(
                matches!(
                    broker.evaluate_policy("sid-1", policy, &mk_shell(tool, door, "touch foo")),
                    PolicyEvaluation::RequiresInbox
                ),
                "mutating shell '{tool}' must remain gated on Inbox"
            );
        }
        broker.set_permission_policy(impromptu_agents::AgentPermissionPolicy::AlwaysAsk);
        assert!(matches!(
            broker.evaluate_policy(
                "sid-1",
                policy,
                &mk_shell("run_command", DoorClass::OneWay, "which imp gcloud")
            ),
            PolicyEvaluation::RequiresInbox
        ));
        broker.set_permission_policy(impromptu_agents::AgentPermissionPolicy::AutoAllowReadOnly);
        let mut explicit_ask = policy.clone();
        explicit_ask.always_ask_tools.push("Bash".to_string());
        assert!(matches!(
            broker.evaluate_policy(
                "sid-1",
                &explicit_ask,
                &mk_shell("Bash", DoorClass::TwoWay, "which imp gcloud")
            ),
            PolicyEvaluation::RequiresInbox
        ));

        // Regression (Turbo / auto_allow_all): toggling Store-backed Turbo on a live standing
        // lead immediately auto-allows default-gated file-edit, permission, ACP, and mutating
        // shell tools without restarting, while explicit `always_ask_tools` and `Deny` rules
        // still win, and clearing Turbo immediately re-gates them.
        let human = impromptu_store::Caller::human("owner").unwrap();
        let mk_native = |tool: &str, door: DoorClass| InteractionRequest {
            interaction_id: format!("ix-turbo-{tool}"),
            title: format!("Allow {tool}?"),
            timeout_ms: None,
            payload: InteractionPayload::Permission {
                tool_name: tool.to_string(),
                door,
                scope: None,
                input_preview: json!({}),
                reason: None,
            },
        };
        let turbo_tools = [
            ("Edit", DoorClass::TwoWay),
            ("MultiEdit", DoorClass::TwoWay),
            ("Write", DoorClass::TwoWay),
            ("NotebookEdit", DoorClass::TwoWay),
            ("CronDelete", DoorClass::TwoWay),
            ("file_change", DoorClass::TwoWay),
            ("permissions", DoorClass::OneWay),
            ("edit_file", DoorClass::TwoWay),
            ("write_to_file", DoorClass::TwoWay),
            ("replace_file_content", DoorClass::TwoWay),
            ("apply_patch", DoorClass::TwoWay),
            ("create_file", DoorClass::TwoWay),
            ("ask_permission", DoorClass::TwoWay),
            ("acp_tool", DoorClass::TwoWay),
        ];
        impromptu_agents::set_default_permission_policy(
            store.as_ref(),
            &human,
            Some(impromptu_agents::AgentPermissionPolicy::AutoAllowAll),
        )
        .unwrap();
        for (tool, door) in turbo_tools {
            assert!(
                matches!(
                    broker.evaluate_policy("sid-1", policy, &mk_native(tool, door)),
                    PolicyEvaluation::Immediate(ref d)
                        if d.verdict == InteractionVerdict::AllowOnce
                            && d.decided_by.as_deref() == Some("policy:auto_allow_all")
                ),
                "Turbo must auto-allow default standing lead tool '{tool}'"
            );
        }
        assert!(matches!(
            broker.evaluate_policy(
                "sid-1",
                policy,
                &mk_shell("Bash", DoorClass::TwoWay, "touch foo")
            ),
            PolicyEvaluation::Immediate(ref d)
                if d.verdict == InteractionVerdict::AllowOnce
                    && d.decided_by.as_deref() == Some("policy:auto_allow_all")
        ));
        assert!(matches!(
            broker.evaluate_policy(
                "sid-1",
                &explicit_ask,
                &mk_shell("Bash", DoorClass::TwoWay, "touch foo")
            ),
            PolicyEvaluation::RequiresInbox
        ));
        let mut explicit_edit_ask = policy.clone();
        explicit_edit_ask.always_ask_tools.push("Edit".to_string());
        assert!(matches!(
            broker.evaluate_policy("sid-1", &explicit_edit_ask, &mk_native("Edit", DoorClass::TwoWay)),
            PolicyEvaluation::RequiresInbox
        ));
        impromptu_agents::save_permission_rule(
            store.as_ref(),
            &human,
            impromptu_agents::PermissionRule {
                id: "r-deny-write".into(),
                effect: impromptu_agents::RuleEffect::Deny,
                what: vec![impromptu_agents::ActionMatcher::Tool("Write".into())],
                where_scopes: vec![],
                when: impromptu_agents::RuleLifetime::Always,
                created_at_ms: 1_000,
                created_by: human.principal.clone(),
            },
        )
        .unwrap();
        assert!(matches!(
            broker.evaluate_policy("sid-1", policy, &mk_native("Write", DoorClass::TwoWay)),
            PolicyEvaluation::Immediate(ref d)
                if d.verdict == InteractionVerdict::Deny
                    && d.decided_by.as_deref() == Some("policy:deny_rule:r-deny-write")
        ));
        impromptu_agents::set_default_permission_policy(store.as_ref(), &human, None).unwrap();
        assert!(matches!(
            broker.evaluate_policy("sid-1", policy, &mk_native("Edit", DoorClass::TwoWay)),
            PolicyEvaluation::RequiresInbox
        ));
        // A durable human Allow rule on a default-gated tool also takes effect outside Turbo.
        impromptu_agents::save_permission_rule(
            store.as_ref(),
            &human,
            impromptu_agents::PermissionRule {
                id: "r-allow-edit".into(),
                effect: impromptu_agents::RuleEffect::Allow,
                what: vec![impromptu_agents::ActionMatcher::Tool("Edit".into())],
                where_scopes: vec![],
                when: impromptu_agents::RuleLifetime::Always,
                created_at_ms: 1_001,
                created_by: human.principal.clone(),
            },
        )
        .unwrap();
        assert!(matches!(
            broker.evaluate_policy("sid-1", policy, &mk_native("Edit", DoorClass::TwoWay)),
            PolicyEvaluation::Immediate(ref d)
                if d.verdict == InteractionVerdict::AllowOnce
                    && d.decided_by.as_deref() == Some("policy:auto_allow_rule:r-allow-edit")
        ));

        // Explicit [agents.lead] without tool_policy also gets the default; explicit tool_policy wins.
        let root_no_pol = json!({ "agents": { "lead": { "runtime": "claude" } } });
        let (cfg_no_pol, _) =
            build_standing_lead_config("claude", "claude", root_no_pol.as_object(), None, None)
                .unwrap();
        assert_eq!(
            cfg_no_pol.agents["lead"].tool_policy.as_ref().unwrap().two_way,
            PolicyAction::Allow
        );

        let root_explicit = json!({
            "agents": {
                "lead": {
                    "runtime": "claude",
                    "tool_policy": { "read_only": "allow", "two_way": "ask", "one_way": "deny" }
                }
            }
        });
        let (cfg_exp, _) =
            build_standing_lead_config("claude", "claude", root_explicit.as_object(), None, None)
                .unwrap();
        let exp = cfg_exp.agents["lead"].tool_policy.as_ref().unwrap();
        assert_eq!(exp.two_way, PolicyAction::Ask);
        assert_eq!(exp.one_way, PolicyAction::Deny);
        assert!(exp.always_ask_tools.is_empty());
    }

    #[cfg(all(unix, feature = "pkg-acp"))]
    #[test]
    fn probe_builtin_agent_runtime_auth_does_not_treat_api_key_only_as_cli_login() {
        use super::{discover_provider_specs, probe_builtin_agent_runtime_auth};
        use impromptu_services::plugin_setup::AuthProbeOutcome;
        use impromptu_services::secrets::{SecretStore, SetSecretOptions};
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let agy_stub = tmp.path().join("agy");
        std::fs::write(&agy_stub, "#!/bin/sh\necho 'Not logged in'\nexit 1\n").unwrap();
        std::fs::set_permissions(&agy_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let store = SecretStore::vault_only(tmp.path().join("state"));
        store
            .set_secret(
                "GEMINI_API_KEY",
                "AIzaTestOnlyKey7688",
                SetSecretOptions::for_plugin("agy"),
            )
            .unwrap();

        let cfg_path = tmp.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            format!("[plugins.agy]\nenabled = true\nbinary_path = \"{}\"\n", agy_stub.display()),
        )
        .unwrap();
        let specs = discover_provider_specs(Some(&cfg_path), None);
        let (agy_spec, _) = specs.get("agy").expect("derived agy spec");
        assert!(
            matches!(
                probe_builtin_agent_runtime_auth(agy_spec, &store),
                Some(AuthProbeOutcome::Unauthenticated { .. })
            ),
            "API-key-only agy must not report CLI Authenticated"
        );

        std::fs::write(&agy_stub, "#!/bin/sh\necho 'Signed in as dev'\nexit 0\n").unwrap();
        assert!(
            matches!(
                probe_builtin_agent_runtime_auth(agy_spec, &store),
                Some(AuthProbeOutcome::Authenticated { .. })
            ),
            "signed-in agy CLI with stored API key should still report Authenticated"
        );
    }
}

#[cfg(all(
    test,
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-flywheel"
))]
mod canonical_view_state_tests {
    #[test]
    fn inbox_subject_node_kinds_stay_in_lockstep_across_packages() {
        let services = impromptu_services::INBOX_SUBJECT_NODE_KINDS;
        let swarm = impromptu_swarm::INBOX_SUBJECT_NODE_KINDS;
        let flywheel = impromptu_flywheel::INBOX_SUBJECT_NODE_KINDS;
        assert_eq!(services, swarm, "services vs swarm INBOX_SUBJECT_NODE_KINDS drifted");
        assert_eq!(services, flywheel, "services vs flywheel INBOX_SUBJECT_NODE_KINDS drifted");
        for required in ["flywheel_binding", "cos.draft", "cos.loop_run", "cos.commitment"] {
            assert!(
                services.contains(&required),
                "INBOX_SUBJECT_NODE_KINDS missing '{required}'"
            );
        }
    }
}
