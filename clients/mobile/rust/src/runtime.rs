//! In-process embedded Impromptu demo runtime (`impromptu_store` + `impromptu_ui`)
//! and writable `Application Support/demo/store.db` lifecycle manager.
//!
//! Runs 100% offline with zero child processes (all domain plugins registered
//! over in-process `tokio::io::duplex` streams via `register_builtin_plugins`),
//! bound strictly to `127.0.0.1:0` with a fresh 256-bit per-boot loopback token.

use crate::bundle::{parse_semver, sha256_hex, write_atomic_file, UI_BUNDLE_MANIFEST_FILE};
use crate::seed::{
    build_strict_demo_schema_registry, hydrate_demo_runtime_state, remove_sqlite_sidecars,
    DEMO_HUMAN_HANDLE,
};
use impromptu_core::config::load_config_json;
use impromptu_core::pkg::is_proto_segment;
use impromptu_core::pkg::runtime::reject_legacy_plugin_config_keys;
use impromptu_core::plugin::{
    is_plugin_name_enabled_in_config, is_spec_enabled_in_config, plugin_spec_from_manifest_toml,
    register_builtin_plugins, BuiltinEntry, PluginPolicyConfig, RESERVED_PLUGINS_TABLE_KEYS,
};
use impromptu_core::redact::redact_secrets;
#[cfg(not(split_store_sqlite))]
use impromptu_store::rpc_server as store_sqlite_rpc;
#[cfg(split_store_sqlite)]
use impromptu_store_sqlite::rpc_server as store_sqlite_rpc;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use impromptu_store_http::{
    generate_instance_id, AuthScope, DigestTokenAuthBackend, Principal, StoreHttpHandle,
    StoreHttpServer, TokenGrant,
};
use impromptu_ui::asset_pack::{embedded_asset_manifest, is_sha16, EmbeddedPluginAssetPack};
use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read as _;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Once};
use subtle::ConstantTimeEq;

pub const DEMO_AUTH_COOKIE_NAME: &str = "imp_ui_auth";
pub const DEMO_INSTANCE_NAME: &str = "Impromptu Demo";
const DEMO_STAMP_FILE: &str = "demo-stamp.json";

const SWARM_CONSUMED: &[&str] = &[
    impromptu_store::EVENT_STORE_COMMIT_BEFORE,
    impromptu_store::EVENT_STORE_COMMIT_AFTER,
    impromptu_swarm::EVENT_CRON_TICK,
    impromptu_swarm::EVENT_TASK_UNBLOCKED,
    impromptu_swarm::EVENT_TASK_APPROVED,
    impromptu_swarm::EVENT_REVIEW_CHANGES_REQUESTED,
    impromptu_swarm::EVENT_WAKE_DISPATCH,
];

/// Returns compile-time embedded first-party plugin UI asset packs for fallback
/// when no on-disk `ui_assets_root` overlay is supplied (and Ring 1a trust for
/// bundled first-party plugin modules including `agents`, `diff`, and `views`).
pub fn first_party_embedded_plugin_assets() -> Vec<EmbeddedPluginAssetPack> {
    const WORKBENCH_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack(impromptu_workbench::PLUGIN_NAME);
    const AGENTS_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack(impromptu_agents::PLUGIN_NAME);
    const DIFF_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack(impromptu_diff::PLUGIN_NAME);
    const SPEECH2TEXT_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack(impromptu_speech2text::PLUGIN_NAME);
    const MODELS_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack(impromptu_models::PLUGIN_NAME);
    const FLYWHEEL_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack(impromptu_flywheel::PLUGIN_NAME);
    const TASKS_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack(impromptu_tasks::PLUGIN_NAME);
    const SWARM_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack(impromptu_swarm::PLUGIN_NAME);
    const VIEWS_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack(impromptu_views::PLUGIN_NAME);
    vec![
        EmbeddedPluginAssetPack {
            plugin: impromptu_workbench::PLUGIN_NAME,
            assets: WORKBENCH_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_agents::PLUGIN_NAME,
            assets: AGENTS_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_diff::PLUGIN_NAME,
            assets: DIFF_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_speech2text::PLUGIN_NAME,
            assets: SPEECH2TEXT_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_models::PLUGIN_NAME,
            assets: MODELS_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_flywheel::PLUGIN_NAME,
            assets: FLYWHEEL_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_tasks::PLUGIN_NAME,
            assets: TASKS_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_swarm::PLUGIN_NAME,
            assets: SWARM_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_views::PLUGIN_NAME,
            assets: VIEWS_UI_ASSETS,
        },
    ]
}

fn embedded_mobile_builtin_entries() -> Vec<BuiltinEntry> {
    vec![
        BuiltinEntry::new(
            "agents",
            "impromptu-agents",
            Some(include_str!("../../../../packages/agents/plugin.toml")),
            |launch, r, w| async move {
                impromptu_agents::run_plugin_io_with_env_and_host(
                    r,
                    w,
                    &launch.spec.env,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "diff",
            "impromptu-diff",
            Some(include_str!("../../../../packages/diff/plugin.toml")),
            |launch, r, w| async move {
                impromptu_diff::run_plugin_io_with_env_and_host(
                    r,
                    w,
                    &launch.spec.env,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "feedback",
            "impromptu-feedback",
            Some(include_str!("../../../../packages/feedback/plugin.toml")),
            |launch, r, w| async move {
                impromptu_feedback::run_plugin_io_with_env_and_host(
                    r,
                    w,
                    &launch.spec.env,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "flywheel",
            "impromptu-flywheel",
            Some(include_str!("../../../../packages/flywheel/plugin.toml")),
            |launch, r, w| async move {
                impromptu_flywheel::run_plugin_io_with_env_and_host(
                    r,
                    w,
                    &launch.spec.env,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "knowledge",
            "impromptu-knowledge",
            Some(include_str!("../../../../packages/knowledge/plugin.toml")),
            |launch, r, w| async move {
                impromptu_knowledge::run_plugin_io_with_env_and_host(
                    r,
                    w,
                    &launch.spec.env,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "models",
            "impromptu-models",
            Some(include_str!("../../../../packages/models/plugin.toml")),
            |_launch, r, w| async move {
                impromptu_models::oop_bin::run_models_plugin_io_with_host(
                    r,
                    w,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "rbac",
            "impromptu-rbac",
            Some(include_str!("../../../../packages/services/plugin.toml")),
            |_launch, r, w| async move {
                impromptu_services::rbac::build_rbac_oop_plugin()
                    .serve_io(r, w)
                    .await
            },
        ),
        BuiltinEntry::new(
            "skills",
            "impromptu-skills",
            Some(include_str!("../../../../packages/skills/plugin.toml")),
            |launch, r, w| async move {
                impromptu_skills::plugin::run_plugin_io_with_env_and_host(
                    r,
                    w,
                    launch.spec.env,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "speech2text",
            "impromptu-speech2text",
            Some(include_str!("../../../../packages/speech2text/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_speech2text::run_stdio_plugin_with_io(cfg.as_deref(), r, w).await
            },
        ),
        BuiltinEntry::new(
            "store",
            "impromptu-store",
            Some(include_str!("../../../../packages/store/plugin.toml")),
            |launch, r, w| async move {
                let opener = Arc::new(store_sqlite_rpc::SharedStoreOpener::new(
                    store_sqlite_rpc::SqliteStoreOpener,
                ));
                let init: store_sqlite_rpc::StoreInitFn =
                    Arc::new(|store, _cfg| configure_mobile_sqlite_store_schemas(store));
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
            Some(include_str!("../../../../packages/swarm/plugin.toml")),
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
            Some(include_str!("../../../../packages/tape/plugin.toml")),
            |launch, r, w| async move {
                let cfg = impromptu_tape::TapeEnvConfig::from_env_map(&launch.spec.env);
                impromptu_tape::stdio_plugin::run_plugin_io(r, w, cfg).await
            },
        ),
        BuiltinEntry::new(
            "tasks",
            "impromptu-tasks",
            Some(include_str!("../../../../packages/tasks/plugin.toml")),
            |launch, r, w| async move {
                impromptu_tasks::run_plugin_io_with_env_and_host(
                    r,
                    w,
                    &launch.spec.env,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "telemetry",
            "impromptu-telemetry",
            Some(include_str!("../../../../packages/telemetry/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_telemetry::run_plugin_io_with_env_and_host(
                    r,
                    w,
                    cfg.as_deref(),
                    launch.spec.env,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "views",
            "impromptu-views",
            Some(include_str!("../../../../packages/views/plugin.toml")),
            |launch, r, w| async move {
                impromptu_views::run_plugin_io_with_env_and_host(
                    r,
                    w,
                    &launch.spec.env,
                    Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
                )
                .await
            },
        ),
        BuiltinEntry::new(
            "workbench",
            "impromptu-workbench",
            Some(include_str!("../../../../packages/workbench/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_workbench::run_stdio_plugin_with_io(cfg.as_deref(), r, w).await
            },
        ),
    ]
}

#[cfg(not(split_store_sqlite))]
fn configure_mobile_sqlite_store_schemas(store: &impromptu_store::Store) -> Result<(), String> {
    if !store.hooks().is_some_and(|h| h.has_schema_registry()) {
        return Ok(());
    }
    store.register_graph_schemas(crate::seed::register_demo_graph_schemas)?;
    store.set_enforce_registered_schemas(true)?;
    store.set_require_non_empty_edge_kinds(true)?;
    store.set_schema_warn_only(false)?;
    Ok(())
}

#[cfg(split_store_sqlite)]
fn configure_mobile_sqlite_store_schemas(
    store: &impromptu_store_sqlite::Store,
) -> Result<(), String> {
    if !store.hooks().is_some_and(|h| h.has_schema_registry()) {
        return Ok(());
    }
    let src = build_strict_demo_schema_registry()?;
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
    store.set_enforce_registered_schemas(true)?;
    store.set_require_non_empty_edge_kinds(true)?;
    store.set_schema_warn_only(false)?;
    Ok(())
}

/// Idempotently registers all embedded iOS/mobile domain plugins in-process
/// (zero child-process spawning; iOS sandbox compliant).
pub fn register_embedded_mobile_builtins() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        impromptu_ui::register_ui_assets!(impromptu_ui_assets);
        register_builtin_plugins(embedded_mobile_builtin_entries());
        let _ = build_strict_demo_schema_registry();
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DemoStoreAction {
    CopiedInitial,
    CopiedUpdated,
    ReusedExisting,
    ResetFromBundle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DemoStoreStamp {
    app_version: String,
    bundled_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemoStorePrepared {
    pub store_path: PathBuf,
    pub action: DemoStoreAction,
    pub bundled_sha256: String,
}

/// Manages copying the read-only bundled `demo.sqlite` into writable
/// `<app_support>/demo/store.db` on first launch, auto-refreshing when the app
/// bundle version or bundled seed digest advances, and atomic one-tap reset
/// without ever mutating `bundled_db_path`.
#[derive(Debug, Clone)]
pub struct DemoStoreManager {
    bundled_db_path: PathBuf,
    demo_dir: PathBuf,
    app_version: String,
}

impl DemoStoreManager {
    pub fn new(
        bundled_db_path: impl Into<PathBuf>,
        app_support_dir: impl AsRef<Path>,
        app_version: impl Into<String>,
    ) -> Result<Self, String> {
        let bundled_db_path = bundled_db_path.into();
        let app_version = app_version.into();
        parse_semver(&app_version)?;
        if !bundled_db_path.is_file() {
            return Err(format!(
                "bundled demo.sqlite not found: {}",
                bundled_db_path.display()
            ));
        }
        let demo_dir = app_support_dir.as_ref().join("demo");
        Ok(Self {
            bundled_db_path,
            demo_dir,
            app_version,
        })
    }

    pub fn store_path(&self) -> PathBuf {
        self.demo_dir.join("store.db")
    }

    fn stamp_path(&self) -> PathBuf {
        self.demo_dir.join(DEMO_STAMP_FILE)
    }

    fn read_bundled(&self) -> Result<(Vec<u8>, String), String> {
        let bytes = fs::read(&self.bundled_db_path)
            .map_err(|e| format!("read bundled {}: {e}", self.bundled_db_path.display()))?;
        if !bytes.starts_with(b"SQLite format 3\0") {
            return Err(format!(
                "bundled demo.sqlite is not a valid SQLite header: {}",
                self.bundled_db_path.display()
            ));
        }
        let sha = sha256_hex(&bytes);
        Ok((bytes, sha))
    }

    fn install_clean(&self, bytes: &[u8], sha: &str) -> Result<PathBuf, String> {
        fs::create_dir_all(&self.demo_dir)
            .map_err(|e| format!("mkdir {}: {e}", self.demo_dir.display()))?;
        let store_path = self.store_path();
        if store_path.exists() {
            let _ = fs::remove_file(&store_path);
        }
        remove_sqlite_sidecars(&store_path);
        let telemetry_path = self.demo_dir.join("telemetry.db");
        if telemetry_path.exists() {
            let _ = fs::remove_file(&telemetry_path);
        }
        remove_sqlite_sidecars(&telemetry_path);
        write_atomic_file(&store_path, bytes)?;
        remove_sqlite_sidecars(&store_path);

        let stamp = DemoStoreStamp {
            app_version: self.app_version.clone(),
            bundled_sha256: sha.to_string(),
        };
        let mut stamp_bytes =
            serde_json::to_vec_pretty(&stamp).map_err(|e| format!("encode demo stamp: {e}"))?;
        stamp_bytes.push(b'\n');
        write_atomic_file(&self.stamp_path(), &stamp_bytes)?;
        Ok(store_path)
    }

    /// Ensures `<app_support>/demo/store.db` is present and synced with the
    /// current app version + bundled `demo.sqlite` digest.
    pub fn ensure_writable_copy(&self) -> Result<DemoStorePrepared, String> {
        let (bytes, sha) = self.read_bundled()?;
        let store_path = self.store_path();
        if !store_path.is_file() {
            let path = self.install_clean(&bytes, &sha)?;
            return Ok(DemoStorePrepared {
                store_path: path,
                action: DemoStoreAction::CopiedInitial,
                bundled_sha256: sha,
            });
        }
        let stamp = fs::read_to_string(self.stamp_path())
            .ok()
            .and_then(|s| serde_json::from_str::<DemoStoreStamp>(&s).ok());
        if let Some(cur) = stamp {
            if cur.app_version == self.app_version && cur.bundled_sha256 == sha {
                return Ok(DemoStorePrepared {
                    store_path,
                    action: DemoStoreAction::ReusedExisting,
                    bundled_sha256: sha,
                });
            }
        }
        let path = self.install_clean(&bytes, &sha)?;
        Ok(DemoStorePrepared {
            store_path: path,
            action: DemoStoreAction::CopiedUpdated,
            bundled_sha256: sha,
        })
    }

    /// Wipes `<app_support>/demo/store.db` (plus `-wal`/`-shm` sidecars) and
    /// restores a clean byte-for-byte copy of the bundled `demo.sqlite`.
    pub fn reset_from_bundle(&self) -> Result<DemoStorePrepared, String> {
        let (bytes, sha) = self.read_bundled()?;
        let path = self.install_clean(&bytes, &sha)?;
        Ok(DemoStorePrepared {
            store_path: path,
            action: DemoStoreAction::ResetFromBundle,
            bundled_sha256: sha,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct EmbeddedDemoConfig {
    pub bundled_db_path: PathBuf,
    pub app_support_dir: PathBuf,
    pub app_version: String,
    #[serde(default)]
    pub ui_assets_root: Option<PathBuf>,
    /// Optional explicit port (`0` by default to pick an ephemeral loopback port).
    #[serde(default)]
    pub port: u16,
    /// Optional explicit loopback token (32-byte random CSPRNG hex when omitted).
    #[serde(default)]
    pub auth_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DemoSessionInfo {
    pub base_url: String,
    pub port: u16,
    pub auth_token: String,
    pub cookie_name: String,
    pub ui_version: String,
    pub store_path: String,
    pub store_action: DemoStoreAction,
}

fn generate_loopback_token() -> Result<String, String> {
    let mut buf = [0u8; 32];
    let mut f =
        fs::File::open("/dev/urandom").map_err(|e| format!("open /dev/urandom for token: {e}"))?;
    f.read_exact(&mut buf)
        .map_err(|e| format!("read /dev/urandom for token: {e}"))?;
    Ok(hex::encode(buf))
}

fn resolve_active_ui_version(ui_assets_root: Option<&Path>) -> String {
    if let Some(root) = ui_assets_root {
        let manifest = root.join(UI_BUNDLE_MANIFEST_FILE);
        if let Ok(raw) = fs::read_to_string(&manifest) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(ver) = val.get("ui_version").and_then(serde_json::Value::as_str) {
                    if !ver.is_empty() {
                        return ver.to_string();
                    }
                }
            }
        }
        let asset_manifest = root.join("ui/dist/asset_manifest.json");
        if let Ok(raw) = fs::read_to_string(&asset_manifest) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(h) = val
                    .get("asset_manifest_hash")
                    .and_then(serde_json::Value::as_str)
                {
                    if !h.is_empty() {
                        return h.to_string();
                    }
                }
            }
        }
    }
    serde_json::from_str::<serde_json::Value>(impromptu_ui_assets::MANIFEST_JSON)
        .ok()
        .and_then(|v| {
            v.get("asset_manifest_hash")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "embedded".to_string())
}

fn ensure_isolated_demo_config(
    app_support_dir: &Path,
    overwrite_config: bool,
) -> Result<(PathBuf, PathBuf), String> {
    let auth_dir = app_support_dir.join("demo-auth");
    fs::create_dir_all(&auth_dir).map_err(|e| format!("mkdir {}: {e}", auth_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&auth_dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod 0700 {}: {e}", auth_dir.display()))?;
    }
    let cfg_dir = app_support_dir.join("demo-config");
    fs::create_dir_all(&cfg_dir).map_err(|e| format!("mkdir {}: {e}", cfg_dir.display()))?;
    let cfg_path = cfg_dir.join("config.toml");
    // Write default demo config on initial install, app/bundle upgrade (`CopiedUpdated`), and
    // explicit `Reset Demo Store` (`ResetFromBundle`), while preserving user Settings edits
    // across ordinary reopens (`ReusedExisting`).
    if overwrite_config || !cfg_path.is_file() {
        let toml = format!(
            "\
# Isolated offline configuration for the embedded Impromptu mobile Demo Store.
[store]
backend = \"sqlite\"

[models]
default = \"claude-sonnet-4-6\"

[upgrade]
enabled = false

[plugins.agents]
enabled = true

[plugins.diff]
enabled = true

[plugins.flywheel]
enabled = true

[plugins.flywheel.health]
enabled = true

[[plugins.flywheel.health.suites]]
id = \"{suite_id}\"
label = \"Workspace Checks\"
description = \"Task ownership, typed blocker edges, and coordination hygiene in #sudoku.\"
kind = \"static\"
gate = \"triage\"
enabled = true
check_cmd = [\"builtin:coordination_axioms\", \"--no-workspace\"]

[plugins.views]
enabled = true
",
            suite_id = impromptu_flywheel::coordination_health::COORDINATION_AXIOMS_SUITE_ID,
        );
        write_atomic_file(&cfg_path, toml.as_bytes())?;
    }
    Ok((auth_dir, cfg_path))
}

/// Resolves embedded first-party demo UI packs against `demo-config/config.toml`
/// and each pack's embedded `plugin.toml` manifest (`default_enabled`), failing
/// closed on malformed config or manifests.
fn resolve_demo_plugin_packs(
    packs: Vec<EmbeddedPluginAssetPack>,
    cfg_path: &Path,
) -> Result<(Vec<EmbeddedPluginAssetPack>, Vec<String>), String> {
    let val = load_config_json(cfg_path).map_err(|e| redact_secrets(&e))?;
    let root = val.as_object().ok_or_else(|| {
        format!(
            "plugin config {} must contain a top-level table",
            cfg_path.display()
        )
    })?;
    reject_legacy_plugin_config_keys(root, Some(cfg_path)).map_err(|e| redact_secrets(&e))?;
    if let Some(plugins_val) = root.get("plugins").filter(|v| !v.is_null()) {
        let plugins_obj = plugins_val.as_object().ok_or_else(|| {
            format!(
                "invalid [plugins] in {}: expected table",
                cfg_path.display()
            )
        })?;
        if let Some(dis_val) = plugins_obj.get("disabled").filter(|v| !v.is_null()) {
            let arr = dis_val.as_array().ok_or_else(|| {
                format!(
                    "invalid [plugins].disabled in {}: expected array",
                    cfg_path.display()
                )
            })?;
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    format!(
                        "invalid [plugins].disabled entry in {}: expected string",
                        cfg_path.display()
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
            if let Some(tbl) = entry.as_object() {
                if tbl
                    .get("enabled")
                    .is_some_and(|v| !v.is_null() && !v.is_boolean())
                {
                    return Err(format!(
                        "invalid [plugins.{name}].enabled in {}: expected boolean",
                        cfg_path.display()
                    ));
                }
            }
        }
    }

    let policy = PluginPolicyConfig {
        grant_manifest: true,
        ..Default::default()
    };
    let mut enabled_packs = Vec::with_capacity(packs.len());
    let mut disabled_plugins = Vec::new();
    for pack in packs {
        let raw_toml = pack
            .assets
            .iter()
            .find(|(k, _)| *k == "plugin.toml")
            .map(|(_, b)| {
                std::str::from_utf8(b).map_err(|_| {
                    format!(
                        "embedded plugin '{}' plugin.toml is invalid UTF-8",
                        pack.plugin
                    )
                })
            })
            .transpose()?;
        let enabled = match raw_toml {
            Some(raw) => {
                let spec =
                    plugin_spec_from_manifest_toml(pack.plugin, raw, PathBuf::new(), &policy)
                        .map_err(|e| redact_secrets(&e))?;
                is_spec_enabled_in_config(&spec, Some(root), None, None)
            }
            None => is_plugin_name_enabled_in_config(
                Some(root),
                "agent",
                pack.plugin,
                true,
                None,
                None,
            ),
        };
        if enabled {
            enabled_packs.push(pack);
        } else {
            disabled_plugins.push(pack.plugin.to_string());
        }
    }
    Ok((enabled_packs, disabled_plugins))
}

#[derive(Clone)]
struct DemoGateState {
    auth_token: Arc<String>,
    bearer_header: HeaderValue,
    expected_origin: String,
    ui_assets_root: Option<PathBuf>,
}

fn ct_token_eq(candidate: &str, expected: &str) -> bool {
    let a = candidate.as_bytes();
    let b = expected.as_bytes();
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

fn has_valid_bearer(req: &Request, expected: &str) -> bool {
    let mut vals = req.headers().get_all(header::AUTHORIZATION).iter();
    let Some(first) = vals.next() else {
        return false;
    };
    if vals.next().is_some() {
        return false;
    }
    first
        .to_str()
        .ok()
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|tok| ct_token_eq(tok.trim(), expected))
}

fn has_valid_demo_cookie(req: &Request, expected: &str) -> bool {
    let mut matched = false;
    for hv in req.headers().get_all(header::COOKIE) {
        let Ok(raw) = hv.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            if let Some((k, v)) = pair.split_once('=') {
                if k.trim() == DEMO_AUTH_COOKIE_NAME {
                    if !ct_token_eq(v.trim(), expected) {
                        return false;
                    }
                    matched = true;
                }
            }
        }
    }
    matched
}

fn is_same_origin_mutation(req: &Request, expected_origin: &str, require_origin: bool) -> bool {
    let mut sfs = req.headers().get_all("sec-fetch-site").iter();
    if let Some(first) = sfs.next() {
        if !std::iter::once(first)
            .chain(sfs)
            .all(|v| v.to_str().is_ok_and(|s| s.trim().eq_ignore_ascii_case("same-origin")))
        {
            return false;
        }
    }
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    match origins.next() {
        Some(first) if origins.next().is_none() => first
            .to_str()
            .is_ok_and(|o| o.trim().eq_ignore_ascii_case(expected_origin)),
        Some(_) => false,
        None => !require_origin,
    }
}

fn overlay_mime(rel: &str) -> Option<&'static str> {
    let ext = rel.rsplit_once('.')?.1;
    match ext {
        "css" => Some("text/css; charset=utf-8"),
        "js" | "mjs" => Some("text/javascript; charset=utf-8"),
        "json" => Some("application/json"),
        "html" => Some("text/html; charset=utf-8"),
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "woff2" => Some("font/woff2"),
        _ => None,
    }
}

/// Serves `GET`/`HEAD` `/assets/<sha16>/ui/<rel>` from the live `ui_assets_root` symlink target
/// when its `ui/dist/asset_manifest.json` matches `<sha16>`, strictly confined inside `ui/dist/`.
fn try_serve_live_overlay_asset(
    ui_root: &Path,
    method: &Method,
    req_path: &str,
) -> Option<Response> {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return None;
    }
    let after = req_path.strip_prefix("/assets/")?;
    let (hash, rest) = after.split_once("/ui/")?;
    if !is_sha16(hash)
        || rest.is_empty()
        || rest.contains('\\')
        || rest.contains('\0')
        || rest.contains('%')
    {
        return None;
    }
    let mime = overlay_mime(rest)?;
    let canon_root = fs::canonicalize(ui_root).ok()?;
    let canon_dist = fs::canonicalize(canon_root.join("ui/dist")).ok()?;
    let mf_bytes = fs::read(canon_dist.join("asset_manifest.json")).ok()?;
    let mf: serde_json::Value = serde_json::from_slice(&mf_bytes).ok()?;
    if mf.get("asset_manifest_hash").and_then(|v| v.as_str()) != Some(hash) {
        return None;
    }
    let mut cand = canon_dist.clone();
    for comp in Path::new(rest).components() {
        match comp {
            Component::Normal(seg) if !seg.to_string_lossy().starts_with('.') => cand.push(seg),
            _ => return None,
        }
    }
    let canon_file = fs::canonicalize(&cand).ok()?;
    let meta = fs::metadata(&canon_file).ok()?;
    if !canon_file.starts_with(&canon_dist) || !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return None;
    }
    let bytes = fs::read(&canon_file).ok()?;
    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    let mut resp = (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response();
    if matches!(mime, "image/svg+xml" | "text/html; charset=utf-8") {
        resp.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; sandbox"),
        );
    }
    Some(resp)
}

async fn demo_auth_and_overlay_mw(
    State(gate): State<DemoGateState>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let is_public = matches!(*req.method(), Method::GET | Method::HEAD)
        && matches!(
            path.as_str(),
            "/healthz"
                | "/readyz"
                | "/api/hello"
                | "/.well-known/impromptu"
                | "/stores/default/healthz"
                | "/stores/default/readyz"
                | "/stores/default/api/hello"
        );
    if !is_public {
        let has_auth = req.headers().contains_key(header::AUTHORIZATION);
        let bearer_ok = has_auth && has_valid_bearer(&req, &gate.auth_token);
        let cookie_ok = !has_auth && has_valid_demo_cookie(&req, &gate.auth_token);
        if !bearer_ok && !cookie_ok {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let is_safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
        if !is_safe && !is_same_origin_mutation(&req, &gate.expected_origin, cookie_ok) {
            return StatusCode::FORBIDDEN.into_response();
        }
        if cookie_ok && (path == "/stores/default" || path.starts_with("/stores/default/")) {
            req.headers_mut()
                .insert(header::AUTHORIZATION, gate.bearer_header.clone());
        }
    }
    if let Some(ref root) = gate.ui_assets_root {
        if let Some(resp) = try_serve_live_overlay_asset(root, req.method(), &path) {
            return resp;
        }
    }
    next.run(req).await
}

struct DemoServerHandle {
    ui_shutdown: tokio::sync::oneshot::Sender<()>,
    ui_task: tokio::task::JoinHandle<()>,
    store_handle: StoreHttpHandle,
}

impl DemoServerHandle {
    async fn shutdown(self) {
        let _ = self.ui_shutdown.send(());
        let _ = self.ui_task.await;
        let _ = self.store_handle.shutdown().await;
    }
}

/// Live in-process embedded Impromptu demo server (`127.0.0.1:<port>`).
pub struct EmbeddedDemoServer {
    cfg: EmbeddedDemoConfig,
    manager: DemoStoreManager,
    session: DemoSessionInfo,
    handle: Option<DemoServerHandle>,
}

impl EmbeddedDemoServer {
    /// Starts the embedded loopback `StaticUiHost` + colocated `StoreHttpServer`.
    pub async fn start(cfg: EmbeddedDemoConfig) -> Result<Self, String> {
        let manager =
            DemoStoreManager::new(&cfg.bundled_db_path, &cfg.app_support_dir, &cfg.app_version)?;
        let prepared = manager.ensure_writable_copy()?;
        let token = match cfg.auth_token.as_deref().map(str::trim) {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => generate_loopback_token()?,
        };
        let (handle, session) = Self::boot(&cfg, prepared, token).await?;
        Ok(Self {
            cfg,
            manager,
            session,
            handle: Some(handle),
        })
    }

    async fn boot(
        cfg: &EmbeddedDemoConfig,
        prepared: DemoStorePrepared,
        auth_token: String,
    ) -> Result<(DemoServerHandle, DemoSessionInfo), String> {
        register_embedded_mobile_builtins();
        let is_fresh_copy = matches!(
            prepared.action,
            DemoStoreAction::CopiedInitial
                | DemoStoreAction::CopiedUpdated
                | DemoStoreAction::ResetFromBundle
        );
        hydrate_demo_runtime_state(&prepared.store_path, is_fresh_copy)?;
        let (auth_dir, cfg_path) =
            ensure_isolated_demo_config(&cfg.app_support_dir, is_fresh_copy)?;
        let (plugin_packs, disabled_plugins) =
            resolve_demo_plugin_packs(first_party_embedded_plugin_assets(), &cfg_path)?;
        let ui_root = cfg
            .ui_assets_root
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
            .cloned();

        let store = impromptu_store::open_store_path(&prepared.store_path)?;
        let instance_id = generate_instance_id()?;
        let auth = Arc::new(DigestTokenAuthBackend::new(instance_id));
        let principal = Principal::parse(&format!("human:{DEMO_HUMAN_HANDLE}"))?;
        auth.insert(&auth_token, TokenGrant::bearer(principal, AuthScope::Owner))?;
        let store_server = StoreHttpServer::from_store(store)
            .auth_backend(auth)
            .auth_dir(auth_dir)
            .display_name(DEMO_INSTANCE_NAME)
            .build()?;
        let store_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("bind demo store_http: {e}"))?;
        let store_handle = store_server
            .spawn(store_listener)
            .map_err(|e| format!("spawn demo store_http: {e}"))?;
        let store_url = reqwest::Url::parse(&store_handle.base_url())
            .map_err(|e| format!("parse demo store_http URL: {e}"))?;

        let manifest = embedded_asset_manifest();
        let hash = manifest.asset_manifest_hash.clone();
        let mut ui_cfg = StaticUiConfig {
            default_store: Some("default".into()),
            ui_version: manifest.ui_version.clone(),
            asset_manifest_hash: hash.clone(),
            ..StaticUiConfig::default()
        };
        ui_cfg.proxy_stores.insert("default".into(), store_url);
        let has_shell_boot = impromptu_ui_assets::lookup_asset("ui/shell_boot.js").is_some();
        let shell = Bytes::from(impromptu_ui::static_host::build_static_shell_html(
            &hash,
            &manifest.ui_version,
            has_shell_boot,
            "",
        ));
        let enabled_plugins: Vec<&str> = plugin_packs.iter().map(|p| p.plugin).collect();
        let mut builder = StaticUiHost::builder(ui_cfg)
            .embedded_asset("index.html", shell.clone())
            .embedded_asset("shell.html", shell)
            .embedded_asset("sw.js", Bytes::from_static(impromptu_ui_assets::SW_JS))
            .embedded_plugin_packs(plugin_packs)
            .enabled_plugins(enabled_plugins)
            .disabled_plugins(disabled_plugins);
        for idx in 0..impromptu_ui_assets::asset_count() {
            if let Some((path, bytes)) = impromptu_ui_assets::asset_at(idx) {
                builder = builder
                    .embedded_asset(format!("assets/{hash}/{path}"), Bytes::from_static(bytes))
                    .embedded_asset(format!("assets/{path}"), Bytes::from_static(bytes));
            }
        }
        let host = builder.build().map_err(|e| e.to_string())?;

        let ui_listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{}", cfg.port))
            .await
            .map_err(|e| format!("bind demo ui: {e}"))?;
        let port = ui_listener
            .local_addr()
            .map_err(|e| format!("demo ui local_addr: {e}"))?
            .port();
        let base_url = format!("http://127.0.0.1:{port}");
        let bearer_header = HeaderValue::from_str(&format!("Bearer {auth_token}"))
            .map_err(|e| format!("invalid demo auth token header: {e}"))?;
        let gate = DemoGateState {
            auth_token: Arc::new(auth_token.clone()),
            bearer_header,
            expected_origin: base_url.clone(),
            ui_assets_root: ui_root.clone(),
        };
        let router = host
            .router()
            .layer(middleware::from_fn_with_state(gate, demo_auth_and_overlay_mw));
        let (ui_shutdown, rx) = tokio::sync::oneshot::channel::<()>();
        let ui_task = tokio::spawn(async move {
            let _ = axum::serve(
                ui_listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
        });

        let handle = DemoServerHandle {
            ui_shutdown,
            ui_task,
            store_handle,
        };
        let session = DemoSessionInfo {
            base_url,
            port,
            auth_token,
            cookie_name: DEMO_AUTH_COOKIE_NAME.into(),
            ui_version: resolve_active_ui_version(ui_root.as_deref()),
            store_path: prepared.store_path.to_string_lossy().to_string(),
            store_action: prepared.action,
        };
        Ok((handle, session))
    }

    pub fn session(&self) -> DemoSessionInfo {
        let mut s = self.session.clone();
        s.ui_version = resolve_active_ui_version(self.cfg.ui_assets_root.as_deref());
        s
    }

    /// Stops the server, atomically wipes and re-copies `store.db` from the
    /// immutable bundled `demo.sqlite`, and restarts cleanly.
    pub async fn reset(&mut self) -> Result<DemoSessionInfo, String> {
        if let Some(h) = self.handle.take() {
            h.shutdown().await;
        }
        let prepared = self.manager.reset_from_bundle()?;
        let token = self.session.auth_token.clone();
        let (handle, session) = Self::boot(&self.cfg, prepared, token).await?;
        self.handle = Some(handle);
        self.session = session.clone();
        Ok(session)
    }

    pub async fn shutdown(mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown().await;
        }
    }
}

impl Drop for EmbeddedDemoServer {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.ui_shutdown.send(());
            h.ui_task.abort();
            h.store_handle.shutdown_token().cancel();
        }
    }
}
