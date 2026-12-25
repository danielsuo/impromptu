//! Cursor-paginated Channel and Thread feed endpoint (`GET /api/feed`) backed directly by
//! `Store` `node_tag_index` and typed `Edge.kind` relations (zero `tags`/`node_tags`/`edge_tags`
//! ORM tables).

use crate::api::{project_waiting_on_with_entries, require_ui_roster_admin, run_json_for_store};
use crate::api_ops::{extract_client_op_id, run_reserved_op_sync, OpExecOk, ReservedOpCtx};
use crate::auth::{is_http_untrusted, resolve_http_caller};
#[cfg(test)]
use crate::feed_cache::{feed_head_cache_stats, MAX_INLINE_FEED_BODY_BYTES};
pub(crate) use crate::feed_cache::handle_get_node_body;
use crate::feed_cache::{
    serve_cached_feed_head, take_working_on_edges, truncate_inline_body, FeedHeadWatch,
};
use crate::multistore::{extract_and_strip_store_id, extract_store_id_param};
use crate::server::{parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use impromptu_store::{
    Edge, IncomingSummary, IncomingSummarySpec, IncomingTreeQuery, Node, NodeTagEntry,
    OutEdgeTargetFilter, Store, StoreRead, StoreReadResult, TagExclusion, TagSummary,
    TaggedPageItem, TaggedPageQuery, MAX_SNAPSHOT_READS,
};
#[cfg(test)]
use impromptu_swarm::DEFAULT_STALE_AFTER_SECS;
use impromptu_swarm::{
    channel_create, channel_delete, channel_update, channel_usage_counts,
    collect_activity_snapshot, collect_thread_activity, derived_work_for_messages,
    enrich_reply_summaries, is_excluded_chat_post_node, is_non_post_node,
    list_registered_plugin_channels, list_registered_user_channels, origin_messages_for,
    parse_channel_name, parse_plugin_channel_node, parse_user_channel_node,
    resolve_about_tag_plugin_channel, resolve_node_channel, resolve_node_plugin_channel,
    source_view_from_tags, source_view_tag, validate_source_view,
    ChannelCreateReq, ChannelCrudError, ChannelUpdateReq, OriginMessageRef,
    RegisteredPluginChannel, RegisteredUserChannel, ReplySummaryEnrichOpts, ThreadActivity,
    ThreadActivityOpts, BRANCH_TAG, EDGE_KIND_DERIVED_FROM, EDGE_KIND_FORKED_FROM,
    EDGE_KIND_WORKING_ON, EXCLUDED_CHAT_POST_TAGS, MAIN_CHANNEL, MAX_REPLY_SUMMARY_ENTRIES,
    MAX_REPLY_SUMMARY_PAGE_NODES, MESSAGE_TAG, NON_POST_NODE_TAGS, TAG_GOAL, TAG_PLUGIN_CHANNEL,
    TAG_TASK, TAG_USER_CHANNEL,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
const DEFAULT_CHANNEL_LIMIT: usize = 75;
const DEFAULT_THREAD_LIMIT: usize = 75;
const MAX_FEED_LIMIT: usize = 100;
const MAX_THREAD_DESCENDANTS: usize = 2000;
const MAX_REPLY_SUMMARY_AUTHORS: usize = 3;
const TYPED_REPLY_EDGE_KINDS: &[&str] = &["reply_to", "replies_to", "parent"];
pub(crate) const ALL_REPLY_EDGE_KINDS: &[&str] = &["", "parent", "replies_to", "reply_to"];

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct FeedQueryParams {
    pub(crate) store_id: Option<String>,
    pub(crate) channel: Option<String>,
    pub(crate) thread_root_id: Option<String>,
    pub(crate) source_view: Option<String>,
    pub(crate) limit: Option<usize>,
    pub(crate) before_ts: Option<i64>,
    pub(crate) before_id: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FeedQueryStats {
    pub(crate) node_tag_batches: usize,
    pub(crate) node_gets: usize,
    pub(crate) edge_lists: usize,
    pub(crate) dep_edge_batches: usize,
    pub(crate) provenance_lookups: usize,
}

pub(crate) fn internal_err(e: String) -> ApiErr {
    ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e)
}

fn reply_edge_kinds() -> Vec<String> {
    ALL_REPLY_EDGE_KINDS.iter().map(|s| (*s).to_string()).collect()
}

fn feed_tag_exclusion(
    include_conditional: bool,
    extra_exclude: impl IntoIterator<Item = String>,
) -> TagExclusion {
    let mut exclude_tags: Vec<String> =
        NON_POST_NODE_TAGS.iter().map(|s| (*s).to_string()).collect();
    exclude_tags.extend(extra_exclude);
    if include_conditional {
        TagExclusion {
            exclude_tags,
            unless_tag: Some(MESSAGE_TAG.to_string()),
            conditional_exclude_tags: EXCLUDED_CHAT_POST_TAGS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    } else {
        TagExclusion { exclude_tags, ..Default::default() }
    }
}

fn untyped_reply_target_filters(include_post: bool) -> Vec<OutEdgeTargetFilter> {
    let non_post: Vec<String> = NON_POST_NODE_TAGS.iter().map(|s| (*s).to_string()).collect();
    let mut filters = vec![
        OutEdgeTargetFilter {
            kinds: vec![String::new()],
            target_any_tags: vec![MESSAGE_TAG.to_string()],
            target_exclude_tags: non_post.clone(),
        },
        OutEdgeTargetFilter {
            kinds: vec![String::new()],
            target_any_tags: vec![BRANCH_TAG.to_string()],
            target_exclude_tags: Vec::new(),
        },
    ];
    if include_post {
        let mut post_excl = non_post;
        post_excl.extend(EXCLUDED_CHAT_POST_TAGS.iter().map(|s| (*s).to_string()));
        filters.push(OutEdgeTargetFilter {
            kinds: vec![String::new()],
            target_any_tags: vec!["post".to_string()],
            target_exclude_tags: post_excl,
        });
    }
    filters
}

fn parse_channel_snapshot_results(
    store: &Store,
    plugin_res: Option<StoreReadResult>,
    user_res: Option<StoreReadResult>,
    mut watch: Option<&mut FeedHeadWatch>,
) -> Result<(Vec<RegisteredPluginChannel>, Vec<RegisteredUserChannel>), ApiErr> {
    let plugin_nodes = match plugin_res {
        Some(StoreReadResult::Nodes(rows)) => rows,
        other => return Err(internal_err(format!("unexpected plugin_channel result: {other:?}"))),
    };
    if let Some(ref mut w) = watch { w.record_channel_nodes(&plugin_nodes, 64); }
    let mut registered: Vec<RegisteredPluginChannel> =
        plugin_nodes.iter().filter_map(parse_plugin_channel_node).collect();
    registered.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));

    let user_nodes = match user_res {
        Some(StoreReadResult::Nodes(rows)) => rows,
        other => return Err(internal_err(format!("unexpected user_channel result: {other:?}"))),
    };
    if let Some(ref mut w) = watch { w.record_channel_nodes(&user_nodes, 500); }
    let user_channels = if user_nodes.len() < 500 {
        let mut out: Vec<RegisteredUserChannel> =
            user_nodes.iter().filter_map(parse_user_channel_node).collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    } else {
        list_registered_user_channels(store).map_err(internal_err)?
    };
    Ok((registered, user_channels))
}

fn page_tag_summaries(node_tags: &[NodeTagEntry]) -> Vec<TagSummary> {
    let mut by_tag: BTreeMap<&str, (usize, i64)> = BTreeMap::new();
    for nt in node_tags {
        let slot = by_tag.entry(nt.tag.as_str()).or_insert((0, nt.created_at));
        slot.0 += 1;
        if nt.created_at < slot.1 {
            slot.1 = nt.created_at;
        }
    }
    let mut out: Vec<TagSummary> = by_tag
        .into_iter()
        .map(|(name, (count, created_at))| TagSummary {
            name: name.to_string(),
            count,
            node_count: count,
            created_at,
        })
        .collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    out
}

fn batch_load_nodes(
    store: &Store,
    ids: &[String],
    cache: &mut HashMap<String, Option<Node>>,
    stats: &mut FeedQueryStats,
) -> Result<(), ApiErr> {
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    for id in ids {
        if !id.is_empty() && !cache.contains_key(id) && seen.insert(id.as_str()) {
            missing.push(id.clone());
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    for chunk in missing.chunks(MAX_SNAPSHOT_READS) {
        stats.node_gets += chunk.len();
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        let snap = store.read_snapshot(reads).map_err(internal_err)?;
        for (id, res) in chunk.iter().zip(snap.results) {
            let node = match res {
                StoreReadResult::Node(n) => n.filter(|n| !n.deleted),
                other => return Err(internal_err(format!("unexpected Node result: {other:?}"))),
            };
            cache.insert(id.clone(), node);
        }
    }
    Ok(())
}

fn is_reply_edge(edge: &Edge) -> bool {
    let Some(target_id) = edge.dst.strip_prefix("node:") else {
        return false;
    };
    if target_id.is_empty() || target_id == edge.src {
        return false;
    }
    let kind = edge.kind.trim();
    if matches!(kind, "reply_to" | "replies_to" | "parent") {
        return true;
    }
    if matches!(
        kind,
        "mentions"
            | "blocks"
            | "depends_on"
            | "relates_to"
            | "superseded_by"
            | "working_on"
            | "assigned_to"
            | "review_by"
            | "approves"
            | "requests_changes"
            | "claims"
            | "proposes"
            | "dismisses"
            | "subscribes"
            | "child_of"
            | EDGE_KIND_DERIVED_FROM
            | EDGE_KIND_FORKED_FROM
    ) {
        return false;
    }
    // Untyped `node:<id>` edge (`kind == ""`) is treated as a reply if target exists,
    // matching canonical `swarm.feed` reply resolution.
    kind.is_empty()
}

pub(crate) fn is_excluded_from_feed(node: &Node) -> bool {
    node.deleted
        || is_non_post_node(node)
        || (!node.has_tag(MESSAGE_TAG) && is_excluded_chat_post_node(node))
}

fn is_thread_parent_node(node: &Node) -> bool {
    !node.deleted && (!is_excluded_from_feed(node) || node.has_tag("branch"))
}

pub(crate) fn normalize_requested_channel(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower
        .strip_prefix("channel:")
        .or_else(|| lower.strip_prefix('#'))
        .unwrap_or(&lower)
        .trim()
        .to_string()
}

fn visible_channel_ids(
    registered: &[RegisteredPluginChannel],
    user_channels: &[RegisteredUserChannel],
) -> Vec<String> {
    let mut out = vec![MAIN_CHANNEL.to_string()];
    for uc in user_channels {
        if !out.contains(&uc.id) {
            out.push(uc.id.clone());
        }
    }
    for rc in registered {
        if rc.visible && !out.contains(&rc.id) {
            out.push(rc.id.clone());
        }
    }
    out
}

fn resolve_effective_feed_channel(
    raw: &str,
    registered: &[RegisteredPluginChannel],
    user_channels: &[RegisteredUserChannel],
) -> String {
    let norm = normalize_requested_channel(raw);
    if let Some(rc) = registered.iter().find(|rc| rc.visible && rc.id == norm) {
        return rc.id.clone();
    }
    if let Some(uc) = user_channels.iter().find(|uc| uc.id == norm) {
        return uc.id.clone();
    }
    MAIN_CHANNEL.to_string()
}

fn body_about_ref_ids(node: &Node) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["node_id", "nodeId", "task_id", "taskId", "about"] {
        if let Some(raw) = node.body.get(key).and_then(Value::as_str) {
            let id = raw.trim().strip_prefix("node:").unwrap_or(raw.trim()).trim();
            if !id.is_empty() && id != node.id {
                out.push(id.to_string());
            }
        }
    }
    if let Some(arr) = node.body.get("about").and_then(Value::as_array) {
        for item in arr {
            let Some(raw) = item.as_str() else { continue };
            let id = raw.trim().strip_prefix("node:").unwrap_or(raw.trim()).trim();
            if !id.is_empty() && id != node.id {
                out.push(id.to_string());
            }
        }
    }
    out
}

fn body_reply_ref(node: &Node) -> Option<&str> {
    node.body["reply_to"]
        .as_str()
        .or_else(|| node.body["replyTo"].as_str())
        .or_else(|| node.body["parent_id"].as_str())
        .or_else(|| node.body["parentId"].as_str())
        .or_else(|| node.body["thread_id"].as_str())
        .or_else(|| node.body["threadId"].as_str())
        .map(str::trim)
        .map(|s| s.strip_prefix("node:").unwrap_or(s))
        .filter(|s| !s.is_empty() && *s != node.id)
}

fn body_node_id_ref(node: &Node) -> Option<&str> {
    let has_explicit_thread = node.body["thread_id"]
        .as_str()
        .or_else(|| node.body["threadId"].as_str())
        .map(str::trim)
        .map(|s| s.strip_prefix("node:").unwrap_or(s))
        .is_some_and(|s| !s.is_empty());
    if has_explicit_thread {
        return None;
    }
    node.body["node_id"]
        .as_str()
        .or_else(|| node.body["nodeId"].as_str())
        .map(str::trim)
        .map(|s| s.strip_prefix("node:").unwrap_or(s))
        .filter(|s| !s.is_empty() && *s != node.id)
}

fn resolve_feed_node_channel_cached(
    node: &Node,
    registered: &[RegisteredPluginChannel],
    user_channels: &[RegisteredUserChannel],
    cache: &HashMap<String, Option<Node>>,
) -> String {
    if registered.is_empty() && user_channels.is_empty() {
        return MAIN_CHANNEL.to_string();
    }
    if let Some(ch) = resolve_node_channel(node, registered, user_channels) {
        return ch;
    }
    let has_about_routes = registered.iter().any(|rc| !rc.route_about_tags.is_empty());
    if has_about_routes || !user_channels.is_empty() {
        for id in body_about_ref_ids(node) {
            if let Some(Some(target)) = cache.get(&id) {
                if let Some(ch) = resolve_node_channel(target, registered, user_channels)
                    .or_else(|| resolve_about_tag_plugin_channel(target, registered, true))
                {
                    return ch;
                }
            }
        }
    }
    MAIN_CHANNEL.to_string()
}

fn find_reply_parent_cached<'a>(
    node: &Node,
    out_edges: &[Edge],
    cache: &'a HashMap<String, Option<Node>>,
) -> Option<&'a Node> {
    for e in out_edges {
        if is_reply_edge(e) {
            let target_id = &e.dst["node:".len()..];
            let is_untyped = e.kind.trim().is_empty();
            if let Some(Some(target)) = cache.get(target_id) {
                // Untyped edges from a task-root audit message to its `task` node express
                // subject linkage, not a reply to a chat parent.
                if !is_untyped || is_thread_parent_node(target) {
                    return Some(target);
                }
            }
        }
    }
    if let Some(target_id) = body_reply_ref(node) {
        if let Some(Some(target)) = cache.get(target_id) {
            return Some(target);
        }
    }
    if let Some(target_id) = body_node_id_ref(node) {
        if let Some(Some(target)) = cache.get(target_id) {
            if is_thread_parent_node(target) {
                return Some(target);
            }
        }
    }
    None
}

fn collect_reply_ref_ids(node: &Node, out_edges: &[Edge], out: &mut Vec<String>) {
    for e in out_edges {
        if is_reply_edge(e) {
            out.push(e.dst["node:".len()..].to_string());
        }
    }
    if let Some(id) = body_reply_ref(node) {
        out.push(id.to_string());
    }
    if let Some(id) = body_node_id_ref(node) {
        out.push(id.to_string());
    }
}

/// Walks reply-parent edges/fields up to the thread root (cycle-safe, max 32 hops) so deep-links
/// targeting a reply ID resolve to the enclosing thread root.
fn resolve_thread_root_from(
    store: &Store,
    start: Node,
    mut cur_edges: Vec<Edge>,
    cache: &mut HashMap<String, Option<Node>>,
    stats: &mut FeedQueryStats,
) -> Result<Node, ApiErr> {
    let mut cur = start;
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(cur.id.clone());
    for _ in 0..32 {
        if cur.has_tag(BRANCH_TAG) { break; }
        let mut refs = Vec::new();
        collect_reply_ref_ids(&cur, &cur_edges, &mut refs);
        batch_load_nodes(store, &refs, cache, stats)?;
        let Some(parent) = find_reply_parent_cached(&cur, &cur_edges, cache)
            .filter(|n| !n.deleted && !visited.contains(&n.id))
            .cloned()
        else {
            break;
        };
        visited.insert(parent.id.clone());
        stats.edge_lists += 1;
        cur_edges = store.edge_list(Some(&parent.id), None).map_err(internal_err)?;
        cur = parent;
    }
    Ok(cur)
}

struct PendingPageItem {
    item: TaggedPageItem,
    from_message: bool,
}

fn cmp_pending_item_desc(a: &PendingPageItem, b: &PendingPageItem) -> std::cmp::Ordering {
    b.item
        .created_at
        .cmp(&a.item.created_at)
        .then_with(|| b.item.node.id.cmp(&a.item.node.id))
        .then_with(|| a.from_message.cmp(&b.from_message))
}

fn parse_before_cursor(q: &FeedQueryParams) -> Result<Option<(i64, Option<String>)>, ApiErr> {
    let bid = q.before_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    match (q.before_ts, bid) {
        (Some(ts), id) => Ok(Some((ts, id))),
        (None, None) => Ok(None),
        (None, Some(_)) => Err(ApiErr::bad("before_id requires before_ts")),
    }
}

fn load_page_derived_goals(
    store: &Store,
    message_ids: &[String],
    stats: &mut FeedQueryStats,
    mut watched: Option<&mut BTreeSet<String>>,
) -> Result<BTreeMap<String, Vec<Value>>, ApiErr> {
    stats.provenance_lookups += message_ids.len();
    let raw = derived_work_for_messages(store, message_ids)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut blocked_ids: Vec<String> = Vec::new();
    for items in raw.values() {
        for it in items {
            if let Some(ref mut w) = watched {
                w.insert(it.id.clone());
            }
            if it.status == "blocked" && !blocked_ids.contains(&it.id) {
                blocked_ids.push(it.id.clone());
            }
        }
    }
    let mut blockers: BTreeMap<String, impromptu_tasks::TaskBlocker> = BTreeMap::new();
    if !blocked_ids.is_empty() {
        let mut cache: HashMap<String, Option<Node>> = HashMap::new();
        batch_load_nodes(store, &blocked_ids, &mut cache, stats)?;
        let mut deps_by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut dep_ids: Vec<String> = Vec::new();
        for chunk in blocked_ids.chunks(MAX_SNAPSHOT_READS) {
            stats.dep_edge_batches += 1;
            stats.edge_lists += chunk.len();
            let kind = Some(impromptu_tasks::EDGE_KIND_DEPENDS_ON.into());
            let reads = chunk.iter().map(|id| StoreRead::Edges { src: Some(id.clone()), dst: None, kind: kind.clone() }).collect();
            let snap = store.read_snapshot(reads).map_err(internal_err)?;
            for (id, res) in chunk.iter().zip(snap.results) {
                let StoreReadResult::Edges(edges) = res else { return Err(internal_err("unexpected Edges result".into())); };
                let list: Vec<String> = edges.iter().filter_map(|e| impromptu_tasks::parse_node_handle(&e.dst).map(str::to_string)).collect();
                if !list.is_empty() { dep_ids.extend(list.iter().cloned()); deps_by_id.insert(id.clone(), list); }
            }
        }
        if !dep_ids.is_empty() {
            if let Some(ref mut w) = watched {
                w.extend(dep_ids.iter().cloned());
            }
            batch_load_nodes(store, &dep_ids, &mut cache, stats)?;
        }
        let mut nodes_map = BTreeMap::new();
        for (k, v) in cache {
            if let Some(n) = v {
                nodes_map.insert(k, n);
            }
        }
        for id in &blocked_ids {
            if let Some(node) = nodes_map.get(id).filter(|n| !n.deleted) {
                let deps = deps_by_id.get(id).map(Vec::as_slice).unwrap_or(&[]);
                if let Some(b) =
                    crate::api_tasks::project_node_blocker(node, false, deps, &nodes_map, false)
                {
                    blockers.insert(id.clone(), b);
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    for (mid, items) in raw {
        let mut vals = Vec::with_capacity(items.len());
        for it in items {
            let blocker = blockers.get(&it.id);
            let mut v = serde_json::to_value(it)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            if let Some(obj) = v.as_object_mut() {
                crate::services::slim_derived_goal_json(obj, blocker.map(|b| (&b.summary[..], json!(b))));
            }
            vals.push(v);
        }
        out.insert(mid, vals);
    }
    Ok(out)
}

fn resolve_thread_origin_messages(
    store: &Store,
    root: &Node,
    stats: &mut FeedQueryStats,
) -> Result<Vec<OriginMessageRef>, ApiErr> {
    let is_work = |n: &Node| !n.deleted && (n.has_tag(TAG_TASK) || n.has_tag(TAG_GOAL));
    if is_work(root) {
        stats.provenance_lookups += 1;
        return origin_messages_for(store, root)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e));
    }
    for key in ["node_id", "nodeId", "task_id", "taskId", "goal_id", "goalId", "about"] {
        let Some(raw) = root.body.get(key).and_then(Value::as_str) else { continue };
        let id = raw.trim().strip_prefix("node:").unwrap_or(raw.trim()).trim();
        if id.is_empty() || id == root.id {
            continue;
        }
        stats.node_gets += 1;
        if let Some(target) = store
            .node_get(id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(is_work)
        {
            stats.provenance_lookups += 1;
            return origin_messages_for(store, &target)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e));
        }
    }
    Ok(Vec::new())
}

fn node_with_activity(
    mut node: Node,
    created_at: Option<i64>,
    activity_by_thread: &BTreeMap<String, ThreadActivity>,
    tag_entries: &[NodeTagEntry],
) -> Result<Value, ApiErr> {
    let activity = activity_by_thread.get(&node.id).cloned();
    let waiting_on = project_waiting_on_with_entries(&node.id, &node.tags, tag_entries);
    let source_view = source_view_from_tags(&node.tags);
    let (body, truncated_bytes) = truncate_inline_body(std::mem::take(&mut node.body))?;
    node.body = body;
    let mut val =
        serde_json::to_value(node).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(obj) = val.as_object_mut() {
        if let Some(ts) = created_at {
            obj.entry("created_at").or_insert_with(|| json!(ts));
        }
        if let Some(body_bytes) = truncated_bytes {
            obj.insert("body_truncated".into(), Value::Bool(true));
            obj.insert("body_bytes".into(), json!(body_bytes));
        }
        obj.insert("activity".into(), match activity {
            Some(act) => json!(act),
            None => Value::Null,
        });
        obj.insert("waiting_on".into(), json!(waiting_on));
        if let Some(sv) = source_view { obj.insert("source_view".into(), json!(sv)); }
    }
    Ok(val)
}

#[cfg(test)]
pub(crate) fn query_channel_feed_with_stats(
    store: &Store,
    q: &FeedQueryParams,
    channel: &str,
) -> Result<(StatusCode, Value, FeedQueryStats), ApiErr> {
    query_channel_feed_with_opts(store, q, channel, DEFAULT_STALE_AFTER_SECS)
}

pub(crate) fn query_channel_feed_with_opts(
    store: &Store,
    q: &FeedQueryParams,
    channel: &str,
    stale_after_secs: u64,
) -> Result<(StatusCode, Value, FeedQueryStats), ApiErr> {
    query_channel_feed_inner(store, q, channel, stale_after_secs, None)
}

pub(crate) fn query_channel_feed_inner(
    store: &Store,
    q: &FeedQueryParams,
    channel: &str,
    stale_after_secs: u64,
    mut watch: Option<&mut FeedHeadWatch>,
) -> Result<(StatusCode, Value, FeedQueryStats), ApiErr> {
    let init_cursor = parse_before_cursor(q)?;
    let view_tag = q.source_view.as_deref().map(source_view_tag).transpose().map_err(ApiErr::bad)?;
    let mut stats = FeedQueryStats::default();
    let limit = q.limit.unwrap_or(DEFAULT_CHANNEL_LIMIT).clamp(1, MAX_FEED_LIMIT);

    // Load channel registries and probe whether `message` / legacy `post` streams exist in 1 RPC.
    let mut init_reads = vec![
        StoreRead::Nodes {
            owner: None,
            tags: vec![TAG_PLUGIN_CHANNEL.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(64),
        },
        StoreRead::Nodes {
            owner: None,
            tags: vec![TAG_USER_CHANNEL.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(500),
        },
        StoreRead::NodeTagEntries {
            id: None,
            tag: Some(MESSAGE_TAG.into()),
            before_ts: None,
            before_id: None,
            limit: Some(1),
        },
        StoreRead::NodeTagEntries {
            id: None,
            tag: Some("post".into()),
            before_ts: None,
            before_id: None,
            limit: Some(1),
        },
    ];
    if watch.is_some() {
        // Track existing `working_on` edges so stale->fresh transitions invalidate cached posts.
        init_reads.push(StoreRead::Edges { src: None, dst: None, kind: Some(EDGE_KIND_WORKING_ON.into()) });
    }
    let init_snap = store.read_snapshot(init_reads).map_err(internal_err)?;
    let mut init_iter = init_snap.results.into_iter();
    let (registered, user_channels) = parse_channel_snapshot_results(
        store,
        init_iter.next(),
        init_iter.next(),
        watch.as_deref_mut(),
    )?;
    let tag_head = |res: Option<StoreReadResult>| -> (bool, Option<i64>) {
        match res {
            Some(StoreReadResult::NodeTagEntries(r)) => {
                (!r.is_empty(), r.first().map(|e| e.created_at))
            }
            _ => (false, None),
        }
    };
    let (has_msg, msg_head_ts) = tag_head(init_iter.next());
    let (has_post, post_head_ts) = tag_head(init_iter.next());
    let working_on_edges = take_working_on_edges(watch.is_some(), &mut init_iter)?;
    let now_ms = store.now_ms();
    let mut head_ts = now_ms;
    for ts in [msg_head_ts, post_head_ts].into_iter().flatten() {
        head_ts = head_ts.max(ts);
    }

    let effective_channel = resolve_effective_feed_channel(channel, &registered, &user_channels);
    let channels = visible_channel_ids(&registered, &user_channels);
    let is_main = effective_channel == MAIN_CHANNEL;
    let is_plugin_channel = !is_main && registered.iter().any(|rc| rc.id == effective_channel);

    let mut require_tags = if is_main { Vec::new() } else { vec![format!("channel:{effective_channel}")] };
    if let Some(vt) = view_tag { require_tags.push(vt); }
    let mut channel_excludes: Vec<String> = Vec::new();
    if is_main {
        channel_excludes.extend(registered.iter().map(|rc| format!("channel:{}", rc.id)));
        channel_excludes.extend(user_channels.iter().map(|uc| format!("channel:{}", uc.id)));
    } else if !is_plugin_channel {
        // Plugin channels (including hidden ones) take precedence over user channels on dual-tagged nodes.
        channel_excludes.extend(registered.iter().map(|rc| format!("channel:{}", rc.id)));
    }
    // Dual-tagged `["message", "post"]` nodes are emitted solely from their `"post"` index entry
    // so a fresh `"message"` tag never jumps them ahead or duplicates across pages.
    let mut msg_extra_excl = channel_excludes.clone();
    if has_post {
        msg_extra_excl.push("post".to_string());
    }
    let msg_exclusion = feed_tag_exclusion(false, msg_extra_excl);
    let post_exclusion = feed_tag_exclusion(true, channel_excludes);
    let typed_reply_kinds: Vec<String> =
        TYPED_REPLY_EDGE_KINDS.iter().map(|s| (*s).to_string()).collect();
    let untyped_filters = untyped_reply_target_filters(has_post);
    let summary_extra_excl: Vec<String> = if is_main {
        registered.iter().map(|rc| format!("channel:{}", rc.id)).collect()
    } else {
        Vec::new()
    };
    let summary_spec = IncomingSummarySpec {
        edge_kinds: reply_edge_kinds(),
        exclusion: feed_tag_exclusion(true, summary_extra_excl),
        max_owners: MAX_REPLY_SUMMARY_AUTHORS,
        max_descendants: Some(MAX_THREAD_DESCENDANTS),
    };
    let check_about_routes =
        registered.iter().any(|rc| !rc.route_about_tags.is_empty()) || !user_channels.is_empty();

    let mut cur_msg: Option<(i64, Option<String>)> = init_cursor.clone();
    let mut cur_post: Option<(i64, Option<String>)> = init_cursor;
    let mut msg_tail: Option<(i64, String)> = None;
    let mut post_tail: Option<(i64, String)> = None;
    let mut exhausted_msg = !has_msg;
    let mut exhausted_post = !has_post;
    let mut pending: Vec<PendingPageItem> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut ref_cache: HashMap<String, Option<Node>> = HashMap::new();
    let mut picked_desc: Vec<TaggedPageItem> = Vec::with_capacity(limit + 1);
    let mut iter_idx = 0usize;

    while picked_desc.len() <= limit {
        let need = (limit + 1).saturating_sub(picked_desc.len());
        let batch_limit = (if iter_idx == 0 { need } else { need.max(16) }).clamp(1, 500);
        iter_idx += 1;

        let fetch_msg = !exhausted_msg
            && (msg_tail.is_none() || exhausted_post || post_tail.is_none() || msg_tail >= post_tail);
        let fetch_post = !exhausted_post
            && (post_tail.is_none() || exhausted_msg || msg_tail.is_none() || post_tail >= msg_tail);

        if fetch_msg {
            let (before_ts, before_id) = match &cur_msg {
                Some((ts, bid)) => (Some(*ts), bid.clone()),
                None => (None, None),
            };
            stats.node_tag_batches += 1;
            let res = store
                .query_tagged_page(&TaggedPageQuery {
                    tag: MESSAGE_TAG.to_string(),
                    require_tags: require_tags.clone(),
                    exclusion: msg_exclusion.clone(),
                    exclude_out_edge_kinds: typed_reply_kinds.clone(),
                    exclude_out_edge_to_tagged: untyped_filters.clone(),
                    before_ts,
                    before_id,
                    limit: Some(batch_limit),
                    include_out_edges: true,
                    include_tag_entries: true,
                    incoming_summary: Some(summary_spec.clone()),
                })
                .map_err(internal_err)?;
            stats.node_gets += res.items.len();
            stats.edge_lists += res.items.len();
            exhausted_msg = res.exhausted || res.items.is_empty();
            if let (Some(ts), Some(id)) = (res.next_before_ts, res.next_before_id) {
                cur_msg = Some((ts, Some(id.clone())));
                msg_tail = Some((ts, id));
            }
            pending.extend(
                res.items.into_iter().map(|item| PendingPageItem { item, from_message: true }),
            );
        }
        if fetch_post {
            let (before_ts, before_id) = match &cur_post {
                Some((ts, bid)) => (Some(*ts), bid.clone()),
                None => (None, None),
            };
            stats.node_tag_batches += 1;
            let res = store
                .query_tagged_page(&TaggedPageQuery {
                    tag: "post".to_string(),
                    require_tags: require_tags.clone(),
                    exclusion: post_exclusion.clone(),
                    exclude_out_edge_kinds: typed_reply_kinds.clone(),
                    exclude_out_edge_to_tagged: untyped_filters.clone(),
                    before_ts,
                    before_id,
                    limit: Some(batch_limit),
                    include_out_edges: true,
                    include_tag_entries: true,
                    incoming_summary: Some(summary_spec.clone()),
                })
                .map_err(internal_err)?;
            stats.node_gets += res.items.len();
            stats.edge_lists += res.items.len();
            exhausted_post = res.exhausted || res.items.is_empty();
            if let (Some(ts), Some(id)) = (res.next_before_ts, res.next_before_id) {
                cur_post = Some((ts, Some(id.clone())));
                post_tail = Some((ts, id));
            }
            pending.extend(
                res.items.into_iter().map(|item| PendingPageItem { item, from_message: false }),
            );
        }

        if pending.is_empty() {
            if exhausted_msg && exhausted_post {
                break;
            }
            continue;
        }
        pending.sort_by(cmp_pending_item_desc);

        // Safe floor: we have already seen every entry from both streams >= `safe_floor` (in DESC
        // order), so items newer-or-equal to `safe_floor` can be emitted deterministically.
        let safe_floor: Option<(&i64, &String)> = match (exhausted_msg, exhausted_post) {
            (true, true) => None,
            (false, true) => msg_tail.as_ref().map(|(t, i)| (t, i)),
            (true, false) => post_tail.as_ref().map(|(t, i)| (t, i)),
            (false, false) => match (&msg_tail, &post_tail) {
                (Some(a), Some(b)) => {
                    let hi = if a >= b { a } else { b };
                    Some((&hi.0, &hi.1))
                }
                (Some(a), None) => Some((&a.0, &a.1)),
                (None, Some(b)) => Some((&b.0, &b.1)),
                (None, None) => None,
            },
        };

        let mut split_at = pending.len();
        if let Some((f_ts, f_id)) = safe_floor {
            if let Some(idx) = pending
                .iter()
                .position(|p| (p.item.created_at, &p.item.node.id) < (*f_ts, f_id))
            {
                split_at = idx;
            }
        }
        let tail_rest = pending.split_off(split_at);
        let ready = std::mem::replace(&mut pending, tail_rest);

        // Batch-fetch only residual body-only reply / untyped-edge / about-route targets.
        let mut ref_ids = Vec::new();
        for p in &ready {
            collect_reply_ref_ids(&p.item.node, &p.item.out_edges, &mut ref_ids);
            if check_about_routes
                && resolve_node_channel(&p.item.node, &registered, &user_channels).is_none()
            {
                ref_ids.extend(body_about_ref_ids(&p.item.node));
            }
        }
        batch_load_nodes(store, &ref_ids, &mut ref_cache, &mut stats)?;

        for p in ready {
            let item = p.item;
            if p.from_message && item.node.has_tag("post") {
                continue;
            }
            if !seen_ids.insert(item.node.id.clone()) || is_excluded_from_feed(&item.node) {
                continue;
            }
            if find_reply_parent_cached(&item.node, &item.out_edges, &ref_cache).is_some() {
                continue;
            }
            let node_channel = resolve_feed_node_channel_cached(
                &item.node,
                &registered,
                &user_channels,
                &ref_cache,
            );
            if node_channel != effective_channel {
                continue;
            }
            picked_desc.push(item);
            if picked_desc.len() > limit {
                break;
            }
        }

        if exhausted_msg && exhausted_post && pending.is_empty() {
            break;
        }
    }

    let has_more = picked_desc.len() > limit;
    if has_more {
        if let (Some(ref mut w), Some(sentinel)) = (watch.as_deref_mut(), picked_desc.get(limit)) {
            // Watch the (limit + 1)-th root so deleting/moving it invalidates `has_more`.
            w.watched_node_ids.insert(sentinel.node.id.clone());
        }
        picked_desc.truncate(limit);
    }
    picked_desc.reverse();

    let next_cursor = if has_more {
        picked_desc
            .first()
            .map(|it| json!({ "before_ts": it.created_at, "before_id": it.node.id }))
    } else {
        None
    };

    let post_ids: Vec<String> = picked_desc.iter().map(|it| it.node.id.clone()).collect();
    let mut node_tags: Vec<NodeTagEntry> = Vec::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut raw_summaries: Vec<(String, IncomingSummary)> = Vec::new();
    for it in &mut picked_desc {
        head_ts = head_ts.max(it.created_at).max(it.node.updated_at);
        node_tags.append(&mut it.tag_entries);
        edges.append(&mut it.out_edges);
        if let Some(sum) = it.incoming_summary.take().filter(|s| s.count > 0) {
            raw_summaries.push((it.node.id.clone(), sum));
        }
    }
    let mut reply_summaries = serde_json::Map::new();
    if !raw_summaries.is_empty() {
        let refs: Vec<(&str, &IncomingSummary)> =
            raw_summaries.iter().map(|(id, s)| (id.as_str(), s)).collect();
        let exclude_channels: &[RegisteredPluginChannel] =
            if is_main { &registered } else { &[] };
        let enriched = enrich_reply_summaries(
            store,
            &refs,
            &ReplySummaryEnrichOpts {
                spec: &summary_spec,
                exclude_channels,
                max_entries_per_thread: MAX_REPLY_SUMMARY_ENTRIES,
                max_page_nodes: MAX_REPLY_SUMMARY_PAGE_NODES,
            },
        )
        .map_err(internal_err)?;
        for (id, sum) in enriched {
            if let Some(last_ts) = sum.last_reply_at {
                head_ts = head_ts.max(last_ts);
            }
            if let Some(ref mut w) = watch {
                let ids = sum.replies.as_deref().map(|r| r.iter().map(|e| e.id.as_str()));
                w.record_reply_summary(sum.last_reply_id.as_deref(), ids, sum.replies_truncated, sum.count);
            }
            let val = serde_json::to_value(sum).map_err(|e| internal_err(e.to_string()))?;
            reply_summaries.insert(id, val);
        }
    }
    let page_tags = page_tag_summaries(&node_tags);
    let (reactions, activity_by_thread, derived_goals) = if post_ids.is_empty() {
        (BTreeMap::new(), BTreeMap::new(), BTreeMap::new())
    } else {
        let rx = impromptu_swarm::reactions_for_messages(store, &post_ids, None)
            .map_err(internal_err)?;
        let act = collect_thread_activity(
            store,
            now_ms,
            ThreadActivityOpts { stale_after_secs, ..Default::default() },
        )
        .map_err(internal_err)?;
        let dg = load_page_derived_goals(
            store,
            &post_ids,
            &mut stats,
            watch.as_deref_mut().map(|w| &mut w.watched_node_ids),
        )?;
        (rx, act, dg)
    };
    if let Some(w) = watch {
        w.record_page(&effective_channel, &registered, &user_channels, &post_ids, ref_cache.keys(), (&activity_by_thread, &working_on_edges));
    }
    let posts: Vec<Value> = picked_desc
        .into_iter()
        .map(|it| node_with_activity(it.node, Some(it.created_at), &activity_by_thread, &node_tags))
        .collect::<Result<Vec<_>, _>>()?;

    Ok((
        StatusCode::OK,
        json!({
            "ok": true,
            "channel": effective_channel,
            "channels": channels,
            "posts": posts,
            "has_more": has_more,
            "next_cursor": next_cursor,
            "head_ts": head_ts,
            "tags": page_tags,
            "node_tags": node_tags,
            "edges": edges,
            "reply_summaries": Value::Object(reply_summaries),
            "reactions": reactions,
            "derived_goals": derived_goals,
        }),
        stats,
    ))
}

fn query_channel_feed(
    store: &Store,
    q: &FeedQueryParams,
    channel: &str,
    stale_after_secs: u64,
) -> Result<(StatusCode, Value), ApiErr> {
    let (status, val, _) = query_channel_feed_with_opts(store, q, channel, stale_after_secs)?;
    Ok((status, val))
}

fn query_thread_feed(
    store: &Store,
    q: &FeedQueryParams,
    root_id: &str,
    stale_after_secs: u64,
) -> Result<(StatusCode, Value), ApiErr> {
    let cursor = parse_before_cursor(q)?;
    let view_tag = q.source_view.as_deref().map(source_view_tag).transpose().map_err(ApiErr::bad)?;
    let mut stats = FeedQueryStats::default();
    let limit = q.limit.unwrap_or(DEFAULT_THREAD_LIMIT).clamp(1, MAX_FEED_LIMIT);

    // Fetch start node, its outgoing edges, and both channel registries in 1 snapshot RPC.
    stats.node_gets += 1;
    stats.edge_lists += 1;
    let init_snap = store
        .read_snapshot(vec![
            StoreRead::Node { id: root_id.to_string() },
            StoreRead::Edges { src: Some(root_id.to_string()), dst: None, kind: None },
            StoreRead::Nodes {
                owner: None,
                tags: vec![TAG_PLUGIN_CHANNEL.into()],
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
                order_by: None,
                limit: Some(64),
            },
            StoreRead::Nodes {
                owner: None,
                tags: vec![TAG_USER_CHANNEL.into()],
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
                order_by: None,
                limit: Some(500),
            },
        ])
        .map_err(internal_err)?;
    let mut init_iter = init_snap.results.into_iter();
    let start = match init_iter.next() {
        Some(StoreReadResult::Node(n)) => n.filter(|n| !n.deleted),
        other => return Err(internal_err(format!("unexpected root Node result: {other:?}"))),
    }
    .ok_or_else(|| ApiErr::not_found("thread root not found"))?;
    let start_edges = match init_iter.next() {
        Some(StoreReadResult::Edges(rows)) => rows,
        other => return Err(internal_err(format!("unexpected root Edges result: {other:?}"))),
    };
    let (registered, user_channels) =
        parse_channel_snapshot_results(store, init_iter.next(), init_iter.next(), None)?;

    let mut ref_cache: HashMap<String, Option<Node>> = HashMap::new();
    let root = resolve_thread_root_from(store, start, start_edges, &mut ref_cache, &mut stats)?;
    let resolved_root_id = root.id.clone();

    let check_about_routes =
        registered.iter().any(|rc| !rc.route_about_tags.is_empty()) || !user_channels.is_empty();
    if check_about_routes && resolve_node_channel(&root, &registered, &user_channels).is_none() {
        let about_ids = body_about_ref_ids(&root);
        batch_load_nodes(store, &about_ids, &mut ref_cache, &mut stats)?;
    }
    let root_channel =
        resolve_feed_node_channel_cached(&root, &registered, &user_channels, &ref_cache);

    let exclude_channels: &[RegisteredPluginChannel] =
        if root_channel == MAIN_CHANNEL && !root.has_tag(BRANCH_TAG) { &registered } else { &[] };
    let exclusion = feed_tag_exclusion(
        true,
        exclude_channels.iter().map(|rc| format!("channel:{}", rc.id)),
    );
    let (mut before_ts, mut before_id) = match cursor {
        Some((ts, bid)) => (Some(ts), bid),
        None => (None, None),
    };
    let batch_limit = if view_tag.is_some() { 500 } else { limit };
    let (mut kept, mut node_tags, mut pruned) = (Vec::new(), Vec::new(), HashSet::new());
    let (mut has_more, mut next_pair) = (false, None);
    for round in 0..if view_tag.is_some() { MAX_THREAD_DESCENDANTS / 500 } else { 1 } {
        let tree = store.query_incoming_tree(&IncomingTreeQuery {
            root_id: resolved_root_id.clone(), edge_kinds: reply_edge_kinds(),
            exclusion: exclusion.clone(), before_ts, before_id,
            limit: Some(batch_limit), max_nodes: Some(MAX_THREAD_DESCENDANTS), include_tag_entries: true,
        }).map_err(internal_err)?;
        has_more = tree.has_more;
        next_pair = if has_more { tree.next_before_ts.zip(tree.next_before_id) } else { None };
        let mut batch = Vec::new();
        for it in tree.items {
            let parent_pruned = it.edge.dst.strip_prefix("node:").is_some_and(|pid| pruned.contains(pid));
            if parent_pruned || (!exclude_channels.is_empty() && resolve_node_plugin_channel(&it.node, exclude_channels).is_some()) {
                pruned.insert(it.node.id);
                continue;
            }
            if view_tag.as_deref().is_none_or(|vt| it.node.has_tag(vt)) { batch.push(it); }
        }
        batch.append(&mut kept);
        kept = batch;
        node_tags.extend(tree.tag_entries.into_iter().filter(|nt| round == 0 || nt.node_id != resolved_root_id));
        if view_tag.is_none() || kept.len() >= limit || !has_more { break; }
        let Some((nts, nid)) = next_pair.clone() else { break; };
        before_ts = Some(nts);
        before_id = Some(nid);
    }
    if view_tag.is_some() && kept.len() > limit {
        let drop_n = kept.len() - limit;
        kept.drain(..drop_n);
        has_more = true;
        next_pair = kept.first().map(|it| (it.edge.created_at, it.node.id.clone()));
    }
    let next_cursor = next_pair.map(|(ts, id)| json!({ "before_ts": ts, "before_id": id }));
    let (mut page_items, mut page_edges) = (Vec::with_capacity(kept.len()), Vec::with_capacity(kept.len()));
    for it in kept {
        page_edges.push(it.edge.clone());
        page_items.push((it.edge.created_at, it.node));
    }
    if !pruned.is_empty() || view_tag.is_some() {
        let kept_ids: HashSet<&str> = page_items.iter().map(|(_, n)| n.id.as_str()).collect();
        node_tags.retain(|nt| nt.node_id == resolved_root_id || kept_ids.contains(nt.node_id.as_str()));
    }
    let mut tag_created_at: HashMap<&str, i64> = HashMap::new();
    for nt in &node_tags {
        if nt.tag == "post" || nt.tag == MESSAGE_TAG {
            tag_created_at
                .entry(nt.node_id.as_str())
                .and_modify(|cur| *cur = (*cur).min(nt.created_at))
                .or_insert(nt.created_at);
        }
    }
    let root_created_at = tag_created_at.get(root.id.as_str()).copied();

    let mut id_vec = Vec::with_capacity(page_items.len() + 1);
    id_vec.push(root.id.clone());
    id_vec.extend(page_items.iter().map(|(_, n)| n.id.clone()));
    let reactions = impromptu_swarm::reactions_for_messages(store, &id_vec, None)
        .map_err(internal_err)?;
    let derived_goals = load_page_derived_goals(store, &id_vec, &mut stats, None)?;
    let thread_origins = resolve_thread_origin_messages(store, &root, &mut stats)?;
    let child_branches = impromptu_swarm::list_child_branches_json(store, &root.id).map_err(internal_err)?;
    let snapshot = collect_activity_snapshot(
        store,
        store.now_ms(),
        ThreadActivityOpts { stale_after_secs, ..Default::default() },
    )
    .map_err(internal_err)?;
    let thread_activity = snapshot.by_thread.get(&root.id).cloned();
    let root_val = node_with_activity(root, root_created_at, &snapshot.by_message, &node_tags)?;
    let replies_val: Vec<Value> = page_items
        .into_iter()
        .map(|(ts, mut n)| {
            let has_reply_anchor =
                ["thread_id", "threadId", "reply_to", "replyTo", "parent_id", "parentId"]
                    .iter()
                    .any(|k| {
                        n.body
                            .get(*k)
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty())
                    });
            if !has_reply_anchor {
                if let Some(obj) = n.body.as_object_mut() {
                    obj.insert("thread_id".into(), Value::String(resolved_root_id.clone()));
                }
            }
            let created_at = tag_created_at.get(n.id.as_str()).copied().unwrap_or(ts);
            node_with_activity(n, Some(created_at), &snapshot.by_message, &node_tags)
        })
        .collect::<Result<Vec<_>, _>>()?;

    Ok((
        StatusCode::OK,
        json!({
            "ok": true,
            "channel": root_channel,
            "thread_root_id": resolved_root_id,
            "thread_activity": thread_activity,
            "root": root_val,
            "replies": replies_val,
            "has_more": has_more,
            "next_cursor": next_cursor,
            "node_tags": node_tags,
            "edges": page_edges,
            "reactions": reactions,
            "derived_goals": derived_goals,
            "thread_origins": thread_origins,
            "child_branches": child_branches,
        }),
    ))
}

pub(crate) fn mark_feed_viewer_reactions(payload: &mut Value, viewer: &str) {
    let Some(map) = payload.get_mut("reactions").and_then(Value::as_object_mut) else {
        return;
    };
    for list in map.values_mut().filter_map(Value::as_array_mut) {
        for item in list.iter_mut().filter_map(Value::as_object_mut) {
            let reacted = item
                .get("actors")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|a| a.as_str() == Some(viewer)));
            item.insert("viewer_reacted".into(), Value::Bool(reacted));
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct ChannelsQueryParams {
    pub(crate) store_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateChannelBody {
    name: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateChannelBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    expected_version: Option<u64>,
}

fn map_channel_crud_err(err: ChannelCrudError) -> ApiErr {
    match err {
        ChannelCrudError::Invalid(m) => ApiErr::bad(m),
        ChannelCrudError::Protected(m) | ChannelCrudError::PermissionDenied(m) => {
            ApiErr(StatusCode::FORBIDDEN, m)
        }
        ChannelCrudError::NotFound(m) => ApiErr::not_found(m),
        ChannelCrudError::Conflict(m) => ApiErr(StatusCode::CONFLICT, m),
        ChannelCrudError::Store(m) => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, m),
    }
}

fn user_channel_json(store: &Store, uc: &RegisteredUserChannel) -> Result<Value, ApiErr> {
    let counts = channel_usage_counts(store, &uc.id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut val = json!({
        "id": uc.id,
        "label": uc.label,
        "description": uc.description,
        "source": "user",
        "editable": true,
        "visible": true,
        "order": 50,
        "version": uc.version,
        "created_at": uc.created_at,
        "updated_at": uc.updated_at,
        "message_count": counts.message_count,
        "task_count": counts.task_count,
        "subscription_count": counts.subscription_count,
    });
    if let Some(ref by) = uc.created_by {
        val["created_by"] = json!(by);
    }
    if let Some(ref prev) = uc.renamed_from {
        val["renamed_from"] = json!(prev);
    }
    if let Some(at) = uc.renamed_at {
        val["renamed_at"] = json!(at);
    }
    Ok(val)
}

pub(crate) fn query_channels(store: &Store) -> Result<(StatusCode, Value), ApiErr> {
    let registered = list_registered_plugin_channels(store)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let user_channels = list_registered_user_channels(store)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let channels = visible_channel_ids(&registered, &user_channels);
    let mut items = vec![json!({
        "id": MAIN_CHANNEL,
        "label": MAIN_CHANNEL,
        "description": "Direct and team conversations.",
        "source": "builtin",
        "editable": false,
        "visible": true,
        "order": 0,
    })];
    for uc in &user_channels {
        items.push(user_channel_json(store, uc)?);
    }
    for rc in registered.iter().filter(|rc| rc.visible) {
        items.push(json!({
            "id": rc.id,
            "label": rc.label,
            "description": rc.description,
            "plugin": rc.plugin,
            "source": "plugin",
            "editable": false,
            "visible": true,
            "order": rc.order,
        }));
    }
    Ok((
        StatusCode::OK,
        json!({
            "ok": true,
            "default": MAIN_CHANNEL,
            "channels": channels,
            "items": items,
        }),
    ))
}

pub(crate) async fn handle_get_channel(
    State(st): State<AppState>,
    Path(raw_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&query, None)?;
    let id = parse_channel_name(&raw_id).map_err(|e| ApiErr::bad(e.to_string()))?;
    run_json_for_store(&st, sid.as_deref(), move |_, target| {
        let store = &target.store;
        if id == MAIN_CHANNEL {
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "store_id": target.store_id,
                    "channel": {
                        "id": MAIN_CHANNEL,
                        "label": MAIN_CHANNEL,
                        "description": "Direct and team conversations.",
                        "source": "builtin",
                        "editable": false,
                        "visible": true,
                        "order": 0,
                    },
                }),
            ));
        }
        let node = store
            .node_get(&format!("channel:{id}"))
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(|n| !n.deleted)
            .ok_or_else(|| ApiErr::not_found(format!("channel '#{id}' not found")))?;
        if let Some(uc) = parse_user_channel_node(&node) {
            let item = user_channel_json(store, &uc)?;
            return Ok((
                StatusCode::OK,
                json!({ "ok": true, "store_id": target.store_id, "channel": item }),
            ));
        }
        if let Some(rc) = parse_plugin_channel_node(&node).filter(|rc| rc.visible) {
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "store_id": target.store_id,
                    "channel": {
                        "id": rc.id,
                        "label": rc.label,
                        "description": rc.description,
                        "plugin": rc.plugin,
                        "source": "plugin",
                        "editable": false,
                        "visible": true,
                        "order": rc.order,
                    },
                }),
            ));
        }
        Err(ApiErr::not_found(format!("channel '#{id}' not found")))
    })
    .await
}

pub(crate) async fn handle_post_channels(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let mut raw: Value = parse_req_json(&body, "channel")?;
    let sid = extract_and_strip_store_id(&query, &mut raw)?;
    let client_op_id = extract_client_op_id(&headers, &mut raw, &[])?;
    let req: CreateChannelBody = serde_json::from_value(raw)
        .map_err(|e| ApiErr::bad(format!("invalid channel payload: {e}")))?;
    let boot_id = st.boot_id.clone();
    let presence = std::sync::Arc::clone(&st.presence);
    run_json_for_store(&st, sid.as_deref(), move |cfg, target| {
        require_ui_roster_admin(cfg, &target.store, untrusted, &caller)?;
        let req_hash = client_op_id.as_ref().map(|_| {
            impromptu_store::sha256_hex_json(&json!({
                "op": "channel.create",
                "store_id": &target.store_id,
                "name": &req.name,
                "description": &req.description,
            }))
        });
        let ctx = ReservedOpCtx {
            store: &target.store,
            store_id: &target.store_id,
            caller: &caller,
            boot_id: &boot_id,
            presence: &presence,
            client_op: client_op_id.as_deref().zip(req_hash.as_deref()),
        };
        Ok(run_reserved_op_sync(&ctx, || {
            let created = channel_create(
                &target.store,
                &caller,
                ChannelCreateReq { name: req.name, description: req.description },
            )
            .map_err(map_channel_crud_err)?;
            let item = user_channel_json(&target.store, &created)?;
            Ok(OpExecOk::simple(
                StatusCode::CREATED,
                json!({ "ok": true, "store_id": target.store_id, "channel": item }),
            ))
        })?
        .into_pair())
    })
    .await
}

pub(crate) async fn handle_patch_channel(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let mut raw: Value = parse_req_json(&body, "channel update")?;
    let sid = extract_and_strip_store_id(&query, &mut raw)?;
    let client_op_id = extract_client_op_id(&headers, &mut raw, &[])?;
    let req: UpdateChannelBody = serde_json::from_value(raw)
        .map_err(|e| ApiErr::bad(format!("invalid channel update payload: {e}")))?;
    let boot_id = st.boot_id.clone();
    let presence = std::sync::Arc::clone(&st.presence);
    run_json_for_store(&st, sid.as_deref(), move |cfg, target| {
        require_ui_roster_admin(cfg, &target.store, untrusted, &caller)?;
        let req_hash = client_op_id.as_ref().map(|_| {
            impromptu_store::sha256_hex_json(&json!({
                "op": "channel.update",
                "store_id": &target.store_id,
                "id": &raw_id,
                "name": &req.name,
                "description": &req.description,
                "expected_version": req.expected_version,
            }))
        });
        let ctx = ReservedOpCtx {
            store: &target.store,
            store_id: &target.store_id,
            caller: &caller,
            boot_id: &boot_id,
            presence: &presence,
            client_op: client_op_id.as_deref().zip(req_hash.as_deref()),
        };
        Ok(run_reserved_op_sync(&ctx, || {
            let outcome = channel_update(
                &target.store,
                &caller,
                &raw_id,
                ChannelUpdateReq {
                    name: req.name,
                    description: req.description,
                    expected_version: req.expected_version,
                },
            )
            .map_err(map_channel_crud_err)?;
            let item = user_channel_json(&target.store, &outcome.channel)?;
            Ok(OpExecOk::simple(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "store_id": target.store_id,
                    "channel": item,
                    "previous_id": outcome.previous_id,
                    "renamed": outcome.renamed,
                    "changed": outcome.changed,
                    "migrated_messages": outcome.migrated_messages,
                    "migrated_tasks": outcome.migrated_tasks,
                    "migrated_subscriptions": outcome.migrated_subscriptions,
                }),
            ))
        })?
        .into_pair())
    })
    .await
}

pub(crate) async fn handle_delete_channel(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let sid = extract_store_id_param(&query, None)?;
    run_json_for_store(&st, sid.as_deref(), move |cfg, target| {
        require_ui_roster_admin(cfg, &target.store, untrusted, &caller)?;
        let outcome =
            channel_delete(&target.store, &caller, &raw_id).map_err(map_channel_crud_err)?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "id": outcome.id,
                "deleted": outcome.deleted,
                "moved_messages": outcome.moved_messages,
                "moved_tasks": outcome.moved_tasks,
                "removed_subscriptions": outcome.removed_subscriptions,
            }),
        ))
    })
    .await
}

pub(crate) async fn handle_get_channels(
    State(st): State<AppState>, method: axum::http::Method, headers: HeaderMap,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>, Query(q): Query<ChannelsQueryParams>,
) -> impl IntoResponse {
    crate::rev_table::serve_channels_cached(&st, (&method, &headers, auth.as_ref().map(|e| &e.0)), q.store_id.as_deref()).await
}

pub(crate) async fn handle_get_feed(
    State(st): State<AppState>, method: axum::http::Method, headers: axum::http::HeaderMap,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>, Query(q): Query<FeedQueryParams>,
) -> impl IntoResponse {
    let (store_id, auth_ref) = (q.store_id.clone(), auth.as_ref().map(|e| &e.0));
    let viewer = crate::auth::resolve_http_caller(&headers).ok().map(|c| crate::api_reactions::primary_reaction_actor(&st.cfg, &headers, &c, &c.principal));
    let thread_root = q.thread_root_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let channel = q.channel.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(MAIN_CHANNEL).to_string();
    let cursor = match parse_before_cursor(&q) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    if let Some(ref sv) = q.source_view {
        if let Err(e) = validate_source_view(sv) { return ApiErr::bad(e).into_response(); }
    }
    if thread_root.is_none() && cursor.is_none() && q.source_view.is_none() {
        let limit = q.limit.unwrap_or(DEFAULT_CHANNEL_LIMIT).clamp(1, MAX_FEED_LIMIT);
        return serve_cached_feed_head(&st, &method, &headers, auth_ref, store_id.as_deref(), &channel, (limit, viewer)).await;
    }
    let include_rm = thread_root.is_none() && cursor.is_none() && !is_http_untrusted(&headers);
    let (tr_s, ch_s, vw_s, sv_s, bid_s) = (thread_root.clone(), channel.clone(), viewer.clone(), q.source_view.clone(), q.before_id.clone());
    let (lim, bts) = (q.limit, q.before_ts);
    crate::rev_table::serve_feed_scoped(&st, (&method, &headers, auth_ref), (store_id.as_deref(), tr_s.as_deref(), &ch_s, vw_s.as_deref()), (lim, bts, bid_s.as_deref(), sv_s.as_deref()), move |cfg, target| {
        let (status, mut val) = match thread_root.as_deref() {
            Some(root_id) => query_thread_feed(&target.store, &q, root_id, cfg.stale_after_secs)?,
            None => query_channel_feed(&target.store, &q, &channel, cfg.stale_after_secs)?,
        };
        crate::feed_cache::attach_feed_viewer_state(&target.store, &mut val, viewer.as_deref(), include_rm, None)?;
        Ok((status, val))
    }).await.into_response()
}

#[cfg(test)]
#[path = "api_feed_test.rs"]
mod tests;
