//! Namespace ownership, bounded `args`, declarative `[[ui.shortcuts]]` manifest
//! parsing, deterministic cross-plugin collision resolution, and G8 checks.

use super::format_setting_segment;
use super::{
    apply_auto_safety_to_strokes, expand_strokes, is_bare_stroke, is_js_whitespace,
    is_sacred_stroke, is_seq_prefix_overlap, join_strokes, parse_chord_strokes, parse_when,
    sat_pair, KeyPlatform, KeymapPresetId, ShortcutDiagnostic, ShortcutDiagnosticCode,
    ShortcutDoor, ShortcutPlatform, Stroke, WhenAst, MAX_ARGS_BYTES, MAX_ARGS_DEPTH,
    MAX_COMMAND_ID_BYTES, MAX_COMMAND_SEG_LEN, MAX_DESCRIPTION_CHARS, MAX_SHORTCUTS_PER_PLUGIN,
    MAX_TITLE_CHARS,
};
use crate::arch_pages::PageGateFinding;
use crate::blocks::is_proto_segment;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

// ---------------------------------------------------------------------------
// Namespace ownership, args bounds & [[ui.shortcuts]] manifest schema
// ---------------------------------------------------------------------------

fn is_valid_command_seg(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= MAX_COMMAND_SEG_LEN
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        && !is_proto_segment(seg)
}

/// Validates canonical command ID syntax:
/// `^[a-z][a-z0-9_-]{0,62}(\.[a-z][a-z0-9_-]{0,62})+$`, `<= 128` bytes, zero proto segments.
pub fn is_valid_command_id(raw: &str) -> bool {
    if raw.len() > MAX_COMMAND_ID_BYTES {
        return false;
    }
    let mut count = 0usize;
    for seg in raw.split('.') {
        if !is_valid_command_seg(seg) {
            return false;
        }
        count += 1;
    }
    count >= 2
}

pub fn plugin_owns_prefix(plugin: &str, prefix: &str) -> bool {
    prefix == plugin || prefix == plugin.replace('-', "_")
}

/// Enforces strict uniform `<plugin>.` / `<plugin_snake>.` command ownership (no exceptions).
pub fn validate_owned_command_id(
    plugin: &str,
    raw: &str,
) -> Result<(), (ShortcutDiagnosticCode, String)> {
    if !is_valid_command_id(raw) {
        return Err((
            ShortcutDiagnosticCode::NamespaceViolation,
            format!(
                "command '{raw}' must match <plugin>.<action> (lowercase dotted segments, <= {MAX_COMMAND_ID_BYTES} bytes)"
            ),
        ));
    }
    let prefix = raw.split('.').next().unwrap_or("");
    if !plugin_owns_prefix(plugin, prefix) {
        let snake = plugin.replace('-', "_");
        let hint = if snake == plugin {
            format!("'{plugin}.'")
        } else {
            format!("'{plugin}.' or '{snake}.'")
        };
        return Err((
            ShortcutDiagnosticCode::NamespaceViolation,
            format!(
                "command '{raw}' is outside plugin '{plugin}' namespace (expected prefix {hint})"
            ),
        ));
    }
    Ok(())
}

/// Rejects any `plugin.<other>.*` context key inside `ast` (case-insensitive `plugin.` prefix).
pub fn validate_when_namespace(plugin: &str, ast: &WhenAst) -> Result<(), String> {
    let mut stack = vec![ast];
    while let Some(node) = stack.pop() {
        match node {
            WhenAst::Lit(_) => {}
            WhenAst::Not(x) => stack.push(x),
            WhenAst::And(a, b) | WhenAst::Or(a, b) => {
                stack.push(b);
                stack.push(a);
            }
            WhenAst::Key(k) | WhenAst::Eq(k, _) | WhenAst::Ne(k, _) | WhenAst::In(k, _) => {
                let mut parts = k.split('.');
                if let (Some(head), Some(owner)) = (parts.next(), parts.next()) {
                    if head.eq_ignore_ascii_case("plugin") && !plugin_owns_prefix(plugin, owner) {
                        return Err(format!(
                            "context key '{k}' is outside plugin '{plugin}' namespace (only core keys and 'plugin.{plugin}.*' are allowed)"
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn check_args_tree(val: &Value, depth: usize) -> Result<(), String> {
    match val {
        Value::Object(map) => {
            if depth > MAX_ARGS_DEPTH {
                return Err(format!(
                    "args exceeds maximum nesting depth of {MAX_ARGS_DEPTH}"
                ));
            }
            for (k, v) in map {
                if is_proto_segment(k) {
                    return Err(format!("args contains forbidden prototype key '{k}'"));
                }
                check_args_tree(v, depth + 1)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            if depth > MAX_ARGS_DEPTH {
                return Err(format!(
                    "args exceeds maximum nesting depth of {MAX_ARGS_DEPTH}"
                ));
            }
            for v in arr {
                check_args_tree(v, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn validate_shortcut_args(val: &Value) -> Result<Value, String> {
    if !val.is_object() {
        return Err("args must be a table/object".into());
    }
    check_args_tree(val, 1)?;
    let encoded = serde_json::to_vec(val).map_err(|e| format!("failed to encode args: {e}"))?;
    if encoded.len() > MAX_ARGS_BYTES {
        return Err(format!(
            "args serialized size ({} bytes) exceeds {MAX_ARGS_BYTES} bytes",
            encoded.len()
        ));
    }
    Ok(val.clone())
}

fn validate_single_line(raw: &str, max_chars: usize, field: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err(format!(
            "{field} must not contain control characters or newlines"
        ));
    }
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > max_chars {
        return Err(format!("{field} must be 1..={max_chars} characters"));
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawShortcutDecl {
    command: String,
    chord: String,
    #[serde(default)]
    when: Option<String>,
    #[serde(default)]
    args: Option<Value>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    platform: Option<ShortcutPlatform>,
    #[serde(default)]
    presets: Option<Vec<KeymapPresetId>>,
    #[serde(default)]
    door: Option<ShortcutDoor>,
}

/// Validated, canonicalized `[[ui.shortcuts]]` declaration projected onto `#imp-mvp-plugins`
/// and `GET /api/mvp/plugins` (camelCase on the wire).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MvpPluginShortcutDecl {
    pub command: String,
    /// Canonical DOM chord (`1..=4` strokes), or `""` for a default-unbound bindable command.
    pub chord: String,
    /// Declared `WhenExpr` (omitted when empty); used for scope inheritance on rebind and display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// Auto-safety-guarded `WhenExpr` when `OD-5(A)` narrowed `when` (omitted when equal to `when`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "ShortcutPlatform::is_all")]
    pub platform: ShortcutPlatform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presets: Option<Vec<KeymapPresetId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door: Option<ShortcutDoor>,
}

impl MvpPluginShortcutDecl {
    pub fn declared_when(&self) -> &str {
        self.when.as_deref().unwrap_or("")
    }

    pub fn resolved_when(&self) -> &str {
        self.effective_when
            .as_deref()
            .or(self.when.as_deref())
            .unwrap_or("")
    }

    pub fn active_presets(&self) -> &[KeymapPresetId] {
        self.presets.as_deref().unwrap_or(&KeymapPresetId::ALL)
    }

    pub fn active_in_preset(&self, preset: KeymapPresetId) -> bool {
        self.active_presets().contains(&preset)
    }
}

/// Extracts `(command_id -> strictest ShortcutDoor)` from a raw `[[ui.commands]]` JSON array.
pub fn extract_ui_command_doors(raw: Option<&Value>) -> BTreeMap<String, ShortcutDoor> {
    let mut out = BTreeMap::new();
    let Some(items) = raw.and_then(Value::as_array) else {
        return out;
    };
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let Some(door) = obj
            .get("door")
            .and_then(Value::as_str)
            .and_then(ShortcutDoor::parse)
        else {
            continue;
        };
        record_strictest_door(&mut out, id, door);
    }
    out
}

pub fn record_strictest_door(
    map: &mut BTreeMap<String, ShortcutDoor>,
    cmd: &str,
    door: ShortcutDoor,
) {
    map.entry(cmd.to_string())
        .and_modify(|cur| {
            if door > *cur {
                *cur = door;
            }
        })
        .or_insert(door);
}

fn parse_single_shortcut(
    plugin: &str,
    val: Value,
    command_doors: &BTreeMap<String, ShortcutDoor>,
) -> Result<MvpPluginShortcutDecl, (ShortcutDiagnosticCode, String)> {
    let raw: RawShortcutDecl = serde_json::from_value(val)
        .map_err(|e| (ShortcutDiagnosticCode::InvalidSchema, e.to_string()))?;
    validate_owned_command_id(plugin, &raw.command)?;

    let declared_when_str = raw
        .when
        .as_deref()
        .unwrap_or("")
        .trim_matches(is_js_whitespace);
    let when_ast =
        parse_when(declared_when_str).map_err(|e| (ShortcutDiagnosticCode::InvalidWhen, e))?;
    validate_when_namespace(plugin, &when_ast)
        .map_err(|e| (ShortcutDiagnosticCode::NamespaceViolation, e))?;

    let args = raw
        .args
        .as_ref()
        .map(validate_shortcut_args)
        .transpose()
        .map_err(|e| (ShortcutDiagnosticCode::InvalidSchema, e))?;
    let title = raw
        .title
        .as_deref()
        .map(|s| validate_single_line(s, MAX_TITLE_CHARS, "title"))
        .transpose()
        .map_err(|e| (ShortcutDiagnosticCode::InvalidSchema, e))?;
    let description = raw
        .description
        .as_deref()
        .map(|s| validate_single_line(s, MAX_DESCRIPTION_CHARS, "description"))
        .transpose()
        .map_err(|e| (ShortcutDiagnosticCode::InvalidSchema, e))?;
    let platform = raw.platform.unwrap_or_default();
    let presets = match raw.presets {
        None => None,
        Some(list) => {
            if list.is_empty() {
                return Err((
                    ShortcutDiagnosticCode::InvalidSchema,
                    "presets must not be empty when specified".into(),
                ));
            }
            let mut seen = BTreeSet::new();
            for p in &list {
                if !seen.insert(*p) {
                    return Err((
                        ShortcutDiagnosticCode::InvalidSchema,
                        format!("duplicate preset '{}' in presets", p.as_str()),
                    ));
                }
            }
            Some(list)
        }
    };
    let door = match (raw.door, command_doors.get(&raw.command).copied()) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };

    let (chord, effective_when) = if raw.chord.is_empty() {
        (String::new(), None)
    } else {
        let strokes = parse_chord_strokes(&raw.chord)
            .map_err(|e| (ShortcutDiagnosticCode::InvalidChord, e))?;
        let canon = join_strokes(&strokes);
        let eff = apply_auto_safety_to_strokes(&strokes, declared_when_str)
            .map_err(|e| (ShortcutDiagnosticCode::InvalidWhen, e))?;
        let eff_ast = parse_when(&eff).map_err(|e| (ShortcutDiagnosticCode::InvalidWhen, e))?;
        if let Some(&sp) = platform
            .platforms()
            .iter()
            .find(|&&p| is_sacred_stroke(&strokes[0], p, &eff_ast))
        {
            return Err((
                ShortcutDiagnosticCode::SacredShortcut,
                format!("chord '{canon}' is a sacred shortcut on {}", sp.as_str()),
            ));
        }
        if strokes.len() == 1 && is_bare_stroke(&strokes[0]) && door == Some(ShortcutDoor::OneWay) {
            return Err((
                ShortcutDiagnosticCode::BareOneWay,
                format!(
                    "bare chord '{canon}' cannot bind one-way command '{}'; add a modifier or second stroke",
                    raw.command
                ),
            ));
        }
        let eff_opt = (eff != declared_when_str).then_some(eff);
        (canon, eff_opt)
    };

    Ok(MvpPluginShortcutDecl {
        command: raw.command,
        chord,
        when: (!declared_when_str.is_empty()).then(|| declared_when_str.to_string()),
        effective_when,
        args,
        title,
        description,
        platform,
        presets,
        door,
    })
}

/// Strictly parses and validates `[[ui.shortcuts]]` for one plugin (including intra-plugin
/// duplicate/prefix-shadow checks).
pub fn parse_plugin_shortcuts_checked(
    plugin: &str,
    raw_shortcuts: Vec<Value>,
    command_doors: &BTreeMap<String, ShortcutDoor>,
) -> Result<Vec<MvpPluginShortcutDecl>, String> {
    if raw_shortcuts.len() > MAX_SHORTCUTS_PER_PLUGIN {
        return Err(format!(
            "plugin '{plugin}' declares {} [[ui.shortcuts]] entries (max {MAX_SHORTCUTS_PER_PLUGIN})",
            raw_shortcuts.len()
        ));
    }
    let mut decls = Vec::with_capacity(raw_shortcuts.len());
    for (idx, val) in raw_shortcuts.into_iter().enumerate() {
        let decl = parse_single_shortcut(plugin, val, command_doors)
            .map_err(|(code, msg)| format!("[[ui.shortcuts]][{idx}]: {}: {msg}", code.as_str()))?;
        decls.push(decl);
    }
    let mut sets = vec![PluginShortcutSet {
        plugin: plugin.to_string(),
        first_party: true,
        ui_shell: false,
        shortcuts: decls,
    }];
    let collisions = resolve_plugin_shortcut_sets(&mut sets);
    if let Some(first) = collisions.first() {
        return Err(first.message.clone());
    }
    Ok(sets.pop().map_or_else(Vec::new, |s| s.shortcuts))
}

/// Parses `[[ui.shortcuts]]` for runtime discovery, isolating malformed entries (or a non-array
/// `[ui.shortcuts]` value) to `[impromptu-ui] warning:` messages without degrading siblings.
pub fn parse_plugin_shortcuts_isolated(
    plugin: &str,
    source: &str,
    raw_shortcuts: Option<Value>,
    command_doors: &BTreeMap<String, ShortcutDoor>,
    warnings: &mut Vec<String>,
) -> Vec<MvpPluginShortcutDecl> {
    let Some(raw) = raw_shortcuts else {
        return Vec::new();
    };
    let Value::Array(items) = raw else {
        warnings.push(format!(
            "[impromptu-ui] warning: plugin '{plugin}' [[ui.shortcuts]] in {source} ignored: must be an array of tables"
        ));
        return Vec::new();
    };
    let total = items.len();
    if total > MAX_SHORTCUTS_PER_PLUGIN {
        warnings.push(format!(
            "[impromptu-ui] warning: plugin '{plugin}' declares {total} [[ui.shortcuts]] entries in {source}; ignoring entries past cap of {MAX_SHORTCUTS_PER_PLUGIN}"
        ));
    }
    let mut out = Vec::with_capacity(total.min(MAX_SHORTCUTS_PER_PLUGIN));
    for (idx, val) in items.into_iter().take(MAX_SHORTCUTS_PER_PLUGIN).enumerate() {
        match parse_single_shortcut(plugin, val, command_doors) {
            Ok(decl) => out.push(decl),
            Err((code, msg)) => warnings.push(format!(
                "[impromptu-ui] warning: plugin '{plugin}' invalid [[ui.shortcuts]][{idx}] in {source} ignored: {}: {msg}",
                code.as_str()
            )),
        }
    }
    out
}

/// One plugin's candidate `[[ui.shortcuts]]` list for deterministic collision resolution.
#[derive(Debug, Clone)]
pub struct PluginShortcutSet {
    pub plugin: String,
    pub first_party: bool,
    /// `true` when this first-party plugin declares `[contracts] ui_shell = 1`.
    pub ui_shell: bool,
    pub shortcuts: Vec<MvpPluginShortcutDecl>,
}

/// Deterministic sort key: 1P `contract:ui_shell@1` shell > first-party > ascending lexical name.
pub fn plugin_precedence_key(plugin: &str, first_party: bool, ui_shell: bool) -> (bool, bool, &str) {
    (!(first_party && ui_shell), !first_party, plugin)
}

fn shares_preset(a: &MvpPluginShortcutDecl, b: &[KeymapPresetId]) -> bool {
    a.active_presets().iter().any(|p| b.contains(p))
}

/// Resolves intra- and cross-plugin `[[ui.shortcuts]]` default collisions in place using
/// deterministic precedence (1P `ui_shell` > 1P > lexical plugin name > declaration order).
/// Default-unbound (`chord == ""`) entries never collide and are always retained.
pub fn resolve_plugin_shortcut_sets(sets: &mut [PluginShortcutSet]) -> Vec<ShortcutDiagnostic> {
    struct Claimed {
        plugin: String,
        command: String,
        chord: String,
        strokes: Vec<Stroke>,
        when: WhenAst,
        platform: ShortcutPlatform,
        presets: Vec<KeymapPresetId>,
    }
    let mut order: Vec<usize> = (0..sets.len()).collect();
    order.sort_by(|&a, &b| {
        plugin_precedence_key(&sets[a].plugin, sets[a].first_party, sets[a].ui_shell).cmp(
            &plugin_precedence_key(&sets[b].plugin, sets[b].first_party, sets[b].ui_shell),
        )
    });

    let mut claimed: Vec<Claimed> = Vec::new();
    let mut diags = Vec::new();
    for idx in order {
        let plugin = sets[idx].plugin.clone();
        let mut kept = Vec::with_capacity(sets[idx].shortcuts.len());
        for decl in sets[idx].shortcuts.drain(..) {
            if decl.chord.is_empty() {
                kept.push(decl);
                continue;
            }
            let (Ok(strokes), Ok(when)) = (
                parse_chord_strokes(&decl.chord),
                parse_when(decl.resolved_when()),
            ) else {
                continue;
            };
            let mut hit: Option<(ShortcutDiagnosticCode, KeyPlatform, usize)> = None;
            'plat: for &p in decl.platform.platforms() {
                let seq = expand_strokes(&strokes, p);
                for (ci, prev) in claimed.iter().enumerate() {
                    if !prev.platform.includes(p) || !shares_preset(&decl, &prev.presets) {
                        continue;
                    }
                    let ps = expand_strokes(&prev.strokes, p);
                    if !is_seq_prefix_overlap(&seq, &ps) || !sat_pair(&prev.when, true, &when, true)
                    {
                        continue;
                    }
                    let kind = if seq.len() == ps.len() {
                        ShortcutDiagnosticCode::DuplicateChord
                    } else {
                        ShortcutDiagnosticCode::PrefixShadow
                    };
                    hit = Some((kind, p, ci));
                    break 'plat;
                }
            }
            if let Some((kind, plat, ci)) = hit {
                let winner = &claimed[ci];
                let code = if winner.plugin == plugin {
                    kind
                } else {
                    ShortcutDiagnosticCode::PluginCollision
                };
                let mut d = ShortcutDiagnostic::new(
                    code,
                    format!("ui.shortcuts.plugins.{}", format_setting_segment(&plugin)),
                    format!(
                        "{} ({}): plugin '{plugin}' [[ui.shortcuts]] chord '{}' for '{}' conflicts with '{}' for '{}' (owned by '{}') on {}",
                        code.as_str(),
                        kind.as_str(),
                        decl.chord,
                        decl.command,
                        winner.chord,
                        winner.command,
                        winner.plugin,
                        plat.as_str(),
                    ),
                );
                d.plugin = Some(plugin.clone());
                d.command = Some(decl.command);
                d.chord = Some(decl.chord);
                d.existing_plugin = Some(winner.plugin.clone());
                d.existing_command = Some(winner.command.clone());
                d.existing_chord = Some(winner.chord.clone());
                d.platform = Some(plat);
                diags.push(d);
            } else {
                claimed.push(Claimed {
                    plugin: plugin.clone(),
                    command: decl.command.clone(),
                    chord: decl.chord.clone(),
                    strokes,
                    when,
                    platform: decl.platform,
                    presets: decl.active_presets().to_vec(),
                });
                kept.push(decl);
            }
        }
        sets[idx].shortcuts = kept;
    }
    diags
}

/// One plugin's `[ui]` manifest entry for CI gate G8 shortcut validation.
#[derive(Debug, Clone, Copy)]
pub struct ShortcutManifestCheckEntry<'a> {
    pub plugin: &'a str,
    pub manifest_path: &'a str,
    pub first_party: bool,
    pub ui_shell: bool,
    pub ui_table: &'a toml::map::Map<String, toml::Value>,
}

/// Validates every plugin's `[[ui.shortcuts]]` table for CI gate G8, returning all schema,
/// ownership, sacred, bare-one-way, cap, and intra-/cross-plugin collision findings.
///
/// Trust-ring `when`-entailment is enforced at runtime discovery (mirroring `mode = "module"`
/// pages and `imp.module@1` blocks) because `distribution = "external-only"` plugins such as
/// `views` may be compiled into a host's `embedded_plugin_assets` as `Ring1a`.
pub fn check_ui_shortcut_manifests(
    entries: &[ShortcutManifestCheckEntry<'_>],
) -> Vec<PageGateFinding> {
    const DETAIL: &str = "Fix [[ui.shortcuts]] declaration to satisfy specs/keyboard-shortcuts.md.";
    let mut findings = Vec::new();
    let mut sets = Vec::new();
    let mut paths: HashMap<String, String> = HashMap::new();

    for &ShortcutManifestCheckEntry {
        plugin,
        manifest_path: mpath,
        first_party,
        ui_shell,
        ui_table: ui_tbl,
    } in entries
    {
        let Some(raw_val) = ui_tbl.get("shortcuts") else {
            continue;
        };
        let Some(items) = raw_val.as_array() else {
            findings.push(PageGateFinding {
                path: mpath.to_string(),
                line: None,
                subject: "ui_shortcuts:not_array".to_string(),
                summary: format!("{mpath}: [[ui.shortcuts]] must be an array of tables"),
                detail: DETAIL,
            });
            continue;
        };
        if items.len() > MAX_SHORTCUTS_PER_PLUGIN {
            findings.push(PageGateFinding {
                path: mpath.to_string(),
                line: None,
                subject: "ui_shortcuts:cap_exceeded".to_string(),
                summary: format!(
                    "{mpath}: plugin '{plugin}' declares {} [[ui.shortcuts]] entries (max {MAX_SHORTCUTS_PER_PLUGIN})",
                    items.len()
                ),
                detail: DETAIL,
            });
        }
        let cmd_json = ui_tbl
            .get("commands")
            .and_then(|v| serde_json::to_value(v).ok());
        let doors = extract_ui_command_doors(cmd_json.as_ref());
        let mut valid = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            if !item.is_table() {
                findings.push(PageGateFinding {
                    path: mpath.to_string(),
                    line: None,
                    subject: format!("ui_shortcut:{idx}:not_table"),
                    summary: format!("{mpath}: [[ui.shortcuts]][{idx}] must be a TOML table"),
                    detail: DETAIL,
                });
                continue;
            }
            let json_val = match serde_json::to_value(item) {
                Ok(v) => v,
                Err(e) => {
                    findings.push(PageGateFinding {
                        path: mpath.to_string(),
                        line: None,
                        subject: format!("ui_shortcut:{idx}:encode"),
                        summary: format!("{mpath}: [[ui.shortcuts]][{idx}]: {e}"),
                        detail: DETAIL,
                    });
                    continue;
                }
            };
            match parse_single_shortcut(plugin, json_val, &doors) {
                Ok(decl) => valid.push(decl),
                Err((code, msg)) => findings.push(PageGateFinding {
                    path: mpath.to_string(),
                    line: None,
                    subject: format!("ui_shortcut:{idx}:{}", code.as_str()),
                    summary: format!("{mpath}: [[ui.shortcuts]][{idx}]: {}: {msg}", code.as_str()),
                    detail: DETAIL,
                }),
            }
        }
        paths
            .entry(plugin.to_string())
            .or_insert_with(|| mpath.to_string());
        sets.push(PluginShortcutSet {
            plugin: plugin.to_string(),
            first_party,
            ui_shell: first_party && ui_shell,
            shortcuts: valid,
        });
    }

    for diag in resolve_plugin_shortcut_sets(&mut sets) {
        let plugin = diag.plugin.as_deref().unwrap_or("");
        let mpath = paths.get(plugin).cloned().unwrap_or_default();
        let cmd = diag.command.as_deref().unwrap_or("shortcut");
        findings.push(PageGateFinding {
            path: mpath.clone(),
            line: None,
            subject: format!("ui_shortcut_collision:{}:{cmd}", diag.code.as_str()),
            summary: format!("{mpath}: {}", diag.message),
            detail: DETAIL,
        });
    }
    findings
}
