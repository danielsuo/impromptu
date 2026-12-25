//! Per-channel, store- and viewer-scoped, event-validated `FeedHeadCache` (modeled on
//! [`crate::tasks_cache::TasksReadCache`]), UTF-8-safe `16 KiB` inline message body cap
//! (`OD-5 (A)`), and lossless on-demand `GET /api/nodes/{id}/body` handler.

use crate::api_feed::{
    internal_err, is_excluded_from_feed, mark_feed_viewer_reactions, normalize_requested_channel,
    query_channel_feed_inner, FeedQueryParams, ALL_REPLY_EDGE_KINDS,
};
use crate::auth::resolve_http_caller;
use crate::flywheel_index::EncodedPayload;
use crate::multistore::{extract_store_id_param, resolve_target_store};
use crate::server::{
    blocking, build_private_weak_etag_response, compute_viewer_etag_scope, req_str,
    ApiErr, AppState,
};
use crate::services::{db_file_stamp, rw_read, rw_write, DbFileStamp};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use impromptu_core::lock_or_recover;
use impromptu_models::QUOTA_UPDATED_EVENT;
use impromptu_services::plugin_bridge::PLUGIN_STATUS_EVENT_KIND;
use impromptu_store::backend::{StoreEventKind, MAX_NODE_PUT_INLINE_BODY_BYTES};
use impromptu_store::{
    is_human_principal, node_has_visibility_marker, Edge, Node, Store, StoreEvent, StoreRead,
    StoreReadResult,
};
use impromptu_swarm::{
    parse_reaction_row_pk, read_markers_for_principal, RegisteredPluginChannel,
    RegisteredUserChannel, ThreadActivity, EDGE_KIND_WORKING_ON, MAIN_CHANNEL, MESSAGE_TAG,
    META_ACTIVE_NODE, META_ACTIVE_NODES, META_ACTIVE_THREAD, META_FORK_ORIGIN_THREAD,
    META_ORIGIN_THREAD_ID, NON_POST_NODE_TAGS, TABLE_MESSAGE_REACTIONS, TAG_ACTOR, TAG_AGENT,
    TAG_PLUGIN_CHANNEL, TAG_SWARM_WAKE, TAG_USER_CHANNEL,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Inline `body` byte cap for `/api/feed` messages (OD-5 (A), matching S1b SSE `16 KiB` cap).
pub(crate) const MAX_INLINE_FEED_BODY_BYTES: usize = MAX_NODE_PUT_INLINE_BODY_BYTES;
const MAX_INLINE_META_FIELD_BYTES: usize = 2048;
const MAX_INLINE_META_TOTAL_BYTES: usize = 8192;
const FEED_HEAD_CACHE_TTL: Duration = Duration::from_secs(15);
const MAX_FEED_HEAD_CACHE_ENTRIES: usize = 64;
const MAX_FEED_VALIDATION_EVENTS: usize = 512;
const MAX_FEED_SINGLEFLIGHT_ATTEMPTS: usize = 4;
const PRIORITY_BODY_META_KEYS: &[&str] = &[
    "visibility",
    "author",
    "channel",
    "title",
    "created_at",
    "updated_at",
    "thread_id",
    "threadId",
    "replies_to",
    "replyTo",
    "parent_id",
    "parentId",
    "node_id",
    "nodeId",
    "task_id",
    "taskId",
    "goal_id",
    "goalId",
    "about",
    "kind",
    "type",
    "status",
    "source",
    "role",
    "format",
    "attachments",
];
const PRIMARY_BODY_TEXT_KEYS: &[&str] = &["body", "text", "content", "markdown", "message"];

/// Exact byte length of `ch` inside a `serde_json`-encoded JSON string literal.
fn json_char_encoded_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\x08' | '\x0c' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

fn json_str_encoded_len(s: &str) -> usize {
    2 + s.chars().map(json_char_encoded_len).sum::<usize>()
}

/// Slices `s` on a UTF-8 char boundary so its JSON-encoded representation (including quotes)
/// fits within `max_encoded` bytes. Returns `(prefix, encoded_len)`.
fn truncate_json_str(s: &str, max_encoded: usize) -> (String, usize) {
    if max_encoded <= 2 {
        return (String::new(), 2);
    }
    let mut used = 2usize;
    let mut end = s.len();
    for (idx, ch) in s.char_indices() {
        let clen = json_char_encoded_len(ch);
        if used + clen > max_encoded {
            end = idx;
            break;
        }
        used += clen;
    }
    (s[..end].to_string(), used)
}

fn push_bounded_json_entry(
    out: &mut serde_json::Map<String, Value>,
    used: &mut usize,
    key: String,
    val: Value,
    val_len: usize,
    cap: usize,
    max_field: usize,
) {
    let oh = usize::from(!out.is_empty()) + json_str_encoded_len(&key) + 1;
    let Some(rem) = cap.checked_sub(*used + oh) else {
        return;
    };
    let budget = rem.min(max_field);
    if val_len <= budget {
        out.insert(key, val);
        *used += oh + val_len;
    } else if let Value::String(s) = val {
        if budget >= 2 {
            let (prefix, enc_len) = truncate_json_str(&s, budget);
            out.insert(key, Value::String(prefix));
            *used += oh + enc_len;
        }
    }
}

/// Caps a feed node's serialized `body` at [`MAX_INLINE_FEED_BODY_BYTES`] on UTF-8 char
/// boundaries, preserving routing/visibility metadata and returning `Some(original_bytes)`
/// only when truncation occurred.
pub(crate) fn truncate_inline_body(body: Value) -> Result<(Value, Option<usize>), ApiErr> {
    let body_bytes = serde_json::to_vec(&body)
        .map_err(|e| internal_err(e.to_string()))?
        .len();
    if body_bytes <= MAX_INLINE_FEED_BODY_BYTES {
        return Ok((body, None));
    }
    let capped = match body {
        Value::String(s) => Value::String(truncate_json_str(&s, MAX_INLINE_FEED_BODY_BYTES).0),
        Value::Array(items) => {
            let mut out = Vec::new();
            let mut used = 2usize;
            for item in items {
                let len = serde_json::to_vec(&item)
                    .map_err(|e| internal_err(e.to_string()))?
                    .len();
                let sep = usize::from(!out.is_empty());
                if used + sep + len > MAX_INLINE_FEED_BODY_BYTES {
                    break;
                }
                used += sep + len;
                out.push(item);
            }
            Value::Array(out)
        }
        Value::Object(mut map) => {
            let mut out = serde_json::Map::new();
            let mut used = 2usize;
            let mut primary: Vec<(String, Value, usize)> = Vec::new();
            for &k in PRIMARY_BODY_TEXT_KEYS {
                if let Some(v) = map.remove(k) {
                    let len = serde_json::to_vec(&v)
                        .map_err(|e| internal_err(e.to_string()))?
                        .len();
                    primary.push((k.to_string(), v, len));
                }
            }
            for &k in PRIORITY_BODY_META_KEYS {
                if let Some(v) = map.remove(k) {
                    let len = serde_json::to_vec(&v)
                        .map_err(|e| internal_err(e.to_string()))?
                        .len();
                    push_bounded_json_entry(
                        &mut out,
                        &mut used,
                        k.to_string(),
                        v,
                        len,
                        MAX_INLINE_META_TOTAL_BYTES,
                        MAX_INLINE_META_FIELD_BYTES,
                    );
                }
            }
            let meta_cap = if primary.is_empty() {
                MAX_INLINE_FEED_BODY_BYTES
            } else {
                MAX_INLINE_META_TOTAL_BYTES
            };
            let mut deferred: Vec<(String, Value, usize)> = Vec::new();
            for (k, v) in map {
                let len = serde_json::to_vec(&v)
                    .map_err(|e| internal_err(e.to_string()))?
                    .len();
                let oh = usize::from(!out.is_empty()) + json_str_encoded_len(&k) + 1;
                if len <= MAX_INLINE_META_FIELD_BYTES && used + oh + len <= meta_cap {
                    out.insert(k, v);
                    used += oh + len;
                } else {
                    deferred.push((k, v, len));
                }
            }
            for (k, v, len) in primary.into_iter().chain(deferred) {
                push_bounded_json_entry(
                    &mut out,
                    &mut used,
                    k,
                    v,
                    len,
                    MAX_INLINE_FEED_BODY_BYTES,
                    MAX_INLINE_FEED_BODY_BYTES,
                );
            }
            Value::Object(out)
        }
        _ => Value::Null,
    };
    debug_assert!(serde_json::to_vec(&capped).is_ok_and(|b| b.len() <= MAX_INLINE_FEED_BODY_BYTES));
    Ok((capped, Some(body_bytes)))
}

fn strip_node_handle(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("node:").unwrap_or(t).trim()
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FeedHeadWatch {
    effective_channel: String,
    plugin_channel_ids: BTreeSet<String>,
    user_channel_ids: BTreeSet<String>,
    post_ids: BTreeSet<String>,
    pub(crate) watched_node_ids: BTreeSet<String>,
    has_untracked_replies: bool,
    has_untracked_channel_nodes: bool,
}

impl FeedHeadWatch {
    pub(crate) fn record_channel_nodes(&mut self, nodes: &[Node], cap: usize) {
        for n in nodes {
            self.watched_node_ids.insert(n.id.clone());
        }
        if nodes.len() >= cap {
            self.has_untracked_channel_nodes = true;
        }
    }

    pub(crate) fn record_reply_summary<'a>(
        &mut self,
        last_reply_id: Option<&str>,
        reply_ids: Option<impl IntoIterator<Item = &'a str>>,
        replies_truncated: bool,
        count: usize,
    ) {
        if let Some(rid) = last_reply_id {
            self.watched_node_ids.insert(rid.to_string());
        }
        if let Some(ids) = reply_ids {
            let mut seen = 0usize;
            for id in ids {
                self.watched_node_ids.insert(id.to_string());
                seen += 1;
            }
            if replies_truncated || seen < count {
                self.has_untracked_replies = true;
            }
        } else if count > 0 {
            self.has_untracked_replies = true;
        }
    }

    pub(crate) fn record_page<'a>(
        &mut self,
        effective_channel: &str,
        registered: &[RegisteredPluginChannel],
        user_channels: &[RegisteredUserChannel],
        post_ids: &[String],
        ref_ids: impl IntoIterator<Item = &'a String>,
        activity: (&BTreeMap<String, ThreadActivity>, &[Edge]),
    ) {
        let (activity_by_thread, working_on_edges) = activity;
        self.effective_channel = effective_channel.to_string();
        self.plugin_channel_ids = registered.iter().map(|rc| rc.id.clone()).collect();
        self.user_channel_ids = user_channels.iter().map(|uc| uc.id.clone()).collect();
        self.post_ids.extend(post_ids.iter().cloned());
        self.watched_node_ids.extend(post_ids.iter().cloned());
        self.watched_node_ids.extend(ref_ids.into_iter().cloned());
        for pid in post_ids {
            if let Some(act) = activity_by_thread.get(pid) {
                for a in &act.agents {
                    self.watched_node_ids.insert(a.clone());
                    self.watched_node_ids.insert(format!("agent:{a}"));
                }
            }
        }
        for e in working_on_edges {
            let dst = strip_node_handle(&e.dst);
            if self.watched_node_ids.contains(dst) {
                self.watched_node_ids.insert(e.src.clone());
            }
        }
    }
}

pub(crate) fn take_working_on_edges(
    enabled: bool,
    iter: &mut impl Iterator<Item = StoreReadResult>,
) -> Result<Vec<Edge>, ApiErr> {
    if !enabled {
        return Ok(Vec::new());
    }
    match iter.next() {
        Some(StoreReadResult::Edges(rows)) => Ok(rows),
        other => Err(internal_err(format!(
            "unexpected working_on result: {other:?}"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FeedHeadCacheKey {
    pub(crate) cache_scope: usize,
    pub(crate) store_path: PathBuf,
    pub(crate) store_id: String,
    pub(crate) channel: String,
    pub(crate) limit: usize,
    pub(crate) stale_after_secs: u64,
    pub(crate) viewer_scope: String,
    pub(crate) viewer_actor: Option<String>,
    pub(crate) include_read_markers: bool,
}

#[derive(Clone)]
pub(crate) struct FeedHeadCachedResponse {
    pub(crate) payload: EncodedPayload,
}

#[derive(Clone)]
struct FeedHeadCacheSlot {
    slot_id: u64,
    store_uid: String,
    schema_version: u64,
    head_seq: u64,
    events_floor_seq: u64,
    db_stamp: DbFileStamp,
    rm_gen: u64,
    rm_hash: [u8; 32],
    rm_scopes: Arc<[String]>,
    cached_at: Instant,
    watch: FeedHeadWatch,
    resp: FeedHeadCachedResponse,
}

const MAX_READ_MARKER_GEN_ENTRIES: usize = 256;

fn collect_feed_priority_scopes(payload: &Value) -> Vec<String> {
    let mut out = vec![
        MAIN_CHANNEL.to_string(),
        "channel:main".to_string(),
        "threads:main".to_string(),
    ];
    let mut push_ch = |raw: &str| {
        let ch = raw.trim().to_ascii_lowercase();
        if !ch.is_empty() && ch != MAIN_CHANNEL {
            out.push(format!("channel:{ch}"));
            out.push(format!("threads:{ch}"));
        }
    };
    if let Some(ch) = payload.get("channel").and_then(Value::as_str) {
        push_ch(ch);
    }
    if let Some(chs) = payload.get("channels").and_then(Value::as_array) {
        for ch in chs.iter().filter_map(Value::as_str) {
            push_ch(ch);
        }
    }
    if let Some(posts) = payload.get("posts").and_then(Value::as_array) {
        for id in posts.iter().filter_map(|p| p.get("id").and_then(Value::as_str)) {
            let id = id.trim();
            if !id.is_empty() {
                out.push(format!("thread:{id}"));
            }
        }
    }
    if let Some(root) = payload.get("thread_root_id").and_then(Value::as_str) {
        let root = root.trim();
        if !root.is_empty() {
            out.push(format!("thread:{root}"));
        }
    }
    out
}

fn hash_read_markers(markers: &BTreeMap<String, i64>) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    if markers.is_empty() {
        return [0u8; 32];
    }
    let mut h = Sha256::new();
    for (k, v) in markers {
        h.update((k.len() as u32).to_le_bytes());
        h.update(k.as_bytes());
        h.update(v.to_le_bytes());
    }
    h.finalize().into()
}

/// Applies viewer-scoped reaction flags, optional `store_uid`, and (when `include_read_markers` is
/// `true`) caller-scoped `ui_read_markers` to a `/api/feed` JSON payload without creating tables.
pub(crate) fn attach_feed_viewer_state(
    store: &Store,
    payload: &mut Value,
    viewer: Option<&str>,
    include_read_markers: bool,
    store_uid: Option<&str>,
) -> Result<(Arc<[String]>, [u8; 32]), ApiErr> {
    if let Some(v) = viewer {
        mark_feed_viewer_reactions(payload, v);
    }
    let owned_uid;
    let uid = match store_uid {
        Some(u) => u,
        None => {
            owned_uid = store.sync_meta().ok().map(|m| m.store_uid).unwrap_or_default();
            owned_uid.as_str()
        }
    };
    if !uid.is_empty() {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("store_uid".into(), Value::String(uid.to_string()));
        }
    }
    let (Some(actor), true) = (viewer, include_read_markers) else {
        return Ok((Arc::from([]), [0u8; 32]));
    };
    let scopes: Arc<[String]> = collect_feed_priority_scopes(payload).into();
    let markers = read_markers_for_principal(store, actor, &scopes).map_err(internal_err)?;
    let digest = hash_read_markers(&markers);
    if !markers.is_empty() {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("read_markers".into(), json!(markers));
        }
    }
    Ok((scopes, digest))
}

type FeedFlightVal = Option<Result<(FeedHeadCachedResponse, bool), (StatusCode, String)>>;

struct FeedInflightEntry {
    flight_id: u64,
    rx: watch::Receiver<FeedFlightVal>,
}

struct FeedFlightGuard {
    cache: Arc<FeedHeadCache>,
    key: FeedHeadCacheKey,
    flight_id: u64,
}

impl Drop for FeedFlightGuard {
    fn drop(&mut self) {
        let mut g = lock_or_recover(&self.cache.inflight);
        if g.get(&self.key)
            .is_some_and(|e| e.flight_id == self.flight_id)
        {
            g.remove(&self.key);
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FeedHeadCacheStats {
    pub(crate) builds: u64,
    pub(crate) fast_hits: u64,
    pub(crate) event_hits: u64,
}

fn payload_tag_list<'a>(payload: &'a Value, key: &str) -> Option<Vec<&'a str>> {
    let arr = payload.get(key)?.as_array()?;
    arr.iter().map(Value::as_str).collect()
}

fn event_node_id(ev: &StoreEvent) -> Option<&str> {
    let target = strip_node_handle(&ev.target);
    if target.is_empty() {
        return None;
    }
    match ev.payload.get("id") {
        None => Some(target),
        Some(Value::String(id)) if strip_node_handle(id) == target => Some(target),
        _ => None,
    }
}

fn actor_body_touches_watch(body: &Value, watch: &FeedHeadWatch) -> bool {
    let check_ref = |v: Option<&Value>| -> bool {
        let Some(raw) = v.and_then(Value::as_str) else {
            return false;
        };
        let id = strip_node_handle(raw);
        !id.is_empty() && (watch.watched_node_ids.contains(id) || watch.has_untracked_replies)
    };
    if check_ref(body.get("working_on")) {
        return true;
    }
    let Some(meta) = body.get("meta") else {
        return false;
    };
    for key in [
        META_ACTIVE_THREAD,
        META_ACTIVE_NODE,
        META_FORK_ORIGIN_THREAD,
        META_ORIGIN_THREAD_ID,
        "fork_origin_node",
    ] {
        if check_ref(meta.get(key)) {
            return true;
        }
    }
    if let Some(arr) = meta.get(META_ACTIVE_NODES).and_then(Value::as_array) {
        if arr.iter().any(|v| check_ref(Some(v))) {
            return true;
        }
    }
    false
}

fn is_message_tag_set_ignorable(tags: &[&str], watch: &FeedHeadWatch) -> bool {
    let has_non_post = tags.iter().any(|t| {
        let tl = t.trim();
        NON_POST_NODE_TAGS
            .iter()
            .any(|np| tl.eq_ignore_ascii_case(np))
    });
    if has_non_post {
        return true;
    }
    let mut in_effective = false;
    let mut in_other_registered = false;
    for t in tags {
        let tl = t.trim().to_ascii_lowercase();
        let Some(ch) = tl.strip_prefix("channel:") else {
            continue;
        };
        if ch == watch.effective_channel {
            in_effective = true;
        } else if watch.plugin_channel_ids.contains(ch) || watch.user_channel_ids.contains(ch) {
            in_other_registered = true;
        }
    }
    if watch.effective_channel == MAIN_CHANNEL {
        // `main` excludes every registered plugin/user channel tag; replies targeting a cached
        // `main` root are separately caught by `EdgePut` or `watched_node_ids`.
        if !in_other_registered {
            return false;
        }
        return !watch.has_untracked_replies;
    }
    // Non-main channels require `channel:<effective_channel>` on root posts.
    if in_effective {
        return false;
    }
    !watch.has_untracked_replies || in_other_registered
}

/// Fail-closed allowlist of Store events that cannot alter a cached first-page channel feed.
fn is_feed_cache_ignorable_event(ev: &StoreEvent, watch: &FeedHeadWatch) -> bool {
    let kind = ev.kind.as_str();
    let is_put = kind == StoreEventKind::NodePut.as_str();
    let is_tag_mut = kind == StoreEventKind::NodeTagsAdded.as_str()
        || kind == StoreEventKind::NodeTagsRemoved.as_str();
    if is_put || is_tag_mut {
        let Some(id) = event_node_id(ev) else {
            return false;
        };
        if watch.watched_node_ids.contains(id) {
            return false;
        }
        let Some(tags) = payload_tag_list(&ev.payload, "tags") else {
            return false;
        };
        let delta = if is_tag_mut {
            let Some(d) = payload_tag_list(&ev.payload, "delta") else {
                return false;
            };
            d
        } else {
            Vec::new()
        };
        let has_any =
            |list: &[&str], want: &str| list.iter().any(|t| t.trim().eq_ignore_ascii_case(want));
        if has_any(&tags, TAG_PLUGIN_CHANNEL)
            || has_any(&tags, TAG_USER_CHANNEL)
            || has_any(&delta, TAG_PLUGIN_CHANNEL)
            || has_any(&delta, TAG_USER_CHANNEL)
        {
            return false;
        }
        if (has_any(&tags, TAG_SWARM_WAKE) || has_any(&delta, TAG_SWARM_WAKE))
            && !watch.post_ids.is_empty()
        {
            return false;
        }
        if !watch.post_ids.is_empty()
            && (has_any(&tags, TAG_ACTOR)
                || has_any(&tags, TAG_AGENT)
                || has_any(&delta, TAG_ACTOR)
                || has_any(&delta, TAG_AGENT))
        {
            if !is_put || ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true) {
                return false;
            }
            let Some(body) = ev.payload.get("body") else {
                return false;
            };
            if actor_body_touches_watch(body, watch) {
                return false;
            }
        }
        if has_any(&tags, MESSAGE_TAG) || has_any(&tags, "post") {
            if kind == StoreEventKind::NodeTagsAdded.as_str()
                && watch.has_untracked_replies
                && delta.iter().any(|t| {
                    NON_POST_NODE_TAGS
                        .iter()
                        .any(|np| t.trim().eq_ignore_ascii_case(np))
                })
            {
                return false;
            }
            return is_message_tag_set_ignorable(&tags, watch);
        }
        // Removing `message`/`post` from an untracked reply can alter `reply_summaries`.
        if watch.has_untracked_replies && (has_any(&delta, MESSAGE_TAG) || has_any(&delta, "post"))
        {
            return false;
        }
        return true;
    }
    if kind == StoreEventKind::NodeDeleted.as_str() {
        let Some(id) = event_node_id(ev) else {
            return false;
        };
        if watch.watched_node_ids.contains(id) {
            return false;
        }
        if id.starts_with("blob:") || id.starts_with("lock-") {
            return true;
        }
        if id.starts_with("state:") {
            return watch.post_ids.is_empty() || !id.contains("swarm.attention.wake.");
        }
        return !watch.has_untracked_replies && !watch.has_untracked_channel_nodes;
    }
    if kind == StoreEventKind::EdgePut.as_str() || kind == StoreEventKind::EdgeDeleted.as_str() {
        let Some(src) = ev
            .payload
            .get("src")
            .and_then(Value::as_str)
            .map(strip_node_handle)
        else {
            return false;
        };
        let Some(dst) = ev
            .payload
            .get("dst")
            .and_then(Value::as_str)
            .map(strip_node_handle)
        else {
            return false;
        };
        if src.is_empty()
            || dst.is_empty()
            || watch.watched_node_ids.contains(src)
            || watch.watched_node_ids.contains(dst)
        {
            return false;
        }
        let edge_kind = ev
            .payload
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let is_reply = ALL_REPLY_EDGE_KINDS.contains(&edge_kind);
        // Deleting a reply edge can promote a previously hidden reply into a channel root.
        if is_reply && (kind == StoreEventKind::EdgeDeleted.as_str() || watch.has_untracked_replies)
        {
            return false;
        }
        if edge_kind == EDGE_KIND_WORKING_ON && watch.has_untracked_replies {
            return false;
        }
        return true;
    }
    if kind == StoreEventKind::TablePut.as_str()
        || kind == StoreEventKind::TablePatch.as_str()
        || kind == StoreEventKind::TableDeleted.as_str()
    {
        let Some(table) = ev.payload.get("table").and_then(Value::as_str) else {
            return false;
        };
        if table.is_empty() {
            return false;
        }
        if table.eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) {
            let Some(pk) = ev.payload.get("pk").and_then(Value::as_str) else {
                return false;
            };
            let Some((msg_id, _, _)) = parse_reaction_row_pk(pk) else {
                return false;
            };
            return !watch.post_ids.contains(&msg_id);
        }
        return true;
    }
    kind == QUOTA_UPDATED_EVENT || kind == PLUGIN_STATUS_EVENT_KIND
}

/// Per-channel, store- and viewer-scoped, event-validated single-flight cache for first-page
/// `GET /api/feed` responses (modeled on [`crate::tasks_cache::TasksReadCache`]).
/// Lock order (strictly acyclic): `inflight` -> `entries`; `rm_gens` is a leaf lock.
pub(crate) struct FeedHeadCache {
    inflight: Mutex<HashMap<FeedHeadCacheKey, FeedInflightEntry>>,
    entries: RwLock<HashMap<FeedHeadCacheKey, FeedHeadCacheSlot>>,
    rm_gens: RwLock<(u64, HashMap<PathBuf, u64>)>,
    next_id: AtomicU64,
    ttl: Duration,
    #[cfg(test)]
    stats: Mutex<HashMap<(PathBuf, String), FeedHeadCacheStats>>,
}

impl FeedHeadCache {
    pub(crate) fn new() -> Self {
        Self {
            inflight: Mutex::new(HashMap::new()),
            entries: RwLock::new(HashMap::new()),
            rm_gens: RwLock::new((0, HashMap::new())),
            next_id: AtomicU64::new(1),
            ttl: FEED_HEAD_CACHE_TTL,
            #[cfg(test)]
            stats: Mutex::new(HashMap::new()),
        }
    }

    fn rm_gen_for(&self, store_path: &std::path::Path) -> u64 {
        let g = rw_read(&self.rm_gens);
        g.1.get(store_path).copied().unwrap_or(g.0)
    }

    fn bump_rm_gen(&self, store_path: &std::path::Path) {
        let mut g = rw_write(&self.rm_gens);
        if !g.1.contains_key(store_path) && g.1.len() >= MAX_READ_MARKER_GEN_ENTRIES {
            g.0 = g.1.values().copied().max().unwrap_or(g.0).saturating_add(1);
            g.1.clear();
            return;
        }
        let base = g.0;
        let slot = g.1.entry(store_path.to_path_buf()).or_insert(base);
        *slot = slot.saturating_add(1);
    }

    #[cfg(test)]
    fn bump_stat(&self, key: &FeedHeadCacheKey, f: impl FnOnce(&mut FeedHeadCacheStats)) {
        let mut g = lock_or_recover(&self.stats);
        f(g.entry((key.store_path.clone(), key.channel.clone()))
            .or_default());
    }

    #[cfg(test)]
    pub(crate) fn stats_for(
        &self,
        store_path: &std::path::Path,
        channel: &str,
    ) -> FeedHeadCacheStats {
        let norm = normalize_requested_channel(channel);
        lock_or_recover(&self.stats)
            .get(&(store_path.to_path_buf(), norm))
            .copied()
            .unwrap_or_default()
    }

    fn peek(&self, key: &FeedHeadCacheKey) -> Option<FeedHeadCacheSlot> {
        rw_read(&self.entries).get(key).cloned()
    }

    fn evict_if_slot(&self, key: &FeedHeadCacheKey, slot_id: u64) {
        let mut entries = rw_write(&self.entries);
        if entries.get(key).is_some_and(|s| s.slot_id == slot_id) {
            entries.remove(key);
        }
    }

    fn validate_slot(
        &self,
        key: &FeedHeadCacheKey,
        slot: &FeedHeadCacheSlot,
        store: &Store,
    ) -> Option<FeedHeadCachedResponse> {
        let hit = self.check_slot(key, slot, store);
        if hit.is_none() {
            self.evict_if_slot(key, slot.slot_id);
        }
        hit
    }

    fn check_slot(
        &self,
        key: &FeedHeadCacheKey,
        slot: &FeedHeadCacheSlot,
        store: &Store,
    ) -> Option<FeedHeadCachedResponse> {
        if slot.cached_at.elapsed() >= self.ttl {
            return None;
        }
        // Capture `rm_gen` and `db_stamp` before the Snapshot RPC so writes landing mid-check stay visible.
        let cur_rm_gen = self.rm_gen_for(&key.store_path);
        let cur_db_stamp = db_file_stamp(&key.store_path);
        if cur_rm_gen == slot.rm_gen && slot.db_stamp.is_some() && cur_db_stamp == slot.db_stamp {
            #[cfg(test)]
            self.bump_stat(key, |s| s.fast_hits += 1);
            return Some(slot.resp.clone());
        }
        let snap = store
            .read_snapshot(vec![StoreRead::EventsSince {
                since_seq: slot.head_seq,
                limit: Some(MAX_FEED_VALIDATION_EVENTS),
            }])
            .ok()?;
        if snap.store_uid != slot.store_uid
            || snap.schema_version != slot.schema_version
            || snap.seq < slot.head_seq
            || snap.events_floor_seq < slot.events_floor_seq
            || snap.events_floor_seq > slot.head_seq
        {
            return None;
        }
        let Some(StoreReadResult::Events(events)) = snap.results.into_iter().next() else {
            return None;
        };
        if snap.seq > slot.head_seq {
            let mut expected = slot.head_seq.saturating_add(1);
            for ev in &events {
                if ev.seq != expected || !is_feed_cache_ignorable_event(ev, &slot.watch) {
                    return None;
                }
                expected = expected.saturating_add(1);
            }
            if expected.saturating_sub(1) != snap.seq {
                return None;
            }
        }
        // `ui_read_markers` commits are `silent = true` (no StoreEvent), so verify the viewer's
        // marker digest whenever `db_stamp` or `rm_gen` moved.
        if key.include_read_markers {
            if let Some(ref actor) = key.viewer_actor {
                let markers = read_markers_for_principal(store, actor, &slot.rm_scopes).ok()?;
                if hash_read_markers(&markers) != slot.rm_hash {
                    return None;
                }
            }
        }
        {
            let mut entries = rw_write(&self.entries);
            if let Some(cur) = entries.get_mut(key) {
                if cur.slot_id == slot.slot_id && snap.seq >= cur.head_seq {
                    cur.head_seq = snap.seq;
                    cur.events_floor_seq = snap.events_floor_seq;
                    cur.db_stamp = cur_db_stamp;
                    cur.rm_gen = cur.rm_gen.max(cur_rm_gen);
                }
            }
        }
        #[cfg(test)]
        self.bump_stat(key, |s| s.event_hits += 1);
        Some(slot.resp.clone())
    }

    fn insert(&self, key: FeedHeadCacheKey, slot: FeedHeadCacheSlot) {
        let mut entries = rw_write(&self.entries);
        if !entries.contains_key(&key) && entries.len() >= MAX_FEED_HEAD_CACHE_ENTRIES {
            if let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, s)| s.cached_at)
                .map(|(k, _)| k.clone())
            {
                entries.remove(&oldest);
            }
        }
        entries.insert(key, slot);
    }

    fn build_and_store(
        &self,
        key: &FeedHeadCacheKey,
        store: &Store,
    ) -> Result<(FeedHeadCachedResponse, bool), ApiErr> {
        let pre_rm_gen = self.rm_gen_for(&key.store_path);
        let pre_db_stamp = db_file_stamp(&key.store_path);
        let pre_meta = store.sync_meta().ok();
        let q = FeedQueryParams {
            channel: Some(key.channel.clone()),
            limit: Some(key.limit),
            ..Default::default()
        };
        let mut watch = FeedHeadWatch::default();
        let (_, mut val, _) = query_channel_feed_inner(
            store,
            &q,
            &key.channel,
            key.stale_after_secs,
            Some(&mut watch),
        )?;
        let (rm_scopes, rm_hash) = attach_feed_viewer_state(
            store,
            &mut val,
            key.viewer_actor.as_deref(),
            key.include_read_markers,
            Some(pre_meta.as_ref().map_or("", |m| m.store_uid.as_str())),
        )?;
        let post_meta = store.sync_meta().ok();
        let raw = Bytes::from(serde_json::to_vec(&val).map_err(|e| internal_err(e.to_string()))?);
        let gzip = crate::asset_pack::gzip_bytes(&raw, flate2::Compression::default());
        let (schema_ver, cacheable_pre) = match (pre_meta, post_meta) {
            (Some(pre), Some(post)) if pre.store_uid == post.store_uid => {
                (post.schema_version, Some(pre))
            }
            _ => (0, None),
        };
        let resp = FeedHeadCachedResponse {
            payload: EncodedPayload { raw, gzip },
        };
        #[cfg(test)]
        self.bump_stat(key, |s| s.builds += 1);
        let inserted = if let Some(pre) = cacheable_pre {
            // Insert at `pre.head_seq` / `pre_db_stamp` / `pre_rm_gen` so any concurrent write
            // during a cold build is checked on the next read rather than dropping the slot.
            self.insert(
                key.clone(),
                FeedHeadCacheSlot {
                    slot_id: self.next_id.fetch_add(1, Ordering::Relaxed),
                    store_uid: pre.store_uid,
                    schema_version: schema_ver,
                    head_seq: pre.head_seq,
                    events_floor_seq: pre.events_floor_seq,
                    db_stamp: pre_db_stamp,
                    rm_gen: pre_rm_gen,
                    rm_hash,
                    rm_scopes,
                    cached_at: Instant::now(),
                    watch,
                    resp: resp.clone(),
                },
            );
            true
        } else {
            false
        };
        Ok((resp, inserted))
    }

    pub(crate) async fn get_or_build(
        self: &Arc<Self>,
        key: FeedHeadCacheKey,
        store: Store,
    ) -> Result<FeedHeadCachedResponse, ApiErr> {
        for _ in 0..MAX_FEED_SINGLEFLIGHT_ATTEMPTS {
            let mut seen_slot_id = None;
            if let Some(slot) = self.peek(&key) {
                seen_slot_id = Some(slot.slot_id);
                let (c, k, st) = (Arc::clone(self), key.clone(), store.clone());
                if let Some(hit) = blocking(move || Ok(c.validate_slot(&k, &slot, &st))).await? {
                    return Ok(hit);
                }
            }
            let (is_leader, mut rx) = {
                let mut g = lock_or_recover(&self.inflight);
                if let Some(cur) = g.get(&key) {
                    (false, cur.rx.clone())
                } else if rw_read(&self.entries)
                    .get(&key)
                    .is_some_and(|s| Some(s.slot_id) != seen_slot_id)
                {
                    continue;
                } else {
                    let flight_id = self.next_id.fetch_add(1, Ordering::Relaxed);
                    let (tx, rx) = watch::channel(None);
                    g.insert(
                        key.clone(),
                        FeedInflightEntry {
                            flight_id,
                            rx: rx.clone(),
                        },
                    );
                    let (c, k, st) = (Arc::clone(self), key.clone(), store.clone());
                    tokio::spawn(async move {
                        let _guard = FeedFlightGuard {
                            cache: Arc::clone(&c),
                            key: k.clone(),
                            flight_id,
                        };
                        let res = blocking(move || c.build_and_store(&k, &st))
                            .await
                            .map_err(|e| (e.0, e.1));
                        let _ = tx.send(Some(res));
                    });
                    (true, rx)
                }
            };
            loop {
                if let Some(done) = rx.borrow_and_update().clone() {
                    let (resp, inserted) = done.map_err(|(st, msg)| ApiErr(st, msg))?;
                    if is_leader || !inserted {
                        return Ok(resp);
                    }
                    // Followers re-validate once in case a write landed after the leader started.
                    break;
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }
        let (c, k) = (Arc::clone(self), key);
        blocking(move || Ok(c.build_and_store(&k, &store)?.0)).await
    }
}

fn global_feed_head_cache() -> &'static Arc<FeedHeadCache> {
    static CACHE: OnceLock<Arc<FeedHeadCache>> = OnceLock::new();
    CACHE.get_or_init(|| Arc::new(FeedHeadCache::new()))
}

/// Forces cached first-page `/api/feed` slots for `store_path` to re-check viewer read markers
/// after a silent `ui_read_markers` commit (which emits no `StoreEvent`).
pub(crate) fn invalidate_feed_head_read_markers(store_path: &std::path::Path) {
    global_feed_head_cache().bump_rm_gen(store_path);
}

#[cfg(test)]
pub(crate) fn feed_head_cache_stats(
    store_path: &std::path::Path,
    channel: &str,
) -> FeedHeadCacheStats {
    global_feed_head_cache().stats_for(store_path, channel)
}

pub(crate) async fn serve_cached_feed_head(
    st: &AppState,
    method: &axum::http::Method,
    headers: &HeaderMap,
    auth_ref: Option<&crate::auth::AuthContext>,
    store_id: Option<&str>,
    channel: &str,
    (limit, viewer): (usize, Option<String>),
) -> Response {
    let target = match resolve_target_store(st, store_id) {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    let table = match crate::rev_table::ensure_rev_table_fresh(st, &target, false, false).await {
        Ok(tbl) => tbl,
        Err(e) => return e.into_response(),
    };
    let norm_ch = normalize_requested_channel(channel);
    let eff_ch = table.resolve_effective_channel(&norm_ch);
    let domain_key = crate::rev_table::feed_domain(&eff_ch);
    let include_read_markers = !crate::auth::is_http_untrusted(headers);
    let lim_s = limit.to_string();
    let qparams = [
        ("ch", norm_ch.as_str()),
        ("limit", lim_s.as_str()),
        ("rxv", viewer.as_deref().unwrap_or("")),
        ("rm", if include_read_markers { "1" } else { "0" }),
    ];
    let vdoms_rm = [domain_key.as_str(), "channels"];
    let vdoms_plain = [domain_key.as_str()];
    let spec = crate::rev_table::DomainRevQuery {
        domain: &domain_key,
        viewer_domains: if include_read_markers && viewer.is_some() {
            &vdoms_rm
        } else {
            &vdoms_plain
        },
        params: &qparams,
        fence_channel_registry: true,
        ..crate::rev_table::DomainRevQuery::simple(&domain_key)
    };
    let key = FeedHeadCacheKey {
        cache_scope: Arc::as_ptr(&st.read_cache) as usize,
        store_path: target.store_path.clone(),
        store_id: target.store_id.clone(),
        channel: norm_ch.clone(),
        limit,
        stale_after_secs: st.cfg.stale_after_secs,
        viewer_scope: compute_viewer_etag_scope(&st.cfg, headers, auth_ref),
        viewer_actor: viewer.clone(),
        include_read_markers,
    };
    let (_table, stamp) = match crate::rev_table::precheck_domain_rev(
        st, &target, method, headers, auth_ref, &spec,
    )
    .await
    {
        Ok(crate::rev_table::DomainRevCheck::NotModified(resp)) => {
            #[cfg(test)]
            global_feed_head_cache().bump_stat(&key, |s| s.fast_hits += 1);
            return resp;
        }
        Ok(crate::rev_table::DomainRevCheck::Proceed { table, stamp }) => (table, stamp),
        Err(e) => return e.into_response(),
    };
    match global_feed_head_cache()
        .get_or_build(key, target.store)
        .await
    {
        Ok(hit) => build_private_weak_etag_response(
            method,
            headers,
            stamp.etag,
            hit.payload.raw,
            hit.payload.gzip,
        ),
        Err(e) => e.into_response(),
    }
}

/// Lossless on-demand body fetch (`GET /api/nodes/{id}/body`) for feed messages whose inline
/// `body` was capped at [`MAX_INLINE_FEED_BODY_BYTES`]. Enforces store resolution, feed-node
/// eligibility, viewer visibility markers, and viewer-scoped weak `ETag` (`304 Not Modified`).
pub(crate) async fn handle_get_node_body(
    State(st): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let node_id = req_str("node id", &raw_id)?;
    let sid = extract_store_id_param(&q, None)?;
    let auth_ref = auth.as_ref().map(|e| &e.0);
    let (viewer_principal, is_human) = match auth_ref {
        Some(crate::auth::AuthContext::Device(dev)) if !is_human_principal(&dev.principal) => {
            (dev.principal.clone(), false)
        }
        _ => {
            let p = caller.principal.clone();
            let h = is_human_principal(&p);
            (p, h)
        }
    };
    let viewer_actor = is_human.then(|| {
        crate::api_reactions::primary_reaction_actor(&st.cfg, &headers, &caller, &viewer_principal)
    });
    crate::server::run_conditional_json_for_store(
        &st,
        &method,
        &headers,
        auth_ref,
        sid.as_deref(),
        move |_, target| {
            let node = target
                .store
                .node_get(&node_id)?
                .filter(|n| !n.deleted)
                .ok_or_else(|| ApiErr::not_found(format!("node '{node_id}' not found")))?;
            if !(node.has_tag(MESSAGE_TAG) || node.has_tag("post")) || is_excluded_from_feed(&node)
            {
                return Err(ApiErr::not_found(format!("node '{node_id}' not found")));
            }
            let owner_only = node_has_visibility_marker(&node, "owner_only")
                || node_has_visibility_marker(&node, "owner-only");
            let priv_only = node_has_visibility_marker(&node, "private")
                || node_has_visibility_marker(&node, "self");
            let is_owner = node.owner == viewer_principal
                || viewer_actor.as_deref() == Some(node.owner.as_str());
            if (owner_only && !is_human) || (priv_only && !is_owner) {
                return Err(ApiErr(
                    StatusCode::FORBIDDEN,
                    "permission denied: node is not visible to caller".into(),
                ));
            }
            let body_bytes = serde_json::to_vec(&node.body)
                .map_err(|e| internal_err(e.to_string()))?
                .len();
            Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "id": node.id,
                    "version": node.version,
                    "updated_at": node.updated_at,
                    "body_bytes": body_bytes,
                    "body_truncated": false,
                    "body": node.body,
                }),
            ))
        },
    )
    .await
}
