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
    current_release_archive_triple, download_and_verify_release_archive, extract_sha256sums_entry,
    is_valid_executable_header, load_upgrade_config, release_archive_filename,
    validate_release_base_url, validate_release_tag, wait_for_readyz, ReleaseDownloadSpec,
    UpgradeConfig, VerifiedReleaseArchive, DEFAULT_MAX_STAGING_DISK_MB, DEFAULT_RELEASE_BASE_URL,
    DEFAULT_SIGNING_PUBKEY_PATH, INSTALL_METADATA_FILENAME, MAX_SHA256SUMS_BYTES,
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
