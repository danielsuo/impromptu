//! Declarative workspace layout presets and pane chrome validation.

use impromptu_tmux::{Pane, TmuxState, Window};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const DEFAULT_LAYOUT_TMUX: &str = include_str!("../../layouts/default.tmux");
pub(crate) const SETTINGS_LAYOUT_TMUX: &str = include_str!("../../layouts/settings.tmux");
pub(crate) const CHANNELS_LAYOUT_TMUX: &str = include_str!("../../layouts/channels.tmux");
pub(crate) const AGENTS_LAYOUT_TMUX: &str = include_str!("../../layouts/agents.tmux");
pub(crate) const MODELS_LAYOUT_TMUX: &str = include_str!("../../layouts/models.tmux");
pub(crate) const USAGE_LAYOUT_TMUX: &str = include_str!("../../layouts/usage.tmux");
pub(crate) const COMPONENTS_LAYOUT_TMUX: &str = include_str!("../../layouts/components.tmux");

/// Declarative chrome presentation mode for a workspace window or pane.
///
/// Stored inside generic `pane.spec["chrome"]` and/or `window.params["chrome"]`
/// so `ui/tmux/` stays completely domain-free. Defaults to [`Self::Pane`] for
/// dev and inspector split windows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ChromeMode {
    #[default]
    Pane,
    Window,
    None,
}

impl ChromeMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Pane => "pane",
            Self::Window => "window",
            Self::None => "none",
        }
    }

    pub(crate) fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim() {
            "pane" => Some(Self::Pane),
            "window" => Some(Self::Window),
            "none" => Some(Self::None),
            _ => Option::None,
        }
    }

    pub(crate) fn from_spec(spec: &Value) -> Option<Self> {
        spec.as_object()
            .and_then(|m| m.get("chrome"))
            .and_then(Value::as_str)
            .and_then(Self::parse_str)
    }

    pub(crate) fn from_window_params(win: &Window) -> Option<Self> {
        win.params.get("chrome").and_then(Value::as_str).and_then(Self::parse_str)
    }

    pub(crate) fn resolve_pane(pane: &Pane, win: &Window) -> Self {
        Self::from_spec(&pane.spec)
            .or_else(|| Self::from_window_params(win))
            .unwrap_or_default()
    }

    pub(crate) fn resolve_window(win: &Window) -> Self {
        let panes = win.root.panes();
        if let Some((first, rest)) = panes.split_first() {
            let first_mode = Self::resolve_pane(first, win);
            if rest.iter().all(|p| Self::resolve_pane(p, win) == first_mode) {
                return first_mode;
            }
            if let Some(explicit) = Self::from_window_params(win) {
                return explicit;
            }
            if panes.iter().any(|p| Self::resolve_pane(p, win) == Self::Pane) {
                return Self::Pane;
            }
            return Self::Window;
        }
        Self::from_window_params(win).unwrap_or_default()
    }
}

/// Optional declarative tonal surface tier from `ui/assets/tokens.css`
/// (`--imp-surface-{canvas,low,base,high}`), stored in `pane.spec["surface"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PaneSurface {
    Canvas,
    Low,
    Base,
    High,
}

impl PaneSurface {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Canvas => "canvas",
            Self::Low => "low",
            Self::Base => "base",
            Self::High => "high",
        }
    }

    pub(crate) fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim() {
            "canvas" => Some(Self::Canvas),
            "low" => Some(Self::Low),
            "base" => Some(Self::Base),
            "high" => Some(Self::High),
            _ => Option::None,
        }
    }
}

/// Validates optional `chrome` and `surface` entries on a pane `spec` object.
pub(crate) fn validate_pane_chrome_spec(spec: &Value) -> Result<(), String> {
    let Some(obj) = spec.as_object() else {
        return Ok(());
    };
    if let Some(raw) = obj.get("chrome").filter(|v| !v.is_null()) {
        let Some(s) = raw.as_str() else {
            return Err("pane spec 'chrome' must be one of 'pane', 'window', or 'none'".into());
        };
        if ChromeMode::parse_str(s).is_none() {
            return Err(format!(
                "invalid pane spec chrome '{s}': expected 'pane', 'window', or 'none'"
            ));
        }
    }
    if let Some(raw) = obj.get("surface").filter(|v| !v.is_null()) {
        let Some(s) = raw.as_str() else {
            return Err(
                "pane spec 'surface' must be one of 'canvas', 'low', 'base', or 'high'".into(),
            );
        };
        if PaneSurface::parse_str(s).is_none() {
            return Err(format!(
                "invalid pane spec surface '{s}': expected 'canvas', 'low', 'base', or 'high'"
            ));
        }
    }
    Ok(())
}

/// Validates `chrome` and `surface` specs across all panes of a parsed `TmuxState`.
pub(crate) fn validate_state_chrome_specs(state: &TmuxState) -> Result<(), String> {
    for sess in &state.sessions {
        for win in &sess.windows {
            if let Some(raw) = win.params.get("chrome").filter(|v| !v.is_null()) {
                let s = raw.as_str().unwrap_or("");
                if ChromeMode::parse_str(s).is_none() {
                    return Err(format!(
                        "window '{}' has invalid chrome '{s}': expected 'pane', 'window', or 'none'",
                        win.id
                    ));
                }
            }
            for pane in win.root.panes() {
                validate_pane_chrome_spec(&pane.spec)
                    .map_err(|e| format!("pane '{}': {e}", pane.id))?;
            }
        }
    }
    Ok(())
}

pub(crate) fn preset_layout_script(id: &str) -> Option<String> {
    match id.trim() {
        "default" | "preset:default" => Some(DEFAULT_LAYOUT_TMUX.to_string()),
        "preset:impromptu" | "impromptu" => Some(impromptu_project_layout_script()),
        "preset:project-work" | "project-work" => Some(project_work_layout_script()),
        "preset:settings" | "settings" => Some(SETTINGS_LAYOUT_TMUX.to_string()),
        "preset:channels" | "channels" => Some(CHANNELS_LAYOUT_TMUX.to_string()),
        "preset:agents" | "agents" => Some(AGENTS_LAYOUT_TMUX.to_string()),
        "preset:models" | "models" => Some(MODELS_LAYOUT_TMUX.to_string()),
        "preset:usage" | "usage" => Some(USAGE_LAYOUT_TMUX.to_string()),
        "preset:components" | "components" => Some(COMPONENTS_LAYOUT_TMUX.to_string()),
        _ => None,
    }
}


pub(crate) const EMBEDDED_LAYOUTS: &[(&str, &str)] = &[
    ("default.tmux", DEFAULT_LAYOUT_TMUX),
    ("settings.tmux", SETTINGS_LAYOUT_TMUX),
    ("channels.tmux", CHANNELS_LAYOUT_TMUX),
    ("agents.tmux", AGENTS_LAYOUT_TMUX),
    ("models.tmux", MODELS_LAYOUT_TMUX),
    ("usage.tmux", USAGE_LAYOUT_TMUX),
    ("components.tmux", COMPONENTS_LAYOUT_TMUX),
];


fn select_layout_window_script(window_id: &str, pane_id: &str) -> String {
    DEFAULT_LAYOUT_TMUX
        .lines()
        .map(|line| {
            if line.trim().starts_with("select-window -t ") {
                format!("select-window -t {window_id}\nselect-pane -t {pane_id}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn impromptu_project_layout_script() -> String {
    select_layout_window_script("w3", "p4")
}

pub(crate) fn project_work_layout_script() -> String {
    select_layout_window_script("w4", "p9")
}

