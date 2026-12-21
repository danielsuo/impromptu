//! Trajectory & spill-blob retention configuration and pruning for `impromptu_tape`.

use crate::{walk_files, ACTIVE_GRACE};
use chrono::{DateTime, Utc};
use impromptu_core::config::try_load_config_section;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tokio_util::sync::CancellationToken;
use walkdir::WalkDir;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TapeRetentionConfig {
    pub max_age_secs: u64,
    pub max_trajectories_bytes: u64,
    pub max_blobs_bytes: u64,
    pub prune_on_start: bool,
}

impl Default for TapeRetentionConfig {
    fn default() -> Self {
        let cap = 512 << 20;
        Self {
            max_age_secs: 7 * 86_400,
            max_trajectories_bytes: cap,
            max_blobs_bytes: cap,
            prune_on_start: true,
        }
    }
}

impl TapeRetentionConfig {
    pub fn load(path: Option<&Path>) -> Result<Self, String> {
        let Some(cfg) = path else {
            return Ok(Self::default());
        };
        let mut raw = try_load_config_section::<Value>(cfg, "tape")?;
        if let Some(obj) =
            raw.as_object_mut().filter(|o| o.get("enabled").is_some_and(Value::is_boolean))
        {
            obj.remove("enabled");
        }
        if raw.is_null() {
            Ok(Self::default())
        } else {
            serde_json::from_value(raw).map_err(|e| format!("invalid [tape]: {e}"))
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub trajectories_deleted: usize,
    pub sidecars_deleted: usize,
    pub blobs_deleted: usize,
    pub bytes_freed: u64,
    pub trajectories_retained: usize,
    pub trajectories_bytes_retained: u64,
    pub blobs_retained: usize,
    pub blobs_bytes_retained: u64,
}

impl PruneReport {
    pub fn summary_line(&self) -> String {
        format!(
            "pruned {} trajectory(ies), {} sidecar(s), {} blob(s) (freed {} B); retained {} trajectory(ies) ({} B), {} blob(s) ({} B)",
            self.trajectories_deleted, self.sidecars_deleted, self.blobs_deleted, self.bytes_freed,
            self.trajectories_retained, self.trajectories_bytes_retained, self.blobs_retained, self.blobs_bytes_retained,
        )
    }
}

fn rm_file(path: &Path, sz: u64, del: &mut usize, freed: &mut u64) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => (*del, *freed) = (*del + 1, *freed + sz),
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(format!("failed to remove {}: {err}", path.display())),
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PruneOutcome {
    Completed(PruneReport),
    Cancelled(PruneReport),
}

pub fn prune_tapes(root: &Path, cfg: &TapeRetentionConfig) -> Result<PruneReport, String> {
    match prune_tapes_until(root, cfg, &mut || false)? {
        PruneOutcome::Completed(rep) | PruneOutcome::Cancelled(rep) => Ok(rep),
    }
}

pub(crate) fn prune_tapes_with_cancel(
    root: &Path,
    cfg: &TapeRetentionConfig,
    cancel: &CancellationToken,
) -> Result<PruneOutcome, String> {
    prune_tapes_until(root, cfg, &mut || cancel.is_cancelled())
}

fn prune_tapes_until(
    root: &Path,
    cfg: &TapeRetentionConfig,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Result<PruneOutcome, String> {
    let (now, mut rep) = (SystemTime::now(), PruneReport::default());
    if is_cancelled() {
        return Ok(PruneOutcome::Cancelled(rep));
    }
    let max_age = (cfg.max_age_secs > 0).then(|| Duration::from_secs(cfg.max_age_secs));
    let stale = |mt| now.duration_since(mt).is_ok_and(|age| age >= ACTIVE_GRACE);
    let meta = |pt: &Path| fs::metadata(pt).ok().map(|md| (md.len(), md.modified().unwrap_or(now)));

    let mut blobs = Vec::new();
    for p in walk_files(&root.join("blobs"), Some(1)) {
        if is_cancelled() {
            return Ok(PruneOutcome::Cancelled(rep));
        }
        if p.extension() == Some(OsStr::new("json")) {
            if let Some((sz, mt)) = meta(&p) {
                blobs.push((p, sz, sz, mt, vec![]));
            }
        }
    }
    let (traj, mut entries) = (root.join("trajectories"), Vec::new());
    for pt in walk_files(&traj, None) {
        if is_cancelled() {
            return Ok(PruneOutcome::Cancelled(rep));
        }
        let Some((sz, mt)) = meta(&pt) else { continue };
        let nm = pt.file_name().unwrap_or_default().to_string_lossy();
        let seg =
            nm.strip_suffix(".segments.jsonl.gz").or_else(|| nm.strip_suffix(".segments.jsonl"));
        if seg.is_some_and(|st| !pt.with_file_name(format!("{st}.jsonl")).is_file() && stale(mt)) {
            rm_file(&pt, sz, &mut rep.sidecars_deleted, &mut rep.bytes_freed)?;
        } else if let Some(st) = nm.strip_suffix(".jsonl").filter(|_| seg.is_none()) {
            let sc: Vec<_> = [".segments.jsonl", ".segments.jsonl.gz"]
                .into_iter()
                .filter_map(|e| {
                    let sp = pt.with_file_name(format!("{st}{e}"));
                    meta(&sp).map(|m| (sp, m.0))
                })
                .collect();
            let tot = sz + sc.iter().map(|s| s.1).sum::<u64>();
            entries.push((pt, sz, tot, mt, sc));
        }
    }
    for (blob, max_b, mut items) in
        [(false, cfg.max_trajectories_bytes, entries), (true, cfg.max_blobs_bytes, blobs)]
    {
        items.sort_by(|a, b| a.3.cmp(&b.3).then_with(|| a.0.cmp(&b.0)));
        let (mut tot, mut kept, last) =
            (items.iter().map(|i| i.2).sum::<u64>(), 0usize, items.len().saturating_sub(1));
        for (idx, (pt, sz, b, mt, sc)) in items.into_iter().enumerate() {
            if is_cancelled() {
                return Ok(PruneOutcome::Cancelled(rep));
            }
            let exp = max_age.is_some_and(|lim| now.duration_since(mt).is_ok_and(|age| age > lim));
            if (blob || idx != last) && stale(mt) && (exp || (max_b > 0 && tot > max_b)) {
                tot = tot.saturating_sub(b);
                let del = if blob { &mut rep.blobs_deleted } else { &mut rep.trajectories_deleted };
                rm_file(&pt, sz, del, &mut rep.bytes_freed)?;
                // Remove sidecars before the next cancellation check so a cancelled prune never
                // orphans sidecars of a trajectory it just deleted.
                sc.into_iter().try_for_each(|(sp, ssz)| {
                    rm_file(&sp, ssz, &mut rep.sidecars_deleted, &mut rep.bytes_freed)
                })?;
            } else {
                kept += 1;
            }
        }
        if blob {
            (rep.blobs_retained, rep.blobs_bytes_retained) = (kept, tot);
        } else {
            (rep.trajectories_retained, rep.trajectories_bytes_retained) = (kept, tot);
        }
    }
    let today = traj.join(DateTime::<Utc>::from(now).format("%Y-%m-%d").to_string());
    for entry in WalkDir::new(&traj).contents_first(true).into_iter().flatten() {
        if is_cancelled() {
            return Ok(PruneOutcome::Cancelled(rep));
        }
        if entry.file_type().is_dir() && entry.path() != traj && entry.path() != today {
            let _ = fs::remove_dir(entry.path());
        }
    }
    Ok(PruneOutcome::Completed(rep))
}

pub fn prune_tapes_on_startup(prefix: &str, state_dir: &Path, cfg_path: Option<&Path>) {
    run_startup_prune(prefix, state_dir, cfg_path, None);
}

pub(crate) fn prune_tapes_on_startup_with_cancel(
    prefix: &str,
    state_dir: &Path,
    cfg_path: Option<&Path>,
    cancel: &CancellationToken,
) {
    run_startup_prune(prefix, state_dir, cfg_path, Some(cancel));
}

fn run_startup_prune(
    prefix: &str,
    state_dir: &Path,
    cfg_path: Option<&Path>,
    cancel: Option<&CancellationToken>,
) {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return;
    }
    let cfg = match TapeRetentionConfig::load(cfg_path) {
        Ok(c) if c.prune_on_start => c,
        Ok(_) => return,
        Err(e) => {
            return eprintln!(
                "[{prefix}] tape retention config error ({e}); skipping startup prune"
            )
        }
    };
    let outcome = match cancel {
        Some(tok) => prune_tapes_with_cancel(state_dir, &cfg, tok),
        None => prune_tapes_until(state_dir, &cfg, &mut || false),
    };
    match outcome {
        Ok(PruneOutcome::Completed(r))
            if r.trajectories_deleted + r.sidecars_deleted + r.blobs_deleted > 0 =>
        {
            eprintln!("[{prefix}] {}", r.summary_line());
        }
        Ok(PruneOutcome::Cancelled(r))
            if r.trajectories_deleted + r.sidecars_deleted + r.blobs_deleted > 0 =>
        {
            eprintln!(
                "[{prefix}] startup prune cancelled after removing {} trajectory(ies), {} sidecar(s), {} blob(s) (freed {} B)",
                r.trajectories_deleted, r.sidecars_deleted, r.blobs_deleted, r.bytes_freed,
            );
        }
        Err(e) => eprintln!("[{prefix}] tape prune warning: {e}"),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{prune_tapes_until, prune_tapes_with_cancel, PruneOutcome, TapeRetentionConfig};
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, SystemTime};
    use tokio_util::sync::CancellationToken;

    fn write_aged(path: &Path, body: &[u8], age_secs: u64) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, body).unwrap();
        if age_secs > 0 {
            let f = fs::File::options().write(true).open(path).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(age_secs)).unwrap();
        }
    }

    #[test]
    fn prune_with_cancelled_token_stops_without_deleting() {
        let dir = std::env::temp_dir().join(format!(
            "impromptu-tape-cancel-pre-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let blob = dir.join("blobs/old.json");
        let traj = dir.join("trajectories/2020-01-01/old.jsonl");
        let fresh = dir.join("trajectories/2020-01-02/fresh.jsonl");
        write_aged(&blob, b"\"old\"", 864_000);
        write_aged(&traj, b"{\"header\":{}}\n", 864_000);
        write_aged(&fresh, b"{\"header\":{}}\n", 0);

        let cancel = CancellationToken::new();
        cancel.cancel();
        let out = prune_tapes_with_cancel(&dir, &TapeRetentionConfig::default(), &cancel).unwrap();
        assert!(
            matches!(
                out,
                PruneOutcome::Cancelled(ref r)
                    if r.blobs_deleted == 0 && r.trajectories_deleted == 0
            ),
            "unexpected outcome: {out:?}"
        );
        assert!(blob.exists() && traj.exists() && fresh.exists());

        // Cancelling mid-blob-scan also exits cleanly without deleting anything.
        let mut checks = 0usize;
        let mid_scan = prune_tapes_until(&dir, &TapeRetentionConfig::default(), &mut || {
            checks += 1;
            checks >= 2
        })
        .unwrap();
        assert!(matches!(mid_scan, PruneOutcome::Cancelled(_)), "unexpected: {mid_scan:?}");
        assert!(blob.exists() && traj.exists() && fresh.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_cancelled_mid_delete_keeps_sidecars_paired_and_retained_intact() {
        let dir = std::env::temp_dir().join(format!(
            "impromptu-tape-cancel-mid-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let t1 = dir.join("trajectories/2020-01-01/t1.jsonl");
        let t1_sc = dir.join("trajectories/2020-01-01/t1.segments.jsonl");
        let t2 = dir.join("trajectories/2020-01-01/t2.jsonl");
        let t2_sc = dir.join("trajectories/2020-01-01/t2.segments.jsonl");
        let fresh = dir.join("trajectories/2020-01-02/fresh.jsonl");
        let old_blob = dir.join("blobs/old.json");
        let fresh_blob = dir.join("blobs/fresh.json");
        write_aged(&t1, b"{\"header\":{}}\n", 900_000);
        write_aged(&t1_sc, b"{\"seg\":1}\n", 900_000);
        write_aged(&t2, b"{\"header\":{}}\n", 800_000);
        write_aged(&t2_sc, b"{\"seg\":2}\n", 800_000);
        write_aged(&fresh, b"{\"header\":{}}\n", 0);
        write_aged(&old_blob, b"\"old\"", 900_000);
        write_aged(&fresh_blob, b"\"fresh\"", 0);

        // Cancel as soon as the oldest trajectory (t1) has been removed.
        let out = prune_tapes_until(&dir, &TapeRetentionConfig::default(), &mut || !t1.exists())
            .unwrap();
        let PruneOutcome::Cancelled(rep) = out else {
            panic!("expected cancelled outcome, got {out:?}");
        };
        assert_eq!((rep.trajectories_deleted, rep.sidecars_deleted, rep.blobs_deleted), (1, 1, 0));
        assert!(!t1.exists() && !t1_sc.exists(), "deleted trajectory sidecar must not be orphaned");
        assert!(t2.exists() && t2_sc.exists(), "remaining expired trajectory must be untouched");
        assert!(old_blob.exists(), "blob deletion must stop once cancelled");
        assert_eq!(fs::read(&fresh).unwrap(), b"{\"header\":{}}\n");
        assert_eq!(fs::read(&fresh_blob).unwrap(), b"\"fresh\"");
        let remaining_files = crate::walk_files(&dir, None).count();
        assert_eq!(remaining_files, 5, "no stray temp files or orphan sidecars may remain");
        let _ = fs::remove_dir_all(&dir);
    }
}
