//! Confined atomic `<ui_dir>/widgets/<slug>.view.json` disk mirror (synced by canonical
//! `spec_sha256`), portable `exports/<slug>-<ts>/` archives, and crash-safe `.trash/<slug>-<ts>/`
//! move/restore/purge helpers (`specs/views.md` §§6.1, 6.4.2, 10 `OD-2(A)` & `OD-7(A)`).
//!
//! All filesystem operations validate `slug` / relative paths strictly, refuse symlinks on every
//! intermediate and target segment, and verify confinement under canonical `ui_dir` via
//! `canonical_root_check`.

use crate::model::{
    MirrorSyncState, TrashedFileEntry, ERR_UNSAFE_PATH,
};
use crate::validate::{canonical_spec_sha256, is_confined_rel_path, validate_slug};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

/// Returns the canonical relative disk-mirror path `"widgets/<slug>.view.json"` for `slug`.
pub fn mirror_rel_path_for_slug(slug: &str) -> Result<String, String> {
    validate_slug(slug)?;
    Ok(format!("widgets/{slug}.view.json"))
}

/// Returns the canonical relative `.trash/` directory `".trash/<slug>-<ts_ms>"` for `slug`.
pub fn trash_rel_dir_for_slug(slug: &str, ts_ms: i64) -> Result<String, String> {
    validate_slug(slug)?;
    if ts_ms < 0 {
        return Err(format!("{ERR_UNSAFE_PATH}: trash timestamp must be non-negative"));
    }
    Ok(format!(".trash/{slug}-{ts_ms}"))
}

/// Returns the canonical relative `exports/` directory `"exports/<slug>-<ts_ms>"` for `slug`.
pub fn export_rel_dir_for_slug(slug: &str, ts_ms: i64) -> Result<String, String> {
    validate_slug(slug)?;
    if ts_ms < 0 {
        return Err(format!("{ERR_UNSAFE_PATH}: export timestamp must be non-negative"));
    }
    Ok(format!("exports/{slug}-{ts_ms}"))
}

fn ensure_canonical_ui_dir(ui_dir: &Path) -> Result<PathBuf, String> {
    if let Ok(meta) = std::fs::symlink_metadata(ui_dir) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{ERR_UNSAFE_PATH}: refusing symlinked UI directory '{}'",
                ui_dir.display()
            ));
        }
        if !meta.is_dir() {
            return Err(format!(
                "{ERR_UNSAFE_PATH}: UI path '{}' is not a directory",
                ui_dir.display()
            ));
        }
    } else {
        std::fs::create_dir_all(ui_dir).map_err(|e| {
            format!("failed to create UI directory '{}': {e}", ui_dir.display())
        })?;
    }
    ui_dir
        .canonicalize()
        .map_err(|e| format!("failed to canonicalize UI directory '{}': {e}", ui_dir.display()))
}

fn ensure_confined_subdir(canonical_root: &Path, rel_dir: &str) -> Result<PathBuf, String> {
    if !is_confined_rel_path(rel_dir, None, false) {
        return Err(format!(
            "{ERR_UNSAFE_PATH}: relative directory '{rel_dir}' is not confined"
        ));
    }
    let mut cur = canonical_root.to_path_buf();
    for seg in rel_dir.split('/') {
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "{ERR_UNSAFE_PATH}: refusing symlinked directory '{}'",
                    cur.display()
                ));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(format!(
                    "{ERR_UNSAFE_PATH}: path '{}' is not a directory",
                    cur.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Err(ce) = std::fs::create_dir(&cur) {
                    if ce.kind() != std::io::ErrorKind::AlreadyExists {
                        return Err(format!("failed to create '{}': {ce}", cur.display()));
                    }
                }
                let meta = std::fs::symlink_metadata(&cur)
                    .map_err(|e| format!("failed to stat '{}': {e}", cur.display()))?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(format!(
                        "{ERR_UNSAFE_PATH}: path '{}' is not a regular directory",
                        cur.display()
                    ));
                }
            }
            Err(e) => {
                return Err(format!("failed to inspect '{}': {e}", cur.display()));
            }
        }
    }
    canonical_root_check(&cur, canonical_root)
        .map_err(|e| format!("{ERR_UNSAFE_PATH}: {e}"))
}

/// Resolves an existing confined regular file under `canonical_root`, rejecting any symlink along
/// the path or at the leaf. Returns `Ok(None)` if the file or a parent directory does not exist.
fn resolve_existing_confined_file(
    canonical_root: &Path,
    rel_path: &str,
) -> Result<Option<PathBuf>, String> {
    if !is_confined_rel_path(rel_path, None, false) {
        return Err(format!(
            "{ERR_UNSAFE_PATH}: relative path '{rel_path}' is not confined"
        ));
    }
    let mut cur = canonical_root.to_path_buf();
    let parts: Vec<&str> = rel_path.split('/').collect();
    for (idx, seg) in parts.iter().enumerate() {
        cur.push(seg);
        let is_last = idx + 1 == parts.len();
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "{ERR_UNSAFE_PATH}: refusing symlink '{}'",
                    cur.display()
                ));
            }
            Ok(meta) if is_last => {
                if !meta.is_file() {
                    return Err(format!(
                        "{ERR_UNSAFE_PATH}: expected regular file at '{}'",
                        cur.display()
                    ));
                }
            }
            Ok(meta) => {
                if !meta.is_dir() {
                    return Err(format!(
                        "{ERR_UNSAFE_PATH}: expected directory at '{}'",
                        cur.display()
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("failed to inspect '{}': {e}", cur.display())),
        }
    }
    let confined = canonical_root_check(&cur, canonical_root)
        .map_err(|e| format!("{ERR_UNSAFE_PATH}: {e}"))?;
    Ok(Some(confined))
}

fn atomic_write_in_dir(
    canonical_root: &Path,
    confined_dir: &Path,
    file_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    if file_name.is_empty()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name == "."
        || file_name == ".."
    {
        return Err(format!("{ERR_UNSAFE_PATH}: invalid file name '{file_name}'"));
    }
    let dest = confined_dir.join(file_name);
    if let Ok(meta) = std::fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{ERR_UNSAFE_PATH}: refusing to overwrite symlink '{}'",
                dest.display()
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "{ERR_UNSAFE_PATH}: target '{}' is not a regular file",
                dest.display()
            ));
        }
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = confined_dir.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("failed to create temp file '{}': {e}", tmp.display()))?;
    if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to write '{}': {e}", tmp.display()));
    }
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, &dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to rename into '{}': {e}", dest.display()));
    }
    canonical_root_check(&dest, canonical_root)
        .map_err(|e| format!("{ERR_UNSAFE_PATH}: {e}"))
}

/// Atomically writes `<ui_dir>/widgets/<slug>.view.json` (skipping redundant writes when the
/// existing regular file already matches `expected_sha256`). Returns the relative mirror path.
pub fn write_spec_mirror(
    ui_dir: &Path,
    slug: &str,
    spec: &Value,
    expected_sha256: &str,
) -> Result<String, String> {
    let rel = mirror_rel_path_for_slug(slug)?;
    let root = ensure_canonical_ui_dir(ui_dir)?;
    if let Some(existing) = resolve_existing_confined_file(&root, &rel)? {
        if let Ok(raw) = std::fs::read_to_string(&existing) {
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                if canonical_spec_sha256(&parsed) == expected_sha256 {
                    return Ok(rel);
                }
            }
        }
    }
    let widgets_dir = ensure_confined_subdir(&root, "widgets")?;
    let pretty = serde_json::to_string_pretty(spec)
        .map_err(|e| format!("failed to encode view spec JSON: {e}"))?;
    let file_name = format!("{slug}.view.json");
    let _ = atomic_write_in_dir(&root, &widgets_dir, &file_name, format!("{pretty}\n").as_bytes())?;
    Ok(rel)
}

/// Inspects the sync state of `<ui_dir>/widgets/<slug>.view.json` against `expected_sha256`.
pub fn check_spec_mirror(
    ui_dir: &Path,
    slug: &str,
    expected_sha256: &str,
) -> Result<MirrorSyncState, String> {
    let rel = mirror_rel_path_for_slug(slug)?;
    if !ui_dir.exists() {
        return Ok(MirrorSyncState::MissingOnDisk);
    }
    let root = ensure_canonical_ui_dir(ui_dir)?;
    let Some(path) = resolve_existing_confined_file(&root, &rel)? else {
        return Ok(MirrorSyncState::MissingOnDisk);
    };
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read mirror '{}': {e}", path.display()))?;
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return Ok(MirrorSyncState::DriftedOnDisk);
    };
    if canonical_spec_sha256(&parsed) == expected_sha256 {
        Ok(MirrorSyncState::InSync)
    } else {
        Ok(MirrorSyncState::DriftedOnDisk)
    }
}

/// Computes the deterministic flat filename used inside `.trash/<slug>-<ts>/` for `rel_path`.
pub fn trash_entry_name(index: usize, rel_path: &str) -> Result<String, String> {
    if !is_confined_rel_path(rel_path, None, false) {
        return Err(format!("{ERR_UNSAFE_PATH}: unsafe rel_path '{rel_path}'"));
    }
    let base = rel_path.rsplit('/').next().unwrap_or("artifact");
    Ok(format!("{index:03}_{base}"))
}

/// Returns the byte length of a confined regular file under `ui_dir`, or `0` if absent.
pub fn confined_file_len(ui_dir: &Path, rel_path: &str) -> u64 {
    if !ui_dir.exists() {
        return 0;
    }
    let Ok(root) = ensure_canonical_ui_dir(ui_dir) else {
        return 0;
    };
    resolve_existing_confined_file(&root, rel_path)
        .ok()
        .flatten()
        .and_then(|p| std::fs::symlink_metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0)
}

/// Idempotently moves each existing confined `entries` file into `<ui_dir>/<trash_rel_dir>/`.
/// Already-moved files (present in `.trash/` and absent at original location) succeed cleanly on
/// crash-recovery replay.
pub fn move_files_to_trash(
    ui_dir: &Path,
    trash_rel_dir: &str,
    entries: &[TrashedFileEntry],
    manifest_json: &Value,
) -> Result<(), String> {
    if !trash_rel_dir.starts_with(".trash/") || !is_confined_rel_path(trash_rel_dir, None, false) {
        return Err(format!(
            "{ERR_UNSAFE_PATH}: trash dir '{trash_rel_dir}' must be confined under '.trash/'"
        ));
    }
    let root = ensure_canonical_ui_dir(ui_dir)?;
    let trash_dir = ensure_confined_subdir(&root, trash_rel_dir)?;
    let manifest_bytes = serde_json::to_vec_pretty(manifest_json)
        .map_err(|e| format!("encode trash manifest: {e}"))?;
    let _ = atomic_write_in_dir(&root, &trash_dir, "manifest.json", &manifest_bytes)?;

    for entry in entries {
        let Some(src) = resolve_existing_confined_file(&root, &entry.original_rel_path)? else {
            continue;
        };
        if entry.trash_file_name.contains('/')
            || entry.trash_file_name.contains('\\')
            || entry.trash_file_name == ".."
            || entry.trash_file_name == "."
        {
            return Err(format!(
                "{ERR_UNSAFE_PATH}: invalid trash_file_name '{}'",
                entry.trash_file_name
            ));
        }
        let dst = trash_dir.join(&entry.trash_file_name);
        if let Ok(meta) = std::fs::symlink_metadata(&dst) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "{ERR_UNSAFE_PATH}: refusing symlink in trash '{}'",
                    dst.display()
                ));
            }
        }
        std::fs::rename(&src, &dst).map_err(|e| {
            format!(
                "failed to move '{}' into '{}': {e}",
                src.display(),
                dst.display()
            )
        })?;
        let _ = canonical_root_check(&dst, &root).map_err(|e| format!("{ERR_UNSAFE_PATH}: {e}"))?;
    }
    Ok(())
}

/// Idempotently restores files from `<ui_dir>/<trash_rel_dir>/` back to their confined original
/// relative paths and removes the emptied trash directory.
pub fn restore_files_from_trash(
    ui_dir: &Path,
    trash_rel_dir: &str,
    entries: &[TrashedFileEntry],
) -> Result<Vec<String>, String> {
    if !trash_rel_dir.starts_with(".trash/") || !is_confined_rel_path(trash_rel_dir, None, false) {
        return Err(format!(
            "{ERR_UNSAFE_PATH}: trash dir '{trash_rel_dir}' must be confined under '.trash/'"
        ));
    }
    if !ui_dir.exists() {
        return Ok(Vec::new());
    }
    let root = ensure_canonical_ui_dir(ui_dir)?;
    let mut restored = Vec::new();
    for entry in entries {
        let trash_file_rel = format!("{trash_rel_dir}/{}", entry.trash_file_name);
        let Some(src) = resolve_existing_confined_file(&root, &trash_file_rel)? else {
            continue;
        };
        if !is_confined_rel_path(&entry.original_rel_path, None, false) {
            return Err(format!(
                "{ERR_UNSAFE_PATH}: invalid original_rel_path '{}'",
                entry.original_rel_path
            ));
        }
        let parent_dir = match entry.original_rel_path.rsplit_once('/') {
            Some((dir, _)) => ensure_confined_subdir(&root, dir)?,
            None => root.clone(),
        };
        let leaf = entry
            .original_rel_path
            .rsplit('/')
            .next()
            .ok_or_else(|| format!("{ERR_UNSAFE_PATH}: empty leaf"))?;
        let dst = parent_dir.join(leaf);
        if let Ok(meta) = std::fs::symlink_metadata(&dst) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "{ERR_UNSAFE_PATH}: refusing to restore over symlink '{}'",
                    dst.display()
                ));
            }
        }
        std::fs::rename(&src, &dst).map_err(|e| {
            format!(
                "failed to restore '{}' to '{}': {e}",
                src.display(),
                dst.display()
            )
        })?;
        restored.push(entry.original_rel_path.clone());
    }
    let _ = purge_trash_dir(ui_dir, trash_rel_dir)?;
    Ok(restored)
}

/// Idempotently removes a confined `<ui_dir>/.trash/<slug>-<ts>` directory and its regular files.
pub fn purge_trash_dir(ui_dir: &Path, trash_rel_dir: &str) -> Result<bool, String> {
    if !trash_rel_dir.starts_with(".trash/")
        || trash_rel_dir == ".trash"
        || trash_rel_dir == ".trash/"
        || !is_confined_rel_path(trash_rel_dir, None, false)
    {
        return Err(format!(
            "{ERR_UNSAFE_PATH}: trash dir '{trash_rel_dir}' must be confined under '.trash/<entry>'"
        ));
    }
    if !ui_dir.exists() {
        return Ok(false);
    }
    let root = ensure_canonical_ui_dir(ui_dir)?;
    let mut cur = root.clone();
    for seg in trash_rel_dir.split('/') {
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "{ERR_UNSAFE_PATH}: refusing to purge symlinked trash path '{}'",
                    cur.display()
                ));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(format!(
                    "{ERR_UNSAFE_PATH}: trash path '{}' is not a directory",
                    cur.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("failed to inspect '{}': {e}", cur.display())),
        }
    }
    let confined =
        canonical_root_check(&cur, &root).map_err(|e| format!("{ERR_UNSAFE_PATH}: {e}"))?;
    for entry in std::fs::read_dir(&confined)
        .map_err(|e| format!("failed to read trash dir '{}': {e}", confined.display()))?
    {
        let entry = entry.map_err(|e| format!("trash dir entry: {e}"))?;
        let p = entry.path();
        let meta = std::fs::symlink_metadata(&p)
            .map_err(|e| format!("stat trash entry '{}': {e}", p.display()))?;
        if meta.file_type().is_symlink() || meta.is_file() {
            std::fs::remove_file(&p)
                .map_err(|e| format!("remove trash file '{}': {e}", p.display()))?;
        } else {
            return Err(format!(
                "{ERR_UNSAFE_PATH}: unexpected subdirectory '{}' inside trash entry",
                p.display()
            ));
        }
    }
    std::fs::remove_dir(&confined)
        .map_err(|e| format!("remove trash dir '{}': {e}", confined.display()))?;
    Ok(true)
}

/// Idempotently removes a list of confined files under `ui_dir` (staged through `.trash/` then
/// purged, used by `purge_now` and crash-recovery replay).
pub fn purge_confined_files(
    ui_dir: &Path,
    slug: &str,
    ts_ms: i64,
    entries: &[TrashedFileEntry],
    manifest_json: &Value,
) -> Result<(), String> {
    let stage_rel = trash_rel_dir_for_slug(slug, ts_ms)?;
    move_files_to_trash(ui_dir, &stage_rel, entries, manifest_json)?;
    let _ = purge_trash_dir(ui_dir, &stage_rel)?;
    Ok(())
}

/// Writes a portable JSON + Markdown export archive under `<ui_dir>/exports/<slug>-<ts>/` before
/// `export_then_purge` transitions owned data to `.trash/`.
pub fn write_export_archive(
    ui_dir: &Path,
    export_rel_dir: &str,
    bundle_json: &Value,
    markdown_rel_paths: &[String],
) -> Result<(), String> {
    if !export_rel_dir.starts_with("exports/") || !is_confined_rel_path(export_rel_dir, None, false)
    {
        return Err(format!(
            "{ERR_UNSAFE_PATH}: export dir '{export_rel_dir}' must be confined under 'exports/'"
        ));
    }
    let root = ensure_canonical_ui_dir(ui_dir)?;
    let exp_dir = ensure_confined_subdir(&root, export_rel_dir)?;
    let encoded = serde_json::to_vec_pretty(bundle_json)
        .map_err(|e| format!("encode export bundle: {e}"))?;
    let _ = atomic_write_in_dir(&root, &exp_dir, "bundle.json", &encoded)?;
    for (idx, rel) in markdown_rel_paths.iter().enumerate() {
        if let Some(src) = resolve_existing_confined_file(&root, rel)? {
            let bytes = std::fs::read(&src)
                .map_err(|e| format!("read owned markdown '{}': {e}", src.display()))?;
            let fname = trash_entry_name(idx, rel)?;
            let _ = atomic_write_in_dir(&root, &exp_dir, &fname, &bytes)?;
        }
    }
    Ok(())
}
