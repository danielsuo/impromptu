//! Credential path denylist and path-jail security guards shared across filesystem and shell tools.

use impromptu_core::pkg::runtime::fold_lexical_path;
pub use impromptu_core::tool::{
    check_sensitive_glob_pattern, extract_shell_clauses, tokenize_clause, unquote_word, PathGuard,
};
use impromptu_core::tool::{sensitive_reason, strip_home_prefix_pure};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[cfg(unix)]
pub fn current_uid() -> u32 {
    std::fs::metadata("/proc/self")
        .map(|m| {
            use std::os::unix::fs::MetadataExt;
            m.uid()
        })
        .unwrap_or(0)
}

#[cfg(not(unix))]
pub fn current_uid() -> u32 {
    0
}

pub fn strip_home_prefix(raw: &str) -> (&str, Option<PathBuf>) {
    let rest = strip_home_prefix_pure(raw);
    let t = raw.trim();
    if rest.len() == t.len() && !matches!(t, "~" | "$HOME" | "${HOME}") {
        return (t, None);
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    let expanded = if rest.is_empty() {
        home
    } else {
        home.map(|h| h.join(rest))
    };
    (rest, expanded)
}

/// Per-check memoization of `std::fs::canonicalize` and `current_dir` so multi-token commands do
/// not repeatedly canonicalize the same missing paths or workspace root ancestors over FUSE.
#[derive(Default)]
pub(crate) struct CanonCache {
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
        } else if let Some(cwd) = self
            .cwd
            .get_or_insert_with(|| std::env::current_dir().ok())
            .as_deref()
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

pub(crate) fn check_credential_path_cached(
    raw: &str,
    resolved: &Path,
    root: Option<&Path>,
    cache: &mut CanonCache,
) -> Result<(), String> {
    let (stripped, expanded) = strip_home_prefix(raw);
    for cand in [Some(Path::new(raw)), Some(Path::new(stripped)), expanded.as_deref(), Some(resolved)]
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

pub fn check_credential_path(raw: &str, resolved: &Path, root: Option<&Path>) -> Result<(), String> {
    check_credential_path_cached(raw, resolved, root, &mut CanonCache::default())
}

pub fn check_jailed_credential_path(
    raw: &str,
    resolved: &Path,
    root: Option<&Path>,
) -> Result<(), String> {
    let mut cache = CanonCache::default();
    check_credential_path_cached(raw, resolved, root, &mut cache)?;
    if let Some(r) = root {
        let canon = cache.best_effort(resolved);
        let cr = cache.best_effort(r);
        if !canon.starts_with(&cr) {
            return Err(deny_path(
                raw,
                &format!("symlink target '{}' escapes root '{}'", canon.display(), cr.display()),
            ));
        }
    }
    Ok(())
}

pub fn is_sensitive_entry(path: &Path) -> bool {
    sensitive_reason(path).is_some()
        || std::fs::symlink_metadata(path).is_ok_and(|m| {
            m.file_type().is_symlink()
                && std::fs::canonicalize(path).is_ok_and(|c| sensitive_reason(&c).is_some())
        })
}

/// Host filesystem [`PathGuard`] backed by symlink-resolving canonicalization and credential rules.
#[derive(Debug, Clone, Copy, Default)]
pub struct ShellPathGuard;

impl PathGuard for ShellPathGuard {
    fn check_credential_path(
        &self,
        raw: &str,
        resolved: &Path,
        root: Option<&Path>,
    ) -> Result<(), String> {
        check_credential_path(raw, resolved, root)
    }

    fn check_jailed_credential_path(
        &self,
        raw: &str,
        resolved: &Path,
        root: Option<&Path>,
    ) -> Result<(), String> {
        check_jailed_credential_path(raw, resolved, root)
    }

    fn is_sensitive_entry(&self, path: &Path) -> bool {
        is_sensitive_entry(path)
    }
}
