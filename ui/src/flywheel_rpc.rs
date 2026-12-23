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
use crate::tasks_cache::encode_json_payload;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use impromptu_services::plugin_host::PluginRunState;
use impromptu_store::Caller;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const METHOD_FLYWHEEL_TRIAGE: &str = "flywheel/triage";
const FLYWHEEL_TRIAGE_RPC_TIMEOUT: Duration = Duration::from_secs(15);
const FLYWHEEL_TRIAGE_ENRICH_TIMEOUT: Duration = Duration::from_millis(1500);
const TRIAGE_CACHE_FRESH_TTL: Duration = Duration::from_secs(2);
const TRIAGE_CACHE_MAX_STALE: Duration = Duration::from_secs(15);
const MAX_TRIAGE_CACHE_ENTRIES: usize = 64;

pub(crate) type TriageCacheKey = (PathBuf, String, String);

#[derive(Clone)]
struct CachedTriage {
    binding_gen: Option<u64>,
    fetched_at: Instant,
    next_defer_expiry_ms: Option<i64>,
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

pub(crate) fn is_flywheel_running(s: &AppState) -> bool {
    s.plugin_host
        .status("flywheel")
        .is_some_and(|st| st.state == PluginRunState::Running)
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
    check_disabled: bool,
) -> Result<(EncodedPayload, Option<i64>), ApiErr> {
    if check_disabled && is_flywheel_disabled(store, s.cfg.config_path.as_deref()).await? {
        let status = match status_raw.trim().to_ascii_lowercase().as_str() {
            s @ ("pending" | "fixing" | "accepted" | "snoozed" | "deferred" | "dismissed"
            | "rejected" | "all") => s.to_string(),
            _ => "pending".to_string(),
        };
        let encoded = encode_json_payload(&json!({
            "status": status,
            "source": "all",
            "now_ms": impromptu_store::epoch_now_ms(),
            "triage_counts": {
                "pending": 0,
                "fixing": 0,
                "snoozed": 0,
                "dismissed": 0,
            },
            "counts": {
                "pending": 0,
                "fixing": 0,
                "snoozed": 0,
                "dismissed": 0,
                "accepted": 0,
                "rejected": 0,
                "deferred": 0,
                "all": 0,
            },
            "executors": [],
            "sources": [],
            "items": [],
        }))?;
        return Ok((encoded, None));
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
    let next_defer_expiry_ms = payload.get("next_defer_expiry_ms").and_then(Value::as_i64);
    Ok((encode_json_payload(payload)?, next_defer_expiry_ms))
}

fn store_triage_cache(
    key: TriageCacheKey,
    epoch: u64,
    binding_gen: Option<u64>,
    next_defer_expiry_ms: Option<i64>,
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
            next_defer_expiry_ms,
            payload,
        },
    );
}

fn extract_triage_contexts_and_expiry(
    raw: &[u8],
) -> (HashMap<String, (String, Value)>, Option<i64>) {
    let mut out = HashMap::new();
    let Ok(val) = serde_json::from_slice::<Value>(raw) else {
        return (out, None);
    };
    let expiry = val.get("next_defer_expiry_ms").and_then(Value::as_i64);
    let Some(items) = val.get("items").and_then(Value::as_array) else {
        return (out, expiry);
    };
    for it in items {
        let Some(id) = it.get("binding_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(rev) = it.get("revision_fingerprint").and_then(Value::as_str) else {
            continue;
        };
        if let Some(ctx) = it.get("context").filter(|v| v.is_object()) {
            out.insert(id.to_string(), (rev.to_string(), ctx.clone()));
        }
    }
    (out, expiry)
}

fn extract_triage_contexts(raw: &[u8]) -> HashMap<String, (String, Value)> {
    extract_triage_contexts_and_expiry(raw).0
}

/// Rejects any non-`https://` URL, credentialed authority, whitespace, or control chars.
pub(crate) fn sanitize_triage_https_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let rest = trimmed.strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    (!host.is_empty() && !host.contains('@')).then(|| trimmed.to_string())
}

fn spawn_triage_cache_refresh(
    s: &AppState,
    store: &impromptu_store::Store,
    key: TriageCacheKey,
    epoch: u64,
    status_raw: String,
    source_raw: String,
    prev_contexts: Option<HashMap<String, (String, Value)>>,
) {
    let s_bg = s.clone();
    let store_bg = store.clone();
    let path_bg = key.0.clone();
    tokio::spawn(async move {
        let bg_gen = current_binding_gen(&path_bg);
        if let Ok((fresh, next_exp)) = fetch_triage_list_encoded(
            &s_bg,
            &store_bg,
            &path_bg,
            &status_raw,
            &source_raw,
            true,
        )
        .await
        {
            let ctx_changed = prev_contexts
                .as_ref()
                .is_some_and(|prev| extract_triage_contexts(&fresh.raw) != *prev);
            store_triage_cache(key.clone(), epoch, bg_gen, next_exp, fresh);
            if ctx_changed {
                s_bg.read_cache.tasks.invalidate_store(&path_bg);
            }
        }
        lock_triage_cache().refreshing.remove(&key);
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TriageContextLookup {
    pub(crate) contexts: HashMap<String, (String, Value)>,
    /// `false` on transient RPC failure/timeout so callers never pin unenriched responses.
    pub(crate) cacheable: bool,
    /// `true` when uncovered revisions skipped RPC because `flywheel` was not running.
    pub(crate) invalidate_when_flywheel_running: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TriageEnrichPlan {
    ReturnCached { spawn_refresh: bool },
    SkipNotRunning,
    FetchSync,
}

pub(crate) fn plan_triage_enrichment(
    fresh: bool,
    covers_all: bool,
    flywheel_running: bool,
) -> TriageEnrichPlan {
    if covers_all {
        TriageEnrichPlan::ReturnCached {
            spawn_refresh: !fresh && flywheel_running,
        }
    } else if !flywheel_running {
        TriageEnrichPlan::SkipNotRunning
    } else {
        TriageEnrichPlan::FetchSync
    }
}

pub(crate) async fn resolve_pending_triage_contexts<F, Fut, R>(
    store_path: &Path,
    wanted: &[(String, String)],
    running: bool,
    timeout: Duration,
    fetch: F,
    spawn_bg: R,
) -> TriageContextLookup
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<EncodedPayload, ApiErr>>,
    R: FnOnce(TriageCacheKey, u64, HashMap<String, (String, Value)>),
{
    if wanted.is_empty() {
        return TriageContextLookup {
            contexts: HashMap::new(),
            cacheable: true,
            invalidate_when_flywheel_running: false,
        };
    }
    let key = (
        store_path.to_path_buf(),
        "pending".to_string(),
        "all".to_string(),
    );
    let bgen = current_binding_gen(store_path);
    let (cached, epoch) = {
        let g = lock_triage_cache();
        let epoch = g.epochs.get(store_path).copied().unwrap_or(0);
        let hit = g
            .entries
            .get(&key)
            .filter(|h| h.fetched_at.elapsed() < TRIAGE_CACHE_MAX_STALE)
            .cloned();
        (hit, epoch)
    };
    let cached_map = cached.as_ref().map(|h| extract_triage_contexts(&h.payload.raw));
    let (fresh, covers_all) = match (&cached, &cached_map) {
        (Some(hit), Some(map)) => (
            hit.binding_gen == bgen && hit.fetched_at.elapsed() < TRIAGE_CACHE_FRESH_TTL,
            wanted
                .iter()
                .all(|(id, rev)| map.get(id).is_some_and(|(r, _)| r == rev)),
        ),
        _ => (false, false),
    };
    match plan_triage_enrichment(fresh, covers_all, running) {
        TriageEnrichPlan::ReturnCached { spawn_refresh } => {
            let map = cached_map.unwrap_or_default();
            if spawn_refresh && lock_triage_cache().refreshing.insert(key.clone()) {
                spawn_bg(key, epoch, map.clone());
            }
            TriageContextLookup {
                contexts: map,
                cacheable: true,
                invalidate_when_flywheel_running: false,
            }
        }
        TriageEnrichPlan::SkipNotRunning => TriageContextLookup {
            contexts: cached_map.unwrap_or_default(),
            cacheable: true,
            invalidate_when_flywheel_running: true,
        },
        TriageEnrichPlan::FetchSync => match tokio::time::timeout(timeout, fetch()).await {
            Ok(Ok(payload)) => {
                let (map, next_exp) = extract_triage_contexts_and_expiry(&payload.raw);
                store_triage_cache(key, epoch, bgen, next_exp, payload);
                TriageContextLookup {
                    contexts: map,
                    cacheable: true,
                    invalidate_when_flywheel_running: false,
                }
            }
            _ => TriageContextLookup {
                contexts: cached_map.unwrap_or_default(),
                cacheable: false,
                invalidate_when_flywheel_running: false,
            },
        },
    }
}

/// Best-effort, bounded lookup of `plugins/flywheel`-owned `context` objects for pending triage
/// items shown on `GET /api/tasks` (caller has already verified `flywheel` is enabled). Reuses
/// `TRIAGE_CACHE` with SWR background refresh for revision-covered stale hits, fetches
/// synchronously for cold/uncovered revisions, and performs zero RPCs when `wanted` is empty or
/// `flywheel` is not running.
pub(crate) async fn get_cached_pending_triage_contexts(
    s: &AppState,
    store: &impromptu_store::Store,
    store_path: &Path,
    wanted: &[(String, String)],
) -> TriageContextLookup {
    resolve_pending_triage_contexts(
        store_path,
        wanted,
        is_flywheel_running(s),
        FLYWHEEL_TRIAGE_ENRICH_TIMEOUT,
        || async {
            fetch_triage_list_encoded(s, store, store_path, "pending", "all", false)
                .await
                .map(|(payload, _)| payload)
        },
        |key, epoch, prev| {
            spawn_triage_cache_refresh(
                s,
                store,
                key,
                epoch,
                "pending".to_string(),
                "all".to_string(),
                Some(prev),
            );
        },
    )
    .await
}

#[cfg(test)]
pub(crate) fn seed_triage_cache_for_test(store_path: &Path, payload: &Value, age: Duration) {
    let key = (
        store_path.to_path_buf(),
        "pending".to_string(),
        "all".to_string(),
    );
    let next_defer_expiry_ms = payload.get("next_defer_expiry_ms").and_then(Value::as_i64);
    let encoded = encode_json_payload(payload)
        .unwrap_or_else(|ApiErr(code, msg)| panic!("encode triage payload failed ({code}): {msg}"));
    let bgen = current_binding_gen(store_path);
    let mut g = lock_triage_cache();
    g.entries.insert(
        key,
        CachedTriage {
            binding_gen: bgen,
            fetched_at: Instant::now().checked_sub(age).unwrap_or_else(Instant::now),
            next_defer_expiry_ms,
            payload: encoded,
        },
    );
}

#[cfg(test)]
pub(crate) fn clear_triage_refreshing_for_test(key: &TriageCacheKey) {
    lock_triage_cache().refreshing.remove(key);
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
        let now_ms = impromptu_store::epoch_now_ms();
        match g.entries.get(&key).cloned() {
            Some(hit)
                if hit.fetched_at.elapsed() < TRIAGE_CACHE_MAX_STALE
                    && hit.next_defer_expiry_ms.is_none_or(|exp| now_ms < exp) =>
            {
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
            spawn_triage_cache_refresh(
                &s,
                &store,
                key,
                epoch,
                status_raw.clone(),
                source_raw.clone(),
                None,
            );
        }
        return Ok(build_json_etag_response(
            &method,
            &headers,
            payload.raw,
            payload.gzip,
        ));
    }

    let (payload, next_exp) =
        fetch_triage_list_encoded(&s, &store, &store_path, &status_raw, &source_raw, true).await?;
    store_triage_cache(key, epoch, bgen, next_exp, payload.clone());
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
    s.read_cache.tasks.invalidate_store(&store_path);
    if !is_conflict {
        invalidate_flywheel_store(&store_path);
    }
    Ok(no_store_json_response(status, payload))
}
