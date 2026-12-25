//! MVP Workbench shell plugin (`Workbench`) — declarative `default.layout.json`,
//! icon-only eyes-top/hands-bottom chrome, context-targeted Omnibox, silent
//! secret-masked Feedback, and rolled-up sparse Settings over `core::rpc`.

use impromptu_core::{lock_or_recover, Context, Plugin};
use impromptu_core::config::{load_config_json, resolve_config_path};
use impromptu_core::plugin::{
    resolve_named_plugin_group,
    ConfigReloadParams,
    ConfigReloadResult,
    GroupConfigEntry,
    HelloParams,
    LayoutDecl,
};
use impromptu_turn::plugin::PluginBuilder;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

pub const PLUGIN_NAME: &str = "workbench";
pub const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_LAYOUT_NAME: &str = "default";
pub const DEFAULT_LAYOUT_PATH: &str = "ui/layouts/default.layout.json";
pub const DEFAULT_LAYOUT_JSON: &str = include_str!("../ui/layouts/default.layout.json");
pub const DEFAULT_DRAFT_LIMIT: usize = 64;
pub const MAX_DRAFT_LIMIT: usize = 64;
pub const MAX_PAGE_ID_LEN: usize = 32;
pub const WORKBENCH_STATE_KEY: &str = "workbench.config";

/// Default built-in global keymap (`Mod+1..9`, `Mod+Shift+f`, `Mod+Shift+p`, `Mod+p`).
pub const BUILTIN_GLOBAL_CHORDS: &[(&str, &str)] = &[
    ("Mod+1", "layout.switch_view_1"),
    ("Mod+2", "layout.switch_view_2"),
    ("Mod+3", "layout.switch_view_3"),
    ("Mod+4", "layout.switch_view_4"),
    ("Mod+5", "layout.switch_view_5"),
    ("Mod+6", "layout.switch_view_6"),
    ("Mod+7", "layout.switch_view_7"),
    ("Mod+8", "layout.switch_view_8"),
    ("Mod+9", "layout.switch_view_9"),
    ("Mod+Shift+f", "workbench.feedback.open"),
    ("Mod+Shift+p", "workbench.omnibox.focus"),
    ("Mod+p", "omnibox.focus"),
];

/// Compile-time embedded `/plugin-assets/workbench/<sha16>/*` bundle for standalone `imp` binaries.
pub const EMBEDDED_UI_ASSETS: &[(&str, &[u8])] = &[
    ("plugin.toml", include_bytes!("../plugin.toml")),
    ("ui/bottombar.css", include_bytes!("../ui/bottombar.css")),
    ("ui/dist/approvals.js", include_bytes!("../ui/dist/approvals.js")),
    ("ui/dist/aux_views.js", include_bytes!("../ui/dist/aux_views.js")),
    ("ui/dist/boot.js", include_bytes!("../ui/dist/boot.js")),
    ("ui/dist/bottombar.js", include_bytes!("../ui/dist/bottombar.js")),
    ("ui/dist/construct_host.js", include_bytes!("../ui/dist/construct_host.js")),
    ("ui/dist/drafts.js", include_bytes!("../ui/dist/drafts.js")),
    ("ui/dist/feedback.js", include_bytes!("../ui/dist/feedback.js")),
    ("ui/dist/frame_host.js", include_bytes!("../ui/dist/frame_host.js")),
    ("ui/dist/index.js", include_bytes!("../ui/dist/index.js")),
    ("ui/dist/ios_shell_warm.js", include_bytes!("../ui/dist/ios_shell_warm.js")),
    ("ui/dist/mentions.js", include_bytes!("../ui/dist/mentions.js")),
    ("ui/dist/offline_cache.js", include_bytes!("../ui/dist/offline_cache.js")),
    ("ui/dist/omnibox.js", include_bytes!("../ui/dist/omnibox.js")),
    ("ui/dist/omnibox_bar.js", include_bytes!("../ui/dist/omnibox_bar.js")),
    ("ui/dist/pages.js", include_bytes!("../ui/dist/pages.js")),
    ("ui/dist/provider_onboarding.js", include_bytes!("../ui/dist/provider_onboarding.js")),
    ("ui/dist/settings.js", include_bytes!("../ui/dist/settings.js")),
    ("ui/dist/shell.js", include_bytes!("../ui/dist/shell.js")),
    ("ui/dist/topbar.js", include_bytes!("../ui/dist/topbar.js")),
    ("ui/dist/versions.js", include_bytes!("../ui/dist/versions.js")),
    ("ui/feedback.css", include_bytes!("../ui/feedback.css")),
    ("ui/layouts/default.layout.json", include_bytes!("../ui/layouts/default.layout.json")),
    ("ui/omnibox.css", include_bytes!("../ui/omnibox.css")),
    ("ui/settings.css", include_bytes!("../ui/settings.css")),
    ("ui/shell.css", include_bytes!("../ui/shell.css")),
    ("ui/topbar.css", include_bytes!("../ui/topbar.css")),
];

/// Validates a canonical Workbench page identifier (`^[a-z][a-z0-9_-]{0,31}$`).
pub fn is_valid_page_id(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= MAX_PAGE_ID_LEN
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

const fn default_true() -> bool {
    true
}

const fn default_draft_limit() -> usize {
    DEFAULT_DRAFT_LIMIT
}

/// Typed `[plugins.workbench]` configuration, 1:1 with `plugin.toml` `[groups.config_schema]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkbenchConfig {
    /// Initial Workbench page ID opened when no explicit `?view=` URL parameter is set (`""` = automatic by `default_priority`).
    #[serde(default)]
    #[schemars(length(max = 32), regex(pattern = r"^(|[a-z][a-z0-9_-]{0,31})$"))]
    pub default_view: String,
    /// Enable silent secret-masked viewport capture by default when opening Send Feedback.
    #[serde(default = "default_true")]
    pub feedback_include_screenshot: bool,
    /// Maximum number of non-empty per-target Omnibox drafts persisted locally (`1..=64`).
    #[serde(default = "default_draft_limit")]
    pub draft_limit: usize,
}

impl Default for WorkbenchConfig {
    fn default() -> Self {
        Self {
            default_view: String::new(),
            feedback_include_screenshot: true,
            draft_limit: DEFAULT_DRAFT_LIMIT,
        }
    }
}

impl WorkbenchConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !self.default_view.is_empty() && !is_valid_page_id(&self.default_view) {
            return Err(format!(
                "plugins.workbench.default_view must be empty or match ^[a-z][a-z0-9_-]{{0,31}}$, got {:?}",
                self.default_view
            ));
        }
        if !(1..=MAX_DRAFT_LIMIT).contains(&self.draft_limit) {
            return Err(format!(
                "plugins.workbench.draft_limit must be in 1..={MAX_DRAFT_LIMIT}, got {}",
                self.draft_limit
            ));
        }
        Ok(())
    }

    pub fn from_json_value(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let Some(obj) = value.as_object() else {
            return Err("[plugins.workbench] configuration must be an object".into());
        };
        if obj.is_empty() {
            return Ok(Self::default());
        }
        let cfg: Self = serde_json::from_value(value.clone())
            .map_err(|e| format!("invalid [plugins.workbench] config: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load_from_path(cfg_path: Option<&Path>) -> Result<Self, String> {
        let resolved = match cfg_path {
            Some(p) => Some(resolve_config_path(Some(p)).unwrap_or_else(|| p.to_path_buf())),
            None => resolve_config_path(None),
        };
        let Some(path) = resolved else {
            return Ok(Self::default());
        };
        if !path.exists() {
            return Ok(Self::default());
        }
        let root = load_config_json(&path)?;
        let entry =
            resolve_named_plugin_group(root.as_object(), "agent", PLUGIN_NAME, true, None, None)?;
        if !entry.enabled || entry.config.is_null() {
            return Ok(Self::default());
        }
        Self::from_json_value(&entry.config)
    }
}

/// First-party `Workbench` plugin (`plugins/workbench`) with zero sibling-plugin coupling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Workbench {
    pub config: WorkbenchConfig,
}

impl Workbench {
    pub fn new(config: WorkbenchConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self { config })
    }

    pub fn default_layout_value() -> Result<Value, String> {
        serde_json::from_str(DEFAULT_LAYOUT_JSON)
            .map_err(|e| format!("parse {DEFAULT_LAYOUT_PATH}: {e}"))
    }
}

impl Plugin for Workbench {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.config.validate()?;
        ctx.extensions.insert(self.config.clone());
        Ok(())
    }
}

/// In-process and out-of-process `core::rpc` runtime for `plugins/workbench`.
#[derive(Debug, Clone)]
pub struct WorkbenchRuntime {
    enabled: Arc<Mutex<bool>>,
    config: Arc<Mutex<WorkbenchConfig>>,
    startup_err: Option<String>,
}

impl Default for WorkbenchRuntime {
    fn default() -> Self {
        Self {
            enabled: Arc::new(Mutex::new(true)),
            config: Arc::new(Mutex::new(WorkbenchConfig::default())),
            startup_err: None,
        }
    }
}

impl WorkbenchRuntime {
    pub fn new(config: WorkbenchConfig) -> Self {
        let startup_err = config.validate().err();
        Self {
            enabled: Arc::new(Mutex::new(true)),
            config: Arc::new(Mutex::new(config)),
            startup_err,
        }
    }

    pub fn from_config_path(cfg_path: Option<&Path>) -> Self {
        match WorkbenchConfig::load_from_path(cfg_path) {
            Ok(cfg) => Self::new(cfg),
            Err(err) => Self {
                enabled: Arc::new(Mutex::new(true)),
                config: Arc::new(Mutex::new(WorkbenchConfig::default())),
                startup_err: Some(err),
            },
        }
    }

    pub fn effective_config(&self) -> WorkbenchConfig {
        lock_or_recover(&self.config).clone()
    }

    pub fn is_enabled(&self) -> bool {
        *lock_or_recover(&self.enabled)
    }

    fn apply_config_candidate(
        &self,
        group_entry: Option<&GroupConfigEntry>,
        plugin_cfg: &Value,
        preserve_when_empty: bool,
    ) -> Result<bool, String> {
        let enabled = group_entry.is_none_or(|e| e.enabled);
        if !enabled {
            *lock_or_recover(&self.enabled) = false;
            return Ok(false);
        }
        let next = if let Some(entry) = group_entry.filter(|e| !e.config.is_null()) {
            Some(WorkbenchConfig::from_json_value(&entry.config)?)
        } else if plugin_cfg.as_object().is_some_and(|o| !o.is_empty()) {
            Some(WorkbenchConfig::from_json_value(plugin_cfg)?)
        } else if preserve_when_empty {
            None
        } else {
            Some(WorkbenchConfig::default())
        };
        *lock_or_recover(&self.enabled) = true;
        if let Some(cfg) = next {
            *lock_or_recover(&self.config) = cfg;
        }
        Ok(true)
    }

    fn handle_hello(&self, params: &HelloParams) -> Result<bool, RpcError> {
        if let Some(ref err) = self.startup_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        self.apply_config_candidate(params.group_configs.get(PLUGIN_NAME), &params.config, true)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
    }

    fn handle_reload(&self, params: &ConfigReloadParams) -> Result<ConfigReloadResult, RpcError> {
        let enabled = self
            .apply_config_candidate(params.group_configs.get(PLUGIN_NAME), &params.config, false)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let active_groups = if enabled { vec![PLUGIN_NAME.to_string()] } else { Vec::new() };
        Ok(ConfigReloadResult {
            ok: true,
            active_groups,
            tools: Vec::new(),
            events: Vec::new(),
        })
    }
}

pub fn plugin_builder(runtime: WorkbenchRuntime) -> PluginBuilder {
    let rt_hello = runtime.clone();
    let rt_reload = runtime;
    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config::<WorkbenchConfig>()
        .on_hello(move |params, reply, _slot| {
            let enabled = rt_hello.handle_hello(&params)?;
            if enabled {
                reply.layouts.push(LayoutDecl {
                    name: DEFAULT_LAYOUT_NAME.to_string(),
                    path: DEFAULT_LAYOUT_PATH.to_string(),
                });
            } else {
                reply.layouts.clear();
            }
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let rt = rt_reload.clone();
            async move { rt.handle_reload(&params) }
        })
}

pub async fn run_plugin_io<R, W>(
    reader: R,
    writer: W,
    runtime: WorkbenchRuntime,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder(runtime).serve_io(reader, writer).await
}

pub async fn run_stdio_plugin_with_io<R, W>(
    cfg_path: Option<&Path>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io(reader, writer, WorkbenchRuntime::from_config_path(cfg_path)).await
}

pub async fn run_stdio_plugin(cfg_path: Option<&Path>) -> Result<(), String> {
    plugin_builder(WorkbenchRuntime::from_config_path(cfg_path)).serve_stdio().await
}
