//! Atomic, fail-closed SQLite -> PostgreSQL primary cutover and 1-command rollback
//! (both lossless `store/export`-backed `reverse` sync and verified `snapshot` restore).
//!
//! Works identically against a local managed `systemd --user` PostgreSQL service and
//! any arbitrary external `postgres://` endpoint. Keeps this crate 100% pure-Rust and
//! free of embedded SQLite by delegating WAL-safe backup and NDJSON import to the
//! standalone `impromptu-store` binary. Credentials are read strictly from a `0600`
//! (or `0400`) env file and never enter `argv`, `config.toml`, `manifest.json`, or logs.

use crate::config::{
    is_postgres_url, validate_scope, ChannelBindingMode, PostgresConfig, SslMode,
    ENV_POSTGRES_DIRECT_URL, ENV_POSTGRES_SCHEMA, ENV_POSTGRES_SCOPE, ENV_POSTGRES_URL,
};
use crate::mirror::{MirrorReport, DEFAULT_MIRROR_BATCH_SIZE, MAX_MIRROR_BATCH_SIZE};
use crate::schema::validate_pg_schema;
use crate::local_io::write_file_atomic_mode;
use impromptu_core::state::{
    epoch_now_ms, is_memory_target, is_remote_store_target, redact_store_uri,
    redact_uri_passwords_in_text, StoreBackendKind, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_SCOPE_ENV,
    STORE_AUTH_TOKEN_ENV, STORE_BACKEND_ENV_SCOPE, STORE_BACKEND_ENV_TARGET, STORE_BIN_ENV,
    STORE_LEGACY_CONFIG_ENV, STORE_PLUGIN_ROOTS_ENV, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use toml_edit::{value, DocumentMut, Item, Table};

pub const CUTOVER_MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const CUTOVER_MANIFEST_FILENAME: &str = "manifest.json";
pub const CUTOVER_CONFIG_BACKUP_FILENAME: &str = "config.toml.bak";
pub const CUTOVER_ENV_BACKUP_FILENAME: &str = "postgres.env.bak";
pub const CUTOVER_STORE_BACKUP_FILENAME: &str = "store.db.bak";
pub const CUTOVER_BLOBS_BACKUP_DIRNAME: &str = "blobs.bak";
pub const CUTOVER_MIRROR_REPORT_FILENAME: &str = "mirror_report.json";
pub const CUTOVER_IMPORT_REPORT_FILENAME: &str = "rollback_import_report.json";
pub const ENV_POSTGRES_STORE_BIN: &str = "IMP_POSTGRES_STORE_BIN";
pub const ENV_MIRROR_FROM_URL: &str = "IMP_MIRROR_FROM_URL";
pub const ENV_MIRROR_TO_URL: &str = "IMP_MIRROR_TO_URL";
pub const ENV_MIRROR_FROM_TOKEN: &str = "IMP_MIRROR_FROM_TOKEN";
pub const ENV_MIRROR_TO_TOKEN: &str = "IMP_MIRROR_TO_TOKEN";

const ALLOWED_ENV_KEYS: &[&str] = &[
    ENV_POSTGRES_URL,
    ENV_POSTGRES_DIRECT_URL,
    ENV_POSTGRES_STORE_BIN,
    ENV_POSTGRES_SCHEMA,
    ENV_POSTGRES_SCOPE,
];

const ALLOWED_MIRROR_ENV_KEYS: &[&str] = &[
    ENV_POSTGRES_URL,
    ENV_POSTGRES_DIRECT_URL,
    ENV_POSTGRES_STORE_BIN,
    ENV_POSTGRES_SCHEMA,
    ENV_POSTGRES_SCOPE,
    ENV_MIRROR_FROM_URL,
    ENV_MIRROR_TO_URL,
    ENV_MIRROR_FROM_TOKEN,
    ENV_MIRROR_TO_TOKEN,
];

pub(crate) const SCRUBBED_SESSION_ENV: &[&str] = &[
    STORE_SOCKET_ENV,
    STORE_SOCKET_BACKEND_ENV,
    STORE_AUTH_TOKEN_ENV,
    STORE_ADMIN_TOKEN_ENV,
    STORE_BACKEND_ENV_TARGET,
    STORE_BACKEND_ENV_SCOPE,
    "IMP_STORE_PATH",
    STORE_AUTH_SCOPE_ENV,
    STORE_PLUGIN_ROOTS_ENV,
    "IMP_CONFIG_PATH",
    STORE_LEGACY_CONFIG_ENV,
    "IMP_DIE_WITH_PARENT",
    "IMP_PARENT_AGENT_ID",
    "IMP_SPAWN_DEPTH",
    "IMP_SWARM_CONFIG",
];

const SCRUBBED_PG_ENV: &[&str] = &[
    ENV_POSTGRES_URL,
    ENV_POSTGRES_DIRECT_URL,
    ENV_POSTGRES_STORE_BIN,
    ENV_POSTGRES_SCHEMA,
    ENV_POSTGRES_SCOPE,
    "IMP_POSTGRES_DATABASE",
    "IMP_POSTGRES_TARGET",
    "DATABASE_URL",
];

const SOCKET_QUIESCE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CAPTURED_STDERR_CHARS: usize = 2_048;

/// Optional `[store.postgres]` knobs written into `config.toml` during cutover.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CutoverConfigPatch {
    pub schema: Option<String>,
    pub scope: Option<String>,
    pub sslmode: Option<String>,
    pub sslrootcert: Option<String>,
    pub channel_binding: Option<String>,
    pub statement_cache_capacity: Option<usize>,
    pub max_connections: Option<usize>,
    pub listen: Option<bool>,
    pub poll_ms: Option<u64>,
    /// Extra top-level TOML section names whose stale local `store_path` key
    /// should be removed when switching to PostgreSQL (prevents split-brain writes).
    pub strip_store_path_sections: Vec<String>,
}

/// Service stop/start lifecycle binding for cutover and rollback.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceLifecycle {
    /// Optional `systemd --user` unit for the Impromptu service.
    pub service_unit: Option<String>,
    /// Optional `systemd --user` unit for a local managed PostgreSQL server.
    pub pg_unit: Option<String>,
    /// Optional shell command executed before stopping (e.g. pause dispatch / drain).
    pub quiesce_cmd: Option<String>,
    /// Explicit shell command to stop the service (mutually exclusive with `service_unit`).
    pub stop_cmd: Option<String>,
    /// Explicit shell command to start the service (mutually exclusive with `service_unit`).
    pub start_cmd: Option<String>,
    /// Post-start verification command (required for online cutover).
    pub smoke_cmd: Option<String>,
    /// Skip service stop/start (caller already quiesced the service).
    pub offline: bool,
}

#[derive(Debug, Clone)]
enum ExecSpec {
    Systemctl { args: Vec<String> },
    Shell(String),
}

impl ExecSpec {
    fn command(&self) -> Command {
        match self {
            Self::Systemctl { args } => {
                let mut c = Command::new("systemctl");
                c.arg("--user").args(args);
                c
            }
            Self::Shell(script) => {
                let mut c = Command::new("bash");
                c.arg("-c").arg(script);
                c
            }
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Systemctl { args } => format!("systemctl --user {}", args.join(" ")),
            Self::Shell(s) => redact_uri_passwords_in_text(s),
        }
    }
}

fn validate_unit_name(label: &str, raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty()
        || t.starts_with('-')
        || !t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | ':'))
    {
        return Err(format!("invalid {label} systemd unit name '{raw}'"));
    }
    Ok(t.to_string())
}

fn resolve_stop_start(
    lc: &ServiceLifecycle,
    require_smoke: bool,
) -> Result<(Option<ExecSpec>, Option<ExecSpec>), String> {
    if lc.offline {
        if lc.service_unit.is_some() || lc.stop_cmd.is_some() || lc.start_cmd.is_some() {
            return Err(
                "--offline cannot be combined with --service-unit, --stop-cmd, or --start-cmd"
                    .into(),
            );
        }
        return Ok((None, None));
    }
    if require_smoke && lc.smoke_cmd.as_deref().is_none_or(|s| s.trim().is_empty()) {
        return Err(
            "online cutover requires --smoke-cmd (or pass --offline when managing service checks externally)"
                .into(),
        );
    }
    match (&lc.service_unit, &lc.stop_cmd, &lc.start_cmd) {
        (Some(unit), None, None) => {
            let u = validate_unit_name("--service-unit", unit)?;
            Ok((
                Some(ExecSpec::Systemctl {
                    args: vec!["stop".into(), u.clone()],
                }),
                Some(ExecSpec::Systemctl {
                    args: vec!["start".into(), u],
                }),
            ))
        }
        (None, Some(stop), Some(start)) if !stop.trim().is_empty() && !start.trim().is_empty() => {
            Ok((
                Some(ExecSpec::Shell(stop.clone())),
                Some(ExecSpec::Shell(start.clone())),
            ))
        }
        (Some(_), _, _) => {
            Err("--service-unit cannot be combined with --stop-cmd or --start-cmd".into())
        }
        _ => Err(
            "specify --service-unit <UNIT>, both --stop-cmd and --start-cmd, or --offline".into(),
        ),
    }
}

/// Options for [`run_cutover`].
#[derive(Debug, Clone)]
pub struct CutoverOptions {
    pub source_store: PathBuf,
    pub config_path: PathBuf,
    pub env_file: PathBuf,
    pub backup_dir: PathBuf,
    pub patch: CutoverConfigPatch,
    pub lifecycle: ServiceLifecycle,
    pub batch_size: usize,
    pub freeze_sqlite: bool,
    pub pg_store_bin: Option<PathBuf>,
    pub sqlite_store_bin: Option<PathBuf>,
}

/// Rollback strategy for [`run_rollback`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum RollbackMode {
    /// Lossless reverse export from PostgreSQL (`store/export` NDJSON + blobs)
    /// into a freshly verified SQLite database, preserving post-cutover writes.
    Reverse,
    /// Restore the exact SHA-256-verified pre-cutover `store.db.bak` + `blobs.bak`.
    Snapshot,
}

/// Options for [`run_rollback`].
#[derive(Debug, Clone)]
pub struct RollbackOptions {
    pub backup_dir: PathBuf,
    pub mode: RollbackMode,
    pub env_file: Option<PathBuf>,
    pub lifecycle: ServiceLifecycle,
    pub batch_size: usize,
    pub pg_store_bin: Option<PathBuf>,
    pub sqlite_store_bin: Option<PathBuf>,
}

/// Durable, secret-free metadata stored at `<backup_dir>/manifest.json` (`0600`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutoverManifest {
    pub schema_version: u32,
    pub status: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub source_store: String,
    pub source_store_mode: u32,
    pub config_path: String,
    pub config_sha256: String,
    pub env_file: String,
    pub target_redacted: String,
    pub pg_schema: Option<String>,
    pub pg_scope: Option<String>,
    pub backup_store_sha256: String,
    pub backup_store_bytes: u64,
    pub backup_store_uid: String,
    pub backup_head_seq: u64,
    pub backup_events_floor_seq: u64,
    pub backup_after_cursor: u64,
    pub backup_blobs_present: bool,
    pub backup_blob_count: u64,
    pub backup_blob_bytes: u64,
    pub sqlite_frozen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirrored_head_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_head_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Structured outcome of [`run_cutover`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutoverReport {
    pub ok: bool,
    pub status: String,
    pub backup_dir: String,
    pub target: String,
    pub backup_head_seq: u64,
    pub mirrored_head_seq: Option<u64>,
    pub parity_ok: bool,
    pub incremental: Option<bool>,
    pub mirrored_blobs: u64,
    pub sqlite_frozen: bool,
    pub rolled_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Structured outcome of [`run_rollback`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackReport {
    pub ok: bool,
    pub mode: RollbackMode,
    pub status: String,
    pub backup_dir: String,
    pub restored_store: String,
    pub restored_head_seq: u64,
    pub restored_blobs: u64,
    pub parity_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_prev_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BackupJson {
    store_uid: String,
    head_seq: u64,
    events_floor_seq: u64,
    after_cursor: u64,
    size_bytes: u64,
    sha256: String,
}

#[derive(Debug, Deserialize)]
struct ImportJson {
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

fn unquote_env_value(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return Ok(t[1..t.len() - 1].to_string());
    }
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let mut out = String::with_capacity(t.len() - 2);
        let mut chars = t[1..t.len() - 1].chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some(esc @ ('"' | '\\' | '$' | '`')) => out.push(esc),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => return Err("unterminated escape in env file".into()),
                }
            } else {
                out.push(c);
            }
        }
        return Ok(out);
    }
    if t.starts_with('\'') || t.starts_with('"') {
        return Err("unterminated quote in env file".into());
    }
    let mut out = String::with_capacity(t.len());
    let mut chars = t.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(next) => out.push(next),
                None => return Err("trailing backslash in env file".into()),
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

/// Validates that `path` is a non-symlink regular file with mode `0600` (or `0400`)
/// and parses allowlisted `IMP_POSTGRES_*` entries (systemd `EnvironmentFile=`
/// syntax, also tolerating legacy leading `export `). Never echoes secret values.
pub fn load_strict_postgres_env_file(path: &Path) -> Result<BTreeMap<String, String>, String> {
    load_strict_env_file_with_allowlist(path, ALLOWED_ENV_KEYS)
}

/// Validates that `path` is a non-symlink regular file with mode `0600` (or `0400`) and parses
/// allowlisted `IMP_POSTGRES_*` and `IMP_MIRROR_{FROM,TO}_{URL,TOKEN}` entries without ever
/// echoing secret values.
pub fn load_strict_mirror_env_file(path: &Path) -> Result<BTreeMap<String, String>, String> {
    load_strict_env_file_with_allowlist(path, ALLOWED_MIRROR_ENV_KEYS)
}

fn load_strict_env_file_with_allowlist(
    path: &Path,
    allowed_keys: &[&str],
) -> Result<BTreeMap<String, String>, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("cannot stat postgres env file '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "postgres env file '{}' must be a regular non-symlink file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 && mode != 0o400 {
            return Err(format!(
                "postgres env file '{}' has insecure mode {mode:04o} (expected 0600; run `chmod 0600`)",
                path.display()
            ));
        }
    }
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("cannot read postgres env file '{}': {e}", path.display()))?;
    let mut out = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let body = trimmed
            .strip_prefix("export ")
            .or_else(|| trimmed.strip_prefix("export\t"))
            .map_or(trimmed, str::trim_start);
        let Some((k, v)) = body.split_once('=') else {
            return Err(format!(
                "malformed entry in '{}' at line {} (expected KEY=VALUE; contents suppressed)",
                path.display(),
                idx + 1
            ));
        };
        let key = k.trim();
        if !allowed_keys.contains(&key) {
            continue;
        }
        let val = unquote_env_value(v).map_err(|reason| {
            format!(
                "invalid value for {key} in '{}' at line {}: {reason} (contents suppressed)",
                path.display(),
                idx + 1
            )
        })?;
        if !val.trim().is_empty() {
            out.insert(key.to_string(), val.trim().to_string());
        }
    }
    Ok(out)
}

fn contains_dsn_password(raw: &str) -> bool {
    raw.split_whitespace().any(|tok| {
        tok.split_once('=').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("password")
                && !v.trim_matches(|c| c == '\'' || c == '"').is_empty()
        })
    })
}

fn table_has_dsn_password(item: &Item) -> bool {
    if let Some(s) = item.as_str() {
        return contains_dsn_password(s);
    }
    if let Some(tbl) = item.as_table_like() {
        return tbl.iter().any(|(_, v)| table_has_dsn_password(v));
    }
    if let Some(arr) = item.as_array() {
        return arr
            .iter()
            .any(|v| v.as_str().is_some_and(contains_dsn_password));
    }
    false
}

/// Switches a TOML config string from SQLite to `[store] backend = "postgres"`
/// while preserving comments/formatting and failing closed on embedded passwords.
pub fn render_postgres_cutover_config(
    raw_toml: &str,
    patch: &CutoverConfigPatch,
) -> Result<String, String> {
    if redact_uri_passwords_in_text(raw_toml) != raw_toml {
        return Err(
            "config contains an embedded URI password; move credentials into the 0600 env file (contents suppressed)"
                .into(),
        );
    }
    if let Some(ref s) = patch.schema {
        validate_pg_schema(s)?;
    }
    if let Some(ref s) = patch.scope {
        let _ = validate_scope(s)?;
    }
    if let Some(ref m) = patch.sslmode {
        let _ = SslMode::parse(m)?;
    }
    if let Some(ref cb) = patch.channel_binding {
        let _ = ChannelBindingMode::parse(cb)?;
    }
    if let Some(0) = patch.max_connections {
        return Err("max_connections must be >= 1".into());
    }

    let mut doc: DocumentMut = raw_toml
        .parse()
        .map_err(|_| "failed to parse config TOML (contents suppressed)".to_string())?;
    if let Some(store_item) = doc.get("store") {
        if table_has_dsn_password(store_item) {
            return Err(
                "[store] contains an embedded DSN password; move credentials into the 0600 env file (contents suppressed)"
                    .into(),
            );
        }
    }

    let store_item = doc.entry("store").or_insert(Item::Table(Table::new()));
    let store_tbl = store_item
        .as_table_mut()
        .ok_or_else(|| "invalid [store] section: expected table".to_string())?;
    store_tbl["backend"] = value("postgres");
    if let Some(cur_path) = store_tbl.get("path").and_then(Item::as_str) {
        if !is_remote_store_target(cur_path) || is_memory_target(cur_path) {
            store_tbl.remove("path");
        }
    }

    let pg_item = store_tbl
        .entry("postgres")
        .or_insert(Item::Table(Table::new()));
    let pg_tbl = pg_item
        .as_table_mut()
        .ok_or_else(|| "invalid [store.postgres] section: expected table".to_string())?;
    if let Some(ref s) = patch.schema {
        pg_tbl["schema"] = value(s.trim());
    }
    if let Some(ref s) = patch.scope {
        pg_tbl["scope"] = value(s.trim());
    }
    if let Some(ref m) = patch.sslmode {
        pg_tbl["sslmode"] = value(m.trim());
    }
    if let Some(ref rc) = patch.sslrootcert {
        pg_tbl["sslrootcert"] = value(rc.trim());
    }
    if let Some(ref cb) = patch.channel_binding {
        pg_tbl["channel_binding"] = value(cb.trim());
    }
    if let Some(cap) = patch.statement_cache_capacity {
        pg_tbl["statement_cache_capacity"] = value(i64::try_from(cap).map_err(|e| e.to_string())?);
    }
    if let Some(mc) = patch.max_connections {
        pg_tbl["max_connections"] = value(i64::try_from(mc).map_err(|e| e.to_string())?);
    }
    if let Some(listen) = patch.listen {
        pg_tbl["listen"] = value(listen);
    }
    if let Some(poll) = patch.poll_ms {
        pg_tbl["poll_ms"] = value(i64::try_from(poll).map_err(|e| e.to_string())?);
    }

    for sec in &patch.strip_store_path_sections {
        let name = sec.trim();
        if name.is_empty() {
            continue;
        }
        if let Some(tbl) = doc.get_mut(name).and_then(Item::as_table_mut) {
            let drop_it = tbl
                .get("store_path")
                .and_then(Item::as_str)
                .is_some_and(|p| !is_remote_store_target(p));
            if drop_it {
                tbl.remove("store_path");
            }
        }
    }

    let rendered = doc.to_string();
    if redact_uri_passwords_in_text(&rendered) != rendered {
        return Err("rendered cutover config contains an embedded URI password".into());
    }
    Ok(rendered)
}

pub(crate) fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = fs::File::open(path).map_err(|e| format!("open '{}': {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("read '{}': {e}", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

pub(crate) fn create_dir_0700(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("create dir '{}': {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod 0700 '{}': {e}", path.display()))?;
    }
    Ok(())
}

pub(crate) fn set_file_mode(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("chmod {mode:04o} '{}': {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

pub(crate) fn read_file_mode(path: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o600)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        0o600
    }
}

pub(crate) fn copy_blobs_tree(src: &Path, dst: &Path) -> Result<(u64, u64), String> {
    create_dir_0700(dst)?;
    let mut count = 0u64;
    let mut bytes = 0u64;
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((sdir, ddir)) = stack.pop() {
        for entry in
            fs::read_dir(&sdir).map_err(|e| format!("read dir '{}': {e}", sdir.display()))?
        {
            let entry = entry.map_err(|e| format!("read dir entry '{}': {e}", sdir.display()))?;
            let sp = entry.path();
            let dp = ddir.join(entry.file_name());
            let meta =
                fs::symlink_metadata(&sp).map_err(|e| format!("stat '{}': {e}", sp.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to copy symlink in blobs directory: '{}'",
                    sp.display()
                ));
            } else if meta.is_dir() {
                create_dir_0700(&dp)?;
                stack.push((sp, dp));
            } else if meta.is_file() {
                let n = fs::copy(&sp, &dp).map_err(|e| {
                    format!("copy blob '{}' -> '{}': {e}", sp.display(), dp.display())
                })?;
                set_file_mode(&dp, 0o600)?;
                count += 1;
                bytes += n;
            }
        }
    }
    Ok((count, bytes))
}

fn move_path_or_copy(src: &Path, dst: &Path) -> Result<(), String> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let meta = fs::symlink_metadata(src).map_err(|e| format!("stat '{}': {e}", src.display()))?;
    if meta.is_dir() {
        copy_blobs_tree(src, dst)?;
        fs::remove_dir_all(src).map_err(|e| format!("remove '{}': {e}", src.display()))
    } else {
        fs::copy(src, dst)
            .map_err(|e| format!("copy '{}' -> '{}': {e}", src.display(), dst.display()))?;
        set_file_mode(dst, 0o600)?;
        fs::remove_file(src).map_err(|e| format!("remove '{}': {e}", src.display()))
    }
}

pub(crate) fn scrub_cmd_env(cmd: &mut Command, pg_env: Option<&BTreeMap<String, String>>) {
    for k in SCRUBBED_SESSION_ENV {
        cmd.env_remove(k);
    }
    for k in SCRUBBED_PG_ENV {
        cmd.env_remove(k);
    }
    cmd.env_remove(STORE_BIN_ENV);
    if let Some(env) = pg_env {
        for (k, v) in env {
            cmd.env(k, v);
        }
    }
}

pub(crate) fn truncate_redacted(bytes: &[u8]) -> String {
    let text = redact_uri_passwords_in_text(&String::from_utf8_lossy(bytes));
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_CAPTURED_STDERR_CHARS {
        return trimmed.to_string();
    }
    let skip = trimmed.chars().count() - MAX_CAPTURED_STDERR_CHARS;
    trimmed.chars().skip(skip).collect()
}

fn run_lifecycle_cmd(
    stage: &str,
    spec: &ExecSpec,
    pg_env: Option<&BTreeMap<String, String>>,
) -> Result<(), String> {
    let mut cmd = spec.command();
    scrub_cmd_env(&mut cmd, pg_env);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd
        .output()
        .map_err(|e| format!("{stage} failed to spawn '{}': {e}", spec.label()))?;
    if out.status.success() {
        return Ok(());
    }
    let detail = truncate_redacted(&out.stderr);
    let out_tail = if detail.is_empty() {
        truncate_redacted(&out.stdout)
    } else {
        detail
    };
    Err(format!(
        "{stage} command failed ({}): {out_tail}",
        out.status
    ))
}

pub(crate) fn resolve_sqlite_bin(explicit: Option<&Path>, cfg_path: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!("sqlite store binary not found: '{}'", p.display()));
    }
    if let Some((p, _)) =
        crate::local_io::resolve_store_plugin_cmd(&StoreBackendKind::Sqlite, None, cfg_path)?
            .filter(|(p, args)| args.is_empty() && p.is_file())
    {
        return Ok(p);
    }
    if let Some(home) = std::env::var_os("HOME") {
        let cargo_bin = PathBuf::from(home).join(".cargo/bin/impromptu-store");
        if cargo_bin.is_file() {
            return Ok(cargo_bin);
        }
    }
    Err(
        "cannot locate impromptu-store binary (pass --sqlite-store-bin or set IMP_STORE_BIN)"
            .into(),
    )
}

fn resolve_pg_bin(
    explicit: Option<&Path>,
    pg_env: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!(
            "postgres store binary not found: '{}'",
            p.display()
        ));
    }
    if let Some(raw) = pg_env.get(ENV_POSTGRES_STORE_BIN) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Ok(p);
        }
        return Err(format!(
            "{ENV_POSTGRES_STORE_BIN} binary not found: '{}'",
            p.display()
        ));
    }
    if let Ok(cur) = std::env::current_exe() {
        if cur.is_file() {
            return Ok(cur);
        }
    }
    Err("cannot locate impromptu-postgres-store binary (pass --pg-store-bin)".into())
}

#[cfg(unix)]
fn shared_store_socket_path(source_store: &Path) -> PathBuf {
    impromptu_core::state::resolve_shared_store_socket_path_with(
        source_store,
        |dir| fs::canonicalize(dir).ok(),
        std::env::temp_dir,
    )
}

fn wait_sqlite_socket_quiesced(source_store: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let sock = shared_store_socket_path(source_store);
        let deadline = Instant::now() + SOCKET_QUIESCE_TIMEOUT;
        while sock.exists() && std::os::unix::net::UnixStream::connect(&sock).is_ok() {
            if Instant::now() >= deadline {
                return Err(format!(
                    "SQLite shared store socket '{}' is still accepting connections after stop",
                    sock.display()
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    #[cfg(not(unix))]
    let _ = source_store;
    Ok(())
}

fn write_manifest(backup_dir: &Path, manifest: &CutoverManifest) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| format!("serialize cutover manifest: {e}"))?;
    write_file_atomic_mode(&backup_dir.join(CUTOVER_MANIFEST_FILENAME), &bytes, true)
}

pub(crate) fn abs_path(p: &Path) -> Result<PathBuf, String> {
    if p.is_absolute() {
        Ok(p.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(p))
            .map_err(|e| format!("resolve cwd for '{}': {e}", p.display()))
    }
}

fn validate_mirror_parity(report: &MirrorReport, backup: &BackupJson) -> Result<(), String> {
    if !report.parity_ok {
        return Err("final mirror reported parity_ok=false".into());
    }
    if !report.include_blobs {
        return Err("final mirror did not run with include_blobs=true".into());
    }
    if report.events_seq != report.source_events_seq {
        return Err(format!(
            "final mirror head_seq mismatch: target={} source={}",
            report.events_seq, report.source_events_seq
        ));
    }
    if report.events_seq != backup.head_seq {
        return Err(format!(
            "SQLite head_seq drifted between backup ({}) and final mirror ({})",
            backup.head_seq, report.events_seq
        ));
    }
    if report.events_floor_seq != report.source_events_floor_seq
        || report.events_floor_seq != backup.events_floor_seq
    {
        return Err(format!(
            "events_floor_seq mismatch: backup={} source={} target={}",
            backup.events_floor_seq, report.source_events_floor_seq, report.events_floor_seq
        ));
    }
    if report.after_cursor != report.source_after_cursor
        || report.after_cursor != backup.after_cursor
    {
        return Err(format!(
            "after_cursor mismatch: backup={} source={} target={}",
            backup.after_cursor, report.source_after_cursor, report.after_cursor
        ));
    }
    if report.mirrored_blobs != report.source_blobs {
        return Err(format!(
            "blob count mismatch: target={} source={}",
            report.mirrored_blobs, report.source_blobs
        ));
    }
    if let Some(bad) = report.tables.iter().find(|t| !t.in_parity) {
        return Err(format!("ORM table '{}' failed parity check", bad.table));
    }
    Ok(())
}

fn restore_config_from_backup(
    backup_dir: &Path,
    expected_sha: &str,
    config_path: &Path,
) -> Result<(), String> {
    let bak = backup_dir.join(CUTOVER_CONFIG_BACKUP_FILENAME);
    let got = sha256_file(&bak)?;
    if !got.eq_ignore_ascii_case(expected_sha) {
        return Err(format!(
            "config backup '{}' sha256 mismatch: expected {expected_sha}, got {got}",
            bak.display()
        ));
    }
    let bytes = fs::read(&bak).map_err(|e| format!("read '{}': {e}", bak.display()))?;
    write_file_atomic_mode(config_path, &bytes, true)
}

fn effective_batch_size(n: usize) -> usize {
    if n == 0 {
        DEFAULT_MIRROR_BATCH_SIZE
    } else {
        n.min(MAX_MIRROR_BATCH_SIZE)
    }
}

/// Executes the atomic, fail-closed SQLite -> PostgreSQL primary cutover workflow.
pub fn run_cutover(opts: &CutoverOptions) -> Result<CutoverReport, String> {
    let (stop_spec, start_spec) = resolve_stop_start(&opts.lifecycle, true)?;
    let pg_unit = opts
        .lifecycle
        .pg_unit
        .as_deref()
        .map(|u| validate_unit_name("--pg-unit", u))
        .transpose()?;
    let source_store = abs_path(&opts.source_store)?;
    let config_path = abs_path(&opts.config_path)?;
    let env_file = abs_path(&opts.env_file)?;
    let backup_dir = abs_path(&opts.backup_dir)?;

    let src_raw = source_store.to_string_lossy();
    if is_remote_store_target(&src_raw) || !source_store.is_file() {
        return Err(format!(
            "--source-store must be an existing local SQLite file: '{}'",
            redact_store_uri(&src_raw)
        ));
    }
    if !config_path.is_file() {
        return Err(format!("--config not found: '{}'", config_path.display()));
    }
    if backup_dir.join(CUTOVER_MANIFEST_FILENAME).exists() {
        return Err(format!(
            "backup dir '{}' already contains {CUTOVER_MANIFEST_FILENAME} (refusing to overwrite an existing snapshot)",
            backup_dir.display()
        ));
    }

    let pg_env = load_strict_postgres_env_file(&env_file)?;
    let pg_url = pg_env.get(ENV_POSTGRES_URL).ok_or_else(|| {
        format!(
            "postgres env file '{}' is missing {ENV_POSTGRES_URL}",
            env_file.display()
        )
    })?;
    if !is_postgres_url(pg_url) {
        return Err(format!(
            "{ENV_POSTGRES_URL} in '{}' must start with postgres:// or postgresql://",
            env_file.display()
        ));
    }
    let parsed_pg = PostgresConfig::parse(pg_url).map_err(|e| redact_uri_passwords_in_text(&e))?;
    if let Some(du) = pg_env.get(ENV_POSTGRES_DIRECT_URL) {
        let _ = PostgresConfig::parse(du).map_err(|e| redact_uri_passwords_in_text(&e))?;
    }
    let target_redacted = redact_store_uri(pg_url);
    let _ = parsed_pg;

    let orig_cfg_raw = fs::read_to_string(&config_path)
        .map_err(|e| format!("read config '{}': {e}", config_path.display()))?;
    let next_cfg_raw = render_postgres_cutover_config(&orig_cfg_raw, &opts.patch)?;
    let sqlite_bin = resolve_sqlite_bin(opts.sqlite_store_bin.as_deref(), Some(&config_path))?;
    let pg_bin = resolve_pg_bin(opts.pg_store_bin.as_deref(), &pg_env)?;
    let batch_size = effective_batch_size(opts.batch_size);

    if let Some(ref unit) = pg_unit {
        run_lifecycle_cmd(
            "pg_unit_start",
            &ExecSpec::Systemctl {
                args: vec!["start".into(), unit.clone()],
            },
            None,
        )?;
        run_lifecycle_cmd(
            "pg_unit_check",
            &ExecSpec::Systemctl {
                args: vec!["is-active".into(), "--quiet".into(), unit.clone()],
            },
            None,
        )?;
    }
    if let Some(ref q) = opts.lifecycle.quiesce_cmd {
        if !q.trim().is_empty() {
            run_lifecycle_cmd("quiesce", &ExecSpec::Shell(q.clone()), None)?;
        }
    }

    let mut service_stopped = false;
    if let Some(ref stop) = stop_spec {
        run_lifecycle_cmd("stop", stop, None)?;
        service_stopped = true;
    }

    let orig_store_mode = read_file_mode(&source_store);
    let mut manifest: Option<CutoverManifest> = None;
    let mut config_switched = false;
    let mut sqlite_frozen = false;
    let mut pg_start_attempted = false;
    let mut backup_head_seq = 0u64;
    let mut mirrored_head_seq = None;
    let mut parity_ok = false;
    let mut incremental = None;
    let mut mirrored_blobs = 0u64;

    let step_res: Result<(), (&'static str, String)> = (|| {
        wait_sqlite_socket_quiesced(&source_store).map_err(|e| ("quiesce_socket", e))?;

        create_dir_0700(&backup_dir).map_err(|e| ("backup", e))?;
        let cfg_bak = backup_dir.join(CUTOVER_CONFIG_BACKUP_FILENAME);
        write_file_atomic_mode(&cfg_bak, orig_cfg_raw.as_bytes(), true)
            .map_err(|e| ("backup", e))?;
        let config_sha256 = sha256_file(&cfg_bak).map_err(|e| ("backup", e))?;

        let store_bak = backup_dir.join(CUTOVER_STORE_BACKUP_FILENAME);
        let mut bcmd = Command::new(&sqlite_bin);
        scrub_cmd_env(&mut bcmd, None);
        bcmd.args(["backup", "--source"])
            .arg(&source_store)
            .arg("--dest")
            .arg(&store_bak)
            .arg("--json")
            .stdin(Stdio::null());
        let bout = bcmd
            .output()
            .map_err(|e| ("backup", format!("spawn '{}': {e}", sqlite_bin.display())))?;
        if !bout.status.success() {
            return Err((
                "backup",
                format!(
                    "sqlite backup failed ({}): {}",
                    bout.status,
                    truncate_redacted(&bout.stderr)
                ),
            ));
        }
        let backup: BackupJson = serde_json::from_slice(&bout.stdout)
            .map_err(|e| ("backup", format!("parse sqlite backup JSON: {e}")))?;
        backup_head_seq = backup.head_seq;

        let src_blobs = source_store
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("blobs");
        let (blobs_present, blob_count, blob_bytes) = if src_blobs.is_dir() {
            let (c, b) =
                copy_blobs_tree(&src_blobs, &backup_dir.join(CUTOVER_BLOBS_BACKUP_DIRNAME))
                    .map_err(|e| ("backup", e))?;
            (true, c, b)
        } else {
            (false, 0, 0)
        };

        let now = epoch_now_ms();
        let m = CutoverManifest {
            schema_version: CUTOVER_MANIFEST_SCHEMA_VERSION,
            status: "in_progress".into(),
            created_at_ms: now,
            updated_at_ms: now,
            source_store: source_store.display().to_string(),
            source_store_mode: orig_store_mode,
            config_path: config_path.display().to_string(),
            config_sha256,
            env_file: env_file.display().to_string(),
            target_redacted: target_redacted.clone(),
            pg_schema: opts.patch.schema.clone(),
            pg_scope: opts.patch.scope.clone(),
            backup_store_sha256: backup.sha256.clone(),
            backup_store_bytes: backup.size_bytes,
            backup_store_uid: backup.store_uid.clone(),
            backup_head_seq: backup.head_seq,
            backup_events_floor_seq: backup.events_floor_seq,
            backup_after_cursor: backup.after_cursor,
            backup_blobs_present: blobs_present,
            backup_blob_count: blob_count,
            backup_blob_bytes: blob_bytes,
            sqlite_frozen: false,
            mirrored_head_seq: None,
            rollback_head_seq: None,
            last_error: None,
        };
        write_manifest(&backup_dir, &m).map_err(|e| ("backup", e))?;
        manifest = Some(m);

        // Final incremental + --include-blobs mirror against the staged candidate
        // config so new [store.postgres] TLS/pooler knobs apply before switching live.
        let candidate_cfg = backup_dir.join("config.toml.candidate");
        write_file_atomic_mode(&candidate_cfg, next_cfg_raw.as_bytes(), true)
            .map_err(|e| ("mirror", e))?;
        let mut mcmd = Command::new(&pg_bin);
        scrub_cmd_env(&mut mcmd, Some(&pg_env));
        mcmd.env(STORE_BIN_ENV, &sqlite_bin)
            .arg("--config")
            .arg(&candidate_cfg)
            .args(["mirror", "--source-store"])
            .arg(&source_store)
            .args([
                "--batch-size",
                &batch_size.to_string(),
                "--include-blobs",
                "--json",
            ]);
        if let Some(ref s) = opts.patch.schema {
            mcmd.args(["--schema", s]);
        }
        if let Some(ref s) = opts.patch.scope {
            mcmd.args(["--scope", s]);
        }
        mcmd.stdin(Stdio::null());
        let mout = mcmd
            .output()
            .map_err(|e| ("mirror", format!("spawn '{}': {e}", pg_bin.display())))?;
        if !mout.stdout.is_empty() {
            let scrubbed = redact_uri_passwords_in_text(&String::from_utf8_lossy(&mout.stdout));
            let _ = write_file_atomic_mode(
                &backup_dir.join(CUTOVER_MIRROR_REPORT_FILENAME),
                scrubbed.as_bytes(),
                true,
            );
        }
        let mrep: MirrorReport = serde_json::from_slice(&mout.stdout).map_err(|e| {
            (
                "mirror",
                format!(
                    "mirror failed ({}, json err: {e}): {}",
                    mout.status,
                    truncate_redacted(&mout.stderr)
                ),
            )
        })?;
        mirrored_head_seq = Some(mrep.events_seq);
        incremental = Some(mrep.incremental);
        mirrored_blobs = mrep.mirrored_blobs;
        if let Some(ref mut m) = manifest {
            m.pg_schema = Some(mrep.schema.clone());
            m.pg_scope = Some(mrep.scope.clone());
            m.mirrored_head_seq = Some(mrep.events_seq);
        }
        if !mout.status.success() {
            let reason = validate_mirror_parity(&mrep, &backup)
                .err()
                .unwrap_or_else(|| {
                    format!(
                        "mirror exited {}: {}",
                        mout.status,
                        truncate_redacted(&mout.stderr)
                    )
                });
            return Err(("mirror", reason));
        }
        validate_mirror_parity(&mrep, &backup).map_err(|e| ("mirror_parity", e))?;
        parity_ok = true;

        // Atomic config switch + freeze SQLite store against split-brain writes.
        write_file_atomic_mode(&config_path, next_cfg_raw.as_bytes(), true)
            .map_err(|e| ("config_switch", e))?;
        config_switched = true;
        if opts.freeze_sqlite {
            set_file_mode(&source_store, 0o400).map_err(|e| ("freeze_sqlite", e))?;
            sqlite_frozen = true;
        }

        if let Some(ref start) = start_spec {
            pg_start_attempted = true;
            run_lifecycle_cmd("start", start, Some(&pg_env)).map_err(|e| ("start", e))?;
        }
        if let Some(ref smoke) = opts.lifecycle.smoke_cmd {
            if !smoke.trim().is_empty() {
                run_lifecycle_cmd("smoke", &ExecSpec::Shell(smoke.clone()), Some(&pg_env))
                    .map_err(|e| ("smoke", e))?;
            }
        }
        Ok(())
    })();

    match step_res {
        Ok(()) => {
            if let Some(ref mut m) = manifest {
                m.status = "completed".into();
                m.updated_at_ms = epoch_now_ms();
                m.sqlite_frozen = sqlite_frozen;
                write_manifest(&backup_dir, m)?;
            }
            Ok(CutoverReport {
                ok: true,
                status: "completed".into(),
                backup_dir: backup_dir.display().to_string(),
                target: target_redacted,
                backup_head_seq,
                mirrored_head_seq,
                parity_ok,
                incremental,
                mirrored_blobs,
                sqlite_frozen,
                rolled_back: false,
                failure_stage: None,
                error: None,
            })
        }
        Err((stage, raw_err)) => {
            let mut errs = vec![redact_uri_passwords_in_text(&raw_err)];
            let mut rb_ok = true;
            if pg_start_attempted {
                if let Some(ref stop) = stop_spec {
                    if let Err(e) = run_lifecycle_cmd("rollback_stop", stop, Some(&pg_env)) {
                        errs.push(format!("rollback stop warning: {e}"));
                    }
                }
            }
            if sqlite_frozen {
                match set_file_mode(&source_store, orig_store_mode | 0o600) {
                    Ok(()) => sqlite_frozen = false,
                    Err(e) => {
                        rb_ok = false;
                        errs.push(format!("rollback unfreeze failed: {e}"));
                    }
                }
            }
            if config_switched {
                let restore_res = match manifest.as_ref() {
                    Some(m) => {
                        restore_config_from_backup(&backup_dir, &m.config_sha256, &config_path)
                    }
                    None => write_file_atomic_mode(&config_path, orig_cfg_raw.as_bytes(), true),
                };
                if let Err(e) = restore_res {
                    rb_ok = false;
                    errs.push(format!("rollback config restore failed: {e}"));
                }
            }
            if service_stopped && rb_ok {
                if let Some(ref start) = start_spec {
                    if let Err(e) = run_lifecycle_cmd("rollback_start", start, None) {
                        rb_ok = false;
                        errs.push(format!("rollback sqlite start failed: {e}"));
                    }
                }
            }
            let status = if rb_ok {
                "rolled_back"
            } else {
                "rollback_failed"
            }
            .to_string();
            let combined = redact_uri_passwords_in_text(&errs.join("; "));
            if let Some(ref mut m) = manifest {
                m.status = status.clone();
                m.updated_at_ms = epoch_now_ms();
                m.sqlite_frozen = sqlite_frozen;
                m.last_error = Some(combined.clone());
                let _ = write_manifest(&backup_dir, m);
            }
            Ok(CutoverReport {
                ok: false,
                status,
                backup_dir: backup_dir.display().to_string(),
                target: target_redacted,
                backup_head_seq,
                mirrored_head_seq,
                parity_ok,
                incremental,
                mirrored_blobs,
                sqlite_frozen,
                rolled_back: rb_ok,
                failure_stage: Some(stage.to_string()),
                error: Some(combined),
            })
        }
    }
}

fn run_reverse_export_import(
    pg_bin: &Path,
    sqlite_bin: &Path,
    pg_env: &BTreeMap<String, String>,
    manifest: &CutoverManifest,
    stage_db: &Path,
    backup_dir: &Path,
    batch_size: usize,
) -> Result<ImportJson, String> {
    let mut ecmd = Command::new(pg_bin);
    scrub_cmd_env(&mut ecmd, Some(pg_env));
    let cfg_path = Path::new(&manifest.config_path);
    if cfg_path.is_file() {
        ecmd.arg("--config").arg(cfg_path);
    }
    ecmd.args([
        "export-ndjson",
        "--batch-size",
        &batch_size.to_string(),
        "--include-blobs",
    ]);
    if let Some(ref s) = manifest.pg_schema {
        ecmd.args(["--schema", s]);
    }
    if let Some(ref s) = manifest.pg_scope {
        ecmd.args(["--scope", s]);
    }
    ecmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut exp = ecmd
        .spawn()
        .map_err(|e| format!("spawn '{}' export-ndjson: {e}", pg_bin.display()))?;
    let exp_stdout = exp
        .stdout
        .take()
        .ok_or_else(|| "missing export-ndjson stdout pipe".to_string())?;
    let mut exp_stderr = exp.stderr.take();
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = exp_stderr {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let mut icmd = Command::new(sqlite_bin);
    scrub_cmd_env(&mut icmd, None);
    icmd.args(["import-ndjson", "--dest"])
        .arg(stage_db)
        .args(["--include-blobs", "--json"])
        .stdin(Stdio::from(exp_stdout))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let imp_out = match icmd.output() {
        Ok(o) => o,
        Err(e) => {
            let _ = exp.kill();
            let _ = exp.wait();
            let _ = stderr_thread.join();
            return Err(format!(
                "spawn '{}' import-ndjson: {e}",
                sqlite_bin.display()
            ));
        }
    };
    let exp_status = exp.wait().map_err(|e| format!("wait export-ndjson: {e}"))?;
    let exp_err_bytes = stderr_thread.join().unwrap_or_default();

    if !imp_out.stdout.is_empty() {
        let scrubbed = redact_uri_passwords_in_text(&String::from_utf8_lossy(&imp_out.stdout));
        let _ = write_file_atomic_mode(
            &backup_dir.join(CUTOVER_IMPORT_REPORT_FILENAME),
            scrubbed.as_bytes(),
            true,
        );
    }
    if !exp_status.success() {
        return Err(format!(
            "postgres export-ndjson failed ({exp_status}): {}",
            truncate_redacted(&exp_err_bytes)
        ));
    }
    if !imp_out.status.success() {
        return Err(format!(
            "sqlite import-ndjson failed ({}): {}",
            imp_out.status,
            truncate_redacted(&imp_out.stderr)
        ));
    }
    let rep: ImportJson = serde_json::from_slice(&imp_out.stdout)
        .map_err(|e| format!("parse sqlite import-ndjson JSON: {e}"))?;
    if !rep.parity_ok
        || rep.head_seq != rep.source_head_seq
        || rep.events_floor_seq != rep.source_events_floor_seq
        || rep.after_cursor != rep.source_after_cursor
        || rep.imported_blobs != rep.source_blobs
    {
        return Err(format!(
            "reverse import parity failed: parity_ok={} head_seq={}/{} floor={}/{} after={}/{} blobs={}/{}",
            rep.parity_ok,
            rep.head_seq,
            rep.source_head_seq,
            rep.events_floor_seq,
            rep.source_events_floor_seq,
            rep.after_cursor,
            rep.source_after_cursor,
            rep.imported_blobs,
            rep.source_blobs
        ));
    }
    if rep.head_seq < manifest.backup_head_seq {
        return Err(format!(
            "reverse import head_seq ({}) is behind pre-cutover backup head_seq ({})",
            rep.head_seq, manifest.backup_head_seq
        ));
    }
    Ok(rep)
}

/// Atomically copies a strict non-symlink regular `0600`/`0400` `postgres.env` file into
/// `<backup_dir>/postgres.env.bak` at mode `0600` (`fsync`) and returns its lowercase SHA-256 hex.
pub fn backup_postgres_env_file(env_path: &Path, backup_dir: &Path) -> Result<String, String> {
    let _ = load_strict_mirror_env_file(env_path)?;
    let bytes = fs::read(env_path)
        .map_err(|e| format!("cannot read postgres env file '{}': {e}", env_path.display()))?;
    create_dir_0700(backup_dir)?;
    let dst = backup_dir.join(CUTOVER_ENV_BACKUP_FILENAME);
    write_file_atomic_mode(&dst, &bytes, true)?;
    let expected = hex::encode(Sha256::digest(&bytes));
    let actual = sha256_file(&dst)?;
    if actual != expected {
        return Err(format!(
            "postgres.env.bak sha256 mismatch (expected {expected}, got {actual})"
        ));
    }
    Ok(actual)
}

/// Verifies `<backup_dir>/postgres.env.bak` against `expected_sha256` and atomically restores it
/// to `dest_env_path` at strict mode `0600` (`fsync`).
pub fn restore_postgres_env_file(
    backup_dir: &Path,
    dest_env_path: &Path,
    expected_sha256: &str,
) -> Result<(), String> {
    let bak = backup_dir.join(CUTOVER_ENV_BACKUP_FILENAME);
    let _ = load_strict_mirror_env_file(&bak)?;
    let actual = sha256_file(&bak)?;
    if actual != expected_sha256 {
        return Err(format!(
            "postgres.env.bak integrity mismatch at '{}' (expected {expected_sha256}, got {actual})",
            bak.display()
        ));
    }
    let bytes =
        fs::read(&bak).map_err(|e| format!("cannot read '{}': {e}", bak.display()))?;
    write_file_atomic_mode(dest_env_path, &bytes, true)
}

/// Updates `[store]` in `config.toml` to bind the active target to a password-free remote
/// `https://` (or loopback `http://`) endpoint for cross-instance cutover, rejecting embedded
/// credentials fail-closed.
pub fn render_remote_target_cutover_config(
    existing_toml: &str,
    target_url: &str,
) -> Result<String, String> {
    crate::mirror::validate_argv_url_no_password("--to", target_url, ENV_MIRROR_TO_TOKEN)?;
    let mut doc: DocumentMut = existing_toml
        .parse()
        .map_err(|e| format!("invalid config.toml: {e}"))?;
    if !doc.contains_key("store") || !doc["store"].is_table() {
        doc["store"] = Item::Table(Table::new());
    }
    let store_tbl = doc["store"]
        .as_table_mut()
        .ok_or_else(|| "[store] must be a TOML table".to_string())?;
    store_tbl.insert("target", value(target_url.trim()));
    Ok(doc.to_string())
}

/// Updates `[store]` in `config.toml` to bind the active backend to a local SQLite `store.db`
/// path for a `BackendSwap` cutover targeting `sqlite://`, rejecting embedded DSN passwords.
pub fn render_sqlite_cutover_config(raw_toml: &str, sqlite_path: &Path) -> Result<String, String> {
    if redact_uri_passwords_in_text(raw_toml) != raw_toml {
        return Err(
            "config contains an embedded URI password; move credentials into the 0600 env file (contents suppressed)"
                .into(),
        );
    }
    let abs = abs_path(sqlite_path)?;
    let mut doc: DocumentMut = raw_toml
        .parse()
        .map_err(|_| "failed to parse config TOML (contents suppressed)".to_string())?;
    let store_item = doc.entry("store").or_insert(Item::Table(Table::new()));
    let store_tbl = store_item
        .as_table_mut()
        .ok_or_else(|| "invalid [store] section: expected table".to_string())?;
    store_tbl["backend"] = value("sqlite");
    store_tbl["path"] = value(abs.to_string_lossy().into_owned());
    store_tbl.remove("target");
    Ok(doc.to_string())
}

pub(crate) fn swap_staged_sqlite_into_place(
    source_store: &Path,
    stage_dir: &Path,
    stage_db: &Path,
    archive_dir: &Path,
    restore_mode: u32,
) -> Result<bool, String> {
    let store_dir = source_store
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut archived_any = false;
    let base_name = source_store
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid store filename '{}'", source_store.display()))?;
    for suffix in ["", "-wal", "-shm"] {
        let cur = store_dir.join(format!("{base_name}{suffix}"));
        if cur.exists() {
            if !archived_any {
                create_dir_0700(archive_dir)?;
                archived_any = true;
            }
            move_path_or_copy(&cur, &archive_dir.join(format!("{base_name}{suffix}")))?;
        }
    }
    let cur_blobs = store_dir.join("blobs");
    if cur_blobs.exists() {
        if !archived_any {
            create_dir_0700(archive_dir)?;
            archived_any = true;
        }
        move_path_or_copy(&cur_blobs, &archive_dir.join("blobs"))?;
    }
    set_file_mode(stage_db, restore_mode | 0o600)?;
    fs::rename(stage_db, source_store).map_err(|e| {
        format!(
            "rename staged store '{}' -> '{}': {e}",
            stage_db.display(),
            source_store.display()
        )
    })?;
    let stage_blobs = stage_dir.join("blobs");
    if stage_blobs.is_dir() {
        fs::rename(&stage_blobs, &cur_blobs).map_err(|e| {
            format!(
                "rename staged blobs '{}' -> '{}': {e}",
                stage_blobs.display(),
                cur_blobs.display()
            )
        })?;
    }
    Ok(archived_any)
}

/// Rolls a cut-over deployment back to SQLite in one command (`reverse` or `snapshot`),
/// preserving the original `store.db.bak` untouched.
pub fn run_rollback(opts: &RollbackOptions) -> Result<RollbackReport, String> {
    let (stop_spec, start_spec) = resolve_stop_start(&opts.lifecycle, false)?;
    let backup_dir = abs_path(&opts.backup_dir)?;
    let manifest_path = backup_dir.join(CUTOVER_MANIFEST_FILENAME);
    let mraw = fs::read(&manifest_path)
        .map_err(|e| format!("read cutover manifest '{}': {e}", manifest_path.display()))?;
    let mut manifest: CutoverManifest = serde_json::from_slice(&mraw)
        .map_err(|e| format!("parse cutover manifest '{}': {e}", manifest_path.display()))?;
    if manifest.schema_version != CUTOVER_MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported cutover manifest schema_version {}",
            manifest.schema_version
        ));
    }

    let source_store = PathBuf::from(&manifest.source_store);
    let config_path = PathBuf::from(&manifest.config_path);
    let cfg_bak = backup_dir.join(CUTOVER_CONFIG_BACKUP_FILENAME);
    let cfg_sha = sha256_file(&cfg_bak)?;
    if !cfg_sha.eq_ignore_ascii_case(&manifest.config_sha256) {
        return Err(format!(
            "config backup '{}' sha256 mismatch",
            cfg_bak.display()
        ));
    }

    let env_path = opts
        .env_file
        .clone()
        .unwrap_or_else(|| PathBuf::from(&manifest.env_file));
    let pg_env = match opts.mode {
        RollbackMode::Reverse => Some(load_strict_postgres_env_file(&env_path)?),
        RollbackMode::Snapshot => {
            let store_bak = backup_dir.join(CUTOVER_STORE_BACKUP_FILENAME);
            let got = sha256_file(&store_bak)?;
            if !got.eq_ignore_ascii_case(&manifest.backup_store_sha256) {
                return Err(format!(
                    "store backup '{}' sha256 mismatch: expected {}, got {got}",
                    store_bak.display(),
                    manifest.backup_store_sha256
                ));
            }
            load_strict_postgres_env_file(&env_path).ok()
        }
    };

    let reverse_bins = if opts.mode == RollbackMode::Reverse {
        let env = pg_env
            .as_ref()
            .ok_or_else(|| "reverse rollback requires loaded postgres env".to_string())?;
        let sq = resolve_sqlite_bin(opts.sqlite_store_bin.as_deref(), Some(&config_path))?;
        let pg = resolve_pg_bin(opts.pg_store_bin.as_deref(), env)?;
        Some((pg, sq))
    } else {
        None
    };

    let mut service_stopped = false;
    if let Some(ref stop) = stop_spec {
        run_lifecycle_cmd("rollback_stop", stop, pg_env.as_ref())?;
        service_stopped = true;
    }

    let store_dir = source_store
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stamp = format!("{}.{}", std::process::id(), epoch_now_ms());
    let stage_dir = store_dir.join(format!(".pg-rollback-stage.{stamp}"));
    let stage_db = stage_dir.join("store.db");
    let batch_size = effective_batch_size(opts.batch_size);

    let staged = (|| -> Result<(u64, u64), String> {
        create_dir_0700(&stage_dir)?;
        match opts.mode {
            RollbackMode::Reverse => {
                let (pg_bin, sq_bin) = reverse_bins
                    .as_ref()
                    .ok_or_else(|| "missing reverse rollback binaries".to_string())?;
                let env = pg_env
                    .as_ref()
                    .ok_or_else(|| "missing reverse rollback postgres env".to_string())?;
                let rep = run_reverse_export_import(
                    pg_bin,
                    sq_bin,
                    env,
                    &manifest,
                    &stage_db,
                    &backup_dir,
                    batch_size,
                )?;
                Ok((rep.head_seq, rep.imported_blobs))
            }
            RollbackMode::Snapshot => {
                let store_bak = backup_dir.join(CUTOVER_STORE_BACKUP_FILENAME);
                fs::copy(&store_bak, &stage_db).map_err(|e| format!("stage store backup: {e}"))?;
                set_file_mode(&stage_db, 0o600)?;
                let mut blobs = 0u64;
                if manifest.backup_blobs_present {
                    let blobs_bak = backup_dir.join(CUTOVER_BLOBS_BACKUP_DIRNAME);
                    let (c, _) = copy_blobs_tree(&blobs_bak, &stage_dir.join("blobs"))?;
                    blobs = c;
                }
                Ok((manifest.backup_head_seq, blobs))
            }
        }
    })();

    let (restored_head_seq, restored_blobs) = match staged {
        Ok(v) => v,
        Err(err) => {
            let _ = fs::remove_dir_all(&stage_dir);
            let mut msg = redact_uri_passwords_in_text(&err);
            if service_stopped {
                if let Some(ref start) = start_spec {
                    if let Err(se) = run_lifecycle_cmd("restore_prev_start", start, pg_env.as_ref())
                    {
                        msg.push_str(&format!("; failed restarting previous service: {se}"));
                    }
                }
            }
            return Ok(RollbackReport {
                ok: false,
                mode: opts.mode,
                status: "rollback_aborted".into(),
                backup_dir: backup_dir.display().to_string(),
                restored_store: source_store.display().to_string(),
                restored_head_seq: 0,
                restored_blobs: 0,
                parity_ok: false,
                archived_prev_dir: None,
                error: Some(msg),
            });
        }
    };

    let archive_dir = backup_dir.join(format!("pre-rollback.{stamp}"));
    let archived_any = swap_staged_sqlite_into_place(
        &source_store,
        &stage_dir,
        &stage_db,
        &archive_dir,
        manifest.source_store_mode,
    )?;
    let _ = fs::remove_dir_all(&stage_dir);
    restore_config_from_backup(&backup_dir, &manifest.config_sha256, &config_path)?;

    let mut post_err = None;
    if let Some(ref start) = start_spec {
        if let Err(e) = run_lifecycle_cmd("rollback_start", start, None) {
            post_err = Some(e);
        }
    }
    if post_err.is_none() {
        if let Some(ref smoke) = opts.lifecycle.smoke_cmd {
            if !smoke.trim().is_empty() {
                if let Err(e) =
                    run_lifecycle_cmd("rollback_smoke", &ExecSpec::Shell(smoke.clone()), None)
                {
                    post_err = Some(e);
                }
            }
        }
    }

    let ok = post_err.is_none();
    let status = match (ok, opts.mode) {
        (true, RollbackMode::Reverse) => "rolled_back_reverse",
        (true, RollbackMode::Snapshot) => "rolled_back_snapshot",
        (false, _) => "rollback_smoke_failed",
    }
    .to_string();
    manifest.status = status.clone();
    manifest.updated_at_ms = epoch_now_ms();
    manifest.sqlite_frozen = false;
    manifest.rollback_head_seq = Some(restored_head_seq);
    manifest.last_error = post_err.clone();
    write_manifest(&backup_dir, &manifest)?;

    Ok(RollbackReport {
        ok,
        mode: opts.mode,
        status,
        backup_dir: backup_dir.display().to_string(),
        restored_store: source_store.display().to_string(),
        restored_head_seq,
        restored_blobs,
        parity_ok: true,
        archived_prev_dir: archived_any.then(|| archive_dir.display().to_string()),
        error: post_err,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::shared_store_socket_path;
    use std::path::{Path, PathBuf};

    #[test]
    fn shared_store_socket_path_handles_missing_parent_canonical_and_long_paths() {
        // Non-existent short parent falls back to the uncanonicalized parent directory.
        let missing = Path::new("/nonexistent-imp-pg-dir/store.db");
        assert_eq!(
            shared_store_socket_path(missing),
            PathBuf::from("/nonexistent-imp-pg-dir/store.db.sock")
        );

        // Existing parent directory is canonicalized before resolving the socket path.
        let tmp = std::env::temp_dir();
        let canon_tmp = std::fs::canonicalize(&tmp).expect("canonicalize temp_dir");
        assert_eq!(
            shared_store_socket_path(&tmp.join(".").join("store.db")),
            shared_store_socket_path(&canon_tmp.join("store.db"))
        );

        // Paths whose direct `.sock` exceeds 96 bytes truncate via 16-hex FNV-1a in temp_dir.
        let long_path =
            PathBuf::from(format!("/nonexistent-imp-pg-dir/{}/store.db", "a".repeat(100)));
        let long_sock = shared_store_socket_path(&long_path);
        assert_eq!(long_sock.parent(), Some(tmp.as_path()));
        let name = long_sock.file_name().and_then(|n| n.to_str()).expect("utf-8 socket name");
        let digest = name
            .strip_prefix("imp-store-")
            .and_then(|s| s.strip_suffix(".sock"))
            .expect("imp-store-<hex>.sock format");
        assert_eq!(digest.len(), 16, "unexpected socket digest: {name}");
        assert!(
            digest.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
            "expected lowercase hex digest: {name}"
        );
        assert_eq!(long_sock, shared_store_socket_path(&long_path));
    }
}
