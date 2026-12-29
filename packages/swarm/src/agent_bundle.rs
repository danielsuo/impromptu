//! Flat `Vec<StackEntry>` agent-bundle resolver, `AGENT.md` YAML-frontmatter stripping,
//! nested `agents/<parent>/agents/<child>/` discovery, pinned-policy enforcement, and
//! monotonic `tool_policy` ceiling narrowing (`specs/agent-types.md` §2.1, §3.3, §4).

use crate::agent_types::{
    AgentCatalog, AgentCatalogEntry, AgentEntryOrigin, AgentRuntime, AgentTypeConfig, AgentTypeId,
    DeployConfig, ImpAgentSpec,
};
use crate::local_io::{default_config_path, load_config_json, resolve_path};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::tool::glob_match;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

const MAX_STACK_LABEL_LEN: usize = 64;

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
        Self { label: label.into(), path: Some(path.into()), base_rev: None, embedded: false }
    }

    pub fn embedded(label: impl Into<String>, base_rev: Option<String>) -> Self {
        Self { label: label.into(), path: None, base_rev, embedded: true }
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

fn validate_stack_label(label: &str) -> Result<(), String> {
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

fn validate_stack_entries(entries: &[StackEntry]) -> Result<(), String> {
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

fn parse_stack_entries(val: &Value, cfg_dir: Option<&Path>) -> Result<Vec<StackEntry>, String> {
    let Some(raw_stack) = val.get("stack") else {
        return Ok(Vec::new());
    };
    let arr = raw_stack
        .as_array()
        .ok_or_else(|| "config key 'stack' must be an array of [[stack]] tables".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let obj = item.as_object().ok_or_else(|| {
            format!("stack[{idx}] must be a table with 'label' and optional 'path'")
        })?;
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
                let resolved = resolve_path(raw)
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
        out.push(StackEntry { label, path, base_rev, embedded: is_embedded });
    }
    if !out.is_empty() {
        validate_stack_entries(&out)?;
    }
    Ok(out)
}

fn merge_config_leaf_keys(base: &mut Value, overlay: &Value) {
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

fn validate_plugin_dir_name(
    dir_name: &str,
    manifest_name: &str,
    manifest_path: &Path,
) -> Result<(), String> {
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
        if g.get("kind").and_then(Value::as_str) != Some("policy") {
            continue;
        }
        let Some(name) =
            g.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        else {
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

fn has_file_with_ext(dir: &Path, exts: &[&str]) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().map(|e| e.path()).any(|p| {
        p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
    })
}

fn infer_declarative_kind(plugin_dir: &Path) -> Option<InferredPluginKind> {
    if plugin_dir.join("SKILL.md").is_file() {
        return Some(InferredPluginKind::Skill);
    }
    if plugin_dir.join("ui/theme.css").is_file()
        || has_file_with_ext(&plugin_dir.join("themes"), &["css"])
    {
        return Some(InferredPluginKind::Theme);
    }
    if has_file_with_ext(&plugin_dir.join("ui/layouts"), &["json", "jsonc"])
        || has_file_with_ext(&plugin_dir.join("layouts"), &["json", "jsonc"])
    {
        return Some(InferredPluginKind::Layout);
    }
    None
}

fn plugin_enabled_in_config(config: &Value, name: &str) -> bool {
    if let Some(disabled) =
        config.get("plugins").and_then(|p| p.get("disabled")).and_then(Value::as_array)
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
    if let Some(en) = config.get(name).and_then(|p| p.get("enabled")).and_then(Value::as_bool) {
        return en;
    }
    true
}

fn insert_resolved_unit(
    plugins: &mut BTreeMap<String, ResolvedPluginUnit>,
    pinned_by_plugin: &mut BTreeMap<String, Vec<PinnedPolicyGroup>>,
    mut unit: ResolvedPluginUnit,
    new_policies: Vec<PinnedPolicyGroup>,
) {
    let name = unit.name.clone();
    if let Some(prev) = plugins.remove(&name) {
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

fn resolve_stack(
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
        if (entry.embedded || entry.path.is_none()) && !hydrated_embedded {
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
        let mut child_dirs: Vec<PathBuf> =
            rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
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

fn validate_pinned_policies_unmodified(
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
        return Err(
            "refused unprivileged mutation of [[stack]]; requires operator approval".into(),
        );
    }
    let disabled_list =
        candidate_config.get("plugins").and_then(|p| p.get("disabled")).and_then(Value::as_array);
    for pinned in &resolved.pinned_policies {
        if let Some(arr) = disabled_list {
            if arr.iter().any(|v| v.as_str() == Some(pinned.group.as_str())) {
                return Err(format!(
                    "refused unprivileged disable of pinned policy group '{}'; requires operator approval",
                    pinned.group
                ));
            }
        }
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
        let cand_pg = candidate_config.get("plugins").and_then(|p| p.get(&pinned.group));
        let lower_pg = lower_config.get("plugins").and_then(|p| p.get(&pinned.group));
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

fn canonical_root_check(path: &Path, root: &Path) -> Result<PathBuf, String> {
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

const ALLOWED_TOOL_POLICY_KEYS: &[&str] = &[
    "max_door",
    "allow",
    "deny",
    "exempt",
    "one_way_allow",
    "allow_resources",
    "deny_resources",
    "require_one_way_confirmation",
    "respect_skills",
];

/// Options controlling how `imp` agent bundles flatten onto [`StackEntry`] layers.
#[derive(Debug, Clone, Default)]
pub struct BundleResolveOptions {
    /// Optional base layers (embedded 1P plugins + pinned operator safety policies). When empty,
    /// any top-level `[[stack]]` entries from the root config are used as the base.
    pub base_stack: Vec<StackEntry>,
    /// Optional embedded base plugin manifests forwarded to stack resolution.
    pub embedded_base: Vec<EmbeddedBaseManifest>,
    /// Optional downstream distro overlay roots (checked at `<root>/<agent_id>/`).
    pub distro_overlay_roots: Vec<PathBuf>,
    /// Optional operator overlay root (checked at `<root>/<agent_id>/`, e.g.
    /// `~/.config/impromptu/agents`).
    pub operator_overlay_root: Option<PathBuf>,
    /// When `true`, allows privileged operator mutation of pinned lower-layer policy groups.
    pub privileged_operator: bool,
}

impl BundleResolveOptions {
    /// Returns options with `operator_overlay_root` populated from the default config directory
    /// (`<config_dir>/agents`, typically `~/.config/impromptu/agents`).
    pub fn with_default_operator_overlay() -> Self {
        let operator_overlay_root = default_config_path().parent().map(|d| d.join("agents"));
        Self { operator_overlay_root, ..Self::default() }
    }
}

/// Fully resolved Agent Type after `extends` flattening, bundle stack resolution, prompt loading,
/// pinned-policy validation, and monotonic `tool_policy` narrowing.
#[derive(Debug, Clone)]
pub struct ResolvedAgentType {
    pub id: AgentTypeId,
    pub runtime: AgentRuntime,
    pub origin: AgentEntryOrigin,
    pub description: Option<String>,
    pub trust_domain: Option<String>,
    pub ui_order: Option<i64>,
    pub binary: Option<String>,
    pub extends_chain: Vec<AgentTypeId>,
    pub stack_entries: Vec<StackEntry>,
    pub resolved_stack: Option<ResolvedStack>,
    pub config: Value,
    pub system_prompt: Option<String>,
    pub prompt_sources: Vec<PathBuf>,
    pub tool_policy: Option<Value>,
    pub tool_policy_layers: Vec<(String, Value)>,
    pub supervisor: Option<Value>,
    pub effort: Option<impromptu_core::agent::ReasoningEffort>,
    pub token_job: Option<impromptu_core::agent::TokenJob>,
    pub allowed_peers: Option<Vec<String>>,
    pub skill_paths: Vec<PathBuf>,
    pub pane_paths: Vec<PathBuf>,
    pub window_paths: Vec<PathBuf>,
    pub tool_paths: Vec<PathBuf>,
    pub diagnostics: Vec<StackDiagnostic>,
}

impl ResolvedAgentType {
    pub(crate) fn empty(id: AgentTypeId, origin: AgentEntryOrigin) -> Self {
        Self {
            id,
            runtime: AgentRuntime::default(),
            origin,
            description: None,
            trust_domain: None,
            ui_order: None,
            binary: None,
            extends_chain: Vec::new(),
            stack_entries: Vec::new(),
            resolved_stack: None,
            config: Value::Object(Map::new()),
            system_prompt: None,
            prompt_sources: Vec::new(),
            tool_policy: None,
            tool_policy_layers: Vec::new(),
            supervisor: None,
            effort: None,
            token_job: None,
            allowed_peers: None,
            skill_paths: Vec::new(),
            pane_paths: Vec::new(),
            window_paths: Vec::new(),
            tool_paths: Vec::new(),
            diagnostics: Vec::new(),
        }
    }
}

/// Fully resolved `[deploy.<name>]` paired with its narrowed [`ResolvedAgentType`].
#[derive(Debug, Clone)]
pub struct ResolvedDeployment {
    pub name: String,
    pub deploy: DeployConfig,
    pub agent: ResolvedAgentType,
}

/// Strips a leading YAML frontmatter block (`---` ... `---` / `...`) if present and closed.
///
/// Leaves content untouched when there is no opening `---` line or no matching closing fence so
/// unclosed markdown horizontal rules never silently erase a prompt.
pub fn strip_yaml_frontmatter(raw: &str) -> &str {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let Some(first_nl) = text.find('\n') else {
        return text;
    };
    let first_line = text[..first_nl].trim_end_matches('\r');
    if first_line.trim_end_matches([' ', '\t']) != "---" {
        return text;
    }
    let mut offset = first_nl + 1;
    while offset <= text.len() {
        let rest = &text[offset..];
        if rest.is_empty() {
            break;
        }
        let (line, next_offset) = match rest.find('\n') {
            Some(pos) => (&rest[..pos], offset + pos + 1),
            None => (rest, text.len() + 1),
        };
        let trimmed = line.trim_end_matches(['\r', ' ', '\t']);
        if trimmed == "---" || trimmed == "..." {
            let body = if next_offset <= text.len() { &text[next_offset..] } else { "" };
            return body.trim_start_matches(['\r', '\n']);
        }
        offset = next_offset;
    }
    text
}

/// Reads a system prompt file from disk, stripping YAML frontmatter when the file is `AGENT.md`.
pub fn read_agent_prompt_file(path: &Path) -> Result<String, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read system_prompt_path '{}': {e}", path.display()))?;
    let is_agent_md = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("AGENT.md"));
    let body = if is_agent_md { strip_yaml_frontmatter(&raw) } else { raw.as_str() };
    Ok(body.trim().to_string())
}

/// Resolves a bundle, layer, or prompt path relative to `base_dir`, enforcing strict confinement
/// inside `confine_root` (rejecting absolute paths, `~`, `..`, and escaping symlinks) when set.
pub fn resolve_bundle_path(
    raw: &Path,
    base_dir: Option<&Path>,
    confine_root: Option<&Path>,
) -> Result<PathBuf, String> {
    let raw_str = raw.to_string_lossy();
    let trimmed = raw_str.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(format!("invalid path '{trimmed}': must be non-empty without NUL bytes"));
    }
    if let Some(root) = confine_root {
        let p = Path::new(trimmed);
        if p.is_absolute() || trimmed.starts_with('~') {
            return Err(format!(
                "path '{trimmed}' escapes confined bundle root '{}': absolute and '~' paths are not allowed",
                root.display()
            ));
        }
        for comp in p.components() {
            if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
                return Err(format!(
                    "path '{trimmed}' escapes confined bundle root '{}': parent traversal is not allowed",
                    root.display()
                ));
            }
        }
        let full = base_dir.unwrap_or(root).join(p);
        if std::fs::symlink_metadata(&full).is_ok() {
            canonical_root_check(&full, root).map_err(|e| {
                format!("path '{trimmed}' escapes confined bundle root '{}': {e}", root.display())
            })?;
        }
        return Ok(full);
    }
    let expanded = resolve_path(trimmed).ok_or_else(|| format!("invalid path '{trimmed}'"))?;
    if expanded.is_relative() {
        Ok(match base_dir {
            Some(base) => base.join(expanded),
            None => expanded,
        })
    } else {
        Ok(expanded)
    }
}

/// Discovers nested `agents/<parent>/agents/<child>/` directories and bundle-local `[agents.*]`
/// tables inside `bundle_dir`, registering each as `<parent>/<child>` with `lexical_parent = parent`.
pub(crate) fn discover_nested_bundle_agents(
    catalog: &mut AgentCatalog,
    parent_id: &AgentTypeId,
    bundle_dir: &Path,
) -> Result<(), String> {
    let mut to_recurse: Vec<(AgentTypeId, PathBuf)> = Vec::new();

    // 1. Scan `<bundle_dir>/agents/<child>/`.
    let nested_root = bundle_dir.join("agents");
    if let Ok(meta) = std::fs::symlink_metadata(&nested_root) {
        if meta.file_type().is_symlink() || meta.is_dir() {
            let canon_nested = canonical_root_check(&nested_root, bundle_dir).map_err(|e| {
                format!(
                    "nested agents directory '{}' for '{parent_id}' escapes bundle root: {e}",
                    nested_root.display()
                )
            })?;
            if canon_nested.is_dir() {
                let mut entries: Vec<_> = std::fs::read_dir(&nested_root)
                    .map_err(|e| {
                        format!(
                            "failed to read nested agents directory '{}': {e}",
                            nested_root.display()
                        )
                    })?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| {
                        format!(
                            "failed to read entry in nested agents directory '{}': {e}",
                            nested_root.display()
                        )
                    })?;
                entries.sort_by_key(|e| e.file_name());
                for dir_entry in entries {
                    let entry_path = dir_entry.path();
                    let emeta = std::fs::symlink_metadata(&entry_path)
                        .map_err(|e| format!("failed to stat '{}': {e}", entry_path.display()))?;
                    let is_symlink = emeta.file_type().is_symlink();
                    if !emeta.is_dir() && !is_symlink {
                        continue;
                    }
                    let canon_entry =
                        canonical_root_check(&entry_path, &nested_root).map_err(|e| {
                            format!(
                                "nested agent entry '{}' under '{parent_id}' escapes '{}': {e}",
                                entry_path.display(),
                                nested_root.display()
                            )
                        })?;
                    if !canon_entry.is_dir() {
                        continue;
                    }
                    let seg = dir_entry.file_name().into_string().map_err(|_| {
                        format!(
                            "nested agent directory '{}' under '{parent_id}' is not valid UTF-8",
                            entry_path.display()
                        )
                    })?;
                    let child_id = parent_id.child(&seg).map_err(|e| {
                        format!(
                            "invalid nested agent directory '{}' under '{parent_id}': {e}",
                            entry_path.display()
                        )
                    })?;
                    if let Some(existing) = catalog.agents.get_mut(&child_id) {
                        if existing.discovered_bundle.is_none() {
                            existing.discovered_bundle = Some(entry_path.clone());
                        }
                        if existing.lexical_parent.is_none() {
                            existing.lexical_parent = Some(parent_id.clone());
                        }
                    } else {
                        catalog.agents.insert(
                            child_id.clone(),
                            AgentCatalogEntry {
                                id: child_id.clone(),
                                config: AgentTypeConfig {
                                    runtime: AgentRuntime::Imp(ImpAgentSpec::default()),
                                    ..AgentTypeConfig::default()
                                },
                                origin: AgentEntryOrigin::NestedBundle,
                                lexical_parent: Some(parent_id.clone()),
                                base_dir: Some(entry_path.clone()),
                                confine_root: Some(bundle_dir.to_path_buf()),
                                discovered_bundle: Some(entry_path.clone()),
                            },
                        );
                    }
                    to_recurse.push((child_id, entry_path));
                }
            }
        }
    }

    // 2. Parse optional bundle-local `[agents.<child>]` inside `<bundle_dir>/config.toml`.
    let cfg_path = bundle_dir.join("config.toml");
    if cfg_path.is_file() {
        let bundle_cfg = load_config_json(&cfg_path)?;
        if let Some(raw_agents) = bundle_cfg.get("agents").filter(|v| !v.is_null()) {
            let obj = raw_agents.as_object().ok_or_else(|| {
                format!("invalid [agents] in {}: expected table", cfg_path.display())
            })?;
            for (raw_seg, raw_val) in obj {
                let child_id = parent_id.child(raw_seg).map_err(|e| {
                    format!("invalid [agents.{raw_seg}] in {}: {e}", cfg_path.display())
                })?;
                let parsed: AgentTypeConfig =
                    serde_json::from_value(raw_val.clone()).map_err(|e| {
                        format!("invalid [agents.{raw_seg}] in {}: {e}", cfg_path.display())
                    })?;
                let mut declared_bundle_dir = None;
                if let Some(imp) = parsed.runtime.as_imp() {
                    if let Some(ref b) = imp.bundle {
                        let resolved = resolve_bundle_path(b, Some(bundle_dir), Some(bundle_dir))
                            .map_err(|e| {
                            format!(
                                "invalid [agents.{raw_seg}].bundle in {}: {e}",
                                cfg_path.display()
                            )
                        })?;
                        declared_bundle_dir = Some(resolved);
                    }
                    for (i, layer) in imp.layers.iter().enumerate() {
                        resolve_bundle_path(layer, Some(bundle_dir), Some(bundle_dir)).map_err(
                            |e| {
                                format!(
                                    "invalid [agents.{raw_seg}].layers[{i}] in {}: {e}",
                                    cfg_path.display()
                                )
                            },
                        )?;
                    }
                }
                match catalog.agents.get_mut(&child_id) {
                    Some(existing) if existing.origin == AgentEntryOrigin::NestedBundle => {
                        let prev_bundle = existing.discovered_bundle.clone();
                        existing.config = parsed;
                        existing.base_dir = Some(bundle_dir.to_path_buf());
                        existing.confine_root = Some(bundle_dir.to_path_buf());
                        existing.discovered_bundle =
                            if declared_bundle_dir.is_some() { None } else { prev_bundle };
                    }
                    Some(existing) => {
                        if existing.discovered_bundle.is_none() {
                            existing.discovered_bundle = declared_bundle_dir.clone();
                        }
                    }
                    None => {
                        catalog.agents.insert(
                            child_id.clone(),
                            AgentCatalogEntry {
                                id: child_id.clone(),
                                config: parsed,
                                origin: AgentEntryOrigin::NestedBundle,
                                lexical_parent: Some(parent_id.clone()),
                                base_dir: Some(bundle_dir.to_path_buf()),
                                confine_root: Some(bundle_dir.to_path_buf()),
                                discovered_bundle: None,
                            },
                        );
                    }
                }
                if let Some(dir) = declared_bundle_dir {
                    if dir.is_dir()
                        && !to_recurse.iter().any(|(id, p)| id == &child_id && p == &dir)
                    {
                        to_recurse.push((child_id, dir));
                    }
                }
            }
        }
    }

    for (child_id, child_dir) in to_recurse {
        discover_nested_bundle_agents(catalog, &child_id, &child_dir)?;
    }
    Ok(())
}

fn sanitize_stack_label(raw: &str, used: &mut BTreeSet<String>) -> String {
    let mut slug = String::with_capacity(raw.len().min(MAX_STACK_LABEL_LEN));
    for ch in raw.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches(|c| c == '-' || c == '_');
    let base = if trimmed.is_empty()
        || !trimmed.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        "agent-layer".to_string()
    } else if trimmed.len() > MAX_STACK_LABEL_LEN {
        trimmed[..MAX_STACK_LABEL_LEN].to_string()
    } else {
        trimmed.to_string()
    };
    if used.insert(base.clone()) {
        return base;
    }
    let mut idx = 2usize;
    loop {
        let suffix = format!("-{idx}");
        let keep = MAX_STACK_LABEL_LEN.saturating_sub(suffix.len()).min(base.len());
        let candidate = format!("{}{suffix}", &base[..keep]);
        if used.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}

fn parse_door_rank(raw: &str, label: &str) -> Result<(u8, &'static str), String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "read" => Ok((0, "read")),
        "two_way" | "twoway" => Ok((1, "two_way")),
        "one_way" | "oneway" => Ok((2, "one_way")),
        other => Err(format!(
            "invalid {label}.max_door '{other}': expected one of 'read', 'two_way', 'one_way'"
        )),
    }
}

/// Returns `true` when every tool name matching `child_pat` also matches `parent_pat`.
pub fn tool_pattern_subsumes(parent_pat: &str, child_pat: &str) -> bool {
    if parent_pat == "*" || parent_pat == child_pat {
        return true;
    }
    if child_pat.contains('*') || child_pat.contains('?') {
        if let Some(prefix) = parent_pat.strip_suffix('*') {
            if !prefix.contains('*') && !prefix.contains('?') {
                return child_pat.starts_with(prefix);
            }
        }
        return false;
    }
    glob_match(parent_pat, child_pat)
}

fn read_str_array(obj: &Map<String, Value>, key: &str, label: &str) -> Result<Vec<String>, String> {
    let Some(val) = obj.get(key).filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = val
        .as_array()
        .ok_or_else(|| format!("invalid {label}.{key}: expected array of strings"))?;
    let mut out = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let s =
            item.as_str().ok_or_else(|| format!("invalid {label}.{key}[{i}]: expected string"))?;
        out.push(s.to_string());
    }
    Ok(out)
}

fn read_val_array(obj: &Map<String, Value>, key: &str, label: &str) -> Result<Vec<Value>, String> {
    let Some(val) = obj.get(key).filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    val.as_array().cloned().ok_or_else(|| format!("invalid {label}.{key}: expected array"))
}

fn read_opt_bool(obj: &Map<String, Value>, key: &str, label: &str) -> Result<Option<bool>, String> {
    let Some(val) = obj.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    val.as_bool().map(Some).ok_or_else(|| format!("invalid {label}.{key}: expected boolean"))
}

fn read_opt_door(
    obj: &Map<String, Value>,
    label: &str,
) -> Result<Option<(u8, &'static str)>, String> {
    let Some(val) = obj.get("max_door").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let s = val.as_str().ok_or_else(|| format!("invalid {label}.max_door: expected string"))?;
    if s.trim().is_empty() {
        return Ok(None);
    }
    parse_door_rank(s, label).map(Some)
}

/// Validates a declarative `[tool_policy]` JSON table against `RoleToolPolicyConfig`'s keys/types.
pub fn validate_tool_policy_table(val: &Value, label: &str) -> Result<(), String> {
    let obj = val.as_object().ok_or_else(|| format!("invalid {label}: expected a table"))?;
    for key in obj.keys() {
        if !ALLOWED_TOOL_POLICY_KEYS.contains(&key.as_str()) {
            return Err(format!("invalid {label}: unknown field `{key}`"));
        }
    }
    let _ = read_opt_door(obj, label)?;
    for key in ["allow", "deny", "exempt", "one_way_allow"] {
        let _ = read_str_array(obj, key, label)?;
    }
    for key in ["allow_resources", "deny_resources"] {
        let _ = read_val_array(obj, key, label)?;
    }
    for key in ["require_one_way_confirmation", "respect_skills"] {
        let _ = read_opt_bool(obj, key, label)?;
    }
    Ok(())
}

/// Monotonically narrows a lower-layer `tool_policy` table with an upper-layer `child` table.
/// Fails closed if `child` attempts to widen any parent ceiling.
pub fn narrow_tool_policy_value(
    parent: &Value,
    child: &Value,
    parent_label: &str,
    child_label: &str,
) -> Result<Value, String> {
    validate_tool_policy_table(parent, parent_label)?;
    validate_tool_policy_table(child, child_label)?;
    let p = parent.as_object().expect("validated object");
    let c = child.as_object().expect("validated object");
    if p.is_empty() {
        return Ok(child.clone());
    }
    let mut out = p.clone();

    let p_door = read_opt_door(p, parent_label)?;
    if let Some((cr, cn)) = read_opt_door(c, child_label)? {
        if let Some((pr, pn)) = p_door {
            if cr > pr {
                return Err(format!(
                    "{child_label} cannot widen tool_policy.max_door from '{pn}' (set by {parent_label}) to '{cn}'"
                ));
            }
        }
        out.insert("max_door".into(), Value::String(cn.to_string()));
    }

    for key in ["require_one_way_confirmation", "respect_skills"] {
        let pb = read_opt_bool(p, key, parent_label)?;
        let cb = read_opt_bool(c, key, child_label)?;
        if pb == Some(true) && cb == Some(false) {
            return Err(format!(
                "{child_label} cannot disable tool_policy.{key} pinned by {parent_label}"
            ));
        }
        if cb.is_some() {
            out.insert(key.into(), Value::Bool(pb == Some(true) || cb == Some(true)));
        }
    }

    let p_allow = read_str_array(p, "allow", parent_label)?;
    let c_allow = read_str_array(c, "allow", child_label)?;
    let mut p_deny = read_str_array(p, "deny", parent_label)?;
    let c_deny = read_str_array(c, "deny", child_label)?;

    if !c_allow.is_empty() {
        for pat in &c_allow {
            if !p_allow.is_empty() && !p_allow.iter().any(|pp| tool_pattern_subsumes(pp, pat)) {
                return Err(format!(
                    "{child_label} cannot widen tool_policy.allow with '{pat}' outside {parent_label}"
                ));
            }
            if !pat.contains('*') && !pat.contains('?') && p_deny.iter().any(|d| glob_match(d, pat))
            {
                return Err(format!("{child_label} cannot allow '{pat}' denied by {parent_label}"));
            }
        }
        out.insert("allow".into(), Value::Array(c_allow.into_iter().map(Value::String).collect()));
    }

    for d in c_deny {
        if !p_deny.contains(&d) {
            p_deny.push(d);
        }
    }
    if !p_deny.is_empty() {
        out.insert(
            "deny".into(),
            Value::Array(p_deny.iter().cloned().map(Value::String).collect()),
        );
    }

    let p_exempt = read_str_array(p, "exempt", parent_label)?;
    let c_exempt = read_str_array(c, "exempt", child_label)?;
    if !c_exempt.is_empty() {
        for ex in &c_exempt {
            let covered = if p_exempt.is_empty() {
                ex == "return_output" && !p_deny.iter().any(|d| glob_match(d, ex))
            } else {
                p_exempt.iter().any(|pp| tool_pattern_subsumes(pp, ex))
            };
            if !covered {
                return Err(format!(
                    "{child_label} cannot widen tool_policy.exempt with '{ex}' outside {parent_label}"
                ));
            }
        }
        out.insert(
            "exempt".into(),
            Value::Array(c_exempt.into_iter().map(Value::String).collect()),
        );
    }

    let p_owa = read_str_array(p, "one_way_allow", parent_label)?;
    let c_owa = read_str_array(c, "one_way_allow", child_label)?;
    if !c_owa.is_empty() {
        for pat in &c_owa {
            if !p_owa.iter().any(|pp| tool_pattern_subsumes(pp, pat)) {
                return Err(format!(
                    "{child_label} cannot widen tool_policy.one_way_allow with '{pat}' outside {parent_label}"
                ));
            }
        }
        out.insert(
            "one_way_allow".into(),
            Value::Array(c_owa.into_iter().map(Value::String).collect()),
        );
    }

    let p_ar = read_val_array(p, "allow_resources", parent_label)?;
    let c_ar = read_val_array(c, "allow_resources", child_label)?;
    if !c_ar.is_empty() {
        if !p_ar.is_empty() {
            for rule in &c_ar {
                if !p_ar.contains(rule) {
                    return Err(format!(
                        "{child_label} cannot widen tool_policy.allow_resources outside {parent_label}"
                    ));
                }
            }
        }
        out.insert("allow_resources".into(), Value::Array(c_ar));
    }

    let mut p_dr = read_val_array(p, "deny_resources", parent_label)?;
    let c_dr = read_val_array(c, "deny_resources", child_label)?;
    for rule in c_dr {
        if !p_dr.contains(&rule) {
            p_dr.push(rule);
        }
    }
    if !p_dr.is_empty() {
        out.insert("deny_resources".into(), Value::Array(p_dr));
    }

    Ok(Value::Object(out))
}

fn push_unique_path(list: &mut Vec<PathBuf>, p: PathBuf) {
    if !list.iter().any(|existing| existing == &p) {
        list.push(p);
    }
}

fn append_section_paths(cfg: &mut Map<String, Value>, section: &str, paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let existing = cfg.remove(section);
    let mut table = match existing {
        Some(Value::Object(m)) => m,
        Some(Value::Array(arr)) => {
            let mut m = Map::new();
            m.insert("paths".into(), Value::Array(arr));
            m
        }
        _ => Map::new(),
    };
    let mut arr = match table.remove("paths") {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    for p in paths {
        let s = p.to_string_lossy().into_owned();
        if !arr.iter().any(|v| v.as_str() == Some(s.as_str())) {
            arr.push(Value::String(s));
        }
    }
    table.insert("paths".into(), Value::Array(arr));
    cfg.insert(section.to_string(), Value::Object(table));
}

fn anchor_layer_paths(
    obj: &mut Map<String, Value>,
    base_dir: Option<&Path>,
    confine_root: Option<&Path>,
    label: &str,
) -> Result<(), String> {
    if let Some(sp) = obj.get_mut("system_prompt_path").filter(|v| !v.is_null()) {
        let raw = sp
            .as_str()
            .ok_or_else(|| format!("invalid {label}.system_prompt_path: expected string"))?;
        if !raw.trim().is_empty() {
            let resolved = resolve_bundle_path(Path::new(raw), base_dir, confine_root)
                .map_err(|e| format!("invalid {label}.system_prompt_path: {e}"))?;
            *sp = Value::String(resolved.to_string_lossy().into_owned());
        }
    }
    for section in ["skills", "panes", "windows", "tools"] {
        let Some(sec_val) = obj.get_mut(section) else {
            continue;
        };
        let arr_opt = match sec_val {
            Value::Array(a) if section == "skills" => Some(a),
            Value::Object(m) => m.get_mut("paths").and_then(Value::as_array_mut),
            _ => None,
        };
        if let Some(arr) = arr_opt {
            for item in arr.iter_mut() {
                if let Some(raw) = item.as_str() {
                    if !raw.trim().is_empty() {
                        let resolved = resolve_bundle_path(Path::new(raw), base_dir, confine_root)
                            .map_err(|e| format!("invalid {label}.{section}.paths: {e}"))?;
                        *item = Value::String(resolved.to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    Ok(())
}

fn extract_layer_prompt(
    obj: &Map<String, Value>,
    label: &str,
    sources: &mut Vec<PathBuf>,
) -> Result<Option<String>, String> {
    let mut parts = Vec::new();
    if let Some(val) = obj.get("system_prompt").filter(|v| !v.is_null()) {
        let s = val
            .as_str()
            .ok_or_else(|| format!("invalid {label}.system_prompt: expected string"))?;
        let t = s.trim();
        if !t.is_empty() {
            parts.push(t.to_string());
        }
    }
    if let Some(val) = obj.get("system_prompt_path").filter(|v| !v.is_null()) {
        let raw = val
            .as_str()
            .ok_or_else(|| format!("invalid {label}.system_prompt_path: expected string"))?;
        if !raw.trim().is_empty() {
            let p = PathBuf::from(raw);
            let text = read_agent_prompt_file(&p)?;
            sources.push(p);
            if !text.is_empty() {
                parts.push(text);
            }
        }
    }
    Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
}

fn is_standard_policy_role(id: &str) -> bool {
    matches!(id.trim().to_ascii_lowercase().as_str(), "chat" | "reviewer" | "worker" | "lead")
}

fn fail_closed_tool_policy_value() -> Value {
    let mut m = Map::new();
    m.insert("max_door".into(), Value::String("read".into()));
    m.insert("deny".into(), Value::Array(vec![Value::String("run_shell_command".into())]));
    m.insert("require_one_way_confirmation".into(), Value::Bool(true));
    Value::Object(m)
}

fn apply_tool_policy_layer(
    acc: &mut Option<(String, Value)>,
    layers: &mut Vec<(String, Value)>,
    label: String,
    val: &Value,
) -> Result<(), String> {
    validate_tool_policy_table(val, &label)?;
    let (next_label, next) = match acc.as_ref() {
        None => (label.clone(), val.clone()),
        Some((prev_label, prev_val)) => {
            let narrowed = narrow_tool_policy_value(prev_val, val, prev_label, &label)?;
            let lbl = if &narrowed != prev_val { label.clone() } else { prev_label.clone() };
            (lbl, narrowed)
        }
    };
    *acc = Some((next_label, next));
    layers.push((label, val.clone()));
    Ok(())
}

struct DirLayerSpec {
    label_hint: String,
    path: PathBuf,
    confine_root: Option<PathBuf>,
    append_prompt: bool,
}

fn collect_overlay_dir(root: &Path, id: &AgentTypeId) -> Result<Option<PathBuf>, String> {
    let mut candidate = root.to_path_buf();
    for (idx, seg) in id.segments().enumerate() {
        if idx > 0 {
            candidate.push("agents");
        }
        candidate.push(seg);
    }
    if std::fs::symlink_metadata(&candidate).is_err() {
        return Ok(None);
    }
    let canon = canonical_root_check(&candidate, root).map_err(|e| {
        format!(
            "overlay directory '{}' for '{id}' escapes overlay root '{}': {e}",
            candidate.display(),
            root.display()
        )
    })?;
    Ok(canon.is_dir().then_some(candidate))
}

fn apply_config_layer_checked(
    merged_cfg: &mut Value,
    layer_obj: &Map<String, Value>,
    active_stack: Option<&ResolvedStack>,
    privileged_operator: bool,
    label: &str,
) -> Result<(), String> {
    let mut candidate = merged_cfg.clone();
    merge_config_leaf_keys(&mut candidate, &Value::Object(layer_obj.clone()));
    if let Some(rs) = active_stack {
        validate_pinned_policies_unmodified(rs, merged_cfg, &candidate, privileged_operator)
            .map_err(|e| format!("{label}: {e}"))?;
    }
    *merged_cfg = candidate;
    Ok(())
}

pub(crate) fn resolve_imp_agent_type(
    catalog: &AgentCatalog,
    id: &AgentTypeId,
    order: &[AgentTypeId],
    deploy_overlay: Option<(String, &Map<String, Value>)>,
    opts: &BundleResolveOptions,
) -> Result<ResolvedAgentType, String> {
    let target_entry = &catalog.agents[id];
    let mut out = ResolvedAgentType::empty(id.clone(), target_entry.origin);
    out.extends_chain = order.to_vec();

    // 1. Seed base `[[stack]]` entries (explicit opts or root config `[[stack]]`).
    let mut used_labels = BTreeSet::new();
    let mut stack_entries: Vec<StackEntry> = if !opts.base_stack.is_empty() {
        opts.base_stack.clone()
    } else if let Some(raw_stack) = catalog.root_stack_value() {
        let mut wrap = Map::new();
        wrap.insert("stack".into(), raw_stack.clone());
        parse_stack_entries(&Value::Object(wrap), catalog.base_dir.as_deref())?
    } else {
        Vec::new()
    };
    for e in &stack_entries {
        used_labels.insert(e.label.clone());
    }

    let mut active_stack: Option<ResolvedStack> = if !stack_entries.is_empty() {
        let rs = resolve_stack(&stack_entries, &opts.embedded_base)?;
        out.diagnostics.extend(rs.diagnostics.iter().cloned());
        Some(rs)
    } else {
        None
    };

    let mut merged_cfg = active_stack
        .as_ref()
        .map(|rs| rs.config.clone())
        .unwrap_or_else(|| Value::Object(Map::new()));
    let mut tp_acc: Option<(String, Value)> = None;
    let mut tp_layers: Vec<(String, Value)> = Vec::new();
    if let Some(base_tp) =
        merged_cfg.as_object_mut().and_then(|m| m.remove("tool_policy")).filter(|v| !v.is_null())
    {
        apply_tool_policy_layer(
            &mut tp_acc,
            &mut tp_layers,
            "base.[tool_policy]".into(),
            &base_tp,
        )?;
    }

    // If this is a private nested sub-agent, enforce its lexical parent's effective `tool_policy`
    // ceiling (monotonic attenuation, `specs/agent-types.md`) without widening.
    let mut implicit_parent_ceiling: Option<(String, Value)> = None;
    let mut effort_acc: Option<impromptu_core::agent::ReasoningEffort> = None;
    let mut token_job_acc: Option<impromptu_core::agent::TokenJob> = None;
    let mut peers_acc: Option<Vec<String>> = None;
    if let Some(ref parent_id) = target_entry.lexical_parent {
        if !order.contains(parent_id)
            && catalog.agents.get(parent_id).is_some_and(|pe| pe.config.runtime.as_imp().is_some())
        {
            let parent_order = catalog.extends_order(parent_id)?;
            if !parent_order.contains(id) {
                let parent_res =
                    resolve_imp_agent_type(catalog, parent_id, &parent_order, None, opts)?;
                effort_acc = parent_res.effort;
                token_job_acc = parent_res.token_job;
                peers_acc = parent_res.allowed_peers;
                if let Some(ref ptp) = parent_res.tool_policy {
                    apply_tool_policy_layer(
                        &mut tp_acc,
                        &mut tp_layers,
                        format!("[agents.{parent_id}].tool_policy"),
                        ptp,
                    )?;
                } else if !is_standard_policy_role(parent_id.as_str()) {
                    implicit_parent_ceiling = Some((
                        format!("[agents.{parent_id}] fail-closed default"),
                        fail_closed_tool_policy_value(),
                    ));
                }
            }
        }
    }

    let mut current_prompt: Option<String> = None;
    let mut prompt_sources: Vec<PathBuf> = Vec::new();
    let mut supervisor_acc: Option<Value> = None;
    let mut legacy_stack: Vec<String> = Vec::new();

    // 2. Walk `extends` chain bottom -> top, flattening each agent's bundle, layers, distro
    //    overlays, operator overlay, and inline `[agents.<aid>.config]`.
    for aid in order {
        let entry = &catalog.agents[aid];
        if entry.config.description.is_some() {
            out.description = entry.config.description.clone();
        }
        if entry.config.trust_domain.is_some() {
            out.trust_domain = entry.config.trust_domain.clone();
        }
        if entry.config.ui_order.is_some() {
            out.ui_order = entry.config.ui_order;
        }
        if let Some(ef) = entry.config.effort {
            effort_acc = crate::spawn::clamp_opt_effort(Some(ef), effort_acc);
        }
        if let Some(tj) = entry.config.token_job {
            token_job_acc = Some(tj);
        }
        if let Some(ref ap) = entry.config.allowed_peers {
            peers_acc =
                crate::spawn::intersect_opt_peers(peers_acc.as_deref(), Some(ap.as_slice()));
        }
        let Some(imp) = entry.config.runtime.as_imp() else {
            continue;
        };
        if imp.binary.is_some() {
            out.binary = imp.binary.clone();
        }
        if !imp.legacy_stack.is_empty() {
            legacy_stack = imp.legacy_stack.clone();
        }

        let mut dir_layers: Vec<DirLayerSpec> = Vec::new();
        let explicit_bundle = match imp.bundle.as_ref() {
            Some(b) => {
                let resolved = resolve_bundle_path(
                    b,
                    entry.base_dir.as_deref(),
                    entry.confine_root.as_deref(),
                )
                .map_err(|e| format!("invalid [agents.{aid}].bundle: {e}"))?;
                if !resolved.is_dir() {
                    return Err(format!(
                        "agent type '{aid}' bundle directory '{}' does not exist",
                        resolved.display()
                    ));
                }
                Some(resolved)
            }
            None => None,
        };
        if let Some(ref disc) = entry.discovered_bundle {
            if explicit_bundle.as_ref() != Some(disc) {
                if !disc.is_dir() {
                    return Err(format!(
                        "agent type '{aid}' bundle directory '{}' does not exist",
                        disc.display()
                    ));
                }
                dir_layers.push(DirLayerSpec {
                    label_hint: format!("agent-{aid}"),
                    path: disc.clone(),
                    confine_root: Some(disc.clone()),
                    append_prompt: false,
                });
            }
        }
        if let Some(bdir) = explicit_bundle {
            let confine = entry.confine_root.clone();
            dir_layers.push(DirLayerSpec {
                label_hint: format!("agent-{aid}"),
                path: bdir,
                confine_root: confine,
                append_prompt: false,
            });
        }
        for (idx, layer) in imp.layers.iter().enumerate() {
            let resolved = resolve_bundle_path(
                layer,
                entry.base_dir.as_deref(),
                entry.confine_root.as_deref(),
            )
            .map_err(|e| format!("invalid [agents.{aid}].layers[{idx}]: {e}"))?;
            if !resolved.is_dir() {
                return Err(format!(
                    "agent type '{aid}' layer directory '{}' does not exist",
                    resolved.display()
                ));
            }
            dir_layers.push(DirLayerSpec {
                label_hint: format!("agent-{aid}-layer-{idx}"),
                path: resolved,
                confine_root: entry.confine_root.clone(),
                append_prompt: false,
            });
        }
        for (idx, droot) in opts.distro_overlay_roots.iter().enumerate() {
            if let Some(odir) = collect_overlay_dir(droot, aid)? {
                dir_layers.push(DirLayerSpec {
                    label_hint: format!("distro-{idx}-{aid}"),
                    path: odir,
                    confine_root: None,
                    append_prompt: false,
                });
            }
        }
        if let Some(ref oroot) = opts.operator_overlay_root {
            if let Some(odir) = collect_overlay_dir(oroot, aid)? {
                dir_layers.push(DirLayerSpec {
                    label_hint: format!("operator-{aid}"),
                    path: odir,
                    confine_root: None,
                    append_prompt: true,
                });
            }
        }

        for dl in dir_layers {
            let cfg_file = dl.path.join("config.toml");
            let mut layer_obj = if cfg_file.is_file() {
                let raw = load_config_json(&cfg_file)?;
                raw.as_object().cloned().ok_or_else(|| {
                    format!("invalid bundle config '{}': expected table", cfg_file.display())
                })?
            } else {
                Map::new()
            };
            // Strip nested `stack`, `agents`, and `deploy` (flattened/discovered externally).
            layer_obj.remove("stack");
            layer_obj.remove("agents");
            layer_obj.remove("deploy");
            let layer_tp = layer_obj.remove("tool_policy").filter(|v| !v.is_null());
            let layer_label = cfg_file.display().to_string();
            anchor_layer_paths(
                &mut layer_obj,
                Some(&dl.path),
                dl.confine_root.as_deref(),
                &layer_label,
            )?;

            // Check pinned policies from lower layers before accepting this layer's config.
            apply_config_layer_checked(
                &mut merged_cfg,
                &layer_obj,
                active_stack.as_ref(),
                opts.privileged_operator,
                &layer_label,
            )?;

            if let Some(tp) = layer_tp {
                apply_tool_policy_layer(
                    &mut tp_acc,
                    &mut tp_layers,
                    format!("{} [tool_policy]", cfg_file.display()),
                    &tp,
                )?;
            }

            // Record flat `StackEntry` and re-resolve the stack so
            // `plugins/*/plugin.toml` and newly introduced pinned `kind = "policy"` groups attach.
            let label = sanitize_stack_label(&dl.label_hint, &mut used_labels);
            stack_entries.push(StackEntry::on_disk(label, dl.path.clone()));
            let next_stack = resolve_stack(&stack_entries, &opts.embedded_base)?;
            active_stack = Some(next_stack);

            // Sibling directory conventions (`specs/agent-types.md`).
            for (rel, bucket) in [
                ("skills", &mut out.skill_paths),
                ("ui/panes", &mut out.pane_paths),
                ("ui/windows", &mut out.window_paths),
                ("tools", &mut out.tool_paths),
            ] {
                let candidate = dl.path.join(rel);
                if candidate.is_dir() {
                    if let Some(ref root) = dl.confine_root {
                        canonical_root_check(&candidate, root).map_err(|e| {
                            format!(
                                "bundle asset directory '{}' escapes '{}': {e}",
                                candidate.display(),
                                root.display()
                            )
                        })?;
                    }
                    push_unique_path(bucket, candidate);
                }
            }

            // Prompt resolution: explicit `system_prompt*` in `config.toml`, else `prompt.md`,
            // else `AGENT.md` (with YAML frontmatter stripped).
            let mut layer_sources = Vec::new();
            let explicit_prompt =
                extract_layer_prompt(&layer_obj, &layer_label, &mut layer_sources)?;
            let layer_prompt = if explicit_prompt.is_some() {
                explicit_prompt
            } else {
                let prompt_md = dl.path.join("prompt.md");
                let agent_md = dl.path.join("AGENT.md");
                let chosen = if prompt_md.is_file() {
                    Some(prompt_md)
                } else if agent_md.is_file() {
                    Some(agent_md)
                } else {
                    None
                };
                if let Some(pf) = chosen {
                    if let Some(ref root) = dl.confine_root {
                        canonical_root_check(&pf, root).map_err(|e| {
                            format!(
                                "bundle prompt '{}' escapes '{}': {e}",
                                pf.display(),
                                root.display()
                            )
                        })?;
                    }
                    let text = read_agent_prompt_file(&pf)?;
                    layer_sources.push(pf);
                    (!text.is_empty()).then_some(text)
                } else {
                    None
                }
            };
            if let Some(text) = layer_prompt {
                if dl.append_prompt {
                    current_prompt = Some(match current_prompt {
                        Some(prev) => format!("{prev}\n\n{text}"),
                        None => text,
                    });
                    prompt_sources.extend(layer_sources);
                } else {
                    current_prompt = Some(text);
                    prompt_sources = layer_sources;
                }
            }
        }

        // Inline `[agents.<aid>.config]` (and shorthand `[agents.<aid>.tool_policy]`).
        let mut inline_obj = imp.config.clone();
        let inline_cfg_tp = inline_obj.remove("tool_policy").filter(|v| !v.is_null());
        let inline_label = if entry.origin == AgentEntryOrigin::LegacyRole {
            format!("[roles.{aid}]")
        } else {
            format!("[agents.{aid}.config]")
        };
        if !inline_obj.is_empty() {
            if entry.origin != AgentEntryOrigin::LegacyRole {
                anchor_layer_paths(
                    &mut inline_obj,
                    entry.base_dir.as_deref(),
                    entry.confine_root.as_deref(),
                    &inline_label,
                )?;
            }
            apply_config_layer_checked(
                &mut merged_cfg,
                &inline_obj,
                active_stack.as_ref(),
                opts.privileged_operator,
                &inline_label,
            )?;
            let mut inline_sources = Vec::new();
            if let Some(text) =
                extract_layer_prompt(&inline_obj, &inline_label, &mut inline_sources)?
            {
                current_prompt = Some(text);
                prompt_sources = inline_sources;
            }
        }
        if let Some(tp) = inline_cfg_tp {
            apply_tool_policy_layer(
                &mut tp_acc,
                &mut tp_layers,
                format!("[agents.{aid}.config.tool_policy]"),
                &tp,
            )?;
        }
        if let Some(ref tp) = entry.config.tool_policy {
            let lbl = if entry.origin == AgentEntryOrigin::LegacyRole {
                format!("[roles.{aid}.tool_policy]")
            } else {
                format!("[agents.{aid}.tool_policy]")
            };
            apply_tool_policy_layer(&mut tp_acc, &mut tp_layers, lbl, tp)?;
        }
        if let Some(ref sup) = entry.config.supervisor {
            match supervisor_acc.as_mut() {
                Some(acc) => merge_config_leaf_keys(acc, sup),
                None => supervisor_acc = Some(sup.clone()),
            }
        }
    }

    // Enforce an unconfigured custom lexical parent's fail-closed ceiling if the nested child
    // declared an explicit `tool_policy`.
    if let (Some((ref ceil_lbl, ref ceil_val)), Some((ref child_lbl, ref child_val))) =
        (&implicit_parent_ceiling, &tp_acc)
    {
        let narrowed = narrow_tool_policy_value(ceil_val, child_val, ceil_lbl, child_lbl)?;
        tp_acc = Some((child_lbl.clone(), narrowed));
    }

    // 3. Optional narrowing-only `[deploy.<name>.config]` overlay.
    if let Some((dep_label, dep_cfg)) = deploy_overlay {
        let mut dep_obj = dep_cfg.clone();
        let dep_tp = dep_obj.remove("tool_policy").filter(|v| !v.is_null());
        let fmt_label = format!("[{dep_label}]");
        if !dep_obj.is_empty() {
            anchor_layer_paths(&mut dep_obj, catalog.base_dir.as_deref(), None, &fmt_label)?;
            apply_config_layer_checked(
                &mut merged_cfg,
                &dep_obj,
                active_stack.as_ref(),
                false,
                &fmt_label,
            )?;
            let mut dep_sources = Vec::new();
            if let Some(text) = extract_layer_prompt(&dep_obj, &fmt_label, &mut dep_sources)? {
                current_prompt = Some(text);
                prompt_sources = dep_sources;
            }
        }
        if let Some(tp) = dep_tp {
            if tp_acc.is_none() && !is_standard_policy_role(id.as_str()) {
                tp_acc = Some((
                    format!("[agents.{id}] fail-closed default"),
                    fail_closed_tool_policy_value(),
                ));
            }
            apply_tool_policy_layer(
                &mut tp_acc,
                &mut tp_layers,
                format!("[{dep_label}.tool_policy]"),
                &tp,
            )?;
        }
    }

    // 4. Materialize sibling asset paths and narrowed `tool_policy` onto `merged_cfg`.
    if let Some(obj) = merged_cfg.as_object_mut() {
        append_section_paths(obj, "skills", &out.skill_paths);
        append_section_paths(obj, "panes", &out.pane_paths);
        append_section_paths(obj, "windows", &out.window_paths);
        append_section_paths(obj, "tools", &out.tool_paths);
        if let Some((_, ref tp)) = tp_acc {
            obj.insert("tool_policy".into(), tp.clone());
        }
    }

    let cfg_bounds = crate::agent_types::extract_economy_topology_from_config(
        &merged_cfg,
        &format!("[agents.{id}]"),
    )?;
    out.effort = crate::spawn::clamp_opt_effort(cfg_bounds.effort, effort_acc);
    out.token_job = cfg_bounds.token_job.or(token_job_acc);
    out.allowed_peers = crate::spawn::intersect_opt_peers(
        peers_acc.as_deref(),
        cfg_bounds.allowed_peers.as_deref(),
    );

    if let Some(ref rs) = active_stack {
        out.diagnostics = rs.diagnostics.clone();
    }
    out.stack_entries = stack_entries;
    out.resolved_stack = active_stack;
    out.tool_policy = tp_acc.map(|(_, v)| v);
    out.tool_policy_layers = tp_layers;
    out.system_prompt = current_prompt;
    out.prompt_sources = prompt_sources;
    out.supervisor = supervisor_acc;
    out.runtime = AgentRuntime::Imp(ImpAgentSpec {
        bundle: target_entry
            .config
            .runtime
            .as_imp()
            .and_then(|i| i.bundle.clone())
            .or_else(|| target_entry.discovered_bundle.clone()),
        layers: target_entry.config.runtime.as_imp().map(|i| i.layers.clone()).unwrap_or_default(),
        binary: out.binary.clone(),
        config: merged_cfg.as_object().cloned().unwrap_or_default(),
        legacy_stack,
    });
    out.config = merged_cfg;
    Ok(out)
}
