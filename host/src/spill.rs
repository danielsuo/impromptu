//! Domain-pure private `0o700` spill-directory management, `0o600` spill-file creation,
//! age/count pruning, and UTF-8 line-span/boundary helpers.

use crate::config::guard::current_uid;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Resolves the default user-private spill directory (`$SWARM_TMP_ROOT/tool-outputs` or
/// `<temp_dir>/impromptu-<uid>/tool-outputs`).
pub fn default_tool_output_spill_dir() -> PathBuf {
    let base = std::env::var_os("SWARM_TMP_ROOT")
        .and_then(|v| {
            let s = v.to_string_lossy();
            let t = s.trim();
            (!t.is_empty()).then(|| PathBuf::from(t))
        })
        .unwrap_or_else(|| std::env::temp_dir().join(format!("impromptu-{}", current_uid())));
    base.join("tool-outputs")
}

/// Verifies that `dir` is an existing regular directory (never a symlink) owned by the current
/// user without group/other permissions (`mode & 0o077 == 0` on Unix).
pub fn verify_private_dir(dir: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|e| format!("spill dir stat {}: {e}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!("spill dir '{}' is not a regular directory", dir.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = current_uid();
        if meta.uid() != uid {
            return Err(format!("spill dir '{}' is not owned by uid {uid}", dir.display()));
        }
        if meta.mode() & 0o077 != 0 {
            return Err(format!(
                "spill dir '{}' has group/other permissions ({:#o})",
                dir.display(),
                meta.mode() & 0o777
            ));
        }
    }
    Ok(())
}

/// Ensures `dir` exists as a private (`0o700` on Unix) non-symlink directory owned by the current
/// user.
pub fn ensure_private_spill_dir(dir: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(dir) {
        Ok(_) => verify_private_dir(dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
                    let _ = std::fs::create_dir_all(parent);
                }
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(dir) {
                    Ok(()) => {}
                    Err(ce) if ce.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(ce) => return Err(format!("spill dir create {}: {ce}", dir.display())),
                }
            }
            #[cfg(not(unix))]
            std::fs::create_dir_all(dir)
                .map_err(|ce| format!("spill dir create {}: {ce}", dir.display()))?;
            verify_private_dir(dir)
        }
        Err(e) => Err(format!("spill dir stat {}: {e}", dir.display())),
    }
}

/// Prunes expired (`> max_age`) and oldest overflow (`> max_files`) regular files in `dir`.
pub fn prune_spill_dir(dir: &Path, max_age: Duration, max_files: usize) {
    prune_spill_dir_matching(dir, max_age, max_files, None, None);
}

/// Prunes expired (`> max_age`) and oldest overflow (`> max_files`) regular files in `dir`,
/// optionally restricted to filenames matching `name_prefix` and `name_suffix`.
pub fn prune_spill_dir_matching(
    dir: &Path,
    max_age: Duration,
    max_files: usize,
    name_prefix: Option<&str>,
    name_suffix: Option<&str>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut kept = Vec::new();
    for entry in entries.flatten() {
        if name_prefix.is_some() || name_suffix.is_some() {
            let fname = entry.file_name();
            let Some(name) = fname.to_str() else {
                continue;
            };
            if name_prefix.is_some_and(|p| !name.starts_with(p))
                || name_suffix.is_some_and(|s| !name.ends_with(s))
            {
                continue;
            }
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        if max_age > Duration::ZERO && now.duration_since(mtime).is_ok_and(|age| age > max_age) {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        kept.push((mtime, path));
    }
    if kept.len() > max_files {
        kept.sort_by_key(|(mtime, _)| *mtime);
        let drop_n = kept.len() - max_files;
        for (_, path) in kept.into_iter().take(drop_n) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Atomically creates a fresh `0o600` spill file `{file_prefix}-{pid}-{ts}-{seq}.txt` inside `dir`
/// and writes `bytes`.
pub fn write_private_spill_file(
    dir: &Path,
    file_prefix: &str,
    seq: &AtomicU64,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    let pid = std::process::id();
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    for _ in 0..32 {
        let n = seq.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{file_prefix}-{pid}-{ts}-{n}.txt"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut f) => {
                f.write_all(bytes).map_err(|e| format!("spill write: {e}"))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("spill create: {e}")),
        }
    }
    Err("spill create: exceeded unique filename attempts".into())
}

pub fn floor_char_boundary(s: &str, max: usize) -> usize {
    let mut b = max.min(s.len());
    while b > 0 && !s.is_char_boundary(b) {
        b -= 1;
    }
    b
}

pub fn ceil_char_boundary(s: &str, min: usize) -> usize {
    let mut b = min.min(s.len());
    while b < s.len() && !s.is_char_boundary(b) {
        b += 1;
    }
    b
}

pub fn line_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            out.push((start, i + 1));
            start = i + 1;
        }
    }
    if start < text.len() {
        out.push((start, text.len()));
    }
    out
}
