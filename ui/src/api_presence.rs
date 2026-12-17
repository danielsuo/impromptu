//! Viewer presence registry (`POST /api/presence`, `GET /api/presence`),
//! `plugins/cron` presence signal forwarding (`cron.signal`), SSE connection
//! counter, and Store-scoped `send_dedupe` idempotency for `POST /api/reply`.

use crate::server::{parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use impromptu_host::plugin::rpc::{EventParams, METHOD_EVENT_OBSERVE};
use impromptu_store::{epoch_now_ms, human_caller, store_table, Node, Store, StoreEvent};
use impromptu_swarm::{ConversationMessage, ReplyReq};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) const PRESENCE_TTL_MS: u64 = 90_000;
const MAX_PRESENCE_CLIENTS: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PresenceLease {
    pub(crate) client_id: String,
    pub(crate) active: bool,
    pub(crate) visible: bool,
    pub(crate) tab_count: usize,
    pub(crate) last_seen_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PresenceSnapshot {
    pub(crate) active: bool,
    pub(crate) active_clients: usize,
    pub(crate) total_clients: usize,
    pub(crate) sse_connections: usize,
    pub(crate) last_seen_ms: u64,
    pub(crate) clients: Vec<PresenceLease>,
}

/// Process-local viewer presence lease registry, live SSE upstream connection counter,
/// and per-`(store_id, send_dedupe)` lock table preventing concurrent double-submit races.
#[derive(Default)]
pub(crate) struct PresenceRegistry {
    leases: Mutex<HashMap<String, PresenceLease>>,
    sse_connections: AtomicUsize,
    last_seen_ms: AtomicU64,
    dedupe_locks: Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
}

pub(crate) struct SseConnGuard {
    reg: Arc<PresenceRegistry>,
}

impl Drop for SseConnGuard {
    fn drop(&mut self) {
        self.reg.sse_connections.fetch_sub(1, Ordering::Relaxed);
    }
}

impl PresenceRegistry {
    /// Returns a per-`(store_id, key)` mutex serializing concurrent in-flight `/api/reply`
    /// requests that share a `send_dedupe` key; auto-evicts via `Weak` once no waiter holds it.
    pub(crate) fn acquire_dedupe_lock(&self, store_id: &str, key: &str) -> Arc<Mutex<()>> {
        let pk = scoped_dedupe_pk(store_id, key);
        let mut map = self.dedupe_locks.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 256 {
            map.retain(|_, w| w.strong_count() > 0);
        }
        if let Some(existing) = map.get(&pk).and_then(std::sync::Weak::upgrade) {
            return existing;
        }
        let lock = Arc::new(Mutex::new(()));
        map.insert(pk, Arc::downgrade(&lock));
        lock
    }

    pub(crate) fn track_sse(self: &Arc<Self>) -> SseConnGuard {
        self.sse_connections.fetch_add(1, Ordering::Relaxed);
        SseConnGuard {
            reg: Arc::clone(self),
        }
    }

    pub(crate) fn sse_connections(&self) -> usize {
        self.sse_connections.load(Ordering::Relaxed)
    }

    pub(crate) fn record_lease(
        &self,
        client_id: String,
        active: bool,
        visible: bool,
        tab_count: usize,
        now_ms: u64,
    ) -> PresenceSnapshot {
        let mut map = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired(&mut map, now_ms);
        if active || visible {
            self.last_seen_ms.fetch_max(now_ms, Ordering::Relaxed);
        }
        if tab_count == 0 && !active && !visible {
            map.remove(&client_id);
        } else {
            if map.len() >= MAX_PRESENCE_CLIENTS && !map.contains_key(&client_id) {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, v)| v.last_seen_ms)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                }
            }
            map.insert(
                client_id.clone(),
                PresenceLease {
                    client_id,
                    active,
                    visible,
                    tab_count: tab_count.max(1),
                    last_seen_ms: now_ms,
                },
            );
        }
        snapshot_from_map(
            &map,
            self.sse_connections(),
            self.last_seen_ms.load(Ordering::Relaxed),
        )
    }

    pub(crate) fn snapshot(&self, now_ms: u64) -> PresenceSnapshot {
        let mut map = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired(&mut map, now_ms);
        snapshot_from_map(
            &map,
            self.sse_connections(),
            self.last_seen_ms.load(Ordering::Relaxed),
        )
    }
}

fn prune_expired(map: &mut HashMap<String, PresenceLease>, now_ms: u64) {
    map.retain(|_, lease| now_ms.saturating_sub(lease.last_seen_ms) <= PRESENCE_TTL_MS);
}

fn snapshot_from_map(
    map: &HashMap<String, PresenceLease>,
    sse_connections: usize,
    recorded_last_seen_ms: u64,
) -> PresenceSnapshot {
    let mut clients: Vec<PresenceLease> = map.values().cloned().collect();
    clients.sort_by(|a, b| {
        b.last_seen_ms
            .cmp(&a.last_seen_ms)
            .then_with(|| a.client_id.cmp(&b.client_id))
    });
    let active_clients: usize = clients
        .iter()
        .filter(|c| c.active || c.visible)
        .map(|c| c.tab_count.max(1))
        .sum();
    let last_seen_ms = clients
        .iter()
        .map(|c| c.last_seen_ms)
        .max()
        .unwrap_or(recorded_last_seen_ms);
    PresenceSnapshot {
        active: active_clients > 0,
        active_clients,
        total_clients: clients.len(),
        sse_connections,
        last_seen_ms,
        clients,
    }
}

#[derive(Debug, Deserialize)]
struct PresencePostReq {
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    active: Option<bool>,
    #[serde(default)]
    visible: Option<bool>,
    #[serde(default)]
    tab_count: Option<usize>,
    #[serde(default)]
    reason: Option<String>,
}

fn validate_client_id(raw: Option<&str>) -> Result<String, ApiErr> {
    let cid = raw.unwrap_or("browser-default").trim();
    if cid.is_empty()
        || cid.len() > 128
        || !cid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err(ApiErr::bad("invalid presence client_id"));
    }
    Ok(cid.to_string())
}

pub(crate) fn build_cron_presence_signal(snap: &PresenceSnapshot, reason: Option<&str>) -> Value {
    json!({
        "kind": "presence",
        "active": snap.active,
        "active_clients": snap.active_clients,
        "total_clients": snap.total_clients,
        "sse_connections": snap.sse_connections,
        "last_seen_ms": snap.last_seen_ms,
        "ts_ms": snap.last_seen_ms,
        "reason": reason.unwrap_or("heartbeat"),
    })
}

pub(crate) async fn handle_post_presence(
    State(s): State<AppState>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let req: PresencePostReq = parse_req_json(&body, "presence")?;
    let client_id = validate_client_id(req.client_id.as_deref())?;
    let visible = req.visible.unwrap_or(req.active.unwrap_or(true));
    let active = req.active.unwrap_or(visible);
    let tab_count = req.tab_count.unwrap_or(if active || visible { 1 } else { 0 });
    let now_ms = epoch_now_ms() as u64;

    let snap = s
        .presence
        .record_lease(client_id, active, visible, tab_count, now_ms);

    let signal_payload = build_cron_presence_signal(&snap, req.reason.as_deref());
    let cron_params = serde_json::to_value(EventParams {
        kind: "cron.signal".into(),
        payload: signal_payload,
        state: None,
        state_meta: None,
        turn: 0,
    })
    .unwrap_or(Value::Null);
    let cron_forwarded = s
        .plugin_host
        .call_rpc(
            "cron",
            METHOD_EVENT_OBSERVE,
            cron_params,
            Some(Duration::from_millis(500)),
        )
        .await
        .is_ok();

    Ok(crate::server::json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "active": snap.active,
            "active_clients": snap.active_clients,
            "total_clients": snap.total_clients,
            "sse_connections": snap.sse_connections,
            "last_seen_ms": snap.last_seen_ms,
            "cron_forwarded": cron_forwarded,
        }),
    ))
}

pub(crate) async fn handle_get_presence(State(s): State<AppState>) -> Result<Response, ApiErr> {
    let now_ms = epoch_now_ms() as u64;
    let snap = s.presence.snapshot(now_ms);
    Ok(crate::server::json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "active": snap.active,
            "active_clients": snap.active_clients,
            "total_clients": snap.total_clients,
            "sse_connections": snap.sse_connections,
            "last_seen_ms": snap.last_seen_ms,
            "clients": snap.clients,
        }),
    ))
}

// ---------------------------------------------------------------------------
// Store-scoped `send_dedupe` idempotency for `POST /api/reply`
// ---------------------------------------------------------------------------

store_table! {
    pub(crate) struct SendDedupeRecord {
        table: "ui_send_dedupe",
        pk: key,
        versioned: false,
        columns: {
            key: Text,
            store_id: Text,
            payload_hash: Text,
            message_id: Text,
            event_seq: Int,
            created_ms: Int,
        },
    }
}

pub(crate) fn validate_dedupe_key(raw: &str) -> Result<String, ApiErr> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err(ApiErr::bad("invalid send_dedupe key"));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn scoped_dedupe_pk(store_id: &str, key: &str) -> String {
    format!("{store_id}:{key}")
}

/// Computes a deterministic SHA-256 fingerprint over `(store_id, thread_id, node_id, to, body)`
/// so reusing the same `send_dedupe` key for a different target/body returns `409 Conflict`.
pub(crate) fn reply_payload_hash(store_id: &str, req: &ReplyReq) -> String {
    let mut to_sorted = req.to.clone();
    to_sorted.sort();
    let canonical = json!({
        "store_id": store_id,
        "thread_id": req.thread_id,
        "node_id": req.node_id,
        "to": to_sorted,
        "body": req.body,
    });
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string().as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) struct DedupeHit {
    pub(crate) message: Node,
    pub(crate) conversation_message: Option<ConversationMessage>,
    pub(crate) event: Option<StoreEvent>,
}

pub(crate) fn lookup_send_dedupe(
    store: &Store,
    store_id: &str,
    key: &str,
    payload_hash: &str,
) -> Result<Option<Box<DedupeHit>>, ApiErr> {
    let pk = scoped_dedupe_pk(store_id, key);
    let Some(rec) = store
        .table_get::<SendDedupeRecord>(pk.as_str())
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
    else {
        return Ok(None);
    };
    if rec.payload_hash != payload_hash || rec.store_id != store_id {
        return Err(ApiErr(
            StatusCode::CONFLICT,
            format!("send_dedupe key '{key}' already used with a different reply payload"),
        ));
    }
    let Some(message) = store
        .node_get(&rec.message_id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
    else {
        return Ok(None);
    };
    let conversation_message = ConversationMessage::from_node(&message);
    let event = if rec.event_seq > 0 {
        let seq = rec.event_seq as u64;
        store
            .events_since(seq.saturating_sub(1), Some(5))
            .ok()
            .and_then(|evs| evs.into_iter().find(|e| e.seq == seq))
    } else {
        None
    };
    Ok(Some(Box::new(DedupeHit {
        message,
        conversation_message,
        event,
    })))
}

pub(crate) fn record_send_dedupe(
    store: &Store,
    store_id: &str,
    key: &str,
    payload_hash: &str,
    message_id: &str,
    event_seq: u64,
) -> Result<(), ApiErr> {
    let rec = SendDedupeRecord {
        key: scoped_dedupe_pk(store_id, key),
        store_id: store_id.to_string(),
        payload_hash: payload_hash.to_string(),
        message_id: message_id.to_string(),
        event_seq: event_seq as i64,
        created_ms: epoch_now_ms(),
    };
    store
        .table_put(&human_caller(), &rec, None, true)
        .map(|_| ())
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_ttl_and_aggregation() {
        let reg = PresenceRegistry::default();
        let s1 = reg.record_lease("tab-a".into(), true, true, 1, 1_000);
        assert!(s1.active);
        assert_eq!(s1.active_clients, 1);

        let s2 = reg.record_lease("tab-b".into(), true, true, 2, 2_000);
        assert_eq!(s2.active_clients, 3);

        // Expire tab-a & tab-b after TTL.
        let s3 = reg.snapshot(2_000 + PRESENCE_TTL_MS + 1);
        assert!(!s3.active);
        assert_eq!(s3.active_clients, 0);
        assert_eq!(s3.total_clients, 0);
    }

    #[test]
    fn payload_hash_distinguishes_store_and_thread() {
        let r1 = ReplyReq {
            body: "hello".into(),
            thread_id: Some("t1".into()),
            ..Default::default()
        };
        let r2 = ReplyReq {
            body: "hello".into(),
            thread_id: Some("t2".into()),
            ..Default::default()
        };
        assert_ne!(reply_payload_hash("default", &r1), reply_payload_hash("default", &r2));
        assert_ne!(reply_payload_hash("default", &r1), reply_payload_hash("other", &r1));
    }
}
