//! Domain-owned task list query parsing, filtering, pagination, JSON enrichment,
//! summary assembly, and proposal deferral (`specs/tasks.md` §§5, 7.1, 7.2, 7.5).
//!
//! Zero dependency on sibling runtime/policy plugins and zero raw wait-tag parsing;
//! callers inject wait-token predicates and pre-projected wait/review/change values.

use crate::badge::{
    badge_aria_label, evaluate_badge_from_nodes, format_nav_badge_count, snapshot_nodes_map,
    TaskBadgeSummary,
};
use crate::blocker::{
    collect_unresolved_dep_refs, resolve_blocker_for_view, strip_raw_blocker_errors,
    BlockerWaitRef,
};
use crate::config::{
    BadgePreset, BadgeScope, BadgeTone, TaskBadgeConfig, TaskDefaultTab, TasksConfig,
};
use crate::engine::{node_to_task, now_unix_ms};
use crate::projection::{
    build_origin_entry, build_prereq_entry, completed_at_ms_of, count_done_windows,
    deferred_until_ms_of, extract_task_areas, file_scopes_of, is_snoozed, project_workstreams,
    snippet_chars, stage_entered_ms_of, AttentionReason, MergeTrainSummary, NeedsYouCounts,
    StageCounts, TaskAttention, TaskChangeView, TaskEdgeGraph, TaskEdgesView, TaskReviewView,
    TaskTriageContext, TaskTriageItem, TaskTriageRelatedTask, WorkstreamView,
};
use crate::types::{
    blocked_kind_of, has_open_decision, has_tag, is_container_node, parse_node_handle,
    status_of_node, validate_task_id, BlockedKind, TaskGetResp, TaskListView, TaskReadiness,
    TaskStatus, EDGE_KIND_DERIVED_FROM, TAG_CIRCUIT_OPEN, TAG_PREFIX_CHANNEL, TAG_SUPERSEDED,
    TAG_TASK, TAG_TASK_PROPOSAL,
};
use impromptu_store::{Caller, CommitOp, Handle, Node, Precondition, Store};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const DEFAULT_TASK_LIST_LIMIT: usize = 100;
pub const MAX_TASK_LIST_LIMIT: usize = 500;
pub const MAX_TASK_SNIPPET_CHARS: usize = 240;

const PASSTHROUGH_BODY_KEYS: &[&str] = &[
    "created_ms",
    "active_form_at_ms",
    "parked_reason",
    "origin_message_id",
    "origin_thread_id",
    "discussion_thread_id",
    "activity_thread_id",
    "thread_id",
    "dispatched_worker",
    "dispatched_workers",
    "dispatched_reviewer",
    "dispatched_reviewers",
];

fn non_empty_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn query_str<'a>(q: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    q.get(key).map(String::as_str).map(str::trim).filter(|s| !s.is_empty())
}

/// Parses a boolean query parameter (`true|1|yes` / `false|0|no`).
pub fn parse_bool_param(field: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        other => Err(format!("invalid boolean {field} '{other}'")),
    }
}

/// Validates a short facet slug (`area`, `channel`, or `tag`).
pub fn is_valid_facet_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Returns `true` for live, non-snoozed `status:pending` `task_proposal` nodes.
pub fn is_active_pending_proposal(node: &Node, now_ms: i64) -> bool {
    !node.deleted
        && !has_tag(&node.tags, TAG_TASK)
        && has_tag(&node.tags, TAG_TASK_PROPOSAL)
        && has_tag(&node.tags, "status:pending")
        && !is_snoozed(node, None, now_ms)
}

/// Resolves a task's internal activity/coordination thread ID (`activity_thread_id`), if set.
pub fn task_activity_thread_id(node: &Node) -> Option<String> {
    non_empty_str(&node.body, "activity_thread_id").map(str::to_string)
}

/// Resolves a task's preferred human-facing discussion thread ID
/// (`discussion_thread_id` -> non-activity `thread_id` -> `origin_thread_id`).
pub fn task_thread_id(node: &Node) -> Option<String> {
    let activity = non_empty_str(&node.body, "activity_thread_id");
    non_empty_str(&node.body, "discussion_thread_id")
        .or_else(|| non_empty_str(&node.body, "thread_id").filter(|t| Some(*t) != activity))
        .or_else(|| non_empty_str(&node.body, "origin_thread_id"))
        .map(str::to_string)
}

/// Resolves a node's channel from `body.channel` or its `channel:<name>` tag.
pub fn node_channel_name(node: &Node) -> Option<String> {
    non_empty_str(&node.body, "channel").map(str::to_string).or_else(|| {
        node.tags
            .iter()
            .find_map(|t| t.strip_prefix(TAG_PREFIX_CHANNEL))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

/// Returns `true` when `thread_id` or any `derived_from` origin is shared with at least one
/// other live, non-`superseded` task (`1:N` provenance).
pub fn is_shared_discussion_thread(
    store: &Store,
    task_id: &str,
    thread_id: Option<&str>,
    derived_from: &[String],
    active_nodes: &[Node],
) -> bool {
    let Some(tid) = thread_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if active_nodes.iter().any(|n| {
        n.id != task_id
            && !n.deleted
            && has_tag(&n.tags, TAG_TASK)
            && !has_tag(&n.tags, TAG_SUPERSEDED)
            && (task_thread_id(n).as_deref() == Some(tid)
                || non_empty_str(&n.body, "origin_thread_id") == Some(tid))
    }) {
        return true;
    }
    let mut sibling_ids = BTreeSet::new();
    for raw in derived_from {
        let Some(oid) = parse_node_handle(raw).or_else(|| {
            let t = raw.trim();
            (!t.is_empty()).then_some(t)
        }) else {
            continue;
        };
        let dst = Handle::Node(oid.to_string()).as_str();
        if let Ok(edges) = store.edge_list_kind(None, Some(&dst), Some(EDGE_KIND_DERIVED_FROM)) {
            for e in edges {
                if e.src != task_id {
                    sibling_ids.insert(e.src);
                }
            }
        }
    }
    if sibling_ids.is_empty() {
        return false;
    }
    let ids: Vec<String> = sibling_ids.into_iter().take(64).collect();
    let Ok(map) = snapshot_nodes_map(store, &ids) else {
        return false;
    };
    map.values().any(|n| {
        !n.deleted && has_tag(&n.tags, TAG_TASK) && !has_tag(&n.tags, TAG_SUPERSEDED)
    })
}

/// Resolved discussion and distinct activity thread payload for a task detail read.
#[derive(Debug, Clone)]
pub struct TaskDetailThreads {
    pub thread_id: Option<String>,
    pub thread_channel: Option<String>,
    pub shared_thread: bool,
    pub thread: Vec<Value>,
    pub activity_thread_id: Option<String>,
    pub activity_thread: Vec<Value>,
}

fn msg_belongs_to_thread(msg: &Value, thread_id: &str) -> bool {
    msg.get("id").and_then(Value::as_str) == Some(thread_id)
        || msg.get("thread_id").and_then(Value::as_str) == Some(thread_id)
}

/// Resolves a task's live discussion thread root ID (when present and non-deleted) and
/// target channel (defaulting a live thread root without an explicit channel to `"main"`,
/// otherwise falling back to the task's own channel).
pub fn resolve_live_discussion_target(
    store: &Store,
    task: &Node,
) -> Result<(Option<String>, Option<String>), String> {
    let live_root = match task_thread_id(task) {
        Some(tid) => store.node_get(&tid)?.filter(|n| !n.deleted),
        None => None,
    };
    let live_tid = live_root.as_ref().map(|n| n.id.clone());
    let channel = live_root
        .as_ref()
        .map(|n| node_channel_name(n).unwrap_or_else(|| "main".to_string()))
        .or_else(|| node_channel_name(task));
    Ok((live_tid, channel))
}

/// Separates a task's human-facing discussion thread from a distinct `activity_thread_id`
/// and resolves `thread_channel` and `shared_thread` via a caller-supplied thread loader.
pub fn resolve_task_detail_threads<F>(
    store: &Store,
    root_node: &Node,
    derived_from: &[String],
    active_nodes: &[Node],
    mut load_thread: F,
) -> TaskDetailThreads
where
    F: FnMut(Option<String>) -> (Option<String>, Vec<Value>),
{
    let activity_thread_id = task_activity_thread_id(root_node);
    let (thread_id, mut thread) = load_thread(task_thread_id(root_node));
    let activity_thread = match activity_thread_id.as_deref() {
        Some(act_id) if thread_id.as_deref() != Some(act_id) => {
            thread.retain(|m| !msg_belongs_to_thread(m, act_id));
            let mut act_msgs = load_thread(Some(act_id.to_string())).1;
            act_msgs.retain(|m| msg_belongs_to_thread(m, act_id));
            act_msgs
        }
        _ => Vec::new(),
    };
    let thread_channel = thread_id
        .as_deref()
        .and_then(|tid| store.node_get(tid).ok().flatten())
        .filter(|n| !n.deleted)
        .map(|n| node_channel_name(&n).unwrap_or_else(|| "main".to_string()))
        .or_else(|| node_channel_name(root_node));
    let shared_thread = is_shared_discussion_thread(
        store,
        &root_node.id,
        thread_id.as_deref(),
        derived_from,
        active_nodes,
    );
    TaskDetailThreads {
        thread_id,
        thread_channel,
        shared_thread,
        thread,
        activity_thread_id,
        activity_thread,
    }
}

/// Collapses whitespace into single spaces, strips control characters, and truncates on a
/// UTF-8 char boundary to at most `max_bytes`, returning `None` when empty.
pub fn flatten_single_line_bytes(raw: &str, max_bytes: usize) -> Option<String> {
    let flat: String = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let mut end = flat.len().min(max_bytes);
    while end > 0 && !flat.is_char_boundary(end) {
        end -= 1;
    }
    let trimmed = flat[..end].trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Normalized viewer human-handle set used to match `me` / human principals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerHandles {
    handles: BTreeSet<String>,
}

impl Default for ViewerHandles {
    fn default() -> Self {
        Self { handles: BTreeSet::from(["owner".to_string(), "human".to_string()]) }
    }
}

impl ViewerHandles {
    pub fn insert(&mut self, handle: &str) {
        let clean = handle.trim().to_ascii_lowercase();
        if !clean.is_empty() {
            self.handles.insert(clean);
        }
    }

    pub fn matches_human_id(&self, id: &str) -> bool {
        let lc = id.trim().trim_start_matches('@').to_ascii_lowercase();
        let bare = lc.strip_prefix("human:").unwrap_or(&lc);
        self.handles.contains(bare)
    }

    pub fn matches_principal(&self, raw: &str) -> bool {
        let lc = raw.trim().trim_start_matches('@').to_ascii_lowercase();
        if let Some(id) = lc.strip_prefix("human:") {
            self.handles.contains(id)
        } else {
            !lc.contains(':') && self.handles.contains(&lc)
        }
    }
}

/// Serializable `/api/tasks/summary` payload (`specs/tasks.md` §7.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TasksSummaryResponse {
    pub ok: bool,
    pub store_id: String,
    #[serde(flatten)]
    pub badge: TaskBadgeSummary,
    pub scope: BadgeScope,
    pub default_tab: TaskDefaultTab,
    pub total: usize,
    pub needs_decision_count: usize,
    pub active_count: usize,
    pub open_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_count: Option<usize>,
    pub needs_you_counts: NeedsYouCounts,
    pub stage_counts: StageCounts,
    pub todo_ready_count: usize,
    pub running_count: usize,
    pub done_30m_count: usize,
    pub done_24h_count: usize,
    pub default_defer_ms: i64,
    pub merge_train: Option<MergeTrainSummary>,
}

/// Returns the zeroed, hidden summary payload when `plugins.tasks` is disabled.
pub fn disabled_tasks_summary(store_id: String, tasks_cfg: &TasksConfig) -> TasksSummaryResponse {
    let badge_cfg = &tasks_cfg.badge;
    let empty_parents = BTreeMap::new();
    let empty_children = BTreeMap::new();
    let mut badge =
        evaluate_badge_from_nodes(&[], &empty_parents, &empty_children, &[], badge_cfg);
    badge.hidden = true;
    TasksSummaryResponse {
        ok: true,
        store_id,
        badge,
        scope: badge_cfg.scope,
        default_tab: tasks_cfg.default_tab.normalized(),
        total: 0,
        needs_decision_count: 0,
        active_count: 0,
        open_count: 0,
        custom_count: None,
        needs_you_counts: NeedsYouCounts::default(),
        stage_counts: StageCounts::default(),
        todo_ready_count: 0,
        running_count: 0,
        done_30m_count: 0,
        done_24h_count: 0,
        default_defer_ms: tasks_cfg.sla.default_defer_ms,
        merge_train: None,
    }
}

/// Inputs for assembling a [`TasksSummaryResponse`] from a loaded projection.
pub struct SummaryAssembleInput<'a> {
    pub store_id: String,
    pub tasks_cfg: &'a TasksConfig,
    pub tasks: &'a [Node],
    pub done_slice: &'a [Node],
    pub proposals: &'a [Node],
    pub graph: &'a TaskEdgeGraph,
    pub live_ids: &'a BTreeSet<String>,
    pub attentions: &'a BTreeMap<String, TaskAttention>,
    pub peer_decision_count: usize,
    pub peer_review_count: usize,
    pub peer_triage_count: usize,
    pub merge_train: Option<MergeTrainSummary>,
    pub truncated: bool,
    pub now_ms: i64,
}

/// Computes badge, typed `Needs You` counts, leaf stage counts, and rolling `Done` windows.
pub fn assemble_tasks_summary(inp: SummaryAssembleInput<'_>) -> TasksSummaryResponse {
    let badge_cfg = &inp.tasks_cfg.badge;
    let parent_by_child = &inp.graph.parent_by_child;
    let children_by_parent = &inp.graph.children_by_parent;
    let mut badge = evaluate_badge_from_nodes(
        inp.tasks,
        parent_by_child,
        children_by_parent,
        inp.proposals,
        badge_cfg,
    );
    badge.truncated = inp.truncated;

    let mut needs_you_counts = NeedsYouCounts::default();
    for att in inp.attentions.values() {
        needs_you_counts.record(att.reason);
    }
    needs_you_counts.decision += inp.peer_decision_count;
    needs_you_counts.review += inp.peer_review_count;
    needs_you_counts.triage += inp.proposals.len() + inp.peer_triage_count;
    needs_you_counts.total = needs_you_counts.decision
        + needs_you_counts.review
        + needs_you_counts.triage
        + needs_you_counts.stalled;

    if matches!(badge_cfg.preset, BadgePreset::NeedsYou | BadgePreset::WaitingOnMe) {
        let c = if badge_cfg.preset == BadgePreset::NeedsYou {
            needs_you_counts.total
        } else {
            needs_you_counts.decision + needs_you_counts.review + needs_you_counts.triage
        };
        badge.count = c;
        badge.hidden = c == 0;
        badge.display = format_nav_badge_count(c, badge_cfg.cap);
        badge.aria_label = badge_aria_label(badge_cfg.preset, c);
        if badge_cfg.preset == BadgePreset::NeedsYou
            && badge_cfg.tone == BadgeTone::Auto
            && needs_you_counts.stalled > 0
        {
            badge.tone = BadgeTone::Danger;
        }
    }

    let (done_total, done_30m_count, done_24h_count) =
        count_done_windows(inp.done_slice, children_by_parent, inp.now_ms);
    let done_ids: BTreeSet<&str> = inp
        .done_slice
        .iter()
        .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK) && status_of_node(n) == TaskStatus::Done)
        .map(|n| n.id.as_str())
        .collect();
    let mut stage_counts = StageCounts { done: done_total, ..StageCounts::default() };
    let mut todo_ready_count = 0usize;
    for n in inp.tasks {
        if !inp.live_ids.contains(&n.id) || inp.graph.is_container(n, inp.live_ids) {
            continue;
        }
        match status_of_node(n) {
            TaskStatus::Blocked if !crate::badge::has_terminal_done_resolution(n) => {
                stage_counts.blocked += 1;
            }
            TaskStatus::InProgress => stage_counts.in_progress += 1,
            TaskStatus::InReview => stage_counts.in_review += 1,
            TaskStatus::Approved => stage_counts.approved += 1,
            TaskStatus::Todo => {
                stage_counts.todo += 1;
                let ready = inp
                    .graph
                    .depends_on
                    .get(&n.id)
                    .is_none_or(|deps| deps.iter().all(|d| done_ids.contains(d.as_str())));
                if ready {
                    todo_ready_count += 1;
                }
            }
            _ => {}
        }
    }
    let running_count = stage_counts.in_progress + stage_counts.in_review;

    let count_for = |preset: BadgePreset| {
        if badge_cfg.preset == preset {
            return badge.count;
        }
        let preset_cfg = TaskBadgeConfig { preset, ..badge_cfg.clone() };
        evaluate_badge_from_nodes(
            inp.tasks,
            parent_by_child,
            children_by_parent,
            inp.proposals,
            &preset_cfg,
        )
        .count
    };

    // Fold viewer-scoped decision/review attentions (e.g. an `in_progress` task or container
    // legacy goal awaiting the viewer) into `needs_decision_count` and `attention_count` without
    // double-counting nodes already matched by `evaluate_badge_from_nodes`.
    let live_task_ids: BTreeSet<&str> = inp.tasks.iter().map(|n| n.id.as_str()).collect();
    let mut extra_needs_decision = 0usize;
    let mut extra_attention = 0usize;
    for node in inp.tasks {
        if node.deleted || !has_tag(&node.tags, TAG_TASK) || !badge_cfg.tags.matches(&node.tags) {
            continue;
        }
        let st = status_of_node(node);
        if st.is_terminal() {
            continue;
        }
        let Some(att) = inp.attentions.get(&node.id) else {
            continue;
        };
        if !matches!(att.reason, AttentionReason::Decision | AttentionReason::Review) {
            continue;
        }
        let has_live_children = children_by_parent
            .get(&node.id)
            .is_some_and(|cs| cs.iter().any(|c| live_task_ids.contains(c.as_str())));
        let is_leaf = !(has_live_children || is_container_node(node));
        let own_decision =
            has_open_decision(&node.body) || (is_leaf && st == TaskStatus::NeedsDecision);
        let is_owner_blocked =
            is_leaf && st == TaskStatus::Blocked && blocked_kind_of(node) == Some(BlockedKind::Owner);
        if is_owner_blocked && !badge_cfg.include_owner_blocked {
            continue;
        }
        let needs_decision_hit = own_decision || is_owner_blocked;
        let attention_extra = is_leaf
            && st == TaskStatus::Blocked
            && (has_tag(&node.tags, TAG_CIRCUIT_OPEN)
                || blocked_kind_of(node) == Some(BlockedKind::External));
        if !needs_decision_hit {
            if att.reason == AttentionReason::Decision {
                extra_needs_decision += 1;
            }
            if !attention_extra {
                extra_attention += 1;
            }
        }
    }

    let needs_decision_count = count_for(BadgePreset::NeedsDecision) + extra_needs_decision;
    let active_count = count_for(BadgePreset::Active);
    let open_count = count_for(BadgePreset::Open);
    let custom_count = (badge_cfg.preset == BadgePreset::Custom).then_some(badge.count);
    badge.attention_count += extra_attention;
    let badge_extra = match badge_cfg.preset {
        BadgePreset::NeedsDecision => extra_needs_decision,
        BadgePreset::Attention => extra_attention,
        _ => 0,
    };
    if badge_extra > 0 {
        badge.count += badge_extra;
        badge.hidden = false;
        badge.display = format_nav_badge_count(badge.count, badge_cfg.cap);
        badge.aria_label = badge_aria_label(badge_cfg.preset, badge.count);
    }

    TasksSummaryResponse {
        ok: true,
        store_id: inp.store_id,
        needs_decision_count,
        active_count,
        open_count,
        custom_count,
        badge,
        scope: badge_cfg.scope,
        default_tab: inp.tasks_cfg.default_tab.normalized(),
        total: inp.tasks.len(),
        needs_you_counts,
        stage_counts,
        todo_ready_count,
        running_count,
        done_30m_count,
        done_24h_count,
        default_defer_ms: inp.tasks_cfg.sla.default_defer_ms,
        merge_train: inp.merge_train,
    }
}

/// Splits raw query pairs into a flat map plus repeatable/CSV `attention_reason` filters.
pub fn split_task_query_pairs(
    pairs: Vec<(String, String)>,
) -> Result<(HashMap<String, String>, BTreeSet<AttentionReason>), String> {
    let mut q = HashMap::new();
    let mut reasons = BTreeSet::new();
    for (k, v) in pairs {
        if k == "attention_reason" {
            for part in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let r = AttentionReason::parse(part)
                    .ok_or_else(|| format!("invalid attention_reason '{part}'"))?;
                reasons.insert(r);
            }
        }
        q.insert(k, v);
    }
    Ok((q, reasons))
}

/// Parsed `GET /api/tasks` query parameters.
#[derive(Debug, Clone)]
pub struct TaskListQuery {
    pub view: TaskListView,
    pub reason_filters: BTreeSet<AttentionReason>,
    pub batch_filter: Option<String>,
    pub focus: Option<String>,
    pub area_filter: Option<String>,
    pub tag_filter: Option<String>,
    pub channel_filter: Option<String>,
    pub scope: Option<String>,
    pub effective_status: Option<TaskStatus>,
    pub include_archived: bool,
    pub include_completed: bool,
    pub search_q: Option<String>,
    pub owner_filter: Option<String>,
    pub role_filter: Option<String>,
    pub wait_filter: Option<String>,
    pub parent_filter: Option<String>,
    pub cursor_ts: Option<i64>,
    pub cursor_id: Option<String>,
    pub limit: usize,
    pub include_proposals: bool,
}

impl TaskListQuery {
    pub fn parse(
        q: &HashMap<String, String>,
        reason_filters: BTreeSet<AttentionReason>,
    ) -> Result<Self, String> {
        let q_str = |k: &str| query_str(q, k);
        let (view, view_archive) = match q_str("view") {
            None => (TaskListView::Global, false),
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                "global" | "active" => (TaskListView::Global, false),
                "explore" => (TaskListView::Explore, false),
                "needs_you" | "attention" => (TaskListView::NeedsYou, false),
                "all" => (TaskListView::All, false),
                "archive" | "archived" => (TaskListView::All, true),
                _ => return Err(format!("invalid tasks view '{raw}'")),
            },
        };
        let mut batch_filter = q_str("batch_id")
            .map(|s| s.strip_prefix("batch:").unwrap_or(s).trim().to_string())
            .filter(|s| !s.is_empty());
        let focus = match q_str("focus") {
            None => None,
            Some(raw) => {
                if let Some(bid) = raw.strip_prefix("batch:") {
                    let clean = bid.trim();
                    if !clean.is_empty() && batch_filter.is_none() {
                        batch_filter = Some(clean.to_string());
                    }
                    None
                } else if view == TaskListView::Explore
                    && (raw.starts_with("thread:")
                        || raw.starts_with("chain:")
                        || raw.starts_with("standalone"))
                {
                    Some(raw.to_string())
                } else {
                    Some(validate_task_id(raw)?)
                }
            }
        };
        let mut area_filter = q_str("area")
            .map(|s| s.strip_prefix("area:").unwrap_or(s).trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let mut tag_filter = q_str("tag").map(str::to_string);
        let mut channel_filter = q_str("channel").map(str::to_string);
        let mut scope = None;
        if let Some(raw) = q_str("scope") {
            let lc = raw.to_ascii_lowercase();
            match lc.as_str() {
                "leaves" | "roots" | "all" => scope = Some(lc),
                _ => {
                    if let Some(a) = lc.strip_prefix("area:").filter(|s| is_valid_facet_slug(s)) {
                        area_filter.get_or_insert_with(|| a.to_string());
                    } else if let Some(c) =
                        lc.strip_prefix("channel:").filter(|s| is_valid_facet_slug(s))
                    {
                        channel_filter.get_or_insert_with(|| c.to_string());
                    } else if let Some(t) =
                        lc.strip_prefix("tag:").filter(|s| is_valid_facet_slug(s))
                    {
                        tag_filter.get_or_insert_with(|| t.to_string());
                    } else if is_valid_facet_slug(&lc) && !lc.contains(':') {
                        area_filter.get_or_insert(lc);
                    } else {
                        return Err(format!("invalid scope '{raw}'"));
                    }
                }
            }
        }
        let status_filter: Option<TaskStatus> = match q_str("status") {
            None => None,
            Some(raw) if raw.eq_ignore_ascii_case("all") => None,
            Some(raw) => Some(
                serde_json::from_value(Value::String(raw.to_ascii_lowercase()))
                    .map_err(|_| format!("invalid task status '{raw}'"))?,
            ),
        };
        let include_archived = match q_str("include_archived") {
            Some(raw) => parse_bool_param("include_archived", raw)?,
            None => view_archive,
        } || status_filter == Some(TaskStatus::Archived);
        let include_completed = match q_str("include_completed") {
            Some(raw) => parse_bool_param("include_completed", raw)?,
            None => false,
        };
        let effective_status = if view_archive && status_filter.is_none() {
            Some(TaskStatus::Archived)
        } else {
            status_filter
        };
        let cursor_ts = q_str("cursor_ts")
            .map(|raw| raw.parse::<i64>().map_err(|_| format!("invalid cursor_ts '{raw}'")))
            .transpose()?;
        let limit = match q_str("limit") {
            None => DEFAULT_TASK_LIST_LIMIT,
            Some(raw) => {
                let n: usize = raw.parse().map_err(|_| format!("invalid limit '{raw}'"))?;
                if n == 0 || n > MAX_TASK_LIST_LIMIT {
                    return Err(format!("limit must be in 1..={MAX_TASK_LIST_LIMIT}, got {n}"));
                }
                n
            }
        };
        let include_proposals = match q_str("include_proposals") {
            Some(raw) => parse_bool_param("include_proposals", raw)?,
            None => matches!(view, TaskListView::NeedsYou | TaskListView::All) && !view_archive,
        };
        Ok(Self {
            view,
            reason_filters,
            batch_filter,
            focus,
            area_filter,
            tag_filter,
            channel_filter,
            scope,
            effective_status,
            include_archived,
            include_completed,
            search_q: q_str("q").map(str::to_string),
            owner_filter: q_str("owner").map(str::to_string),
            role_filter: q_str("role").map(str::to_string),
            wait_filter: q_str("waiting").map(str::to_string),
            parent_filter: q_str("parent_id").map(str::to_string),
            cursor_ts,
            cursor_id: q_str("cursor_id").map(str::to_string),
            limit,
            include_proposals,
        })
    }

    pub fn needs_all_tasks(&self) -> bool {
        self.include_archived
            || self.effective_status == Some(TaskStatus::Done)
            || self.view == TaskListView::Explore
    }

    pub fn focus_subtree(&self, graph: &TaskEdgeGraph) -> Option<BTreeSet<String>> {
        if self.view == TaskListView::Explore {
            return None;
        }
        self.focus.as_deref().map(|fid| {
            let mut set = BTreeSet::from([fid.to_string()]);
            set.extend(graph.descendant_ids(fid));
            set
        })
    }

    /// Evaluates all non-wait filters plus optional `q` (delegating `wait_prefix` tokens).
    pub fn matches_node<E>(
        &self,
        node: &Node,
        ctx: &TaskMatchCtx<'_>,
        mut match_wait: impl FnMut(&str) -> Result<bool, E>,
    ) -> Result<bool, E> {
        if !ctx.live_ids.contains(&node.id) {
            return Ok(false);
        }
        if ctx.focus_subtree.is_some_and(|sub| !sub.contains(&node.id)) {
            return Ok(false);
        }
        let st = status_of_node(node);
        if !self.include_archived && st == TaskStatus::Archived {
            return Ok(false);
        }
        if self.effective_status.is_some_and(|want| st != want) {
            return Ok(false);
        }
        if self.tag_filter.as_deref().is_some_and(|tf| !has_tag(&node.tags, tf)) {
            return Ok(false);
        }
        if let Some(ref cf) = self.channel_filter {
            let ch_tag = format!("{TAG_PREFIX_CHANNEL}{cf}");
            let ok = non_empty_str(&node.body, "channel").is_some_and(|c| c.eq_ignore_ascii_case(cf))
                || has_tag(&node.tags, &ch_tag);
            if !ok {
                return Ok(false);
            }
        }
        if let Some(ref pf) = self.parent_filter {
            if ctx.graph.parent_by_child.get(&node.id).map(String::as_str) != Some(pf.as_str()) {
                return Ok(false);
            }
        }
        let is_cont = ctx.graph.is_container(node, ctx.live_ids);
        match self.scope.as_deref() {
            Some("leaves") if is_cont => return Ok(false),
            Some("roots") if ctx.graph.parent_by_child.contains_key(&node.id) => return Ok(false),
            _ => {}
        }
        if self.view == TaskListView::NeedsYou && ctx.attention_reason.is_none() {
            return Ok(false);
        }
        if !self.reason_filters.is_empty()
            && !ctx.attention_reason.is_some_and(|r| self.reason_filters.contains(&r))
        {
            return Ok(false);
        }
        if let Some(ref bid) = self.batch_filter {
            if !ctx.batch_id.is_some_and(|id| id.eq_ignore_ascii_case(bid)) {
                return Ok(false);
            }
        }
        if let Some(ref of) = self.owner_filter {
            if !matches_owner_filter(of, node, ctx.graph, ctx.viewer) {
                return Ok(false);
            }
        }
        let areas = if self.area_filter.is_some() || self.search_q.is_some() {
            extract_task_areas(&node.tags, &file_scopes_of(node))
        } else {
            Vec::new()
        };
        if let Some(ref af) = self.area_filter {
            if !areas.iter().any(|a| a == af) {
                return Ok(false);
            }
        }
        if let Some(ref rf) = self.role_filter {
            if !matches_role_filter(rf, node, ctx.graph, ctx.wait_roles) {
                return Ok(false);
            }
        }
        if let Some(ref wf) = self.wait_filter {
            if !match_wait(wf)? {
                return Ok(false);
            }
        }
        if let Some(ref sq) = self.search_q {
            if !matches_task_query(sq, node, ctx, &areas, match_wait)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Per-node matching context for [`TaskListQuery::matches_node`].
pub struct TaskMatchCtx<'a> {
    pub graph: &'a TaskEdgeGraph,
    pub live_ids: &'a BTreeSet<String>,
    pub focus_subtree: Option<&'a BTreeSet<String>>,
    pub viewer: &'a ViewerHandles,
    pub attention_reason: Option<AttentionReason>,
    pub batch_id: Option<&'a str>,
    pub wait_roles: &'a [&'a str],
    pub wait_token_prefix: &'a str,
}

/// Matches `owner:<principal|me|unassigned>` against typed actor edges and task body fields.
pub fn matches_owner_filter(
    want: &str,
    node: &Node,
    graph: &TaskEdgeGraph,
    viewer: &ViewerHandles,
) -> bool {
    let mut actors: Vec<&str> = Vec::new();
    for map in [&graph.assigned_to, &graph.working_on, &graph.review_by] {
        if let Some(set) = map.get(&node.id) {
            actors.extend(set.iter().map(String::as_str));
        }
    }
    for k in ["owner", "dispatched_worker", "dispatched_reviewer"] {
        if let Some(v) = non_empty_str(&node.body, k) {
            actors.push(v);
        }
    }
    let w = want.trim().to_ascii_lowercase();
    if w == "unassigned" {
        return actors.iter().all(|a| a.starts_with("role:"));
    }
    if w == "me" {
        return actors.iter().any(|a| viewer.matches_principal(a));
    }
    let w_bare = w.trim_start_matches('@');
    actors.iter().any(|a| {
        let al = a.to_ascii_lowercase();
        al == w_bare
            || al.strip_prefix("agent:") == Some(w_bare)
            || al.strip_prefix("human:") == Some(w_bare)
    })
}

/// Matches `role:<name>` against `assigned_to`/`review_by` edges and projected role waits.
pub fn matches_role_filter(
    want: &str,
    node: &Node,
    graph: &TaskEdgeGraph,
    wait_roles: &[&str],
) -> bool {
    let w = want.trim().to_ascii_lowercase();
    let bare = w.strip_prefix("role:").unwrap_or(&w);
    if bare.is_empty() {
        return true;
    }
    let full = format!("role:{bare}");
    let in_edges = [&graph.assigned_to, &graph.review_by]
        .into_iter()
        .any(|m| m.get(&node.id).is_some_and(|s| s.iter().any(|a| a.eq_ignore_ascii_case(&full))));
    in_edges || wait_roles.iter().any(|r| r.eq_ignore_ascii_case(bare))
}

fn matches_task_query<E>(
    raw_q: &str,
    node: &Node,
    ctx: &TaskMatchCtx<'_>,
    areas: &[String],
    mut match_wait: impl FnMut(&str) -> Result<bool, E>,
) -> Result<bool, E> {
    let mut hay: Option<String> = None;
    for raw_tok in raw_q.split_whitespace() {
        let tok = raw_tok.to_ascii_lowercase();
        if !ctx.wait_token_prefix.is_empty() {
            if let Some(rest) = tok.strip_prefix(ctx.wait_token_prefix) {
                if !match_wait(rest)? {
                    return Ok(false);
                }
                continue;
            }
        }
        if let Some(r) = tok.strip_prefix("reason:") {
            if ctx.attention_reason.map(AttentionReason::as_str) != Some(r) {
                return Ok(false);
            }
        } else if let Some(a) = tok.strip_prefix("area:") {
            if !areas.iter().any(|x| x == a) {
                return Ok(false);
            }
        } else if let Some(o) = tok.strip_prefix("owner:") {
            if !matches_owner_filter(o, node, ctx.graph, ctx.viewer) {
                return Ok(false);
            }
        } else if let Some(r) = tok.strip_prefix("role:") {
            if !matches_role_filter(r, node, ctx.graph, ctx.wait_roles) {
                return Ok(false);
            }
        } else if let Some(b) = tok.strip_prefix("batch:") {
            if !ctx.batch_id.is_some_and(|id| id.eq_ignore_ascii_case(b)) {
                return Ok(false);
            }
        } else {
            let h = hay.get_or_insert_with(|| {
                let tags = node
                    .tags
                    .iter()
                    .filter(|t| {
                        ctx.wait_token_prefix.is_empty() || !t.starts_with(ctx.wait_token_prefix)
                    })
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                format!(
                    "{} {} {} {} {} {} {}",
                    node.id,
                    non_empty_str(&node.body, "title").unwrap_or(""),
                    non_empty_str(&node.body, "summary").unwrap_or(""),
                    non_empty_str(&node.body, "description").unwrap_or(""),
                    non_empty_str(&node.body, "owner").unwrap_or(""),
                    non_empty_str(&node.body, "active_form").unwrap_or(""),
                    tags,
                )
                .to_ascii_lowercase()
            });
            if !h.contains(&tok) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Inputs for selecting visible `Explore` workstreams and their member task IDs.
pub struct ExploreSelectInput<'a> {
    pub store: &'a Store,
    pub raw_nodes: &'a [Node],
    pub live_ids: &'a BTreeSet<String>,
    pub graph: &'a TaskEdgeGraph,
    pub attentions: &'a BTreeMap<String, TaskAttention>,
    pub unblocks_map: &'a BTreeMap<String, usize>,
    pub matched_ids: &'a BTreeSet<&'a str>,
    pub include_archived: bool,
    pub include_completed: bool,
    pub focus: Option<&'a str>,
}

/// Projects and filters `Explore` workstreams, returning `(visible, completed_count, keep_ids)`.
pub fn select_explore_workstreams(
    inp: ExploreSelectInput<'_>,
) -> Result<(Vec<WorkstreamView>, usize, BTreeSet<String>), String> {
    let explore_nodes: Vec<Node> = inp
        .raw_nodes
        .iter()
        .filter(|n| {
            inp.live_ids.contains(&n.id)
                && (inp.include_archived || status_of_node(n) != TaskStatus::Archived)
        })
        .cloned()
        .collect();
    let mut ws_extra_ids = Vec::new();
    for n in &explore_nodes {
        if let Some(pid) = inp.graph.parent_by_child.get(&n.id) {
            if !inp.live_ids.contains(pid) {
                ws_extra_ids.push(pid.clone());
            }
        }
        if let Some(ot) = n.body.get("origin_thread_id").and_then(Value::as_str) {
            ws_extra_ids.push(ot.to_string());
        }
        if let Some(origs) = inp.graph.derived_from.get(&n.id) {
            for h in origs {
                ws_extra_ids.push(parse_node_handle(h).unwrap_or(h.trim()).to_string());
            }
        }
    }
    let ws_extra = snapshot_nodes_map(inp.store, &ws_extra_ids)?;
    let (all_ws, completed_count) = project_workstreams(
        &explore_nodes,
        &ws_extra,
        inp.graph,
        inp.attentions,
        inp.unblocks_map,
    );
    let visible_ws: Vec<WorkstreamView> = all_ws
        .into_iter()
        .filter(|w| {
            let is_focused =
                inp.focus.is_some_and(|f| w.id == f || w.task_ids.iter().any(|t| t == f));
            (inp.include_completed || !w.completed || is_focused)
                && w.task_ids.iter().any(|t| inp.matched_ids.contains(t.as_str()))
        })
        .collect();
    let keep_ids = visible_ws.iter().flat_map(|w| w.task_ids.iter().cloned()).collect();
    Ok((visible_ws, completed_count, keep_ids))
}

/// Sorts `matched` by `(updated_at desc, id desc)` and applies keyset cursor pagination.
pub fn paginate_task_nodes(
    matched: &mut Vec<&Node>,
    cursor_ts: Option<i64>,
    cursor_id: Option<&str>,
    limit: usize,
) -> (usize, Option<i64>, Option<String>) {
    matched.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));
    let total = matched.len();
    if let Some(cts) = cursor_ts {
        matched.retain(|n| {
            n.updated_at < cts || (n.updated_at == cts && cursor_id.is_some_and(|c| n.id.as_str() < c))
        });
    }
    let has_more = matched.len() > limit;
    matched.truncate(limit);
    let (next_ts, next_id) = if has_more {
        matched.last().map(|n| (Some(n.updated_at), Some(n.id.clone()))).unwrap_or((None, None))
    } else {
        (None, None)
    };
    (total, next_ts, next_id)
}

/// Collects referenced parent, prerequisite, origin, and proposal-member node IDs for a list page.
pub fn collect_list_node_ids(
    tasks: &[&Node],
    proposals: &[Node],
    graph: &TaskEdgeGraph,
) -> Vec<String> {
    let mut ids = Vec::new();
    for t in tasks {
        if let Some(pid) = graph.parent_by_child.get(&t.id) {
            ids.push(pid.clone());
        }
        if let Some(deps) = graph.depends_on.get(&t.id) {
            ids.extend(deps.iter().cloned());
        }
        if let Some(origs) = graph.derived_from.get(&t.id) {
            for h in origs {
                ids.push(parse_node_handle(h).unwrap_or(h.trim()).to_string());
            }
        }
    }
    for p in proposals {
        if let Some(arr) = p.body.get("member_ids").and_then(Value::as_array) {
            ids.extend(arr.iter().filter_map(Value::as_str).map(str::to_string));
        }
    }
    ids
}

/// Collects referenced neighbor node IDs for a single task detail payload.
pub fn collect_detail_node_ids(edges: &TaskEdgesView, blocking_ids: &[&str]) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(ref pid) = edges.parent_id {
        ids.push(pid.clone());
    }
    ids.extend(edges.child_ids.iter().cloned());
    ids.extend(edges.depends_on.iter().cloned());
    ids.extend(edges.unblocks.iter().cloned());
    ids.extend(edges.relates_to.iter().cloned());
    for h in &edges.derived_from {
        ids.push(parse_node_handle(h).unwrap_or(h.trim()).to_string());
    }
    ids.extend(blocking_ids.iter().map(|s| (*s).to_string()));
    ids
}

/// Inputs for building an enriched `TaskView` JSON object.
pub struct TaskEnrichInput<'a> {
    pub node: &'a Node,
    pub graph: &'a TaskEdgeGraph,
    pub nodes_map: &'a BTreeMap<String, Node>,
    pub attention: Option<&'a TaskAttention>,
    pub review: Option<TaskReviewView>,
    pub change: Option<TaskChangeView>,
    pub unblocks_count: usize,
    pub waiting_on: Value,
    pub wait_refs: &'a [BlockerWaitRef<'a>],
    pub extra_blocking_ids: &'a [&'a str],
    pub include_blocker_detail: bool,
    pub descendant_waiting: Value,
}

/// Serializes `node` into an enriched `TaskView` JSON object with typed edges, origins, and prereqs.
pub fn build_enriched_task_json(inp: TaskEnrichInput<'_>) -> Result<Value, String> {
    let node = inp.node;
    let tv = node_to_task(node)?;
    let mut v = serde_json::to_value(&tv).map_err(|e| e.to_string())?;
    if let Some(obj) = v.as_object_mut() {
        let edges = inp.graph.edges_for(&node.id);
        let mut blocking_dep_ids = edges.depends_on.clone();
        for bid in inp.extra_blocking_ids {
            if !blocking_dep_ids.iter().any(|d| d == bid) {
                blocking_dep_ids.push((*bid).to_string());
            }
        }
        let dep_refs = collect_unresolved_dep_refs(&blocking_dep_ids, inp.nodes_map);
        let blocker =
            resolve_blocker_for_view(&tv, inp.wait_refs, &dep_refs, inp.include_blocker_detail);
        let areas = extract_task_areas(&node.tags, &file_scopes_of(node));
        let parent_title = edges
            .parent_id
            .as_deref()
            .and_then(|pid| inp.nodes_map.get(pid))
            .filter(|n| !n.deleted)
            .and_then(|n| non_empty_str(&n.body, "title"))
            .map(str::to_string);
        let origins: Vec<Value> = edges
            .derived_from
            .iter()
            .map(|h| build_origin_entry(h, inp.nodes_map, MAX_TASK_SNIPPET_CHARS))
            .collect();
        let prerequisites: Vec<Value> =
            edges.depends_on.iter().map(|d| build_prereq_entry(d, inp.nodes_map)).collect();

        obj.insert("parent_id".into(), json!(edges.parent_id));
        if let Some(pt) = parent_title {
            obj.insert("parent_title".into(), json!(pt));
        }
        obj.insert("children_ids".into(), json!(edges.child_ids));
        obj.insert("depends_on".into(), json!(edges.depends_on));
        obj.insert("derived_from".into(), json!(edges.derived_from));
        obj.insert("waiting_on".into(), inp.waiting_on);
        obj.insert("descendant_waiting".into(), inp.descendant_waiting);
        obj.insert("attention_reason".into(), json!(inp.attention.map(|a| a.reason)));
        obj.insert("attention".into(), json!(inp.attention));
        obj.insert("stage_entered_ms".into(), json!(stage_entered_ms_of(node)));
        obj.insert("completed_at_ms".into(), json!(completed_at_ms_of(node)));
        obj.insert("deferred_until_ms".into(), json!(deferred_until_ms_of(node)));
        obj.insert("areas".into(), json!(areas));
        obj.insert("review".into(), json!(inp.review));
        obj.insert("change".into(), json!(inp.change));
        obj.insert("edges".into(), json!(edges));
        obj.insert("unblocks_count".into(), json!(inp.unblocks_count));
        obj.insert("origins".into(), json!(origins));
        obj.insert("prerequisites".into(), json!(prerequisites));
        for key in PASSTHROUGH_BODY_KEYS {
            if let Some(val) = node.body.get(*key).filter(|val| !val.is_null()) {
                obj.entry((*key).to_string()).or_insert_with(|| val.clone());
            }
        }
        if !inp.include_blocker_detail {
            strip_raw_blocker_errors(obj, &tv);
        }
        if let Some(b) = blocker {
            obj.insert("blocker".into(), json!(b));
        }
    }
    inp.graph.hydrate_superseded_by_json(&mut v);
    Ok(v)
}

/// CAS-defers a pending `task_proposal` node until `deferred_until_ms` (or `now + default_defer_ms`).
pub fn defer_proposal_in_store(
    store: &Store,
    caller: &Caller,
    node: &Node,
    expected_version: Option<u64>,
    deferred_until_ms: Option<i64>,
    default_defer_ms: i64,
) -> Result<i64, String> {
    if let Some(exp) = expected_version {
        if node.version != exp {
            return Err(format!(
                "CAS version conflict on proposal '{}': expected {exp}, got {}",
                node.id, node.version
            ));
        }
    }
    if !has_tag(&node.tags, "status:pending") {
        return Err(format!("proposal '{}' is not pending", node.id));
    }
    let now_ms = now_unix_ms();
    let until = deferred_until_ms.unwrap_or_else(|| now_ms.saturating_add(default_defer_ms));
    let mut body = node.body.clone();
    if let Some(bo) = body.as_object_mut() {
        bo.insert("deferred_until_ms".into(), json!(until));
        bo.insert("deferred_at_ms".into(), json!(now_ms));
    }
    store
        .commit_as(
            caller,
            &[Precondition::NodeVersion { id: node.id.clone(), expected: node.version }],
            &[CommitOp::PutNode {
                id: Some(node.id.clone()),
                tags: node.tags.clone(),
                owner: node.owner.clone(),
                body,
            }],
        )
        .map_err(|e| e.to_string())?;
    Ok(until)
}

/// Strips host policy and plugin envelope keys (preserving `enabled`) so `TasksConfig`'s
/// `deny_unknown_fields` accepts merged `[plugins.tasks]` config sections.
pub fn strip_tasks_policy_and_envelope_keys(raw: &Value) -> Value {
    let mut obj = raw.as_object().cloned().unwrap_or_default();
    for key in impromptu_core::plugin::PLUGIN_POLICY_KEYS {
        if *key != "enabled" {
            obj.remove(*key);
        }
    }
    for host_key in [
        "args",
        "groups",
        "max_restarts",
        "path",
        "restart_policy",
        "rpc_version",
        "version",
    ] {
        obj.remove(host_key);
    }
    Value::Object(obj)
}

/// Bounded recent-event hints consumed when projecting task wait reasons, escalations, and peels.
#[derive(Debug, Default)]
pub struct RecentTaskEventHints {
    pub wait_reason: HashMap<(String, String), (i64, String)>,
    pub escalation_ms: HashMap<String, i64>,
    pub peel_counts: HashMap<String, u32>,
}

/// Scans the trailing `tail` Store events for caller-supplied wait-opened, review-requested, and
/// batch-peeled event kinds (keeping `plugins/tasks` decoupled from sibling event owners).
pub fn scan_recent_task_event_hints(
    store: &Store,
    tail: u64,
    wait_opened_kind: &str,
    review_requested_kind: &str,
    batch_peeled_kind: &str,
) -> RecentTaskEventHints {
    let mut hints = RecentTaskEventHints::default();
    let Ok(head) = store.head_seq() else { return hints };
    let since = head.saturating_sub(tail);
    let Ok(events) = store.events_since(since, Some(tail as usize)) else {
        return hints;
    };
    let bump = |m: &mut HashMap<String, i64>, id: &str, ts: i64| {
        if !id.is_empty() && ts > 0 {
            let e = m.entry(id.to_string()).or_insert(0);
            *e = (*e).max(ts);
        }
    };
    for ev in events {
        if ev.kind == wait_opened_kind {
            bump(&mut hints.escalation_ms, &ev.target, ev.created_at);
            if let (Some(wt), Some(reason)) = (
                ev.payload.get("wait_target").and_then(Value::as_str),
                ev.payload
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                hints.wait_reason.insert(
                    (ev.target.clone(), wt.to_string()),
                    (ev.created_at, reason.to_string()),
                );
            }
        } else if ev.kind == review_requested_kind {
            bump(&mut hints.escalation_ms, &ev.target, ev.created_at);
        } else if ev.kind == batch_peeled_kind {
            if let Some(tid) = ev.payload.get("task_id").and_then(Value::as_str) {
                *hints.peel_counts.entry(tid.to_string()).or_insert(0) += 1;
                bump(&mut hints.escalation_ms, tid, ev.created_at);
            }
        }
    }
    hints
}

/// Builds a minimal [`TaskGetResp`] (with bounded recent timeline) for an in-memory projected
/// task node (such as a read-compatible legacy goal node awaiting `task_migrate`).
pub fn build_projected_task_get_resp(
    store: &Store,
    node: &Node,
    timeline_limit: usize,
) -> Result<TaskGetResp, String> {
    let task = node_to_task(node)?;
    let since_seq = store.head_seq()?.saturating_sub(2_000);
    let mut timeline: Vec<_> = store
        .events_since(since_seq, None)?
        .into_iter()
        .filter(|ev| ev.target == node.id)
        .collect();
    if timeline.len() > timeline_limit {
        timeline.drain(..timeline.len() - timeline_limit);
    }
    Ok(TaskGetResp {
        task,
        children: Vec::new(),
        ancestors: Vec::new(),
        depends_on: Vec::new(),
        relates_to: Vec::new(),
        derived_from: Vec::new(),
        readiness: TaskReadiness {
            task_id: node.id.clone(),
            ready: true,
            blocking: Vec::new(),
            unblocks_count: 0,
        },
        timeline,
    })
}

const MAX_TRIAGE_RELATED_TASKS: usize = 16;
const MAX_TRIAGE_TASK_LOOKUPS: usize = 64;

fn is_task_ref_id(tok: &str) -> bool {
    tok.strip_prefix("task-").is_some_and(|r| {
        !r.is_empty()
            && r.len() <= 48
            && !r.ends_with('-')
            && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && r.bytes().any(|b| b.is_ascii_digit())
    })
}

/// Appends bounded, deduplicated `task-<id>` references found in `text` into `out`.
pub fn collect_task_refs(text: &str, out: &mut Vec<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 5 <= bytes.len() && out.len() < MAX_TRIAGE_RELATED_TASKS {
        if &bytes[i..i + 5] == b"task-"
            && (i == 0
                || !matches!(
                    bytes[i - 1],
                    b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'/'
                ))
        {
            let mut end = i + 5;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'-') {
                end += 1;
            }
            while end > i + 5 && bytes[end - 1] == b'-' {
                end -= 1;
            }
            let cand = &text[i..end];
            if is_task_ref_id(cand) && !out.iter().any(|x| x == cand) {
                out.push(cand.to_string());
            }
            i = end;
            continue;
        }
        i += 1;
    }
}

/// Merges revision-matched external triage RPC contexts, filters `related_links` against a
/// caller-supplied page-ID predicate and disabled plugins, and resolves trusted
/// `related_task_ids` in one bounded Store snapshot.
pub fn finalize_triage_items(
    store: &Store,
    items: &mut [TaskTriageItem],
    rpc_contexts: &HashMap<String, (String, Value)>,
    disabled: &BTreeSet<String>,
    is_valid_page_id: impl Fn(&str) -> bool,
) -> Result<(), String> {
    let mut lookup_ids = BTreeSet::new();
    for item in items.iter_mut() {
        let prev_reason = item.context.as_ref().and_then(|c| c.re_triage_reason.clone());
        if let (Some(want_rev), Some((got_rev, raw_ctx))) =
            (item.expected_revision.as_deref(), rpc_contexts.get(&item.id))
        {
            if want_rev == got_rev {
                if let Ok(mut parsed) = serde_json::from_value::<TaskTriageContext>(raw_ctx.clone())
                {
                    if parsed.re_triage_reason.is_none() {
                        parsed.re_triage_reason = prev_reason;
                    }
                    item.context = Some(parsed);
                }
            }
        }
        let Some(ctx) = item.context.as_mut() else { continue };
        if !item.trusted {
            ctx.automated = false;
            ctx.related_task_ids.clear();
            ctx.related_tasks.clear();
        } else {
            ctx.related_task_ids.retain(|id| is_task_ref_id(id));
            ctx.related_task_ids.truncate(MAX_TRIAGE_RELATED_TASKS);
            for tid in &ctx.related_task_ids {
                if lookup_ids.len() < MAX_TRIAGE_TASK_LOOKUPS {
                    lookup_ids.insert(tid.clone());
                }
            }
        }
        ctx.related_links.retain_mut(|lk| {
            if lk.label.trim().is_empty()
                || !is_valid_page_id(&lk.view)
                || lk.plugin.as_deref().is_some_and(|p| disabled.contains(p))
            {
                return false;
            }
            lk.params.retain(|k, v| {
                is_valid_page_id(k)
                    && k != "view"
                    && k != "replace"
                    && v.len() <= 256
                    && !v.chars().any(char::is_control)
            });
            true
        });
        ctx.related_links.truncate(4);
        if let Some(clean_ask) = ctx.summary.as_deref().or(ctx.headline.as_deref()) {
            if !clean_ask.trim().is_empty() {
                item.ask = clean_ask.to_string();
            }
        }
    }
    if lookup_ids.is_empty() {
        return Ok(());
    }
    let lookup_vec: Vec<String> = lookup_ids.iter().cloned().collect();
    let resolved = snapshot_nodes_map(store, &lookup_vec)?;
    for item in items.iter_mut() {
        if !item.trusted {
            continue;
        }
        let Some(ctx) = item.context.as_mut() else { continue };
        if ctx.related_task_ids.is_empty() {
            continue;
        }
        let mut seen = BTreeSet::new();
        let mut tasks_out = Vec::new();
        for tid in std::mem::take(&mut ctx.related_task_ids) {
            if !seen.insert(tid.clone()) || !lookup_ids.contains(&tid) {
                continue;
            }
            match resolved.get(&tid).filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)) {
                Some(n) => tasks_out.push(TaskTriageRelatedTask {
                    id: tid,
                    exists: true,
                    title: non_empty_str(&n.body, "title").map(|t| {
                        snippet_chars(&t.split_whitespace().collect::<Vec<_>>().join(" "), 120)
                    }),
                    status: Some(status_of_node(n).as_str().to_string()),
                }),
                None => tasks_out.push(TaskTriageRelatedTask {
                    id: tid,
                    exists: false,
                    title: None,
                    status: None,
                }),
            }
        }
        ctx.related_tasks = tasks_out;
    }
    Ok(())
}
