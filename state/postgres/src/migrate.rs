//! Universal streaming `imp state mirror` runner, out-of-band `run/{mirror,migration}_state.json`
//! status reporting, and atomic 8-step `imp state migrate --cutover` / 1-command `--rollback`
//! (`specs/cloud.md` §5, `INV-CLOUD-08..11`).
//!
//! All status updates and replication/fence markers are persisted strictly out-of-band (`0600`
//! atomic `rename(2)` files or isolated `__mirror__:<scope>` `store_meta` keys) so polling or
//! reporting progress never bumps `source.head_seq` or perturbs `imp-state-parity-v1` digests.

use crate::backend::PostgresBackend;
use crate::backup::{run_backup, run_restore_backup, BackupOptions, DEFAULT_BACKUP_KEEP};
use crate::config::{is_postgres_url, PostgresConfig, DEFAULT_SCOPE, ENV_POSTGRES_URL};
use crate::cutover::{
    abs_path, backup_postgres_env_file, copy_blobs_tree, create_dir_0700,
    load_strict_mirror_env_file, load_strict_postgres_env_file, read_file_mode,
    render_postgres_cutover_config, render_remote_target_cutover_config,
    render_sqlite_cutover_config, resolve_sqlite_bin, restore_postgres_env_file, scrub_cmd_env,
    set_file_mode, sha256_file, swap_staged_sqlite_into_place, truncate_redacted,
    CutoverConfigPatch, CUTOVER_BLOBS_BACKUP_DIRNAME, CUTOVER_CONFIG_BACKUP_FILENAME,
    CUTOVER_ENV_BACKUP_FILENAME, CUTOVER_MANIFEST_FILENAME, CUTOVER_STORE_BACKUP_FILENAME,
};
use crate::driver::PgDriver;
use crate::local_io::write_file_atomic_mode;
use crate::mirror::{
    clear_read_only_fence, compute_lag_ms, compute_store_parity,
    compute_store_parity_with_blob_reader, engage_read_only_fence,
    mirror_store_backend_to_postgres, mirror_store_backend_to_postgres_with_blob_reader,
    prepare_event, prepare_node,
    read_blob_bytes, read_mirror_fence_state, read_mirror_watermark, redact_endpoint_uri,
    redact_row_values, set_fence_migrated_to, set_replica_mode, sync_op_dedupe_postgres,
    validate_argv_url_no_password, BlobReader, ComputedParity, CoordinatorFenceToken,
    MirrorFenceState, MirrorOptions, MirrorReport, MirrorWatermark, NulSanitizationCounts,
    ParityComputeOptions, DEFAULT_MIRROR_BATCH_SIZE, E_MIRROR_TARGET_CONFLICT, E_SECRET_IN_ARGV,
    E_STORE_READ_ONLY_FENCED, FENCE_STATE_READ_ONLY_FENCED, MAX_MIRROR_BATCH_SIZE,
    REPLICA_MODE_READ_ONLY,
};
use crate::schema::POSTGRES_SCHEMA_VERSION;
use impromptu_core::state::{
    clamp_lease_ttl_ms, epoch_now_ms, redact_uri_passwords_in_text, sha256_hex_bytes,
    write_store_export_ndjson, CommitError, CommitMeta, CommitOp, CommitResult, LeaseGraphNode,
    Node, ParityCounts, ParityReport, Precondition, StoreBackend, StoreExportRecord,
    StoreExportRequest, StoreExportResult, StoreFileAction, StoreRead, StoreReadResult,
    StoreSyncMeta, DEFAULT_HUMAN_PRINCIPAL, LEASE_NODE_TAG, OMITTED_ACTOR,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Exit codes mandated by `specs/cloud.md` §5.4.
pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_PREFLIGHT: i32 = 3;
pub const EXIT_AUTH: i32 = 4;
pub const EXIT_DRAIN_TIMEOUT: i32 = 5;
pub const EXIT_PARITY_MISMATCH: i32 = 6;
pub const EXIT_READYZ_FAILED: i32 = 7;

/// Schema version for `run/mirror_state.json`.
pub const MIRROR_STATUS_SCHEMA_VERSION: u32 = 1;
/// Schema version for cloud `imp state migrate` `manifest.json`.
pub const MIGRATE_MANIFEST_SCHEMA_VERSION: u32 = 2;

/// Out-of-band status filenames under `<state_dir>/run/`.
pub const MIRROR_STATE_FILENAME: &str = "mirror_state.json";
pub const MIGRATION_STATE_FILENAME: &str = "migration_state.json";
const MIRRORS_SUBDIR: &str = "mirrors";

/// Single-flight migration lease node ID (mutually exclusive with [`SELF_UPDATE_LEASE_ID`]).
pub const STATE_MIGRATE_LEASE_ID: &str = "lease:system:state_migrate";
/// Self-update lease node ID checked atomically during cutover preflight.
pub const SELF_UPDATE_LEASE_ID: &str = "lease:system:self_update";
/// Cooperative maintenance-drain node ID.
pub const SYSTEM_MAINTENANCE_NODE_ID: &str = "system:maintenance";

/// Default and bounded CLI parameters (`specs/cloud.md` §5.2 & §5.4).
pub const DEFAULT_MIRROR_POLL_MS: u64 = 500;
pub const MIN_MIRROR_POLL_MS: u64 = 100;
pub const MAX_MIRROR_POLL_MS: u64 = 60_000;
pub const DEFAULT_DRAIN_TIMEOUT_SECS: u64 = 15;
pub const MIN_DRAIN_TIMEOUT_SECS: u64 = 5;
pub const MAX_DRAIN_TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_MAX_PREFLIGHT_LAG_EVENTS: u64 = 100;
pub const MAX_PREFLIGHT_LAG_EVENTS_CAP: u64 = 1_000;
pub const MAX_PROVIDER_AUTH_BUNDLE_BYTES: u64 = 256 * 1024;
const MIGRATE_LEASE_TTL_MS: i64 = 300_000;
const EXPORT_NDJSON_SNAPSHOT_FILENAME: &str = "store.export.ndjson";

/// Structured error codes (`specs/cloud.md` §4.4 & §5).
pub const E_USAGE: &str = "E_USAGE";
pub const E_PREFLIGHT_FAILED: &str = "E_PREFLIGHT_FAILED";
pub const E_REDACTED_MIRROR_NO_CUTOVER: &str = "E_REDACTED_MIRROR_NO_CUTOVER";
pub const E_NO_BLOBS_MIRROR_NO_CUTOVER: &str = "E_NO_BLOBS_MIRROR_NO_CUTOVER";
pub const E_MIGRATION_IN_PROGRESS: &str = "E_MIGRATION_IN_PROGRESS";
pub const E_APPROVAL_REQUIRED: &str = "E_APPROVAL_REQUIRED";
pub const E_DRAIN_TIMEOUT: &str = "E_DRAIN_TIMEOUT";
pub const E_PARITY_MISMATCH: &str = "E_PARITY_MISMATCH";
pub const E_READYZ_FAILED: &str = "E_READYZ_FAILED";
pub const E_TARGET_ADVANCED_USE_FREEZE_REVERSE: &str = "E_TARGET_ADVANCED_USE_FREEZE_REVERSE";
pub const E_SECRET_TRANSFER_FAILED: &str = "E_SECRET_TRANSFER_FAILED";
pub const E_SECRET_TRANSFER_UNAVAILABLE: &str = "E_SECRET_TRANSFER_UNAVAILABLE";
pub const E_REMOTE_IMPORT_UNSUPPORTED: &str = "E_REMOTE_IMPORT_UNSUPPORTED";
pub const E_POST_PROMOTE_TARGET_UNREACHABLE: &str = "E_POST_PROMOTE_TARGET_UNREACHABLE";
pub const E_SNAPSHOT_INTEGRITY: &str = "E_SNAPSHOT_INTEGRITY";
pub const E_SAME_ENDPOINT: &str = "E_SAME_ENDPOINT";
pub const E_ALREADY_ROLLED_BACK: &str = "E_ALREADY_ROLLED_BACK";

const ALLOWED_PROVIDER_AUTH_NAMES: &[&str] = &["claude", "codex", "agy", "gemini", "opencode"];
const EXCLUDED_PROVIDER_DIR_NAMES: &[&str] = &[
    "cache",
    "caches",
    ".cache",
    "log",
    "logs",
    "history",
    "tmp",
];

static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Structured, secret-redacted error with deterministic `specs/cloud.md` §5.4 exit code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MigrateError {
    pub code: &'static str,
    pub exit_code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

impl MigrateError {
    pub fn new(code: &'static str, exit_code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            exit_code,
            message: redact_uri_passwords_in_text(&message.into()),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: Value) -> Self {
        self.detail = Some(detail);
        self
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(E_USAGE, EXIT_USAGE, message)
    }

    pub fn preflight(message: impl Into<String>) -> Self {
        let msg = message.into();
        if msg.contains(E_MIRROR_TARGET_CONFLICT) {
            Self::new(E_MIRROR_TARGET_CONFLICT, EXIT_PREFLIGHT, msg)
        } else if msg.contains(E_REMOTE_IMPORT_UNSUPPORTED) {
            Self::new(E_REMOTE_IMPORT_UNSUPPORTED, EXIT_PREFLIGHT, msg)
        } else {
            Self::new(E_PREFLIGHT_FAILED, EXIT_PREFLIGHT, msg)
        }
    }

    pub fn to_json_body(&self) -> Value {
        json!({
            "ok": false,
            "code": self.code,
            "exit_code": self.exit_code,
            "error": self.message,
            "detail": self.detail,
        })
    }
}

impl fmt::Display for MigrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for MigrateError {}

/// Supported `imp state {mirror,migrate}` endpoint URI schemes (`specs/cloud.md` §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointKind {
    Sqlite,
    Postgres,
    Https,
}

/// Validated, credential-free endpoint URI parsed from CLI `argv`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEndpointUri {
    pub kind: EndpointKind,
    pub uri: String,
    pub sqlite_path: Option<PathBuf>,
    pub is_loopback_http: bool,
}

fn is_loopback_http_authority(rest: &str) -> bool {
    let before_q = rest.split(['?', '#']).next().unwrap_or(rest);
    let authority = before_q.split('/').next().unwrap_or(before_q);
    if authority.contains('@') || authority.is_empty() {
        return false;
    }
    if let Some(after_bracket) = authority.strip_prefix("[::1]") {
        return after_bracket.is_empty()
            || after_bracket
                .strip_prefix(':')
                .is_some_and(|p| p.parse::<u16>().is_ok_and(|n| n > 0));
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    host == "127.0.0.1" && port.is_none_or(|p| p.parse::<u16>().is_ok_and(|n| n > 0))
}

/// Parses and validates a `--from` / `--to` endpoint URI before opening any connection.
///
/// Rejects embedded `:password@`, `?password=`, or `?token=` with exit code `2`
/// ([`E_SECRET_IN_ARGV`]). Plain `http://` is permitted strictly on loopback `127.0.0.1` /
/// `[::1]`.
pub fn parse_endpoint_uri(
    flag: &str,
    raw: &str,
    env_hint: &str,
) -> Result<ParsedEndpointUri, MigrateError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MigrateError::usage(format!("{flag} must not be empty")));
    }
    if let Err(msg) = validate_argv_url_no_password(flag, trimmed, env_hint) {
        let code = if msg.contains(E_SECRET_IN_ARGV) {
            E_SECRET_IN_ARGV
        } else {
            E_USAGE
        };
        return Err(MigrateError::new(code, EXIT_USAGE, msg));
    }
    if let Some(path_str) = trimmed.strip_prefix("sqlite://") {
        if path_str.is_empty() {
            return Err(MigrateError::usage(format!(
                "{flag} sqlite:// URI requires a non-empty file path"
            )));
        }
        let path = PathBuf::from(path_str);
        return Ok(ParsedEndpointUri {
            kind: EndpointKind::Sqlite,
            uri: format!("sqlite://{path_str}"),
            sqlite_path: Some(path),
            is_loopback_http: false,
        });
    }
    if !trimmed.contains("://") {
        let path = PathBuf::from(trimmed);
        return Ok(ParsedEndpointUri {
            kind: EndpointKind::Sqlite,
            uri: format!("sqlite://{trimmed}"),
            sqlite_path: Some(path),
            is_loopback_http: false,
        });
    }
    if is_postgres_url(trimmed) {
        return Ok(ParsedEndpointUri {
            kind: EndpointKind::Postgres,
            uri: redact_endpoint_uri(trimmed),
            sqlite_path: None,
            is_loopback_http: false,
        });
    }
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        if host.is_empty() {
            return Err(MigrateError::usage(format!(
                "{flag} https:// URI requires a non-empty host"
            )));
        }
        return Ok(ParsedEndpointUri {
            kind: EndpointKind::Https,
            uri: redact_endpoint_uri(trimmed),
            sqlite_path: None,
            is_loopback_http: false,
        });
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        if !is_loopback_http_authority(rest) {
            return Err(MigrateError::usage(format!(
                "{flag} plain http:// is permitted only for loopback 127.0.0.1 / [::1]; use https:// for remote endpoints"
            )));
        }
        return Ok(ParsedEndpointUri {
            kind: EndpointKind::Https,
            uri: redact_endpoint_uri(trimmed),
            sqlite_path: None,
            is_loopback_http: true,
        });
    }
    let scheme = trimmed.split("://").next().unwrap_or("unknown");
    Err(MigrateError::usage(format!(
        "{flag} unsupported endpoint scheme '{scheme}://' (expected sqlite://, postgres://, or https://)"
    )))
}

/// Computes the deterministic default `--mirror-id` (`mir_<8-hex>`) from `(from, to, scope)`.
pub fn derive_mirror_id(from_uri: &str, to_uri: &str, scope: &str) -> String {
    let mut input = Vec::new();
    input.extend_from_slice(b"imp-mirror-id-v1\0");
    input.extend_from_slice(redact_endpoint_uri(from_uri).as_bytes());
    input.push(0);
    input.extend_from_slice(redact_endpoint_uri(to_uri).as_bytes());
    input.push(0);
    input.extend_from_slice(scope.as_bytes());
    let hex = sha256_hex_bytes(&input);
    format!("mir_{}", &hex[..8])
}

/// Validates a caller-supplied `--mirror-id` slug against path traversal and unsafe characters.
pub fn validate_mirror_id(raw: &str) -> Result<String, MigrateError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed == "."
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(MigrateError::usage(format!(
            "invalid --mirror-id '{trimmed}' (expected 1..=64 chars of [A-Za-z0-9._-], no '..')"
        )));
    }
    Ok(trimmed.to_string())
}

/// Generates a unique, filesystem-safe migration `run_id`.
pub fn generate_run_id() -> String {
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{}-{seq}", epoch_now_ms(), std::process::id())
}

/// Streaming mirror lifecycle phase (`specs/cloud.md` §5.2–§5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MirrorPhase {
    Snapshotting,
    Tailing,
    CaughtUp,
    Stopped,
    Failed,
}

/// Source endpoint summary inside [`MirrorStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorSourceInfo {
    pub kind: EndpointKind,
    pub uri: String,
    pub store_uid: String,
    pub head_seq: u64,
    pub events_floor_seq: u64,
}

/// Target endpoint summary inside [`MirrorStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorTargetInfo {
    pub kind: EndpointKind,
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub scope: String,
    pub head_seq: u64,
    pub events_floor_seq: u64,
}

/// Out-of-band `run/mirror_state.json` and `imp state mirror --status --json` wire payload
/// (`specs/cloud.md` §5.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MirrorStatus {
    pub schema_version: u32,
    pub mirror_id: String,
    pub phase: MirrorPhase,
    pub source: MirrorSourceInfo,
    pub target: MirrorTargetInfo,
    pub snapshot_progress_pct: f64,
    pub lag_events: u64,
    pub lag_ms: u64,
    pub bytes_synced: u64,
    pub include_blobs: bool,
    pub redact_secrets: bool,
    pub cutover_eligible: bool,
    pub counts: ParityCounts,
    pub nul_sanitized: NulSanitizationCounts,
    pub parity: Option<ParityReport>,
    pub updated_at_ms: i64,
    pub last_error: Option<String>,
}

impl MirrorStatus {
    /// Recomputes `cutover_eligible` strictly per `specs/cloud.md` §5.3.
    pub fn refresh_eligibility(&mut self) {
        self.cutover_eligible = self.phase == MirrorPhase::CaughtUp
            && self.lag_events == 0
            && self
                .parity
                .as_ref()
                .is_some_and(|p| p.matched && p.verified_at_seq == self.source.head_seq)
            && self.include_blobs
            && !self.redact_secrets
            && self.last_error.is_none();
    }
}

fn mirror_slot_path(run_dir: &Path, mirror_id: &str) -> PathBuf {
    run_dir.join(MIRRORS_SUBDIR).join(format!("{mirror_id}.json"))
}

fn mirror_stop_path(run_dir: &Path, mirror_id: &str) -> PathBuf {
    run_dir.join(MIRRORS_SUBDIR).join(format!("{mirror_id}.stop"))
}

/// Atomically writes `status` (`0600`, `fsync` + `rename(2)`) to `<run_dir>/mirror_state.json`
/// and `<run_dir>/mirrors/<mirror_id>.json`. Never touches any Store.
pub fn write_mirror_status(run_dir: &Path, status: &MirrorStatus) -> Result<(), String> {
    let id = validate_mirror_id(&status.mirror_id).map_err(|e| e.message)?;
    create_dir_0700(run_dir)?;
    create_dir_0700(&run_dir.join(MIRRORS_SUBDIR))?;
    let mut sanitized = status.clone();
    sanitized.source.uri = redact_endpoint_uri(&sanitized.source.uri);
    sanitized.target.uri = redact_endpoint_uri(&sanitized.target.uri);
    sanitized.last_error = sanitized
        .last_error
        .as_deref()
        .map(redact_uri_passwords_in_text);
    sanitized.refresh_eligibility();
    let bytes = serde_json::to_vec_pretty(&sanitized)
        .map_err(|e| format!("serialize mirror_state.json: {e}"))?;
    write_file_atomic_mode(&mirror_slot_path(run_dir, &id), &bytes, true)?;
    write_file_atomic_mode(&run_dir.join(MIRROR_STATE_FILENAME), &bytes, true)
}

/// Reads out-of-band [`MirrorStatus`] strictly from disk without touching or bumping any Store.
pub fn read_mirror_status(
    run_dir: &Path,
    mirror_id: Option<&str>,
) -> Result<Option<MirrorStatus>, String> {
    let path = match mirror_id {
        Some(raw) => {
            let id = validate_mirror_id(raw).map_err(|e| e.message)?;
            mirror_slot_path(run_dir, &id)
        }
        None => run_dir.join(MIRROR_STATE_FILENAME),
    };
    let raw = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read '{}': {e}", path.display())),
    };
    let status: MirrorStatus = serde_json::from_slice(&raw)
        .map_err(|e| format!("corrupt mirror status '{}': {e}", path.display()))?;
    Ok(Some(status))
}

/// Returns `true` if a graceful stop was requested for `mirror_id`.
pub fn is_mirror_stop_requested(run_dir: &Path, mirror_id: &str) -> bool {
    mirror_stop_path(run_dir, mirror_id).exists()
}

fn clear_mirror_stop(run_dir: &Path, mirror_id: &str) {
    let _ = fs::remove_file(mirror_stop_path(run_dir, mirror_id));
}

/// Requests a graceful stop of a running `--follow` mirror, preserving the target's
/// `MirrorWatermark` for idempotent resume.
pub fn request_mirror_stop(
    run_dir: &Path,
    mirror_id: Option<&str>,
) -> Result<MirrorStatus, MigrateError> {
    let mut status = read_mirror_status(run_dir, mirror_id)
        .map_err(MigrateError::preflight)?
        .ok_or_else(|| {
            MigrateError::preflight(match mirror_id {
                Some(id) => format!("no mirror state found for mirror_id '{id}'"),
                None => format!("no active mirror state at '{}'", run_dir.display()),
            })
        })?;
    let id = validate_mirror_id(&status.mirror_id)?;
    create_dir_0700(&run_dir.join(MIRRORS_SUBDIR)).map_err(MigrateError::preflight)?;
    write_file_atomic_mode(&mirror_stop_path(run_dir, &id), b"stop\n", true)
        .map_err(MigrateError::preflight)?;
    status.phase = MirrorPhase::Stopped;
    status.updated_at_ms = epoch_now_ms();
    status.refresh_eligibility();
    write_mirror_status(run_dir, &status).map_err(MigrateError::preflight)?;
    Ok(status)
}

/// Atomic cutover / rollback phase (`specs/cloud.md` §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationPhase {
    Preflight,
    MaintenanceDrain,
    SourceReadOnlyFenced,
    FinalDeltaDrain,
    ParityAssert,
    OptionalSealedSecretSync,
    Flipping,
    Committed,
    RollingBack,
    RolledBack,
    Aborted,
    FailedTargetLive,
}

/// Out-of-band `run/migration_state.json` progress snapshot (never mutates `source.head_seq`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationState {
    pub schema_version: u32,
    pub run_id: String,
    pub phase: MigrationPhase,
    pub source_uri_redacted: String,
    pub target_uri_redacted: String,
    pub manifest_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parity_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_mode: Option<MigrateRollbackMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub updated_at_ms: i64,
}

/// Ephemeral non-`seq` `store_migrated` SSE payload emitted after cross-instance promotion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreMigratedEvent {
    pub run_id: String,
    pub target_url: String,
    pub fence_seq: u64,
    pub promoted_seq: u64,
    pub parity_digest: String,
}

/// Atomically writes `run/migration_state.json` (`0600`, `fsync` + `rename(2)`).
pub fn write_migration_state(run_dir: &Path, state: &MigrationState) -> Result<(), String> {
    create_dir_0700(run_dir)?;
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| format!("serialize migration_state.json: {e}"))?;
    write_file_atomic_mode(&run_dir.join(MIGRATION_STATE_FILENAME), &bytes, true)
}

/// Reads `run/migration_state.json` if present.
pub fn read_migration_state(run_dir: &Path) -> Result<Option<MigrationState>, String> {
    let path = run_dir.join(MIGRATION_STATE_FILENAME);
    let raw = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read '{}': {e}", path.display())),
    };
    let state: MigrationState = serde_json::from_slice(&raw)
        .map_err(|e| format!("corrupt migration state '{}': {e}", path.display()))?;
    Ok(Some(state))
}

/// Resolves the latest active cutover `manifest.json` path recorded in `run/migration_state.json`.
pub fn resolve_latest_manifest_path(run_dir: &Path) -> Result<PathBuf, MigrateError> {
    let state = read_migration_state(run_dir)
        .map_err(MigrateError::preflight)?
        .ok_or_else(|| {
            MigrateError::preflight(format!(
                "no active cutover manifest recorded in '{}' (pass --manifest <PATH>)",
                run_dir.join(MIGRATION_STATE_FILENAME).display()
            ))
        })?;
    Ok(PathBuf::from(state.manifest_path))
}

/// Result of probing an endpoint's `/readyz` + discovery/sync metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyzProbe {
    pub status_code: u16,
    pub store_ok: bool,
    pub store_uid: String,
    pub head_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
}

/// Kind of Step 3 pre-cutover snapshot stored inside `backup_dir`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotKind {
    SqliteFile,
    PostgresDump,
    ExportNdjson,
}

/// Verified, self-contained Step 3 pre-cutover snapshot metadata persisted in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotArtifact {
    pub kind: SnapshotKind,
    pub path: String,
    pub sha256: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blobs_dir: Option<String>,
    #[serde(default)]
    pub blob_count: u64,
    #[serde(default)]
    pub blob_bytes: u64,
    pub fence_seq: u64,
}

/// Backend-agnostic endpoint contract for universal streaming mirror, cutover, and rollback.
pub trait MirrorEndpoint: Send + Sync {
    fn kind(&self) -> EndpointKind;
    fn redacted_uri(&self) -> &str;
    fn pg_schema(&self) -> Option<&str> {
        None
    }
    fn scope(&self) -> &str {
        DEFAULT_SCOPE
    }
    /// Canonical, credential-free physical identity used to reject `source == target` aliasing
    /// (intentionally independent of `store_uid`, which replicas share under `preserve_store_uid`).
    fn endpoint_identity(&self) -> String {
        format!(
            "{:?}|{}|{}",
            self.kind(),
            normalize_endpoint_uri(self.redacted_uri()),
            self.scope()
        )
    }
    /// Returns `true` when the endpoint already contains rows, events, blobs, or `head_seq > 0`.
    fn is_non_empty(&self) -> Result<bool, String> {
        let be = self.backend()?;
        match be.export(StoreExportRequest::Manifest {
            include_blobs: true,
        })? {
            StoreExportResult::Manifest(m) => Ok(m.active_nodes > 0
                || m.deleted_nodes > 0
                || m.node_tag_entries > 0
                || m.edges > 0
                || m.events > 0
                || m.sync_meta.head_seq > 0
                || m.blobs.unwrap_or(0) > 0),
            other => Err(format!("unexpected Manifest response: {other:?}")),
        }
    }
    /// Fails fast in cutover preflight (before draining) when `capture_snapshot` is unconfigured.
    fn snapshot_ready(&self) -> Result<(), String> {
        Ok(())
    }
    fn backend(&self) -> Result<Arc<dyn StoreBackend>, String>;
    fn as_postgres(&self) -> Option<&PostgresBackend> {
        None
    }
    fn read_watermark(&self) -> Result<Option<MirrorWatermark>, String>;
    fn read_fence_state(&self) -> Result<MirrorFenceState, String>;
    fn set_replica_mode(&self, read_only: bool) -> Result<(), String>;
    fn engage_read_only_fence(
        &self,
        token: &CoordinatorFenceToken,
        migrated_to: Option<&str>,
    ) -> Result<u64, String>;
    fn clear_read_only_fence(&self, token: &CoordinatorFenceToken) -> Result<(), String>;
    fn set_fence_migrated_to(
        &self,
        token: &CoordinatorFenceToken,
        target_url: &str,
    ) -> Result<(), String> {
        let _ = self.engage_read_only_fence(token, Some(target_url))?;
        Ok(())
    }
    fn commit_coordinator(
        &self,
        token: &CoordinatorFenceToken,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError>;
    fn mirror_from(
        &self,
        source: &dyn MirrorEndpoint,
        opts: &MirrorOptions,
    ) -> Result<MirrorReport, String>;

    fn sync_meta(&self) -> Result<StoreSyncMeta, String> {
        read_backend_sync_meta(self.backend()?.as_ref())
    }

    /// Returns `true` when blob reads must go through [`Self::read_blob`] rather than
    /// `StoreBackend::file_action` (for example content-addressed remote HTTP stores).
    fn has_custom_blob_reader(&self) -> bool {
        false
    }

    /// Reads raw bytes for an exported blob identified by `(path, sha256)`.
    fn read_blob(&self, path: &str, sha256: &str) -> Result<Option<Vec<u8>>, String> {
        let be = self.backend()?;
        read_blob_bytes(be.as_ref(), None, path, sha256)
    }

    fn compute_parity(&self, opts: &ParityComputeOptions) -> Result<ComputedParity, String> {
        let be = self.backend()?;
        if self.has_custom_blob_reader() {
            let reader = |path: &str, sha: &str| self.read_blob(path, sha);
            compute_store_parity_with_blob_reader(be.as_ref(), opts, Some(&reader))
        } else {
            compute_store_parity(be.as_ref(), opts)
        }
    }

    fn probe_readyz(&self) -> Result<ReadyzProbe, String> {
        let sm = self.sync_meta()?;
        Ok(ReadyzProbe {
            status_code: 200,
            store_ok: true,
            store_uid: sm.store_uid,
            head_seq: sm.head_seq,
            schema_version: (sm.schema_version > 0).then_some(sm.schema_version),
            protocol_version: None,
        })
    }

    fn capture_snapshot(&self, backup_dir: &Path) -> Result<SnapshotArtifact, String>;
    fn restore_snapshot(
        &self,
        backup_dir: &Path,
        artifact: &SnapshotArtifact,
    ) -> Result<u64, String>;
}

pub fn read_backend_sync_meta(backend: &dyn StoreBackend) -> Result<StoreSyncMeta, String> {
    match backend.read(StoreRead::SyncMeta)? {
        StoreReadResult::SyncMeta(m) => Ok(m),
        other => Err(format!("unexpected SyncMeta read result: {other:?}")),
    }
}

/// Configuration for locked in-process `pg_dump` / `pg_restore` snapshots.
#[derive(Debug, Clone)]
pub struct PgBackupConfig {
    pub env_file: PathBuf,
    pub pg_bin_dir: PathBuf,
    pub expected_schema: Option<String>,
    pub config_path: Option<PathBuf>,
}

impl PgBackupConfig {
    fn to_backup_options(&self, out_dir: PathBuf) -> BackupOptions {
        BackupOptions {
            env_file: self.env_file.clone(),
            pg_bin_dir: self.pg_bin_dir.clone(),
            out_dir,
            keep: DEFAULT_BACKUP_KEEP,
            dry_run: false,
            expected_schema: self.expected_schema.clone(),
            config_path: self.config_path.clone(),
        }
    }
}

/// Snapshot strategy for [`PostgresMirrorEndpoint`].
#[derive(Debug, Clone)]
pub enum PgSnapshotStrategy {
    /// Locked, verified `pg_dump` via [`run_backup`] and restore via [`run_restore_backup`].
    PgDump(PgBackupConfig),
    /// Lossless `store/export` NDJSON snapshot (for offline/hermetic drivers without `pg_dump`).
    ExportNdjson { sqlite_store_bin: Option<PathBuf> },
    /// Fail closed if a snapshot is requested without a configured backup strategy.
    Unconfigured,
}

/// Optional custom `/readyz` probe callback (e.g. HTTP `GET /readyz` + `/.well-known/impromptu`).
pub type ReadyzProbeFn = Arc<dyn Fn(&PostgresBackend) -> Result<ReadyzProbe, String> + Send + Sync>;

/// [`MirrorEndpoint`] backed by a [`PostgresBackend`].
pub struct PostgresMirrorEndpoint {
    backend: Arc<PostgresBackend>,
    uri: String,
    kind: EndpointKind,
    snapshot: PgSnapshotStrategy,
    readyz_fn: Option<ReadyzProbeFn>,
}

/// Formats a resolved [`PostgresConfig`] as a password-free URI (omitting `:<redacted>@`) so it
/// records the actual connected host/port/database and round-trips through [`parse_endpoint_uri`].
pub fn passwordless_postgres_uri(cfg: &PostgresConfig) -> String {
    let mut clean = cfg.clone();
    clean.password = None;
    redact_endpoint_uri(&clean.redacted_url())
}

impl PostgresMirrorEndpoint {
    pub fn new(backend: Arc<PostgresBackend>) -> Self {
        let uri = passwordless_postgres_uri(backend.config());
        Self {
            backend,
            uri,
            kind: EndpointKind::Postgres,
            snapshot: PgSnapshotStrategy::Unconfigured,
            readyz_fn: None,
        }
    }

    pub fn with_uri(mut self, kind: EndpointKind, uri: impl Into<String>) -> Self {
        self.kind = kind;
        self.uri = redact_endpoint_uri(&uri.into());
        self
    }

    pub fn with_snapshot_strategy(mut self, strategy: PgSnapshotStrategy) -> Self {
        self.snapshot = strategy;
        self
    }

    pub fn with_readyz_probe(mut self, probe: ReadyzProbeFn) -> Self {
        self.readyz_fn = Some(probe);
        self
    }
}

/// Opens a pooled [`PostgresBackend`] using strictly read-only schema verification (zero DDL,
/// zero advisory locks, zero `store_meta` seeding) for mirror sources, `--verify-digest`, and
/// `--dry-run` inspection.
pub fn open_postgres_read_only(config: PostgresConfig) -> Result<PostgresBackend, String> {
    PostgresBackend::open_read_only(config)
}

/// Opens a [`PostgresBackend`] over an existing [`PgDriver`] using strictly read-only schema
/// verification (zero DDL, zero `store_meta` seeding).
pub fn open_postgres_driver_read_only(
    driver: Arc<dyn PgDriver>,
    config: PostgresConfig,
) -> Result<PostgresBackend, String> {
    PostgresBackend::from_driver_read_only(driver, config)
}

fn canonicalize_path_best_effort(path: &Path) -> PathBuf {
    if let Ok(c) = fs::canonicalize(path) {
        return c;
    }
    let abs = abs_path(path).unwrap_or_else(|_| path.to_path_buf());
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) {
        if let Ok(cp) = fs::canonicalize(parent) {
            return cp.join(name);
        }
    }
    abs
}

fn normalize_endpoint_uri(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return trimmed.trim_end_matches('/').to_string();
    };
    let scheme_lc = scheme.to_ascii_lowercase();
    let before_qf = rest
        .split_once('#')
        .map_or(rest, |(b, _)| b)
        .split_once('?')
        .map_or_else(|| rest.split_once('#').map_or(rest, |(b, _)| b), |(b, _)| b);
    let (auth, path) = match before_qf.split_once('/') {
        Some((a, p)) => (a, p.trim_end_matches('/')),
        None => (before_qf, ""),
    };
    let host_port = auth
        .rsplit_once('@')
        .map_or(auth, |(_, hp)| hp)
        .to_ascii_lowercase();
    let host_port = match scheme_lc.as_str() {
        "https" => host_port.strip_suffix(":443").unwrap_or(&host_port),
        "http" => host_port.strip_suffix(":80").unwrap_or(&host_port),
        _ => host_port.as_str(),
    };
    format!("{scheme_lc}://{host_port}/{path}")
}

fn pg_endpoint_identity(cfg: &PostgresConfig) -> String {
    let host = if cfg.is_unix_socket() {
        canonicalize_path_best_effort(Path::new(cfg.host.trim()))
            .to_string_lossy()
            .into_owned()
    } else {
        cfg.host.trim().to_ascii_lowercase()
    };
    let db = cfg
        .dbname
        .as_deref()
        .or(cfg.user.as_deref())
        .unwrap_or("")
        .trim();
    format!(
        "postgres|{host}|{}|{db}|{}|{}",
        cfg.port, cfg.pg_schema, cfg.scope
    )
}

/// Rejects mirroring, cutover, or rollback when `source` and `target` resolve to the same
/// physical store scope (never keying on `store_uid`, which replicas intentionally share).
pub fn ensure_distinct_endpoints(
    source: &dyn MirrorEndpoint,
    target: &dyn MirrorEndpoint,
) -> Result<(), MigrateError> {
    if source.endpoint_identity() == target.endpoint_identity() {
        return Err(MigrateError::new(
            E_SAME_ENDPOINT,
            EXIT_PREFLIGHT,
            format!(
                "source and target resolve to the same endpoint ('{}' == '{}'); refusing self-mirror/cutover",
                source.redacted_uri(),
                target.redacted_uri()
            ),
        ));
    }
    if source.kind() == EndpointKind::Https
        && target.kind() == EndpointKind::Https
        && (source.as_postgres().is_none() || target.as_postgres().is_none())
        && normalize_endpoint_uri(source.redacted_uri())
            == normalize_endpoint_uri(target.redacted_uri())
    {
        return Err(MigrateError::new(
            E_SAME_ENDPOINT,
            EXIT_PREFLIGHT,
            format!(
                "source and target resolve to the same HTTPS endpoint ('{}'); refusing self-mirror/cutover",
                source.redacted_uri()
            ),
        ));
    }
    if let (Some(sp), Some(tp)) = (source.as_postgres(), target.as_postgres()) {
        if std::ptr::addr_eq(Arc::as_ptr(&sp.driver()), Arc::as_ptr(&tp.driver()))
            && sp.pg_schema() == tp.pg_schema()
            && sp.scope() == tp.scope()
        {
            return Err(MigrateError::new(
                E_SAME_ENDPOINT,
                EXIT_PREFLIGHT,
                format!(
                    "source and target share the same PostgreSQL driver, schema '{}', and scope '{}'; refusing self-mirror/cutover",
                    sp.pg_schema(),
                    sp.scope()
                ),
            ));
        }
    }
    Ok(())
}

fn watermark_has_nul_sanitized(ep: &dyn MirrorEndpoint) -> Result<bool, MigrateError> {
    Ok(ep
        .read_watermark()
        .map_err(MigrateError::preflight)?
        .is_some_and(|w| w.nul_sanitized_total > 0))
}

impl MirrorEndpoint for PostgresMirrorEndpoint {
    fn kind(&self) -> EndpointKind {
        self.kind
    }

    fn redacted_uri(&self) -> &str {
        &self.uri
    }

    fn pg_schema(&self) -> Option<&str> {
        Some(self.backend.pg_schema())
    }

    fn scope(&self) -> &str {
        self.backend.scope()
    }

    fn endpoint_identity(&self) -> String {
        pg_endpoint_identity(self.backend.config())
    }

    fn snapshot_ready(&self) -> Result<(), String> {
        if matches!(self.snapshot, PgSnapshotStrategy::Unconfigured) {
            return Err(
                "PostgreSQL source snapshot is unconfigured; pass --from-env-file (and --pg-bin-dir if pg_dump is outside /usr/bin)"
                    .to_string(),
            );
        }
        Ok(())
    }

    fn backend(&self) -> Result<Arc<dyn StoreBackend>, String> {
        Ok(Arc::clone(&self.backend) as Arc<dyn StoreBackend>)
    }

    fn as_postgres(&self) -> Option<&PostgresBackend> {
        Some(self.backend.as_ref())
    }

    fn read_watermark(&self) -> Result<Option<MirrorWatermark>, String> {
        read_mirror_watermark(&self.backend)
    }

    fn read_fence_state(&self) -> Result<MirrorFenceState, String> {
        read_mirror_fence_state(&self.backend)
    }

    fn set_replica_mode(&self, read_only: bool) -> Result<(), String> {
        set_replica_mode(&self.backend, read_only)
    }

    fn engage_read_only_fence(
        &self,
        token: &CoordinatorFenceToken,
        migrated_to: Option<&str>,
    ) -> Result<u64, String> {
        engage_read_only_fence(&self.backend, token, migrated_to)
    }

    fn clear_read_only_fence(&self, token: &CoordinatorFenceToken) -> Result<(), String> {
        clear_read_only_fence(&self.backend, token)
    }

    fn set_fence_migrated_to(
        &self,
        token: &CoordinatorFenceToken,
        target_url: &str,
    ) -> Result<(), String> {
        set_fence_migrated_to(&self.backend, token, target_url)
    }

    fn commit_coordinator(
        &self,
        token: &CoordinatorFenceToken,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.backend.commit_as_coordinator(
            token,
            caller,
            preconditions,
            ops,
            &CommitMeta::default(),
        )
    }

    fn mirror_from(
        &self,
        source: &dyn MirrorEndpoint,
        opts: &MirrorOptions,
    ) -> Result<MirrorReport, String> {
        ensure_distinct_endpoints(source, self).map_err(|e| e.to_string())?;
        let src_be = source.backend()?;
        let reader_fn = |path: &str, sha: &str| source.read_blob(path, sha);
        let blob_reader: Option<&BlobReader<'_>> =
            source.has_custom_blob_reader().then_some(&reader_fn);
        let mut report = mirror_store_backend_to_postgres_with_blob_reader(
            src_be.as_ref(),
            &self.backend,
            opts,
            blob_reader,
        )?;
        if let Some(src_pg) = source.as_postgres() {
            report.op_dedupe_synced = sync_op_dedupe_postgres(
                src_pg,
                &self.backend,
                opts.batch_size,
                opts.dry_run,
                opts.redact_secrets,
            )?;
        }
        Ok(report)
    }

    fn probe_readyz(&self) -> Result<ReadyzProbe, String> {
        if let Some(ref f) = self.readyz_fn {
            return f(&self.backend);
        }
        let sm = self.sync_meta()?;
        Ok(ReadyzProbe {
            status_code: 200,
            store_ok: true,
            store_uid: sm.store_uid,
            head_seq: sm.head_seq,
            schema_version: (sm.schema_version > 0).then_some(sm.schema_version),
            protocol_version: None,
        })
    }

    fn capture_snapshot(&self, backup_dir: &Path) -> Result<SnapshotArtifact, String> {
        create_dir_0700(backup_dir)?;
        let fence_seq = self.sync_meta()?.head_seq;
        match &self.snapshot {
            PgSnapshotStrategy::PgDump(cfg) => {
                let pg_out = backup_dir.join("pg_backup");
                let rep = run_backup(&cfg.to_backup_options(pg_out))?;
                let manifest = rep
                    .manifest
                    .ok_or_else(|| "run_backup returned no manifest".to_string())?;
                Ok(SnapshotArtifact {
                    kind: SnapshotKind::PostgresDump,
                    path: rep.dump_path.to_string_lossy().into_owned(),
                    sha256: manifest.sha256,
                    size_bytes: manifest.size_bytes,
                    blobs_dir: None,
                    blob_count: 0,
                    blob_bytes: 0,
                    fence_seq,
                })
            }
            PgSnapshotStrategy::ExportNdjson { .. } => {
                let dst = backup_dir.join(EXPORT_NDJSON_SNAPSHOT_FILENAME);
                let tmp = backup_dir.join(format!(".{EXPORT_NDJSON_SNAPSHOT_FILENAME}.tmp"));
                let mut file = fs::File::create(&tmp)
                    .map_err(|e| format!("create '{}': {e}", tmp.display()))?;
                set_file_mode(&tmp, 0o600)?;
                let exp_manifest = write_store_export_ndjson(
                    self.backend.as_ref(),
                    DEFAULT_MIRROR_BATCH_SIZE,
                    true,
                    &mut file,
                )?;
                file.flush()
                    .and_then(|()| file.sync_all())
                    .map_err(|e| format!("sync '{}': {e}", tmp.display()))?;
                drop(file);
                fs::rename(&tmp, &dst)
                    .map_err(|e| format!("rename '{}': {e}", dst.display()))?;
                let sha256 = sha256_file(&dst)?;
                let size_bytes = fs::metadata(&dst)
                    .map_err(|e| format!("stat '{}': {e}", dst.display()))?
                    .len();
                Ok(SnapshotArtifact {
                    kind: SnapshotKind::ExportNdjson,
                    path: dst.to_string_lossy().into_owned(),
                    sha256,
                    size_bytes,
                    blobs_dir: None,
                    blob_count: exp_manifest.blobs.unwrap_or(0),
                    blob_bytes: 0,
                    fence_seq,
                })
            }
            PgSnapshotStrategy::Unconfigured => Err(
                "postgres pre-cutover snapshot requires --from-env-file and pg_dump/pg_restore (pass --pg-bin-dir)"
                    .into(),
            ),
        }
    }

    fn restore_snapshot(
        &self,
        backup_dir: &Path,
        artifact: &SnapshotArtifact,
    ) -> Result<u64, String> {
        let dump_path = Path::new(&artifact.path);
        match (&self.snapshot, artifact.kind) {
            (PgSnapshotStrategy::PgDump(cfg), SnapshotKind::PostgresDump) => {
                run_restore_backup(
                    &cfg.to_backup_options(backup_dir.join("pg_backup")),
                    dump_path,
                    &artifact.sha256,
                )?;
                Ok(self.sync_meta()?.head_seq)
            }
            (
                PgSnapshotStrategy::ExportNdjson { sqlite_store_bin },
                SnapshotKind::ExportNdjson,
            ) => {
                let actual = sha256_file(dump_path)?;
                if actual != artifact.sha256 {
                    return Err(format!(
                        "{E_SNAPSHOT_INTEGRITY}: snapshot sha256 mismatch (expected {}, got {actual})",
                        artifact.sha256
                    ));
                }
                let bin = resolve_sqlite_bin(sqlite_store_bin.as_deref(), None)?;
                let stage_dir = backup_dir.join(format!(".restore-stage-{}", generate_run_id()));
                create_dir_0700(&stage_dir)?;
                let stage_db = stage_dir.join("stage.db");
                let res = (|| -> Result<u64, String> {
                    let input = fs::File::open(dump_path)
                        .map_err(|e| format!("open '{}': {e}", dump_path.display()))?;
                    let mut cmd = Command::new(&bin);
                    scrub_cmd_env(&mut cmd, None);
                    cmd.args(["import-ndjson", "--dest"])
                        .arg(&stage_db)
                        .args(["--include-blobs", "--json"])
                        .stdin(Stdio::from(input))
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    let out = cmd
                        .output()
                        .map_err(|e| format!("spawn '{}': {e}", bin.display()))?;
                    if !out.status.success() {
                        return Err(format!(
                            "import-ndjson failed ({}): {}",
                            out.status,
                            truncate_redacted(&out.stderr)
                        ));
                    }
                    let staged =
                        crate::rpc_stdio::open_read_only_sqlite_rpc(&stage_db, Some(&bin), None)?;
                    let rep = mirror_store_backend_to_postgres(
                        staged.as_ref(),
                        &self.backend,
                        &MirrorOptions {
                            include_blobs: true,
                            strict_target_fence: true,
                            reset_target: true,
                            preserve_store_uid: true,
                            ..Default::default()
                        },
                    )?;
                    if !rep.parity_ok {
                        return Err("NDJSON snapshot restore failed parity check".into());
                    }
                    Ok(rep.events_seq)
                })();
                let _ = fs::remove_dir_all(&stage_dir);
                res
            }
            _ => Err(format!(
                "cannot restore snapshot kind {:?} with configured postgres snapshot strategy",
                artifact.kind
            )),
        }
    }
}

/// Out-of-band sidecar metadata for non-PostgreSQL local endpoints (e.g. `sqlite://`), mirroring
/// the isolated `__mirror__:<scope>` `store_meta` namespace without mutating `store.db`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SidecarMirrorMeta {
    #[serde(default)]
    watermark: Option<MirrorWatermark>,
    #[serde(default)]
    fence: MirrorFenceState,
    #[serde(default)]
    original_mode: Option<u32>,
}

fn read_sidecar_meta(path: &Path) -> Result<SidecarMirrorMeta, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("corrupt mirror sidecar '{}': {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SidecarMirrorMeta::default()),
        Err(e) => Err(format!("read mirror sidecar '{}': {e}", path.display())),
    }
}

fn write_sidecar_meta(path: &Path, meta: &SidecarMirrorMeta) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(meta)
        .map_err(|e| format!("serialize mirror sidecar: {e}"))?;
    write_file_atomic_mode(path, &bytes, true)
}

/// Streaming NDJSON line filter that redacts `Nodes`, `Events`, and `TableRows` export records
/// before forwarding them to `impromptu-store import-ndjson`.
struct RedactingNdjsonWriter<'a, W: std::io::Write> {
    inner: &'a mut W,
    buf: Vec<u8>,
    nuls: NulSanitizationCounts,
    primary_keys: BTreeMap<String, String>,
}

impl<'a, W: std::io::Write> RedactingNdjsonWriter<'a, W> {
    fn new(inner: &'a mut W) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            nuls: NulSanitizationCounts::default(),
            primary_keys: BTreeMap::new(),
        }
    }

    fn flush_line(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let rec: StoreExportRecord = serde_json::from_slice(&self.buf)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let redacted = match rec {
            StoreExportRecord::Manifest { manifest } => {
                for tbl in &manifest.tables {
                    self.primary_keys
                        .insert(tbl.spec.name.clone(), tbl.spec.primary_key.clone());
                }
                StoreExportRecord::Manifest { manifest }
            }
            StoreExportRecord::Nodes { rows } => StoreExportRecord::Nodes {
                rows: rows
                    .into_iter()
                    .map(|n| prepare_node(n, true, &mut self.nuls))
                    .collect(),
            },
            StoreExportRecord::Events { rows } => StoreExportRecord::Events {
                rows: rows
                    .into_iter()
                    .map(|e| prepare_event(e, true, &mut self.nuls))
                    .collect(),
            },
            StoreExportRecord::TableRows { table, rows } => {
                let pk = self.primary_keys.get(&table).map(String::as_str);
                StoreExportRecord::TableRows {
                    rows: rows.into_iter().map(|r| redact_row_values(r, pk)).collect(),
                    table,
                }
            }
            other => other,
        };
        serde_json::to_writer(&mut *self.inner, &redacted)
            .map_err(std::io::Error::other)?;
        self.inner.write_all(b"\n")?;
        self.buf.clear();
        Ok(())
    }
}

impl<W: std::io::Write> std::io::Write for RedactingNdjsonWriter<'_, W> {
    fn write(&mut self, mut data: &[u8]) -> std::io::Result<usize> {
        let total = data.len();
        while let Some(nl) = data.iter().position(|&b| b == b'\n') {
            self.buf.extend_from_slice(&data[..nl]);
            self.flush_line()?;
            data = &data[nl + 1..];
        }
        self.buf.extend_from_slice(data);
        Ok(total)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_line()?;
        self.inner.flush()
    }
}

/// Optional in-process SQLite opener `(path, read_only) -> Arc<dyn StoreBackend>`.
pub type SqliteOpenFn =
    Arc<dyn Fn(&Path, bool) -> Result<Arc<dyn StoreBackend>, String> + Send + Sync>;
/// Optional in-process WAL-safe SQLite backup `(src, dst) -> sha256_hex`.
pub type SqliteBackupFn = Arc<dyn Fn(&Path, &Path) -> Result<String, String> + Send + Sync>;

#[derive(Debug, Deserialize)]
struct SqliteImportSummary {
    source_head_seq: u64,
    head_seq: u64,
    source_events_floor_seq: u64,
    events_floor_seq: u64,
    source_after_cursor: u64,
    after_cursor: u64,
    source_blobs: u64,
    imported_blobs: u64,
    parity_ok: bool,
}

#[derive(Debug, Deserialize)]
struct SqliteBackupSummary {
    sha256: String,
}

/// [`MirrorEndpoint`] backed by a local SQLite `store.db` file (pure-Rust; delegates SQLite I/O
/// to `impromptu-store` RPC/CLI or caller-injected in-process callbacks from `imp`).
pub struct SqliteMirrorEndpoint {
    path: PathBuf,
    uri: String,
    sidecar_path: PathBuf,
    sqlite_bin: Option<PathBuf>,
    config_path: Option<PathBuf>,
    open_fn: Option<SqliteOpenFn>,
    backup_fn: Option<SqliteBackupFn>,
    read_only_source: bool,
}

impl SqliteMirrorEndpoint {
    pub fn new(path: PathBuf) -> Self {
        let uri = format!("sqlite://{}", path.display());
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("store.db");
        let sidecar_path = path.with_file_name(format!(".{file_name}.mirror_meta.json"));
        Self {
            path,
            uri,
            sidecar_path,
            sqlite_bin: None,
            config_path: None,
            open_fn: None,
            backup_fn: None,
            read_only_source: false,
        }
    }

    pub fn with_sqlite_bin(mut self, bin: Option<PathBuf>) -> Self {
        self.sqlite_bin = bin;
        self
    }

    pub fn with_config_path(mut self, cfg: Option<PathBuf>) -> Self {
        self.config_path = cfg;
        self
    }

    pub fn with_open_fn(mut self, f: SqliteOpenFn) -> Self {
        self.open_fn = Some(f);
        self
    }

    pub fn with_backup_fn(mut self, f: SqliteBackupFn) -> Self {
        self.backup_fn = Some(f);
        self
    }

    pub fn with_read_only_source(mut self, read_only: bool) -> Self {
        self.read_only_source = read_only;
        self
    }

    fn open_raw(&self, read_only: bool) -> Result<Arc<dyn StoreBackend>, String> {
        self.open_raw_path(&self.path, read_only)
    }

    fn open_raw_path(&self, path: &Path, read_only: bool) -> Result<Arc<dyn StoreBackend>, String> {
        if let Some(ref f) = self.open_fn {
            return f(path, read_only);
        }
        if read_only {
            return crate::rpc_stdio::open_read_only_sqlite_rpc(
                path,
                self.sqlite_bin.as_deref(),
                self.config_path.as_deref(),
            );
        }
        let bin = resolve_sqlite_bin(self.sqlite_bin.as_deref(), self.config_path.as_deref())?;
        crate::rpc_stdio::open_read_write_sqlite_rpc(&bin, path)
    }

    fn set_sqlite_family_mode(&self, mode: u32, include_shm: bool) -> Result<(), String> {
        if self.path.is_file() {
            set_file_mode(&self.path, mode)?;
        }
        if let Some(base) = self.path.file_name().and_then(|n| n.to_str()) {
            let dir = self.store_dir();
            let suffixes: &[&str] = if include_shm {
                &["-wal", "-shm"]
            } else {
                &["-wal"]
            };
            for suffix in suffixes {
                let side = dir.join(format!("{base}{suffix}"));
                if side.is_file() {
                    set_file_mode(&side, mode)?;
                }
            }
        }
        Ok(())
    }

    fn apply_file_mode_for_fence(&self, meta: &mut SidecarMirrorMeta) -> Result<(), String> {
        if !self.path.is_file() {
            return Ok(());
        }
        let locked = meta.fence.is_read_only_fenced() || meta.fence.is_replica_read_only();
        if locked {
            if meta.original_mode.is_none() {
                meta.original_mode = Some(read_file_mode(&self.path));
            }
            self.set_sqlite_family_mode(0o400, false)
        } else {
            // SQLite creates `-wal`/`-shm` inheriting `0400` when read while fenced, so restore
            // `0600` across the whole SQLite file family before reopening read-write.
            let mode = meta.original_mode.unwrap_or(0o600) | 0o600;
            self.set_sqlite_family_mode(mode & 0o600, true)
        }
    }

    fn store_dir(&self) -> &Path {
        self.path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    }
}

impl MirrorEndpoint for SqliteMirrorEndpoint {
    fn kind(&self) -> EndpointKind {
        EndpointKind::Sqlite
    }

    fn redacted_uri(&self) -> &str {
        &self.uri
    }

    fn endpoint_identity(&self) -> String {
        format!("sqlite|{}", canonicalize_path_best_effort(&self.path).display())
    }

    fn is_non_empty(&self) -> Result<bool, String> {
        if !self.path.exists() {
            return Ok(false);
        }
        let inner = self.open_raw(true)?;
        match inner.export(StoreExportRequest::Manifest {
            include_blobs: true,
        })? {
            StoreExportResult::Manifest(m) => Ok(m.active_nodes > 0
                || m.deleted_nodes > 0
                || m.node_tag_entries > 0
                || m.edges > 0
                || m.events > 0
                || m.sync_meta.head_seq > 0
                || m.blobs.unwrap_or(0) > 0),
            other => Err(format!("unexpected Manifest response: {other:?}")),
        }
    }

    fn backend(&self) -> Result<Arc<dyn StoreBackend>, String> {
        let meta = read_sidecar_meta(&self.sidecar_path)?;
        let ro = self.read_only_source
            || meta.fence.is_read_only_fenced()
            || meta.fence.is_replica_read_only();
        self.open_raw(ro)
    }

    fn sync_meta(&self) -> Result<StoreSyncMeta, String> {
        if !self.path.exists() {
            return Ok(StoreSyncMeta::default());
        }
        let inner = self.open_raw(true)?;
        read_backend_sync_meta(inner.as_ref())
    }

    fn compute_parity(&self, opts: &ParityComputeOptions) -> Result<ComputedParity, String> {
        let inner = self.open_raw(true)?;
        compute_store_parity(inner.as_ref(), opts)
    }

    fn read_watermark(&self) -> Result<Option<MirrorWatermark>, String> {
        Ok(read_sidecar_meta(&self.sidecar_path)?.watermark)
    }

    fn read_fence_state(&self) -> Result<MirrorFenceState, String> {
        Ok(read_sidecar_meta(&self.sidecar_path)?.fence)
    }

    fn set_replica_mode(&self, read_only: bool) -> Result<(), String> {
        let mut meta = read_sidecar_meta(&self.sidecar_path)?;
        meta.fence.replica_mode = read_only.then(|| REPLICA_MODE_READ_ONLY.to_string());
        self.apply_file_mode_for_fence(&mut meta)?;
        write_sidecar_meta(&self.sidecar_path, &meta)
    }

    fn engage_read_only_fence(
        &self,
        token: &CoordinatorFenceToken,
        migrated_to: Option<&str>,
    ) -> Result<u64, String> {
        let mut meta = read_sidecar_meta(&self.sidecar_path)?;
        let holder = token.encoded();
        if meta.fence.is_read_only_fenced() {
            if let Some(ref existing) = meta.fence.fence_holder {
                if existing != &holder {
                    return Err(format!(
                        "503 {E_STORE_READ_ONLY_FENCED}: sqlite store already fenced by coordinator '{existing}'"
                    ));
                }
            }
        }
        meta.fence.fence_state = Some(FENCE_STATE_READ_ONLY_FENCED.to_string());
        meta.fence.fence_holder = Some(holder);
        if let Some(url) = migrated_to {
            meta.fence.migrated_to = Some(redact_endpoint_uri(url));
        }
        self.apply_file_mode_for_fence(&mut meta)?;
        write_sidecar_meta(&self.sidecar_path, &meta)?;
        Ok(self.sync_meta()?.head_seq)
    }

    fn clear_read_only_fence(&self, token: &CoordinatorFenceToken) -> Result<(), String> {
        let mut meta = read_sidecar_meta(&self.sidecar_path)?;
        if meta.fence.is_read_only_fenced() {
            if let Some(ref existing) = meta.fence.fence_holder {
                if existing != &token.encoded() {
                    return Err(format!(
                        "503 {E_STORE_READ_ONLY_FENCED}: only active coordinator '{existing}' may lift fence"
                    ));
                }
            }
        }
        meta.fence.fence_state = None;
        meta.fence.fence_holder = None;
        meta.fence.migrated_to = None;
        self.apply_file_mode_for_fence(&mut meta)?;
        write_sidecar_meta(&self.sidecar_path, &meta)
    }

    fn commit_coordinator(
        &self,
        token: &CoordinatorFenceToken,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        let mut meta = read_sidecar_meta(&self.sidecar_path).map_err(CommitError::Backend)?;
        meta.fence.check_write_allowed(Some(token))?;
        let was_fenced = meta.fence.is_read_only_fenced();
        if was_fenced && self.path.is_file() {
            self.set_sqlite_family_mode(0o600, true)
                .map_err(CommitError::Backend)?;
        }
        let res = (|| {
            let inner = self.open_raw(false).map_err(CommitError::Backend)?;
            inner.commit_with_meta(caller, preconditions, ops, &CommitMeta::default())
        })();
        if was_fenced {
            let _ = self.apply_file_mode_for_fence(&mut meta);
        }
        res
    }

    fn mirror_from(
        &self,
        source: &dyn MirrorEndpoint,
        opts: &MirrorOptions,
    ) -> Result<MirrorReport, String> {
        ensure_distinct_endpoints(source, self).map_err(|e| e.to_string())?;
        let src_be = source.backend()?;
        let manifest = match src_be.export(StoreExportRequest::Manifest {
            include_blobs: opts.include_blobs,
        })? {
            StoreExportResult::Manifest(m) => m,
            other => return Err(format!("unexpected Manifest response: {other:?}")),
        };
        let mut sidecar = read_sidecar_meta(&self.sidecar_path)?;
        if opts.strict_target_fence && !opts.reset_target {
            if let Some(ref wm) = sidecar.watermark {
                if (!wm.source_store_uid.is_empty()
                    && !manifest.sync_meta.store_uid.is_empty()
                    && wm.source_store_uid != manifest.sync_meta.store_uid)
                    || wm.redact_secrets != opts.redact_secrets
                    || wm.include_blobs != opts.include_blobs
                {
                    return Err(format!(
                        "{E_MIRROR_TARGET_CONFLICT}: sqlite target watermark conflicts with requested source/mode (pass --reset-target)"
                    ));
                }
            } else if self.path.is_file() {
                let cur = self.sync_meta()?;
                if cur.head_seq > 0
                    && !manifest.sync_meta.store_uid.is_empty()
                    && cur.store_uid != manifest.sync_meta.store_uid
                {
                    return Err(format!(
                        "{E_MIRROR_TARGET_CONFLICT}: sqlite target is non-empty with store_uid '{}' (expected '{}')",
                        cur.store_uid, manifest.sync_meta.store_uid
                    ));
                }
            }
        }
        if opts.dry_run {
            let cur = self.sync_meta()?;
            return Ok(MirrorReport {
                scope: DEFAULT_SCOPE.to_string(),
                target: self.uri.clone(),
                source_kind: manifest.source_kind,
                dry_run: true,
                redact_secrets: opts.redact_secrets,
                include_blobs: opts.include_blobs,
                source_nodes: manifest.active_nodes,
                source_deleted_nodes: manifest.deleted_nodes,
                source_node_tag_entries: manifest.node_tag_entries,
                source_edges: manifest.edges,
                source_events: manifest.events,
                source_events_seq: manifest.sync_meta.head_seq,
                events_seq: cur.head_seq,
                source_events_floor_seq: manifest.sync_meta.events_floor_seq,
                events_floor_seq: cur.events_floor_seq,
                source_after_cursor: manifest.after_cursor,
                source_blobs: manifest.blobs.unwrap_or(0),
                parity_ok: cur.head_seq == manifest.sync_meta.head_seq,
                ..Default::default()
            });
        }

        let bin = resolve_sqlite_bin(self.sqlite_bin.as_deref(), self.config_path.as_deref())?;
        let store_dir = self.store_dir().to_path_buf();
        fs::create_dir_all(&store_dir)
            .map_err(|e| format!("create dir '{}': {e}", store_dir.display()))?;
        let tag = generate_run_id();
        let stage_dir = store_dir.join(format!(".mirror-stage-{tag}"));
        let archive_dir = store_dir.join(format!(".mirror-prev-{tag}"));
        create_dir_0700(&stage_dir)?;
        let stage_db = stage_dir.join("store.db");
        let batch_size = opts.batch_size.clamp(1, MAX_MIRROR_BATCH_SIZE);

        let inline_blobs = opts.include_blobs && !source.has_custom_blob_reader();
        let res = (|| -> Result<(SqliteImportSummary, u64), String> {
            let mut cmd = Command::new(&bin);
            scrub_cmd_env(&mut cmd, None);
            cmd.args(["import-ndjson", "--dest"]).arg(&stage_db);
            if inline_blobs {
                cmd.arg("--include-blobs");
            }
            cmd.arg("--json")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("spawn '{}' import-ndjson: {e}", bin.display()))?;
            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| "missing import-ndjson stdin pipe".to_string())?;
            let write_res = if opts.redact_secrets {
                let mut writer = RedactingNdjsonWriter::new(&mut stdin);
                write_store_export_ndjson(src_be.as_ref(), batch_size, inline_blobs, &mut writer)
                    .and_then(|m| {
                        writer
                            .flush()
                            .map(|()| m)
                            .map_err(|e| format!("flush redacted NDJSON: {e}"))
                    })
            } else {
                write_store_export_ndjson(src_be.as_ref(), batch_size, inline_blobs, &mut stdin)
            };
            drop(stdin);
            let out = child
                .wait_with_output()
                .map_err(|e| format!("wait import-ndjson: {e}"))?;
            let _ = write_res?;
            if !out.status.success() {
                return Err(format!(
                    "sqlite import-ndjson failed ({}): {}",
                    out.status,
                    truncate_redacted(&out.stderr)
                ));
            }
            let summary: SqliteImportSummary = serde_json::from_slice(&out.stdout)
                .map_err(|e| format!("parse import-ndjson JSON: {e}"))?;
            if !summary.parity_ok
                || summary.head_seq != summary.source_head_seq
                || summary.events_floor_seq != summary.source_events_floor_seq
                || summary.after_cursor != summary.source_after_cursor
                || summary.imported_blobs != summary.source_blobs
            {
                return Err(format!(
                    "sqlite import-ndjson parity mismatch: head={}/{} blobs={}/{}",
                    summary.head_seq,
                    summary.source_head_seq,
                    summary.imported_blobs,
                    summary.source_blobs
                ));
            }
            let mut extra_blob_bytes = 0u64;
            let mut summary = summary;
            if opts.include_blobs && !inline_blobs {
                let stage_be = self.open_raw_path(&stage_db, false)?;
                let mut after_path: Option<String> = None;
                let mut copied = 0u64;
                loop {
                    match src_be.export(StoreExportRequest::Blobs {
                        after_path,
                        limit: Some(batch_size),
                    })? {
                        StoreExportResult::Blobs { rows, next_cursor } => {
                            for meta in rows {
                                let data = source
                                    .read_blob(&meta.path, &meta.sha256)?
                                    .ok_or_else(|| {
                                        format!("source blob '{}' vanished during mirror", meta.path)
                                    })?;
                                let actual = sha256_hex_bytes(&data);
                                if !actual.eq_ignore_ascii_case(&meta.sha256)
                                    || data.len() as u64 != meta.size_bytes
                                {
                                    return Err(format!(
                                        "source blob '{}' integrity mismatch (expected {} / {}B, got {actual} / {}B)",
                                        meta.path,
                                        meta.sha256,
                                        meta.size_bytes,
                                        data.len()
                                    ));
                                }
                                extra_blob_bytes =
                                    extra_blob_bytes.saturating_add(data.len() as u64);
                                stage_be.file_action(
                                    &meta.path,
                                    StoreFileAction::Write {
                                        data,
                                        overwrite: true,
                                    },
                                )?;
                                copied += 1;
                            }
                            match next_cursor {
                                Some(c) => after_path = Some(c),
                                None => break,
                            }
                        }
                        other => {
                            return Err(format!(
                                "unexpected store/export Blobs response: {other:?}"
                            ));
                        }
                    }
                }
                summary.source_blobs = copied;
                summary.imported_blobs = copied;
            }
            let db_bytes = fs::metadata(&stage_db)
                .map_err(|e| format!("stat staged sqlite: {e}"))?
                .len()
                .saturating_add(extra_blob_bytes);
            let _ = swap_staged_sqlite_into_place(
                &self.path,
                &stage_dir,
                &stage_db,
                &archive_dir,
                0o600,
            )?;
            Ok((summary, db_bytes))
        })();
        let _ = fs::remove_dir_all(&stage_dir);
        if res.is_ok() {
            let _ = fs::remove_dir_all(&archive_dir);
        }
        let (summary, db_bytes) = res?;

        let prev_seq = sidecar.watermark.as_ref().map_or(0, |w| w.mirror_events_seq);
        let prev_bytes = sidecar.watermark.as_ref().map_or(0, |w| w.bytes_synced);
        let total_bytes = prev_bytes.max(db_bytes);
        if opts.set_replica_mode {
            sidecar.fence.replica_mode = Some(REPLICA_MODE_READ_ONLY.to_string());
        }
        sidecar.watermark = Some(MirrorWatermark {
            schema_version: 2,
            mirror_events_seq: summary.head_seq,
            mirror_nodes_updated_at: manifest.max_node_updated_at.unwrap_or(0),
            redact_secrets: opts.redact_secrets,
            include_blobs: opts.include_blobs,
            source_store_uid: manifest.sync_meta.store_uid.clone(),
            updated_at_ms: epoch_now_ms(),
            bytes_synced: total_bytes,
            nul_sanitized_total: 0,
            snapshot_complete: true,
            anchor_seq: manifest.sync_meta.head_seq,
            checkpoint_stage: None,
            checkpoint_cursor: None,
        });
        self.apply_file_mode_for_fence(&mut sidecar)?;
        write_sidecar_meta(&self.sidecar_path, &sidecar)?;

        Ok(MirrorReport {
            scope: DEFAULT_SCOPE.to_string(),
            target: self.uri.clone(),
            source_kind: manifest.source_kind,
            redact_secrets: opts.redact_secrets,
            include_blobs: opts.include_blobs,
            incremental: prev_seq > 0,
            prev_mirror_events_seq: prev_seq,
            source_nodes: manifest.active_nodes,
            mirrored_nodes: manifest.active_nodes,
            source_deleted_nodes: manifest.deleted_nodes,
            mirrored_deleted_nodes: manifest.deleted_nodes,
            source_node_tag_entries: manifest.node_tag_entries,
            mirrored_node_tag_entries: manifest.node_tag_entries,
            source_edges: manifest.edges,
            edges: manifest.edges,
            source_events: manifest.events,
            mirrored_events: manifest.events,
            source_events_seq: summary.source_head_seq,
            events_seq: summary.head_seq,
            source_events_floor_seq: summary.source_events_floor_seq,
            events_floor_seq: summary.events_floor_seq,
            source_after_cursor: summary.source_after_cursor,
            after_cursor: summary.after_cursor,
            source_blobs: summary.source_blobs,
            mirrored_blobs: summary.imported_blobs,
            bytes_synced: total_bytes,
            parity_ok: summary.parity_ok,
            ..Default::default()
        })
    }

    fn capture_snapshot(&self, backup_dir: &Path) -> Result<SnapshotArtifact, String> {
        create_dir_0700(backup_dir)?;
        let dst = backup_dir.join(CUTOVER_STORE_BACKUP_FILENAME);
        let reported_sha = if let Some(ref f) = self.backup_fn {
            f(&self.path, &dst)?
        } else {
            let bin = resolve_sqlite_bin(self.sqlite_bin.as_deref(), self.config_path.as_deref())?;
            let mut cmd = Command::new(&bin);
            scrub_cmd_env(&mut cmd, None);
            cmd.args(["backup", "--source"])
                .arg(&self.path)
                .arg("--dest")
                .arg(&dst)
                .arg("--json")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let out = cmd
                .output()
                .map_err(|e| format!("spawn '{}' backup: {e}", bin.display()))?;
            if !out.status.success() {
                return Err(format!(
                    "sqlite backup failed ({}): {}",
                    out.status,
                    truncate_redacted(&out.stderr)
                ));
            }
            let summary: SqliteBackupSummary = serde_json::from_slice(&out.stdout)
                .map_err(|e| format!("parse sqlite backup JSON: {e}"))?;
            summary.sha256
        };
        set_file_mode(&dst, 0o600)?;
        let actual_sha = sha256_file(&dst)?;
        if actual_sha != reported_sha {
            return Err(format!(
                "{E_SNAPSHOT_INTEGRITY}: store.db.bak sha256 mismatch (reported {reported_sha}, got {actual_sha})"
            ));
        }
        let size_bytes = fs::metadata(&dst)
            .map_err(|e| format!("stat '{}': {e}", dst.display()))?
            .len();
        let src_blobs = self.store_dir().join("blobs");
        let (blobs_dir, blob_count, blob_bytes) = if src_blobs.is_dir() {
            let dst_blobs = backup_dir.join(CUTOVER_BLOBS_BACKUP_DIRNAME);
            let (cnt, bytes) = copy_blobs_tree(&src_blobs, &dst_blobs)?;
            (Some(dst_blobs.to_string_lossy().into_owned()), cnt, bytes)
        } else {
            (None, 0, 0)
        };
        let fence_seq = self.sync_meta()?.head_seq;
        Ok(SnapshotArtifact {
            kind: SnapshotKind::SqliteFile,
            path: dst.to_string_lossy().into_owned(),
            sha256: actual_sha,
            size_bytes,
            blobs_dir,
            blob_count,
            blob_bytes,
            fence_seq,
        })
    }

    fn restore_snapshot(
        &self,
        backup_dir: &Path,
        artifact: &SnapshotArtifact,
    ) -> Result<u64, String> {
        if artifact.kind != SnapshotKind::SqliteFile {
            return Err(format!(
                "sqlite endpoint cannot restore snapshot kind {:?}",
                artifact.kind
            ));
        }
        let bak = Path::new(&artifact.path);
        let actual_sha = sha256_file(bak)?;
        if actual_sha != artifact.sha256 {
            return Err(format!(
                "{E_SNAPSHOT_INTEGRITY}: store.db.bak sha256 mismatch (expected {}, got {actual_sha})",
                artifact.sha256
            ));
        }
        let store_dir = self.store_dir().to_path_buf();
        fs::create_dir_all(&store_dir)
            .map_err(|e| format!("create dir '{}': {e}", store_dir.display()))?;
        let tag = generate_run_id();
        let stage_dir = store_dir.join(format!(".snapshot-stage-{tag}"));
        let archive_dir = backup_dir.join(format!("prev-before-snapshot-{tag}"));
        create_dir_0700(&stage_dir)?;
        let stage_db = stage_dir.join("store.db");
        let res = (|| -> Result<(), String> {
            fs::copy(bak, &stage_db)
                .map_err(|e| format!("copy '{}' -> stage: {e}", bak.display()))?;
            set_file_mode(&stage_db, 0o600)?;
            if let Some(ref bdir) = artifact.blobs_dir {
                let bp = Path::new(bdir);
                if !bp.is_dir() {
                    return Err(format!(
                        "{E_SNAPSHOT_INTEGRITY}: recorded blobs backup directory '{}' is missing",
                        bp.display()
                    ));
                }
                let (cnt, bytes) = copy_blobs_tree(bp, &stage_dir.join("blobs"))?;
                if cnt != artifact.blob_count || bytes != artifact.blob_bytes {
                    return Err(format!(
                        "{E_SNAPSHOT_INTEGRITY}: blobs.bak mismatch (expected {} files / {}B, got {cnt} files / {bytes}B)",
                        artifact.blob_count, artifact.blob_bytes
                    ));
                }
            }
            let _ = swap_staged_sqlite_into_place(
                &self.path,
                &stage_dir,
                &stage_db,
                &archive_dir,
                0o600,
            )?;
            Ok(())
        })();
        let _ = fs::remove_dir_all(&stage_dir);
        res?;
        let mut meta = read_sidecar_meta(&self.sidecar_path)?;
        meta.fence = MirrorFenceState::default();
        self.apply_file_mode_for_fence(&mut meta)?;
        write_sidecar_meta(&self.sidecar_path, &meta)?;
        Ok(self.sync_meta()?.head_seq)
    }
}

/// Configuration for [`run_mirror_once`] and [`run_mirror_follow`].
#[derive(Debug, Clone)]
pub struct StreamMirrorConfig {
    pub run_dir: PathBuf,
    pub mirror_id: Option<String>,
    pub include_blobs: bool,
    pub redact_secrets: bool,
    pub batch_size: usize,
    pub poll_ms: u64,
    pub dry_run: bool,
    pub reset_target: bool,
    pub emit_progress: bool,
}

impl StreamMirrorConfig {
    pub fn new(run_dir: PathBuf) -> Self {
        Self {
            run_dir,
            mirror_id: None,
            include_blobs: true,
            redact_secrets: false,
            batch_size: DEFAULT_MIRROR_BATCH_SIZE,
            poll_ms: DEFAULT_MIRROR_POLL_MS,
            dry_run: false,
            reset_target: false,
            emit_progress: false,
        }
    }

    pub fn validate(&self) -> Result<(), MigrateError> {
        if !(1..=MAX_MIRROR_BATCH_SIZE).contains(&self.batch_size) {
            return Err(MigrateError::usage(format!(
                "--batch-size must be in 1..={MAX_MIRROR_BATCH_SIZE} (got {})",
                self.batch_size
            )));
        }
        if !(MIN_MIRROR_POLL_MS..=MAX_MIRROR_POLL_MS).contains(&self.poll_ms) {
            return Err(MigrateError::usage(format!(
                "--poll-ms must be in {MIN_MIRROR_POLL_MS}..={MAX_MIRROR_POLL_MS} (got {})",
                self.poll_ms
            )));
        }
        if let Some(ref id) = self.mirror_id {
            let _ = validate_mirror_id(id)?;
        }
        Ok(())
    }

    fn resolved_mirror_id(
        &self,
        source: &dyn MirrorEndpoint,
        target: &dyn MirrorEndpoint,
    ) -> Result<String, MigrateError> {
        match self.mirror_id.as_deref() {
            Some(id) => validate_mirror_id(id),
            None => Ok(derive_mirror_id(
                source.redacted_uri(),
                target.redacted_uri(),
                target.scope(),
            )),
        }
    }
}

fn counts_from_report(rep: &MirrorReport) -> ParityCounts {
    ParityCounts {
        active_nodes: rep.mirrored_nodes,
        deleted_nodes: rep.mirrored_deleted_nodes,
        node_tag_entries: rep.mirrored_node_tag_entries,
        edges: rep.edges,
        tables: rep.tables.len() as u64,
        table_rows: rep.tables.iter().map(|t| t.mirrored_rows).sum(),
        blobs: rep.mirrored_blobs,
        policy_nodes: 0,
        ac_protocol_nodes: 0,
    }
}

fn build_status_shell(
    mirror_id: String,
    phase: MirrorPhase,
    source: &dyn MirrorEndpoint,
    src_meta: &StoreSyncMeta,
    target: &dyn MirrorEndpoint,
    tgt_meta: &StoreSyncMeta,
    cfg: &StreamMirrorConfig,
) -> MirrorStatus {
    let mut s = MirrorStatus {
        schema_version: MIRROR_STATUS_SCHEMA_VERSION,
        mirror_id,
        phase,
        source: MirrorSourceInfo {
            kind: source.kind(),
            uri: source.redacted_uri().to_string(),
            store_uid: src_meta.store_uid.clone(),
            head_seq: src_meta.head_seq,
            events_floor_seq: src_meta.events_floor_seq,
        },
        target: MirrorTargetInfo {
            kind: target.kind(),
            uri: target.redacted_uri().to_string(),
            schema: target.pg_schema().map(str::to_string),
            scope: target.scope().to_string(),
            head_seq: tgt_meta.head_seq,
            events_floor_seq: tgt_meta.events_floor_seq,
        },
        snapshot_progress_pct: 0.0,
        lag_events: src_meta.head_seq.saturating_sub(tgt_meta.head_seq),
        lag_ms: 0,
        bytes_synced: 0,
        include_blobs: cfg.include_blobs,
        redact_secrets: cfg.redact_secrets,
        cutover_eligible: false,
        counts: ParityCounts::default(),
        nul_sanitized: NulSanitizationCounts::default(),
        parity: None,
        updated_at_ms: epoch_now_ms(),
        last_error: None,
    };
    s.refresh_eligibility();
    s
}

fn run_mirror_pass(
    source: &dyn MirrorEndpoint,
    target: &dyn MirrorEndpoint,
    cfg: &StreamMirrorConfig,
    mirror_id: &str,
    reset_target: bool,
    initial_phase: MirrorPhase,
) -> Result<MirrorStatus, MigrateError> {
    let src_before = source.sync_meta().map_err(MigrateError::preflight)?;
    let tgt_before = target.sync_meta().map_err(MigrateError::preflight)?;
    if !cfg.dry_run {
        let mut init = build_status_shell(
            mirror_id.to_string(),
            initial_phase,
            source,
            &src_before,
            target,
            &tgt_before,
            cfg,
        );
        if let Ok(Some(prev)) = read_mirror_status(&cfg.run_dir, Some(mirror_id)) {
            init.bytes_synced = prev.bytes_synced;
            init.counts = prev.counts;
            init.parity = prev.parity;
            init.snapshot_progress_pct = if initial_phase == MirrorPhase::Tailing {
                100.0
            } else {
                prev.snapshot_progress_pct
            };
        }
        write_mirror_status(&cfg.run_dir, &init).map_err(MigrateError::preflight)?;
    }

    let opts = MirrorOptions {
        dry_run: cfg.dry_run,
        redact_secrets: cfg.redact_secrets,
        include_blobs: cfg.include_blobs,
        batch_size: cfg.batch_size,
        extra_tables: Vec::new(),
        emit_progress: cfg.emit_progress,
        strict_target_fence: true,
        reset_target,
        set_replica_mode: true,
        preserve_store_uid: true,
    };
    let report = match target.mirror_from(source, &opts) {
        Ok(r) => r,
        Err(err) => {
            let me = MigrateError::preflight(err);
            if !cfg.dry_run {
                let mut failed = build_status_shell(
                    mirror_id.to_string(),
                    MirrorPhase::Failed,
                    source,
                    &src_before,
                    target,
                    &tgt_before,
                    cfg,
                );
                failed.last_error = Some(me.to_string());
                let _ = write_mirror_status(&cfg.run_dir, &failed);
            }
            return Err(me);
        }
    };

    let src_after = source.sync_meta().map_err(MigrateError::preflight)?;
    let tgt_after = target.sync_meta().map_err(MigrateError::preflight)?;
    let now_ms = epoch_now_ms();
    let lag_events = src_after.head_seq.saturating_sub(tgt_after.head_seq);
    let src_be = source.backend().map_err(MigrateError::preflight)?;
    let lag_ms = compute_lag_ms(src_be.as_ref(), tgt_after.head_seq, src_after.head_seq, now_ms)
        .map_err(MigrateError::preflight)?;

    let mut status = build_status_shell(
        mirror_id.to_string(),
        MirrorPhase::Tailing,
        source,
        &src_after,
        target,
        &tgt_after,
        cfg,
    );
    status.snapshot_progress_pct = if cfg.dry_run { 0.0 } else { 100.0 };
    status.lag_events = lag_events;
    status.lag_ms = lag_ms;
    status.bytes_synced = report.bytes_synced;
    status.counts = counts_from_report(&report);
    status.nul_sanitized = report.nul_sanitized;

    if !cfg.dry_run && lag_events == 0 && report.parity_ok {
        let sanitize_nul =
            report.nul_sanitized.total > 0 || watermark_has_nul_sanitized(target)?;
        let parity_opts = ParityComputeOptions {
            batch_size: cfg.batch_size,
            include_blobs: cfg.include_blobs,
            sanitize_nul,
        };
        let src_p = source
            .compute_parity(&parity_opts)
            .map_err(MigrateError::preflight)?;
        let tgt_p = target
            .compute_parity(&parity_opts)
            .map_err(MigrateError::preflight)?;
        let verified_ms = epoch_now_ms();
        let parity = src_p
            .digest
            .compare(&tgt_p.digest, src_after.head_seq, verified_ms);
        status.counts = tgt_p.digest.counts;
        status.parity = Some(parity);
        let src_recheck = source.sync_meta().map_err(MigrateError::preflight)?;
        status.source.head_seq = src_recheck.head_seq;
        status.source.events_floor_seq = src_recheck.events_floor_seq;
        status.lag_events = src_recheck.head_seq.saturating_sub(tgt_after.head_seq);
        if status.lag_events == 0 {
            status.lag_ms = 0;
            status.phase = MirrorPhase::CaughtUp;
        } else {
            status.lag_ms = compute_lag_ms(
                src_be.as_ref(),
                tgt_after.head_seq,
                src_recheck.head_seq,
                verified_ms,
            )
            .map_err(MigrateError::preflight)?;
            status.phase = MirrorPhase::Tailing;
        }
    }
    status.updated_at_ms = epoch_now_ms();
    status.refresh_eligibility();
    if !cfg.dry_run {
        write_mirror_status(&cfg.run_dir, &status).map_err(MigrateError::preflight)?;
    }
    Ok(status)
}

/// Executes a single bounded snapshot/delta mirror pass (`imp state mirror --once`), writing
/// out-of-band `run/mirror_state.json` without ever bumping `source.head_seq`.
pub fn run_mirror_once(
    source: &dyn MirrorEndpoint,
    target: &dyn MirrorEndpoint,
    cfg: &StreamMirrorConfig,
) -> Result<MirrorStatus, MigrateError> {
    cfg.validate()?;
    ensure_distinct_endpoints(source, target)?;
    let mirror_id = cfg.resolved_mirror_id(source, target)?;
    let has_complete_wm = target
        .read_watermark()
        .map_err(MigrateError::preflight)?
        .is_some_and(|w| w.snapshot_complete);
    let initial_phase = if has_complete_wm && !cfg.reset_target {
        MirrorPhase::Tailing
    } else {
        MirrorPhase::Snapshotting
    };
    run_mirror_pass(
        source,
        target,
        cfg,
        &mirror_id,
        cfg.reset_target,
        initial_phase,
    )
}

/// Executes Phase 1 snapshot followed by Phase 2 continuous `seq` delta tailing (`--follow`)
/// until `cancel` fires or `request_mirror_stop` writes the stop sentinel.
pub fn run_mirror_follow(
    source: &dyn MirrorEndpoint,
    target: &dyn MirrorEndpoint,
    cfg: &StreamMirrorConfig,
    cancel: &CancellationToken,
    on_progress: Option<&dyn Fn(&MirrorStatus)>,
) -> Result<MirrorStatus, MigrateError> {
    cfg.validate()?;
    ensure_distinct_endpoints(source, target)?;
    let mirror_id = cfg.resolved_mirror_id(source, target)?;
    if !cfg.dry_run {
        clear_mirror_stop(&cfg.run_dir, &mirror_id);
    }
    let mut sub = source
        .backend()
        .map_err(MigrateError::preflight)?
        .subscribe_all();
    let mut status = run_mirror_once(source, target, cfg)?;
    if let Some(cb) = on_progress {
        cb(&status);
    }
    if cfg.dry_run {
        return Ok(status);
    }

    let poll = Duration::from_millis(cfg.poll_ms);
    let tick = poll.min(Duration::from_millis(25));
    loop {
        if cancel.is_cancelled() || is_mirror_stop_requested(&cfg.run_dir, &mirror_id) {
            clear_mirror_stop(&cfg.run_dir, &mirror_id);
            status.phase = MirrorPhase::Stopped;
            status.updated_at_ms = epoch_now_ms();
            status.refresh_eligibility();
            write_mirror_status(&cfg.run_dir, &status).map_err(MigrateError::preflight)?;
            if let Some(cb) = on_progress {
                cb(&status);
            }
            return Ok(status);
        }

        let deadline = Instant::now() + poll;
        if status.lag_events == 0 {
            while Instant::now() < deadline {
                if cancel.is_cancelled() || is_mirror_stop_requested(&cfg.run_dir, &mirror_id) {
                    break;
                }
                if sub.try_recv().is_some() {
                    while sub.try_recv().is_some() {}
                    break;
                }
                std::thread::sleep(tick);
            }
        }
        if cancel.is_cancelled() || is_mirror_stop_requested(&cfg.run_dir, &mirror_id) {
            continue;
        }

        let src_meta = source.sync_meta().map_err(MigrateError::preflight)?;
        let already_caught_up = status.phase == MirrorPhase::CaughtUp
            && src_meta.head_seq == status.target.head_seq
            && status
                .parity
                .as_ref()
                .is_some_and(|p| p.verified_at_seq == src_meta.head_seq);
        if !already_caught_up {
            status = run_mirror_pass(
                source,
                target,
                cfg,
                &mirror_id,
                false,
                MirrorPhase::Tailing,
            )?;
            if let Some(cb) = on_progress {
                cb(&status);
            }
        }
    }
}

/// Strictly read-only `imp state mirror --status --verify-digest`: recomputes `lag_events`,
/// `lag_ms`, and the 7-section `imp-state-parity-v1` digest and persists the updated status
/// out-of-band without mutating either Store.
pub fn verify_mirror_status(
    source: &dyn MirrorEndpoint,
    target: &dyn MirrorEndpoint,
    run_dir: &Path,
    mirror_id: Option<&str>,
    batch_size: usize,
) -> Result<MirrorStatus, MigrateError> {
    let mut status = read_mirror_status(run_dir, mirror_id)
        .map_err(MigrateError::preflight)?
        .ok_or_else(|| MigrateError::preflight("no mirror state found to verify"))?;
    let src_meta = source.sync_meta().map_err(MigrateError::preflight)?;
    let tgt_meta = target.sync_meta().map_err(MigrateError::preflight)?;
    let sanitize_nul =
        status.nul_sanitized.total > 0 || watermark_has_nul_sanitized(target)?;
    let parity_opts = ParityComputeOptions {
        batch_size: batch_size.clamp(1, MAX_MIRROR_BATCH_SIZE),
        include_blobs: status.include_blobs,
        sanitize_nul,
    };
    let src_p = source
        .compute_parity(&parity_opts)
        .map_err(MigrateError::preflight)?;
    let tgt_p = target
        .compute_parity(&parity_opts)
        .map_err(MigrateError::preflight)?;
    let now_ms = epoch_now_ms();
    let src_be = source.backend().map_err(MigrateError::preflight)?;
    status.source.head_seq = src_meta.head_seq;
    status.source.events_floor_seq = src_meta.events_floor_seq;
    status.target.head_seq = tgt_meta.head_seq;
    status.target.events_floor_seq = tgt_meta.events_floor_seq;
    status.lag_events = src_meta.head_seq.saturating_sub(tgt_meta.head_seq);
    status.lag_ms = compute_lag_ms(src_be.as_ref(), tgt_meta.head_seq, src_meta.head_seq, now_ms)
        .map_err(MigrateError::preflight)?;
    status.counts = tgt_p.digest.counts;
    status.parity = Some(
        src_p
            .digest
            .compare(&tgt_p.digest, src_meta.head_seq, now_ms),
    );
    if status.lag_events == 0 && status.phase == MirrorPhase::Tailing {
        status.phase = MirrorPhase::CaughtUp;
    }
    status.updated_at_ms = now_ms;
    status.refresh_eligibility();
    write_mirror_status(run_dir, &status).map_err(MigrateError::preflight)?;
    Ok(status)
}

/// Explicit secret-migration policy (`specs/cloud.md` §4.4, default `Skip`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum SecretsMode {
    #[default]
    Skip,
    Transfer,
}

/// Non-secret identifier of a credential left on source when `--secrets=skip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSecretRef {
    pub scope: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// Validated regular `0600` file inside `provider-homes/<provider>/` eligible for HPKE transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAuthFile {
    pub provider: String,
    pub rel_path: String,
    pub size_bytes: u64,
}

/// Validates a `provider-homes/<provider>` directory for `--secrets=transfer`
/// (`specs/cloud.md` §4.4): allowlisted provider name, zero symlinks/sockets/FIFOs/traversal,
/// regular `0600` (or `0400`) files only, excluding caches/logs/history, total `<= 256 KiB`.
pub fn validate_provider_home_bundle(
    provider_homes_dir: &Path,
    provider: &str,
) -> Result<Vec<ProviderAuthFile>, MigrateError> {
    let clean = provider.trim();
    if !ALLOWED_PROVIDER_AUTH_NAMES.contains(&clean) {
        return Err(MigrateError::new(
            E_SECRET_TRANSFER_FAILED,
            EXIT_PREFLIGHT,
            format!("unsupported provider auth bundle '{clean}'"),
        ));
    }
    let root = provider_homes_dir.join(clean);
    let root_meta = fs::symlink_metadata(&root).map_err(|e| {
        MigrateError::new(
            E_SECRET_TRANSFER_FAILED,
            EXIT_PREFLIGHT,
            format!("cannot stat provider home '{}': {e}", root.display()),
        )
    })?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Err(MigrateError::new(
            E_SECRET_TRANSFER_FAILED,
            EXIT_PREFLIGHT,
            format!(
                "provider home '{}' must be a real non-symlink directory",
                root.display()
            ),
        ));
    }

    let mut files = Vec::new();
    let mut total_bytes = 0u64;
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(|e| {
            MigrateError::new(
                E_SECRET_TRANSFER_FAILED,
                EXIT_PREFLIGHT,
                format!("cannot read provider home dir '{}': {e}", dir.display()),
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|e| {
                MigrateError::new(
                    E_SECRET_TRANSFER_FAILED,
                    EXIT_PREFLIGHT,
                    format!("cannot read dir entry in '{}': {e}", dir.display()),
                )
            })?;
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| {
                MigrateError::new(
                    E_SECRET_TRANSFER_FAILED,
                    EXIT_PREFLIGHT,
                    format!("cannot stat '{}': {e}", path.display()),
                )
            })?;
            if meta.file_type().is_symlink() {
                return Err(MigrateError::new(
                    E_SECRET_TRANSFER_FAILED,
                    EXIT_PREFLIGHT,
                    format!(
                        "symlink rejected in provider-homes/{clean}: '{}'",
                        path.display()
                    ),
                ));
            }
            if meta.file_type().is_dir() {
                let low = name_str.to_ascii_lowercase();
                if EXCLUDED_PROVIDER_DIR_NAMES.contains(&low.as_str()) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !meta.file_type().is_file() {
                return Err(MigrateError::new(
                    E_SECRET_TRANSFER_FAILED,
                    EXIT_PREFLIGHT,
                    format!(
                        "non-regular file rejected in provider-homes/{clean}: '{}'",
                        path.display()
                    ),
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode() & 0o777;
                if mode != 0o600 && mode != 0o400 {
                    return Err(MigrateError::new(
                        E_SECRET_TRANSFER_FAILED,
                        EXIT_PREFLIGHT,
                        format!(
                            "insecure mode {mode:04o} on provider-homes/{clean} file '{}' (expected 0600)",
                            path.display()
                        ),
                    ));
                }
            }
            total_bytes = total_bytes.saturating_add(meta.len());
            if total_bytes > MAX_PROVIDER_AUTH_BUNDLE_BYTES {
                return Err(MigrateError::new(
                    E_SECRET_TRANSFER_FAILED,
                    EXIT_PREFLIGHT,
                    format!(
                        "provider-homes/{clean} bundle exceeds {MAX_PROVIDER_AUTH_BUNDLE_BYTES} bytes"
                    ),
                ));
            }
            let rel = path
                .strip_prefix(&root)
                .map_err(|e| {
                    MigrateError::new(E_SECRET_TRANSFER_FAILED, EXIT_PREFLIGHT, e.to_string())
                })?
                .to_string_lossy()
                .into_owned();
            files.push(ProviderAuthFile {
                provider: clean.to_string(),
                rel_path: rel,
                size_bytes: meta.len(),
            });
        }
    }
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(files)
}

/// Request handed to [`SecretTransferHook`] (seam for `C3` `ENC_ALG_HPKE_P256_AES256GCM` helper).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretTransferRequest {
    pub target_uri_redacted: String,
    pub secret_keys: Vec<String>,
    pub include_provider_auth: Vec<String>,
    pub provider_homes_dir: Option<PathBuf>,
    pub validated_provider_files: Vec<ProviderAuthFile>,
}

/// Verified outcome returned by [`SecretTransferHook`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretTransferOutcome {
    pub transferred_keys: Vec<String>,
    pub transferred_providers: Vec<String>,
    pub verified: bool,
}

/// Pluggable HPKE-sealed secret-transfer seam wired by `C3` (`--secrets=transfer`).
pub trait SecretTransferHook: Send + Sync {
    fn transfer_and_verify(
        &self,
        req: &SecretTransferRequest,
    ) -> Result<SecretTransferOutcome, String>;
}

/// Cutover topology (`specs/cloud.md` §5.4 Step 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwapKind {
    BackendSwap,
    InstanceSwap,
}

/// One-command rollback mode (`specs/cloud.md` §5.4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum MigrateRollbackMode {
    #[default]
    Auto,
    #[value(name = "source-resume")]
    SourceResume,
    #[value(name = "freeze-reverse")]
    FreezeReverse,
    Snapshot,
}

/// Lifecycle and observer hooks for [`run_state_cutover`] and [`run_state_rollback`].
pub trait MigrateHooks: Send + Sync {
    fn wait_for_drain(
        &self,
        endpoint: &dyn MirrorEndpoint,
        timeout_secs: u64,
        _run_id: &str,
    ) -> Result<(), String> {
        default_wait_for_drain(endpoint, Duration::from_secs(timeout_secs))
    }
    fn restart_services(&self) -> Result<(), String> {
        Ok(())
    }
    fn verify_target_agent_reachable(&self, _target: &dyn MirrorEndpoint) -> Result<(), String> {
        Ok(())
    }
    fn verify_target_heartbeat(&self, _target: &dyn MirrorEndpoint) -> Result<(), String> {
        Ok(())
    }
    fn resume_source_turns(&self, _source: &dyn MirrorEndpoint) {}
    fn secret_transfer(&self) -> Option<&dyn SecretTransferHook> {
        None
    }
    fn on_progress(&self, _state: &MigrationState) {}
    fn on_store_migrated(&self, _event: &StoreMigratedEvent) {}
}

/// Default no-op [`MigrateHooks`] implementation (still polls active turn checkpoints on drain).
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultMigrateHooks;

impl MigrateHooks for DefaultMigrateHooks {}

/// Counts active (non-parked, non-terminal) `turn_checkpoint:*` nodes on `endpoint`.
pub fn count_active_turns(endpoint: &dyn MirrorEndpoint) -> Result<usize, String> {
    let be = endpoint.backend()?;
    let mut after = Some("turn_checkpoint".to_string());
    let mut active = 0usize;
    loop {
        let page = be.active_nodes_page(after.as_deref(), 200)?;
        if page.is_empty() {
            break;
        }
        let mut done = false;
        for node in &page {
            if !node.id.starts_with("turn_checkpoint:") {
                if node.id.as_str() > "turn_checkpoint:" {
                    done = true;
                    break;
                }
                continue;
            }
            let phase = node
                .body
                .get("phase")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if !matches!(
                phase.as_str(),
                "parked" | "completed" | "done" | "failed" | "cancelled" | "aborted" | ""
            ) {
                active += 1;
            }
        }
        if done || page.len() < 200 {
            break;
        }
        after = page.last().map(|n| n.id.clone());
    }
    Ok(active)
}

fn default_wait_for_drain(endpoint: &dyn MirrorEndpoint, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let active = count_active_turns(endpoint)?;
        if active == 0 {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{active} active turn(s) did not park within {}s",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Options for [`run_state_cutover`].
#[derive(Debug, Clone)]
pub struct MigrateCutoverOptions {
    pub run_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub mirror_id: Option<String>,
    pub run_id: Option<String>,
    pub swap_kind: SwapKind,
    pub drain_timeout_secs: u64,
    pub max_preflight_lag_events: u64,
    pub batch_size: usize,
    pub expected_protocol_version: Option<u32>,
    pub config_path: Option<PathBuf>,
    pub config_patch: Option<CutoverConfigPatch>,
    /// Target SQLite `store.db` path written into `config.toml` during a `BackendSwap` to SQLite.
    pub sqlite_target_path: Option<PathBuf>,
    /// Existing source `postgres.env` backed up to `0600` `postgres.env.bak` when present.
    pub source_env_file: Option<PathBuf>,
    /// Target `postgres.env` atomically installed to `install_env_path` during `BackendSwap`.
    pub target_env_file: Option<PathBuf>,
    /// Destination path for `postgres.env` install/restore (defaults to `source_env_file`).
    pub install_env_path: Option<PathBuf>,
    pub secrets_mode: SecretsMode,
    pub secret_keys: Vec<String>,
    pub include_provider_auth: Vec<String>,
    pub provider_homes_dir: Option<PathBuf>,
    pub pending_secrets: Vec<PendingSecretRef>,
    pub pending_provider_logins: Vec<String>,
    pub dry_run: bool,
    pub confirmed: bool,
    pub caller_principal: String,
}

impl MigrateCutoverOptions {
    pub fn new(run_dir: PathBuf, backup_dir: PathBuf) -> Self {
        Self {
            run_dir,
            backup_dir,
            mirror_id: None,
            run_id: None,
            swap_kind: SwapKind::BackendSwap,
            drain_timeout_secs: DEFAULT_DRAIN_TIMEOUT_SECS,
            max_preflight_lag_events: DEFAULT_MAX_PREFLIGHT_LAG_EVENTS,
            batch_size: DEFAULT_MIRROR_BATCH_SIZE,
            expected_protocol_version: None,
            config_path: None,
            config_patch: None,
            sqlite_target_path: None,
            source_env_file: None,
            target_env_file: None,
            install_env_path: None,
            secrets_mode: SecretsMode::Skip,
            secret_keys: Vec::new(),
            include_provider_auth: Vec::new(),
            provider_homes_dir: None,
            pending_secrets: Vec::new(),
            pending_provider_logins: Vec::new(),
            dry_run: false,
            confirmed: false,
            caller_principal: DEFAULT_HUMAN_PRINCIPAL.to_string(),
        }
    }
}

/// Durable, zero-credential `manifest.json` (`0600`) written inside `backup_dir`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateManifest {
    pub schema_version: u32,
    pub run_id: String,
    pub coordinator_holder: String,
    pub lease_fencing_token: u64,
    pub mirror_id: String,
    pub phase: MigrationPhase,
    pub swap_kind: SwapKind,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub source_kind: EndpointKind,
    pub source_uri_redacted: String,
    pub target_kind: EndpointKind,
    pub target_uri_redacted: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_schema: Option<String>,
    pub target_scope: String,
    pub source_store_uid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres_env_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres_env_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_env_path: Option<String>,
    /// `true` only when cutover created a brand-new file at `installed_env_path` (so rollback
    /// never deletes a pre-existing file or a `--to-env-file` that already lived at that path).
    #[serde(default)]
    pub installed_env_created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parity_digest: Option<String>,
    pub secrets_mode: SecretsMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_mode: Option<MigrateRollbackMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_fence_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_parity_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Dry-run preflight report emitted when `imp state migrate --cutover --dry-run` succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigratePlanReport {
    pub ok: bool,
    pub dry_run: bool,
    pub eligible: bool,
    pub mirror_id: String,
    pub swap_kind: SwapKind,
    pub source_uri_redacted: String,
    pub target_uri_redacted: String,
    pub source_head_seq: u64,
    pub target_head_seq: u64,
    pub lag_events: u64,
    pub active_turns: usize,
    pub parity_digest: Option<String>,
    pub secrets_mode: SecretsMode,
    pub pending_secrets: Vec<PendingSecretRef>,
    pub pending_provider_logins: Vec<String>,
    pub default_rollback_mode: MigrateRollbackMode,
}

/// Committed cutover report (`specs/cloud.md` §4.4 & §5.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateCutoverReport {
    pub ok: bool,
    pub run_id: String,
    pub phase: MigrationPhase,
    pub swap_kind: SwapKind,
    pub backup_dir: String,
    pub manifest_path: String,
    pub source_uri_redacted: String,
    pub target_uri_redacted: String,
    pub fence_seq: u64,
    pub promoted_seq: u64,
    pub parity_digest: String,
    pub secrets_mode: SecretsMode,
    pub pending_secrets: Vec<PendingSecretRef>,
    pub pending_provider_logins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_transfer: Option<SecretTransferOutcome>,
    pub snapshot_sha256: String,
}

/// Return value of [`run_state_cutover`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum MigrateCutoverOutcome {
    DryRun(MigratePlanReport),
    Committed(MigrateCutoverReport),
}

/// Options for [`run_state_rollback`].
#[derive(Debug, Clone)]
pub struct MigrateRollbackOptions {
    pub run_dir: PathBuf,
    pub manifest_path: Option<PathBuf>,
    pub mode: MigrateRollbackMode,
    pub drain_timeout_secs: u64,
    pub batch_size: usize,
    pub confirmed: bool,
    pub caller_principal: String,
}

impl MigrateRollbackOptions {
    pub fn new(run_dir: PathBuf) -> Self {
        Self {
            run_dir,
            manifest_path: None,
            mode: MigrateRollbackMode::Auto,
            drain_timeout_secs: DEFAULT_DRAIN_TIMEOUT_SECS,
            batch_size: DEFAULT_MIRROR_BATCH_SIZE,
            confirmed: false,
            caller_principal: DEFAULT_HUMAN_PRINCIPAL.to_string(),
        }
    }
}

/// Structured outcome of [`run_state_rollback`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateRollbackReport {
    pub ok: bool,
    pub run_id: String,
    pub requested_mode: MigrateRollbackMode,
    pub executed_mode: MigrateRollbackMode,
    pub manifest_path: String,
    pub restored_head_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_fence_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parity_digest: Option<String>,
    pub postgres_env_restored: bool,
    pub config_restored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

fn read_node_opt(backend: &dyn StoreBackend, id: &str) -> Result<Option<Node>, String> {
    match backend.read(StoreRead::Node { id: id.to_string() })? {
        StoreReadResult::Node(n) => Ok(n.filter(|node| !node.deleted)),
        other => Err(format!("unexpected Node read result for '{id}': {other:?}")),
    }
}

fn check_lease_not_held(
    backend: &dyn StoreBackend,
    lease_id: &str,
    now_ms: i64,
) -> Result<u64, MigrateError> {
    let Some(node) = read_node_opt(backend, lease_id).map_err(MigrateError::preflight)? else {
        return Ok(0);
    };
    let rec: LeaseGraphNode = serde_json::from_value(node.body.clone())
        .map_err(|e| MigrateError::preflight(format!("corrupt {lease_id} node: {e}")))?;
    if !rec.holder_boot_id.is_empty() && now_ms < rec.expires_at_ms {
        return Err(MigrateError::new(
            E_MIGRATION_IN_PROGRESS,
            EXIT_PREFLIGHT,
            format!(
                "409 {E_MIGRATION_IN_PROGRESS}: {lease_id} is actively held by '{}' boot '{}'",
                rec.holder_principal, rec.holder_boot_id
            ),
        ));
    }
    Ok(node.version)
}

fn acquire_migrate_lease(
    endpoint: &dyn MirrorEndpoint,
    caller_principal: &str,
    holder_boot_id: &str,
) -> Result<LeaseGraphNode, MigrateError> {
    let be = endpoint.backend().map_err(MigrateError::preflight)?;
    let now_ms = be.now_ms();
    let self_update_ver = check_lease_not_held(be.as_ref(), SELF_UPDATE_LEASE_ID, now_ms)?;
    let ttl_ms = clamp_lease_ttl_ms(Some(MIGRATE_LEASE_TTL_MS));
    let expires_at_ms = now_ms.saturating_add(ttl_ms);
    let existing =
        read_node_opt(be.as_ref(), STATE_MIGRATE_LEASE_ID).map_err(MigrateError::preflight)?;
    let (expected, op) = match existing {
        None => {
            let rec = LeaseGraphNode {
                holder_principal: caller_principal.to_string(),
                holder_boot_id: holder_boot_id.to_string(),
                fencing_token: 1,
                acquired_at_ms: now_ms,
                expires_at_ms,
                ttl_ms,
                completed_at_ms: None,
            };
            (
                0,
                CommitOp::PutNode {
                    id: Some(STATE_MIGRATE_LEASE_ID.to_string()),
                    tags: vec![LEASE_NODE_TAG.to_string()],
                    owner: OMITTED_ACTOR.to_string(),
                    body: serde_json::to_value(&rec)
                        .map_err(|e| MigrateError::preflight(e.to_string()))?,
                },
            )
        }
        Some(node) => {
            let prev: LeaseGraphNode = serde_json::from_value(node.body.clone()).map_err(|e| {
                MigrateError::preflight(format!("corrupt {STATE_MIGRATE_LEASE_ID} node: {e}"))
            })?;
            let same = prev.holder_principal == caller_principal
                && prev.holder_boot_id == holder_boot_id;
            if !same && !prev.holder_boot_id.is_empty() && now_ms < prev.expires_at_ms {
                return Err(MigrateError::new(
                    E_MIGRATION_IN_PROGRESS,
                    EXIT_PREFLIGHT,
                    format!(
                        "409 {E_MIGRATION_IN_PROGRESS}: {STATE_MIGRATE_LEASE_ID} held by '{}' boot '{}'",
                        prev.holder_principal, prev.holder_boot_id
                    ),
                ));
            }
            let rec = LeaseGraphNode {
                holder_principal: caller_principal.to_string(),
                holder_boot_id: holder_boot_id.to_string(),
                fencing_token: prev.fencing_token.saturating_add(1),
                acquired_at_ms: now_ms,
                expires_at_ms,
                ttl_ms,
                completed_at_ms: None,
            };
            (
                node.version,
                CommitOp::PatchNode {
                    id: STATE_MIGRATE_LEASE_ID.to_string(),
                    patch: serde_json::to_value(&rec)
                        .map_err(|e| MigrateError::preflight(e.to_string()))?,
                    actor: OMITTED_ACTOR.to_string(),
                },
            )
        }
    };
    let res = be
        .commit_with_meta(
            caller_principal,
            &[
                Precondition::NodeVersion {
                    id: STATE_MIGRATE_LEASE_ID.to_string(),
                    expected,
                },
                Precondition::NodeVersion {
                    id: SELF_UPDATE_LEASE_ID.to_string(),
                    expected: self_update_ver,
                },
            ],
            &[op],
            &CommitMeta::default(),
        )
        .map_err(|e| match e {
            CommitError::PreconditionFailed(msg) => MigrateError::new(
                E_MIGRATION_IN_PROGRESS,
                EXIT_PREFLIGHT,
                format!("409 {E_MIGRATION_IN_PROGRESS}: {STATE_MIGRATE_LEASE_ID} contended ({msg})"),
            ),
            other => MigrateError::preflight(other.to_string()),
        })?;
    let node = res
        .nodes
        .into_iter()
        .find(|n| n.id == STATE_MIGRATE_LEASE_ID)
        .ok_or_else(|| {
            MigrateError::preflight(format!("missing {STATE_MIGRATE_LEASE_ID} in commit result"))
        })?;
    serde_json::from_value(node.body).map_err(|e| MigrateError::preflight(e.to_string()))
}

fn release_migrate_lease(
    endpoint: &dyn MirrorEndpoint,
    caller_principal: &str,
    holder_boot_id: &str,
    fencing_token: u64,
) -> Result<(), String> {
    let be = endpoint.backend()?;
    let Some(node) = read_node_opt(be.as_ref(), STATE_MIGRATE_LEASE_ID)? else {
        return Ok(());
    };
    let prev: LeaseGraphNode = serde_json::from_value(node.body.clone())
        .map_err(|e| format!("corrupt {STATE_MIGRATE_LEASE_ID} node: {e}"))?;
    if prev.holder_boot_id != holder_boot_id || prev.fencing_token != fencing_token {
        return Ok(());
    }
    let patch = json!({
        "holder_boot_id": "",
        "expires_at_ms": 0,
        "fencing_token": fencing_token,
    });
    be.commit_with_meta(
        caller_principal,
        &[Precondition::NodeVersion {
            id: STATE_MIGRATE_LEASE_ID.to_string(),
            expected: node.version,
        }],
        &[CommitOp::PatchNode {
            id: STATE_MIGRATE_LEASE_ID.to_string(),
            patch,
            actor: OMITTED_ACTOR.to_string(),
        }],
        &CommitMeta::default(),
    )
    .map(|_| ())
    .map_err(String::from)
}

struct MaintenanceUpdate<'a> {
    mode: &'a str,
    reason: &'a str,
    run_id: &'a str,
    target_uri_redacted: &'a str,
    caller_principal: &'a str,
    coordinator: Option<&'a CoordinatorFenceToken>,
}

fn commit_maintenance(
    endpoint: &dyn MirrorEndpoint,
    upd: &MaintenanceUpdate<'_>,
) -> Result<CommitResult, String> {
    let be = endpoint.backend()?;
    let existing = read_node_opt(be.as_ref(), SYSTEM_MAINTENANCE_NODE_ID)?;
    let body = json!({
        "active": upd.mode != "live",
        "mode": upd.mode,
        "reason": upd.reason,
        "run_id": upd.run_id,
        "target_uri_redacted": upd.target_uri_redacted,
        "started_at_ms": epoch_now_ms(),
    });
    let (expected, op) = match existing {
        None => (
            0,
            CommitOp::PutNode {
                id: Some(SYSTEM_MAINTENANCE_NODE_ID.to_string()),
                tags: vec!["state".to_string(), "maintenance".to_string()],
                owner: upd.caller_principal.to_string(),
                body,
            },
        ),
        Some(node) => (
            node.version,
            CommitOp::PatchNode {
                id: SYSTEM_MAINTENANCE_NODE_ID.to_string(),
                patch: body,
                actor: upd.caller_principal.to_string(),
            },
        ),
    };
    let pre = [Precondition::NodeVersion {
        id: SYSTEM_MAINTENANCE_NODE_ID.to_string(),
        expected,
    }];
    let ops = [op];
    match upd.coordinator {
        Some(tok) => {
            // A fenced SQLite file is read-only on disk. While this reader stays open, SQLite
            // refuses the writable reopen that `commit_coordinator` makes.
            drop(be);
            endpoint
                .commit_coordinator(tok, upd.caller_principal, &pre, &ops)
                .map_err(String::from)
        }
        None => be
            .commit_with_meta(upd.caller_principal, &pre, &ops, &CommitMeta::default())
            .map_err(String::from),
    }
}

fn persist_manifest_and_state(
    run_dir: &Path,
    manifest_path: &Path,
    manifest: &mut MigrateManifest,
    hooks: &dyn MigrateHooks,
) -> Result<(), String> {
    manifest.updated_at_ms = epoch_now_ms();
    manifest.last_error = manifest
        .last_error
        .as_deref()
        .map(redact_uri_passwords_in_text);
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| format!("serialize manifest.json: {e}"))?;
    write_file_atomic_mode(manifest_path, &bytes, true)?;
    let state = MigrationState {
        schema_version: 1,
        run_id: manifest.run_id.clone(),
        phase: manifest.phase,
        source_uri_redacted: manifest.source_uri_redacted.clone(),
        target_uri_redacted: manifest.target_uri_redacted.clone(),
        manifest_path: manifest_path.to_string_lossy().into_owned(),
        fence_seq: manifest.fence_seq,
        promoted_seq: manifest.promoted_seq,
        parity_digest: manifest.parity_digest.clone(),
        rollback_mode: manifest.rollback_mode,
        last_error: manifest.last_error.clone(),
        updated_at_ms: manifest.updated_at_ms,
    };
    write_migration_state(run_dir, &state)?;
    hooks.on_progress(&state);
    Ok(())
}

/// Verifies the SHA-256 (and strict `0600`/`0400` env-file hygiene) of both `config.toml.bak` and
/// `postgres.env.bak` before any rollback mutation or credential load occurs.
pub fn verify_config_and_env_backups(
    backup_dir: &Path,
    manifest: &MigrateManifest,
) -> Result<(), String> {
    if let (Some(_), Some(ref expected_sha)) = (&manifest.config_path, &manifest.config_sha256) {
        let bak = backup_dir.join(CUTOVER_CONFIG_BACKUP_FILENAME);
        let actual = sha256_file(&bak)?;
        if actual != *expected_sha {
            return Err(format!(
                "{E_SNAPSHOT_INTEGRITY}: config.toml.bak sha256 mismatch (expected {expected_sha}, got {actual})"
            ));
        }
    }
    if let (Some(_), Some(ref expected_sha)) =
        (&manifest.postgres_env_path, &manifest.postgres_env_sha256)
    {
        let bak = backup_dir.join(CUTOVER_ENV_BACKUP_FILENAME);
        let _ = load_strict_mirror_env_file(&bak)?;
        let actual = sha256_file(&bak)?;
        if actual != *expected_sha {
            return Err(format!(
                "{E_SNAPSHOT_INTEGRITY}: postgres.env.bak sha256 mismatch (expected {expected_sha}, got {actual})"
            ));
        }
    }
    Ok(())
}

fn restore_config_and_env_backups(
    backup_dir: &Path,
    manifest: &MigrateManifest,
) -> Result<(bool, bool), String> {
    verify_config_and_env_backups(backup_dir, manifest)?;
    let mut cfg_restored = false;
    if let (Some(ref cfg_path), Some(_)) = (&manifest.config_path, &manifest.config_sha256) {
        let bak = backup_dir.join(CUTOVER_CONFIG_BACKUP_FILENAME);
        let bytes = fs::read(&bak).map_err(|e| format!("read '{}': {e}", bak.display()))?;
        write_file_atomic_mode(Path::new(cfg_path), &bytes, true)?;
        cfg_restored = true;
    }
    let mut env_restored = false;
    if let (Some(ref env_path), Some(ref expected_sha)) =
        (&manifest.postgres_env_path, &manifest.postgres_env_sha256)
    {
        restore_postgres_env_file(backup_dir, Path::new(env_path), expected_sha)?;
        env_restored = true;
    } else if manifest.installed_env_created {
        if let Some(ref installed) = manifest.installed_env_path {
            // No prior postgres.env existed and cutover created this file from a distinct source.
            let p = Path::new(installed);
            if p.exists() && !backup_dir.join(CUTOVER_ENV_BACKUP_FILENAME).exists() {
                let _ = fs::remove_file(p);
            }
        }
    }
    Ok((cfg_restored, env_restored))
}

fn check_readyz_basic(
    probe: &ReadyzProbe,
    expected_protocol: Option<u32>,
    exit_code: i32,
) -> Result<(), MigrateError> {
    if probe.status_code != 200 || !probe.store_ok {
        return Err(MigrateError::new(
            E_READYZ_FAILED,
            exit_code,
            format!(
                "endpoint /readyz unhealthy (status={}, store_ok={})",
                probe.status_code, probe.store_ok
            ),
        ));
    }
    if let Some(sv) = probe.schema_version {
        if sv < POSTGRES_SCHEMA_VERSION {
            return Err(MigrateError::new(
                E_READYZ_FAILED,
                exit_code,
                format!(
                    "incompatible target schema_version {sv} (expected >= {POSTGRES_SCHEMA_VERSION})"
                ),
            ));
        }
    }
    if let (Some(want), Some(got)) = (expected_protocol, probe.protocol_version) {
        if got != want {
            return Err(MigrateError::new(
                E_READYZ_FAILED,
                exit_code,
                format!("incompatible target protocol_version {got} (expected {want})"),
            ));
        }
    }
    Ok(())
}

fn check_readyz_at_fence(
    probe: &ReadyzProbe,
    expected_uid: &str,
    fence_seq: u64,
    expected_protocol: Option<u32>,
) -> Result<(), MigrateError> {
    check_readyz_basic(probe, expected_protocol, EXIT_READYZ_FAILED)?;
    if !expected_uid.is_empty() && probe.store_uid != expected_uid {
        return Err(MigrateError::new(
            E_READYZ_FAILED,
            EXIT_READYZ_FAILED,
            format!(
                "target /readyz store_uid mismatch (expected '{expected_uid}', got '{}')",
                probe.store_uid
            ),
        ));
    }
    if probe.head_seq != fence_seq {
        return Err(MigrateError::new(
            E_READYZ_FAILED,
            EXIT_READYZ_FAILED,
            format!(
                "target /readyz head_seq {} != fence_seq {fence_seq}",
                probe.head_seq
            ),
        ));
    }
    Ok(())
}

struct RollbackCtx<'a> {
    run_dir: &'a Path,
    backup_dir: &'a Path,
    manifest_path: &'a Path,
    source: &'a dyn MirrorEndpoint,
    target: &'a dyn MirrorEndpoint,
    token: &'a CoordinatorFenceToken,
    caller_principal: &'a str,
    hooks: &'a dyn MigrateHooks,
}

#[derive(Debug, Clone, Copy, Default)]
struct AbortFlags {
    keep_target_replica: bool,
    restart_after_revert: bool,
}

fn abort_pre_promotion(
    ctx: &RollbackCtx<'_>,
    manifest: &mut MigrateManifest,
    flags: AbortFlags,
    err: MigrateError,
) -> MigrateError {
    manifest.phase = MigrationPhase::RollingBack;
    manifest.last_error = Some(err.to_string());
    let _ = persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks);
    let _ = restore_config_and_env_backups(ctx.backup_dir, manifest);
    if flags.keep_target_replica {
        let _ = ctx.target.set_replica_mode(true);
    }
    let _ = ctx.source.clear_read_only_fence(ctx.token);
    let _ = commit_maintenance(
        ctx.source,
        &MaintenanceUpdate {
            mode: "live",
            reason: "state_migrate_abort",
            run_id: &manifest.run_id,
            target_uri_redacted: &manifest.target_uri_redacted,
            caller_principal: ctx.caller_principal,
            coordinator: None,
        },
    );
    let _ = release_migrate_lease(
        ctx.source,
        ctx.caller_principal,
        &manifest.coordinator_holder,
        manifest.lease_fencing_token,
    );
    if flags.restart_after_revert {
        let _ = ctx.hooks.restart_services();
    }
    ctx.hooks.resume_source_turns(ctx.source);
    manifest.phase = MigrationPhase::Aborted;
    let _ = persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks);
    err
}

fn finish_source_resume(
    ctx: &RollbackCtx<'_>,
    manifest: &mut MigrateManifest,
    requested_mode: MigrateRollbackMode,
) -> Result<MigrateRollbackReport, MigrateError> {
    manifest.phase = MigrationPhase::RollingBack;
    manifest.rollback_mode = Some(MigrateRollbackMode::SourceResume);
    persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks)
        .map_err(MigrateError::preflight)?;

    commit_maintenance(
        ctx.target,
        &MaintenanceUpdate {
            mode: "read_only_fenced",
            reason: "state_migrate_rollback",
            run_id: &manifest.run_id,
            target_uri_redacted: &manifest.source_uri_redacted,
            caller_principal: ctx.caller_principal,
            coordinator: Some(ctx.token),
        },
    )
    .map_err(MigrateError::preflight)?;

    let (config_restored, postgres_env_restored) =
        restore_config_and_env_backups(ctx.backup_dir, manifest)
            .map_err(|e| MigrateError::new(E_SNAPSHOT_INTEGRITY, EXIT_PREFLIGHT, e))?;
    ctx.source
        .clear_read_only_fence(ctx.token)
        .map_err(MigrateError::preflight)?;
    let live_res = commit_maintenance(
        ctx.source,
        &MaintenanceUpdate {
            mode: "live",
            reason: "state_migrate_rollback",
            run_id: &manifest.run_id,
            target_uri_redacted: &manifest.target_uri_redacted,
            caller_principal: ctx.caller_principal,
            coordinator: None,
        },
    )
    .map_err(MigrateError::preflight)?;
    let _ = release_migrate_lease(
        ctx.source,
        ctx.caller_principal,
        &manifest.coordinator_holder,
        manifest.lease_fencing_token,
    );
    ctx.hooks
        .restart_services()
        .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e))?;
    let probe = ctx
        .source
        .probe_readyz()
        .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e))?;
    check_readyz_basic(&probe, None, EXIT_READYZ_FAILED)?;
    ctx.hooks.resume_source_turns(ctx.source);

    let restored_head = ctx
        .source
        .sync_meta()
        .map(|m| m.head_seq)
        .unwrap_or(live_res.head_seq);
    manifest.phase = MigrationPhase::RolledBack;
    manifest.rollback_mode = Some(MigrateRollbackMode::SourceResume);
    persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks)
        .map_err(MigrateError::preflight)?;
    Ok(MigrateRollbackReport {
        ok: true,
        run_id: manifest.run_id.clone(),
        requested_mode,
        executed_mode: MigrateRollbackMode::SourceResume,
        manifest_path: ctx.manifest_path.to_string_lossy().into_owned(),
        restored_head_seq: restored_head,
        rollback_fence_seq: None,
        parity_digest: manifest.parity_digest.clone(),
        postgres_env_restored,
        config_restored,
        warning: None,
    })
}

fn execute_freeze_reverse(
    ctx: &RollbackCtx<'_>,
    manifest: &mut MigrateManifest,
    requested_mode: MigrateRollbackMode,
    drain_timeout_secs: u64,
    batch_size: usize,
) -> Result<MigrateRollbackReport, MigrateError> {
    manifest.phase = MigrationPhase::RollingBack;
    manifest.rollback_mode = Some(MigrateRollbackMode::FreezeReverse);
    persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks)
        .map_err(MigrateError::preflight)?;

    let target_fence = ctx
        .target
        .read_fence_state()
        .map_err(MigrateError::preflight)?;
    let target_already_fenced = target_fence.is_read_only_fenced();
    let target_already_read_only = target_already_fenced || target_fence.is_replica_read_only();
    if !target_already_read_only {
        commit_maintenance(
            ctx.target,
            &MaintenanceUpdate {
                mode: "draining",
                reason: "state_migrate_rollback",
                run_id: &manifest.run_id,
                target_uri_redacted: &manifest.source_uri_redacted,
                caller_principal: ctx.caller_principal,
                coordinator: None,
            },
        )
        .map_err(MigrateError::preflight)?;

        if let Err(e) = ctx
            .hooks
            .wait_for_drain(ctx.target, drain_timeout_secs, &manifest.run_id)
        {
            let _ = commit_maintenance(
                ctx.target,
                &MaintenanceUpdate {
                    mode: "live",
                    reason: "state_migrate_rollback_abort",
                    run_id: &manifest.run_id,
                    target_uri_redacted: &manifest.source_uri_redacted,
                    caller_principal: ctx.caller_principal,
                    coordinator: None,
                },
            );
            return Err(MigrateError::new(E_DRAIN_TIMEOUT, EXIT_DRAIN_TIMEOUT, e));
        }

        commit_maintenance(
            ctx.target,
            &MaintenanceUpdate {
                mode: "read_only_fenced",
                reason: "state_migrate_rollback",
                run_id: &manifest.run_id,
                target_uri_redacted: &manifest.source_uri_redacted,
                caller_principal: ctx.caller_principal,
                coordinator: None,
            },
        )
        .map_err(MigrateError::preflight)?;
    }

    let rollback_fence_seq = ctx
        .target
        .engage_read_only_fence(ctx.token, Some(ctx.source.redacted_uri()))
        .map_err(MigrateError::preflight)?;

    let restore_target_live = || {
        if target_already_fenced {
            return;
        }
        let _ = ctx.target.clear_read_only_fence(ctx.token);
        if target_already_read_only {
            return;
        }
        let _ = commit_maintenance(
            ctx.target,
            &MaintenanceUpdate {
                mode: "live",
                reason: "state_migrate_rollback_abort",
                run_id: &manifest.run_id,
                target_uri_redacted: &manifest.source_uri_redacted,
                caller_principal: ctx.caller_principal,
                coordinator: None,
            },
        );
    };

    let rev_opts = MirrorOptions {
        include_blobs: true,
        redact_secrets: false,
        batch_size: batch_size.clamp(1, MAX_MIRROR_BATCH_SIZE),
        strict_target_fence: true,
        set_replica_mode: false,
        preserve_store_uid: true,
        ..Default::default()
    };
    let rev_rep = match ctx.source.mirror_from(ctx.target, &rev_opts) {
        Ok(r) => r,
        Err(e) => {
            restore_target_live();
            return Err(MigrateError::preflight(format!(
                "freeze-reverse mirror failed: {e}"
            )));
        }
    };
    let src_meta = ctx.source.sync_meta().map_err(|e| {
        restore_target_live();
        MigrateError::preflight(e)
    })?;
    if src_meta.head_seq != rollback_fence_seq {
        restore_target_live();
        return Err(MigrateError::new(
            E_PARITY_MISMATCH,
            EXIT_PARITY_MISMATCH,
            format!(
                "freeze-reverse source head_seq {} != rollback_fence_seq {rollback_fence_seq}",
                src_meta.head_seq
            ),
        ));
    }

    let sanitize_nul = rev_rep.nul_sanitized.total > 0
        || watermark_has_nul_sanitized(ctx.source).inspect_err(|_| restore_target_live())?;
    let parity_opts = ParityComputeOptions {
        batch_size: batch_size.clamp(1, MAX_MIRROR_BATCH_SIZE),
        include_blobs: true,
        sanitize_nul,
    };
    let tgt_p = ctx.target.compute_parity(&parity_opts).map_err(|e| {
        restore_target_live();
        MigrateError::preflight(e)
    })?;
    let src_p = ctx.source.compute_parity(&parity_opts).map_err(|e| {
        restore_target_live();
        MigrateError::preflight(e)
    })?;
    let parity = tgt_p
        .digest
        .compare(&src_p.digest, rollback_fence_seq, epoch_now_ms());
    if !parity.matched {
        restore_target_live();
        return Err(MigrateError::new(
            E_PARITY_MISMATCH,
            EXIT_PARITY_MISMATCH,
            format!(
                "freeze-reverse parity mismatch at seq {rollback_fence_seq}: {:?}",
                parity.mismatch_sections
            ),
        )
        .with_detail(json!({ "parity": parity })));
    }

    let (config_restored, postgres_env_restored) =
        restore_config_and_env_backups(ctx.backup_dir, manifest).map_err(|e| {
            restore_target_live();
            MigrateError::new(E_SNAPSHOT_INTEGRITY, EXIT_PREFLIGHT, e)
        })?;
    ctx.source
        .clear_read_only_fence(ctx.token)
        .map_err(MigrateError::preflight)?;
    let live_res = commit_maintenance(
        ctx.source,
        &MaintenanceUpdate {
            mode: "live",
            reason: "state_migrate_rollback",
            run_id: &manifest.run_id,
            target_uri_redacted: &manifest.target_uri_redacted,
            caller_principal: ctx.caller_principal,
            coordinator: None,
        },
    )
    .map_err(MigrateError::preflight)?;
    let _ = release_migrate_lease(
        ctx.source,
        ctx.caller_principal,
        &manifest.coordinator_holder,
        manifest.lease_fencing_token,
    );
    ctx.hooks
        .restart_services()
        .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e))?;
    let probe = ctx
        .source
        .probe_readyz()
        .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e))?;
    check_readyz_basic(&probe, None, EXIT_READYZ_FAILED)?;
    ctx.hooks.resume_source_turns(ctx.source);

    let restored_head = ctx
        .source
        .sync_meta()
        .map(|m| m.head_seq)
        .unwrap_or(live_res.head_seq);
    manifest.phase = MigrationPhase::RolledBack;
    manifest.rollback_mode = Some(MigrateRollbackMode::FreezeReverse);
    manifest.rollback_fence_seq = Some(rollback_fence_seq);
    manifest.rollback_parity_digest = Some(parity.source_digest.clone());
    persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks)
        .map_err(MigrateError::preflight)?;

    Ok(MigrateRollbackReport {
        ok: true,
        run_id: manifest.run_id.clone(),
        requested_mode,
        executed_mode: MigrateRollbackMode::FreezeReverse,
        manifest_path: ctx.manifest_path.to_string_lossy().into_owned(),
        restored_head_seq: restored_head,
        rollback_fence_seq: Some(rollback_fence_seq),
        parity_digest: Some(parity.source_digest),
        postgres_env_restored,
        config_restored,
        warning: None,
    })
}

fn handle_post_promotion_failure(
    ctx: &RollbackCtx<'_>,
    manifest: &mut MigrateManifest,
    promoted_seq: u64,
    opts: &MigrateCutoverOptions,
    cause: &str,
) -> MigrateError {
    let target_head = match ctx.target.engage_read_only_fence(ctx.token, None) {
        Ok(h) => h,
        Err(fence_err) => {
            let err = MigrateError::new(
                E_POST_PROMOTE_TARGET_UNREACHABLE,
                EXIT_READYZ_FAILED,
                format!(
                    "post-promotion check failed ({cause}) and target could not be fenced ({fence_err}); keeping source read_only_fenced and target as sole writable store"
                ),
            );
            manifest.phase = MigrationPhase::FailedTargetLive;
            manifest.last_error = Some(err.to_string());
            let _ = persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks);
            return err;
        }
    };

    if target_head == promoted_seq {
        match finish_source_resume(ctx, manifest, MigrateRollbackMode::Auto) {
            Ok(_) => MigrateError::new(
                E_READYZ_FAILED,
                EXIT_READYZ_FAILED,
                format!(
                    "post-promotion check failed ({cause}); auto-rolled back via source-resume (target.head_seq == promoted_seq == {promoted_seq})"
                ),
            )
            .with_detail(json!({ "rollback_mode": "source_resume", "promoted_seq": promoted_seq })),
            Err(rb_err) => {
                manifest.last_error = Some(rb_err.to_string());
                let _ =
                    persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks);
                rb_err
            }
        }
    } else if target_head > promoted_seq {
        // Lift the temporary probe fence so active target turns can park cleanly during
        // `maintenance_drain` before `freeze-reverse` re-fences at `rollback_fence_seq`.
        if let Err(lift_err) = ctx.target.clear_read_only_fence(ctx.token) {
            let err = MigrateError::new(
                E_POST_PROMOTE_TARGET_UNREACHABLE,
                EXIT_READYZ_FAILED,
                format!(
                    "post-promotion check failed ({cause}) with target.head_seq={target_head} > promoted_seq={promoted_seq}; failed lifting probe fence ({lift_err}); source stays read_only_fenced"
                ),
            );
            manifest.phase = MigrationPhase::FailedTargetLive;
            manifest.last_error = Some(err.to_string());
            let _ = persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks);
            return err;
        }
        match execute_freeze_reverse(
            ctx,
            manifest,
            MigrateRollbackMode::Auto,
            opts.drain_timeout_secs,
            opts.batch_size,
        ) {
            Ok(rb) => MigrateError::new(
                E_READYZ_FAILED,
                EXIT_READYZ_FAILED,
                format!(
                    "post-promotion check failed ({cause}) after target advanced ({target_head} > {promoted_seq}); losslessly rolled back via freeze-reverse"
                ),
            )
            .with_detail(json!({
                "rollback_mode": "freeze_reverse",
                "promoted_seq": promoted_seq,
                "target_head_seq": target_head,
                "rollback_fence_seq": rb.rollback_fence_seq,
                "parity_digest": rb.parity_digest,
            })),
            Err(rb_err) => {
                let source_still_fenced = ctx
                    .source
                    .read_fence_state()
                    .map(|f| f.is_read_only_fenced())
                    .unwrap_or(false);
                let err = if source_still_fenced {
                    manifest.phase = MigrationPhase::FailedTargetLive;
                    MigrateError::new(
                        E_POST_PROMOTE_TARGET_UNREACHABLE,
                        EXIT_READYZ_FAILED,
                        format!(
                            "post-promotion check failed ({cause}) after target advanced ({target_head} > {promoted_seq}); freeze-reverse failed ({rb_err}); source kept read_only_fenced, target preserved"
                        ),
                    )
                } else {
                    manifest.phase = MigrationPhase::RollingBack;
                    MigrateError::new(
                        E_READYZ_FAILED,
                        EXIT_READYZ_FAILED,
                        format!(
                            "post-promotion check failed ({cause}) after target advanced ({target_head} > {promoted_seq}); freeze-reverse failed after source fence was cleared or became unreadable ({rb_err}); target remains read_only_fenced — verify source readiness before retrying"
                        ),
                    )
                };
                manifest.last_error = Some(err.to_string());
                let _ =
                    persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks);
                err
            }
        }
    } else {
        let _ = ctx.target.clear_read_only_fence(ctx.token);
        let err = MigrateError::new(
            E_POST_PROMOTE_TARGET_UNREACHABLE,
            EXIT_READYZ_FAILED,
            format!(
                "post-promotion check failed ({cause}) and target.head_seq={target_head} < promoted_seq={promoted_seq}; refusing blind revert"
            ),
        );
        manifest.phase = MigrationPhase::FailedTargetLive;
        manifest.last_error = Some(err.to_string());
        let _ = persist_manifest_and_state(ctx.run_dir, ctx.manifest_path, manifest, ctx.hooks);
        err
    }
}

fn run_secret_sync(
    target: &dyn MirrorEndpoint,
    opts: &MigrateCutoverOptions,
    hooks: &dyn MigrateHooks,
) -> Result<Option<SecretTransferOutcome>, MigrateError> {
    if opts.secrets_mode == SecretsMode::Skip {
        return Ok(None);
    }
    let mut validated_files = Vec::new();
    if !opts.include_provider_auth.is_empty() {
        let homes = opts.provider_homes_dir.as_deref().ok_or_else(|| {
            MigrateError::new(
                E_SECRET_TRANSFER_FAILED,
                EXIT_PREFLIGHT,
                "--include-provider-auth requires a configured provider-homes directory",
            )
        })?;
        for provider in &opts.include_provider_auth {
            validated_files.extend(validate_provider_home_bundle(homes, provider)?);
        }
    }
    let hook = hooks.secret_transfer().ok_or_else(|| {
        MigrateError::new(
            E_SECRET_TRANSFER_UNAVAILABLE,
            EXIT_PREFLIGHT,
            "--secrets=transfer requires an HPKE-sealed SecretTransferHook (not yet wired in this build); use --secrets=skip and re-authenticate on target",
        )
    })?;
    let req = SecretTransferRequest {
        target_uri_redacted: target.redacted_uri().to_string(),
        secret_keys: opts.secret_keys.clone(),
        include_provider_auth: opts.include_provider_auth.clone(),
        provider_homes_dir: opts.provider_homes_dir.clone(),
        validated_provider_files: validated_files,
    };
    let outcome = hook
        .transfer_and_verify(&req)
        .map_err(|e| MigrateError::new(E_SECRET_TRANSFER_FAILED, EXIT_PREFLIGHT, e))?;
    if !outcome.verified {
        return Err(MigrateError::new(
            E_SECRET_TRANSFER_FAILED,
            EXIT_PREFLIGHT,
            "target setup.verify failed after sealed secret transfer",
        ));
    }
    Ok(Some(outcome))
}

fn install_backend_swap_files(
    opts: &MigrateCutoverOptions,
    manifest: &mut MigrateManifest,
) -> Result<(), String> {
    if let Some(ref tgt_env) = opts.target_env_file {
        let pg_env = load_strict_postgres_env_file(tgt_env)?;
        if pg_env
            .get(ENV_POSTGRES_URL)
            .is_none_or(|v| v.trim().is_empty())
        {
            return Err(format!(
                "target env file '{}' must define a non-empty {ENV_POSTGRES_URL} for BackendSwap installation (not only IMP_MIRROR_TO_URL)",
                tgt_env.display()
            ));
        }
        if let Some(dest) = opts
            .install_env_path
            .as_deref()
            .or(opts.source_env_file.as_deref())
        {
            let abs_dest = abs_path(dest)?;
            let same_file =
                canonicalize_path_best_effort(tgt_env) == canonicalize_path_best_effort(&abs_dest);
            if same_file {
                manifest.installed_env_path = Some(abs_dest.to_string_lossy().into_owned());
                manifest.installed_env_created = false;
            } else {
                let existed = abs_dest.exists();
                let bytes =
                    fs::read(tgt_env).map_err(|e| format!("read '{}': {e}", tgt_env.display()))?;
                write_file_atomic_mode(&abs_dest, &bytes, true)?;
                manifest.installed_env_path = Some(abs_dest.to_string_lossy().into_owned());
                manifest.installed_env_created = !existed;
            }
        }
    }
    if let Some(ref cfg_path) = opts.config_path {
        if let Some(ref patch) = opts.config_patch {
            let existing = fs::read_to_string(cfg_path)
                .map_err(|e| format!("read '{}': {e}", cfg_path.display()))?;
            let rendered = render_postgres_cutover_config(&existing, patch)?;
            write_file_atomic_mode(cfg_path, rendered.as_bytes(), true)?;
        } else if let Some(ref sq_path) = opts.sqlite_target_path {
            let existing = fs::read_to_string(cfg_path)
                .map_err(|e| format!("read '{}': {e}", cfg_path.display()))?;
            let rendered = render_sqlite_cutover_config(&existing, sq_path)?;
            write_file_atomic_mode(cfg_path, rendered.as_bytes(), true)?;
        }
    }
    Ok(())
}

fn preflight_target_conflict(
    source_uid: &str,
    target: &dyn MirrorEndpoint,
    wm: Option<&MirrorWatermark>,
    tgt_meta: &StoreSyncMeta,
) -> Result<(), MigrateError> {
    if source_uid.is_empty() {
        return Ok(());
    }
    if let Some(w) = wm {
        if !w.source_store_uid.is_empty() && w.source_store_uid != source_uid {
            return Err(MigrateError::new(
                E_MIRROR_TARGET_CONFLICT,
                EXIT_PREFLIGHT,
                format!(
                    "target watermark source_store_uid '{}' differs from source '{source_uid}' (re-mirror with --reset-target first)",
                    w.source_store_uid
                ),
            ));
        }
    } else if tgt_meta.store_uid != source_uid
        && target.is_non_empty().map_err(MigrateError::preflight)?
    {
        return Err(MigrateError::new(
            E_MIRROR_TARGET_CONFLICT,
            EXIT_PREFLIGHT,
            format!(
                "target scope is non-empty with store_uid '{}' (expected empty or '{source_uid}')",
                tgt_meta.store_uid
            ),
        ));
    }
    Ok(())
}

/// Executes the 8-step atomic cutover sequence (`specs/cloud.md` §5.4, `INV-CLOUD-08..11`).
pub fn run_state_cutover(
    source: &dyn MirrorEndpoint,
    target: &dyn MirrorEndpoint,
    opts: &MigrateCutoverOptions,
    hooks: &dyn MigrateHooks,
) -> Result<MigrateCutoverOutcome, MigrateError> {
    // 1. Preflight
    if !opts.dry_run && !opts.confirmed {
        return Err(MigrateError::new(
            E_APPROVAL_REQUIRED,
            EXIT_AUTH,
            "imp state migrate --cutover is a OneWay action; pass --yes or confirm interactively",
        ));
    }
    if !(MIN_DRAIN_TIMEOUT_SECS..=MAX_DRAIN_TIMEOUT_SECS).contains(&opts.drain_timeout_secs) {
        return Err(MigrateError::usage(format!(
            "--drain-timeout-secs must be in {MIN_DRAIN_TIMEOUT_SECS}..={MAX_DRAIN_TIMEOUT_SECS}"
        )));
    }
    if opts.max_preflight_lag_events > MAX_PREFLIGHT_LAG_EVENTS_CAP {
        return Err(MigrateError::usage(format!(
            "--max-preflight-lag-events must be in 0..={MAX_PREFLIGHT_LAG_EVENTS_CAP}"
        )));
    }
    if !(1..=MAX_MIRROR_BATCH_SIZE).contains(&opts.batch_size) {
        return Err(MigrateError::usage(format!(
            "--batch-size must be in 1..={MAX_MIRROR_BATCH_SIZE}"
        )));
    }
    ensure_distinct_endpoints(source, target)?;
    if opts.secrets_mode == SecretsMode::Transfer && hooks.secret_transfer().is_none() {
        return Err(MigrateError::new(
            E_SECRET_TRANSFER_UNAVAILABLE,
            EXIT_PREFLIGHT,
            "--secrets=transfer requires an HPKE-sealed SecretTransferHook (not yet wired in this build); use --secrets=skip and re-authenticate on target",
        ));
    }
    if !opts.dry_run {
        source.snapshot_ready().map_err(MigrateError::preflight)?;
    }

    let mirror_id = match opts.mirror_id.as_deref() {
        Some(id) => validate_mirror_id(id)?,
        None => derive_mirror_id(source.redacted_uri(), target.redacted_uri(), target.scope()),
    };
    let wm = target.read_watermark().map_err(MigrateError::preflight)?;
    let status = read_mirror_status(&opts.run_dir, Some(&mirror_id))
        .map_err(MigrateError::preflight)?;
    let is_redacted = wm.as_ref().is_some_and(|w| w.redact_secrets)
        || status.as_ref().is_some_and(|s| s.redact_secrets);
    if is_redacted {
        return Err(MigrateError::new(
            E_REDACTED_MIRROR_NO_CUTOVER,
            EXIT_PREFLIGHT,
            "redacted mirror is non-lossless and cannot be cut over",
        ));
    }
    let omits_blobs = wm.as_ref().is_some_and(|w| !w.include_blobs)
        || status.as_ref().is_some_and(|s| !s.include_blobs);
    if omits_blobs {
        return Err(MigrateError::new(
            E_NO_BLOBS_MIRROR_NO_CUTOVER,
            EXIT_PREFLIGHT,
            "mirror created with --no-blobs is non-lossless and cannot be cut over",
        ));
    }

    let src_meta = source.sync_meta().map_err(MigrateError::preflight)?;
    let tgt_meta = target.sync_meta().map_err(MigrateError::preflight)?;
    preflight_target_conflict(&src_meta.store_uid, target, wm.as_ref(), &tgt_meta)?;
    let lag_events = src_meta.head_seq.saturating_sub(tgt_meta.head_seq);
    if lag_events > opts.max_preflight_lag_events {
        return Err(MigrateError::preflight(format!(
            "preflight lag_events {lag_events} exceeds --max-preflight-lag-events {}",
            opts.max_preflight_lag_events
        )));
    }
    let pre_probe = target
        .probe_readyz()
        .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_PREFLIGHT, e))?;
    check_readyz_basic(&pre_probe, opts.expected_protocol_version, EXIT_PREFLIGHT)?;

    if opts.dry_run {
        let src_be = source.backend().map_err(MigrateError::preflight)?;
        let now_ms = src_be.now_ms();
        let _ = check_lease_not_held(src_be.as_ref(), SELF_UPDATE_LEASE_ID, now_ms)?;
        let _ = check_lease_not_held(src_be.as_ref(), STATE_MIGRATE_LEASE_ID, now_ms)?;
        let active_turns = count_active_turns(source).map_err(MigrateError::preflight)?;
        return Ok(MigrateCutoverOutcome::DryRun(MigratePlanReport {
            ok: true,
            dry_run: true,
            eligible: status.as_ref().is_none_or(|s| {
                s.phase != MirrorPhase::Failed && s.parity.as_ref().is_none_or(|p| p.matched)
            }),
            mirror_id,
            swap_kind: opts.swap_kind,
            source_uri_redacted: source.redacted_uri().to_string(),
            target_uri_redacted: target.redacted_uri().to_string(),
            source_head_seq: src_meta.head_seq,
            target_head_seq: tgt_meta.head_seq,
            lag_events,
            active_turns,
            parity_digest: status.and_then(|s| s.parity.map(|p| p.source_digest)),
            secrets_mode: opts.secrets_mode,
            pending_secrets: opts.pending_secrets.clone(),
            pending_provider_logins: opts.pending_provider_logins.clone(),
            default_rollback_mode: MigrateRollbackMode::Auto,
        }));
    }

    let run_id = opts.run_id.clone().unwrap_or_else(generate_run_id);
    let holder = format!("migrate-{run_id}");
    let lease = acquire_migrate_lease(source, &opts.caller_principal, &holder)?;
    let token = CoordinatorFenceToken::new(&holder, &run_id);

    let backup_dir = abs_path(&opts.backup_dir).map_err(MigrateError::preflight)?;
    let manifest_path = backup_dir.join(CUTOVER_MANIFEST_FILENAME);
    struct PreparedBackups {
        config_path: Option<String>,
        config_sha256: Option<String>,
        postgres_env_path: Option<String>,
        postgres_env_sha256: Option<String>,
    }
    let prep_backups = (|| -> Result<PreparedBackups, String> {
        create_dir_0700(&backup_dir)?;
        let (config_path, config_sha256) = if let Some(ref cp) = opts.config_path {
            if cp.is_file() {
                let abs_cp = abs_path(cp)?;
                let bytes = fs::read(&abs_cp)
                    .map_err(|e| format!("read config '{}': {e}", abs_cp.display()))?;
                let bak = backup_dir.join(CUTOVER_CONFIG_BACKUP_FILENAME);
                write_file_atomic_mode(&bak, &bytes, true)?;
                let sha = sha256_file(&bak)?;
                (Some(abs_cp.to_string_lossy().into_owned()), Some(sha))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        let (postgres_env_path, postgres_env_sha256) = if let Some(ref ep) = opts.source_env_file {
            if ep.exists() {
                let abs_ep = abs_path(ep)?;
                let sha = backup_postgres_env_file(&abs_ep, &backup_dir)?;
                (Some(abs_ep.to_string_lossy().into_owned()), Some(sha))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        Ok(PreparedBackups {
            config_path,
            config_sha256,
            postgres_env_path,
            postgres_env_sha256,
        })
    })();
    let PreparedBackups {
        config_path,
        config_sha256,
        postgres_env_path,
        postgres_env_sha256,
    } = match prep_backups {
        Ok(v) => v,
        Err(e) => {
            let _ = release_migrate_lease(
                source,
                &opts.caller_principal,
                &holder,
                lease.fencing_token,
            );
            return Err(MigrateError::preflight(e));
        }
    };

    let now_ms = epoch_now_ms();
    let mut manifest = MigrateManifest {
        schema_version: MIGRATE_MANIFEST_SCHEMA_VERSION,
        run_id: run_id.clone(),
        coordinator_holder: holder,
        lease_fencing_token: lease.fencing_token,
        mirror_id,
        phase: MigrationPhase::Preflight,
        swap_kind: opts.swap_kind,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        source_kind: source.kind(),
        source_uri_redacted: source.redacted_uri().to_string(),
        target_kind: target.kind(),
        target_uri_redacted: target.redacted_uri().to_string(),
        target_schema: target.pg_schema().map(str::to_string),
        target_scope: target.scope().to_string(),
        source_store_uid: src_meta.store_uid.clone(),
        config_path,
        config_sha256,
        postgres_env_path,
        postgres_env_sha256,
        installed_env_path: None,
        installed_env_created: false,
        snapshot: None,
        fence_seq: None,
        promoted_seq: None,
        parity_digest: None,
        secrets_mode: opts.secrets_mode,
        rollback_mode: None,
        rollback_fence_seq: None,
        rollback_parity_digest: None,
        last_error: None,
    };
    let rb_ctx = RollbackCtx {
        run_dir: &opts.run_dir,
        backup_dir: &backup_dir,
        manifest_path: &manifest_path,
        source,
        target,
        token: &token,
        caller_principal: &opts.caller_principal,
        hooks,
    };
    let mut abort_flags = AbortFlags {
        keep_target_replica: target
            .read_fence_state()
            .map(|f| f.is_replica_read_only())
            .unwrap_or(false),
        restart_after_revert: false,
    };
    if let Err(e) = persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks) {
        return Err(abort_pre_promotion(
            &rb_ctx,
            &mut manifest,
            abort_flags,
            MigrateError::preflight(e),
        ));
    }

    // Steps 2–7a (all strictly pre-promotion: any failure reverts cleanly to live source).
    let pre_promote = (|| -> Result<(u64, String, String, Option<SecretTransferOutcome>), MigrateError> {
        // 2. MaintenanceDrain
        manifest.phase = MigrationPhase::MaintenanceDrain;
        persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks)
            .map_err(MigrateError::preflight)?;
        commit_maintenance(
            source,
            &MaintenanceUpdate {
                mode: "draining",
                reason: "state_migrate",
                run_id: &run_id,
                target_uri_redacted: target.redacted_uri(),
                caller_principal: &opts.caller_principal,
                coordinator: None,
            },
        )
        .map_err(MigrateError::preflight)?;
        hooks
            .wait_for_drain(source, opts.drain_timeout_secs, &run_id)
            .map_err(|e| MigrateError::new(E_DRAIN_TIMEOUT, EXIT_DRAIN_TIMEOUT, e))?;

        // 3. SourceReadOnlyFence & Verified Snapshot Backup
        commit_maintenance(
            source,
            &MaintenanceUpdate {
                mode: "read_only_fenced",
                reason: "state_migrate",
                run_id: &run_id,
                target_uri_redacted: target.redacted_uri(),
                caller_principal: &opts.caller_principal,
                coordinator: None,
            },
        )
        .map_err(MigrateError::preflight)?;
        let fence_seq = source
            .engage_read_only_fence(&token, None)
            .map_err(MigrateError::preflight)?;
        let snapshot = source
            .capture_snapshot(&backup_dir)
            .map_err(MigrateError::preflight)?;
        let snap_actual = sha256_file(Path::new(&snapshot.path))
            .map_err(|e| MigrateError::new(E_SNAPSHOT_INTEGRITY, EXIT_PREFLIGHT, e))?;
        if snap_actual != snapshot.sha256 {
            return Err(MigrateError::new(
                E_SNAPSHOT_INTEGRITY,
                EXIT_PREFLIGHT,
                format!(
                    "pre-cutover snapshot sha256 mismatch (expected {}, got {snap_actual})",
                    snapshot.sha256
                ),
            ));
        }
        let snapshot_sha = snapshot.sha256.clone();
        manifest.fence_seq = Some(fence_seq);
        manifest.snapshot = Some(snapshot);
        manifest.phase = MigrationPhase::SourceReadOnlyFenced;
        persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks)
            .map_err(MigrateError::preflight)?;

        // 4. FinalDeltaDrain
        manifest.phase = MigrationPhase::FinalDeltaDrain;
        persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks)
            .map_err(MigrateError::preflight)?;
        let flush_opts = MirrorOptions {
            include_blobs: true,
            redact_secrets: false,
            batch_size: opts.batch_size,
            strict_target_fence: true,
            set_replica_mode: true,
            preserve_store_uid: true,
            ..Default::default()
        };
        let flush_rep = match target.mirror_from(source, &flush_opts) {
            Ok(rep) => {
                abort_flags.keep_target_replica = true;
                rep
            }
            Err(e) => {
                if target
                    .read_fence_state()
                    .is_ok_and(|f| f.is_replica_read_only())
                {
                    abort_flags.keep_target_replica = true;
                }
                return Err(MigrateError::preflight(e));
            }
        };
        let src_fenced = source.sync_meta().map_err(MigrateError::preflight)?;
        let tgt_fenced = target.sync_meta().map_err(MigrateError::preflight)?;
        if src_fenced.head_seq != fence_seq || tgt_fenced.head_seq != fence_seq {
            return Err(MigrateError::new(
                E_PARITY_MISMATCH,
                EXIT_PARITY_MISMATCH,
                format!(
                    "final delta drain did not converge at fence_seq={fence_seq} (source={}, target={})",
                    src_fenced.head_seq, tgt_fenced.head_seq
                ),
            ));
        }

        // 5. ParityAssert
        manifest.phase = MigrationPhase::ParityAssert;
        persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks)
            .map_err(MigrateError::preflight)?;
        let sanitize_nul =
            flush_rep.nul_sanitized.total > 0 || watermark_has_nul_sanitized(target)?;
        let parity_opts = ParityComputeOptions {
            batch_size: opts.batch_size,
            include_blobs: true,
            sanitize_nul,
        };
        let src_p = source
            .compute_parity(&parity_opts)
            .map_err(MigrateError::preflight)?;
        let tgt_p = target
            .compute_parity(&parity_opts)
            .map_err(MigrateError::preflight)?;
        let parity = src_p
            .digest
            .compare(&tgt_p.digest, fence_seq, epoch_now_ms());
        if !parity.matched {
            return Err(MigrateError::new(
                E_PARITY_MISMATCH,
                EXIT_PARITY_MISMATCH,
                format!(
                    "imp-state-parity-v1 mismatch at fence_seq={fence_seq}: sections={:?}",
                    parity.mismatch_sections
                ),
            )
            .with_detail(json!({ "parity": parity })));
        }
        let parity_digest = parity.source_digest.clone();
        manifest.parity_digest = Some(parity_digest.clone());

        // 6. OptionalSealedSecretSync
        manifest.phase = MigrationPhase::OptionalSealedSecretSync;
        persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks)
            .map_err(MigrateError::preflight)?;
        let secret_outcome = run_secret_sync(target, opts, hooks)?;

        // 7a. AtomicPromoteAndFlip — verify /readyz == 200 BEFORE clearing replica_mode.
        manifest.phase = MigrationPhase::Flipping;
        persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks)
            .map_err(MigrateError::preflight)?;
        match opts.swap_kind {
            SwapKind::BackendSwap => {
                install_backend_swap_files(opts, &mut manifest)
                    .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e))?;
                persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks)
                    .map_err(MigrateError::preflight)?;
                abort_flags.restart_after_revert = true;
                hooks
                    .restart_services()
                    .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e))?;
                let probe = target
                    .probe_readyz()
                    .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e))?;
                check_readyz_at_fence(
                    &probe,
                    &manifest.source_store_uid,
                    fence_seq,
                    opts.expected_protocol_version,
                )?;
            }
            SwapKind::InstanceSwap => {
                let probe = target
                    .probe_readyz()
                    .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e))?;
                check_readyz_at_fence(
                    &probe,
                    &manifest.source_store_uid,
                    fence_seq,
                    opts.expected_protocol_version,
                )?;
                hooks
                    .verify_target_agent_reachable(target)
                    .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e))?;
            }
        }
        Ok((fence_seq, snapshot_sha, parity_digest, secret_outcome))
    })();

    let (fence_seq, snapshot_sha256, parity_digest, secret_transfer) = match pre_promote {
        Ok(v) => v,
        Err(err) => return Err(abort_pre_promotion(&rb_ctx, &mut manifest, abort_flags, err)),
    };

    // 7b. Clear replica_mode and promote target (recording promoted_seq = fence_seq + 1).
    if let Err(e) = target.set_replica_mode(false) {
        // Guard against an ambiguous commit (e.g. network drop after DELETE committed): only
        // unfence source directly if we can re-arm replica_mode AND confirm head_seq == fence_seq.
        let confirmed_unpromoted = target.set_replica_mode(true).is_ok()
            && target
                .sync_meta()
                .is_ok_and(|sm| sm.head_seq == fence_seq);
        if confirmed_unpromoted {
            return Err(abort_pre_promotion(
                &rb_ctx,
                &mut manifest,
                abort_flags,
                MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e),
            ));
        }
        manifest.promoted_seq = Some(fence_seq);
        return Err(handle_post_promotion_failure(
            &rb_ctx,
            &mut manifest,
            fence_seq,
            opts,
            &format!("ambiguous set_replica_mode(false) failure: {e}"),
        ));
    }
    let expected_promoted_seq = fence_seq.saturating_add(1);
    let live_res = match commit_maintenance(
        target,
        &MaintenanceUpdate {
            mode: "live",
            reason: "state_migrate_promoted",
            run_id: &run_id,
            target_uri_redacted: target.redacted_uri(),
            caller_principal: &opts.caller_principal,
            coordinator: None,
        },
    ) {
        Ok(r) => r,
        Err(e) => {
            return Err(handle_post_promotion_failure(
                &rb_ctx,
                &mut manifest,
                fence_seq,
                opts,
                &format!("failed committing target system:maintenance=live: {e}"),
            ));
        }
    };
    // Pin `promoted_seq = fence_seq + 1` so if a concurrent writer raced between clearing
    // `replica_mode` and committing `mode = "live"` (`live_res.head_seq > fence_seq + 1`),
    // rollback strictly refuses blind `source-resume` and preserves the commit via `freeze-reverse`.
    let promoted_seq = expected_promoted_seq.min(live_res.head_seq);
    manifest.promoted_seq = Some(promoted_seq);
    if let Err(e) = persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks) {
        return Err(handle_post_promotion_failure(
            &rb_ctx,
            &mut manifest,
            promoted_seq,
            opts,
            &format!("failed persisting promoted_seq: {e}"),
        ));
    }

    let post_promote: Result<(), String> = (|| {
        if opts.swap_kind == SwapKind::InstanceSwap {
            let probe = target.probe_readyz()?;
            check_readyz_basic(&probe, opts.expected_protocol_version, EXIT_READYZ_FAILED)
                .map_err(|e| e.message)?;
        }
        hooks.verify_target_heartbeat(target)?;
        if opts.swap_kind == SwapKind::InstanceSwap {
            if let Some(ref cfg_path) = opts.config_path {
                if cfg_path.is_file() {
                    let existing = fs::read_to_string(cfg_path)
                        .map_err(|e| format!("read '{}': {e}", cfg_path.display()))?;
                    let rendered =
                        render_remote_target_cutover_config(&existing, target.redacted_uri())?;
                    write_file_atomic_mode(cfg_path, rendered.as_bytes(), true)?;
                }
            }
            let _ = source.set_fence_migrated_to(&token, target.redacted_uri());
            hooks.on_store_migrated(&StoreMigratedEvent {
                run_id: run_id.clone(),
                target_url: target.redacted_uri().to_string(),
                fence_seq,
                promoted_seq,
                parity_digest: parity_digest.clone(),
            });
        }
        Ok(())
    })();
    if let Err(cause) = post_promote {
        return Err(handle_post_promotion_failure(
            &rb_ctx,
            &mut manifest,
            promoted_seq,
            opts,
            &cause,
        ));
    }

    // 8. Committed (source stays strictly read_only_fenced). The mirrored
    // `lease:system:state_migrate` on target is intentionally left to expire at its 5-minute TTL
    // rather than issuing an extra commit here, keeping `promoted_seq == fence_seq + 1` exact.
    manifest.phase = MigrationPhase::Committed;
    persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks)
        .map_err(MigrateError::preflight)?;

    Ok(MigrateCutoverOutcome::Committed(MigrateCutoverReport {
        ok: true,
        run_id,
        phase: MigrationPhase::Committed,
        swap_kind: opts.swap_kind,
        backup_dir: backup_dir.to_string_lossy().into_owned(),
        manifest_path: manifest_path.to_string_lossy().into_owned(),
        source_uri_redacted: source.redacted_uri().to_string(),
        target_uri_redacted: target.redacted_uri().to_string(),
        fence_seq,
        promoted_seq,
        parity_digest,
        secrets_mode: opts.secrets_mode,
        pending_secrets: if opts.secrets_mode == SecretsMode::Skip {
            opts.pending_secrets.clone()
        } else {
            Vec::new()
        },
        pending_provider_logins: if opts.secrets_mode == SecretsMode::Skip {
            opts.pending_provider_logins.clone()
        } else {
            Vec::new()
        },
        secret_transfer,
        snapshot_sha256,
    }))
}

/// Loads and schema-version-validates a [`MigrateManifest`] from disk.
pub fn load_migrate_manifest(path: &Path) -> Result<MigrateManifest, MigrateError> {
    let raw = fs::read(path)
        .map_err(|e| MigrateError::preflight(format!("read manifest '{}': {e}", path.display())))?;
    let manifest: MigrateManifest = serde_json::from_slice(&raw).map_err(|e| {
        MigrateError::preflight(format!("corrupt manifest '{}': {e}", path.display()))
    })?;
    if manifest.schema_version != MIGRATE_MANIFEST_SCHEMA_VERSION {
        return Err(MigrateError::preflight(format!(
            "unsupported manifest schema_version {} in '{}' (expected {MIGRATE_MANIFEST_SCHEMA_VERSION})",
            manifest.schema_version,
            path.display()
        )));
    }
    Ok(manifest)
}

/// Executes 1-command `imp state migrate --rollback` (`auto`, `source-resume`, `freeze-reverse`,
/// or offline `snapshot`).
pub fn run_state_rollback(
    source: &dyn MirrorEndpoint,
    target: Option<&dyn MirrorEndpoint>,
    opts: &MigrateRollbackOptions,
    hooks: &dyn MigrateHooks,
) -> Result<MigrateRollbackReport, MigrateError> {
    if !opts.confirmed {
        return Err(MigrateError::new(
            E_APPROVAL_REQUIRED,
            EXIT_AUTH,
            "imp state migrate --rollback is a OneWay action; pass --yes or confirm interactively",
        ));
    }
    let manifest_path = match opts.manifest_path.as_deref() {
        Some(p) => abs_path(p).map_err(MigrateError::preflight)?,
        None => resolve_latest_manifest_path(&opts.run_dir)?,
    };
    let backup_dir = manifest_path
        .parent()
        .ok_or_else(|| MigrateError::preflight("manifest path has no parent backup_dir"))?
        .to_path_buf();
    let mut manifest = load_migrate_manifest(&manifest_path)?;
    if matches!(
        manifest.phase,
        MigrationPhase::RolledBack | MigrationPhase::Aborted
    ) {
        return Err(MigrateError::new(
            E_ALREADY_ROLLED_BACK,
            EXIT_PREFLIGHT,
            format!(
                "manifest '{}' is already in terminal phase {:?}; refusing repeat rollback to protect live source",
                manifest_path.display(),
                manifest.phase
            ),
        ));
    }
    verify_config_and_env_backups(&backup_dir, &manifest)
        .map_err(|e| MigrateError::new(E_SNAPSHOT_INTEGRITY, EXIT_PREFLIGHT, e))?;
    let token = CoordinatorFenceToken::new(&manifest.coordinator_holder, &manifest.run_id);

    if opts.mode == MigrateRollbackMode::Snapshot {
        let artifact = manifest.snapshot.clone().ok_or_else(|| {
            MigrateError::new(
                E_SNAPSHOT_INTEGRITY,
                EXIT_PREFLIGHT,
                "manifest contains no Step 3 snapshot artifact for --mode=snapshot",
            )
        })?;
        let actual_sha = sha256_file(Path::new(&artifact.path))
            .map_err(|e| MigrateError::new(E_SNAPSHOT_INTEGRITY, EXIT_PREFLIGHT, e))?;
        if actual_sha != artifact.sha256 {
            return Err(MigrateError::new(
                E_SNAPSHOT_INTEGRITY,
                EXIT_PREFLIGHT,
                format!(
                    "snapshot '{}' sha256 mismatch (expected {}, got {actual_sha})",
                    artifact.path, artifact.sha256
                ),
            ));
        }
        manifest.phase = MigrationPhase::RollingBack;
        manifest.rollback_mode = Some(MigrateRollbackMode::Snapshot);
        persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks)
            .map_err(MigrateError::preflight)?;

        let _ = source
            .restore_snapshot(&backup_dir, &artifact)
            .map_err(|e| MigrateError::new(E_SNAPSHOT_INTEGRITY, EXIT_PREFLIGHT, e))?;
        let (config_restored, postgres_env_restored) =
            restore_config_and_env_backups(&backup_dir, &manifest)
                .map_err(|e| MigrateError::new(E_SNAPSHOT_INTEGRITY, EXIT_PREFLIGHT, e))?;
        let _ = source.clear_read_only_fence(&token);
        let live_res = commit_maintenance(
            source,
            &MaintenanceUpdate {
                mode: "live",
                reason: "state_migrate_snapshot_rollback",
                run_id: &manifest.run_id,
                target_uri_redacted: &manifest.target_uri_redacted,
                caller_principal: &opts.caller_principal,
                coordinator: None,
            },
        )
        .map_err(MigrateError::preflight)?;
        let _ = release_migrate_lease(
            source,
            &opts.caller_principal,
            &manifest.coordinator_holder,
            manifest.lease_fencing_token,
        );
        hooks
            .restart_services()
            .map_err(|e| MigrateError::new(E_READYZ_FAILED, EXIT_READYZ_FAILED, e))?;
        let restored_head = source
            .sync_meta()
            .map(|m| m.head_seq)
            .unwrap_or(live_res.head_seq);
        manifest.phase = MigrationPhase::RolledBack;
        persist_manifest_and_state(&opts.run_dir, &manifest_path, &mut manifest, hooks)
            .map_err(MigrateError::preflight)?;
        return Ok(MigrateRollbackReport {
            ok: true,
            run_id: manifest.run_id,
            requested_mode: MigrateRollbackMode::Snapshot,
            executed_mode: MigrateRollbackMode::Snapshot,
            manifest_path: manifest_path.to_string_lossy().into_owned(),
            restored_head_seq: restored_head,
            rollback_fence_seq: Some(artifact.fence_seq),
            parity_digest: manifest.parity_digest,
            postgres_env_restored,
            config_restored,
            warning: Some(format!(
                "snapshot rollback restored pre-cutover state at fence_seq={}; post-cutover writes after fence_seq are NOT included",
                artifact.fence_seq
            )),
        });
    }

    let target = target.ok_or_else(|| {
        MigrateError::preflight(format!(
            "--mode={:?} requires a reachable target endpoint (use --mode=snapshot if permanently unreachable)",
            opts.mode
        ))
    })?;
    ensure_distinct_endpoints(source, target)?;
    if !source
        .read_fence_state()
        .map_err(MigrateError::preflight)?
        .is_read_only_fenced()
    {
        return Err(MigrateError::new(
            E_ALREADY_ROLLED_BACK,
            EXIT_PREFLIGHT,
            format!(
                "source '{}' is no longer read_only_fenced; refusing --mode={:?} rollback to avoid overwriting live source writes",
                source.redacted_uri(),
                opts.mode
            ),
        ));
    }
    let promoted_seq = manifest.promoted_seq.ok_or_else(|| {
        MigrateError::preflight("manifest has no promoted_seq; cutover was never promoted")
    })?;
    let ctx = RollbackCtx {
        run_dir: &opts.run_dir,
        backup_dir: &backup_dir,
        manifest_path: &manifest_path,
        source,
        target,
        token: &token,
        caller_principal: &opts.caller_principal,
        hooks,
    };

    match opts.mode {
        MigrateRollbackMode::Auto => {
            let target_was_fenced = target
                .read_fence_state()
                .map_err(MigrateError::preflight)?
                .is_read_only_fenced();
            let target_head = target
                .engage_read_only_fence(&token, None)
                .map_err(MigrateError::preflight)?;
            if target_head == promoted_seq {
                finish_source_resume(&ctx, &mut manifest, MigrateRollbackMode::Auto)
            } else if target_head > promoted_seq {
                // Lift the temporary probe fence only if this call newly engaged it, so active
                // turns can commit clean parked checkpoints during `maintenance_drain` before
                // re-fencing at `rollback_fence_seq` without ever unfencing a retired target.
                if !target_was_fenced {
                    target
                        .clear_read_only_fence(&token)
                        .map_err(MigrateError::preflight)?;
                }
                execute_freeze_reverse(
                    &ctx,
                    &mut manifest,
                    MigrateRollbackMode::Auto,
                    opts.drain_timeout_secs,
                    opts.batch_size,
                )
            } else {
                if !target_was_fenced {
                    let _ = target.clear_read_only_fence(&token);
                }
                Err(MigrateError::preflight(format!(
                    "target.head_seq ({target_head}) is behind manifest.promoted_seq ({promoted_seq}); refusing rollback"
                )))
            }
        }
        MigrateRollbackMode::SourceResume => {
            let target_was_fenced = target
                .read_fence_state()
                .map_err(MigrateError::preflight)?
                .is_read_only_fenced();
            let target_head = target
                .engage_read_only_fence(&token, None)
                .map_err(MigrateError::preflight)?;
            if target_head != promoted_seq {
                if !target_was_fenced {
                    let _ = target.clear_read_only_fence(&token);
                }
                let fence_note = if target_was_fenced {
                    "pre-existing target fence preserved"
                } else {
                    "temporary target fence lifted"
                };
                return Err(MigrateError::new(
                    E_TARGET_ADVANCED_USE_FREEZE_REVERSE,
                    EXIT_PREFLIGHT,
                    format!(
                        "target.head_seq ({target_head}) != manifest.promoted_seq ({promoted_seq}); {fence_note} — use --mode=freeze-reverse"
                    ),
                ));
            }
            finish_source_resume(&ctx, &mut manifest, MigrateRollbackMode::SourceResume)
        }
        MigrateRollbackMode::FreezeReverse => execute_freeze_reverse(
            &ctx,
            &mut manifest,
            MigrateRollbackMode::FreezeReverse,
            opts.drain_timeout_secs,
            opts.batch_size,
        ),
        MigrateRollbackMode::Snapshot => unreachable!("handled above"),
    }
}
