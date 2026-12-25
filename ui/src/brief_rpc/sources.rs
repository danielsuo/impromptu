//! Zero-token, enabled-plugin-aware Store & telemetry collectors for `GET /api/brief`.
//!
//! Composes existing `impromptu_swarm`, `impromptu_tasks`, `impromptu_services`,
//! `flywheel_index`, `api_inbox`, and `api_observatory` helpers without invoking any
//! LLM or taking new plugin crate dependencies.

use super::{
    append_overlay_actions, compute_revision, evaluate_overlay, rank_decide_items, BriefAction,
    BriefConfirm, BriefGoalRollup, BriefHealthSummary, BriefInMotion, BriefKnow, BriefLinks,
    BriefNarrative, BriefPlugins, BriefQuotaSummary, BriefReplyTarget, BriefResponse, BriefState,
    BriefViewLink, BriefViewer, DecideItem, DecideKind, HeadsUpItem, InMotionCounts,
    OverlayVerdict, ShippedEntry, ShippedGroup, StagedDraftItem, WatermarkView,
    BRIEF_SCHEMA_VERSION, MAX_DECIDE_ITEMS,
};
use crate::api::project_waiting_on;
use crate::api_flywheel_hot::MERGE_TRAIN_ERROR_THRESHOLD;
use crate::api_inbox::{
    inbox_item_status, summarize_inbox_node, summarize_tool_access_node, InboxTaskResolver,
};
use crate::api_observatory::list_quota_profiles_readonly;
use crate::chrome_summary::{
    evaluate_quota_profile, is_quota_profile_visible, resolve_quota_dial_config,
};
use crate::device_auth::percent_encode_component;
use crate::flywheel_index::{
    build_health_scorecard_json, has_explicit_park_marker, is_task_actively_dispatch_parked,
    is_task_stopped_node, read_lane_state_summary, LaneStateSummary, BINDING_TAG,
    EVENT_BATCH_PEELED,
};
use crate::flywheel_rpc::{
    load_flywheel_routing_for_server, sanitize_triage_https_url, triage_action_requires_one_way,
};
use crate::server::ApiErr;
use crate::tasks_pipeline::TASKS_PIPELINE_CONTROL_PATH;
use crate::ServerConfig;
use axum::http::StatusCode;
use impromptu_services::inbox::{
    inbox_subject_handle, validate_decision_answer, InboxItemStatus, InboxNode,
    INBOX_KIND_DECISION_REQUEST, INBOX_KIND_ELEVATION_REQUEST, INBOX_KIND_INPUT_REQUEST,
    INBOX_KIND_REVIEW_REQUEST, INBOX_KIND_TOOL_ACCESS_REQUEST, INBOX_NODE_KIND,
    REVIEW_REQUESTED_EVENT,
};
use impromptu_store::backend::DEFAULT_HUMAN_PRINCIPAL;
use impromptu_store::{Node, NodeQuery, Store};
use impromptu_swarm::{
    agent_list, classify_actor_lifecycle, eval_actor_liveness, is_isolated_branch_node,
    is_projected_untagged_waiting_goal, is_terminal_wait_status, list_active_waits,
    load_waiting_legacy_goals_as_tasks, status_of, ActiveWaitNode, ActiveWaitNodeKind,
    ActiveWaitsSnapshot, ActorLifecycle, WaitTarget, WaitTargetKind, WaitTargetView,
    BRIEF_NOTE_NODE_KIND, DEFAULT_MAX_CONSECUTIVE_FAILURES, DIFF_COMMENT_TAG, DIFF_REVIEW_TAG,
    EDGE_KIND_APPROVES, EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_WORKING_ON, EVENT_WAIT_OPENED,
    EVENT_WAIT_RESOLVED, MESSAGE_TAG, TAG_AGENT, WAIT_REASON_GOAL_WAITING,
    WAIT_REASON_REVIEW_REQUESTED, WAIT_REASON_THREAD_ASK,
};
use impromptu_tasks::query::{
    load_task_aux_edges, node_channel_name, read_pending_triage_items, record_future_expiry,
    scan_recent_task_event_hints, task_thread_id, PendingTriageReadOpts, RecentTaskEventHints,
    TaskAuxEdges,
};
use impromptu_tasks::{
    blocked_kind_of, completed_at_ms_of, deferred_until_ms_of, has_tag, is_cancelled_task,
    is_snoozed, last_progress_ms_of, load_nodes_by_tag_bounded, project_task_change,
    snapshot_nodes_map, snippet_chars, status_of_node, BlockedKind, TaskEdgeGraph, TaskResolution,
    TaskStatus, ACTIVE_TASK_EXCLUDE_TAGS, NODE_TAG_PAGE_LIMIT, TAG_CIRCUIT_OPEN,
    TAG_PREFIX_PRIORITY, TAG_SUPERSEDED, TAG_TASK,
};
use impromptu_telemetry::{telemetry_db_path_for_store, TELEMETRY_DB_FILENAME};
use impromptu_turn::DoorClass;
use serde_json::{json, Map, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const RECENT_EVENT_TAIL: u64 = 512;
const MAX_SCAN_NODES: usize = 200;
const MAX_TRIAGE_ITEMS: usize = 50;
const MAX_SHIPPED_GROUPS: usize = 50;
const MAX_HEADS_UP_ITEMS: usize = 30;
const MAX_STAGED_ITEMS: usize = 50;
const MAX_GOALS: usize = 25;
const MAX_INCIDENT_ALERTS: usize = 5;
const MAX_INLINE_OPTIONS: usize = 4;
const MAX_OPTIONS: usize = 16;
const MAX_BRIEF_NOTES: usize = 50;
const MAX_NOTE_SUMMARY_CHARS: usize = 1_200;
const MAX_NOTE_HIGHLIGHTS: usize = 8;
const MAX_NOTE_HIGHLIGHT_CHARS: usize = 280;
const NOTE_CLOCK_SKEW_MS: i64 = 5_000;
const VIEW_CLASS_TAG: &str = "view_class";
const DIFF_SNAPSHOT_PREFIX: &str = "dsnap:";
const SHIFT_LEFT_STATE_NODE_ID: &str = "flywheel:shift_left:state";
const FLYWHEEL_CONTROL_PATH: &str = "/api/flywheel/control";

pub(super) struct BriefProjectInput<'a> {
    pub(super) cfg: &'a ServerConfig,
    pub(super) store: &'a Store,
    pub(super) store_id: &'a str,
    pub(super) viewer: &'a BriefViewer,
    pub(super) plugins: BriefPlugins,
    pub(super) state: &'a BriefState,
    pub(super) state_version: u64,
    pub(super) head_seq: u64,
    pub(super) now_ms: i64,
    pub(super) summary_only: bool,
}

fn non_empty_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn pos_i64(body: &Value, key: &str) -> Option<i64> {
    body.get(key).and_then(Value::as_i64).filter(|&v| v > 0)
}

fn u32_field(body: &Value, key: &str) -> u32 {
    body.get(key)
        .and_then(Value::as_u64)
        .map_or(0, |v| v.min(u64::from(u32::MAX)) as u32)
}

fn strip_node_ref(raw: &str) -> Option<String> {
    let t = raw.trim();
    let bare = t.strip_prefix("node:").unwrap_or(t).trim();
    (!bare.is_empty()).then(|| bare.to_string())
}

fn snippet_line(raw: &str, max_chars: usize) -> String {
    snippet_chars(&raw.split_whitespace().collect::<Vec<_>>().join(" "), max_chars)
}

fn fold_min_ts(slot: &mut Option<i64>, cand: Option<i64>) {
    if let Some(ts) = cand.filter(|&v| v > 0) {
        *slot = Some(slot.map_or(ts, |cur| cur.min(ts)));
    }
}

fn priority_of(node: &Node, default: u8) -> u8 {
    if let Some(p) = node.body.get("priority").and_then(Value::as_u64) {
        return p.min(4) as u8;
    }
    for tag in &node.tags {
        if let Some(rest) = tag.strip_prefix(TAG_PREFIX_PRIORITY) {
            if let Ok(p) = rest.trim().parse::<u8>() {
                return p.min(4);
            }
        }
    }
    default
}

fn internal_err(err: String) -> ApiErr {
    ApiErr(StatusCode::INTERNAL_SERVER_ERROR, err)
}

fn push_unique(dst: &mut Vec<String>, val: String) {
    if !val.is_empty() && !dst.contains(&val) {
        dst.push(val);
    }
}

fn extract_options_into(dst: &mut Vec<String>, raw: Option<&Value>) {
    let Some(arr) = raw.and_then(Value::as_array) else { return };
    for item in arr {
        if dst.len() >= MAX_OPTIONS {
            break;
        }
        let text = match item {
            Value::String(s) => Some(s.trim()),
            Value::Object(_) => non_empty_str(item, "value")
                .or_else(|| non_empty_str(item, "label"))
                .or_else(|| non_empty_str(item, "id")),
            _ => None,
        };
        if let Some(t) = text.filter(|s| !s.is_empty()) {
            push_unique(dst, t.to_string());
        }
    }
}

fn task_route(id: &str) -> String {
    format!("/?view=tasks&task={}", percent_encode_component(id))
}

fn thread_route(id: &str) -> String {
    format!("/?view=chat&thread={}", percent_encode_component(id))
}

fn diff_route(change_ref: &str) -> String {
    format!("/?view=diff&change={}", percent_encode_component(change_ref))
}

fn action_btn(
    id: impl Into<String>,
    label: impl Into<String>,
    door: DoorClass,
    method: &'static str,
    path: impl Into<String>,
    body: Option<Value>,
    primary: bool,
) -> BriefAction {
    BriefAction {
        id: id.into(),
        label: label.into(),
        door,
        method,
        path: path.into(),
        body,
        primary,
        requires_input: false,
        confirm: None,
    }
}

// ---------------------------------------------------------------------------
// Wait summary & live-actor tracking
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct WaitSummary {
    has_viewer_wait: bool,
    has_other_human_wait: bool,
    has_autonomous_wait: bool,
    has_external_wait: bool,
    viewer_since_ms: Option<i64>,
    latest_escalation_ms: Option<i64>,
    viewer_targets: Vec<String>,
    viewer_reason: Option<String>,
    viewer_review_requested: bool,
    aod_wait_only_reason: bool,
    sig: String,
}

fn summarize_waits(
    node_id: &str,
    waits: &[WaitTargetView],
    viewer: &BriefViewer,
    hints: &RecentTaskEventHints,
) -> WaitSummary {
    let mut out = WaitSummary {
        latest_escalation_ms: hints.escalation_ms.get(node_id).copied(),
        ..WaitSummary::default()
    };
    let mut sig_parts = Vec::new();
    let mut saw_reason = false;
    let mut all_aod = true;
    for w in waits {
        if viewer.matches_wait(w) {
            out.has_viewer_wait = true;
            let wt = w.wait_target.to_string();
            fold_min_ts(&mut out.viewer_since_ms, w.since_ms);
            if let Some(ts) = w.since_ms {
                out.latest_escalation_ms =
                    Some(out.latest_escalation_ms.map_or(ts, |cur| cur.max(ts)));
            }
            let reason = hints.wait_reason.get(&(node_id.to_string(), wt.clone()));
            if let Some((ts, r)) = reason {
                saw_reason = true;
                if !r.starts_with("tool_access") {
                    all_aod = false;
                }
                if r.eq_ignore_ascii_case(WAIT_REASON_REVIEW_REQUESTED) {
                    out.viewer_review_requested = true;
                }
                if out.viewer_reason.is_none()
                    && !matches!(r.as_str(), WAIT_REASON_THREAD_ASK | WAIT_REASON_GOAL_WAITING)
                {
                    out.viewer_reason = Some(r.clone());
                }
                out.latest_escalation_ms =
                    Some(out.latest_escalation_ms.map_or(*ts, |cur| cur.max(*ts)));
            } else {
                all_aod = false;
            }
            // Keep `sig` free of the bounded 512-event `hints.wait_reason` tail so
            // dismissed waits do not spontaneously re-surface when unrelated events
            // evict the original `wait.opened` entry. Re-opening a wait increments
            // `node.version` and stamps a fresh `since_ms`.
            sig_parts.push(format!("{wt}@{}", w.since_ms.unwrap_or(0)));
            push_unique(&mut out.viewer_targets, wt);
        } else {
            match w.kind {
                WaitTargetKind::Human => out.has_other_human_wait = true,
                WaitTargetKind::Agent | WaitTargetKind::Role => out.has_autonomous_wait = true,
                WaitTargetKind::External => out.has_external_wait = true,
            }
        }
    }
    out.viewer_targets.sort();
    sig_parts.sort();
    out.sig = sig_parts.join(",");
    out.aod_wait_only_reason = out.has_viewer_wait && saw_reason && all_aod;
    out
}

fn waits_for_node(
    node: &Node,
    waits_by_node: &HashMap<String, Vec<WaitTargetView>>,
) -> Vec<WaitTargetView> {
    waits_by_node
        .get(&node.id)
        .cloned()
        .unwrap_or_else(|| project_waiting_on(&node.tags))
}

#[derive(Default)]
struct LiveActors {
    online_count: Option<usize>,
    working_count: Option<usize>,
    online_ids: BTreeSet<String>,
    /// Canonical `agent:<id>` -> optional normalized `working_on` task ID for active agents.
    working_by_actor: HashMap<String, Option<String>>,
    tasks_with_worker: BTreeSet<String>,
}

fn norm_agent_id(raw: &str) -> String {
    let t = raw.trim();
    if t.starts_with("agent:") {
        t.to_string()
    } else {
        format!("agent:{t}")
    }
}

fn load_live_actors(
    cfg: &ServerConfig,
    store: &Store,
    now_ms: i64,
    next_expiry_ms: &mut Option<i64>,
    cacheable: &mut bool,
) -> LiveActors {
    let rows = match agent_list(store, None, None) {
        Ok(r) => r,
        Err(_) => {
            *cacheable = false;
            return LiveActors::default();
        }
    };
    let stale_horizon_ms = cfg
        .stale_after_secs
        .saturating_add(1)
        .saturating_mul(1_000)
        .min(i64::MAX as u64) as i64;
    let mut out = LiveActors::default();
    let (mut online_n, mut working_n) = (0usize, 0usize);
    for actor in &rows {
        if actor.is_human() && !actor.tags.iter().any(|t| t == TAG_AGENT) {
            continue;
        }
        let (online, stale, _) = eval_actor_liveness(actor, cfg.stale_after_secs, now_ms);
        let retired = classify_actor_lifecycle(actor, cfg.stale_after_secs, now_ms)
            == ActorLifecycle::EphemeralRetired;
        if !online || stale || retired {
            continue;
        }
        online_n += 1;
        let aid = norm_agent_id(&actor.id);
        out.online_ids.insert(aid.clone());
        let work_target = actor.working_on.as_deref().and_then(strip_node_ref);
        if work_target.is_some() || actor.is_turn_active() {
            working_n += 1;
            if let Some(ref tid) = work_target {
                out.tasks_with_worker.insert(tid.clone());
            }
            out.working_by_actor.insert(aid, work_target);
        }
        let last_ms = actor.heartbeat_ms.unwrap_or(actor.updated_at);
        if last_ms > 0 {
            record_future_expiry(
                next_expiry_ms,
                Some(last_ms.saturating_add(stale_horizon_ms)),
                now_ms,
            );
        }
    }
    out.online_count = Some(online_n);
    out.working_count = Some(working_n);
    out
}

fn task_has_live_worker(node: &Node, graph: &TaskEdgeGraph, live: &LiveActors) -> bool {
    if live.tasks_with_worker.contains(&node.id) {
        return true;
    }
    let actor_busy_on = |raw: &str| -> bool {
        let t = raw.trim();
        if t.is_empty() || t.starts_with("human:") || t.starts_with("role:") {
            return false;
        }
        let aid = norm_agent_id(t);
        live.working_by_actor
            .get(&aid)
            .is_some_and(|wt| wt.as_deref().is_none_or(|id| id == node.id))
    };
    if let Some(actors) = graph.working_on.get(&node.id) {
        if actors.iter().any(|a| actor_busy_on(a) || live.online_ids.contains(&norm_agent_id(a))) {
            return true;
        }
    }
    if non_empty_str(&node.body, "dispatched_worker").is_some_and(actor_busy_on) {
        return true;
    }
    if let Some(arr) = node.body.get("dispatched_workers").and_then(Value::as_array) {
        if arr.iter().filter_map(Value::as_str).any(actor_busy_on) {
            return true;
        }
    }
    graph.assigned_to.get(&node.id).is_some_and(|s| s.iter().any(|a| actor_busy_on(a)))
        || graph.review_by.get(&node.id).is_some_and(|s| s.iter().any(|a| actor_busy_on(a)))
}

// ---------------------------------------------------------------------------
// Task snapshot & deduplication index
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TaskIndex {
    active: BTreeMap<String, Node>,
    done: BTreeMap<String, Node>,
    live_ids: BTreeSet<String>,
    graph: TaskEdgeGraph,
    aux: TaskAuxEdges,
    unblocks: BTreeMap<String, usize>,
    by_inbox_id: HashMap<String, String>,
    by_owned_thread: HashMap<String, Vec<String>>,
    by_origin_thread: HashMap<String, Vec<String>>,
    by_origin_msg: HashMap<String, Vec<String>>,
    waiting_or_decision: BTreeSet<String>,
}

impl TaskIndex {
    fn load(
        store: &Store,
        viewer: &BriefViewer,
        waits_snap: Option<&ActiveWaitsSnapshot>,
        waits_by_node: &HashMap<String, Vec<WaitTargetView>>,
        summary_only: bool,
        now_ms: i64,
        next_expiry_ms: &mut Option<i64>,
    ) -> Result<Self, ApiErr> {
        let (mut raw_active, _) = load_nodes_by_tag_bounded(
            store,
            TAG_TASK,
            ACTIVE_TASK_EXCLUDE_TAGS,
            NODE_TAG_PAGE_LIMIT,
        )
        .map_err(internal_err)?;
        if let Some(snap) = waits_snap {
            let goals = load_waiting_legacy_goals_as_tasks(store, snap, false, |w| {
                viewer.matches_wait(w)
            })
            .map_err(internal_err)?;
            for g in goals {
                if !raw_active.iter().any(|n| n.id == g.id) {
                    raw_active.push(g);
                }
            }
        }
        let mut graph = TaskEdgeGraph::load(store).map_err(internal_err)?;
        let aux = load_task_aux_edges(
            store,
            &mut graph,
            EDGE_KIND_WORKING_ON,
            Some((EDGE_KIND_APPROVES, EDGE_KIND_REQUESTS_CHANGES)),
        )
        .map_err(internal_err)?;

        let mut idx = Self { graph, aux, ..Self::default() };
        for n in raw_active {
            if n.deleted
                || !has_tag(&n.tags, TAG_TASK)
                || has_tag(&n.tags, TAG_SUPERSEDED)
                || is_cancelled_task(&n)
                || status_of_node(&n).is_terminal()
            {
                continue;
            }
            record_future_expiry(next_expiry_ms, deferred_until_ms_of(&n), now_ms);
            idx.live_ids.insert(n.id.clone());
            idx.active.insert(n.id.clone(), n);
        }
        if summary_only {
            let mut missing_children = Vec::new();
            for tid in idx.active.keys() {
                if let Some(kids) = idx.graph.children_by_parent.get(tid) {
                    for cid in kids {
                        if !idx.live_ids.contains(cid) {
                            missing_children.push(cid.clone());
                        }
                    }
                }
            }
            if !missing_children.is_empty() {
                for (cid, cn) in snapshot_nodes_map(store, &missing_children).map_err(internal_err)?
                {
                    if !cn.deleted && has_tag(&cn.tags, TAG_TASK) && !has_tag(&cn.tags, TAG_SUPERSEDED)
                    {
                        idx.live_ids.insert(cid);
                    }
                }
            }
        } else {
            let (raw_done, _) = load_nodes_by_tag_bounded(
                store,
                TaskStatus::Done.tag(),
                &[],
                NODE_TAG_PAGE_LIMIT,
            )
            .map_err(internal_err)?;
            for n in raw_done {
                if n.deleted
                    || !has_tag(&n.tags, TAG_TASK)
                    || has_tag(&n.tags, TAG_SUPERSEDED)
                    || is_cancelled_task(&n)
                {
                    continue;
                }
                idx.live_ids.insert(n.id.clone());
                idx.done.insert(n.id.clone(), n);
            }
        }

        let active_ids: BTreeSet<String> = idx.active.keys().cloned().collect();
        idx.unblocks = idx.graph.compute_unblocks_map(&active_ids);
        for (tid, n) in &idx.active {
            if let Some(iid) = n.body.pointer("/decision/inbox_id").and_then(Value::as_str) {
                if let Some(clean) = strip_node_ref(iid) {
                    idx.by_inbox_id.entry(clean).or_insert_with(|| tid.clone());
                }
            }
            for key in ["thread_id", "activity_thread_id", "discussion_thread_id"] {
                if let Some(th) = non_empty_str(&n.body, key).and_then(strip_node_ref) {
                    push_unique(idx.by_owned_thread.entry(th).or_default(), tid.clone());
                }
            }
            if let Some(th) = non_empty_str(&n.body, "origin_thread_id").and_then(strip_node_ref) {
                push_unique(idx.by_origin_thread.entry(th).or_default(), tid.clone());
            }
            if let Some(om) = non_empty_str(&n.body, "origin_message_id").and_then(strip_node_ref) {
                push_unique(idx.by_origin_msg.entry(om).or_default(), tid.clone());
            }
            if let Some(dm) = n
                .body
                .pointer("/decision/message_id")
                .and_then(Value::as_str)
                .and_then(strip_node_ref)
            {
                push_unique(idx.by_origin_msg.entry(dm).or_default(), tid.clone());
            }
            for key in ["origin_message_ids", "origins"] {
                if let Some(arr) = n.body.get(key).and_then(Value::as_array) {
                    for raw in arr.iter().filter_map(Value::as_str) {
                        if let Some(oid) = strip_node_ref(raw) {
                            push_unique(idx.by_origin_msg.entry(oid).or_default(), tid.clone());
                        }
                    }
                }
            }
            if let Some(origs) = idx.graph.derived_from.get(tid) {
                for raw in origs {
                    if let Some(oid) = strip_node_ref(raw) {
                        push_unique(idx.by_origin_msg.entry(oid).or_default(), tid.clone());
                    }
                }
            }
            let is_container = idx.graph.is_container(n, &idx.live_ids);
            let open_dec = n.body.get("decision").filter(|v| v.is_object());
            let dec_for_other = open_dec.is_some_and(|d| inbox_addressed_to_other(d, viewer));
            let own_dec = ((!is_container && status_of_node(n) == TaskStatus::NeedsDecision)
                || open_dec.is_some())
                && !dec_for_other;
            let waits = waits_for_node(n, waits_by_node);
            let has_vw = waits.iter().any(|w| viewer.matches_wait(w));
            let has_non_viewer_wait = waits.iter().any(|w| {
                !viewer.matches_wait(w)
                    && matches!(
                        w.kind,
                        WaitTargetKind::Human | WaitTargetKind::Agent | WaitTargetKind::Role
                    )
            });
            if has_vw || (own_dec && !has_non_viewer_wait) {
                idx.waiting_or_decision.insert(tid.clone());
            }
        }
        if let Some(snap) = waits_snap {
            for item in &snap.items {
                if !matches!(item.kind, ActiveWaitNodeKind::Task | ActiveWaitNodeKind::Goal)
                    || !idx.active.contains_key(&item.node_id)
                    || !item.waiting_on.iter().any(|w| viewer.matches_wait(w))
                {
                    continue;
                }
                for mid in &item.linked_message_ids {
                    if let Some(clean) = strip_node_ref(mid) {
                        push_unique(
                            idx.by_origin_msg.entry(clean).or_default(),
                            item.node_id.clone(),
                        );
                    }
                }
            }
        }
        Ok(idx)
    }

    fn pick_candidate(&self, cands: &[String], allow_single_non_waiting: bool) -> Option<String> {
        if let Some(hit) = cands.iter().find(|id| self.waiting_or_decision.contains(*id)) {
            return Some(hit.clone());
        }
        if allow_single_non_waiting && cands.len() == 1 {
            return Some(cands[0].clone());
        }
        None
    }

    fn resolve_for_thread(&self, thread_id: &str) -> Option<String> {
        self.by_owned_thread
            .get(thread_id)
            .and_then(|c| self.pick_candidate(c, true))
            .or_else(|| {
                self.by_origin_thread
                    .get(thread_id)
                    .and_then(|c| self.pick_candidate(c, false))
            })
            .or_else(|| {
                self.by_origin_msg
                    .get(thread_id)
                    .and_then(|c| self.pick_candidate(c, false))
            })
    }

    fn is_container(&self, node: &Node) -> bool {
        self.graph.is_container(node, &self.live_ids)
    }
}

// ---------------------------------------------------------------------------
// Decision & review deduplication clusters
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum DecisionKey {
    Task(String),
    Thread(String),
    Node(String),
    Inbox(String),
}

impl DecisionKey {
    fn item_id(&self) -> String {
        match self {
            Self::Task(id) => format!("decision:task:{id}"),
            Self::Thread(id) => format!("decision:thread:{id}"),
            Self::Node(id) => format!("decision:node:{id}"),
            Self::Inbox(id) => format!("decision:inbox:{id}"),
        }
    }
}

struct WaitingMsgEntry {
    node: Node,
    thread_id: String,
    since_ms: Option<i64>,
    wait_sig: String,
}

struct InboxEntry {
    node: Node,
    kind: String,
    thread_id: Option<String>,
    since_ms: i64,
    wait_sig: String,
}

#[derive(Default)]
struct DecisionCluster {
    task: Option<(Node, WaitSummary)>,
    inbox: Vec<InboxEntry>,
    messages: Vec<WaitingMsgEntry>,
    other: Option<(Node, WaitSummary)>,
}

#[derive(Default)]
struct ReviewCluster {
    task: Option<(Node, WaitSummary)>,
    inbox: Vec<InboxEntry>,
}

fn inbox_kind_of(body: &Value) -> &str {
    non_empty_str(body, "inbox_kind")
        .or_else(|| non_empty_str(body, "kind"))
        .unwrap_or("unknown")
}

fn inbox_since_ms(node: &Node, ws: &WaitSummary) -> i64 {
    let mut best = None;
    for k in ["created_at_ms", "requested_at_ms", "created_at"] {
        fold_min_ts(&mut best, pos_i64(&node.body, k));
    }
    fold_min_ts(&mut best, ws.viewer_since_ms);
    best.unwrap_or(node.updated_at)
}

fn inbox_addressed_to_other(body: &Value, viewer: &BriefViewer) -> bool {
    for key in ["decider", "recipient", "target_principal"] {
        if let Some(raw) = non_empty_str(body, key) {
            if raw.starts_with("human:") && !viewer.matches_principal(raw) {
                return true;
            }
            if raw.starts_with("agent:")
                || (raw.starts_with("role:") && !raw.eq_ignore_ascii_case("role:human"))
            {
                return true;
            }
        }
    }
    false
}

fn inbox_accepts_option(ie: &InboxEntry, opt: &str) -> bool {
    if ie.kind.eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST) {
        return InboxNode::from_node_compat(&ie.node)
            .is_ok_and(|inb| validate_decision_answer(&inb, opt).is_ok());
    }
    if let Some(arr) = ie.node.body.pointer("/input_schema/enum").and_then(Value::as_array) {
        if !arr.is_empty() {
            return arr.iter().any(|v| v.as_str().map(str::trim) == Some(opt));
        }
    }
    true
}

fn build_decision_item(
    key: &DecisionKey,
    mut cl: DecisionCluster,
    unblocks: &BTreeMap<String, usize>,
    task_thread_roots: &BTreeMap<String, Node>,
    now_ms: i64,
) -> DecideItem {
    cl.inbox.sort_by(|a, b| a.node.id.cmp(&b.node.id));
    cl.messages.sort_by(|a, b| a.node.id.cmp(&b.node.id));
    let id = key.item_id();

    let mut options = Vec::new();
    let mut default_option: Option<String> = None;
    let mut rev_parts = vec![id.clone()];
    let mut since: Option<i64> = None;
    let mut prio: Option<u8> = None;
    let mut message_ids = Vec::new();

    if let Some((ref t, ref ws)) = cl.task {
        rev_parts.push(format!("t:{}:{}:{}", t.id, t.version, ws.sig));
        prio = Some(priority_of(t, 2));
        if let Some(dec) = t.body.get("decision").filter(|v| v.is_object()) {
            extract_options_into(&mut options, dec.get("options"));
            extract_options_into(&mut options, dec.get("choices"));
            default_option = non_empty_str(dec, "recommendation")
                .or_else(|| non_empty_str(dec, "default"))
                .map(str::to_string);
            fold_min_ts(&mut since, pos_i64(dec, "requested_at_ms"));
        }
        fold_min_ts(&mut since, ws.viewer_since_ms);
        if since.is_none() {
            fold_min_ts(&mut since, Some(last_progress_ms_of(t)));
        }
    }

    for ie in &cl.inbox {
        rev_parts.push(format!("i:{}:{}:{}", ie.node.id, ie.node.version, ie.wait_sig));
        let ip = priority_of(&ie.node, 2);
        prio = Some(prio.map_or(ip, |cur| cur.min(ip)));
        extract_options_into(&mut options, ie.node.body.get("options"));
        extract_options_into(&mut options, ie.node.body.get("choices"));
        extract_options_into(&mut options, ie.node.body.pointer("/input_schema/enum"));
        if default_option.is_none() {
            default_option = non_empty_str(&ie.node.body, "recommendation")
                .or_else(|| non_empty_str(&ie.node.body, "default"))
                .or_else(|| {
                    ie.node
                        .body
                        .pointer("/input_schema/default")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .map(str::to_string);
        }
        fold_min_ts(&mut since, Some(ie.since_ms));
    }

    for me in &cl.messages {
        rev_parts.push(format!("m:{}:{}:{}", me.node.id, me.node.version, me.wait_sig));
        push_unique(&mut message_ids, me.node.id.clone());
        fold_min_ts(&mut since, me.since_ms);
        fold_min_ts(&mut since, pos_i64(&me.node.body, "created_at"));
    }

    if let Some((ref o, ref ws)) = cl.other {
        rev_parts.push(format!("n:{}:{}:{}", o.id, o.version, ws.sig));
        let op = priority_of(o, 2);
        prio = Some(prio.map_or(op, |cur| cur.min(op)));
        fold_min_ts(&mut since, ws.viewer_since_ms);
        fold_min_ts(&mut since, Some(o.updated_at));
    }

    let rev_refs: Vec<&str> = rev_parts.iter().map(String::as_str).collect();
    let revision = compute_revision(&rev_refs);
    let since_ms = since.unwrap_or(now_ms);
    let age_ms = now_ms.saturating_sub(since_ms).max(0);
    let primary_inbox = cl.inbox.first();
    let latest_msg = cl.messages.iter().max_by_key(|m| (m.node.updated_at, m.node.id.as_str()));
    // Pick `(thread_id, channel)` as a matched pair so replies land on the waiting
    // human-facing thread (clearing both message and task waits) and never pair a
    // task's internal activity channel onto a different origin thread.
    let (thread_id, channel) = if let Some(me) = latest_msg {
        (Some(me.thread_id.clone()), node_channel_name(&me.node))
    } else if let Some(ie) = cl.inbox.iter().find(|ie| ie.thread_id.is_some()) {
        (ie.thread_id.clone(), node_channel_name(&ie.node))
    } else if let Some((ref t, _)) = cl.task {
        let live_root = task_thread_id(t)
            .and_then(|raw| strip_node_ref(&raw))
            .and_then(|tid| task_thread_roots.get(&tid))
            .filter(|n| !n.deleted);
        match live_root {
            Some(root) => (
                Some(root.id.clone()),
                Some(node_channel_name(root).unwrap_or_else(|| "main".to_string())),
            ),
            None => (None, node_channel_name(t)),
        }
    } else if let Some(ie) = primary_inbox {
        (None, node_channel_name(&ie.node))
    } else if let Some((ref o, _)) = cl.other {
        (None, node_channel_name(o))
    } else {
        (None, None)
    };
    let msg_text = latest_msg.and_then(|m| {
        non_empty_str(&m.node.body, "body").or_else(|| non_empty_str(&m.node.body, "text"))
    });

    let summary_raw = cl
        .task
        .as_ref()
        .and_then(|(t, _)| {
            let dec = t.body.get("decision").filter(|v| v.is_object())?;
            non_empty_str(dec, "question").or_else(|| non_empty_str(dec, "why_blocked"))
        })
        .or_else(|| {
            primary_inbox.and_then(|ie| {
                non_empty_str(&ie.node.body, "prompt")
                    .or_else(|| non_empty_str(&ie.node.body, "summary"))
                    .or_else(|| non_empty_str(&ie.node.body, "reason"))
            })
        })
        .or(msg_text)
        .or_else(|| cl.task.as_ref().and_then(|(_, ws)| ws.viewer_reason.as_deref()))
        .or_else(|| {
            cl.other.as_ref().and_then(|(o, ws)| {
                ws.viewer_reason
                    .as_deref()
                    .or_else(|| non_empty_str(&o.body, "summary"))
                    .or_else(|| non_empty_str(&o.body, "body"))
                    .or_else(|| non_empty_str(&o.body, "title"))
            })
        })
        .or_else(|| cl.task.as_ref().and_then(|(t, _)| non_empty_str(&t.body, "title")))
        .unwrap_or("Awaiting your decision");
    let summary = snippet_line(summary_raw, 200);

    let title_raw = cl
        .task
        .as_ref()
        .and_then(|(t, _)| non_empty_str(&t.body, "title"))
        .or_else(|| primary_inbox.and_then(|ie| non_empty_str(&ie.node.body, "title")))
        .or_else(|| cl.other.as_ref().and_then(|(o, _)| non_empty_str(&o.body, "title")))
        .or(msg_text)
        .unwrap_or(&summary);
    let title = snippet_line(title_raw, 120);

    let task_id = cl.task.as_ref().map(|(t, _)| t.id.clone());
    let inbox_id = primary_inbox.map(|ie| ie.node.id.clone());
    let other_id = cl.other.as_ref().map(|(o, _)| o.id.clone());
    let blocks_count = task_id.as_ref().and_then(|tid| unblocks.get(tid)).copied().unwrap_or(0);

    let reply_target = if let Some(ref th) = thread_id {
        Some(BriefReplyTarget {
            method: "POST",
            path: "/api/reply".into(),
            field: "body",
            thread_id: Some(th.clone()),
            node_id: task_id.clone().or_else(|| other_id.clone()),
            channel: channel.clone(),
            source_view: Some("brief"),
        })
    } else if let Some(ref tid) = task_id {
        Some(BriefReplyTarget {
            method: "PATCH",
            path: format!("/api/tasks/{}", percent_encode_component(tid)),
            field: "reply",
            thread_id: None,
            node_id: Some(tid.clone()),
            channel: channel.clone(),
            source_view: Some("brief"),
        })
    } else if let Some(ref iid) = inbox_id {
        Some(BriefReplyTarget {
            method: "POST",
            path: format!("/api/inbox/{}/respond", percent_encode_component(iid)),
            field: "text",
            thread_id: None,
            node_id: Some(iid.clone()),
            channel: channel.clone(),
            source_view: None,
        })
    } else {
        other_id.as_ref().map(|nid| BriefReplyTarget {
            method: "POST",
            path: format!("/api/nodes/{}/reply", percent_encode_component(nid)),
            field: "body",
            thread_id: None,
            node_id: Some(nid.clone()),
            channel: channel.clone(),
            source_view: None,
        })
    };

    let mut actions = Vec::new();
    let task_open_dec = cl
        .task
        .as_ref()
        .filter(|(t, _)| t.body.get("decision").is_some_and(Value::is_object));
    if !options.is_empty() && (task_open_dec.is_some() || primary_inbox.is_some()) {
        for opt in &options {
            if actions.len() >= MAX_INLINE_OPTIONS {
                break;
            }
            let i = actions.len();
            let is_primary = default_option.as_deref().map_or(i == 0, |d| d == opt);
            let (path, body) = if let Some((t, _)) = task_open_dec {
                let bound_iid = t
                    .body
                    .pointer("/decision/inbox_id")
                    .and_then(Value::as_str)
                    .and_then(strip_node_ref);
                let bound_ie = bound_iid
                    .as_deref()
                    .and_then(|bid| cl.inbox.iter().find(|ie| ie.node.id == bid));
                if bound_ie.is_some_and(|ie| !inbox_accepts_option(ie, opt)) {
                    continue;
                }
                let mut m = Map::new();
                m.insert("action".into(), json!("resolve"));
                m.insert("answer".into(), json!(opt));
                m.insert("expected_version".into(), json!(t.version));
                if let Some(did) = t.body.pointer("/decision/id").and_then(Value::as_str) {
                    m.insert("decision_id".into(), json!(did));
                }
                if let Some(ie) = bound_ie.or(primary_inbox) {
                    if inbox_accepts_option(ie, opt) {
                        m.insert("inbox_id".into(), json!(ie.node.id));
                    }
                }
                (format!("/api/tasks/{}/decide", percent_encode_component(&t.id)), Value::Object(m))
            } else if let Some(ie) = primary_inbox {
                if !inbox_accepts_option(ie, opt) {
                    continue;
                }
                let field = if ie.kind.eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST) {
                    "answer"
                } else {
                    "value"
                };
                let mut m = Map::new();
                m.insert(field.into(), json!(opt));
                m.insert("expected_version".into(), json!(ie.node.version));
                (
                    format!("/api/inbox/{}/respond", percent_encode_component(&ie.node.id)),
                    Value::Object(m),
                )
            } else {
                continue;
            };
            actions.push(action_btn(
                format!("option:{i}"),
                snippet_line(opt, 40),
                DoorClass::TwoWay,
                "POST",
                path,
                Some(body),
                is_primary,
            ));
        }
    }
    if let Some(ref rt) = reply_target {
        let mut btn = action_btn(
            "reply",
            "Reply",
            DoorClass::TwoWay,
            rt.method,
            rt.path.clone(),
            None,
            actions.is_empty(),
        );
        btn.requires_input = true;
        actions.push(btn);
    }
    if let Some((ref o, ref ws)) = cl.other {
        if !ws.viewer_targets.is_empty() {
            actions.push(action_btn(
                "clear_wait",
                "Clear wait",
                DoorClass::TwoWay,
                "POST",
                format!("/api/nodes/{}/waiting", percent_encode_component(&o.id)),
                Some(json!({ "remove": ws.viewer_targets, "expected_version": o.version })),
                false,
            ));
        }
    }
    append_overlay_actions(&mut actions, &id, &revision, true);

    let route = task_id
        .as_deref()
        .map(task_route)
        .or_else(|| thread_id.as_deref().map(thread_route))
        .unwrap_or_else(|| "/?view=chat".into());
    let source = if cl.task.is_some() {
        "tasks"
    } else if !cl.inbox.is_empty() {
        "inbox"
    } else {
        "swarm"
    };
    let mut detail = Map::new();
    if let Some((ref t, _)) = cl.task {
        detail.insert("task_status".into(), json!(status_of_node(t).as_str()));
        detail.insert("task_version".into(), json!(t.version));
        if let Some(dec) = t.body.get("decision").filter(|v| v.is_object()) {
            detail.insert("decision".into(), dec.clone());
        }
    }
    if let Some(ie) = primary_inbox {
        detail.insert("inbox".into(), summarize_inbox_node(&ie.node));
    }
    if let Some(txt) = msg_text {
        detail.insert("latest_message".into(), json!(snippet_chars(txt, 600)));
    }
    DecideItem {
        id,
        revision,
        kind: DecideKind::Decision,
        source,
        priority: prio.unwrap_or(2),
        blocks_count,
        since_ms,
        age_ms,
        title,
        summary,
        options,
        default_option,
        route,
        links: BriefLinks {
            task_id,
            thread_id,
            inbox_id,
            message_ids,
            node_id: other_id,
            channel,
            ..BriefLinks::default()
        },
        reply_target,
        actions,
        detail: Value::Object(detail),
    }
}

fn build_review_item(
    id: String,
    mut cl: ReviewCluster,
    unblocks: &BTreeMap<String, usize>,
    now_ms: i64,
) -> DecideItem {
    cl.inbox.sort_by(|a, b| a.node.id.cmp(&b.node.id));
    let mut rev_parts = vec![id.clone()];
    let mut since = None;
    let mut prio = None;
    if let Some((ref t, ref ws)) = cl.task {
        rev_parts.push(format!("t:{}:{}:{}", t.id, t.version, ws.sig));
        prio = Some(priority_of(t, 2));
        fold_min_ts(&mut since, ws.viewer_since_ms);
        fold_min_ts(&mut since, Some(last_progress_ms_of(t)));
    }
    for ie in &cl.inbox {
        rev_parts.push(format!("i:{}:{}:{}", ie.node.id, ie.node.version, ie.wait_sig));
        let ip = priority_of(&ie.node, 2);
        prio = Some(prio.map_or(ip, |cur| cur.min(ip)));
        fold_min_ts(&mut since, Some(ie.since_ms));
    }
    let rev_refs: Vec<&str> = rev_parts.iter().map(String::as_str).collect();
    let revision = compute_revision(&rev_refs);
    let since_ms = since.unwrap_or(now_ms);
    let primary_inbox = cl.inbox.first();
    let change_ref = cl
        .task
        .as_ref()
        .and_then(|(t, _)| project_task_change(t, None, 0))
        .and_then(|c| c.pending_change.or(c.submitted_change));
    let title = cl
        .task
        .as_ref()
        .and_then(|(t, _)| non_empty_str(&t.body, "title"))
        .or_else(|| primary_inbox.and_then(|ie| non_empty_str(&ie.node.body, "title")))
        .map(|s| snippet_line(s, 120))
        .unwrap_or_else(|| "Review requested".into());
    let summary = primary_inbox
        .and_then(|ie| {
            non_empty_str(&ie.node.body, "prompt").or_else(|| non_empty_str(&ie.node.body, "summary"))
        })
        .map(|s| snippet_line(s, 200))
        .or_else(|| change_ref.as_ref().map(|c| format!("Review requested on {c}")))
        .unwrap_or_else(|| "Awaiting your review verdict".into());
    let task_id = cl.task.as_ref().map(|(t, _)| t.id.clone());
    let inbox_id = primary_inbox.map(|ie| ie.node.id.clone());
    let thread_id = cl
        .task
        .as_ref()
        .and_then(|(t, _)| non_empty_str(&t.body, "thread_id").and_then(strip_node_ref))
        .or_else(|| primary_inbox.and_then(|ie| ie.thread_id.clone()));
    let (respond_method, respond_path, expected_ver) = if let Some((ref t, _)) = cl.task {
        ("PATCH", format!("/api/tasks/{}", percent_encode_component(&t.id)), Some(t.version))
    } else {
        let iid = inbox_id.as_deref().unwrap_or("");
        ("POST", format!("/api/inbox/{}/respond", percent_encode_component(iid)), None)
    };
    let verdict_body = |verdict: &str| {
        let mut m = Map::new();
        m.insert("verdict".into(), json!(verdict));
        if let Some(v) = expected_ver {
            m.insert("expected_version".into(), json!(v));
        }
        Value::Object(m)
    };
    let mut req_changes = action_btn(
        "request_changes",
        "Request changes",
        DoorClass::TwoWay,
        respond_method,
        respond_path.clone(),
        Some(verdict_body("changes")),
        false,
    );
    req_changes.requires_input = true;
    let mut actions = vec![
        action_btn(
            "approve",
            "Approve",
            DoorClass::TwoWay,
            respond_method,
            respond_path,
            Some(verdict_body("approve")),
            true,
        ),
        req_changes,
    ];
    append_overlay_actions(&mut actions, &id, &revision, true);
    let route = task_id
        .as_deref()
        .map(task_route)
        .or_else(|| thread_id.as_deref().map(thread_route))
        .unwrap_or_else(|| "/?view=chat".into());
    let blocks_count = task_id.as_ref().and_then(|tid| unblocks.get(tid)).copied().unwrap_or(0);
    let mut detail = Map::new();
    if let Some(ref c) = change_ref {
        detail.insert("change_ref".into(), json!(c));
    }
    if let Some(ie) = primary_inbox {
        detail.insert("inbox".into(), summarize_inbox_node(&ie.node));
    }
    DecideItem {
        id,
        revision,
        kind: DecideKind::Review,
        source: if cl.task.is_some() { "tasks" } else { "inbox" },
        priority: prio.unwrap_or(2),
        blocks_count,
        since_ms,
        age_ms: now_ms.saturating_sub(since_ms).max(0),
        title,
        summary,
        options: Vec::new(),
        default_option: None,
        route,
        links: BriefLinks {
            task_id,
            thread_id,
            inbox_id,
            change_ref,
            ..BriefLinks::default()
        },
        reply_target: None,
        actions,
        detail: Value::Object(detail),
    }
}

fn build_approval_inbox_item(
    node: &Node,
    kind: &str,
    ws: &WaitSummary,
    summary_json: Value,
    tasks_enabled: bool,
    now_ms: i64,
) -> DecideItem {
    let id = format!("approval:inbox:{}", node.id);
    let ver_s = node.version.to_string();
    let revision = compute_revision(&["approval:inbox", &node.id, &ver_s, kind, &ws.sig]);
    let since_ms = inbox_since_ms(node, ws);
    let path = format!("/api/inbox/{}/respond", percent_encode_component(&node.id));
    let task_id = tasks_enabled
        .then(|| non_empty_str(&summary_json, "task_id").map(str::to_string))
        .flatten();
    let thread_id = non_empty_str(&node.body, "thread_id").and_then(strip_node_ref);
    let (title, summary, mut actions) =
        if kind.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST) {
            let subj = non_empty_str(&summary_json, "domain")
                .or_else(|| non_empty_str(&summary_json, "target"))
                .or_else(|| non_empty_str(&summary_json, "tool"))
                .or_else(|| non_empty_str(&summary_json, "scope"))
                .unwrap_or("tool");
            let label = if non_empty_str(&summary_json, "action") == Some("net") {
                "Network access"
            } else {
                "Tool access"
            };
            let title = non_empty_str(&node.body, "title")
                .map(|s| snippet_line(s, 120))
                .unwrap_or_else(|| snippet_line(&format!("{label}: {subj}"), 120));
            let reason = non_empty_str(&node.body, "reason")
                .or_else(|| non_empty_str(&node.body, "prompt"))
                .unwrap_or("Temporary access requested");
            let mut allow_sess = action_btn(
                "allow_session",
                "Allow session",
                DoorClass::OneWay,
                "POST",
                path.clone(),
                Some(json!({ "decision": "allow_session", "expected_version": node.version })),
                false,
            );
            allow_sess.confirm = Some(BriefConfirm {
                title: format!("Allow session access to {subj}?"),
                message: snippet_line(reason, 200),
                confirm_label: "Allow session".into(),
            });
            let acts = vec![
                action_btn(
                    "allow_once",
                    "Allow 1x",
                    DoorClass::TwoWay,
                    "POST",
                    path.clone(),
                    Some(json!({ "decision": "allow_once", "expected_version": node.version })),
                    true,
                ),
                allow_sess,
                action_btn(
                    "deny",
                    "Deny",
                    DoorClass::TwoWay,
                    "POST",
                    path,
                    Some(json!({ "decision": "deny", "expected_version": node.version })),
                    false,
                ),
            ];
            (title, snippet_line(reason, 200), acts)
        } else {
            let scope = non_empty_str(&node.body, "scope").unwrap_or("elevation");
            let title = non_empty_str(&node.body, "title")
                .map(|s| snippet_line(s, 120))
                .unwrap_or_else(|| snippet_line(&format!("Elevation request: {scope}"), 120));
            let reason = non_empty_str(&node.body, "reason")
                .or_else(|| non_empty_str(&node.body, "prompt"))
                .unwrap_or("Elevated scope requested");
            let mut approve = action_btn(
                "approve",
                "Approve",
                DoorClass::OneWay,
                "POST",
                path.clone(),
                Some(json!({ "decision": "approve", "expected_version": node.version })),
                true,
            );
            approve.confirm = Some(BriefConfirm {
                title: format!("Approve '{scope}' elevation?"),
                message: snippet_line(reason, 200),
                confirm_label: "Approve".into(),
            });
            let acts = vec![
                approve,
                action_btn(
                    "deny",
                    "Deny",
                    DoorClass::TwoWay,
                    "POST",
                    path,
                    Some(json!({ "decision": "deny", "expected_version": node.version })),
                    false,
                ),
            ];
            (title, snippet_line(reason, 200), acts)
        };
    append_overlay_actions(&mut actions, &id, &revision, true);
    let route = task_id
        .as_deref()
        .map(task_route)
        .or_else(|| thread_id.as_deref().map(thread_route))
        .unwrap_or_else(|| "/?view=chat".into());
    DecideItem {
        id,
        revision,
        kind: DecideKind::Approval,
        source: "inbox",
        priority: priority_of(node, 1),
        blocks_count: 0,
        since_ms,
        age_ms: now_ms.saturating_sub(since_ms).max(0),
        title,
        summary,
        options: Vec::new(),
        default_option: None,
        route,
        links: BriefLinks {
            task_id,
            thread_id,
            inbox_id: Some(node.id.clone()),
            ..BriefLinks::default()
        },
        reply_target: None,
        actions,
        detail: summary_json,
    }
}

// ---------------------------------------------------------------------------
// True-stop task, lane, triage, health, views, diff, quota & narrative
// ---------------------------------------------------------------------------

fn has_terminal_done_resolution(node: &Node) -> bool {
    non_empty_str(&node.body, "resolution")
        .and_then(TaskResolution::parse)
        .is_some_and(TaskResolution::is_terminal_done)
}

fn classify_true_stop_task(
    node: &Node,
    status: TaskStatus,
    ws: &WaitSummary,
    has_unresolved_dep: bool,
    parked_map: &HashMap<String, Option<i64>>,
    now_ms: i64,
    next_expiry_ms: &mut Option<i64>,
) -> Option<(&'static str, String, bool)> {
    let circuit_open = has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true);
    let dispatch_parked = is_task_actively_dispatch_parked(node, parked_map);
    let explicit_park = has_explicit_park_marker(&node.tags, &node.body);
    let max_fail = DEFAULT_MAX_CONSECUTIVE_FAILURES.max(1);
    let submit_max_fail = MERGE_TRAIN_ERROR_THRESHOLD.max(max_fail);
    let consec = u32_field(&node.body, "consecutive_failures");
    let submit_fail = u32_field(&node.body, "submit_consecutive_failures");
    let canary_fail = u32_field(&node.body, "canary_failures");
    let submit_retry_at = pos_i64(&node.body, "submit_next_retry_at_ms");
    let submit_retrying =
        status == TaskStatus::Approved && submit_retry_at.is_some_and(|ts| ts > now_ms);
    if submit_retrying && submit_fail >= submit_max_fail {
        record_future_expiry(next_expiry_ms, submit_retry_at, now_ms);
    }
    let submit_capped = submit_fail >= submit_max_fail && !submit_retrying;
    let dispatch_attempts = u32_field(&node.body, "dispatch_attempts");
    let max_attempts = node.body.get("max_attempts").and_then(Value::as_u64).filter(|&m| m > 0);
    let attempts_capped = max_attempts.is_some_and(|m| u64::from(dispatch_attempts) >= m);
    let retry_capped =
        consec >= max_fail || submit_capped || canary_fail >= max_fail || attempts_capped;
    let reason_text = non_empty_str(&node.body, "blocked_reason")
        .or_else(|| non_empty_str(&node.body, "parked_reason"));

    if circuit_open {
        return Some((
            "circuit_open",
            reason_text.unwrap_or("Circuit breaker open; retries halted").to_string(),
            true,
        ));
    }
    if retry_capped {
        let peak = consec.max(submit_fail).max(canary_fail);
        let msg = reason_text.map_or_else(
            || {
                if attempts_capped && consec < max_fail && !submit_capped && canary_fail < max_fail {
                    let cap = max_attempts.unwrap_or(u64::from(dispatch_attempts));
                    format!("Retries exhausted ({dispatch_attempts}/{cap} dispatch attempts)")
                } else {
                    format!("Retries exhausted ({peak} consecutive failures)")
                }
            },
            str::to_string,
        );
        return Some(("retry_capped", msg, explicit_park || dispatch_parked));
    }
    if dispatch_parked || explicit_park {
        return Some((
            "parked",
            reason_text.unwrap_or("Task parked; automation halted").to_string(),
            true,
        ));
    }
    if status == TaskStatus::Blocked {
        match blocked_kind_of(node) {
            Some(BlockedKind::External) => {
                return Some((
                    "external_blocker",
                    reason_text.unwrap_or("Blocked on external dependency").to_string(),
                    false,
                ));
            }
            Some(BlockedKind::Owner) if !ws.has_autonomous_wait => {
                return Some((
                    "owner_blocker",
                    reason_text.unwrap_or("Blocked awaiting owner action").to_string(),
                    false,
                ));
            }
            Some(BlockedKind::Owner) => return None,
            Some(BlockedKind::Parked) => {
                return Some((
                    "parked",
                    reason_text.unwrap_or("Task parked; automation halted").to_string(),
                    true,
                ));
            }
            Some(BlockedKind::Dependency) => return None,
            None if !has_unresolved_dep
                && !ws.has_autonomous_wait
                && (ws.has_external_wait || reason_text.is_some()) =>
            {
                return Some((
                    "blocked",
                    reason_text.unwrap_or("Blocked on external wait").to_string(),
                    false,
                ));
            }
            None => return None,
        }
    }
    None
}

#[path = "collectors.rs"]
mod collectors;
use collectors::{
    collect_diff, collect_flywheel_triage_and_health, collect_lane_stops, collect_quota,
    collect_resolved_threads, collect_shipped_tasks_and_goals, collect_staged_views,
    enabled_view_links, select_narrative, DiffOut,
};
#[cfg(test)]
pub(super) use collectors::validate_brief_note;
#[cfg(test)]
pub(super) fn wait_sig_for_test(
    node_id: &str,
    waits: &[WaitTargetView],
    viewer: &BriefViewer,
    hints: &RecentTaskEventHints,
) -> String {
    summarize_waits(node_id, waits, viewer, hints).sig
}

// ---------------------------------------------------------------------------
// Top-level projection entry point
// ---------------------------------------------------------------------------

pub(super) fn project_brief(inp: BriefProjectInput<'_>) -> Result<(BriefResponse, bool), ApiErr> {
    let mut cacheable = true;
    let mut next_expiry_ms = None;
    let wm = inp.state.watermark_view(inp.now_ms);
    record_future_expiry(&mut next_expiry_ms, inp.state.next_snooze_expiry_ms(inp.now_ms), inp.now_ms);

    let waits_snap = if inp.plugins.swarm {
        match list_active_waits(inp.store) {
            Ok(s) => Some(s),
            Err(_) => {
                cacheable = false;
                None
            }
        }
    } else {
        None
    };
    let mut waits_by_node: HashMap<String, Vec<WaitTargetView>> = HashMap::new();
    let mut msg_wait_items: Vec<&ActiveWaitNode> = Vec::new();
    let mut other_wait_ids = Vec::new();
    let mut active_viewer_wait_nodes = BTreeSet::new();
    if let Some(ref snap) = waits_snap {
        for item in &snap.items {
            if item.waiting_on.iter().any(|w| inp.viewer.matches_wait(w)) {
                active_viewer_wait_nodes.insert(item.node_id.clone());
                match item.kind {
                    ActiveWaitNodeKind::Message => msg_wait_items.push(item),
                    ActiveWaitNodeKind::Other => other_wait_ids.push(item.node_id.clone()),
                    _ => {}
                }
            }
            waits_by_node.insert(item.node_id.clone(), item.waiting_on.clone());
        }
    }
    let hints = scan_recent_task_event_hints(
        inp.store,
        RECENT_EVENT_TAIL,
        EVENT_WAIT_OPENED,
        REVIEW_REQUESTED_EVENT,
        EVENT_BATCH_PEELED,
    );
    let live = if inp.plugins.swarm {
        load_live_actors(inp.cfg, inp.store, inp.now_ms, &mut next_expiry_ms, &mut cacheable)
    } else {
        LiveActors::default()
    };
    let tidx = if inp.plugins.tasks {
        TaskIndex::load(
            inp.store,
            inp.viewer,
            waits_snap.as_ref(),
            &waits_by_node,
            inp.summary_only,
            inp.now_ms,
            &mut next_expiry_ms,
        )?
    } else {
        TaskIndex::default()
    };
    let lane = if inp.plugins.tasks || inp.plugins.flywheel {
        match read_lane_state_summary(inp.store, inp.plugins.flywheel) {
            Ok(l) => l,
            Err(_) => {
                cacheable = false;
                LaneStateSummary::default()
            }
        }
    } else {
        LaneStateSummary::default()
    };

    let mut raw_decide = Vec::new();
    let mut dec_clusters: BTreeMap<DecisionKey, DecisionCluster> = BTreeMap::new();
    let mut rev_clusters: BTreeMap<String, ReviewCluster> = BTreeMap::new();
    let mut tasks_with_aod = BTreeSet::new();
    let mut active_wait_threads = BTreeSet::new();

    // 1. Fetch waiting messages & generic waiting nodes.
    let mut wait_fetch_ids: Vec<String> =
        msg_wait_items.iter().map(|i| i.node_id.clone()).collect();
    wait_fetch_ids.extend(other_wait_ids.iter().cloned());
    let wait_nodes = if wait_fetch_ids.is_empty() {
        BTreeMap::new()
    } else {
        snapshot_nodes_map(inp.store, &wait_fetch_ids).map_err(internal_err)?
    };
    let mut msg_thread_by_id: HashMap<String, String> = HashMap::new();
    for item in &msg_wait_items {
        let Some(mn) = wait_nodes.get(&item.node_id).filter(|n| !n.deleted) else { continue };
        record_future_expiry(&mut next_expiry_ms, deferred_until_ms_of(mn), inp.now_ms);
        if is_snoozed(mn, None, inp.now_ms) {
            continue;
        }
        let ws = summarize_waits(&mn.id, &item.waiting_on, inp.viewer, &hints);
        let th = item
            .thread_id
            .as_deref()
            .and_then(strip_node_ref)
            .or_else(|| non_empty_str(&mn.body, "thread_id").and_then(strip_node_ref))
            .unwrap_or_else(|| mn.id.clone());
        active_wait_threads.insert(th.clone());
        msg_thread_by_id.insert(mn.id.clone(), th.clone());
        let linked_task = if inp.plugins.tasks {
            non_empty_str(&mn.body, "node_id")
                .and_then(strip_node_ref)
                .filter(|id| tidx.active.contains_key(id))
                .or_else(|| {
                    tidx.by_origin_msg.get(&mn.id).and_then(|c| tidx.pick_candidate(c, true))
                })
                .or_else(|| {
                    (!is_isolated_branch_node(mn))
                        .then(|| tidx.resolve_for_thread(&th))
                        .flatten()
                })
        } else {
            None
        };
        let key = linked_task.map_or_else(|| DecisionKey::Thread(th.clone()), DecisionKey::Task);
        dec_clusters.entry(key).or_default().messages.push(WaitingMsgEntry {
            node: mn.clone(),
            thread_id: th,
            since_ms: ws.viewer_since_ms,
            wait_sig: ws.sig,
        });
    }
    let mut other_waiting_set = BTreeSet::new();
    for oid in &other_wait_ids {
        let Some(on) = wait_nodes.get(oid).filter(|n| !n.deleted) else { continue };
        if on.has_tag(INBOX_NODE_KIND)
            || has_tag(&on.tags, TAG_TASK)
            || on.has_tag(DIFF_REVIEW_TAG)
            || on.has_tag(DIFF_COMMENT_TAG)
            || on.has_tag(BINDING_TAG)
            || on.has_tag(VIEW_CLASS_TAG)
            || on.has_tag(BRIEF_NOTE_NODE_KIND)
        {
            continue;
        }
        if status_of(&on.tags, &on.body).as_deref().is_some_and(is_terminal_wait_status) {
            continue;
        }
        record_future_expiry(&mut next_expiry_ms, deferred_until_ms_of(on), inp.now_ms);
        if is_snoozed(on, None, inp.now_ms) {
            continue;
        }
        let ws = summarize_waits(&on.id, &waits_for_node(on, &waits_by_node), inp.viewer, &hints);
        other_waiting_set.insert(on.id.clone());
        dec_clusters.entry(DecisionKey::Node(on.id.clone())).or_default().other =
            Some((on.clone(), ws));
    }

    // 2. Pending inbox items (5 canonical kinds).
    if inp.viewer.is_human {
        let exclude_tags = InboxItemStatus::ALL_STATUS_TAGS
            .iter()
            .copied()
            .filter(|t| *t != "status:pending")
            .map(str::to_string)
            .collect();
        let inbox_nodes = inp
            .store
            .node_query(NodeQuery {
                tags: vec![INBOX_NODE_KIND.into()],
                exclude_tags,
                limit: Some(MAX_SCAN_NODES),
                ..Default::default()
            })
            .map_err(internal_err)?;
        let mut aod_resolver = InboxTaskResolver::default();
        if inp.plugins.tasks {
            for t in tidx.active.values() {
                aod_resolver.seed_task(t);
            }
        }
        for n in inbox_nodes {
            if n.deleted
                || has_tag(&n.tags, TAG_TASK)
                || !inbox_item_status(&n.body)
                    .eq_ignore_ascii_case(InboxItemStatus::Pending.as_str())
                || n.tags.iter().any(|t| t.starts_with("status:") && t != "status:pending")
            {
                continue;
            }
            record_future_expiry(&mut next_expiry_ms, deferred_until_ms_of(&n), inp.now_ms);
            if is_snoozed(&n, None, inp.now_ms) || inbox_addressed_to_other(&n.body, inp.viewer) {
                continue;
            }
            let ws = summarize_waits(&n.id, &waits_for_node(&n, &waits_by_node), inp.viewer, &hints);
            if !ws.has_viewer_wait && (ws.has_other_human_wait || ws.has_autonomous_wait) {
                continue;
            }
            let kind = inbox_kind_of(&n.body).to_ascii_lowercase();
            if kind == INBOX_KIND_TOOL_ACCESS_REQUEST {
                let sj = summarize_tool_access_node(inp.store, &n, &mut aod_resolver);
                if let Some(tid) = non_empty_str(&sj, "task_id") {
                    tasks_with_aod.insert(tid.to_string());
                }
                raw_decide.push(build_approval_inbox_item(
                    &n,
                    &kind,
                    &ws,
                    sj,
                    inp.plugins.tasks,
                    inp.now_ms,
                ));
                continue;
            }
            if kind == INBOX_KIND_ELEVATION_REQUEST {
                let sj = summarize_inbox_node(&n);
                raw_decide.push(build_approval_inbox_item(
                    &n,
                    &kind,
                    &ws,
                    sj,
                    inp.plugins.tasks,
                    inp.now_ms,
                ));
                continue;
            }
            let is_dec = kind == INBOX_KIND_DECISION_REQUEST || kind == INBOX_KIND_INPUT_REQUEST;
            let is_rev = kind == INBOX_KIND_REVIEW_REQUEST;
            if !is_dec && !is_rev {
                continue;
            }
            let explicit_task_id = non_empty_str(&n.body, "task_id").and_then(strip_node_ref);
            let subj = inbox_subject_handle(inp.store, &n.id)
                .ok()
                .flatten()
                .and_then(|h| strip_node_ref(&h.as_str()))
                .or_else(|| non_empty_str(&n.body, "target_ref").and_then(strip_node_ref))
                .or_else(|| explicit_task_id.clone())
                .or_else(|| non_empty_str(&n.body, "node_id").and_then(strip_node_ref));
            let th = non_empty_str(&n.body, "thread_id")
                .and_then(strip_node_ref)
                .or_else(|| subj.as_ref().and_then(|s| msg_thread_by_id.get(s)).cloned());
            let entry = InboxEntry {
                since_ms: inbox_since_ms(&n, &ws),
                wait_sig: ws.sig,
                kind,
                thread_id: th.clone(),
                node: n.clone(),
            };
            if is_rev {
                if !inp.plugins.tasks {
                    // `task_id`-bearing reviews must go through canonical `task_review`.
                    if explicit_task_id.is_some() {
                        continue;
                    }
                    rev_clusters.entry(format!("review:inbox:{}", n.id)).or_default().inbox.push(entry);
                    continue;
                }
                let direct_ref = explicit_task_id
                    .clone()
                    .or_else(|| tidx.by_inbox_id.get(&n.id).cloned())
                    .or_else(|| subj.clone());
                let task_bound = match direct_ref.as_deref() {
                    Some(id) if explicit_task_id.is_some() => Some(id),
                    Some(id) if tidx.active.contains_key(id) || tidx.done.contains_key(id) => {
                        Some(id)
                    }
                    Some(id)
                        if inp
                            .store
                            .node_get(id)
                            .ok()
                            .flatten()
                            .is_some_and(|sn| has_tag(&sn.tags, TAG_TASK)) =>
                    {
                        Some(id)
                    }
                    _ => None,
                };
                if let Some(tid) = task_bound {
                    let Some(tn) = tidx.active.get(tid) else { continue };
                    let tst = status_of_node(tn);
                    let tst_raw =
                        status_of(&tn.tags, &tn.body).unwrap_or_else(|| tst.as_str().to_string());
                    let tws = summarize_waits(
                        &tn.id,
                        &waits_for_node(tn, &waits_by_node),
                        inp.viewer,
                        &hints,
                    );
                    let already_approved = tidx
                        .aux
                        .approves_by_task
                        .get(&tn.id)
                        .is_some_and(|s| s.iter().any(|a| inp.viewer.matches_principal(a)));
                    if tst != TaskStatus::InReview
                        || tidx.is_container(tn)
                        || is_task_stopped_node(tn, &tst_raw)
                        || is_snoozed(tn, tws.latest_escalation_ms, inp.now_ms)
                        || (already_approved && !tws.has_viewer_wait)
                    {
                        continue;
                    }
                    let cl = rev_clusters.entry(format!("review:task:{tid}")).or_default();
                    cl.task.get_or_insert_with(|| (tn.clone(), tws));
                    cl.inbox.push(entry);
                } else {
                    rev_clusters
                        .entry(format!("review:inbox:{}", n.id))
                        .or_default()
                        .inbox
                        .push(entry);
                }
            } else {
                let linked_task = if inp.plugins.tasks {
                    tidx.by_inbox_id
                        .get(&n.id)
                        .cloned()
                        .or_else(|| subj.clone().filter(|s| tidx.active.contains_key(s)))
                        .or_else(|| th.as_deref().and_then(|t| tidx.resolve_for_thread(t)))
                } else {
                    None
                };
                let key = if let Some(tid) = linked_task {
                    DecisionKey::Task(tid)
                } else if let Some(t) = th {
                    DecisionKey::Thread(t)
                } else if let Some(s) = subj.filter(|s| other_waiting_set.contains(s)) {
                    DecisionKey::Node(s)
                } else {
                    DecisionKey::Inbox(n.id.clone())
                };
                dec_clusters.entry(key).or_default().inbox.push(entry);
            }
        }
    }

    // 3. Active tasks: human reviews, decisions, and true stops only.
    if inp.plugins.tasks {
        for n in tidx.active.values() {
            let st = status_of_node(n);
            let st_raw = status_of(&n.tags, &n.body).unwrap_or_else(|| st.as_str().to_string());
            let ws = summarize_waits(&n.id, &waits_for_node(n, &waits_by_node), inp.viewer, &hints);
            let dkey = DecisionKey::Task(n.id.clone());
            let has_dec_cluster = dec_clusters.contains_key(&dkey);
            if is_task_stopped_node(n, &st_raw)
                || (st == TaskStatus::Blocked && has_terminal_done_resolution(n))
                || is_snoozed(n, ws.latest_escalation_ms, inp.now_ms)
            {
                if has_dec_cluster {
                    dec_clusters.entry(dkey).or_default().task = Some((n.clone(), ws));
                }
                continue;
            }
            let is_container = tidx.is_container(n);
            let open_dec = n.body.get("decision").filter(|v| v.is_object());
            let has_open_dec = open_dec.is_some();
            let dec_for_other = open_dec.is_some_and(|d| inbox_addressed_to_other(d, inp.viewer));
            let other_human_only = ws.has_other_human_wait && !ws.has_viewer_wait;
            let viewer_reviewer = ws.viewer_review_requested
                || tidx
                    .graph
                    .review_by
                    .get(&n.id)
                    .is_some_and(|rs| rs.iter().any(|r| inp.viewer.matches_principal(r)))
                || n.body
                    .get("reviewers")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .any(|r| inp.viewer.matches_principal(r))
                    });
            let already_approved = tidx
                .aux
                .approves_by_task
                .get(&n.id)
                .is_some_and(|s| s.iter().any(|a| inp.viewer.matches_principal(a)));
            let is_review = inp.viewer.is_human
                && !is_container
                && st == TaskStatus::InReview
                && !has_open_dec
                && !other_human_only
                && viewer_reviewer
                && (!already_approved || ws.has_viewer_wait);
            let rkey = format!("review:task:{}", n.id);
            if is_review || rev_clusters.contains_key(&rkey) {
                let ws_rev =
                    summarize_waits(&n.id, &waits_for_node(n, &waits_by_node), inp.viewer, &hints);
                rev_clusters.entry(rkey).or_default().task = Some((n.clone(), ws_rev));
                if has_dec_cluster {
                    dec_clusters.entry(dkey).or_default().task = Some((n.clone(), ws));
                }
                continue;
            }

            let needs_dec = ((!is_container && st == TaskStatus::NeedsDecision) || has_open_dec)
                && !dec_for_other;
            let aod_only = tasks_with_aod.contains(&n.id)
                && !needs_dec
                && !has_open_dec
                && !has_dec_cluster
                && ws.aod_wait_only_reason;
            let legacy_wait = !ws.has_other_human_wait && is_projected_untagged_waiting_goal(n);
            let is_decision = inp.viewer.is_human
                && !aod_only
                && (has_dec_cluster
                    || ws.has_viewer_wait
                    || (needs_dec && !ws.has_other_human_wait && !ws.has_autonomous_wait)
                    || legacy_wait);
            if is_decision {
                dec_clusters.entry(dkey).or_default().task = Some((n.clone(), ws));
                continue;
            }

            if is_container
                || aod_only
                || other_human_only
                || task_has_live_worker(n, &tidx.graph, &live)
            {
                continue;
            }
            let has_unresolved_dep = tidx
                .graph
                .depends_on
                .get(&n.id)
                .is_some_and(|deps| deps.iter().any(|d| tidx.active.contains_key(d)));
            if let Some((code, msg, can_unpark)) = classify_true_stop_task(
                n,
                st,
                &ws,
                has_unresolved_dep,
                &lane.dispatch_parked_ids,
                inp.now_ms,
                &mut next_expiry_ms,
            ) {
                let id = format!("blocked:task:{}", n.id);
                let ver_s = n.version.to_string();
                let summary = snippet_line(&msg, 200);
                let revision = compute_revision(&["blocked:task", &n.id, &ver_s, code, &summary]);
                let route = task_route(&n.id);
                let mut actions = Vec::new();
                if can_unpark {
                    actions.push(action_btn(
                        "retry",
                        "Retry",
                        DoorClass::TwoWay,
                        "POST",
                        TASKS_PIPELINE_CONTROL_PATH,
                        Some(json!({
                            "action": "unpark_task",
                            "task_id": n.id,
                            "expected_version": n.version,
                        })),
                        true,
                    ));
                } else if inp.plugins.swarm {
                    actions.push(action_btn(
                        "nudge",
                        "Nudge",
                        DoorClass::TwoWay,
                        "POST",
                        format!("/api/tasks/{}/nudge", percent_encode_component(&n.id)),
                        Some(json!({})),
                        true,
                    ));
                }
                let open_primary = actions.is_empty();
                actions.push(action_btn(
                    "open",
                    "Open",
                    DoorClass::Read,
                    "GET",
                    route.clone(),
                    None,
                    open_primary,
                ));
                append_overlay_actions(&mut actions, &id, &revision, true);
                let since_ms = last_progress_ms_of(n);
                let thread_id = non_empty_str(&n.body, "thread_id").and_then(strip_node_ref);
                raw_decide.push(DecideItem {
                    id,
                    revision,
                    kind: DecideKind::Blocked,
                    source: "tasks",
                    priority: priority_of(n, 2),
                    blocks_count: tidx.unblocks.get(&n.id).copied().unwrap_or(0),
                    since_ms,
                    age_ms: inp.now_ms.saturating_sub(since_ms).max(0),
                    title: snippet_line(non_empty_str(&n.body, "title").unwrap_or(&n.id), 120),
                    summary,
                    options: Vec::new(),
                    default_option: None,
                    route,
                    links: BriefLinks {
                        task_id: Some(n.id.clone()),
                        thread_id,
                        channel: non_empty_str(&n.body, "channel").map(str::to_string),
                        ..BriefLinks::default()
                    },
                    reply_target: None,
                    actions,
                    detail: json!({
                        "task_id": n.id, "status": st.as_str(), "stop_reason": code,
                        "blocked_kind": n.body.get("blocked_kind"),
                        "consecutive_failures": u32_field(&n.body, "consecutive_failures"),
                        "submit_consecutive_failures": u32_field(&n.body, "submit_consecutive_failures"),
                        "version": n.version,
                    }),
                });
            }
        }
    }

    let task_thread_roots = if inp.summary_only {
        BTreeMap::new()
    } else {
        let root_ids: Vec<String> = dec_clusters
            .values()
            .filter(|cl| {
                cl.messages.is_empty() && cl.inbox.iter().all(|ie| ie.thread_id.is_none())
            })
            .filter_map(|cl| cl.task.as_ref())
            .filter_map(|(t, _)| task_thread_id(t).and_then(|raw| strip_node_ref(&raw)))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if root_ids.is_empty() {
            BTreeMap::new()
        } else {
            snapshot_nodes_map(inp.store, &root_ids).map_err(internal_err)?
        }
    };
    for (key, cl) in dec_clusters {
        raw_decide.push(build_decision_item(
            &key,
            cl,
            &tidx.unblocks,
            &task_thread_roots,
            inp.now_ms,
        ));
    }
    for (rid, cl) in rev_clusters {
        raw_decide.push(build_review_item(rid, cl, &tidx.unblocks, inp.now_ms));
    }

    // 4. Lanes, flywheel triage/health/incidents, views, diff, quota, shipped & narrative.
    if inp.plugins.tasks || inp.plugins.flywheel {
        collect_lane_stops(&lane, inp.plugins, inp.now_ms, &mut raw_decide);
    }
    let mut raw_heads_up = Vec::new();
    let health = if inp.plugins.flywheel {
        collect_flywheel_triage_and_health(
            &inp,
            &wm,
            &mut raw_decide,
            &mut raw_heads_up,
            &mut next_expiry_ms,
            &mut cacheable,
        )
    } else {
        None
    };
    if inp.plugins.views && inp.viewer.is_human {
        collect_staged_views(inp.store, inp.now_ms, &mut raw_decide, &mut cacheable);
    }

    let mut counts = InMotionCounts {
        agents_working: live.working_count,
        agents_online: live.online_count,
        ..InMotionCounts::default()
    };
    let mut shipped = Vec::new();
    let mut shipped_changes = BTreeSet::new();
    let goals = if inp.plugins.tasks && !inp.summary_only {
        collect_shipped_tasks_and_goals(
            inp.store,
            &tidx,
            &wm,
            &mut shipped_changes,
            &mut shipped,
            &mut counts,
        )?
    } else {
        Vec::new()
    };
    let mut raw_staged = Vec::new();
    if inp.plugins.diff {
        collect_diff(
            &inp,
            &wm,
            &waits_by_node,
            &hints,
            DiffOut {
                shipped_changes: &mut shipped_changes,
                decide: &mut raw_decide,
                shipped: &mut shipped,
                staged: &mut raw_staged,
                cacheable: &mut cacheable,
            },
        );
    }

    // 5. Apply per-viewer snooze & revision-fenced dismiss overlays, then rank.
    let (mut snoozed_count, mut dismissed_count) = (0usize, 0usize);
    let mut decide = Vec::with_capacity(raw_decide.len());
    for item in raw_decide {
        match evaluate_overlay(inp.state, &item.id, &item.revision, inp.now_ms) {
            OverlayVerdict::Visible => decide.push(item),
            OverlayVerdict::Snoozed(until) => {
                snoozed_count += 1;
                record_future_expiry(&mut next_expiry_ms, Some(until), inp.now_ms);
            }
            OverlayVerdict::Dismissed => dismissed_count += 1,
        }
    }
    let decide_count = decide.len();
    let decide_truncated = decide_count > MAX_DECIDE_ITEMS;

    if inp.summary_only {
        return Ok((
            BriefResponse {
                ok: true,
                schema_version: BRIEF_SCHEMA_VERSION,
                store_id: inp.store_id.to_string(),
                viewer_principal: inp.viewer.principal.clone(),
                now_ms: inp.now_ms,
                head_seq: inp.head_seq,
                state_version: inp.state_version,
                watermark: wm,
                plugins: inp.plugins,
                decide_count,
                decide_truncated,
                snoozed_count,
                dismissed_count,
                next_expiry_ms,
                decide: None,
                know: None,
                in_motion: None,
            },
            cacheable,
        ));
    }

    rank_decide_items(&mut decide);
    decide.truncate(MAX_DECIDE_ITEMS);

    let quota = if inp.plugins.models {
        collect_quota(
            inp.cfg,
            inp.store,
            inp.now_ms,
            &mut raw_heads_up,
            &mut next_expiry_ms,
            &mut cacheable,
        )
    } else {
        None
    };
    if inp.plugins.swarm {
        collect_resolved_threads(
            &inp,
            &wm,
            &active_viewer_wait_nodes,
            &active_wait_threads,
            &mut shipped,
            &mut cacheable,
        );
    }
    shipped.sort_by(|a, b| (Reverse(a.latest_at_ms), &a.id).cmp(&(Reverse(b.latest_at_ms), &b.id)));
    let shipped_count: usize = shipped.iter().map(|g| g.count).sum();
    shipped.truncate(MAX_SHIPPED_GROUPS);

    let mut heads_up: Vec<HeadsUpItem> = raw_heads_up
        .into_iter()
        .filter(|h| evaluate_overlay(inp.state, &h.id, &h.revision, inp.now_ms) == OverlayVerdict::Visible)
        .collect();
    heads_up.sort_by(|a, b| {
        let sev = |s: &str| if s == "danger" { 0u8 } else { 1u8 };
        (sev(a.severity), Reverse(a.at_ms), &a.id).cmp(&(sev(b.severity), Reverse(b.at_ms), &b.id))
    });
    heads_up.truncate(MAX_HEADS_UP_ITEMS);

    let mut staged: Vec<StagedDraftItem> = raw_staged
        .into_iter()
        .filter(|d| evaluate_overlay(inp.state, &d.id, &d.revision, inp.now_ms) == OverlayVerdict::Visible)
        .collect();
    staged.truncate(MAX_STAGED_ITEMS);

    let narrative = select_narrative(&inp, &wm, &mut next_expiry_ms, &mut cacheable);
    let in_motion = BriefInMotion {
        counts,
        goals,
        health,
        quota,
        links: enabled_view_links(inp.plugins),
    };
    Ok((
        BriefResponse {
            ok: true,
            schema_version: BRIEF_SCHEMA_VERSION,
            store_id: inp.store_id.to_string(),
            viewer_principal: inp.viewer.principal.clone(),
            now_ms: inp.now_ms,
            head_seq: inp.head_seq,
            state_version: inp.state_version,
            watermark: wm,
            plugins: inp.plugins,
            decide_count,
            decide_truncated,
            snoozed_count,
            dismissed_count,
            next_expiry_ms,
            decide: Some(decide),
            know: Some(BriefKnow { narrative, shipped_count, shipped, heads_up, staged }),
            in_motion: Some(in_motion),
        },
        cacheable,
    ))
}
