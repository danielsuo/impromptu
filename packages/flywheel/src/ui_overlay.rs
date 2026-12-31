//! Base-revision-pinned, file-lock-serialized, crash-safe optimistic live UI overlay stack.
//!
//! Layers verified, small, pure `.css`/`.ts` patches (`<= 80` changed source lines, zero Rust or
//! non-UI files) above a caller-supplied UI asset overlay root (the directory/symlink configured
//! via `IMP_UI_ASSETS_ROOT` in the UI server) for instant zero-restart hot-swaps.
//!
//! Revision identifiers are strictly opaque strings (hashed when deriving on-disk directory names)
//! so `git`/`jj` commit SHAs and downstream VCS revision identifiers behave identically. The
//! caller passes `assets_root` and optional `plugin_roots` explicitly; this module never reads
//! environment variables or embeds vendor-specific paths.
//!
//! ## On-disk layout
//!
//! Given `assets_root = <parent>/<name>` (for example `<state>/ui-assets`):
//! - `<parent>/<name>`: symlink atomically swapped via `rename(2)` to the active composed release.
//! - `<parent>/.<name>.lkg`: symlink pointing to the latest health-probed, committed release.
//! - `<parent>/.<name>.overlay/`:
//!   - `overlay.lock`: advisory `flock(2)` file (never unlinked).
//!   - `state.json` and `state.json.bak`: atomically replaced, `fsync`-backed committed state.
//!   - `bases/<base_id>/`: immutable staged snapshot of allowlisted base UI assets.
//!   - `patches/<patch_key>/files/`: immutable staged snapshot of each active patch's assets.
//!   - `releases/<release_id>/`: immutable composed release directories (retaining `active`,
//!     `lkg`, and `previous` so in-flight readers never observe torn files).
//!   - `yielded/<seq>-<patch_key>/`: archived files and metadata for patches yielded to a newer
//!     base revision on `reconcile` conflict (bounded to [`MAX_YIELDED_ARCHIVES`]).
//!
//! ## Crash-safety protocol
//!
//! Every mutating operation acquires an exclusive `flock`, runs recovery first, stages into a
//! sibling `.staging.*` directory, ensures `.lkg` points to the prior verified release, atomically
//! swaps `assets_root` to the candidate release, runs the caller's `health_probe` under an RAII
//! rollback guard (rolling back even on panic), and writes `state.json` **only** after the probe
//! succeeds. Any crash before `state.json` commits is automatically rolled back to the committed
//! release on the next mutation or [`UiOverlayStack::recover`] call.

use crate::ui_assets::{
    is_shell_module_dist_js_name, is_shell_module_ts_name, ALLOWED_UI_DIST_FILES,
    ALLOWED_UI_SUBDIRS, PACKED_UI_DIST_FILES, SHELL_BOOT_SRC_REL, SHELL_HTML_REL,
};
use flate2::{Compression, GzBuilder};
use crate::fs_io::write_file_atomic;
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg, OFlag};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Hard ceiling on total changed source lines (`added + deleted`) per optimistic overlay patch.
pub const MAX_OVERLAY_SOURCE_LINES: usize = 80;
/// Default patch TTL when [`OverlayPatch::ttl`] is `None` (30 minutes).
pub const DEFAULT_OVERLAY_TTL: Duration = Duration::from_secs(30 * 60);
/// Hard ceiling on patch TTL (2 hours).
pub const MAX_OVERLAY_TTL: Duration = Duration::from_secs(2 * 60 * 60);
/// Default timeout waiting to acquire the advisory overlay file lock.
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard ceiling on concurrently active overlay patches.
pub const MAX_ACTIVE_PATCHES: usize = 32;
/// Maximum byte size of any single staged UI asset file (16 MiB).
pub const MAX_ASSET_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of archived yielded-patch directories retained on disk.
pub const MAX_YIELDED_ARCHIVES: usize = 32;
/// Repo-relative path to the shared UI asset manifest merged across disjoint patches.
pub const ASSET_MANIFEST_REL: &str = "clients/web/dist/asset_manifest.json";

const STATE_SCHEMA_VERSION: u32 = 1;
const MANIFEST_SCHEMA_VERSION: u32 = 1;
const MAX_REVISION_LEN: usize = 256;
const MAX_PATCH_ID_LEN: usize = 128;
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);
const STATE_FILE_NAME: &str = "state.json";
const STATE_BACKUP_FILE_NAME: &str = "state.json.bak";
const LOCK_FILE_NAME: &str = "overlay.lock";
const BASES_DIR: &str = "bases";
const PATCHES_DIR: &str = "patches";
const RELEASES_DIR: &str = "releases";
const YIELDED_DIR: &str = "yielded";
const STAGING_PREFIX: &str = ".staging.";
const THEME_BOOTSTRAP_LABEL: &str = "clients/web/dist/asset_manifest.json#theme_bootstrap";

const PLUGIN_ASSET_SUBDIRS: &[&str] = &["ui", "assets"];
const BASE_SERVABLE_EXTENSIONS: &[&str] =
    &["js", "mjs", "css", "svg", "png", "webp", "ico", "woff2", "json", "webmanifest", "wasm"];

static UNIQUE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Configuration bounds and plugin root prefixes for [`UiOverlayStack`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiOverlayConfig {
    /// Maximum changed source lines (`added + deleted`) per patch (`1..=MAX_OVERLAY_SOURCE_LINES`).
    pub max_source_lines: usize,
    /// Default TTL used when [`OverlayPatch::ttl`] is `None` (`1ms..=max_ttl`).
    pub default_ttl: Duration,
    /// Maximum allowed patch TTL (`1ms..=MAX_OVERLAY_TTL`).
    pub max_ttl: Duration,
    /// Maximum wait for the advisory file lock before returning [`OverlayError::LockBusy`].
    pub lock_timeout: Duration,
    /// Maximum concurrently active overlay patches (`1..=MAX_ACTIVE_PATCHES`).
    pub max_active_patches: usize,
    /// Relative prefixes containing `<plugin>/{ui,assets}/` trees (defaults to `["packages"]`).
    pub plugin_roots: Vec<String>,
}

impl Default for UiOverlayConfig {
    fn default() -> Self {
        Self {
            max_source_lines: MAX_OVERLAY_SOURCE_LINES,
            default_ttl: DEFAULT_OVERLAY_TTL,
            max_ttl: MAX_OVERLAY_TTL,
            lock_timeout: DEFAULT_LOCK_TIMEOUT,
            max_active_patches: MAX_ACTIVE_PATCHES,
            plugin_roots: vec!["packages".to_string()],
        }
    }
}

impl UiOverlayConfig {
    /// Validates all configuration bounds and `plugin_roots` entries.
    pub fn validate(&self) -> Result<(), OverlayError> {
        if self.max_source_lines == 0 || self.max_source_lines > MAX_OVERLAY_SOURCE_LINES {
            return Err(OverlayError::InvalidConfig(format!(
                "max_source_lines must be in 1..={MAX_OVERLAY_SOURCE_LINES}, got {}",
                self.max_source_lines
            )));
        }
        if self.max_ttl.as_millis() == 0 || self.max_ttl > MAX_OVERLAY_TTL {
            return Err(OverlayError::InvalidConfig(format!(
                "max_ttl must be in 1ms..={MAX_OVERLAY_TTL:?}, got {:?}",
                self.max_ttl
            )));
        }
        if self.default_ttl.as_millis() == 0 || self.default_ttl > self.max_ttl {
            return Err(OverlayError::InvalidConfig(format!(
                "default_ttl must be in 1ms..={:?}, got {:?}",
                self.max_ttl, self.default_ttl
            )));
        }
        if self.max_active_patches == 0 || self.max_active_patches > MAX_ACTIVE_PATCHES {
            return Err(OverlayError::InvalidConfig(format!(
                "max_active_patches must be in 1..={MAX_ACTIVE_PATCHES}, got {}",
                self.max_active_patches
            )));
        }
        if self.plugin_roots.is_empty() {
            return Err(OverlayError::InvalidConfig(
                "plugin_roots must contain at least one relative prefix".to_string(),
            ));
        }
        let mut seen = BTreeSet::new();
        for root in &self.plugin_roots {
            let segs = validate_clean_rel_path(root).map_err(|e| {
                OverlayError::InvalidConfig(format!("invalid plugin_roots entry '{root}': {e}"))
            })?;
            if segs[0] == "clients" && (segs.len() == 1 || segs[1] == "web") {
                return Err(OverlayError::InvalidConfig(format!(
                    "plugin_roots entry '{root}' must not reside under 'clients/web/'"
                )));
            }
            if segs[0] == crate::ui_assets::AGENT_PLUGIN_DIR {
                return Err(OverlayError::InvalidConfig(format!(
                    "plugin_roots entry '{root}' must not reside under 'agent/'"
                )));
            }
            if !seen.insert(root.as_str()) {
                return Err(OverlayError::InvalidConfig(format!(
                    "duplicate plugin_roots entry '{root}'"
                )));
            }
        }
        let sorted: Vec<&str> = seen.into_iter().collect();
        for (idx, a) in sorted.iter().enumerate() {
            for b in &sorted[idx + 1..] {
                if b.strip_prefix(a).is_some_and(|rest| rest.starts_with('/')) {
                    return Err(OverlayError::InvalidConfig(format!(
                        "nested plugin_roots entries '{a}' and '{b}' are ambiguous"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// One hand-authored `.css` or `.ts` source file changed by an [`OverlayPatch`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PatchSourceFile {
    /// Repo-relative path to a `.css` or `.ts` UI source file.
    pub path: String,
    /// Lines added in this file.
    pub added: usize,
    /// Lines deleted in this file.
    pub deleted: usize,
}

impl PatchSourceFile {
    pub fn new(path: impl Into<String>, added: usize, deleted: usize) -> Self {
        Self { path: path.into(), added, deleted }
    }
}

/// Verified optimistic UI patch submitted to [`UiOverlayStack::apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayPatch {
    /// Stable patch identifier (for example a task ID).
    pub id: String,
    /// Opaque base revision this patch was built and verified against.
    pub base_rev: String,
    /// Must be `true` to confirm pre-apply verification passed.
    pub verified: bool,
    /// Non-empty opaque identifier or digest of the passing verification receipt.
    pub verification_receipt: String,
    /// Hand-authored `.css`/`.ts` source files changed by this patch (`1..=80` total lines).
    pub source_files: Vec<PatchSourceFile>,
    /// Optional full list of changed repo-relative paths from VCS diff-stat. Every entry must be
    /// declared in `source_files` or `asset_paths`, blocking undeclared Rust, build, config, or
    /// test files from slipping into an optimistic overlay.
    pub changed_paths: Vec<String>,
    /// Root directory containing the patch's built servable UI assets.
    pub assets_dir: PathBuf,
    /// Repo-relative servable asset paths to copy from `assets_dir` (may include
    /// `clients/web/dist/asset_manifest.json` for deterministic 3-way manifest merging and generated
    /// `clients/web/dist/shell.html` alongside a core UI `.css` or compiled `.js`/`.mjs` asset).
    pub asset_paths: Vec<String>,
    /// Optional TTL override (defaults to [`UiOverlayConfig::default_ttl`]).
    pub ttl: Option<Duration>,
    /// Optional opaque change reference (for example a draft commit or review ID).
    pub change_ref: Option<String>,
}

/// Single entry inside `clients/web/dist/asset_manifest.json` (fields ordered alphabetically for
/// deterministic JSON serialization matching the frontend build script).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayManifestEntry {
    pub bytes: u64,
    pub gzip_bytes: u64,
    pub mime: String,
    pub sha16: String,
    pub sha256: String,
}

/// Canonical `clients/web/dist/asset_manifest.json` representation (fields ordered alphabetically).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayAssetManifest {
    pub asset_manifest_hash: String,
    pub assets: BTreeMap<String, OverlayManifestEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_docs: Option<BTreeMap<String, OverlayManifestEntry>>,
    pub schema_version: u32,
    pub theme_bootstrap: String,
    pub ui_version: String,
}

/// Per-patch delta relative to the pinned base `clients/web/dist/asset_manifest.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestDelta {
    pub assets: BTreeMap<String, OverlayManifestEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_bootstrap: Option<String>,
}

/// Category of overlap reported in [`OverlayConflict`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    /// Two patches modify the same hand-authored source file.
    SourceFile,
    /// Two patches emit the same servable disk asset file (for example `clients/web/dist/boot.js`).
    AssetFile,
    /// Two patches modify the same logical key in `clients/web/dist/asset_manifest.json`.
    ManifestKey,
    /// Two patches both modify `theme_bootstrap` in `clients/web/dist/asset_manifest.json`.
    ThemeBootstrap,
    /// A different patch payload reuses an already-active patch ID.
    PatchId,
}

/// One overlapping resource between an incoming patch and an already-active patch.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OverlayConflictItem {
    pub kind: ConflictKind,
    pub path: String,
    pub existing_patch_id: String,
}

/// Typed conflict returned when an incoming patch overlaps one or more active overlay patches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayConflict {
    pub incoming_patch_id: String,
    pub items: Vec<OverlayConflictItem>,
}

impl fmt::Display for OverlayConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "overlay patch '{}' conflicts with ", self.incoming_patch_id)?;
        for (idx, item) in self.items.iter().enumerate() {
            if idx > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{} ({:?}: {})", item.existing_patch_id, item.kind, item.path)?;
        }
        Ok(())
    }
}

impl std::error::Error for OverlayConflict {}

/// Target restored when a candidate swap fails its `health_probe` or commit step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum RollbackTarget {
    /// `assets_root` was restored to this verified release directory (`lkg`).
    Release { path: PathBuf },
    /// No prior overlay existed; `assets_root` was removed so embedded assets are served.
    Embedded,
}

/// Errors returned by [`UiOverlayStack`] operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayError {
    InvalidConfig(String),
    InvalidRevision(String),
    InvalidPatchId(String),
    InvalidTtl {
        requested: Duration,
        max: Duration,
    },
    NoBase,
    ActivePatchesPresent {
        count: usize,
        base_rev: String,
    },
    BaseRevisionMismatch {
        expected: String,
        actual: String,
    },
    UnverifiedPatch {
        patch_id: String,
        reason: String,
    },
    PatchTooLarge {
        patch_id: String,
        source_lines: usize,
        max_lines: usize,
    },
    IneligiblePatch {
        patch_id: String,
        reason: String,
    },
    PathConfinement {
        path: String,
        reason: String,
    },
    InvalidManifest(String),
    Conflict(OverlayConflict),
    CapacityExceeded {
        active: usize,
        max: usize,
    },
    LockBusy {
        lock_path: PathBuf,
        holder: String,
        timeout: Duration,
    },
    HealthProbeFailed {
        operation: String,
        reason: String,
        rolled_back_to: RollbackTarget,
        rollback_error: Option<String>,
    },
    CorruptState(String),
    Io(String),
}

impl fmt::Display for OverlayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid overlay config: {msg}"),
            Self::InvalidRevision(msg) => write!(f, "invalid revision: {msg}"),
            Self::InvalidPatchId(msg) => write!(f, "invalid patch id: {msg}"),
            Self::InvalidTtl { requested, max } => {
                write!(f, "invalid overlay TTL {requested:?} (must be in 1ms..={max:?})")
            }
            Self::NoBase => f.write_str("overlay stack has no base revision set"),
            Self::ActivePatchesPresent { count, base_rev } => write!(
                f,
                "cannot replace base '{base_rev}' while {count} overlay patch(es) are active; call reconcile"
            ),
            Self::BaseRevisionMismatch { expected, actual } => write!(
                f,
                "patch base revision '{actual}' does not match active base '{expected}'"
            ),
            Self::UnverifiedPatch { patch_id, reason } => {
                write!(f, "patch '{patch_id}' is not verified: {reason}")
            }
            Self::PatchTooLarge { patch_id, source_lines, max_lines } => write!(
                f,
                "patch '{patch_id}' changes {source_lines} source lines (max {max_lines})"
            ),
            Self::IneligiblePatch { patch_id, reason } => {
                write!(f, "patch '{patch_id}' is ineligible for UI overlay: {reason}")
            }
            Self::PathConfinement { path, reason } => {
                write!(f, "path confinement violation for '{path}': {reason}")
            }
            Self::InvalidManifest(msg) => write!(f, "invalid asset manifest: {msg}"),
            Self::Conflict(conflict) => write!(f, "{conflict}"),
            Self::CapacityExceeded { active, max } => {
                write!(f, "overlay stack at capacity ({active}/{max} active patches)")
            }
            Self::LockBusy { lock_path, holder, timeout } => write!(
                f,
                "timed out after {timeout:?} waiting for overlay lock {} (holder: {holder})",
                lock_path.display()
            ),
            Self::HealthProbeFailed { operation, reason, rolled_back_to, rollback_error } => {
                write!(
                    f,
                    "{operation} failed health probe ({reason}); rolled back to {rolled_back_to:?}"
                )?;
                if let Some(err) = rollback_error {
                    write!(f, " (rollback error: {err})")?;
                }
                Ok(())
            }
            Self::CorruptState(msg) => write!(f, "corrupt overlay state: {msg}"),
            Self::Io(msg) => write!(f, "overlay I/O error: {msg}"),
        }
    }
}

impl std::error::Error for OverlayError {}

/// Public summary of one active overlay patch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayPatchSummary {
    pub id: String,
    pub base_rev: String,
    pub origin_base_rev: String,
    pub verification_receipt: String,
    pub change_ref: Option<String>,
    pub source_lines: usize,
    pub source_files: Vec<String>,
    pub asset_files: Vec<String>,
    pub manifest_keys: Vec<String>,
    pub applied_at_ms: u64,
    pub expires_at_ms: u64,
    pub expired: bool,
    pub fingerprint: String,
}

/// Snapshot of the overlay stack returned by [`UiOverlayStack::status`] and mutations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayStatus {
    pub assets_root: PathBuf,
    pub lkg_path: PathBuf,
    pub state_dir: PathBuf,
    pub generation: u64,
    pub base_rev: Option<String>,
    pub base_sha256: Option<String>,
    pub active_release: Option<PathBuf>,
    pub active_sha256: Option<String>,
    pub active_manifest_hash: Option<String>,
    pub lkg_release: Option<PathBuf>,
    pub previous_release: Option<PathBuf>,
    pub patches: Vec<OverlayPatchSummary>,
    pub needs_recovery: bool,
}

/// Result of [`UiOverlayStack::apply`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyOutcome {
    pub patch_id: String,
    /// `true` when the patch was newly staged and activated; `false` on idempotent replay.
    pub applied: bool,
    pub already_active: bool,
    pub status: OverlayStatus,
}

/// Result of [`UiOverlayStack::revert`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertOutcome {
    pub patch_id: String,
    /// `true` when an active patch was removed; `false` when already absent.
    pub reverted: bool,
    pub status: OverlayStatus,
}

/// Result of [`UiOverlayStack::expire_stale`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpireReport {
    pub expired_patch_ids: Vec<String>,
    pub status: OverlayStatus,
}

/// Record of an active patch yielded to a newer base revision during [`UiOverlayStack::reconcile`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct YieldedPatch {
    pub patch_id: String,
    pub origin_base_rev: String,
    pub head_rev: String,
    pub conflicting_paths: Vec<String>,
    /// Directory where the patch's exact asset bytes and metadata were preserved.
    pub archive_dir: PathBuf,
}

/// Result of [`UiOverlayStack::reconcile`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub previous_base_rev: Option<String>,
    pub head_rev: String,
    pub changed: bool,
    /// Patches already fully present in `head_rev` and peeled off automatically.
    pub peeled: Vec<String>,
    /// Disjoint patches cleanly retained above `head_rev`.
    pub retained: Vec<String>,
    /// Patches that conflicted with (or were only partially absorbed by) `head_rev` and yielded.
    pub yielded: Vec<YieldedPatch>,
    pub status: OverlayStatus,
}

/// Summary of repairs performed by [`UiOverlayStack::recover`] or pre-mutation recovery.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryReport {
    pub restored_state_from_backup: bool,
    pub recomposed_active_release: bool,
    pub restored_assets_link: bool,
    pub restored_lkg_link: bool,
    pub pruned_entries: usize,
}

impl RecoveryReport {
    pub fn repaired(&self) -> bool {
        self.restored_state_from_backup
            || self.recomposed_active_release
            || self.restored_assets_link
            || self.restored_lkg_link
            || self.pruned_entries > 0
    }
}

/// Computes the canonical 16-hex SHA-256 `asset_manifest_hash` over sorted `assets` entries,
/// matching `clients/web/src/asset_pack.rs::compute_asset_manifest_hash`.
pub fn compute_asset_manifest_hash(assets: &BTreeMap<String, OverlayManifestEntry>) -> String {
    let mut hasher = Sha256::new();
    for (key, entry) in assets {
        let record = format!(
            "{key}\0{}\0{}\0{}\0{}\0{}\n",
            entry.sha256, entry.sha16, entry.bytes, entry.gzip_bytes, entry.mime
        );
        hasher.update(record.as_bytes());
    }
    let digest = hasher.finalize();
    sha256_prefix_hex(&digest, 8)
}

/// Deterministically merges disjoint per-patch [`ManifestDelta`]s onto `base`, returning a typed
/// [`OverlayConflict`] if two patches modify the same logical manifest key or `theme_bootstrap`.
///
/// The result is independent of input slice order.
pub fn merge_asset_manifests(
    base: &OverlayAssetManifest,
    deltas: &[(&str, &ManifestDelta)],
) -> Result<OverlayAssetManifest, OverlayConflict> {
    let mut ordered: Vec<(&str, &ManifestDelta)> = deltas.to_vec();
    ordered.sort_by_key(|(id, _)| *id);

    let mut merged = base.clone();
    let mut key_owners: BTreeMap<&str, &str> = BTreeMap::new();
    let mut bootstrap_owner: Option<&str> = None;

    for (patch_id, delta) in ordered {
        let mut items = Vec::new();
        for (key, entry) in &delta.assets {
            if let Some(&owner) = key_owners.get(key.as_str()) {
                items.push(OverlayConflictItem {
                    kind: ConflictKind::ManifestKey,
                    path: key.clone(),
                    existing_patch_id: owner.to_string(),
                });
            } else {
                key_owners.insert(key.as_str(), patch_id);
                merged.assets.insert(key.clone(), entry.clone());
            }
        }
        if let Some(ref tb) = delta.theme_bootstrap {
            if let Some(owner) = bootstrap_owner {
                items.push(OverlayConflictItem {
                    kind: ConflictKind::ThemeBootstrap,
                    path: THEME_BOOTSTRAP_LABEL.to_string(),
                    existing_patch_id: owner.to_string(),
                });
            } else {
                bootstrap_owner = Some(patch_id);
                merged.theme_bootstrap = tb.clone();
            }
        }
        if !items.is_empty() {
            items.sort();
            return Err(OverlayConflict { incoming_patch_id: patch_id.to_string(), items });
        }
    }

    let hash = compute_asset_manifest_hash(&merged.assets);
    merged.asset_manifest_hash = hash.clone();
    merged.ui_version = hash;
    Ok(merged)
}

fn serialize_manifest(manifest: &OverlayAssetManifest) -> Result<Vec<u8>, OverlayError> {
    let mut out = serde_json::to_string_pretty(manifest)
        .map_err(|e| OverlayError::InvalidManifest(format!("failed encoding manifest: {e}")))?;
    out.push('\n');
    Ok(out.into_bytes())
}

fn parse_and_validate_manifest(bytes: &[u8]) -> Result<OverlayAssetManifest, OverlayError> {
    let raw = std::str::from_utf8(bytes)
        .map_err(|e| OverlayError::InvalidManifest(format!("manifest is not valid UTF-8: {e}")))?;
    let manifest: OverlayAssetManifest = serde_json::from_str(raw)
        .map_err(|e| OverlayError::InvalidManifest(format!("invalid JSON: {e}")))?;
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(OverlayError::InvalidManifest(format!(
            "unsupported schema_version {} (expected {MANIFEST_SCHEMA_VERSION})",
            manifest.schema_version
        )));
    }
    if !is_lower_hex(&manifest.asset_manifest_hash, 16)
        || manifest.ui_version != manifest.asset_manifest_hash
    {
        return Err(OverlayError::InvalidManifest(
            "asset_manifest_hash and ui_version must be matching 16-hex digests".to_string(),
        ));
    }
    if manifest.theme_bootstrap.to_ascii_lowercase().contains("</script") {
        return Err(OverlayError::InvalidManifest(
            "theme_bootstrap contains forbidden </script sequence".to_string(),
        ));
    }
    for (key, entry) in &manifest.assets {
        if !key.starts_with("ui/") || key.starts_with("ui/gallery/") {
            return Err(OverlayError::InvalidManifest(format!(
                "asset key '{key}' is outside public ui/ namespace"
            )));
        }
        let segs = validate_clean_rel_path(key)
            .map_err(|e| OverlayError::InvalidManifest(format!("bad asset key '{key}': {e}")))?;
        if segs.len() < 2 {
            return Err(OverlayError::InvalidManifest(format!(
                "asset key '{key}' is missing a filename"
            )));
        }
        validate_manifest_entry(key, entry)?;
    }
    if let Some(ref docs) = manifest.generated_docs {
        for (key, entry) in docs {
            if !is_clean_segment(key) {
                return Err(OverlayError::InvalidManifest(format!(
                    "invalid generated_docs key '{key}'"
                )));
            }
            validate_manifest_entry(key, entry)?;
        }
    }
    let expected = compute_asset_manifest_hash(&manifest.assets);
    if manifest.asset_manifest_hash != expected {
        return Err(OverlayError::InvalidManifest(format!(
            "asset_manifest_hash '{}' does not match canonical hash '{expected}'",
            manifest.asset_manifest_hash
        )));
    }
    Ok(manifest)
}

fn validate_manifest_entry(key: &str, entry: &OverlayManifestEntry) -> Result<(), OverlayError> {
    if !is_lower_hex(&entry.sha256, 64)
        || !is_lower_hex(&entry.sha16, 16)
        || !entry.sha256.starts_with(&entry.sha16)
    {
        return Err(OverlayError::InvalidManifest(format!(
            "asset '{key}' has invalid sha256/sha16"
        )));
    }
    if entry.mime.trim().is_empty() {
        return Err(OverlayError::InvalidManifest(format!("asset '{key}' has empty mime")));
    }
    Ok(())
}

fn build_manifest_entry(bytes: &[u8], mime: &str) -> Result<OverlayManifestEntry, OverlayError> {
    let sha256 = sha256_hex(bytes);
    let sha16 = sha256[..16].to_string();
    let mut encoder = GzBuilder::new().mtime(0).write(Vec::new(), Compression::best());
    encoder.write_all(bytes).map_err(|e| OverlayError::Io(format!("gzip compress failed: {e}")))?;
    let gz = encoder.finish().map_err(|e| OverlayError::Io(format!("gzip finish failed: {e}")))?;
    Ok(OverlayManifestEntry {
        bytes: bytes.len() as u64,
        gzip_bytes: gz.len() as u64,
        mime: mime.to_string(),
        sha16,
        sha256,
    })
}

fn strict_patch_mime(rel: &str) -> Option<&'static str> {
    let (_, ext) = rel.rsplit_once('.')?;
    match ext {
        "js" | "mjs" => Some("text/javascript; charset=utf-8"),
        "css" => Some("text/css; charset=utf-8"),
        _ => None,
    }
}

/// Maps a servable core `clients/web/` disk asset path to its logical `clients/web/dist/asset_manifest.json` key
/// (inverse of `clients/web/src/asset_pack.rs::map_logical_ui_path_to_disk`).
fn map_disk_ui_path_to_logical(rel: &str) -> Option<String> {
    let rest = rel.strip_prefix("clients/web/")?;
    let segs: Vec<&str> = rest.split('/').collect();
    match segs.as_slice() {
        ["dist", packed] if PACKED_UI_DIST_FILES.contains(packed) => {
            Some(format!("ui/{packed}"))
        }
        ["shell", "dist", file] if is_shell_module_dist_js_name(file) => {
            Some(format!("ui/shell/{file}"))
        }
        [pkg, "dist", tail @ ..]
            if ALLOWED_UI_SUBDIRS.contains(pkg)
                && !tail.is_empty()
                && !tail.contains(&"dist")
                && tail.last().is_some_and(|f| is_js_file(f)) =>
        {
            Some(format!("ui/{pkg}/{}", tail.join("/")))
        }
        [pkg, sub, "dist", file]
            if ALLOWED_UI_SUBDIRS.contains(pkg) && *sub != "dist" && is_js_file(file) =>
        {
            Some(format!("ui/{pkg}/{sub}/{file}"))
        }
        [pkg, tail @ ..]
            if ALLOWED_UI_SUBDIRS.contains(pkg)
                && !tail.is_empty()
                && !tail.contains(&"dist")
                && tail.last().is_some_and(|f| f.ends_with(".css")) =>
        {
            Some(format!("ui/{pkg}/{}", tail.join("/")))
        }
        _ => None,
    }
}

fn next_unique_suffix() -> String {
    let seq = UNIQUE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}.{seq}", std::process::id())
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sha256_prefix_hex(digest: &[u8], byte_len: usize) -> String {
    let mut out = String::with_capacity(byte_len * 2);
    for b in &digest[..byte_len] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn is_lower_hex(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn system_time_to_ms(time: SystemTime) -> Result<u64, OverlayError> {
    let dur = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| OverlayError::InvalidConfig("timestamp precedes UNIX_EPOCH".to_string()))?;
    u64::try_from(dur.as_millis())
        .map_err(|_| OverlayError::InvalidConfig("timestamp overflows u64 ms".to_string()))
}

fn validate_revision(rev: &str) -> Result<(), OverlayError> {
    if rev.is_empty() || rev.len() > MAX_REVISION_LEN {
        return Err(OverlayError::InvalidRevision(format!(
            "revision must be 1..={MAX_REVISION_LEN} bytes, got {}",
            rev.len()
        )));
    }
    if rev.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(OverlayError::InvalidRevision(format!(
            "revision '{rev}' must not contain whitespace or control characters"
        )));
    }
    Ok(())
}

fn validate_patch_id(id: &str) -> Result<(), OverlayError> {
    if id.is_empty() || id.len() > MAX_PATCH_ID_LEN {
        return Err(OverlayError::InvalidPatchId(format!(
            "patch id must be 1..={MAX_PATCH_ID_LEN} bytes, got {}",
            id.len()
        )));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
    {
        return Err(OverlayError::InvalidPatchId(format!(
            "patch id '{id}' must match [A-Za-z0-9][A-Za-z0-9._:-]*"
        )));
    }
    Ok(())
}

fn patch_dir_key(patch_id: &str) -> String {
    sha256_hex(patch_id.as_bytes())[..24].to_string()
}

fn is_clean_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && seg != "."
        && seg != ".."
        && seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_safe_plugin_name(seg: &str) -> bool {
    !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn validate_clean_rel_path(rel: &str) -> Result<Vec<&str>, String> {
    if rel.is_empty() {
        return Err("path is empty".to_string());
    }
    if rel.starts_with('/') || Path::new(rel).is_absolute() {
        return Err("absolute paths are forbidden".to_string());
    }
    if rel.ends_with('/') {
        return Err("trailing slash is forbidden".to_string());
    }
    if rel.contains('\0') || rel.contains('\\') {
        return Err("NUL bytes and backslashes are forbidden".to_string());
    }
    let segs: Vec<&str> = rel.split('/').collect();
    for seg in &segs {
        if *seg == ".." || *seg == "." {
            return Err("'.' and '..' traversal segments are forbidden".to_string());
        }
        if !is_clean_segment(seg) {
            return Err(format!("disallowed path segment '{seg}'"));
        }
        if matches!(*seg, "node_modules" | "target") {
            return Err(format!("forbidden directory segment '{seg}'"));
        }
    }
    Ok(segs)
}

fn is_frontend_test_path(segs: &[&str]) -> bool {
    if segs.iter().any(|s| matches!(*s, "tests" | "__tests__")) {
        return true;
    }
    let Some(name) = segs.last() else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    for ext in [".ts", ".tsx", ".mts", ".js", ".mjs", ".css"] {
        if let Some(stem) = lower.strip_suffix(ext) {
            if stem.ends_with(".test") || stem.ends_with(".spec") {
                return true;
            }
        }
    }
    false
}

fn is_build_config_json(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    (lower.starts_with("tsconfig") && lower.ends_with(".json"))
        || lower == "package.json"
        || lower == "package-lock.json"
}

fn is_base_servable_ext(file_name: &str) -> bool {
    let Some((_, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    BASE_SERVABLE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

fn is_js_file(file_name: &str) -> bool {
    file_name.ends_with(".js") || file_name.ends_with(".mjs")
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AssetScope {
    CoreUi,
    Plugin(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceLang {
    Css,
    Ts,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PatchAssetKind {
    Manifest,
    ShellHtml,
    Css(AssetScope),
    Js(AssetScope),
}

fn match_plugin_ui_rel<'a>(rel: &'a str, plugin_roots: &[String]) -> Option<(String, &'a str)> {
    if let Some(sub_rel) = rel.strip_prefix("agent/ui/") {
        return Some((crate::ui_assets::AGENT_PLUGIN_DIR.to_string(), sub_rel));
    }
    for root in plugin_roots {
        let Some(after_root) = rel.strip_prefix(root.as_str()).and_then(|s| s.strip_prefix('/'))
        else {
            continue;
        };
        let Some((plugin, after_plugin)) = after_root.split_once('/') else {
            continue;
        };
        if !is_safe_plugin_name(plugin) {
            continue;
        }
        let Some(sub_rel) = after_plugin.strip_prefix("ui/") else {
            continue;
        };
        return Some((format!("{root}/{plugin}"), sub_rel));
    }
    None
}

/// Returns `true` when `rel` is an allowlisted `.css`/`.ts` source file for an optimistic overlay.
pub fn is_overlay_source_path(rel: &str, plugin_roots: &[String]) -> bool {
    classify_source_file("probe", rel, plugin_roots).is_ok()
}

/// Returns `true` when `rel` is an allowlisted servable UI asset path for an optimistic overlay.
pub fn is_overlay_asset_path(rel: &str, plugin_roots: &[String]) -> bool {
    classify_patch_asset_path(rel, plugin_roots).is_ok()
}

fn classify_source_file(
    patch_id: &str,
    rel: &str,
    plugin_roots: &[String],
) -> Result<(AssetScope, SourceLang, bool), OverlayError> {
    let segs = validate_clean_rel_path(rel)
        .map_err(|reason| OverlayError::PathConfinement { path: rel.to_string(), reason })?;
    let file_name = segs[segs.len() - 1];
    let lower = file_name.to_ascii_lowercase();
    let lang = if lower.ends_with(".d.ts") {
        return Err(OverlayError::IneligiblePatch {
            patch_id: patch_id.to_string(),
            reason: format!("declaration file '{rel}' is not a pure .css/.ts source file"),
        });
    } else if file_name.ends_with(".css") {
        SourceLang::Css
    } else if file_name.ends_with(".ts") {
        SourceLang::Ts
    } else {
        return Err(OverlayError::IneligiblePatch {
            patch_id: patch_id.to_string(),
            reason: format!("source file '{rel}' is not a pure .css or .ts file"),
        });
    };

    if rel == SHELL_BOOT_SRC_REL {
        return Ok((AssetScope::CoreUi, SourceLang::Ts, false));
    }
    if segs.len() >= 4 && segs[0] == "clients" && segs[1] == "web" && segs[2] == "shell" {
        let tail = &segs[3..];
        if tail.contains(&"dist") || is_frontend_test_path(tail) {
            return Err(OverlayError::IneligiblePatch {
                patch_id: patch_id.to_string(),
                reason: format!("source file '{rel}' must not be under dist/ or tests/"),
            });
        }
        if tail.len() == 1 && is_shell_module_ts_name(tail[0]) {
            return Ok((AssetScope::CoreUi, SourceLang::Ts, false));
        }
        return Err(OverlayError::PathConfinement {
            path: rel.to_string(),
            reason: "clients/web/shell overlay sources must be top-level .ts modules".to_string(),
        });
    }

    if segs.len() >= 4 && segs[0] == "clients" && segs[1] == "web" && ALLOWED_UI_SUBDIRS.contains(&segs[2]) {
        let tail = &segs[3..];
        if tail.contains(&"dist") || is_frontend_test_path(tail) {
            return Err(OverlayError::IneligiblePatch {
                patch_id: patch_id.to_string(),
                reason: format!("source file '{rel}' must not be under dist/ or tests/"),
            });
        }
        let is_theme_ts = segs[2] == "theme" && lang == SourceLang::Ts;
        return Ok((AssetScope::CoreUi, lang, is_theme_ts));
    }

    if let Some((plugin_key, sub_rel)) = match_plugin_ui_rel(rel, plugin_roots) {
        let tail: Vec<&str> = sub_rel.split('/').collect();
        if tail.contains(&"dist") || is_frontend_test_path(&tail) {
            return Err(OverlayError::IneligiblePatch {
                patch_id: patch_id.to_string(),
                reason: format!("plugin source file '{rel}' must not be under dist/ or tests/"),
            });
        }
        return Ok((AssetScope::Plugin(plugin_key), lang, false));
    }

    Err(OverlayError::PathConfinement {
        path: rel.to_string(),
        reason: "source path is outside allowlisted UI source directories".to_string(),
    })
}

fn classify_patch_asset_path(
    rel: &str,
    plugin_roots: &[String],
) -> Result<PatchAssetKind, OverlayError> {
    let segs = validate_clean_rel_path(rel)
        .map_err(|reason| OverlayError::PathConfinement { path: rel.to_string(), reason })?;
    if rel == ASSET_MANIFEST_REL {
        return Ok(PatchAssetKind::Manifest);
    }
    if rel == SHELL_HTML_REL {
        return Ok(PatchAssetKind::ShellHtml);
    }
    if let Some(dist_name) = rel.strip_prefix("clients/web/dist/") {
        if PACKED_UI_DIST_FILES.contains(&dist_name) {
            return if dist_name.ends_with(".css") {
                Ok(PatchAssetKind::Css(AssetScope::CoreUi))
            } else {
                Ok(PatchAssetKind::Js(AssetScope::CoreUi))
            };
        }
        return Err(OverlayError::PathConfinement {
            path: rel.to_string(),
            reason: "not an allowlisted overlay patch asset under clients/web/dist/".to_string(),
        });
    }
    if segs.len() >= 4 && segs[0] == "clients" && segs[1] == "web" && segs[2] == "shell" {
        let tail = &segs[3..];
        if tail.len() == 2 && tail[0] == "dist" && is_shell_module_dist_js_name(tail[1]) {
            return Ok(PatchAssetKind::Js(AssetScope::CoreUi));
        }
        return Err(OverlayError::PathConfinement {
            path: rel.to_string(),
            reason: "clients/web/shell overlay assets must be top-level compiled clients/web/shell/dist/*.js modules"
                .to_string(),
        });
    }
    if segs.len() >= 4 && segs[0] == "clients" && segs[1] == "web" && ALLOWED_UI_SUBDIRS.contains(&segs[2]) {
        let tail = &segs[3..];
        let file_name = tail[tail.len() - 1];
        if is_frontend_test_path(tail) || is_build_config_json(file_name) {
            return Err(OverlayError::PathConfinement {
                path: rel.to_string(),
                reason: "test and build-config files are not servable overlay assets".to_string(),
            });
        }
        if file_name.ends_with(".css") && !tail.contains(&"dist") {
            return Ok(PatchAssetKind::Css(AssetScope::CoreUi));
        }
        let is_compiled_js = is_js_file(file_name)
            && ((tail.len() >= 2 && tail[0] == "dist" && !tail[1..].contains(&"dist"))
                || (tail.len() == 3 && tail[0] != "dist" && tail[1] == "dist"));
        if is_compiled_js {
            return Ok(PatchAssetKind::Js(AssetScope::CoreUi));
        }
        return Err(OverlayError::PathConfinement {
            path: rel.to_string(),
            reason: "core UI patch assets must be .css or compiled dist/ .js/.mjs".to_string(),
        });
    }
    if let Some((plugin_key, sub_rel)) = match_plugin_ui_rel(rel, plugin_roots) {
        let tail: Vec<&str> = sub_rel.split('/').collect();
        let file_name = tail[tail.len() - 1];
        if is_frontend_test_path(&tail) || is_build_config_json(file_name) {
            return Err(OverlayError::PathConfinement {
                path: rel.to_string(),
                reason: "plugin test and build-config files are not servable assets".to_string(),
            });
        }
        if file_name.ends_with(".css")
            && (!tail.contains(&"dist")
                || (tail.len() >= 2 && tail[0] == "dist" && !tail[1..].contains(&"dist")))
        {
            return Ok(PatchAssetKind::Css(AssetScope::Plugin(plugin_key)));
        }
        if is_js_file(file_name)
            && tail.len() >= 2
            && tail[0] == "dist"
            && !tail[1..].contains(&"dist")
        {
            return Ok(PatchAssetKind::Js(AssetScope::Plugin(plugin_key)));
        }
        return Err(OverlayError::PathConfinement {
            path: rel.to_string(),
            reason: "plugin UI patch assets must be .css or ui/dist/ .js/.mjs".to_string(),
        });
    }
    Err(OverlayError::PathConfinement {
        path: rel.to_string(),
        reason: "path is outside allowlisted UI overlay asset directories".to_string(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseRecord {
    rev: String,
    dir_name: String,
    assets_sha256: String,
    manifest_hash: Option<String>,
    file_shas: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchRecord {
    id: String,
    dir_key: String,
    base_rev: String,
    origin_base_rev: String,
    verification_receipt: String,
    change_ref: Option<String>,
    source_lines: usize,
    source_files: Vec<PatchSourceFile>,
    asset_shas: BTreeMap<String, String>,
    manifest_delta: ManifestDelta,
    applied_at_ms: u64,
    expires_at_ms: u64,
    fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OverlayState {
    schema_version: u32,
    generation: u64,
    base: Option<BaseRecord>,
    active_release: Option<String>,
    active_sha256: Option<String>,
    active_manifest_hash: Option<String>,
    lkg_release: Option<String>,
    previous_release: Option<String>,
    patches: Vec<PatchRecord>,
}

impl Default for OverlayState {
    fn default() -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            generation: 0,
            base: None,
            active_release: None,
            active_sha256: None,
            active_manifest_hash: None,
            lkg_release: None,
            previous_release: None,
            patches: Vec::new(),
        }
    }
}

impl OverlayState {
    fn validate(&self) -> Result<(), OverlayError> {
        if self.schema_version != STATE_SCHEMA_VERSION {
            return Err(OverlayError::CorruptState(format!(
                "unsupported state schema_version {} (expected {STATE_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        for (label, opt) in [
            ("active_release", &self.active_release),
            ("lkg_release", &self.lkg_release),
            ("previous_release", &self.previous_release),
        ] {
            if let Some(name) = opt {
                if !is_clean_segment(name) {
                    return Err(OverlayError::CorruptState(format!(
                        "invalid {label} directory name '{name}'"
                    )));
                }
            }
        }
        if let Some(ref sha) = self.active_sha256 {
            if !is_lower_hex(sha, 64) {
                return Err(OverlayError::CorruptState(format!("invalid active_sha256 '{sha}'")));
            }
        }
        if let Some(ref mh) = self.active_manifest_hash {
            if !is_lower_hex(mh, 16) {
                return Err(OverlayError::CorruptState(format!(
                    "invalid active_manifest_hash '{mh}'"
                )));
            }
        }
        match &self.base {
            None => {
                if !self.patches.is_empty() {
                    return Err(OverlayError::CorruptState(
                        "state contains active patches without a base revision".to_string(),
                    ));
                }
                if self.active_release.is_some() || self.active_sha256.is_some() {
                    return Err(OverlayError::CorruptState(
                        "state records an active release without a base revision".to_string(),
                    ));
                }
            }
            Some(base) => {
                validate_revision(&base.rev)
                    .map_err(|e| OverlayError::CorruptState(format!("base rev: {e}")))?;
                if !is_clean_segment(&base.dir_name) {
                    return Err(OverlayError::CorruptState(format!(
                        "invalid base dir_name '{}'",
                        base.dir_name
                    )));
                }
                if !is_lower_hex(&base.assets_sha256, 64) {
                    return Err(OverlayError::CorruptState(
                        "invalid base assets_sha256".to_string(),
                    ));
                }
                if let Some(ref mh) = base.manifest_hash {
                    if !is_lower_hex(mh, 16) {
                        return Err(OverlayError::CorruptState(
                            "invalid base manifest_hash".to_string(),
                        ));
                    }
                }
                for (rel, sha) in &base.file_shas {
                    validate_clean_rel_path(rel).map_err(|e| {
                        OverlayError::CorruptState(format!("invalid base file '{rel}': {e}"))
                    })?;
                    if !is_lower_hex(sha, 64) {
                        return Err(OverlayError::CorruptState(format!(
                            "invalid base file sha for '{rel}'"
                        )));
                    }
                }
                if self.active_release.is_none() || self.active_sha256.is_none() {
                    return Err(OverlayError::CorruptState(
                        "state has a base revision without active_release/active_sha256"
                            .to_string(),
                    ));
                }
            }
        }
        let mut seen_ids = BTreeSet::new();
        let mut seen_keys = BTreeSet::new();
        for p in &self.patches {
            validate_patch_id(&p.id)
                .map_err(|e| OverlayError::CorruptState(format!("patch id: {e}")))?;
            if !seen_ids.insert(p.id.as_str()) {
                return Err(OverlayError::CorruptState(format!(
                    "duplicate active patch id '{}'",
                    p.id
                )));
            }
            if !is_clean_segment(&p.dir_key) || !seen_keys.insert(p.dir_key.as_str()) {
                return Err(OverlayError::CorruptState(format!(
                    "invalid or duplicate patch dir_key '{}'",
                    p.dir_key
                )));
            }
            validate_revision(&p.base_rev)
                .map_err(|e| OverlayError::CorruptState(format!("patch base_rev: {e}")))?;
            validate_revision(&p.origin_base_rev)
                .map_err(|e| OverlayError::CorruptState(format!("patch origin_base_rev: {e}")))?;
            if !is_lower_hex(&p.fingerprint, 64) {
                return Err(OverlayError::CorruptState(format!(
                    "invalid fingerprint for patch '{}'",
                    p.id
                )));
            }
            for (rel, sha) in &p.asset_shas {
                validate_clean_rel_path(rel).map_err(|e| {
                    OverlayError::CorruptState(format!("invalid patch asset '{rel}': {e}"))
                })?;
                if !is_lower_hex(sha, 64) {
                    return Err(OverlayError::CorruptState(format!(
                        "invalid patch asset sha for '{rel}'"
                    )));
                }
            }
            for (key, entry) in &p.manifest_delta.assets {
                validate_clean_rel_path(key).map_err(|e| {
                    OverlayError::CorruptState(format!("invalid manifest key '{key}': {e}"))
                })?;
                validate_manifest_entry(key, entry)
                    .map_err(|e| OverlayError::CorruptState(format!("patch manifest: {e}")))?;
            }
            if let Some(ref tb) = p.manifest_delta.theme_bootstrap {
                if tb.to_ascii_lowercase().contains("</script") {
                    return Err(OverlayError::CorruptState(
                        "patch theme_bootstrap contains forbidden </script sequence".to_string(),
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct YieldedArchiveMeta {
    patch: PatchRecord,
    head_rev: String,
    conflicting_paths: Vec<String>,
    yielded_at_ms: u64,
}

#[derive(Clone, Debug)]
struct ResolvedPaths {
    parent: PathBuf,
    name: String,
    assets_root: PathBuf,
    lkg_path: PathBuf,
    state_dir: PathBuf,
    lock_path: PathBuf,
    state_file: PathBuf,
    state_backup: PathBuf,
    bases_dir: PathBuf,
    patches_dir: PathBuf,
    releases_dir: PathBuf,
    yielded_dir: PathBuf,
}

impl ResolvedPaths {
    fn from_parent(parent: PathBuf, name: String) -> Self {
        let assets_root = parent.join(&name);
        let lkg_path = parent.join(format!(".{name}.lkg"));
        let state_dir = parent.join(format!(".{name}.overlay"));
        let lock_path = state_dir.join(LOCK_FILE_NAME);
        let state_file = state_dir.join(STATE_FILE_NAME);
        let state_backup = state_dir.join(STATE_BACKUP_FILE_NAME);
        let bases_dir = state_dir.join(BASES_DIR);
        let patches_dir = state_dir.join(PATCHES_DIR);
        let releases_dir = state_dir.join(RELEASES_DIR);
        let yielded_dir = state_dir.join(YIELDED_DIR);
        Self {
            parent,
            name,
            assets_root,
            lkg_path,
            state_dir,
            lock_path,
            state_file,
            state_backup,
            bases_dir,
            patches_dir,
            releases_dir,
            yielded_dir,
        }
    }

    fn temp_link_prefix(&self) -> String {
        format!(".{}.next.", self.name)
    }

    fn base_dir(&self, dir_name: &str) -> PathBuf {
        self.bases_dir.join(dir_name)
    }

    fn patch_dir(&self, dir_key: &str) -> PathBuf {
        self.patches_dir.join(dir_key)
    }

    fn patch_files_dir(&self, dir_key: &str) -> PathBuf {
        self.patches_dir.join(dir_key).join("files")
    }

    fn release_dir(&self, dir_name: &str) -> PathBuf {
        self.releases_dir.join(dir_name)
    }
}

struct LoadedState {
    state: OverlayState,
    existed: bool,
    from_backup: bool,
}

struct StagedBase {
    record: BaseRecord,
    manifest: Option<OverlayAssetManifest>,
    created_new_dir: bool,
}

struct ComposedRelease {
    dir_name: String,
    path: PathBuf,
    assets_sha256: String,
    manifest_hash: Option<String>,
}

struct ValidatedPatch {
    id: String,
    dir_key: String,
    base_rev: String,
    verification_receipt: String,
    change_ref: Option<String>,
    source_lines: usize,
    source_files: Vec<PatchSourceFile>,
    has_theme_ts: bool,
    assets: BTreeMap<String, Vec<u8>>,
    asset_shas: BTreeMap<String, String>,
    manifest: Option<OverlayAssetManifest>,
    ttl_ms: u64,
}

struct OverlayLock {
    _flock: Flock<File>,
}

struct SwapRollbackGuard<'a> {
    paths: &'a ResolvedPaths,
    prior_target: Option<PathBuf>,
    cleanup_on_abort: Vec<PathBuf>,
    swapped: bool,
    committed: bool,
    rollback_failed: bool,
}

impl<'a> SwapRollbackGuard<'a> {
    fn new(
        paths: &'a ResolvedPaths,
        prior_target: Option<PathBuf>,
        cleanup_on_abort: Vec<PathBuf>,
    ) -> Self {
        Self {
            paths,
            prior_target,
            cleanup_on_abort,
            swapped: false,
            committed: false,
            rollback_failed: false,
        }
    }

    fn rollback_target(&self) -> RollbackTarget {
        match &self.prior_target {
            Some(path) => RollbackTarget::Release { path: path.clone() },
            None => RollbackTarget::Embedded,
        }
    }

    fn cleanup_staged(&mut self) {
        for path in self.cleanup_on_abort.drain(..) {
            remove_dir_if_exists(&path);
        }
    }

    fn rollback(&mut self) -> Result<(), String> {
        if self.committed || self.rollback_failed {
            return Ok(());
        }
        if self.swapped {
            match restore_link_target(
                self.paths,
                &self.paths.assets_root,
                self.prior_target.as_deref(),
            ) {
                Ok(()) => self.swapped = false,
                Err(e) => {
                    self.rollback_failed = true;
                    return Err(e.to_string());
                }
            }
        }
        self.cleanup_staged();
        Ok(())
    }

    fn disarm(&mut self) {
        self.committed = true;
        self.cleanup_on_abort.clear();
    }
}

impl Drop for SwapRollbackGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.rollback();
        }
    }
}

struct PendingTransition<'a> {
    operation: String,
    paths: &'a ResolvedPaths,
    prior_state: &'a OverlayState,
    next_state: OverlayState,
    candidate: &'a ComposedRelease,
    cleanup_on_abort: Vec<PathBuf>,
}

struct LockedSession {
    paths: ResolvedPaths,
    _lock: OverlayLock,
    state: OverlayState,
    recovery: RecoveryReport,
}

fn sync_dir(dir: &Path) -> Result<(), OverlayError> {
    #[cfg(unix)]
    {
        let file = File::open(dir)
            .map_err(|e| OverlayError::Io(format!("failed opening dir {}: {e}", dir.display())))?;
        file.sync_all()
            .map_err(|e| OverlayError::Io(format!("failed syncing dir {}: {e}", dir.display())))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn ensure_real_dir(path: &Path) -> Result<(), OverlayError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(OverlayError::PathConfinement {
            path: path.display().to_string(),
            reason: "overlay directory must not be a symlink".to_string(),
        }),
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(OverlayError::PathConfinement {
            path: path.display().to_string(),
            reason: "expected a directory, found non-directory entry".to_string(),
        }),
        Err(e) if e.kind() == ErrorKind::NotFound => fs::create_dir_all(path)
            .map_err(|err| OverlayError::Io(format!("failed creating {}: {err}", path.display()))),
        Err(e) => Err(OverlayError::Io(format!("failed statting {}: {e}", path.display()))),
    }
}

fn check_no_symlink_dir(path: &Path) -> Result<bool, OverlayError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(OverlayError::PathConfinement {
            path: path.display().to_string(),
            reason: "symlinked directory is forbidden".to_string(),
        }),
        Ok(meta) => Ok(meta.is_dir()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(OverlayError::Io(format!("failed statting {}: {e}", path.display()))),
    }
}

fn open_nofollow_regular(path: &Path, display_rel: &str) -> Result<File, OverlayError> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(OFlag::O_NOFOLLOW.bits());
    }
    let file = opts.open(path).map_err(|e| {
        if e.raw_os_error() == Some(Errno::ELOOP as i32) {
            OverlayError::PathConfinement {
                path: display_rel.to_string(),
                reason: "symlinked file is forbidden".to_string(),
            }
        } else {
            OverlayError::Io(format!("failed opening {}: {e}", path.display()))
        }
    })?;
    let meta = file
        .metadata()
        .map_err(|e| OverlayError::Io(format!("failed statting {}: {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(OverlayError::PathConfinement {
            path: display_rel.to_string(),
            reason: "entry is not a regular file".to_string(),
        });
    }
    if meta.len() > MAX_ASSET_BYTES {
        return Err(OverlayError::PathConfinement {
            path: display_rel.to_string(),
            reason: format!("file exceeds {MAX_ASSET_BYTES}-byte limit ({} bytes)", meta.len()),
        });
    }
    Ok(file)
}

fn read_bounded_file(path: &Path, display_rel: &str) -> Result<Vec<u8>, OverlayError> {
    let file = open_nofollow_regular(path, display_rel)?;
    let mut buf = Vec::new();
    file.take(MAX_ASSET_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| OverlayError::Io(format!("failed reading {}: {e}", path.display())))?;
    if buf.len() as u64 > MAX_ASSET_BYTES {
        return Err(OverlayError::PathConfinement {
            path: display_rel.to_string(),
            reason: format!("file exceeds {MAX_ASSET_BYTES}-byte limit"),
        });
    }
    Ok(buf)
}

fn resolve_confined_file(canon_root: &Path, rel: &str) -> Result<Option<PathBuf>, OverlayError> {
    let segs = validate_clean_rel_path(rel)
        .map_err(|reason| OverlayError::PathConfinement { path: rel.to_string(), reason })?;
    let mut cur = canon_root.to_path_buf();
    for (idx, seg) in segs.iter().enumerate() {
        cur.push(seg);
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(OverlayError::Io(format!("failed statting {}: {e}", cur.display())))
            }
        };
        if meta.file_type().is_symlink() {
            return Err(OverlayError::PathConfinement {
                path: rel.to_string(),
                reason: format!("symlink encountered at '{}'", cur.display()),
            });
        }
        let is_last = idx + 1 == segs.len();
        if is_last {
            if !meta.file_type().is_file() {
                return Err(OverlayError::PathConfinement {
                    path: rel.to_string(),
                    reason: "target is not a regular file".to_string(),
                });
            }
            if meta.len() > MAX_ASSET_BYTES {
                return Err(OverlayError::PathConfinement {
                    path: rel.to_string(),
                    reason: format!(
                        "file exceeds {MAX_ASSET_BYTES}-byte limit ({} bytes)",
                        meta.len()
                    ),
                });
            }
        } else if !meta.file_type().is_dir() {
            return Err(OverlayError::PathConfinement {
                path: rel.to_string(),
                reason: format!("intermediate component '{seg}' is not a directory"),
            });
        }
    }
    let canon = fs::canonicalize(&cur)
        .map_err(|e| OverlayError::Io(format!("failed canonicalizing {}: {e}", cur.display())))?;
    if !canon.starts_with(canon_root) {
        return Err(OverlayError::PathConfinement {
            path: rel.to_string(),
            reason: format!("resolved path escapes root '{}'", canon_root.display()),
        });
    }
    Ok(Some(canon))
}

fn read_confined_required(canon_root: &Path, rel: &str) -> Result<Vec<u8>, OverlayError> {
    let Some(path) = resolve_confined_file(canon_root, rel)? else {
        return Err(OverlayError::Io(format!(
            "missing required asset '{rel}' under {}",
            canon_root.display()
        )));
    };
    read_bounded_file(&path, rel)
}

fn write_regular_file(path: &Path, bytes: &[u8], sync: bool) -> Result<(), OverlayError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| OverlayError::Io(format!("failed creating {}: {e}", parent.display())))?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o644);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| OverlayError::Io(format!("failed creating {}: {e}", path.display())))?;
    file.write_all(bytes)
        .map_err(|e| OverlayError::Io(format!("failed writing {}: {e}", path.display())))?;
    if sync {
        file.sync_all()
            .map_err(|e| OverlayError::Io(format!("failed syncing {}: {e}", path.display())))?;
    }
    Ok(())
}

fn copy_confined_file(src: &Path, dst: &Path, rel: &str) -> Result<(String, u64), OverlayError> {
    let bytes = read_bounded_file(src, rel)?;
    let sha = sha256_hex(&bytes);
    let len = bytes.len() as u64;
    write_regular_file(dst, &bytes, false)?;
    Ok((sha, len))
}

fn collect_allowlisted_tree(
    canon_root: &Path,
    dir: &Path,
    rel_prefix: &str,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), OverlayError> {
    if !check_no_symlink_dir(dir)? {
        return Ok(());
    }
    let entries = fs::read_dir(dir)
        .map_err(|e| OverlayError::Io(format!("failed reading {}: {e}", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| {
            OverlayError::Io(format!("failed reading entry in {}: {e}", dir.display()))
        })?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return Err(OverlayError::PathConfinement {
                path: entry.path().display().to_string(),
                reason: "non-UTF-8 asset entry name".to_string(),
            });
        };
        if !is_clean_segment(name)
            || matches!(name, "tests" | "__tests__" | "node_modules" | "target")
        {
            continue;
        }
        let path = entry.path();
        let rel = format!("{rel_prefix}/{name}");
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| OverlayError::Io(format!("failed statting {}: {e}", path.display())))?;
        if meta.file_type().is_symlink() {
            return Err(OverlayError::PathConfinement {
                path: rel,
                reason: "symlinked UI asset entry is forbidden".to_string(),
            });
        }
        if meta.file_type().is_dir() {
            collect_allowlisted_tree(canon_root, &path, &rel, out)?;
        } else if meta.file_type().is_file() {
            if is_build_config_json(name)
                || is_frontend_test_path(&[name])
                || !is_base_servable_ext(name)
            {
                continue;
            }
            if meta.len() > MAX_ASSET_BYTES {
                return Err(OverlayError::PathConfinement {
                    path: rel,
                    reason: format!(
                        "file exceeds {MAX_ASSET_BYTES}-byte limit ({} bytes)",
                        meta.len()
                    ),
                });
            }
            let canon = fs::canonicalize(&path).map_err(|e| {
                OverlayError::Io(format!("failed canonicalizing {}: {e}", path.display()))
            })?;
            if !canon.starts_with(canon_root) {
                return Err(OverlayError::PathConfinement {
                    path: rel,
                    reason: format!("resolved path escapes root '{}'", canon_root.display()),
                });
            }
            out.insert(rel, canon);
        }
    }
    Ok(())
}

fn collect_shell_dist_modules(
    canon_root: &Path,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), OverlayError> {
    let shell_dir = canon_root.join("clients/web/shell");
    if !check_no_symlink_dir(&shell_dir)? {
        return Ok(());
    }
    let dist_dir = shell_dir.join("dist");
    if !check_no_symlink_dir(&dist_dir)? {
        return Ok(());
    }
    let entries = fs::read_dir(&dist_dir)
        .map_err(|e| OverlayError::Io(format!("failed reading {}: {e}", dist_dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| {
            OverlayError::Io(format!("failed reading entry in {}: {e}", dist_dir.display()))
        })?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return Err(OverlayError::PathConfinement {
                path: entry.path().display().to_string(),
                reason: "non-UTF-8 asset entry name".to_string(),
            });
        };
        let path = entry.path();
        let rel = format!("clients/web/shell/dist/{name}");
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| OverlayError::Io(format!("failed statting {}: {e}", path.display())))?;
        if meta.file_type().is_symlink() {
            return Err(OverlayError::PathConfinement {
                path: rel,
                reason: "symlinked UI asset entry is forbidden".to_string(),
            });
        }
        if !meta.file_type().is_file()
            || !is_clean_segment(name)
            || !is_shell_module_dist_js_name(name)
        {
            continue;
        }
        if meta.len() > MAX_ASSET_BYTES {
            return Err(OverlayError::PathConfinement {
                path: rel,
                reason: format!(
                    "file exceeds {MAX_ASSET_BYTES}-byte limit ({} bytes)",
                    meta.len()
                ),
            });
        }
        let canon = fs::canonicalize(&path).map_err(|e| {
            OverlayError::Io(format!("failed canonicalizing {}: {e}", path.display()))
        })?;
        if !canon.starts_with(canon_root) {
            return Err(OverlayError::PathConfinement {
                path: rel,
                reason: format!("resolved path escapes root '{}'", canon_root.display()),
            });
        }
        out.insert(rel, canon);
    }
    Ok(())
}

fn collect_base_assets(
    root: &Path,
    plugin_roots: &[String],
) -> Result<BTreeMap<String, PathBuf>, OverlayError> {
    let canon_root = fs::canonicalize(root).map_err(|e| {
        OverlayError::Io(format!("failed canonicalizing asset root {}: {e}", root.display()))
    })?;
    if !canon_root.is_dir() {
        return Err(OverlayError::Io(format!("asset root {} is not a directory", root.display())));
    }
    let mut files = BTreeMap::new();
    for name in ALLOWED_UI_DIST_FILES {
        let rel = format!("clients/web/dist/{name}");
        if let Some(path) = resolve_confined_file(&canon_root, &rel)? {
            files.insert(rel, path);
        }
    }
    if let Some(path) = resolve_confined_file(&canon_root, "clients/web/static/manifest.webmanifest")? {
        files.insert("clients/web/static/manifest.webmanifest".to_string(), path);
    }
    if check_no_symlink_dir(&canon_root.join("clients"))?
        && check_no_symlink_dir(&canon_root.join("clients/web"))?
    {
        for sub in ALLOWED_UI_SUBDIRS {
            let rel = format!("clients/web/{sub}");
            collect_allowlisted_tree(&canon_root, &canon_root.join(&rel), &rel, &mut files)?;
        }
        collect_shell_dist_modules(&canon_root, &mut files)?;
    }
    let agent_dir = canon_root.join(crate::ui_assets::AGENT_PLUGIN_DIR);
    if check_no_symlink_dir(&agent_dir)? {
        for sub in PLUGIN_ASSET_SUBDIRS {
            let rel = format!("{}/{sub}", crate::ui_assets::AGENT_PLUGIN_DIR);
            collect_allowlisted_tree(&canon_root, &agent_dir.join(sub), &rel, &mut files)?;
        }
    }
    for prefix in plugin_roots {
        let mut cur = canon_root.clone();
        let mut exists = true;
        for seg in prefix.split('/') {
            cur.push(seg);
            if !check_no_symlink_dir(&cur)? {
                exists = false;
                break;
            }
        }
        if !exists {
            continue;
        }
        let entries = fs::read_dir(&cur)
            .map_err(|e| OverlayError::Io(format!("failed reading {}: {e}", cur.display())))?;
        for entry in entries {
            let entry = entry.map_err(|e| {
                OverlayError::Io(format!("failed reading entry in {}: {e}", cur.display()))
            })?;
            let name_os = entry.file_name();
            let Some(plugin_name) = name_os.to_str() else {
                continue;
            };
            if !is_safe_plugin_name(plugin_name) {
                continue;
            }
            let plugin_dir = entry.path();
            if !check_no_symlink_dir(&plugin_dir)? {
                continue;
            }
            for sub in PLUGIN_ASSET_SUBDIRS {
                let rel = format!("{prefix}/{plugin_name}/{sub}");
                collect_allowlisted_tree(&canon_root, &plugin_dir.join(sub), &rel, &mut files)?;
            }
        }
    }
    Ok(files)
}

fn digest_tree_entries(entries: &BTreeMap<String, (String, u64)>) -> String {
    let mut hasher = Sha256::new();
    for (rel, (sha, len)) in entries {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(len.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(sha.as_bytes());
        hasher.update(b"\n");
    }
    format!("{:x}", hasher.finalize())
}

fn compute_dir_assets_sha256(dir: &Path, plugin_roots: &[String]) -> Result<String, OverlayError> {
    let files = collect_base_assets(dir, plugin_roots)?;
    if files.is_empty() {
        return Err(OverlayError::Io(format!(
            "no allowlisted UI assets found in {}",
            dir.display()
        )));
    }
    let mut entries = BTreeMap::new();
    for (rel, path) in files {
        let bytes = read_bounded_file(&path, &rel)?;
        entries.insert(rel, (sha256_hex(&bytes), bytes.len() as u64));
    }
    Ok(digest_tree_entries(&entries))
}

fn remove_dir_if_exists(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() && !meta.file_type().is_symlink() => {
            let _ = fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
}

fn stage_base_snapshot(
    paths: &ResolvedPaths,
    rev: &str,
    src_dir: &Path,
    plugin_roots: &[String],
) -> Result<StagedBase, OverlayError> {
    let files = collect_base_assets(src_dir, plugin_roots)?;
    if files.is_empty() {
        return Err(OverlayError::Io(format!(
            "no allowlisted UI assets found under {}",
            src_dir.display()
        )));
    }
    let staging = paths.bases_dir.join(format!("{STAGING_PREFIX}{}", next_unique_suffix()));
    let staged_res = (|| -> Result<_, OverlayError> {
        fs::create_dir_all(&staging)
            .map_err(|e| OverlayError::Io(format!("failed creating {}: {e}", staging.display())))?;
        let mut digest_entries = BTreeMap::new();
        let mut file_shas = BTreeMap::new();
        let mut manifest = None;
        for (rel, src_path) in &files {
            let bytes = read_bounded_file(src_path, rel)?;
            if rel == ASSET_MANIFEST_REL {
                manifest = Some(parse_and_validate_manifest(&bytes)?);
            }
            let sha = sha256_hex(&bytes);
            let len = bytes.len() as u64;
            write_regular_file(&staging.join(rel), &bytes, false)?;
            file_shas.insert(rel.clone(), sha.clone());
            digest_entries.insert(rel.clone(), (sha, len));
        }
        let assets_sha256 = digest_tree_entries(&digest_entries);
        Ok((assets_sha256, file_shas, manifest))
    })();
    let (assets_sha256, file_shas, manifest) = match staged_res {
        Ok(v) => v,
        Err(e) => {
            remove_dir_if_exists(&staging);
            return Err(e);
        }
    };

    let rev_hash = &sha256_hex(rev.as_bytes())[..12];
    let preferred_name = format!("{rev_hash}-{}", &assets_sha256[..16]);
    let preferred_dir = paths.base_dir(&preferred_name);
    let (dir_name, created_new_dir) = if check_no_symlink_dir(&preferred_dir).unwrap_or(false)
        && compute_dir_assets_sha256(&preferred_dir, plugin_roots).ok().as_deref()
            == Some(assets_sha256.as_str())
    {
        remove_dir_if_exists(&staging);
        (preferred_name, false)
    } else {
        let final_name = if fs::symlink_metadata(&preferred_dir).is_err() {
            preferred_name
        } else {
            format!("{preferred_name}-{}", next_unique_suffix())
        };
        let final_dir = paths.base_dir(&final_name);
        if let Err(e) = fs::rename(&staging, &final_dir) {
            remove_dir_if_exists(&staging);
            return Err(OverlayError::Io(format!(
                "failed finalizing staged base {}: {e}",
                final_dir.display()
            )));
        }
        sync_dir(&paths.bases_dir)?;
        (final_name, true)
    };

    let manifest_hash = manifest.as_ref().map(|m| m.asset_manifest_hash.clone());
    Ok(StagedBase {
        record: BaseRecord {
            rev: rev.to_string(),
            dir_name,
            assets_sha256,
            manifest_hash,
            file_shas,
        },
        manifest,
        created_new_dir,
    })
}

fn load_base_manifest(
    paths: &ResolvedPaths,
    base: &BaseRecord,
) -> Result<Option<OverlayAssetManifest>, OverlayError> {
    let Some(expected_sha) = base.file_shas.get(ASSET_MANIFEST_REL) else {
        return Ok(None);
    };
    let base_dir = paths.base_dir(&base.dir_name);
    if !check_no_symlink_dir(&base_dir)? {
        return Err(OverlayError::CorruptState(format!(
            "missing base snapshot directory {}",
            base_dir.display()
        )));
    }
    let bytes = read_confined_required(&base_dir, ASSET_MANIFEST_REL)
        .map_err(|e| OverlayError::CorruptState(format!("base manifest unreadable: {e}")))?;
    let actual_sha = sha256_hex(&bytes);
    if &actual_sha != expected_sha {
        return Err(OverlayError::CorruptState(format!(
            "base manifest sha256 mismatch (expected {expected_sha}, got {actual_sha})"
        )));
    }
    parse_and_validate_manifest(&bytes)
        .map(Some)
        .map_err(|e| OverlayError::CorruptState(format!("base manifest invalid: {e}")))
}

fn stage_patch_files(
    paths: &ResolvedPaths,
    dir_key: &str,
    assets: &BTreeMap<String, Vec<u8>>,
) -> Result<PathBuf, OverlayError> {
    let staging = paths.patches_dir.join(format!("{STAGING_PREFIX}{}", next_unique_suffix()));
    let files_root = staging.join("files");
    let res = (|| -> Result<(), OverlayError> {
        fs::create_dir_all(&files_root).map_err(|e| {
            OverlayError::Io(format!("failed creating {}: {e}", files_root.display()))
        })?;
        for (rel, bytes) in assets {
            write_regular_file(&files_root.join(rel), bytes, true)?;
        }
        Ok(())
    })();
    if let Err(e) = res {
        remove_dir_if_exists(&staging);
        return Err(e);
    }
    let final_dir = paths.patch_dir(dir_key);
    remove_dir_if_exists(&final_dir);
    if let Err(e) = fs::rename(&staging, &final_dir) {
        remove_dir_if_exists(&staging);
        return Err(OverlayError::Io(format!(
            "failed finalizing staged patch {}: {e}",
            final_dir.display()
        )));
    }
    sync_dir(&paths.patches_dir)?;
    Ok(final_dir)
}

fn compose_release(
    paths: &ResolvedPaths,
    generation: u64,
    base: &BaseRecord,
    patches: &[PatchRecord],
) -> Result<ComposedRelease, OverlayError> {
    let base_dir = paths.base_dir(&base.dir_name);
    if !check_no_symlink_dir(&base_dir)? {
        return Err(OverlayError::CorruptState(format!(
            "missing base snapshot directory {}",
            base_dir.display()
        )));
    }
    let base_manifest = load_base_manifest(paths, base)?;

    let mut ordered_patches: Vec<&PatchRecord> = patches.iter().collect();
    ordered_patches.sort_by(|a, b| a.id.cmp(&b.id));

    let mut overridden_files: BTreeSet<&str> = BTreeSet::new();
    let mut deltas: Vec<(&str, &ManifestDelta)> = Vec::new();
    let mut has_manifest_delta = false;
    for p in &ordered_patches {
        for rel in p.asset_shas.keys() {
            overridden_files.insert(rel.as_str());
        }
        if !p.manifest_delta.assets.is_empty() || p.manifest_delta.theme_bootstrap.is_some() {
            has_manifest_delta = true;
            deltas.push((p.id.as_str(), &p.manifest_delta));
        }
    }

    let merged_manifest = if has_manifest_delta {
        let Some(ref bm) = base_manifest else {
            return Err(OverlayError::InvalidManifest(
                "cannot merge manifest delta without base clients/web/dist/asset_manifest.json".to_string(),
            ));
        };
        let merged = merge_asset_manifests(bm, &deltas).map_err(OverlayError::Conflict)?;
        let bytes = serialize_manifest(&merged)?;
        Some((merged.asset_manifest_hash, bytes))
    } else {
        None
    };
    if merged_manifest.is_some() {
        overridden_files.insert(ASSET_MANIFEST_REL);
    }

    let staging = paths.releases_dir.join(format!("{STAGING_PREFIX}{}", next_unique_suffix()));
    let build_res = (|| -> Result<String, OverlayError> {
        fs::create_dir_all(&staging)
            .map_err(|e| OverlayError::Io(format!("failed creating {}: {e}", staging.display())))?;
        let mut digest_entries = BTreeMap::new();

        for (rel, expected_sha) in &base.file_shas {
            if overridden_files.contains(rel.as_str()) {
                continue;
            }
            let Some(src) = resolve_confined_file(&base_dir, rel)? else {
                return Err(OverlayError::CorruptState(format!(
                    "base snapshot missing file '{rel}'"
                )));
            };
            let (sha, len) = copy_confined_file(&src, &staging.join(rel), rel)?;
            if &sha != expected_sha {
                return Err(OverlayError::CorruptState(format!(
                    "base file '{rel}' sha256 mismatch (expected {expected_sha}, got {sha})"
                )));
            }
            digest_entries.insert(rel.clone(), (sha, len));
        }

        for p in &ordered_patches {
            let pfiles = paths.patch_files_dir(&p.dir_key);
            if !check_no_symlink_dir(&pfiles)? {
                return Err(OverlayError::CorruptState(format!(
                    "missing staged files directory for patch '{}'",
                    p.id
                )));
            }
            for (rel, expected_sha) in &p.asset_shas {
                let Some(src) = resolve_confined_file(&pfiles, rel)? else {
                    return Err(OverlayError::CorruptState(format!(
                        "patch '{}' missing staged asset '{rel}'",
                        p.id
                    )));
                };
                let (sha, len) = copy_confined_file(&src, &staging.join(rel), rel)?;
                if &sha != expected_sha {
                    return Err(OverlayError::CorruptState(format!(
                        "patch '{}' asset '{rel}' sha256 mismatch (expected {expected_sha}, got {sha})",
                        p.id
                    )));
                }
                digest_entries.insert(rel.clone(), (sha, len));
            }
        }

        if let Some((_, ref bytes)) = merged_manifest {
            let sha = sha256_hex(bytes);
            let len = bytes.len() as u64;
            write_regular_file(&staging.join(ASSET_MANIFEST_REL), bytes, true)?;
            digest_entries.insert(ASSET_MANIFEST_REL.to_string(), (sha, len));
        }

        Ok(digest_tree_entries(&digest_entries))
    })();

    let assets_sha256 = match build_res {
        Ok(sha) => sha,
        Err(e) => {
            remove_dir_if_exists(&staging);
            return Err(e);
        }
    };

    let base_name = format!("gen-{generation:08}-{}", &assets_sha256[..16]);
    let dir_name = if fs::symlink_metadata(paths.release_dir(&base_name)).is_err() {
        base_name
    } else {
        format!("{base_name}-{}", next_unique_suffix())
    };
    let final_dir = paths.release_dir(&dir_name);
    if let Err(e) = fs::rename(&staging, &final_dir) {
        remove_dir_if_exists(&staging);
        return Err(OverlayError::Io(format!(
            "failed finalizing composed release {}: {e}",
            final_dir.display()
        )));
    }
    sync_dir(&paths.releases_dir)?;

    let manifest_hash =
        merged_manifest.map(|(h, _)| h).or_else(|| base_manifest.map(|m| m.asset_manifest_hash));
    Ok(ComposedRelease { dir_name, path: final_dir, assets_sha256, manifest_hash })
}

fn atomic_replace_symlink(
    paths: &ResolvedPaths,
    link_path: &Path,
    target: &Path,
) -> Result<(), OverlayError> {
    let tmp_link =
        paths.parent.join(format!("{}{}", paths.temp_link_prefix(), next_unique_suffix()));
    let _ = fs::remove_file(&tmp_link);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, &tmp_link).map_err(|e| {
            OverlayError::Io(format!(
                "failed creating symlink {} -> {}: {e}",
                tmp_link.display(),
                target.display()
            ))
        })?;
        if let Err(e) = fs::rename(&tmp_link, link_path) {
            let _ = fs::remove_file(&tmp_link);
            return Err(OverlayError::Io(format!(
                "failed swapping symlink {} -> {}: {e}",
                tmp_link.display(),
                link_path.display()
            )));
        }
        sync_dir(&paths.parent)
    }
    #[cfg(not(unix))]
    {
        let _ = (link_path, target, tmp_link);
        Err(OverlayError::Io("atomic UI overlay symlink swap requires unix".to_string()))
    }
}

fn remove_symlink_if_exists(link_path: &Path, parent: &Path) -> Result<(), OverlayError> {
    match fs::symlink_metadata(link_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::remove_file(link_path).map_err(|e| {
                OverlayError::Io(format!("failed removing symlink {}: {e}", link_path.display()))
            })?;
            sync_dir(parent)
        }
        Ok(_) => Err(OverlayError::PathConfinement {
            path: link_path.display().to_string(),
            reason: "refusing to remove non-symlink entry".to_string(),
        }),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(OverlayError::Io(format!("failed statting {}: {e}", link_path.display()))),
    }
}

fn restore_link_target(
    paths: &ResolvedPaths,
    link_path: &Path,
    target: Option<&Path>,
) -> Result<(), OverlayError> {
    match target {
        Some(dir) => atomic_replace_symlink(paths, link_path, dir),
        None => remove_symlink_if_exists(link_path, &paths.parent),
    }
}

fn ensure_lkg_slot_safe(lkg_path: &Path) -> Result<(), OverlayError> {
    match fs::symlink_metadata(lkg_path) {
        Ok(meta) if meta.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(OverlayError::PathConfinement {
            path: lkg_path.display().to_string(),
            reason: "lkg path exists and is not a symlink".to_string(),
        }),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(OverlayError::Io(format!("failed statting {}: {e}", lkg_path.display()))),
    }
}

fn read_symlink_canon_dir(link_path: &Path) -> Option<PathBuf> {
    let meta = fs::symlink_metadata(link_path).ok()?;
    if !meta.file_type().is_symlink() {
        return None;
    }
    fs::canonicalize(link_path).ok().filter(|p| p.is_dir())
}

fn symlink_matches_expected(link_path: &Path, expected: Option<&Path>) -> bool {
    match expected {
        Some(exp) => read_symlink_canon_dir(link_path).as_deref() == Some(exp),
        None => {
            matches!(fs::symlink_metadata(link_path), Err(e) if e.kind() == ErrorKind::NotFound)
        }
    }
}

fn capture_prior_target(
    paths: &ResolvedPaths,
    prior_state: &OverlayState,
) -> Result<(Option<PathBuf>, Option<String>), OverlayError> {
    if let Some(ref rel_name) = prior_state.active_release {
        return Ok((Some(paths.release_dir(rel_name)), Some(rel_name.clone())));
    }
    let meta = match fs::symlink_metadata(&paths.assets_root) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((None, None)),
        Err(e) => {
            return Err(OverlayError::Io(format!(
                "failed statting {}: {e}",
                paths.assets_root.display()
            )))
        }
    };
    if meta.file_type().is_symlink() {
        let canon = fs::canonicalize(&paths.assets_root).ok().filter(|p| p.is_dir());
        let rel_name = canon
            .as_ref()
            .and_then(|p| p.strip_prefix(&paths.releases_dir).ok())
            .and_then(|r| r.to_str())
            .filter(|s| is_clean_segment(s))
            .map(str::to_string);
        return Ok((canon, rel_name));
    }
    if meta.file_type().is_dir() {
        let legacy_name = format!("legacy-{}", next_unique_suffix());
        let preserved = paths.release_dir(&legacy_name);
        fs::rename(&paths.assets_root, &preserved).map_err(|e| {
            OverlayError::Io(format!(
                "failed preserving legacy assets dir {} -> {}: {e}",
                paths.assets_root.display(),
                preserved.display()
            ))
        })?;
        atomic_replace_symlink(paths, &paths.lkg_path, &preserved)?;
        atomic_replace_symlink(paths, &paths.assets_root, &preserved)?;
        return Ok((Some(preserved), Some(legacy_name)));
    }
    Err(OverlayError::Io(format!(
        "assets root {} exists and is neither a symlink nor a directory",
        paths.assets_root.display()
    )))
}

fn read_state_file(path: &Path) -> Result<Option<OverlayState>, OverlayError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(OverlayError::CorruptState(format!(
                "state file {} must not be a symlink",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(OverlayError::Io(format!("failed statting {}: {e}", path.display()))),
    }
    let bytes = read_bounded_file(path, &path.display().to_string())
        .map_err(|e| OverlayError::CorruptState(format!("failed reading state file: {e}")))?;
    let state: OverlayState = serde_json::from_slice(&bytes).map_err(|e| {
        OverlayError::CorruptState(format!("invalid JSON in {}: {e}", path.display()))
    })?;
    state.validate()?;
    Ok(Some(state))
}

fn load_state_with_fallback(paths: &ResolvedPaths) -> Result<LoadedState, OverlayError> {
    let primary = read_state_file(&paths.state_file);
    match primary {
        Ok(Some(state)) => Ok(LoadedState { state, existed: true, from_backup: false }),
        Ok(None) => match read_state_file(&paths.state_backup) {
            Ok(Some(state)) => Ok(LoadedState { state, existed: true, from_backup: true }),
            Ok(None) => Ok(LoadedState {
                state: OverlayState::default(),
                existed: false,
                from_backup: false,
            }),
            Err(e) => Err(e),
        },
        Err(primary_err) => match read_state_file(&paths.state_backup) {
            Ok(Some(state)) => Ok(LoadedState { state, existed: true, from_backup: true }),
            Ok(None) | Err(_) => Err(primary_err),
        },
    }
}

fn save_state_primary(
    paths: &ResolvedPaths,
    state: &OverlayState,
) -> Result<Vec<u8>, OverlayError> {
    state.validate()?;
    let mut bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| OverlayError::Io(format!("failed encoding overlay state: {e}")))?;
    bytes.push(b'\n');
    write_file_atomic(&paths.state_file, &bytes).map_err(OverlayError::Io)?;
    sync_dir(&paths.state_dir)?;
    Ok(bytes)
}

fn save_state_backup(paths: &ResolvedPaths, bytes: &[u8]) -> Result<(), OverlayError> {
    write_file_atomic(&paths.state_backup, bytes).map_err(OverlayError::Io)?;
    sync_dir(&paths.state_dir)
}

fn save_state(paths: &ResolvedPaths, state: &OverlayState) -> Result<(), OverlayError> {
    let bytes = save_state_primary(paths, state)?;
    save_state_backup(paths, &bytes)
}

fn read_lock_holder(lock_path: &Path) -> String {
    match fs::read_to_string(lock_path) {
        Ok(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                "unknown".to_string()
            } else {
                trimmed.chars().take(128).collect()
            }
        }
        Err(_) => "unknown".to_string(),
    }
}

fn acquire_exclusive_lock(
    lock_path: &Path,
    holder: &str,
    timeout: Duration,
) -> Result<OverlayLock, OverlayError> {
    if let Ok(meta) = fs::symlink_metadata(lock_path) {
        if meta.file_type().is_symlink() {
            return Err(OverlayError::PathConfinement {
                path: lock_path.display().to_string(),
                reason: "lock file must not be a symlink".to_string(),
            });
        }
    }
    let deadline = Instant::now() + timeout;
    loop {
        let mut opts = OpenOptions::new();
        opts.create(true).read(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(OFlag::O_NOFOLLOW.bits());
        }
        let file = opts.open(lock_path).map_err(|e| {
            if e.raw_os_error() == Some(Errno::ELOOP as i32) {
                OverlayError::PathConfinement {
                    path: lock_path.display().to_string(),
                    reason: "lock file must not be a symlink".to_string(),
                }
            } else {
                OverlayError::Io(format!("failed opening lock {}: {e}", lock_path.display()))
            }
        })?;
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(mut flock) => {
                let _ = flock.set_len(0);
                let _ = flock.seek(SeekFrom::Start(0));
                let _ = writeln!(flock, "{holder} pid={}", std::process::id());
                let _ = flock.sync_data();
                return Ok(OverlayLock { _flock: flock });
            }
            Err((_, Errno::EAGAIN | Errno::EACCES)) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(OverlayError::LockBusy {
                        lock_path: lock_path.to_path_buf(),
                        holder: read_lock_holder(lock_path),
                        timeout,
                    });
                }
                std::thread::sleep(LOCK_POLL_INTERVAL.min(deadline - now));
            }
            Err((_, errno)) => {
                return Err(OverlayError::Io(format!(
                    "failed acquiring lock {}: {errno}",
                    lock_path.display()
                )));
            }
        }
    }
}

fn acquire_shared_lock_if_present(
    lock_path: &Path,
    timeout: Duration,
) -> Result<Option<OverlayLock>, OverlayError> {
    let deadline = Instant::now() + timeout;
    loop {
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(OFlag::O_NOFOLLOW.bits());
        }
        let file = match opts.open(lock_path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) if e.raw_os_error() == Some(Errno::ELOOP as i32) => {
                return Err(OverlayError::PathConfinement {
                    path: lock_path.display().to_string(),
                    reason: "lock file must not be a symlink".to_string(),
                });
            }
            Err(e) => {
                return Err(OverlayError::Io(format!(
                    "failed opening lock {}: {e}",
                    lock_path.display()
                )))
            }
        };
        match Flock::lock(file, FlockArg::LockSharedNonblock) {
            Ok(flock) => return Ok(Some(OverlayLock { _flock: flock })),
            Err((_, Errno::EAGAIN | Errno::EACCES)) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(OverlayError::LockBusy {
                        lock_path: lock_path.to_path_buf(),
                        holder: read_lock_holder(lock_path),
                        timeout,
                    });
                }
                std::thread::sleep(LOCK_POLL_INTERVAL.min(deadline - now));
            }
            Err((_, errno)) => {
                return Err(OverlayError::Io(format!(
                    "failed acquiring shared lock {}: {errno}",
                    lock_path.display()
                )));
            }
        }
    }
}

fn prune_dir_keeping(dir: &Path, keep: &BTreeSet<String>) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let should_keep = name_os.to_str().is_some_and(|n| keep.contains(n));
        if !should_keep {
            remove_dir_if_exists(&entry.path());
            removed += 1;
        }
    }
    removed
}

fn prune_unreferenced(paths: &ResolvedPaths, state: &OverlayState) -> usize {
    let mut removed = 0usize;

    let mut keep_bases = BTreeSet::new();
    if let Some(ref base) = state.base {
        keep_bases.insert(base.dir_name.clone());
    }
    removed += prune_dir_keeping(&paths.bases_dir, &keep_bases);

    let keep_patches: BTreeSet<String> = state.patches.iter().map(|p| p.dir_key.clone()).collect();
    removed += prune_dir_keeping(&paths.patches_dir, &keep_patches);

    let mut keep_releases = BTreeSet::new();
    for name in
        [&state.active_release, &state.lkg_release, &state.previous_release].into_iter().flatten()
    {
        keep_releases.insert(name.clone());
    }
    for link in [&paths.assets_root, &paths.lkg_path] {
        if let Some(canon) = read_symlink_canon_dir(link) {
            if let Ok(rel) = canon.strip_prefix(&paths.releases_dir) {
                if let Some(name) = rel.to_str().filter(|s| is_clean_segment(s)) {
                    keep_releases.insert(name.to_string());
                }
            }
        }
    }
    removed += prune_dir_keeping(&paths.releases_dir, &keep_releases);

    if let Ok(entries) = fs::read_dir(&paths.yielded_dir) {
        let mut archives = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            match name.to_str() {
                Some(n) if n.starts_with(STAGING_PREFIX) => {
                    remove_dir_if_exists(&entry.path());
                    removed += 1;
                }
                Some(n) => archives.push(n.to_string()),
                None => {}
            }
        }
        if archives.len() > MAX_YIELDED_ARCHIVES {
            archives.sort();
            let drop_count = archives.len() - MAX_YIELDED_ARCHIVES;
            for old in &archives[..drop_count] {
                remove_dir_if_exists(&paths.yielded_dir.join(old));
                removed += 1;
            }
        }
    }

    if let Ok(entries) = fs::read_dir(&paths.state_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_str().is_some_and(|n| {
                n.starts_with(".state.json.tmp.") || n.starts_with(".state.json.bak.tmp.")
            }) {
                remove_dir_if_exists(&entry.path());
                removed += 1;
            }
        }
    }

    let tmp_prefix = paths.temp_link_prefix();
    if let Ok(entries) = fs::read_dir(&paths.parent) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_str().is_some_and(|n| n.starts_with(&tmp_prefix)) {
                let p = entry.path();
                if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
                    let _ = fs::remove_file(&p);
                    removed += 1;
                }
            }
        }
    }

    removed
}

fn has_staging_debris(paths: &ResolvedPaths) -> bool {
    for dir in [&paths.bases_dir, &paths.patches_dir, &paths.releases_dir, &paths.yielded_dir] {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_name().to_str().is_some_and(|n| n.starts_with(STAGING_PREFIX)) {
                    return true;
                }
            }
        }
    }
    let tmp_prefix = paths.temp_link_prefix();
    if let Ok(entries) = fs::read_dir(&paths.parent) {
        for entry in entries.flatten() {
            if entry.file_name().to_str().is_some_and(|n| n.starts_with(&tmp_prefix)) {
                return true;
            }
        }
    }
    false
}

fn symlink_points_into_releases(paths: &ResolvedPaths, link: &Path) -> bool {
    let Ok(raw) = fs::read_link(link) else {
        return false;
    };
    let resolved = if raw.is_absolute() { raw } else { paths.parent.join(raw) };
    resolved.starts_with(&paths.releases_dir)
}

fn recover_locked(
    paths: &ResolvedPaths,
    plugin_roots: &[String],
) -> Result<(OverlayState, RecoveryReport), OverlayError> {
    ensure_lkg_slot_safe(&paths.lkg_path)?;
    let loaded = load_state_with_fallback(paths)?;
    let mut state = loaded.state;
    let mut report =
        RecoveryReport { restored_state_from_backup: loaded.from_backup, ..Default::default() };
    let mut state_dirty = loaded.from_backup;

    if !loaded.existed {
        // If the very first transition crashed after swapping `assets_root` into our `releases/`
        // directory (before committing `state.json`), roll back to `.lkg` (if present) or remove
        // the uncommitted symlink. Never touch an unrelated pre-existing `assets_root`.
        if symlink_points_into_releases(paths, &paths.assets_root) {
            let lkg_target = read_symlink_canon_dir(&paths.lkg_path);
            let current = read_symlink_canon_dir(&paths.assets_root);
            if current != lkg_target {
                restore_link_target(paths, &paths.assets_root, lkg_target.as_deref())?;
                report.restored_assets_link = true;
            }
        }
        report.pruned_entries = prune_unreferenced(paths, &state);
        return Ok((state, report));
    }

    if let Some(ref base) = state.base.clone() {
        let active_ok = match (&state.active_release, &state.active_sha256) {
            (Some(name), Some(expected_sha)) => {
                let dir = paths.release_dir(name);
                check_no_symlink_dir(&dir).unwrap_or(false)
                    && compute_dir_assets_sha256(&dir, plugin_roots).ok().as_deref()
                        == Some(expected_sha.as_str())
            }
            _ => false,
        };
        if !active_ok {
            let next_gen = state.generation.saturating_add(1);
            let recomposed = compose_release(paths, next_gen, base, &state.patches)?;
            state.generation = next_gen;
            state.active_release = Some(recomposed.dir_name.clone());
            state.active_sha256 = Some(recomposed.assets_sha256);
            state.active_manifest_hash = recomposed.manifest_hash;
            state.lkg_release = Some(recomposed.dir_name);
            report.recomposed_active_release = true;
            state_dirty = true;
        }
    }

    if state.lkg_release != state.active_release {
        state.lkg_release = state.active_release.clone();
        state_dirty = true;
    }
    if !state_dirty && fs::read(&paths.state_backup).ok() != fs::read(&paths.state_file).ok() {
        state_dirty = true;
    }
    if state_dirty {
        save_state(paths, &state)?;
    }

    let expected_active = state.active_release.as_deref().map(|n| paths.release_dir(n));
    if !symlink_matches_expected(&paths.assets_root, expected_active.as_deref()) {
        restore_link_target(paths, &paths.assets_root, expected_active.as_deref())?;
        report.restored_assets_link = true;
    }

    let expected_lkg = state.lkg_release.as_deref().map(|n| paths.release_dir(n));
    if !symlink_matches_expected(&paths.lkg_path, expected_lkg.as_deref()) {
        restore_link_target(paths, &paths.lkg_path, expected_lkg.as_deref())?;
        report.restored_lkg_link = true;
    }

    report.pruned_entries = prune_unreferenced(paths, &state);
    Ok((state, report))
}

fn build_status(
    paths: &ResolvedPaths,
    state: &OverlayState,
    now_ms: u64,
    needs_recovery: bool,
) -> OverlayStatus {
    let mut patches: Vec<OverlayPatchSummary> = state
        .patches
        .iter()
        .map(|p| OverlayPatchSummary {
            id: p.id.clone(),
            base_rev: p.base_rev.clone(),
            origin_base_rev: p.origin_base_rev.clone(),
            verification_receipt: p.verification_receipt.clone(),
            change_ref: p.change_ref.clone(),
            source_lines: p.source_lines,
            source_files: p.source_files.iter().map(|s| s.path.clone()).collect(),
            asset_files: p.asset_shas.keys().cloned().collect(),
            manifest_keys: p.manifest_delta.assets.keys().cloned().collect(),
            applied_at_ms: p.applied_at_ms,
            expires_at_ms: p.expires_at_ms,
            expired: p.expires_at_ms <= now_ms,
            fingerprint: p.fingerprint.clone(),
        })
        .collect();
    patches.sort_by(|a, b| a.id.cmp(&b.id));
    OverlayStatus {
        assets_root: paths.assets_root.clone(),
        lkg_path: paths.lkg_path.clone(),
        state_dir: paths.state_dir.clone(),
        generation: state.generation,
        base_rev: state.base.as_ref().map(|b| b.rev.clone()),
        base_sha256: state.base.as_ref().map(|b| b.assets_sha256.clone()),
        active_release: state.active_release.as_deref().map(|n| paths.release_dir(n)),
        active_sha256: state.active_sha256.clone(),
        active_manifest_hash: state.active_manifest_hash.clone(),
        lkg_release: state.lkg_release.as_deref().map(|n| paths.release_dir(n)),
        previous_release: state.previous_release.as_deref().map(|n| paths.release_dir(n)),
        patches,
        needs_recovery,
    }
}

fn swap_probe_and_commit<F, B>(
    mut tx: PendingTransition<'_>,
    health_probe: F,
    before_commit: B,
) -> Result<OverlayState, OverlayError>
where
    F: FnOnce(&Path) -> Result<(), String>,
    B: FnOnce() -> Result<(), OverlayError>,
{
    let cleanup = std::mem::take(&mut tx.cleanup_on_abort);
    let mut guard = SwapRollbackGuard::new(tx.paths, None, cleanup);
    ensure_lkg_slot_safe(&tx.paths.lkg_path)?;
    let (prior_target, prior_rel_name) = capture_prior_target(tx.paths, tx.prior_state)?;
    if let Some(ref prior) = prior_target {
        if !symlink_matches_expected(&tx.paths.lkg_path, Some(prior)) {
            atomic_replace_symlink(tx.paths, &tx.paths.lkg_path, prior)?;
        }
    }
    guard.prior_target = prior_target;

    atomic_replace_symlink(tx.paths, &tx.paths.assets_root, &tx.candidate.path)?;
    guard.swapped = true;

    if let Err(reason) = health_probe(&tx.paths.assets_root) {
        let rolled_back_to = guard.rollback_target();
        let rollback_error = guard.rollback().err();
        return Err(OverlayError::HealthProbeFailed {
            operation: tx.operation,
            reason,
            rolled_back_to,
            rollback_error,
        });
    }

    before_commit()?;

    tx.next_state.active_release = Some(tx.candidate.dir_name.clone());
    tx.next_state.active_sha256 = Some(tx.candidate.assets_sha256.clone());
    tx.next_state.active_manifest_hash = tx.candidate.manifest_hash.clone();
    tx.next_state.lkg_release = Some(tx.candidate.dir_name.clone());
    tx.next_state.previous_release = prior_rel_name;

    // Commit point: once `state.json` is atomically replaced and synced, never roll back or
    // delete the candidate release; any later interruption is converged by `recover_locked`.
    let state_bytes = save_state_primary(tx.paths, &tx.next_state)?;
    guard.disarm();
    save_state_backup(tx.paths, &state_bytes)?;
    atomic_replace_symlink(tx.paths, &tx.paths.lkg_path, &tx.candidate.path)?;
    prune_unreferenced(tx.paths, &tx.next_state);
    Ok(tx.next_state)
}

fn validate_and_read_patch(
    patch: OverlayPatch,
    config: &UiOverlayConfig,
) -> Result<ValidatedPatch, OverlayError> {
    validate_patch_id(&patch.id)?;
    validate_revision(&patch.base_rev)?;
    if !patch.verified {
        return Err(OverlayError::UnverifiedPatch {
            patch_id: patch.id,
            reason: "verified flag is false".to_string(),
        });
    }
    let receipt = patch.verification_receipt.trim();
    if receipt.is_empty() || receipt.len() > 512 || receipt.chars().any(char::is_control) {
        return Err(OverlayError::UnverifiedPatch {
            patch_id: patch.id,
            reason: "verification_receipt must be a non-empty single-line string (<= 512 bytes)"
                .to_string(),
        });
    }
    let ttl = patch.ttl.unwrap_or(config.default_ttl);
    if ttl.as_millis() == 0 || ttl > config.max_ttl {
        return Err(OverlayError::InvalidTtl { requested: ttl, max: config.max_ttl });
    }
    let ttl_ms = u64::try_from(ttl.as_millis())
        .map_err(|_| OverlayError::InvalidTtl { requested: ttl, max: config.max_ttl })?;

    if patch.source_files.is_empty() {
        return Err(OverlayError::IneligiblePatch {
            patch_id: patch.id,
            reason: "patch must declare at least one .css or .ts source file".to_string(),
        });
    }
    let mut source_set = BTreeSet::new();
    let mut css_scopes = BTreeSet::new();
    let mut ts_scopes = BTreeSet::new();
    let mut has_theme_ts = false;
    let mut source_lines = 0usize;
    let mut source_files = patch.source_files;
    source_files.sort();
    for sf in &source_files {
        let (scope, lang, is_theme_ts) =
            classify_source_file(&patch.id, &sf.path, &config.plugin_roots)?;
        if !source_set.insert(sf.path.clone()) {
            return Err(OverlayError::IneligiblePatch {
                patch_id: patch.id,
                reason: format!("duplicate source file '{}'", sf.path),
            });
        }
        let file_lines =
            sf.added.checked_add(sf.deleted).ok_or_else(|| OverlayError::PatchTooLarge {
                patch_id: patch.id.clone(),
                source_lines: usize::MAX,
                max_lines: config.max_source_lines,
            })?;
        if file_lines == 0 {
            return Err(OverlayError::IneligiblePatch {
                patch_id: patch.id,
                reason: format!("source file '{}' reports 0 changed lines", sf.path),
            });
        }
        source_lines =
            source_lines.checked_add(file_lines).ok_or_else(|| OverlayError::PatchTooLarge {
                patch_id: patch.id.clone(),
                source_lines: usize::MAX,
                max_lines: config.max_source_lines,
            })?;
        match lang {
            SourceLang::Css => {
                css_scopes.insert(scope);
            }
            SourceLang::Ts => {
                ts_scopes.insert(scope);
            }
        }
        has_theme_ts |= is_theme_ts;
    }
    if source_lines > config.max_source_lines {
        return Err(OverlayError::PatchTooLarge {
            patch_id: patch.id,
            source_lines,
            max_lines: config.max_source_lines,
        });
    }

    let mut asset_path_set = BTreeSet::new();
    let mut include_manifest = false;
    let mut include_shell_html = false;
    let mut has_primary_asset = false;
    let mut has_core_ui_primary_asset = false;
    let mut non_manifest_paths = Vec::new();
    for rel in &patch.asset_paths {
        let kind = classify_patch_asset_path(rel, &config.plugin_roots)?;
        if !asset_path_set.insert(rel.clone()) {
            return Err(OverlayError::IneligiblePatch {
                patch_id: patch.id,
                reason: format!("duplicate asset path '{rel}'"),
            });
        }
        match kind {
            PatchAssetKind::Manifest => include_manifest = true,
            PatchAssetKind::ShellHtml => {
                if !css_scopes.contains(&AssetScope::CoreUi)
                    && !ts_scopes.contains(&AssetScope::CoreUi)
                {
                    return Err(OverlayError::IneligiblePatch {
                        patch_id: patch.id,
                        reason: format!(
                            "generated shell asset '{rel}' has no matching core UI .css/.ts source"
                        ),
                    });
                }
                include_shell_html = true;
                non_manifest_paths.push(rel.clone());
            }
            PatchAssetKind::Css(scope) => {
                if !css_scopes.contains(&scope) {
                    return Err(OverlayError::IneligiblePatch {
                        patch_id: patch.id,
                        reason: format!("CSS asset '{rel}' has no matching .css source in scope"),
                    });
                }
                let in_dist = rel.split('/').any(|s| s == "dist");
                if !in_dist && !source_set.contains(rel) {
                    return Err(OverlayError::IneligiblePatch {
                        patch_id: patch.id,
                        reason: format!(
                            "non-dist CSS asset '{rel}' must be declared in source_files"
                        ),
                    });
                }
                has_primary_asset = true;
                has_core_ui_primary_asset |= scope == AssetScope::CoreUi;
                non_manifest_paths.push(rel.clone());
            }
            PatchAssetKind::Js(scope) => {
                if !ts_scopes.contains(&scope) {
                    return Err(OverlayError::IneligiblePatch {
                        patch_id: patch.id,
                        reason: format!(
                            "compiled JS asset '{rel}' has no matching .ts source in scope"
                        ),
                    });
                }
                has_primary_asset = true;
                has_core_ui_primary_asset |= scope == AssetScope::CoreUi;
                non_manifest_paths.push(rel.clone());
            }
        }
    }
    if !has_primary_asset {
        return Err(OverlayError::IneligiblePatch {
            patch_id: patch.id,
            reason: "patch must include at least one servable .css or compiled .js/.mjs asset"
                .to_string(),
        });
    }
    if include_shell_html && !has_core_ui_primary_asset {
        return Err(OverlayError::IneligiblePatch {
            patch_id: patch.id,
            reason: format!(
                "generated shell asset '{SHELL_HTML_REL}' requires at least one core UI .css or compiled .js/.mjs asset"
            ),
        });
    }

    for rel in &patch.changed_paths {
        validate_clean_rel_path(rel)
            .map_err(|reason| OverlayError::PathConfinement { path: rel.clone(), reason })?;
        if !source_set.contains(rel) && !asset_path_set.contains(rel) {
            return Err(OverlayError::IneligiblePatch {
                patch_id: patch.id,
                reason: format!(
                    "changed path '{rel}' is not a declared pure .css/.ts source or overlay asset"
                ),
            });
        }
    }

    let canon_assets_dir = fs::canonicalize(&patch.assets_dir).map_err(|e| {
        OverlayError::Io(format!(
            "failed canonicalizing patch assets_dir {}: {e}",
            patch.assets_dir.display()
        ))
    })?;
    if !canon_assets_dir.is_dir() {
        return Err(OverlayError::Io(format!(
            "patch assets_dir {} is not a directory",
            patch.assets_dir.display()
        )));
    }

    let mut assets = BTreeMap::new();
    let mut asset_shas = BTreeMap::new();
    for rel in non_manifest_paths {
        let bytes = read_confined_required(&canon_assets_dir, &rel)?;
        asset_shas.insert(rel.clone(), sha256_hex(&bytes));
        assets.insert(rel, bytes);
    }
    let manifest = if include_manifest {
        let bytes = read_confined_required(&canon_assets_dir, ASSET_MANIFEST_REL)?;
        Some(parse_and_validate_manifest(&bytes)?)
    } else {
        None
    };

    let dir_key = patch_dir_key(&patch.id);
    Ok(ValidatedPatch {
        id: patch.id,
        dir_key,
        base_rev: patch.base_rev,
        verification_receipt: receipt.to_string(),
        change_ref: patch.change_ref,
        source_lines,
        source_files,
        has_theme_ts,
        assets,
        asset_shas,
        manifest,
        ttl_ms,
    })
}

fn compute_manifest_delta(
    patch: &ValidatedPatch,
    base_file_shas: &BTreeMap<String, String>,
    base_manifest: Option<&OverlayAssetManifest>,
) -> Result<ManifestDelta, OverlayError> {
    let mut logical_to_disk: BTreeMap<String, &str> = BTreeMap::new();
    for rel in patch.assets.keys() {
        if let Some(logical) = map_disk_ui_path_to_logical(rel) {
            if let Some(prev) = logical_to_disk.insert(logical.clone(), rel.as_str()) {
                return Err(OverlayError::IneligiblePatch {
                    patch_id: patch.id.clone(),
                    reason: format!(
                        "assets '{prev}' and '{rel}' both map to logical manifest key '{logical}'"
                    ),
                });
            }
        }
    }

    let Some(base_m) = base_manifest else {
        if patch.manifest.is_some() {
            return Err(OverlayError::InvalidManifest(
                "patch supplies clients/web/dist/asset_manifest.json, but base has no manifest".to_string(),
            ));
        }
        return Ok(ManifestDelta::default());
    };

    let mut delta = ManifestDelta::default();
    if let Some(ref pm) = patch.manifest {
        for key in base_m.assets.keys() {
            if !pm.assets.contains_key(key) {
                return Err(OverlayError::IneligiblePatch {
                    patch_id: patch.id.clone(),
                    reason: format!("overlay patch may not delete manifest asset '{key}'"),
                });
            }
        }
        if pm.generated_docs != base_m.generated_docs {
            return Err(OverlayError::IneligiblePatch {
                patch_id: patch.id.clone(),
                reason: "overlay patch may not alter manifest generated_docs".to_string(),
            });
        }
        if pm.theme_bootstrap != base_m.theme_bootstrap {
            if !patch.has_theme_ts {
                return Err(OverlayError::IneligiblePatch {
                    patch_id: patch.id.clone(),
                    reason: "manifest theme_bootstrap changed without a clients/web/theme .ts source file"
                        .to_string(),
                });
            }
            delta.theme_bootstrap = Some(pm.theme_bootstrap.clone());
        }
        for (key, entry) in &pm.assets {
            if base_m.assets.get(key) == Some(entry) {
                continue;
            }
            let Some(&disk_rel) = logical_to_disk.get(key) else {
                return Err(OverlayError::InvalidManifest(format!(
                    "manifest key '{key}' changed without a matching staged asset in patch '{}'",
                    patch.id
                )));
            };
            let actual_bytes = &patch.assets[disk_rel];
            let actual_sha = &patch.asset_shas[disk_rel];
            if &entry.sha256 != actual_sha || entry.bytes != actual_bytes.len() as u64 {
                return Err(OverlayError::InvalidManifest(format!(
                    "manifest entry '{key}' does not match staged asset '{disk_rel}' bytes/sha256"
                )));
            }
            delta.assets.insert(key.clone(), entry.clone());
        }
        for (logical, &disk_rel) in &logical_to_disk {
            let actual_bytes = &patch.assets[disk_rel];
            let actual_sha = &patch.asset_shas[disk_rel];
            match pm.assets.get(logical) {
                Some(entry)
                    if &entry.sha256 == actual_sha && entry.bytes == actual_bytes.len() as u64 => {}
                Some(_) => {
                    return Err(OverlayError::InvalidManifest(format!(
                        "staged asset '{disk_rel}' does not match patch manifest entry '{logical}'"
                    )));
                }
                None if base_m.assets.contains_key(logical) => {
                    return Err(OverlayError::InvalidManifest(format!(
                        "patch manifest omitted staged asset '{logical}'"
                    )));
                }
                None => {}
            }
        }
    } else {
        for (logical, &disk_rel) in &logical_to_disk {
            let bytes = &patch.assets[disk_rel];
            let sha = &patch.asset_shas[disk_rel];
            if let Some(base_entry) = base_m.assets.get(logical) {
                if &base_entry.sha256 == sha && base_entry.bytes == bytes.len() as u64 {
                    continue;
                }
                let entry = build_manifest_entry(bytes, &base_entry.mime)?;
                delta.assets.insert(logical.clone(), entry);
            } else if !base_file_shas.contains_key(disk_rel) {
                if let Some(mime) = strict_patch_mime(disk_rel) {
                    let entry = build_manifest_entry(bytes, mime)?;
                    delta.assets.insert(logical.clone(), entry);
                }
            }
        }
    }

    Ok(delta)
}

fn compute_patch_fingerprint(
    id: &str,
    source_files: &[PatchSourceFile],
    asset_shas: &BTreeMap<String, String>,
    delta: &ManifestDelta,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"id\0");
    hasher.update(id.as_bytes());
    hasher.update(b"\n");
    for sf in source_files {
        hasher.update(format!("src\0{}\0{}\0{}\n", sf.path, sf.added, sf.deleted).as_bytes());
    }
    for (rel, sha) in asset_shas {
        hasher.update(format!("asset\0{rel}\0{sha}\n").as_bytes());
    }
    for (key, entry) in &delta.assets {
        hasher.update(
            format!(
                "manifest\0{key}\0{}\0{}\0{}\0{}\n",
                entry.sha256, entry.bytes, entry.gzip_bytes, entry.mime
            )
            .as_bytes(),
        );
    }
    if let Some(ref tb) = delta.theme_bootstrap {
        hasher.update(b"tb\0");
        hasher.update(tb.as_bytes());
        hasher.update(b"\n");
    }
    format!("{:x}", hasher.finalize())
}

fn detect_conflicts(
    incoming: &ValidatedPatch,
    delta: &ManifestDelta,
    active: &[PatchRecord],
) -> Option<OverlayConflict> {
    let incoming_sources: BTreeSet<&str> =
        incoming.source_files.iter().map(|s| s.path.as_str()).collect();
    let incoming_logical: BTreeSet<String> =
        incoming.asset_shas.keys().filter_map(|r| map_disk_ui_path_to_logical(r)).collect();

    let mut items = BTreeSet::new();
    for existing in active {
        if existing.id == incoming.id {
            items.insert(OverlayConflictItem {
                kind: ConflictKind::PatchId,
                path: incoming.id.clone(),
                existing_patch_id: existing.id.clone(),
            });
        }
        for sf in &existing.source_files {
            if incoming_sources.contains(sf.path.as_str()) {
                items.insert(OverlayConflictItem {
                    kind: ConflictKind::SourceFile,
                    path: sf.path.clone(),
                    existing_patch_id: existing.id.clone(),
                });
            }
        }
        for rel in existing.asset_shas.keys() {
            if incoming.asset_shas.contains_key(rel) {
                items.insert(OverlayConflictItem {
                    kind: ConflictKind::AssetFile,
                    path: rel.clone(),
                    existing_patch_id: existing.id.clone(),
                });
            } else if let Some(logical) = map_disk_ui_path_to_logical(rel) {
                if incoming_logical.contains(&logical) {
                    items.insert(OverlayConflictItem {
                        kind: ConflictKind::ManifestKey,
                        path: logical,
                        existing_patch_id: existing.id.clone(),
                    });
                }
            }
        }
        for key in existing.manifest_delta.assets.keys() {
            if delta.assets.contains_key(key) {
                items.insert(OverlayConflictItem {
                    kind: ConflictKind::ManifestKey,
                    path: key.clone(),
                    existing_patch_id: existing.id.clone(),
                });
            }
        }
        if existing.manifest_delta.theme_bootstrap.is_some() && delta.theme_bootstrap.is_some() {
            items.insert(OverlayConflictItem {
                kind: ConflictKind::ThemeBootstrap,
                path: THEME_BOOTSTRAP_LABEL.to_string(),
                existing_patch_id: existing.id.clone(),
            });
        }
    }
    if items.is_empty() {
        None
    } else {
        Some(OverlayConflict {
            incoming_patch_id: incoming.id.clone(),
            items: items.into_iter().collect(),
        })
    }
}

fn manifest_entry_content_eq(a: &OverlayManifestEntry, b: &OverlayManifestEntry) -> bool {
    a.sha256 == b.sha256 && a.sha16 == b.sha16 && a.bytes == b.bytes && a.mime == b.mime
}

enum ReconcileDecision {
    Peel,
    Retain,
    Yield(Vec<String>),
}

fn classify_patch_for_reconcile(
    patch: &PatchRecord,
    old_base: &BaseRecord,
    old_manifest: Option<&OverlayAssetManifest>,
    new_base: &BaseRecord,
    new_manifest: Option<&OverlayAssetManifest>,
) -> ReconcileDecision {
    if old_manifest.is_none()
        && new_manifest.is_some()
        && patch.asset_shas.keys().any(|r| map_disk_ui_path_to_logical(r).is_some())
    {
        return ReconcileDecision::Yield(vec![ASSET_MANIFEST_REL.to_string()]);
    }

    let mut diverged = BTreeSet::new();
    let mut absorbed_changed = BTreeSet::new();
    let mut still_pending = BTreeSet::new();

    for (rel, patch_sha) in &patch.asset_shas {
        let old_sha = old_base.file_shas.get(rel);
        let new_sha = new_base.file_shas.get(rel);
        if new_sha == Some(patch_sha) {
            if old_sha != Some(patch_sha) {
                absorbed_changed.insert(rel.clone());
            }
        } else if new_sha == old_sha {
            still_pending.insert(rel.clone());
        } else {
            diverged.insert(rel.clone());
        }
    }

    for (key, patch_entry) in &patch.manifest_delta.assets {
        let label = format!("{ASSET_MANIFEST_REL}#{key}");
        let old_entry = old_manifest.and_then(|m| m.assets.get(key));
        let new_entry = new_manifest.and_then(|m| m.assets.get(key));
        if new_manifest.is_none() {
            diverged.insert(label);
        } else if new_entry.is_some_and(|ne| manifest_entry_content_eq(ne, patch_entry)) {
            if !old_entry.is_some_and(|oe| manifest_entry_content_eq(oe, patch_entry)) {
                absorbed_changed.insert(label);
            }
        } else if match (new_entry, old_entry) {
            (Some(ne), Some(oe)) => manifest_entry_content_eq(ne, oe),
            (None, None) => true,
            _ => false,
        } {
            still_pending.insert(label);
        } else {
            diverged.insert(label);
        }
    }

    if let Some(ref patch_tb) = patch.manifest_delta.theme_bootstrap {
        let old_tb = old_manifest.map(|m| m.theme_bootstrap.as_str());
        let new_tb = new_manifest.map(|m| m.theme_bootstrap.as_str());
        if new_manifest.is_none() {
            diverged.insert(THEME_BOOTSTRAP_LABEL.to_string());
        } else if new_tb == Some(patch_tb.as_str()) {
            if old_tb != Some(patch_tb.as_str()) {
                absorbed_changed.insert(THEME_BOOTSTRAP_LABEL.to_string());
            }
        } else if new_tb == old_tb {
            still_pending.insert(THEME_BOOTSTRAP_LABEL.to_string());
        } else {
            diverged.insert(THEME_BOOTSTRAP_LABEL.to_string());
        }
    }

    if !diverged.is_empty() {
        ReconcileDecision::Yield(diverged.into_iter().collect())
    } else if still_pending.is_empty() {
        ReconcileDecision::Peel
    } else if absorbed_changed.is_empty() {
        ReconcileDecision::Retain
    } else {
        ReconcileDecision::Yield(absorbed_changed.into_iter().collect())
    }
}

fn archive_yielded_patch(
    paths: &ResolvedPaths,
    archive_dir: &Path,
    patch: &PatchRecord,
    head_rev: &str,
    conflicting_paths: &[String],
    yielded_at_ms: u64,
) -> Result<(), OverlayError> {
    let staging = paths.yielded_dir.join(format!("{STAGING_PREFIX}{}", next_unique_suffix()));
    let src_files = paths.patch_files_dir(&patch.dir_key);
    let res = (|| -> Result<(), OverlayError> {
        let dst_files = staging.join("files");
        fs::create_dir_all(&dst_files).map_err(|e| {
            OverlayError::Io(format!("failed creating {}: {e}", dst_files.display()))
        })?;
        for rel in patch.asset_shas.keys() {
            let bytes = read_confined_required(&src_files, rel)?;
            write_regular_file(&dst_files.join(rel), &bytes, true)?;
        }
        let meta = YieldedArchiveMeta {
            patch: patch.clone(),
            head_rev: head_rev.to_string(),
            conflicting_paths: conflicting_paths.to_vec(),
            yielded_at_ms,
        };
        let mut meta_bytes = serde_json::to_vec_pretty(&meta).map_err(|e| {
            OverlayError::Io(format!("failed encoding yielded archive metadata: {e}"))
        })?;
        meta_bytes.push(b'\n');
        write_regular_file(&staging.join("meta.json"), &meta_bytes, true)?;
        Ok(())
    })();
    if let Err(e) = res {
        remove_dir_if_exists(&staging);
        return Err(e);
    }
    remove_dir_if_exists(archive_dir);
    if let Err(e) = fs::rename(&staging, archive_dir) {
        remove_dir_if_exists(&staging);
        return Err(OverlayError::Io(format!(
            "failed finalizing yielded archive {}: {e}",
            archive_dir.display()
        )));
    }
    sync_dir(&paths.yielded_dir)
}

/// Base-revision-pinned, file-lock-serialized, crash-safe optimistic live UI overlay stack.
#[derive(Clone, Debug)]
pub struct UiOverlayStack {
    parent: PathBuf,
    name: String,
    assets_root: PathBuf,
    lkg_path: PathBuf,
    state_dir: PathBuf,
    config: UiOverlayConfig,
}

impl UiOverlayStack {
    /// Creates a stack managing `assets_root` with [`UiOverlayConfig::default`].
    pub fn new(assets_root: impl Into<PathBuf>) -> Result<Self, OverlayError> {
        Self::with_config(assets_root, UiOverlayConfig::default())
    }

    /// Creates a stack managing `assets_root` with explicit validated `config`.
    pub fn with_config(
        assets_root: impl Into<PathBuf>,
        config: UiOverlayConfig,
    ) -> Result<Self, OverlayError> {
        config.validate()?;
        let raw = assets_root.into();
        let parent = raw
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| {
                OverlayError::InvalidConfig(format!(
                    "assets_root '{}' must include a parent directory",
                    raw.display()
                ))
            })?
            .to_path_buf();
        let name = raw
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| is_clean_segment(n))
            .ok_or_else(|| {
                OverlayError::InvalidConfig(format!(
                    "assets_root '{}' must end in a clean non-hidden UTF-8 name",
                    raw.display()
                ))
            })?
            .to_string();
        let resolved = ResolvedPaths::from_parent(parent.clone(), name.clone());
        Ok(Self {
            parent,
            name,
            assets_root: resolved.assets_root,
            lkg_path: resolved.lkg_path,
            state_dir: resolved.state_dir,
            config,
        })
    }

    pub fn assets_root(&self) -> &Path {
        &self.assets_root
    }

    pub fn lkg_path(&self) -> &Path {
        &self.lkg_path
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn lock_path(&self) -> PathBuf {
        self.state_dir.join(LOCK_FILE_NAME)
    }

    pub fn config(&self) -> &UiOverlayConfig {
        &self.config
    }

    fn prepare_paths_for_write(&self) -> Result<ResolvedPaths, OverlayError> {
        fs::create_dir_all(&self.parent).map_err(|e| {
            OverlayError::Io(format!("failed creating {}: {e}", self.parent.display()))
        })?;
        let canon_parent = fs::canonicalize(&self.parent).map_err(|e| {
            OverlayError::Io(format!("failed canonicalizing {}: {e}", self.parent.display()))
        })?;
        let paths = ResolvedPaths::from_parent(canon_parent, self.name.clone());
        for dir in [
            &paths.state_dir,
            &paths.bases_dir,
            &paths.patches_dir,
            &paths.releases_dir,
            &paths.yielded_dir,
        ] {
            ensure_real_dir(dir)?;
        }
        Ok(paths)
    }

    fn resolve_paths_for_read(&self) -> Result<ResolvedPaths, OverlayError> {
        let parent = fs::canonicalize(&self.parent).unwrap_or_else(|_| self.parent.clone());
        let paths = ResolvedPaths::from_parent(parent, self.name.clone());
        if let Ok(meta) = fs::symlink_metadata(&paths.state_dir) {
            if meta.file_type().is_symlink() {
                return Err(OverlayError::PathConfinement {
                    path: paths.state_dir.display().to_string(),
                    reason: "overlay state directory must not be a symlink".to_string(),
                });
            }
        }
        Ok(paths)
    }

    fn lock_and_recover(&self, holder: &str) -> Result<LockedSession, OverlayError> {
        let paths = self.prepare_paths_for_write()?;
        let lock = acquire_exclusive_lock(&paths.lock_path, holder, self.config.lock_timeout)?;
        let (state, recovery) = recover_locked(&paths, &self.config.plugin_roots)?;
        Ok(LockedSession { paths, _lock: lock, state, recovery })
    }

    /// Repairs any uncommitted swap, missing/corrupt active release, stale symlink, backup-only
    /// state, or leftover staging debris under the exclusive file lock.
    pub fn recover(&self) -> Result<RecoveryReport, OverlayError> {
        Ok(self.lock_and_recover("recover")?.recovery)
    }

    /// Installs or replaces the pinned base UI asset snapshot when no overlay patches are active.
    ///
    /// Re-applying the exact same `(base_rev, assets_sha256)` is an idempotent no-op (even while
    /// patches are active). Replacing the base while patches are active fails closed with
    /// [`OverlayError::ActivePatchesPresent`]; use [`Self::reconcile`] instead.
    pub fn set_base<F>(
        &self,
        base_rev: &str,
        base_dir: &Path,
        health_probe: F,
    ) -> Result<OverlayStatus, OverlayError>
    where
        F: FnOnce(&Path) -> Result<(), String>,
    {
        validate_revision(base_rev)?;
        let now_ms = system_time_to_ms(SystemTime::now())?;
        let session = self.lock_and_recover("set_base")?;
        let (paths, state) = (&session.paths, &session.state);
        let staged = stage_base_snapshot(paths, base_rev, base_dir, &self.config.plugin_roots)?;

        if let Some(ref cur_base) = state.base {
            if cur_base.rev == base_rev && cur_base.assets_sha256 == staged.record.assets_sha256 {
                if staged.created_new_dir && staged.record.dir_name != cur_base.dir_name {
                    remove_dir_if_exists(&paths.base_dir(&staged.record.dir_name));
                }
                return Ok(build_status(paths, state, now_ms, false));
            }
            if !state.patches.is_empty() {
                if staged.created_new_dir {
                    remove_dir_if_exists(&paths.base_dir(&staged.record.dir_name));
                }
                return Err(OverlayError::ActivePatchesPresent {
                    count: state.patches.len(),
                    base_rev: cur_base.rev.clone(),
                });
            }
        }

        let next_gen = state.generation.saturating_add(1);
        let candidate = match compose_release(paths, next_gen, &staged.record, &[]) {
            Ok(c) => c,
            Err(e) => {
                if staged.created_new_dir {
                    remove_dir_if_exists(&paths.base_dir(&staged.record.dir_name));
                }
                return Err(e);
            }
        };

        let mut cleanup_on_abort = vec![candidate.path.clone()];
        if staged.created_new_dir {
            cleanup_on_abort.push(paths.base_dir(&staged.record.dir_name));
        }
        let next_state = OverlayState {
            generation: next_gen,
            base: Some(staged.record),
            patches: Vec::new(),
            ..state.clone()
        };
        let new_state = swap_probe_and_commit(
            PendingTransition {
                operation: format!("set_base({base_rev})"),
                paths,
                prior_state: state,
                next_state,
                candidate: &candidate,
                cleanup_on_abort,
            },
            health_probe,
            || Ok(()),
        )?;
        Ok(build_status(paths, &new_state, now_ms, false))
    }

    /// Applies a verified small pure `.css`/`.ts` overlay patch using `SystemTime::now()`.
    pub fn apply<F>(
        &self,
        patch: OverlayPatch,
        health_probe: F,
    ) -> Result<ApplyOutcome, OverlayError>
    where
        F: FnOnce(&Path) -> Result<(), String>,
    {
        self.apply_at(patch, SystemTime::now(), health_probe)
    }

    /// Applies a verified small pure `.css`/`.ts` overlay patch at an explicit timestamp `now`.
    pub fn apply_at<F>(
        &self,
        patch: OverlayPatch,
        now: SystemTime,
        health_probe: F,
    ) -> Result<ApplyOutcome, OverlayError>
    where
        F: FnOnce(&Path) -> Result<(), String>,
    {
        let now_ms = system_time_to_ms(now)?;
        let validated = validate_and_read_patch(patch, &self.config)?;
        let holder = format!("apply:{}", validated.id);
        let session = self.lock_and_recover(&holder)?;
        let (paths, state) = (&session.paths, &session.state);
        let Some(ref base) = state.base else {
            return Err(OverlayError::NoBase);
        };
        if validated.base_rev != base.rev {
            return Err(OverlayError::BaseRevisionMismatch {
                expected: base.rev.clone(),
                actual: validated.base_rev,
            });
        }

        let base_manifest = load_base_manifest(paths, base)?;
        let delta = compute_manifest_delta(&validated, &base.file_shas, base_manifest.as_ref())?;
        let fingerprint = compute_patch_fingerprint(
            &validated.id,
            &validated.source_files,
            &validated.asset_shas,
            &delta,
        );

        if let Some(existing) = state.patches.iter().find(|p| p.id == validated.id) {
            if existing.fingerprint == fingerprint {
                return Ok(ApplyOutcome {
                    patch_id: validated.id,
                    applied: false,
                    already_active: true,
                    status: build_status(paths, state, now_ms, false),
                });
            }
        }
        if let Some(conflict) = detect_conflicts(&validated, &delta, &state.patches) {
            return Err(OverlayError::Conflict(conflict));
        }
        if state.patches.len() >= self.config.max_active_patches {
            return Err(OverlayError::CapacityExceeded {
                active: state.patches.len(),
                max: self.config.max_active_patches,
            });
        }

        let expires_at_ms = now_ms.saturating_add(validated.ttl_ms);
        let patch_id = validated.id.clone();
        let staged_patch_dir = stage_patch_files(paths, &validated.dir_key, &validated.assets)?;
        let record = PatchRecord {
            id: validated.id,
            dir_key: validated.dir_key,
            base_rev: base.rev.clone(),
            origin_base_rev: base.rev.clone(),
            verification_receipt: validated.verification_receipt,
            change_ref: validated.change_ref,
            source_lines: validated.source_lines,
            source_files: validated.source_files,
            asset_shas: validated.asset_shas,
            manifest_delta: delta,
            applied_at_ms: now_ms,
            expires_at_ms,
            fingerprint,
        };

        let mut next_patches = state.patches.clone();
        next_patches.push(record);
        next_patches.sort_by(|a, b| a.id.cmp(&b.id));

        let next_gen = state.generation.saturating_add(1);
        let candidate = match compose_release(paths, next_gen, base, &next_patches) {
            Ok(c) => c,
            Err(e) => {
                remove_dir_if_exists(&staged_patch_dir);
                return Err(e);
            }
        };

        let next_state =
            OverlayState { generation: next_gen, patches: next_patches, ..state.clone() };
        let new_state = swap_probe_and_commit(
            PendingTransition {
                operation: format!("apply({patch_id})"),
                paths,
                prior_state: state,
                next_state,
                candidate: &candidate,
                cleanup_on_abort: vec![candidate.path.clone(), staged_patch_dir],
            },
            health_probe,
            || Ok(()),
        )?;
        Ok(ApplyOutcome {
            patch_id,
            applied: true,
            already_active: false,
            status: build_status(paths, &new_state, now_ms, false),
        })
    }

    /// Reconciles active overlay patches against a new committed base revision using
    /// `SystemTime::now()`.
    pub fn reconcile<F>(
        &self,
        head_rev: &str,
        head_dir: &Path,
        health_probe: F,
    ) -> Result<ReconcileReport, OverlayError>
    where
        F: FnOnce(&Path) -> Result<(), String>,
    {
        self.reconcile_at(head_rev, head_dir, SystemTime::now(), health_probe)
    }

    /// Advances the pinned base to `head_rev` (`head_dir`), peeling off patches already absorbed
    /// by `head_rev`, retaining disjoint patches, and yielding conflicting (or partially absorbed)
    /// patches cleanly to `head_rev` while archiving their files under `yielded/`.
    pub fn reconcile_at<F>(
        &self,
        head_rev: &str,
        head_dir: &Path,
        now: SystemTime,
        health_probe: F,
    ) -> Result<ReconcileReport, OverlayError>
    where
        F: FnOnce(&Path) -> Result<(), String>,
    {
        validate_revision(head_rev)?;
        let now_ms = system_time_to_ms(now)?;
        let session = self.lock_and_recover("reconcile")?;
        let (paths, state) = (&session.paths, &session.state);
        let staged = stage_base_snapshot(paths, head_rev, head_dir, &self.config.plugin_roots)?;

        let mut peeled = Vec::new();
        let mut retained_records = Vec::new();
        let mut yielded_plans: Vec<(PatchRecord, Vec<String>, PathBuf)> = Vec::new();
        let previous_base_rev = state.base.as_ref().map(|b| b.rev.clone());
        let next_gen = state.generation.saturating_add(1);

        if let Some(ref old_base) = state.base {
            if old_base.rev == head_rev && old_base.assets_sha256 == staged.record.assets_sha256 {
                if staged.created_new_dir && staged.record.dir_name != old_base.dir_name {
                    remove_dir_if_exists(&paths.base_dir(&staged.record.dir_name));
                }
                let retained = state.patches.iter().map(|p| p.id.clone()).collect();
                return Ok(ReconcileReport {
                    previous_base_rev,
                    head_rev: head_rev.to_string(),
                    changed: false,
                    peeled,
                    retained,
                    yielded: Vec::new(),
                    status: build_status(paths, state, now_ms, false),
                });
            }
            let old_manifest = match load_base_manifest(paths, old_base) {
                Ok(m) => m,
                Err(e) => {
                    if staged.created_new_dir {
                        remove_dir_if_exists(&paths.base_dir(&staged.record.dir_name));
                    }
                    return Err(e);
                }
            };
            for patch in &state.patches {
                match classify_patch_for_reconcile(
                    patch,
                    old_base,
                    old_manifest.as_ref(),
                    &staged.record,
                    staged.manifest.as_ref(),
                ) {
                    ReconcileDecision::Peel => peeled.push(patch.id.clone()),
                    ReconcileDecision::Retain => {
                        let mut updated = patch.clone();
                        updated.base_rev = head_rev.to_string();
                        retained_records.push(updated);
                    }
                    ReconcileDecision::Yield(conflicts) => {
                        let archive_dir =
                            paths.yielded_dir.join(format!("{next_gen:08}-{}", patch.dir_key));
                        yielded_plans.push((patch.clone(), conflicts, archive_dir));
                    }
                }
            }
        }

        retained_records.sort_by(|a, b| a.id.cmp(&b.id));
        let candidate = match compose_release(paths, next_gen, &staged.record, &retained_records) {
            Ok(c) => c,
            Err(e) => {
                if staged.created_new_dir {
                    remove_dir_if_exists(&paths.base_dir(&staged.record.dir_name));
                }
                return Err(e);
            }
        };

        let mut cleanup_on_abort = vec![candidate.path.clone()];
        if staged.created_new_dir {
            cleanup_on_abort.push(paths.base_dir(&staged.record.dir_name));
        }
        for (_, _, archive_dir) in &yielded_plans {
            cleanup_on_abort.push(archive_dir.clone());
        }

        let retained: Vec<String> = retained_records.iter().map(|p| p.id.clone()).collect();
        let next_state = OverlayState {
            generation: next_gen,
            base: Some(staged.record),
            patches: retained_records,
            ..state.clone()
        };

        let new_state = swap_probe_and_commit(
            PendingTransition {
                operation: format!("reconcile({head_rev})"),
                paths,
                prior_state: state,
                next_state,
                candidate: &candidate,
                cleanup_on_abort,
            },
            health_probe,
            || {
                for (patch, conflicts, archive_dir) in &yielded_plans {
                    archive_yielded_patch(paths, archive_dir, patch, head_rev, conflicts, now_ms)?;
                }
                Ok(())
            },
        )?;

        let yielded = yielded_plans
            .into_iter()
            .map(|(patch, conflicting_paths, archive_dir)| YieldedPatch {
                patch_id: patch.id,
                origin_base_rev: patch.origin_base_rev,
                head_rev: head_rev.to_string(),
                conflicting_paths,
                archive_dir,
            })
            .collect();
        Ok(ReconcileReport {
            previous_base_rev,
            head_rev: head_rev.to_string(),
            changed: true,
            peeled,
            retained,
            yielded,
            status: build_status(paths, &new_state, now_ms, false),
        })
    }

    /// Surgically removes a single active patch (for example on async review or submit failure)
    /// while preserving all sibling overlay patches. Idempotent when `patch_id` is absent.
    pub fn revert<F>(&self, patch_id: &str, health_probe: F) -> Result<RevertOutcome, OverlayError>
    where
        F: FnOnce(&Path) -> Result<(), String>,
    {
        validate_patch_id(patch_id)?;
        let now_ms = system_time_to_ms(SystemTime::now())?;
        let holder = format!("revert:{patch_id}");
        let session = self.lock_and_recover(&holder)?;
        let (paths, state) = (&session.paths, &session.state);
        if !state.patches.iter().any(|p| p.id == patch_id) {
            return Ok(RevertOutcome {
                patch_id: patch_id.to_string(),
                reverted: false,
                status: build_status(paths, state, now_ms, false),
            });
        }
        let base = state.base.as_ref().ok_or(OverlayError::NoBase)?;
        let remaining: Vec<PatchRecord> =
            state.patches.iter().filter(|p| p.id != patch_id).cloned().collect();
        let next_gen = state.generation.saturating_add(1);
        let candidate = compose_release(paths, next_gen, base, &remaining)?;
        let next_state = OverlayState { generation: next_gen, patches: remaining, ..state.clone() };

        let new_state = swap_probe_and_commit(
            PendingTransition {
                operation: format!("revert({patch_id})"),
                paths,
                prior_state: state,
                next_state,
                candidate: &candidate,
                cleanup_on_abort: vec![candidate.path.clone()],
            },
            health_probe,
            || Ok(()),
        )?;
        Ok(RevertOutcome {
            patch_id: patch_id.to_string(),
            reverted: true,
            status: build_status(paths, &new_state, now_ms, false),
        })
    }

    /// Removes all active overlay patches whose `expires_at_ms <= now`, preserving unexpired
    /// sibling patches. Idempotent when no patch is expired.
    pub fn expire_stale<F>(
        &self,
        now: SystemTime,
        health_probe: F,
    ) -> Result<ExpireReport, OverlayError>
    where
        F: FnOnce(&Path) -> Result<(), String>,
    {
        let now_ms = system_time_to_ms(now)?;
        let session = self.lock_and_recover("expire_stale")?;
        let (paths, state) = (&session.paths, &session.state);
        let mut expired_patch_ids = Vec::new();
        let mut remaining = Vec::new();
        for patch in &state.patches {
            if patch.expires_at_ms <= now_ms {
                expired_patch_ids.push(patch.id.clone());
            } else {
                remaining.push(patch.clone());
            }
        }
        if expired_patch_ids.is_empty() {
            return Ok(ExpireReport {
                expired_patch_ids,
                status: build_status(paths, state, now_ms, false),
            });
        }
        let base = state.base.as_ref().ok_or(OverlayError::NoBase)?;
        let next_gen = state.generation.saturating_add(1);
        let candidate = compose_release(paths, next_gen, base, &remaining)?;
        let next_state = OverlayState { generation: next_gen, patches: remaining, ..state.clone() };

        let new_state = swap_probe_and_commit(
            PendingTransition {
                operation: "expire_stale".to_string(),
                paths,
                prior_state: state,
                next_state,
                candidate: &candidate,
                cleanup_on_abort: vec![candidate.path.clone()],
            },
            health_probe,
            || Ok(()),
        )?;
        Ok(ExpireReport {
            expired_patch_ids,
            status: build_status(paths, &new_state, now_ms, false),
        })
    }

    /// Returns a read-only snapshot of the overlay stack using `SystemTime::now()`.
    pub fn status(&self) -> Result<OverlayStatus, OverlayError> {
        self.status_at(SystemTime::now())
    }

    /// Returns a read-only snapshot of the overlay stack at `now` without mutating disk.
    pub fn status_at(&self, now: SystemTime) -> Result<OverlayStatus, OverlayError> {
        let now_ms = system_time_to_ms(now)?;
        let paths = self.resolve_paths_for_read()?;
        if !paths.state_dir.exists() {
            return Ok(build_status(&paths, &OverlayState::default(), now_ms, false));
        }
        let _lock = acquire_shared_lock_if_present(&paths.lock_path, self.config.lock_timeout)?;
        let loaded = load_state_with_fallback(&paths)?;
        let mut needs_recovery = loaded.from_backup || has_staging_debris(&paths);
        if loaded.existed {
            let expected_active =
                loaded.state.active_release.as_deref().map(|n| paths.release_dir(n));
            let expected_lkg = loaded.state.lkg_release.as_deref().map(|n| paths.release_dir(n));
            if !symlink_matches_expected(&paths.assets_root, expected_active.as_deref())
                || !symlink_matches_expected(&paths.lkg_path, expected_lkg.as_deref())
            {
                needs_recovery = true;
            }
        } else if symlink_points_into_releases(&paths, &paths.assets_root) {
            let lkg_target = read_symlink_canon_dir(&paths.lkg_path);
            let current = read_symlink_canon_dir(&paths.assets_root);
            if current != lkg_target {
                needs_recovery = true;
            }
        }
        Ok(build_status(&paths, &loaded.state, now_ms, needs_recovery))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use tempfile::TempDir;

    const T0_SECS: u64 = 1_780_000_000;
    const BASE_BOOTSTRAP: &str = "(()=>{/*imp:theme:v1*/})();";

    fn t0() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(T0_SECS)
    }

    fn ok_probe(_: &Path) -> Result<(), String> {
        Ok(())
    }

    fn write_file(root: &Path, rel: &str, content: &[u8]) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn read_text(root: &Path, rel: &str) -> String {
        fs::read_to_string(root.join(rel)).unwrap()
    }

    fn build_manifest_from_files(
        files: &[(&str, &[u8])],
        theme_bootstrap: &str,
        with_docs: bool,
    ) -> OverlayAssetManifest {
        let mut assets = BTreeMap::new();
        for (rel, bytes) in files {
            if let Some(logical) = map_disk_ui_path_to_logical(rel) {
                let mime = strict_patch_mime(rel).unwrap();
                assets.insert(logical, build_manifest_entry(bytes, mime).unwrap());
            }
        }
        let generated_docs = with_docs.then(|| {
            let mut docs = BTreeMap::new();
            docs.insert(
                "llms.txt".to_string(),
                build_manifest_entry(b"# docs\n", "text/plain; charset=utf-8").unwrap(),
            );
            docs
        });
        let hash = compute_asset_manifest_hash(&assets);
        OverlayAssetManifest {
            asset_manifest_hash: hash.clone(),
            assets,
            generated_docs,
            schema_version: 1,
            theme_bootstrap: theme_bootstrap.to_string(),
            ui_version: hash,
        }
    }

    fn write_repo_tree(root: &Path, overrides: &[(&str, &[u8])]) -> OverlayAssetManifest {
        write_repo_tree_with_bootstrap(root, overrides, BASE_BOOTSTRAP)
    }

    fn write_repo_tree_with_bootstrap(
        root: &Path,
        overrides: &[(&str, &[u8])],
        theme_bootstrap: &str,
    ) -> OverlayAssetManifest {
        let mut map: BTreeMap<&str, &[u8]> = BTreeMap::from([
            ("clients/web/dist/boot.css", b"body{margin:0}\n".as_slice()),
            ("clients/web/dist/boot.js", b"export const boot=1;\n".as_slice()),
            ("clients/web/dist/theme.css", b":root{--bg:#111}\n".as_slice()),
            ("clients/web/components/button.css", b".btn{padding:4px}\n".as_slice()),
            ("clients/web/components/badge.css", b".badge{padding:2px}\n".as_slice()),
            ("clients/web/components/card.css", b".card{border:1px}\n".as_slice()),
            ("clients/web/components/dist/button.js", b"export const btn=1;\n".as_slice()),
            ("clients/web/components/dist/badge.js", b"export const badge=1;\n".as_slice()),
            ("clients/web/core/transports/dist/store.js", b"export const store=1;\n".as_slice()),
            ("clients/web/theme/dist/theme.js", b"export const theme=1;\n".as_slice()),
            ("packages/swarm/ui/feed.css", b".feed{gap:4px}\n".as_slice()),
            ("packages/swarm/ui/dist/feed.css", b".feed{gap:4px}\n".as_slice()),
            ("packages/swarm/ui/dist/feed.js", b"export const feed=1;\n".as_slice()),
        ]);
        for (rel, bytes) in overrides {
            map.insert(rel, bytes);
        }
        let pairs: Vec<(&str, &[u8])> = map.iter().map(|(k, v)| (*k, *v)).collect();
        for (rel, bytes) in &pairs {
            write_file(root, rel, bytes);
        }
        write_file(root, "clients/web/dist/llms.txt", b"# docs\n");
        let manifest = build_manifest_from_files(&pairs, theme_bootstrap, true);
        write_file(root, ASSET_MANIFEST_REL, &serialize_manifest(&manifest).unwrap());
        manifest
    }

    fn css_patch(
        id: &str,
        base_rev: &str,
        assets_dir: &Path,
        rel: &str,
        lines: usize,
    ) -> OverlayPatch {
        OverlayPatch {
            id: id.to_string(),
            base_rev: base_rev.to_string(),
            verified: true,
            verification_receipt: format!("ui-fast:{id}:ok"),
            source_files: vec![PatchSourceFile::new(rel, lines, 0)],
            changed_paths: vec![rel.to_string(), ASSET_MANIFEST_REL.to_string()],
            assets_dir: assets_dir.to_path_buf(),
            asset_paths: vec![rel.to_string(), ASSET_MANIFEST_REL.to_string()],
            ttl: None,
            change_ref: Some(format!("draft:{id}")),
        }
    }

    fn read_manifest(root: &Path) -> OverlayAssetManifest {
        let bytes = fs::read(root.join(ASSET_MANIFEST_REL)).unwrap();
        parse_and_validate_manifest(&bytes).unwrap()
    }

    #[test]
    fn ui_overlay_set_base_apply_status_and_opaque_revisions() {
        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        let base_manifest = write_repo_tree(&base_dir, &[]);
        // Non-allowlisted files in a repo root must never be staged into the overlay.
        write_file(&base_dir, "clients/web/dist/embedded_assets.in", b"&[]");
        write_file(&base_dir, "clients/web/components/tsconfig.json", b"{}");
        write_file(&base_dir, "clients/web/components/button.test.js", b"test()");
        write_file(&base_dir, "core/src/lib.rs", b"fn main() {}");

        let assets_root = tmp.path().join("state/ui-assets");
        let stack = UiOverlayStack::new(&assets_root).unwrap();

        // Read-only status on uninitialized stack creates nothing on disk.
        let empty = stack.status_at(t0()).unwrap();
        assert_eq!(empty.base_rev, None);
        assert_eq!(empty.generation, 0);
        assert!(!empty.needs_recovery);
        assert!(!stack.state_dir().exists());

        // Apply before set_base fails closed.
        let patch_dir = tmp.path().join("patch-btn");
        write_repo_tree(&patch_dir, &[("clients/web/components/button.css", b".btn{padding:8px}\n")]);
        let err = stack
            .apply_at(
                css_patch("task-1", "9f86d081884c7d65", &patch_dir, "clients/web/components/button.css", 2),
                t0(),
                ok_probe,
            )
            .unwrap_err();
        assert_eq!(err, OverlayError::NoBase);

        // Opaque revisions: git SHA, jj change ID, numeric revision, and slash/colon-bearing IDs.
        let revs = [
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b",
            "jj:zuptwymw",
            "1050282414",
            "rev/2026.12/r100",
        ];
        for rev in revs {
            let st = stack.set_base(rev, &base_dir, ok_probe).unwrap();
            assert_eq!(st.base_rev.as_deref(), Some(rev));
            assert_eq!(
                st.active_manifest_hash.as_deref(),
                Some(base_manifest.asset_manifest_hash.as_str())
            );
            assert!(fs::symlink_metadata(&assets_root).unwrap().file_type().is_symlink());
            assert_eq!(
                fs::canonicalize(&assets_root).unwrap(),
                fs::canonicalize(stack.lkg_path()).unwrap()
            );
        }
        assert!(!assets_root.join("clients/web/dist/embedded_assets.in").exists());
        assert!(!assets_root.join("clients/web/components/tsconfig.json").exists());
        assert!(!assets_root.join("clients/web/components/button.test.js").exists());
        assert!(!assets_root.join("core/src/lib.rs").exists());

        // Idempotent set_base does not bump generation or invoke health_probe.
        let before = stack.status_at(t0()).unwrap();
        let after = stack
            .set_base("rev/2026.12/r100", &base_dir, |_| Err("must not probe".to_string()))
            .unwrap();
        assert_eq!(before.generation, after.generation);

        // Mismatched base_rev fails closed.
        let mismatch = stack
            .apply_at(
                css_patch("task-1", "stale-rev", &patch_dir, "clients/web/components/button.css", 2),
                t0(),
                ok_probe,
            )
            .unwrap_err();
        assert_eq!(
            mismatch,
            OverlayError::BaseRevisionMismatch {
                expected: "rev/2026.12/r100".to_string(),
                actual: "stale-rev".to_string(),
            }
        );

        // Apply patch with matching opaque revision and verify idempotent replay.
        let p = css_patch("task-1", "rev/2026.12/r100", &patch_dir, "clients/web/components/button.css", 2);
        let outcome = stack.apply_at(p.clone(), t0(), ok_probe).unwrap();
        assert!(outcome.applied);
        assert!(!outcome.already_active);
        assert_eq!(read_text(&assets_root, "clients/web/components/button.css"), ".btn{padding:8px}\n");
        assert_eq!(outcome.status.patches.len(), 1);
        assert_eq!(outcome.status.patches[0].id, "task-1");
        assert_eq!(outcome.status.patches[0].source_lines, 2);
        assert!(!outcome.status.patches[0].expired);

        let replay = stack.apply_at(p, t0(), |_| Err("replay must not probe".to_string())).unwrap();
        assert!(!replay.applied);
        assert!(replay.already_active);
        assert_eq!(replay.status.generation, outcome.status.generation);

        // Same set_base stays idempotent while patches are active; different base requires reconcile.
        let same = stack
            .set_base("rev/2026.12/r100", &base_dir, |_| Err("must not probe".to_string()))
            .unwrap();
        assert_eq!(same.generation, outcome.status.generation);
        let err = stack.set_base("rev/2026.12/r101", &base_dir, ok_probe).unwrap_err();
        assert_eq!(
            err,
            OverlayError::ActivePatchesPresent {
                count: 1,
                base_rev: "rev/2026.12/r100".to_string(),
            }
        );

        // Invalid revisions rejected.
        for bad in ["", "has space", "bad\nrev", "bad\0rev"] {
            assert!(matches!(
                stack.set_base(bad, &base_dir, ok_probe),
                Err(OverlayError::InvalidRevision(_))
            ));
        }
    }

    #[test]
    fn ui_overlay_disjoint_composition_and_deterministic_manifest_merge() {
        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        let base_m = write_repo_tree(&base_dir, &[]);

        // Patch A: core CSS change (with full rebuilt manifest against base).
        let dir_a = tmp.path().join("a");
        write_repo_tree(&dir_a, &[("clients/web/components/button.css", b".btn{padding:12px}\n")]);
        let patch_a = css_patch("patch-a", "sha-base", &dir_a, "clients/web/components/button.css", 3);

        // Patch B: core TS change + nested sibling dist JS (with manifest against base).
        let dir_b = tmp.path().join("b");
        write_repo_tree(
            &dir_b,
            &[("clients/web/core/transports/dist/store.js", b"export const store=2;\n")],
        );
        let patch_b = OverlayPatch {
            id: "patch-b".to_string(),
            base_rev: "sha-base".to_string(),
            verified: true,
            verification_receipt: "rcpt-b".to_string(),
            source_files: vec![PatchSourceFile::new("clients/web/core/transports/store.ts", 10, 4)],
            changed_paths: vec![
                "clients/web/core/transports/store.ts".to_string(),
                "clients/web/core/transports/dist/store.js".to_string(),
                ASSET_MANIFEST_REL.to_string(),
            ],
            assets_dir: dir_b.clone(),
            asset_paths: vec![
                "clients/web/core/transports/dist/store.js".to_string(),
                ASSET_MANIFEST_REL.to_string(),
            ],
            ttl: None,
            change_ref: None,
        };

        // Patch C: plugin UI CSS + TS (no manifest needed).
        let dir_c = tmp.path().join("c");
        write_file(&dir_c, "packages/swarm/ui/feed.css", b".feed{gap:10px}\n");
        write_file(&dir_c, "packages/swarm/ui/dist/feed.css", b".feed{gap:10px}\n");
        write_file(&dir_c, "packages/swarm/ui/dist/feed.js", b"export const feed=2;\n");
        let patch_c = OverlayPatch {
            id: "patch-c".to_string(),
            base_rev: "sha-base".to_string(),
            verified: true,
            verification_receipt: "rcpt-c".to_string(),
            source_files: vec![
                PatchSourceFile::new("packages/swarm/ui/feed.css", 1, 1),
                PatchSourceFile::new("packages/swarm/ui/feed.ts", 4, 2),
            ],
            changed_paths: Vec::new(),
            assets_dir: dir_c,
            asset_paths: vec![
                "packages/swarm/ui/feed.css".to_string(),
                "packages/swarm/ui/dist/feed.css".to_string(),
                "packages/swarm/ui/dist/feed.js".to_string(),
            ],
            ttl: None,
            change_ref: None,
        };

        // Patch D: core CSS change omitting asset_manifest.json (auto-synthesizes manifest delta).
        let dir_d = tmp.path().join("d");
        write_file(&dir_d, "clients/web/components/badge.css", b".badge{padding:6px}\n");
        let patch_d = OverlayPatch {
            id: "patch-d".to_string(),
            base_rev: "sha-base".to_string(),
            verified: true,
            verification_receipt: "rcpt-d".to_string(),
            source_files: vec![PatchSourceFile::new("clients/web/components/badge.css", 1, 1)],
            changed_paths: vec!["clients/web/components/badge.css".to_string()],
            assets_dir: dir_d,
            asset_paths: vec!["clients/web/components/badge.css".to_string()],
            ttl: None,
            change_ref: None,
        };

        // Apply in forward order on stack1 and reverse order on stack2.
        let s1 = UiOverlayStack::new(tmp.path().join("s1/ui-assets")).unwrap();
        let s2 = UiOverlayStack::new(tmp.path().join("s2/ui-assets")).unwrap();
        s1.set_base("sha-base", &base_dir, ok_probe).unwrap();
        s2.set_base("sha-base", &base_dir, ok_probe).unwrap();

        for p in [patch_a.clone(), patch_b.clone(), patch_c.clone(), patch_d.clone()] {
            s1.apply_at(p, t0(), ok_probe).unwrap();
        }
        for p in [patch_d, patch_c, patch_b, patch_a] {
            s2.apply_at(p, t0(), ok_probe).unwrap();
        }

        let st1 = s1.status_at(t0()).unwrap();
        let st2 = s2.status_at(t0()).unwrap();
        assert_eq!(st1.active_sha256, st2.active_sha256);
        assert_eq!(st1.active_manifest_hash, st2.active_manifest_hash);
        assert_ne!(st1.active_manifest_hash.as_deref(), Some(base_m.asset_manifest_hash.as_str()));

        let raw1 = fs::read(s1.assets_root().join(ASSET_MANIFEST_REL)).unwrap();
        let raw2 = fs::read(s2.assets_root().join(ASSET_MANIFEST_REL)).unwrap();
        assert_eq!(raw1, raw2, "merged asset_manifest.json must be byte-identical across orders");

        let merged = parse_and_validate_manifest(&raw1).unwrap();
        assert_eq!(merged.ui_version, merged.asset_manifest_hash);
        assert_eq!(merged.generated_docs, base_m.generated_docs);
        assert_eq!(
            merged.assets["ui/components/button.css"].sha256,
            sha256_hex(b".btn{padding:12px}\n")
        );
        assert_eq!(
            merged.assets["ui/core/transports/store.js"].sha256,
            sha256_hex(b"export const store=2;\n")
        );
        assert_eq!(
            merged.assets["ui/components/badge.css"].sha256,
            sha256_hex(b".badge{padding:6px}\n")
        );
        assert_eq!(
            merged.assets["ui/components/card.css"],
            base_m.assets["ui/components/card.css"]
        );
        assert_eq!(
            read_text(s1.assets_root(), "packages/swarm/ui/dist/feed.js"),
            "export const feed=2;\n"
        );
        // Plugin assets must never leak into clients/web/dist/asset_manifest.json.
        assert!(merged.assets.keys().all(|k| k.starts_with("ui/")));
    }

    #[test]
    fn ui_overlay_detects_typed_conflicts() {
        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        write_repo_tree(&base_dir, &[]);
        let stack = UiOverlayStack::new(tmp.path().join("state/ui-assets")).unwrap();
        stack.set_base("r1", &base_dir, ok_probe).unwrap();

        let dir_a = tmp.path().join("a");
        write_repo_tree(
            &dir_a,
            &[
                ("clients/web/components/button.css", b".btn{color:red}\n"),
                ("clients/web/dist/boot.js", b"export const boot='a';\n"),
            ],
        );
        stack
            .apply_at(
                OverlayPatch {
                    id: "p-a".to_string(),
                    base_rev: "r1".to_string(),
                    verified: true,
                    verification_receipt: "ok".to_string(),
                    source_files: vec![
                        PatchSourceFile::new("clients/web/components/button.css", 1, 1),
                        PatchSourceFile::new("clients/web/core/alpha.ts", 2, 0),
                    ],
                    changed_paths: Vec::new(),
                    assets_dir: dir_a,
                    asset_paths: vec![
                        "clients/web/components/button.css".to_string(),
                        "clients/web/dist/boot.js".to_string(),
                        ASSET_MANIFEST_REL.to_string(),
                    ],
                    ttl: None,
                    change_ref: None,
                },
                t0(),
                ok_probe,
            )
            .unwrap();

        // Same CSS file conflict.
        let dir_b = tmp.path().join("b");
        write_repo_tree(&dir_b, &[("clients/web/components/button.css", b".btn{color:blue}\n")]);
        let err = stack
            .apply_at(css_patch("p-b", "r1", &dir_b, "clients/web/components/button.css", 1), t0(), ok_probe)
            .unwrap_err();
        let OverlayError::Conflict(c) = err else {
            panic!("expected Conflict, got {err:?}");
        };
        assert_eq!(c.incoming_patch_id, "p-b");
        assert!(c.items.contains(&OverlayConflictItem {
            kind: ConflictKind::SourceFile,
            path: "clients/web/components/button.css".to_string(),
            existing_patch_id: "p-a".to_string(),
        }));
        assert!(c.items.contains(&OverlayConflictItem {
            kind: ConflictKind::AssetFile,
            path: "clients/web/components/button.css".to_string(),
            existing_patch_id: "p-a".to_string(),
        }));
        assert!(c.items.contains(&OverlayConflictItem {
            kind: ConflictKind::ManifestKey,
            path: "ui/components/button.css".to_string(),
            existing_patch_id: "p-a".to_string(),
        }));

        // Disjoint .ts sources that both emit packed clients/web/dist/boot.js must conflict.
        let dir_c = tmp.path().join("c");
        write_repo_tree(&dir_c, &[("clients/web/dist/boot.js", b"export const boot='c';\n")]);
        let err = stack
            .apply_at(
                OverlayPatch {
                    id: "p-c".to_string(),
                    base_rev: "r1".to_string(),
                    verified: true,
                    verification_receipt: "ok".to_string(),
                    source_files: vec![PatchSourceFile::new("clients/web/core/beta.ts", 2, 0)],
                    changed_paths: Vec::new(),
                    assets_dir: dir_c,
                    asset_paths: vec![
                        "clients/web/dist/boot.js".to_string(),
                        ASSET_MANIFEST_REL.to_string(),
                    ],
                    ttl: None,
                    change_ref: None,
                },
                t0(),
                ok_probe,
            )
            .unwrap_err();
        let OverlayError::Conflict(c) = err else {
            panic!("expected Conflict, got {err:?}");
        };
        assert!(c
            .items
            .iter()
            .any(|i| i.kind == ConflictKind::AssetFile && i.path == "clients/web/dist/boot.js"));

        // Same patch ID with different payload conflicts instead of silently overwriting.
        let dir_badge = tmp.path().join("badge");
        write_repo_tree(&dir_badge, &[("clients/web/components/badge.css", b".badge{color:green}\n")]);
        let err = stack
            .apply_at(
                css_patch("p-a", "r1", &dir_badge, "clients/web/components/badge.css", 1),
                t0(),
                ok_probe,
            )
            .unwrap_err();
        let OverlayError::Conflict(c) = err else {
            panic!("expected Conflict, got {err:?}");
        };
        assert!(c
            .items
            .iter()
            .any(|i| i.kind == ConflictKind::PatchId && i.existing_patch_id == "p-a"));

        // Dual disk paths mapping to the same logical manifest key conflict.
        let dir_s1 = tmp.path().join("s1");
        write_file(&dir_s1, "clients/web/core/transports/dist/store.js", b"export const s=1;\n");
        stack
            .apply_at(
                OverlayPatch {
                    id: "p-s1".to_string(),
                    base_rev: "r1".to_string(),
                    verified: true,
                    verification_receipt: "ok".to_string(),
                    source_files: vec![PatchSourceFile::new("clients/web/core/transports/store.ts", 1, 0)],
                    changed_paths: Vec::new(),
                    assets_dir: dir_s1,
                    asset_paths: vec!["clients/web/core/transports/dist/store.js".to_string()],
                    ttl: None,
                    change_ref: None,
                },
                t0(),
                ok_probe,
            )
            .unwrap();
        let dir_s2 = tmp.path().join("s2");
        write_file(&dir_s2, "clients/web/core/dist/transports/store.js", b"export const s=2;\n");
        let err = stack
            .apply_at(
                OverlayPatch {
                    id: "p-s2".to_string(),
                    base_rev: "r1".to_string(),
                    verified: true,
                    verification_receipt: "ok".to_string(),
                    source_files: vec![PatchSourceFile::new("clients/web/core/transports/other.ts", 1, 0)],
                    changed_paths: Vec::new(),
                    assets_dir: dir_s2,
                    asset_paths: vec!["clients/web/core/dist/transports/store.js".to_string()],
                    ttl: None,
                    change_ref: None,
                },
                t0(),
                ok_probe,
            )
            .unwrap_err();
        let OverlayError::Conflict(c) = err else {
            panic!("expected Conflict, got {err:?}");
        };
        assert!(c.items.iter().any(
            |i| i.kind == ConflictKind::ManifestKey && i.path == "ui/core/transports/store.js"
        ));

        // Conflicting theme_bootstrap edits are rejected cleanly.
        let dir_t1 = tmp.path().join("t1");
        write_repo_tree_with_bootstrap(
            &dir_t1,
            &[("clients/web/theme/dist/theme.js", b"export const theme=2;\n")],
            "(()=>{/*imp:theme:v2*/})();",
        );
        stack
            .apply_at(
                OverlayPatch {
                    id: "p-t1".to_string(),
                    base_rev: "r1".to_string(),
                    verified: true,
                    verification_receipt: "ok".to_string(),
                    source_files: vec![PatchSourceFile::new("clients/web/theme/theme.ts", 2, 1)],
                    changed_paths: Vec::new(),
                    assets_dir: dir_t1,
                    asset_paths: vec![
                        "clients/web/theme/dist/theme.js".to_string(),
                        ASSET_MANIFEST_REL.to_string(),
                    ],
                    ttl: None,
                    change_ref: None,
                },
                t0(),
                ok_probe,
            )
            .unwrap();
        let dir_t2 = tmp.path().join("t2");
        write_repo_tree_with_bootstrap(
            &dir_t2,
            &[("clients/web/components/dist/badge.js", b"export const badge=2;\n")],
            "(()=>{/*imp:theme:v3*/})();",
        );
        let err = stack
            .apply_at(
                OverlayPatch {
                    id: "p-t2".to_string(),
                    base_rev: "r1".to_string(),
                    verified: true,
                    verification_receipt: "ok".to_string(),
                    source_files: vec![PatchSourceFile::new("clients/web/theme/index.ts", 1, 0)],
                    changed_paths: Vec::new(),
                    assets_dir: dir_t2,
                    asset_paths: vec![
                        "clients/web/components/dist/badge.js".to_string(),
                        ASSET_MANIFEST_REL.to_string(),
                    ],
                    ttl: None,
                    change_ref: None,
                },
                t0(),
                ok_probe,
            )
            .unwrap_err();
        let OverlayError::Conflict(c) = err else {
            panic!("expected Conflict, got {err:?}");
        };
        assert!(c.items.iter().any(|i| i.kind == ConflictKind::ThemeBootstrap));

        // Active state remained untouched by rejected conflicts.
        assert_eq!(read_text(stack.assets_root(), "clients/web/components/button.css"), ".btn{color:red}\n");
    }

    #[test]
    fn ui_overlay_enforces_size_purity_verification_and_manifest_guards() {
        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        write_repo_tree(&base_dir, &[]);
        let stack = UiOverlayStack::new(tmp.path().join("state/ui-assets")).unwrap();
        stack.set_base("r1", &base_dir, ok_probe).unwrap();

        let pdir = tmp.path().join("p");
        write_repo_tree(&pdir, &[("clients/web/components/button.css", b".btn{padding:9px}\n")]);

        // Unverified / blank receipt.
        let mut unverified = css_patch("u1", "r1", &pdir, "clients/web/components/button.css", 1);
        unverified.verified = false;
        assert!(matches!(
            stack.apply_at(unverified, t0(), ok_probe),
            Err(OverlayError::UnverifiedPatch { .. })
        ));
        let mut blank_rcpt = css_patch("u2", "r1", &pdir, "clients/web/components/button.css", 1);
        blank_rcpt.verification_receipt = "   ".to_string();
        assert!(matches!(
            stack.apply_at(blank_rcpt, t0(), ok_probe),
            Err(OverlayError::UnverifiedPatch { .. })
        ));

        // Line cap: 81 rejected, overflow rejected, 0 rejected, exact 80 accepted.
        let mut too_big = css_patch("big", "r1", &pdir, "clients/web/components/button.css", 1);
        too_big.source_files = vec![PatchSourceFile::new("clients/web/components/button.css", 50, 31)];
        assert_eq!(
            stack.apply_at(too_big, t0(), ok_probe).unwrap_err(),
            OverlayError::PatchTooLarge {
                patch_id: "big".to_string(),
                source_lines: 81,
                max_lines: 80,
            }
        );
        let mut overflow = css_patch("ovf", "r1", &pdir, "clients/web/components/button.css", 1);
        overflow.source_files =
            vec![PatchSourceFile::new("clients/web/components/button.css", usize::MAX, 1)];
        assert!(matches!(
            stack.apply_at(overflow, t0(), ok_probe),
            Err(OverlayError::PatchTooLarge { .. })
        ));
        let zero = css_patch("zero", "r1", &pdir, "clients/web/components/button.css", 0);
        assert!(matches!(
            stack.apply_at(zero, t0(), ok_probe),
            Err(OverlayError::IneligiblePatch { .. })
        ));

        // Rust and non-.css/.ts source files rejected.
        for bad_src in [
            "packages/flywheel/src/lib.rs",
            "clients/web/src/server.rs",
            "clients/web/components/button.html",
            "clients/web/components/icon.svg",
            "clients/web/components/button.js",
            "clients/web/components/button.d.ts",
            "clients/web/components/button.tsx",
            "clients/web/components/button.test.ts",
            "clients/web/components/dist/button.css",
            "packages/swarm/Cargo.toml",
        ] {
            let mut p = css_patch("bad-src", "r1", &pdir, "clients/web/components/button.css", 1);
            p.source_files.push(PatchSourceFile::new(bad_src, 1, 0));
            p.changed_paths.clear();
            assert!(
                matches!(
                    stack.apply_at(p, t0(), ok_probe),
                    Err(OverlayError::IneligiblePatch { .. } | OverlayError::PathConfinement { .. })
                ),
                "expected rejection for source {bad_src}"
            );
        }

        // Undeclared Rust/config/test file in changed_paths rejected.
        for extra in
            ["core/src/lib.rs", "clients/web/dist/embedded_assets.in", "clients/web/tests/invariants.test.ts"]
        {
            let mut p = css_patch("extra", "r1", &pdir, "clients/web/components/button.css", 1);
            p.changed_paths.push(extra.to_string());
            assert!(
                matches!(
                    stack.apply_at(p, t0(), ok_probe),
                    Err(OverlayError::IneligiblePatch { .. })
                ),
                "expected rejection for changed_path {extra}"
            );
        }

        // Cross-scope JS without matching .ts source and undeclared non-dist CSS rejected.
        let mut orphan_js = css_patch("orphan-js", "r1", &pdir, "clients/web/components/button.css", 1);
        orphan_js.asset_paths.push("clients/web/components/dist/button.js".to_string());
        orphan_js.changed_paths.clear();
        assert!(matches!(
            stack.apply_at(orphan_js, t0(), ok_probe),
            Err(OverlayError::IneligiblePatch { .. })
        ));
        let mut undeclared_css = css_patch("undec", "r1", &pdir, "clients/web/components/button.css", 1);
        undeclared_css.asset_paths.push("clients/web/components/badge.css".to_string());
        undeclared_css.changed_paths.clear();
        assert!(matches!(
            stack.apply_at(undeclared_css, t0(), ok_probe),
            Err(OverlayError::IneligiblePatch { .. })
        ));

        // Manifest deleting a base asset or changing an unstaged key is rejected.
        let del_dir = tmp.path().join("del");
        let mut del_m = write_repo_tree(&del_dir, &[("clients/web/components/button.css", b".btn{a:1}\n")]);
        del_m.assets.remove("ui/components/card.css");
        let h = compute_asset_manifest_hash(&del_m.assets);
        del_m.asset_manifest_hash = h.clone();
        del_m.ui_version = h;
        write_file(&del_dir, ASSET_MANIFEST_REL, &serialize_manifest(&del_m).unwrap());
        assert!(matches!(
            stack.apply_at(
                css_patch("del", "r1", &del_dir, "clients/web/components/button.css", 1),
                t0(),
                ok_probe
            ),
            Err(OverlayError::IneligiblePatch { .. })
        ));

        let mismatch_dir = tmp.path().join("mm");
        write_repo_tree(&mismatch_dir, &[("clients/web/components/button.css", b".btn{a:1}\n")]);
        write_file(&mismatch_dir, "clients/web/components/button.css", b".btn{a:2}\n");
        assert!(matches!(
            stack.apply_at(
                css_patch("mm", "r1", &mismatch_dir, "clients/web/components/button.css", 1),
                t0(),
                ok_probe
            ),
            Err(OverlayError::InvalidManifest(_))
        ));

        // Exact 80-line patch succeeds.
        let mut exact = css_patch("exact-80", "r1", &pdir, "clients/web/components/button.css", 1);
        exact.source_files = vec![PatchSourceFile::new("clients/web/components/button.css", 45, 35)];
        let out = stack.apply_at(exact, t0(), ok_probe).unwrap();
        assert!(out.applied);
        assert_eq!(out.status.patches[0].source_lines, 80);
    }

    #[test]
    fn ui_overlay_rejects_path_traversal_and_symlinks() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        write_file(&outside, "secret.css", b"body{background:red}\n");

        let base_dir = tmp.path().join("base");
        write_repo_tree(&base_dir, &[]);
        let stack = UiOverlayStack::new(tmp.path().join("state/ui-assets")).unwrap();
        stack.set_base("r1", &base_dir, ok_probe).unwrap();

        let pdir = tmp.path().join("p");
        write_repo_tree(&pdir, &[("clients/web/components/button.css", b".btn{x:1}\n")]);

        for bad_path in [
            "/etc/passwd",
            "../outside/secret.css",
            "clients/web/components/../../outside/secret.css",
            "clients/web/components/./button.css",
            "clients/web/components/.hidden.css",
            "clients/web/components\\button.css",
            "clients/web/components/button.css\0",
            "clients/web/components/",
            "clients/web/dist/embedded_assets.in",
            "clients/web/dist/custom-elements.json",
            "clients/web/gallery/index.css",
            "clients/web/components/node_modules/a.css",
            "clients/web/components/icon.svg",
            "clients/web/components/button.rs",
            "clients/web/components/dist/dist/button.js",
            "packages/swarm/src/lib.rs",
            "packages/swarm/assets/logo.png",
        ] {
            let mut p = css_patch("trav", "r1", &pdir, "clients/web/components/button.css", 1);
            p.asset_paths = vec![bad_path.to_string()];
            p.changed_paths.clear();
            let err = stack.apply_at(p, t0(), ok_probe).unwrap_err();
            assert!(
                matches!(err, OverlayError::PathConfinement { .. }),
                "expected PathConfinement for '{bad_path}', got {err:?}"
            );
        }

        #[cfg(unix)]
        {
            // Symlinked patch asset file escaping root.
            let sym_file_dir = tmp.path().join("sym-file");
            fs::create_dir_all(sym_file_dir.join("clients/web/components")).unwrap();
            std::os::unix::fs::symlink(
                outside.join("secret.css"),
                sym_file_dir.join("clients/web/components/button.css"),
            )
            .unwrap();
            let mut p = css_patch("sym-f", "r1", &sym_file_dir, "clients/web/components/button.css", 1);
            p.asset_paths = vec!["clients/web/components/button.css".to_string()];
            p.changed_paths.clear();
            assert!(matches!(
                stack.apply_at(p, t0(), ok_probe),
                Err(OverlayError::PathConfinement { .. })
            ));

            // Symlinked intermediate directory escaping root.
            let sym_dir = tmp.path().join("sym-dir");
            fs::create_dir_all(sym_dir.join("clients/web")).unwrap();
            std::os::unix::fs::symlink(&outside, sym_dir.join("clients/web/components")).unwrap();
            let mut p = css_patch("sym-d", "r1", &sym_dir, "clients/web/components/secret.css", 1);
            p.asset_paths = vec!["clients/web/components/secret.css".to_string()];
            p.changed_paths.clear();
            assert!(matches!(
                stack.apply_at(p, t0(), ok_probe),
                Err(OverlayError::PathConfinement { .. })
            ));

            // Symlinked file inside base_dir rejected on set_base.
            let sym_base = tmp.path().join("sym-base");
            write_repo_tree(&sym_base, &[]);
            std::os::unix::fs::symlink(
                outside.join("secret.css"),
                sym_base.join("clients/web/components/leak.css"),
            )
            .unwrap();
            assert!(matches!(
                stack.set_base("r2", &sym_base, ok_probe),
                Err(OverlayError::PathConfinement { .. })
            ));
        }

        // Invalid patch IDs rejected.
        for bad_id in ["", "../escape", "a/b", ".hidden", "has space"] {
            let p = css_patch(bad_id, "r1", &pdir, "clients/web/components/button.css", 1);
            assert!(matches!(
                stack.apply_at(p, t0(), ok_probe),
                Err(OverlayError::InvalidPatchId(_))
            ));
        }
    }

    #[test]
    fn ui_overlay_health_probe_failure_and_panic_rollback_to_lkg() {
        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        write_repo_tree(&base_dir, &[]);
        let assets_root = tmp.path().join("state/ui-assets");
        let stack = UiOverlayStack::new(&assets_root).unwrap();

        // First set_base failing probe rolls back to Embedded (no symlink left behind).
        let err = stack
            .set_base("r1", &base_dir, |live| {
                assert_eq!(read_text(live, "clients/web/components/button.css"), ".btn{padding:4px}\n");
                Err("503 unhealthy".to_string())
            })
            .unwrap_err();
        assert_eq!(
            err,
            OverlayError::HealthProbeFailed {
                operation: "set_base(r1)".to_string(),
                reason: "503 unhealthy".to_string(),
                rolled_back_to: RollbackTarget::Embedded,
                rollback_error: None,
            }
        );
        assert!(fs::symlink_metadata(&assets_root).is_err());
        assert!(fs::symlink_metadata(stack.lkg_path()).is_err());
        assert!(!stack.status_at(t0()).unwrap().needs_recovery);

        // Install valid base, then apply failing patch -> rolls back atomically to base LKG.
        let base_st = stack.set_base("r1", &base_dir, ok_probe).unwrap();
        let base_release = base_st.active_release.clone().unwrap();

        let bad_dir = tmp.path().join("bad");
        write_repo_tree(&bad_dir, &[("clients/web/components/button.css", b".btn{broken:1}\n")]);
        let err = stack
            .apply_at(
                css_patch("bad-1", "r1", &bad_dir, "clients/web/components/button.css", 1),
                t0(),
                |live| {
                    // Probe sees the candidate live before rejecting it.
                    assert_eq!(read_text(live, "clients/web/components/button.css"), ".btn{broken:1}\n");
                    // LKG still points to the verified base release during probe.
                    assert_eq!(fs::canonicalize(stack.lkg_path()).unwrap(), base_release);
                    Err("console error".to_string())
                },
            )
            .unwrap_err();
        assert_eq!(
            err,
            OverlayError::HealthProbeFailed {
                operation: "apply(bad-1)".to_string(),
                reason: "console error".to_string(),
                rolled_back_to: RollbackTarget::Release { path: base_release.clone() },
                rollback_error: None,
            }
        );
        assert_eq!(fs::canonicalize(&assets_root).unwrap(), base_release);
        assert_eq!(fs::canonicalize(stack.lkg_path()).unwrap(), base_release);
        assert_eq!(read_text(&assets_root, "clients/web/components/button.css"), ".btn{padding:4px}\n");
        let st = stack.status_at(t0()).unwrap();
        assert!(st.patches.is_empty());
        assert_eq!(st.generation, base_st.generation);
        assert!(!st.needs_recovery);

        // Panicking health_probe also rolls back cleanly via RAII guard and cleans staged dirs.
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = stack.apply_at(
                css_patch("panic-1", "r1", &bad_dir, "clients/web/components/button.css", 1),
                t0(),
                |_| panic!("probe boom"),
            );
        }));
        assert!(panic_res.is_err());
        assert_eq!(fs::canonicalize(&assets_root).unwrap(), base_release);
        assert_eq!(read_text(&assets_root, "clients/web/components/button.css"), ".btn{padding:4px}\n");
        assert!(stack.status_at(t0()).unwrap().patches.is_empty());
        assert_eq!(fs::read_dir(stack.state_dir().join(PATCHES_DIR)).unwrap().count(), 0);
        assert_eq!(fs::read_dir(stack.state_dir().join(RELEASES_DIR)).unwrap().count(), 1);
    }

    #[test]
    fn ui_overlay_single_patch_revert_preserves_siblings() {
        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        let base_m = write_repo_tree(&base_dir, &[]);
        let stack = UiOverlayStack::new(tmp.path().join("state/ui-assets")).unwrap();
        let base_st = stack.set_base("r1", &base_dir, ok_probe).unwrap();

        let dir_a = tmp.path().join("a");
        let dir_b = tmp.path().join("b");
        let dir_c = tmp.path().join("c");
        write_repo_tree(&dir_a, &[("clients/web/components/button.css", b".btn{v:a}\n")]);
        write_repo_tree(&dir_b, &[("clients/web/components/badge.css", b".badge{v:b}\n")]);
        write_repo_tree(&dir_c, &[("clients/web/components/card.css", b".card{v:c}\n")]);

        stack
            .apply_at(css_patch("a", "r1", &dir_a, "clients/web/components/button.css", 1), t0(), ok_probe)
            .unwrap();
        stack
            .apply_at(css_patch("b", "r1", &dir_b, "clients/web/components/badge.css", 1), t0(), ok_probe)
            .unwrap();
        stack
            .apply_at(css_patch("c", "r1", &dir_c, "clients/web/components/card.css", 1), t0(), ok_probe)
            .unwrap();

        // Revert middle patch b (e.g. async review/submit failed).
        let rev = stack.revert("b", ok_probe).unwrap();
        assert!(rev.reverted);
        let ids: Vec<&str> = rev.status.patches.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "c"]);
        assert_eq!(read_text(stack.assets_root(), "clients/web/components/button.css"), ".btn{v:a}\n");
        assert_eq!(
            read_text(stack.assets_root(), "clients/web/components/badge.css"),
            ".badge{padding:2px}\n"
        );
        assert_eq!(read_text(stack.assets_root(), "clients/web/components/card.css"), ".card{v:c}\n");

        let m = read_manifest(stack.assets_root());
        assert_eq!(m.assets["ui/components/badge.css"], base_m.assets["ui/components/badge.css"]);
        assert_eq!(m.assets["ui/components/button.css"].sha256, sha256_hex(b".btn{v:a}\n"));
        assert_eq!(m.assets["ui/components/card.css"].sha256, sha256_hex(b".card{v:c}\n"));

        // Reverting again is an idempotent no-op.
        let again = stack.revert("b", |_| Err("must not probe".to_string())).unwrap();
        assert!(!again.reverted);
        assert_eq!(again.status.generation, rev.status.generation);

        // Reverting remaining patches restores exact base digest.
        stack.revert("a", ok_probe).unwrap();
        let done = stack.revert("c", ok_probe).unwrap();
        assert!(done.status.patches.is_empty());
        assert_eq!(done.status.active_sha256, base_st.base_sha256);
        assert_eq!(done.status.active_manifest_hash, base_st.active_manifest_hash);
    }

    #[test]
    fn ui_overlay_ttl_bounds_and_expire_stale() {
        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        write_repo_tree(&base_dir, &[]);
        let stack = UiOverlayStack::new(tmp.path().join("state/ui-assets")).unwrap();
        stack.set_base("r1", &base_dir, ok_probe).unwrap();

        let dir_a = tmp.path().join("a");
        let dir_b = tmp.path().join("b");
        write_repo_tree(&dir_a, &[("clients/web/components/button.css", b".btn{ttl:short}\n")]);
        write_repo_tree(&dir_b, &[("clients/web/components/badge.css", b".badge{ttl:long}\n")]);

        // Zero and > MAX_OVERLAY_TTL are rejected.
        for bad_ttl in
            [Duration::ZERO, Duration::from_nanos(500), MAX_OVERLAY_TTL + Duration::from_secs(1)]
        {
            let mut p = css_patch("bad-ttl", "r1", &dir_a, "clients/web/components/button.css", 1);
            p.ttl = Some(bad_ttl);
            assert!(matches!(
                stack.apply_at(p, t0(), ok_probe),
                Err(OverlayError::InvalidTtl { .. })
            ));
        }

        let mut short = css_patch("short", "r1", &dir_a, "clients/web/components/button.css", 1);
        short.ttl = Some(Duration::from_secs(60));
        let mut long = css_patch("long", "r1", &dir_b, "clients/web/components/badge.css", 1);
        long.ttl = Some(Duration::from_secs(600));
        stack.apply_at(short, t0(), ok_probe).unwrap();
        stack.apply_at(long, t0(), ok_probe).unwrap();

        // 1ms before expiry: nothing expires.
        let r0 = stack
            .expire_stale(t0() + Duration::from_millis(59_999), |_| {
                Err("must not probe".to_string())
            })
            .unwrap();
        assert!(r0.expired_patch_ids.is_empty());

        // Exact boundary: status flags short as expired, expire_stale drops only short.
        let st = stack.status_at(t0() + Duration::from_secs(60)).unwrap();
        assert!(st.patches.iter().find(|p| p.id == "short").unwrap().expired);
        assert!(!st.patches.iter().find(|p| p.id == "long").unwrap().expired);

        let r1 = stack.expire_stale(t0() + Duration::from_secs(60), ok_probe).unwrap();
        assert_eq!(r1.expired_patch_ids, vec!["short"]);
        assert_eq!(
            read_text(stack.assets_root(), "clients/web/components/button.css"),
            ".btn{padding:4px}\n"
        );
        assert_eq!(read_text(stack.assets_root(), "clients/web/components/badge.css"), ".badge{ttl:long}\n");

        // Later: long expires too.
        let r2 = stack.expire_stale(t0() + Duration::from_secs(600), ok_probe).unwrap();
        assert_eq!(r2.expired_patch_ids, vec!["long"]);
        assert!(r2.status.patches.is_empty());
        assert_eq!(
            read_text(stack.assets_root(), "clients/web/components/badge.css"),
            ".badge{padding:2px}\n"
        );
    }

    #[test]
    fn ui_overlay_reconcile_peels_retains_and_yields_to_head_without_data_loss() {
        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        write_repo_tree(&base_dir, &[]);
        let stack = UiOverlayStack::new(tmp.path().join("state/ui-assets")).unwrap();
        stack.set_base("r1", &base_dir, ok_probe).unwrap();

        // p-absorbed: will match HEAD byte-for-byte.
        let dir_abs = tmp.path().join("abs");
        write_repo_tree(&dir_abs, &[("clients/web/components/button.css", b".btn{landed:1}\n")]);
        stack
            .apply_at(
                css_patch("p-absorbed", "r1", &dir_abs, "clients/web/components/button.css", 1),
                t0(),
                ok_probe,
            )
            .unwrap();

        // p-disjoint: untouched by HEAD, should stay active above r2.
        let dir_dis = tmp.path().join("dis");
        write_repo_tree(&dir_dis, &[("clients/web/components/badge.css", b".badge{pending:1}\n")]);
        stack
            .apply_at(
                css_patch("p-disjoint", "r1", &dir_dis, "clients/web/components/badge.css", 1),
                t0(),
                ok_probe,
            )
            .unwrap();

        // p-conflict: HEAD changed card.css differently -> HEAD wins, patch archived.
        let dir_conf = tmp.path().join("conf");
        write_repo_tree(&dir_conf, &[("clients/web/components/card.css", b".card{overlay:1}\n")]);
        stack
            .apply_at(
                css_patch("p-conflict", "r1", &dir_conf, "clients/web/components/card.css", 1),
                t0(),
                ok_probe,
            )
            .unwrap();

        // p-partial: 2-file plugin patch where HEAD absorbs only feed.css -> yields cleanly.
        let dir_part = tmp.path().join("part");
        write_file(&dir_part, "packages/swarm/ui/feed.css", b".feed{part:1}\n");
        write_file(&dir_part, "packages/swarm/ui/dist/feed.css", b".feed{part:1}\n");
        stack
            .apply_at(
                OverlayPatch {
                    id: "p-partial".to_string(),
                    base_rev: "r1".to_string(),
                    verified: true,
                    verification_receipt: "ok".to_string(),
                    source_files: vec![PatchSourceFile::new("packages/swarm/ui/feed.css", 1, 1)],
                    changed_paths: Vec::new(),
                    assets_dir: dir_part,
                    asset_paths: vec![
                        "packages/swarm/ui/feed.css".to_string(),
                        "packages/swarm/ui/dist/feed.css".to_string(),
                    ],
                    ttl: None,
                    change_ref: None,
                },
                t0(),
                ok_probe,
            )
            .unwrap();

        let head_dir = tmp.path().join("head");
        write_repo_tree(
            &head_dir,
            &[
                ("clients/web/components/button.css", b".btn{landed:1}\n"),
                ("clients/web/components/card.css", b".card{head:2}\n"),
                ("packages/swarm/ui/feed.css", b".feed{part:1}\n"),
            ],
        );

        // Failed reconcile probe preserves r1 and all 4 patches with no archive written.
        let pre_release = stack.status_at(t0()).unwrap().active_release.unwrap();
        let err = stack
            .reconcile_at("r2", &head_dir, t0() + Duration::from_secs(10), |_| {
                Err("probe failed".to_string())
            })
            .unwrap_err();
        assert!(matches!(err, OverlayError::HealthProbeFailed { .. }));
        assert_eq!(fs::canonicalize(stack.assets_root()).unwrap(), pre_release);
        assert_eq!(stack.status_at(t0()).unwrap().patches.len(), 4);
        assert_eq!(fs::read_dir(stack.state_dir().join(YIELDED_DIR)).unwrap().count(), 0);

        // Successful reconcile.
        let report =
            stack.reconcile_at("r2", &head_dir, t0() + Duration::from_secs(10), ok_probe).unwrap();
        assert!(report.changed);
        assert_eq!(report.previous_base_rev.as_deref(), Some("r1"));
        assert_eq!(report.head_rev, "r2");
        assert_eq!(report.peeled, vec!["p-absorbed"]);
        assert_eq!(report.retained, vec!["p-disjoint"]);
        let yielded_ids: Vec<&str> = report.yielded.iter().map(|y| y.patch_id.as_str()).collect();
        assert_eq!(yielded_ids, vec!["p-conflict", "p-partial"]);

        // Live files: HEAD for absorbed/conflict/partial, overlay for disjoint.
        assert_eq!(read_text(stack.assets_root(), "clients/web/components/button.css"), ".btn{landed:1}\n");
        assert_eq!(
            read_text(stack.assets_root(), "clients/web/components/badge.css"),
            ".badge{pending:1}\n"
        );
        assert_eq!(read_text(stack.assets_root(), "clients/web/components/card.css"), ".card{head:2}\n");
        assert_eq!(
            read_text(stack.assets_root(), "packages/swarm/ui/dist/feed.css"),
            ".feed{gap:4px}\n"
        );

        let m = read_manifest(stack.assets_root());
        assert_eq!(m.assets["ui/components/button.css"].sha256, sha256_hex(b".btn{landed:1}\n"));
        assert_eq!(m.assets["ui/components/badge.css"].sha256, sha256_hex(b".badge{pending:1}\n"));
        assert_eq!(m.assets["ui/components/card.css"].sha256, sha256_hex(b".card{head:2}\n"));

        // Retained patch tracks both current base_rev and origin_base_rev.
        assert_eq!(report.status.patches.len(), 1);
        assert_eq!(report.status.patches[0].base_rev, "r2");
        assert_eq!(report.status.patches[0].origin_base_rev, "r1");

        // Yielded patch bytes and metadata are preserved verbatim on disk.
        let conf_y = report.yielded.iter().find(|y| y.patch_id == "p-conflict").unwrap();
        assert_eq!(
            read_text(&conf_y.archive_dir, "files/clients/web/components/card.css"),
            ".card{overlay:1}\n"
        );
        let meta: YieldedArchiveMeta =
            serde_json::from_slice(&fs::read(conf_y.archive_dir.join("meta.json")).unwrap())
                .unwrap();
        assert_eq!(meta.head_rev, "r2");
        assert!(meta.conflicting_paths.contains(&"clients/web/components/card.css".to_string()));

        // Reconciling again against the same (r2, head_dir) is an idempotent no-op.
        let noop = stack
            .reconcile_at("r2", &head_dir, t0() + Duration::from_secs(20), |_| {
                Err("must not probe".to_string())
            })
            .unwrap();
        assert!(!noop.changed);
        assert_eq!(noop.retained, vec!["p-disjoint"]);

        // Reconciling when HEAD also absorbs p-disjoint leaves 0 active patches and exact HEAD sha.
        let head3 = tmp.path().join("head3");
        write_repo_tree(
            &head3,
            &[
                ("clients/web/components/button.css", b".btn{landed:1}\n"),
                ("clients/web/components/badge.css", b".badge{pending:1}\n"),
                ("clients/web/components/card.css", b".card{head:2}\n"),
                ("packages/swarm/ui/feed.css", b".feed{part:1}\n"),
            ],
        );
        let r3 =
            stack.reconcile_at("r3", &head3, t0() + Duration::from_secs(30), ok_probe).unwrap();
        assert_eq!(r3.peeled, vec!["p-disjoint"]);
        assert!(r3.status.patches.is_empty());
        assert_eq!(r3.status.active_sha256, r3.status.base_sha256);
    }

    #[test]
    fn ui_overlay_file_lock_serializes_concurrent_writers_and_reports_busy() {
        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        write_repo_tree(&base_dir, &[]);
        let assets_root = tmp.path().join("state/ui-assets");
        let stack = UiOverlayStack::new(&assets_root).unwrap();
        stack.set_base("r1", &base_dir, ok_probe).unwrap();

        // Concurrent disjoint applies across independent UiOverlayStack instances (separate FDs).
        let specs = [
            ("p-btn", "clients/web/components/button.css", b".btn{c:1}\n".as_slice()),
            ("p-badge", "clients/web/components/badge.css", b".badge{c:2}\n".as_slice()),
            ("p-card", "clients/web/components/card.css", b".card{c:3}\n".as_slice()),
        ];
        let mut patches = Vec::new();
        for (id, rel, body) in specs {
            let d = tmp.path().join(id);
            write_repo_tree(&d, &[(rel, body)]);
            patches.push(css_patch(id, "r1", &d, rel, 1));
        }

        let barrier = Arc::new(Barrier::new(patches.len()));
        let active_probes = Arc::new(AtomicU64::new(0));
        let max_concurrent_probes = Arc::new(AtomicU64::new(0));
        let mut handles = Vec::new();
        for patch in patches {
            let root = assets_root.clone();
            let b = Arc::clone(&barrier);
            let cur = Arc::clone(&active_probes);
            let max_c = Arc::clone(&max_concurrent_probes);
            handles.push(std::thread::spawn(move || {
                let s = UiOverlayStack::new(root).unwrap();
                b.wait();
                s.apply_at(patch, t0(), |_| {
                    let now_in = cur.fetch_add(1, Ordering::SeqCst) + 1;
                    max_c.fetch_max(now_in, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(15));
                    cur.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
                .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(max_concurrent_probes.load(Ordering::SeqCst), 1);
        let st = stack.status_at(t0()).unwrap();
        assert_eq!(st.patches.len(), 3);
        assert_eq!(read_text(&assets_root, "clients/web/components/button.css"), ".btn{c:1}\n");
        assert_eq!(read_text(&assets_root, "clients/web/components/badge.css"), ".badge{c:2}\n");
        assert_eq!(read_text(&assets_root, "clients/web/components/card.css"), ".card{c:3}\n");

        // External exclusive flock triggers typed LockBusy after configured timeout.
        let lock_file = OpenOptions::new().read(true).write(true).open(stack.lock_path()).unwrap();
        let mut held = Flock::lock(lock_file, FlockArg::LockExclusiveNonblock).unwrap();
        held.set_len(0).unwrap();
        held.seek(SeekFrom::Start(0)).unwrap();
        writeln!(held, "external-holder pid=99999").unwrap();

        let fast_stack = UiOverlayStack::with_config(
            &assets_root,
            UiOverlayConfig { lock_timeout: Duration::from_millis(25), ..Default::default() },
        )
        .unwrap();
        let err = fast_stack.revert("p-btn", ok_probe).unwrap_err();
        match err {
            OverlayError::LockBusy { holder, .. } => {
                assert!(holder.contains("external-holder"), "unexpected holder: {holder}");
            }
            other => panic!("expected LockBusy, got {other:?}"),
        }
        drop(held);
        assert!(fast_stack.revert("p-btn", ok_probe).unwrap().reverted);
    }

    #[test]
    fn ui_overlay_crash_recovery_converges_all_interruption_points() {
        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        write_repo_tree(&base_dir, &[]);
        let assets_root = tmp.path().join("state/ui-assets");
        let stack = UiOverlayStack::new(&assets_root).unwrap();

        // 1. Crash during very first set_base (symlink points into releases/, no state.json).
        let paths = stack.prepare_paths_for_write().unwrap();
        let orphan_first = paths.release_dir("gen-00000001-deadbeefdeadbeef");
        fs::create_dir_all(&orphan_first).unwrap();
        atomic_replace_symlink(&paths, &paths.assets_root, &orphan_first).unwrap();
        assert!(stack.status_at(t0()).unwrap().needs_recovery);
        let rep = stack.recover().unwrap();
        assert!(rep.restored_assets_link);
        assert!(rep.pruned_entries >= 1);
        assert!(fs::symlink_metadata(&assets_root).is_err());
        assert!(!orphan_first.exists());

        // Commit base + one patch.
        stack.set_base("r1", &base_dir, ok_probe).unwrap();
        let pdir = tmp.path().join("p1");
        write_repo_tree(&pdir, &[("clients/web/components/button.css", b".btn{ok:1}\n")]);
        let applied = stack
            .apply_at(css_patch("p1", "r1", &pdir, "clients/web/components/button.css", 1), t0(), ok_probe)
            .unwrap();
        let committed_rel = applied.status.active_release.unwrap();

        // 2. Crash after swapping assets_root to uncommitted candidate + staging debris + stale .lkg.
        let uncommitted = paths.release_dir("gen-00000099-0000000000000000");
        write_file(&uncommitted, "clients/web/components/button.css", b".btn{uncommitted:1}\n");
        let staging_rel = paths.releases_dir.join(".staging.crash.1");
        let staging_patch = paths.patches_dir.join(".staging.crash.2");
        let orphan_patch = paths.patches_dir.join("orphanpatchkey");
        let tmp_state = paths.state_dir.join(".state.json.tmp.123.1");
        fs::create_dir_all(&staging_rel).unwrap();
        fs::create_dir_all(&staging_patch).unwrap();
        fs::create_dir_all(&orphan_patch).unwrap();
        fs::write(&tmp_state, b"{partial").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&uncommitted, paths.parent.join(".ui-assets.next.crash"))
            .unwrap();
        atomic_replace_symlink(&paths, &paths.assets_root, &uncommitted).unwrap();
        fs::remove_file(&paths.lkg_path).unwrap();

        assert!(stack.status_at(t0()).unwrap().needs_recovery);
        let rep = stack.recover().unwrap();
        assert!(rep.restored_assets_link);
        assert!(rep.restored_lkg_link);
        assert!(!rep.recomposed_active_release);
        assert_eq!(fs::canonicalize(&assets_root).unwrap(), committed_rel);
        assert_eq!(fs::canonicalize(stack.lkg_path()).unwrap(), committed_rel);
        assert_eq!(read_text(&assets_root, "clients/web/components/button.css"), ".btn{ok:1}\n");
        assert!(!uncommitted.exists());
        assert!(!staging_rel.exists());
        assert!(!staging_patch.exists());
        assert!(!orphan_patch.exists());
        assert!(!tmp_state.exists());
        assert!(fs::symlink_metadata(paths.parent.join(".ui-assets.next.crash")).is_err());
        assert!(!stack.status_at(t0()).unwrap().needs_recovery);

        // 3. Corrupt primary state.json falls back to state.json.bak and rewrites primary.
        fs::write(&paths.state_file, b"{corrupt-json").unwrap();
        let st_bak = stack.status_at(t0()).unwrap();
        assert!(st_bak.needs_recovery);
        assert_eq!(st_bak.patches.len(), 1);
        let rep = stack.recover().unwrap();
        assert!(rep.restored_state_from_backup);
        assert!(!stack.status_at(t0()).unwrap().needs_recovery);

        // 4. Deleted/corrupted active release is recomposed from immutable base + patch snapshots.
        fs::write(committed_rel.join("clients/web/components/button.css"), b"tampered").unwrap();
        let rep = stack.recover().unwrap();
        assert!(rep.recomposed_active_release);
        assert!(rep.restored_assets_link);
        assert!(rep.restored_lkg_link);
        assert_eq!(read_text(&assets_root, "clients/web/components/button.css"), ".btn{ok:1}\n");
        assert!(!stack.recover().unwrap().repaired());
    }

    #[test]
    fn ui_overlay_preserves_legacy_dir_and_supports_custom_plugin_roots_and_config_bounds() {
        let tmp = TempDir::new().unwrap();

        // Config bounds fail closed.
        assert!(UiOverlayStack::with_config(
            tmp.path().join("x/ui-assets"),
            UiOverlayConfig {
                max_source_lines: MAX_OVERLAY_SOURCE_LINES + 1,
                ..Default::default()
            }
        )
        .is_err());
        assert!(UiOverlayStack::with_config(
            tmp.path().join("x/ui-assets"),
            UiOverlayConfig {
                plugin_roots: vec!["ext".to_string(), "ext-two".to_string(), "ext/sub".to_string()],
                ..Default::default()
            }
        )
        .is_err());
        assert!(UiOverlayStack::with_config(
            tmp.path().join("x/ui-assets"),
            UiOverlayConfig { plugin_roots: vec!["clients/web/extra".to_string()], ..Default::default() }
        )
        .is_err());

        // Custom vendor-neutral plugin root + legacy real directory rollback.
        let cfg = UiOverlayConfig {
            plugin_roots: vec!["packages".to_string(), "vendor/plugins".to_string()],
            max_active_patches: 1,
            ..Default::default()
        };
        let assets_root = tmp.path().join("state/ui-assets");
        write_file(&assets_root, "clients/web/components/legacy.css", b".legacy{ok:1}\n");

        let base_dir = tmp.path().join("base");
        write_repo_tree(&base_dir, &[]);
        write_file(&base_dir, "vendor/plugins/extra/ui/panel.css", b".panel{v:1}\n");

        let stack = UiOverlayStack::with_config(&assets_root, cfg).unwrap();
        let err = stack.set_base("r1", &base_dir, |_| Err("nope".to_string())).unwrap_err();
        assert!(matches!(
            err,
            OverlayError::HealthProbeFailed { rolled_back_to: RollbackTarget::Release { .. }, .. }
        ));
        assert_eq!(read_text(&assets_root, "clients/web/components/legacy.css"), ".legacy{ok:1}\n");
        // Recovery preserves the rolled-back legacy target while no state.json exists.
        assert!(!stack.recover().unwrap().restored_assets_link);
        assert_eq!(read_text(&assets_root, "clients/web/components/legacy.css"), ".legacy{ok:1}\n");

        stack.set_base("r1", &base_dir, ok_probe).unwrap();
        let pdir = tmp.path().join("vp");
        write_file(&pdir, "vendor/plugins/extra/ui/panel.css", b".panel{v:2}\n");
        stack
            .apply_at(
                OverlayPatch {
                    id: "vp-1".to_string(),
                    base_rev: "r1".to_string(),
                    verified: true,
                    verification_receipt: "ok".to_string(),
                    source_files: vec![PatchSourceFile::new(
                        "vendor/plugins/extra/ui/panel.css",
                        1,
                        1,
                    )],
                    changed_paths: Vec::new(),
                    assets_dir: pdir,
                    asset_paths: vec!["vendor/plugins/extra/ui/panel.css".to_string()],
                    ttl: None,
                    change_ref: None,
                },
                t0(),
                ok_probe,
            )
            .unwrap();
        assert_eq!(read_text(&assets_root, "vendor/plugins/extra/ui/panel.css"), ".panel{v:2}\n");

        // Capacity bound enforced.
        let p2_dir = tmp.path().join("p2");
        write_repo_tree(&p2_dir, &[("clients/web/components/button.css", b".btn{v:2}\n")]);
        assert_eq!(
            stack
                .apply_at(
                    css_patch("p-2", "r1", &p2_dir, "clients/web/components/button.css", 1),
                    t0(),
                    ok_probe
                )
                .unwrap_err(),
            OverlayError::CapacityExceeded { active: 1, max: 1 }
        );
    }

    #[test]
    fn ui_overlay_stages_and_patches_shell_html_and_shell_boot() {
        assert_eq!(
            map_disk_ui_path_to_logical("clients/web/dist/shell_boot.js").as_deref(),
            Some("ui/shell_boot.js")
        );
        assert_eq!(
            map_disk_ui_path_to_logical("clients/web/shell/dist/direct_store_boot.js").as_deref(),
            Some("ui/shell/direct_store_boot.js")
        );
        assert_eq!(
            map_disk_ui_path_to_logical("clients/web/shell/dist/direct_store_transport.js").as_deref(),
            Some("ui/shell/direct_store_transport.js")
        );
        assert_eq!(
            map_disk_ui_path_to_logical("clients/web/shell/dist/store_http_client.js").as_deref(),
            Some("ui/shell/store_http_client.js")
        );
        assert_eq!(
            map_disk_ui_path_to_logical("clients/web/shell/dist/webmcp_server.js").as_deref(),
            Some("ui/shell/webmcp_server.js")
        );
        for unmapped in [
            "clients/web/dist/shell.html",
            "clients/web/shell/dist/shell_boot.js",
            "clients/web/shell/shell_boot.js",
            "clients/web/shell/shell.css",
            "clients/web/shell/sub/shell.css",
            "clients/web/shell/shell.html",
            "clients/web/shell/tsconfig.json",
            "clients/web/shell/sub/mod.ts",
            "clients/web/shell/sub/dist/mod.js",
            "clients/web/shell/dist/sub/mod.js",
        ] {
            assert_eq!(map_disk_ui_path_to_logical(unmapped), None, "must not map {unmapped}");
        }

        let tmp = TempDir::new().unwrap();
        let base_dir = tmp.path().join("base");
        let base_shell_boot = b"export const shellBoot=1;\n";
        let base_shell_html = b"<!doctype html><meta name=\"v\" content=\"1\">\n";
        let base_direct_boot = b"export const directBoot=1;\n";
        let base_direct_transport = b"export const directTransport=1;\n";
        let base_store_http = b"export const storeHttp=1;\n";
        let base_webmcp = b"export const webmcp=1;\n";
        let base_m = write_repo_tree(
            &base_dir,
            &[
                ("clients/web/dist/shell_boot.js", base_shell_boot),
                ("clients/web/dist/shell.html", base_shell_html),
                ("clients/web/shell/dist/direct_store_boot.js", base_direct_boot),
                ("clients/web/shell/dist/direct_store_transport.js", base_direct_transport),
                ("clients/web/shell/dist/store_http_client.js", base_store_http),
                ("clients/web/shell/dist/webmcp_server.js", base_webmcp),
            ],
        );
        assert!(base_m.assets.contains_key("ui/shell_boot.js"));
        assert!(base_m.assets.contains_key("ui/shell/direct_store_boot.js"));
        assert!(base_m.assets.contains_key("ui/shell/direct_store_transport.js"));
        assert!(base_m.assets.contains_key("ui/shell/store_http_client.js"));
        assert!(base_m.assets.contains_key("ui/shell/webmcp_server.js"));
        assert!(!base_m.assets.contains_key("ui/shell.html"));
        // Non-allowlisted files must stay excluded from the staged base snapshot.
        write_file(&base_dir, "clients/web/dist/index.html", b"<!doctype html>nope\n");
        write_file(&base_dir, "clients/web/dist/embedded_assets.in", b"&[]");
        write_file(&base_dir, "clients/web/shell/shell_boot.ts", b"export const shellBoot = 1;\n");
        write_file(
            &base_dir,
            "clients/web/shell/direct_store_transport.ts",
            b"export const directTransport = 1;\n",
        );
        write_file(&base_dir, "clients/web/shell/store_http_client.test.ts", b"export const t = 1;\n");
        write_file(&base_dir, "clients/web/shell/tests/foo.test.ts", b"export const t2 = 1;\n");
        write_file(&base_dir, "clients/web/shell/types.d.ts", b"export type T = string;\n");
        write_file(&base_dir, "clients/web/shell/tsconfig.json", b"{}");
        write_file(&base_dir, "clients/web/shell/dist/shell_boot.js", b"bad\n");
        write_file(&base_dir, "clients/web/shell/shell_boot.js", b"bad\n");
        write_file(&base_dir, "clients/web/shell/shell.css", b".bad{}\n");
        write_file(&base_dir, "clients/web/shell/shell.html", b"<html>bad</html>\n");
        write_file(&base_dir, "clients/web/shell/sub/mod.ts", b"export const sub = 1;\n");
        write_file(&base_dir, "clients/web/shell/sub/dist/mod.js", b"export const sub = 1;\n");
        write_file(&base_dir, "clients/web/shell/dist/sub/mod.js", b"export const sub2 = 1;\n");

        let assets_root = tmp.path().join("state/ui-assets");
        let stack = UiOverlayStack::new(&assets_root).unwrap();
        let base_st = stack.set_base("r1", &base_dir, ok_probe).unwrap();
        assert_eq!(fs::read(assets_root.join("clients/web/dist/shell_boot.js")).unwrap(), base_shell_boot);
        assert_eq!(fs::read(assets_root.join("clients/web/dist/shell.html")).unwrap(), base_shell_html);
        assert_eq!(
            fs::read(assets_root.join("clients/web/shell/dist/direct_store_boot.js")).unwrap(),
            base_direct_boot
        );
        assert_eq!(
            fs::read(assets_root.join("clients/web/shell/dist/direct_store_transport.js")).unwrap(),
            base_direct_transport
        );
        assert_eq!(
            fs::read(assets_root.join("clients/web/shell/dist/store_http_client.js")).unwrap(),
            base_store_http
        );
        assert_eq!(
            fs::read(assets_root.join("clients/web/shell/dist/webmcp_server.js")).unwrap(),
            base_webmcp
        );
        crate::ui_assets::verify_asset_manifest(&assets_root).unwrap();
        for excluded in [
            "clients/web/dist/index.html",
            "clients/web/dist/embedded_assets.in",
            "clients/web/shell/shell_boot.ts",
            "clients/web/shell/direct_store_transport.ts",
            "clients/web/shell/store_http_client.test.ts",
            "clients/web/shell/tests/foo.test.ts",
            "clients/web/shell/types.d.ts",
            "clients/web/shell/tsconfig.json",
            "clients/web/shell/dist/shell_boot.js",
            "clients/web/shell/shell_boot.js",
            "clients/web/shell/shell.css",
            "clients/web/shell/shell.html",
            "clients/web/shell/sub/mod.ts",
            "clients/web/shell/sub/dist/mod.js",
            "clients/web/shell/dist/sub/mod.js",
        ] {
            assert!(!assets_root.join(excluded).exists(), "must not stage {excluded}");
        }
        assert_eq!(
            base_st.base_sha256.as_deref(),
            Some(crate::ui_assets::compute_ui_assets_dir_sha256(&base_dir).unwrap().as_str())
        );

        let sb_dir = tmp.path().join("sb");
        let next_shell_boot = b"export const shellBoot=2;\n";
        let next_shell_html = b"<!doctype html><meta name=\"v\" content=\"2\">\n";
        let next_direct_transport = b"export const directTransport=2;\n";
        write_repo_tree(
            &sb_dir,
            &[
                ("clients/web/dist/shell_boot.js", next_shell_boot),
                ("clients/web/dist/shell.html", next_shell_html),
                ("clients/web/shell/dist/direct_store_boot.js", base_direct_boot),
                ("clients/web/shell/dist/direct_store_transport.js", base_direct_transport),
                ("clients/web/shell/dist/store_http_client.js", base_store_http),
                ("clients/web/shell/dist/webmcp_server.js", base_webmcp),
            ],
        );

        // Unserved/nested/test/.d.ts/raw-.ts shell paths and arbitrary HTML files fail closed.
        for bad_asset in [
            "clients/web/dist/index.html",
            "clients/web/shell/dist/shell_boot.js",
            "clients/web/shell/shell_boot.js",
            "clients/web/shell/shell.css",
            "clients/web/shell/sub/shell.css",
            "clients/web/shell/shell.html",
            "clients/web/shell/tsconfig.json",
            "clients/web/shell/sub/mod.ts",
            "clients/web/shell/sub/dist/mod.js",
            "clients/web/shell/dist/sub/mod.js",
            "clients/web/shell/store_http_client.test.ts",
            "clients/web/shell/tests/foo.test.ts",
            "clients/web/shell/types.d.ts",
            "clients/web/shell/direct_store_transport.ts",
            "packages/swarm/ui/dist/shell.html",
        ] {
            let mut p = css_patch("bad-asset", "r1", &sb_dir, "clients/web/components/button.css", 1);
            p.asset_paths = vec![bad_asset.to_string()];
            p.changed_paths.clear();
            assert!(
                matches!(
                    stack.apply_at(p, t0(), ok_probe),
                    Err(OverlayError::PathConfinement { .. })
                ),
                "expected PathConfinement for {bad_asset}"
            );
        }
        for bad_src_path in [
            "clients/web/shell/shell.css",
            "clients/web/shell/sub/shell.css",
            "clients/web/shell/sub/mod.ts",
            "clients/web/shell/sub/dist/mod.js",
            "clients/web/shell/dist/sub/mod.js",
            "clients/web/shell/store_http_client.test.ts",
            "clients/web/shell/tests/foo.test.ts",
            "clients/web/shell/types.d.ts",
            "clients/web/shell/tsconfig.json",
            "clients/web/shell/shell.html",
            "clients/web/shell/shell_boot.js",
            "clients/web/shell/dist/shell_boot.js",
        ] {
            let mut bad_src = css_patch("bad-src", "r1", &sb_dir, "clients/web/components/button.css", 1);
            bad_src.source_files.push(PatchSourceFile::new(bad_src_path, 1, 0));
            bad_src.changed_paths.clear();
            assert!(
                matches!(
                    stack.apply_at(bad_src, t0(), ok_probe),
                    Err(OverlayError::PathConfinement { .. } | OverlayError::IneligiblePatch { .. })
                ),
                "expected PathConfinement/IneligiblePatch for source {bad_src_path}"
            );
        }

        // shell.html-only, plugin-only, mixed without core-UI primary asset, and CSS-only
        // shell_boot.js patches are rejected as ineligible.
        let mut html_only = css_patch("html-only", "r1", &sb_dir, "clients/web/components/button.css", 1);
        html_only.asset_paths = vec!["clients/web/dist/shell.html".to_string()];
        html_only.changed_paths.clear();
        assert!(matches!(
            stack.apply_at(html_only, t0(), ok_probe),
            Err(OverlayError::IneligiblePatch { .. })
        ));

        let plugin_html = OverlayPatch {
            id: "plugin-html".to_string(),
            base_rev: "r1".to_string(),
            verified: true,
            verification_receipt: "ok".to_string(),
            source_files: vec![PatchSourceFile::new("packages/swarm/ui/feed.css", 1, 0)],
            changed_paths: Vec::new(),
            assets_dir: sb_dir.clone(),
            asset_paths: vec![
                "packages/swarm/ui/feed.css".to_string(),
                "clients/web/dist/shell.html".to_string(),
            ],
            ttl: None,
            change_ref: None,
        };
        assert!(matches!(
            stack.apply_at(plugin_html.clone(), t0(), ok_probe),
            Err(OverlayError::IneligiblePatch { .. })
        ));
        let mut mixed_no_core_asset = plugin_html;
        mixed_no_core_asset.id = "mixed-no-core".to_string();
        mixed_no_core_asset
            .source_files
            .push(PatchSourceFile::new("clients/web/components/button.css", 1, 0));
        assert!(matches!(
            stack.apply_at(mixed_no_core_asset, t0(), ok_probe),
            Err(OverlayError::IneligiblePatch { .. })
        ));

        let mut css_with_shell_boot =
            css_patch("css-sb", "r1", &sb_dir, "clients/web/components/button.css", 1);
        css_with_shell_boot.asset_paths.push("clients/web/dist/shell_boot.js".to_string());
        css_with_shell_boot.changed_paths.clear();
        assert!(matches!(
            stack.apply_at(css_with_shell_boot, t0(), ok_probe),
            Err(OverlayError::IneligiblePatch { .. })
        ));

        // Applying clients/web/shell/shell_boot.ts -> shell_boot.js + shell.html + manifest updates the
        // overlay without leaking ui/shell.html into asset_manifest.json.
        let out = stack
            .apply_at(
                OverlayPatch {
                    id: "sb-1".to_string(),
                    base_rev: "r1".to_string(),
                    verified: true,
                    verification_receipt: "ui-fast:sb-1:ok".to_string(),
                    source_files: vec![PatchSourceFile::new("clients/web/shell/shell_boot.ts", 2, 1)],
                    changed_paths: vec![
                        "clients/web/shell/shell_boot.ts".to_string(),
                        "clients/web/dist/shell_boot.js".to_string(),
                        "clients/web/dist/shell.html".to_string(),
                        ASSET_MANIFEST_REL.to_string(),
                    ],
                    assets_dir: sb_dir,
                    asset_paths: vec![
                        "clients/web/dist/shell_boot.js".to_string(),
                        "clients/web/dist/shell.html".to_string(),
                        ASSET_MANIFEST_REL.to_string(),
                    ],
                    ttl: None,
                    change_ref: None,
                },
                t0(),
                ok_probe,
            )
            .unwrap();
        assert!(out.applied);
        assert_eq!(out.status.patches[0].manifest_keys, vec!["ui/shell_boot.js"]);
        assert_eq!(fs::read(assets_root.join("clients/web/dist/shell_boot.js")).unwrap(), next_shell_boot);
        assert_eq!(fs::read(assets_root.join("clients/web/dist/shell.html")).unwrap(), next_shell_html);
        let applied_m = read_manifest(&assets_root);
        assert_eq!(applied_m.assets["ui/shell_boot.js"].sha256, sha256_hex(next_shell_boot));
        assert!(!applied_m.assets.contains_key("ui/shell.html"));
        assert_eq!(
            out.status.active_sha256.as_deref(),
            Some(crate::ui_assets::compute_ui_assets_dir_sha256(&assets_root).unwrap().as_str())
        );

        // A second core-UI patch also emitting clients/web/dist/shell.html conflicts on AssetFile (not
        // ManifestKey); once sb-1 reverts, the CSS patch + shell.html applies cleanly.
        let css_dir = tmp.path().join("css");
        let css_shell_html = b"<!doctype html><meta name=\"v\" content=\"3\">\n";
        write_repo_tree(
            &css_dir,
            &[
                ("clients/web/dist/shell_boot.js", base_shell_boot),
                ("clients/web/components/button.css", b".btn{padding:8px}\n"),
                ("clients/web/dist/shell.html", css_shell_html),
                ("clients/web/shell/dist/direct_store_boot.js", base_direct_boot),
                ("clients/web/shell/dist/direct_store_transport.js", base_direct_transport),
                ("clients/web/shell/dist/store_http_client.js", base_store_http),
                ("clients/web/shell/dist/webmcp_server.js", base_webmcp),
            ],
        );
        let mut css_with_shell =
            css_patch("css-2", "r1", &css_dir, "clients/web/components/button.css", 1);
        css_with_shell.asset_paths.push("clients/web/dist/shell.html".to_string());
        css_with_shell.changed_paths.push("clients/web/dist/shell.html".to_string());
        let Err(OverlayError::Conflict(conflict)) =
            stack.apply_at(css_with_shell.clone(), t0(), ok_probe)
        else {
            panic!("expected AssetFile conflict on clients/web/dist/shell.html");
        };
        assert!(conflict
            .items
            .iter()
            .any(|i| i.kind == ConflictKind::AssetFile && i.path == "clients/web/dist/shell.html"));
        assert!(!conflict.items.iter().any(|i| i.kind == ConflictKind::ManifestKey));

        assert!(stack.revert("sb-1", ok_probe).unwrap().reverted);
        assert_eq!(fs::read(assets_root.join("clients/web/dist/shell_boot.js")).unwrap(), base_shell_boot);
        assert_eq!(fs::read(assets_root.join("clients/web/dist/shell.html")).unwrap(), base_shell_html);
        assert_eq!(
            read_manifest(&assets_root).assets["ui/shell_boot.js"],
            base_m.assets["ui/shell_boot.js"]
        );

        assert!(stack.apply_at(css_with_shell, t0(), ok_probe).unwrap().applied);
        assert_eq!(fs::read(assets_root.join("clients/web/dist/shell.html")).unwrap(), css_shell_html);
        assert!(!read_manifest(&assets_root).assets.contains_key("ui/shell.html"));

        // Patching top-level clients/web/shell/direct_store_transport.ts -> clients/web/shell/dist/direct_store_transport.js
        // updates asset_manifest.json, passes verify_asset_manifest, and reconciles cleanly.
        let mod_dir = tmp.path().join("shell-mod");
        write_repo_tree(
            &mod_dir,
            &[
                ("clients/web/dist/shell_boot.js", base_shell_boot),
                ("clients/web/dist/shell.html", base_shell_html),
                ("clients/web/shell/dist/direct_store_boot.js", base_direct_boot),
                ("clients/web/shell/dist/direct_store_transport.js", next_direct_transport),
                ("clients/web/shell/dist/store_http_client.js", base_store_http),
                ("clients/web/shell/dist/webmcp_server.js", base_webmcp),
            ],
        );
        let mod_out = stack
            .apply_at(
                OverlayPatch {
                    id: "shell-mod-1".to_string(),
                    base_rev: "r1".to_string(),
                    verified: true,
                    verification_receipt: "ui-fast:shell-mod-1:ok".to_string(),
                    source_files: vec![PatchSourceFile::new(
                        "clients/web/shell/direct_store_transport.ts",
                        3,
                        1,
                    )],
                    changed_paths: vec![
                        "clients/web/shell/direct_store_transport.ts".to_string(),
                        "clients/web/shell/dist/direct_store_transport.js".to_string(),
                        ASSET_MANIFEST_REL.to_string(),
                    ],
                    assets_dir: mod_dir.clone(),
                    asset_paths: vec![
                        "clients/web/shell/dist/direct_store_transport.js".to_string(),
                        ASSET_MANIFEST_REL.to_string(),
                    ],
                    ttl: None,
                    change_ref: None,
                },
                t0(),
                ok_probe,
            )
            .unwrap();
        assert!(mod_out.applied);
        assert_eq!(
            mod_out.status.patches.iter().find(|p| p.id == "shell-mod-1").unwrap().manifest_keys,
            vec!["ui/shell/direct_store_transport.js"]
        );
        assert_eq!(
            fs::read(assets_root.join("clients/web/shell/dist/direct_store_transport.js")).unwrap(),
            next_direct_transport
        );
        crate::ui_assets::verify_asset_manifest(&assets_root).unwrap();
        assert_eq!(
            mod_out.status.active_sha256.as_deref(),
            Some(crate::ui_assets::compute_ui_assets_dir_sha256(&assets_root).unwrap().as_str())
        );

        // Reconciling onto a new base that absorbs direct_store_transport.js peels shell-mod-1,
        // retains css-2, and passes verify_asset_manifest.
        let rec = stack.reconcile_at("r2", &mod_dir, t0(), ok_probe).unwrap();
        assert_eq!(rec.peeled, vec!["shell-mod-1"]);
        assert_eq!(rec.retained, vec!["css-2"]);
        crate::ui_assets::verify_asset_manifest(&assets_root).unwrap();

        // Symlinked clients/web/shell, clients/web/shell/dist, and clients/web/shell/dist/x.js fail closed on set_base.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = tmp.path().join("outside-ov");
            write_file(&outside, "x.js", b"export const x=1;\n");

            let s_file = tmp.path().join("ov-sym-file");
            write_repo_tree(&s_file, &[]);
            fs::create_dir_all(s_file.join("clients/web/shell/dist")).unwrap();
            symlink(outside.join("x.js"), s_file.join("clients/web/shell/dist/x.js")).unwrap();
            let st_file = UiOverlayStack::new(tmp.path().join("ov1/ui-assets")).unwrap();
            assert!(matches!(
                st_file.set_base("r1", &s_file, ok_probe),
                Err(OverlayError::PathConfinement { .. })
            ));

            let s_dist = tmp.path().join("ov-sym-dist");
            write_repo_tree(&s_dist, &[]);
            fs::create_dir_all(s_dist.join("clients/web/shell")).unwrap();
            symlink(&outside, s_dist.join("clients/web/shell/dist")).unwrap();
            let st_dist = UiOverlayStack::new(tmp.path().join("ov2/ui-assets")).unwrap();
            assert!(matches!(
                st_dist.set_base("r1", &s_dist, ok_probe),
                Err(OverlayError::PathConfinement { .. })
            ));

            let s_shell = tmp.path().join("ov-sym-shell");
            write_repo_tree(&s_shell, &[]);
            symlink(&outside, s_shell.join("clients/web/shell")).unwrap();
            let st_shell = UiOverlayStack::new(tmp.path().join("ov3/ui-assets")).unwrap();
            assert!(matches!(
                st_shell.set_base("r1", &s_shell, ok_probe),
                Err(OverlayError::PathConfinement { .. })
            ));
        }
    }
}
