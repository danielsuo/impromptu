//! SSE event streaming (`/api/events`, `/api/agents/{id}/trajectory`) and trace tailer.

use crate::multistore::{
    mounted_stores_json, resolve_stores_filter, tag_value_store_id, MountedStore,
};
use crate::server::{blocking, hdr, parse_u64, req_str, ActiveStore, ApiErr, AppState};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::{self, HeaderName};
use axum::http::HeaderMap;
use axum::response::{sse::*, IntoResponse, Response};
use impromptu_store::{
    opt_trimmed, pubsub::event_matches_handles, validate_identifier, Handle, Store,
};
use crate::trace_rpc::TraceEntry;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch, Notify};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;

use std::sync::atomic::{AtomicBool, Ordering};

fn spawn_sse<Fut: Future<Output = Result<(), ()>> + Send + 'static>(
    f: impl FnOnce(mpsc::Sender<Result<Event, Infallible>>) -> Fut + Send + 'static,
) -> Response {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        let _ = f(tx).await;
    });
    let ka = KeepAlive::new()
        .interval(Duration::from_secs(15))
        .text("keepalive");
    let sse = Sse::new(ReceiverStream::new(rx)).keep_alive(ka);
    let mut res = sse.into_response();
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-transform"),
    );
    res.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        header::HeaderValue::from_static("no"),
    );
    res
}

fn parse_sse_since(qs: Option<&str>, hdrs: &HeaderMap) -> Result<Option<u64>, ApiErr> {
    let pair = qs
        .map(|s| ("since query", s))
        .or_else(|| hdr(hdrs, "last-event-id").map(|s| ("Last-Event-ID", s.trim())));
    pair.map(|(l, s)| parse_u64(l, s)).transpose()
}

async fn sse_send(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    id: Option<&str>,
    name: &str,
    data: &impl serde::Serialize,
) -> Result<(), ()> {
    let mut ev = Event::default().event(name);
    if let Some(s) = id {
        ev = ev.id(s);
    }
    match ev.json_data(data) {
        Ok(f) => tx.send(Ok(f)).await.map_err(|_| ()),
        Err(_) => Ok(()),
    }
}

pub(crate) fn spawn_trace_tailer(
    mut active_rx: watch::Receiver<ActiveStore>,
    plugin_host: std::sync::Arc<impromptu_services::plugin_host::PluginHost>,
    trace_tx: broadcast::Sender<TraceEntry>,
    trace_wake: Arc<Notify>,
    trace_ready: watch::Sender<u64>,
    poll_iv: Duration,
    stop: CancellationToken,
) {
    tokio::spawn(async move {
        let mut active = active_rx.borrow_and_update().clone();
        let mut cursor: Option<crate::TraceCursor> = None;
        loop {
            if trace_tx.receiver_count() == 0 {
                cursor = None;
                let _ = trace_ready.send(0);
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = trace_wake.notified() => continue,
                    res = active_rx.changed() => {
                        if res.is_err() { break; }
                        active = active_rx.borrow_and_update().clone();
                        continue;
                    }
                }
            }
            if cursor.is_none() {
                cursor = Some(crate::init_trace_cursor(&plugin_host, &active.store_path).await);
                let _ = trace_ready.send(active.generation);
            }
            tokio::select! {
                _ = stop.cancelled() => break,
                res = active_rx.changed() => {
                    if res.is_err() { break; }
                    let next = active_rx.borrow_and_update().clone();
                    if next.generation != active.generation {
                        active = next;
                        cursor = None;
                    }
                }
                _ = tokio::time::sleep(poll_iv) => {
                    if trace_tx.receiver_count() == 0 {
                        continue;
                    }
                    if let Some(mut cur) = cursor.take() {
                        let entries =
                            crate::poll_trace_cursor(&plugin_host, &active.store_path, &mut cur)
                                .await;
                        cursor = Some(cur);
                        for entry in entries {
                            let _ = trace_tx.send(entry);
                        }
                    }
                }
            }
        }
    });
}

fn parse_sse_handles(q: &HashMap<String, String>) -> Result<Option<Vec<Handle>>, ApiErr> {
    match q.get("handles").map(String::as_str) {
        Some(r) if !r.split(',').any(|p| p.trim() == "*") => Ok(Some(
            r.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|p| Handle::parse(p).map_err(ApiErr::bad))
                .collect::<Result<Vec<_>, _>>()?,
        )),
        _ => Ok(None),
    }
}

#[derive(Debug, Clone, Default)]
struct RequestedStoreCursor {
    since: Option<u64>,
    store_uid: Option<String>,
    schema_version: Option<u64>,
}

/// Parses a per-store cursor vector `<store_id>.<store_uid>.<seq>[@<schema_version>],...`.
fn parse_cursor_vector(raw: &str) -> Result<HashMap<String, RequestedStoreCursor>, ApiErr> {
    let mut out = HashMap::new();
    for entry in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let mut parts = entry.rsplitn(3, '.');
        let Some(seq_part) = parts.next() else {
            return Err(ApiErr::bad(format!("invalid cursor '{entry}'")));
        };
        let Some(uid_part) = parts.next().filter(|s| !s.is_empty()) else {
            return Err(ApiErr::bad(format!("invalid cursor '{entry}'")));
        };
        let Some(sid_part) = parts.next().filter(|s| !s.is_empty()) else {
            return Err(ApiErr::bad(format!("invalid cursor '{entry}'")));
        };
        let (seq_raw, schema_version) = match seq_part.split_once('@') {
            Some((s, v)) => (s, Some(parse_u64("cursor schema_version", v)?)),
            None => (seq_part, None),
        };
        let since = parse_u64("cursor seq", seq_raw)?;
        out.insert(
            sid_part.to_string(),
            RequestedStoreCursor {
                since: Some(since),
                store_uid: Some(uid_part.to_string()),
                schema_version,
            },
        );
    }
    Ok(out)
}

fn parse_sse_cursors_and_since(
    q: &HashMap<String, String>,
    hdrs: &HeaderMap,
    single_store: bool,
) -> Result<(Option<u64>, HashMap<String, RequestedStoreCursor>), ApiErr> {
    let last_id = hdr(hdrs, "last-event-id").map(str::trim).filter(|s| !s.is_empty());
    let (last_since, last_vec) = match last_id {
        Some(raw) if raw.contains('.') => (None, Some(parse_cursor_vector(raw)?)),
        Some(raw) => (Some(parse_u64("Last-Event-ID", raw)?), None),
        None => (None, None),
    };
    if let Some(raw_vec) = opt_trimmed(q.get("cursors").map(String::as_str)) {
        let mut cursors = parse_cursor_vector(&raw_vec)?;
        if let Some(lv) = last_vec {
            for (sid, lc) in lv {
                match cursors.get_mut(&sid) {
                    Some(cur) if cur.store_uid == lc.store_uid || cur.store_uid.is_none() => {
                        cur.since = match (cur.since, lc.since) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            (a, b) => a.or(b),
                        };
                        if cur.store_uid.is_none() {
                            cur.store_uid = lc.store_uid;
                        }
                        if lc.schema_version.is_some() {
                            cur.schema_version = lc.schema_version;
                        }
                    }
                    _ => {
                        cursors.insert(sid, lc);
                    }
                }
            }
        } else if let Some(lid) = last_since {
            if cursors.len() == 1 && single_store {
                if let Some(cur) = cursors.values_mut().next() {
                    cur.since = Some(cur.since.map_or(lid, |s| s.max(lid)));
                }
            }
        }
        return Ok((None, cursors));
    }
    let since_param = match (
        q.get("since").map(String::as_str),
        q.get("since_seq").map(String::as_str),
    ) {
        (Some(a), Some(b)) => {
            let (sa, sb) = (parse_u64("since query", a)?, parse_u64("since_seq query", b)?);
            if sa != sb {
                return Err(ApiErr::bad("conflicting since and since_seq query parameters"));
            }
            Some(sa)
        }
        (Some(a), None) => Some(parse_u64("since query", a)?),
        (None, Some(b)) => Some(parse_u64("since_seq query", b)?),
        (None, None) => None,
    };
    if let Some(s) = since_param {
        if let Some(lv) = last_vec {
            return Ok((Some(s), lv));
        }
        return Ok((Some(last_since.map_or(s, |lid| s.max(lid))), HashMap::new()));
    }
    if let Some(lv) = last_vec {
        return Ok((None, lv));
    }
    Ok((last_since, HashMap::new()))
}

struct SseStoreCursor {
    store_id: String,
    store: Store,
    store_uid: String,
    schema_version: u64,
    last_seq: u64,
    pending_expected_uid: Option<String>,
    pending_expected_schema: Option<u64>,
    fence_schema: bool,
    dirty: Arc<AtomicBool>,
    push_live: Arc<AtomicBool>,
    cancel: CancellationToken,
}

const PUSH_BACKED_SSE_FALLBACK_POLL: Duration = Duration::from_secs(2);

fn spawn_store_push_bridge(
    store: &Store,
    hf: Option<&[Handle]>,
    dirty: Arc<AtomicBool>,
    wake: Arc<Notify>,
    parent_stop: &CancellationToken,
) -> (CancellationToken, Arc<AtomicBool>) {
    let cancel = parent_stop.child_token();
    let sub = hf.map_or_else(|| store.subscribe_all().ok(), |hs| store.subscribe(hs).ok());
    let push_live = Arc::new(AtomicBool::new(
        sub.is_some() && store.backend().is_remote_rpc(),
    ));
    if let Some(mut push_sub) = sub {
        let tok = cancel.clone();
        let live = Arc::clone(&push_live);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tok.cancelled() => break,
                    msg = push_sub.recv() => {
                        if msg.is_none() { break; }
                        while push_sub.try_recv().is_some() {}
                        dirty.store(true, Ordering::Release);
                        wake.notify_one();
                    }
                }
            }
            live.store(false, Ordering::Release);
            wake.notify_one();
        });
    }
    (cancel, push_live)
}

struct SseCursors {
    entries: Vec<SseStoreCursor>,
    wake: Arc<Notify>,
    stream_stop: CancellationToken,
}

impl SseCursors {
    fn new(wake: Arc<Notify>, stream_stop: CancellationToken) -> Self {
        Self {
            entries: Vec::new(),
            wake,
            stream_stop,
        }
    }

    fn sync(&mut self, mounted: &[MountedStore], c: &SseLoopCtx, initial: bool) {
        let allowed = |sid: &str| {
            c.stores_filter
                .as_deref()
                .is_none_or(|f| f.iter().any(|x| x == sid))
        };
        self.entries.retain(|cur| {
            let keep = allowed(&cur.store_id) && mounted.iter().any(|m| m.store_id == cur.store_id);
            if !keep {
                cur.cancel.cancel();
            }
            keep
        });
        for m in mounted {
            if !allowed(&m.store_id) || self.entries.iter().any(|cur| cur.store_id == m.store_id) {
                continue;
            }
            let meta = c
                .init_meta
                .get(&m.store_id)
                .filter(|_| initial)
                .cloned()
                .or_else(|| m.store.sync_meta().ok())
                .unwrap_or_default();
            let applies_scalar = initial
                && (c.stores_filter.as_ref().is_some_and(|f| f.len() == 1)
                    || (c.stores_filter.is_some()
                        && c.init_store_uid.is_none()
                        && c.init_schema_version.is_none())
                    || m.store_id == c.primary_store_id);
            let req_cur = if initial {
                c.init_cursors.get(&m.store_id).cloned().or_else(|| {
                    applies_scalar.then(|| RequestedStoreCursor {
                        since: c.init_since,
                        store_uid: c.init_store_uid.clone(),
                        schema_version: c.init_schema_version,
                    })
                })
            } else {
                None
            };
            let (last_seq, pending_expected_uid, pending_expected_schema) = match req_cur {
                Some(rc) => (
                    rc.since.unwrap_or(meta.head_seq),
                    rc.store_uid,
                    rc.schema_version,
                ),
                None => (meta.head_seq, None, None),
            };
            let fence_schema = pending_expected_schema.is_some();
            // Always drain once after subscribing to close the `sync_meta` -> `subscribe` race.
            let dirty = Arc::new(AtomicBool::new(true));
            let (cancel, push_live) = spawn_store_push_bridge(
                &m.store,
                c.hf.as_deref(),
                Arc::clone(&dirty),
                Arc::clone(&self.wake),
                &self.stream_stop,
            );
            self.entries.push(SseStoreCursor {
                store_id: m.store_id.clone(),
                store: m.store.clone(),
                store_uid: meta.store_uid,
                schema_version: meta.schema_version,
                last_seq,
                pending_expected_uid,
                pending_expected_schema,
                fence_schema,
                dirty,
                push_live,
                cancel,
            });
            if !initial {
                self.wake.notify_one();
            }
        }
    }
}

pub const DEFAULT_SSE_RESYNC_MAX_GAP: u64 = 2_000;
const SSE_REPLAY_BATCH_CAP: usize = 256;

fn sse_resync_max_gap() -> u64 {
    std::env::var("IMP_SSE_RESYNC_MAX_GAP")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_SSE_RESYNC_MAX_GAP)
}

fn classify_resync_reason(
    meta: &impromptu_store::StoreSyncMeta,
    requested_since: u64,
    expected_uid: Option<&str>,
    expected_schema: Option<u64>,
    max_gap: u64,
) -> Option<&'static str> {
    if expected_uid.is_some_and(|u| u != meta.store_uid) {
        Some("store_changed")
    } else if expected_schema.is_some_and(|v| v != meta.schema_version) {
        Some("schema_changed")
    } else if requested_since > meta.head_seq {
        Some("cursor_ahead")
    } else if requested_since < meta.events_floor_seq
        || meta.head_seq.saturating_sub(requested_since) > max_gap
    {
        Some("gap_exceeded")
    } else {
        None
    }
}

fn is_valid_cursor_sid(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| matches!(c, ',' | '@') || c.is_whitespace())
}

fn is_valid_cursor_uid(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| matches!(c, '.' | ',' | '@') || c.is_whitespace())
}

/// Formats the SSE `id:` field for a frame emitted by `entries[active_idx]` at `active_seq`.
///
/// Single-store streams retain legacy scalar `<seq>` IDs; multi-store streams emit a sorted
/// `<store_id>.<store_uid>.<seq>@<schema_version>,...` cursor vector matching
/// [`parse_cursor_vector`]. Un-drained peer cursors preserve `pending_expected_{uid,schema}` so a
/// disconnect mid-initial-drain cannot suppress a pending `store_changed`/`schema_changed` resync.
fn format_sse_event_id(entries: &[SseStoreCursor], active_idx: usize, active_seq: u64) -> String {
    if entries.len() <= 1 {
        return active_seq.to_string();
    }
    let mut parts: Vec<(&str, String)> = Vec::with_capacity(entries.len());
    for (i, cur) in entries.iter().enumerate() {
        let (uid, seq, schema) = if i == active_idx {
            (cur.store_uid.as_str(), active_seq, cur.schema_version)
        } else {
            (
                cur.pending_expected_uid.as_deref().unwrap_or(&cur.store_uid),
                cur.last_seq,
                cur.pending_expected_schema.unwrap_or(cur.schema_version),
            )
        };
        if is_valid_cursor_sid(&cur.store_id) && is_valid_cursor_uid(uid) {
            parts.push((&cur.store_id, format!("{}.{uid}.{seq}@{schema}", cur.store_id)));
        }
    }
    if parts.is_empty() {
        return active_seq.to_string();
    }
    parts.sort_by(|a, b| a.0.cmp(b.0));
    parts.into_iter().map(|(_, s)| s).collect::<Vec<_>>().join(",")
}

struct ResyncFrame<'a> {
    meta: &'a impromptu_store::StoreSyncMeta,
    requested_since: u64,
    max_gap: u64,
    reason: &'a str,
}

async fn send_resync_frame(
    entries: &mut [SseStoreCursor],
    idx: usize,
    frame: ResyncFrame<'_>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> Result<(), ()> {
    let meta = frame.meta;
    let payload = {
        let cursor = &mut entries[idx];
        cursor.store_uid = meta.store_uid.clone();
        cursor.schema_version = meta.schema_version;
        cursor.last_seq = meta.head_seq;
        json!({
            "store_id": cursor.store_id,
            "store_uid": meta.store_uid,
            "schema_version": meta.schema_version,
            "requested_since": frame.requested_since,
            "head_seq": meta.head_seq,
            "events_floor_seq": meta.events_floor_seq,
            "max_gap": frame.max_gap,
            "reason": frame.reason,
        })
    };
    let ev_id = format_sse_event_id(entries, idx, meta.head_seq);
    sse_send(tx, Some(&ev_id), "resync", &payload).await
}

async fn emit_resync_if_needed(
    entries: &mut [SseStoreCursor],
    idx: usize,
    requested_since: u64,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    forced_reason: Option<&str>,
) -> Result<(bool, impromptu_store::StoreSyncMeta, u64), ()> {
    let s = entries[idx].store.clone();
    let Ok(meta) = blocking(move || Ok(s.sync_meta()?)).await else {
        return Err(());
    };
    let max_gap = sse_resync_max_gap();
    let reason = {
        let cursor = &mut entries[idx];
        let init_uid = cursor.pending_expected_uid.take();
        let init_schema = cursor.pending_expected_schema.take();
        let exp_uid = init_uid
            .as_deref()
            .or_else(|| (!cursor.store_uid.is_empty()).then_some(cursor.store_uid.as_str()));
        let exp_schema = init_schema.or_else(|| {
            (cursor.fence_schema && cursor.schema_version > 0).then_some(cursor.schema_version)
        });
        forced_reason.or_else(|| {
            classify_resync_reason(&meta, requested_since, exp_uid, exp_schema, max_gap)
        })
    };
    if let Some(reason) = reason {
        send_resync_frame(
            entries,
            idx,
            ResyncFrame { meta: &meta, requested_since, max_gap, reason },
            tx,
        )
        .await?;
        return Ok((true, meta, max_gap));
    }
    let cursor = &mut entries[idx];
    cursor.store_uid = meta.store_uid.clone();
    cursor.schema_version = meta.schema_version;
    Ok((false, meta, max_gap))
}

fn value_has_visibility_marker(val: &Value, marker: &str) -> bool {
    let tagged = format!("visibility:{marker}");
    val.get("visibility")
        .and_then(Value::as_str)
        .is_some_and(|v| v.trim().eq_ignore_ascii_case(marker))
        || val.get("tags").and_then(Value::as_array).is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|t| t.trim().eq_ignore_ascii_case(&tagged))
        })
}

fn payload_has_visibility_marker(payload: &Value, marker: &str) -> bool {
    value_has_visibility_marker(payload, marker)
        || payload
            .get("body")
            .filter(|b| b.is_object())
            .is_some_and(|b| value_has_visibility_marker(b, marker))
}

fn sse_event_visible_to(
    ev: &impromptu_store::StoreEvent,
    store: &Store,
    viewer: &str,
) -> bool {
    let is_human = impromptu_store::is_human_principal(viewer);
    let has_owner_only = |p: &Value| {
        payload_has_visibility_marker(p, "owner_only")
            || payload_has_visibility_marker(p, "owner-only")
    };
    if has_owner_only(&ev.payload) && !is_human {
        return false;
    }
    if payload_has_visibility_marker(&ev.payload, "private")
        || payload_has_visibility_marker(&ev.payload, "self")
    {
        let owner = ev
            .payload
            .get("owner")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(ev.actor.as_str());
        if owner != viewer {
            return false;
        }
    }
    // When a `> 16 KiB` `node.put` sets `body_omitted: true`, check the live node inside the
    // blocking snapshot task so body-only `visibility` markers never leak metadata either.
    if ev.kind == impromptu_store::StoreEventKind::NodePut.as_str()
        && ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true)
    {
        let id = ev
            .payload
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(ev.target.as_str());
        let clean = id.strip_prefix("node:").unwrap_or(id);
        if !clean.is_empty() {
            let vis = match store.node_get(clean) {
                Ok(Some(node)) => {
                    let owner_only = impromptu_store::node_has_visibility_marker(&node, "owner_only")
                        || impromptu_store::node_has_visibility_marker(&node, "owner-only");
                    let priv_only = impromptu_store::node_has_visibility_marker(&node, "private")
                        || impromptu_store::node_has_visibility_marker(&node, "self");
                    (!owner_only || is_human) && (!priv_only || node.owner == viewer)
                }
                Ok(None) => true,
                Err(_) => false,
            };
            if !vis {
                return false;
            }
        }
    }
    true
}

fn serialize_sse_store_event(ev: &impromptu_store::StoreEvent, store_id: &str) -> Option<Value> {
    let mut val = serde_json::to_value(ev).ok()?;
    if ev.kind == impromptu_store::StoreEventKind::NodePut.as_str() {
        if let Some(payload) = val.get_mut("payload").and_then(Value::as_object_mut) {
            payload.entry("updated_at").or_insert_with(|| json!(ev.created_at));
        }
    }
    Some(tag_value_store_id(val, store_id))
}

async fn drain_store_cursor(
    entries: &mut [SseStoreCursor],
    idx: usize,
    hf: Option<&[Handle]>,
    viewer: &str,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> Result<(), ()> {
    let initial_since = entries[idx].last_seq;
    let (resynced, meta, max_gap) =
        emit_resync_if_needed(entries, idx, initial_since, tx, None).await?;
    if resynced || entries[idx].last_seq >= meta.head_seq {
        return Ok(());
    }
    let mut remaining = max_gap.min(usize::MAX as u64) as usize;
    while remaining > 0 && entries[idx].last_seq < meta.head_seq {
        let batch = remaining.clamp(1, SSE_REPLAY_BATCH_CAP);
        let since = entries[idx].last_seq;
        let s = entries[idx].store.clone();
        let viewer_owned = viewer.to_string();
        // Fetch the event batch and `(store_uid, schema_version, head_seq, events_floor_seq)`
        // inside a single repeatable-read snapshot transaction (fail-closed on backend error) so
        // concurrent compaction — including selective mid-range pruning that preserves `since + 1`
        // while advancing `events_floor_seq` — always emits `resync` instead of skipping events.
        let Ok((snap_meta, raw_len, max_ev_seq, visible_events)) = blocking(move || {
            let mut snap = s.read_snapshot(vec![impromptu_store::StoreRead::EventsSince {
                since_seq: since,
                limit: Some(batch),
            }])?;
            let events = match snap.results.pop() {
                Some(impromptu_store::StoreReadResult::Events(evs)) => evs,
                _ => {
                    return Err(crate::server::ApiErr(
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        "unexpected EventsSince snapshot result".into(),
                    ));
                }
            };
            let raw_len = events.len();
            let max_ev_seq = events.iter().map(|ev| ev.seq).max().unwrap_or(since);
            let visible: Vec<_> = events
                .into_iter()
                .filter(|ev| sse_event_visible_to(ev, &s, &viewer_owned))
                .collect();
            let sm = impromptu_store::StoreSyncMeta {
                store_uid: snap.store_uid,
                schema_version: snap.schema_version,
                head_seq: snap.seq,
                events_floor_seq: snap.events_floor_seq,
            };
            Ok((sm, raw_len, max_ev_seq, visible))
        })
        .await
        else {
            return Err(());
        };
        let snap_reason = {
            let cursor = &entries[idx];
            if !cursor.store_uid.is_empty() && snap_meta.store_uid != cursor.store_uid {
                Some("store_changed")
            } else if cursor.fence_schema
                && cursor.schema_version > 0
                && snap_meta.schema_version != cursor.schema_version
            {
                Some("schema_changed")
            } else if since < snap_meta.events_floor_seq {
                Some("gap_exceeded")
            } else if since > snap_meta.head_seq {
                Some("cursor_ahead")
            } else {
                None
            }
        };
        if let Some(reason) = snap_reason {
            send_resync_frame(
                entries,
                idx,
                ResyncFrame { meta: &snap_meta, requested_since: since, max_gap, reason },
                tx,
            )
            .await?;
            return Ok(());
        }
        if raw_len == 0 {
            break;
        }
        for ev in &visible_events {
            entries[idx].last_seq = entries[idx].last_seq.max(ev.seq);
            if hf.as_ref().is_none_or(|f| event_matches_handles(ev, f)) {
                if let Some(tagged) = serialize_sse_store_event(ev, &entries[idx].store_id) {
                    let ev_id = format_sse_event_id(entries, idx, ev.seq);
                    sse_send(tx, Some(&ev_id), "store_event", &tagged).await?;
                    if ev.kind == crate::ui_construct::UI_CONSTRUCT_EVENT_KIND
                        && !ev.payload.is_null()
                    {
                        let ctagged =
                            tag_value_store_id(ev.payload.clone(), &entries[idx].store_id);
                        sse_send(tx, Some(&ev_id), "ui_construct", &ctagged).await?;
                    }
                    if matches!(
                        ev.kind.as_str(),
                        "view.instance.created"
                            | "view.instance.updated"
                            | "view.instance.moved"
                            | "view.instance.deleted"
                            | "view.instance.restored"
                            | "view.class.saved"
                            | "view.class.reverted"
                            | "view.class.deleted"
                            | "view.class.restored"
                            | "view.journal.recovered"
                    ) {
                        sse_send(
                            tx,
                            Some(&ev_id),
                            "plugin_status",
                            &serde_json::json!({ "source": "views" }),
                        )
                        .await?;
                    }
                }
            }
        }
        entries[idx].last_seq = entries[idx].last_seq.max(max_ev_seq);
        remaining = remaining.saturating_sub(raw_len);
        if raw_len < batch {
            break;
        }
    }
    if remaining == 0 {
        let s2 = entries[idx].store.clone();
        if let Ok(fresh) = blocking(move || Ok(s2.sync_meta()?)).await {
            let last_seq = entries[idx].last_seq;
            if fresh.head_seq.saturating_sub(last_seq) > max_gap
                || last_seq < fresh.events_floor_seq
            {
                send_resync_frame(
                    entries,
                    idx,
                    ResyncFrame {
                        meta: &fresh,
                        requested_since: initial_since,
                        max_gap,
                        reason: "gap_exceeded",
                    },
                    tx,
                )
                .await?;
            } else if fresh.head_seq > last_seq {
                entries[idx].dirty.store(true, Ordering::Release);
            }
        }
    }
    Ok(())
}

struct SseLoopCtx {
    _sse_guard: crate::api_presence::SseConnGuard,
    _drive_guard: crate::api_ui_drive::UiDriveConnGuard,
    drive_rx: mpsc::Receiver<serde_json::Value>,
    stop: CancellationToken,
    rx: watch::Receiver<ActiveStore>,
    mounted_rx: watch::Receiver<Vec<MountedStore>>,
    fe_rx: watch::Receiver<u64>,
    upd_rx: watch::Receiver<crate::upgrade::UpdateStatus>,
    upg_ev_rx: broadcast::Receiver<(String, serde_json::Value)>,
    trace_rx: broadcast::Receiver<TraceEntry>,
    plugin_host: std::sync::Arc<impromptu_services::plugin_host::PluginHost>,
    plugin_status_rx: watch::Receiver<u64>,
    stores_filter: Option<Vec<String>>,
    primary_store_id: String,
    active_store_id: String,
    init_mounted: Vec<MountedStore>,
    init_meta: HashMap<String, impromptu_store::StoreSyncMeta>,
    init_since: Option<u64>,
    init_store_uid: Option<String>,
    init_schema_version: Option<u64>,
    init_cursors: HashMap<String, RequestedStoreCursor>,
    hf: Option<Vec<Handle>>,
    viewer_principal: String,
    agent_filter: Option<String>,
    watch_scope: crate::hot_reload::UiWatchScope,
    last_fp: crate::hot_reload::UiBuildFingerprint,
    hot_reload: bool,
    poll: Duration,
    hello: serde_json::Value,
    ready: serde_json::Value,
    active_gen: u64,
}

async fn run_sse_loop(
    mut c: SseLoopCtx,
    tx: mpsc::Sender<Result<Event, Infallible>>,
) -> Result<(), ()> {
    let stream_stop = c.stop.child_token();
    let _stop_guard = stream_stop.clone().drop_guard();
    let wake = Arc::new(Notify::new());
    let mut cursors = SseCursors::new(Arc::clone(&wake), stream_stop.clone());
    cursors.sync(&c.init_mounted, &c, true);
    sse_send(&tx, None, "hello", &c.hello).await?;
    sse_send(&tx, None, "ready", &c.ready).await?;
    for idx in 0..cursors.entries.len() {
        if cursors.entries[idx].dirty.swap(false, Ordering::AcqRel) {
            drain_store_cursor(&mut cursors.entries, idx, c.hf.as_deref(), &c.viewer_principal, &tx).await?;
            if cursors.entries[idx].dirty.load(Ordering::Acquire) {
                wake.notify_one();
            }
        }
    }
    loop {
        tokio::select! {
            _ = c.stop.cancelled() => break,
            _ = tx.closed() => break,
            Some(frame) = c.drive_rx.recv() => {
                sse_send(&tx, None, crate::api_ui_drive::UI_DRIVE_SSE_EVENT, &frame).await?;
            }
            res = c.rx.changed() => {
                if res.is_err() { break; }
                let next = c.rx.borrow_and_update().clone();
                if next.generation != c.active_gen {
                    c.active_gen = next.generation;
                    c.active_store_id = next.store_id.clone();
                    let next_store = next.store.clone();
                    let Ok(meta) = blocking(move || Ok(next_store.sync_meta()?)).await else { break };
                    let cur_mounted = c.mounted_rx.borrow_and_update().clone();
                    cursors.sync(&cur_mounted, &c, false);
                    let wake_cl = Arc::clone(&cursors.wake);
                    let stop_cl = cursors.stream_stop.clone();
                    if let Some(cur) = cursors.entries.iter_mut().find(|x| x.store_id == c.active_store_id) {
                        cur.cancel.cancel();
                        cur.store = next.store.clone();
                        cur.store_uid = meta.store_uid.clone();
                        cur.schema_version = meta.schema_version;
                        cur.last_seq = meta.head_seq;
                        cur.dirty.store(true, Ordering::Release);
                        (cur.cancel, cur.push_live) = spawn_store_push_bridge(
                            &cur.store,
                            c.hf.as_deref(),
                            Arc::clone(&cur.dirty),
                            wake_cl,
                            &stop_cl,
                        );
                    }
                    let chg = json!({
                        "store_id": c.active_store_id,
                        "store_path": next.store_path.display().to_string(),
                        "store_uid": meta.store_uid,
                        "schema_version": meta.schema_version,
                        "seq": meta.head_seq,
                        "head_seq": meta.head_seq,
                        "events_floor_seq": meta.events_floor_seq,
                    });
                    sse_send(&tx, None, "store_changed", &chg).await?;
                    wake.notify_one();
                }
            }
            res = c.mounted_rx.changed() => {
                if res.is_err() { break; }
                let cur_mounted = c.mounted_rx.borrow_and_update().clone();
                cursors.sync(&cur_mounted, &c, false);
            }
            res = c.fe_rx.changed() => {
                if res.is_err() { break; }
                let generation = *c.fe_rx.borrow_and_update();
                let next_fp = crate::hot_reload::compute_ui_build_fingerprint_scope(&c.watch_scope);
                let css_only = next_fp.css_build_id != c.last_fp.css_build_id
                    && next_fp.non_css_build_id == c.last_fp.non_css_build_id;
                c.last_fp = next_fp.clone();
                let ev = json!({
                    "generation": generation,
                    "ui_version": next_fp.ui_build_id,
                    "ui_build_id": next_fp.ui_build_id,
                    "css_build_id": next_fp.css_build_id,
                    "css_only": css_only,
                    "hot_reload": c.hot_reload,
                });
                sse_send(&tx, None, "frontend_reload", &ev).await?;
            }
            res = c.upd_rx.changed() => {
                if res.is_err() { break; }
                let next = c.upd_rx.borrow_and_update().clone();
                sse_send(&tx, None, "update_available", &next).await?;
            }
            res = c.plugin_status_rx.changed() => {
                if res.is_err() { break; }
                let _ = *c.plugin_status_rx.borrow_and_update();
                let payload = json!({
                    "statuses": c.plugin_host.statuses(),
                    "lock_held": c.plugin_host.lock_held(),
                });
                sse_send(&tx, None, "plugin_status", &payload).await?;
            }
            res = c.upg_ev_rx.recv() => {
                match res {
                    Ok((kind, payload)) => sse_send(&tx, None, &kind, &payload).await?,
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            res = c.trace_rx.recv() => {
                match res {
                    Ok(entry) => {
                        let bare = entry.agent_id.strip_prefix("agent:").unwrap_or(&entry.agent_id);
                        if c.agent_filter.as_deref().is_none_or(|a| a == bare) {
                            sse_send(&tx, None, "trace_delta", &sanitize_trace_entry(&entry)).await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => sse_send(&tx, None, "trace_reset", &json!({})).await?,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = wake.notified() => {
                for idx in 0..cursors.entries.len() {
                    if cursors.entries[idx].dirty.swap(false, Ordering::AcqRel) {
                        drain_store_cursor(&mut cursors.entries, idx, c.hf.as_deref(), &c.viewer_principal, &tx).await?;
                        if cursors.entries[idx].dirty.load(Ordering::Acquire) {
                            wake.notify_one();
                        }
                    }
                }
            }
            _ = tokio::time::sleep(sse_fallback_poll(&cursors.entries, c.poll)) => {
                for idx in 0..cursors.entries.len() {
                    cursors.entries[idx].dirty.store(false, Ordering::Release);
                    drain_store_cursor(&mut cursors.entries, idx, c.hf.as_deref(), &c.viewer_principal, &tx).await?;
                    if cursors.entries[idx].dirty.load(Ordering::Acquire) {
                        wake.notify_one();
                    }
                }
            }
        }
    }
    stream_stop.cancel();
    Ok(())
}

fn sse_fallback_poll(entries: &[SseStoreCursor], configured: Duration) -> Duration {
    // Remote-RPC stores already stream live commits over `store/watch` and run their own
    // server-side WAL safety poll, so keep default fallback reconciliation gentle instead of
    // sending 4-5 `store/sync_meta` RPCs/sec per open SSE stream. Explicit sub-default test
    // intervals and local-only/unsubscribed cursors keep `configured` unchanged.
    if configured >= Duration::from_millis(crate::DEFAULT_STORE_POLL_MS)
        && !entries.is_empty()
        && entries.iter().all(|e| e.push_live.load(Ordering::Acquire))
    {
        configured.max(PUSH_BACKED_SSE_FALLBACK_POLL)
    } else {
        configured
    }
}

pub(crate) async fn handle_get_events(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let hf = parse_sse_handles(&q)?;
    let explicit_store_id = opt_trimmed(q.get("store_id").map(String::as_str));
    let explicit_stores = opt_trimmed(q.get("stores").map(String::as_str));
    if let (Some(sid), Some(st)) = (&explicit_store_id, &explicit_stores) {
        if sid != st {
            return Err(ApiErr::bad("conflicting store_id and stores query parameters"));
        }
    }
    let stores_filter: Option<Vec<String>> = match explicit_stores.or(explicit_store_id) {
        Some(raw) => Some(
            resolve_stores_filter(&state, Some(&raw))?
                .into_iter()
                .map(|m| m.store_id)
                .collect(),
        ),
        None => None,
    };
    let agent_filter = q
        .get("agent")
        .map(|v| {
            let t = v.trim();
            t.strip_prefix("agent:").unwrap_or(t).trim()
        })
        .filter(|v| !v.is_empty())
        .map(|v| validate_identifier("principal", v))
        .transpose()?;
    let (rx, mut mounted_rx, mut fe_rx) = (
        state.active.subscribe(),
        state.mounted.subscribe(),
        state.frontend_gen.subscribe(),
    );
    let active = rx.borrow().clone();
    let init_mounted = mounted_rx.borrow_and_update().clone();
    let _ = *fe_rx.borrow_and_update();
    let single_store = stores_filter
        .as_ref()
        .map_or(init_mounted.len(), Vec::len)
        == 1;
    let (init_since, init_cursors) = parse_sse_cursors_and_since(&q, &headers, single_store)?;
    let init_store_uid = opt_trimmed(q.get("store_uid").map(String::as_str));
    let init_schema_version = opt_trimmed(q.get("schema_version").map(String::as_str))
        .as_deref()
        .map(|raw| parse_u64("schema_version query", raw))
        .transpose()?;
    let meta_targets: Vec<(String, Store)> = init_mounted
        .iter()
        .filter(|m| {
            stores_filter
                .as_deref()
                .is_none_or(|f| f.iter().any(|x| x == &m.store_id))
        })
        .map(|m| (m.store_id.clone(), m.store.clone()))
        .collect();
    let active_for_meta = (active.store_id.clone(), active.store.clone());
    let (init_meta, active_meta) = blocking(move || {
        let mut map = HashMap::with_capacity(meta_targets.len());
        for (sid, st) in meta_targets {
            let meta = st.sync_meta().map_err(ApiErr::bad)?;
            map.insert(sid, meta);
        }
        let am = match map.get(&active_for_meta.0) {
            Some(m) => m.clone(),
            None => active_for_meta.1.sync_meta().map_err(ApiErr::bad)?,
        };
        Ok((map, am))
    })
    .await?;
    let primary_store_id = match stores_filter.as_deref() {
        Some([only]) => only.clone(),
        Some(list) if !list.iter().any(|x| x == &active.store_id) => {
            list.first().cloned().unwrap_or_else(|| active.store_id.clone())
        }
        _ => active.store_id.clone(),
    };
    let primary_meta =
        init_meta.get(&primary_store_id).cloned().unwrap_or_else(|| active_meta.clone());
    let active_last_seq = init_cursors
        .get(&active.store_id)
        .and_then(|c| c.since)
        .or(init_since)
        .unwrap_or(active_meta.head_seq);
    let trace_rx = state.trace_events.subscribe();
    let mut trace_ready_rx = state.trace_ready.subscribe();
    state.trace_wake.notify_one();
    if *trace_ready_rx.borrow_and_update() < active.generation {
        let wait_ready = async {
            while *trace_ready_rx.borrow() < active.generation {
                if trace_ready_rx.changed().await.is_err() {
                    break;
                }
            }
        };
        tokio::select! {
            _ = state.stop.cancelled() => return Err(ApiErr::from("server shutting down".to_string())),
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            _ = wait_ready => {}
        }
    }
    let mut upd_rx = state.update_status.subscribe();
    let _ = *upd_rx.borrow_and_update();
    let init_upd = crate::api_ops::snapshot_update_status(&state);
    let mut plugin_status_rx = state.plugin_host.subscribe_status();
    let _ = *plugin_status_rx.borrow_and_update();
    let watch_scope = crate::hot_reload::UiWatchScope::from_server_config(&state.cfg);
    let init_fp = crate::hot_reload::compute_ui_build_fingerprint_scope(&watch_scope);
    let max_gap = sse_resync_max_gap();
    let stores_sync: Vec<serde_json::Value> = init_mounted
        .iter()
        .filter_map(|m| {
            let sm = init_meta.get(&m.store_id)?;
            Some(json!({
                "store_id": m.store_id,
                "store_uid": sm.store_uid,
                "schema_version": sm.schema_version,
                "head_seq": sm.head_seq,
                "events_floor_seq": sm.events_floor_seq,
            }))
        })
        .collect();
    let hello = json!({
        "store_id": primary_store_id,
        "store_uid": primary_meta.store_uid,
        "schema_version": primary_meta.schema_version,
        "head_seq": primary_meta.head_seq,
        "events_floor_seq": primary_meta.events_floor_seq,
        "max_gap": max_gap,
        "boot_id": state.boot_id,
        "ui_version": init_fp.ui_build_id,
        "ui_build_id": init_fp.ui_build_id,
        "css_build_id": init_fp.css_build_id,
        "stores": stores_sync,
    });
    let ready = json!({
        "seq": active_last_seq,
        "head_seq": active_meta.head_seq,
        "events_floor_seq": active_meta.events_floor_seq,
        "store_uid": active_meta.store_uid,
        "schema_version": active_meta.schema_version,
        "active_store_id": active.store_id,
        "mounted_stores": mounted_stores_json(&init_mounted, &active.store_id),
        "boot_id": state.boot_id,
        "ui_version": init_fp.ui_build_id,
        "ui_build_id": init_fp.ui_build_id,
        "css_build_id": init_fp.css_build_id,
        "hot_reload": state.cfg.hot_reload,
        "allow_restart": state.cfg.allow_restart,
        "construction_mode": crate::effective_construction_mode(&state.cfg),
        "upgrade_enabled": state.cfg.upgrade.enabled,
        "update_status": init_upd,
        "plugin_statuses": state.plugin_host.statuses(),
        "plugin_host_lock_held": state.plugin_host.lock_held(),
    });
    let sse_principal = crate::auth::resolve_http_caller(&headers)?.principal;
    let sse_tab_id = match q.get("tab_id").map(|s| s.trim()) {
        None => None,
        Some(tid) if crate::surface_verify::is_valid_drive_id(tid) => Some(tid.to_string()),
        Some(_) => return Err(ApiErr::bad("invalid tab_id query parameter")),
    };
    let sse_visible = !matches!(
        q.get("visible").map(|s| s.trim()),
        Some("0" | "false" | "FALSE")
    );
    let sse_tainted = matches!(
        q.get("surface_tainted").map(|s| s.trim()),
        Some("1" | "true" | "TRUE")
    );
    let sse_view = opt_trimmed(q.get("view").map(String::as_str));
    let (drive_rx, _drive_guard) = state
        .ui_drive
        .connect_sse(sse_principal.clone(), sse_tab_id, sse_visible, sse_view, sse_tainted)
        .map_err(|(st, msg)| ApiErr(st, msg.into()))?;
    let ctx = SseLoopCtx {
        _sse_guard: state.presence.track_sse(),
        _drive_guard,
        drive_rx,
        stop: state.stop.clone(),
        rx,
        mounted_rx,
        fe_rx,
        upd_rx,
        upg_ev_rx: state.upgrade_events.subscribe(),
        trace_rx,
        plugin_host: std::sync::Arc::clone(&state.plugin_host),
        plugin_status_rx,
        stores_filter,
        primary_store_id,
        active_store_id: active.store_id,
        init_mounted,
        init_meta,
        init_since,
        init_store_uid,
        init_schema_version,
        init_cursors,
        hf,
        viewer_principal: sse_principal,
        agent_filter,
        watch_scope,
        last_fp: init_fp,
        hot_reload: state.cfg.hot_reload,
        poll: Duration::from_millis(state.cfg.poll_ms),
        hello,
        ready,
        active_gen: active.generation,
    };
    Ok(spawn_sse(move |tx| run_sse_loop(ctx, tx)))
}

/// Projects a `TraceEntry` through a strict, model-agnostic payload allowlist at the HTTP/SSE
/// boundary so opaque reasoning signatures, internal endpoints, catalog deltas, and raw prompt
/// inputs never leak to UI clients (while leaving `TraceDb` rows intact for telemetry rollups).
fn allowed_trace_keys(kind: &str) -> Option<&'static [&'static str]> {
    match kind {
        "model.thought" | "model.chunk" => Some(&["turn", "step", "text", "truncated"]),
        "step.start" => Some(&["turn", "step", "now"]),
        "tool.call" => Some(&["id", "name", "args", "ui_renderer", "truncated"]),
        "tool.done" => {
            Some(&["id", "name", "ok", "ms", "output", "error", "ui_renderer", "truncated"])
        }
        "step.done" => Some(&[
            "turn",
            "step",
            "steps",
            "status",
            "code",
            "now",
            "ms",
            "ttft_ms",
            "model",
            "provider",
            "text",
            "thought",
            "calls",
            "stop_reason",
            "finish_reason",
            "truncated",
            "usage",
            "tokens_in",
            "tokens_out",
            "tokens_cached",
            "tokens_thought",
            "cost_usd",
            "cost_source",
            "error",
        ]),
        "model.error" => {
            Some(&["turn", "step", "status", "code", "error", "message", "model", "provider", "ms"])
        }
        "turn.start" => Some(&["turn", "trigger_kind", "source", "truncated"]),
        "turn.done" | "turn.preempted" => {
            Some(&["turn", "step", "steps", "status", "final_text", "error", "truncated"])
        }
        _ => None,
    }
}

fn is_redacted_trace_key(key: &str) -> bool {
    let low = key.to_ascii_lowercase();
    low.ends_with("signature")
        || low.ends_with("_sig")
        || matches!(
            low.as_str(),
            "endpoint" | "catalog_delta" | "meta" | "cwd" | "user_input" | "reply"
        )
}

fn sanitize_trace_value(val: &Value, depth: usize) -> Value {
    if depth > 12 {
        return Value::Null;
    }
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if !is_redacted_trace_key(k) {
                    out.insert(k.clone(), sanitize_trace_value(v, depth + 1));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| sanitize_trace_value(v, depth + 1)).collect())
        }
        other => other.clone(),
    }
}

fn sanitize_trace_calls(val: &Value) -> Value {
    let Some(items) = val.as_array() else {
        return Value::Null;
    };
    Value::Array(
        items
            .iter()
            .filter_map(Value::as_object)
            .map(|call| {
                let mut out = serde_json::Map::new();
                for k in ["id", "name", "args"] {
                    if let Some(v) = call.get(k) {
                        out.insert(k.to_string(), sanitize_trace_value(v, 1));
                    }
                }
                Value::Object(out)
            })
            .collect(),
    )
}

fn sanitize_trace_entry(entry: &TraceEntry) -> TraceEntry {
    let payload = match (allowed_trace_keys(&entry.kind), entry.payload.as_object()) {
        (Some(keys), Some(map)) => {
            let mut out = serde_json::Map::new();
            for &k in keys {
                if let Some(v) = map.get(k) {
                    let clean = if entry.kind == "step.done" && k == "calls" {
                        sanitize_trace_calls(v)
                    } else {
                        sanitize_trace_value(v, 1)
                    };
                    out.insert(k.to_string(), clean);
                }
            }
            Value::Object(out)
        }
        _ => sanitize_trace_value(&entry.payload, 0),
    };
    TraceEntry {
        seq: entry.seq,
        agent_id: entry.agent_id.strip_prefix("agent:").unwrap_or(&entry.agent_id).to_string(),
        turn: entry.turn,
        step: entry.step,
        kind: entry.kind.clone(),
        payload,
        created_at: entry.created_at,
    }
}

pub(crate) async fn handle_get_agent_trajectory(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let trimmed_id = raw_id.trim();
    let agent_id = req_str("agent id", trimmed_id.strip_prefix("agent:").unwrap_or(trimmed_id))?;
    let su = parse_sse_since(q.get("since").map(String::as_str), &headers)?.unwrap_or(0);
    let since = i64::try_from(su).map_err(|_| ApiErr::bad("since exceeds i64"))?;
    let limit = q
        .get("limit")
        .map(|r| parse_u64("limit", r))
        .transpose()?
        .unwrap_or(200)
        .clamp(1, 500) as usize;
    let mut rx = state.active.subscribe();
    let active = rx.borrow_and_update().clone();
    let (gen0, stop, poll, store_path, plugin_host) = (
        active.generation,
        state.stop.clone(),
        Duration::from_millis(state.cfg.poll_ms),
        active.store_path,
        state.plugin_host.clone(),
    );
    Ok(spawn_sse(move |tx| async move {
        let (mut last_seq, mut init) = (since, true);
        loop {
            let tail = init && last_seq == 0;
            let rows = crate::trace_rpc::rpc_since_seq(
                &plugin_host,
                &store_path,
                last_seq,
                Some(&agent_id),
                limit,
                tail,
            )
            .await
            .unwrap_or_default();
            for r in &rows {
                last_seq = last_seq.max(r.seq);
                let id = r.seq.to_string();
                sse_send(&tx, Some(&id), "trace", &sanitize_trace_entry(r)).await?;
            }
            if init {
                sse_send(
                    &tx,
                    None,
                    "ready",
                    &json!({"agent_id": agent_id, "since": last_seq}),
                )
                .await?;
                init = false;
            }
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tx.closed() => break,
                res = rx.changed() => if res.is_err() || rx.borrow_and_update().generation != gen0 { break; },
                _ = tokio::time::sleep(poll) => {}
            }
        }
        Ok(())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use impromptu_store::{open_store_path, CommitOp};

    #[tokio::test]
    async fn drain_store_cursor_emits_store_event_without_duplicate_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sse_dedup.db");
        let store = open_store_path(&db).unwrap();
        store
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("n1".into()),
                        tags: vec!["note".into()],
                        owner: "tester".into(),
                        body: json!({ "title": "First" }),
                    },
                    CommitOp::PutNode {
                        id: Some("n2".into()),
                        tags: vec!["note".into()],
                        owner: "tester".into(),
                        body: json!({ "title": "Second" }),
                    },
                ],
            )
            .unwrap();

        let (tx, rx) = mpsc::channel(32);
        let cursor = SseStoreCursor {
            store_id: "default".into(),
            store: store.clone(),
            store_uid: String::new(),
            schema_version: 0,
            last_seq: 0,
            pending_expected_uid: None,
            pending_expected_schema: None,
            fence_schema: false,
            dirty: Arc::new(AtomicBool::new(false)),
            push_live: Arc::new(AtomicBool::new(false)),
            cancel: CancellationToken::new(),
        };
        let mut entries = vec![cursor];
        drain_store_cursor(&mut entries, 0, None, "human:owner", &tx).await.unwrap();
        drop(tx);

        let resp = Sse::new(ReceiverStream::new(rx)).into_response();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let wire = String::from_utf8(bytes.to_vec()).unwrap();
        assert_eq!(wire.matches("event: store_event").count(), 2, "wire={wire}");
        assert!(!wire.contains("event: refresh"), "unexpected duplicate refresh: {wire}");
        assert!(wire.contains("id: 1\n") && wire.contains("id: 2\n"), "single-store keeps scalar id: {wire}");
        assert!(entries[0].last_seq >= 2);
    }

    #[tokio::test]
    async fn drain_store_cursor_respects_handle_filter() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sse_filter.db");
        let store = open_store_path(&db).unwrap();
        store
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("n1".into()),
                    tags: vec!["note".into()],
                    owner: "tester".into(),
                    body: json!({ "title": "Unmatched" }),
                }],
            )
            .unwrap();

        let (tx, rx) = mpsc::channel(16);
        let cursor = SseStoreCursor {
            store_id: "default".into(),
            store: store.clone(),
            store_uid: String::new(),
            schema_version: 0,
            last_seq: 0,
            pending_expected_uid: None,
            pending_expected_schema: None,
            fence_schema: false,
            dirty: Arc::new(AtomicBool::new(false)),
            push_live: Arc::new(AtomicBool::new(false)),
            cancel: CancellationToken::new(),
        };
        let mut entries = vec![cursor];
        let filter = vec![Handle::parse("agent:someone-else").unwrap()];
        drain_store_cursor(&mut entries, 0, Some(&filter), "human:owner", &tx).await.unwrap();
        drop(tx);

        let resp = Sse::new(ReceiverStream::new(rx)).into_response();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let wire = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(wire.is_empty(), "expected no SSE events for unmatched filter, got: {wire}");
        assert!(entries[0].last_seq >= 1);
    }

    fn mk_test_cursor(store_id: &str, store: &Store, last_seq: u64) -> SseStoreCursor {
        let meta = store.sync_meta().unwrap();
        SseStoreCursor {
            store_id: store_id.into(),
            store: store.clone(),
            store_uid: meta.store_uid,
            schema_version: meta.schema_version,
            last_seq,
            pending_expected_uid: None,
            pending_expected_schema: None,
            fence_schema: false,
            dirty: Arc::new(AtomicBool::new(false)),
            push_live: Arc::new(AtomicBool::new(false)),
            cancel: CancellationToken::new(),
        }
    }

    fn sse_ids(wire: &str) -> Vec<String> {
        wire.lines()
            .filter_map(|l| l.strip_prefix("id: ").or_else(|| l.strip_prefix("id:")))
            .map(str::to_string)
            .collect()
    }

    #[tokio::test]
    async fn multi_store_drain_emits_sorted_cursor_vector_and_roundtrips_last_event_id() {
        let dir = tempfile::tempdir().unwrap();
        let store_a = open_store_path(dir.path().join("a.db")).unwrap();
        let store_b = open_store_path(dir.path().join("b.db")).unwrap();
        for id in ["a1", "a2"] {
            store_a
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["note".into()],
                        owner: "tester".into(),
                        body: json!({ "id": id }),
                    }],
                )
                .unwrap();
        }
        store_b
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("b1".into()),
                    tags: vec!["note".into()],
                    owner: "tester".into(),
                    body: json!({ "id": "b1" }),
                }],
            )
            .unwrap();
        let meta_a = store_a.sync_meta().unwrap();
        let meta_b = store_b.sync_meta().unwrap();

        // Intentionally insert `zeta` before `alpha` to verify canonical sorted vector output.
        let mut entries = vec![
            mk_test_cursor("zeta", &store_b, 0),
            mk_test_cursor("alpha", &store_a, 0),
        ];
        let (tx, rx) = mpsc::channel(32);
        drain_store_cursor(&mut entries, 0, None, "human:owner", &tx).await.unwrap();
        drain_store_cursor(&mut entries, 1, None, "human:owner", &tx).await.unwrap();
        drop(tx);
        let wire = String::from_utf8(
            to_bytes(Sse::new(ReceiverStream::new(rx)).into_response().into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        let ids = sse_ids(&wire);
        assert_eq!(
            ids,
            vec![
                format!("alpha.{}.0@{},zeta.{}.1@{}", meta_a.store_uid, meta_a.schema_version, meta_b.store_uid, meta_b.schema_version),
                format!("alpha.{}.1@{},zeta.{}.1@{}", meta_a.store_uid, meta_a.schema_version, meta_b.store_uid, meta_b.schema_version),
                format!("alpha.{}.2@{},zeta.{}.1@{}", meta_a.store_uid, meta_a.schema_version, meta_b.store_uid, meta_b.schema_version),
            ],
            "wire={wire}"
        );

        // Round-trip emitted vector through `Last-Event-ID` over a stale `cursors=` query.
        let mut q = HashMap::new();
        q.insert(
            "cursors".into(),
            format!(
                "alpha.{}.0@{},zeta.{}.0@{}",
                meta_a.store_uid, meta_a.schema_version, meta_b.store_uid, meta_b.schema_version
            ),
        );
        let mut hdrs = HeaderMap::new();
        hdrs.insert("last-event-id", ids.last().unwrap().parse().unwrap());
        let (since, parsed) = parse_sse_cursors_and_since(&q, &hdrs, false)
            .unwrap_or_else(|e| panic!("parse vector: {} {}", e.0, e.1));
        assert_eq!(since, None);
        assert_eq!(parsed["alpha"].since, Some(2));
        assert_eq!(parsed["alpha"].store_uid.as_deref(), Some(meta_a.store_uid.as_str()));
        assert_eq!(parsed["alpha"].schema_version, Some(meta_a.schema_version));
        assert_eq!(parsed["zeta"].since, Some(1));
        assert_eq!(parsed["zeta"].store_uid.as_deref(), Some(meta_b.store_uid.as_str()));

        // Legacy scalar `Last-Event-ID` remains supported for single-store and ignored on multi-store `cursors=`.
        let mut scalar_hdrs = HeaderMap::new();
        scalar_hdrs.insert("last-event-id", "9".parse().unwrap());
        let (s_single, c_single) = parse_sse_cursors_and_since(&HashMap::new(), &scalar_hdrs, true)
            .unwrap_or_else(|e| panic!("parse scalar: {} {}", e.0, e.1));
        assert_eq!(s_single, Some(9));
        assert!(c_single.is_empty());
        let (_, c_multi_scalar) = parse_sse_cursors_and_since(&q, &scalar_hdrs, false)
            .unwrap_or_else(|e| panic!("parse multi scalar: {} {}", e.0, e.1));
        assert_eq!(c_multi_scalar["alpha"].since, Some(0));
        assert_eq!(c_multi_scalar["zeta"].since, Some(0));
    }

    #[tokio::test]
    async fn multi_store_preserves_pending_peer_uid_and_emits_vector_on_resync() {
        let dir = tempfile::tempdir().unwrap();
        let store_a = open_store_path(dir.path().join("a.db")).unwrap();
        let store_b = open_store_path(dir.path().join("b.db")).unwrap();
        store_a
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("a1".into()),
                    tags: vec!["note".into()],
                    owner: "tester".into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        let meta_a = store_a.sync_meta().unwrap();
        let meta_b = store_b.sync_meta().unwrap();
        let mut cur_b = mk_test_cursor("beta", &store_b, 4);
        cur_b.pending_expected_uid = Some("stale-uid".into());
        cur_b.pending_expected_schema = Some(99);
        let mut entries = vec![mk_test_cursor("alpha", &store_a, 0), cur_b];

        let (tx, rx) = mpsc::channel(16);
        drain_store_cursor(&mut entries, 0, None, "human:owner", &tx).await.unwrap();
        drain_store_cursor(&mut entries, 1, None, "human:owner", &tx).await.unwrap();
        drop(tx);
        let wire = String::from_utf8(
            to_bytes(Sse::new(ReceiverStream::new(rx)).into_response().into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        let ids = sse_ids(&wire);
        assert_eq!(
            ids,
            vec![
                format!("alpha.{}.1@{},beta.stale-uid.4@99", meta_a.store_uid, meta_a.schema_version),
                format!(
                    "alpha.{}.1@{},beta.{}.{}@{}",
                    meta_a.store_uid,
                    meta_a.schema_version,
                    meta_b.store_uid,
                    meta_b.head_seq,
                    meta_b.schema_version
                ),
            ],
            "wire={wire}"
        );
        assert!(wire.contains("event: resync"), "expected resync for beta: {wire}");
    }

    fn parse_sse_store_events(wire: &str) -> Vec<Value> {
        let mut out = Vec::new();
        for frame in wire.split("\n\n") {
            let mut is_store_ev = false;
            let mut data = String::new();
            for line in frame.lines() {
                if let Some(ev) = line.strip_prefix("event:") {
                    is_store_ev = ev.trim() == "store_event";
                } else if let Some(d) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(d.trim_start());
                }
            }
            if is_store_ev && !data.is_empty() {
                out.push(serde_json::from_str(&data).unwrap());
            }
        }
        out
    }

    #[tokio::test]
    async fn drain_store_cursor_enforces_visibility_and_store_scope_for_inline_and_omitted_puts() {
        let store_a = impromptu_store::in_memory_store();
        let store_b = impromptu_store::in_memory_store();
        let owner = impromptu_store::Caller::new("human:owner");
        let bob = impromptu_store::Caller::new("human:bob");
        let agent_a = impromptu_store::Caller::new("agent:a");

        store_a
            .node_put(
                &owner,
                impromptu_store::NodePutReq {
                    id: Some("pub-small".into()),
                    tags: vec!["note".into()],
                    body: json!({"text": "hello-inline"}),
                    expected_version: None,
                },
            )
            .unwrap();
        store_a
            .node_put(
                &owner,
                impromptu_store::NodePutReq {
                    id: Some("owner-tag".into()),
                    tags: vec!["visibility:owner_only".into()],
                    body: json!({"secret": "owner-tag-secret"}),
                    expected_version: None,
                },
            )
            .unwrap();
        store_a
            .node_put(
                &owner,
                impromptu_store::NodePutReq {
                    id: Some("owner-body".into()),
                    tags: vec!["note".into()],
                    body: json!({"visibility": "owner_only", "secret": "owner-body-secret"}),
                    expected_version: None,
                },
            )
            .unwrap();
        store_a
            .node_put(
                &bob,
                impromptu_store::NodePutReq {
                    id: Some("bob-priv".into()),
                    tags: vec!["visibility:private".into()],
                    body: json!({"secret": "bob-private-secret"}),
                    expected_version: None,
                },
            )
            .unwrap();
        let big = "Z".repeat(impromptu_store::MAX_NODE_PUT_INLINE_BODY_BYTES);
        store_a
            .node_put(
                &owner,
                impromptu_store::NodePutReq {
                    id: Some("owner-big".into()),
                    tags: vec!["note".into()],
                    body: json!({"visibility": "owner_only", "blob": big}),
                    expected_version: None,
                },
            )
            .unwrap();
        store_a
            .node_put(
                &owner,
                impromptu_store::NodePutReq {
                    id: Some("pub-big".into()),
                    tags: vec!["note".into()],
                    body: json!({"blob": big}),
                    expected_version: None,
                },
            )
            .unwrap();
        store_a
            .node_put(
                &agent_a,
                impromptu_store::NodePutReq {
                    id: Some("agent-self".into()),
                    tags: vec!["note".into()],
                    body: json!({"visibility": "self", "secret": "agent-a-only"}),
                    expected_version: None,
                },
            )
            .unwrap();
        // Out-of-scope store_b put must never appear when subscribed only to store_a.
        store_b
            .node_put(
                &owner,
                impromptu_store::NodePutReq {
                    id: Some("other-store".into()),
                    tags: vec!["note".into()],
                    body: json!({"secret": "store-b-only"}),
                    expected_version: None,
                },
            )
            .unwrap();

        let drain_for = |viewer: &'static str| {
            let sa = store_a.clone();
            async move {
                let mut entries = vec![mk_test_cursor("alpha", &sa, 0)];
                let (tx, rx) = mpsc::channel(32);
                drain_store_cursor(&mut entries, 0, None, viewer, &tx).await.unwrap();
                drop(tx);
                let wire = String::from_utf8(
                    to_bytes(
                        Sse::new(ReceiverStream::new(rx)).into_response().into_body(),
                        2 * 1024 * 1024,
                    )
                    .await
                    .unwrap()
                    .to_vec(),
                )
                .unwrap();
                let evs = parse_sse_store_events(&wire);
                (entries[0].last_seq, wire, evs)
            }
        };

        // Agent subscriber: sees only public + own self node, advances cursor past filtered seq 7.
        let (last_a, wire_a, evs_a) = drain_for("agent:a").await;
        assert_eq!(last_a, 7);
        let ids_a: Vec<&str> = evs_a.iter().filter_map(|e| e["payload"]["id"].as_str()).collect();
        assert_eq!(ids_a, vec!["pub-small", "pub-big", "agent-self"]);
        assert_eq!(evs_a[0]["store_id"], "alpha");
        assert_eq!(evs_a[0]["payload"]["body"]["text"], "hello-inline");
        assert_eq!(evs_a[0]["payload"]["updated_at"], evs_a[0]["created_at"]);
        assert!(evs_a[1]["payload"].get("body").is_none());
        assert_eq!(evs_a[1]["payload"]["body_omitted"], json!(true));
        for forbidden in
            ["owner-tag-secret", "owner-body-secret", "bob-private-secret", "owner-big", "store-b-only"]
        {
            assert!(!wire_a.contains(forbidden), "leaked {forbidden} to agent:a");
        }

        // Human owner: sees owner_only (inline + omitted) + public, never bob-priv or agent-self or store_b.
        let (last_o, wire_o, evs_o) = drain_for("human:owner").await;
        assert_eq!(last_o, 7);
        let ids_o: Vec<&str> = evs_o.iter().filter_map(|e| e["payload"]["id"].as_str()).collect();
        assert_eq!(ids_o, vec!["pub-small", "owner-tag", "owner-body", "owner-big", "pub-big"]);
        assert!(!wire_o.contains("bob-private-secret"));
        assert!(!wire_o.contains("agent-a-only"));
        assert!(!wire_o.contains("store-b-only"));
        assert!(evs_o[3]["payload"].get("body").is_none());
        assert_eq!(evs_o[3]["payload"]["body_omitted"], json!(true));

        // Human bob: sees bob-priv + owner_only + public, never agent-self.
        let (_, _, evs_b) = drain_for("human:bob").await;
        let ids_b: Vec<&str> = evs_b.iter().filter_map(|e| e["payload"]["id"].as_str()).collect();
        assert_eq!(
            ids_b,
            vec!["pub-small", "owner-tag", "owner-body", "bob-priv", "owner-big", "pub-big"]
        );
    }

    #[test]
    fn sse_fallback_poll_backs_off_only_when_every_cursor_is_push_live() {
        let s1 = impromptu_store::in_memory_store();
        let s2 = impromptu_store::in_memory_store();
        let default_poll = Duration::from_millis(crate::DEFAULT_STORE_POLL_MS);

        // Empty cursor list preserves configured interval.
        assert_eq!(sse_fallback_poll(&[], default_poll), default_poll);

        let make = |id: &str, store: Store, live: bool| SseStoreCursor {
            store_id: id.to_string(),
            store,
            store_uid: "u".to_string(),
            schema_version: 2,
            last_seq: 0,
            pending_expected_uid: None,
            pending_expected_schema: None,
            fence_schema: false,
            dirty: Arc::new(AtomicBool::new(false)),
            push_live: Arc::new(AtomicBool::new(live)),
            cancel: CancellationToken::new(),
        };
        let entries = vec![make("a", s1, true), make("b", s2, true)];
        assert_eq!(sse_fallback_poll(&entries, default_poll), PUSH_BACKED_SSE_FALLBACK_POLL);

        // Explicit larger configured poll is never shortened.
        let slow = Duration::from_secs(12);
        assert_eq!(sse_fallback_poll(&entries, slow), slow);

        // Explicit sub-default test interval stays fast.
        let fast = Duration::from_millis(25);
        assert_eq!(sse_fallback_poll(&entries, fast), fast);

        // If any cursor drops out of live push (or is unsubscribed), immediately revert to default.
        entries[1].push_live.store(false, Ordering::Release);
        assert_eq!(sse_fallback_poll(&entries, default_poll), default_poll);
    }
}
