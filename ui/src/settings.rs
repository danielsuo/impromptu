//! `[ui]` settings TOML schema, defaults, validation, and runtime resolution.

use crate::config::{ensure_obj, set_if_missing};
use crate::shortcuts::{
    merge_shortcut_defaults, shortcuts_schema_fields, validate_shortcut_chord,
    validate_shortcut_collisions, validate_shortcuts, validate_shortcuts_value, ShortcutsConfig,
};
use crate::surface_verify::verify_view_spec_json;
use crate::ServerConfig;
use impromptu_core::config::{opt_trimmed, resolve_config_path, try_load_config_section};
use impromptu_core::plugin::is_valid_plugin_ident;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// `[ui]` configuration section parsed from `config.toml` / JSON5.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub enabled: bool,
    pub bind: Option<String>,
    pub port: Option<u16>,
    pub allow_remote: Option<bool>,
    pub allow_unauthenticated: Option<bool>,
    pub auth_token: Option<String>,
    pub hot_reload: Option<bool>,
    pub allow_restart: Option<bool>,
    pub construction_mode: Option<bool>,
    pub frontend_dir: Option<String>,
    pub stale_after_secs: Option<u64>,
    pub poll_ms: Option<u64>,
    pub developer_mode: Option<bool>,
    pub theme: Option<String>,
    pub color_scheme: Option<String>,
    pub density: Option<String>,
    pub contrast: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo_fg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo_bg: Option<String>,
    pub user_name: Option<String>,
}

pub const BUILTIN_UI_THEME_IDS: &[&str] =
    &["default", "warm-paper", "terminal", "terminal-one-dark"];
pub const DEFAULT_UI_THEME_ID: &str = "terminal-one-dark";
pub const DEFAULT_UI_COLOR_SCHEME: &str = "dark";
pub const UI_COLOR_SCHEME_VALUES: &[&str] = &["system", "light", "dark"];
pub const UI_DENSITY_VALUES: &[&str] = &["compact", "default", "comfortable"];
pub const UI_CONTRAST_VALUES: &[&str] = &["system", "normal", "more"];

impl UiConfig {
    pub fn load_from_path(cfg: Option<&Path>) -> Result<Self, String> {
        let Some(p) = resolve_config_path(cfg) else {
            return Ok(Self::default());
        };
        if !p.exists() {
            return Ok(Self::default());
        }
        let mut loaded: Self = try_load_config_section(&p, "ui")?;
        loaded.normalize_logo_colors()?;
        Ok(loaded)
    }

    pub(crate) fn normalize_logo_colors(&mut self) -> Result<(), String> {
        if let Some(ref raw) = self.logo_fg {
            self.logo_fg = Some(crate::logo::validate_logo_color(raw, "ui.logo_fg")?);
        }
        if let Some(ref raw) = self.logo_bg {
            self.logo_bg = Some(crate::logo::validate_logo_color(raw, "ui.logo_bg")?);
        }
        Ok(())
    }
}

pub fn load_ui_config(cfg: Option<&Path>) -> Result<UiConfig, String> {
    UiConfig::load_from_path(cfg)
}

pub fn is_ui_enabled(cfg: Option<&Path>) -> Result<bool, String> {
    Ok(UiConfig::load_from_path(cfg)?.enabled)
}

pub(crate) const UI_RESTART_REQUIRED_KEYS: &[&str] = &[
    "ui.enabled",
    "ui.bind",
    "ui.port",
    "ui.allow_remote",
    "ui.allow_unauthenticated",
    "ui.auth_token",
    "ui.hot_reload",
    "ui.allow_restart",
    "ui.frontend_dir",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UiFeedbackTomlConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    pub script: Option<String>,
    pub args: Vec<String>,
    pub timeout_secs: Option<u64>,
}

/// Validates and trims an optional `[ui.feedback].channel` name using the canonical swarm channel
/// grammar (`[a-z0-9_-]+` or `imp::<plugin>`, `1..=64` bytes), rejecting empty/control chars.
pub(crate) fn validate_feedback_channel(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("ui.feedback.channel must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("ui.feedback.channel must not be empty".into());
    }
    if !impromptu_swarm::is_valid_channel_name(trimmed) {
        return Err(format!(
            "ui.feedback.channel '{trimmed}' must be 1..=64 chars of lowercase letters, digits, '-', '_', or 'imp::<plugin>'"
        ));
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UiFeedbackState {
    pub developer_mode: bool,
    pub feedback_configured: bool,
    pub hook_configured: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UiCommandTomlConfig {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UiTomlConfig {
    #[serde(flatten)]
    pub core: UiConfig,
    pub shortcuts: ShortcutsConfig,
    pub feedback: UiFeedbackTomlConfig,
    pub commands: BTreeMap<String, UiCommandTomlConfig>,
    pub views: BTreeMap<String, Value>,
}

pub(crate) fn validate_ui_command_kind(kind: &str, field: &str) -> Result<(), String> {
    match kind {
        "open_window" | "split_pane" | "tmux_cmd" | "api_call" | "store_commit" | "node"
        | "message" | "tool" | "widget_action" | "insert_mention" | "focus_pane"
        | "focus_node" => Ok(()),
        _ => Err(format!(
            "{field} must be one of open_window, split_pane, tmux_cmd, api_call, store_commit, node, message, tool, widget_action, insert_mention, focus_pane, focus_node"
        )),
    }
}

fn validate_and_normalize_ui_commands_map(
    cmds: &mut BTreeMap<String, UiCommandTomlConfig>,
) -> Result<BTreeMap<String, String>, String> {
    let mut cmd_shortcuts = BTreeMap::new();
    for (id, cmd) in cmds.iter_mut() {
        if id.trim().is_empty() {
            return Err("ui.commands key must not be empty".into());
        }
        if cmd.title.trim().is_empty() {
            return Err(format!("ui.commands.{id}.title must be a non-empty string"));
        }
        if let Some(ref k) = cmd.kind {
            validate_ui_command_kind(k.trim(), &format!("ui.commands.{id}.kind"))?;
        }
        if cmd.aliases.iter().any(|a| a.trim().is_empty()) {
            return Err(format!("ui.commands.{id}.aliases entries must not be empty"));
        }
        if let Some(ref raw_sc) = cmd.shortcut {
            let canon = validate_shortcut_chord(&format!("commands.{id}"), raw_sc)?;
            if canon.is_empty() {
                cmd.shortcut = None;
            } else {
                cmd.shortcut = Some(canon.clone());
                cmd_shortcuts.insert(id.clone(), canon);
            }
        }
    }
    Ok(cmd_shortcuts)
}

fn validate_ui_views_map(views: &BTreeMap<String, Value>) -> Result<(), String> {
    for (kind, spec) in views {
        if !is_valid_plugin_ident(kind) {
            return Err(format!("ui.views.{kind}: invalid view kind identifier"));
        }
        let raw = serde_json::to_string(spec)
            .map_err(|e| format!("ui.views.{kind}: failed to encode spec: {e}"))?;
        verify_view_spec_json(&raw, false).map_err(|diags| {
            let summary = diags
                .iter()
                .take(3)
                .map(|d| format!("{} [{}]: {}", d.path, d.code, d.message))
                .collect::<Vec<_>>()
                .join("; ");
            format!("ui.views.{kind}: invalid ViewSpec: {summary}")
        })?;
    }
    Ok(())
}

pub(crate) fn load_ui_settings(cfg_p: Option<&Path>) -> Result<UiTomlConfig, String> {
    let Some(p) = resolve_config_path(cfg_p) else {
        return Ok(UiTomlConfig::default());
    };
    let mut cfg: UiTomlConfig = try_load_config_section(&p, "ui")?;
    cfg.core.normalize_logo_colors()?;
    cfg.shortcuts = validate_shortcuts(&cfg.shortcuts)?;
    let cmd_shortcuts = validate_and_normalize_ui_commands_map(&mut cfg.commands)?;
    validate_shortcut_collisions(&cfg.shortcuts, &cmd_shortcuts)?;
    validate_ui_views_map(&cfg.views)?;
    if let Some(ref raw_ch) = cfg.feedback.channel {
        cfg.feedback.channel = Some(validate_feedback_channel(raw_ch)?);
    }
    Ok(cfg)
}

impl UiTomlConfig {
    pub(crate) fn feedback_state(&self, feedback_plugin_enabled: bool) -> UiFeedbackState {
        let hook_configured = opt_trimmed(self.feedback.script.as_deref()).is_some();
        let channel_configured = opt_trimmed(self.feedback.channel.as_deref()).is_some();
        UiFeedbackState {
            developer_mode: self.core.developer_mode.unwrap_or(false),
            feedback_configured: hook_configured || channel_configured || feedback_plugin_enabled,
            hook_configured,
        }
    }
}

pub(crate) fn load_ui_feedback_config(
    cfg_p: Option<&Path>,
) -> Result<(bool, UiFeedbackTomlConfig), String> {
    let ui_toml = load_ui_settings(cfg_p)?;
    Ok((ui_toml.core.developer_mode.unwrap_or(false), ui_toml.feedback))
}

pub fn ui_config_hot_reload(cfg_p: Option<&Path>) -> Result<Option<bool>, String> {
    let Some(p) = resolve_config_path(cfg_p) else {
        return Ok(None);
    };
    let ui_toml: UiTomlConfig = try_load_config_section(&p, "ui")?;
    Ok(ui_toml.core.hot_reload)
}

pub fn resolve_ui_auth_token(
    cli: Option<&str>,
    cfg_p: Option<&Path>,
) -> Result<Option<String>, String> {
    if let Some(tok) = opt_trimmed(cli) {
        return Ok(Some(tok));
    }
    for env_key in ["IMP_UI_TOKEN", "IMP_UI_AUTH_TOKEN"] {
        if let Some(tok) = opt_trimmed(std::env::var(env_key).ok().as_deref()) {
            return Ok(Some(tok));
        }
    }
    let Some(p) = resolve_config_path(cfg_p) else {
        return Ok(None);
    };
    let ui_toml: UiTomlConfig = try_load_config_section(&p, "ui")?;
    Ok(opt_trimmed(ui_toml.core.auth_token.as_deref()))
}

pub(crate) fn apply_ui_runtime_defaults(cfg: &ServerConfig, disk: &mut Map<String, Value>) {
    let ui_obj = ensure_obj(disk, "ui");
    set_if_missing(ui_obj, "enabled", json!(false));
    set_if_missing(ui_obj, "bind", json!(cfg.bind));
    if cfg.port > 0 {
        set_if_missing(ui_obj, "port", json!(cfg.port));
    } else {
        set_if_missing(ui_obj, "port", Value::Null);
    }
    set_if_missing(ui_obj, "allow_remote", json!(cfg.allow_remote));
    set_if_missing(ui_obj, "allow_unauthenticated", json!(cfg.allow_unauthenticated));
    set_if_missing(ui_obj, "hot_reload", json!(cfg.hot_reload));
    set_if_missing(ui_obj, "allow_restart", json!(cfg.allow_restart));
    set_if_missing(ui_obj, "construction_mode", json!(cfg.construction_mode));
    set_if_missing(ui_obj, "stale_after_secs", json!(cfg.stale_after_secs));
    set_if_missing(ui_obj, "poll_ms", json!(cfg.poll_ms));
    set_if_missing(ui_obj, "developer_mode", json!(false));
    set_if_missing(ui_obj, "theme", Value::Null);
    if let Some(ref fe) = cfg.frontend_dir {
        set_if_missing(ui_obj, "frontend_dir", json!(fe.to_string_lossy().to_string()));
    } else {
        set_if_missing(ui_obj, "frontend_dir", Value::Null);
    }
    // Note: `ui.auth_token` stays omitted from `config.ui` when not persisted on disk
    // so runtime/env tokens are never fabricated into config.toml on save; `schema`
    // still exposes `ui.auth_token` in the Settings view.
    merge_shortcut_defaults(ui_obj);
    let fb_obj = ensure_obj(ui_obj, "feedback");
    set_if_missing(fb_obj, "channel", Value::Null);
    set_if_missing(fb_obj, "script", Value::Null);
    set_if_missing(fb_obj, "timeout_secs", json!(30));
}

fn validate_non_empty_opt_string(v: &Value, label: &str) -> Result<(), String> {
    if v.is_null() {
        return Ok(());
    }
    let s = v
        .as_str()
        .ok_or_else(|| format!("{label} must be a string"))?;
    if s.trim().is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    Ok(())
}

pub(crate) fn validate_ui_settings_value(ui: &Value) -> Result<(), String> {
    let ui_obj = ui
        .as_object()
        .ok_or_else(|| "[ui] must be an object/table".to_string())?;
    if let Some(bind) = ui_obj.get("bind") {
        validate_non_empty_opt_string(bind, "ui.bind")?;
    }
    if let Some(port) = ui_obj.get("port") {
        if !port.is_null() {
            let p = port
                .as_u64()
                .ok_or_else(|| "ui.port must be an integer between 1 and 65535".to_string())?;
            if !(1..=65535).contains(&p) {
                return Err("ui.port must be between 1 and 65535".into());
            }
        }
    }
    for key in ["stale_after_secs", "poll_ms"] {
        if let Some(v) = ui_obj.get(key) {
            if !v.is_null() {
                let n = v
                    .as_u64()
                    .ok_or_else(|| format!("ui.{key} must be a positive integer"))?;
                if n == 0 {
                    return Err(format!("ui.{key} must be >= 1"));
                }
            }
        }
    }
    for key in [
        "enabled",
        "allow_remote",
        "allow_unauthenticated",
        "hot_reload",
        "allow_restart",
        "construction_mode",
        "developer_mode",
    ] {
        if let Some(v) = ui_obj.get(key) {
            if !v.is_null() && !v.is_boolean() {
                return Err(format!("ui.{key} must be a boolean"));
            }
        }
    }
    if let Some(fe) = ui_obj.get("frontend_dir") {
        validate_non_empty_opt_string(fe, "ui.frontend_dir")?;
    }
    if let Some(tok) = ui_obj.get("auth_token") {
        validate_non_empty_opt_string(tok, "ui.auth_token")?;
    }
    if let Some(theme) = ui_obj.get("theme") {
        validate_non_empty_opt_string(theme, "ui.theme")?;
    }
    if let Some(un) = ui_obj.get("user_name") {
        validate_non_empty_opt_string(un, "ui.user_name")?;
    }
    for (k, allowed) in [
        ("color_scheme", UI_COLOR_SCHEME_VALUES),
        ("density", UI_DENSITY_VALUES),
        ("contrast", UI_CONTRAST_VALUES),
    ] {
        if let Some(v) = ui_obj.get(k).filter(|v| !v.is_null()) {
            let ok = v.as_str().is_some_and(|s| allowed.contains(&s));
            if !ok {
                return Err(format!("ui.{k} must be one of {}", allowed.join(", ")));
            }
        }
    }
    for key in ["logo_fg", "logo_bg"] {
        if let Some(v) = ui_obj.get(key).filter(|v| !v.is_null()) {
            let raw = v
                .as_str()
                .ok_or_else(|| format!("ui.{key} must be a hex color (#RGB or #RRGGBB)"))?;
            crate::logo::validate_logo_color(raw, &format!("ui.{key}"))?;
        }
    }
    if ui_obj.get("allow_unauthenticated").and_then(Value::as_bool) == Some(true)
        && ui_obj.get("auth_token").is_some_and(|v| !v.is_null())
    {
        return Err("ui.allow_unauthenticated cannot be true when ui.auth_token is set".into());
    }
    if let Some(sc_val) = ui_obj.get("shortcuts") {
        validate_shortcuts_value(sc_val)?;
    }
    let cmd_shortcuts = if let Some(cmds_val) = ui_obj.get("commands") {
        validate_ui_commands_value(cmds_val)?
    } else {
        BTreeMap::new()
    };
    if !cmd_shortcuts.is_empty() {
        let sc: ShortcutsConfig = match ui_obj.get("shortcuts") {
            Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid [ui.shortcuts]: {e}"))?,
            _ => ShortcutsConfig::default(),
        };
        let sc = validate_shortcuts(&sc)?;
        validate_shortcut_collisions(&sc, &cmd_shortcuts)?;
    }
    if let Some(views_val) = ui_obj.get("views") {
        validate_ui_views_value(views_val)?;
    }
    if let Some(fb_val) = ui_obj.get("feedback") {
        if !fb_val.is_null() {
            let fb_obj = fb_val
                .as_object()
                .ok_or_else(|| "[ui.feedback] must be an object/table".to_string())?;
            if let Some(ch) = fb_obj.get("channel") {
                if !ch.is_null() {
                    let raw = ch
                        .as_str()
                        .ok_or_else(|| "ui.feedback.channel must be a string".to_string())?;
                    validate_feedback_channel(raw)?;
                }
            }
            if let Some(script) = fb_obj.get("script") {
                validate_non_empty_opt_string(script, "ui.feedback.script")?;
            }
            if let Some(args) = fb_obj.get("args") {
                if !args.is_null() {
                    let arr = args
                        .as_array()
                        .ok_or_else(|| "ui.feedback.args must be an array of strings".to_string())?;
                    for (i, item) in arr.iter().enumerate() {
                        if !item.is_string() {
                            return Err(format!("ui.feedback.args[{i}] must be a string"));
                        }
                    }
                }
            }
            if let Some(t) = fb_obj.get("timeout_secs") {
                if !t.is_null() {
                    let secs = t.as_u64().ok_or_else(|| {
                        "ui.feedback.timeout_secs must be a positive integer".to_string()
                    })?;
                    if !(1..=300).contains(&secs) {
                        return Err(
                            "ui.feedback.timeout_secs must be between 1 and 300".to_string()
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn ui_schema_sections() -> Vec<Value> {
    vec![
        json!({
            "section": "ui",
            "title": "[ui]",
            "fields": [
                { "key": "enabled", "type": "boolean", "default": false, "restart_required": true, "description": "Start embedded HTTP+SSE UI alongside agent" },
                { "key": "bind", "type": "string", "default": "127.0.0.1", "restart_required": true, "description": "HTTP bind host" },
                { "key": "port", "type": "number", "nullable": true, "default": Value::Null, "restart_required": true, "description": "HTTP listen port (1-65535)" },
                { "key": "allow_remote", "type": "boolean", "default": false, "restart_required": true, "description": "Allow non-loopback requests" },
                { "key": "allow_unauthenticated", "type": "boolean", "default": false, "restart_required": true, "description": "Allow non-loopback UI bind without auth_token (trusted networks only)" },
                { "key": "auth_token", "type": "string", "nullable": true, "secret": true, "default": Value::Null, "restart_required": true, "description": "Bearer auth token (redacted on disk)" },
                { "key": "hot_reload", "type": "boolean", "default": true, "restart_required": true, "description": "Watch frontend assets and server binary for live reload" },
                { "key": "allow_restart", "type": "boolean", "default": true, "restart_required": true, "description": "Allow in-UI server hot restart via /api/restart" },
                { "key": "construction_mode", "type": "boolean", "default": true, "description": "Enable staged UI construction choreography (default on)" },
                { "key": "frontend_dir", "type": "string", "nullable": true, "default": Value::Null, "restart_required": true, "description": "Override compiled UI assets directory" },
                { "key": "stale_after_secs", "type": "number", "default": 120, "description": "Agent offline threshold in seconds" },
                { "key": "poll_ms", "type": "number", "default": 250, "description": "Store poll interval in milliseconds" },
                { "key": "developer_mode", "type": "boolean", "default": false, "description": "Enable developer-mode feedback tools" },
                { "key": "theme", "type": "string", "nullable": true, "default": Value::Null, "description": "Active plugin theme ID (e.g. plugin:theme_id or default)" },
                { "key": "logo_fg", "type": "string", "nullable": true, "default": crate::logo::DEFAULT_LOGO_FG, "description": "Logo glyph hex color (#RGB or #RRGGBB)" },
                { "key": "logo_bg", "type": "string", "nullable": true, "default": crate::logo::DEFAULT_LOGO_BG, "description": "Logo background hex color (#RGB or #RRGGBB)" },
                { "key": "user_name", "type": "string", "nullable": true, "default": Value::Null, "description": "Display handle for human-authored messages (defaults to OS username)" },
            ],
        }),
        json!({
            "section": "ui.shortcuts",
            "title": "[ui.shortcuts]",
            "fields": shortcuts_schema_fields(),
        }),
        json!({
            "section": "ui.commands",
            "title": "[ui.commands]",
            "fields": [],
        }),
        json!({
            "section": "ui.views",
            "title": "[ui.views]",
            "fields": [],
        }),
        json!({
            "section": "ui.feedback",
            "title": "[ui.feedback]",
            "fields": [
                { "key": "channel", "type": "string", "nullable": true, "default": Value::Null, "description": "Optional chat channel where submitted feedback is posted as a root message" },
                { "key": "script", "type": "string", "nullable": true, "default": Value::Null, "description": "External script invoked by feedback sender" },
                { "key": "timeout_secs", "type": "number", "nullable": true, "default": 30, "description": "Feedback script timeout in seconds (1-300)" },
                { "key": "args", "type": "array", "nullable": true, "default": [], "description": "Extra CLI arguments passed to feedback script" },
            ],
        }),
    ]
}

fn validate_ui_commands_value(val: &Value) -> Result<BTreeMap<String, String>, String> {
    let mut cmd_shortcuts = BTreeMap::new();
    if val.is_null() {
        return Ok(cmd_shortcuts);
    }
    let map = val
        .as_object()
        .ok_or_else(|| "[ui.commands] must be an object/table".to_string())?;
    for (id, entry) in map {
        if id.trim().is_empty() {
            return Err("ui.commands key must not be empty".into());
        }
        let obj = entry
            .as_object()
            .ok_or_else(|| format!("[ui.commands.{id}] must be an object/table"))?;
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if title.is_empty() {
            return Err(format!("ui.commands.{id}.title must be a non-empty string"));
        }
        for key in ["subtitle", "description", "target", "method", "shortcut"] {
            if let Some(v) = obj.get(key) {
                validate_non_empty_opt_string(v, &format!("ui.commands.{id}.{key}"))?;
            }
        }
        if let Some(sc_v) = obj.get("shortcut").and_then(Value::as_str) {
            let canon = validate_shortcut_chord(&format!("commands.{id}"), sc_v)?;
            if !canon.is_empty() {
                cmd_shortcuts.insert(id.clone(), canon);
            }
        }
        if let Some(kind_v) = obj.get("kind") {
            if !kind_v.is_null() {
                let k = kind_v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("ui.commands.{id}.kind must be a non-empty string"))?;
                validate_ui_command_kind(k, &format!("ui.commands.{id}.kind"))?;
            }
        }
        if let Some(aliases_v) = obj.get("aliases") {
            if !aliases_v.is_null() {
                let arr = aliases_v
                    .as_array()
                    .ok_or_else(|| format!("ui.commands.{id}.aliases must be an array of strings"))?;
                for (idx, item) in arr.iter().enumerate() {
                    if item.as_str().map(str::trim).is_none_or(str::is_empty) {
                        return Err(format!(
                            "ui.commands.{id}.aliases[{idx}] must be a non-empty string"
                        ));
                    }
                }
            }
        }
    }
    Ok(cmd_shortcuts)
}

fn validate_ui_views_value(val: &Value) -> Result<(), String> {
    if val.is_null() {
        return Ok(());
    }
    let map = val
        .as_object()
        .ok_or_else(|| "[ui.views] must be an object/table".to_string())?;
    let mut views = BTreeMap::new();
    for (k, v) in map {
        views.insert(k.clone(), v.clone());
    }
    validate_ui_views_map(&views)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_ui_settings_and_auth_token_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_p = dir.path().join("ui.toml");
        std::fs::write(
            &cfg_p,
            "[ui]\nhot_reload = false\nallow_restart = false\ndeveloper_mode = true\nauth_token = \"tok-abc\"\n[ui.feedback]\nscript = \"/bin/true\"\n",
        )
        .unwrap();

        let loaded = load_ui_settings(Some(&cfg_p)).unwrap();
        assert!(!loaded.core.enabled);
        assert_eq!(loaded.core.hot_reload, Some(false));
        assert_eq!(loaded.core.allow_restart, Some(false));
        assert_eq!(loaded.core.developer_mode, Some(true));
        assert_eq!(loaded.core.auth_token.as_deref(), Some("tok-abc"));
        assert_eq!(loaded.feedback.script.as_deref(), Some("/bin/true"));
        assert_eq!(ui_config_hot_reload(Some(&cfg_p)).unwrap(), Some(false));
        assert_eq!(
            resolve_ui_auth_token(Some("cli-tok"), Some(&cfg_p)).unwrap().as_deref(),
            Some("cli-tok")
        );
    }

    #[test]
    fn validate_ui_settings_accepts_null_optionals_and_rejects_bad_types() {
        let ok = json!({
            "enabled": false,
            "bind": "127.0.0.1",
            "port": Value::Null,
            "allow_unauthenticated": true,
            "auth_token": Value::Null,
            "construction_mode": true,
            "developer_mode": false,
            "frontend_dir": Value::Null,
            "feedback": { "script": Value::Null },
            "shortcuts": { "open_settings": "Mod+," }
        });
        assert!(validate_ui_settings_value(&ok).is_ok());
        assert!(validate_ui_settings_value(&json!({"enabled": "yes"})).is_err());
        assert!(validate_ui_settings_value(&json!({"allow_restart": "yes"})).is_err());
        assert!(validate_ui_settings_value(&json!({"allow_unauthenticated": "yes"})).is_err());
        assert!(
            validate_ui_settings_value(&json!({"allow_unauthenticated": true, "auth_token": "tok"}))
                .is_err()
        );
        assert!(validate_ui_settings_value(&json!({"port": 0})).is_err());
        assert!(validate_ui_settings_value(&json!({"frontend_dir": ""})).is_err());
        assert!(validate_ui_settings_value(&json!({"construction_mode": "yes"})).is_err());
        assert!(validate_ui_settings_value(&json!({"developer_mode": "yes"})).is_err());
        assert!(validate_ui_settings_value(&json!({"feedback": {"timeout_secs": 999}})).is_err());
        assert!(validate_ui_settings_value(&json!({"feedback": {"channel": Value::Null}})).is_ok());
        assert!(validate_ui_settings_value(&json!({"feedback": {"channel": "main"}})).is_ok());
        assert!(
            validate_ui_settings_value(&json!({"feedback": {"channel": "imp::flywheel"}})).is_ok()
        );
        for bad in ["", "   ", "imp::flywheel\n", "a\0b", "bad channel", "../x", "IMP::Flywheel", "#main"] {
            assert!(
                validate_ui_settings_value(&json!({"feedback": {"channel": bad}})).is_err(),
                "expected invalid ui.feedback.channel {bad:?} to be rejected"
            );
        }
        assert!(validate_ui_settings_value(&json!({"feedback": {"channel": 42}})).is_err());
        let serialized = serde_json::to_value(UiFeedbackTomlConfig::default()).unwrap();
        assert!(
            serialized.get("channel").is_none(),
            "None channel must be omitted when serialized: {serialized}"
        );
        let dir = tempfile::tempdir().unwrap();
        let bad_cfg = dir.path().join("bad_fb_ch.toml");
        std::fs::write(&bad_cfg, "[ui.feedback]\nchannel = \"bad\\nchan\"\n").unwrap();
        assert!(load_ui_settings(Some(&bad_cfg)).is_err());
        let ok_cfg = dir.path().join("ok_fb_ch.toml");
        std::fs::write(&ok_cfg, "[ui.feedback]\nchannel = \" imp::flywheel \"\n").unwrap();
        assert_eq!(
            load_ui_settings(Some(&ok_cfg)).unwrap().feedback.channel.as_deref(),
            Some("imp::flywheel")
        );
        let mut default_ui = load_ui_settings(None).unwrap();
        let fb_off = default_ui.feedback_state(false);
        assert!(!fb_off.developer_mode && !fb_off.feedback_configured && !fb_off.hook_configured);
        let fb_plugin = default_ui.feedback_state(true);
        assert!(fb_plugin.feedback_configured && !fb_plugin.hook_configured);
        default_ui.feedback.channel = Some("imp::flywheel".into());
        let fb_chan = default_ui.feedback_state(false);
        assert!(fb_chan.feedback_configured && !fb_chan.hook_configured);
        default_ui.feedback.channel = None;
        default_ui.feedback.script = Some("/bin/true".into());
        let fb_hook = default_ui.feedback_state(false);
        assert!(fb_hook.feedback_configured && fb_hook.hook_configured);
    }

    #[test]
    fn ui_commands_toml_load_and_validation() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_p = dir.path().join("commands.toml");
        std::fs::write(
            &cfg_p,
            "[ui.commands.open_models]\ntitle = \"Open Models\"\nkind = \"open_window\"\ntarget = \"Models\"\naliases = [\"models\"]\n",
        )
        .unwrap();

        let loaded = load_ui_settings(Some(&cfg_p)).unwrap();
        let cmd = loaded.commands.get("open_models").expect("open_models command");
        assert_eq!(cmd.title, "Open Models");
        assert_eq!(cmd.kind.as_deref(), Some("open_window"));
        assert_eq!(cmd.target.as_deref(), Some("Models"));
        assert_eq!(cmd.aliases, vec!["models"]);

        assert!(validate_ui_settings_value(&json!({
            "commands": {
                "bad": { "title": "", "kind": "open_window" }
            }
        }))
        .is_err());
        assert!(validate_ui_settings_value(&json!({
            "commands": {
                "bad_kind": { "title": "Oops", "kind": "bogus_kind" }
            }
        }))
        .is_err());
        assert!(validate_ui_settings_value(&json!({
            "commands": {
                "bad_alias": { "title": "Ok", "aliases": [""] }
            }
        }))
        .is_err());
    }

    #[test]
    fn loads_ui_config_with_disabled_default_and_strict_type_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing.toml");
        assert_eq!(load_ui_config(Some(&missing)).unwrap(), UiConfig::default());
        assert!(!is_ui_enabled(Some(&missing)).unwrap());

        let omitted = tmp.path().join("omitted.toml");
        std::fs::write(&omitted, "[store]\npath = \"/tmp/s.db\"\n").unwrap();
        assert!(!is_ui_enabled(Some(&omitted)).unwrap());

        let enabled = tmp.path().join("enabled.toml");
        std::fs::write(
            &enabled,
            "[ui]\nenabled = true\nbind = \"0.0.0.0\"\nport = 7700\nallow_remote = true\nallow_unauthenticated = true\n",
        )
        .unwrap();
        let ui_cfg = load_ui_config(Some(&enabled)).unwrap();
        assert!(ui_cfg.enabled);
        assert_eq!(ui_cfg.bind.as_deref(), Some("0.0.0.0"));
        assert_eq!(ui_cfg.port, Some(7700));
        assert_eq!(ui_cfg.allow_remote, Some(true));
        assert_eq!(ui_cfg.allow_unauthenticated, Some(true));
        assert!(is_ui_enabled(Some(&enabled)).unwrap());

        let bad = tmp.path().join("bad.toml");
        std::fs::write(&bad, "[ui]\nenabled = \"yes\"\n").unwrap();
        assert!(is_ui_enabled(Some(&bad)).is_err());
    }

    #[test]
    fn logo_color_config_normalizes_rejects_invalid_and_is_rollback_safe() {
        let default_json = serde_json::to_value(UiConfig::default()).unwrap();
        assert!(default_json.get("logo_fg").is_none(), "unset logo_fg must be omitted");
        assert!(default_json.get("logo_bg").is_none(), "unset logo_bg must be omitted");

        // .prev rollback compatibility: an older `[ui]` struct without logo_fg/logo_bg
        // deserializes cleanly from a config that sets both keys.
        #[derive(Debug, Default, Deserialize, PartialEq, Eq)]
        #[serde(default)]
        struct PrevUiConfig {
            enabled: bool,
            theme: Option<String>,
        }
        let with_logo = UiConfig {
            enabled: true,
            theme: Some("warm-paper".into()),
            logo_fg: Some("#fff0d4".into()),
            logo_bg: Some("#1f2937".into()),
            ..UiConfig::default()
        };
        let prev: PrevUiConfig =
            serde_json::from_value(serde_json::to_value(&with_logo).unwrap()).unwrap();
        assert_eq!(prev.theme.as_deref(), Some("warm-paper"));
        assert!(prev.enabled);

        let tmp = tempfile::tempdir().unwrap();
        let ok_cfg = tmp.path().join("logo_ok.toml");
        std::fs::write(&ok_cfg, "[ui]\nlogo_fg = \"#F0A\"\nlogo_bg = \" #1234AB \"\n").unwrap();
        let loaded = load_ui_config(Some(&ok_cfg)).unwrap();
        assert_eq!(loaded.logo_fg.as_deref(), Some("#ff00aa"));
        assert_eq!(loaded.logo_bg.as_deref(), Some("#1234ab"));
        let loaded_full = load_ui_settings(Some(&ok_cfg)).unwrap();
        assert_eq!(loaded_full.core.logo_fg.as_deref(), Some("#ff00aa"));
        assert_eq!(loaded_full.core.logo_bg.as_deref(), Some("#1234ab"));

        let bad_cfg = tmp.path().join("logo_bad.toml");
        std::fs::write(&bad_cfg, "[ui]\nlogo_fg = '\"><script>'\n").unwrap();
        assert!(load_ui_config(Some(&bad_cfg)).is_err());
        assert!(load_ui_settings(Some(&bad_cfg)).is_err());

        for bad in ["", "#12", "#1234", "#12345678", "url(#x)", "\"><script>", "red", "18181b"] {
            assert!(validate_ui_settings_value(&json!({"logo_fg": bad})).is_err(), "{bad}");
            assert!(validate_ui_settings_value(&json!({"logo_bg": bad})).is_err(), "{bad}");
        }
        assert!(validate_ui_settings_value(&json!({"logo_fg": 123})).is_err());
        assert!(validate_ui_settings_value(&json!({"logo_fg": Value::Null, "logo_bg": "#abc"})).is_ok());
    }
}
