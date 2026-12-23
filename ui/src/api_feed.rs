//! Cursor-paginated Channel and Thread feed endpoint (`GET /api/feed`) backed directly by
//! `Store` `node_tag_index` and typed `Edge.kind` relations (zero `tags`/`node_tags`/`edge_tags`
//! ORM tables).

use crate::api::{project_waiting_on_with_entries, require_ui_roster_admin, run_json_for_store};
use crate::api_ops::{extract_client_op_id, run_reserved_op_sync, OpExecOk, ReservedOpCtx};
use crate::auth::{is_http_untrusted, resolve_http_caller};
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
    is_excluded_chat_post_node, is_non_post_node, list_registered_plugin_channels,
    list_registered_user_channels, origin_messages_for, parse_channel_name,
    parse_plugin_channel_node, parse_user_channel_node, resolve_about_tag_plugin_channel,
    resolve_node_channel, resolve_node_plugin_channel, ChannelCreateReq, ChannelCrudError,
    ChannelUpdateReq, DerivedWorkRef, OriginMessageRef, RegisteredPluginChannel,
    RegisteredUserChannel, ThreadActivity, ThreadActivityOpts, BRANCH_TAG, EDGE_KIND_DERIVED_FROM,
    EDGE_KIND_FORKED_FROM, EXCLUDED_CHAT_POST_TAGS, MAIN_CHANNEL, MESSAGE_TAG, NON_POST_NODE_TAGS,
    TAG_GOAL, TAG_PLUGIN_CHANNEL, TAG_TASK, TAG_USER_CHANNEL,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

const DEFAULT_CHANNEL_LIMIT: usize = 75;
const DEFAULT_THREAD_LIMIT: usize = 75;
const MAX_FEED_LIMIT: usize = 100;
const MAX_THREAD_DESCENDANTS: usize = 2000;
const MAX_REPLY_SUMMARY_AUTHORS: usize = 3;
const TYPED_REPLY_EDGE_KINDS: &[&str] = &["reply_to", "replies_to", "parent"];
const ALL_REPLY_EDGE_KINDS: &[&str] = &["", "parent", "replies_to", "reply_to"];

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct FeedQueryParams {
    store_id: Option<String>,
    channel: Option<String>,
    thread_root_id: Option<String>,
    limit: Option<usize>,
    before_ts: Option<i64>,
    before_id: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FeedQueryStats {
    pub(crate) node_tag_batches: usize,
    pub(crate) node_gets: usize,
    pub(crate) edge_lists: usize,
    pub(crate) provenance_lookups: usize,
}

fn internal_err(e: String) -> ApiErr {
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
) -> Result<(Vec<RegisteredPluginChannel>, Vec<RegisteredUserChannel>), ApiErr> {
    let plugin_nodes = match plugin_res {
        Some(StoreReadResult::Nodes(rows)) => rows,
        other => return Err(internal_err(format!("unexpected plugin_channel result: {other:?}"))),
    };
    let mut registered: Vec<RegisteredPluginChannel> =
        plugin_nodes.iter().filter_map(parse_plugin_channel_node).collect();
    registered.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));

    let user_nodes = match user_res {
        Some(StoreReadResult::Nodes(rows)) => rows,
        other => return Err(internal_err(format!("unexpected user_channel result: {other:?}"))),
    };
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

fn is_excluded_from_feed(node: &Node) -> bool {
    node.deleted
        || is_non_post_node(node)
        || (!node.has_tag(MESSAGE_TAG) && is_excluded_chat_post_node(node))
}

fn is_thread_parent_node(node: &Node) -> bool {
    !node.deleted && (!is_excluded_from_feed(node) || node.has_tag("branch"))
}

fn normalize_requested_channel(raw: &str) -> String {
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

fn reply_summary_json(summary: &IncomingSummary) -> Value {
    json!({
        "count": summary.count,
        "last_reply_at": summary.last_created_at,
        "last_reply_id": summary.last_id,
        "authors": summary.owners,
    })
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
) -> Result<BTreeMap<String, Vec<DerivedWorkRef>>, ApiErr> {
    stats.provenance_lookups += message_ids.len();
    derived_work_for_messages(store, message_ids)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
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
    node: Node,
    created_at: Option<i64>,
    activity_by_thread: &BTreeMap<String, ThreadActivity>,
    tag_entries: &[NodeTagEntry],
) -> Result<Value, ApiErr> {
    let activity = activity_by_thread.get(&node.id).cloned();
    let waiting_on = project_waiting_on_with_entries(&node.id, &node.tags, tag_entries);
    let mut val =
        serde_json::to_value(node).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(obj) = val.as_object_mut() {
        if let Some(ts) = created_at {
            obj.entry("created_at").or_insert_with(|| json!(ts));
        }
        obj.insert("activity".into(), match activity {
            Some(act) => json!(act),
            None => Value::Null,
        });
        obj.insert("waiting_on".into(), json!(waiting_on));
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
    let init_cursor = parse_before_cursor(q)?;
    let mut stats = FeedQueryStats::default();
    let limit = q.limit.unwrap_or(DEFAULT_CHANNEL_LIMIT).clamp(1, MAX_FEED_LIMIT);

    // Load channel registries and probe whether `message` / legacy `post` streams exist in 1 RPC.
    let init_snap = store
        .read_snapshot(vec![
            StoreRead::Nodes {
                owner: None,
                tags: vec![TAG_PLUGIN_CHANNEL.into()],
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
                limit: Some(64),
            },
            StoreRead::Nodes {
                owner: None,
                tags: vec![TAG_USER_CHANNEL.into()],
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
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
        ])
        .map_err(internal_err)?;
    let mut init_iter = init_snap.results.into_iter();
    let (registered, user_channels) =
        parse_channel_snapshot_results(store, init_iter.next(), init_iter.next())?;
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
    let now_ms = store.now_ms();
    let mut head_ts = now_ms;
    for ts in [msg_head_ts, post_head_ts].into_iter().flatten() {
        head_ts = head_ts.max(ts);
    }

    let effective_channel = resolve_effective_feed_channel(channel, &registered, &user_channels);
    let channels = visible_channel_ids(&registered, &user_channels);
    let is_main = effective_channel == MAIN_CHANNEL;
    let is_plugin_channel = !is_main && registered.iter().any(|rc| rc.id == effective_channel);

    let require_tags = if is_main {
        Vec::new()
    } else {
        vec![format!("channel:{effective_channel}")]
    };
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
    let mut reply_summaries = serde_json::Map::new();
    for it in &mut picked_desc {
        head_ts = head_ts.max(it.created_at).max(it.node.updated_at);
        node_tags.append(&mut it.tag_entries);
        edges.append(&mut it.out_edges);
        if let Some(ref sum) = it.incoming_summary {
            if sum.count > 0 {
                if let Some(last_ts) = sum.last_created_at {
                    head_ts = head_ts.max(last_ts);
                }
                reply_summaries.insert(it.node.id.clone(), reply_summary_json(sum));
            }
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
        let dg = load_page_derived_goals(store, &post_ids, &mut stats)?;
        (rx, act, dg)
    };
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
                limit: Some(64),
            },
            StoreRead::Nodes {
                owner: None,
                tags: vec![TAG_USER_CHANNEL.into()],
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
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
        parse_channel_snapshot_results(store, init_iter.next(), init_iter.next())?;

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
        if root_channel == MAIN_CHANNEL { &registered } else { &[] };
    let exclusion = feed_tag_exclusion(
        true,
        exclude_channels.iter().map(|rc| format!("channel:{}", rc.id)),
    );
    let (before_ts, before_id) = match cursor {
        Some((ts, bid)) => (Some(ts), bid),
        None => (None, None),
    };
    let tree = store
        .query_incoming_tree(&IncomingTreeQuery {
            root_id: resolved_root_id.clone(),
            edge_kinds: reply_edge_kinds(),
            exclusion,
            before_ts,
            before_id,
            limit: Some(limit),
            max_nodes: Some(MAX_THREAD_DESCENDANTS),
            include_tag_entries: true,
        })
        .map_err(internal_err)?;

    let has_more = tree.has_more;
    let next_cursor = if has_more {
        match (tree.next_before_ts, tree.next_before_id) {
            (Some(ts), Some(id)) => Some(json!({ "before_ts": ts, "before_id": id })),
            _ => None,
        }
    } else {
        None
    };

    let mut pruned: HashSet<String> = HashSet::new();
    let mut page_items = Vec::with_capacity(tree.items.len());
    let mut page_edges = Vec::with_capacity(tree.items.len());
    for it in tree.items {
        let parent_pruned =
            it.edge.dst.strip_prefix("node:").is_some_and(|pid| pruned.contains(pid));
        if parent_pruned
            || (!exclude_channels.is_empty()
                && resolve_node_plugin_channel(&it.node, exclude_channels).is_some())
        {
            pruned.insert(it.node.id);
            continue;
        }
        page_edges.push(it.edge.clone());
        page_items.push((it.edge.created_at, it.node));
    }
    let mut node_tags = tree.tag_entries;
    if !pruned.is_empty() {
        node_tags.retain(|nt| !pruned.contains(&nt.node_id));
    }
    let root_created_at = node_tags
        .iter()
        .filter(|nt| nt.node_id == root.id && (nt.tag == "post" || nt.tag == MESSAGE_TAG))
        .map(|nt| nt.created_at)
        .min();

    let mut id_vec = Vec::with_capacity(page_items.len() + 1);
    id_vec.push(root.id.clone());
    id_vec.extend(page_items.iter().map(|(_, n)| n.id.clone()));
    let reactions = impromptu_swarm::reactions_for_messages(store, &id_vec, None)
        .map_err(internal_err)?;
    let derived_goals = load_page_derived_goals(store, &id_vec, &mut stats)?;
    let thread_origins = resolve_thread_origin_messages(store, &root, &mut stats)?;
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
            node_with_activity(n, Some(ts), &snapshot.by_message, &node_tags)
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
        }),
    ))
}

fn mark_feed_viewer_reactions(payload: &mut Value, viewer: &str) {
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
    store_id: Option<String>,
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
    State(st): State<AppState>,
    Query(q): Query<ChannelsQueryParams>,
) -> impl IntoResponse {
    let store_id = q.store_id.clone();
    run_json_for_store(&st, store_id.as_deref(), move |cfg, target| {
        if let Err(err) = crate::plugins::sync_plugin_channels_to_store(
            &target.store,
            cfg.config_path.as_deref(),
            &cfg.plugin_roots,
            &cfg.builtin_plugin_roots,
        ) {
            eprintln!("[ui] sync_plugin_channels_to_store (/api/channels): {err}");
        }
        query_channels(&target.store)
    })
    .await
    .into_response()
}

pub(crate) async fn handle_get_feed(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(q): Query<FeedQueryParams>,
) -> impl IntoResponse {
    let store_id = q.store_id.clone();
    let viewer = crate::auth::resolve_http_caller(&headers).ok().map(|c| {
        crate::api_reactions::primary_reaction_actor(&st.cfg, &headers, &c, &c.principal)
    });
    let thread_root =
        q.thread_root_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let channel = q
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| MAIN_CHANNEL.to_string());

    run_json_for_store(&st, store_id.as_deref(), move |cfg, target| {
        let (status, mut val) = if let Some(root_id) = thread_root.as_deref() {
            query_thread_feed(&target.store, &q, root_id, cfg.stale_after_secs)?
        } else {
            query_channel_feed(&target.store, &q, &channel, cfg.stale_after_secs)?
        };
        if let Some(ref v) = viewer {
            mark_feed_viewer_reactions(&mut val, v);
        }
        Ok((status, val))
    })
    .await
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::{Caller, CommitOp, MemoryBackend};
    use std::sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    };

    #[test]
    fn channel_pagination_is_o_page_on_5k_posts() {
        let clock = Arc::new(AtomicI64::new(0));
        let c2 = Arc::clone(&clock);
        let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
        let store = Store::from_backend(Arc::new(backend));
        let alice = Caller::new("agent:alice");

        for chunk_start in (1..=5000).step_by(500) {
            clock.store(chunk_start as i64, Ordering::Relaxed);
            let ops: Vec<CommitOp> = (chunk_start..(chunk_start + 500))
                .map(|i| CommitOp::PutNode {
                    id: Some(format!("p-{i:04}")),
                    tags: vec!["post".into(), "perfchan".into()],
                    owner: "agent:alice".into(),
                    body: json!({ "text": format!("Post #{i}"), "author": "agent:alice" }),
                })
                .collect();
            store.commit_as(&alice, &[], &ops).unwrap();
        }

        let q1 = FeedQueryParams {
            channel: Some("perfchan".into()),
            limit: Some(30),
            ..Default::default()
        };
        let (st1, v1, stats1) = query_channel_feed_with_stats(&store, &q1, "perfchan")
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st1, StatusCode::OK);
        assert_eq!(v1["channel"], json!(MAIN_CHANNEL));
        assert_eq!(v1["posts"].as_array().unwrap().len(), 30);
        assert_eq!(v1["has_more"], json!(true));
        assert!(stats1.node_tag_batches <= 2);
        assert!(stats1.node_gets <= 35, "expected O(page) node_gets, got {stats1:?}");
        assert!(stats1.edge_lists <= 35, "expected O(page) edge_lists, got {stats1:?}");

        let nc = &v1["next_cursor"];
        let q2 = FeedQueryParams {
            channel: Some("perfchan".into()),
            limit: Some(30),
            before_ts: nc["before_ts"].as_i64(),
            before_id: nc["before_id"].as_str().map(str::to_string),
            ..Default::default()
        };
        let (st2, v2, stats2) = query_channel_feed_with_stats(&store, &q2, "perfchan")
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st2, StatusCode::OK);
        let p1_ids: HashSet<&str> =
            v1["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
        let p2_ids: Vec<&str> =
            v2["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(p2_ids.len(), 30);
        assert!(p2_ids.iter().all(|id| !p1_ids.contains(id)));
        assert!(stats2.node_tag_batches <= 2);
        assert!(stats2.node_gets <= 35);
    }

    #[test]
    fn single_main_channel_merges_legacy_channels_preserves_threads_and_excludes_internal() {
        let clock = Arc::new(AtomicI64::new(100));
        let c2 = Arc::clone(&clock);
        let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
        let store = Store::from_backend(Arc::new(backend));
        let alice = Caller::new("human:alice");

        let commit = |ts: i64, id: &str, tags: Vec<&str>, body: Value| {
            clock.store(ts, Ordering::Relaxed);
            store
                .commit_as(
                    &alice,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: tags.into_iter().map(str::to_string).collect(),
                        owner: "human:alice".into(),
                        body,
                    }],
                )
                .unwrap();
        };

        commit(
            101,
            "m-general",
            vec!["post", "general"],
            json!({"text": "legacy general", "channel": "general"}),
        );
        commit(
            102,
            "m-ui",
            vec!["post", "ui-polish"],
            json!({"text": "legacy ui", "channel": "ui-polish"}),
        );
        commit(
            103,
            "m-imp",
            vec!["message", "channel:impromptu"],
            json!({"text": "legacy impromptu", "channel": "impromptu"}),
        );
        clock.store(104, Ordering::Relaxed);
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("m-reply".into()),
                        tags: vec!["post".into()],
                        owner: "human:alice".into(),
                        body: json!({"text": "threaded reply", "parent_id": "m-general"}),
                    },
                    CommitOp::PutEdge {
                        actor: "human:alice".into(),
                        src: "m-reply".into(),
                        dst: impromptu_store::Handle::Node("m-general".into()),
                        kind: Some("replies_to".into()),
                    },
                ],
            )
            .unwrap();
        commit(
            105,
            "m-reply-no-edge",
            vec!["post"],
            json!({"text": "body-only reply", "parent_id": "m-general"}),
        );
        commit(106, "m-fb", vec!["post", "feedback"], json!({"text": "should not leak"}));
        commit(
            107,
            "m-main",
            vec!["message", "channel:main"],
            json!({"text": "new main", "channel": "main"}),
        );

        let (st, v, _) = query_channel_feed_with_stats(
            &store,
            &FeedQueryParams {
                channel: Some("ui-polish".into()),
                limit: Some(20),
                ..Default::default()
            },
            "ui-polish",
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["channel"], json!(MAIN_CHANNEL));
        let ids: Vec<&str> =
            v["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["m-general", "m-ui", "m-imp", "m-main"]);

        let (tst, tv) = query_thread_feed(
            &store,
            &FeedQueryParams::default(),
            "m-general",
            DEFAULT_STALE_AFTER_SECS,
        )
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(tst, StatusCode::OK);
        let reply_ids: Vec<&str> =
            tv["replies"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(reply_ids, vec!["m-reply"]);
    }

    #[test]
    fn post_consolidation_feed_preserves_order_and_excludes_post_task_note() {
        let clock = Arc::new(AtomicI64::new(1000));
        let c2 = Arc::clone(&clock);
        let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
        let store = Store::from_backend(Arc::new(backend));
        let alice = Caller::new("human:alice");
        let commit = |ts: i64, id: &str, tags: Vec<&str>, body: Value| {
            clock.store(ts, Ordering::Relaxed);
            store
                .commit_as(
                    &alice,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: tags.into_iter().map(str::to_string).collect(),
                        owner: "human:alice".into(),
                        body,
                    }],
                )
                .unwrap();
        };
        commit(1000, "p1", vec!["post", "ui-polish"], json!({"text": "old post", "channel": "ui-polish"}));
        commit(1500, "p-task", vec!["post", "task"], json!({"text": "task-post"}));
        commit(1600, "p-note", vec!["post", "note"], json!({"text": "note-post"}));
        commit(2000, "m1", vec!["message", "channel:ops"], json!({"body": "msg 1", "channel": "ops"}));
        commit(3000, "m2", vec!["message", "channel:main"], json!({"body": "msg 2", "channel": "main"}));

        clock.store(4000, Ordering::Relaxed);
        let rep = impromptu_swarm::consolidate_main_channel(&store).unwrap();
        assert_eq!(rep.migrated_messages, 2);

        let (st1, v1, _) = query_channel_feed_with_stats(
            &store,
            &FeedQueryParams { limit: Some(2), ..Default::default() },
            MAIN_CHANNEL,
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st1, StatusCode::OK);
        let p1_ids: Vec<&str> =
            v1["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(p1_ids, vec!["m1", "m2"]);
        assert_eq!(v1["has_more"], json!(true));

        let nc = &v1["next_cursor"];
        let (st2, v2, _) = query_channel_feed_with_stats(
            &store,
            &FeedQueryParams {
                limit: Some(2),
                before_ts: nc["before_ts"].as_i64(),
                before_id: nc["before_id"].as_str().map(str::to_string),
                ..Default::default()
            },
            MAIN_CHANNEL,
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st2, StatusCode::OK);
        let p2_ids: Vec<&str> =
            v2["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(p2_ids, vec!["p1"]);
        assert_eq!(v2["has_more"], json!(false));
        assert_eq!(v2["posts"][0]["body"]["created_at"], json!(1000));
    }

    #[test]
    fn channel_and_thread_feed_attach_live_activity_and_clear_on_end_or_stale() {
        use impromptu_store::{Caller, MemoryBackend, NodePutReq};
        use impromptu_swarm::{
            actor_upsert, configure_swarm_store, promote_turn_activity, record_turn_end,
            record_turn_start, ActorUpsertReq,
        };
        use std::sync::atomic::{AtomicI64, Ordering};
        use std::sync::Arc;

        let clk = Arc::new(AtomicI64::new(1_700_000_000_000));
        let c = Arc::clone(&clk);
        let store = Store::from_backend(Arc::new(
            MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))),
        ));
        configure_swarm_store(&store);
        let alice = Caller::human("alice").unwrap();
        actor_upsert(
            &store,
            &alice,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        for (id, ts) in [("m-idle", 1_000), ("m-active", 2_000)] {
            store
                .node_put(
                    &alice,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec![MESSAGE_TAG.into()],
                        body: json!({ "body": id, "created_at": ts }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }

        record_turn_start(&store, "lead", &json!({ "node_id": "m-active" }), None).unwrap();
        let (_, v, _) =
            query_channel_feed_with_opts(&store, &FeedQueryParams::default(), MAIN_CHANNEL, 60)
                .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        let posts = v["posts"].as_array().unwrap();
        let idle = posts.iter().find(|p| p["id"] == "m-idle").unwrap();
        let active = posts.iter().find(|p| p["id"] == "m-active").unwrap();
        assert_eq!(idle["activity"], Value::Null);
        assert_eq!(active["activity"], json!({ "phase": "looking", "agents": ["lead"] }));

        promote_turn_activity(&store, "lead").unwrap();
        let (_, tv) = query_thread_feed(&store, &FeedQueryParams::default(), "m-active", 60)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(tv["root"]["activity"], json!({ "phase": "working", "agents": ["lead"] }));

        // Exceeding stale_after_secs (60s) hides stale activity without mutating the store.
        clk.fetch_add(61_000, Ordering::SeqCst);
        let (_, stale_v) = query_thread_feed(&store, &FeedQueryParams::default(), "m-active", 60)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(stale_v["root"]["activity"], Value::Null);

        // Fresh heartbeat + record_turn_end clears immediately.
        clk.fetch_sub(60_000, Ordering::SeqCst);
        record_turn_end(&store, "lead", None).unwrap();
        let (_, done_v) = query_thread_feed(&store, &FeedQueryParams::default(), "m-active", 60)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(done_v["root"]["activity"], Value::Null);
        assert_eq!(done_v["thread_activity"], Value::Null);

        // Reply-level activity attaches strictly to the active reply in thread feed while
        // channel feed rolls up to the parent root with a sticky first-in primary slot.
        actor_upsert(
            &store,
            &alice,
            ActorUpsertReq {
                id: Some("worker1".into()),
                handles: vec!["agent:worker1".into(), "role:worker".into()],
                ..Default::default()
            },
        )
        .unwrap();
        for (id, ts) in [("r-old", 3_000), ("r-a", 4_000), ("r-b", 5_000)] {
            store
                .node_put(
                    &alice,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec![MESSAGE_TAG.into()],
                        body: json!({ "body": id, "thread_id": "m-active", "reply_to": "m-active", "created_at": ts }),
                        expected_version: None,
                    },
                )
                .unwrap();
            store
                .edge_put_kind(
                    &alice,
                    id,
                    &impromptu_store::Handle::Node("m-active".into()),
                    "reply_to",
                )
                .unwrap();
        }
        record_turn_start(
            &store,
            "lead",
            &json!({ "thread_id": "m-active", "node_id": "r-a" }),
            None,
        )
        .unwrap();
        promote_turn_activity(&store, "lead").unwrap();
        clk.fetch_add(250, Ordering::SeqCst);
        record_turn_start(
            &store,
            "worker1",
            &json!({ "thread_id": "m-active", "node_id": "r-b" }),
            None,
        )
        .unwrap();
        promote_turn_activity(&store, "worker1").unwrap();

        let (_, rv) = query_thread_feed(&store, &FeedQueryParams::default(), "m-active", 60)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(rv["root"]["activity"], Value::Null);
        assert_eq!(
            rv["thread_activity"],
            json!({ "phase": "working", "agents": ["lead", "worker1"] })
        );
        let replies = rv["replies"].as_array().unwrap();
        let reply_act = |id: &str| replies.iter().find(|r| r["id"] == id).unwrap()["activity"].clone();
        assert_eq!(reply_act("r-old"), Value::Null);
        assert_eq!(reply_act("r-a"), json!({ "phase": "working", "agents": ["lead"] }));
        assert_eq!(reply_act("r-b"), json!({ "phase": "working", "agents": ["worker1"] }));

        let (_, cv, _) =
            query_channel_feed_with_opts(&store, &FeedQueryParams::default(), MAIN_CHANNEL, 60)
                .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        let root_post = cv["posts"].as_array().unwrap().iter().find(|p| p["id"] == "m-active").unwrap();
        assert_eq!(
            root_post["activity"],
            json!({ "phase": "working", "agents": ["lead", "worker1"] })
        );

        record_turn_end(&store, "lead", None).unwrap();
        let (_, cv2, _) =
            query_channel_feed_with_opts(&store, &FeedQueryParams::default(), MAIN_CHANNEL, 60)
                .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        let root_post2 = cv2["posts"].as_array().unwrap().iter().find(|p| p["id"] == "m-active").unwrap();
        assert_eq!(root_post2["activity"], json!({ "phase": "working", "agents": ["worker1"] }));
    }

    #[test]
    fn channel_and_thread_cursor_pagination_handles_ties_live_tail_and_bad_cursor() {
        let clock = Arc::new(AtomicI64::new(5_000));
        let c2 = Arc::clone(&clock);
        let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::SeqCst)));
        let store = Store::from_backend(Arc::new(backend));
        let alice = Caller::new("human:alice");

        // 7 channel roots sharing the exact same millisecond (5_000), plus mixed ASCII case/order.
        let mut expected_roots = vec!["m-A", "m-B", "m-a", "m-b", "m-c", "m-d", "m-e"];
        expected_roots.sort();
        let root_ops: Vec<CommitOp> = expected_roots
            .iter()
            .map(|id| CommitOp::PutNode {
                id: Some((*id).to_string()),
                tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                owner: "human:alice".into(),
                body: json!({ "body": format!("root {id}") }),
            })
            .collect();
        store.commit_as(&alice, &[], &root_ops).unwrap();

        // Edit the oldest root at a later timestamp; immutable node_tag_index created_at stays 5_000.
        clock.store(9_000, Ordering::SeqCst);
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("m-A".into()),
                    tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "root m-A edited" }),
                }],
            )
            .unwrap();

        // 5 replies to m-e sharing the exact same millisecond (6_000).
        clock.store(6_000, Ordering::SeqCst);
        let expected_replies = vec!["r-1", "r-2", "r-3", "r-4", "r-5"];
        let mut rep_ops = Vec::new();
        for id in &expected_replies {
            rep_ops.push(CommitOp::PutNode {
                id: Some((*id).to_string()),
                tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                owner: "human:alice".into(),
                body: json!({ "body": format!("reply {id}"), "thread_id": "m-e" }),
            });
            rep_ops.push(CommitOp::PutEdge {
                actor: "human:alice".into(),
                src: (*id).to_string(),
                dst: impromptu_store::Handle::Node("m-e".into()),
                kind: Some("reply_to".into()),
            });
        }
        store.commit_as(&alice, &[], &rep_ops).unwrap();

        // before_id without before_ts must fail fast with 400 Bad Request on both endpoints.
        let bad = FeedQueryParams { before_id: Some("m-c".into()), ..Default::default() };
        assert_eq!(
            query_channel_feed(&store, &bad, MAIN_CHANNEL, 60).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            query_thread_feed(&store, &bad, "m-e", 60).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );

        // Page backward through channel roots (limit=3), inserting a live tail message mid-walk.
        let mut collected_roots: Vec<String> = Vec::new();
        let mut cursor: Option<(i64, String)> = None;
        let mut pages = 0usize;
        let mut edited_created_at = None;
        loop {
            let q = FeedQueryParams {
                limit: Some(3),
                before_ts: cursor.as_ref().map(|c| c.0),
                before_id: cursor.as_ref().map(|c| c.1.clone()),
                ..Default::default()
            };
            let (_, val) = query_channel_feed(&store, &q, MAIN_CHANNEL, 60)
                .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
            let posts = val["posts"].as_array().unwrap();
            let mut page_ids = Vec::new();
            for p in posts {
                let id = p["id"].as_str().unwrap().to_string();
                if id == "m-A" {
                    edited_created_at = p["created_at"].as_i64();
                }
                page_ids.push(id);
            }
            page_ids.extend(collected_roots);
            collected_roots = page_ids;
            pages += 1;
            if pages == 1 {
                clock.store(12_000, Ordering::SeqCst);
                store
                    .commit_as(
                        &alice,
                        &[],
                        &[CommitOp::PutNode {
                            id: Some("m-live".into()),
                            tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                            owner: "human:alice".into(),
                            body: json!({ "body": "live tail" }),
                        }],
                    )
                    .unwrap();
            }
            if val["has_more"] == json!(true) {
                let nc = &val["next_cursor"];
                cursor = Some((
                    nc["before_ts"].as_i64().unwrap(),
                    nc["before_id"].as_str().unwrap().to_string(),
                ));
            } else {
                assert_eq!(val["next_cursor"], Value::Null);
                break;
            }
            assert!(pages <= 5, "channel cursor failed to terminate");
        }
        assert_eq!(pages, 3);
        assert_eq!(collected_roots, expected_roots);
        assert_eq!(edited_created_at, Some(5_000));

        // Page backward through tied thread replies (limit=2), inserting a live reply mid-walk.
        let mut collected_replies: Vec<String> = Vec::new();
        let mut rcur: Option<(i64, String)> = None;
        let mut rpages = 0usize;
        loop {
            let q = FeedQueryParams {
                limit: Some(2),
                before_ts: rcur.as_ref().map(|c| c.0),
                before_id: rcur.as_ref().map(|c| c.1.clone()),
                ..Default::default()
            };
            let (_, val) = query_thread_feed(&store, &q, "m-e", 60)
                .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
            assert_eq!(val["root"]["created_at"], json!(5_000));
            let mut page_ids: Vec<String> = val["replies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    assert_eq!(r["created_at"], json!(6_000));
                    r["id"].as_str().unwrap().to_string()
                })
                .collect();
            page_ids.extend(collected_replies);
            collected_replies = page_ids;
            rpages += 1;
            if rpages == 1 {
                clock.store(13_000, Ordering::SeqCst);
                store
                    .commit_as(
                        &alice,
                        &[],
                        &[
                            CommitOp::PutNode {
                                id: Some("r-live".into()),
                                tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                                owner: "human:alice".into(),
                                body: json!({ "body": "live reply", "thread_id": "m-e" }),
                            },
                            CommitOp::PutEdge {
                                actor: "human:alice".into(),
                                src: "r-live".into(),
                                dst: impromptu_store::Handle::Node("m-e".into()),
                                kind: Some("reply_to".into()),
                            },
                        ],
                    )
                    .unwrap();
            }
            if val["has_more"] == json!(true) {
                let nc = &val["next_cursor"];
                rcur = Some((
                    nc["before_ts"].as_i64().unwrap(),
                    nc["before_id"].as_str().unwrap().to_string(),
                ));
            } else {
                assert_eq!(val["next_cursor"], Value::Null);
                break;
            }
            assert!(rpages <= 5, "thread cursor failed to terminate");
        }
        assert_eq!(rpages, 3);
        assert_eq!(collected_replies, expected_replies);
    }

    #[test]
    fn thread_feed_resolves_nested_reply_id_routed_channel_and_deleted_404() {
        let clock = Arc::new(AtomicI64::new(1000));
        let c2 = Arc::clone(&clock);
        let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
        let store = Store::from_backend(Arc::new(backend));
        let alice = Caller::new("human:alice");

        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("channel:impromptu".into()),
                        tags: vec!["channel".into(), "user_channel".into()],
                        owner: "human:alice".into(),
                        body: json!({ "name": "impromptu", "label": "impromptu", "source": "user" }),
                    },
                    CommitOp::PutNode {
                        id: Some("task-99".into()),
                        tags: vec!["task".into(), "channel:impromptu".into()],
                        owner: "human:alice".into(),
                        body: json!({ "title": "Old task", "channel": "impromptu" }),
                    },
                    CommitOp::PutNode {
                        id: Some("old-root".into()),
                        tags: vec!["message".into()],
                        owner: "human:alice".into(),
                        body: json!({ "text": "Old root", "node_id": "task-99", "created_at": 1000 }),
                    },
                    CommitOp::PutEdge {
                        actor: "human:alice".into(),
                        src: "old-root".into(),
                        dst: impromptu_store::Handle::Node("task-99".into()),
                        kind: None,
                    },
                ],
            )
            .unwrap();
        clock.store(1001, Ordering::Relaxed);
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("r1".into()),
                        tags: vec!["message".into()],
                        owner: "human:alice".into(),
                        body: json!({ "text": "Reply 1", "reply_to": "old-root", "created_at": 1001 }),
                    },
                    CommitOp::PutEdge {
                        actor: "human:alice".into(),
                        src: "r1".into(),
                        dst: impromptu_store::Handle::Node("old-root".into()),
                        kind: Some("reply_to".into()),
                    },
                ],
            )
            .unwrap();
        clock.store(1002, Ordering::Relaxed);
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("r2".into()),
                        tags: vec!["message".into()],
                        owner: "human:alice".into(),
                        body: json!({ "text": "Nested reply 2", "reply_to": "r1", "created_at": 1002 }),
                    },
                    CommitOp::PutEdge {
                        actor: "human:alice".into(),
                        src: "r2".into(),
                        dst: impromptu_store::Handle::Node("r1".into()),
                        kind: Some("reply_to".into()),
                    },
                ],
            )
            .unwrap();

        let (st, v) = query_thread_feed(&store, &FeedQueryParams::default(), "r2", DEFAULT_STALE_AFTER_SECS)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["thread_root_id"], json!("old-root"));
        assert_eq!(v["channel"], json!("impromptu"));
        assert_eq!(v["root"]["id"], json!("old-root"));
        let r_ids: Vec<&str> = v["replies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["id"].as_str().unwrap())
            .collect();
        assert_eq!(r_ids, vec!["r1", "r2"]);

        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::DeleteNode {
                    id: "old-root".into(),
                    actor: alice.principal.clone(),
                }],
            )
            .unwrap();
        let err = query_thread_feed(&store, &FeedQueryParams::default(), "old-root", DEFAULT_STALE_AFTER_SECS)
            .unwrap_err();
        assert_eq!(err.0, StatusCode::NOT_FOUND);
    }

    #[test]
    fn channel_feed_hides_escalation_replies_from_root_and_shows_in_thread() {
        let clock = Arc::new(AtomicI64::new(1000));
        let c2 = Arc::clone(&clock);
        let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
        let store = Store::from_backend(Arc::new(backend));
        let human = Caller::new("human:owner");
        let lead = Caller::new("agent:lead");
        let root_id = "msg-01a29a13-9c20-7019-b8fb-d1eb19c5a1ff";
        store
            .commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("channel:jax-native".into()),
                        tags: vec!["channel".into(), "user_channel".into()],
                        owner: human.principal.clone(),
                        body: json!({ "name": "jax-native", "label": "jax-native", "source": "user" }),
                    },
                    CommitOp::PutNode {
                        id: Some(root_id.into()),
                        tags: vec!["message".into(), "channel:jax-native".into()],
                        owner: human.principal.clone(),
                        body: json!({ "body": "Root question", "channel": "jax-native", "created_at": 1000 }),
                    },
                ],
            )
            .unwrap();
        clock.store(1001, Ordering::Relaxed);
        store
            .commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("r1".into()),
                        tags: vec!["message".into(), "channel:jax-native".into()],
                        owner: human.principal.clone(),
                        body: json!({
                            "body": "Follow-up reply",
                            "channel": "jax-native",
                            "node_id": root_id,
                            "thread_id": root_id,
                            "created_at": 1001
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: human.principal.clone(),
                        src: "r1".into(),
                        dst: impromptu_store::Handle::Node(root_id.into()),
                        kind: None,
                    },
                ],
            )
            .unwrap();
        clock.store(1002, Ordering::Relaxed);
        store
            .commit_as(
                &lead,
                &[],
                &[
                    // Legacy escalation shape (`thread_id` omitted, `node_id: root_id`)
                    CommitOp::PutNode {
                        id: Some("node-1797884258111-6".into()),
                        tags: vec!["message".into(), "channel:jax-native".into()],
                        owner: lead.principal.clone(),
                        body: json!({
                            "body": "⚠️ **@lead** could not respond (429)",
                            "channel": "jax-native",
                            "node_id": root_id,
                            "created_at": 1002
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: lead.principal.clone(),
                        src: "node-1797884258111-6".into(),
                        dst: impromptu_store::Handle::Node(root_id.into()),
                        kind: None,
                    },
                ],
            )
            .unwrap();
        clock.store(1003, Ordering::Relaxed);
        store
            .commit_as(
                &lead,
                &[],
                &[
                    // Fixed escalation shape (`thread_id: root_id`, `node_id: root_id`)
                    CommitOp::PutNode {
                        id: Some("err-fixed".into()),
                        tags: vec!["message".into(), "channel:jax-native".into()],
                        owner: lead.principal.clone(),
                        body: json!({
                            "body": "⚠️ **@lead** could not respond (503)",
                            "channel": "jax-native",
                            "node_id": root_id,
                            "thread_id": root_id,
                            "created_at": 1003
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: lead.principal.clone(),
                        src: "err-fixed".into(),
                        dst: impromptu_store::Handle::Node(root_id.into()),
                        kind: None,
                    },
                ],
            )
            .unwrap();

        clock.store(1004, Ordering::Relaxed);
        store
            .commit_as(
                &human,
                &[],
                &[CommitOp::PutNode {
                    id: Some("self-root-citing-node".into()),
                    tags: vec!["message".into(), "channel:jax-native".into()],
                    owner: human.principal.clone(),
                    body: json!({
                        "body": "New root post referencing earlier thread",
                        "channel": "jax-native",
                        "thread_id": "self-root-citing-node",
                        "node_id": root_id,
                        "created_at": 1004
                    }),
                }],
            )
            .unwrap();

        let (st, feed, _) = query_channel_feed_with_stats(&store, &FeedQueryParams::default(), "jax-native")
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st, StatusCode::OK);
        let root_ids: Vec<&str> = feed["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["id"].as_str().unwrap())
            .collect();
        assert_eq!(root_ids, vec![root_id, "self-root-citing-node"]);

        let (st, thread) = query_thread_feed(&store, &FeedQueryParams::default(), root_id, DEFAULT_STALE_AFTER_SECS)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st, StatusCode::OK);
        let replies = thread["replies"].as_array().unwrap();
        let reply_ids: Vec<&str> = replies.iter().map(|x| x["id"].as_str().unwrap()).collect();
        assert_eq!(reply_ids, vec!["r1", "node-1797884258111-6", "err-fixed"]);
        assert_eq!(replies[1]["body"]["thread_id"], json!(root_id));
    }

    #[test]
    fn default_limit_is_multi_screen_and_sparse_channels_and_reply_summaries_are_page_scoped() {
        let clock = Arc::new(AtomicI64::new(1000));
        let c2 = Arc::clone(&clock);
        let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
        let store = Store::from_backend(Arc::new(backend));
        let alice = Caller::new("human:alice");
        let lead = Caller::new("agent:lead");
        let worker = Caller::new("agent:worker");
        let reviewer = Caller::new("agent:reviewer");

        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("channel:sparse".into()),
                        tags: vec!["channel".into(), "user_channel".into()],
                        owner: "human:alice".into(),
                        body: json!({ "name": "sparse", "label": "sparse", "source": "user" }),
                    },
                    CommitOp::PutNode {
                        id: Some("channel:imp::flywheel".into()),
                        tags: vec!["channel".into(), "plugin_channel".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "id": "imp::flywheel",
                            "source": "plugin",
                            "plugin": "flywheel",
                            "label": "flywheel",
                            "enabled": true,
                            "show_in_chat": true,
                            "visible": true,
                            "order": 10
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("unrelated-note".into()),
                        tags: vec!["note".into(), "global_only_tag".into()],
                        owner: "human:alice".into(),
                        body: json!({ "title": "not in feed" }),
                    },
                ],
            )
            .unwrap();

        // 3 sparse roots at the very beginning of history (two sharing the same timestamp).
        clock.store(1001, Ordering::Relaxed);
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("sp-a".into()),
                        tags: vec!["message".into(), "channel:sparse".into()],
                        owner: "human:alice".into(),
                        body: json!({ "body": "sparse a", "channel": "sparse" }),
                    },
                    CommitOp::PutNode {
                        id: Some("sp-b".into()),
                        tags: vec!["message".into(), "channel:sparse".into()],
                        owner: "human:alice".into(),
                        body: json!({ "body": "sparse b", "channel": "sparse" }),
                    },
                ],
            )
            .unwrap();
        clock.store(1002, Ordering::Relaxed);
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("sp-c".into()),
                    tags: vec!["message".into(), "channel:sparse".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "sparse c", "channel": "sparse" }),
                }],
            )
            .unwrap();

        // 90 `main` roots (alternating untagged legacy and `channel:main`), plus a task-linked root
        // and a nested thread with a pruned plugin-channel reply subtree on `m-090`.
        for i in 1..=90 {
            clock.store(2000 + (i / 2) as i64, Ordering::Relaxed);
            let tags = if i % 2 == 0 {
                vec!["message".into(), "channel:main".into()]
            } else {
                vec!["message".into()]
            };
            store
                .commit_as(
                    &alice,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(format!("m-{i:03}")),
                        tags,
                        owner: "human:alice".into(),
                        body: json!({ "body": format!("main #{i}") }),
                    }],
                )
                .unwrap();
        }

        // 90 replies on `m-090` (including nested reply + 4 distinct authors) + 1 flywheel reply
        // subtree that must be excluded from `main`'s reply_summaries and thread feed.
        for i in 1..=90 {
            clock.store(3000 + (i / 2) as i64, Ordering::Relaxed);
            let caller = match i {
                1 => &lead,
                2 => &worker,
                3 => &reviewer,
                _ => &alice,
            };
            let parent = if i == 90 { "mr-089".to_string() } else { "m-090".to_string() };
            let rid = format!("mr-{i:03}");
            store
                .commit_as(
                    caller,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(rid.clone()),
                            tags: vec!["message".into(), "channel:main".into()],
                            owner: caller.principal.clone(),
                            body: json!({ "body": format!("rep #{i}"), "reply_to": parent }),
                        },
                        CommitOp::PutEdge {
                            actor: caller.principal.clone(),
                            src: rid,
                            dst: impromptu_store::Handle::Node(parent),
                            kind: Some("reply_to".into()),
                        },
                    ],
                )
                .unwrap();
        }
        clock.store(3500, Ordering::Relaxed);
        store
            .commit_as(
                &lead,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("mr-fw".into()),
                        tags: vec!["message".into(), "channel:imp::flywheel".into()],
                        owner: "agent:lead".into(),
                        body: json!({ "body": "fw", "channel": "imp::flywheel", "reply_to": "m-090" }),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:lead".into(),
                        src: "mr-fw".into(),
                        dst: impromptu_store::Handle::Node("m-090".into()),
                        kind: Some("reply_to".into()),
                    },
                    CommitOp::PutNode {
                        id: Some("mr-fw-child".into()),
                        tags: vec!["message".into()],
                        owner: "agent:lead".into(),
                        body: json!({ "body": "under fw", "reply_to": "mr-fw" }),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:lead".into(),
                        src: "mr-fw-child".into(),
                        dst: impromptu_store::Handle::Node("mr-fw".into()),
                        kind: Some("reply_to".into()),
                    },
                ],
            )
            .unwrap();

        // 120 newer flywheel roots + 1 reply on `m-001` (not on page 1 -> omitted from page 1 summaries).
        clock.store(4000, Ordering::Relaxed);
        store
            .commit_as(
                &lead,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("mr-old".into()),
                        tags: vec!["message".into()],
                        owner: "agent:lead".into(),
                        body: json!({ "body": "old reply", "reply_to": "m-001" }),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:lead".into(),
                        src: "mr-old".into(),
                        dst: impromptu_store::Handle::Node("m-001".into()),
                        kind: Some("reply_to".into()),
                    },
                ],
            )
            .unwrap();
        let fw_ops: Vec<CommitOp> = (1..=120)
            .map(|i| CommitOp::PutNode {
                id: Some(format!("fw-{i:03}")),
                tags: vec!["message".into(), "channel:imp::flywheel".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": format!("fw #{i}"), "channel": "imp::flywheel" }),
            })
            .collect();
        clock.store(5000, Ordering::Relaxed);
        store.commit_as(&lead, &[], &fw_ops).unwrap();

        // Default channel feed returns 75 roots (multi-screen), then remaining 15 with zero gaps/dupes.
        let (st1, m1, stats1) =
            query_channel_feed_with_stats(&store, &FeedQueryParams::default(), "main")
                .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st1, StatusCode::OK);
        let p1: Vec<&str> =
            m1["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(p1.len(), DEFAULT_CHANNEL_LIMIT);
        assert_eq!(DEFAULT_CHANNEL_LIMIT, 75);
        assert_eq!(m1["has_more"], json!(true));
        assert_eq!(stats1.node_tag_batches, 1);
        assert!(stats1.node_gets <= 76, "got {stats1:?}");
        // Page-scoped tags exclude unrelated global tags.
        let tag_names: Vec<&str> =
            m1["tags"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(!tag_names.contains(&"global_only_tag"), "tags leaked globally: {tag_names:?}");
        assert!(!tag_names.contains(&"channel:imp::flywheel"), "tags leaked: {tag_names:?}");
        // Page-scoped reply_summaries cover m-090 (pruning mr-fw & mr-fw-child), omit off-page m-001.
        let sum90 = &m1["reply_summaries"]["m-090"];
        assert_eq!(sum90["count"], json!(90));
        assert_eq!(sum90["last_reply_id"], json!("mr-090"));
        assert_eq!(sum90["last_reply_at"], json!(3045));
        assert_eq!(sum90["authors"], json!(["agent:lead", "agent:worker", "agent:reviewer"]));
        assert!(m1["reply_summaries"].get("m-001").is_none());

        let nc = &m1["next_cursor"];
        let (_, m2, _) = query_channel_feed_with_stats(
            &store,
            &FeedQueryParams {
                before_ts: nc["before_ts"].as_i64(),
                before_id: nc["before_id"].as_str().map(str::to_string),
                ..Default::default()
            },
            "main",
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(m2["has_more"], json!(false));
        assert!(m2["next_cursor"].is_null());
        assert_eq!(m2["reply_summaries"]["m-001"]["count"], json!(1));
        let mut all_main: Vec<String> = m2["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect();
        all_main.extend(p1.iter().map(|s| (*s).to_string()));
        let expected_main: Vec<String> = (1..=90).map(|i| format!("m-{i:03}")).collect();
        assert_eq!(all_main, expected_main);

        // Sparse channel fetches all 3 roots across a tie-breaking boundary with bounded stats.
        let (_, sp1, sp_stats) = query_channel_feed_with_stats(
            &store,
            &FeedQueryParams { limit: Some(2), ..Default::default() },
            "sparse",
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(sp1["has_more"], json!(true));
        assert_eq!(sp_stats.node_tag_batches, 1);
        assert_eq!(sp_stats.node_gets, 3);
        let sp1_ids: Vec<&str> =
            sp1["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(sp1_ids, vec!["sp-b", "sp-c"]);
        let snc = &sp1["next_cursor"];
        let (_, sp2, _) = query_channel_feed_with_stats(
            &store,
            &FeedQueryParams {
                limit: Some(2),
                before_ts: snc["before_ts"].as_i64(),
                before_id: snc["before_id"].as_str().map(str::to_string),
                ..Default::default()
            },
            "sparse",
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(sp2["has_more"], json!(false));
        let sp2_ids: Vec<&str> =
            sp2["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(sp2_ids, vec!["sp-a"]);

        // Default thread feed returns 75 newest replies, then remaining 15, excluding flywheel subtree.
        let (_, t1) = query_thread_feed(
            &store,
            &FeedQueryParams::default(),
            "m-090",
            DEFAULT_STALE_AFTER_SECS,
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(DEFAULT_THREAD_LIMIT, 75);
        assert_eq!(t1["replies"].as_array().unwrap().len(), 75);
        assert_eq!(t1["has_more"], json!(true));
        let tnc = &t1["next_cursor"];
        let (_, t2) = query_thread_feed(
            &store,
            &FeedQueryParams {
                before_ts: tnc["before_ts"].as_i64(),
                before_id: tnc["before_id"].as_str().map(str::to_string),
                ..Default::default()
            },
            "m-090",
            DEFAULT_STALE_AFTER_SECS,
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(t2["has_more"], json!(false));
        let mut all_rep: Vec<String> = t2["replies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect();
        all_rep.extend(
            t1["replies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_str().unwrap().to_string()),
        );
        let expected_rep: Vec<String> = (1..=90).map(|i| format!("mr-{i:03}")).collect();
        assert_eq!(all_rep, expected_rep);
    }

    #[test]
    fn feed_and_thread_project_bounded_bidirectional_provenance() {
        use impromptu_swarm::{configure_swarm_store, reply_in_store, ReplyReq};
        use impromptu_tasks::{
            create_task_in_store, update_task_in_store, TaskCreateReq, TaskStatus, TaskUpdateReq,
            TasksConfig,
        };

        let cfg = TasksConfig::default();
        let clock = Arc::new(AtomicI64::new(1_000));
        let c2 = Arc::clone(&clock);
        let store = Store::from_backend(Arc::new(
            MemoryBackend::new().with_clock(Arc::new(move || c2.fetch_add(10, Ordering::Relaxed))),
        ));
        configure_swarm_store(&store);
        let alice = Caller::new("human:alice");
        let lead = Caller::new("agent:lead");

        // Seed 20 older roots (including one with a linked task outside page 1).
        let old_msg = reply_in_store(
            &store,
            &alice,
            ReplyReq { body: "Old request".into(), ..Default::default() },
        )
        .unwrap()
        .message;
        create_task_in_store(
            &store,
            &lead,
            TaskCreateReq {
                id: Some("t-old".into()),
                title: "Old task".into(),
                origin_message_id: Some(old_msg.id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        for i in 0..18 {
            reply_in_store(
                &store,
                &alice,
                ReplyReq { body: format!("Filler {i}"), ..Default::default() },
            )
            .unwrap();
        }

        let root = reply_in_store(
            &store,
            &alice,
            ReplyReq { body: "Build live provenance".into(), ..Default::default() },
        )
        .unwrap()
        .message;
        let rep = reply_in_store(
            &store,
            &alice,
            ReplyReq {
                thread_id: Some(root.id.clone()),
                body: "Include back-links".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .message;
        let t_root = create_task_in_store(
            &store,
            &lead,
            TaskCreateReq {
                id: Some("t-live".into()),
                title: "Live provenance".into(),
                origin_message_id: Some(root.id.clone()),
                origins: vec![rep.id.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        update_task_in_store(
            &store,
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: "t-live".into(),
                status: Some(TaskStatus::InProgress),
                active_form: Some("Wiring api_feed".into()),
                ..Default::default()
            },
        )
        .unwrap();

        // Channel page of size 5 inspects provenance strictly for the 5 returned posts.
        let (st, page, stats) = query_channel_feed_with_stats(
            &store,
            &FeedQueryParams { limit: Some(5), ..Default::default() },
            "main",
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st, StatusCode::OK);
        assert_eq!(stats.provenance_lookups, 5);
        let dg = page["derived_goals"].as_object().unwrap();
        assert!(!dg.contains_key(&old_msg.id), "off-page message must not be projected");
        let root_dg = dg.get(&root.id).unwrap().as_array().unwrap();
        assert_eq!(root_dg.len(), 1);
        assert_eq!(root_dg[0]["id"], json!("t-live"));
        assert_eq!(root_dg[0]["status"], json!("in_progress"));
        assert_eq!(root_dg[0]["active_form"], json!("Wiring api_feed"));

        // Human thread feed exposes both root & reply `derived_goals` without leaking task audit posts.
        let (_, hthread) =
            query_thread_feed(&store, &FeedQueryParams::default(), &root.id, DEFAULT_STALE_AFTER_SECS)
                .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(hthread["replies"].as_array().unwrap().len(), 1);
        assert_eq!(hthread["derived_goals"][&root.id][0]["id"], json!("t-live"));
        assert_eq!(hthread["derived_goals"][&rep.id][0]["id"], json!("t-live"));
        assert_eq!(hthread["thread_origins"], json!([]));

        // Task thread exposes `thread_origins` linking back to the human message, and flags deletion.
        let task_tid = t_root.task.thread_id.clone().unwrap_or_else(|| t_root.task.id.clone());
        let (_, tthread) =
            query_thread_feed(&store, &FeedQueryParams::default(), &task_tid, DEFAULT_STALE_AFTER_SECS)
                .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        let origins = tthread["thread_origins"].as_array().unwrap();
        assert_eq!(origins.len(), 2);
        assert_eq!(origins[0]["message_id"], json!(root.id));
        assert_eq!(origins[0]["primary"], json!(true));
        assert_eq!(origins[0]["snippet"], json!("Build live provenance"));
        assert_eq!(origins[1]["message_id"], json!(rep.id));
        assert_eq!(origins[1]["thread_id"], json!(root.id));

        store.node_delete(&alice, &root.id, None).unwrap();
        let (_, tthread_after) =
            query_thread_feed(&store, &FeedQueryParams::default(), &task_tid, DEFAULT_STALE_AFTER_SECS)
                .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(tthread_after["thread_origins"][0]["deleted"], json!(true));
        assert!(tthread_after["thread_origins"][1].get("deleted").is_none());
    }

    #[test]
    fn channel_feed_head_ts_covers_off_page_replies_and_clock_skew_in_one_page() {
        let clock = Arc::new(AtomicI64::new(1_000));
        let c2 = Arc::clone(&clock);
        let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
        let store = Store::from_backend(Arc::new(backend));
        let lead = Caller::new("agent:lead");
        let worker = Caller::new("agent:worker");

        // Older root (page 2 under limit=1) and newer root (page 1).
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some("r-old".into()),
                    tags: vec!["message".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "old root" }),
                }],
            )
            .unwrap();
        clock.store(2_000, Ordering::Relaxed);
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some("r-new".into()),
                    tags: vec!["message".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "new root" }),
                }],
            )
            .unwrap();

        // Reply on off-page `r-old` arrives far after `r-new`.
        clock.store(5_000, Ordering::Relaxed);
        store
            .commit_as(
                &worker,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("rep-old-1".into()),
                        tags: vec!["message".into()],
                        owner: "agent:worker".into(),
                        body: json!({ "body": "late reply", "reply_to": "r-old" }),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:worker".into(),
                        src: "rep-old-1".into(),
                        dst: impromptu_store::Handle::Node("r-old".into()),
                        kind: Some("reply_to".into()),
                    },
                ],
            )
            .unwrap();

        // Even if the clock steps backward, `head_ts` still covers `rep-old-1` from the tag probe.
        clock.store(4_500, Ordering::Relaxed);
        let (st, p1) = query_channel_feed(
            &store,
            &FeedQueryParams { limit: Some(1), ..Default::default() },
            MAIN_CHANNEL,
            60,
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(st, StatusCode::OK);
        assert_eq!(p1["posts"].as_array().unwrap().len(), 1);
        assert_eq!(p1["posts"][0]["id"], json!("r-new"));
        assert!(p1["reply_summaries"].get("r-old").is_none());
        assert_eq!(p1["head_ts"], json!(5_000));

        // When the clock advances (e.g. after a later edge/edit), `head_ts` reflects `now_ms`,
        // while a subsequent commit at 6_001 remains strictly above the sampled `head_ts`.
        clock.store(6_000, Ordering::Relaxed);
        let (_, p2) = query_channel_feed(
            &store,
            &FeedQueryParams { limit: Some(1), ..Default::default() },
            MAIN_CHANNEL,
            60,
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(p2["head_ts"], json!(6_000));

        clock.store(6_001, Ordering::Relaxed);
        store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some("r-after".into()),
                    tags: vec!["message".into()],
                    owner: "agent:worker".into(),
                    body: json!({ "body": "after mark" }),
                }],
            )
            .unwrap();
        let (_, p3) = query_channel_feed(
            &store,
            &FeedQueryParams { limit: Some(1), ..Default::default() },
            MAIN_CHANNEL,
            60,
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(p3["posts"][0]["created_at"], json!(6_001));
        assert_eq!(p3["head_ts"], json!(6_001));
    }
}
