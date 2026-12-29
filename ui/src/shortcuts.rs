//! Keyboard shortcut schema, chord canonicalization, and `[ui.shortcuts]` loader.

use crate::settings::load_ui_settings;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const MIN_CHORD_TIMEOUT_MS: u64 = 100;
const MAX_CHORD_TIMEOUT_MS: u64 = 15_000;
const DEFAULT_CHORD_TIMEOUT_MS: u64 = 1500;

/// Multi-stroke prefix timeout (`100..=15000` ms, or `"none"` for WCAG 2.2.1 unlimited timing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordTimeout {
    Ms(u64),
    None,
}

impl Default for ChordTimeout {
    fn default() -> Self {
        Self::Ms(DEFAULT_CHORD_TIMEOUT_MS)
    }
}

impl ChordTimeout {
    pub fn validate(self) -> Result<Self, String> {
        match self {
            Self::Ms(ms) if (MIN_CHORD_TIMEOUT_MS..=MAX_CHORD_TIMEOUT_MS).contains(&ms) => Ok(self),
            Self::Ms(ms) => Err(format!(
                "ui.shortcuts.chord_timeout_ms must be {MIN_CHORD_TIMEOUT_MS}..={MAX_CHORD_TIMEOUT_MS} or \"none\", got {ms}"
            )),
            Self::None => Ok(self),
        }
    }

    pub fn from_json(val: &Value) -> Result<Self, String> {
        match val {
            Value::Number(n) => {
                let ms = n.as_u64().ok_or_else(|| {
                    format!(
                        "ui.shortcuts.chord_timeout_ms must be an integer in {MIN_CHORD_TIMEOUT_MS}..={MAX_CHORD_TIMEOUT_MS} or \"none\""
                    )
                })?;
                Self::Ms(ms).validate()
            }
            Value::String(s) if s == "none" => Ok(Self::None),
            _ => Err(format!(
                "ui.shortcuts.chord_timeout_ms must be an integer in {MIN_CHORD_TIMEOUT_MS}..={MAX_CHORD_TIMEOUT_MS} or \"none\""
            )),
        }
    }
}

impl Serialize for ChordTimeout {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match *self {
            Self::Ms(ms) => s.serialize_u64(ms),
            Self::None => s.serialize_str("none"),
        }
    }
}

impl<'de> Deserialize<'de> for ChordTimeout {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Self::from_json(&v).map_err(serde::de::Error::custom)
    }
}
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShortcutsConfig {
    /// Active v2 keymap preset (`minimal` binds `Mod+1..9`, `Mod+Comma`, `Mod+Shift+f`, `Mod+Shift+p`, and `Mod+p`).
    pub preset: String,
    /// Multi-stroke prefix timeout in milliseconds (`100..=15000`) or `"none"` (WCAG 2.2.1).
    pub chord_timeout_ms: ChordTimeout,
    /// Per-plugin sparse user shortcut overrides (`[ui.shortcuts.plugins.<plugin>]`).
    /// Preserved verbatim on load so disabled/uninstalled plugin tables never fail startup;
    /// lifecycle-aware validation runs in `mvp_shortcuts` during `GET/PATCH /api/settings`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plugins: BTreeMap<String, BTreeMap<String, Value>>,
    /// User-defined v2 command-to-chord map (`WORKBENCH.md` §2.5):
    /// `<command_id> = "<1..4-stroke chord>"` (`""` unbinds).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bindings: BTreeMap<String, String>,
    pub toggle_omni: String,
    pub toggle_feedback: String,
    pub toggle_aux: String,
    pub focus_tmux_cmd: String,
    pub refresh: String,
    pub open_settings: String,
    pub next_window: String,
    pub prev_window: String,
    pub dismiss: String,
    /// User-defined custom keybindings: `<command_id_or_tmux_cmd> = "<chord>"`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom: BTreeMap<String, String>,
}

pub const SHORTCUT_PRESETS: &[&str] = &["minimal", "standard", "vim", "emacs"];

impl Default for ShortcutsConfig {
    fn default() -> Self {
        Self {
            preset: "minimal".into(),
            chord_timeout_ms: ChordTimeout::default(),
            plugins: BTreeMap::new(),
            bindings: BTreeMap::new(),
            toggle_omni: "Mod+Shift+p".into(),
            toggle_feedback: "Mod+Shift+f".into(),
            toggle_aux: "Mod+Shift+a".into(),
            focus_tmux_cmd: "Mod+;".into(),
            refresh: "Mod+Shift+r".into(),
            open_settings: "Mod+,".into(),
            next_window: "Mod+]".into(),
            prev_window: "Mod+[".into(),
            dismiss: "Escape".into(),
            custom: BTreeMap::new(),
        }
    }
}


fn split_chord_parts(raw: &str) -> Result<(Vec<&str>, &str), String> {
    if raw == "+" {
        return Ok((Vec::new(), "+"));
    }
    if let Some(prefix) = raw.strip_suffix("++") {
        if prefix.is_empty() {
            return Err("missing modifier before '+'".into());
        }
        let mods: Vec<&str> = prefix.split('+').collect();
        if mods.iter().any(|p| p.trim().is_empty()) {
            return Err("empty modifier token".into());
        }
        return Ok((mods, "+"));
    }
    let parts: Vec<&str> = raw.split('+').collect();
    if parts.iter().any(|p| p.trim().is_empty()) {
        return Err("empty token in shortcut chord".into());
    }
    let (key, mods) = parts
        .split_last()
        .ok_or_else(|| "empty shortcut".to_string())?;
    Ok((mods.to_vec(), *key))
}

fn canonical_named_key(raw: &str) -> Option<&'static str> {
    match raw.to_ascii_lowercase().as_str() {
        "escape" | "esc" => Some("Escape"),
        "enter" | "return" => Some("Enter"),
        "tab" => Some("Tab"),
        "space" | "spacebar" => Some("Space"),
        "backspace" => Some("Backspace"),
        "delete" | "del" => Some("Delete"),
        "arrowup" | "up" => Some("ArrowUp"),
        "arrowdown" | "down" => Some("ArrowDown"),
        "arrowleft" | "left" => Some("ArrowLeft"),
        "arrowright" | "right" => Some("ArrowRight"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" => Some("PageUp"),
        "pagedown" => Some("PageDown"),
        // `@imp/core/key` DOM punctuation key names (`canonicalizeChord('Mod+,')` -> `'Mod+Comma'`).
        "comma" => Some(","),
        "period" => Some("."),
        "slash" => Some("/"),
        "backslash" => Some("\\"),
        "semicolon" => Some(";"),
        "quote" => Some("'"),
        "backquote" => Some("`"),
        "bracketleft" => Some("["),
        "bracketright" => Some("]"),
        "minus" => Some("-"),
        "equal" => Some("="),
        "f1" => Some("F1"),
        "f2" => Some("F2"),
        "f3" => Some("F3"),
        "f4" => Some("F4"),
        "f5" => Some("F5"),
        "f6" => Some("F6"),
        "f7" => Some("F7"),
        "f8" => Some("F8"),
        "f9" => Some("F9"),
        "f10" => Some("F10"),
        "f11" => Some("F11"),
        "f12" => Some("F12"),
        _ => None,
    }
}

pub(crate) fn validate_shortcut_chord(action: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let (mods_raw, key_raw) = split_chord_parts(trimmed)
        .map_err(|e| format!("invalid shortcut '{raw}' for {action}: {e}"))?;
    let (mut has_mod, mut has_ctrl, mut has_alt, mut has_shift, mut has_meta) =
        (false, false, false, false, false);
    for m in mods_raw {
        let slot = match m.trim().to_ascii_lowercase().as_str() {
            "mod" => &mut has_mod,
            "ctrl" | "control" => &mut has_ctrl,
            "alt" | "opt" | "option" => &mut has_alt,
            "shift" => &mut has_shift,
            "meta" | "cmd" | "command" => &mut has_meta,
            other => {
                return Err(format!(
                    "invalid modifier '{other}' in shortcut '{raw}' for {action}"
                ))
            }
        };
        if *slot {
            return Err(format!(
                "duplicate modifier '{m}' in shortcut '{raw}' for {action}"
            ));
        }
        *slot = true;
    }

    let key_trimmed = key_raw.trim();
    let key_norm = if let Some(named) = canonical_named_key(key_trimmed) {
        named.to_string()
    } else {
        let mut chars = key_trimmed.chars();
        let Some(ch) = chars.next() else {
            return Err(format!("missing key in shortcut '{raw}' for {action}"));
        };
        if chars.next().is_some() || !ch.is_ascii_graphic() {
            return Err(format!(
                "invalid key '{key_trimmed}' in shortcut '{raw}' for {action}"
            ));
        }
        ch.to_ascii_lowercase().to_string()
    };

    let mut out = Vec::with_capacity(6);
    if has_mod {
        out.push("Mod");
    }
    if has_ctrl {
        out.push("Ctrl");
    }
    if has_alt {
        out.push("Alt");
    }
    if has_shift {
        out.push("Shift");
    }
    if has_meta {
        out.push("Meta");
    }
    out.push(&key_norm);
    Ok(out.join("+"))
}

/// Canonicalizes and validates a single chord or space-separated chord sequence (e.g. `Mod+,`, `g c`).
pub fn validate_shortcut_sequence(action: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("shortcut chord for {action} must not be empty"));
    }
    let steps: Vec<&str> = trimmed.split_whitespace().collect();
    if steps.len() > 4 {
        return Err(format!("shortcut sequence '{raw}' for {action} exceeds 4 chords"));
    }
    let mut out = Vec::with_capacity(steps.len());
    for step in steps {
        let canon = validate_shortcut_chord(action, step)?;
        if canon.is_empty() {
            return Err(format!("shortcut chord for {action} must not be empty"));
        }
        out.push(canon);
    }
    Ok(out.join(" "))
}

pub fn validate_shortcuts(cfg: &ShortcutsConfig) -> Result<ShortcutsConfig, String> {
    let preset = cfg.preset.trim().to_ascii_lowercase();
    if !SHORTCUT_PRESETS.contains(&preset.as_str()) {
        return Err(format!(
            "invalid ui.shortcuts.preset '{}': expected one of {}",
            cfg.preset,
            SHORTCUT_PRESETS.join(", ")
        ));
    }
    let mut bindings = BTreeMap::new();
    let mut seen_binding_chords: HashMap<String, String> = HashMap::new();
    for (raw_cmd, raw_chord) in &cfg.bindings {
        let cmd = raw_cmd.trim();
        if cmd.is_empty()
            || cmd.len() > 128
            || cmd.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(format!("invalid command id '{raw_cmd}' in ui.shortcuts.bindings"));
        }
        let canon = if raw_chord.trim().is_empty() {
            String::new()
        } else {
            let seq = validate_shortcut_sequence(&format!("bindings.{cmd}"), raw_chord)?;
            if let Some(prev) = seen_binding_chords.insert(seq.clone(), cmd.to_string()) {
                return Err(format!(
                    "duplicate shortcut '{seq}' assigned to 'bindings.{prev}' and 'bindings.{cmd}'"
                ));
            }
            seq
        };
        bindings.insert(cmd.to_string(), canon);
    }
    let mut custom = BTreeMap::new();
    for (target, raw_chord) in &cfg.custom {
        let key = target.trim();
        if key.is_empty() {
            return Err("ui.shortcuts.custom key must not be empty".into());
        }
        let canon = validate_shortcut_chord(&format!("custom.{key}"), raw_chord)?;
        custom.insert(key.to_string(), canon);
    }
    let chord_timeout_ms = cfg.chord_timeout_ms.validate()?;
    let out = ShortcutsConfig {
        preset,
        chord_timeout_ms,
        plugins: cfg.plugins.clone(),
        bindings,
        toggle_omni: validate_shortcut_chord("toggle_omni", &cfg.toggle_omni)?,
        toggle_feedback: validate_shortcut_chord("toggle_feedback", &cfg.toggle_feedback)?,
        toggle_aux: validate_shortcut_chord("toggle_aux", &cfg.toggle_aux)?,
        focus_tmux_cmd: validate_shortcut_chord("focus_tmux_cmd", &cfg.focus_tmux_cmd)?,
        refresh: validate_shortcut_chord("refresh", &cfg.refresh)?,
        open_settings: validate_shortcut_chord("open_settings", &cfg.open_settings)?,
        next_window: validate_shortcut_chord("next_window", &cfg.next_window)?,
        prev_window: validate_shortcut_chord("prev_window", &cfg.prev_window)?,
        dismiss: validate_shortcut_chord("dismiss", &cfg.dismiss)?,
        custom,
    };
    validate_shortcut_collisions(&out, &BTreeMap::new())?;
    Ok(out)
}

/// Validates that no two distinct built-in shortcuts, `[ui.shortcuts.custom]` entries,
/// or `[ui.commands.<id>].shortcut` chords collide.
/// Note: `[ui.shortcuts.custom.<id>]` overrides `[ui.commands.<id>].shortcut` for the same `<id>`.
pub(crate) fn validate_shortcut_collisions(
    shortcuts: &ShortcutsConfig,
    command_shortcuts: &BTreeMap<String, String>,
) -> Result<(), String> {
    let mut seen: HashMap<&str, String> = HashMap::new();
    let builtins = [
        ("toggle_omni", shortcuts.toggle_omni.as_str()),
        ("toggle_feedback", shortcuts.toggle_feedback.as_str()),
        ("toggle_aux", shortcuts.toggle_aux.as_str()),
        ("focus_tmux_cmd", shortcuts.focus_tmux_cmd.as_str()),
        ("refresh", shortcuts.refresh.as_str()),
        ("open_settings", shortcuts.open_settings.as_str()),
        ("next_window", shortcuts.next_window.as_str()),
        ("prev_window", shortcuts.prev_window.as_str()),
        ("dismiss", shortcuts.dismiss.as_str()),
    ];
    for (action, chord) in builtins {
        if chord.is_empty() {
            continue;
        }
        if let Some(prev) = seen.insert(chord, action.to_string()) {
            return Err(format!(
                "duplicate shortcut '{chord}' assigned to '{prev}' and '{action}'"
            ));
        }
    }
    for (target, chord) in &shortcuts.custom {
        if chord.is_empty() {
            continue;
        }
        let label = format!("custom.{target}");
        if let Some(prev) = seen.insert(chord.as_str(), label.clone()) {
            return Err(format!(
                "duplicate shortcut '{chord}' assigned to '{prev}' and '{label}'"
            ));
        }
    }
    for (cmd_id, chord) in command_shortcuts {
        if chord.is_empty() || shortcuts.custom.contains_key(cmd_id) {
            continue;
        }
        let label = format!("commands.{cmd_id}");
        if let Some(prev) = seen.insert(chord.as_str(), label.clone()) {
            return Err(format!(
                "duplicate shortcut '{chord}' assigned to '{prev}' and '{label}'"
            ));
        }
    }
    Ok(())
}

pub fn load_ui_shortcuts(cfg_p: Option<&Path>) -> Result<ShortcutsConfig, String> {
    Ok(load_ui_settings(cfg_p)?.shortcuts)
}


pub(crate) fn validate_shortcuts_value(sc_val: &Value) -> Result<(), String> {
    if sc_val.is_null() {
        return Ok(());
    }
    let sc_obj = sc_val
        .as_object()
        .ok_or_else(|| "[ui.shortcuts] must be an object/table".to_string())?;
    for (k, v) in sc_obj {
        if k == "chord_timeout_ms" {
            if !v.is_null() {
                ChordTimeout::from_json(v)?;
            }
            continue;
        }
        if k == "plugins" {
            if v.is_null() {
                continue;
            }
            let plugins_obj = v
                .as_object()
                .ok_or_else(|| "[ui.shortcuts.plugins] must be an object/table".to_string())?;
            for (pk, pv) in plugins_obj {
                if !pv.is_null() && !pv.is_object() {
                    return Err(format!("[ui.shortcuts.plugins.{pk}] must be an object/table"));
                }
            }
            continue;
        }
        if k == "custom" || k == "bindings" {
            if v.is_null() {
                continue;
            }
            let map_obj = v
                .as_object()
                .ok_or_else(|| format!("[ui.shortcuts.{k}] must be an object/table"))?;
            for (ck, cv) in map_obj {
                if ck.trim().is_empty() {
                    return Err(format!("ui.shortcuts.{k} key must not be empty"));
                }
                if !cv.is_string() {
                    return Err(format!("ui.shortcuts.{k}.{ck} must be a string"));
                }
            }
            continue;
        }
        if !v.is_string() {
            return Err(format!("ui.shortcuts.{k} must be a string"));
        }
    }
    let mut cleaned = sc_obj.clone();
    for opt_key in ["chord_timeout_ms", "plugins", "custom", "bindings"] {
        if cleaned.get(opt_key).is_some_and(Value::is_null) {
            cleaned.remove(opt_key);
        }
    }
    if let Some(Value::Object(pmap)) = cleaned.get_mut("plugins") {
        pmap.retain(|_, v| !v.is_null());
    }
    let sc: ShortcutsConfig = serde_json::from_value(Value::Object(cleaned))
        .map_err(|e| format!("invalid [ui.shortcuts]: {e}"))?;
    let _ = validate_shortcuts(&sc)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shortcuts_defaults_and_partial_toml_override() {
        let defaults = ShortcutsConfig::default();
        assert_eq!(defaults.toggle_omni, "Mod+Shift+p");
        assert_eq!(defaults.toggle_feedback, "Mod+Shift+f");
        assert!(validate_shortcuts(&defaults).is_ok());

        let dir = tempfile::tempdir().unwrap();
        let cfg_p = dir.path().join("config.toml");
        std::fs::write(
            &cfg_p,
            "[ui.shortcuts]\ntoggle_omni = \"Ctrl+Shift+P\"\nopen_settings = \"\"\n",
        )
        .unwrap();

        let loaded = load_ui_shortcuts(Some(&cfg_p)).unwrap();
        assert_eq!(loaded.toggle_omni, "Ctrl+Shift+p");
        assert_eq!(loaded.toggle_feedback, "Mod+Shift+f");
        assert_eq!(loaded.open_settings, "");
        assert_eq!(loaded.focus_tmux_cmd, "Mod+;");
        assert_eq!(loaded.refresh, "Mod+Shift+r");
        assert_eq!(loaded.dismiss, "Escape");
    }

    #[test]
    fn shortcuts_rejects_invalid_and_duplicate_chords() {
        assert!(validate_shortcut_chord("toggle_omni", "Bogus+k").is_err());
        assert!(validate_shortcut_chord("toggle_omni", "Mod+").is_err());
        assert!(validate_shortcut_chord("toggle_omni", "Mod+Ctrl+Ctrl+k").is_err());
        assert_eq!(
            validate_shortcut_chord("zoom", "Mod++").unwrap(),
            "Mod++"
        );

        let dup = ShortcutsConfig {
            open_settings: "mod+shift+P".into(),
            ..ShortcutsConfig::default()
        };
        assert!(validate_shortcuts(&dup).unwrap_err().contains("duplicate"));

        let dup_fb = ShortcutsConfig {
            toggle_feedback: "mod+shift+P".into(),
            ..ShortcutsConfig::default()
        };
        assert!(validate_shortcuts(&dup_fb).unwrap_err().contains("duplicate"));
    }

    #[test]
    fn merge_defaults_and_validate_json_object() {
        let sc_val = serde_json::to_value(ShortcutsConfig::default()).unwrap();
        let sc = sc_val.as_object().unwrap();
        assert_eq!(sc["preset"], json!("minimal"));
        assert_eq!(sc["chord_timeout_ms"], json!(1500));
        assert_eq!(sc["toggle_feedback"], json!("Mod+Shift+f"));
        assert_eq!(sc["toggle_aux"], json!("Mod+Shift+a"));
        assert_eq!(sc["open_settings"], json!("Mod+,"));
        assert!(validate_shortcuts_value(&sc_val).is_ok());
        assert!(validate_shortcuts_value(&json!({
            "preset": "minimal",
            "bindings": {
                "workbench.view.settings": "Mod+,",
                "workbench.view.chat": "g c",
                "workbench.feedback.open": ""
            }
        }))
        .is_ok());
        assert!(validate_shortcuts_value(&json!({
            "bindings": {
                "workbench.view.chat": "mod+,",
                "workbench.view.settings": "Mod+,"
            }
        }))
        .is_err());
        assert!(validate_shortcuts_value(&json!({
            "preset": "minimal",
            "bindings": {
                "workbench.view.settings": "Mod+1",
                "layout.switch_view": "",
                "layout.switch_view_2": "",
                "layout.switch_view_3": "Alt+3"
            }
        }))
        .is_ok());
        assert!(validate_shortcuts_value(&json!({
            "bindings": {
                "layout.switch_view_1": "Mod+2",
                "workbench.view.settings": "mod+2"
            }
        }))
        .is_err());
        assert!(validate_shortcuts_value(&json!({"toggle_omni": 42})).is_err());
        assert!(validate_shortcuts_value(&json!({"chord_timeout_ms": 2000})).is_ok());
        assert!(validate_shortcuts_value(&json!({"chord_timeout_ms": "none"})).is_ok());
        assert!(validate_shortcuts_value(&json!({"chord_timeout_ms": null})).is_ok());
        assert!(validate_shortcuts_value(&json!({"chord_timeout_ms": 50})).is_err());
        assert!(validate_shortcuts_value(&json!({"chord_timeout_ms": 20000})).is_err());
        assert!(validate_shortcuts_value(&json!({"plugins": "bad"})).is_err());
        assert!(validate_shortcuts_value(&json!({"plugins": {"ghost": "bad"}})).is_err());
        assert!(validate_shortcuts_value(&json!({
            "plugins": {
                "ghost": { "ghost.old": "Alt+9" },
                "cleared": null
            }
        }))
        .is_ok());

        let dir = tempfile::tempdir().unwrap();
        let cfg_p = dir.path().join("config.toml");
        std::fs::write(
            &cfg_p,
            "[ui.shortcuts]\nchord_timeout_ms = \"none\"\n[ui.shortcuts.plugins.ghost]\n\"ghost.old\" = \"Alt+9\"\n",
        )
        .unwrap();
        let loaded = load_ui_shortcuts(Some(&cfg_p)).unwrap();
        assert_eq!(loaded.chord_timeout_ms, ChordTimeout::None);
        assert_eq!(loaded.plugins["ghost"]["ghost.old"], json!("Alt+9"));
    }

    #[test]
    fn chord_timeout_and_presets_match_services_parity() {
        assert_eq!(SHORTCUT_PRESETS, impromptu_services::shortcuts::SHORTCUT_PRESET_IDS);
        assert_eq!(
            serde_json::to_value(ChordTimeout::default()).unwrap(),
            serde_json::to_value(impromptu_services::shortcuts::ChordTimeout::default()).unwrap(),
        );
        for v in [
            json!(0),
            json!(99),
            json!(100),
            json!(1500),
            json!(15000),
            json!(15001),
            json!(-1),
            json!(1.5),
            json!("none"),
            json!("NONE"),
            json!(null),
            json!(true),
        ] {
            let a = ChordTimeout::from_json(&v).map(|c| serde_json::to_value(c).unwrap());
            let b = impromptu_services::shortcuts::ChordTimeout::from_json(&v)
                .map(|c| serde_json::to_value(c).unwrap());
            assert_eq!(a, b, "val={v}");
        }
    }
}
