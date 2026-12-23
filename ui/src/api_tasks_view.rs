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
use crate::mvp_pages::is_valid_page_id;
use crate::server::ApiErr;
use crate::tasks_cache::record_watched_if_prefixed;
use crate::ServerConfig;
use axum::http::{HeaderMap, StatusCode};
use impromptu_services::inbox::{
    INBOX_KIND_DECISION_REQUEST, INBOX_KIND_ELEVATION_REQUEST, INBOX_KIND_INPUT_REQUEST,
    INBOX_KIND_REVIEW_REQUEST, INBOX_KIND_TOOL_ACCESS_REQUEST, INBOX_NODE_KIND,
    REVIEW_REQUESTED_EVENT,
};
use impromptu_store::backend::{StoreRead, StoreReadResult, DEFAULT_HUMAN_PRINCIPAL};
use impromptu_store::{Caller, Node, Store};
use impromptu_swarm::{
    canonical_actor_id, eval_actor_liveness, is_projected_untagged_waiting_goal,
    is_roster_visible_actor, list_active_waits, load_waiting_legacy_goals_as_tasks,
    matches_wait_filter, projected_legacy_goal_origin, reply_in_store,
    resolve_human_reply_waits_in_store, set_waiting_on_typed, ActiveWaitNodeKind,
    ActiveWaitsSnapshot, Actor, ReplyReq, SetWaitingOnReq, WaitTargetKind, WaitTargetView,
    WaitingMessageAsks, DEFAULT_MAX_CONSECUTIVE_FAILURES, DEFAULT_STALE_AFTER_SECS,
    EDGE_KIND_APPROVES, EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_WORKING_ON, EVENT_WAIT_OPENED,
    TAG_ACTOR, WAITING_TAG_PREFIX, WAIT_REASON_GOAL_WAITING, WAIT_REASON_REPLIED,
    WAIT_REASON_REVIEWED, WAIT_REASON_REVIEW_REQUESTED, WAIT_REASON_THREAD_ASK,
};
use impromptu_tasks::query::{
    build_enriched_task_json, scan_recent_task_event_hints, RecentTaskEventHints, TaskEnrichInput,
    TaskListQuery, TaskMatchCtx, ViewerHandles,
};
use impromptu_tasks::{
    check_not_self_approver, classify_task_attention, deferred_until_ms_of, extract_task_areas,
    file_scopes_of, has_tag, is_snoozed, parse_node_handle, project_task_change,
    project_task_review, review_task_in_store, snapshot_nodes_map, snippet_chars, status_of_node,
    AttentionInput, AttentionReason, BlockerWaitRef, MergeTrainSummary, ReviewVerdict,
    StallActorState, TaskAttention, TaskChangeView, TaskEdgeGraph, TaskReviewReq, TaskReviewView,
    TaskStallInfo, TaskStatus, TaskTriageContext, TaskTriageItem, TaskTriageRelatedTask,
    TaskWaitSignals, TasksConfig, TAG_PREFIX_CHANNEL, TAG_SUPERSEDED, TAG_TASK,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const RECENT_EVENT_TAIL: u64 = 512;
const MAX_TRIAGE_ITEMS: usize = 50;

pub(crate) fn record_future_expiry(dst: &mut Option<i64>, ts: Option<i64>, now_ms: i64) {
    if let Some(t) = ts.filter(|&t| t > now_ms) {
        *dst = Some(dst.map_or(t, |cur| cur.min(t)));
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ViewerIdentity {
    handles: ViewerHandles,
    extra_handles: BTreeSet<String>,
    request_human: Option<String>,
}

impl ViewerIdentity {
    pub(crate) fn from_request(cfg: &ServerConfig, headers: &HeaderMap) -> Self {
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
        Self { handles, extra_handles, request_human }
    }

    pub(crate) fn cache_key(&self) -> (Vec<String>, Option<String>) {
        (self.extra_handles.iter().cloned().collect(), self.request_human.clone())
    }

    pub(crate) fn matches_wait(&self, w: &WaitTargetView) -> bool {
        w.kind == WaitTargetKind::Human && self.handles.matches_human_id(&w.id)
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
    for g in goals {
        if !tasks.iter().any(|n| n.id == g.id) {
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

const MAX_TRIAGE_RELATED_TASKS: usize = 16;
const MAX_TRIAGE_TASK_LOOKUPS: usize = 64;
const MAX_TRIAGE_DETAIL_CHARS: usize = 1_200;

fn is_terminal_binding_phase(body: &Value) -> bool {
    non_empty_str(body, "execution_phase")
        .is_some_and(|p| p.eq_ignore_ascii_case("landed") || p.eq_ignore_ascii_case("cancelled"))
}

fn strip_triage_boilerplate(raw: &str) -> String {
    const HEADERS: &[&str] = &[
        "Suite:", "Gate:", "Severity:", "Findings:", "Regressions:",
        "Fingerprint:", "Location:", "Affected findings:",
    ];
    let mut lines = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || HEADERS.iter().any(|h| t.starts_with(h)) {
            continue;
        }
        let t = t.strip_prefix("Detail:").map(str::trim).unwrap_or(t);
        if !t.is_empty() {
            lines.push(t);
        }
    }
    lines.join("\n")
}

fn is_task_ref_id(tok: &str) -> bool {
    tok.strip_prefix("task-").is_some_and(|r| {
        !r.is_empty()
            && r.len() <= 48
            && !r.ends_with('-')
            && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && r.bytes().any(|b| b.is_ascii_digit())
    })
}

fn collect_task_refs(text: &str, out: &mut Vec<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 5 <= bytes.len() && out.len() < MAX_TRIAGE_RELATED_TASKS {
        if &bytes[i..i + 5] == b"task-"
            && (i == 0 || !matches!(bytes[i - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'/'))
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

pub(crate) fn read_pending_triage_items(
    store: &Store,
    limit: usize,
    now_ms: i64,
    watched_node_ids: &mut BTreeSet<String>,
) -> Result<(Vec<TaskTriageItem>, Option<i64>), String> {
    let cap = limit.clamp(1, 100);
    let exclude_tags = vec!["phase:landed".to_string(), "phase:cancelled".to_string()];
    let reads = ["triage:pending", "triage:deferred"]
        .into_iter()
        .map(|tag| StoreRead::Nodes {
            owner: None,
            tags: vec![BINDING_TAG.to_string(), tag.to_string()],
            any_tags: Vec::new(),
            exclude_tags: exclude_tags.clone(),
            limit: Some(cap),
        })
        .collect();
    let snap = store.read_snapshot(reads)?;
    let mut nodes = Vec::new();
    for res in snap.results {
        let StoreReadResult::Nodes(batch) = res else {
            return Err("unexpected Snapshot result for triage bindings".into());
        };
        nodes.extend(batch);
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut next_expiry_ms = None;
    for n in nodes {
        if out.len() >= cap {
            break;
        }
        if n.deleted || !seen.insert(n.id.clone()) || is_terminal_binding_phase(&n.body) {
            continue;
        }
        record_watched_if_prefixed(watched_node_ids, &n.id);
        let b = &n.body;
        let state = b.pointer("/triage_state/state").and_then(Value::as_str).unwrap_or("pending");
        let re_triage_reason = if state.eq_ignore_ascii_case("pending") {
            b.get("triage_state").and_then(|ts| non_empty_str(ts, "re_triage_reason")).map(str::to_string)
        } else if state.eq_ignore_ascii_case("deferred") {
            let Some(until) = b.pointer("/triage_state/until_ms").and_then(Value::as_i64) else {
                continue;
            };
            if now_ms < until {
                record_future_expiry(&mut next_expiry_ms, Some(until), now_ms);
                continue;
            }
            Some("defer_expired".to_string())
        } else {
            continue;
        };
        let id = non_empty_str(b, "binding_id").unwrap_or(&n.id).to_string();
        let title = non_empty_str(b, "title").unwrap_or(&id).to_string();
        let source = non_empty_str(b, "source_name").unwrap_or("external").to_string();
        let kind = match b.get("item_kind") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Object(o)) => o
                .get("custom")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&source)
                .to_string(),
            _ => source.clone(),
        };
        let trusted = b.get("trusted_author").and_then(Value::as_bool).unwrap_or(false);
        let labels: Vec<String> = b
            .get("labels")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let scopes = file_scopes_of(&n);
        let areas = extract_task_areas(&labels, &scopes);
        let raw_body = non_empty_str(b, "body").unwrap_or("");
        let stripped = strip_triage_boilerplate(raw_body);
        let ask = stripped
            .lines()
            .next()
            .map(|l| snippet_line(l.trim_start_matches("- "), 200))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| title.clone());
        let meta = b.get("metadata").unwrap_or(&Value::Null);
        let mut ctx = meta
            .get("triage_context")
            .and_then(|v| serde_json::from_value::<TaskTriageContext>(v.clone()).ok())
            .unwrap_or_else(|| {
                let mut related_task_ids = Vec::new();
                if trusted {
                    if let Some(arr) = meta.get("sample_task_ids").and_then(Value::as_array) {
                        for id_s in arr.iter().filter_map(Value::as_str) {
                            collect_task_refs(id_s, &mut related_task_ids);
                        }
                    }
                    collect_task_refs(&title, &mut related_task_ids);
                    collect_task_refs(raw_body, &mut related_task_ids);
                }
                let is_auto = trusted
                    && (kind.eq_ignore_ascii_case("health_finding")
                        || kind.eq_ignore_ascii_case("shift_left_ratchet"));
                TaskTriageContext {
                    automated: is_auto,
                    rule_id: non_empty_str(meta, "gate_id")
                        .or_else(|| non_empty_str(meta, "rule_id"))
                        .map(str::to_string),
                    severity: non_empty_str(meta, "severity").map(str::to_string),
                    summary: (ask != title).then(|| ask.clone()),
                    finding_count: meta.get("finding_count").and_then(Value::as_u64).map(|v| v as usize),
                    occurrence: meta.get("occurrence").and_then(Value::as_u64),
                    detail: (!stripped.is_empty() && stripped != title)
                        .then(|| snippet_chars(&stripped, MAX_TRIAGE_DETAIL_CHARS)),
                    file_scopes: scopes.into_iter().take(12).collect(),
                    related_task_ids,
                    last_seen_at: b.get("updated_at_ms").and_then(Value::as_i64).filter(|&t| t > 0),
                    ..Default::default()
                }
            });
        if ctx.re_triage_reason.is_none() {
            ctx.re_triage_reason = re_triage_reason;
        }
        out.push(TaskTriageItem {
            action_path: Some(format!("/api/flywheel/triage/{}", percent_encode_component(&id))),
            expected_revision: non_empty_str(b, "revision_fingerprint").map(str::to_string),
            id,
            title,
            ask,
            source,
            kind,
            author: non_empty_str(b, "author").map(str::to_string),
            trusted,
            priority: b.get("priority").and_then(Value::as_i64).unwrap_or(2).clamp(0, 4) as u8,
            areas,
            url: sanitize_triage_https_url(non_empty_str(b, "url")),
            updated_at: b.get("created_at_ms").and_then(Value::as_i64).unwrap_or(n.updated_at),
            context: Some(ctx),
        });
    }
    Ok((out, next_expiry_ms))
}

/// Merges revision-matched `flywheel/triage` RPC contexts, filters `related_links` against valid
/// page IDs and disabled plugins, and resolves trusted `related_task_ids` in one bounded snapshot.
pub(crate) fn finalize_triage_items(
    store: &Store,
    items: &mut [TaskTriageItem],
    rpc_contexts: &HashMap<String, (String, Value)>,
    disabled: &BTreeSet<String>,
) -> Result<(), String> {
    let mut lookup_ids = BTreeSet::new();
    for item in items.iter_mut() {
        let prev_reason = item.context.as_ref().and_then(|c| c.re_triage_reason.clone());
        if let (Some(want_rev), Some((got_rev, raw_ctx))) =
            (item.expected_revision.as_deref(), rpc_contexts.get(&item.id))
        {
            if want_rev == got_rev {
                if let Ok(mut parsed) = serde_json::from_value::<TaskTriageContext>(raw_ctx.clone()) {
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
                    title: non_empty_str(&n.body, "title").map(|t| snippet_line(t, 120)),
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

pub(crate) struct TaskProjectionCtx {
    pub graph: TaskEdgeGraph,
    pub live_ids: BTreeSet<String>,
    pub unblocks_map: BTreeMap<String, usize>,
    pub waits_by_node: HashMap<String, Vec<WaitTargetView>>,
    pub attentions: BTreeMap<String, TaskAttention>,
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
        let mut approves_by_task: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut changes_by_task: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut working_on_by_actor: HashMap<String, (i64, Option<String>)> = HashMap::new();
        if include_reviews {
            let reads = [EDGE_KIND_WORKING_ON, EDGE_KIND_APPROVES, EDGE_KIND_REQUESTS_CHANGES]
                .into_iter()
                .map(|k| StoreRead::Edges { src: None, dst: None, kind: Some(k.to_string()) })
                .collect();
            if let StoreReadResult::Snapshot(snap) = store.read(StoreRead::Snapshot { reads })? {
                for (i, res) in snap.results.into_iter().enumerate() {
                    let StoreReadResult::Edges(edges) = res else { continue };
                    match i {
                        0 => {
                            for e in &edges {
                                if e.kind != EDGE_KIND_WORKING_ON {
                                    continue;
                                }
                                let replace = working_on_by_actor
                                    .get(&e.src)
                                    .is_none_or(|(ts, _)| e.created_at >= *ts);
                                if replace {
                                    working_on_by_actor.insert(
                                        e.src.clone(),
                                        (
                                            e.created_at,
                                            e.dst.strip_prefix("node:").map(str::to_string),
                                        ),
                                    );
                                }
                            }
                            graph.ingest_working_on(edges);
                        }
                        1 | 2 => {
                            let map = if i == 1 { &mut approves_by_task } else { &mut changes_by_task };
                            for e in edges {
                                if let Some(tid) = parse_node_handle(&e.dst) {
                                    map.entry(tid.to_string()).or_default().insert(e.src);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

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
                            ActiveWaitNodeKind::Other if include_peers => {
                                if !linked_inbox_ids.contains(&item.node_id) {
                                    other_wait_ids.push(item.node_id.clone());
                                }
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
                "options": options,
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
                if is_snoozed(&node, None, now_ms) {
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
        let mut stall_candidates = Vec::new();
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
                match w.kind {
                    WaitTargetKind::Human => {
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
                    }
                    WaitTargetKind::Agent | WaitTargetKind::Role => {
                        sig.has_autonomous_wait = true;
                    }
                    WaitTargetKind::External => {
                        sig.has_external_wait = true;
                        if let Some(ts) = w.since_ms {
                            sig.external_wait_since_ms =
                                Some(sig.external_wait_since_ms.map_or(ts, |c| c.min(ts)));
                        }
                    }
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
                .is_some_and(|rs| rs.iter().any(|r| r.starts_with("human:") && viewer.matches_principal(r)))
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
                if swarm_active && include_reviews && att.reason == AttentionReason::Stalled {
                    if let Some(ref stall) = att.stall {
                        if let Some(agent_id) = stall_actor_candidate(n, &graph, stall) {
                            let canon = canonical_actor_id(&agent_id).ok();
                            watched_node_ids.insert(agent_id.clone());
                            if let Some(ref cid) = canon {
                                watched_node_ids.insert(cid.clone());
                            }
                            stall_candidates.push((n.id.clone(), agent_id, canon));
                        }
                    }
                }
                attentions.insert(n.id.clone(), att);
            }
        }
        if !stall_candidates.is_empty()
            && !attach_stall_actor_states(
                store,
                &stall_candidates,
                &working_on_by_actor,
                &mut attentions,
                now_ms,
            )
        {
            cacheable = false;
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
        let mut batch_by_task = HashMap::new();
        if let Some(ref mt) = merge_train {
            for b in &mt.batches {
                for tid in &b.task_ids {
                    batch_by_task.insert(
                        tid.clone(),
                        (b.batch_id.clone(), b.phase.clone(), b.tier.clone()),
                    );
                }
            }
        }
        let triage_items = if flywheel_active && include_peers {
            match read_pending_triage_items(store, MAX_TRIAGE_ITEMS, now_ms, &mut watched_node_ids)
            {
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
            merge_train,
            batch_by_task,
            triage_items,
            inbox_items,
            pending_approvals,
            approval_only_task_ids,
            inbox_decision_count,
            inbox_review_count,
            reviews_by_task,
            approves_by_task,
            changes_by_task,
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

fn normalize_agent_candidate(raw: &str) -> Option<String> {
    let t = raw.trim().trim_start_matches('@');
    if t.is_empty() {
        return None;
    }
    if let Some((prefix, rest)) = t.split_once(':') {
        let bare = rest.trim();
        return (prefix.eq_ignore_ascii_case("agent") && !bare.is_empty())
            .then(|| format!("agent:{bare}"));
    }
    Some(format!("agent:{t}"))
}

fn stall_actor_candidate(
    node: &Node,
    graph: &TaskEdgeGraph,
    stall: &TaskStallInfo,
) -> Option<String> {
    let status = status_of_node(node);
    let pick_set = |m: &BTreeMap<String, BTreeSet<String>>| {
        m.get(&node.id)
            .and_then(|s| s.iter().rev().find_map(|v| normalize_agent_candidate(v)))
    };
    match status {
        TaskStatus::InReview => non_empty_str(&node.body, "dispatched_reviewer")
            .and_then(normalize_agent_candidate)
            .or_else(|| pick_set(&graph.review_by))
            .or_else(|| pick_set(&graph.working_on)),
        TaskStatus::Approved if stall.stage.as_deref() != Some("dispatch") => {
            pick_set(&graph.working_on)
        }
        _ => {
            let dispatched = non_empty_str(&node.body, "dispatched_worker")
                .and_then(normalize_agent_candidate);
            let active = graph.working_on.get(&node.id).and_then(|s| {
                if let Some(ref dw) = dispatched {
                    if s.iter().any(|v| normalize_agent_candidate(v).as_ref() == Some(dw)) {
                        return Some(dw.clone());
                    }
                }
                s.iter().rev().find_map(|v| normalize_agent_candidate(v))
            });
            active.or(dispatched).or_else(|| pick_set(&graph.assigned_to))
        }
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

pub(crate) fn post_task_reply(
    store: &Store,
    caller: &Caller,
    task: &Node,
    reply_text: &str,
    viewer: &ViewerIdentity,
    clear_wait: bool,
) -> Result<String, ApiErr> {
    let channel = non_empty_str(&task.body, "channel").map(str::to_string).or_else(|| {
        task.tags.iter().find_map(|t| t.strip_prefix(TAG_PREFIX_CHANNEL)).map(str::to_string)
    });
    let thread_id = non_empty_str(&task.body, "discussion_thread_id")
        .or_else(|| non_empty_str(&task.body, "thread_id"))
        .map(str::to_string);
    let outcome = reply_in_store(
        store,
        caller,
        ReplyReq {
            body: reply_text.to_string(),
            thread_id,
            node_id: Some(task.id.clone()),
            channel,
            ..Default::default()
        },
    )?;
    if clear_wait {
        if caller.is_human() {
            if let Some(h) = viewer.request_human() {
                if let Err(e) = resolve_human_reply_waits_in_store(store, caller, &outcome.message, &[h]) {
                    eprintln!("[ui] resolve_human_reply_waits (PATCH /api/tasks): {e}");
                }
            }
        }
        clear_viewer_waits(store, caller, task, viewer, WAIT_REASON_REPLIED)?;
    }
    Ok(outcome.message.id)
}
