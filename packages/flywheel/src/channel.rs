//! Plugin-owned `imp::flywheel` channel registration, idempotent backfill, and live
//! `store.commit.after` population for flywheel/task root threads and threaded replies.

use crate::cleanup::{read_edges_state, read_node_state, read_nodes_state, CleanupReport};
use crate::config::FlywheelConfig;
use crate::landing_gate::{has_tag, is_task_or_legacy_goal};
use crate::PLUGIN_NAME;
use impromptu_core::{Context, Func, Input, Output, Plugin, StateFn};
use impromptu_core::state::{
    epoch_now_ms, is_store_principal, normalize_tags, TagExclusion, TaggedPageQuery, OMITTED_ACTOR,
};
use impromptu_core::state::{
    Caller, CommitError, CommitOp, Edge, Handle, Node, NodeQuery, Precondition, StoreBackend, StoreBackendExt,
    StoreAfterCommit, EVENT_STORE_COMMIT_AFTER, STORE_PRINCIPAL,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const FLYWHEEL_CHANNEL: &str = "imp::flywheel";
pub const FLYWHEEL_CHANNEL_TAG: &str = "channel:imp::flywheel";
pub const FLYWHEEL_CHANNEL_NODE_ID: &str = "channel:imp::flywheel";
pub const FLYWHEEL_CHANNEL_LABEL: &str = "imp::flywheel";
pub const FLYWHEEL_CHANNEL_DESCRIPTION: &str =
    "Flywheel task lifecycle threads, plans, CLs, reviews, promotion gates, and cleanup.";
pub const FLYWHEEL_CHANNEL_ORDER: i64 = 10;
pub const CHANNEL_GROUP_NAME: &str = "flywheel_channel";
pub const TAG_PLUGIN_CHANNEL: &str = "plugin_channel";
pub const TAG_FLYWHEEL_TASK_ROOT: &str = "flywheel_task_root";
pub const METHOD_FLYWHEEL_CHANNEL_SYNC: &str = "flywheel/channel_sync";

const TAG_CHANNEL: &str = "channel";
pub(crate) const TAG_TASK: &str = "task";
const TAG_GOAL: &str = "goal";
const TAG_MESSAGE: &str = "message";
const TAG_POST: &str = "post";
const TAG_CHANNEL_PREFIX: &str = "channel:";
pub(crate) const EDGE_REPLIES_TO: &str = "replies_to";
const LEGACY_EDGE_REPLY_TO: &str = "reply_to";
pub(crate) const EDGE_ABOUT: &str = "about";
const FLYWHEEL_ACTOR: &str = "agent:flywheel";
const MAX_REPLY_BFS: usize = 2_000;
const PAGE_LIMIT: usize = 500;

const EXCLUDED_POST_TAGS: &[&str] = &[
    "actor",
    "agent",
    "blob_ref",
    "human",
    "model",
    "window",
    "health",
    "roadmap",
    "project",
    "tool",
    "state",
    "lock",
    "branch",
    "feedback",
    "idea",
    "onboarding_state",
    "ui_tmux_state",
    "ui_construction",
    "task",
    "goal",
    "review",
    "channel",
    "artifact_version",
    "knowledge",
    "artifact",
    "aux",
    "doc",
    "report",
    "plot",
    "dataset",
    "snapshot",
    "decision",
    "runbook",
    "note",
];

/// Request payload for the `flywheel/channel_sync` RPC.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ChannelSyncReq {
    /// When `true`, only sync the `channel:imp::flywheel` metadata node without scanning tasks.
    pub metadata_only: bool,
}

/// Summary of an idempotent `imp::flywheel` channel registration & backfill pass.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelSyncReport {
    pub channel: String,
    pub enabled: bool,
    pub show_in_chat: bool,
    pub visible: bool,
    pub channel_node_updated: bool,
    pub tasks_migrated: usize,
    pub roots_created: usize,
    pub messages_migrated: usize,
}

#[derive(Deserialize)]
struct AfterCommitEvent {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    target: String,
}

fn fnv1a_32(raw: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in raw.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Canonical sorted tag set for the `channel:imp::flywheel` Store projection node.
pub fn flywheel_channel_node_tags() -> Result<Vec<String>, String> {
    normalize_tags([
        TAG_CHANNEL,
        TAG_PLUGIN_CHANNEL,
        "plugin:flywheel",
        FLYWHEEL_CHANNEL_TAG,
    ])
}

/// Canonical JSON body for the `channel:imp::flywheel` Store projection node.
pub fn flywheel_channel_node_body(enabled: bool, show_in_chat: bool) -> Value {
    json!({
        "name": FLYWHEEL_CHANNEL,
        "label": FLYWHEEL_CHANNEL_LABEL,
        "description": FLYWHEEL_CHANNEL_DESCRIPTION,
        "plugin": PLUGIN_NAME,
        "kind": "agent",
        "source": "plugin",
        "enabled": enabled,
        "show_in_chat": show_in_chat,
        "visible": enabled && show_in_chat,
        "route_about_tags": [TAG_TASK],
        "order": FLYWHEEL_CHANNEL_ORDER,
    })
}

fn slugify_id(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    clean.trim_matches('-').to_string()
}

/// Deterministic root thread message ID for a task lacking a task-owned `thread_id` message.
pub fn task_root_message_id(task_id: &str) -> String {
    let trimmed = task_id.trim();
    let slug = slugify_id(trimmed);
    let slug = if slug.is_empty() { "task".to_string() } else { slug };
    let lossless = slug == trimmed && slug.len() <= 96;
    if lossless {
        format!("fw-thread-{slug}")
    } else {
        let prefix: String = slug.chars().take(72).collect();
        format!("fw-thread-{prefix}-{:08x}", fnv1a_32(trimmed))
    }
}

/// Deterministic cleanup reply message ID so repeated sweeps never emit duplicate replies.
pub fn cleanup_reply_message_id(task_id: &str, report: &CleanupReport) -> String {
    let slug = slugify_id(task_id);
    let prefix: String =
        if slug.is_empty() { "task".to_string() } else { slug.chars().take(64).collect() };
    let sig = format!(
        "{}|w={:?}|s={:?}|ws={:?}|d={:?}|t={:?}",
        task_id,
        report.reaped_workers,
        report.removed_agent_state_dirs,
        report.removed_workspaces,
        report.preserved_dirty,
        report.removed_tmp_dirs
    );
    format!("fw-cleanup-{prefix}-{:08x}", fnv1a_32(&sig))
}

fn body_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn strip_node_prefix(raw: &str) -> &str {
    raw.trim().strip_prefix("node:").unwrap_or_else(|| raw.trim()).trim()
}

fn is_safe_query_id(id: &str) -> bool {
    !id.is_empty() && !id.chars().any(|c| c.is_control() || matches!(c, '&' | '=' | '?' | '%' | ','))
}

fn is_chat_message(node: &Node) -> bool {
    if node.deleted {
        return false;
    }
    if has_tag(&node.tags, TAG_MESSAGE) {
        return true;
    }
    has_tag(&node.tags, TAG_POST) && !EXCLUDED_POST_TAGS.iter().any(|t| has_tag(&node.tags, t))
}

fn is_live_task(node: &Node) -> bool {
    !node.deleted && is_task_or_legacy_goal(&node.tags)
}

fn message_text(node: &Node) -> &str {
    node.body
        .get("body")
        .or_else(|| node.body.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn has_flywheel_channel_hint(node: &Node) -> bool {
    if has_tag(&node.tags, FLYWHEEL_CHANNEL_TAG) {
        return true;
    }
    body_str(&node.body, "channel")
        .map(|s| s.strip_prefix(TAG_CHANNEL_PREFIX).unwrap_or(s).trim_start_matches('#'))
        .is_some_and(|ch| ch.eq_ignore_ascii_case(FLYWHEEL_CHANNEL))
}

fn is_strictly_on_flywheel_channel(node: &Node) -> bool {
    let mut saw_fw = false;
    for tag in &node.tags {
        if tag.starts_with(TAG_CHANNEL_PREFIX) {
            if tag == FLYWHEEL_CHANNEL_TAG {
                saw_fw = true;
            } else {
                return false;
            }
        }
    }
    saw_fw && body_str(&node.body, "channel") == Some(FLYWHEEL_CHANNEL)
}

fn message_about_refs(node: &Node) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["node_id", "nodeId", "task_id", "taskId", "about"] {
        if let Some(raw) = body_str(&node.body, key) {
            let id = strip_node_prefix(raw);
            if !id.is_empty() && id != node.id && !out.iter().any(|x| x == id) {
                out.push(id.to_string());
            }
        }
    }
    if let Some(arr) = node.body.get("about").and_then(Value::as_array) {
        for item in arr {
            if let Some(raw) = item.as_str() {
                let id = strip_node_prefix(raw);
                if !id.is_empty() && id != node.id && !out.iter().any(|x| x == id) {
                    out.push(id.to_string());
                }
            }
        }
    }
    out
}

fn message_parent_refs(node: &Node) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["reply_to", "replyTo", "parent_id", "parentId", "thread_id", "threadId"] {
        if let Some(raw) = body_str(&node.body, key) {
            let id = strip_node_prefix(raw);
            if !id.is_empty() && id != node.id && !out.iter().any(|x| x == id) {
                out.push(id.to_string());
            }
        }
    }
    out
}

/// Returns `true` when `msg` is a task-owned lifecycle root (rather than an unrelated human chat
/// thread on `main` to which a task happened to be attached).
pub(crate) fn is_task_owned_message(msg: &Node, task_id: &str) -> bool {
    if !is_chat_message(msg) {
        return false;
    }
    if has_tag(&msg.tags, TAG_FLYWHEEL_TASK_ROOT) || has_flywheel_channel_hint(msg) {
        return true;
    }
    if message_about_refs(msg).iter().any(|r| r == task_id) {
        return true;
    }
    let text = message_text(msg).trim_start();
    text.starts_with("[task]") || text.starts_with("[flywheel]")
}

/// Returns `true` when `msg` has no flywheel channel hint and at least one parent in `parents`
/// resolves to a live non-flywheel chat message while no parent is an in-scope task, a
/// flywheel-hinted/`TAG_FLYWHEEL_TASK_ROOT` message, the task's `root_id`, or its
/// `detached_human` root.
///
/// Messages matching this predicate are anchored on a `main` or user-channel chat thread and
/// must stay on that thread rather than being silently retagged into `imp::flywheel` via an
/// `about` link without repointing `thread_id`/`replies_to`.
fn is_anchored_on_non_flywheel_chat_thread(
    msg: &Node,
    parents: &[(&str, Option<&Node>)],
    config: &FlywheelConfig,
    root_id: Option<&str>,
    detached_human: Option<&str>,
) -> bool {
    if has_flywheel_channel_hint(msg) || parents.is_empty() {
        return false;
    }
    let mut has_live_non_flywheel_chat_parent = false;
    for &(pid, pnode) in parents {
        if root_id == Some(pid) || detached_human == Some(pid) {
            return false;
        }
        let Some(pnode) = pnode.filter(|n| !n.deleted) else {
            continue;
        };
        if is_live_task(pnode) && config.is_task_in_scope(&pnode.tags, &pnode.body) {
            return false;
        }
        if is_chat_message(pnode) {
            if has_flywheel_channel_hint(pnode) || has_tag(&pnode.tags, TAG_FLYWHEEL_TASK_ROOT) {
                return false;
            }
            has_live_non_flywheel_chat_parent = true;
        }
    }
    has_live_non_flywheel_chat_parent
}

async fn load_parent_nodes_state(
    parents: &[String],
    sf: &StateFn,
) -> Result<Vec<(String, Option<Node>)>, String> {
    let mut out = Vec::with_capacity(parents.len());
    for pid in parents {
        out.push((pid.clone(), read_node_state(sf, pid).await?));
    }
    Ok(out)
}

fn is_reply_or_about_edge(edge: &Edge) -> bool {
    let kind = edge.kind.trim();
    matches!(kind, "" | LEGACY_EDGE_REPLY_TO | EDGE_REPLIES_TO | "parent" | "about")
}

fn is_reply_edge(edge: &Edge) -> bool {
    let kind = edge.kind.trim();
    matches!(kind, "" | LEGACY_EDGE_REPLY_TO | EDGE_REPLIES_TO | "parent")
}

fn task_status_label(task: &Node) -> String {
    task.tag_value("status:")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| body_str(&task.body, "status"))
        .unwrap_or("todo")
        .to_ascii_lowercase()
}

fn task_priority_label(task: &Node) -> String {
    if let Some(p) = task.tag_value("priority:").map(str::trim).filter(|s| !s.is_empty()) {
        return format!("P{p}");
    }
    if let Some(p) = task.body.get("priority").and_then(Value::as_i64) {
        return format!("P{p}");
    }
    "P2".to_string()
}

fn task_created_ms(task: &Node, fallback_ms: i64) -> i64 {
    for key in ["created_ms", "created_at", "createdAt", "createdMs"] {
        if let Some(ts) = task.body.get(key).and_then(Value::as_i64) {
            return ts;
        }
    }
    if task.updated_at > 0 {
        task.updated_at
    } else {
        fallback_ms
    }
}

fn preserve_created_at_in_patch(node: &Node, patch: &mut Map<String, Value>) {
    let has_ts = node.body.as_object().is_some_and(|orig| {
        ["created_at", "createdAt", "created_ms", "createdMs"]
            .iter()
            .any(|k| orig.get(*k).and_then(Value::as_i64).is_some())
    });
    if !has_ts && node.updated_at > 0 {
        patch.insert("created_at".into(), json!(node.updated_at));
    }
}

/// Emits `RemoveTags` + `AddTags` + `PatchNode` (rather than `PutNode`) for channel-migration
/// rewrites so `node.owner` stays intact while the resulting `node.put` event carries
/// `ev.actor = actor` (`"store"` or `DEFAULT_HUMAN_PRINCIPAL`) instead of `node.owner`.
/// Combined with `_consolidated_at_version` stamped to the final post-commit version,
/// `WakeRouter` suppresses duplicate live and historical backfill wakes even on nodes owned by
/// `human:<user>` or `agent:*`.
fn build_channel_migration_ops(
    node: &Node,
    want_tags: &[String],
    mut patch: Map<String, Value>,
    actor: &str,
) -> Vec<CommitOp> {
    let removed: Vec<String> =
        node.tags.iter().filter(|t| !want_tags.contains(t)).cloned().collect();
    let added: Vec<String> =
        want_tags.iter().filter(|t| !node.tags.contains(t)).cloned().collect();
    if removed.is_empty() && added.is_empty() && patch.is_empty() {
        return Vec::new();
    }
    preserve_created_at_in_patch(node, &mut patch);
    let mut ops = Vec::new();
    let mut next_ver = node.version;
    if !removed.is_empty() {
        ops.push(CommitOp::RemoveTags {
            id: node.id.clone(),
            tags: removed,
            actor: actor.to_string(),
        });
        next_ver += 1;
    }
    if !added.is_empty() {
        ops.push(CommitOp::AddTags {
            id: node.id.clone(),
            tags: added,
            actor: actor.to_string(),
        });
        next_ver += 1;
    }
    if !patch.is_empty() {
        next_ver += 1;
        patch.insert("_consolidated_at_version".into(), json!(next_ver));
        ops.push(CommitOp::PatchNode {
            id: node.id.clone(),
            patch: Value::Object(patch),
            actor: actor.to_string(),
        });
    }
    ops
}

fn rewrite_channel_tags(tags: &[String]) -> Result<Vec<String>, String> {
    let mut next: Vec<String> =
        tags.iter().filter(|t| !t.starts_with(TAG_CHANNEL_PREFIX)).cloned().collect();
    next.push(FLYWHEEL_CHANNEL_TAG.to_string());
    normalize_tags(next)
}

/// Preserves an existing node's `owner` on `PutNode` without sending a foreign or reserved
/// `"store"` principal over external `store/commit` / `store/bridge/*` RPCs (where `OMITTED_ACTOR`
/// keeps the stored owner).
pub(crate) fn preserved_update_owner(existing_owner: &str, actor: &str) -> String {
    let trimmed = existing_owner.trim();
    if trimmed.is_empty() {
        actor.to_string()
    } else if trimmed != actor && !is_store_principal(actor) {
        OMITTED_ACTOR.to_string()
    } else {
        existing_owner.to_string()
    }
}

fn build_channel_node_commit(
    existing: Option<&Node>,
    enabled: bool,
    show_in_chat: bool,
    owner: &str,
) -> Result<Option<StoreAfterCommit>, String> {
    let want_tags = flywheel_channel_node_tags()?;
    let want_body = flywheel_channel_node_body(enabled, show_in_chat);
    if let Some(node) = existing {
        if !node.deleted && node.tags == want_tags && node.body == want_body {
            return Ok(None);
        }
    }
    let expected = existing.map_or(0, |n| n.version);
    let node_owner = existing
        .filter(|n| !n.deleted && !n.owner.trim().is_empty())
        .map(|n| preserved_update_owner(&n.owner, owner))
        .unwrap_or_else(|| owner.to_string());
    Ok(Some(StoreAfterCommit {
        preconditions: vec![Precondition::NodeVersion {
            id: FLYWHEEL_CHANNEL_NODE_ID.to_string(),
            expected,
        }],
        ops: vec![CommitOp::PutNode {
            id: Some(FLYWHEEL_CHANNEL_NODE_ID.to_string()),
            tags: want_tags,
            owner: node_owner,
            body: want_body,
        }],
        on_ok_emit: Vec::new(),
    }))
}

fn build_task_root_commit(
    task: &Node,
    root_id: &str,
    existing_root: Option<&Node>,
    actor: &str,
    now_ms: i64,
) -> Result<Option<StoreAfterCommit>, String> {
    if existing_root.is_some_and(|n| !n.deleted) {
        return Ok(None);
    }
    let title = body_str(&task.body, "title").unwrap_or(&task.id);
    let status = task_status_label(task);
    let prio = task_priority_label(task);
    let mut text = format!("[task] {} ({status}, {prio}): {title}", task.id);
    if let Some(desc) = body_str(&task.body, "description") {
        if desc != title {
            text.push_str("\n\n");
            text.push_str(desc);
        }
    }
    let author = body_str(&task.body, "created_by")
        .filter(|a| !a.eq_ignore_ascii_case(STORE_PRINCIPAL))
        .unwrap_or(FLYWHEEL_ACTOR);
    let created_at = task_created_ms(task, now_ms);
    let tags = normalize_tags([TAG_MESSAGE, FLYWHEEL_CHANNEL_TAG, TAG_FLYWHEEL_TASK_ROOT])?;
    let expected = existing_root.map_or(0, |n| n.version);
    Ok(Some(StoreAfterCommit {
        preconditions: vec![Precondition::NodeVersion { id: root_id.to_string(), expected }],
        ops: vec![
            CommitOp::PutNode {
                id: Some(root_id.to_string()),
                tags,
                owner: actor.to_string(),
                body: json!({
                    "title": title,
                    "body": text,
                    "author": author,
                    "channel": FLYWHEEL_CHANNEL,
                    "node_id": task.id,
                    "task_id": task.id,
                    "thread_id": root_id,
                    "created_at": created_at,
                }),
            },
            CommitOp::PutEdge {
                actor: actor.to_string(),
                src: root_id.to_string(),
                dst: Handle::Node(task.id.clone()),
                kind: Some(EDGE_ABOUT.to_string()),
            },
        ],
        on_ok_emit: Vec::new(),
    }))
}

fn build_task_channel_commit(
    task: &Node,
    root_id: &str,
    set_thread_id: bool,
    set_flywheel_thread_id: bool,
    actor: &str,
) -> Result<Option<StoreAfterCommit>, String> {
    let want_tags = rewrite_channel_tags(&task.tags)?;
    let Some(obj) = task.body.as_object() else {
        return Ok(None);
    };
    let mut patch = Map::new();
    if obj.get("channel").and_then(Value::as_str) != Some(FLYWHEEL_CHANNEL) {
        patch.insert("channel".into(), json!(FLYWHEEL_CHANNEL));
    }
    if set_thread_id && obj.get("thread_id").and_then(Value::as_str) != Some(root_id) {
        patch.insert("thread_id".into(), json!(root_id));
    }
    if obj.get("activity_thread_id").and_then(Value::as_str) != Some(root_id) {
        patch.insert("activity_thread_id".into(), json!(root_id));
    }
    if set_flywheel_thread_id
        && obj.get("flywheel_thread_id").and_then(Value::as_str) != Some(root_id)
    {
        patch.insert("flywheel_thread_id".into(), json!(root_id));
    }
    let ops = build_channel_migration_ops(task, &want_tags, patch, actor);
    if ops.is_empty() {
        return Ok(None);
    }
    Ok(Some(StoreAfterCommit {
        preconditions: vec![Precondition::NodeVersion {
            id: task.id.clone(),
            expected: task.version,
        }],
        ops,
        on_ok_emit: Vec::new(),
    }))
}

/// Builds a CAS commit routing `msg` onto `imp::flywheel`, optionally repointing a reply whose
/// parent was a bare `task` node (or an unrelated human `main` root) onto `repoint_root_id`.
fn build_message_channel_commit(
    msg: &Node,
    repoint_root_id: Option<&str>,
    repoint_from: &[&str],
    actor: &str,
) -> Result<Option<StoreAfterCommit>, String> {
    if !is_chat_message(msg) {
        return Ok(None);
    }
    let want_tags = rewrite_channel_tags(&msg.tags)?;
    let Some(obj) = msg.body.as_object() else {
        return Ok(None);
    };
    let mut patch = Map::new();
    if obj.get("channel").and_then(Value::as_str) != Some(FLYWHEEL_CHANNEL) {
        patch.insert("channel".into(), json!(FLYWHEEL_CHANNEL));
    }
    let mut add_reply_edge: Option<String> = None;
    if let Some(root_id) = repoint_root_id.filter(|r| *r != msg.id) {
        let should_repoint = |val: Option<&Value>| {
            val.and_then(Value::as_str)
                .map(strip_node_prefix)
                .is_some_and(|id| repoint_from.contains(&id))
        };
        let mut repointed = false;
        for key in ["thread_id", "threadId", "reply_to", "replyTo", "parent_id", "parentId"] {
            if should_repoint(obj.get(key)) {
                patch.insert(key.into(), json!(root_id));
                repointed = true;
            }
        }
        let has_any_parent = ["thread_id", "threadId", "reply_to", "replyTo", "parent_id", "parentId"]
            .iter()
            .any(|k| {
                obj.get(*k)
                    .and_then(Value::as_str)
                    .map(strip_node_prefix)
                    .is_some_and(|id| !id.is_empty() && id != msg.id)
            });
        if !has_any_parent && !repointed && repoint_from.contains(&msg.id.as_str()) {
            // Standalone secondary message attached only via `node_id == task_id`.
            patch.insert("thread_id".into(), json!(root_id));
            patch.insert("reply_to".into(), json!(root_id));
            repointed = true;
        }
        if repointed {
            if obj.get("thread_id").and_then(Value::as_str) != Some(root_id) {
                patch.insert("thread_id".into(), json!(root_id));
            }
            if obj.get("reply_to").and_then(Value::as_str) != Some(root_id) {
                patch.insert("reply_to".into(), json!(root_id));
            }
            add_reply_edge = Some(root_id.to_string());
        }
    }
    let mut ops = build_channel_migration_ops(msg, &want_tags, patch, actor);
    if ops.is_empty() && add_reply_edge.is_none() {
        return Ok(None);
    }
    if let Some(root_id) = add_reply_edge {
        let mut removed_dsts = BTreeSet::new();
        for &old_dst in repoint_from {
            if old_dst.is_empty()
                || old_dst == msg.id
                || old_dst == root_id
                || !removed_dsts.insert(old_dst)
            {
                continue;
            }
            for kind in [EDGE_REPLIES_TO, LEGACY_EDGE_REPLY_TO, "parent"] {
                ops.push(CommitOp::DeleteEdge {
                    actor: actor.to_string(),
                    src: msg.id.clone(),
                    dst: Handle::Node(old_dst.to_string()),
                    kind: Some(kind.to_string()),
                });
            }
        }
        ops.push(CommitOp::PutEdge {
            actor: actor.to_string(),
            src: msg.id.clone(),
            dst: Handle::Node(root_id),
            kind: Some(EDGE_REPLIES_TO.to_string()),
        });
    }
    Ok(Some(StoreAfterCommit {
        preconditions: vec![Precondition::NodeVersion {
            id: msg.id.clone(),
            expected: msg.version,
        }],
        ops,
        on_ok_emit: Vec::new(),
    }))
}

/// Resolves the `imp::flywheel` thread root plan for `task`.
/// Returns `(root_id, set_task_thread_id, set_flywheel_thread_id, detached_human_thread_id, reused_root)`.
fn plan_task_root<'a>(
    task: &'a Node,
    thread_node: Option<&'a Node>,
) -> (String, bool, bool, Option<String>, Option<&'a Node>) {
    let existing_activity = body_str(&task.body, "activity_thread_id")
        .or_else(|| body_str(&task.body, "flywheel_thread_id"));
    let raw_tid = body_str(&task.body, "thread_id").map(strip_node_prefix);
    if let Some(tid) = raw_tid.filter(|t| !t.is_empty() && *t != task.id) {
        if let Some(tnode) = thread_node.filter(|n| !n.deleted) {
            if is_task_owned_message(tnode, &task.id) {
                return (tnode.id.clone(), false, false, None, Some(tnode));
            }
            // Attached to a human/direct chat thread on `main`: never hijack that root into
            // `imp::flywheel`; give the task its own dedicated `imp::flywheel` thread root.
            let root_id = existing_activity
                .map(str::to_string)
                .unwrap_or_else(|| task_root_message_id(&task.id));
            return (root_id, false, true, Some(tid.to_string()), None);
        }
        // Dangling `thread_id`: synthesize a deterministic root without losing the task.
        let root_id = existing_activity
            .map(str::to_string)
            .unwrap_or_else(|| task_root_message_id(&task.id));
        return (root_id, false, true, None, None);
    }
    let root_id = existing_activity
        .map(str::to_string)
        .unwrap_or_else(|| task_root_message_id(&task.id));
    (root_id, true, false, None, None)
}

/// Formats a concise `[flywheel] cleanup` reply commit on a task's `imp::flywheel` thread.
pub fn build_cleanup_reply_commit(
    task: &Node,
    root_id: &str,
    report: &CleanupReport,
    existing: Option<&Node>,
    actor: &str,
    now_ms: i64,
) -> Result<Option<StoreAfterCommit>, String> {
    if report.dry_run || !report.has_activity() || existing.is_some_and(|n| !n.deleted) {
        return Ok(None);
    }
    let mut parts = Vec::new();
    if !report.reaped_workers.is_empty() {
        parts.push(format!("reaped {} worker(s)", report.reaped_workers.len()));
    }
    if !report.removed_agent_state_dirs.is_empty() {
        parts.push(format!("removed {} state dir(s)", report.removed_agent_state_dirs.len()));
    }
    if !report.removed_workspaces.is_empty() {
        parts.push(format!("removed {} clean workspace(s)", report.removed_workspaces.len()));
    }
    if !report.removed_tmp_dirs.is_empty() {
        parts.push(format!("pruned {} scratch dir(s)", report.removed_tmp_dirs.len()));
    }
    if !report.preserved_dirty.is_empty() {
        parts.push(format!("preserved {} dirty workspace(s)", report.preserved_dirty.len()));
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let msg_id = cleanup_reply_message_id(&task.id, report);
    let text = format!("[flywheel] cleanup for {}: {}", task.id, parts.join(", "));
    let tags = normalize_tags([TAG_MESSAGE, FLYWHEEL_CHANNEL_TAG])?;
    let expected = existing.map_or(0, |n| n.version);
    Ok(Some(StoreAfterCommit {
        preconditions: vec![Precondition::NodeVersion { id: msg_id.clone(), expected }],
        ops: vec![
            CommitOp::PutNode {
                id: Some(msg_id.clone()),
                tags,
                owner: actor.to_string(),
                body: json!({
                    "body": text,
                    "author": FLYWHEEL_ACTOR,
                    "channel": FLYWHEEL_CHANNEL,
                    "node_id": task.id,
                    "task_id": task.id,
                    "thread_id": root_id,
                    "reply_to": root_id,
                    "created_at": now_ms,
                }),
            },
            CommitOp::PutEdge {
                actor: actor.to_string(),
                src: msg_id,
                dst: Handle::Node(root_id.to_string()),
                kind: Some(EDGE_REPLIES_TO.to_string()),
            },
        ],
        on_ok_emit: Vec::new(),
    }))
}

/// Resolves an existing task-owned `imp::flywheel` root thread ID via `StateFn` (for cleanup notes).
pub(crate) async fn resolve_existing_task_root_state(
    task: &Node,
    sf: &StateFn,
) -> Result<Option<String>, String> {
    if let Some(fw_tid) = body_str(&task.body, "activity_thread_id")
        .or_else(|| body_str(&task.body, "flywheel_thread_id"))
        .map(strip_node_prefix)
    {
        if read_node_state(sf, fw_tid).await?.is_some_and(|n| is_chat_message(&n)) {
            return Ok(Some(fw_tid.to_string()));
        }
    }
    if let Some(tid) = body_str(&task.body, "thread_id").map(strip_node_prefix) {
        if tid != task.id {
            if let Some(tn) = read_node_state(sf, tid).await? {
                if is_task_owned_message(&tn, &task.id) {
                    return Ok(Some(tn.id));
                }
            }
        }
    }
    let synth = task_root_message_id(&task.id);
    if read_node_state(sf, &synth).await?.is_some_and(|n| is_chat_message(&n)) {
        return Ok(Some(synth));
    }
    Ok(None)
}

/// Store-scoped policy (`name() == "flywheel_channel"`) keeping `channel:imp::flywheel` registered
/// and routing task roots and task-thread replies into `imp::flywheel`.
#[derive(Clone, Debug, Default)]
pub struct ChannelPopulator {
    pub config: FlywheelConfig,
}

impl ChannelPopulator {
    pub fn new(config: FlywheelConfig) -> Self {
        Self { config }
    }

    pub async fn on_after(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        if !self.config.enabled {
            return Ok(Output::default());
        }
        let Ok(ev) = serde_json::from_value::<AfterCommitEvent>(payload.clone()) else {
            return Ok(Output::default());
        };
        let target = ev.target.trim();
        if !matches!(ev.kind.as_str(), "node.put" | "node.tags_added" | "node.tags_removed")
            || target.is_empty()
        {
            return Ok(Output::default());
        }
        let Some(node) = read_node_state(sf, target).await? else {
            return Ok(Output::default());
        };
        if node.deleted {
            return Ok(Output::default());
        }

        let now_ms = epoch_now_ms();
        let mut commits: Vec<StoreAfterCommit> = Vec::new();
        if target == FLYWHEEL_CHANNEL_NODE_ID {
            // Backfill pre-existing unrouted tasks when the channel is first projected or
            // re-enabled (idempotent: `ensure_channel_node_commit` is a no-op once live).
            if node.body.get("enabled").and_then(Value::as_bool) == Some(true) {
                let mut seen_pending: BTreeSet<String> = BTreeSet::new();
                for tag in [TAG_TASK, TAG_GOAL] {
                    let pending = read_nodes_state(
                        sf,
                        &format!("nodes?tag={tag}&exclude_tag={FLYWHEEL_CHANNEL_TAG}&limit=500"),
                    )
                    .await?;
                    for task in pending {
                        if seen_pending.insert(task.id.clone())
                            && is_live_task(&task)
                            && self.config.is_task_in_scope(&task.tags, &task.body)
                        {
                            self.collect_task_commits(&task, sf, now_ms, &mut commits).await?;
                        }
                    }
                }
            }
        } else if is_live_task(&node) && self.config.is_task_in_scope(&node.tags, &node.body) {
            self.collect_task_commits(&node, sf, now_ms, &mut commits).await?;
        } else if is_chat_message(&node) {
            self.collect_message_commits(&node, sf, now_ms, &mut commits).await?;
        }

        let mut out = Output::default();
        for commit in commits {
            out = out.with_emit(commit.into_event());
        }
        Ok(out)
    }

    async fn ensure_channel_node_commit(
        &self,
        sf: &StateFn,
        commits: &mut Vec<StoreAfterCommit>,
    ) -> Result<(), String> {
        let existing = read_node_state(sf, FLYWHEEL_CHANNEL_NODE_ID).await?;
        // Only create when absent or deleted during `on_after` so a host-level plugin-disable
        // toggle on the channel node is never overwritten by an in-flight commit hook.
        if existing.as_ref().is_some_and(|n| !n.deleted) {
            return Ok(());
        }
        if let Some(c) = build_channel_node_commit(
            existing.as_ref(),
            self.config.enabled,
            self.config.show_in_chat,
            STORE_PRINCIPAL,
        )? {
            commits.push(c);
        }
        Ok(())
    }

    async fn collect_task_commits(
        &self,
        task: &Node,
        sf: &StateFn,
        now_ms: i64,
        commits: &mut Vec<StoreAfterCommit>,
    ) -> Result<(), String> {
        self.ensure_channel_node_commit(sf, commits).await?;
        let raw_tid = body_str(&task.body, "thread_id")
            .map(strip_node_prefix)
            .filter(|t| !t.is_empty() && *t != task.id);
        let thread_node = match raw_tid {
            Some(tid) => read_node_state(sf, tid).await?,
            None => None,
        };
        let (root_id, set_tid, set_fw_tid, detached_human, reused_root) =
            plan_task_root(task, thread_node.as_ref());

        if let Some(root_msg) = reused_root {
            if let Some(c) = build_message_channel_commit(root_msg, None, &[], STORE_PRINCIPAL)? {
                commits.push(c);
            }
        } else {
            let existing_root = read_node_state(sf, &root_id).await?;
            if let Some(c) = build_task_root_commit(
                task,
                &root_id,
                existing_root.as_ref(),
                STORE_PRINCIPAL,
                now_ms,
            )? {
                commits.push(c);
            } else if let Some(ref er) = existing_root {
                if let Some(c) = build_message_channel_commit(er, None, &[], STORE_PRINCIPAL)? {
                    commits.push(c);
                }
            }
        }

        if let Some(c) =
            build_task_channel_commit(task, &root_id, set_tid, set_fw_tid, STORE_PRINCIPAL)?
        {
            commits.push(c);
        }

        // Migrate any incoming messages referencing the task or replying transitively to `root_id`.
        let mut visited: BTreeSet<String> = BTreeSet::new();
        visited.insert(task.id.clone());
        visited.insert(root_id.clone());
        if let Some(ref h) = detached_human {
            visited.insert(h.clone());
        }
        let mut queue: VecDeque<(String, bool)> = VecDeque::new();
        queue.push_back((task.id.clone(), true));
        queue.push_back((root_id.clone(), false));

        let mut seen_replies = 0usize;
        while let Some((dst_id, is_task_dst)) = queue.pop_front() {
            if seen_replies >= MAX_REPLY_BFS || !is_safe_query_id(&dst_id) {
                continue;
            }
            let incoming = read_edges_state(sf, &format!("edges?dst=node:{dst_id}")).await?;
            let direct_task_replies: BTreeSet<&str> = if is_task_dst {
                incoming.iter().filter(|e| is_reply_edge(e)).map(|e| e.src.as_str()).collect()
            } else {
                BTreeSet::new()
            };
            let mut seen_dst_srcs: BTreeSet<&str> = BTreeSet::new();
            for edge in &incoming {
                let ok = if is_task_dst {
                    is_reply_or_about_edge(edge)
                } else {
                    is_reply_edge(edge)
                };
                if !ok
                    || visited.contains(&edge.src)
                    || !seen_dst_srcs.insert(edge.src.as_str())
                {
                    continue;
                }
                let Some(msg) = read_node_state(sf, &edge.src).await? else {
                    continue;
                };
                if !is_chat_message(&msg) {
                    continue;
                }
                let parents = if is_task_dst { message_parent_refs(&msg) } else { Vec::new() };
                if is_task_dst
                    && !direct_task_replies.contains(msg.id.as_str())
                    && !has_flywheel_channel_hint(&msg)
                    && !parents.is_empty()
                {
                    let loaded = load_parent_nodes_state(&parents, sf).await?;
                    let parent_refs: Vec<(&str, Option<&Node>)> =
                        loaded.iter().map(|(pid, n)| (pid.as_str(), n.as_ref())).collect();
                    if is_anchored_on_non_flywheel_chat_thread(
                        &msg,
                        &parent_refs,
                        &self.config,
                        Some(&root_id),
                        detached_human.as_deref(),
                    ) {
                        continue;
                    }
                }
                visited.insert(msg.id.clone());
                seen_replies += 1;
                let mut repoint_from: Vec<&str> = vec![task.id.as_str()];
                if let Some(ref h) = detached_human {
                    repoint_from.push(h.as_str());
                }
                if is_task_dst && parents.is_empty() {
                    repoint_from.push(msg.id.as_str());
                }
                if let Some(c) = build_message_channel_commit(
                    &msg,
                    Some(&root_id),
                    &repoint_from,
                    STORE_PRINCIPAL,
                )? {
                    commits.push(c);
                }
                queue.push_back((msg.id, false));
                if seen_replies >= MAX_REPLY_BFS {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn collect_message_commits(
        &self,
        msg: &Node,
        sf: &StateFn,
        now_ms: i64,
        commits: &mut Vec<StoreAfterCommit>,
    ) -> Result<(), String> {
        let parents = message_parent_refs(msg);
        let abouts = message_about_refs(msg);

        // Fast path: already strictly in `imp::flywheel` and not referencing any bare task parent.
        let already_strict = is_strictly_on_flywheel_channel(msg);
        if already_strict && parents.is_empty() && abouts.is_empty() {
            return Ok(());
        }

        let mut belongs = has_flywheel_channel_hint(msg);
        let mut linked_task: Option<(Node, Option<Node>)> = None;
        let loaded_parents = load_parent_nodes_state(&parents, sf).await?;
        let parent_refs: Vec<(&str, Option<&Node>)> =
            loaded_parents.iter().map(|(pid, n)| (pid.as_str(), n.as_ref())).collect();

        for &(_, pnode) in &parent_refs {
            let Some(pnode) = pnode else {
                continue;
            };
            if is_live_task(pnode) && self.config.is_task_in_scope(&pnode.tags, &pnode.body) {
                belongs = true;
                if linked_task.is_none() {
                    linked_task = Some((pnode.clone(), None));
                }
            } else if is_chat_message(pnode)
                && (has_flywheel_channel_hint(pnode) || has_tag(&pnode.tags, TAG_FLYWHEEL_TASK_ROOT))
            {
                belongs = true;
            }
        }

        if linked_task.is_none() {
            for aid in &abouts {
                let Some(anode) = read_node_state(sf, aid).await? else {
                    continue;
                };
                if !is_live_task(&anode) || !self.config.is_task_in_scope(&anode.tags, &anode.body) {
                    continue;
                }
                let raw_tid = body_str(&anode.body, "thread_id")
                    .map(strip_node_prefix)
                    .filter(|t| !t.is_empty() && *t != anode.id);
                let thread_node = match raw_tid {
                    Some(tid) if tid == msg.id => Some(msg.clone()),
                    Some(tid) => read_node_state(sf, tid).await?,
                    None => None,
                };
                if !belongs {
                    let (root_id, _, _, detached_human, _) =
                        plan_task_root(&anode, thread_node.as_ref());
                    if is_anchored_on_non_flywheel_chat_thread(
                        msg,
                        &parent_refs,
                        &self.config,
                        Some(&root_id),
                        detached_human.as_deref(),
                    ) {
                        continue;
                    }
                    belongs = true;
                }
                linked_task = Some((anode, thread_node));
                break;
            }
        }

        if !belongs {
            return Ok(());
        }

        self.ensure_channel_node_commit(sf, commits).await?;

        if let Some((task, preloaded_thread_node)) = linked_task {
            let thread_node = match preloaded_thread_node {
                Some(tn) => Some(tn),
                None => {
                    let raw_tid = body_str(&task.body, "thread_id")
                        .map(strip_node_prefix)
                        .filter(|t| !t.is_empty() && *t != task.id);
                    match raw_tid {
                        Some(tid) if tid == msg.id => Some(msg.clone()),
                        Some(tid) => read_node_state(sf, tid).await?,
                        None => None,
                    }
                }
            };
            let (root_id, set_tid, set_fw_tid, detached_human, reused_root) =
                plan_task_root(&task, thread_node.as_ref());
            if reused_root.is_none() && root_id != msg.id {
                let existing_root = read_node_state(sf, &root_id).await?;
                if let Some(c) = build_task_root_commit(
                    &task,
                    &root_id,
                    existing_root.as_ref(),
                    STORE_PRINCIPAL,
                    now_ms,
                )? {
                    commits.push(c);
                }
                if let Some(c) =
                    build_task_channel_commit(&task, &root_id, set_tid, set_fw_tid, STORE_PRINCIPAL)?
                {
                    commits.push(c);
                }
            }
            let mut repoint_from: Vec<&str> = vec![task.id.as_str()];
            if let Some(ref h) = detached_human {
                repoint_from.push(h.as_str());
            }
            if parents.is_empty() && root_id != msg.id {
                repoint_from.push(msg.id.as_str());
            }
            if let Some(c) =
                build_message_channel_commit(msg, Some(&root_id), &repoint_from, STORE_PRINCIPAL)?
            {
                commits.push(c);
            }
        } else if !already_strict {
            if let Some(c) = build_message_channel_commit(msg, None, &[], STORE_PRINCIPAL)? {
                commits.push(c);
            }
        }
        Ok(())
    }
}

impl Plugin for ChannelPopulator {
    fn name(&self) -> &str {
        CHANNEL_GROUP_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.config.validate()?;
        if !self.config.enabled {
            return Ok(());
        }
        let populator = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                CHANNEL_GROUP_NAME,
                [EVENT_STORE_COMMIT_AFTER],
                move |inp: Input, state: Option<StateFn>| {
                    let populator = populator.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        populator.on_after(&inp.event.payload, &sf).await
                    }
                },
            ),
            "Registers and populates the imp::flywheel channel with flywheel task root threads, transitions, and replies.",
            &[],
            &["node:*", "nodes?*", "edges?*"],
            &[],
            &["store"],
        ));
        Ok(())
    }
}

/// Loads every live node carrying `tag`, avoiding `StoreRead::Nodes`'s default 100-row cap and
/// falling back to cursor-paginated [`collect_all_nodes_by_tag`] when the 500-row cap is reached.
pub(crate) fn query_all_nodes_by_tag(store: &dyn StoreBackend, tag: &str) -> Result<Vec<Node>, String> {
    let batch = store.node_query(NodeQuery {
        tags: vec![tag.to_string()],
        limit: Some(PAGE_LIMIT),
        ..Default::default()
    })?;
    if batch.len() < PAGE_LIMIT {
        return Ok(batch.into_iter().filter(|n| !n.deleted).collect());
    }
    let mut all = BTreeMap::new();
    for node in batch {
        if !node.deleted {
            all.insert(node.id.clone(), node);
        }
    }
    collect_all_nodes_by_tag(store, tag, &mut all)?;
    Ok(all.into_values().collect())
}

pub(crate) fn collect_all_nodes_by_tag(
    store: &dyn StoreBackend,
    tag: &str,
    out: &mut BTreeMap<String, Node>,
) -> Result<(), String> {
    collect_nodes_by_tag_with_exclusion(store, tag, TagExclusion::default(), out)
}

/// Cursor-paginates every live node carrying `tag` (minus `exclusion`) via single-RPC
/// [`Store::query_tagged_page`] batches instead of `O(N)` per-node `store/read(Node)` roundtrips.
pub(crate) fn collect_nodes_by_tag_with_exclusion(
    store: &dyn StoreBackend,
    tag: &str,
    exclusion: TagExclusion,
    out: &mut BTreeMap<String, Node>,
) -> Result<(), String> {
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    loop {
        let page = store.query_tagged_page(&TaggedPageQuery {
            tag: tag.to_string(),
            exclusion: exclusion.clone(),
            before_ts,
            before_id: before_id.clone(),
            limit: Some(PAGE_LIMIT),
            ..Default::default()
        })?;
        for item in page.items {
            if !item.node.deleted {
                out.entry(item.node.id.clone()).or_insert(item.node);
            }
        }
        if page.exhausted {
            break;
        }
        match (page.next_before_ts, page.next_before_id) {
            (Some(ts), Some(id))
                if !(before_ts == Some(ts) && before_id.as_deref() == Some(id.as_str())) =>
            {
                before_ts = Some(ts);
                before_id = Some(id);
            }
            _ => break,
        }
    }
    Ok(())
}

fn apply_cas_commit(store: &dyn StoreBackend, caller: &Caller, commit: StoreAfterCommit) -> Result<bool, String> {
    match store.commit_as(caller, &commit.preconditions, &commit.ops) {
        Ok(_) => Ok(true),
        Err(CommitError::PreconditionFailed(_)) => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

/// Idempotently syncs the `channel:imp::flywheel` metadata node and (when `config.enabled` and
/// `!req.metadata_only`) backfills all existing Store `task` nodes and their threaded replies into
/// `imp::flywheel`.
pub fn sync_store_channel(
    store: &dyn StoreBackend,
    caller: &Caller,
    config: &FlywheelConfig,
    req: &ChannelSyncReq,
) -> Result<ChannelSyncReport, String> {
    config.validate()?;
    let actor = if caller.principal.trim().is_empty() {
        FLYWHEEL_ACTOR
    } else {
        caller.principal.trim()
    };
    let mut report = ChannelSyncReport {
        channel: FLYWHEEL_CHANNEL.to_string(),
        enabled: config.enabled,
        show_in_chat: config.show_in_chat,
        visible: config.enabled && config.show_in_chat,
        ..ChannelSyncReport::default()
    };

    let existing_ch = store.node_get(FLYWHEEL_CHANNEL_NODE_ID)?;
    if let Some(commit) =
        build_channel_node_commit(existing_ch.as_ref(), config.enabled, config.show_in_chat, actor)?
    {
        if apply_cas_commit(store, caller, commit)? {
            report.channel_node_updated = true;
        }
    }

    if !config.enabled || req.metadata_only {
        return Ok(report);
    }

    let now_ms = store.now_ms();
    let mut tasks: BTreeMap<String, Node> = BTreeMap::new();
    collect_all_nodes_by_tag(store, TAG_TASK, &mut tasks)?;
    collect_all_nodes_by_tag(store, TAG_GOAL, &mut tasks)?;
    tasks.retain(|_, t| config.is_task_in_scope(&t.tags, &t.body));

    let mut messages: BTreeMap<String, Node> = BTreeMap::new();
    collect_all_nodes_by_tag(store, TAG_MESSAGE, &mut messages)?;
    collect_all_nodes_by_tag(store, TAG_POST, &mut messages)?;
    messages.retain(|_, n| is_chat_message(n));

    let mut task_roots: BTreeMap<String, String> = BTreeMap::new();
    let mut detached_by_task: BTreeMap<String, String> = BTreeMap::new();
    let mut flywheel_msg_ids: BTreeSet<String> = BTreeSet::new();

    for task in tasks.values() {
        let raw_tid = body_str(&task.body, "thread_id")
            .map(strip_node_prefix)
            .filter(|t| !t.is_empty() && *t != task.id);
        let thread_node = raw_tid.and_then(|tid| messages.get(tid));
        let (root_id, set_tid, set_fw_tid, detached_human, reused_root) =
            plan_task_root(task, thread_node);
        task_roots.insert(task.id.clone(), root_id.clone());
        if let Some(h) = detached_human {
            detached_by_task.insert(task.id.clone(), h);
        }
        flywheel_msg_ids.insert(root_id.clone());

        if reused_root.is_none() {
            let existing_root = store.node_get(&root_id)?;
            if let Some(commit) =
                build_task_root_commit(task, &root_id, existing_root.as_ref(), actor, now_ms)?
            {
                if apply_cas_commit(store, caller, commit)? {
                    report.roots_created += 1;
                }
            }
        }
        if let Some(commit) =
            build_task_channel_commit(task, &root_id, set_tid, set_fw_tid, actor)?
        {
            if apply_cas_commit(store, caller, commit)? {
                report.tasks_migrated += 1;
            }
        }
    }

    // Seed flywheel messages from explicit channel hints, task references, and edges to tasks.
    let mut msg_task_link: BTreeMap<String, String> = BTreeMap::new();
    let mut children_by_parent: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let detached_roots: BTreeSet<&str> = detached_by_task.values().map(String::as_str).collect();
    let is_non_fw_anchored = |msg: &Node, task_id: &str| -> bool {
        if has_flywheel_channel_hint(msg) {
            return false;
        }
        let parents = message_parent_refs(msg);
        if parents.is_empty() {
            return false;
        }
        let parent_refs: Vec<(&str, Option<&Node>)> = parents
            .iter()
            .map(|pid| (pid.as_str(), messages.get(pid).or_else(|| tasks.get(pid))))
            .collect();
        is_anchored_on_non_flywheel_chat_thread(
            msg,
            &parent_refs,
            config,
            task_roots.get(task_id).map(String::as_str),
            detached_by_task.get(task_id).map(String::as_str),
        )
    };

    for msg in messages.values() {
        if has_flywheel_channel_hint(msg) {
            flywheel_msg_ids.insert(msg.id.clone());
        }
        for aid in message_about_refs(msg) {
            if tasks.contains_key(&aid) && !is_non_fw_anchored(msg, &aid) {
                flywheel_msg_ids.insert(msg.id.clone());
                msg_task_link.entry(msg.id.clone()).or_insert(aid);
            }
        }
        for pid in message_parent_refs(msg) {
            if tasks.contains_key(&pid) {
                flywheel_msg_ids.insert(msg.id.clone());
                msg_task_link.entry(msg.id.clone()).or_insert(pid);
            } else {
                children_by_parent.entry(pid).or_default().push(msg.id.clone());
            }
        }
    }

    for task_id in tasks.keys() {
        let dst = format!("node:{task_id}");
        for edge in store.edge_list(None, Some(&dst))? {
            if !is_reply_or_about_edge(&edge) {
                continue;
            }
            let Some(msg) = messages.get(&edge.src) else {
                continue;
            };
            if !is_reply_edge(&edge) && is_non_fw_anchored(msg, task_id) {
                continue;
            }
            flywheel_msg_ids.insert(edge.src.clone());
            msg_task_link.entry(edge.src).or_insert_with(|| task_id.clone());
        }
    }

    // Propagate transitively across reply chains (both body parent refs and incoming reply edges).
    let mut queue: VecDeque<String> = flywheel_msg_ids.iter().cloned().collect();
    while let Some(mid) = queue.pop_front() {
        if detached_roots.contains(mid.as_str()) {
            continue;
        }
        if let Some(kids) = children_by_parent.get(&mid) {
            for kid in kids {
                if !detached_roots.contains(kid.as_str()) && flywheel_msg_ids.insert(kid.clone()) {
                    queue.push_back(kid.clone());
                }
            }
        }
        let dst = format!("node:{mid}");
        for edge in store.edge_list(None, Some(&dst))? {
            if is_reply_edge(&edge)
                && messages.contains_key(&edge.src)
                && !detached_roots.contains(edge.src.as_str())
                && flywheel_msg_ids.insert(edge.src.clone())
            {
                queue.push_back(edge.src);
            }
        }
    }

    for mid in &flywheel_msg_ids {
        if detached_roots.contains(mid.as_str()) {
            continue;
        }
        let Some(msg) = messages.get(mid) else {
            continue;
        };
        let (repoint_root, repoint_from_owned): (Option<&str>, Vec<String>) =
            if let Some(tid) = msg_task_link.get(mid) {
                if let Some(root_id) = task_roots.get(tid) {
                    let mut from = vec![tid.clone()];
                    if let Some(h) = detached_by_task.get(tid) {
                        from.push(h.clone());
                    }
                    if message_parent_refs(msg).is_empty() && root_id != mid {
                        from.push(mid.clone());
                    }
                    (Some(root_id.as_str()), from)
                } else {
                    (None, Vec::new())
                }
            } else {
                (None, Vec::new())
            };
        let repoint_from: Vec<&str> = repoint_from_owned.iter().map(String::as_str).collect();
        if let Some(commit) = build_message_channel_commit(msg, repoint_root, &repoint_from, actor)?
        {
            if apply_cas_commit(store, caller, commit)? {
                report.messages_migrated += 1;
            }
        }
    }

    Ok(report)
}

#[cfg(test)]
mod batch_tag_scan_tests {
    use super::*;
    #[cfg(test)]
    use impromptu_store::Store;
    use impromptu_store::backend::{
        CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema, TaggedPageResult,
    };
    use impromptu_store::{in_memory_store, NodePutReq};
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingBackend {
        inner: Arc<dyn StoreBackend>,
        read_calls: Arc<AtomicUsize>,
        node_read_calls: Arc<AtomicUsize>,
        tagged_page_calls: Arc<AtomicUsize>,
    }

    impl StoreBackend for CountingBackend {
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.read_calls.fetch_add(1, Ordering::Relaxed);
            if matches!(req, StoreRead::Node { .. }) {
                self.node_read_calls.fetch_add(1, Ordering::Relaxed);
            }
            self.inner.read(req)
        }
        fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
            self.tagged_page_calls.fetch_add(1, Ordering::Relaxed);
            self.inner.query_tagged_page(req)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    #[test]
    fn collect_nodes_by_tag_with_exclusion_paginates_without_per_node_reads() {
        let read_calls = Arc::new(AtomicUsize::new(0));
        let node_read_calls = Arc::new(AtomicUsize::new(0));
        let tagged_page_calls = Arc::new(AtomicUsize::new(0));
        let backend = Arc::new(CountingBackend {
            inner: in_memory_store().backend().clone(),
            read_calls: Arc::clone(&read_calls),
            node_read_calls: Arc::clone(&node_read_calls),
            tagged_page_calls: Arc::clone(&tagged_page_calls),
        });
        let store: Store = Store::from_backend(backend);
        let owner = Caller::new("human:owner");
        // Insert > PAGE_LIMIT (500) live approved tasks plus done/archived/deleted tasks.
        for i in 0..540 {
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(format!("task-live-{i:04}")),
                        tags: vec!["task".into(), "status:approved".into(), "flywheel".into()],
                        body: json!({"title": format!("T{i}")}),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        for i in 0..25 {
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(format!("task-done-{i:02}")),
                        tags: vec!["task".into(), "status:approved".into(), "status:done".into()],
                        body: json!({}),
                        expected_version: None,
                    },
                )
                .unwrap();
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(format!("task-arch-{i:02}")),
                        tags: vec!["task".into(), "status:approved".into(), "archived".into()],
                        body: json!({}),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("task-deleted".into()),
                    tags: vec!["task".into(), "status:approved".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
        store.node_delete(&owner, "task-deleted", None).unwrap();

        read_calls.store(0, Ordering::Relaxed);
        node_read_calls.store(0, Ordering::Relaxed);
        tagged_page_calls.store(0, Ordering::Relaxed);
        let mut out = BTreeMap::new();
        collect_nodes_by_tag_with_exclusion(
            store.as_hooked_backend().as_ref(),
            "status:approved",
            TagExclusion {
                exclude_tags: vec!["status:done".to_string(), "archived".to_string()],
                ..Default::default()
            },
            &mut out,
        )
        .unwrap();

        assert_eq!(out.len(), 540);
        assert!(out.keys().all(|k| k.starts_with("task-live-")));
        assert_eq!(
            node_read_calls.load(Ordering::Relaxed),
            0,
            "batched query_tagged_page scan must issue zero per-node StoreRead::Node calls"
        );
        assert_eq!(
            read_calls.load(Ordering::Relaxed),
            0,
            "batched query_tagged_page scan must issue zero StoreBackend::read calls"
        );
        let pages = tagged_page_calls.load(Ordering::Relaxed);
        assert!(
            (2..=4).contains(&pages),
            "expected paginated query_tagged_page calls (2..=4) for 540 live nodes, got {pages}"
        );
    }

    fn seed_flywheel_task(store: &Store, caller: &Caller, task_id: &str, origin_thread_id: &str) -> String {
        let root_id = task_root_message_id(task_id);
        store
            .commit_as(
                caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(root_id.clone()),
                        tags: vec![
                            TAG_MESSAGE.into(),
                            FLYWHEEL_CHANNEL_TAG.into(),
                            TAG_FLYWHEEL_TASK_ROOT.into(),
                        ],
                        owner: caller.principal.clone(),
                        body: json!({
                            "body": format!("[task] {task_id} (in_progress, P2): Test"),
                            "channel": FLYWHEEL_CHANNEL,
                            "node_id": task_id,
                            "task_id": task_id,
                            "thread_id": root_id,
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some(task_id.into()),
                        tags: vec![
                            TAG_TASK.into(),
                            "status:in_progress".into(),
                            FLYWHEEL_CHANNEL_TAG.into(),
                        ],
                        owner: caller.principal.clone(),
                        body: json!({
                            "title": "Test task",
                            "status": "in_progress",
                            "channel": FLYWHEEL_CHANNEL,
                            "thread_id": root_id,
                            "activity_thread_id": root_id,
                            "origin_thread_id": origin_thread_id,
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: root_id.clone(),
                        dst: Handle::Node(task_id.into()),
                        kind: Some(EDGE_ABOUT.into()),
                    },
                ],
            )
            .unwrap();
        root_id
    }

    #[test]
    fn non_flywheel_chat_replies_linked_to_tasks_stay_out_of_flywheel_across_all_three_paths() {
        let store = in_memory_store();
        let owner = Caller::new("human:owner");
        store.install_hook_plugin(&ChannelPopulator::default()).unwrap();

        // Seed explicit `channel:main` root, untagged legacy `main` root, and `channel:eng` root.
        store
            .commit_as(
                &owner,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-main-root".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into(), "view:chat".into()],
                        owner: owner.principal.clone(),
                        body: json!({ "body": "Main root", "channel": "main" }),
                    },
                    CommitOp::PutNode {
                        id: Some("msg-untagged-root".into()),
                        tags: vec![TAG_MESSAGE.into(), "view:chat".into()],
                        owner: owner.principal.clone(),
                        body: json!({ "body": "Untagged main root" }),
                    },
                    CommitOp::PutNode {
                        id: Some("msg-eng-root".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:eng".into()],
                        owner: owner.principal.clone(),
                        body: json!({ "body": "Eng root", "channel": "eng" }),
                    },
                ],
            )
            .unwrap();

        let _fw_root = seed_flywheel_task(&store, &owner, "task-830-test", "msg-main-root");

        // 1. Live `collect_message_commits`: replies on explicit main, untagged main, eng,
        //    nested reply to a task-linked main reply, and about-edge-only reply + its child.
        store
            .commit_as(
                &owner,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-reply-main".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into(), "view:brief".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Decision reply on main",
                            "channel": "main",
                            "thread_id": "msg-main-root",
                            "node_id": "task-830-test",
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-reply-main".into(),
                        dst: Handle::Node("msg-main-root".into()),
                        kind: Some(EDGE_REPLIES_TO.into()),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-reply-main".into(),
                        dst: Handle::Node("task-830-test".into()),
                        kind: Some(EDGE_ABOUT.into()),
                    },
                    CommitOp::PutNode {
                        id: Some("msg-reply-untagged".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Reply on untagged root",
                            "channel": "main",
                            "thread_id": "msg-untagged-root",
                            "node_id": "task-830-test",
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-reply-untagged".into(),
                        dst: Handle::Node("msg-untagged-root".into()),
                        kind: Some(EDGE_REPLIES_TO.into()),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-reply-untagged".into(),
                        dst: Handle::Node("task-830-test".into()),
                        kind: Some(EDGE_ABOUT.into()),
                    },
                    CommitOp::PutNode {
                        id: Some("msg-reply-eng".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:eng".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Task reply on eng",
                            "channel": "eng",
                            "thread_id": "msg-eng-root",
                            "node_id": "task-830-test",
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-reply-eng".into(),
                        dst: Handle::Node("msg-eng-root".into()),
                        kind: Some(EDGE_REPLIES_TO.into()),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-reply-eng".into(),
                        dst: Handle::Node("task-830-test".into()),
                        kind: Some(EDGE_ABOUT.into()),
                    },
                    // Nested reply whose parent is `msg-reply-main` (carries `node_id: task-830-test`).
                    CommitOp::PutNode {
                        id: Some("msg-nested-main".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Nested follow-up",
                            "channel": "main",
                            "thread_id": "msg-reply-main",
                            "node_id": "task-830-test",
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-nested-main".into(),
                        dst: Handle::Node("msg-reply-main".into()),
                        kind: Some(EDGE_REPLIES_TO.into()),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-nested-main".into(),
                        dst: Handle::Node("task-830-test".into()),
                        kind: Some(EDGE_ABOUT.into()),
                    },
                    // `about`-edge-only message (no `body.node_id`) + its child reply on main.
                    CommitOp::PutNode {
                        id: Some("msg-about-edge-only".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "About-edge-only reply",
                            "channel": "main",
                            "thread_id": "msg-main-root",
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-about-edge-only".into(),
                        dst: Handle::Node("msg-main-root".into()),
                        kind: Some(EDGE_REPLIES_TO.into()),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-about-edge-only".into(),
                        dst: Handle::Node("task-830-test".into()),
                        kind: Some(EDGE_ABOUT.into()),
                    },
                    CommitOp::PutNode {
                        id: Some("msg-about-edge-child".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Child of about-edge-only reply",
                            "channel": "main",
                            "thread_id": "msg-about-edge-only",
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-about-edge-child".into(),
                        dst: Handle::Node("msg-about-edge-only".into()),
                        kind: Some(EDGE_REPLIES_TO.into()),
                    },
                ],
            )
            .unwrap();

        let assert_untouched = |stage: &str| {
            for (id, want_ch) in [
                ("msg-main-root", Some("main")),
                ("msg-untagged-root", None),
                ("msg-eng-root", Some("eng")),
                ("msg-reply-main", Some("main")),
                ("msg-reply-untagged", Some("main")),
                ("msg-reply-eng", Some("eng")),
                ("msg-nested-main", Some("main")),
                ("msg-about-edge-only", Some("main")),
                ("msg-about-edge-child", Some("main")),
            ] {
                let n = store.node_get(id).unwrap().unwrap();
                assert!(
                    !n.has_tag(FLYWHEEL_CHANNEL_TAG),
                    "[{stage}] {id} unexpectedly migrated to {FLYWHEEL_CHANNEL_TAG}: {:?}",
                    n.tags
                );
                assert_eq!(n.version, 1, "[{stage}] {id} expected 0 migration commits");
                if let Some(ch) = want_ch {
                    assert!(n.has_tag(&format!("channel:{ch}")), "[{stage}] {id} missing channel:{ch}");
                    assert_eq!(n.body["channel"], json!(ch), "[{stage}] {id}");
                }
            }
        };

        assert_untouched("collect_message_commits");

        // 2. Subsequent task edit triggers `collect_task_commits` (incoming edge BFS).
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PatchNode {
                    id: "task-830-test".into(),
                    patch: json!({ "summary": "Edited task summary" }),
                    actor: owner.principal.clone(),
                }],
            )
            .unwrap();
        assert_untouched("collect_task_commits");

        // 3. Full `sync_store_channel` backfill pass emits 0 message migrations.
        let report = sync_store_channel(
            store.as_hooked_backend().as_ref(),
            &owner,
            &FlywheelConfig::default(),
            &ChannelSyncReq::default(),
        )
        .unwrap();
        assert_eq!(report.messages_migrated, 0, "sync_store_channel report: {report:?}");
        assert_untouched("sync_store_channel");
    }

    #[test]
    fn flywheel_migration_preserved_for_detached_standalone_task_dangling_mixed_and_direct_reply() {
        let store = in_memory_store();
        store.seed_owner("human:owner").unwrap();
        let owner = Caller::new("human:owner");

        // Seed nodes BEFORE installing `ChannelPopulator` so we can verify `sync_store_channel`,
        // then test live `collect_message_commits` and `collect_task_commits` too.
        store
            .commit_as(
                &owner,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-main-other".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({ "body": "Other main thread", "channel": "main" }),
                    },
                    CommitOp::PutNode {
                        id: Some("msg-detached-human".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({ "body": "Legacy attached human root", "channel": "main" }),
                    },
                    CommitOp::PutNode {
                        id: Some("task-legacy".into()),
                        tags: vec![TAG_TASK.into(), "status:todo".into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "title": "Legacy attached task",
                            "status": "todo",
                            "channel": "main",
                            "thread_id": "msg-detached-human",
                        }),
                    },
                    // Detached human root reply + `node_id: task-legacy` -> migrates & repoints.
                    CommitOp::PutNode {
                        id: Some("msg-detached-reply".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Reply on detached human root",
                            "channel": "main",
                            "thread_id": "msg-detached-human",
                            "reply_to": "msg-detached-human",
                            "node_id": "task-legacy",
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-detached-reply".into(),
                        dst: Handle::Node("task-legacy".into()),
                        kind: Some(EDGE_ABOUT.into()),
                    },
                    // Standalone `node_id: task-legacy` (no parents) -> migrates & repoints.
                    CommitOp::PutNode {
                        id: Some("msg-standalone".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Standalone task note",
                            "channel": "main",
                            "node_id": "task-legacy",
                        }),
                    },
                    // Parent is `task-legacy` -> migrates & repoints.
                    CommitOp::PutNode {
                        id: Some("msg-parent-task".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Parent is bare task",
                            "channel": "main",
                            "thread_id": "task-legacy",
                        }),
                    },
                    // Dangling parent ID + `node_id: task-legacy` -> migrates.
                    CommitOp::PutNode {
                        id: Some("msg-dangling-parent".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Dangling parent",
                            "channel": "main",
                            "thread_id": "msg-does-not-exist",
                            "node_id": "task-legacy",
                        }),
                    },
                    // Soft-deleted parent + `node_id: task-legacy` -> migrates.
                    CommitOp::PutNode {
                        id: Some("msg-deleted-parent".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({ "body": "To be deleted", "channel": "main" }),
                    },
                    CommitOp::PutNode {
                        id: Some("msg-child-of-deleted".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Deleted parent reply",
                            "channel": "main",
                            "thread_id": "msg-deleted-parent",
                            "node_id": "task-legacy",
                        }),
                    },
                    // Explicit flywheel hint even with live main parent -> migrates.
                    CommitOp::PutNode {
                        id: Some("msg-explicit-fw-hint".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Explicit flywheel channel body hint",
                            "channel": FLYWHEEL_CHANNEL,
                            "thread_id": "msg-main-other",
                            "node_id": "task-legacy",
                        }),
                    },
                    // Mixed parents: non-flywheel `thread_id` + flywheel-hinted `reply_to` -> migrates.
                    CommitOp::PutNode {
                        id: Some("msg-fw-anchor".into()),
                        tags: vec![TAG_MESSAGE.into(), FLYWHEEL_CHANNEL_TAG.into()],
                        owner: owner.principal.clone(),
                        body: json!({ "body": "FW anchor", "channel": FLYWHEEL_CHANNEL }),
                    },
                    CommitOp::PutNode {
                        id: Some("msg-mixed-fw-parent".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Mixed main + fw parents",
                            "channel": "main",
                            "thread_id": "msg-main-other",
                            "reply_to": "msg-fw-anchor",
                            "node_id": "task-legacy",
                        }),
                    },
                    // Mixed parents: non-flywheel `thread_id` + `detached_human` `reply_to` -> migrates.
                    CommitOp::PutNode {
                        id: Some("msg-mixed-detached-parent".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Mixed main + detached parents",
                            "channel": "main",
                            "thread_id": "msg-main-other",
                            "reply_to": "msg-detached-human",
                            "node_id": "task-legacy",
                        }),
                    },
                    // Mixed parents: non-flywheel `thread_id` + in-scope task `reply_to` -> migrates.
                    CommitOp::PutNode {
                        id: Some("msg-mixed-task-parent".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Mixed main + task parents",
                            "channel": "main",
                            "thread_id": "msg-main-other",
                            "reply_to": "task-legacy",
                        }),
                    },
                    // Direct `replies_to` edge to task (even with `thread_id: msg-main-other`) -> migrates.
                    CommitOp::PutNode {
                        id: Some("msg-direct-reply-edge".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Direct replies_to edge to task",
                            "channel": "main",
                            "thread_id": "msg-main-other",
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-direct-reply-edge".into(),
                        dst: Handle::Node("task-legacy".into()),
                        kind: Some(EDGE_ABOUT.into()),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "msg-direct-reply-edge".into(),
                        dst: Handle::Node("task-legacy".into()),
                        kind: Some(EDGE_REPLIES_TO.into()),
                    },
                    // Control: reply on unrelated `msg-main-other` with only `node_id: task-legacy` -> stays on main.
                    CommitOp::PutNode {
                        id: Some("msg-unrelated-main-reply".into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "body": "Unrelated main thread reply",
                            "channel": "main",
                            "thread_id": "msg-main-other",
                            "node_id": "task-legacy",
                        }),
                    },
                ],
            )
            .unwrap();
        store.node_delete(&owner, "msg-deleted-parent", None).unwrap();

        sync_store_channel(
            store.as_hooked_backend().as_ref(),
            &owner,
            &FlywheelConfig::default(),
            &ChannelSyncReq::default(),
        )
        .unwrap();

        let legacy_root = task_root_message_id("task-legacy");
        for id in [
            "msg-detached-reply",
            "msg-standalone",
            "msg-parent-task",
            "msg-dangling-parent",
            "msg-child-of-deleted",
            "msg-explicit-fw-hint",
            "msg-mixed-fw-parent",
            "msg-mixed-detached-parent",
            "msg-mixed-task-parent",
            "msg-direct-reply-edge",
        ] {
            let n = store.node_get(id).unwrap().unwrap();
            assert!(n.has_tag(FLYWHEEL_CHANNEL_TAG), "{id} should migrate to {FLYWHEEL_CHANNEL_TAG}: {:?}", n.tags);
            assert_eq!(n.body["channel"], json!(FLYWHEEL_CHANNEL), "{id}");
        }
        assert_eq!(
            store.node_get("msg-detached-reply").unwrap().unwrap().body["thread_id"],
            json!(legacy_root)
        );
        assert_eq!(
            store.node_get("msg-standalone").unwrap().unwrap().body["thread_id"],
            json!(legacy_root)
        );
        assert_eq!(
            store.node_get("msg-parent-task").unwrap().unwrap().body["thread_id"],
            json!(legacy_root)
        );

        // Detached human root and unrelated main reply stay on `main`.
        for id in ["msg-detached-human", "msg-main-other", "msg-unrelated-main-reply"] {
            let n = store.node_get(id).unwrap().unwrap();
            assert!(n.has_tag("channel:main"), "{id} must stay on main");
            assert!(!n.has_tag(FLYWHEEL_CHANNEL_TAG), "{id} must not enter flywheel");
        }

        // Also verify live `collect_message_commits` on `ChannelPopulator` for mixed/dangling/fw_root.
        store.install_hook_plugin(&ChannelPopulator::default()).unwrap();
        for (id, body) in [
            (
                "msg-live-fw-root-reply",
                json!({
                    "body": "Reply on fw root",
                    "channel": "main",
                    "thread_id": legacy_root,
                    "node_id": "task-legacy",
                }),
            ),
            (
                "msg-live-dangling",
                json!({
                    "body": "Live dangling parent",
                    "channel": "main",
                    "thread_id": "msg-missing-live",
                    "node_id": "task-legacy",
                }),
            ),
            (
                "msg-live-mixed-detached",
                json!({
                    "body": "Live mixed detached parent",
                    "channel": "main",
                    "thread_id": "msg-main-other",
                    "reply_to": "msg-detached-human",
                    "node_id": "task-legacy",
                }),
            ),
        ] {
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec![TAG_MESSAGE.into(), "channel:main".into()],
                        body,
                        expected_version: None,
                    },
                )
                .unwrap();
            let n = store.node_get(id).unwrap().unwrap();
            assert!(n.has_tag(FLYWHEEL_CHANNEL_TAG), "{id} should migrate live: {:?}", n.tags);
        }
    }
}
