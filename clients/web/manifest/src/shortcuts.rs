//! Pure keyboard shortcut chord canonicalizer, `WhenExpr` parser and bounded SAT
//! overlap/entailment solver (1:1 with `clients/web/core/key.ts`), declarative
//! `[[ui.shortcuts]]` manifest parser, `[ui.shortcuts.plugins.<name>]` override
//! validator, and lossless legacy `[ui.shortcuts]` migration helpers
//! (`specs/keyboard-shortcuts.md`).

mod manifest;
mod overrides;

pub use manifest::{
    check_ui_shortcut_manifests, extract_ui_command_doors, is_valid_command_id,
    parse_plugin_shortcuts_checked, parse_plugin_shortcuts_isolated, plugin_owns_prefix,
    plugin_precedence_key, record_strictest_door, resolve_plugin_shortcut_sets,
    validate_owned_command_id, validate_shortcut_args, validate_when_namespace,
    MvpPluginShortcutDecl, PluginShortcutSet, ShortcutManifestCheckEntry,
};
pub use overrides::{
    canonical_to_legacy_command, canonical_to_legacy_command_for_shell, map_legacy_command,
    map_legacy_command_for_shell, migrate_legacy_shortcuts, migrate_legacy_shortcuts_for_shell,
    override_matches_default, parse_shortcut_override, plugin_shortcut_table_schema,
    shortcut_entry_path, shortcut_plugin_path, validate_plugin_shortcut_overrides,
    InactivePluginReason, InactivePluginShortcuts, LegacyShortcutMigration, ShortcutOverride,
    ShortcutOverrideReport, ShortcutOverrideValidationInput, StructuredShortcutOverride,
};

use impromptu_core::redact::redact_secrets;
use impromptu_core::tool::DoorClass;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

fn is_bare_toml_key(seg: &str) -> bool {
    !seg.is_empty()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Formats one TOML path segment, quoting keys that contain `.`, `:`, whitespace, etc.
pub fn format_setting_segment(seg: &str) -> String {
    if is_bare_toml_key(seg) {
        return seg.to_string();
    }
    let mut out = String::with_capacity(seg.len() + 2);
    out.push('"');
    for ch in seg.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn join_setting_path(segments: &[String]) -> String {
    segments
        .iter()
        .map(|s| format_setting_segment(s))
        .collect::<Vec<_>>()
        .join(".")
}

pub const MAX_SHORTCUTS_PER_PLUGIN: usize = 32;
pub const MAX_CHORD_STROKES: usize = 4;
pub const MAX_OVERRIDE_CHORDS: usize = 4;
pub const MAX_COMMAND_ID_BYTES: usize = 128;
const MAX_COMMAND_SEG_LEN: usize = 63;
pub const MAX_WHEN_BYTES: usize = 4096;
pub const MAX_WHEN_DEPTH: usize = 32;
pub const SAT_STEP_LIMIT: usize = 4096;
pub const MAX_ARGS_DEPTH: usize = 4;
pub const MAX_ARGS_BYTES: usize = 1024;
const MAX_TITLE_CHARS: usize = 64;
const MAX_DESCRIPTION_CHARS: usize = 160;

pub const MIN_CHORD_TIMEOUT_MS: u64 = 100;
pub const MAX_CHORD_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_CHORD_TIMEOUT_MS: u64 = 1500;

pub const VIEWS_PLUGIN: &str = "views";
pub const SHORTCUT_PRESET_IDS: &[&str] = &["minimal", "standard", "vim", "emacs"];

pub const BARE_SAFETY_GUARD: &str = "!focus.editable && !focus.capture && !overlay.open";
pub const STRICT_BARE_SAFETY_GUARD: &str =
    "!focus.editable && !focus.capture && !focus.activatable && !focus.composite && !overlay.open";

const BARE_SAFETY_CLAUSES: &[&str] = &["!focus.editable", "!focus.capture", "!overlay.open"];
const STRICT_BARE_SAFETY_CLAUSES: &[&str] = &[
    "!focus.editable",
    "!focus.capture",
    "!focus.activatable",
    "!focus.composite",
    "!overlay.open",
];

const PUNCT: &[(&str, &str)] = &[
    ("Period", "."),
    ("Comma", ","),
    ("Slash", "/"),
    ("Backslash", "\\"),
    ("Semicolon", ";"),
    ("Quote", "'"),
    ("Backquote", "`"),
    ("Minus", "-"),
    ("Equal", "="),
    ("BracketLeft", "["),
    ("BracketRight", "]"),
];

const SPUNCT: &[u8] = b"?!@#$%^&*()_+{}|:\"<>~";

const BOOL_CTX: &[&str] = &[
    "focus.editable",
    "focus.capture",
    "focus.activatable",
    "focus.composite",
    "text.selected",
    "pane.zoomed",
    "overlay.open",
    "sync.offline",
    "agent.driving",
    "platform.mac",
];

const OTHER_CTX: &[&str] = &[
    "focus.layer",
    "pane.kind",
    "pane.count",
    "view.id",
    "layout.tier",
];

/// Platform-protected stroke-1 chords matching `clients/web/core/key.ts` `SACRED_RAW`.
pub const SACRED_RAW: &[&str] = &[
    "Mod+c",
    "Mod+x",
    "Mod+v",
    "Mod+a",
    "Mod+w",
    "Mod+t",
    "Mod+n",
    "Mod+r",
    "Mod+l",
    "Mod+q",
    "Mod+h",
    "Mod+m",
    "Mod++",
    "Mod+=",
    "Mod+-",
    "Mod+0",
    "Mod+Tab",
    "Mod+Shift+t",
    "Mod+Shift+n",
    "Mod+Shift+r",
    "Mod+Shift+i",
    "Mod+Shift+j",
    "Mod+Shift+c",
    "Mod+Shift+Escape",
    "Ctrl+w",
    "Ctrl+t",
    "Ctrl+n",
    "Ctrl+Tab",
    "Ctrl+Shift+Tab",
    "Ctrl+PageUp",
    "Ctrl+PageDown",
    "Alt+Tab",
    "Alt+F4",
    "Alt+ArrowLeft",
    "Alt+ArrowRight",
    "Alt+Space",
    "Alt+Escape",
    "F5",
    "F11",
    "F12",
    "Tab",
    "Shift+Tab",
];

const UNDO_MAC_RAW: &[&str] = &["Mod+z", "Mod+Shift+z"];
const UNDO_OTHER_RAW: &[&str] = &["Mod+z", "Mod+Shift+z", "Ctrl+y"];

// ---------------------------------------------------------------------------
// Core enums & chord parsing (1:1 with clients/web/core/key.ts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyPlatform {
    Mac,
    Other,
}

impl KeyPlatform {
    pub const ALL: [Self; 2] = [Self::Mac, Self::Other];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mac => "mac",
            Self::Other => "other",
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ShortcutPlatform {
    #[default]
    All,
    Mac,
    Other,
}

impl ShortcutPlatform {
    pub const fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    pub const fn platforms(self) -> &'static [KeyPlatform] {
        match self {
            Self::All => &KeyPlatform::ALL,
            Self::Mac => &[KeyPlatform::Mac],
            Self::Other => &[KeyPlatform::Other],
        }
    }

    pub const fn includes(self, p: KeyPlatform) -> bool {
        matches!(
            (self, p),
            (Self::All, _) | (Self::Mac, KeyPlatform::Mac) | (Self::Other, KeyPlatform::Other)
        )
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum KeymapPresetId {
    #[default]
    Minimal,
    Standard,
    Vim,
    Emacs,
}

impl KeymapPresetId {
    pub const ALL: [Self; 4] = [Self::Minimal, Self::Standard, Self::Vim, Self::Emacs];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Standard => "standard",
            Self::Vim => "vim",
            Self::Emacs => "emacs",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "minimal" => Some(Self::Minimal),
            "standard" => Some(Self::Standard),
            "vim" => Some(Self::Vim),
            "emacs" => Some(Self::Emacs),
            _ => None,
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum KeymapLayer {
    Builtin,
    Preset,
    Plugin,
    #[default]
    User,
    Hydra,
}

impl KeymapLayer {
    pub const fn rank(self) -> u8 {
        match self {
            Self::Builtin => 0,
            Self::Preset => 1,
            Self::Plugin => 2,
            Self::User => 3,
            Self::Hydra => 4,
        }
    }
}

/// UI-facing door classification matching `clients/web/core/doors.ts` (`read | two-way | one-way`),
/// also accepting `two_way` / `one_way` aliases used in `[[ui.commands]]` and tool manifests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShortcutDoor {
    Read,
    #[serde(alias = "two_way")]
    TwoWay,
    #[serde(alias = "one_way")]
    OneWay,
}

impl ShortcutDoor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::TwoWay => "two-way",
            Self::OneWay => "one-way",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "read" => Some(Self::Read),
            "two-way" | "two_way" => Some(Self::TwoWay),
            "one-way" | "one_way" => Some(Self::OneWay),
            _ => None,
        }
    }
}

impl From<DoorClass> for ShortcutDoor {
    fn from(d: DoorClass) -> Self {
        match d {
            DoorClass::Read => Self::Read,
            DoorClass::TwoWay => Self::TwoWay,
            DoorClass::OneWay => Self::OneWay,
        }
    }
}

impl From<ShortcutDoor> for DoorClass {
    fn from(d: ShortcutDoor) -> Self {
        match d {
            ShortcutDoor::Read => Self::Read,
            ShortcutDoor::TwoWay => Self::TwoWay,
            ShortcutDoor::OneWay => Self::OneWay,
        }
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShortcutDiagnosticCode {
    #[serde(rename = "E_INVALID_CHORD")]
    InvalidChord,
    #[serde(rename = "E_INVALID_WHEN")]
    InvalidWhen,
    #[serde(rename = "E_SACRED_SHORTCUT")]
    SacredShortcut,
    #[serde(rename = "E_BARE_ONE_WAY")]
    BareOneWay,
    #[serde(rename = "E_NAMESPACE_VIOLATION")]
    NamespaceViolation,
    #[serde(rename = "E_DUPLICATE_CHORD")]
    DuplicateChord,
    #[serde(rename = "E_PREFIX_SHADOW")]
    PrefixShadow,
    #[serde(rename = "E_INVALID_SCHEMA")]
    InvalidSchema,
    #[serde(rename = "W_USER_SHADOWED_DEFAULT")]
    UserShadowedDefault,
    #[serde(rename = "W_PLUGIN_COLLISION")]
    PluginCollision,
    #[serde(rename = "W_UNKNOWN_COMMAND")]
    UnknownCommand,
    #[serde(rename = "W_PLUGIN_INACTIVE")]
    PluginInactive,
    #[serde(rename = "W_LEGACY_KEY")]
    LegacyKey,
}

impl ShortcutDiagnosticCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidChord => "E_INVALID_CHORD",
            Self::InvalidWhen => "E_INVALID_WHEN",
            Self::SacredShortcut => "E_SACRED_SHORTCUT",
            Self::BareOneWay => "E_BARE_ONE_WAY",
            Self::NamespaceViolation => "E_NAMESPACE_VIOLATION",
            Self::DuplicateChord => "E_DUPLICATE_CHORD",
            Self::PrefixShadow => "E_PREFIX_SHADOW",
            Self::InvalidSchema => "E_INVALID_SCHEMA",
            Self::UserShadowedDefault => "W_USER_SHADOWED_DEFAULT",
            Self::PluginCollision => "W_PLUGIN_COLLISION",
            Self::UnknownCommand => "W_UNKNOWN_COMMAND",
            Self::PluginInactive => "W_PLUGIN_INACTIVE",
            Self::LegacyKey => "W_LEGACY_KEY",
        }
    }

    pub const fn severity(self) -> ShortcutSeverity {
        match self {
            Self::InvalidChord
            | Self::InvalidWhen
            | Self::SacredShortcut
            | Self::BareOneWay
            | Self::NamespaceViolation
            | Self::DuplicateChord
            | Self::PrefixShadow
            | Self::InvalidSchema => ShortcutSeverity::Error,
            Self::UserShadowedDefault | Self::PluginCollision | Self::UnknownCommand => {
                ShortcutSeverity::Warning
            }
            Self::PluginInactive | Self::LegacyKey => ShortcutSeverity::Info,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShortcutSeverity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutDiagnostic {
    pub code: ShortcutDiagnosticCode,
    pub severity: ShortcutSeverity,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chord: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_chord: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<KeyPlatform>,
    pub message: String,
}

impl ShortcutDiagnostic {
    pub fn new(
        code: ShortcutDiagnosticCode,
        path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            severity: code.severity(),
            path: path.into(),
            plugin: None,
            command: None,
            chord: None,
            existing_plugin: None,
            existing_command: None,
            existing_chord: None,
            platform: None,
            message: redact_secrets(&message.into()),
        }
    }
}

const MOD_BIT_MOD: u8 = 1 << 0;
const MOD_BIT_CTRL: u8 = 1 << 1;
const MOD_BIT_ALT: u8 = 1 << 2;
const MOD_BIT_SHIFT: u8 = 1 << 3;
const MOD_BIT_META: u8 = 1 << 4;

const CANON_MODS: &[(u8, &str)] = &[
    (MOD_BIT_MOD, "Mod"),
    (MOD_BIT_CTRL, "Ctrl"),
    (MOD_BIT_ALT, "Alt"),
    (MOD_BIT_SHIFT, "Shift"),
    (MOD_BIT_META, "Meta"),
];

const EXPAND_MODS: &[(u8, &str)] = &[
    (MOD_BIT_CTRL, "Ctrl"),
    (MOD_BIT_ALT, "Alt"),
    (MOD_BIT_SHIFT, "Shift"),
    (MOD_BIT_META, "Meta"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stroke {
    mods: u8,
    key: String,
    text: String,
}

fn is_js_whitespace(c: char) -> bool {
    (c.is_whitespace() && c != '\u{0085}') || c == '\u{FEFF}'
}

fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_spunct(k: &str) -> bool {
    k.len() == 1 && SPUNCT.contains(&k.as_bytes()[0])
}

fn is_punct_name(k: &str) -> bool {
    PUNCT.iter().any(|(name, _)| *name == k)
}

fn mod_alias(raw: &str) -> Option<u8> {
    match raw.to_ascii_lowercase().as_str() {
        "mod" => Some(MOD_BIT_MOD),
        "ctrl" | "control" => Some(MOD_BIT_CTRL),
        "alt" | "option" | "opt" => Some(MOD_BIT_ALT),
        "shift" => Some(MOD_BIT_SHIFT),
        "meta" | "cmd" | "command" | "super" | "win" => Some(MOD_BIT_META),
        _ => None,
    }
}

fn norm_key(raw: &str) -> Option<String> {
    if !raw.is_ascii() {
        return None;
    }
    if raw.len() == 1 {
        let b = raw.as_bytes()[0];
        let l = b.to_ascii_lowercase();
        if l.is_ascii_lowercase() || b.is_ascii_digit() || SPUNCT.contains(&b) {
            return Some((l as char).to_string());
        }
        for &(name, sym) in PUNCT {
            if raw == sym {
                return Some(name.to_string());
            }
        }
        if b == b' ' {
            return Some("Space".to_string());
        }
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let named = match lower.as_str() {
        "escape" | "esc" => Some("Escape"),
        "enter" | "return" => Some("Enter"),
        "tab" => Some("Tab"),
        "space" => Some("Space"),
        "backspace" => Some("Backspace"),
        "delete" | "del" => Some("Delete"),
        "insert" => Some("Insert"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" => Some("PageUp"),
        "pagedown" => Some("PageDown"),
        "arrowup" | "up" => Some("ArrowUp"),
        "arrowdown" | "down" => Some("ArrowDown"),
        "arrowleft" | "left" => Some("ArrowLeft"),
        "arrowright" | "right" => Some("ArrowRight"),
        "plus" => Some("+"),
        _ => PUNCT
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&lower))
            .map(|(name, _)| *name),
    };
    if let Some(k) = named {
        return Some(k.to_string());
    }
    let tail = lower.strip_prefix('f')?;
    let tb = tail.as_bytes();
    let valid_fn = matches!(
        tb,
        [b'1'..=b'9'] | [b'1', b'0'..=b'9'] | [b'2', b'0'..=b'4']
    );
    valid_fn.then(|| format!("F{tail}"))
}

fn parse_stroke(raw: &str) -> Result<Stroke, String> {
    let s = raw.trim_matches(is_js_whitespace);
    if s.is_empty() {
        return Err("empty stroke".into());
    }
    let parts: Vec<&str> = if s == "+" {
        vec!["+"]
    } else if let Some(prefix) = s.strip_suffix("++") {
        let mut ps: Vec<&str> = prefix.split('+').collect();
        ps.push("+");
        ps
    } else {
        s.split('+').collect()
    };
    if parts.iter().any(|p| p.is_empty()) {
        return Err(format!("empty token in stroke '{raw}'"));
    }
    let (leaf, mod_parts) = parts
        .split_last()
        .ok_or_else(|| "empty stroke".to_string())?;
    let mut mods = 0u8;
    for &p in mod_parts {
        let bit = mod_alias(p).ok_or_else(|| format!("invalid modifier '{p}' in '{raw}'"))?;
        if mods & bit != 0 {
            return Err(format!("duplicate modifier '{p}' in '{raw}'"));
        }
        mods |= bit;
    }
    if parts.len() == 1 && leaf.len() == 1 && leaf.as_bytes()[0].is_ascii_uppercase() {
        mods |= MOD_BIT_SHIFT;
    }
    let key = norm_key(leaf).ok_or_else(|| format!("invalid key '{leaf}' in '{raw}'"))?;
    if is_spunct(&key) {
        mods &= !MOD_BIT_SHIFT;
    }
    let mut text = String::with_capacity(key.len() + 16);
    for &(bit, label) in CANON_MODS {
        if mods & bit != 0 {
            text.push_str(label);
            text.push('+');
        }
    }
    text.push_str(&key);
    Ok(Stroke { mods, key, text })
}

fn parse_chord_strokes(raw: &str) -> Result<Vec<Stroke>, String> {
    let parts: Vec<&str> = raw
        .trim_matches(is_js_whitespace)
        .split(is_js_whitespace)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return Err("shortcut chord must not be empty".into());
    }
    if parts.len() > MAX_CHORD_STROKES {
        return Err(format!(
            "shortcut sequence '{raw}' exceeds {MAX_CHORD_STROKES} strokes"
        ));
    }
    parts.into_iter().map(parse_stroke).collect()
}

fn join_strokes(strokes: &[Stroke]) -> String {
    strokes
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn expand_stroke(s: &Stroke, p: KeyPlatform) -> String {
    let mut mods = s.mods & !MOD_BIT_MOD;
    if s.mods & MOD_BIT_MOD != 0 {
        mods |= match p {
            KeyPlatform::Mac => MOD_BIT_META,
            KeyPlatform::Other => MOD_BIT_CTRL,
        };
    }
    if is_spunct(&s.key) {
        mods &= !MOD_BIT_SHIFT;
    }
    let mut out = String::with_capacity(s.key.len() + 16);
    for &(bit, label) in EXPAND_MODS {
        if mods & bit != 0 {
            out.push_str(label);
            out.push('+');
        }
    }
    out.push_str(&s.key);
    out
}

fn expand_strokes(strokes: &[Stroke], p: KeyPlatform) -> Vec<String> {
    strokes.iter().map(|s| expand_stroke(s, p)).collect()
}

fn is_bare_stroke(s: &Stroke) -> bool {
    s.mods == 0 || (s.mods == MOD_BIT_SHIFT && (s.key.len() == 1 || is_punct_name(&s.key)))
}

fn is_single_stroke(s: &Stroke) -> bool {
    is_bare_stroke(s) && (s.key.len() == 1 || s.key == "Space" || is_punct_name(&s.key))
}

/// Canonicalizes a `1..=4`-stroke chord identically to `clients/web/core/key.ts::canonicalizeChord`.
pub fn canonicalize_chord(raw: &str) -> Option<String> {
    parse_chord_strokes(raw).ok().map(|st| join_strokes(&st))
}

/// Canonicalizes a `1..=4`-stroke chord, returning a descriptive error on failure.
pub fn parse_canonical_chord(raw: &str) -> Result<String, String> {
    parse_chord_strokes(raw).map(|st| join_strokes(&st))
}

/// Expands `Mod` to `Meta` (`mac`) or `Ctrl` (`other`) in `Ctrl+Alt+Shift+Meta+<Key>` order.
pub fn expand_chord(raw: &str, platform: KeyPlatform) -> Option<String> {
    parse_chord_strokes(raw)
        .ok()
        .map(|st| expand_strokes(&st, platform).join(" "))
}

/// Returns `true` when `raw` is a valid single-stroke bare chord (unmodified or `Shift+<char>`).
pub fn is_bare_single_stroke_chord(raw: &str) -> bool {
    parse_chord_strokes(raw).is_ok_and(|st| st.len() == 1 && is_bare_stroke(&st[0]))
}

struct SacredTables {
    sacred_mac: HashSet<String>,
    sacred_other: HashSet<String>,
    undo_mac: HashSet<String>,
    undo_other: HashSet<String>,
}

fn build_exp_set(list: &[&str], p: KeyPlatform) -> HashSet<String> {
    list.iter()
        .map(|c| {
            let st = parse_stroke(c).expect("static sacred chord must parse");
            expand_stroke(&st, p)
        })
        .collect()
}

fn sacred_tables() -> &'static SacredTables {
    static TABLES: OnceLock<SacredTables> = OnceLock::new();
    TABLES.get_or_init(|| SacredTables {
        sacred_mac: build_exp_set(SACRED_RAW, KeyPlatform::Mac),
        sacred_other: build_exp_set(SACRED_RAW, KeyPlatform::Other),
        undo_mac: build_exp_set(UNDO_MAC_RAW, KeyPlatform::Mac),
        undo_other: build_exp_set(UNDO_OTHER_RAW, KeyPlatform::Other),
    })
}

fn is_sacred_stroke(first: &Stroke, p: KeyPlatform, when: &WhenAst) -> bool {
    let r = expand_stroke(first, p);
    let tbl = sacred_tables();
    let (sacred, undo) = match p {
        KeyPlatform::Mac => (&tbl.sacred_mac, &tbl.undo_mac),
        KeyPlatform::Other => (&tbl.sacred_other, &tbl.undo_other),
    };
    if undo.contains(&r) {
        let editable = WhenAst::Key("focus.editable".to_string());
        return sat_pair(when, true, &editable, true);
    }
    sacred.contains(&r)
}

/// Returns the first platform in `platforms` on which `chord`'s stroke 1 is sacred.
pub fn find_sacred_platform(
    chord: &str,
    when: &str,
    platforms: &[KeyPlatform],
) -> Result<Option<KeyPlatform>, String> {
    let st = parse_chord_strokes(chord)?;
    let w = parse_when(when)?;
    Ok(platforms
        .iter()
        .copied()
        .find(|&p| is_sacred_stroke(&st[0], p, &w)))
}

// ---------------------------------------------------------------------------
// WhenExpr parser, evaluator & bounded SAT solver (1:1 with clients/web/core/key.ts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum ContextValue {
    Bool(bool),
    Num(f64),
    Str(String),
}

impl PartialEq for ContextValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Num(a), Self::Num(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for ContextValue {}

impl ContextValue {
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Num(n) => *n != 0.0 && !n.is_nan(),
            Self::Str(s) => !s.is_empty(),
        }
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        match v {
            Value::Bool(b) => Some(Self::Bool(*b)),
            Value::Number(n) => n.as_f64().map(Self::Num),
            Value::String(s) => Some(Self::Str(s.clone())),
            _ => None,
        }
    }
}

fn is_bool_ctx(k: &str) -> bool {
    BOOL_CTX.contains(&k)
}

fn is_ctx_seg(seg: &str) -> bool {
    !seg.is_empty()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Validates a `WhenExpr` context key identically to `clients/web/core/key.ts::okCtx`.
pub fn is_valid_context_key(k: &str) -> bool {
    if is_bool_ctx(k) || OTHER_CTX.contains(&k) {
        return true;
    }
    let mut parts = k.split('.');
    let Some(head) = parts.next() else {
        return false;
    };
    if !head.eq_ignore_ascii_case("plugin") {
        return false;
    }
    let mut count = 0usize;
    for seg in parts {
        if !is_ctx_seg(seg) {
            return false;
        }
        count += 1;
    }
    count >= 2
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhenAst {
    Lit(bool),
    Key(String),
    Not(Box<WhenAst>),
    And(Box<WhenAst>, Box<WhenAst>),
    Or(Box<WhenAst>, Box<WhenAst>),
    Eq(String, ContextValue),
    Ne(String, ContextValue),
    In(String, Vec<ContextValue>),
}

#[derive(Debug, Clone)]
enum WhenTok {
    And,
    Or,
    Eq,
    Ne,
    Not,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    In,
    Id(String),
    Val(ContextValue),
}

fn tokenize_when(s: &str) -> Result<Vec<WhenTok>, String> {
    let mut toks = Vec::new();
    let mut i = 0usize;
    while i < s.len() {
        let rest = &s[i..];
        let ch = rest.chars().next().expect("i < s.len()");
        if is_js_whitespace(ch) {
            i += ch.len_utf8();
            continue;
        }
        if let Some((tok, len)) = match rest.as_bytes() {
            [b'&', b'&', ..] => Some((WhenTok::And, 2)),
            [b'|', b'|', ..] => Some((WhenTok::Or, 2)),
            [b'=', b'=', ..] => Some((WhenTok::Eq, 2)),
            [b'!', b'=', ..] => Some((WhenTok::Ne, 2)),
            [b'!', ..] => Some((WhenTok::Not, 1)),
            [b'(', ..] => Some((WhenTok::LParen, 1)),
            [b')', ..] => Some((WhenTok::RParen, 1)),
            [b'[', ..] => Some((WhenTok::LBracket, 1)),
            [b']', ..] => Some((WhenTok::RBracket, 1)),
            [b',', ..] => Some((WhenTok::Comma, 1)),
            _ => None,
        } {
            toks.push(tok);
            i += len;
            continue;
        }
        if ch == '\'' || ch == '"' {
            let quote = ch;
            let mut j = i + 1;
            let mut out = String::new();
            let mut closed = false;
            while j < s.len() {
                let c = s[j..].chars().next().expect("j < s.len()");
                j += c.len_utf8();
                if c == '\\' {
                    let Some(esc) = s[j..].chars().next() else {
                        break;
                    };
                    if is_js_line_terminator(esc) {
                        break;
                    }
                    j += esc.len_utf8();
                    out.push(esc);
                } else if c == quote {
                    closed = true;
                    break;
                } else {
                    out.push(c);
                }
            }
            if !closed {
                return Err(format!("Bad token '{quote}'"));
            }
            toks.push(WhenTok::Val(ContextValue::Str(out)));
            i = j;
            continue;
        }
        let bytes = s.as_bytes();
        let starts_num = bytes[i].is_ascii_digit()
            || (bytes[i] == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit));
        if starts_num {
            let mut j = i;
            if bytes[j] == b'-' {
                j += 1;
            }
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'.') && bytes.get(j + 1).is_some_and(u8::is_ascii_digit) {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
            }
            let num = s[i..j]
                .parse::<f64>()
                .map_err(|_| format!("Bad token '{}'", &s[i..j]))?;
            let norm = if num == 0.0 { 0.0 } else { num };
            toks.push(WhenTok::Val(ContextValue::Num(norm)));
            i = j;
            continue;
        }
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'.' | b'-'))
            {
                j += 1;
            }
            let word = &s[i..j];
            let tok = match word {
                "true" => WhenTok::Val(ContextValue::Bool(true)),
                "false" => WhenTok::Val(ContextValue::Bool(false)),
                "in" => WhenTok::In,
                _ => WhenTok::Id(word.to_string()),
            };
            toks.push(tok);
            i = j;
            continue;
        }
        return Err(format!("Bad token '{ch}'"));
    }
    Ok(toks)
}

struct WhenParser {
    toks: Vec<WhenTok>,
    pos: usize,
    depth: usize,
}

impl WhenParser {
    fn next(&mut self) -> Option<WhenTok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn peek(&self) -> Option<&WhenTok> {
        self.toks.get(self.pos)
    }

    fn lit(&mut self) -> Result<ContextValue, String> {
        match self.next() {
            Some(WhenTok::Val(v)) => Ok(v),
            _ => Err("Expected literal".into()),
        }
    }

    fn parse_or(&mut self) -> Result<WhenAst, String> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(WhenTok::Or)) {
            self.pos += 1;
            let right = self.parse_and()?;
            left = WhenAst::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<WhenAst, String> {
        let mut left = self.parse_un()?;
        while matches!(self.peek(), Some(WhenTok::And)) {
            self.pos += 1;
            let right = self.parse_un()?;
            left = WhenAst::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_un(&mut self) -> Result<WhenAst, String> {
        self.depth += 1;
        if self.depth > MAX_WHEN_DEPTH {
            self.depth -= 1;
            return Err("Expr too deep".into());
        }
        let res = self.parse_un_inner();
        self.depth -= 1;
        res
    }

    fn parse_un_inner(&mut self) -> Result<WhenAst, String> {
        let Some(tok) = self.next() else {
            return Err("Unexpected end".into());
        };
        match tok {
            WhenTok::Not => Ok(WhenAst::Not(Box::new(self.parse_un()?))),
            WhenTok::LParen => {
                let inner = self.parse_or()?;
                if !matches!(self.next(), Some(WhenTok::RParen)) {
                    return Err("Missing )".into());
                }
                Ok(inner)
            }
            WhenTok::Val(ContextValue::Bool(b)) => Ok(WhenAst::Lit(b)),
            WhenTok::Id(k) if is_valid_context_key(&k) => match self.peek() {
                Some(WhenTok::Eq) => {
                    self.pos += 1;
                    Ok(WhenAst::Eq(k, self.lit()?))
                }
                Some(WhenTok::Ne) => {
                    self.pos += 1;
                    Ok(WhenAst::Ne(k, self.lit()?))
                }
                Some(WhenTok::In) => {
                    self.pos += 1;
                    if !matches!(self.next(), Some(WhenTok::LBracket)) {
                        return Err("Expected [".into());
                    }
                    let mut vs = Vec::new();
                    while self.peek().is_some() && !matches!(self.peek(), Some(WhenTok::RBracket)) {
                        if !vs.is_empty() && !matches!(self.next(), Some(WhenTok::Comma)) {
                            return Err("Expected ,".into());
                        }
                        if !matches!(self.peek(), Some(WhenTok::RBracket)) {
                            vs.push(self.lit()?);
                        }
                    }
                    if !matches!(self.next(), Some(WhenTok::RBracket)) {
                        return Err("Missing ]".into());
                    }
                    Ok(WhenAst::In(k, vs))
                }
                _ => Ok(WhenAst::Key(k)),
            },
            WhenTok::Id(k) => Err(format!("Unknown key '{k}'")),
            other => Err(format!("Unknown key '{other:?}'")),
        }
    }
}

/// Parses a `WhenExpr` identically to `clients/web/core/key.ts::compileWhen`.
pub fn parse_when(src: &str) -> Result<WhenAst, String> {
    let s = src.trim_matches(is_js_whitespace);
    if s.is_empty() {
        return Ok(WhenAst::Lit(true));
    }
    if s.len() > MAX_WHEN_BYTES {
        return Err(format!("WhenExpr exceeds {MAX_WHEN_BYTES} bytes"));
    }
    let mut parser = WhenParser {
        toks: tokenize_when(s)?,
        pos: 0,
        depth: 0,
    };
    let ast = parser.parse_or()?;
    if parser.pos != parser.toks.len() {
        return Err("Trailing token".into());
    }
    Ok(ast)
}

/// Evaluates a parsed [`WhenAst`] against a context lookup (missing keys are falsy/`undefined`).
pub fn eval_when<'a>(ast: &WhenAst, get: &dyn Fn(&str) -> Option<&'a ContextValue>) -> bool {
    match ast {
        WhenAst::Lit(b) => *b,
        WhenAst::Key(k) => get(k).is_some_and(ContextValue::is_truthy),
        WhenAst::Not(x) => !eval_when(x, get),
        WhenAst::And(a, b) => eval_when(a, get) && eval_when(b, get),
        WhenAst::Or(a, b) => eval_when(a, get) || eval_when(b, get),
        WhenAst::Eq(k, v) => get(k) == Some(v),
        WhenAst::Ne(k, v) => get(k) != Some(v),
        WhenAst::In(k, vs) => get(k).is_some_and(|cur| vs.contains(cur)),
    }
}

#[derive(Clone, Default)]
struct SatEnv<'a> {
    b: HashMap<&'a str, bool>,
    eq: HashMap<&'a str, Vec<&'a ContextValue>>,
    ne: HashMap<&'a str, Vec<&'a ContextValue>>,
}

impl SatEnv<'_> {
    fn is_consistent(&self) -> bool {
        self.eq.iter().all(|(k, vs)| {
            let banned = self.ne.get(k);
            let want_b = self.b.get(k);
            vs.iter().any(|v| {
                !banned.is_some_and(|ns| ns.contains(v))
                    && want_b.is_none_or(|&bv| v.is_truthy() == bv)
            })
        }) && self.b.iter().all(|(k, &bv)| {
            !is_bool_ctx(k)
                || !self
                    .ne
                    .get(k)
                    .is_some_and(|ns| ns.contains(&&ContextValue::Bool(bv)))
        })
    }
}

/// Iterative DFS mirroring `clients/web/core/key.ts::sat` (exact step-budget count and left-first order;
/// returns `true` conservatively on budget exhaustion so overlap and entailment fail closed).
fn sat_pair(a: &WhenAst, pos_a: bool, b: &WhenAst, pos_b: bool) -> bool {
    let mut remaining = SAT_STEP_LIMIT;
    // `goals` stores the next goal at the back (LIFO) so popping matches TS `[head, ...rest]`.
    let mut branches: Vec<(Vec<(&WhenAst, bool)>, SatEnv<'_>)> =
        vec![(vec![(b, pos_b), (a, pos_a)], SatEnv::default())];
    while let Some((mut goals, mut env)) = branches.pop() {
        loop {
            remaining = remaining.saturating_sub(1);
            if remaining == 0 {
                return true;
            }
            let Some((node, pos)) = goals.pop() else {
                if env.is_consistent() {
                    return true;
                }
                break;
            };
            match node {
                WhenAst::Lit(v) => {
                    if *v != pos {
                        break;
                    }
                }
                WhenAst::Not(inner) => goals.push((inner, !pos)),
                WhenAst::And(l, r) | WhenAst::Or(l, r) => {
                    let is_conj = matches!(node, WhenAst::And(_, _)) == pos;
                    if is_conj {
                        goals.push((r, pos));
                        goals.push((l, pos));
                    } else {
                        let mut right_goals = goals.clone();
                        right_goals.push((r, pos));
                        branches.push((right_goals, env.clone()));
                        goals.push((l, pos));
                    }
                }
                WhenAst::Key(k) => {
                    if env.b.get(k.as_str()).is_some_and(|&cur| cur != pos) {
                        break;
                    }
                    env.b.insert(k.as_str(), pos);
                }
                WhenAst::Eq(k, ContextValue::Bool(bv)) | WhenAst::Ne(k, ContextValue::Bool(bv))
                    if is_bool_ctx(k) =>
                {
                    let want = (matches!(node, WhenAst::Eq(_, _)) == pos) == *bv;
                    if env.b.get(k.as_str()).is_some_and(|&cur| cur != want) {
                        break;
                    }
                    env.b.insert(k.as_str(), want);
                }
                WhenAst::Eq(k, v) | WhenAst::Ne(k, v) => {
                    let want = matches!(node, WhenAst::Eq(_, _)) == pos;
                    if !apply_sat_set(&mut env, k, std::slice::from_ref(v), want) {
                        break;
                    }
                }
                WhenAst::In(k, vs) => {
                    if !apply_sat_set(&mut env, k, vs, pos) {
                        break;
                    }
                }
            }
        }
    }
    false
}

fn apply_sat_set<'a>(env: &mut SatEnv<'a>, k: &'a str, vs: &'a [ContextValue], want: bool) -> bool {
    if want {
        let nxt: Vec<&'a ContextValue> = match env.eq.get(k) {
            Some(cur) => vs.iter().filter(|v| cur.contains(v)).collect(),
            None => vs.iter().collect(),
        };
        if nxt.is_empty() {
            return false;
        }
        env.eq.insert(k, nxt);
    } else {
        env.ne.entry(k).or_default().extend(vs.iter());
    }
    true
}

/// Returns `true` if `a` and `b` may both evaluate to `true` (1:1 with `clients/web/core/key.ts`).
pub fn when_may_overlap(a: &str, b: &str) -> Result<bool, String> {
    let wa = parse_when(a)?;
    let wb = parse_when(b)?;
    Ok(sat_pair(&wa, true, &wb, true))
}

/// Returns `true` iff `when` is satisfiable and logically entails
/// `view.id in own_pages || pane.kind in own_blocks` (rejecting `|| true` escapes,
/// empty scopes, vacuous `false`, and SAT-budget exhaustion fail-closed).
pub fn when_entails_own_scope(
    when: &str,
    own_pages: &BTreeSet<String>,
    own_blocks: &BTreeSet<String>,
) -> bool {
    if own_pages.is_empty() && own_blocks.is_empty() {
        return false;
    }
    let Ok(w) = parse_when(when) else {
        return false;
    };
    if !sat_pair(&w, true, &WhenAst::Lit(true), true) {
        return false;
    }
    let scope = WhenAst::Or(
        Box::new(WhenAst::In(
            "view.id".to_string(),
            own_pages.iter().cloned().map(ContextValue::Str).collect(),
        )),
        Box::new(WhenAst::In(
            "pane.kind".to_string(),
            own_blocks.iter().cloned().map(ContextValue::Str).collect(),
        )),
    );
    !sat_pair(&w, true, &scope, false)
}

fn auto_safety_clauses_for_strokes(strokes: &[Stroke]) -> &'static [&'static str] {
    let Some(first) = strokes.first() else {
        return &[];
    };
    let bare_space_or_enter = first.mods == 0 && matches!(first.key.as_str(), "Space" | "Enter");
    if bare_space_or_enter || (strokes.len() >= 2 && is_single_stroke(first)) {
        STRICT_BARE_SAFETY_CLAUSES
    } else if is_single_stroke(first) {
        BARE_SAFETY_CLAUSES
    } else {
        &[]
    }
}

fn apply_auto_safety_to_strokes(strokes: &[Stroke], when: &str) -> Result<String, String> {
    let trimmed = when.trim_matches(is_js_whitespace);
    let ast = parse_when(trimmed)?;
    let clauses = auto_safety_clauses_for_strokes(strokes);
    if clauses.is_empty() {
        return Ok(trimmed.to_string());
    }
    if trimmed.is_empty() {
        return Ok(clauses.join(" && "));
    }
    let mut missing = Vec::new();
    for &clause in clauses {
        let key = clause.strip_prefix('!').expect("negated safety clause");
        let key_ast = WhenAst::Key(key.to_string());
        if sat_pair(&ast, true, &key_ast, true) {
            missing.push(clause);
        }
    }
    if missing.is_empty() {
        return Ok(trimmed.to_string());
    }
    let head = if matches!(ast, WhenAst::Or(_, _)) {
        format!("({trimmed})")
    } else {
        trimmed.to_string()
    };
    let combined = format!("{head} && {}", missing.join(" && "));
    let _ = parse_when(&combined)?;
    Ok(combined)
}

/// Applies the `OD-5(A)` bare-key auto-safety guard idempotently:
/// - bare single-character / `Shift+<char>` chords intersect with [`BARE_SAFETY_GUARD`];
/// - bare `Space`/`Enter` and multi-stroke bare leaders intersect with [`STRICT_BARE_SAFETY_GUARD`];
/// - empty `""` (unbound), modified, and non-character keys (e.g. `F6`, `Escape`) stay unchanged.
pub fn apply_auto_safety_guard(chord: &str, when: &str) -> Result<String, String> {
    if chord.is_empty() {
        let trimmed = when.trim_matches(is_js_whitespace);
        let _ = parse_when(trimmed)?;
        return Ok(trimmed.to_string());
    }
    let strokes = parse_chord_strokes(chord)?;
    apply_auto_safety_to_strokes(&strokes, when)
}

// ---------------------------------------------------------------------------
// KeyBinding validation (1:1 with clients/web/core/key.ts::validateBindings)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub chord: String,
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<KeymapLayer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyConflict {
    pub code: ShortcutDiagnosticCode,
    pub chord: String,
    pub binding: KeyBinding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing: Option<KeyBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<KeyPlatform>,
    pub message: String,
}

/// Optional command-to-door lookup callback for [`validate_bindings`].
pub type DoorLookup<'a> = &'a dyn Fn(&str) -> Option<ShortcutDoor>;

pub struct ValidateBindingsOptions<'a> {
    pub platforms: &'a [KeyPlatform],
    pub get_door: Option<DoorLookup<'a>>,
}

impl Default for ValidateBindingsOptions<'_> {
    fn default() -> Self {
        Self {
            platforms: &KeyPlatform::ALL,
            get_door: None,
        }
    }
}

fn is_seq_prefix_overlap(a: &[String], b: &[String]) -> bool {
    let n = a.len().min(b.len());
    a[..n] == b[..n]
}

/// Validates a flat binding list identically to `clients/web/core/key.ts::validateBindings`.
pub fn validate_bindings(
    bindings: &[KeyBinding],
    opts: &ValidateBindingsOptions<'_>,
) -> Vec<KeyConflict> {
    struct Row {
        binding: KeyBinding,
        layer: KeymapLayer,
        rank: u8,
        strokes: Vec<Stroke>,
        when: WhenAst,
    }
    let mut order: Vec<(usize, u8, u8)> = bindings
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let rank = b.layer.unwrap_or_default().rank();
            let u = u8::from(b.command.is_some());
            (i, rank, u)
        })
        .collect();
    order.sort_by_key(|&(i, rank, u)| (rank, u, i));

    let mut ok: Vec<Row> = Vec::new();
    let mut bad: Vec<KeyConflict> = Vec::new();
    for (idx, rank, _) in order {
        let b = &bindings[idx];
        let layer = b.layer.unwrap_or_default();
        let strokes = match parse_chord_strokes(&b.chord) {
            Ok(st) => st,
            Err(msg) => {
                bad.push(KeyConflict {
                    code: ShortcutDiagnosticCode::InvalidChord,
                    chord: b.chord.clone(),
                    binding: b.clone(),
                    existing: None,
                    platform: None,
                    message: msg,
                });
                continue;
            }
        };
        let canon = join_strokes(&strokes);
        let when = match parse_when(b.when.as_deref().unwrap_or("")) {
            Ok(w) => w,
            Err(msg) => {
                bad.push(KeyConflict {
                    code: ShortcutDiagnosticCode::InvalidWhen,
                    chord: canon,
                    binding: b.clone(),
                    existing: None,
                    platform: None,
                    message: msg,
                });
                continue;
            }
        };
        if let Some(ref cmd) = b.command {
            if let Some(&sp) = opts
                .platforms
                .iter()
                .find(|&&p| is_sacred_stroke(&strokes[0], p, &when))
            {
                bad.push(KeyConflict {
                    code: ShortcutDiagnosticCode::SacredShortcut,
                    chord: canon.clone(),
                    binding: b.clone(),
                    existing: None,
                    platform: Some(sp),
                    message: format!("'{canon}' is a sacred shortcut on {}", sp.as_str()),
                });
                continue;
            }
            if strokes.len() == 1
                && is_bare_stroke(&strokes[0])
                && opts.get_door.and_then(|f| f(cmd)) == Some(ShortcutDoor::OneWay)
            {
                bad.push(KeyConflict {
                    code: ShortcutDiagnosticCode::BareOneWay,
                    chord: canon.clone(),
                    binding: b.clone(),
                    existing: None,
                    platform: None,
                    message: format!(
                        "bare chord '{canon}' cannot bind one-way command '{cmd}'; add a modifier or second stroke"
                    ),
                });
                continue;
            }
            let mut err = None;
            'plat: for &p in opts.platforms {
                let seq = expand_strokes(&strokes, p);
                for prev in &ok {
                    if prev.binding.command.is_none() {
                        continue;
                    }
                    let ps = expand_strokes(&prev.strokes, p);
                    if !is_seq_prefix_overlap(&seq, &ps) || !sat_pair(&prev.when, true, &when, true)
                    {
                        continue;
                    }
                    let muted = ok.iter().any(|u| {
                        u.binding.command.is_none()
                            && u.rank > prev.rank
                            && u.rank <= rank
                            && expand_strokes(&u.strokes, p) == ps
                            && !sat_pair(&prev.when, true, &u.when, false)
                    });
                    if muted {
                        continue;
                    }
                    let code = if seq.len() == ps.len() && prev.layer == layer {
                        Some(ShortcutDiagnosticCode::DuplicateChord)
                    } else if seq.len() != ps.len() {
                        Some(ShortcutDiagnosticCode::PrefixShadow)
                    } else {
                        None
                    };
                    if let Some(code) = code {
                        err = Some(KeyConflict {
                            code,
                            chord: canon.clone(),
                            binding: b.clone(),
                            existing: Some(prev.binding.clone()),
                            platform: Some(p),
                            message: canon.clone(),
                        });
                        break 'plat;
                    }
                }
            }
            if let Some(c) = err {
                bad.push(c);
                continue;
            }
        }
        ok.push(Row {
            binding: b.clone(),
            layer,
            rank,
            strokes,
            when,
        });
    }
    bad
}
