//! Idempotent legacy multi-channel -> `channel:main` consolidation helper, preserving registered
//! `imp::<plugin>` and `user_channel` channels.

use crate::actors::TAG_ACTOR;
use crate::channel_policy::{TAG_CHANNEL, TAG_CHANNEL_PREFIX};
use crate::conversation::{
    is_diff_review_entity_node, is_excluded_chat_post_node, BRANCH_TAG, MESSAGE_TAG,
};
use crate::edges::workflow::{
    parse_plugin_channel_node, parse_user_channel_node, strip_channel_prefix, TAG_REVIEW,
};
use crate::edges::{
    is_non_post_node, EDGE_KIND_SUBSCRIBES, MAIN_CHANNEL, MAIN_CHANNEL_TAG, TAG_GOAL,
    TAG_TASK,
};
use impromptu_core::state::{
    is_store_principal, normalize_tags, validate_multi_user_principal, Caller, CommitError,
    CommitOp, Handle, Node, Precondition, StoreRead, StoreReadResult, MAX_SNAPSHOT_READS,
};
use impromptu_core::state::is_effective_multi_user_backend;
use impromptu_core::state::{human_caller, list_tag_summaries_backend, StoreBackend, StoreBackendExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolidateMainChannelReport {
    pub deleted_channel_nodes: usize,
    pub migrated_messages: usize,
    pub migrated_tasks_goals: usize,
    pub migrated_actors: usize,
    pub migrated_subscriptions: usize,
}

pub(crate) fn collect_nodes_with_tag(
    store: &dyn StoreBackend,
    tag: &str,
    out: &mut BTreeMap<String, Node>,
) -> Result<(), CommitError> {
    let mut before_ts = None;
    let mut before_id: Option<String> = None;
    loop {
        let page = store
            .tag_entries_page(tag, before_ts, before_id.as_deref(), Some(200))
            .map_err(CommitError::Backend)?;
        if page.is_empty() {
            break;
        }
        let exhausted = page.len() < 200;
        let last = page.last().expect("page non-empty");
        before_ts = Some(last.created_at);
        before_id = Some(last.node_id.clone());
        let missing: Vec<String> = page
            .into_iter()
            .map(|e| e.node_id)
            .filter(|id| !out.contains_key(id))
            .collect();
        for chunk in missing.chunks(MAX_SNAPSHOT_READS) {
            let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
            let snap = store.read_snapshot(reads).map_err(CommitError::Backend)?;
            for res in snap.results {
                if let StoreReadResult::Node(Some(node)) = res {
                    if !node.deleted {
                        out.insert(node.id.clone(), node);
                    }
                }
            }
        }
        if exhausted {
            break;
        }
    }
    Ok(())
}

const NON_CHANNEL_ENTITY_TAGS: &[&str] = &[
    TAG_TASK,
    TAG_GOAL,
    MESSAGE_TAG,
    "post",
    TAG_REVIEW,
    "feedback",
    "idea",
    "knowledge",
    "artifact",
    BRANCH_TAG,
];

/// Returns `true` only for genuine `channel:*` metadata nodes eligible for legacy/malformed
/// channel cleanup — never non-`channel:*` records or nodes carrying reserved entity tags that
/// happen to use the bare `"channel"` topic tag.
pub(crate) fn is_non_channel_entity_tags(tags: &[String]) -> bool {
    tags.iter().any(|t| crate::edges::is_non_post_tag(t) || NON_CHANNEL_ENTITY_TAGS.contains(&t.as_str()))
}

fn is_channel_metadata_node(node: &Node) -> bool {
    node.id.starts_with(TAG_CHANNEL_PREFIX)
        && node.has_tag(TAG_CHANNEL)
        && !is_non_post_node(node)
        && !NON_CHANNEL_ENTITY_TAGS.iter().any(|t| node.has_tag(t))
}

pub(crate) fn is_chat_post_candidate(node: &Node) -> bool {
    !is_diff_review_entity_node(node)
        && (node.has_tag(MESSAGE_TAG)
            || (node.has_tag("post") && !is_non_post_node(node) && !is_excluded_chat_post_node(node)))
}

pub(crate) fn preserve_created_at(node: &Node, obj: &mut serde_json::Map<String, Value>) {
    if obj.get("created_at").and_then(Value::as_i64).is_some() {
        return;
    }
    let orig_ts = obj
        .get("createdAt")
        .or_else(|| obj.get("created_ms"))
        .or_else(|| obj.get("createdMs"))
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at);
    obj.insert("created_at".into(), json!(orig_ts));
}

fn is_legacy_non_main_channel_opt_out(raw: &str, preserved: &BTreeSet<String>) -> bool {
    let t = raw.trim();
    let is_ch = t.starts_with("channel:") || t.starts_with('#') || t.starts_with("node:channel:");
    if !is_ch {
        return false;
    }
    let bare = strip_channel_prefix(t.strip_prefix("node:").unwrap_or(t));
    bare != MAIN_CHANNEL && !preserved.contains(&bare)
}

fn clean_opt_out_array(arr: &[Value], preserved: &BTreeSet<String>) -> (Vec<String>, bool) {
    let mut cleaned = BTreeSet::new();
    let mut dropped_legacy = false;
    for item in arr {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if is_legacy_non_main_channel_opt_out(t, preserved) {
            dropped_legacy = true;
            continue;
        }
        cleaned.insert(t.to_string());
    }
    (cleaned.into_iter().collect(), dropped_legacy)
}

pub(crate) fn commit_chunked_node_ops(
    store: &dyn StoreBackend,
    caller: &Caller,
    ops_with_pre: Vec<(Precondition, CommitOp)>,
) -> Result<(), CommitError> {
    for chunk in ops_with_pre.chunks(100) {
        let pre: Vec<Precondition> = chunk.iter().map(|(p, _)| p.clone()).collect();
        let ops: Vec<CommitOp> = chunk.iter().map(|(_, o)| o.clone()).collect();
        store.commit_as(caller, &pre, &ops)?;
    }
    Ok(())
}

/// Idempotently consolidates any legacy multi-channel store state onto the single `main`
/// channel (`channel:main`):
/// - Soft-deletes explicit `channel` directory nodes (`channel:general`, `channel:ops`, etc.).
/// - Normalizes legacy `post` and non-`main` `channel:*` messages/tasks/goals/reviews onto
///   `channel:main` + `body.channel = "main"` while preserving existing `"post"` tags (so
///   `node_tag_index` keeps original timestamps), `created_at`, and thread links.
/// - Drops legacy non-`main` channel opt-outs (`channel:general`, `#ops`, etc.) from actor
///   `meta.opt_out` / `meta.unsubscribed` while preserving thread opt-outs.
/// - Migrates `subscribes` and `leads` edges targeting `node:channel:<other>` -> `node:channel:main`
///   (requiring an in-process `Store` for `leads` edges so `Caller::store()` bypasses RPC restrictions).
pub fn consolidate_main_channel(
    store: &dyn StoreBackend,
) -> Result<ConsolidateMainChannelReport, CommitError> {
    let explicit = store.explicit_caller();
    if let Some(ref ec) = explicit {
        if ec.is_human() || is_store_principal(&ec.principal) {
            return consolidate_main_channel_as(store, ec);
        }
    }
    let caller = if is_effective_multi_user_backend(store).map_err(CommitError::Backend)? {
        let Some(ref ec) = explicit else {
            return Err(CommitError::PermissionDenied(
                "permission denied: consolidate_main_channel requires an explicit canonical caller \
                 on multi-user store"
                    .into(),
            ));
        };
        let canon = validate_multi_user_principal("caller", &ec.principal)?;
        Caller::raw(canon)
    } else {
        human_caller()
    };
    consolidate_main_channel_with_caller(store, &caller)
}

/// Caller-explicit variant of [`consolidate_main_channel`] for multi-user/shared Stores.
pub fn consolidate_main_channel_as(
    store: &dyn StoreBackend,
    caller: &Caller,
) -> Result<ConsolidateMainChannelReport, CommitError> {
    let effective = if is_effective_multi_user_backend(store).map_err(CommitError::Backend)? {
        Caller::raw(validate_multi_user_principal("caller", &caller.principal)?)
    } else {
        caller.clone()
    };
    consolidate_main_channel_with_caller(store, &effective)
}

fn consolidate_main_channel_with_caller(
    store: &dyn StoreBackend,
    effective: &Caller,
) -> Result<ConsolidateMainChannelReport, CommitError> {
    let mut last_err = None;
    for _ in 0..4 {
        let mut pass_report = ConsolidateMainChannelReport::default();
        match consolidate_main_channel_pass(store, effective, &mut pass_report) {
            Ok(()) => return Ok(pass_report),
            Err(e @ CommitError::PreconditionFailed(_)) => {
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.expect("retry loop recorded CAS precondition failure"))
}

fn consolidate_main_channel_pass(
    store: &dyn StoreBackend,
    human: &Caller,
    report: &mut ConsolidateMainChannelReport,
) -> Result<(), CommitError> {
    let summaries = list_tag_summaries_backend(store, None).map_err(CommitError::Backend)?;
    let mut candidate_tags: BTreeSet<String> = BTreeSet::new();
    for s in summaries {
        if matches!(
            s.name.as_str(),
            "channel" | "post" | "message" | "task" | "goal" | "review" | "actor"
        ) || (s.name.starts_with("channel:") && s.name != MAIN_CHANNEL_TAG)
        {
            candidate_tags.insert(s.name);
        }
    }

    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    for tag in &candidate_tags {
        collect_nodes_with_tag(store, tag, &mut nodes)?;
    }

    // Phase 1: Preserve valid plugin-contributed `channel:imp::<plugin>` and user-created
    // `user_channel` directory nodes, and soft-delete all legacy `channel` directory nodes
    // (`channel:main` is a tag/scope rather than a `TAG_CHANNEL` node).
    let mut preserved_channels: BTreeSet<String> = BTreeSet::new();
    let mut channel_deletes: Vec<(Precondition, CommitOp)> = Vec::new();
    for node in nodes.values() {
        if !node.id.starts_with(TAG_CHANNEL_PREFIX) || !node.has_tag(TAG_CHANNEL) {
            continue;
        }
        if let Some(pc) = parse_plugin_channel_node(node) {
            preserved_channels.insert(pc.id);
            continue;
        }
        if let Some(uc) = parse_user_channel_node(node) {
            preserved_channels.insert(uc.id);
            continue;
        }
        if is_channel_metadata_node(node) {
            channel_deletes.push((
                Precondition::NodeVersion { id: node.id.clone(), expected: node.version },
                CommitOp::DeleteNode { id: node.id.clone(), actor: human.principal.clone() },
            ));
        }
    }
    let is_preserved_channel = |ch: &str| preserved_channels.contains(ch);
    let pick_preserved_channel = |node: &Node, body_ch: Option<&str>| -> Option<String> {
        for raw in node.tag_values("channel:") {
            if is_preserved_channel(raw) {
                return Some(raw.to_string());
            }
        }
        body_ch.filter(|ch| is_preserved_channel(ch)).map(str::to_string)
    };
    if !channel_deletes.is_empty() {
        let deleted_count = channel_deletes.len();
        commit_chunked_node_ops(store, human, channel_deletes)?;
        report.deleted_channel_nodes += deleted_count;
    }

    // Phase 2: Normalize chat messages, tasks/goals/reviews, and actor opt-outs while preserving
    // registered plugin-contributed `imp::<plugin>` channels.
    let mut node_updates: Vec<(String, Precondition, CommitOp)> = Vec::new();
    let mut deferred_actor_updates: Vec<(Precondition, CommitOp, String, String)> = Vec::new();
    let mut pending_messages = 0usize;
    let mut pending_tasks_goals = 0usize;
    let mut pending_actors = 0usize;
    for node in nodes.values() {
        if node.id.starts_with(TAG_CHANNEL_PREFIX) {
            continue;
        }
        if is_chat_post_candidate(node) {
            let body_channel = node
                .body
                .get("channel")
                .and_then(Value::as_str)
                .map(|s| s.trim().trim_start_matches('#').to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let target_ch = pick_preserved_channel(node, body_channel.as_deref())
                .unwrap_or_else(|| MAIN_CHANNEL.to_string());
            let target_tag = format!("channel:{target_ch}");
            let has_other_ch_tag =
                node.tags.iter().any(|t| t.starts_with("channel:") && t != &target_tag);
            let has_legacy_post_channel = node.has_tag("post")
                && body_channel
                    .as_deref()
                    .is_some_and(|ch| ch != "post" && ch != MESSAGE_TAG && node.has_tag(ch));
            let has_other_body = body_channel.as_deref().is_some_and(|ch| ch != target_ch);
            let needs_target_channel_tag =
                (has_other_ch_tag || body_channel.is_some() || node.has_tag("post"))
                    && !node.has_tag(&target_tag);

            if has_other_ch_tag
                || has_legacy_post_channel
                || has_other_body
                || needs_target_channel_tag
            {
                // Preserve `"post"` as-is (do NOT synthesize `"message"`) so `node_tag_index`
                // keeps the legacy `"post"` row's original `created_at` and avoids jumping to `now`
                // or duplicating across `/api/feed` pages.
                let mut next_tags: Vec<String> = node
                    .tags
                    .iter()
                    .filter(|t| {
                        let is_other_ch = t.starts_with("channel:") && t.as_str() != target_tag;
                        let is_bare_ch = node.has_tag("post")
                            && body_channel.as_deref().is_some_and(|ch| {
                                ch != "post" && ch != MESSAGE_TAG && t.as_str() == ch
                            });
                        !is_other_ch && !is_bare_ch
                    })
                    .cloned()
                    .collect();
                if (has_other_ch_tag || body_channel.is_some() || node.has_tag("post"))
                    && !next_tags.iter().any(|t| t == &target_tag)
                {
                    next_tags.push(target_tag);
                }
                let next_tags = normalize_tags(&next_tags).map_err(CommitError::Validation)?;
                let mut next_body = node.body.clone();
                if let Some(obj) = next_body.as_object_mut() {
                    preserve_created_at(node, obj);
                    if obj.contains_key("channel") || has_other_ch_tag || node.has_tag("post") {
                        obj.insert("channel".into(), json!(target_ch));
                    }
                    obj.insert("_consolidated_at_version".into(), json!(node.version + 1));
                }
                node_updates.push((
                    human.principal.clone(),
                    Precondition::NodeVersion { id: node.id.clone(), expected: node.version },
                    CommitOp::PutNode {
                        id: Some(node.id.clone()),
                        tags: next_tags,
                        owner: node.owner.clone(),
                        body: next_body,
                    },
                ));
                pending_messages += 1;
            }
            continue;
        }

        if node.has_tag(TAG_TASK) || node.has_tag(TAG_GOAL) || node.has_tag(TAG_REVIEW) {
            let body_channel = node
                .body
                .get("channel")
                .and_then(Value::as_str)
                .map(|s| s.trim().trim_start_matches('#').to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let target_ch = pick_preserved_channel(node, body_channel.as_deref())
                .unwrap_or_else(|| MAIN_CHANNEL.to_string());
            let target_tag = format!("channel:{target_ch}");
            let has_other_ch_tag =
                node.tags.iter().any(|t| t.starts_with("channel:") && t != &target_tag);
            let has_other_body = body_channel.as_deref().is_some_and(|ch| ch != target_ch);
            if has_other_ch_tag || has_other_body {
                let mut next_tags: Vec<String> = node
                    .tags
                    .iter()
                    .filter(|t| !(t.starts_with("channel:") && t.as_str() != target_tag))
                    .cloned()
                    .collect();
                if !next_tags.iter().any(|t| t == &target_tag) {
                    next_tags.push(target_tag);
                }
                let next_tags = normalize_tags(&next_tags).map_err(CommitError::Validation)?;
                let mut next_body = node.body.clone();
                if let Some(obj) = next_body.as_object_mut() {
                    preserve_created_at(node, obj);
                    obj.insert("channel".into(), json!(target_ch));
                    obj.insert("_consolidated_at_version".into(), json!(node.version + 1));
                }
                node_updates.push((
                    human.principal.clone(),
                    Precondition::NodeVersion { id: node.id.clone(), expected: node.version },
                    CommitOp::PutNode {
                        id: Some(node.id.clone()),
                        tags: next_tags,
                        owner: node.owner.clone(),
                        body: next_body,
                    },
                ));
                pending_tasks_goals += 1;
            }
            continue;
        }

        if node.has_tag(TAG_ACTOR) {
            let norm_ch = |v: Option<&Value>| {
                v.and_then(Value::as_str)
                    .map(|s| s.trim().trim_start_matches('#').to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
            };
            let body_channel = norm_ch(node.body.get("channel"));
            let meta_channel = norm_ch(node.body.get("meta").and_then(|m| m.get("channel")));
            let target_ch = pick_preserved_channel(node, body_channel.as_deref())
                .or_else(|| {
                    meta_channel
                        .as_deref()
                        .filter(|ch| is_preserved_channel(ch))
                        .map(str::to_string)
                })
                .unwrap_or_else(|| MAIN_CHANNEL.to_string());
            let target_tag = format!("channel:{target_ch}");
            let has_other_ch_tag =
                node.tags.iter().any(|t| t.starts_with("channel:") && t != &target_tag);
            let has_other_body = body_channel.as_deref().is_some_and(|ch| ch != target_ch);
            let has_legacy_opt_out = ["opt_out", "unsubscribed"].iter().any(|key| {
                node.body
                    .get("meta")
                    .and_then(|m| m.get(*key))
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .any(|s| is_legacy_non_main_channel_opt_out(s, &preserved_channels))
                    })
            });
            if has_other_ch_tag || has_other_body || has_legacy_opt_out {
                let mut next_tags: Vec<String> = node
                    .tags
                    .iter()
                    .filter(|t| !(t.starts_with("channel:") && *t != &target_tag))
                    .cloned()
                    .collect();
                let needs_target_tag =
                    has_other_ch_tag && !next_tags.iter().any(|t| t == &target_tag);
                let is_self_owned_agent = node.id.starts_with("agent:") && node.owner == node.id;
                let mut deferred_tag = None;
                if needs_target_tag {
                    if is_self_owned_agent {
                        // Omit `target_tag` from the `human:owner` `PutNode` so `ProtectedWrites`
                        // does not pin it as a privileged tag blocking ephemeral self-reap; stamp
                        // it under `agent:<id>` immediately after `PutNode` (matching `TAG_OFFLINE`).
                        deferred_tag = Some(target_tag);
                    } else {
                        next_tags.push(target_tag);
                    }
                }
                let next_tags = normalize_tags(&next_tags).map_err(CommitError::Validation)?;
                let mut next_body = node.body.clone();
                if let Some(obj) = next_body.as_object_mut() {
                    if has_other_body {
                        obj.insert("channel".into(), json!(target_ch));
                    }
                    if has_legacy_opt_out {
                        if let Some(meta) = obj.get_mut("meta").and_then(Value::as_object_mut) {
                            for key in ["opt_out", "unsubscribed"] {
                                if let Some(arr) = meta.get(key).and_then(Value::as_array) {
                                    let (cleaned, dropped) =
                                        clean_opt_out_array(arr, &preserved_channels);
                                    if dropped {
                                        meta.insert(key.into(), json!(cleaned));
                                    }
                                }
                            }
                        }
                    }
                }
                let pre = Precondition::NodeVersion { id: node.id.clone(), expected: node.version };
                let put_op = CommitOp::PutNode {
                    id: Some(node.id.clone()),
                    tags: next_tags,
                    owner: node.owner.clone(),
                    body: next_body,
                };
                if let Some(tag) = deferred_tag {
                    deferred_actor_updates.push((pre, put_op, node.id.clone(), tag));
                } else {
                    node_updates.push((human.principal.clone(), pre, put_op));
                }
                pending_actors += 1;
            }
        }
    }

    let mut by_actor: BTreeMap<String, Vec<(Precondition, CommitOp)>> = BTreeMap::new();
    for (actor, pre, op) in node_updates {
        by_actor.entry(actor).or_default().push((pre, op));
    }
    for (actor, batch) in by_actor {
        commit_chunked_node_ops(store, &Caller::raw(actor), batch)?;
    }
    for (pre, put_op, actor_id, tag) in deferred_actor_updates {
        store.commit_as(human, &[pre], &[put_op])?;
        let self_op = CommitOp::AddTags {
            id: actor_id.clone(),
            tags: vec![tag.clone()],
            actor: actor_id.clone(),
        };
        match store.commit_as(&Caller::new(&actor_id), &[], &[self_op]) {
            Ok(_) => {}
            Err(CommitError::PermissionDenied(_)) => {
                // Protected actors (e.g. `disabled`/`pinned`/`status:suspended`) reject agent
                // writes; fall back to the migration caller so the migration stays complete.
                let human_op = CommitOp::AddTags {
                    id: actor_id,
                    tags: vec![tag],
                    actor: human.principal.clone(),
                };
                store.commit_as(human, &[], &[human_op])?;
            }
            Err(err) => return Err(err),
        }
    }
    report.migrated_messages += pending_messages;
    report.migrated_tasks_goals += pending_tasks_goals;
    report.migrated_actors += pending_actors;

    // Phase 3: Migrate `subscribes` and `leads` edges targeting `node:channel:<other>` -> `node:channel:main`.
    let main_dst = Handle::Node(MAIN_CHANNEL_TAG.to_string());
    let main_dst_str = main_dst.as_str();
    for kind in [EDGE_KIND_SUBSCRIBES, "leads"] {
        let edges = store.edge_list_kind(None, None, Some(kind)).map_err(CommitError::Backend)?;
        let existing_main: HashSet<String> =
            edges.iter().filter(|e| e.dst == main_dst_str).map(|e| e.src.clone()).collect();
        let mut ops_by_src: BTreeMap<String, Vec<CommitOp>> = BTreeMap::new();
        let mut newly_added: HashSet<String> = HashSet::new();
        for e in edges {
            if let Some(dst_ch) = e.dst.strip_prefix("node:channel:") {
                if e.dst == main_dst_str || is_preserved_channel(dst_ch) {
                    continue;
                }
                let entry = ops_by_src.entry(e.src.clone()).or_default();
                if !existing_main.contains(&e.src) && newly_added.insert(e.src.clone()) {
                    entry.push(CommitOp::PutEdge {
                        actor: e.src.clone(),
                        src: e.src.clone(),
                        dst: main_dst.clone(),
                        kind: Some(kind.into()),
                    });
                }
                if let Ok(old_dst) = Handle::parse(&e.dst) {
                    entry.push(CommitOp::DeleteEdge {
                        actor: e.src.clone(),
                        src: e.src.clone(),
                        dst: old_dst,
                        kind: Some(kind.into()),
                    });
                }
                if kind == EDGE_KIND_SUBSCRIBES {
                    report.migrated_subscriptions += 1;
                }
            }
        }
        for (src, ops) in ops_by_src {
            if !ops.is_empty() {
                let caller = if kind == EDGE_KIND_SUBSCRIBES
                    && (src.starts_with("agent:") || src.starts_with("human:"))
                {
                    Caller::new(&src)
                } else {
                    Caller::store()
                };
                store.commit_as(&caller, &[], &ops)?;
            }
        }
    }

    Ok(())
}
