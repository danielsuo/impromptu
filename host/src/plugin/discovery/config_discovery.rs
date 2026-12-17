use super::assets::resolve_entry_path;
use super::manifest_parse::{
    load_single_manifest, parse_plugin_manifest_entry,
    parse_plugin_manifest_entry_with_default_grant, plugin_spec_from_manifest_toml,
    PluginDiscoveryIssue, PluginDiscoveryReport,
};
use super::super::{PluginPolicyConfig, PluginSpec, PluginsConfig};
use crate::config::{resolve_config_path, try_load_config_section};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub fn discover_config_and_root_plugins_tolerant(
    cfg_path: Option<&Path>,
    roots: &[PathBuf],
) -> PluginDiscoveryReport {
    discover_config_root_and_builtin_plugins_tolerant(cfg_path, roots, &[])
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
        let legacy_err = crate::config::load_config_json(&cfg)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .and_then(|obj| crate::config::reject_legacy_plugin_config_keys(&obj, Some(&cfg)).err());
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
                    match parse_plugin_manifest_entry(&p, &cfg_policies) {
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
    for (root_list, source_label, is_builtin) in [
        (roots, "root", false),
        (builtin_roots, "builtin", true),
    ] {
        for root in root_list {
            let manifest_ok = if root.is_dir() {
                root.join("plugin.toml").is_file()
            } else {
                root.is_file()
            };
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
                        enabled = cfg_policies
                            .get(&spec.name)
                            .and_then(|p| p.enabled)
                            .unwrap_or(true);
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

fn apply_host_config_to_plugins(cfg: &Path, report: &mut PluginDiscoveryReport) {
    let root_obj = crate::config::load_config_json(cfg)
        .ok()
        .and_then(|v| v.as_object().cloned());
    for (spec, enabled, _) in &mut report.plugins {
        let host = super::super::rpc::HostContext {
            config_path: Some(cfg.to_path_buf()),
            cwd: std::env::current_dir().ok(),
            ..spec.host.clone()
        };
        super::super::exec::apply_host_and_config(
            std::slice::from_mut(spec),
            &host,
            &BTreeMap::new(),
        );
        if let Some(err) = spec.group_config_error.clone() {
            report.issues.push(PluginDiscoveryIssue {
                code: "plugin_group_config_invalid".into(),
                path: Some(cfg.to_path_buf()),
                message: err,
            });
        } else {
            *enabled = super::super::manifest::is_spec_enabled_in_config(
                spec,
                root_obj.as_ref(),
                host.role.as_deref(),
                None,
            );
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
        let Some(entry) = super::super::inproc::lookup_builtin_plugin(name) else {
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

pub fn discover_config_root_and_builtin_plugins_tolerant(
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

pub fn discover_config_and_root_plugins(
    cfg_path: Option<&Path>,
    roots: &[PathBuf],
) -> Result<Vec<(PluginSpec, bool, String)>, String> {
    let report = discover_config_and_root_plugins_tolerant(cfg_path, roots);
    if let Some(first) = report.issues.into_iter().next() {
        return Err(first.message);
    }
    Ok(report.plugins)
}

pub fn plugin_roots_from_config(cfg_path: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    Ok(load_plugins_from_config(cfg_path)?
        .into_iter()
        .map(|s| s.root_dir)
        .filter(|r| !r.as_os_str().is_empty())
        .collect())
}

fn load_scoped_plugins_with_disabled(
    cfg_path: Option<&Path>,
    store_scope: bool,
) -> Result<(Vec<PluginSpec>, BTreeSet<String>), String> {
    let Some(cfg) = resolve_config_path(cfg_path).filter(|p| p.exists()) else {
        return Ok((Vec::new(), BTreeSet::new()));
    };
    let root_val = crate::config::load_config_json(&cfg)?;
    let root_obj = root_val.as_object();
    if let Some(obj) = root_obj {
        crate::config::reject_legacy_plugin_config_keys(obj, Some(&cfg))?;
    }
    let section: PluginsConfig = try_load_config_section(&cfg, "plugins")?;
    let policies = section.parse_policies()?;
    let mut disabled = collect_disabled_group_names(root_obj, if store_scope { "store" } else { "agent" });
    let cfg_dir = cfg.parent();
    let host = super::super::rpc::HostContext {
        config_path: Some(cfg.clone()),
        cwd: std::env::current_dir().ok(),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    let mut push_spec = |mut spec: PluginSpec, seen: &mut BTreeSet<String>| -> Result<(), String> {
        if store_scope {
            if !spec.is_store_oop_eligible()
                || super::super::exec::is_store_backend_plugin(&spec.name)
            {
                return Ok(());
            }
            normalize_store_scope_spec(&mut spec);
        } else if !spec.is_agent_oop_eligible() {
            return Ok(());
        }
        super::super::exec::apply_host_and_config(
            std::slice::from_mut(&mut spec),
            &host,
            &BTreeMap::new(),
        );
        if let Some(err) = spec.group_config_error.clone() {
            return Err(err);
        }
        if !super::super::manifest::is_spec_enabled_in_config(&spec, root_obj, None, None) {
            disabled.insert(spec.name.clone());
            return Ok(());
        }
        disabled.remove(&spec.name);
        if !seen.insert(spec.name.clone()) {
            return Err(if store_scope {
                format!("duplicate store plugin name '{}'", spec.name)
            } else {
                format!("duplicate plugin name '{}'", spec.name)
            });
        }
        out.push(spec);
        Ok(())
    };
    for raw in &section.paths {
        let Some(p) = resolve_entry_path(raw, cfg_dir) else {
            continue;
        };
        if store_scope {
            let manifest_path = if p.is_dir() { p.join("plugin.toml") } else { p.clone() };
            let Ok(raw_toml) = std::fs::read_to_string(&manifest_path) else {
                continue;
            };
            if !crate::config::manifest_declares_store_scope(&raw_toml) {
                continue;
            }
        }
        let (spec, _) = parse_plugin_manifest_entry(&p, &policies)?;
        push_spec(spec, &mut seen_names)?;
    }
    for (name, policy) in &policies {
        if policy.enabled != Some(true) || seen_names.contains(name) {
            continue;
        }
        let Some(entry) = super::super::inproc::lookup_builtin_plugin(name) else {
            continue;
        };
        let Some(manifest_toml) = entry.manifest_toml else {
            continue;
        };
        if store_scope && !crate::config::manifest_declares_store_scope(manifest_toml) {
            continue;
        }
        let spec = plugin_spec_from_manifest_toml(name, manifest_toml, PathBuf::new(), policy)?;
        push_spec(spec, &mut seen_names)?;
    }
    Ok((out, disabled))
}

pub(crate) fn load_plugins_with_disabled(
    cfg_path: Option<&Path>,
) -> Result<(Vec<PluginSpec>, BTreeSet<String>), String> {
    load_scoped_plugins_with_disabled(cfg_path, false)
}

/// Collects group/plugin names disabled in `root` for `scope` (`"agent"` or `"store"`), honoring
/// `[<name>].enabled` (Agent scope only), `[plugins].disabled`, and `[plugins.<name>]`.
pub fn collect_disabled_group_names(
    root: Option<&serde_json::Map<String, serde_json::Value>>,
    scope: &str,
) -> BTreeSet<String> {
    let mut candidates = BTreeSet::new();
    let Some(root) = root else {
        return candidates;
    };
    if let Some(t) = root.get("plugins").and_then(serde_json::Value::as_object) {
        if let Some(arr) = t.get("disabled").and_then(serde_json::Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    candidates.insert(s.to_string());
                }
            }
        }
        for k in t.keys() {
            if !super::super::manifest::RESERVED_PLUGINS_TABLE_KEYS.contains(&k.as_str()) {
                candidates.insert(k.clone());
            }
        }
    }
    if !scope.eq_ignore_ascii_case("store") {
        for (k, v) in root {
            if !matches!(k.as_str(), "plugins" | "store" | "stores" | "roles")
                && v.get("enabled").and_then(serde_json::Value::as_bool) == Some(false)
            {
                candidates.insert(k.clone());
            }
        }
    }
    candidates
        .into_iter()
        .filter(|name| {
            !super::super::manifest::is_plugin_name_enabled_in_config(
                Some(root),
                scope,
                name,
                true,
                None,
                None,
            )
        })
        .collect()
}

pub fn load_plugins_from_config(cfg_path: Option<&Path>) -> Result<Vec<PluginSpec>, String> {
    Ok(load_plugins_with_disabled(cfg_path)?.0)
}

pub(crate) fn normalize_store_scope_spec(spec: &mut PluginSpec) {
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
    let store_cbs: Vec<super::super::CallbackDecl> = spec
        .groups
        .iter()
        .filter(|g| g.effective_scope(Some("store")) == "store")
        .flat_map(|g| g.callbacks.iter().cloned())
        .collect();
    let non_store_cbs: Vec<super::super::CallbackDecl> = spec
        .groups
        .iter()
        .filter(|g| g.effective_scope(Some("store")) != "store")
        .flat_map(|g| g.callbacks.iter().cloned())
        .collect();
    spec.callbacks.retain(|cb| {
        let in_non_store = non_store_cbs.iter().any(|n| {
            n.pattern == cb.pattern && n.mode == cb.mode && n.command == cb.command
        });
        let in_store = store_cbs.iter().any(|s| {
            s.pattern == cb.pattern && s.mode == cb.mode && s.command == cb.command
        });
        !in_non_store || in_store
    });
    for cb in store_cbs {
        if !spec.callbacks.iter().any(|e| {
            e.pattern == cb.pattern && e.mode == cb.mode && e.command == cb.command
        }) {
            spec.callbacks.push(cb);
        }
    }
}

pub fn load_store_plugins_with_disabled(
    cfg_path: Option<&Path>,
) -> Result<(Vec<PluginSpec>, BTreeSet<String>), String> {
    load_scoped_plugins_with_disabled(cfg_path, true)
}

pub fn load_store_plugins_from_config(cfg_path: Option<&Path>) -> Result<Vec<PluginSpec>, String> {
    Ok(load_store_plugins_with_disabled(cfg_path)?.0)
}

pub(crate) fn parse_plugins_from_roots_with_policies(
    roots: &[PathBuf],
    policies: &BTreeMap<String, PluginPolicyConfig>,
) -> Result<Vec<PluginSpec>, String> {
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    for root in roots {
        let manifest_ok = if root.is_dir() {
            root.join("plugin.toml").is_file()
        } else {
            root.is_file()
        };
        if !manifest_ok {
            continue;
        }
        let (spec, _) = parse_plugin_manifest_entry(root, policies)?;
        if seen_names.insert(spec.name.clone()) {
            out.push(spec);
        }
    }
    Ok(out)
}

pub(crate) fn load_plugins_from_roots_with_policies(
    roots: &[PathBuf],
    policies: &BTreeMap<String, PluginPolicyConfig>,
) -> Result<Vec<PluginSpec>, String> {
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    for root in roots {
        let manifest_ok = if root.is_dir() {
            root.join("plugin.toml").is_file()
        } else {
            root.is_file()
        };
        if !manifest_ok {
            continue;
        }
        if let Some(spec) = load_single_manifest(root, policies)? {
            if seen_names.insert(spec.name.clone()) {
                out.push(spec);
            }
        }
    }
    Ok(out)
}

pub fn load_plugins_from_roots(roots: &[PathBuf]) -> Result<Vec<PluginSpec>, String> {
    load_plugins_from_roots_with_policies(roots, &BTreeMap::new())
}
