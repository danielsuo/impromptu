//! Per-plugin sparse `[ui.shortcuts.plugins.<name>]` override parsing,
//! lifecycle-aware conflict validation, and lossless legacy `[ui.shortcuts]`
//! mapping and migration helpers.

use super::join_setting_path;
use super::{
    apply_auto_safety_to_strokes, canonicalize_chord, expand_strokes, find_sacred_platform,
    is_bare_stroke, is_js_whitespace, is_sacred_stroke, is_seq_prefix_overlap, is_valid_command_id,
    join_strokes, parse_canonical_chord, parse_chord_strokes, parse_when, sat_pair,
    validate_owned_command_id, validate_shortcut_args, validate_when_namespace, KeyPlatform,
    KeymapPresetId, MvpPluginShortcutDecl, ShortcutDiagnostic, ShortcutDiagnosticCode,
    ShortcutDoor, ShortcutPlatform, Stroke, WhenAst, MAX_OVERRIDE_CHORDS, VIEWS_PLUGIN,
};
use crate::blocks::plugin_block_prefix;
use impromptu_core::plugin::is_valid_plugin_ident;
use impromptu_core::redact::{
    is_sensitive_key_name, normalize_sensitive_key_name, redact_secrets, REDACTED,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const LEGACY_RETIRED_KEYS: &[&str] = &[
    "toggle_aux",
    "focus_tmux_cmd",
    "next_window",
    "prev_window",
    "dismiss",
];

const LEGACY_SHELL_NAMESPACES: &[&str] =
    &["ui", "focus", "layout", "key", "theme", "agent", "list"];

/// Historical pre-K2 `config.toml` UI-shell package identifier used strictly as a fallback when a
/// caller invokes [`map_legacy_command`] / [`migrate_legacy_shortcuts`] without explicit
/// `contract:ui_shell@1` contract metadata AND that plugin is present in `known_plugins`.
const LEGACY_K2_SHELL_NAMESPACE: &str = "workbench";

/// Exact legacy shell/preset command IDs from `clients/web/core/key.ts` that map cleanly
/// to `<ui_shell>.<id>` and back without stripping native shell commands such as
/// `<ui_shell>.layout.swap`, `<ui_shell>.theme.set`, or `<ui_shell>.focus.set`.
const LEGACY_PRESET_COMMANDS: &[&str] = &[
    "omnibox.commands",
    "omnibox.search",
    "ui.undo",
    "ui.redo",
    "focus.cycle_region",
    "focus.primary_input",
    "layout.split",
    "layout.focus",
    "layout.zoom",
    "layout.equalize",
    "layout.close_pane",
    "layout.toggle_pin",
    "layout.toggle_float",
    "layout.resize_mode",
    "layout.resize",
    "layout.next_pane",
    "theme.cycle_scheme",
    "agent.stop_driving",
    "list.next",
    "list.prev",
    "list.first",
    "list.last",
    "list.filter",
];

// ---------------------------------------------------------------------------
// Per-plugin sparse user overrides ([ui.shortcuts.plugins.<name>])
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuredShortcutOverride {
    pub chord: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<ShortcutPlatform>,
}

/// Canonical sparse user override shape (`OD-4(A)`):
/// string (`"Mod+k"` or `""` unbind), `1..=4` string array (`[]` normalizes to `""`),
/// structured `{ chord, when?, args?, platform? }`, or `1..=4` structured array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutOverride {
    Single(String),
    Chords(Vec<String>),
    Structured(StructuredShortcutOverride),
    StructuredList(Vec<StructuredShortcutOverride>),
}

impl ShortcutOverride {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Single(s) => Value::String(s.clone()),
            Self::Chords(list) => Value::Array(list.iter().cloned().map(Value::String).collect()),
            Self::Structured(entry) => serde_json::to_value(entry).unwrap_or(Value::Null),
            Self::StructuredList(list) => serde_json::to_value(list).unwrap_or(Value::Null),
        }
    }
}

fn parse_structured_override(
    plugin: &str,
    val: &Value,
) -> Result<StructuredShortcutOverride, (ShortcutDiagnosticCode, String)> {
    let raw: StructuredShortcutOverride = serde_json::from_value(val.clone())
        .map_err(|e| (ShortcutDiagnosticCode::InvalidSchema, e.to_string()))?;
    let chord = if raw.chord.is_empty() {
        String::new()
    } else {
        parse_canonical_chord(&raw.chord).map_err(|e| (ShortcutDiagnosticCode::InvalidChord, e))?
    };
    let when = match raw.when {
        None => None,
        Some(w) => {
            let trimmed = w.trim_matches(is_js_whitespace).to_string();
            let ast = parse_when(&trimmed).map_err(|e| (ShortcutDiagnosticCode::InvalidWhen, e))?;
            validate_when_namespace(plugin, &ast)
                .map_err(|e| (ShortcutDiagnosticCode::NamespaceViolation, e))?;
            Some(trimmed)
        }
    };
    let args = raw
        .args
        .as_ref()
        .map(validate_shortcut_args)
        .transpose()
        .map_err(|e| (ShortcutDiagnosticCode::InvalidSchema, e))?;
    let platform = raw.platform.filter(|p| !p.is_all());
    Ok(StructuredShortcutOverride {
        chord,
        when,
        args,
        platform,
    })
}

/// Parses and canonicalizes one `[ui.shortcuts.plugins.<plugin>]."<command>"` override value.
pub fn parse_shortcut_override(
    plugin: &str,
    val: &Value,
) -> Result<ShortcutOverride, (ShortcutDiagnosticCode, String)> {
    match val {
        Value::String(s) => {
            if s.is_empty() {
                Ok(ShortcutOverride::Single(String::new()))
            } else {
                parse_canonical_chord(s)
                    .map(ShortcutOverride::Single)
                    .map_err(|e| (ShortcutDiagnosticCode::InvalidChord, e))
            }
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Ok(ShortcutOverride::Single(String::new()));
            }
            if items.len() > MAX_OVERRIDE_CHORDS {
                return Err((
                    ShortcutDiagnosticCode::InvalidChord,
                    format!("shortcut override array exceeds {MAX_OVERRIDE_CHORDS} entries"),
                ));
            }
            if items.iter().all(Value::is_string) {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let s = item.as_str().expect("checked is_string");
                    if s.is_empty() {
                        return Err((
                            ShortcutDiagnosticCode::InvalidChord,
                            "empty chord is not allowed inside a non-empty chord array; use \"\" or [] to unbind".into(),
                        ));
                    }
                    let canon = parse_canonical_chord(s)
                        .map_err(|e| (ShortcutDiagnosticCode::InvalidChord, e))?;
                    out.push(canon);
                }
                Ok(ShortcutOverride::Chords(out))
            } else if items.iter().all(Value::is_object) {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(parse_structured_override(plugin, item)?);
                }
                Ok(ShortcutOverride::StructuredList(out))
            } else {
                Err((
                    ShortcutDiagnosticCode::InvalidSchema,
                    "shortcut override array must contain only chord strings or only override tables".into(),
                ))
            }
        }
        Value::Object(_) => parse_structured_override(plugin, val).map(ShortcutOverride::Structured),
        _ => Err((
            ShortcutDiagnosticCode::InvalidSchema,
            "shortcut override must be a chord string, chord array, or { chord, when?, args?, platform? } table".into(),
        )),
    }
}

/// JSON Schema for one `[ui.shortcuts.plugins.<plugin>]` `RecordMap` field.
pub fn plugin_shortcut_table_schema(plugin: &str) -> Value {
    let structured = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["chord"],
        "properties": {
            "chord": { "type": "string" },
            "when": { "type": "string" },
            "args": { "type": "object" },
            "platform": { "type": "string", "enum": ["all", "mac", "other"] }
        }
    });
    json!({
        "type": "object",
        "default": {},
        "title": format!("{plugin} shortcuts"),
        "description": format!(
            "Sparse keyboard shortcut overrides owned by plugin '{plugin}' (empty string unbinds)."
        ),
        "x-control": "record_map",
        "x-reload": "hot",
        "x-advanced": true,
        "additionalProperties": {
            "anyOf": [
                { "type": "string" },
                { "type": "array", "maxItems": MAX_OVERRIDE_CHORDS, "items": { "type": "string" } },
                structured.clone(),
                { "type": "array", "minItems": 1, "maxItems": MAX_OVERRIDE_CHORDS, "items": structured }
            ]
        }
    })
}

/// Returns `true` when `ov` matches the exact effective default binding(s) of `command` in `preset`
/// (so sparse `PATCH /api/settings` can prune redundant overrides back to default).
pub fn override_matches_default(
    ov: &ShortcutOverride,
    command: &str,
    preset: KeymapPresetId,
    defaults: &[MvpPluginShortcutDecl],
) -> bool {
    let matching: Vec<&MvpPluginShortcutDecl> = defaults
        .iter()
        .filter(|d| d.command == command && d.active_in_preset(preset))
        .collect();
    if matching.is_empty() {
        return false;
    }
    let bound: Vec<&MvpPluginShortcutDecl> = matching
        .iter()
        .copied()
        .filter(|d| !d.chord.is_empty())
        .collect();
    match ov {
        ShortcutOverride::Single(s) if s.is_empty() => bound.is_empty(),
        ShortcutOverride::Single(s) => {
            bound.len() == 1 && bound[0].platform.is_all() && bound[0].chord == *s
        }
        ShortcutOverride::Chords(list) => {
            bound.len() == list.len()
                && bound.iter().all(|d| d.platform.is_all())
                && shared_declared_when(&bound).is_some()
                && bound.iter().zip(list).all(|(d, c)| d.chord == *c)
        }
        ShortcutOverride::Structured(entry) => {
            if bound.len() != 1 {
                return false;
            }
            let d = bound[0];
            let entry_plat = entry.platform.unwrap_or_default();
            let when_ok = entry.when.as_deref().is_none_or(|w| w == d.declared_when());
            let args_ok = entry.args.is_none() || entry.args == d.args;
            entry.chord == d.chord && entry_plat == d.platform && when_ok && args_ok
        }
        ShortcutOverride::StructuredList(_) => false,
    }
}

fn shared_declared_when(decls: &[&MvpPluginShortcutDecl]) -> Option<String> {
    let first = decls.first()?.declared_when();
    decls[1..]
        .iter()
        .all(|d| d.declared_when() == first)
        .then(|| first.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InactivePluginReason {
    Disabled,
    NotInstalled,
}

/// Secret-scrubbed snapshot of a disabled or uninstalled plugin's preserved
/// `[ui.shortcuts.plugins.<plugin>]` table (exposed for Settings UI's collapsed disclosure).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InactivePluginShortcuts {
    pub plugin: String,
    pub path: String,
    pub reason: InactivePluginReason,
    pub overrides: BTreeMap<String, Value>,
}

/// Inputs for validating `[ui.shortcuts.plugins.*]` against active plugin defaults and lifecycle.
pub struct ShortcutOverrideValidationInput<'a> {
    pub preset: KeymapPresetId,
    /// Raw `[ui.shortcuts.plugins]` map (`plugin -> value`).
    pub plugin_tables: &'a Map<String, Value>,
    /// All installed/discovered plugin names. When `None`, every plugin in `plugin_tables` is
    /// treated as installed (standalone validation without plugin discovery).
    pub installed_plugins: Option<&'a BTreeSet<String>>,
    /// Installed plugins that are currently disabled.
    pub disabled_plugins: &'a BTreeSet<String>,
    /// Plugins whose `[ui.shortcuts.plugins.<p>]` table was explicitly written by the current patch
    /// (syntax/namespace/sacred/bare-one-way are still checked even while disabled).
    pub explicitly_written_plugins: &'a BTreeSet<String>,
    /// Already trust-filtered and collision-resolved active defaults (`plugin -> decls`).
    pub active_defaults: &'a BTreeMap<String, Vec<MvpPluginShortcutDecl>>,
    /// Strictest known door per command ID (from `[[ui.shortcuts]]` and `[[ui.commands]]`).
    pub command_doors: &'a BTreeMap<String, ShortcutDoor>,
    /// Optional first-party `contract:ui_shell@1` plugin name (`None` when no UI shell is installed).
    pub ui_shell_plugin: Option<&'a str>,
    /// Optional non-superseded legacy bindings (`plugin -> (canonical_cmd -> (chord, path))`)
    /// checked for collisions against active `[ui.shortcuts.plugins.*]` entries.
    pub legacy_overrides: &'a BTreeMap<String, BTreeMap<String, (String, String)>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShortcutOverrideReport {
    pub errors: Vec<ShortcutDiagnostic>,
    pub warnings: Vec<ShortcutDiagnostic>,
    pub inactive: Vec<InactivePluginShortcuts>,
}

struct DefaultRow {
    plugin: String,
    command: String,
    chord: String,
    strokes: Vec<Stroke>,
    when: WhenAst,
    args: Option<Value>,
    platform: ShortcutPlatform,
}

struct UserMute {
    command: String,
    platform: ShortcutPlatform,
    args: Option<Value>,
    when: Option<WhenAst>,
}

struct UserRow {
    plugin: String,
    command: String,
    path: String,
    chord: String,
    strokes: Vec<Stroke>,
    when: WhenAst,
    platform: ShortcutPlatform,
    from_legacy: bool,
}

pub fn shortcut_plugin_path(plugin: &str) -> String {
    join_setting_path(&[
        "ui".into(),
        "shortcuts".into(),
        "plugins".into(),
        plugin.to_string(),
    ])
}

pub fn shortcut_entry_path(plugin: &str, command: &str) -> String {
    join_setting_path(&[
        "ui".into(),
        "shortcuts".into(),
        "plugins".into(),
        plugin.to_string(),
        command.to_string(),
    ])
}

fn push_entry_err(
    out: &mut Vec<ShortcutDiagnostic>,
    code: ShortcutDiagnosticCode,
    plugin: &str,
    cmd: &str,
    chord: Option<&str>,
    platform: Option<KeyPlatform>,
    msg: String,
) {
    let mut d = ShortcutDiagnostic::new(
        code,
        shortcut_entry_path(plugin, cmd),
        format!("{}: {msg}", code.as_str()),
    );
    d.plugin = Some(plugin.to_string());
    d.command = Some(cmd.to_string());
    d.chord = chord.map(str::to_string);
    d.platform = platform;
    out.push(d);
}

fn collect_override_entries(
    plugin: &str,
    cmd: &str,
    ov: ShortcutOverride,
    input: &ShortcutOverrideValidationInput<'_>,
    rows: &mut Vec<UserRow>,
    mutes: &mut Vec<UserMute>,
    errors: &mut Vec<ShortcutDiagnostic>,
) {
    let matching_defaults: Vec<&MvpPluginShortcutDecl> = input
        .active_defaults
        .get(plugin)
        .into_iter()
        .flatten()
        .filter(|d| d.command == cmd && d.active_in_preset(input.preset))
        .collect();
    let inherited_when = shared_declared_when(&matching_defaults).unwrap_or_default();
    let door = input.command_doors.get(cmd).copied();
    let path = shortcut_entry_path(plugin, cmd);

    struct OverrideItem {
        chord: String,
        explicit_when: Option<String>,
        args: Option<Value>,
        platform: ShortcutPlatform,
        is_structured: bool,
    }
    let plain = |chord: String| OverrideItem {
        chord,
        explicit_when: None,
        args: None,
        platform: ShortcutPlatform::All,
        is_structured: false,
    };
    let structured = |e: StructuredShortcutOverride| OverrideItem {
        chord: e.chord,
        explicit_when: e.when,
        args: e.args,
        platform: e.platform.unwrap_or_default(),
        is_structured: true,
    };
    let items: Vec<OverrideItem> = match ov {
        ShortcutOverride::Single(c) => vec![plain(c)],
        ShortcutOverride::Chords(cs) => cs.into_iter().map(plain).collect(),
        ShortcutOverride::Structured(e) => vec![structured(e)],
        ShortcutOverride::StructuredList(es) => es.into_iter().map(structured).collect(),
    };

    for OverrideItem {
        chord,
        explicit_when,
        args,
        platform,
        is_structured,
    } in items
    {
        if chord.is_empty() {
            let mute_when = if is_structured {
                explicit_when
                    .as_deref()
                    .filter(|w| !w.is_empty())
                    .and_then(|w| parse_when(w).ok())
            } else {
                None
            };
            mutes.push(UserMute {
                command: cmd.to_string(),
                platform,
                args,
                when: mute_when,
            });
            continue;
        }
        mutes.push(UserMute {
            command: cmd.to_string(),
            platform,
            args: if is_structured { args } else { None },
            when: None,
        });
        let base_when = explicit_when.as_deref().unwrap_or(&inherited_when);
        let strokes = match parse_chord_strokes(&chord) {
            Ok(st) => st,
            Err(msg) => {
                push_entry_err(
                    errors,
                    ShortcutDiagnosticCode::InvalidChord,
                    plugin,
                    cmd,
                    Some(&chord),
                    None,
                    msg,
                );
                continue;
            }
        };
        let eff_when =
            match apply_auto_safety_to_strokes(&strokes, base_when).and_then(|s| parse_when(&s)) {
                Ok(w) => w,
                Err(msg) => {
                    push_entry_err(
                        errors,
                        ShortcutDiagnosticCode::InvalidWhen,
                        plugin,
                        cmd,
                        Some(&chord),
                        None,
                        msg,
                    );
                    continue;
                }
            };
        if let Some(&sp) = platform
            .platforms()
            .iter()
            .find(|&&p| is_sacred_stroke(&strokes[0], p, &eff_when))
        {
            push_entry_err(
                errors,
                ShortcutDiagnosticCode::SacredShortcut,
                plugin,
                cmd,
                Some(&chord),
                Some(sp),
                format!(
                    "chord '{chord}' for '{cmd}' is a sacred shortcut on {}",
                    sp.as_str()
                ),
            );
            continue;
        }
        if strokes.len() == 1 && is_bare_stroke(&strokes[0]) && door == Some(ShortcutDoor::OneWay) {
            push_entry_err(
                errors,
                ShortcutDiagnosticCode::BareOneWay,
                plugin,
                cmd,
                Some(&chord),
                None,
                format!(
                    "bare chord '{chord}' cannot bind one-way command '{cmd}'; add a modifier or second stroke"
                ),
            );
            continue;
        }
        rows.push(UserRow {
            plugin: plugin.to_string(),
            command: cmd.to_string(),
            path: path.clone(),
            chord,
            strokes,
            when: eff_when,
            platform,
            from_legacy: false,
        });
    }
}

fn is_default_muted(def: &DefaultRow, p: KeyPlatform, mutes: &[UserMute]) -> bool {
    mutes.iter().any(|m| {
        m.command == def.command
            && m.platform.includes(p)
            && m.args.as_ref().is_none_or(|a| def.args.as_ref() == Some(a))
            && m.when
                .as_ref()
                .is_none_or(|mw| !sat_pair(&def.when, true, mw, false))
    })
}

fn is_secret_override_key(key: &str) -> bool {
    if is_sensitive_key_name(key) {
        return true;
    }
    let norm = normalize_sensitive_key_name(key);
    norm == "token" || (norm.len() > "_token".len() && norm.ends_with("_token"))
}

fn scrub_nested_override_secrets(val: &Value) -> Value {
    match val {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let mapped = if is_secret_override_key(k) {
                        match v {
                            Value::Null => Value::Null,
                            Value::String(s) if s.is_empty() => Value::String(String::new()),
                            _ => Value::String(REDACTED.into()),
                        }
                    } else {
                        scrub_nested_override_secrets(v)
                    };
                    (k.clone(), mapped)
                })
                .collect(),
        ),
        Value::Array(arr) => Value::Array(arr.iter().map(scrub_nested_override_secrets).collect()),
        Value::String(s) => Value::String(redact_secrets(s)),
        other => other.clone(),
    }
}

/// Validates `[ui.shortcuts.plugins.*]` against plugin lifecycle, ownership, sacred/door rules,
/// same-layer user-vs-user collisions, and lower-layer plugin defaults (`OD-3(A)`).
pub fn validate_plugin_shortcut_overrides(
    input: &ShortcutOverrideValidationInput<'_>,
) -> ShortcutOverrideReport {
    let mut report = ShortcutOverrideReport::default();
    let mut plugin_names: Vec<&String> = input.plugin_tables.keys().collect();
    plugin_names.sort_by(|a, b| {
        let a_shell = input.ui_shell_plugin.is_some_and(|s| s == a.as_str());
        let b_shell = input.ui_shell_plugin.is_some_and(|s| s == b.as_str());
        (!a_shell, a.as_str()).cmp(&(!b_shell, b.as_str()))
    });

    let mut active_rows: Vec<UserRow> = Vec::new();
    let mut mutes: Vec<UserMute> = Vec::new();
    let mut explicit_cmds: BTreeSet<(String, String)> = BTreeSet::new();

    for plugin in plugin_names {
        let raw_tbl = &input.plugin_tables[plugin];
        if raw_tbl.is_null() {
            continue;
        }
        let Some(tbl) = raw_tbl.as_object() else {
            report.errors.push(ShortcutDiagnostic::new(
                ShortcutDiagnosticCode::InvalidSchema,
                shortcut_plugin_path(plugin),
                format!(
                    "E_INVALID_SCHEMA: [{}] must be a table/object",
                    shortcut_plugin_path(plugin)
                ),
            ));
            continue;
        };
        let inactive_reason = if input
            .installed_plugins
            .is_some_and(|inst| !inst.contains(plugin.as_str()))
        {
            Some(InactivePluginReason::NotInstalled)
        } else if input.disabled_plugins.contains(plugin.as_str()) {
            Some(InactivePluginReason::Disabled)
        } else {
            None
        };

        if let Some(reason) = inactive_reason {
            if !tbl.is_empty() {
                let path = shortcut_plugin_path(plugin);
                let overrides = match scrub_nested_override_secrets(&Value::Object(tbl.clone())) {
                    Value::Object(m) => m.into_iter().collect(),
                    _ => BTreeMap::new(),
                };
                report.inactive.push(InactivePluginShortcuts {
                    plugin: plugin.clone(),
                    path: path.clone(),
                    reason,
                    overrides,
                });
                let label = match reason {
                    InactivePluginReason::Disabled => "disabled",
                    InactivePluginReason::NotInstalled => "not installed",
                };
                let mut w = ShortcutDiagnostic::new(
                    ShortcutDiagnosticCode::PluginInactive,
                    path,
                    format!(
                        "W_PLUGIN_INACTIVE: shortcut overrides for plugin '{plugin}' ({label}) are preserved inertly"
                    ),
                );
                w.plugin = Some(plugin.clone());
                report.warnings.push(w);
            }
            if input.explicitly_written_plugins.contains(plugin.as_str()) {
                let mut discard_rows = Vec::new();
                let mut discard_mutes = Vec::new();
                parse_plugin_override_table(
                    plugin,
                    tbl,
                    input,
                    &mut discard_rows,
                    &mut discard_mutes,
                    &mut report.errors,
                );
            }
            continue;
        }

        for cmd in tbl.keys() {
            explicit_cmds.insert((plugin.clone(), cmd.clone()));
        }
        parse_plugin_override_table(
            plugin,
            tbl,
            input,
            &mut active_rows,
            &mut mutes,
            &mut report.errors,
        );
    }

    // Seed valid, non-superseded legacy bindings from enabled plugins only when at least one
    // active `[ui.shortcuts.plugins.*]` entry is present so pure-legacy callers stay untouched.
    let mut legacy_rows = Vec::new();
    if !active_rows.is_empty() {
        for (plugin, cmds) in input.legacy_overrides {
            if input.disabled_plugins.contains(plugin)
                || input
                    .installed_plugins
                    .is_some_and(|inst| !inst.contains(plugin))
            {
                continue;
            }
            for (cmd, (chord, path)) in cmds {
                if explicit_cmds.contains(&(plugin.clone(), cmd.clone())) {
                    continue;
                }
                if chord.is_empty() {
                    mutes.push(UserMute {
                        command: cmd.clone(),
                        platform: ShortcutPlatform::All,
                        args: None,
                        when: None,
                    });
                    continue;
                }
                let Ok(strokes) = parse_chord_strokes(chord) else {
                    continue;
                };
                let matching: Vec<&MvpPluginShortcutDecl> = input
                    .active_defaults
                    .get(plugin)
                    .into_iter()
                    .flatten()
                    .filter(|d| d.command == *cmd && d.active_in_preset(input.preset))
                    .collect();
                let base_when = shared_declared_when(&matching).unwrap_or_default();
                let Ok(when) =
                    apply_auto_safety_to_strokes(&strokes, &base_when).and_then(|s| parse_when(&s))
                else {
                    continue;
                };
                if KeyPlatform::ALL
                    .iter()
                    .any(|&p| is_sacred_stroke(&strokes[0], p, &when))
                {
                    continue;
                }
                legacy_rows.push(UserRow {
                    plugin: plugin.clone(),
                    command: cmd.clone(),
                    path: path.clone(),
                    chord: join_strokes(&strokes),
                    strokes,
                    when,
                    platform: ShortcutPlatform::All,
                    from_legacy: true,
                });
            }
        }
    }

    let mut default_rows = Vec::new();
    for (plugin, decls) in input.active_defaults {
        if input.disabled_plugins.contains(plugin) {
            continue;
        }
        for d in decls {
            if d.chord.is_empty() || !d.active_in_preset(input.preset) {
                continue;
            }
            if let (Ok(strokes), Ok(when)) =
                (parse_chord_strokes(&d.chord), parse_when(d.resolved_when()))
            {
                default_rows.push(DefaultRow {
                    plugin: plugin.clone(),
                    command: d.command.clone(),
                    chord: d.chord.clone(),
                    strokes,
                    when,
                    args: d.args.clone(),
                    platform: d.platform,
                });
            }
        }
    }

    let mut accepted: Vec<UserRow> = legacy_rows;
    let mut shadowed_seen: BTreeSet<(String, String, String, String)> = BTreeSet::new();
    for row in active_rows {
        let mut user_conflict = None;
        'uplat: for &p in row.platform.platforms() {
            let seq = expand_strokes(&row.strokes, p);
            for prev in &accepted {
                if !prev.platform.includes(p) {
                    continue;
                }
                let ps = expand_strokes(&prev.strokes, p);
                if !is_seq_prefix_overlap(&seq, &ps) || !sat_pair(&prev.when, true, &row.when, true)
                {
                    continue;
                }
                let code = if seq.len() == ps.len() {
                    ShortcutDiagnosticCode::DuplicateChord
                } else {
                    ShortcutDiagnosticCode::PrefixShadow
                };
                let origin = if prev.from_legacy {
                    format!(" (legacy {})", prev.path)
                } else {
                    String::new()
                };
                let mut d = ShortcutDiagnostic::new(
                    code,
                    row.path.clone(),
                    format!(
                        "{}: chord '{}' for '{}' conflicts with '{}' for '{}'{origin} on {}",
                        code.as_str(),
                        row.chord,
                        row.command,
                        prev.chord,
                        prev.command,
                        p.as_str(),
                    ),
                );
                d.plugin = Some(row.plugin.clone());
                d.command = Some(row.command.clone());
                d.chord = Some(row.chord.clone());
                d.existing_plugin = Some(prev.plugin.clone());
                d.existing_command = Some(prev.command.clone());
                d.existing_chord = Some(prev.chord.clone());
                d.platform = Some(p);
                user_conflict = Some(d);
                break 'uplat;
            }
        }
        if let Some(d) = user_conflict {
            report.errors.push(d);
            continue;
        }

        let mut prefix_err = None;
        let mut row_warnings = Vec::new();
        'dplat: for &p in row.platform.platforms() {
            let seq = expand_strokes(&row.strokes, p);
            for def in &default_rows {
                if !def.platform.includes(p) || is_default_muted(def, p, &mutes) {
                    continue;
                }
                let ds = expand_strokes(&def.strokes, p);
                if !is_seq_prefix_overlap(&seq, &ds) || !sat_pair(&def.when, true, &row.when, true)
                {
                    continue;
                }
                if seq.len() != ds.len() {
                    let mut d = ShortcutDiagnostic::new(
                        ShortcutDiagnosticCode::PrefixShadow,
                        row.path.clone(),
                        format!(
                            "E_PREFIX_SHADOW: chord '{}' for '{}' prefix-shadows default '{}' for '{}' (plugin '{}') on {}",
                            row.chord,
                            row.command,
                            def.chord,
                            def.command,
                            def.plugin,
                            p.as_str(),
                        ),
                    );
                    d.plugin = Some(row.plugin.clone());
                    d.command = Some(row.command.clone());
                    d.chord = Some(row.chord.clone());
                    d.existing_plugin = Some(def.plugin.clone());
                    d.existing_command = Some(def.command.clone());
                    d.existing_chord = Some(def.chord.clone());
                    d.platform = Some(p);
                    prefix_err = Some(d);
                    break 'dplat;
                } else if def.command != row.command
                    && shadowed_seen.insert((
                        row.command.clone(),
                        row.chord.clone(),
                        def.command.clone(),
                        def.chord.clone(),
                    ))
                {
                    let mut w = ShortcutDiagnostic::new(
                        ShortcutDiagnosticCode::UserShadowedDefault,
                        row.path.clone(),
                        format!(
                            "W_USER_SHADOWED_DEFAULT: chord '{}' for '{}' shadows default '{}' for '{}' (plugin '{}', still reachable via omnibox)",
                            row.chord, row.command, def.chord, def.command, def.plugin
                        ),
                    );
                    w.plugin = Some(row.plugin.clone());
                    w.command = Some(row.command.clone());
                    w.chord = Some(row.chord.clone());
                    w.existing_plugin = Some(def.plugin.clone());
                    w.existing_command = Some(def.command.clone());
                    w.existing_chord = Some(def.chord.clone());
                    w.platform = Some(p);
                    row_warnings.push(w);
                }
            }
        }
        if let Some(d) = prefix_err {
            report.errors.push(d);
            continue;
        }
        report.warnings.extend(row_warnings);
        accepted.push(row);
    }

    report.inactive.sort_by(|a, b| a.plugin.cmp(&b.plugin));
    report
}

fn parse_plugin_override_table(
    plugin: &str,
    tbl: &Map<String, Value>,
    input: &ShortcutOverrideValidationInput<'_>,
    rows: &mut Vec<UserRow>,
    mutes: &mut Vec<UserMute>,
    errors: &mut Vec<ShortcutDiagnostic>,
) {
    if !is_valid_plugin_ident(plugin) {
        errors.push(ShortcutDiagnostic::new(
            ShortcutDiagnosticCode::NamespaceViolation,
            shortcut_plugin_path(plugin),
            format!("E_NAMESPACE_VIOLATION: invalid plugin identifier '{plugin}'"),
        ));
        return;
    }
    let mut keys: Vec<&String> = tbl.keys().collect();
    keys.sort();
    for cmd in keys {
        if let Err((code, msg)) = validate_owned_command_id(plugin, cmd) {
            push_entry_err(errors, code, plugin, cmd, None, None, msg);
            continue;
        }
        match parse_shortcut_override(plugin, &tbl[cmd]) {
            Ok(ov) => collect_override_entries(plugin, cmd, ov, input, rows, mutes, errors),
            Err((code, msg)) => push_entry_err(errors, code, plugin, cmd, None, None, msg),
        }
    }
}

// ---------------------------------------------------------------------------
// Lossless legacy [ui.shortcuts] mapping & migration
// ---------------------------------------------------------------------------

fn resolve_known_plugin_name(prefix: &str, known_plugins: &BTreeSet<String>) -> String {
    if known_plugins.contains(prefix) {
        return prefix.to_string();
    }
    known_plugins
        .iter()
        .find(|p| p.replace('-', "_") == prefix)
        .cloned()
        .unwrap_or_else(|| prefix.to_string())
}

fn shell_owned_command(ui_shell_plugin: Option<&str>, suffix: &str) -> Option<(String, String)> {
    let shell = ui_shell_plugin.filter(|s| is_valid_plugin_ident(s))?;
    let prefix = plugin_block_prefix(shell);
    let mapped = format!("{prefix}.{suffix}");
    is_valid_command_id(&mapped).then(|| (shell.to_string(), mapped))
}

fn inferred_legacy_shell(known_plugins: &BTreeSet<String>) -> Option<&str> {
    known_plugins
        .get(LEGACY_K2_SHELL_NAMESPACE)
        .map(String::as_str)
}

/// Maps a legacy `[ui.shortcuts.bindings]` / `[ui.shortcuts.custom]` command ID to
/// `(owning_plugin, canonical_command_id)`, resolving legacy shell aliases only when the
/// historical shell plugin is present in `known_plugins`. Prefer [`map_legacy_command_for_shell`]
/// when the active `contract:ui_shell@1` provider is known from manifest discovery.
pub fn map_legacy_command(
    raw_cmd: &str,
    known_plugins: &BTreeSet<String>,
) -> Option<(String, String)> {
    map_legacy_command_for_shell(raw_cmd, known_plugins, inferred_legacy_shell(known_plugins))
}

/// Maps a legacy `[ui.shortcuts.bindings]` / `[ui.shortcuts.custom]` command ID to
/// `(owning_plugin, canonical_command_id)` using the active `contract:ui_shell@1` provider
/// (`None` when no UI-shell package is installed):
/// - `layout.switch_view` / `layout.switch_view_<N>` -> `("views", "views.switch_slot[_<N>]")`
/// - `omnibox.focus` -> `("<shell>", "<shell_prefix>.omnibox.input")` (when `ui_shell_plugin` is `Some`)
/// - `ui.open_settings` -> `("<shell>", "<shell_prefix>.view.settings")`
/// - `ui.report_issue` -> `("<shell>", "<shell_prefix>.feedback.open")`
/// - `key.show_help` -> `("<shell>", "<shell_prefix>.shortcuts.help")`
/// - other legacy shell prefixes (`omnibox`, `ui`, `focus`, `layout`, `key`, `theme`, `agent`,
///   `list`) -> `("<shell>", "<shell_prefix>.<cmd>")` (or `None` when no UI shell is installed)
/// - `<p>.*` -> `("<p>", "<p>.*")` (matching a known hyphenated plugin if `<p>` is snake_case).
pub fn map_legacy_command_for_shell(
    raw_cmd: &str,
    known_plugins: &BTreeSet<String>,
    ui_shell_plugin: Option<&str>,
) -> Option<(String, String)> {
    let cmd = raw_cmd.trim();
    if cmd == "layout.switch_view" {
        return Some((VIEWS_PLUGIN.into(), "views.switch_slot".into()));
    }
    if let Some(slot) = cmd.strip_prefix("layout.switch_view_") {
        if !slot.is_empty() && slot.bytes().all(|b| b.is_ascii_digit()) {
            let mapped = format!("views.switch_slot_{slot}");
            if is_valid_command_id(&mapped) {
                return Some((VIEWS_PLUGIN.into(), mapped));
            }
        }
    }
    match cmd {
        "omnibox.focus" => return shell_owned_command(ui_shell_plugin, "omnibox.input"),
        "ui.open_settings" => return shell_owned_command(ui_shell_plugin, "view.settings"),
        "ui.report_issue" => return shell_owned_command(ui_shell_plugin, "feedback.open"),
        "key.show_help" => return shell_owned_command(ui_shell_plugin, "shortcuts.help"),
        _ => {}
    }
    if !is_valid_command_id(cmd) {
        return None;
    }
    let prefix = cmd.split('.').next()?;
    if prefix == "omnibox" || LEGACY_SHELL_NAMESPACES.contains(&prefix) {
        return shell_owned_command(ui_shell_plugin, cmd);
    }
    let owner = resolve_known_plugin_name(prefix, known_plugins);
    Some((owner, cmd.to_string()))
}

/// Inverse of [`map_legacy_command`] for projecting canonical plugin-owned command IDs back to
/// pre-K2 `ui.shortcuts.bindings` callers. Prefer [`canonical_to_legacy_command_for_shell`] when
/// the active `contract:ui_shell@1` provider is known.
pub fn canonical_to_legacy_command(canonical_cmd: &str) -> String {
    canonical_to_legacy_command_for_shell(canonical_cmd, Some(LEGACY_K2_SHELL_NAMESPACE))
}

/// Inverse of [`map_legacy_command_for_shell`] for projecting canonical plugin-owned command IDs
/// back to pre-K2 `ui.shortcuts.bindings` under the active `contract:ui_shell@1` provider (`None`
/// when no UI-shell package is installed).
pub fn canonical_to_legacy_command_for_shell(
    canonical_cmd: &str,
    ui_shell_plugin: Option<&str>,
) -> String {
    if canonical_cmd == "views.switch_slot" {
        return "layout.switch_view".into();
    }
    if let Some(slot) = canonical_cmd.strip_prefix("views.switch_slot_") {
        if !slot.is_empty() && slot.bytes().all(|b| b.is_ascii_digit()) {
            return format!("layout.switch_view_{slot}");
        }
    }
    if let Some(shell) = ui_shell_plugin.filter(|s| is_valid_plugin_ident(s)) {
        let prefix = plugin_block_prefix(shell);
        if let Some(rest) = canonical_cmd
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_prefix('.'))
        {
            match rest {
                "omnibox.input" => return "omnibox.focus".into(),
                "shortcuts.help" => return "key.show_help".into(),
                r if LEGACY_PRESET_COMMANDS.contains(&r) => return r.to_string(),
                _ => {}
            }
        }
    }
    canonical_cmd.to_string()
}

/// Non-destructive in-memory projection of legacy `[ui.shortcuts]` entries into canonical
/// per-plugin `[ui.shortcuts.plugins.<plugin>]` overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyShortcutMigration {
    /// `plugin -> (canonical_command -> (canonical_chord_or_empty, source_path))`.
    pub plugins: BTreeMap<String, BTreeMap<String, (String, String)>>,
    pub warnings: Vec<ShortcutDiagnostic>,
    pub unmapped_custom: BTreeMap<String, String>,
    pub retired_keys: Vec<String>,
    pub source_paths_to_unset: Vec<String>,
}

fn normalize_legacy_chord(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(String::new());
    }
    canonicalize_chord(trimmed)
}

/// Projects legacy keys explicitly present in a raw user `[ui.shortcuts]` table (never mutating
/// disk), resolving legacy shell keys only when the historical shell plugin is in `known_plugins`.
/// Prefer [`migrate_legacy_shortcuts_for_shell`] when `contract:ui_shell@1` metadata is available.
pub fn migrate_legacy_shortcuts(
    raw_shortcuts: &Map<String, Value>,
    known_plugins: &BTreeSet<String>,
) -> LegacyShortcutMigration {
    migrate_legacy_shortcuts_for_shell(
        raw_shortcuts,
        known_plugins,
        inferred_legacy_shell(known_plugins),
    )
}

/// Projects legacy keys explicitly present in a raw user `[ui.shortcuts]` table (never mutating
/// disk) using the active `contract:ui_shell@1` provider (`None` when no UI shell is installed, in
/// which case legacy shell entries remain inert and untouched on disk). Precedence:
/// `bindings` > `custom` > legacy flat fields.
pub fn migrate_legacy_shortcuts_for_shell(
    raw_shortcuts: &Map<String, Value>,
    known_plugins: &BTreeSet<String>,
    ui_shell_plugin: Option<&str>,
) -> LegacyShortcutMigration {
    let mut out = LegacyShortcutMigration::default();
    let mut unset = BTreeSet::new();

    let flat_specs: &[(&str, &str, &str, bool)] = &[
        ("toggle_omni", "Mod+Shift+p", "omnibox.focus", false),
        ("focus_omni", "Mod+Shift+p", "omnibox.focus", false),
        ("toggle_feedback", "Mod+Shift+f", "feedback.open", false),
        ("open_feedback", "Mod+Shift+f", "feedback.open", false),
        ("open_settings", "Mod+Comma", "view.settings", false),
        ("refresh", "Mod+Shift+r", "refresh", true),
    ];
    for &(key, def_canon, target_suffix, skip_sacred) in flat_specs {
        let Some(raw_val) = raw_shortcuts.get(key).and_then(Value::as_str) else {
            continue;
        };
        let path = format!("ui.shortcuts.{key}");
        let Some((shell, target_cmd)) = shell_owned_command(ui_shell_plugin, target_suffix) else {
            out.warnings.push(ShortcutDiagnostic::new(
                ShortcutDiagnosticCode::LegacyKey,
                path,
                format!(
                    "W_LEGACY_KEY: legacy 'ui.shortcuts.{key}' is preserved inertly while no ui_shell plugin is installed"
                ),
            ));
            continue;
        };
        let target_path = shortcut_entry_path(&shell, &target_cmd);
        let mut w = ShortcutDiagnostic::new(
            ShortcutDiagnosticCode::LegacyKey,
            path.clone(),
            format!("W_LEGACY_KEY: legacy '{path}' maps to {target_path}"),
        );
        w.plugin = Some(shell.clone());
        w.command = Some(target_cmd.clone());
        out.warnings.push(w);

        let Some(canon) = normalize_legacy_chord(raw_val) else {
            continue;
        };
        if !matches!(key, "focus_omni" | "open_feedback") {
            unset.insert(path.clone());
        }
        if canon == def_canon {
            continue;
        }
        if skip_sacred
            && !canon.is_empty()
            && find_sacred_platform(&canon, "", &KeyPlatform::ALL)
                .ok()
                .flatten()
                .is_some()
        {
            continue;
        }
        out.plugins
            .entry(shell)
            .or_default()
            .insert(target_cmd, (canon, path));
    }

    for &key in LEGACY_RETIRED_KEYS {
        if raw_shortcuts.get(key).is_some_and(|v| !v.is_null()) {
            let path = format!("ui.shortcuts.{key}");
            unset.insert(path.clone());
            out.retired_keys.push(key.to_string());
            out.warnings.push(ShortcutDiagnostic::new(
                ShortcutDiagnosticCode::LegacyKey,
                path.clone(),
                format!("W_LEGACY_KEY: legacy '{path}' is retired and ignored by the UI shell"),
            ));
        }
    }

    for map_key in ["custom", "bindings"] {
        let Some(map) = raw_shortcuts.get(map_key).and_then(Value::as_object) else {
            continue;
        };
        for (raw_cmd, raw_val) in map {
            let Some(raw_chord) = raw_val.as_str() else {
                continue;
            };
            let path = join_setting_path(&[
                "ui".into(),
                "shortcuts".into(),
                map_key.into(),
                raw_cmd.clone(),
            ]);
            let Some((plugin, canon_cmd)) =
                map_legacy_command_for_shell(raw_cmd, known_plugins, ui_shell_plugin)
            else {
                if map_key == "custom" {
                    out.unmapped_custom
                        .insert(raw_cmd.clone(), raw_chord.to_string());
                }
                out.warnings.push(ShortcutDiagnostic::new(
                    ShortcutDiagnosticCode::LegacyKey,
                    path.clone(),
                    format!(
                        "W_LEGACY_KEY: legacy '{path}' has no canonical plugin command namespace"
                    ),
                ));
                continue;
            };
            let target_path = shortcut_entry_path(&plugin, &canon_cmd);
            let mut w = ShortcutDiagnostic::new(
                ShortcutDiagnosticCode::LegacyKey,
                path.clone(),
                format!("W_LEGACY_KEY: legacy '{path}' maps to {target_path}"),
            );
            w.plugin = Some(plugin.clone());
            w.command = Some(canon_cmd.clone());
            out.warnings.push(w);
            if let Some(canon) = normalize_legacy_chord(raw_chord) {
                unset.insert(path.clone());
                out.plugins
                    .entry(plugin)
                    .or_default()
                    .insert(canon_cmd, (canon, path));
            }
        }
    }

    out.source_paths_to_unset = unset.into_iter().collect();
    out
}
