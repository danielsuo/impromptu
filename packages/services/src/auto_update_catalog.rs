//! Unified Update Catalog (`UpdateCatalogSnapshot`), [`BuildInfo`], dual-mode
//! ([`SourceCheckoutDetector`] vs. Ed25519-verified [`ReleaseArtifactDetector`])
//! detection, and idempotent `system_update_status` Store node synchronization
//! (`specs/self-update-and-hot-reload.md` §3.1–3.3, §5.2, §9 `U2`).

use super::{
    build_version, parse_canonical_semver, sanitize_version_text, validate_release_url,
    validate_version_channel, validate_version_token, UpdateCandidate, UpdateDetector,
    UpdateFuture, VersionUpdateState, MAX_VERSION_SUMMARY_CHARS,
};
use crate::local_io::child::scrub_std_child_env;
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::validate_plugin_name;
use impromptu_core::redact::redact_secrets;
use impromptu_core::state::{
    Caller, CommitError, CommitMeta, CommitOp, Precondition, StoreBackend, StoreBackendExt,
};
use reqwest::header::{HeaderValue, ACCEPT, ETAG, IF_NONE_MATCH, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Wire schema version for [`UpdateCatalogSnapshot`].
pub const UPDATE_CATALOG_SCHEMA_VERSION: u32 = 1;
/// Wire schema version for signed [`ReleaseManifest`] payloads.
pub const RELEASE_MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Singleton Store node ID storing the sanitized [`UpdateCatalogSnapshot`].
pub const SYSTEM_UPDATE_STATUS_NODE_ID: &str = "system_update_status";
/// Tag applied to the [`SYSTEM_UPDATE_STATUS_NODE_ID`] Store node.
pub const SYSTEM_UPDATE_STATUS_TAG: &str = "system_update_status";
/// Maximum detailed pending changes retained in a server update status payload.
pub const MAX_PENDING_CHANGES: usize = 20;
/// Maximum grouped area count buckets retained in a server update status payload.
pub const MAX_PENDING_AREA_COUNTS: usize = 16;
/// Maximum ASCII byte length of a pending-change area label.
pub const MAX_PENDING_AREA_LEN: usize = 24;
/// Maximum pending commits/revisions scanned to compute grouped area counts.
pub const MAX_PENDING_CHANGE_SCAN: usize = 200;

const MAX_RELEASE_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_RELEASE_TARGETS: usize = 32;
const MAX_CATALOG_PACKAGES: usize = 256;
const MAX_KEY_ID_LEN: usize = 64;
const MAX_GIT_SHA_LEN: usize = 64;
const MAX_DIGEST_LEN: usize = 64;
const MAX_DIRTY_FILE_HASH_BYTES: u64 = 4 * 1024 * 1024;
const RELEASE_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const RELEASE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const GIT_DELTA_CACHE_TTL: Duration = Duration::from_secs(60);
const GIT_DELTA_CACHE_MAX_ENTRIES: usize = 8;
const DEFAULT_CHANGE_AREA: &str = "Other";

// ---------------------------------------------------------------------------
// Unified Catalog Wire Types (deny_unknown_fields, deterministic ordering)
// ---------------------------------------------------------------------------

/// Compile-time / runtime identity of the currently executing binary & UI pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BuildInfo {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty_sha256: Option<String>,
    pub schema_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_bundle_digest: Option<String>,
}

impl Default for BuildInfo {
    fn default() -> Self {
        Self {
            version: build_version().to_string(),
            git_sha: option_env!("IMP_GIT_SHA")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            dirty_sha256: option_env!("IMP_DIRTY_SHA256")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            schema_version: 1,
            ui_bundle_digest: option_env!("IMP_UI_BUNDLE_DIGEST")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }
}

impl BuildInfo {
    /// Constructs [`BuildInfo`] from the active process version plus caller-supplied
    /// Store `schema_version` and optional `ui_bundle_digest`.
    pub fn current(schema_version: u64, ui_bundle_digest: Option<String>) -> Self {
        let mut info = Self {
            schema_version: schema_version.max(1),
            ..Self::default()
        };
        if let Some(d) = ui_bundle_digest.and_then(|s| sanitize_hex_or_token(&s, MAX_DIGEST_LEN)) {
            info.ui_bundle_digest = Some(d);
        }
        info
    }

    pub fn validate(&self) -> Result<(), String> {
        if parse_canonical_semver(&self.version).is_none() {
            return Err(format!(
                "BuildInfo.version '{}' is not canonical X.Y.Z semver",
                self.version
            ));
        }
        if self.schema_version == 0 {
            return Err("BuildInfo.schema_version must be >= 1".into());
        }
        if let Some(ref sha) = self.git_sha {
            if !is_valid_git_rev(sha) {
                return Err(format!("BuildInfo.git_sha '{sha}' is invalid"));
            }
        }
        if let Some(ref dirty) = self.dirty_sha256 {
            if !is_lower_hex(dirty, 64) {
                return Err("BuildInfo.dirty_sha256 must be 64 lowercase hex chars".into());
            }
        }
        if let Some(ref digest) = self.ui_bundle_digest {
            if sanitize_hex_or_token(digest, MAX_DIGEST_LEN).is_none() {
                return Err("BuildInfo.ui_bundle_digest is invalid".into());
            }
        }
        Ok(())
    }
}

/// Primary user-disruption tier for an available update (`specs/self-update-and-hot-reload.md` §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateInvasivenessTier {
    SeamlessUiReload,
    PackageSlotReload,
    InvasiveServerRestart,
}

/// Active detection/delivery mechanism (`SourceCheckout` vs. `ReleaseArtifact`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateSourceMode {
    SourceCheckout,
    ReleaseArtifact,
}

/// Specific source/artifact origin for server updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceUpdateKind {
    LocalDirty,
    LocalAhead,
    RemoteBehind,
    ReleaseManifest,
}

/// Active in-flight update execution summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveUpdateRun {
    pub run_id: String,
    pub stage: String,
    pub started_at_ms: i64,
}

/// Unified UI asset/bundle update status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiUpdateCatalogEntry {
    pub status: VersionUpdateState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_build_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_build_id: Option<String>,
    pub css_only: bool,
    pub staged: bool,
    pub can_apply: bool,
    pub invasiveness: UpdateInvasivenessTier,
}

impl Default for UiUpdateCatalogEntry {
    fn default() -> Self {
        Self {
            status: VersionUpdateState::UpToDate,
            loaded_build_id: None,
            available_build_id: None,
            css_only: false,
            staged: false,
            can_apply: false,
            invasiveness: UpdateInvasivenessTier::SeamlessUiReload,
        }
    }
}

/// Single pending revision/commit between the running build and target HEAD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingUpdateChange {
    pub id: String,
    pub summary: String,
    pub area: String,
}

/// Grouped count of pending changes sharing a deterministic area label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingChangeAreaCount {
    pub area: String,
    pub count: u32,
}

/// Bounded pending-change delta between the running build and target HEAD.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PendingChangeDelta {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_changes: Vec<PendingUpdateChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_pending_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub area_counts: Vec<PendingChangeAreaCount>,
}

/// Unified server/triad binary update status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerUpdateCatalogEntry {
    pub configured: bool,
    pub status: VersionUpdateState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<SourceUpdateKind>,
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_changes: Vec<PendingUpdateChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_pending_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub area_counts: Vec<PendingChangeAreaCount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    pub invasiveness: UpdateInvasivenessTier,
    pub active_turns: u32,
    pub can_check: bool,
    pub can_apply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
}

impl Default for ServerUpdateCatalogEntry {
    fn default() -> Self {
        Self {
            configured: false,
            status: VersionUpdateState::Unconfigured,
            current_version: Some(build_version().to_string()),
            current_rev: None,
            available_version: None,
            available_rev: None,
            source_kind: None,
            channel: "default".into(),
            summary: None,
            pending_changes: Vec::new(),
            total_pending_count: None,
            area_counts: Vec::new(),
            release_url: None,
            invasiveness: UpdateInvasivenessTier::InvasiveServerRestart,
            active_turns: 0,
            can_check: false,
            can_apply: false,
            disabled_reason: None,
        }
    }
}

/// Unified per-package update entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageUpdateCatalogEntry {
    pub name: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_version: Option<String>,
    pub status: VersionUpdateState,
    pub reload_tier: UpdateInvasivenessTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Single unified update catalog snapshot covering UI, packages, and server binaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateCatalogSnapshot {
    pub schema_version: u32,
    pub checked_at_ms: i64,
    pub mode: UpdateSourceMode,
    pub read_only: bool,
    pub build_info: BuildInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highest_tier: Option<UpdateInvasivenessTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run: Option<ActiveUpdateRun>,
    pub ui: UiUpdateCatalogEntry,
    pub server: ServerUpdateCatalogEntry,
    #[serde(default)]
    pub packages: Vec<PackageUpdateCatalogEntry>,
}

impl UpdateCatalogSnapshot {
    /// Recomputes `highest_tier` across UI, enabled packages, and server updates,
    /// and enforces `read_only` restrictions on `can_apply` / `can_check`.
    pub fn normalize(&mut self) {
        self.schema_version = UPDATE_CATALOG_SCHEMA_VERSION;
        if self.read_only {
            self.server.can_apply = false;
            self.server.can_check = false;
            self.ui.can_apply = false;
        }
        self.packages.sort_by(|a, b| a.name.cmp(&b.name));
        self.packages.truncate(MAX_CATALOG_PACKAGES);
        if let Some(sum) = self.server.summary.take() {
            self.server.summary = sanitize_version_text(&sum, MAX_VERSION_SUMMARY_CHARS);
        }
        if matches!(
            self.server.status,
            VersionUpdateState::UpdateAvailable | VersionUpdateState::Updating
        ) {
            normalize_pending_delta_fields(
                &mut self.server.pending_changes,
                &mut self.server.total_pending_count,
                &mut self.server.area_counts,
            );
        } else {
            self.server.pending_changes.clear();
            self.server.total_pending_count = None;
            self.server.area_counts.clear();
        }
        if let Some(reason) = self.server.disabled_reason.take() {
            self.server.disabled_reason =
                sanitize_version_text(&reason, MAX_VERSION_SUMMARY_CHARS);
        }
        if let Some(url) = self.server.release_url.take() {
            self.server.release_url = validate_release_url(&url).ok();
        }
        for pkg in &mut self.packages {
            if let Some(sum) = pkg.summary.take() {
                pkg.summary = sanitize_version_text(&sum, MAX_VERSION_SUMMARY_CHARS);
            }
            if !pkg.enabled {
                pkg.available_version = None;
                pkg.summary = None;
                pkg.status = VersionUpdateState::Unconfigured;
            }
        }
        let mut highest: Option<UpdateInvasivenessTier> = None;
        let mut bump = |tier: UpdateInvasivenessTier| {
            highest = Some(highest.map_or(tier, |cur| cur.max(tier)));
        };
        if self.ui.status == VersionUpdateState::UpdateAvailable {
            bump(self.ui.invasiveness);
        }
        for pkg in &self.packages {
            if pkg.enabled && pkg.status == VersionUpdateState::UpdateAvailable {
                bump(pkg.reload_tier);
            }
        }
        if self.server.status == VersionUpdateState::UpdateAvailable {
            bump(self.server.invasiveness);
        }
        self.highest_tier = highest;
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != UPDATE_CATALOG_SCHEMA_VERSION {
            return Err(format!(
                "unsupported UpdateCatalogSnapshot schema_version {} (expected {UPDATE_CATALOG_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.checked_at_ms < 0 {
            return Err("UpdateCatalogSnapshot.checked_at_ms must be non-negative".into());
        }
        self.build_info.validate()?;
        if self.packages.len() > MAX_CATALOG_PACKAGES {
            return Err(format!(
                "UpdateCatalogSnapshot.packages exceeds limit ({MAX_CATALOG_PACKAGES})"
            ));
        }
        validate_version_channel(&self.server.channel)?;
        if let Some(ref cur) = self.server.current_version {
            validate_version_token(cur)?;
        }
        if let Some(ref avail) = self.server.available_version {
            validate_version_token(avail)?;
        }
        if let Some(ref rev) = self.server.current_rev {
            validate_version_token(rev)?;
        }
        if let Some(ref rev) = self.server.available_rev {
            validate_version_token(rev)?;
        }
        if let Some(ref url) = self.server.release_url {
            validate_release_url(url)?;
        }
        validate_pending_delta_fields(
            &self.server.pending_changes,
            self.server.total_pending_count,
            &self.server.area_counts,
        )?;
        for pkg in &self.packages {
            validate_plugin_name(&pkg.name)?;
            if let Some(ref v) = pkg.version {
                validate_version_token(v)?;
            }
            if let Some(ref v) = pkg.available_version {
                validate_version_token(v)?;
            }
        }
        Ok(())
    }

    pub fn has_updates(&self) -> bool {
        self.highest_tier.is_some()
    }
}

// ---------------------------------------------------------------------------
// Pending-Change Delta Normalization, Area Classification & Git Range Helpers
// ---------------------------------------------------------------------------

/// Validates a short, bounded ASCII area label (e.g. `UI`, `Store`, `Flywheel`).
pub fn validate_change_area(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > MAX_PENDING_AREA_LEN {
        return Err(format!(
            "change area must be 1..={MAX_PENDING_AREA_LEN} ASCII bytes"
        ));
    }
    if !t.as_bytes()[0].is_ascii_alphanumeric()
        || t.contains("..")
        || !t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_' | b'/' | b'+'))
    {
        return Err("change area contains unsupported characters".into());
    }
    if redact_secrets(t) != t {
        return Err("change area must not contain secret material".into());
    }
    Ok(t.to_string())
}

fn sort_area_counts(counts: BTreeMap<String, u32>) -> Vec<PendingChangeAreaCount> {
    let mut out: Vec<PendingChangeAreaCount> = counts
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(area, count)| PendingChangeAreaCount { area, count })
        .collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.area.cmp(&b.area)));
    out.truncate(MAX_PENDING_AREA_COUNTS);
    out
}

/// Sanitizes, deduplicates, secret-scrubs, and bounds pending-change delta fields in place.
///
/// When `area_counts` is empty, counts are derived across all valid input entries before
/// truncating `pending_changes` to [`MAX_PENDING_CHANGES`].
pub fn normalize_pending_delta_fields(
    pending_changes: &mut Vec<PendingUpdateChange>,
    total_pending_count: &mut Option<u32>,
    area_counts: &mut Vec<PendingChangeAreaCount>,
) {
    let mut seen = BTreeSet::new();
    let mut cleaned = Vec::with_capacity(pending_changes.len().min(MAX_PENDING_CHANGE_SCAN));
    for item in pending_changes.drain(..) {
        let Ok(id) = validate_version_token(&item.id) else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(summary) = sanitize_version_text(&item.summary, MAX_VERSION_SUMMARY_CHARS) else {
            continue;
        };
        let area = validate_change_area(&item.area)
            .unwrap_or_else(|_| classify_change_area(&[], &summary).to_string());
        cleaned.push(PendingUpdateChange { id, summary, area });
    }

    let mut merged_areas: BTreeMap<String, u32> = BTreeMap::new();
    for bucket in area_counts.drain(..) {
        if bucket.count == 0 {
            continue;
        }
        if let Ok(area) = validate_change_area(&bucket.area) {
            let entry = merged_areas.entry(area).or_insert(0);
            *entry = entry.saturating_add(bucket.count);
        }
    }
    if merged_areas.is_empty() && !cleaned.is_empty() {
        for item in &cleaned {
            let entry = merged_areas.entry(item.area.clone()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    let cleaned_len = u32::try_from(cleaned.len()).unwrap_or(u32::MAX);
    let effective_total = total_pending_count.unwrap_or(0).max(cleaned_len);
    cleaned.truncate(MAX_PENDING_CHANGES);
    *pending_changes = cleaned;
    if effective_total == 0 {
        *total_pending_count = None;
        area_counts.clear();
    } else {
        *total_pending_count = Some(effective_total);
        *area_counts = sort_area_counts(merged_areas);
    }
}

/// Builds a normalized, bounded [`PendingChangeDelta`] from newest-first pending changes.
pub fn build_pending_change_delta(
    mut pending_changes: Vec<PendingUpdateChange>,
    mut total_pending_count: Option<u32>,
) -> PendingChangeDelta {
    let mut area_counts = Vec::new();
    normalize_pending_delta_fields(&mut pending_changes, &mut total_pending_count, &mut area_counts);
    PendingChangeDelta {
        pending_changes,
        total_pending_count,
        area_counts,
    }
}

fn validate_pending_delta_fields(
    pending_changes: &[PendingUpdateChange],
    total_pending_count: Option<u32>,
    area_counts: &[PendingChangeAreaCount],
) -> Result<(), String> {
    if pending_changes.len() > MAX_PENDING_CHANGES {
        return Err(format!(
            "server.pending_changes exceeds limit ({MAX_PENDING_CHANGES})"
        ));
    }
    for item in pending_changes {
        validate_version_token(&item.id)?;
        validate_change_area(&item.area)?;
        if item.summary.trim().is_empty()
            || item.summary.chars().count() > MAX_VERSION_SUMMARY_CHARS
            || item.summary.chars().any(char::is_control)
        {
            return Err("server.pending_changes entry has invalid summary".into());
        }
    }
    if area_counts.len() > MAX_PENDING_AREA_COUNTS {
        return Err(format!(
            "server.area_counts exceeds limit ({MAX_PENDING_AREA_COUNTS})"
        ));
    }
    for bucket in area_counts {
        validate_change_area(&bucket.area)?;
        if bucket.count == 0 {
            return Err("server.area_counts entry count must be >= 1".into());
        }
    }
    if let Some(total) = total_pending_count {
        if (total as usize) < pending_changes.len() {
            return Err(
                "server.total_pending_count must be >= server.pending_changes.len()".into(),
            );
        }
    }
    Ok(())
}

/// Maps a single repository-relative path to a concise OSS area label, if recognized.
pub fn classify_change_path_area(path: &str) -> Option<&'static str> {
    let p = path.trim().trim_start_matches("./").trim_start_matches('/');
    if p.is_empty() {
        return None;
    }
    let low = p.to_ascii_lowercase();
    if low.starts_with("packages/tasks/") {
        return Some("Tasks");
    }
    if low.starts_with("packages/flywheel/") {
        return Some("Flywheel");
    }
    if low.starts_with("packages/cos/") {
        return Some("CoS");
    }
    if low.starts_with("packages/store/")
        || low.starts_with("packages/store_http/")
        || low.starts_with("packages/postgres_store/")
    {
        return Some("Store");
    }
    if low.starts_with("packages/swarm/") {
        let file = low.rsplit('/').next().unwrap_or("");
        if file.contains("brief") {
            return Some("Brief");
        }
        return Some("Swarm");
    }
    if low.starts_with("packages/workbench/")
        || low.starts_with("packages/views/")
        || low.starts_with("clients/web/")
    {
        return Some("UI");
    }
    if low.starts_with("packages/agents/")
        || low.starts_with("packages/turn/")
        || low.starts_with("agents/")
    {
        return Some("Agents");
    }
    if low.starts_with("packages/services/")
        || low.starts_with("packages/imp/")
        || low.starts_with("imp/")
        || low.starts_with("clients/mobile/push-relay/")
    {
        return Some("Server");
    }
    if low.starts_with("packages/") {
        return Some("Packages");
    }
    if low.starts_with("clients/mobile/") {
        return Some("Mobile");
    }
    if low.starts_with("core/") {
        return Some("Core");
    }
    if low.starts_with("specs/")
        || low.starts_with("docs/")
        || (!low.contains('/') && (low.ends_with(".md") || low == "license"))
    {
        return Some("Docs");
    }
    if low.starts_with("skills/") {
        return Some("Skills");
    }
    if low.starts_with(".github/")
        || low.starts_with("tools/")
        || low == "install.sh"
    {
        return Some("CI");
    }
    None
}

fn is_generated_dist_path(path: &str) -> bool {
    path.split('/').any(|seg| seg == "dist")
}

fn match_area_token(tok: &str) -> Option<&'static str> {
    match tok {
        "ui" | "ux" | "workbench" | "views" | "view" | "theme" | "css" | "frontend"
        | "staticuihost" | "topbar" | "settings" => Some("UI"),
        "task" | "tasks" | "pipeline" => Some("Tasks"),
        "brief" | "inbox" => Some("Brief"),
        "flywheel" => Some("Flywheel"),
        "store" | "sqlite" | "postgres" | "storage" | "state" => Some("Store"),
        "cos" => Some("CoS"),
        "swarm" | "chat" | "thread" | "threads" => Some("Swarm"),
        "agent" | "agents" | "turn" | "turns" | "runtime" | "runtimes" => Some("Agents"),
        "mobile" | "ios" | "android" | "swift" | "testflight" | "ota" => Some("Mobile"),
        "core" | "kernel" => Some("Core"),
        "server" | "services" | "service" | "imp" | "upgrade" | "supervise" | "cli" => {
            Some("Server")
        }
        "doc" | "docs" | "spec" | "specs" | "specification" | "readme" | "architecture" => {
            Some("Docs")
        }
        "skill" | "skills" => Some("Skills"),
        "ci" | "gha" | "build" | "release" | "install" | "installer" | "verifier"
        | "verifiers" | "deploy" | "eval" | "oss" => Some("CI"),
        "pkg" | "pkgs" | "package" | "packages" | "plugin" | "plugins" | "mcp" | "github"
        | "shell" | "telemetry" | "knowledge" | "diff" | "cron" | "feedback" => Some("Packages"),
        _ => None,
    }
}

/// Derives a crisp, deterministic area label from touched repo-relative paths (preferred)
/// or from a commit/revision subject prefix and keywords.
pub fn classify_change_area(paths: &[&str], summary: &str) -> &'static str {
    let has_non_dist = paths
        .iter()
        .any(|p| !p.trim().is_empty() && !is_generated_dist_path(p));
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for path in paths {
        if has_non_dist && is_generated_dist_path(path) {
            continue;
        }
        if let Some(area) = classify_change_path_area(path) {
            *counts.entry(area).or_insert(0) += 1;
        }
    }
    if let Some((best, _)) = counts
        .into_iter()
        .max_by(|(a_name, a_cnt), (b_name, b_cnt)| {
            a_cnt.cmp(b_cnt).then_with(|| b_name.cmp(a_name))
        })
    {
        return best;
    }

    let low = summary.trim().to_ascii_lowercase();
    // Check explicit leading prefix (e.g. `tasks/ui: ...`, `feat(store): ...`, `[ui] ...`).
    if let Some((prefix, _)) = low.split_once(':') {
        if prefix.len() <= 40 {
            for tok in prefix.split(|c: char| !c.is_ascii_alphanumeric()) {
                if let Some(area) = match_area_token(tok) {
                    return area;
                }
            }
        }
    }
    if let Some(rest) = low.strip_prefix('[') {
        if let Some((tag, _)) = rest.split_once(']') {
            for tok in tag.split(|c: char| !c.is_ascii_alphanumeric()) {
                if let Some(area) = match_area_token(tok) {
                    return area;
                }
            }
        }
    }
    let words: Vec<&str> = low
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    for tok in &words {
        if let Some(area) = match_area_token(tok) {
            return area;
        }
    }
    DEFAULT_CHANGE_AREA
}

/// Inserts non-empty [`PendingChangeDelta`] fields into an [`UpdateCandidate::metadata`] JSON object.
pub fn insert_pending_delta_metadata(
    metadata: &mut serde_json::Value,
    delta: &PendingChangeDelta,
) {
    if delta.pending_changes.is_empty()
        && delta.total_pending_count.is_none()
        && delta.area_counts.is_empty()
    {
        return;
    }
    if !metadata.is_object() {
        *metadata = serde_json::Value::Object(serde_json::Map::new());
    }
    let Some(map) = metadata.as_object_mut() else {
        return;
    };
    if !delta.pending_changes.is_empty() {
        if let Ok(v) = serde_json::to_value(&delta.pending_changes) {
            map.insert("pending_changes".into(), v);
        }
    }
    if let Some(total) = delta.total_pending_count {
        map.insert("total_pending_count".into(), serde_json::Value::from(total));
    }
    if !delta.area_counts.is_empty() {
        if let Ok(v) = serde_json::to_value(&delta.area_counts) {
            map.insert("area_counts".into(), v);
        }
    }
}

/// Builds [`UpdateCandidate::metadata`] preserving revision/version pairs and bounded delta
/// fields from an [`super::UpdateStatus`].
pub fn candidate_metadata_from_status(st: &super::UpdateStatus) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (key, val) in [
        ("current_version", st.current.as_deref()),
        ("available_version", st.latest.as_deref()),
        ("current_rev", st.current_rev.as_deref()),
        ("available_rev", st.available_rev.as_deref()),
    ] {
        if let Some(tok) = val.and_then(|v| validate_version_token(v).ok()) {
            map.insert(key.into(), serde_json::Value::String(tok));
        }
    }
    let mut out = if map.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::Value::Object(map)
    };
    let delta = PendingChangeDelta {
        pending_changes: st.pending_changes.clone(),
        total_pending_count: st.total_pending_count,
        area_counts: st.area_counts.clone(),
    };
    insert_pending_delta_metadata(&mut out, &delta);
    out
}

/// Extracts and normalizes optional pending-change delta fields from [`UpdateCandidate::metadata`].
pub fn extract_pending_delta_from_metadata(metadata: &serde_json::Value) -> PendingChangeDelta {
    let Some(map) = metadata.as_object() else {
        return PendingChangeDelta::default();
    };
    let mut pending_changes: Vec<PendingUpdateChange> =
        match map.get("pending_changes").and_then(serde_json::Value::as_array) {
            Some(arr) => arr
                .iter()
                .filter_map(|v| serde_json::from_value::<PendingUpdateChange>(v.clone()).ok())
                .collect(),
            None => Vec::new(),
        };
    let mut total_pending_count = map
        .get("total_pending_count")
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| u32::try_from(n).ok());
    let mut area_counts: Vec<PendingChangeAreaCount> =
        match map.get("area_counts").and_then(serde_json::Value::as_array) {
            Some(arr) => arr
                .iter()
                .filter_map(|v| serde_json::from_value::<PendingChangeAreaCount>(v.clone()).ok())
                .collect(),
            None => Vec::new(),
        };
    normalize_pending_delta_fields(&mut pending_changes, &mut total_pending_count, &mut area_counts);
    PendingChangeDelta {
        pending_changes,
        total_pending_count,
        area_counts,
    }
}

/// Parses `git log --name-only --format=%x1e%h%x1f%s` output into classified pending changes.
pub fn parse_git_change_log(raw: &str) -> Vec<PendingUpdateChange> {
    let mut out = Vec::new();
    for rec in raw.split('\x1e') {
        let trimmed = rec.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut lines = trimmed.lines();
        let Some(header) = lines.next() else {
            continue;
        };
        let Some((id_raw, subject_raw)) = header.split_once('\x1f') else {
            continue;
        };
        let id = id_raw.trim();
        let summary = subject_raw.trim();
        if id.is_empty() || summary.is_empty() {
            continue;
        }
        let paths: Vec<&str> = lines
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let area = classify_change_area(&paths, summary).to_string();
        out.push(PendingUpdateChange {
            id: id.to_string(),
            summary: summary.to_string(),
            area,
        });
    }
    out
}

type GitDeltaCacheKey = (PathBuf, String, String);
type GitDeltaCache = Mutex<Vec<(GitDeltaCacheKey, Instant, PendingChangeDelta)>>;

fn git_delta_cache() -> &'static GitDeltaCache {
    static CACHE: OnceLock<GitDeltaCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

pub(super) fn git_delta_log_args(range: &str) -> [String; 5] {
    [
        "log".into(),
        format!("--max-count={MAX_PENDING_CHANGE_SCAN}"),
        "--name-only".into(),
        "--format=%x1e%h%x1f%s".into(),
        range.to_string(),
    ]
}

fn collect_git_pending_delta(repo: &Path, from_rev: &str, to_rev: &str) -> PendingChangeDelta {
    let from = from_rev.trim();
    let to = to_rev.trim();
    if !is_valid_git_rev(from) || !is_valid_git_rev(to) || git_sha_matches(from, to) {
        return PendingChangeDelta::default();
    }
    let key = (repo.to_path_buf(), from.to_string(), to.to_string());
    let now = Instant::now();
    {
        let mut guard = lock_or_recover(git_delta_cache());
        guard.retain(|(_, ts, _)| now.saturating_duration_since(*ts) < GIT_DELTA_CACHE_TTL);
        if let Some((_, _, cached)) = guard.iter().find(|(k, _, _)| k == &key) {
            return cached.clone();
        }
    }
    let range = format!("{from}..{to}");
    let total = git_output(repo, &["rev-list", "--count", &range])
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let log_args = git_delta_log_args(&range);
    let log_refs: Vec<&str> = log_args.iter().map(String::as_str).collect();
    let changes = git_output(repo, &log_refs)
        .map(|raw| parse_git_change_log(&raw))
        .unwrap_or_else(|_| Vec::new());
    let delta = build_pending_change_delta(changes, total);
    if delta.total_pending_count.is_some() {
        let mut guard = lock_or_recover(git_delta_cache());
        guard.retain(|(k, ts, _)| {
            k != &key && now.saturating_duration_since(*ts) < GIT_DELTA_CACHE_TTL
        });
        if guard.len() >= GIT_DELTA_CACHE_MAX_ENTRIES {
            guard.remove(0);
        }
        guard.push((key, Instant::now(), delta.clone()));
    }
    delta
}

// ---------------------------------------------------------------------------
// Signed Release Manifest & Pure-Rust RFC 8032 Ed25519 Verification
// ---------------------------------------------------------------------------

/// Per-target release binary archive metadata inside [`ReleaseManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseArtifactTarget {
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
}

/// Ed25519-signed release manifest (`specs/self-update-and-hot-reload.md` §3.2, §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    pub schema_version: u32,
    pub server_version: String,
    pub min_compatible_schema: u64,
    pub targets: BTreeMap<String, ReleaseArtifactTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_bundle_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_bundle_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    pub key_id: String,
    pub signature: String,
}

/// Validated release artifact evaluation output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseManifestEvaluation {
    pub target_triple: String,
    pub target: ReleaseArtifactTarget,
    pub update_available: bool,
    pub ui_update_available: bool,
}

impl ReleaseManifest {
    /// Canonical deterministic JSON bytes covered by the Ed25519 `signature`.
    /// Fields are sorted lexicographically and `targets` is a `BTreeMap`.
    pub fn canonical_signing_payload(&self) -> Result<Vec<u8>, String> {
        #[derive(Serialize)]
        struct UnsignedView<'a> {
            key_id: &'a str,
            min_compatible_schema: u64,
            #[serde(skip_serializing_if = "Option::is_none")]
            release_url: Option<&'a str>,
            schema_version: u32,
            server_version: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            summary: Option<&'a str>,
            targets: &'a BTreeMap<String, ReleaseArtifactTarget>,
            #[serde(skip_serializing_if = "Option::is_none")]
            ui_bundle_digest: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            ui_bundle_version: Option<&'a str>,
        }
        let view = UnsignedView {
            key_id: &self.key_id,
            min_compatible_schema: self.min_compatible_schema,
            release_url: self.release_url.as_deref(),
            schema_version: self.schema_version,
            server_version: &self.server_version,
            summary: self.summary.as_deref(),
            targets: &self.targets,
            ui_bundle_digest: self.ui_bundle_digest.as_deref(),
            ui_bundle_version: self.ui_bundle_version.as_deref(),
        };
        serde_json::to_vec(&view).map_err(|e| format!("serialize release signing payload: {e}"))
    }

    /// Fail-closed structural, Ed25519 cryptographic, checksum, anti-downgrade, and URL check.
    pub fn verify_and_evaluate(
        &self,
        trusted_keys: &BTreeMap<String, String>,
        current_build: &BuildInfo,
        target_triple: &str,
        allow_loopback_http: bool,
    ) -> Result<ReleaseManifestEvaluation, String> {
        if self.schema_version != RELEASE_MANIFEST_SCHEMA_VERSION {
            return Err(format!(
                "unsupported release manifest schema_version {} (expected {RELEASE_MANIFEST_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        current_build.validate()?;
        let cur_tuple = parse_semver_tuple_u64(&current_build.version).ok_or_else(|| {
            format!("running BuildInfo.version '{}' is not canonical semver", current_build.version)
        })?;
        let manifest_ver = parse_canonical_semver(&self.server_version).ok_or_else(|| {
            format!(
                "release manifest server_version '{}' is not canonical X.Y.Z semver",
                self.server_version
            )
        })?;
        let manifest_tuple = parse_semver_tuple_u64(manifest_ver)
            .ok_or_else(|| "invalid release manifest server_version".to_string())?;

        if !is_valid_key_id(&self.key_id) {
            return Err(format!("invalid release manifest key_id '{}'", self.key_id));
        }
        let pub_hex = trusted_keys.get(&self.key_id).ok_or_else(|| {
            format!(
                "untrusted release manifest key_id '{}' (not in pinned trusted_keys)",
                self.key_id
            )
        })?;

        // Verify Ed25519 signature BEFORE trusting any payload claims other than key_id.
        let payload = self.canonical_signing_payload()?;
        verify_ed25519_hex(pub_hex, &payload, &self.signature)?;

        // Anti-downgrade check: fail closed if manifest version < running version.
        if manifest_tuple < cur_tuple {
            return Err(format!(
                "release manifest server_version '{}' is older than running '{}' (downgrade rejected)",
                self.server_version, current_build.version
            ));
        }
        if self.min_compatible_schema == 0 || self.min_compatible_schema > current_build.schema_version {
            return Err(format!(
                "release manifest min_compatible_schema {} is incompatible with current schema_version {}",
                self.min_compatible_schema, current_build.schema_version
            ));
        }
        if let Some(ref url) = self.release_url {
            validate_artifact_url(url, allow_loopback_http)?;
        }
        if let Some(ref ui_ver) = self.ui_bundle_version {
            validate_version_token(ui_ver)?;
        }
        if let Some(ref ui_dig) = self.ui_bundle_digest {
            if sanitize_hex_or_token(ui_dig, MAX_DIGEST_LEN).is_none() {
                return Err("release manifest ui_bundle_digest is invalid".into());
            }
        }
        if self.targets.is_empty() || self.targets.len() > MAX_RELEASE_TARGETS {
            return Err(format!(
                "release manifest target count {} out of range 1..={MAX_RELEASE_TARGETS}",
                self.targets.len()
            ));
        }
        for (triple, tgt) in &self.targets {
            validate_target_triple(triple)?;
            validate_artifact_target(triple, tgt, allow_loopback_http)?;
        }
        let target = self
            .targets
            .get(target_triple)
            .ok_or_else(|| {
                format!("release manifest does not include artifact target '{target_triple}'")
            })?
            .clone();

        let update_available = manifest_tuple > cur_tuple;
        let ui_update_available = self
            .ui_bundle_digest
            .as_ref()
            .is_some_and(|d| current_build.ui_bundle_digest.as_ref() != Some(d));

        Ok(ReleaseManifestEvaluation {
            target_triple: target_triple.to_string(),
            target,
            update_available,
            ui_update_available,
        })
    }
}

/// Signs `manifest` in place using a 32-byte Ed25519 secret seed (64 hex chars)
/// and returns the 64-hex lowercase verifying public key.
pub fn sign_release_manifest(
    manifest: &mut ReleaseManifest,
    secret_seed_hex: &str,
    key_id: impl Into<String>,
) -> Result<String, String> {
    let kid = key_id.into();
    if !is_valid_key_id(&kid) {
        return Err(format!("invalid release manifest key_id '{kid}'"));
    }
    let seed = parse_hex_32(secret_seed_hex, "Ed25519 signing seed")?;
    let pub_bytes = ed25519_public_key_from_seed(&seed);
    manifest.key_id = kid;
    manifest.signature.clear();
    let payload = manifest.canonical_signing_payload()?;
    let sig = ed25519_sign_seed(&seed, &payload);
    manifest.signature = hex::encode(sig);
    Ok(hex::encode(pub_bytes))
}

/// Verifies downloaded artifact `bytes` against a 64-hex SHA-256 checksum and byte length.
pub fn verify_release_artifact_bytes(
    bytes: &[u8],
    expected_sha256: &str,
    expected_bytes: u64,
) -> Result<(), String> {
    if !is_lower_hex(expected_sha256, 64) {
        return Err("artifact sha256 must be 64 lowercase hex chars".into());
    }
    if bytes.len() as u64 != expected_bytes {
        return Err(format!(
            "artifact byte size mismatch: got {}, expected {expected_bytes}",
            bytes.len()
        ));
    }
    let actual = sha256_hex_bytes(bytes);
    if actual != expected_sha256 {
        return Err(format!(
            "artifact sha256 mismatch: got {actual}, expected {expected_sha256}"
        ));
    }
    Ok(())
}

/// Returns the canonical target triple string for the current compile target.
pub fn current_release_target_triple() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

/// RFC 8410 DER SubjectPublicKeyInfo prefix for Ed25519 (OID `1.3.101.112`, 12 bytes + 32-byte key).
pub const ED25519_SPKI_DER_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
/// Exact byte length of a raw Ed25519 `SHA256SUMS.sig` file (`specs/cloud.md` §2.2).
pub const ED25519_SIGNATURE_BYTES: usize = 64;
/// Maximum accepted size of a release `SHA256SUMS` manifest (256 KiB).
pub const MAX_SHA256SUMS_BYTES: usize = 256 * 1024;
/// Maximum accepted size of a pinned Ed25519 SPKI PEM file (8 KiB).
pub const MAX_SIGNING_PUBKEY_BYTES: u64 = 8 * 1024;
const MAX_RELEASE_REDIRECTS: usize = 5;
const PEM_PUBKEY_BEGIN: &str = "-----BEGIN PUBLIC KEY-----";
const PEM_PUBKEY_END: &str = "-----END PUBLIC KEY-----";

/// Parses a strict RFC 8410 Ed25519 SPKI PEM public key (44-byte DER, OID `1.3.101.112`).
///
/// Fails closed on unprovisioned placeholder files, multiple PEM blocks, trailing garbage,
/// or non-Ed25519 keys (`INV-CLOUD-02`).
pub fn parse_ed25519_spki_pem(pem: &str) -> Result<[u8; 32], String> {
    use base64::Engine as _;
    let mut in_block = false;
    let mut saw_end = false;
    let mut b64 = String::new();
    for raw_line in pem.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        if !in_block && !saw_end {
            if line == PEM_PUBKEY_BEGIN {
                in_block = true;
                continue;
            }
            if line.starts_with('#') {
                continue;
            }
            return Err("signing public key contains unexpected content before PEM header".into());
        }
        if in_block {
            if line == PEM_PUBKEY_END {
                in_block = false;
                saw_end = true;
                continue;
            }
            if line.starts_with("-----") {
                return Err("signing public key contains nested or malformed PEM marker".into());
            }
            b64.push_str(line.trim());
            continue;
        }
        return Err("signing public key contains unexpected trailing content after PEM block".into());
    }
    if !saw_end {
        return Err(
            "signing public key is unprovisioned or missing RFC 8410 Ed25519 SPKI PEM block".into(),
        );
    }
    let der = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|_| "signing public key PEM contains invalid base64".to_string())?;
    if der.len() != 44 || !der.starts_with(&ED25519_SPKI_DER_PREFIX) {
        return Err(
            "signing public key is not a 44-byte RFC 8410 Ed25519 SPKI DER key (OID 1.3.101.112)"
                .into(),
        );
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&der[12..44]);
    Ok(out)
}

/// Encodes a 32-byte Ed25519 public key as a canonical 3-line RFC 8410 SPKI PEM string.
pub fn encode_ed25519_spki_pem(pub_key: &[u8; 32]) -> String {
    use base64::Engine as _;
    let mut der = [0u8; 44];
    der[..12].copy_from_slice(&ED25519_SPKI_DER_PREFIX);
    der[12..].copy_from_slice(pub_key);
    let encoded = base64::engine::general_purpose::STANDARD.encode(der);
    format!("{PEM_PUBKEY_BEGIN}\n{encoded}\n{PEM_PUBKEY_END}\n")
}

/// Loads and validates a pinned RFC 8410 Ed25519 SPKI PEM file, rejecting symlinks and oversized files.
pub fn load_ed25519_spki_pubkey(path: &Path) -> Result<[u8; 32], String> {
    use std::io::Read as _;
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("missing signing public key '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "signing public key '{}' must be a regular non-symlink file",
            path.display()
        ));
    }
    if meta.len() > MAX_SIGNING_PUBKEY_BYTES {
        return Err(format!(
            "signing public key '{}' exceeds {MAX_SIGNING_PUBKEY_BYTES} bytes",
            path.display()
        ));
    }
    let file = fs::File::open(path)
        .map_err(|e| format!("failed opening signing public key '{}': {e}", path.display()))?;
    let mut buf = Vec::new();
    file.take(MAX_SIGNING_PUBKEY_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed reading signing public key '{}': {e}", path.display()))?;
    if buf.len() as u64 > MAX_SIGNING_PUBKEY_BYTES {
        return Err(format!(
            "signing public key '{}' exceeds {MAX_SIGNING_PUBKEY_BYTES} bytes",
            path.display()
        ));
    }
    let text = std::str::from_utf8(&buf)
        .map_err(|_| format!("signing public key '{}' is not valid UTF-8", path.display()))?;
    parse_ed25519_spki_pem(text)
}

/// Validates a release tag matching `^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$`.
pub fn validate_release_tag(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(format!("invalid release tag '{raw}': must be 1..=64 bytes"));
    }
    let rest = trimmed
        .strip_prefix('v')
        .ok_or_else(|| format!("invalid release tag '{raw}': must start with 'v'"))?;
    let (core, pre) = match rest.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (rest, None),
    };
    let mut parts = core.split('.');
    let (Some(maj), Some(min), Some(pat), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!("invalid release tag '{raw}': expected vMAJOR.MINOR.PATCH"));
    };
    for part in [maj, min, pat] {
        if part.is_empty()
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!("invalid release tag '{raw}': malformed numeric segment"));
        }
    }
    if let Some(pre_str) = pre {
        for ident in pre_str.split('.') {
            if ident.is_empty()
                || !ident
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return Err(format!("invalid release tag '{raw}': malformed prerelease"));
            }
        }
    }
    Ok(trimmed.to_string())
}

/// Returns the canonical `.github/workflows/release.yml` Rust target triple for this host.
pub fn current_release_archive_triple() -> Result<&'static str, String> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => Ok("x86_64-unknown-linux-gnu"),
        ("aarch64", "linux") => Ok("aarch64-unknown-linux-gnu"),
        ("x86_64", "macos") => Ok("x86_64-apple-darwin"),
        ("aarch64", "macos") => Ok("aarch64-apple-darwin"),
        (arch, os) => Err(format!("unsupported release archive target '{arch}-{os}'")),
    }
}

/// Validates `tag` and `target_triple` and formats `imp-<tag>-<target_triple>.tar.gz`.
pub fn release_archive_filename(tag: &str, target_triple: &str) -> Result<String, String> {
    let clean_tag = validate_release_tag(tag)?;
    let triple = target_triple.trim();
    if triple.is_empty()
        || triple.len() > 64
        || !triple
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Err(format!("invalid release target triple '{target_triple}'"));
    }
    Ok(format!("imp-{clean_tag}-{triple}.tar.gz"))
}

/// Validates a `[upgrade].release_base_url` (strict `https://`, no credentials/query/fragment,
/// no private/loopback host unless `allow_loopback_http` is explicitly enabled) and strips trailing `/`.
pub fn validate_release_base_url(raw: &str, allow_loopback_http: bool) -> Result<String, String> {
    let url = validate_artifact_url(raw, allow_loopback_http)?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err("release_base_url must not contain query parameters or fragments".into());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// Verifies a raw 64-byte Ed25519 `SHA256SUMS.sig` against `pub_key` and `sha256sums` (`INV-CLOUD-02`).
pub fn verify_sha256sums_ed25519(
    pub_key: &[u8; 32],
    sha256sums: &[u8],
    sig: &[u8],
) -> Result<(), String> {
    if sha256sums.is_empty() {
        return Err("SHA256SUMS is empty".into());
    }
    if sha256sums.len() > MAX_SHA256SUMS_BYTES {
        return Err(format!(
            "SHA256SUMS exceeds {MAX_SHA256SUMS_BYTES} byte limit"
        ));
    }
    let sig_arr: &[u8; ED25519_SIGNATURE_BYTES] = sig.try_into().map_err(|_| {
        format!(
            "SHA256SUMS.sig must be {ED25519_SIGNATURE_BYTES} raw Ed25519 bytes (got {})",
            sig.len()
        )
    })?;
    ed25519_verify(pub_key, sha256sums, sig_arr)
        .map_err(|e| format!("Ed25519 signature verification failed for SHA256SUMS: {e}"))
}

/// Strictly extracts the unique 64-lowercase-hex SHA-256 digest for `archive_name` from a
/// verified `SHA256SUMS` file (rejecting malformed lines, missing entries, and duplicates).
pub fn extract_sha256sums_entry(sha256sums: &[u8], archive_name: &str) -> Result<String, String> {
    if archive_name.is_empty()
        || archive_name.contains('/')
        || archive_name.contains('\\')
        || archive_name.chars().any(char::is_control)
    {
        return Err(format!("invalid archive filename '{archive_name}'"));
    }
    let text = std::str::from_utf8(sha256sums)
        .map_err(|_| "SHA256SUMS is not valid UTF-8".to_string())?;
    let mut found: Option<String> = None;
    for (idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let bytes = line.as_bytes();
        if bytes.len() < 67 || bytes[64] != b' ' || !matches!(bytes[65], b' ' | b'*') {
            return Err(format!("malformed SHA256SUMS entry on line {}", idx + 1));
        }
        let digest = &line[..64];
        let name = &line[66..];
        if !is_lower_hex(digest, 64) || name.is_empty() || name.chars().any(char::is_control) {
            return Err(format!("malformed SHA256SUMS entry on line {}", idx + 1));
        }
        if name == archive_name {
            if found.is_some() {
                return Err(format!("duplicate SHA256SUMS entry for '{archive_name}'"));
            }
            found = Some(digest.to_string());
        }
    }
    found.ok_or_else(|| format!("missing SHA256SUMS entry for '{archive_name}'"))
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Parameters for streaming, Ed25519- + SHA-256-verified release archive download (`INV-CLOUD-02`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseDownloadSpec {
    pub release_base_url: String,
    pub tag: String,
    pub target_triple: String,
    pub signing_pubkey_path: PathBuf,
    pub max_archive_bytes: u64,
    pub allow_loopback_http: bool,
    pub timeout: Duration,
}

/// Verified release tarball written atomically (`0600`) to disk after streaming SHA-256 check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedReleaseArchive {
    pub archive_name: String,
    pub archive_path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
    pub tag: String,
    pub target_triple: String,
}

fn validate_release_redirect_url(url: &Url) -> Result<(), String> {
    let raw = url.as_str();
    if raw.len() > 4096 || raw.contains('\\') {
        return Err("redirect URL is oversized or contains backslash".into());
    }
    if url.scheme() != "https" {
        return Err("redirect URL must stay on strict https://".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("redirect URL must not contain embedded credentials".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "redirect URL is missing a host".to_string())?;
    if url.port_or_known_default().is_none_or(|p| p == 0) {
        return Err("redirect URL port must be non-zero".into());
    }
    if crate::plugin_setup::is_blocked_probe_host(host) {
        return Err("redirect URL host must not be loopback, private, or internal".into());
    }
    Ok(())
}

fn build_release_download_client(
    base_url: &str,
    allow_loopback_http: bool,
    timeout: Duration,
) -> Result<reqwest::Client, String> {
    let parsed = Url::parse(base_url).map_err(|_| "invalid release_base_url".to_string())?;
    let is_loopback_http = allow_loopback_http
        && parsed.scheme() == "http"
        && parsed.host_str().is_some_and(is_loopback_host);
    let mut builder = reqwest::Client::builder()
        .connect_timeout(timeout.min(RELEASE_CONNECT_TIMEOUT))
        .timeout(timeout);
    if is_loopback_http {
        builder = builder.no_proxy().redirect(Policy::none());
    } else {
        let policy = Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_RELEASE_REDIRECTS {
                return attempt.error("too many release download redirects");
            }
            if let Err(err) = validate_release_redirect_url(attempt.url()) {
                return attempt.error(format!("blocked release download redirect: {err}"));
            }
            attempt.follow()
        });
        builder = builder.https_only(true).redirect(policy);
    }
    builder
        .build()
        .map_err(|e| format!("failed building release download HTTP client: {e}"))
}

async fn fetch_release_small_asset(
    client: &reqwest::Client,
    url: &str,
    label: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let resp = client
        .get(url)
        .header(USER_AGENT, format!("impromptu/{}", build_version()))
        .send()
        .await
        .map_err(|e| format!("failed fetching {label}: {e}"))?;
    if resp.status() != StatusCode::OK {
        return Err(format!(
            "fetching {label} returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    read_bounded_bytes(resp, max_bytes)
        .await
        .map_err(|e| format!("failed reading {label}: {e}"))
}

/// Fetches `SHA256SUMS` + `SHA256SUMS.sig`, verifies the raw 64-byte Ed25519 signature against
/// the pinned RFC 8410 SPKI public key **before** reading `SHA256SUMS` or fetching the tarball,
/// then streams `imp-<tag>-<triple>.tar.gz` directly to disk while computing SHA-256 in bounded
/// memory (`specs/cloud.md` §2.2, §5.5, `INV-CLOUD-02`).
pub async fn download_and_verify_release_archive(
    spec: &ReleaseDownloadSpec,
    dest_dir: &Path,
) -> Result<VerifiedReleaseArchive, String> {
    use tokio::io::AsyncWriteExt as _;

    if spec.max_archive_bytes == 0 {
        return Err("max_archive_bytes must be > 0".into());
    }
    let base = validate_release_base_url(&spec.release_base_url, spec.allow_loopback_http)?;
    let tag = validate_release_tag(&spec.tag)?;
    let archive_name = release_archive_filename(&tag, &spec.target_triple)?;
    let pub_key = load_ed25519_spki_pubkey(&spec.signing_pubkey_path)?;
    let client = build_release_download_client(&base, spec.allow_loopback_http, spec.timeout)?;

    let dl_prefix = format!("{base}/download/{tag}");
    let sums = fetch_release_small_asset(
        &client,
        &format!("{dl_prefix}/SHA256SUMS"),
        "SHA256SUMS",
        MAX_SHA256SUMS_BYTES,
    )
    .await?;
    let sig = fetch_release_small_asset(
        &client,
        &format!("{dl_prefix}/SHA256SUMS.sig"),
        "SHA256SUMS.sig",
        ED25519_SIGNATURE_BYTES,
    )
    .await?;

    // Verify Ed25519 signature BEFORE parsing SHA256SUMS or requesting the archive.
    verify_sha256sums_ed25519(&pub_key, &sums, &sig)?;
    let expected_sha256 = extract_sha256sums_entry(&sums, &archive_name)?;

    let mut resp = client
        .get(format!("{dl_prefix}/{archive_name}"))
        .header(USER_AGENT, format!("impromptu/{}", build_version()))
        .send()
        .await
        .map_err(|e| format!("failed fetching release archive '{archive_name}': {e}"))?;
    if resp.status() != StatusCode::OK {
        return Err(format!(
            "fetching release archive '{archive_name}' returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    if resp
        .content_length()
        .is_some_and(|len| len > spec.max_archive_bytes)
    {
        return Err(format!(
            "release archive '{archive_name}' exceeds max_archive_bytes ({})",
            spec.max_archive_bytes
        ));
    }

    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("failed creating download dir '{}': {e}", dest_dir.display()))?;
    static DL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = DL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = dest_dir.join(format!(".{archive_name}.part.{}.{seq}", std::process::id()));
    let final_path = dest_dir.join(&archive_name);
    let mut open_opts = tokio::fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    open_opts.mode(0o600);
    let mut out = open_opts
        .open(&tmp_path)
        .await
        .map_err(|e| format!("failed creating temp archive '{}': {e}", tmp_path.display()))?;

    let stream_res: Result<(u64, String), String> = (async {
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("failed streaming release archive '{archive_name}': {e}"))?
        {
            total = total
                .checked_add(chunk.len() as u64)
                .filter(|&n| n <= spec.max_archive_bytes)
                .ok_or_else(|| {
                    format!(
                        "release archive '{archive_name}' exceeds max_archive_bytes ({})",
                        spec.max_archive_bytes
                    )
                })?;
            hasher.update(&chunk);
            out.write_all(&chunk)
                .await
                .map_err(|e| format!("failed writing temp archive: {e}"))?;
        }
        if total == 0 {
            return Err(format!("release archive '{archive_name}' is empty"));
        }
        out.flush()
            .await
            .map_err(|e| format!("failed flushing temp archive: {e}"))?;
        out.sync_all()
            .await
            .map_err(|e| format!("failed syncing temp archive: {e}"))?;
        Ok((total, hex::encode(hasher.finalize())))
    })
    .await;
    drop(out);

    let (bytes, actual_sha256) = match stream_res {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
    };
    if !ct_eq_bytes(actual_sha256.as_bytes(), expected_sha256.as_bytes()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "release archive '{archive_name}' SHA-256 mismatch: got {actual_sha256}, expected {expected_sha256}"
        ));
    }
    if let Err(e) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed finalizing verified archive '{}': {e}",
            final_path.display()
        ));
    }
    Ok(VerifiedReleaseArchive {
        archive_name,
        archive_path: final_path,
        sha256: actual_sha256,
        bytes,
        tag,
        target_triple: spec.target_triple.trim().to_string(),
    })
}

// ---------------------------------------------------------------------------
// Dual-Mode Detectors: SourceCheckoutDetector & ReleaseArtifactDetector
// ---------------------------------------------------------------------------

/// Offline-capable detector for local source checkouts (`UpdateSourceMode::SourceCheckout`).
///
/// Compares running [`BuildInfo`] against local git `HEAD`, dirty working-tree server inputs,
/// optional remote ref (`origin/<branch>`), and UI asset digest without requiring network access.
#[derive(Debug, Clone)]
pub struct SourceCheckoutDetector {
    pub repo: PathBuf,
    pub build_info: BuildInfo,
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub ui_digest_override: Option<String>,
    pub ui_css_only_override: Option<bool>,
    pub active_turns: u32,
    pub can_apply: bool,
}

impl SourceCheckoutDetector {
    pub fn new(repo: PathBuf, build_info: BuildInfo) -> Self {
        Self {
            repo,
            build_info,
            remote: None,
            branch: None,
            ui_digest_override: None,
            ui_css_only_override: None,
            active_turns: 0,
            can_apply: true,
        }
    }

    pub fn with_remote(mut self, remote: impl Into<String>, branch: Option<String>) -> Self {
        let r = remote.into().trim().to_string();
        self.remote = (!r.is_empty()).then_some(r);
        self.branch = branch.map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
        self
    }

    /// Probes the source checkout synchronously and returns a normalized [`UpdateCatalogSnapshot`].
    pub fn probe_catalog_sync(&self, checked_at_ms: i64) -> Result<UpdateCatalogSnapshot, String> {
        self.build_info.validate()?;
        validate_source_checkout_config(self.remote.as_deref(), self.branch.as_deref())?;
        let head_sha = git_output(&self.repo, &["rev-parse", "HEAD"])?;
        let head_short: String = head_sha.chars().take(12).collect();

        let status_porcelain = git_output(&self.repo, &["status", "--porcelain=v1", "-z"])?;
        let dirty_paths = parse_porcelain_z(&status_porcelain);
        let (server_dirty, ui_dirty, ui_css_only_dirty) =
            partition_dirty_paths(&self.repo, &dirty_paths)?;

        let mut server_status = VersionUpdateState::UpToDate;
        let mut source_kind = None;
        let mut available_rev = Some(head_short.clone());
        let mut summary = None;
        let mut pending_delta = PendingChangeDelta::default();

        let ahead_commit = self
            .build_info
            .git_sha
            .as_deref()
            .is_some_and(|running| !git_sha_matches(running, &head_sha));

        if ahead_commit {
            server_status = VersionUpdateState::UpdateAvailable;
            source_kind = Some(SourceUpdateKind::LocalAhead);
            summary = git_output(&self.repo, &["log", "-1", "--oneline", &head_sha]).ok();
            if let Some(running) = self.build_info.git_sha.as_deref() {
                pending_delta = collect_git_pending_delta(&self.repo, running, &head_sha);
            }
        } else if let Some(ref remote) = self.remote {
            if let Some(remote_sha) = probe_git_remote_sha(&self.repo, remote, self.branch.as_deref())? {
                if !git_sha_matches(&head_sha, &remote_sha) {
                    server_status = VersionUpdateState::UpdateAvailable;
                    source_kind = Some(SourceUpdateKind::RemoteBehind);
                    let short_remote: String = remote_sha.chars().take(12).collect();
                    available_rev = Some(short_remote.clone());
                    summary = git_output(&self.repo, &["log", "-1", "--oneline", &remote_sha])
                        .ok()
                        .or_else(|| Some(format!("Remote commit {short_remote} available")));
                    pending_delta = collect_git_pending_delta(&self.repo, &head_sha, &remote_sha);
                }
            }
        }

        if server_status != VersionUpdateState::UpdateAvailable
            && server_dirty != self.build_info.dirty_sha256
        {
            server_status = VersionUpdateState::UpdateAvailable;
            source_kind = Some(SourceUpdateKind::LocalDirty);
            if let Some(ref d) = server_dirty {
                let short_d: String = d.chars().take(12).collect();
                available_rev = Some(format!("{head_short}-dirty-{short_d}"));
                summary = Some("Local workspace changes ready to rebuild".into());
            } else {
                available_rev = Some(format!("{head_short}-clean"));
                summary = Some("Workspace cleaned since running dirty build; rebuild available".into());
            }
        }

        let probe_ui_digest = self
            .ui_digest_override
            .clone()
            .or(ui_dirty)
            .or_else(|| read_repo_ui_manifest_hash(&self.repo));
        let ui_changed = probe_ui_digest.is_some()
            && probe_ui_digest != self.build_info.ui_bundle_digest;
        let css_only = self.ui_css_only_override.unwrap_or(ui_css_only_dirty);

        let ui_entry = UiUpdateCatalogEntry {
            status: if ui_changed {
                VersionUpdateState::UpdateAvailable
            } else {
                VersionUpdateState::UpToDate
            },
            loaded_build_id: self.build_info.ui_bundle_digest.clone(),
            available_build_id: if ui_changed {
                probe_ui_digest
            } else {
                self.build_info.ui_bundle_digest.clone()
            },
            css_only: ui_changed && css_only,
            staged: ui_changed,
            can_apply: ui_changed,
            invasiveness: UpdateInvasivenessTier::SeamlessUiReload,
        };

        let mut snap = UpdateCatalogSnapshot {
            schema_version: UPDATE_CATALOG_SCHEMA_VERSION,
            checked_at_ms,
            mode: UpdateSourceMode::SourceCheckout,
            read_only: false,
            build_info: self.build_info.clone(),
            highest_tier: None,
            active_run: None,
            ui: ui_entry,
            server: ServerUpdateCatalogEntry {
                configured: true,
                status: server_status,
                current_version: Some(self.build_info.version.clone()),
                current_rev: self
                    .build_info
                    .git_sha
                    .as_deref()
                    .map(|s| s.chars().take(12).collect())
                    .or(Some(head_short)),
                available_version: if server_status == VersionUpdateState::UpdateAvailable {
                    Some(self.build_info.version.clone())
                } else {
                    None
                },
                available_rev: if server_status == VersionUpdateState::UpdateAvailable {
                    available_rev
                } else {
                    None
                },
                source_kind,
                channel: "git".into(),
                summary,
                pending_changes: pending_delta.pending_changes,
                total_pending_count: pending_delta.total_pending_count,
                area_counts: pending_delta.area_counts,
                release_url: None,
                invasiveness: UpdateInvasivenessTier::InvasiveServerRestart,
                active_turns: self.active_turns,
                can_check: true,
                can_apply: self.can_apply,
                disabled_reason: None,
            },
            packages: Vec::new(),
        };
        snap.normalize();
        Ok(snap)
    }
}

impl UpdateDetector for SourceCheckoutDetector {
    fn kind(&self) -> &'static str {
        "source_checkout"
    }

    fn channel(&self) -> &'static str {
        "git"
    }

    fn current_version(&self) -> Option<&str> {
        Some(&self.build_info.version)
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            let det = self.clone();
            let now_ms = current_unix_ms();
            let snap = tokio::task::spawn_blocking(move || det.probe_catalog_sync(now_ms))
                .await
                .map_err(|e| format!("source checkout probe failed: {e}"))??;
            if snap.server.status != VersionUpdateState::UpdateAvailable {
                return Ok(None);
            }
            let target_rev = snap
                .server
                .available_rev
                .clone()
                .unwrap_or_else(|| self.build_info.version.clone());
            Ok(Some(UpdateCandidate {
                source: "git".into(),
                current_rev: snap.server.current_rev.clone(),
                target_rev,
                summary: snap.server.summary.clone(),
                metadata: serde_json::to_value(&snap)
                    .map_err(|e| format!("serialize update catalog: {e}"))?,
            }))
        })
    }

    fn probe_catalog(
        &self,
        checked_at_ms: i64,
    ) -> UpdateFuture<'_, Result<Option<UpdateCatalogSnapshot>, String>> {
        Box::pin(async move {
            let det = self.clone();
            let snap = tokio::task::spawn_blocking(move || det.probe_catalog_sync(checked_at_ms))
                .await
                .map_err(|e| format!("source checkout probe failed: {e}"))??;
            Ok(Some(snap))
        })
    }
}

#[derive(Debug, Clone)]
struct CachedReleaseManifest {
    etag: Option<HeaderValue>,
    manifest: ReleaseManifest,
}

/// Fail-closed detector for Ed25519-signed release manifests (`UpdateSourceMode::ReleaseArtifact`).
pub struct ReleaseArtifactDetector {
    manifest_url: Result<Url, String>,
    trusted_keys: BTreeMap<String, String>,
    build_info: BuildInfo,
    target_triple: String,
    allow_loopback_http: bool,
    timeout: Duration,
    client: OnceLock<reqwest::Client>,
    cache: Mutex<Option<CachedReleaseManifest>>,
}

impl ReleaseArtifactDetector {
    pub fn new(
        manifest_url: &str,
        trusted_keys: BTreeMap<String, String>,
        build_info: BuildInfo,
    ) -> Result<Self, String> {
        Self::with_options(
            manifest_url,
            trusted_keys,
            build_info,
            current_release_target_triple(),
            false,
        )
    }

    pub fn with_options(
        manifest_url: &str,
        trusted_keys: BTreeMap<String, String>,
        build_info: BuildInfo,
        target_triple: impl Into<String>,
        allow_loopback_http: bool,
    ) -> Result<Self, String> {
        validate_trusted_keys(&trusted_keys)?;
        build_info.validate()?;
        let triple = target_triple.into();
        validate_target_triple(&triple)?;
        let url = validate_artifact_url(manifest_url, allow_loopback_http)?;
        Ok(Self {
            manifest_url: Ok(url),
            trusted_keys,
            build_info,
            target_triple: triple,
            allow_loopback_http,
            timeout: RELEASE_FETCH_TIMEOUT,
            client: OnceLock::new(),
            cache: Mutex::new(None),
        })
    }

    pub(super) fn from_config(
        manifest_url: &str,
        trusted_keys: BTreeMap<String, String>,
        build_info: BuildInfo,
        target_triple: Option<&str>,
    ) -> Self {
        let triple = target_triple
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(current_release_target_triple, str::to_string);
        match Self::with_options(manifest_url, trusted_keys.clone(), build_info.clone(), triple.clone(), false) {
            Ok(det) => det,
            Err(err) => Self {
                manifest_url: Err(err),
                trusted_keys,
                build_info,
                target_triple: triple,
                allow_loopback_http: false,
                timeout: RELEASE_FETCH_TIMEOUT,
                client: OnceLock::new(),
                cache: Mutex::new(None),
            },
        }
    }

    /// Parses, verifies Ed25519 + checksum + anti-downgrade fail-closed on raw JSON bytes,
    /// and projects into [`UpdateCatalogSnapshot`].
    pub fn evaluate_manifest_bytes(
        &self,
        body: &[u8],
        checked_at_ms: i64,
    ) -> Result<UpdateCatalogSnapshot, String> {
        if body.len() > MAX_RELEASE_MANIFEST_BYTES {
            return Err(format!(
                "release manifest exceeds {MAX_RELEASE_MANIFEST_BYTES} byte limit"
            ));
        }
        let manifest: ReleaseManifest = serde_json::from_slice(body)
            .map_err(|e| format!("invalid release manifest JSON: {e}"))?;
        self.evaluate_manifest(&manifest, checked_at_ms)
    }

    /// Verifies an already-parsed [`ReleaseManifest`] fail-closed and projects into [`UpdateCatalogSnapshot`].
    pub fn evaluate_manifest(
        &self,
        manifest: &ReleaseManifest,
        checked_at_ms: i64,
    ) -> Result<UpdateCatalogSnapshot, String> {
        let eval = manifest.verify_and_evaluate(
            &self.trusted_keys,
            &self.build_info,
            &self.target_triple,
            self.allow_loopback_http,
        )?;
        let server_status = if eval.update_available {
            VersionUpdateState::UpdateAvailable
        } else {
            VersionUpdateState::UpToDate
        };
        let ui_status = if eval.ui_update_available {
            VersionUpdateState::UpdateAvailable
        } else {
            VersionUpdateState::UpToDate
        };
        let mut snap = UpdateCatalogSnapshot {
            schema_version: UPDATE_CATALOG_SCHEMA_VERSION,
            checked_at_ms,
            mode: UpdateSourceMode::ReleaseArtifact,
            read_only: false,
            build_info: self.build_info.clone(),
            highest_tier: None,
            active_run: None,
            ui: UiUpdateCatalogEntry {
                status: ui_status,
                loaded_build_id: self.build_info.ui_bundle_digest.clone(),
                available_build_id: manifest.ui_bundle_digest.clone(),
                css_only: false,
                staged: false,
                can_apply: eval.ui_update_available,
                invasiveness: UpdateInvasivenessTier::SeamlessUiReload,
            },
            server: ServerUpdateCatalogEntry {
                configured: true,
                status: server_status,
                current_version: Some(self.build_info.version.clone()),
                current_rev: Some(self.build_info.version.clone()),
                available_version: if eval.update_available {
                    Some(manifest.server_version.clone())
                } else {
                    None
                },
                available_rev: if eval.update_available {
                    Some(manifest.server_version.clone())
                } else {
                    None
                },
                source_kind: eval
                    .update_available
                    .then_some(SourceUpdateKind::ReleaseManifest),
                channel: "release".into(),
                summary: manifest.summary.clone(),
                pending_changes: Vec::new(),
                total_pending_count: None,
                area_counts: Vec::new(),
                release_url: manifest.release_url.clone(),
                invasiveness: UpdateInvasivenessTier::InvasiveServerRestart,
                active_turns: 0,
                can_check: true,
                can_apply: eval.update_available,
                disabled_reason: None,
            },
            packages: Vec::new(),
        };
        snap.normalize();
        Ok(snap)
    }

    fn http_client(&self, url: &Url) -> Result<&reqwest::Client, String> {
        if let Some(c) = self.client.get() {
            return Ok(c);
        }
        let loopback = url.scheme() == "http" && url.host_str().is_some_and(is_loopback_host);
        let mut builder = reqwest::Client::builder()
            .connect_timeout(self.timeout.min(RELEASE_CONNECT_TIMEOUT))
            .timeout(self.timeout)
            .redirect(Policy::none());
        builder = if loopback {
            builder.no_proxy()
        } else {
            builder.https_only(true)
        };
        let built = builder
            .build()
            .map_err(|e| format!("failed building release manifest HTTP client: {e}"))?;
        Ok(self.client.get_or_init(|| built))
    }

    /// Fetches and verifies the signed release manifest over HTTPS (or loopback HTTP if opted in).
    pub async fn probe_catalog(&self) -> Result<UpdateCatalogSnapshot, String> {
        self.probe_catalog_at(current_unix_ms()).await
    }

    /// Fetches and verifies the signed release manifest, stamping `checked_at_ms`.
    pub async fn probe_catalog_at(&self, checked_at_ms: i64) -> Result<UpdateCatalogSnapshot, String> {
        validate_trusted_keys(&self.trusted_keys)?;
        let url = self.manifest_url.as_ref().map_err(Clone::clone)?;
        let client = self.http_client(url)?;
        let prior_etag = lock_or_recover(&self.cache)
            .as_ref()
            .and_then(|c| c.etag.clone());
        let mut req = client
            .get(url.clone())
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, format!("impromptu/{}", self.build_info.version));
        if let Some(etag) = prior_etag.as_ref() {
            req = req.header(IF_NONE_MATCH, etag);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("release manifest fetch failed: {e}"))?;
        let now_ms = checked_at_ms.max(0);
        match resp.status() {
            StatusCode::NOT_MODIFIED => {
                if prior_etag.is_none() {
                    return Err("release manifest returned HTTP 304 without prior ETag".into());
                }
                let cached = lock_or_recover(&self.cache)
                    .as_ref()
                    .map(|c| c.manifest.clone())
                    .ok_or_else(|| "release manifest returned HTTP 304 without cache".to_string())?;
                self.evaluate_manifest(&cached, now_ms)
            }
            StatusCode::OK => {
                let etag = resp.headers().get(ETAG).cloned();
                let bytes = read_bounded_bytes(resp, MAX_RELEASE_MANIFEST_BYTES).await?;
                let manifest: ReleaseManifest = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("invalid release manifest JSON: {e}"))?;
                let snap = self.evaluate_manifest(&manifest, now_ms)?;
                *lock_or_recover(&self.cache) = Some(CachedReleaseManifest { etag, manifest });
                Ok(snap)
            }
            status => Err(format!(
                "release manifest endpoint returned HTTP {}",
                status.as_u16()
            )),
        }
    }
}

impl UpdateDetector for ReleaseArtifactDetector {
    fn kind(&self) -> &'static str {
        "release_artifact"
    }

    fn channel(&self) -> &'static str {
        "release"
    }

    fn current_version(&self) -> Option<&str> {
        Some(&self.build_info.version)
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            let snap = self.probe_catalog().await?;
            if snap.server.status != VersionUpdateState::UpdateAvailable {
                return Ok(None);
            }
            let target_rev = snap
                .server
                .available_version
                .clone()
                .unwrap_or_else(|| self.build_info.version.clone());
            Ok(Some(UpdateCandidate {
                source: "release".into(),
                current_rev: Some(self.build_info.version.clone()),
                target_rev,
                summary: snap.server.summary.clone(),
                metadata: serde_json::to_value(&snap)
                    .map_err(|e| format!("serialize update catalog: {e}"))?,
            }))
        })
    }

    fn probe_catalog(
        &self,
        checked_at_ms: i64,
    ) -> UpdateFuture<'_, Result<Option<UpdateCatalogSnapshot>, String>> {
        Box::pin(async move {
            let snap = self.probe_catalog_at(checked_at_ms).await?;
            Ok(Some(snap))
        })
    }
}

// ---------------------------------------------------------------------------
// Store Node Sync (`system_update_status`)
// ---------------------------------------------------------------------------

/// Persists `snapshot` onto the singleton `system_update_status` Store node idempotently
/// using `Precondition::NodeVersion`. Preserves `existing.owner` on live updates and retries
/// once on `CommitError::PreconditionFailed`. Returns `Ok(true)` if committed, `Ok(false)` if unchanged.
pub fn sync_update_catalog_to_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    snapshot: &UpdateCatalogSnapshot,
) -> Result<bool, String> {
    let mut normalized = snapshot.clone();
    normalized.normalize();
    normalized.validate()?;

    let body = serde_json::to_value(&normalized)
        .map_err(|e| format!("serialize UpdateCatalogSnapshot: {e}"))?;
    let expected_tags = vec![
        "system".to_string(),
        SYSTEM_UPDATE_STATUS_TAG.to_string(),
    ];

    for attempt in 0..2 {
        let existing = store
            .node_get(SYSTEM_UPDATE_STATUS_NODE_ID)
            .map_err(|e| format!("read {SYSTEM_UPDATE_STATUS_NODE_ID}: {e}"))?;

        if let Some(ref node) = existing {
            if !node.deleted && node.body == body && node.tags == expected_tags {
                return Ok(false);
            }
        }

        let expected_ver = existing.as_ref().map_or(0, |n| n.version);
        let owner = existing
            .as_ref()
            .filter(|n| !n.deleted)
            .map_or_else(|| caller.principal.clone(), |n| n.owner.clone());
        match store.commit_with_meta(
            &caller.principal,
            &[Precondition::NodeVersion {
                id: SYSTEM_UPDATE_STATUS_NODE_ID.to_string(),
                expected: expected_ver,
            }],
            &[CommitOp::PutNode {
                id: Some(SYSTEM_UPDATE_STATUS_NODE_ID.to_string()),
                tags: expected_tags.clone(),
                owner,
                body: body.clone(),
            }],
            &CommitMeta::default(),
        ) {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) if attempt == 0 => continue,
            Err(e) => return Err(format!("commit {SYSTEM_UPDATE_STATUS_NODE_ID}: {e}")),
        }
    }
    unreachable!("loop always returns on attempt 1")
}

/// Reads and deserializes the persisted [`UpdateCatalogSnapshot`] from `system_update_status`,
/// returning `Ok(None)` if missing or deleted.
pub fn read_update_catalog_from_store(
    store: &dyn StoreBackend,
) -> Result<Option<UpdateCatalogSnapshot>, String> {
    let Some(node) = store
        .node_get(SYSTEM_UPDATE_STATUS_NODE_ID)
        .map_err(|e| format!("read {SYSTEM_UPDATE_STATUS_NODE_ID}: {e}"))?
    else {
        return Ok(None);
    };
    if node.deleted {
        return Ok(None);
    }
    let snap: UpdateCatalogSnapshot = serde_json::from_value(node.body)
        .map_err(|e| format!("invalid {SYSTEM_UPDATE_STATUS_NODE_ID} body: {e}"))?;
    snap.validate()?;
    Ok(Some(snap))
}

/// Parameters for [`build_catalog_snapshot_from_probe`].
pub struct CatalogProbeInput<'a> {
    pub detector_channel: Option<&'a str>,
    pub probed: bool,
    pub candidate: Option<&'a UpdateCandidate>,
    pub build_info: BuildInfo,
    pub packages: Vec<PackageUpdateCatalogEntry>,
    pub checked_at_ms: i64,
    pub read_only: bool,
}

/// Projects an [`UpgradeConfig`] + optional probed [`UpdateCandidate`] into a normalized
/// [`UpdateCatalogSnapshot`] suitable for `upgrade.check` / `upgrade.status` and Store sync.
pub fn build_catalog_snapshot_from_probe(
    cfg: &super::UpgradeConfig,
    input: CatalogProbeInput<'_>,
) -> UpdateCatalogSnapshot {
    let CatalogProbeInput {
        detector_channel,
        probed,
        candidate,
        build_info,
        packages,
        checked_at_ms,
        read_only,
    } = input;
    if let Some(cand) = candidate {
        if let Ok(mut embedded) = serde_json::from_value::<UpdateCatalogSnapshot>(cand.metadata.clone()) {
            embedded.checked_at_ms = checked_at_ms.max(0);
            embedded.read_only = read_only;
            embedded.build_info = build_info;
            if !packages.is_empty() {
                embedded.packages = packages;
            }
            embedded.normalize();
            return embedded;
        }
    }

    let is_release_mode = matches!(
        cfg.detector.as_ref(),
        Some(super::DetectorConfig::GithubRelease { .. })
    );
    let mode = if is_release_mode {
        UpdateSourceMode::ReleaseArtifact
    } else {
        UpdateSourceMode::SourceCheckout
    };
    let configured = cfg.enabled && detector_channel.is_some();
    let server_status = if candidate.is_some() {
        VersionUpdateState::UpdateAvailable
    } else if !configured {
        VersionUpdateState::Unconfigured
    } else if probed {
        VersionUpdateState::UpToDate
    } else {
        VersionUpdateState::Unknown
    };
    let can_apply = cfg.enabled && super::build_updater(cfg).is_some();
    let release_url = candidate.and_then(|c| {
        c.metadata
            .get("release_url")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    });
    let meta_token = |key: &str| {
        candidate.and_then(|c| {
            c.metadata
                .get(key)
                .and_then(serde_json::Value::as_str)
                .and_then(|v| validate_version_token(v).ok())
        })
    };
    let delta = candidate
        .map(|c| extract_pending_delta_from_metadata(&c.metadata))
        .unwrap_or_default();
    let channel = detector_channel
        .and_then(|c| validate_version_channel(c).ok())
        .unwrap_or_else(|| "default".to_string());

    let mut snap = UpdateCatalogSnapshot {
        schema_version: UPDATE_CATALOG_SCHEMA_VERSION,
        checked_at_ms: checked_at_ms.max(0),
        mode,
        read_only,
        build_info: build_info.clone(),
        highest_tier: None,
        active_run: None,
        ui: UiUpdateCatalogEntry {
            status: VersionUpdateState::UpToDate,
            loaded_build_id: build_info.ui_bundle_digest.clone(),
            available_build_id: build_info.ui_bundle_digest.clone(),
            css_only: false,
            staged: false,
            can_apply: false,
            invasiveness: UpdateInvasivenessTier::SeamlessUiReload,
        },
        server: ServerUpdateCatalogEntry {
            configured,
            status: server_status,
            current_version: meta_token("current_version")
                .or_else(|| Some(build_info.version.clone())),
            current_rev: meta_token("current_rev")
                .or_else(|| candidate.and_then(|c| c.current_rev.clone()))
                .or(build_info.git_sha),
            available_version: meta_token("available_version")
                .or_else(|| candidate.map(|c| c.target_rev.clone())),
            available_rev: meta_token("available_rev")
                .or_else(|| candidate.map(|c| c.target_rev.clone())),
            source_kind: candidate.map(|_| {
                if is_release_mode {
                    SourceUpdateKind::ReleaseManifest
                } else {
                    SourceUpdateKind::RemoteBehind
                }
            }),
            channel,
            summary: candidate.and_then(|c| c.summary.clone()),
            pending_changes: delta.pending_changes,
            total_pending_count: delta.total_pending_count,
            area_counts: delta.area_counts,
            release_url,
            invasiveness: UpdateInvasivenessTier::InvasiveServerRestart,
            active_turns: 0,
            can_check: configured,
            can_apply,
            disabled_reason: (!cfg.enabled).then(|| "upgrade pipeline disabled".to_string()),
        },
        packages,
    };
    snap.normalize();
    snap
}

// ---------------------------------------------------------------------------
// Internal Validation, Git Helpers, & Pure-Rust RFC 8032 Ed25519
// ---------------------------------------------------------------------------

fn current_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map_or(0, |d| d.as_millis() as i64)
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn is_lower_hex(raw: &str, expected_len: usize) -> bool {
    raw.len() == expected_len
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_valid_git_rev(raw: &str) -> bool {
    let t = raw.trim();
    !t.is_empty()
        && t.len() <= MAX_GIT_SHA_LEN
        && t.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git_sha_matches(running: &str, target: &str) -> bool {
    let r = running.trim();
    let t = target.trim();
    if r.is_empty() || t.is_empty() {
        return false;
    }
    let min_len = r.len().min(t.len());
    min_len >= 7 && r[..min_len].eq_ignore_ascii_case(&t[..min_len])
}

fn is_valid_key_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_KEY_ID_LEN
        && !raw.starts_with('.')
        && !raw.contains("..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn validate_target_triple(raw: &str) -> Result<(), String> {
    if raw.is_empty()
        || raw.len() > 64
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(format!("invalid target triple '{raw}'"));
    }
    Ok(())
}

fn sanitize_hex_or_token(raw: &str, max_len: usize) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > max_len {
        return None;
    }
    if t.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        Some(t.to_string())
    } else {
        None
    }
}

fn parse_semver_tuple_u64(raw: &str) -> Option<(u64, u64, u64)> {
    let canon = parse_canonical_semver(raw)?;
    let mut parts = canon.split('.');
    let maj = parts.next()?.parse::<u64>().ok()?;
    let min = parts.next()?.parse::<u64>().ok()?;
    let pat = parts.next()?.parse::<u64>().ok()?;
    Some((maj, min, pat))
}

fn validate_artifact_url(raw: &str, allow_loopback_http: bool) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > super::MAX_VERSION_RELEASE_URL_LEN || trimmed.contains('\\') {
        return Err("release artifact url is empty, oversized, or contains backslash".into());
    }
    if redact_secrets(trimmed) != trimmed {
        return Err("release artifact url must not contain secret material".into());
    }
    let url = Url::parse(trimmed).map_err(|_| "release artifact url is malformed".to_string())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("release artifact url must not contain embedded credentials".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "release artifact url is missing a host".to_string())?;
    if url.port_or_known_default().is_none_or(|p| p == 0) {
        return Err("release artifact url port must be non-zero".into());
    }
    match url.scheme() {
        "https" => {
            if !allow_loopback_http && crate::plugin_setup::is_blocked_probe_host(host) {
                return Err(
                    "release artifact url host must not be loopback, private, or internal".into(),
                );
            }
            if allow_loopback_http
                && crate::plugin_setup::is_blocked_probe_host(host)
                && !is_loopback_host(host)
            {
                return Err("release artifact url host must not be private/internal".into());
            }
            Ok(url)
        }
        "http" if allow_loopback_http && is_loopback_host(host) => Ok(url),
        _ => Err("release artifact url must use strict https://".into()),
    }
}

fn validate_artifact_target(
    triple: &str,
    tgt: &ReleaseArtifactTarget,
    allow_loopback_http: bool,
) -> Result<(), String> {
    validate_artifact_url(&tgt.url, allow_loopback_http)
        .map_err(|e| format!("target '{triple}' url invalid: {e}"))?;
    if !is_lower_hex(&tgt.sha256, 64) {
        return Err(format!(
            "target '{triple}' sha256 must be 64 lowercase hex chars"
        ));
    }
    if tgt.bytes == 0 {
        return Err(format!("target '{triple}' bytes must be > 0"));
    }
    Ok(())
}

pub(super) async fn read_bounded_bytes(mut resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    if resp.content_length().is_some_and(|len| len > max_bytes as u64) {
        return Err(format!("response exceeds {max_bytes} byte limit"));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed reading response body: {e}"))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("response exceeds {max_bytes} byte limit"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn validate_trusted_keys(trusted_keys: &BTreeMap<String, String>) -> Result<(), String> {
    if trusted_keys.is_empty() {
        return Err("ReleaseArtifactDetector requires at least one pinned Ed25519 key".into());
    }
    for (kid, pk) in trusted_keys {
        if !is_valid_key_id(kid) {
            return Err(format!("invalid trusted key_id '{kid}'"));
        }
        if !is_lower_hex(pk.trim(), 64) {
            return Err(format!(
                "trusted Ed25519 key for '{kid}' must be 64 lowercase hex chars"
            ));
        }
    }
    Ok(())
}

fn validate_git_ref_arg(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(format!("git {label} must be 1..=128 bytes"));
    }
    if trimmed.starts_with('-')
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.ends_with('.')
        || trimmed.ends_with(".lock")
        || trimmed.contains("..")
        || trimmed.contains("@{")
        || trimmed.contains("//")
    {
        return Err(format!("invalid git {label} '{trimmed}'"));
    }
    if trimmed.bytes().any(|b| {
        b.is_ascii_whitespace()
            || b.is_ascii_control()
            || matches!(b, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\')
    }) {
        return Err(format!("git {label} '{trimmed}' contains unsafe characters"));
    }
    Ok(trimmed.to_string())
}

pub(super) fn validate_source_checkout_config(
    remote: Option<&str>,
    branch: Option<&str>,
) -> Result<(), String> {
    if let Some(r) = remote.map(str::trim).filter(|s| !s.is_empty()) {
        validate_git_ref_arg(r, "remote")?;
    }
    if let Some(b) = branch.map(str::trim).filter(|s| !s.is_empty()) {
        validate_git_ref_arg(b, "branch")?;
    }
    Ok(())
}

fn git_output(repo: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = StdCommand::new("git");
    scrub_std_child_env(&mut cmd, &[]);
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .arg("-C")
        .arg(repo)
        .args(args);
    let out = cmd
        .output()
        .map_err(|e| format!("failed running git {}: {e}", args.join(" ")))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed (exit {:?}): {}",
            args.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn probe_git_remote_sha(
    repo: &Path,
    remote: &str,
    branch: Option<&str>,
) -> Result<Option<String>, String> {
    let remote = validate_git_ref_arg(remote, "remote")?;
    let ref_name = match branch.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => {
            let clean_b = validate_git_ref_arg(b, "branch")?;
            format!("refs/heads/{clean_b}")
        }
        None => {
            let cur = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"])?;
            if cur == "HEAD" {
                "HEAD".to_string()
            } else {
                let clean_cur = validate_git_ref_arg(&cur, "branch")?;
                format!("refs/heads/{clean_cur}")
            }
        }
    };
    let ls = git_output(repo, &["ls-remote", "--", &remote, &ref_name])?;
    Ok(ls
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().next())
        .map(str::to_string))
}

fn parse_porcelain_z(raw: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut iter = raw.split('\0');
    while let Some(entry) = iter.next() {
        if entry.len() < 4 {
            continue;
        }
        let status = entry.as_bytes();
        let path = &entry[3..];
        if !path.is_empty() {
            paths.push(path.to_string());
        }
        if matches!(status[0], b'R' | b'C') || matches!(status[1], b'R' | b'C') {
            if let Some(old_path) = iter.next() {
                if !old_path.is_empty() {
                    paths.push(old_path.to_string());
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

fn is_ui_asset_path(rel: &str) -> bool {
    let file_name = rel.rsplit('/').next().unwrap_or(rel);
    if rel.ends_with(".rs")
        || matches!(file_name, "Cargo.toml" | "Cargo.lock" | "BUILD" | "BUILD.bazel")
    {
        return false;
    }
    if rel == "clients/web" || rel.starts_with("clients/web/") {
        return !(rel == "clients/web/src"
            || rel.starts_with("clients/web/src/")
            || rel == "clients/web/tests"
            || rel.starts_with("clients/web/tests/")
            || rel == "clients/web/embedded_assets"
            || rel.starts_with("clients/web/embedded_assets/")
            || rel == "clients/web/benches"
            || rel.starts_with("clients/web/benches/")
            || rel == "clients/web/examples"
            || rel.starts_with("clients/web/examples/"));
    }
    let parts: Vec<&str> = rel.split('/').collect();
    parts.len() >= 3 && matches!(parts[0], "plugins" | "packages") && parts[2] == "ui"
}

fn is_server_source_path(rel: &str) -> bool {
    !is_ui_asset_path(rel)
}

fn hash_paths_digest(repo: &Path, paths: &[&String]) -> Result<Option<String>, String> {
    if paths.is_empty() {
        return Ok(None);
    }
    let mut hasher = Sha256::new();
    for rel in paths {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        let full = repo.join(rel);
        match fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = fs::read_link(&full)
                    .map_err(|e| format!("read_link {}: {e}", full.display()))?;
                hasher.update(b"symlink\0");
                hasher.update(target.to_string_lossy().as_bytes());
            }
            Ok(meta) if meta.is_file() => {
                if meta.len() > MAX_DIRTY_FILE_HASH_BYTES {
                    hasher.update(format!("large:{}\0", meta.len()).as_bytes());
                } else {
                    let bytes = fs::read(&full)
                        .map_err(|e| format!("read {}: {e}", full.display()))?;
                    hasher.update(sha256_hex_bytes(&bytes).as_bytes());
                }
            }
            Ok(_) => hasher.update(b"dir"),
            Err(_) => hasher.update(b"deleted"),
        }
        hasher.update(b"\n");
    }
    Ok(Some(hex::encode(hasher.finalize())))
}

fn partition_dirty_paths(
    repo: &Path,
    paths: &[String],
) -> Result<(Option<String>, Option<String>, bool), String> {
    let server_paths: Vec<&String> = paths.iter().filter(|p| is_server_source_path(p)).collect();
    let ui_paths: Vec<&String> = paths.iter().filter(|p| is_ui_asset_path(p)).collect();
    let server_dirty = hash_paths_digest(repo, &server_paths)?;
    let ui_dirty = hash_paths_digest(repo, &ui_paths)?
        .map(|h| h.chars().take(16).collect::<String>());
    let ui_css_only = !ui_paths.is_empty() && ui_paths.iter().all(|p| p.ends_with(".css"));
    Ok((server_dirty, ui_dirty, ui_css_only))
}

fn read_repo_ui_manifest_hash(repo: &Path) -> Option<String> {
    let manifest_path = repo.join("clients/web/dist/asset_manifest.json");
    let raw = fs::read_to_string(manifest_path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    val.get("asset_manifest_hash")
        .and_then(|v| v.as_str())
        .and_then(|s| sanitize_hex_or_token(s, MAX_DIGEST_LEN))
}

// ---------------------------------------------------------------------------
// Pure-Rust RFC 8032 Ed25519 Verification & Signing (using sha2::Sha512)
// ---------------------------------------------------------------------------

fn parse_hex_32(raw: &str, label: &str) -> Result<[u8; 32], String> {
    let trimmed = raw.trim();
    if !is_lower_hex(trimmed, 64) {
        return Err(format!("{label} must be 64 lowercase hex chars"));
    }
    let decoded = hex::decode(trimmed).map_err(|e| format!("decode {label}: {e}"))?;
    decoded
        .try_into()
        .map_err(|_| format!("{label} must be 32 bytes"))
}

fn parse_hex_64(raw: &str, label: &str) -> Result<[u8; 64], String> {
    let trimmed = raw.trim();
    if !is_lower_hex(trimmed, 128) {
        return Err(format!("{label} must be 128 lowercase hex chars"));
    }
    let decoded = hex::decode(trimmed).map_err(|e| format!("decode {label}: {e}"))?;
    decoded
        .try_into()
        .map_err(|_| format!("{label} must be 64 bytes"))
}

/// Verifies a 64-lowercase-hex Ed25519 public key and 128-lowercase-hex signature over `msg`.
pub fn verify_ed25519_hex(pub_hex: &str, msg: &[u8], sig_hex: &str) -> Result<(), String> {
    let pub_bytes = parse_hex_32(pub_hex, "Ed25519 public key")?;
    let sig_bytes = parse_hex_64(sig_hex, "Ed25519 signature")?;
    ed25519_verify(&pub_bytes, msg, &sig_bytes)
}

/// Derives the 32-byte Ed25519 verifying key from a 32-byte RFC 8032 seed.
pub fn ed25519_public_key_from_seed(seed: &[u8; 32]) -> [u8; 32] {
    let h = Sha512::digest(seed);
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(&h[..32]);
    clamp_scalar(&mut scalar);
    ExtPoint::base().scalar_mul(&scalar).compress()
}

/// Signs `msg` with a 32-byte RFC 8032 Ed25519 secret seed.
pub fn ed25519_sign_seed(seed: &[u8; 32], msg: &[u8]) -> [u8; 64] {
    let h = Sha512::digest(seed);
    let mut a = [0u8; 32];
    a.copy_from_slice(&h[..32]);
    clamp_scalar(&mut a);
    let pub_bytes = ExtPoint::base().scalar_mul(&a).compress();

    let mut r_hasher = Sha512::new();
    r_hasher.update(&h[32..]);
    r_hasher.update(msg);
    let r = reduce_scalar_mod_l(&r_hasher.finalize());
    let r_point_bytes = ExtPoint::base().scalar_mul(&r).compress();

    let mut k_hasher = Sha512::new();
    k_hasher.update(r_point_bytes);
    k_hasher.update(pub_bytes);
    k_hasher.update(msg);
    let k = reduce_scalar_mod_l(&k_hasher.finalize());

    let s = scalar_mul_add_mod_l(&k, &a, &r);
    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&r_point_bytes);
    sig[32..].copy_from_slice(&s);
    sig
}

/// Strict RFC 8032 Ed25519 verification: rejects non-canonical encodings, `S >= L`,
/// invalid points, and small-subgroup public keys.
pub fn ed25519_verify(pub_key: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> Result<(), String> {
    let mut r_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&sig[..32]);
    let mut s_bytes = [0u8; 32];
    s_bytes.copy_from_slice(&sig[32..]);

    if !is_canonical_scalar_lt_l(&s_bytes) {
        return Err("Ed25519 signature scalar S is not canonical (< L)".into());
    }
    let a_pt = ExtPoint::decompress(pub_key)
        .ok_or_else(|| "invalid Ed25519 public key encoding".to_string())?;
    if a_pt.is_small_order() {
        return Err("Ed25519 public key is small-order".into());
    }
    let r_pt = ExtPoint::decompress(&r_bytes)
        .ok_or_else(|| "invalid Ed25519 signature R point encoding".to_string())?;

    let mut k_hasher = Sha512::new();
    k_hasher.update(r_bytes);
    k_hasher.update(pub_key);
    k_hasher.update(msg);
    let k_bytes = reduce_scalar_mod_l(&k_hasher.finalize());

    let sb = ExtPoint::base().scalar_mul(&s_bytes);
    let rhs = r_pt.add(a_pt.scalar_mul(&k_bytes));
    if sb.compress() != rhs.compress() {
        return Err("Ed25519 signature verification failed".into());
    }
    Ok(())
}

fn clamp_scalar(s: &mut [u8; 32]) {
    s[0] &= 248;
    s[31] &= 127;
    s[31] |= 64;
}

// Field element mod p = 2^255 - 19 in 5 radix-2^51 limbs.
#[derive(Clone, Copy)]
struct Fe([u64; 5]);

const MASK51: u64 = (1u64 << 51) - 1;
const P_LIMBS: [u64; 5] = [
    (1u64 << 51) - 19,
    (1u64 << 51) - 1,
    (1u64 << 51) - 1,
    (1u64 << 51) - 1,
    (1u64 << 51) - 1,
];

// d = -121665 / 121666 mod p
const ED25519_D: Fe = Fe([
    0x0003_4dca_1359_78a3,
    0x0001_a828_3b15_6ebd,
    0x0005_e7a2_6001_c029,
    0x0007_39c6_63a0_3cbb,
    0x0005_2036_cee2_b6ff,
]);

// sqrt(-1) = 2^((p-1)/4) mod p
const SQRT_M1: Fe = Fe([
    0x0006_1b27_4a0e_a0b0,
    0x0000_d5a5_fc8f_189d,
    0x0007_ef5e_9cbd_0c60,
    0x0007_8595_a680_4c9e,
    0x0002_b832_4804_fc1d,
]);

impl Fe {
    const ZERO: Self = Self([0, 0, 0, 0, 0]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);

    fn reduce_limbs(mut t: [u64; 5]) -> Self {
        for _ in 0..2 {
            let c0 = t[0] >> 51;
            t[0] &= MASK51;
            t[1] += c0;
            let c1 = t[1] >> 51;
            t[1] &= MASK51;
            t[2] += c1;
            let c2 = t[2] >> 51;
            t[2] &= MASK51;
            t[3] += c2;
            let c3 = t[3] >> 51;
            t[3] &= MASK51;
            t[4] += c3;
            let c4 = t[4] >> 51;
            t[4] &= MASK51;
            t[0] += c4 * 19;
        }
        // Conditional subtract p.
        let mut s = [0u64; 5];
        let mut borrow: i128 = 0;
        for i in 0..5 {
            let diff = (t[i] as i128) - (P_LIMBS[i] as i128) - borrow;
            if diff < 0 {
                s[i] = (diff + (1i128 << 51)) as u64;
                borrow = 1;
            } else {
                s[i] = diff as u64;
                borrow = 0;
            }
        }
        if borrow == 0 {
            Self(s)
        } else {
            Self(t)
        }
    }

    fn from_bytes_canonical(bytes: &[u8; 32]) -> Option<Self> {
        let mut b = *bytes;
        b[31] &= 0x7f;
        let t = [
            u64::from_le_bytes(b[0..8].try_into().ok()?) & MASK51,
            (u64::from_le_bytes(b[6..14].try_into().ok()?) >> 3) & MASK51,
            (u64::from_le_bytes(b[12..20].try_into().ok()?) >> 6) & MASK51,
            (u64::from_le_bytes(b[19..27].try_into().ok()?) >> 1) & MASK51,
            (u64::from_le_bytes(b[24..32].try_into().ok()?) >> 12) & MASK51,
        ];
        // Reject non-canonical y >= p.
        let ge_p = t[4] == P_LIMBS[4]
            && t[3] == P_LIMBS[3]
            && t[2] == P_LIMBS[2]
            && t[1] == P_LIMBS[1]
            && t[0] >= P_LIMBS[0];
        if ge_p {
            return None;
        }
        Some(Self(t))
    }

    fn to_bytes(self) -> [u8; 32] {
        let t = Self::reduce_limbs(self.0).0;
        let mut out = [0u8; 32];
        let mut acc: u128 = 0;
        let mut bits: u32 = 0;
        let mut idx = 0usize;
        for limb in t {
            acc |= (limb as u128) << bits;
            bits += 51;
            while bits >= 8 && idx < 32 {
                out[idx] = (acc & 0xff) as u8;
                acc >>= 8;
                bits -= 8;
                idx += 1;
            }
        }
        if idx < 32 {
            out[idx] = (acc & 0xff) as u8;
        }
        out
    }

    fn add(self, rhs: Self) -> Self {
        Self::reduce_limbs([
            self.0[0] + rhs.0[0],
            self.0[1] + rhs.0[1],
            self.0[2] + rhs.0[2],
            self.0[3] + rhs.0[3],
            self.0[4] + rhs.0[4],
        ])
    }

    fn sub(self, rhs: Self) -> Self {
        Self::reduce_limbs([
            self.0[0] + 2 * P_LIMBS[0] - rhs.0[0],
            self.0[1] + 2 * P_LIMBS[1] - rhs.0[1],
            self.0[2] + 2 * P_LIMBS[2] - rhs.0[2],
            self.0[3] + 2 * P_LIMBS[3] - rhs.0[3],
            self.0[4] + 2 * P_LIMBS[4] - rhs.0[4],
        ])
    }

    fn neg(self) -> Self {
        Self::ZERO.sub(self)
    }

    fn mul(self, rhs: Self) -> Self {
        let a = self.0;
        let b = rhs.0;
        let mut w = [0u128; 5];
        for i in 0..5 {
            for j in 0..5 {
                let prod = (a[i] as u128) * (b[j] as u128);
                if i + j < 5 {
                    w[i + j] += prod;
                } else {
                    w[i + j - 5] += prod * 19;
                }
            }
        }
        for _ in 0..2 {
            let c0 = w[0] >> 51;
            w[0] &= MASK51 as u128;
            w[1] += c0;
            let c1 = w[1] >> 51;
            w[1] &= MASK51 as u128;
            w[2] += c1;
            let c2 = w[2] >> 51;
            w[2] &= MASK51 as u128;
            w[3] += c2;
            let c3 = w[3] >> 51;
            w[3] &= MASK51 as u128;
            w[4] += c3;
            let c4 = w[4] >> 51;
            w[4] &= MASK51 as u128;
            w[0] += c4 * 19;
        }
        Self::reduce_limbs([w[0] as u64, w[1] as u64, w[2] as u64, w[3] as u64, w[4] as u64])
    }

    fn sq(self) -> Self {
        self.mul(self)
    }

    fn pow22523(self) -> Self {
        // Computes self^((p - 5) / 8) = self^(2^252 - 3).
        let t0 = self.sq();
        let t1 = t0.sq().sq().mul(self);
        let t2 = t1.mul(t0);
        let mut t3 = t2.sq();
        let t4 = t1.mul(t3);
        t3 = t4.sq();
        for _ in 1..5 {
            t3 = t3.sq();
        }
        let t5 = t3.mul(t4);
        t3 = t5.sq();
        for _ in 1..10 {
            t3 = t3.sq();
        }
        let t6 = t3.mul(t5);
        t3 = t6.sq();
        for _ in 1..20 {
            t3 = t3.sq();
        }
        t3 = t3.mul(t6);
        for _ in 0..10 {
            t3 = t3.sq();
        }
        let t7 = t3.mul(t5);
        t3 = t7.sq();
        for _ in 1..50 {
            t3 = t3.sq();
        }
        let t8 = t3.mul(t7);
        t3 = t8.sq();
        for _ in 1..100 {
            t3 = t3.sq();
        }
        t3 = t3.mul(t8);
        for _ in 0..50 {
            t3 = t3.sq();
        }
        t3 = t3.mul(t7);
        t3 = t3.sq().sq();
        t3.mul(self)
    }

    fn inv(self) -> Self {
        // Computes self^(p - 2) = self^(2^255 - 21).
        let t0 = self.sq();
        let t1 = t0.sq().sq().mul(self);
        let t2 = t1.mul(t0);
        let mut t3 = t2.sq();
        let t4 = t1.mul(t3);
        t3 = t4.sq();
        for _ in 1..5 {
            t3 = t3.sq();
        }
        let t5 = t3.mul(t4);
        t3 = t5.sq();
        for _ in 1..10 {
            t3 = t3.sq();
        }
        let t6 = t3.mul(t5);
        t3 = t6.sq();
        for _ in 1..20 {
            t3 = t3.sq();
        }
        t3 = t3.mul(t6);
        for _ in 0..10 {
            t3 = t3.sq();
        }
        let t7 = t3.mul(t5);
        t3 = t7.sq();
        for _ in 1..50 {
            t3 = t3.sq();
        }
        let t8 = t3.mul(t7);
        t3 = t8.sq();
        for _ in 1..100 {
            t3 = t3.sq();
        }
        t3 = t3.mul(t8);
        for _ in 0..50 {
            t3 = t3.sq();
        }
        t3 = t3.mul(t7);
        for _ in 0..5 {
            t3 = t3.sq();
        }
        t3.mul(t2)
    }

    fn eq_ct(self, rhs: Self) -> bool {
        self.to_bytes() == rhs.to_bytes()
    }

    fn is_zero(self) -> bool {
        self.eq_ct(Self::ZERO)
    }

    fn lsb(self) -> u8 {
        Self::reduce_limbs(self.0).0[0] as u8 & 1
    }
}

#[derive(Clone, Copy)]
struct ExtPoint {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl ExtPoint {
    const IDENTITY: Self = Self {
        x: Fe::ZERO,
        y: Fe::ONE,
        z: Fe::ONE,
        t: Fe::ZERO,
    };

    fn base() -> Self {
        // RFC 8032 base point B
        let x = Fe([
            0x0006_2d60_8f25_d51a,
            0x0004_12a4_b4f6_592a,
            0x0007_5b71_71a4_b31d,
            0x0001_ff60_5271_18fe,
            0x0002_1693_6d3c_d6e5,
        ]);
        let y = Fe([
            0x0006_6666_6666_6658,
            0x0004_cccc_cccc_cccc,
            0x0001_9999_9999_9999,
            0x0003_3333_3333_3333,
            0x0006_6666_6666_6666,
        ]);
        Self {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        }
    }

    fn add(self, rhs: Self) -> Self {
        // Complete unified extended coordinates addition for a = -1.
        let a = self.y.sub(self.x).mul(rhs.y.sub(rhs.x));
        let b = self.y.add(self.x).mul(rhs.y.add(rhs.x));
        let c = self.t.mul(ED25519_D).mul(rhs.t);
        let c = c.add(c);
        let d = self.z.mul(rhs.z);
        let d = d.add(d);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    fn double(self) -> Self {
        self.add(self)
    }

    fn scalar_mul(self, s: &[u8; 32]) -> Self {
        let mut acc = Self::IDENTITY;
        for byte in s.iter().rev() {
            for bit in (0..8).rev() {
                acc = acc.double();
                if (byte >> bit) & 1 == 1 {
                    acc = acc.add(self);
                }
            }
        }
        acc
    }

    fn compress(self) -> [u8; 32] {
        let z_inv = self.z.inv();
        let x = self.x.mul(z_inv);
        let y = self.y.mul(z_inv);
        let mut out = y.to_bytes();
        out[31] |= x.lsb() << 7;
        out
    }

    fn decompress(bytes: &[u8; 32]) -> Option<Self> {
        let sign = (bytes[31] >> 7) & 1;
        let y = Fe::from_bytes_canonical(bytes)?;
        let y2 = y.sq();
        let u = y2.sub(Fe::ONE);
        let v = ED25519_D.mul(y2).add(Fe::ONE);
        let v3 = v.sq().mul(v);
        let v7 = v3.sq().mul(v);
        let uv7 = u.mul(v7);
        let mut x = u.mul(v3).mul(uv7.pow22523());
        let vx2 = v.mul(x.sq());
        if !vx2.eq_ct(u) {
            if vx2.eq_ct(u.neg()) {
                x = x.mul(SQRT_M1);
            } else {
                return None;
            }
        }
        if x.is_zero() && sign == 1 {
            return None;
        }
        if x.lsb() != sign {
            x = x.neg();
        }
        Some(Self {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        })
    }

    fn is_small_order(self) -> bool {
        let p8 = self.double().double().double();
        p8.x.is_zero()
    }
}

// Group order L = 2^252 + 27742317777372353535851937790883648493 (little-endian [u64; 4])
const L_LIMBS: [u64; 4] = [
    0x5812_631a_5cf5_d3ed,
    0x14de_f9de_a2f7_9cd6,
    0x0000_0000_0000_0000,
    0x1000_0000_0000_0000,
];

fn cmp_u256(a: &[u64; 4], b: &[u64; 4]) -> std::cmp::Ordering {
    for i in (0..4).rev() {
        match a[i].cmp(&b[i]) {
            std::cmp::Ordering::Equal => continue,
            ord => return ord,
        }
    }
    std::cmp::Ordering::Equal
}

fn sub_u256(a: &[u64; 4], b: &[u64; 4]) -> [u64; 4] {
    let mut out = [0u64; 4];
    let mut borrow: u128 = 0;
    for i in 0..4 {
        let rhs = (b[i] as u128) + borrow;
        if (a[i] as u128) >= rhs {
            out[i] = ((a[i] as u128) - rhs) as u64;
            borrow = 0;
        } else {
            out[i] = (((1u128 << 64) + (a[i] as u128)) - rhs) as u64;
            borrow = 1;
        }
    }
    out
}

fn add_u256_mod_l(a: &[u64; 4], b: &[u64; 4]) -> [u64; 4] {
    let mut out = [0u64; 4];
    let mut carry: u128 = 0;
    for i in 0..4 {
        let sum = (a[i] as u128) + (b[i] as u128) + carry;
        out[i] = sum as u64;
        carry = sum >> 64;
    }
    if carry != 0 || cmp_u256(&out, &L_LIMBS) != std::cmp::Ordering::Less {
        out = sub_u256(&out, &L_LIMBS);
    }
    out
}

fn limbs_to_le_bytes(a: &[u64; 4]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, limb) in a.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&limb.to_le_bytes());
    }
    out
}

fn le_bytes_to_limbs(bytes: &[u8; 32]) -> [u64; 4] {
    [
        u64::from_le_bytes(bytes[0..8].try_into().expect("8 bytes")),
        u64::from_le_bytes(bytes[8..16].try_into().expect("8 bytes")),
        u64::from_le_bytes(bytes[16..24].try_into().expect("8 bytes")),
        u64::from_le_bytes(bytes[24..32].try_into().expect("8 bytes")),
    ]
}

fn is_canonical_scalar_lt_l(bytes: &[u8; 32]) -> bool {
    let limbs = le_bytes_to_limbs(bytes);
    cmp_u256(&limbs, &L_LIMBS) == std::cmp::Ordering::Less
}

fn reduce_bytes_mod_l_limbs(bytes: &[u8]) -> [u64; 4] {
    let mut rem = [0u64; 4];
    for byte in bytes.iter().rev() {
        for bit in (0..8).rev() {
            // rem = (rem * 2 + bit) mod L; since rem < L < 2^253, 2*rem+1 < 2^254 fits in [u64;4].
            let mut carry = ((byte >> bit) & 1) as u64;
            for limb in &mut rem {
                let next_carry = *limb >> 63;
                *limb = (*limb << 1) | carry;
                carry = next_carry;
            }
            if cmp_u256(&rem, &L_LIMBS) != std::cmp::Ordering::Less {
                rem = sub_u256(&rem, &L_LIMBS);
            }
        }
    }
    rem
}

fn reduce_scalar_mod_l(bytes: &[u8]) -> [u8; 32] {
    limbs_to_le_bytes(&reduce_bytes_mod_l_limbs(bytes))
}

fn scalar_mul_add_mod_l(k_bytes: &[u8; 32], a_bytes: &[u8; 32], r_bytes: &[u8; 32]) -> [u8; 32] {
    let k = le_bytes_to_limbs(k_bytes);
    let a = reduce_bytes_mod_l_limbs(a_bytes);
    let r = reduce_bytes_mod_l_limbs(r_bytes);
    let mut acc = [0u64; 4];
    for limb in k.iter().rev() {
        for bit in (0..64).rev() {
            acc = add_u256_mod_l(&acc, &acc);
            if (*limb >> bit) & 1 == 1 {
                acc = add_u256_mod_l(&acc, &a);
            }
        }
    }
    acc = add_u256_mod_l(&acc, &r);
    limbs_to_le_bytes(&acc)
}
