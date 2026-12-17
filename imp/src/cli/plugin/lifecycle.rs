//! Plugin installation, removal, update, listing, and config sync (`add`, `remove`, `update`, `list`, `sync`).

use super::super::plugin_git::{
    classify_plugin_source, git_checkout_rev, git_clone, git_pull_ff, git_rev_parse_head,
    replace_symlink, resolve_local_plugin_root, PluginSourceKind, TempStageGuard,
};
use super::super::plugin_toml::{
    read_config_plugin_entries, remove_plugin_from_config, update_plugin_rev_in_config,
    upsert_plugin_in_config, PluginConfigEntry, PluginConfigUpsert,
};
use super::{
    collect_installed_dirs, confirm_plugin_install, derive_capabilities, plugins_data_dir,
    target_config_path,
};
use impromptu_host::config::{resolve_path, try_load_config};
use impromptu_host::plugin::{validate_and_load_plugin_path, validate_plugin_name, PluginManifest};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn add_local_plugin(
    local_path: &Path,
    name_override: Option<&str>,
    yes: bool,
    cfg_path: &Path,
    data_dir: &Path,
) -> Result<(), String> {
    let canon = resolve_local_plugin_root(local_path)?;
    let spec = validate_and_load_plugin_path(&canon.to_string_lossy(), None)?;
    let manifest: PluginManifest = try_load_config(&canon.join("plugin.toml"))?;
    let name = match name_override {
        Some(ov) => validate_plugin_name(ov)?,
        None => spec.name.clone(),
    };
    let link_path = data_dir.join(&name);
    if let Ok(meta) = std::fs::symlink_metadata(&link_path) {
        if !meta.file_type().is_symlink() {
            return Err(format!(
                "plugin '{name}' is already installed at {}; run `imp plugin remove {name}` first",
                link_path.display()
            ));
        }
    }
    let caps = derive_capabilities(&spec, &manifest);
    let src_label = format!("local:{}", canon.display());
    confirm_plugin_install(&name, &spec, &caps, &src_label, None, cfg_path, yes)?;
    replace_symlink(&canon, &link_path)?;
    upsert_plugin_in_config(
        cfg_path,
        &PluginConfigUpsert {
            name: &name,
            plugin_path: &canon,
            old_paths: &[link_path],
            allow: &caps.allow,
            emit_allow: &caps.emit_allow,
            tables_allow: &caps.tables_allow,
            source: &src_label,
            rev: None,
        },
    )?;
    println!("Added local plugin '{name}' ({}) -> {}", canon.display(), cfg_path.display());
    Ok(())
}

fn add_git_plugin(
    url: &str,
    display: &str,
    name_override: Option<&str>,
    yes: bool,
    cfg_path: &Path,
    data_dir: &Path,
) -> Result<(), String> {
    let mut stage = TempStageGuard::new(data_dir, "stage")?;
    let rev = git_clone(url, &stage.path)?;
    let spec = validate_and_load_plugin_path(&stage.path.to_string_lossy(), None)?;
    let manifest: PluginManifest = try_load_config(&stage.path.join("plugin.toml"))?;
    let name = match name_override {
        Some(ov) => validate_plugin_name(ov)?,
        None => spec.name.clone(),
    };
    let install_dir = data_dir.join(&name);
    if install_dir.exists() || std::fs::symlink_metadata(&install_dir).is_ok() {
        return Err(format!(
            "plugin '{name}' is already installed at {}; run `imp plugin remove {name}` or `imp plugin update {name}`",
            install_dir.display()
        ));
    }
    let caps = derive_capabilities(&spec, &manifest);
    confirm_plugin_install(&name, &spec, &caps, display, Some(&rev), cfg_path, yes)?;
    std::fs::rename(&stage.path, &install_dir)
        .map_err(|e| format!("failed to finalize plugin dir {}: {e}", install_dir.display()))?;
    stage.disarm();
    upsert_plugin_in_config(
        cfg_path,
        &PluginConfigUpsert {
            name: &name,
            plugin_path: &install_dir,
            old_paths: &[],
            allow: &caps.allow,
            emit_allow: &caps.emit_allow,
            tables_allow: &caps.tables_allow,
            source: url,
            rev: Some(&rev),
        },
    )?;
    let short = &rev[..rev.len().min(12)];
    println!("Added plugin '{name}' ({display} @ {short}) -> {}", cfg_path.display());
    Ok(())
}

pub(super) fn cmd_add(
    raw_source: &str,
    name_override: Option<&str>,
    yes: bool,
    cfg: Option<&Path>,
) -> Result<(), String> {
    let cfg_path = target_config_path(cfg);
    let data_dir = plugins_data_dir();
    match classify_plugin_source(raw_source)? {
        PluginSourceKind::Local(local_path) => {
            add_local_plugin(&local_path, name_override, yes, &cfg_path, &data_dir)
        }
        PluginSourceKind::Git { url, display } => {
            add_git_plugin(&url, &display, name_override, yes, &cfg_path, &data_dir)
        }
        PluginSourceKind::BundleDir(dir) => {
            super::super::plugin_share::install_verified_bundle(&dir, false, name_override, yes, cfg)
        }
        PluginSourceKind::BundleArchive(tgz) => {
            super::super::plugin_share::install_verified_bundle(&tgz, true, name_override, yes, cfg)
        }
    }
}

pub(super) fn cmd_remove(raw_name: &str, cfg: Option<&Path>) -> Result<(), String> {
    let name = validate_plugin_name(raw_name)?;
    let cfg_path = target_config_path(cfg);
    let install_path = plugins_data_dir().join(&name);

    let mut candidates = vec![install_path.clone()];
    if let Ok(target) = std::fs::read_link(&install_path) {
        candidates.push(target);
    }

    let removed_cfg = remove_plugin_from_config(&cfg_path, &name, &candidates)?;
    let removed_fs = match std::fs::symlink_metadata(&install_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            std::fs::remove_file(&install_path)
                .map_err(|e| format!("failed to remove symlink {}: {e}", install_path.display()))?;
            true
        }
        Ok(meta) if meta.is_dir() => {
            std::fs::remove_dir_all(&install_path)
                .map_err(|e| format!("failed to remove dir {}: {e}", install_path.display()))?;
            true
        }
        Ok(_) => {
            std::fs::remove_file(&install_path)
                .map_err(|e| format!("failed to remove {}: {e}", install_path.display()))?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("failed to inspect {}: {e}", install_path.display())),
    };

    if !removed_cfg && !removed_fs {
        return Err(format!("plugin '{name}' is not installed or configured"));
    }
    println!("Removed plugin '{name}'");
    Ok(())
}

pub(super) fn cmd_update(target_name: Option<&str>, cfg: Option<&Path>) -> Result<(), String> {
    let cfg_path = target_config_path(cfg);
    let data_dir = plugins_data_dir();
    let installed = collect_installed_dirs(&data_dir)?;
    let (_, entries) = read_config_plugin_entries(Some(&cfg_path))?;

    let targets: Vec<(String, PathBuf)> = match target_name {
        Some(raw) => {
            let name = validate_plugin_name(raw)?;
            let p = installed
                .get(&name)
                .cloned()
                .ok_or_else(|| format!("plugin '{name}' is not installed in {}", data_dir.display()))?;
            vec![(name, p)]
        }
        None => installed.into_iter().collect(),
    };
    if targets.is_empty() {
        println!("No installed plugins found in {}.", data_dir.display());
        return Ok(());
    }

    for (name, path) in targets {
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("failed to inspect {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            let canon = resolve_local_plugin_root(&path)?;
            let _ = validate_and_load_plugin_path(&canon.to_string_lossy(), None)?;
            println!("{name}: local symlink ({}) — manifest valid (skipped git pull)", canon.display());
            continue;
        }
        if !path.join(".git").exists() {
            println!("{name}: not a git checkout ({}) — skipped", path.display());
            continue;
        }
        let (old_rev, new_rev) = git_pull_ff(&path)?;
        let spec = validate_and_load_plugin_path(&path.to_string_lossy(), None)?;
        let manifest: PluginManifest = try_load_config(&path.join("plugin.toml"))?;
        let derived = derive_capabilities(&spec, &manifest);
        if let Some(cfg_entry) = entries.get(&name) {
            let new_caps: Vec<String> = derived
                .allow
                .iter()
                .filter(|c| !cfg_entry.allow.contains(c))
                .cloned()
                .collect();
            if !new_caps.is_empty() {
                eprintln!(
                    "warning: '{name}' manifest now requests ungranted capabilities: {}",
                    new_caps.join(", ")
                );
            }
        }
        let _ = update_plugin_rev_in_config(&cfg_path, &name, &new_rev)?;
        let old_s = &old_rev[..old_rev.len().min(12)];
        let new_s = &new_rev[..new_rev.len().min(12)];
        if old_rev == new_rev {
            println!("{name}: already up to date ({new_s})");
        } else {
            println!("{name}: updated {old_s} -> {new_s}");
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct PluginListRow {
    name: String,
    kind: String,
    enabled: bool,
    path: String,
    source: Option<String>,
    rev: Option<String>,
    version: Option<String>,
    tools: usize,
    widgets: usize,
    layouts: usize,
    tables: usize,
    skills: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn inspect_row(
    name: &str,
    path: &Path,
    entry: Option<&PluginConfigEntry>,
    is_symlink: bool,
) -> PluginListRow {
    let is_git = !is_symlink && path.join(".git").exists();
    let kind = if is_symlink {
        "local"
    } else if is_git {
        "git"
    } else {
        "configured"
    };
    let rev = entry
        .and_then(|e| e.rev.clone())
        .or_else(|| is_git.then(|| git_rev_parse_head(path).ok()).flatten());
    match validate_and_load_plugin_path(&path.to_string_lossy(), None) {
        Ok(spec) => PluginListRow {
            name: name.to_string(),
            kind: kind.to_string(),
            enabled: entry.and_then(|e| e.enabled).unwrap_or(true),
            path: path.display().to_string(),
            source: entry.and_then(|e| e.source.clone()),
            rev,
            version: spec.version,
            tools: spec.tools.len(),
            widgets: spec.widgets.len(),
            layouts: spec.layouts.len(),
            tables: spec.tables.len(),
            skills: spec.skill_paths.len() + spec.skills.len(),
            error: None,
        },
        Err(err) => PluginListRow {
            name: name.to_string(),
            kind: kind.to_string(),
            enabled: entry.and_then(|e| e.enabled).unwrap_or(true),
            path: path.display().to_string(),
            source: entry.and_then(|e| e.source.clone()),
            rev,
            version: None,
            tools: 0,
            widgets: 0,
            layouts: 0,
            tables: 0,
            skills: 0,
            error: Some(err),
        },
    }
}

pub(super) fn cmd_list(cfg: Option<&Path>, as_json: bool) -> Result<(), String> {
    let cfg_path = target_config_path(cfg);
    let installed = collect_installed_dirs(&plugins_data_dir())?;
    let (cfg_paths, cfg_entries) = read_config_plugin_entries(Some(&cfg_path))?;

    let mut by_name: BTreeMap<String, PluginListRow> = BTreeMap::new();
    for (name, path) in &installed {
        let is_sym = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
        let resolved =
            if is_sym { std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()) } else { path.clone() };
        by_name.insert(name.clone(), inspect_row(name, &resolved, cfg_entries.get(name), is_sym));
    }
    let cfg_dir = cfg_path.parent();
    for raw in &cfg_paths {
        let Some(mut p) = resolve_path(raw) else { continue };
        if p.is_relative() {
            if let Some(d) = cfg_dir {
                p = d.join(p);
            }
        }
        let dir = if p.is_file() { p.parent().unwrap_or(&p).to_path_buf() } else { p };
        if let Ok(spec) = validate_and_load_plugin_path(&dir.to_string_lossy(), None) {
            if !by_name.contains_key(&spec.name) {
                by_name.insert(
                    spec.name.clone(),
                    inspect_row(&spec.name, &spec.root_dir, cfg_entries.get(&spec.name), false),
                );
            }
        }
    }

    let rows: Vec<PluginListRow> = by_name.into_values().collect();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?);
        return Ok(());
    }
    if rows.is_empty() {
        println!("No plugins installed or configured in {}.", cfg_path.display());
        return Ok(());
    }
    for r in &rows {
        let state = if r.enabled { "enabled" } else { "disabled" };
        let rev_s =
            r.rev.as_deref().map(|s| format!(" @{}", &s[..s.len().min(8)])).unwrap_or_default();
        if let Some(err) = &r.error {
            println!("{} [{} / {}]{rev_s} — ERROR: {err} ({})", r.name, r.kind, state, r.path);
        } else {
            println!(
                "{} [{} / {}]{rev_s} — {} tools, {} widgets, {} tables, {} skills ({})",
                r.name, r.kind, state, r.tools, r.widgets, r.tables, r.skills, r.path
            );
        }
    }
    Ok(())
}

fn sync_git_entry(
    name: &str,
    src: &str,
    entry: &PluginConfigEntry,
    install_dir: &Path,
    data_dir: &Path,
    cfg_path: &Path,
    yes: bool,
) -> Result<bool, String> {
    if !install_dir.exists() {
        let url = match classify_plugin_source(src)? {
            PluginSourceKind::Git { url, .. } => url,
            PluginSourceKind::Local(_)
            | PluginSourceKind::BundleDir(_)
            | PluginSourceKind::BundleArchive(_) => return Ok(false),
        };
        let mut stage = TempStageGuard::new(data_dir, "sync")?;
        let head = git_clone(&url, &stage.path)?;
        let target_rev = entry.rev.as_deref().unwrap_or(&head);
        if let Some(pinned) = entry.rev.as_deref() {
            if pinned != head {
                git_checkout_rev(&stage.path, pinned)?;
            }
        }
        let spec = validate_and_load_plugin_path(&stage.path.to_string_lossy(), None)?;
        let manifest: PluginManifest = try_load_config(&stage.path.join("plugin.toml"))?;
        let caps = derive_capabilities(&spec, &manifest);
        confirm_plugin_install(name, &spec, &caps, src, Some(target_rev), cfg_path, yes)?;
        std::fs::rename(&stage.path, install_dir).map_err(|e| {
            format!("failed to finalize plugin dir {}: {e}", install_dir.display())
        })?;
        stage.disarm();
        upsert_plugin_in_config(
            cfg_path,
            &PluginConfigUpsert {
                name,
                plugin_path: install_dir,
                old_paths: &[],
                allow: &caps.allow,
                emit_allow: &caps.emit_allow,
                tables_allow: &caps.tables_allow,
                source: &url,
                rev: Some(target_rev),
            },
        )?;
        return Ok(true);
    }
    if let Some(pinned) = entry.rev.as_deref() {
        let mut updated = false;
        if install_dir.join(".git").exists() && git_rev_parse_head(install_dir)? != pinned {
            git_checkout_rev(install_dir, pinned)?;
            updated = true;
        }
        let _ = validate_and_load_plugin_path(&install_dir.to_string_lossy(), None)?;
        return Ok(updated);
    }
    Ok(false)
}

pub(super) fn cmd_sync(cfg: Option<&Path>, yes: bool) -> Result<(), String> {
    let cfg_path = target_config_path(cfg);
    if !cfg_path.exists() {
        return Err(format!("config file not found: {}", cfg_path.display()));
    }
    let data_dir = plugins_data_dir();
    let (_, entries) = read_config_plugin_entries(Some(&cfg_path))?;
    let mut synced = 0usize;

    for (name, entry) in &entries {
        if entry.enabled == Some(false) {
            continue;
        }
        let Some(src) = entry.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if let Some(local_raw) = src.strip_prefix("local:") {
            let local = resolve_local_plugin_root(Path::new(local_raw))?;
            let link_path = data_dir.join(name);
            if std::fs::symlink_metadata(&link_path).is_err() {
                replace_symlink(&local, &link_path)?;
                synced += 1;
            }
            let _ = validate_and_load_plugin_path(&local.to_string_lossy(), None)?;
            continue;
        }
        if sync_git_entry(name, src, entry, &data_dir.join(name), &data_dir, &cfg_path, yes)? {
            synced += 1;
        }
    }
    println!("Plugin sync complete ({synced} updated/installed).");
    Ok(())
}
