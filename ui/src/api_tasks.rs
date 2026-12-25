//! Store-backed Unified Tasks HTTP API (`specs/tasks.md` §§5, 7.4, 10.1 M1.4):
//! - `GET  /api/tasks`
//! - `GET  /api/tasks/summary`
//! - `GET  /api/tasks/{id}`
//! - `POST /api/tasks`
//! - `PATCH /api/tasks/{id}`
//! - `POST /api/tasks/{id}/link`
//! - `POST /api/tasks/{id}/decide`
//! - `POST /api/tasks/{id}/nudge`
//! - `POST /api/tasks/organize`
//! - `POST /api/tasks/proposals/{id}/resolve`

use crate::api::{
    map_waiting_err, project_waiting_on, resolve_ui_trusted_context, with_waiting_on_json,
};
use crate::api_inbox::{
    inbox_item_status, resolve_input_request_node_with_answer, summarize_inbox_node,
    validate_linked_inbox_answer,
};
use crate::api_ops::{
    extract_client_op_id, run_reserved_op_sync, OpExecOk, ReservedOpCtx, ReservedOpResult,
};
use crate::api_settings::{deep_merge_json_value, resolve_settings_paths};
use crate::api_tasks_view::{
    append_waiting_legacy_goals, apply_task_verdict, clear_viewer_waits, open_decision_wait,
    parse_decision_wait_target, post_task_reply, post_task_unblock_nudge, ProjectionLoadOpts,
    TaskNudgeOpts, TaskProjectionCtx, ViewerIdentity,
};
use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::flywheel_index::EncodedPayload;
use crate::flywheel_rpc::{get_cached_pending_triage_contexts, is_flywheel_running};
use crate::multistore::{extract_store_id_param, resolve_target_store, MountedStore};
use crate::plugins::{
    disabled_plugin_names_or_warn, disabled_plugin_names_or_warn_with_stamp,
    load_plugin_config_root, DisabledPluginsStamp,
};
use crate::server::{blocking, json_ok, parse_req_json, ApiErr, AppState};
use crate::tasks_cache::{
    canonical_query_pairs, encode_json_payload, record_watched_if_prefixed, tasks_etag_response,
    TasksBuildResult, TasksCacheKey, TasksCacheMeta, TasksEndpoint, TasksPreBuildStamp,
    TasksValidateInput,
};
use crate::ServerConfig;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use impromptu_core::config::try_load_config_section;
use impromptu_core::plugin::resolve_named_plugin_group;
use impromptu_services::inbox::{
    acknowledge_digest_inbox_node, INBOX_KIND_DIGEST, INBOX_NODE_KIND,
};
use impromptu_store::{sha256_hex_json, Caller, CommitOp, Node, Store};
use impromptu_swarm::{
    is_pure_goal_node, load_node_thread_json, matches_wait_filter, parse_patch_wait_req,
    patch_legacy_goal, plan_waiting_tag_ops_async, project_legacy_goal_as_task_node,
    set_waiting_on_typed, validate_source_view, LegacyGoalPatch, LegacyGoalStatus,
    WAIT_REASON_DECIDED,
};
use impromptu_tasks::query::{
    assemble_tasks_summary, build_projected_task_get_resp, collect_detail_node_ids,
    collect_list_node_ids, defer_proposal_in_store, disabled_tasks_summary, finalize_triage_items,
    is_active_pending_proposal, paginate_task_nodes, parse_bool_param, plan_task_nudge_rbac_ops,
    record_future_expiry, resolve_live_activity_target, resolve_task_detail_threads,
    select_explore_workstreams, split_task_query_pairs, strip_tasks_policy_and_envelope_keys,
    task_thread_id, ExploreSelectInput, SummaryAssembleInput, TaskListQuery, TaskNudgeReq,
    TasksSummaryResponse, MAX_TASK_SNIPPET_CHARS,
};
use impromptu_tasks::{
    build_origin_entry, build_prereq_entry, build_proposal_row, collect_unresolved_dep_refs,
    deferred_until_ms_of, has_tag, is_snoozed, load_active_tasks, load_all_tasks,
    load_nodes_by_tag_bounded,
    load_pending_proposals, node_to_task, now_unix_ms, read_dag_epoch_state,
    resolve_blocker_for_node, snapshot_nodes_map, strip_raw_blocker_errors, validate_task_id,
    BadgePreset, BadgeScope, BadgeTone, BlockerWaitRef, TaskBlocker, TaskCreateReq,
    TaskDecideAction, TaskDecideReq, TaskEngine, TaskGetReq, TaskLinkReq, TaskListView,
    TaskOrganizeApplier, TaskOrganizeReq, TaskStatus, TaskUpdateReq, TasksConfig,
    ACTIVE_TASK_EXCLUDE_TAGS, NODE_TAG_PAGE_LIMIT, PLUGIN_NAME, TAG_SUPERSEDED, TAG_TASK,
    TAG_TASK_PROPOSAL, TASKS_DAG_EPOCH_NODE_ID,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

const MAX_SUMMARY_TAG_ENTRIES: usize = NODE_TAG_PAGE_LIMIT;
const MAX_THREAD_MESSAGES: usize = 30;
const TERMINAL_TASK_EXCLUDE_TAGS: &[&str] =
    &[TaskStatus::Done.tag(), TaskStatus::Archived.tag()];

fn load_tasks_config_from_server(cfg: &ServerConfig) -> Result<TasksConfig, String> {
    let paths = resolve_settings_paths(cfg);
    let mut merged: Option<Value> = None;
    for path in [paths.bundle_path.as_deref(), paths.user_path.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(obj) = load_plugin_config_root(Some(path))? {
            match merged {
                Some(ref mut dst) => deep_merge_json_value(dst, Value::Object(obj)),
                None => merged = Some(Value::Object(obj)),
            }
        }
    }
    let entry = resolve_named_plugin_group(
        merged.as_ref().and_then(Value::as_object),
        "agent",
        PLUGIN_NAME,
        true,
        None,
        None,
    )?;
    if !entry.enabled {
        return Ok(TasksConfig { enabled: false, ..TasksConfig::default() });
    }
    if entry.config.is_null() {
        return Ok(TasksConfig::default());
    }
    let cleaned = strip_tasks_policy_and_envelope_keys(&entry.config);
    let mut parsed = TasksConfig::from_value(&cleaned)?;
    parsed.enabled = true;
    Ok(parsed)
}

#[derive(serde::Serialize)]
pub(crate) struct TasksSummaryEnvelope {
    #[serde(flatten)]
    pub(crate) summary: TasksSummaryResponse,
    pub(crate) pending_tool_access_count: usize,
}
pub(crate) struct ComputedTasksSummary {
    pub(crate) envelope: TasksSummaryEnvelope,
    pub(crate) waiting_count: usize,
    pub(crate) waiting_for_me_count: usize,
    pub(crate) plugins_stamp: Option<DisabledPluginsStamp>,
    pub(crate) watched_node_ids: BTreeSet<String>,
    pub(crate) next_expiry_ms: Option<i64>,
    pub(crate) cacheable: bool,
}
pub(crate) fn compute_tasks_summary_for_server(
    cfg: &ServerConfig, store: &Store, store_id: String, viewer: &ViewerIdentity, now_ms: i64,
) -> Result<(bool, ComputedTasksSummary), ApiErr> {
    let tc = load_tasks_config_from_server(cfg).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let c = compute_tasks_summary_with_ctx(store, store_id, &tc, MAX_SUMMARY_TAG_ENTRIES, cfg.config_path.as_deref(), viewer, now_ms)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok((tc.enabled, c))
}

fn compute_tasks_summary_with_ctx(
    store: &Store,
    store_id: String,
    tasks_cfg: &TasksConfig,
    max_entries: usize,
    cfg_path: Option<&Path>,
    viewer: &ViewerIdentity,
    now_ms: i64,
) -> Result<ComputedTasksSummary, String> {
    if !tasks_cfg.enabled {
        return Ok(ComputedTasksSummary {
            envelope: TasksSummaryEnvelope {
                summary: disabled_tasks_summary(store_id, tasks_cfg),
                pending_tool_access_count: 0,
            },
            waiting_count: 0,
            waiting_for_me_count: 0,
            plugins_stamp: None,
            watched_node_ids: BTreeSet::new(),
            next_expiry_ms: None,
            cacheable: true,
        });
    }
    let (disabled, plugins_stamp) = disabled_plugin_names_or_warn_with_stamp(store, cfg_path);
    let badge_cfg = &tasks_cfg.badge;
    let include_terminal =
        badge_cfg.preset == BadgePreset::Custom && badge_cfg.statuses.iter().any(|s| s.is_terminal());
    let include_superseded =
        !badge_cfg.tags.none.iter().any(|t| t.eq_ignore_ascii_case(TAG_SUPERSEDED));
    let exclude_tags: &[&str] = if include_terminal {
        &[]
    } else if include_superseded {
        TERMINAL_TASK_EXCLUDE_TAGS
    } else {
        ACTIVE_TASK_EXCLUDE_TAGS
    };
    let (mut tasks, tasks_truncated) =
        load_nodes_by_tag_bounded(store, TAG_TASK, exclude_tags, max_entries)?;
    let active_waits =
        append_waiting_legacy_goals(store, &disabled, viewer, include_superseded, &mut tasks)?;
    let (done_nodes, done_truncated) = if include_terminal {
        (Vec::new(), false)
    } else {
        load_nodes_by_tag_bounded(store, TaskStatus::Done.tag(), &[], max_entries)?
    };
    let done_slice: &[Node] = if include_terminal { &tasks } else { &done_nodes };
    let proj = TaskProjectionCtx::load(
        store,
        &tasks,
        ProjectionLoadOpts {
            disabled_plugins: disabled,
            active_waits,
            tasks_cfg,
            viewer,
            include_reviews: false,
            include_peers: true,
            now_ms,
        },
    )?;
    let mut watched_node_ids = proj.watched_node_ids;
    let mut next_expiry_ms = proj.next_expiry_ms;
    for n in &done_nodes {
        record_watched_if_prefixed(&mut watched_node_ids, &n.id);
    }
    let (raw_proposals, proposals_truncated) = if badge_cfg.include_proposals {
        load_nodes_by_tag_bounded(store, TAG_TASK_PROPOSAL, &[], max_entries)?
    } else {
        (Vec::new(), false)
    };
    for p in &raw_proposals {
        record_watched_if_prefixed(&mut watched_node_ids, &p.id);
        record_future_expiry(&mut next_expiry_ms, deferred_until_ms_of(p), now_ms);
    }
    let proposals: Vec<Node> =
        raw_proposals.into_iter().filter(|p| is_active_pending_proposal(p, now_ms)).collect();
    let waiting_count = proj.waits_by_node.len();
    let waiting_for_me_count = proj.waits_by_node.values().filter(|ws| ws.iter().any(|w| viewer.matches_wait(w))).count();
    let pending_tool_access_count = proj.pending_approvals.len();
    // Route approval-only promoted task attentions through `peer_decision_count` so
    // `needs_you_counts.decision` keeps counting each promoted card once while
    // `assemble_tasks_summary` never double-counts them alongside `pending_tool_access_count`.
    let mut summary_attentions = proj.attentions;
    let promoted_approval_tasks = proj
        .approval_only_task_ids
        .iter()
        .filter(|id| summary_attentions.remove(*id).is_some())
        .count();
    let mut summary = assemble_tasks_summary(SummaryAssembleInput {
        store_id,
        tasks_cfg,
        tasks: &tasks,
        done_slice,
        proposals: &proposals,
        graph: &proj.graph,
        live_ids: &proj.live_ids,
        attentions: &summary_attentions,
        peer_decision_count: proj.inbox_decision_count + promoted_approval_tasks,
        peer_review_count: proj.inbox_review_count,
        peer_triage_count: proj.triage_items.len(),
        merge_train: proj.merge_train,
        truncated: tasks_truncated || proposals_truncated || done_truncated,
        now_ms,
    });
    if pending_tool_access_count > 0 {
        summary.needs_decision_count += pending_tool_access_count;
        summary.badge.attention_count += pending_tool_access_count;
        if matches!(badge_cfg.preset, BadgePreset::NeedsDecision | BadgePreset::Attention) {
            let c = summary.badge.count + pending_tool_access_count;
            summary.badge.count = c;
            summary.badge.hidden = c == 0;
            summary.badge.display = impromptu_tasks::format_nav_badge_count(c, badge_cfg.cap);
            summary.badge.aria_label = impromptu_tasks::badge_aria_label(badge_cfg.preset, c);
        }
    }
    let cacheable = proj.cacheable && plugins_stamp.is_some();
    Ok(ComputedTasksSummary {
        envelope: TasksSummaryEnvelope { summary, pending_tool_access_count },
        waiting_count,
        waiting_for_me_count,
        plugins_stamp,
        watched_node_ids,
        next_expiry_ms,
        cacheable,
    })
}

fn query_str<'a>(q: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    q.get(key).map(String::as_str).map(str::trim).filter(|v| !v.is_empty())
}

fn parse_badge_param<T: DeserializeOwned>(
    q: &HashMap<String, String>,
    key: &str,
) -> Result<Option<T>, ApiErr> {
    query_str(q, key)
        .map(|raw| {
            serde_json::from_value(Value::String(raw.to_ascii_lowercase()))
                .map_err(|_| ApiErr::bad(format!("invalid badge {key} '{raw}'")))
        })
        .transpose()
}

/// `GET /api/tasks/summary` — authenticated, store-scoped `TaskBadgeSummary` projection and
/// per-preset counts matching `[plugins.tasks.badge]` (with optional read-only query overrides).
pub(crate) async fn handle_get_tasks_summary(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let viewer = ViewerIdentity::from_request(&s.cfg, &headers);
    let sid = extract_store_query(&q)?;
    let _ = extract_store_id_param(&q, None)?;
    let preset_override: Option<BadgePreset> = parse_badge_param(&q, "preset")?;
    let scope_override: Option<BadgeScope> = parse_badge_param(&q, "scope")?;
    let tone_override: Option<BadgeTone> = parse_badge_param(&q, "tone")?;
    let cap_override: Option<usize> = match query_str(&q, "cap") {
        None => None,
        Some(raw) => {
            let n: usize =
                raw.parse().map_err(|_| ApiErr::bad(format!("invalid badge cap '{raw}'")))?;
            if !(1..=999).contains(&n) {
                return Err(ApiErr::bad(format!("badge cap must be in 1..=999, got {n}")));
            }
            Some(n)
        }
    };
    let include_proposals_override = query_str(&q, "include_proposals")
        .map(|raw| parse_bool_str("include_proposals", raw))
        .transpose()?;
    let include_owner_blocked_override = query_str(&q, "include_owner_blocked")
        .map(|raw| parse_bool_str("include_owner_blocked", raw))
        .transpose()?;
    let max_entries: usize = match q
        .get("scan_limit")
        .or_else(|| q.get("scan_cap"))
        .map(String::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        None => MAX_SUMMARY_TAG_ENTRIES,
        Some(raw) => {
            let n: usize = raw
                .parse()
                .map_err(|_| ApiErr::bad(format!("invalid scan_limit '{raw}'")))?;
            if n == 0 {
                return Err(ApiErr::bad("scan_limit must be >= 1"));
            }
            n.min(MAX_SUMMARY_TAG_ENTRIES)
        }
    };

    let target = resolve_target_store(&s, sid.as_deref())?;
    let cache_key = TasksCacheKey {
        store_path: target.store_path.clone(),
        store_id: target.store_id.clone(),
        endpoint: TasksEndpoint::Summary,
        viewer: viewer.cache_key(),
        query: canonical_query_pairs(q.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
    };
    let viewer_scope =
        crate::server::compute_viewer_etag_scope(&s.cfg, &headers, auth.as_ref().map(|e| &e.0));
    let store_id = target.store_id.clone();
    let (payload, store_uid) = s
        .read_cache
        .tasks
        .get_or_build_scoped(
            cache_key,
            || TasksValidateInput {
                cfg: s.cfg.clone(),
                store: target.store.clone(),
                store_path: target.store_path.clone(),
                flywheel_running: false,
            },
            || {
                let cfg = s.cfg.clone();
                let target = target.clone();
                let viewer = viewer.clone();
                blocking(move || {
                    let pre = TasksPreBuildStamp::capture(&cfg, &target.store, &target.store_path)?;
                    let mut tasks_cfg = load_tasks_config_from_server(&cfg)
                        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                    if let Some(p) = preset_override {
                        tasks_cfg.badge.preset = p;
                    }
                    if let Some(sc) = scope_override {
                        tasks_cfg.badge.scope = sc;
                    }
                    if let Some(t) = tone_override {
                        tasks_cfg.badge.tone = t;
                    }
                    if let Some(c) = cap_override {
                        tasks_cfg.badge.cap = c;
                    }
                    if let Some(ip) = include_proposals_override {
                        tasks_cfg.badge.include_proposals = ip;
                    }
                    if let Some(iob) = include_owner_blocked_override {
                        tasks_cfg.badge.include_owner_blocked = iob;
                    }
                    let computed = compute_tasks_summary_with_ctx(
                        &target.store,
                        target.store_id,
                        &tasks_cfg,
                        max_entries,
                        cfg.config_path.as_deref(),
                        &viewer,
                        pre.now_ms,
                    )
                    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                    let payload = encode_json_payload(&computed.envelope)?;
                    let meta = computed.cacheable.then_some(TasksCacheMeta {
                        pre,
                        plugins_stamp: computed.plugins_stamp,
                        watched_node_ids: computed.watched_node_ids,
                        next_expiry_ms: computed.next_expiry_ms,
                        invalidate_when_flywheel_running: false,
                    });
                    Ok(TasksBuildResult { payload, meta })
                })
            },
        )
        .await?;
    Ok(tasks_etag_response(&method, &headers, &store_id, &store_uid, &viewer_scope, payload))
}

fn extract_store_query(q: &HashMap<String, String>) -> Result<Option<String>, ApiErr> {
    match (query_str(q, "store_id"), query_str(q, "store")) {
        (Some(sa), Some(sb)) if sa != sb => Err(ApiErr::bad(format!(
            "conflicting store_id ('{sa}') and store ('{sb}') query parameters"
        ))),
        (a, b) => Ok(a.or(b).map(str::to_string)),
    }
}

fn take_body_store_field(obj: &mut Map<String, Value>, key: &str) -> Result<Option<String>, ApiErr> {
    let Some(v) = obj.remove(key) else {
        return Ok(None);
    };
    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Ok(Some(s.to_string()))
    } else if v.is_null() {
        Ok(None)
    } else {
        Err(ApiErr::bad(format!("{key} must be a string")))
    }
}

fn extract_store_from_query_and_body(
    q: &HashMap<String, String>,
    val: &mut Value,
) -> Result<Option<String>, ApiErr> {
    let q_sid = extract_store_query(q)?;
    let (body_store_id, body_store) = match val.as_object_mut() {
        Some(obj) => (
            take_body_store_field(obj, "store_id")?,
            take_body_store_field(obj, "store")?,
        ),
        None => (None, None),
    };
    let b_sid = match (body_store_id, body_store) {
        (Some(a), Some(b)) if a != b => {
            return Err(ApiErr::bad(format!(
                "conflicting store_id ('{a}') and store ('{b}') body fields"
            )));
        }
        (a, b) => a.or(b),
    };
    match (q_sid, b_sid) {
        (Some(a), Some(b)) if a != b => Err(ApiErr::bad(format!(
            "conflicting store_id query ('{a}') and body ('{b}')"
        ))),
        (a, b) => Ok(a.or(b)),
    }
}

fn ensure_tasks_enabled(store: &Store, cfg_path: Option<&Path>) -> Result<(), ApiErr> {
    if disabled_plugin_names_or_warn(store, cfg_path).contains(PLUGIN_NAME) {
        return Err(ApiErr::not_found("tasks plugin is disabled"));
    }
    Ok(())
}

fn load_tasks_config(cfg_path: Option<&Path>) -> Result<TasksConfig, ApiErr> {
    let Some(path) = cfg_path else {
        return Ok(TasksConfig::default());
    };
    let raw: Value = try_load_config_section(path, "plugins.tasks").map_err(|e| {
        ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("invalid [plugins.tasks] config: {e}"))
    })?;
    if raw.is_null() {
        return Ok(TasksConfig::default());
    }
    // Strip host policy and plugin envelope keys so `TasksConfig`'s `deny_unknown_fields` passes.
    TasksConfig::from_value(&strip_tasks_policy_and_envelope_keys(&raw)).map_err(|e| {
        ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("invalid [plugins.tasks] config: {e}"))
    })
}

fn map_task_err(err: String) -> ApiErr {
    let lower = err.to_ascii_lowercase();
    if lower.contains("not found") {
        ApiErr::not_found(err)
    } else if err.starts_with("PreconditionFailed:")
        || lower.contains("cas version conflict")
        || lower.contains("already exists")
        || lower.contains("already resolved")
        || lower.contains("already accepted")
        || lower.contains("already dismissed")
        || lower.contains("is not pending")
        || lower.contains("cycle")
        || lower.contains("deadlock")
        || lower.contains("open decision")
    {
        ApiErr(StatusCode::CONFLICT, err)
    } else if err.starts_with("PermissionDenied:")
        || lower.contains("not allowed to pass force=true")
        || lower.contains("not permitted")
        || lower.contains("only human")
        || lower.contains("only store")
        || lower.contains("permission denied")
    {
        ApiErr(StatusCode::FORBIDDEN, err)
    } else {
        ApiErr::bad(err)
    }
}

fn parse_bool_str(field: &str, raw: &str) -> Result<bool, ApiErr> {
    parse_bool_param(field, raw).map_err(ApiErr::bad)
}

pub(crate) fn project_node_blocker(
    node: &Node,
    awaiting_trust: bool,
    dep_ids: &[String],
    nodes: &BTreeMap<String, Node>,
    include_detail: bool,
) -> Option<TaskBlocker> {
    let waits = project_waiting_on(&node.tags);
    let wait_refs: Vec<BlockerWaitRef<'_>> = waits
        .iter()
        .map(|w| BlockerWaitRef { kind: w.kind.as_str(), id: w.id.as_str() })
        .collect();
    let dep_refs = collect_unresolved_dep_refs(dep_ids, nodes);
    resolve_blocker_for_node(node, awaiting_trust, &wait_refs, &dep_refs, include_detail)
}

fn require_trusted_caller(headers: &HeaderMap, action: &str) -> Result<Caller, ApiErr> {
    if is_http_untrusted(headers) {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            format!("permission denied: untrusted_data provenance cannot {action}"),
        ));
    }
    resolve_http_caller(headers)
}

fn get_live_node(store: &Store, id: &str) -> Result<Option<Node>, ApiErr> {
    store
        .node_get(id)
        .map(|n| n.filter(|n| !n.deleted))
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
}

struct TaskMutationInput {
    caller: Caller,
    store_id: Option<String>,
    client_op_id: Option<String>,
    body: Value,
}

impl TaskMutationInput {
    fn parse(
        caller: Caller,
        headers: &HeaderMap,
        op: &str,
        q: &HashMap<String, String>,
        raw_body: &Bytes,
    ) -> Result<Self, ApiErr> {
        let mut body: Value = parse_req_json(raw_body, op)?;
        let store_id = extract_store_from_query_and_body(q, &mut body)?;
        let client_op_id = extract_client_op_id(headers, &mut body, &[])?;
        Ok(Self { caller, store_id, client_op_id, body })
    }

    fn decode<T: DeserializeOwned>(&self, op: &str) -> Result<T, ApiErr> {
        serde_json::from_value(self.body.clone())
            .map_err(|e| ApiErr::bad(format!("invalid {op} JSON: {e}")))
    }

    fn resolve(self, state: &AppState) -> Result<TaskMutation<'_>, ApiErr> {
        let target = resolve_target_store(state, self.store_id.as_deref())?;
        Ok(TaskMutation {
            state,
            caller: self.caller,
            target,
            client_op_id: self.client_op_id,
            body: self.body,
        })
    }
}

fn parse_task_id_mutation<'a, T: DeserializeOwned>(
    state: &'a AppState,
    headers: &HeaderMap,
    raw_id: &str,
    op: &str,
    q: &HashMap<String, String>,
    raw_body: &Bytes,
) -> Result<(TaskMutation<'a>, String, T), ApiErr> {
    let caller = require_trusted_caller(headers, "mutate tasks")?;
    let task_id = validate_task_id(raw_id).map_err(ApiErr::bad)?;
    let mut input = TaskMutationInput::parse(caller, headers, op, q, raw_body)?;
    if let Some(obj) = input.body.as_object_mut() {
        if let Some(body_id) = obj.get("task_id").and_then(Value::as_str) {
            let trimmed = body_id.trim();
            if !trimmed.is_empty() && trimmed != task_id {
                return Err(ApiErr::bad(format!(
                    "body task_id '{trimmed}' does not match path task id '{task_id}'"
                )));
            }
        }
        obj.insert("task_id".into(), Value::String(task_id.clone()));
    }
    let req = input.decode(op)?;
    Ok((input.resolve(state)?, task_id, req))
}

struct TaskMutation<'a> {
    state: &'a AppState,
    caller: Caller,
    target: MountedStore,
    client_op_id: Option<String>,
    body: Value,
}

impl TaskMutation<'_> {
    async fn ensure_enabled(&self) -> Result<(), ApiErr> {
        let cfg_path = self.state.cfg.config_path.clone();
        let store = self.target.store.clone();
        blocking(move || ensure_tasks_enabled(&store, cfg_path.as_deref())).await
    }

    async fn load_enabled_config(&self) -> Result<TasksConfig, ApiErr> {
        let cfg_path = self.state.cfg.config_path.clone();
        let store = self.target.store.clone();
        blocking(move || {
            ensure_tasks_enabled(&store, cfg_path.as_deref())?;
            load_tasks_config(cfg_path.as_deref())
        })
        .await
    }

    async fn run_idempotent<F>(
        &self,
        hash_payload: &Value,
        ok_status: StatusCode,
        exec: F,
    ) -> Result<Response, ApiErr>
    where
        F: FnOnce(Arc<Store>, Caller, String) -> Result<Value, ApiErr> + Send + 'static,
    {
        let store_exec = Arc::new(self.target.store.clone());
        let caller_exec = self.caller.clone();
        let store_id = self.target.store_id.clone();
        let boot_id = self.state.boot_id.clone();
        let presence = Arc::clone(&self.state.presence);
        let client_op_id = self.client_op_id.clone();
        let req_hash = client_op_id.as_ref().map(|_| sha256_hex_json(hash_payload));
        let res = blocking(move || {
            let ctx = ReservedOpCtx {
                store: &store_exec,
                store_id: &store_id,
                caller: &caller_exec,
                boot_id: &boot_id,
                presence: &presence,
                client_op: client_op_id.as_deref().zip(req_hash.as_deref()),
            };
            run_reserved_op_sync(&ctx, || {
                let body = exec(Arc::clone(&store_exec), caller_exec.clone(), store_id.clone())?;
                Ok(OpExecOk::simple(ok_status, body))
            })
        })
        .await?;

        if matches!(res, ReservedOpResult::Executed { .. }) {
            self.state.read_cache.tasks.invalidate_store(&self.target.store_path);
            self.state.read_cache.invalidate_state();
        }
        let (status, body) = res.into_pair();
        Ok(json_ok(status, body))
    }

    async fn run_organize(
        &self,
        hash_payload: &Value,
        req: TaskOrganizeReq,
        proposal_id: Option<String>,
        expected_version: Option<u64>,
    ) -> Result<Response, ApiErr> {
        let org_cfg = self.load_enabled_config().await?.organize;
        self.run_idempotent(hash_payload, StatusCode::OK, move |store, caller, store_id| {
            if let (Some(pid), Some(exp)) = (proposal_id.as_deref(), expected_version) {
                let node = get_live_node(&store, pid)?
                    .ok_or_else(|| ApiErr::not_found(format!("proposal '{pid}' not found")))?;
                if node.version != exp {
                    return Err(ApiErr(
                        StatusCode::CONFLICT,
                        format!(
                            "CAS version conflict on proposal '{pid}': expected {exp}, got {}",
                            node.version
                        ),
                    ));
                }
            }
            let resp = TaskOrganizeApplier::handle_tool(&store, &caller, &org_cfg, req)
                .map_err(map_task_err)?;
            let mut out = serde_json::to_value(&resp)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("ok".into(), json!(true));
                obj.insert("store_id".into(), json!(store_id));
                if let Some(pid) = proposal_id {
                    obj.insert("proposal_id".into(), json!(pid));
                }
            }
            Ok(out)
        })
        .await
    }
}

enum TasksListStage {
    Ready(EncodedPayload),
    NeedsTriage {
        body: Value,
        triage_items: Vec<impromptu_tasks::TaskTriageItem>,
        disabled_plugins: BTreeSet<String>,
    },
}

async fn build_tasks_list(
    state: AppState,
    target: MountedStore,
    viewer: ViewerIdentity,
    query: TaskListQuery,
) -> Result<TasksBuildResult, ApiErr> {
    let cfg = state.cfg.clone();
    let triage_store = target.store.clone();
    let triage_store_path = target.store_path.clone();
    let (stage, mut meta) = blocking(move || -> Result<_, ApiErr> {
        let pre = TasksPreBuildStamp::capture(&cfg, &target.store, &target.store_path)?;
        let cfg_path = cfg.config_path.as_deref();
        let (disabled, plugins_stamp) =
            disabled_plugin_names_or_warn_with_stamp(&target.store, cfg_path);
        if disabled.contains(PLUGIN_NAME) {
            return Err(ApiErr::not_found("tasks plugin is disabled"));
        }
        let tasks_cfg = load_tasks_config_from_server(&cfg)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let now_ms = pre.now_ms;
        let mut raw_nodes = if query.needs_all_tasks() {
            load_all_tasks(&target.store)
        } else {
            load_active_tasks(&target.store)
        }
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let active_waits =
            append_waiting_legacy_goals(&target.store, &disabled, &viewer, false, &mut raw_nodes)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let proj = TaskProjectionCtx::load(
            &target.store,
            &raw_nodes,
            ProjectionLoadOpts {
                disabled_plugins: disabled,
                active_waits,
                tasks_cfg: &tasks_cfg,
                viewer: &viewer,
                include_reviews: true,
                include_peers: query.include_proposals,
                now_ms,
            },
        )
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let focus_subtree = query.focus_subtree(&proj.graph);
        let mut matched = Vec::new();
        for n in &raw_nodes {
            if proj.matches_list_query(&query, n, focus_subtree.as_ref(), &viewer)? {
                matched.push(n);
            }
        }

        let mut workstreams_json: Option<(Value, usize)> = None;
        if query.view == TaskListView::Explore {
            let matched_ids: BTreeSet<&str> = matched.iter().map(|n| n.id.as_str()).collect();
            let (visible_ws, completed_count, keep_ids) =
                select_explore_workstreams(ExploreSelectInput {
                    store: &target.store,
                    raw_nodes: &raw_nodes,
                    live_ids: &proj.live_ids,
                    graph: &proj.graph,
                    attentions: &proj.attentions,
                    unblocks_map: &proj.unblocks_map,
                    matched_ids: &matched_ids,
                    include_archived: query.include_archived,
                    include_completed: query.include_completed,
                    focus: query.focus.as_deref(),
                })
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            matched = raw_nodes.iter().filter(|n| keep_ids.contains(&n.id)).collect();
            workstreams_json = Some((json!(visible_ws), completed_count));
        }

        let (total, next_cursor_ts, next_cursor_id) =
            paginate_task_nodes(&mut matched, query.cursor_ts, query.cursor_id.as_deref(), query.limit);
        let mut watched_node_ids = proj.watched_node_ids.clone();
        let mut next_expiry_ms = proj.next_expiry_ms;
        let proposals = if query.include_proposals {
            let raw_proposals = load_pending_proposals(&target.store)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            for p in &raw_proposals {
                record_watched_if_prefixed(&mut watched_node_ids, &p.id);
                record_future_expiry(&mut next_expiry_ms, deferred_until_ms_of(p), now_ms);
            }
            raw_proposals.into_iter().filter(|p| !is_snoozed(p, None, now_ms)).collect()
        } else {
            Vec::new()
        };
        let mut needed_node_ids = collect_list_node_ids(&matched, &proposals, &proj.graph);
        for id in &needed_node_ids {
            record_watched_if_prefixed(&mut watched_node_ids, id);
        }
        needed_node_ids.push(TASKS_DAG_EPOCH_NODE_ID.to_string());
        let nodes_map = snapshot_nodes_map(&target.store, &needed_node_ids)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let enriched_tasks: Vec<Value> = matched
            .iter()
            .map(|n| proj.enrich_task_value(n, &nodes_map, false, &[]).map_err(map_task_err))
            .collect::<Result<_, _>>()?;
        let proposal_rows: Vec<Value> =
            proposals.iter().map(|p| build_proposal_row(p, &nodes_map)).collect();
        let dag_epoch = nodes_map
            .get(TASKS_DAG_EPOCH_NODE_ID)
            .map(|n| read_dag_epoch_state(Some(n)).0)
            .unwrap_or(0);

        let mut out = json!({
            "ok": true,
            "store_id": target.store_id,
            "tasks": enriched_tasks,
            "total": total,
            "next_cursor_ts": next_cursor_ts,
            "next_cursor_id": next_cursor_id,
            "proposals": proposal_rows,
            "triage_items": [],
            "inbox_items": proj.inbox_items,
            "pending_approvals": proj.pending_approvals,
            "pending_tool_access_count": proj.pending_approvals.len(),
            "merge_train": proj.merge_train,
            "default_defer_ms": tasks_cfg.sla.default_defer_ms,
            "nudge_enabled": proj.swarm_active,
            "dag_epoch": dag_epoch,
        });
        if let (Some((ws, completed_count)), Some(obj)) = (workstreams_json, out.as_object_mut()) {
            obj.insert("workstreams".into(), ws);
            obj.insert("completed_workstream_count".into(), json!(completed_count));
        }
        let meta = (proj.cacheable && plugins_stamp.is_some()).then_some(TasksCacheMeta {
            pre,
            plugins_stamp,
            watched_node_ids,
            next_expiry_ms,
            invalidate_when_flywheel_running: false,
        });
        let stage = if proj.triage_items.is_empty() {
            TasksListStage::Ready(encode_json_payload(&out)?)
        } else {
            TasksListStage::NeedsTriage {
                body: out,
                triage_items: proj.triage_items,
                disabled_plugins: proj.disabled_plugins,
            }
        };
        Ok((stage, meta))
    })
    .await?;

    let payload = match stage {
        TasksListStage::Ready(payload) => payload,
        TasksListStage::NeedsTriage {
            mut body,
            mut triage_items,
            disabled_plugins,
        } => {
            let wanted: Vec<(String, String)> = triage_items
                .iter()
                .filter_map(|it| {
                    it.expected_revision
                        .as_ref()
                        .map(|rev| (it.id.clone(), rev.clone()))
                })
                .collect();
            let lookup = get_cached_pending_triage_contexts(
                &state,
                &triage_store,
                &triage_store_path,
                &wanted,
            )
            .await;
            if !lookup.cacheable {
                meta = None;
            } else if lookup.invalidate_when_flywheel_running {
                if let Some(ref mut m) = meta {
                    m.invalidate_when_flywheel_running = true;
                }
            }
            let rpc_ctx = lookup.contexts;
            blocking(move || {
                finalize_triage_items(
                    &triage_store,
                    &mut triage_items,
                    &rpc_ctx,
                    &disabled_plugins,
                    crate::mvp_pages::is_valid_page_id,
                )
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("triage_items".into(), json!(triage_items));
                }
                encode_json_payload(&body)
            })
            .await?
        }
    };
    Ok(TasksBuildResult { payload, meta })
}

pub(crate) async fn handle_get_tasks(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Result<Response, ApiErr> {
    let (q, reason_filters) = split_task_query_pairs(pairs).map_err(ApiErr::bad)?;
    let sid = extract_store_query(&q)?;
    let target = resolve_target_store(&state, sid.as_deref())?;
    let viewer = ViewerIdentity::from_request(&state.cfg, &headers);
    let query_key = canonical_query_pairs(
        q.iter()
            .filter(|(k, _)| k.as_str() != "attention_reason")
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .chain(reason_filters.iter().map(|r| ("attention_reason", r.as_str()))),
    );
    let query = TaskListQuery::parse(&q, reason_filters).map_err(ApiErr::bad)?;
    if let Some(ref wf) = query.wait_filter {
        let _ = matches_wait_filter(wf, &[], |w| viewer.matches_wait(w)).map_err(ApiErr::bad)?;
    }

    let cache_key = TasksCacheKey {
        store_path: target.store_path.clone(),
        store_id: target.store_id.clone(),
        endpoint: TasksEndpoint::List,
        viewer: viewer.cache_key(),
        query: query_key,
    };
    let (viewer_scope, store_id) = (crate::server::compute_viewer_etag_scope(&state.cfg, &headers, auth.as_ref().map(|e| &e.0)), target.store_id.clone());
    let (payload, store_uid) = state.read_cache.tasks.get_or_build_scoped(
        cache_key,
        || TasksValidateInput { cfg: state.cfg.clone(), store: target.store.clone(), store_path: target.store_path.clone(), flywheel_running: is_flywheel_running(&state) },
        || build_tasks_list(state.clone(), target.clone(), viewer.clone(), query.clone()),
    ).await?;
    Ok(tasks_etag_response(&method, &headers, &store_id, &store_uid, &viewer_scope, payload))
}

pub(crate) async fn handle_get_task(
    State(state): State<AppState>, method: Method, headers: HeaderMap,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>,
    AxumPath(raw_id): AxumPath<String>, Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let (task_id, sid) = (validate_task_id(&raw_id).map_err(ApiErr::bad)?, extract_store_query(&q)?);
    let viewer = ViewerIdentity::from_request(&state.cfg, &headers);
    crate::server::run_conditional_json_for_store(&state, &method, &headers, auth.as_ref().map(|e| &e.0), sid.as_deref(), move |cfg, target| {
        let cfg_path = cfg.config_path.as_deref();
        let disabled = disabled_plugin_names_or_warn(&target.store, cfg_path);
        if disabled.contains(PLUGIN_NAME) {
            return Err(ApiErr::not_found("tasks plugin is disabled"));
        }
        let tasks_cfg = load_tasks_config_from_server(cfg)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let (resp, root_node) = match get_live_node(&target.store, &task_id)? {
            Some(goal) if is_pure_goal_node(&goal) => {
                let projected = project_legacy_goal_as_task_node(&target.store, &goal);
                let resp = build_projected_task_get_resp(&target.store, &projected, 50)
                    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                (resp, projected)
            }
            Some(node) => {
                let resp = TaskEngine::new(Arc::new(target.store.clone()))
                    .get(TaskGetReq {
                        store: None,
                        task_id: task_id.clone(),
                        include_timeline: Some(true),
                        timeline_limit: Some(50),
                    })
                    .map_err(map_task_err)?;
                (resp, node)
            }
            None => return Err(ApiErr::not_found(format!("task '{task_id}' not found"))),
        };
        let mut active_nodes = load_active_tasks(&target.store)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        if !active_nodes.iter().any(|n| n.id == root_node.id) {
            active_nodes.push(root_node.clone());
        }
        let proj = TaskProjectionCtx::load(
            &target.store,
            &active_nodes,
            ProjectionLoadOpts {
                disabled_plugins: disabled,
                active_waits: None,
                tasks_cfg: &tasks_cfg,
                viewer: &viewer,
                include_reviews: true,
                include_peers: false,
                now_ms: now_unix_ms(),
            },
        )
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let edges = proj.graph.edges_for(&task_id);

        let blocking_ids: Vec<&str> =
            resp.readiness.blocking.iter().map(|b| b.node_id.as_str()).collect();
        let mut needed_ids = collect_detail_node_ids(&edges, &blocking_ids);
        for cid in &edges.child_ids {
            if let Some(ds) = proj.graph.depends_on.get(cid) {
                needed_ids.extend(ds.iter().cloned());
            }
        }
        let nodes_map = snapshot_nodes_map(&target.store, &needed_ids)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let task_val = proj
            .enrich_task_value(&root_node, &nodes_map, true, &blocking_ids)
            .map_err(map_task_err)?;
        let origins: Vec<Value> = edges
            .derived_from
            .iter()
            .map(|h| build_origin_entry(h, &nodes_map, MAX_TASK_SNIPPET_CHARS))
            .collect();
        let prerequisites: Vec<Value> = edges
            .depends_on
            .iter()
            .map(|d| build_prereq_entry(d, &nodes_map))
            .collect();
        let unblocks: Vec<Value> = edges
            .unblocks
            .iter()
            .map(|d| build_prereq_entry(d, &nodes_map))
            .collect();
        let related: Vec<Value> = edges
            .relates_to
            .iter()
            .map(|d| build_prereq_entry(d, &nodes_map))
            .collect();
        let parent_id = edges.parent_id.clone().or_else(|| resp.ancestors.first().map(|a| a.id.clone()));
        let mut children: Vec<Value> = Vec::new();
        for cid in &edges.child_ids {
            if let Some(cn) = nodes_map.get(cid).filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)) {
                let cv = node_to_task(cn).map_err(map_task_err)?;
                let mut cj = with_waiting_on_json(&cv, &cv.tags)?;
                let cdeps: Vec<String> =
                    proj.graph.depends_on.get(cid).into_iter().flatten().cloned().collect();
                let cb = project_node_blocker(cn, false, &cdeps, &nodes_map, false);
                if let Some(obj) = cj.as_object_mut() {
                    strip_raw_blocker_errors(obj, &cv);
                    if let Some(b) = cb {
                        obj.insert("blocker".into(), json!(b));
                    }
                }
                children.push(cj);
            }
        }
        for child in &mut children {
            proj.graph.hydrate_superseded_by_json(child);
        }
        let mut ancestors: Vec<Value> = resp
            .ancestors
            .iter()
            .map(|a| with_waiting_on_json(a, &a.tags))
            .collect::<Result<_, _>>()?;
        if ancestors.is_empty() {
            if let Some(pn) = parent_id.as_deref().and_then(|p| nodes_map.get(p)).filter(|n| !n.deleted) {
                let pv = node_to_task(pn).map_err(map_task_err)?;
                ancestors.push(with_waiting_on_json(&pv, &pv.tags)?);
            }
        }
        let mut readiness = serde_json::to_value(&resp.readiness).unwrap_or_else(|_| json!({}));
        if let Some(ro) = readiness.as_object_mut() {
            let ub = proj.unblocks_map.get(&task_id).copied().unwrap_or(0);
            ro.insert("unblocks_count".into(), json!(ub.max(resp.readiness.unblocks_count)));
        }
        let threads = resolve_task_detail_threads(
            &target.store,
            &root_node,
            &edges.derived_from,
            &active_nodes,
            |tid| load_node_thread_json(&target.store, &root_node, tid, MAX_THREAD_MESSAGES),
        );
        let review_history = proj.reviews_by_task.get(&task_id).cloned().unwrap_or_default();

        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "task": task_val,
                "parent_id": parent_id,
                "children_ids": edges.child_ids,
                "children": children,
                "ancestors": ancestors,
                "depends_on": edges.depends_on,
                "relates_to": edges.relates_to,
                "related": related,
                "unblocks": unblocks,
                "derived_from": edges.derived_from,
                "edges": edges,
                "origins": origins,
                "prerequisites": prerequisites,
                "review_history": review_history,
                "thread_id": threads.thread_id,
                "discussion_thread_id": threads.thread_id,
                "thread_channel": threads.thread_channel,
                "shared_thread": threads.shared_thread,
                "thread": threads.thread,
                "activity_thread_id": threads.activity_thread_id,
                "activity_thread": threads.activity_thread,
                "readiness": readiness,
                "nudge_enabled": proj.swarm_active,
                "timeline": resp.timeline,
            }),
        ))
    },
    )
    .await
}

pub(crate) async fn handle_post_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth_ctx: Option<axum::Extension<crate::auth::AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = require_trusted_caller(&headers, "mutate tasks")?;
    let input = TaskMutationInput::parse(caller, &headers, "task_create", &q, &raw_body)?;
    let req_res = input.decode::<TaskCreateReq>("task_create");
    let m = input.resolve(&state)?;
    crate::flywheel_rpc::enforce_task_unpark_json_guard(
        &state.cfg, &m.target.store, &headers, auth_ctx.as_ref().map(|e| &e.0), &m.body,
    )?;
    let req: TaskCreateReq = req_res?;
    impromptu_swarm::validate_waiting_tags(&req.tags).map_err(ApiErr::bad)?;
    m.ensure_enabled().await?;
    let hash_payload = json!({ "op": "task_create", "body": &m.body });
    m.run_idempotent(&hash_payload, StatusCode::CREATED, move |store, caller, store_id| {
        let resp = TaskEngine::new(store).create(&caller, req).map_err(map_task_err)?;
        Ok(json!({
            "ok": true,
            "store_id": store_id,
            "task": with_waiting_on_json(&resp.task, &resp.task.tags)?,
            "created": true,
        }))
    })
    .await
}

pub(crate) async fn handle_patch_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth_ctx: Option<axum::Extension<crate::auth::AuthContext>>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = require_trusted_caller(&headers, "mutate tasks")?;
    let viewer = ViewerIdentity::from_request(&state.cfg, &headers);
    let task_id = validate_task_id(&raw_id).map_err(ApiErr::bad)?;
    let mut input = TaskMutationInput::parse(caller, &headers, "task_update", &q, &raw_body)?;
    let hash_body = input.body.clone();
    let (wait_req, reply_text, source_view, verdict_str, has_task_fields, has_goal_unsupported) =
        match input.body.as_object_mut() {
        Some(obj) => {
            if let Some(body_id) = obj.get("task_id").and_then(Value::as_str) {
                let trimmed = body_id.trim();
                if !trimmed.is_empty() && trimmed != task_id {
                    return Err(ApiErr::bad(format!(
                        "body task_id '{trimmed}' does not match path task id '{task_id}'"
                    )));
                }
            }
            let wr = obj
                .remove("waiting_on")
                .filter(|v| !v.is_null())
                .map(|v| parse_patch_wait_req(&task_id, v).map_err(map_waiting_err))
                .transpose()?;
            let reply = match obj.remove("reply") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    let t = s.trim();
                    if t.is_empty() {
                        return Err(ApiErr::bad("reply cannot be empty"));
                    }
                    Some(t.to_string())
                }
                Some(_) => return Err(ApiErr::bad("reply must be a string")),
            };
            let sv = match obj.remove("source_view") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(validate_source_view(&s).map_err(ApiErr::bad)?.to_string()),
                Some(_) => return Err(ApiErr::bad("source_view must be a string")),
            };
            if sv.is_some() && reply.is_none() {
                return Err(ApiErr::bad("source_view requires a non-empty reply"));
            }
            let verdict = match obj.remove("verdict") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
                Some(_) => return Err(ApiErr::bad("verdict must be a non-empty string")),
            };
            if obj.get("deferred_until_ms").is_some_and(Value::is_null) {
                obj.insert("deferred_until_ms".into(), json!(0));
            }
            obj.insert("task_id".into(), Value::String(task_id.clone()));
            let has_fields = obj.keys().any(|k| k != "task_id" && k != "expected_version");
            let goal_unsupported = verdict.is_some()
                || obj.iter().any(|(k, v)| {
                    !v.is_null()
                        && !matches!(
                            k.as_str(),
                            "task_id"
                                | "expected_version"
                                | "status"
                                | "comment"
                                | "deferred_until_ms"
                        )
                });
            (wr, reply, sv, verdict, has_fields, goal_unsupported)
        }
        None => (None, None, None, None, false, false),
    };
    let req_res = input.decode::<TaskUpdateReq>("task_update");
    let m = input.resolve(&state)?;
    crate::flywheel_rpc::enforce_task_unpark_json_guard(
        &state.cfg, &m.target.store, &headers, auth_ctx.as_ref().map(|e| &e.0), &hash_body,
    )?;
    let req: TaskUpdateReq = req_res?;
    if req.tags.is_some() || !req.add_tags.is_empty() || !req.remove_tags.is_empty() {
        let mut check_ops = Vec::new();
        if let Some(ref tags) = req.tags {
            let base = if tags.is_empty() { vec!["task".to_string()] } else { tags.clone() };
            check_ops.push(CommitOp::PutNode {
                id: Some(task_id.clone()),
                tags: base,
                owner: m.caller.principal.clone(),
                body: Value::Null,
            });
        }
        if !req.add_tags.is_empty() {
            check_ops.push(CommitOp::AddTags {
                id: task_id.clone(),
                tags: req.add_tags.clone(),
                actor: m.caller.principal.clone(),
            });
        }
        if !req.remove_tags.is_empty() {
            check_ops.push(CommitOp::RemoveTags {
                id: task_id.clone(),
                tags: req.remove_tags.clone(),
                actor: m.caller.principal.clone(),
            });
        }
        let sf = Some(m.target.store.scoped_state_fn(&m.caller.principal));
        impromptu_swarm::validate_waiting_before_commit_async(
            &m.caller.principal,
            &check_ops,
            &sf,
        )
        .await
        .map_err(ApiErr::bad)?;
    }
    if let Some(ref wr) = wait_req {
        let (rbac, tctx) = resolve_ui_trusted_context(&state.cfg, false, &m.caller)?;
        let actor = tctx.acting_principal().to_string();
        let sf = m.target.store.scoped_state_fn(&actor);
        let ops = plan_waiting_tag_ops_async(&actor, wr, &sf).await.map_err(map_waiting_err)?;
        rbac.validate_commit(&actor, &ops, &Value::Null, &Some(sf))
            .await
            .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;
    }
    let tasks_cfg = m.load_enabled_config().await?;
    let cfg_path = state.cfg.config_path.clone();
    let hash_payload = json!({ "op": "task_update", "id": &task_id, "body": hash_body });
    let has_ext = wait_req.is_some() || reply_text.is_some() || verdict_str.is_some();
    m.run_idempotent(&hash_payload, StatusCode::OK, move |store, caller, store_id| {
        let swarm_active = !disabled_plugin_names_or_warn(&store, cfg_path.as_deref()).contains("swarm");
        if wait_req.is_some() && !swarm_active {
            return Err(ApiErr(
                StatusCode::SERVICE_UNAVAILABLE,
                "waiting_on requires the swarm plugin to be enabled".into(),
            ));
        }
        if let Some(goal) = get_live_node(&store, &task_id)?.filter(is_pure_goal_node) {
            let extra: Vec<&str> = viewer.request_human().into_iter().collect();
            let (cur, reply_id) = patch_legacy_goal(
                &store,
                &caller,
                goal,
                LegacyGoalPatch {
                    expected_version: req.expected_version,
                    has_unsupported_fields: has_goal_unsupported,
                    status: req.status.and_then(|s| LegacyGoalStatus::parse(s.as_str())),
                    reply: reply_text.as_deref(),
                    source_view: source_view.as_deref(),
                    comment: req.comment.as_deref(),
                    deferred_until_ms: req.deferred_until_ms,
                    wait_req,
                    extra_human_handles: &extra,
                },
            )
            .map_err(map_waiting_err)?;
            let tv = node_to_task(&cur).map_err(map_task_err)?;
            let mut out = json!({
                "ok": true,
                "store_id": store_id,
                "task": with_waiting_on_json(&tv, &tv.tags)?,
                "node_version": cur.version,
            });
            if let (Some(rid), Some(obj)) = (reply_id, out.as_object_mut()) {
                obj.insert("reply_id".into(), json!(rid));
                if let Some(dtid) = task_thread_id(&cur) {
                    obj.insert("discussion_thread_id".into(), json!(dtid));
                }
            }
            return Ok(out);
        }
        let review_comment = req.comment.clone().or_else(|| reply_text.clone());
        let mut cur = if has_task_fields || !has_ext {
            if caller.principal == "store" {
                return Err(map_task_err(
                    "PermissionDenied: reserved principal 'store' cannot invoke task_update".into(),
                ));
            }
            let mut plan = TaskEngine::new(Arc::clone(&store))
                .plan_update(&caller, &tasks_cfg, &req, store.now_ms())
                .map_err(map_task_err)?;
            if plan.next_status.is_terminal() {
                let cur_waits = impromptu_swarm::collect_waiting_tags(&plan.prev_node.tags);
                let plan_waits = impromptu_swarm::collect_waiting_tags(&plan.tags);
                let has_attn = plan.tags.iter().any(|t| impromptu_swarm::is_attention_tag(t));
                if !cur_waits.is_empty() || !plan_waits.is_empty() || has_attn {
                    let delta =
                        impromptu_swarm::WaitTagDelta::from_sets(&cur_waits, &BTreeSet::new())
                            .map_err(ApiErr::bad)?;
                    for op in &mut plan.ops {
                        if let CommitOp::PutNode { id: Some(id), tags, .. } = op {
                            if id == &plan.task_id {
                                delta.apply_to_tags(tags);
                                tags.retain(|t| !impromptu_swarm::is_attention_tag(t));
                            }
                        }
                    }
                    if !delta.is_empty() {
                        let sources =
                            impromptu_swarm::load_waiting_tag_sources(&store, &plan.task_id);
                        let fallback = impromptu_swarm::node_wait_requester(&plan.prev_node);
                        plan.ops.extend(delta.event_ops(&impromptu_swarm::WaitEventCtx {
                            node_id: &plan.task_id,
                            actor: &caller.principal,
                            resolved_by: None,
                            open_reason: None,
                            resolve_reason: Some(impromptu_swarm::WAIT_REASON_CLOSED),
                            tag_sources: Some(&sources),
                            fallback_requester: fallback.as_deref(),
                            wake_via_lifecycle: false,
                        }));
                    }
                }
            }
            let res = store
                .commit_as(&caller, &plan.preconditions, &plan.ops)
                .map_err(|e| map_task_err(impromptu_tasks::format_commit_err(e)))?;
            res.nodes
                .into_iter()
                .rev()
                .find(|n| n.id == plan.task_id)
                .ok_or_else(|| map_task_err("missing updated task node".to_string()))?
        } else {
            let node = get_live_node(&store, &task_id)?
                .filter(|n| has_tag(&n.tags, TAG_TASK))
                .ok_or_else(|| ApiErr::not_found(format!("task '{task_id}' not found")))?;
            if let Some(exp) = req.expected_version {
                if node.version != exp {
                    return Err(ApiErr(
                        StatusCode::CONFLICT,
                        format!("PreconditionFailed: task '{task_id}' version is {}, expected {exp}", node.version),
                    ));
                }
            }
            node
        };
        if let Some(ref v) = verdict_str {
            cur = apply_task_verdict(
                &store,
                &caller,
                &cur,
                v,
                review_comment.as_deref(),
                &viewer,
                wait_req.is_none() && swarm_active,
            )?;
        }
        let mut reply_meta = None;
        if let Some(ref r) = reply_text {
            reply_meta = Some(post_task_reply(
                &store,
                &caller,
                &cur,
                r,
                source_view.as_deref(),
                &viewer,
                wait_req.is_none() && swarm_active,
            )?);
            cur = get_live_node(&store, &task_id)?.unwrap_or(cur);
        }
        if let Some(wr) = wait_req {
            set_waiting_on_typed(&store, &caller, wr).map_err(map_waiting_err)?;
            cur = get_live_node(&store, &task_id)?.unwrap_or(cur);
        }
        let mut tv = node_to_task(&cur).map_err(map_task_err)?;
        impromptu_tasks::hydrate_superseded_by_in_store(&store, &mut tv).map_err(map_task_err)?;
        let mut out = json!({
            "ok": true,
            "store_id": store_id,
            "task": with_waiting_on_json(&tv, &tv.tags)?,
            "node_version": cur.version,
        });
        if let (Some((rid, dtid)), Some(obj)) = (reply_meta, out.as_object_mut()) {
            obj.insert("reply_id".into(), json!(rid));
            obj.insert("discussion_thread_id".into(), json!(dtid));
        }
        Ok(out)
    })
    .await
}

pub(crate) async fn handle_post_task_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let (m, task_id, req): (_, _, TaskLinkReq) =
        parse_task_id_mutation(&state, &headers, &raw_id, "task_link", &q, &raw_body)?;
    m.ensure_enabled().await?;
    let hash_payload = json!({ "op": "task_link", "id": &task_id, "body": &m.body });
    m.run_idempotent(&hash_payload, StatusCode::OK, move |store, caller, store_id| {
        let resp = TaskEngine::new(store).link(&caller, req).map_err(map_task_err)?;
        Ok(json!({
            "ok": true,
            "store_id": store_id,
            "task": with_waiting_on_json(&resp.task, &resp.task.tags)?,
            "dag_epoch": resp.dag_epoch,
        }))
    })
    .await
}

pub(crate) async fn handle_post_task_decide(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let viewer = ViewerIdentity::from_request(&state.cfg, &headers);
    let cfg_path = state.cfg.config_path.clone();
    let (m, task_id, req): (_, _, TaskDecideReq) =
        parse_task_id_mutation(&state, &headers, &raw_id, "task_decide", &q, &raw_body)?;
    m.ensure_enabled().await?;
    let hash_payload = json!({ "op": "task_decide", "id": &task_id, "body": &m.body });
    m.run_idempotent(&hash_payload, StatusCode::OK, move |store, caller, store_id| {
        let is_resolve = req.action == TaskDecideAction::Resolve;
        let req_inbox_id = req.inbox_id.clone();
        let answer_text = req.answer.clone().unwrap_or_default();
        if !is_resolve {
            parse_decision_wait_target(req.decider.as_deref())?;
        }

        // Pre-flight check: if resolving a decision linked to a pending inbox item, require
        // a human caller and validate schema conformance before mutating the task so task +
        // inbox never diverge.
        if is_resolve && !answer_text.trim().is_empty() {
            if let Some(t_node) = get_live_node(&store, &req.task_id)? {
                let linked_iid = req_inbox_id
                    .as_deref()
                    .or_else(|| t_node.body.pointer("/decision/inbox_id").and_then(Value::as_str));
                if let Some(iid) = linked_iid {
                    validate_linked_inbox_answer(&store, &caller, iid, answer_text.trim())?;
                }
            }
        }

        let resp = TaskEngine::new(Arc::clone(&store))
            .decide(&caller, req)
            .map_err(map_task_err)?;

        let mut inbox_synced = false;
        let mut inbox_item: Option<Value> = None;
        if is_resolve {
            let effective_inbox_id = resp
                .task
                .decision_history
                .last()
                .and_then(|r| r.inbox_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(iid) = effective_inbox_id {
                if let Some(inode) = get_live_node(&store, iid)? {
                    let is_pending = inbox_item_status(&inode.body).eq_ignore_ascii_case("pending");
                    let sync_res = if is_pending && inode.has_tag(INBOX_KIND_DIGEST) {
                        Some(
                            acknowledge_digest_inbox_node(&store, &caller, iid, "acknowledge")
                                .map(|fresh| summarize_inbox_node(&fresh))
                                .map_err(|msg| {
                                    let code = if msg.to_ascii_lowercase().contains("already") {
                                        StatusCode::CONFLICT
                                    } else {
                                        StatusCode::INTERNAL_SERVER_ERROR
                                    };
                                    ApiErr(code, msg)
                                }),
                        )
                    } else if is_pending && inode.has_tag(INBOX_NODE_KIND) {
                        Some(resolve_input_request_node_with_answer(
                            &store,
                            &caller,
                            iid,
                            answer_text.trim(),
                        ))
                    } else {
                        None
                    };
                    match sync_res {
                        Some(Ok(item)) => {
                            inbox_synced = true;
                            inbox_item = Some(item);
                        }
                        Some(Err(ApiErr(StatusCode::CONFLICT, _))) => {
                            inbox_item =
                                get_live_node(&store, iid)?.as_ref().map(summarize_inbox_node);
                        }
                        Some(Err(err)) => return Err(err),
                        None => inbox_item = Some(summarize_inbox_node(&inode)),
                    }
                }
            }
        }

        let mut final_task = resp.task;
        if !disabled_plugin_names_or_warn(&store, cfg_path.as_deref()).contains("swarm") {
            if is_resolve {
                if caller.is_human() {
                    if let Some(cur) = get_live_node(&store, &final_task.id)? {
                        let _ = clear_viewer_waits(&store, &caller, &cur, &viewer, WAIT_REASON_DECIDED);
                    }
                    if let Some(mid) = final_task
                        .decision_history
                        .last()
                        .and_then(|r| r.message_id.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if let Some(mnode) = get_live_node(&store, mid)? {
                            let _ = clear_viewer_waits(
                                &store,
                                &caller,
                                &mnode,
                                &viewer,
                                WAIT_REASON_DECIDED,
                            );
                        }
                    }
                }
            } else if let Some(ref dec) = final_task.decision {
                let reason = dec.why_blocked.as_deref().or(Some(dec.question.as_str()));
                open_decision_wait(
                    &store,
                    &caller,
                    &final_task.id,
                    dec.decider.as_deref(),
                    reason,
                )?;
            }
            if let Some(fresh) = get_live_node(&store, &final_task.id)? {
                if let Ok(tv) = node_to_task(&fresh) {
                    final_task = tv;
                }
            }
        }
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("store_id".into(), json!(store_id));
        out.insert("task".into(), with_waiting_on_json(&final_task, &final_task.tags)?);
        out.insert("inbox_synced".into(), json!(inbox_synced));
        if let Some(item) = inbox_item {
            out.insert("inbox_item".into(), item);
        }
        Ok(Value::Object(out))
    })
    .await
}

fn require_nudge_swarm_enabled(
    store: &Store,
    cfg_path: Option<&Path>,
) -> Result<BTreeSet<String>, ApiErr> {
    let disabled = disabled_plugin_names_or_warn(store, cfg_path);
    if disabled.contains("swarm") {
        return Err(ApiErr(
            StatusCode::SERVICE_UNAVAILABLE,
            "unblock nudge requires the swarm plugin to be enabled".into(),
        ));
    }
    Ok(disabled)
}

pub(crate) async fn handle_post_task_nudge(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let viewer = ViewerIdentity::from_request(&state.cfg, &headers);
    let (m, task_id, req): (_, _, TaskNudgeReq) =
        parse_task_id_mutation(&state, &headers, &raw_id, "task_nudge", &q, &raw_body)?;
    let cfg_path = state.cfg.config_path.clone();
    let (pre_store, pre_id, pre_cfg) = (m.target.store.clone(), req.task_id, cfg_path.clone());
    let (tasks_cfg, target_channel) = blocking(move || {
        ensure_tasks_enabled(&pre_store, pre_cfg.as_deref())?;
        let tasks_cfg = load_tasks_config(pre_cfg.as_deref())?;
        require_nudge_swarm_enabled(&pre_store, pre_cfg.as_deref())?;
        let Some(task) = get_live_node(&pre_store, &pre_id)?.filter(|n| has_tag(&n.tags, TAG_TASK))
        else {
            return Ok((tasks_cfg, None));
        };
        let (_, ch) = resolve_live_activity_target(&pre_store, &task)?;
        let canon = impromptu_swarm::canonical_channel_for_store(&pre_store, ch.as_deref())?;
        Ok((tasks_cfg, Some(canon)))
    })
    .await?;

    let (rbac, tctx) = resolve_ui_trusted_context(&state.cfg, false, &m.caller)?;
    let actor = tctx.acting_principal().to_string();
    let sf = m.target.store.scoped_state_fn(&actor);
    let ch = target_channel.as_deref().unwrap_or("main");
    let check_ops = plan_task_nudge_rbac_ops(&task_id, &actor, ch, now_unix_ms());
    rbac.validate_commit(&actor, &check_ops, &Value::Null, &Some(sf))
        .await
        .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;

    let presence = Arc::clone(&state.presence);
    let hash_payload = json!({ "op": "task_nudge", "id": &task_id, "body": &m.body });
    m.run_idempotent(&hash_payload, StatusCode::OK, move |store, caller, store_id| {
        let mtx = presence.acquire_dedupe_lock(&store_id, &format!("task_nudge:{task_id}"));
        let _guard = mtx.lock().unwrap_or_else(|e| e.into_inner());
        let disabled = require_nudge_swarm_enabled(&store, cfg_path.as_deref())?;
        let task = get_live_node(&store, &task_id)?
            .filter(|n| has_tag(&n.tags, TAG_TASK))
            .ok_or_else(|| ApiErr::not_found(format!("task '{task_id}' not found")))?;
        post_task_unblock_nudge(
            &store,
            &caller,
            TaskNudgeOpts {
                store_id: &store_id,
                task: &task,
                tasks_cfg: &tasks_cfg,
                viewer: &viewer,
                disabled_plugins: disabled,
                now_ms: now_unix_ms(),
            },
        )
    })
    .await
}

pub(crate) async fn handle_post_tasks_organize(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = require_trusted_caller(&headers, "organize tasks")?;
    let input = TaskMutationInput::parse(caller, &headers, "task_organize", &q, &raw_body)?;
    let req: TaskOrganizeReq = input.decode("task_organize")?;
    let m = input.resolve(&state)?;
    let hash_payload = json!({ "op": "task_organize", "body": &m.body });
    m.run_organize(&hash_payload, req, None, None).await
}

pub(crate) async fn handle_post_task_proposal_resolve(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(proposal_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = require_trusted_caller(&headers, "resolve task proposals")?;
    let proposal_id = validate_task_id(&proposal_id).map_err(ApiErr::bad)?;
    let input = TaskMutationInput::parse(caller, &headers, "task_proposal_resolve", &q, &raw_body)?;
    let obj = input
        .body
        .as_object()
        .ok_or_else(|| ApiErr::bad("task_proposal_resolve body must be a JSON object"))?;
    let action_str = obj
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or_else(|| {
            ApiErr::bad("task_proposal_resolve requires action ('accept' or 'dismiss')")
        })?;
    let action_lc = action_str.to_ascii_lowercase();
    let title = match obj.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(ApiErr::bad("proposal resolve title must be a string")),
    };
    let expected_version = match obj.get("expected_version") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            ApiErr::bad("proposal resolve expected_version must be a non-negative integer")
        })?),
    };
    let deferred_until_ms = match obj.get("deferred_until_ms") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => Some(
            n.as_i64().ok_or_else(|| ApiErr::bad("deferred_until_ms must be an integer"))?,
        ),
        Some(_) => return Err(ApiErr::bad("deferred_until_ms must be an integer")),
    };
    for k in obj.keys() {
        if !matches!(k.as_str(), "action" | "title" | "expected_version" | "deferred_until_ms") {
            return Err(ApiErr::bad(format!(
                "unknown field '{k}' in task_proposal_resolve body"
            )));
        }
    }
    if action_lc == "defer" {
        let m = input.resolve(&state)?;
        let default_defer = m.load_enabled_config().await?.sla.default_defer_ms;
        let hash_payload = json!({
            "op": "task_proposal_resolve",
            "proposal_id": &proposal_id,
            "body": &m.body,
        });
        return m
            .run_idempotent(&hash_payload, StatusCode::OK, move |store, caller, store_id| {
                let node = get_live_node(&store, &proposal_id)?
                    .filter(|n| has_tag(&n.tags, TAG_TASK_PROPOSAL))
                    .ok_or_else(|| ApiErr::not_found(format!("proposal '{proposal_id}' not found")))?;
                let until = defer_proposal_in_store(
                    &store,
                    &caller,
                    &node,
                    expected_version,
                    deferred_until_ms,
                    default_defer,
                )
                .map_err(map_task_err)?;
                Ok(json!({
                    "ok": true,
                    "store_id": store_id,
                    "proposal_id": proposal_id,
                    "deferred_until_ms": until,
                }))
            })
            .await;
    }
    let action = match action_lc.as_str() {
        "accept" => impromptu_tasks::TaskOrganizeAction::Accept,
        "dismiss" | "reject" => impromptu_tasks::TaskOrganizeAction::Dismiss,
        other => {
            return Err(ApiErr::bad(format!(
                "invalid proposal resolve action '{other}': expected 'accept', 'dismiss', or 'defer'"
            )));
        }
    };
    let req = TaskOrganizeReq {
        store: None,
        action: Some(action),
        proposal_id: Some(proposal_id.clone()),
        title,
        dry_run: None,
    };
    let m = input.resolve(&state)?;
    let hash_payload = json!({
        "op": "task_proposal_resolve",
        "proposal_id": &proposal_id,
        "body": &m.body,
    });
    m.run_organize(&hash_payload, req, Some(proposal_id), expected_version).await
}

#[cfg(test)]
#[path = "api_tasks_test.rs"]
mod tests;
