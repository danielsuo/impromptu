//! JSON HTTP endpoint handlers over [`impromptu_store::Store`] for `store-ui`.

use crate::api_agents::{
    collect_plugin_model_catalog, delete_agent_in_store, handle_delete_agent,
    handle_delete_role_pool, handle_get_agent, handle_get_agents, handle_get_models_catalog,
    handle_get_role_pools, handle_patch_agent, handle_post_agents, handle_post_role_pool_action,
    handle_post_role_pool_model, resolve_and_validate_model, resolve_supervisor_target,
};
use crate::api_artifacts::{
    handle_delete_artifact, handle_get_artifact, handle_get_artifacts, handle_patch_artifact,
    handle_post_artifact,
};
use crate::api_attachments::{
    handle_get_attachment_source_items, handle_get_attachment_sources,
    handle_get_recent_attachments, handle_post_attachment_source_attach,
    handle_post_attachment_source_upload,
};
use crate::api_blobs::{
    handle_get_blob, handle_head_blob, handle_post_blob, MAX_BLOB_BODY_LIMIT,
    MAX_RPC_ATTACHMENT_BODY_LIMIT,
};
use crate::api_friction::{
    handle_get_friction, handle_post_friction_crystallize, handle_post_friction_dismiss,
};
use crate::api_inbox::{handle_get_inbox, handle_post_inbox_respond};
use crate::api_onboarding::{handle_get_onboarding, handle_post_onboarding};
use crate::api_presence::{handle_get_presence, handle_post_presence, reply_payload_hash};
use crate::api_reactions::{
    allowed_reaction_actors, handle_delete_node_reaction, handle_get_node_reactions,
    handle_get_reaction_catalog, handle_post_node_reaction,
};
use crate::api_threads::{
    handle_get_thread_branches, handle_get_thread_lineage, handle_post_thread_fork,
};
use crate::api_config::{handle_get_config, handle_get_config_schema, handle_post_config};
use crate::api_settings::{handle_get_settings, handle_get_settings_raw, handle_patch_settings};
use crate::api_inspect::{
    handle_get_inspect, handle_post_inspect_dry_run, handle_post_inspect_scratch,
};
use crate::api_feed::{
    handle_delete_channel, handle_get_channel, handle_get_channels, handle_get_feed,
    handle_patch_channel, handle_post_channels,
};
use crate::api_flywheel_health_hot::{handle_get_flywheel_health, handle_post_flywheel_health_run};
use crate::api_flywheel_hot::handle_get_flywheel_dashboard;
use crate::flywheel_rpc::{handle_get_flywheel_triage, handle_post_flywheel_triage};
use crate::api_observatory::{
    collect_quota_summary_bytes_swr, collect_usage_events_json, collect_usage_query_bytes_swr,
    OwnedUsageQueryParams, QuotaSummaryParams, UsageGroupBy,
};
use crate::api_ops::{
    bounded_op_outcome, extract_client_op_id, handle_delete_plugin, handle_get_op_status,
    handle_get_plugin_graph, handle_get_plugin_graph_check, handle_get_plugin_widget,
    handle_get_plugin_widget_tables, handle_get_plugins, handle_patch_plugin_group_config,
    handle_post_plugin_graph_check, handle_post_plugin_group_toggle, handle_post_plugin_restart,
    handle_post_plugin_toggle, handle_post_plugin_widget_action, handle_post_plugin_widget_store,
    handle_post_plugins, handle_post_restart, handle_post_update_check, handle_post_upgrade,
    idempotency_mismatch_pair, resolve_client_op_id, run_reserved_op_sync, OpExecOk, ReservedOpCtx,
};
use crate::api_skills::{
    handle_delete_agent_skills, handle_delete_skill_path, handle_get_skill_content,
    handle_get_skill_paths, handle_post_agent_skills, handle_post_skill_path_toggle,
    handle_post_skill_paths, require_agent,
};
use crate::api_tags::{
    handle_get_tags, handle_get_tags_similar, handle_post_tags, handle_post_tags_apply,
    handle_post_tags_merge,
};
use crate::api_tasks::{
    handle_get_task, handle_get_tasks, handle_get_tasks_summary, handle_patch_task,
    handle_post_task, handle_post_task_decide, handle_post_task_link,
    handle_post_task_proposal_resolve, handle_post_tasks_organize,
};
use crate::auth::{handle_get_auth_status, handle_post_auth_login, handle_post_auth_logout};
use crate::multistore::{
    extract_and_strip_store_id, extract_store_id_param, handle_get_state, handle_get_stores,
    handle_post_store, resolve_target_store, MountedStore,
};
use crate::auth::resolve_http_caller;
use crate::server::{blocking, json_ok, parse_req_json, parse_u64, req_str, ApiErr, AppState};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::{body::Bytes, response::Response, routing::*, Router};
use impromptu_store::{backend::next_node_id, epoch_now_ms as now_epoch_ms, *};
pub(crate) use impromptu_swarm::{project_wait_targets, project_waiting_on, project_waiting_on_with_entries};
use impromptu_swarm::{
    actor_get, actor_patch_spec, actor_to_ui_json, agent_list, collect_registered_agent_types,
    default_ui_order_for_type, list_active_waits, plan_waiting_tag_ops_async, reply_in_store,
    require_canonical_write_edge_kind, set_waiting_on_typed, steer_in_store,
    validate_waiting_before_commit_async, validate_waiting_tags, Actor, AgentTypeId,
    ConversationMessage, ReplyReq, SetWaitingOnReq, SteerReq, WaitingError,
    DEFAULT_AGENT_TYPE_UI_ORDER, EDGE_KIND_ABOUT, EDGE_KIND_REPLIES_TO, EVENT_KIND_STEER,
    NOTE_TAG, TAG_PREFIX_ROLE,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(crate) fn with_waiting_on_json<T: Serialize>(item: &T, tags: &[String]) -> Result<Value, ApiErr> {
    let mut val = serde_json::to_value(item).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(obj) = val.as_object_mut() { obj.insert("waiting_on".into(), json!(project_waiting_on(tags))); }
    Ok(val)
}

#[derive(Deserialize)]
struct CommitReq {
    #[serde(default)]
    preconditions: Vec<Precondition>,
    ops: Vec<CommitOp>,
    #[serde(default)]
    client_op_id: Option<String>,
}
#[derive(Deserialize)]
struct NodeReq {
    id: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    body: Value,
    expected_version: Option<u64>,
    #[serde(default)]
    edges: Vec<String>,
}
#[derive(Deserialize)]
struct EdgeReq {
    src: String,
    dst: String,
    #[serde(default)]
    kind: Option<String>,
}

pub(crate) async fn run_json_for_store<T: Serialize + Send + 'static>(
    s: &AppState,
    store_id: Option<&str>,
    f: impl FnOnce(&crate::ServerConfig, MountedStore) -> Result<(StatusCode, T), ApiErr>
        + Send
        + 'static,
) -> Result<Response, ApiErr> {
    let target = resolve_target_store(s, store_id)?;
    let cfg = s.cfg.clone();
    let (st, v) = blocking(move || f(&cfg, target)).await?;
    Ok(json_ok(st, v))
}

fn stamp_sync_meta_headers(resp: &mut Response, meta: &StoreSyncMeta) {
    use axum::http::{HeaderName, HeaderValue};
    let headers = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&meta.store_uid) {
        headers.insert(HeaderName::from_static("x-imp-store-uid"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&meta.schema_version.to_string()) {
        headers.insert(HeaderName::from_static("x-imp-store-schema-version"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&meta.head_seq.to_string()) {
        headers.insert(HeaderName::from_static("x-imp-store-seq"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&meta.events_floor_seq.to_string()) {
        headers.insert(HeaderName::from_static("x-imp-store-floor-seq"), v);
    }
}

fn is_telemetry_sibling_table(table: &str) -> bool {
    matches!(
        table,
        "usage"
            | "usage_events"
            | "quota_profiles"
            | "quota_snapshots"
            | "usage_cursors"
            | "usage_source_cursors"
    )
}

fn is_lazy_builtin_table(table: &str) -> bool {
    matches!(
        table,
        "models"
            | "catalog"
            | "usage"
            | "usage_events"
            | "quota_profiles"
            | "quota_snapshots"
            | "usage_cursors"
            | "usage_source_cursors"
            | "agents"
            | "config"
            | "plugins"
            | "skills"
            | "role_skills"
            | "agent_skills"
            | "tool_grants"
            | "message_reactions"
            | "reaction_catalog"
            | "ui_read_markers"
    )
}

fn is_unregistered_table_err(err: &str, table: &str) -> bool {
    err == format!("table '{table}' is not registered; call ensure_table first")
}

fn empty_table_read_result(req: &StoreRead) -> StoreReadResult {
    match req {
        StoreRead::TableGet { .. } => StoreReadResult::TableRow(None),
        _ => StoreReadResult::TableRows(Vec::new()),
    }
}

fn open_existing_telemetry_sibling(store: &impromptu_store::Store) -> Option<impromptu_store::Store> {
    let store_path = store.path()?;
    if store_path.file_name().and_then(|n| n.to_str())
        == Some(impromptu_telemetry::TELEMETRY_DB_FILENAME)
    {
        return None;
    }
    let tel_path = store_path.with_file_name(impromptu_telemetry::TELEMETRY_DB_FILENAME);
    if !tel_path.is_file() {
        return None;
    }
    impromptu_telemetry::telemetry_store(store).ok()
}

fn is_empty_table_result(body: &StoreReadResult) -> bool {
    matches!(
        body,
        StoreReadResult::TableRow(None) | StoreReadResult::TableRows(_)
    ) && !matches!(body, StoreReadResult::TableRows(rows) if !rows.is_empty())
}

fn read_from_telemetry_sibling(
    store: &impromptu_store::Store,
    tbl: &str,
    req: &StoreRead,
) -> Result<Option<StoreReadResult>, String> {
    if !is_telemetry_sibling_table(tbl) {
        return Ok(None);
    }
    let Some(tel) = open_existing_telemetry_sibling(store) else {
        return Ok(None);
    };
    match tel.read_snapshot(vec![req.clone()]) {
        Ok(mut tsnap) => Ok(tsnap.results.pop().filter(|b| !is_empty_table_result(b))),
        Err(terr) if is_unregistered_table_err(&terr, tbl) => Ok(None),
        Err(terr) => Err(terr),
    }
}

fn execute_read_with_telemetry_fallback(
    store: &impromptu_store::Store,
    req: StoreRead,
) -> Result<(StoreSyncMeta, StoreReadResult), String> {
    match &req {
        StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
            let tbl = table.clone();
            match store.read_snapshot(vec![req.clone()]) {
                Ok(mut snap) => {
                    let meta = StoreSyncMeta {
                        store_uid: snap.store_uid,
                        schema_version: snap.schema_version,
                        head_seq: snap.seq,
                        events_floor_seq: snap.events_floor_seq,
                    };
                    let body = snap
                        .results
                        .pop()
                        .ok_or_else(|| "snapshot returned empty results".to_string())?;
                    if is_empty_table_result(&body) {
                        if let Some(tel_body) = read_from_telemetry_sibling(store, &tbl, &req)? {
                            return Ok((meta, tel_body));
                        }
                    }
                    Ok((meta, body))
                }
                Err(err) if is_unregistered_table_err(&err, &tbl) => {
                    let base = store.read_snapshot(Vec::new())?;
                    let meta = StoreSyncMeta {
                        store_uid: base.store_uid,
                        schema_version: base.schema_version,
                        head_seq: base.seq,
                        events_floor_seq: base.events_floor_seq,
                    };
                    if let Some(tel_body) = read_from_telemetry_sibling(store, &tbl, &req)? {
                        return Ok((meta, tel_body));
                    }
                    if is_lazy_builtin_table(&tbl) {
                        Ok((meta, empty_table_read_result(&req)))
                    } else {
                        Err(err)
                    }
                }
                Err(err) => Err(err),
            }
        }
        _ => {
            let mut snap = store.read_snapshot(vec![req])?;
            let meta = StoreSyncMeta {
                store_uid: snap.store_uid,
                schema_version: snap.schema_version,
                head_seq: snap.seq,
                events_floor_seq: snap.events_floor_seq,
            };
            let body = snap
                .results
                .pop()
                .ok_or_else(|| "snapshot returned empty results".to_string())?;
            Ok((meta, body))
        }
    }
}

fn execute_snapshot_with_telemetry_fallback(
    store: &impromptu_store::Store,
    reads: Vec<StoreRead>,
) -> Result<(StoreSyncMeta, StoreReadResult), String> {
    match store.read_snapshot(reads.clone()) {
        Ok(mut snap) => {
            for (rd, res) in reads.iter().zip(snap.results.iter_mut()) {
                if let StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } = rd {
                    if is_telemetry_sibling_table(table) && is_empty_table_result(res) {
                        if let Some(tel_body) = read_from_telemetry_sibling(store, table, rd)? {
                            *res = tel_body;
                        }
                    }
                }
            }
            let meta = StoreSyncMeta {
                store_uid: snap.store_uid.clone(),
                schema_version: snap.schema_version,
                head_seq: snap.seq,
                events_floor_seq: snap.events_floor_seq,
            };
            Ok((meta, StoreReadResult::Snapshot(snap)))
        }
        Err(first_err) => {
            let has_lazy_tbl = reads.iter().any(|r| match r {
                StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
                    is_lazy_builtin_table(table) && is_unregistered_table_err(&first_err, table)
                }
                _ => false,
            });
            if !has_lazy_tbl {
                return Err(first_err);
            }
            let tel = open_existing_telemetry_sibling(store);
            let mut results = Vec::with_capacity(reads.len());
            let mut primary_indices = Vec::new();
            let mut primary_reads = Vec::new();
            for (idx, rd) in reads.into_iter().enumerate() {
                let maybe_lazy = match &rd {
                    StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. }
                        if is_lazy_builtin_table(table) =>
                    {
                        Some(table.clone())
                    }
                    _ => None,
                };
                if let Some(tbl) = maybe_lazy {
                    match store.read_snapshot(vec![rd.clone()]) {
                        Ok(_) => {
                            primary_indices.push(idx);
                            primary_reads.push(rd);
                            results.push(None);
                        }
                        Err(e) if is_unregistered_table_err(&e, &tbl) => {
                            let mut resolved = None;
                            if is_telemetry_sibling_table(&tbl) {
                                if let Some(ref ts) = tel {
                                    match ts.read_snapshot(vec![rd.clone()]) {
                                        Ok(mut tsnap) => resolved = tsnap.results.pop(),
                                        Err(te) if is_unregistered_table_err(&te, &tbl) => {}
                                        Err(te) => return Err(te),
                                    }
                                }
                            }
                            results.push(Some(resolved.unwrap_or_else(|| empty_table_read_result(&rd))));
                        }
                        Err(e) => return Err(e),
                    }
                } else {
                    primary_indices.push(idx);
                    primary_reads.push(rd);
                    results.push(None);
                }
            }
            let mut snap = store.read_snapshot(primary_reads.clone())?;
            for ((idx, rd), mut res) in primary_indices
                .into_iter()
                .zip(primary_reads.into_iter())
                .zip(snap.results.into_iter())
            {
                if let StoreRead::TableGet { ref table, .. } | StoreRead::TableQuery { ref table, .. } = rd {
                    if is_telemetry_sibling_table(table) && is_empty_table_result(&res) {
                        if let Some(ref ts) = tel {
                            match ts.read_snapshot(vec![rd.clone()]) {
                                Ok(mut tsnap) => {
                                    if let Some(tel_body) = tsnap.results.pop() {
                                        res = tel_body;
                                    }
                                }
                                Err(te) if is_unregistered_table_err(&te, table) => {}
                                Err(te) => return Err(te),
                            }
                        }
                    }
                }
                results[idx] = Some(res);
            }
            snap.results = results
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| "snapshot returned incomplete results".to_string())?;
            let meta = StoreSyncMeta {
                store_uid: snap.store_uid.clone(),
                schema_version: snap.schema_version,
                head_seq: snap.seq,
                events_floor_seq: snap.events_floor_seq,
            };
            Ok((meta, StoreReadResult::Snapshot(snap)))
        }
    }
}

async fn handle_post_read(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let mut val: Value = parse_req_json(&b, "read")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let req: StoreRead =
        serde_json::from_value(val).map_err(|e| ApiErr::bad(format!("invalid read JSON: {e}")))?;
    let target = resolve_target_store(&s, sid.as_deref())?;
    let (meta, result) = blocking(move || match req {
        StoreRead::Snapshot { reads } => {
            validate_snapshot_reads(&reads).map_err(ApiErr::bad)?;
            Ok(execute_snapshot_with_telemetry_fallback(&target.store, reads)?)
        }
        single => Ok(execute_read_with_telemetry_fallback(&target.store, single)?),
    })
    .await?;
    let mut resp = json_ok(StatusCode::OK, result);
    stamp_sync_meta_headers(&mut resp, &meta);
    Ok(resp)
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/version", get(crate::asset_pack::handle_get_version))
        .route("/api/auth/status", get(handle_get_auth_status))
        .route("/api/auth/login", post(handle_post_auth_login))
        .route("/api/auth/logout", post(handle_post_auth_logout))
        .route("/api/state", get(handle_get_state))
        .route(
            "/api/config",
            get(handle_get_config).post(handle_post_config_cached).put(handle_post_config_cached),
        )
        .route("/api/config/schema", get(handle_get_config_schema))
        .route("/api/settings", get(handle_get_settings).patch(handle_patch_settings))
        .route("/api/settings/raw", get(handle_get_settings_raw))
        .route("/api/inspect", get(handle_get_inspect))
        .route("/api/inspect/dry-run", post(handle_post_inspect_dry_run))
        .route("/api/inspect/scratch", post(handle_post_inspect_scratch))
        .route("/api/stores", get(handle_get_stores))
        .route("/api/themes", get(handle_get_themes))
        .route("/themes/oop/{plugin}/{file}", get(handle_get_plugin_theme))
        .route("/widgets/plugins/{plugin}/{file}", get(handle_get_plugin_widget))
        .route(
            "/api/plugins/widgets/{plugin}/{kind}/tables",
            get(handle_get_plugin_widget_tables),
        )
        .route(
            "/api/plugins/widgets/{plugin}/{kind}/store",
            post(handle_post_plugin_widget_store),
        )
        .route(
            "/api/plugins/widgets/{plugin}/{kind}/action",
            post(handle_post_plugin_widget_action),
        )
        .route("/api/update/check", post(handle_post_update_check))
        .route("/api/upgrade", post(handle_post_upgrade))
        .route("/api/restart", post(handle_post_restart))
        .route("/api/models/catalog", get(handle_get_models_catalog))
        .route("/api/models/refresh", post(handle_post_models_refresh))
        .route("/api/transcribe/status", get(handle_get_transcribe_status))
        .route("/api/quota/summary", get(handle_get_quota_summary))
        .route("/api/usage/summary", get(handle_get_usage_summary))
        .route("/api/usage/series", get(handle_get_usage_series))
        .route("/api/usage/events", get(handle_get_usage_events))
        .route("/api/flywheel/dashboard", get(handle_get_flywheel_dashboard))
        .route("/api/flywheel/triage", get(handle_get_flywheel_triage))
        .route(
            "/api/flywheel/triage/{binding_id}",
            post(handle_post_flywheel_triage),
        )
        .route("/api/flywheel/health", get(handle_get_flywheel_health))
        .route("/api/flywheel/health/run", post(handle_post_flywheel_health_run))
        .merge(crate::diff_rpc::diff_routes())
        .route("/api/commit", post(handle_post_commit))
        .route("/api/read", post(handle_post_read))
        .route("/api/ops/{client_op_id}", get(handle_get_op_status))
        .route("/api/channels", get(handle_get_channels).post(handle_post_channels))
        .route(
            "/api/channels/{id}",
            get(handle_get_channel)
                .patch(handle_patch_channel)
                .delete(handle_delete_channel),
        )
        .route("/api/feed", get(handle_get_feed))
        .route("/api/reply", post(handle_post_reply_route))
        .route("/api/steer", post(handle_post_steer_route))
        .route("/api/event", post(handle_post_event))
        .route("/api/ui/construct", post(handle_post_ui_construct))
        .route("/api/edge", post(handle_edge).delete(handle_edge))
        .route("/api/skill_content", get(handle_get_skill_content))
        .route(
            "/api/skills/paths",
            get(handle_get_skill_paths)
                .post(handle_post_skill_paths_cached)
                .delete(handle_delete_skill_path_cached),
        )
        .route("/api/skills/paths/toggle", post(handle_post_skill_path_toggle_cached))
        .route("/api/skills/reload", post(handle_post_skills_reload))
        .route("/api/plugins", get(handle_get_plugins).post(handle_post_plugins_cached))
        .route("/api/plugin_graph", get(handle_get_plugin_graph))
        .route(
            "/api/plugin_graph/check",
            get(handle_get_plugin_graph_check).post(handle_post_plugin_graph_check),
        )
        .route(
            "/api/plugins/groups/{group}/toggle",
            post(handle_post_plugin_group_toggle_cached),
        )
        .route(
            "/api/plugins/groups/{group}/config",
            axum::routing::patch(handle_patch_plugin_group_config_cached),
        )
        .route("/api/plugins/{name}/toggle", post(handle_post_plugin_toggle_cached))
        .route("/api/plugins/{name}/restart", post(handle_post_plugin_restart_cached))
        .route("/api/plugins/{name}", delete(handle_delete_plugin_cached))
        .route("/api/tags", get(handle_get_tags).post(handle_post_tags))
        .route("/api/tags/apply", post(handle_post_tags_apply))
        .route("/api/tags/merge", post(handle_post_tags_merge))
        .route("/api/tags/similar", get(handle_get_tags_similar))
        .route(
            "/api/blobs",
            post(handle_post_blob).layer(DefaultBodyLimit::max(MAX_BLOB_BODY_LIMIT)),
        )
        .route("/api/blobs/{id}", get(handle_get_blob).head(handle_head_blob))
        .route("/api/attachments/recent", get(handle_get_recent_attachments))
        .route("/api/attachments/sources", get(handle_get_attachment_sources))
        .route(
            "/api/attachments/sources/{plugin}/{id}/items",
            get(handle_get_attachment_source_items),
        )
        .route(
            "/api/attachments/sources/{plugin}/{id}/attach",
            post(handle_post_attachment_source_attach),
        )
        .route(
            "/api/attachments/sources/{plugin}/{id}/upload",
            post(handle_post_attachment_source_upload)
                .layer(DefaultBodyLimit::max(MAX_RPC_ATTACHMENT_BODY_LIMIT)),
        )
        .route(
            "/api/artifacts",
            get(handle_get_artifacts).post(handle_post_artifact),
        )
        .route(
            "/api/artifacts/{id}",
            get(handle_get_artifact)
                .patch(handle_patch_artifact)
                .post(handle_patch_artifact)
                .delete(handle_delete_artifact),
        )
        .route("/api/inbox", get(handle_get_inbox))
        .route("/api/inbox/{id}/respond", post(handle_post_inbox_respond))
        .route("/api/tasks", get(handle_get_tasks).post(handle_post_task))
        .route("/api/tasks/summary", get(handle_get_tasks_summary))
        .route("/api/tasks/organize", post(handle_post_tasks_organize))
        .route(
            "/api/tasks/proposals/{id}/resolve",
            post(handle_post_task_proposal_resolve),
        )
        .route("/api/tasks/{id}", get(handle_get_task).patch(handle_patch_task))
        .route("/api/tasks/{id}/link", post(handle_post_task_link))
        .route("/api/tasks/{id}/decide", post(handle_post_task_decide))
        .route("/api/friction", get(handle_get_friction))
        .route("/api/friction/dismiss", post(handle_post_friction_dismiss))
        .route(
            "/api/friction/crystallize",
            post(handle_post_friction_crystallize),
        )
        .route(
            "/api/onboarding",
            get(handle_get_onboarding).post(handle_post_onboarding),
        )
        .route(
            "/api/presence",
            get(handle_get_presence).post(handle_post_presence),
        )
        .route("/api/threads/branches", get(handle_get_thread_branches))
        .route("/api/threads/{id}/fork", post(handle_post_thread_fork))
        .route("/api/threads/{id}/lineage", get(handle_get_thread_lineage))
        .route("/api/waiting", get(handle_get_waiting))
        .route("/api/node", post(handle_post_node_route))
        .route("/api/nodes/{id}", delete(handle_delete_node))
        .route("/api/nodes/{id}/reply", post(handle_post_node_reply))
        .route("/api/nodes/{id}/waiting", post(handle_post_node_waiting))
        .route(
            "/api/nodes/{id}/reactions",
            get(handle_get_node_reactions)
                .post(handle_post_node_reaction)
                .delete(handle_delete_node_reaction),
        )
        .route("/api/reactions/catalog", get(handle_get_reaction_catalog))
        .route("/api/store", post(handle_post_store))
        .route(
            "/api/workers",
            post(
                |State(s): State<AppState>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>, b: Bytes| async move {
                    handle_post_workers(&s, &headers, &q, &b).await
                },
            ),
        )
        .route("/api/roles/pools", get(handle_get_role_pools))
        .route("/api/roles/pools/{role}", delete(handle_delete_role_pool))
        .route("/api/roles/pools/{role}/model", post(handle_post_role_pool_model))
        .route("/api/roles/pools/{role}/{action}", post(handle_post_role_pool_action))
        .route("/api/agents", get(handle_get_agents).post(handle_post_agents))
        .route("/api/agents/bulk", post(handle_post_agents_bulk))
        .route(
            "/api/agents/{id}/skills",
            post(handle_post_agent_skills_cached).delete(handle_delete_agent_skills_cached),
        )
        .route("/api/agents/{id}/{action}", post(|State(s): State<AppState>, headers: HeaderMap, Path((id, act)): Path<(String, String)>, Query(q): Query<HashMap<String, String>>, b: Bytes| async move { handle_agent_action(&s, &headers, id, act, &q, &b).await }))
        .route(
            "/api/agents/{id}",
            get(handle_get_agent).patch(handle_patch_agent).delete(handle_delete_agent),
        )
}

fn has_agent_role(store: &Store, role: &str) -> bool {
    agent_list(store, Some(&format!("role:{role}")), None)
        .map(|rows| !rows.is_empty())
        .unwrap_or(false)
}

pub(crate) fn pick_live_supervisor_principal(
    rows: &[Actor],
    stale_secs: u64,
    now_ms: i64,
    exclude: Option<&str>,
    config_path: Option<&std::path::Path>,
) -> Result<Option<String>, String> {
    let registered = collect_registered_agent_types(config_path, rows)?;
    let meta_by_type: HashMap<&str, (bool, i64)> = registered
        .iter()
        .map(|t| (t.id.as_str(), (t.supervisor, t.ui_order)))
        .collect();
    let mut best: Option<(u8, i64, String)> = None;
    for row in rows {
        let (true, _, id, v) = actor_to_ui_json(row, stale_secs, now_ms) else {
            continue;
        };
        if exclude.is_some_and(|ex| ex == id) {
            continue;
        }
        let mut is_supervisor = false;
        let mut ui_order: Option<i64> = None;
        for role in row
            .tags
            .iter()
            .filter_map(|t| t.strip_prefix(TAG_PREFIX_ROLE))
            .chain(row.spec.get("role").and_then(Value::as_str))
        {
            let r = role.trim();
            if r.is_empty() {
                continue;
            }
            let (sup, ord) = meta_by_type
                .get(r)
                .copied()
                .unwrap_or_else(|| (false, default_ui_order_for_type(r)));
            is_supervisor |= sup;
            ui_order = Some(ui_order.map_or(ord, |cur| cur.min(ord)));
        }
        let ord = ui_order.unwrap_or(DEFAULT_AGENT_TYPE_UI_ORDER);
        let is_root = v["parent_agent_id"].is_null() && v["depth"].as_u64().unwrap_or(0) == 0;
        let rank = match (is_supervisor, is_root) {
            (true, true) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (false, false) => 3,
        };
        if best.as_ref().is_none_or(|(br, bo, bid)| (rank, ord, &id) < (*br, *bo, bid)) {
            best = Some((rank, ord, id));
        }
    }
    Ok(best.map(|(_, _, id)| id))
}

fn resolve_target_handle(store: &Store, raw: &str) -> Result<Handle, ApiErr> {
    if let Ok(h) = Handle::parse(raw) {
        return Ok(h);
    }
    let is_ag = actor_get(store, raw).ok().flatten().is_some();
    let is_hu = !is_ag && actor_get(store, &format!("human:{raw}")).ok().flatten().is_some();
    let candidate = if is_hu {
        format!("human:{raw}")
    } else if !is_ag && (AgentTypeId::BUILTIN.contains(&raw) || has_agent_role(store, raw)) {
        format!("role:{raw}")
    } else {
        format!("agent:{raw}")
    };
    Handle::parse(&candidate).map_err(ApiErr::bad)
}

fn default_new_node_target(store: &Store) -> Handle {
    for role in [AgentTypeId::LEAD, AgentTypeId::WORKER, AgentTypeId::CHAT] {
        if has_agent_role(store, role) {
            return Handle::Role(role.into());
        }
    }
    Handle::Role(AgentTypeId::LEAD.into())
}

async fn handle_post_node_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot mutate nodes".into(),
        ));
    }
    let mut val: Value = parse_req_json(&b, "node")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let req: NodeReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid node JSON: {e}")))?;
    let m = resolve_target_store(&s, sid.as_deref())?;
    let (rbac, tctx) = resolve_ui_trusted_context(&s.cfg, untrusted, &caller)?;
    let store = &m.store;
    let actor = tctx.acting_principal().to_string();
    let eid = req.id.map(|r| req_str("id", &r)).transpose()?;
    let existed = eid.as_deref().and_then(|nid| store.node_get(nid).ok().flatten()).is_some();
    let id = eid.unwrap_or_else(|| next_node_id(now_epoch_ms()));
    validate_waiting_tags(&req.tags).map_err(ApiErr::bad)?;
    let tags = normalize_tags(&req.tags).map_err(ApiErr::bad)?;
    let pre =
        req.expected_version.map(|expected| Precondition::NodeVersion { id: id.clone(), expected });
    let body_target = opt_trimmed(req.body["target"].as_str());
    let is_resolved = matches!(req.body["status"].as_str(), Some("resolved" | "done"));
    let touches_obs = node_touches_observatory(&id, &tags);
    let target_store_path = m.store_path.clone();
    let mut ops = vec![CommitOp::PutNode {
        id: Some(id.clone()),
        tags,
        owner: actor.clone(),
        body: req.body,
    }];
    for r in &req.edges {
        ops.push(CommitOp::PutEdge {
            actor: actor.clone(),
            src: id.clone(),
            dst: Handle::parse(r).map_err(ApiErr::bad)?,
            kind: Some(EDGE_KIND_ABOUT.into()),
        });
    }
    if !existed && req.edges.is_empty() && !is_resolved {
        let dst = match body_target.as_deref() {
            Some(t) => resolve_target_handle(store, t)?,
            None => default_new_node_target(store),
        };
        ops.push(CommitOp::PutEdge {
            actor: actor.clone(),
            src: id.clone(),
            dst,
            kind: Some(EDGE_KIND_ABOUT.into()),
        });
    }
    let sf = store.scoped_state_fn(&actor);
    rbac.validate_commit(&actor, &ops, &Value::Null, &Some(sf))
        .await
        .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;
    let resp = run_json_for_store(&s, sid.as_deref(), move |_, m| {
        let res = m.store.commit_as(&caller, pre.as_slice(), &ops)?;
        let node =
            res.nodes.into_iter().next().ok_or_else(|| "commit returned no node".to_string())?;
        let st = if existed { StatusCode::OK } else { StatusCode::CREATED };
        Ok((st, json!({ "ok": true, "store_id": m.store_id, "node": node, "edges": res.edges })))
    })
    .await?;
    if touches_obs {
        s.read_cache.invalidate_observatory(Some(&target_store_path));
    } else {
        s.read_cache.invalidate_state();
    }
    Ok(resp)
}

fn node_touches_observatory(id: &str, tags: &[String]) -> bool {
    id.starts_with("agent:") || tags.iter().any(|t| matches!(t.as_str(), "actor" | "agent"))
}

fn commit_ops_touch_observatory(ops: &[CommitOp]) -> bool {
    ops.iter().any(|op| match op {
        CommitOp::TablePut { table, .. }
        | CommitOp::TablePatch { table, .. }
        | CommitOp::TableDelete { table, .. } => {
            crate::services::OBSERVATORY_TABLES.contains(&table.as_str())
        }
        CommitOp::EmitEvent { kind, .. } => {
            crate::services::OBSERVATORY_EVENTS.contains(&kind.as_str())
        }
        CommitOp::PutNode { id, tags, .. } => {
            node_touches_observatory(id.as_deref().unwrap_or_default(), tags)
        }
        CommitOp::AddTags { id, tags, .. } | CommitOp::RemoveTags { id, tags, .. } => {
            node_touches_observatory(id, tags)
        }
        CommitOp::PatchNode { id, .. } | CommitOp::DeleteNode { id, .. } => {
            id.starts_with("agent:")
        }
        CommitOp::PutEdge { kind, .. } | CommitOp::DeleteEdge { kind, .. } => {
            kind.as_deref() == Some("working_on")
        }
    })
}

async fn handle_delete_node(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot delete nodes".into(),
        ));
    }
    let id = req_str("node id", &raw_id)?;
    let exp = q.get("expected_version").map(|r| parse_u64("expected_version", r)).transpose()?;
    let sid = extract_store_id_param(&q, None)?;
    let m = resolve_target_store(&s, sid.as_deref())?;
    let (rbac, tctx) = resolve_ui_trusted_context(&s.cfg, untrusted, &caller)?;
    let actor = tctx.acting_principal().to_string();
    let ops = [CommitOp::DeleteNode { id: id.clone(), actor: actor.clone() }];
    let sf = m.store.scoped_state_fn(&actor);
    rbac.validate_commit(&actor, &ops, &Value::Null, &Some(sf))
        .await
        .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;
    run_json_for_store(&s, sid.as_deref(), move |_, m| {
        let pre = exp.map(|expected| Precondition::NodeVersion { id: id.clone(), expected });
        let res = m.store.commit_as(
            &caller,
            pre.as_slice(),
            &[CommitOp::DeleteNode { id: id.clone(), actor: actor.clone() }],
        )?;
        if res.events.is_empty() {
            return Err(ApiErr::not_found(format!("node '{id}' not found")));
        }
        Ok((
            StatusCode::OK,
            json!({ "ok": true, "deleted": true, "id": id, "store_id": m.store_id }),
        ))
    })
    .await
}

pub(crate) fn map_waiting_err(err: WaitingError) -> ApiErr {
    match err {
        WaitingError::Invalid(m) => ApiErr::bad(m),
        WaitingError::NotFound(m) => ApiErr::not_found(m),
        WaitingError::Forbidden(m) => ApiErr(StatusCode::FORBIDDEN, m),
        WaitingError::Conflict(m) => ApiErr(StatusCode::CONFLICT, m),
        WaitingError::Internal(m) => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, m),
    }
}

async fn handle_get_waiting(State(s): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&q, None)?;
    run_json_for_store(&s, sid.as_deref(), move |_, m| {
        let snap = list_active_waits(&m.store).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        Ok((StatusCode::OK, json!({ "ok": true, "store_id": m.store_id, "as_of_seq": snap.as_of_seq, "items": snap.items })))
    }).await
}

async fn handle_post_node_waiting(
    State(s): State<AppState>, headers: HeaderMap, Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>, b: Bytes,
) -> Result<Response, ApiErr> {
    let (caller, untrusted) = (resolve_http_caller(&headers)?, crate::auth::is_http_untrusted(&headers));
    if untrusted {
        return Err(ApiErr(StatusCode::FORBIDDEN, "permission denied: untrusted_data provenance cannot mutate waits".into()));
    }
    let (node_id, mut val) = (req_str("node id", &raw_id)?, parse_req_json(&b, "waiting")?);
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let req = SetWaitingOnReq::from_node_json(&node_id, val).map_err(map_waiting_err)?;
    let target = resolve_target_store(&s, sid.as_deref())?;
    let (rbac, tctx) = resolve_ui_trusted_context(&s.cfg, untrusted, &caller)?;
    let actor = tctx.acting_principal().to_string();
    let sf = target.store.scoped_state_fn(&actor);
    let ops = plan_waiting_tag_ops_async(&actor, &req, &sf).await.map_err(map_waiting_err)?;
    rbac.validate_commit(&actor, &ops, &Value::Null, &Some(sf)).await.map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;
    let (changed, body) = blocking(move || {
        let r = set_waiting_on_typed(&target.store, &caller, req).map_err(map_waiting_err)?;
        Ok((r.changed, json!({
            "ok": true, "store_id": target.store_id, "node_id": r.node_id, "version": r.version,
            "changed": r.changed, "waiting_on": r.waiting_on_views(), "added": r.added, "removed": r.removed,
        })))
    }).await?;
    if changed { s.read_cache.invalidate_state(); }
    Ok(json_ok(StatusCode::OK, body))
}

async fn handle_post_steer_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot steer".into(),
        ));
    }
    let mut val: Value = parse_req_json(&b, "steer")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let req: SteerReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid steer JSON: {e}")))?;
    run_json_for_store(&s, sid.as_deref(), move |_, m| {
        let o = steer_in_store(&m.store, &caller, req)?;
        Ok((StatusCode::OK, json!({ "ok": true, "store_id": m.store_id, "note": o.note, "event": o.event })))
    })
    .await
}

async fn handle_post_reply_route(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot reply".into(),
        ));
    }
    let mut raw_val: Value = parse_req_json(&b, "reply")?;
    let client_op_id =
        extract_client_op_id(&headers, &mut raw_val, &["send_dedupe", "idempotency_key"])?;
    let req: ReplyReq = serde_json::from_value(raw_val)
        .map_err(|e| ApiErr::bad(format!("invalid reply JSON: {e}")))?;
    if opt_trimmed(req.store.as_deref()).is_some() {
        return Err(ApiErr::bad(
            "store parameter is not supported on /api/reply; switch stores via POST /api/store",
        ));
    }
    let sid = extract_store_id_param(&q, None)?;
    let boot_id = s.boot_id.clone();
    let presence = std::sync::Arc::clone(&s.presence);
    let req_human = crate::resolve_request_human_user(&s.cfg, &headers);
    run_json_for_store(&s, sid.as_deref(), move |_, m| {
        let req_hash = client_op_id.as_ref().map(|_| reply_payload_hash(&m.store_id, &req));
        let ctx = ReservedOpCtx {
            store: &m.store,
            store_id: &m.store_id,
            caller: &caller,
            boot_id: &boot_id,
            presence: &presence,
            client_op: client_op_id.as_deref().zip(req_hash.as_deref()),
        };
        Ok(run_reserved_op_sync(&ctx, || {
            let out = reply_in_store(&m.store, &caller, req)?;
            if caller.is_human() {
                if let Err(e) = impromptu_swarm::resolve_human_reply_waits_in_store(&m.store, &caller, &out.message, &[req_human.as_str()]) {
                    eprintln!("[ui] resolve_human_reply_waits (/api/reply): {e}");
                }
            }
            let seq = out.event.seq;
            let conversation_message = ConversationMessage::from_node(&out.message);
            let body = json!({
                "ok": true,
                "deduped": false,
                "store_id": m.store_id,
                "message": out.message,
                "conversation_message": conversation_message,
                "event": out.event,
            });
            let stored_outcome = bounded_op_outcome(&body, || {
                json!({
                    "ok": true,
                    "store_id": m.store_id,
                    "message": { "id": out.message.id, "version": out.message.version },
                    "event": { "seq": seq, "kind": out.event.kind },
                    "truncated": true,
                })
            });
            Ok(OpExecOk { status: StatusCode::CREATED, body, stored_outcome, seq: Some(seq), extra: () })
        })?
        .into_pair())
    })
    .await
}

async fn handle_edge(
    State(s): State<AppState>,
    headers: HeaderMap,
    m: Method,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot mutate edges".into(),
        ));
    }
    let mut val: Value = parse_req_json(&b, "edge")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let edge_req: EdgeReq =
        serde_json::from_value(val).map_err(|e| ApiErr::bad(format!("invalid edge JSON: {e}")))?;
    let target = resolve_target_store(&s, sid.as_deref())?;
    let (rbac, tctx) = resolve_ui_trusted_context(&s.cfg, untrusted, &caller)?;
    let actor = tctx.acting_principal().to_string();
    let src = req_str("src", &edge_req.src)?;
    let h = Handle::parse(&edge_req.dst).map_err(ApiErr::bad)?;
    let kind = if m == Method::POST {
        Some(require_canonical_write_edge_kind(edge_req.kind.as_deref()).map_err(ApiErr::bad)?)
    } else {
        edge_req
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|k| normalize_tag(k).map_err(ApiErr::bad))
            .transpose()?
    };
    let check_op = if m == Method::POST {
        CommitOp::PutEdge { actor: actor.clone(), src: src.clone(), dst: h.clone(), kind: kind.clone() }
    } else {
        CommitOp::DeleteEdge { actor: actor.clone(), src: src.clone(), dst: h.clone(), kind: kind.clone() }
    };
    let sf = target.store.scoped_state_fn(&actor);
    rbac.validate_commit(&actor, &[check_op], &Value::Null, &Some(sf))
        .await
        .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;
    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        if m == Method::POST {
            let k = kind.as_deref().expect("POST /api/edges validates non-empty canonical kind");
            let edge = target.store.edge_put_kind(&caller, &src, &h, k)?;
            Ok((
                StatusCode::CREATED,
                json!({ "ok": true, "store_id": target.store_id, "edge": edge }),
            ))
        } else {
            let removed = match kind.as_deref() {
                Some(k) => target.store.edge_delete_kind(&caller, &src, &h, k)?,
                None => target.store.edge_delete(&caller, &src, &h)?,
            };
            Ok((
                StatusCode::OK,
                json!({ "ok": true, "store_id": target.store_id, "removed": removed }),
            ))
        }
    })
    .await
}

async fn handle_post_node_reply(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot reply to nodes".into(),
        ));
    }
    let (node_id, req): (_, Value) = (req_str("node id", &raw_id)?, parse_req_json(&b, "reply")?);
    let sid = extract_store_id_param(&q, Some(&req))?;
    let target = resolve_target_store(&s, sid.as_deref())?;
    let (rbac, tctx) = resolve_ui_trusted_context(&s.cfg, untrusted, &caller)?;
    let rbac_actor = tctx.acting_principal().to_string();
    let actor = caller.principal.clone();
    let msg = opt_trimmed(req["message"].as_str()).or_else(|| opt_trimmed(req["body"].as_str()))
        .ok_or_else(|| ApiErr::bad("message must not be empty"))?;
    let tgt = opt_trimmed(req["target"].as_str());
    let parent = target.store.node_get(&node_id)?.ok_or_else(|| ApiErr::not_found(format!("node '{node_id}' not found")))?;
    let note_id = next_node_id(now_epoch_ms());
    let mut ops = vec![
        CommitOp::PutNode { id: Some(note_id.clone()), tags: vec![NOTE_TAG.into()], owner: actor.clone(), body: json!({ "message": msg, "reply_to": parent.id, "target": tgt }) },
        CommitOp::PutEdge { actor: actor.clone(), src: note_id.clone(), dst: Handle::Node(parent.id.clone()), kind: Some(EDGE_KIND_REPLIES_TO.into()) },
    ];
    if req["resolve"] == true {
        for edge in target.store.edge_list(Some(&parent.id), None)? {
            if let Some(dst) = Handle::parse(&edge.dst).ok().filter(|h| h.is_actor()) {
                let kind = (!edge.kind.is_empty()).then_some(edge.kind);
                ops.push(CommitOp::DeleteEdge { actor: actor.clone(), src: parent.id.clone(), dst, kind });
            }
        }
    } else if let Some(ref t) = tgt {
        let h = resolve_target_handle(&target.store, t)?;
        if !matches!(h, Handle::Human(_)) {
            for edge in target.store.edge_list(Some(&parent.id), None)? {
                if let Ok(dst @ Handle::Human(_)) = Handle::parse(&edge.dst) {
                    if edge.kind.is_empty() || edge.kind == EDGE_KIND_ABOUT {
                        let kind = (!edge.kind.is_empty()).then_some(edge.kind);
                        ops.push(CommitOp::DeleteEdge { actor: actor.clone(), src: parent.id.clone(), dst, kind });
                    }
                }
            }
        }
        ops.push(CommitOp::PutEdge { actor: actor.clone(), src: parent.id.clone(), dst: h, kind: Some(EDGE_KIND_ABOUT.into()) });
        let ev_t = t.strip_prefix("agent:").or_else(|| t.strip_prefix("role:")).unwrap_or(t);
        ops.push(CommitOp::EmitEvent { kind: EVENT_KIND_STEER.into(), actor, target: ev_t.into(), payload: json!({ "node_id": parent.id, "note_id": note_id, "message": msg }) });
    }
    let sf = target.store.scoped_state_fn(&rbac_actor);
    rbac.validate_commit(&rbac_actor, &ops, &Value::Null, &Some(sf))
        .await
        .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;
    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let store = &target.store;
        let commit = store.commit_as(&caller, &[Precondition::NodeVersion { id: parent.id.clone(), expected: parent.version }], &ops)?;
        let note = commit.nodes.into_iter().next().ok_or_else(|| "commit returned no note".to_string())?;
        let ev = tgt.as_ref().and_then(|_| commit.events.into_iter().rfind(|e| e.kind == EVENT_KIND_STEER));
        Ok((StatusCode::CREATED, json!({ "ok": true, "store_id": target.store_id, "note": note, "node": store.node_get(&parent.id)?.unwrap_or(parent), "head_seq": commit.head_seq, "event": ev })))
    }).await
}

pub(crate) fn resolve_ui_trusted_context(
    cfg: &crate::ServerConfig,
    untrusted: bool,
    caller: &Caller,
) -> Result<(impromptu_services::Rbac, impromptu_services::TrustedContext), ApiErr> {
    let rbac = impromptu_services::Rbac::from_config_path(cfg.config_path.as_deref())
        .map_err(ApiErr::from)?;
    let tenancy = rbac
        .config
        .tenancy
        .clone()
        .unwrap_or_else(|| impromptu_services::TenancyMode::single_user("human:owner"));
    let owner = match &tenancy {
        impromptu_services::TenancyMode::SingleUser { owner } => owner.clone(),
        impromptu_services::TenancyMode::MultiUser { owners, .. } => {
            owners.iter().next().cloned().unwrap_or_else(|| "human:owner".into())
        }
    };
    let p = caller.principal.trim();
    let acting = if p == "human" {
        owner.clone()
    } else {
        p.to_string()
    };
    let initiating = if caller.is_human() {
        acting.clone()
    } else {
        owner
    };
    let tctx =
        impromptu_services::TrustedContext::for_turn(acting, initiating, None, untrusted, tenancy);
    Ok((rbac, tctx))
}

pub(crate) fn require_ui_roster_admin(
    cfg: &crate::ServerConfig,
    store: &Store,
    untrusted: bool,
    caller: &Caller,
) -> Result<(), ApiErr> {
    let (rbac, tctx) = resolve_ui_trusted_context(cfg, untrusted, caller)?;
    if tctx.provenance() == impromptu_services::InstructionProvenance::UntrustedData {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot perform privileged mutation".into(),
        ));
    }
    if !rbac.config.enabled {
        return Ok(());
    }
    match impromptu_services::ScopedStoreGuard::new(store)
        .check(&tctx, &impromptu_services::StoreOperation::ManageAgents, store.now_ms())
        .map_err(ApiErr::from)?
    {
        impromptu_services::AccessDecision::Allow { .. } => Ok(()),
        impromptu_services::AccessDecision::Deny { reason } => Err(ApiErr(
            StatusCode::FORBIDDEN,
            format!("permission denied: {reason}"),
        )),
    }
}

async fn handle_post_event(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot emit events".into(),
        ));
    }
    let mut r: Value = parse_req_json(&b, "event")?;
    let sid = extract_and_strip_store_id(&q, &mut r)?;
    run_json_for_store(&s, sid.as_deref(), move |cfg, m| {
        let k = req_str("kind", r["kind"].as_str().unwrap_or(""))?;
        let k_lc = k.trim().to_ascii_lowercase();
        if k_lc.starts_with("agent.")
            || matches!(
                k_lc.as_str(),
                "model.swap"
                    | "model.fork"
                    | "elevation.approved"
                    | "elevation.expired"
                    | "config.updated"
            )
        {
            require_ui_roster_admin(cfg, &m.store, untrusted, &caller)?;
        }
        let t = req_str("target", r["target"].as_str().unwrap_or(""))?;
        let pl = r.get("payload").filter(|v| !v.is_null()).cloned();
        Ok((
            StatusCode::ACCEPTED,
            json!({ "ok": true, "store_id": m.store_id, "event": m.store.emit_event(&caller, &k, &t, pl)? }),
        ))
    })
    .await
}

async fn handle_post_workers(
    state: &AppState,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    body: &[u8],
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(headers)?;
    let untrusted = crate::auth::is_http_untrusted(headers);
    let mut req: Value = parse_req_json(body, "worker")?;
    let sid = extract_and_strip_store_id(query, &mut req)?;
    run_json_for_store(state, sid.as_deref(), move |cfg, m| {
        let store = &m.store;
        require_ui_roster_admin(cfg, store, untrusted, &caller)?;
        let role = match req.get("role").filter(|v| !v.is_null()) {
            Some(Value::String(r)) => AgentTypeId::parse(r).map_err(ApiErr::bad)?,
            Some(_) => return Err(ApiErr::bad("invalid role: expected string")),
            None => AgentTypeId::worker(),
        };
        let explicit_principal = opt_trimmed(req["principal"].as_str())
            .map(|p| validate_identifier("principal", &p))
            .transpose()?;
        let rows = agent_list(store, None, None)?;
        let Some(parent_principal) = pick_live_supervisor_principal(
            &rows,
            cfg.stale_after_secs,
            now_epoch_ms(),
            None,
            cfg.config_path.as_deref(),
        )?
        else {
            return Err(ApiErr(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "no live root imp supervisor on store '{}' (0/{} agents live); start `imp --ui spawn --keep-alive` on this store or switch to an active store",
                    m.store_id, rows.len()
                ),
            ));
        };
        let principal = match explicit_principal {
            Some(p) => p,
            None => {
                let ev = store
                    .events_since(store.head_seq().unwrap_or(0).saturating_sub(50), Some(50))
                    .unwrap_or_default();
                let extra = ev
                    .iter()
                    .filter(|e| e.kind == "agent.spawn")
                    .filter_map(|e| e.payload["principal"].as_str())
                    .chain(rows.iter().map(|r| r.short_id()));
                next_numbered_id(AgentTypeId::WORKER, extra)
            }
        };
        let mut pl = json!({ "principal": principal, "role": role });
        if let Some(mod_name) = opt_trimmed(req["model"].as_str()) {
            pl["model"] = json!(mod_name);
        }
        if let Some(cwd_raw) = opt_trimmed(req["cwd"].as_str()) {
            if cwd_raw.starts_with('-') || cwd_raw.contains('\0') {
                return Err(ApiErr::bad("invalid worker cwd"));
            }
            if !std::path::Path::new(&cwd_raw).is_dir() {
                return Err(ApiErr::bad(format!(
                    "worker cwd '{cwd_raw}' is not an existing directory"
                )));
            }
            pl["cwd"] = json!(cwd_raw);
        }
        let explicit_ka = req["keep_alive"].as_bool();
        let explicit_ephemeral = req["ephemeral"].as_bool().unwrap_or(false);
        let mut tags: Vec<String> = req["tags"]
            .as_array()
            .map(|arr| {
                arr.iter().filter_map(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
            })
            .unwrap_or_default();
        let is_ephemeral = explicit_ephemeral || tags.iter().any(|t| t == "ephemeral");
        if let Some(ka) = explicit_ka {
            pl["keep_alive"] = json!(ka);
        } else if !is_ephemeral {
            pl["keep_alive"] = json!(true);
        }
        if !is_ephemeral && explicit_ka != Some(false) {
            for t in [impromptu_swarm::TAG_USER_CREATED, impromptu_swarm::TAG_STANDING] {
                if !tags.iter().any(|x| x == t) {
                    tags.push(t.to_string());
                }
            }
        }
        if !tags.is_empty() {
            pl["tags"] = json!(tags);
        }
        let target = format!("supervisor:{parent_principal}");
        let ev = store.emit_event(&caller, "agent.spawn", &target, Some(pl))?;
        Ok((
            StatusCode::ACCEPTED,
            json!({ "ok": true, "store_id": m.store_id, "principal": principal, "role": role, "event": ev }),
        ))
    })
    .await
}

struct AgentActionCall<'a> {
    id: &'a str,
    action: &'a str,
    req: &'a Value,
    runtime_objects: &'a [impromptu_core::plugin::ObjectDescriptor],
}

pub(crate) fn execute_agent_action(
    cfg: &crate::ServerConfig,
    m: &MountedStore,
    untrusted: bool,
    caller: &Caller,
    id: &str,
    action: &str,
    req: &Value,
) -> Result<(StatusCode, Value), ApiErr> {
    execute_agent_action_with(
        cfg,
        m,
        untrusted,
        caller,
        AgentActionCall { id, action, req, runtime_objects: &[] },
    )
}

fn execute_agent_action_with(
    cfg: &crate::ServerConfig,
    m: &MountedStore,
    untrusted: bool,
    caller: &Caller,
    call: AgentActionCall<'_>,
) -> Result<(StatusCode, Value), ApiErr> {
    let store = &m.store;
    let path = &m.store_path;
    let action = call.action;
    let req = call.req;
    if matches!(action, "stop" | "resume") {
        let principal =
            validate_identifier("principal", impromptu_swarm::strip_agent_prefix(call.id))?;
        require_ui_roster_admin(cfg, store, untrusted, caller)?;
        let row = actor_get(store, principal.as_str())?;
        let now_ms = now_epoch_ms();
        let lc_action = if action == "stop" {
            impromptu_swarm::WorkerLifecycleAction::Stop
        } else {
            impromptu_swarm::WorkerLifecycleAction::Resume
        };
        let preflight = impromptu_swarm::preflight_worker_lifecycle(
            store,
            impromptu_swarm::WorkerLifecyclePreflightReq {
                action: lc_action,
                principal: &principal,
                actor: row.as_ref(),
                dispatcher_principal: None,
                stale_secs: cfg.stale_after_secs,
                now_ms,
            },
        )
        .map_err(|err| match err {
            impromptu_swarm::WorkerLifecycleError::NotFound(msg) => ApiErr::not_found(msg),
            impromptu_swarm::WorkerLifecycleError::Conflict(msg) => {
                ApiErr(StatusCode::CONFLICT, msg)
            }
            impromptu_swarm::WorkerLifecycleError::Store(msg) => ApiErr::from(msg),
        })?;
        let (status, ev_val) = if preflight.skip_emit {
            (StatusCode::OK, Value::Null)
        } else {
            let rows = agent_list(store, None, None)?;
            let target =
                resolve_supervisor_target(cfg, &rows, row.as_ref(), &principal, now_ms)?;
            let kind = if lc_action == impromptu_swarm::WorkerLifecycleAction::Stop {
                "agent.stop"
            } else {
                "agent.start"
            };
            let mut pl = json!({ "principal": principal });
            if lc_action == impromptu_swarm::WorkerLifecycleAction::Resume {
                pl["resume"] = json!(true);
            } else if let Some(reason) = opt_trimmed(req["reason"].as_str()) {
                pl["reason"] = json!(reason);
            }
            if let Some(mod_name) = opt_trimmed(req["model"].as_str()) {
                pl["model"] = json!(mod_name);
            }
            let ev = store.emit_event(caller, kind, &target, Some(pl))?;
            (StatusCode::ACCEPTED, json!(ev))
        };
        let mut body = json!({
            "ok": true,
            "store_id": m.store_id,
            "principal": principal,
            "action": action,
            "deleted": false,
            "ephemeral": preflight.ephemeral,
            "already_in_state": preflight.already_in_state,
            "paused": preflight.pause.paused,
            "paused_by_external_override": preflight.pause.paused_by_external_override,
            "event": ev_val,
        });
        if let Some(tid) = preflight.task_id {
            body["task_id"] = json!(tid);
        }
        if let Some(stage) = preflight.resume_stage {
            body["resume_stage"] = json!(stage);
        }
        if let Some(reason) = preflight.pause.pause_reason {
            body["pause_reason"] = json!(reason);
        }
        if let Some(warning) = preflight.pause.warning {
            body["warning"] = json!(warning);
        }
        return Ok((status, body));
    }
    let (principal, row) = require_agent(store, call.id)?;
    if action == "model" || action == "set_model" {
        require_ui_roster_admin(cfg, store, untrusted, caller)?;
        let raw = req_str("model", req["model"].as_str().unwrap_or(""))?;
        let now_ms = now_epoch_ms();
        let cat = collect_plugin_model_catalog(
            cfg,
            store,
            path,
            now_ms,
            call.runtime_objects,
            true,
        )?;
        let model = resolve_and_validate_model(&raw, &cat, None)?;
        let updated_row = actor_patch_spec(
            store,
            caller,
            principal.as_str(),
            [("model".into(), Some(json!(model)))],
            None,
        )?
        .ok_or_else(|| ApiErr::not_found(format!("agent '{principal}' not found")))?;
        let (_, _, _, updated) =
            actor_to_ui_json(&updated_row, cfg.stale_after_secs, now_epoch_ms());
        return Ok((
            StatusCode::OK,
            json!({ "ok": true, "store_id": m.store_id, "principal": principal, "action": "model", "model": model, "agent": updated }),
        ));
    }
    if action == "interrupt" {
        let mut pl = json!({ "principal": principal });
        if let Some(reason) = opt_trimmed(req["reason"].as_str()) {
            pl["reason"] = json!(reason);
        }
        let target = format!("agent:{principal}");
        let ev = store.emit_event(caller, "interrupt", &target, Some(pl))?;
        return Ok((
            StatusCode::ACCEPTED,
            json!({
                "ok": true,
                "store_id": m.store_id,
                "principal": principal,
                "action": "interrupt",
                "deleted": false,
                "event": ev,
            }),
        ));
    }
    if action == "delete" {
        require_ui_roster_admin(cfg, store, untrusted, caller)?;
        let force = req["force"].as_bool().unwrap_or(true);
        return delete_agent_in_store(cfg, m, caller, &principal, &row, !force, force);
    }
    let (kind, status) = match action {
        "start" => ("agent.start", StatusCode::ACCEPTED),
        _ => return Err(ApiErr::not_found("not found")),
    };
    require_ui_roster_admin(cfg, store, untrusted, caller)?;
    let now_ms = now_epoch_ms();
    let rows = agent_list(store, None, None)?;
    let target = resolve_supervisor_target(cfg, &rows, Some(&row), &principal, now_ms)?;
    let mut pl = json!({ "principal": principal });
    if let Some(mod_name) = opt_trimmed(req["model"].as_str()) {
        pl["model"] = json!(mod_name);
    }
    let ev = store.emit_event(caller, kind, &target, Some(pl))?;
    Ok((
        status,
        json!({ "ok": true, "store_id": m.store_id, "principal": principal, "action": action, "deleted": false, "event": ev }),
    ))
}

async fn handle_agent_action(
    state: &AppState,
    headers: &HeaderMap,
    id: String,
    action: String,
    query: &HashMap<String, String>,
    body: &[u8],
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(headers)?;
    let untrusted = crate::auth::is_http_untrusted(headers);
    let req: Value = parse_req_json(body, &action)?;
    let sid = extract_store_id_param(query, Some(&req))?;
    let runtime_objects = state.plugin_host.object_descriptors();
    let resp = run_json_for_store(state, sid.as_deref(), move |cfg, m| {
        execute_agent_action_with(
            cfg,
            &m,
            untrusted,
            &caller,
            AgentActionCall {
                id: &id,
                action: &action,
                req: &req,
                runtime_objects: &runtime_objects,
            },
        )
    })
    .await?;
    state.read_cache.invalidate_observatory(None);
    Ok(resp)
}

async fn invalidate_catalog_if_ok(s: &AppState, res: Result<Response, ApiErr>) -> Result<Response, ApiErr> {
    let r = res?;
    if r.status().is_success() {
        s.read_cache.invalidate_catalog();
    }
    Ok(r)
}

async fn handle_post_config_cached(
    State(s): State<AppState>,
    headers: HeaderMap,
    b: Bytes,
) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_post_config(State(s.clone()), headers, b).await).await
}

async fn handle_post_skill_paths_cached(State(s): State<AppState>, headers: HeaderMap, q: Query<HashMap<String, String>>, b: Bytes) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_post_skill_paths(State(s.clone()), headers, q, b).await).await
}

async fn handle_delete_skill_path_cached(State(s): State<AppState>, headers: HeaderMap, q: Query<HashMap<String, String>>, b: Bytes) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_delete_skill_path(State(s.clone()), headers, q, b).await).await
}

async fn handle_post_skill_path_toggle_cached(State(s): State<AppState>, headers: HeaderMap, q: Query<HashMap<String, String>>, b: Bytes) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_post_skill_path_toggle(State(s.clone()), headers, q, b).await).await
}

async fn handle_post_ui_construct(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let mut val: Value = parse_req_json(&b, "ui_construct")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let req: crate::ui_construct::UiConstructArgs = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid ui_construct JSON: {e}")))?;
    let is_live = req.stage == crate::ui_construct::UiConstructStage::Live;
    let resp = run_json_for_store(&s, sid.as_deref(), move |cfg, m| {
        if is_live || untrusted {
            require_ui_roster_admin(cfg, &m.store, untrusted, &caller)?;
        }
        let ui_dir = crate::ui_construct::ui_assets_dir_for_config(cfg.config_path.as_deref());
        let out = crate::ui_construct::apply_ui_construct_with_ui_dir(
            &m.store,
            &caller,
            req,
            ui_dir.as_deref(),
        )
        .map_err(|e| ApiErr(StatusCode::BAD_REQUEST, e))?;
        Ok((StatusCode::OK, out))
    })
    .await?;
    if is_live {
        s.read_cache.invalidate_catalog();
    } else {
        s.read_cache.invalidate_state();
    }
    Ok(resp)
}

async fn handle_post_skills_reload(State(s): State<AppState>, headers: HeaderMap) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let act = s.active.borrow().clone();
    require_ui_roster_admin(&s.cfg, &act.store, untrusted, &caller)?;
    let cfg_path = s.cfg.config_path.clone();
    let plugin_roots = s.cfg.plugin_roots.clone();
    let builtin_roots = s.cfg.builtin_plugin_roots.clone();
    crate::server::blocking(move || -> Result<(), ApiErr> {
        let _ = impromptu_skills::seed_skill_paths_from_config(
            &act.store,
            &caller,
            cfg_path.as_deref(),
        );
        if let Err(e) = crate::plugins::sync_plugin_skills_to_store(
            &act.store,
            cfg_path.as_deref(),
            &plugin_roots,
            &builtin_roots,
        ) {
            eprintln!("[ui] sync_plugin_skills_to_store (/api/skills/reload): {e}");
        }
        Ok(())
    })
    .await?;
    s.plugin_bridge.invalidate_schemas(None);
    s.read_cache.invalidate_catalog();
    Ok(json_ok(StatusCode::OK, json!({ "ok": true })))
}

async fn handle_post_plugins_cached(State(s): State<AppState>, headers: HeaderMap, q: Query<HashMap<String, String>>, b: Bytes) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_post_plugins(State(s.clone()), headers, q, b).await).await
}

async fn handle_post_plugin_toggle_cached(State(s): State<AppState>, headers: HeaderMap, p: Path<String>, q: Query<HashMap<String, String>>, b: Bytes) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_post_plugin_toggle(State(s.clone()), headers, p, q, b).await).await
}

async fn handle_post_plugin_group_toggle_cached(State(s): State<AppState>, headers: HeaderMap, p: Path<String>, q: Query<HashMap<String, String>>, b: Bytes) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_post_plugin_group_toggle(State(s.clone()), headers, p, q, b).await).await
}

async fn handle_patch_plugin_group_config_cached(State(s): State<AppState>, headers: HeaderMap, p: Path<String>, q: Query<HashMap<String, String>>, b: Bytes) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_patch_plugin_group_config(State(s.clone()), headers, p, q, b).await).await
}

async fn handle_post_plugin_restart_cached(State(s): State<AppState>, headers: HeaderMap, p: Path<String>, q: Query<HashMap<String, String>>) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_post_plugin_restart(State(s.clone()), headers, p, q).await).await
}

async fn handle_delete_plugin_cached(State(s): State<AppState>, headers: HeaderMap, p: Path<String>, q: Query<HashMap<String, String>>) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_delete_plugin(State(s.clone()), headers, p, q).await).await
}

async fn handle_post_agent_skills_cached(State(s): State<AppState>, headers: HeaderMap, p: Path<String>, q: Query<HashMap<String, String>>, b: Bytes) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_post_agent_skills(State(s.clone()), headers, p, q, b).await).await
}

async fn handle_delete_agent_skills_cached(State(s): State<AppState>, headers: HeaderMap, p: Path<String>, q: Query<HashMap<String, String>>) -> Result<Response, ApiErr> {
    invalidate_catalog_if_ok(&s, handle_delete_agent_skills(State(s.clone()), headers, p, q).await).await
}

async fn handle_post_models_refresh(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let mut val: Value = parse_req_json(&b, "refresh")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let force = q
        .get("force")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .or_else(|| val.get("force").and_then(Value::as_bool))
        .unwrap_or(true);
    let primary_path = s.active.borrow().store_path.clone();
    let requested_by = caller.principal.clone();
    let target = resolve_target_store(&s, sid.as_deref())?;
    let is_primary = target.store_path == primary_path;
    let cfg = s.cfg.clone();
    let (status, body) = blocking(move || {
        require_ui_roster_admin(&cfg, &target.store, untrusted, &caller)?;
        if let Some(ref c) = cfg.caches {
            c.0.invalidate_observatory(Some(&target.store_path));
        }
        let ev = target.store.emit_event(
            &caller,
            impromptu_models::MODELS_REFRESH_EVENT,
            "*",
            Some(json!({ "requested_by": caller.principal, "force": force })),
        )?;
        Ok((
            StatusCode::ACCEPTED,
            json!({ "ok": true, "store_id": target.store_id, "force": force, "event": ev }),
        ))
    })
    .await?;
    let dispatch_seq = is_primary
        .then(|| body.get("event").and_then(|e| e.get("seq")).and_then(Value::as_u64))
        .flatten();
    if let Some(seq) = dispatch_seq {
        if let Ok(guard) = s.models_refresh_lock.clone().try_lock_owned() {
            let host = std::sync::Arc::clone(&s.plugin_host);
            let cache = std::sync::Arc::clone(&s.read_cache);
            let stop = s.stop.clone();
            let ev_payload = json!({
                "seq": seq,
                "request_seq": seq,
                "kind": impromptu_models::MODELS_REFRESH_EVENT,
                "target": "*",
                "requested_by": requested_by,
                "force": force,
            });
            tokio::spawn(async move {
                let _guard = guard;
                let delivered = host
                    .broadcast_event(impromptu_models::MODELS_REFRESH_EVENT, ev_payload, Some(&stop))
                    .await;
                if delivered > 0 {
                    cache.invalidate_observatory(None);
                }
            });
        }
    }
    s.read_cache.invalidate_observatory(None);
    Ok(json_ok(status, body))
}

fn build_cas_conflict_body(
    store: &Store,
    preconditions: &[Precondition],
    ops: &[CommitOp],
    error: String,
) -> Value {
    let mut reads = Vec::new();
    let mut expected_versions: Vec<Option<u64>> = Vec::new();
    for pre in preconditions {
        if reads.len() >= MAX_SNAPSHOT_READS {
            break;
        }
        match pre {
            Precondition::NodeVersion { id, expected } => {
                reads.push(StoreRead::Node { id: id.clone() });
                expected_versions.push(Some(*expected));
            }
            Precondition::TableVersion { table, pk, expected } => {
                reads.push(StoreRead::TableGet { table: table.clone(), pk: pk.clone() });
                expected_versions.push(Some(*expected));
            }
            Precondition::EdgeExists { .. } => {}
        }
    }
    if reads.is_empty() {
        for op in ops {
            if let CommitOp::PatchNode { id, .. } = op {
                reads.push(StoreRead::Node { id: id.clone() });
                expected_versions.push(None);
                break;
            }
        }
    }
    let Ok(snap) = store.read_snapshot(reads) else {
        return json!({
            "ok": false,
            "code": "E_CAS_CONFLICT",
            "error": error,
        });
    };
    let mut server_version: Option<u64> = None;
    let mut server_record = Value::Null;
    for (res, exp) in snap.results.into_iter().zip(expected_versions) {
        let (actual_ver, rec_val) = match res {
            StoreReadResult::Node(Some(node)) => {
                let ver = Some(node.version);
                (ver, serde_json::to_value(node).unwrap_or(Value::Null))
            }
            StoreReadResult::Node(None) => (Some(0), Value::Null),
            StoreReadResult::TableRow(Some(row)) => {
                let ver = row.version;
                (ver, serde_json::to_value(row).unwrap_or(Value::Null))
            }
            StoreReadResult::TableRow(None) => (Some(0), Value::Null),
            _ => continue,
        };
        let mismatched = match (exp, actual_ver) {
            (Some(e), Some(a)) => a != e,
            (Some(0), None) => !rec_val.is_null(),
            _ => true,
        };
        if mismatched {
            server_version = actual_ver;
            server_record = rec_val;
            break;
        }
    }
    json!({
        "ok": false,
        "code": "E_CAS_CONFLICT",
        "error": error,
        "seq": snap.seq,
        "store_uid": snap.store_uid,
        "server_version": server_version,
        "server_record": server_record,
    })
}

async fn handle_post_commit(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot commit mutations".into(),
        ));
    }
    let mut val: Value = parse_req_json(&b, "commit")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let req: CommitReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid commit JSON: {e}")))?;
    let client_op_id = resolve_client_op_id(&headers, req.client_op_id.as_deref())?;
    let (rbac, tctx) = resolve_ui_trusted_context(&s.cfg, untrusted, &caller)?;
    let rbac_caller = tctx.acting_principal().to_string();
    let mut ops = req.ops;
    let caller_is_human = caller.is_human();
    let normalize_http_principal = |raw: &str, default_p: &str| -> Result<String, ApiErr> {
        let t = raw.trim();
        if t.is_empty() || raw == impromptu_store::OMITTED_ACTOR || t == "human" {
            return Ok(default_p.to_string());
        }
        if impromptu_store::is_store_principal(t) {
            return Err(CommitError::PermissionDenied(
                "permission denied: reserved principal 'store' is forbidden on /api/commit"
                    .into(),
            )
            .into());
        }
        let parsed = Caller::from_external(t).map(|c| c.principal).map_err(|e| -> ApiErr {
            if e.starts_with(impromptu_store::PERMISSION_DENIED_PREFIX) {
                CommitError::PermissionDenied(e).into()
            } else {
                CommitError::Validation(e).into()
            }
        })?;
        if (!caller_is_human || parsed != rbac_caller) && parsed != default_p {
            return Err(CommitError::PermissionDenied(format!(
                "permission denied: caller '{default_p}' cannot forge op principal '{parsed}'"
            ))
            .into());
        }
        Ok(parsed)
    };
    for op in &mut ops {
        match op {
            CommitOp::PutNode { owner, .. } => {
                *owner = normalize_http_principal(owner, &caller.principal)?;
            }
            CommitOp::PatchNode { actor, .. }
            | CommitOp::DeleteNode { actor, .. }
            | CommitOp::AddTags { actor, .. }
            | CommitOp::RemoveTags { actor, .. }
            | CommitOp::PutEdge { actor, .. }
            | CommitOp::DeleteEdge { actor, .. }
            | CommitOp::EmitEvent { actor, .. }
            | CommitOp::TablePut { actor, .. }
            | CommitOp::TablePatch { actor, .. }
            | CommitOp::TableDelete { actor, .. } => {
                *actor = normalize_http_principal(actor, &caller.principal)?;
            }
        }
    }
    let target = resolve_target_store(&s, sid.as_deref())?;
    let touches_reactions = ops.iter().any(|op| match op {
        CommitOp::TablePut { table, .. }
        | CommitOp::TablePatch { table, .. }
        | CommitOp::TableDelete { table, .. } => {
            let t = table.trim();
            t.eq_ignore_ascii_case(impromptu_swarm::TABLE_MESSAGE_REACTIONS)
                || t.eq_ignore_ascii_case(impromptu_swarm::TABLE_REACTION_CATALOG)
        }
        _ => false,
    });
    if touches_reactions {
        let rx_actors = allowed_reaction_actors(&s.cfg, &headers, &caller, &rbac_caller);
        let vs = target.store.clone();
        let vc = caller.clone();
        let mut vops = ops;
        ops = blocking(move || {
            impromptu_swarm::validate_and_normalize_reaction_commit_ops(
                &vs, &vc, &rx_actors, &mut vops,
            )
            .map_err(ApiErr::from)?;
            Ok(vops)
        })
        .await?;
    }
    let touches_read_markers = impromptu_swarm::ops_touch_read_markers(&ops);
    if touches_read_markers {
        let rm_actors = allowed_reaction_actors(&s.cfg, &headers, &caller, &rbac_caller);
        impromptu_swarm::validate_and_normalize_read_marker_commit_ops(
            &caller, &rm_actors, &mut ops,
        )?;
    }
    let preconditions = req.preconditions;
    if let Some(ref op_id) = client_op_id {
        let ls = target.store.clone();
        let lc = caller.clone();
        let lid = op_id.clone();
        let lpre = preconditions.clone();
        let lops = ops.clone();
        match blocking(move || Ok(ls.lookup_commit_dedupe(&lc, &lid, &lpre, &lops))).await? {
            Ok(Some(cached)) => {
                let body = serde_json::to_value(cached)
                    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                return Ok(json_ok(StatusCode::OK, body));
            }
            Ok(None) => {}
            Err(CommitError::IdempotencyConflict(msg)) => {
                let (st, body) = idempotency_mismatch_pair(msg);
                return Ok(json_ok(st, body));
            }
            Err(other) => return Err(other.into()),
        }
    }
    let sf = Some(target.store.scoped_state_fn(&rbac_caller));
    validate_waiting_before_commit_async(&rbac_caller, &ops, &sf).await.map_err(ApiErr::bad)?;
    rbac.validate_commit(&rbac_caller, &ops, &Value::Null, &sf)
        .await
        .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;
    let touches_obs = commit_ops_touch_observatory(&ops);
    let target_store_path = target.store_path.clone();
    let meta = CommitMeta { client_op_id, ..Default::default() };
    let req_human = crate::auth::extract_request_human_user(&headers);
    let resp = run_json_for_store(&s, sid.as_deref(), move |_, m| {
        let commit_res = if touches_read_markers {
            impromptu_swarm::commit_with_monotonic_read_markers(
                &m.store, &caller, &preconditions, &ops, meta,
            )
        } else {
            m.store.commit_with_meta(&caller, &preconditions, &ops, meta)
        };
        match commit_res {
            Ok(res) => {
                if caller_is_human && !res.deduped {
                    let extra: Vec<&str> = req_human.as_deref().into_iter().collect();
                    for n in &res.nodes {
                        if let Err(e) = impromptu_swarm::resolve_human_reply_waits_in_store(&m.store, &caller, n, &extra) {
                            eprintln!("[ui] resolve_human_reply_waits (/api/commit): {e}");
                        }
                    }
                }
                let body = serde_json::to_value(res).map_err(|e| e.to_string())?;
                Ok((StatusCode::OK, body))
            }
            Err(CommitError::IdempotencyConflict(msg)) => Ok(idempotency_mismatch_pair(msg)),
            Err(CommitError::PreconditionFailed(msg)) => Ok((
                StatusCode::CONFLICT,
                build_cas_conflict_body(&m.store, &preconditions, &ops, msg),
            )),
            Err(other) => Err(other.into()),
        }
    })
    .await?;
    if resp.status().is_success() {
        if touches_obs {
            s.read_cache.invalidate_observatory(Some(&target_store_path));
        } else {
            s.read_cache.invalidate_state();
        }
    }
    Ok(resp)
}

pub(crate) use impromptu_telemetry::views::QuotaWindow;

fn opt_q_param(q: &HashMap<String, String>, key: &str) -> Option<String> {
    q.get(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all") && s != "*")
}

fn opt_i64_param(q: &HashMap<String, String>, key: &str) -> Result<Option<i64>, ApiErr> {
    match q.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<i64>()
            .map(Some)
            .map_err(|_| ApiErr::bad(format!("invalid {key} '{raw}'; expected integer epoch ms"))),
    }
}

async fn handle_get_themes(State(state): State<AppState>) -> Result<Response, ApiErr> {
    let active = state.active.borrow().clone();
    let cfg = state.cfg.clone();
    let body = blocking(move || -> Result<Value, ApiErr> {
        let ui_settings = crate::settings::load_ui_settings(cfg.config_path.as_deref())
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let active_theme = ui_settings.core.theme.unwrap_or_else(|| "default".into());
        let mut themes = vec![json!({
            "id": "default",
            "plugin": "builtin",
            "theme_id": "default",
            "title": "Default (Impromptu)",
            "description": "Built-in Impromptu light and dark design tokens.",
            "mode": "both",
            "href": Value::Null,
        })];
        let discovered = crate::plugins::collect_plugin_themes(
            &active.store,
            cfg.config_path.as_deref(),
            &cfg.plugin_roots,
        )?;
        themes.extend(discovered);
        Ok(json!({ "active_theme": active_theme, "themes": themes }))
    })
    .await?;
    Ok(json_ok(StatusCode::OK, body))
}

async fn handle_get_plugin_theme(
    State(state): State<AppState>,
    Path((plugin, file)): Path<(String, String)>,
) -> Result<Response, ApiErr> {
    let active = state.active.borrow().clone();
    let cfg = state.cfg.clone();
    let css = blocking(move || -> Result<String, ApiErr> {
        crate::plugins::read_plugin_theme_css(
            &active.store,
            cfg.config_path.as_deref(),
            &plugin,
            &file,
            &cfg.plugin_roots,
        )
        .map_err(|(code, msg)| {
            ApiErr(StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), msg)
        })
    })
    .await?;
    Ok(axum::response::IntoResponse::into_response((
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        css,
    )))
}

fn parse_usage_query_params(
    q: &HashMap<String, String>,
    include_series: bool,
) -> Result<OwnedUsageQueryParams, ApiErr> {
    let win = QuotaWindow::parse(q.get("window").map(String::as_str)).map_err(ApiErr::bad)?;
    let endpoint = opt_q_param(q, "endpoint");
    let bucket = q.get("bucket").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let agent = opt_q_param(q, "agent");
    let model = opt_q_param(q, "model");
    let slot = opt_q_param(q, "slot");
    let query_str = opt_q_param(q, "q");
    let group_by = match opt_q_param(q, "group_by") {
        Some(raw) => Some(UsageGroupBy::parse(Some(&raw)).map_err(ApiErr::bad)?),
        None => None,
    };
    let focus = opt_q_param(q, "focus");
    let rank_by = opt_q_param(q, "rank_by").or_else(|| opt_q_param(q, "metric"));
    let since_override = opt_i64_param(q, "since_ms")?;
    let until_override = opt_i64_param(q, "until_ms")?;
    Ok(OwnedUsageQueryParams {
        include_series,
        win,
        endpoint,
        bucket,
        agent,
        model,
        slot,
        query: query_str,
        group_by,
        focus,
        rank_by,
        since_override,
        until_override,
    })
}

async fn run_usage_query_route(
    state: AppState,
    q: HashMap<String, String>,
    include_series: bool,
) -> Result<Response, ApiErr> {
    let params = parse_usage_query_params(&q, include_series)?;
    let force = q
        .get("force")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let sid = extract_store_id_param(&q, None)?;
    let target = resolve_target_store(&state, sid.as_deref())?;
    let cfg = state.cfg.clone();
    let bytes = blocking(move || -> Result<Bytes, ApiErr> {
        if force {
            if let Some(ref cache) = cfg.caches {
                cache.0.invalidate_observatory(Some(&target.store_path));
            }
        }
        Ok(collect_usage_query_bytes_swr(&cfg, &target, &params, now_epoch_ms())?)
    })
    .await?;
    Ok(axum::response::IntoResponse::into_response((
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )))
}

async fn handle_get_usage_summary(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    run_usage_query_route(state, q, false).await
}

async fn handle_get_usage_series(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    run_usage_query_route(state, q, true).await
}

async fn handle_get_usage_events(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&q, None)?;
    let since_ms = opt_i64_param(&q, "since_ms")?.unwrap_or(0).max(0);
    let until_ms = opt_i64_param(&q, "until_ms")?;
    let limit = match q.get("limit").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => Some(100),
        Some(raw) => {
            let parsed = raw
                .parse::<usize>()
                .map_err(|_| ApiErr::bad(format!("invalid limit '{raw}'; expected positive integer")))?;
            if parsed == 0 {
                return Err(ApiErr::bad("invalid limit '0'; expected positive integer"));
            }
            Some(parsed.min(impromptu_telemetry::MAX_USAGE_QUERY_LIMIT))
        }
    };
    let filter = impromptu_telemetry::UsageEventsFilter {
        task_id: opt_q_param(&q, "task_id"),
        session_id: opt_q_param(&q, "session_id"),
        agent_id: opt_q_param(&q, "agent"),
        bucket_key: q.get("bucket").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        endpoint: opt_q_param(&q, "endpoint"),
        model: opt_q_param(&q, "model"),
        since_ms,
        until_ms,
        limit,
    };
    let target = resolve_target_store(&state, sid.as_deref())?;
    let val = blocking(move || -> Result<Value, ApiErr> {
        Ok(collect_usage_events_json(&target, &filter)?)
    })
    .await?;
    Ok(json_ok(StatusCode::OK, val))
}

async fn handle_get_quota_summary(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let win = QuotaWindow::parse(q.get("window").map(String::as_str)).map_err(ApiErr::bad)?;
    let provider = opt_q_param(&q, "provider");
    let surface = opt_q_param(&q, "surface");
    let bucket_key = q
        .get("bucket_key")
        .or_else(|| q.get("bucket"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let force = q
        .get("force")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let sid = extract_store_id_param(&q, None)?;
    let target = resolve_target_store(&state, sid.as_deref())?;
    let cfg = state.cfg.clone();
    let params = QuotaSummaryParams { win, provider, surface, bucket_key };
    let (bytes, gz) = blocking(move || -> Result<(Bytes, Option<Bytes>), ApiErr> {
        if force {
            if let Some(ref cache) = cfg.caches {
                cache.0.invalidate_observatory(Some(&target.store_path));
            }
        }
        Ok(collect_quota_summary_bytes_swr(&cfg, &target, &params, now_epoch_ms())?)
    })
    .await?;
    Ok(crate::server::build_json_etag_response(&method, &headers, bytes, gz))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BulkAction { SetModel, Start, Stop, Delete }

impl BulkAction {
    fn parse(raw: &str) -> Result<Self, ApiErr> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "set_model" | "model" => Ok(Self::SetModel),
            "start" => Ok(Self::Start),
            "stop" => Ok(Self::Stop),
            "delete" => Ok(Self::Delete),
            other => Err(ApiErr::bad(format!("invalid bulk action '{other}'; expected set_model, start, stop, or delete"))),
        }
    }
    fn canonical_name(self) -> &'static str { ["set_model", "start", "stop", "delete"][self as usize] }
    fn agent_action_name(self) -> &'static str { ["model", "start", "stop", "delete"][self as usize] }
}

#[derive(Deserialize)]
struct BulkTargetReq {
    #[serde(default)]
    store_id: Option<String>,
    #[serde(alias = "id")]
    agent_id: String,
}

#[derive(Deserialize)]
struct BulkAgentsReq {
    action: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    targets: Vec<BulkTargetReq>,
}

fn bulk_err(store_id: &str, agent_id: &str, status: u16, error: &str) -> Value {
    json!({ "store_id": store_id, "agent_id": agent_id, "ok": false, "status": status, "error": error })
}

async fn handle_post_agents_bulk(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let mut val: Value = parse_req_json(&body, "bulk agents")?;
    let default_sid = extract_and_strip_store_id(&q, &mut val)?;
    let req: BulkAgentsReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid bulk agents JSON: {e}")))?;
    let action = BulkAction::parse(&req.action)?;
    if req.targets.is_empty() { return Err(ApiErr::bad("targets must not be empty")); }
    let model = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if action == BulkAction::SetModel && model.is_none() {
        return Err(ApiErr::bad("model is required for set_model bulk action"));
    }
    let resolved: Vec<(Result<MountedStore, String>, String, String)> = req.targets.iter().map(|t| {
        let sid_hint = t.store_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).or(default_sid.as_deref());
        (resolve_target_store(&state, sid_hint).map_err(|ApiErr(_, msg)| msg), sid_hint.unwrap_or("").to_string(), t.agent_id.trim().to_string())
    }).collect();
    let cfg = state.cfg.clone();
    let payload_val = model.map_or_else(|| json!({}), |m| json!({ "model": m }));
    let out = blocking(move || -> Result<Value, ApiErr> {
        let mut results = Vec::with_capacity(resolved.len());
        let (mut succeeded, mut failed) = (0usize, 0usize);
        for (store_res, sid_label, agent_id) in resolved {
            let m = match store_res {
                Ok(m) => m,
                Err(err) => { failed += 1; results.push(bulk_err(&sid_label, &agent_id, 404, &err)); continue; }
            };
            if agent_id.is_empty() {
                failed += 1; results.push(bulk_err(&m.store_id, "", 400, "agent_id must not be empty")); continue;
            }
            match execute_agent_action(&cfg, &m, untrusted, &caller, &agent_id, action.agent_action_name(), &payload_val) {
                Ok((status, result)) => {
                    succeeded += 1;
                    results.push(json!({ "store_id": m.store_id, "agent_id": agent_id, "ok": true, "status": status.as_u16(), "result": result }));
                }
                Err(ApiErr(status, msg)) => {
                    failed += 1; results.push(bulk_err(&m.store_id, &agent_id, status.as_u16(), &msg));
                }
            }
        }
        Ok(json!({ "ok": failed == 0, "action": action.canonical_name(), "total": results.len(), "succeeded": succeeded, "failed": failed, "results": results }))
    }).await?;
    state.read_cache.invalidate_observatory(None);
    Ok(json_ok(StatusCode::OK, out))
}

pub(crate) async fn handle_get_transcribe_status(State(state): State<AppState>) -> Response {
    let status = state.transcribe.status().await;
    json_ok(StatusCode::OK, status)
}

pub(crate) async fn handle_post_transcribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let _caller = crate::auth::resolve_http_caller(&headers)?;
    if crate::auth::is_http_untrusted(&headers) {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "untrusted_data provenance cannot transcribe audio".into(),
        ));
    }
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let resp = state
        .transcribe
        .transcribe(content_type, body.to_vec())
        .await
        .map_err(|err| match err {
            impromptu_speech2text::TranscribeError::Disabled => {
                ApiErr(StatusCode::SERVICE_UNAVAILABLE, err.to_string())
            }
            impromptu_speech2text::TranscribeError::NotConfigured(msg) => {
                ApiErr(StatusCode::SERVICE_UNAVAILABLE, msg)
            }
            impromptu_speech2text::TranscribeError::BadRequest(msg) => {
                ApiErr(StatusCode::BAD_REQUEST, msg)
            }
            impromptu_speech2text::TranscribeError::PayloadTooLarge(msg) => {
                ApiErr(StatusCode::PAYLOAD_TOO_LARGE, msg)
            }
            impromptu_speech2text::TranscribeError::UnsupportedMediaType(msg) => {
                ApiErr(StatusCode::UNSUPPORTED_MEDIA_TYPE, msg)
            }
            impromptu_speech2text::TranscribeError::RateLimited(msg) => {
                ApiErr(StatusCode::TOO_MANY_REQUESTS, msg)
            }
            impromptu_speech2text::TranscribeError::Upstream(msg) => {
                ApiErr(StatusCode::BAD_GATEWAY, msg)
            }
        })?;
    Ok(json_ok(StatusCode::OK, resp))
}

#[cfg(test)]
mod telemetry_fallback_tests {
    use super::*;
    use impromptu_store::{ColDef, ColType, CommitOp, SqlVal, TableQuery, TableSchema};
    use std::collections::BTreeMap;

    const QUOTA_PROFILES_SCHEMA: TableSchema = TableSchema {
        name: "quota_profiles",
        primary_key: "bucket_key",
        columns: &[
            ColDef { name: "bucket_key", ty: ColType::Text, nullable: false },
            ColDef { name: "remaining_fraction", ty: ColType::Real, nullable: true },
        ],
        indexes: &[],
        versioned: false,
    };

    #[test]
    fn snapshot_err_branch_falls_back_for_registered_empty_telemetry_table() {
        let tmp = tempfile::Builder::new()
            .prefix("imp-tel-snap-")
            .tempdir_in(
                std::env::var_os("TEST_TMPDIR")
                    .or_else(|| std::env::var_os("TMPDIR"))
                    .unwrap_or_else(|| "/tmp".into()),
            )
            .expect("tempdir");
        // Primary `store.db` has `quota_profiles` registered (0 rows) and `models` unregistered.
        let primary = impromptu_store::open_store_path(tmp.path().join("store.db"))
            .expect("open store.db");
        primary
            .ensure_table(&QUOTA_PROFILES_SCHEMA)
            .expect("ensure empty quota_profiles on store.db");

        // Sibling `telemetry.db` holds the real `quota_profiles` row.
        let tel = impromptu_store::open_store_path(
            tmp.path().join(impromptu_telemetry::TELEMETRY_DB_FILENAME),
        )
        .expect("open telemetry.db");
        tel.ensure_table(&QUOTA_PROFILES_SCHEMA)
            .expect("ensure quota_profiles on telemetry.db");
        let values = BTreeMap::from([
            ("bucket_key".to_string(), SqlVal::Text("anthropic:api:opus".to_string())),
            ("remaining_fraction".to_string(), SqlVal::Real(0.74)),
        ]);
        tel.commit(
            &[],
            &[CommitOp::TablePut {
                table: "quota_profiles".to_string(),
                pk: SqlVal::Text("anthropic:api:opus".to_string()),
                values,
                actor: "test".to_string(),
                silent: true,
            }],
        )
        .expect("insert quota row in telemetry.db");

        // Mixed Snapshot hits the `Err` branch (because `models` is unregistered) and must still
        // fall back to `telemetry.db` for the registered-but-empty `quota_profiles` read.
        let reads = vec![
            StoreRead::TableQuery {
                table: "models".to_string(),
                query: TableQuery::default(),
            },
            StoreRead::TableQuery {
                table: "quota_profiles".to_string(),
                query: TableQuery::default(),
            },
        ];
        let (_meta, res) =
            execute_snapshot_with_telemetry_fallback(&primary, reads).expect("mixed snapshot ok");
        let StoreReadResult::Snapshot(snap) = res else {
            panic!("expected Snapshot result");
        };
        assert_eq!(snap.results.len(), 2);
        assert!(matches!(&snap.results[0], StoreReadResult::TableRows(r) if r.is_empty()));
        match &snap.results[1] {
            StoreReadResult::TableRows(rows) => {
                assert_eq!(rows.len(), 1, "expected telemetry.db fallback row");
                assert_eq!(
                    rows[0].columns.get("bucket_key"),
                    Some(&SqlVal::Text("anthropic:api:opus".to_string()))
                );
                assert_eq!(
                    rows[0].columns.get("remaining_fraction"),
                    Some(&SqlVal::Real(0.74))
                );
            }
            other => panic!("expected TableRows for quota_profiles, got {other:?}"),
        }
    }
}
