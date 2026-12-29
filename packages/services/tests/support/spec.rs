//! Shared manifest loader for `impromptu_services` integration tests atop pure
//! `impromptu_core::pkg::runtime` and `impromptu_core::plugin::parse_plugin_manifest_str`.

use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, reject_legacy_plugin_config_keys, ConfigFormat,
};
use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_plugin_name, PluginPolicyConfig, PluginSpec, PluginsConfig,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub fn load_spec_with_grant(
    path: &Path,
    cfg_path: Option<&Path>,
    default_grant_manifest: bool,
) -> Result<PluginSpec, String> {
    let (root_dir, manifest_path) = if path.is_dir() {
        (path.to_path_buf(), path.join("plugin.toml"))
    } else {
        if path.file_name().and_then(|s| s.to_str()) != Some("plugin.toml") {
            return Err(format!(
                "plugin path '{}' must be a directory or plugin.toml file",
                path.display()
            ));
        }
        (path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf(), path.to_path_buf())
    };
    if !manifest_path.is_file() {
        return Err(format!("missing plugin manifest: {}", manifest_path.display()));
    }
    let policies = load_policies(cfg_path)?;
    let raw = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    let val = parse_config_str(Some("toml"), &raw)?;
    let dir_name = root_dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin");
    let raw_name = val.get("name").and_then(Value::as_str).unwrap_or(dir_name);
    let policy = validate_plugin_name(raw_name)
        .ok()
        .and_then(|name| policies.get(&name).cloned())
        .unwrap_or_else(|| PluginPolicyConfig {
            grant_manifest: default_grant_manifest,
            ..Default::default()
        });
    let (mut spec, _) = parse_plugin_manifest_str(dir_name, &root_dir, &raw, Some(&policy))?;
    attach_colocated_skills(&mut spec);
    Ok(spec)
}

fn load_policies(cfg_path: Option<&Path>) -> Result<BTreeMap<String, PluginPolicyConfig>, String> {
    let default_cfg;
    let resolved = match cfg_path {
        Some(p) => p.exists().then_some(p),
        None => {
            default_cfg = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join("impromptu/config.toml"));
            default_cfg.as_deref().filter(|p| p.exists())
        }
    };
    let Some(cfg) = resolved else {
        return Ok(BTreeMap::new());
    };
    let raw =
        std::fs::read_to_string(cfg).map_err(|e| format!("failed to read {}: {e}", cfg.display()))?;
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let fmt = ConfigFormat::from_path(cfg);
    let root = parse_config_str(Some(fmt.as_str()), &raw)?;
    if let Some(obj) = root.as_object() {
        reject_legacy_plugin_config_keys(obj, Some(cfg))?;
    }
    match lookup_config_value(&root, "plugins") {
        None => Ok(BTreeMap::new()),
        Some(v) => serde_json::from_value::<PluginsConfig>(v.clone())
            .map_err(|e| format!("invalid [plugins] in {}: {e}", cfg.display()))?
            .parse_policies(),
    }
}

fn attach_colocated_skills(spec: &mut PluginSpec) {
    let Ok(canon_root) = std::fs::canonicalize(&spec.root_dir) else {
        return;
    };
    let mut seen: BTreeSet<PathBuf> = spec.skill_paths.iter().cloned().collect();
    for s in &spec.skills {
        if let Some(ref p) = s.path {
            seen.insert(PathBuf::from(p));
        }
    }
    let Ok(entries) = std::fs::read_dir(spec.root_dir.join("skills")) else {
        return;
    };
    let mut extra = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let sm = p.join("SKILL.md");
        if p.is_dir() && sm.is_file() {
            if let Ok(canon) = std::fs::canonicalize(&sm) {
                if canon.starts_with(&canon_root) {
                    extra.push(canon);
                }
            }
        }
    }
    extra.sort();
    for p in extra {
        if seen.insert(p.clone()) {
            spec.skill_paths.push(p);
        }
    }
}
