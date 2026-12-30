//! Atomic LKG slot symlink layout (`slots/{current,lkg,lkg.prev,staging-*}`)
//! and crash-safe `update_journal.json` WAL management (`U1`).

use super::{ensure_private_dir_strict, now_epoch_ms, SuperviseLayout, TMP_SEQ};
use crate::runtime::write_file_atomic_mode;
use impromptu_services::auto_update::{load_install_metadata, INSTALL_METADATA_FILENAME};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

const MAX_SLOT_ID_BYTES: usize = 96;
pub const SLOT_MANIFEST_FILENAME: &str = "slot-manifest.json";
/// Environment variable overriding the installed `imp` CLI binary directory (matches `install.sh`).
pub const ENV_IMP_INSTALL_DIR: &str = "IMP_INSTALL_DIR";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotManifest {
    pub schema_version: u32,
    pub slot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_sha: Option<String>,
    pub bin_sha256: String,
    pub created_at_ms: u64,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateJournalPhase {
    Staging,
    Draining,
    Stopping,
    Swapping,
    Restarting,
    Rehydrating,
    RollingBack,
    Complete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateJournal {
    pub schema_version: u32,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lkg_prev_slot: Option<String>,
    pub target_slot: String,
    pub phase: UpdateJournalPhase,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotPromotionReport {
    pub run_id: String,
    pub new_slot: String,
    pub prev_slot: Option<String>,
    pub lkg_slot: Option<String>,
    pub lkg_prev_slot: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackReport {
    pub restored_slot: String,
    pub quarantined_slot: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum JournalRecoveryOutcome {
    None,
    RolledBack {
        from_slot: String,
        restored_slot: String,
        interrupted_phase: UpdateJournalPhase,
    },
    AbortedPreSwap {
        interrupted_phase: UpdateJournalPhase,
    },
    CleanedComplete,
}

pub fn validate_slot_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SLOT_ID_BYTES
        || trimmed == "."
        || trimmed == ".."
        || trimmed == "current"
        || trimmed == "lkg"
        || trimmed == "lkg.prev"
        || trimmed.starts_with("staging-")
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("invalid slot id '{raw}'"));
    }
    Ok(trimmed.to_string())
}

pub fn read_slot_symlink(link_path: &Path) -> Result<Option<String>, String> {
    match fs::symlink_metadata(link_path) {
        Ok(meta) => {
            if !meta.file_type().is_symlink() {
                return Err(format!("slot pointer '{}' is not a symlink", link_path.display()));
            }
            let target = fs::read_link(link_path)
                .map_err(|e| format!("failed to read symlink '{}': {e}", link_path.display()))?;
            let name = target
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| format!("invalid symlink target '{}'", target.display()))?;
            Ok(Some(validate_slot_id(name)?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("failed to stat slot link '{}': {e}", link_path.display())),
    }
}

fn fsync_dir(dir: &Path) {
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Atomically replaces `link_path` with a symlink pointing to `target` via `rename(2)`.
fn atomic_symlink_replace_io(
    target: &Path,
    link_path: &Path,
    parent: &Path,
) -> Result<(), (PathBuf, std::io::Error)> {
    let link_name = link_path.file_name().and_then(|s| s.to_str()).unwrap_or("slot");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{link_name}.tmp.{}.{seq}", std::process::id()));
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, &tmp).map_err(|e| (tmp.clone(), e))?;
    #[cfg(not(unix))]
    return Err((
        tmp,
        std::io::Error::new(
            ErrorKind::Unsupported,
            "symlink slot swaps require a Unix platform",
        ),
    ));

    if let Err(e) = fs::rename(&tmp, link_path) {
        let _ = fs::remove_file(&tmp);
        return Err((link_path.to_path_buf(), e));
    }
    fsync_dir(parent);
    Ok(())
}

/// Atomically replaces `link_path` with a symlink pointing to `target` via `rename(2)`.
pub fn atomic_symlink_replace(target: &Path, link_path: &Path) -> Result<(), String> {
    let parent = link_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("symlink '{}' has no parent directory", link_path.display()))?;
    ensure_private_dir_strict(parent)?;
    atomic_symlink_replace_io(target, link_path, parent).map_err(|(path, e)| {
        if path == link_path {
            format!("failed to replace symlink '{}': {e}", link_path.display())
        } else {
            format!("failed to create temp symlink '{}' -> '{}': {e}", path.display(), target.display())
        }
    })
}

pub fn write_update_journal(path: &Path, journal: &UpdateJournal) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(journal).map_err(|e| e.to_string())?;
    write_file_atomic_mode(path, &json, true)?;
    if let Some(parent) = path.parent() {
        fsync_dir(parent);
    }
    Ok(())
}

pub fn read_update_journal(path: &Path) -> Result<Option<UpdateJournal>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => {
            let j: UpdateJournal = serde_json::from_str(&raw)
                .map_err(|e| format!("corrupt update journal '{}': {e}", path.display()))?;
            Ok(Some(j))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("failed to read update journal '{}': {e}", path.display())),
    }
}

/// Atomically promotes a staged slot (`staging_dir`) to `slots/current`, rotating
/// `slots/lkg` and `slots/lkg.prev` while recording `update_journal.json` WAL phases.
pub fn promote_slot_with_wal(
    layout: &SuperviseLayout,
    run_id: &str,
    staging_dir: &Path,
    new_slot_id: &str,
) -> Result<SlotPromotionReport, String> {
    promote_slot_with_wal_opts(layout, run_id, staging_dir, new_slot_id, false)
}

/// Variant of [`promote_slot_with_wal`] that optionally replaces an existing
/// `.failed`-quarantined target slot directory when `--force` is set (never replacing
/// active `slots/current`, `slots/lkg`, or `slots/lkg.prev`).
pub fn promote_slot_with_wal_opts(
    layout: &SuperviseLayout,
    run_id: &str,
    staging_dir: &Path,
    new_slot_id: &str,
    allow_replace_quarantined: bool,
) -> Result<SlotPromotionReport, String> {
    let new_slot = validate_slot_id(new_slot_id)?;
    ensure_private_dir_strict(&layout.slots_dir)?;
    ensure_private_dir_strict(&layout.run_dir)?;

    let prev_slot = read_slot_symlink(&layout.current_slot_link())?;
    let prev_lkg = read_slot_symlink(&layout.lkg_slot_link())?;
    let prev_lkg_prev = read_slot_symlink(&layout.lkg_prev_slot_link())?;

    let final_slot_dir = layout.slots_dir.join(&new_slot);
    if staging_dir != final_slot_dir {
        if !staging_dir.is_dir() {
            return Err(format!("staging slot '{}' is not a directory", staging_dir.display()));
        }
        if final_slot_dir.exists() {
            let is_live_or_lkg = [prev_slot.as_deref(), prev_lkg.as_deref(), prev_lkg_prev.as_deref()]
                .into_iter()
                .flatten()
                .any(|s| s == new_slot);
            if allow_replace_quarantined && !is_live_or_lkg && is_slot_quarantined(layout, &new_slot)
            {
                let displaced = layout
                    .slots_dir
                    .join(format!("replaced-{}-{}", new_slot, now_epoch_ms()));
                fs::rename(&final_slot_dir, &displaced).map_err(|e| {
                    format!(
                        "failed displacing quarantined slot '{}' -> '{}': {e}",
                        final_slot_dir.display(),
                        displaced.display()
                    )
                })?;
                let _ = fs::remove_dir_all(&displaced);
            } else {
                return Err(format!("target slot '{}' already exists", final_slot_dir.display()));
            }
        }
        fs::rename(staging_dir, &final_slot_dir).map_err(|e| {
            format!(
                "failed to move staging slot '{}' -> '{}': {e}",
                staging_dir.display(),
                final_slot_dir.display()
            )
        })?;
        fsync_dir(&layout.slots_dir);
    } else if !final_slot_dir.is_dir() {
        return Err(format!("target slot '{}' is not a directory", final_slot_dir.display()));
    }

    let now = now_epoch_ms();
    let mut journal = UpdateJournal {
        schema_version: 1,
        run_id: run_id.to_string(),
        prev_slot: prev_slot.clone(),
        lkg_prev_slot: prev_lkg.clone(),
        target_slot: new_slot.clone(),
        phase: UpdateJournalPhase::Swapping,
        started_at_ms: now,
        updated_at_ms: now,
        error: None,
    };
    write_update_journal(&layout.update_journal_path, &journal)?;

    let mut new_lkg_prev = read_slot_symlink(&layout.lkg_prev_slot_link())?;
    let mut new_lkg = prev_lkg.clone();
    if let Some(ref s_old) = prev_slot {
        if s_old != &new_slot {
            if let Some(ref l_old) = prev_lkg {
                if l_old != s_old {
                    atomic_symlink_replace(Path::new(l_old), &layout.lkg_prev_slot_link())?;
                    new_lkg_prev = Some(l_old.clone());
                }
            }
            atomic_symlink_replace(Path::new(s_old), &layout.lkg_slot_link())?;
            new_lkg = Some(s_old.clone());
        }
    }

    atomic_symlink_replace(Path::new(&new_slot), &layout.current_slot_link())?;

    journal.phase = UpdateJournalPhase::Restarting;
    journal.updated_at_ms = now_epoch_ms();
    write_update_journal(&layout.update_journal_path, &journal)?;

    Ok(SlotPromotionReport {
        run_id: run_id.to_string(),
        new_slot,
        prev_slot,
        lkg_slot: new_lkg,
        lkg_prev_slot: new_lkg_prev,
    })
}

pub fn complete_update_journal(layout: &SuperviseLayout) -> Result<(), String> {
    match fs::remove_file(&layout.update_journal_path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed to clear update journal: {e}")),
    }
}

/// Atomically restores `slots/current` -> `slots/lkg` (never deleting `lkg` or `lkg.prev`)
/// and writes a `.failed` quarantine marker inside `failed_slot` if distinct from `lkg`.
pub fn rollback_to_lkg(
    layout: &SuperviseLayout,
    failed_slot: Option<&str>,
    reason: &str,
) -> Result<RollbackReport, String> {
    let lkg_slot = read_slot_symlink(&layout.lkg_slot_link())?
        .ok_or_else(|| "cannot roll back: slots/lkg symlink is not set".to_string())?;
    let lkg_dir = layout.slots_dir.join(&lkg_slot);
    if !lkg_dir.is_dir() {
        return Err(format!("cannot roll back: slots/lkg target '{}' is missing", lkg_dir.display()));
    }

    let current_before = read_slot_symlink(&layout.current_slot_link())?;
    atomic_symlink_replace(Path::new(&lkg_slot), &layout.current_slot_link())?;

    let bad_candidate = failed_slot
        .map(validate_slot_id)
        .transpose()?
        .or_else(|| current_before.filter(|s| s != &lkg_slot));

    let mut quarantined_slot = None;
    if let Some(bad) = bad_candidate {
        if bad != lkg_slot {
            let bad_dir = layout.slots_dir.join(&bad);
            if bad_dir.is_dir() {
                let marker = bad_dir.join(".failed");
                let payload = json!({
                    "quarantined_at_ms": now_epoch_ms(),
                    "reason": reason,
                    "restored_lkg": lkg_slot,
                });
                let bytes = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;
                write_file_atomic_mode(&marker, &bytes, true)?;
                quarantined_slot = Some(bad);
            }
        }
    }

    complete_update_journal(layout)?;
    Ok(RollbackReport { restored_slot: lkg_slot, quarantined_slot })
}

fn cleanup_orphaned_staging_slots(slots_dir: &Path) {
    let Ok(entries) = fs::read_dir(slots_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with("staging-")
            && entry.file_type().is_ok_and(|ft| ft.is_dir())
        {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// Runs on supervisor startup: removes orphaned `staging-*` slots and recovers
/// from any interrupted `update_journal.json` WAL crash by restoring `slots/lkg`.
pub fn recover_update_journal_on_boot(
    layout: &SuperviseLayout,
) -> Result<JournalRecoveryOutcome, String> {
    if layout.slots_dir.is_dir() {
        cleanup_orphaned_staging_slots(&layout.slots_dir);
    }
    let Some(journal) = read_update_journal(&layout.update_journal_path)? else {
        return Ok(JournalRecoveryOutcome::None);
    };
    match journal.phase {
        UpdateJournalPhase::Swapping
        | UpdateJournalPhase::Restarting
        | UpdateJournalPhase::Rehydrating
        | UpdateJournalPhase::RollingBack => {
            let reason = format!(
                "recovered interrupted {:?} update run '{}' on supervisor boot",
                journal.phase, journal.run_id
            );
            let rb = match rollback_to_lkg(layout, Some(&journal.target_slot), &reason) {
                Ok(rb) => rb,
                Err(_) if journal.prev_slot.is_some() => {
                    let prev_id = validate_slot_id(journal.prev_slot.as_deref().unwrap_or_default())?;
                    atomic_symlink_replace(Path::new(&prev_id), &layout.lkg_slot_link())?;
                    rollback_to_lkg(layout, Some(&journal.target_slot), &reason)?
                }
                Err(e) => return Err(e),
            };
            Ok(JournalRecoveryOutcome::RolledBack {
                from_slot: journal.target_slot,
                restored_slot: rb.restored_slot,
                interrupted_phase: journal.phase,
            })
        }
        UpdateJournalPhase::Staging
        | UpdateJournalPhase::Draining
        | UpdateJournalPhase::Stopping => {
            complete_update_journal(layout)?;
            Ok(JournalRecoveryOutcome::AbortedPreSwap { interrupted_phase: journal.phase })
        }
        UpdateJournalPhase::Complete => {
            complete_update_journal(layout)?;
            Ok(JournalRecoveryOutcome::CleanedComplete)
        }
    }
}

fn is_executable_regular(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolves the active `imp` binary (`slots/current/bin/imp`, else `slots/lkg/bin/imp`,
/// else the running executable).
pub fn resolve_active_imp_binary(layout: &SuperviseLayout) -> Result<PathBuf, String> {
    for link in [layout.current_slot_link(), layout.lkg_slot_link()] {
        if let Ok(Some(slot)) = read_slot_symlink(&link) {
            let slot_dir = layout.slots_dir.join(&slot);
            let bin = slot_dir.join("bin/imp");
            if !slot_dir.join(".failed").exists() && is_executable_regular(&bin) {
                return Ok(bin);
            }
        }
    }
    std::env::current_exe().map_err(|e| format!("failed to locate running imp binary: {e}"))
}

pub fn validate_run_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("invalid update run_id '{raw}'"));
    }
    Ok(trimmed.to_string())
}

pub fn create_staging_slot_dir(layout: &SuperviseLayout, run_id: &str) -> Result<PathBuf, String> {
    let clean_run = validate_run_id(run_id)?;
    ensure_private_dir_strict(&layout.slots_dir)?;
    let dir = layout.slots_dir.join(format!("staging-{clean_run}"));
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| format!("failed clearing stale staging dir '{}': {e}", dir.display()))?;
    }
    ensure_private_dir_strict(&dir)?;
    ensure_private_dir_strict(&dir.join("bin"))?;
    Ok(dir)
}

pub fn cleanup_staging_slot_dir(staging_dir: &Path) {
    if staging_dir
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.starts_with("staging-"))
        && staging_dir.is_dir()
    {
        let _ = fs::remove_dir_all(staging_dir);
    }
}

pub fn write_slot_manifest(slot_dir: &Path, manifest: &SlotManifest) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(manifest).map_err(|e| e.to_string())?;
    write_file_atomic_mode(&slot_dir.join(SLOT_MANIFEST_FILENAME), &bytes, true)
}

pub fn read_slot_manifest(slot_dir: &Path) -> Result<Option<SlotManifest>, String> {
    let path = slot_dir.join(SLOT_MANIFEST_FILENAME);
    match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str::<SlotManifest>(&raw)
            .map(Some)
            .map_err(|e| format!("corrupt slot manifest '{}': {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("failed to read slot manifest '{}': {e}", path.display())),
    }
}

pub fn is_slot_quarantined(layout: &SuperviseLayout, slot_id: &str) -> bool {
    validate_slot_id(slot_id)
        .is_ok_and(|id| layout.slots_dir.join(id).join(".failed").exists())
}

pub fn list_quarantined_slots(layout: &SuperviseLayout) -> Vec<String> {
    let Ok(entries) = fs::read_dir(&layout.slots_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if entry.file_type().is_ok_and(|ft| ft.is_dir())
            && !name.starts_with("staging-")
            && entry.path().join(".failed").exists()
        {
            out.push(name);
        }
    }
    out.sort();
    out
}

pub fn update_journal_phase(
    layout: &SuperviseLayout,
    phase: UpdateJournalPhase,
    error: Option<&str>,
) -> Result<(), String> {
    let Some(mut journal) = read_update_journal(&layout.update_journal_path)? else {
        return Ok(());
    };
    journal.phase = phase;
    journal.updated_at_ms = now_epoch_ms();
    if let Some(err) = error {
        journal.error = Some(err.to_string());
    }
    write_update_journal(&layout.update_journal_path, &journal)
}

/// Lists installed slot directory names under `layout.slots_dir` (sorted), excluding
/// symlinks (`current`, `lkg`, `lkg.prev`), hidden temp files, and in-flight `staging-*` dirs.
pub fn list_installed_slots(layout: &SuperviseLayout) -> Result<Vec<String>, String> {
    let entries = match fs::read_dir(&layout.slots_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "failed reading slots dir '{}': {e}",
                layout.slots_dir.display()
            ));
        }
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed reading slots entry: {e}"))?;
        let ft = entry
            .file_type()
            .map_err(|e| format!("failed stating slot '{}': {e}", entry.path().display()))?;
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name.starts_with("staging-") {
            continue;
        }
        out.push(name);
    }
    out.sort();
    Ok(out)
}

fn slot_sort_timestamp_ms(slot_dir: &Path) -> u64 {
    if let Ok(Some(m)) = read_slot_manifest(slot_dir) {
        return m.created_at_ms;
    }
    fs::symlink_metadata(slot_dir)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Prunes retired slot directories exceeding `retain_slots` (`INV-CLOUD-12`), preserving
/// `current`, `lkg`, and `lkg.prev` in priority order and never touching in-flight `staging-*`
/// directories or following symlinks. Returns the sorted list of removed slot directory names.
pub fn prune_retired_slots(
    layout: &SuperviseLayout,
    retain_slots: usize,
) -> Result<Vec<String>, String> {
    prune_retired_slots_with_keep(layout, retain_slots, None)
}

/// Variant of [`prune_retired_slots`] that also gives `prefer_keep` (e.g. a freshly quarantined
/// `.failed` slot after rollback) priority ahead of older unreferenced slots when capacity remains.
pub fn prune_retired_slots_with_keep(
    layout: &SuperviseLayout,
    retain_slots: usize,
    prefer_keep: Option<&str>,
) -> Result<Vec<String>, String> {
    if retain_slots == 0 {
        return Err("retain_slots must be >= 1".into());
    }
    let installed = list_installed_slots(layout)?;
    if installed.len() <= retain_slots {
        return Ok(Vec::new());
    }

    let current = read_slot_symlink(&layout.current_slot_link())?;
    let lkg = read_slot_symlink(&layout.lkg_slot_link())?;
    let lkg_prev = read_slot_symlink(&layout.lkg_prev_slot_link())?;

    let mut keep = std::collections::BTreeSet::new();
    for candidate in [
        current.as_deref(),
        lkg.as_deref(),
        lkg_prev.as_deref(),
        prefer_keep,
    ]
    .into_iter()
    .flatten()
    {
        if keep.len() >= retain_slots {
            break;
        }
        if installed.iter().any(|s| s == candidate) {
            keep.insert(candidate.to_string());
        }
    }

    if keep.len() < retain_slots {
        let mut extras: Vec<(u64, String)> = installed
            .iter()
            .filter(|name| !keep.contains(*name))
            .map(|name| (slot_sort_timestamp_ms(&layout.slots_dir.join(name)), name.clone()))
            .collect();
        extras.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, name) in extras.into_iter().take(retain_slots - keep.len()) {
            keep.insert(name);
        }
    }

    // Clear dangling `lkg.prev` / `lkg` symlinks if `retain_slots < 3` forced eviction.
    for (link, target) in [
        (layout.lkg_prev_slot_link(), lkg_prev.as_deref()),
        (layout.lkg_slot_link(), lkg.as_deref()),
    ] {
        if let Some(t) = target {
            if !keep.contains(t) && current.as_deref() != Some(t) {
                let _ = fs::remove_file(&link);
            }
        }
    }

    let mut removed = Vec::new();
    for name in installed {
        if keep.contains(&name) || current.as_deref() == Some(name.as_str()) {
            continue;
        }
        let path = layout.slots_dir.join(&name);
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("failed stating slot '{}': {e}", path.display()))?;
        if !meta.file_type().is_dir() {
            continue;
        }
        fs::remove_dir_all(&path)
            .map_err(|e| format!("failed pruning retired slot '{}': {e}", path.display()))?;
        removed.push(name);
    }
    if !removed.is_empty() {
        fsync_dir(&layout.slots_dir);
    }
    removed.sort();
    Ok(removed)
}

/// Outcome of atomically keeping the installed `imp` CLI binary linked to `slots/current/bin/imp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliBinSyncStatus {
    Synced,
    AlreadySynced,
    SkippedInSlot,
    SkippedUnwritable,
    SkippedNoTarget,
}

/// Structured report describing how `imp upgrade` / `--rollback` synchronized the CLI binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliBinSyncReport {
    pub status: CliBinSyncStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<PathBuf>,
    pub slot_bin: PathBuf,
    pub symlinked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Read-only comparison between the installed/running CLI binary and `slots/{current,lkg}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliSlotDrift {
    pub cli_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_bin: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lkg_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lkg_prev_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_sha256: Option<String>,
    pub symlinked_to_slot: bool,
    pub drifted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift_reason: Option<String>,
}

fn absolutize_without_following_leaf(path: &Path) -> Option<PathBuf> {
    if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        std::env::current_dir().ok().map(|cwd| cwd.join(path))
    }
}

pub(super) fn is_path_parent_inside_dir(path: &Path, dir: &Path) -> bool {
    if path.starts_with(dir) {
        return true;
    }
    let Ok(canon_dir) = fs::canonicalize(dir) else {
        return false;
    };
    if let Some(parent) = path.parent() {
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            return canon_parent.starts_with(&canon_dir);
        }
    }
    false
}

fn is_syncable_installed_imp_path(path: &Path, slots_dir: &Path) -> bool {
    if path.file_name().and_then(|s| s.to_str()) != Some("imp") {
        return false;
    }
    if is_path_parent_inside_dir(path, slots_dir) {
        return false;
    }
    // Only auto-replace binaries sitting in a `bin/` install directory (e.g. `~/.local/bin/imp`,
    // `~/.cargo/bin/imp`, `/usr/local/bin/imp`) so dev build outputs (`target/debug/imp`,
    // `.../imp/imp`) and test runfiles are never overwritten without explicit `install.toml` or
    // `IMP_INSTALL_DIR`.
    let Some(parent) = path.parent() else {
        return false;
    };
    if parent.file_name().and_then(|s| s.to_str()) != Some("bin") || !parent.is_dir() {
        return false;
    }
    !path
        .components()
        .any(|c| c.as_os_str().to_string_lossy().ends_with(".runfiles"))
}

fn install_metadata_path_for(layout: &SuperviseLayout, cfg_path: Option<&Path>) -> PathBuf {
    if let Some(p) = cfg_path.or(layout.config_path.as_deref()) {
        if p.file_name().is_some() {
            return p.with_file_name(INSTALL_METADATA_FILENAME);
        }
    }
    layout.config_dir.join(INSTALL_METADATA_FILENAME)
}

fn paths_match_canonical(a: &Path, b: &Path) -> bool {
    let ca = fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

/// Resolves the installed `imp` CLI binary path to keep in sync with `slots/current/bin/imp`.
///
/// Precedence: explicit `IMP_INSTALL_DIR` -> explicit `cfg_path`'s `install.toml` `install_dir` ->
/// (only when `layout.state_dir` matches the default state directory, so non-default `--data-dir`
/// sandboxes never clobber the host CLI binary) ambient `install.toml` `install_dir` -> invoked
/// `argv[0]` / `current_exe` (when named `imp` inside a `bin/` dir outside `slots_dir`) ->
/// existing `$HOME/.local/bin/imp`.
pub fn resolve_cli_sync_target(
    layout: &SuperviseLayout,
    cfg_path: Option<&Path>,
    current_exe: Option<&Path>,
    argv0: Option<&Path>,
    install_dir_override: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = install_dir_override.filter(|d| !d.as_os_str().is_empty()) {
        if let Some(abs) = absolutize_without_following_leaf(dir) {
            return Some(abs.join("imp"));
        }
    }
    let is_default_state_dir = SuperviseLayout::resolve(cfg_path, None, None, None)
        .is_ok_and(|d| paths_match_canonical(&d.state_dir, &layout.state_dir));
    if cfg_path.is_some() || is_default_state_dir {
        let meta_path = install_metadata_path_for(layout, cfg_path);
        if let Ok(Some(meta)) = load_install_metadata(&meta_path) {
            if let Some(dir) = meta.install_dir {
                return Some(dir.join("imp"));
            }
        }
    }
    if !is_default_state_dir {
        return None;
    }
    if let Some(a0) = argv0.filter(|p| p.components().count() > 1) {
        if let Some(abs) = absolutize_without_following_leaf(a0) {
            if is_syncable_installed_imp_path(&abs, &layout.slots_dir) {
                return Some(abs);
            }
        }
    }
    if let Some(exe) = current_exe {
        if is_syncable_installed_imp_path(exe, &layout.slots_dir) {
            return Some(exe.to_path_buf());
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from) {
        let candidate = home.join(".local/bin/imp");
        if fs::symlink_metadata(&candidate).is_ok()
            && !is_path_parent_inside_dir(&candidate, &layout.slots_dir)
        {
            return Some(candidate);
        }
    }
    None
}

fn is_unwritable_io_error(err: &std::io::Error) -> bool {
    matches!(err.kind(), ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem)
}

/// Atomically links `target` to `<slots_dir>/current/bin/imp` via a sibling temp symlink and
/// `rename(2)` (never overwriting a running executable in place, avoiding `ETXTBSY`, and never
/// tightening permissions on the user's shared `bin/` directory).
pub fn sync_cli_binary_to_current_slot_at(
    layout: &SuperviseLayout,
    target: &Path,
) -> Result<CliBinSyncReport, String> {
    let slots_root = fs::canonicalize(&layout.slots_dir)
        .unwrap_or_else(|_| layout.slots_dir.clone());
    let slot_link_bin = slots_root.join("current/bin/imp");
    if !is_executable_regular(&slot_link_bin) {
        return Err(format!(
            "cannot sync CLI binary: active slot binary '{}' is missing or not executable",
            slot_link_bin.display()
        ));
    }
    if is_path_parent_inside_dir(target, &layout.slots_dir) {
        return Ok(CliBinSyncReport {
            status: CliBinSyncStatus::SkippedInSlot,
            target_path: Some(target.to_path_buf()),
            slot_bin: slot_link_bin,
            symlinked: false,
            detail: Some("CLI binary already lives inside slots directory".into()),
        });
    }
    if let Ok(meta) = fs::symlink_metadata(target) {
        if meta.is_dir() {
            return Err(format!(
                "refusing to replace directory '{}' with imp CLI symlink",
                target.display()
            ));
        }
        if meta.file_type().is_symlink()
            && fs::read_link(target).ok().as_deref() == Some(slot_link_bin.as_path())
            && fs::canonicalize(target).ok() == fs::canonicalize(&slot_link_bin).ok()
        {
            return Ok(CliBinSyncReport {
                status: CliBinSyncStatus::AlreadySynced,
                target_path: Some(target.to_path_buf()),
                slot_bin: slot_link_bin,
                symlinked: true,
                detail: None,
            });
        }
    }
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("CLI binary path '{}' has no parent directory", target.display()))?;
    if !parent.exists() {
        if let Err(e) = fs::create_dir_all(parent) {
            if is_unwritable_io_error(&e) {
                return Ok(CliBinSyncReport {
                    status: CliBinSyncStatus::SkippedUnwritable,
                    target_path: Some(target.to_path_buf()),
                    slot_bin: slot_link_bin,
                    symlinked: false,
                    detail: Some(format!(
                        "install directory '{}' is not writable ({e}); link manually to keep CLI in sync",
                        parent.display()
                    )),
                });
            }
            return Err(format!("failed creating install directory '{}': {e}", parent.display()));
        }
    }
    match atomic_symlink_replace_io(&slot_link_bin, target, parent) {
        Ok(()) => Ok(CliBinSyncReport {
            status: CliBinSyncStatus::Synced,
            target_path: Some(target.to_path_buf()),
            slot_bin: slot_link_bin,
            symlinked: true,
            detail: None,
        }),
        Err((_, e)) if is_unwritable_io_error(&e) => Ok(CliBinSyncReport {
            status: CliBinSyncStatus::SkippedUnwritable,
            target_path: Some(target.to_path_buf()),
            slot_bin: slot_link_bin,
            symlinked: false,
            detail: Some(format!(
                "CLI binary '{}' is not writable ({e}); re-link manually to avoid version drift",
                target.display()
            )),
        }),
        Err((path, e)) => Err(format!(
            "failed syncing CLI binary '{}' -> '{}' (at '{}'): {e}",
            target.display(),
            slot_link_bin.display(),
            path.display()
        )),
    }
}

/// Resolves the active process's installed `imp` CLI path and atomically links it to
/// `slots/current/bin/imp` when writable.
pub fn sync_cli_binary_to_current_slot(
    layout: &SuperviseLayout,
    cfg_path: Option<&Path>,
) -> Result<CliBinSyncReport, String> {
    let install_dir_env = std::env::var_os(ENV_IMP_INSTALL_DIR).map(PathBuf::from);
    let current_exe = std::env::current_exe().ok();
    let argv0 = std::env::args_os().next().map(PathBuf::from);
    let Some(target) = resolve_cli_sync_target(
        layout,
        cfg_path,
        current_exe.as_deref(),
        argv0.as_deref(),
        install_dir_env.as_deref(),
    ) else {
        let slot_bin = layout.current_slot_link().join("bin/imp");
        let in_slot = current_exe
            .as_deref()
            .is_some_and(|exe| is_path_parent_inside_dir(exe, &layout.slots_dir));
        return Ok(CliBinSyncReport {
            status: if in_slot {
                CliBinSyncStatus::SkippedInSlot
            } else {
                CliBinSyncStatus::SkippedNoTarget
            },
            target_path: if in_slot { current_exe } else { None },
            slot_bin,
            symlinked: false,
            detail: None,
        });
    };
    sync_cli_binary_to_current_slot_at(layout, &target)
}

/// Inspects whether the installed/running CLI binary matches `slots/current/bin/imp`.
pub fn inspect_cli_slot_drift(layout: &SuperviseLayout, cfg_path: Option<&Path>) -> CliSlotDrift {
    let cli_version = crate::build_version().to_string();
    let install_dir_env = std::env::var_os(ENV_IMP_INSTALL_DIR).map(PathBuf::from);
    let current_exe = std::env::current_exe().ok();
    let argv0 = std::env::args_os().next().map(PathBuf::from);
    let cli_bin = resolve_cli_sync_target(
        layout,
        cfg_path,
        current_exe.as_deref(),
        argv0.as_deref(),
        install_dir_env.as_deref(),
    )
    .or(current_exe);

    let current_slot = read_slot_symlink(&layout.current_slot_link()).ok().flatten();
    let lkg_slot = read_slot_symlink(&layout.lkg_slot_link()).ok().flatten();
    let lkg_prev_slot = read_slot_symlink(&layout.lkg_prev_slot_link()).ok().flatten();
    let Some(ref cur_name) = current_slot else {
        return CliSlotDrift {
            cli_version,
            cli_bin,
            current_slot: None,
            lkg_slot,
            lkg_prev_slot,
            slot_version: None,
            cli_sha256: None,
            slot_sha256: None,
            symlinked_to_slot: false,
            drifted: false,
            drift_reason: None,
        };
    };

    let slot_dir = layout.slots_dir.join(cur_name);
    let slot_bin = slot_dir.join("bin/imp");
    let manifest = read_slot_manifest(&slot_dir).ok().flatten();
    let slot_version = manifest
        .as_ref()
        .and_then(|m| m.version.clone().or_else(|| m.git_sha.clone()));
    if !slot_bin.is_file() {
        let drift_reason = Some(format!("slots/current ({cur_name}) is missing bin/imp"));
        return CliSlotDrift {
            cli_version,
            cli_bin,
            current_slot,
            lkg_slot,
            lkg_prev_slot,
            slot_version,
            cli_sha256: None,
            slot_sha256: manifest.map(|m| m.bin_sha256),
            symlinked_to_slot: false,
            drifted: true,
            drift_reason,
        };
    }

    let manifest_sha = manifest.map(|m| m.bin_sha256);
    let canon_slot = fs::canonicalize(&slot_bin).ok();
    let canon_cli = cli_bin.as_deref().and_then(|p| fs::canonicalize(p).ok());
    let same_inode = canon_slot.is_some() && canon_slot == canon_cli;
    let symlinked_to_slot = same_inode
        && cli_bin
            .as_deref()
            .and_then(|p| fs::symlink_metadata(p).ok())
            .is_some_and(|m| m.file_type().is_symlink());
    if same_inode {
        return CliSlotDrift {
            cli_version,
            cli_bin,
            current_slot,
            lkg_slot,
            lkg_prev_slot,
            slot_version,
            cli_sha256: manifest_sha.clone(),
            slot_sha256: manifest_sha,
            symlinked_to_slot,
            drifted: false,
            drift_reason: None,
        };
    }

    // Use exact byte comparison (inode/size fast path + streaming 256 KiB memcmp) instead of
    // running two full SHA-256 passes, so `imp status` stays sub-second even on large debug
    // binaries while still catching single-bit same-size differences.
    let (cli_sha256, slot_sha256, drifted, drift_reason) = match cli_bin.as_deref() {
        Some(cli) => match files_byte_equal(cli, &slot_bin) {
            Ok(true) => (manifest_sha.clone(), manifest_sha, false, None),
            Ok(false) => {
                let cli_len = fs::metadata(cli).map(|m| m.len()).ok();
                let slot_len = fs::metadata(&slot_bin).map(|m| m.len()).ok();
                let reason = match (cli_len, slot_len) {
                    (Some(cl), Some(sl)) if cl != sl => format!(
                        "CLI binary ({cl} bytes) differs from slots/current ({cur_name}, {sl} bytes)"
                    ),
                    _ => format!("CLI binary differs from slots/current ({cur_name}) contents"),
                };
                (None, manifest_sha, true, Some(reason))
            }
            Err(_) => (None, manifest_sha, false, None),
        },
        None => (None, manifest_sha, false, None),
    };
    CliSlotDrift {
        cli_version,
        cli_bin,
        current_slot,
        lkg_slot,
        lkg_prev_slot,
        slot_version,
        cli_sha256,
        slot_sha256,
        symlinked_to_slot,
        drifted,
        drift_reason,
    }
}

/// Returns `true` iff `a` and `b` are regular files with identical byte contents.
///
/// Checks `(dev, ino)` (Unix) and file length first, then streams 256 KiB chunks so
/// drift checks avoid double full-file SHA-256 hashing on large binaries while staying
/// strictly exact (even for same-size single-byte changes).
pub(crate) fn files_byte_equal(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let ma = fs::metadata(a)?;
    let mb = fs::metadata(b)?;
    if !ma.is_file() || !mb.is_file() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if ma.dev() == mb.dev() && ma.ino() == mb.ino() {
            return Ok(true);
        }
    }
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let mut fa = fs::File::open(a)?;
    let mut fb = fs::File::open(b)?;
    let mut buf_a = vec![0u8; 256 * 1024];
    let mut buf_b = vec![0u8; 256 * 1024];
    loop {
        let na = fa.read(&mut buf_a)?;
        if na == 0 {
            return Ok(fb.read(&mut buf_b[..1])? == 0);
        }
        match fb.read_exact(&mut buf_b[..na]) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e),
        }
        if buf_a[..na] != buf_b[..na] {
            return Ok(false);
        }
    }
}
