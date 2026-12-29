//! Crate-private plugin manifest disk loading, tolerant discovery, host/group config
//! application, dynamic schema merging, widget-action target checks, and emit validation.

use super::config::{
    fold_lex_path, format_config_parse_err, load_config_json, resolve_config_path, resolve_path,
    try_load_config_section,
};
use super::stack::{
    dedup_pane_decls, discover_colocated_panes, discover_colocated_themes,
    discover_colocated_windows,
};
use impromptu_core::emit::EmitRouter;
use impromptu_core::pkg::runtime::{
    manifest_declares_store_scope, parse_config_str, reject_legacy_plugin_config_keys,
};
use impromptu_core::plugin::inproc::lookup_builtin_plugin;
use impromptu_core::plugin::manifest::{
    is_plugin_name_enabled_in_config, is_spec_enabled_in_config,
    merge_scoped_plugin_config_stripping_enabled, resolve_spec_group_configs,
};
use impromptu_core::plugin::{
    parse_plugin_manifest_str, plugin_spec_from_manifest_toml, resolve_theme_descriptor_with,
    validate_plugin_name, CallbackDecl, Capability, CapabilitySet, EmitMsg, GroupConfigEntry,
    HostContext, LayoutDecl, PluginPolicyConfig, PluginSpec, PluginsConfig, ThemeDecl, ThemeMode,
    WidgetActionError, WidgetDescriptor, RESERVED_PLUGINS_TABLE_KEYS,
};
use impromptu_core::Event;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Single diagnostic issue captured during tolerant plugin discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDiscoveryIssue {
    pub code: String,
    pub path: Option<PathBuf>,
    pub message: String,
}

/// Discovered plugins (`(spec, enabled, source)`) plus non-fatal discovery/contract issues.
#[derive(Debug, Default)]
pub struct PluginDiscoveryReport {
    pub plugins: Vec<(PluginSpec, bool, String)>,
    pub issues: Vec<PluginDiscoveryIssue>,
    pub warnings: Vec<String>,
}

/// Returns `true` when `name` matches a Store backend plugin (`store`, `*_store`, `*-store`).
pub(crate) fn is_store_backend_plugin(name: &str) -> bool {
    let t = name.trim();
    t == "store" || t.ends_with("_store") || t.ends_with("-store")
}

/// Deep-merges `overlay` onto `base` (recursive JSON object merge; scalars and arrays replace).
fn merge_config_overlay(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(dst), Value::Object(src)) => {
            for (k, v) in src {
                match dst.get_mut(&k) {
                    Some(slot) => merge_config_overlay(slot, v),
                    None => {
                        dst.insert(k, v);
                    }
                }
            }
        }
        (dst, src) => *dst = src,
    }
}

fn is_dynamic_json_schema(val: &Value) -> bool {
    val.as_object().is_some_and(|obj| {
        obj.contains_key("properties")
            || obj.contains_key("x-section")
            || obj.contains_key("x-sections")
            || obj.contains_key("additionalProperties")
            || obj.get("type").and_then(Value::as_str) == Some("object")
    })
}

pub(crate) fn merge_json_schema_properties(manifest: &mut Value, dynamic: &Value) {
    let (Some(man_obj), Some(dyn_props)) = (
        manifest.as_object_mut(),
        dynamic.get("properties").and_then(Value::as_object),
    ) else {
        return;
    };
    let entry = man_obj.entry("properties").or_insert_with(|| Value::Object(Map::new()));
    if let Some(man_props) = entry.as_object_mut() {
        for (k, v) in dyn_props {
            man_props.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
}

pub(crate) fn merge_dynamic_config_schema(spec: &mut PluginSpec, dynamic: &Value) {
    if let Some(ref mut man_schema) = spec.config_schema {
        merge_json_schema_properties(man_schema, dynamic);
        return;
    }
    let has_group_schema = spec.groups.iter().any(|g| g.config_schema.is_some());
    if !has_group_schema {
        spec.config_schema = Some(dynamic.clone());
        return;
    }
    if !is_dynamic_json_schema(dynamic) {
        return;
    }
    let dyn_sec =
        dynamic.get("x-section").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    for g in &mut spec.groups {
        let default_gsec = format!("plugins.{}", g.name);
        if let Some(ref mut gs) = g.config_schema {
            let gsec = gs
                .get("x-section")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&default_gsec);
            let target_matches = match dyn_sec {
                Some(ds) => ds == gsec,
                None => g.name == spec.name,
            };
            if target_matches {
                merge_json_schema_properties(gs, dynamic);
                return;
            }
        }
    }
    spec.config_schema = Some(dynamic.clone());
}

fn load_config_root_with_overlay(
    base_path: Option<&Path>,
    overlay_path: Option<&Path>,
) -> (Option<Map<String, Value>>, Option<String>) {
    let base_existing = base_path.filter(|p| p.exists());
    let overlay_existing = overlay_path.filter(|p| p.exists() && base_existing != Some(*p));
    if base_existing.is_none() && overlay_existing.is_none() {
        return (None, None);
    }
    let mut merged = Value::Object(Map::new());
    for p in [base_existing, overlay_existing].into_iter().flatten() {
        match load_config_json(p) {
            Ok(v) => {
                if v.is_object() {
                    merge_config_overlay(&mut merged, v);
                } else {
                    return (
                        None,
                        Some(format!("config file {} must contain a top-level table", p.display())),
                    );
                }
            }
            Err(e) => return (None, Some(e)),
        }
    }
    (merged.as_object().cloned(), None)
}

pub(crate) fn apply_host_and_config(
    specs: &mut [PluginSpec],
    host: &HostContext,
    plugin_configs: &BTreeMap<String, Value>,
) {
    apply_host_config_and_groups_with_overlay(specs, host, None, plugin_configs, &BTreeMap::new());
}

pub(crate) fn apply_host_config_and_groups_with_overlay(
    specs: &mut [PluginSpec],
    host: &HostContext,
    overlay_cfg: Option<&Path>,
    plugin_configs: &BTreeMap<String, Value>,
    group_overrides: &BTreeMap<String, GroupConfigEntry>,
) {
    let (file_root, file_err) =
        load_config_root_with_overlay(host.config_path.as_deref(), overlay_cfg);
    let store_alias = host
        .store_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains(':'));
    for spec in specs {
        spec.host = host.clone();
        let scope = spec.effective_scope();
        let mut merged = if scope.eq_ignore_ascii_case("store") {
            Value::Null
        } else {
            file_root
                .as_ref()
                .and_then(|root| root.get(&spec.name))
                .cloned()
                .unwrap_or(Value::Null)
        };
        merge_scoped_plugin_config_stripping_enabled(
            &mut merged,
            file_root.as_ref(),
            scope,
            &spec.name,
            host.role.as_deref(),
            store_alias,
        );
        if let Some(extra) = plugin_configs.get(&spec.name) {
            match (&mut merged, extra) {
                (Value::Object(dst), Value::Object(src)) => {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
                (_, v) if !v.is_null() => merged = v.clone(),
                _ => {}
            }
        }
        spec.config = merged;
        if let Some(ref e) = file_err {
            if !spec.groups.is_empty() {
                spec.group_config_error = Some(e.clone());
                continue;
            }
        }
        match resolve_spec_group_configs(
            spec,
            file_root.as_ref(),
            host.role.as_deref(),
            store_alias,
            group_overrides,
        ) {
            Ok(gc) => {
                spec.group_configs = gc;
                spec.group_config_error = None;
            }
            Err(e) => {
                spec.group_configs.clear();
                spec.group_config_error = Some(e);
            }
        }
    }
}

fn resolve_entry_path(raw: &str, cfg_dir: Option<&Path>) -> Option<PathBuf> {
    let p = resolve_path(raw)?;
    if p.is_relative() {
        if let Some(base) = cfg_dir {
            let joined = base.join(&p);
            if joined.exists() {
                return Some(joined);
            }
        }
    }
    Some(p)
}

fn discover_colocated_skills(root_dir: &Path) -> Vec<PathBuf> {
    let skills_dir = root_dir.join("skills");
    if !skills_dir.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&skills_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            let sm = p.join("SKILL.md");
            if p.is_dir() && sm.is_file() {
                if let Ok(folded) = fold_lex_path(&sm, Some(root_dir)) {
                    out.push(folded);
                }
            }
        }
    }
    out.sort();
    out
}

fn attach_and_confine_manifest_assets(
    spec: &mut PluginSpec,
    manifest_val: &Value,
) -> Result<(), String> {
    let root_dir = spec.root_dir.clone();
    if let Some(rel) =
        manifest_val.get("cwd").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    {
        spec.cwd = fold_lex_path(Path::new(rel), Some(&root_dir))?;
    }
    // Check raw manifest `skills` paths directly against `root_dir` before folding parsed paths so
    // both escaping symlinks and relative-root `..` traversals fail closed independently of `core`.
    if let Some(raw_skills) = manifest_val.get("skills").and_then(Value::as_array) {
        for item in raw_skills {
            let raw = item
                .as_str()
                .or_else(|| item.as_object().and_then(|o| o.get("path")).and_then(Value::as_str));
            if let Some(rel) = raw.map(str::trim).filter(|s| !s.is_empty()) {
                fold_lex_path(Path::new(rel), Some(&root_dir))?;
            }
        }
    }
    let mut seen_skill_paths = BTreeSet::new();
    let mut confined_skill_paths = Vec::with_capacity(spec.skill_paths.len());
    for p in spec.skill_paths.drain(..) {
        let abs = fold_lex_path(&p, Some(&root_dir))?;
        if seen_skill_paths.insert(abs.clone()) {
            confined_skill_paths.push(abs);
        }
    }
    for s in &mut spec.skills {
        if let Some(raw) = s.path.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
            let abs = fold_lex_path(Path::new(raw), Some(&root_dir))?;
            seen_skill_paths.insert(abs.clone());
            s.path = Some(abs.display().to_string());
        }
    }
    for p in discover_colocated_skills(&root_dir) {
        if seen_skill_paths.insert(p.clone()) {
            confined_skill_paths.push(p);
        }
    }
    spec.skill_paths = confined_skill_paths;

    let primary_widgets = std::mem::take(&mut spec.widgets).into_iter().map(|w| {
        let abs = w
            .entry
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|raw| fold_lex_path(Path::new(raw), Some(&root_dir)).ok());
        (w, abs)
    });
    let secondary_widgets = discover_colocated_panes(&root_dir, fold_lex_path)?;
    spec.widgets = dedup_pane_decls(primary_widgets, secondary_widgets);

    let mut seen_layouts: BTreeSet<String> =
        spec.layouts.iter().map(|l| l.name.clone()).collect();
    let mut seen_layout_paths: BTreeSet<PathBuf> = spec
        .layouts
        .iter()
        .filter_map(|l| fold_lex_path(Path::new(l.path.trim()), Some(&root_dir)).ok())
        .collect();
    for (name, rel_path, abs_path) in discover_colocated_windows(&root_dir, fold_lex_path) {
        if !seen_layout_paths.contains(&abs_path) && seen_layouts.insert(name.clone()) {
            seen_layout_paths.insert(abs_path);
            spec.layouts.push(LayoutDecl { name, path: rel_path });
        }
    }

    let mut seen_theme_ids = BTreeSet::new();
    let mut seen_theme_paths = BTreeSet::new();
    for decl in &spec.themes {
        let desc = resolve_theme_descriptor_with(&spec.name, &root_dir, decl, fold_lex_path)?;
        seen_theme_ids.insert(decl.id.clone());
        seen_theme_paths.insert(PathBuf::from(desc.entry));
    }
    for (id, rel_path, abs_path) in discover_colocated_themes(&root_dir, fold_lex_path) {
        if !seen_theme_paths.contains(&abs_path) && seen_theme_ids.insert(id.clone()) {
            let decl = ThemeDecl {
                id,
                title: None,
                description: None,
                entry: rel_path,
                mode: ThemeMode::Both,
            };
            if resolve_theme_descriptor_with(&spec.name, &root_dir, &decl, fold_lex_path).is_ok() {
                seen_theme_paths.insert(abs_path);
                spec.themes.push(decl);
            }
        }
    }
    Ok(())
}

fn parse_plugin_manifest_entry_with_default_grant(
    entry_path: &Path,
    policies: &BTreeMap<String, PluginPolicyConfig>,
    default_grant_manifest: bool,
) -> Result<(PluginSpec, bool), String> {
    let (root_dir, manifest_path) = if entry_path.is_dir() {
        (entry_path.to_path_buf(), entry_path.join("plugin.toml"))
    } else {
        if entry_path.file_name().and_then(|s| s.to_str()) != Some("plugin.toml") {
            return Err(format!(
                "plugin path '{}' must be a directory or plugin.toml file",
                entry_path.display()
            ));
        }
        let dir = entry_path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        (dir, entry_path.to_path_buf())
    };
    if !manifest_path.is_file() {
        return Err(format!("missing plugin manifest: {}", manifest_path.display()));
    }
    let raw_toml = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    let val = parse_config_str(Some("toml"), &raw_toml)
        .map_err(|e| format_config_parse_err(&manifest_path, e))?;
    let dir_name = root_dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin").to_string();
    let raw_name = val.get("name").and_then(Value::as_str).unwrap_or(&dir_name);
    let eff_policy = validate_plugin_name(raw_name)
        .ok()
        .and_then(|name| policies.get(&name).cloned())
        .unwrap_or_else(|| PluginPolicyConfig {
            grant_manifest: default_grant_manifest,
            ..Default::default()
        });
    let (mut spec, enabled) =
        parse_plugin_manifest_str(&dir_name, &root_dir, &raw_toml, Some(&eff_policy))?;
    attach_and_confine_manifest_assets(&mut spec, &val)?;
    Ok((spec, enabled))
}

fn load_policies_from_config_with_overlay(
    cfg_path: Option<&Path>,
    overlay_cfg_path: Option<&Path>,
) -> Result<BTreeMap<String, PluginPolicyConfig>, String> {
    let base_cfg = resolve_config_path(cfg_path).filter(|p| p.exists());
    let overlay_cfg = overlay_cfg_path.filter(|p| p.exists() && base_cfg.as_deref() != Some(*p));
    if overlay_cfg.is_none() {
        let Some(cfg) = base_cfg else {
            return Ok(BTreeMap::new());
        };
        let root_val = load_config_json(&cfg)?;
        if let Some(root_obj) = root_val.as_object() {
            reject_legacy_plugin_config_keys(root_obj, Some(&cfg))?;
        }
        let section: PluginsConfig = try_load_config_section(&cfg, "plugins")?;
        return section.parse_policies();
    }
    let mut merged = Value::Object(Map::new());
    if let Some(ref cfg) = base_cfg {
        let v = load_config_json(cfg)?;
        if let Some(obj) = v.as_object() {
            reject_legacy_plugin_config_keys(obj, Some(cfg))?;
        }
        merge_config_overlay(&mut merged, v);
    }
    if let Some(ov) = overlay_cfg {
        let v = load_config_json(ov)?;
        if let Some(obj) = v.as_object() {
            reject_legacy_plugin_config_keys(obj, Some(ov))?;
        }
        merge_config_overlay(&mut merged, v);
    }
    let section: PluginsConfig = match merged.as_object().and_then(|o| o.get("plugins")) {
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [plugins] config section: {e}"))?,
        None => PluginsConfig::default(),
    };
    section.parse_policies()
}

pub(crate) fn load_spec_from_path(
    path: &Path,
    cfg_path: Option<&Path>,
) -> Result<PluginSpec, String> {
    load_spec_from_path_with_overlay(path, cfg_path, None, false)
}

pub(crate) fn load_spec_from_path_with_overlay(
    path: &Path,
    cfg_path: Option<&Path>,
    overlay_cfg_path: Option<&Path>,
    default_grant_manifest: bool,
) -> Result<PluginSpec, String> {
    let policies = load_policies_from_config_with_overlay(cfg_path, overlay_cfg_path)?;
    let (spec, _) =
        parse_plugin_manifest_entry_with_default_grant(path, &policies, default_grant_manifest)?;
    Ok(spec)
}

fn collect_config_plugins(
    cfg_path: Option<&Path>,
    report: &mut PluginDiscoveryReport,
    seen_names: &mut BTreeSet<String>,
    seen_roots: &mut BTreeSet<PathBuf>,
) -> (BTreeMap<String, PluginPolicyConfig>, Option<PathBuf>) {
    let mut cfg_policies = BTreeMap::new();
    let mut cfg_resolved: Option<PathBuf> = None;
    if let Some(cfg) = resolve_config_path(cfg_path).filter(|p| p.exists()) {
        cfg_resolved = Some(cfg.clone());
        let legacy_err = load_config_json(&cfg)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .and_then(|obj| reject_legacy_plugin_config_keys(&obj, Some(&cfg)).err());
        if let Some(e) = legacy_err {
            report.issues.push(PluginDiscoveryIssue {
                code: "plugins_config_invalid".into(),
                path: Some(cfg),
                message: e,
            });
            return (cfg_policies, cfg_resolved);
        }
        match try_load_config_section::<PluginsConfig>(&cfg, "plugins")
            .and_then(|section| section.parse_policies().map(|p| (section.paths, p)))
        {
            Ok((paths, policies)) => {
                cfg_policies = policies;
                let cfg_dir = cfg.parent();
                for raw in &paths {
                    let Some(p) = resolve_entry_path(raw, cfg_dir) else {
                        report.issues.push(PluginDiscoveryIssue {
                            code: "plugin_path_invalid".into(),
                            path: Some(cfg.clone()),
                            message: format!("invalid plugin path '{raw}'"),
                        });
                        continue;
                    };
                    match parse_plugin_manifest_entry_with_default_grant(&p, &cfg_policies, false) {
                        Ok((spec, enabled)) => {
                            if !seen_names.insert(spec.name.clone()) {
                                report.issues.push(PluginDiscoveryIssue {
                                    code: "duplicate_plugin_name".into(),
                                    path: Some(p),
                                    message: format!("duplicate plugin name '{}'", spec.name),
                                });
                                continue;
                            }
                            let canon = std::fs::canonicalize(&spec.root_dir)
                                .unwrap_or_else(|_| spec.root_dir.clone());
                            seen_roots.insert(canon);
                            report.plugins.push((spec, enabled, "config".to_string()));
                        }
                        Err(e) => {
                            report.issues.push(PluginDiscoveryIssue {
                                code: "plugin_manifest_invalid".into(),
                                path: Some(p),
                                message: e,
                            });
                        }
                    }
                }
            }
            Err(e) => {
                report.issues.push(PluginDiscoveryIssue {
                    code: "plugins_config_invalid".into(),
                    path: Some(cfg),
                    message: e,
                });
            }
        }
    }
    (cfg_policies, cfg_resolved)
}

fn collect_root_and_builtin_plugins(
    roots: &[PathBuf],
    builtin_roots: &[PathBuf],
    cfg_policies: &BTreeMap<String, PluginPolicyConfig>,
    report: &mut PluginDiscoveryReport,
    seen_names: &mut BTreeSet<String>,
    seen_roots: &mut BTreeSet<PathBuf>,
) {
    for (root_list, source_label, is_builtin) in
        [(roots, "root", false), (builtin_roots, "builtin", true)]
    {
        for root in root_list {
            let manifest_ok =
                if root.is_dir() { root.join("plugin.toml").is_file() } else { root.is_file() };
            if !manifest_ok {
                continue;
            }
            match parse_plugin_manifest_entry_with_default_grant(root, cfg_policies, is_builtin) {
                Ok((spec, mut enabled)) => {
                    let canon = std::fs::canonicalize(&spec.root_dir)
                        .unwrap_or_else(|_| spec.root_dir.clone());
                    if seen_names.contains(&spec.name) || seen_roots.contains(&canon) {
                        continue;
                    }
                    if is_builtin {
                        enabled =
                            cfg_policies.get(&spec.name).and_then(|p| p.enabled).unwrap_or(true);
                    }
                    seen_names.insert(spec.name.clone());
                    seen_roots.insert(canon);
                    report.plugins.push((spec, enabled, source_label.to_string()));
                }
                Err(e) => {
                    report.issues.push(PluginDiscoveryIssue {
                        code: "plugin_manifest_invalid".into(),
                        path: Some(root.clone()),
                        message: e,
                    });
                }
            }
        }
    }
}

fn collect_enabled_builtin_registry_plugins(
    cfg_policies: &BTreeMap<String, PluginPolicyConfig>,
    report: &mut PluginDiscoveryReport,
    seen_names: &mut BTreeSet<String>,
) {
    for (name, policy) in cfg_policies {
        if policy.enabled != Some(true) || seen_names.contains(name) {
            continue;
        }
        let Some(entry) = lookup_builtin_plugin(name) else {
            continue;
        };
        let Some(manifest_toml) = entry.manifest_toml else {
            continue;
        };
        match plugin_spec_from_manifest_toml(name, manifest_toml, PathBuf::new(), policy) {
            Ok(spec) => {
                seen_names.insert(spec.name.clone());
                report.plugins.push((spec, true, "builtin".to_string()));
            }
            Err(e) => {
                report.issues.push(PluginDiscoveryIssue {
                    code: "plugin_manifest_invalid".into(),
                    path: None,
                    message: e,
                });
            }
        }
    }
}

fn apply_host_config_to_plugins(cfg: &Path, report: &mut PluginDiscoveryReport) {
    let root_obj = load_config_json(cfg).ok().and_then(|v| v.as_object().cloned());
    for (spec, enabled, _) in &mut report.plugins {
        let host = HostContext {
            config_path: Some(cfg.to_path_buf()),
            cwd: std::env::current_dir().ok(),
            ..spec.host.clone()
        };
        apply_host_and_config(std::slice::from_mut(spec), &host, &BTreeMap::new());
        if let Some(err) = spec.group_config_error.clone() {
            report.issues.push(PluginDiscoveryIssue {
                code: "plugin_group_config_invalid".into(),
                path: Some(cfg.to_path_buf()),
                message: err,
            });
        } else {
            *enabled =
                is_spec_enabled_in_config(spec, root_obj.as_ref(), host.role.as_deref(), None);
        }
    }
}

pub(crate) fn discover_config_and_root_plugins_tolerant(
    cfg_path: Option<&Path>,
    roots: &[PathBuf],
) -> PluginDiscoveryReport {
    discover_config_root_and_builtin_plugins_tolerant(cfg_path, roots, &[])
}

pub(crate) fn discover_config_root_and_builtin_plugins_tolerant(
    cfg_path: Option<&Path>,
    roots: &[PathBuf],
    builtin_roots: &[PathBuf],
) -> PluginDiscoveryReport {
    let mut report = PluginDiscoveryReport::default();
    let mut seen_names = BTreeSet::new();
    let mut seen_roots = BTreeSet::new();
    let (cfg_policies, cfg_resolved) =
        collect_config_plugins(cfg_path, &mut report, &mut seen_names, &mut seen_roots);
    collect_root_and_builtin_plugins(
        roots,
        builtin_roots,
        &cfg_policies,
        &mut report,
        &mut seen_names,
        &mut seen_roots,
    );
    collect_enabled_builtin_registry_plugins(&cfg_policies, &mut report, &mut seen_names);
    if let Some(ref cfg) = cfg_resolved {
        apply_host_config_to_plugins(cfg, &mut report);
    }
    report
}

/// Collects group/plugin names disabled in `root` for `scope` (`"agent"` or `"store"`).
pub(crate) fn collect_disabled_group_names(
    root: Option<&Map<String, Value>>,
    scope: &str,
) -> BTreeSet<String> {
    let mut candidates = BTreeSet::new();
    let Some(root) = root else {
        return candidates;
    };
    if let Some(t) = root.get("plugins").and_then(Value::as_object) {
        if let Some(arr) = t.get("disabled").and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    candidates.insert(s.to_string());
                }
            }
        }
        for k in t.keys() {
            if !RESERVED_PLUGINS_TABLE_KEYS.contains(&k.as_str()) {
                candidates.insert(k.clone());
            }
        }
    }
    if !scope.eq_ignore_ascii_case("store") {
        for (k, v) in root {
            if !matches!(k.as_str(), "plugins" | "store" | "stores" | "roles")
                && v.get("enabled").and_then(Value::as_bool) == Some(false)
            {
                candidates.insert(k.clone());
            }
        }
    }
    candidates
        .into_iter()
        .filter(|name| {
            !is_plugin_name_enabled_in_config(Some(root), scope, name, true, None, None)
        })
        .collect()
}

fn normalize_store_scope_spec(spec: &mut PluginSpec) {
    if spec.is_store_scope() {
        return;
    }
    let orig_scope = spec.scope.clone();
    for g in &mut spec.groups {
        if g.scope.is_none() {
            g.scope = Some(g.effective_scope(orig_scope.as_deref()).to_string());
        }
    }
    spec.scope = Some("store".to_string());
    let store_cbs: Vec<CallbackDecl> = spec
        .groups
        .iter()
        .filter(|g| g.effective_scope(Some("store")) == "store")
        .flat_map(|g| g.callbacks.iter().cloned())
        .collect();
    let non_store_cbs: Vec<CallbackDecl> = spec
        .groups
        .iter()
        .filter(|g| g.effective_scope(Some("store")) != "store")
        .flat_map(|g| g.callbacks.iter().cloned())
        .collect();
    spec.callbacks.retain(|cb| {
        let in_non_store = non_store_cbs
            .iter()
            .any(|n| n.pattern == cb.pattern && n.mode == cb.mode && n.command == cb.command);
        let in_store = store_cbs
            .iter()
            .any(|s| s.pattern == cb.pattern && s.mode == cb.mode && s.command == cb.command);
        !in_non_store || in_store
    });
    for cb in store_cbs {
        if !spec
            .callbacks
            .iter()
            .any(|e| e.pattern == cb.pattern && e.mode == cb.mode && e.command == cb.command)
        {
            spec.callbacks.push(cb);
        }
    }
}

pub(crate) fn load_store_plugins_with_disabled(
    cfg_path: Option<&Path>,
) -> Result<(Vec<PluginSpec>, BTreeSet<String>), String> {
    let Some(cfg) = resolve_config_path(cfg_path).filter(|p| p.exists()) else {
        return Ok((Vec::new(), BTreeSet::new()));
    };
    let root_val = load_config_json(&cfg)?;
    let root_obj = root_val.as_object();
    if let Some(obj) = root_obj {
        reject_legacy_plugin_config_keys(obj, Some(&cfg))?;
    }
    let section: PluginsConfig = try_load_config_section(&cfg, "plugins")?;
    let policies = section.parse_policies()?;
    let mut disabled = collect_disabled_group_names(root_obj, "store");
    let cfg_dir = cfg.parent();
    let host = HostContext {
        config_path: Some(cfg.clone()),
        cwd: std::env::current_dir().ok(),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    let mut push_spec = |mut spec: PluginSpec, seen: &mut BTreeSet<String>| -> Result<(), String> {
        if !spec.is_store_oop_eligible() || is_store_backend_plugin(&spec.name) {
            return Ok(());
        }
        normalize_store_scope_spec(&mut spec);
        apply_host_and_config(std::slice::from_mut(&mut spec), &host, &BTreeMap::new());
        if let Some(err) = spec.group_config_error.clone() {
            return Err(err);
        }
        if !is_spec_enabled_in_config(&spec, root_obj, None, None) {
            disabled.insert(spec.name.clone());
            return Ok(());
        }
        disabled.remove(&spec.name);
        if !seen.insert(spec.name.clone()) {
            return Err(format!("duplicate store plugin name '{}'", spec.name));
        }
        out.push(spec);
        Ok(())
    };
    for raw in &section.paths {
        let Some(p) = resolve_entry_path(raw, cfg_dir) else {
            continue;
        };
        let manifest_path = if p.is_dir() { p.join("plugin.toml") } else { p.clone() };
        let Ok(raw_toml) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        if !manifest_declares_store_scope(&raw_toml) {
            continue;
        }
        let (spec, _) = parse_plugin_manifest_entry_with_default_grant(&p, &policies, false)?;
        push_spec(spec, &mut seen_names)?;
    }
    for (name, policy) in &policies {
        if policy.enabled != Some(true) || seen_names.contains(name) {
            continue;
        }
        let Some(entry) = lookup_builtin_plugin(name) else {
            continue;
        };
        let Some(manifest_toml) = entry.manifest_toml else {
            continue;
        };
        if !manifest_declares_store_scope(manifest_toml) {
            continue;
        }
        let spec = plugin_spec_from_manifest_toml(name, manifest_toml, PathBuf::new(), policy)?;
        push_spec(spec, &mut seen_names)?;
    }
    Ok((out, disabled))
}

pub(crate) fn validate_widget_action_target(
    spec: &PluginSpec,
    extra_widgets: &[WidgetDescriptor],
    widget_kind: &str,
    enforce_allow: bool,
) -> Result<(), WidgetActionError> {
    let plugin = &spec.name;
    if enforce_allow && !spec.allowed.allows(Capability::Widgets) {
        return Err(WidgetActionError::Forbidden(format!(
            "capability 'widgets' is not granted for plugin '{plugin}'"
        )));
    }
    let has_widget = spec.widgets.iter().any(|w| w.kind == widget_kind)
        || extra_widgets.iter().any(|w| w.kind == widget_kind);
    if !has_widget {
        return Err(WidgetActionError::NotFound(format!(
            "widget '{plugin}:{widget_kind}' not found"
        )));
    }
    if spec.cmd.is_empty() {
        return Err(WidgetActionError::BadRequest(format!(
            "plugin '{plugin}' has no cmd to handle widget_action"
        )));
    }
    Ok(())
}

pub(crate) fn validate_emit_msg(
    allowed: &CapabilitySet,
    emit_allow: &[String],
    mut msg: EmitMsg,
) -> Result<(Event, Vec<String>), String> {
    let mut targets = Vec::with_capacity(msg.targets.len());
    for raw in std::mem::take(&mut msg.targets) {
        let t = raw.trim();
        if t.is_empty() {
            return Err("emit target must not be empty".into());
        }
        targets.push(t.to_string());
    }
    if !allowed.allows(Capability::EventsEmit) {
        return Err("capability 'events.emit' is not granted".into());
    }
    let ev = msg.into_event()?;
    if !emit_allow.is_empty()
        && !emit_allow.iter().any(|k| {
            k == "*"
                || k == &ev.kind
                || (k.ends_with(".*") && ev.kind.starts_with(&k[..k.len() - 1]))
        })
    {
        return Err(format!("emit event kind '{}' is not in emit_allow", ev.kind));
    }
    if ev.kind == "store.commit.apply" {
        return Err("event 'store.commit.apply' cannot be emitted via host/emit".into());
    }
    Ok((ev, targets))
}

pub(crate) async fn dispatch_validated_emit_targets<F>(
    ev: Event,
    targets: &[String],
    emit_router: Option<&Arc<EmitRouter>>,
    push_self: F,
) -> Result<(), String>
where
    F: FnOnce(Event),
{
    if targets.is_empty() {
        push_self(ev);
        return Ok(());
    }
    let refs: Vec<&str> = targets.iter().map(String::as_str).collect();
    match emit_router {
        Some(r) if targets.iter().all(|t| t == "self") && !r.has_live() => {
            push_self(ev);
            Ok(())
        }
        Some(r) => r.emit(ev, Some(&refs), 0, None, None).await.map(|_| ()),
        None if targets.iter().all(|t| t == "self") => {
            push_self(ev);
            Ok(())
        }
        None => Err(format!("emit router unavailable for target(s): {}", targets.join(", "))),
    }
}
