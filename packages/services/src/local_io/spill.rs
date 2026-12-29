//! Crate-private credential-path canonicalization and private `0o700`/`0o600` spill-file I/O
//! helpers backing `wait_race` atop pure `impromptu_core::tool` guards.

use impromptu_core::pkg::runtime::fold_lexical_path;
use impromptu_core::tool::{sensitive_reason, strip_home_prefix_pure};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
fn current_uid() -> u32 {
    std::fs::metadata("/proc/self")
        .map(|m| {
            use std::os::unix::fs::MetadataExt;
            m.uid()
        })
        .unwrap_or(0)
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

pub(crate) fn strip_home_prefix(raw: &str) -> (&str, Option<PathBuf>) {
    let rest = strip_home_prefix_pure(raw);
    let t = raw.trim();
    if rest.len() == t.len() && !matches!(t, "~" | "$HOME" | "${HOME}") {
        return (t, None);
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    let expanded = if rest.is_empty() { home } else { home.map(|h| h.join(rest)) };
    (rest, expanded)
}

/// Per-check memoization of `std::fs::canonicalize` and `current_dir` so multi-token commands do
/// not repeatedly canonicalize the same missing paths or workspace root ancestors over FUSE.
#[derive(Default)]
struct CanonCache {
    cwd: Option<Option<PathBuf>>,
    entries: HashMap<PathBuf, Option<PathBuf>>,
}

impl CanonCache {
    fn canonicalize(&mut self, path: &Path) -> Option<PathBuf> {
        if let Some(hit) = self.entries.get(path) {
            return hit.clone();
        }
        let res = std::fs::canonicalize(path).ok();
        self.entries.insert(path.to_path_buf(), res.clone());
        res
    }

    fn best_effort(&mut self, path: &Path) -> PathBuf {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else if let Some(cwd) =
            self.cwd.get_or_insert_with(|| std::env::current_dir().ok()).as_deref()
        {
            cwd.join(path)
        } else {
            path.to_path_buf()
        };
        let lex = fold_lexical_path(&abs);
        if let Some(canon) = self.canonicalize(&lex) {
            return canon;
        }
        lex.ancestors()
            .skip(1)
            .find_map(|anc| {
                let base = self.canonicalize(anc)?;
                let tail = lex.strip_prefix(anc).ok()?;
                Some(base.join(tail))
            })
            .unwrap_or(lex)
    }
}

fn deny_path(raw: &str, reason: &str) -> String {
    format!("Security policy blocked access to '{raw}': {reason}")
}

pub(crate) fn check_credential_path(
    raw: &str,
    resolved: &Path,
    root: Option<&Path>,
) -> Result<(), String> {
    let mut cache = CanonCache::default();
    let (stripped, expanded) = strip_home_prefix(raw);
    for cand in
        [Some(Path::new(raw)), Some(Path::new(stripped)), expanded.as_deref(), Some(resolved)]
            .into_iter()
            .flatten()
    {
        if let Some(reason) = sensitive_reason(cand) {
            return Err(deny_path(raw, &reason));
        }
    }
    let canon_resolved = cache.best_effort(resolved);
    if let Some(reason) = sensitive_reason(&canon_resolved) {
        return Err(deny_path(raw, &reason));
    }
    if let Some(ref exp) = expanded {
        if exp.as_path() != resolved {
            if let Some(reason) = sensitive_reason(&cache.best_effort(exp)) {
                return Err(deny_path(raw, &reason));
            }
        }
    }
    if let Some(r) = root {
        let joined = if Path::new(stripped).is_absolute() {
            PathBuf::from(stripped)
        } else {
            r.join(stripped)
        };
        if joined.as_path() != resolved && expanded.as_deref() != Some(joined.as_path()) {
            if let Some(reason) = sensitive_reason(&cache.best_effort(&joined)) {
                return Err(deny_path(raw, &reason));
            }
        }
    }
    Ok(())
}

/// Resolves the default user-private spill directory (`$SWARM_TMP_ROOT/tool-outputs` or
/// `<temp_dir>/impromptu-<uid>/tool-outputs`).
pub(crate) fn default_tool_output_spill_dir() -> PathBuf {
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
fn verify_private_dir(dir: &Path) -> Result<(), String> {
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
pub(crate) fn ensure_private_spill_dir(dir: &Path) -> Result<(), String> {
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

/// Prunes expired (`> max_age`) and oldest overflow (`> max_files`) regular files in `dir`,
/// optionally restricted to filenames matching `name_prefix` and `name_suffix`.
pub(crate) fn prune_spill_dir_matching(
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
pub(crate) fn write_private_spill_file(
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
