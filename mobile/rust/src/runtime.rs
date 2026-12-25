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
use impromptu_core::plugin::{register_builtin_plugins, BuiltinEntry};
#[cfg(not(split_store_sqlite))]
use impromptu_store::rpc_server as store_sqlite_rpc;
#[cfg(split_store_sqlite)]
use impromptu_store_sqlite::rpc_server as store_sqlite_rpc;
use impromptu_ui::asset_pack::EmbeddedPluginAssetPack;
use impromptu_ui::{start_server, ServerConfig, ServerHandle};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};

pub const DEMO_AUTH_COOKIE_NAME: &str = "imp_ui_auth";
pub const DEMO_INSTANCE_NAME: &str = "Impromptu Demo";
const DEMO_STAMP_FILE: &str = "demo-stamp.json";
/// Keeps the standing in-process demo agents (`agent:solver`, `agent:reviewer`) live across an
/// interactive demo session without spawning background heartbeat writers.
const DEMO_STALE_AFTER_SECS: u64 = 14_400;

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
    vec![
        EmbeddedPluginAssetPack {
            plugin: impromptu_workbench::PLUGIN_NAME,
            assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_agents::PLUGIN_NAME,
            assets: impromptu_agents::embedded_ui_assets(),
        },
        EmbeddedPluginAssetPack {
            plugin: "diff",
            assets: impromptu_diff::EMBEDDED_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_speech2text::PLUGIN_NAME,
            assets: impromptu_speech2text::EMBEDDED_UI_ASSETS,
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_models::PLUGIN_NAME,
            assets: impromptu_models::embedded_ui_assets(),
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_flywheel::PLUGIN_NAME,
            assets: impromptu_flywheel::embedded_ui_assets(),
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_tasks::PLUGIN_NAME,
            assets: impromptu_tasks::embedded_ui_assets(),
        },
        EmbeddedPluginAssetPack {
            plugin: impromptu_swarm::PLUGIN_NAME,
            assets: impromptu_swarm::embedded_ui_assets(),
        },
        EmbeddedPluginAssetPack {
            plugin: "views",
            assets: impromptu_views::EMBEDDED_UI_ASSETS,
        },
    ]
}

fn embedded_mobile_builtin_entries() -> Vec<BuiltinEntry> {
    vec![
        BuiltinEntry::new(
            "agents",
            "impromptu-agents",
            Some(include_str!("../../../plugins/agents/plugin.toml")),
            |launch, r, w| async move {
                impromptu_agents::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "diff",
            "impromptu-diff",
            Some(include_str!("../../../plugins/diff/plugin.toml")),
            |launch, r, w| async move {
                impromptu_diff::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "feedback",
            "impromptu-feedback",
            Some(include_str!("../../../plugins/feedback/plugin.toml")),
            |launch, r, w| async move {
                impromptu_feedback::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "flywheel",
            "impromptu-flywheel",
            Some(include_str!("../../../plugins/flywheel/plugin.toml")),
            |launch, r, w| async move {
                impromptu_flywheel::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "knowledge",
            "impromptu-knowledge",
            Some(include_str!("../../../plugins/knowledge/plugin.toml")),
            |launch, r, w| async move {
                impromptu_knowledge::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "models",
            "impromptu-models",
            Some(include_str!("../../../plugins/models/plugin.toml")),
            |_launch, r, w| async move { impromptu_models::oop_bin::run_models_plugin_io(r, w).await },
        ),
        BuiltinEntry::new(
            "rbac",
            "impromptu-rbac",
            Some(include_str!("../../../plugins/services/plugin.toml")),
            |_launch, r, w| async move {
                impromptu_services::rbac::build_rbac_oop_plugin()
                    .serve_io(r, w)
                    .await
            },
        ),
        BuiltinEntry::new(
            "skills",
            "impromptu-skills",
            Some(include_str!("../../../plugins/skills/plugin.toml")),
            |launch, r, w| async move {
                impromptu_skills::plugin::run_plugin_io_with_env(r, w, launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "speech2text",
            "impromptu-speech2text",
            Some(include_str!("../../../plugins/speech2text/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_speech2text::run_stdio_plugin_with_io(cfg.as_deref(), r, w).await
            },
        ),
        BuiltinEntry::new(
            "store",
            "impromptu-store",
            Some(include_str!("../../../plugins/store/plugin.toml")),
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
            Some(include_str!("../../../plugins/swarm/plugin.toml")),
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
            Some(include_str!("../../../plugins/tape/plugin.toml")),
            |launch, r, w| async move {
                let cfg = impromptu_tape::TapeEnvConfig::from_env_map(&launch.spec.env);
                impromptu_tape::stdio_plugin::run_plugin_io(r, w, cfg).await
            },
        ),
        BuiltinEntry::new(
            "tasks",
            "impromptu-tasks",
            Some(include_str!("../../../plugins/tasks/plugin.toml")),
            |launch, r, w| async move {
                impromptu_tasks::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "telemetry",
            "impromptu-telemetry",
            Some(include_str!("../../../plugins/telemetry/plugin.toml")),
            |launch, r, w| async move {
                let cfg = launch.config_path();
                impromptu_telemetry::run_plugin_io_with_env(r, w, cfg.as_deref(), launch.spec.env)
                    .await
            },
        ),
        BuiltinEntry::new(
            "views",
            "impromptu-views",
            Some(include_str!("../../../plugins/views/plugin.toml")),
            |launch, r, w| async move {
                impromptu_views::run_plugin_io_with_env(r, w, &launch.spec.env).await
            },
        ),
        BuiltinEntry::new(
            "workbench",
            "impromptu-workbench",
            Some(include_str!("../../../plugins/workbench/plugin.toml")),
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

/// Collects sorted immediate `<plugins_dir>/<plugin>/` directories that contain a
/// `plugin.toml` manifest, matching `core::plugin::discovery`'s per-plugin root contract.
fn collect_bundled_plugin_dirs(plugins_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(plugins_dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("plugin.toml").is_file())
        .collect();
    dirs.sort();
    dirs
}

/// Materializes embedded built-in `plugin.toml` manifests under `<app_support>/demo-plugins/`
/// when no on-disk `ui_assets_root/plugins/` bundle is supplied (embedded-asset fallback),
/// so all first-party plugins still resolve identically to bundled/OTA launches.
fn ensure_fallback_plugin_manifest_roots(app_support_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let base = app_support_dir.join("demo-plugins");
    let manifests: Vec<(String, &'static str)> = embedded_mobile_builtin_entries()
        .into_iter()
        .filter_map(|e| e.manifest_toml.map(|m| (e.name, m)))
        .collect();
    let mut roots = Vec::with_capacity(manifests.len());
    for (name, manifest_toml) in manifests {
        let dir = base.join(&name);
        fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        let path = dir.join("plugin.toml");
        let unchanged = fs::read_to_string(&path)
            .ok()
            .is_some_and(|cur| cur == manifest_toml);
        if !unchanged {
            write_atomic_file(&path, manifest_toml.as_bytes())?;
        }
        roots.push(dir);
    }
    roots.sort();
    Ok(roots)
}

/// Live in-process embedded Impromptu demo server (`127.0.0.1:<port>`).
pub struct EmbeddedDemoServer {
    cfg: EmbeddedDemoConfig,
    manager: DemoStoreManager,
    session: DemoSessionInfo,
    handle: Option<ServerHandle>,
}

impl EmbeddedDemoServer {
    /// Starts the embedded loopback `impromptu_ui` + `impromptu_store` server.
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
    ) -> Result<(ServerHandle, DemoSessionInfo), String> {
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
        let ui_root = cfg
            .ui_assets_root
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
            .cloned();

        let mut srv_cfg = ServerConfig::new(&prepared.store_path)
            .with_config_path(&cfg_path)
            .with_user_config_path(&cfg_path)
            .with_human_user(DEMO_HUMAN_HANDLE)
            .with_embedded_plugin_assets(first_party_embedded_plugin_assets())
            .with_ui_assets_root(ui_root.clone());
        srv_cfg.bind = "127.0.0.1".into();
        srv_cfg.port = cfg.port;
        srv_cfg.allow_remote = false;
        srv_cfg.allow_unauthenticated = false;
        srv_cfg.hot_reload = false;
        srv_cfg.allow_restart = false;
        srv_cfg.device_auth = false;
        srv_cfg.stale_after_secs = DEMO_STALE_AFTER_SECS;
        srv_cfg.auth_dir = Some(auth_dir);
        srv_cfg.auth_token = Some(auth_token.clone());
        srv_cfg.instance_name = Some(DEMO_INSTANCE_NAME.into());
        srv_cfg.upgrade.enabled = false;
        let bundled_roots = ui_root
            .as_ref()
            .map(|root| collect_bundled_plugin_dirs(&root.join("plugins")))
            .unwrap_or_default();
        srv_cfg.builtin_plugin_roots = if bundled_roots.is_empty() {
            ensure_fallback_plugin_manifest_roots(&cfg.app_support_dir)?
        } else {
            bundled_roots
        };

        let handle = start_server(srv_cfg).await?;
        let port = handle.addr().port();
        let session = DemoSessionInfo {
            base_url: format!("http://127.0.0.1:{port}"),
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
