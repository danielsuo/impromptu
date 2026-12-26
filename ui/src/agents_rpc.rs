//! Thin human-gated HTTP/SSE relay to `plugins/agents` over `core::rpc` v1 (`PluginHost`):
//! - `GET  /api/agents/runtimes` (discovered `[contracts] agent_runtime = 1` presets + `PluginSetupState` + models + capabilities)
//! - `GET  /api/agents/profiles` (composed `[agents.<id>]` profiles + coordinator config)
//! - `GET  /api/agents/sessions` & `POST /api/agents/sessions` (`open` | `resume` | `fork`)
//! - `GET  /api/agents/sessions/{id}` & `GET /api/agents/sessions/{id}/{tape,events,checkpoints}`
//! - `POST /api/agents/sessions/{id}/{turn,steer,cancel,revert,close,quota-wake/cancel}`
//! - `GET  /api/agents/interactions` & `POST /api/agents/interactions/{id}/reply`
//! - `GET  /api/agents/quota` (unified `effective_bucket_key` snapshots + `reset_at_ms` + auto-resume wakes)
//! - `GET  /api/agents/events` (live SSE stream of sequenced `agent.event` envelopes)
//!
//! Zero crate dependency on `impromptu_agents` or any concrete runtime plugin; zero domain logic in `ui/src/`.

use crate::auth::{AuthContext, TrustedProxy};
use crate::plugin_setup_rpc::{authorize_human_admin_request, resolve_setup_runtime};
use crate::server::{blocking, json_ok, AppState};
use axum::body::Bytes;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use impromptu_core::lock_or_recover;
use impromptu_core::redact::redact_secrets;
use impromptu_services::plugin_host::{PluginHost, PluginRunState};
use impromptu_services::plugin_setup::{
    evaluate_plugin_setup, load_merged_config_root, PluginSetupReport, SetupApiError,
};
use impromptu_services::settings::{
    CONTRACT_AGENT_RUNTIME, SETTINGS_GROUP_AGENT_RUNTIMES, SETTINGS_GROUP_AGENT_RUNTIMES_TITLE,
};
use impromptu_store::{epoch_now_ms, Store};
use impromptu_swarm::waiting::{handle_agent_waiting_rpc, METHOD_HOST_AGENT_WAITING};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;

const AGENTS_PLUGIN: &str = "agents";
const CONTRACT_VERSION: u32 = 1;
const NOTIFY_AGENT_EVENT: &str = "agent.event";
const METHOD_HOST_AGENT_RUNTIME_CALL: &str = "host/agent_runtime_call";
const AGENT_RUNTIME_METHOD_PREFIX: &str = "agent_runtime/";

const METHOD_SYNC_RUNTIMES: &str = "agents/sync_runtimes";
const METHOD_EVENT_INGEST: &str = "agents/event_ingest";
const METHOD_SESSION_CREATE: &str = "agents/session_create";
const METHOD_SESSION_GET: &str = "agents/session_get";
const METHOD_SESSION_LIST: &str = "agents/sessions_list";
const METHOD_SESSION_RESUME: &str = "agents/session_resume";
const METHOD_SESSION_FORK: &str = "agents/session_fork";
const METHOD_SESSION_REVERT: &str = "agents/session_revert";
const METHOD_SESSION_CLOSE: &str = "agents/session_close";
const METHOD_TURN_START: &str = "agents/turn_start";
const METHOD_TURN_STEER: &str = "agents/turn_steer";
const METHOD_TURN_CANCEL: &str = "agents/turn_cancel";
const METHOD_TAPE_READ: &str = "agents/tape_read";
const METHOD_CHECKPOINTS_LIST: &str = "agents/checkpoints_list";
const METHOD_INTERACTIONS_LIST: &str = "agents/interactions_list";
const METHOD_INTERACTION_RESOLVE: &str = "agents/interaction_resolve";
const METHOD_QUOTA_WAKES_LIST: &str = "agents/quota_wakes_list";
const METHOD_QUOTA_WAKE_CANCEL: &str = "agents/quota_wake_cancel";
const METHOD_QUOTA_OVERVIEW: &str = "agents/quota_overview";

const MAX_AGENTS_BODY_BYTES: usize = 256 * 1024;
const AGENTS_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const SSE_CHANNEL_CAPACITY: usize = 128;

#[derive(Clone, PartialEq, Eq)]
struct AgentsSyncKey {
    restarts: u32,
    started_at_ms: Option<i64>,
    spec_hash: u64,
    plugin_ids: Vec<String>,
    runtime_generations: BTreeMap<String, String>,
    runtime_spec_hashes: BTreeMap<String, u64>,
    config_hash: u64,
}

pub(crate) struct AgentsHostState {
    events: broadcast::Sender<Value>,
    last_synced: Mutex<Option<AgentsSyncKey>>,
    sync_lock: tokio::sync::Mutex<()>,
}

impl AgentsHostState {
    pub(crate) fn attach(host: &Arc<PluginHost>, store: Arc<Store>) -> Arc<Self> {
        let (events, _) = broadcast::channel(512);
        let state = Arc::new(Self {
            events,
            last_synced: Mutex::new(None),
            sync_lock: tokio::sync::Mutex::new(()),
        });
        // Capability-attenuated plugin-to-host RPC relay: strictly `agents` -> enabled
        // `[contracts] agent_runtime = 1` plugins and `agent_runtime/*` methods only.
        let rpc_host = Arc::downgrade(host);
        host.register_host_rpc_handler(
            METHOD_HOST_AGENT_RUNTIME_CALL,
            Arc::new(move |caller_plugin, params| {
                let target_host = rpc_host.upgrade();
                Box::pin(async move {
                    if caller_plugin != AGENTS_PLUGIN {
                        return Err(format!(
                            "plugin '{caller_plugin}' is not authorized to invoke {METHOD_HOST_AGENT_RUNTIME_CALL}"
                        ));
                    }
                    let Some(h) = target_host else {
                        return Err("plugin host is shutting down".into());
                    };
                    let plugin_id = params
                        .get("plugin_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "missing non-empty 'plugin_id'".to_string())?;
                    let method = params
                        .get("method")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| s.starts_with(AGENT_RUNTIME_METHOD_PREFIX))
                        .ok_or_else(|| "method must start with 'agent_runtime/'".to_string())?;
                    let allowed = h.setup_entries().into_iter().any(|(spec, enabled)| {
                        enabled
                            && spec.name == plugin_id
                            && spec.contracts.get(CONTRACT_AGENT_RUNTIME) == Some(&CONTRACT_VERSION)
                    });
                    if !allowed {
                        return Err(format!(
                            "agent_runtime plugin '{plugin_id}' is not enabled or lacks [contracts].{CONTRACT_AGENT_RUNTIME} = {CONTRACT_VERSION}"
                        ));
                    }
                    let inner = params.get("params").cloned().unwrap_or_else(|| json!({}));
                    h.call_rpc(plugin_id, method, inner, Some(AGENTS_RPC_TIMEOUT))
                        .await
                })
            }),
        );
        // Capability-attenuated relay: strictly `agents` -> `plugins/swarm` waiting
        // owner (works identically for in-process and OOP `impromptu-agents`).
        let wait_store = store;
        host.register_host_rpc_handler(
            METHOD_HOST_AGENT_WAITING,
            Arc::new(move |caller_plugin, params| {
                let st = Arc::clone(&wait_store);
                Box::pin(async move {
                    if caller_plugin != AGENTS_PLUGIN {
                        return Err(format!(
                            "plugin '{caller_plugin}' is not authorized to invoke {METHOD_HOST_AGENT_WAITING}"
                        ));
                    }
                    tokio::task::spawn_blocking(move || handle_agent_waiting_rpc(&st, params))
                        .await
                        .map_err(|e| format!("{METHOD_HOST_AGENT_WAITING} task failed: {e}"))?
                })
            }),
        );
        // Forward `agent.event` from runtime plugins into `agents/event_ingest`, and broadcast
        // coordinator-sequenced `agent.event` notifications from `agents` to SSE subscribers.
        let notify_host = Arc::downgrade(host);
        let notify_state = Arc::downgrade(&state);
        host.register_notify_handler(
            NOTIFY_AGENT_EVENT,
            Arc::new(move |source_plugin, params| {
                let target_host = notify_host.upgrade();
                let target_state = notify_state.upgrade();
                Box::pin(async move {
                    if source_plugin == AGENTS_PLUGIN {
                        if let Some(st) = target_state {
                            let _ = st.events.send(params);
                        }
                    } else if let Some(h) = target_host {
                        let allowed_source =
                            h.setup_entries().into_iter().any(|(spec, enabled)| {
                                enabled
                                    && spec.name == source_plugin
                                    && spec.contracts.get(CONTRACT_AGENT_RUNTIME)
                                        == Some(&CONTRACT_VERSION)
                            });
                        if !allowed_source {
                            return;
                        }
                        let claimed = params.get("runtime_id").and_then(Value::as_str);
                        if claimed != Some(source_plugin.as_str()) {
                            return;
                        }
                        let _ = h
                            .call_rpc(
                                AGENTS_PLUGIN,
                                METHOD_EVENT_INGEST,
                                params,
                                Some(Duration::from_secs(10)),
                            )
                            .await;
                    }
                })
            }),
        );
        state
    }
}

pub(crate) fn agents_routes() -> Router<AppState> {
    Router::new()
        .route("/api/agents/runtimes", get(handle_get_runtimes))
        .route("/api/agents/profiles", get(handle_get_profiles))
        .route(
            "/api/agents/sessions",
            get(handle_get_sessions).post(handle_post_sessions),
        )
        .route("/api/agents/sessions/{id}", get(handle_get_session))
        .route("/api/agents/sessions/{id}/tape", get(handle_get_tape))
        .route("/api/agents/sessions/{id}/events", get(handle_get_events))
        .route(
            "/api/agents/sessions/{id}/checkpoints",
            get(handle_get_checkpoints),
        )
        .route("/api/agents/sessions/{id}/turn", post(handle_post_turn))
        .route("/api/agents/sessions/{id}/steer", post(handle_post_steer))
        .route("/api/agents/sessions/{id}/cancel", post(handle_post_cancel))
        .route("/api/agents/sessions/{id}/revert", post(handle_post_revert))
        .route("/api/agents/sessions/{id}/close", post(handle_post_close))
        .route(
            "/api/agents/sessions/{id}/quota-wake/cancel",
            post(handle_post_quota_wake_cancel),
        )
        .route("/api/agents/interactions", get(handle_get_interactions))
        .route(
            "/api/agents/interactions/{id}/reply",
            post(handle_post_interaction_reply),
        )
        .route("/api/agents/quota", get(handle_get_quota))
        .route("/api/agents/events", get(handle_get_all_events))
}

struct RelayErr {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl RelayErr {
    fn new(status: StatusCode, code: &'static str, msg: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: msg.into(),
        }
    }
    fn bad(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", msg)
    }
    fn forbidden(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", msg)
    }
    fn not_found(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", msg)
    }
    fn from_rpc(raw: String) -> Self {
        // `PluginHost::call_rpc` -> `call_raw` formats:
        // `plugin 'agents' rpc '<method>': rpc error <code>: [<checkpoint_code>] <message>`.
        let mut msg = raw.as_str().trim();
        if let Some((prefix, rest)) = msg.split_once(": ") {
            if prefix.starts_with("plugin '") && prefix.contains("' rpc '") {
                msg = rest.trim();
            }
        }
        if let Some((prefix, rest)) = msg.split_once(": ") {
            if prefix
                .strip_prefix("rpc error ")
                .is_some_and(|code| code.parse::<i64>().is_ok())
            {
                msg = rest.trim();
            }
        }
        if let Some((tag, rest)) = msg.strip_prefix('[').and_then(|s| s.split_once("] ")) {
            for (code, status) in [
                ("not_found", StatusCode::NOT_FOUND),
                ("ownership_mismatch", StatusCode::FORBIDDEN),
                ("superseded", StatusCode::CONFLICT),
                ("invalid_session_state", StatusCode::CONFLICT),
                ("invalid_path", StatusCode::BAD_REQUEST),
                ("capability_unsupported", StatusCode::BAD_REQUEST),
                ("blob_missing", StatusCode::UNPROCESSABLE_ENTITY),
                ("runtime_failed", StatusCode::INTERNAL_SERVER_ERROR),
                ("io_error", StatusCode::INTERNAL_SERVER_ERROR),
            ] {
                if tag == code {
                    return Self::new(status, code, rest.trim());
                }
            }
        }
        if msg.contains("is not running") && msg.contains("plugin 'agents'") {
            Self::new(StatusCode::SERVICE_UNAVAILABLE, "plugin_unavailable", msg)
        } else if msg.contains("unknown agent_session")
            || msg.contains("unknown interaction")
            || msg.contains("unknown agent ")
            || msg.contains("unknown runtime")
        {
            Self::not_found(msg)
        } else if msg.contains("already running")
            || msg.contains("cannot start turn")
            || msg.contains("is not open")
            || msg.contains("is not running")
            || msg.contains("has no active turn")
        {
            Self::new(StatusCode::CONFLICT, "conflict", msg)
        } else {
            Self::bad(msg)
        }
    }
}

fn no_store(mut resp: Response) -> Response {
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn ok_json(status: StatusCode, body: Value) -> Response {
    no_store(json_ok(status, body))
}

fn err_resp(err: RelayErr) -> Response {
    ok_json(
        err.status,
        json!({
            "ok": false,
            "code": err.code,
            "error": redact_secrets(&err.message),
        }),
    )
}

fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    is_mutation: bool,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Result<(), RelayErr> {
    authorize_human_admin_request(state, headers, is_mutation, tp, auth, "agent runtime")
        .map(|_| ())
        .map_err(|err| match err {
            SetupApiError::Forbidden(m) => RelayErr::forbidden(m),
            other => RelayErr::bad(other.message()),
        })
}

fn parse_body<T: DeserializeOwned>(body: &Bytes) -> Result<T, RelayErr> {
    if body.len() > MAX_AGENTS_BODY_BYTES {
        return Err(RelayErr::bad(format!(
            "request body exceeds {MAX_AGENTS_BODY_BYTES} bytes"
        )));
    }
    let slice: &[u8] = if body.is_empty() { b"{}" } else { body };
    serde_json::from_slice(slice).map_err(|e| RelayErr::bad(format!("invalid request JSON: {e}")))
}

fn is_agents_running(state: &AppState) -> bool {
    state
        .plugin_host
        .status(AGENTS_PLUGIN)
        .is_some_and(|st| st.state == PluginRunState::Running)
}

async fn call_agents(state: &AppState, method: &str, params: Value) -> Result<Value, RelayErr> {
    state
        .plugin_host
        .call_rpc(AGENTS_PLUGIN, method, params, Some(AGENTS_RPC_TIMEOUT))
        .await
        .map_err(RelayErr::from_rpc)
}

fn enabled_runtime_plugin_ids(state: &AppState) -> Vec<String> {
    state
        .plugin_host
        .setup_entries()
        .into_iter()
        .filter(|(spec, enabled)| {
            *enabled && spec.contracts.get(CONTRACT_AGENT_RUNTIME) == Some(&CONTRACT_VERSION)
        })
        .map(|(spec, _)| spec.name)
        .collect()
}

fn hash_config_root(root: Option<&Value>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some(obj) = root.and_then(Value::as_object) {
        for key in ["plugins", "agents", "deploy"] {
            key.hash(&mut h);
            if let Some(v) = obj.get(key) {
                if let Ok(s) = serde_json::to_string(v) {
                    s.hash(&mut h);
                }
            }
        }
    }
    h.finish()
}

fn file_stamp(path: Option<&std::path::Path>) -> Option<(u64, Option<std::time::SystemTime>)> {
    let meta = std::fs::metadata(path?).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

async fn sync_runtimes(state: &AppState, force: bool) -> Option<Value> {
    let _guard = state.agents.sync_lock.lock().await;
    let Some(agents_status) = state
        .plugin_host
        .status(AGENTS_PLUGIN)
        .filter(|st| st.state == PluginRunState::Running)
    else {
        *lock_or_recover(&state.agents.last_synced) = None;
        return None;
    };
    let mut ids = enabled_runtime_plugin_ids(state);
    ids.sort();
    let mut runtime_generations = BTreeMap::new();
    let mut runtime_spec_hashes = BTreeMap::new();
    for id in &ids {
        if let Some(st) = state
            .plugin_host
            .status(id)
            .filter(|st| st.state == PluginRunState::Running)
        {
            runtime_generations.insert(
                id.clone(),
                format!("{}:{}", st.restarts, st.started_at_ms.unwrap_or(0)),
            );
            runtime_spec_hashes.insert(id.clone(), st.spec_hash);
        }
    }
    let cfg_path = state.cfg.config_path.as_deref().filter(|p| p.is_file());
    let user_overlay = crate::plugins::bundle_default_user_overlay(cfg_path);
    let config_root = load_merged_config_root(cfg_path, user_overlay.as_deref())
        .ok()
        .flatten()
        .map(Value::Object);
    let sync_key = AgentsSyncKey {
        restarts: agents_status.restarts,
        started_at_ms: agents_status.started_at_ms,
        spec_hash: agents_status.spec_hash,
        plugin_ids: ids.clone(),
        runtime_generations: runtime_generations.clone(),
        runtime_spec_hashes,
        config_hash: hash_config_root(config_root.as_ref()),
    };
    if !force && lock_or_recover(&state.agents.last_synced).as_ref() == Some(&sync_key) {
        return None;
    }
    let res = call_agents(
        state,
        METHOD_SYNC_RUNTIMES,
        json!({
            "plugin_ids": ids,
            "config_root": config_root,
            "runtime_generations": runtime_generations,
        }),
    )
    .await
    .ok()?;
    let clean = res
        .get("warnings")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    if clean {
        *lock_or_recover(&state.agents.last_synced) = Some(sync_key);
    } else {
        *lock_or_recover(&state.agents.last_synced) = None;
    }
    Some(res)
}

/// Automatically runs `agents/sync_runtimes` on `PluginHost` startup, reconcile, runtime
/// restart, active-store switch, and config reload so standing deployments boot without
/// waiting for a `/?view=runtimes` HTTP request.
pub(crate) fn spawn_auto_sync(
    state: AppState,
    stop: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut status_rx = state.plugin_host.subscribe_status();
        let mut active_rx = state.active.subscribe();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        let read_stamps = |s: &AppState| {
            let cp = s.cfg.config_path.as_deref();
            let uo = crate::plugins::bundle_default_user_overlay(cp.filter(|p| p.is_file()));
            (file_stamp(cp), file_stamp(uo.as_deref()))
        };
        let mut last_stamps = read_stamps(&state);
        let mut pending = true;
        loop {
            if pending {
                pending = false;
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    _ = sync_runtimes(&state, false) => {}
                }
            }
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                res = status_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                    last_stamps = read_stamps(&state);
                    pending = true;
                }
                res = active_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                    *lock_or_recover(&state.agents.last_synced) = None;
                    pending = true;
                }
                _ = tick.tick() => {
                    let stamps = read_stamps(&state);
                    let unsynced = is_agents_running(&state)
                        && lock_or_recover(&state.agents.last_synced).is_none();
                    if stamps != last_stamps || unsynced {
                        last_stamps = stamps;
                        pending = true;
                    }
                }
            }
        }
    })
}

fn schema_enum_strings(schema: Option<&Value>, keys: &[&str]) -> Vec<String> {
    let Some(props) = schema
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut out = BTreeSet::new();
    for key in keys {
        if let Some(arr) = props
            .get(*key)
            .and_then(|p| p.get("enum"))
            .and_then(Value::as_array)
        {
            for v in arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.insert(v.to_string());
            }
        }
        if let Some(s) = props
            .get(*key)
            .and_then(|p| p.get("default"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.insert(s.to_string());
        }
    }
    out.into_iter().collect()
}

fn collect_models(schema: Option<&Value>, preset: Option<&Value>) -> Vec<String> {
    let mut out: BTreeSet<String> = schema_enum_strings(schema, &["model", "default_model"])
        .into_iter()
        .collect();
    if let Some(m) = preset
        .and_then(|p| p.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.insert(m.to_string());
    }
    out.into_iter().collect()
}

#[derive(Serialize)]
struct RuntimeCatalogItem {
    runtime_id: String,
    plugin_id: String,
    display_name: String,
    description: String,
    provider_family: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime_version: Option<String>,
    contract_version: u32,
    contract_group: &'static str,
    contract_group_title: &'static str,
    default_enabled: bool,
    enabled: bool,
    registered: bool,
    running: bool,
    models: Vec<String>,
    presets: Vec<String>,
    capabilities: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_preset: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    config_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup: Option<PluginSetupReport>,
}

async fn handle_get_runtimes(
    State(state): State<AppState>,
    headers: HeaderMap,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, false, tp, auth) {
        return err_resp(e);
    }
    let synced = sync_runtimes(&state, true).await;
    let coordinator = synced.as_ref().and_then(|v| v.get("coordinator")).cloned();
    let profiles = synced
        .as_ref()
        .and_then(|v| v.get("profiles"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let warnings = synced
        .as_ref()
        .and_then(|v| v.get("warnings"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let mut desc_map: BTreeMap<String, Value> = synced
        .as_ref()
        .and_then(|v| v.get("runtimes"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|d| Some((d.get("runtime_id")?.as_str()?.to_string(), d.clone())))
                .collect()
        })
        .unwrap_or_default();

    // Passive `[setup]` evaluation (zero Store Inbox writes for disabled opt-in runtimes).
    let entries: Vec<_> = state
        .plugin_host
        .setup_entries()
        .into_iter()
        .filter(|(spec, _)| spec.contracts.get(CONTRACT_AGENT_RUNTIME) == Some(&CONTRACT_VERSION))
        .collect();
    let setup_rt = resolve_setup_runtime(&state);
    let host_ref = Arc::clone(&state.plugin_host);
    let evaluated = match blocking(move || {
        let mut out = Vec::with_capacity(entries.len());
        for (spec, enabled) in entries {
            let report = evaluate_plugin_setup(
                &spec,
                enabled,
                setup_rt.secret_store.as_ref(),
                setup_rt.probe.as_ref(),
            );
            let running = host_ref
                .status(&spec.name)
                .is_some_and(|st| st.state == PluginRunState::Running);
            out.push((spec, enabled, running, report));
        }
        Ok(out)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            return err_resp(RelayErr::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                e.1,
            ));
        }
    };

    let mut runtimes = Vec::new();
    for (spec, enabled, running, setup) in evaluated {
        let desc = desc_map.remove(&spec.name);
        let manifest_schema = spec
            .config_schema
            .clone()
            .or_else(|| spec.groups.iter().find_map(|g| g.config_schema.clone()));
        let eff_schema = desc
            .as_ref()
            .and_then(|d| d.get("config_schema").cloned())
            .or(manifest_schema);
        let default_preset = desc.as_ref().and_then(|d| d.get("default_preset").cloned());
        let display_name = desc
            .as_ref()
            .and_then(|d| d.get("display_name").and_then(Value::as_str))
            .or_else(|| {
                eff_schema
                    .as_ref()
                    .and_then(|s| s.get("x-title"))
                    .and_then(Value::as_str)
            })
            .unwrap_or(&spec.name)
            .to_string();
        let description = spec
            .description
            .clone()
            .or_else(|| {
                eff_schema
                    .as_ref()
                    .and_then(|s| s.get("x-description"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            })
            .unwrap_or_default();
        let models = collect_models(eff_schema.as_ref(), default_preset.as_ref());
        let presets = schema_enum_strings(eff_schema.as_ref(), &["preset", "default_preset"]);
        let default_enabled = spec.default_enabled.unwrap_or_else(|| {
            spec.groups.is_empty()
                || spec
                    .groups
                    .iter()
                    .any(|g| g.default_enabled.unwrap_or(true))
        });
        runtimes.push(RuntimeCatalogItem {
            runtime_id: desc
                .as_ref()
                .and_then(|d| d.get("runtime_id").and_then(Value::as_str))
                .unwrap_or(&spec.name)
                .to_string(),
            plugin_id: spec.name,
            display_name,
            description,
            provider_family: desc
                .as_ref()
                .and_then(|d| d.get("provider_family").and_then(Value::as_str))
                .unwrap_or("external")
                .to_string(),
            runtime_version: desc
                .as_ref()
                .and_then(|d| d.get("runtime_version").and_then(Value::as_str))
                .map(ToString::to_string),
            contract_version: CONTRACT_VERSION,
            contract_group: SETTINGS_GROUP_AGENT_RUNTIMES,
            contract_group_title: SETTINGS_GROUP_AGENT_RUNTIMES_TITLE,
            default_enabled,
            enabled,
            registered: desc.is_some(),
            running,
            models,
            presets,
            capabilities: desc
                .as_ref()
                .and_then(|d| d.get("capabilities").cloned())
                .unwrap_or_else(|| json!({})),
            default_preset,
            config_schema: eff_schema,
            setup: Some(setup),
        });
    }
    for (rid, desc) in desc_map {
        let eff_schema = desc.get("config_schema").cloned();
        let default_preset = desc.get("default_preset").cloned();
        let models = collect_models(eff_schema.as_ref(), default_preset.as_ref());
        let presets = schema_enum_strings(eff_schema.as_ref(), &["preset", "default_preset"]);
        runtimes.push(RuntimeCatalogItem {
            runtime_id: rid.clone(),
            plugin_id: rid.clone(),
            display_name: desc
                .get("display_name")
                .and_then(Value::as_str)
                .unwrap_or(&rid)
                .to_string(),
            description: eff_schema
                .as_ref()
                .and_then(|s| s.get("x-description"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            provider_family: desc
                .get("provider_family")
                .and_then(Value::as_str)
                .unwrap_or("external")
                .to_string(),
            runtime_version: desc
                .get("runtime_version")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            contract_version: CONTRACT_VERSION,
            contract_group: SETTINGS_GROUP_AGENT_RUNTIMES,
            contract_group_title: SETTINGS_GROUP_AGENT_RUNTIMES_TITLE,
            default_enabled: false,
            enabled: true,
            registered: true,
            running: true,
            models,
            presets,
            capabilities: desc
                .get("capabilities")
                .cloned()
                .unwrap_or_else(|| json!({})),
            default_preset,
            config_schema: eff_schema,
            setup: None,
        });
    }
    runtimes.sort_by(|a, b| a.runtime_id.cmp(&b.runtime_id));
    ok_json(
        StatusCode::OK,
        json!({
            "ok": true,
            "agents_plugin_running": is_agents_running(&state),
            "contract_group": SETTINGS_GROUP_AGENT_RUNTIMES,
            "contract_group_title": SETTINGS_GROUP_AGENT_RUNTIMES_TITLE,
            "coordinator": coordinator,
            "runtimes": runtimes,
            "profiles": profiles,
            "warnings": warnings,
        }),
    )
}

async fn handle_get_profiles(
    State(state): State<AppState>,
    headers: HeaderMap,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, false, tp, auth) {
        return err_resp(e);
    }
    let synced = sync_runtimes(&state, true).await;
    ok_json(
        StatusCode::OK,
        json!({
            "ok": true,
            "coordinator": synced.as_ref().and_then(|v| v.get("coordinator")).cloned(),
            "profiles": synced.as_ref().and_then(|v| v.get("profiles")).cloned().unwrap_or_else(|| json!([])),
        }),
    )
}

async fn handle_get_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, false, tp, auth) {
        return err_resp(e);
    }
    if !is_agents_running(&state) {
        return ok_json(
            StatusCode::OK,
            json!({ "ok": true, "sessions": [], "pending_interactions": [], "quota_wakes": [] }),
        );
    }
    let raw = match call_agents(&state, METHOD_SESSION_LIST, json!({})).await {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    let status_f = q.get("status").map(|s| s.trim()).filter(|s| !s.is_empty());
    let rt_f = q
        .get("runtime_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let agent_f = q
        .get("agent_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let sessions: Vec<Value> = raw
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| status_f.is_none_or(|f| s.get("status").and_then(Value::as_str) == Some(f)))
        .filter(|s| rt_f.is_none_or(|f| s.get("runtime_id").and_then(Value::as_str) == Some(f)))
        .filter(|s| agent_f.is_none_or(|f| s.get("agent_id").and_then(Value::as_str) == Some(f)))
        .cloned()
        .collect();
    let pending = call_agents(&state, METHOD_INTERACTIONS_LIST, json!({}))
        .await
        .unwrap_or_else(|_| json!([]));
    let wakes = call_agents(
        &state,
        METHOD_QUOTA_WAKES_LIST,
        json!({ "active_only": false }),
    )
    .await
    .unwrap_or_else(|_| json!([]));
    ok_json(
        StatusCode::OK,
        json!({
            "ok": true,
            "sessions": sessions,
            "pending_interactions": pending,
            "quota_wakes": wakes,
        }),
    )
}

async fn handle_post_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
    body: Bytes,
) -> Response {
    if let Err(e) = authorize(&state, &headers, true, tp, auth) {
        return err_resp(e);
    }
    let mut obj: Map<String, Value> = match parse_body(&body) {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    let mode = match obj.remove("mode") {
        None => "open".to_string(),
        Some(Value::String(s)) => s.trim().to_ascii_lowercase(),
        Some(_) => return err_resp(RelayErr::bad("'mode' must be a string (open|resume|fork)")),
    };
    let (method, canonical, code) = match mode.as_str() {
        "open" | "create" => (METHOD_SESSION_CREATE, "open", StatusCode::CREATED),
        "resume" => (METHOD_SESSION_RESUME, "resume", StatusCode::OK),
        "fork" => (METHOD_SESSION_FORK, "fork", StatusCode::CREATED),
        other => {
            return err_resp(RelayErr::bad(format!(
                "unsupported session mode '{other}' (expected 'open', 'resume', or 'fork')"
            )));
        }
    };
    if canonical == "open" {
        let missing_cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty());
        if missing_cwd {
            if let Ok(dir) = std::env::current_dir() {
                obj.insert(
                    "cwd".into(),
                    Value::String(dir.to_string_lossy().into_owned()),
                );
            }
        }
    }
    let _ = sync_runtimes(&state, false).await;
    match call_agents(&state, method, Value::Object(obj)).await {
        Ok(session) => ok_json(
            code,
            json!({ "ok": true, "mode": canonical, "session": session }),
        ),
        Err(e) => err_resp(e),
    }
}

async fn require_session(state: &AppState, id: &str) -> Result<Value, RelayErr> {
    let val = call_agents(state, METHOD_SESSION_GET, json!({ "session_id": id })).await?;
    if val.is_null() {
        Err(RelayErr::not_found(format!("unknown agent_session '{id}'")))
    } else {
        Ok(val)
    }
}

async fn handle_get_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, false, tp, auth) {
        return err_resp(e);
    }
    let session = match require_session(&state, &id).await {
        Ok(s) => s,
        Err(e) => return err_resp(e),
    };
    let file_checkpoints =
        call_agents(&state, METHOD_CHECKPOINTS_LIST, json!({ "session_id": id }))
            .await
            .unwrap_or_else(|_| json!([]));
    let pending = call_agents(
        &state,
        METHOD_INTERACTIONS_LIST,
        json!({ "session_id": id }),
    )
    .await
    .unwrap_or_else(|_| json!([]));
    let wakes = call_agents(
        &state,
        METHOD_QUOTA_WAKES_LIST,
        json!({ "session_id": id, "active_only": false }),
    )
    .await
    .unwrap_or_else(|_| json!([]));
    ok_json(
        StatusCode::OK,
        json!({
            "ok": true,
            "session": session,
            "file_checkpoints": file_checkpoints,
            "pending_interactions": pending,
            "quota_wakes": wakes,
        }),
    )
}

async fn handle_get_tape(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, false, tp, auth) {
        return err_resp(e);
    }
    if let Err(e) = require_session(&state, &id).await {
        return err_resp(e);
    }
    let after_seq = match q
        .get("after_seq")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        None => 0u64,
        Some(raw) => match raw.parse::<u64>() {
            Ok(v) => v,
            Err(_) => return err_resp(RelayErr::bad("invalid 'after_seq' integer")),
        },
    };
    let limit = match q.get("limit").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => 200usize,
        Some(raw) => match raw.parse::<usize>() {
            Ok(v) => v.clamp(1, 1000),
            Err(_) => return err_resp(RelayErr::bad("invalid 'limit' integer")),
        },
    };
    match call_agents(
        &state,
        METHOD_TAPE_READ,
        json!({ "session_id": id, "after_seq": after_seq, "limit": limit }),
    )
    .await
    {
        Ok(events) => {
            let last_seq = events
                .as_array()
                .and_then(|a| a.last())
                .and_then(|e| e.get("seq"))
                .and_then(Value::as_u64)
                .unwrap_or(after_seq);
            ok_json(
                StatusCode::OK,
                json!({ "ok": true, "session_id": id, "events": events, "last_seq": last_seq }),
            )
        }
        Err(e) => err_resp(e),
    }
}

async fn handle_get_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, false, tp, auth) {
        return err_resp(e);
    }
    if let Err(e) = require_session(&state, &id).await {
        return err_resp(e);
    }
    let after_seq = resolve_after_seq(&q, &headers);
    stream_agent_events(&state, Some(id), after_seq).await
}

async fn handle_get_all_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, false, tp, auth) {
        return err_resp(e);
    }
    let sid = q
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let after_seq = resolve_after_seq(&q, &headers);
    Box::pin(stream_agent_events(&state, sid, after_seq)).await
}

/// Resolves the SSE resume watermark as `max(after_seq, Last-Event-ID)` so `EventSource`
/// auto-reconnects (which resend the original `?after_seq=` URL plus `Last-Event-ID`) do not
/// replay from 0 and truncate past the 500-event replay cap.
fn resolve_after_seq(q: &HashMap<String, String>, headers: &HeaderMap) -> u64 {
    let query_seq = q
        .get("after_seq")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let header_seq = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    query_seq.max(header_seq)
}

async fn stream_agent_events(
    state: &AppState,
    session_filter: Option<String>,
    after_seq: u64,
) -> Response {
    let mut live_rx = state.agents.events.subscribe();
    let replay = match session_filter.as_deref() {
        Some(sid) if is_agents_running(state) => call_agents(
            state,
            METHOD_TAPE_READ,
            json!({ "session_id": sid, "after_seq": after_seq, "limit": 500 }),
        )
        .await
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default(),
        _ => Vec::new(),
    };
    let stop = state.stop.clone();
    let (tx, rx) = mpsc::channel::<Result<SseEvent, Infallible>>(SSE_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        let mut watermark = after_seq;
        for env in replay {
            let seq = env.get("seq").and_then(Value::as_u64).unwrap_or(0);
            if seq > watermark {
                watermark = seq;
                if send_sse(&tx, seq, &env).await.is_err() {
                    return;
                }
            }
        }
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = tx.closed() => break,
                msg = live_rx.recv() => match msg {
                    Ok(env) => {
                        let matches = session_filter.as_deref().is_none_or(|sid| {
                            env.get("session_id").and_then(Value::as_str) == Some(sid)
                        });
                        if !matches {
                            continue;
                        }
                        let seq = env.get("seq").and_then(Value::as_u64).unwrap_or(0);
                        if session_filter.is_some() && seq <= watermark {
                            continue;
                        }
                        if session_filter.is_some() {
                            watermark = seq;
                        }
                        if send_sse(&tx, seq, &env).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });
    let sse = Sse::new(ReceiverStream::new(rx)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    no_store(sse.into_response())
}

async fn send_sse(
    tx: &mpsc::Sender<Result<SseEvent, Infallible>>,
    seq: u64,
    env: &Value,
) -> Result<(), ()> {
    let Ok(payload) = serde_json::to_string(env) else {
        return Ok(());
    };
    let mut ev = SseEvent::default().event(NOTIFY_AGENT_EVENT).data(payload);
    if seq > 0 {
        ev = ev.id(seq.to_string());
    }
    tx.send(Ok(ev)).await.map_err(|_| ())
}

async fn handle_get_checkpoints(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, false, tp, auth) {
        return err_resp(e);
    }
    let session = match require_session(&state, &id).await {
        Ok(s) => s,
        Err(e) => return err_resp(e),
    };
    let file_checkpoints =
        match call_agents(&state, METHOD_CHECKPOINTS_LIST, json!({ "session_id": id })).await {
            Ok(v) => v,
            Err(e) => return err_resp(e),
        };
    ok_json(
        StatusCode::OK,
        json!({
            "ok": true,
            "session_id": id,
            "reverted_to_checkpoint": session.get("reverted_to_checkpoint").cloned().unwrap_or(Value::Null),
            "checkpoints": session.get("checkpoints").cloned().unwrap_or_else(|| json!([])),
            "file_checkpoints": file_checkpoints,
        }),
    )
}

async fn handle_post_turn(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
    body: Bytes,
) -> Response {
    if let Err(e) = authorize(&state, &headers, true, tp, auth) {
        return err_resp(e);
    }
    let mut obj: Map<String, Value> = match parse_body(&body) {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    let waited = obj.get("wait").and_then(Value::as_bool).unwrap_or(false);
    obj.insert("session_id".into(), Value::String(id.clone()));
    match call_agents(&state, METHOD_TURN_START, Value::Object(obj)).await {
        Ok(res) => {
            let session = call_agents(&state, METHOD_SESSION_GET, json!({ "session_id": id }))
                .await
                .unwrap_or(Value::Null);
            let wakes = call_agents(
                &state,
                METHOD_QUOTA_WAKES_LIST,
                json!({ "session_id": id, "active_only": true }),
            )
            .await
            .unwrap_or_else(|_| json!([]));
            ok_json(
                if waited {
                    StatusCode::OK
                } else {
                    StatusCode::ACCEPTED
                },
                json!({
                    "ok": true,
                    "session_id": id,
                    "turn_id": res.get("turn_id").cloned().unwrap_or(Value::Null),
                    "outcome": res.get("outcome").cloned().unwrap_or(Value::Null),
                    "session": session,
                    "quota_wakes": wakes,
                }),
            )
        }
        Err(e) => err_resp(e),
    }
}

async fn handle_post_steer(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
    body: Bytes,
) -> Response {
    if let Err(e) = authorize(&state, &headers, true, tp, auth) {
        return err_resp(e);
    }
    let mut obj: Map<String, Value> = match parse_body(&body) {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    let has_tid = obj
        .get("turn_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    if !has_tid {
        let session = match require_session(&state, &id).await {
            Ok(s) => s,
            Err(e) => return err_resp(e),
        };
        let Some(tid) = session
            .get("active_turn_id")
            .and_then(Value::as_str)
            .map(ToString::to_string)
        else {
            return err_resp(RelayErr::new(
                StatusCode::CONFLICT,
                "conflict",
                format!("agent_session '{id}' has no active turn to steer"),
            ));
        };
        obj.insert("turn_id".into(), Value::String(tid));
    }
    let tid = obj.get("turn_id").cloned().unwrap_or(Value::Null);
    obj.insert("session_id".into(), Value::String(id.clone()));
    match call_agents(&state, METHOD_TURN_STEER, Value::Object(obj)).await {
        Ok(_) => ok_json(
            StatusCode::OK,
            json!({ "ok": true, "session_id": id, "turn_id": tid }),
        ),
        Err(e) => err_resp(e),
    }
}

async fn handle_post_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
    body: Bytes,
) -> Response {
    if let Err(e) = authorize(&state, &headers, true, tp, auth) {
        return err_resp(e);
    }
    let mut obj: Map<String, Value> = match parse_body(&body) {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    obj.insert("session_id".into(), Value::String(id));
    match call_agents(&state, METHOD_TURN_CANCEL, Value::Object(obj)).await {
        Ok(session) => ok_json(StatusCode::OK, json!({ "ok": true, "session": session })),
        Err(e) => err_resp(e),
    }
}

async fn handle_post_revert(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
    body: Bytes,
) -> Response {
    if let Err(e) = authorize(&state, &headers, true, tp, auth) {
        return err_resp(e);
    }
    let mut obj: Map<String, Value> = match parse_body(&body) {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    obj.insert("session_id".into(), Value::String(id));
    match call_agents(&state, METHOD_SESSION_REVERT, Value::Object(obj)).await {
        Ok(res) => ok_json(
            StatusCode::OK,
            json!({
                "ok": true,
                "session": res.get("session").cloned().unwrap_or(Value::Null),
                "checkpoint": res.get("checkpoint").cloned().unwrap_or(Value::Null),
                "file_revert": res.get("file_revert").cloned().unwrap_or(Value::Null),
            }),
        ),
        Err(e) => err_resp(e),
    }
}

async fn handle_post_close(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, true, tp, auth) {
        return err_resp(e);
    }
    match call_agents(&state, METHOD_SESSION_CLOSE, json!({ "session_id": id })).await {
        Ok(session) => ok_json(StatusCode::OK, json!({ "ok": true, "session": session })),
        Err(e) => err_resp(e),
    }
}

async fn handle_post_quota_wake_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, true, tp, auth) {
        return err_resp(e);
    }
    match call_agents(
        &state,
        METHOD_QUOTA_WAKE_CANCEL,
        json!({ "session_id": id }),
    )
    .await
    {
        Ok(res) => ok_json(
            StatusCode::OK,
            json!({
                "ok": true,
                "session_id": id,
                "cancelled": res.get("cancelled").and_then(Value::as_u64).unwrap_or(0),
            }),
        ),
        Err(e) => err_resp(e),
    }
}

async fn handle_get_interactions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, false, tp, auth) {
        return err_resp(e);
    }
    if !is_agents_running(&state) {
        return ok_json(StatusCode::OK, json!({ "ok": true, "interactions": [] }));
    }
    let sid = q
        .get("session_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    match call_agents(
        &state,
        METHOD_INTERACTIONS_LIST,
        json!({ "session_id": sid }),
    )
    .await
    {
        Ok(interactions) => ok_json(
            StatusCode::OK,
            json!({ "ok": true, "interactions": interactions }),
        ),
        Err(e) => err_resp(e),
    }
}

async fn handle_post_interaction_reply(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
    body: Bytes,
) -> Response {
    if let Err(e) = authorize(&state, &headers, true, tp, auth) {
        return err_resp(e);
    }
    let raw: Map<String, Value> = match parse_body(&body) {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    let mut decision = match raw.get("decision") {
        Some(Value::Object(inner)) if raw.len() == 1 => inner.clone(),
        Some(_) if raw.len() == 1 => {
            return err_resp(RelayErr::bad("'decision' must be a JSON object"));
        }
        _ => raw,
    };
    match decision.get("interaction_id") {
        None => {
            decision.insert("interaction_id".into(), Value::String(id.clone()));
        }
        Some(Value::String(s)) if s.trim() == id.trim() => {}
        Some(_) => {
            return err_resp(RelayErr::bad(
                "decision.interaction_id does not match URL interaction id",
            ));
        }
    }
    match call_agents(
        &state,
        METHOD_INTERACTION_RESOLVE,
        json!({ "interaction_id": id, "decision": Value::Object(decision) }),
    )
    .await
    {
        Ok(interaction) => ok_json(
            StatusCode::OK,
            json!({ "ok": true, "interaction": interaction }),
        ),
        Err(e) => err_resp(e),
    }
}

async fn handle_get_quota(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    tp: Option<Extension<TrustedProxy>>,
    auth: Option<Extension<AuthContext>>,
) -> Response {
    if let Err(e) = authorize(&state, &headers, false, tp, auth) {
        return err_resp(e);
    }
    let sid = q
        .get("session_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let bk = q
        .get("bucket_key")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    if !is_agents_running(&state) {
        return ok_json(
            StatusCode::OK,
            json!({
                "ok": true,
                "now_ms": epoch_now_ms(),
                "total_events": 0,
                "billed_usd": 0.0,
                "shadow_usd": 0.0,
                "buckets": [],
                "quota_profiles": [],
                "quota_snapshots": [],
                "quota_wakes": [],
                "session_usage": null,
                "auto_resume_policy": null,
            }),
        );
    }
    match call_agents(
        &state,
        METHOD_QUOTA_OVERVIEW,
        json!({ "session_id": sid, "bucket_key": bk }),
    )
    .await
    {
        Ok(mut res) => {
            if let Some(obj) = res.as_object_mut() {
                obj.insert("ok".into(), Value::Bool(true));
            }
            ok_json(StatusCode::OK, res)
        }
        Err(e) => err_resp(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_after_seq_takes_max_of_query_and_last_event_id() {
        let mut q = HashMap::new();
        let mut headers = HeaderMap::new();
        assert_eq!(resolve_after_seq(&q, &headers), 0);

        q.insert("after_seq".into(), "0".into());
        headers.insert("last-event-id", " 612 ".parse().unwrap());
        assert_eq!(resolve_after_seq(&q, &headers), 612);

        q.insert("after_seq".into(), "700".into());
        assert_eq!(resolve_after_seq(&q, &headers), 700);

        headers.insert("last-event-id", "not-a-seq".parse().unwrap());
        assert_eq!(resolve_after_seq(&q, &headers), 700);
    }
}
