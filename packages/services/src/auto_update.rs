//! OSS-first abstract 3-stage auto-update & hot-reload pipeline:
//! [`UpdateDetector`] -> [`Updater`] -> [`Autoreloader`], orchestrated by [`AutoUpdateRunner`].
//!
//! Keeps all detection (timer, git repo, dir/binary watch, external command), update application
//! (source rebuild, precompiled binary atomic `.prev` swap/rollback, external command, or no-op),
//! and reload mechanisms (in-process `exec`, child supervisor reload, systemd restart, or HTTP
//! readiness check) generic and 100% free of downstream/internal build systems.

#[path = "auto_update_adapters.rs"]
mod adapters;
#[path = "auto_update_catalog.rs"]
mod catalog;
#[path = "auto_update_ops.rs"]
mod ops;

pub use adapters::*;
pub use catalog::*;
pub use ops::*;

use crate::local_io::config::{default_config_path, load_config_json, try_load_config_section};
use impromptu_core::pkg::runtime::{lookup_config_value, parse_toml_str};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{is_strict_https_url, validate_plugin_name};
use impromptu_core::redact::{redact_secrets, REDACTED};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

pub type UpdateFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type BinaryStamp = (u64, u64, u64, u128);

static RUNTIME_BUILD_VERSION: OnceLock<&'static str> = OnceLock::new();
static RUNTIME_BUILD_COMMIT: OnceLock<&'static str> = OnceLock::new();

/// Validates a canonical `X.Y.Z` release version string (no leading zeros,
/// `<= 9` digits per component, `<= 18` ASCII bytes total).
pub fn parse_canonical_semver(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 18 {
        return None;
    }
    let mut parts = trimmed.split('.');
    let (maj, min, pat) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    for part in [maj, min, pat] {
        if part.is_empty()
            || part.len() > 9
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
    }
    Some(trimmed)
}

/// Registers a leaf-binary stamped `X.Y.Z` build version once at process startup.
///
/// Empty or non-canonical values are ignored so unstamped builds fall back to
/// [`impromptu_core::IMP_VERSION`] without recompiling library crates.
pub fn set_build_version(version: Option<&'static str>) {
    if let Some(valid) = version.and_then(parse_canonical_semver) {
        let _ = RUNTIME_BUILD_VERSION.set(valid);
    }
}

/// Registers the commit a leaf binary was built from, once at process startup.
///
/// Values that are not a hex commit id are ignored, leaving the build unstamped.
pub fn set_build_commit(commit: Option<&'static str>) {
    let valid = commit.map(str::trim).filter(|c| {
        (7..=64).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_hexdigit())
    });
    if let Some(c) = valid {
        let _ = RUNTIME_BUILD_COMMIT.set(c);
    }
}

/// Returns the commit this process was built from, when stamped.
pub fn build_commit() -> Option<&'static str> {
    RUNTIME_BUILD_COMMIT.get().copied()
}

/// Returns the active unified `X.Y.Z` build version for this process.
pub fn build_version() -> &'static str {
    RUNTIME_BUILD_VERSION
        .get()
        .copied()
        .unwrap_or(impromptu_core::IMP_VERSION)
}

const DEFAULT_WATCH_POLL_MS: u64 = 150;
const EXEC_MAGIC: &[[u8; 4]] = &[
    *b"\x7fELF",
    [0xcf, 0xfa, 0xed, 0xfe],
    [0xfe, 0xed, 0xfa, 0xcf],
    [0xca, 0xfe, 0xba, 0xbe],
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCandidate {
    pub source: String,
    pub current_rev: Option<String>,
    pub target_rev: String,
    pub summary: Option<String>,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    Applied {
        new_rev: String,
        reload_target: Option<PathBuf>,
        restart_needed: bool,
    },
    UpToDate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub available: bool,
    pub status: String,
    pub current: Option<String>,
    pub latest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_rev: Option<String>,
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_changes: Vec<PendingUpdateChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_pending_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub area_counts: Vec<PendingChangeAreaCount>,
    pub channel: String,
    pub can_apply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<String>,
}

impl Default for UpdateStatus {
    fn default() -> Self {
        Self {
            available: false,
            status: "unknown".into(),
            current: None,
            latest: None,
            current_rev: None,
            available_rev: None,
            summary: None,
            pending_changes: Vec::new(),
            total_pending_count: None,
            area_counts: Vec::new(),
            channel: "default".into(),
            can_apply: false,
            disabled_reason: None,
            stage: None,
            started_at_ms: None,
            logs: Vec::new(),
        }
    }
}

impl UpdateStatus {
    pub fn unknown(channel: impl Into<String>, current: Option<String>) -> Self {
        Self {
            channel: channel.into(),
            current,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    RestartRequired { exec_path: Option<PathBuf> },
    Complete,
}

pub trait UpdateDetector: Send + Sync {
    fn kind(&self) -> &'static str;
    fn channel(&self) -> &'static str {
        self.kind()
    }
    /// Optional installed version reported when a probe returns `Ok(None)` or `Err`.
    fn current_version(&self) -> Option<&str> {
        None
    }
    /// One-shot probe returning `Some(candidate)` when an update is available, or `None` if current.
    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>>;
    /// Optional rich catalog probe returning a full [`UpdateCatalogSnapshot`] (preserving
    /// UI-only or package-only updates even when `probe()` returns `Ok(None)`).
    fn probe_catalog(
        &self,
        _checked_at_ms: i64,
    ) -> UpdateFuture<'_, Result<Option<UpdateCatalogSnapshot>, String>> {
        Box::pin(async { Ok(None) })
    }
    /// Event-driven or interval wait returning the next candidate (or `None` on cancellation).
    fn detect(&self, stop: CancellationToken) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            if stop.is_cancelled() {
                return Ok(None);
            }
            self.probe().await
        })
    }
}

pub trait Updater: Send + Sync {
    fn kind(&self) -> &'static str;
    fn apply<'a>(
        &'a self,
        candidate: &'a UpdateCandidate,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> UpdateFuture<'a, Result<UpdateOutcome, String>>;
}

pub trait Autoreloader: Send + Sync {
    fn kind(&self) -> &'static str;
    fn is_busy(&self) -> UpdateFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn reload<'a>(&'a self, outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>>;
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DetectorConfig {
    Timer {
        #[serde(default = "default_poll_secs")]
        poll_secs: u64,
        #[serde(default)]
        inner: Option<Box<DetectorConfig>>,
    },
    Git {
        repo: PathBuf,
        #[serde(default = "default_git_remote")]
        remote: String,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default = "default_poll_secs")]
        poll_secs: u64,
    },
    GithubRelease {
        #[serde(default = "default_github_release_repo")]
        repo: String,
        #[serde(default = "default_github_api_base")]
        api_base: String,
        #[serde(default = "default_poll_secs")]
        poll_secs: u64,
    },
    SourceCheckout {
        repo: PathBuf,
        #[serde(default)]
        remote: Option<String>,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default = "default_poll_secs")]
        poll_secs: u64,
    },
    ReleaseManifest {
        manifest_url: String,
        #[serde(default)]
        trusted_keys: BTreeMap<String, String>,
        #[serde(default)]
        target_triple: Option<String>,
        #[serde(default = "default_poll_secs")]
        poll_secs: u64,
    },
    DirWatch {
        path: PathBuf,
        #[serde(default)]
        target_bin: Option<PathBuf>,
        #[serde(default = "default_watch_poll_ms")]
        poll_ms: u64,
    },
    Command {
        argv: Vec<String>,
        #[serde(default = "default_poll_secs")]
        poll_secs: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdaterConfig {
    SourceBuild {
        argv: Vec<String>,
        #[serde(default)]
        workdir: Option<PathBuf>,
        #[serde(default)]
        lock_file: Option<PathBuf>,
        #[serde(default)]
        stamp_file: Option<PathBuf>,
        #[serde(default)]
        reload_target: Option<PathBuf>,
    },
    PrecompiledBinary {
        source_dir: PathBuf,
        bin_dir: PathBuf,
        #[serde(default)]
        binaries: Vec<String>,
        #[serde(default)]
        lock_file: Option<PathBuf>,
        #[serde(default)]
        stamp_file: Option<PathBuf>,
        #[serde(default)]
        reload_target: Option<PathBuf>,
    },
    Command {
        argv: Vec<String>,
    },
    Noop,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutoreloadConfig {
    Exec {
        #[serde(default)]
        target: Option<PathBuf>,
        #[serde(default)]
        args: Vec<String>,
    },
    Systemd {
        unit: String,
        #[serde(default)]
        readyz_url: Option<String>,
        #[serde(default)]
        state_url: Option<String>,
        #[serde(default)]
        auth_token_file: Option<PathBuf>,
        #[serde(default = "default_reload_timeout_secs")]
        timeout_secs: u64,
    },
    Command {
        argv: Vec<String>,
    },
    Noop,
}

fn default_poll_secs() -> u64 {
    600
}
fn default_watch_poll_ms() -> u64 {
    DEFAULT_WATCH_POLL_MS
}
fn default_git_remote() -> String {
    "origin".into()
}
fn default_github_release_repo() -> String {
    DEFAULT_GITHUB_RELEASE_REPO.into()
}
fn default_github_api_base() -> String {
    DEFAULT_GITHUB_API_BASE.into()
}
fn default_reload_timeout_secs() -> u64 {
    60
}
/// Structured error code emitted when a local source build (`--repo` / `cargo build`) is
/// requested while `[upgrade].allow_source_build = false` or `mode = "release_artifact"`
/// (`specs/cloud.md` §5.5, `INV-CLOUD-12`).
pub const E_SOURCE_BUILD_DISABLED: &str = "E_SOURCE_BUILD_DISABLED";

/// Default number of installed release slots kept on disk (`current`, `lkg`, `lkg.prev`).
pub const DEFAULT_RETAIN_SLOTS: usize = 3;

/// Hard upper bound on `retain_slots` for the 1 GiB cloud release-binary profile (`INV-CLOUD-12`).
pub const MAX_CLOUD_RETAIN_SLOTS: usize = 3;

/// Default maximum disk budget (MiB) for streaming release download + staging extraction.
pub const DEFAULT_MAX_STAGING_DISK_MB: u64 = 512;

/// Hard upper bound on `[upgrade].max_staging_disk_mb`.
pub const MAX_STAGING_DISK_MB_CAP: u64 = 4096;

/// Default OSS release channel name.
pub const DEFAULT_UPGRADE_CHANNEL: &str = "stable";

/// Default OSS GitHub release base URL for the cloud `[upgrade]` profile.
pub const DEFAULT_RELEASE_BASE_URL: &str = "https://github.com/danielsuo/impromptu/releases";

/// Default OSS GitHub clone URL tracked by `--head` installs.
pub const DEFAULT_GIT_URL: &str = "https://github.com/danielsuo/impromptu.git";

/// Default OSS git branch tracked by `--head` installs.
pub const DEFAULT_GIT_BRANCH: &str = "main";

/// Sibling metadata file next to `config.toml` written atomically by `install.sh`
/// to persist the active OSS install/update channel without mutating `config.toml`.
pub const INSTALL_METADATA_FILENAME: &str = "install.toml";

const MAX_INSTALL_METADATA_BYTES: u64 = 16 * 1024;

/// Default pinned RFC 8410 Ed25519 SPKI public key path written by `cloud-init`.
pub const DEFAULT_SIGNING_PUBKEY_PATH: &str = "/etc/impromptu/release-signing-key.pub";

/// Formats a structured [`E_SOURCE_BUILD_DISABLED`] error message.
pub fn source_build_disabled_error(detail: &str) -> String {
    format!("{E_SOURCE_BUILD_DISABLED}: {detail}")
}

fn default_true() -> bool {
    true
}
fn default_upgrade_channel() -> String {
    DEFAULT_UPGRADE_CHANNEL.into()
}
fn default_retain_slots() -> usize {
    DEFAULT_RETAIN_SLOTS
}
fn default_max_staging_disk_mb() -> u64 {
    DEFAULT_MAX_STAGING_DISK_MB
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpgradeConfig {
    pub enabled: bool,
    pub allow_remote: bool,
    pub auto_apply: bool,
    #[serde(default = "default_true")]
    pub defer_when_busy: bool,
    pub mode: Option<UpdateSourceMode>,
    #[serde(default = "default_upgrade_channel")]
    pub channel: String,
    pub release_base_url: Option<String>,
    pub signing_pubkey_path: Option<PathBuf>,
    #[serde(default = "default_true")]
    pub allow_source_build: bool,
    #[serde(default = "default_retain_slots")]
    pub retain_slots: usize,
    #[serde(default = "default_max_staging_disk_mb")]
    pub max_staging_disk_mb: u64,
    #[serde(default = "default_true")]
    pub pre_migrate_backup: bool,
    pub check_cmd: Option<Vec<String>>,
    pub apply_cmd: Option<Vec<String>>,
    pub poll_secs: u64,
    pub detector: Option<DetectorConfig>,
    pub updater: Option<UpdaterConfig>,
    pub autoreload: Option<AutoreloadConfig>,
}

impl Default for UpgradeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_remote: false,
            auto_apply: false,
            defer_when_busy: true,
            mode: None,
            channel: default_upgrade_channel(),
            release_base_url: None,
            signing_pubkey_path: None,
            allow_source_build: true,
            retain_slots: default_retain_slots(),
            max_staging_disk_mb: default_max_staging_disk_mb(),
            pre_migrate_backup: true,
            check_cmd: None,
            apply_cmd: None,
            poll_secs: default_poll_secs(),
            detector: None,
            updater: None,
            autoreload: None,
        }
    }
}

impl UpgradeConfig {
    /// Returns the canonical 1 GiB cloud release-binary `[upgrade]` profile (`specs/cloud.md` §5.5).
    pub fn cloud_profile() -> Self {
        Self {
            mode: Some(UpdateSourceMode::ReleaseArtifact),
            channel: DEFAULT_UPGRADE_CHANNEL.into(),
            release_base_url: Some(DEFAULT_RELEASE_BASE_URL.into()),
            signing_pubkey_path: Some(PathBuf::from(DEFAULT_SIGNING_PUBKEY_PATH)),
            allow_source_build: false,
            allow_remote: true,
            retain_slots: DEFAULT_RETAIN_SLOTS,
            max_staging_disk_mb: DEFAULT_MAX_STAGING_DISK_MB,
            pre_migrate_backup: true,
            ..Self::default()
        }
    }

    /// Returns `true` when configured for the zero-compile release-artifact profile.
    pub fn is_release_artifact_mode(&self) -> bool {
        self.mode == Some(UpdateSourceMode::ReleaseArtifact)
    }

    /// Fails closed with [`E_SOURCE_BUILD_DISABLED`] when local source builds are disallowed.
    pub fn require_source_build_allowed(&self) -> Result<(), String> {
        if !self.allow_source_build {
            return Err(source_build_disabled_error(
                "local source builds (--repo / cargo build) are disabled by [upgrade].allow_source_build = false",
            ));
        }
        if self.is_release_artifact_mode() {
            return Err(source_build_disabled_error(
                "local source builds (--repo / cargo build) are disabled when [upgrade].mode = \"release_artifact\"",
            ));
        }
        Ok(())
    }

    /// Validates `[upgrade]` bounds and strict `https://` release endpoints.
    pub fn validate(&self) -> Result<(), String> {
        self.validate_with_options(false)
    }

    /// Validates `[upgrade]` bounds, optionally permitting loopback `http://` for hermetic tests.
    pub fn validate_with_options(&self, allow_loopback_http: bool) -> Result<(), String> {
        validate_version_channel(&self.channel)
            .map_err(|e| format!("invalid [upgrade].channel: {e}"))?;
        if let Some(ref url) = self.release_base_url {
            catalog::validate_release_base_url(url, allow_loopback_http)
                .map_err(|e| format!("invalid [upgrade].release_base_url: {e}"))?;
        }
        if let Some(ref key_path) = self.signing_pubkey_path {
            let raw = key_path.to_str().ok_or_else(|| {
                "invalid [upgrade].signing_pubkey_path: must be valid UTF-8".to_string()
            })?;
            if raw.trim().is_empty() || raw.chars().any(char::is_control) {
                return Err(
                    "invalid [upgrade].signing_pubkey_path: must be non-empty without control characters"
                        .into(),
                );
            }
        }
        if self.retain_slots == 0 {
            return Err("invalid [upgrade].retain_slots: must be >= 1".into());
        }
        if (self.is_release_artifact_mode() || !self.allow_source_build)
            && self.retain_slots > MAX_CLOUD_RETAIN_SLOTS
        {
            return Err(format!(
                "invalid [upgrade].retain_slots: cloud release-binary profile requires retain_slots <= {MAX_CLOUD_RETAIN_SLOTS} (got {})",
                self.retain_slots
            ));
        }
        if self.max_staging_disk_mb == 0 || self.max_staging_disk_mb > MAX_STAGING_DISK_MB_CAP {
            return Err(format!(
                "invalid [upgrade].max_staging_disk_mb: must be in 1..={MAX_STAGING_DISK_MB_CAP} (got {})",
                self.max_staging_disk_mb
            ));
        }
        if let Some(det) = self.detector.as_ref() {
            validate_detector_config(det)?;
        }
        Ok(())
    }
}

fn validate_detector_config(det: &DetectorConfig) -> Result<(), String> {
    match det {
        DetectorConfig::Timer { inner: Some(inner), .. } => validate_detector_config(inner),
        DetectorConfig::GithubRelease { repo, api_base, .. } => {
            adapters::validate_github_release_endpoint(repo, api_base)
        }
        DetectorConfig::SourceCheckout { remote, branch, .. } => {
            catalog::validate_source_checkout_config(remote.as_deref(), branch.as_deref())
        }
        DetectorConfig::ReleaseManifest {
            manifest_url,
            trusted_keys,
            target_triple,
            ..
        } => ReleaseArtifactDetector::with_options(
            manifest_url,
            trusted_keys.clone(),
            BuildInfo::default(),
            target_triple
                .clone()
                .unwrap_or_else(current_release_target_triple),
            false,
        )
        .map(|_| ()),
        DetectorConfig::Git { remote, branch, .. } => {
            if remote.trim().is_empty() {
                return Err("invalid [upgrade.detector].remote: must not be empty".into());
            }
            catalog::validate_source_checkout_config(Some(remote), branch.as_deref())
        }
        DetectorConfig::Timer { inner: None, .. }
        | DetectorConfig::DirWatch { .. }
        | DetectorConfig::Command { .. } => Ok(()),
    }
}

/// Active OSS install/update channel persisted in [`INSTALL_METADATA_FILENAME`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallChannel {
    Release,
    Head,
}

impl InstallChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Head => "head",
        }
    }
}

/// Canonical install receipt written by `install.sh` next to `config.toml`.
///
/// Contains only validated channel/source identifiers (never arbitrary command
/// strings). Explicit `[upgrade]` settings in `config.toml` always take precedence.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstallMetadata {
    pub channel: InstallChannel,
    #[serde(default = "default_github_release_repo")]
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_dir: Option<PathBuf>,
}

fn validate_install_abs_path(path: &Path, field: &str) -> Result<(), String> {
    let raw = path
        .to_str()
        .ok_or_else(|| format!("invalid install.toml {field}: must be valid UTF-8"))?;
    if raw.trim().is_empty() || raw.chars().any(char::is_control) {
        return Err(format!(
            "invalid install.toml {field}: must be non-empty without control characters"
        ));
    }
    if !path.is_absolute() {
        return Err(format!("invalid install.toml {field}: must be an absolute path"));
    }
    Ok(())
}

fn validate_install_git_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_VERSION_RELEASE_URL_LEN
        || trimmed != raw
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err(format!(
            "invalid install.toml git_url: must be 1..={MAX_VERSION_RELEASE_URL_LEN} bytes without whitespace, control characters, or backslashes"
        ));
    }
    if redact_secrets(trimmed) != trimmed {
        return Err("invalid install.toml git_url: must not contain secret material".into());
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|_| "invalid install.toml git_url: malformed URL".to_string())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("invalid install.toml git_url: must not contain embedded credentials".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("invalid install.toml git_url: must not contain a query or fragment".into());
    }
    match url.scheme() {
        "https" => {
            if url.host_str().is_none_or(str::is_empty) {
                return Err("invalid install.toml git_url: missing host".into());
            }
            Ok(())
        }
        "file" => {
            if !matches!(url.host_str(), None | Some("") | Some("localhost")) {
                return Err("invalid install.toml git_url: file:// URL must be local".into());
            }
            Ok(())
        }
        _ => Err("invalid install.toml git_url: expected https:// or file://".into()),
    }
}

impl InstallMetadata {
    /// Validates all persisted fields fail-closed.
    pub fn validate(&self) -> Result<(), String> {
        let api_base = self.api_base.as_deref().unwrap_or(DEFAULT_GITHUB_API_BASE);
        adapters::validate_github_release_endpoint(&self.repo, api_base)
            .map_err(|e| format!("invalid install.toml repo/api_base: {e}"))?;
        if let Some(ref url) = self.release_base_url {
            catalog::validate_release_base_url(url, false)
                .map_err(|e| format!("invalid install.toml release_base_url: {e}"))?;
        }
        if let Some(ref ver) = self.version {
            validate_version_token(ver)
                .map_err(|e| format!("invalid install.toml version: {e}"))?;
        }
        if let Some(ref dir) = self.source_dir {
            validate_install_abs_path(dir, "source_dir")?;
        }
        if let Some(ref dir) = self.install_dir {
            validate_install_abs_path(dir, "install_dir")?;
        }
        if let Some(ref remote) = self.remote {
            if remote.trim().is_empty() {
                return Err("invalid install.toml remote: must not be empty".into());
            }
        }
        if let Some(ref branch) = self.branch {
            if branch.trim().is_empty() {
                return Err("invalid install.toml branch: must not be empty".into());
            }
        }
        catalog::validate_source_checkout_config(self.remote.as_deref(), self.branch.as_deref())
            .map_err(|e| format!("invalid install.toml git ref: {e}"))?;
        if let Some(ref git_url) = self.git_url {
            validate_install_git_url(git_url)?;
        }
        Ok(())
    }
}

/// Loads and validates an optional [`InstallMetadata`] receipt from `path`,
/// returning `Ok(None)` only when absent and failing closed on symlinks,
/// non-regular files, oversized payloads, or invalid TOML/fields.
pub fn load_install_metadata(path: &Path) -> Result<Option<InstallMetadata>, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed inspecting {}: {e}", path.display())),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "install metadata {} must be a regular non-symlink file",
            path.display()
        ));
    }
    if meta.len() > MAX_INSTALL_METADATA_BYTES {
        return Err(format!(
            "install metadata {} exceeds {MAX_INSTALL_METADATA_BYTES} bytes",
            path.display()
        ));
    }
    let file = std::fs::File::open(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let mut raw = String::new();
    file.take(MAX_INSTALL_METADATA_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if raw.len() as u64 > MAX_INSTALL_METADATA_BYTES {
        return Err(format!(
            "install metadata {} exceeds {MAX_INSTALL_METADATA_BYTES} bytes",
            path.display()
        ));
    }
    let parsed: InstallMetadata =
        toml::from_str(&raw).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
    parsed
        .validate()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Some(parsed))
}

fn apply_install_metadata(
    cfg: &mut UpgradeConfig,
    meta: &InstallMetadata,
    explicit_channel: bool,
) {
    let has_explicit_detector = cfg.detector.is_some() || cfg.check_cmd.is_some();
    match meta.channel {
        InstallChannel::Release => {
            if explicit_channel && cfg.channel == InstallChannel::Head.as_str() {
                return;
            }
            if !explicit_channel {
                cfg.channel = InstallChannel::Release.as_str().into();
            }
            if cfg.release_base_url.is_none() {
                cfg.release_base_url = meta.release_base_url.clone();
            }
            if !has_explicit_detector {
                cfg.detector = Some(DetectorConfig::GithubRelease {
                    repo: meta.repo.clone(),
                    api_base: meta.api_base.clone().unwrap_or_else(default_github_api_base),
                    poll_secs: cfg.poll_secs,
                });
            }
        }
        InstallChannel::Head => {
            if cfg.is_release_artifact_mode()
                || (explicit_channel && cfg.channel == InstallChannel::Release.as_str())
            {
                return;
            }
            if !explicit_channel {
                cfg.channel = InstallChannel::Head.as_str().into();
            }
            if has_explicit_detector {
                return;
            }
            let Some(ref source_dir) = meta.source_dir else {
                return;
            };
            let remote = meta
                .remote
                .as_deref()
                .map(str::trim)
                .map(str::to_string)
                .unwrap_or_else(default_git_remote);
            let branch = meta
                .branch
                .as_deref()
                .map(str::trim)
                .map(str::to_string)
                .unwrap_or_else(|| DEFAULT_GIT_BRANCH.into());
            cfg.detector = Some(DetectorConfig::Git {
                repo: source_dir.clone(),
                remote,
                branch: Some(branch),
                poll_secs: cfg.poll_secs,
            });
            if cfg.updater.is_none() && cfg.apply_cmd.is_none() && cfg.allow_source_build {
                let mut argv = Vec::new();
                if let Some(ref git_url) = meta.git_url {
                    if git_url != DEFAULT_GIT_URL {
                        argv.push("env".into());
                        argv.push(format!("IMP_GIT_URL={git_url}"));
                    }
                }
                argv.push("sh".into());
                argv.push(source_dir.join("install.sh").display().to_string());
                argv.push("--head".into());
                argv.push("--src-dir".into());
                argv.push(source_dir.display().to_string());
                if let Some(ref install_dir) = meta.install_dir {
                    argv.push("--install-dir".into());
                    argv.push(install_dir.display().to_string());
                }
                argv.extend([
                    "--no-modify-path".into(),
                    "--no-setup".into(),
                    "--yes".into(),
                ]);
                cfg.updater = Some(UpdaterConfig::SourceBuild {
                    argv,
                    workdir: Some(source_dir.clone()),
                    lock_file: None,
                    stamp_file: None,
                    reload_target: meta.install_dir.as_ref().map(|d| d.join("imp")),
                });
            }
        }
    }
}

pub fn load_upgrade_config(cfg_p: Option<&Path>) -> Result<UpgradeConfig, String> {
    let p = cfg_p.map(Path::to_path_buf).unwrap_or_else(default_config_path);
    let mut cfg: UpgradeConfig = try_load_config_section(&p, "upgrade")?;
    if p.file_name().is_some() {
        let meta_path = p.with_file_name(INSTALL_METADATA_FILENAME);
        if let Some(meta) = load_install_metadata(&meta_path)? {
            let root = load_config_json(&p)?;
            let explicit_channel = lookup_config_value(&root, "upgrade")
                .and_then(Value::as_object)
                .is_some_and(|m| m.contains_key("channel"));
            apply_install_metadata(&mut cfg, &meta, explicit_channel);
        }
    }
    cfg.validate()?;
    Ok(cfg)
}


// ---------------------------------------------------------------------------
// Pipeline Orchestrator (`AutoUpdateRunner`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncRunReport {
    pub changed: bool,
    pub deferred_busy: bool,
    pub busy_agents: Vec<String>,
    pub candidate: Option<UpdateCandidate>,
    pub new_rev: Option<String>,
    pub reloaded: bool,
}

pub struct AutoUpdateRunner {
    pub detector: Box<dyn UpdateDetector>,
    pub updater: Box<dyn Updater>,
    pub autoreloader: Box<dyn Autoreloader>,
    pub defer_when_busy: bool,
}

impl AutoUpdateRunner {
    pub async fn run_once(
        &self,
        force: bool,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> Result<SyncRunReport, String> {
        let Some(candidate) = self.detector.probe().await? else {
            return Ok(SyncRunReport {
                changed: false,
                deferred_busy: false,
                busy_agents: Vec::new(),
                candidate: None,
                new_rev: None,
                reloaded: false,
            });
        };
        self.apply_candidate(candidate, force, log_tx).await
    }

    pub async fn apply_candidate(
        &self,
        candidate: UpdateCandidate,
        force: bool,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> Result<SyncRunReport, String> {
        if self.defer_when_busy && !force {
            let busy = self.autoreloader.is_busy().await?;
            if !busy.is_empty() {
                return Ok(SyncRunReport {
                    changed: true,
                    deferred_busy: true,
                    busy_agents: busy,
                    candidate: Some(candidate),
                    new_rev: None,
                    reloaded: false,
                });
            }
        }
        let outcome = self.updater.apply(&candidate, log_tx).await?;
        let (new_rev, restart_needed) = match &outcome {
            UpdateOutcome::UpToDate => {
                return Ok(SyncRunReport {
                    changed: false,
                    deferred_busy: false,
                    busy_agents: Vec::new(),
                    candidate: Some(candidate),
                    new_rev: None,
                    reloaded: false,
                });
            }
            UpdateOutcome::Applied {
                new_rev,
                restart_needed,
                ..
            } => (Some(new_rev.clone()), *restart_needed),
        };
        if restart_needed {
            // Re-check busy status right before reload to close the TOCTOU window across long builds.
            if self.defer_when_busy && !force {
                let busy = self.autoreloader.is_busy().await?;
                if !busy.is_empty() {
                    return Ok(SyncRunReport {
                        changed: true,
                        deferred_busy: true,
                        busy_agents: busy,
                        candidate: Some(candidate),
                        new_rev,
                        reloaded: false,
                    });
                }
            }
            self.autoreloader.reload(&outcome).await?;
        }
        Ok(SyncRunReport {
            changed: true,
            deferred_busy: false,
            busy_agents: Vec::new(),
            candidate: Some(candidate),
            new_rev,
            reloaded: restart_needed,
        })
    }

    pub async fn run_loop(
        &self,
        stop: CancellationToken,
        status_tx: Option<watch::Sender<UpdateStatus>>,
        log_tx: mpsc::UnboundedSender<String>,
    ) {
        while !stop.is_cancelled() {
            match self.detector.detect(stop.clone()).await {
                Ok(Some(cand)) => {
                    if let Some(tx) = status_tx.as_ref() {
                        let started_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .ok()
                            .map(|d| d.as_millis() as i64);
                        tx.send_modify(|s| {
                            s.available = true;
                            s.status = "updating".into();
                            s.current = cand.current_rev.clone();
                            s.latest = Some(cand.target_rev.clone());
                            s.summary = cand.summary.clone();
                            s.channel = cand.source.clone();
                            s.can_apply = false;
                            s.stage = Some("syncing".into());
                            s.started_at_ms = started_ms;
                        });
                    }
                    match self.apply_candidate(cand, false, log_tx.clone()).await {
                        Ok(rep) if rep.deferred_busy => {
                            let _ = log_tx.send(format!(
                                "auto-update deferred (busy agents: {})",
                                rep.busy_agents.join(", ")
                            ));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            let _ = log_tx.send(format!("auto-update error: {e}"));
                        }
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = log_tx.send(format!("update detection error: {e}"));
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                    }
                }
            }
        }
    }
}

pub fn build_detector(cfg: &UpgradeConfig) -> Option<Box<dyn UpdateDetector>> {
    if let Some(det) = cfg.detector.as_ref() {
        return Some(build_detector_from_cfg(det));
    }
    cfg.check_cmd.as_ref().map(|argv| {
        Box::new(IntervalDetector::new(
            Duration::from_secs(cfg.poll_secs.max(5)),
            Box::new(CommandDetector { argv: argv.clone() }),
        )) as Box<dyn UpdateDetector>
    })
}

fn build_detector_from_cfg(det: &DetectorConfig) -> Box<dyn UpdateDetector> {
    match det {
        DetectorConfig::Timer { poll_secs, inner } => {
            let inner_box = inner
                .as_deref()
                .map(build_detector_from_cfg)
                .unwrap_or_else(|| Box::new(CommandDetector { argv: Vec::new() }));
            Box::new(IntervalDetector::new(
                Duration::from_secs((*poll_secs).max(5)),
                inner_box,
            ))
        }
        DetectorConfig::Git {
            repo,
            remote,
            branch,
            poll_secs,
        } => Box::new(IntervalDetector::new(
            Duration::from_secs((*poll_secs).max(5)),
            Box::new(GitRepoDetector {
                repo: repo.clone(),
                remote: remote.clone(),
                branch: branch.clone(),
                running_version: build_version().to_string(),
                running_commit: build_commit().map(str::to_string),
            }),
        )),
        DetectorConfig::GithubRelease {
            repo,
            api_base,
            poll_secs,
        } => Box::new(IntervalDetector::new(
            Duration::from_secs((*poll_secs).max(5)),
            Box::new(GitHubReleaseDetector::from_config(repo, api_base)),
        )),
        DetectorConfig::SourceCheckout {
            repo,
            remote,
            branch,
            poll_secs,
        } => Box::new(IntervalDetector::new(
            Duration::from_secs((*poll_secs).max(5)),
            Box::new(SourceCheckoutDetector {
                repo: repo.clone(),
                build_info: BuildInfo::default(),
                remote: remote.clone(),
                branch: branch.clone(),
                ui_digest_override: None,
                ui_css_only_override: None,
                active_turns: 0,
                can_apply: true,
            }),
        )),
        DetectorConfig::ReleaseManifest {
            manifest_url,
            trusted_keys,
            target_triple,
            poll_secs,
        } => Box::new(IntervalDetector::new(
            Duration::from_secs((*poll_secs).max(5)),
            Box::new(ReleaseArtifactDetector::from_config(
                manifest_url,
                trusted_keys.clone(),
                BuildInfo::default(),
                target_triple.as_deref(),
            )),
        )),
        DetectorConfig::DirWatch {
            path,
            target_bin,
            poll_ms,
        } => Box::new(DirWatchDetector::new(
            path.clone(),
            target_bin.clone(),
            Duration::from_millis((*poll_ms).max(25)),
        )),
        DetectorConfig::Command { argv, poll_secs } => Box::new(IntervalDetector::new(
            Duration::from_secs((*poll_secs).max(5)),
            Box::new(CommandDetector { argv: argv.clone() }),
        )),
    }
}

struct DisabledUpdater {
    kind: &'static str,
    reason: String,
}

impl Updater for DisabledUpdater {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn apply<'a>(
        &'a self,
        _candidate: &'a UpdateCandidate,
        _log_tx: mpsc::UnboundedSender<String>,
    ) -> UpdateFuture<'a, Result<UpdateOutcome, String>> {
        let reason = self.reason.clone();
        Box::pin(async move { Err(reason) })
    }
}

pub fn build_updater(cfg: &UpgradeConfig) -> Option<Box<dyn Updater>> {
    if let Some(upd) = cfg.updater.as_ref() {
        return Some(match upd {
            UpdaterConfig::SourceBuild {
                argv,
                workdir,
                lock_file,
                stamp_file,
                reload_target,
            } => match cfg.require_source_build_allowed() {
                Ok(()) => Box::new(SourceBuildUpdater {
                    argv: argv.clone(),
                    workdir: workdir.clone(),
                    lock_file: lock_file.clone(),
                    stamp_file: stamp_file.clone(),
                    reload_target: reload_target.clone(),
                    timeout: Duration::from_secs(600),
                }),
                Err(reason) => Box::new(DisabledUpdater {
                    kind: "source_build_disabled",
                    reason,
                }),
            },
            UpdaterConfig::PrecompiledBinary {
                source_dir,
                bin_dir,
                binaries,
                lock_file,
                stamp_file,
                reload_target,
            } => Box::new(PrecompiledBinaryUpdater {
                source_dir: source_dir.clone(),
                bin_dir: bin_dir.clone(),
                binaries: binaries.clone(),
                lock_file: lock_file.clone(),
                stamp_file: stamp_file.clone(),
                reload_target: reload_target.clone(),
            }),
            UpdaterConfig::Command { argv } => Box::new(SourceBuildUpdater {
                argv: argv.clone(),
                workdir: None,
                lock_file: None,
                stamp_file: None,
                reload_target: None,
                timeout: Duration::from_secs(300),
            }),
            UpdaterConfig::Noop => Box::new(NoopUpdater),
        });
    }
    cfg.apply_cmd.as_ref().map(|argv| {
        Box::new(SourceBuildUpdater {
            argv: argv.clone(),
            workdir: None,
            lock_file: None,
            stamp_file: None,
            reload_target: None,
            timeout: Duration::from_secs(300),
        }) as Box<dyn Updater>
    })
}

pub fn build_autoreloader(cfg: &UpgradeConfig) -> Box<dyn Autoreloader> {
    match cfg.autoreload.as_ref() {
        Some(AutoreloadConfig::Exec { target, args }) => Box::new(ExecAutoreloader {
            target: target.clone(),
            args: args.clone(),
            state_url: None,
            auth_token_file: None,
        }),
        Some(AutoreloadConfig::Systemd {
            unit,
            readyz_url,
            state_url,
            auth_token_file,
            timeout_secs,
        }) => Box::new(SystemdAutoreloader {
            unit: unit.clone(),
            readyz_url: readyz_url.clone(),
            state_url: state_url.clone(),
            auth_token_file: auth_token_file.clone(),
            timeout: Duration::from_secs((*timeout_secs).max(5)),
        }),
        Some(AutoreloadConfig::Command { argv }) => Box::new(CommandAutoreloader {
            argv: argv.clone(),
            timeout: Duration::from_secs(120),
        }),
        Some(AutoreloadConfig::Noop) | None => Box::new(NoopAutoreloader),
    }
}

pub fn build_oss_pipeline(cfg: &UpgradeConfig) -> Option<AutoUpdateRunner> {
    if !cfg.enabled {
        return None;
    }
    let detector = build_detector(cfg)?;
    let updater = build_updater(cfg).unwrap_or_else(|| {
        if matches!(cfg.detector, Some(DetectorConfig::GithubRelease { .. })) {
            Box::new(DisabledUpdater {
                kind: "manual_release",
                reason: "automatic in-place apply is not configured for the GitHub release channel; re-run install.sh --release (or configure [upgrade.updater])".into(),
            })
        } else {
            Box::new(NoopUpdater)
        }
    });
    let autoreloader = build_autoreloader(cfg);
    Some(AutoUpdateRunner {
        detector,
        updater,
        autoreloader,
        defer_when_busy: cfg.defer_when_busy,
    })
}

// ---------------------------------------------------------------------------
// Server & Plugin Version / Update Registration (fail-closed, zero-network)
// ---------------------------------------------------------------------------

/// Reverse JSON-RPC method allowing a hosted OOP plugin to register its own version/update status.
pub const METHOD_HOST_PLUGIN_VERSION: &str = "host/plugin_version";
/// Reverse JSON-RPC notification allowing a hosted OOP plugin to publish its own version/update status.
pub const NOTIFY_PLUGIN_VERSION: &str = "plugin.version";
/// Hard cap on registered or reported plugin version entries.
pub const MAX_REGISTERED_PLUGIN_VERSIONS: usize = 256;
/// Maximum byte length of a validated version or revision token.
pub const MAX_VERSION_TOKEN_LEN: usize = 64;
/// Maximum character length of a plugin display label.
pub const MAX_VERSION_LABEL_CHARS: usize = 64;
/// Maximum byte length of a release channel, stage, or source token.
pub const MAX_VERSION_CHANNEL_LEN: usize = 32;
/// Maximum character length of a scrubbed version/update summary.
pub const MAX_VERSION_SUMMARY_CHARS: usize = 240;
/// Maximum byte length of a validated public `https://` release URL.
pub const MAX_VERSION_RELEASE_URL_LEN: usize = 512;
const MAX_VERSION_MANIFEST_BYTES: u64 = 256 * 1024;

/// Normalized update state shared by server and plugin version summaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionUpdateState {
    #[default]
    Unconfigured,
    Unknown,
    UpToDate,
    UpdateAvailable,
    Updating,
    Error,
}

/// Scrubbed, bounded server update projection derived from an installed [`UpdateStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerUpdateSummary {
    pub configured: bool,
    pub available: bool,
    pub status: VersionUpdateState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_version: Option<String>,
    pub available_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_rev: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_changes: Vec<PendingUpdateChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_pending_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub area_counts: Vec<PendingChangeAreaCount>,
    pub channel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    pub can_check: bool,
    pub can_apply: bool,
}

/// Untrusted plugin version/update registration payload (in-proc, `plugin.toml [versioning]`, or OOP RPC).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginVersionInput {
    pub label: Option<String>,
    pub installed_version: Option<String>,
    pub available_version: Option<String>,
    pub status: Option<VersionUpdateState>,
    pub summary: Option<String>,
    pub channel: Option<String>,
    pub release_url: Option<String>,
    pub checked_at_ms: Option<i64>,
}

/// Validated, secret- and path-scrubbed plugin version/update registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginVersionRegistration {
    pub plugin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_version: Option<String>,
    pub status: VersionUpdateState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<i64>,
}

/// Merged, viewer-safe plugin version entry emitted on `GET /api/version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginVersionReport {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub enabled: bool,
    pub source: String,
    pub version: Option<String>,
    pub available_version: Option<String>,
    pub update_available: bool,
    pub status: VersionUpdateState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<i64>,
    pub registered: bool,
}

/// Validates a bounded version or revision token (e.g. `1.2.3-rc.1+b4`, `rev/105`), rejecting
/// filesystem paths, URLs, traversal segments, control characters, and secret-like literals.
pub fn validate_version_token(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > MAX_VERSION_TOKEN_LEN {
        return Err(format!(
            "version token must be 1..={MAX_VERSION_TOKEN_LEN} ASCII bytes"
        ));
    }
    let bytes = t.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || t.ends_with('/')
        || t.contains("..")
        || t.contains(":/")
        || t.contains('\\')
    {
        return Err("version token must not look like a path or URL".into());
    }
    let mut slashes = 0usize;
    for &b in bytes {
        if b == b'/' {
            slashes += 1;
            if slashes > 1 {
                return Err("version token may contain at most one '/'".into());
            }
        } else if !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+' | b':')) {
            return Err("version token contains unsupported characters".into());
        }
    }
    if redact_secrets(t) != t {
        return Err("version token must not contain secret material".into());
    }
    Ok(t.to_string())
}

/// Validates a bounded release channel, stage, or plugin source identifier.
pub fn validate_version_channel(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > MAX_VERSION_CHANNEL_LEN {
        return Err(format!(
            "identifier must be 1..={MAX_VERSION_CHANNEL_LEN} ASCII bytes"
        ));
    }
    if !t.as_bytes()[0].is_ascii_alphanumeric()
        || t.contains("..")
        || !t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err("identifier contains unsupported characters".into());
    }
    if redact_secrets(t) != t {
        return Err("identifier must not contain secret material".into());
    }
    Ok(t.to_string())
}

/// Validates an optional public `https://` release URL (no userinfo, secrets, or internal hosts).
pub fn validate_release_url(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.len() > MAX_VERSION_RELEASE_URL_LEN || t.contains('\\') || !is_strict_https_url(t) {
        return Err(format!(
            "release_url must be strict https:// (<= {MAX_VERSION_RELEASE_URL_LEN} bytes)"
        ));
    }
    if redact_secrets(t) != t {
        return Err("release_url must not contain secret material".into());
    }
    let url = reqwest::Url::parse(t).map_err(|_| "release_url is malformed".to_string())?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err("release_url must use https:// without embedded credentials".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "release_url is missing a host".to_string())?;
    if crate::plugin_setup::is_blocked_probe_host(host) {
        return Err("release_url host must not be loopback, private, or internal".into());
    }
    if url.port_or_known_default().unwrap_or(443) == 0 {
        return Err("release_url port must be non-zero".into());
    }
    Ok(url.to_string())
}

fn scrub_url_userinfo_all(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("://") {
        let auth_start = pos + 3;
        out.push_str(&rest[..auth_start]);
        let after = &rest[auth_start..];
        let auth_end = after
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '/' | '?' | '#' | '\\' | '\'' | '"' | ')' | ']' | '>' | ',' | ';')
            })
            .unwrap_or(after.len());
        let auth = &after[..auth_end];
        if let Some(at) = auth.rfind('@') {
            let userinfo = &auth[..at];
            if !userinfo.is_empty() && userinfo != REDACTED {
                out.push_str(REDACTED);
                out.push_str(&auth[at..]);
            } else {
                out.push_str(auth);
            }
        } else {
            out.push_str(auth);
        }
        rest = &after[auth_end..];
    }
    out.push_str(rest);
    out
}

fn is_abs_or_local_path(val: &str) -> bool {
    let b = val.as_bytes();
    if val.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) {
        return true;
    }
    if val.starts_with("~/") || val.starts_with("\\\\") || val.starts_with("../") || val.starts_with("..\\") {
        return true;
    }
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\') {
        return true;
    }
    b.len() >= 2 && b[0] == b'/' && (b[1].is_ascii_alphanumeric() || matches!(b[1], b'/' | b'.' | b'_'))
}

fn is_internal_bare_host(val: &str) -> bool {
    let host_part = val.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_part
        .rsplit_once(':')
        .filter(|(_, port)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(host_part, |(h, _)| h)
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".localdomain")
        || host.ends_with(".internal")
}

fn scrub_summary_atom(val: &str) -> String {
    if is_abs_or_local_path(val) {
        return "[path]".into();
    }
    if let Some((_, after)) = val.split_once("://") {
        let auth = after.split(['/', '?', '#', '\\']).next().unwrap_or("");
        let host_port = auth.rsplit_once('@').map_or(auth, |(_, hp)| hp);
        let host = if let Some(rest) = host_port.strip_prefix('[') {
            rest.split(']').next().unwrap_or("")
        } else {
            host_port.split(':').next().unwrap_or("")
        };
        if !host.is_empty() && crate::plugin_setup::is_blocked_probe_host(host) {
            return "[redacted-url]".into();
        }
        return val.to_string();
    }
    if is_internal_bare_host(val) {
        return "[host]".into();
    }
    val.to_string()
}

fn scrub_summary_token(tok: &str) -> String {
    let lead_end = tok
        .find(|c: char| !matches!(c, '(' | '[' | '{' | '<' | '"' | '\'' | '`'))
        .unwrap_or(tok.len());
    let (lead, rem) = tok.split_at(lead_end);
    let trail_start = rem
        .rfind(|c: char| !matches!(c, ')' | ']' | '}' | '>' | '"' | '\'' | '`' | ',' | ';' | '.' | '!' | '?'))
        .map_or(0, |idx| idx + rem[idx..].chars().next().map_or(0, char::len_utf8));
    let (core, trail) = rem.split_at(trail_start);
    let scrubbed = match core.split_once('=') {
        Some((k, v)) if !k.is_empty() && !k.contains([':', '/']) => {
            format!("{k}={}", scrub_summary_atom(v))
        }
        _ => scrub_summary_atom(core),
    };
    format!("{lead}{scrubbed}{trail}")
}

/// Scrubs secrets, URL userinfo, absolute/local filesystem paths, internal hosts, and control
/// characters from single-line version display text, capping to `max_chars` characters.
pub fn sanitize_version_text(raw: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let single_line: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let redacted = redact_secrets(&scrub_url_userinfo_all(&single_line));
    let mut parts = Vec::new();
    for tok in redacted.split_whitespace() {
        parts.push(scrub_summary_token(tok));
    }
    let joined = parts.join(" ");
    if joined.is_empty() {
        return None;
    }
    if joined.chars().count() <= max_chars {
        return Some(joined);
    }
    let mut out: String = joined.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('\u{2026}');
    Some(out)
}

/// Validates and scrubs an untrusted [`PluginVersionInput`] for `plugin` fail-closed.
pub fn validate_plugin_version_input(
    plugin: &str,
    input: PluginVersionInput,
) -> Result<PluginVersionRegistration, String> {
    let plugin = validate_plugin_name(plugin)?;
    let label = match input.label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            if raw.chars().count() > MAX_VERSION_LABEL_CHARS || raw.chars().any(char::is_control) {
                return Err(format!(
                    "label must be single-line and <= {MAX_VERSION_LABEL_CHARS} chars"
                ));
            }
            sanitize_version_text(raw, MAX_VERSION_LABEL_CHARS)
        }
        None => None,
    };
    let installed_version = input
        .installed_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_version_token)
        .transpose()?;
    let available_version = input
        .available_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_version_token)
        .transpose()?;
    let channel = input
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_version_channel)
        .transpose()?;
    let summary = match input.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            if raw.chars().count() > MAX_VERSION_SUMMARY_CHARS {
                return Err(format!(
                    "summary must be <= {MAX_VERSION_SUMMARY_CHARS} chars"
                ));
            }
            sanitize_version_text(raw, MAX_VERSION_SUMMARY_CHARS)
        }
        None => None,
    };
    let release_url = input
        .release_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_release_url)
        .transpose()?;
    let checked_at_ms = match input.checked_at_ms {
        Some(ms) if ms < 0 => return Err("checked_at_ms must be non-negative".into()),
        other => other,
    };
    let mut status = input.status.unwrap_or_else(|| {
        if available_version.is_some() {
            VersionUpdateState::UpdateAvailable
        } else {
            VersionUpdateState::Unconfigured
        }
    });
    if status == VersionUpdateState::UpdateAvailable {
        if available_version.is_none() {
            return Err("status 'update_available' requires available_version".into());
        }
        if installed_version.is_some() && installed_version == available_version {
            status = VersionUpdateState::UpToDate;
        }
    }
    Ok(PluginVersionRegistration {
        plugin,
        label,
        installed_version,
        available_version,
        status,
        summary,
        channel,
        release_url,
        checked_at_ms,
    })
}

/// Parses an optional `[versioning]` table from raw `plugin.toml` text fail-closed.
pub fn parse_manifest_versioning(
    plugin: &str,
    toml_raw: &str,
) -> Result<Option<PluginVersionRegistration>, String> {
    let doc: Value = parse_toml_str(toml_raw)?;
    let Some(section) = doc.get("versioning") else {
        return Ok(None);
    };
    let input: PluginVersionInput = serde_json::from_value(section.clone())
        .map_err(|e| format!("invalid [versioning] table: {e}"))?;
    validate_plugin_version_input(plugin, input).map(Some)
}

/// Reads and validates an optional `[versioning]` table from a local `plugin.toml` file (bounded
/// to 256 KiB, zero network I/O). Returns `Ok(None)` when absent.
pub fn read_manifest_versioning_file(
    plugin: &str,
    path: &Path,
) -> Result<Option<PluginVersionRegistration>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("open manifest: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("stat manifest: {e}"))?;
    if !meta.is_file() || meta.len() > MAX_VERSION_MANIFEST_BYTES {
        return Err("manifest is not a bounded regular file".into());
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(MAX_VERSION_MANIFEST_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read manifest: {e}"))?;
    if buf.len() as u64 > MAX_VERSION_MANIFEST_BYTES {
        return Err("manifest exceeds maximum size".into());
    }
    let text = std::str::from_utf8(&buf).map_err(|_| "manifest is not valid UTF-8".to_string())?;
    parse_manifest_versioning(plugin, text)
}

/// Projects an installed updater's [`UpdateStatus`] into a scrubbed, viewer-scoped summary.
pub fn summarize_server_update(st: &UpdateStatus, allow_actions: bool) -> ServerUpdateSummary {
    let current_version = st.current.as_deref().and_then(|v| validate_version_token(v).ok());
    let available_version = st.latest.as_deref().and_then(|v| validate_version_token(v).ok());
    let current_rev = st.current_rev.as_deref().and_then(|v| validate_version_token(v).ok());
    let available_rev = st.available_rev.as_deref().and_then(|v| validate_version_token(v).ok());
    let mut status = match st.status.trim() {
        "updating" | "restarting" => VersionUpdateState::Updating,
        "available" | "update_available" => VersionUpdateState::UpdateAvailable,
        "up_to_date" => VersionUpdateState::UpToDate,
        "error" | "failed" => VersionUpdateState::Error,
        _ if st.available => VersionUpdateState::UpdateAvailable,
        _ => VersionUpdateState::Unknown,
    };
    if status == VersionUpdateState::UpdateAvailable
        && current_version.is_some()
        && current_version == available_version
        && (available_rev.is_none() || available_rev == current_rev)
    {
        status = VersionUpdateState::UpToDate;
    }
    let available = status == VersionUpdateState::UpdateAvailable
        || (status == VersionUpdateState::Updating && st.available);
    let (mut pending_changes, mut total_pending_count, mut area_counts) = if available {
        (
            st.pending_changes.clone(),
            st.total_pending_count,
            st.area_counts.clone(),
        )
    } else {
        (Vec::new(), None, Vec::new())
    };
    if available {
        normalize_pending_delta_fields(
            &mut pending_changes,
            &mut total_pending_count,
            &mut area_counts,
        );
    }
    ServerUpdateSummary {
        configured: true,
        available,
        status,
        current_version,
        available_version,
        current_rev,
        available_rev,
        summary: st
            .summary
            .as_deref()
            .and_then(|s| sanitize_version_text(s, MAX_VERSION_SUMMARY_CHARS)),
        pending_changes,
        total_pending_count,
        area_counts,
        channel: validate_version_channel(&st.channel).unwrap_or_else(|_| "default".into()),
        stage: st.stage.as_deref().and_then(|s| validate_version_channel(s).ok()),
        can_check: allow_actions,
        can_apply: allow_actions && st.can_apply,
    }
}

/// Merges manifest metadata with an optional validated [`PluginVersionRegistration`].
/// Disabled plugins never expose active update availability, summaries, or release links.
pub fn build_plugin_version_report(
    name: &str,
    enabled: bool,
    source: &str,
    manifest_version: Option<&str>,
    reg: Option<&PluginVersionRegistration>,
) -> PluginVersionReport {
    let safe_source = validate_version_channel(source).unwrap_or_else(|_| "external".into());
    let safe_manifest_ver = manifest_version.and_then(|v| validate_version_token(v).ok());
    if !enabled {
        return PluginVersionReport {
            name: name.to_string(),
            label: reg.and_then(|r| r.label.clone()),
            enabled: false,
            source: safe_source,
            version: safe_manifest_ver.or_else(|| reg.and_then(|r| r.installed_version.clone())),
            available_version: None,
            update_available: false,
            status: VersionUpdateState::Unconfigured,
            summary: None,
            channel: None,
            release_url: None,
            checked_at_ms: None,
            registered: false,
        };
    }
    let version = reg
        .and_then(|r| r.installed_version.clone())
        .or(safe_manifest_ver);
    let available_version = reg.and_then(|r| r.available_version.clone());
    let mut status = reg.map_or(VersionUpdateState::Unconfigured, |r| r.status);
    if status == VersionUpdateState::UpdateAvailable {
        if available_version.is_none() {
            status = VersionUpdateState::Unknown;
        } else if version.is_some() && version == available_version {
            status = VersionUpdateState::UpToDate;
        }
    }
    PluginVersionReport {
        name: name.to_string(),
        label: reg.and_then(|r| r.label.clone()),
        enabled: true,
        source: safe_source,
        version,
        available_version,
        update_available: status == VersionUpdateState::UpdateAvailable,
        status,
        summary: reg.and_then(|r| r.summary.clone()),
        channel: reg.and_then(|r| r.channel.clone()),
        release_url: reg.and_then(|r| r.release_url.clone()),
        checked_at_ms: reg.and_then(|r| r.checked_at_ms),
        registered: reg.is_some(),
    }
}

#[derive(Default)]
struct PluginVersionStore {
    host: BTreeMap<String, PluginVersionRegistration>,
    runtime: BTreeMap<String, PluginVersionRegistration>,
}

fn insert_bounded(
    map: &mut BTreeMap<String, PluginVersionRegistration>,
    reg: PluginVersionRegistration,
) -> Result<bool, String> {
    if !map.contains_key(&reg.plugin) && map.len() >= MAX_REGISTERED_PLUGIN_VERSIONS {
        return Err(format!(
            "plugin version registry reached limit ({MAX_REGISTERED_PLUGIN_VERSIONS})"
        ));
    }
    let changed = map.get(&reg.plugin) != Some(&reg);
    if changed {
        map.insert(reg.plugin.clone(), reg);
    }
    Ok(changed)
}

/// Thread-safe, bounded registry separating in-process host registrations from ephemeral OOP
/// runtime registrations (so stopping/removing an OOP plugin never wipes host entries).
#[derive(Clone, Default)]
pub struct PluginVersionRegistry(Arc<Mutex<PluginVersionStore>>);

impl std::fmt::Debug for PluginVersionRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PluginVersionRegistry(..)")
    }
}

impl PluginVersionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Registers or replaces an in-process/host plugin version entry. Returns `true` if changed.
    pub fn register(&self, plugin: &str, input: PluginVersionInput) -> Result<bool, String> {
        let reg = validate_plugin_version_input(plugin, input)?;
        let mut g = lock_or_recover(&self.0);
        insert_bounded(&mut g.host, reg)
    }

    /// Removes an in-process/host plugin version entry.
    pub fn unregister(&self, plugin: &str) -> bool {
        lock_or_recover(&self.0).host.remove(plugin).is_some()
    }

    /// Registers or replaces an OOP runtime plugin version entry bound to `plugin`.
    pub fn register_runtime(&self, plugin: &str, input: PluginVersionInput) -> Result<bool, String> {
        let reg = validate_plugin_version_input(plugin, input)?;
        let mut g = lock_or_recover(&self.0);
        insert_bounded(&mut g.runtime, reg)
    }

    /// Parses, validates, and records a JSON payload from `host/plugin_version` or `plugin.version`.
    pub fn register_runtime_json(&self, plugin: &str, params: Value) -> Result<bool, String> {
        let input: PluginVersionInput = serde_json::from_value(params)
            .map_err(|e| format!("invalid plugin version payload: {}", redact_secrets(&e.to_string())))?;
        self.register_runtime(plugin, input)
    }

    /// Clears only the ephemeral OOP runtime registration for `plugin`.
    pub fn clear_runtime(&self, plugin: &str) -> bool {
        lock_or_recover(&self.0).runtime.remove(plugin).is_some()
    }

    /// Returns only in-process/host registrations (safe across secondary stores).
    pub fn host_snapshot(&self) -> BTreeMap<String, PluginVersionRegistration> {
        lock_or_recover(&self.0).host.clone()
    }

    /// Returns merged registrations with OOP runtime entries overriding host entries.
    pub fn snapshot(&self) -> BTreeMap<String, PluginVersionRegistration> {
        let g = lock_or_recover(&self.0);
        let mut out = g.host.clone();
        for (k, v) in &g.runtime {
            out.insert(k.clone(), v.clone());
        }
        out
    }
}

#[cfg(test)]
mod version_registry_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn version_tokens_and_release_urls_fail_closed() {
        for ok in ["0.1.0", "v1.2.3-rc.1+build.4", "rev/105", "12:34:56:78", "2026.12.24"] {
            assert_eq!(validate_version_token(ok).as_deref(), Ok(ok), "{ok}");
        }
        let too_long = "1".repeat(MAX_VERSION_TOKEN_LEN + 1);
        for bad in [
            "",
            "/opt/bin/app",
            "a/b/c",
            "rev/",
            "../1.0.0",
            "1..2",
            "https://example.com",
            "C:/app",
            "C:\\app",
            "1.0 0",
            "1.0\n0",
            "sk-test-1234567890abcdef",
            too_long.as_str(),
        ] {
            assert!(validate_version_token(bad).is_err(), "expected err for {bad:?}");
        }

        assert_eq!(
            validate_release_url("https://releases.example.com/v1.2.0#notes").as_deref(),
            Ok("https://releases.example.com/v1.2.0#notes")
        );
        let long_url = format!("https://example.com/{}", "a".repeat(MAX_VERSION_RELEASE_URL_LEN));
        for bad in [
            "http://releases.example.com/v1",
            "javascript:alert(1)",
            "https://user:pass@releases.example.com/v1",
            "https://token@releases.example.com/v1",
            "https://localhost/v1",
            "https://127.0.0.1/v1",
            "https://10.0.0.1/v1",
            "https://svc.internal/v1",
            "https://svc.local/v1",
            "https://intranet/v1",
            "https://releases.example.com/v1?api_key=supersecret12345",
            "https://releases.example.com/v\\1",
            long_url.as_str(),
        ] {
            assert!(validate_release_url(bad).is_err(), "expected err for {bad:?}");
        }
    }

    #[test]
    fn sanitize_text_scrubs_secrets_userinfo_paths_and_internal_hosts() {
        let raw = "See rev/42 at /var/lib/app, ~/cfg, C:\\Users\\dev, file:///etc/hosts, \
                   https://alice@example.com/r https://u:p@example.com/s \
                   https://box.internal/x node.local\nsk-test-1234567890abcdef";
        let clean = sanitize_version_text(raw, MAX_VERSION_SUMMARY_CHARS).unwrap();
        assert!(clean.contains("rev/42"), "{clean}");
        for leak in [
            "/var/lib/app",
            "~/cfg",
            "C:\\Users\\dev",
            "file:///etc/hosts",
            "alice@",
            "u:p@",
            "box.internal",
            "node.local",
            "sk-test-1234567890abcdef",
            "\n",
        ] {
            assert!(!clean.contains(leak), "leaked {leak:?} in {clean}");
        }
        let trunc = sanitize_version_text(&"x".repeat(400), 16).unwrap();
        assert_eq!(trunc.chars().count(), 16);
        assert!(trunc.ends_with('\u{2026}'));
    }

    #[test]
    fn manifest_versioning_and_registry_enforce_bounds_and_isolation() {
        assert_eq!(parse_manifest_versioning("alpha", "name = \"alpha\"\nversion = \"1.0.0\"\n").unwrap(), None);
        let same = parse_manifest_versioning(
            "alpha",
            "[versioning]\ninstalled_version = \"1.0.0\"\navailable_version = \"1.0.0\"\nstatus = \"update_available\"\n",
        )
        .unwrap()
        .unwrap();
        assert_eq!(same.status, VersionUpdateState::UpToDate);
        assert!(parse_manifest_versioning("alpha", "[versioning]\nstatus = \"update_available\"\n").is_err());
        assert!(parse_manifest_versioning("alpha", "[versioning]\nchecked_at_ms = -1\n").is_err());
        assert!(parse_manifest_versioning("alpha", "[versioning]\nplugin = \"other\"\n").is_err());
        let big = format!("[versioning]\nsummary = \"{}\"\n", "a".repeat(MAX_VERSION_SUMMARY_CHARS + 1));
        assert!(parse_manifest_versioning("alpha", &big).is_err());

        let reg = PluginVersionRegistry::new();
        assert!(reg
            .register(
                "alpha",
                PluginVersionInput {
                    installed_version: Some("1.0.0".into()),
                    status: Some(VersionUpdateState::UpToDate),
                    ..Default::default()
                },
            )
            .unwrap());
        assert!(reg
            .register_runtime_json("alpha", json!({ "plugin": "beta", "installed_version": "9.9.9" }))
            .is_err());
        assert!(reg
            .register_runtime_json(
                "alpha",
                json!({ "installed_version": "1.0.0", "available_version": "1.1.0", "status": "update_available" }),
            )
            .unwrap());
        assert_eq!(reg.snapshot()["alpha"].status, VersionUpdateState::UpdateAvailable);
        assert_eq!(reg.host_snapshot()["alpha"].status, VersionUpdateState::UpToDate);
        assert!(reg.clear_runtime("alpha"));
        assert_eq!(reg.snapshot()["alpha"].status, VersionUpdateState::UpToDate);

        for i in 1..MAX_REGISTERED_PLUGIN_VERSIONS {
            reg.register(&format!("p-{i}"), PluginVersionInput::default()).unwrap();
        }
        assert!(reg.register("overflow", PluginVersionInput::default()).is_err());
        assert!(reg
            .register(
                "alpha",
                PluginVersionInput {
                    installed_version: Some("1.2.0".into()),
                    ..Default::default()
                },
            )
            .unwrap());
    }

    #[test]
    fn server_summary_and_plugin_report_handle_disabled_and_path_latest() {
        let st = UpdateStatus {
            available: true,
            status: "available".into(),
            current: Some("rev/10".into()),
            latest: Some("/opt/secret/target".into()),
            summary: Some(format!("Updated in /opt/secret {}", "z".repeat(300))),
            channel: "stable".into(),
            can_apply: true,
            logs: vec!["sensitive log".into()],
            ..Default::default()
        };
        let ro = summarize_server_update(&st, false);
        assert_eq!(ro.status, VersionUpdateState::UpdateAvailable);
        assert!(ro.available);
        assert_eq!(ro.available_version, None);
        assert!(!ro.can_check && !ro.can_apply);
        let sum = ro.summary.unwrap();
        assert!(!sum.contains("/opt/secret"));
        assert_eq!(sum.chars().count(), MAX_VERSION_SUMMARY_CHARS);

        let reg = validate_plugin_version_input(
            "alpha",
            PluginVersionInput {
                available_version: Some("1.0.0".into()),
                status: Some(VersionUpdateState::UpdateAvailable),
                summary: Some("notes".into()),
                release_url: Some("https://example.com/r".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let aligned = build_plugin_version_report("alpha", true, "/bad/src", Some("1.0.0"), Some(&reg));
        assert_eq!(aligned.source, "external");
        assert_eq!(aligned.status, VersionUpdateState::UpToDate);
        assert!(!aligned.update_available);

        let disabled = build_plugin_version_report("alpha", false, "builtin", Some("0.9.0"), Some(&reg));
        assert!(!disabled.enabled && !disabled.update_available && !disabled.registered);
        assert_eq!(disabled.version.as_deref(), Some("0.9.0"));
        assert!(disabled.available_version.is_none() && disabled.release_url.is_none() && disabled.summary.is_none());
    }
}

