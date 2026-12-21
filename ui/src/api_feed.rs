//! Cursor-paginated Channel and Thread feed endpoint (`GET /api/feed`) backed directly by
//! `Store` `node_tag_index` and typed `Edge.kind` relations (zero `tags`/`node_tags`/`edge_tags`
//! ORM tables).

use crate::api::{require_ui_roster_admin, run_json_for_store};
use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::multistore::{extract_and_strip_store_id, extract_store_id_param};
use crate::server::{parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use impromptu_store::{list_tag_summaries, Edge, Node, NodeTagEntry, Store};
#[cfg(test)]
use impromptu_swarm::DEFAULT_STALE_AFTER_SECS;
use impromptu_swarm::{
    channel_create, channel_delete, channel_update, channel_usage_counts,
    collect_activity_snapshot, collect_thread_activity, is_excluded_chat_post_node,
    is_non_post_node, list_registered_plugin_channels, list_registered_user_channels,
    parse_channel_name, parse_plugin_channel_node, parse_user_channel_node,
    resolve_about_tag_plugin_channel, resolve_node_channel, resolve_node_plugin_channel,
    ChannelCreateReq, ChannelCrudError, ChannelUpdateReq, RegisteredPluginChannel,
    RegisteredUserChannel, ThreadActivity, ThreadActivityOpts, EDGE_KIND_FORKED_FROM, MAIN_CHANNEL,
    MESSAGE_TAG,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

const DEFAULT_CHANNEL_LIMIT: usize = 30;
const DEFAULT_THREAD_LIMIT: usize = 50;
const MAX_FEED_LIMIT: usize = 100;
const MAX_THREAD_DESCENDANTS: usize = 2000;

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
}

struct DescendantReplies {
    entries: Vec<(i64, Node)>,
    edges: Vec<Edge>,
}

fn load_node_tags_for_nodes(
    store: &Store,
    node_ids: &[String],
) -> Result<Vec<NodeTagEntry>, ApiErr> {
    let mut out = Vec::new();
    for nid in node_ids {
        let entries = store
            .tag_entries(Some(nid), None, None)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        out.extend(entries);
    }
    Ok(out)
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

fn resolve_feed_node_channel(
    store: &Store,
    node: &Node,
    registered: &[RegisteredPluginChannel],
    user_channels: &[RegisteredUserChannel],
    stats: &mut FeedQueryStats,
) -> Result<String, ApiErr> {
    if registered.is_empty() && user_channels.is_empty() {
        return Ok(MAIN_CHANNEL.to_string());
    }
    if let Some(ch) = resolve_node_channel(node, registered, user_channels) {
        return Ok(ch);
    }
    let has_about_routes = registered.iter().any(|rc| !rc.route_about_tags.is_empty());
    if has_about_routes || !user_channels.is_empty() {
        for key in ["node_id", "nodeId", "task_id", "taskId", "about"] {
            if let Some(raw) = node.body.get(key).and_then(Value::as_str) {
                let id = raw.trim().strip_prefix("node:").unwrap_or(raw.trim()).trim();
                if id.is_empty() || id == node.id {
                    continue;
                }
                stats.node_gets += 1;
                if let Some(target) = store
                    .node_get(id)
                    .map_err(|err| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, err))?
                {
                    if let Some(ch) = resolve_node_channel(&target, registered, user_channels)
                        .or_else(|| resolve_about_tag_plugin_channel(&target, registered, true))
                    {
                        return Ok(ch);
                    }
                }
            }
        }
        if let Some(arr) = node.body.get("about").and_then(Value::as_array) {
            for item in arr {
                let Some(raw) = item.as_str() else { continue };
                let id = raw.trim().strip_prefix("node:").unwrap_or(raw.trim()).trim();
                if id.is_empty() || id == node.id {
                    continue;
                }
                stats.node_gets += 1;
                if let Some(target) = store
                    .node_get(id)
                    .map_err(|err| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, err))?
                {
                    if let Some(ch) = resolve_node_channel(&target, registered, user_channels)
                        .or_else(|| resolve_about_tag_plugin_channel(&target, registered, true))
                    {
                        return Ok(ch);
                    }
                }
            }
        }
    }
    Ok(MAIN_CHANNEL.to_string())
}

/// Resolves the reply parent of `node` (if any) and returns the node's outgoing edges so the
/// caller can reuse them without a second `edge_list` query.
fn find_reply_parent(
    store: &Store,
    node: &Node,
    stats: &mut FeedQueryStats,
) -> Result<(Option<Node>, Vec<Edge>), ApiErr> {
    stats.edge_lists += 1;
    let out_edges = store
        .edge_list(Some(&node.id), None)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    for e in &out_edges {
        if is_reply_edge(e) {
            let target_id = &e.dst["node:".len()..];
            let is_untyped = e.kind.trim().is_empty();
            stats.node_gets += 1;
            if let Some(target) = store
                .node_get(target_id)
                .map_err(|err| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, err))?
            {
                // Untyped edges from a task-root audit message to its `task` node express
                // subject linkage, not a reply to a chat parent.
                if !is_untyped || is_thread_parent_node(&target) {
                    return Ok((Some(target), out_edges));
                }
            }
        }
    }
    let reply_ref = node.body["reply_to"]
        .as_str()
        .or_else(|| node.body["replyTo"].as_str())
        .or_else(|| node.body["parent_id"].as_str())
        .or_else(|| node.body["parentId"].as_str())
        .or_else(|| node.body["thread_id"].as_str())
        .or_else(|| node.body["threadId"].as_str())
        .map(str::trim)
        .map(|s| s.strip_prefix("node:").unwrap_or(s))
        .filter(|s| !s.is_empty() && *s != node.id);
    if let Some(target_id) = reply_ref {
        stats.node_gets += 1;
        if let Some(target) = store
            .node_get(target_id)
            .map_err(|err| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, err))?
        {
            return Ok((Some(target), out_edges));
        }
    }
    if let Some(target_id) = node.body["node_id"]
        .as_str()
        .map(str::trim)
        .map(|s| s.strip_prefix("node:").unwrap_or(s))
        .filter(|s| !s.is_empty() && *s != node.id)
    {
        stats.node_gets += 1;
        if let Some(target) = store
            .node_get(target_id)
            .map_err(|err| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, err))?
            .filter(is_thread_parent_node)
        {
            return Ok((Some(target), out_edges));
        }
    }
    Ok((None, out_edges))
}

fn check_reply_and_edges(
    store: &Store,
    node: &Node,
    stats: &mut FeedQueryStats,
) -> Result<(bool, Vec<Edge>), ApiErr> {
    let (parent, out_edges) = find_reply_parent(store, node, stats)?;
    Ok((parent.is_some(), out_edges))
}

/// Walks reply-parent edges/fields up to the thread root (cycle-safe, max 32 hops) so deep-links
/// targeting a reply ID resolve to the enclosing thread root.
fn resolve_thread_root_node(
    store: &Store,
    start_id: &str,
    stats: &mut FeedQueryStats,
) -> Result<Node, ApiErr> {
    stats.node_gets += 1;
    let mut cur = store
        .node_get(start_id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| ApiErr::not_found("thread root not found"))?;
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(cur.id.clone());
    for _ in 0..32 {
        let (parent, _) = find_reply_parent(store, &cur, stats)?;
        let Some(p) = parent.filter(|n| !n.deleted && !visited.contains(&n.id)) else {
            break;
        };
        visited.insert(p.id.clone());
        cur = p;
    }
    Ok(cur)
}

fn fetch_tag_batch(
    store: &Store,
    canonical_tag: &str,
    cursor: Option<(i64, Option<&str>)>,
    batch_limit: usize,
    stats: &mut FeedQueryStats,
) -> Result<(Vec<NodeTagEntry>, bool), ApiErr> {
    stats.node_tag_batches += 1;
    let (before_ts, before_id) = match cursor {
        Some((ts, bid)) => (Some(ts), bid),
        None => (None, None),
    };
    let rows = store
        .tag_entries_page(canonical_tag, before_ts, before_id, Some(batch_limit))
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let exhausted = rows.len() < batch_limit;
    Ok((rows, exhausted))
}

fn collect_descendant_replies(
    store: &Store,
    root_id: &str,
    exclude_plugin_channels: &[RegisteredPluginChannel],
    stats: &mut FeedQueryStats,
) -> Result<DescendantReplies, ApiErr> {
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(root_id.to_string());
    let mut queue: Vec<String> = vec![root_id.to_string()];
    let mut entries: Vec<(i64, Node)> = Vec::new();
    let mut edges: Vec<Edge> = Vec::new();

    while let Some(target_id) = queue.pop() {
        if entries.len() >= MAX_THREAD_DESCENDANTS {
            break;
        }
        let dst = format!("node:{target_id}");
        stats.edge_lists += 1;
        let incoming = store
            .edge_list(None, Some(&dst))
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        for e in incoming {
            if !is_reply_edge(&e) || !visited.insert(e.src.clone()) {
                continue;
            }
            stats.node_gets += 1;
            if let Some(rep) = store
                .node_get(&e.src)
                .map_err(|err| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, err))?
            {
                if is_excluded_from_feed(&rep) {
                    continue;
                }
                if !exclude_plugin_channels.is_empty()
                    && resolve_node_plugin_channel(&rep, exclude_plugin_channels).is_some()
                {
                    // Skip before pushing to `queue` so the entire descendant subtree under a
                    // plugin-channel reply is pruned from `main` threads.
                    continue;
                }
                let edge_ts = e.created_at;
                edges.push(e);
                queue.push(rep.id.clone());
                entries.push((edge_ts, rep));
            }
        }
    }
    Ok(DescendantReplies { entries, edges })
}

fn sort_chrono_entries(entries: &mut [(i64, Node)]) {
    entries.sort_by(|(ta, a), (tb, b)| ta.cmp(tb).then_with(|| a.id.cmp(&b.id)));
}

fn is_before_cursor(ts: i64, id: &str, before_ts: Option<i64>, before_id: Option<&str>) -> bool {
    match before_ts {
        None => true,
        Some(bts) => ts < bts || (ts == bts && before_id.is_some_and(|bid| id < bid)),
    }
}

struct PendingTagEntry {
    entry: NodeTagEntry,
    from_message: bool,
}

fn cmp_pending_entry_desc(a: &PendingTagEntry, b: &PendingTagEntry) -> std::cmp::Ordering {
    b.entry
        .created_at
        .cmp(&a.entry.created_at)
        .then_with(|| b.entry.node_id.cmp(&a.entry.node_id))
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

fn node_with_activity(
    node: Node,
    created_at: Option<i64>,
    activity_by_thread: &BTreeMap<String, ThreadActivity>,
) -> Result<Value, ApiErr> {
    let activity = activity_by_thread.get(&node.id).cloned();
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
    let mut stats = FeedQueryStats::default();
    let limit = q.limit.unwrap_or(DEFAULT_CHANNEL_LIMIT).clamp(1, MAX_FEED_LIMIT);
    let registered = list_registered_plugin_channels(store)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let user_channels = list_registered_user_channels(store)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let effective_channel = resolve_effective_feed_channel(channel, &registered, &user_channels);
    let channels = visible_channel_ids(&registered, &user_channels);
    let all_tags = list_tag_summaries(store, None)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let batch_limit = ((limit + 1) * 3).clamp(64, 500);
    let init_cursor = parse_before_cursor(q)?;
    let mut cur_msg: Option<(i64, Option<String>)> = init_cursor.clone();
    let mut cur_post: Option<(i64, Option<String>)> = init_cursor;
    let mut exhausted_msg = false;
    let mut exhausted_post = false;
    let mut pending: Vec<PendingTagEntry> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut picked_desc: Vec<(i64, Node, Vec<Edge>)> = Vec::with_capacity(limit + 1);

    loop {
        let mut msg_tail: Option<(i64, String)> = None;
        let mut post_tail: Option<(i64, String)> = None;

        if !exhausted_msg {
            let cursor = cur_msg.as_ref().map(|(ts, bid)| (*ts, bid.as_deref()));
            let (batch, ex) = fetch_tag_batch(store, MESSAGE_TAG, cursor, batch_limit, &mut stats)?;
            exhausted_msg = ex;
            if let Some(last) = batch.last() {
                let tail = (last.created_at, last.node_id.clone());
                cur_msg = Some((tail.0, Some(tail.1.clone())));
                msg_tail = Some(tail);
            }
            pending.extend(
                batch.into_iter().map(|entry| PendingTagEntry { entry, from_message: true }),
            );
        }
        if !exhausted_post {
            let cursor = cur_post.as_ref().map(|(ts, bid)| (*ts, bid.as_deref()));
            let (batch, ex) = fetch_tag_batch(store, "post", cursor, batch_limit, &mut stats)?;
            exhausted_post = ex;
            if let Some(last) = batch.last() {
                let tail = (last.created_at, last.node_id.clone());
                cur_post = Some((tail.0, Some(tail.1.clone())));
                post_tail = Some(tail);
            }
            pending.extend(
                batch.into_iter().map(|entry| PendingTagEntry { entry, from_message: false }),
            );
        }

        if pending.is_empty() {
            break;
        }
        pending.sort_by(cmp_pending_entry_desc);

        // Safe floor: we have already seen every entry from both streams >= `safe_floor` (in DESC
        // order), so items strictly newer-or-equal to `safe_floor` can be emitted deterministically.
        let safe_floor: Option<(i64, String)> = match (exhausted_msg, exhausted_post) {
            (true, true) => None,
            (false, true) => msg_tail,
            (true, false) => post_tail,
            (false, false) => match (msg_tail, post_tail) {
                (Some(a), Some(b)) => Some(if a >= b { a } else { b }),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            },
        };

        let mut split_at = pending.len();
        if let Some((ref f_ts, ref f_id)) = safe_floor {
            if let Some(idx) =
                pending.iter().position(|item| (item.entry.created_at, &item.entry.node_id) < (*f_ts, f_id))
            {
                split_at = idx;
            }
        }

        let tail_rest = pending.split_off(split_at);
        let ready = std::mem::replace(&mut pending, tail_rest);

        for item in &ready {
            let nt = &item.entry;
            if seen_ids.contains(&nt.node_id) {
                continue;
            }
            stats.node_gets += 1;
            let Some(node) = store
                .node_get(&nt.node_id)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            else {
                continue;
            };
            // Dual-tagged `["message", "post"]` nodes are emitted solely from their `"post"` index
            // entry so a fresh `"message"` tag never jumps them ahead or duplicates across pages.
            if item.from_message && node.has_tag("post") {
                continue;
            }
            if !seen_ids.insert(nt.node_id.clone()) {
                continue;
            }
            if is_excluded_from_feed(&node) {
                continue;
            }
            let (is_reply, out_edges) = check_reply_and_edges(store, &node, &mut stats)?;
            if is_reply {
                continue;
            }
            let node_channel =
                resolve_feed_node_channel(store, &node, &registered, &user_channels, &mut stats)?;
            if node_channel != effective_channel {
                continue;
            }
            picked_desc.push((nt.created_at, node, out_edges));
            if picked_desc.len() > limit {
                break;
            }
        }

        if picked_desc.len() > limit || (exhausted_msg && exhausted_post && pending.is_empty()) {
            break;
        }
    }

    let has_more = picked_desc.len() > limit;
    if has_more {
        picked_desc.truncate(limit);
    }
    picked_desc.reverse();

    let next_cursor = if has_more {
        picked_desc.first().map(|(ts, n, _)| json!({ "before_ts": ts, "before_id": n.id }))
    } else {
        None
    };

    let post_ids: Vec<String> = picked_desc.iter().map(|(_, p, _)| p.id.clone()).collect();
    let node_tags = load_node_tags_for_nodes(store, &post_ids)?;
    let reactions = impromptu_swarm::reactions_for_messages(store, &post_ids, None)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut edges: Vec<Edge> = Vec::new();
    for (_, _, out) in &picked_desc {
        edges.extend(out.iter().cloned());
    }
    let activity_by_thread = collect_thread_activity(
        store,
        store.now_ms(),
        ThreadActivityOpts { stale_after_secs, ..Default::default() },
    )
    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let posts: Vec<Value> = picked_desc
        .into_iter()
        .map(|(ts, n, _)| node_with_activity(n, Some(ts), &activity_by_thread))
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
            "tags": all_tags,
            "node_tags": node_tags,
            "edges": edges,
            "reactions": reactions,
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
    let mut stats = FeedQueryStats::default();
    let limit = q.limit.unwrap_or(DEFAULT_THREAD_LIMIT).clamp(1, MAX_FEED_LIMIT);
    let root = resolve_thread_root_node(store, root_id, &mut stats)?;
    let resolved_root_id = root.id.clone();

    let registered = list_registered_plugin_channels(store)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let user_channels = list_registered_user_channels(store)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let root_channel =
        resolve_feed_node_channel(store, &root, &registered, &user_channels, &mut stats)?;

    let exclude_channels: &[RegisteredPluginChannel] =
        if root_channel == MAIN_CHANNEL { &registered } else { &[] };
    let DescendantReplies { entries: mut all_replies, edges: mut all_edges } =
        collect_descendant_replies(store, &resolved_root_id, exclude_channels, &mut stats)?;
    sort_chrono_entries(&mut all_replies);

    let cursor = parse_before_cursor(q)?;
    let (before_ts, before_id) = match cursor.as_ref() {
        Some((ts, bid)) => (Some(*ts), bid.as_deref()),
        None => (None, None),
    };
    let filtered: Vec<(i64, Node)> = all_replies
        .into_iter()
        .filter(|(ts, n)| is_before_cursor(*ts, &n.id, before_ts, before_id))
        .collect();
    let has_more = filtered.len() > limit;
    let slice_start = filtered.len().saturating_sub(limit);
    let page_entries = filtered[slice_start..].to_vec();
    let next_cursor = if has_more {
        page_entries.first().map(|(ts, n)| json!({ "before_ts": ts, "before_id": n.id }))
    } else {
        None
    };

    let mut page_ids: HashSet<String> = page_entries.iter().map(|(_, n)| n.id.clone()).collect();
    page_ids.insert(root.id.clone());
    all_edges.retain(|e| page_ids.contains(&e.src));
    let id_vec: Vec<String> = page_ids.into_iter().collect();
    let node_tags = load_node_tags_for_nodes(store, &id_vec)?;
    let root_created_at = node_tags
        .iter()
        .filter(|nt| nt.node_id == root.id && (nt.tag == "post" || nt.tag == MESSAGE_TAG))
        .map(|nt| nt.created_at)
        .min();
    let reactions = impromptu_swarm::reactions_for_messages(store, &id_vec, None)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let snapshot = collect_activity_snapshot(
        store,
        store.now_ms(),
        ThreadActivityOpts { stale_after_secs, ..Default::default() },
    )
    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let thread_activity = snapshot.by_thread.get(&root.id).cloned();
    let root_val = node_with_activity(root, root_created_at, &snapshot.by_message)?;
    let replies_val: Vec<Value> = page_entries
        .into_iter()
        .map(|(ts, n)| node_with_activity(n, Some(ts), &snapshot.by_message))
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
            "edges": all_edges,
            "reactions": reactions,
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
    let req: CreateChannelBody = serde_json::from_value(raw)
        .map_err(|e| ApiErr::bad(format!("invalid channel payload: {e}")))?;
    run_json_for_store(&st, sid.as_deref(), move |cfg, target| {
        require_ui_roster_admin(cfg, &target.store, untrusted, &caller)?;
        let created = channel_create(
            &target.store,
            &caller,
            ChannelCreateReq { name: req.name, description: req.description },
        )
        .map_err(map_channel_crud_err)?;
        let item = user_channel_json(&target.store, &created)?;
        Ok((
            StatusCode::CREATED,
            json!({ "ok": true, "store_id": target.store_id, "channel": item }),
        ))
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
    let req: UpdateChannelBody = serde_json::from_value(raw)
        .map_err(|e| ApiErr::bad(format!("invalid channel update payload: {e}")))?;
    run_json_for_store(&st, sid.as_deref(), move |cfg, target| {
        require_ui_roster_admin(cfg, &target.store, untrusted, &caller)?;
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
        Ok((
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
}
