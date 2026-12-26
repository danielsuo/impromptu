//! Tasks-owned Pipeline read & capability-gated control HTTP API (`specs/tasks.md`):
//! - `GET  /api/tasks/pipeline?window=<6h|24h|4d|7d>&executor=<all|id>&source=<all|id>&tz_offset_min=<-840..840>`
//! - `POST /api/tasks/pipeline/control`
//!
//! Shares the snapshot & single-pass stage/lane/item/trends projection in [`crate::flywheel_index`]
//! and [`crate::api_flywheel_hot`] while remaining 100% owned by `plugins/tasks` and error-free
//! when `plugins/flywheel` is disabled or absent (projecting all tasks, live dispatch/worker
//! telemetry, and honest unconfigured `Submit` / `Promote` lane states without fake `0`s).

use crate::api_flywheel_hot::{
    parse_tz_offset_min, project_dashboard_json_with_tz, sanitize_filter_token, FlywheelWindow,
};
use crate::api_ops::{
    bounded_op_outcome, extract_client_op_id, run_reserved_op_sync, OpExecOk, ReservedOpCtx,
    ReservedOpResult,
};
use crate::auth::AuthContext;
use crate::flywheel_index::{
    has_explicit_park_marker, invalidate_flywheel_store, is_task_actively_dispatch_parked,
    is_task_stopped_node, load_dispatch_parked_map, load_tasks_pipeline_snapshot_bounded,
    read_merge_train_summary, spawn_flywheel_bg_refresh, CanonicalItem, EncodedPayload,
};
use crate::flywheel_rpc::{
    execute_verified_flywheel_control, is_flywheel_running, require_flywheel_write_caller,
};
use crate::multistore::{extract_store_id_param, resolve_target_store};
use crate::plugins::{disabled_plugin_names_or_warn, try_read_plugin_records};
use crate::server::{
    blocking, build_private_weak_etag_response, compute_viewer_etag_scope, parse_req_json,
    weak_content_etag, ApiErr, AppState,
};
use crate::services::resolved_config_stamp;
use crate::tasks_cache::encode_json_payload;
use axum::body::{to_bytes, Bytes};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use impromptu_services::plugin_host::PluginRunState;
use impromptu_store::backend::DEFAULT_HUMAN_PRINCIPAL;
use impromptu_store::{
    epoch_now_ms, format_state_node_id, is_human_principal, normalize_tags, sha256_hex_json,
    Caller, CommitError, CommitOp, Node, Precondition, Store,
};
use impromptu_swarm::task_dispatch::{
    is_task_hard_terminal, EVENT_TASK_DISPATCH_PAUSE, EVENT_TASK_DISPATCH_RESUME,
    STATE_TASK_DISPATCH_PAUSE,
};
use impromptu_swarm::{
    eval_actor_liveness, extract_submitted_change_id, roster_agent_list, status_of,
    DEFAULT_STALE_AFTER_SECS,
};
use impromptu_tasks::{
    has_tag, is_container_node, load_active_tasks, validate_task_id, EDGE_KIND_CHILD_OF,
    EDGE_KIND_SUBTASK_OF, PLUGIN_NAME, TAG_SUPERSEDED, TAG_TASK,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) const TASKS_PIPELINE_CONTROL_PATH: &str = "/api/tasks/pipeline/control";
const MAX_CONTROL_REASON_CHARS: usize = 512;
const MAX_UNPARK_ALL_TASKS: usize = 100;
const UNPARK_ALL_ONE_WAY_THRESHOLD: usize = 3;
const PIPELINE_RESPONSE_REUSE_TTL: Duration = Duration::from_secs(15);
const MAX_PIPELINE_CACHED_RESPONSES: usize = 128;
const RETRY_RESET_BODY_KEYS: &[&str] = &[
    "parked",
    "circuit_open",
    "circuit_opened_at_ms",
    "parked_stage",
    "parked_reason",
    "consecutive_failures",
    "submit_consecutive_failures",
    "submit_next_retry_at_ms",
    "canary_failures",
    "next_canary_retry_at_ms",
    "last_dispatch_deferred",
    "last_canary_deferred",
    "dispatch_attempts",
    "needs_redispatch",
];

#[derive(Clone, PartialEq, Eq, Hash)]
struct PipelineCacheKey {
    store_path: PathBuf,
    store_id: String,
    store_uid: String,
    head_seq: u64,
    cfg_stamp: Option<(u64, u128)>,
    window: &'static str,
    executor: String,
    source: String,
    tz_offset_min: i32,
    caps_bits: u8,
}

struct CachedPipelineResp {
    computed_at: Instant,
    payload: EncodedPayload,
}

fn pipeline_cache() -> &'static Mutex<HashMap<PipelineCacheKey, CachedPipelineResp>> {
    static CACHE: OnceLock<Mutex<HashMap<PipelineCacheKey, CachedPipelineResp>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lookup_pipeline_cache(key: &PipelineCacheKey) -> Option<EncodedPayload> {
    let g = pipeline_cache().lock().unwrap_or_else(|e| e.into_inner());
    g.get(key)
        .filter(|e| e.computed_at.elapsed() < PIPELINE_RESPONSE_REUSE_TTL)
        .map(|e| e.payload.clone())
}

fn store_pipeline_cache(key: PipelineCacheKey, payload: EncodedPayload) {
    let mut g = pipeline_cache().lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|_, v| v.computed_at.elapsed() < PIPELINE_RESPONSE_REUSE_TTL);
    if g.len() >= MAX_PIPELINE_CACHED_RESPONSES {
        if let Some(oldest) = g.iter().min_by_key(|(_, v)| v.computed_at).map(|(k, _)| k.clone()) {
            g.remove(&oldest);
        }
    }
    g.insert(key, CachedPipelineResp { computed_at: Instant::now(), payload });
}

fn invalidate_pipeline_cache(store_path: &Path) {
    let mut g = pipeline_cache().lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|k, _| k.store_path != store_path);
}

pub(crate) fn tasks_pipeline_routes() -> axum::Router<AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/api/tasks/pipeline", get(handle_get_tasks_pipeline))
        .route("/api/tasks/pipeline/control", post(handle_post_tasks_pipeline_control))
}

fn no_store_json(status: StatusCode, payload: Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Json(payload),
    )
        .into_response()
}

fn extract_pipeline_store_id(
    q: &HashMap<String, String>,
    body: Option<&Value>,
) -> Result<Option<String>, ApiErr> {
    let q_store = q.get("store").map(String::as_str).map(str::trim).filter(|s| !s.is_empty());
    let sid = extract_store_id_param(q, body)?;
    match (sid, q_store) {
        (Some(a), Some(b)) if a != b => Err(ApiErr::bad(format!(
            "conflicting store_id ('{a}') and store ('{b}') parameters"
        ))),
        (Some(a), _) => Ok(Some(a)),
        (None, Some(b)) => {
            let mut m = HashMap::with_capacity(1);
            m.insert("store_id".to_string(), b.to_string());
            extract_store_id_param(&m, None)
        }
        (None, None) => Ok(None),
    }
}

fn count_live_swarm_role_actors(store: &Store, now_ms: i64) -> Option<(usize, usize)> {
    let actors = roster_agent_list(store, DEFAULT_STALE_AFTER_SECS, now_ms).ok()?;
    let mut workers = 0usize;
    let mut reviewers = 0usize;
    let mut saw_any = false;
    for actor in &actors {
        let spec_role = actor.spec.get("role").and_then(Value::as_str);
        let has_worker =
            actor.tags.iter().any(|t| t == "role:worker") || spec_role == Some("worker");
        let has_reviewer =
            actor.tags.iter().any(|t| t == "role:reviewer") || spec_role == Some("reviewer");
        if !has_worker && !has_reviewer {
            continue;
        }
        saw_any = true;
        let (online, stale, _) = eval_actor_liveness(actor, DEFAULT_STALE_AFTER_SECS, now_ms);
        let busy = online
            && !stale
            && (actor.is_turn_active()
                || actor.working_on.as_deref().is_some_and(|w| !w.trim().is_empty()));
        if busy && has_worker {
            workers += 1;
        }
        if busy && has_reviewer {
            reviewers += 1;
        }
    }
    saw_any.then_some((workers, reviewers))
}

struct PipelineCapabilities {
    swarm_enabled: bool,
    flywheel_enabled: bool,
    flywheel_running: bool,
    dispatch_control: bool,
    train_control: bool,
}

impl PipelineCapabilities {
    const fn bits(&self) -> u8 {
        (self.swarm_enabled as u8)
            | ((self.flywheel_enabled as u8) << 1)
            | ((self.flywheel_running as u8) << 2)
            | ((self.dispatch_control as u8) << 3)
            | ((self.train_control as u8) << 4)
    }
}

fn adapt_pipeline_projection(
    mut val: Value,
    store: &Store,
    store_id: &str,
    caps: &PipelineCapabilities,
    snap_items: &[CanonicalItem],
    worker_pool_max: Option<usize>,
    now_ms: i64,
) -> Value {
    let Some(root) = val.as_object_mut() else {
        return val;
    };
    root.insert("store_id".into(), Value::String(store_id.to_string()));
    root.insert(
        "control_endpoint".into(),
        Value::String(TASKS_PIPELINE_CONTROL_PATH.to_string()),
    );
    root.insert(
        "capabilities".into(),
        json!({
            "dispatch_control": caps.dispatch_control,
            "train_control": caps.train_control,
            "swarm_enabled": caps.swarm_enabled,
            "flywheel_enabled": caps.flywheel_enabled,
            "flywheel_running": caps.flywheel_running,
        }),
    );
    // Drop flywheel-owned triage & project-health fields so the Tasks pipeline contract stays
    // strictly task-pipeline-scoped.
    root.remove("triage_counts");
    root.remove("health_triage_counts");
    root.remove("auto_fixing");
    root.remove("auto_fixing_total");
    root.remove("auto_fixing_truncated");
    if let Some(arr) = root.get_mut("attention_items").and_then(Value::as_array_mut) {
        arr.retain(|item| {
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
            !matches!(kind, "triage" | "gate") && (caps.flywheel_enabled || kind != "train")
        });
        let len = arr.len();
        root.insert("attention_items_total".into(), json!(len));
        root.insert("attention_items_truncated".into(), Value::Bool(false));
    }

    let mut approved_count = 0u64;
    let mut submitted_count = 0u64;
    if let Some(sum) = root.get_mut("summary").and_then(Value::as_object_mut) {
        sum.remove("pending_triage_count");
        sum.remove("triage_counts");
        sum.remove("auto_fixing_count");
        approved_count = sum.get("approved").and_then(Value::as_u64).unwrap_or(0);
        submitted_count = sum.get("submitted").and_then(Value::as_u64).unwrap_or(0);
        // Honest capacity: emit `null` (never fake `0`) when worker pool max is unconfigured.
        let raw_max = sum.get("workers_max").and_then(Value::as_u64).unwrap_or(0);
        if raw_max == 0 && worker_pool_max.is_none() {
            sum.insert("workers_max".into(), Value::Null);
        }
        if caps.swarm_enabled {
            let working = sum.get("working").and_then(Value::as_u64).unwrap_or(0) as usize;
            let in_rev = sum.get("in_review").and_then(Value::as_u64).unwrap_or(0) as usize;
            if let Some((live_w, live_r)) = count_live_swarm_role_actors(store, now_ms) {
                sum.insert("workers_active".into(), json!(working.max(live_w)));
                sum.insert("reviewers_active".into(), json!(in_rev.max(live_r)));
            }
        } else if working_zero(sum) {
            sum.insert("workers_max".into(), Value::Null);
        }
        if !caps.flywheel_enabled {
            sum.insert("live_promoted_rev".into(), Value::Null);
            sum.insert("last_promoted_binary_rev".into(), Value::Null);
            sum.insert("approved_in_batch".into(), Value::Null);
            sum.insert("approved_waiting_batch".into(), Value::Null);
        }
    }

    if let Some(items) = root.get_mut("items").and_then(Value::as_array_mut) {
        let by_id: HashMap<&str, &CanonicalItem> =
            snap_items.iter().map(|it| (it.id.as_str(), it)).collect();
        for entry in items.iter_mut() {
            let Some(obj) = entry.as_object_mut() else { continue };
            let Some(id) = obj.get("id").and_then(Value::as_str) else { continue };
            if let Some(src) = by_id.get(id) {
                obj.insert("owner".into(), json!(src.owner));
                obj.insert("dispatch_parked".into(), Value::Bool(src.dispatch_parked));
                obj.insert("conflict_peeled".into(), Value::Bool(src.conflict_peeled));
                obj.insert("landed_ms".into(), json!(src.landed_ms));
            }
        }
    }

    let approved_ids: BTreeSet<String> = if caps.flywheel_enabled {
        root.get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|it| it.get("stage").and_then(Value::as_str) == Some("approved"))
                    .filter_map(|it| it.get("id").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    let train_batches = if caps.flywheel_enabled {
        read_merge_train_summary(store, &approved_ids)
            .ok()
            .flatten()
            .and_then(|s| serde_json::to_value(s.batches).ok())
            .unwrap_or_else(|| json!([]))
    } else {
        json!([])
    };

    let is_filtered = root.get("executor").and_then(Value::as_str).is_some_and(|v| v != "all")
        || root.get("source").and_then(Value::as_str).is_some_and(|v| v != "all");
    if let Some(lh) = root.get_mut("lane_health").and_then(Value::as_object_mut) {
        if let Some(cb) = lh.get_mut("circuit_breaker").and_then(Value::as_object_mut) {
            cb.insert("configured".into(), Value::Bool(caps.swarm_enabled));
            if is_filtered {
                let filtered_parked = cb
                    .get("parked_items")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                cb.insert("parked_count".into(), json!(filtered_parked));
                if matches!(cb.get("state").and_then(Value::as_str), Some("partial" | "closed")) {
                    let (st, lbl) = if filtered_parked > 0 {
                        ("partial", format!("{filtered_parked} parked"))
                    } else {
                        ("closed", "OK".to_string())
                    };
                    cb.insert("state".into(), Value::String(st.to_string()));
                    cb.insert("label".into(), Value::String(lbl));
                }
            }
        }
        if !caps.flywheel_enabled {
            lh.insert(
                "submit_lane".into(),
                json!({
                    "configured": false,
                    "controls_enabled": false,
                    "state": "unconfigured",
                    "paused": false,
                    "pause_reason": null,
                    "paused_by": null,
                    "queued": approved_count,
                    "in_batch": null,
                    "waiting_batch": null,
                    "active": null,
                    "active_prep": null,
                    "baseline_red": null,
                    "backoff_until_ms": null,
                    "consecutive_errors": null,
                    "last_error": null,
                    "batches": [],
                }),
            );
            lh.insert(
                "promote_lane".into(),
                json!({
                    "configured": false,
                    "controls_enabled": false,
                    "state": "unconfigured",
                    "paused": false,
                    "pause_reason": null,
                    "paused_by": null,
                    "promoting": submitted_count,
                    "promoting_targets": [],
                    "target_tip": null,
                    "live_promoted_rev": null,
                    "last_promoted_rev": null,
                    "last_promoted_binary_rev": null,
                    "blocked_culprit_rev": null,
                    "last_error": null,
                }),
            );
            // Honest unconfigured batch telemetry: `null` instead of fake `0` batch counters.
            lh.insert("merge_train".into(), Value::Null);
        } else {
            if let Some(sl) = lh.get_mut("submit_lane").and_then(Value::as_object_mut) {
                sl.insert("configured".into(), Value::Bool(true));
                sl.insert("controls_enabled".into(), Value::Bool(caps.train_control));
                sl.insert("batches".into(), train_batches);
            }
            if let Some(pl) = lh.get_mut("promote_lane").and_then(Value::as_object_mut) {
                pl.insert("configured".into(), Value::Bool(true));
                pl.insert("controls_enabled".into(), Value::Bool(caps.train_control));
            }
        }
    }
    val
}

fn working_zero(sum: &Map<String, Value>) -> bool {
    sum.get("working").and_then(Value::as_u64).unwrap_or(0) == 0
        && sum.get("in_review").and_then(Value::as_u64).unwrap_or(0) == 0
}

/// Returns `true` when `flywheel` is already running, starting, or cold-start launchable via
/// `PluginHost::reconcile_once` (matching `PluginHost::call_rpc`'s lazy cold-start contract).
fn is_flywheel_rpc_ready(
    state: Option<PluginRunState>,
    active_store: &Store,
    cfg_path: Option<&Path>,
) -> bool {
    match state {
        Some(PluginRunState::Running | PluginRunState::Starting) => true,
        Some(PluginRunState::Stopped | PluginRunState::Stopping | PluginRunState::Error) => false,
        None => {
            impromptu_core::plugin::lookup_builtin_plugin("flywheel").is_some()
                || impromptu_core::plugin::resolve_bare_plugin_exe("impromptu-flywheel").is_some()
                || try_read_plugin_records(active_store).ok().is_some_and(|rows| {
                    rows.iter().any(|r| {
                        r.name == "flywheel"
                            && !r.removed
                            && r.enabled
                            && crate::attachments::is_builtin_plugin_launchable(&r.record, cfg_path)
                    })
                })
        }
    }
}

/// `GET /api/tasks/pipeline` — viewer/store-scoped private weak-ETag projection of the 5-stage
/// task pipeline, 1:1 lanes (`Breaker`, `Workers`, `Submit` + batch history, `Promote`, `Cycle`),
/// Pipeline Items, and `6h|24h|4d|7d` Trends & Dwell.
pub(crate) async fn handle_get_tasks_pipeline(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let window = FlywheelWindow::parse(q.get("window").map(String::as_str)).map_err(ApiErr::bad)?;
    let executor =
        sanitize_filter_token(q.get("executor").map(String::as_str), 64).map_err(ApiErr::bad)?;
    let source =
        sanitize_filter_token(q.get("source").map(String::as_str), 128).map_err(ApiErr::bad)?;
    let tz_offset_min =
        parse_tz_offset_min(q.get("tz_offset_min").map(String::as_str)).map_err(ApiErr::bad)?;
    let sid = extract_pipeline_store_id(&q, None)?;
    let mounted = resolve_target_store(&s, sid.as_deref())?;
    let auth_ref = auth.as_ref().map(|e| &e.0);
    let viewer_scope = compute_viewer_etag_scope(&s.cfg, &headers, auth_ref);
    let fw_state = s.plugin_host.status("flywheel").map(|st| st.state);
    let flywheel_running = fw_state == Some(PluginRunState::Running);
    let tz_s = tz_offset_min.to_string();
    let fw_s = format!("{fw_state:?}");
    let exec_s = executor.clone().unwrap_or_else(|| "all".to_string());
    let src_s = source.clone().unwrap_or_else(|| "all".to_string());
    let qparams = [
        ("window", window.as_str()),
        ("executor", exec_s.as_str()),
        ("source", src_s.as_str()),
        ("tz", tz_s.as_str()),
        ("fw", fw_s.as_str()),
    ];
    let spec = crate::rev_table::DomainRevQuery {
        domain: "tasks",
        extra_domains: &["flywheel", "plugins", "settings"],
        params: &qparams,
        check_cfg: true,
        fence_plugins: true,
        ..crate::rev_table::DomainRevQuery::simple("tasks")
    };
    let (_table, stamp) =
        match crate::rev_table::precheck_domain_rev(&s, &mounted, &method, &headers, auth_ref, &spec)
            .await?
        {
            crate::rev_table::DomainRevCheck::NotModified(resp) => return Ok(resp),
            crate::rev_table::DomainRevCheck::Proceed { table, stamp } => (table, stamp),
        };
    let can_write =
        require_flywheel_write_caller(&s.cfg, &mounted.store, &headers, auth_ref).is_ok();
    let active_store = s.active.borrow().store.clone();
    let cfg_path = s.cfg.config_path.clone();
    let store = mounted.store.clone();
    let store_path = mounted.store_path.clone();
    let store_id = mounted.store_id.clone();

    let (payload, store_uid, needs_refresh, warming) = blocking(move || {
        let disabled = disabled_plugin_names_or_warn(&store, cfg_path.as_deref());
        if disabled.contains(PLUGIN_NAME) {
            return Err(ApiErr::not_found("tasks plugin is disabled"));
        }
        let flywheel_enabled = !disabled.contains("flywheel");
        let swarm_enabled = !disabled.contains("swarm");
        let fw_ready =
            flywheel_enabled && is_flywheel_rpc_ready(fw_state, &active_store, cfg_path.as_deref());
        let caps = PipelineCapabilities {
            swarm_enabled,
            flywheel_enabled,
            flywheel_running: flywheel_enabled && flywheel_running,
            dispatch_control: can_write && swarm_enabled,
            train_control: can_write && fw_ready,
        };
        let store_uid = store.sync_meta().ok().map(|m| m.store_uid).unwrap_or_default();
        let head_seq = store.head_seq().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let (_, cfg_stamp) = resolved_config_stamp(cfg_path.as_deref());
        let cache_key = PipelineCacheKey {
            store_path: store_path.clone(),
            store_id: store_id.clone(),
            store_uid: store_uid.clone(),
            head_seq,
            cfg_stamp,
            window: window.as_str(),
            executor: executor.clone().unwrap_or_else(|| "all".to_string()),
            source: source.clone().unwrap_or_else(|| "all".to_string()),
            tz_offset_min,
            caps_bits: caps.bits(),
        };
        if let Some(hit) = lookup_pipeline_cache(&cache_key) {
            return Ok::<_, ApiErr>((hit, store_uid, false, false));
        }
        let now_ms = epoch_now_ms();
        let (snap, need_bg) = load_tasks_pipeline_snapshot_bounded(
            cfg_path.as_deref(),
            &store,
            &store_path,
            now_ms,
            flywheel_enabled,
        )
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let worker_pool_max = snap.worker_pool_max;
        let raw_proj = project_dashboard_json_with_tz(
            &snap,
            window,
            executor.as_deref(),
            source.as_deref(),
            tz_offset_min,
            now_ms,
        );
        let adapted = adapt_pipeline_projection(
            raw_proj,
            &store,
            &store_id,
            &caps,
            &snap.items,
            worker_pool_max,
            now_ms,
        );
        let encoded = encode_json_payload(&adapted)?;
        if !snap.warming {
            store_pipeline_cache(cache_key, encoded.clone());
        }
        Ok::<_, ApiErr>((encoded, store_uid, need_bg, snap.warming))
    })
    .await?;

    if needs_refresh {
        spawn_flywheel_bg_refresh(&s.cfg, &mounted.store, &mounted.store_path);
    }
    let etag = if warming {
        weak_content_etag(
            "tasks-pipeline",
            &viewer_scope,
            &[mounted.store_id.as_str(), store_uid.as_str()],
            payload.raw.as_ref(),
        )
    } else {
        stamp.etag
    };
    Ok(build_private_weak_etag_response(
        &method,
        &headers,
        etag,
        payload.raw,
        payload.gzip,
    ))
}

fn task_status_lc(node: &Node) -> String {
    status_of(&node.tags, &node.body)
        .unwrap_or_else(|| "todo".to_string())
        .trim()
        .to_ascii_lowercase()
}

fn is_live_container_task(store: &Store, node: &Node) -> Result<bool, String> {
    if is_container_node(node) {
        return Ok(true);
    }
    let dst = format!("node:{}", node.id);
    for kind in [EDGE_KIND_SUBTASK_OF, EDGE_KIND_CHILD_OF] {
        for edge in store.edge_list_kind(None, Some(&dst), Some(kind))? {
            if edge.src != node.id
                && store.node_get(&edge.src)?.is_some_and(|c| {
                    !c.deleted && has_tag(&c.tags, TAG_TASK) && !has_tag(&c.tags, TAG_SUPERSEDED)
                })
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn is_canary_parked(node: &Node) -> bool {
    if node.deleted
        || !has_tag(&node.tags, TAG_TASK)
        || has_tag(&node.tags, TAG_SUPERSEDED)
        || is_container_node(node)
    {
        return false;
    }
    let status = task_status_lc(node);
    if is_task_hard_terminal(&status) || is_task_stopped_node(node, &status) {
        return false;
    }
    let stage_canary = node
        .body
        .get("parked_stage")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("canary"));
    let canary_fails = node.body.get("canary_failures").and_then(Value::as_u64).unwrap_or(0) > 0;
    let is_parked = node
        .tags
        .iter()
        .any(|t| t.eq_ignore_ascii_case("parked") || t.eq_ignore_ascii_case("circuit-open"))
        || node.body.get("parked").and_then(Value::as_bool) == Some(true)
        || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true)
        || stage_canary;
    is_parked && (stage_canary || canary_fails)
}

struct LocalUnparkOp {
    pre: Precondition,
    op: CommitOp,
    prev_status: String,
    prev_reason: Option<String>,
}

fn build_local_unpark_op(
    node: &Node,
    actor: &str,
    reason: Option<&str>,
    now_ms: i64,
    ledger_parked: &HashMap<String, Option<i64>>,
) -> Result<LocalUnparkOp, (StatusCode, Value)> {
    if node.deleted || !has_tag(&node.tags, TAG_TASK) {
        return Err((
            StatusCode::NOT_FOUND,
            json!({ "ok": false, "code": "not_found", "error": format!("task '{}' not found", node.id) }),
        ));
    }
    if is_container_node(node) {
        return Err((
            StatusCode::CONFLICT,
            json!({ "ok": false, "code": "container_task", "error": format!("cannot unpark container task '{}'", node.id) }),
        ));
    }
    let prev_status = task_status_lc(node);
    if has_tag(&node.tags, TAG_SUPERSEDED)
        || is_task_hard_terminal(&prev_status)
        || matches!(
            prev_status.as_str(),
            "landed" | "merged" | "resolved" | "superseded" | "wontfix" | "duplicate"
        )
    {
        return Err((
            StatusCode::CONFLICT,
            json!({ "ok": false, "code": "terminal_task", "error": format!("cannot unpark terminal task '{}'", node.id) }),
        ));
    }
    let is_parked = has_explicit_park_marker(&node.tags, &node.body)
        || is_task_stopped_node(node, &prev_status)
        || is_task_actively_dispatch_parked(node, ledger_parked);
    if !is_parked {
        return Err((
            StatusCode::CONFLICT,
            json!({ "ok": false, "code": "not_parked", "error": format!("task '{}' is not parked", node.id) }),
        ));
    }
    let prev_stage = node
        .body
        .get("parked_stage")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let prev_reason = node
        .body
        .get("parked_reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let prev_co = node.tags.iter().any(|t| t.eq_ignore_ascii_case("circuit-open"))
        || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true);
    let has_sub = extract_submitted_change_id(&node.body).is_some();
    let next_status = if prev_status == "approved"
        || (has_sub && prev_stage.as_deref().is_none_or(|s| s.eq_ignore_ascii_case("canary")))
    {
        "approved"
    } else if prev_status == "in_review" {
        "in_review"
    } else {
        "todo"
    };
    let mut tags: Vec<String> = node
        .tags
        .iter()
        .filter(|t| {
            !t.starts_with("status:")
                && !matches!(
                    t.to_ascii_lowercase().as_str(),
                    "parked" | "circuit-open" | "stopped" | "user-stopped"
                )
        })
        .cloned()
        .collect();
    tags.push(format!("status:{next_status}"));
    let tags = normalize_tags(tags).map_err(|e| {
        (StatusCode::INTERNAL_SERVER_ERROR, json!({ "ok": false, "code": "internal_error", "error": e }))
    })?;
    let mut body = node.body.clone();
    let obj = body.as_object_mut().ok_or_else(|| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "ok": false, "code": "internal_error", "error": "task body must be an object" }),
        )
    })?;
    for key in RETRY_RESET_BODY_KEYS {
        obj.remove(*key);
    }
    obj.remove("stopped");
    if obj.get("blocked_kind").and_then(Value::as_str).is_some_and(|k| {
        let kl = k.trim();
        kl.eq_ignore_ascii_case("parked") || kl.eq_ignore_ascii_case("stopped")
    }) {
        obj.remove("blocked_kind");
        obj.remove("blocked_reason");
    }
    let next_epoch = obj
        .get("unpark_epoch")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(1)
        .max(1);
    let prev_reset = obj.get("circuit_reset_at_ms").and_then(Value::as_i64).unwrap_or(0);
    let ledger_reset = ledger_parked.get(&node.id).copied().flatten().unwrap_or(0);
    let next_reset = now_ms
        .max(prev_reset.saturating_add(1))
        .max(ledger_reset.saturating_add(1))
        .max(1);
    obj.insert("status".into(), Value::String(next_status.to_string()));
    obj.insert("unpark_epoch".into(), json!(next_epoch));
    obj.insert("unpark_at_ms".into(), json!(now_ms));
    obj.insert("unpark_by".into(), Value::String(actor.to_string()));
    obj.insert("circuit_reset_at_ms".into(), json!(next_reset));
    obj.insert(
        "last_unpark".into(),
        json!({
            "prev_status": prev_status,
            "parked_stage": prev_stage,
            "parked_reason": prev_reason,
            "circuit_open": prev_co,
            "unpark_by": actor,
            "unpark_at_ms": now_ms,
            "reason": reason,
        }),
    );
    obj.insert("updated_at_ms".into(), json!(now_ms));
    Ok(LocalUnparkOp {
        pre: Precondition::NodeVersion {
            id: node.id.clone(),
            expected: node.version,
        },
        op: CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags,
            owner: node.owner.clone(),
            body,
        },
        prev_status,
        prev_reason,
    })
}

fn execute_local_dispatch_or_unpark(
    store: &Store,
    caller: &Caller,
    action: &str,
    obj: &Map<String, Value>,
    op_id: Option<&str>,
) -> Result<Value, (StatusCode, Value)> {
    let actor = caller.principal.trim();
    if !is_human_principal(actor) {
        return Err((
            StatusCode::FORBIDDEN,
            json!({ "ok": false, "code": "forbidden", "error": "human principal required" }),
        ));
    }
    let reason = match obj.get("reason").and_then(Value::as_str).map(str::trim) {
        Some(r) if r.chars().count() > MAX_CONTROL_REASON_CHARS => {
            return Err((
                StatusCode::BAD_REQUEST,
                json!({ "ok": false, "code": "invalid_reason", "error": format!("reason exceeds {MAX_CONTROL_REASON_CHARS} characters") }),
            ));
        }
        Some(r) if !r.is_empty() => Some(r.to_string()),
        _ => None,
    };
    let expected_version = match obj.get("expected_version") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                json!({ "ok": false, "code": "invalid_version", "error": "expected_version must be a non-negative integer" }),
            )
        })?),
    };
    let now_ms = store.now_ms().max(epoch_now_ms());
    let map_err = |e: String| {
        if e.contains("version") || e.contains("precondition") {
            (StatusCode::CONFLICT, json!({ "ok": false, "code": "version_conflict", "error": e }))
        } else {
            (StatusCode::INTERNAL_SERVER_ERROR, json!({ "ok": false, "code": "internal_error", "error": e }))
        }
    };
    let map_commit_err = |e: CommitError| match e {
        CommitError::PreconditionFailed(m) | CommitError::IdempotencyConflict(m) => {
            (StatusCode::CONFLICT, json!({ "ok": false, "code": "version_conflict", "error": m }))
        }
        CommitError::PermissionDenied(m) => {
            (StatusCode::FORBIDDEN, json!({ "ok": false, "code": "forbidden", "error": m }))
        }
        CommitError::Validation(m) => {
            (StatusCode::BAD_REQUEST, json!({ "ok": false, "code": "invalid_request", "error": m }))
        }
        CommitError::Vetoed { reason, .. } => {
            (StatusCode::CONFLICT, json!({ "ok": false, "code": "vetoed", "error": reason }))
        }
        other => (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "ok": false, "code": "internal_error", "error": other.to_string() }),
        ),
    };

    match action {
        "pause_dispatch" | "resume_dispatch" | "reset_breaker" => {
            let state_id = impromptu_swarm::task_dispatch::POLICY_TASK_DISPATCH_PAUSE.to_string();
            let existing = store.node_get(&state_id).map_err(map_err)?;
            let legacy_state_id = if !store.is_multi_user().map_err(map_err)? {
                format_state_node_id(DEFAULT_HUMAN_PRINCIPAL, STATE_TASK_DISPATCH_PAUSE).ok()
            } else {
                None
            };
            let legacy_existing = match legacy_state_id.as_deref() {
                Some(lid) => store.node_get(lid).map_err(map_err)?,
                None => None,
            };
            let (prev_ver, prev_paused, prev_reason) = match (&existing, &legacy_existing) {
                (Some(n), _) if !n.deleted => (
                    n.version,
                    n.body.get("paused").and_then(Value::as_bool).unwrap_or(false),
                    n.body
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                ),
                (_, Some(ln)) if !ln.deleted => (
                    0,
                    ln.body.get("paused").and_then(Value::as_bool).unwrap_or(false),
                    ln.body
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                ),
                _ => (0, false, None),
            };
            if let Some(exp) = expected_version {
                if prev_ver != exp {
                    return Err((
                        StatusCode::CONFLICT,
                        json!({
                            "ok": false,
                            "code": "version_conflict",
                            "error": format!("dispatch pause version conflict: expected {exp}, current {prev_ver}"),
                            "current_version": prev_ver,
                        }),
                    ));
                }
            }
            let (door, next_paused, reset_circuit, ev_kind, undo) = match action {
                "pause_dispatch" => (
                    "two_way",
                    true,
                    false,
                    EVENT_TASK_DISPATCH_PAUSE,
                    Some(json!({
                        "action": "resume_dispatch",
                        "label": "Resume dispatch",
                        "endpoint": TASKS_PIPELINE_CONTROL_PATH,
                        "payload": { "action": "resume_dispatch" },
                    })),
                ),
                "resume_dispatch" => (
                    "two_way",
                    false,
                    false,
                    EVENT_TASK_DISPATCH_RESUME,
                    Some(json!({
                        "action": "pause_dispatch",
                        "label": "Pause dispatch",
                        "endpoint": TASKS_PIPELINE_CONTROL_PATH,
                        "payload": {
                            "action": "pause_dispatch",
                            "reason": prev_reason.as_deref().or(reason.as_deref()),
                        },
                    })),
                ),
                _ => ("one_way", false, true, EVENT_TASK_DISPATCH_RESUME, None),
            };
            let mut body = json!({
                "paused": next_paused,
                "updated_by": actor,
                "updated_at_ms": now_ms,
            });
            if let Some(b) = body.as_object_mut() {
                if let Some(ref r) = reason {
                    b.insert("reason".into(), Value::String(r.clone()));
                }
                if next_paused {
                    b.insert("paused_by".into(), Value::String(actor.to_string()));
                    b.insert("paused_at_ms".into(), json!(now_ms));
                } else {
                    b.insert("resumed_by".into(), Value::String(actor.to_string()));
                    b.insert("resumed_at_ms".into(), json!(now_ms));
                }
                if reset_circuit {
                    b.insert("reset_circuit".into(), Value::Bool(true));
                    b.insert("reset_by".into(), Value::String(actor.to_string()));
                }
            }
            let unpark_canary = action == "reset_breaker"
                && obj.get("unpark_canary_tasks").and_then(Value::as_bool).unwrap_or(false);
            let mut touched = vec![state_id.clone()];
            let mut unparked_canary_ids = Vec::new();
            if unpark_canary {
                let active = load_active_tasks(store).map_err(map_err)?;
                let ledger_parked = load_dispatch_parked_map(store).map_err(map_err)?;
                let mut t_pre = Vec::new();
                let mut t_ops = Vec::new();
                for node in &active {
                    if is_canary_parked(node) && !is_live_container_task(store, node).map_err(map_err)? {
                        if let Ok(unpark) = build_local_unpark_op(
                            node,
                            actor,
                            reason.as_deref(),
                            now_ms,
                            &ledger_parked,
                        ) {
                            t_pre.push(unpark.pre);
                            t_ops.push(unpark.op);
                            touched.push(node.id.clone());
                            unparked_canary_ids.push(node.id.clone());
                        }
                    }
                }
                if !t_ops.is_empty() {
                    store.commit_as(caller, &t_pre, &t_ops).map_err(map_commit_err)?;
                }
            }
            // Commit directly under the authenticated Owner/Admin `caller` onto Store-scoped
            // `policy:swarm.task_dispatch.pause` (never `state:human:owner:*` or `"store"`-reserved
            // `state:store:*`). Clean up any legacy `SingleUser` state node on transition.
            let mut pause_pre = vec![Precondition::NodeVersion {
                id: state_id.clone(),
                expected: prev_ver,
            }];
            let mut pause_ops = vec![
                CommitOp::PutNode {
                    id: Some(state_id.clone()),
                    tags: vec![impromptu_swarm::task_dispatch::TAG_KIND_POLICY.to_string()],
                    owner: impromptu_store::OMITTED_ACTOR.to_string(),
                    body,
                },
                CommitOp::EmitEvent {
                    kind: ev_kind.to_string(),
                    actor: caller.principal.clone(),
                    target: state_id.clone(),
                    payload: json!({
                        "action": action,
                        "paused": next_paused,
                        "reset_circuit": reset_circuit,
                        "reason": reason,
                        "actor": actor,
                        "at_ms": now_ms,
                    }),
                },
            ];
            let mut legacy_cleanup: Option<(String, u64)> = None;
            if let (Some(lid), Some(ln)) = (legacy_state_id.as_ref(), legacy_existing.as_ref()) {
                if !ln.deleted {
                    if caller.principal == DEFAULT_HUMAN_PRINCIPAL {
                        pause_pre.push(Precondition::NodeVersion {
                            id: lid.clone(),
                            expected: ln.version,
                        });
                        pause_ops.push(CommitOp::DeleteNode {
                            id: lid.clone(),
                            actor: caller.principal.clone(),
                        });
                    } else {
                        legacy_cleanup = Some((lid.clone(), ln.version));
                    }
                }
            }
            let committed = store
                .commit_as(caller, &pause_pre, &pause_ops)
                .map_err(map_commit_err)?;
            if let Some((lid, lver)) = legacy_cleanup {
                let _ = store.commit_as(
                    &impromptu_store::human_caller(),
                    &[Precondition::NodeVersion { id: lid.clone(), expected: lver }],
                    &[CommitOp::DeleteNode { id: lid, actor: DEFAULT_HUMAN_PRINCIPAL.to_string() }],
                );
            }
            let new_ver = committed
                .nodes
                .iter()
                .find(|n| n.id == state_id)
                .map_or(prev_ver + 1, |n| n.version);
            let changed = reset_circuit
                || prev_paused != next_paused
                || (next_paused && prev_reason != reason)
                || !unparked_canary_ids.is_empty();
            let rid = op_id
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("ctrl-{}", committed.head_seq));
            Ok(json!({
                "ok": true,
                "action": action,
                "changed": changed,
                "receipt": {
                    "op_id": rid,
                    "store_seq": committed.head_seq,
                    "door": door,
                    "actor": actor,
                    "touched_ids": touched,
                    "undo": undo,
                },
                "detail": {
                    "state_id": state_id,
                    "paused": next_paused,
                    "reset_circuit": reset_circuit,
                    "reason": reason,
                    "updated_by": actor,
                    "updated_at_ms": now_ms,
                    "version": new_ver,
                    "unparked_canary_task_ids": unparked_canary_ids,
                },
            }))
        }
        "unpark_task" => {
            let tid = obj
                .get("task_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    (StatusCode::BAD_REQUEST, json!({ "ok": false, "code": "missing_task_id", "error": "task_id is required" }))
                })?;
            validate_task_id(tid).map_err(|e| {
                (StatusCode::BAD_REQUEST, json!({ "ok": false, "code": "invalid_task_id", "error": e }))
            })?;
            let node = store.node_get(tid).map_err(map_err)?.ok_or_else(|| {
                (StatusCode::NOT_FOUND, json!({ "ok": false, "code": "not_found", "error": format!("task '{tid}' not found") }))
            })?;
            if let Some(exp) = expected_version {
                if node.version != exp {
                    return Err((
                        StatusCode::CONFLICT,
                        json!({ "ok": false, "code": "version_conflict", "error": format!("task '{tid}' version conflict"), "current_version": node.version }),
                    ));
                }
            }
            if is_live_container_task(store, &node).map_err(map_err)? {
                return Err((
                    StatusCode::CONFLICT,
                    json!({ "ok": false, "code": "container_task", "error": format!("cannot unpark container task '{tid}'") }),
                ));
            }
            let ledger_parked = load_dispatch_parked_map(store).map_err(map_err)?;
            let LocalUnparkOp { pre, op, prev_status, prev_reason } =
                build_local_unpark_op(&node, actor, reason.as_deref(), now_ms, &ledger_parked)?;
            let committed = store.commit_as(caller, &[pre], &[op]).map_err(map_commit_err)?;
            let new_ver = committed
                .nodes
                .iter()
                .find(|n| n.id == tid)
                .map_or(node.version + 1, |n| n.version);
            let rid = op_id
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("ctrl-{}", committed.head_seq));
            Ok(json!({
                "ok": true,
                "action": "unpark_task",
                "changed": true,
                "receipt": {
                    "op_id": rid,
                    "store_seq": committed.head_seq,
                    "door": "two_way",
                    "actor": actor,
                    "touched_ids": [tid],
                    "undo": {
                        "action": "repark_task",
                        "label": "Re-park task",
                        "endpoint": TASKS_PIPELINE_CONTROL_PATH,
                        "payload": {
                            "action": "repark_task",
                            "task_id": tid,
                            "expected_version": new_ver,
                            "reason": prev_reason,
                        },
                    },
                },
                "detail": { "task_id": tid, "prev_status": prev_status, "version": new_ver },
            }))
        }
        "repark_task" => {
            let tid = obj
                .get("task_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    (StatusCode::BAD_REQUEST, json!({ "ok": false, "code": "missing_task_id", "error": "task_id is required" }))
                })?;
            validate_task_id(tid).map_err(|e| {
                (StatusCode::BAD_REQUEST, json!({ "ok": false, "code": "invalid_task_id", "error": e }))
            })?;
            let node = store
                .node_get(tid)
                .map_err(map_err)?
                .filter(|n| !n.deleted && n.tags.iter().any(|t| t.eq_ignore_ascii_case("task")))
                .ok_or_else(|| {
                    (StatusCode::NOT_FOUND, json!({ "ok": false, "code": "not_found", "error": format!("task '{tid}' not found") }))
                })?;
            if is_live_container_task(store, &node).map_err(map_err)? {
                return Err((
                    StatusCode::CONFLICT,
                    json!({ "ok": false, "code": "container_task", "error": format!("cannot repark container task '{tid}'") }),
                ));
            }
            if has_tag(&node.tags, TAG_SUPERSEDED) || is_task_hard_terminal(&task_status_lc(&node)) {
                return Err((
                    StatusCode::CONFLICT,
                    json!({ "ok": false, "code": "terminal_task", "error": format!("cannot repark terminal task '{tid}'") }),
                ));
            }
            if let Some(exp) = expected_version {
                if node.version != exp {
                    return Err((
                        StatusCode::CONFLICT,
                        json!({ "ok": false, "code": "version_conflict", "error": format!("task '{tid}' version conflict"), "current_version": node.version }),
                    ));
                }
            }
            let mut tags: Vec<String> = node
                .tags
                .iter()
                .filter(|t| !t.starts_with("status:"))
                .cloned()
                .collect();
            tags.push("status:blocked".to_string());
            tags.push("parked".to_string());
            let tags = normalize_tags(tags).map_err(map_err)?;
            let mut body = node.body.clone();
            if let Some(b) = body.as_object_mut() {
                let pr = reason.clone().unwrap_or_else(|| "Re-parked by operator".to_string());
                b.insert("status".into(), Value::String("blocked".to_string()));
                b.insert("parked".into(), Value::Bool(true));
                b.insert("blocked_kind".into(), Value::String("parked".to_string()));
                b.insert("parked_reason".into(), Value::String(pr.clone()));
                b.insert("blocked_reason".into(), Value::String(pr));
                b.insert("updated_at_ms".into(), json!(now_ms));
            }
            let committed = store
                .commit_as(
                    caller,
                    &[Precondition::NodeVersion {
                        id: node.id.clone(),
                        expected: node.version,
                    }],
                    &[CommitOp::PutNode {
                        id: Some(node.id.clone()),
                        tags,
                        owner: node.owner.clone(),
                        body,
                    }],
                )
                .map_err(map_commit_err)?;
            let rid = op_id
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("ctrl-{}", committed.head_seq));
            Ok(json!({
                "ok": true,
                "action": "repark_task",
                "changed": true,
                "receipt": {
                    "op_id": rid,
                    "store_seq": committed.head_seq,
                    "door": "two_way",
                    "actor": actor,
                    "touched_ids": [tid],
                    "undo": null,
                },
                "detail": { "task_id": tid },
            }))
        }
        "unpark_all" => {
            let ids: Vec<String> = obj
                .get("task_ids")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    (StatusCode::BAD_REQUEST, json!({ "ok": false, "code": "missing_task_ids", "error": "task_ids array is required" }))
                })?
                .iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(MAX_UNPARK_ALL_TASKS)
                .collect();
            if ids.is_empty() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    json!({ "ok": false, "code": "empty_task_ids", "error": "task_ids must be non-empty" }),
                ));
            }
            let confirmed = obj.get("confirmed").and_then(Value::as_bool) == Some(true)
                || obj
                    .get("confirm_token")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
            let door = if ids.len() > UNPARK_ALL_ONE_WAY_THRESHOLD {
                if !confirmed {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        json!({
                            "ok": false,
                            "code": "confirmation_required",
                            "error": format!(
                                "unpark_all across {} tasks (> {UNPARK_ALL_ONE_WAY_THRESHOLD}) requires 'confirmed: true' or 'confirm_token'",
                                ids.len()
                            ),
                        }),
                    ));
                }
                "one_way"
            } else {
                "two_way"
            };
            let ledger_parked = load_dispatch_parked_map(store).map_err(map_err)?;
            let mut pres = Vec::new();
            let mut ops = Vec::new();
            let mut touched = Vec::new();
            for tid in &ids {
                validate_task_id(tid).map_err(|e| {
                    (StatusCode::BAD_REQUEST, json!({ "ok": false, "code": "invalid_task_id", "error": e }))
                })?;
                if let Some(node) = store.node_get(tid).map_err(map_err)? {
                    if is_live_container_task(store, &node).map_err(map_err)? {
                        continue;
                    }
                    if let Ok(unpark) = build_local_unpark_op(
                        &node,
                        actor,
                        reason.as_deref(),
                        now_ms,
                        &ledger_parked,
                    ) {
                        pres.push(unpark.pre);
                        ops.push(unpark.op);
                        touched.push(tid.clone());
                    }
                }
            }
            let head_seq = if ops.is_empty() {
                store.head_seq().map_err(map_err)?
            } else {
                store.commit_as(caller, &pres, &ops).map_err(map_commit_err)?.head_seq
            };
            let rid = op_id
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("ctrl-{head_seq}"));
            Ok(json!({
                "ok": true,
                "action": "unpark_all",
                "changed": !touched.is_empty(),
                "receipt": {
                    "op_id": rid,
                    "store_seq": head_seq,
                    "door": door,
                    "actor": actor,
                    "touched_ids": touched,
                    "undo": null,
                },
                "detail": { "unparked_task_ids": touched, "unparked_count": touched.len() },
            }))
        }
        _ => Err((
            StatusCode::BAD_REQUEST,
            json!({ "ok": false, "code": "invalid_action", "error": format!("unsupported pipeline control action '{action}'") }),
        )),
    }
}

async fn rewrite_undo_endpoint(resp: Response) -> Response {
    let status = resp.status();
    if !status.is_success() {
        return resp;
    }
    let Ok(bytes) = to_bytes(resp.into_body(), 1024 * 1024).await else {
        return no_store_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "ok": false, "error": "control response too large" }),
        );
    };
    let Ok(mut val) = serde_json::from_slice::<Value>(&bytes) else {
        return no_store_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "ok": false, "error": "invalid control response JSON" }),
        );
    };
    if let Some(undo) = val
        .get_mut("receipt")
        .and_then(|r| r.get_mut("undo"))
        .and_then(Value::as_object_mut)
    {
        undo.insert("endpoint".into(), Value::String(TASKS_PIPELINE_CONTROL_PATH.to_string()));
    }
    no_store_json(status, val)
}

/// `POST /api/tasks/pipeline/control` — direct-human, `DeviceScope::Owner`, taint-checked,
/// `client_op_id`-idempotent control router for Tasks pipeline lanes.
pub(crate) async fn handle_post_tasks_pipeline_control(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth_ctx: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let parsed = parse_req_json(&raw_body, "tasks pipeline control request");
    let sid = extract_pipeline_store_id(&q, parsed.as_ref().ok())?;
    let mounted = resolve_target_store(&s, sid.as_deref())?;
    let caller = require_flywheel_write_caller(
        &s.cfg,
        &mounted.store,
        &headers,
        auth_ctx.as_ref().map(|e| &e.0),
    )?;
    let mut val = parsed?;
    let client_op_id = extract_client_op_id(&headers, &mut val, &[])?;
    let obj = val
        .as_object_mut()
        .ok_or_else(|| ApiErr::bad("request body must be a JSON object"))?;
    obj.remove("store_id");
    obj.remove("store");
    obj.remove("caller_principal");
    obj.remove("store_path");
    obj.remove("http_envelope");
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiErr::bad("missing required string field 'action'"))?
        .to_ascii_lowercase();
    let is_dispatch_action = matches!(
        action.as_str(),
        "pause_dispatch" | "resume_dispatch" | "reset_breaker" | "unpark_task" | "repark_task" | "unpark_all"
    );
    let is_train_action = matches!(action.as_str(), "pause_train" | "resume_train" | "kick_train");
    if !is_dispatch_action && !is_train_action {
        return Err(ApiErr::bad(format!("unsupported pipeline control action '{action}'")));
    }

    let store_chk = mounted.store.clone();
    let active_chk = s.active.borrow().store.clone();
    let fw_state = s.plugin_host.status("flywheel").map(|st| st.state);
    let cfg_chk = s.cfg.config_path.clone();
    let (flywheel_enabled, swarm_enabled, fw_ready) = blocking(move || {
        let dis = disabled_plugin_names_or_warn(&store_chk, cfg_chk.as_deref());
        if dis.contains(PLUGIN_NAME) {
            return Err(ApiErr::not_found("tasks plugin is disabled"));
        }
        let fw_en = !dis.contains("flywheel");
        let ready = fw_en && is_flywheel_rpc_ready(fw_state, &active_chk, cfg_chk.as_deref());
        Ok::<_, ApiErr>((fw_en, !dis.contains("swarm"), ready))
    })
    .await?;
    if fw_ready && !is_flywheel_running(&s) {
        let _ = s.plugin_host.reconcile_once().await;
    }
    let fw_live = flywheel_enabled && is_flywheel_running(&s);

    if is_train_action {
        if !fw_live {
            return Ok(no_store_json(
                StatusCode::CONFLICT,
                json!({
                    "ok": false,
                    "code": "train_unconfigured",
                    "error": if !flywheel_enabled {
                        "Submit and Promote lanes are not configured while flywheel is disabled"
                    } else {
                        "Submit and Promote landing train is not running"
                    },
                }),
            ));
        }
        let cloned = obj.clone();
        let sp = mounted.store_path.clone();
        let resp =
            execute_verified_flywheel_control(&s, mounted, caller, client_op_id, cloned).await?;
        invalidate_pipeline_cache(&sp);
        return Ok(rewrite_undo_endpoint(resp).await);
    }

    if !swarm_enabled {
        return Ok(no_store_json(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "code": "dispatch_unconfigured",
                "error": "Task dispatcher is disabled",
            }),
        ));
    }
    if fw_live {
        let cloned = obj.clone();
        let sp = mounted.store_path.clone();
        let resp =
            execute_verified_flywheel_control(&s, mounted, caller, client_op_id, cloned).await?;
        invalidate_pipeline_cache(&sp);
        return Ok(rewrite_undo_endpoint(resp).await);
    }

    let clean_obj = obj.clone();
    let req_hash = client_op_id.as_ref().map(|_| {
        sha256_hex_json(&json!({
            "store_id": mounted.store_id,
            "endpoint": TASKS_PIPELINE_CONTROL_PATH,
            "req": clean_obj,
        }))
    });
    let store_path = mounted.store_path.clone();
    let store_id_for_rev = mounted.store_id.clone();
    let boot_id = s.boot_id.clone();
    let presence = std::sync::Arc::clone(&s.presence);
    let outcome =
        blocking(move || -> Result<Result<ReservedOpResult<()>, (StatusCode, Value)>, ApiErr> {
            let rich_err = std::cell::RefCell::new(None);
            let ctx = ReservedOpCtx {
                store: &mounted.store,
                store_id: &mounted.store_id,
                caller: &caller,
                boot_id: &boot_id,
                presence: &presence,
                client_op: client_op_id.as_deref().zip(req_hash.as_deref()),
            };
            let res = run_reserved_op_sync(&ctx, || {
                match execute_local_dispatch_or_unpark(
                    &mounted.store,
                    &caller,
                    &action,
                    &clean_obj,
                    client_op_id.as_deref(),
                ) {
                    Ok(payload) => {
                        let seq = payload
                            .get("receipt")
                            .and_then(|r| r.get("store_seq"))
                            .and_then(Value::as_u64);
                        let stored_outcome = bounded_op_outcome(&payload, || {
                            json!({
                                "ok": payload.get("ok"),
                                "action": payload.get("action"),
                                "changed": payload.get("changed"),
                                "receipt": payload.get("receipt"),
                            })
                        });
                        Ok(OpExecOk {
                            status: StatusCode::OK,
                            body: payload,
                            stored_outcome,
                            seq,
                            extra: (),
                        })
                    }
                    Err((code, body)) => {
                        let msg = body
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("pipeline control rejected")
                            .to_string();
                        *rich_err.borrow_mut() = Some((code, body));
                        Err(ApiErr(code, msg))
                    }
                }
            });
            match res {
                Ok(ok) => Ok(Ok(ok)),
                Err(e) => match rich_err.into_inner() {
                    Some(rich) => Ok(Err(rich)),
                    None => Err(e),
                },
            }
        })
        .await?;

    match outcome {
        Ok(res) => {
            if matches!(res, ReservedOpResult::Executed { .. }) {
                s.read_cache.tasks.invalidate_store(&store_path);
                invalidate_flywheel_store(&store_path);
                invalidate_pipeline_cache(&store_path);
                if let Some(tbl) = s.rev_hub.get(&store_id_for_rev) {
                    tbl.bump_core_domains(&[
                        crate::rev_table::CoreDomain::Flywheel,
                        crate::rev_table::CoreDomain::Tasks,
                    ]);
                }
            }
            let (status, payload) = res.into_pair();
            Ok(no_store_json(status, payload))
        }
        Err((status, payload)) => {
            if status == StatusCode::CONFLICT {
                s.read_cache.tasks.invalidate_store(&store_path);
                invalidate_flywheel_store(&store_path);
                invalidate_pipeline_cache(&store_path);
            }
            Ok(no_store_json(status, payload))
        }
    }
}
