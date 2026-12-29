//! `Explore` workstream selection, `fields=full|summary` + `horizon=now|24h|7d|all`
//! query modes, keyset pagination, task JSON enrichment, and decoupled automation /
//! promote-state readers.

use super::{
    filter_unresolved_dep_refs, non_empty_str, record_future_expiry, MAX_TASK_SNIPPET_CHARS,
    PASSTHROUGH_BODY_KEYS,
};
use crate::badge::snapshot_nodes_map;
use crate::blocker::{
    resolve_blocker_for_view, strip_raw_blocker_errors, summarize_error_line, BlockerWaitRef,
};
use crate::engine::node_to_task;
use crate::projection::{
    build_origin_entry, build_prereq_entry_full, build_unblocks_stub, classify_work_hold_state,
    collect_extra_container_actor_ids, collect_workstream_actor_ids, completed_at_ms_of,
    deferred_until_ms_of, extract_task_areas, file_scopes_of, node_requires_promoted_in_graph,
    pos_i64, project_workstreams_with_liveness, sanitize_origin_context, single_line_snippet,
    stage_entered_ms_of, PromoteStateSummary, TaskAttention, TaskAutoHandling,
    TaskAutomationState, TaskChangeView, TaskEdgeGraph, TaskEdgesView, TaskReviewView,
    WorkHoldSignals, WorkstreamKind, WorkstreamView, DONE_WINDOW_24H_MS, DONE_WINDOW_7D_MS,
};
use crate::types::{
    has_tag, is_container_node, parse_node_handle, status_of_node, TaskStatus, MAX_TASK_DEPTH,
    TAG_SUPERSEDED, TAG_TASK,
};
use impromptu_core::state::{
    opt_trimmed_str, validate_id, EventFilter, EventQuery, Node, StoreBackend, StoreBackendExt,
    StoreEventKind, MAX_EVENT_QUERY_TARGETS,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const MAX_PROMOTE_ERROR_SUMMARY_CHARS: usize = 160;
const MAX_PROMOTE_PAUSE_REASON_CHARS: usize = 140;
const MAX_PROMOTE_FAILED_REVS: usize = 16;
/// Maximum trailing event-log sequence window scanned by [`collect_soft_deleted_ids`] when a
/// backend does not resolve tombstones directly via `StoreBackend::deleted_node_tags`.
pub const SOFT_DELETE_EVENT_TAIL: u64 = 4_096;
const SOFT_DELETE_EVENT_PAGE_LIMIT: usize = 500;

fn push_valid_id(out: &mut Vec<String>, raw: &str) {
    if let Ok(clean) = validate_id("node_id", raw) {
        out.push(clean.to_string());
    }
}

fn horizon_expiry_ms(completed_at_ms: i64, window_ms: i64, now_ms: i64) -> i64 {
    let max_exp = now_ms.saturating_add(window_ms).saturating_add(1);
    completed_at_ms.saturating_add(window_ms).saturating_add(1).min(max_exp)
}

/// Payload verbosity mode for `GET /api/tasks` (`fields=full|summary`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TaskFieldsMode {
    #[default]
    Full,
    Summary,
}

impl TaskFieldsMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" => Ok(Self::Full),
            "summary" => Ok(Self::Summary),
            other => Err(format!("invalid fields '{other}' (expected full|summary)")),
        }
    }
}

/// Time-horizon filter for completed items on `GET /api/tasks` (`horizon=now|24h|7d|all`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskHorizon {
    Now,
    H24,
    D7,
    All,
}

impl TaskHorizon {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "now" => Ok(Self::Now),
            "24h" => Ok(Self::H24),
            "7d" => Ok(Self::D7),
            "all" => Ok(Self::All),
            other => Err(format!("invalid horizon '{other}' (expected now|24h|7d|all)")),
        }
    }

    pub const fn window_ms(self) -> Option<i64> {
        match self {
            Self::H24 => Some(DONE_WINDOW_24H_MS),
            Self::D7 => Some(DONE_WINDOW_7D_MS),
            Self::Now | Self::All => None,
        }
    }

    pub const fn includes_completed(self) -> bool {
        !matches!(self, Self::Now)
    }
}

/// Caller-supplied Store `state` node keys inspected to derive [`TaskAutomationState`]
/// and optional [`PromoteStateSummary`].
pub struct AutomationStateKeys<'a> {
    pub dispatch_state_key: Option<&'a str>,
    pub dispatch_pause_key: Option<&'a str>,
    pub submit_state_key: Option<&'a str>,
    pub promote_state_key: Option<&'a str>,
    pub default_owners: &'a [&'a str],
}

fn state_node_matches_key(id: &str, key: &str) -> bool {
    id.strip_prefix("state:").is_some_and(|rest| rest.rsplit(':').next() == Some(key))
}

fn state_node_stamp(n: &Node) -> (i64, i64, u64) {
    let ts = n
        .body
        .get("updated_at_ms")
        .and_then(Value::as_i64)
        .filter(|&t| t > 0)
        .unwrap_or(n.updated_at);
    (ts, n.updated_at, n.version)
}

fn pick_state_nodes<'a>(
    nodes: &'a BTreeMap<String, Node>,
    key: &str,
) -> Option<(&'a Node, &'a Node)> {
    let mut latest: Option<&Node> = None;
    let mut ctrl: Option<&Node> = None;
    let ctrl_key = |n: &Node| {
        (n.body.get("control_seq").and_then(Value::as_u64).unwrap_or(0), state_node_stamp(n))
    };
    for n in nodes.values().filter(|n| !n.deleted && state_node_matches_key(&n.id, key)) {
        if latest.is_none_or(|cur| state_node_stamp(n) > state_node_stamp(cur)) {
            latest = Some(n);
        }
        if ctrl.is_none_or(|cur| ctrl_key(n) > ctrl_key(cur)) {
            ctrl = Some(n);
        }
    }
    latest.zip(ctrl)
}

fn promote_culprit_of(n: &Node) -> Option<u64> {
    n.body
        .get("blocked_culprit_cl")
        .or_else(|| n.body.get("blocked_culprit_rev"))
        .and_then(Value::as_u64)
        .filter(|&r| r > 0)
}

fn active_promote_culprit(latest: &Node, ctrl: &Node) -> Option<u64> {
    promote_culprit_of(latest).filter(|&c| {
        let l_seq = latest.body.get("override_culprit_seq").and_then(Value::as_u64).unwrap_or(0);
        let c_seq = ctrl.body.get("override_culprit_seq").and_then(Value::as_u64).unwrap_or(0);
        let overridden = c_seq > l_seq
            && ctrl.body.get("overridden_culprit_rev").and_then(Value::as_u64) == Some(c)
            && promote_culprit_of(ctrl).is_none();
        !overridden
    })
}

fn build_promote_state_summary(latest: &Node, ctrl: &Node) -> PromoteStateSummary {
    let paused = ctrl.body.get("paused").and_then(Value::as_bool) == Some(true);
    let pause_reason = paused
        .then(|| {
            non_empty_str(&ctrl.body, "pause_reason")
                .or_else(|| non_empty_str(&ctrl.body, "reason"))
                .map(|s| single_line_snippet(s, MAX_PROMOTE_PAUSE_REASON_CHARS))
        })
        .flatten();
    let blocked_culprit_rev = active_promote_culprit(latest, ctrl);
    let last_promoted_rev = latest
        .body
        .get("last_promoted_rev")
        .and_then(Value::as_u64)
        .filter(|&r| r > 0);
    let consecutive_failures = latest
        .body
        .get("consecutive_canary_failures")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .map(|n| n.min(u32::MAX as u64) as u32);
    let mut failed_revs: Vec<u64> = match latest.body.get("failed_revs").and_then(Value::as_object)
    {
        Some(obj) => obj
            .keys()
            .filter_map(|k| k.trim().parse::<u64>().ok().filter(|&r| r > 0))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        None => Vec::new(),
    };
    let failed_revs_count =
        (!failed_revs.is_empty()).then(|| failed_revs.len().min(u32::MAX as usize) as u32);
    if failed_revs.len() > MAX_PROMOTE_FAILED_REVS {
        failed_revs.drain(..failed_revs.len() - MAX_PROMOTE_FAILED_REVS);
    }
    let error_summary = non_empty_str(&latest.body, "last_error")
        .map(|raw| summarize_error_line(raw, MAX_PROMOTE_ERROR_SUMMARY_CHARS))
        .filter(|s| !s.is_empty());
    let updated_at_ms =
        pos_i64(&latest.body, "updated_at_ms").or(Some(latest.updated_at)).filter(|&t| t > 0);
    let active = !paused && blocked_culprit_rev.is_none();
    let status = if paused {
        "paused"
    } else if blocked_culprit_rev.is_some() {
        "blocked"
    } else if error_summary.is_some() || consecutive_failures.is_some() {
        "failed"
    } else {
        "active"
    };
    PromoteStateSummary {
        status: status.to_string(),
        active,
        paused,
        pause_reason,
        blocked_culprit_rev,
        last_promoted_rev,
        consecutive_failures,
        failed_revs_count,
        failed_revs,
        error_summary,
        updated_at_ms,
    }
}

/// Reads caller-named dispatch and train `state` nodes in one point-lookup `Snapshot`, returning
/// both [`TaskAutomationState`] and an optional compact [`PromoteStateSummary`] while recording
/// every candidate state node ID in `watched`.
pub fn read_task_automation_and_promote_state(
    store: &dyn StoreBackend,
    keys: &AutomationStateKeys<'_>,
    watched: &mut BTreeSet<String>,
) -> Result<(TaskAutomationState, Option<PromoteStateSummary>), String> {
    let dispatch_state_key = opt_trimmed_str(keys.dispatch_state_key);
    let dispatch_pause_key = opt_trimmed_str(keys.dispatch_pause_key);
    let submit_state_key = opt_trimmed_str(keys.submit_state_key);
    let promote_state_key = opt_trimmed_str(keys.promote_state_key);
    let active_keys: Vec<&str> = [
        dispatch_state_key,
        dispatch_pause_key,
        submit_state_key,
        promote_state_key,
    ]
    .into_iter()
    .flatten()
    .collect();
    if active_keys.is_empty() {
        return Ok((TaskAutomationState::default(), None));
    }
    let mut want = BTreeSet::new();
    for k in &active_keys {
        want.insert(format!("state:{k}"));
        for owner in keys.default_owners {
            let owner = owner.trim();
            if !owner.is_empty() {
                want.insert(format!("state:{owner}:{k}"));
            }
        }
    }
    watched.extend(want.iter().cloned());
    let ids: Vec<String> = want.into_iter().collect();
    let nodes = snapshot_nodes_map(store, &ids)?;
    let bool_of = |n: &Node, k: &str| n.body.get(k).and_then(Value::as_bool) == Some(true);
    let dispatch_paused = dispatch_pause_key.is_some_and(|pk| {
        nodes.values().any(|n| !n.deleted && state_node_matches_key(&n.id, pk) && bool_of(n, "paused"))
    });
    let dispatch_active = dispatch_state_key.is_some_and(|dk| {
        !dispatch_paused
            && pick_state_nodes(&nodes, dk).is_none_or(|(latest, _)| {
                !bool_of(latest, "circuit_open")
                    && !bool_of(latest, "paused")
                    && !bool_of(latest, "external_pause_active")
            })
    });
    let promote_pair = promote_state_key.and_then(|k| pick_state_nodes(&nodes, k));
    let promote_summary =
        promote_pair.map(|(latest, ctrl)| build_promote_state_summary(latest, ctrl));
    let promote_active = promote_summary.as_ref().is_some_and(|s| s.active);
    let submit_active = match submit_state_key.and_then(|k| pick_state_nodes(&nodes, k)) {
        Some((latest, ctrl)) => {
            let red = latest
                .body
                .get("baseline_red")
                .is_some_and(|v| !v.is_null() && *v != Value::Bool(false));
            !bool_of(ctrl, "paused") && !red
        }
        None => promote_active,
    };
    Ok((
        TaskAutomationState { dispatch_active, submit_active, promote_active },
        promote_summary,
    ))
}

/// Reads caller-named dispatch and train `state` nodes to report whether each
/// background lane is actively able to recover/land tasks, recording watched IDs.
pub fn read_task_automation_state(
    store: &dyn StoreBackend,
    keys: &AutomationStateKeys<'_>,
    watched: &mut BTreeSet<String>,
) -> Result<TaskAutomationState, String> {
    read_task_automation_and_promote_state(store, keys, watched).map(|(st, _)| st)
}

/// Resolves which of `missing_ids` (already confirmed absent from live `StoreRead::Node`) were
/// soft-deleted.
///
/// Checks `StoreBackend::deleted_node_tags` first (`O(1)` primary-key lookup on direct backends,
/// surviving event pruning). For any remaining IDs (including backends that return `None`, such as
/// remote RPC/HTTP backends or restricted read-policy sessions), queries `node.deleted` events
/// bounded to the trailing [`SOFT_DELETE_EVENT_TAIL`] sequence numbers, paging `max_seq` downward
/// in 500-event pages and removing resolved targets so duplicate deletes cannot hide siblings.
/// Deletions older than [`SOFT_DELETE_EVENT_TAIL`] or already pruned are not returned on backends
/// without direct tombstone lookup.
pub fn collect_soft_deleted_ids(
    store: &dyn StoreBackend,
    missing_ids: &BTreeSet<String>,
) -> Result<BTreeSet<String>, String> {
    if missing_ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut deleted = BTreeSet::new();
    let mut unresolved = Vec::new();
    for id in missing_ids {
        let Ok(clean) = validate_id("node_id", id) else {
            continue;
        };
        if store.deleted_node_tags(clean).is_some() {
            deleted.insert(id.clone());
        } else {
            unresolved.push(clean.to_string());
        }
    }
    if unresolved.is_empty() {
        return Ok(deleted);
    }
    let head_seq = store.head_seq()?;
    if head_seq == 0 {
        return Ok(deleted);
    }
    let since_seq = head_seq.saturating_sub(SOFT_DELETE_EVENT_TAIL);
    for chunk in unresolved.chunks(MAX_EVENT_QUERY_TARGETS.min(SOFT_DELETE_EVENT_PAGE_LIMIT)) {
        let mut pending: BTreeSet<String> = chunk.iter().cloned().collect();
        let mut max_seq = head_seq;
        while !pending.is_empty() && max_seq > since_seq {
            let events = store.events_query(EventQuery {
                since_seq,
                max_seq: Some(max_seq),
                any_of: vec![EventFilter {
                    kinds: vec![StoreEventKind::NodeDeleted.as_str().to_string()],
                    targets: pending.iter().cloned().collect(),
                    ..Default::default()
                }],
                omit_payload_body: true,
                descending: true,
                limit: Some(SOFT_DELETE_EVENT_PAGE_LIMIT),
                ..Default::default()
            })?;
            let count = events.len();
            let mut oldest_seq: Option<u64> = None;
            for ev in events {
                oldest_seq = Some(oldest_seq.map_or(ev.seq, |cur| cur.min(ev.seq)));
                if pending.remove(&ev.target) {
                    deleted.insert(ev.target);
                }
            }
            if count < SOFT_DELETE_EVENT_PAGE_LIMIT || pending.is_empty() {
                break;
            }
            let Some(oldest) = oldest_seq.filter(|&s| s > since_seq) else {
                break;
            };
            let next_max = oldest.saturating_sub(1);
            if next_max >= max_seq || next_max <= since_seq {
                break;
            }
            max_seq = next_max;
        }
    }
    Ok(deleted)
}

/// Inputs for selecting visible `Explore` workstreams and their member task IDs.
pub struct ExploreSelectInput<'a> {
    pub store: &'a dyn StoreBackend,
    pub raw_nodes: &'a [Node],
    pub live_ids: &'a BTreeSet<String>,
    pub graph: &'a TaskEdgeGraph,
    pub attentions: &'a BTreeMap<String, TaskAttention>,
    pub unblocks_map: &'a BTreeMap<String, usize>,
    pub matched_ids: &'a BTreeSet<&'a str>,
    pub include_archived: bool,
    pub include_completed: bool,
    pub horizon: Option<TaskHorizon>,
    pub now_ms: i64,
    pub focus: Option<&'a str>,
    pub watched_node_ids: Option<&'a mut BTreeSet<String>>,
}

/// Selected `Explore` workstreams, completed count, retained/focused task IDs, and horizon expiry.
pub struct ExploreSelectOutput {
    pub visible_ws: Vec<WorkstreamView>,
    pub completed_count: usize,
    pub keep_ids: BTreeSet<String>,
    pub focused_task_ids: Option<BTreeSet<String>>,
    pub next_expiry_ms: Option<i64>,
}

fn trim_standalone_completed(
    mut ws: WorkstreamView,
    node_by_id: &BTreeMap<&str, &Node>,
    cutoff_ms: i64,
    window_ms: i64,
    now_ms: i64,
    next_expiry_ms: &mut Option<i64>,
) -> Option<WorkstreamView> {
    let mut kept = Vec::new();
    let mut area_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut updated_at = 0i64;
    for tid in ws.task_ids {
        let Some(node) = node_by_id.get(tid.as_str()).copied() else {
            continue;
        };
        let Some(ts) = completed_at_ms_of(node) else {
            continue;
        };
        if ts < cutoff_ms {
            continue;
        }
        let exp = horizon_expiry_ms(ts, window_ms, now_ms);
        record_future_expiry(next_expiry_ms, Some(exp), now_ms);
        updated_at = updated_at.max(node.updated_at);
        for a in extract_task_areas(&node.tags, &file_scopes_of(node)) {
            *area_counts.entry(a).or_insert(0) += 1;
        }
        kept.push(tid);
    }
    if kept.is_empty() {
        return None;
    }
    let count = kept.len();
    let mut areas: Vec<(String, usize)> = area_counts.into_iter().collect();
    areas.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ws.done_count = count;
    ws.total_count = count;
    ws.leaf_counts.insert("done".to_string(), count);
    ws.areas = areas.into_iter().map(|(a, _)| a).collect();
    ws.task_ids = kept;
    ws.updated_at = updated_at;
    Some(ws)
}

/// Projects and filters `Explore` workstreams with actor liveness watching, horizon filtering,
/// and `focus=<ws_or_task_id>` member retrieval past `500` tasks.
pub fn select_explore_workstreams(
    inp: ExploreSelectInput<'_>,
) -> Result<ExploreSelectOutput, String> {
    let explore_nodes: Vec<Node> = inp
        .raw_nodes
        .iter()
        .filter(|n| {
            !n.deleted
                && has_tag(&n.tags, TAG_TASK)
                && (inp.include_archived || status_of_node(n) != TaskStatus::Archived)
        })
        .cloned()
        .collect();
    let explore_id_set: BTreeSet<&str> = explore_nodes.iter().map(|n| n.id.as_str()).collect();
    let mut ws_extra_ids = Vec::new();
    let mut open_extra_parent_ids = BTreeSet::new();
    for n in &explore_nodes {
        let is_open_member = !has_tag(&n.tags, TAG_SUPERSEDED) && !status_of_node(n).is_terminal();
        let mut cur = n.id.as_str();
        let mut seen = BTreeSet::from([cur]);
        for _ in 0..MAX_TASK_DEPTH {
            let Some(pid) = inp.graph.parent_by_child.get(cur) else {
                break;
            };
            if !seen.insert(pid.as_str()) {
                break;
            }
            if !explore_id_set.contains(pid.as_str()) {
                if let Ok(clean) = validate_id("node_id", pid) {
                    ws_extra_ids.push(clean.to_string());
                    if is_open_member {
                        open_extra_parent_ids.insert(clean.to_string());
                    }
                }
            }
            cur = pid.as_str();
        }
        if let Some(deps) = inp.graph.depends_on.get(&n.id) {
            for d in deps {
                if !explore_id_set.contains(d.as_str()) {
                    push_valid_id(&mut ws_extra_ids, d);
                }
            }
        }
        if let Some(ot) = non_empty_str(&n.body, "origin_thread_id") {
            push_valid_id(&mut ws_extra_ids, ot);
        }
        if let Some(om) = non_empty_str(&n.body, "origin_message_id") {
            push_valid_id(&mut ws_extra_ids, parse_node_handle(om).unwrap_or(om));
        }
        if let Some(origs) = inp.graph.derived_from.get(&n.id) {
            for h in origs {
                push_valid_id(&mut ws_extra_ids, parse_node_handle(h).unwrap_or(h.trim()));
            }
        }
    }
    let mut actor_ids = collect_workstream_actor_ids(&explore_nodes, inp.live_ids, inp.graph);
    ws_extra_ids.extend(actor_ids.iter().cloned());
    let mut ws_extra = snapshot_nodes_map(inp.store, &ws_extra_ids)?;

    // Fetch distinct `body.thread_id` roots on fetched origin messages plus actor nodes for
    // non-terminal external container roots (such as active legacy `goal` parents).
    let mut second_batch_ids = Vec::new();
    for n in ws_extra.values().filter(|n| !n.deleted) {
        if let Some(clean) = non_empty_str(&n.body, "thread_id")
            .and_then(|tid| validate_id("node_id", tid).ok())
            .filter(|clean| !ws_extra.contains_key(*clean))
        {
            second_batch_ids.push(clean.to_string());
        }
    }
    for aid in collect_extra_container_actor_ids(&ws_extra, &open_extra_parent_ids, inp.graph) {
        if actor_ids.insert(aid.clone()) && !ws_extra.contains_key(&aid) {
            second_batch_ids.push(aid);
        }
    }
    if let Some(watched) = inp.watched_node_ids {
        watched.extend(actor_ids.iter().cloned());
    }
    if !second_batch_ids.is_empty() {
        ws_extra.extend(snapshot_nodes_map(inp.store, &second_batch_ids)?);
    }

    let missing_actor_ids: BTreeSet<String> =
        actor_ids.into_iter().filter(|id| !ws_extra.contains_key(id)).collect();
    let deleted_actors = collect_soft_deleted_ids(inp.store, &missing_actor_ids)?;

    let (all_ws, completed_count) = project_workstreams_with_liveness(
        &explore_nodes,
        &ws_extra,
        (!deleted_actors.is_empty()).then_some(&deleted_actors),
        inp.graph,
        inp.attentions,
        inp.unblocks_map,
    );

    let node_by_id: BTreeMap<&str, &Node> =
        explore_nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let effective_horizon = inp.horizon;
    let include_completed = match effective_horizon {
        Some(h) => h.includes_completed(),
        None => inp.include_completed,
    };
    let window_ms = effective_horizon.and_then(TaskHorizon::window_ms);
    let cutoff_ms = window_ms.map(|w| inp.now_ms.saturating_sub(w));
    let mut next_expiry_ms = None;

    let mut visible_ws = Vec::new();
    let mut focused_ws_tasks: Option<BTreeSet<String>> = None;
    for w in all_ws {
        let is_focused = inp.focus.is_some_and(|f| w.id == f || w.task_ids.iter().any(|t| t == f));
        if !include_completed && w.completed && !is_focused {
            continue;
        }
        let w = if w.completed && !is_focused {
            if let (Some(win), Some(cutoff)) = (window_ms, cutoff_ms) {
                if w.kind == WorkstreamKind::Standalone {
                    let Some(trimmed) = trim_standalone_completed(
                        w,
                        &node_by_id,
                        cutoff,
                        win,
                        inp.now_ms,
                        &mut next_expiry_ms,
                    ) else {
                        continue;
                    };
                    trimmed
                } else {
                    let latest_done = w
                        .task_ids
                        .iter()
                        .filter_map(|tid| node_by_id.get(tid.as_str()).and_then(|n| completed_at_ms_of(n)))
                        .max();
                    let Some(ts) = latest_done.filter(|&ts| ts >= cutoff) else {
                        continue;
                    };
                    let exp = horizon_expiry_ms(ts, win, inp.now_ms);
                    record_future_expiry(&mut next_expiry_ms, Some(exp), inp.now_ms);
                    w
                }
            } else {
                w
            }
        } else {
            w
        };
        if !w.task_ids.iter().any(|t| inp.matched_ids.contains(t.as_str())) {
            continue;
        }
        if is_focused {
            focused_ws_tasks
                .get_or_insert_with(BTreeSet::new)
                .extend(w.task_ids.iter().cloned());
        }
        visible_ws.push(w);
    }

    let keep_ids = visible_ws.iter().flat_map(|w| w.task_ids.iter().cloned()).collect();
    Ok(ExploreSelectOutput {
        visible_ws,
        completed_count,
        keep_ids,
        focused_task_ids: focused_ws_tasks,
        next_expiry_ms,
    })
}

/// Filters `matched` completed (`status:done`) tasks according to `horizon` on non-Explore views,
/// recording a bounded `next_expiry_ms` for `24h` / `7d` windows.
pub fn apply_horizon_filter(
    matched: &mut Vec<&Node>,
    horizon: Option<TaskHorizon>,
    now_ms: i64,
    next_expiry_ms: &mut Option<i64>,
) {
    let Some(h) = horizon else {
        return;
    };
    match h {
        TaskHorizon::All => {}
        TaskHorizon::Now => matched.retain(|n| {
            !matches!(
                status_of_node(n),
                TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Archived
            )
        }),
        TaskHorizon::H24 | TaskHorizon::D7 => {
            let Some(win) = h.window_ms() else { return };
            let cutoff = now_ms.saturating_sub(win);
            matched.retain(|n| match status_of_node(n) {
                TaskStatus::Cancelled => false,
                TaskStatus::Done => {
                    let Some(ts) = completed_at_ms_of(n) else {
                        return false;
                    };
                    if ts < cutoff {
                        return false;
                    }
                    let exp = horizon_expiry_ms(ts, win, now_ms);
                    record_future_expiry(next_expiry_ms, Some(exp), now_ms);
                    true
                }
                _ => true,
            });
        }
    }
}

/// Sorts `matched` by `(focus_tier, updated_at desc, id desc)` and applies matching keyset cursor
/// pagination. When `focus` is `Some((focus_id, focused_ws_tasks))`, tier `0` is `focus_id` itself
/// (if inside `focused_ws_tasks`), tier `1` is the rest of `focused_ws_tasks`, and tier `2` is all
/// remaining tasks.
pub fn paginate_task_nodes(
    matched: &mut Vec<&Node>,
    cursor_ts: Option<i64>,
    cursor_id: Option<&str>,
    limit: usize,
    focus: Option<(&str, &BTreeSet<String>)>,
) -> (usize, Option<i64>, Option<String>) {
    let tier = |id: &str| -> u8 {
        match focus {
            Some((fid, set)) if set.contains(id) => u8::from(id != fid),
            _ => 2,
        }
    };
    matched.sort_by(|a, b| {
        tier(&a.id)
            .cmp(&tier(&b.id))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| b.id.cmp(&a.id))
    });
    let total = matched.len();
    if let Some(cts) = cursor_ts {
        let ctier = cursor_id.map_or(2, tier);
        matched.retain(|n| {
            let nt = tier(&n.id);
            nt > ctier
                || (nt == ctier
                    && (n.updated_at < cts
                        || (n.updated_at == cts
                            && cursor_id.is_some_and(|c| n.id.as_str() < c))))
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

/// Collects referenced parent, prerequisite, downstream `unblocks`, origin, and proposal-member
/// node IDs for a list page.
pub fn collect_list_node_ids(
    tasks: &[&Node],
    proposals: &[Node],
    graph: &TaskEdgeGraph,
) -> Vec<String> {
    let mut ids = Vec::new();
    for t in tasks {
        let mut cur = t.id.as_str();
        let mut seen = BTreeSet::from([cur]);
        for _ in 0..=crate::types::MAX_TASK_DEPTH {
            let Some(pid) = graph.parent_by_child.get(cur) else { break };
            if !seen.insert(pid.as_str()) {
                break;
            }
            ids.push(pid.clone());
            cur = pid.as_str();
        }
        if let Some(deps) = graph.depends_on.get(&t.id) {
            ids.extend(deps.iter().cloned());
        }
        if let Some(unblocks) = graph.unblocks.get(&t.id) {
            ids.extend(unblocks.iter().cloned());
        }
        if let Some(origs) = graph.derived_from.get(&t.id) {
            for h in origs {
                push_valid_id(&mut ids, parse_node_handle(h).unwrap_or(h.trim()));
            }
        }
        if let Some(om) = non_empty_str(&t.body, "origin_message_id") {
            push_valid_id(&mut ids, parse_node_handle(om).unwrap_or(om));
        }
    }
    for p in proposals {
        if let Some(arr) = p.body.get("member_ids").and_then(Value::as_array) {
            ids.extend(arr.iter().filter_map(Value::as_str).map(str::to_string));
        }
    }
    ids
}

/// Collects referenced neighbor and fallback `origin_message_id` node IDs for a single task detail
/// payload.
pub fn collect_detail_node_ids(
    root_node: &Node,
    edges: &TaskEdgesView,
    blocking_ids: &[&str],
) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(ref pid) = edges.parent_id {
        ids.push(pid.clone());
    }
    ids.extend(edges.child_ids.iter().cloned());
    ids.extend(edges.depends_on.iter().cloned());
    ids.extend(edges.unblocks.iter().cloned());
    ids.extend(edges.relates_to.iter().cloned());
    for h in &edges.derived_from {
        push_valid_id(&mut ids, parse_node_handle(h).unwrap_or(h.trim()));
    }
    if let Some(om) = non_empty_str(&root_node.body, "origin_message_id") {
        push_valid_id(&mut ids, parse_node_handle(om).unwrap_or(om));
    }
    ids.extend(blocking_ids.iter().map(|s| (*s).to_string()));
    ids
}

/// Collects `depends_on` / `unblocks` target IDs missing from `nodes_map` for soft-delete lookup.
pub fn collect_missing_edge_target_ids(
    tasks: &[&Node],
    graph: &TaskEdgeGraph,
    nodes_map: &BTreeMap<String, Node>,
) -> BTreeSet<String> {
    let mut missing = BTreeSet::new();
    for t in tasks {
        for map in [&graph.depends_on, &graph.unblocks] {
            if let Some(set) = map.get(&t.id) {
                for id in set {
                    if !nodes_map.contains_key(id) {
                        missing.insert(id.clone());
                    }
                }
            }
        }
    }
    missing
}

/// Inputs for building an enriched `TaskView` JSON object.
pub struct TaskEnrichInput<'a> {
    pub node: &'a Node,
    pub graph: &'a TaskEdgeGraph,
    pub nodes_map: &'a BTreeMap<String, Node>,
    pub attention: Option<&'a TaskAttention>,
    pub auto_handling: Option<&'a TaskAutoHandling>,
    pub review: Option<TaskReviewView>,
    pub change: Option<TaskChangeView>,
    pub unblocks_count: usize,
    pub waiting_on: Value,
    pub wait_refs: &'a [BlockerWaitRef<'a>],
    pub extra_blocking_ids: &'a [&'a str],
    pub include_blocker_detail: bool,
    pub descendant_waiting: Value,
    pub fields: TaskFieldsMode,
    pub live_ids: Option<&'a BTreeSet<String>>,
    pub deleted_ids: Option<&'a BTreeSet<String>>,
}

/// Serializes `node` into an enriched `TaskView` JSON object with typed edges, origins,
/// prerequisites, downstream `unblocks` stubs, and live `is_container`.
pub fn build_enriched_task_json(inp: TaskEnrichInput<'_>) -> Result<Value, String> {
    let node = inp.node;
    let mut tv = node_to_task(node)?;
    let edges = inp.graph.edges_for(&node.id);
    let live_is_container = match inp.live_ids {
        Some(ids) => {
            inp.graph.is_container(node, ids)
                || edges.child_ids.iter().any(|cid| {
                    inp.nodes_map
                        .get(cid)
                        .is_some_and(|n| !n.deleted && has_tag(&n.tags, TAG_TASK))
                })
        }
        None => {
            is_container_node(node)
                || edges.child_ids.iter().any(|cid| {
                    inp.nodes_map
                        .get(cid)
                        .is_none_or(|n| !n.deleted && has_tag(&n.tags, TAG_TASK))
                })
        }
    };
    tv.is_container = live_is_container;

    let mut v = serde_json::to_value(&tv).map_err(|e| e.to_string())?;
    if let Some(obj) = v.as_object_mut() {
        let mut blocking_dep_ids = edges.depends_on.clone();
        for bid in inp.extra_blocking_ids {
            if !blocking_dep_ids.iter().any(|d| d == bid) {
                blocking_dep_ids.push((*bid).to_string());
            }
        }
        let req_prom = node_requires_promoted_in_graph(node, inp.graph, |id| inp.nodes_map.get(id));
        let dep_refs = filter_unresolved_dep_refs(&blocking_dep_ids, inp.nodes_map, req_prom);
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

        let mut origin_handles = edges.derived_from.clone();
        if let Some(om_id) = non_empty_str(&node.body, "origin_message_id")
            .and_then(|om| validate_id("node_id", parse_node_handle(om).unwrap_or(om)).ok())
        {
            let already = origin_handles
                .iter()
                .any(|h| parse_node_handle(h).unwrap_or(h.trim()) == om_id);
            if !already {
                origin_handles.push(format!("node:{om_id}"));
            }
        }
        let origins: Vec<Value> = origin_handles
            .iter()
            .map(|h| build_origin_entry(h, inp.nodes_map, MAX_TASK_SNIPPET_CHARS))
            .collect();
        let prerequisites: Vec<Value> = edges
            .depends_on
            .iter()
            .map(|d| {
                build_prereq_entry_full(d, inp.nodes_map, req_prom, Some(inp.graph), inp.deleted_ids)
            })
            .collect();
        let unblocks: Vec<Value> = edges
            .unblocks
            .iter()
            .map(|d| build_unblocks_stub(d, inp.nodes_map, inp.graph, inp.deleted_ids))
            .collect();

        obj.insert("is_container".into(), json!(live_is_container));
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
        obj.insert("auto_handling".into(), json!(inp.auto_handling));
        obj.insert("stage_entered_ms".into(), json!(stage_entered_ms_of(node)));
        obj.insert("completed_at_ms".into(), json!(completed_at_ms_of(node)));
        obj.insert("deferred_until_ms".into(), json!(deferred_until_ms_of(node)));
        obj.insert("areas".into(), json!(areas));
        obj.insert("review".into(), json!(inp.review));
        obj.insert("change".into(), json!(inp.change));
        obj.insert("edges".into(), json!(edges));
        obj.insert("unblocks_count".into(), json!(inp.unblocks_count));
        obj.insert("unblocks".into(), json!(unblocks));
        obj.insert("origins".into(), json!(origins));
        obj.insert("prerequisites".into(), json!(prerequisites));
        if let Some(ctx) = node.body.get("origin_context").and_then(sanitize_origin_context) {
            obj.insert("origin_context".into(), ctx);
        }
        for key in PASSTHROUGH_BODY_KEYS {
            if let Some(val) = node.body.get(*key).filter(|val| !val.is_null()) {
                obj.entry((*key).to_string()).or_insert_with(|| val.clone());
            }
        }
        if !inp.include_blocker_detail {
            strip_raw_blocker_errors(obj, &tv);
        }
        let mut hold_sig = WorkHoldSignals {
            has_unresolved_deps: !dep_refs.is_empty(),
            blocker_category: blocker.as_ref().map(|b| b.category),
            ..WorkHoldSignals::default()
        };
        for wr in inp.wait_refs {
            hold_sig.record_wait_target(&format!("{}:{}", wr.kind, wr.id));
        }
        match classify_work_hold_state(node, &hold_sig) {
            Some(cat) => {
                obj.insert("block_category".into(), json!(cat));
            }
            None => {
                obj.remove("block_category");
            }
        }
        if let Some(b) = blocker {
            obj.insert("blocker".into(), json!(b));
        }
        if inp.fields == TaskFieldsMode::Summary {
            obj.remove("description");
            obj.remove("agent_spec");
            obj.remove("acceptance");
            obj.remove("steps");
        }
    }
    inp.graph.hydrate_superseded_by_json(&mut v);
    Ok(v)
}
