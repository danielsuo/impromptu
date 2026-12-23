//! Paginated task loading (`NodeTagEntries` >500 cursor) and configurable badge evaluator
//! (`specs/tasks.md` §5, §10.1 M1.2).

use crate::config::{BadgePreset, BadgeScope, BadgeTone, TaskBadgeConfig};
use crate::types::{
    blocked_kind_of, has_open_decision, has_tag, is_container_node, status_of_node, BlockedKind,
    TaskResolution, TaskStatus, EDGE_KIND_SUBTASK_OF, TAG_CANCELLED, TAG_CIRCUIT_OPEN, TAG_PARKED,
    TAG_SUPERSEDED, TAG_TASK, TAG_TASK_PROPOSAL,
};
use impromptu_store::backend::{StoreRead, StoreReadResult, MAX_SNAPSHOT_READS};
use impromptu_store::{Node, NodeQuery, Store};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const ACTIVE_TASK_EXCLUDE_TAGS: &[&str] = &["status:done", "status:archived", TAG_SUPERSEDED];
pub const NODE_TAG_PAGE_LIMIT: usize = 5000;
pub const DEFAULT_SUMMARY_SCAN_CAP: usize = 50_000;
const FAST_NODES_CLAMP: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskBadgeSummary {
    pub count: usize,
    pub display: String,
    pub hidden: bool,
    pub preset: BadgePreset,
    pub scope: BadgeScope,
    pub tone: BadgeTone,
    pub cap: usize,
    pub aria_label: String,
    #[serde(default)]
    pub in_progress_count: usize,
    #[serde(default)]
    pub blocked_count: usize,
    pub attention_count: usize,
    pub proposal_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskSummary {
    #[serde(flatten)]
    pub badge: TaskBadgeSummary,
    pub needs_decision_count: usize,
    pub active_count: usize,
    pub open_count: usize,
    pub custom_count: usize,
    pub total: usize,
}

pub fn format_nav_badge_count(count: usize, cap: usize) -> String {
    if count == 0 {
        String::new()
    } else if count > cap {
        format!("{cap}+")
    } else {
        count.to_string()
    }
}

pub fn badge_aria_label(preset: BadgePreset, count: usize) -> String {
    if count == 0 {
        return "Tasks".to_string();
    }
    match preset {
        BadgePreset::InProgress => format!("Tasks · {count} in progress"),
        BadgePreset::NeedsYou => format!("Tasks · {count} need you"),
        BadgePreset::WaitingOnMe => format!("Tasks · {count} waiting on you"),
        BadgePreset::NeedsDecision => format!("Tasks · {count} waiting on decision"),
        BadgePreset::Attention => format!("Tasks · {count} need attention"),
        BadgePreset::Active => format!("Tasks · {count} active"),
        BadgePreset::Open => format!("Tasks · {count} open"),
        BadgePreset::Custom => format!("Tasks · {count} matching"),
        BadgePreset::None => "Tasks".to_string(),
    }
}

/// Loads all non-deleted nodes tagged `primary_tag` that do not carry any of `exclude_tags`.
///
/// Uses `StoreRead::Nodes` (`limit: 500`) as a single-RPC fast path when fewer than 500 nodes
/// match, and transparently falls back to `StoreRead::NodeTagEntries` (`5000`/batch with
/// `(before_ts, before_id)` cursor) + batched `StoreRead::Snapshot` node fetches when `>= 500`
/// nodes match so boards with `> 500` tasks never truncate.
pub fn load_nodes_by_tag_paginated(
    store: &Store,
    primary_tag: &str,
    exclude_tags: &[&str],
) -> Result<Vec<Node>, String> {
    load_nodes_by_tag_paginated_with_limit(store, primary_tag, exclude_tags, None)
}

/// Loads non-deleted nodes tagged `primary_tag` without any of `exclude_tags`, stopping
/// early once `max_nodes` matching nodes have been collected when bounded (`P2-1`).
pub fn load_nodes_by_tag_paginated_with_limit(
    store: &Store,
    primary_tag: &str,
    exclude_tags: &[&str],
    max_nodes: Option<usize>,
) -> Result<Vec<Node>, String> {
    let excl: Vec<String> = exclude_tags.iter().map(|s| (*s).to_string()).collect();
    if let Some(cap) = max_nodes {
        if cap == 0 {
            return Ok(Vec::new());
        }
        if cap < FAST_NODES_CLAMP {
            let fast = store.node_query(NodeQuery {
                tags: vec![primary_tag.to_string()],
                exclude_tags: excl,
                limit: Some(cap),
                ..Default::default()
            })?;
            return Ok(fast);
        }
    } else {
        let fast = store.node_query(NodeQuery {
            tags: vec![primary_tag.to_string()],
            exclude_tags: excl.clone(),
            limit: Some(FAST_NODES_CLAMP),
            ..Default::default()
        })?;
        if fast.len() < FAST_NODES_CLAMP {
            return Ok(fast);
        }
    }

    let mut ids: Vec<String> = Vec::new();
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;

    // When `exclude_tags` is empty every tag-entry id corresponds 1:1 (minus soft-deletes),
    // so we can still page tag entries cleanly and stop snapshot reads once `max_nodes` live
    // matching nodes are accumulated.
    loop {
        let entries = match store.read(StoreRead::NodeTagEntries {
            id: None,
            tag: Some(primary_tag.to_string()),
            before_ts,
            before_id: before_id.clone(),
            limit: Some(NODE_TAG_PAGE_LIMIT),
        })? {
            StoreReadResult::NodeTagEntries(rows) => rows,
            other => return Err(format!("unexpected NodeTagEntries result: {other:?}")),
        };
        if entries.is_empty() {
            break;
        }
        let last = entries.last().expect("non-empty entries");
        let next_ts = last.created_at;
        let next_id = last.node_id.clone();
        let batch_len = entries.len();
        for ent in entries {
            if seen_ids.insert(ent.node_id.clone()) {
                ids.push(ent.node_id);
            }
        }
        if batch_len < NODE_TAG_PAGE_LIMIT {
            break;
        }
        if let Some(cap) = max_nodes {
            if excl.is_empty() && ids.len() >= cap.saturating_add(64) {
                break;
            }
        }
        if before_ts == Some(next_ts) && before_id.as_deref() == Some(next_id.as_str()) {
            break;
        }
        before_ts = Some(next_ts);
        before_id = Some(next_id);
    }

    let mut nodes = Vec::new();
    for chunk in ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|id| StoreRead::Node { id: id.clone() })
            .collect();
        let results = match store.read(StoreRead::Snapshot { reads })? {
            StoreReadResult::Snapshot(snap) => snap.results,
            other => return Err(format!("unexpected Snapshot result: {other:?}")),
        };
        for res in results {
            if let StoreReadResult::Node(Some(node)) = res {
                if node.deleted {
                    continue;
                }
                if excl.iter().any(|t| has_tag(&node.tags, t)) {
                    continue;
                }
                if !has_tag(&node.tags, primary_tag) {
                    continue;
                }
                nodes.push(node);
                if let Some(cap) = max_nodes {
                    if nodes.len() >= cap {
                        return Ok(nodes);
                    }
                }
            }
        }
    }
    Ok(nodes)
}

/// Batch-reads live and soft-deleted nodes for `ids` into a `BTreeMap` via `StoreRead::Snapshot`.
pub fn snapshot_nodes_map(store: &Store, ids: &[String]) -> Result<BTreeMap<String, Node>, String> {
    let ordered: Vec<String> = ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut out = BTreeMap::new();
    for chunk in ordered.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        let StoreReadResult::Snapshot(snap) = store.read(StoreRead::Snapshot { reads })? else {
            return Err("unexpected Snapshot result".into());
        };
        for (id, res) in chunk.iter().zip(snap.results) {
            if let StoreReadResult::Node(Some(node)) = res {
                out.insert(id.clone(), node);
            }
        }
    }
    Ok(out)
}

/// Loads non-deleted nodes carrying `primary_tag` without any of `exclude_tags`, using a
/// single-RPC `NodeQuery` fast path below 500 matches and capping the `NodeTagEntries` fallback
/// at `max_entries` unique node IDs (reporting `truncated = true` when more entries exist).
pub fn load_nodes_by_tag_bounded(
    store: &Store,
    primary_tag: &str,
    exclude_tags: &[&str],
    max_entries: usize,
) -> Result<(Vec<Node>, bool), String> {
    let excl: Vec<String> = exclude_tags.iter().map(|s| (*s).to_string()).collect();
    let mut fast = store.node_query(NodeQuery {
        tags: vec![primary_tag.to_string()],
        exclude_tags: excl.clone(),
        limit: Some(FAST_NODES_CLAMP),
        ..Default::default()
    })?;
    if fast.len() < FAST_NODES_CLAMP {
        if fast.len() > max_entries {
            fast.truncate(max_entries);
            return Ok((fast, true));
        }
        return Ok((fast, false));
    }

    let mut ids = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    let mut truncated = false;
    loop {
        let remaining = max_entries.saturating_sub(ids.len());
        let probe_limit = remaining.saturating_add(1).clamp(1, NODE_TAG_PAGE_LIMIT);
        let entries = store.tag_entries_page(
            primary_tag,
            before_ts,
            before_id.as_deref(),
            Some(probe_limit),
        )?;
        let Some(last) = entries.last() else { break };
        let next_ts = last.created_at;
        let next_id = last.node_id.clone();
        let batch_len = entries.len();
        for ent in entries {
            if seen_ids.insert(ent.node_id.clone()) {
                if ids.len() >= max_entries {
                    truncated = true;
                    break;
                }
                ids.push(ent.node_id);
            }
        }
        if truncated || batch_len < probe_limit {
            break;
        }
        if before_ts == Some(next_ts) && before_id.as_deref() == Some(next_id.as_str()) {
            truncated = true;
            break;
        }
        before_ts = Some(next_ts);
        before_id = Some(next_id);
    }

    let mut map = snapshot_nodes_map(store, &ids)?;
    let nodes = ids
        .into_iter()
        .filter_map(|id| map.remove(&id))
        .filter(|node| {
            !node.deleted
                && has_tag(&node.tags, primary_tag)
                && !excl.iter().any(|t| has_tag(&node.tags, t))
        })
        .collect();
    Ok((nodes, truncated))
}

pub fn load_active_tasks(store: &Store) -> Result<Vec<Node>, String> {
    load_nodes_by_tag_paginated(store, TAG_TASK, ACTIVE_TASK_EXCLUDE_TAGS)
}

pub fn load_all_tasks(store: &Store) -> Result<Vec<Node>, String> {
    load_nodes_by_tag_paginated(store, TAG_TASK, &[])
}

pub fn load_pending_proposals(store: &Store) -> Result<Vec<Node>, String> {
    let nodes = load_nodes_by_tag_paginated(store, TAG_TASK_PROPOSAL, &[])?;
    Ok(nodes.into_iter().filter(is_pending_proposal_node).collect())
}

fn is_pending_proposal_node(node: &Node) -> bool {
    !node.deleted
        && !has_tag(&node.tags, TAG_TASK)
        && has_tag(&node.tags, TAG_TASK_PROPOSAL)
        && has_tag(&node.tags, "status:pending")
}

fn is_cancelled_str(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.eq_ignore_ascii_case(TaskResolution::Cancelled.as_str())
        || trimmed.eq_ignore_ascii_case("canceled")
}

pub(crate) fn has_terminal_done_resolution(node: &Node) -> bool {
    node.body
        .get("resolution")
        .and_then(|v| v.as_str())
        .and_then(TaskResolution::parse)
        .is_some_and(TaskResolution::is_terminal_done)
}

fn is_cancelled_or_parked_task(node: &Node) -> bool {
    has_tag(&node.tags, TAG_PARKED)
        || blocked_kind_of(node) == Some(BlockedKind::Parked)
        || has_tag(&node.tags, TAG_CANCELLED)
        || has_tag(&node.tags, "canceled")
        || has_tag(&node.tags, "status:cancelled")
        || has_tag(&node.tags, "status:canceled")
        || node.body.get("resolution").and_then(|v| v.as_str()).is_some_and(is_cancelled_str)
        || node.body.get("status").and_then(|v| v.as_str()).is_some_and(is_cancelled_str)
}

/// Evaluates `[plugins.tasks.badge]` against the current `Store` using `NodeTagEntries`
/// pagination (`> 500` tasks safe) and zero parent/child double-counting.
pub fn evaluate_badge(store: &Store, cfg: &TaskBadgeConfig) -> Result<TaskBadgeSummary, String> {
    let include_terminal = cfg.preset == BadgePreset::Custom
        && cfg.statuses.iter().any(|s| s.is_terminal());
    let include_superseded = !cfg
        .tags
        .none
        .iter()
        .any(|t| t.eq_ignore_ascii_case(TAG_SUPERSEDED));
    let tasks = if include_terminal {
        load_all_tasks(store)?
    } else if include_superseded {
        load_nodes_by_tag_paginated(store, TAG_TASK, &["status:done", "status:archived"])?
    } else {
        load_active_tasks(store)?
    };
    let subtask_edges = store.edge_list_kind(None, None, Some(EDGE_KIND_SUBTASK_OF))?;
    let mut parent_by_child: BTreeMap<String, String> = BTreeMap::new();
    let mut children_by_parent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in subtask_edges {
        if let Some(pid) = e.dst.strip_prefix("node:") {
            let pid = pid.trim();
            if !pid.is_empty() {
                parent_by_child.insert(e.src.clone(), pid.to_string());
                children_by_parent
                    .entry(pid.to_string())
                    .or_default()
                    .insert(e.src);
            }
        }
    }
    let proposals = if cfg.include_proposals {
        load_nodes_by_tag_paginated(store, TAG_TASK_PROPOSAL, &[])?
            .into_iter()
            .filter(is_pending_proposal_node)
            .collect()
    } else {
        Vec::new()
    };
    Ok(evaluate_badge_from_nodes(
        &tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        cfg,
    ))
}

pub fn evaluate_badge_from_nodes(
    tasks: &[Node],
    parent_by_child: &BTreeMap<String, String>,
    children_by_parent: &BTreeMap<String, BTreeSet<String>>,
    pending_proposals: &[Node],
    cfg: &TaskBadgeConfig,
) -> TaskBadgeSummary {
    let proposal_count = if cfg.include_proposals {
        pending_proposals
            .iter()
            .filter(|n| is_pending_proposal_node(n) && cfg.tags.matches(&n.tags))
            .count()
    } else {
        0
    };

    let mut attention_count = proposal_count;
    let mut in_progress_count = 0usize;
    let mut blocked_count = 0usize;
    let mut count = 0usize;

    let live_task_ids: BTreeSet<&str> = tasks.iter().map(|g| g.id.as_str()).collect();

    for node in tasks {
        if node.deleted || !has_tag(&node.tags, TAG_TASK) {
            continue;
        }
        if !cfg.tags.matches(&node.tags) {
            continue;
        }
        let st = status_of_node(node);
        let has_live_children = children_by_parent
            .get(&node.id)
            .is_some_and(|cs| cs.iter().any(|c| live_task_ids.contains(c.as_str())));
        let is_container = has_live_children || is_container_node(node);
        let is_leaf = !is_container;
        let is_root = !parent_by_child.contains_key(&node.id);

        let terminal_resolved_blocked =
            st == TaskStatus::Blocked && has_terminal_done_resolution(node);
        let own_decision =
            has_open_decision(&node.body) || (is_leaf && st == TaskStatus::NeedsDecision);
        let owner_blocked = is_leaf
            && cfg.include_owner_blocked
            && st == TaskStatus::Blocked
            && !terminal_resolved_blocked
            && blocked_kind_of(node) == Some(BlockedKind::Owner);
        let needs_decision_hit = own_decision || owner_blocked;
        let attention_extra = is_leaf
            && st == TaskStatus::Blocked
            && !terminal_resolved_blocked
            && (has_tag(&node.tags, TAG_CIRCUIT_OPEN)
                || blocked_kind_of(node) == Some(BlockedKind::External));

        if !st.is_terminal() && (needs_decision_hit || attention_extra) {
            attention_count += 1;
        }

        let scope_match = match cfg.scope {
            BadgeScope::Leaves => is_leaf,
            BadgeScope::Roots => is_root,
            BadgeScope::All => true,
        };

        let inactive = is_cancelled_or_parked_task(node) || terminal_resolved_blocked;
        if scope_match && !inactive {
            match st {
                TaskStatus::InProgress => in_progress_count += 1,
                TaskStatus::Blocked => blocked_count += 1,
                _ => {}
            }
        }

        let matched = match cfg.preset {
            BadgePreset::InProgress => scope_match && st == TaskStatus::InProgress && !inactive,
            BadgePreset::NeedsDecision | BadgePreset::WaitingOnMe => {
                !st.is_terminal() && needs_decision_hit
            }
            BadgePreset::Attention | BadgePreset::NeedsYou => {
                !st.is_terminal() && (needs_decision_hit || attention_extra)
            }
            BadgePreset::Active => scope_match && st.is_active(),
            BadgePreset::Open => scope_match && !st.is_terminal(),
            BadgePreset::Custom => {
                let st_ok = if cfg.statuses.is_empty() {
                    !st.is_terminal()
                } else {
                    cfg.statuses.contains(&st)
                };
                scope_match && st_ok
            }
            BadgePreset::None => false,
        };
        if matched {
            count += 1;
        }
    }

    if matches!(
        cfg.preset,
        BadgePreset::NeedsDecision
            | BadgePreset::WaitingOnMe
            | BadgePreset::Attention
            | BadgePreset::NeedsYou
    ) {
        count += proposal_count;
    }

    let tone = cfg.effective_tone();
    let display = format_nav_badge_count(count, cfg.cap);
    let aria_label = badge_aria_label(cfg.preset, count);
    TaskBadgeSummary {
        count,
        display,
        hidden: count == 0 || cfg.preset == BadgePreset::None,
        preset: cfg.preset,
        scope: cfg.scope,
        tone,
        cap: cfg.cap,
        aria_label,
        in_progress_count,
        blocked_count,
        attention_count,
        proposal_count,
        truncated: false,
    }
}

/// Evaluates full navigation + view summary counts (`badge` + `needs_decision_count`,
/// `active_count`, `open_count`, `custom_count`, `total`, `truncated`).
pub fn evaluate_summary(store: &Store, cfg: &TaskBadgeConfig) -> Result<TaskSummary, String> {
    evaluate_summary_with_cap(store, cfg, DEFAULT_SUMMARY_SCAN_CAP)
}

pub fn evaluate_summary_with_cap(
    store: &Store,
    cfg: &TaskBadgeConfig,
    scan_cap: usize,
) -> Result<TaskSummary, String> {
    let eff_cap = scan_cap.clamp(1, DEFAULT_SUMMARY_SCAN_CAP);
    let mut all_tasks =
        load_nodes_by_tag_paginated_with_limit(store, TAG_TASK, &[], Some(eff_cap.saturating_add(1)))?;
    let mut truncated = false;
    if all_tasks.len() > eff_cap {
        all_tasks.truncate(eff_cap);
        truncated = true;
    }
    let subtask_edges = store.edge_list_kind(None, None, Some(EDGE_KIND_SUBTASK_OF))?;
    let mut parent_by_child: BTreeMap<String, String> = BTreeMap::new();
    let mut children_by_parent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in subtask_edges {
        if let Some(pid) = e.dst.strip_prefix("node:") {
            let pid = pid.trim();
            if !pid.is_empty() {
                parent_by_child.insert(e.src.clone(), pid.to_string());
                children_by_parent
                    .entry(pid.to_string())
                    .or_default()
                    .insert(e.src);
            }
        }
    }
    let proposals = load_pending_proposals(store)?;
    let mut badge = evaluate_badge_from_nodes(
        &all_tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        cfg,
    );
    badge.truncated = truncated;

    let mut nd_cfg = cfg.clone();
    nd_cfg.preset = BadgePreset::NeedsDecision;
    let needs_decision_count = evaluate_badge_from_nodes(
        &all_tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        &nd_cfg,
    )
    .count;

    let mut active_cfg = cfg.clone();
    active_cfg.preset = BadgePreset::Active;
    let active_count = evaluate_badge_from_nodes(
        &all_tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        &active_cfg,
    )
    .count;

    let mut open_cfg = cfg.clone();
    open_cfg.preset = BadgePreset::Open;
    let open_count = evaluate_badge_from_nodes(
        &all_tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        &open_cfg,
    )
    .count;

    let mut custom_cfg = cfg.clone();
    custom_cfg.preset = BadgePreset::Custom;
    let custom_count = evaluate_badge_from_nodes(
        &all_tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        &custom_cfg,
    )
    .count;

    let total = all_tasks
        .iter()
        .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK) && cfg.tags.matches(&n.tags))
        .count();

    Ok(TaskSummary {
        badge,
        needs_decision_count,
        active_count,
        open_count,
        custom_count,
        total,
    })
}
