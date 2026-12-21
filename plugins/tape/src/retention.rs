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

pub fn prune_tapes(root: &Path, cfg: &TapeRetentionConfig) -> Result<PruneReport, String> {
    let (now, mut rep) = (SystemTime::now(), PruneReport::default());
    let max_age = (cfg.max_age_secs > 0).then(|| Duration::from_secs(cfg.max_age_secs));
    let stale = |mt| now.duration_since(mt).is_ok_and(|age| age >= ACTIVE_GRACE);
    let meta = |pt: &Path| fs::metadata(pt).ok().map(|md| (md.len(), md.modified().unwrap_or(now)));

    let blobs: Vec<_> = walk_files(&root.join("blobs"), Some(1))
        .filter(|p| p.extension() == Some(OsStr::new("json")))
        .filter_map(|p| meta(&p).map(|(sz, mt)| (p, sz, sz, mt, vec![])))
        .collect();
    let (traj, mut entries) = (root.join("trajectories"), Vec::new());
    for pt in walk_files(&traj, None) {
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
            let exp = max_age.is_some_and(|lim| now.duration_since(mt).is_ok_and(|age| age > lim));
            if (blob || idx != last) && stale(mt) && (exp || (max_b > 0 && tot > max_b)) {
                tot = tot.saturating_sub(b);
                let del = if blob { &mut rep.blobs_deleted } else { &mut rep.trajectories_deleted };
                rm_file(&pt, sz, del, &mut rep.bytes_freed)?;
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
        if entry.file_type().is_dir() && entry.path() != traj && entry.path() != today {
            let _ = fs::remove_dir(entry.path());
        }
    }
    Ok(rep)
}

pub fn prune_tapes_on_startup(prefix: &str, state_dir: &Path, cfg_path: Option<&Path>) {
    let cfg = match TapeRetentionConfig::load(cfg_path) {
        Ok(c) if c.prune_on_start => c,
        Ok(_) => return,
        Err(e) => {
            return eprintln!(
                "[{prefix}] tape retention config error ({e}); skipping startup prune"
            )
        }
    };
    match prune_tapes(state_dir, &cfg) {
        Ok(r) if r.trajectories_deleted + r.sidecars_deleted + r.blobs_deleted > 0 => {
            eprintln!("[{prefix}] {}", r.summary_line());
        }
        Err(e) => eprintln!("[{prefix}] tape prune warning: {e}"),
        _ => {}
    }
}
