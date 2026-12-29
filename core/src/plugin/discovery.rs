pub use crate::stack::{EmbeddedBaseManifest, ResolvedStack, StackEntry, StackProvenance};
use super::manifest::PluginManifest;
use super::manifest_parse::{
    load_single_manifest, parse_plugin_manifest_entry,
    parse_plugin_manifest_entry_with_default_grant, resolve_entry_path,
};
pub use super::manifest_parse::{
    load_spec_from_path, load_spec_from_path_with_default_grant, load_spec_from_path_with_overlay,
    load_specs_from_paths, load_specs_from_paths_tolerant, parse_plugin_manifest_str,
    plugin_spec_from_manifest, plugin_spec_from_manifest_toml, policy_for_plugin,
    resolve_layout_descriptor, resolve_theme_descriptor, resolve_widget_descriptor,
    validate_and_load_plugin_path, PluginDiscoveryIssue, PluginDiscoveryReport,
};
pub(crate) use super::manifest_parse::load_policies_from_config;
use super::{PluginPolicyConfig, PluginSpec, PluginsConfig};
use crate::config::{parse_config_str, resolve_config_path, try_load_config_section};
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
        let host = super::lifecycle::HostContext {
            config_path: Some(cfg.to_path_buf()),
            cwd: std::env::current_dir().ok(),
            ..spec.host.clone()
        };
        super::exec::apply_host_and_config(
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
            *enabled = super::manifest::is_spec_enabled_in_config(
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
        let Some(entry) = super::inproc::lookup_builtin_plugin(name) else {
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
    let host = super::lifecycle::HostContext {
        config_path: Some(cfg.clone()),
        cwd: std::env::current_dir().ok(),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    let mut push_spec = |mut spec: PluginSpec, seen: &mut BTreeSet<String>| -> Result<(), String> {
        if store_scope {
            if !spec.is_store_oop_eligible()
                || super::exec::is_store_backend_plugin(&spec.name)
            {
                return Ok(());
            }
            normalize_store_scope_spec(&mut spec);
        } else if !spec.is_agent_oop_eligible() {
            return Ok(());
        }
        super::exec::apply_host_and_config(
            std::slice::from_mut(&mut spec),
            &host,
            &BTreeMap::new(),
        );
        if let Some(err) = spec.group_config_error.clone() {
            return Err(err);
        }
        if !super::manifest::is_spec_enabled_in_config(&spec, root_obj, None, None) {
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
        let Some(entry) = super::inproc::lookup_builtin_plugin(name) else {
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
            if !super::RESERVED_PLUGINS_TABLE_KEYS.contains(&k.as_str()) {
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
            !super::manifest::is_plugin_name_enabled_in_config(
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
    let store_cbs: Vec<super::CallbackDecl> = spec
        .groups
        .iter()
        .filter(|g| g.effective_scope(Some("store")) == "store")
        .flat_map(|g| g.callbacks.iter().cloned())
        .collect();
    let non_store_cbs: Vec<super::CallbackDecl> = spec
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

/// Extracts a `plugin_name -> StackProvenance` map from a resolved `[[stack]]`.
pub fn stack_provenance_map(
    resolved: &crate::stack::ResolvedStack,
) -> BTreeMap<String, crate::stack::StackProvenance> {
    resolved
        .plugins
        .iter()
        .map(|(name, unit)| (name.clone(), unit.provenance.clone()))
        .collect()
}

/// Resolves bootstrap `[[stack]]` entries (CLI > `IMPROMPTU_STACK` > `cfg_path` > defaults)
/// and returns provenance metadata for every resolved plugin unit.
pub fn load_stack_provenance_from_config(
    cfg_path: Option<&Path>,
    cli_selector: Option<&str>,
    defaults: &[crate::stack::StackEntry],
) -> Result<BTreeMap<String, crate::stack::StackProvenance>, String> {
    let env_selector = std::env::var(crate::stack::STACK_ENV_VAR).ok();
    let entries = crate::stack::resolve_bootstrap_stack(
        cli_selector,
        env_selector.as_deref(),
        resolve_config_path(cfg_path).as_deref(),
        defaults,
    )?;
    let resolved = crate::stack::resolve_stack(&entries, &[])?;
    Ok(stack_provenance_map(&resolved))
}

/// Resolves an ordered `[[stack]]` into a [`crate::stack::ResolvedStack`] and a
/// [`PluginDiscoveryReport`], preserving `[plugins.<name>]` policy config from `cfg_path`.
pub fn discover_stack_plugins_tolerant(
    entries: &[crate::stack::StackEntry],
    embedded_base: &[crate::stack::EmbeddedBaseManifest],
    cfg_path: Option<&Path>,
) -> Result<(crate::stack::ResolvedStack, PluginDiscoveryReport), String> {
    let resolved = crate::stack::resolve_stack(entries, embedded_base)?;
    let mut report = PluginDiscoveryReport::default();
    for d in &resolved.diagnostics {
        report.warnings.push(d.message.clone());
    }
    let policies: BTreeMap<String, PluginPolicyConfig> = resolve_config_path(cfg_path)
        .filter(|p| p.is_file())
        .and_then(|p| try_load_config_section::<PluginsConfig>(&p, "plugins").ok())
        .and_then(|s| s.parse_policies().ok())
        .unwrap_or_default();

    for (name, unit) in &resolved.plugins {
        let policy = policies.get(name).cloned().unwrap_or_default();
        let Some(ref manifest_path) = unit.manifest_path else {
            if let Some(emb) = embedded_base.iter().find(|e| e.name == *name) {
                let root = unit.path.clone().unwrap_or_default();
                match plugin_spec_from_manifest_toml(name, emb.manifest_toml, root, &policy) {
                    Ok(spec) => {
                        report.plugins.push((
                            spec,
                            unit.enabled,
                            unit.provenance.winning_label.clone(),
                        ));
                    }
                    Err(e) => report.issues.push(PluginDiscoveryIssue {
                        code: "plugin_manifest_invalid".into(),
                        path: None,
                        message: e,
                    }),
                }
            }
            continue;
        };
        let raw = match std::fs::read_to_string(manifest_path) {
            Ok(s) => s,
            Err(e) => {
                report.issues.push(PluginDiscoveryIssue {
                    code: "plugin_manifest_unreadable".into(),
                    path: Some(manifest_path.clone()),
                    message: format!("failed to read '{}': {e}", manifest_path.display()),
                });
                continue;
            }
        };
        let root_dir = unit.path.clone().unwrap_or_default();
        match plugin_spec_from_manifest_toml(name, &raw, root_dir, &policy) {
            Ok(spec) => {
                report
                    .plugins
                    .push((spec, unit.enabled, unit.provenance.winning_label.clone()));
            }
            Err(e) => report.issues.push(PluginDiscoveryIssue {
                code: "plugin_manifest_invalid".into(),
                path: Some(manifest_path.clone()),
                message: e,
            }),
        }
    }
    Ok((resolved, report))
}

fn absolutize_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
    }
}

fn is_named_manifest_dir(dir: &Path, plugin_name: &str) -> bool {
    let manifest_path = dir.join("plugin.toml");
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        return false;
    };
    parse_config_str(Some("toml"), &raw)
        .ok()
        .and_then(|v| serde_json::from_value::<PluginManifest>(v).ok())
        .is_some_and(|m| m.name.as_deref() == Some(plugin_name))
}

fn find_in_test_srcdir(file_name: &str, parent_filter: Option<&str>) -> Option<PathBuf> {
    let td = std::env::var_os("TEST_SRCDIR")?;
    let mut stack = vec![PathBuf::from(td)];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.file_name().and_then(|s| s.to_str()) != Some(file_name) {
                continue;
            }
            if let Some(par) = parent_filter {
                if p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str()) != Some(par) {
                    continue;
                }
            }
            return Some(absolutize_path(p));
        }
    }
    None
}

/// Locates a built-in OOP plugin executable from an explicit env var, Cargo test bin env, or `core::plugin` resolver.
pub fn find_builtin_plugin_bin(
    env_var: &str,
    cargo_bin_env: Option<&str>,
    bin_name: &str,
) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_var) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_path(p));
        }
    }
    if let Some(k) = cargo_bin_env {
        if let Some(p) = std::env::var_os(k) {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(absolutize_path(pb));
            }
        }
    }
    super::resolve_bare_plugin_exe(bin_name)
}

/// Locates `packages/<plugin_name>/` manifest directory from `CARGO_MANIFEST_DIR`, cwd, or `TEST_SRCDIR`.
pub fn find_builtin_plugin_dir(plugin_name: &str) -> Option<PathBuf> {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let cwd = std::env::current_dir().ok();
    find_builtin_plugin_dir_in(plugin_name, manifest_dir.as_deref(), cwd.as_deref())
}

/// Locates `packages/<plugin_name>/` manifest directory using explicit `manifest_dir` and `cwd` hints.
pub fn find_builtin_plugin_dir_in(
    plugin_name: &str,
    manifest_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let sub = format!("packages/{plugin_name}");
    for base in [manifest_dir, cwd].into_iter().flatten() {
        if is_named_manifest_dir(base, plugin_name) {
            return Some(absolutize_path(base.to_path_buf()));
        }
        for anc in base.ancestors().take(3) {
            let cand = anc.join(&sub);
            if is_named_manifest_dir(&cand, plugin_name) {
                return Some(absolutize_path(cand));
            }
        }
    }
    find_in_test_srcdir("plugin.toml", Some(plugin_name))
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .filter(|d| is_named_manifest_dir(d, plugin_name))
}
