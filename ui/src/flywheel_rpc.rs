//! Thin HTTP-to-OOP `PluginHost` relay for Flywheel Human Triage Queue endpoints:
//! - `GET  /api/flywheel/triage?status=<pending|accepted|rejected|deferred|all>&source=<all|id>`
//! - `POST /api/flywheel/triage/{binding_id}`
//!
//! Enforces human-only authorization + device-owner scope + `Store` targeting at the HTTP
//! boundary and delegates all domain logic, CAS state transitions, and dispatch to the
//! out-of-process `impromptu-flywheel` plugin (`flywheel/triage`).

use crate::auth::{is_http_untrusted, resolve_http_caller, AuthContext};
use crate::device_auth::DeviceScope;
use crate::flywheel_index::{current_binding_gen, invalidate_flywheel_store, EncodedPayload};
use crate::multistore::{extract_store_id_param, resolve_target_store, MountedStore};
use crate::plugins::disabled_plugin_names_or_warn;
use crate::server::{blocking, build_json_etag_response, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use impromptu_store::Caller;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const METHOD_FLYWHEEL_TRIAGE: &str = "flywheel/triage";
const FLYWHEEL_TRIAGE_RPC_TIMEOUT: Duration = Duration::from_secs(15);
const TRIAGE_CACHE_FRESH_TTL: Duration = Duration::from_secs(2);
const TRIAGE_CACHE_MAX_STALE: Duration = Duration::from_secs(15);
const MAX_TRIAGE_CACHE_ENTRIES: usize = 64;

type TriageCacheKey = (PathBuf, String, String);

#[derive(Clone)]
struct CachedTriage {
    binding_gen: Option<u64>,
    fetched_at: Instant,
    payload: EncodedPayload,
}

#[derive(Default)]
struct TriageCache {
    entries: HashMap<TriageCacheKey, CachedTriage>,
    refreshing: HashSet<TriageCacheKey>,
    epochs: HashMap<PathBuf, u64>,
}

static TRIAGE_CACHE: OnceLock<Mutex<TriageCache>> = OnceLock::new();

fn lock_triage_cache() -> std::sync::MutexGuard<'static, TriageCache> {
    TRIAGE_CACHE
        .get_or_init(|| Mutex::new(TriageCache::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn invalidate_triage_cache(store_path: &Path) {
    let mut g = lock_triage_cache();
    g.entries.retain(|k, _| k.0 != store_path);
    let ep = g.epochs.entry(store_path.to_path_buf()).or_insert(0);
    *ep = ep.wrapping_add(1);
}

fn encode_triage_payload(val: &Value) -> Result<EncodedPayload, ApiErr> {
    let raw = Bytes::from(
        serde_json::to_vec(val)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    );
    let gzip = crate::asset_pack::gzip_bytes(&raw, flate2::Compression::fast());
    Ok(EncodedPayload { raw, gzip })
}

async fn is_flywheel_disabled(
    store: &impromptu_store::Store,
    cfg_path: Option<&Path>,
) -> Result<bool, ApiErr> {
    let store_b = store.clone();
    let cfg_b = cfg_path.map(Path::to_path_buf);
    blocking(move || Ok(disabled_plugin_names_or_warn(&store_b, cfg_b.as_deref()).contains("flywheel")))
        .await
}

async fn fetch_triage_list_encoded(
    s: &AppState,
    store: &impromptu_store::Store,
    store_path: &Path,
    status_raw: &str,
    source_raw: &str,
) -> Result<EncodedPayload, ApiErr> {
    if is_flywheel_disabled(store, s.cfg.config_path.as_deref()).await? {
        return encode_triage_payload(&json!({
            "status": "pending",
            "source": "all",
            "now_ms": impromptu_store::epoch_now_ms(),
            "counts": { "pending": 0, "accepted": 0, "rejected": 0, "deferred": 0, "all": 0 },
            "executors": [],
            "sources": [],
            "items": [],
        }));
    }
    let rpc_params = json!({
        "action": "list",
        "status_filter": status_raw,
        "source_filter": source_raw,
        "detailed": true,
        "store_path": store_path.to_string_lossy(),
    });
    let val = s
        .plugin_host
        .call_rpc(
            "flywheel",
            METHOD_FLYWHEEL_TRIAGE,
            rpc_params,
            Some(FLYWHEEL_TRIAGE_RPC_TIMEOUT),
        )
        .await
        .map_err(|err| {
            if err.contains("not running") {
                let st = s
                    .plugin_host
                    .status("flywheel")
                    .map(|st| format!("state={:?}, last_error={:?}", st.state, st.last_error))
                    .unwrap_or_else(|| {
                        format!(
                            "statuses={:?}",
                            s.plugin_host.statuses().keys().collect::<Vec<_>>()
                        )
                    });
                map_rpc_err(format!("{err} ({st})"))
            } else {
                map_rpc_err(err)
            }
        })?;
    let payload = val.get("ui_payload").ok_or_else(|| {
        ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            "flywheel/triage RPC omitted ui_payload".into(),
        )
    })?;
    encode_triage_payload(payload)
}

fn store_triage_cache(
    key: TriageCacheKey,
    epoch: u64,
    binding_gen: Option<u64>,
    payload: EncodedPayload,
) {
    let mut g = lock_triage_cache();
    if g.epochs.get(&key.0).copied().unwrap_or(0) != epoch {
        return;
    }
    if g.entries.len() >= MAX_TRIAGE_CACHE_ENTRIES {
        g.entries.clear();
    }
    g.entries.insert(
        key,
        CachedTriage {
            binding_gen,
            fetched_at: Instant::now(),
            payload,
        },
    );
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TriageActionRequest {
    action: String,
    #[serde(default)]
    expected_revision: Option<String>,
    #[serde(default)]
    executor: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    defer_until_ms: Option<i64>,
}

fn require_verified_human_caller(
    headers: &HeaderMap,
    auth_ctx: Option<&AuthContext>,
) -> Result<Caller, ApiErr> {
    if is_http_untrusted(headers) {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted provenance cannot triage flywheel items".into(),
        ));
    }
    if let Some(AuthContext::Device(dev)) = auth_ctx {
        if !dev.has_scope(DeviceScope::Owner)
            || !impromptu_store::is_human_principal(&dev.principal)
        {
            return Err(ApiErr(
                StatusCode::FORBIDDEN,
                format!(
                    "permission denied: principal '{}' lacks owner human scope for flywheel triage",
                    dev.principal
                ),
            ));
        }
    }
    let caller = resolve_http_caller(headers)?;
    if !caller.is_human() {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            format!(
                "permission denied: principal '{}' is not human; only human principals may triage flywheel items",
                caller.principal
            ),
        ));
    }
    Ok(caller)
}

fn map_rpc_err(err: String) -> ApiErr {
    if err.contains("rpc error -32001:") {
        ApiErr(StatusCode::FORBIDDEN, err)
    } else if err.contains("rpc error -32007:") {
        ApiErr(StatusCode::UNAUTHORIZED, err)
    } else if err.contains("rpc error -32002:") {
        ApiErr(StatusCode::NOT_FOUND, err)
    } else if err.contains("rpc error -32006:") {
        ApiErr(StatusCode::CONFLICT, err)
    } else if err.contains("rpc error -32602:") || err.contains("rpc error -32600:") {
        ApiErr::bad(err)
    } else if err.starts_with("plugin '")
        && (err.contains("is not running") || err.contains("not found or disabled"))
    {
        ApiErr(StatusCode::SERVICE_UNAVAILABLE, err)
    } else {
        ApiErr(StatusCode::INTERNAL_SERVER_ERROR, err)
    }
}

fn no_store_json_response(status: StatusCode, payload: Value) -> Response {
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

pub(crate) async fn handle_get_flywheel_triage(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth_ctx: Option<Extension<AuthContext>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let _caller = require_verified_human_caller(&headers, auth_ctx.as_ref().map(|e| &e.0))?;
    let store_id = extract_store_id_param(&params, None)?;
    let MountedStore {
        store, store_path, ..
    } = resolve_target_store(&s, store_id.as_deref())?;
    let status_raw = params.get("status").cloned().unwrap_or_else(|| "pending".to_string());
    let source_raw = params.get("source").cloned().unwrap_or_else(|| "all".to_string());
    let key = (
        store_path.clone(),
        status_raw.trim().to_ascii_lowercase(),
        source_raw.trim().to_ascii_lowercase(),
    );
    let bgen = current_binding_gen(&store_path);
    let (cached, epoch, should_spawn) = {
        let mut g = lock_triage_cache();
        let epoch = g.epochs.get(&store_path).copied().unwrap_or(0);
        match g.entries.get(&key).cloned() {
            Some(hit) if hit.fetched_at.elapsed() < TRIAGE_CACHE_MAX_STALE => {
                let fresh = hit.binding_gen == bgen
                    && hit.fetched_at.elapsed() < TRIAGE_CACHE_FRESH_TTL;
                let spawn = !fresh && g.refreshing.insert(key.clone());
                (Some(hit.payload), epoch, spawn)
            }
            _ => (None, epoch, false),
        }
    };
    if let Some(payload) = cached {
        if should_spawn {
            let s_bg = s.clone();
            let store_bg = store.clone();
            let path_bg = store_path.clone();
            let status_bg = status_raw.clone();
            let source_bg = source_raw.clone();
            tokio::spawn(async move {
                let bg_gen = current_binding_gen(&path_bg);
                if let Ok(fresh) = fetch_triage_list_encoded(
                    &s_bg, &store_bg, &path_bg, &status_bg, &source_bg,
                )
                .await
                {
                    store_triage_cache(key.clone(), epoch, bg_gen, fresh);
                }
                lock_triage_cache().refreshing.remove(&key);
            });
        }
        return Ok(build_json_etag_response(
            &method,
            &headers,
            payload.raw,
            payload.gzip,
        ));
    }

    let payload =
        fetch_triage_list_encoded(&s, &store, &store_path, &status_raw, &source_raw).await?;
    store_triage_cache(key, epoch, bgen, payload.clone());
    Ok(build_json_etag_response(
        &method,
        &headers,
        payload.raw,
        payload.gzip,
    ))
}

pub(crate) async fn handle_post_flywheel_triage(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth_ctx: Option<Extension<AuthContext>>,
    AxumPath(binding_id): AxumPath<String>,
    Query(params): Query<HashMap<String, String>>,
    Json(body): Json<TriageActionRequest>,
) -> Result<Response, ApiErr> {
    let caller = require_verified_human_caller(&headers, auth_ctx.as_ref().map(|e| &e.0))?;
    let binding_id = binding_id.trim().to_string();
    if binding_id.is_empty() {
        return Err(ApiErr::bad("missing binding_id"));
    }
    let action_lc = body.action.trim().to_ascii_lowercase();
    if !matches!(action_lc.as_str(), "accept" | "reject" | "defer") {
        return Err(ApiErr::bad(format!(
            "unsupported triage action '{}': expected accept, reject, or defer",
            body.action
        )));
    }
    let expected_revision = body
        .expected_revision
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            ApiErr::bad(
                "expected_revision is required so stale reviews cannot dispatch modified items",
            )
        })?;

    let store_id = extract_store_id_param(&params, None)?;
    let MountedStore {
        store, store_path, ..
    } = resolve_target_store(&s, store_id.as_deref())?;
    if is_flywheel_disabled(&store, s.cfg.config_path.as_deref()).await? {
        return Err(ApiErr(
            StatusCode::SERVICE_UNAVAILABLE,
            "plugin 'flywheel' is disabled".into(),
        ));
    }
    let reason = body
        .note
        .as_deref()
        .or(body.reason.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let executor = body
        .executor
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);

    let rpc_params = json!({
        "action": action_lc,
        "binding_id": binding_id,
        "expected_revision": expected_revision,
        "executor": executor,
        "reason": reason,
        "until_ms": body.defer_until_ms,
        "caller_principal": caller.principal,
        "detailed": true,
        "store_path": store_path.to_string_lossy(),
    });
    let val = s
        .plugin_host
        .call_rpc(
            "flywheel",
            METHOD_FLYWHEEL_TRIAGE,
            rpc_params,
            Some(FLYWHEEL_TRIAGE_RPC_TIMEOUT),
        )
        .await
        .map_err(|err| {
            if err.contains("not running") {
                let st = s
                    .plugin_host
                    .status("flywheel")
                    .map(|st| format!("state={:?}, last_error={:?}", st.state, st.last_error))
                    .unwrap_or_else(|| format!("statuses={:?}", s.plugin_host.statuses().keys().collect::<Vec<_>>()));
                map_rpc_err(format!("{err} ({st})"))
            } else {
                map_rpc_err(err)
            }
        })?;
    let payload = val.get("ui_payload").cloned().ok_or_else(|| {
        ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            "flywheel/triage RPC omitted ui_payload".into(),
        )
    })?;
    let is_conflict = payload.get("code").and_then(Value::as_str) == Some("revision_conflict");
    let status = if is_conflict {
        StatusCode::CONFLICT
    } else {
        StatusCode::OK
    };
    invalidate_triage_cache(&store_path);
    if !is_conflict {
        invalidate_flywheel_store(&store_path);
    }
    Ok(no_store_json_response(status, payload))
}
