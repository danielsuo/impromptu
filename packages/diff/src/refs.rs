//! Boundary parsing & hardening for [`ChangeRef`], `change_key`, revisions, relative paths,
//! hashes, deterministic node IDs, and `FileCategory` / `orphan_dist_only` classification.

use crate::types::{
    DiffHunk, DiffProviderDescribe, FileCategory, FileDiffMeta, FileStatus, SnapshotStats,
    ID_PREFIX_COMMENT_EXT, ID_PREFIX_COMMENT_LOCAL, ID_PREFIX_PROGRESS, ID_PREFIX_REVIEW,
    ID_PREFIX_SNAPSHOT, ID_PREFIX_TOUR, MAX_CHANGE_REF_LEN, MAX_DIFF_LINE_BYTES, MAX_LOCATOR_LEN,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static LOCAL_ID_SEQ: AtomicU64 = AtomicU64::new(1);

const SAFE_INLINE_IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "avif"];
const BINARY_EXTS: &[&str] = &[
    "wasm", "pdf", "zip", "gz", "tgz", "bz2", "xz", "zst", "tar", "7z", "rar", "jar", "war",
    "class", "o", "a", "so", "dylib", "dll", "exe", "bin", "dat", "db", "sqlite", "sqlite3",
    "woff", "woff2", "ttf", "otf", "eot", "mp3", "mp4", "mov", "webm", "wav", "ogg", "flac",
    "parquet", "arrow", "npy", "npz", "pt", "onnx", "pb",
];
const LOCKFILE_NAMES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "poetry.lock",
    "uv.lock",
    "Pipfile.lock",
    "Gemfile.lock",
    "composer.lock",
    "go.sum",
    "flake.lock",
    "MODULE.bazel.lock",
];
const ALLOWED_UI_DIST_FILES: &[&str] = &[
    "asset_manifest.json",
    "boot.css",
    "boot.js",
    "shell.html",
    "shell_boot.js",
    "theme.css",
    "custom-elements.json",
    "llms.txt",
];

/// Supported canonical [`ChangeRef`] schemes (`specs/diff-mode.md` §4.2).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ChangeScheme {
    Git,
    Ws,
    Jj,
    Patch,
    Forge(String),
    Github,
    Review(String),
}

impl ChangeScheme {
    pub fn scheme_name(&self) -> &str {
        match self {
            Self::Git => "git",
            Self::Ws => "ws",
            Self::Jj => "jj",
            Self::Patch => "patch",
            Self::Forge(_) => "forge",
            Self::Github => "github",
            Self::Review(_) => "review",
        }
    }

    /// Canonical routing key matched against `DiffProviderDescribe::schemes` (e.g. `"git"`,
    /// `"review:myhost"`, `"forge:origin"`).
    pub fn route_key(&self) -> String {
        match self {
            Self::Forge(alias) => format!("forge:{alias}"),
            Self::Review(adapter) => format!("review:{adapter}"),
            other => other.scheme_name().to_string(),
        }
    }

    /// Canonical provider token used in `change_key = "<provider>:<sha256_32hex>"` (`[a-z0-9_-]+`
    /// so `change:<change_key>` always satisfies `Store::normalize_tag` and `MAX_TAG_LEN = 128`).
    pub fn provider_id(&self) -> String {
        match self {
            Self::Forge(alias) => format!("forge-{alias}"),
            Self::Review(adapter) => adapter.clone(),
            other => other.scheme_name().to_string(),
        }
    }
}

/// Validated canonical `<scheme>:<locator>` change reference (`specs/diff-mode.md` §4.2).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChangeRef {
    pub scheme: ChangeScheme,
    pub locator: String,
    canonical: String,
}

impl ChangeRef {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() || raw.len() > MAX_CHANGE_REF_LEN {
            return Err(format!("change_ref must be 1..={MAX_CHANGE_REF_LEN} bytes"));
        }
        if raw.starts_with('-') {
            return Err(format!("change_ref '{raw}' must not start with '-'"));
        }
        if raw.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
            || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("change_ref must not contain whitespace, NUL, or control characters".into());
        }
        if raw.contains("://") {
            return Err(format!("change_ref '{raw}' must use '<scheme>:<locator>', not a URL"));
        }
        let (scheme_raw, rest) = raw
            .split_once(':')
            .ok_or_else(|| format!("change_ref '{raw}' must use '<scheme>:<locator>'"))?;
        if rest.is_empty() {
            return Err(format!("change_ref '{raw}' has empty locator"));
        }
        if rest.starts_with('-') {
            return Err(format!("change_ref '{raw}' locator must not start with '-'"));
        }

        let (scheme, locator) = match scheme_raw {
            "git" => {
                validate_git_locator(rest)?;
                (ChangeScheme::Git, rest.to_string())
            }
            "ws" => {
                validate_workspace_id(rest)?;
                (ChangeScheme::Ws, rest.to_string())
            }
            "jj" => {
                validate_jj_locator(rest)?;
                (ChangeScheme::Jj, rest.to_string())
            }
            "patch" => {
                let loc = validate_patch_locator(rest)?;
                (ChangeScheme::Patch, loc)
            }
            "github" => {
                validate_repo_pr_locator("github", rest)?;
                (ChangeScheme::Github, rest.to_string())
            }
            "forge" => {
                let (alias, target) = rest.split_once(':').ok_or_else(|| {
                    format!("forge change_ref '{raw}' must use 'forge:<alias>:<owner>/<repo>#<num>'")
                })?;
                validate_adapter_slug("forge alias", alias)?;
                validate_repo_pr_locator("forge", target)?;
                (ChangeScheme::Forge(alias.to_string()), target.to_string())
            }
            "review" => {
                let (adapter, id) = rest.split_once(':').ok_or_else(|| {
                    format!("review change_ref '{raw}' must use 'review:<adapter>:<id>'")
                })?;
                validate_adapter_slug("review adapter", adapter)?;
                if matches!(adapter, "git" | "ws" | "jj" | "patch" | "forge" | "github" | "review")
                {
                    return Err(format!(
                        "review adapter '{adapter}' collides with reserved OSS scheme"
                    ));
                }
                validate_review_id(id)?;
                (ChangeScheme::Review(adapter.to_string()), id.to_string())
            }
            other => {
                return Err(format!(
                    "unsupported change_ref scheme '{other}' (expected git, ws, jj, patch, forge, github, or review)"
                ));
            }
        };

        let canonical = match &scheme {
            ChangeScheme::Forge(alias) => format!("forge:{alias}:{locator}"),
            ChangeScheme::Review(adapter) => format!("review:{adapter}:{locator}"),
            s => format!("{}:{locator}", s.scheme_name()),
        };
        Ok(Self { scheme, locator, canonical })
    }

    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    pub fn provider_id(&self) -> String {
        self.scheme.provider_id()
    }

    /// Computes canonical `change_key = "<provider>:<sha256_32hex(canonical_change_ref)>"`.
    pub fn change_key(&self) -> String {
        compute_change_key(&self.provider_id(), &self.canonical)
    }

    /// Computes canonical `change:<change_key>` Store tag (guaranteed `<= 128` bytes).
    pub fn change_tag(&self) -> String {
        format!("change:{}", self.change_key())
    }
}

impl fmt::Display for ChangeRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

pub fn validate_adapter_slug(label: &str, raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > 32 {
        return Err(format!("{label} '{raw}' must be 1..=32 ASCII characters"));
    }
    let bytes = raw.as_bytes();
    if !bytes[0].is_ascii_lowercase() {
        return Err(format!("{label} '{raw}' must start with a lowercase ASCII letter"));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(format!("{label} '{raw}' must match [a-z][a-z0-9_-]{{0,31}}"));
    }
    Ok(raw.to_string())
}

pub fn validate_provider_id(raw: &str) -> Result<String, String> {
    validate_adapter_slug("provider", raw)
}

pub fn validate_workspace_id(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > 64 {
        return Err(format!("workspace id '{raw}' must be 1..=64 characters"));
    }
    let bytes = raw.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || raw.contains("..")
        || !bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "workspace id '{raw}' must match [A-Za-z0-9][A-Za-z0-9._-]{{0,63}} without '..'"
        ));
    }
    Ok(raw.to_string())
}

/// Validates a revision/locator specifier (non-empty, `<= 256` bytes, no leading `-`, whitespace,
/// NUL, or control chars).
pub fn validate_rev_spec(label: &str, raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > MAX_LOCATOR_LEN {
        return Err(format!("{label} must be 1..={MAX_LOCATOR_LEN} bytes"));
    }
    if raw.starts_with('-') {
        return Err(format!("{label} '{raw}' must not start with '-'"));
    }
    if raw.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("{label} must not contain whitespace, NUL, or control characters"));
    }
    Ok(raw.to_string())
}

fn validate_git_locator(raw: &str) -> Result<(), String> {
    validate_rev_spec("git target", raw)?;
    if let Some(rest) = raw.strip_prefix("wt:") {
        let (ws_id, target) = rest
            .split_once(':')
            .ok_or_else(|| format!("git worktree ref '{raw}' must use 'git:wt:<id>:<target>'"))?;
        validate_workspace_id(ws_id)?;
        return validate_git_locator(target);
    }
    if let Some(range) = raw.strip_prefix("stack:") {
        let (base, tip) = range
            .split_once("..")
            .ok_or_else(|| format!("git stack ref '{raw}' must use 'git:stack:<base>..<tip>'"))?;
        if base.is_empty()
            || tip.is_empty()
            || base.ends_with('.')
            || tip.starts_with('.')
            || tip.starts_with('-')
        {
            return Err(format!("invalid git stack range '{raw}'"));
        }
        validate_git_atom(base)?;
        validate_git_atom(tip)?;
        return Ok(());
    }
    if matches!(raw, "@worktree" | "@staged" | "@unstaged" | "@head") {
        return Ok(());
    }
    if let Some((a, b)) = raw.split_once("...") {
        if a.is_empty()
            || b.is_empty()
            || a.ends_with('.')
            || b.starts_with('.')
            || b.contains("..")
        {
            return Err(format!("invalid git merge-base range '{raw}'"));
        }
        validate_git_atom(a)?;
        validate_git_atom(b)?;
        return Ok(());
    }
    if let Some((a, b)) = raw.split_once("..") {
        if a.is_empty()
            || b.is_empty()
            || a.ends_with('.')
            || b.starts_with('.')
            || b.contains("..")
        {
            return Err(format!("invalid git range '{raw}'"));
        }
        validate_git_atom(a)?;
        validate_git_atom(b)?;
        return Ok(());
    }
    validate_git_atom(raw)
}

fn validate_git_atom(raw: &str) -> Result<(), String> {
    validate_rev_spec("git revision", raw)?;
    if raw.starts_with('/') || raw.ends_with('/') || raw.contains("//") || raw.contains("..") {
        return Err(format!("invalid git revision '{raw}'"));
    }
    if raw.bytes().any(|b| matches!(b, b':' | b'?' | b'*' | b'[' | b'\\' | b';' | b'|' | b'`')) {
        return Err(format!("invalid character in git revision '{raw}'"));
    }
    Ok(())
}

/// Validates a bounded read-only `jj:` change ID, `@`, `@-`, or `a::b` / `a..b` range. Rejects
/// option injection, traversal, arbitrary revset function calls, and shell metacharacters.
pub fn validate_jj_locator(raw: &str) -> Result<String, String> {
    validate_rev_spec("jj revision", raw)?;
    if let Some((a, b)) = raw.split_once("::") {
        if a.is_empty() || b.is_empty() || b.contains("::") || b.contains("..") {
            return Err(format!("invalid jj range '{raw}'"));
        }
        validate_jj_atom(a)?;
        validate_jj_atom(b)?;
        return Ok(raw.to_string());
    }
    if raw.contains("..") {
        return Err(format!("invalid jj revision '{raw}': '..' forbidden (use 'a::b' range)"));
    }
    validate_jj_atom(raw)?;
    Ok(raw.to_string())
}

fn validate_jj_atom(raw: &str) -> Result<(), String> {
    if raw.is_empty() || raw.starts_with('-') || raw.starts_with('/') || raw.ends_with('/') {
        return Err(format!("invalid jj revision atom '{raw}'"));
    }
    if raw == "@" || raw == "@-" {
        return Ok(());
    }
    if let Some(rest) = raw.strip_suffix('-') {
        if rest.is_empty() {
            return Err(format!("invalid jj revision atom '{raw}'"));
        }
        return validate_jj_ident(rest);
    }
    validate_jj_ident(raw)
}

fn validate_jj_ident(raw: &str) -> Result<(), String> {
    if raw.contains("..")
        || raw.contains("//")
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'@'))
    {
        return Err(format!("invalid jj revision identifier '{raw}'"));
    }
    if raw.starts_with('.') || raw.ends_with('.') {
        return Err(format!("invalid jj revision identifier '{raw}'"));
    }
    Ok(())
}

fn validate_patch_locator(raw: &str) -> Result<String, String> {
    validate_rev_spec("patch locator", raw)?;
    if let Some(hex_part) = raw.strip_prefix("blob:") {
        let clean = validate_sha256_hex(hex_part)?;
        return Ok(format!("blob:{clean}"));
    }
    if raw.contains("..") || raw.contains('/') || raw.contains('\\') || raw.contains(':') {
        return Err(format!("invalid patch locator '{raw}'"));
    }
    if !raw.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        || raw.starts_with('.')
    {
        return Err(format!("invalid patch locator '{raw}'"));
    }
    Ok(raw.to_string())
}

fn validate_repo_pr_locator(scheme: &str, raw: &str) -> Result<(), String> {
    validate_rev_spec(scheme, raw)?;
    if raw.contains("..") {
        return Err(format!("invalid {scheme} locator '{raw}': '..' forbidden"));
    }
    let (repo_path, num) = raw
        .split_once('#')
        .ok_or_else(|| format!("{scheme} locator '{raw}' must use '<owner>/<repo>#<num>'"))?;
    let (owner, repo) = repo_path
        .split_once('/')
        .ok_or_else(|| format!("{scheme} locator '{raw}' must use '<owner>/<repo>#<num>'"))?;
    let valid_seg = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && !s.starts_with('.')
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    };
    if !valid_seg(owner) || !valid_seg(repo) || repo.contains('/') {
        return Err(format!("invalid {scheme} owner/repo in '{raw}'"));
    }
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) || num.starts_with('0') {
        return Err(format!("invalid {scheme} PR/MR number in '{raw}'"));
    }
    Ok(())
}

fn validate_review_id(raw: &str) -> Result<(), String> {
    validate_rev_spec("review id", raw)?;
    if raw.contains("..") || raw.starts_with('/') || raw.ends_with('/') || raw.starts_with('.') {
        return Err(format!("invalid review id '{raw}'"));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'#'))
    {
        return Err(format!("invalid character in review id '{raw}'"));
    }
    Ok(())
}

/// Validates and canonicalizes a repository-relative POSIX path (rejects empty, leading `-`, NUL,
/// control chars, backslashes, absolute roots, drive prefixes, and `.` / `..` segments).
pub fn validate_rel_path(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > 1024 {
        return Err("relative path must be 1..=1024 bytes".into());
    }
    if raw.starts_with('-') {
        return Err(format!("relative path '{raw}' must not start with '-'"));
    }
    if raw.starts_with('/') || raw.ends_with('/') {
        return Err(format!("relative path '{raw}' must be a clean relative path"));
    }
    if raw.bytes().any(|b| b.is_ascii_control() || b == b'\\')
        || raw.chars().any(char::is_control)
    {
        return Err("relative path must not contain NUL, control characters, or '\\'".into());
    }
    if raw.as_bytes().get(1) == Some(&b':') && raw.as_bytes()[0].is_ascii_alphabetic() {
        return Err(format!("relative path '{raw}' must not contain a drive prefix"));
    }
    let mut segs = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!("relative path '{raw}' contains forbidden segment '{seg}'"));
        }
        segs.push(seg);
    }
    if segs.first().is_some_and(|s| s.starts_with('-')) {
        return Err(format!("relative path '{raw}' must not start with '-'"));
    }
    Ok(segs.join("/"))
}

pub fn validate_sha256_hex(raw: &str) -> Result<String, String> {
    if raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(raw.to_string())
    } else {
        Err(format!("expected 64-char lowercase hex sha256, got '{raw}'"))
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn sha256_prefix_hex(bytes: &[u8], hex_len: usize) -> String {
    let full = sha256_hex(bytes);
    full[..hex_len.min(full.len())].to_string()
}

pub fn compute_change_key(provider: &str, canonical_change_ref: &str) -> String {
    let digest = sha256_prefix_hex(canonical_change_ref.as_bytes(), 32);
    format!("{provider}:{digest}")
}

pub fn validate_change_key(raw: &str) -> Result<String, String> {
    let (provider, hex32) = raw
        .split_once(':')
        .ok_or_else(|| format!("change_key '{raw}' must use '<provider>:<sha256_32hex>'"))?;
    validate_provider_id(provider)?;
    if hex32.len() != 32 || !hex32.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!("change_key '{raw}' must end with 32 lowercase hex chars"));
    }
    Ok(raw.to_string())
}

pub fn snapshot_node_id(change_key: &str) -> String {
    format!("{ID_PREFIX_SNAPSHOT}{change_key}")
}

pub fn review_node_id(change_key: &str) -> String {
    format!("{ID_PREFIX_REVIEW}{change_key}")
}

/// Canonical external comment ID: `dcmt-ext-<sha256_32hex(provider, change_key, external_id)>`.
pub fn external_comment_node_id(provider: &str, change_key: &str, external_id: &str) -> String {
    let mut h = Sha256::new();
    h.update(provider.as_bytes());
    h.update(b"\0");
    h.update(change_key.as_bytes());
    h.update(b"\0");
    h.update(external_id.as_bytes());
    let hex_full = hex::encode(h.finalize());
    format!("{ID_PREFIX_COMMENT_EXT}{}", &hex_full[..32])
}

/// Generates a fresh monotonic UUIDv7-shaped local comment ID `dcmt-<uuidv7>`.
pub fn fresh_local_comment_id(now_ms: i64) -> String {
    let ts = (now_ms.max(0) as u64) & 0x0000_ffff_ffff_ffff;
    let seq = LOCAL_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut entropy = Sha256::new();
    entropy.update(ts.to_be_bytes());
    entropy.update(std::process::id().to_be_bytes());
    entropy.update(seq.to_be_bytes());
    let d = entropy.finalize();

    let rand_a = (u16::from_be_bytes([d[0], d[1]]) & 0x0fff) | 0x7000;
    let rand_b_hi = (u16::from_be_bytes([d[2], d[3]]) & 0x3fff) | 0x8000;
    let rand_b_lo = [d[4], d[5], d[6], d[7], d[8], d[9]];
    format!(
        "{ID_PREFIX_COMMENT_LOCAL}{:08x}-{:04x}-{:04x}-{:04x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        (ts >> 16) as u32,
        (ts & 0xffff) as u16,
        rand_a,
        rand_b_hi,
        rand_b_lo[0],
        rand_b_lo[1],
        rand_b_lo[2],
        rand_b_lo[3],
        rand_b_lo[4],
        rand_b_lo[5],
    )
}

/// Canonical `dtour:<sha256_32hex>` node ID keyed by
/// `(change_key, snapshot_hash, base_snapshot_hash, schema_version, generator_id)`.
pub fn tour_node_id(
    change_key: &str,
    snapshot_hash: &str,
    base_snapshot_hash: Option<&str>,
    schema_version: u32,
    generator_id: &str,
) -> String {
    let mut h = Sha256::new();
    h.update(change_key.as_bytes());
    h.update(b"\0");
    h.update(snapshot_hash.as_bytes());
    h.update(b"\0");
    h.update(base_snapshot_hash.unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(schema_version.to_be_bytes());
    h.update(b"\0");
    h.update(generator_id.as_bytes());
    let hex_full = hex::encode(h.finalize());
    format!("{ID_PREFIX_TOUR}{}", &hex_full[..32])
}

/// Canonical `dprog:<change_key>:<principal_hash16>` node ID.
pub fn progress_node_id(change_key: &str, principal: &str) -> String {
    let ph = sha256_prefix_hex(principal.as_bytes(), 16);
    format!("{ID_PREFIX_PROGRESS}{change_key}:{ph}")
}

/// Computes the stable reviewed-state key for a hunk (`specs/diff-mode.md` §6.1).
pub fn hunk_reviewed_hash(path: &str, hunk: &DiffHunk) -> String {
    let mut h = Sha256::new();
    h.update(b"hunk\0");
    h.update(path.as_bytes());
    h.update(b"\0");
    h.update(hunk.content_hash.as_bytes());
    h.update(b"\0");
    h.update(hunk.context_before_hash.as_bytes());
    h.update(b"\0");
    h.update(hunk.context_after_hash.as_bytes());
    hex::encode(h.finalize())
}

/// Computes the stable reviewed-state key for a `file_only` entry (`specs/diff-mode.md` §6.1).
pub fn file_only_reviewed_hash(path: &str, file_hash: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"file_only\0");
    h.update(path.as_bytes());
    h.update(b"\0");
    h.update(file_hash.as_bytes());
    hex::encode(h.finalize())
}

/// Computes canonical `h:<sha256_16hex>` hunk ID over `(path, span, raw_body)`.
pub fn compute_hunk_id(
    path: &str,
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    raw_lines: &[(u8, &str)],
) -> String {
    let mut h = Sha256::new();
    h.update(path.as_bytes());
    h.update(b"\0");
    h.update(old_start.to_be_bytes());
    h.update(old_count.to_be_bytes());
    h.update(new_start.to_be_bytes());
    h.update(new_count.to_be_bytes());
    h.update(b"\0");
    for (prefix, body) in raw_lines {
        h.update([*prefix]);
        h.update(body.as_bytes());
        h.update(b"\n");
    }
    let full = hex::encode(h.finalize());
    format!("h:{}", &full[..16])
}

/// Truncates a diff line to `max_bytes` (default `MAX_DIFF_LINE_BYTES = 4096`) on a valid UTF-8
/// boundary, returning `(text, truncated, full_bytes)`.
pub fn truncate_line_utf8(raw: &str, max_bytes: usize) -> (String, bool, Option<u64>) {
    if raw.len() <= max_bytes {
        return (raw.to_string(), false, None);
    }
    let full = raw.len() as u64;
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    (raw[..end].to_string(), true, Some(full))
}

pub fn cap_diff_line(raw: &str) -> (String, bool, Option<u64>) {
    truncate_line_utf8(raw, MAX_DIFF_LINE_BYTES)
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Returns `true` when `path` is a generated frontend artifact under `clients/web/dist/**` or
/// `packages/<name>/ui/dist/**` (aligned with `packages/flywheel/src/diff_stat.rs`).
pub fn is_generated_frontend_output(path: &str) -> bool {
    let segs: Vec<&str> = path.split('/').collect();
    let tail: &[&str] = if segs.len() >= 3 && segs[0] == "clients" && segs[1] == "web" {
        &segs[2..]
    } else if segs.len() >= 4 && segs[0] == "packages" && segs[2] == "ui" && !segs[1].is_empty() {
        &segs[3..]
    } else {
        return false;
    };
    let Some((&file_name, dirs)) = tail.split_last() else {
        return false;
    };
    if dirs.iter().any(|d| matches!(*d, "tests" | "__tests__" | "src" | "scripts" | "tools")) {
        return false;
    }
    let dist_count = dirs.iter().filter(|d| **d == "dist").count();
    if dist_count > 1 {
        return false;
    }
    if file_name == "asset_manifest.json" {
        return true;
    }
    if path.strip_prefix("clients/web/dist/").is_some_and(|name| ALLOWED_UI_DIST_FILES.contains(&name)) {
        return true;
    }
    if dist_count != 1 {
        return false;
    }
    let Some((stem, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && matches!(ext.to_ascii_lowercase().as_str(), "js" | "css" | "map")
}

fn is_ui_hand_authored_source(path: &str) -> bool {
    if is_generated_frontend_output(path) || path.starts_with("clients/web/src/") {
        return false;
    }
    let segs: Vec<&str> = path.split('/').collect();
    let tail: &[&str] = if segs.len() >= 3 && segs[0] == "clients" && segs[1] == "web" {
        &segs[2..]
    } else if segs.len() >= 4 && segs[0] == "packages" && segs[2] == "ui" && !segs[1].is_empty() {
        &segs[3..]
    } else {
        return false;
    };
    let Some((&file_name, dirs)) = tail.split_last() else {
        return false;
    };
    if dirs
        .iter()
        .any(|d| matches!(*d, "dist" | "scripts" | "tools" | "tests" | "__tests__"))
    {
        return false;
    }
    let low = file_name.to_ascii_lowercase();
    if low.contains(".test.") || low.contains(".spec.") {
        return false;
    }
    let Some((stem, ext)) = low.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && matches!(ext, "ts" | "tsx" | "mts" | "js" | "mjs" | "css" | "html" | "svg" | "webmanifest")
}

pub fn is_safe_inline_image_path(path: &str) -> bool {
    // SVGs deliberately return false: they render as text diffs (never inline SVG DOM).
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| SAFE_INLINE_IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

pub fn mime_for_path(path: &str, is_binary: bool) -> String {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        "json" => "application/json",
        _ if is_binary => "application/octet-stream",
        _ => "text/plain",
    }
    .to_string()
}

pub fn language_for_path(path: &str) -> Option<String> {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    if matches!(file_name, "BUILD" | "BUILD.bazel" | "WORKSPACE") || file_name.ends_with(".bzl") {
        return Some("starlark".into());
    }
    if file_name == "Dockerfile" {
        return Some("dockerfile".into());
    }
    if file_name == "Makefile" {
        return Some("makefile".into());
    }
    let ext = file_name.rsplit_once('.')?.1.to_ascii_lowercase();
    let lang = match ext.as_str() {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "jsx",
        "py" | "pyi" => "python",
        "go" => "go",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "sh" | "bash" | "zsh" => "bash",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "json" | "jsonc" | "json5" => "json",
        "md" | "markdown" => "markdown",
        "css" => "css",
        "html" | "htm" => "html",
        "sql" => "sql",
        "proto" => "protobuf",
        "lean" => "lean",
        "svg" | "xml" => "xml",
        _ => return None,
    };
    Some(lang.to_string())
}

pub fn has_generated_header(sample_lines: &[&str]) -> bool {
    sample_lines.iter().take(8).any(|line| {
        let low = line.to_ascii_lowercase();
        (low.contains("@generated") && !low.contains("not @generated"))
            || low.contains("code generated by")
            || low.contains("do not edit. generated")
            || low.contains("automatically generated by")
    })
}

/// Classifies a repository-relative path (plus binary flag and optional header lines) into a
/// canonical [`FileCategory`].
pub fn classify_file_category(
    path: &str,
    is_binary: bool,
    header_sample: &[&str],
) -> FileCategory {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let low_name = file_name.to_ascii_lowercase();
    let ext = low_name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let segs: Vec<&str> = path.split('/').collect();

    if is_safe_inline_image_path(path) {
        return FileCategory::Image;
    }
    if is_binary || BINARY_EXTS.contains(&ext) {
        return FileCategory::Binary;
    }
    if segs
        .iter()
        .take(segs.len().saturating_sub(1))
        .any(|s| matches!(*s, "vendor" | "third_party" | "node_modules" | "extern"))
    {
        return FileCategory::Vendored;
    }
    if LOCKFILE_NAMES.contains(&file_name) || low_name.ends_with(".lock") {
        return FileCategory::Lockfile;
    }
    if is_generated_frontend_output(path)
        || low_name.ends_with(".pb.go")
        || low_name.ends_with(".pb.rs")
        || low_name.ends_with(".pb.cc")
        || low_name.ends_with(".pb.h")
        || low_name.ends_with("_pb2.py")
        || low_name.ends_with(".generated.ts")
        || low_name.ends_with(".generated.rs")
        || low_name.ends_with(".g.dart")
        || low_name.ends_with(".min.js")
        || low_name.ends_with(".min.css")
        || ext == "map"
        || segs.iter().take(segs.len().saturating_sub(1)).any(|s| matches!(*s, "generated" | "gen"))
        || has_generated_header(header_sample)
    {
        return FileCategory::Generated;
    }
    if segs
        .iter()
        .take(segs.len().saturating_sub(1))
        .any(|s| matches!(*s, "tests" | "test" | "__tests__" | "benches"))
        || low_name.ends_with("_test.rs")
        || low_name.ends_with("_tests.rs")
        || low_name.ends_with("_test.go")
        || low_name.ends_with("_test.py")
        || (low_name.starts_with("test_") && ext == "py")
        || low_name.contains(".test.")
        || low_name.contains(".spec.")
    {
        return FileCategory::Test;
    }
    if matches!(ext, "md" | "markdown" | "rst" | "adoc" | "txt")
        || matches!(file_name, "LICENSE" | "NOTICE" | "AUTHORS" | "CHANGELOG")
        || segs.first().is_some_and(|s| matches!(*s, "docs" | "doc" | "specs"))
    {
        return FileCategory::Doc;
    }
    if matches!(
        ext,
        "toml" | "yaml" | "yml" | "json" | "jsonc" | "json5" | "ini" | "cfg" | "conf" | "bzl"
    ) || matches!(
        file_name,
        "BUILD" | "BUILD.bazel" | "WORKSPACE" | "Makefile" | "Dockerfile" | ".gitignore"
    ) {
        return FileCategory::Config;
    }
    FileCategory::Source
}

/// Computes aggregate [`SnapshotStats`] (including `generated_lines` and `orphan_dist_only`
/// aligned with `packages/flywheel/src/diff_stat.rs`).
pub fn compute_snapshot_stats(files: &[FileDiffMeta]) -> SnapshotStats {
    let mut stats = SnapshotStats { files: files.len() as u32, ..Default::default() };
    let mut has_frontend_dist = false;
    let mut has_hand_authored_ui_source = false;

    for f in files {
        stats.added = stats.added.saturating_add(f.added);
        stats.deleted = stats.deleted.saturating_add(f.deleted);
        stats.hunks = stats.hunks.saturating_add(f.hunk_ids.len() as u32);
        if f.is_file_only {
            stats.file_only = stats.file_only.saturating_add(1);
        }
        let changed = f.added.saturating_add(f.deleted);
        if f.category == FileCategory::Generated {
            stats.generated_lines = stats.generated_lines.saturating_add(changed);
        }
        let is_regular_dist = f.category == FileCategory::Generated
            && f.old_path.is_none()
            && !matches!(f.status, FileStatus::ModeOnly | FileStatus::Conflicted)
            && is_generated_frontend_output(&f.path);
        if is_regular_dist {
            has_frontend_dist = true;
        } else if changed > 0
            && !matches!(f.category, FileCategory::Binary | FileCategory::Image)
            && is_ui_hand_authored_source(&f.path)
        {
            has_hand_authored_ui_source = true;
        }
    }
    stats.orphan_dist_only = has_frontend_dist && !has_hand_authored_ui_source;
    stats
}

/// Computes canonical `snapshot_hash` over sorted file metadata and raw patch bytes.
pub fn compute_snapshot_hash(files: &[FileDiffMeta], raw_patch: &[u8]) -> String {
    let mut ordered: Vec<&FileDiffMeta> = files.iter().collect();
    ordered.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.old_path.cmp(&b.old_path)));
    let mut h = Sha256::new();
    h.update(b"impromptu-diff-snapshot-v1\0");
    for f in ordered {
        h.update(f.path.as_bytes());
        h.update(b"\0");
        if let Some(ref old) = f.old_path {
            h.update(old.as_bytes());
        }
        h.update(b"\0");
        h.update(f.status.as_str().as_bytes());
        h.update(b"\0");
        if let Some(ref om) = f.old_mode {
            h.update(om.as_bytes());
        }
        h.update(b"\0");
        if let Some(ref nm) = f.new_mode {
            h.update(nm.as_bytes());
        }
        h.update(b"\0");
    }
    h.update(b"\0patch\0");
    h.update(Sha256::digest(raw_patch));
    hex::encode(h.finalize())
}

/// Resolves a deterministic `scheme -> provider_id` routing table from provider `*/describe`
/// replies, failing closed on duplicate claims unless disambiguated by `provider_priority`
/// (`specs/diff-mode.md` §4.2).
pub fn build_provider_route_table(
    providers: &[DiffProviderDescribe],
    provider_priority: &[String],
) -> Result<BTreeMap<String, String>, String> {
    let rank = |id: &str| -> Option<usize> { provider_priority.iter().position(|p| p == id) };
    let mut table: BTreeMap<String, String> = BTreeMap::new();
    for desc in providers {
        if desc.schema_version != crate::types::DIFF_SCHEMA_VERSION {
            return Err(format!(
                "provider '{}' reports unsupported schema_version {} (expected {})",
                desc.id,
                desc.schema_version,
                crate::types::DIFF_SCHEMA_VERSION
            ));
        }
        validate_provider_id(&desc.id)?;
        for raw_scheme in &desc.schemes {
            let scheme = raw_scheme.trim();
            if scheme.is_empty() {
                return Err(format!("provider '{}' declared an empty scheme", desc.id));
            }
            if let Some(existing) = table.get(scheme) {
                if existing == &desc.id {
                    continue;
                }
                match (rank(existing), rank(&desc.id)) {
                    (Some(ra), Some(rb)) if rb > ra => {
                        table.insert(scheme.to_string(), desc.id.clone());
                    }
                    (Some(ra), Some(rb)) if ra > rb => {}
                    (None, Some(_)) => {
                        table.insert(scheme.to_string(), desc.id.clone());
                    }
                    (Some(_), None) => {}
                    _ => {
                        return Err(format!(
                            "duplicate DiffProvider scheme '{scheme}' claimed by '{existing}' and '{}' without provider_priority ordering",
                            desc.id
                        ));
                    }
                }
            } else {
                table.insert(scheme.to_string(), desc.id.clone());
            }
        }
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_classifiers_recognize_packages_ui_dist_and_sources() {
        assert!(is_generated_frontend_output("packages/swarm/ui/dist/feed.js"));
        assert!(is_generated_frontend_output("packages/tasks/ui/dist/index.js.map"));
        assert!(is_generated_frontend_output("clients/web/dist/asset_manifest.json"));
        assert!(!is_generated_frontend_output("packages/swarm/ui/feed.ts"));
        assert!(!is_generated_frontend_output("plugins/swarm/ui/dist/feed.js"));

        assert!(is_ui_hand_authored_source("packages/swarm/ui/feed.ts"));
        assert!(is_ui_hand_authored_source("packages/workbench/ui/shell.css"));
        assert!(!is_ui_hand_authored_source("packages/swarm/ui/dist/feed.js"));
        assert!(!is_ui_hand_authored_source("packages/swarm/ui/tests/feed.test.ts"));
        assert!(!is_ui_hand_authored_source("plugins/swarm/ui/feed.ts"));
    }
}
