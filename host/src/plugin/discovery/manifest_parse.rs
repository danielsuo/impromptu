use super::assets::{
    collect_manifest_layouts, collect_manifest_skills, collect_manifest_themes,
    collect_manifest_widgets, resolve_entry_path, resolve_layout_descriptor,
    resolve_widget_descriptor,
};
use super::super::manifest::{
    validate_callback_decl, validate_manifest_commands, validate_manifest_objects,
    validate_manifest_tables, validate_plugin_name, CmdField, PluginManifest,
};
use super::super::{
    validate_rpc_version, CapabilitySet, PluginPolicyConfig, PluginSpec, PluginsConfig,
    CORE_PLUGIN_RPC_VERSION,
};
use crate::config::{fold_lex_path, resolve_config_path, try_load_config, try_load_config_section};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct ManifestSeedHints {
    default_enabled: Option<bool>,
}

fn parse_plugin_manifest_with_dir(
    root_dir: PathBuf,
    raw_name_fallback: &str,
    manifest: PluginManifest,
    default_enabled_hint: Option<bool>,
    policies: &BTreeMap<String, PluginPolicyConfig>,
    scan_colocated: bool,
    default_grant_manifest: bool,
) -> Result<(PluginSpec, bool), String> {
    let raw_name = manifest.name.as_deref().unwrap_or(raw_name_fallback);
    let name = validate_plugin_name(raw_name)?;
    let policy = policies.get(&name).cloned().unwrap_or_else(|| PluginPolicyConfig {
        grant_manifest: default_grant_manifest,
        ..Default::default()
    });
    let spec =
        plugin_spec_from_manifest_with_colocated(&name, manifest, root_dir, &policy, scan_colocated)?;
    let config_enabled = policy.enabled.unwrap_or_else(|| default_enabled_hint.unwrap_or(true));
    Ok((spec, config_enabled))
}

pub fn plugin_spec_from_manifest(
    name: &str,
    manifest: PluginManifest,
    root_dir: PathBuf,
    policy: &PluginPolicyConfig,
) -> Result<PluginSpec, String> {
    plugin_spec_from_manifest_with_colocated(name, manifest, root_dir, policy, false)
}


struct EffectiveManifestPolicy {
    allowed: CapabilitySet,
    allow_in_subagent: bool,
    emit_allow: Vec<String>,
    tables_allow: Vec<String>,
    read_tables: Vec<String>,
    write_tables: Vec<String>,
}

fn resolve_manifest_policy(
    manifest: &PluginManifest,
    policy: &PluginPolicyConfig,
) -> Result<EffectiveManifestPolicy, String> {
    let mc = &manifest.capabilities;
    let effective_allow: Vec<&str> = match &policy.allow {
        Some(explicit) => explicit.iter().map(String::as_str).collect(),
        None if policy.grant_manifest => mc.allow.iter().map(String::as_str).collect(),
        None => Vec::new(),
    };
    let effective_emit_allow = match &policy.emit_allow {
        Some(explicit) => explicit.clone(),
        None if policy.grant_manifest => mc.emit_allow.clone(),
        None => Vec::new(),
    };
    let effective_tables_allow = match &policy.tables_allow {
        Some(explicit) => explicit.clone(),
        None if policy.grant_manifest => mc.tables_allow.clone(),
        None => Vec::new(),
    };
    let effective_read_tables = match &policy.read_tables {
        Some(explicit) => explicit.clone(),
        None if policy.grant_manifest => mc.read_tables.clone(),
        None => Vec::new(),
    };
    let effective_write_tables = match &policy.write_tables {
        Some(explicit) => explicit.clone(),
        None if policy.grant_manifest => mc.write_tables.clone(),
        None => Vec::new(),
    };
    let allow_in_subagent =
        policy.allow_in_subagent.unwrap_or(policy.grant_manifest && mc.allow_in_subagent);
    Ok(EffectiveManifestPolicy {
        allowed: CapabilitySet::from_strings(effective_allow)?,
        allow_in_subagent,
        emit_allow: effective_emit_allow,
        tables_allow: effective_tables_allow,
        read_tables: effective_read_tables,
        write_tables: effective_write_tables,
    })
}

fn parse_manifest_scope(name: &str, raw: Option<&str>) -> Result<Option<String>, String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s.to_ascii_lowercase().as_str() {
            "agent" => Ok("agent".to_string()),
            "store" => Ok("store".to_string()),
            other => Err(format!(
                "invalid scope '{other}' in plugin '{name}' (expected 'agent' or 'store')"
            )),
        })
        .transpose()
}

pub(super) fn plugin_spec_from_manifest_with_colocated(
    name: &str,
    manifest: PluginManifest,
    root_dir: PathBuf,
    policy: &PluginPolicyConfig,
    scan_colocated: bool,
) -> Result<PluginSpec, String> {
    let name = validate_plugin_name(name)?;
    let eff = resolve_manifest_policy(&manifest, policy)?;
    let (cmd, cmd_overridden) = if let Some(ref override_cmd) = policy.cmd {
        let v = override_cmd.clone().into_vec();
        if v.is_empty() {
            return Err(format!("invalid [plugins.{name}].cmd: must not be empty"));
        }
        (v, true)
    } else {
        let mut cmd = manifest.cmd.map(CmdField::into_vec).unwrap_or_default();
        cmd.extend(manifest.args);
        (cmd, false)
    };
    let cwd = match manifest.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(rel) => fold_lex_path(Path::new(rel), Some(&root_dir))?,
        None => root_dir.clone(),
    };
    let mut env = manifest.env;
    env.extend(policy.env.clone());
    let mut callbacks = manifest.callbacks;
    callbacks.extend(manifest.events);
    for cb in &callbacks {
        validate_callback_decl(cb)?;
    }

    let (skill_paths, skills) = if scan_colocated || !manifest.skills.is_empty() {
        collect_manifest_skills(&root_dir, manifest.skills)?
    } else {
        (Vec::new(), Vec::new())
    };
    let widgets = if scan_colocated || !manifest.widgets.is_empty() {
        collect_manifest_widgets(&root_dir, manifest.widgets)?
    } else {
        Vec::new()
    };
    let layouts = if scan_colocated || !manifest.layouts.is_empty() {
        collect_manifest_layouts(&root_dir, manifest.layouts)?
    } else {
        Vec::new()
    };
    let themes = if scan_colocated || !manifest.themes.is_empty() {
        collect_manifest_themes(&name, &root_dir, manifest.themes)?
    } else {
        Vec::new()
    };
    let rpc_version = manifest.rpc_version.unwrap_or(CORE_PLUGIN_RPC_VERSION);
    validate_rpc_version(&name, rpc_version)?;
    for (contract, ver) in &manifest.contracts {
        if *ver != CORE_PLUGIN_RPC_VERSION {
            return Err(format!(
                "plugin '{name}' contract '{contract}' requires rpc_version={ver}, but host provides rpc_version={CORE_PLUGIN_RPC_VERSION}"
            ));
        }
    }
    let (tables, table_access) = validate_manifest_tables(&name, manifest.tables)?;
    validate_manifest_commands(&name, &manifest.commands)?;
    validate_manifest_objects(&name, &manifest.objects)?;
    let scope = parse_manifest_scope(&name, manifest.scope.as_deref())?;

    let groups = super::super::manifest::validate_manifest_groups(&name, &manifest.groups)?;
    let eff_scope = if scope.as_deref() == Some("store") { "store" } else { "agent" };
    for g in &groups {
        if g.effective_scope(scope.as_deref()) == eff_scope {
            for cb in &g.callbacks {
                if !callbacks
                    .iter()
                    .any(|e| e.pattern == cb.pattern && e.mode == cb.mode && e.command == cb.command)
                {
                    callbacks.push(cb.clone());
                }
            }
        }
    }

    Ok(PluginSpec {
        name,
        version: manifest.version,
        description: manifest.description,
        scope,
        kind: manifest.kind,
        default_enabled: manifest.default_enabled,
        pinned: manifest.pinned,
        rpc_version,
        contracts: manifest.contracts,
        root_dir,
        cmd,
        cmd_overridden,
        cwd,
        env,
        handshake: manifest.handshake,
        handshake_timeout_ms: manifest.handshake_timeout_ms,
        allowed: eff.allowed,
        allow_in_subagent: eff.allow_in_subagent,
        emit_allow: eff.emit_allow,
        requires: manifest.requires,
        emit_schemes: manifest
            .emit_schemes
            .into_iter()
            .map(|s| s.trim().trim_end_matches("://").to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        isolated_edge_kinds: manifest
            .isolated_edge_kinds
            .into_iter()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .collect(),
        consumes: manifest.consumes,
        emits: manifest.emits,
        lifecycle_emits: manifest.lifecycle_emits,
        event_schemas: manifest.event_schemas,
        state_keys: manifest.state_keys,
        tables_allow: eff.tables_allow,
        read_tables: eff.read_tables,
        write_tables: eff.write_tables,
        tools: manifest.tools,
        callbacks,
        skill_paths,
        skills,
        widgets,
        commands: manifest.commands,
        objects: manifest.objects,
        layouts,
        themes,
        tables,
        table_access,
        models: manifest.models,
        groups,
        group_configs: BTreeMap::new(),
        group_config_error: None,
        host: super::super::rpc::HostContext::default(),
        config: serde_json::Value::Null,
        has_background_source: false,
        config_schema: manifest.config_schema,
    })
}

pub fn plugin_spec_from_manifest_toml(
    name: &str,
    raw_toml: &str,
    root_dir: PathBuf,
    policy: &PluginPolicyConfig,
) -> Result<PluginSpec, String> {
    let manifest: PluginManifest = crate::config::parse_toml_str(raw_toml)?;
    plugin_spec_from_manifest(name, manifest, root_dir, policy)
}

pub fn policy_for_plugin(
    cfg_path: Option<&Path>,
    name: &str,
) -> Result<PluginPolicyConfig, String> {
    Ok(load_policies_from_config(cfg_path)?.remove(name).unwrap_or_default())
}

pub fn parse_plugin_manifest_str(
    name_fallback: &str,
    root_dir: &Path,
    raw_toml: &str,
    policy: Option<&PluginPolicyConfig>,
) -> Result<(PluginSpec, bool), String> {
    let val = crate::config::parse_config_str(Some("toml"), raw_toml)?;
    let manifest: PluginManifest =
        serde_json::from_value(val.clone()).map_err(|e| format!("invalid plugin manifest: {e}"))?;
    let hints: ManifestSeedHints =
        serde_json::from_value(val).map_err(|e| format!("invalid plugin hints: {e}"))?;
    let mut policies = BTreeMap::new();
    if let Some(p) = policy {
        let key = manifest.name.as_deref().unwrap_or(name_fallback);
        if let Ok(name) = validate_plugin_name(key) {
            policies.insert(name, p.clone());
        }
    }
    parse_plugin_manifest_with_dir(
        root_dir.to_path_buf(),
        name_fallback,
        manifest,
        hints.default_enabled,
        &policies,
        false,
        false,
    )
}

pub(super) fn parse_plugin_manifest_entry(
    entry_path: &Path,
    policies: &BTreeMap<String, PluginPolicyConfig>,
) -> Result<(PluginSpec, bool), String> {
    parse_plugin_manifest_entry_with_default_grant(entry_path, policies, false)
}

pub(super) fn parse_plugin_manifest_entry_with_default_grant(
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
    let manifest: PluginManifest = try_load_config(&manifest_path)?;
    let hints: ManifestSeedHints = try_load_config(&manifest_path)?;
    let dir_name = root_dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin").to_string();
    parse_plugin_manifest_with_dir(
        root_dir,
        &dir_name,
        manifest,
        hints.default_enabled,
        policies,
        true,
        default_grant_manifest,
    )
}


pub(super) fn load_single_manifest(
    entry_path: &Path,
    policies: &BTreeMap<String, PluginPolicyConfig>,
) -> Result<Option<PluginSpec>, String> {
    let (spec, enabled) = parse_plugin_manifest_entry(entry_path, policies)?;
    Ok(enabled.then_some(spec))
}

pub(crate) fn load_policies_from_config(
    cfg_path: Option<&Path>,
) -> Result<BTreeMap<String, PluginPolicyConfig>, String> {
    load_policies_from_config_with_overlay(cfg_path, None)
}

pub(crate) fn load_policies_from_config_with_overlay(
    cfg_path: Option<&Path>,
    overlay_cfg_path: Option<&Path>,
) -> Result<BTreeMap<String, PluginPolicyConfig>, String> {
    let base_cfg = resolve_config_path(cfg_path).filter(|p| p.exists());
    let overlay_cfg = overlay_cfg_path
        .filter(|p| p.exists() && base_cfg.as_deref() != Some(*p));
    if overlay_cfg.is_none() {
        let Some(cfg) = base_cfg else {
            return Ok(BTreeMap::new());
        };
        let root_val = crate::config::load_config_json(&cfg)?;
        if let Some(root_obj) = root_val.as_object() {
            crate::config::reject_legacy_plugin_config_keys(root_obj, Some(&cfg))?;
        }
        let section: PluginsConfig = try_load_config_section(&cfg, "plugins")?;
        return section.parse_policies();
    }
    let mut merged = serde_json::Value::Object(serde_json::Map::new());
    if let Some(ref cfg) = base_cfg {
        let v = crate::config::load_config_json(cfg)?;
        if let Some(obj) = v.as_object() {
            crate::config::reject_legacy_plugin_config_keys(obj, Some(cfg))?;
        }
        crate::plugin::exec::merge_config_overlay(&mut merged, v);
    }
    if let Some(ov) = overlay_cfg {
        let v = crate::config::load_config_json(ov)?;
        if let Some(obj) = v.as_object() {
            crate::config::reject_legacy_plugin_config_keys(obj, Some(ov))?;
        }
        crate::plugin::exec::merge_config_overlay(&mut merged, v);
    }
    let section: PluginsConfig = match merged.as_object().and_then(|o| o.get("plugins")) {
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [plugins] config section: {e}"))?,
        None => PluginsConfig::default(),
    };
    section.parse_policies()
}

pub fn validate_and_load_plugin_path(
    raw_path: &str,
    cfg_path: Option<&Path>,
) -> Result<PluginSpec, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("plugin path must be a non-empty valid path".into());
    }
    let cfg_resolved = resolve_config_path(cfg_path);
    let cfg_dir = cfg_resolved.as_deref().and_then(Path::parent);
    let candidate =
        resolve_entry_path(trimmed, cfg_dir).ok_or_else(|| format!("invalid path '{trimmed}'"))?;
    let folded = fold_lex_path(&candidate, None)?;
    let canon = std::fs::canonicalize(&folded)
        .map_err(|e| format!("plugin path '{}' is not accessible: {e}", folded.display()))?;
    let policies = load_policies_from_config(cfg_path)?;
    let (spec, _) = parse_plugin_manifest_entry(&canon, &policies)?;
    for w in &spec.widgets {
        resolve_widget_descriptor(&spec.name, &spec.root_dir, w)?;
    }
    for l in &spec.layouts {
        resolve_layout_descriptor(&spec.name, &spec.root_dir, l)?;
    }
    Ok(spec)
}

pub fn load_spec_from_path(path: &Path, cfg_path: Option<&Path>) -> Result<PluginSpec, String> {
    load_spec_from_path_with_default_grant(path, cfg_path, false)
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

pub fn load_spec_from_path_with_default_grant(
    path: &Path,
    cfg_path: Option<&Path>,
    default_grant_manifest: bool,
) -> Result<PluginSpec, String> {
    let policies = load_policies_from_config(cfg_path)?;
    let (spec, _) =
        parse_plugin_manifest_entry_with_default_grant(path, &policies, default_grant_manifest)?;
    Ok(spec)
}

pub fn load_specs_from_paths(
    paths: &[PathBuf],
    cfg_path: Option<&Path>,
) -> Result<Vec<PluginSpec>, String> {
    let (specs, issues) = load_specs_from_paths_tolerant(paths, cfg_path);
    if let Some(first) = issues.into_iter().next() {
        return Err(first.message);
    }
    Ok(specs)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDiscoveryIssue {
    pub code: String,
    pub path: Option<PathBuf>,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct PluginDiscoveryReport {
    pub plugins: Vec<(PluginSpec, bool, String)>,
    pub issues: Vec<PluginDiscoveryIssue>,
    pub warnings: Vec<String>,
}

pub fn load_specs_from_paths_tolerant(
    paths: &[PathBuf],
    cfg_path: Option<&Path>,
) -> (Vec<PluginSpec>, Vec<PluginDiscoveryIssue>) {
    let mut issues = Vec::new();
    let policies = match load_policies_from_config(cfg_path) {
        Ok(p) => p,
        Err(e) => {
            issues.push(PluginDiscoveryIssue {
                code: "plugins_config_invalid".into(),
                path: cfg_path.map(Path::to_path_buf),
                message: e,
            });
            BTreeMap::new()
        }
    };
    let mut specs = Vec::new();
    let mut seen = BTreeSet::new();
    for p in paths {
        let manifest_ok = if p.is_dir() {
            p.join("plugin.toml").is_file()
        } else {
            p.is_file()
        };
        if !manifest_ok {
            issues.push(PluginDiscoveryIssue {
                code: "plugin_manifest_missing".into(),
                path: Some(p.clone()),
                message: format!("missing plugin manifest under '{}'", p.display()),
            });
            continue;
        }
        match parse_plugin_manifest_entry(p, &policies) {
            Ok((spec, _)) => {
                if seen.insert(spec.name.clone()) {
                    specs.push(spec);
                }
            }
            Err(e) => {
                issues.push(PluginDiscoveryIssue {
                    code: "plugin_manifest_invalid".into(),
                    path: Some(p.clone()),
                    message: e,
                });
            }
        }
    }
    (specs, issues)
}
