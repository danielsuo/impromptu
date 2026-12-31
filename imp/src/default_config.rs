//! Default OSS plugin bundle configuration and zero-config runtime defaults for `imp`.

#[cfg(feature = "pkg-store")]
use crate::runtime::{default_config_path, default_state_dir, try_load_config_section};
#[cfg(feature = "pkg-services")]
use impromptu_services::plugin_config::{
    materialize_default_plugins_config, resolve_default_plugin_manifests, DefaultPluginEntry,
};
#[cfg(feature = "pkg-store")]
use impromptu_store::{is_memory_target, is_remote_store_target};
#[cfg(feature = "pkg-store")]
use serde::Deserialize;
#[cfg(any(feature = "pkg-store", feature = "pkg-services"))]
use std::path::Path;
use std::path::PathBuf;

pub const DEFAULT_UI_BIND: &str = "127.0.0.1";
/// Default `imp up` UI bind when `[ui].device_auth` is enabled (allowing
/// device-auth-gated same-network LAN and Tailscale access).
pub const DEFAULT_UI_LAN_BIND: &str = "0.0.0.0";
pub const DEFAULT_UI_PORT: u16 = 7700;

#[cfg(feature = "pkg-store")]
#[derive(Debug, Default, Deserialize)]
struct OptionalStoreSection {
    path: Option<String>,
}

#[cfg(feature = "pkg-store")]
#[derive(Debug, Default, Deserialize)]
struct OptionalUiSection {
    bind: Option<String>,
    port: Option<u16>,
    device_auth: Option<bool>,
    allow_unauthenticated: Option<bool>,
}

/// Zero-config runtime paths and loopback defaults for `imp up`.
///
/// Always succeeds when no `config.toml` exists on disk, while honoring optional
/// `[store].path`, `[ui].bind`, and `[ui].port` overrides when a config file
/// is present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZeroConfigRuntimeDefaults {
    pub config_dir: PathBuf,
    pub config_path: Option<PathBuf>,
    pub state_dir: PathBuf,
    pub store_path: PathBuf,
    pub ui_bind: String,
    pub ui_port: u16,
}

#[cfg(feature = "pkg-store")]
fn expand_tilde_path(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    } else if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

#[cfg(feature = "pkg-store")]
pub fn resolve_zero_config_runtime_defaults(
    explicit_config: Option<&Path>,
    explicit_store: Option<&Path>,
    explicit_data_dir: Option<&Path>,
    explicit_port: Option<u16>,
) -> Result<ZeroConfigRuntimeDefaults, String> {
    let default_cfg = default_config_path();
    let probe_cfg = explicit_config.unwrap_or(&default_cfg);
    let config_dir = probe_cfg
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("invalid config path '{}'", probe_cfg.display()))?;

    let config_exists = probe_cfg.exists();
    if explicit_config.is_some() && !config_exists {
        return Err(format!("explicit --config file does not exist: {}", probe_cfg.display()));
    }

    let (store_sec, ui_sec) = if config_exists {
        (
            try_load_config_section::<OptionalStoreSection>(probe_cfg, "store")?,
            try_load_config_section::<OptionalUiSection>(probe_cfg, "ui")?,
        )
    } else {
        (OptionalStoreSection::default(), OptionalUiSection::default())
    };

    let resolved_state_dir = explicit_data_dir.map(Path::to_path_buf).unwrap_or_else(default_state_dir);

    let store_path = if let Some(p) = explicit_store {
        let raw = p.to_string_lossy();
        if is_memory_target(&raw) || is_remote_store_target(&raw) {
            return Err(format!(
                "local supervised mode requires a filesystem SQLite store path, got '{raw}'"
            ));
        }
        p.to_path_buf()
    } else if let Some(cfg_store) =
        store_sec.path.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        if is_memory_target(cfg_store) || is_remote_store_target(cfg_store) {
            resolved_state_dir.join("store.db")
        } else {
            expand_tilde_path(cfg_store)
        }
    } else {
        resolved_state_dir.join("store.db")
    };

    let allow_unauthenticated = ui_sec.allow_unauthenticated.unwrap_or(false);
    let device_auth = ui_sec.device_auth.unwrap_or(!allow_unauthenticated);
    let default_bind = if device_auth { DEFAULT_UI_LAN_BIND } else { DEFAULT_UI_BIND };
    let ui_bind = ui_sec
        .bind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_bind)
        .to_string();
    let ui_port = explicit_port.or(ui_sec.port).unwrap_or(DEFAULT_UI_PORT);

    Ok(ZeroConfigRuntimeDefaults {
        config_dir,
        config_path: config_exists.then(|| probe_cfg.to_path_buf()),
        state_dir: resolved_state_dir,
        store_path,
        ui_bind,
        ui_port,
    })
}

#[cfg(feature = "pkg-services")]
const OSS_PLUGINS: &[DefaultPluginEntry] = &[
    #[cfg(feature = "pkg-fs")]
    DefaultPluginEntry {
        name: "fs",
        embedded_manifest: include_str!("../../packages/fs/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-shell")]
    DefaultPluginEntry {
        name: "shell",
        embedded_manifest: include_str!("../../packages/shell/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-codemode")]
    DefaultPluginEntry {
        name: "codemode",
        embedded_manifest: include_str!("../../packages/codemode/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-workbench")]
    DefaultPluginEntry {
        name: "workbench",
        embedded_manifest: include_str!("../../packages/workbench/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-speech2text")]
    DefaultPluginEntry {
        name: "speech2text",
        embedded_manifest: include_str!("../../packages/speech2text/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-workspace")]
    DefaultPluginEntry {
        name: "workspace",
        embedded_manifest: include_str!("../../packages/workspace/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-tape")]
    DefaultPluginEntry {
        name: "tape",
        embedded_manifest: include_str!("../../packages/tape/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-skills")]
    DefaultPluginEntry {
        name: "skills",
        embedded_manifest: include_str!("../../packages/skills/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-knowledge")]
    DefaultPluginEntry {
        name: "knowledge",
        embedded_manifest: include_str!("../../packages/knowledge/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-feedback")]
    DefaultPluginEntry {
        name: "feedback",
        embedded_manifest: include_str!("../../packages/feedback/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-flywheel")]
    DefaultPluginEntry {
        name: "flywheel",
        embedded_manifest: include_str!("../../packages/flywheel/plugin.toml"),
        oop_toml: "enabled = false\ngrant_manifest = true",
    },
    #[cfg(feature = "pkg-gemini")]
    DefaultPluginEntry {
        name: "gemini",
        embedded_manifest: include_str!("../../packages/gemini/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-github")]
    DefaultPluginEntry {
        name: "github",
        embedded_manifest: include_str!("../../packages/github/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-grok")]
    DefaultPluginEntry {
        name: "grok",
        embedded_manifest: include_str!("../../packages/grok/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-slack")]
    DefaultPluginEntry {
        name: "slack",
        embedded_manifest: include_str!("../../packages/slack/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-tasks")]
    DefaultPluginEntry {
        name: "tasks",
        embedded_manifest: include_str!("../../packages/tasks/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-models")]
    DefaultPluginEntry {
        name: "models",
        embedded_manifest: include_str!("../../packages/models/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-telemetry")]
    DefaultPluginEntry {
        name: "telemetry",
        embedded_manifest: include_str!("../../packages/telemetry/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-net")]
    DefaultPluginEntry {
        name: "net",
        embedded_manifest: include_str!("../../packages/net/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-postgres-store")]
    DefaultPluginEntry {
        name: "postgres_store",
        embedded_manifest: include_str!("../../state/postgres/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-compaction")]
    DefaultPluginEntry {
        name: "compaction",
        embedded_manifest: include_str!("../../packages/compaction/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-automations")]
    DefaultPluginEntry {
        name: "automations",
        embedded_manifest: include_str!("../../packages/automations/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-store")]
    DefaultPluginEntry {
        name: "store",
        embedded_manifest: include_str!("../../state/store/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "rbac",
        embedded_manifest: include_str!("../../packages/services/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-swarm")]
    DefaultPluginEntry {
        name: "swarm",
        embedded_manifest: include_str!("../../packages/swarm/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-turn")]
    DefaultPluginEntry {
        name: "turn",
        embedded_manifest: include_str!("../../packages/turn/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-agents")]
    DefaultPluginEntry {
        name: "agents",
        embedded_manifest: include_str!("../../agent/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-claude")]
    DefaultPluginEntry {
        name: "claude",
        embedded_manifest: include_str!("../../packages/claude/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-codex")]
    DefaultPluginEntry {
        name: "codex",
        embedded_manifest: include_str!("../../packages/codex/plugin.toml"),
        oop_toml: "",
    },
    #[cfg(feature = "pkg-acp")]
    DefaultPluginEntry {
        name: "acp",
        embedded_manifest: include_str!("../../packages/acp/plugin.toml"),
        oop_toml: "",
    },
];

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-turn",
))]
pub(crate) fn oss_embedded_plugin_manifests() -> impl Iterator<Item = (&'static str, &'static str)> {
    OSS_PLUGINS.iter().map(|e| (e.name, e.embedded_manifest))
}

#[cfg(feature = "pkg-services")]
pub fn resolve_default_oss_config() -> Result<Option<PathBuf>, String> {
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    materialize_default_plugins_config(
        "imp.default.toml",
        "# Auto-generated default OSS plugin configuration for `imp`.",
        OSS_PLUGINS,
        &[Path::new(&ws)],
    )
    .map(Some)
}

#[cfg(not(feature = "pkg-services"))]
pub fn resolve_default_oss_config() -> Result<Option<PathBuf>, String> {
    Ok(None)
}

#[cfg(feature = "pkg-services")]
pub fn default_oss_plugin_roots() -> Vec<PathBuf> {
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    resolve_default_plugin_manifests(OSS_PLUGINS, &[Path::new(&ws)]).unwrap_or_default()
}

#[cfg(not(feature = "pkg-services"))]
pub fn default_oss_plugin_roots() -> Vec<PathBuf> {
    Vec::new()
}
