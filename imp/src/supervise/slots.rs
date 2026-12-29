//! Atomic LKG slot symlink layout (`slots/{current,lkg,lkg.prev,staging-*}`)
//! and crash-safe `update_journal.json` WAL management (`U1`).

use super::{ensure_private_dir_strict, now_epoch_ms, SuperviseLayout, TMP_SEQ};
use crate::runtime::write_file_atomic_mode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

const MAX_SLOT_ID_BYTES: usize = 96;
pub const SLOT_MANIFEST_FILENAME: &str = "slot-manifest.json";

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
pub fn atomic_symlink_replace(target: &Path, link_path: &Path) -> Result<(), String> {
    let parent = link_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("symlink '{}' has no parent directory", link_path.display()))?;
    ensure_private_dir_strict(parent)?;
    let link_name = link_path.file_name().and_then(|s| s.to_str()).unwrap_or("slot");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{link_name}.tmp.{}.{seq}", std::process::id()));
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, &tmp).map_err(|e| {
        format!("failed to create temp symlink '{}' -> '{}': {e}", tmp.display(), target.display())
    })?;
    #[cfg(not(unix))]
    return Err("symlink slot swaps require a Unix platform".into());

    if let Err(e) = fs::rename(&tmp, link_path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to replace symlink '{}': {e}", link_path.display()));
    }
    fsync_dir(parent);
    Ok(())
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
