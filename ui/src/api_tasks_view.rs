//! Read-time projection and mutation helpers for `/api/tasks*` (`specs/tasks.md` §§3.3, 7.1–7.5).
//!
//! Composes `impromptu_tasks` with `impromptu_swarm`'s typed `WaitTarget` APIs and optional
//! `flywheel`-gated train/triage summaries without raw wait-tag string parsing.

use crate::api::{map_waiting_err, project_waiting_on};
use crate::api_inbox::{
    inbox_item_status, load_canonical_task_reviews, load_pending_tool_access_nodes,
    map_task_review_err, parse_inbox_review_verdict, resolve_inbox_task_review,
    summarize_tool_access_node, InboxTaskResolver,
};
use crate::auth::resolve_http_caller;
use crate::device_auth::percent_encode_component;
use crate::flywheel_index::{read_merge_train_summary, BINDING_TAG, EVENT_BATCH_PEELED};
use crate::flywheel_rpc::sanitize_triage_https_url;
use crate::server::ApiErr;
use crate::tasks_cache::record_watched_if_prefixed;
use crate::ServerConfig;
use axum::http::{HeaderMap, StatusCode};
use impromptu_services::inbox::{
    INBOX_KIND_DECISION_REQUEST, INBOX_KIND_ELEVATION_REQUEST, INBOX_KIND_INPUT_REQUEST,
    INBOX_KIND_REVIEW_REQUEST, INBOX_KIND_TOOL_ACCESS_REQUEST, INBOX_NODE_KIND,
    REVIEW_REQUESTED_EVENT,
};
use impromptu_store::backend::DEFAULT_HUMAN_PRINCIPAL;
use impromptu_store::{Caller, Node, Store};
use impromptu_swarm::waiting::{is_human_wait_view, resolve_default_decision_wait_target};
use impromptu_swarm::{
    canonical_actor_id, eval_actor_liveness, is_projected_untagged_waiting_goal,
    is_roster_visible_actor, list_active_waits, load_waiting_legacy_goals_as_tasks,
    matches_wait_filter, projected_legacy_goal_origin, reply_in_store,
    resolve_human_reply_waits_in_store, set_waiting_on_typed, ActiveWaitNodeKind,
    ActiveWaitsSnapshot, Actor, AttentionReason as SwarmAttentionReason, ReplyReq,
    SetWaitingOnReq, WaitTarget, WaitTargetKind, WaitTargetView, WaitingMessageAsks,
    DEFAULT_MAX_CONSECUTIVE_FAILURES, DEFAULT_STALE_AFTER_SECS, EDGE_KIND_APPROVES,
    EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_WORKING_ON, EVENT_WAIT_OPENED, MAX_WAIT_REASON_LEN,
    STATE_TASK_DISPATCH_PAUSE, STATE_TASK_DISPATCH_STATE, TAG_ACTOR, WAITING_TAG_PREFIX,
    WAIT_REASON_GOAL_WAITING, WAIT_REASON_REPLIED, WAIT_REASON_REVIEWED,
    WAIT_REASON_REVIEW_REQUESTED, WAIT_REASON_THREAD_ASK,
};
use impromptu_tasks::query::{
    build_enriched_task_json, build_task_unblock_nudge_body, collect_stall_actor_candidates,
    flatten_single_line_bytes, index_merge_train_batches, load_task_aux_edges,
    read_pending_triage_items, read_task_automation_state, record_future_expiry,
    resolve_live_discussion_target, scan_recent_task_event_hints, AutomationStateKeys,
    PendingTriageReadOpts, RecentTaskEventHints, TaskAuxEdges, TaskEnrichInput, TaskListQuery,
    TaskMatchCtx, TaskNudgeBodyInput, ViewerHandles, TASK_NUDGE_TARGET,
};
use impromptu_tasks::{
    bind_reply_discussion_thread_in_store, check_not_self_approver, classify_task_attention,
    deferred_until_ms_of, has_tag, is_snoozed, parse_node_handle, partition_auto_handled_tasks,
    prepare_task_nudge_in_store, project_task_change, project_task_review, review_task_in_store,
    snapshot_nodes_map, snippet_chars, status_of_node, AttentionInput, AttentionReason,
    BlockerWaitRef, MergeTrainSummary, ReviewVerdict, StallActorState, TaskAttention,
    TaskAutoHandling, TaskAutomationState, TaskChangeView, TaskEdgeGraph, TaskNudgeError,
    TaskNudgePreflight, TaskReviewReq, TaskReviewView, TaskStatus, TaskTriageItem,
    TaskWaitSignals, TasksConfig, TAG_SUPERSEDED, TAG_TASK,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const RECENT_EVENT_TAIL: u64 = 512;
const MAX_TRIAGE_ITEMS: usize = 50;

#[derive(Debug, Clone, Default)]
pub(crate) struct ViewerIdentity {
    handles: ViewerHandles,
    extra_handles: BTreeSet<String>,
    request_human: Option<String>,
    multi_user: bool,
}

impl ViewerIdentity {
    pub(crate) fn from_request(cfg: &ServerConfig, headers: &HeaderMap) -> Self {
        let tenancy = match impromptu_services::Rbac::from_config_path(cfg.config_path.as_deref()) {
            Ok(r) => r.config.tenancy,
            Err(e) => {
                eprintln!("[ui] rbac config load failed; failing closed to empty viewer: {e}");
                return Self {
                    handles: ViewerHandles::empty(),
                    extra_handles: BTreeSet::from(["mode:multi_user_err".to_string()]),
                    request_human: None,
                    multi_user: true,
                };
            }
        };
        if let Some(tenancy @ impromptu_services::TenancyMode::MultiUser { .. }) = tenancy {
            let mut handles = ViewerHandles::empty();
            let mut extra_handles = BTreeSet::from(["mode:multi_user".to_string()]);
            let mut hdrs = headers.get_all("x-impromptu-principal").iter();
            let raw_hdr = match (hdrs.next(), hdrs.next()) {
                (Some(v), None) => v.to_str().ok().map(str::trim).unwrap_or(""),
                _ => "",
            };
            if !raw_hdr.is_empty() && !raw_hdr.eq_ignore_ascii_case("human") {
                if let Ok(caller) = resolve_http_caller(headers) {
                    if let Some(id) = caller.principal.strip_prefix("human:") {
                        let lc = id.trim().to_ascii_lowercase();
                        if !lc.is_empty() && !lc.contains(':') && lc != "human" {
                            let canon = format!("human:{lc}");
                            handles.insert(&lc);
                            extra_handles.insert(canon.clone());
                            let role = tenancy.role_for(&caller.principal)
                                .max(tenancy.role_for(&canon))
                                .max(tenancy.role_for(&lc));
                            if let Some(r) = match role {
                                impromptu_services::PrincipalRole::Owner => Some("owner"),
                                impromptu_services::PrincipalRole::Admin => Some("admin"),
                                _ => None,
                            } {
                                handles.insert_role(r);
                                extra_handles.insert(format!("role:{r}"));
                            }
                        }
                    } else {
                        extra_handles.insert(caller.principal);
                    }
                }
            }
            return Self { handles, extra_handles, request_human: None, multi_user: true };
        }
        let mut handles = ViewerHandles::default();
        let mut extra_handles = BTreeSet::new();
        let mut request_human = None;
        let caller_p = resolve_http_caller(headers)
            .map(|c| c.principal)
            .unwrap_or_else(|_| DEFAULT_HUMAN_PRINCIPAL.to_string());
        if let Some(id) = caller_p.strip_prefix("human:") {
            handles.insert(id);
            let clean = id.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                extra_handles.insert(clean);
            }
        }
        if caller_p == DEFAULT_HUMAN_PRINCIPAL {
            let user = crate::resolve_request_human_user(cfg, headers);
            if let Some(clean) = crate::sanitize_human_user(&user) {
                let lc = clean.to_ascii_lowercase();
                if !matches!(lc.as_str(), "" | "local" | "user" | "you") {
                    handles.insert(&lc);
                    extra_handles.insert(lc.clone());
                    request_human = Some(lc);
                }
            }
        }
        Self { handles, extra_handles, request_human, multi_user: false }
    }

    pub(crate) fn is_multi_user(&self) -> bool {
        self.multi_user
    }

    pub(crate) fn cache_key(&self) -> (Vec<String>, Option<String>) {
        (self.extra_handles.iter().cloned().collect(), self.request_human.clone())
    }

    pub(crate) fn matches_wait(&self, w: &WaitTargetView) -> bool {
        match w.kind {
            WaitTargetKind::Human => self.handles.matches_human_id(&w.id),
            WaitTargetKind::Role => self.handles.matches_role(&w.id),
            WaitTargetKind::Agent | WaitTargetKind::External => false,
        }
    }

    pub(crate) fn matches_approval_node(&self, node: &Node) -> bool {
        if !self.multi_user { return true; }
        if self.handles.handles().is_empty() { return false; }
        let waits = project_waiting_on(&node.tags);
        waits.iter().any(|w| self.matches_wait(w))
            || (!waits.iter().any(is_human_wait_view) && self.handles.matches_role("owner"))
    }

    pub(crate) fn matches_principal(&self, raw: &str) -> bool {
        self.handles.matches_principal(raw)
    }

    pub(crate) fn request_human(&self) -> Option<&str> {
        self.request_human.as_deref()
    }
}

pub(crate) fn append_waiting_legacy_goals(
    store: &Store,
    disabled: &BTreeSet<String>,
    viewer: &ViewerIdentity,
    include_superseded: bool,
    tasks: &mut Vec<Node>,
) -> Result<Option<ActiveWaitsSnapshot>, String> {
    if disabled.contains("swarm") {
        return Ok(None);
    }
    let snap = list_active_waits(store)?;
    let goals = load_waiting_legacy_goals_as_tasks(store, &snap, include_superseded, |w| {
        viewer.matches_wait(w)
    })?;
    let allow_untagged = !viewer.is_multi_user() || viewer.matches_principal("role:owner");
    for g in goals {
        if (allow_untagged || !is_projected_untagged_waiting_goal(&g))
            && !tasks.iter().any(|n| n.id == g.id)
        {
            tasks.push(g);
        }
    }
    Ok(Some(snap))
}

fn non_empty_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn snippet_line(raw: &str, max_chars: usize) -> String {
    snippet_chars(&raw.split_whitespace().collect::<Vec<_>>().join(" "), max_chars)
}

fn scan_recent_event_hints(store: &Store) -> RecentTaskEventHints {
    scan_recent_task_event_hints(
        store,
        RECENT_EVENT_TAIL,
        EVENT_WAIT_OPENED,
        REVIEW_REQUESTED_EVENT,
        EVENT_BATCH_PEELED,
    )
}

pub(crate) struct TaskProjectionCtx {
    pub graph: TaskEdgeGraph,
    pub live_ids: BTreeSet<String>,
    pub unblocks_map: BTreeMap<String, usize>,
    pub waits_by_node: HashMap<String, Vec<WaitTargetView>>,
    pub attentions: BTreeMap<String, TaskAttention>,
    pub auto_handling: BTreeMap<String, TaskAutoHandling>,
    pub merge_train: Option<MergeTrainSummary>,
    pub batch_by_task: HashMap<String, (String, String, Option<String>)>,
    pub triage_items: Vec<TaskTriageItem>,
    pub inbox_items: Vec<Value>,
    pub pending_approvals: Vec<Value>,
    pub approval_only_task_ids: BTreeSet<String>,
    pub inbox_decision_count: usize,
    pub inbox_review_count: usize,
    pub reviews_by_task: HashMap<String, Vec<Value>>,
    approves_by_task: HashMap<String, BTreeSet<String>>,
    changes_by_task: HashMap<String, BTreeSet<String>>,
    peel_counts: HashMap<String, u32>,
    pub swarm_active: bool,
    pub disabled_plugins: BTreeSet<String>,
    pub watched_node_ids: BTreeSet<String>,
    pub next_expiry_ms: Option<i64>,
    pub cacheable: bool,
}

pub(crate) struct ProjectionLoadOpts<'a> {
    pub disabled_plugins: BTreeSet<String>,
    pub active_waits: Option<ActiveWaitsSnapshot>,
    pub tasks_cfg: &'a TasksConfig,
    pub viewer: &'a ViewerIdentity,
    pub include_reviews: bool,
    pub include_peers: bool,
    pub now_ms: i64,
}

impl TaskProjectionCtx {
    pub(crate) fn load(
        store: &Store,
        tasks: &[Node],
        opts: ProjectionLoadOpts<'_>,
    ) -> Result<Self, String> {
        let ProjectionLoadOpts {
            disabled_plugins: disabled,
            active_waits,
            tasks_cfg,
            viewer,
            include_reviews,
            include_peers,
            now_ms,
        } = opts;
        let swarm_active = !disabled.contains("swarm");
        let flywheel_active = !disabled.contains("flywheel");
        let mut watched_node_ids = BTreeSet::new();
        let mut next_expiry_ms = None;
        let mut cacheable = true;

        let mut graph = TaskEdgeGraph::load(store)?;
        let mut aux = if include_reviews {
            load_task_aux_edges(
                store,
                &mut graph,
                EDGE_KIND_WORKING_ON,
                Some((EDGE_KIND_APPROVES, EDGE_KIND_REQUESTS_CHANGES)),
            )?
        } else {
            TaskAuxEdges::default()
        };

        let mut live_ids = BTreeSet::new();
        let mut non_terminal_ids = BTreeSet::new();
        let mut linked_inbox_ids = BTreeSet::new();
        for n in tasks {
            record_watched_if_prefixed(&mut watched_node_ids, &n.id);
            let st = status_of_node(n);
            if n.deleted
                || !has_tag(&n.tags, TAG_TASK)
                || (has_tag(&n.tags, TAG_SUPERSEDED) && st != TaskStatus::Done)
            {
                continue;
            }
            live_ids.insert(n.id.clone());
            if !st.is_terminal() {
                non_terminal_ids.insert(n.id.clone());
                record_future_expiry(&mut next_expiry_ms, deferred_until_ms_of(n), now_ms);
            }
            if let Some(iid) = n.body.pointer("/decision/inbox_id").and_then(Value::as_str) {
                linked_inbox_ids.insert(iid.trim().to_string());
            }
            if !graph.derived_from.contains_key(&n.id) {
                if let Some(orig) = projected_legacy_goal_origin(n) {
                    graph.derived_from.entry(n.id.clone()).or_default().insert(orig);
                }
            }
        }
        let mut approved_leaf_ids = BTreeSet::new();
        for n in tasks {
            if live_ids.contains(&n.id)
                && status_of_node(n) == TaskStatus::Approved
                && !graph.is_container(n, &live_ids)
            {
                approved_leaf_ids.insert(n.id.clone());
            }
        }
        let unblocks_map = graph.compute_unblocks_map(&non_terminal_ids);

        let mut waits_by_node: HashMap<String, Vec<WaitTargetView>> = HashMap::new();
        let mut msg_wait_ids = Vec::new();
        let mut other_wait_ids = Vec::new();
        if swarm_active {
            let waits_snap = match active_waits {
                Some(snap) => Some(snap),
                None => match list_active_waits(store) {
                    Ok(snap) => Some(snap),
                    Err(_) => {
                        cacheable = false;
                        None
                    }
                },
            };
            if let Some(snap) = waits_snap {
                for item in snap.items {
                    record_watched_if_prefixed(&mut watched_node_ids, &item.node_id);
                    let has_vw = item.waiting_on.iter().any(|w| viewer.matches_wait(w));
                    if has_vw {
                        match item.kind {
                            ActiveWaitNodeKind::Message => msg_wait_ids.push(item.node_id.clone()),
                            ActiveWaitNodeKind::Other
                                if include_peers
                                    && !linked_inbox_ids.contains(&item.node_id) =>
                            {
                                other_wait_ids.push(item.node_id.clone());
                            }
                            _ => {}
                        }
                    }
                    waits_by_node.insert(item.node_id, item.waiting_on);
                }
            }
        }

        let mut fetch_ids = msg_wait_ids.clone();
        fetch_ids.extend(other_wait_ids.iter().cloned());
        let aux_nodes = if fetch_ids.is_empty() {
            BTreeMap::new()
        } else {
            snapshot_nodes_map(store, &fetch_ids)?
        };

        let msg_asks = WaitingMessageAsks::collect(
            &msg_wait_ids,
            &aux_nodes,
            &waits_by_node,
            &graph.derived_from,
            &non_terminal_ids,
            |w| viewer.matches_wait(w),
        );

        let mut inbox_items = Vec::new();
        let mut inbox_decision_count = 0usize;
        let mut inbox_review_count = 0usize;
        for iid in other_wait_ids {
            let Some(node) = aux_nodes.get(&iid).filter(|n| !n.deleted) else { continue };
            if has_tag(&node.tags, TAG_TASK)
                || !node.has_tag(INBOX_NODE_KIND)
                || !inbox_item_status(&node.body).eq_ignore_ascii_case("pending")
            {
                continue;
            }
            record_future_expiry(&mut next_expiry_ms, deferred_until_ms_of(node), now_ms);
            if is_snoozed(node, None, now_ms) {
                continue;
            }
            let kind = non_empty_str(&node.body, "inbox_kind")
                .or_else(|| non_empty_str(&node.body, "kind"))
                .unwrap_or(INBOX_KIND_INPUT_REQUEST);
            if kind.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST) {
                continue;
            }
            let reason = if kind.eq_ignore_ascii_case(INBOX_KIND_REVIEW_REQUEST) {
                inbox_review_count += 1;
                AttentionReason::Review
            } else if kind.eq_ignore_ascii_case(INBOX_KIND_INPUT_REQUEST)
                || kind.eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST)
                || kind.eq_ignore_ascii_case(INBOX_KIND_ELEVATION_REQUEST)
            {
                inbox_decision_count += 1;
                AttentionReason::Decision
            } else {
                continue;
            };
            let ask = non_empty_str(&node.body, "prompt")
                .or_else(|| non_empty_str(&node.body, "reason"))
                .or_else(|| non_empty_str(&node.body, "title"))
                .map(|s| snippet_line(s, 180))
                .unwrap_or_else(|| "Pending request".to_string());
            let title = non_empty_str(&node.body, "title")
                .or_else(|| non_empty_str(&node.body, "tool"))
                .map(str::to_string)
                .unwrap_or_else(|| ask.clone());
            let options: Vec<String> = node
                .body
                .pointer("/input_schema/enum")
                .or_else(|| node.body.get("options"))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let since_ms = waits_by_node
                .get(&iid)
                .and_then(|ws| ws.iter().filter(|w| viewer.matches_wait(w)).filter_map(|w| w.since_ms).min())
                .unwrap_or(node.updated_at);
            inbox_items.push(json!({
                "id": iid,
                "reason": reason.as_str(),
                "kind": kind,
                "title": title,
                "ask": ask,
                "why_blocked": non_empty_str(&node.body, "why_blocked"),
                "options": options,
                "recommendation": non_empty_str(&node.body, "recommendation"),
                "requester": non_empty_str(&node.body, "agent").unwrap_or(&node.owner),
                "since_ms": since_ms,
                "one_way": kind.eq_ignore_ascii_case(INBOX_KIND_ELEVATION_REQUEST),
            }));
        }

        let mut pending_approvals = Vec::new();
        let mut approval_only_task_ids = BTreeSet::new();
        let mut approval_by_task: HashMap<String, (i64, String)> = HashMap::new();
        let raw_approvals = load_pending_tool_access_nodes(store)?;
        if !raw_approvals.is_empty() {
            let mut resolver = InboxTaskResolver::default();
            for n in tasks {
                resolver.seed_task(n);
            }
            for node in raw_approvals {
                record_watched_if_prefixed(&mut watched_node_ids, &node.id);
                record_future_expiry(&mut next_expiry_ms, deferred_until_ms_of(&node), now_ms);
                if is_snoozed(&node, None, now_ms) || !viewer.matches_approval_node(&node) {
                    continue;
                }
                let summary = summarize_tool_access_node(store, &node, &mut resolver);
                if let Some(tid) = non_empty_str(&summary, "task_id") {
                    if non_terminal_ids.contains(tid) {
                        let label = if non_empty_str(&summary, "action") == Some("net") {
                            "Network access"
                        } else {
                            "Tool access"
                        };
                        let subj = non_empty_str(&summary, "domain")
                            .or_else(|| non_empty_str(&summary, "target"))
                            .or_else(|| non_empty_str(&summary, "tool"))
                            .or_else(|| non_empty_str(&summary, "scope"))
                            .unwrap_or("request");
                        let ask = match non_empty_str(&summary, "reason") {
                            Some(r) => snippet_line(&format!("{label}: {subj} — {r}"), 180),
                            None => snippet_line(&format!("{label}: {subj}"), 180),
                        };
                        let since = node.updated_at;
                        approval_by_task
                            .entry(tid.to_string())
                            .and_modify(|(cur, _)| *cur = (*cur).min(since))
                            .or_insert((since, ask));
                    }
                }
                pending_approvals.push(summary);
            }
        }

        let hints = scan_recent_event_hints(store);
        let mut attentions = BTreeMap::new();
        let mut has_stalled = false;
        for n in tasks {
            if !non_terminal_ids.contains(&n.id) {
                continue;
            }
            let waits = if swarm_active {
                waits_by_node
                    .get(&n.id)
                    .cloned()
                    .unwrap_or_else(|| project_waiting_on(&n.tags))
            } else {
                Vec::new()
            };
            let mut sig = TaskWaitSignals {
                swarm_active,
                peel_count_floor: hints.peel_counts.get(&n.id).copied().unwrap_or(0),
                latest_escalation_ms: hints.escalation_ms.get(&n.id).copied(),
                ..Default::default()
            };
            for w in &waits {
                if is_human_wait_view(w) {
                    if viewer.matches_wait(w) {
                        sig.has_viewer_wait = true;
                        if let Some(ts) = w.since_ms {
                            sig.viewer_wait_since_ms =
                                Some(sig.viewer_wait_since_ms.map_or(ts, |c| c.min(ts)));
                            sig.latest_escalation_ms =
                                Some(sig.latest_escalation_ms.map_or(ts, |c| c.max(ts)));
                        }
                        let key = (n.id.clone(), w.wait_target.to_string());
                        if let Some((ts, reason)) = hints.wait_reason.get(&key) {
                            if reason.eq_ignore_ascii_case(WAIT_REASON_REVIEW_REQUESTED) {
                                sig.viewer_review_requested = true;
                            }
                            if sig.viewer_wait_reason.is_none()
                                && !matches!(
                                    reason.as_str(),
                                    WAIT_REASON_THREAD_ASK | WAIT_REASON_GOAL_WAITING
                                )
                            {
                                sig.viewer_wait_reason = Some(reason.clone());
                            }
                            sig.latest_escalation_ms =
                                Some(sig.latest_escalation_ms.map_or(*ts, |c| c.max(*ts)));
                        }
                    } else {
                        sig.has_other_human_wait = true;
                    }
                } else if w.kind == WaitTargetKind::External {
                    sig.has_external_wait = true;
                    if let Some(ts) = w.since_ms {
                        sig.external_wait_since_ms =
                            Some(sig.external_wait_since_ms.map_or(ts, |c| c.min(ts)));
                    }
                } else {
                    sig.has_autonomous_wait = true;
                }
            }
            if let Some((since, q)) = msg_asks.by_task.get(&n.id) {
                sig.has_viewer_wait = true;
                sig.linked_question = Some(q.clone());
                if let Some(ts) = *since {
                    sig.viewer_wait_since_ms =
                        Some(sig.viewer_wait_since_ms.map_or(ts, |c| c.min(ts)));
                    sig.latest_escalation_ms =
                        Some(sig.latest_escalation_ms.map_or(ts, |c| c.max(ts)));
                }
            }
            if !sig.has_viewer_wait
                && !sig.has_other_human_wait
                && is_projected_untagged_waiting_goal(n)
                && (!viewer.is_multi_user() || viewer.matches_principal("role:owner"))
            {
                sig.has_viewer_wait = true;
            }
            if sig.has_viewer_wait
                && sig.linked_question.is_none()
                && sig.viewer_wait_reason.is_none()
            {
                sig.linked_question = msg_asks.thread_question_for(n);
            }
            if graph
                .review_by
                .get(&n.id)
                .is_some_and(|rs| {
                    rs.iter().any(|r| {
                        (r.starts_with("human:") || r.starts_with("role:"))
                            && viewer.matches_principal(r)
                    })
                })
            {
                sig.viewer_review_requested = true;
            }
            let is_container = graph.is_container(n, &live_ids);
            let unblocks_count = unblocks_map.get(&n.id).copied().unwrap_or(0);
            let mut att = classify_task_attention(AttentionInput {
                node: n,
                is_container,
                signals: &sig,
                unblocks_count,
                sla: &tasks_cfg.sla,
                max_consecutive_failures: DEFAULT_MAX_CONSECUTIVE_FAILURES,
                now_ms,
            });
            if att.is_none()
                && !is_container
                && !impromptu_tasks::is_parked_task(n)
                && (!sig.has_other_human_wait || sig.has_viewer_wait)
                && !is_snoozed(n, sig.latest_escalation_ms, now_ms)
            {
                let last_prog = impromptu_tasks::last_progress_ms_of(n);
                if last_prog > 0 {
                    let stall_at = if sig.has_external_wait {
                        (tasks_cfg.sla.external_ms > 0).then(|| {
                            sig.external_wait_since_ms
                                .unwrap_or(last_prog)
                                .saturating_add(tasks_cfg.sla.external_ms)
                        })
                    } else {
                        let sla_ms = match status_of_node(n) {
                            TaskStatus::InProgress => tasks_cfg.sla.in_progress_ms,
                            TaskStatus::InReview => tasks_cfg.sla.in_review_ms,
                            TaskStatus::Approved => tasks_cfg.sla.approved_ms,
                            _ => 0,
                        };
                        (sla_ms > 0).then(|| last_prog.saturating_add(sla_ms))
                    };
                    record_future_expiry(&mut next_expiry_ms, stall_at, now_ms);
                }
            }
            if let Some((since_ms, ask)) = approval_by_task.get(&n.id) {
                let aod_wait_only = att.as_ref().is_some_and(|a| a.reason == AttentionReason::Decision)
                    && status_of_node(n) != TaskStatus::NeedsDecision
                    && !n.body.get("decision").is_some_and(Value::is_object)
                    && sig.linked_question.is_none()
                    && sig.viewer_wait_reason.as_deref().is_some_and(|r| r.starts_with("tool_access"));
                if !is_snoozed(n, None, now_ms)
                    && (att.as_ref().is_none_or(|a| a.reason == AttentionReason::Stalled)
                        || aod_wait_only)
                {
                    approval_only_task_ids.insert(n.id.clone());
                    att = Some(TaskAttention {
                        reason: AttentionReason::Decision,
                        ask: ask.clone(),
                        unblocks_count,
                        since_ms: *since_ms,
                        stall_kind: None,
                        stall: None,
                        inline_actions: vec![
                            "allow_once".into(),
                            "allow_session".into(),
                            "deny".into(),
                        ],
                    });
                }
            }
            if let Some(att) = att {
                has_stalled |= att.reason == AttentionReason::Stalled;
                attentions.insert(n.id.clone(), att);
            }
        }
        if swarm_active && has_stalled {
            if !include_reviews {
                aux = load_task_aux_edges(store, &mut graph, EDGE_KIND_WORKING_ON, None)?;
            }
            let cands = collect_stall_actor_candidates(
                tasks, &graph, &attentions, |id| canonical_actor_id(id).ok(), &mut watched_node_ids,
            );
            if !cands.is_empty()
                && !attach_stall_actor_states(store, &cands, &aux.working_on_by_actor, &mut attentions, now_ms)
            {
                cacheable = false;
            }
        }
        for ap in &pending_approvals {
            let attached = non_empty_str(ap, "task_id")
                .and_then(|tid| attentions.get(tid))
                .is_some_and(|a| a.reason == AttentionReason::Decision);
            if !attached {
                inbox_decision_count += 1;
            }
        }

        let merge_train = if flywheel_active {
            match read_merge_train_summary(store, &approved_leaf_ids) {
                Ok(mt) => mt,
                Err(_) => {
                    cacheable = false;
                    None
                }
            }
        } else {
            None
        };
        let batch_by_task = index_merge_train_batches(merge_train.as_ref());
        let auto_handling = if has_stalled {
            let keys = AutomationStateKeys {
                dispatch_state_key: swarm_active.then_some(STATE_TASK_DISPATCH_STATE),
                dispatch_pause_key: swarm_active.then_some(STATE_TASK_DISPATCH_PAUSE),
                submit_state_key: flywheel_active.then_some("flywheel.merge_train.state"),
                promote_state_key: flywheel_active.then_some("flywheel.promote_train.state"),
                default_owners: &[DEFAULT_HUMAN_PRINCIPAL, "agent:lead", "store"],
            };
            let automation = read_task_automation_state(store, &keys, &mut watched_node_ids)
                .unwrap_or_else(|_| { cacheable = false; TaskAutomationState::default() });
            partition_auto_handled_tasks(
                tasks, &mut attentions, automation,
                |id| batch_by_task.get(id).map(|(b, p, _)| (b.as_str(), p.as_str())),
                DEFAULT_MAX_CONSECUTIVE_FAILURES, now_ms,
            )
        } else {
            BTreeMap::new()
        };
        let triage_items = if flywheel_active && include_peers {
            match read_pending_triage_items(
                store,
                PendingTriageReadOpts { binding_tag: BINDING_TAG, limit: MAX_TRIAGE_ITEMS, now_ms },
                |id| record_watched_if_prefixed(&mut watched_node_ids, id),
                |id| format!("/api/flywheel/triage/{}", percent_encode_component(id)),
                sanitize_triage_https_url,
            ) {
                Ok((items, triage_expiry)) => {
                    record_future_expiry(&mut next_expiry_ms, triage_expiry, now_ms);
                    items
                }
                Err(_) => {
                    cacheable = false;
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        let reviews_by_task = if include_reviews {
            match load_canonical_task_reviews(store) {
                Ok(reviews) => reviews,
                Err(_) => {
                    cacheable = false;
                    HashMap::new()
                }
            }
        } else {
            HashMap::new()
        };

        Ok(Self {
            graph,
            live_ids,
            unblocks_map,
            waits_by_node,
            attentions,
            auto_handling,
            merge_train,
            batch_by_task,
            triage_items,
            inbox_items,
            pending_approvals,
            approval_only_task_ids,
            inbox_decision_count,
            inbox_review_count,
            reviews_by_task,
            approves_by_task: aux.approves_by_task,
            changes_by_task: aux.changes_by_task,
            peel_counts: hints.peel_counts,
            swarm_active,
            disabled_plugins: disabled,
            watched_node_ids,
            next_expiry_ms,
            cacheable,
        })
    }

    pub(crate) fn waits_for(&self, node: &Node) -> Vec<WaitTargetView> {
        if !self.swarm_active {
            return Vec::new();
        }
        self.waits_by_node
            .get(&node.id)
            .cloned()
            .unwrap_or_else(|| project_waiting_on(&node.tags))
    }

    pub(crate) fn descendant_waits_for(&self, id: &str) -> Vec<WaitTargetView> {
        if !self.swarm_active || !self.graph.children_by_parent.contains_key(id) {
            return Vec::new();
        }
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for did in self.graph.descendant_ids(id) {
            if let Some(ws) = self.waits_by_node.get(&did) {
                for w in ws {
                    if seen.insert(w.wait_target.clone()) {
                        out.push(w.clone());
                    }
                }
            }
        }
        out
    }

    pub(crate) fn review_for(&self, node: &Node, waits: &[WaitTargetView]) -> Option<TaskReviewView> {
        let fallback: Vec<String> = waits
            .iter()
            .filter(|w| w.kind != WaitTargetKind::External)
            .map(|w| w.wait_target.to_string())
            .collect();
        project_task_review(
            node,
            &self.graph,
            &fallback,
            self.reviews_by_task.get(&node.id).map(Vec::as_slice),
            self.approves_by_task.get(&node.id).map_or(0, BTreeSet::len) as u32,
            self.changes_by_task.get(&node.id).map_or(0, BTreeSet::len),
        )
    }

    pub(crate) fn change_for(&self, node: &Node) -> Option<TaskChangeView> {
        let batch = self
            .batch_by_task
            .get(&node.id)
            .map(|(id, ph, tier)| (id.as_str(), ph.as_str(), tier.as_deref()));
        let peel_floor = self.peel_counts.get(&node.id).copied().unwrap_or(0);
        project_task_change(node, batch, peel_floor)
    }

    pub(crate) fn enrich_task_value(
        &self,
        node: &Node,
        nodes_map: &BTreeMap<String, Node>,
        include_blocker_detail: bool,
        extra_blocking_ids: &[&str],
    ) -> Result<Value, String> {
        let waits = self.waits_for(node);
        let wait_refs: Vec<BlockerWaitRef<'_>> = waits
            .iter()
            .map(|w| BlockerWaitRef { kind: w.kind.as_str(), id: w.id.as_str() })
            .collect();
        let review = self.review_for(node, &waits);
        build_enriched_task_json(TaskEnrichInput {
            node,
            graph: &self.graph,
            nodes_map,
            attention: self.attentions.get(&node.id),
            auto_handling: self.auto_handling.get(&node.id),
            review,
            change: self.change_for(node),
            unblocks_count: self.unblocks_map.get(&node.id).copied().unwrap_or(0),
            waiting_on: json!(waits),
            wait_refs: &wait_refs,
            extra_blocking_ids,
            include_blocker_detail,
            descendant_waiting: json!(self.descendant_waits_for(&node.id)),
        })
    }

    pub(crate) fn matches_list_query(
        &self,
        query: &TaskListQuery,
        node: &Node,
        focus_subtree: Option<&BTreeSet<String>>,
        viewer: &ViewerIdentity,
    ) -> Result<bool, ApiErr> {
        let waits = if query.role_filter.is_some()
            || query.wait_filter.is_some()
            || query.search_q.is_some()
        {
            self.waits_for(node)
        } else {
            Vec::new()
        };
        let wait_roles: Vec<&str> = waits
            .iter()
            .filter(|w| w.kind == WaitTargetKind::Role)
            .map(|w| w.id.as_str())
            .collect();
        let ctx = TaskMatchCtx {
            graph: &self.graph,
            live_ids: &self.live_ids,
            focus_subtree,
            viewer: &viewer.handles,
            attention_reason: self.attentions.get(&node.id).map(|a| a.reason),
            batch_id: self.batch_by_task.get(&node.id).map(|(id, _, _)| id.as_str()),
            wait_roles: &wait_roles,
            wait_token_prefix: WAITING_TAG_PREFIX,
        };
        query.matches_node(node, &ctx, |raw| {
            matches_wait_filter(raw, &waits, |w| viewer.matches_wait(w)).map_err(ApiErr::bad)
        })
    }
}

/// Batch-fetches stalled tasks' candidate actor nodes in one `snapshot_nodes_map` call and reuses
/// already-loaded `working_on` edges. Returns `false` on a transient Store read error (leaving
/// `actor_state` unset so callers do not cache the partial projection).
fn attach_stall_actor_states(
    store: &Store,
    candidates: &[(String, String, Option<String>)],
    working_on_by_actor: &HashMap<String, (i64, Option<String>)>,
    attentions: &mut BTreeMap<String, TaskAttention>,
    now_ms: i64,
) -> bool {
    let fetch_ids: Vec<String> =
        candidates.iter().filter_map(|(_, _, canon)| canon.clone()).collect();
    let actor_nodes = if fetch_ids.is_empty() {
        BTreeMap::new()
    } else {
        match snapshot_nodes_map(store, &fetch_ids) {
            Ok(map) => map,
            Err(_) => return false,
        }
    };
    for (task_id, agent_id, canon_id) in candidates {
        let Some(stall) = attentions.get_mut(task_id).and_then(|a| a.stall.as_mut()) else {
            continue;
        };
        let actor = canon_id.as_deref().and_then(|cid| {
            let node = actor_nodes.get(cid).filter(|n| !n.deleted && n.has_tag(TAG_ACTOR))?;
            let wo = working_on_by_actor.get(cid).and_then(|(_, dst)| dst.clone());
            Some(Actor::from_node(node, wo))
        });
        match actor {
            Some(actor) if !actor.is_human() => {
                let (online, stale, _) =
                    eval_actor_liveness(&actor, DEFAULT_STALE_AFTER_SECS, now_ms);
                let visible = is_roster_visible_actor(&actor, DEFAULT_STALE_AFTER_SECS, now_ms);
                let working_here = actor
                    .working_on
                    .as_deref()
                    .is_some_and(|w| parse_node_handle(w).unwrap_or(w) == task_id);
                let state = if !visible || actor.offline {
                    StallActorState::Offline
                } else if stale || !online {
                    StallActorState::Stale
                } else if actor.is_turn_active() || working_here {
                    StallActorState::Working
                } else {
                    StallActorState::Idle
                };
                stall.actor = Some(actor.id.clone());
                stall.actor_state = Some(state);
                stall.actor_last_seen_ms =
                    actor.heartbeat_ms.or(Some(actor.updated_at)).filter(|&v| v > 0);
                if state == StallActorState::Working {
                    stall.actor_tool = actor
                        .meta
                        .get("active_tool")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| snippet_chars(s, 48));
                }
            }
            None => {
                stall.actor = Some(agent_id.clone());
                stall.actor_state = Some(StallActorState::Offline);
            }
            // Leave actor_state unset on human actors.
            Some(_) => {}
        }
    }
    true
}

pub(crate) fn clear_viewer_waits(
    store: &Store,
    caller: &Caller,
    node: &Node,
    viewer: &ViewerIdentity,
    reason: &str,
) -> Result<(), ApiErr> {
    let remove: Vec<String> = project_waiting_on(&node.tags)
        .into_iter()
        .filter(|w| viewer.matches_wait(w))
        .map(|w| w.wait_target.to_string())
        .collect();
    if remove.is_empty() {
        return Ok(());
    }
    set_waiting_on_typed(
        store,
        caller,
        SetWaitingOnReq {
            node_id: node.id.clone(),
            remove,
            reason: Some(reason.to_string()),
            ..Default::default()
        },
    )
    .map(|_| ())
    .map_err(map_waiting_err)
}

pub(crate) fn apply_task_verdict(
    store: &Store,
    caller: &Caller,
    task: &Node,
    raw_verdict: &str,
    comment: Option<&str>,
    viewer: &ViewerIdentity,
    clear_wait: bool,
) -> Result<Node, ApiErr> {
    let updated = if status_of_node(task) == TaskStatus::InReview {
        resolve_inbox_task_review(store, caller, task, raw_verdict, comment)?
    } else {
        let verdict = parse_inbox_review_verdict(raw_verdict)?;
        if verdict == ReviewVerdict::Approve {
            check_not_self_approver(store, task, &caller.principal)
                .map_err(|msg| ApiErr(StatusCode::FORBIDDEN, msg))?;
        }
        review_task_in_store(
            store,
            caller,
            TaskReviewReq {
                task_id: task.id.clone(),
                verdict,
                comment: comment.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                defect_class: None,
                store: None,
            },
        )
        .map_err(map_task_review_err)?
        .node
    };
    if clear_wait {
        clear_viewer_waits(store, caller, &updated, viewer, WAIT_REASON_REVIEWED)?;
    }
    store
        .node_get(&updated.id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| ApiErr::not_found(format!("task '{}' not found", updated.id)))
}

pub(crate) fn parse_decision_wait_target(decider: Option<&str>) -> Result<WaitTarget, ApiErr> {
    let target_raw = decider
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_HUMAN_PRINCIPAL);
    let target = WaitTarget::parse(target_raw).map_err(ApiErr::bad)?;
    if target.kind() != WaitTargetKind::Human {
        return Err(ApiErr::bad(format!("decider must target a human principal, got '{target_raw}'")));
    }
    Ok(target)
}

pub(crate) fn open_decision_wait(
    store: &Store,
    caller: &Caller,
    task_id: &str,
    decider: Option<&str>,
    raw_reason: Option<&str>,
) -> Result<(), ApiErr> {
    let target = match decider.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => parse_decision_wait_target(Some(raw))?,
        None => resolve_default_decision_wait_target(store, task_id).map_err(ApiErr::bad)?,
    };
    let reason = raw_reason.and_then(|r| flatten_single_line_bytes(r, MAX_WAIT_REASON_LEN));
    set_waiting_on_typed(
        store,
        caller,
        SetWaitingOnReq {
            node_id: task_id.to_string(),
            add: vec![target.to_string()],
            reason,
            attention_reason: Some(SwarmAttentionReason::Decision),
            ..Default::default()
        },
    )
    .map(|_| ())
    .map_err(map_waiting_err)
}

pub(crate) fn post_task_reply(
    store: &Store,
    caller: &Caller,
    task: &Node,
    reply_text: &str,
    source_view: Option<&str>,
    viewer: &ViewerIdentity,
    clear_wait: bool,
) -> Result<(String, String), ApiErr> {
    let (live_tid, channel) = resolve_live_discussion_target(store, task)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let outcome = reply_in_store(
        store,
        caller,
        ReplyReq {
            body: reply_text.to_string(),
            thread_id: live_tid.clone(),
            node_id: Some(task.id.clone()),
            channel,
            source_view: source_view.map(str::to_string),
            ..Default::default()
        },
    )?;
    let discussion_tid = bind_reply_discussion_thread_in_store(
        store,
        caller,
        task,
        live_tid.as_deref(),
        &outcome.message,
    )
    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if clear_wait && caller.is_human() {
        if let Some(h) = viewer.request_human() {
            if let Err(e) = resolve_human_reply_waits_in_store(store, caller, &outcome.message, &[h]) {
                eprintln!("[ui] resolve_human_reply_waits (PATCH /api/tasks): {e}");
            }
        }
        let fresh = store
            .node_get(&task.id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .unwrap_or_else(|| task.clone());
        clear_viewer_waits(store, caller, &fresh, viewer, WAIT_REASON_REPLIED)?;
    }
    Ok((outcome.message.id, discussion_tid))
}

pub(crate) struct TaskNudgeOpts<'a> {
    pub store_id: &'a str,
    pub task: &'a Node,
    pub tasks_cfg: &'a TasksConfig,
    pub viewer: &'a ViewerIdentity,
    pub disabled_plugins: BTreeSet<String>,
    pub now_ms: i64,
}

/// Posts a structured `[unblock]` nudge waking `role:lead` on the task's canonical activity
/// thread (never a human-authored origin thread), enforcing the 5-minute per-task cooldown and
/// preserving `last_progress_ms_of`.
pub(crate) fn post_task_unblock_nudge(
    store: &Store,
    caller: &Caller,
    opts: TaskNudgeOpts<'_>,
) -> Result<Value, ApiErr> {
    let task = opts.task;
    let ready = match prepare_task_nudge_in_store(store, opts.store_id, task, opts.now_ms) {
        Ok(TaskNudgePreflight::Cooldown(body)) => return Ok(body),
        Ok(TaskNudgePreflight::Ready(ready)) => ready,
        Err(TaskNudgeError::Closed(msg)) => return Err(ApiErr(StatusCode::CONFLICT, msg)),
        Err(TaskNudgeError::Store(msg)) => return Err(ApiErr::from(msg)),
    };
    let proj = TaskProjectionCtx::load(
        store,
        &ready.active_nodes,
        ProjectionLoadOpts {
            disabled_plugins: opts.disabled_plugins,
            active_waits: None,
            tasks_cfg: opts.tasks_cfg,
            viewer: opts.viewer,
            include_reviews: true,
            include_peers: false,
            now_ms: opts.now_ms,
        },
    )?;
    let waits = proj.waits_for(task);
    let wait_refs: Vec<BlockerWaitRef<'_>> = waits
        .iter()
        .map(|w| BlockerWaitRef { kind: w.kind.as_str(), id: w.id.as_str() })
        .collect();
    let waiting_on: Vec<String> = waits.iter().map(|w| w.wait_target.to_string()).collect();
    let change = proj.change_for(task);
    let body = build_task_unblock_nudge_body(
        store,
        &TaskNudgeBodyInput {
            task,
            graph: &proj.graph,
            attention: proj.attentions.get(&task.id),
            change: change.as_ref(),
            wait_refs: &wait_refs,
            waiting_on: &waiting_on,
            unblocks_count: proj.unblocks_map.get(&task.id).copied().unwrap_or(0),
            requested_by: caller.principal.as_str(),
        },
    )?;
    let outcome = reply_in_store(
        store,
        caller,
        ReplyReq {
            body,
            thread_id: ready.live_thread_id.clone(),
            node_id: Some(task.id.clone()),
            channel: ready.channel.clone(),
            to: vec![TASK_NUDGE_TARGET.to_string()],
            ..Default::default()
        },
    )?;
    Ok(ready.finish(store, caller, &outcome.message)?)
}
