//! SSE event streaming (`/api/events`, `/api/agents/{id}/trajectory`) and trace tailer.

use crate::api_inbox::load_pending_tool_access_nodes;
use crate::api_tasks::{compute_tasks_summary_for_server, TasksSummaryEnvelope};
use crate::api_tasks_view::ViewerIdentity;
use crate::chrome_summary::{
    classify_chrome_extras_event, parse_sse_trace_filter, splice_chrome_summary_frame,
    ChromeExtrasDirty, ChromeExtrasState, ChromeExtrasWatch, SseTraceFilter,
};
use crate::multistore::{
    mounted_stores_json, resolve_stores_filter, tag_value_store_id, MountedStore,
};
use crate::plugins::disabled_plugin_names_or_warn_with_stamp;
use crate::server::{blocking, hdr, parse_u64, req_str, ActiveStore, ApiErr, AppState};
use crate::ServerConfig;
use crate::services::UiReadCache;
use crate::tasks_cache::{
    encode_json_payload, is_tasks_cache_ignorable_event, record_watched_if_prefixed,
    TasksBuildResult, TasksCacheKey, TasksCacheMeta, TasksEndpoint, TasksPreBuildStamp,
    TasksValidateInput,
};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::{self, HeaderName};
use axum::http::HeaderMap;
use axum::response::{sse::*, IntoResponse, Response};
use impromptu_store::{
    opt_trimmed, pubsub::event_matches_handles, validate_identifier, Handle, Store, WatchFilter,
};
use crate::trace_rpc::TraceEntry;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::convert::Infallible;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch, Notify};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;

use std::sync::atomic::{AtomicBool, Ordering};

#[derive(serde::Serialize)]
struct ChromeSummaryCached<'a> {
    store_id: &'a str,
    waiting_count: usize,
    waiting_for_me_count: usize,
    open_approvals: usize,
    active_tasks: usize,
    tasks: &'a TasksSummaryEnvelope,
}

/// Single-flight, event-validated compact chrome summary for `/api/events` `event: chrome_summary`.
/// Returns `(raw_json_bytes_without_seq, watched_node_ids)` so callers deduplicate identical
/// snapshots in `O(1)` byte comparison and skip unrelated Store commits without spawning tasks.
pub(crate) async fn compute_chrome_summary_cached(
    cfg: &ServerConfig,
    read_cache: &UiReadCache,
    store_path: &std::path::Path,
    store_id: &str,
    store: &Store,
    viewer: &ViewerIdentity,
) -> Result<(Bytes, BTreeSet<String>), ApiErr> {
    let cache_key = TasksCacheKey {
        store_path: store_path.to_path_buf(),
        store_id: store_id.to_string(),
        endpoint: TasksEndpoint::ChromeSummary,
        viewer: viewer.cache_key(),
        query: Vec::new(),
    };
    let (payload, _) = read_cache
        .tasks
        .get_or_build_scoped(
            cache_key.clone(),
            || TasksValidateInput {
                cfg: cfg.clone(),
                store: store.clone(),
                store_path: store_path.to_path_buf(),
                flywheel_running: false,
            },
            || {
                let (cfg, sp, sid, st, viewer) = (
                    cfg.clone(),
                    store_path.to_path_buf(),
                    store_id.to_string(),
                    store.clone(),
                    viewer.clone(),
                );
                blocking(move || {
                    let pre = TasksPreBuildStamp::capture(&cfg, &st, &sp)?;
                    let (enabled, mut c) =
                        compute_tasks_summary_for_server(&cfg, &st, sid.clone(), &viewer, pre.now_ms)?;
                    if !enabled {
                        let (dis, stamp) =
                            disabled_plugin_names_or_warn_with_stamp(&st, cfg.config_path.as_deref());
                        c.plugins_stamp = stamp;
                        let waits_ok = if dis.contains("swarm") {
                            true
                        } else if let Ok(snap) = impromptu_swarm::list_active_waits(&st) {
                            for it in &snap.items {
                                record_watched_if_prefixed(&mut c.watched_node_ids, &it.node_id);
                                if it.waiting_on.iter().any(|w| viewer.matches_wait(w)) {
                                    c.waiting_for_me_count += 1;
                                }
                            }
                            c.waiting_count = snap.items.len();
                            true
                        } else {
                            false
                        };
                        let appr_ok = if let Ok(nodes) = load_pending_tool_access_nodes(&st) {
                            let mut open = 0usize;
                            for n in &nodes {
                                record_watched_if_prefixed(&mut c.watched_node_ids, &n.id);
                                if viewer.matches_approval_node(n) {
                                    open += 1;
                                }
                            }
                            c.envelope.pending_tool_access_count = open;
                            true
                        } else {
                            false
                        };
                        c.cacheable = waits_ok && appr_ok && c.plugins_stamp.is_some();
                    }
                    let cached = ChromeSummaryCached {
                        store_id: &sid,
                        waiting_count: c.waiting_count,
                        waiting_for_me_count: c.waiting_for_me_count,
                        open_approvals: c.envelope.pending_tool_access_count,
                        active_tasks: c.envelope.summary.active_count,
                        tasks: &c.envelope,
                    };
                    let payload = encode_json_payload(&cached)?;
                    let meta = c.cacheable.then_some(TasksCacheMeta {
                        pre,
                        plugins_stamp: c.plugins_stamp,
                        watched_node_ids: c.watched_node_ids,
                        next_expiry_ms: c.next_expiry_ms,
                        invalidate_when_flywheel_running: false,
                    });
                    Ok(TasksBuildResult { payload, meta })
                })
            },
        )
        .await?;
    Ok((payload.raw, read_cache.tasks.peek_watched_node_ids(&cache_key)))
}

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
            let mut idle = false;
            trace_ready.send_if_modified(|g| {
                if trace_tx.receiver_count() == 0 {
                    idle = true;
                    let changed = *g != 0;
                    *g = 0;
                    changed
                } else {
                    false
                }
            });
            if idle {
                cursor = None;
                let woken = trace_wake.notified();
                tokio::pin!(woken);
                woken.as_mut().enable();
                if trace_tx.receiver_count() > 0 {
                    continue;
                }
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = woken => continue,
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

fn parse_csv_filter_list(q: &HashMap<String, String>, key: &str) -> Result<Vec<String>, ApiErr> {
    let Some(raw) = q.get(key).map(String::as_str) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    if out.is_empty() && !raw.trim().is_empty() {
        return Err(ApiErr::bad(format!("{key} must contain at least one non-empty entry")));
    }
    Ok(out)
}

fn parse_sse_watch_filter(q: &HashMap<String, String>) -> Result<Option<WatchFilter>, ApiErr> {
    let filter = WatchFilter {
        include_prefixes: parse_csv_filter_list(q, "include_prefixes")?,
        exclude_prefixes: parse_csv_filter_list(q, "exclude_prefixes")?,
        include_tags: parse_csv_filter_list(q, "include_tags")?,
        exclude_tags: parse_csv_filter_list(q, "exclude_tags")?,
    };
    if filter.is_empty() {
        return Ok(None);
    }
    filter.normalized().map(Some).map_err(ApiErr::bad)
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
    store_path: PathBuf,
    store: Store,
    store_uid: String,
    schema_version: u64,
    last_seq: u64,
    pending_expected_uid: Option<String>,
    pending_expected_schema: Option<u64>,
    fence_schema: bool,
    chrome_dirty: bool,
    last_chrome_raw: Option<Bytes>,
    last_chrome_dedup: Option<String>,
    chrome_watched_ids: BTreeSet<String>,
    chrome_extras: ChromeExtrasState,
    dirty: Arc<AtomicBool>,
    push_live: Arc<AtomicBool>,
    cancel: CancellationToken,
}

const PUSH_BACKED_SSE_FALLBACK_POLL: Duration = Duration::from_secs(2);

fn is_chrome_safe_watch_filter(f: &WatchFilter) -> bool {
    // Keep `agent:`/`node:agent:` (which can gain/lose `waiting:*`/`attention:*` tags) and
    // `exclude_tags` (a task node may also carry an excluded tag) out of the push-bridge filter so
    // `chrome_summary` always updates immediately; `drain_store_cursor` still suppresses their
    // `store_event` frames from crossing SSE.
    const SAFE_PFX: &[&str] = &["blob:", "node:blob:", "lock-", "node:lock-"];
    f.include_prefixes.is_empty()
        && f.include_tags.is_empty()
        && f.exclude_tags.is_empty()
        && f.exclude_prefixes.iter().all(|p| SAFE_PFX.iter().any(|s| p.starts_with(s)))
}

fn push_bridge_filter(c: &SseLoopCtx) -> Option<&WatchFilter> {
    match c.wf.as_ref() {
        Some(f) if c.emit_chrome_summary && !is_chrome_safe_watch_filter(f) => None,
        other => other,
    }
}

fn spawn_store_push_bridge(
    store: &Store,
    hf: Option<&[Handle]>,
    wf: Option<&WatchFilter>,
    dirty: Arc<AtomicBool>,
    wake: Arc<Notify>,
    parent_stop: &CancellationToken,
) -> (CancellationToken, Arc<AtomicBool>) {
    let cancel = parent_stop.child_token();
    let sub = match (hf, wf) {
        (handles, Some(filter)) => store.subscribe_filtered(handles, filter).ok(),
        (Some(hs), None) => store.subscribe(hs).ok(),
        (None, None) => store.subscribe_all().ok(),
    };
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
                push_bridge_filter(c),
                Arc::clone(&dirty),
                Arc::clone(&self.wake),
                &self.stream_stop,
            );
            self.entries.push(SseStoreCursor {
                store_id: m.store_id.clone(),
                store_path: m.store_path.clone(),
                store: m.store.clone(),
                store_uid: meta.store_uid,
                schema_version: meta.schema_version,
                last_seq,
                pending_expected_uid,
                pending_expected_schema,
                fence_schema,
                chrome_dirty: c.emit_chrome_summary,
                last_chrome_raw: None,
                last_chrome_dedup: None,
                chrome_watched_ids: BTreeSet::new(),
                chrome_extras: ChromeExtrasState::new(c.emit_chrome_summary),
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
    entries[idx].last_chrome_raw = None;
    entries[idx].last_chrome_dedup = None;
    entries[idx].chrome_dirty = true;
    entries[idx].chrome_extras.reset(true);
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
    impromptu_store::redact_json_uri_passwords_in_place(&mut val);
    Some(tag_value_store_id(val, store_id))
}

async fn flush_chrome_summary(
    cur: &mut SseStoreCursor,
    c: &SseLoopCtx,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> Result<(), ()> {
    if !c.emit_chrome_summary {
        return Ok(());
    }
    let now_ms = impromptu_store::epoch_now_ms();
    cur.chrome_extras.poll_expiries(&cur.store_path, now_ms);
    let need_base = cur.chrome_dirty || cur.last_chrome_raw.is_none();
    let need_extras = cur.chrome_extras.dirty.any();
    if !need_base && !need_extras {
        return Ok(());
    }
    if need_base {
        cur.chrome_dirty = false;
        let Ok((raw, watched)) = compute_chrome_summary_cached(
            &c.cfg,
            &c.read_cache,
            &cur.store_path,
            &cur.store_id,
            &cur.store,
            &c.chrome_viewer,
        )
        .await
        else {
            return Ok(());
        };
        cur.chrome_watched_ids = watched;
        cur.last_chrome_raw = Some(raw);
    }
    if cur.chrome_extras.dirty.any() {
        let req = crate::chrome_summary::ChromeExtrasReq {
            cfg: &c.cfg, store: &cur.store, store_path: &cur.store_path,
            store_id: &cur.store_id, viewer: &c.chrome_viewer, now_ms,
        };
        let initial = cur.last_chrome_dedup.is_none();
        let fut = c.read_cache.chrome_extras.refresh_for_sse(req, &c.rev_hub, &cur.chrome_extras, initial);
        if let Ok(updated) = fut.await {
            cur.chrome_extras = updated;
        }
    }
    let Some(ref raw) = cur.last_chrome_raw else {
        return Ok(());
    };
    let Some((dedup, framed)) =
        splice_chrome_summary_frame(cur.last_seq, raw, &cur.chrome_extras.value)
    else {
        return Ok(());
    };
    if cur.last_chrome_dedup.as_deref() == Some(dedup.as_str()) {
        return Ok(());
    }
    cur.last_chrome_dedup = Some(dedup);
    tx.send(Ok(Event::default().event("chrome_summary").data(framed)))
        .await
        .map_err(|_| ())
}

async fn drain_store_cursor(
    entries: &mut [SseStoreCursor],
    idx: usize,
    hf: Option<&[Handle]>,
    wf: Option<&WatchFilter>,
    track_chrome: bool,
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
        let wf_owned = wf.cloned();
        let need_chrome = track_chrome && !entries[idx].chrome_dirty;
        let need_extras = if track_chrome {
            let d = entries[idx].chrome_extras.dirty;
            ChromeExtrasDirty {
                flywheel: !d.flywheel,
                quota: !d.quota,
                agents: !d.agents,
                diff: !d.diff,
            }
        } else {
            ChromeExtrasDirty::default()
        };
        let watched_owned = if need_chrome || need_extras.flywheel {
            entries[idx].chrome_watched_ids.clone()
        } else {
            BTreeSet::new()
        };
        let extras_watch = if need_extras.any() {
            entries[idx].chrome_extras.watch.clone()
        } else {
            ChromeExtrasWatch::default()
        };
        // Fetch the event batch and `(store_uid, schema_version, head_seq, events_floor_seq)`
        // inside a single repeatable-read snapshot transaction (fail-closed on backend error) so
        // concurrent compaction — including selective mid-range pruning that preserves `since + 1`
        // while advancing `events_floor_seq` — always emits `resync` instead of skipping events.
        let Ok((snap_meta, raw_len, max_ev_seq, chrome_hit, extras_hit, visible_events)) =
            blocking(move || {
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
                let mut chrome_hit = false;
                let mut extras_hit = ChromeExtrasDirty::default();
                let mut rem_extras = need_extras;
                let isolated = if wf_owned.is_some() {
                    s.backend().isolated_edge_kinds()
                } else {
                    Vec::new()
                };
                let visible: Vec<_> = events
                    .into_iter()
                    .filter(|ev| {
                        let task_hit = if (need_chrome && !chrome_hit) || rem_extras.flywheel {
                            !is_tasks_cache_ignorable_event(ev, &watched_owned)
                        } else {
                            false
                        };
                        if need_chrome && task_hit {
                            chrome_hit = true;
                        }
                        if rem_extras.any() {
                            let hit = classify_chrome_extras_event(
                                ev,
                                task_hit,
                                rem_extras,
                                &extras_watch,
                            );
                            if hit.any() {
                                extras_hit.merge(hit);
                                rem_extras.flywheel &= !hit.flywheel;
                                rem_extras.quota &= !hit.quota;
                                rem_extras.agents &= !hit.agents;
                                rem_extras.diff &= !hit.diff;
                            }
                        }
                        wf_owned.as_ref().is_none_or(|f| {
                            f.matches_event_with_backend(s.backend().as_ref(), ev, &isolated)
                        }) && sse_event_visible_to(ev, &s, &viewer_owned)
                    })
                    .collect();
                let sm = impromptu_store::StoreSyncMeta {
                    store_uid: snap.store_uid,
                    schema_version: snap.schema_version,
                    head_seq: snap.seq,
                    events_floor_seq: snap.events_floor_seq,
                };
                Ok((sm, raw_len, max_ev_seq, chrome_hit, extras_hit, visible))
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
        if chrome_hit {
            entries[idx].chrome_dirty = true;
        }
        if extras_hit.any() {
            entries[idx].chrome_extras.dirty.merge(extras_hit);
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

async fn recv_trace_opt(
    rx: &mut Option<broadcast::Receiver<TraceEntry>>,
) -> Result<TraceEntry, broadcast::error::RecvError> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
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
    rev_hub: Arc<crate::rev_table::DomainRevHub>,
    rev_rx: broadcast::Receiver<crate::rev_table::DomainRevDelta>,
    rev_viewer: (String, String),
    trace_rx: Option<broadcast::Receiver<TraceEntry>>,
    trace_filter: SseTraceFilter,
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
    wf: Option<WatchFilter>,
    emit_chrome_summary: bool,
    chrome_viewer: ViewerIdentity,
    cfg: crate::ServerConfig,
    read_cache: Arc<crate::services::UiReadCache>,
    viewer_principal: String,
    watch_scope: crate::hot_reload::UiWatchScope,
    last_fp: crate::hot_reload::UiBuildFingerprint,
    hot_reload: bool,
    poll: Duration,
    hello: serde_json::Value,
    ready: serde_json::Value,
    active_gen: u64,
}

async fn send_rev_frames(frames: Vec<String>, tx: &mpsc::Sender<Result<Event, Infallible>>) -> Result<(), ()> {
    for data in frames { tx.send(Ok(Event::default().event("domain_rev").data(data))).await.map_err(|_| ())?; }
    Ok(())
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
            drain_store_cursor(
                &mut cursors.entries,
                idx,
                c.hf.as_deref(),
                c.wf.as_ref(),
                c.emit_chrome_summary,
                &c.viewer_principal,
                &tx,
            )
            .await?;
            if cursors.entries[idx].dirty.load(Ordering::Acquire) {
                wake.notify_one();
            }
        }
        flush_chrome_summary(&mut cursors.entries[idx], &c, &tx).await?;
    }
    loop {
        tokio::select! {
            _ = c.stop.cancelled() => {
                // Flush upgrade/restart events already queued before shutdown
                // (e.g. POST /api/restart while initial chrome_summary runs)
                // without blocking shutdown on a stalled SSE client.
                loop {
                    match c.upg_ev_rx.try_recv() {
                        Ok((kind, payload)) => {
                            if let Ok(f) = Event::default().event(kind).json_data(&payload) {
                                if tx.try_send(Ok(f)).is_err() {
                                    break;
                                }
                            }
                        }
                        Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                        Err(
                            broadcast::error::TryRecvError::Empty
                            | broadcast::error::TryRecvError::Closed,
                        ) => break,
                    }
                }
                break;
            }
            _ = tx.closed() => break,
            Some(frame) = c.drive_rx.recv() => {
                sse_send(&tx, None, crate::api_ui_drive::UI_DRIVE_SSE_EVENT, &frame).await?;
            }
            rev_ev = c.rev_rx.recv() => match rev_ev {
                Ok(d) => send_rev_frames(crate::rev_table::drain_sse_domain_rev_frames(d, &c.rev_hub, &mut c.rev_rx, c.stores_filter.as_deref(), (&c.rev_viewer.0, &c.rev_viewer.1)), &tx).await?,
                Err(broadcast::error::RecvError::Lagged(_)) => send_rev_frames(crate::rev_table::lagged_sse_domain_rev_frames(&c.rev_hub, c.stores_filter.as_deref(), (&c.rev_viewer.0, &c.rev_viewer.1)), &tx).await?,
                Err(broadcast::error::RecvError::Closed) => break,
            },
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
                        cur.store_path = next.store_path.clone();
                        cur.store = next.store.clone();
                        cur.store_uid = meta.store_uid.clone();
                        cur.schema_version = meta.schema_version;
                        cur.last_seq = meta.head_seq;
                        cur.last_chrome_raw = None;
                        cur.last_chrome_dedup = None;
                        cur.chrome_watched_ids.clear();
                        cur.chrome_dirty = c.emit_chrome_summary;
                        cur.chrome_extras.reset(c.emit_chrome_summary);
                        cur.dirty.store(true, Ordering::Release);
                        let pb_wf = match c.wf.as_ref() {
                            Some(f) if c.emit_chrome_summary && !is_chrome_safe_watch_filter(f) => None,
                            other => other,
                        };
                        (cur.cancel, cur.push_live) = spawn_store_push_bridge(
                            &cur.store,
                            c.hf.as_deref(),
                            pb_wf,
                            Arc::clone(&cur.dirty),
                            wake_cl,
                            &stop_cl,
                        );
                    }
                    let chg = json!({
                        "store_id": c.active_store_id,
                        "store_path": impromptu_store::redact_store_path(&next.store_path),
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
            res = recv_trace_opt(&mut c.trace_rx) => {
                match res {
                    Ok(entry) => {
                        if c.trace_filter.matches(&entry) {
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
                        drain_store_cursor(
                            &mut cursors.entries,
                            idx,
                            c.hf.as_deref(),
                            c.wf.as_ref(),
                            c.emit_chrome_summary,
                            &c.viewer_principal,
                            &tx,
                        )
                        .await?;
                        if cursors.entries[idx].dirty.load(Ordering::Acquire) {
                            wake.notify_one();
                        }
                    }
                    flush_chrome_summary(&mut cursors.entries[idx], &c, &tx).await?;
                }
            }
            _ = tokio::time::sleep(sse_fallback_poll(&cursors.entries, c.poll)) => {
                for idx in 0..cursors.entries.len() {
                    cursors.entries[idx].dirty.store(false, Ordering::Release);
                    drain_store_cursor(
                        &mut cursors.entries,
                        idx,
                        c.hf.as_deref(),
                        c.wf.as_ref(),
                        c.emit_chrome_summary,
                        &c.viewer_principal,
                        &tx,
                    )
                    .await?;
                    if cursors.entries[idx].dirty.load(Ordering::Acquire) {
                        wake.notify_one();
                    }
                    flush_chrome_summary(&mut cursors.entries[idx], &c, &tx).await?;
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
    auth: Option<axum::Extension<crate::auth::AuthContext>>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let vp = crate::rev_table::resolve_viewer_principal(&state.cfg, &headers, auth.as_ref().map(|e| &e.0));
    let rev_viewer = (vp.clone(), crate::rev_table::viewer_principal_hash(&vp));
    let hf = parse_sse_handles(&q)?;
    let wf = parse_sse_watch_filter(&q)?;
    let emit_chrome_summary = match q.get("chrome_summary").map(|s| s.trim()) {
        None | Some("") => hf.is_none() && wf.is_none(),
        Some("1" | "true" | "TRUE") => true,
        Some("0" | "false" | "FALSE") => false,
        Some(other) => {
            return Err(ApiErr::bad(format!("invalid chrome_summary '{other}'")));
        }
    };
    let chrome_viewer = ViewerIdentity::from_request(&state.cfg, &headers);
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
    let trace_filter_opt = parse_sse_trace_filter(&q)?;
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
    let (trace_rx, trace_filter) = if let Some(tf) = trace_filter_opt {
        let rx = state.trace_events.subscribe();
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
        (Some(rx), tf)
    } else {
        (None, SseTraceFilter::default())
    };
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
        rev_hub: Arc::clone(&state.rev_hub),
        rev_rx: state.rev_hub.subscribe(),
        rev_viewer,
        trace_rx,
        trace_filter,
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
        wf,
        emit_chrome_summary,
        chrome_viewer,
        cfg: state.cfg.clone(),
        read_cache: Arc::clone(&state.read_cache),
        viewer_principal: sse_principal,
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
            if let Some(sid) = map
                .get("session_id")
                .and_then(Value::as_str)
                .and_then(|s| validate_identifier("session", s.trim()).ok())
            {
                out.insert("session_id".to_string(), Value::String(sid));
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
        let cursor = mk_test_cursor("default", &store, 0);
        let mut entries = vec![cursor];
        drain_store_cursor(&mut entries, 0, None, None, false, "human:owner", &tx).await.unwrap();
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
        let cursor = mk_test_cursor("default", &store, 0);
        let mut entries = vec![cursor];
        let filter = vec![Handle::parse("agent:someone-else").unwrap()];
        drain_store_cursor(&mut entries, 0, Some(&filter), None, false, "human:owner", &tx)
            .await
            .unwrap();
        drop(tx);

        let resp = Sse::new(ReceiverStream::new(rx)).into_response();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let wire = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(wire.is_empty(), "expected no SSE events for unmatched filter, got: {wire}");
        assert!(entries[0].last_seq >= 1);
    }

    fn mk_test_cursor(store_id: &str, store: &Store, last_seq: u64) -> SseStoreCursor {
        let meta = store.sync_meta().unwrap();
        let store_path = store.path().map(PathBuf::from).unwrap_or_default();
        SseStoreCursor {
            store_id: store_id.into(),
            store_path,
            store: store.clone(),
            store_uid: meta.store_uid,
            schema_version: meta.schema_version,
            last_seq,
            pending_expected_uid: None,
            pending_expected_schema: None,
            fence_schema: false,
            chrome_dirty: false,
            chrome_extras: ChromeExtrasState::new(false),
            last_chrome_raw: None,
            last_chrome_dedup: None,
            chrome_watched_ids: BTreeSet::new(),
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
        drain_store_cursor(&mut entries, 0, None, None, false, "human:owner", &tx).await.unwrap();
        drain_store_cursor(&mut entries, 1, None, None, false, "human:owner", &tx).await.unwrap();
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
        drain_store_cursor(&mut entries, 0, None, None, false, "human:owner", &tx).await.unwrap();
        drain_store_cursor(&mut entries, 1, None, None, false, "human:owner", &tx).await.unwrap();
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
                drain_store_cursor(&mut entries, 0, None, None, false, viewer, &tx).await.unwrap();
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
            store_path: PathBuf::new(),
            store,
            store_uid: "u".to_string(),
            schema_version: 2,
            last_seq: 0,
            pending_expected_uid: None,
            pending_expected_schema: None,
            fence_schema: false,
            chrome_dirty: false,
            chrome_extras: ChromeExtrasState::new(false),
            last_chrome_raw: None,
            last_chrome_dedup: None,
            chrome_watched_ids: BTreeSet::new(),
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

    #[tokio::test]
    async fn sse_watch_filter_and_chrome_summary_skip_heartbeats_advance_cursor_and_push_deltas() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sse_chrome.db");
        let store = open_store_path(&db).unwrap();
        let cfg = ServerConfig::new(&db);
        let read_cache = UiReadCache::new();
        let viewer = ViewerIdentity::from_request(&cfg, &HeaderMap::new());

        // 1. Fail-closed `parse_sse_watch_filter` rejects control chars; valid filter parses cleanly.
        let mut bad_q = HashMap::new();
        bad_q.insert("exclude_prefixes".into(), "agent:\nboom".into());
        assert!(parse_sse_watch_filter(&bad_q).is_err());
        let mut good_q = HashMap::new();
        good_q.insert("exclude_prefixes".into(), "agent:".into());
        good_q.insert("exclude_tags".into(), "heartbeat".into());
        let wf = parse_sse_watch_filter(&good_q).ok().unwrap().unwrap();
        // Neither `exclude_prefixes=agent:` (hides `agent:*` `waiting:human`) nor any non-empty
        // `exclude_tags` (can suppress a co-tagged task/approval/message) is chrome-safe; only
        // strictly non-chrome prefix exclusions (`blob:`, `lock-`) stay on the filtered bridge.
        assert!(!is_chrome_safe_watch_filter(&wf));
        let agent_only = WatchFilter {
            exclude_prefixes: vec!["agent:".into()],
            ..WatchFilter::default()
        }
        .normalized()
        .unwrap();
        assert!(!is_chrome_safe_watch_filter(&agent_only));
        let tag_only = WatchFilter {
            exclude_tags: vec!["heartbeat".into()],
            ..WatchFilter::default()
        }
        .normalized()
        .unwrap();
        assert!(!is_chrome_safe_watch_filter(&tag_only));
        let blob_only = WatchFilter {
            exclude_prefixes: vec!["blob:".into()],
            ..WatchFilter::default()
        }
        .normalized()
        .unwrap();
        assert!(is_chrome_safe_watch_filter(&blob_only));
        let narrow = WatchFilter {
            include_prefixes: vec!["msg:".into()],
            ..WatchFilter::default()
        }
        .normalized()
        .unwrap();
        assert!(!is_chrome_safe_watch_filter(&narrow));

        // 2. Initial `chrome_summary` starts at all zeros and stays untouched across 20 `agent:*` heartbeat commits.
        let (raw0, _) =
            compute_chrome_summary_cached(&cfg, &read_cache, &db, "default", &store, &viewer)
                .await
                .ok()
                .unwrap();
        let v0: Value = serde_json::from_slice(&raw0).unwrap();
        assert_eq!(v0["waiting_count"], 0);
        assert_eq!(v0["open_approvals"], 0);
        assert_eq!(v0["active_tasks"], 0);

        let mut entries = vec![mk_test_cursor("default", &store, 0)];
        entries[0].last_chrome_raw = Some(raw0.clone());
        let (tx, rx) = mpsc::channel(64);

        for i in 0..20u64 {
            let aid = format!("agent:w{}", i % 4);
            store
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(aid.clone()),
                        tags: vec!["agent".into(), "heartbeat".into()],
                        owner: aid,
                        body: json!({"beat": i}),
                    }],
                )
                .unwrap();
        }
        let head_after_beats = store.sync_meta().unwrap().head_seq;
        assert_eq!(head_after_beats, 20);
        drain_store_cursor(&mut entries, 0, None, Some(&wf), true, "human:owner", &tx)
            .await
            .unwrap();
        assert_eq!(
            entries[0].last_seq, head_after_beats,
            "filtered-out heartbeats must still advance cursor without looping"
        );
        assert!(
            !entries[0].chrome_dirty,
            "agent:* heartbeats must NOT mark chrome_summary dirty"
        );

        // 3. Committing an active waiting task + pending approval delivers the unfiltered event & updates `chrome_summary`.
        store
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("task:t-1".into()),
                        tags: vec![
                            "task".into(),
                            "status:in_progress".into(),
                            "priority:0".into(),
                            impromptu_swarm::WaitTarget::parse("human:owner").unwrap().to_tag(),
                        ],
                        owner: "human:owner".into(),
                        body: json!({"title": "Step 2 lock-in", "status": "in_progress", "priority": 0}),
                    },
                    CommitOp::PutNode {
                        id: Some("inbox:appr-1".into()),
                        tags: vec![
                            impromptu_services::inbox::INBOX_NODE_KIND.into(),
                            "status:pending".into(),
                        ],
                        owner: "human:owner".into(),
                        body: json!({
                            "kind": impromptu_services::inbox::INBOX_KIND_TOOL_ACCESS_REQUEST,
                            "status": "pending",
                            "title": "Approve tool",
                        }),
                    },
                ],
            )
            .unwrap();
        drain_store_cursor(&mut entries, 0, None, Some(&wf), true, "human:owner", &tx)
            .await
            .unwrap();
        assert!(entries[0].chrome_dirty, "task/waiting/approval commit must mark chrome_summary dirty");
        let (raw1, _) =
            compute_chrome_summary_cached(&cfg, &read_cache, &db, "default", &store, &viewer)
                .await
                .ok()
                .unwrap();
        assert_ne!(raw0, raw1);
        let v1: Value = serde_json::from_slice(&raw1).unwrap();
        assert_eq!(v1["active_tasks"], 1);
        assert_eq!(v1["waiting_count"], 1);
        assert_eq!(v1["waiting_for_me_count"], 1);
        assert_eq!(v1["open_approvals"], 1);
        assert_eq!(v1["tasks"]["active_count"], 1);
        assert_eq!(v1["tasks"]["pending_tool_access_count"], 1);

        drop(tx);
        let wire = String::from_utf8(
            to_bytes(Sse::new(ReceiverStream::new(rx)).into_response().into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(!wire.contains("\"target\":\"agent:"), "filtered agent:* commits must never cross SSE: {wire}");
        assert!(wire.contains("\"target\":\"task:t-1\""), "unfiltered task commit must cross SSE: {wire}");

        // 4. Reconnecting from a pre-heartbeat seq skips all 20 filtered commits and delivers the exact post-heartbeat task!
        let mut reconn = vec![mk_test_cursor("default", &store, 5)];
        let (tx2, rx2) = mpsc::channel(64);
        drain_store_cursor(&mut reconn, 0, None, Some(&wf), false, "human:owner", &tx2)
            .await
            .unwrap();
        assert_eq!(reconn[0].last_seq, store.sync_meta().unwrap().head_seq);
        drop(tx2);
        let wire2 = String::from_utf8(
            to_bytes(Sse::new(ReceiverStream::new(rx2)).into_response().into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(!wire2.contains("\"target\":\"agent:"));
        assert!(wire2.contains("\"target\":\"task:t-1\""));
    }
}
