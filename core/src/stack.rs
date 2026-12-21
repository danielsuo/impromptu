//! Labeled bottom-to-top `[[stack]]` overlay resolution, asset discovery,
//! pinned policy protection, and content-addressed Node >= 22 TypeScript stripping.

use super::config::{
    load_config_json, parse_toml_str, resolve_path_with_roots, try_load_config, write_file_atomic,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

pub const STACK_ENV_VAR: &str = "IMPROMPTU_STACK";
pub const NODE_BIN_ENV_VAR: &str = "IMPROMPTU_NODE";
const MAX_STACK_LABEL_LEN: usize = 64;
const MAX_DIR_DEPTH: usize = 3;
const TS_CACHE_FORMAT_TAG: &[u8] = b"imp-ts-strip-v1\n";
const PANE_MANIFEST_NAMES: &[&str] = &["pane.json", "pane.jsonc", "pane.toml", "widget.json"];

/// A single labeled directory layer in `[[stack]]` (ordered bottom -> top).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackEntry {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    #[serde(default)]
    pub embedded: bool,
}

impl StackEntry {
    pub fn on_disk(label: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            label: label.into(),
            path: Some(path.into()),
            base_rev: None,
            embedded: false,
        }
    }

    pub fn embedded(label: impl Into<String>, base_rev: Option<String>) -> Self {
        Self {
            label: label.into(),
            path: None,
            base_rev,
            embedded: true,
        }
    }
}

/// Optional embedded fallback manifest shipped with standalone binaries.
#[derive(Debug, Clone)]
pub struct EmbeddedBaseManifest {
    pub name: String,
    pub manifest_toml: &'static str,
    pub base_rev: Option<String>,
}

/// Provenance recorded for every resolved plugin unit across the stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackProvenance {
    pub winning_label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shadowed_labels: Vec<String>,
    #[serde(default)]
    pub cmd_overridden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
}

/// Unit classification (explicit `plugin.toml` vs auto-inferred declarative folder).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferredPluginKind {
    Manifest,
    Skill,
    Theme,
    Layout,
}

/// A `kind = "policy"` group pinned from a lower stack layer so capability shadowing cannot erase it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinnedPolicyGroup {
    pub plugin: String,
    pub group: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub raw_group: Value,
}

/// Final resolved plugin unit after walking all active `[[stack]]` layers bottom -> top.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedPluginUnit {
    pub name: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_path: Option<PathBuf>,
    pub kind: InferredPluginKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<Vec<String>>,
    pub enabled: bool,
    pub provenance: StackProvenance,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_policies: Vec<PinnedPolicyGroup>,
    #[serde(default)]
    pub embedded_fallback: bool,
}

/// Non-fatal diagnostic captured while walking stack layers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackDiagnostic {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub message: String,
}

/// Result of resolving an ordered list of labeled `[[stack]]` layers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedStack {
    pub entries: Vec<StackEntry>,
    pub config: Value,
    pub plugins: BTreeMap<String, ResolvedPluginUnit>,
    pub pinned_policies: Vec<PinnedPolicyGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<StackDiagnostic>,
}

/// Validates that a stack label is a non-empty ASCII slug (`[a-z0-9][a-z0-9_-]*`).
pub fn validate_stack_label(label: &str) -> Result<(), String> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err("stack entry label must not be empty".into());
    }
    if trimmed.len() > MAX_STACK_LABEL_LEN {
        return Err(format!(
            "stack entry label '{trimmed}' exceeds {MAX_STACK_LABEL_LEN} characters"
        ));
    }
    let mut chars = trimmed.chars();
    let first = chars.next().expect("non-empty checked above");
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(format!(
            "stack entry label '{trimmed}' must start with a lowercase ASCII letter or digit"
        ));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err(format!(
            "stack entry label '{trimmed}' must contain only lowercase ASCII letters, digits, '-' or '_'"
        ));
    }
    Ok(())
}

/// Validates uniqueness and label syntax across a slice of stack entries.
pub fn validate_stack_entries(entries: &[StackEntry]) -> Result<(), String> {
    if entries.is_empty() {
        return Err("stack must contain at least one [[stack]] entry".into());
    }
    let mut seen = BTreeSet::new();
    for entry in entries {
        validate_stack_label(&entry.label)?;
        if !seen.insert(entry.label.as_str()) {
            return Err(format!("duplicate [[stack]] label '{}'", entry.label));
        }
    }
    Ok(())
}

/// Parses top-level `[[stack]]` entries from a decoded TOML/JSON config value.
/// Nested layers' `stack` keys are ignored by callers using [`resolve_stack`].
pub fn parse_stack_entries(val: &Value, cfg_dir: Option<&Path>) -> Result<Vec<StackEntry>, String> {
    let Some(raw_stack) = val.get("stack") else {
        return Ok(Vec::new());
    };
    let arr = raw_stack
        .as_array()
        .ok_or_else(|| "config key 'stack' must be an array of [[stack]] tables".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("stack[{idx}] must be a table with 'label' and optional 'path'"))?;
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| format!("stack[{idx}] missing string 'label'"))?
            .to_string();
        validate_stack_label(&label)?;
        let base_rev = obj
            .get("base_rev")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let embedded = obj.get("embedded").and_then(Value::as_bool).unwrap_or(false);
        let path = match obj.get("path") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => {
                let resolved = resolve_path_with_roots(raw, &[])
                    .ok_or_else(|| format!("stack[{idx}] ('{label}') has invalid path '{raw}'"))?;
                let full = if resolved.is_relative() {
                    match cfg_dir {
                        Some(base) => base.join(resolved),
                        None => resolved,
                    }
                } else {
                    resolved
                };
                Some(full)
            }
            Some(_) => {
                return Err(format!("stack[{idx}] ('{label}') field 'path' must be a string"));
            }
        };
        let is_embedded = embedded || path.is_none();
        out.push(StackEntry {
            label,
            path,
            base_rev,
            embedded: is_embedded,
        });
    }
    if !out.is_empty() {
        validate_stack_entries(&out)?;
    }
    Ok(out)
}

fn looks_like_path_token(tok: &str) -> bool {
    tok.starts_with('/') || tok.starts_with('~') || tok.starts_with('.') || tok.contains('/')
}

fn derive_path_label(path: &Path, fallback_idx: usize) -> String {
    let raw = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut slug = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_' {
            slug.push(ch);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches(|c| c == '-' || c == '_').to_string();
    if slug.is_empty() || !slug.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit()) {
        format!("layer-{fallback_idx}")
    } else if slug.len() > MAX_STACK_LABEL_LEN {
        slug[..MAX_STACK_LABEL_LEN].to_string()
    } else {
        slug
    }
}

/// Filters `entries` by a comma-separated label selector while preserving bottom -> top stack order.
/// Rejects unknown labels with a clear error listing all configured labels.
pub fn filter_stack_by_labels(
    entries: &[StackEntry],
    selector: &str,
) -> Result<Vec<StackEntry>, String> {
    let requested: Vec<&str> = selector
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if requested.is_empty() {
        return Ok(entries.to_vec());
    }
    let known: BTreeSet<&str> = entries.iter().map(|e| e.label.as_str()).collect();
    for label in &requested {
        if !known.contains(label) {
            let avail: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
            return Err(format!(
                "unknown stack label '{label}' (configured labels: {})",
                avail.join(", ")
            ));
        }
    }
    let wanted: BTreeSet<&str> = requested.into_iter().collect();
    Ok(entries
        .iter()
        .filter(|e| wanted.contains(e.label.as_str()))
        .cloned()
        .collect())
}

/// Resolves bootstrap stack entries using strict precedence:
/// `cli_selector` > `env_selector` (`IMPROMPTU_STACK`) > `[[stack]]` in `bootstrap_cfg` > `defaults`.
pub fn resolve_bootstrap_stack(
    cli_selector: Option<&str>,
    env_selector: Option<&str>,
    bootstrap_cfg: Option<&Path>,
    defaults: &[StackEntry],
) -> Result<Vec<StackEntry>, String> {
    let base_entries = match bootstrap_cfg.filter(|p| p.is_file()) {
        Some(cfg_path) => {
            let val = load_config_json(cfg_path)?;
            let parsed = parse_stack_entries(&val, cfg_path.parent())?;
            if parsed.is_empty() {
                defaults.to_vec()
            } else {
                parsed
            }
        }
        None => defaults.to_vec(),
    };
    let selector = cli_selector
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| env_selector.map(str::trim).filter(|s| !s.is_empty()));
    let Some(raw) = selector else {
        validate_stack_entries(&base_entries)?;
        return Ok(base_entries);
    };
    let tokens: Vec<&str> = raw.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    if tokens.iter().any(|t| looks_like_path_token(t)) {
        let mut out = Vec::with_capacity(tokens.len());
        let mut used = BTreeSet::new();
        for (idx, tok) in tokens.iter().enumerate() {
            let resolved = resolve_path_with_roots(tok, &[])
                .ok_or_else(|| format!("invalid stack path '{tok}'"))?;
            let mut label = derive_path_label(&resolved, idx);
            if used.contains(&label) {
                label = format!("{label}-{idx}");
            }
            used.insert(label.clone());
            out.push(StackEntry::on_disk(label, resolved));
        }
        validate_stack_entries(&out)?;
        return Ok(out);
    }
    filter_stack_by_labels(&base_entries, raw)
}

/// Recursively merges dotted leaf keys (`overlay` over `base`). Tables merge recursively;
/// scalars and arrays overwrite.
pub fn merge_config_leaf_keys(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(ov_map)) => {
            for (k, v) in ov_map {
                if let Some(existing) = base_map.get_mut(k) {
                    merge_config_leaf_keys(existing, v);
                } else {
                    base_map.insert(k.clone(), v.clone());
                }
            }
        }
        (dst, src) => {
            *dst = src.clone();
        }
    }
}

/// Validates that a plugin directory basename matches `manifest.name`.
pub fn validate_plugin_dir_name(dir_name: &str, manifest_name: &str, manifest_path: &Path) -> Result<(), String> {
    if dir_name.trim().is_empty()
        || dir_name.contains('/')
        || dir_name.contains('\\')
        || dir_name == "."
        || dir_name == ".."
    {
        return Err(format!(
            "invalid plugin directory name '{dir_name}' for {}",
            manifest_path.display()
        ));
    }
    if dir_name != manifest_name {
        return Err(format!(
            "plugin directory '{dir_name}' does not match manifest name '{manifest_name}' in {}",
            manifest_path.display()
        ));
    }
    Ok(())
}

fn parse_cmd_array(val: &Value) -> Option<Vec<String>> {
    let arr = val.get("cmd")?.as_array()?;
    let cmd: Vec<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    (!cmd.is_empty()).then_some(cmd)
}

fn extract_policy_groups(
    plugin: &str,
    label: &str,
    path: Option<&Path>,
    manifest: &Value,
) -> Vec<PinnedPolicyGroup> {
    let mut out = Vec::new();
    let Some(groups) = manifest.get("groups").and_then(Value::as_array) else {
        return out;
    };
    for g in groups {
        let kind = g.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind != "policy" {
            continue;
        }
        let Some(name) = g.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        out.push(PinnedPolicyGroup {
            plugin: plugin.to_string(),
            group: name.to_string(),
            label: label.to_string(),
            path: path.map(Path::to_path_buf),
            raw_group: g.clone(),
        });
    }
    out
}

fn infer_declarative_kind(plugin_dir: &Path) -> Option<InferredPluginKind> {
    if plugin_dir.join("SKILL.md").is_file() {
        return Some(InferredPluginKind::Skill);
    }
    if plugin_dir.join("ui/theme.css").is_file() || has_file_with_ext(&plugin_dir.join("themes"), &["css"]) {
        return Some(InferredPluginKind::Theme);
    }
    if has_file_with_ext(&plugin_dir.join("ui/layouts"), &["json", "jsonc"])
        || has_file_with_ext(&plugin_dir.join("layouts"), &["json", "jsonc"])
    {
        return Some(InferredPluginKind::Layout);
    }
    None
}

fn has_file_with_ext(dir: &Path, exts: &[&str]) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    rd.flatten()
        .map(|e| e.path())
        .any(|p| p.is_file() && has_ext_ci(&p, exts))
}

fn plugin_enabled_in_config(config: &Value, name: &str) -> bool {
    if let Some(disabled) = config
        .get("plugins")
        .and_then(|p| p.get("disabled"))
        .and_then(Value::as_array)
    {
        if disabled.iter().any(|v| v.as_str() == Some(name)) {
            return false;
        }
    }
    if let Some(en) = config
        .get("plugins")
        .and_then(|p| p.get(name))
        .and_then(|p| p.get("enabled"))
        .and_then(Value::as_bool)
    {
        return en;
    }
    if let Some(en) = config
        .get(name)
        .and_then(|p| p.get("enabled"))
        .and_then(Value::as_bool)
    {
        return en;
    }
    true
}

fn insert_resolved_unit(
    plugins: &mut BTreeMap<String, ResolvedPluginUnit>,
    pinned_by_plugin: &mut BTreeMap<String, Vec<PinnedPolicyGroup>>,
    new_unit: ResolvedPluginUnit,
    new_policies: Vec<PinnedPolicyGroup>,
) {
    let name = new_unit.name.clone();
    let prev = plugins.remove(&name);
    let mut unit = new_unit;
    if let Some(prev) = prev {
        let mut shadowed = prev.provenance.shadowed_labels;
        if !shadowed.contains(&prev.provenance.winning_label) {
            shadowed.push(prev.provenance.winning_label);
        }
        unit.provenance.shadowed_labels = shadowed;
        unit.provenance.cmd_overridden = match (&unit.cmd, &prev.cmd) {
            (Some(new_cmd), Some(prev_cmd)) => new_cmd != prev_cmd,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if unit.provenance.base_rev.is_none() {
            unit.provenance.base_rev = prev.provenance.base_rev;
        }
    }
    // Lower-layer pinned `kind = "policy"` groups survive whole-unit capability shadowing.
    let mut pinned = pinned_by_plugin.entry(name.clone()).or_default().clone();
    let mut seen_groups: BTreeSet<String> = pinned.iter().map(|g| g.group.clone()).collect();
    for g in new_policies {
        if seen_groups.insert(g.group.clone()) {
            pinned.push(g);
        }
    }
    if !pinned.is_empty() {
        pinned_by_plugin.insert(name.clone(), pinned.clone());
        unit.pinned_policies = pinned;
    }
    plugins.insert(name, unit);
}

/// Resolves an ordered bottom -> top `[[stack]]` into merged config, plugin units with shadow
/// provenance, and pinned `kind = "policy"` groups that survive capability shadowing.
pub fn resolve_stack(
    entries: &[StackEntry],
    embedded_base: &[EmbeddedBaseManifest],
) -> Result<ResolvedStack, String> {
    validate_stack_entries(entries)?;
    let mut merged_cfg = Value::Object(Map::new());
    let mut plugins: BTreeMap<String, ResolvedPluginUnit> = BTreeMap::new();
    let mut pinned_by_plugin: BTreeMap<String, Vec<PinnedPolicyGroup>> = BTreeMap::new();
    let mut diagnostics: Vec<StackDiagnostic> = Vec::new();
    let mut hydrated_embedded = false;

    for entry in entries {
        let use_embedded = entry.embedded || entry.path.is_none();
        if use_embedded && !hydrated_embedded {
            hydrated_embedded = true;
            for emb in embedded_base {
                let manifest: Value = parse_toml_str(emb.manifest_toml)?;
                let cmd = parse_cmd_array(&manifest);
                let policies = extract_policy_groups(&emb.name, &entry.label, None, &manifest);
                let unit = ResolvedPluginUnit {
                    name: emb.name.clone(),
                    label: entry.label.clone(),
                    path: None,
                    manifest_path: None,
                    kind: InferredPluginKind::Manifest,
                    cmd,
                    enabled: true,
                    provenance: StackProvenance {
                        winning_label: entry.label.clone(),
                        shadowed_labels: Vec::new(),
                        cmd_overridden: false,
                        base_rev: entry.base_rev.clone().or_else(|| emb.base_rev.clone()),
                    },
                    pinned_policies: Vec::new(),
                    embedded_fallback: true,
                };
                insert_resolved_unit(&mut plugins, &mut pinned_by_plugin, unit, policies);
            }
        }
        let Some(ref root) = entry.path else {
            continue;
        };
        if !root.is_dir() {
            diagnostics.push(StackDiagnostic {
                code: "stack_path_missing".into(),
                label: Some(entry.label.clone()),
                path: Some(root.clone()),
                message: format!(
                    "stack layer '{}' directory '{}' does not exist",
                    entry.label,
                    root.display()
                ),
            });
            continue;
        }
        let cfg_path = root.join("config.toml");
        if cfg_path.is_file() {
            let mut layer_cfg = load_config_json(&cfg_path)?;
            if let Some(obj) = layer_cfg.as_object_mut() {
                if obj.remove("stack").is_some() {
                    diagnostics.push(StackDiagnostic {
                        code: "nested_stack_ignored".into(),
                        label: Some(entry.label.clone()),
                        path: Some(cfg_path),
                        message: format!(
                            "ignoring nested 'stack' key inside layer '{}'",
                            entry.label
                        ),
                    });
                }
            }
            merge_config_leaf_keys(&mut merged_cfg, &layer_cfg);
        }
        let plugins_dir = root.join("plugins");
        if !plugins_dir.is_dir() {
            continue;
        }
        let rd = std::fs::read_dir(&plugins_dir)
            .map_err(|e| format!("failed to read '{}': {e}", plugins_dir.display()))?;
        let mut child_dirs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        child_dirs.sort();
        for pdir in child_dirs {
            let Some(dir_name) = pdir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let manifest_path = pdir.join("plugin.toml");
            if manifest_path.is_file() {
                let raw = std::fs::read_to_string(&manifest_path)
                    .map_err(|e| format!("failed to read '{}': {e}", manifest_path.display()))?;
                let manifest: Value = parse_toml_str(&raw)?;
                let name = manifest
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!("manifest '{}' missing string 'name'", manifest_path.display())
                    })?;
                validate_plugin_dir_name(dir_name, name, &manifest_path)?;
                let cmd = parse_cmd_array(&manifest);
                let policies = extract_policy_groups(name, &entry.label, Some(&pdir), &manifest);
                let unit = ResolvedPluginUnit {
                    name: name.to_string(),
                    label: entry.label.clone(),
                    path: Some(pdir),
                    manifest_path: Some(manifest_path),
                    kind: InferredPluginKind::Manifest,
                    cmd,
                    enabled: true,
                    provenance: StackProvenance {
                        winning_label: entry.label.clone(),
                        shadowed_labels: Vec::new(),
                        cmd_overridden: false,
                        base_rev: entry.base_rev.clone(),
                    },
                    pinned_policies: Vec::new(),
                    embedded_fallback: false,
                };
                insert_resolved_unit(&mut plugins, &mut pinned_by_plugin, unit, policies);
            } else if let Some(kind) = infer_declarative_kind(&pdir) {
                let unit = ResolvedPluginUnit {
                    name: dir_name.to_string(),
                    label: entry.label.clone(),
                    path: Some(pdir),
                    manifest_path: None,
                    kind,
                    cmd: None,
                    enabled: true,
                    provenance: StackProvenance {
                        winning_label: entry.label.clone(),
                        shadowed_labels: Vec::new(),
                        cmd_overridden: false,
                        base_rev: entry.base_rev.clone(),
                    },
                    pinned_policies: Vec::new(),
                    embedded_fallback: false,
                };
                insert_resolved_unit(&mut plugins, &mut pinned_by_plugin, unit, Vec::new());
            }
        }
    }

    for (name, unit) in &mut plugins {
        unit.enabled = plugin_enabled_in_config(&merged_cfg, name);
    }
    let pinned_policies: Vec<PinnedPolicyGroup> =
        pinned_by_plugin.into_values().flatten().collect();

    Ok(ResolvedStack {
        entries: entries.to_vec(),
        config: merged_cfg,
        plugins,
        pinned_policies,
        diagnostics,
    })
}

/// Returns true if `group_name` is a pinned `kind = "policy"` group in `resolved`.
pub fn is_pinned_policy_group(resolved: &ResolvedStack, group_name: &str) -> bool {
    resolved.pinned_policies.iter().any(|p| p.group == group_name)
}

/// Mutation request checked by [`enforce_stack_mutation_policy`].
#[derive(Debug, Clone, Default)]
pub struct PolicyMutationRequest<'a> {
    pub privileged_operator: bool,
    pub modifies_stack: bool,
    pub disabled_groups: &'a [String],
    pub modified_config_keys: &'a [String],
    pub spawned_cmd_plugins: &'a [(String, bool)],
}

/// Refuses unprivileged mutations of `[[stack]]`, pinned `kind = "policy"` groups/keys, or
/// newly agent-authored executable `cmd` plugins.
pub fn enforce_stack_mutation_policy(
    resolved: &ResolvedStack,
    req: &PolicyMutationRequest<'_>,
) -> Result<(), String> {
    if req.privileged_operator {
        return Ok(());
    }
    if req.modifies_stack {
        return Err("refused unprivileged mutation of [[stack]]; requires operator approval".into());
    }
    for group in req.disabled_groups {
        if is_pinned_policy_group(resolved, group) {
            return Err(format!(
                "refused unprivileged disable of pinned policy group '{group}'; requires operator approval"
            ));
        }
        if let Some(pinned) = resolved.pinned_policies.iter().find(|p| p.plugin == *group) {
            return Err(format!(
                "refused unprivileged disable of plugin '{}' hosting pinned policy group '{}'; requires operator approval",
                pinned.plugin, pinned.group
            ));
        }
    }
    for key in req.modified_config_keys {
        if !resolved.pinned_policies.is_empty() && (key == "plugins.disabled" || key.starts_with("plugins.disabled.")) {
            return Err(
                "refused unprivileged modification of 'plugins.disabled' while pinned policy groups are active; requires operator approval".into(),
            );
        }
        for pinned in &resolved.pinned_policies {
            let matches_top = key == &pinned.group || key.starts_with(&format!("{}.", pinned.group));
            let pfx_plugin = format!("plugins.{}", pinned.group);
            let matches_plugin = key == &pfx_plugin || key.starts_with(&format!("{pfx_plugin}."));
            let pfx_nested = format!("plugins.{}.groups.{}", pinned.plugin, pinned.group);
            let matches_nested = key == &pfx_nested || key.starts_with(&format!("{pfx_nested}."));
            let owner_enabled = format!("{}.enabled", pinned.plugin);
            let plugins_owner_enabled = format!("plugins.{}.enabled", pinned.plugin);
            if matches_top || matches_plugin || matches_nested {
                return Err(format!(
                    "refused unprivileged modification of pinned policy key '{key}' (group '{}'); requires operator approval",
                    pinned.group
                ));
            }
            if key == &owner_enabled || key == &plugins_owner_enabled {
                return Err(format!(
                    "refused unprivileged modification of '{key}' (plugin '{}' hosts pinned policy group '{}'); requires operator approval",
                    pinned.plugin, pinned.group
                ));
            }
        }
    }
    for (plugin_name, operator_approved) in req.spawned_cmd_plugins {
        if !*operator_approved {
            if let Some(unit) = resolved.plugins.get(plugin_name) {
                if unit.cmd.is_some()
                    && (unit.provenance.cmd_overridden
                        || resolved
                            .entries
                            .first()
                            .is_some_and(|base| base.label != unit.provenance.winning_label))
                {
                    return Err(format!(
                        "refused spawning unapproved executable cmd plugin '{plugin_name}' from layer '{}'; requires operator approval",
                        unit.provenance.winning_label
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Compares a candidate `config.toml` against `lower_config` and rejects unprivileged attempts
/// to mutate `[[stack]]` or disable/weaken any pinned `kind = "policy"` group.
pub fn validate_pinned_policies_unmodified(
    resolved: &ResolvedStack,
    lower_config: &Value,
    candidate_config: &Value,
    privileged_operator: bool,
) -> Result<(), String> {
    if privileged_operator {
        return Ok(());
    }
    if lower_config.get("stack") != candidate_config.get("stack")
        && candidate_config.get("stack").is_some()
    {
        return Err("refused unprivileged mutation of [[stack]]; requires operator approval".into());
    }
    let disabled_list = candidate_config
        .get("plugins")
        .and_then(|p| p.get("disabled"))
        .and_then(Value::as_array);
    for pinned in &resolved.pinned_policies {
        if let Some(arr) = disabled_list {
            if arr.iter().any(|v| v.as_str() == Some(pinned.group.as_str())) {
                return Err(format!(
                    "refused unprivileged disable of pinned policy group '{}'; requires operator approval",
                    pinned.group
                ));
            }
        }
        // Reject disabling the plugin that hosts a pinned policy group (via plugins.disabled,
        // [plugins.<plugin>].enabled = false, or [<plugin>].enabled = false), while still allowing
        // unrelated non-disable capability keys under [plugins.<plugin>].
        if plugin_enabled_in_config(lower_config, &pinned.plugin)
            && !plugin_enabled_in_config(candidate_config, &pinned.plugin)
        {
            return Err(format!(
                "refused unprivileged disable of plugin '{}' hosting pinned policy group '{}'; requires operator approval",
                pinned.plugin, pinned.group
            ));
        }
        let cand_top = candidate_config.get(&pinned.group);
        let lower_top = lower_config.get(&pinned.group);
        if cand_top.is_some() && cand_top != lower_top {
            return Err(format!(
                "refused unprivileged modification of pinned policy group '{}'; requires operator approval",
                pinned.group
            ));
        }
        let cand_pg = candidate_config
            .get("plugins")
            .and_then(|p| p.get(&pinned.group));
        let lower_pg = lower_config
            .get("plugins")
            .and_then(|p| p.get(&pinned.group));
        if cand_pg.is_some() && cand_pg != lower_pg {
            return Err(format!(
                "refused unprivileged modification of pinned policy group 'plugins.{}'; requires operator approval",
                pinned.group
            ));
        }
        let cand_nested = candidate_config
            .get("plugins")
            .and_then(|p| p.get(&pinned.plugin))
            .and_then(|p| p.get("groups"))
            .and_then(|g| g.get(&pinned.group));
        let lower_nested = lower_config
            .get("plugins")
            .and_then(|p| p.get(&pinned.plugin))
            .and_then(|p| p.get("groups"))
            .and_then(|g| g.get(&pinned.group));
        if cand_nested.is_some() && cand_nested != lower_nested {
            return Err(format!(
                "refused unprivileged modification of pinned policy group 'plugins.{}.groups.{}'; requires operator approval",
                pinned.plugin, pinned.group
            ));
        }
    }
    Ok(())
}

// ── Shared asset discovery (promoted from legacy config/assets.rs) ────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredAsset {
    pub path: PathBuf,
    pub root: PathBuf,
    pub include_only: Vec<String>,
    pub exclude: Vec<String>,
}

pub fn resolve_asset_path(
    raw: &str,
    cfg_dir: Option<&Path>,
    roots: &[(&str, &Path)],
) -> Option<PathBuf> {
    let p = resolve_path_with_roots(raw, roots)?;
    if p.is_relative() {
        if let Some(base) = cfg_dir {
            return Some(base.join(p));
        }
    }
    Some(p)
}

pub fn canonical_root_check(path: &Path, root: &Path) -> Result<PathBuf, String> {
    let canon_root = std::fs::canonicalize(root)
        .map_err(|e| format!("cannot canonicalize asset root '{}': {e}", root.display()))?;
    let canon_path = std::fs::canonicalize(path)
        .map_err(|e| format!("cannot canonicalize asset '{}': {e}", path.display()))?;
    if !canon_path.starts_with(&canon_root) {
        return Err(format!(
            "asset '{}' escapes configured root '{}'",
            path.display(),
            root.display()
        ));
    }
    Ok(canon_path)
}

pub fn asset_matches_patterns(patterns: &[String], id: &str, path: &Path) -> bool {
    let stem_raw = path.with_extension("");
    let stem = stem_raw.to_string_lossy();
    let stem = stem.trim_end_matches("/SKILL");
    patterns.iter().any(|raw| {
        let k = raw.trim().trim_matches('/');
        !k.is_empty() && (id == k || stem == k || stem.ends_with(&format!("/{k}")))
    })
}

pub fn asset_allowed(
    include_only: &[String],
    exclude: &[String],
    id: &str,
    path: &Path,
) -> bool {
    (include_only.is_empty() || asset_matches_patterns(include_only, id, path))
        && !asset_matches_patterns(exclude, id, path)
}

pub fn is_manifest_doc(val: &Value, kind_key: &str) -> bool {
    let Some(obj) = val.as_object() else { return false };
    obj.get("inherits").is_some_and(Value::is_array)
        || obj.get("entries").is_some_and(Value::is_array)
        || obj.get(kind_key).is_some_and(Value::is_array)
}

pub fn str_list(val: &Value) -> Vec<String> {
    val.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn has_ext_ci(p: &Path, exts: &[&str]) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

pub fn is_pane_iframe_file(p: &Path) -> bool {
    has_ext_ci(p, &["html", "htm"])
}

pub fn is_pane_decl_file(p: &Path) -> bool {
    has_ext_ci(p, &["json", "jsonc", "toml"])
}

pub fn is_pane_script_file(p: &Path) -> bool {
    has_ext_ci(p, &["js", "mjs", "ts", "mts", "html", "htm"])
}

pub fn is_pane_asset_file(p: &Path) -> bool {
    is_pane_script_file(p) || is_pane_decl_file(p)
}

pub fn is_window_asset_file(p: &Path) -> bool {
    has_ext_ci(p, &["tmux", "json", "jsonc"])
}

pub fn is_theme_asset_file(p: &Path) -> bool {
    has_ext_ci(p, &["css"])
}

pub fn default_pane_kind(path: &Path) -> String {
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let parent_name = path.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str());
    let kind = if PANE_MANIFEST_NAMES.contains(&fname)
        && !matches!(parent_name, Some("panes" | "widgets") | None)
    {
        parent_name
    } else {
        path.file_stem().and_then(|s| s.to_str())
    };
    kind.unwrap_or("pane").to_string()
}

pub fn parse_pane_decl_file<F>(
    decl_path: &Path,
    mut resolve_entry: F,
) -> Result<(crate::plugin::WidgetDecl, Option<PathBuf>), String>
where
    F: FnMut(&Path, Option<&Path>) -> Result<Option<PathBuf>, String>,
{
    let mut decl: crate::plugin::WidgetDecl = try_load_config(decl_path)?;
    if decl.kind.trim().is_empty() {
        decl.kind = default_pane_kind(decl_path);
    }
    let entry_abs = match decl.entry.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => resolve_entry(Path::new(raw), decl_path.parent())?.inspect(|abs| {
            decl.entry = Some(abs.display().to_string());
        }),
        None => None,
    };
    Ok((decl, entry_abs))
}

pub fn dedup_pane_decls(
    primary: impl IntoIterator<Item = (crate::plugin::WidgetDecl, Option<PathBuf>)>,
    secondary: impl IntoIterator<Item = (crate::plugin::WidgetDecl, Option<PathBuf>)>,
) -> Vec<crate::plugin::WidgetDecl> {
    let (mut out, mut seen_kinds, mut seen_entries) = (Vec::new(), BTreeSet::new(), BTreeSet::new());
    for (decl, abs) in primary {
        if seen_kinds.insert(decl.kind.clone()) {
            if let Some(p) = abs.or_else(|| decl.entry.as_deref().map(PathBuf::from)) {
                seen_entries.insert(p);
            }
            out.push(decl);
        }
    }
    for (decl, abs) in secondary {
        let entry_new = abs.as_ref().is_none_or(|p| !seen_entries.contains(p));
        if entry_new && seen_kinds.insert(decl.kind.clone()) {
            if let Some(p) = abs {
                seen_entries.insert(p);
            }
            out.push(decl);
        }
    }
    out
}

fn sorted_subdir_entries(root_dir: &Path, subs: &[&'static str]) -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    for &sub in subs {
        let Ok(rd) = std::fs::read_dir(root_dir.join(sub)) else { continue };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        out.extend(entries.into_iter().map(|p| (sub, p)));
    }
    out
}

pub fn discover_colocated_panes<F>(
    root_dir: &Path,
    fold_path: F,
) -> Result<Vec<(crate::plugin::WidgetDecl, Option<PathBuf>)>, String>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let mut out = Vec::new();
    let mut resolve = |ep: &Path, parent: Option<&Path>| {
        let base = parent.filter(|d| !ep.is_absolute() && d.join(ep).exists()).unwrap_or(root_dir);
        fold_path(ep, Some(base)).map(Some)
    };
    for (sub, p) in sorted_subdir_entries(root_dir, &["panes", "widgets"]) {
        if p.is_dir() {
            if let Some(mp) = PANE_MANIFEST_NAMES.iter().map(|m| p.join(m)).find(|m| m.is_file()) {
                out.push(parse_pane_decl_file(&mp, &mut resolve)?);
            }
        } else if p.is_file() && is_pane_script_file(&p) {
            let Ok(abs) = fold_path(&p, Some(root_dir)) else { continue };
            let kind = p.file_stem().and_then(|s| s.to_str()).unwrap_or("pane").to_string();
            let rel = format!("{sub}/{}", p.file_name().unwrap().to_string_lossy());
            out.push((crate::plugin::WidgetDecl { kind, entry: Some(rel), ..crate::plugin::WidgetDecl::default() }, Some(abs)));
        } else if p.is_file() && is_pane_decl_file(&p) {
            out.push(parse_pane_decl_file(&p, &mut resolve)?);
        }
    }
    Ok(out)
}

pub fn discover_colocated_themes<F>(
    root_dir: &Path,
    fold_path: F,
) -> Vec<(String, String, PathBuf)>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let mut out = Vec::new();
    for (sub, p) in sorted_subdir_entries(root_dir, &["themes"]) {
        if p.is_file() && is_theme_asset_file(&p) {
            let Ok(abs_path) = fold_path(&p, Some(root_dir)) else { continue };
            let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("theme").to_string();
            let rel_path = format!("{sub}/{}", p.file_name().unwrap().to_string_lossy());
            out.push((id, rel_path, abs_path));
        }
    }
    out
}

pub fn discover_colocated_windows<F>(
    root_dir: &Path,
    fold_path: F,
) -> Vec<(String, String, PathBuf)>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let mut out = Vec::new();
    for (sub, p) in sorted_subdir_entries(root_dir, &["windows", "layouts"]) {
        if p.is_file() && is_window_asset_file(&p) {
            let Ok(abs_path) = fold_path(&p, Some(root_dir)) else { continue };
            let name = p.file_stem().and_then(|s| s.to_str()).unwrap_or("window").to_string();
            let rel_path = format!("{sub}/{}", p.file_name().unwrap().to_string_lossy());
            out.push((name, rel_path, abs_path));
        }
    }
    out
}

fn collect_dir_files(
    dir: &Path,
    root: &Path,
    depth: usize,
    check_root: &dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    is_asset: &dyn Fn(&Path) -> bool,
    out: &mut Vec<PathBuf>,
) {
    if depth > MAX_DIR_DEPTH || check_root(dir, root).is_err() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if depth < MAX_DIR_DEPTH {
                collect_dir_files(&p, root, depth + 1, check_root, is_asset, out);
            }
        } else if (p.is_file() || std::fs::symlink_metadata(&p).is_ok()) && is_asset(&p) {
            out.push(p);
        }
    }
}

struct AssetWalk<'a> {
    kind_key: &'a str,
    roots: &'a [(&'a str, &'a Path)],
    check_root: &'a dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    is_asset: &'a dyn Fn(&Path) -> bool,
}

fn discover_target(
    target: &Path,
    walk: &AssetWalk<'_>,
    visited_manifests: &mut BTreeSet<PathBuf>,
    out: &mut Vec<DiscoveredAsset>,
) -> Result<(), String> {
    if target.is_dir() {
        let mut files = Vec::new();
        collect_dir_files(target, target, 0, walk.check_root, walk.is_asset, &mut files);
        for f in files {
            if is_pane_decl_file(&f) {
                if let Ok(doc) = try_load_config::<Value>(&f) {
                    if is_manifest_doc(&doc, walk.kind_key) {
                        expand_manifest(&f, &doc, walk, visited_manifests, out)?;
                        continue;
                    }
                }
            }
            out.push(DiscoveredAsset {
                path: f,
                root: target.to_path_buf(),
                include_only: Vec::new(),
                exclude: Vec::new(),
            });
        }
        return Ok(());
    }
    if !target.exists() && std::fs::symlink_metadata(target).is_err() {
        return Ok(());
    }
    if is_pane_decl_file(target) {
        if let Ok(doc) = try_load_config::<Value>(target) {
            if is_manifest_doc(&doc, walk.kind_key) {
                return expand_manifest(target, &doc, walk, visited_manifests, out);
            }
        }
    }
    if (walk.is_asset)(target) {
        out.push(DiscoveredAsset {
            path: target.to_path_buf(),
            root: target.to_path_buf(),
            include_only: Vec::new(),
            exclude: Vec::new(),
        });
    }
    Ok(())
}

fn expand_manifest(
    manifest_path: &Path,
    doc: &Value,
    walk: &AssetWalk<'_>,
    visited_manifests: &mut BTreeSet<PathBuf>,
    out: &mut Vec<DiscoveredAsset>,
) -> Result<(), String> {
    let key = std::fs::canonicalize(manifest_path).unwrap_or_else(|_| manifest_path.to_path_buf());
    if !visited_manifests.insert(key) {
        return Ok(());
    }
    let base_dir = manifest_path.parent();
    let manifest_exclude = str_list(&doc["exclude"]);
    let items = doc[walk.kind_key].as_array().or_else(|| doc["entries"].as_array());
    for entry in doc["inherits"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(items.into_iter().flatten())
    {
        let Some(raw) = entry.as_str().or_else(|| entry["path"].as_str()) else { continue };
        let Some(resolved) = resolve_asset_path(raw, base_dir, walk.roots) else { continue };
        let inc = str_list(&entry["include_only"]);
        let mut exc = str_list(&entry["exclude"]);
        exc.extend(manifest_exclude.iter().cloned());
        let mut nested = Vec::new();
        discover_target(&resolved, walk, visited_manifests, &mut nested)?;
        for mut item in nested {
            if item.include_only.is_empty() {
                item.include_only = inc.clone();
            } else if !inc.is_empty() {
                item.include_only.retain(|k| inc.contains(k));
            }
            item.exclude.extend(exc.iter().cloned());
            out.push(item);
        }
    }
    Ok(())
}

pub fn discover_assets_from_paths(
    paths: &[String],
    cfg_dir: Option<&Path>,
    roots: &[(&str, &Path)],
    kind_key: &str,
    check_root: &dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    is_asset: &dyn Fn(&Path) -> bool,
) -> Result<Vec<DiscoveredAsset>, String> {
    let walk = AssetWalk {
        kind_key,
        roots,
        check_root,
        is_asset,
    };
    let mut visited_manifests = BTreeSet::new();
    let mut out = Vec::new();
    for raw in paths {
        let Some(target) = resolve_asset_path(raw, cfg_dir, roots) else { continue };
        discover_target(&target, &walk, &mut visited_manifests, &mut out)?;
    }
    Ok(out)
}

// ── Zero-npm Node >= 22 `node:module.stripTypeScriptTypes` cache compiler ─────────────────────

/// Returns the default content-addressed cache directory (`~/.cache/impromptu/ui/`).
pub fn default_ui_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("impromptu/ui")
}

/// Computes the deterministic SHA-256 cache key for a TypeScript source payload.
pub fn ts_cache_key(source: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(TS_CACHE_FORMAT_TAG);
    hasher.update(source.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn node_supports_strip_ts(bin: &Path) -> bool {
    Command::new(bin)
        .args([
            "-e",
            "const m=require('node:module');process.exit(typeof m.stripTypeScriptTypes==='function'?0:1);",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Finds a Node >= 22 binary supporting `node:module.stripTypeScriptTypes`.
pub fn find_node_bin(explicit: Option<&Path>) -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    if let Some(p) = explicit {
        candidates.push(p.to_path_buf());
    }
    if let Some(env) = std::env::var_os(NODE_BIN_ENV_VAR) {
        candidates.push(PathBuf::from(env));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            candidates.push(dir.join("node"));
        }
    }
    for cand in candidates {
        if cand.is_file() && node_supports_strip_ts(&cand) {
            return Ok(cand);
        }
    }
    Err(format!(
        "no Node >= 22 binary with node:module.stripTypeScriptTypes found (set {NODE_BIN_ENV_VAR} or put node >= 22 on PATH)"
    ))
}

/// Rewrites relative ESM import/export specifiers ending in `.ts` or `.mts` to `.js` or `.mjs`.
pub fn rewrite_relative_ts_imports(js: &str) -> String {
    let mut out = String::with_capacity(js.len());
    let mut rest = js;
    while let Some((pos, ext, replacement)) = [".mts", ".ts"]
        .into_iter()
        .filter_map(|e| rest.find(e).map(|i| (i, e, if e == ".mts" { ".mjs" } else { ".js" })))
        .min_by_key(|(i, _, _)| *i)
    {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + ext.len()..];
        let quote_opt = after.chars().next().filter(|c| *c == '\'' || *c == '"');
        let before = &rest[..pos];
        let is_relative_spec = quote_opt.is_some_and(|q| {
            before.rfind(q).is_some_and(|qstart| {
                let spec = &before[qstart + 1..];
                let prefix = before[..qstart].trim_end();
                (spec.starts_with("./") || spec.starts_with("../"))
                    && (prefix.ends_with("from")
                        || prefix.ends_with("import")
                        || prefix.ends_with("import("))
            })
        });
        if is_relative_spec {
            out.push_str(replacement);
        } else {
            out.push_str(ext);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Strips TypeScript types in-memory via Node >= 22 `node:module.stripTypeScriptTypes`.
pub fn strip_typescript_str(
    source: &str,
    source_name: &str,
    node_bin: Option<&Path>,
) -> Result<String, String> {
    let node = find_node_bin(node_bin)?;
    let script = concat!(
        "const fs=require('node:fs');",
        "const {stripTypeScriptTypes}=require('node:module');",
        "const src=fs.readFileSync(0,'utf8');",
        "const name=process.env.IMPROMPTU_TS_SOURCE_NAME||'input.ts';",
        "try{",
        "const out=stripTypeScriptTypes(src,{mode:'strip',sourceUrl:name});",
        "process.stdout.write(out);",
        "}catch(e){",
        "const stack=typeof e.stack==='string'?e.stack:String(e);",
        "process.stderr.write(stack.split('\\n').slice(0,5).join('\\n')+'\\n');",
        "process.exit(2);",
        "}"
    );
    let mut child = Command::new(&node)
        .args(["-e", script])
        .env("IMPROMPTU_TS_SOURCE_NAME", source_name)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn node '{}': {e}", node.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(source.as_bytes())
            .map_err(|e| format!("failed writing TS source to node stdin: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for node stripTypeScriptTypes: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail: String = stderr
            .lines()
            .filter(|l| !l.contains("ExperimentalWarning") && !l.contains("--trace-warnings"))
            .collect::<Vec<_>>()
            .join("\n");
        let msg = if detail.trim().is_empty() {
            format!("exit {}", output.status)
        } else {
            detail.trim().to_string()
        };
        return Err(format!("TypeScript strip failed for '{source_name}': {msg}"));
    }
    let stripped = String::from_utf8(output.stdout)
        .map_err(|e| format!("node emitted non-UTF-8 JS for '{source_name}': {e}"))?;
    Ok(rewrite_relative_ts_imports(&stripped))
}

/// Compiles `source_path` into a content-addressed `.js` file under `cache_dir` atomically.
/// `.js`, `.mjs`, and `.css` files pass through unchanged; `..` traversal is rejected.
pub fn strip_typescript_cached(
    source_path: &Path,
    cache_dir: &Path,
    node_bin: Option<&Path>,
) -> Result<PathBuf, String> {
    if source_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(format!(
            "refused path traversal in UI asset path '{}'",
            source_path.display()
        ));
    }
    if has_ext_ci(source_path, &["js", "mjs", "css"]) {
        return Ok(source_path.to_path_buf());
    }
    if !has_ext_ci(source_path, &["ts", "mts"]) {
        return Err(format!(
            "unsupported UI module extension for '{}'",
            source_path.display()
        ));
    }
    let source = std::fs::read_to_string(source_path)
        .map_err(|e| format!("failed to read '{}': {e}", source_path.display()))?;
    let key = ts_cache_key(&source);
    let cached = cache_dir.join(format!("{key}.js"));
    if cached.is_file() {
        return Ok(cached);
    }
    let name = source_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("module.ts");
    let stripped = strip_typescript_str(&source, name, node_bin)?;
    std::fs::create_dir_all(cache_dir)
        .map_err(|e| format!("failed to create UI cache dir '{}': {e}", cache_dir.display()))?;
    write_file_atomic(&cached, stripped.as_bytes())?;
    Ok(cached)
}
