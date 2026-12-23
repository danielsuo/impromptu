//! Boundary validation for `ChangeRef`, revisions, relative paths, `repo_root`,
//! and symlink confinement (`specs/diff-mode.md` §§4.2, 4.4, 5.1).

use crate::config::GitConfig;
use crate::contract::{DiffScope, GitError, PROVIDER_ID};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_REV_LEN: usize = 256;
pub const MAX_WORKTREE_ID_LEN: usize = 64;
pub const MAX_LABEL_LEN: usize = 256;
pub const MAX_REL_PATH_LEN: usize = 4_096;

/// Parsed, validated `git:<locator>` change reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedChangeRef {
    pub canonical: String,
    pub worktree_id: Option<String>,
    pub target: GitTarget,
}

impl ParsedChangeRef {
    /// Formats a sibling `git:` ref preserving any `wt:<id>:` prefix.
    pub fn format_sibling(&self, inner: &str) -> String {
        match &self.worktree_id {
            Some(id) => format!("{PROVIDER_ID}:wt:{id}:{inner}"),
            None => format!("{PROVIDER_ID}:{inner}"),
        }
    }
}

/// Validated Git diff target inside a resolved repository or linked worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitTarget {
    Live(DiffScope),
    Head,
    Commit(String),
    TwoDot {
        base: String,
        head: String,
    },
    ThreeDot {
        base: String,
        head: String,
    },
    Stack {
        base: String,
        tip: String,
        merge_base: bool,
    },
    Patch {
        rel_path: PathBuf,
        rel_display: String,
        patch_index: Option<usize>,
    },
}

/// Validates a Git revision specifier (1..=256 chars, no leading `-`, whitespace,
/// control chars, NUL, or embedded `..`).
pub fn validate_rev_spec(label: &str, raw: &str) -> Result<String, GitError> {
    if raw.is_empty() || raw.len() > MAX_REV_LEN {
        return Err(GitError::InvalidInput(format!(
            "{label} must be 1..={MAX_REV_LEN} bytes"
        )));
    }
    if raw.starts_with('-') {
        return Err(GitError::InvalidInput(format!(
            "{label} '{raw}' must not start with '-'"
        )));
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(GitError::InvalidInput(format!(
            "{label} must not contain NUL, whitespace, or control characters"
        )));
    }
    if raw.contains("..") {
        return Err(GitError::InvalidInput(format!(
            "{label} '{raw}' must not contain '..'"
        )));
    }
    Ok(raw.to_string())
}

/// Validates a snapshot label (single-line, <= 256 bytes, no NUL or control chars).
pub fn validate_label(raw: &str) -> Result<String, GitError> {
    if raw.len() > MAX_LABEL_LEN {
        return Err(GitError::InvalidInput(format!(
            "label must be <= {MAX_LABEL_LEN} bytes"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(GitError::InvalidInput(
            "label must not contain NUL, newlines, or control characters".into(),
        ));
    }
    Ok(raw.trim().to_string())
}

/// Validates a linked worktree identifier (`[A-Za-z0-9][A-Za-z0-9._-]{0,63}`, no `..`).
pub fn validate_worktree_id(raw: &str) -> Result<String, GitError> {
    if raw.is_empty() || raw.len() > MAX_WORKTREE_ID_LEN {
        return Err(GitError::InvalidInput(format!(
            "worktree id must be 1..={MAX_WORKTREE_ID_LEN} characters"
        )));
    }
    let bytes = raw.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || raw.contains("..")
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(GitError::InvalidInput(format!(
            "invalid worktree id '{raw}': expected [A-Za-z0-9][A-Za-z0-9._-]{{0,63}} without '..'"
        )));
    }
    Ok(raw.to_string())
}

/// Validates a repository-relative path (no leading `-`, NUL, control chars,
/// backslash traversal, `..`, `.git` internal access, or absolute root).
pub fn validate_rel_path(raw: &str) -> Result<PathBuf, GitError> {
    if raw.is_empty() || raw.len() > MAX_REL_PATH_LEN {
        return Err(GitError::InvalidInput(format!(
            "relative path must be 1..={MAX_REL_PATH_LEN} bytes"
        )));
    }
    if raw.starts_with('-') {
        return Err(GitError::InvalidInput(format!(
            "relative path '{raw}' must not start with '-'"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(GitError::InvalidInput(
            "relative path must not contain NUL or control characters".into(),
        ));
    }
    if raw.contains('\\') {
        return Err(GitError::InvalidInput(format!(
            "relative path '{raw}' must not contain '\\'"
        )));
    }
    let mut normalized = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => {
                if seg == ".git" {
                    return Err(GitError::Forbidden(format!(
                        "path '{raw}' must not address .git internals"
                    )));
                }
                normalized.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(GitError::InvalidInput(format!(
                    "path '{raw}' must be relative without '..' or absolute root"
                )));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(GitError::InvalidInput(format!(
            "relative path '{raw}' must name a subpath"
        )));
    }
    if normalized.to_string_lossy().starts_with('-') {
        return Err(GitError::InvalidInput(format!(
            "relative path '{raw}' must not normalize to a leading '-'"
        )));
    }
    Ok(normalized)
}

/// Formats a validated relative `Path` using POSIX `/` separators.
pub fn path_to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Validates a `snapshot_hash` parameter (non-empty, bounded, no control chars or leading `-`).
pub fn validate_snapshot_hash(raw: &str) -> Result<&str, GitError> {
    if raw.is_empty() || raw.len() > 128 {
        return Err(GitError::InvalidInput(
            "snapshot_hash must be 1..=128 bytes".into(),
        ));
    }
    if raw.starts_with('-') || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(GitError::InvalidInput(
            "snapshot_hash contains invalid characters".into(),
        ));
    }
    Ok(raw)
}

/// Parses and validates a canonical `git:<locator>` `ChangeRef`.
pub fn parse_change_ref(raw: &str) -> Result<ParsedChangeRef, GitError> {
    if raw.is_empty() || raw.len() > MAX_REV_LEN + 64 {
        return Err(GitError::InvalidInput(
            "change_ref must be non-empty and <= 320 bytes".into(),
        ));
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(GitError::InvalidInput(
            "change_ref must not contain NUL, whitespace, or control characters".into(),
        ));
    }
    let locator = raw.strip_prefix("git:").ok_or_else(|| {
        GitError::InvalidInput(format!(
            "unsupported change_ref '{raw}': expected 'git:' scheme"
        ))
    })?;
    if locator.is_empty() || locator.len() > MAX_REV_LEN {
        return Err(GitError::InvalidInput(format!(
            "git locator must be 1..={MAX_REV_LEN} bytes"
        )));
    }
    if locator.starts_with('-') {
        return Err(GitError::InvalidInput(format!(
            "git locator '{locator}' must not start with '-'"
        )));
    }

    let (worktree_id, inner) = if let Some(rest) = locator.strip_prefix("wt:") {
        let (id_raw, target_raw) = rest.split_once(':').ok_or_else(|| {
            GitError::InvalidInput(format!(
                "invalid worktree change_ref '{raw}': expected git:wt:<id>:<target>"
            ))
        })?;
        if target_raw.starts_with("wt:") {
            return Err(GitError::InvalidInput(
                "nested git:wt: prefixes are not allowed".into(),
            ));
        }
        (Some(validate_worktree_id(id_raw)?), target_raw)
    } else {
        (None, locator)
    };

    let (target, canonical_inner) = parse_inner_target(inner)?;
    let canonical = match &worktree_id {
        Some(id) => format!("{PROVIDER_ID}:wt:{id}:{canonical_inner}"),
        None => format!("{PROVIDER_ID}:{canonical_inner}"),
    };
    Ok(ParsedChangeRef {
        canonical,
        worktree_id,
        target,
    })
}

fn parse_inner_target(inner: &str) -> Result<(GitTarget, String), GitError> {
    if inner.is_empty() || inner.starts_with('-') {
        return Err(GitError::InvalidInput(format!(
            "invalid git target '{inner}'"
        )));
    }
    match inner {
        "@worktree" => return Ok((GitTarget::Live(DiffScope::Worktree), inner.to_string())),
        "@staged" => return Ok((GitTarget::Live(DiffScope::Staged), inner.to_string())),
        "@unstaged" => return Ok((GitTarget::Live(DiffScope::Unstaged), inner.to_string())),
        "@head" => return Ok((GitTarget::Head, inner.to_string())),
        _ => {}
    }
    if let Some(rest) = inner.strip_prefix("patch:") {
        let (path_part, patch_index) = match rest.rsplit_once('#') {
            Some((p, idx_str)) => {
                let idx = idx_str.parse::<usize>().map_err(|_| {
                    GitError::InvalidInput(format!("invalid patch index '#{idx_str}'"))
                })?;
                if idx == 0 {
                    return Err(GitError::InvalidInput("patch index must be >= 1".into()));
                }
                (p, Some(idx))
            }
            None => (rest, None),
        };
        let rel_path = validate_rel_path(path_part)?;
        let rel_display = path_to_posix(&rel_path);
        let canon = match patch_index {
            Some(i) => format!("patch:{rel_display}#{i}"),
            None => format!("patch:{rel_display}"),
        };
        return Ok((
            GitTarget::Patch {
                rel_path,
                rel_display,
                patch_index,
            },
            canon,
        ));
    }
    if let Some(rest) = inner.strip_prefix("stack:") {
        if let Some((a, b)) = rest.split_once("...") {
            let base = validate_rev_spec("stack base", a)?;
            let tip = validate_rev_spec("stack tip", b)?;
            let canon = format!("stack:{base}...{tip}");
            return Ok((
                GitTarget::Stack {
                    base,
                    tip,
                    merge_base: true,
                },
                canon,
            ));
        }
        if let Some((a, b)) = rest.split_once("..") {
            let base = validate_rev_spec("stack base", a)?;
            let tip = validate_rev_spec("stack tip", b)?;
            let canon = format!("stack:{base}..{tip}");
            return Ok((
                GitTarget::Stack {
                    base,
                    tip,
                    merge_base: false,
                },
                canon,
            ));
        }
        return Err(GitError::InvalidInput(format!(
            "invalid stack target '{inner}': expected stack:<base>..<tip>"
        )));
    }
    if let Some((a, b)) = inner.split_once("...") {
        let base = validate_rev_spec("range base", a)?;
        let head = validate_rev_spec("range head", b)?;
        let canon = format!("{base}...{head}");
        return Ok((GitTarget::ThreeDot { base, head }, canon));
    }
    if let Some((a, b)) = inner.split_once("..") {
        let base = validate_rev_spec("range base", a)?;
        let head = validate_rev_spec("range head", b)?;
        let canon = format!("{base}..{head}");
        return Ok((GitTarget::TwoDot { base, head }, canon));
    }
    let rev = validate_rev_spec("revision", inner)?;
    Ok((GitTarget::Commit(rev.clone()), rev))
}

/// Canonicalized allowed-root policy and candidate directory for a single request.
#[derive(Debug, Clone)]
pub struct ResolvedCandidateRoot {
    pub candidate: PathBuf,
    pub allowed_roots: Vec<PathBuf>,
    pub explicit_allowed_roots: bool,
    pub explicit_request: bool,
}

/// Resolves and confines the requested (or default) `repo_root` against
/// `cfg.allowed_roots` (when non-empty) or `runtime_cwd`.
pub fn resolve_candidate_root(
    requested: Option<&str>,
    runtime_cwd: Option<&Path>,
    cfg: &GitConfig,
) -> Result<ResolvedCandidateRoot, GitError> {
    let explicit_allowed_roots = !cfg.allowed_roots.is_empty();
    let base_cwd = match runtime_cwd {
        Some(p) => Some(p.to_path_buf()),
        None => std::env::current_dir().ok(),
    };

    let mut allowed_roots = Vec::new();
    if explicit_allowed_roots {
        for r in &cfg.allowed_roots {
            if let Ok(canon) = fs::canonicalize(r) {
                if canon.is_dir() {
                    allowed_roots.push(canon);
                }
            }
        }
        if allowed_roots.is_empty() {
            return Err(GitError::Forbidden(
                "no configured [plugins.git].allowed_roots directory exists".into(),
            ));
        }
    } else if let Some(ref cwd) = base_cwd {
        let canon = fs::canonicalize(cwd).map_err(|e| {
            GitError::InvalidInput(format!(
                "cannot canonicalize runtime cwd '{}': {e}",
                cwd.display()
            ))
        })?;
        allowed_roots.push(canon);
    }

    let (candidate, explicit_request) = match requested {
        Some(raw) => {
            if raw.is_empty() || raw.starts_with('-') || raw.chars().any(char::is_control) {
                return Err(GitError::InvalidInput(
                    "repo_root must be non-empty without leading '-' or control characters".into(),
                ));
            }
            let raw_path = Path::new(raw);
            if raw_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(GitError::InvalidInput(format!(
                    "repo_root '{raw}' must not contain '..'"
                )));
            }
            let joined = if raw_path.is_absolute() {
                raw_path.to_path_buf()
            } else {
                let cwd = base_cwd.as_ref().ok_or_else(|| {
                    GitError::InvalidInput("cannot resolve relative repo_root without cwd".into())
                })?;
                cwd.join(raw_path)
            };
            let canon = fs::canonicalize(&joined).map_err(|e| {
                GitError::NotFound(format!("repo_root '{raw}' does not exist: {e}"))
            })?;
            if !canon.is_dir() {
                return Err(GitError::InvalidInput(format!(
                    "repo_root '{raw}' is not a directory"
                )));
            }
            if !is_within_any(&canon, &allowed_roots) {
                return Err(GitError::Forbidden(format!(
                    "repo_root '{raw}' is outside allowed roots"
                )));
            }
            (canon, true)
        }
        None => {
            let cwd = base_cwd.ok_or_else(|| {
                GitError::InvalidInput("cannot resolve current working directory".into())
            })?;
            let canon = fs::canonicalize(&cwd).map_err(|e| {
                GitError::NotFound(format!(
                    "runtime cwd '{}' does not exist: {e}",
                    cwd.display()
                ))
            })?;
            if explicit_allowed_roots && !is_within_any(&canon, &allowed_roots) {
                return Err(GitError::Forbidden(format!(
                    "runtime cwd '{}' is outside configured allowed_roots",
                    cwd.display()
                )));
            }
            (canon, false)
        }
    };

    Ok(ResolvedCandidateRoot {
        candidate,
        allowed_roots,
        explicit_allowed_roots,
        explicit_request,
    })
}

pub fn is_within_any(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path.starts_with(root))
}

pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

const MAX_SYMLINK_HOPS: usize = 16;

pub(crate) fn is_outside_or_git(canonical_root: &Path, candidate: &Path) -> bool {
    let Ok(rel) = candidate.strip_prefix(canonical_root) else {
        return true;
    };
    rel.components().any(|c| c.as_os_str() == ".git")
}

fn dangling_symlink_escapes(canonical_root: &Path, start: &Path) -> bool {
    let mut link_path = start.to_path_buf();
    let mut suffix = PathBuf::new();
    for _ in 0..MAX_SYMLINK_HOPS {
        let Ok(raw_target) = fs::read_link(&link_path) else {
            return true;
        };
        let combined = if suffix.as_os_str().is_empty() {
            raw_target
        } else {
            raw_target.join(&suffix)
        };
        let mut acc = if combined.is_absolute() {
            PathBuf::new()
        } else {
            link_path.parent().unwrap_or(canonical_root).to_path_buf()
        };
        let mut next_symlink = None;
        let mut comps = combined.components();
        while let Some(comp) = comps.next() {
            match comp {
                Component::Prefix(p) => acc.push(p.as_os_str()),
                Component::RootDir => acc.push(comp.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    if let Ok(canon) = fs::canonicalize(&acc) {
                        acc = canon;
                    }
                    acc.pop();
                }
                Component::Normal(seg) => {
                    acc.push(seg);
                    if let Ok(canon) = fs::canonicalize(&acc) {
                        acc = canon;
                    } else if fs::symlink_metadata(&acc).is_ok_and(|m| m.file_type().is_symlink()) {
                        next_symlink = Some((acc.clone(), comps.as_path().to_path_buf()));
                        break;
                    }
                }
            }
        }
        let resolved = normalize_lexical(&acc);
        if is_outside_or_git(canonical_root, &resolved) {
            return true;
        }
        match next_symlink {
            Some((next, rem)) => {
                link_path = next;
                suffix = rem;
            }
            None => return false,
        }
    }
    // Fail closed on symlink loops or excessively deep symlink chains.
    true
}

/// Checks whether `canonical_root.join(rel)` (or any symlink along its path,
/// including dangling symlinks) escapes `canonical_root` or targets `.git`.
/// Returns `Ok(true)` if an escaping symlink is detected.
pub fn is_escaping_symlink(canonical_root: &Path, rel: &Path) -> Result<bool, GitError> {
    let mut cur = canonical_root.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            continue;
        };
        cur.push(seg);
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => {
                return Err(GitError::Io(format!(
                    "failed inspecting '{}': {e}",
                    cur.display()
                )));
            }
        };
        if meta.file_type().is_symlink() {
            match fs::canonicalize(&cur) {
                Ok(target) => {
                    if is_outside_or_git(canonical_root, &target) {
                        return Ok(true);
                    }
                    cur = target;
                }
                Err(_) => {
                    if dangling_symlink_escapes(canonical_root, &cur) {
                        return Ok(true);
                    }
                    return Ok(false);
                }
            }
        }
    }
    Ok(false)
}

/// Ensures `rel` does not traverse any symlink escaping `canonical_root` (or into `.git`).
/// When `must_exist` is `true`, returns the canonicalized target path.
pub fn ensure_confined_path(
    canonical_root: &Path,
    rel: &Path,
    must_exist: bool,
) -> Result<PathBuf, GitError> {
    if is_escaping_symlink(canonical_root, rel)? {
        return Err(GitError::Forbidden(format!(
            "path '{}' escapes repository root via symlink",
            path_to_posix(rel)
        )));
    }
    let full = canonical_root.join(rel);
    if !must_exist {
        return Ok(full);
    }
    let canon = fs::canonicalize(&full).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            GitError::NotFound(format!("path '{}' not found", path_to_posix(rel)))
        } else {
            GitError::Io(format!("cannot resolve '{}': {e}", path_to_posix(rel)))
        }
    })?;
    if is_outside_or_git(canonical_root, &canon) {
        return Err(GitError::Forbidden(format!(
            "path '{}' escapes repository root",
            path_to_posix(rel)
        )));
    }
    Ok(canon)
}

/// Truncates `text` to at most `max_bytes` UTF-8 bytes without splitting a scalar value.
pub fn truncate_utf8(mut text: String, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    (text, true)
}

/// Returns `true` when `s` is a valid lowercase/uppercase Git SHA-1 (40) or SHA-256 (64) hex OID.
pub fn is_git_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
