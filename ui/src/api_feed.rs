//! Cursor-paginated Channel and Thread feed endpoint (`GET /api/feed`) backed directly by
//! `Store` `node_tag_index` and typed `Edge.kind` relations (zero `tags`/`node_tags`/`edge_tags`
//! ORM tables).

use crate::api::run_json_for_store;
use crate::server::{ApiErr, AppState};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use impromptu_store::{list_tag_summaries, Edge, Node, NodeTagEntry, Store};
use impromptu_swarm::{
    is_excluded_chat_post_node, is_non_post_node, EDGE_KIND_FORKED_FROM, MAIN_CHANNEL, MESSAGE_TAG,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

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
    if matches!(kind, "replies_to" | "parent") {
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
    node.deleted || is_non_post_node(node) || is_excluded_chat_post_node(node)
}

/// Evaluates reply status and returns the node's outgoing edges so the caller can reuse them
/// without a second `edge_list` query.
fn check_reply_and_edges(
    store: &Store,
    node: &Node,
    stats: &mut FeedQueryStats,
) -> Result<(bool, Vec<Edge>), ApiErr> {
    stats.edge_lists += 1;
    let out_edges = store
        .edge_list(Some(&node.id), None)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    for e in &out_edges {
        if is_reply_edge(e) {
            let target_id = &e.dst["node:".len()..];
            stats.node_gets += 1;
            if store
                .node_get(target_id)
                .map_err(|err| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, err))?
                .is_some()
            {
                return Ok((true, out_edges));
            }
        }
    }
    let reply_ref = node.body["reply_to"]
        .as_str()
        .or_else(|| node.body["parent_id"].as_str())
        .or_else(|| node.body["parentId"].as_str())
        .or_else(|| node.body["thread_id"].as_str())
        .or_else(|| node.body["node_id"].as_str())
        .map(str::trim)
        .map(|s| s.strip_prefix("node:").unwrap_or(s))
        .filter(|s| !s.is_empty() && *s != node.id);
    if let Some(target_id) = reply_ref {
        stats.node_gets += 1;
        if store
            .node_get(target_id)
            .map_err(|err| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, err))?
            .is_some()
        {
            return Ok((true, out_edges));
        }
    }
    Ok((false, out_edges))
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

pub(crate) fn query_channel_feed_with_stats(
    store: &Store,
    q: &FeedQueryParams,
    _channel: &str,
) -> Result<(StatusCode, Value, FeedQueryStats), ApiErr> {
    let mut stats = FeedQueryStats::default();
    let limit = q.limit.unwrap_or(DEFAULT_CHANNEL_LIMIT).clamp(1, MAX_FEED_LIMIT);
    let all_tags = list_tag_summaries(store, None)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let batch_limit = ((limit + 1) * 3).clamp(64, 500);
    let init_id: Option<String> =
        q.before_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let mut cur_msg: Option<(i64, Option<String>)> = q.before_ts.map(|ts| (ts, init_id.clone()));
    let mut cur_post: Option<(i64, Option<String>)> = q.before_ts.map(|ts| (ts, init_id.clone()));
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
    let mut edges: Vec<Edge> = Vec::new();
    for (_, _, out) in &picked_desc {
        edges.extend(out.iter().cloned());
    }
    let posts: Vec<Node> = picked_desc.into_iter().map(|(_, n, _)| n).collect();

    Ok((
        StatusCode::OK,
        json!({
            "ok": true,
            "channel": MAIN_CHANNEL,
            "posts": posts,
            "has_more": has_more,
            "next_cursor": next_cursor,
            "tags": all_tags,
            "node_tags": node_tags,
            "edges": edges,
        }),
        stats,
    ))
}

fn query_channel_feed(
    store: &Store,
    q: &FeedQueryParams,
    channel: &str,
) -> Result<(StatusCode, Value), ApiErr> {
    let (status, val, _) = query_channel_feed_with_stats(store, q, channel)?;
    Ok((status, val))
}

fn query_thread_feed(
    store: &Store,
    q: &FeedQueryParams,
    root_id: &str,
) -> Result<(StatusCode, Value), ApiErr> {
    let mut stats = FeedQueryStats::default();
    let limit = q.limit.unwrap_or(DEFAULT_THREAD_LIMIT).clamp(1, MAX_FEED_LIMIT);
    let root = store
        .node_get(root_id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| ApiErr::not_found("thread root not found"))?;

    let DescendantReplies { entries: mut all_replies, edges: mut all_edges } =
        collect_descendant_replies(store, root_id, &mut stats)?;
    sort_chrono_entries(&mut all_replies);

    let before_id = q.before_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let filtered: Vec<(i64, Node)> = all_replies
        .into_iter()
        .filter(|(ts, n)| is_before_cursor(*ts, &n.id, q.before_ts, before_id))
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
    let page: Vec<Node> = page_entries.into_iter().map(|(_, n)| n).collect();

    Ok((
        StatusCode::OK,
        json!({
            "ok": true,
            "thread_root_id": root_id,
            "root": root,
            "replies": page,
            "has_more": has_more,
            "next_cursor": next_cursor,
            "node_tags": node_tags,
            "edges": all_edges,
        }),
    ))
}

pub(crate) async fn handle_get_feed(
    State(st): State<AppState>,
    Query(q): Query<FeedQueryParams>,
) -> impl IntoResponse {
    let store_id = q.store_id.clone();
    let thread_root =
        q.thread_root_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let channel = q
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| MAIN_CHANNEL.to_string());

    run_json_for_store(&st, store_id.as_deref(), move |_cfg, target| {
        if let Some(root_id) = thread_root.as_deref() {
            query_thread_feed(&target.store, &q, root_id)
        } else {
            query_channel_feed(&target.store, &q, &channel)
        }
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

        let (tst, tv) = query_thread_feed(&store, &FeedQueryParams::default(), "m-general")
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
}
