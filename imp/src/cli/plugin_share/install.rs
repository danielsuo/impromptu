//! Verified bundle confirmation and installation (`imp plugin add <bundle-dir-or-.tar.gz>`).

use super::super::plugin::{
    confirm_plugin_install, derive_capabilities, plugins_data_dir, target_config_path,
};
use super::super::plugin_archive::{
    copy_verified_dir_no_symlinks, extract_tar_gz_verified, preflight_no_collisions,
};
use super::super::plugin_git::TempStageGuard;
use super::super::plugin_toml::{upsert_plugin_in_config, PluginConfigUpsert};
use super::{verify_staged_bundle, BundleManifest};
use impromptu_host::config::try_load_config;
use impromptu_host::plugin::{validate_and_load_plugin_path, validate_plugin_name, PluginManifest};
use std::io::Write;
use std::path::{Path, PathBuf};

fn print_bundle_disclosure(
    manifest: &BundleManifest,
    install_name: &str,
    src_label: &str,
    data_base: &Path,
) {
    let total_bytes: u64 = manifest.files.iter().map(|f| f.bytes).sum();
    println!(
        "Bundle: {} v{} [{}] ({} verified files, {} bytes)",
        install_name,
        manifest.version,
        manifest.kind.as_str(),
        manifest.files.len(),
        total_bytes
    );
    println!("Source: {src_label} (SHA-256 verified)");
    for (kind, dest) in [
        ("skill", data_base.join("skills")),
        ("layout", data_base.join("layouts")),
        ("theme", data_base.join("themes")),
        ("widget", data_base.join("widgets")),
    ] {
        let count = manifest
            .files
            .iter()
            .filter(|f| f.kind == kind && !f.path.starts_with("plugin/"))
            .count();
        if count > 0 {
            println!("  {kind}s:  {count} file(s) -> {}", dest.display());
        }
    }
    if let Some(s) = &manifest.session {
        println!(
            "  session: {} ({} messages, {} nodes, {} edges) -> {}",
            s.session_id,
            s.message_count,
            s.node_count,
            s.edge_count,
            data_base.join("shared_sessions").join(install_name).display()
        );
    }
    if manifest.config_snippet_included {
        println!(
            "  config:  sanitized snippet -> {}",
            data_base.join("shared_configs").join(install_name).join("snippet.toml").display()
        );
    }
}

fn confirm_bundle_install(
    manifest: &BundleManifest,
    install_name: &str,
    src_label: &str,
    data_base: &Path,
    yes: bool,
) -> Result<(), String> {
    print_bundle_disclosure(manifest, install_name, src_label, data_base);
    if yes {
        return Ok(());
    }
    print!("Install verified bundle '{install_name}'? [y/N]: ");
    std::io::stdout().flush().map_err(|e| format!("stdout flush failed: {e}"))?;
    let mut line = String::new();
    let n = std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("failed to read confirmation from stdin: {e}"))?;
    let ans = line.trim();
    if n > 0 && (ans.eq_ignore_ascii_case("y") || ans.eq_ignore_ascii_case("yes")) {
        Ok(())
    } else {
        Err(format!("installation of bundle '{install_name}' cancelled (pass --yes to skip prompt)"))
    }
}

fn collect_bundle_asset_moves(
    stage_dir: &Path,
    data_base: &Path,
    install_name: &str,
) -> Vec<(PathBuf, PathBuf)> {
    [
        ("skills", data_base.join("skills")),
        ("layouts", data_base.join("layouts")),
        ("themes", data_base.join("themes")),
        ("widgets", data_base.join("widgets")),
        ("session", data_base.join("shared_sessions").join(install_name)),
        ("config", data_base.join("shared_configs").join(install_name)),
    ]
    .into_iter()
    .filter_map(|(sub, dst)| {
        let s = stage_dir.join(sub);
        s.is_dir().then_some((s, dst))
    })
    .collect()
}

struct BundledPluginInstall<'a> {
    p_src: &'a Path,
    manifest: &'a BundleManifest,
    install_name: &'a str,
    src_label: &'a str,
    data_dir: &'a Path,
    data_base: &'a Path,
    cfg_path: &'a Path,
    yes: bool,
}

fn install_bundled_plugin(opts: BundledPluginInstall<'_>) -> Result<(), String> {
    let BundledPluginInstall {
        p_src,
        manifest,
        install_name,
        src_label,
        data_dir,
        data_base,
        cfg_path,
        yes,
    } = opts;
    let spec = validate_and_load_plugin_path(&p_src.to_string_lossy(), None)?;
    let p_manifest: PluginManifest = try_load_config(&p_src.join("plugin.toml"))?;
    let install_dir = data_dir.join(install_name);
    let caps = derive_capabilities(&spec, &p_manifest);
    print_bundle_disclosure(manifest, install_name, src_label, data_base);
    confirm_plugin_install(install_name, &spec, &caps, src_label, None, cfg_path, yes)?;
    std::fs::create_dir_all(data_dir)
        .map_err(|e| format!("failed to create {}: {e}", data_dir.display()))?;
    copy_verified_dir_no_symlinks(p_src, &install_dir)?;
    upsert_plugin_in_config(
        cfg_path,
        &PluginConfigUpsert {
            name: install_name,
            plugin_path: &install_dir,
            old_paths: &[],
            allow: &caps.allow,
            emit_allow: &caps.emit_allow,
            tables_allow: &caps.tables_allow,
            source: src_label,
            rev: None,
        },
    )?;
    println!("Installed verified plugin '{install_name}' -> {}", cfg_path.display());
    Ok(())
}

pub fn install_verified_bundle(
    source_path: &Path,
    is_archive: bool,
    name_override: Option<&str>,
    yes: bool,
    cfg: Option<&Path>,
) -> Result<(), String> {
    let cfg_path = target_config_path(cfg);
    let data_dir = plugins_data_dir();
    let data_base = data_dir.parent().map(Path::to_path_buf).unwrap_or_else(|| data_dir.clone());
    let mut stage = TempStageGuard::new(&data_dir, "bundle-stage")?;

    if is_archive {
        extract_tar_gz_verified(source_path, &stage.path)?;
    } else {
        copy_verified_dir_no_symlinks(source_path, &stage.path)?;
    }

    let manifest = verify_staged_bundle(&stage.path)?;
    let install_name = match name_override {
        Some(ov) => validate_plugin_name(ov)?,
        None => manifest.name.clone(),
    };
    let src_label = format!("bundle:{}", source_path.display());

    if stage.path.join("plugin.toml").is_file() {
        return Err(
            "invalid verified bundle layout: plugin manifests must live under 'plugin/plugin.toml'"
                .into(),
        );
    }
    let plugin_src =
        stage.path.join("plugin/plugin.toml").is_file().then(|| stage.path.join("plugin"));
    let asset_moves = collect_bundle_asset_moves(&stage.path, &data_base, &install_name);

    if let Some(p_src) = &plugin_src {
        let install_dir = data_dir.join(&install_name);
        if install_dir.exists() || std::fs::symlink_metadata(&install_dir).is_ok() {
            return Err(format!(
                "plugin '{install_name}' is already installed at {}; run `imp plugin remove {install_name}` first",
                install_dir.display()
            ));
        }
        preflight_no_collisions(p_src, &install_dir)?;
    }
    for (src_dir, dst_dir) in &asset_moves {
        preflight_no_collisions(src_dir, dst_dir)?;
    }

    if let Some(p_src) = plugin_src {
        install_bundled_plugin(BundledPluginInstall {
            p_src: &p_src,
            manifest: &manifest,
            install_name: &install_name,
            src_label: &src_label,
            data_dir: &data_dir,
            data_base: &data_base,
            cfg_path: &cfg_path,
            yes,
        })?;
    } else {
        confirm_bundle_install(&manifest, &install_name, &src_label, &data_base, yes)?;
    }

    for (src_dir, dst_dir) in &asset_moves {
        copy_verified_dir_no_symlinks(src_dir, dst_dir)?;
    }
    let cfg_snippet = data_base.join("shared_configs").join(&install_name).join("snippet.toml");
    if cfg_snippet.is_file() {
        println!("Saved sanitized config snippet -> {}", cfg_snippet.display());
    }

    let _ = &mut stage;
    println!("Installed verified {} bundle '{install_name}'", manifest.kind.as_str());
    Ok(())
}
