//! Thin HTTP-to-OOP `PluginHost` relay for Flywheel Human Triage & Control endpoints:
//! - `GET  /api/flywheel/triage?status=<pending|accepted|rejected|deferred|all>&source=<all|id>`
//! - `POST /api/flywheel/triage/{binding_id}` (`accept | defer | reject | reopen`)
//! - `POST /api/flywheel/control` (`flywheel/control`)
//! - `POST /api/flywheel/health/findings` (`flywheel/health_findings`)
//!
//! Enforces fail-closed human + `DeviceScope::Owner` + multi-user owner/admin RBAC, `client_op_id`
//! idempotency via `run_reserved_op_sync`, and `Store` targeting at the HTTP boundary while
//! delegating all domain logic, CAS transitions, and `ProofReceipt` generation to `flywheel`.

use crate::api_ops::{
    bounded_op_outcome, extract_client_op_id, run_reserved_op_sync, OpExecOk, ReservedOpCtx,
    ReservedOpResult,
};
use crate::auth::{is_http_untrusted, resolve_http_caller, AuthContext};
use crate::device_auth::DeviceScope;
use crate::flywheel_index::{
    current_binding_gen, invalidate_flywheel_health, invalidate_flywheel_store,
    load_flywheel_routing_strict, ConfiguredExecutor, ConfiguredSource, EncodedPayload,
};
use crate::multistore::{extract_store_id_param, resolve_target_store, MountedStore};
use crate::plugins::disabled_plugin_names_or_warn;
use crate::server::{blocking, build_json_etag_response, parse_req_json, ApiErr, AppState};
use crate::tasks_cache::encode_json_payload;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use impromptu_services::plugin_host::PluginRunState;
use impromptu_store::{sha256_hex_json, Caller, Store};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const METHOD_FLYWHEEL_TRIAGE: &str = "flywheel/triage";
const METHOD_FLYWHEEL_CONTROL: &str = "flywheel/control";
const METHOD_FLYWHEEL_HEALTH_FINDINGS: &str = "flywheel/health_findings";
const FLYWHEEL_TRIAGE_RPC_TIMEOUT: Duration = Duration::from_secs(15);
const FLYWHEEL_CONTROL_RPC_TIMEOUT: Duration = Duration::from_secs(30);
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

/// Strictly loads merged Flywheel executor/source routing for `cfg`, including the distinct user
/// settings overlay when present, failing closed on malformed config or `[[stack]]` errors.
pub(crate) fn load_flywheel_routing_for_server(
    cfg: &crate::ServerConfig,
) -> Result<(Vec<ConfiguredExecutor>, Vec<ConfiguredSource>), String> {
    let cfg_path = cfg.config_path.as_deref();
    let user_overlay = crate::api_settings::resolve_settings_paths(cfg)
        .user_path
        .filter(|up| cfg_path != Some(up.as_path()));
    load_flywheel_routing_strict(cfg_path, user_overlay.as_deref())
}

/// Returns `true` when a Flywheel triage `accept` or `reject` targets an external
/// (`kind = "external"`) executor and therefore requires a `one_way` confirmation gate.
pub(crate) fn triage_action_requires_one_way(
    executors: &[ConfiguredExecutor],
    sources: &[ConfiguredSource],
    action: &str,
    binding_body: Option<&Value>,
    requested_executor: Option<&str>,
) -> bool {
    if !matches!(action, "accept" | "reject") {
        return false;
    }
    let is_external = |id: Option<&str>| {
        id.map(str::trim).filter(|s| !s.is_empty()).is_some_and(|clean| {
            executors
                .iter()
                .find(|e| e.id.eq_ignore_ascii_case(clean))
                .is_some_and(|e| e.kind.eq_ignore_ascii_case("external"))
        })
    };
    let body_str = |k: &str| {
        binding_body
            .and_then(|b| b.get(k))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let bound_exec = body_str("executor_name");
    let has_execution_id = body_str("execution_id").is_some();
    if action == "reject" {
        return has_execution_id && is_external(bound_exec);
    }
    // `triage.rs` keeps an already-dispatched binding's `executor_name` on accept.
    if has_execution_id && is_external(bound_exec) {
        return true;
    }
    let enabled_exec = |id: &str| {
        executors
            .iter()
            .find(|e| e.enabled && e.id.eq_ignore_ascii_case(id))
            .map(|e| e.id.as_str())
    };
    let fallback_exec = || {
        let src_name = body_str("source_name")?;
        let from_src = sources
            .iter()
            .find(|s| s.id.eq_ignore_ascii_case(src_name))
            .and_then(|s| enabled_exec(&s.executor));
        let from_self = || {
            (src_name.starts_with("health:") || src_name.eq_ignore_ascii_case("shift_left"))
                .then(|| {
                    sources
                        .iter()
                        .find(|s| s.enabled && s.kind == "self")
                        .and_then(|s| enabled_exec(&s.executor))
                })
                .flatten()
        };
        let default_exec = || {
            executors
                .iter()
                .find(|e| e.enabled && (e.kind == "impromptu" || e.id == "impromptu"))
                .or_else(|| executors.iter().find(|e| e.enabled))
                .map(|e| e.id.as_str())
        };
        from_src.or_else(from_self).or_else(default_exec)
    };
    let req_exec = requested_executor.map(str::trim).filter(|s| !s.is_empty());
    let eff_exec = req_exec.or(bound_exec).or_else(fallback_exec);
    is_external(eff_exec)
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

fn require_verified_human_caller(
    headers: &HeaderMap,
    auth_ctx: Option<&AuthContext>,
) -> Result<Caller, ApiErr> {
    if is_http_untrusted(headers) {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted provenance cannot access flywheel controls".into(),
        ));
    }
    let header_caller = resolve_http_caller(headers)?;
    if let Some(AuthContext::Device(dev)) = auth_ctx {
        let dev_principal = dev.principal.trim();
        if !dev.has_scope(DeviceScope::Owner)
            || !impromptu_store::is_human_principal(dev_principal)
        {
            return Err(ApiErr(
                StatusCode::FORBIDDEN,
                format!(
                    "permission denied: principal '{}' lacks owner human scope for flywheel controls",
                    dev.principal
                ),
            ));
        }
        if !header_caller.is_human()
            || (header_caller.principal != "human" && header_caller.principal != dev_principal)
        {
            return Err(ApiErr(
                StatusCode::FORBIDDEN,
                format!(
                    "permission denied: header principal '{}' does not match authenticated device principal '{dev_principal}'",
                    header_caller.principal
                ),
            ));
        }
        let dev_caller = if dev_principal == "human" {
            impromptu_store::human_caller()
        } else {
            Caller::from_external(dev_principal).map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?
        };
        return Ok(dev_caller);
    }
    if !header_caller.is_human() {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            format!(
                "permission denied: principal '{}' is not human; only human principals may access flywheel controls",
                header_caller.principal
            ),
        ));
    }
    Ok(header_caller)
}

/// Flywheel read, triage, health, and inline control routes merged into [`crate::api::routes`].
pub(crate) fn flywheel_routes() -> axum::Router<AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/api/flywheel/dashboard", get(crate::api_flywheel_hot::handle_get_flywheel_dashboard))
        .route("/api/flywheel/control", post(handle_post_flywheel_control))
        .route("/api/flywheel/triage", get(handle_get_flywheel_triage))
        .route("/api/flywheel/triage/{binding_id}", post(handle_post_flywheel_triage))
        .route("/api/flywheel/health", get(crate::api_flywheel_health_hot::handle_get_flywheel_health))
        .route("/api/flywheel/health/findings", post(handle_post_flywheel_health_findings))
        .route("/api/flywheel/health/run", post(crate::api_flywheel_health_hot::handle_post_flywheel_health_run))
}

/// Fail-closed authorization gate shared across EVERY `POST /api/flywheel/*` route
/// (`control`, `triage/{binding_id}`, `health/findings`, `health/run` — `specs/flywheel.md` §3.2,
/// §5.1 Edge Case #8, `OD-7`):
/// 1. Rejects untrusted provenance (`is_http_untrusted`) -> `403`.
/// 2. Rejects non-owner `DeviceScope` and header/device principal mismatches -> `403`.
/// 3. Rejects non-human (`agent:*`, `role:*`, `store`, etc.) principals -> `403`.
/// 4. In `multi_user` tenancy, requires an explicit `Owner` or `Admin` role (or active
///    `roster_admin` elevation) -> `403` for `member`, `guest`, unrostered, or anonymous callers.
/// 5. In `single_user` tenancy when `rbac.enabled = true`, requires the configured `Owner` -> `403`.
pub(crate) fn require_flywheel_write_caller(
    cfg: &crate::ServerConfig,
    store: &Store,
    headers: &HeaderMap,
    auth_ctx: Option<&AuthContext>,
) -> Result<Caller, ApiErr> {
    let caller = require_verified_human_caller(headers, auth_ctx)?;
    let rbac = impromptu_services::Rbac::from_config_path(cfg.config_path.as_deref())
        .map_err(|e| ApiErr(StatusCode::FORBIDDEN, format!("permission denied: rbac load: {e}")))?;
    let p = caller.principal.trim();
    match rbac.config.tenancy.clone() {
        Some(tenancy @ impromptu_services::TenancyMode::MultiUser { .. }) => {
            let raw_hdr = headers
                .get("x-impromptu-principal")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .unwrap_or("");
            let unverified_anon = !matches!(auth_ctx, Some(AuthContext::Device(_)))
                && (raw_hdr.is_empty() || raw_hdr.eq_ignore_ascii_case("human"));
            if p == "human" || unverified_anon {
                return Err(ApiErr(
                    StatusCode::FORBIDDEN,
                    "permission denied: multi_user flywheel mutations require an explicit owner or admin human principal"
                        .into(),
                ));
            }
            let role = tenancy.role_for(p);
            if matches!(
                role,
                impromptu_services::PrincipalRole::Owner
                    | impromptu_services::PrincipalRole::Admin
            ) {
                return Ok(caller);
            }
            if rbac.config.enabled {
                let tctx = impromptu_services::TrustedContext::for_turn(
                    p.to_string(),
                    p.to_string(),
                    None,
                    false,
                    tenancy,
                );
                if let Ok(impromptu_services::AccessDecision::Allow { .. }) =
                    impromptu_services::ScopedStoreGuard::new(store).check(
                        &tctx,
                        &impromptu_services::StoreOperation::ManageAgents,
                        store.now_ms(),
                    )
                {
                    return Ok(caller);
                }
            }
            Err(ApiErr(
                StatusCode::FORBIDDEN,
                format!(
                    "permission denied: principal '{p}' (role '{}') requires owner or admin role for flywheel mutations",
                    role.as_str()
                ),
            ))
        }
        Some(tenancy @ impromptu_services::TenancyMode::SingleUser { .. })
            if rbac.config.enabled =>
        {
            let owner = match &tenancy {
                impromptu_services::TenancyMode::SingleUser { owner } => owner.clone(),
                impromptu_services::TenancyMode::MultiUser { .. } => unreachable!(),
            };
            let raw_principal_hdr = headers
                .get("x-impromptu-principal")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let is_unnamed_human_session = !matches!(auth_ctx, Some(AuthContext::Device(_)))
                && (raw_principal_hdr.is_none() || raw_principal_hdr == Some("human"));
            let acting = if p == "human" || is_unnamed_human_session {
                owner
            } else {
                p.to_string()
            };
            let tctx = impromptu_services::TrustedContext::for_turn(
                acting.clone(),
                acting,
                None,
                false,
                tenancy,
            );
            if tctx.effective_role() != impromptu_services::PrincipalRole::Owner {
                return Err(ApiErr(
                    StatusCode::FORBIDDEN,
                    format!(
                        "permission denied: principal '{p}' is not the configured board owner for flywheel mutations"
                    ),
                ));
            }
            Caller::from_external(tctx.acting_principal())
                .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))
        }
        _ => Ok(caller),
    }
}

fn map_rpc_err(err: String) -> ApiErr {
    if err.starts_with("plugin '")
        && (err.contains("is not running") || err.contains("not found or disabled"))
    {
        ApiErr(StatusCode::SERVICE_UNAVAILABLE, err)
    } else if err.contains("rpc error -32001:") {
        ApiErr(StatusCode::FORBIDDEN, err)
    } else if err.contains("rpc error -32007:") {
        ApiErr(StatusCode::UNAUTHORIZED, err)
    } else if err.contains("rpc error -32002:") {
        ApiErr(StatusCode::NOT_FOUND, err)
    } else if err.contains("rpc error -32006:") {
        ApiErr(StatusCode::CONFLICT, err)
    } else if err.contains("rpc error -32602:") || err.contains("rpc error -32600:") {
        ApiErr::bad(err)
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

fn compact_flywheel_op_outcome(payload: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in [
        "ok",
        "action",
        "changed",
        "created",
        "binding_id",
        "snapshot_id",
        "snapshot_version",
        "cancelled_execution_id",
        "receipt",
    ] {
        if let Some(v) = payload.get(key) {
            out.insert(key.to_string(), v.clone());
        }
    }
    Value::Object(out)
}

const GUARDED_TASK_UNPARK_FIELDS: [&str; 5] = [
    "unpark_epoch",
    "unpark_at_ms",
    "unpark_by",
    "last_unpark",
    "circuit_reset_at_ms",
];

/// Rejects caller-supplied operator-only unpark latch fields (`unpark_epoch`, `unpark_at_ms`,
/// `unpark_by`, `last_unpark`, `circuit_reset_at_ms`) on `POST /api/tasks` and
/// `PATCH /api/tasks/{id}`: fails closed with `403` for any caller that does not satisfy
/// [`require_flywheel_write_caller`], and `400` otherwise because those fields are server-managed.
pub(crate) fn enforce_task_unpark_json_guard(
    cfg: &crate::ServerConfig,
    store: &Store,
    headers: &HeaderMap,
    auth_ctx: Option<&AuthContext>,
    body: &Value,
) -> Result<(), ApiErr> {
    let Some(obj) = body.as_object() else {
        return Ok(());
    };
    let Some(field) = GUARDED_TASK_UNPARK_FIELDS
        .iter()
        .copied()
        .find(|f| obj.contains_key(*f))
    else {
        return Ok(());
    };
    require_flywheel_write_caller(cfg, store, headers, auth_ctx)?;
    Err(ApiErr::bad(format!(
        "field '{field}' is server-managed; use POST /api/flywheel/control (unpark_task) or reset_retry"
    )))
}

fn has_task_or_goal_tag(tags: &[String]) -> bool {
    tags.iter()
        .any(|t| t.eq_ignore_ascii_case("task") || t.eq_ignore_ascii_case("goal"))
}

enum UnparkGuardCandidate {
    Put {
        id: Option<String>,
        tagged: bool,
        body: Value,
    },
    Patch {
        id: String,
        tagged: bool,
        patch: Value,
    },
}

/// Rejects direct `/api/commit` mutations (`PutNode` or `PatchNode`) to operator-only task unpark
/// fields (`unpark_epoch`, `unpark_at_ms`, `unpark_by`, `last_unpark`) unless the caller satisfies
/// [`require_flywheel_write_caller`]. Preserving unchanged values across task updates is allowed.
pub(crate) async fn enforce_task_unpark_commit_guard(
    cfg: &crate::ServerConfig,
    store: &Store,
    headers: &HeaderMap,
    auth_ctx: Option<&AuthContext>,
    ops: &[impromptu_store::CommitOp],
) -> Result<(), ApiErr> {
    let mut batch_task_ids = std::collections::HashSet::<&str>::new();
    for op in ops {
        match op {
            impromptu_store::CommitOp::PutNode {
                id: Some(id), tags, ..
            }
            | impromptu_store::CommitOp::AddTags { id, tags, .. }
                if has_task_or_goal_tag(tags) =>
            {
                batch_task_ids.insert(id.as_str());
            }
            _ => {}
        }
    }
    let candidates: Vec<UnparkGuardCandidate> = ops
        .iter()
        .filter_map(|op| match op {
            impromptu_store::CommitOp::PutNode { id, tags, body, .. } => {
                let tagged = has_task_or_goal_tag(tags)
                    || id.as_deref().is_some_and(|i| batch_task_ids.contains(i));
                let has_field = GUARDED_TASK_UNPARK_FIELDS
                    .iter()
                    .any(|f| body.get(*f).is_some_and(|v| !v.is_null()));
                (tagged || has_field).then(|| UnparkGuardCandidate::Put {
                    id: id.clone(),
                    tagged,
                    body: body.clone(),
                })
            }
            impromptu_store::CommitOp::PatchNode { id, patch, .. } => {
                let touches = patch.as_object().is_some_and(|o| {
                    GUARDED_TASK_UNPARK_FIELDS
                        .iter()
                        .any(|f| o.contains_key(*f))
                });
                touches.then(|| UnparkGuardCandidate::Patch {
                    id: id.clone(),
                    tagged: batch_task_ids.contains(id.as_str()),
                    patch: patch.clone(),
                })
            }
            _ => None,
        })
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let st = store.clone();
    let mutated: bool = blocking(move || {
        for cand in &candidates {
            let (id, tagged) = match cand {
                UnparkGuardCandidate::Put { id, tagged, .. } => (id.as_deref(), *tagged),
                UnparkGuardCandidate::Patch { id, tagged, .. } => (Some(id.as_str()), *tagged),
            };
            let prev = match id {
                Some(nid) => st
                    .node_get(nid)
                    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
                    .filter(|n| !n.deleted),
                None => None,
            };
            let is_task = tagged || prev.as_ref().is_some_and(|p| has_task_or_goal_tag(&p.tags));
            if !is_task {
                continue;
            }
            match cand {
                UnparkGuardCandidate::Put { body, .. } => {
                    for field in GUARDED_TASK_UNPARK_FIELDS {
                        let prev_val = prev
                            .as_ref()
                            .and_then(|p| p.body.get(field))
                            .filter(|v| !v.is_null());
                        let next_val = body.get(field).filter(|v| !v.is_null());
                        if prev_val != next_val {
                            return Ok(true);
                        }
                    }
                }
                UnparkGuardCandidate::Patch { patch, .. } => {
                    let Some(obj) = patch.as_object() else {
                        continue;
                    };
                    for field in GUARDED_TASK_UNPARK_FIELDS {
                        let Some(raw_next) = obj.get(field) else {
                            continue;
                        };
                        let prev_val = prev
                            .as_ref()
                            .and_then(|p| p.body.get(field))
                            .filter(|v| !v.is_null());
                        let next_val = (!raw_next.is_null()).then_some(raw_next);
                        if prev_val != next_val {
                            return Ok(true);
                        }
                    }
                }
            }
        }
        Ok(false)
    })
    .await?;
    if mutated {
        require_flywheel_write_caller(cfg, store, headers, auth_ctx)?;
    }
    Ok(())
}

struct ReservedFlywheelRpc {
    mounted: MountedStore,
    caller: Caller,
    client_op_id: Option<String>,
    hash_payload: Value,
    method: &'static str,
    rpc_params: Value,
    timeout: Duration,
    unwrap_ui_payload: bool,
    invalidate_health: bool,
}

async fn execute_reserved_flywheel_rpc(
    s: &AppState,
    call: ReservedFlywheelRpc,
) -> Result<Response, ApiErr> {
    let ReservedFlywheelRpc {
        mounted,
        caller,
        client_op_id,
        hash_payload,
        method,
        rpc_params,
        timeout,
        unwrap_ui_payload,
        invalidate_health,
    } = call;
    if is_flywheel_disabled(&mounted.store, s.cfg.config_path.as_deref()).await? {
        return Err(ApiErr(
            StatusCode::SERVICE_UNAVAILABLE,
            "plugin 'flywheel' is disabled".into(),
        ));
    }
    let store_path = mounted.store_path.clone();
    let plugin_host = Arc::clone(&s.plugin_host);
    let boot_id = s.boot_id.clone();
    let presence = Arc::clone(&s.presence);
    let rt = tokio::runtime::Handle::current();
    let req_hash = client_op_id.as_ref().map(|_| {
        sha256_hex_json(&json!({
            "store_id": mounted.store_id,
            "method": method,
            "req": hash_payload,
        }))
    });

    let outcome = blocking(move || -> Result<Result<ReservedOpResult<()>, (StatusCode, Value)>, ApiErr> {
        let structured_err: RefCell<Option<(StatusCode, Value)>> = RefCell::new(None);
        let ctx = ReservedOpCtx {
            store: &mounted.store,
            store_id: &mounted.store_id,
            caller: &caller,
            boot_id: &boot_id,
            presence: &presence,
            client_op: client_op_id.as_deref().zip(req_hash.as_deref()),
        };
        let res = run_reserved_op_sync(&ctx, || {
            let raw = rt
                .block_on(plugin_host.call_rpc("flywheel", method, rpc_params, Some(timeout)))
                .map_err(|err| {
                    if err.contains("not running") {
                        let st = plugin_host
                            .status("flywheel")
                            .map(|st| format!("state={:?}, last_error={:?}", st.state, st.last_error))
                            .unwrap_or_else(|| {
                                format!(
                                    "statuses={:?}",
                                    plugin_host.statuses().keys().collect::<Vec<_>>()
                                )
                            });
                        map_rpc_err(format!("{err} ({st})"))
                    } else {
                        map_rpc_err(err)
                    }
                })?;
            let mut payload = if unwrap_ui_payload {
                raw.get("ui_payload").cloned().ok_or_else(|| {
                    ApiErr(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("{method} RPC omitted ui_payload"),
                    )
                })?
            } else {
                raw
            };
            if let Some(code_u16) = payload
                .as_object_mut()
                .and_then(|o| o.remove("http_status"))
                .and_then(|v| v.as_u64())
                .and_then(|n| u16::try_from(n).ok())
            {
                let status =
                    StatusCode::from_u16(code_u16).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                if !status.is_success() {
                    let msg = payload
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("flywheel operation rejected")
                        .to_string();
                    *structured_err.borrow_mut() = Some((status, payload));
                    return Err(ApiErr(status, msg));
                }
            }
            if payload.get("code").and_then(Value::as_str) == Some("revision_conflict") {
                let msg = payload
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("revision conflict")
                    .to_string();
                *structured_err.borrow_mut() = Some((StatusCode::CONFLICT, payload));
                return Err(ApiErr(StatusCode::CONFLICT, msg));
            }
            let seq = payload
                .get("receipt")
                .and_then(|r| r.get("store_seq"))
                .and_then(Value::as_u64);
            let stored_outcome =
                bounded_op_outcome(&payload, || compact_flywheel_op_outcome(&payload));
            Ok(OpExecOk {
                status: StatusCode::OK,
                body: payload,
                stored_outcome,
                seq,
                extra: (),
            })
        });
        match res {
            Ok(ok) => Ok(Ok(ok)),
            Err(err) => {
                if let Some(rich) = structured_err.into_inner() {
                    Ok(Err(rich))
                } else {
                    Err(err)
                }
            }
        }
    })
    .await?;

    match outcome {
        Ok(res) => {
            let executed = matches!(res, ReservedOpResult::Executed { .. });
            let (status, payload) = res.into_pair();
            let is_read_only = payload
                .get("receipt")
                .and_then(|r| r.get("door"))
                .and_then(Value::as_str)
                == Some("read");
            if executed && !is_read_only {
                invalidate_triage_cache(&store_path);
                s.read_cache.tasks.invalidate_store(&store_path);
                invalidate_flywheel_store(&store_path);
                crate::api_flywheel_health_hot::invalidate_enriched_health_cache(&store_path);
                if invalidate_health {
                    invalidate_flywheel_health(&store_path);
                }
            }
            Ok(no_store_json_response(status, payload))
        }
        Err((status, payload)) => {
            if status == StatusCode::CONFLICT {
                invalidate_triage_cache(&store_path);
                s.read_cache.tasks.invalidate_store(&store_path);
                crate::api_flywheel_health_hot::invalidate_enriched_health_cache(&store_path);
                if invalidate_health {
                    invalidate_flywheel_health(&store_path);
                }
            }
            Ok(no_store_json_response(status, payload))
        }
    }
}

pub(crate) async fn handle_post_flywheel_triage(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth_ctx: Option<Extension<AuthContext>>,
    AxumPath(binding_id): AxumPath<String>,
    Query(params): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let parsed = parse_req_json(&raw_body, "flywheel request");
    let store_id = extract_store_id_param(&params, parsed.as_ref().ok())?;
    let mounted = resolve_target_store(&s, store_id.as_deref())?;
    let caller = require_flywheel_write_caller(
        &s.cfg,
        &mounted.store,
        &headers,
        auth_ctx.as_ref().map(|e| &e.0),
    )?;
    let mut val = parsed?;
    let client_op_id = extract_client_op_id(&headers, &mut val, &[])?;
    let obj = val
        .as_object()
        .ok_or_else(|| ApiErr::bad("request body must be a JSON object"))?;

    let binding_id = binding_id.trim().to_string();
    if binding_id.is_empty() {
        return Err(ApiErr::bad("missing binding_id"));
    }
    let action_raw = obj
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiErr::bad("missing required string field 'action'"))?;
    let action_lc = action_raw.trim().to_ascii_lowercase();
    if !matches!(action_lc.as_str(), "accept" | "reject" | "defer" | "reopen") {
        return Err(ApiErr::bad(format!(
            "unsupported triage action '{action_raw}': expected accept, reject, defer, or reopen"
        )));
    }
    let expected_revision = obj
        .get("expected_revision")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let expected_version = match obj.get("expected_version") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| ApiErr::bad("expected_version must be a non-negative integer"))?,
        ),
    };
    if expected_revision.is_none()
        && (matches!(action_lc.as_str(), "accept" | "reopen") || expected_version.is_none())
    {
        return Err(ApiErr::bad(
            "expected_revision is required so stale reviews cannot dispatch modified items",
        ));
    }
    let priority = match obj.get("priority") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .ok_or_else(|| ApiErr::bad("priority must be an integer in 0..=4"))?,
        ),
    };
    let until_ms = match obj.get("until_ms").or_else(|| obj.get("defer_until_ms")) {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .ok_or_else(|| ApiErr::bad("until_ms must be an integer epoch timestamp (ms)"))?,
        ),
    };
    let note = obj
        .get("note")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let reason = obj
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .or_else(|| note.clone());
    let executor = obj
        .get("executor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);

    let hash_payload = json!({
        "binding_id": binding_id,
        "action": action_lc,
        "expected_revision": expected_revision,
        "expected_version": expected_version,
        "executor": executor,
        "priority": priority,
        "reason": reason,
        "note": note,
        "until_ms": until_ms,
    });
    let rpc_params = json!({
        "action": action_lc,
        "binding_id": binding_id,
        "expected_revision": expected_revision,
        "expected_version": expected_version,
        "executor": executor,
        "priority": priority,
        "reason": reason,
        "note": note,
        "until_ms": until_ms,
        "client_op_id": client_op_id,
        "caller_principal": caller.principal,
        "detailed": true,
        "store_path": mounted.store_path.to_string_lossy(),
    });
    execute_reserved_flywheel_rpc(
        &s,
        ReservedFlywheelRpc {
            mounted,
            caller,
            client_op_id,
            hash_payload,
            method: METHOD_FLYWHEEL_TRIAGE,
            rpc_params,
            timeout: FLYWHEEL_TRIAGE_RPC_TIMEOUT,
            unwrap_ui_payload: true,
            invalidate_health: true,
        },
    )
    .await
}

async fn relay_flywheel_json_post(
    s: &AppState,
    headers: HeaderMap,
    auth_ctx: Option<Extension<AuthContext>>,
    params: HashMap<String, String>,
    raw_body: Bytes,
    method: &'static str,
    timeout: Duration,
) -> Result<Response, ApiErr> {
    let parsed = parse_req_json(&raw_body, "flywheel request");
    let store_id = extract_store_id_param(&params, parsed.as_ref().ok())?;
    let mounted = resolve_target_store(s, store_id.as_deref())?;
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
    // Strip routing and caller-supplied privileged transport fields before hashing or forwarding.
    obj.remove("store_id");
    obj.remove("store");
    obj.remove("caller_principal");
    obj.remove("store_path");
    obj.remove("http_envelope");
    let hash_payload = Value::Object(obj.clone());
    if let Some(ref op_id) = client_op_id {
        obj.insert("client_op_id".into(), Value::String(op_id.clone()));
    }
    obj.insert(
        "caller_principal".into(),
        Value::String(caller.principal.clone()),
    );
    obj.insert(
        "store_path".into(),
        Value::String(mounted.store_path.to_string_lossy().into_owned()),
    );
    obj.insert("http_envelope".into(), Value::Bool(true));

    execute_reserved_flywheel_rpc(
        s,
        ReservedFlywheelRpc {
            mounted,
            caller,
            client_op_id,
            hash_payload,
            method,
            rpc_params: val,
            timeout,
            unwrap_ui_payload: false,
            invalidate_health: true,
        },
    )
    .await
}

pub(crate) async fn execute_verified_flywheel_control(
    s: &AppState,
    mounted: MountedStore,
    caller: Caller,
    client_op_id: Option<String>,
    mut obj: serde_json::Map<String, Value>,
) -> Result<Response, ApiErr> {
    obj.remove("store_id");
    obj.remove("store");
    obj.remove("caller_principal");
    obj.remove("store_path");
    obj.remove("http_envelope");
    let hash_payload = Value::Object(obj.clone());
    if let Some(ref op_id) = client_op_id {
        obj.insert("client_op_id".into(), Value::String(op_id.clone()));
    }
    obj.insert("caller_principal".into(), Value::String(caller.principal.clone()));
    obj.insert(
        "store_path".into(),
        Value::String(mounted.store_path.to_string_lossy().into_owned()),
    );
    obj.insert("http_envelope".into(), Value::Bool(true));
    execute_reserved_flywheel_rpc(
        s,
        ReservedFlywheelRpc {
            mounted,
            caller,
            client_op_id,
            hash_payload,
            method: METHOD_FLYWHEEL_CONTROL,
            rpc_params: Value::Object(obj),
            timeout: FLYWHEEL_CONTROL_RPC_TIMEOUT,
            unwrap_ui_payload: false,
            invalidate_health: true,
        },
    )
    .await
}

pub(crate) async fn handle_post_flywheel_control(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth_ctx: Option<Extension<AuthContext>>,
    Query(params): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    relay_flywheel_json_post(
        &s,
        headers,
        auth_ctx,
        params,
        raw_body,
        METHOD_FLYWHEEL_CONTROL,
        FLYWHEEL_CONTROL_RPC_TIMEOUT,
    )
    .await
}

pub(crate) async fn handle_post_flywheel_health_findings(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth_ctx: Option<Extension<AuthContext>>,
    Query(params): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    relay_flywheel_json_post(
        &s,
        headers,
        auth_ctx,
        params,
        raw_body,
        METHOD_FLYWHEEL_HEALTH_FINDINGS,
        FLYWHEEL_TRIAGE_RPC_TIMEOUT,
    )
    .await
}
