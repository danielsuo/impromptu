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

#[derive(Clone, Copy)]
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

struct TraceDrainCtx<'a> {
    hub: &'a TraceHub,
    backend: &'a Arc<dyn StoreBackend>,
    server_mu: bool,
    auth: &'a AuthContext,
    query: TraceSliceQuery<'a>,
}

enum TraceAclState {
    Unchanged,
    Changed,
    Closed,
}

/// Drains any pending `acl_epoch_rx` advances (or starts immediately when
/// `must_check` is `true`, e.g. after `acl_epoch_rx.changed()` already marked
/// the new epoch seen) and re-verifies identity expiry and store membership
/// until `acl_epoch_rx` settles.
async fn settle_trace_acl_epoch(
    ctx: &TraceDrainCtx<'_>,
    acl_epoch_rx: &mut watch::Receiver<u64>,
    mut must_check: bool,
) -> TraceAclState {
    let mut changed = false;
    loop {
        if !must_check {
            match acl_epoch_rx.has_changed() {
                Ok(false) => {
                    return if changed {
                        TraceAclState::Changed
                    } else {
                        TraceAclState::Unchanged
                    };
                }
                Err(_) => return TraceAclState::Closed,
                Ok(true) => {
                    let _ = *acl_epoch_rx.borrow_and_update();
                }
            }
        }
        must_check = false;
        changed = true;
        if let Some(authz) = ctx.auth.identity.read_authorizer.as_ref() {
            authz.invalidate_all();
        }
        if ctx.auth.identity.is_expired_at(epoch_now_ms())
            || !is_store_member_active_async(
                ctx.backend,
                ctx.server_mu,
                &ctx.auth.identity,
                false,
            )
            .await
        {
            return TraceAclState::Closed;
        }
    }
}

enum TraceFencedSend {
    Sent,
    AclChanged { already_seen: bool },
    Closed,
}

/// Enqueues one pre-filtered `trace` frame only while `acl_epoch_rx` has not
/// advanced or closed, re-checking synchronously right before `permit.send`.
async fn send_fenced_trace_frame(
    acl_epoch_rx: &mut watch::Receiver<u64>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    frame: Result<Event, Infallible>,
) -> TraceFencedSend {
    match acl_epoch_rx.has_changed() {
        Ok(false) => {}
        Ok(true) => {
            return TraceFencedSend::AclChanged {
                already_seen: false,
            };
        }
        Err(_) => return TraceFencedSend::Closed,
    }
    let permit = match tx.try_reserve() {
        Ok(permit) => permit,
        Err(mpsc::error::TrySendError::Closed(())) => return TraceFencedSend::Closed,
        Err(mpsc::error::TrySendError::Full(())) => {
            tokio::select! {
                biased;
                acl_res = acl_epoch_rx.changed() => {
                    return match acl_res {
                        Ok(()) => TraceFencedSend::AclChanged { already_seen: true },
                        Err(_) => TraceFencedSend::Closed,
                    };
                }
                res = tx.reserve() => match res {
                    Ok(permit) => permit,
                    Err(_) => return TraceFencedSend::Closed,
                },
            }
        }
    };
    match acl_epoch_rx.has_changed() {
        Ok(false) => {
            permit.send(frame);
            TraceFencedSend::Sent
        }
        Ok(true) => TraceFencedSend::AclChanged {
            already_seen: false,
        },
        Err(_) => TraceFencedSend::Closed,
    }
}

async fn drain_traces_once(
    ctx: &TraceDrainCtx<'_>,
    cursor: &mut u64,
    acl_epoch_rx: &mut watch::Receiver<u64>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> bool {
    loop {
        if matches!(
            settle_trace_acl_epoch(ctx, acl_epoch_rx, false).await,
            TraceAclState::Closed
        ) {
            return false;
        }
        let slice = ctx.hub.slice_since(*cursor, ctx.query, epoch_now_ms());
        match slice {
            TraceSlice::Ahead {
                head_seq,
                oldest_seq,
            } => {
                let frame = json!({
                    "reason": "cursor_ahead",
                    "requested_since": *cursor,
                    "head_seq": head_seq,
                    "oldest_seq": oldest_seq,
                });
                let _ = tx.send(sse_json_frame("resync", None, &frame)).await;
                return false;
            }
            TraceSlice::Behind {
                head_seq,
                oldest_seq,
            } => {
                let frame = json!({
                    "reason": "gap_exceeded",
                    "requested_since": *cursor,
                    "head_seq": head_seq,
                    "oldest_seq": oldest_seq,
                });
                let _ = tx.send(sse_json_frame("resync", None, &frame)).await;
                return false;
            }
            TraceSlice::Hit {
                covered_through,
                has_more,
                entries,
                ..
            } => {
                if !entries.is_empty() {
                    let visible =
                        match filter_visible_traces(ctx.auth, ctx.backend, entries).await {
                            Ok(v) => v,
                            Err(_) => return false,
                        };
                    match settle_trace_acl_epoch(ctx, acl_epoch_rx, false).await {
                        TraceAclState::Unchanged => {}
                        TraceAclState::Changed => continue,
                        TraceAclState::Closed => return false,
                    }
                    let mut acl_changed = false;
                    for rec in visible {
                        let seq = rec.seq;
                        let payload = serde_json::to_value(&rec).unwrap_or(Value::Null);
                        let frame = sse_json_frame("trace", Some(seq), &payload);
                        match send_fenced_trace_frame(acl_epoch_rx, tx, frame).await {
                            TraceFencedSend::Sent => {
                                *cursor = (*cursor).max(seq);
                            }
                            TraceFencedSend::AclChanged { already_seen } => {
                                if matches!(
                                    settle_trace_acl_epoch(ctx, acl_epoch_rx, already_seen).await,
                                    TraceAclState::Closed
                                ) {
                                    return false;
                                }
                                acl_changed = true;
                                break;
                            }
                            TraceFencedSend::Closed => return false,
                        }
                    }
                    if acl_changed {
                        continue;
                    }
                    match settle_trace_acl_epoch(ctx, acl_epoch_rx, false).await {
                        TraceAclState::Unchanged => {}
                        TraceAclState::Changed => continue,
                        TraceAclState::Closed => return false,
                    }
                }
                *cursor = covered_through;
                if !has_more {
                    return true;
                }
            }
        }
    }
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

    state.sse_hub.ensure_tailer(
        state.store.clone(),
        state.server_auth.read_authorizer().cloned(),
        Duration::from_millis(state.config.sse_catchup_poll_ms),
        state.shutdown.clone(),
    );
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
            let drain_ctx = TraceDrainCtx {
                hub: &hub,
                backend: &backend,
                server_mu,
                auth: &auth,
                query: TraceSliceQuery {
                    agent_id: agent_id.as_deref(),
                    session_id: session_id.as_deref(),
                    kinds: kinds.as_deref(),
                    scope_node_id: scope_node_id.as_deref(),
                    limit: limit.min(TRACE_SSE_BATCH_CAP),
                },
            };
            if !drain_traces_once(&drain_ctx, &mut cursor, &mut acl_epoch_rx, &tx).await {
                return;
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
                    if acl_res.is_err()
                        || matches!(
                            settle_trace_acl_epoch(&drain_ctx, &mut acl_epoch_rx, true).await,
                            TraceAclState::Closed
                        )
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::auth::AuthScope;
    use fence_support::{
        decode_event, make_gate, peer_id, put_node, seed_member, wait_until_full, HookBackend,
        ToggleAcl,
    };
    use impromptu_store::{StoreServerAuth, StoreSessionAuth};
    use std::sync::atomic::Ordering;

    pub(crate) mod fence_support {
        use super::*;
        use crate::auth::{AuthTransport, AuthenticatedIdentity, DenyAllAuthBackend, Principal};
        use crate::config::{ServerRole, StoreHttpConfig};
        use crate::invites::InviteStore;
        use crate::relay::RelayHub;
        use crate::scoped_tokens::{
            full_store_members_table_spec, ScopedTokenConfig, ScopedTokenStore,
        };
        use crate::sse::SseHub;
        use impromptu_core::state::{
            CommitError, CommitOp, CommitResult, Handle, Node, Precondition, SqlVal,
            StoreSubscription, TableSchema, TableSpec,
        };
        use impromptu_store::{MemoryBackend, ReadAuthContext, ReadAuthorizer, Store, StoreReadFn};
        use std::collections::{BTreeMap, BTreeSet};
        use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicUsize};
        use tokio_util::sync::CancellationToken;
        use zeroize::Zeroizing;

        pub(crate) type Gate = (
            tokio::sync::oneshot::Sender<()>,
            std::sync::mpsc::Receiver<()>,
        );

        pub(crate) fn make_gate() -> (
            Gate,
            tokio::sync::oneshot::Receiver<()>,
            std::sync::mpsc::Sender<()>,
        ) {
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            ((entered_tx, release_rx), entered_rx, release_tx)
        }

        pub(crate) struct HookBackend {
            pub(crate) inner: MemoryBackend,
            pub(crate) now_override: AtomicI64,
            pub(crate) member_reads: AtomicUsize,
            pub(crate) fail_member_reads: AtomicBool,
            pub(crate) node_gate: Mutex<Option<(String, Gate)>>,
            /// Fires right after reading a `store_members` `TableGet` row (returning
            /// the pre-gate snapshot) so tests can mutate membership and bump
            /// `acl_epoch` before the first liveness check returns.
            pub(crate) post_member_get_gate: Mutex<Option<Gate>>,
            pub(crate) on_now_ms: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
        }

        impl HookBackend {
            pub(crate) fn new(now_ms: i64) -> Self {
                Self {
                    inner: MemoryBackend::new(),
                    now_override: AtomicI64::new(now_ms),
                    member_reads: AtomicUsize::new(0),
                    fail_member_reads: AtomicBool::new(false),
                    node_gate: Mutex::new(None),
                    post_member_get_gate: Mutex::new(None),
                    on_now_ms: Mutex::new(None),
                }
            }
        }

        impl StoreBackend for HookBackend {
            fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(s)
            }
            fn commit(
                &self,
                p: &[Precondition],
                o: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.inner.commit(p, o)
            }
            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                if let StoreRead::Node { ref id } = req {
                    let gate = {
                        let mut slot = self.node_gate.lock().unwrap();
                        if slot.as_ref().is_some_and(|(t, _)| t == id) {
                            slot.take().map(|(_, g)| g)
                        } else {
                            None
                        }
                    };
                    if let Some((entered, release)) = gate {
                        let _ = entered.send(());
                        let _ = release.recv();
                    }
                }
                self.inner.read(req)
            }
            fn try_read_table_spec(
                &self,
                s: &TableSpec,
                r: StoreRead,
            ) -> Result<Option<StoreReadResult>, String> {
                let is_member_get =
                    s.name == "store_members" && matches!(r, StoreRead::TableGet { .. });
                if s.name == "store_members" {
                    self.member_reads.fetch_add(1, Ordering::AcqRel);
                    if self.fail_member_reads.load(Ordering::Acquire) {
                        return Err("injected member read failure".into());
                    }
                }
                let res = self.inner.try_read_table_spec(s, r);
                if is_member_get {
                    if let Some((entered, release)) =
                        self.post_member_get_gate.lock().unwrap().take()
                    {
                        let _ = entered.send(());
                        let _ = release.recv();
                    }
                }
                res
            }
            fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(h)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
            fn now_ms(&self) -> i64 {
                if let Some(cb) = self.on_now_ms.lock().unwrap().as_ref() {
                    cb();
                }
                self.now_override.load(Ordering::Acquire)
            }
        }

        pub(crate) struct ToggleAcl {
            pub(crate) hidden: Mutex<BTreeSet<String>>,
            pub(crate) gate: Mutex<Option<(String, Gate)>>,
        }

        impl ToggleAcl {
            pub(crate) fn new() -> Self {
                Self {
                    hidden: Mutex::new(BTreeSet::new()),
                    gate: Mutex::new(None),
                }
            }
            pub(crate) fn set_hidden(&self, ids: &[&str]) {
                *self.hidden.lock().unwrap() = ids.iter().map(|s| (*s).to_string()).collect();
            }
        }

        impl ReadAuthorizer for ToggleAcl {
            fn name(&self) -> &str {
                "toggle-acl"
            }
            fn can_read_node(
                &self,
                _ctx: &ReadAuthContext,
                node: &Node,
                _read: Option<&StoreReadFn<'_>>,
            ) -> Result<bool, String> {
                let before = !self.hidden.lock().unwrap().contains(&node.id);
                let gate = {
                    let mut slot = self.gate.lock().unwrap();
                    if slot.as_ref().is_some_and(|(t, _)| t == &node.id) {
                        slot.take().map(|(_, g)| g)
                    } else {
                        None
                    }
                };
                if let Some((entered, release)) = gate {
                    let _ = entered.send(());
                    let _ = release.recv();
                }
                Ok(before)
            }
            fn on_event(&self, _ev: &StoreEvent) -> bool {
                false
            }
        }

        pub(crate) fn seed_member(
            backend: &dyn StoreBackend,
            principal: &str,
            role: &str,
            status: &str,
        ) {
            backend
                .ensure_table_spec(&full_store_members_table_spec())
                .unwrap();
            let values = BTreeMap::from([
                ("principal".into(), SqlVal::Text(principal.into())),
                ("external_iss".into(), SqlVal::Null),
                ("external_sub".into(), SqlVal::Null),
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text(status.into())),
                ("invited_by".into(), SqlVal::Null),
                ("joined_at_ms".into(), SqlVal::Int(1)),
                ("updated_at_ms".into(), SqlVal::Int(1)),
            ]);
            backend
                .commit(
                    &[],
                    &[CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text(principal.into()),
                        values,
                        actor: "store".into(),
                        silent: true,
                    }],
                )
                .unwrap();
        }

        pub(crate) fn put_node(backend: &dyn StoreBackend, id: &str, tags: &[&str]) -> u64 {
            backend
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: tags.iter().map(|t| (*t).to_string()).collect(),
                        owner: "human:alice".into(),
                        body: json!({ "id": id }),
                    }],
                )
                .unwrap()
                .events
                .last()
                .unwrap()
                .seq
        }

        pub(crate) fn peer_id(principal: &str, scope: AuthScope) -> AuthenticatedIdentity {
            AuthenticatedIdentity::new(
                Principal::parse(principal).unwrap(),
                scope,
                AuthTransport::Bearer,
            )
        }

        pub(crate) fn make_state(
            backend: Arc<dyn StoreBackend>,
            authz: Arc<dyn ReadAuthorizer>,
        ) -> AppState {
            let store = Store::from_backend(backend);
            let uid = store.sync_meta().unwrap().store_uid;
            let config = StoreHttpConfig::default();
            AppState {
                store,
                server_auth: StoreServerAuth::default()
                    .with_multi_user(true)
                    .with_read_authorizer(authz),
                auth_backend: Arc::new(DenyAllAuthBackend::new("inst_fence")),
                device_auth: None,
                scoped_tokens: ScopedTokenStore::in_memory(
                    "inst_fence",
                    &uid,
                    ScopedTokenConfig::default(),
                )
                .unwrap(),
                invites: InviteStore::in_memory(&uid).unwrap(),
                tailscale_bin: None,
                bound_port: Arc::new(AtomicU16::new(0)),
                op_renew_handler: None,
                exchange_secret: [0x11; 32],
                scope_token_secret: Arc::new(Zeroizing::new([0x22; 32])),
                role: ServerRole::store(),
                display_name: None,
                server_version: "test".into(),
                min_protocol_version: 1,
                extra_capabilities: Arc::new(Vec::new()),
                boot_id: "boot_fence".into(),
                rev_epoch: "rev_fence".into(),
                rev_state_dir: None,
                sse_hub: Arc::new(SseHub::new(32, 32)),
                trace_hub: Arc::new(TraceHub::new(&config.traces)),
                relay_hub: Arc::new(RelayHub::new()),
                push: None,
                oidc: None,
                shutdown: CancellationToken::new(),
                config: Arc::new(config),
            }
        }

        pub(crate) async fn decode_event(ev: Event) -> (String, Option<u64>, Value) {
            let resp = Sse::new(tokio_stream::once(Ok::<_, Infallible>(ev))).into_response();
            let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let text = String::from_utf8(bytes.to_vec()).unwrap();
            let (mut name, mut id, mut data) = (String::new(), None, String::new());
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("event:") {
                    name = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("id:") {
                    id = Some(v.trim().parse().unwrap());
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push_str(v.trim());
                }
            }
            (name, id, serde_json::from_str(&data).unwrap())
        }

        pub(crate) async fn wait_until_full(
            rx: &mpsc::Receiver<Result<Event, Infallible>>,
            cap: usize,
        ) {
            tokio::time::timeout(Duration::from_secs(5), async {
                while rx.len() < cap {
                    tokio::task::yield_now().await;
                }
                tokio::task::yield_now().await;
            })
            .await
            .expect("channel should fill");
        }
    }

    fn setup_trace_fixture(
        scope_ids: &[&str],
    ) -> (
        Arc<HookBackend>,
        Arc<ToggleAcl>,
        Arc<TraceHub>,
        AuthContext,
    ) {
        let be = Arc::new(HookBackend::new(epoch_now_ms()));
        seed_member(&be.inner, "human:alice", "admin", "active");
        let acl = Arc::new(ToggleAcl::new());
        let hub = Arc::new(TraceHub::new(&TraceConfig::default()));
        let mut seeds = Vec::with_capacity(scope_ids.len());
        for (i, sid) in scope_ids.iter().enumerate() {
            put_node(&be.inner, sid, &["doc"]);
            seeds.push(TraceRecordSeed {
                agent_id: "agent:bot".into(),
                session_id: None,
                turn: 1,
                step: i as u32,
                kind: "step".into(),
                payload: json!({ "n": sid }),
                scope_node_id: Some((*sid).to_string()),
                owner_only: false,
                owner_principal: "human:alice".into(),
                ttl_ms: None,
                approx_bytes: 64,
            });
        }
        if !seeds.is_empty() {
            hub.append(seeds, epoch_now_ms()).unwrap();
        }
        let server_auth = StoreServerAuth::default()
            .with_multi_user(true)
            .with_read_authorizer(acl.clone());
        let session = StoreSessionAuth::for_principal(server_auth, "human:alice").unwrap();
        let auth = AuthContext {
            identity: peer_id("human:alice", AuthScope::Peer),
            session,
            scoped_store: None,
        };
        (be, acl, hub, auth)
    }

    fn all_query(limit: usize) -> TraceSliceQuery<'static> {
        TraceSliceQuery {
            agent_id: None,
            session_id: None,
            kinds: None,
            scope_node_id: None,
            limit,
        }
    }

    fn spawn_drain(
        hub: Arc<TraceHub>,
        backend: Arc<dyn StoreBackend>,
        auth: AuthContext,
        mut acl_rx: watch::Receiver<u64>,
        tx: mpsc::Sender<Result<Event, Infallible>>,
        limit: usize,
    ) -> tokio::task::JoinHandle<(bool, u64)> {
        tokio::spawn(async move {
            let mut cursor = 0u64;
            let ctx = TraceDrainCtx {
                hub: &hub,
                backend: &backend,
                server_mu: true,
                auth: &auth,
                query: all_query(limit),
            };
            let ok = drain_traces_once(&ctx, &mut cursor, &mut acl_rx, &tx).await;
            (ok, cursor)
        })
    }

    #[tokio::test]
    async fn ec3_traces_refilters_mid_batch_and_during_filter_without_duplicates() {
        // (a) Bump while rec2 is backpressured on capacity-1 channel (admin -> member):
        // rec1 delivered once, rec2 hidden and never enqueued, rec3 delivered, cursor == 3.
        let (be, acl, hub, auth) = setup_trace_fixture(&["n:1", "n:2", "n:3"]);
        let (acl_tx, acl_rx) = watch::channel(1u64);
        let (tx, mut rx) = mpsc::channel(1);
        let handle = spawn_drain(hub, be.clone(), auth, acl_rx, tx, 16);
        wait_until_full(&rx, 1).await;
        seed_member(&be.inner, "human:alice", "member", "active");
        acl.set_hidden(&["n:2"]);
        acl_tx.send(2).unwrap();
        let (n1, id1, _) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((n1.as_str(), id1), ("trace", Some(1)));
        let (n2, id2, _) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((n2.as_str(), id2), ("trace", Some(3)));
        let (ok, cursor) = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .unwrap()
            .unwrap();
        assert!(ok && rx.recv().await.is_none());
        assert_eq!(cursor, 3);

        // (b) Bump during filter_visible_traces (after n:2 was already checked visible):
        // re-slices from 0, hides rec2, delivers rec1 and rec3 only.
        let (be, acl, hub, auth) = setup_trace_fixture(&["n:1", "n:2", "n:3"]);
        let (gate, entered, release) = make_gate();
        *acl.gate.lock().unwrap() = Some(("n:3".into(), gate));
        let (acl_tx, acl_rx) = watch::channel(1u64);
        let (tx, mut rx) = mpsc::channel(8);
        let handle = spawn_drain(hub, be.clone(), auth, acl_rx, tx, 16);
        entered.await.unwrap();
        acl.set_hidden(&["n:2"]);
        acl_tx.send(2).unwrap();
        release.send(()).unwrap();
        let (ok, cursor) = handle.await.unwrap();
        assert!(ok);
        assert_eq!(cursor, 3);
        let mut ids = Vec::new();
        while let Some(ev) = rx.recv().await {
            let (name, id, _) = decode_event(ev.unwrap()).await;
            assert_eq!(name, "trace");
            ids.push(id.unwrap());
        }
        assert_eq!(ids, vec![1, 3]);
    }

    #[tokio::test]
    async fn ec3_traces_empty_batch_bump_does_not_skip_or_keep_revoked() {
        // (a) Active member: filter returns Ok(vec![]), acl_epoch bumps revealing n:1 -> re-sliced.
        let (be, acl, hub, auth) = setup_trace_fixture(&["n:1"]);
        acl.set_hidden(&["n:1"]);
        let (gate, entered, release) = make_gate();
        *acl.gate.lock().unwrap() = Some(("n:1".into(), gate));
        let (acl_tx, acl_rx) = watch::channel(1u64);
        let (tx, mut rx) = mpsc::channel(4);
        let handle = spawn_drain(hub, be.clone(), auth, acl_rx, tx, 16);
        entered.await.unwrap();
        acl.set_hidden(&[]);
        acl_tx.send(2).unwrap();
        release.send(()).unwrap();
        let (ok, cursor) = handle.await.unwrap();
        assert!(ok);
        assert_eq!(cursor, 1);
        let (name, id, _) = decode_event(rx.recv().await.expect("newly visible rec1").unwrap()).await;
        assert_eq!((name.as_str(), id), ("trace", Some(1)));
        assert!(rx.recv().await.is_none());

        // (b) Revoked member: filter returns Ok(vec![]), acl_epoch bumps -> closes, cursor stays 0.
        let (be, acl, hub, auth) = setup_trace_fixture(&["n:1"]);
        acl.set_hidden(&["n:1"]);
        let (gate, entered, release) = make_gate();
        *acl.gate.lock().unwrap() = Some(("n:1".into(), gate));
        let (acl_tx, acl_rx) = watch::channel(1u64);
        let (tx, mut rx) = mpsc::channel(4);
        let handle = spawn_drain(hub, be.clone(), auth, acl_rx, tx, 16);
        entered.await.unwrap();
        seed_member(&be.inner, "human:alice", "member", "revoked");
        acl_tx.send(2).unwrap();
        release.send(()).unwrap();
        let (ok, cursor) = handle.await.unwrap();
        assert!(!ok);
        assert_eq!(cursor, 0);
        assert!(rx.recv().await.is_none());

        // (c) Pre-slice pending acl_epoch bump with empty ring closes revoked member immediately.
        let (be, _acl, hub, auth) = setup_trace_fixture(&[]);
        seed_member(&be.inner, "human:alice", "member", "revoked");
        let (acl_tx, acl_rx) = watch::channel(1u64);
        acl_tx.send(2).unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        let (ok, cursor) = spawn_drain(hub, be, auth, acl_rx, tx, 16).await.unwrap();
        assert!(!ok);
        assert_eq!(cursor, 0);
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn ec3_traces_closes_on_full_tx_and_second_bump_during_liveness() {
        for case in ["dropped_tx", "expired", "revoked", "downgraded", "backend_err"] {
            let (be, _acl, hub, mut auth) = setup_trace_fixture(&["n:1", "n:2"]);
            if case == "expired" {
                auth.identity.expires_at_ms = Some(0);
            }
            let (acl_tx, acl_rx) = watch::channel(1u64);
            let (tx, mut rx) = mpsc::channel(1);
            let handle = spawn_drain(hub, be.clone(), auth, acl_rx, tx, 16);
            wait_until_full(&rx, 1).await;
            match case {
                "dropped_tx" => drop(acl_tx),
                "expired" => {
                    acl_tx.send(2).unwrap();
                }
                "revoked" => {
                    seed_member(&be.inner, "human:alice", "member", "revoked");
                    acl_tx.send(2).unwrap();
                }
                "downgraded" => {
                    seed_member(&be.inner, "human:alice", "guest", "active");
                    acl_tx.send(2).unwrap();
                }
                "backend_err" => {
                    be.fail_member_reads.store(true, Ordering::Release);
                    acl_tx.send(2).unwrap();
                }
                _ => unreachable!(),
            }
            let (ok, cursor) = tokio::time::timeout(Duration::from_secs(5), handle)
                .await
                .unwrap_or_else(|_| panic!("{case}: hung waiting on full tx"))
                .unwrap();
            assert!(!ok, "{case}: expected close");
            assert_eq!(cursor, 1, "{case}: cursor must stay at rec1");
            assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(1));
            assert!(rx.recv().await.is_none(), "{case}: rec2 must not be enqueued");
        }

        // Second acl_epoch bump while is_store_member_active_async is in flight
        // (after the first TableGet already read "active") re-checks and closes
        // immediately while tx is still full.
        let (be, _acl, hub, auth) = setup_trace_fixture(&["n:1", "n:2"]);
        let (acl_tx, acl_rx) = watch::channel(1u64);
        let (tx, mut rx) = mpsc::channel(1);
        let handle = spawn_drain(hub, be.clone(), auth, acl_rx, tx, 16);
        wait_until_full(&rx, 1).await;
        let (gate, entered, release) = make_gate();
        *be.post_member_get_gate.lock().unwrap() = Some(gate);
        acl_tx.send(2).unwrap();
        tokio::time::timeout(Duration::from_secs(5), entered)
            .await
            .expect("first acl bump must trigger liveness check while tx is full")
            .unwrap();
        seed_member(&be.inner, "human:alice", "member", "revoked");
        acl_tx.send(3).unwrap();
        release.send(()).unwrap();
        let (ok, cursor) = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("second acl bump must re-check and close without draining rec1")
            .unwrap();
        assert!(!ok);
        assert_eq!(cursor, 1);
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(1));
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn ec4_traces_fast_path_trailing_invisible_and_closed_tx() {
        let (be, acl, hub, auth) = setup_trace_fixture(&["n:1", "n:2", "n:3"]);
        acl.set_hidden(&["n:3"]);
        be.member_reads.store(0, Ordering::Release);
        let (acl_tx, acl_rx) = watch::channel(1u64);
        let (tx, mut rx) = mpsc::channel(4);
        let (ok, cursor) = spawn_drain(hub.clone(), be.clone(), auth.clone(), acl_rx, tx, 16)
            .await
            .unwrap();
        assert!(ok);
        assert_eq!(cursor, 3);
        assert_eq!(be.member_reads.load(Ordering::Acquire), 0);
        assert_eq!(acl_tx.receiver_count(), 0);
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(1));
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(2));
        assert!(rx.recv().await.is_none());

        // Closed receiver exits cleanly with cursor unchanged.
        let acl_rx2 = acl_tx.subscribe();
        let (tx, rx) = mpsc::channel(4);
        drop(rx);
        let (ok, cursor) = spawn_drain(hub, be, auth, acl_rx2, tx, 16).await.unwrap();
        assert!(!ok);
        assert_eq!(cursor, 0);

        // Multi-page drain (limit = 2) with unchanged epoch delivers all frames in order.
        let (be, _acl, hub, auth) = setup_trace_fixture(&["n:1", "n:2", "n:3"]);
        be.member_reads.store(0, Ordering::Release);
        let (acl_tx, acl_rx) = watch::channel(1u64);
        let (tx, mut rx) = mpsc::channel(4);
        let (ok, cursor) = spawn_drain(hub, be.clone(), auth, acl_rx, tx, 2).await.unwrap();
        assert!(ok && cursor == 3);
        assert_eq!(be.member_reads.load(Ordering::Acquire), 0);
        drop(acl_tx);
        let mut ids = Vec::new();
        while let Some(ev) = rx.recv().await {
            ids.push(decode_event(ev.unwrap()).await.1.unwrap());
        }
        assert_eq!(ids, vec![1, 2, 3]);
    }

    #[tokio::test]
    async fn ec4_traces_invalidates_identity_authorizer_on_mid_batch_second_bump_and_idle() {
        use crate::auth::{DigestTokenAuthBackend, Principal, TokenGrant};
        use crate::server::tests::RecordingAcl;
        use crate::server::StoreHttpServer;
        use std::net::SocketAddr;
        use tokio::net::TcpListener;

        let make_cached_fixture = |scope_ids: &[&str]| {
            let (be, _srv, hub, mut auth) = setup_trace_fixture(scope_ids);
            let id_acl = Arc::new(RecordingAcl::new("id"));
            auth.identity.read_authorizer = Some(id_acl.clone());
            let sa = StoreServerAuth::default()
                .with_multi_user(true)
                .with_read_authorizer(id_acl.clone());
            auth.session = StoreSessionAuth::for_principal(sa, "human:alice").unwrap();
            (be, id_acl, hub, auth)
        };

        // (a) Unchanged acl_epoch: 0 invalidate_all calls.
        let (be, id_acl, hub, auth) = make_cached_fixture(&["n:1", "n:2"]);
        let (_acl_tx, acl_rx) = watch::channel(1u64);
        let (tx, mut rx) = mpsc::channel(4);
        let (ok, cursor) = spawn_drain(hub, be, auth, acl_rx, tx, 16).await.unwrap();
        assert!(ok && cursor == 2);
        assert!(id_acl.invalidations().is_empty());
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(1));
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(2));

        // (b) Mid-batch bump + second bump during is_store_member_active_async: re-prime stale
        // cache while the first liveness check is gated; second bump must invalidate again before
        // re-filtering so n:2 and n:3 are both hidden and n:4 is delivered.
        let (be, id_acl, hub, auth) = make_cached_fixture(&["n:1", "n:2", "n:3", "n:4"]);
        let (acl_tx, acl_rx) = watch::channel(1u64);
        let (tx, mut rx) = mpsc::channel(1);
        let handle = spawn_drain(hub, be.clone(), auth, acl_rx, tx, 16);
        wait_until_full(&rx, 1).await;
        assert!(id_acl.check_cached("n:2"));
        assert!(id_acl.check_cached("n:3"));
        let (gate, entered, release) = make_gate();
        *be.post_member_get_gate.lock().unwrap() = Some(gate);
        id_acl.set_hidden(&["n:2"]);
        acl_tx.send(2).unwrap();
        tokio::time::timeout(Duration::from_secs(5), entered)
            .await
            .expect("first bump triggers liveness check")
            .unwrap();
        assert_eq!(id_acl.invalidations().len(), 1);
        // Simulate a concurrent reader warming n:3 = true before the second ACL change.
        assert!(id_acl.check_cached("n:3"));
        id_acl.set_hidden(&["n:2", "n:3"]);
        acl_tx.send(3).unwrap();
        release.send(()).unwrap();
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(1));
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(4));
        let (ok, cursor) = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .unwrap()
            .unwrap();
        assert!(ok && cursor == 4 && rx.recv().await.is_none());
        assert_eq!(id_acl.invalidations().len(), 2);

        // (c) Idle acl_epoch_rx.changed() wakeup in handle_traces_stream invalidates the caching
        // per-identity authorizer before the next trace arrives (even though changed() consumed
        // the tick before the next drain).
        let be = Arc::new(HookBackend::new(epoch_now_ms()));
        seed_member(&be.inner, "human:alice", "owner", "active");
        put_node(&be.inner, "n:sec", &["doc"]);
        put_node(&be.inner, "n:pub", &["doc"]);
        let id_acl = Arc::new(RecordingAcl::new("id-idle"));
        id_acl.prime_cached("n:sec", true);
        let auth_be = Arc::new(DigestTokenAuthBackend::new("inst_idle_trace"));
        let mut grant =
            TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner);
        grant.read_authorizer = Some(id_acl.clone());
        auth_be.insert("tok", grant).unwrap();
        auth_be
            .insert(
                "writer",
                TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
            )
            .unwrap();
        let server = StoreHttpServer::builder(Arc::clone(&be) as Arc<dyn StoreBackend>)
            .server_auth(StoreServerAuth::default().with_multi_user(true))
            .auth_backend(auth_be)
            .sse_heartbeat_interval(Duration::from_secs(30))
            .sse_revocation_poll_interval(Duration::from_secs(60))
            .sse_catchup_poll_interval(Duration::from_secs(60))
            .build()
            .unwrap();
        let shutdown = server.shutdown_token();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = server.router();
        let sd = shutdown.clone();
        let srv_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(sd.cancelled_owned())
                .await;
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut resp = http
            .get(format!("http://{addr}/api/v1/traces/stream"))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap();
        let mut buf = String::new();
        async fn read_until(resp: &mut reqwest::Response, buf: &mut String, needle: &str) {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !buf.contains(needle) {
                    let chunk = resp.chunk().await.unwrap().expect("stream open");
                    buf.push_str(std::str::from_utf8(&chunk).unwrap());
                }
            })
            .await
            .expect("expected sse frame");
        }
        read_until(&mut resp, &mut buf, "event: hello").await;
        // Wait for initial rev_poll tick + heartbeat tick to settle so the stream is idle.
        read_until(&mut resp, &mut buf, "event: heartbeat").await;
        assert!(id_acl.invalidations().is_empty());
        let (gate, entered, release) = make_gate();
        *be.post_member_get_gate.lock().unwrap() = Some(gate);
        id_acl.set_hidden(&["n:sec"]);
        server.invalidate_acl();
        tokio::time::timeout(Duration::from_secs(5), entered)
            .await
            .expect("idle acl_epoch_rx.changed() must run liveness check")
            .unwrap();
        release.send(()).unwrap();
        assert_eq!(id_acl.invalidations().len(), 1);
        let post = http
            .post(format!("http://{addr}/api/v1/traces"))
            .bearer_auth("writer")
            .json(&json!({
                "entries": [
                    { "kind": "step", "scope_node_id": "n:sec", "payload": { "n": "n:sec" } },
                    { "kind": "step", "scope_node_id": "n:pub", "payload": { "n": "n:pub" } }
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(post.status(), reqwest::StatusCode::CREATED);
        read_until(&mut resp, &mut buf, "\"n:pub\"").await;
        assert!(!buf.contains("\"n:sec\""), "stale cached trace must be filtered: {buf}");
        drop(resp);
        shutdown.cancel();
        let _ = srv_task.await;
    }
}
