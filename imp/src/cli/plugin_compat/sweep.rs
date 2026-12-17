//! Registry & git-backed compatibility sweep helpers.

use super::super::plugin::plugins_data_dir;
use super::super::plugin_compat_schema::{CompatCode, CompatFinding, Severity};
use super::super::plugin_git::{git_checkout_rev, git_clone, PluginSourceKind, TempStageGuard};
use super::super::plugin_registry::{resolve_entry_source, PluginRegistryEntry};
use super::check::check_plugin_dir;
use super::CompatPluginReport;
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

fn registry_single_report(
    entry: &PluginRegistryEntry,
    code: CompatCode,
    severity: Severity,
    path: &str,
    message: String,
) -> (CompatPluginReport, Option<(String, String, PathBuf)>) {
    (
        CompatPluginReport {
            plugin: entry.name.clone(),
            source: Some(entry.source.clone()),
            issue_target: entry.issue_target.clone(),
            manifest: entry.source.clone(),
            ok: severity != Severity::Error,
            live_probed: false,
            findings: vec![CompatFinding::new(
                &entry.name,
                &entry.source,
                code,
                severity,
                path,
                message,
            )],
        },
        None,
    )
}

fn sanitize_artifact_stem(raw: &str) -> String {
    let sanitized: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
        .collect();
    let trimmed = sanitized.trim_matches(|c| c == '_' || c == '-').to_string();
    if trimmed.is_empty() {
        return "plugin".to_string();
    }
    let mut comps = Path::new(&trimmed).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => trimmed,
        _ => "plugin".to_string(),
    }
}

pub(super) fn next_unique_stem(raw: &str, used: &mut BTreeSet<String>) -> String {
    let base = sanitize_artifact_stem(raw);
    if used.insert(base.clone()) {
        return base;
    }
    for idx in 2usize.. {
        let cand = format!("{base}-{idx}");
        if used.insert(cand.clone()) {
            return cand;
        }
    }
    base
}

fn resolve_subdir_confined(base_dir: &Path, subdir: Option<&str>) -> Result<PathBuf, String> {
    let canon_base = std::fs::canonicalize(base_dir)
        .map_err(|e| format!("failed to resolve plugin root {}: {e}", base_dir.display()))?;
    let Some(sub) = subdir else {
        return Ok(canon_base);
    };
    let p = Path::new(sub);
    if p.is_absolute()
        || sub.contains('\0')
        || p.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!("invalid subdir '{sub}'"));
    }
    let joined = canon_base.join(p);
    let canon_target = std::fs::canonicalize(&joined)
        .map_err(|e| format!("failed to resolve subdir '{sub}' under {}: {e}", base_dir.display()))?;
    if !canon_target.starts_with(&canon_base) {
        return Err(format!("subdir '{sub}' escapes plugin root {} via symlink", base_dir.display()));
    }
    Ok(canon_target)
}

fn resolve_cached_plugin_dir(
    cached: &Path,
    subdir: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    if !cached.is_dir() {
        return Ok(None);
    }
    if let Some(sub) = subdir {
        let sub_path = cached.join(sub);
        if sub_path.exists() || sub_path.symlink_metadata().is_ok() {
            let confined = resolve_subdir_confined(cached, Some(sub))?;
            if confined.join("plugin.toml").is_file() {
                return Ok(Some(confined));
            }
        }
    }
    if cached.join("plugin.toml").is_file() {
        return Ok(Some(resolve_subdir_confined(cached, None)?));
    }
    Ok(None)
}

type SweepEntryOutcome = (CompatPluginReport, Option<(String, String, PathBuf)>, bool);

fn fetch_git_entry_stage(
    entry: &PluginRegistryEntry,
    url: &str,
) -> Result<(PathBuf, TempStageGuard), Box<SweepEntryOutcome>> {
    let tmp_base = std::env::temp_dir().join("impromptu-compat");
    let stage = TempStageGuard::new(&tmp_base, "compat").map_err(|e| {
        let (rep, patch) =
            registry_single_report(entry, CompatCode::RegistrySourceInvalid, Severity::Error, "source", e);
        Box::new((rep, patch, false))
    })?;
    if let Err(e) = git_clone(url, &stage.path) {
        let (rep, patch) =
            registry_single_report(entry, CompatCode::RegistrySourceInvalid, Severity::Error, "source", e);
        return Err(Box::new((rep, patch, false)));
    }
    if let Some(ref git_ref) = entry.git_ref {
        if let Err(e) = git_checkout_rev(&stage.path, git_ref) {
            let (rep, patch) =
                registry_single_report(entry, CompatCode::RegistrySourceInvalid, Severity::Error, "ref", e);
            return Err(Box::new((rep, patch, false)));
        }
    }
    let confined = resolve_subdir_confined(&stage.path, entry.subdir.as_deref()).map_err(|e| {
        let (rep, patch) =
            registry_single_report(entry, CompatCode::RegistrySourceInvalid, Severity::Error, "subdir", e);
        Box::new((rep, patch, false))
    })?;
    Ok((confined, stage))
}

async fn sweep_git_entry(
    entry: &PluginRegistryEntry,
    url: &str,
    fetch: bool,
    live: bool,
    seen_manifests: &mut BTreeSet<PathBuf>,
) -> Option<SweepEntryOutcome> {
    let cached = plugins_data_dir().join(&entry.name);
    let mut stage_opt: Option<TempStageGuard> = None;
    let (target_dir, writable) = if fetch {
        match fetch_git_entry_stage(entry, url) {
            Ok((confined, stage)) => {
                stage_opt = Some(stage);
                (confined, false)
            }
            Err(early) => return Some(*early),
        }
    } else {
        match resolve_cached_plugin_dir(&cached, entry.subdir.as_deref()) {
            Ok(Some(dir)) => {
                if !seen_manifests.insert(dir.clone()) {
                    return None;
                }
                (dir, true)
            }
            Ok(None) => {
                let (rep, patch) = registry_single_report(
                    entry,
                    CompatCode::RegistryEntryUnfetched,
                    Severity::Warning,
                    "source",
                    format!(
                        "remote plugin '{}' is not cached locally; pass --fetch to clone & sweep",
                        entry.name
                    ),
                );
                return Some((rep, patch, false));
            }
            Err(e) => {
                let (rep, patch) = registry_single_report(
                    entry,
                    CompatCode::RegistrySourceInvalid,
                    Severity::Error,
                    "subdir",
                    e,
                );
                return Some((rep, patch, false));
            }
        }
    };

    let (rep, patch) = check_plugin_dir(
        &target_dir,
        &entry.name,
        Some(entry.source.clone()),
        entry.issue_target.clone(),
        live,
    )
    .await;
    drop(stage_opt);
    Some((rep, patch, writable))
}

pub(super) async fn sweep_registry_entry(
    entry: &PluginRegistryEntry,
    registry_dir: Option<&Path>,
    fetch: bool,
    live: bool,
    seen_manifests: &mut BTreeSet<PathBuf>,
) -> Option<(CompatPluginReport, Option<(String, String, PathBuf)>, bool)> {
    let src_kind = match resolve_entry_source(&entry.source, registry_dir) {
        Ok(k) => k,
        Err(e) => {
            let (rep, patch) = registry_single_report(
                entry,
                CompatCode::RegistrySourceInvalid,
                Severity::Error,
                "source",
                e,
            );
            return Some((rep, patch, false));
        }
    };

    match src_kind {
        PluginSourceKind::Local(root_dir) | PluginSourceKind::BundleDir(root_dir) => {
            let target_dir = match resolve_subdir_confined(&root_dir, entry.subdir.as_deref()) {
                Ok(d) => d,
                Err(e) => {
                    let (rep, patch) = registry_single_report(
                        entry,
                        CompatCode::RegistrySourceInvalid,
                        Severity::Error,
                        "subdir",
                        e,
                    );
                    return Some((rep, patch, false));
                }
            };
            if !seen_manifests.insert(target_dir.clone()) {
                return None;
            }
            let (rep, patch) = check_plugin_dir(
                &target_dir,
                &entry.name,
                Some(entry.source.clone()),
                entry.issue_target.clone(),
                live,
            )
            .await;
            Some((rep, patch, true))
        }
        PluginSourceKind::Git { url, .. } => {
            sweep_git_entry(entry, &url, fetch, live, seen_manifests).await
        }
        PluginSourceKind::BundleArchive(path) => {
            let (rep, patch) = registry_single_report(
                entry,
                CompatCode::RegistrySourceInvalid,
                Severity::Error,
                "source",
                format!(
                    "registry source '{}' must be a plugin directory or Git repo, not archive {}",
                    entry.name,
                    path.display()
                ),
            );
            Some((rep, patch, false))
        }
    }
}
