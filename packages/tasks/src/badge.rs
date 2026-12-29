//! Paginated task loading (`query_tagged_page` cursor) and configurable badge evaluator
//! (`specs/tasks.md` §5, §10.1 M1.2).

use crate::config::{BadgePreset, BadgeScope, BadgeTone, TaskBadgeConfig};
use crate::types::{
    blocked_kind_of, external_hold_of, has_open_decision, has_tag, is_container_node,
    status_of_node, BlockedKind, TaskResolution, TaskStatus, EDGE_KIND_SUBTASK_OF, TAG_CANCELLED,
    TAG_CIRCUIT_OPEN, TAG_PARKED, TAG_SUPERSEDED, TAG_TASK, TAG_TASK_PROPOSAL,
};
use impromptu_core::state::{
    Edge, Node, NodeQuery, StoreBackend, StoreBackendExt, StoreRead, StoreReadResult, TagExclusion,
    TaggedPageQuery, MAX_SNAPSHOT_READS,
};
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
/// Cursor-paginates directly through [`StoreBackend::query_tagged_page`] (`500` items/page) so boards
/// with `> 500` tasks never truncate and never discard an initial `node_query` batch.
pub fn load_nodes_by_tag_paginated(
    store: &dyn StoreBackend,
    primary_tag: &str,
    exclude_tags: &[&str],
) -> Result<Vec<Node>, String> {
    load_nodes_by_tag_paginated_with_limit(store, primary_tag, exclude_tags, None)
}

/// Cursor-paginates live nodes carrying `primary_tag` without any of `exclude_tags` via
/// [`StoreBackend::query_tagged_page`], stopping early at `max_nodes` and reporting whether additional
/// matching nodes remained unread (`truncated`).
fn load_nodes_by_tag_paged(
    store: &dyn StoreBackend,
    primary_tag: &str,
    exclude_tags: &[&str],
    max_nodes: Option<usize>,
) -> Result<(Vec<Node>, bool), String> {
    let excl: Vec<String> = exclude_tags.iter().map(|s| (*s).to_string()).collect();
    let exclusion = TagExclusion { exclude_tags: excl.clone(), ..Default::default() };
    let mut nodes = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    let mut truncated = false;

    loop {
        let page_limit = match max_nodes {
            Some(cap) => {
                let remaining = cap.saturating_sub(nodes.len());
                if remaining == 0 {
                    break;
                }
                remaining.min(FAST_NODES_CLAMP)
            }
            None => FAST_NODES_CLAMP,
        };
        let page = store.query_tagged_page(&TaggedPageQuery {
            tag: primary_tag.to_string(),
            exclusion: exclusion.clone(),
            before_ts,
            before_id: before_id.clone(),
            limit: Some(page_limit),
            ..Default::default()
        })?;
        let mut hit_cap = false;
        for item in page.items {
            let node = item.node;
            if node.deleted
                || !has_tag(&node.tags, primary_tag)
                || excl.iter().any(|t| has_tag(&node.tags, t))
            {
                continue;
            }
            if !seen_ids.insert(node.id.clone()) {
                continue;
            }
            if let Some(cap) = max_nodes {
                if nodes.len() >= cap {
                    truncated = true;
                    hit_cap = true;
                    break;
                }
            }
            nodes.push(node);
        }
        if hit_cap || page.exhausted {
            break;
        }
        if let Some(cap) = max_nodes {
            if nodes.len() >= cap {
                truncated = true;
                break;
            }
        }
        match (page.next_before_ts, page.next_before_id) {
            (Some(ts), Some(id))
                if before_ts.is_none_or(|prev_ts| {
                    ts < prev_ts
                        || (ts == prev_ts
                            && before_id.as_deref().is_some_and(|prev_id| id.as_str() < prev_id))
                }) =>
            {
                before_ts = Some(ts);
                before_id = Some(id);
            }
            _ => {
                truncated = true;
                break;
            }
        }
    }
    Ok((nodes, truncated))
}

/// Loads non-deleted nodes tagged `primary_tag` without any of `exclude_tags`, using a
/// single-RPC `node_query` when bounded below 500 and cursor-paginated `query_tagged_page`
/// otherwise.
pub fn load_nodes_by_tag_paginated_with_limit(
    store: &dyn StoreBackend,
    primary_tag: &str,
    exclude_tags: &[&str],
    max_nodes: Option<usize>,
) -> Result<Vec<Node>, String> {
    if let Some(cap) = max_nodes {
        if cap == 0 {
            return Ok(Vec::new());
        }
        if cap < FAST_NODES_CLAMP {
            let excl: Vec<String> = exclude_tags.iter().map(|s| (*s).to_string()).collect();
            return store.node_query(NodeQuery {
                tags: vec![primary_tag.to_string()],
                exclude_tags: excl,
                limit: Some(cap),
                ..Default::default()
            });
        }
    }
    let (nodes, _) = load_nodes_by_tag_paged(store, primary_tag, exclude_tags, max_nodes)?;
    Ok(nodes)
}

/// Batch-reads live and soft-deleted nodes for `ids` into a `BTreeMap` via `StoreRead::Snapshot`.
pub fn snapshot_nodes_map(store: &dyn StoreBackend, ids: &[String]) -> Result<BTreeMap<String, Node>, String> {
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
/// single-RPC `NodeQuery` when `max_entries < 500` and cursor-paginated `query_tagged_page`
/// capped at `max_entries` unique nodes otherwise (reporting `truncated = true` when more
/// matching nodes exist).
pub fn load_nodes_by_tag_bounded(
    store: &dyn StoreBackend,
    primary_tag: &str,
    exclude_tags: &[&str],
    max_entries: usize,
) -> Result<(Vec<Node>, bool), String> {
    if max_entries < FAST_NODES_CLAMP {
        let excl: Vec<String> = exclude_tags.iter().map(|s| (*s).to_string()).collect();
        let mut fast = store.node_query(NodeQuery {
            tags: vec![primary_tag.to_string()],
            exclude_tags: excl,
            limit: Some(max_entries.saturating_add(1)),
            ..Default::default()
        })?;
        let truncated = fast.len() > max_entries;
        if truncated {
            fast.truncate(max_entries);
        }
        return Ok((fast, truncated));
    }
    load_nodes_by_tag_paged(store, primary_tag, exclude_tags, Some(max_entries))
}

pub fn load_active_tasks(store: &dyn StoreBackend) -> Result<Vec<Node>, String> {
    load_nodes_by_tag_paginated(store, TAG_TASK, ACTIVE_TASK_EXCLUDE_TAGS)
}

pub fn load_all_tasks(store: &dyn StoreBackend) -> Result<Vec<Node>, String> {
    load_nodes_by_tag_paginated(store, TAG_TASK, &[])
}

fn is_unbounded_edges_err(err: &str) -> bool {
    StoreRead::Edges { src: None, dst: None, kind: None }
        .validate_bounded_edges()
        .err()
        .is_some_and(|msg| err.contains(msg))
}

fn load_edges_bounded_for_ids(
    store: &dyn StoreBackend,
    ids: &[String],
    kind: Option<&str>,
    include_dst: bool,
) -> Result<Vec<Edge>, String> {
    let mut reads = Vec::with_capacity(if include_dst { ids.len() * 2 } else { ids.len() });
    let mut seen_ids = BTreeSet::new();
    for raw in ids {
        let id = raw.trim();
        if id.is_empty() || !seen_ids.insert(id) {
            continue;
        }
        reads.push(StoreRead::Edges {
            src: Some(id.to_string()),
            dst: None,
            kind: kind.map(str::to_string),
        });
        if include_dst {
            reads.push(StoreRead::Edges {
                src: None,
                dst: Some(format!("node:{id}")),
                kind: kind.map(str::to_string),
            });
        }
    }
    let mut out = Vec::new();
    let mut seen_edges = BTreeSet::new();
    for chunk in reads.chunks(MAX_SNAPSHOT_READS) {
        match store.read(StoreRead::Snapshot { reads: chunk.to_vec() })? {
            StoreReadResult::Snapshot(snap) => {
                for res in snap.results {
                    let StoreReadResult::Edges(edges) = res else {
                        continue;
                    };
                    for e in edges {
                        if !include_dst
                            || seen_edges.insert((e.src.clone(), e.dst.clone(), e.kind.clone()))
                        {
                            out.push(e);
                        }
                    }
                }
            }
            other => return Err(format!("unexpected Snapshot result: {other:?}")),
        }
    }
    Ok(out)
}

/// Lists all edges matching `kind`, falling back to `MAX_SNAPSHOT_READS`-chunked endpoint-bounded
/// `StoreRead::Snapshot` reads over `fallback_ids()` only when the backend enforces
/// [`StoreRead::validate_bounded_edges`] (such as `BridgeStoreBackend` in standalone OOP mode).
pub(crate) fn edge_list_kind_or_bounded<F>(
    store: &dyn StoreBackend,
    kind: Option<&str>,
    include_dst: bool,
    fallback_ids: F,
) -> Result<Vec<Edge>, String>
where
    F: FnOnce() -> Result<Vec<String>, String>,
{
    match store.edge_list_kind(None, None, kind) {
        Ok(edges) => Ok(edges),
        Err(err) if is_unbounded_edges_err(&err) => {
            let ids = fallback_ids()?;
            load_edges_bounded_for_ids(store, &ids, kind, include_dst)
        }
        Err(err) => Err(err),
    }
}

pub fn load_pending_proposals(store: &dyn StoreBackend) -> Result<Vec<Node>, String> {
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
        || external_hold_of(node).is_some()
        || has_tag(&node.tags, TAG_CANCELLED)
        || has_tag(&node.tags, "canceled")
        || has_tag(&node.tags, "status:cancelled")
        || has_tag(&node.tags, "status:canceled")
        || node.body.get("resolution").and_then(|v| v.as_str()).is_some_and(is_cancelled_str)
        || node.body.get("status").and_then(|v| v.as_str()).is_some_and(is_cancelled_str)
}

/// Evaluates `[plugins.tasks.badge]` against the current `Store` using `query_tagged_page`
/// pagination (`> 500` tasks safe) and zero parent/child double-counting.
pub fn evaluate_badge(store: &dyn StoreBackend, cfg: &TaskBadgeConfig) -> Result<TaskBadgeSummary, String> {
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
        load_nodes_by_tag_paginated(
            store,
            TAG_TASK,
            &["status:done", "status:cancelled", "status:archived"],
        )?
    } else {
        load_active_tasks(store)?
    };
    let subtask_edges =
        edge_list_kind_or_bounded(store, Some(EDGE_KIND_SUBTASK_OF), false, || {
            Ok(load_all_tasks(store)?.into_iter().map(|n| n.id).collect())
        })?;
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
    Ok(evaluate_badge_from_nodes_at(
        &tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        cfg,
        store.now_ms(),
    ))
}

pub fn evaluate_badge_from_nodes(
    tasks: &[Node],
    parent_by_child: &BTreeMap<String, String>,
    children_by_parent: &BTreeMap<String, BTreeSet<String>>,
    pending_proposals: &[Node],
    cfg: &TaskBadgeConfig,
) -> TaskBadgeSummary {
    evaluate_badge_from_nodes_at(
        tasks,
        parent_by_child,
        children_by_parent,
        pending_proposals,
        cfg,
        crate::engine::now_unix_ms(),
    )
}

pub(crate) fn evaluate_badge_from_nodes_at(
    tasks: &[Node],
    parent_by_child: &BTreeMap<String, String>,
    children_by_parent: &BTreeMap<String, BTreeSet<String>>,
    pending_proposals: &[Node],
    cfg: &TaskBadgeConfig,
    now_ms: i64,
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
        let held_external = external_hold_of(node).is_some();
        let own_decision =
            has_open_decision(&node.body) || (is_leaf && st == TaskStatus::NeedsDecision);
        let owner_blocked = is_leaf
            && cfg.include_owner_blocked
            && st == TaskStatus::Blocked
            && !terminal_resolved_blocked
            && !held_external
            && blocked_kind_of(node) == Some(BlockedKind::Owner)
            && crate::query::owner_reply_grace_until_ms(node, None, now_ms).is_none();
        let needs_decision_hit = own_decision || owner_blocked;
        let attention_extra = is_leaf
            && st == TaskStatus::Blocked
            && !terminal_resolved_blocked
            && !held_external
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
        let calm_dep_wait = st == TaskStatus::Blocked
            && blocked_kind_of(node) == Some(BlockedKind::Dependency)
            && !own_decision
            && !has_tag(&node.tags, TAG_CIRCUIT_OPEN)
            && node.body.get("circuit_open").and_then(|v| v.as_bool()) != Some(true);
        if scope_match && !inactive {
            match st {
                TaskStatus::InProgress => in_progress_count += 1,
                TaskStatus::Blocked if !calm_dep_wait => blocked_count += 1,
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
pub fn evaluate_summary(store: &dyn StoreBackend, cfg: &TaskBadgeConfig) -> Result<TaskSummary, String> {
    evaluate_summary_with_cap(store, cfg, DEFAULT_SUMMARY_SCAN_CAP)
}

pub fn evaluate_summary_with_cap(
    store: &dyn StoreBackend,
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
    let subtask_edges =
        edge_list_kind_or_bounded(store, Some(EDGE_KIND_SUBTASK_OF), false, || {
            Ok(load_all_tasks(store)?.into_iter().map(|n| n.id).collect())
        })?;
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
    let now_ms = store.now_ms();
    let mut badge = evaluate_badge_from_nodes_at(
        &all_tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        cfg,
        now_ms,
    );
    badge.truncated = truncated;

    let mut nd_cfg = cfg.clone();
    nd_cfg.preset = BadgePreset::NeedsDecision;
    let needs_decision_count = evaluate_badge_from_nodes_at(
        &all_tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        &nd_cfg,
        now_ms,
    )
    .count;

    let mut active_cfg = cfg.clone();
    active_cfg.preset = BadgePreset::Active;
    let active_count = evaluate_badge_from_nodes_at(
        &all_tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        &active_cfg,
        now_ms,
    )
    .count;

    let mut open_cfg = cfg.clone();
    open_cfg.preset = BadgePreset::Open;
    let open_count = evaluate_badge_from_nodes_at(
        &all_tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        &open_cfg,
        now_ms,
    )
    .count;

    let mut custom_cfg = cfg.clone();
    custom_cfg.preset = BadgePreset::Custom;
    let custom_count = evaluate_badge_from_nodes_at(
        &all_tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        &custom_cfg,
        now_ms,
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
