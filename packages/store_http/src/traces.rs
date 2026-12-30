//! Ephemeral, bounded, short-TTL live trace ring buffer and SSE stream
//! (`POST /api/v1/traces`, `GET /api/v1/traces`, `GET /api/v1/traces/stream`),
//! strictly isolated from Store `events.seq` (`INV-TOPO-13`, `OD-5`).

use crate::auth::{
    check_auth_backend_active, identity_revocation_token, is_store_member_active_async,
    AuthContext,
};
use crate::config::{ApiError, DISCOVERY_PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use crate::handlers::{extract_json, json_no_store};
use crate::server::{run_blocking, AppState};
use crate::sse::{parse_last_event_id, LAST_EVENT_ID_HEADER};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    epoch_now_ms, validate_id, StoreBackend, StoreEvent, StoreRead, StoreReadResult,
};
use impromptu_store::SessionReadPolicy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;

/// Default maximum number of entries held in [`TraceRing`].
pub const DEFAULT_TRACE_RING_CAPACITY: usize = 2_000;
/// Hard ceiling on [`TraceRing`] entry capacity.
pub const MAX_TRACE_RING_CAPACITY: usize = 50_000;
/// Default maximum total retained payload+metadata bytes in [`TraceRing`] (16 MiB).
pub const DEFAULT_TRACE_RING_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Hard ceiling on [`TraceRing`] byte capacity (64 MiB).
pub const MAX_TRACE_RING_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Default short-TTL retention for ephemeral trace entries (24 hours).
pub const DEFAULT_TRACE_TTL_MS: i64 = 24 * 60 * 60 * 1_000;
/// Minimum configurable trace TTL (1 second).
pub const MIN_TRACE_TTL_MS: i64 = 1_000;
/// Maximum configurable trace TTL (72 hours).
pub const MAX_TRACE_TTL_MS: i64 = 72 * 60 * 60 * 1_000;
/// Hard JSON body limit for `POST /api/v1/traces` (512 KiB).
pub const MAX_TRACE_BODY_BYTES: usize = 512 * 1024;
/// Maximum serialized byte size of a single trace entry payload (64 KiB).
pub const MAX_TRACE_ENTRY_BYTES: usize = 64 * 1024;
/// Maximum entries accepted in a single `POST /api/v1/traces` request.
pub const MAX_TRACE_BATCH_ENTRIES: usize = 256;
/// Canonical presence trace kind for live `<imp-frame>` widgets.
pub const PRESENCE_KIND_WIDGET: &str = "widget.presence";
/// Canonical presence trace kind for active scope/session heartbeats.
pub const PRESENCE_KIND_SESSION: &str = "session.here";
/// Maximum serialized byte size of a single presence trace payload (4 KiB).
pub const MAX_PRESENCE_PAYLOAD_BYTES: usize = 4 * 1024;
const DEFAULT_TRACE_QUERY_LIMIT: usize = 200;
const MAX_TRACE_QUERY_LIMIT: usize = 500;
const MAX_TRACE_KINDS_FILTER: usize = 32;
const TRACE_SSE_CHANNEL_CAPACITY: usize = 128;
const TRACE_SSE_BATCH_CAP: usize = 256;
const MAX_TRACE_PAYLOAD_DEPTH: usize = 12;

/// Returns `true` when `kind` is an ephemeral multiplayer presence trace kind.
pub fn is_presence_trace_kind(kind: &str) -> bool {
    matches!(kind, PRESENCE_KIND_WIDGET | PRESENCE_KIND_SESSION)
}

/// Configuration for the ephemeral `/api/v1/traces*` ring buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TraceConfig {
    pub max_entries: usize,
    pub max_bytes: usize,
    pub ttl_ms: i64,
}

impl Default for TraceConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_TRACE_RING_CAPACITY,
            max_bytes: DEFAULT_TRACE_RING_MAX_BYTES,
            ttl_ms: DEFAULT_TRACE_TTL_MS,
        }
    }
}

impl TraceConfig {
    pub fn validated(&self) -> Result<Self, String> {
        if !(1..=MAX_TRACE_RING_CAPACITY).contains(&self.max_entries) {
            return Err(format!(
                "store.http.traces.max_entries must be in 1..={MAX_TRACE_RING_CAPACITY}"
            ));
        }
        if !(1024..=MAX_TRACE_RING_MAX_BYTES).contains(&self.max_bytes) {
            return Err(format!(
                "store.http.traces.max_bytes must be in 1024..={MAX_TRACE_RING_MAX_BYTES}"
            ));
        }
        if !(MIN_TRACE_TTL_MS..=MAX_TRACE_TTL_MS).contains(&self.ttl_ms) {
            return Err(format!(
                "store.http.traces.ttl_ms must be in {MIN_TRACE_TTL_MS}..={MAX_TRACE_TTL_MS}"
            ));
        }
        Ok(self.clone())
    }
}

/// Single trace item supplied to `POST /api/v1/traces`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceAppendItem {
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub turn: u64,
    #[serde(default)]
    pub step: u32,
    pub kind: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(default)]
    pub scope_node_id: Option<String>,
    #[serde(default)]
    pub owner_only: bool,
    #[serde(default)]
    pub ttl_ms: Option<i64>,
}

/// Request body for `POST /api/v1/traces`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceAppendRequest {
    pub entries: Vec<TraceAppendItem>,
}

/// Stored, sanitized trace record returned by `GET /api/v1/traces` and
/// streamed over `GET /api/v1/traces/stream`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceRecord {
    pub seq: u64,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub turn: u64,
    pub step: u32,
    pub kind: String,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_node_id: Option<String>,
    pub owner_only: bool,
    pub owner_principal: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone)]
struct RingSlot {
    record: TraceRecord,
    approx_bytes: usize,
}

#[derive(Debug)]
struct TraceRingInner {
    max_entries: usize,
    max_bytes: usize,
    ttl_ms: i64,
    head_seq: u64,
    oldest_covered_after: u64,
    total_bytes: usize,
    entries: VecDeque<RingSlot>,
}

impl TraceRingInner {
    fn new(cfg: &TraceConfig) -> Self {
        Self {
            max_entries: cfg.max_entries,
            max_bytes: cfg.max_bytes,
            ttl_ms: cfg.ttl_ms,
            head_seq: 0,
            oldest_covered_after: 0,
            total_bytes: 0,
            entries: VecDeque::new(),
        }
    }

    fn prune_expired(&mut self, now_ms: i64) {
        while let Some(front) = self.entries.front() {
            if now_ms >= front.record.expires_at_ms {
                if let Some(evicted) = self.entries.pop_front() {
                    self.total_bytes = self.total_bytes.saturating_sub(evicted.approx_bytes);
                    self.oldest_covered_after =
                        self.oldest_covered_after.max(evicted.record.seq);
                }
            } else {
                break;
            }
        }
        if self
            .entries
            .iter()
            .any(|slot| now_ms >= slot.record.expires_at_ms)
        {
            let mut removed_bytes = 0usize;
            self.entries.retain(|slot| {
                let keep = now_ms < slot.record.expires_at_ms;
                if !keep {
                    removed_bytes = removed_bytes.saturating_add(slot.approx_bytes);
                }
                keep
            });
            self.total_bytes = self.total_bytes.saturating_sub(removed_bytes);
        }
    }

    fn push(&mut self, record: TraceRecord, approx_bytes: usize, now_ms: i64) {
        self.prune_expired(now_ms);
        self.entries.push_back(RingSlot {
            record,
            approx_bytes,
        });
        self.total_bytes = self.total_bytes.saturating_add(approx_bytes);
        while self.entries.len() > self.max_entries || self.total_bytes > self.max_bytes {
            let Some(evicted) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.approx_bytes);
            self.oldest_covered_after = self.oldest_covered_after.max(evicted.record.seq);
        }
    }
}

pub(crate) struct TraceSliceQuery<'a> {
    pub(crate) agent_id: Option<&'a str>,
    pub(crate) session_id: Option<&'a str>,
    pub(crate) kinds: Option<&'a [String]>,
    pub(crate) scope_node_id: Option<&'a str>,
    pub(crate) limit: usize,
}

/// Thread-safe, bounded, short-TTL in-memory trace ring + broadcast notifier.
pub(crate) struct TraceHub {
    inner: Mutex<TraceRingInner>,
    notify_tx: watch::Sender<u64>,
}

impl TraceHub {
    pub(crate) fn new(cfg: &TraceConfig) -> Self {
        let (notify_tx, _) = watch::channel(0u64);
        Self {
            inner: Mutex::new(TraceRingInner::new(cfg)),
            notify_tx,
        }
    }

    pub(crate) fn append(
        &self,
        items: Vec<TraceRecordSeed>,
        now_ms: i64,
    ) -> Result<(u64, u64, usize), ApiError> {
        let mut g = lock_or_recover(&self.inner);
        g.prune_expired(now_ms);
        let ttl_ms = g.ttl_ms;
        let max_bytes = g.max_bytes;
        let mut first_seq = 0u64;
        let mut appended = 0usize;
        for item in items {
            let approx_bytes = item.approx_bytes;
            if approx_bytes > max_bytes {
                return Err(ApiError::payload_too_large(
                    "trace entry exceeds ring byte capacity",
                ));
            }
            g.head_seq = g.head_seq.saturating_add(1);
            let seq = g.head_seq;
            if first_seq == 0 {
                first_seq = seq;
            }
            let eff_ttl = item
                .ttl_ms
                .map(|raw| raw.clamp(MIN_TRACE_TTL_MS, ttl_ms))
                .unwrap_or(ttl_ms);
            let record = TraceRecord {
                seq,
                agent_id: item.agent_id,
                session_id: item.session_id,
                turn: item.turn,
                step: item.step,
                kind: item.kind,
                payload: item.payload,
                scope_node_id: item.scope_node_id,
                owner_only: item.owner_only,
                owner_principal: item.owner_principal,
                created_at_ms: now_ms,
                expires_at_ms: now_ms.saturating_add(eff_ttl),
            };
            g.push(record, approx_bytes, now_ms);
            appended = appended.saturating_add(1);
        }
        let head = g.head_seq;
        drop(g);
        if appended > 0 {
            let _ = self.notify_tx.send(head);
        }
        Ok((first_seq, head, appended))
    }

    pub(crate) fn head_and_oldest(&self, now_ms: i64) -> (u64, u64) {
        let mut g = lock_or_recover(&self.inner);
        g.prune_expired(now_ms);
        (g.head_seq, g.oldest_covered_after)
    }

    pub(crate) fn slice_since(
        &self,
        since_seq: u64,
        query: TraceSliceQuery<'_>,
        now_ms: i64,
    ) -> TraceSlice {
        let mut g = lock_or_recover(&self.inner);
        g.prune_expired(now_ms);
        if since_seq > g.head_seq {
            return TraceSlice::Ahead {
                head_seq: g.head_seq,
                oldest_seq: g.oldest_covered_after,
            };
        }
        if since_seq < g.oldest_covered_after {
            return TraceSlice::Behind {
                head_seq: g.head_seq,
                oldest_seq: g.oldest_covered_after,
            };
        }
        let mut out = Vec::new();
        let mut covered = since_seq;
        let mut has_more = false;
        for slot in &g.entries {
            if slot.record.seq <= since_seq {
                continue;
            }
            if let Some(aid) = query.agent_id {
                if slot.record.agent_id != aid {
                    covered = slot.record.seq;
                    continue;
                }
            }
            if let Some(sid) = query.session_id {
                if slot.record.session_id.as_deref() != Some(sid) {
                    covered = slot.record.seq;
                    continue;
                }
            }
            if let Some(ks) = query.kinds {
                if !ks.iter().any(|k| k == &slot.record.kind) {
                    covered = slot.record.seq;
                    continue;
                }
            }
            if let Some(scid) = query.scope_node_id {
                if slot.record.scope_node_id.as_deref() != Some(scid) {
                    covered = slot.record.seq;
                    continue;
                }
            }
            if out.len() >= query.limit {
                has_more = true;
                break;
            }
            covered = slot.record.seq;
            out.push(slot.record.clone());
        }
        if !has_more {
            covered = g.head_seq;
        }
        TraceSlice::Hit {
            head_seq: g.head_seq,
            oldest_seq: g.oldest_covered_after,
            covered_through: covered,
            has_more,
            entries: out,
        }
    }
}

pub(crate) struct TraceRecordSeed {
    agent_id: String,
    session_id: Option<String>,
    turn: u64,
    step: u32,
    kind: String,
    payload: Value,
    scope_node_id: Option<String>,
    owner_only: bool,
    owner_principal: String,
    ttl_ms: Option<i64>,
    approx_bytes: usize,
}

pub(crate) enum TraceSlice {
    Hit {
        head_seq: u64,
        oldest_seq: u64,
        covered_through: u64,
        has_more: bool,
        entries: Vec<TraceRecord>,
    },
    Behind {
        head_seq: u64,
        oldest_seq: u64,
    },
    Ahead {
        head_seq: u64,
        oldest_seq: u64,
    },
}

fn is_valid_trace_ident(raw: &str, max_len: usize) -> bool {
    let t = raw.trim();
    !t.is_empty()
        && t.len() <= max_len
        && !t.chars().any(char::is_control)
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

fn is_proto_key(key: &str) -> bool {
    matches!(key, "__proto__" | "constructor" | "prototype")
}

fn has_proto_key_in_value(val: &Value, depth: usize) -> bool {
    if depth > MAX_TRACE_PAYLOAD_DEPTH {
        return false;
    }
    match val {
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| is_proto_key(k) || has_proto_key_in_value(v, depth + 1)),
        Value::Array(items) => items
            .iter()
            .any(|v| has_proto_key_in_value(v, depth + 1)),
        _ => false,
    }
}

fn is_redacted_trace_key(key: &str) -> bool {
    if is_proto_key(key) {
        return true;
    }
    let low = key.to_ascii_lowercase();
    low.ends_with("signature")
        || low.ends_with("_sig")
        || low.contains("secret")
        || low.contains("password")
        || low.contains("api_key")
        || matches!(
            low.as_str(),
            "endpoint"
                | "catalog_delta"
                | "meta"
                | "cwd"
                | "user_input"
                | "reply"
                | "authorization"
                | "cookie"
                | "token"
                | "access_token"
                | "refresh_token"
        )
}

fn sanitize_trace_value(val: &Value, depth: usize) -> Value {
    if depth > MAX_TRACE_PAYLOAD_DEPTH {
        return Value::Null;
    }
    match val {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if !is_redacted_trace_key(k) {
                    out.insert(k.clone(), sanitize_trace_value(v, depth + 1));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| sanitize_trace_value(v, depth + 1))
                .collect(),
        ),
        Value::String(s) => Value::String(
            s.chars()
                .filter(|&c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn check_agent_id_matches_caller(caller: &str, agent_id: &str) -> bool {
    if agent_id == caller {
        return true;
    }
    if let Some(bare) = caller.strip_prefix("agent:") {
        if agent_id == bare {
            return true;
        }
    }
    false
}

fn is_trace_visible(
    auth: &AuthContext,
    policy: &SessionReadPolicy,
    backend: &dyn StoreBackend,
    rec: &TraceRecord,
    cache: &mut HashMap<String, bool>,
) -> Result<bool, String> {
    let caller = auth.identity.principal.as_str();
    let agent_node_id = if rec.agent_id.contains(':') {
        rec.agent_id.clone()
    } else {
        format!("agent:{}", rec.agent_id)
    };
    if rec.owner_only {
        let is_owner_caller = auth.identity.scope.is_owner() && auth.identity.principal.is_human();
        if rec.owner_principal != caller && !is_owner_caller {
            return Ok(false);
        }
    }
    if let Some(ref scope_id) = rec.scope_node_id {
        let node = match backend.read(StoreRead::Node {
            id: scope_id.clone(),
        }) {
            Ok(StoreReadResult::Node(Some(n))) if !n.deleted => n,
            Ok(StoreReadResult::Node(_)) => return Ok(false),
            Ok(_) => return Err("unexpected StoreReadResult for scope node".into()),
            Err(e) => return Err(e),
        };
        if !policy
            .is_node_visible_for_backend(backend, &node)
            .map_err(|e| e.message)?
        {
            return Ok(false);
        }
    }
    if let StoreReadResult::Node(Some(agent_node)) = backend.read(StoreRead::Node {
        id: agent_node_id.clone(),
    })? {
        if !agent_node.deleted
            && !policy
                .is_node_visible_for_backend(backend, &agent_node)
                .map_err(|e| e.message)?
        {
            return Ok(false);
        }
    }
    let synth = StoreEvent {
        seq: 0,
        kind: "trace.append".to_string(),
        target: rec
            .scope_node_id
            .clone()
            .unwrap_or_else(|| agent_node_id.clone()),
        actor: rec.owner_principal.clone(),
        payload: if rec.owner_only {
            json!({ "visibility": "owner_only" })
        } else {
            Value::Null
        },
        created_at: rec.created_at_ms,
        client_op_id: None,
    };
    policy
        .is_event_visible(backend, &synth, cache)
        .map_err(|e| e.message)
}

/// `POST /api/v1/traces` — appends bounded live trace items to the ephemeral
/// ring buffer without incrementing Store `events.seq`.
pub(crate) async fn handle_traces_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<TraceAppendRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    if req.entries.is_empty() {
        return Err(ApiError::bad_request("entries must not be empty"));
    }
    if req.entries.len() > MAX_TRACE_BATCH_ENTRIES {
        return Err(ApiError::bad_request(format!(
            "entries exceeds maximum of {MAX_TRACE_BATCH_ENTRIES} items"
        )));
    }

    let caller = auth.identity.principal.as_str().to_string();
    let is_owner = auth.identity.scope.is_owner() && auth.identity.principal.is_human();
    let mut seeds = Vec::with_capacity(req.entries.len());
    let mut scope_ids_to_check = Vec::new();

    for item in req.entries {
        let kind = item.kind.trim().to_string();
        if !is_valid_trace_ident(&kind, 64) {
            return Err(ApiError::bad_request("invalid trace kind"));
        }
        let is_presence = is_presence_trace_kind(&kind);
        let agent_id = match item.agent_id {
            Some(ref raw) => {
                let t = raw.trim();
                if !is_valid_trace_ident(t, 128) {
                    return Err(ApiError::bad_request("invalid trace agent_id"));
                }
                if is_presence {
                    if t != caller {
                        return Err(ApiError::forbidden());
                    }
                } else {
                    if auth.identity.principal.is_agent()
                        && !check_agent_id_matches_caller(&caller, t)
                    {
                        return Err(ApiError::forbidden());
                    }
                    if !is_owner && t.contains(':') && t != caller {
                        return Err(ApiError::forbidden());
                    }
                }
                t.to_string()
            }
            None => caller.clone(),
        };
        if is_presence {
            if !item.payload.is_object() {
                return Err(ApiError::bad_request(
                    "presence trace payload must be a JSON object",
                ));
            }
            if has_proto_key_in_value(&item.payload, 0) {
                return Err(ApiError::bad_request(
                    "presence trace payload contains forbidden prototype key",
                ));
            }
        }
        let session_id = match item.session_id {
            Some(ref raw) => {
                let t = raw.trim();
                if t.is_empty() {
                    None
                } else if is_valid_trace_ident(t, 128) {
                    Some(t.to_string())
                } else {
                    return Err(ApiError::bad_request("invalid trace session_id"));
                }
            }
            None => None,
        };
        let scope_node_id = match item.scope_node_id {
            Some(ref raw) => {
                let t = raw.trim();
                if t.is_empty() {
                    None
                } else {
                    validate_id("scope_node_id", t).map_err(ApiError::bad_request)?;
                    scope_ids_to_check.push(t.to_string());
                    Some(t.to_string())
                }
            }
            None => None,
        };
        let clean_payload = sanitize_trace_value(&item.payload, 0);
        let payload_bytes = serde_json::to_vec(&clean_payload)
            .map_err(|_| ApiError::bad_request("invalid trace payload"))?
            .len();
        let entry_cap = if is_presence {
            MAX_PRESENCE_PAYLOAD_BYTES
        } else {
            MAX_TRACE_ENTRY_BYTES
        };
        if payload_bytes > entry_cap {
            return Err(ApiError::payload_too_large(format!(
                "trace entry payload exceeds {entry_cap} bytes"
            )));
        }
        let approx_bytes = payload_bytes
            .saturating_add(agent_id.len())
            .saturating_add(kind.len())
            .saturating_add(caller.len())
            .saturating_add(128);
        seeds.push(TraceRecordSeed {
            agent_id,
            session_id,
            turn: item.turn,
            step: item.step,
            kind,
            payload: clean_payload,
            scope_node_id,
            owner_only: item.owner_only,
            owner_principal: caller.clone(),
            ttl_ms: item.ttl_ms,
            approx_bytes,
        });
    }

    if !scope_ids_to_check.is_empty() {
        let policy = auth.session.read_policy();
        let backend = Arc::clone(state.store.backend());
        run_blocking(move || {
            for sid in scope_ids_to_check {
                match backend
                    .read(StoreRead::Node { id: sid })
                    .map_err(ApiError::bad_request)?
                {
                    StoreReadResult::Node(Some(node)) if !node.deleted => {
                        let visible = policy
                            .is_node_visible_for_backend(backend.as_ref(), &node)
                            .map_err(|_| ApiError::forbidden())?;
                        if !visible {
                            return Err(ApiError::forbidden());
                        }
                    }
                    StoreReadResult::Node(_) => {
                        return Err(ApiError::not_found("scope_node_id not found"));
                    }
                    _ => return Err(ApiError::internal()),
                }
            }
            Ok(())
        })
        .await?;
    }

    let now_ms = epoch_now_ms();
    let (first_seq, head_seq, count) = state.trace_hub.append(seeds, now_ms)?;
    Ok(json_no_store(
        StatusCode::CREATED,
        json!({
            "ok": true,
            "first_seq": first_seq,
            "head_seq": head_seq,
            "appended": count,
        }),
    ))
}

#[derive(Debug, Default)]
pub(crate) struct TraceQueryFilter {
    since: Option<u64>,
    since_seq: Option<u64>,
    agent_id: Option<String>,
    session_id: Option<String>,
    kinds: Option<Vec<String>>,
    scope_node_id: Option<String>,
    limit: usize,
}

fn parse_trace_query_pairs(pairs: Vec<(String, String)>) -> Result<TraceQueryFilter, ApiError> {
    let mut since: Option<u64> = None;
    let mut since_seq: Option<u64> = None;
    let mut agent_id: Option<String> = None;
    let mut session_id: Option<String> = None;
    let mut scope_node_id: Option<String> = None;
    let mut raw_limit: Option<usize> = None;
    let mut kinds_vec: Vec<String> = Vec::new();

    for (k, v) in pairs {
        match k.as_str() {
            "since" => {
                if since.is_some() {
                    return Err(ApiError::bad_request("duplicate since query parameter"));
                }
                since = Some(
                    v.trim()
                        .parse::<u64>()
                        .map_err(|_| ApiError::bad_request("invalid since query parameter"))?,
                );
            }
            "since_seq" => {
                if since_seq.is_some() {
                    return Err(ApiError::bad_request("duplicate since_seq query parameter"));
                }
                since_seq = Some(
                    v.trim()
                        .parse::<u64>()
                        .map_err(|_| ApiError::bad_request("invalid since_seq query parameter"))?,
                );
            }
            "agent_id" => {
                if agent_id.is_some() {
                    return Err(ApiError::bad_request("duplicate agent_id filter"));
                }
                let t = v.trim();
                if !t.is_empty() {
                    if !is_valid_trace_ident(t, 128) {
                        return Err(ApiError::bad_request("invalid agent_id filter"));
                    }
                    agent_id = Some(t.to_string());
                }
            }
            "session_id" => {
                if session_id.is_some() {
                    return Err(ApiError::bad_request("duplicate session_id filter"));
                }
                let t = v.trim();
                if !t.is_empty() {
                    if !is_valid_trace_ident(t, 128) {
                        return Err(ApiError::bad_request("invalid session_id filter"));
                    }
                    session_id = Some(t.to_string());
                }
            }
            "scope_node_id" => {
                if scope_node_id.is_some() {
                    return Err(ApiError::bad_request("duplicate scope_node_id filter"));
                }
                let t = v.trim();
                if !t.is_empty() {
                    validate_id("scope_node_id", t).map_err(ApiError::bad_request)?;
                    scope_node_id = Some(t.to_string());
                }
            }
            "kinds" => {
                for part in v.split(',') {
                    let t = part.trim();
                    if t.is_empty() {
                        continue;
                    }
                    if !is_valid_trace_ident(t, 64) {
                        return Err(ApiError::bad_request("invalid kinds filter"));
                    }
                    if !kinds_vec.iter().any(|existing| existing == t) {
                        if kinds_vec.len() >= MAX_TRACE_KINDS_FILTER {
                            return Err(ApiError::bad_request("too many kinds filters"));
                        }
                        kinds_vec.push(t.to_string());
                    }
                }
            }
            "limit" => {
                if raw_limit.is_some() {
                    return Err(ApiError::bad_request("duplicate limit query parameter"));
                }
                let parsed = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| ApiError::bad_request("invalid limit query parameter"))?;
                if parsed == 0 {
                    return Err(ApiError::bad_request("limit must be >= 1"));
                }
                raw_limit = Some(parsed.min(MAX_TRACE_QUERY_LIMIT));
            }
            other => {
                return Err(ApiError::bad_request(format!(
                    "unknown query parameter '{other}'"
                )));
            }
        }
    }

    if let (Some(a), Some(b)) = (since, since_seq) {
        if a != b {
            return Err(ApiError::bad_request("conflicting since and since_seq"));
        }
    }

    Ok(TraceQueryFilter {
        since,
        since_seq,
        agent_id,
        session_id,
        kinds: (!kinds_vec.is_empty()).then_some(kinds_vec),
        scope_node_id,
        limit: raw_limit.unwrap_or(DEFAULT_TRACE_QUERY_LIMIT),
    })
}

async fn verify_scope_node_readable(
    auth: &AuthContext,
    backend: &Arc<dyn StoreBackend>,
    scope_node_id: &str,
) -> Result<(), ApiError> {
    let policy = auth.session.read_policy();
    let backend = Arc::clone(backend);
    let sid = scope_node_id.to_string();
    run_blocking(move || match backend
        .read(StoreRead::Node { id: sid })
        .map_err(ApiError::bad_request)?
    {
        StoreReadResult::Node(Some(node)) if !node.deleted => {
            let visible = policy
                .is_node_visible_for_backend(backend.as_ref(), &node)
                .map_err(|_| ApiError::forbidden())?;
            if !visible {
                return Err(ApiError::forbidden());
            }
            Ok(())
        }
        StoreReadResult::Node(_) => Err(ApiError::not_found("scope_node_id not found")),
        _ => Err(ApiError::internal()),
    })
    .await
}

/// `GET /api/v1/traces` — bounded, ACL-filtered query over retained
/// short-TTL traces.
pub(crate) async fn handle_traces_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Result<Response, ApiError> {
    let filter = parse_trace_query_pairs(pairs)?;
    if let Some(ref sid) = filter.scope_node_id {
        verify_scope_node_readable(&auth, state.store.backend(), sid).await?;
    }
    let since = filter.since.or(filter.since_seq).unwrap_or(0);
    let now_ms = epoch_now_ms();
    let slice = state.trace_hub.slice_since(
        since,
        TraceSliceQuery {
            agent_id: filter.agent_id.as_deref(),
            session_id: filter.session_id.as_deref(),
            kinds: filter.kinds.as_deref(),
            scope_node_id: filter.scope_node_id.as_deref(),
            limit: filter.limit,
        },
        now_ms,
    );
    let (head_seq, oldest_seq, covered_through, has_more, candidates, resync_required) =
        match slice {
            TraceSlice::Hit {
                head_seq,
                oldest_seq,
                covered_through,
                has_more,
                entries,
            } => (head_seq, oldest_seq, covered_through, has_more, entries, false),
            TraceSlice::Behind {
                head_seq,
                oldest_seq,
            } => (head_seq, oldest_seq, oldest_seq, false, Vec::new(), true),
            TraceSlice::Ahead {
                head_seq,
                oldest_seq,
            } => (head_seq, oldest_seq, head_seq, false, Vec::new(), true),
        };

    let visible = if candidates.is_empty() {
        Vec::new()
    } else {
        let policy = auth.session.read_policy();
        let backend = Arc::clone(state.store.backend());
        let auth_clone = auth.clone();
        run_blocking(move || {
            let mut cache = HashMap::new();
            let mut out = Vec::with_capacity(candidates.len());
            for rec in candidates {
                match is_trace_visible(&auth_clone, &policy, backend.as_ref(), &rec, &mut cache) {
                    Ok(true) => out.push(rec),
                    Ok(false) => {}
                    Err(_) => return Err(ApiError::forbidden()),
                }
            }
            Ok(out)
        })
        .await?
    };

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "head_seq": head_seq,
            "oldest_seq": oldest_seq,
            "next_since": covered_through,
            "has_more": has_more,
            "resync_required": resync_required,
            "entries": visible,
        }),
    ))
}

async fn filter_visible_traces(
    auth: &AuthContext,
    backend: &Arc<dyn StoreBackend>,
    candidates: Vec<TraceRecord>,
) -> Result<Vec<TraceRecord>, String> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let policy = auth.session.read_policy();
    let backend = Arc::clone(backend);
    let auth_clone = auth.clone();
    tokio::task::spawn_blocking(move || {
        let mut cache = HashMap::new();
        let mut out = Vec::with_capacity(candidates.len());
        for rec in candidates {
            if is_trace_visible(&auth_clone, &policy, backend.as_ref(), &rec, &mut cache)? {
                out.push(rec);
            }
        }
        Ok(out)
    })
    .await
    .map_err(|_| "trace filter join failed".to_string())?
}

fn sse_json_frame(event_name: &str, id: Option<u64>, payload: &Value) -> Result<Event, Infallible> {
    let data = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    let mut ev = Event::default().event(event_name).data(data);
    if let Some(seq) = id {
        ev = ev.id(seq.to_string());
    }
    Ok(ev)
}

/// `GET /api/v1/traces/stream` — ACL-filtered SSE stream over the short-TTL
/// trace ring buffer (`hello`, `trace`, `resync`, `heartbeat`).
pub(crate) async fn handle_traces_stream(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(pairs): Query<Vec<(String, String)>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let filter = parse_trace_query_pairs(pairs)?;
    if let Some(ref sid) = filter.scope_node_id {
        verify_scope_node_readable(&auth, state.store.backend(), sid).await?;
    }
    let header_since = if let Some(first) = headers.get_all(LAST_EVENT_ID_HEADER).iter().next() {
        let mut vals = headers.get_all(LAST_EVENT_ID_HEADER).iter();
        let _ = vals.next();
        if vals.next().is_some() {
            return Err(ApiError::bad_request("multiple Last-Event-ID headers"));
        }
        let raw = first
            .to_str()
            .map_err(|_| ApiError::bad_request("malformed Last-Event-ID header"))?;
        Some(parse_last_event_id(raw).map_err(ApiError::bad_request)?)
    } else {
        None
    };
    let query_since = filter.since.or(filter.since_seq);
    if let (Some(qs), Some(hs)) = (query_since, header_since) {
        if qs != hs {
            return Err(ApiError::bad_request(
                "conflicting Last-Event-ID header and since query parameter",
            ));
        }
    }
    let requested_since = query_since.or(header_since);
    let agent_id = filter.agent_id;
    let session_id = filter.session_id;
    let kinds = filter.kinds;
    let scope_node_id = filter.scope_node_id;
    let limit = filter.limit;

    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(TRACE_SSE_CHANNEL_CAPACITY);
    let hub = Arc::clone(&state.trace_hub);
    let backend = Arc::clone(state.store.backend());
    let server_mu = state.server_auth.is_multi_user();
    let auth_backend = Arc::clone(&state.auth_backend);
    let mut acl_epoch_rx = state.sse_hub.subscribe_acl_epoch();
    let _ = *acl_epoch_rx.borrow_and_update();
    let shutdown = state.shutdown.clone();
    let stream_shutdown = shutdown.clone();
    let heartbeat_dur = Duration::from_millis(state.config.sse_heartbeat_ms);
    let revocation_dur = Duration::from_millis(state.config.sse_revocation_poll_ms);
    let ttl_ms = state.config.traces.ttl_ms;

    let producer = async move {
        let mut notify_rx = hub.notify_tx.subscribe();
        let rev_token = identity_revocation_token(auth_backend.as_ref(), &auth.identity);
        let now_ms = epoch_now_ms();
        let (head_seq, oldest_seq) = hub.head_and_oldest(now_ms);
        let hello = json!({
            "head_seq": head_seq,
            "oldest_seq": oldest_seq,
            "ttl_ms": ttl_ms,
        });
        if tx.send(sse_json_frame("hello", None, &hello)).await.is_err() {
            return;
        }

        let mut cursor = match requested_since {
            None => head_seq,
            Some(s) if s > head_seq => {
                let frame = json!({
                    "reason": "cursor_ahead",
                    "requested_since": s,
                    "head_seq": head_seq,
                    "oldest_seq": oldest_seq,
                });
                let _ = tx.send(sse_json_frame("resync", None, &frame)).await;
                return;
            }
            Some(s) if s < oldest_seq => {
                let frame = json!({
                    "reason": "gap_exceeded",
                    "requested_since": s,
                    "head_seq": head_seq,
                    "oldest_seq": oldest_seq,
                });
                let _ = tx.send(sse_json_frame("resync", None, &frame)).await;
                return;
            }
            Some(s) => s,
        };

        let mut hb = tokio::time::interval(heartbeat_dur);
        hb.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut rev_poll = tokio::time::interval(revocation_dur);
        rev_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        if auth.identity.is_expired_at(epoch_now_ms())
            || !is_store_member_active_async(&backend, server_mu, &auth.identity, false).await
        {
            return;
        }

        loop {
            loop {
                let batch_limit = limit.min(TRACE_SSE_BATCH_CAP);
                let slice = hub.slice_since(
                    cursor,
                    TraceSliceQuery {
                        agent_id: agent_id.as_deref(),
                        session_id: session_id.as_deref(),
                        kinds: kinds.as_deref(),
                        scope_node_id: scope_node_id.as_deref(),
                        limit: batch_limit,
                    },
                    epoch_now_ms(),
                );
                match slice {
                    TraceSlice::Ahead {
                        head_seq,
                        oldest_seq,
                    } => {
                        let frame = json!({
                            "reason": "cursor_ahead",
                            "requested_since": cursor,
                            "head_seq": head_seq,
                            "oldest_seq": oldest_seq,
                        });
                        let _ = tx.send(sse_json_frame("resync", None, &frame)).await;
                        return;
                    }
                    TraceSlice::Behind {
                        head_seq,
                        oldest_seq,
                    } => {
                        let frame = json!({
                            "reason": "gap_exceeded",
                            "requested_since": cursor,
                            "head_seq": head_seq,
                            "oldest_seq": oldest_seq,
                        });
                        let _ = tx.send(sse_json_frame("resync", None, &frame)).await;
                        return;
                    }
                    TraceSlice::Hit {
                        covered_through,
                        has_more,
                        entries,
                        ..
                    } => {
                        if !entries.is_empty() {
                            let visible =
                                match filter_visible_traces(&auth, &backend, entries).await {
                                    Ok(v) => v,
                                    Err(_) => return,
                                };
                            for rec in visible {
                                loop {
                                    match acl_epoch_rx.has_changed() {
                                        Ok(false) => break,
                                        Err(_) => return,
                                        Ok(true) => {
                                            let _ = *acl_epoch_rx.borrow_and_update();
                                            if auth.identity.is_expired_at(epoch_now_ms())
                                                || !is_store_member_active_async(
                                                    &backend,
                                                    server_mu,
                                                    &auth.identity,
                                                    false,
                                                )
                                                .await
                                            {
                                                return;
                                            }
                                        }
                                    }
                                }
                                let seq = rec.seq;
                                let payload = serde_json::to_value(&rec).unwrap_or(Value::Null);
                                if tx
                                    .send(sse_json_frame("trace", Some(seq), &payload))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                        }
                        cursor = covered_through;
                        if !has_more {
                            break;
                        }
                    }
                }
            }

            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                _ = tx.closed() => return,
                _ = async {
                    if let Some(ref tok) = rev_token {
                        tok.cancelled().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => return,
                acl_res = acl_epoch_rx.changed() => {
                    if acl_res.is_err() || auth.identity.is_expired_at(epoch_now_ms()) {
                        return;
                    }
                    if !is_store_member_active_async(&backend, server_mu, &auth.identity, false)
                        .await
                    {
                        return;
                    }
                }
                _ = rev_poll.tick() => {
                    let now_ms = epoch_now_ms();
                    if auth.identity.is_expired_at(now_ms) {
                        return;
                    }
                    if !matches!(
                        check_auth_backend_active(auth_backend.as_ref(), &auth.identity, now_ms)
                            .await,
                        Ok(true)
                    ) {
                        return;
                    }
                    if !is_store_member_active_async(&backend, server_mu, &auth.identity, false)
                        .await
                    {
                        return;
                    }
                }
                changed = notify_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                _ = hb.tick() => {
                    let (h, _) = hub.head_and_oldest(epoch_now_ms());
                    let payload = json!({ "head_seq": h });
                    if tx.send(sse_json_frame("heartbeat", None, &payload)).await.is_err() {
                        return;
                    }
                }
            }
        }
    };
    tokio::spawn(async move {
        let _ = stream_shutdown.run_until_cancelled(producer).await;
    });

    let mut resp = Sse::new(ReceiverStream::new(rx))
        .keep_alive(axum::response::sse::KeepAlive::new().interval(Duration::from_secs(30)))
        .into_response();
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    h.insert(
        HeaderName::from_static(PROTOCOL_VERSION_HEADER),
        HeaderValue::from(DISCOVERY_PROTOCOL_VERSION),
    );
    Ok(resp)
}
