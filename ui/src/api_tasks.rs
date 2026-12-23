//! Store-backed Unified Tasks HTTP API (`specs/tasks.md` §§5, 7.4, 10.1 M1.4):
//! - `GET  /api/tasks`
//! - `GET  /api/tasks/summary`
//! - `GET  /api/tasks/{id}`
//! - `POST /api/tasks`
//! - `PATCH /api/tasks/{id}`
//! - `POST /api/tasks/{id}/link`
//! - `POST /api/tasks/{id}/decide`
//! - `POST /api/tasks/organize`
//! - `POST /api/tasks/proposals/{id}/resolve`

use crate::api::{project_waiting_on, run_json_for_store, with_waiting_on_json};
use crate::api_inbox::{
    inbox_item_status, resolve_input_request_node_with_answer, summarize_inbox_node,
    validate_linked_inbox_answer,
};
use crate::api_ops::{
    extract_client_op_id, run_reserved_op_sync, OpExecOk, ReservedOpCtx, ReservedOpResult,
};
use crate::api_settings::{deep_merge_json_value, resolve_settings_paths};
use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::multistore::{extract_store_id_param, resolve_target_store, MountedStore};
use crate::plugins::{disabled_plugin_names_or_warn, load_plugin_config_root};
use crate::server::{blocking, json_ok, parse_req_json, ApiErr, AppState};
use crate::ServerConfig;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use impromptu_core::config::try_load_config_section;
use impromptu_core::plugin::resolve_named_plugin_group;
use impromptu_services::inbox::{
    acknowledge_digest_inbox_node, INBOX_KIND_DIGEST, INBOX_NODE_KIND,
};
use impromptu_store::backend::{StoreRead, StoreReadResult, MAX_SNAPSHOT_READS};
use impromptu_store::{sha256_hex_json, Caller, CommitOp, Node, NodeQuery, Store};
use impromptu_tasks::{
    evaluate_badge_from_nodes, has_tag, load_pending_proposals, parse_node_handle,
    read_dag_epoch_state, status_of_node, validate_task_id, BadgePreset, BadgeScope, BadgeTone,
    TaskBadgeConfig, TaskBadgeSummary, TaskCreateReq, TaskDecideAction, TaskDecideReq,
    TaskDefaultTab, TaskEngine, TaskGetReq, TaskLinkReq, TaskListReq, TaskListView,
    TaskOrganizeApplier, TaskOrganizeReq, TaskStatus, TaskUpdateReq, TasksConfig,
    ACTIVE_TASK_EXCLUDE_TAGS, EDGE_KIND_DEPENDS_ON, EDGE_KIND_DERIVED_FROM, EDGE_KIND_SUBTASK_OF,
    NODE_TAG_PAGE_LIMIT, PLUGIN_NAME, TAG_SUPERSEDED, TAG_TASK, TAG_TASK_PROPOSAL,
    TASKS_DAG_EPOCH_NODE_ID,
};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

const FAST_NODES_CLAMP: usize = 500;
const MAX_SUMMARY_TAG_ENTRIES: usize = NODE_TAG_PAGE_LIMIT;
const TERMINAL_TASK_EXCLUDE_TAGS: &[&str] =
    &[TaskStatus::Done.tag(), TaskStatus::Archived.tag()];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct TasksSummaryResponse {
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
}

fn strip_tasks_policy_and_envelope_keys(raw: &Value) -> Value {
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

/// Loads non-deleted nodes carrying `primary_tag` without any of `exclude_tags`, using a
/// single-RPC `NodeQuery` fast path below 500 matches and capping the `NodeTagEntries` fallback
/// at `max_entries` unique node IDs (reporting `truncated = true` when more entries exist).
fn load_nodes_by_tag_bounded(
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
        let Some(last) = entries.last() else {
            break;
        };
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

    let mut nodes = Vec::new();
    for chunk in ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        let results = match store.read(StoreRead::Snapshot { reads })? {
            StoreReadResult::Snapshot(snap) => snap.results,
            other => return Err(format!("unexpected Snapshot result: {other:?}")),
        };
        for res in results {
            if let StoreReadResult::Node(Some(node)) = res {
                if !node.deleted
                    && has_tag(&node.tags, primary_tag)
                    && !excl.iter().any(|t| has_tag(&node.tags, t))
                {
                    nodes.push(node);
                }
            }
        }
    }
    Ok((nodes, truncated))
}

type SubtaskMaps = (BTreeMap<String, String>, BTreeMap<String, BTreeSet<String>>);

/// Loads outgoing `subtask_of` edges strictly for the loaded `tasks` slice so `GET
/// /api/tasks/summary` skips historical edges on completed/archived tasks.
fn load_subtask_maps_for_tasks(store: &Store, tasks: &[Node]) -> Result<SubtaskMaps, String> {
    let mut parent_by_child = BTreeMap::new();
    let mut children_by_parent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for chunk in tasks.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|node| StoreRead::Edges {
                src: Some(node.id.clone()),
                dst: None,
                kind: Some(EDGE_KIND_SUBTASK_OF.to_string()),
            })
            .collect();
        let results = match store.read(StoreRead::Snapshot { reads })? {
            StoreReadResult::Snapshot(snap) => snap.results,
            other => return Err(format!("unexpected Snapshot result: {other:?}")),
        };
        for res in results {
            if let StoreReadResult::Edges(edges) = res {
                for edge in edges {
                    if let Some(pid) = parse_node_handle(&edge.dst) {
                        parent_by_child.insert(edge.src.clone(), pid.to_string());
                        children_by_parent.entry(pid.to_string()).or_default().insert(edge.src);
                    }
                }
            }
        }
    }
    Ok((parent_by_child, children_by_parent))
}

fn compute_tasks_summary(
    store: &Store,
    store_id: String,
    tasks_cfg: &TasksConfig,
    max_entries: usize,
) -> Result<TasksSummaryResponse, String> {
    let badge_cfg = &tasks_cfg.badge;
    if !tasks_cfg.enabled {
        let empty_parents = BTreeMap::new();
        let empty_children = BTreeMap::new();
        let mut badge =
            evaluate_badge_from_nodes(&[], &empty_parents, &empty_children, &[], badge_cfg);
        badge.hidden = true;
        return Ok(TasksSummaryResponse {
            ok: true,
            store_id,
            badge,
            scope: badge_cfg.scope,
            default_tab: tasks_cfg.default_tab,
            total: 0,
            needs_decision_count: 0,
            active_count: 0,
            open_count: 0,
            custom_count: None,
        });
    }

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

    let (tasks, tasks_truncated) =
        load_nodes_by_tag_bounded(store, TAG_TASK, exclude_tags, max_entries)?;
    let (parent_by_child, children_by_parent) = load_subtask_maps_for_tasks(store, &tasks)?;
    let (proposals, proposals_truncated) = if badge_cfg.include_proposals {
        load_nodes_by_tag_bounded(store, TAG_TASK_PROPOSAL, &[], max_entries)?
    } else {
        (Vec::new(), false)
    };

    let mut badge = evaluate_badge_from_nodes(
        &tasks,
        &parent_by_child,
        &children_by_parent,
        &proposals,
        badge_cfg,
    );
    badge.truncated = tasks_truncated || proposals_truncated;

    let count_for = |preset: BadgePreset| {
        if badge_cfg.preset == preset {
            return badge.count;
        }
        let preset_cfg = TaskBadgeConfig { preset, ..badge_cfg.clone() };
        evaluate_badge_from_nodes(
            &tasks,
            &parent_by_child,
            &children_by_parent,
            &proposals,
            &preset_cfg,
        )
        .count
    };

    let needs_decision_count = count_for(BadgePreset::NeedsDecision);
    let active_count = count_for(BadgePreset::Active);
    let open_count = count_for(BadgePreset::Open);
    let custom_count = (badge_cfg.preset == BadgePreset::Custom).then_some(badge.count);

    Ok(TasksSummaryResponse {
        ok: true,
        store_id,
        badge,
        scope: badge_cfg.scope,
        default_tab: tasks_cfg.default_tab,
        total: tasks.len(),
        needs_decision_count,
        active_count,
        open_count,
        custom_count,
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
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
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

    run_json_for_store(&s, sid.as_deref(), move |cfg, target| {
        let mut tasks_cfg = load_tasks_config_from_server(cfg)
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
        let summary =
            compute_tasks_summary(&target.store, target.store_id, &tasks_cfg, max_entries)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        Ok((StatusCode::OK, summary))
    })
    .await
}

const DEFAULT_TASK_LIST_LIMIT: usize = 100;
const MAX_TASK_LIST_LIMIT: usize = 500;
const MAX_TEXT_SNIPPET_CHARS: usize = 240;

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
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        other => Err(ApiErr::bad(format!("invalid boolean {field} '{other}'"))),
    }
}

fn snippet_chars(raw: &str, max_chars: usize) -> String {
    let t = raw.trim();
    if t.chars().count() <= max_chars {
        return t.to_string();
    }
    let mut s: String = t.chars().take(max_chars.saturating_sub(1)).collect();
    s.push('…');
    s
}

fn snapshot_nodes_map(store: &Store, ids: &[String]) -> Result<BTreeMap<String, Node>, String> {
    let unique: BTreeSet<String> = ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let ordered: Vec<String> = unique.into_iter().collect();
    let mut out = BTreeMap::new();
    for chunk in ordered.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|id| StoreRead::Node { id: id.clone() })
            .collect();
        let results = match store.read(StoreRead::Snapshot { reads })? {
            StoreReadResult::Snapshot(snap) => snap.results,
            other => return Err(format!("unexpected Snapshot result: {other:?}")),
        };
        for (id, res) in chunk.iter().zip(results.into_iter()) {
            if let StoreReadResult::Node(Some(node)) = res {
                out.insert(id.clone(), node);
            }
        }
    }
    Ok(out)
}

fn build_origin_entry(handle: &str, nodes: &BTreeMap<String, Node>) -> Value {
    let nid = parse_node_handle(handle).unwrap_or(handle.trim());
    match nodes.get(nid) {
        Some(node) if !node.deleted => {
            let title = node
                .body
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let text = node
                .body
                .get("text")
                .or_else(|| node.body.get("content"))
                .or_else(|| node.body.get("summary"))
                .and_then(Value::as_str)
                .map(|s| snippet_chars(s, MAX_TEXT_SNIPPET_CHARS))
                .filter(|s| !s.is_empty());
            let author = node
                .body
                .get("author")
                .or_else(|| node.body.get("sender"))
                .and_then(Value::as_str)
                .unwrap_or(&node.owner);
            json!({
                "handle": handle,
                "id": nid,
                "exists": true,
                "deleted": false,
                "title": title,
                "text": text,
                "author": author,
                "tags": node.tags,
            })
        }
        Some(_) => json!({
            "handle": handle,
            "id": nid,
            "exists": false,
            "deleted": true,
            "stub": "Origin message deleted",
        }),
        None => json!({
            "handle": handle,
            "id": nid,
            "exists": false,
            "deleted": false,
            "stub": "Origin message unavailable",
        }),
    }
}

fn build_prereq_entry(dep_id: &str, nodes: &BTreeMap<String, Node>) -> Value {
    match nodes.get(dep_id) {
        Some(node) if !node.deleted && has_tag(&node.tags, TAG_TASK) => {
            let st = status_of_node(node);
            let title = node
                .body
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(dep_id);
            json!({
                "id": dep_id,
                "exists": true,
                "deleted": false,
                "title": title,
                "status": st.as_str(),
                "state": if st == TaskStatus::Done { "done" } else { "unresolved" },
            })
        }
        Some(node) => json!({
            "id": dep_id,
            "exists": false,
            "deleted": node.deleted,
            "title": Value::Null,
            "status": Value::Null,
            "state": "missing",
        }),
        None => json!({
            "id": dep_id,
            "exists": false,
            "deleted": false,
            "title": Value::Null,
            "status": Value::Null,
            "state": "missing",
        }),
    }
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

pub(crate) async fn handle_get_tasks(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_query(&q)?;
    let target = resolve_target_store(&state, sid.as_deref())?;
    let cfg_path = state.cfg.config_path.clone();

    let q_str = |k: &str| query_str(&q, k);
    let (view, view_archive) = match q_str("view") {
        None => (TaskListView::Global, false),
        Some(raw) => match raw.to_ascii_lowercase().as_str() {
            "global" | "active" => (TaskListView::Global, false),
            "attention" => (TaskListView::Attention, false),
            "all" => (TaskListView::All, false),
            "archive" | "archived" => (TaskListView::All, true),
            _ => {
                return Err(ApiErr::bad(format!("invalid tasks view '{raw}'")));
            }
        },
    };
    let focus: Option<String> = match q_str("focus") {
        None => None,
        Some(raw) => Some(validate_task_id(raw).map_err(ApiErr::bad)?),
    };
    let scope_str: Option<String> = match q_str("scope") {
        None => None,
        Some(raw) => match raw.to_ascii_lowercase().as_str() {
            "leaves" | "roots" | "all" => Some(raw.to_ascii_lowercase()),
            _ => return Err(ApiErr::bad(format!("invalid scope '{raw}'"))),
        },
    };
    let status_filter: Option<TaskStatus> = match q_str("status") {
        None => None,
        Some(raw) => Some(
            serde_json::from_value(Value::String(raw.to_ascii_lowercase()))
                .map_err(|_| ApiErr::bad(format!("invalid task status '{raw}'")))?,
        ),
    };
    let include_archived: Option<bool> = match q_str("include_archived") {
        Some(raw) => Some(parse_bool_str("include_archived", raw)?),
        None => view_archive.then_some(true),
    };
    let effective_status = if view_archive && status_filter.is_none() {
        Some(TaskStatus::Archived)
    } else {
        status_filter
    };
    let search_q = q_str("q").map(str::to_string);
    let tag_filter = q_str("tag").map(str::to_string);
    let owner_filter = q_str("owner").map(str::to_string);
    let channel_filter = q_str("channel").map(str::to_string);
    let parent_filter = q_str("parent_id").map(str::to_string);
    let cursor_ts: Option<i64> = match q_str("cursor_ts") {
        None => None,
        Some(raw) => Some(
            raw.parse::<i64>()
                .map_err(|_| ApiErr::bad(format!("invalid cursor_ts '{raw}'")))?,
        ),
    };
    let cursor_id = q_str("cursor_id").map(str::to_string);
    let limit: usize = match q_str("limit") {
        None => DEFAULT_TASK_LIST_LIMIT,
        Some(raw) => {
            let n: usize = raw
                .parse()
                .map_err(|_| ApiErr::bad(format!("invalid limit '{raw}'")))?;
            if n == 0 || n > MAX_TASK_LIST_LIMIT {
                return Err(ApiErr::bad(format!(
                    "limit must be in 1..={MAX_TASK_LIST_LIMIT}, got {n}"
                )));
            }
            n
        }
    };
    let include_proposals: bool = match q_str("include_proposals") {
        Some(raw) => parse_bool_str("include_proposals", raw)?,
        None => matches!(view, TaskListView::Attention | TaskListView::All) && !view_archive,
    };

    let body = blocking(move || -> Result<Value, ApiErr> {
        ensure_tasks_enabled(&target.store, cfg_path.as_deref())?;
        let eng = TaskEngine::new(Arc::new(target.store.clone()));
        let list_req = TaskListReq {
            store: None,
            view: Some(view),
            focus,
            scope: scope_str,
            status: effective_status,
            tag: tag_filter,
            owner: owner_filter,
            reviewer: None,
            channel: channel_filter,
            parent_id: parent_filter,
            include_archived,
            q: search_q,
            cursor_ts,
            cursor_id,
            limit: Some(limit),
        };
        let resp = eng.list(list_req).map_err(map_task_err)?;
        let filtered_tasks = resp.tasks;

        // Batch-read edge sets + origin/prerequisite nodes for returned tasks.
        let subtask_edges = target
            .store
            .edge_list_kind(None, None, Some(EDGE_KIND_SUBTASK_OF))
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let dep_edges = target
            .store
            .edge_list_kind(None, None, Some(EDGE_KIND_DEPENDS_ON))
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let derived_edges = target
            .store
            .edge_list_kind(None, None, Some(EDGE_KIND_DERIVED_FROM))
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let mut parent_by_child: BTreeMap<String, String> = BTreeMap::new();
        let mut children_by_parent: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for e in subtask_edges {
            if let Some(pid) = parse_node_handle(&e.dst) {
                let pid_s = pid.to_string();
                parent_by_child.insert(e.src.clone(), pid_s.clone());
                children_by_parent
                    .entry(pid_s)
                    .or_default()
                    .push(e.src);
            }
        }
        let mut deps_by_src: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for e in dep_edges {
            if let Some(did) = parse_node_handle(&e.dst) {
                deps_by_src.entry(e.src).or_default().push(did.to_string());
            }
        }
        let mut origins_by_src: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for e in derived_edges {
            origins_by_src.entry(e.src).or_default().push(e.dst);
        }

        let proposals = if include_proposals {
            load_pending_proposals(&target.store)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
        } else {
            Vec::new()
        };

        let mut needed_node_ids: Vec<String> = Vec::new();
        for t in &filtered_tasks {
            if let Some(deps) = deps_by_src.get(&t.id) {
                needed_node_ids.extend(deps.iter().cloned());
            }
            if let Some(origs) = origins_by_src.get(&t.id) {
                for h in origs {
                    needed_node_ids.push(parse_node_handle(h).unwrap_or(h.trim()).to_string());
                }
            }
        }
        for p in &proposals {
            if let Some(arr) = p.body.get("member_ids").and_then(Value::as_array) {
                for m in arr {
                    if let Some(mid) = m.as_str() {
                        needed_node_ids.push(mid.to_string());
                    }
                }
            }
        }
        let nodes_map = snapshot_nodes_map(&target.store, &needed_node_ids)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let enriched_tasks: Vec<Value> = filtered_tasks
            .iter()
            .map(|t| {
                let mut v = serde_json::to_value(t).unwrap_or_else(|_| json!({}));
                let parent_id = parent_by_child.get(&t.id).cloned();
                let children_ids = children_by_parent.get(&t.id).cloned().unwrap_or_default();
                let depends_on = deps_by_src.get(&t.id).cloned().unwrap_or_default();
                let derived_from = origins_by_src.get(&t.id).cloned().unwrap_or_default();
                let origins: Vec<Value> = derived_from
                    .iter()
                    .map(|h| build_origin_entry(h, &nodes_map))
                    .collect();
                let prerequisites: Vec<Value> = depends_on
                    .iter()
                    .map(|d| build_prereq_entry(d, &nodes_map))
                    .collect();
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("parent_id".into(), json!(parent_id));
                    obj.insert("children_ids".into(), json!(children_ids));
                    obj.insert("depends_on".into(), json!(depends_on));
                    obj.insert("derived_from".into(), json!(derived_from));
                    obj.insert("origins".into(), json!(origins));
                    obj.insert("prerequisites".into(), json!(prerequisites));
                    obj.insert("waiting_on".into(), json!(project_waiting_on(&t.tags)));
                }
                v
            })
            .collect();

        let proposal_rows: Vec<Value> = proposals
            .iter()
            .map(|p| {
                let member_ids: Vec<String> = p
                    .body
                    .get("member_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let members: Vec<Value> = member_ids
                    .iter()
                    .map(|mid| match nodes_map.get(mid) {
                        Some(mn) if !mn.deleted => json!({
                            "id": mid,
                            "exists": true,
                            "title": mn.body.get("title").and_then(Value::as_str).unwrap_or(mid),
                            "status": status_of_node(mn).as_str(),
                        }),
                        _ => json!({
                            "id": mid,
                            "exists": false,
                            "title": Value::Null,
                            "status": Value::Null,
                        }),
                    })
                    .collect();
                json!({
                    "id": p.id,
                    "title": p.body.get("title").and_then(Value::as_str).unwrap_or(&p.id),
                    "rule": p.body.get("rule").and_then(Value::as_str).unwrap_or("cluster"),
                    "score": p.body.get("score").cloned().unwrap_or(Value::Null),
                    "area": p.body.get("area").cloned().unwrap_or(Value::Null),
                    "member_ids": member_ids,
                    "members": members,
                    "updated_at": p.updated_at,
                    "node_version": p.version,
                })
            })
            .collect();

        let dag_epoch = target
            .store
            .node_get(TASKS_DAG_EPOCH_NODE_ID)
            .ok()
            .flatten()
            .map(|n| read_dag_epoch_state(Some(&n)).0)
            .unwrap_or(0);

        Ok(json!({
            "ok": true,
            "store_id": target.store_id,
            "tasks": enriched_tasks,
            "total": resp.total,
            "next_cursor_ts": resp.next_cursor_ts,
            "next_cursor_id": resp.next_cursor_id,
            "proposals": proposal_rows,
            "dag_epoch": dag_epoch,
        }))
    })
    .await?;

    Ok(json_ok(StatusCode::OK, body))
}

pub(crate) async fn handle_get_task(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let task_id = validate_task_id(&raw_id).map_err(ApiErr::bad)?;
    let sid = extract_store_query(&q)?;
    let target = resolve_target_store(&state, sid.as_deref())?;
    let cfg_path = state.cfg.config_path.clone();

    let body = blocking(move || -> Result<Value, ApiErr> {
        ensure_tasks_enabled(&target.store, cfg_path.as_deref())?;
        let eng = TaskEngine::new(Arc::new(target.store.clone()));
        let resp = eng
            .get(TaskGetReq {
                store: None,
                task_id: task_id.clone(),
                include_timeline: Some(true),
                timeline_limit: Some(50),
            })
            .map_err(map_task_err)?;

        let mut needed_ids: Vec<String> = Vec::new();
        for h in &resp.derived_from {
            needed_ids.push(parse_node_handle(h).unwrap_or(h.trim()).to_string());
        }
        needed_ids.extend(resp.depends_on.iter().cloned());
        for b in &resp.readiness.blocking {
            needed_ids.push(b.node_id.clone());
        }
        let nodes_map = snapshot_nodes_map(&target.store, &needed_ids)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let origins: Vec<Value> = resp
            .derived_from
            .iter()
            .map(|h| build_origin_entry(h, &nodes_map))
            .collect();
        let prerequisites: Vec<Value> = resp
            .depends_on
            .iter()
            .map(|d| build_prereq_entry(d, &nodes_map))
            .collect();
        let parent_id = resp.ancestors.first().map(|a| a.id.clone());
        let children_ids: Vec<String> = resp.children.iter().map(|c| c.id.clone()).collect();

        let children: Vec<Value> = resp
            .children
            .iter()
            .map(|c| with_waiting_on_json(c, &c.tags))
            .collect::<Result<_, _>>()?;
        let ancestors: Vec<Value> = resp
            .ancestors
            .iter()
            .map(|a| with_waiting_on_json(a, &a.tags))
            .collect::<Result<_, _>>()?;

        Ok(json!({
            "ok": true,
            "store_id": target.store_id,
            "task": with_waiting_on_json(&resp.task, &resp.task.tags)?,
            "parent_id": parent_id,
            "children_ids": children_ids,
            "children": children,
            "ancestors": ancestors,
            "depends_on": resp.depends_on,
            "relates_to": resp.relates_to,
            "derived_from": resp.derived_from,
            "origins": origins,
            "prerequisites": prerequisites,
            "readiness": resp.readiness,
            "timeline": resp.timeline,
        }))
    })
    .await?;

    Ok(json_ok(StatusCode::OK, body))
}

pub(crate) async fn handle_post_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = require_trusted_caller(&headers, "mutate tasks")?;
    let input = TaskMutationInput::parse(caller, &headers, "task_create", &q, &raw_body)?;
    let req: TaskCreateReq = input.decode("task_create")?;
    impromptu_swarm::validate_waiting_tags(&req.tags).map_err(ApiErr::bad)?;
    let m = input.resolve(&state)?;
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
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let (m, task_id, req): (_, _, TaskUpdateReq) =
        parse_task_id_mutation(&state, &headers, &raw_id, "task_update", &q, &raw_body)?;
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
    let tasks_cfg = m.load_enabled_config().await?;
    let hash_payload = json!({ "op": "task_update", "id": &task_id, "body": &m.body });
    m.run_idempotent(&hash_payload, StatusCode::OK, move |store, caller, store_id| {
        let resp = TaskEngine::new(store).update(&caller, &tasks_cfg, req).map_err(map_task_err)?;
        Ok(json!({
            "ok": true,
            "store_id": store_id,
            "task": with_waiting_on_json(&resp.task, &resp.task.tags)?,
            "node_version": resp.node.version,
        }))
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
    let (m, task_id, req): (_, _, TaskDecideReq) =
        parse_task_id_mutation(&state, &headers, &raw_id, "task_decide", &q, &raw_body)?;
    m.ensure_enabled().await?;
    let hash_payload = json!({ "op": "task_decide", "id": &task_id, "body": &m.body });
    m.run_idempotent(&hash_payload, StatusCode::OK, move |store, caller, store_id| {
        let is_resolve = req.action == TaskDecideAction::Resolve;
        let req_inbox_id = req.inbox_id.clone();
        let answer_text = req.answer.clone().unwrap_or_default();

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

        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("store_id".into(), json!(store_id));
        out.insert("task".into(), with_waiting_on_json(&resp.task, &resp.task.tags)?);
        out.insert("inbox_synced".into(), json!(inbox_synced));
        if let Some(item) = inbox_item {
            out.insert("inbox_item".into(), item);
        }
        Ok(Value::Object(out))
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
    let action = match action_str.to_ascii_lowercase().as_str() {
        "accept" => impromptu_tasks::TaskOrganizeAction::Accept,
        "dismiss" => impromptu_tasks::TaskOrganizeAction::Dismiss,
        other => {
            return Err(ApiErr::bad(format!(
                "invalid proposal resolve action '{other}': expected 'accept' or 'dismiss'"
            )));
        }
    };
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
    for k in obj.keys() {
        if !matches!(k.as_str(), "action" | "title" | "expected_version") {
            return Err(ApiErr::bad(format!(
                "unknown field '{k}' in task_proposal_resolve body"
            )));
        }
    }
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
mod tests {
    use super::*;
    use crate::device_auth::{
        DeviceAuthStore, DeviceScope, PairStartInput, DEFAULT_PAIR_TTL_SECS,
    };
    use agent_test_common::http::raw_http;
    use impromptu_store::{human_caller, in_memory_store, open_store_path, Handle, NodePutReq};
    use impromptu_tasks::{BlockedKind, TAG_CANCELLED, TAG_CIRCUIT_OPEN, TAG_PARKED};
    use serde_json::json;

    fn put_node(store: &Store, id: &str, tags: &[&str], body: Value) {
        store
            .node_put(
                &human_caller(),
                NodePutReq {
                    id: Some(id.to_string()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    }

    async fn pair_device_bearer(
        addr: std::net::SocketAddr,
        auth_dir: &std::path::Path,
        instance_id: &str,
        scope: DeviceScope,
        label: &str,
    ) -> String {
        let cli_store = DeviceAuthStore::open(auth_dir).unwrap();
        let offer = cli_store
            .start_pairing(PairStartInput {
                principal: "human:owner".into(),
                scope,
                label: Some(label.into()),
                ttl_secs: DEFAULT_PAIR_TTL_SECS,
                base_url: None,
                instance_id: instance_id.to_string(),
            })
            .unwrap();
        let resp = raw_http(
            addr,
            "POST",
            "/api/auth/pair/exchange",
            &[("Content-Type", "application/json")],
            Some(&json!({ "code": offer.code, "platform": "android" }).to_string()),
        )
        .await;
        assert_eq!(resp.status, 200, "pair exchange failed: {}", resp.body());
        let body: Value = serde_json::from_str(resp.body()).unwrap();
        format!("Bearer {}", body["access_token"].as_str().unwrap())
    }

    #[tokio::test]
    async fn tasks_summary_route_covers_empty_populated_multistore_config_and_auth() {
        let tmp = tempfile::tempdir().unwrap();
        let primary_dir = tmp.path().join("primary");
        let secondary_dir = tmp.path().join("secondary");
        let auth_dir = tmp.path().join("auth");
        std::fs::create_dir_all(&primary_dir).unwrap();
        std::fs::create_dir_all(&secondary_dir).unwrap();
        let primary_db = primary_dir.join("store.db");
        let secondary_db = secondary_dir.join("store.db");
        let cfg_path = tmp.path().join("config.toml");

        let primary = open_store_path(&primary_db).unwrap();
        let secondary = open_store_path(&secondary_db).unwrap();

        let static_tok = "tasks-summary-static-secret";
        let static_hdr = format!("Bearer {static_tok}");
        let mut cfg = ServerConfig::new(&primary_db).with_store("secondary", &secondary_db);
        cfg.port = 0;
        cfg.poll_ms = 25;
        cfg.auth_token = Some(static_tok.into());
        cfg.device_auth = true;
        cfg.auth_dir = Some(auth_dir.clone());
        cfg.config_path = Some(cfg_path.clone());
        let srv = crate::start_server(cfg).await.unwrap();
        let addr = srv.addr();

        // Unauthenticated requests fail closed with 401.
        let unauth = raw_http(addr, "GET", "/api/tasks/summary", &[], None).await;
        assert_eq!(unauth.status, 401, "{}", unauth.body());

        // Both owner and read_only device tokens can GET; read_only cannot POST.
        let hello: Value =
            serde_json::from_str(raw_http(addr, "GET", "/api/hello", &[], None).await.body())
                .unwrap();
        let instance_id = hello["instance_id"].as_str().unwrap();
        let owner_hdr =
            pair_device_bearer(addr, &auth_dir, instance_id, DeviceScope::Owner, "Owner").await;
        let ro_hdr =
            pair_device_bearer(addr, &auth_dir, instance_id, DeviceScope::ReadOnly, "Viewer").await;

        let empty_resp = raw_http(
            addr,
            "GET",
            "/api/tasks/summary",
            &[("Authorization", &ro_hdr)],
            None,
        )
        .await;
        assert_eq!(empty_resp.status, 200, "{}", empty_resp.body());
        let empty: Value = serde_json::from_str(empty_resp.body()).unwrap();
        assert_eq!(empty["ok"], true);
        assert_eq!(empty["store_id"], "default");
        assert_eq!(empty["count"], 0);
        assert_eq!(empty["display"], "");
        assert_eq!(empty["hidden"], true);
        assert_eq!(empty["preset"], "in_progress");
        assert_eq!(empty["tone"], "accent");
        assert_eq!(empty["cap"], 99);
        assert_eq!(empty["aria_label"], "Tasks");
        assert_eq!(empty["in_progress_count"], 0);
        assert_eq!(empty["blocked_count"], 0);
        assert_eq!(empty["needs_decision_count"], 0);
        assert_eq!(empty["attention_count"], 0);
        assert_eq!(empty["proposal_count"], 0);
        assert_eq!(empty["active_count"], 0);
        assert_eq!(empty["open_count"], 0);
        assert_eq!(empty["truncated"], false);

        let ro_post = raw_http(
            addr,
            "POST",
            "/api/tasks/summary",
            &[("Authorization", &ro_hdr)],
            None,
        )
        .await;
        assert_eq!(ro_post.status, 403, "{}", ro_post.body());

        // Populate primary store: parent + child linked via subtask_of (untagged parent so edge
        // loading is exercised; no double-count), owner-blocked, circuit-open blocked, active,
        // todo, done, archived, superseded, and proposals.
        put_node(
            &primary,
            "parent-1",
            &[TAG_TASK, TaskStatus::NeedsDecision.tag()],
            json!({ "title": "Parent", "status": TaskStatus::NeedsDecision.as_str() }),
        );
        put_node(
            &primary,
            "child-1",
            &[TAG_TASK, TaskStatus::NeedsDecision.tag()],
            json!({ "title": "Child decision", "status": TaskStatus::NeedsDecision.as_str() }),
        );
        primary
            .edge_put_kind(
                &human_caller(),
                "child-1",
                &Handle::parse("node:parent-1").unwrap(),
                EDGE_KIND_SUBTASK_OF,
            )
            .unwrap();
        put_node(
            &primary,
            "t-owner",
            &[TAG_TASK, TaskStatus::Blocked.tag()],
            json!({
                "title": "Owner blocked",
                "status": TaskStatus::Blocked.as_str(),
                "blocked_kind": BlockedKind::Owner.as_str(),
            }),
        );
        put_node(
            &primary,
            "t-circuit",
            &[TAG_TASK, TaskStatus::Blocked.tag(), TAG_CIRCUIT_OPEN],
            json!({ "title": "Circuit open", "status": TaskStatus::Blocked.as_str() }),
        );
        put_node(
            &primary,
            "t-blocked-parked",
            &[TAG_TASK, TaskStatus::Blocked.tag(), TAG_PARKED],
            json!({ "title": "Parked blocked", "status": TaskStatus::Blocked.as_str() }),
        );
        put_node(
            &primary,
            "t-blocked-cancelled",
            &[TAG_TASK, TaskStatus::Blocked.tag(), TAG_CANCELLED],
            json!({ "title": "Cancelled blocked", "status": TaskStatus::Blocked.as_str() }),
        );
        put_node(
            &primary,
            "t-active",
            &[TAG_TASK, TaskStatus::InProgress.tag()],
            json!({ "title": "Active", "status": TaskStatus::InProgress.as_str() }),
        );
        put_node(
            &primary,
            "t-review",
            &[TAG_TASK, TaskStatus::InReview.tag()],
            json!({ "title": "Review", "status": TaskStatus::InReview.as_str() }),
        );
        put_node(
            &primary,
            "t-todo",
            &[TAG_TASK, TaskStatus::Todo.tag()],
            json!({ "title": "Todo", "status": TaskStatus::Todo.as_str() }),
        );
        put_node(
            &primary,
            "t-done",
            &[TAG_TASK, TaskStatus::Done.tag()],
            json!({ "title": "Done", "status": TaskStatus::Done.as_str() }),
        );
        put_node(
            &primary,
            "t-archived",
            &[TAG_TASK, TaskStatus::Archived.tag()],
            json!({ "title": "Archived", "status": TaskStatus::Archived.as_str() }),
        );
        put_node(
            &primary,
            "t-superseded",
            &[TAG_TASK, TaskStatus::NeedsDecision.tag(), TAG_SUPERSEDED],
            json!({ "title": "Superseded", "status": TaskStatus::NeedsDecision.as_str() }),
        );
        put_node(
            &primary,
            "prop-pending",
            &[TAG_TASK_PROPOSAL, "status:pending"],
            json!({ "title": "Group A" }),
        );
        put_node(
            &primary,
            "prop-accepted",
            &[TAG_TASK_PROPOSAL, "status:accepted"],
            json!({ "title": "Group B" }),
        );

        // Populate secondary store independently.
        put_node(
            &secondary,
            "sec-1",
            &[TAG_TASK, TaskStatus::InProgress.tag()],
            json!({ "title": "Secondary active", "status": TaskStatus::InProgress.as_str() }),
        );

        let pop_resp = raw_http(
            addr,
            "GET",
            "/api/tasks/summary?store_id=default",
            &[("Authorization", &owner_hdr)],
            None,
        )
        .await;
        assert_eq!(pop_resp.status, 200, "{}", pop_resp.body());
        let pop: Value = serde_json::from_str(pop_resp.body()).unwrap();
        // Default in_progress: t-active = 1 (t-review excluded); blocked: t-owner + t-circuit = 2
        // (t-blocked-parked & t-blocked-cancelled excluded).
        assert_eq!(pop["preset"], "in_progress");
        assert_eq!(pop["tone"], "accent");
        assert_eq!(pop["count"], 1);
        assert_eq!(pop["display"], "1");
        assert_eq!(pop["hidden"], false);
        assert_eq!(pop["aria_label"], "Tasks · 1 in progress");
        assert_eq!(pop["in_progress_count"], 1);
        assert_eq!(pop["blocked_count"], 2);
        // needs_decision: child-1 + t-owner + prop-pending = 3 (parent-1 & t-superseded excluded).
        assert_eq!(pop["needs_decision_count"], 3);
        // attention adds t-circuit = 4.
        assert_eq!(pop["attention_count"], 4);
        assert_eq!(pop["proposal_count"], 1);
        // active leaves: t-active + t-review = 2.
        assert_eq!(pop["active_count"], 2);
        // open leaves: child-1, t-owner, t-circuit, t-blocked-parked, t-blocked-cancelled, t-active, t-review, t-todo = 8.
        assert_eq!(pop["open_count"], 8);
        assert!(pop.get("custom_count").is_none());
        assert_eq!(pop["truncated"], false);

        // Secondary store isolation, unknown store_id (404), malformed store_id (400).
        let sec_resp = raw_http(
            addr,
            "GET",
            "/api/tasks/summary?store_id=secondary",
            &[("Authorization", &static_hdr)],
            None,
        )
        .await;
        assert_eq!(sec_resp.status, 200, "{}", sec_resp.body());
        let sec: Value = serde_json::from_str(sec_resp.body()).unwrap();
        assert_eq!(sec["store_id"], "secondary");
        assert_eq!(sec["count"], 1);
        assert_eq!(sec["in_progress_count"], 1);
        assert_eq!(sec["blocked_count"], 0);
        assert_eq!(sec["active_count"], 1);
        assert_eq!(sec["open_count"], 1);

        let missing = raw_http(
            addr,
            "GET",
            "/api/tasks/summary?store_id=no_such_store",
            &[("Authorization", &static_hdr)],
            None,
        )
        .await;
        assert_eq!(missing.status, 404, "{}", missing.body());

        let bad_sid = raw_http(
            addr,
            "GET",
            "/api/tasks/summary?store_id=bad/id",
            &[("Authorization", &static_hdr)],
            None,
        )
        .await;
        assert_eq!(bad_sid.status, 400, "{}", bad_sid.body());

        // [plugins.tasks.badge] config is honored (including custom terminal statuses & cap).
        std::fs::write(
            &cfg_path,
            "[plugins.tasks.badge]\npreset = \"custom\"\nstatuses = [\"done\", \"archived\"]\ncap = 1\ntone = \"ok\"\n",
        )
        .unwrap();
        let custom_resp = raw_http(
            addr,
            "GET",
            "/api/tasks/summary",
            &[("Authorization", &static_hdr)],
            None,
        )
        .await;
        assert_eq!(custom_resp.status, 200, "{}", custom_resp.body());
        let custom: Value = serde_json::from_str(custom_resp.body()).unwrap();
        assert_eq!(custom["preset"], "custom");
        assert_eq!(custom["count"], 2);
        assert_eq!(custom["custom_count"], 2);
        assert_eq!(custom["display"], "1+");
        assert_eq!(custom["tone"], "ok");
        assert_eq!(custom["open_count"], 8);

        // Disabled plugin returns 200 with hidden zero counts.
        std::fs::write(&cfg_path, "[plugins.tasks]\nenabled = false\n").unwrap();
        let disabled_resp = raw_http(
            addr,
            "GET",
            "/api/tasks/summary",
            &[("Authorization", &static_hdr)],
            None,
        )
        .await;
        assert_eq!(disabled_resp.status, 200, "{}", disabled_resp.body());
        let disabled: Value = serde_json::from_str(disabled_resp.body()).unwrap();
        assert_eq!(disabled["count"], 0);
        assert_eq!(disabled["in_progress_count"], 0);
        assert_eq!(disabled["blocked_count"], 0);
        assert_eq!(disabled["hidden"], true);
        assert_eq!(disabled["open_count"], 0);

        // Invalid [plugins.tasks.badge] config fails closed (500), never silently defaulting.
        std::fs::write(&cfg_path, "[plugins.tasks.badge]\ncap = 0\n").unwrap();
        let invalid_resp = raw_http(
            addr,
            "GET",
            "/api/tasks/summary",
            &[("Authorization", &static_hdr)],
            None,
        )
        .await;
        assert_eq!(invalid_resp.status, 500, "{}", invalid_resp.body());

        srv.shutdown().await;
    }

    #[test]
    fn tasks_summary_paginates_past_500_and_reports_truncation_at_cap() {
        let store = in_memory_store();
        let total = FAST_NODES_CLAMP + 5;
        for i in 0..total {
            put_node(
                &store,
                &format!("t-{i:04}"),
                &[TAG_TASK, TaskStatus::Todo.tag()],
                json!({ "title": format!("Task {i}"), "status": TaskStatus::Todo.as_str() }),
            );
        }
        let cfg = TasksConfig::default();

        let full = compute_tasks_summary(&store, "default".into(), &cfg, MAX_SUMMARY_TAG_ENTRIES)
            .unwrap();
        assert_eq!(full.open_count, total);
        assert!(!full.badge.truncated);

        let exact = compute_tasks_summary(&store, "default".into(), &cfg, total).unwrap();
        assert_eq!(exact.open_count, total);
        assert!(!exact.badge.truncated);

        let capped = compute_tasks_summary(&store, "default".into(), &cfg, total - 3).unwrap();
        assert_eq!(capped.open_count, total - 3);
        assert!(capped.badge.truncated);
    }
}
