//! Isolated candidate staging, streamed secret-scrubbed build execution,
//! SQLite pre-swap backup helper, and ephemeral loopback canary verification (`U3`).

use super::{
    cleanup_staging_slot_dir, create_staging_slot_dir, ensure_private_dir_strict, now_epoch_ms,
    read_slot_manifest, validate_run_id, validate_slot_id, write_slot_manifest, SlotManifest,
    SuperviseLayout,
};
use crate::pkg::archive::validate_bundle_rel_path;
use crate::runtime::{
    scrub_child_env, scrub_std_child_env, write_file_atomic_mode, ChildProcessGroup,
};
use flate2::read::GzDecoder;
use impromptu_core::pkg::runtime::{is_loopback_host, parse_toml_str};
use impromptu_core::redact::redact_secrets;
use impromptu_postgres_store::{
    backup_postgres_env_file, run_backup, BackupOptions, BackupReport, DEFAULT_BACKUP_KEEP,
};
use impromptu_services::auto_update::{
    build_detector, build_updater, current_release_archive_triple,
    download_and_verify_release_archive, extract_sha256sums_entry, is_valid_executable_header,
    load_upgrade_config, parse_canonical_semver, read_active_head_sync_lock,
    release_archive_filename, sanitize_version_text, summarize_server_update,
    validate_release_base_url, validate_release_tag, validate_release_url, validate_version_token,
    wait_for_readyz, DetectorConfig, GitHubReleaseDetector, ReleaseDownloadSpec,
    ServerUpdateSummary, UpdateCandidate, UpdateCatalogSnapshot, UpdateDetector, UpdateSourceMode,
    UpdateStatus, UpdaterConfig, UpgradeConfig, VerifiedReleaseArchive, VersionUpdateState,
    DEFAULT_GITHUB_API_BASE, DEFAULT_GITHUB_RELEASE_REPO, DEFAULT_MAX_STAGING_DISK_MB,
    DEFAULT_RELEASE_BASE_URL, DEFAULT_SIGNING_PUBKEY_PATH, INSTALL_METADATA_FILENAME,
    MAX_SHA256SUMS_BYTES, MAX_VERSION_SUMMARY_CHARS,
};
use impromptu_services::plugin_setup::is_blocked_probe_host;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStageKind {
    AcquiringLock,
    Staging,
    Building,
    Canary,
    BackingUp,
    Draining,
    Stopping,
    Swapping,
    Restarting,
    Soaking,
    RollingBack,
    Complete,
    Failed,
}

/// Outcome of a single timed upgrade phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Ok,
    Failed,
    Cancelled,
}

/// Structured wall-clock timing for one executed upgrade phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTiming {
    pub name: String,
    pub elapsed_ms: u64,
    pub status: StepStatus,
}

/// Lifecycle marker attached to an [`UpdateStageEvent`] when a timed phase starts or settles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum UpdateStepSignal {
    Started {
        name: String,
        label: String,
    },
    Finished {
        timing: StepTiming,
        label: String,
    },
}

/// Converts a [`Duration`] to whole milliseconds, saturating at `u64::MAX`.
pub fn duration_to_ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStageEvent {
    pub run_id: String,
    pub stage: UpdateStageKind,
    pub message: String,
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<UpdateStepSignal>,
}

/// Scans an ANSI escape sequence beginning at `start`, returning `(end, is_safe_sgr)`.
/// Only plain CSI SGR sequences (`ESC [ [0-9;]* m`) are marked safe; cursor movement,
/// screen clears, private-mode CSI, OSC (including OSC-8 hyperlinks), and bare ESC are not.
fn scan_ansi_escape(bytes: &[u8], start: usize) -> Option<(usize, bool)> {
    if bytes.get(start) != Some(&0x1b) {
        return None;
    }
    let Some(&next) = bytes.get(start + 1) else {
        return Some((bytes.len(), false));
    };
    match next {
        b'[' => {
            let mut j = start + 2;
            while j < bytes.len() && (0x20..=0x3f).contains(&bytes[j]) {
                j += 1;
            }
            if j >= bytes.len() || !(0x40..=0x7e).contains(&bytes[j]) {
                return Some((j, false));
            }
            let is_sgr = bytes[j] == b'm'
                && bytes[start + 2..j].iter().all(|b| b.is_ascii_digit() || *b == b';');
            Some((j + 1, is_sgr))
        }
        b']' => {
            let mut j = start + 2;
            while j < bytes.len() {
                if bytes[j] == 0x07 {
                    return Some((j + 1, false));
                }
                if bytes[j] == 0x1b && bytes.get(j + 1) == Some(&b'\\') {
                    return Some((j + 2, false));
                }
                j += 1;
            }
            Some((bytes.len(), false))
        }
        0x40..=0x5f => Some((start + 2, false)),
        _ => Some((start + 1, false)),
    }
}

/// Strips all ANSI CSI, OSC (e.g. OSC-8 hyperlinks), and stray `ESC` sequences from `raw`.
pub fn strip_ansi_sequences(raw: &str) -> String {
    if !raw.as_bytes().contains(&0x1b) {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some((end, _)) = scan_ansi_escape(bytes, i) {
            i = end;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Keeps only safe ANSI SGR color/style sequences (`ESC [ [0-9;]* m`) and leading indentation,
/// dropping non-SGR CSI/OSC escapes, replacing other control bytes (except `\t`) with spaces,
/// and appending a reset (`ESC [ 0 m`) if a line leaves an SGR attribute open.
pub fn sanitize_ansi_sgr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut sgr_open = false;
    while i < bytes.len() {
        if let Some((end, is_sgr)) = scan_ansi_escape(bytes, i) {
            if is_sgr {
                let seq = &raw[i..end];
                out.push_str(seq);
                sgr_open = seq != "\x1b[0m" && seq != "\x1b[m";
            }
            i = end;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        if ch == '\r' || ch == '\n' || (ch.is_control() && ch != '\t') {
            out.push(' ');
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    let trimmed_len = out.trim_end_matches([' ', '\t']).len();
    out.truncate(trimmed_len);
    if sgr_open {
        out.push_str("\x1b[0m");
    }
    out
}

/// Scrubs ANSI escapes, bearer tokens, API keys, PEM keys, URL credentials, and control bytes
/// from a streamed build or updater log line (`INV-UPD-07`).
pub fn scrub_update_log_line(raw: &str) -> String {
    let stripped = strip_ansi_sequences(raw);
    let single_line: String = stripped
        .chars()
        .map(|c| match c {
            '\r' | '\n' => ' ',
            c if c.is_control() && c != '\t' => ' ',
            c => c,
        })
        .collect();
    redact_secrets(single_line.trim())
}

/// Scrubs secrets and unsafe control/escape sequences while preserving safe ANSI SGR colors
/// and leading indentation (for aligned Cargo/rustc diagnostics). If redacting the
/// ANSI-stripped text changes it, returns the redacted plain text so ANSI codes split across
/// a secret token can never bypass `INV-UPD-07`.
pub fn scrub_update_log_line_ansi(raw: &str) -> String {
    let sanitized = sanitize_ansi_sgr(raw);
    let plain = strip_ansi_sequences(&sanitized);
    let redacted = redact_secrets(&plain);
    if redacted != plain {
        redacted
    } else {
        sanitized
    }
}

pub(crate) fn emit_stage(
    tx: Option<&mpsc::UnboundedSender<UpdateStageEvent>>,
    run_id: &str,
    stage: UpdateStageKind,
    slot_id: Option<&str>,
    raw_message: impl AsRef<str>,
) {
    if let Some(sender) = tx {
        let _ = sender.send(UpdateStageEvent {
            run_id: run_id.to_string(),
            stage,
            message: scrub_update_log_line(raw_message.as_ref()),
            timestamp_ms: now_epoch_ms(),
            slot_id: slot_id.map(str::to_string),
            step: None,
        });
    }
}

/// Emits paired [`UpdateStepSignal::Started`] / [`UpdateStepSignal::Finished`] events and returns
/// authoritative [`StepTiming`] records for an upgrade run.
#[derive(Clone, Copy)]
pub(crate) struct StepEmitter<'a> {
    pub(crate) tx: Option<&'a mpsc::UnboundedSender<UpdateStageEvent>>,
    pub(crate) run_id: &'a str,
    pub(crate) slot_id: &'a str,
}

impl StepEmitter<'_> {
    fn send(&self, stage: UpdateStageKind, label: &str, signal: UpdateStepSignal) {
        if let Some(sender) = self.tx {
            let _ = sender.send(UpdateStageEvent {
                run_id: self.run_id.to_string(),
                stage,
                message: scrub_update_log_line(label),
                timestamp_ms: now_epoch_ms(),
                slot_id: Some(self.slot_id.to_string()),
                step: Some(signal),
            });
        }
    }

    pub(crate) fn start(&self, stage: UpdateStageKind, name: &str, label: &str) -> Instant {
        let clean = scrub_update_log_line(label);
        self.send(
            stage,
            &clean,
            UpdateStepSignal::Started { name: name.to_string(), label: clean.clone() },
        );
        Instant::now()
    }

    pub(crate) fn finish(
        &self,
        stage: UpdateStageKind,
        name: &str,
        label: &str,
        started: Instant,
        status: StepStatus,
    ) -> StepTiming {
        let timing = StepTiming {
            name: name.to_string(),
            elapsed_ms: duration_to_ms(started.elapsed()),
            status,
        };
        let clean = scrub_update_log_line(label);
        self.send(
            stage,
            &clean,
            UpdateStepSignal::Finished { timing: timing.clone(), label: clean.clone() },
        );
        timing
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CandidateSource {
    SourceBuild {
        repo_dir: PathBuf,
        #[serde(default)]
        build_cmd: Option<Vec<String>>,
        #[serde(default)]
        cargo_target_dir: Option<PathBuf>,
        #[serde(default)]
        skip_frontend: bool,
        #[serde(default)]
        target_rev: Option<String>,
    },
    StagedBinary {
        bin_path: PathBuf,
        #[serde(default)]
        ui_dir: Option<PathBuf>,
        #[serde(default)]
        target_rev: Option<String>,
    },
    PreStagedDir {
        staging_dir: PathBuf,
    },
    /// Signed pre-built release archive (`SHA256SUMS.sig` Ed25519 + streaming SHA-256 +
    /// two-pass streaming `tar.gz` audit/extract, `specs/cloud.md` §2.2, §5.5, `INV-CLOUD-02`).
    ReleaseArtifact {
        release_base_url: String,
        tag: String,
        #[serde(default)]
        target_triple: Option<String>,
        signing_pubkey_path: PathBuf,
        #[serde(default)]
        max_staging_disk_mb: Option<u64>,
        #[serde(default)]
        allow_loopback_http: bool,
    },
}

/// CLI / IPC inputs resolved into a [`CandidateSource`] against `[upgrade]` policy.
#[derive(Debug, Clone, Default)]
pub struct CandidateSourceInput {
    pub staging_dir: Option<PathBuf>,
    pub bin_path: Option<PathBuf>,
    pub ui_dir: Option<PathBuf>,
    pub repo_dir: Option<PathBuf>,
    pub target_rev: Option<String>,
    pub skip_frontend: bool,
}

fn check_optional_config_file(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("failed inspecting config '{}': {e}", path.display())),
    }
    let meta = fs::metadata(path)
        .map_err(|e| format!("failed resolving config '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("config path '{}' is not a regular file", path.display()));
    }
    Ok(true)
}

/// Loads `[upgrade]` strictly from `layout.config_path` (or `layout.config_dir/config.toml` when
/// present), returning `UpgradeConfig::default()` only when the path does not exist (failing
/// closed on unreadable paths, broken symlinks, or non-regular files) without probing the ambient
/// home directory.
pub fn load_layout_upgrade_config(layout: &SuperviseLayout) -> Result<UpgradeConfig, String> {
    if let Some(ref p) = layout.config_path {
        let has_cfg = check_optional_config_file(p)?;
        let has_meta = p.file_name().is_some()
            && check_optional_config_file(&p.with_file_name(INSTALL_METADATA_FILENAME))?;
        if has_cfg || has_meta {
            return load_upgrade_config(Some(p));
        }
        return Ok(UpgradeConfig::default());
    }
    let candidate = layout.config_dir.join("config.toml");
    let has_cfg = check_optional_config_file(&candidate)?;
    let has_meta = check_optional_config_file(&layout.config_dir.join(INSTALL_METADATA_FILENAME))?;
    if has_cfg || has_meta {
        return load_upgrade_config(Some(&candidate));
    }
    Ok(UpgradeConfig::default())
}

/// Resolves a [`CandidateSource`] while enforcing `[upgrade].allow_source_build` and
/// `[upgrade].mode = "release_artifact"` (`E_SOURCE_BUILD_DISABLED`, `INV-CLOUD-12`).
pub fn resolve_candidate_source_for_config(
    cfg: &UpgradeConfig,
    input: CandidateSourceInput,
) -> Result<CandidateSource, String> {
    if input.repo_dir.is_some() {
        cfg.require_source_build_allowed()?;
    }
    if let Some(dir) = input.staging_dir {
        return Ok(CandidateSource::PreStagedDir { staging_dir: dir });
    }
    if let Some(bin_path) = input.bin_path {
        return Ok(CandidateSource::StagedBinary {
            bin_path,
            ui_dir: input.ui_dir,
            target_rev: input.target_rev,
        });
    }
    if let Some(repo_dir) = input.repo_dir {
        cfg.require_source_build_allowed()?;
        return Ok(CandidateSource::SourceBuild {
            repo_dir,
            build_cmd: None,
            cargo_target_dir: None,
            skip_frontend: input.skip_frontend,
            target_rev: input.target_rev,
        });
    }
    if cfg.is_release_artifact_mode() {
        let tag = input
            .target_rev
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "release_artifact mode requires --target-rev <vX.Y.Z> (or --bin / --staging-dir)"
                    .to_string()
            })?;
        return Ok(CandidateSource::ReleaseArtifact {
            release_base_url: cfg
                .release_base_url
                .clone()
                .unwrap_or_else(|| DEFAULT_RELEASE_BASE_URL.to_string()),
            tag,
            target_triple: None,
            signing_pubkey_path: cfg
                .signing_pubkey_path
                .clone()
                .unwrap_or_else(|| PathBuf::from(DEFAULT_SIGNING_PUBKEY_PATH)),
            max_staging_disk_mb: Some(cfg.max_staging_disk_mb),
            allow_loopback_http: false,
        });
    }
    cfg.require_source_build_allowed()?;
    let repo_dir = std::env::current_dir().map_err(|e| format!("failed resolving cwd: {e}"))?;
    Ok(CandidateSource::SourceBuild {
        repo_dir,
        build_cmd: None,
        cargo_target_dir: None,
        skip_frontend: input.skip_frontend,
        target_rev: input.target_rev,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedSlotReport {
    pub run_id: String,
    pub slot_id: String,
    pub staging_dir: PathBuf,
    pub bin_path: PathBuf,
    pub bin_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_rev: Option<String>,
    pub canary_passed: bool,
    pub manifest: SlotManifest,
}

pub(crate) fn run_sqlite_backup(src: &Path, dst: &Path) -> Result<String, String> {
    crate::builtins::backup_sqlite_store_file(src, dst)
}

fn layout_config_file(layout: &SuperviseLayout) -> Result<Option<PathBuf>, String> {
    if let Some(ref p) = layout.config_path {
        if check_optional_config_file(p)? {
            return Ok(Some(p.clone()));
        }
        return Ok(None);
    }
    let candidate = layout.config_dir.join("config.toml");
    Ok(check_optional_config_file(&candidate)?.then_some(candidate))
}

fn config_declared_store_backend(cfg_path: &Path) -> Result<Option<String>, String> {
    let raw = fs::read_to_string(cfg_path)
        .map_err(|e| format!("failed reading '{}': {e}", cfg_path.display()))?;
    let doc: toml::Value = parse_toml_str(&raw)?;
    Ok(doc
        .get("store")
        .and_then(|s| s.get("backend"))
        .and_then(toml::Value::as_str)
        .map(|b| b.trim().to_ascii_lowercase())
        .filter(|b| !b.is_empty()))
}

/// Resolves the trusted server-side directory containing `pg_dump` and `pg_restore` from
/// `IMP_PG_BIN_DIR` (falling back to `/usr/bin`). Never derived from remote request payloads.
pub fn resolve_server_pg_bin_dir() -> PathBuf {
    std::env::var("IMP_PG_BIN_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map_or_else(|| PathBuf::from("/usr/bin"), PathBuf::from)
}

/// Detects PostgreSQL pre-migrate backup settings from `layout` (`[store].backend = "postgres"`,
/// or an existing `postgres.env` in `config_dir` / `state_dir/config` when `[store].backend` is
/// unset). Explicit non-PostgreSQL backends (such as `"sqlite"`) return `Ok(None)` even if a
/// leftover `postgres.env` remains on disk after rollback.
pub fn detect_postgres_pre_migrate_backup(
    layout: &SuperviseLayout,
) -> Result<Option<BackupOptions>, String> {
    let cfg_file = layout_config_file(layout)?;
    let declared_backend = match cfg_file.as_deref() {
        Some(p) => config_declared_store_backend(p)?,
        None => None,
    };
    let env_file = [
        layout.config_dir.join("postgres.env"),
        layout.state_dir.join("config/postgres.env"),
    ]
    .into_iter()
    .find(|p| p.is_file());
    match (declared_backend.as_deref(), env_file) {
        (Some("postgres"), None) => Err(format!(
            "pre-migrate PostgreSQL backup required ([store].backend = \"postgres\"), but no postgres.env found in '{}'",
            layout.config_dir.display()
        )),
        (Some("postgres") | None, Some(env_file)) => {
            let pg_bin_dir = resolve_server_pg_bin_dir();
            Ok(Some(BackupOptions {
                env_file,
                pg_bin_dir,
                out_dir: layout.backups_dir.join("postgres"),
                keep: DEFAULT_BACKUP_KEEP,
                dry_run: false,
                expected_schema: None,
                config_path: cfg_file,
            }))
        }
        (None, None) | (Some(_), _) => Ok(None),
    }
}

/// Executes a locked, SHA-256-verified in-process PostgreSQL `pg_dump` backup (plus `0600`
/// `postgres.env.bak`) via [`impromptu_postgres_store::run_backup`] (`INV-CLOUD-12`).
pub fn run_postgres_pre_migrate_backup(opts: &BackupOptions) -> Result<BackupReport, String> {
    let report = run_backup(opts)?;
    if !opts.dry_run {
        if !report.dump_path.is_file() {
            return Err(format!(
                "pre-migrate PostgreSQL backup missing dump file '{}'",
                report.dump_path.display()
            ));
        }
        if opts.env_file.is_file() {
            let _ = backup_postgres_env_file(&opts.env_file, &opts.out_dir)?;
        }
    }
    Ok(report)
}

const STREAM_BUF_BYTES: usize = 64 * 1024;
const MAX_RELEASE_TAR_ENTRIES: usize = 4096;
const TAR_SPECIAL_MODE_BITS: u64 = 0o7000;

fn tar_cstr(bytes: &[u8]) -> Result<&str, String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).map_err(|_| "non-UTF8 tar header field".to_string())
}

fn tar_octal(bytes: &[u8]) -> Result<u64, String> {
    let raw = tar_cstr(bytes)?.trim_matches(|c: char| c == ' ' || c == '\0');
    if raw.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(raw, 8).map_err(|e| format!("invalid tar octal field '{raw}': {e}"))
}

fn verify_tar_checksum(hdr: &[u8; 512]) -> Result<(), String> {
    let expected = tar_octal(&hdr[148..156])?;
    let sum: u64 = hdr
        .iter()
        .enumerate()
        .map(|(i, &b)| if (148..156).contains(&i) { u64::from(b' ') } else { u64::from(b) })
        .sum();
    if sum != expected {
        return Err(format!("tar header checksum mismatch (expected {expected}, got {sum})"));
    }
    Ok(())
}

fn read_tar_header<R: Read>(reader: &mut R, hdr: &mut [u8; 512]) -> Result<bool, String> {
    let mut filled = 0usize;
    while filled < 512 {
        match reader.read(&mut hdr[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err("truncated tar header in release archive".into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("failed reading release archive: {e}")),
        }
    }
    Ok(true)
}

fn discard_exact<R: Read>(reader: &mut R, mut remaining: u64, buf: &mut [u8]) -> Result<(), String> {
    while remaining > 0 {
        let step = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        reader
            .read_exact(&mut buf[..step])
            .map_err(|e| format!("truncated release archive payload: {e}"))?;
        remaining -= step as u64;
    }
    Ok(())
}

fn stream_copy_exact<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    mut remaining: u64,
    buf: &mut [u8],
) -> Result<String, String> {
    let mut hasher = Sha256::new();
    while remaining > 0 {
        let step = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        reader
            .read_exact(&mut buf[..step])
            .map_err(|e| format!("truncated release archive payload: {e}"))?;
        hasher.update(&buf[..step]);
        writer
            .write_all(&buf[..step])
            .map_err(|e| format!("failed writing extracted release file: {e}"))?;
        remaining -= step as u64;
    }
    Ok(hex::encode(hasher.finalize()))
}

fn normalize_release_tar_path(raw: &str, is_dir: bool) -> Result<Option<String>, String> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.contains('\\')
        || raw.contains("//")
        || raw.chars().any(char::is_control)
    {
        return Err(format!("unsafe release archive path '{raw}'"));
    }
    let stripped = raw.strip_prefix("./").unwrap_or(raw);
    let trimmed = if is_dir { stripped.trim_end_matches('/') } else { stripped };
    if is_dir && (trimmed.is_empty() || trimmed == ".") {
        return Ok(None);
    }
    validate_bundle_rel_path(trimmed).map(Some)
}

fn scan_or_extract_release_tar_gz(
    tgz_path: &Path,
    pkg_name: &str,
    max_extract_bytes: u64,
    extract_into: Option<&Path>,
) -> Result<BTreeMap<String, String>, String> {
    let file = fs::File::open(tgz_path)
        .map_err(|e| format!("failed opening release archive '{}': {e}", tgz_path.display()))?;
    let mut dec = GzDecoder::new(BufReader::with_capacity(STREAM_BUF_BYTES, file));
    let mut hdr = [0u8; 512];
    let mut buf = vec![0u8; STREAM_BUF_BYTES];
    let mut seen = BTreeSet::new();
    let mut extracted = BTreeMap::new();
    let mut entries = 0usize;
    let mut total_bytes = 0u64;
    let mut saw_imp_bin = false;
    let pkg_prefix = format!("{pkg_name}/");

    while read_tar_header(&mut dec, &mut hdr)? {
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        verify_tar_checksum(&hdr)?;
        entries += 1;
        if entries > MAX_RELEASE_TAR_ENTRIES {
            return Err(format!(
                "release archive exceeds max entry count ({MAX_RELEASE_TAR_ENTRIES})"
            ));
        }

        let typeflag = hdr[156];
        let name = tar_cstr(&hdr[..100])?;
        let prefix = tar_cstr(&hdr[345..500])?;
        let raw_path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let mode = tar_octal(&hdr[100..108])?;
        if mode & TAR_SPECIAL_MODE_BITS != 0 {
            return Err(format!(
                "unsafe release archive entry '{raw_path}' has setuid/setgid/sticky mode 0o{mode:o}"
            ));
        }
        let size = tar_octal(&hdr[124..136])?;
        let is_dir = match typeflag {
            b'5' => {
                if size != 0 {
                    return Err(format!(
                        "unsafe release archive directory '{raw_path}' has non-zero size ({size})"
                    ));
                }
                true
            }
            b'0' | b'\0' => false,
            other => {
                return Err(format!(
                    "unsafe release archive entry '{raw_path}' with disallowed typeflag 0x{other:02x} (symlinks/hardlinks/special files rejected)"
                ));
            }
        };

        let Some(clean) = normalize_release_tar_path(&raw_path, is_dir)? else {
            continue;
        };
        if is_dir {
            if clean != pkg_name && !clean.starts_with(&pkg_prefix) {
                return Err(format!(
                    "release archive directory '{clean}' escapes expected root '{pkg_name}/'"
                ));
            }
            continue;
        }

        let rel = clean.strip_prefix(&pkg_prefix).ok_or_else(|| {
            format!("release archive entry '{clean}' escapes expected root '{pkg_name}/'")
        })?;
        if !seen.insert(clean.clone()) {
            return Err(format!("duplicate release archive entry '{clean}' rejected"));
        }
        total_bytes = total_bytes
            .checked_add(size)
            .filter(|&t| t <= max_extract_bytes)
            .ok_or_else(|| {
                format!("release archive exceeds max staging disk budget ({max_extract_bytes} bytes)")
            })?;

        let is_imp_bin = rel == "bin/imp";
        let is_ui_asset = rel.starts_with("ui/");
        if is_imp_bin {
            if size == 0 {
                return Err("release archive entry 'bin/imp' is empty".into());
            }
            saw_imp_bin = true;
        }

        if let (Some(dest_root), true) = (extract_into, is_imp_bin || is_ui_asset) {
            let dst = dest_root.join(rel);
            let parent = dst.parent().ok_or_else(|| format!("invalid extract path '{rel}'"))?;
            ensure_private_dir_strict(parent)?;
            let mut open_opts = fs::OpenOptions::new();
            open_opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open_opts.mode(if is_imp_bin { 0o755 } else { 0o644 });
            }
            let mut out = open_opts
                .open(&dst)
                .map_err(|e| format!("failed creating '{}': {e}", dst.display()))?;
            let sha = stream_copy_exact(&mut dec, &mut out, size, &mut buf)?;
            out.sync_all()
                .map_err(|e| format!("failed syncing '{}': {e}", dst.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    &dst,
                    fs::Permissions::from_mode(if is_imp_bin { 0o755 } else { 0o644 }),
                )
                .map_err(|e| format!("failed chmod '{}': {e}", dst.display()))?;
            }
            extracted.insert(rel.to_string(), sha);
        } else {
            discard_exact(&mut dec, size, &mut buf)?;
        }

        let rem = size % 512;
        if rem != 0 {
            discard_exact(&mut dec, 512 - rem, &mut buf)?;
        }
    }

    if !saw_imp_bin {
        return Err(format!("release archive is missing '{pkg_name}/bin/imp'"));
    }
    Ok(extracted)
}

/// Audits and extracts a verified `imp-<tag>-<triple>.tar.gz` archive in two streaming passes
/// using a fixed `64 KiB` buffer (`<= 64 MiB` RSS, `INV-CLOUD-02`). Pass 1 rejects traversal,
/// absolute paths, symlinks, hardlinks, setuid/setgid/sticky bits, and special devices before
/// Pass 2 writes a single byte into `staging_dir`.
pub fn extract_release_tar_gz_streaming(
    tgz_path: &Path,
    pkg_name: &str,
    staging_dir: &Path,
    max_extract_bytes: u64,
) -> Result<BTreeMap<String, String>, String> {
    let clean_pkg = validate_bundle_rel_path(pkg_name)?;
    if clean_pkg.contains('/') {
        return Err(format!("invalid release package root '{pkg_name}'"));
    }
    // Pass 1: full archive audit, 0 files written.
    scan_or_extract_release_tar_gz(tgz_path, &clean_pkg, max_extract_bytes, None)?;
    // Pass 2: streaming unpack of `bin/imp` (0755) and optional `ui/**` (0644).
    scan_or_extract_release_tar_gz(tgz_path, &clean_pkg, max_extract_bytes, Some(staging_dir))
}

pub(crate) fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut f = fs::File::open(path)
        .map_err(|e| format!("failed opening '{}' for sha256: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("failed reading '{}' for sha256: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    rel_prefix: &str,
    files: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    ensure_private_dir_strict(dst)?;
    let entries = fs::read_dir(src)
        .map_err(|e| format!("failed reading directory '{}': {e}", src.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("failed stating '{}': {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlink '{}' in staged slot assets", path.display()));
        }
        let child_dst = dst.join(&name);
        let rel = if rel_prefix.is_empty() { name } else { format!("{rel_prefix}/{name}") };
        if meta.is_dir() {
            copy_dir_recursive(&path, &child_dst, &rel, files)?;
        } else if meta.is_file() {
            fs::copy(&path, &child_dst).map_err(|e| {
                format!("failed copying '{}' -> '{}': {e}", path.display(), child_dst.display())
            })?;
            files.insert(rel, sha256_file_hex(&child_dst)?);
        }
    }
    Ok(())
}

pub(crate) fn copy_executable_0755(src: &Path, dst: &Path) -> Result<(), String> {
    let resolved = fs::canonicalize(src)
        .map_err(|e| format!("missing candidate binary '{}': {e}", src.display()))?;
    let meta = fs::metadata(&resolved)
        .map_err(|e| format!("missing candidate binary '{}': {e}", src.display()))?;
    if !meta.is_file() {
        return Err(format!("candidate binary '{}' must resolve to a regular file", src.display()));
    }
    if fs::symlink_metadata(dst).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!("refusing to overwrite symlink target '{}'", dst.display()));
    }
    let parent = dst.parent().ok_or_else(|| format!("invalid target '{}'", dst.display()))?;
    ensure_private_dir_strict(parent)?;
    let seq = super::TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(".imp.tmp.{}.{seq}", std::process::id()));
    let mut reader = fs::File::open(&resolved)
        .map_err(|e| format!("failed opening candidate binary '{}': {e}", src.display()))?;
    let mut open_opts = fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.mode(0o755);
    }
    let copy_res = (|| -> Result<(), String> {
        let mut writer = open_opts
            .open(&tmp)
            .map_err(|e| format!("failed creating temp binary '{}': {e}", tmp.display()))?;
        std::io::copy(&mut reader, &mut writer)
            .map_err(|e| format!("failed copying candidate binary '{}': {e}", src.display()))?;
        writer
            .sync_all()
            .map_err(|e| format!("failed syncing candidate binary '{}': {e}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("failed chmod 0755 '{}': {e}", tmp.display()))?;
        }
        fs::rename(&tmp, dst)
            .map_err(|e| format!("failed installing candidate binary '{}': {e}", dst.display()))?;
        Ok(())
    })();
    if copy_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    copy_res
}

/// Cargo `--config` override keeping third-party dependencies at `opt-level = 2`
/// while first-party workspace crates compile quickly at `opt-level = 1`.
pub const CARGO_FAST_DEPS_OPT_CONFIG: &str = r#"profile.release.package."*".opt-level=2"#;
/// Default timeout for probing whether an installed `sccache` daemon is healthy.
pub const SCCACHE_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Host OS family governing OS-safe linker and debuginfo flags for local Cargo upgrades.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildHostOs {
    Linux,
    MacOs,
    Other,
}

impl BuildHostOs {
    pub const fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }
}

/// Linker selected for a local Cargo upgrade build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastLinker {
    /// Linux `mold` (`-C link-arg=-fuse-ld=mold`).
    Mold,
    /// Linux `lld` (`-C link-arg=-fuse-ld=lld`).
    Lld,
    /// Host/toolchain default (native Apple `ld-prime` on macOS, `rustc` default on Linux).
    Default,
}

impl FastLinker {
    pub const fn rustflag(self) -> Option<&'static str> {
        match self {
            Self::Mold => Some("-C link-arg=-fuse-ld=mold"),
            Self::Lld => Some("-C link-arg=-fuse-ld=lld"),
            Self::Default => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Mold => "mold",
            Self::Lld => "lld",
            Self::Default => "default",
        }
    }
}

/// Snapshot of caller environment signals used to resolve [`FastCargoBuild`] deterministically.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CargoBuildEnv {
    pub os: Option<BuildHostOs>,
    pub path: Option<OsString>,
    /// `Some("")` means explicitly disabled by the caller and is never overridden.
    pub rustc_wrapper: Option<String>,
    pub cargo_build_rustc_wrapper: Option<String>,
    pub rustflags: Option<String>,
    pub cargo_encoded_rustflags: Option<String>,
    pub cargo_incremental: Option<String>,
    pub opt_level: Option<String>,
    pub lto: Option<String>,
    pub codegen_units: Option<String>,
    pub split_debuginfo: Option<String>,
    pub color: bool,
}

impl CargoBuildEnv {
    /// Captures the current process environment with an explicit ANSI color choice.
    pub fn from_process(color: bool) -> Self {
        let var_lossy = |k: &str| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned());
        Self {
            os: Some(BuildHostOs::current()),
            path: std::env::var_os("PATH"),
            rustc_wrapper: var_lossy("RUSTC_WRAPPER"),
            cargo_build_rustc_wrapper: var_lossy("CARGO_BUILD_RUSTC_WRAPPER"),
            rustflags: var_lossy("RUSTFLAGS"),
            cargo_encoded_rustflags: var_lossy("CARGO_ENCODED_RUSTFLAGS"),
            cargo_incremental: var_lossy("CARGO_INCREMENTAL"),
            opt_level: var_lossy("CARGO_PROFILE_RELEASE_OPT_LEVEL"),
            lto: var_lossy("CARGO_PROFILE_RELEASE_LTO"),
            codegen_units: var_lossy("CARGO_PROFILE_RELEASE_CODEGEN_UNITS"),
            split_debuginfo: var_lossy("CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO"),
            color,
        }
    }
}

/// Resolved non-secret environment variables and flags for a fast local Cargo upgrade build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastCargoBuild {
    pub envs: Vec<(String, String)>,
    pub linker: FastLinker,
    pub sccache: Option<PathBuf>,
    pub sccache_active: bool,
    pub incremental: bool,
    pub color: bool,
    pub opt_level: String,
    pub lto: String,
    pub codegen_units: String,
}

impl FastCargoBuild {
    pub const fn color_arg(&self) -> &'static str {
        if self.color {
            "always"
        } else {
            "never"
        }
    }

    /// Builds the targeted `cargo build --release -p <package> --bin <bin>` argv with
    /// third-party `opt-level = 2` and explicit `--color always|never`.
    pub fn cargo_build_argv(&self, package: &str, bin: &str) -> Vec<String> {
        vec![
            "cargo".to_string(),
            "build".to_string(),
            "--release".to_string(),
            "-p".to_string(),
            package.to_string(),
            "--bin".to_string(),
            bin.to_string(),
            "--config".to_string(),
            CARGO_FAST_DEPS_OPT_CONFIG.to_string(),
            "--color".to_string(),
            self.color_arg().to_string(),
        ]
    }

    /// Wraps an upgrade command `argv` with `env KEY=VAL ...` (without mutating the parent
    /// process environment) and, when the target command is directly `cargo build`, appends
    /// the third-party `opt-level = 2` `--config` and `--color` flags if absent.
    pub fn apply_to_command_argv(&self, argv: &[String]) -> Vec<String> {
        if argv.is_empty() {
            return Vec::new();
        }
        let has_plain_env_prefix = matches!(argv[0].as_str(), "env" | "/usr/bin/env")
            && !argv.get(1).is_some_and(|a| a.starts_with('-'));
        let (env_prog, existing_assigns, cmd_slice) = if has_plain_env_prefix {
            let mut idx = 1;
            while idx < argv.len() && env_assignment_key(&argv[idx]).is_some() {
                idx += 1;
            }
            (argv[0].as_str(), &argv[1..idx], &argv[idx..])
        } else {
            ("env", &[][..], argv)
        };

        let existing_keys: BTreeSet<&str> =
            existing_assigns.iter().filter_map(|s| env_assignment_key(s)).collect();
        let mut cmd = cmd_slice.to_vec();
        if is_direct_cargo_build(&cmd) {
            let insert_at = cmd.iter().position(|a| a == "--").unwrap_or(cmd.len());
            let head = &cmd[..insert_at];
            let has_deps_opt =
                head.iter().any(|a| a.contains(r#"profile.release.package."*".opt-level"#));
            let has_color = head.iter().any(|a| a == "--color" || a.starts_with("--color="));
            let mut extra = Vec::new();
            if !has_deps_opt {
                extra.push("--config".to_string());
                extra.push(CARGO_FAST_DEPS_OPT_CONFIG.to_string());
            }
            if !has_color {
                extra.push("--color".to_string());
                extra.push(self.color_arg().to_string());
            }
            cmd.splice(insert_at..insert_at, extra);
        }

        if self.envs.is_empty() && !has_plain_env_prefix {
            return cmd;
        }
        let mut out = Vec::with_capacity(1 + self.envs.len() + existing_assigns.len() + cmd.len());
        out.push(env_prog.to_string());
        for (k, v) in &self.envs {
            if !existing_keys.contains(k.as_str()) {
                out.push(format!("{k}={v}"));
            }
        }
        out.extend_from_slice(existing_assigns);
        if !self.color && existing_keys.contains("CARGO_TERM_COLOR") {
            out.push("CARGO_TERM_COLOR=never".to_string());
        }
        out.extend(cmd);
        out
    }

    /// Concise one-line description of the active build profile for upgrade banners.
    pub fn summary(&self) -> String {
        let mut parts = vec![
            format!("opt={} (deps 2)", self.opt_level),
            format!("lto={}", self.lto),
            format!("cgu={}", self.codegen_units),
        ];
        if self.sccache_active {
            parts.push("sccache".to_string());
        } else if self.incremental {
            parts.push("incremental".to_string());
        }
        if self.linker != FastLinker::Default {
            parts.push(format!("linker={}", self.linker.label()));
        }
        parts.join(", ")
    }

    /// Compact Cargo profile label for live compilation spinner lines.
    pub fn short_profile(&self) -> String {
        format!("release, opt={}, lto={}", self.opt_level, self.lto)
    }

    /// Full Cargo profile label naming the actual `--release` profile plus active tuning.
    pub fn profile_label(&self) -> String {
        format!("release, {}", self.summary())
    }
}

fn env_assignment_key(arg: &str) -> Option<&str> {
    let (k, _) = arg.split_once('=')?;
    let mut chars = k.chars();
    let first = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_').then_some(k)
}

fn is_direct_cargo_build(cmd: &[String]) -> bool {
    let Some(prog) = cmd.first() else {
        return false;
    };
    let name = Path::new(prog).file_name().and_then(OsStr::to_str);
    if !matches!(name, Some("cargo" | "cargo.exe")) {
        return false;
    }
    let mut i = 1;
    while i < cmd.len() {
        let arg = cmd[i].as_str();
        if arg == "--" {
            return false;
        }
        if arg.starts_with('+') {
            i += 1;
            continue;
        }
        if matches!(arg, "--color" | "--config" | "-Z" | "-C") {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        return matches!(arg, "build" | "b");
    }
    false
}

fn find_executable_in_path(path_env: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    let raw = path_env?;
    for dir in std::env::split_paths(raw) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(name);
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return Some(candidate);
    }
    None
}

fn is_sccache_wrapper(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && matches!(
            Path::new(trimmed).file_name().and_then(OsStr::to_str),
            Some("sccache" | "sccache.exe")
        )
}

fn has_explicit_linker_flag(flags: &str) -> bool {
    flags.contains("-fuse-ld=")
        || flags.contains("linker=")
        || flags.contains("linker-flavor=")
        || flags.contains("linker-features=")
}

/// Detects an installed fast linker for `os` from `path_env`.
///
/// On Linux, prefers `mold` (`mold`/`ld.mold`) then `lld` (`ld.lld`/`lld`).
/// On macOS, keeps the native Apple `ld` (`ld-prime`) default so Linux-only `-fuse-ld=mold`
/// and unsupported Apple-clang `-fuse-ld=lld` flags are never injected.
pub fn detect_fast_linker(os: BuildHostOs, path_env: Option<&OsStr>) -> FastLinker {
    match os {
        BuildHostOs::Linux => {
            if find_executable_in_path(path_env, "mold").is_some()
                || find_executable_in_path(path_env, "ld.mold").is_some()
            {
                FastLinker::Mold
            } else if find_executable_in_path(path_env, "ld.lld").is_some()
                || find_executable_in_path(path_env, "lld").is_some()
            {
                FastLinker::Lld
            } else {
                FastLinker::Default
            }
        }
        BuildHostOs::MacOs | BuildHostOs::Other => FastLinker::Default,
    }
}

/// Probes `sccache --show-stats` with a bounded timeout, killing and reaping the child if
/// the daemon hangs or fails to respond.
pub fn probe_sccache_healthy(bin: &Path, timeout: Duration) -> bool {
    let mut cmd = Command::new(bin);
    scrub_std_child_env(&mut cmd, &[]);
    cmd.arg("--show-stats")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    #[cfg(unix)]
                    impromptu_core::child::signal_process_group_kill(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn non_empty_trimmed(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

/// Resolves [`FastCargoBuild`] from `env` using an injectable `sccache` health probe.
pub fn resolve_fast_cargo_build_with_probe<F>(
    env: &CargoBuildEnv,
    probe_sccache: F,
) -> FastCargoBuild
where
    F: FnOnce(&Path) -> bool,
{
    let os = env.os.unwrap_or_else(BuildHostOs::current);
    let mut envs = Vec::with_capacity(8);
    envs.push((
        "CARGO_TERM_COLOR".to_string(),
        if env.color { "always" } else { "never" }.to_string(),
    ));

    let opt_level = match non_empty_trimmed(env.opt_level.as_deref()) {
        Some(v) => v.to_string(),
        None => {
            envs.push(("CARGO_PROFILE_RELEASE_OPT_LEVEL".to_string(), "1".to_string()));
            "1".to_string()
        }
    };
    let lto = match non_empty_trimmed(env.lto.as_deref()) {
        Some(v) => v.to_string(),
        None => {
            envs.push(("CARGO_PROFILE_RELEASE_LTO".to_string(), "off".to_string()));
            "off".to_string()
        }
    };
    let codegen_units = match non_empty_trimmed(env.codegen_units.as_deref()) {
        Some(v) => v.to_string(),
        None => {
            envs.push(("CARGO_PROFILE_RELEASE_CODEGEN_UNITS".to_string(), "256".to_string()));
            "256".to_string()
        }
    };
    if os == BuildHostOs::MacOs && non_empty_trimmed(env.split_debuginfo.as_deref()).is_none() {
        envs.push((
            "CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO".to_string(),
            "unpacked".to_string(),
        ));
    }

    // Never override an explicit caller-set RUSTC_WRAPPER (including empty "").
    let mut sccache = None;
    let sccache_active = if env.rustc_wrapper.is_some() || env.cargo_build_rustc_wrapper.is_some()
    {
        env.rustc_wrapper
            .as_deref()
            .or(env.cargo_build_rustc_wrapper.as_deref())
            .is_some_and(is_sccache_wrapper)
    } else if let Some(bin) = find_executable_in_path(env.path.as_deref(), "sccache") {
        if probe_sccache(&bin) {
            envs.push(("RUSTC_WRAPPER".to_string(), bin.to_string_lossy().into_owned()));
            sccache = Some(bin);
            true
        } else {
            false
        }
    } else {
        false
    };

    // sccache cannot cache incremental Rust builds; without sccache, enable incremental
    // rebuilds on the persistent CARGO_TARGET_DIR unless the caller chose explicitly.
    let incremental = match non_empty_trimmed(env.cargo_incremental.as_deref()) {
        Some(v) => v == "1",
        None if sccache_active => {
            envs.push(("CARGO_INCREMENTAL".to_string(), "0".to_string()));
            false
        }
        None => {
            envs.push(("CARGO_INCREMENTAL".to_string(), "1".to_string()));
            true
        }
    };

    // Cargo ignores RUSTFLAGS whenever CARGO_ENCODED_RUSTFLAGS is set; respect explicit linkers.
    let linker = if env.cargo_encoded_rustflags.is_some()
        || env.rustflags.as_deref().is_some_and(has_explicit_linker_flag)
    {
        FastLinker::Default
    } else {
        let detected = detect_fast_linker(os, env.path.as_deref());
        if let Some(flag) = detected.rustflag() {
            let merged = match non_empty_trimmed(env.rustflags.as_deref()) {
                Some(existing) => format!("{existing} {flag}"),
                None => flag.to_string(),
            };
            envs.push(("RUSTFLAGS".to_string(), merged));
        }
        detected
    };

    FastCargoBuild {
        envs,
        linker,
        sccache,
        sccache_active,
        incremental,
        color: env.color,
        opt_level,
        lto,
        codegen_units,
    }
}

/// Resolves [`FastCargoBuild`] from the current process environment (blocking `sccache` probe).
pub fn resolve_fast_cargo_build(color: bool) -> FastCargoBuild {
    let env = CargoBuildEnv::from_process(color);
    resolve_fast_cargo_build_with_probe(&env, |bin| {
        probe_sccache_healthy(bin, SCCACHE_PROBE_TIMEOUT)
    })
}

/// Async wrapper around [`resolve_fast_cargo_build`] that runs the `sccache` probe off the
/// Tokio worker thread.
pub async fn resolve_fast_cargo_build_async(color: bool) -> FastCargoBuild {
    tokio::task::spawn_blocking(move || resolve_fast_cargo_build(color))
        .await
        .unwrap_or_else(|_| {
            resolve_fast_cargo_build_with_probe(&CargoBuildEnv::from_process(color), |_| false)
        })
}

struct StreamedBuildSpec<'a> {
    argv: &'a [String],
    workdir: &'a Path,
    extra_envs: &'a [(String, OsString)],
    timeout: Duration,
    run_id: &'a str,
    slot_id: &'a str,
    preserve_ansi: bool,
    progress_tx: Option<&'a mpsc::UnboundedSender<UpdateStageEvent>>,
}

struct ProcessGroupKillGuard(Option<u32>);

impl ProcessGroupKillGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }

    fn kill_now(&mut self) {
        if let Some(pid) = self.0.take() {
            #[cfg(unix)]
            impromptu_core::child::signal_process_group_kill(pid);
            #[cfg(not(unix))]
            let _ = pid;
        }
    }
}

impl Drop for ProcessGroupKillGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

async fn run_build_command_streamed(spec: StreamedBuildSpec<'_>) -> Result<(), String> {
    if spec.argv.is_empty() {
        return Err("build command argv must not be empty".into());
    }
    let mut cmd = tokio::process::Command::new(&spec.argv[0]);
    scrub_child_env(&mut cmd, &[]);
    cmd.args(&spec.argv[1..])
        .current_dir(spec.workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    for (k, v) in spec.extra_envs {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed spawning build command '{}': {e}", spec.argv[0]))?;
    let mut pg_guard = ProcessGroupKillGuard(child.id());
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (line_tx, mut line_rx) = mpsc::unbounded_channel::<String>();
    if let Some(out) = stdout {
        let tx = line_tx.clone();
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    if let Some(err) = stderr {
        let tx = line_tx.clone();
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    drop(line_tx);

    use tokio::io::AsyncBufReadExt;
    let mut tail: Vec<String> = Vec::new();
    let res = tokio::time::timeout(spec.timeout, async {
        while let Some(line) = line_rx.recv().await {
            let plain = scrub_update_log_line(&line);
            if spec.preserve_ansi {
                if let Some(sender) = spec.progress_tx {
                    let _ = sender.send(UpdateStageEvent {
                        run_id: spec.run_id.to_string(),
                        stage: UpdateStageKind::Building,
                        message: scrub_update_log_line_ansi(&line),
                        timestamp_ms: now_epoch_ms(),
                        slot_id: Some(spec.slot_id.to_string()),
                        step: None,
                    });
                }
            } else {
                emit_stage(
                    spec.progress_tx,
                    spec.run_id,
                    UpdateStageKind::Building,
                    Some(spec.slot_id),
                    &plain,
                );
            }
            if tail.len() >= 20 {
                tail.remove(0);
            }
            tail.push(plain);
        }
        let status = child.wait().await.map_err(|e| format!("wait build command failed: {e}"))?;
        pg_guard.disarm();
        if !status.success() {
            return Err(format!(
                "isolated build failed with status {} ({})",
                status,
                tail.join(" | ")
            ));
        }
        Ok(())
    })
    .await;
    match res {
        Ok(inner) => inner,
        Err(_) => {
            pg_guard.kill_now();
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(format!("isolated build timed out after {}s", spec.timeout.as_secs()))
        }
    }
}

/// Stages candidate binaries/assets into `slots/staging-<run_id>/` without touching
/// `slots/current` or any live triad process (`INV-UPD-02`).
pub async fn stage_candidate_into_slot(
    layout: &SuperviseLayout,
    run_id: &str,
    slot_id: &str,
    source: &CandidateSource,
    build_timeout: Duration,
    progress_tx: Option<&mpsc::UnboundedSender<UpdateStageEvent>>,
) -> Result<(PathBuf, SlotManifest), String> {
    stage_candidate_into_slot_with_color(
        layout,
        run_id,
        slot_id,
        source,
        build_timeout,
        false,
        progress_tx,
    )
    .await
}

/// Result of staging a candidate slot together with per-phase timings and build profile.
pub(crate) struct StagedCandidate {
    pub(crate) staging_dir: PathBuf,
    pub(crate) manifest: SlotManifest,
    pub(crate) steps: Vec<StepTiming>,
    pub(crate) build_profile: Option<String>,
}

/// Like [`stage_candidate_into_slot`], optionally enabling ANSI SGR color (`--color always` /
/// `CARGO_TERM_COLOR=always`) on streamed source-build events for interactive TTY callers.
/// Error strings and non-`Building` events remain strictly ANSI-free.
pub async fn stage_candidate_into_slot_with_color(
    layout: &SuperviseLayout,
    run_id: &str,
    slot_id: &str,
    source: &CandidateSource,
    build_timeout: Duration,
    color_output: bool,
    progress_tx: Option<&mpsc::UnboundedSender<UpdateStageEvent>>,
) -> Result<(PathBuf, SlotManifest), String> {
    let staged = stage_candidate_into_slot_timed(
        layout,
        run_id,
        slot_id,
        source,
        build_timeout,
        color_output,
        progress_tx,
    )
    .await?;
    Ok((staged.staging_dir, staged.manifest))
}

pub(crate) async fn stage_candidate_into_slot_timed(
    layout: &SuperviseLayout,
    run_id: &str,
    slot_id: &str,
    source: &CandidateSource,
    build_timeout: Duration,
    color_output: bool,
    progress_tx: Option<&mpsc::UnboundedSender<UpdateStageEvent>>,
) -> Result<StagedCandidate, String> {
    let clean_run = validate_run_id(run_id)?;
    let clean_slot = validate_slot_id(slot_id)?;

    if matches!(source, CandidateSource::SourceBuild { .. }) {
        load_layout_upgrade_config(layout)?.require_source_build_allowed()?;
    }

    if let CandidateSource::PreStagedDir { staging_dir } = source {
        let bin = staging_dir.join("bin/imp");
        if !staging_dir.is_dir() || !bin.is_file() {
            return Err(format!("pre-staged dir '{}' missing bin/imp", staging_dir.display()));
        }
        let manifest = match read_slot_manifest(staging_dir)? {
            Some(m) => m,
            None => {
                let sha = sha256_file_hex(&bin)?;
                let m = SlotManifest {
                    schema_version: 1,
                    slot_id: clean_slot,
                    version: None,
                    git_sha: None,
                    bin_sha256: sha.clone(),
                    created_at_ms: now_epoch_ms(),
                    files: BTreeMap::from([("bin/imp".to_string(), sha)]),
                };
                write_slot_manifest(staging_dir, &m)?;
                m
            }
        };
        return Ok(StagedCandidate {
            staging_dir: staging_dir.clone(),
            manifest,
            steps: Vec::new(),
            build_profile: None,
        });
    }

    let staging_dir = create_staging_slot_dir(layout, &clean_run)?;
    let emitter = StepEmitter { tx: progress_tx, run_id: &clean_run, slot_id: &clean_slot };
    emit_stage(
        progress_tx,
        &clean_run,
        UpdateStageKind::Staging,
        Some(&clean_slot),
        format!("staging candidate slot '{clean_slot}' in isolated directory"),
    );

    let staged_res: Result<(SlotManifest, Vec<StepTiming>, Option<String>), String> = (async {
        let mut files = BTreeMap::new();
        let mut steps = Vec::new();
        let mut build_profile = None;
        let staged_bin = staging_dir.join("bin/imp");
        let git_sha;

        match source {
            CandidateSource::SourceBuild {
                repo_dir,
                build_cmd,
                cargo_target_dir,
                skip_frontend,
                target_rev,
            } => {
                git_sha = target_rev.clone();
                let target_dir = cargo_target_dir
                    .clone()
                    .unwrap_or_else(|| layout.state_dir.join("build-target"));
                ensure_private_dir_strict(&target_dir)?;
                let tuning = resolve_fast_cargo_build_async(color_output).await;
                build_profile = Some(tuning.profile_label());
                emit_stage(
                    progress_tx,
                    &clean_run,
                    UpdateStageKind::Staging,
                    Some(&clean_slot),
                    format!("build profile: {} (target: {})", tuning.summary(), target_dir.display()),
                );
                let mut build_envs: Vec<(String, OsString)> = tuning
                    .envs
                    .iter()
                    .map(|(k, v)| (k.clone(), OsString::from(v)))
                    .collect();
                build_envs.push(("CARGO_TARGET_DIR".to_string(), target_dir.as_os_str().to_owned()));
                if let Some(argv) = build_cmd {
                    build_envs
                        .push(("IMP_STAGING_DIR".to_string(), staging_dir.as_os_str().to_owned()));
                    build_envs
                        .push(("IMP_STAGING_BIN".to_string(), staged_bin.as_os_str().to_owned()));
                    // Emit step markers on `Staging` so `Building` stays strictly raw build lines.
                    let step_started = emitter.start(
                        UpdateStageKind::Staging,
                        "build",
                        "Running build command",
                    );
                    let build_res = run_build_command_streamed(StreamedBuildSpec {
                        argv,
                        workdir: repo_dir,
                        extra_envs: &build_envs,
                        timeout: build_timeout,
                        run_id: &clean_run,
                        slot_id: &clean_slot,
                        preserve_ansi: color_output,
                        progress_tx,
                    })
                    .await;
                    if let Err(err) = build_res {
                        steps.push(emitter.finish(
                            UpdateStageKind::Staging,
                            "build",
                            "Running build command",
                            step_started,
                            StepStatus::Failed,
                        ));
                        return Err(err);
                    }
                    steps.push(emitter.finish(
                        UpdateStageKind::Staging,
                        "build",
                        "Built candidate",
                        step_started,
                        StepStatus::Ok,
                    ));
                    if !staged_bin.is_file() {
                        let built_bin = target_dir.join("release/imp");
                        if built_bin.is_file() {
                            copy_executable_0755(&built_bin, &staged_bin)?;
                        } else {
                            return Err(format!(
                                "build command succeeded but did not produce '{}'",
                                staged_bin.display()
                            ));
                        }
                    }
                } else {
                    let fe_script = repo_dir.join("clients/web/scripts/build_frontend.sh");
                    if !*skip_frontend && fe_script.is_file() {
                        let fe_argv = vec!["bash".to_string(), fe_script.display().to_string()];
                        let fe_envs = [(
                            "IMP_STAGING_DIR".to_string(),
                            staging_dir.as_os_str().to_owned(),
                        )];
                        let fe_started = emitter.start(
                            UpdateStageKind::Staging,
                            "frontend",
                            "Building frontend",
                        );
                        let fe_res = run_build_command_streamed(StreamedBuildSpec {
                            argv: &fe_argv,
                            workdir: repo_dir,
                            extra_envs: &fe_envs,
                            timeout: build_timeout,
                            run_id: &clean_run,
                            slot_id: &clean_slot,
                            preserve_ansi: color_output,
                            progress_tx,
                        })
                        .await;
                        if let Err(err) = fe_res {
                            steps.push(emitter.finish(
                                UpdateStageKind::Staging,
                                "frontend",
                                "Building frontend",
                                fe_started,
                                StepStatus::Failed,
                            ));
                            return Err(err);
                        }
                        steps.push(emitter.finish(
                            UpdateStageKind::Staging,
                            "frontend",
                            "Built frontend",
                            fe_started,
                            StepStatus::Ok,
                        ));
                    }
                    let short_profile = tuning.short_profile();
                    let cargo_label = format!("Compiling imp ({short_profile})");
                    let cargo_done = format!("Compiled imp ({short_profile})");
                    let cargo_started =
                        emitter.start(UpdateStageKind::Staging, "cargo", &cargo_label);
                    let cargo_argv = tuning.cargo_build_argv("impromptu", "imp");
                    let cargo_res = run_build_command_streamed(StreamedBuildSpec {
                        argv: &cargo_argv,
                        workdir: repo_dir,
                        extra_envs: &build_envs,
                        timeout: build_timeout,
                        run_id: &clean_run,
                        slot_id: &clean_slot,
                        preserve_ansi: color_output,
                        progress_tx,
                    })
                    .await;
                    if let Err(err) = cargo_res {
                        steps.push(emitter.finish(
                            UpdateStageKind::Staging,
                            "cargo",
                            &cargo_label,
                            cargo_started,
                            StepStatus::Failed,
                        ));
                        return Err(err);
                    }
                    steps.push(emitter.finish(
                        UpdateStageKind::Staging,
                        "cargo",
                        &cargo_done,
                        cargo_started,
                        StepStatus::Ok,
                    ));
                    let built_bin = target_dir.join("release/imp");
                    copy_executable_0755(&built_bin, &staged_bin)?;
                }
            }
            CandidateSource::StagedBinary { bin_path, ui_dir, target_rev } => {
                git_sha = target_rev.clone();
                let stage_started =
                    emitter.start(UpdateStageKind::Staging, "stage", "Staging candidate binary");
                let copy_res = (|| {
                    copy_executable_0755(bin_path, &staged_bin)?;
                    if let Some(ui_src) = ui_dir {
                        copy_dir_recursive(ui_src, &staging_dir.join("ui"), "ui", &mut files)?;
                    }
                    Ok::<(), String>(())
                })();
                if let Err(err) = copy_res {
                    steps.push(emitter.finish(
                        UpdateStageKind::Staging,
                        "stage",
                        "Staging candidate binary",
                        stage_started,
                        StepStatus::Failed,
                    ));
                    return Err(err);
                }
                steps.push(emitter.finish(
                    UpdateStageKind::Staging,
                    "stage",
                    "Staged candidate binary",
                    stage_started,
                    StepStatus::Ok,
                ));
            }
            CandidateSource::ReleaseArtifact {
                release_base_url,
                tag,
                target_triple,
                signing_pubkey_path,
                max_staging_disk_mb,
                allow_loopback_http,
            } => {
                let triple = match target_triple.as_deref() {
                    Some(t) if !t.trim().is_empty() => t.trim().to_string(),
                    _ => current_release_archive_triple()?.to_string(),
                };
                let fetch_label = format!("Downloading and verifying {tag} ({triple})");
                let fetch_done = format!("Downloaded and verified {tag}");
                let fetch_started =
                    emitter.start(UpdateStageKind::Staging, "fetch", &fetch_label);
                let fetch_res: Result<(BTreeMap<String, String>, String), String> = (async {
                    let budget_mb = max_staging_disk_mb.unwrap_or(DEFAULT_MAX_STAGING_DISK_MB);
                    let max_staging_bytes = budget_mb.saturating_mul(1024 * 1024);
                    let dl_dir = staging_dir.join(".download");
                    let verified = download_and_verify_release_archive(
                        &ReleaseDownloadSpec {
                            release_base_url: release_base_url.clone(),
                            tag: tag.clone(),
                            target_triple: triple,
                            signing_pubkey_path: signing_pubkey_path.clone(),
                            max_archive_bytes: max_staging_bytes,
                            allow_loopback_http: *allow_loopback_http,
                            timeout: build_timeout,
                        },
                        &dl_dir,
                    )
                    .await?;
                    let pkg_name = verified
                        .archive_name
                        .strip_suffix(".tar.gz")
                        .ok_or_else(|| "unexpected release archive suffix".to_string())?
                        .to_string();
                    let remaining_budget = max_staging_bytes.saturating_sub(verified.bytes);
                    let archive_path = verified.archive_path.clone();
                    let stage_target = staging_dir.clone();
                    let extracted = tokio::task::spawn_blocking(move || {
                        extract_release_tar_gz_streaming(
                            &archive_path,
                            &pkg_name,
                            &stage_target,
                            remaining_budget,
                        )
                    })
                    .await
                    .map_err(|e| format!("release archive extraction task failed: {e}"))??;
                    let _ = fs::remove_dir_all(&dl_dir);
                    Ok((extracted, verified.tag))
                })
                .await;
                let (extracted, verified_tag) = match fetch_res {
                    Ok(v) => {
                        steps.push(emitter.finish(
                            UpdateStageKind::Staging,
                            "fetch",
                            &fetch_done,
                            fetch_started,
                            StepStatus::Ok,
                        ));
                        v
                    }
                    Err(err) => {
                        steps.push(emitter.finish(
                            UpdateStageKind::Staging,
                            "fetch",
                            &fetch_label,
                            fetch_started,
                            StepStatus::Failed,
                        ));
                        return Err(err);
                    }
                };
                files.extend(extracted);
                git_sha = Some(verified_tag);
            }
            CandidateSource::PreStagedDir { .. } => unreachable!(),
        }

        let bin_sha256 = sha256_file_hex(&staged_bin)?;
        files.insert("bin/imp".to_string(), bin_sha256.clone());
        let manifest = SlotManifest {
            schema_version: 1,
            slot_id: clean_slot.clone(),
            version: None,
            git_sha,
            bin_sha256,
            created_at_ms: now_epoch_ms(),
            files,
        };
        write_slot_manifest(&staging_dir, &manifest)?;
        Ok((manifest, steps, build_profile))
    })
    .await;

    match staged_res {
        Ok((manifest, steps, build_profile)) => {
            Ok(StagedCandidate { staging_dir, manifest, steps, build_profile })
        }
        Err(e) => {
            cleanup_staging_slot_dir(&staging_dir);
            Err(e)
        }
    }
}

/// Environment variable overriding the GitHub Release base URL (matches `install.sh`).
/// When explicitly set, loopback `http://` is permitted for hermetic local testing while
/// non-loopback `http://` and private/internal hosts remain rejected.
pub const ENV_IMP_RELEASE_BASE_URL: &str = "IMP_RELEASE_BASE_URL";
const RELEASE_CHANNEL_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RELEASE_CHANNEL_REDIRECTS: usize = 5;

/// Parameters for streaming SHA-256-verified (and optionally Ed25519-signed) GitHub Release
/// channel downloads used by `imp upgrade`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseChannelDownloadSpec {
    pub release_base_url: String,
    pub tag: String,
    pub target_triple: String,
    /// When `Some`, delegates to [`download_and_verify_release_archive`] requiring a valid
    /// 64-byte raw Ed25519 `SHA256SUMS.sig` (`INV-CLOUD-02`).
    pub signing_pubkey_path: Option<PathBuf>,
    pub max_archive_bytes: u64,
    pub allow_loopback_http: bool,
    pub timeout: Duration,
}

/// Normalizes a user- or detector-supplied release version (`0.1.2` or `v0.1.2`) into a validated
/// `vMAJOR.MINOR.PATCH[-prerelease]` release tag.
pub fn normalize_release_tag(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
        validate_release_tag(&format!("v{trimmed}"))
    } else {
        validate_release_tag(trimmed)
    }
}

/// Extracts the unique validated release tag for `target_triple` from a `SHA256SUMS` document
/// containing `imp-<tag>-<target_triple>.tar.gz` (matching `install.sh`).
pub fn extract_release_tag_from_sha256sums(
    sha256sums: &[u8],
    target_triple: &str,
) -> Result<String, String> {
    if sha256sums.is_empty() {
        return Err("SHA256SUMS is empty".into());
    }
    if sha256sums.len() > MAX_SHA256SUMS_BYTES {
        return Err(format!("SHA256SUMS exceeds {MAX_SHA256SUMS_BYTES} byte limit"));
    }
    let text =
        std::str::from_utf8(sha256sums).map_err(|_| "SHA256SUMS is not valid UTF-8".to_string())?;
    let suffix = format!("-{target_triple}.tar.gz");
    let mut matched: Option<(String, String)> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let bytes = line.as_bytes();
        if bytes.len() < 67 || bytes[64] != b' ' || !matches!(bytes[65], b' ' | b'*') {
            return Err("malformed SHA256SUMS entry".into());
        }
        let name = &line[66..];
        if let Some(tag_raw) = name.strip_prefix("imp-").and_then(|r| r.strip_suffix(&suffix)) {
            let tag = validate_release_tag(tag_raw)?;
            if matched.is_some() {
                return Err(format!(
                    "SHA256SUMS lists multiple archives for target '{target_triple}'"
                ));
            }
            matched = Some((tag, name.to_string()));
        }
    }
    let (tag, archive_name) = matched.ok_or_else(|| {
        format!("SHA256SUMS does not list an archive for target '{target_triple}'")
    })?;
    // Reuse strict full-file digest/duplicate validation.
    let _ = extract_sha256sums_entry(sha256sums, &archive_name)?;
    Ok(tag)
}

fn validate_release_channel_redirect(url: &reqwest::Url) -> Result<(), String> {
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
    let host = url.host_str().ok_or_else(|| "redirect URL is missing a host".to_string())?;
    if url.port_or_known_default().is_none_or(|p| p == 0) {
        return Err("redirect URL port must be non-zero".into());
    }
    if is_blocked_probe_host(host) {
        return Err("redirect URL host must not be loopback, private, or internal".into());
    }
    Ok(())
}

fn build_release_channel_client(
    base_url: &str,
    allow_loopback_http: bool,
    timeout: Duration,
) -> Result<reqwest::Client, String> {
    let parsed =
        reqwest::Url::parse(base_url).map_err(|_| "invalid release_base_url".to_string())?;
    let is_loopback_http = allow_loopback_http
        && parsed.scheme() == "http"
        && parsed.host_str().is_some_and(is_loopback_host);
    let mut builder = reqwest::Client::builder()
        .connect_timeout(timeout.min(RELEASE_CHANNEL_CONNECT_TIMEOUT))
        .timeout(timeout);
    if is_loopback_http {
        builder = builder.no_proxy().redirect(reqwest::redirect::Policy::none());
    } else {
        let policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_RELEASE_CHANNEL_REDIRECTS {
                return attempt.error("too many release download redirects");
            }
            if let Err(err) = validate_release_channel_redirect(attempt.url()) {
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

async fn fetch_bounded_release_bytes(
    client: &reqwest::Client,
    url: &str,
    label: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, format!("impromptu/{}", crate::build_version()))
        .send()
        .await
        .map_err(|e| format!("failed fetching {label}: {e}"))?;
    if resp.status() != reqwest::StatusCode::OK {
        return Err(format!("fetching {label} returned HTTP {}", resp.status().as_u16()));
    }
    if resp.content_length().is_some_and(|len| len > max_bytes as u64) {
        return Err(format!("{label} exceeds {max_bytes} byte limit"));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed reading {label}: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("{label} exceeds {max_bytes} byte limit"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn ct_eq_hex(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Resolves the latest release tag for `target_triple` by fetching
/// `{release_base_url}/latest/download/SHA256SUMS`.
pub async fn fetch_latest_release_tag_from_base_url(
    release_base_url: &str,
    target_triple: &str,
    allow_loopback_http: bool,
    timeout: Duration,
) -> Result<String, String> {
    let base = validate_release_base_url(release_base_url, allow_loopback_http)?;
    let client = build_release_channel_client(&base, allow_loopback_http, timeout)?;
    let sums = fetch_bounded_release_bytes(
        &client,
        &format!("{base}/latest/download/SHA256SUMS"),
        "latest SHA256SUMS",
        MAX_SHA256SUMS_BYTES,
    )
    .await?;
    extract_release_tag_from_sha256sums(&sums, target_triple)
}

/// Downloads `SHA256SUMS` and streams `imp-<tag>-<target_triple>.tar.gz` to a `0600` temp file,
/// verifying its SHA-256 digest before atomically finalizing. When `signing_pubkey_path` is set,
/// delegates to [`download_and_verify_release_archive`] so Ed25519 `SHA256SUMS.sig` verification
/// stays fail-closed (`INV-CLOUD-02`).
pub async fn download_and_verify_release_channel_archive(
    spec: &ReleaseChannelDownloadSpec,
    dest_dir: &Path,
) -> Result<VerifiedReleaseArchive, String> {
    use tokio::io::AsyncWriteExt as _;

    if let Some(ref signing_pubkey_path) = spec.signing_pubkey_path {
        return download_and_verify_release_archive(
            &ReleaseDownloadSpec {
                release_base_url: spec.release_base_url.clone(),
                tag: spec.tag.clone(),
                target_triple: spec.target_triple.clone(),
                signing_pubkey_path: signing_pubkey_path.clone(),
                max_archive_bytes: spec.max_archive_bytes,
                allow_loopback_http: spec.allow_loopback_http,
                timeout: spec.timeout,
            },
            dest_dir,
        )
        .await;
    }

    if spec.max_archive_bytes == 0 {
        return Err("max_archive_bytes must be > 0".into());
    }
    let base = validate_release_base_url(&spec.release_base_url, spec.allow_loopback_http)?;
    let tag = validate_release_tag(&spec.tag)?;
    let archive_name = release_archive_filename(&tag, &spec.target_triple)?;
    let client = build_release_channel_client(&base, spec.allow_loopback_http, spec.timeout)?;

    let dl_prefix = format!("{base}/download/{tag}");
    let sums = fetch_bounded_release_bytes(
        &client,
        &format!("{dl_prefix}/SHA256SUMS"),
        "SHA256SUMS",
        MAX_SHA256SUMS_BYTES,
    )
    .await?;
    let expected_sha256 = extract_sha256sums_entry(&sums, &archive_name)?;

    let mut resp = client
        .get(format!("{dl_prefix}/{archive_name}"))
        .header(reqwest::header::USER_AGENT, format!("impromptu/{}", crate::build_version()))
        .send()
        .await
        .map_err(|e| format!("failed fetching release archive '{archive_name}': {e}"))?;
    if resp.status() != reqwest::StatusCode::OK {
        return Err(format!(
            "fetching release archive '{archive_name}' returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    if resp.content_length().is_some_and(|len| len > spec.max_archive_bytes) {
        return Err(format!(
            "release archive '{archive_name}' exceeds max_archive_bytes ({})",
            spec.max_archive_bytes
        ));
    }

    ensure_private_dir_strict(dest_dir)?;
    let seq = super::TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
        out.flush().await.map_err(|e| format!("failed flushing temp archive: {e}"))?;
        out.sync_all().await.map_err(|e| format!("failed syncing temp archive: {e}"))?;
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
    if !ct_eq_hex(actual_sha256.as_bytes(), expected_sha256.as_bytes()) {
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
        target_triple: spec.target_triple.clone(),
    })
}

/// Downloads, SHA-256-verifies, and two-pass-extracts a GitHub Release archive into an isolated
/// `slots/staging-<run_id>/` directory ready for `ApplyUpdate { staging_dir }` or standalone apply.
pub async fn stage_release_channel_archive(
    layout: &SuperviseLayout,
    run_id: &str,
    slot_id: &str,
    spec: &ReleaseChannelDownloadSpec,
) -> Result<(PathBuf, SlotManifest), String> {
    let clean_run = validate_run_id(run_id)?;
    let clean_slot = validate_slot_id(slot_id)?;
    let staging_dir = create_staging_slot_dir(layout, &clean_run)?;
    let res: Result<SlotManifest, String> = (async {
        let dl_dir = staging_dir.join(".download");
        let verified = download_and_verify_release_channel_archive(spec, &dl_dir).await?;
        let pkg_name = verified
            .archive_name
            .strip_suffix(".tar.gz")
            .ok_or_else(|| "unexpected release archive suffix".to_string())?
            .to_string();
        let remaining_budget = spec.max_archive_bytes.saturating_sub(verified.bytes);
        let archive_path = verified.archive_path.clone();
        let stage_target = staging_dir.clone();
        let mut files = tokio::task::spawn_blocking(move || {
            extract_release_tar_gz_streaming(&archive_path, &pkg_name, &stage_target, remaining_budget)
        })
        .await
        .map_err(|e| format!("release archive extraction task failed: {e}"))??;
        let _ = fs::remove_dir_all(&dl_dir);
        let bin_sha256 = sha256_file_hex(&staging_dir.join("bin/imp"))?;
        files.insert("bin/imp".to_string(), bin_sha256.clone());
        let manifest = SlotManifest {
            schema_version: 1,
            slot_id: clean_slot,
            version: Some(verified.tag.trim_start_matches('v').to_string()),
            git_sha: Some(verified.tag),
            bin_sha256,
            created_at_ms: now_epoch_ms(),
            files,
        };
        write_slot_manifest(&staging_dir, &manifest)?;
        Ok(manifest)
    })
    .await;
    match res {
        Ok(manifest) => Ok((staging_dir, manifest)),
        Err(e) => {
            cleanup_staging_slot_dir(&staging_dir);
            Err(e)
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CanaryCheckOpts<'a> {
    pub expected_version: Option<&'a str>,
    pub expected_sha256: Option<&'a str>,
    pub canary_timeout: Duration,
    pub skip_canary_http: bool,
}

/// Verifies candidate binary executable header, `0755` permissions, SHA-256 digest,
/// `--version` / `--build-info`, and an ephemeral loopback `imp state --http` canary probe
/// BEFORE touching `slots/current`.
pub async fn verify_staged_slot_canary(
    layout: &SuperviseLayout,
    staging_dir: &Path,
    run_id: &str,
    slot_id: &str,
    check: CanaryCheckOpts<'_>,
    progress_tx: Option<&mpsc::UnboundedSender<UpdateStageEvent>>,
) -> Result<StagedSlotReport, String> {
    let CanaryCheckOpts { expected_version, expected_sha256, canary_timeout, skip_canary_http } =
        check;
    let bin_path = staging_dir.join("bin/imp");
    emit_stage(
        progress_tx,
        run_id,
        UpdateStageKind::Canary,
        Some(slot_id),
        "verifying candidate checksum, permissions, --version, and canary health",
    );

    let meta = fs::symlink_metadata(&bin_path)
        .map_err(|e| format!("canary missing candidate binary '{}': {e}", bin_path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
        return Err(format!("candidate binary '{}' must be a non-empty regular file", bin_path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(format!("candidate binary '{}' is not executable", bin_path.display()));
        }
    }
    if !is_valid_executable_header(&bin_path) {
        return Err(format!("candidate binary '{}' failed executable magic check", bin_path.display()));
    }

    let bin_sha256 = sha256_file_hex(&bin_path)?;
    if let Some(exp_sha) = expected_sha256 {
        if !bin_sha256.eq_ignore_ascii_case(exp_sha.trim()) {
            return Err(format!(
                "candidate SHA-256 mismatch: expected {}, got {}",
                exp_sha.trim(),
                bin_sha256
            ));
        }
    }

    let mut ver_cmd = tokio::process::Command::new(&bin_path);
    scrub_child_env(&mut ver_cmd, &[]);
    ver_cmd.arg("--version").stdin(Stdio::null()).kill_on_drop(true);
    let ver_out = tokio::time::timeout(Duration::from_secs(10), ver_cmd.output())
        .await
        .map_err(|_| "candidate `--version` timed out".to_string())?
        .map_err(|e| format!("candidate `--version` spawn failed: {e}"))?;
    if !ver_out.status.success() {
        return Err(format!("candidate `--version` failed with status {}", ver_out.status));
    }
    let ver_text = String::from_utf8_lossy(&ver_out.stdout).trim().to_string();
    if ver_text.is_empty() {
        return Err("candidate `--version` produced empty output".into());
    }

    let mut parsed_version = ver_text
        .split_whitespace()
        .last()
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let mut build_rev = None;

    let mut bi_cmd = tokio::process::Command::new(&bin_path);
    scrub_child_env(&mut bi_cmd, &[]);
    bi_cmd.arg("--build-info").stdin(Stdio::null()).kill_on_drop(true);
    let bi_out = tokio::time::timeout(Duration::from_secs(10), bi_cmd.output())
        .await
        .map_err(|_| "candidate `--build-info` timed out".to_string())?
        .map_err(|e| format!("candidate `--build-info` spawn failed: {e}"))?;
    if !bi_out.status.success() {
        return Err(format!("candidate `--build-info` failed with status {}", bi_out.status));
    }
    if let Ok(v) = serde_json::from_slice::<Value>(&bi_out.stdout) {
        if let Some(vs) = v.get("version").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            parsed_version = Some(vs.to_string());
        }
        build_rev = v
            .get("build_rev")
            .or_else(|| v.get("build_sha"))
            .and_then(Value::as_str)
            .map(str::to_string);
    }

    if let Some(exp_v) = expected_version.map(str::trim).filter(|s| !s.is_empty()) {
        let matches = parsed_version.as_deref() == Some(exp_v)
            || ver_text.split_whitespace().any(|t| t == exp_v)
            || build_rev.as_deref() == Some(exp_v);
        if !matches {
            return Err(format!(
                "candidate version '{:?}' does not match expected '{exp_v}'",
                parsed_version
            ));
        }
    }

    if !skip_canary_http {
        run_ephemeral_canary_probe(layout, &bin_path, canary_timeout).await?;
    }

    let mut manifest = read_slot_manifest(staging_dir)?.unwrap_or_else(|| SlotManifest {
        schema_version: 1,
        slot_id: slot_id.to_string(),
        version: parsed_version.clone(),
        git_sha: build_rev.clone(),
        bin_sha256: bin_sha256.clone(),
        created_at_ms: now_epoch_ms(),
        files: BTreeMap::from([("bin/imp".to_string(), bin_sha256.clone())]),
    });
    manifest.version = parsed_version.clone().or(manifest.version);
    manifest.git_sha = build_rev.clone().or(manifest.git_sha);
    manifest.bin_sha256 = bin_sha256.clone();
    write_slot_manifest(staging_dir, &manifest)?;

    Ok(StagedSlotReport {
        run_id: run_id.to_string(),
        slot_id: slot_id.to_string(),
        staging_dir: staging_dir.to_path_buf(),
        bin_path,
        bin_sha256,
        version: parsed_version,
        build_rev,
        canary_passed: true,
        manifest,
    })
}

async fn run_ephemeral_canary_probe(
    layout: &SuperviseLayout,
    bin_path: &Path,
    timeout: Duration,
) -> Result<(), String> {
    let canary_dir = tempfile::Builder::new()
        .prefix("canary-")
        .tempdir()
        .map_err(|e| format!("failed creating canary tempdir: {e}"))?;
    let canary_store = canary_dir.path().join("canary_store.db");
    if layout.store_path.is_file() {
        run_sqlite_backup(&layout.store_path, &canary_store)
            .map_err(|e| format!("canary snapshot backup failed: {e}"))?;
    }

    let canary_secret = hex::encode(impromptu_store::generate_store_secret()?);
    let digest = hex::encode(impromptu_store_http::digest_bearer_token(&canary_secret)?);
    let canary_auth = canary_dir.path().join("canary_auth.toml");
    let auth_toml = format!(
        "[[tokens]]\nprincipal = \"human:owner\"\nscope = \"owner\"\ndigest_sha256 = \"{digest}\"\n"
    );
    write_file_atomic_mode(&canary_auth, auth_toml.as_bytes(), true)?;

    let compat = super::triad::probe_binary_cli_compat(bin_path);
    let state_flag = if compat.state_flag { "--state" } else { "--store" };
    let mut cmd = Command::new(bin_path);
    scrub_std_child_env(&mut cmd, &[]);
    compat.push_service_subcommand(&mut cmd, "state");
    cmd.args([
        state_flag,
        &canary_store.to_string_lossy(),
        "--http",
        "127.0.0.1:0",
        "--backend",
        "sqlite",
        "--auth-config",
        &canary_auth.to_string_lossy(),
        "--output-format",
        "jsonl",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut group = ChildProcessGroup::spawn(cmd, true)
        .map_err(|e| format!("canary failed to spawn candidate binary: {e}"))?;
    let (_, stdout_opt, stderr_opt) = group.take_std_pipes();
    let stdout = stdout_opt.ok_or_else(|| "canary child missing stdout".to_string())?;
    let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
    let stderr_handle = stderr_opt.map(|err| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = BufReader::new(err).read_to_string(&mut s);
            s
        })
    });
    let stdout_handle = std::thread::spawn(move || {
        let mut br = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match br.read_line(&mut line) {
                Ok(0) => {
                    let _ = tx.send(Err("canary exited before listening banner".into()));
                    break;
                }
                Err(e) => {
                    let _ = tx.send(Err(format!("canary stdout read error: {e}")));
                    break;
                }
                Ok(_) => {
                    if let Ok(val) = serde_json::from_str::<Value>(line.trim()) {
                        if val["event"].as_str() == Some("listening") {
                            if let Some(url) = val["url"].as_str() {
                                let _ = tx.send(Ok(url.to_string()));
                                break;
                            }
                        }
                    }
                }
            }
        }
    });

    let listen_url = match rx.recv_timeout(timeout) {
        Ok(Ok(u)) => u,
        other => {
            let _ = group.kill_group();
            let _ = group.wait();
            group.disarm();
            let _ = stdout_handle.join();
            let err_tail = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();
            let scrubbed = scrub_update_log_line(&err_tail);
            return Err(match other {
                Ok(Err(e)) => format!("canary probe failed ({e}); stderr={scrubbed}"),
                Err(e) => format!("canary probe timed out ({e}); stderr={scrubbed}"),
                Ok(Ok(_)) => unreachable!(),
            });
        }
    };

    let parsed_url = reqwest::Url::parse(&listen_url)
        .map_err(|e| format!("canary returned invalid listen url '{listen_url}': {e}"))?;
    let is_loopback = parsed_url.scheme() == "http"
        && matches!(parsed_url.host_str(), Some("127.0.0.1" | "::1" | "[::1]"));
    let probe_res = if !is_loopback {
        Err(format!("canary refused non-loopback listen url '{listen_url}'"))
    } else {
        async {
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(3))
                .build()
                .map_err(|e| format!("canary client error: {e}"))?;
            let health = client
                .get(format!("{listen_url}/healthz"))
                .send()
                .await
                .map_err(|e| format!("canary /healthz failed: {e}"))?;
            if !health.status().is_success() {
                return Err(format!("canary /healthz returned HTTP {}", health.status()));
            }
            wait_for_readyz(&format!("{listen_url}/readyz"), timeout, None, None).await?;
            Ok(())
        }
        .await
    };

    let _ = group.signal_term();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if group.try_wait().ok().flatten().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = group.kill_group();
            let _ = group.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    group.disarm();
    let _ = stdout_handle.join();
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }
    probe_res
}

// ---------------------------------------------------------------------------
// Default OSS GitHub Releases server update checker, cache & apply helpers
// ---------------------------------------------------------------------------

/// Timeout applied to lightweight release-channel metadata probes (`SHA256SUMS`).
pub const RELEASE_CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// Bounded `0600` JSON snapshot shared between `imp agent` and `imp ui` under `<state_dir>/run/`.
pub const UPDATE_STATUS_CACHE_FILENAME: &str = "update_status.json";
const MAX_UPDATE_STATUS_CACHE_BYTES: u64 = 256 * 1024;
const RELEASE_CHANNEL_NAME: &str = "release";
const HEAD_CHANNEL_NAME: &str = "head";
const OSS_IMP_BINARY_NAME: &str = "imp";

/// Reads a trimmed, non-empty [`ENV_IMP_RELEASE_BASE_URL`] override when set.
pub fn env_release_base_url() -> Option<String> {
    std::env::var(ENV_IMP_RELEASE_BASE_URL)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Returns `true` when `cfg` tracks the release channel (or a custom `release_base_url` mirror)
/// without a custom updater.
pub fn is_release_channel_without_custom_updater(cfg: &UpgradeConfig) -> bool {
    let custom_mirror = cfg.release_base_url.is_some()
        && cfg.mode != Some(UpdateSourceMode::SourceCheckout)
        && cfg.channel != HEAD_CHANNEL_NAME;
    cfg.updater.is_none()
        && cfg.apply_cmd.is_none()
        && (matches!(cfg.detector, Some(DetectorConfig::GithubRelease { .. }))
            || ((cfg.channel == RELEASE_CHANNEL_NAME || custom_mirror)
                && cfg.detector.is_none()
                && cfg.check_cmd.is_none()))
}

/// Returns `true` when `cfg` (plus optional `IMP_RELEASE_BASE_URL`) should apply via the
/// verified release-artifact staging pipeline rather than a custom `[upgrade.updater]`.
pub fn is_oss_release_apply_channel(cfg: &UpgradeConfig, env_base: Option<&str>) -> bool {
    cfg.updater.is_none()
        && cfg.apply_cmd.is_none()
        && (cfg.is_release_artifact_mode()
            || env_base.is_some()
            || is_release_channel_without_custom_updater(cfg))
}

/// Resolves the GitHub Releases download base URL for `cfg`.
pub fn resolve_release_base_url(cfg: &UpgradeConfig) -> String {
    if let Some(ref url) = cfg.release_base_url {
        return url.clone();
    }
    if let Some(DetectorConfig::GithubRelease { ref repo, .. }) = cfg.detector {
        let trimmed = repo.trim().trim_matches('/');
        if !trimmed.is_empty() {
            return format!("https://github.com/{trimmed}/releases");
        }
    }
    DEFAULT_RELEASE_BASE_URL.to_string()
}

fn strip_version_prefix(raw: &str) -> &str {
    raw.trim().trim_start_matches('v')
}

fn parse_semver_triple(raw: &str) -> Option<(u32, u32, u32)> {
    let canon = parse_canonical_semver(strip_version_prefix(raw))?;
    let mut parts = canon.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

/// Returns `true` for unstamped placeholder (`0.0.0`, `0.0.1`) or non-canonical dev versions.
pub fn is_unstamped_dev_version(version: &str) -> bool {
    let trimmed = strip_version_prefix(version);
    matches!(trimmed, "0.0.0" | "0.0.1") || parse_canonical_semver(trimmed).is_none()
}

/// Returns `true` when `tag` represents a newer release than `current_version`.
pub fn release_tag_is_newer(tag: &str, current_version: &str) -> bool {
    match (parse_semver_triple(tag), parse_semver_triple(current_version)) {
        (Some(next), Some(cur)) => next > cur,
        _ => strip_version_prefix(tag) != strip_version_prefix(current_version),
    }
}

/// Probes `{base_url}/latest/download/SHA256SUMS` and returns an [`UpdateCandidate`] when the
/// published release tag for this platform is newer than `current_version`.
pub async fn probe_release_base_url_for_version(
    base_url: &str,
    allow_loopback_http: bool,
    current_version: &str,
) -> Result<Option<UpdateCandidate>, String> {
    let triple = current_release_archive_triple()?;
    let tag = fetch_latest_release_tag_from_base_url(
        base_url,
        triple,
        allow_loopback_http,
        RELEASE_CHECK_TIMEOUT,
    )
    .await?;
    if !release_tag_is_newer(&tag, current_version) {
        return Ok(None);
    }
    let release_url =
        validate_release_url(&format!("{}/tag/{tag}", base_url.trim_end_matches('/'))).ok();
    Ok(Some(UpdateCandidate {
        source: RELEASE_CHANNEL_NAME.into(),
        current_rev: Some(strip_version_prefix(current_version).to_string()),
        target_rev: tag.clone(),
        summary: None,
        metadata: serde_json::json!({
            "release_base_url": base_url,
            "target_triple": triple,
            "tag_name": tag,
            "release_url": release_url,
        }),
    }))
}

/// Populates the default OSS GitHub Releases detector (`danielsuo/impromptu`) when `cfg` is
/// enabled and carries no explicit detector, updater, `release_base_url` mirror,
/// `source_checkout` mode, or `head` channel.
///
/// Leaves `cfg.mode` untouched so local `--repo` source builds stay allowed and standard
/// non-cloud installs do not require `/etc/impromptu/release-signing-key.pub`.
pub fn apply_oss_default_release_detector(cfg: &mut UpgradeConfig) -> bool {
    if !cfg.enabled
        || cfg.detector.is_some()
        || cfg.check_cmd.is_some()
        || cfg.updater.is_some()
        || cfg.apply_cmd.is_some()
        || cfg.release_base_url.is_some()
        || cfg.mode == Some(UpdateSourceMode::SourceCheckout)
        || cfg.channel == HEAD_CHANNEL_NAME
    {
        return false;
    }
    cfg.detector = Some(DetectorConfig::GithubRelease {
        repo: DEFAULT_GITHUB_RELEASE_REPO.to_string(),
        api_base: DEFAULT_GITHUB_API_BASE.to_string(),
        poll_secs: cfg.poll_secs,
    });
    true
}

/// Infers `<state_dir>` from [`super::ENV_UPGRADE_SUPERVISOR_SOCK`] when it points to
/// `<state_dir>/run/supervise.sock`.
pub fn resolve_supervisor_data_dir_from_env() -> Option<PathBuf> {
    let raw = std::env::var_os(super::ENV_UPGRADE_SUPERVISOR_SOCK)?;
    let sock = PathBuf::from(raw);
    if sock.file_name() != Some(OsStr::new("supervise.sock")) {
        return None;
    }
    let run_dir = sock.parent()?;
    if run_dir.file_name() != Some(OsStr::new("run")) {
        return None;
    }
    run_dir.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
}

/// Resolves the active [`SuperviseLayout`], honoring `ENV_UPGRADE_SUPERVISOR_SOCK` for
/// supervised children spawned under a custom `--data-dir`.
pub fn resolve_runtime_supervise_layout(cfg_path: Option<&Path>) -> Result<SuperviseLayout, String> {
    let data_dir = resolve_supervisor_data_dir_from_env();
    SuperviseLayout::resolve(cfg_path, None, data_dir.as_deref(), None)
}

/// Loads `[upgrade]` for a server process and optionally applies the OSS default GitHub
/// Releases detector when `oss_default` is `true`.
pub fn load_server_upgrade_config(
    cfg_path: Option<&Path>,
    layout: &SuperviseLayout,
    oss_default: bool,
) -> Result<UpgradeConfig, String> {
    let mut cfg = match cfg_path {
        Some(p) => load_upgrade_config(Some(p))?,
        None => load_layout_upgrade_config(layout)?,
    };
    if oss_default {
        apply_oss_default_release_detector(&mut cfg);
    }
    Ok(cfg)
}

/// Whether the running server may apply a verified release-artifact upgrade in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseApplyReadiness {
    pub can_apply: bool,
    pub disabled_reason: Option<String>,
}

impl ReleaseApplyReadiness {
    fn enabled() -> Self {
        Self { can_apply: true, disabled_reason: None }
    }

    fn disabled(reason: impl Into<String>) -> Self {
        Self { can_apply: false, disabled_reason: Some(reason.into()) }
    }
}

fn is_existing_dir_writable(dir: &Path) -> bool {
    let Ok(meta) = fs::metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || meta.permissions().readonly() {
        return false;
    }
    tempfile::tempfile_in(dir).is_ok()
}

fn is_dir_or_nearest_ancestor_writable(dir: &Path) -> bool {
    for ancestor in dir.ancestors() {
        if ancestor.as_os_str().is_empty() {
            return false;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(_) => return is_existing_dir_writable(ancestor),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        }
    }
    false
}

fn is_symlink_to_current_slot_bin(target: &Path, slots_dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(target) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    let slots_root = fs::canonicalize(slots_dir).unwrap_or_else(|_| slots_dir.to_path_buf());
    let slot_link_bin = slots_root.join("current/bin/imp");
    fs::read_link(target).ok().as_deref() == Some(slot_link_bin.as_path())
}

/// Evaluates whether the running OSS `imp` binary can safely self-update via release artifacts.
///
/// Returned `disabled_reason` strings are intentionally free of host filesystem paths so they
/// remain safe to expose on `GET /api/version`.
pub fn evaluate_release_apply_readiness(
    cfg: &UpgradeConfig,
    current_version: &str,
    exe_path: Option<&Path>,
    cli_target: Option<&Path>,
    slots_dir: &Path,
) -> ReleaseApplyReadiness {
    if !cfg.enabled {
        return ReleaseApplyReadiness::disabled("upgrade pipeline disabled");
    }
    if is_unstamped_dev_version(current_version) {
        let ver = validate_version_token(strip_version_prefix(current_version))
            .unwrap_or_else(|_| "unknown".to_string());
        return ReleaseApplyReadiness::disabled(format!(
            "Unstamped local dev build ({ver}); automatic release updates are disabled."
        ));
    }
    if current_release_archive_triple().is_err() {
        return ReleaseApplyReadiness::disabled(
            "No prebuilt release archive is available for this platform.",
        );
    }
    if cfg.is_release_artifact_mode() {
        let key_path = cfg
            .signing_pubkey_path
            .as_deref()
            .unwrap_or_else(|| Path::new(DEFAULT_SIGNING_PUBKEY_PATH));
        if !key_path.is_file() {
            return ReleaseApplyReadiness::disabled(
                "Release signing public key is missing; configure [upgrade].signing_pubkey_path.",
            );
        }
    }
    let Some(exe) = exe_path else {
        return ReleaseApplyReadiness::disabled(
            "Cannot determine running binary path for self-update.",
        );
    };
    if exe.file_name() != Some(OsStr::new(OSS_IMP_BINARY_NAME)) {
        return ReleaseApplyReadiness::disabled(
            "Running binary is not a standard imp release binary.",
        );
    }
    if !super::is_path_parent_inside_dir(exe, slots_dir) {
        let writable = exe
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .is_some_and(is_existing_dir_writable);
        if !writable {
            return ReleaseApplyReadiness::disabled(
                "Installed binary directory is not writable; upgrade manually.",
            );
        }
    }
    if let Some(target) = cli_target {
        if !super::is_path_parent_inside_dir(target, slots_dir)
            && !is_symlink_to_current_slot_bin(target, slots_dir)
        {
            let writable = target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .is_some_and(is_dir_or_nearest_ancestor_writable);
            if !writable {
                return ReleaseApplyReadiness::disabled(
                    "Installed binary directory is not writable; upgrade manually.",
                );
            }
        }
    }
    if !is_dir_or_nearest_ancestor_writable(slots_dir) {
        return ReleaseApplyReadiness::disabled(
            "Update slot directory is not writable; upgrade manually.",
        );
    }
    ReleaseApplyReadiness::enabled()
}

/// Resolves the active process's CLI sync target using `IMP_INSTALL_DIR` and `argv[0]`.
pub fn resolve_runtime_cli_sync_target(
    layout: &SuperviseLayout,
    cfg_path: Option<&Path>,
    exe_path: Option<&Path>,
) -> Option<PathBuf> {
    let install_dir_env = std::env::var_os(super::ENV_IMP_INSTALL_DIR).map(PathBuf::from);
    let argv0 = std::env::args_os().next().map(PathBuf::from);
    super::resolve_cli_sync_target(
        layout,
        cfg_path,
        exe_path,
        argv0.as_deref(),
        install_dir_env.as_deref(),
    )
}

/// Evaluates `can_apply` and `disabled_reason` for either the OSS release-artifact channel or a
/// configured custom `[upgrade.updater]` / `apply_cmd`.
pub fn evaluate_server_apply_readiness(
    cfg: &UpgradeConfig,
    layout: &SuperviseLayout,
    cfg_path: Option<&Path>,
    current_version: &str,
    exe_path: Option<&Path>,
    oss_release_enabled: bool,
) -> ReleaseApplyReadiness {
    if !cfg.enabled {
        return ReleaseApplyReadiness::disabled("upgrade pipeline disabled");
    }
    let env_base = env_release_base_url();
    if oss_release_enabled && is_oss_release_apply_channel(cfg, env_base.as_deref()) {
        let cli_target = resolve_runtime_cli_sync_target(layout, cfg_path, exe_path);
        return evaluate_release_apply_readiness(
            cfg,
            current_version,
            exe_path,
            cli_target.as_deref(),
            &layout.slots_dir,
        );
    }
    ReleaseApplyReadiness {
        can_apply: build_updater(cfg).is_some(),
        disabled_reason: None,
    }
}

/// Returns the path to the shared `0600` cached [`UpdateCatalogSnapshot`] file.
pub fn update_status_cache_path(layout: &SuperviseLayout) -> PathBuf {
    layout.run_dir.join(UPDATE_STATUS_CACHE_FILENAME)
}

/// Atomically persists a normalized, validated [`UpdateCatalogSnapshot`] to `<run_dir>/update_status.json`.
pub fn write_cached_update_catalog(
    layout: &SuperviseLayout,
    snapshot: &UpdateCatalogSnapshot,
) -> Result<(), String> {
    let mut clean = snapshot.clone();
    clean.normalize();
    clean.validate()?;
    let bytes = serde_json::to_vec(&clean)
        .map_err(|e| format!("failed serializing cached update catalog: {e}"))?;
    if bytes.len() as u64 > MAX_UPDATE_STATUS_CACHE_BYTES {
        return Err(format!(
            "cached update catalog exceeds {MAX_UPDATE_STATUS_CACHE_BYTES} bytes"
        ));
    }
    ensure_private_dir_strict(&layout.run_dir)?;
    write_file_atomic_mode(&update_status_cache_path(layout), &bytes, true)
}

/// Reads a cached [`UpdateCatalogSnapshot`] fail-closed, returning `None` when absent, invalid,
/// symlinked, oversized, or recorded by a different `current_version`.
pub fn read_cached_update_catalog(
    layout: &SuperviseLayout,
    current_version: &str,
) -> Option<UpdateCatalogSnapshot> {
    let path = update_status_cache_path(layout);
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_UPDATE_STATUS_CACHE_BYTES
    {
        return None;
    }
    let file = fs::File::open(&path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_UPDATE_STATUS_CACHE_BYTES + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_UPDATE_STATUS_CACHE_BYTES {
        return None;
    }
    let snap: UpdateCatalogSnapshot = serde_json::from_slice(&buf).ok()?;
    snap.validate().ok()?;
    if strip_version_prefix(&snap.build_info.version) != strip_version_prefix(current_version) {
        return None;
    }
    Some(snap)
}

fn version_update_state_str(state: VersionUpdateState) -> &'static str {
    match state {
        VersionUpdateState::Unconfigured => "unconfigured",
        VersionUpdateState::Unknown => "unknown",
        VersionUpdateState::UpToDate => "up_to_date",
        VersionUpdateState::UpdateAvailable => "update_available",
        VersionUpdateState::Updating => "updating",
        VersionUpdateState::Error => "error",
    }
}

/// Projects an [`UpdateCatalogSnapshot`]'s server entry into a scrubbed [`ServerUpdateSummary`].
pub fn summarize_catalog_server_update(cat: &UpdateCatalogSnapshot) -> ServerUpdateSummary {
    let s = &cat.server;
    let st = UpdateStatus {
        available: matches!(
            s.status,
            VersionUpdateState::UpdateAvailable | VersionUpdateState::Updating
        ),
        status: version_update_state_str(s.status).to_string(),
        current: s.current_version.clone(),
        latest: s.available_version.clone(),
        current_rev: s.current_rev.clone(),
        available_rev: s.available_rev.clone(),
        summary: s.summary.clone(),
        pending_changes: s.pending_changes.clone(),
        total_pending_count: s.total_pending_count,
        area_counts: s.area_counts.clone(),
        channel: s.channel.clone(),
        can_apply: s.can_apply,
        disabled_reason: s.disabled_reason.clone(),
        stage: cat.active_run.as_ref().map(|r| r.stage.clone()),
        ..UpdateStatus::default()
    };
    summarize_server_update(&st, s.can_check)
}

const RUNTIME_READINESS_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(PartialEq, Eq)]
struct ReadinessCacheKey {
    cfg: UpgradeConfig,
    slots_dir: PathBuf,
    cfg_path: Option<PathBuf>,
    current_version: String,
    exe_path: Option<PathBuf>,
    env_base: Option<String>,
    install_dir_env: Option<std::ffi::OsString>,
}

struct CachedReadiness {
    key: ReadinessCacheKey,
    checked_at: Instant,
    readiness: ReleaseApplyReadiness,
}

static RUNTIME_READINESS_CACHE: std::sync::Mutex<Option<CachedReadiness>> =
    std::sync::Mutex::new(None);

fn evaluate_server_apply_readiness_cached(
    cfg: &UpgradeConfig,
    layout: &SuperviseLayout,
    cfg_path: Option<&Path>,
    current_version: &str,
    exe_path: Option<&Path>,
    env_base: Option<&str>,
) -> ReleaseApplyReadiness {
    let key = ReadinessCacheKey {
        cfg: cfg.clone(),
        slots_dir: layout.slots_dir.clone(),
        cfg_path: cfg_path.map(Path::to_path_buf),
        current_version: current_version.to_string(),
        exe_path: exe_path.map(Path::to_path_buf),
        env_base: env_base.map(str::to_string),
        install_dir_env: std::env::var_os(super::ENV_IMP_INSTALL_DIR),
    };
    let now = Instant::now();
    {
        let guard = impromptu_core::lock_or_recover(&RUNTIME_READINESS_CACHE);
        if let Some(entry) = guard.as_ref() {
            if entry.key == key
                && now.saturating_duration_since(entry.checked_at) < RUNTIME_READINESS_CACHE_TTL
            {
                return entry.readiness.clone();
            }
        }
    }
    let readiness =
        evaluate_server_apply_readiness(cfg, layout, cfg_path, current_version, exe_path, true);
    *impromptu_core::lock_or_recover(&RUNTIME_READINESS_CACHE) =
        Some(CachedReadiness { key, checked_at: now, readiness: readiness.clone() });
    readiness
}

fn build_oss_version_update_overlay_inner(
    cfg_path: Option<&Path>,
    layout: &SuperviseLayout,
    current_version: &str,
    exe_path: Option<&Path>,
    cache_readiness: bool,
) -> Option<(ServerUpdateSummary, Option<UpdateCatalogSnapshot>)> {
    let cfg = load_server_upgrade_config(cfg_path, layout, true).ok()?;
    if !cfg.enabled {
        return None;
    }
    let env_base = env_release_base_url();
    let channel = if env_base.is_some() {
        RELEASE_CHANNEL_NAME.to_string()
    } else if let Some(det) = build_detector(&cfg) {
        det.channel().to_string()
    } else if cfg.is_release_artifact_mode() || is_release_channel_without_custom_updater(&cfg) {
        RELEASE_CHANNEL_NAME.to_string()
    } else {
        return None;
    };
    let readiness = if cache_readiness {
        evaluate_server_apply_readiness_cached(
            &cfg,
            layout,
            cfg_path,
            current_version,
            exe_path,
            env_base.as_deref(),
        )
    } else {
        evaluate_server_apply_readiness(&cfg, layout, cfg_path, current_version, exe_path, true)
    };
    if let Some(mut cat) = read_cached_update_catalog(layout, current_version) {
        if cat.server.channel == channel {
            cat.read_only = false;
            cat.server.configured = true;
            cat.server.can_check = true;
            cat.server.can_apply = readiness.can_apply;
            cat.server.disabled_reason = readiness.disabled_reason;
            cat.normalize();
            let summary = summarize_catalog_server_update(&cat);
            return Some((summary, Some(cat)));
        }
    }
    let st = UpdateStatus {
        status: version_update_state_str(VersionUpdateState::Unknown).to_string(),
        current: Some(strip_version_prefix(current_version).to_string()),
        channel,
        can_apply: readiness.can_apply,
        disabled_reason: readiness.disabled_reason,
        ..UpdateStatus::default()
    };
    Some((summarize_server_update(&st, true), None))
}

/// Computes the zero-network `GET /api/version` update overlay for an OSS `imp` server.
///
/// Returns `None` when `[upgrade].enabled = false`, config is invalid, or no detector applies.
/// Emits `catalog` only after a cached probe exists for `current_version` and the active channel
/// so cold boots avoid eagerly loading the lazy versions bundle.
pub fn build_oss_version_update_overlay(
    cfg_path: Option<&Path>,
    layout: &SuperviseLayout,
    current_version: &str,
    exe_path: Option<&Path>,
) -> Option<(ServerUpdateSummary, Option<UpdateCatalogSnapshot>)> {
    build_oss_version_update_overlay_inner(cfg_path, layout, current_version, exe_path, false)
}

/// Merges `current_version` and an optional update overlay into a raw `GET /api/version` payload.
pub fn enrich_version_json_bytes(
    raw: &[u8],
    current_version: &str,
    overlay: Option<(&ServerUpdateSummary, Option<&UpdateCatalogSnapshot>)>,
) -> Option<Vec<u8>> {
    let mut val: Value = serde_json::from_slice(raw).ok()?;
    let obj = val.as_object_mut()?;
    if let Ok(ver) = validate_version_token(strip_version_prefix(current_version)) {
        obj.insert("server_version".into(), Value::String(ver));
    }
    match overlay {
        Some((summary, catalog)) => {
            obj.insert("server_update".into(), serde_json::to_value(summary).ok()?);
            if let Some(cat) = catalog {
                obj.insert("catalog".into(), serde_json::to_value(cat).ok()?);
                obj.insert("checked_at_ms".into(), serde_json::json!(cat.checked_at_ms));
            } else {
                obj.remove("catalog");
                obj.remove("checked_at_ms");
            }
        }
        None => {
            obj.insert("server_update".into(), Value::Null);
            obj.remove("catalog");
            obj.remove("checked_at_ms");
        }
    }
    serde_json::to_vec(&val).ok()
}

/// Enriches a `GET /api/version` JSON payload for the running OSS `imp` binary without performing
/// any outbound network I/O. Returns `None` when the leaf binary did not opt in.
pub fn enrich_runtime_oss_version_json(raw: &[u8], cfg_path: Option<&Path>) -> Option<Vec<u8>> {
    if !crate::oss_default_update_checker_enabled() {
        return None;
    }
    let current_version = crate::build_version();
    let exe_path = std::env::current_exe().ok();
    let overlay = resolve_runtime_supervise_layout(cfg_path).ok().and_then(|layout| {
        build_oss_version_update_overlay_inner(
            cfg_path,
            &layout,
            current_version,
            exe_path.as_deref(),
            true,
        )
    });
    enrich_version_json_bytes(
        raw,
        current_version,
        overlay.as_ref().map(|(summary, cat)| (summary, cat.as_ref())),
    )
}

/// Redacts and bounds an update-probe failure message for viewer-safe catalog summaries.
pub fn scrub_update_probe_error(err: &str) -> String {
    let redacted = redact_secrets(&impromptu_store::redact_uri_passwords_in_text(err));
    sanitize_version_text(&redacted, MAX_VERSION_SUMMARY_CHARS)
        .unwrap_or_else(|| "Update check failed".to_string())
}

/// Inputs for [`apply_oss_release_update`].
pub struct OssReleaseApplyRequest<'a> {
    pub cfg: &'a UpgradeConfig,
    pub layout: &'a SuperviseLayout,
    pub cfg_path: Option<&'a Path>,
    pub current_version: &'a str,
    pub exe_path: Option<&'a Path>,
    pub cli_target: Option<&'a Path>,
    pub release_base_url_override: Option<&'a str>,
    pub target_rev: Option<&'a str>,
    pub soak_secs: Option<u64>,
    pub force: bool,
}

/// Outcome returned by [`apply_oss_release_update`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OssReleaseApplyResult {
    pub changed: bool,
    pub restarting: bool,
    pub restart_required: bool,
    pub target_rev: Option<String>,
    pub slot_id: Option<String>,
    pub logs: Vec<String>,
}

/// Failure returned by [`apply_oss_release_update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OssReleaseApplyError {
    InvalidTarget(String),
    Failed(String),
}

fn target_rev_matches_candidate(expected: &str, candidate: &UpdateCandidate) -> bool {
    if candidate.target_rev.trim() == expected.trim() {
        return true;
    }
    match (normalize_release_tag(expected), normalize_release_tag(&candidate.target_rev)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Returns `true` when `cfg` configures a command-backed updater (`source_build`, `command`, or
/// legacy `apply_cmd`) eligible for [`FastCargoBuild`] argv tuning.
pub(crate) fn has_command_updater(cfg: &UpgradeConfig) -> bool {
    matches!(
        cfg.updater,
        Some(UpdaterConfig::SourceBuild { .. } | UpdaterConfig::Command { .. })
    ) || (cfg.updater.is_none() && cfg.apply_cmd.is_some())
}

/// Applies [`FastCargoBuild`] env/flag tuning to a command-backed updater in `cfg`.
pub(crate) fn apply_fast_cargo_tuning(cfg: &mut UpgradeConfig, tuning: &FastCargoBuild) {
    match &mut cfg.updater {
        Some(UpdaterConfig::SourceBuild { argv, .. } | UpdaterConfig::Command { argv }) => {
            *argv = tuning.apply_to_command_argv(argv);
        }
        None => {
            if let Some(ref mut argv) = cfg.apply_cmd {
                *argv = tuning.apply_to_command_argv(argv);
            }
        }
        _ => {}
    }
}

/// Returns the explicit `reload_target` binary path configured on `cfg.updater`, if any.
pub(crate) fn updater_reload_target(cfg: &UpgradeConfig) -> Option<&Path> {
    match cfg.updater.as_ref() {
        Some(
            UpdaterConfig::SourceBuild { reload_target, .. }
            | UpdaterConfig::PrecompiledBinary { reload_target, .. },
        ) => reload_target.as_deref(),
        _ => None,
    }
}

pub(crate) enum DetachedApplySource<'a> {
    StagingDir(&'a Path),
    Binary(&'a Path),
}

pub(crate) struct DetachedSupervisorApplySpec<'a> {
    pub exe: &'a Path,
    pub layout: &'a SuperviseLayout,
    pub cfg_path: Option<&'a Path>,
    pub slot_id: &'a str,
    pub source: DetachedApplySource<'a>,
    pub target_rev: Option<&'a str>,
    pub soak_secs: Option<u64>,
    pub force: bool,
}

pub(crate) fn spawn_detached_supervisor_apply(
    spec: DetachedSupervisorApplySpec<'_>,
) -> Result<(), String> {
    let log_out = super::open_log_file_0600(&spec.layout.logs_dir.join("upgrade.log"))?;
    let log_err =
        log_out.try_clone().map_err(|e| format!("failed cloning upgrade log handle: {e}"))?;
    let mut cmd = tokio::process::Command::new(spec.exe);
    scrub_child_env(&mut cmd, &[]);
    cmd.env_remove(super::ENV_SUPERVISOR_AGENT_TOKEN)
        .env_remove(super::ENV_SUPERVISOR_OWNER_TOKEN);
    if let Some(cfg_p) = spec.cfg_path.or(spec.layout.config_path.as_deref()) {
        cmd.arg("--config").arg(cfg_p);
    }
    cmd.args(["--json", "upgrade", "apply", "--data-dir"])
        .arg(&spec.layout.state_dir)
        .arg("--slot")
        .arg(spec.slot_id);
    match spec.source {
        DetachedApplySource::StagingDir(dir) => {
            cmd.arg("--staging-dir").arg(dir);
        }
        DetachedApplySource::Binary(bin) => {
            cmd.arg("--bin").arg(bin);
        }
    }
    if let Some(rev) = spec.target_rev.map(str::trim).filter(|r| !r.is_empty()) {
        cmd.arg("--target-rev").arg(rev);
    }
    if let Some(secs) = spec.soak_secs {
        cmd.arg("--soak-secs").arg(secs.to_string());
    }
    if spec.force {
        cmd.arg("--force");
    }
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err))
        .kill_on_drop(false);
    let mut child =
        cmd.spawn().map_err(|e| format!("failed launching detached `imp upgrade apply`: {e}"))?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

/// Maximum lines returned by [`read_upgrade_log_tail`].
pub const MAX_UPGRADE_LOG_TAIL_LINES: usize = 40;
const MAX_UPGRADE_LOG_TAIL_BYTES: u64 = 8 * 1024;
const MAX_UPGRADE_LOG_LINE_CHARS: usize = 512;

/// Strips ANSI/control characters, redacts secrets and URI passwords (after ANSI stripping so
/// ANSI-split credentials cannot slip through), and caps each line to `MAX_UPGRADE_LOG_LINE_CHARS`.
pub(crate) fn scrub_upgrade_log_entry(raw: &str) -> String {
    let scrubbed = impromptu_store::redact_uri_passwords_in_text(&scrub_update_log_line(raw));
    if scrubbed.chars().count() <= MAX_UPGRADE_LOG_LINE_CHARS {
        scrubbed
    } else {
        let mut out: String = scrubbed.chars().take(MAX_UPGRADE_LOG_LINE_CHARS - 1).collect();
        out.push('\u{2026}');
        out
    }
}

/// Scrubs and retains the trailing `<= max_lines` (capped at [`MAX_UPGRADE_LOG_TAIL_LINES`]) and
/// `<= 8 KiB` of non-empty upgrade log lines in chronological order.
pub(crate) fn bound_upgrade_log_tail<I, S>(lines: I, max_lines: usize) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let cap = max_lines.min(MAX_UPGRADE_LOG_TAIL_LINES);
    if cap == 0 {
        return Vec::new();
    }
    let cleaned: Vec<String> = lines
        .into_iter()
        .map(|line| scrub_upgrade_log_entry(line.as_ref()))
        .filter(|line| !line.is_empty())
        .collect();
    let max_bytes = usize::try_from(MAX_UPGRADE_LOG_TAIL_BYTES).unwrap_or(8192);
    let mut used = 0usize;
    let mut out = Vec::new();
    for line in cleaned.into_iter().rev().take(cap) {
        let next = used.saturating_add(line.len()).saturating_add(1);
        if next > max_bytes && !out.is_empty() {
            break;
        }
        used = next;
        out.push(line);
    }
    out.reverse();
    out
}

pub(crate) fn append_upgrade_log_line(layout: &SuperviseLayout, raw: &str) {
    use std::io::Write as _;

    let clean = scrub_upgrade_log_entry(raw);
    if clean.is_empty() {
        return;
    }
    let path = layout.logs_dir.join("upgrade.log");
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return;
        }
    }
    if let Ok(mut file) = super::open_log_file_0600(&path) {
        let _ = writeln!(file, "{clean}");
    }
}

/// Reads a bounded, symlink-rejected, secret- and ANSI-redacted tail of `<logs_dir>/upgrade.log`.
pub fn read_upgrade_log_tail(layout: &SuperviseLayout, max_lines: usize) -> Vec<String> {
    let cap = max_lines.min(MAX_UPGRADE_LOG_TAIL_LINES);
    if cap == 0 {
        return Vec::new();
    }
    let path = layout.logs_dir.join("upgrade.log");
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
        return Vec::new();
    }
    let raw = super::triad::read_log_tail_bounded(&path, MAX_UPGRADE_LOG_TAIL_BYTES);
    let mut lines = raw.lines();
    if meta.len() > MAX_UPGRADE_LOG_TAIL_BYTES {
        let _ = lines.next();
    }
    bound_upgrade_log_tail(lines, cap)
}

/// Checks readiness, probes, downloads and SHA-256-verifies a release archive into an isolated
/// staging slot, then hands it off to a live `imp up` supervisor (detached so the calling
/// `imp agent` can return `restarting: true` before the triad drains) or applies standalone.
pub async fn apply_oss_release_update(
    req: OssReleaseApplyRequest<'_>,
) -> Result<OssReleaseApplyResult, OssReleaseApplyError> {
    let layout = req.layout;
    let res = apply_oss_release_update_inner(req).await;
    if let Err(ref err) = res {
        let msg = match err {
            OssReleaseApplyError::InvalidTarget(m) | OssReleaseApplyError::Failed(m) => m.as_str(),
        };
        append_upgrade_log_line(layout, &format!("[failed] {msg}"));
    }
    res
}

async fn apply_oss_release_update_inner(
    req: OssReleaseApplyRequest<'_>,
) -> Result<OssReleaseApplyResult, OssReleaseApplyError> {
    let readiness = evaluate_release_apply_readiness(
        req.cfg,
        req.current_version,
        req.exe_path,
        req.cli_target,
        &req.layout.slots_dir,
    );
    if !readiness.can_apply {
        let reason =
            readiness.disabled_reason.unwrap_or_else(|| "self-update is disabled".to_string());
        return Err(OssReleaseApplyError::Failed(format!(
            "upgrade.apply unavailable: release upgrade pipeline cannot apply: {reason}"
        )));
    }
    let Some(exe) = req.exe_path else {
        return Err(OssReleaseApplyError::Failed(
            "upgrade.apply unavailable: missing running binary path".to_string(),
        ));
    };
    if read_active_head_sync_lock(&req.layout.head_sync_lock_path).is_some() {
        return Err(OssReleaseApplyError::Failed(
            "upgrade.apply unavailable: another update is already in progress".to_string(),
        ));
    }
    let triple = current_release_archive_triple().map_err(OssReleaseApplyError::Failed)?;
    append_upgrade_log_line(
        req.layout,
        &format!(
            "[staging] probing release update (current={}, target={}, triple={triple})",
            req.current_version,
            req.target_rev.unwrap_or("latest"),
        ),
    );
    let (base_url, allow_loopback_http) = match req.release_base_url_override {
        Some(b) => (b.to_string(), true),
        None => (resolve_release_base_url(req.cfg), false),
    };
    let candidate = if let Some(base) = req.release_base_url_override {
        probe_release_base_url_for_version(base, true, req.current_version).await
    } else if let Some(DetectorConfig::GithubRelease { ref repo, ref api_base, .. }) =
        req.cfg.detector
    {
        match GitHubReleaseDetector::with_api_base(repo, api_base) {
            Ok(det) => det.with_current_version(req.current_version).probe().await,
            Err(e) => Err(e),
        }
    } else if let Some(det) = build_detector(req.cfg) {
        det.probe().await
    } else {
        probe_release_base_url_for_version(&base_url, false, req.current_version).await
    }
    .map_err(OssReleaseApplyError::Failed)?;

    if let Some(expected_rev) = req.target_rev {
        if !candidate.as_ref().is_some_and(|c| target_rev_matches_candidate(expected_rev, c)) {
            return Err(OssReleaseApplyError::InvalidTarget(format!(
                "upgrade.apply target_rev '{expected_rev}' does not match probed candidate"
            )));
        }
    }
    let tag = match candidate {
        Some(c) => normalize_release_tag(&c.target_rev).map_err(OssReleaseApplyError::Failed)?,
        None if req.force => fetch_latest_release_tag_from_base_url(
            &base_url,
            triple,
            allow_loopback_http,
            RELEASE_CHECK_TIMEOUT,
        )
        .await
        .map_err(OssReleaseApplyError::Failed)?,
        None => {
            return Ok(OssReleaseApplyResult {
                changed: false,
                restarting: false,
                restart_required: false,
                target_rev: None,
                slot_id: None,
                logs: vec!["Already up to date".to_string()],
            });
        }
    };

    let signing_pubkey_path = if req.cfg.is_release_artifact_mode() {
        Some(
            req.cfg
                .signing_pubkey_path
                .clone()
                .unwrap_or_else(|| PathBuf::from(DEFAULT_SIGNING_PUBKEY_PATH)),
        )
    } else {
        req.cfg.signing_pubkey_path.clone()
    };
    let now_ms = now_epoch_ms();
    let run_id = format!("rel-{now_ms}");
    let base_slot = format!("slot-{tag}");
    let slot_id = if req.force
        && req.layout.slots_dir.join(&base_slot).exists()
        && !super::is_slot_quarantined(req.layout, &base_slot)
    {
        format!("{base_slot}-{now_ms}")
    } else {
        base_slot
    };
    let spec = ReleaseChannelDownloadSpec {
        release_base_url: base_url,
        tag: tag.clone(),
        target_triple: triple.to_string(),
        signing_pubkey_path,
        max_archive_bytes: req.cfg.max_staging_disk_mb.saturating_mul(1024 * 1024),
        allow_loopback_http,
        timeout: super::DEFAULT_BUILD_TIMEOUT,
    };
    append_upgrade_log_line(
        req.layout,
        &format!("[staging] downloading and verifying imp-{tag}-{triple}.tar.gz into {slot_id}"),
    );
    let (staging_dir, _) = stage_release_channel_archive(req.layout, &run_id, &slot_id, &spec)
        .await
        .map_err(|err| {
            cleanup_staging_slot_dir(&req.layout.slots_dir.join(format!("staging-{run_id}")));
            OssReleaseApplyError::Failed(err)
        })?;

    let supervisor_live =
        super::send_supervise_request(&req.layout.supervise_sock, &super::SuperviseRequest::Status)
            .await
            .is_ok_and(|r| r.ok);
    if supervisor_live {
        append_upgrade_log_line(
            req.layout,
            &format!("[restarting] verified {tag}; launching detached `imp upgrade apply` for {slot_id}"),
        );
        if let Err(err) = spawn_detached_supervisor_apply(DetachedSupervisorApplySpec {
            exe,
            layout: req.layout,
            cfg_path: req.cfg_path,
            slot_id: &slot_id,
            source: DetachedApplySource::StagingDir(&staging_dir),
            target_rev: Some(&tag),
            soak_secs: req.soak_secs,
            force: req.force,
        }) {
            cleanup_staging_slot_dir(&staging_dir);
            return Err(OssReleaseApplyError::Failed(err));
        }
        return Ok(OssReleaseApplyResult {
            changed: true,
            restarting: true,
            restart_required: false,
            target_rev: Some(tag.clone()),
            slot_id: Some(slot_id),
            logs: vec![format!("Downloaded and verified {tag}; applying via live supervisor")],
        });
    }

    append_upgrade_log_line(
        req.layout,
        &format!("[staging] verified {tag}; running standalone self-update for {slot_id}"),
    );

    // Use an ephemeral UI port for the standalone verification triad so it does not collide with
    // a running colocated `imp ui` server.
    let mut standalone_layout = req.layout.clone();
    standalone_layout.ui_port = 0;
    if let Err(err) = super::ensure_initial_slot_seeded_from(&standalone_layout, exe) {
        cleanup_staging_slot_dir(&staging_dir);
        return Err(OssReleaseApplyError::Failed(err));
    }
    let mut opts =
        super::SelfUpdateOpts::new(CandidateSource::PreStagedDir { staging_dir: staging_dir.clone() });
    opts.slot_id = Some(slot_id);
    opts.force_quarantined = req.force;
    opts.allow_source_build =
        Some(req.cfg.allow_source_build && !req.cfg.is_release_artifact_mode());
    opts.retain_slots = Some(req.cfg.retain_slots);
    opts.pre_migrate_backup = Some(req.cfg.pre_migrate_backup);
    if let Some(secs) = req.soak_secs {
        opts.soak_duration = Duration::from_secs(secs);
    }
    let outcome = match super::run_standalone_self_update(&standalone_layout, opts, false, None)
        .await
    {
        Ok(out) => out,
        Err(err) => {
            cleanup_staging_slot_dir(&staging_dir);
            return Err(OssReleaseApplyError::Failed(err));
        }
    };
    match outcome {
        super::SelfUpdateOutcome::Applied { new_slot, .. } => {
            if let Some(target) = req.cli_target {
                super::sync_cli_binary_to_current_slot_at(req.layout, target)
                    .map_err(OssReleaseApplyError::Failed)?;
            }
            Ok(OssReleaseApplyResult {
                changed: true,
                restarting: false,
                restart_required: true,
                target_rev: Some(tag.clone()),
                slot_id: Some(new_slot.clone()),
                logs: vec![format!(
                    "Downloaded, verified, and installed {tag} into {new_slot}; restart server to load it"
                )],
            })
        }
        super::SelfUpdateOutcome::RolledBack { failed_slot, restored_slot, reason, .. } => {
            Err(OssReleaseApplyError::Failed(format!(
                "upgrade apply rolled back slot '{failed_slot}' to '{restored_slot}': {reason}"
            )))
        }
    }
}
