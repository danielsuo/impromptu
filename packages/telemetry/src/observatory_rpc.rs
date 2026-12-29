//! Observatory query, quota-profile burn hydration, snapshot downsampling, rollup, and
//! incremental backfill `telemetry.*` RPC handlers backed by a bounded per-instance store cache.

use crate::contract::{
    EnsureTablesParams, EnsureTablesResult, HydrateProfilesParams, HydrateProfilesResult,
    RollupBackfillAction, RollupBackfillParams, RollupBackfillResult, RollupsParams, RollupsResult,
    UsageEventsParams, UsageEventsResult, UsageQueryParams, UsageQueryResult,
    METHOD_TELEMETRY_ENSURE_TABLES, METHOD_TELEMETRY_HYDRATE_PROFILES, METHOD_TELEMETRY_ROLLUPS,
    METHOD_TELEMETRY_ROLLUP_BACKFILL, METHOD_TELEMETRY_USAGE_EVENTS, METHOD_TELEMETRY_USAGE_QUERY,
    PLUGIN_NAME,
};
use crate::events::{QuotaConstraint, QuotaProfile, QuotaSnapshot};
use crate::observatory_visibility::ObservatoryVisibility;
use crate::query::ModelMetaLookup;
use crate::quota_burn::{
    apply_reset_epoch_burn, compute_eta_to_exhaust_ms,
    overlay_local_mine_from_rollups_with_visibility, MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT,
    QUOTA_BURN_WINDOW_MS,
};
use crate::rollups::build_slot_and_endpoint_rollups_with_profiles;
use crate::rollups_store::{
    rollup_backfill_pending_frontier, rollup_backfill_step_paced, RollupBackfillStep,
};
use crate::usage_events_store::{
    ensure_usage_events_tables, telemetry_store, QuotaSnapshotRecord,
};
use crate::views::{
    query_usage_events_by_filter, query_usage_series, query_usage_summary, round4, UsageQuery,
};
use crate::TELEMETRY_DB_FILENAME;
use impromptu_core::plugin::{PluginBuilder, PluginPeerSlot};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    human_caller, is_memory_target, is_noop_target, is_remote_store_target, is_store_principal,
    parse_store_uri_scheme, redact_uri_passwords_in_text, socket_backend_matches,
    store_targets_match_with, BridgeOpenSiblingResult, BridgeStoreBackend, Caller, Filter, OrderBy,
    PluginStoreHost, StoreBackend, StoreBackendExt, StoreBackendKind, StoreTarget, TableQuery,
    BRIDGE_METHOD_STORE_OPEN_SIBLING,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const MAX_CACHED_STORES: usize = 16;
const MAX_BACKFILL_CHUNK_PAUSE_MS: u64 = 1_000;
pub(crate) const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(15);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn is_memory_like(raw: &str) -> bool {
    is_memory_target(raw) || (raw.starts_with("file:") && raw.contains("mode=memory"))
}

fn remote_socket_matches_target(raw_target: &str, raw_backend: Option<&str>) -> bool {
    let Some((scheme, _)) = parse_store_uri_scheme(raw_target) else {
        return false;
    };
    let s = scheme.to_ascii_lowercase();
    if s == "noop" {
        return false;
    }
    let kind = match StoreBackendKind::parse(&s) {
        Ok(StoreBackendKind::Memory) => return false,
        Ok(k) => k,
        Err(_) => StoreBackendKind::Plugin(s),
    };
    socket_backend_matches(&kind, raw_backend)
}

fn resolve_local_caller(
    ctx_principal: Option<&str>,
    actor_override: Option<&str>,
) -> Result<Caller, RpcError> {
    let parse_candidate = |raw: &str| -> Option<Caller> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || is_store_principal(trimmed) {
            return None;
        }
        Caller::from_external(trimmed).ok()
    };
    if let Some(caller) = ctx_principal.and_then(parse_candidate) {
        return Ok(caller);
    }
    if let Some(caller) = actor_override.and_then(parse_candidate) {
        return Ok(caller);
    }
    Caller::agent(PLUGIN_NAME).map_err(internal_err)
}

fn internal_err(msg: impl Into<String>) -> RpcError {
    RpcError::new(RpcErrorCode::InternalError, redact_uri_passwords_in_text(&msg.into()))
}

std::thread_local! {
    static LAST_BRIDGE_RPC_ERR: std::cell::RefCell<Option<(RpcErrorCode, String)>> =
        const { std::cell::RefCell::new(None) };
}

/// Constructs a host reverse-RPC [`BridgeStoreBackend`] with thread-local `RpcErrorCode` capture so
/// capability denials (`Forbidden`) and unconfigured-bridge errors (`MethodNotFound`) retain their
/// typed RPC error codes after passing through synchronous `StoreBackend` calls without cross-task
/// races. Must only be called inside `tokio::task::spawn_blocking`.
pub(crate) fn build_bridge_store_backend(
    slot: PluginPeerSlot,
    handle: tokio::runtime::Handle,
) -> Arc<dyn StoreBackend> {
    Arc::new(BridgeStoreBackend::new(Arc::new(
        move |method: &str, params: Value| {
            let slot = slot.clone();
            let method_owned = method.to_string();
            let is_telemetry_sibling_open = method == BRIDGE_METHOD_STORE_OPEN_SIBLING
                && params.get("filename").and_then(Value::as_str) == Some(TELEMETRY_DB_FILENAME);
            let cancel = slot.stop.clone();
            let res = handle.block_on(async move {
                let peer = tokio::time::timeout(STORE_BRIDGE_TIMEOUT, slot.wait())
                    .await
                    .map_err(|_| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "timed out waiting for Store bridge peer",
                        )
                    })?
                    .ok_or_else(|| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "Store bridge peer unavailable",
                        )
                    })?
                    .clone();
                peer.call(&method_owned, params, Some(STORE_BRIDGE_TIMEOUT), Some(cancel)).await
            });
            match res {
                Ok(val) => {
                    // All telemetry tables declare `file = "telemetry.db"` in `plugin.toml`, and
                    // `core::plugin::supervisor` strictly enforces `req_file == declared_file`. On
                    // distributed single-namespace hosts (e.g. Postgres) where
                    // `store/open_sibling` passes capability checks and returns `{ opened: false }`,
                    // promote to `{ opened: true }` so the child `BridgeStoreBackend` still stamps
                    // `file: Some("telemetry.db")` and the host bridge routes back to the primary
                    // backend. Any host error (`Forbidden`, `InvalidParams`, `MethodNotFound`)
                    // propagates fail-closed.
                    if is_telemetry_sibling_open
                        && val.get("opened").and_then(Value::as_bool) == Some(false)
                    {
                        return Ok(serde_json::to_value(BridgeOpenSiblingResult { opened: true })
                            .unwrap_or(val));
                    }
                    Ok(val)
                }
                Err(err) => {
                    if let Some(code) = err.error_code() {
                        LAST_BRIDGE_RPC_ERR.with(|cell| {
                            *cell.borrow_mut() = Some((code, err.message.clone()));
                        });
                    }
                    Err(err)
                }
            }
        },
    )))
}

pub(crate) fn clear_last_bridge_err() {
    LAST_BRIDGE_RPC_ERR.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

pub(crate) fn map_bridge_err(err: String) -> RpcError {
    let scrubbed = redact_uri_passwords_in_text(&err);
    let captured = LAST_BRIDGE_RPC_ERR.with(|cell| cell.borrow_mut().take());
    if let Some((code, msg)) = captured {
        let scrubbed_msg = redact_uri_passwords_in_text(&msg);
        if !scrubbed_msg.is_empty() && scrubbed.contains(&scrubbed_msg) {
            return RpcError::new(code, scrubbed);
        }
    }
    RpcError::new(RpcErrorCode::InternalError, scrubbed)
}

pub(crate) fn is_bridge_unavailable(err: &RpcError) -> bool {
    matches!(err.error_code(), Some(RpcErrorCode::MethodNotFound))
        || err.message.contains("Store is not configured")
        || err.message.contains("Store bridge unavailable")
}

pub(crate) fn is_store_unattached_or_denied(err: &RpcError) -> bool {
    matches!(
        err.error_code(),
        Some(RpcErrorCode::Forbidden | RpcErrorCode::NotFound | RpcErrorCode::MethodNotFound)
    ) || err.message.contains("Store is not configured")
        || err.message.contains("Store bridge unavailable")
        || err.message.contains("Store bridge peer unavailable")
        || err.message.contains("telemetry store unavailable")
}

fn targets_match(primary_raw: &str, candidate: &str, candidate_remote: bool) -> bool {
    if candidate_remote {
        let (Ok(a), Ok(b)) = (StoreTarget::parse(primary_raw), StoreTarget::parse(candidate))
        else {
            return false;
        };
        store_targets_match_with(&a, &b, |_| None)
    } else {
        if is_remote_store_target(primary_raw)
            || is_memory_like(primary_raw)
            || is_noop_target(primary_raw)
        {
            return false;
        }
        let a = StoreTarget::Sqlite(PathBuf::from(primary_raw));
        let b = StoreTarget::Sqlite(PathBuf::from(candidate));
        store_targets_match_with(&a, &b, |p| std::fs::canonicalize(p).ok())
    }
}

/// Host metadata captured during `plugin/hello` for resolving telemetry store targets.
#[derive(Clone, Default)]
pub(crate) struct ObservatoryHostCtx {
    pub(crate) principal: Option<String>,
    pub(crate) state_dir: Option<PathBuf>,
    pub(crate) store_target: Option<String>,
    pub(crate) config_path: Option<PathBuf>,
    pub(crate) store_socket: Option<PathBuf>,
    pub(crate) store_socket_backend: Option<String>,
    pub(crate) store_host: Option<Arc<dyn PluginStoreHost>>,
    pub(crate) bridge: Option<Arc<dyn StoreBackend>>,
    pub(crate) tables_granted: bool,
}

pub(crate) struct ResolvedTelemetryStore {
    pub(crate) key: String,
    pub(crate) backend: Arc<dyn StoreBackend>,
    pub(crate) bridged: bool,
}

/// Bounded rolling snapshot window per `(bucket_key, constraint_id)` backing incremental
/// reset-epoch burn and ETA hydration across `telemetry.hydrate_profiles` calls.
#[derive(Debug, Clone, Default)]
struct ConstraintSnapshotWindow {
    last_ts_ms: i64,
    snapshots: Vec<QuotaSnapshot>,
}

impl ConstraintSnapshotWindow {
    fn ingest(&mut self, snap: QuotaSnapshot, now_ms: i64) {
        let floor = now_ms.saturating_sub(QUOTA_BURN_WINDOW_MS).max(0);
        if snap.ts_ms < floor {
            return;
        }
        self.last_ts_ms = self.last_ts_ms.max(snap.ts_ms);
        if let Some(existing) = self.snapshots.iter_mut().find(|s| s.id == snap.id) {
            *existing = snap;
        } else {
            self.snapshots.push(snap);
        }
        self.snapshots.retain(|s| s.ts_ms >= floor);
        self.snapshots.sort_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then_with(|| a.id.cmp(&b.id)));
        if self.snapshots.len() > MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT {
            let excess = self.snapshots.len() - MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT;
            self.snapshots.drain(0..excess);
        }
    }

    fn apply_to(&self, constraint: &mut QuotaConstraint, now_ms: i64) {
        let _ = apply_reset_epoch_burn(constraint, &self.snapshots, now_ms);
    }
}

type BurnMap = HashMap<(String, String), ConstraintSnapshotWindow>;

#[derive(Default)]
pub(crate) struct ObservatoryRpcState {
    host: Mutex<ObservatoryHostCtx>,
    open_lock: Mutex<()>,
    stores: Mutex<HashMap<String, Arc<dyn StoreBackend>>>,
    burn_maps: Mutex<HashMap<String, BurnMap>>,
    shutdown: AtomicBool,
    active_cancels: Mutex<Vec<Arc<AtomicBool>>>,
}

struct StepCancelGuard {
    flag: Arc<AtomicBool>,
    state: Arc<ObservatoryRpcState>,
}

impl Drop for StepCancelGuard {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
        lock(&self.state.active_cancels).retain(|f| !Arc::ptr_eq(f, &self.flag));
    }
}

impl ObservatoryRpcState {
    pub(crate) fn set_host_ctx(&self, ctx: ObservatoryHostCtx) {
        *lock(&self.host) = ctx;
    }

    /// Cancels in-flight backfill steps (e.g. on `app.shutdown` flush) without latching plugin
    /// shutdown so subsequent RPCs keep working until `plugin/shutdown` closes the transport.
    pub(crate) fn cancel_active(&self) {
        for flag in lock(&self.active_cancels).iter() {
            flag.store(true, Ordering::Release);
        }
    }

    pub(crate) fn cancel_all(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.cancel_active();
        let drained: Vec<Arc<dyn StoreBackend>> = {
            let mut g = lock(&self.stores);
            g.drain().map(|(_, s)| s).collect()
        };
        for st in drained {
            st.cancel_reconnect();
        }
    }

    fn new_step_cancel(self: &Arc<Self>) -> (Arc<AtomicBool>, StepCancelGuard) {
        let flag = Arc::new(AtomicBool::new(self.shutdown.load(Ordering::Acquire)));
        {
            let mut g = lock(&self.active_cancels);
            if self.shutdown.load(Ordering::Acquire) {
                flag.store(true, Ordering::Release);
            }
            g.push(Arc::clone(&flag));
        }
        (Arc::clone(&flag), StepCancelGuard { flag, state: Arc::clone(self) })
    }

    pub(crate) fn open_cached_via_host(
        &self,
        host: &dyn PluginStoreHost,
        ctx: &ObservatoryHostCtx,
        key: String,
        remote: bool,
        primary_matches: bool,
    ) -> Result<(String, Arc<dyn StoreBackend>), RpcError> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(internal_err("telemetry plugin is shutting down"));
        }
        if !ctx.tables_granted {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "plugin 'telemetry': capability 'tables' denied",
            ));
        }
        if let Some(existing) = lock(&self.stores).get(&key).cloned() {
            return Ok((key, existing));
        }
        let _open_guard = lock(&self.open_lock);
        if let Some(existing) = lock(&self.stores).get(&key).cloned() {
            return Ok((key, existing));
        }
        let sock_for_target = if primary_matches {
            ctx.store_socket.as_deref().filter(|_| {
                let backend = ctx.store_socket_backend.as_deref();
                if remote {
                    remote_socket_matches_target(&key, backend)
                } else {
                    socket_backend_matches(&StoreBackendKind::Sqlite, backend)
                }
            })
        } else {
            None
        };
        let opened = if let Some(sock) = sock_for_target {
            let target = if remote {
                StoreTarget::parse(&key).map_err(internal_err)?
            } else {
                StoreTarget::Sqlite(PathBuf::from(&key))
            };
            let cfg_for_open = if remote { ctx.config_path.as_deref() } else { None };
            host.open_from_config_with_socket(&target, cfg_for_open, Some(sock))
        } else if remote {
            let target = StoreTarget::parse(&key).map_err(internal_err)?;
            host.open_from_config(&target, ctx.config_path.as_deref())
        } else {
            host.open_from_config(&StoreTarget::Sqlite(PathBuf::from(&key)), None)
        }
        .map_err(internal_err)?;
        let mut g = lock(&self.stores);
        if self.shutdown.load(Ordering::Acquire) {
            drop(g);
            opened.cancel_reconnect();
            return Err(internal_err("telemetry plugin is shutting down"));
        }
        if g.len() >= MAX_CACHED_STORES && !g.contains_key(&key) {
            if let Some(evict) = g.keys().next().cloned() {
                if let Some(evicted) = g.remove(&evict) {
                    evicted.cancel_reconnect();
                }
            }
        }
        let store = Arc::clone(g.entry(key.clone()).or_insert(opened));
        Ok((key, store))
    }

    fn resolve_store(&self, req_store_path: Option<&str>) -> Result<ResolvedTelemetryStore, RpcError> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(internal_err("telemetry plugin is shutting down"));
        }
        let ctx = lock(&self.host).clone();
        let explicit_req = req_store_path.map(str::trim).filter(|s| !s.is_empty());
        let (key, remote) = if let Some(raw) = explicit_req {
            if is_remote_store_target(raw) || is_memory_like(raw) || is_noop_target(raw) {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    "store_path must be a local filesystem path; remote targets use host.store_target",
                ));
            }
            (raw.to_string(), false)
        } else if let Some(raw) = ctx.store_target.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            if is_memory_like(raw) || is_noop_target(raw) {
                return Err(internal_err("telemetry store unavailable for in-memory target"));
            }
            (raw.to_string(), is_remote_store_target(raw))
        } else if ctx.store_host.is_some() {
            if let Some(dir) = ctx.state_dir.as_deref() {
                (dir.join(TELEMETRY_DB_FILENAME).to_string_lossy().into_owned(), false)
            } else if let Some(bridge) = ctx.bridge {
                return Ok(ResolvedTelemetryStore {
                    key: "<bridge>".into(),
                    backend: bridge,
                    bridged: true,
                });
            } else {
                return Err(internal_err(
                    "telemetry store unavailable (no store_path, store_target, or state_dir)",
                ));
            }
        } else if let Some(bridge) = ctx.bridge {
            return Ok(ResolvedTelemetryStore {
                key: "<bridge>".into(),
                backend: bridge,
                bridged: true,
            });
        } else if !ctx.tables_granted {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "plugin 'telemetry': capability 'tables' denied",
            ));
        } else {
            return Err(internal_err(
                "telemetry store unavailable (no store_path, store_target, or state_dir)",
            ));
        };

        let primary_matches = ctx
            .store_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|t| targets_match(t, &key, remote));

        if let Some(ref host) = ctx.store_host {
            let (key, backend) =
                self.open_cached_via_host(host.as_ref(), &ctx, key, remote, primary_matches)?;
            return Ok(ResolvedTelemetryStore { key, backend, bridged: false });
        }

        if !primary_matches {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "standalone telemetry plugin cannot open unattached store_path; requires matching host.store_target or PluginStoreHost",
            ));
        }
        let Some(bridge) = ctx.bridge else {
            if !ctx.tables_granted {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "plugin 'telemetry': capability 'tables' denied",
                ));
            }
            return Err(internal_err("telemetry store bridge unavailable"));
        };
        Ok(ResolvedTelemetryStore { key, backend: bridge, bridged: true })
    }

    pub(crate) fn drop_store(&self, key: &str) {
        lock(&self.stores).remove(key);
    }

    fn run_with_store<T>(
        &self,
        req_store_path: Option<&str>,
        f: impl FnOnce(&str, &dyn StoreBackend, bool) -> Result<T, String>,
    ) -> Result<T, RpcError> {
        clear_last_bridge_err();
        let resolved = self.resolve_store(req_store_path)?;
        match f(&resolved.key, resolved.backend.as_ref(), resolved.bridged) {
            Ok(v) => Ok(v),
            Err(err) if resolved.bridged => Err(map_bridge_err(err)),
            Err(err) => {
                self.drop_store(&resolved.key);
                Err(internal_err(err))
            }
        }
    }

    /// Runs `f` against the plugin's default telemetry Store (must be invoked from
    /// `tokio::task::spawn_blocking`):
    /// - In-proc (`PluginStoreHost` injected) with any non-memory, non-noop `host.store_target`
    ///   (local SQLite path or remote URI such as `postgres://...`): mirrors `resolve_store` by
    ///   opening a cached host handle via `open_cached_via_host` (reusing the shared Unix socket
    ///   whenever `IMP_STORE_SOCKET` + `IMP_STORE_SOCKET_BACKEND` match the target backend kind)
    ///   and committing as the canonicalized session caller (`host.principal` when bound, else
    ///   `actor_override`, else `agent:telemetry`; never reserved `"store"`). This keeps
    ///   principal-bound remote sessions (e.g. `pg.sock` bound to `agent:worker-*`) from routing
    ///   through `BridgeStoreBackend` as `agent:telemetry` and failing with `-32602`.
    /// - Attached host reverse-RPC [`BridgeStoreBackend`] (all standalone OOP sessions with
    ///   `store_host: None`, plus in-proc `store_target: None` or in-memory sessions): commits as
    ///   `Caller::agent(PLUGIN_NAME)` and falls back to `state_dir/telemetry.db` ONLY when an
    ///   in-proc `PluginStoreHost` is injected, `allow_state_dir_fallback` is true, `store_target`
    ///   is `None`, and the host has no Store bridge attached (never bypassing `Forbidden` denials
    ///   and never opening host filesystem paths in standalone OOP).
    pub(crate) fn run_with_default_store<T>(
        &self,
        actor_override: Option<&str>,
        allow_state_dir_fallback: bool,
        mut f: impl FnMut(&dyn StoreBackend, &Caller) -> Result<T, String>,
    ) -> Result<T, RpcError> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(internal_err("telemetry plugin is shutting down"));
        }
        let ctx = lock(&self.host).clone();
        let raw_target = ctx.store_target.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if raw_target.is_some_and(is_noop_target) {
            return Err(internal_err("telemetry store unavailable (noop store_target)"));
        }
        let host_target = raw_target.filter(|s| !is_memory_like(s));
        let local_caller = resolve_local_caller(ctx.principal.as_deref(), actor_override)?;

        if let (Some(ref host), Some(raw_host)) = (&ctx.store_host, host_target) {
            let remote = is_remote_store_target(raw_host);
            let (key, backend) = self.open_cached_via_host(
                host.as_ref(),
                &ctx,
                raw_host.to_string(),
                remote,
                true,
            )?;
            return match f(backend.as_ref(), &local_caller) {
                Ok(v) => Ok(v),
                Err(err) => {
                    self.drop_store(&key);
                    Err(internal_err(err))
                }
            };
        }

        if let Some(ref bridge) = ctx.bridge {
            clear_last_bridge_err();
            let bridge_caller = Caller::agent(PLUGIN_NAME).map_err(internal_err)?;
            match f(bridge.as_ref(), &bridge_caller) {
                Ok(v) => return Ok(v),
                Err(err) => {
                    let rpc_err = map_bridge_err(err);
                    let can_fallback_host = is_bridge_unavailable(&rpc_err)
                        && ctx.store_host.is_some()
                        && allow_state_dir_fallback
                        && raw_target.is_none()
                        && ctx.state_dir.is_some();
                    if !can_fallback_host {
                        return Err(rpc_err);
                    }
                }
            }
        }

        if let Some(ref host) = ctx.store_host {
            if allow_state_dir_fallback && raw_target.is_none() {
                if let Some(dir) = ctx.state_dir.as_deref() {
                    let key = dir.join(TELEMETRY_DB_FILENAME).to_string_lossy().into_owned();
                    let (key, backend) =
                        self.open_cached_via_host(host.as_ref(), &ctx, key, false, false)?;
                    return match f(backend.as_ref(), &local_caller) {
                        Ok(v) => Ok(v),
                        Err(err) => {
                            self.drop_store(&key);
                            Err(internal_err(err))
                        }
                    };
                }
            }
        }

        if !ctx.tables_granted {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "plugin 'telemetry': capability 'tables' denied",
            ));
        }

        Err(internal_err(
            "telemetry store unavailable (no attached store RPC or state_dir)",
        ))
    }

    fn snapshot_burn_map(&self, key: &str) -> BurnMap {
        lock(&self.burn_maps).get(key).cloned().unwrap_or_default()
    }

    fn store_burn_map(&self, key: &str, map: BurnMap) {
        let mut g = lock(&self.burn_maps);
        if g.len() >= MAX_CACHED_STORES && !g.contains_key(key) {
            if let Some(evict) = g.keys().next().cloned() {
                g.remove(&evict);
            }
        }
        g.insert(key.to_string(), map);
    }
}

fn query_quota_snapshots_since_readonly(
    store: &dyn StoreBackend,
    bucket_key: Option<&str>,
    since_ms: i64,
    until_ms: Option<i64>,
) -> Result<Vec<QuotaSnapshot>, String> {
    const PAGE: usize = 5000;
    const CAP: usize = 100_000;
    let target = telemetry_store(store)?;
    let mut out = Vec::new();
    let mut cursor_ts = since_ms.max(0);
    let mut prev_key: Option<(i64, String)> = None;
    let bk_filter = bucket_key.map(str::trim).filter(|s| !s.is_empty());
    while out.len() < CAP {
        if until_ms.is_some_and(|u| cursor_ts > u) {
            break;
        }
        let mut q = TableQuery::new()
            .filter(Filter::gte("ts_ms", cursor_ts))
            .order_by(OrderBy::asc("ts_ms"))
            .order_by(OrderBy::asc("id"))
            .limit(PAGE);
        if let Some(u) = until_ms {
            q = q.filter(Filter::lte("ts_ms", u));
        }
        if let Some(bk) = bk_filter {
            q = q.filter(Filter::eq("bucket_key", bk));
        }
        let batch = target.try_table_query::<QuotaSnapshotRecord>(q)?;
        let raw_len = batch.len();
        if raw_len == 0 {
            break;
        }
        let last_key = batch.last().map(|s| (s.ts_ms, s.id.clone()));
        for rec in batch {
            if let Some(ref pk) = prev_key {
                if (rec.ts_ms, rec.id.clone()) <= *pk {
                    continue;
                }
            }
            out.push(rec.into_snapshot()?);
            if out.len() >= CAP {
                break;
            }
        }
        if raw_len < PAGE || out.len() >= CAP {
            break;
        }
        if let Some((last_ts, _)) = &last_key {
            cursor_ts = *last_ts;
            prev_key = last_key;
        } else {
            break;
        }
    }
    Ok(out)
}

fn downsample_constraint_snapshots(
    snapshots: Vec<QuotaSnapshot>,
    max_pts: usize,
) -> Vec<QuotaSnapshot> {
    let n = snapshots.len();
    if n <= max_pts || max_pts < 4 {
        return snapshots;
    }
    let t0 = snapshots[0].ts_ms;
    let span = (snapshots[n - 1].ts_ms - t0).max(1) as f64;
    let buckets = ((max_pts - 2) / 2).max(1);
    let mut extrema: Vec<Option<(usize, f64, usize, f64)>> = vec![None; buckets];
    for (idx, s) in snapshots.iter().enumerate().take(n - 1).skip(1) {
        let b = ((((s.ts_ms - t0) as f64 / span) * buckets as f64).floor() as isize)
            .clamp(0, buckets as isize - 1) as usize;
        let val = s
            .remaining_fraction
            .or(s.account_mine)
            .or(s.local_mine)
            .or(s.remaining_units)
            .unwrap_or(1.0);
        match extrema[b] {
            None => extrema[b] = Some((idx, val, idx, val)),
            Some((min_i, min_v, max_i, max_v)) => {
                let (ni, nv) = if val < min_v { (idx, val) } else { (min_i, min_v) };
                let (xi, xv) = if val > max_v { (idx, val) } else { (max_i, max_v) };
                extrema[b] = Some((ni, nv, xi, xv));
            }
        }
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    for (min_i, _, max_i, _) in extrema.into_iter().flatten() {
        keep[min_i] = true;
        keep[max_i] = true;
    }
    snapshots.into_iter().enumerate().filter_map(|(i, s)| keep[i].then_some(s)).collect()
}

fn snapshot_to_compact_json(s: QuotaSnapshot) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("bucket_key".into(), json!(s.bucket_key));
    obj.insert("constraint_id".into(), json!(s.constraint_id));
    obj.insert("ts_ms".into(), json!(s.ts_ms));
    for (k, v) in [
        ("remaining_fraction", s.remaining_fraction),
        ("remaining_units", s.remaining_units),
        ("limit_units", s.limit_units),
        ("local_mine", s.local_mine),
        ("account_mine", s.account_mine),
        ("pool_total", s.pool_total),
    ] {
        if let Some(n) = v {
            obj.insert(k.into(), json!(round4(n)));
        }
    }
    if let Some(rt) = s.reset_at_ms {
        obj.insert("reset_at_ms".into(), json!(rt));
    }
    if s.errors_429 > 0 {
        obj.insert("errors_429".into(), json!(s.errors_429));
    }
    Value::Object(obj)
}

fn hydrate_profiles_incremental(
    state: &ObservatoryRpcState,
    store_key: &str,
    store: &dyn StoreBackend,
    profiles: &mut [QuotaProfile],
    snapshots_known_empty: bool,
    prefer_derived: bool,
    now_ms: i64,
) -> Result<(), String> {
    let mut needed: Vec<(String, String)> = Vec::new();
    let mut has_missing_local_mine = false;
    for p in profiles.iter_mut() {
        let is_stale = now_ms.saturating_sub(p.updated_ms) > QUOTA_BURN_WINDOW_MS;
        for c in &mut p.constraints {
            match c {
                QuotaConstraint::RollingBudget {
                    id,
                    remaining_fraction,
                    burn_pct_per_hr,
                    eta_to_exhaust_ms,
                    ..
                } => {
                    if prefer_derived || is_stale || burn_pct_per_hr.is_none_or(|v| v < 0.0) {
                        needed.push((p.bucket_key.clone(), id.clone()));
                    } else if eta_to_exhaust_ms.is_none() {
                        *eta_to_exhaust_ms = compute_eta_to_exhaust_ms(
                            *remaining_fraction,
                            burn_pct_per_hr.map(|b| b / 100.0),
                        );
                    }
                }
                QuotaConstraint::SharedPoolGuardrail { axes, .. }
                    if axes.iter().any(|a| a.local_mine.is_unavailable()) =>
                {
                    has_missing_local_mine = true;
                }
                _ => {}
            }
        }
    }
    if !needed.is_empty() {
        let mut burn_map = state.snapshot_burn_map(store_key);
        if !snapshots_known_empty {
            let floor = now_ms.saturating_sub(QUOTA_BURN_WINDOW_MS).max(0);
            let since_ms = if needed.iter().any(|k| !burn_map.contains_key(k)) {
                floor
            } else {
                needed
                    .iter()
                    .filter_map(|k| burn_map.get(k))
                    .map(|w| w.last_ts_ms)
                    .min()
                    .unwrap_or(now_ms)
                    .saturating_sub(60_000)
                    .max(floor)
            };
            let new_snaps = query_quota_snapshots_since_readonly(store, None, since_ms, None)?;
            for snap in new_snaps {
                let key = (snap.bucket_key.clone(), snap.constraint_id.clone());
                burn_map.entry(key).or_default().ingest(snap, now_ms);
            }
        }
        for p in profiles.iter_mut() {
            let is_stale = now_ms.saturating_sub(p.updated_ms) > QUOTA_BURN_WINDOW_MS;
            let bkey = p.bucket_key.clone();
            for c in &mut p.constraints {
                if let QuotaConstraint::RollingBudget {
                    id,
                    burn_pct_per_hr,
                    eta_to_exhaust_ms,
                    ..
                } = c
                {
                    if !(prefer_derived || is_stale || burn_pct_per_hr.is_none_or(|v| v < 0.0)) {
                        continue;
                    }
                    if let Some(win) = burn_map.get(&(bkey.clone(), id.clone())) {
                        win.apply_to(c, now_ms);
                    } else if is_stale || prefer_derived {
                        *burn_pct_per_hr = None;
                        *eta_to_exhaust_ms = None;
                    }
                }
            }
        }
        for k in needed {
            burn_map.entry(k).or_default();
        }
        state.store_burn_map(store_key, burn_map);
    }
    if has_missing_local_mine {
        let vis = ObservatoryVisibility::from_store(store);
        let target = telemetry_store(store)?;
        overlay_local_mine_from_rollups_with_visibility(target.as_backend(), profiles, now_ms, Some(&vis))?;
    }
    Ok(())
}

fn handle_hydrate_profiles(
    state: &ObservatoryRpcState,
    mut params: HydrateProfilesParams,
) -> Result<HydrateProfilesResult, RpcError> {
    let store_path = params.store_path.take();
    state.run_with_store(store_path.as_deref(), |key, store, _| {
        let Some(req) = params.series_snapshots else {
            hydrate_profiles_incremental(
                state,
                key,
                store,
                &mut params.profiles,
                params.snapshots_known_empty,
                params.prefer_derived,
                params.now_ms,
            )?;
            return Ok(HydrateProfilesResult {
                profiles: params.profiles,
                quota_snapshots: Vec::new(),
                earliest_sample_ms: None,
            });
        };

        let raw_snapshots = if req.slots_only {
            let mut out = Vec::new();
            for p in &params.profiles {
                out.extend(query_quota_snapshots_since_readonly(
                    store,
                    Some(&p.bucket_key),
                    req.since_ms,
                    req.until_ms,
                )?);
            }
            out
        } else {
            query_quota_snapshots_since_readonly(
                store,
                req.bucket_key.as_deref(),
                req.since_ms,
                req.until_ms,
            )?
        };
        let earliest_sample_ms = raw_snapshots.iter().map(|s| s.ts_ms).min();
        let mut by_constraint: BTreeMap<(String, String), Vec<QuotaSnapshot>> = BTreeMap::new();
        for s in raw_snapshots {
            by_constraint
                .entry((s.bucket_key.clone(), s.constraint_id.clone()))
                .or_default()
                .push(s);
        }
        let per_series_cap = if req.bucket_key.is_some() {
            180
        } else {
            (750 / by_constraint.len().max(1)).clamp(45, 140)
        };
        if !req.slots_only && params.prefer_derived && req.until_ms.is_none() {
            for p in &mut params.profiles {
                let bkey = p.bucket_key.clone();
                for c in &mut p.constraints {
                    if let QuotaConstraint::RollingBudget {
                        id,
                        burn_pct_per_hr,
                        eta_to_exhaust_ms,
                        ..
                    } = c
                    {
                        if let Some(list) = by_constraint.get(&(bkey.clone(), id.clone())) {
                            let _ = apply_reset_epoch_burn(c, list, params.now_ms);
                        } else {
                            *burn_pct_per_hr = None;
                            *eta_to_exhaust_ms = None;
                        }
                    }
                }
            }
            if let Ok(target) = telemetry_store(store) {
                let vis = ObservatoryVisibility::from_store(store);
                let _ = overlay_local_mine_from_rollups_with_visibility(
                    target.as_backend(),
                    &mut params.profiles,
                    params.now_ms,
                    Some(&vis),
                );
            }
        } else if !req.slots_only {
            hydrate_profiles_incremental(
                state,
                key,
                store,
                &mut params.profiles,
                params.snapshots_known_empty,
                false,
                params.now_ms,
            )?;
        }
        let mut quota_snapshots = Vec::new();
        for (_, mut list) in by_constraint {
            list.sort_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then_with(|| a.id.cmp(&b.id)));
            for s in downsample_constraint_snapshots(list, per_series_cap) {
                quota_snapshots.push(snapshot_to_compact_json(s));
            }
        }
        quota_snapshots.sort_by_key(|v| v.get("ts_ms").and_then(Value::as_i64).unwrap_or(0));
        Ok(HydrateProfilesResult {
            profiles: params.profiles,
            quota_snapshots,
            earliest_sample_ms,
        })
    })
}

fn compute_rollups(
    models: &[Value],
    usage_summary: &Value,
    quota_profiles: &[QuotaProfile],
    endpoint: Option<&str>,
) -> RollupsResult {
    let b = build_slot_and_endpoint_rollups_with_profiles(
        models,
        usage_summary,
        quota_profiles,
        endpoint,
    );
    RollupsResult {
        slot_rollups: b.slot_rollups,
        endpoint_rollups: b.endpoint_rollups,
        mine_usage_summary: b.mine_usage_summary,
    }
}

fn handle_usage_query(
    state: &ObservatoryRpcState,
    params: UsageQueryParams,
) -> Result<UsageQueryResult, RpcError> {
    state.run_with_store(params.store_path.as_deref(), |_, store, _| {
        let agent_models: HashMap<String, String> = params.agent_models.into_iter().collect();
        let model_lookup =
            ModelMetaLookup::from_models_and_profiles(&params.models, &params.quota_profiles);
        let q = UsageQuery {
            store,
            since_ms: params.since_ms,
            until_ms: params.until_ms,
            now_ms: params.now_ms,
            is_all: params.is_all,
            is_peak_hour: params.is_peak_hour,
            fixed_step_ms: params.fixed_step_ms,
            endpoint_filter: params.endpoint.as_deref(),
            bucket_filter: params.bucket.as_deref(),
            agent_filter: params.agent.as_deref(),
            model_filter: params.model.as_deref(),
            slot_filter: params.slot.as_deref(),
            query_filter: params.query.as_deref(),
            group_by: params.group_by,
            group_focus: params.group_focus.as_deref(),
            rank_by: params.rank_by.as_deref(),
            fallback_earliest_ms: params.fallback_earliest_ms,
            agent_models: &agent_models,
            model_lookup: &model_lookup,
        };
        let report = if params.include_series {
            query_usage_series(q)?
        } else {
            query_usage_summary(q)?
        };
        let rollups = params.rollups.as_ref().map(|r| {
            let r_models = if r.include_models { params.models.as_slice() } else { &[] };
            compute_rollups(r_models, &report.summary, &r.profiles, params.endpoint.as_deref())
        });
        Ok(UsageQueryResult {
            summary: report.summary,
            summary_report: report.summary_report,
            rows: report.rows,
            trace_buckets: report.trace_buckets,
            by_agent_series: report.by_agent_series,
            grouped_series: report.grouped_series,
            window_ms: report.window_ms,
            step_ms: report.step_ms,
            from_ms: report.from_ms,
            to_ms: report.to_ms,
            rollup_tier: report.rollup_tier.to_string(),
            partial_data: report.partial_data,
            source_cursor_watermark: report.source_cursor_watermark,
            rollups,
        })
    })
}

async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| internal_err(e.to_string()))?
}

pub(crate) fn register_observatory_rpc_methods(
    builder: PluginBuilder,
    state: Arc<ObservatoryRpcState>,
) -> PluginBuilder {
    let (st_et, st_hp, st_uq, st_ue, st_bf) = (
        Arc::clone(&state),
        Arc::clone(&state),
        Arc::clone(&state),
        Arc::clone(&state),
        state,
    );
    builder
        .rpc_method::<EnsureTablesParams, EnsureTablesResult, _, _>(
            METHOD_TELEMETRY_ENSURE_TABLES,
            move |params| {
                let st = Arc::clone(&st_et);
                async move {
                    run_blocking(move || {
                        st.run_with_store(params.store_path.as_deref(), |_, store, _| {
                            ensure_usage_events_tables(store)?;
                            Ok(EnsureTablesResult { ok: true })
                        })
                    })
                    .await
                }
            },
        )
        .rpc_method::<HydrateProfilesParams, HydrateProfilesResult, _, _>(
            METHOD_TELEMETRY_HYDRATE_PROFILES,
            move |params| {
                let st = Arc::clone(&st_hp);
                async move { run_blocking(move || handle_hydrate_profiles(&st, params)).await }
            },
        )
        .rpc_method::<UsageQueryParams, UsageQueryResult, _, _>(
            METHOD_TELEMETRY_USAGE_QUERY,
            move |params| {
                let st = Arc::clone(&st_uq);
                async move { run_blocking(move || handle_usage_query(&st, params)).await }
            },
        )
        .rpc_method::<RollupsParams, RollupsResult, _, _>(
            METHOD_TELEMETRY_ROLLUPS,
            move |params| async move {
                run_blocking(move || {
                    Ok(compute_rollups(
                        &params.models,
                        &params.usage_summary,
                        &params.quota_profiles,
                        params.endpoint.as_deref(),
                    ))
                })
                .await
            },
        )
        .rpc_method::<UsageEventsParams, UsageEventsResult, _, _>(
            METHOD_TELEMETRY_USAGE_EVENTS,
            move |params| {
                let st = Arc::clone(&st_ue);
                async move {
                    run_blocking(move || {
                        st.run_with_store(params.store_path.as_deref(), |_, store, _| {
                            let events = query_usage_events_by_filter(store, &params.filter)?;
                            Ok(UsageEventsResult { events })
                        })
                    })
                    .await
                }
            },
        )
        .rpc_method::<RollupBackfillParams, RollupBackfillResult, _, _>(
            METHOD_TELEMETRY_ROLLUP_BACKFILL,
            move |params| {
                let st = Arc::clone(&st_bf);
                async move {
                    let (cancel, _guard) = st.new_step_cancel();
                    run_blocking(move || {
                        let host_caller = lock(&st.host)
                            .principal
                            .as_deref()
                            .map(Caller::new)
                            .unwrap_or_else(human_caller);
                        st.run_with_store(params.store_path.as_deref(), |_, store, bridged| {
                            let caller = if bridged {
                                Caller::agent(PLUGIN_NAME)?
                            } else {
                                host_caller
                            };
                            match params.action {
                                RollupBackfillAction::Frontier => {
                                    let frontier_ts_ms = rollup_backfill_pending_frontier(store)?;
                                    Ok(RollupBackfillResult::Frontier { frontier_ts_ms })
                                }
                                RollupBackfillAction::Step => {
                                    let pause = Duration::from_millis(
                                        params
                                            .chunk_pause_ms
                                            .unwrap_or(0)
                                            .min(MAX_BACKFILL_CHUNK_PAUSE_MS),
                                    );
                                    Ok(match rollup_backfill_step_paced(
                                        store, &caller, pause, &cancel,
                                    )? {
                                        RollupBackfillStep::Complete => {
                                            RollupBackfillResult::Complete
                                        }
                                        RollupBackfillStep::Advanced {
                                            frontier_ts_ms,
                                            rows_written,
                                        } => RollupBackfillResult::Advanced {
                                            frontier_ts_ms,
                                            rows_written,
                                        },
                                        RollupBackfillStep::Busy => RollupBackfillResult::Busy,
                                        RollupBackfillStep::Cancelled => {
                                            RollupBackfillResult::Cancelled
                                        }
                                    })
                                }
                            }
                        })
                    })
                    .await
                }
            },
        )
}

#[cfg(all(test, unix))]
mod shutdown_reconnect_tests {
    use super::*;
    use impromptu_store::tools::DefaultPluginStoreHost;
    use impromptu_store::SharedStoreServer;
    use std::time::Instant;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_all_cancels_cached_store_reconnects_and_rejects_post_shutdown_resolve() {
        let dir = tempfile::Builder::new()
            .prefix("tel-rc-")
            .tempdir_in("/tmp")
            .expect("short tempdir for unix socket");
        let sock_path = dir.path().join("s.sock");
        let db_path = dir.path().join("t.db");
        let cfg_path = dir.path().join("cfg.toml");
        std::fs::write(&cfg_path, "[plugins]\npaths = []\n").expect("write cfg");

        let store_srv = {
            let cp = cfg_path.clone();
            let sp = sock_path.clone();
            tokio::task::spawn_blocking(move || {
                SharedStoreServer::spawn(None, Some(&cp), &sp).expect("spawn store server")
            })
            .await
            .expect("join spawn store server")
        };

        let state = Arc::new(ObservatoryRpcState::default());
        state.set_host_ctx(ObservatoryHostCtx {
            principal: Some("agent:telemetry".into()),
            state_dir: Some(dir.path().to_path_buf()),
            store_target: Some(db_path.display().to_string()),
            config_path: Some(cfg_path),
            store_socket: Some(sock_path.clone()),
            store_socket_backend: Some("sqlite".into()),
            store_host: Some(Arc::new(DefaultPluginStoreHost)),
            bridge: None,
            tables_granted: true,
        });

        let cached_store = {
            let st = Arc::clone(&state);
            tokio::task::spawn_blocking(move || st.resolve_store(None))
                .await
                .expect("join resolve_store")
                .expect("resolve pooled store")
                .backend
        };
        assert_eq!(lock(&state.stores).len(), 1);

        // Stop the shared store server, start an RPC that enters reconnect backoff, then verify
        // `cancel_all()` drains the cache and cancels reconnect so the in-flight RPC fails fast.
        tokio::task::spawn_blocking(move || drop(store_srv))
            .await
            .expect("join drop store server");

        let probe_store = cached_store.clone();
        let probe = tokio::task::spawn_blocking(move || probe_store.sync_meta());
        tokio::time::sleep(Duration::from_millis(60)).await;

        let started = Instant::now();
        state.cancel_all();
        assert!(lock(&state.stores).is_empty(), "cancel_all must drain cached stores");
        let probe_res = tokio::time::timeout(Duration::from_secs(3), probe)
            .await
            .expect("cached telemetry store probe stalled in reconnect backoff after cancel_all")
            .expect("join probe");
        assert!(probe_res.is_err(), "probe must fail after store server stops");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "cancel_all reconnect unwind took {:?}",
            started.elapsed()
        );

        // Post-shutdown `resolve_store` must fail immediately without caching any new handle.
        let post_err = state
            .resolve_store(None)
            .err()
            .expect("resolve_store after cancel_all must reject");
        assert!(
            post_err.message.contains("shutting down"),
            "unexpected post-shutdown error: {}",
            post_err.message
        );
        assert!(lock(&state.stores).is_empty());

        // Simulate a concurrent `resolve_store` that finished `open()` before observing shutdown:
        // when `shutdown` flips while `stores` lock is acquired, it cancels & rejects instead of
        // inserting into `self.stores`.
        let dir2 = tempfile::Builder::new()
            .prefix("tel-rc2-")
            .tempdir_in("/tmp")
            .expect("short tempdir 2");
        let sock2 = dir2.path().join("s2.sock");
        let db2 = dir2.path().join("t2.db");
        let cfg2 = dir2.path().join("cfg2.toml");
        std::fs::write(&cfg2, "[plugins]\npaths = []\n").expect("write cfg2");
        let store_srv2 = {
            let cp = cfg2.clone();
            let sp = sock2.clone();
            tokio::task::spawn_blocking(move || {
                SharedStoreServer::spawn(None, Some(&cp), &sp).expect("spawn store server 2")
            })
            .await
            .expect("join spawn store server 2")
        };
        let state2 = Arc::new(ObservatoryRpcState::default());
        state2.set_host_ctx(ObservatoryHostCtx {
            principal: Some("agent:telemetry".into()),
            state_dir: Some(dir2.path().to_path_buf()),
            store_target: Some(db2.display().to_string()),
            config_path: Some(cfg2),
            store_socket: Some(sock2),
            store_socket_backend: Some("sqlite".into()),
            store_host: Some(Arc::new(DefaultPluginStoreHost)),
            bridge: None,
            tables_granted: true,
        });
        // Hold `self.stores` from a dedicated OS thread (not across an `.await`) so `race_task`
        // passes the initial `shutdown` check, opens its pooled handle, and blocks at the
        // `self.stores` lock; flipping `shutdown` before releasing exercises the post-open
        // cancel-and-reject branch cleanly.
        let (hold_ready_tx, hold_ready_rx) = std::sync::mpsc::channel();
        let (hold_release_tx, hold_release_rx) = std::sync::mpsc::channel();
        let st_hold = Arc::clone(&state2);
        let holder = std::thread::spawn(move || {
            let _guard = lock(&st_hold.stores);
            let _ = hold_ready_tx.send(());
            let _ = hold_release_rx.recv();
        });
        hold_ready_rx.recv().expect("holder acquired stores lock");
        let st_race = Arc::clone(&state2);
        let race_task = tokio::task::spawn_blocking(move || st_race.resolve_store(None));
        // Wait for `race_task` to pass the initial check, open the store, and block on `self.stores`.
        tokio::time::sleep(Duration::from_millis(120)).await;
        state2.shutdown.store(true, Ordering::Release);
        let _ = hold_release_tx.send(());
        holder.join().expect("join stores lock holder");
        let race_res = tokio::time::timeout(Duration::from_secs(3), race_task)
            .await
            .expect("raced resolve_store did not finish promptly")
            .expect("join raced resolve_store");
        assert!(
            race_res.is_err(),
            "raced resolve_store completing after shutdown must reject"
        );
        assert!(
            lock(&state2.stores).is_empty(),
            "raced resolve_store must not cache handle after shutdown"
        );
        tokio::task::spawn_blocking(move || drop(store_srv2))
            .await
            .expect("join drop store server 2");
    }
}

#[cfg(test)]
mod default_store_routing_tests {
    use super::*;
    use impromptu_core::state::{
        CommitError, CommitMeta, CommitOp, CommitResult, Handle, Precondition,
        PrimaryStoreConfigMeta, ResolvedTurnChoice, StoreAccessKind, StoreRead, StoreReadResult,
        StoreSubscription, TableSchema, TableSpec, TurnRouteRequest, REDACTED_URI_PASSWORD,
    };
    use impromptu_store::MemoryBackend;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    type OpenLog = Arc<Mutex<Vec<(String, Option<PathBuf>)>>>;

    struct RecordingBackend {
        inner: Arc<MemoryBackend>,
        commits: Arc<Mutex<Vec<String>>>,
        fail_msg: Arc<Mutex<Option<String>>>,
    }

    impl StoreBackend for RecordingBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(preconditions, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            preconditions: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            if let Some(msg) = self.fail_msg.lock().unwrap().take() {
                return Err(CommitError::Backend(msg));
            }
            self.commits.lock().unwrap().push(caller.to_string());
            self.inner.commit_with_meta(caller, preconditions, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            None
        }
        fn is_distributed(&self) -> bool {
            true
        }
        fn open_sibling(&self, _filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
            Ok(None)
        }
    }

    struct StubHost {
        backend: Arc<dyn StoreBackend>,
        opens: OpenLog,
        fail_open: Arc<Mutex<Option<String>>>,
    }

    impl PluginStoreHost for StubHost {
        fn in_memory_backend(&self) -> Arc<dyn StoreBackend> {
            Arc::new(MemoryBackend::new())
        }
        fn open_from_config(
            &self,
            target: &StoreTarget,
            cfg_path: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            self.open_from_config_with_socket(target, cfg_path, None)
        }
        fn open_from_config_with_socket(
            &self,
            target: &StoreTarget,
            _cfg_path: Option<&Path>,
            store_socket: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            let label = match target {
                StoreTarget::Uri(u) => u.clone(),
                StoreTarget::Sqlite(p) => p.to_string_lossy().into_owned(),
                StoreTarget::Memory => "memory".into(),
            };
            self.opens.lock().unwrap().push((label, store_socket.map(Path::to_path_buf)));
            if let Some(msg) = self.fail_open.lock().unwrap().take() {
                return Err(msg);
            }
            Ok(Arc::clone(&self.backend))
        }
        fn load_primary_store_config(
            &self,
            _cfg_path: Option<&Path>,
            _override_target: Option<&StoreTarget>,
        ) -> Result<PrimaryStoreConfigMeta, String> {
            Ok(PrimaryStoreConfigMeta::default())
        }
        fn has_scoped_router(&self, _ctx: &impromptu_core::Context) -> bool {
            false
        }
        fn resolve_turn_store(
            &self,
            _requested: Option<&str>,
            _input: Option<&impromptu_core::Input>,
            _access: StoreAccessKind,
            _opts: &TurnRouteRequest<'_>,
        ) -> Result<ResolvedTurnChoice, String> {
            Err("unsupported in StubHost".into())
        }
    }

    #[test]
    fn resolve_local_caller_canonicalizes_and_prevents_drift_and_reserved_store() {
        // Bound `ctx.principal` takes precedence over `actor_override` (no drift / spoofing).
        assert_eq!(
            resolve_local_caller(Some("agent:worker-x"), Some("other-agent")).unwrap().principal,
            "agent:worker-x"
        );
        assert_eq!(
            resolve_local_caller(Some("agent:alice--worker-1"), Some("telemetry"))
                .unwrap()
                .principal,
            "agent:alice--worker-1"
        );
        assert_eq!(
            resolve_local_caller(Some("human:alice"), Some("worker-x")).unwrap().principal,
            "human:alice"
        );
        assert_eq!(
            resolve_local_caller(Some("worker-bare"), None).unwrap().principal,
            "agent:worker-bare"
        );

        // Reserved `"store"` or blank/invalid `ctx.principal` falls through safely and never
        // emits `"store"`.
        assert_eq!(
            resolve_local_caller(Some("store"), Some("worker-y")).unwrap().principal,
            "agent:worker-y"
        );
        assert_eq!(
            resolve_local_caller(Some("store"), Some("store")).unwrap().principal,
            "agent:telemetry"
        );
        assert_eq!(
            resolve_local_caller(None, Some("human:bob")).unwrap().principal,
            "human:bob"
        );
        assert_eq!(
            resolve_local_caller(None, Some("agent:worker-z")).unwrap().principal,
            "agent:worker-z"
        );
        assert_eq!(
            resolve_local_caller(None, Some("worker-z")).unwrap().principal,
            "agent:worker-z"
        );
        assert_eq!(
            resolve_local_caller(None, Some("  ")).unwrap().principal,
            "agent:telemetry"
        );
        assert_eq!(
            resolve_local_caller(None, Some("store")).unwrap().principal,
            "agent:telemetry"
        );
        assert_eq!(resolve_local_caller(None, None).unwrap().principal, "agent:telemetry");
    }

    #[test]
    fn remote_socket_matches_target_enforces_backend_kind_parity() {
        assert!(remote_socket_matches_target("postgres://db.example/app", Some("postgres")));
        assert!(remote_socket_matches_target("postgresql://db.example/app", Some("postgres")));
        assert!(remote_socket_matches_target("postgres://db.example/app", Some("postgresql")));
        assert!(remote_socket_matches_target(
            "postgres://db.example/app",
            Some("postgres_store")
        ));
        assert!(!remote_socket_matches_target("postgres://db.example/app", Some("sqlite")));
        assert!(!remote_socket_matches_target("postgres://db.example/app", None));
        assert!(!remote_socket_matches_target("postgres://db.example/app", Some("kv-store")));
        assert!(!remote_socket_matches_target("noop://ignored", Some("postgres")));
    }

    #[test]
    fn run_with_default_store_handles_memory_noop_none_and_socket_mismatch() {
        let host_commits = Arc::new(Mutex::new(Vec::new()));
        let host_be: Arc<dyn StoreBackend> = Arc::new(RecordingBackend {
            inner: Arc::new(MemoryBackend::new()),
            commits: Arc::clone(&host_commits),
            fail_msg: Arc::new(Mutex::new(None)),
        });
        let bridge_commits = Arc::new(Mutex::new(Vec::new()));
        let bridge_be: Arc<dyn StoreBackend> = Arc::new(RecordingBackend {
            inner: Arc::new(MemoryBackend::new()),
            commits: Arc::clone(&bridge_commits),
            fail_msg: Arc::new(Mutex::new(None)),
        });
        let opens = Arc::new(Mutex::new(Vec::new()));
        let fail_open = Arc::new(Mutex::new(None));
        let host = Arc::new(StubHost {
            backend: Arc::clone(&host_be),
            opens: Arc::clone(&opens),
            fail_open: Arc::clone(&fail_open),
        });

        let state = ObservatoryRpcState::default();

        // 1. `noop` target fails closed before touching host or bridge.
        state.set_host_ctx(ObservatoryHostCtx {
            principal: Some("agent:worker-1".into()),
            store_target: Some("noop".into()),
            store_host: Some(Arc::clone(&host) as Arc<dyn PluginStoreHost>),
            bridge: Some(Arc::clone(&bridge_be)),
            tables_granted: true,
            ..Default::default()
        });
        let noop_err = state
            .run_with_default_store(None, true, |_, _| Ok(()))
            .expect_err("noop must fail");
        assert!(noop_err.message.contains("noop"), "{noop_err}");
        assert!(opens.lock().unwrap().is_empty());

        // 2. `:memory:` target stays on bridge as `agent:telemetry` (never opens via host).
        let seen_callers = Arc::new(Mutex::new(Vec::new()));
        let bridge_hits = Arc::new(AtomicUsize::new(0));
        state.set_host_ctx(ObservatoryHostCtx {
            principal: Some("agent:worker-1".into()),
            store_target: Some(":memory:".into()),
            store_host: Some(Arc::clone(&host) as Arc<dyn PluginStoreHost>),
            bridge: Some(Arc::clone(&bridge_be)),
            tables_granted: true,
            ..Default::default()
        });
        state
            .run_with_default_store(Some("worker-1"), false, |_, caller| {
                bridge_hits.fetch_add(1, Ordering::AcqRel);
                seen_callers.lock().unwrap().push(caller.principal.clone());
                Ok(())
            })
            .expect(":memory: should route via bridge");
        assert!(opens.lock().unwrap().is_empty(), ":memory: must not open via store_host");
        assert_eq!(bridge_hits.load(Ordering::Acquire), 1);
        assert_eq!(*seen_callers.lock().unwrap(), vec!["agent:telemetry"]);

        // 3. `store_target: None` with bridge routes via bridge as `agent:telemetry`.
        state.set_host_ctx(ObservatoryHostCtx {
            principal: Some("agent:worker-1".into()),
            store_target: None,
            store_host: Some(Arc::clone(&host) as Arc<dyn PluginStoreHost>),
            bridge: Some(Arc::clone(&bridge_be)),
            tables_granted: true,
            ..Default::default()
        });
        state
            .run_with_default_store(Some("worker-1"), true, |_, caller| {
                seen_callers.lock().unwrap().push(caller.principal.clone());
                Ok(())
            })
            .expect("store_target: None should route via bridge");
        assert!(opens.lock().unwrap().is_empty());
        assert_eq!(*seen_callers.lock().unwrap(), vec!["agent:telemetry", "agent:telemetry"]);

        // 4. `store_target: None` with no bridge and `allow_state_dir_fallback = true` falls back
        //    to `state_dir/telemetry.db` via `store_host` using canonicalized bound principal.
        let dir = tempfile::tempdir().unwrap();
        state.set_host_ctx(ObservatoryHostCtx {
            principal: Some("agent:worker-1".into()),
            state_dir: Some(dir.path().to_path_buf()),
            store_target: None,
            store_host: Some(Arc::clone(&host) as Arc<dyn PluginStoreHost>),
            bridge: None,
            tables_granted: true,
            ..Default::default()
        });
        let fb_caller = state
            .run_with_default_store(Some("other"), true, |_, caller| Ok(caller.principal.clone()))
            .expect("state_dir fallback should succeed");
        assert_eq!(fb_caller, "agent:worker-1");
        assert_eq!(
            *opens.lock().unwrap(),
            vec![(dir.path().join(TELEMETRY_DB_FILENAME).to_string_lossy().into_owned(), None)]
        );
        opens.lock().unwrap().clear();

        // 5. Remote target with mismatched `store_socket_backend = "sqlite"` opens via
        //    `store_host` WITHOUT passing the SQLite socket and redacts URI password on open error.
        let cred_uri = "postgres://alice:unitS3cret@db.example:5432/imp";
        *fail_open.lock().unwrap() = Some(format!("connect {cred_uri} failed"));
        state.set_host_ctx(ObservatoryHostCtx {
            principal: Some("agent:worker-1".into()),
            store_target: Some(cred_uri.into()),
            store_socket: Some(PathBuf::from("/tmp/sqlite.sock")),
            store_socket_backend: Some("sqlite".into()),
            store_host: Some(Arc::clone(&host) as Arc<dyn PluginStoreHost>),
            bridge: Some(Arc::clone(&bridge_be)),
            tables_granted: true,
            ..Default::default()
        });
        let err = state
            .run_with_default_store(None, false, |_, _| Ok(()))
            .expect_err("open error must propagate");
        assert!(!err.message.contains("unitS3cret") && err.message.contains(REDACTED_URI_PASSWORD));
        assert_eq!(*opens.lock().unwrap(), vec![(cred_uri.to_string(), None)]);
    }
}
