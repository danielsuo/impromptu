//! Pure zero-I/O shared `Store` constants, formatting/path/target/caller/tag/export helpers,
//! commit-pipeline & read-authorization traits, [`AttachedBackend`], and command-backend bindings.

use super::backend::StoreBackend;
use super::orm::{RowData, SqlVal};
use super::seam::{
    canonical_store_path_str_with, is_memory_target, is_remote_store_target, redact_store_uri,
    redact_uri_passwords_in_text, trusted_entry_opt_str, PipelineFut, StoreBackendExt, StoreTarget,
};
use super::watch::StoreWatchFilter;
use super::wire::{
    is_actor_principal, is_store_principal, normalize_tag, opt_trimmed, validate_id, Caller,
    CommitCallerAuth, CommitError, CommitMeta, CommitOp, CommitResult, Handle, Node, NodeTagEntry,
    Precondition, StoreEvent, StoreRead, StoreReadResult, DEFAULT_HUMAN_PRINCIPAL, STORE_PRINCIPAL,
};
use crate::tool::trust::TRUSTED_STORES_KEY;
use crate::{lock_or_recover, Event, StateFn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

// ── Shared pure constants ─────────────────────────────────────────────────────────────────────

/// Canonical alias used for a single primary `[store]` attachment.
pub const DEFAULT_STORE_ALIAS: &str = "default";

/// Default local SQLite database filename when no explicit path is configured.
pub const DEFAULT_STORE_DB_NAME: &str = "store.db";

/// Error substring emitted when a host build omits an optional in-process backend driver feature.
pub const DRIVERLESS_BACKEND_ERR_MARKER: &str = "compiled without the '";

/// Environment variable carrying the configured store scope for OOP backend children.
pub const STORE_BACKEND_ENV_SCOPE: &str = "IMP_STORE_SCOPE";

/// Trusted host/UI-only 32-byte hex secret env var (never passed in `argv`, scrubbed from
/// untrusted child processes and shell env passthrough).
pub const STORE_ADMIN_TOKEN_ENV: &str = "IMP_STORE_ADMIN_TOKEN";

/// Per-principal capability token env var (`"<principal>.<hex_hmac_sha256(secret, scope||0x00||principal)>"`).
pub const STORE_AUTH_TOKEN_ENV: &str = "IMP_STORE_AUTH_TOKEN";

/// Explicit authentication scope env var honored by store RPC servers.
pub const STORE_AUTH_SCOPE_ENV: &str = "IMP_STORE_AUTH_SCOPE";

/// Path-separated directory list searched for out-of-process store-scoped plugins.
pub const STORE_PLUGIN_ROOTS_ENV: &str = "IMP_STORE_PLUGIN_ROOTS";

/// Legacy config path fallback env var scrubbed from isolated child store environments.
pub const STORE_LEGACY_CONFIG_ENV: &str = "IMP_CONFIG";

/// Host-authorized agent-delegated tag token prefix (`"delegate-tag:<agent_principal>:<role>.<hex_hmac>"`).
pub const STORE_DELEGATED_TAG_SCOPE_PREFIX: &str = "delegate-tag:";

/// Default scope label used when no explicit store scope is configured.
pub const DEFAULT_AUTH_SCOPE: &str = "default";

/// Synchronous pre-commit validation/normalization hook event kind.
pub const EVENT_STORE_COMMIT_BEFORE: &str = "store.commit.before";

/// Asynchronous post-commit notification hook event kind.
pub const EVENT_STORE_COMMIT_AFTER: &str = "store.commit.after";

/// Follow-up atomic commit event kind emitted by post-commit / `cron.tick` store-scope hooks.
pub const EVENT_STORE_COMMIT_APPLY: &str = "store.commit.apply";

/// Event kind emitted when a tag mutation batch is applied.
pub const EVENT_TAGS_APPLIED: &str = "tags.applied";

/// Canonical non-delegable privileged `role:*` tags reserved for `human:*` / `store` callers.
pub const PRIVILEGED_ROLE_TAGS: &[&str] = &["role:owner", "role:admin", "role:editor"];

/// Plugin name registered for built-in write-protection enforcement.
pub const PROTECTED_WRITES_PLUGIN: &str = "protected_writes";

/// Hook priority registered for built-in write-protection enforcement.
pub const PROTECTED_WRITES_PRIORITY: i32 = -100;

/// Injectable millisecond epoch clock shared across `StoreBackend` implementations.
pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

// ── Caller, state-node, visibility, export, numbered-ID & target helpers ─────────────────────

/// Returns a [`Caller`] identifying [`DEFAULT_HUMAN_PRINCIPAL`] (`"human:local"`).
pub fn human_caller() -> Caller {
    Caller::new(DEFAULT_HUMAN_PRINCIPAL)
}

/// Returns a [`Caller`] identifying the authoritative [`STORE_PRINCIPAL`] (`"store"`).
pub fn store_caller() -> Caller {
    Caller::store()
}

/// Parses `"state:human:<id>:<key>"` or `"state:agent:<id>:<key>"` into `("<actor>", "<key>")`.
pub fn parse_actor_state_node_id(node_id: &str) -> Option<(String, &str)> {
    let rest = node_id.trim().strip_prefix("state:")?;
    for kind in ["human", "agent"] {
        if let Some(after_kind) = rest.strip_prefix(kind).and_then(|s| s.strip_prefix(':')) {
            let (id, key) = after_kind.split_once(':')?;
            let actor = format!("{kind}:{id}");
            if is_actor_principal(&actor) && !key.is_empty() {
                return Some((actor, key));
            }
        }
    }
    None
}

/// Formats the canonical state-node ID for an actor (`"state:<actor>:<key>"`) or `"state:store:<key>"`.
pub fn format_state_node_id(actor: &str, key: &str) -> Result<String, String> {
    let a = actor.trim();
    let k = validate_id("state key", key)?;
    if k.starts_with("node:") || k.starts_with("state:") {
        return Err(format!("state key '{k}' uses reserved prefix"));
    }
    if a != STORE_PRINCIPAL && !is_actor_principal(a) {
        return Err(format!("invalid state namespace owner '{a}'"));
    }
    let full = format!("state:{a}:{k}");
    validate_id("state node id", &full)?;
    Ok(full)
}

fn visibility_marker_matches(raw: &str, marker: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    let bare = low.strip_prefix("visibility:").unwrap_or(&low).trim();
    bare.eq_ignore_ascii_case(marker)
}

/// Returns `true` when JSON object `val` carries `visibility:<marker>` in `val["visibility"]`
/// (string or array, bare or `visibility:`-prefixed) or `val["tags"]`.
pub fn value_has_visibility_marker(val: &Value, marker: &str) -> bool {
    let tagged = format!("visibility:{marker}");
    match val.get("visibility") {
        Some(Value::String(v)) if visibility_marker_matches(v, marker) => return true,
        Some(Value::Array(arr))
            if arr
                .iter()
                .filter_map(Value::as_str)
                .any(|v| visibility_marker_matches(v, marker)) =>
        {
            return true;
        }
        _ => {}
    }
    val.get("tags").and_then(Value::as_array).is_some_and(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .any(|t| t.trim().eq_ignore_ascii_case(&tagged))
    })
}

/// Returns `true` when `node` carries `visibility:<marker>` in `node.tags`,
/// `node.body["visibility"]` (string or array, bare or `visibility:`-prefixed),
/// or `node.body["tags"]`.
pub fn node_has_visibility_marker(node: &Node, marker: &str) -> bool {
    let tagged = format!("visibility:{marker}");
    node.has_tag(&tagged) || value_has_visibility_marker(&node.body, marker)
}

/// Estimates the serialized byte footprint of one exported ORM [`RowData`] for enforcing
/// [`super::wire::MAX_EXPORT_PAGE_BYTES`] consistently across `StoreBackend::export` impls.
pub fn approx_row_bytes(row: &RowData) -> usize {
    let mut n = 32usize;
    for (k, v) in &row.columns {
        n = n.saturating_add(k.len() + 8);
        n = n.saturating_add(match v {
            SqlVal::Null | SqlVal::Bool(_) | SqlVal::Int(_) | SqlVal::Real(_) => 16,
            SqlVal::Text(s) => s.len(),
            SqlVal::Blob(b) => b.len().saturating_mul(4),
            SqlVal::Json(j) => j.to_string().len(),
        });
    }
    n
}

/// Computes the next sequential `<prefix><N>` identifier (`>= 1`) after existing `ids`.
pub fn next_numbered_id<'a>(prefix: &str, ids: impl IntoIterator<Item = &'a str>) -> String {
    let (m, b) = ids.into_iter().fold((0usize, false), |(m, b), id| {
        if id == prefix {
            (m.max(1), true)
        } else {
            (m.max(id.strip_prefix(prefix).and_then(|r| r.parse().ok()).unwrap_or(0)), b)
        }
    });
    format!("{prefix}{}", if m == 0 && !b { 1 } else { m + 1 })
}

/// Commits a fresh `<prefix><N>` node over `backend` using `NodeVersion { expected: 0 }` CAS,
/// retrying on `PreconditionFailed` up to `seq == 10_000`.
pub fn commit_fresh_numbered_backend(
    backend: &dyn StoreBackend,
    caller: &Caller,
    prefix: &str,
    nodes: &[Node],
    mut build: impl FnMut(&str) -> Vec<CommitOp>,
) -> Result<(String, CommitResult), String> {
    let next = next_numbered_id(prefix, nodes.iter().map(|n| n.id.as_str()));
    let mut seq = next.strip_prefix(prefix).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
    loop {
        let id = format!("{prefix}{seq}");
        let pre = [Precondition::NodeVersion { id: id.clone(), expected: 0 }];
        let ops = build(&id);
        match backend.commit_as(caller, &pre, &ops) {
            Ok(res) => return Ok((id, res)),
            Err(CommitError::PreconditionFailed(_)) if seq < 10_000 => seq += 1,
            Err(err) => return Err(err.to_string()),
        }
    }
}

/// Returns `true` when `raw` names the RAII-cleaned auto-temp SQLite ephemeral target (`":temp:"`).
pub fn is_ephemeral_temp_target(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case(":temp:")
}

/// Active `[store]` backend driver selected via config, URI, or CLI override.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreBackendKind {
    #[default]
    Sqlite,
    Memory,
    Plugin(String),
}

impl StoreBackendKind {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let norm = raw.trim().to_ascii_lowercase();
        match norm.as_str() {
            "" | "sqlite" | "store" => Ok(Self::Sqlite),
            "memory" | ":memory:" => Ok(Self::Memory),
            "postgresql" => Ok(Self::Plugin("postgres".into())),
            "postgresql_store" | "postgresql-store" => Ok(Self::Plugin("postgres_store".into())),
            other => {
                if !other.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
                    return Err(format!(
                        "invalid [store].backend '{raw}' (expected 'sqlite', 'memory', or a plugin name)"
                    ));
                }
                Ok(Self::Plugin(other.to_string()))
            }
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Memory => "memory",
            Self::Plugin(name) => name.as_str(),
        }
    }

    pub fn plugin_name(&self) -> Option<&str> {
        match self {
            Self::Sqlite => Some("store"),
            Self::Memory => None,
            Self::Plugin(name) => Some(name.as_str()),
        }
    }

    pub fn binary_name(&self) -> Option<String> {
        match self {
            Self::Sqlite => Some("impromptu-store".into()),
            Self::Memory => None,
            Self::Plugin(name) => {
                let k = name.replace('_', "-");
                if k.ends_with("-store") {
                    Some(format!("impromptu-{k}"))
                } else {
                    Some(format!("impromptu-{k}-store"))
                }
            }
        }
    }
}

fn short_backend_name(kind: &StoreBackendKind) -> String {
    match kind {
        StoreBackendKind::Sqlite => "sqlite".to_string(),
        StoreBackendKind::Memory => "memory".to_string(),
        StoreBackendKind::Plugin(name) => {
            let low = name.trim().to_ascii_lowercase();
            let short = low
                .strip_suffix("_store")
                .or_else(|| low.strip_suffix("-store"))
                .unwrap_or(&low);
            if short == "postgresql" {
                "postgres".to_string()
            } else {
                short.to_string()
            }
        }
    }
}

/// Returns `true` when `raw_backend` (from `IMP_STORE_SOCKET_BACKEND`, defaulting to SQLite when
/// unset/blank) matches `kind`, normalizing `store`, `*_store`/`*-store`, and `postgresql`.
pub fn socket_backend_matches(kind: &StoreBackendKind, raw_backend: Option<&str>) -> bool {
    let Some(raw) = raw_backend.and_then(|s| opt_trimmed(Some(s))) else {
        return matches!(kind, StoreBackendKind::Sqlite);
    };
    let Ok(parsed) = StoreBackendKind::parse(&raw) else {
        return false;
    };
    short_backend_name(kind) == short_backend_name(&parsed)
}

/// Returns `true` when `raw` uses direct path, URI, or in-memory target syntax.
pub fn is_direct_store_target_syntax(raw: &str) -> bool {
    is_memory_target(raw)
        || raw.contains("://")
        || raw.contains('/')
        || raw.contains('\\')
        || raw.ends_with(".db")
        || raw.ends_with(".sqlite")
}

/// Pure zero-I/O comparison of two parsed [`StoreTarget`] values using an injected `canonicalize`
/// callback for SQLite paths and comparing URIs after password redaction.
pub fn store_targets_match_with(
    a: &StoreTarget,
    b: &StoreTarget,
    mut canonicalize: impl FnMut(&Path) -> Option<PathBuf>,
) -> bool {
    match (a, b) {
        (StoreTarget::Memory, StoreTarget::Memory) => true,
        (StoreTarget::Sqlite(pa), StoreTarget::Sqlite(pb)) => {
            pa == pb
                || matches!(
                    (canonicalize(pa), canonicalize(pb)),
                    (Some(ca), Some(cb)) if ca == cb
                )
        }
        (StoreTarget::Uri(ua), StoreTarget::Uri(ub)) => {
            redact_store_uri(ua) == redact_store_uri(ub)
        }
        _ => false,
    }
}

// ── Pure zero-I/O path arithmetic helpers ─────────────────────────────────────────────────────

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Pure path computation placing `filename` alongside `store_path` (using `state_dir()` only when
/// `store_path` is empty, and returning bare `filename` when `store_path` has no parent directory).
pub fn sibling_store_file_path(
    store_path: &Path,
    filename: &str,
    state_dir: impl FnOnce() -> PathBuf,
) -> PathBuf {
    match store_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(filename),
        _ if store_path.as_os_str().is_empty() => state_dir().join(filename),
        _ => PathBuf::from(filename),
    }
}

/// Pure zero-I/O sidecar path computation for local file-backed stores and remote store URIs.
///
/// Local paths place `filename` adjacent to `store_path`; remote URIs map to
/// `<state_dir()>/remote-stores/<fnv1a64(redact_store_uri(uri))>/<filename>` so embedded
/// credentials never appear in paths and paths remain stable across password rotation.
pub fn resolve_store_sidecar_path_with(
    store_path: &Path,
    filename: &str,
    state_dir: impl FnOnce() -> PathBuf,
) -> PathBuf {
    let raw = store_path.to_string_lossy();
    let trimmed = raw.trim();
    if is_remote_store_target(trimmed) {
        let redacted = redact_store_uri(trimmed);
        let hash = fnv1a_64(redacted.as_bytes());
        return state_dir().join("remote-stores").join(format!("{hash:016x}")).join(filename);
    }
    sibling_store_file_path(store_path, filename, state_dir)
}

/// Pure zero-I/O `sun_path`-safe Unix domain socket path computation for a SQLite store path (or
/// FNV-1a-hashed password-redacted remote store URI).
pub fn resolve_shared_store_socket_path_with(
    db_path: &Path,
    canonicalize_dir: impl FnOnce(&Path) -> Option<PathBuf>,
    temp_dir: impl FnOnce() -> PathBuf,
) -> PathBuf {
    let abs = canonical_store_path_str_with(db_path, canonicalize_dir);
    if !is_remote_store_target(&abs) {
        let direct = PathBuf::from(format!("{abs}.sock"));
        if direct.as_os_str().len() <= 96 {
            return direct;
        }
    }
    let hash = fnv1a_64(abs.as_bytes());
    temp_dir().join(format!("imp-store-{hash:016x}.sock"))
}

// ── Pure trusted-context caller resolution ────────────────────────────────────────────────────

fn trusted_principal(trusted: &BTreeMap<String, Value>) -> Option<String> {
    opt_trimmed(trusted.get("principal").and_then(Value::as_str))
}

fn trusted_store_entry_map<'a>(
    trusted: &'a BTreeMap<String, Value>,
    alias: Option<&str>,
) -> Option<&'a Map<String, Value>> {
    let a = alias.and_then(|s| opt_trimmed(Some(s)))?;
    trusted
        .get(TRUSTED_STORES_KEY)
        .and_then(Value::as_object)
        .and_then(|m| m.get(&a))
        .and_then(Value::as_object)
}

fn caller_for_ctx(trusted: &BTreeMap<String, Value>, sid: Option<&str>, def: &Caller) -> Caller {
    Caller::new(
        trusted_principal(trusted)
            .or_else(|| opt_trimmed(sid))
            .unwrap_or_else(|| def.principal.clone()),
    )
}

/// Resolves the effective [`Caller`] for store attachment `alias` from `trusted` context metadata,
/// optional forked `sid` (`spawn_id`), and fallback `def`.
pub fn caller_for_store_ctx(
    trusted: &BTreeMap<String, Value>,
    alias: Option<&str>,
    sid: Option<&str>,
    def: &Caller,
) -> Caller {
    if let Some(entry) = trusted_store_entry_map(trusted, alias) {
        if let Some(p) = opt_trimmed(entry.get("principal").and_then(Value::as_str)) {
            return Caller::new(p);
        }
        if entry.get("primary").and_then(Value::as_bool) == Some(true) {
            return caller_for_ctx(trusted, sid, def);
        }
        return Caller::new(opt_trimmed(sid).unwrap_or_else(|| def.principal.clone()));
    }
    if trusted
        .get(TRUSTED_STORES_KEY)
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty())
    {
        return Caller::new(opt_trimmed(sid).unwrap_or_else(|| def.principal.clone()));
    }
    caller_for_ctx(trusted, sid, def)
}

fn validate_external_caller(raw: &str) -> Result<Caller, String> {
    Caller::from_external(raw).map_err(|e| redact_uri_passwords_in_text(&e))
}

/// Validates raw `trusted["principal"]`, `trusted["spawn_id"]`, and (when `alias` is supplied)
/// `trusted["stores"][alias]["principal"]` via [`Caller::from_external`] before constructing a
/// [`Caller`], failing closed on reserved `"store"`, bare `"human"`, and invalid `role:*`.
pub fn validate_trusted_caller_fields(
    trusted: &BTreeMap<String, Value>,
    alias: Option<&str>,
) -> Result<(), String> {
    for key in ["principal", "spawn_id"] {
        match trusted.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => {
                if let Some(raw) = opt_trimmed(Some(s)) {
                    let _ = validate_external_caller(&raw)?;
                }
            }
            Some(_) => {
                return Err(format!("permission denied: trusted field '{key}' must be a string"));
            }
        }
    }
    if let (Some(a), Some(entry)) = (alias, trusted_store_entry_map(trusted, alias)) {
        if let Some(raw_p) = trusted_entry_opt_str(entry, a, "principal")? {
            let _ = validate_external_caller(&raw_p)?;
        }
    }
    Ok(())
}

/// Resolves and validates the acting [`Caller`] for `alias` from `trusted`, optional non-primary
/// `cfg_principal`, and `fallback`.
pub fn resolve_alias_caller(
    trusted: Option<&BTreeMap<String, Value>>,
    alias: &str,
    is_primary: bool,
    fallback: &Caller,
    cfg_principal: Option<&str>,
) -> Result<Caller, String> {
    if let Some(t) = trusted {
        validate_trusted_caller_fields(t, Some(alias))?;
    }
    let has_stores = trusted
        .and_then(|t| t.get(TRUSTED_STORES_KEY))
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    if !has_stores && !is_primary {
        if let Some(cp) = opt_trimmed(cfg_principal) {
            return validate_external_caller(&cp);
        }
    }
    let Some(t) = trusted else {
        return Ok(fallback.clone());
    };
    if !has_stores && is_primary {
        if let Some(raw) = opt_trimmed(t.get("caller").and_then(Value::as_str))
            .filter(|s| !s.eq_ignore_ascii_case(STORE_PRINCIPAL))
        {
            return validate_external_caller(&raw);
        }
    }
    let sid = t.get("spawn_id").and_then(Value::as_str);
    let resolved = caller_for_store_ctx(t, Some(alias), sid, fallback);
    if is_store_principal(&resolved.principal) {
        return Err(
            "permission denied: reserved principal 'store' is forbidden for external callers"
                .into(),
        );
    }
    Ok(resolved)
}

// ── Pure tag & edge-ID helpers over `&dyn StoreBackend` ──────────────────────────────────────

/// Structured error type for graph tag mutations and queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagOpError {
    Invalid(String),
    NotFound(String),
    Conflict(String),
    PermissionDenied(String),
    Store(String),
}

impl fmt::Display for TagOpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m)
            | Self::NotFound(m)
            | Self::Conflict(m)
            | Self::PermissionDenied(m)
            | Self::Store(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for TagOpError {}

impl From<TagOpError> for String {
    fn from(e: TagOpError) -> Self {
        e.to_string()
    }
}

impl From<CommitError> for TagOpError {
    fn from(e: CommitError) -> Self {
        match e {
            CommitError::PreconditionFailed(m) | CommitError::IdempotencyConflict(m) => {
                Self::Conflict(m)
            }
            CommitError::PermissionDenied(m) => Self::PermissionDenied(m),
            CommitError::Vetoed { func, reason } => {
                Self::PermissionDenied(format!("commit vetoed by '{func}': {reason}"))
            }
            CommitError::DepthExceeded { depth, max } => {
                Self::Store(format!("store commit depth {depth} exceeds max_event_depth {max}"))
            }
            CommitError::Validation(m) => {
                if m.starts_with("permission denied:") {
                    Self::PermissionDenied(m)
                } else {
                    Self::Invalid(m)
                }
            }
            CommitError::Backend(m) => Self::Store(m),
        }
    }
}

/// Formats a canonical `"<src>-><dst>"` edge identifier after validating `src` and `dst`.
pub fn format_edge_id(src: &str, dst: &str) -> Result<String, String> {
    let s = validate_id("edge src", src)?;
    let d = Handle::parse(dst)?.as_str();
    Ok(format!("{s}->{d}"))
}

/// Parses and validates a canonical `"<src>-><dst>"` edge identifier.
pub fn parse_edge_id(raw: &str) -> Result<(String, String), String> {
    let t = validate_id("edge_id", raw)?;
    let (src, dst) = t
        .split_once("->")
        .ok_or_else(|| format!("edge_id '{t}' must use '<src>-><dst>' format"))?;
    let s = validate_id("edge src", src)?.to_string();
    let d = Handle::parse(dst)?.as_str();
    Ok((s, d))
}

/// Aggregated active tag count from `node_tag_index`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TagSummary {
    pub name: String,
    pub count: usize,
    pub node_count: usize,
    pub created_at: i64,
}

/// Complete snapshot of active tag summaries and `node_tag_index` entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagsSnapshot {
    pub tags: Vec<TagSummary>,
    pub node_tags: Vec<NodeTagEntry>,
}

/// Reads per-tag source/timestamp index entries from `backend` for `node_id` (or all active nodes
/// when `None`), normalizing optional `tag`.
pub fn node_tag_entries_backend(
    backend: &dyn StoreBackend,
    node_id: Option<&str>,
    tag: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<NodeTagEntry>, String> {
    let id = opt_trimmed(node_id);
    let tag = match opt_trimmed(tag) {
        Some(t) => Some(normalize_tag(&t)?),
        None => None,
    };
    match backend.read(StoreRead::NodeTagEntries {
        id,
        tag,
        before_ts: None,
        before_id: None,
        limit,
    })? {
        StoreReadResult::NodeTagEntries(es) => Ok(es),
        other => Err(format!("unexpected NodeTagEntries result: {other:?}")),
    }
}

/// Reads aggregated tag counts from `backend`, optionally filtered by case-insensitive `prefix`.
pub fn list_tag_summaries_backend(
    backend: &dyn StoreBackend,
    prefix: Option<&str>,
) -> Result<Vec<TagSummary>, String> {
    let pfx = opt_trimmed(prefix).map(|p| p.to_ascii_lowercase());
    let counts = match backend.read(StoreRead::TagCounts { prefix: pfx })? {
        StoreReadResult::TagCounts(cs) => cs,
        other => return Err(format!("unexpected TagCounts result: {other:?}")),
    };
    let mut out: Vec<TagSummary> = counts
        .into_iter()
        .map(|c| TagSummary {
            name: c.tag,
            count: c.count,
            node_count: c.count,
            created_at: c.created_at,
        })
        .collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

/// Returns a complete snapshot of active tag summaries and `node_tag_index` entries from `backend`.
pub fn list_tags_snapshot_backend(backend: &dyn StoreBackend) -> Result<TagsSnapshot, String> {
    let tags = list_tag_summaries_backend(backend, None)?;
    let node_tags = node_tag_entries_backend(backend, None, None, None)?;
    Ok(TagsSnapshot { tags, node_tags })
}

// ── Post-commit apply payload & commit-pipeline / read-authorization traits ──────────────────

/// Follow-up atomic `Store` commit requested by a post-commit / `cron.tick` store-scope `Func`
/// via [`EVENT_STORE_COMMIT_APPLY`] (rejected inside `store.commit.before` and non-store plugins).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StoreAfterCommit {
    #[serde(default)]
    pub preconditions: Vec<Precondition>,
    #[serde(default)]
    pub ops: Vec<CommitOp>,
    #[serde(default)]
    pub on_ok_emit: Vec<Event>,
}

impl StoreAfterCommit {
    pub fn into_event(self) -> Event {
        Event::new(
            EVENT_STORE_COMMIT_APPLY,
            serde_json::to_value(self).unwrap_or(Value::Null),
        )
    }
}

/// Synchronous read callback passed to [`ReadAuthorizer`] (never exposing `&dyn StoreBackend`).
pub type StoreReadFn<'a> = dyn Fn(StoreRead) -> Result<StoreReadResult, String> + 'a;

/// Per-attempt metadata supplied to [`CommitNormalizer::normalize`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitNormalizeContext {
    pub caller: Caller,
    pub server_now_ms: i64,
    pub meta: CommitMeta,
    pub caller_auth: Option<CommitCallerAuth>,
}

/// Pure, deterministic in-place normalizer executed after caller stamping, `client_op_id` request
/// hashing, and dedupe lookup, and before `store.commit.before` hooks.
pub trait CommitNormalizer: Send + Sync + 'static {
    /// Stable, non-empty identifier used to reject duplicate registrations.
    fn name(&self) -> &str;

    /// Normalizes or rejects `ops` in place for a single commit attempt.
    fn normalize<'a>(
        &'a self,
        ctx: &'a CommitNormalizeContext,
        state: &'a StateFn,
        ops: &'a mut [CommitOp],
    ) -> PipelineFut<'a, Result<(), CommitError>>;
}

/// Principal context supplied to [`ReadAuthorizer`] checks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadAuthContext {
    pub principal: String,
    pub is_human: bool,
    pub multi_user: bool,
}

/// Domain-free, monotonic read-authorization hook evaluated for principal-bound sessions.
pub trait ReadAuthorizer: Send + Sync + 'static {
    /// Stable, non-empty identifier for diagnostics.
    fn name(&self) -> &str;

    /// Returns whether this authorizer actively enforces multi-user RBAC policy.
    fn enforces_rbac(&self, read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
        let _ = read;
        Ok(false)
    }

    /// Returns whether `ctx.principal` may read `node`.
    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        let _ = (ctx, node, read);
        Ok(true)
    }

    /// Returns whether `ctx.principal` may read `table`.
    fn can_read_table(
        &self,
        ctx: &ReadAuthContext,
        table: &str,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        let _ = (ctx, table, read);
        Ok(true)
    }

    /// Returns whether `ctx.principal` may access `visibility:owner_only` nodes, events, and tags.
    fn allows_owner_only(
        &self,
        ctx: &ReadAuthContext,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        let _ = (ctx, read);
        Ok(true)
    }

    /// Returns whether `ctx.principal` may read `event`.
    fn can_read_event(
        &self,
        ctx: &ReadAuthContext,
        event: &StoreEvent,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        let _ = (ctx, event, read);
        Ok(true)
    }

    /// Returns whether `ctx.principal` may execute a targeted read without revealing existence of
    /// hidden or unauthorized resources (`INV-MP-12`).
    fn can_read_target(
        &self,
        ctx: &ReadAuthContext,
        req: &StoreRead,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        let _ = (ctx, req, read);
        Ok(true)
    }

    /// Notifies this authorizer of a committed event for idempotent in-memory cache invalidation.
    fn on_event(&self, event: &StoreEvent) -> bool {
        let _ = event;
        false
    }

    /// Clears all cached authorization state.
    fn invalidate_all(&self) {}
}

/// Monotonic conjunction of an optional base and a subsequent [`ReadAuthorizer`].
pub fn compose_read_authorizers(
    base: Option<Arc<dyn ReadAuthorizer>>,
    next: Arc<dyn ReadAuthorizer>,
) -> Arc<dyn ReadAuthorizer> {
    match base {
        Some(first) => Arc::new(CompositeReadAuthorizer {
            name: format!("{}+{}", first.name(), next.name()),
            first,
            second: next,
        }),
        None => next,
    }
}

struct CompositeReadAuthorizer {
    name: String,
    first: Arc<dyn ReadAuthorizer>,
    second: Arc<dyn ReadAuthorizer>,
}

impl ReadAuthorizer for CompositeReadAuthorizer {
    fn name(&self) -> &str {
        &self.name
    }

    fn enforces_rbac(&self, read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
        let a = self.first.enforces_rbac(read)?;
        let b = self.second.enforces_rbac(read)?;
        Ok(a || b)
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(self.first.can_read_node(ctx, node, read)?
            && self.second.can_read_node(ctx, node, read)?)
    }

    fn can_read_table(
        &self,
        ctx: &ReadAuthContext,
        table: &str,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(self.first.can_read_table(ctx, table, read)?
            && self.second.can_read_table(ctx, table, read)?)
    }

    fn allows_owner_only(
        &self,
        ctx: &ReadAuthContext,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(self.first.allows_owner_only(ctx, read)? && self.second.allows_owner_only(ctx, read)?)
    }

    fn can_read_event(
        &self,
        ctx: &ReadAuthContext,
        event: &StoreEvent,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        Ok(self.first.can_read_event(ctx, event, read)?
            && self.second.can_read_event(ctx, event, read)?)
    }

    fn can_read_target(
        &self,
        ctx: &ReadAuthContext,
        req: &StoreRead,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        Ok(self.first.can_read_target(ctx, req, read)?
            && self.second.can_read_target(ctx, req, read)?)
    }

    fn on_event(&self, event: &StoreEvent) -> bool {
        let a = self.first.on_event(event);
        let b = self.second.on_event(event);
        a || b
    }

    fn invalidate_all(&self) {
        self.first.invalidate_all();
        self.second.invalidate_all();
    }
}

/// Cloneable, `Debug`/`Eq`-capable wrapper around an `Arc<dyn ReadAuthorizer>`.
#[derive(Clone)]
pub struct ReadAuthorizerHandle(Arc<dyn ReadAuthorizer>);

impl ReadAuthorizerHandle {
    pub fn new(authorizer: Arc<dyn ReadAuthorizer>) -> Self {
        Self(authorizer)
    }

    pub fn as_arc(&self) -> &Arc<dyn ReadAuthorizer> {
        &self.0
    }
}

impl Deref for ReadAuthorizerHandle {
    type Target = dyn ReadAuthorizer;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

impl fmt::Debug for ReadAuthorizerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ReadAuthorizerHandle").field(&self.0.name()).finish()
    }
}

impl PartialEq for ReadAuthorizerHandle {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.0), Arc::as_ptr(&other.0))
            && self.0.name() == other.0.name()
    }
}

impl Eq for ReadAuthorizerHandle {}

// ── `AttachedBackend` (`Context.extensions`) & command-backend RAII binding ──────────────────

fn default_watch_turn() -> bool {
    true
}

/// Pure watcher configuration attached to an [`AttachedBackend`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AttachedBackendWatch {
    pub caller: Caller,
    pub filter: StoreWatchFilter,
    pub since_seq: Option<u64>,
    #[serde(default = "default_watch_turn")]
    pub turn: bool,
}

impl Default for AttachedBackendWatch {
    fn default() -> Self {
        Self {
            caller: Caller::default(),
            filter: StoreWatchFilter::default(),
            since_seq: None,
            turn: true,
        }
    }
}

/// Pure `StoreBackend`-backed counterpart to `impromptu_store::AttachedStore` stored in
/// [`crate::Context::extensions`] so decoupled plugins never import concrete `Store`.
#[derive(Clone)]
pub struct AttachedBackend {
    pub alias: String,
    pub backend: Arc<dyn StoreBackend>,
    pub principal: Option<String>,
    pub role: Option<String>,
    pub primary: bool,
    pub watcher: Option<AttachedBackendWatch>,
}

impl AttachedBackend {
    /// Creates an [`AttachedBackend`] with no watcher attached.
    pub fn new(alias: impl Into<String>, backend: Arc<dyn StoreBackend>, primary: bool) -> Self {
        Self {
            alias: alias.into(),
            backend,
            principal: None,
            role: None,
            primary,
            watcher: None,
        }
    }

    pub fn with_principal(mut self, principal: Option<String>) -> Self {
        self.principal = principal;
        self
    }

    pub fn with_role(mut self, role: Option<String>) -> Self {
        self.role = role;
        self
    }

    pub fn with_watcher(mut self, watcher: Option<AttachedBackendWatch>) -> Self {
        self.watcher = watcher;
        self
    }
}

impl fmt::Debug for AttachedBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttachedBackend")
            .field("alias", &self.alias)
            .field("principal", &self.principal)
            .field("role", &self.role)
            .field("primary", &self.primary)
            .field("watcher", &self.watcher)
            .finish_non_exhaustive()
    }
}

struct BoundCommandBackend {
    id: u64,
    raw: std::sync::Weak<dyn StoreBackend>,
    bound: Arc<dyn StoreBackend>,
}

static NEXT_COMMAND_BACKEND_BINDING_ID: AtomicU64 = AtomicU64::new(1);

fn command_backend_bindings() -> &'static Mutex<BTreeMap<usize, Vec<BoundCommandBackend>>> {
    static BINDINGS: OnceLock<Mutex<BTreeMap<usize, Vec<BoundCommandBackend>>>> = OnceLock::new();
    BINDINGS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// RAII guard associating a raw `Arc<dyn StoreBackend>` allocation with its hooked/configured
/// `Arc<dyn StoreBackend>` (preserving commit pipelines, schemas, and write protections across
/// overlapping bindings) while a command lease runner is alive.
pub struct CommandBackendBindingGuard {
    key: usize,
    id: u64,
}

impl Drop for CommandBackendBindingGuard {
    fn drop(&mut self) {
        // Drop the removed backend outside the mutex so tearing down the last hook handle never
        // blocks concurrent lookups or guard drops, and preserve any outer/overlapping bindings.
        let removed = {
            let mut guard = lock_or_recover(command_backend_bindings());
            let mut removed = None;
            if let Some(entries) = guard.get_mut(&self.key) {
                if let Some(pos) = entries.iter().position(|entry| entry.id == self.id) {
                    removed = Some(entries.remove(pos));
                }
                if entries.is_empty() {
                    guard.remove(&self.key);
                }
            }
            removed
        };
        drop(removed);
    }
}

/// Binds `raw` to `bound` for lookup via [`resolve_command_backend`] until the returned guard
/// drops. Concurrent/nested guards on the same `raw` backend stack cleanly (most recent wins,
/// restoring prior bindings when an inner guard drops).
pub fn bind_command_backend(
    raw: &Arc<dyn StoreBackend>,
    bound: Arc<dyn StoreBackend>,
) -> CommandBackendBindingGuard {
    let key = Arc::as_ptr(raw).addr();
    let id = NEXT_COMMAND_BACKEND_BINDING_ID.fetch_add(1, Ordering::Relaxed);
    let mut guard = lock_or_recover(command_backend_bindings());
    guard.entry(key).or_default().push(BoundCommandBackend {
        id,
        raw: Arc::downgrade(raw),
        bound,
    });
    CommandBackendBindingGuard { key, id }
}

/// Resolves the hooked/configured `Arc<dyn StoreBackend>` registered for `backend` (for example
/// `CommandContext::store` or `AfterCommitContext::store_backend`), falling back to
/// `Arc::clone(backend)` when no active [`CommandBackendBindingGuard`] matches.
pub fn resolve_command_backend(backend: &Arc<dyn StoreBackend>) -> Arc<dyn StoreBackend> {
    let key = Arc::as_ptr(backend).addr();
    let guard = lock_or_recover(command_backend_bindings());
    if let Some(entries) = guard.get(&key) {
        if let Some(entry) = entries.iter().rev().find(|e| {
            e.raw.strong_count() > 0 && std::ptr::addr_eq(e.raw.as_ptr(), Arc::as_ptr(backend))
        }) {
            return Arc::clone(&entry.bound);
        }
    }
    Arc::clone(backend)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::approval::{
        actor_has_fork_marker, approval_vote_node_id, can_act_in_owner_namespace,
        check_controller_conflict, compute_effective_eligible, controller_of_backend,
        count_distinct_approvers_backend, effective_controller_backend, evaluate_approval_tally,
        evaluate_scope_chain, host_protected_writes_rules, immediate_parent_agents,
        is_authorized_self_target_caller, is_effective_multi_user_backend, parse_owned_agent_id,
        parse_scope_acl_entry, validate_member_id, validate_team_agent_id,
        verify_one_way_approval_backend, ApprovalPolicy, ApprovalRule, ApprovalTallyOutcome,
        ApprovalVerdict, ApprovalVoteBody, BackendOneWayApprovalVerifier, ScopeOpKind,
        ScopeSubject, EDGE_KIND_OWNED_BY, OPAQUE_PERMISSION_DENIED,
    };
    use crate::state::backend::{apply_json_merge_patch, edge_event_payload, sha256_hex_json};
    use crate::state::events::{AgentCommandNode, AgentCommandStatus, OneWayApproval};
    use crate::state::orm::{
        ColDef, ColType, DeletedRowRef, Filter, FilterOp, IndexDef, StoreRecord, TableQuery,
        TableRowResult, TableSchema, TableSpec,
    };
    use crate::state::policy::PolicyRole;
    use crate::state::seam::{
        OneWayApprovalVerifier, StoreBackendExt, StoreProfile, STORE_MEMBERS_TABLE,
        STORE_META_NODE_ID,
    };
    use crate::state::watch::{
        build_mid_turn_preview_event, build_wake_origin_for_profile, event_inline_tags,
        event_matches_handles_isolated, event_node_ids, format_system_reminder_preview,
        has_matching_event_between_backend, matches_urgent_kind, read_wake_origin,
        stamp_wake_origin, truncate_preview_chars, urgent_targets_principal, watch_since_backend,
        TagPredicate, WakeOriginContext, WakeProvenance, MAX_PREVIEW_CHARS, STEER_EVENT_KIND,
    };
    use crate::state::wire::{
        normalize_tags, tags_match_query, Edge, EventQuery, NodePutReq, NodeQuery, StoreEventKind,
        StoreFileAction, StoreFileResult, StoreSnapshot, StoreSubscription, StoreSyncMeta,
        TagCount, OMITTED_ACTOR,
    };
    use crate::tool::DoorClass;
    use crate::Context;
    use serde_json::json;
    use tokio::sync::mpsc;

    #[derive(Default)]
    struct MemState {
        seq: u64,
        nodes: BTreeMap<String, Node>,
        edges: Vec<Edge>,
        events: Vec<StoreEvent>,
        tables: BTreeMap<String, BTreeMap<String, RowData>>,
        files: BTreeMap<String, Vec<u8>>,
        isolated: Vec<String>,
    }

    #[derive(Default)]
    struct FakeBackend {
        tag: &'static str,
        st: Mutex<MemState>,
    }

    impl FakeBackend {
        fn tagged(tag: &'static str) -> Arc<Self> {
            Arc::new(Self { tag, st: Mutex::new(MemState::default()) })
        }

        fn push_raw_ev(st: &mut MemState, kind: &str, actor: &str, target: &str, payload: Value) {
            st.seq += 1;
            let seq = st.seq;
            st.events.push(StoreEvent {
                seq,
                kind: kind.to_string(),
                actor: actor.to_string(),
                target: target.to_string(),
                payload,
                created_at: 1_000 + seq as i64,
                client_op_id: None,
            });
        }

        fn push_ev(st: &mut MemState, kind: StoreEventKind, actor: &str, target: &str, pl: Value) {
            Self::push_raw_ev(st, kind.as_str(), actor, target, pl);
        }

        fn filter_rows(rows: &BTreeMap<String, RowData>, q: &TableQuery) -> Vec<RowData> {
            let mut out: Vec<RowData> = rows
                .values()
                .filter(|r| {
                    q.filters.iter().all(|f| match (&f.op, r.columns.get(&f.column)) {
                        (FilterOp::Eq(b), Some(a)) => a == b,
                        (FilterOp::Gt(SqlVal::Text(b)), Some(SqlVal::Text(a))) => a > b,
                        _ => false,
                    })
                })
                .cloned()
                .collect();
            if let Some(lim) = q.limit {
                out.truncate(lim);
            }
            out
        }
    }

    impl StoreBackend for FakeBackend {
        fn commit(
            &self,
            _p: &[Precondition],
            _o: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            Err(CommitError::Backend("use commit_with_meta".into()))
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            _meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            let mut st = lock_or_recover(&self.st);
            for p in pre {
                match p {
                    Precondition::NodeVersion { id, expected } => {
                        let cur = st.nodes.get(id).filter(|n| !n.deleted).map_or(0, |n| n.version);
                        if cur != *expected {
                            return Err(CommitError::PreconditionFailed(format!(
                                "node '{id}' expected {expected}, got {cur}"
                            )));
                        }
                    }
                    Precondition::TableVersion { table, pk, expected } => {
                        let cur = st
                            .tables
                            .get(table)
                            .and_then(|t| t.get(&pk.display_key()))
                            .and_then(|r| r.version)
                            .unwrap_or(0);
                        if cur != *expected {
                            return Err(CommitError::PreconditionFailed(format!(
                                "table '{table}' expected {expected}, got {cur}"
                            )));
                        }
                    }
                    _ => {}
                }
            }
            let mut res = CommitResult::default();
            let start_ev = st.events.len();
            for op in ops {
                match op {
                    CommitOp::PutNode { id, tags, owner, body } => {
                        let nid = id.clone().unwrap_or_else(|| format!("n-{}", st.seq + 1));
                        let tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                        let prev = st.nodes.get(&nid).filter(|n| !n.deleted).cloned();
                        let ver = prev.as_ref().map_or(1, |n| n.version + 1);
                        let eff_owner = if owner == OMITTED_ACTOR || owner.is_empty() {
                            prev.as_ref().map_or_else(|| caller.to_string(), |n| n.owner.clone())
                        } else {
                            owner.clone()
                        };
                        let node = Node {
                            id: nid.clone(),
                            tags,
                            owner: eff_owner,
                            body: body.clone(),
                            version: ver,
                            updated_at: 1_000 + ver as i64,
                            deleted: false,
                        };
                        let pl = json!({ "id": node.id, "tags": node.tags, "version": node.version });
                        st.nodes.insert(nid.clone(), node.clone());
                        Self::push_ev(&mut st, StoreEventKind::NodePut, caller, &nid, pl);
                        res.nodes.push(node);
                    }
                    CommitOp::PatchNode { id, patch, .. } => {
                        let prev = st.nodes.get(id).filter(|n| !n.deleted).cloned();
                        let mut body = prev.as_ref().map_or_else(|| json!({}), |n| n.body.clone());
                        apply_json_merge_patch(&mut body, patch)
                            .map_err(CommitError::Validation)?;
                        let ver = prev.as_ref().map_or(1, |n| n.version + 1);
                        let node = Node {
                            id: id.clone(),
                            tags: prev.as_ref().map_or_else(Vec::new, |n| n.tags.clone()),
                            owner: prev
                                .as_ref()
                                .map_or_else(|| caller.to_string(), |n| n.owner.clone()),
                            body,
                            version: ver,
                            updated_at: 1_000 + ver as i64,
                            deleted: false,
                        };
                        let pl = json!({ "id": node.id, "tags": node.tags, "version": node.version });
                        st.nodes.insert(id.clone(), node.clone());
                        Self::push_ev(&mut st, StoreEventKind::NodePut, caller, id, pl);
                        res.nodes.push(node);
                    }
                    CommitOp::AddTags { id, tags, .. } => {
                        let add = normalize_tags(tags).map_err(CommitError::Validation)?;
                        let n = st
                            .nodes
                            .get_mut(id)
                            .ok_or_else(|| CommitError::Validation("missing node".into()))?;
                        for t in &add {
                            if !n.tags.contains(t) {
                                n.tags.push(t.clone());
                            }
                        }
                        n.tags.sort();
                        n.version += 1;
                        let snap = n.clone();
                        let pl = json!({ "id": snap.id, "added": add, "tags": snap.tags, "version": snap.version });
                        Self::push_ev(&mut st, StoreEventKind::NodeTagsAdded, caller, id, pl);
                        res.nodes.push(snap);
                    }
                    CommitOp::RemoveTags { id, tags, .. } => {
                        let rem = normalize_tags(tags).map_err(CommitError::Validation)?;
                        let n = st
                            .nodes
                            .get_mut(id)
                            .ok_or_else(|| CommitError::Validation("missing node".into()))?;
                        n.tags.retain(|t| !rem.contains(t));
                        n.version += 1;
                        let snap = n.clone();
                        let pl = json!({ "id": snap.id, "removed": rem, "tags": snap.tags, "version": snap.version });
                        Self::push_ev(&mut st, StoreEventKind::NodeTagsRemoved, caller, id, pl);
                        res.nodes.push(snap);
                    }
                    CommitOp::DeleteNode { id, .. } => {
                        if let Some(n) = st.nodes.get_mut(id).filter(|n| !n.deleted) {
                            n.deleted = true;
                            n.version += 1;
                            let v = n.version;
                            Self::push_ev(
                                &mut st,
                                StoreEventKind::NodeDeleted,
                                caller,
                                id,
                                json!({ "id": id, "version": v }),
                            );
                        }
                    }
                    CommitOp::PutEdge { src, dst, kind, .. } => {
                        let k = kind.clone().unwrap_or_default();
                        let dst_s = dst.as_str();
                        st.edges.retain(|e| !(e.src == *src && e.dst == dst_s && e.kind == k));
                        let edge = Edge {
                            src: src.clone(),
                            dst: dst_s.clone(),
                            kind: k.clone(),
                            created_at: 1_000,
                        };
                        st.edges.push(edge.clone());
                        let pl = edge_event_payload(src, &dst_s, &k);
                        Self::push_ev(&mut st, StoreEventKind::EdgePut, caller, &dst_s, pl);
                        res.edges.push(edge);
                    }
                    CommitOp::DeleteEdge { src, dst, kind, .. } => {
                        let k = kind.clone().unwrap_or_default();
                        let dst_s = dst.as_str();
                        let before = st.edges.len();
                        st.edges.retain(|e| !(e.src == *src && e.dst == dst_s && e.kind == k));
                        if st.edges.len() < before {
                            let pl = edge_event_payload(src, &dst_s, &k);
                            Self::push_ev(&mut st, StoreEventKind::EdgeDeleted, caller, &dst_s, pl);
                        }
                    }
                    CommitOp::EmitEvent { kind, target, payload, .. } => {
                        Self::push_raw_ev(&mut st, kind, caller, target, payload.clone());
                    }
                    CommitOp::TablePut { table, pk, values, .. } => {
                        let tbl = st.tables.entry(table.clone()).or_default();
                        let pk_s = pk.display_key();
                        let ver = tbl.get(&pk_s).and_then(|r| r.version).unwrap_or(0) + 1;
                        let rd = RowData {
                            columns: values.clone(),
                            version: Some(ver),
                            updated_at: Some(1_000),
                        };
                        tbl.insert(pk_s, rd.clone());
                        res.table_rows.push(TableRowResult { table: table.clone(), row: rd });
                    }
                    CommitOp::TablePatch { table, pk, fields, .. } => {
                        let tbl = st.tables.entry(table.clone()).or_default();
                        let entry = tbl
                            .get_mut(&pk.display_key())
                            .ok_or_else(|| CommitError::Validation("missing row".into()))?;
                        for (k, v) in fields {
                            entry.columns.insert(k.clone(), v.clone());
                        }
                        entry.version = Some(entry.version.unwrap_or(0) + 1);
                        let rd = entry.clone();
                        res.table_rows.push(TableRowResult { table: table.clone(), row: rd });
                    }
                    CommitOp::TableDelete { table, pk, .. } => {
                        if let Some(tbl) = st.tables.get_mut(table) {
                            if tbl.remove(&pk.display_key()).is_some() {
                                res.deleted_rows.push(DeletedRowRef {
                                    table: table.clone(),
                                    pk: pk.clone(),
                                });
                            }
                        }
                    }
                }
            }
            res.events = st.events[start_ev..].to_vec();
            Ok(res)
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            let st = lock_or_recover(&self.st);
            match req {
                StoreRead::HeadSeq => Ok(StoreReadResult::HeadSeq(st.seq)),
                StoreRead::AfterCursor => Ok(StoreReadResult::AfterCursor(0)),
                StoreRead::SyncMeta => Ok(StoreReadResult::SyncMeta(StoreSyncMeta {
                    store_uid: format!("uid-{}", self.tag),
                    schema_version: 1,
                    head_seq: st.seq,
                    events_floor_seq: 0,
                })),
                StoreRead::Node { id } => {
                    Ok(StoreReadResult::Node(st.nodes.get(&id).filter(|n| !n.deleted).cloned()))
                }
                StoreRead::Nodes { tags, any_tags, exclude_tags, limit, .. } => {
                    let mut ns: Vec<Node> = st
                        .nodes
                        .values()
                        .filter(|n| {
                            !n.deleted && tags_match_query(&n.tags, &tags, &any_tags, &exclude_tags)
                        })
                        .cloned()
                        .collect();
                    if let Some(l) = limit {
                        ns.truncate(l);
                    }
                    Ok(StoreReadResult::Nodes(ns))
                }
                StoreRead::TagCounts { prefix } => {
                    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
                    for n in st.nodes.values().filter(|n| !n.deleted) {
                        for t in &n.tags {
                            if prefix.as_deref().is_none_or(|p| t.starts_with(p)) {
                                *counts.entry(t.clone()).or_default() += 1;
                            }
                        }
                    }
                    Ok(StoreReadResult::TagCounts(
                        counts
                            .into_iter()
                            .map(|(tag, count)| TagCount { tag, count, created_at: 1_000 })
                            .collect(),
                    ))
                }
                StoreRead::NodeTagEntries { id, tag, limit, .. } => {
                    let mut out = Vec::new();
                    for n in st.nodes.values().filter(|n| !n.deleted) {
                        if id.as_deref().is_some_and(|want| n.id != want) {
                            continue;
                        }
                        for t in &n.tags {
                            if tag.as_deref().is_some_and(|want| t != want) {
                                continue;
                            }
                            out.push(NodeTagEntry {
                                node_id: n.id.clone(),
                                tag: t.clone(),
                                source: n.owner.clone(),
                                created_at: n.updated_at,
                            });
                        }
                    }
                    if let Some(l) = limit {
                        out.truncate(l);
                    }
                    Ok(StoreReadResult::NodeTagEntries(out))
                }
                StoreRead::Edges { src, dst, kind } => Ok(StoreReadResult::Edges(
                    st.edges
                        .iter()
                        .filter(|e| {
                            src.as_deref().is_none_or(|s| e.src == s)
                                && dst.as_deref().is_none_or(|d| e.dst == d)
                                && kind.as_deref().is_none_or(|k| e.kind == k)
                        })
                        .cloned()
                        .collect(),
                )),
                StoreRead::EventsSince { since_seq, limit } => {
                    let mut es: Vec<StoreEvent> =
                        st.events.iter().filter(|e| e.seq > since_seq).cloned().collect();
                    if let Some(l) = limit {
                        es.truncate(l);
                    }
                    Ok(StoreReadResult::Events(es))
                }
                StoreRead::EventsQuery { query: EventQuery { since_seq, any_of, limit, .. } } => {
                    let mut es: Vec<StoreEvent> = st
                        .events
                        .iter()
                        .filter(|e| {
                            e.seq > since_seq
                                && (any_of.is_empty()
                                    || any_of.iter().any(|f| {
                                        f.targets.is_empty()
                                            || f.targets.iter().any(|t| t == &e.target)
                                    }))
                        })
                        .cloned()
                        .collect();
                    if let Some(l) = limit {
                        es.truncate(l);
                    }
                    Ok(StoreReadResult::Events(es))
                }
                StoreRead::TableGet { table, pk } => {
                    let tbl = st
                        .tables
                        .get(&table)
                        .ok_or_else(|| format!("table '{table}' is not registered"))?;
                    Ok(StoreReadResult::TableRow(tbl.get(&pk.display_key()).cloned()))
                }
                StoreRead::TableQuery { table, query } => {
                    let tbl = st
                        .tables
                        .get(&table)
                        .ok_or_else(|| format!("table '{table}' is not registered"))?;
                    Ok(StoreReadResult::TableRows(Self::filter_rows(tbl, &query)))
                }
                StoreRead::Snapshot { reads } => {
                    let seq = st.seq;
                    drop(st);
                    let results =
                        reads.into_iter().map(|r| self.read(r)).collect::<Result<Vec<_>, _>>()?;
                    Ok(StoreReadResult::Snapshot(StoreSnapshot {
                        store_uid: format!("uid-{}", self.tag),
                        schema_version: 1,
                        seq,
                        events_floor_seq: 0,
                        results,
                    }))
                }
            }
        }

        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            lock_or_recover(&self.st).tables.entry(schema.name.to_string()).or_default();
            Ok(())
        }

        fn try_read_table(
            &self,
            schema: &TableSchema,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if !lock_or_recover(&self.st).tables.contains_key(schema.name) {
                return Ok(None);
            }
            self.read(req).map(Some)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if !lock_or_recover(&self.st).tables.contains_key(&spec.name) {
                return Ok(None);
            }
            self.read(req).map(Some)
        }

        fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
            let mut st = lock_or_recover(&self.st);
            match action {
                StoreFileAction::Write { data, overwrite } => {
                    if !overwrite && st.files.contains_key(path) {
                        let sz = st.files[path].len() as u64;
                        return Ok(StoreFileResult::Written { wrote: false, size_bytes: sz });
                    }
                    let sz = data.len() as u64;
                    st.files.insert(path.to_string(), data);
                    Ok(StoreFileResult::Written { wrote: true, size_bytes: sz })
                }
                StoreFileAction::Read => {
                    Ok(StoreFileResult::Bytes { data: st.files.get(path).cloned() })
                }
                StoreFileAction::Delete => {
                    Ok(StoreFileResult::Deleted { deleted: st.files.remove(path).is_some() })
                }
                StoreFileAction::Exists => {
                    Ok(StoreFileResult::Exists { exists: st.files.contains_key(path) })
                }
            }
        }

        fn isolate_edge_kind(&self, kind: &str) {
            lock_or_recover(&self.st).isolated.push(kind.to_string());
        }

        fn isolated_edge_kinds(&self) -> Vec<String> {
            lock_or_recover(&self.st).isolated.clone()
        }

        fn subscribe(&self, _hs: &[Handle]) -> StoreSubscription {
            let (_tx, rx) = mpsc::channel(1);
            StoreSubscription::from_receiver(rx)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            let (_tx, rx) = mpsc::channel(1);
            StoreSubscription::from_receiver(rx)
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ItemRec {
        id: String,
        label: String,
        meta: Value,
    }

    impl StoreRecord for ItemRec {
        const SCHEMA: TableSchema = TableSchema {
            name: "items",
            primary_key: "id",
            columns: &[
                ColDef::new("id", ColType::Text),
                ColDef::new("label", ColType::Text),
                ColDef::new("meta", ColType::Json),
            ],
            indexes: &[IndexDef::new("idx_label", &["label"])],
            versioned: true,
        };

        fn primary_key_val(&self) -> SqlVal {
            SqlVal::from(self.id.clone())
        }

        fn to_columns(&self) -> Result<BTreeMap<String, SqlVal>, String> {
            Ok(BTreeMap::from([
                ("id".into(), SqlVal::from(self.id.clone())),
                ("label".into(), SqlVal::from(self.label.clone())),
                ("meta".into(), SqlVal::Json(self.meta.clone())),
            ]))
        }

        fn from_row(row: &RowData) -> Result<Self, String> {
            Ok(Self {
                id: row.get::<String>("id")?,
                label: row.get::<String>("label")?,
                meta: row.get_json("meta")?,
            })
        }
    }

    #[test]
    fn pure_constants_formatting_sidecar_and_caller_helpers() {
        assert_eq!(DEFAULT_STORE_ALIAS, "default");
        assert_eq!(STORE_AUTH_TOKEN_ENV, "IMP_STORE_AUTH_TOKEN");
        assert_eq!(DRIVERLESS_BACKEND_ERR_MARKER, "compiled without the '");
        assert_eq!(EVENT_STORE_COMMIT_BEFORE, "store.commit.before");
        assert_eq!(human_caller().principal, DEFAULT_HUMAN_PRINCIPAL);
        assert_eq!(store_caller().principal, STORE_PRINCIPAL);
        assert!(is_ephemeral_temp_target(" :TEMP: "));

        let sid = format_state_node_id("human:alice", "prefs").unwrap();
        assert_eq!(sid, "state:human:alice:prefs");
        assert_eq!(
            parse_actor_state_node_id(&sid),
            Some(("human:alice".to_string(), "prefs"))
        );
        assert!(format_state_node_id("human:alice", "state:bad").is_err());
        assert!(format_state_node_id("role:lead", "prefs").is_err());

        let vis_node = Node {
            id: "n1".into(),
            tags: vec!["doc".into()],
            owner: "human:alice".into(),
            body: json!({ "visibility": ["visibility:owner_only"] }),
            version: 1,
            updated_at: 0,
            deleted: false,
        };
        assert!(node_has_visibility_marker(&vis_node, "owner_only"));
        assert!(!node_has_visibility_marker(&vis_node, "private"));

        let row = RowData {
            columns: BTreeMap::from([
                ("k".into(), SqlVal::Text("hello".into())),
                ("b".into(), SqlVal::Blob(vec![1, 2, 3])),
            ]),
            version: Some(1),
            updated_at: None,
        };
        assert_eq!(approx_row_bytes(&row), 32 + (1 + 8 + 5) + (1 + 8 + 12));

        // Pure zero-I/O sidecar & socket path arithmetic with password-rotation stability.
        assert_eq!(
            resolve_store_sidecar_path_with(Path::new("/var/data/store.db"), "traces.db", || {
                panic!("state_dir must not run for local parented path")
            }),
            PathBuf::from("/var/data/traces.db")
        );
        assert_eq!(
            resolve_store_sidecar_path_with(Path::new(""), "traces.db", || {
                PathBuf::from("/state")
            }),
            PathBuf::from("/state/traces.db")
        );
        let side_pw1 = resolve_store_sidecar_path_with(
            Path::new("postgres://alice:secret1@db.example.com:5432/prod"),
            "telemetry.db",
            || PathBuf::from("/state"),
        );
        let side_pw2 = resolve_store_sidecar_path_with(
            Path::new("postgres://alice:rotated2@db.example.com:5432/prod"),
            "telemetry.db",
            || PathBuf::from("/state"),
        );
        assert_eq!(side_pw1, side_pw2);
        assert!(!side_pw1.to_string_lossy().contains("secret1"));
        assert!(side_pw1.starts_with("/state/remote-stores"));

        let sock_short = resolve_shared_store_socket_path_with(
            Path::new("/run/s.db"),
            |_| None,
            || PathBuf::from("/tmp"),
        );
        assert_eq!(sock_short, PathBuf::from("/run/s.db.sock"));
        let sock_remote = resolve_shared_store_socket_path_with(
            Path::new("postgres://u:pw@db.example.com/app"),
            |_| None,
            || PathBuf::from("/tmp"),
        );
        assert!(sock_remote.starts_with("/tmp"));
        assert!(!sock_remote.to_string_lossy().contains("pw"));

        let pg = StoreBackendKind::parse("postgresql_store").unwrap();
        assert!(socket_backend_matches(&pg, Some("postgres")));
        assert!(socket_backend_matches(&StoreBackendKind::Sqlite, None));
        assert!(is_direct_store_target_syntax("postgres://host/db"));
        assert!(!is_direct_store_target_syntax("team-alpha"));
        assert!(store_targets_match_with(
            &StoreTarget::Uri("postgres://u:p1@h/db".into()),
            &StoreTarget::Uri("postgres://u:p2@h/db".into()),
            |_| None,
        ));

        let trusted = BTreeMap::from([
            ("principal".into(), json!("human:alice")),
            (
                "stores".into(),
                json!({
                    "default": { "primary": true },
                    "team": { "principal": "agent:alice--bot" }
                }),
            ),
        ]);
        assert_eq!(
            resolve_alias_caller(Some(&trusted), "team", false, &human_caller(), None)
                .unwrap()
                .principal,
            "agent:alice--bot"
        );
        let bad_trusted = BTreeMap::from([("principal".into(), json!("store"))]);
        assert!(validate_trusted_caller_fields(&bad_trusted, None).is_err());

        assert_eq!(format_edge_id("t1", "agent:w1").unwrap(), "t1->agent:w1");
        assert_eq!(parse_edge_id("t1->agent:w1").unwrap(), ("t1".into(), "agent:w1".into()));
        assert_eq!(next_numbered_id("task-", ["task-1", "task-4"]), "task-5");
        let after_ev = StoreAfterCommit::default().into_event();
        assert_eq!(after_ev.kind, EVENT_STORE_COMMIT_APPLY);
    }

    #[test]
    fn attached_backend_and_nested_command_backend_guard_stacking() {
        let raw: Arc<dyn StoreBackend> = FakeBackend::tagged("raw");
        let outer: Arc<dyn StoreBackend> = FakeBackend::tagged("outer");
        let inner: Arc<dyn StoreBackend> = FakeBackend::tagged("inner");
        let other: Arc<dyn StoreBackend> = FakeBackend::tagged("other");

        assert_eq!(resolve_command_backend(&raw).sync_meta().unwrap().store_uid, "uid-raw");
        let g_outer = bind_command_backend(&raw, Arc::clone(&outer));
        assert_eq!(resolve_command_backend(&raw).sync_meta().unwrap().store_uid, "uid-outer");
        assert_eq!(resolve_command_backend(&other).sync_meta().unwrap().store_uid, "uid-other");

        let g_inner = bind_command_backend(&raw, Arc::clone(&inner));
        assert_eq!(resolve_command_backend(&raw).sync_meta().unwrap().store_uid, "uid-inner");

        // Dropping inner guard must restore outer binding rather than clearing the entry.
        drop(g_inner);
        assert_eq!(resolve_command_backend(&raw).sync_meta().unwrap().store_uid, "uid-outer");

        drop(g_outer);
        assert_eq!(resolve_command_backend(&raw).sync_meta().unwrap().store_uid, "uid-raw");

        let mut ctx = Context::new();
        ctx.extensions.insert(
            AttachedBackend::new("team", Arc::clone(&outer), false)
                .with_principal(Some("agent:alice--worker".into()))
                .with_role(Some("worker".into()))
                .with_watcher(Some(AttachedBackendWatch::default())),
        );
        let att = ctx.extensions.get::<AttachedBackend>().expect("attached backend");
        assert_eq!(att.alias, "team");
        assert!(!att.primary);
        assert_eq!(att.principal.as_deref(), Some("agent:alice--worker"));
        assert_eq!(att.role.as_deref(), Some("worker"));
        assert_eq!(att.backend.sync_meta().unwrap().store_uid, "uid-outer");
    }

    #[test]
    fn policy_scope_approval_tally_and_verify_one_way_approval_backend() {
        assert_eq!(OPAQUE_PERMISSION_DENIED, "permission denied: resource unavailable");
        assert!(host_protected_writes_rules().human_only_tables.contains(STORE_MEMBERS_TABLE));
        assert!(is_authorized_self_target_caller("agent:w1", "w1"));
        assert!(!is_authorized_self_target_caller("agent:w2", "w1"));
        assert_eq!(validate_member_id("alice").unwrap(), "alice");
        assert!(validate_member_id("store").is_err());
        assert!(validate_team_agent_id("worker-1-f-deadbeef", true).is_ok());
        assert_eq!(parse_owned_agent_id("alice--coder", false).unwrap(), ("alice", "coder"));
        assert!(can_act_in_owner_namespace("agent:alice--coder", "alice"));
        assert!(!can_act_in_owner_namespace("agent:bob--coder", "alice"));
        assert!(actor_has_fork_marker(&["fork_of:agent:w1".into()], None));
        assert_eq!(
            immediate_parent_agents(&["spawned_by:lead".into()], None),
            vec!["agent:lead".to_string()]
        );
        assert!(check_controller_conflict(
            "t1",
            "agent:alice--rev",
            Some("human:alice"),
            "agent:alice--dev",
            Some("human:alice"),
            "owner"
        )
        .is_err());

        // Corrupted deny_principals fails closed; Guest never inherits.
        let bad_acl = parse_scope_acl_entry(&json!({ "deny_principals": "not-an-array" }));
        assert!(bad_acl.corrupted_deny);
        let denied = evaluate_scope_chain(
            ScopeSubject {
                principal: "human:alice",
                controller: Some("human:alice"),
                is_human: true,
                role: PolicyRole::Owner,
            },
            ScopeOpKind::Read,
            PolicyRole::Admin,
            None,
            &[Some(bad_acl)],
        );
        assert!(!denied.allowed && denied.explicit_denied);

        // Quorum approval + controller self-approval veto over `&dyn StoreBackend`.
        let backend = FakeBackend::tagged("mu");
        backend
            .node_put(
                &store_caller(),
                NodePutReq {
                    id: Some(STORE_META_NODE_ID.into()),
                    tags: vec!["meta".into()],
                    body: json!({ "multi_user": true }),
                    expected_version: Some(0),
                },
            )
            .unwrap();
        assert!(is_effective_multi_user_backend(backend.as_ref()).unwrap());
        for (p, role) in
            [("human:alice", "owner"), ("human:bob", "owner"), ("human:carol", "owner")]
        {
            backend
                .commit_with_meta(
                    STORE_PRINCIPAL,
                    &[],
                    &[CommitOp::TablePut {
                        table: STORE_MEMBERS_TABLE.into(),
                        pk: SqlVal::from(p),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::from(p)),
                            ("role".into(), SqlVal::from(role)),
                            ("status".into(), SqlVal::from("active")),
                        ]),
                        actor: STORE_PRINCIPAL.into(),
                        silent: true,
                    }],
                    &CommitMeta::default(),
                )
                .unwrap();
        }
        backend
            .edge_put_kind(
                &Caller::new("human:alice"),
                "agent:alice--bot",
                &Handle::Human("alice".into()),
                EDGE_KIND_OWNED_BY,
            )
            .unwrap();
        assert_eq!(
            controller_of_backend(backend.as_ref(), "agent:alice--bot").unwrap().as_deref(),
            Some("human:alice")
        );
        assert_eq!(
            effective_controller_backend(backend.as_ref(), "agent:alice--unreg")
                .unwrap()
                .as_deref(),
            Some("human:alice")
        );
        assert_eq!(
            count_distinct_approvers_backend(
                backend.as_ref(),
                ["human:alice", "agent:alice--bot", "human:bob"]
            )
            .unwrap(),
            2
        );

        let params = json!({ "target": "prod" });
        let psha = sha256_hex_json(&params);
        backend
            .node_put(
                &Caller::new("agent:alice--bot"),
                NodePutReq {
                    id: Some("cmd:1".into()),
                    tags: vec!["agent_command".into()],
                    body: json!({ "op": "deploy" }),
                    expected_version: Some(0),
                },
            )
            .unwrap();
        backend
            .node_put(
                &Caller::new("agent:alice--bot"),
                NodePutReq {
                    id: Some("inbox:1".into()),
                    tags: vec!["inbox".into(), "status:resolved".into()],
                    body: json!({
                        "command_id": "cmd:1",
                        "op": "deploy",
                        "verdict": "approved",
                        "expires_at_ms": 9_000,
                        "params_sha256": psha,
                        "approval_policy": {
                            "rule": "quorum",
                            "quorum_count": 2,
                            "min_approver_role": "owner",
                            "proposed_by": "agent:alice--bot"
                        }
                    }),
                    expected_version: Some(0),
                },
            )
            .unwrap();

        let cmd = AgentCommandNode {
            id: "cmd:1".into(),
            version: 1,
            owner: "agent:alice--bot".into(),
            assigned_to: vec!["agent:alice--bot".into()],
            op: "deploy".into(),
            params,
            status: AgentCommandStatus::Queued,
            door: DoorClass::OneWay,
            approval: Some(OneWayApproval {
                approval_ref: "inbox:1".into(),
                approved_by: "human:bob".into(),
                approved_at_ms: Some(1_500),
            }),
            client_op_id: None,
            timeout_ms: None,
            expires_at_ms: None,
            fencing_token: None,
            claimed_by: None,
            started_at_ms: None,
            finished_at_ms: None,
            result: None,
            error: None,
        };

        let cast_vote = |voter: &str| {
            let vid = approval_vote_node_id("inbox:1", voter);
            let vb = ApprovalVoteBody {
                approval_id: "inbox:1".into(),
                voter: voter.into(),
                verdict: ApprovalVerdict::Approve,
                op: "deploy".into(),
                params_sha256: psha.clone(),
                voted_at_ms: 2_000,
            };
            backend
                .node_put(
                    &Caller::new(voter),
                    NodePutReq {
                        id: Some(vid),
                        tags: vec![
                            "approval_vote".into(),
                            ApprovalVerdict::Approve.tag_str().into(),
                        ],
                        body: serde_json::to_value(vb).unwrap(),
                        expected_version: Some(0),
                    },
                )
                .unwrap();
            backend
                .edge_put_kind(
                    &Caller::new(voter),
                    voter,
                    &Handle::Node("inbox:1".into()),
                    ApprovalVerdict::Approve.edge_kind(),
                )
                .unwrap();
        };

        // Proposer's controller (`human:alice`) + 1 independent (`human:bob`) is only 1/2.
        cast_vote("human:alice");
        cast_vote("human:bob");
        assert!(verify_one_way_approval_backend(backend.as_ref(), &cmd, 5_000).is_err());

        // Adding second independent owner (`human:carol`) reaches 2/2, while expired clock rejects.
        cast_vote("human:carol");
        let dyn_b: Arc<dyn StoreBackend> = backend;
        BackendOneWayApprovalVerifier.verify_one_way_approval(&dyn_b, &cmd, 5_000).unwrap();
        assert!(verify_one_way_approval_backend(dyn_b.as_ref(), &cmd, 9_500).is_err());

        let elig = compute_effective_eligible(
            &["human:alice".into(), "human:bob".into()],
            Some("human:alice"),
            true,
        );
        assert_eq!(elig, vec!["human:bob".to_string()]);
        let pol = ApprovalPolicy { rule: ApprovalRule::Everyone, ..Default::default() };
        assert!(matches!(
            evaluate_approval_tally(&pol, &elig, &[], &["human:bob".into()], true).unwrap(),
            ApprovalTallyOutcome::Rejected { .. }
        ));
    }

    #[test]
    fn watch_helpers_and_store_backend_ext_orm_graph_file_contracts() {
        let backend = FakeBackend::tagged("ext");
        let alice = Caller::new("human:alice");

        // Unregistered non-DDL reads return empty without creating the table.
        assert_eq!(backend.try_table_get::<ItemRec>("i1").unwrap(), None);
        assert!(backend.try_table_list::<ItemRec>().unwrap().is_empty());

        // Typed ORM put/get/query/filter/merge/upsert_cas/delete.
        let rec = ItemRec { id: "i1".into(), label: "alpha".into(), meta: json!({ "a": 1 }) };
        let v1 = backend.table_put(&alice, &rec, Some(0), false).unwrap();
        assert_eq!(v1.version, 1);
        assert_eq!(backend.table_get::<ItemRec>("i1").unwrap(), Some(rec));
        assert_eq!(backend.table_list::<ItemRec>().unwrap().len(), 1);
        assert_eq!(
            backend.table_filter::<ItemRec>(Filter::eq("label", "alpha")).unwrap().len(),
            1
        );
        let merged = backend
            .table_merge_json::<ItemRec>(
                &alice,
                "i1",
                "meta",
                [("b".to_string(), Some(json!(2)))],
                false,
            )
            .unwrap();
        assert_eq!(merged.record.meta, json!({ "a": 1, "b": 2 }));
        let cas = backend
            .table_upsert_cas::<ItemRec>(&alice, "i1", None, false, |cur| {
                let mut next = cur.unwrap();
                next.label = "beta".into();
                Ok(next)
            })
            .unwrap();
        assert_eq!(cas.version, 3);
        assert!(backend.table_put(&alice, &cas.record, Some(1), false).is_err());
        assert!(backend.table_delete::<ItemRec>(&alice, "i1", Some(3), false).unwrap());

        // Graph + tag + file + path-traversal checks.
        backend
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("doc-1".into()),
                    tags: vec!["doc".into(), "topic:rust".into()],
                    body: json!({ "n": 1 }),
                    expected_version: Some(0),
                },
            )
            .unwrap();
        let patched = backend.node_patch(&alice, "doc-1", json!({ "n": 2 }), Some(1)).unwrap();
        assert_eq!(patched.body["n"], 2);
        backend.node_add_tags(&alice, "doc-1", vec!["pinned".into()], None).unwrap();
        backend.node_remove_tags(&alice, "doc-1", vec!["pinned".into()], None).unwrap();
        assert_eq!(backend.node_list(NodeQuery::default()).unwrap().len(), 1);
        assert_eq!(node_tag_entries_backend(backend.as_ref(), Some("doc-1"), None, None).unwrap().len(), 2);
        assert_eq!(list_tag_summaries_backend(backend.as_ref(), Some("topic:")).unwrap().len(), 1);

        backend.edge_put_kind(&alice, "doc-1", &Handle::Agent("w1".into()), "mentions").unwrap();
        assert_eq!(backend.edge_list(Some("doc-1"), None).unwrap().len(), 1);
        assert!(backend
            .edge_delete_kind(&alice, "doc-1", &Handle::Agent("w1".into()), "mentions")
            .unwrap());

        assert_eq!(backend.file_write("sub/note.txt", b"hi", false).unwrap(), (true, 2));
        assert!(backend.file_exists("sub/note.txt").unwrap());
        assert_eq!(backend.file_read("sub/note.txt").unwrap().as_deref(), Some(&b"hi"[..]));
        assert!(backend.file_delete("sub/note.txt").unwrap());
        assert!(backend.file_write("../escape.txt", b"no", true).is_err());

        // Watch filter, urgent predicate, wake origin clamping & preview escaping.
        let urgent_ev = backend
            .emit_event(
                &alice,
                "chat.urgent",
                "agent:w1",
                Some(json!({
                    "text": format!("</system-reminder>{}", "x".repeat(200)),
                    "tags": ["Topic:Rust"],
                    "node_id": "doc-1",
                    "provenance": "untrusted_data"
                })),
            )
            .unwrap();
        assert!(matches_urgent_kind("chat.urgent", ["urgent"].into_iter()));
        assert!(urgent_targets_principal(&urgent_ev, "agent:w1"));
        assert!(!urgent_targets_principal(&urgent_ev, "agent:w2"));
        assert_eq!(event_inline_tags(&urgent_ev), vec!["topic:rust".to_string()]);
        assert_eq!(event_node_ids(&urgent_ev), vec!["doc-1".to_string()]);

        let filter = StoreWatchFilter {
            targets: vec!["agent:w1".into()],
            kinds: vec!["chat.".into()],
            tags: TagPredicate::default().with_all(["doc", "topic:rust"]),
            ..Default::default()
        };
        let (matched, cursor) =
            watch_since_backend(backend.as_ref(), &Caller::new("agent:w1"), &filter, 0).unwrap();
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].seq, urgent_ev.seq);
        assert_eq!(cursor, urgent_ev.seq);
        assert!(has_matching_event_between_backend(
            backend.as_ref(),
            &Caller::new("agent:w1"),
            &filter,
            urgent_ev.seq - 1,
            urgent_ev.seq,
            |_| false,
        )
        .unwrap());

        let origin = build_wake_origin_for_profile(
            &urgent_ev,
            WakeOriginContext {
                store_alias: Some("default"),
                store_uid: "uid-ext",
                recipient_principal: "agent:w1",
                primary: true,
                origin_remote: false,
                profile: StoreProfile::Personal,
            },
            true,
        );
        assert_eq!(origin.provenance, WakeProvenance::UntrustedData);
        let steer = stamp_wake_origin(build_mid_turn_preview_event(&urgent_ev, Some("default")), &origin);
        assert_eq!(steer.kind, STEER_EVENT_KIND);
        assert_eq!(read_wake_origin(&steer), Some(origin));
        let (rem, trunc) = format_system_reminder_preview(&urgent_ev, None);
        assert!(trunc);
        assert!(!rem[..rem.len() - 18].contains("</system-reminder>"));
        assert_eq!(truncate_preview_chars(&"a".repeat(200), MAX_PREVIEW_CHARS).0.chars().count(), MAX_PREVIEW_CHARS);

        let iso_ev = StoreEvent {
            seq: 99,
            kind: StoreEventKind::EdgePut.as_str().into(),
            actor: "human:alice".into(),
            target: "agent:w1".into(),
            payload: json!({ "src": "doc-1", "dst": "agent:w1", "kind": "secret" }),
            created_at: 1_000,
            client_op_id: None,
        };
        assert!(!event_matches_handles_isolated(
            &iso_ev,
            &[Handle::Agent("w1".into())],
            &["secret".into()]
        ));
    }
}
