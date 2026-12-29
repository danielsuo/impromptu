//! Domain-agnostic bounded `events_page` and batched `incoming_trees` sync
//! queries served through `POST /api/v1/query` with 6-part weak `ETag`/`304`,
//! `SessionReadPolicy` ACL enforcement, and opt-in gzip response compression.

use crate::auth::AuthContext;
use crate::config::ApiError;
use crate::etag::{
    compute_viewer_tag, if_none_match_matches, json_bytes_response_maybe_gzip, stamp_etag_headers,
    stamp_rev_epoch_header, stamp_sync_headers,
};
use crate::handlers::{
    build_scoped_etag, effective_read_authorizer, not_modified_with_epoch, project_node_body,
    QueryRequest, ReadProjectionOpts, DEFAULT_TREE_MAX_NODES, MAX_TREE_MAX_NODES,
};
use crate::rev_index::{collect_incoming_descendant_ids, RevScope, RevSource};
use crate::scopes::{
    check_scoped_store_live, map_scoped_store_err, retain_events_in_scope, ScopedReadCtx,
};
use crate::server::{run_blocking, AppState};
use crate::sse::{classify_resync_reason, ResyncReason, SseHub};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use impromptu_core::rpc::RpcErrorCode;
use impromptu_core::state::{
    sha256_hex_json, validate_edge_kind, validate_id, IncomingTreeQuery, IncomingTreeResult,
    StoreBackend, StoreEvent, StoreRead, StoreReadResult, StoreSyncMeta, TagExclusion,
    MAX_EVENT_QUERY_KINDS,
};
use impromptu_store::{SessionReadPolicy, Store};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// Default visible event count limit for `QueryRequest::EventsPage`.
pub const DEFAULT_EVENTS_PAGE_LIMIT: usize = 200;
/// Maximum visible event count limit for `QueryRequest::EventsPage`.
pub const MAX_EVENTS_PAGE_LIMIT: usize = 500;
/// Maximum raw events scanned per `QueryRequest::EventsPage` call.
pub const MAX_EVENTS_PAGE_SCAN_EVENTS: usize = 10_000;
/// Default and maximum raw JSON byte budget (`512 KiB`) for `events_page` and
/// `incoming_trees`.
pub const DEFAULT_QUERY_SYNC_MAX_BYTES: usize = 512 * 1024;
/// Maximum raw JSON byte budget (`512 KiB`) for `events_page` and
/// `incoming_trees`.
pub const MAX_QUERY_SYNC_MAX_BYTES: usize = 512 * 1024;
/// Hard safety ceiling (`1 MiB`) when a single visible event or tree alone
/// exceeds `max_bytes`.
const HARD_SINGLE_ITEM_CAP_BYTES: usize = 1024 * 1024;
/// Maximum raw events fetched per backend snapshot batch during `events_page`.
const EVENTS_PAGE_RAW_BATCH_CAP: usize = 256;

/// Maximum deduplicated or raw `root_ids` accepted by
/// `QueryRequest::IncomingTrees`.
pub const MAX_INCOMING_TREES_ROOTS: usize = 50;
/// Default per-root item limit for `QueryRequest::IncomingTrees`.
pub const DEFAULT_INCOMING_TREES_LIMIT: usize = 100;
/// Maximum per-root item limit for `QueryRequest::IncomingTrees`.
pub const MAX_INCOMING_TREES_LIMIT: usize = 100;

fn is_false(b: &bool) -> bool {
    !*b
}

/// Request payload for `QueryRequest::EventsPage` on `POST /api/v1/query`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventsPageQuery {
    /// Exclusive lower bound (`seq > since_seq`).
    pub since_seq: u64,
    /// Optional expected server `rev_epoch` fence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rev_epoch: Option<String>,
    /// Optional expected server `acl_epoch` fence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acl_epoch: Option<u64>,
    /// Optional exact event-kind filter (empty matches all kinds).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// Maximum visible events to return (default `200`, max `500`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Raw JSON byte budget (default and max `512 KiB`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
}

/// Response payload inside `{ "result": ... }` for `QueryRequest::EventsPage`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventsPageResult {
    pub store_uid: String,
    pub schema_version: u64,
    pub rev_epoch: String,
    pub acl_epoch: u64,
    pub since_seq: u64,
    pub head_seq: u64,
    pub events_floor_seq: u64,
    pub next_since: u64,
    pub has_more: bool,
    pub truncated: bool,
    pub resync_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resync_reason: Option<String>,
    pub events: Vec<StoreEvent>,
}

/// Request payload for batched `QueryRequest::IncomingTrees` on
/// `POST /api/v1/query`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IncomingTreesQuery {
    /// Root node IDs (`1..=50`; trimmed and deduplicated preserving first-seen
    /// order).
    pub root_ids: Vec<String>,
    /// Shared incoming edge-kind filter.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub edge_kinds: Vec<String>,
    /// Shared tag exclusion predicate.
    pub exclusion: TagExclusion,
    /// Optional shared cursor timestamp bound.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_ts: Option<i64>,
    /// Optional shared cursor ID tie-breaker (requires `before_ts`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_id: Option<String>,
    /// Shared per-root item limit (`1..=100`, default `100`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Shared per-root traversal ceiling (`1..=10_000`, default `2_000`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_nodes: Option<usize>,
    /// Include `node_tag_index` entries for each returned tree.
    #[serde(skip_serializing_if = "is_false")]
    pub include_tag_entries: bool,
    /// Raw JSON byte budget for the batch response (default and max `512 KiB`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
}

/// One returned tree item inside [`IncomingTreesResult::trees`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncomingTreesEntry {
    pub root_id: String,
    pub result: IncomingTreeResult,
    pub etag: String,
    pub body_truncated: bool,
}

/// Response payload inside `{ "result": ... }` for
/// `QueryRequest::IncomingTrees`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncomingTreesResult {
    pub store_uid: String,
    pub schema_version: u64,
    pub rev_epoch: String,
    pub acl_epoch: u64,
    pub head_seq: u64,
    pub trees: Vec<IncomingTreesEntry>,
    #[serde(default)]
    pub missing: Vec<String>,
    pub has_more: bool,
    pub truncated: bool,
    #[serde(default)]
    pub remaining_root_ids: Vec<String>,
}

pub(crate) fn validate_and_normalize_events_page(
    query: &mut EventsPageQuery,
) -> Result<(usize, usize), ApiError> {
    if let Some(ref raw_epoch) = query.rev_epoch {
        let trimmed = raw_epoch.trim();
        if trimmed.is_empty() {
            return Err(ApiError::bad_request("rev_epoch must not be empty"));
        }
        query.rev_epoch = Some(trimmed.to_string());
    }
    if query.kinds.len() > MAX_EVENT_QUERY_KINDS {
        return Err(ApiError::bad_request(format!(
            "kinds exceeds maximum {MAX_EVENT_QUERY_KINDS} entries"
        )));
    }
    if !query.kinds.is_empty() {
        let mut set = BTreeSet::new();
        for raw in &query.kinds {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
                return Err(ApiError::bad_request(
                    "kinds entries must be non-empty without control characters",
                ));
            }
            set.insert(trimmed.to_string());
        }
        query.kinds = set.into_iter().collect();
    }
    let limit = match query.limit {
        Some(0) => return Err(ApiError::bad_request("limit must be >= 1")),
        Some(n) => n.min(MAX_EVENTS_PAGE_LIMIT),
        None => DEFAULT_EVENTS_PAGE_LIMIT,
    };
    query.limit = Some(limit);

    let max_bytes = match query.max_bytes {
        Some(0) => return Err(ApiError::bad_request("max_bytes must be >= 1")),
        Some(n) => n.min(MAX_QUERY_SYNC_MAX_BYTES),
        None => DEFAULT_QUERY_SYNC_MAX_BYTES,
    };
    query.max_bytes = Some(max_bytes);
    Ok((limit, max_bytes))
}

pub(crate) fn validate_and_normalize_incoming_trees(
    query: &mut IncomingTreesQuery,
    opts: &ReadProjectionOpts,
) -> Result<usize, ApiError> {
    opts.validate()?;
    if query.root_ids.is_empty() || query.root_ids.len() > MAX_INCOMING_TREES_ROOTS {
        return Err(ApiError::bad_request(format!(
            "root_ids count must be in 1..={MAX_INCOMING_TREES_ROOTS}"
        )));
    }
    let mut seen = HashSet::with_capacity(query.root_ids.len());
    let mut deduped = Vec::with_capacity(query.root_ids.len());
    for raw in &query.root_ids {
        let clean = validate_id("root_id", raw)
            .map_err(ApiError::bad_request)?
            .to_string();
        if seen.insert(clean.clone()) {
            deduped.push(clean);
        }
    }
    query.root_ids = deduped;

    for raw_kind in &query.edge_kinds {
        validate_edge_kind(Some(raw_kind)).map_err(ApiError::bad_request)?;
    }
    query.exclusion.normalized().map_err(ApiError::bad_request)?;
    let before_id = query
        .before_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if query.before_ts.is_none() && before_id.is_some() {
        return Err(ApiError::bad_request("before_id requires before_ts"));
    }
    query.before_id = before_id;

    let limit = match query.limit {
        Some(n) if n == 0 || n > MAX_INCOMING_TREES_LIMIT => {
            return Err(ApiError::bad_request(format!(
                "limit must be in 1..={MAX_INCOMING_TREES_LIMIT}"
            )));
        }
        Some(n) => n,
        None => DEFAULT_INCOMING_TREES_LIMIT,
    };
    query.limit = Some(limit);

    let max_nodes = query
        .max_nodes
        .unwrap_or(DEFAULT_TREE_MAX_NODES)
        .clamp(1, MAX_TREE_MAX_NODES);
    query.max_nodes = Some(max_nodes);

    let max_bytes = match query.max_bytes {
        Some(0) => return Err(ApiError::bad_request("max_bytes must be >= 1")),
        Some(n) => n.min(MAX_QUERY_SYNC_MAX_BYTES),
        None => DEFAULT_QUERY_SYNC_MAX_BYTES,
    };
    query.max_bytes = Some(max_bytes);
    Ok(max_bytes)
}

fn classify_events_page_resync(
    meta: &StoreSyncMeta,
    query: &EventsPageQuery,
    server_rev_epoch: &str,
    current_acl_epoch: u64,
    max_gap: u64,
) -> Option<&'static str> {
    if query
        .rev_epoch
        .as_deref()
        .is_some_and(|expected| expected != server_rev_epoch)
    {
        return Some("rev_epoch_changed");
    }
    if query
        .acl_epoch
        .is_some_and(|expected| expected != current_acl_epoch)
    {
        return Some("acl_changed");
    }
    match classify_resync_reason(meta, query.since_seq, None, None, max_gap) {
        Some(ResyncReason::CursorAhead) => Some("cursor_ahead"),
        Some(ResyncReason::GapExceeded) if query.since_seq < meta.events_floor_seq => {
            Some("compacted")
        }
        Some(ResyncReason::GapExceeded) => Some("gap_exceeded"),
        Some(other) => Some(other.as_str()),
        None => None,
    }
}

fn read_snapshot_events_batch(
    backend: &dyn StoreBackend,
    since_seq: u64,
    limit: usize,
) -> Result<(StoreSyncMeta, Vec<StoreEvent>), ApiError> {
    let req = StoreRead::Snapshot {
        reads: vec![
            StoreRead::SyncMeta,
            StoreRead::EventsSince {
                since_seq,
                limit: Some(limit),
            },
        ],
    };
    match backend.read(req).map_err(|_| ApiError::internal())? {
        StoreReadResult::Snapshot(snap) => {
            let mut iter = snap.results.into_iter();
            let meta = match iter.next() {
                Some(StoreReadResult::SyncMeta(m)) => m,
                _ => StoreSyncMeta {
                    store_uid: snap.store_uid,
                    schema_version: snap.schema_version,
                    head_seq: snap.seq,
                    events_floor_seq: snap.events_floor_seq,
                },
            };
            let events = match iter.next() {
                Some(StoreReadResult::Events(evs)) => evs,
                _ => return Err(ApiError::internal()),
            };
            Ok((meta, events))
        }
        _ => Err(ApiError::internal()),
    }
}

fn encode_result_envelope<T: Serialize>(result: &T) -> Result<Vec<u8>, ApiError> {
    serde_json::to_vec(&json!({ "result": result })).map_err(|_| ApiError::internal())
}

fn build_events_page_resync(
    meta: &StoreSyncMeta,
    rev_epoch: &str,
    acl_epoch: u64,
    since_seq: u64,
    reason: &'static str,
) -> EventsPageResult {
    EventsPageResult {
        store_uid: meta.store_uid.clone(),
        schema_version: meta.schema_version,
        rev_epoch: rev_epoch.to_string(),
        acl_epoch,
        since_seq,
        head_seq: meta.head_seq,
        events_floor_seq: meta.events_floor_seq,
        next_since: meta.head_seq,
        has_more: false,
        truncated: false,
        resync_required: true,
        resync_reason: Some(reason.to_string()),
        events: Vec::new(),
    }
}

fn cap_oversized_single_event(ev: &mut StoreEvent) {
    let payload_len = serde_json::to_vec(&ev.payload).map_or(usize::MAX, |b| b.len());
    ev.payload = json!({
        "body_truncated": true,
        "payload_bytes": payload_len,
    });
}

fn finalize_events_page_bytes(
    mut page: EventsPageResult,
    max_bytes: usize,
) -> Result<Vec<u8>, ApiError> {
    let since_seq = page.since_seq;
    loop {
        let bytes = encode_result_envelope(&page)?;
        if bytes.len() <= max_bytes {
            return Ok(bytes);
        }
        if page.events.len() <= 1 {
            let needs_hard_cap = bytes.len() > HARD_SINGLE_ITEM_CAP_BYTES;
            if needs_hard_cap {
                if let Some(ev) = page.events.first_mut() {
                    cap_oversized_single_event(ev);
                }
            }
            if !page.truncated || needs_hard_cap {
                page.truncated = true;
                return encode_result_envelope(&page);
            }
            return Ok(bytes);
        }
        page.events.pop();
        page.has_more = true;
        page.truncated = true;
        page.next_since = page.events.last().map_or(since_seq, |e| e.seq);
    }
}

struct EventsPageScanOutcome {
    meta: StoreSyncMeta,
    acl_epoch: u64,
    events: Vec<StoreEvent>,
    next_since: u64,
    has_more: bool,
    truncated: bool,
    resync_reason: Option<&'static str>,
}

struct EventsPageScanConfig<'a> {
    meta: &'a StoreSyncMeta,
    query: &'a EventsPageQuery,
    rev_epoch: &'a str,
    pre_acl_epoch: u64,
    limit: usize,
    max_bytes: usize,
    max_scan_events: usize,
    scoped_store: Option<&'a Store>,
}

fn scan_events_page_window(
    backend: &dyn StoreBackend,
    policy: &SessionReadPolicy,
    sse_hub: &SseHub,
    cfg: &EventsPageScanConfig<'_>,
) -> Result<EventsPageScanOutcome, ApiError> {
    let meta = cfg.meta;
    let query = cfg.query;
    let rev_epoch = cfg.rev_epoch;
    let pre_acl_epoch = cfg.pre_acl_epoch;
    let limit = cfg.limit;
    let max_bytes = cfg.max_bytes;
    let max_scan_events = cfg.max_scan_events;
    let envelope_overhead = encode_result_envelope(&EventsPageResult {
        store_uid: meta.store_uid.clone(),
        schema_version: meta.schema_version,
        rev_epoch: rev_epoch.to_string(),
        acl_epoch: pre_acl_epoch,
        since_seq: query.since_seq,
        head_seq: meta.head_seq,
        events_floor_seq: meta.events_floor_seq,
        next_since: meta.head_seq,
        has_more: true,
        truncated: true,
        resync_required: false,
        resync_reason: None,
        events: Vec::new(),
    })?
    .len();

    let mut cur_since = query.since_seq;
    let mut scanned_raw = 0usize;
    let mut selected: Vec<StoreEvent> = Vec::new();
    let mut est_bytes = envelope_overhead;
    let mut has_more = false;
    let mut truncated = false;
    let mut next_since = query.since_seq;
    let mut cache: HashMap<String, bool> = HashMap::new();

    while cur_since < meta.head_seq {
        let rem_scan = max_scan_events.saturating_sub(scanned_raw);
        if rem_scan == 0 {
            has_more = true;
            next_since = cur_since;
            break;
        }
        let batch_lim = rem_scan.min(EVENTS_PAGE_RAW_BATCH_CAP);
        let (snap_meta, mut raw_events) =
            read_snapshot_events_batch(backend, cur_since, batch_lim)?;
        if snap_meta.store_uid != meta.store_uid {
            return Ok(EventsPageScanOutcome {
                meta: snap_meta,
                acl_epoch: sse_hub.acl_epoch(),
                events: Vec::new(),
                next_since: 0,
                has_more: false,
                truncated: false,
                resync_reason: Some("store_changed"),
            });
        }
        if snap_meta.schema_version != meta.schema_version {
            return Ok(EventsPageScanOutcome {
                meta: snap_meta,
                acl_epoch: sse_hub.acl_epoch(),
                events: Vec::new(),
                next_since: 0,
                has_more: false,
                truncated: false,
                resync_reason: Some("schema_changed"),
            });
        }
        if cur_since < snap_meta.events_floor_seq {
            return Ok(EventsPageScanOutcome {
                meta: snap_meta,
                acl_epoch: sse_hub.acl_epoch(),
                events: Vec::new(),
                next_since: 0,
                has_more: false,
                truncated: false,
                resync_reason: Some("compacted"),
            });
        }

        let raw_fetched = raw_events.len();
        raw_events.retain(|ev| ev.seq <= meta.head_seq);
        let Some(chunk_last_seq) = raw_events.last().map(|ev| ev.seq) else {
            next_since = meta.head_seq;
            has_more = false;
            break;
        };
        let chunk_exhausted = raw_fetched < batch_lim || chunk_last_seq >= meta.head_seq;
        scanned_raw = scanned_raw.saturating_add(raw_events.len());

        let mut acl_seqs = Vec::new();
        for ev in &raw_events {
            if policy.observe_event(ev) {
                acl_seqs.push(ev.seq);
            }
        }
        if !acl_seqs.is_empty() {
            if let Some(scoped) = cfg.scoped_store {
                check_scoped_store_live(scoped)?;
            }
            sse_hub.record_acl_events(&acl_seqs);
            return Ok(EventsPageScanOutcome {
                meta: meta.clone(),
                acl_epoch: sse_hub.acl_epoch(),
                events: Vec::new(),
                next_since: meta.head_seq,
                has_more: false,
                truncated: false,
                resync_reason: Some("acl_changed"),
            });
        }

        let matched: Vec<bool> = raw_events
            .iter()
            .map(|ev| query.kinds.is_empty() || query.kinds.iter().any(|k| k == &ev.kind))
            .collect();
        let mut visible = policy
            .filter_watch_events(backend, raw_events, &matched, &mut cache)
            .map_err(ApiError::from_rpc_error)?;
        if let Some(scoped) = cfg.scoped_store {
            retain_events_in_scope(scoped, &mut visible)?;
        }

        let mut stopped_mid_chunk = false;
        let visible_len = visible.len();
        for (idx, ev) in visible.into_iter().enumerate() {
            if selected.len() >= limit {
                has_more = true;
                next_since = selected.last().map_or(cur_since, |e| e.seq);
                stopped_mid_chunk = true;
                break;
            }
            let ev_bytes = serde_json::to_vec(&ev)
                .map_err(|_| ApiError::internal())?
                .len()
                .saturating_add(1);
            if !selected.is_empty() && est_bytes.saturating_add(ev_bytes) > max_bytes {
                has_more = true;
                truncated = true;
                next_since = selected.last().map_or(cur_since, |e| e.seq);
                stopped_mid_chunk = true;
                break;
            }
            if selected.is_empty() && est_bytes.saturating_add(ev_bytes) > max_bytes {
                let ev_seq = ev.seq;
                selected.push(ev);
                truncated = true;
                let more_in_chunk = idx + 1 < visible_len;
                has_more = more_in_chunk || !chunk_exhausted;
                next_since = if has_more { ev_seq } else { meta.head_seq };
                stopped_mid_chunk = true;
                break;
            }
            est_bytes = est_bytes.saturating_add(ev_bytes);
            selected.push(ev);
        }

        if stopped_mid_chunk {
            break;
        }
        cur_since = chunk_last_seq;
        if chunk_exhausted {
            next_since = meta.head_seq;
            has_more = false;
            break;
        }
        if selected.len() >= limit {
            next_since = cur_since;
            has_more = true;
            break;
        }
        next_since = cur_since;
    }

    Ok(EventsPageScanOutcome {
        meta: meta.clone(),
        acl_epoch: sse_hub.acl_epoch(),
        events: selected,
        next_since,
        has_more,
        truncated,
        resync_reason: None,
    })
}

/// Executes `QueryRequest::EventsPage` for `POST /api/v1/query`.
pub(crate) async fn handle_events_page(
    state: &AppState,
    auth: &AuthContext,
    headers: &HeaderMap,
    mut query: EventsPageQuery,
) -> Result<Response, ApiError> {
    let (limit, max_bytes) = validate_and_normalize_events_page(&mut query)?;
    let req = QueryRequest::EventsPage {
        query: query.clone(),
    };
    let authz = effective_read_authorizer(state, auth);
    let _ = state.sse_hub.catchup(&state.store, authz.as_ref()).await;
    let req_hash =
        sha256_hex_json(&serde_json::to_value(&req).map_err(|_| ApiError::internal())?);
    let policy = auth.session.read_policy();
    let store = state.store.clone();
    let scoped_store = auth.scoped_store.clone();
    let sse_hub = Arc::clone(&state.sse_hub);
    let viewer = compute_viewer_tag(&auth.identity);
    let rev_epoch = state.rev_epoch.clone();
    let max_gap = state.config.sse_max_gap;
    let inm_headers = headers.clone();

    let (meta, etag, raw_bytes) = run_blocking(move || {
        let backend = store.backend().as_ref();
        if let Some(ref scoped) = scoped_store {
            check_scoped_store_live(scoped)?;
        }
        let meta = store.sync_meta().map_err(|_| ApiError::internal())?;
        let (pre_scope, pre_acl_epoch) = sse_hub.query_scope(&req, None, &meta);
        let pre_etag = build_scoped_etag(
            "query",
            &rev_epoch,
            &meta,
            &viewer,
            pre_acl_epoch,
            pre_scope,
            &[
                ("op", "query"),
                ("src", pre_scope.source.as_str()),
                ("req", &req_hash),
            ],
        );
        if if_none_match_matches(&inm_headers, &pre_etag) {
            return Ok((meta, pre_etag, None));
        }

        if let Some(reason) =
            classify_events_page_resync(&meta, &query, &rev_epoch, pre_acl_epoch, max_gap)
        {
            let resync =
                build_events_page_resync(&meta, &rev_epoch, pre_acl_epoch, query.since_seq, reason);
            let bytes = encode_result_envelope(&resync)?;
            return Ok((meta, pre_etag, Some(bytes)));
        }

        if query.since_seq == meta.head_seq {
            let empty_page = EventsPageResult {
                store_uid: meta.store_uid.clone(),
                schema_version: meta.schema_version,
                rev_epoch: rev_epoch.clone(),
                acl_epoch: pre_acl_epoch,
                since_seq: query.since_seq,
                head_seq: meta.head_seq,
                events_floor_seq: meta.events_floor_seq,
                next_since: meta.head_seq,
                has_more: false,
                truncated: false,
                resync_required: false,
                resync_reason: None,
                events: Vec::new(),
            };
            let bytes = encode_result_envelope(&empty_page)?;
            return Ok((meta, pre_etag, Some(bytes)));
        }

        let scan = scan_events_page_window(
            backend,
            &policy,
            &sse_hub,
            &EventsPageScanConfig {
                meta: &meta,
                query: &query,
                rev_epoch: &rev_epoch,
                pre_acl_epoch,
                limit,
                max_bytes,
                max_scan_events: MAX_EVENTS_PAGE_SCAN_EVENTS,
                scoped_store: scoped_store.as_ref(),
            },
        )?;
        if let Some(reason) = scan.resync_reason {
            let resync = build_events_page_resync(
                &scan.meta,
                &rev_epoch,
                scan.acl_epoch,
                query.since_seq,
                reason,
            );
            let final_etag = build_events_page_etag(
                &sse_hub,
                &req,
                &rev_epoch,
                &scan.meta,
                &viewer,
                &req_hash,
            );
            return Ok((scan.meta, final_etag, Some(encode_result_envelope(&resync)?)));
        }
        if scan.acl_epoch != pre_acl_epoch {
            let resync = build_events_page_resync(
                &meta,
                &rev_epoch,
                scan.acl_epoch,
                query.since_seq,
                "acl_changed",
            );
            let final_etag = build_scoped_etag(
                "query",
                &rev_epoch,
                &meta,
                &viewer,
                scan.acl_epoch,
                pre_scope,
                &[
                    ("op", "query"),
                    ("src", pre_scope.source.as_str()),
                    ("req", &req_hash),
                ],
            );
            return Ok((meta, final_etag, Some(encode_result_envelope(&resync)?)));
        }

        let page = EventsPageResult {
            store_uid: meta.store_uid.clone(),
            schema_version: meta.schema_version,
            rev_epoch: rev_epoch.clone(),
            acl_epoch: pre_acl_epoch,
            since_seq: query.since_seq,
            head_seq: meta.head_seq,
            events_floor_seq: meta.events_floor_seq,
            next_since: scan.next_since,
            has_more: scan.has_more,
            truncated: scan.truncated,
            resync_required: false,
            resync_reason: None,
            events: scan.events,
        };
        let bytes = finalize_events_page_bytes(page, max_bytes)?;
        Ok((meta, pre_etag, Some(bytes)))
    })
    .await?;

    match raw_bytes {
        None => Ok(not_modified_with_epoch(&etag, &meta, &state.rev_epoch)),
        Some(bytes) => {
            let mut resp = json_bytes_response_maybe_gzip(headers, StatusCode::OK, bytes);
            stamp_etag_headers(&mut resp, &etag);
            stamp_sync_headers(&mut resp, &meta);
            stamp_rev_epoch_header(&mut resp, &state.rev_epoch);
            Ok(resp)
        }
    }
}

fn build_events_page_etag(
    sse_hub: &SseHub,
    req: &QueryRequest,
    rev_epoch: &str,
    meta: &StoreSyncMeta,
    viewer: &str,
    req_hash: &str,
) -> String {
    let (scope, acl_epoch) = sse_hub.query_scope(req, None, meta);
    build_scoped_etag(
        "query",
        rev_epoch,
        meta,
        viewer,
        acl_epoch,
        scope,
        &[
            ("op", "query"),
            ("src", scope.source.as_str()),
            ("req", req_hash),
        ],
    )
}

struct RootPlan {
    root_id: String,
    visible: bool,
    single_query: IncomingTreeQuery,
    single_req: QueryRequest,
    single_req_hash: String,
    single_tree_key: String,
}

fn lookup_root_visibility(
    policy: &SessionReadPolicy,
    backend: &dyn StoreBackend,
    scoped_store: Option<&Store>,
    root_ids: &[String],
) -> Result<Vec<bool>, ApiError> {
    if root_ids.is_empty() {
        return Ok(Vec::new());
    }
    let reads: Vec<StoreRead> = root_ids
        .iter()
        .map(|id| StoreRead::Node { id: id.clone() })
        .collect();
    let run_read = |req: StoreRead| match scoped_store {
        Some(scoped) => scoped.read(req).map_err(|e| map_scoped_store_err(scoped, e)),
        None => backend.read(req).map_err(ApiError::bad_request),
    };
    let results = if reads.len() == 1 {
        let Some(single) = reads.into_iter().next() else {
            return Err(ApiError::internal());
        };
        vec![run_read(single)?]
    } else {
        match run_read(StoreRead::Snapshot { reads })? {
            StoreReadResult::Snapshot(s) => s.results,
            _ => return Err(ApiError::internal()),
        }
    };
    if results.len() != root_ids.len() {
        return Err(ApiError::internal());
    }
    let mut visible = Vec::with_capacity(root_ids.len());
    for res in results {
        match res {
            StoreReadResult::Node(Some(node)) => {
                let ok = policy
                    .is_node_visible_for_backend(backend, &node)
                    .map_err(ApiError::from_rpc_error)?;
                visible.push(ok);
            }
            StoreReadResult::Node(None) => visible.push(false),
            _ => return Err(ApiError::internal()),
        }
    }
    Ok(visible)
}

fn compute_batch_scope(
    sse_hub: &SseHub,
    plans: &[RootPlan],
    meta: &StoreSyncMeta,
) -> (RevScope, u64, bool) {
    let mut has_visible = false;
    let mut any_head_fallback = false;
    let mut any_tree_fallback = false;
    let mut max_rev = 0u64;
    let mut min_acl = u64::MAX;
    let mut max_acl = 0u64;

    for plan in plans {
        if !plan.visible {
            continue;
        }
        has_visible = true;
        let (scope, acl) =
            sse_hub.query_scope(&plan.single_req, Some(&plan.single_tree_key), meta);
        min_acl = min_acl.min(acl);
        max_acl = max_acl.max(acl);
        match scope.source {
            RevSource::HeadFallback => any_head_fallback = true,
            RevSource::TreeFallback => {
                any_tree_fallback = true;
                max_rev = max_rev.max(scope.domain_rev);
            }
            RevSource::Scoped | RevSource::Table => {
                max_rev = max_rev.max(scope.domain_rev);
            }
        }
    }

    if !has_visible {
        let (caught_up, acl) = sse_hub.is_rev_caught_up(meta);
        let scope = if caught_up {
            RevScope {
                domain_rev: 0,
                source: RevSource::Scoped,
                uses_events_floor: false,
            }
        } else {
            RevScope {
                domain_rev: meta.head_seq,
                source: RevSource::HeadFallback,
                uses_events_floor: true,
            }
        };
        return (scope, acl, true);
    }

    let stable_acl = min_acl == max_acl;
    let scope = if any_head_fallback {
        RevScope {
            domain_rev: meta.head_seq,
            source: RevSource::HeadFallback,
            uses_events_floor: true,
        }
    } else if any_tree_fallback {
        RevScope {
            domain_rev: max_rev,
            source: RevSource::TreeFallback,
            uses_events_floor: false,
        }
    } else {
        RevScope {
            domain_rev: max_rev,
            source: RevSource::Scoped,
            uses_events_floor: false,
        }
    };
    (scope, max_acl, stable_acl)
}

fn cap_oversized_single_tree(entry: &mut IncomingTreesEntry) {
    for item in &mut entry.result.items {
        let len = serde_json::to_vec(&item.node.body).map_or(usize::MAX, |b| b.len());
        if len > 256 {
            item.node.body = json!({
                "body_truncated": true,
                "body_bytes": len,
            });
            entry.body_truncated = true;
        }
    }
    while entry.result.items.len() > 1 {
        let sz = serde_json::to_vec(&entry.result).map_or(usize::MAX, |b| b.len());
        if sz <= HARD_SINGLE_ITEM_CAP_BYTES {
            break;
        }
        entry.result.items.pop();
        entry.result.has_more = true;
        entry.body_truncated = true;
    }
}

struct IncomingTreesDraft<'a> {
    meta: &'a StoreSyncMeta,
    rev_epoch: &'a str,
    acl_epoch: u64,
    all_root_ids: &'a [String],
    trees: Vec<(usize, IncomingTreesEntry)>,
    missing: Vec<(usize, String)>,
    remaining_root_ids: Vec<String>,
    has_more: bool,
    truncated: bool,
}

fn finalize_incoming_trees_bytes(
    mut draft: IncomingTreesDraft<'_>,
    max_bytes: usize,
) -> Result<Vec<u8>, ApiError> {
    loop {
        let payload = IncomingTreesResult {
            store_uid: draft.meta.store_uid.clone(),
            schema_version: draft.meta.schema_version,
            rev_epoch: draft.rev_epoch.to_string(),
            acl_epoch: draft.acl_epoch,
            head_seq: draft.meta.head_seq,
            trees: draft.trees.iter().map(|(_, e)| e.clone()).collect(),
            missing: draft.missing.iter().map(|(_, id)| id.clone()).collect(),
            has_more: draft.has_more,
            truncated: draft.truncated,
            remaining_root_ids: draft.remaining_root_ids.clone(),
        };
        let bytes = encode_result_envelope(&payload)?;
        if bytes.len() <= max_bytes {
            return Ok(bytes);
        }
        if draft.trees.len() <= 1 {
            let needs_hard_cap = bytes.len() > HARD_SINGLE_ITEM_CAP_BYTES;
            if needs_hard_cap {
                if let Some((_, entry)) = draft.trees.first_mut() {
                    cap_oversized_single_tree(entry);
                }
            }
            if !draft.truncated || needs_hard_cap {
                draft.truncated = true;
                let capped = IncomingTreesResult {
                    truncated: true,
                    trees: draft.trees.into_iter().map(|(_, e)| e).collect(),
                    missing: draft.missing.into_iter().map(|(_, id)| id).collect(),
                    ..payload
                };
                return encode_result_envelope(&capped);
            }
            return Ok(bytes);
        }
        let (popped_idx, _) = draft.trees.pop().expect("len > 1");
        draft.missing.retain(|(idx, _)| *idx < popped_idx);
        draft.remaining_root_ids = draft.all_root_ids[popped_idx..].to_vec();
        draft.has_more = true;
        draft.truncated = true;
    }
}

/// Executes batched `QueryRequest::IncomingTrees` for `POST /api/v1/query`.
pub(crate) async fn handle_incoming_trees(
    state: &AppState,
    auth: &AuthContext,
    headers: &HeaderMap,
    mut query: IncomingTreesQuery,
    opts: ReadProjectionOpts,
) -> Result<Response, ApiError> {
    let max_bytes = validate_and_normalize_incoming_trees(&mut query, &opts)?;
    let req = QueryRequest::IncomingTrees {
        query: query.clone(),
        opts: opts.clone(),
    };
    let authz = effective_read_authorizer(state, auth);
    let _ = state.sse_hub.catchup(&state.store, authz.as_ref()).await;
    let req_hash =
        sha256_hex_json(&serde_json::to_value(&req).map_err(|_| ApiError::internal())?);
    let policy = auth.session.read_policy();
    let store = state.store.clone();
    let scoped_store = auth.scoped_store.clone();
    let read_auth_ctx = auth.read_auth_ctx();
    let sse_hub = Arc::clone(&state.sse_hub);
    let viewer = compute_viewer_tag(&auth.identity);
    let rev_epoch = state.rev_epoch.clone();
    let inm_headers = headers.clone();

    let (meta, etag, raw_bytes) = run_blocking(move || {
        let backend = store.backend().as_ref();
        if let Some(ref scoped) = scoped_store {
            check_scoped_store_live(scoped)?;
        }
        let meta = store.sync_meta().map_err(|_| ApiError::internal())?;
        let vis_flags =
            lookup_root_visibility(&policy, backend, scoped_store.as_ref(), &query.root_ids)?;
        let vis_mask: String = vis_flags
            .iter()
            .map(|&v| if v { '1' } else { '0' })
            .collect();

        let mut plans = Vec::with_capacity(query.root_ids.len());
        for (root_id, &visible) in query.root_ids.iter().zip(vis_flags.iter()) {
            let single_query = IncomingTreeQuery {
                root_id: root_id.clone(),
                edge_kinds: query.edge_kinds.clone(),
                exclusion: query.exclusion.clone(),
                before_ts: query.before_ts,
                before_id: query.before_id.clone(),
                limit: query.limit,
                max_nodes: query.max_nodes,
                include_tag_entries: query.include_tag_entries,
            };
            let single_req = QueryRequest::IncomingTree {
                query: single_query.clone(),
                opts: opts.clone(),
            };
            let single_req_hash = sha256_hex_json(
                &serde_json::to_value(&single_req).map_err(|_| ApiError::internal())?,
            );
            let single_tree_key = format!("it:{viewer}:{single_req_hash}");
            plans.push(RootPlan {
                root_id: root_id.clone(),
                visible,
                single_query,
                single_req,
                single_req_hash,
                single_tree_key,
            });
        }

        let scoped_ctx = scoped_store.as_ref().map(|scoped| ScopedReadCtx {
            scoped,
            raw_backend: backend,
            policy: &policy,
            authz: authz.as_ref(),
            auth_ctx: &read_auth_ctx,
        });
        let head_fallback = RevScope {
            domain_rev: meta.head_seq,
            source: RevSource::HeadFallback,
            uses_events_floor: true,
        };
        let (pre_batch_scope, pre_acl_epoch, stable_acl) = if scoped_ctx.is_some() {
            (head_fallback, sse_hub.acl_epoch(), true)
        } else {
            compute_batch_scope(&sse_hub, &plans, &meta)
        };
        let pre_batch_etag = build_scoped_etag(
            "query",
            &rev_epoch,
            &meta,
            &viewer,
            pre_acl_epoch,
            pre_batch_scope,
            &[
                ("op", "query"),
                ("src", pre_batch_scope.source.as_str()),
                ("req", &req_hash),
                ("vis", &vis_mask),
            ],
        );
        if stable_acl && if_none_match_matches(&inm_headers, &pre_batch_etag) {
            return Ok((meta, pre_batch_etag, None));
        }

        let max_members = sse_hub.max_tree_members();
        let envelope_overhead = encode_result_envelope(&IncomingTreesResult {
            store_uid: meta.store_uid.clone(),
            schema_version: meta.schema_version,
            rev_epoch: rev_epoch.clone(),
            acl_epoch: pre_acl_epoch,
            head_seq: meta.head_seq,
            trees: Vec::new(),
            missing: Vec::new(),
            has_more: true,
            truncated: true,
            remaining_root_ids: Vec::new(),
        })?
        .len();

        let mut trees: Vec<(usize, IncomingTreesEntry)> = Vec::new();
        let mut missing: Vec<(usize, String)> = Vec::new();
        let mut remaining_root_ids: Vec<String> = Vec::new();
        let mut est_bytes = envelope_overhead;
        let mut has_more = false;
        let mut truncated = false;
        let mut recorded_any_tree = false;
        let mut actual_vis_flags = vis_flags.clone();

        for (idx, plan) in plans.iter().enumerate() {
            if !plan.visible {
                est_bytes = est_bytes.saturating_add(plan.root_id.len() + 3);
                missing.push((idx, plan.root_id.clone()));
                continue;
            }

            let (root_pre_scope, root_pre_acl) = if scoped_ctx.is_some() {
                (head_fallback, sse_hub.acl_epoch())
            } else {
                sse_hub.query_scope(&plan.single_req, Some(&plan.single_tree_key), &meta)
            };
            let root_pre_etag = build_scoped_etag(
                "query",
                &rev_epoch,
                &meta,
                &viewer,
                root_pre_acl,
                root_pre_scope,
                &[
                    ("op", "query"),
                    ("src", root_pre_scope.source.as_str()),
                    ("req", &plan.single_req_hash),
                ],
            );

            let mut tree = match scoped_ctx.as_ref() {
                Some(ctx) => match ctx.execute_incoming_tree(&plan.single_query) {
                    Ok(t) => t,
                    Err(e) if e.code == crate::config::ErrorCode::PermissionDenied => {
                        actual_vis_flags[idx] = false;
                        est_bytes = est_bytes.saturating_add(plan.root_id.len() + 3);
                        missing.push((idx, plan.root_id.clone()));
                        continue;
                    }
                    Err(e) => return Err(e),
                },
                None => match policy.execute_incoming_tree(backend, &plan.single_query) {
                    Ok(t) => t,
                    Err(e) if RpcErrorCode::from_code(e.code) == Some(RpcErrorCode::Forbidden) => {
                        actual_vis_flags[idx] = false;
                        est_bytes = est_bytes.saturating_add(plan.root_id.len() + 3);
                        missing.push((idx, plan.root_id.clone()));
                        continue;
                    }
                    Err(e) => return Err(ApiError::from_rpc_error(e)),
                },
            };
            let observed = if scoped_ctx.is_some() {
                None
            } else {
                collect_incoming_descendant_ids(
                    backend,
                    std::slice::from_ref(&plan.single_query.root_id),
                    &plan.single_query.edge_kinds,
                    max_members,
                )
                .ok()
            };

            let mut body_truncated = false;
            for item in &mut tree.items {
                body_truncated |= project_node_body(&mut item.node, &opts);
            }

            let mut root_final_etag = root_pre_etag;
            let same_meta = scoped_ctx.is_none() && store.sync_meta().ok().as_ref() == Some(&meta);
            if same_meta {
                match observed {
                    Some((members, complete)) => {
                        sse_hub.record_tree_members(
                            &plan.single_tree_key,
                            members,
                            complete,
                            &meta,
                        );
                        recorded_any_tree = true;
                    }
                    None => sse_hub.forget_tree_members(&plan.single_tree_key),
                }
                let (root_post_scope, root_post_acl) =
                    sse_hub.query_scope(&plan.single_req, Some(&plan.single_tree_key), &meta);
                if root_post_acl == root_pre_acl {
                    root_final_etag = build_scoped_etag(
                        "query",
                        &rev_epoch,
                        &meta,
                        &viewer,
                        root_post_acl,
                        root_post_scope,
                        &[
                            ("op", "query"),
                            ("src", root_post_scope.source.as_str()),
                            ("req", &plan.single_req_hash),
                        ],
                    );
                }
            } else {
                sse_hub.forget_tree_members(&plan.single_tree_key);
            }

            let entry = IncomingTreesEntry {
                root_id: plan.root_id.clone(),
                result: tree,
                etag: root_final_etag,
                body_truncated,
            };
            let entry_bytes = serde_json::to_vec(&entry)
                .map_err(|_| ApiError::internal())?
                .len()
                .saturating_add(1);

            if !trees.is_empty() && est_bytes.saturating_add(entry_bytes) > max_bytes {
                remaining_root_ids = query.root_ids[idx..].to_vec();
                has_more = true;
                truncated = true;
                break;
            }
            if trees.is_empty() && est_bytes.saturating_add(entry_bytes) > max_bytes {
                trees.push((idx, entry));
                truncated = true;
                if idx + 1 < query.root_ids.len() {
                    remaining_root_ids = query.root_ids[idx + 1..].to_vec();
                    has_more = true;
                }
                break;
            }
            est_bytes = est_bytes.saturating_add(entry_bytes);
            trees.push((idx, entry));
        }

        let mut final_batch_etag = pre_batch_etag;
        if actual_vis_flags != vis_flags {
            for (plan, &vis) in plans.iter_mut().zip(actual_vis_flags.iter()) {
                plan.visible = vis;
            }
            let actual_vis_mask: String = actual_vis_flags
                .iter()
                .map(|&v| if v { '1' } else { '0' })
                .collect();
            let (post_scope, post_acl, _) = if scoped_ctx.is_some() {
                (head_fallback, sse_hub.acl_epoch(), true)
            } else {
                compute_batch_scope(&sse_hub, &plans, &meta)
            };
            final_batch_etag = build_scoped_etag(
                "query",
                &rev_epoch,
                &meta,
                &viewer,
                post_acl,
                post_scope,
                &[
                    ("op", "query"),
                    ("src", post_scope.source.as_str()),
                    ("req", &req_hash),
                    ("vis", &actual_vis_mask),
                ],
            );
        } else if recorded_any_tree && store.sync_meta().ok().as_ref() == Some(&meta) {
            let (post_scope, post_acl, post_stable) =
                compute_batch_scope(&sse_hub, &plans, &meta);
            if post_stable && post_acl == pre_acl_epoch {
                final_batch_etag = build_scoped_etag(
                    "query",
                    &rev_epoch,
                    &meta,
                    &viewer,
                    post_acl,
                    post_scope,
                    &[
                        ("op", "query"),
                        ("src", post_scope.source.as_str()),
                        ("req", &req_hash),
                        ("vis", &vis_mask),
                    ],
                );
            }
        }

        let bytes = finalize_incoming_trees_bytes(
            IncomingTreesDraft {
                meta: &meta,
                rev_epoch: &rev_epoch,
                acl_epoch: pre_acl_epoch,
                all_root_ids: &query.root_ids,
                trees,
                missing,
                remaining_root_ids,
                has_more,
                truncated,
            },
            max_bytes,
        )?;
        Ok((meta, final_batch_etag, Some(bytes)))
    })
    .await?;

    match raw_bytes {
        None => Ok(not_modified_with_epoch(&etag, &meta, &state.rev_epoch)),
        Some(bytes) => {
            let mut resp = json_bytes_response_maybe_gzip(headers, StatusCode::OK, bytes);
            stamp_etag_headers(&mut resp, &etag);
            stamp_sync_headers(&mut resp, &meta);
            stamp_rev_epoch_header(&mut resp, &state.rev_epoch);
            Ok(resp)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::state::{CommitOp, OMITTED_ACTOR};
    use impromptu_store::{MemoryBackend, StoreServerAuth, StoreSessionAuth};

    #[test]
    fn scan_events_page_window_advances_cursor_on_raw_scan_cap_with_zero_visible_events() {
        let backend = MemoryBackend::new();
        for i in 1..=6 {
            backend
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(format!("n:secret{i}")),
                        tags: vec!["visibility:owner_only".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "i": i }),
                    }],
                )
                .unwrap();
        }
        let session =
            StoreSessionAuth::for_principal(StoreServerAuth::default(), "agent:peer").unwrap();
        let policy = session.read_policy();
        let sse_hub = SseHub::new(16, 16);
        let meta = match backend.read(StoreRead::SyncMeta).unwrap() {
            StoreReadResult::SyncMeta(m) => m,
            _ => unreachable!(),
        };

        let q1 = EventsPageQuery {
            since_seq: 0,
            ..Default::default()
        };
        let out1 = scan_events_page_window(
            &backend,
            &policy,
            &sse_hub,
            &EventsPageScanConfig {
                meta: &meta,
                query: &q1,
                rev_epoch: "ep-1",
                pre_acl_epoch: 1,
                limit: 50,
                max_bytes: DEFAULT_QUERY_SYNC_MAX_BYTES,
                max_scan_events: 4,
                scoped_store: None,
            },
        )
        .unwrap();
        assert!(out1.events.is_empty());
        assert!(out1.has_more);
        assert_eq!(out1.next_since, 4);

        let q2 = EventsPageQuery {
            since_seq: out1.next_since,
            ..Default::default()
        };
        let out2 = scan_events_page_window(
            &backend,
            &policy,
            &sse_hub,
            &EventsPageScanConfig {
                meta: &meta,
                query: &q2,
                rev_epoch: "ep-1",
                pre_acl_epoch: 1,
                limit: 50,
                max_bytes: DEFAULT_QUERY_SYNC_MAX_BYTES,
                max_scan_events: 4,
                scoped_store: None,
            },
        )
        .unwrap();
        assert!(out2.events.is_empty());
        assert!(!out2.has_more);
        assert_eq!(out2.next_since, 6);
    }
}
