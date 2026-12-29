//! Streaming, idempotent, watermarked read-only `StoreBackend`/SQLite -> [`PostgresBackend`]
//! mirror.
//!
//! Reads source stores exclusively through bounded, cursor-paginated `store/export` queries
//! (and `RpcStoreOpener::open_read_only_sqlite` for local SQLite files, keeping this crate
//! strictly pure-Rust with zero embedded SQLite or C dependencies). Never buffers full
//! `events` or ORM tables into a single `Vec`, preserves deleted node tombstones,
//! `node_tag_index` metadata, compacted `events_floor_seq` + `head_seq` + `after_cursor`,
//! sanitizes PostgreSQL-rejected `\u0000` NUL codepoints with explicit counts, and fences
//! `--redact-secrets` mode changes via an isolated `store_meta` watermark.

use crate::backend::queries::{
    advance_meta_u64_tx, read_meta_u64_for_update, read_sync_meta_tx, row_to_node,
};
use crate::backend::{retry_read_tx, PostgresBackend};

#[path = "mirror_tables.rs"]
mod tables;
use self::tables::{sync_blobs, sync_table, TableHint};
use crate::config::{validate_scope, PostgresConfig};
use crate::driver::{PgDriver, PgError, PgIsolation, PgRow, PgTx, PgValue, ReadTxFailure};
use crate::orm::drop_table_tx;
use crate::schema::qualify_table;
use crate::server::PostgresStoreOptions;
use impromptu_core::redact::{redact_json_with_extra_keys, redact_secrets};
use impromptu_core::state::{
    redact_store_uri, redact_uri_passwords_in_text, ColType, CommitError, Edge, ExportEdgeCursor,
    ExportTagCursor, Node, NodeTagEntry, RowData, SqlVal, StateParityDigest, StateParityHasher,
    StoreBackend, StoreEvent, StoreEventKind, StoreExportManifest, StoreExportRequest,
    StoreExportResult, StoreFileAction, StoreFileResult, StoreOpenParams, StoreSyncMeta, TableSpec,
    MAX_EXPORT_LIMIT,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Reserved `store_meta.scope` prefix isolating mirror watermarks and fences from tenant metadata.
pub const MIRROR_META_PREFIX: &str = "__mirror__:";
const MIRROR_WATERMARK_KEY: &str = "watermark";
const MIRROR_WATERMARK_VERSION: u32 = 2;
/// Out-of-band `store_meta` key under `__mirror__:<scope>` marking a replica target read-only.
pub const MIRROR_REPLICA_MODE_KEY: &str = "replica_mode";
/// Out-of-band `store_meta` key under `__mirror__:<scope>` holding the non-`head_seq`-bumping fence.
pub const MIRROR_FENCE_STATE_KEY: &str = "fence_state";
const MIRROR_FENCE_HOLDER_KEY: &str = "fence_holder";
const MIRROR_MIGRATED_TO_KEY: &str = "migrated_to";
/// Canonical `replica_mode` value rejecting non-mirror client writes (`409`).
pub const REPLICA_MODE_READ_ONLY: &str = "read_only";
/// Canonical `fence_state` value rejecting all non-coordinator writes (`503`).
pub const FENCE_STATE_READ_ONLY_FENCED: &str = "read_only_fenced";

/// Error code emitted when a CLI URI carries an embedded password or token in `argv`.
pub const E_SECRET_IN_ARGV: &str = "E_SECRET_IN_ARGV";
/// Error code emitted when a mirror target conflicts on `source_store_uid`, `redact_secrets`, or
/// `include_blobs` without `--reset-target`.
pub const E_MIRROR_TARGET_CONFLICT: &str = "E_MIRROR_TARGET_CONFLICT";
/// Error code emitted when a non-mirror client attempts to write to a `replica_mode = "read_only"`
/// target (`409`).
pub const E_MIRROR_TARGET_READ_ONLY: &str = "E_MIRROR_TARGET_READ_ONLY";
/// Error code emitted when a non-coordinator attempts to write to a
/// `fence_state = "read_only_fenced"` store (`503`).
pub const E_STORE_READ_ONLY_FENCED: &str = "E_STORE_READ_ONLY_FENCED";

const SENSITIVE_URI_PARAM_KEYS: &[&str] = &[
    "password",
    "passwd",
    "token",
    "access_token",
    "auth_token",
    "refresh_token",
    "api_key",
    "apikey",
    "secret",
    "bearer",
];
/// Default cursor page / write batch size for streaming mirrors.
pub const DEFAULT_MIRROR_BATCH_SIZE: usize = 500;
/// Maximum cursor page / write batch size (matches `store/export`).
pub const MAX_MIRROR_BATCH_SIZE: usize = MAX_EXPORT_LIMIT;
/// Replacement character substituted for PostgreSQL-rejected `\u0000` NUL codepoints.
pub const NUL_REPLACEMENT: char = '\u{FFFD}';
/// Soft per-statement/per-transaction byte cap for batched mirror writes.
const MAX_TXN_BYTES: usize = 8 * 1024 * 1024;
/// Stay well below PostgreSQL's 65,535 bind-parameter protocol limit per statement.
const MAX_PG_BIND_PARAMS: usize = 32_760;
/// Maximum distinct per-table PKs tracked from incremental events before falling back to a
/// full streaming keyset merge-join.
const MAX_TRACKED_TOUCHED_PKS: usize = 5_000;
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_secs(2);
const PROGRESS_ROW_STRIDE: u64 = 10_000;
const EXTRA_SENSITIVE_KEY_NAMES: &[&str] = &[
    "cookie",
    "setcookie",
    "csrftoken",
    "xcsrftoken",
    "xsrftoken",
    "xxsrftoken",
];

/// Options controlling a streaming mirror run.
#[derive(Debug, Clone)]
pub struct MirrorOptions {
    pub dry_run: bool,
    pub redact_secrets: bool,
    pub include_blobs: bool,
    pub batch_size: usize,
    /// Optional authoritative [`TableSpec`] overrides used when a source SQLite table was
    /// exported with `affinity_inferred = true`.
    pub extra_tables: Vec<TableSpec>,
    /// Emit bounded progress updates to stderr (never stdout, never containing secrets).
    pub emit_progress: bool,
    /// Fail closed with [`E_MIRROR_TARGET_CONFLICT`] when the target already holds data from a
    /// different `source_store_uid` or a watermark with a different `redact_secrets` /
    /// `include_blobs` flag (unless `reset_target` is `true`).
    pub strict_target_fence: bool,
    /// Explicitly wipe conflicting target scope data before mirroring (`DoorClass::OneWay`).
    pub reset_target: bool,
    /// Record `replica_mode = "read_only"` under `__mirror__:<scope>` so non-mirror client writes
    /// are rejected with `409 E_MIRROR_TARGET_READ_ONLY` until cutover clears it.
    pub set_replica_mode: bool,
    /// Copy the source's non-empty `store_uid` into the target's `store_meta` on finalize so
    /// cutover `/readyz` and `freeze-reverse` see a matching `store_uid`.
    pub preserve_store_uid: bool,
}

impl Default for MirrorOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            redact_secrets: false,
            include_blobs: false,
            batch_size: DEFAULT_MIRROR_BATCH_SIZE,
            extra_tables: Vec::new(),
            emit_progress: false,
            strict_target_fence: false,
            reset_target: false,
            set_replica_mode: false,
            preserve_store_uid: false,
        }
    }
}

/// CLI target-resolution inputs for `impromptu-postgres-store mirror`.
#[derive(Clone, Default)]
pub struct MirrorTargetArgs {
    pub target: Option<String>,
    pub config: Option<PathBuf>,
    pub scope: Option<String>,
    pub schema: Option<String>,
    pub direct_url: Option<String>,
}

impl std::fmt::Debug for MirrorTargetArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MirrorTargetArgs")
            .field("target", &self.target.as_deref().map(redact_store_uri))
            .field("config", &self.config)
            .field("scope", &self.scope)
            .field("schema", &self.schema)
            .field(
                "direct_url",
                &self.direct_url.as_deref().map(redact_store_uri),
            )
            .finish()
    }
}

/// Counts of PostgreSQL-rejected `\u0000` NUL codepoints replaced with [`NUL_REPLACEMENT`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NulSanitizationCounts {
    pub nodes: u64,
    pub node_tag_entries: u64,
    pub edges: u64,
    pub events: u64,
    pub table_rows: u64,
    pub total: u64,
}

impl NulSanitizationCounts {
    fn add_nodes(&mut self, n: u64) {
        self.nodes = self.nodes.saturating_add(n);
        self.total = self.total.saturating_add(n);
    }
    fn add_tags(&mut self, n: u64) {
        self.node_tag_entries = self.node_tag_entries.saturating_add(n);
        self.total = self.total.saturating_add(n);
    }
    fn add_edges(&mut self, n: u64) {
        self.edges = self.edges.saturating_add(n);
        self.total = self.total.saturating_add(n);
    }
    fn add_events(&mut self, n: u64) {
        self.events = self.events.saturating_add(n);
        self.total = self.total.saturating_add(n);
    }
    fn add_table_rows(&mut self, n: u64) {
        self.table_rows = self.table_rows.saturating_add(n);
        self.total = self.total.saturating_add(n);
    }
}

/// Per-table parity summary included in [`MirrorReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableParityReport {
    pub table: String,
    pub source_rows: u64,
    pub mirrored_rows: u64,
    pub delta_rows: u64,
    pub deleted_rows: u64,
    pub affinity_inferred: bool,
    pub in_parity: bool,
}

const fn default_true() -> bool {
    true
}

/// Durable mirror watermark (v2; reads v1 cleanly) stored in `store_meta` under
/// [`mirror_meta_scope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorWatermark {
    pub schema_version: u32,
    pub mirror_events_seq: u64,
    pub mirror_nodes_updated_at: i64,
    pub redact_secrets: bool,
    #[serde(default)]
    pub include_blobs: bool,
    #[serde(default)]
    pub source_store_uid: String,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub bytes_synced: u64,
    #[serde(default)]
    pub nul_sanitized_total: u64,
    #[serde(default = "default_true")]
    pub snapshot_complete: bool,
    #[serde(default)]
    pub anchor_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_cursor: Option<String>,
}

/// Structured, credential-free report returned by a mirror run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorReport {
    pub schema: String,
    pub scope: String,
    pub target: String,
    pub source_kind: String,
    pub dry_run: bool,
    pub redact_secrets: bool,
    pub redact_mode_changed: bool,
    pub include_blobs: bool,
    pub incremental: bool,
    pub prev_mirror_events_seq: u64,
    pub prev_mirror_nodes_updated_at: i64,
    pub source_nodes: u64,
    pub mirrored_nodes: u64,
    pub source_deleted_nodes: u64,
    pub mirrored_deleted_nodes: u64,
    pub delta_nodes: u64,
    pub removed_nodes: u64,
    pub source_node_tag_entries: u64,
    pub mirrored_node_tag_entries: u64,
    pub delta_node_tag_entries: u64,
    pub deleted_node_tag_entries: u64,
    pub source_edges: u64,
    pub edges: u64,
    pub delta_edges: u64,
    pub deleted_edges: u64,
    pub source_events: u64,
    pub mirrored_events: u64,
    pub source_events_seq: u64,
    pub events_seq: u64,
    pub source_events_floor_seq: u64,
    pub events_floor_seq: u64,
    pub delta_events: u64,
    pub pruned_events: u64,
    pub source_after_cursor: u64,
    pub after_cursor: u64,
    pub source_blobs: u64,
    pub mirrored_blobs: u64,
    pub delta_blobs: u64,
    pub deleted_blobs: u64,
    pub nul_sanitized: NulSanitizationCounts,
    pub tables: Vec<TableParityReport>,
    #[serde(default)]
    pub bytes_synced: u64,
    #[serde(default)]
    pub op_dedupe_synced: u64,
    pub parity_ok: bool,
}

fn percent_decode_ascii_lossy(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_sensitive_uri_param(raw_key: &str) -> bool {
    let decoded = percent_decode_ascii_lossy(raw_key).trim().to_ascii_lowercase();
    SENSITIVE_URI_PARAM_KEYS.contains(&decoded.as_str())
}

fn uri_params_have_secret(params: &str, depth: u8) -> bool {
    for pair in params.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if is_sensitive_uri_param(k) {
            return true;
        }
        if depth < 2
            && percent_decode_ascii_lossy(k)
                .trim()
                .eq_ignore_ascii_case("direct_url")
        {
            let decoded = percent_decode_ascii_lossy(v);
            if uri_has_embedded_secret_param(&decoded, depth + 1) {
                return true;
            }
        }
    }
    false
}

fn uri_has_embedded_secret_param(raw: &str, depth: u8) -> bool {
    let Some((_, rest)) = raw.split_once("://") else {
        return false;
    };
    let (before_frag, frag) = match rest.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (rest, None),
    };
    if let Some((_, q)) = before_frag.split_once('?') {
        if uri_params_have_secret(q, depth) {
            return true;
        }
    }
    if let Some(f) = frag {
        if uri_params_have_secret(f, depth) {
            return true;
        }
    }
    false
}

fn percent_encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from(b"0123456789ABCDEF"[(b >> 4) as usize]));
            out.push(char::from(b"0123456789ABCDEF"[(b & 0x0f) as usize]));
        }
    }
    out
}

fn redact_sensitive_params(params: &str, depth: u8) -> String {
    let mut out = String::with_capacity(params.len());
    for (idx, pair) in params.split('&').enumerate() {
        if idx > 0 {
            out.push('&');
        }
        let Some((k, v)) = pair.split_once('=') else {
            out.push_str(pair);
            continue;
        };
        out.push_str(k);
        out.push('=');
        if is_sensitive_uri_param(k) {
            if !v.is_empty() {
                out.push_str("<redacted>");
            }
        } else if !v.is_empty()
            && percent_decode_ascii_lossy(k)
                .trim()
                .eq_ignore_ascii_case("direct_url")
        {
            if depth < 2 {
                let decoded = percent_decode_ascii_lossy(v);
                let redacted = redact_endpoint_uri_depth(&decoded, depth + 1);
                if redacted != decoded {
                    out.push_str(&percent_encode_query_component(&redacted));
                } else {
                    out.push_str(v);
                }
            } else {
                out.push_str("<redacted>");
            }
        } else {
            out.push_str(v);
        }
    }
    out
}

fn redact_endpoint_uri_depth(raw: &str, depth: u8) -> String {
    let base = redact_store_uri(raw);
    let Some(idx) = base.find("://") else {
        return base;
    };
    let prefix = &base[..idx + 3];
    let rest = &base[idx + 3..];
    let (before_frag, frag) = match rest.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (rest, None),
    };
    let (auth_path, query) = match before_frag.split_once('?') {
        Some((ap, q)) => (ap, Some(q)),
        None => (before_frag, None),
    };
    let mut out = String::with_capacity(base.len());
    out.push_str(prefix);
    out.push_str(auth_path);
    if let Some(q) = query {
        out.push('?');
        out.push_str(&redact_sensitive_params(q, depth));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(&redact_sensitive_params(f, depth));
    }
    out
}

/// Redacts embedded URI passwords and sensitive query/fragment parameters (`token`, `password`,
/// `access_token`, `api_key`, `secret`, etc.) for safe display, logging, and status/manifest files.
pub fn redact_endpoint_uri(raw: &str) -> String {
    redact_endpoint_uri_depth(raw, 0)
}

/// Rejects CLI `--from` / `--to` / `--target` / `--direct-url` values carrying an embedded
/// `:password@`, `?password=`, or `?token=` secret so credentials never travel in process `argv`.
pub fn validate_argv_url_no_password(flag: &str, raw: &str, env_hint: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{flag} must not be empty"));
    }
    let has_uri_pw = redact_store_uri(trimmed) != trimmed;
    let has_secret_param = uri_has_embedded_secret_param(trimmed, 0);
    let has_cfg_pw = PostgresConfig::parse(trimmed)
        .ok()
        .is_some_and(|c| c.has_embedded_password());
    if has_uri_pw || has_secret_param || has_cfg_pw {
        return Err(format!(
            "{E_SECRET_IN_ARGV}: {flag} must not embed a password or token in process argv; set {env_hint} (or [store.postgres]) instead"
        ));
    }
    Ok(())
}

/// Resolves and validates the target [`PostgresConfig`] for `impromptu-postgres-store mirror`,
/// enforcing zero embedded passwords in CLI `argv` flags and layering `IMP_POSTGRES_*` and
/// `[store.postgres]`.
pub fn resolve_mirror_target_config(
    base_opts: PostgresStoreOptions,
    args: &MirrorTargetArgs,
) -> Result<PostgresConfig, String> {
    if let Some(ref t) = args.target {
        validate_argv_url_no_password("--target", t, "IMP_POSTGRES_URL")?;
    }
    if let Some(ref d) = args.direct_url {
        validate_argv_url_no_password("--direct-url", d, "IMP_POSTGRES_DIRECT_URL")?;
    }
    let opts = base_opts.with_config_path(args.config.clone());
    let mut cfg = opts.resolve_open_params(&StoreOpenParams {
        target: args.target.clone().unwrap_or_default(),
        scope: args.scope.clone(),
        ..Default::default()
    })?;
    if let Some(ref sch) = args.schema {
        cfg = cfg.with_pg_schema(sch)?;
    }
    if let Some(ref d) = args.direct_url {
        cfg = cfg.with_listen_direct_url(d.trim())?;
    }
    let _ = mirror_meta_scope(&cfg.scope)?;
    Ok(cfg)
}

/// Computes the isolated `store_meta.scope` key storing the mirror watermark for `scope`.
pub fn mirror_meta_scope(scope: &str) -> Result<String, String> {
    let clean = validate_scope(scope)?;
    if clean.starts_with(MIRROR_META_PREFIX) {
        return Err(format!(
            "scope '{clean}' cannot use reserved '{MIRROR_META_PREFIX}' prefix"
        ));
    }
    Ok(format!("{MIRROR_META_PREFIX}{clean}"))
}

/// Reads the persisted [`MirrorWatermark`] for `target`'s `(pg_schema, scope)`, if any.
pub fn read_mirror_watermark(target: &PostgresBackend) -> Result<Option<MirrorWatermark>, String> {
    let meta_scope = mirror_meta_scope(target.scope())?;
    let meta_tbl = qualify_table(target.pg_schema(), "store_meta")?;
    let drv = target.driver();
    target.run_async(async move {
        let sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2");
        let rows = drv
            .query(
                &sql,
                &[
                    PgValue::text(meta_scope),
                    PgValue::text(MIRROR_WATERMARK_KEY),
                ],
            )
            .await
            .map_err(|e| format!("postgres read mirror watermark: {e}"))?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let raw = row.get_text(0)?;
        let wm: MirrorWatermark = serde_json::from_str(&raw)
            .map_err(|e| format!("corrupt postgres mirror watermark: {e}"))?;
        Ok(Some(wm))
    })
}

/// Capability token identifying the migration coordinator holding `lease:system:state_migrate`.
///
/// Only a matching token may lift an active `__mirror__:<scope>` `fence_state = "read_only_fenced"`
/// or perform coordinator-only maintenance commits while fenced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoordinatorFenceToken {
    pub holder: String,
    pub run_id: String,
}

impl CoordinatorFenceToken {
    pub fn new(holder: impl Into<String>, run_id: impl Into<String>) -> Self {
        Self {
            holder: holder.into(),
            run_id: run_id.into(),
        }
    }

    pub fn encoded(&self) -> String {
        format!("{}|{}", self.holder, self.run_id)
    }
}

/// Out-of-band replication/fence state stored in `store_meta` under `__mirror__:<scope>`.
///
/// Never stored in tenant `nodes` and never increments `head_seq`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorFenceState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replica_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence_holder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrated_to: Option<String>,
}

impl MirrorFenceState {
    pub fn is_replica_read_only(&self) -> bool {
        self.replica_mode.as_deref() == Some(REPLICA_MODE_READ_ONLY)
    }

    pub fn is_read_only_fenced(&self) -> bool {
        self.fence_state.as_deref() == Some(FENCE_STATE_READ_ONLY_FENCED)
    }

    /// Validates whether a write is permitted under this fence state.
    pub fn check_write_allowed(
        &self,
        coordinator: Option<&CoordinatorFenceToken>,
    ) -> Result<(), CommitError> {
        if self.is_read_only_fenced() {
            let authorized = coordinator.is_some_and(|tok| {
                self.fence_holder
                    .as_deref()
                    .is_some_and(|h| h == tok.encoded())
            });
            if !authorized {
                let suffix = self
                    .migrated_to
                    .as_deref()
                    .map(|u| format!(" (migrated_to={u})"))
                    .unwrap_or_default();
                return Err(CommitError::Backend(format!(
                    "503 {E_STORE_READ_ONLY_FENCED}: store scope is read-only fenced for state migration{suffix}"
                )));
            }
        }
        if self.is_replica_read_only() {
            return Err(CommitError::PreconditionFailed(format!(
                "409 {E_MIRROR_TARGET_READ_ONLY}: mirror target scope is read-only until cutover clears replica_mode"
            )));
        }
        Ok(())
    }
}

fn fence_meta_keys() -> Vec<String> {
    vec![
        MIRROR_REPLICA_MODE_KEY.to_string(),
        MIRROR_FENCE_STATE_KEY.to_string(),
        MIRROR_FENCE_HOLDER_KEY.to_string(),
        MIRROR_MIGRATED_TO_KEY.to_string(),
    ]
}

fn parse_fence_rows(rows: &[PgRow]) -> Result<MirrorFenceState, String> {
    let mut state = MirrorFenceState::default();
    for row in rows {
        let k = row.get_text(0)?;
        let v = row.get_text(1)?;
        match k.as_str() {
            MIRROR_REPLICA_MODE_KEY => state.replica_mode = Some(v),
            MIRROR_FENCE_STATE_KEY => state.fence_state = Some(v),
            MIRROR_FENCE_HOLDER_KEY => state.fence_holder = Some(v),
            MIRROR_MIGRATED_TO_KEY => state.migrated_to = Some(v),
            _ => {}
        }
    }
    Ok(state)
}

pub(crate) async fn read_mirror_fence_state_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
) -> Result<MirrorFenceState, ReadTxFailure> {
    if scope.starts_with(MIRROR_META_PREFIX) {
        return Ok(MirrorFenceState::default());
    }
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let meta_scope = format!("{MIRROR_META_PREFIX}{scope}");
    let sql = format!("SELECT key, value FROM {meta_tbl} WHERE scope = $1 AND key = ANY($2::TEXT[])");
    match tx
        .query(
            &sql,
            &[PgValue::text(meta_scope), PgValue::text_array(fence_meta_keys())],
        )
        .await
    {
        Ok(rows) => parse_fence_rows(&rows).map_err(ReadTxFailure::Fatal),
        Err(PgError::UndefinedTable(_)) => Ok(MirrorFenceState::default()),
        Err(e) => Err(ReadTxFailure::from(e)),
    }
}

pub(crate) async fn enforce_write_fence_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    coordinator: Option<&CoordinatorFenceToken>,
) -> Result<(), CommitError> {
    let state = read_mirror_fence_state_tx(tx, pg_schema, scope)
        .await
        .map_err(|e| CommitError::Backend(e.into_string()))?;
    state.check_write_allowed(coordinator)
}

/// Acquires a shared row lock on `store_meta(scope, 'head_seq')` (serializing strictly against
/// `engage_read_only_fence`'s `FOR UPDATE`) and checks the out-of-band write fence inside `tx`.
pub(crate) async fn enforce_write_fence_locked_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    coordinator: Option<&CoordinatorFenceToken>,
) -> Result<(), CommitError> {
    if scope.starts_with(MIRROR_META_PREFIX) {
        return Ok(());
    }
    let meta_tbl = qualify_table(pg_schema, "store_meta").map_err(CommitError::Validation)?;
    let lock_sql =
        format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = 'head_seq' FOR SHARE");
    match tx.query(&lock_sql, &[PgValue::text(scope)]).await {
        Ok(_) => {}
        Err(PgError::UndefinedTable(_)) => return Ok(()),
        Err(e) => return Err(CommitError::Backend(e.to_string())),
    }
    enforce_write_fence_tx(tx, pg_schema, scope, coordinator).await
}

async fn upsert_meta_tx(
    tx: &mut dyn PgTx,
    meta_tbl: &str,
    scope: &str,
    key: &str,
    val: &str,
) -> Result<(), ReadTxFailure> {
    tx.execute(
        &format!(
            "INSERT INTO {meta_tbl} (scope, key, value) VALUES ($1, $2, $3) \
             ON CONFLICT (scope, key) DO UPDATE SET value = EXCLUDED.value"
        ),
        &[PgValue::text(scope), PgValue::text(key), PgValue::text(val)],
    )
    .await?;
    Ok(())
}

async fn delete_meta_tx(
    tx: &mut dyn PgTx,
    meta_tbl: &str,
    scope: &str,
    key: &str,
) -> Result<(), ReadTxFailure> {
    tx.execute(
        &format!("DELETE FROM {meta_tbl} WHERE scope = $1 AND key = $2"),
        &[PgValue::text(scope), PgValue::text(key)],
    )
    .await?;
    Ok(())
}

/// Reads the out-of-band `__mirror__:<scope>` [`MirrorFenceState`] without touching `head_seq`.
pub fn read_mirror_fence_state(backend: &PostgresBackend) -> Result<MirrorFenceState, String> {
    let meta_scope = mirror_meta_scope(backend.scope())?;
    let meta_tbl = qualify_table(backend.pg_schema(), "store_meta")?;
    let drv = backend.driver();
    backend.run_async(async move {
        let sql = format!(
            "SELECT key, value FROM {meta_tbl} WHERE scope = $1 AND key = ANY($2::TEXT[])"
        );
        let rows = drv
            .query(
                &sql,
                &[PgValue::text(meta_scope), PgValue::text_array(fence_meta_keys())],
            )
            .await
            .map_err(|e| format!("postgres read mirror fence state: {e}"))?;
        parse_fence_rows(&rows)
    })
}

/// Sets or clears `replica_mode = "read_only"` under `__mirror__:<scope>` without bumping
/// `head_seq` or touching tenant `nodes`.
pub fn set_replica_mode(backend: &PostgresBackend, read_only: bool) -> Result<(), String> {
    let meta_scope = mirror_meta_scope(backend.scope())?;
    let sch = backend.pg_schema().to_string();
    let scp = backend.scope().to_string();
    let drv = backend.driver();
    backend.run_async(async move {
        retry_read_tx("set_replica_mode", || async {
            let meta_tbl = qualify_table(&sch, "store_meta")?;
            let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
            let _ = read_meta_u64_for_update(tx.as_mut(), &meta_tbl, &scp, "head_seq", 0).await?;
            if read_only {
                upsert_meta_tx(
                    tx.as_mut(),
                    &meta_tbl,
                    &meta_scope,
                    MIRROR_REPLICA_MODE_KEY,
                    REPLICA_MODE_READ_ONLY,
                )
                .await?;
            } else {
                delete_meta_tx(tx.as_mut(), &meta_tbl, &meta_scope, MIRROR_REPLICA_MODE_KEY)
                    .await?;
            }
            tx.commit().await?;
            Ok(())
        })
        .await
    })
}

/// Atomically locks `head_seq` and engages `fence_state = "read_only_fenced"` under
/// `__mirror__:<scope>` without bumping `head_seq`, returning the immutable `head_seq`.
pub fn engage_read_only_fence(
    backend: &PostgresBackend,
    token: &CoordinatorFenceToken,
    migrated_to: Option<&str>,
) -> Result<u64, String> {
    let meta_scope = mirror_meta_scope(backend.scope())?;
    let sch = backend.pg_schema().to_string();
    let scp = backend.scope().to_string();
    let drv = backend.driver();
    let holder = token.encoded();
    let migrated = migrated_to.map(redact_endpoint_uri);
    backend.run_async(async move {
        retry_read_tx("engage_read_only_fence", || async {
            let meta_tbl = qualify_table(&sch, "store_meta")?;
            let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
            let _ = read_meta_u64_for_update(tx.as_mut(), &meta_tbl, &scp, "head_seq", 0).await?;
            let cur = read_mirror_fence_state_tx(tx.as_mut(), &sch, &scp).await?;
            if cur.is_read_only_fenced() {
                if let Some(ref existing) = cur.fence_holder {
                    if existing != &holder {
                        return Err(ReadTxFailure::Fatal(format!(
                            "503 {E_STORE_READ_ONLY_FENCED}: scope already fenced by coordinator '{existing}'"
                        )));
                    }
                }
            }
            let sync = read_sync_meta_tx(tx.as_mut(), &sch, &scp).await?;
            upsert_meta_tx(
                tx.as_mut(),
                &meta_tbl,
                &meta_scope,
                MIRROR_FENCE_STATE_KEY,
                FENCE_STATE_READ_ONLY_FENCED,
            )
            .await?;
            upsert_meta_tx(
                tx.as_mut(),
                &meta_tbl,
                &meta_scope,
                MIRROR_FENCE_HOLDER_KEY,
                &holder,
            )
            .await?;
            if let Some(ref url) = migrated {
                upsert_meta_tx(
                    tx.as_mut(),
                    &meta_tbl,
                    &meta_scope,
                    MIRROR_MIGRATED_TO_KEY,
                    url,
                )
                .await?;
            }
            tx.commit().await?;
            Ok(sync.head_seq)
        })
        .await
    })
}

/// Records the redacted `migrated_to` target URL on an already-fenced scope without bumping
/// `head_seq` (coordinator-only).
pub fn set_fence_migrated_to(
    backend: &PostgresBackend,
    token: &CoordinatorFenceToken,
    target_url: &str,
) -> Result<(), String> {
    let _ = engage_read_only_fence(backend, token, Some(target_url))?;
    Ok(())
}

/// Clears `fence_state = "read_only_fenced"` under `__mirror__:<scope>` without bumping
/// `head_seq`. Only the coordinator holding the matching `token` may lift an active fence.
pub fn clear_read_only_fence(
    backend: &PostgresBackend,
    token: &CoordinatorFenceToken,
) -> Result<(), String> {
    let meta_scope = mirror_meta_scope(backend.scope())?;
    let sch = backend.pg_schema().to_string();
    let scp = backend.scope().to_string();
    let drv = backend.driver();
    let holder = token.encoded();
    backend.run_async(async move {
        retry_read_tx("clear_read_only_fence", || async {
            let meta_tbl = qualify_table(&sch, "store_meta")?;
            let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
            let _ = read_meta_u64_for_update(tx.as_mut(), &meta_tbl, &scp, "head_seq", 0).await?;
            let cur = read_mirror_fence_state_tx(tx.as_mut(), &sch, &scp).await?;
            if cur.is_read_only_fenced() {
                if let Some(ref existing) = cur.fence_holder {
                    if existing != &holder {
                        return Err(ReadTxFailure::Fatal(format!(
                            "503 {E_STORE_READ_ONLY_FENCED}: only active coordinator '{existing}' may lift fence"
                        )));
                    }
                }
            }
            delete_meta_tx(tx.as_mut(), &meta_tbl, &meta_scope, MIRROR_FENCE_STATE_KEY).await?;
            delete_meta_tx(tx.as_mut(), &meta_tbl, &meta_scope, MIRROR_FENCE_HOLDER_KEY).await?;
            delete_meta_tx(tx.as_mut(), &meta_tbl, &meta_scope, MIRROR_MIGRATED_TO_KEY).await?;
            tx.commit().await?;
            Ok(())
        })
        .await
    })
}

/// Options controlling streaming `imp-state-parity-v1` computation over a [`StoreBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParityComputeOptions {
    pub batch_size: usize,
    pub include_blobs: bool,
    /// When `true`, compute the digest over post-NUL-sanitization values (`\0 -> U+FFFD`) and
    /// report the replacement counts in [`ComputedParity::nul_sanitized`].
    pub sanitize_nul: bool,
}

impl Default for ParityComputeOptions {
    fn default() -> Self {
        Self {
            batch_size: DEFAULT_MIRROR_BATCH_SIZE,
            include_blobs: true,
            sanitize_nul: false,
        }
    }
}

/// Streaming `imp-state-parity-v1` digest paired with the observed [`StoreSyncMeta`] and NUL
/// sanitization counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputedParity {
    pub sync_meta: StoreSyncMeta,
    pub digest: StateParityDigest,
    pub nul_sanitized: NulSanitizationCounts,
}

/// Optional custom blob byte fetcher `(path, sha256) -> Option<bytes>` for transports (such as
/// remote HTTP stores) whose blob reads are content-addressed rather than via `file_action`.
pub(crate) type BlobReader<'a> = dyn Fn(&str, &str) -> Result<Option<Vec<u8>>, String> + 'a;

pub(crate) fn read_blob_bytes(
    backend: &dyn StoreBackend,
    blob_reader: Option<&BlobReader<'_>>,
    path: &str,
    sha256: &str,
) -> Result<Option<Vec<u8>>, String> {
    if let Some(reader) = blob_reader {
        return reader(path, sha256);
    }
    match backend.file_action(path, StoreFileAction::Read)? {
        StoreFileResult::Bytes { data } => Ok(data),
        other => Err(format!(
            "unexpected file_action Read result for '{path}': {other:?}"
        )),
    }
}

/// Streams a [`StoreBackend`] through [`StateParityHasher`] in bounded cursor-paginated pages
/// (`O(1)` memory), verifying every blob's SHA-256 directly over stored `data` bytes.
pub fn compute_store_parity(
    backend: &dyn StoreBackend,
    opts: &ParityComputeOptions,
) -> Result<ComputedParity, String> {
    compute_store_parity_with_blob_reader(backend, opts, None)
}

pub(crate) fn compute_store_parity_with_blob_reader(
    backend: &dyn StoreBackend,
    opts: &ParityComputeOptions,
    blob_reader: Option<&BlobReader<'_>>,
) -> Result<ComputedParity, String> {
    let batch_size = opts.batch_size.clamp(1, MAX_MIRROR_BATCH_SIZE);
    let manifest = fetch_manifest(backend, opts.include_blobs)?;
    let mut hasher = StateParityHasher::new();
    let mut nuls = NulSanitizationCounts::default();

    let mut after_id: Option<String> = None;
    loop {
        match backend.export(StoreExportRequest::Nodes {
            after_id,
            min_updated_at: None,
            limit: Some(batch_size),
        })? {
            StoreExportResult::Nodes { rows, next_cursor } => {
                for node in rows {
                    let node = if opts.sanitize_nul {
                        prepare_node(node, false, &mut nuls)
                    } else {
                        node
                    };
                    hasher.push_node(&node)?;
                }
                match next_cursor {
                    Some(c) => after_id = Some(c),
                    None => break,
                }
            }
            other => return Err(format!("unexpected store/export Nodes response: {other:?}")),
        }
    }

    let mut after_tag: Option<ExportTagCursor> = None;
    loop {
        match backend.export(StoreExportRequest::NodeTagEntries {
            after: after_tag,
            limit: Some(batch_size),
        })? {
            StoreExportResult::NodeTagEntries { rows, next_cursor } => {
                for entry in rows {
                    let entry = if opts.sanitize_nul {
                        prepare_tag_entry(entry, &mut nuls)
                    } else {
                        entry
                    };
                    hasher.push_node_tag(&entry)?;
                }
                match next_cursor {
                    Some(c) => after_tag = Some(c),
                    None => break,
                }
            }
            other => {
                return Err(format!(
                    "unexpected store/export NodeTagEntries response: {other:?}"
                ))
            }
        }
    }

    let mut after_edge: Option<ExportEdgeCursor> = None;
    loop {
        match backend.export(StoreExportRequest::Edges {
            after: after_edge,
            limit: Some(batch_size),
        })? {
            StoreExportResult::Edges { rows, next_cursor } => {
                for edge in rows {
                    let edge = if opts.sanitize_nul {
                        prepare_edge(edge, &mut nuls)
                    } else {
                        edge
                    };
                    hasher.push_edge(&edge)?;
                }
                match next_cursor {
                    Some(c) => after_edge = Some(c),
                    None => break,
                }
            }
            other => return Err(format!("unexpected store/export Edges response: {other:?}")),
        }
    }

    let mut tables = manifest.tables.clone();
    tables.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
    for info in &tables {
        hasher.begin_table(&info.spec)?;
        let mut after_pk: Option<SqlVal> = None;
        loop {
            match backend.export(StoreExportRequest::TableRows {
                table: info.spec.name.clone(),
                after_pk,
                min_updated_at: None,
                limit: Some(batch_size),
            })? {
                StoreExportResult::TableRows { rows, next_cursor } => {
                    for row in rows {
                        let row = if opts.sanitize_nul {
                            prepare_row(row, &info.spec, false, false, &mut nuls)?
                        } else {
                            row
                        };
                        hasher.push_table_row(&row)?;
                    }
                    match next_cursor {
                        Some(c) => after_pk = Some(c),
                        None => break,
                    }
                }
                other => {
                    return Err(format!(
                        "unexpected store/export TableRows response for '{}': {other:?}",
                        info.spec.name
                    ))
                }
            }
        }
    }

    if opts.include_blobs {
        let mut after_path: Option<String> = None;
        loop {
            match backend.export(StoreExportRequest::Blobs {
                after_path,
                limit: Some(batch_size),
            })? {
                StoreExportResult::Blobs { rows, next_cursor } => {
                    for meta in rows {
                        let data =
                            read_blob_bytes(backend, blob_reader, &meta.path, &meta.sha256)?
                                .ok_or_else(|| {
                                    format!("blob '{}' missing during parity digest", meta.path)
                                })?;
                        hasher.push_blob_bytes(&meta.path, &data)?;
                    }
                    match next_cursor {
                        Some(c) => after_path = Some(c),
                        None => break,
                    }
                }
                other => return Err(format!("unexpected store/export Blobs response: {other:?}")),
            }
        }
    }

    Ok(ComputedParity {
        sync_meta: manifest.sync_meta,
        digest: hasher.finalize(),
        nul_sanitized: nuls,
    })
}

/// Computes `lag_ms` per `specs/cloud.md` §5.3: `0` when `lag_events == 0`, otherwise
/// `max(0, now_ms - first_unmirrored_source_event.created_at)`.
pub fn compute_lag_ms(
    source: &dyn StoreBackend,
    mirrored_seq: u64,
    source_head_seq: u64,
    now_ms: i64,
) -> Result<u64, String> {
    if source_head_seq <= mirrored_seq {
        return Ok(0);
    }
    match source.export(StoreExportRequest::Events {
        after_seq: mirrored_seq,
        through_seq: Some(source_head_seq),
        limit: Some(1),
    })? {
        StoreExportResult::Events { rows, .. } => Ok(rows
            .first()
            .map(|ev| now_ms.saturating_sub(ev.created_at).max(0) as u64)
            .unwrap_or(0)),
        other => Err(format!("unexpected store/export Events response: {other:?}")),
    }
}

/// Replicates active `op_dedupe` idempotency fences between two [`PostgresBackend`] scopes in
/// bounded `(caller, client_op_id)` keyset pages so `DoorClass::OneWay` fences survive cutover.
pub fn sync_op_dedupe_postgres(
    source: &PostgresBackend,
    target: &PostgresBackend,
    batch_size: usize,
    dry_run: bool,
    redact_secrets: bool,
) -> Result<u64, String> {
    #[derive(Clone)]
    struct DedupeRow {
        caller: String,
        client_op_id: String,
        request_hash: String,
        status: String,
        seq: Option<i64>,
        outcome_json: Option<Value>,
        error: Option<String>,
        boot_id: String,
        created_at: i64,
        updated_at: i64,
        lease_expires_at_ms: Option<i64>,
    }

    let cap = batch_size.clamp(1, MAX_MIRROR_BATCH_SIZE);
    let src_tbl = qualify_table(source.pg_schema(), "op_dedupe")?;
    let src_scope = source.scope().to_string();
    let mut after: Option<(String, String)> = None;
    let mut synced = 0u64;

    loop {
        let mut sql = format!(
            "SELECT caller, client_op_id, request_hash, status, seq, outcome_json, error, \
             boot_id, created_at, updated_at, lease_expires_at_ms \
             FROM {src_tbl} WHERE scope = $1"
        );
        let mut params = vec![PgValue::text(&src_scope)];
        if let Some((ref c, ref op)) = after {
            params.push(PgValue::text(c));
            params.push(PgValue::text(op));
            sql.push_str(
                " AND (caller COLLATE \"C\", client_op_id COLLATE \"C\") > ($2, $3)",
            );
        }
        params.push(PgValue::int64((cap + 1) as i64));
        sql.push_str(&format!(
            " ORDER BY caller COLLATE \"C\" ASC, client_op_id COLLATE \"C\" ASC LIMIT ${}",
            params.len()
        ));
        let src_drv = source.driver();
        let pg_rows = source
            .run_async(async move { src_drv.query(&sql, &params).await.map_err(String::from) })?;
        if pg_rows.is_empty() {
            break;
        }
        let has_more = pg_rows.len() > cap;
        let mut page = Vec::with_capacity(pg_rows.len().min(cap));
        for r in pg_rows.iter().take(cap) {
            page.push(DedupeRow {
                caller: r.get_text(0)?,
                client_op_id: r.get_text(1)?,
                request_hash: r.get_text(2)?,
                status: r.get_text(3)?,
                seq: r.get_opt_i64(4)?,
                outcome_json: r.get_opt_jsonb(5)?.map(|v| {
                    if redact_secrets {
                        redact_json_value(&v)
                    } else {
                        v
                    }
                }),
                error: r.get_opt_text(6)?.map(|s| {
                    if redact_secrets {
                        redact_text_value(&s)
                    } else {
                        s
                    }
                }),
                boot_id: r.get_text(7)?,
                created_at: r.get_i64(8)?,
                updated_at: r.get_i64(9)?,
                lease_expires_at_ms: r.get_opt_i64(10)?,
            });
        }
        let next_after = has_more
            .then(|| page.last().map(|d| (d.caller.clone(), d.client_op_id.clone())))
            .flatten();
        let count = page.len() as u64;
        if !dry_run {
            let tgt_drv = target.driver();
            let tgt_sch = target.pg_schema().to_string();
            let tgt_scp = target.scope().to_string();
            let page = Arc::new(page);
            target.run_async(async move {
                retry_read_tx("mirror_upsert_op_dedupe", || async {
                    let tbl = qualify_table(&tgt_sch, "op_dedupe")?;
                    let sql = format!(
                        "INSERT INTO {tbl} (scope, caller, client_op_id, request_hash, status, \
                         seq, outcome_json, error, boot_id, created_at, updated_at, \
                         lease_expires_at_ms) \
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
                         ON CONFLICT (scope, caller, client_op_id) DO UPDATE SET \
                           request_hash = EXCLUDED.request_hash, \
                           status = EXCLUDED.status, \
                           seq = EXCLUDED.seq, \
                           outcome_json = EXCLUDED.outcome_json, \
                           error = EXCLUDED.error, \
                           boot_id = EXCLUDED.boot_id, \
                           created_at = EXCLUDED.created_at, \
                           updated_at = EXCLUDED.updated_at, \
                           lease_expires_at_ms = EXCLUDED.lease_expires_at_ms"
                    );
                    let mut tx = tgt_drv.begin_tx(PgIsolation::ReadCommitted).await?;
                    for d in page.iter() {
                        tx.execute(
                            &sql,
                            &[
                                PgValue::text(&tgt_scp),
                                PgValue::text(&d.caller),
                                PgValue::text(&d.client_op_id),
                                PgValue::text(&d.request_hash),
                                PgValue::text(&d.status),
                                PgValue::opt_int64(d.seq),
                                PgValue::opt_jsonb(d.outcome_json.clone()),
                                PgValue::opt_text(d.error.clone()),
                                PgValue::text(&d.boot_id),
                                PgValue::int64(d.created_at),
                                PgValue::int64(d.updated_at),
                                PgValue::opt_int64(d.lease_expires_at_ms),
                            ],
                        )
                        .await?;
                    }
                    tx.commit().await?;
                    Ok(())
                })
                .await
            })?;
        }
        synced = synced.saturating_add(count);
        match next_after {
            Some(c) => after = Some(c),
            None => break,
        }
    }
    Ok(synced)
}

fn reset_target_scope(target: &PostgresBackend, meta_scope: &str) -> Result<(), String> {
    let existing_tables: Vec<String> = fetch_manifest(target, false)?
        .tables
        .into_iter()
        .map(|t| t.spec.name)
        .collect();
    let drv = target.driver();
    let sch = target.pg_schema().to_string();
    let scp = target.scope().to_string();
    let meta_scope = meta_scope.to_string();
    target.run_async(async move {
        retry_read_tx("mirror_reset_target", || async {
            let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
            for tbl_name in &existing_tables {
                let _ = drop_table_tx(tx.as_mut(), &sch, &scp, tbl_name).await?;
            }
            for core in ["node_tag_index", "edges", "nodes", "blobs", "op_dedupe"] {
                let qt = qualify_table(&sch, core)?;
                tx.execute(
                    &format!("DELETE FROM {qt} WHERE scope = $1"),
                    &[PgValue::text(&scp)],
                )
                .await?;
            }
            let ev_tbl = qualify_table(&sch, "events")?;
            tx.execute(
                &format!("DELETE FROM {ev_tbl} WHERE scope = $1 AND seq <= $2"),
                &[PgValue::text(&scp), PgValue::int64(i64::MAX)],
            )
            .await?;
            let meta_tbl = qualify_table(&sch, "store_meta")?;
            for key in ["head_seq", "events_floor_seq", "after_cursor"] {
                upsert_meta_tx(tx.as_mut(), &meta_tbl, &scp, key, "0").await?;
            }
            delete_meta_tx(tx.as_mut(), &meta_tbl, &meta_scope, MIRROR_WATERMARK_KEY).await?;
            tx.commit().await?;
            Ok(())
        })
        .await
    })
}

/// Opens a local SQLite store strictly read-only via `contract:store@1` export RPC and mirrors
/// it into `target`.
pub fn mirror_sqlite_to_postgres(
    source_path: &Path,
    target: &PostgresBackend,
    options: &MirrorOptions,
) -> Result<MirrorReport, String> {
    mirror_sqlite_to_postgres_with_config(source_path, None, None, target, options)
}

/// Like [`mirror_sqlite_to_postgres`], using an explicit out-of-process SQLite store binary path.
pub fn mirror_sqlite_to_postgres_with_bin(
    source_path: &Path,
    sqlite_store_bin: &Path,
    target: &PostgresBackend,
    options: &MirrorOptions,
) -> Result<MirrorReport, String> {
    mirror_sqlite_to_postgres_with_config(source_path, Some(sqlite_store_bin), None, target, options)
}

/// Like [`mirror_sqlite_to_postgres`], accepting optional explicit binary and `config.toml` paths
/// for resolving the out-of-process SQLite store binary.
pub fn mirror_sqlite_to_postgres_with_config(
    source_path: &Path,
    sqlite_store_bin: Option<&Path>,
    config_path: Option<&Path>,
    target: &PostgresBackend,
    options: &MirrorOptions,
) -> Result<MirrorReport, String> {
    let source =
        crate::rpc_stdio::open_read_only_sqlite_rpc(source_path, sqlite_store_bin, config_path)?;
    mirror_store_backend_to_postgres(source.as_ref(), target, options)
}

/// Replaces every `\0` codepoint in `raw` with [`NUL_REPLACEMENT`], returning `(cleaned, count)`.
pub fn sanitize_nul_text(raw: &str) -> (String, u64) {
    if !raw.contains('\0') {
        return (raw.to_string(), 0);
    }
    let mut count = 0u64;
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == '\0' {
            out.push(NUL_REPLACEMENT);
            count += 1;
        } else {
            out.push(ch);
        }
    }
    (out, count)
}

/// Recursively replaces every `\0` codepoint in JSON strings and object keys with
/// [`NUL_REPLACEMENT`], returning the total number of replaced codepoints.
pub fn sanitize_nul_json(val: &mut Value) -> u64 {
    match val {
        Value::String(s) => {
            if !s.contains('\0') {
                return 0;
            }
            let (clean, n) = sanitize_nul_text(s);
            *s = clean;
            n
        }
        Value::Array(items) => items.iter_mut().map(sanitize_nul_json).sum(),
        Value::Object(map) => {
            let mut count = 0u64;
            let has_nul_key = map.keys().any(|k| k.contains('\0'));
            if !has_nul_key {
                for v in map.values_mut() {
                    count = count.saturating_add(sanitize_nul_json(v));
                }
                return count;
            }
            let old = std::mem::take(map);
            let clean_keys: BTreeSet<String> =
                old.keys().filter(|k| !k.contains('\0')).cloned().collect();
            let mut next = Map::with_capacity(old.len());
            for (k, mut v) in old {
                let (mut ck, kn) = sanitize_nul_text(&k);
                count = count.saturating_add(kn);
                count = count.saturating_add(sanitize_nul_json(&mut v));
                if kn > 0 && (clean_keys.contains(&ck) || next.contains_key(&ck)) {
                    let mut suffix = 1u32;
                    loop {
                        let cand = format!("{ck}_nul{suffix}");
                        if !clean_keys.contains(&cand) && !next.contains_key(&cand) {
                            ck = cand;
                            break;
                        }
                        suffix += 1;
                    }
                }
                next.insert(ck, v);
            }
            *map = next;
            count
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}

/// Redacts secrets and embedded URI passwords inside a JSON value.
pub fn redact_json_value(val: &Value) -> Value {
    let uri_clean = redact_json_uris(val);
    redact_json_with_extra_keys(&uri_clean, EXTRA_SENSITIVE_KEY_NAMES)
}

fn redact_json_uris(val: &Value) -> Value {
    match val {
        Value::String(s) => Value::String(redact_uri_passwords_in_text(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact_json_uris).collect()),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), redact_json_uris(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Redacts secrets inside a text value (recursively scrubbing JSON objects/arrays when valid).
pub fn redact_text_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
            if let Ok(encoded) = serde_json::to_string(&redact_json_value(&parsed)) {
                return encoded;
            }
        }
    }
    redact_secrets(&redact_uri_passwords_in_text(raw))
}

fn redact_column_value(col_name: &str, val: SqlVal) -> SqlVal {
    match val {
        SqlVal::Text(s) => {
            let mut wrap = Map::new();
            wrap.insert(col_name.to_string(), Value::String(s.clone()));
            let scrubbed = redact_json_value(&Value::Object(wrap));
            if let Some(Value::String(out)) = scrubbed.get(col_name) {
                if out == impromptu_core::redact::REDACTED && s != impromptu_core::redact::REDACTED
                {
                    return SqlVal::Text(out.clone());
                }
            }
            SqlVal::Text(redact_text_value(&s))
        }
        SqlVal::Json(v) => {
            let mut wrap = Map::new();
            wrap.insert(col_name.to_string(), v);
            let mut scrubbed = redact_json_value(&Value::Object(wrap));
            let out = scrubbed
                .as_object_mut()
                .and_then(|m| m.remove(col_name))
                .unwrap_or(Value::Null);
            SqlVal::Json(out)
        }
        other => other,
    }
}

fn sanitize_in_place(s: &mut String) -> u64 {
    if !s.contains('\0') {
        return 0;
    }
    let (clean, n) = sanitize_nul_text(s);
    *s = clean;
    n
}

pub(crate) fn prepare_node(mut node: Node, redact: bool, nuls: &mut NulSanitizationCounts) -> Node {
    if redact {
        node.body = redact_json_value(&node.body);
    }
    let mut c = 0u64;
    c += sanitize_in_place(&mut node.id);
    c += sanitize_in_place(&mut node.owner);
    for t in &mut node.tags {
        c += sanitize_in_place(t);
    }
    c += sanitize_nul_json(&mut node.body);
    nuls.add_nodes(c);
    node.version = node.version.max(1);
    node
}

fn prepare_tag_entry(mut e: NodeTagEntry, nuls: &mut NulSanitizationCounts) -> NodeTagEntry {
    let c = sanitize_in_place(&mut e.tag)
        + sanitize_in_place(&mut e.node_id)
        + sanitize_in_place(&mut e.source);
    nuls.add_tags(c);
    e
}

fn prepare_edge(mut e: Edge, nuls: &mut NulSanitizationCounts) -> Edge {
    let c = sanitize_in_place(&mut e.src)
        + sanitize_in_place(&mut e.dst)
        + sanitize_in_place(&mut e.kind);
    nuls.add_edges(c);
    e
}

pub(crate) fn prepare_event(mut ev: StoreEvent, redact: bool, nuls: &mut NulSanitizationCounts) -> StoreEvent {
    if redact {
        ev.payload = redact_json_value(&ev.payload);
    }
    let mut c = sanitize_in_place(&mut ev.kind)
        + sanitize_in_place(&mut ev.actor)
        + sanitize_in_place(&mut ev.target)
        + sanitize_nul_json(&mut ev.payload);
    if let Some(ref mut op_id) = ev.client_op_id {
        c += sanitize_in_place(op_id);
    }
    nuls.add_events(c);
    ev
}

pub(crate) fn redact_row_values(mut row: RowData, primary_key: Option<&str>) -> RowData {
    row.columns = row
        .columns
        .into_iter()
        .map(|(k, v)| {
            let rv = if primary_key == Some(k.as_str()) {
                v
            } else {
                redact_column_value(&k, v)
            };
            (k, rv)
        })
        .collect();
    row
}

fn prepare_row(
    row: RowData,
    spec: &TableSpec,
    affinity_inferred: bool,
    redact: bool,
    nuls: &mut NulSanitizationCounts,
) -> Result<RowData, String> {
    let mut cols = BTreeMap::new();
    let mut c = 0u64;
    for col in &spec.columns {
        let mut val = match row.columns.get(&col.name) {
            Some(v) => v.clone(),
            None if col.nullable => SqlVal::Null,
            None => match col.ty {
                ColType::Text => SqlVal::Text(String::new()),
                ColType::Int => SqlVal::Int(0),
                ColType::Real => SqlVal::Real(0.0),
                ColType::Bool => SqlVal::Bool(false),
                ColType::Blob => SqlVal::Blob(Vec::new()),
                ColType::Json => SqlVal::Json(Value::Null),
            },
        };
        if affinity_inferred {
            val = match (col.ty, val) {
                (ColType::Bool, SqlVal::Int(i)) => SqlVal::Bool(i != 0),
                (ColType::Json, SqlVal::Text(s)) => {
                    let parsed: Value = serde_json::from_str(&s).map_err(|e| {
                        format!(
                            "table '{}.{}': cannot parse affinity-inferred TEXT as JSON: {e}",
                            spec.name, col.name
                        )
                    })?;
                    SqlVal::Json(parsed)
                }
                (_, other) => other,
            };
        }
        if redact && col.name != spec.primary_key {
            val = redact_column_value(&col.name, val);
        }
        match &mut val {
            SqlVal::Text(s) => {
                c += sanitize_in_place(s);
                if affinity_inferred && s.contains("\\u0000") {
                    let t = s.trim();
                    if (t.starts_with('{') && t.ends_with('}'))
                        || (t.starts_with('[') && t.ends_with(']'))
                    {
                        if let Ok(mut parsed) = serde_json::from_str::<Value>(t) {
                            let jn = sanitize_nul_json(&mut parsed);
                            if jn > 0 {
                                if let Ok(enc) = serde_json::to_string(&parsed) {
                                    *s = enc;
                                    c += jn;
                                }
                            }
                        }
                    }
                }
            }
            SqlVal::Json(v) => c += sanitize_nul_json(v),
            _ => {}
        }
        cols.insert(col.name.clone(), val);
    }
    nuls.add_table_rows(c);
    let (version, updated_at) = if spec.versioned {
        (
            Some(row.version.unwrap_or(1).max(1)),
            Some(row.updated_at.unwrap_or(0)),
        )
    } else {
        (None, None)
    };
    Ok(RowData {
        columns: cols,
        version,
        updated_at,
    })
}

struct ProgressLogger {
    enabled: bool,
    last_emit: Instant,
    last_rows: u64,
}

impl ProgressLogger {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            last_emit: Instant::now(),
            last_rows: 0,
        }
    }

    fn note(&mut self, msg: &str) {
        if self.enabled {
            eprintln!("[mirror] {msg}");
            self.last_emit = Instant::now();
        }
    }

    fn reset_stage(&mut self) {
        self.last_rows = 0;
        self.last_emit = Instant::now();
    }

    fn tick(&mut self, stage: &str, done: u64, total: u64) {
        if !self.enabled {
            return;
        }
        if done.saturating_sub(self.last_rows) >= PROGRESS_ROW_STRIDE
            && self.last_emit.elapsed() >= PROGRESS_MIN_INTERVAL
        {
            eprintln!("[mirror] {stage}: {done}/{total}");
            self.last_rows = done;
            self.last_emit = Instant::now();
        }
    }
}

#[derive(Debug, Clone, Default)]
struct TargetSummary {
    active_nodes: u64,
    deleted_nodes: u64,
    node_tag_entries: u64,
    edges: u64,
    events: u64,
    max_event_seq: u64,
    head_seq: u64,
    events_floor_seq: u64,
    after_cursor: u64,
    blobs: u64,
}

impl TargetSummary {
    fn is_non_empty(&self) -> bool {
        self.active_nodes > 0
            || self.deleted_nodes > 0
            || self.node_tag_entries > 0
            || self.edges > 0
            || self.events > 0
            || self.head_seq > 0
            || self.blobs > 0
    }
}

#[derive(Debug, Default)]
struct EventHints {
    touched_nodes: bool,
    touched_edges: bool,
    /// `Some(pks)` when all mutations for the table carried valid PKs within cap; `None` for
    /// full table reconciliation.
    touched_tables: BTreeMap<String, Option<BTreeSet<String>>>,
}

impl EventHints {
    fn observe(&mut self, ev: &StoreEvent) {
        let Some(kind) = StoreEventKind::parse(&ev.kind) else {
            return;
        };
        match kind {
            StoreEventKind::NodePut
            | StoreEventKind::NodeDeleted
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved => self.touched_nodes = true,
            StoreEventKind::EdgePut | StoreEventKind::EdgeDeleted => self.touched_edges = true,
            StoreEventKind::TablePut
            | StoreEventKind::TablePatch
            | StoreEventKind::TableDeleted => {
                let tbl = ev
                    .payload
                    .get("table")
                    .and_then(Value::as_str)
                    .or_else(|| ev.target.split_once(':').map(|(t, _)| t));
                let Some(table) = tbl.filter(|s| !s.is_empty()) else {
                    return;
                };
                let pk = ev
                    .payload
                    .get("pk")
                    .and_then(Value::as_str)
                    .or_else(|| ev.target.split_once(':').map(|(_, p)| p));
                let slot = self
                    .touched_tables
                    .entry(table.to_string())
                    .or_insert_with(|| Some(BTreeSet::new()));
                if let Some(set) = slot {
                    match pk {
                        Some(p) if set.len() < MAX_TRACKED_TOUCHED_PKS => {
                            set.insert(p.to_string());
                        }
                        _ => *slot = None,
                    }
                }
            }
        }
    }
}

struct PagedCursor<T, C, F> {
    buf: VecDeque<T>,
    cursor: Option<C>,
    started: bool,
    done: bool,
    fetch: F,
}

impl<T, C, F> PagedCursor<T, C, F>
where
    F: FnMut(Option<&C>) -> Result<(Vec<T>, Option<C>), String>,
{
    fn new(fetch: F) -> Self {
        Self {
            buf: VecDeque::new(),
            cursor: None,
            started: false,
            done: false,
            fetch,
        }
    }

    fn peek(&mut self) -> Result<Option<&T>, String> {
        while self.buf.is_empty() && !self.done {
            if self.started && self.cursor.is_none() {
                self.done = true;
                break;
            }
            self.started = true;
            let (rows, next) = (self.fetch)(self.cursor.as_ref())?;
            self.cursor = next;
            if rows.is_empty() {
                self.done = true;
                break;
            }
            if self.cursor.is_none() {
                self.done = true;
            }
            self.buf.extend(rows);
        }
        Ok(self.buf.front())
    }

    fn pop(&mut self) -> Result<Option<T>, String> {
        let _ = self.peek()?;
        Ok(self.buf.pop_front())
    }
}

#[derive(Clone)]
struct SnapshotCheckpoint {
    meta_scope: String,
    source_store_uid: String,
    anchor_seq: u64,
    redact_secrets: bool,
    include_blobs: bool,
    base_bytes_synced: u64,
    base_nul_sanitized: u64,
}

struct MirrorCtx<'a> {
    source: &'a dyn StoreBackend,
    blob_reader: Option<&'a BlobReader<'a>>,
    target: &'a PostgresBackend,
    schema: String,
    scope: String,
    batch_size: usize,
    dry_run: bool,
    redact: bool,
    nuls: NulSanitizationCounts,
    bytes_synced: Cell<u64>,
    checkpoint: Option<SnapshotCheckpoint>,
    progress: ProgressLogger,
}

impl MirrorCtx<'_> {
    fn add_bytes_synced(&self, n: u64) {
        self.bytes_synced.set(self.bytes_synced.get().saturating_add(n));
    }

    fn record_batch_checkpoint(&self, stage: &str, cursor: Option<String>) -> Result<(), String> {
        let Some(ref cp) = self.checkpoint else {
            return Ok(());
        };
        let wm = MirrorWatermark {
            schema_version: MIRROR_WATERMARK_VERSION,
            mirror_events_seq: 0,
            mirror_nodes_updated_at: 0,
            redact_secrets: cp.redact_secrets,
            include_blobs: cp.include_blobs,
            source_store_uid: cp.source_store_uid.clone(),
            updated_at_ms: self.target.now_ms(),
            bytes_synced: cp.base_bytes_synced.saturating_add(self.bytes_synced.get()),
            nul_sanitized_total: cp.base_nul_sanitized.saturating_add(self.nuls.total),
            snapshot_complete: false,
            anchor_seq: cp.anchor_seq,
            checkpoint_stage: Some(stage.to_string()),
            checkpoint_cursor: cursor,
        };
        let meta_scope = cp.meta_scope.clone();
        self.run_tx("mirror_checkpoint", move |drv, sch, _scp| {
            let wm = wm.clone();
            let meta_scope = meta_scope.clone();
            Box::pin(async move {
                let meta_tbl = qualify_table(&sch, "store_meta")?;
                let wm_json = serde_json::to_string(&wm).map_err(|e| e.to_string())?;
                let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                upsert_meta_tx(
                    tx.as_mut(),
                    &meta_tbl,
                    &meta_scope,
                    MIRROR_WATERMARK_KEY,
                    &wm_json,
                )
                .await?;
                tx.commit().await?;
                Ok(())
            })
        })
    }

    fn run_tx<T, F>(&self, label: &'static str, f: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: Fn(
                Arc<dyn PgDriver>,
                String,
                String,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<T, ReadTxFailure>> + Send>,
            > + Send
            + 'static,
    {
        let drv = self.target.driver();
        let sch = self.schema.clone();
        let scp = self.scope.clone();
        self.target.run_async(async move {
            retry_read_tx(label, move || f(Arc::clone(&drv), sch.clone(), scp.clone())).await
        })
    }

    fn query_pg(
        &self,
        sql: String,
        params: Vec<PgValue>,
    ) -> Result<Vec<crate::driver::PgRow>, String> {
        let drv = self.target.driver();
        self.target
            .run_async(async move { drv.query(&sql, &params).await.map_err(String::from) })
    }
}

fn push_values_placeholders(sql: &mut String, rows: usize, cols: usize) {
    let mut idx = 1usize;
    for r in 0..rows {
        if r > 0 {
            sql.push_str(", ");
        }
        sql.push('(');
        for c in 0..cols {
            if c > 0 {
                sql.push_str(", ");
            }
            let _ = write!(sql, "${idx}");
            idx += 1;
        }
        sql.push(')');
    }
}

fn rows_per_stmt(cols: usize, batch_size: usize) -> usize {
    (MAX_PG_BIND_PARAMS / cols.max(1)).clamp(1, batch_size.max(1))
}

fn approx_json_bytes(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => 16,
        Value::String(s) => s.len() + 2,
        Value::Array(a) => 2 + a.iter().map(approx_json_bytes).sum::<usize>(),
        Value::Object(m) => {
            2 + m
                .iter()
                .map(|(k, val)| k.len() + 4 + approx_json_bytes(val))
                .sum::<usize>()
        }
    }
}

fn chunk_by_rows_and_bytes<T>(
    items: &[T],
    max_rows: usize,
    size_of: impl Fn(&T) -> usize,
) -> Vec<&[T]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < items.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < items.len() && end - start < max_rows {
            let sz = size_of(&items[end]);
            if end > start && bytes.saturating_add(sz) > MAX_TXN_BYTES {
                break;
            }
            bytes = bytes.saturating_add(sz);
            end += 1;
        }
        out.push(&items[start..end]);
        start = end;
    }
    out
}

async fn count_one_tx(
    tx: &mut dyn PgTx,
    sql: &str,
    params: &[PgValue],
) -> Result<u64, ReadTxFailure> {
    let rows = tx.query(sql, params).await?;
    Ok(rows.first().map(|r| r.get_u64(0)).transpose()?.unwrap_or(0))
}

async fn read_target_summary_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    include_blobs: bool,
) -> Result<TargetSummary, ReadTxFailure> {
    let sync = read_sync_meta_tx(tx, pg_schema, scope).await?;
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let nodes_tbl = qualify_table(pg_schema, "nodes")?;
    let tag_tbl = qualify_table(pg_schema, "node_tag_index")?;
    let edges_tbl = qualify_table(pg_schema, "edges")?;
    let events_tbl = qualify_table(pg_schema, "events")?;
    let ac_rows = tx
        .query(
            &format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2"),
            &[PgValue::text(scope), PgValue::text("after_cursor")],
        )
        .await?;
    let after_cursor = ac_rows
        .first()
        .map(|r| r.get_text(0))
        .transpose()?
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let active_nodes = count_one_tx(
        tx,
        &format!("SELECT COUNT(*) FROM {nodes_tbl} WHERE scope = $1 AND NOT deleted"),
        &[PgValue::text(scope)],
    )
    .await?;
    let deleted_nodes = count_one_tx(
        tx,
        &format!("SELECT COUNT(*) FROM {nodes_tbl} WHERE scope = $1 AND deleted"),
        &[PgValue::text(scope)],
    )
    .await?;
    let node_tag_entries = count_one_tx(
        tx,
        &format!("SELECT COUNT(*) FROM {tag_tbl} WHERE scope = $1"),
        &[PgValue::text(scope)],
    )
    .await?;
    let edges = count_one_tx(
        tx,
        &format!("SELECT COUNT(*) FROM {edges_tbl} WHERE scope = $1"),
        &[PgValue::text(scope)],
    )
    .await?;
    let ev_rows = tx
        .query(
            &format!("SELECT COUNT(*), COALESCE(MAX(seq), 0) FROM {events_tbl} WHERE scope = $1"),
            &[PgValue::text(scope)],
        )
        .await?;
    let (events, max_event_seq) = match ev_rows.first() {
        Some(r) => (r.get_u64(0)?, r.get_u64(1)?),
        None => (0, 0),
    };
    let blobs = if include_blobs {
        let blobs_tbl = qualify_table(pg_schema, "blobs")?;
        count_one_tx(
            tx,
            &format!(
                "SELECT COUNT(*) FROM {blobs_tbl} WHERE scope = $1 AND starts_with(path, 'blobs/')"
            ),
            &[PgValue::text(scope)],
        )
        .await?
    } else {
        0
    };
    Ok(TargetSummary {
        active_nodes,
        deleted_nodes,
        node_tag_entries,
        edges,
        events,
        max_event_seq,
        head_seq: sync.head_seq,
        events_floor_seq: sync.events_floor_seq,
        after_cursor,
        blobs,
    })
}

fn read_target_summary(ctx: &MirrorCtx<'_>, include_blobs: bool) -> Result<TargetSummary, String> {
    ctx.run_tx("mirror_summary", move |drv, sch, scp| {
        Box::pin(async move {
            let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
            let s = read_target_summary_tx(tx.as_mut(), &sch, &scp, include_blobs).await?;
            tx.commit().await?;
            Ok(s)
        })
    })
}

fn fetch_manifest(
    source: &dyn StoreBackend,
    include_blobs: bool,
) -> Result<StoreExportManifest, String> {
    match source.export(StoreExportRequest::Manifest { include_blobs })? {
        StoreExportResult::Manifest(m) => Ok(m),
        other => Err(format!(
            "unexpected store/export Manifest response: {other:?}"
        )),
    }
}

/// Streams a read-only snapshot/delta from `source` into `target` in bounded cursor pages,
/// returning a credential-free [`MirrorReport`] with truthful `parity_ok`.
pub fn mirror_store_backend_to_postgres(
    source: &dyn StoreBackend,
    target: &PostgresBackend,
    options: &MirrorOptions,
) -> Result<MirrorReport, String> {
    mirror_store_backend_to_postgres_with_blob_reader(source, target, options, None)
}

pub(crate) fn mirror_store_backend_to_postgres_with_blob_reader(
    source: &dyn StoreBackend,
    target: &PostgresBackend,
    options: &MirrorOptions,
    blob_reader: Option<&BlobReader<'_>>,
) -> Result<MirrorReport, String> {
    if std::ptr::addr_eq(source, target) {
        return Err(format!(
            "{}: source and target resolve to the same PostgresBackend instance",
            crate::migrate::E_SAME_ENDPOINT
        ));
    }
    let batch_size = options.batch_size.clamp(1, MAX_MIRROR_BATCH_SIZE);
    let meta_scope = mirror_meta_scope(target.scope())?;
    let mut prev_wm = read_mirror_watermark(target)?;
    let manifest = fetch_manifest(source, options.include_blobs)?;

    let mut ctx = MirrorCtx {
        source,
        blob_reader,
        target,
        schema: target.pg_schema().to_string(),
        scope: target.scope().to_string(),
        batch_size,
        dry_run: options.dry_run,
        redact: options.redact_secrets,
        nuls: NulSanitizationCounts::default(),
        bytes_synced: Cell::new(0),
        checkpoint: None,
        progress: ProgressLogger::new(options.emit_progress),
    };

    let mut before = read_target_summary(&ctx, options.include_blobs)?;
    if options.strict_target_fence || options.reset_target {
        let target_uid = ctx.run_tx("mirror_read_target_uid", |drv, sch, scp| {
            Box::pin(async move {
                let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                let sm = read_sync_meta_tx(tx.as_mut(), &sch, &scp).await?;
                tx.commit().await?;
                Ok(sm.store_uid)
            })
        })?;
        let conflict_reason = if let Some(ref wm) = prev_wm {
            if !wm.source_store_uid.is_empty()
                && !manifest.sync_meta.store_uid.is_empty()
                && wm.source_store_uid != manifest.sync_meta.store_uid
            {
                Some(format!(
                    "target watermark source_store_uid '{}' differs from source '{}'",
                    wm.source_store_uid, manifest.sync_meta.store_uid
                ))
            } else if wm.redact_secrets != options.redact_secrets {
                Some(format!(
                    "target watermark redact_secrets={} differs from requested {}",
                    wm.redact_secrets, options.redact_secrets
                ))
            } else if wm.include_blobs != options.include_blobs {
                Some(format!(
                    "target watermark include_blobs={} differs from requested {}",
                    wm.include_blobs, options.include_blobs
                ))
            } else {
                None
            }
        } else if before.is_non_empty()
            && !manifest.sync_meta.store_uid.is_empty()
            && target_uid != manifest.sync_meta.store_uid
        {
            Some(format!(
                "target scope is non-empty with store_uid '{target_uid}' (expected empty or '{}')",
                manifest.sync_meta.store_uid
            ))
        } else {
            None
        };
        if let Some(reason) = conflict_reason {
            if !options.reset_target {
                return Err(format!(
                    "{E_MIRROR_TARGET_CONFLICT}: {reason} (pass --reset-target to wipe and re-mirror)"
                ));
            }
            if !options.dry_run {
                reset_target_scope(target, &meta_scope)?;
                prev_wm = None;
                before = read_target_summary(&ctx, options.include_blobs)?;
            }
        } else if options.reset_target && !options.dry_run && (prev_wm.is_some() || before.is_non_empty()) {
            reset_target_scope(target, &meta_scope)?;
            prev_wm = None;
            before = read_target_summary(&ctx, options.include_blobs)?;
        }
    }

    let prev_snapshot_complete = prev_wm.as_ref().is_some_and(|w| w.snapshot_complete);
    let incremental = prev_wm.is_some() && prev_snapshot_complete;
    let prev_seq = prev_wm.as_ref().map_or(0, |w| w.mirror_events_seq);
    let prev_nodes_ts = prev_wm.as_ref().map_or(0, |w| w.mirror_nodes_updated_at);
    let prev_bytes_synced = prev_wm.as_ref().map_or(0, |w| w.bytes_synced);
    let prev_nul_sanitized = prev_wm.as_ref().map_or(0, |w| w.nul_sanitized_total);
    let redact_mode_changed = prev_wm
        .as_ref()
        .is_some_and(|w| w.redact_secrets != options.redact_secrets);
    let source_uid_changed = prev_wm.as_ref().is_some_and(|w| {
        !w.source_store_uid.is_empty()
            && !manifest.sync_meta.store_uid.is_empty()
            && w.source_store_uid != manifest.sync_meta.store_uid
    });
    let full_resync = !incremental || redact_mode_changed || source_uid_changed;
    let source_head = manifest.sync_meta.head_seq;
    let source_floor = manifest.sync_meta.events_floor_seq;
    let can_trust_events = !full_resync
        && prev_seq >= source_floor
        && prev_seq <= source_head
        && manifest
            .min_event_seq
            .is_none_or(|m| prev_seq.saturating_add(1) >= m);

    if options.set_replica_mode && !options.dry_run {
        set_replica_mode(target, true)?;
    }
    if (options.strict_target_fence || options.set_replica_mode)
        && !options.dry_run
        && !prev_snapshot_complete
    {
        ctx.checkpoint = Some(SnapshotCheckpoint {
            meta_scope: meta_scope.clone(),
            source_store_uid: manifest.sync_meta.store_uid.clone(),
            anchor_seq: source_head,
            redact_secrets: options.redact_secrets,
            include_blobs: options.include_blobs,
            base_bytes_synced: prev_bytes_synced,
            base_nul_sanitized: if full_resync { 0 } else { prev_nul_sanitized },
        });
        ctx.record_batch_checkpoint("start", None)?;
    }
    ctx.progress.note(&format!(
        "start source={} target={} incremental={incremental} dry_run={} redact={} batch_size={batch_size}",
        manifest.source_kind,
        target.redacted_url(),
        options.dry_run,
        options.redact_secrets,
    ));

    // 1. Events (also captures incremental mutation hints for untouched-table fast skip).
    let (delta_events, pruned_events, hints) = sync_events(
        &mut ctx,
        &manifest,
        &before,
        prev_seq,
        full_resync,
        can_trust_events,
    )?;

    // 2. Nodes (active + deleted tombstones).
    let (delta_nodes, removed_nodes, max_node_ts) = sync_nodes(
        &mut ctx,
        &manifest,
        &before,
        prev_nodes_ts,
        full_resync,
        can_trust_events && !hints.touched_nodes,
    )?;

    // 3. node_tag_index (preserving exact source + created_at metadata, live nodes only).
    let (delta_tags, deleted_tags, skipped_orphan_tags) = sync_tag_entries(
        &mut ctx,
        &manifest,
        &before,
        can_trust_events && !hints.touched_nodes && delta_nodes == 0 && removed_nodes == 0,
        !options.dry_run || (delta_nodes == 0 && removed_nodes == 0),
    )?;

    // 4. Edges.
    let (delta_edges, deleted_edges) = sync_edges(
        &mut ctx,
        &manifest,
        &before,
        can_trust_events && !hints.touched_edges,
    )?;

    // 5. Discovered non-builtin ORM tables.
    let extra_by_name: HashMap<&str, &TableSpec> = options
        .extra_tables
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();
    let mut tables_report = Vec::with_capacity(manifest.tables.len());
    for info in &manifest.tables {
        let override_spec = extra_by_name.get(info.spec.name.as_str()).copied();
        let hint = if !can_trust_events {
            TableHint::Untrusted
        } else {
            match hints.touched_tables.get(&info.spec.name) {
                None => TableHint::Untouched,
                Some(Some(pks)) => TableHint::Touched(pks),
                Some(None) => TableHint::Overflow,
            }
        };
        let rep = sync_table(&mut ctx, info, override_spec, full_resync, hint)?;
        tables_report.push(rep);
    }

    // 6. Optional blobs (`blobs/*`).
    let source_blobs = manifest.blobs.unwrap_or(0);
    let (delta_blobs, deleted_blobs) = if options.include_blobs {
        sync_blobs(&mut ctx, source_blobs, before.blobs)?
    } else {
        (0, 0)
    };

    // 7. Advance metadata & commit isolated watermark (only when !dry_run and parity holds).
    let tables_ok = tables_report.iter().all(|t| t.in_parity);
    let final_head = source_head.max(source_floor);
    let final_after_cursor = manifest.after_cursor;
    let run_bytes_synced = ctx.bytes_synced.get();
    let total_bytes_synced = prev_bytes_synced.saturating_add(run_bytes_synced);
    let total_nul_sanitized = (if full_resync { 0 } else { prev_nul_sanitized })
        .saturating_add(ctx.nuls.total);
    let preserve_uid = (options.preserve_store_uid && !manifest.sync_meta.store_uid.is_empty())
        .then(|| manifest.sync_meta.store_uid.clone());
    let wm = MirrorWatermark {
        schema_version: MIRROR_WATERMARK_VERSION,
        mirror_events_seq: final_head,
        mirror_nodes_updated_at: max_node_ts,
        redact_secrets: options.redact_secrets,
        include_blobs: options.include_blobs,
        source_store_uid: manifest.sync_meta.store_uid.clone(),
        updated_at_ms: target.now_ms(),
        bytes_synced: total_bytes_synced,
        nul_sanitized_total: total_nul_sanitized,
        snapshot_complete: true,
        anchor_seq: source_head,
        checkpoint_stage: None,
        checkpoint_cursor: None,
    };
    let include_blobs = options.include_blobs;
    let expected_tag_entries = manifest
        .node_tag_entries
        .saturating_sub(skipped_orphan_tags);
    let after = if options.dry_run {
        before
    } else {
        let expected = ExpectedCore {
            active_nodes: manifest.active_nodes,
            deleted_nodes: manifest.deleted_nodes,
            node_tag_entries: expected_tag_entries,
            edges: manifest.edges,
            events: manifest.events,
            head_seq: final_head,
            events_floor_seq: source_floor,
            after_cursor: final_after_cursor,
            blobs: source_blobs,
            include_blobs,
        };
        let summary = ctx.run_tx("mirror_finalize", move |drv, sch, scp| {
            let wm = wm.clone();
            let meta_scope = meta_scope.clone();
            let preserve_uid = preserve_uid.clone();
            Box::pin(async move {
                let meta_tbl = qualify_table(&sch, "store_meta")?;
                let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                if let Some(ref uid) = preserve_uid {
                    upsert_meta_tx(tx.as_mut(), &meta_tbl, &scp, "store_uid", uid).await?;
                }
                advance_meta_u64_tx(
                    tx.as_mut(),
                    &meta_tbl,
                    &scp,
                    "events_floor_seq",
                    source_floor,
                )
                .await?;
                advance_meta_u64_tx(tx.as_mut(), &meta_tbl, &scp, "head_seq", final_head).await?;
                advance_meta_u64_tx(
                    tx.as_mut(),
                    &meta_tbl,
                    &scp,
                    "after_cursor",
                    final_after_cursor,
                )
                .await?;
                let s = read_target_summary_tx(tx.as_mut(), &sch, &scp, include_blobs).await?;
                if tables_ok && expected.matches(&s) {
                    let wm_json = serde_json::to_string(&wm).map_err(|e| e.to_string())?;
                    tx.execute(
                        &format!(
                            "INSERT INTO {meta_tbl} (scope, key, value) VALUES ($1, $2, $3) \
                             ON CONFLICT (scope, key) DO UPDATE SET value = EXCLUDED.value"
                        ),
                        &[
                            PgValue::text(&meta_scope),
                            PgValue::text(MIRROR_WATERMARK_KEY),
                            PgValue::text(wm_json),
                        ],
                    )
                    .await?;
                }
                tx.commit().await?;
                Ok(s)
            })
        })?;
        target.advance_notified_seq(summary.head_seq);
        summary
    };

    let core_ok = ExpectedCore {
        active_nodes: manifest.active_nodes,
        deleted_nodes: manifest.deleted_nodes,
        node_tag_entries: expected_tag_entries,
        edges: manifest.edges,
        events: manifest.events,
        head_seq: final_head,
        events_floor_seq: source_floor,
        after_cursor: final_after_cursor,
        blobs: source_blobs,
        include_blobs,
    }
    .matches(&after);
    let dry_run_clean = !options.dry_run
        || (!redact_mode_changed
            && delta_nodes == 0
            && removed_nodes == 0
            && delta_tags == 0
            && deleted_tags == 0
            && delta_edges == 0
            && deleted_edges == 0
            && delta_events == 0
            && pruned_events == 0
            && (!include_blobs || (delta_blobs == 0 && deleted_blobs == 0)));
    let parity_ok = core_ok && tables_ok && dry_run_clean;

    ctx.progress.note(&format!(
        "done parity_ok={parity_ok} nodes={}/{} deleted={}/{} tags={}/{} edges={}/{} events={}/{} head_seq={} floor_seq={} nul_sanitized={}",
        after.active_nodes,
        manifest.active_nodes,
        after.deleted_nodes,
        manifest.deleted_nodes,
        after.node_tag_entries,
        manifest.node_tag_entries,
        after.edges,
        manifest.edges,
        after.events,
        manifest.events,
        after.head_seq,
        after.events_floor_seq,
        ctx.nuls.total,
    ));

    Ok(MirrorReport {
        schema: ctx.schema,
        scope: ctx.scope,
        target: target.redacted_url(),
        source_kind: manifest.source_kind,
        dry_run: options.dry_run,
        redact_secrets: options.redact_secrets,
        redact_mode_changed,
        include_blobs,
        incremental,
        prev_mirror_events_seq: prev_seq,
        prev_mirror_nodes_updated_at: prev_nodes_ts,
        source_nodes: manifest.active_nodes,
        mirrored_nodes: after.active_nodes,
        source_deleted_nodes: manifest.deleted_nodes,
        mirrored_deleted_nodes: after.deleted_nodes,
        delta_nodes,
        removed_nodes,
        source_node_tag_entries: manifest.node_tag_entries,
        mirrored_node_tag_entries: after.node_tag_entries,
        delta_node_tag_entries: delta_tags,
        deleted_node_tag_entries: deleted_tags,
        source_edges: manifest.edges,
        edges: after.edges,
        delta_edges,
        deleted_edges,
        source_events: manifest.events,
        mirrored_events: after.events,
        source_events_seq: final_head,
        events_seq: after.head_seq,
        source_events_floor_seq: source_floor,
        events_floor_seq: after.events_floor_seq,
        delta_events,
        pruned_events,
        source_after_cursor: final_after_cursor,
        after_cursor: after.after_cursor,
        source_blobs,
        mirrored_blobs: after.blobs,
        delta_blobs,
        deleted_blobs,
        nul_sanitized: ctx.nuls,
        tables: tables_report,
        bytes_synced: if options.dry_run {
            prev_bytes_synced
        } else {
            total_bytes_synced
        },
        op_dedupe_synced: 0,
        parity_ok,
    })
}

#[derive(Clone, Copy)]
struct ExpectedCore {
    active_nodes: u64,
    deleted_nodes: u64,
    node_tag_entries: u64,
    edges: u64,
    events: u64,
    head_seq: u64,
    events_floor_seq: u64,
    after_cursor: u64,
    blobs: u64,
    include_blobs: bool,
}

impl ExpectedCore {
    fn matches(&self, s: &TargetSummary) -> bool {
        s.active_nodes == self.active_nodes
            && s.deleted_nodes == self.deleted_nodes
            && s.node_tag_entries == self.node_tag_entries
            && s.edges == self.edges
            && s.events == self.events
            && s.head_seq == self.head_seq
            && s.events_floor_seq == self.events_floor_seq
            && s.after_cursor == self.after_cursor
            && (!self.include_blobs || s.blobs == self.blobs)
    }
}

fn sync_events(
    ctx: &mut MirrorCtx<'_>,
    manifest: &StoreExportManifest,
    before: &TargetSummary,
    prev_seq: u64,
    full_resync: bool,
    collect_hints: bool,
) -> Result<(u64, u64, EventHints), String> {
    let mut hints = EventHints::default();
    let source_floor = manifest.sync_meta.events_floor_seq;
    let source_head = manifest.sync_meta.head_seq;
    let pruned = if source_floor > 0 && before.events > 0 {
        let cutoff = i64::try_from(source_floor).unwrap_or(i64::MAX);
        if ctx.dry_run {
            let tbl = qualify_table(&ctx.schema, "events")?;
            let rows = ctx.query_pg(
                format!("SELECT COUNT(*) FROM {tbl} WHERE scope = $1 AND seq <= $2"),
                vec![PgValue::text(&ctx.scope), PgValue::int64(cutoff)],
            )?;
            rows.first().map(|r| r.get_u64(0)).transpose()?.unwrap_or(0)
        } else {
            ctx.run_tx("mirror_prune_events", move |drv, sch, scp| {
                Box::pin(async move {
                    let tbl = qualify_table(&sch, "events")?;
                    let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                    let n = tx
                        .execute(
                            &format!("DELETE FROM {tbl} WHERE scope = $1 AND seq <= $2"),
                            &[PgValue::text(&scp), PgValue::int64(cutoff)],
                        )
                        .await?;
                    tx.commit().await?;
                    Ok(n)
                })
            })?
        }
    } else {
        0
    };

    if ctx.dry_run && before.events == 0 && !collect_hints {
        return Ok((manifest.events, pruned, hints));
    }

    let start_after = if full_resync || before.head_seq < prev_seq {
        0
    } else {
        prev_seq
    };
    let mut delta = stream_events_from(
        ctx,
        start_after,
        source_head,
        manifest.events,
        before.max_event_seq,
        collect_hints.then_some(&mut hints),
    )?;

    // If an incremental pass still leaves a missing-event gap below source_head, backfill from 0.
    let expected_after = before.events.saturating_sub(pruned).saturating_add(delta);
    if start_after > 0 && expected_after < manifest.events {
        let extra = stream_events_from(
            ctx,
            0,
            start_after,
            manifest.events,
            before.max_event_seq,
            None,
        )?;
        delta = delta.saturating_add(extra);
    }
    Ok((delta, pruned, hints))
}

fn stream_events_from(
    ctx: &mut MirrorCtx<'_>,
    mut after_seq: u64,
    through_seq: u64,
    total_hint: u64,
    target_max_seq: u64,
    mut hints: Option<&mut EventHints>,
) -> Result<u64, String> {
    ctx.progress.reset_stage();
    let mut seen = 0u64;
    let mut delta = 0u64;
    loop {
        let (rows, next) = match ctx.source.export(StoreExportRequest::Events {
            after_seq,
            through_seq: Some(through_seq),
            limit: Some(ctx.batch_size),
        })? {
            StoreExportResult::Events { rows, next_cursor } => (rows, next_cursor),
            other => {
                return Err(format!(
                    "unexpected store/export Events response: {other:?}"
                ))
            }
        };
        if rows.is_empty() {
            break;
        }
        let page_min = rows.first().map_or(0, |e| e.seq);
        let page_max = rows.last().map_or(0, |e| e.seq);
        let existing = if page_min <= target_max_seq {
            load_target_events_range(ctx, page_min, page_max)?
        } else {
            HashMap::new()
        };
        let mut to_write = Vec::with_capacity(rows.len());
        for raw in rows {
            if let Some(ref mut h) = hints {
                h.observe(&raw);
            }
            let ev = prepare_event(raw, ctx.redact, &mut ctx.nuls);
            if existing.get(&ev.seq) != Some(&ev) {
                to_write.push(ev);
            }
            seen += 1;
        }
        if !to_write.is_empty() {
            delta = delta.saturating_add(to_write.len() as u64);
            if !ctx.dry_run {
                flush_events(ctx, to_write)?;
            }
        }
        ctx.progress.tick("events", seen, total_hint);
        match next {
            Some(c) => after_seq = c,
            None => break,
        }
    }
    Ok(delta)
}

fn load_target_events_range(
    ctx: &MirrorCtx<'_>,
    min_seq: u64,
    max_seq: u64,
) -> Result<HashMap<u64, StoreEvent>, String> {
    let tbl = qualify_table(&ctx.schema, "events")?;
    let mut out = HashMap::new();
    let mut cur = min_seq.saturating_sub(1);
    let hi = i64::try_from(max_seq).unwrap_or(i64::MAX);
    let lim = i64::try_from(ctx.batch_size.max(1)).unwrap_or(500);
    loop {
        let rows = ctx.query_pg(
            format!(
                "SELECT seq, kind, actor, target, payload, created_at, client_op_id \
                 FROM {tbl} WHERE scope = $1 AND seq > $2 AND seq <= $3 ORDER BY seq ASC LIMIT $4"
            ),
            vec![
                PgValue::text(&ctx.scope),
                PgValue::int64(i64::try_from(cur).unwrap_or(i64::MAX)),
                PgValue::int64(hi),
                PgValue::int64(lim),
            ],
        )?;
        let count = rows.len();
        for r in &rows {
            let seq = r.get_u64(0)?;
            cur = seq;
            out.insert(
                seq,
                StoreEvent {
                    seq,
                    kind: r.get_text(1)?,
                    actor: r.get_text(2)?,
                    target: r.get_text(3)?,
                    payload: r.get_jsonb(4)?,
                    created_at: r.get_i64(5)?,
                    client_op_id: r.get_opt_text(6)?,
                },
            );
        }
        if (count as i64) < lim || cur >= max_seq {
            break;
        }
    }
    Ok(out)
}

fn flush_events(ctx: &MirrorCtx<'_>, batch: Vec<StoreEvent>) -> Result<(), String> {
    let synced_bytes: u64 = batch
        .iter()
        .map(|e| (e.kind.len() + e.actor.len() + e.target.len() + approx_json_bytes(&e.payload) + 64) as u64)
        .sum();
    let last_cursor = batch.last().map(|e| e.seq.to_string());
    let max_rows = rows_per_stmt(8, ctx.batch_size);
    let batch = Arc::new(batch);
    ctx.run_tx("mirror_upsert_events", move |drv, sch, scp| {
        let batch = Arc::clone(&batch);
        Box::pin(async move {
            let tbl = qualify_table(&sch, "events")?;
            let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
            for chunk in chunk_by_rows_and_bytes(&batch, max_rows, |e| {
                e.kind.len() + e.actor.len() + e.target.len() + approx_json_bytes(&e.payload) + 64
            }) {
                let mut sql = format!(
                    "INSERT INTO {tbl} (scope, seq, kind, actor, target, payload, created_at, client_op_id) VALUES "
                );
                push_values_placeholders(&mut sql, chunk.len(), 8);
                sql.push_str(
                    " ON CONFLICT (scope, seq) DO UPDATE SET \
                     kind = EXCLUDED.kind, actor = EXCLUDED.actor, target = EXCLUDED.target, \
                     payload = EXCLUDED.payload, created_at = EXCLUDED.created_at, \
                     client_op_id = EXCLUDED.client_op_id",
                );
                let mut params = Vec::with_capacity(chunk.len() * 8);
                for ev in chunk {
                    params.push(PgValue::text(&scp));
                    params.push(PgValue::int64(i64::try_from(ev.seq).unwrap_or(i64::MAX)));
                    params.push(PgValue::text(&ev.kind));
                    params.push(PgValue::text(&ev.actor));
                    params.push(PgValue::text(&ev.target));
                    params.push(PgValue::jsonb(ev.payload.clone()));
                    params.push(PgValue::int64(ev.created_at));
                    params.push(PgValue::opt_text(ev.client_op_id.clone()));
                }
                tx.execute(&sql, &params).await?;
            }
            tx.commit().await?;
            Ok(())
        })
    })?;
    ctx.add_bytes_synced(synced_bytes);
    ctx.record_batch_checkpoint("events", last_cursor)
}

fn sync_nodes(
    ctx: &mut MirrorCtx<'_>,
    manifest: &StoreExportManifest,
    before: &TargetSummary,
    prev_nodes_ts: i64,
    full_resync: bool,
    hint_untouched: bool,
) -> Result<(u64, u64, i64), String> {
    let total_src = manifest.active_nodes.saturating_add(manifest.deleted_nodes);
    let total_tgt = before.active_nodes.saturating_add(before.deleted_nodes);
    let max_ts = manifest
        .max_node_updated_at
        .unwrap_or(prev_nodes_ts)
        .max(prev_nodes_ts);

    if hint_untouched
        && before.active_nodes == manifest.active_nodes
        && before.deleted_nodes == manifest.deleted_nodes
        && manifest.max_node_updated_at.unwrap_or(0) <= prev_nodes_ts
    {
        return Ok((0, 0, max_ts));
    }
    if ctx.dry_run && total_tgt == 0 {
        return Ok((total_src, 0, max_ts));
    }
    if !full_resync && total_tgt > 0 {
        let (delta, proj_active, proj_deleted, seen_max) =
            sync_nodes_since(ctx, before, prev_nodes_ts, total_src)?;
        if proj_active == manifest.active_nodes && proj_deleted == manifest.deleted_nodes {
            return Ok((delta, 0, max_ts.max(seen_max)));
        }
        // Counts still diverge (e.g. clock skew or hard-deleted row): run full merge-join.
        let (m_delta, removed, m_max) = sync_nodes_merge(ctx, total_src, total_tgt == 0)?;
        let out_delta = if ctx.dry_run {
            m_delta
        } else {
            delta.saturating_add(m_delta)
        };
        return Ok((out_delta, removed, max_ts.max(m_max)));
    }
    let (delta, removed, m_max) = sync_nodes_merge(ctx, total_src, total_tgt == 0)?;
    Ok((delta, removed, max_ts.max(m_max)))
}

fn sync_nodes_since(
    ctx: &mut MirrorCtx<'_>,
    before: &TargetSummary,
    min_updated_at: i64,
    total_hint: u64,
) -> Result<(u64, u64, u64, i64), String> {
    ctx.progress.reset_stage();
    let tbl = qualify_table(&ctx.schema, "nodes")?;
    let mut after_id: Option<String> = None;
    let mut delta = 0u64;
    let mut seen = 0u64;
    let mut max_ts = min_updated_at;
    let mut proj_active = before.active_nodes;
    let mut proj_deleted = before.deleted_nodes;
    loop {
        let (rows, next) = match ctx.source.export(StoreExportRequest::Nodes {
            after_id,
            min_updated_at: Some(min_updated_at),
            limit: Some(ctx.batch_size),
        })? {
            StoreExportResult::Nodes { rows, next_cursor } => (rows, next_cursor),
            other => return Err(format!("unexpected store/export Nodes response: {other:?}")),
        };
        if rows.is_empty() {
            break;
        }
        let prepared: Vec<Node> = rows
            .into_iter()
            .map(|n| {
                max_ts = max_ts.max(n.updated_at);
                prepare_node(n, ctx.redact, &mut ctx.nuls)
            })
            .collect();
        let ids: Vec<String> = prepared.iter().map(|n| n.id.clone()).collect();
        let pg_rows = ctx.query_pg(
            format!(
                "SELECT id, tags, owner, body, version, updated_at, deleted \
                 FROM {tbl} WHERE scope = $1 AND id = ANY($2)"
            ),
            vec![PgValue::text(&ctx.scope), PgValue::text_array(ids)],
        )?;
        let mut existing = HashMap::with_capacity(pg_rows.len());
        for r in &pg_rows {
            let n = row_to_node(r)?;
            existing.insert(n.id.clone(), n);
        }
        let mut to_write = Vec::new();
        for node in prepared {
            match existing.get(&node.id) {
                Some(prev) if prev == &node => {}
                Some(prev) => {
                    if prev.deleted != node.deleted {
                        if node.deleted {
                            proj_active = proj_active.saturating_sub(1);
                            proj_deleted = proj_deleted.saturating_add(1);
                        } else {
                            proj_deleted = proj_deleted.saturating_sub(1);
                            proj_active = proj_active.saturating_add(1);
                        }
                    }
                    to_write.push(node);
                }
                None => {
                    if node.deleted {
                        proj_deleted = proj_deleted.saturating_add(1);
                    } else {
                        proj_active = proj_active.saturating_add(1);
                    }
                    to_write.push(node);
                }
            }
            seen += 1;
        }
        if !to_write.is_empty() {
            delta = delta.saturating_add(to_write.len() as u64);
            if !ctx.dry_run {
                flush_nodes(ctx, to_write, Vec::new())?;
            }
        }
        ctx.progress.tick("nodes", seen, total_hint);
        match next {
            Some(c) => after_id = Some(c),
            None => break,
        }
    }
    Ok((delta, proj_active, proj_deleted, max_ts))
}

fn sync_nodes_merge(
    ctx: &mut MirrorCtx<'_>,
    total_hint: u64,
    target_empty: bool,
) -> Result<(u64, u64, i64), String> {
    ctx.progress.reset_stage();
    let source = ctx.source;
    let target = ctx.target;
    let batch_size = ctx.batch_size;
    let tbl = qualify_table(&ctx.schema, "nodes")?;
    let scope = ctx.scope.clone();
    let mut src_cur = PagedCursor::new(|after: Option<&String>| {
        match source.export(StoreExportRequest::Nodes {
            after_id: after.cloned(),
            min_updated_at: None,
            limit: Some(batch_size),
        })? {
            StoreExportResult::Nodes { rows, next_cursor } => Ok((rows, next_cursor)),
            other => Err(format!("unexpected store/export Nodes response: {other:?}")),
        }
    });
    let mut tgt_cur = PagedCursor::new(|after: Option<&String>| {
        if target_empty {
            return Ok((Vec::new(), None));
        }
        let mut sql = format!(
            "SELECT id, tags, owner, body, version, updated_at, deleted \
             FROM {tbl} WHERE scope = $1"
        );
        let mut params = vec![PgValue::text(&scope)];
        if let Some(c) = after {
            params.push(PgValue::text(c));
            sql.push_str(&format!(" AND id COLLATE \"C\" > ${}", params.len()));
        }
        params.push(PgValue::int64((batch_size + 1) as i64));
        sql.push_str(&format!(
            " ORDER BY id COLLATE \"C\" ASC LIMIT ${}",
            params.len()
        ));
        let drv = target.driver();
        let pg_rows = target
            .run_async(async move { drv.query(&sql, &params).await.map_err(String::from) })?;
        let mut rows = pg_rows
            .iter()
            .map(row_to_node)
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = rows.len() > batch_size;
        rows.truncate(batch_size);
        let next = has_more
            .then(|| rows.last().map(|n| n.id.clone()))
            .flatten();
        Ok((rows, next))
    });

    let mut upserts = Vec::new();
    let mut deletes = Vec::new();
    let mut delta = 0u64;
    let mut removed = 0u64;
    let mut seen = 0u64;
    let mut max_ts = 0i64;
    loop {
        let ord = match (src_cur.peek()?, tgt_cur.peek()?) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(s), Some(t)) => s.id.cmp(&t.id),
        };
        match ord {
            Ordering::Less => {
                let raw = src_cur.pop()?.expect("peeked");
                max_ts = max_ts.max(raw.updated_at);
                upserts.push(prepare_node(raw, ctx.redact, &mut ctx.nuls));
                delta += 1;
                seen += 1;
            }
            Ordering::Greater => {
                let t = tgt_cur.pop()?.expect("peeked");
                deletes.push(t.id);
                removed += 1;
            }
            Ordering::Equal => {
                let raw = src_cur.pop()?.expect("peeked");
                let t = tgt_cur.pop()?.expect("peeked");
                max_ts = max_ts.max(raw.updated_at);
                let s = prepare_node(raw, ctx.redact, &mut ctx.nuls);
                if s != t {
                    upserts.push(s);
                    delta += 1;
                }
                seen += 1;
            }
        }
        if upserts.len() + deletes.len() >= batch_size {
            if !ctx.dry_run {
                flush_nodes(
                    ctx,
                    std::mem::take(&mut upserts),
                    std::mem::take(&mut deletes),
                )?;
            } else {
                upserts.clear();
                deletes.clear();
            }
            ctx.progress.tick("nodes", seen, total_hint);
        }
    }
    if !ctx.dry_run && (!upserts.is_empty() || !deletes.is_empty()) {
        flush_nodes(ctx, upserts, deletes)?;
    }
    Ok((delta, removed, max_ts))
}

fn flush_nodes(
    ctx: &MirrorCtx<'_>,
    upserts: Vec<Node>,
    deletes: Vec<String>,
) -> Result<(), String> {
    let synced_bytes: u64 = upserts
        .iter()
        .map(|n| {
            let tag_len: usize = n.tags.iter().map(String::len).sum();
            (n.id.len() + n.owner.len() + tag_len + approx_json_bytes(&n.body) + 64) as u64
        })
        .sum();
    let last_cursor = upserts.last().map(|n| n.id.clone());
    let max_rows = rows_per_stmt(8, ctx.batch_size);
    let upserts = Arc::new(upserts);
    let deletes = Arc::new(deletes);
    ctx.run_tx("mirror_upsert_nodes", move |drv, sch, scp| {
        let upserts = Arc::clone(&upserts);
        let deletes = Arc::clone(&deletes);
        Box::pin(async move {
            let tbl = qualify_table(&sch, "nodes")?;
            let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
            for id in deletes.iter() {
                tx.execute(
                    &format!("DELETE FROM {tbl} WHERE scope = $1 AND id = $2"),
                    &[PgValue::text(&scp), PgValue::text(id)],
                )
                .await?;
            }
            for chunk in chunk_by_rows_and_bytes(&upserts, max_rows, |n| {
                n.id.len()
                    + n.owner.len()
                    + n.tags.iter().map(String::len).sum::<usize>()
                    + approx_json_bytes(&n.body)
                    + 64
            }) {
                let mut sql = format!(
                    "INSERT INTO {tbl} (scope, id, tags, owner, body, version, updated_at, deleted) VALUES "
                );
                push_values_placeholders(&mut sql, chunk.len(), 8);
                sql.push_str(
                    " ON CONFLICT (scope, id) DO UPDATE SET \
                     tags = EXCLUDED.tags, owner = EXCLUDED.owner, body = EXCLUDED.body, \
                     version = EXCLUDED.version, updated_at = EXCLUDED.updated_at, \
                     deleted = EXCLUDED.deleted",
                );
                let mut params = Vec::with_capacity(chunk.len() * 8);
                for n in chunk {
                    params.push(PgValue::text(&scp));
                    params.push(PgValue::text(&n.id));
                    params.push(PgValue::text_array(n.tags.clone()));
                    params.push(PgValue::text(&n.owner));
                    params.push(PgValue::jsonb(n.body.clone()));
                    params.push(PgValue::int64(i64::try_from(n.version).unwrap_or(i64::MAX)));
                    params.push(PgValue::int64(n.updated_at));
                    params.push(PgValue::bool(n.deleted));
                }
                tx.execute(&sql, &params).await?;
            }
            tx.commit().await?;
            Ok(())
        })
    })?;
    ctx.add_bytes_synced(synced_bytes);
    ctx.record_batch_checkpoint("nodes", last_cursor)
}

fn load_live_node_ids_for_tag_page(
    target: &PostgresBackend,
    nodes_tbl: &str,
    scope: &str,
    rows: &[NodeTagEntry],
) -> Result<HashSet<String>, String> {
    let distinct_ids: Vec<String> = rows
        .iter()
        .map(|e| sanitize_nul_text(&e.node_id).0)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if distinct_ids.is_empty() {
        return Ok(HashSet::new());
    }
    let sql = format!(
        "SELECT id FROM {nodes_tbl} WHERE scope = $1 AND id = ANY($2::TEXT[]) AND NOT deleted"
    );
    let params = vec![PgValue::text(scope), PgValue::text_array(distinct_ids)];
    let drv = target.driver();
    let pg_rows =
        target.run_async(async move { drv.query(&sql, &params).await.map_err(String::from) })?;
    let mut live = HashSet::with_capacity(pg_rows.len());
    for r in &pg_rows {
        live.insert(r.get_text(0)?);
    }
    Ok(live)
}

fn sync_tag_entries(
    ctx: &mut MirrorCtx<'_>,
    manifest: &StoreExportManifest,
    before: &TargetSummary,
    hint_untouched: bool,
    filter_live_nodes: bool,
) -> Result<(u64, u64, u64), String> {
    if hint_untouched && before.node_tag_entries == manifest.node_tag_entries {
        return Ok((0, 0, 0));
    }
    if ctx.dry_run && !filter_live_nodes && before.node_tag_entries == 0 {
        return Ok((manifest.node_tag_entries, 0, 0));
    }
    ctx.progress.reset_stage();
    let target_empty = before.node_tag_entries == 0;
    let source = ctx.source;
    let target = ctx.target;
    let batch_size = ctx.batch_size;
    let tbl = qualify_table(&ctx.schema, "node_tag_index")?;
    let nodes_tbl = qualify_table(&ctx.schema, "nodes")?;
    let scope = ctx.scope.clone();
    let skipped_orphans = Cell::new(0u64);
    let mut src_cur = PagedCursor::new(|after: Option<&ExportTagCursor>| {
        let mut cur_after = after.cloned();
        loop {
            let (rows, next_cursor) = match source.export(StoreExportRequest::NodeTagEntries {
                after: cur_after,
                limit: Some(batch_size),
            })? {
                StoreExportResult::NodeTagEntries { rows, next_cursor } => (rows, next_cursor),
                other => {
                    return Err(format!(
                        "unexpected store/export NodeTagEntries response: {other:?}"
                    ));
                }
            };
            if rows.is_empty() || !filter_live_nodes {
                return Ok((rows, next_cursor));
            }
            // Enforce the PostgreSQL live-only `node_tag_index` invariant at the import boundary
            // so unfiltered exports cannot persist rows for soft-deleted or absent nodes.
            let live_ids = load_live_node_ids_for_tag_page(target, &nodes_tbl, &scope, &rows)?;
            let mut live_rows = Vec::with_capacity(rows.len());
            let mut dropped = 0u64;
            for entry in rows {
                let (clean_id, _) = sanitize_nul_text(&entry.node_id);
                if live_ids.contains(&clean_id) {
                    live_rows.push(entry);
                } else {
                    dropped = dropped.saturating_add(1);
                }
            }
            skipped_orphans.set(skipped_orphans.get().saturating_add(dropped));
            if !live_rows.is_empty() || next_cursor.is_none() {
                return Ok((live_rows, next_cursor));
            }
            cur_after = next_cursor;
        }
    });
    let mut tgt_cur = PagedCursor::new(|after: Option<&ExportTagCursor>| {
        if target_empty {
            return Ok((Vec::new(), None));
        }
        let mut sql =
            format!("SELECT tag, node_id, source, created_at FROM {tbl} WHERE scope = $1");
        let mut params = vec![PgValue::text(&scope)];
        if let Some(c) = after {
            params.push(PgValue::text(&c.tag));
            params.push(PgValue::text(&c.node_id));
            sql.push_str(
                " AND (tag COLLATE \"C\" > $2 OR (tag COLLATE \"C\" = $2 AND node_id COLLATE \"C\" > $3))",
            );
        }
        params.push(PgValue::int64((batch_size + 1) as i64));
        sql.push_str(&format!(
            " ORDER BY tag COLLATE \"C\" ASC, node_id COLLATE \"C\" ASC LIMIT ${}",
            params.len()
        ));
        let drv = target.driver();
        let pg_rows = target
            .run_async(async move { drv.query(&sql, &params).await.map_err(String::from) })?;
        let mut rows = Vec::with_capacity(pg_rows.len());
        for r in &pg_rows {
            rows.push(NodeTagEntry {
                tag: r.get_text(0)?,
                node_id: r.get_text(1)?,
                source: r.get_text(2)?,
                created_at: r.get_i64(3)?,
            });
        }
        let has_more = rows.len() > batch_size;
        rows.truncate(batch_size);
        let next = has_more
            .then(|| {
                rows.last().map(|e| ExportTagCursor {
                    tag: e.tag.clone(),
                    node_id: e.node_id.clone(),
                })
            })
            .flatten();
        Ok((rows, next))
    });

    let mut upserts = Vec::new();
    let mut deletes: Vec<(String, String)> = Vec::new();
    let mut delta = 0u64;
    let mut deleted = 0u64;
    let mut seen = 0u64;
    loop {
        let ord = match (src_cur.peek()?, tgt_cur.peek()?) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(s), Some(t)) => (&s.tag, &s.node_id).cmp(&(&t.tag, &t.node_id)),
        };
        match ord {
            Ordering::Less => {
                let s = prepare_tag_entry(src_cur.pop()?.expect("peeked"), &mut ctx.nuls);
                upserts.push(s);
                delta += 1;
                seen += 1;
            }
            Ordering::Greater => {
                let t = tgt_cur.pop()?.expect("peeked");
                deletes.push((t.tag, t.node_id));
                deleted += 1;
            }
            Ordering::Equal => {
                let s = prepare_tag_entry(src_cur.pop()?.expect("peeked"), &mut ctx.nuls);
                let t = tgt_cur.pop()?.expect("peeked");
                if s != t {
                    upserts.push(s);
                    delta += 1;
                }
                seen += 1;
            }
        }
        if upserts.len() + deletes.len() >= batch_size {
            if !ctx.dry_run {
                flush_tag_entries(
                    ctx,
                    std::mem::take(&mut upserts),
                    std::mem::take(&mut deletes),
                )?;
            } else {
                upserts.clear();
                deletes.clear();
            }
            ctx.progress
                .tick("node_tag_index", seen, manifest.node_tag_entries);
        }
    }
    if !ctx.dry_run && (!upserts.is_empty() || !deletes.is_empty()) {
        flush_tag_entries(ctx, upserts, deletes)?;
    }
    Ok((delta, deleted, skipped_orphans.get()))
}

fn flush_tag_entries(
    ctx: &MirrorCtx<'_>,
    upserts: Vec<NodeTagEntry>,
    deletes: Vec<(String, String)>,
) -> Result<(), String> {
    let synced_bytes: u64 = upserts
        .iter()
        .map(|e| (e.tag.len() + e.node_id.len() + e.source.len() + 32) as u64)
        .sum();
    let last_cursor = upserts.last().map(|e| format!("{}:{}", e.tag, e.node_id));
    let max_rows = rows_per_stmt(5, ctx.batch_size);
    let upserts = Arc::new(upserts);
    let deletes = Arc::new(deletes);
    ctx.run_tx("mirror_upsert_tags", move |drv, sch, scp| {
        let upserts = Arc::clone(&upserts);
        let deletes = Arc::clone(&deletes);
        Box::pin(async move {
            let tbl = qualify_table(&sch, "node_tag_index")?;
            let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
            for (tag, node_id) in deletes.iter() {
                tx.execute(
                    &format!(
                        "DELETE FROM {tbl} WHERE scope = $1 AND node_id = $2 AND tag = ANY($3)"
                    ),
                    &[
                        PgValue::text(&scp),
                        PgValue::text(node_id),
                        PgValue::text_array(vec![tag.clone()]),
                    ],
                )
                .await?;
            }
            for chunk in chunk_by_rows_and_bytes(&upserts, max_rows, |e| {
                e.tag.len() + e.node_id.len() + e.source.len() + 32
            }) {
                let mut sql =
                    format!("INSERT INTO {tbl} (scope, tag, node_id, source, created_at) VALUES ");
                push_values_placeholders(&mut sql, chunk.len(), 5);
                sql.push_str(
                    " ON CONFLICT (scope, tag, node_id) DO UPDATE SET \
                     source = EXCLUDED.source, created_at = EXCLUDED.created_at",
                );
                let mut params = Vec::with_capacity(chunk.len() * 5);
                for e in chunk {
                    params.push(PgValue::text(&scp));
                    params.push(PgValue::text(&e.tag));
                    params.push(PgValue::text(&e.node_id));
                    params.push(PgValue::text(&e.source));
                    params.push(PgValue::int64(e.created_at));
                }
                tx.execute(&sql, &params).await?;
            }
            tx.commit().await?;
            Ok(())
        })
    })?;
    ctx.add_bytes_synced(synced_bytes);
    ctx.record_batch_checkpoint("node_tags", last_cursor)
}

fn sync_edges(
    ctx: &mut MirrorCtx<'_>,
    manifest: &StoreExportManifest,
    before: &TargetSummary,
    hint_untouched: bool,
) -> Result<(u64, u64), String> {
    if hint_untouched && before.edges == manifest.edges {
        return Ok((0, 0));
    }
    if ctx.dry_run && before.edges == 0 {
        return Ok((manifest.edges, 0));
    }
    ctx.progress.reset_stage();
    let target_empty = before.edges == 0;
    let source = ctx.source;
    let target = ctx.target;
    let batch_size = ctx.batch_size;
    let tbl = qualify_table(&ctx.schema, "edges")?;
    let scope = ctx.scope.clone();
    let mut src_cur = PagedCursor::new(|after: Option<&ExportEdgeCursor>| {
        match source.export(StoreExportRequest::Edges {
            after: after.cloned(),
            limit: Some(batch_size),
        })? {
            StoreExportResult::Edges { rows, next_cursor } => Ok((rows, next_cursor)),
            other => Err(format!("unexpected store/export Edges response: {other:?}")),
        }
    });
    let mut tgt_cur = PagedCursor::new(|after: Option<&ExportEdgeCursor>| {
        if target_empty {
            return Ok((Vec::new(), None));
        }
        let mut sql = format!("SELECT src, dst, kind, created_at FROM {tbl} WHERE scope = $1");
        let mut params = vec![PgValue::text(&scope)];
        if let Some(c) = after {
            params.push(PgValue::text(&c.src));
            params.push(PgValue::text(&c.dst));
            params.push(PgValue::text(&c.kind));
            sql.push_str(
                " AND (src COLLATE \"C\" > $2 \
                       OR (src COLLATE \"C\" = $2 AND dst COLLATE \"C\" > $3) \
                       OR (src COLLATE \"C\" = $2 AND dst COLLATE \"C\" = $3 AND kind COLLATE \"C\" > $4))",
            );
        }
        params.push(PgValue::int64((batch_size + 1) as i64));
        sql.push_str(&format!(
            " ORDER BY src COLLATE \"C\" ASC, dst COLLATE \"C\" ASC, kind COLLATE \"C\" ASC LIMIT ${}",
            params.len()
        ));
        let drv = target.driver();
        let pg_rows = target
            .run_async(async move { drv.query(&sql, &params).await.map_err(String::from) })?;
        let mut rows = Vec::with_capacity(pg_rows.len());
        for r in &pg_rows {
            rows.push(Edge {
                src: r.get_text(0)?,
                dst: r.get_text(1)?,
                kind: r.get_text(2)?,
                created_at: r.get_i64(3)?,
            });
        }
        let has_more = rows.len() > batch_size;
        rows.truncate(batch_size);
        let next = has_more
            .then(|| {
                rows.last().map(|e| ExportEdgeCursor {
                    src: e.src.clone(),
                    dst: e.dst.clone(),
                    kind: e.kind.clone(),
                })
            })
            .flatten();
        Ok((rows, next))
    });

    let mut upserts = Vec::new();
    let mut deletes: Vec<(String, String, String)> = Vec::new();
    let mut delta = 0u64;
    let mut deleted = 0u64;
    let mut seen = 0u64;
    loop {
        let ord = match (src_cur.peek()?, tgt_cur.peek()?) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(s), Some(t)) => (&s.src, &s.dst, &s.kind).cmp(&(&t.src, &t.dst, &t.kind)),
        };
        match ord {
            Ordering::Less => {
                upserts.push(prepare_edge(src_cur.pop()?.expect("peeked"), &mut ctx.nuls));
                delta += 1;
                seen += 1;
            }
            Ordering::Greater => {
                let t = tgt_cur.pop()?.expect("peeked");
                deletes.push((t.src, t.dst, t.kind));
                deleted += 1;
            }
            Ordering::Equal => {
                let s = prepare_edge(src_cur.pop()?.expect("peeked"), &mut ctx.nuls);
                let t = tgt_cur.pop()?.expect("peeked");
                if s != t {
                    upserts.push(s);
                    delta += 1;
                }
                seen += 1;
            }
        }
        if upserts.len() + deletes.len() >= batch_size {
            if !ctx.dry_run {
                flush_edges(
                    ctx,
                    std::mem::take(&mut upserts),
                    std::mem::take(&mut deletes),
                )?;
            } else {
                upserts.clear();
                deletes.clear();
            }
            ctx.progress.tick("edges", seen, manifest.edges);
        }
    }
    if !ctx.dry_run && (!upserts.is_empty() || !deletes.is_empty()) {
        flush_edges(ctx, upserts, deletes)?;
    }
    Ok((delta, deleted))
}

fn flush_edges(
    ctx: &MirrorCtx<'_>,
    upserts: Vec<Edge>,
    deletes: Vec<(String, String, String)>,
) -> Result<(), String> {
    let synced_bytes: u64 = upserts
        .iter()
        .map(|e| (e.src.len() + e.dst.len() + e.kind.len() + 32) as u64)
        .sum();
    let last_cursor = upserts
        .last()
        .map(|e| format!("{}:{}:{}", e.src, e.dst, e.kind));
    let max_rows = rows_per_stmt(5, ctx.batch_size);
    let upserts = Arc::new(upserts);
    let deletes = Arc::new(deletes);
    ctx.run_tx("mirror_upsert_edges", move |drv, sch, scp| {
        let upserts = Arc::clone(&upserts);
        let deletes = Arc::clone(&deletes);
        Box::pin(async move {
            let tbl = qualify_table(&sch, "edges")?;
            let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
            for (src, dst, kind) in deletes.iter() {
                tx.execute(
                    &format!(
                        "DELETE FROM {tbl} WHERE scope = $1 AND src = $2 AND dst = $3 AND kind = $4"
                    ),
                    &[
                        PgValue::text(&scp),
                        PgValue::text(src),
                        PgValue::text(dst),
                        PgValue::text(kind),
                    ],
                )
                .await?;
            }
            for chunk in chunk_by_rows_and_bytes(&upserts, max_rows, |e| {
                e.src.len() + e.dst.len() + e.kind.len() + 32
            }) {
                let mut sql =
                    format!("INSERT INTO {tbl} (scope, src, dst, kind, created_at) VALUES ");
                push_values_placeholders(&mut sql, chunk.len(), 5);
                sql.push_str(
                    " ON CONFLICT (scope, src, dst, kind) DO UPDATE SET created_at = EXCLUDED.created_at",
                );
                let mut params = Vec::with_capacity(chunk.len() * 5);
                for e in chunk {
                    params.push(PgValue::text(&scp));
                    params.push(PgValue::text(&e.src));
                    params.push(PgValue::text(&e.dst));
                    params.push(PgValue::text(&e.kind));
                    params.push(PgValue::int64(e.created_at));
                }
                tx.execute(&sql, &params).await?;
            }
            tx.commit().await?;
            Ok(())
        })
    })?;
    ctx.add_bytes_synced(synced_bytes);
    ctx.record_batch_checkpoint("edges", last_cursor)
}
