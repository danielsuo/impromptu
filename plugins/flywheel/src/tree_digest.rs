//! Portable deterministic SHA-256 content digests over workspace source trees and binary bundles,
//! structured dev-gate pass receipts, fast-forward provenance stamps, and staged artifact metadata.

use crate::lkg::{sha256_file, write_atomic_bytes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub const TREE_DIGEST_VERSION: u32 = 1;
pub const DEV_STAGED_META_SCHEMA_VERSION: u32 = 1;
pub const DEV_STAGED_META_FILENAME: &str = ".dev_staged_meta.json";
pub const DEFAULT_FAST_FORWARD_MAX_AGE_SECS: u64 = 24 * 60 * 60;
pub const MAX_FAST_FORWARD_CLOCK_SKEW_SECS: u64 = 300;
pub const DEFAULT_OSS_TREE_DIGEST_ROOTS: &[&str] = &["."];

const MAX_DIGEST_WORKERS: usize = 8;

/// Extra stack-specific directory/symlink exclusions for [`compute_tree_digest_for_roots_with_options`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeDigestOptions<'a> {
    /// Additional directory names skipped at any depth (in addition to `.git`, `.jj`, `.hg`,
    /// `node_modules`, `__pycache__`, and Cargo `target/`).
    pub extra_skip_dirs: &'a [&'a str],
    /// Additional directory or symlink names skipped directly at each covered tree root (e.g.
    /// build-system output symlinks).
    pub extra_root_skip_entries: &'a [&'a str],
}

/// Returns `true` when `raw` is a 64-character lowercase hexadecimal SHA-256 digest.
pub fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(crate) fn hash_len_prefixed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update(bytes.len().to_string().as_bytes());
    hasher.update(b":");
    hasher.update(bytes);
    hasher.update(b"\0");
}

/// Returns `true` when `verified_at_epoch_secs` is neither further in the future than
/// [`MAX_FAST_FORWARD_CLOCK_SKEW_SECS`] nor older than `max_age_secs` relative to `now_epoch_secs`.
pub fn is_timestamp_fresh(
    verified_at_epoch_secs: u64,
    now_epoch_secs: u64,
    max_age_secs: u64,
) -> bool {
    if verified_at_epoch_secs > now_epoch_secs.saturating_add(MAX_FAST_FORWARD_CLOCK_SKEW_SECS) {
        return false;
    }
    now_epoch_secs.saturating_sub(verified_at_epoch_secs) <= max_age_secs
}

/// Validates a workspace-relative subtree root (`"."` or POSIX-style relative path without `..`,
/// backslashes, leading `/`, or NUL bytes).
pub fn validate_tree_digest_root(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(['\0', '\\']) {
        return Err(format!(
            "invalid tree digest root '{raw}': must be non-empty without NUL or backslash"
        ));
    }
    if Path::new(trimmed).is_absolute() || trimmed.starts_with('/') {
        return Err(format!(
            "invalid tree digest root '{raw}': must be workspace-relative, not absolute"
        ));
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                return Err(format!(
                    "invalid tree digest root '{raw}': must not contain '..'"
                ));
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        Ok(".".to_string())
    } else {
        Ok(parts.join("/"))
    }
}

/// Computes the deterministic SHA-256 bundle digest across sorted `(binary_name, sha256)` pairs.
pub fn compute_bundle_sha256(digests: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    for (name, sha) in digests {
        hasher.update(name.as_bytes());
        hasher.update(b":");
        hasher.update(sha.as_bytes());
        hasher.update(b"\n");
    }
    hex_encode(&hasher.finalize())
}

/// Computes per-binary SHA-256 digests and their combined bundle digest in parallel.
pub fn compute_binary_digests(
    source_dir: &Path,
    binaries: &[String],
) -> Result<(BTreeMap<String, String>, String), String> {
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .min(MAX_DIGEST_WORKERS)
        .min(binaries.len());
    let mut digests = BTreeMap::new();
    if workers <= 1 {
        for name in binaries {
            let (sha, _) = sha256_file(&source_dir.join(name))?;
            digests.insert(name.clone(), sha);
        }
    } else {
        let next = AtomicUsize::new(0);
        let mut results: Vec<(usize, Result<String, String>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    let next = &next;
                    scope.spawn(move || {
                        let mut local = Vec::new();
                        loop {
                            let idx = next.fetch_add(1, Ordering::Relaxed);
                            if idx >= binaries.len() {
                                break;
                            }
                            let res = sha256_file(&source_dir.join(&binaries[idx])).map(|(s, _)| s);
                            local.push((idx, res));
                        }
                        local
                    })
                })
                .collect();
            let mut merged = Vec::with_capacity(binaries.len());
            for h in handles {
                merged.extend(h.join().map_err(|_| "binary digest worker panicked".to_string())?);
            }
            Ok::<_, String>(merged)
        })?;
        results.sort_by_key(|(idx, _)| *idx);
        for (idx, res) in results {
            digests.insert(binaries[idx].clone(), res?);
        }
    }
    let bundle_sha256 = compute_bundle_sha256(&digests);
    Ok((digests, bundle_sha256))
}

/// Verifies that `expected_digests` is non-empty, self-consistent with `expected_bundle_sha256`,
/// and matches the live SHA-256 digests of every listed binary inside `source_dir`.
pub fn verify_binary_bundle(
    source_dir: &Path,
    expected_digests: &BTreeMap<String, String>,
    expected_bundle_sha256: &str,
) -> Result<(), String> {
    if expected_digests.is_empty() {
        return Err("receipt has no binary_digests".to_string());
    }
    let computed_bundle = compute_bundle_sha256(expected_digests);
    if !is_valid_sha256_hex(expected_bundle_sha256) || expected_bundle_sha256 != computed_bundle {
        return Err("receipt bundle_sha256 does not match binary_digests".to_string());
    }
    let names: Vec<String> = expected_digests.keys().cloned().collect();
    let (live_digests, live_bundle) = compute_binary_digests(source_dir, &names)?;
    if &live_digests != expected_digests || live_bundle != expected_bundle_sha256 {
        return Err("staged binaries in dev_bin_dir do not match receipt SHA-256 digests".to_string());
    }
    Ok(())
}

/// Deterministic content digest of covered source trees inside a workspace.
///
/// `base_cl` and `workspace_dirty` are recorded as provenance only and are intentionally excluded
/// from `sha256`, so a pre-submit worker workspace matches a clean synced workspace if and only if
/// every file path, entry kind, executable bit, byte size, and content digest is identical.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TreeDigest {
    pub version: u32,
    pub sha256: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub roots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_cl: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub workspace_dirty: bool,
}

impl TreeDigest {
    /// Returns `true` when this digest is a valid, non-empty, current-version snapshot.
    pub fn is_valid(&self) -> bool {
        self.version == TREE_DIGEST_VERSION
            && self.file_count > 0
            && is_valid_sha256_hex(&self.sha256)
    }

    /// Returns `true` when this digest is a valid, non-empty, current-version snapshot of a clean
    /// (non-dirty) workspace.
    pub fn is_valid_clean(&self) -> bool {
        self.is_valid() && !self.workspace_dirty
    }

    /// Returns `true` when both digests are valid, non-empty, same-version snapshots of the exact
    /// same root set and file contents.
    pub fn matches_content(&self, other: &Self) -> bool {
        self.is_valid()
            && other.version == TREE_DIGEST_VERSION
            && self.file_count == other.file_count
            && self.total_bytes == other.total_bytes
            && self.roots == other.roots
            && self.sha256 == other.sha256
    }
}

/// Passing gate/audit receipt bound to an exact `(tree_sha256, bundle_sha256)` pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevGateReceipt {
    pub verified_at_epoch_secs: u64,
    pub tree_sha256: String,
    pub bundle_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cl: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_targets: Vec<String>,
    pub tests_passed: bool,
    pub ui_audit_required: bool,
    pub ui_audit_passed: bool,
    pub readyz_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_boot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_gate_cmd: Option<String>,
}

impl DevGateReceipt {
    pub fn is_fresh(&self, now_epoch_secs: u64, max_age_secs: u64) -> bool {
        is_timestamp_fresh(self.verified_at_epoch_secs, now_epoch_secs, max_age_secs)
    }

    pub fn matches_artifacts(&self, tree_sha256: &str, bundle_sha256: &str) -> bool {
        is_valid_sha256_hex(tree_sha256)
            && is_valid_sha256_hex(bundle_sha256)
            && self.tree_sha256 == tree_sha256
            && self.bundle_sha256 == bundle_sha256
    }

    /// Returns `true` when this receipt matches `(tree_sha256, bundle_sha256)` and recorded
    /// `readyz_ok`, `tests_passed`, and (when required) `ui_audit_passed`.
    pub fn is_complete_pass_for(&self, tree_sha256: &str, bundle_sha256: &str) -> bool {
        self.matches_artifacts(tree_sha256, bundle_sha256)
            && self.readyz_ok
            && self.tests_passed
            && (!self.ui_audit_required || self.ui_audit_passed)
    }

    pub fn ui_audit_already_passed(
        &self,
        tree_sha256: &str,
        bundle_sha256: &str,
        now_epoch_secs: u64,
        max_age_secs: u64,
    ) -> bool {
        self.matches_artifacts(tree_sha256, bundle_sha256)
            && self.is_fresh(now_epoch_secs, max_age_secs)
            && self.readyz_ok
            && self.ui_audit_passed
    }

    fn check_common(
        &self,
        tree_sha256: &str,
        bundle_sha256: &str,
        now_epoch_secs: u64,
        max_age_secs: u64,
    ) -> Result<(), String> {
        if !self.matches_artifacts(tree_sha256, bundle_sha256) {
            return Err("gate receipt does not match current tree/bundle digest".into());
        }
        if !self.is_fresh(now_epoch_secs, max_age_secs) {
            return Err(format!(
                "gate receipt is stale or clock-skewed (verified_at={}, now={now_epoch_secs}, max_age={max_age_secs}s)",
                self.verified_at_epoch_secs
            ));
        }
        if !self.readyz_ok {
            return Err("gate receipt recorded readyz_ok=false".into());
        }
        if !self.tests_passed {
            return Err("gate receipt recorded tests_passed=false".into());
        }
        Ok(())
    }

    /// Checks whether this receipt proves all `required_targets` and (if requested) the UI audit
    /// already passed for the exact `(tree_sha256, bundle_sha256)` within `max_age_secs`.
    pub fn covers_targets_and_audit(
        &self,
        required_targets: &[String],
        require_ui_audit: bool,
        tree_sha256: &str,
        bundle_sha256: &str,
        now_epoch_secs: u64,
        max_age_secs: u64,
    ) -> Result<(), String> {
        self.check_common(tree_sha256, bundle_sha256, now_epoch_secs, max_age_secs)?;
        if self.custom_gate_cmd.is_some() {
            return Err("gate receipt came from an opaque --dev-gate-cmd, not --dev-gate".into());
        }
        let covered: BTreeSet<&str> = self.test_targets.iter().map(String::as_str).collect();
        let missing: Vec<&str> = required_targets
            .iter()
            .map(String::as_str)
            .filter(|t| !covered.contains(t))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "gate receipt does not cover required test target(s): {}",
                missing.join(", ")
            ));
        }
        if require_ui_audit && !self.ui_audit_passed {
            return Err("gate receipt has not passed UI audit for this UI-affecting change".into());
        }
        Ok(())
    }

    /// Checks whether this receipt proves the exact `expected_cmd` `--dev-gate-cmd` already passed
    /// for `(tree_sha256, bundle_sha256)` within `max_age_secs`.
    pub fn covers_custom_gate_cmd(
        &self,
        expected_cmd: &str,
        tree_sha256: &str,
        bundle_sha256: &str,
        now_epoch_secs: u64,
        max_age_secs: u64,
    ) -> Result<(), String> {
        self.check_common(tree_sha256, bundle_sha256, now_epoch_secs, max_age_secs)?;
        let Some(recorded) = self
            .custom_gate_cmd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err("gate receipt was not produced by a --dev-gate-cmd".into());
        };
        let expected = expected_cmd.trim();
        if expected.is_empty() || recorded != expected {
            return Err(
                "pre-submit --dev-gate-cmd does not match requested --dev-gate-cmd".into(),
            );
        }
        Ok(())
    }

    /// Merges newly passed targets and UI audit outcome from `next` into `self` when both describe
    /// the exact same `(tree_sha256, bundle_sha256)` and typed `--dev-gate` flow.
    pub fn merge_typed_pass(&self, mut next: Self) -> Self {
        if self.custom_gate_cmd.is_none()
            && next.custom_gate_cmd.is_none()
            && self.tests_passed
            && self.matches_artifacts(&next.tree_sha256, &next.bundle_sha256)
        {
            let mut merged: BTreeSet<String> = self.test_targets.iter().cloned().collect();
            merged.extend(next.test_targets);
            next.test_targets = merged.into_iter().collect();
            next.ui_audit_passed = next.ui_audit_passed || self.ui_audit_passed;
        }
        next
    }
}

/// How a [`FastForwardStamp`] established that binaries with an older embedded build revision
/// validly represent `synced_cl`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FastForwardOrigin {
    /// Reused an already-staged pre-submit dev build whose tree content digest matched a verified
    /// submitted revision (requires a passing [`DevGateReceipt`]).
    #[default]
    TreeDigest,
    /// Produced by a stamped build in a clean workspace synced to `synced_cl` where the build
    /// system returned a cache-hit binary carrying an earlier volatile revision stamp.
    SyncedBuildCacheHit,
    /// Deployed a strictly UI-asset-only range via the atomic `IMP_UI_ASSETS_ROOT` disk overlay on
    /// top of already-verified binaries at `from_build_cl` (zero Rust rebuild, zero restart).
    UiAssetsOnly,
    /// Advanced a strictly non-runtime, non-embedded documentation-only range on top of an
    /// already-verified clean gated receipt at `from_build_cl` (zero rebuild, test, or restart).
    DocsOnly,
}

impl FastForwardOrigin {
    fn is_tree_digest(&self) -> bool {
        matches!(self, Self::TreeDigest)
    }
}

/// Provenance recorded when `dev_verified.json` covers a verified `synced_cl` using staged
/// binaries whose minimum embedded build revision is `from_build_cl` (`<= synced_cl`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FastForwardStamp {
    pub from_build_cl: u64,
    pub submitted_cl: u64,
    pub synced_cl: u64,
    pub tree_sha256: String,
    pub bundle_sha256: String,
    pub stamped_at_epoch_secs: u64,
    #[serde(default, skip_serializing_if = "FastForwardOrigin::is_tree_digest")]
    pub origin: FastForwardOrigin,
}

/// Sidecar metadata stored next to staged dev binaries (`<dev_bin_dir>/.dev_staged_meta.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevStagedMetadata {
    pub schema_version: u32,
    pub updated_at_epoch_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_cl: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub build_cls: BTreeMap<String, Option<u64>>,
    pub binary_digests: BTreeMap<String, String>,
    pub bundle_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_boot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_digest: Option<TreeDigest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_receipt: Option<DevGateReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_forwarded: Option<FastForwardStamp>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub slim_dev_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_tree_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_cl: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets_cl: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets_sha256: Option<String>,
}

pub fn dev_staged_meta_path(dev_bin_dir: &Path) -> PathBuf {
    dev_bin_dir.join(DEV_STAGED_META_FILENAME)
}

pub fn load_dev_staged_metadata(dev_bin_dir: &Path) -> Result<Option<DevStagedMetadata>, String> {
    let path = dev_staged_meta_path(dev_bin_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!("failed reading staged metadata {}: {e}", path.display()));
        }
    };
    let meta: DevStagedMetadata = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid staged metadata {}: {e}", path.display()))?;
    if meta.schema_version != DEV_STAGED_META_SCHEMA_VERSION {
        return Err(format!(
            "unsupported staged metadata schema_version={} in {} (expected {DEV_STAGED_META_SCHEMA_VERSION})",
            meta.schema_version,
            path.display()
        ));
    }
    Ok(Some(meta))
}

pub fn write_dev_staged_metadata(
    dev_bin_dir: &Path,
    meta: &DevStagedMetadata,
) -> Result<(), String> {
    let path = dev_staged_meta_path(dev_bin_dir);
    let bytes = serde_json::to_vec_pretty(meta)
        .map_err(|e| format!("failed serializing staged metadata: {e}"))?;
    write_atomic_bytes(&path, &bytes, "devmeta")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TreeEntryKind {
    File { executable: bool },
    Symlink,
}

struct PendingEntry {
    rel_path: String,
    full_path: PathBuf,
    kind: TreeEntryKind,
}

enum HashedEntry {
    File { executable: bool, size: u64, sha256: String },
    Symlink { target: Vec<u8> },
}

fn should_skip_dir(
    parent: &Path,
    name: &str,
    at_tree_root: bool,
    opts: &TreeDigestOptions<'_>,
) -> bool {
    match name {
        ".git" | ".jj" | ".hg" | "node_modules" | "__pycache__" => true,
        "target" => parent.join("Cargo.toml").is_file(),
        _ => {
            opts.extra_skip_dirs.contains(&name)
                || (at_tree_root && opts.extra_root_skip_entries.contains(&name))
        }
    }
}

fn should_skip_file(name: &str) -> bool {
    name == ".DS_Store"
        || name.ends_with(".swp")
        || name.ends_with(".pyc")
        || name.ends_with(".tsbuildinfo")
}

fn is_executable_metadata(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

fn collect_tree_entries(
    dir: &Path,
    rel_prefix: &str,
    at_tree_root: bool,
    opts: &TreeDigestOptions<'_>,
    out: &mut Vec<PendingEntry>,
) -> Result<(), String> {
    let rd = fs::read_dir(dir)
        .map_err(|e| format!("failed reading directory {}: {e}", dir.display()))?;
    for entry_res in rd {
        let entry =
            entry_res.map_err(|e| format!("failed reading entry in {}: {e}", dir.display()))?;
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            return Err(format!(
                "non-UTF-8 path entry under {}: {}",
                dir.display(),
                os_name.to_string_lossy()
            ));
        };
        let full_path = entry.path();
        let meta = fs::symlink_metadata(&full_path)
            .map_err(|e| format!("failed stat {}: {e}", full_path.display()))?;
        let ft = meta.file_type();
        let rel_path = format!("{rel_prefix}/{name}");
        if ft.is_dir() {
            if should_skip_dir(dir, name, at_tree_root, opts) {
                continue;
            }
            collect_tree_entries(&full_path, &rel_path, false, opts, out)?;
        } else if ft.is_file() {
            if should_skip_file(name) {
                continue;
            }
            out.push(PendingEntry {
                rel_path,
                full_path,
                kind: TreeEntryKind::File { executable: is_executable_metadata(&meta) },
            });
        } else if ft.is_symlink() {
            if at_tree_root && opts.extra_root_skip_entries.contains(&name) {
                continue;
            }
            out.push(PendingEntry { rel_path, full_path, kind: TreeEntryKind::Symlink });
        } else {
            return Err(format!(
                "unsupported non-regular filesystem entry in tree digest: {}",
                full_path.display()
            ));
        }
    }
    Ok(())
}

fn hash_entry(entry: &PendingEntry) -> Result<HashedEntry, String> {
    match entry.kind {
        TreeEntryKind::File { executable } => {
            let (sha256, size) = sha256_file(&entry.full_path)?;
            Ok(HashedEntry::File { executable, size, sha256 })
        }
        TreeEntryKind::Symlink => {
            let target = fs::read_link(&entry.full_path)
                .map_err(|e| format!("failed readlink {}: {e}", entry.full_path.display()))?;
            #[cfg(unix)]
            let bytes = {
                use std::os::unix::ffi::OsStrExt;
                target.as_os_str().as_bytes().to_vec()
            };
            #[cfg(not(unix))]
            let bytes = target.to_string_lossy().into_owned().into_bytes();
            Ok(HashedEntry::Symlink { target: bytes })
        }
    }
}

/// Computes the deterministic SHA-256 content digest across a standalone OSS repository root.
pub fn compute_repo_tree_digest(
    repo_root: &Path,
    base_cl: Option<u64>,
    workspace_dirty: bool,
) -> Result<Option<TreeDigest>, String> {
    compute_tree_digest_for_roots(repo_root, DEFAULT_OSS_TREE_DIGEST_ROOTS, base_cl, workspace_dirty)
}

/// Computes the deterministic SHA-256 content digest across the specified workspace-relative roots
/// using default OSS exclusions.
pub fn compute_tree_digest_for_roots(
    workspace: &Path,
    roots: &[&str],
    base_cl: Option<u64>,
    workspace_dirty: bool,
) -> Result<Option<TreeDigest>, String> {
    compute_tree_digest_for_roots_with_options(
        workspace,
        roots,
        base_cl,
        workspace_dirty,
        &TreeDigestOptions::default(),
    )
}

/// Computes the deterministic SHA-256 content digest across the specified workspace-relative roots
/// with stack-specific skip options. Returns `Ok(None)` when zero files are present.
pub fn compute_tree_digest_for_roots_with_options(
    workspace: &Path,
    roots: &[&str],
    base_cl: Option<u64>,
    workspace_dirty: bool,
    opts: &TreeDigestOptions<'_>,
) -> Result<Option<TreeDigest>, String> {
    let mut sorted_roots: Vec<String> = roots
        .iter()
        .map(|r| validate_tree_digest_root(r))
        .collect::<Result<_, _>>()?;
    sorted_roots.sort();
    sorted_roots.dedup();

    let mut present_roots = Vec::new();
    let mut root_states = Vec::with_capacity(sorted_roots.len());
    let mut entries = Vec::new();

    for root in &sorted_roots {
        let root_path = if root == "." { workspace.to_path_buf() } else { workspace.join(root) };
        match fs::symlink_metadata(&root_path) {
            Ok(meta) if meta.file_type().is_dir() => {
                present_roots.push(root.clone());
                root_states.push((root.as_str(), true));
                collect_tree_entries(&root_path, root, true, opts, &mut entries)?;
            }
            Ok(_) => {
                return Err(format!("tree digest root is not a directory: {}", root_path.display()));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                root_states.push((root.as_str(), false));
            }
            Err(e) => {
                return Err(format!("failed stat tree digest root {}: {e}", root_path.display()));
            }
        }
    }

    if entries.is_empty() {
        return Ok(None);
    }
    entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .min(MAX_DIGEST_WORKERS)
        .min(entries.len());

    let mut hashed: Vec<(usize, Result<HashedEntry, String>)> = if workers <= 1 {
        entries.iter().enumerate().map(|(i, e)| (i, hash_entry(e))).collect()
    } else {
        let next = AtomicUsize::new(0);
        let entries_ref = &entries;
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    let next = &next;
                    scope.spawn(move || {
                        let mut local = Vec::new();
                        loop {
                            let idx = next.fetch_add(1, Ordering::Relaxed);
                            if idx >= entries_ref.len() {
                                break;
                            }
                            local.push((idx, hash_entry(&entries_ref[idx])));
                        }
                        local
                    })
                })
                .collect();
            let mut out = Vec::with_capacity(entries_ref.len());
            for h in handles {
                match h.join() {
                    Ok(chunk) => out.extend(chunk),
                    Err(_) => out.push((0, Err("tree digest worker thread panicked".into()))),
                }
            }
            out
        })
    };
    hashed.sort_by_key(|(idx, _)| *idx);

    let mut hasher = Sha256::new();
    hasher.update(b"impromptu-tree-digest-v1\n");
    for (root, present) in root_states {
        hasher.update(b"R\0");
        hasher.update(root.len().to_string().as_bytes());
        hasher.update(b":");
        hasher.update(root.as_bytes());
        hasher.update(if present { b"\0P\n" } else { b"\0A\n" });
    }

    let mut total_bytes = 0u64;
    for (idx, res) in hashed {
        let item = res?;
        let rel = &entries[idx].rel_path;
        match item {
            HashedEntry::File { executable, size, sha256 } => {
                total_bytes = total_bytes.saturating_add(size);
                hasher.update(if executable { b"F\0x\0" } else { b"F\0r\0" });
                hasher.update(rel.len().to_string().as_bytes());
                hasher.update(b":");
                hasher.update(rel.as_bytes());
                hasher.update(b"\0");
                hasher.update(size.to_string().as_bytes());
                hasher.update(b"\0");
                hasher.update(sha256.as_bytes());
                hasher.update(b"\n");
            }
            HashedEntry::Symlink { target } => {
                total_bytes = total_bytes.saturating_add(target.len() as u64);
                hasher.update(b"L\0");
                hasher.update(rel.len().to_string().as_bytes());
                hasher.update(b":");
                hasher.update(rel.as_bytes());
                hasher.update(b"\0");
                hasher.update(target.len().to_string().as_bytes());
                hasher.update(b":");
                hasher.update(&target);
                hasher.update(b"\n");
            }
        }
    }

    Ok(Some(TreeDigest {
        version: TREE_DIGEST_VERSION,
        sha256: hex_encode(&hasher.finalize()),
        file_count: entries.len(),
        total_bytes,
        roots: present_roots,
        base_cl,
        workspace_dirty,
    }))
}
