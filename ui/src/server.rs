//! Loopback-first async HTTP + SSE server over [`impromptu_store::Store`] built on `axum`.

use crate::auth::{auth_middleware, authority_host, csrf_origin_middleware};
use crate::hot_reload::{read_binary_stamp, spawn_frontend_watcher, wait_for_binary_update};
use crate::multistore::{mount_configured_stores, MountedStore};
use crate::sse::{
    handle_get_agent_trajectory, handle_get_events, handle_widget_frame, spawn_trace_tailer,
};
use crate::services::{rw_read, rw_write, BundleCacheEntry, UiCachesHook, UiReadCache};
use crate::{
    api, api_skills, read_asset, tmux_ui,
    upgrade::{ApplyOutcome, PipelineUpdateChecker, UpdateStatus, UpstreamUpdateChecker},
    AgentServices, AgentServicesInitOpts, ServerConfig,
};
use axum::extract::{DefaultBodyLimit, OriginalUri, Path as AxumPath, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{uri::Authority, HeaderMap, Method, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::{body::Body, routing::get, Json};
use impromptu_host::config::{is_loopback_host, opt_trimmed, strip_brackets};
use impromptu_store::{
    epoch_now_ms as now_epoch_ms, validate_non_empty, CommitError, Store, StoreError,
};
use crate::trace_rpc::TraceEntry;
use impromptu_tmux::{web::tmux_router, TmuxEngine};
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{atomic::*, Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::{net::TcpListener, sync::*, task::JoinHandle};
use tokio_util::sync::CancellationToken;

static BOOT_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub(crate) struct ActiveStore {
    pub(crate) store: Store,
    pub(crate) store_path: PathBuf,
    pub(crate) store_id: String,
    pub(crate) generation: u64,
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) active: watch::Sender<ActiveStore>,
    pub(crate) mounted: watch::Sender<Vec<MountedStore>>,
    pub(crate) switch_lock: Arc<Mutex<()>>,
    pub(crate) cfg: ServerConfig,
    pub(crate) frontend_gen: watch::Sender<u64>,
    pub(crate) boot_id: String,
    pub(crate) stop: CancellationToken,
    pub(crate) engine: Arc<StdMutex<impromptu_tmux::TmuxEngine>>,
    pub(crate) tmux_persister: crate::tmux_ui::TmuxStatePersister,
    pub(crate) dev_rebuild: Arc<crate::upgrade::DevRebuildState>,
    pub(crate) update_status: watch::Sender<UpdateStatus>,
    pub(crate) upgrade_logs: Arc<StdMutex<std::collections::VecDeque<String>>>,
    pub(crate) upgrade_events: broadcast::Sender<(String, serde_json::Value)>,
    pub(crate) trace_events: broadcast::Sender<TraceEntry>,
    pub(crate) trace_wake: Arc<Notify>,
    pub(crate) trace_ready: watch::Sender<u64>,
    pub(crate) check_lock: Arc<Mutex<()>>,
    pub(crate) upgrade_lock: Arc<Mutex<()>>,
    pub(crate) effective_checker: Option<Arc<dyn UpstreamUpdateChecker>>,
    pub(crate) restart_target: Arc<StdMutex<Option<PathBuf>>>,
    pub(crate) plugin_host: Arc<impromptu_host::plugin::PluginHost>,
    pub(crate) plugin_bridge: Arc<crate::plugins::UiPluginBridge>,
    pub(crate) presence: Arc<crate::api_presence::PresenceRegistry>,
    pub(crate) store_opener: Arc<impromptu_store::RpcStoreOpener>,
    pub(crate) read_cache: Arc<UiReadCache>,
}

pub(crate) struct ApiErr(pub(crate) StatusCode, pub(crate) String);
impl ApiErr {
    pub(crate) fn bad(m: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, m.into())
    }
    pub(crate) fn not_found(m: impl Into<String>) -> Self {
        Self(StatusCode::NOT_FOUND, m.into())
    }
}
impl From<StoreError> for ApiErr {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::BadRequest(m) => Self::bad(m),
            StoreError::NotFound(m) => Self::not_found(m),
            StoreError::Internal(m) => Self(StatusCode::INTERNAL_SERVER_ERROR, m),
        }
    }
}
impl From<String> for ApiErr {
    fn from(m: String) -> Self {
        let code = if m.contains(impromptu_store::PERMISSION_DENIED_PREFIX) {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        Self(code, m)
    }
}
impl From<CommitError> for ApiErr {
    fn from(e: CommitError) -> Self {
        let s = match &e {
            CommitError::PreconditionFailed(_) => StatusCode::CONFLICT,
            CommitError::Validation(_) => StatusCode::BAD_REQUEST,
            CommitError::PermissionDenied(_) | CommitError::Vetoed { .. } => StatusCode::FORBIDDEN,
            CommitError::DepthExceeded { .. } => StatusCode::LOOP_DETECTED,
            CommitError::Backend(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(s, e.to_string())
    }
}
impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        json_ok(self.0, json!({ "ok": false, "error": self.1 }))
    }
}

pub(crate) fn json_ok(s: StatusCode, v: impl serde::Serialize) -> Response {
    (s, [(header::CACHE_CONTROL, "no-store")], Json(v)).into_response()
}
pub(crate) fn parse_u64(label: &str, raw: &str) -> Result<u64, ApiErr> {
    raw.parse().map_err(|_| ApiErr::bad(format!("invalid {label} '{raw}'")))
}
pub(crate) fn req_str(field: &str, raw: &str) -> Result<String, ApiErr> {
    validate_non_empty(field, raw).map(str::to_string).map_err(ApiErr::bad)
}
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ApiErr> + Send + 'static,
) -> Result<T, ApiErr> {
    tokio::task::spawn_blocking(f).await.map_err(|e| format!("worker: {e}"))?
}
pub(crate) fn parse_req_json<T: serde::de::DeserializeOwned>(
    b: &[u8],
    l: &str,
) -> Result<T, ApiErr> {
    let slice = if b.is_empty() { b"{}" } else { b };
    serde_json::from_slice(slice).map_err(|e| ApiErr::bad(format!("invalid {l} JSON: {e}")))
}
pub(crate) fn hdr<'a>(hdrs: &'a HeaderMap, name: &str) -> Option<&'a str> {
    hdrs.get(name).and_then(|v| v.to_str().ok())
}

pub struct ServerHandle {
    addr: SocketAddr,
    engine: Arc<StdMutex<TmuxEngine>>,
    stop: CancellationToken,
    restart_target: Arc<StdMutex<Option<PathBuf>>>,
    task: Option<JoinHandle<()>>,
}
impl ServerHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
    pub fn engine(&self) -> Arc<StdMutex<TmuxEngine>> {
        Arc::clone(&self.engine)
    }
    pub(crate) fn take_restart_target(&self) -> Option<PathBuf> {
        self.restart_target.lock().ok().and_then(|mut g| g.take())
    }
    pub(crate) async fn wait_stopped(&mut self) {
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
    }
    pub async fn shutdown(mut self) {
        self.stop.cancel();
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
    }
}
impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

pub async fn start_server(cfg: ServerConfig) -> Result<ServerHandle, String> {
    start_server_with(cfg, CancellationToken::new()).await
}

fn validate_bind_and_auth(cfg: &mut ServerConfig) -> Result<String, String> {
    let t = cfg.bind.trim().to_string();
    if t.is_empty() {
        return Err("bind address must not be empty".into());
    }
    let bare = strip_brackets(&t);
    let bind_addr = match bare.parse::<IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, cfg.port).to_string(),
        Err(_) if t.parse::<Authority>().is_ok_and(|a| a.port_u16().is_some()) => t.clone(),
        Err(_) => format!("{bare}:{}", cfg.port),
    };
    let bind_host = authority_host(&bind_addr).unwrap_or_else(|| t.clone());
    let non_loopback = !is_loopback_host(&bind_host);
    if !cfg.allow_remote && non_loopback {
        return Err(format!("refusing non-loopback bind '{t}' without --allow-remote"));
    }
    cfg.auth_token = opt_trimmed(cfg.auth_token.take().as_deref());
    if let Some(ref tok) = cfg.auth_token {
        if tok.bytes().any(|b| b < 0x20 || b == 0x7f || b == b';') {
            return Err("auth_token must not contain control characters or ';'".into());
        }
    }
    if cfg.allow_unauthenticated && cfg.auth_token.is_some() {
        return Err(
            "conflicting auth_token and --no-auth / [ui].allow_unauthenticated; remove auth_token or omit --no-auth"
                .into(),
        );
    }
    if (cfg.allow_remote || non_loopback) && cfg.auth_token.is_none() && !cfg.allow_unauthenticated
    {
        return Err(format!(
            "refusing to bind '{t}' with --allow-remote / non-loopback without an auth token; pass --auth-token <TOKEN>, set IMP_UI_TOKEN / IMP_UI_AUTH_TOKEN, set [ui].auth_token in config, or pass --no-auth / set [ui].allow_unauthenticated = true"
        ));
    }
    if let Some(d) = cfg.frontend_dir.as_ref().filter(|d| !d.is_dir()) {
        return Err(format!("frontend directory not found: {}", d.display()));
    }
    cfg.poll_ms = cfg.poll_ms.max(10);
    Ok(bind_addr)
}

fn build_update_checker(cfg: &ServerConfig) -> Option<Arc<dyn UpstreamUpdateChecker>> {
    if let Some(h) = cfg.update_checker.as_ref() {
        Some(Arc::clone(&h.0))
    } else {
        PipelineUpdateChecker::from_config(&cfg.upgrade)
            .map(|c| Arc::new(c) as Arc<dyn UpstreamUpdateChecker>)
    }
}

struct UpdatePollerCtx {
    checker: Arc<dyn UpstreamUpdateChecker>,
    poll_secs: u64,
    auto_apply: bool,
    defer_when_busy: bool,
    allow_remote: bool,
    upgrade_allow_remote: bool,
    port: u16,
    upd_tx: watch::Sender<UpdateStatus>,
    upgrade_logs: Arc<StdMutex<std::collections::VecDeque<String>>>,
    upgrade_events: broadcast::Sender<(String, serde_json::Value)>,
    check_lock: Arc<Mutex<()>>,
    upgrade_lock: Arc<Mutex<()>>,
    restart_target: Arc<StdMutex<Option<PathBuf>>>,
    stop: CancellationToken,
}

fn spawn_update_poller(ctx: UpdatePollerCtx) {
    let poll_every = Duration::from_secs(ctx.poll_secs.max(5));
    let active_poll_every = Duration::from_secs(5).min(poll_every);
    tokio::spawn(async move {
        let mut first = true;
        loop {
            if !first {
                let wait = if ctx.upd_tx.borrow().status == "updating" {
                    active_poll_every
                } else {
                    poll_every
                };
                tokio::select! {
                    _ = ctx.stop.cancelled() => break,
                    _ = tokio::time::sleep(wait) => {}
                }
            }
            first = false;
            if ctx.stop.is_cancelled() {
                break;
            }
            if ctx.upgrade_lock.try_lock().is_err() {
                continue;
            }
            let next = {
                let _g = ctx.check_lock.lock().await;
                crate::upgrade::normalize_update_status(
                    ctx.allow_remote,
                    ctx.upgrade_allow_remote,
                    ctx.checker.check().await,
                )
            };
            let cur = ctx.upd_tx.borrow().clone();
            if next != cur {
                let _ = ctx.upd_tx.send(next.clone());
            }
            if ctx.auto_apply && next.available && next.can_apply {
                if ctx.defer_when_busy {
                    let state_url = format!("http://127.0.0.1:{}/api/state", ctx.port);
                    if let Ok(busy) = impromptu_services::auto_update::probe_busy_live_agents(&state_url, None).await {
                        if !busy.is_empty() {
                            continue;
                        }
                    }
                }
                if let Ok(_ug) = ctx.upgrade_lock.try_lock() {
                    crate::api_ops::clear_upgrade_logs(&ctx.upgrade_logs);
                    let started_ms = now_epoch_ms();
                    ctx.upd_tx.send_modify(|s| {
                        s.status = "updating".into();
                        s.stage = Some("syncing".into());
                        s.started_at_ms = Some(started_ms);
                        s.can_apply = false;
                    });
                    let (log_tx, log_rx) = mpsc::unbounded_channel();
                    let log_task = crate::api_ops::spawn_upgrade_log_collector(
                        log_rx,
                        ctx.upgrade_events.clone(),
                        Some(ctx.upd_tx.clone()),
                        Some(Arc::clone(&ctx.upgrade_logs)),
                    );
                    let applied = ctx.checker.apply(log_tx).await;
                    let logs = log_task.await.unwrap_or_default();
                    if let Ok(ApplyOutcome::RestartRequired { exec_path }) = applied {
                        let target = exec_path.or_else(|| std::env::current_exe().ok());
                        ctx.upd_tx.send_modify(|s| {
                            s.status = "restarting".into();
                            s.stage = Some("restarting".into());
                            s.can_apply = false;
                        });
                        let _ = ctx.upgrade_events.send((
                            "upgrade_done".into(),
                            json!({ "restarting": true, "logs": logs }),
                        ));
                        crate::api_ops::execute_restart_handoff(
                            Some(&ctx.checker),
                            &ctx.restart_target,
                            &ctx.stop,
                            target,
                        )
                        .await;
                        break;
                    }
                }
            }
        }
    });
}

struct UiPluginHostHandle {
    host: Arc<impromptu_host::plugin::PluginHost>,
    bridge: Arc<crate::plugins::UiPluginBridge>,
    task: JoinHandle<()>,
}

fn spawn_ui_plugin_host(
    active: &watch::Sender<ActiveStore>,
    cfg: &ServerConfig,
    frontend_gen: &watch::Sender<u64>,
    fs_wake: &Arc<tokio::sync::Notify>,
    stop: &CancellationToken,
) -> Result<UiPluginHostHandle, String> {
    let act = active.borrow().clone();
    let mut extra_env = std::collections::BTreeMap::new();
    // Bound to the initial active store at server startup; dynamic multi-store
    // IMP_STORE_PATH rebinding on POST /api/store is deferred to a follow-up.
    extra_env.insert("IMP_STORE_PATH".into(), act.store_path.to_string_lossy().to_string());
    if let Some(ref sock) = cfg.store_socket {
        extra_env.insert(
            impromptu_store::STORE_SOCKET_ENV.into(),
            sock.to_string_lossy().into_owned(),
        );
    }
    if let Some(ref cp) = cfg.config_path {
        extra_env.insert("IMP_CONFIG_PATH".into(), cp.to_string_lossy().to_string());
    }
    if cfg.hot_reload {
        extra_env.insert("IMP_FS_HOT_RELOAD".into(), "1".into());
        let mut watch_paths = Vec::new();
        if let Some(ref fe) = cfg.frontend_dir {
            watch_paths.push(fe.to_string_lossy().into_owned());
        }
        if let Some(ref cp) = cfg.config_path {
            watch_paths.push(cp.to_string_lossy().into_owned());
        }
        for root in &cfg.plugin_roots {
            if root.exists() {
                watch_paths.push(root.to_string_lossy().into_owned());
            }
        }
        if !watch_paths.is_empty() && std::env::var_os("IMP_FS_WATCH_PATHS").is_none() {
            extra_env.insert("IMP_FS_WATCH_PATHS".into(), watch_paths.join(","));
        }
    }
    let host_cfg = impromptu_host::plugin::PluginHostConfig {
        agent_id: "ui-plugin-host".into(),
        cfg_path: cfg.config_path.clone(),
        lock_path: impromptu_services::plugin_bridge::plugin_host_lock_path(&act.store),
        extra_env,
        plugin_configs: std::collections::BTreeMap::from([(
            "tape".into(),
            serde_json::json!({ "disabled": true, "prune": false }),
        )]),
        ..Default::default()
    };
    let desired = Arc::new(crate::plugins::UiDesiredPluginSource {
        active: active.clone(),
        cfg_path: cfg.config_path.clone(),
        plugin_roots: cfg.plugin_roots.clone(),
        builtin_plugin_roots: cfg.builtin_plugin_roots.clone(),
        hot_reload: cfg.hot_reload,
        seeded_stores: std::sync::Mutex::new(std::collections::BTreeSet::new()),
    });
    let emit_sink = Arc::new(crate::plugins::UiPluginEmitSink {
        active: active.clone(),
        cfg_path: cfg.config_path.clone(),
        plugin_roots: cfg.plugin_roots.clone(),
        frontend_gen: frontend_gen.clone(),
        fs_wake: Arc::clone(fs_wake),
    });
    let bridge = Arc::new(crate::plugins::UiPluginBridge::new(
        active.clone(),
        cfg.config_path.clone(),
    ));
    let host = Arc::new(impromptu_host::plugin::PluginHost::new(
        host_cfg,
        desired,
        emit_sink,
        Some(bridge.clone()),
    ));
    host.attach_store(bridge.as_ref())?;
    let host_loop_task = host.spawn_loop(stop.clone());
    let mut active_rx = active.subscribe();
    let wake = host.wake_handle();
    let watch_stop = stop.clone();
    tokio::spawn(async move {
        let mut cur_stop: Option<CancellationToken> = None;
        let mut cur_handle: Option<JoinHandle<()>> = None;
        loop {
            if let Some(t) = cur_stop.take() {
                t.cancel();
            }
            if let Some(h) = cur_handle.take() {
                let _ = h.await;
            }
            let st = active_rx.borrow_and_update().store.clone();
            let child = watch_stop.child_token();
            if let Ok(h) = impromptu_services::plugin_bridge::spawn_plugins_table_watcher(
                &st,
                Arc::clone(&wake),
                child.clone(),
            ) {
                cur_stop = Some(child);
                cur_handle = Some(h);
            }
            tokio::select! {
                _ = watch_stop.cancelled() => break,
                res = active_rx.changed() => { if res.is_err() { break; } }
            }
        }
        if let Some(t) = cur_stop.take() {
            t.cancel();
        }
        if let Some(h) = cur_handle.take() {
            let _ = h.await;
        }
    });
    Ok(UiPluginHostHandle { host, bridge, task: host_loop_task })
}

fn spawn_trace_and_usage_workers(
    active: &watch::Sender<ActiveStore>,
    plugin_host: &Arc<impromptu_host::plugin::PluginHost>,
    trace_events: &broadcast::Sender<crate::trace_rpc::TraceEntry>,
    trace_wake: &Arc<Notify>,
    poll_ms: u64,
    stop: &CancellationToken,
) -> watch::Sender<u64> {
    let (trace_ready, _) = watch::channel(0u64);
    spawn_trace_tailer(
        active.subscribe(),
        Arc::clone(plugin_host),
        trace_events.clone(),
        Arc::clone(trace_wake),
        trace_ready.clone(),
        Duration::from_millis(poll_ms.clamp(20, 100)),
        stop.clone(),
    );
    crate::usage_backfill::spawn_usage_backfill(
        active.subscribe(),
        Arc::clone(plugin_host),
        stop.clone(),
    );
    trace_ready
}

pub(crate) fn seed_store_skills_and_blobs(
    store: &Store,
    cfg_path: Option<&std::path::Path>,
) -> Result<(), String> {
    let _ = impromptu_skills::seed_skill_paths_from_config(
        store,
        &impromptu_store::human_caller(),
        cfg_path,
    );
    let _ = impromptu_services::blobs::migrate_legacy_blobs_to_files(
        store,
        &impromptu_store::human_caller(),
    )
    .map_err(|e| eprintln!("warning: legacy blob migration skipped: {e}"));
    api_skills::seed_bundled_ui_skills(store)?;
    Ok(())
}

fn init_store_and_skills(
    cfg: &mut ServerConfig,
) -> Result<(Store, PathBuf, Arc<impromptu_store::RpcStoreOpener>), String> {
    if let Some((store, primary_path, opener)) =
        cfg.preopened.as_ref().and_then(|h| h.take_for(&cfg.store_path))
    {
        return Ok((store, primary_path, opener));
    }
    let services = AgentServices::init(AgentServicesInitOpts {
        cfg_path: cfg.config_path.clone(),
        store_override: Some(cfg.store_path.clone()),
        open_store: true,
        open_default_store: true,
        table_initializers: vec![impromptu_skills::ensure_skill_tables],
        strict_plugins: false,
        plugin_roots: cfg.plugin_roots.clone(),
        builtin_plugin_roots: cfg.builtin_plugin_roots.clone(),
        store_socket: cfg.store_socket.clone(),
        ..Default::default()
    })?;
    let store_opener = services
        .store_opener
        .unwrap_or_else(|| Arc::new(impromptu_store::RpcStoreOpener::default()));
    let store = services.store.ok_or_else(|| "AgentServices::init returned no store".to_string())?;
    seed_store_skills_and_blobs(&store, cfg.config_path.as_deref())?;
    cfg.diagnostics = AgentServices::merge_diagnostics(&cfg.diagnostics, services.diagnostics);
    let primary_path = services.store_path.unwrap_or_else(|| cfg.store_path.clone());
    Ok((store, primary_path, store_opener))
}

pub async fn start_server_with(
    mut cfg: ServerConfig,
    stop: CancellationToken,
) -> Result<ServerHandle, String> {
    let bind_addr = validate_bind_and_auth(&mut cfg)?;
    let ln = TcpListener::bind(&bind_addr).await.map_err(|e| format!("bind {bind_addr}: {e}"))?;
    let addr = ln.local_addr().map_err(|e| format!("local_addr failed: {e}"))?;
    if (cfg.allow_remote || !addr.ip().is_loopback())
        && cfg.auth_token.is_none()
        && cfg.allow_unauthenticated
    {
        eprintln!(
            "[ui] WARNING: serving remote/non-loopback UI at http://{addr} with NO authentication (--no-auth / [ui].allow_unauthenticated)"
        );
    }
    let (frontend_gen, _) = watch::channel(0u64);
    let read_cache = Arc::new(UiReadCache::new());
    read_cache.set_frontend_gen(frontend_gen.subscribe());
    cfg.caches = Some(UiCachesHook(Arc::clone(&read_cache)));
    let (store, primary_path, store_opener) = init_store_and_skills(&mut cfg)?;
    let (primary_id, mounted_vec) = mount_configured_stores(&cfg, &store, &store_opener)?;
    let (mounted, _) = watch::channel(mounted_vec);
    let (active, _) = watch::channel(ActiveStore {
        store,
        store_path: primary_path,
        store_id: primary_id,
        generation: 1,
    });
    let fs_wake = Arc::new(Notify::new());
    if let Some(ref dir) = cfg.frontend_dir {
        let iv = Duration::from_millis(cfg.poll_ms.min(75));
        spawn_frontend_watcher(
            dir.clone(),
            iv,
            frontend_gen.clone(),
            cfg.extra_widgets.clone(),
            Arc::clone(&fs_wake),
            stop.clone(),
        );
    }
    if cfg.dev == crate::upgrade::DevConfig::default() && cfg.config_path.is_some() {
        cfg.dev = crate::upgrade::ui_dev_config(cfg.config_path.as_deref())?;
    } else {
        cfg.dev.validate()?;
    }
    let (tmux_persister, tmux_persist_rx) = tmux_ui::TmuxStatePersister::new();
    let engine = Arc::new(StdMutex::new(tmux_ui::build_impromptu_engine_with_store(
        active.subscribe(),
        Some(tmux_persister.clone()),
    )));
    let tmux_persist_task = tmux_ui::spawn_tmux_state_persister(
        tmux_persist_rx,
        tmux_persister.clone(),
        active.subscribe(),
        Arc::clone(&engine),
        stop.clone(),
    );
    let dev_rebuild = Arc::new(crate::upgrade::DevRebuildState::default());
    let (tmux_stop_tx, tmux_stop_rx) = watch::channel(false);
    let stop_bridge = stop.clone();
    tokio::spawn(async move {
        stop_bridge.cancelled().await;
        let _ = tmux_stop_tx.send(true);
    });
    let seq = BOOT_SEQ.fetch_add(1, Ordering::Relaxed);
    let boot_id = format!("{}-{}-{seq}", std::process::id(), now_epoch_ms());
    let (update_status, update_status_rx) = watch::channel(crate::upgrade::normalize_update_status(
        cfg.allow_remote,
        cfg.upgrade.allow_remote,
        UpdateStatus::default(),
    ));
    let upgrade_logs = Arc::new(StdMutex::new(std::collections::VecDeque::with_capacity(64)));
    let (upgrade_events, _) = broadcast::channel(64);
    let (trace_events, _) = broadcast::channel(1024);
    let trace_wake = Arc::new(Notify::new());
    let UiPluginHostHandle {
        host: plugin_host,
        bridge: plugin_bridge,
        task: host_loop_task,
    } = spawn_ui_plugin_host(&active, &cfg, &frontend_gen, &fs_wake, &stop)?;
    let trace_ready = spawn_trace_and_usage_workers(
        &active,
        &plugin_host,
        &trace_events,
        &trace_wake,
        cfg.poll_ms,
        &stop,
    );
    let check_lock = Arc::new(Mutex::new(()));
    let upgrade_lock = Arc::new(Mutex::new(()));
    let restart_target = Arc::new(StdMutex::new(None));
    let effective_checker = build_update_checker(&cfg);
    if let (Some(checker), true) = (effective_checker.clone(), cfg.upgrade.poll_secs > 0) {
        spawn_update_poller(UpdatePollerCtx {
            checker,
            poll_secs: cfg.upgrade.poll_secs,
            auto_apply: cfg.upgrade.auto_apply,
            defer_when_busy: cfg.upgrade.defer_when_busy,
            allow_remote: cfg.allow_remote,
            upgrade_allow_remote: cfg.upgrade.allow_remote,
            port: addr.port(),
            upd_tx: update_status.clone(),
            upgrade_logs: Arc::clone(&upgrade_logs),
            upgrade_events: upgrade_events.clone(),
            check_lock: Arc::clone(&check_lock),
            upgrade_lock: Arc::clone(&upgrade_lock),
            restart_target: Arc::clone(&restart_target),
            stop: stop.clone(),
        });
    }

    let state = AppState {
        active,
        mounted,
        switch_lock: Arc::new(Mutex::new(())),
        cfg,
        frontend_gen,
        boot_id,
        stop: stop.clone(),
        engine: Arc::clone(&engine),
        tmux_persister,
        dev_rebuild,
        update_status,
        upgrade_logs,
        upgrade_events,
        trace_events,
        trace_wake,
        trace_ready,
        check_lock,
        upgrade_lock,
        effective_checker,
        restart_target: Arc::clone(&restart_target),
        plugin_host: Arc::clone(&plugin_host),
        plugin_bridge: Arc::clone(&plugin_bridge),
        presence: Arc::new(crate::api_presence::PresenceRegistry::default()),
        store_opener,
        read_cache,
    };
    let warm_state = state.clone();
    let warm_stop = stop.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = warm_stop.cancelled() => {},
            _ = warm_read_caches(&warm_state) => {},
        }
    });
    let app = api::routes()
        .route("/healthz", get(handle_healthz))
        .route("/readyz", get(handle_readyz))
        .route("/api/events", get(handle_get_events))
        .route("/api/dev/rebuild/status", get(crate::upgrade::handle_get_dev_rebuild_status))
        .route("/api/dev/rebuild", axum::routing::post(crate::upgrade::handle_post_dev_rebuild))
        .route("/api/dev/rebuild/stream", get(crate::upgrade::handle_get_dev_rebuild_stream))
        .route("/api/agents/{id}/trajectory", get(handle_get_agent_trajectory))
        .route("/components", get(handle_components_gallery))
        .route("/components.js", get(handle_components_js))
        .route("/components/{name}", get(handle_component_module_js))
        .route("/sdk/{name}", get(handle_sdk_module))
        .route("/core/{name}", get(handle_core_module_js))
        .route("/core/{module}/{name}", get(handle_core_submodule_js))
        .route("/sse_mux_worker.js", get(handle_sse_mux_worker_js))
        .route("/presets/{name}", get(handle_view_preset))
        .route("/widgets/{widget}/{name}", get(handle_widget_module_js))
        .route("/widgets.js", get(handle_widgets_js))
        .route("/widget_frame", get(handle_widget_frame))
        .fallback(handle_static_asset)
        .with_state(state.clone())
        .nest("/tmux", tmux_router(Arc::clone(&engine), tmux_stop_rx))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .merge(
            axum::Router::new()
                .route(
                    "/api/feedback",
                    axum::routing::get(crate::api_feedback::handle_get_feedback)
                        .post(crate::api_feedback::handle_post_feedback),
                )
                .route(
                    "/api/feedback/{id}/status",
                    axum::routing::post(crate::api_feedback::handle_post_feedback_status),
                )
                .with_state(state.clone())
                .layer(DefaultBodyLimit::max(12 * 1024 * 1024)),
        )
        .layer(middleware::from_fn_with_state(state.clone(), auth_middleware))
        .layer(middleware::from_fn_with_state(state, csrf_origin_middleware));
    let sc = stop.clone();
    let task = tokio::spawn(async move {
        let _keep_upd_rx = update_status_rx;
        drop(axum::serve(ln, app).with_graceful_shutdown(sc.cancelled_owned()).await);
        let _ = tmux_persist_task.await;
        let _ = host_loop_task.await;
        plugin_host.shutdown().await;
    });
    Ok(ServerHandle { addr, engine, stop, restart_target, task: Some(task) })
}

pub async fn serve_with_hot_reload(
    cfg: ServerConfig,
    watch_bin: Option<PathBuf>,
) -> Result<(), String> {
    let reexec_args = cfg.reexec_args.clone();
    let store_path = cfg.store_path.clone();
    let init = watch_bin.as_deref().and_then(read_binary_stamp);
    let handle = start_server(cfg).await?;
    let addr = handle.addr();
    let own_pid = std::process::id();
    let store_socket = std::env::var(impromptu_store::STORE_SOCKET_ENV)
        .ok()
        .and_then(|v| opt_trimmed(Some(&v)))
        .or_else(|| {
            let sock = impromptu_store::resolve_shared_store_socket_path(&store_path);
            sock.exists().then(|| sock.to_string_lossy().into_owned())
        });
    struct UiDiscoveryGuard {
        path: Option<PathBuf>,
        pid: u32,
    }
    impl Drop for UiDiscoveryGuard {
        fn drop(&mut self) {
            let Some(ref p) = self.path else { return; };
            let cur_pid = std::fs::read_to_string(p)
                .ok()
                .and_then(|s| serde_json::from_str::<crate::UiPeerDescriptor>(&s).ok())
                .map(|d| d.pid);
            if cur_pid == Some(self.pid) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let store_raw = store_path.to_string_lossy();
    let is_mem = store_path.as_os_str().is_empty()
        || impromptu_store::is_memory_target(&store_raw);
    let connect_addr = if addr.ip().is_unspecified() {
        let ip = if addr.is_ipv6() {
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        } else {
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        };
        std::net::SocketAddr::new(ip, addr.port())
    } else {
        addr
    };
    let disc_path = if !is_mem {
        let p = crate::resolve_ui_discovery_path(&store_path);
        let desc = crate::UiPeerDescriptor {
            pid: own_pid,
            url: format!("http://{connect_addr}"),
            bind: addr.ip().to_string(),
            port: addr.port(),
            store_path: crate::canonical_store_path_str(&store_path),
            store_socket,
        };
        if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(raw) = serde_json::to_vec(&desc) {
            let tmp = p.with_extension(format!("tmp.{own_pid}"));
            #[cfg(unix)]
            let write_res = {
                use std::os::unix::fs::OpenOptionsExt;
                std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&tmp)
                    .and_then(|mut f| std::io::Write::write_all(&mut f, &raw))
            };
            #[cfg(not(unix))]
            let write_res = std::fs::write(&tmp, &raw);
            if write_res.is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        }
        Some(p)
    } else {
        None
    };
    let discovery_guard = UiDiscoveryGuard { path: disc_path, pid: own_pid };
    println!("store-ui listening on http://{addr}");
    let stop = handle.stop.clone();
    impromptu_host::process::arm_parent_death_signal(&stop);
    let stop_wait = handle.stop.clone();
    let wb = async {
        match watch_bin.as_deref() {
            Some(p) => wait_for_binary_update(p, init, Duration::from_millis(150), stop).await,
            None => std::future::pending().await,
        }
    };
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let sig = async {
        #[cfg(unix)]
        if let Some(ref mut t) = sigterm {
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = t.recv() => {} }
            return;
        }
        let _ = tokio::signal::ctrl_c().await;
    };
    let mut updated = tokio::select! {
        _ = sig => None,
        u = wb => u,
        _ = stop_wait.cancelled() => handle.take_restart_target(),
    };
    handle.shutdown().await;
    #[cfg(unix)]
    if updated.is_some() {
        // If SIGTERM arrived during shutdown (e.g. `systemctl restart` racing `watch_bin`),
        // exit cleanly instead of `exec()`ing and dropping the buffered SIGTERM.
        if let Some(ref mut t) = sigterm {
            tokio::task::yield_now().await;
            tokio::select! {
                biased;
                Some(()) = t.recv() => updated = None,
                _ = std::future::ready(()) => {}
            }
        }
    }
    drop(discovery_guard);
    #[cfg(unix)]
    if let Some(bin) = updated {
        use std::os::unix::process::CommandExt;
        eprintln!("store-ui detected updated binary at {}; restarting...", bin.display());
        let mut cmd = std::process::Command::new(&bin);
        if let Some(args) = reexec_args {
            cmd.args(args);
        } else {
            cmd.args(std::env::args_os().skip(1));
        }
        let err = cmd.exec();
        return Err(format!("failed to exec {}: {err}", bin.display()));
    }
    Ok(())
}

async fn warm_read_caches(state: &AppState) {
    let cur_gen = *state.frontend_gen.borrow();
    let cfg = state.cfg.clone();
    let act = state.active.borrow().clone();
    let cache = Arc::clone(&state.read_cache);

    let cfg_obs = cfg.clone();
    let act_obs = act.clone();
    let cache_obs = Arc::clone(&cache);
    let obs_fut = blocking(move || {
        let now = now_epoch_ms();
        let bg_store =
            cache_obs.background_store(&cfg_obs, &act_obs.store, &act_obs.store_path);
        if crate::api_observatory::get_or_refresh_observatory_snapshot(
            &cfg_obs,
            &bg_store,
            &act_obs.store_path,
            None,
            now,
        )
        .is_err()
        {
            cache_obs.drop_background_store(&act_obs.store_path);
        }
        let mounted = crate::multistore::MountedStore {
            store_id: act_obs.store_id.clone(),
            store: bg_store,
            store_path: act_obs.store_path.clone(),
            is_primary: true,
        };
        if crate::api_observatory::collect_quota_history_bytes_swr(
            &cfg_obs,
            &mounted,
            &crate::api_observatory::OwnedQuotaHistoryParams::default_24h(),
            now,
        )
        .is_err()
        {
            cache_obs.drop_background_store(&act_obs.store_path);
        }
        Ok(())
    });

    let cfg_cat = cfg.clone();
    let act_cat = act.clone();
    let cat_fut = blocking(move || {
        let _ = crate::services::get_or_refresh_catalog(&cfg_cat, &act_cat.store, &act_cat.store_path);
        Ok(())
    });

    let cfg_bun = cfg;
    let act_bun = act.clone();
    let cache_bun = Arc::clone(&cache);
    let bundles_fut = blocking(move || {
        let _ = get_or_build_js_bundle(&cache_bun.components_js, cur_gen, || {
            tmux_ui::combined_components_js(cfg_bun.frontend_dir.as_deref())
        });
        let disabled = crate::plugins::disabled_plugin_names_or_warn(
            &act_bun.store,
            cfg_bun.config_path.as_deref(),
        );
        let disabled_key: Vec<String> = disabled.iter().cloned().collect();
        let _ = get_or_build_widgets_js_bundle(
            &cache_bun.widgets_js,
            cur_gen,
            &disabled_key,
            || {
                tmux_ui::combined_widgets_js_filtered(
                    cfg_bun.frontend_dir.as_deref(),
                    &cfg_bun.extra_widgets,
                    &disabled,
                )
            },
        );
        Ok(())
    });

    let _ = tokio::join!(obs_fut, cat_fut, bundles_fut);
    cache.mark_prewarmed(&act.store_path);
}

fn compute_bundle_etag(body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("\"{}\"", hex::encode(&Sha256::digest(body)[..12]))
}

fn if_none_match_hit(headers: &HeaderMap, etag: &str) -> bool {
    let Some(raw) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let want = etag.trim();
    raw.split(',').any(|part| {
        let p = part.trim();
        p == "*" || p == want || p.strip_prefix("W/").is_some_and(|w| w.trim() == want)
    })
}

fn get_or_build_js_bundle(
    slot: &std::sync::RwLock<Option<BundleCacheEntry>>,
    cur_gen: u64,
    build: impl FnOnce() -> String,
) -> BundleCacheEntry {
    if let Some(entry) = rw_read(slot).as_ref().filter(|e| e.frontend_gen == cur_gen).cloned() {
        return entry;
    }
    let body = axum::body::Bytes::from(build().into_bytes());
    let etag = compute_bundle_etag(&body);
    let entry = BundleCacheEntry { frontend_gen: cur_gen, body, etag };
    *rw_write(slot) = Some(entry.clone());
    entry
}

fn get_or_build_widgets_js_bundle(
    slot: &std::sync::RwLock<Option<(Vec<String>, BundleCacheEntry)>>,
    cur_gen: u64,
    disabled_key: &[String],
    build: impl FnOnce() -> String,
) -> BundleCacheEntry {
    if let Some((_, entry)) = rw_read(slot)
        .as_ref()
        .filter(|(k, e)| e.frontend_gen == cur_gen && k.as_slice() == disabled_key)
        .cloned()
    {
        return entry;
    }
    let body = axum::body::Bytes::from(build().into_bytes());
    let etag = compute_bundle_etag(&body);
    let entry = BundleCacheEntry { frontend_gen: cur_gen, body, etag };
    *rw_write(slot) = Some((disabled_key.to_vec(), entry.clone()));
    entry
}

fn js_bundle_response(headers: &HeaderMap, entry: BundleCacheEntry) -> Response {
    js_bundle_response_cc(headers, entry, "no-cache")
}

fn js_bundle_response_cc(
    headers: &HeaderMap,
    entry: BundleCacheEntry,
    cache_control: &'static str,
) -> Response {
    let etag_hdr = HeaderValue::from_str(&entry.etag).unwrap_or_else(|_| HeaderValue::from_static("\"0\""));
    let cc_hdr = HeaderValue::from_static(cache_control);
    if if_none_match_hit(headers, &entry.etag) {
        return (
            StatusCode::NOT_MODIFIED,
            [(header::CACHE_CONTROL, cc_hdr), (header::ETAG, etag_hdr)],
            Body::empty(),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("application/javascript; charset=utf-8")),
            (header::CACHE_CONTROL, cc_hdr),
            (header::ETAG, etag_hdr),
        ],
        entry.body,
    )
        .into_response()
}

async fn handle_components_gallery() -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        tmux_ui::components_gallery_html(),
    )
        .into_response()
}

async fn handle_components_js(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let cur_gen = *s.frontend_gen.borrow();
    let entry = get_or_build_js_bundle(&s.read_cache.components_js, cur_gen, || {
        tmux_ui::combined_components_js(s.cfg.frontend_dir.as_deref())
    });
    js_bundle_response(&headers, entry)
}

fn esm_js_response(
    s: &AppState,
    headers: &HeaderMap,
    cache_key: &str,
    not_found_msg: impl FnOnce() -> String,
    build: impl FnOnce() -> Option<String>,
) -> Result<Response, ApiErr> {
    let cur_gen = *s.frontend_gen.borrow();
    let cc = if s.cfg.hot_reload { "no-cache" } else { "private, max-age=60" };
    if let Some(entry) = rw_read(&s.read_cache.esm_modules)
        .get(cache_key)
        .filter(|e| e.frontend_gen == cur_gen)
        .cloned()
    {
        return Ok(js_bundle_response_cc(headers, entry, cc));
    }
    let body_str = build().ok_or_else(|| ApiErr::not_found(not_found_msg()))?;
    let body = axum::body::Bytes::from(body_str.into_bytes());
    let etag = compute_bundle_etag(&body);
    let entry = BundleCacheEntry { frontend_gen: cur_gen, body, etag };
    rw_write(&s.read_cache.esm_modules).insert(cache_key.to_string(), entry.clone());
    Ok(js_bundle_response_cc(headers, entry, cc))
}

async fn handle_component_module_js(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Result<Response, ApiErr> {
    esm_js_response(
        &s,
        &headers,
        &format!("comp:{name}"),
        || format!("unknown component module: {name}"),
        || tmux_ui::component_module_js(s.cfg.frontend_dir.as_deref(), &name),
    )
}

async fn handle_sdk_module(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Result<Response, ApiErr> {
    if name == "tokens.css" {
        let (ct, cc, body) =
            read_asset(s.cfg.frontend_dir.as_deref(), "/tokens.css", &s.cfg.extra_widgets)
                .ok_or_else(|| ApiErr::not_found("tokens.css not found"))?;
        return Ok((
            [(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, cc)],
            Body::from(body.into_owned()),
        )
            .into_response());
    }
    esm_js_response(
        &s,
        &headers,
        &format!("sdk:{name}"),
        || format!("unknown sdk module: {name}"),
        || tmux_ui::sdk_module_js(s.cfg.frontend_dir.as_deref(), &name),
    )
}

async fn handle_core_module_js(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Result<Response, ApiErr> {
    esm_js_response(
        &s,
        &headers,
        &format!("core:{name}"),
        || format!("unknown core module: {name}"),
        || tmux_ui::core_module_js(s.cfg.frontend_dir.as_deref(), &name),
    )
}

async fn handle_core_submodule_js(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath((module, name)): AxumPath<(String, String)>,
) -> Result<Response, ApiErr> {
    esm_js_response(
        &s,
        &headers,
        &format!("core:{module}/{name}"),
        || format!("unknown core module: {module}/{name}"),
        || tmux_ui::core_submodule_js(s.cfg.frontend_dir.as_deref(), &module, &name),
    )
}

async fn handle_sse_mux_worker_js(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    esm_js_response(
        &s,
        &headers,
        "core:sse_mux/worker.js",
        || "missing sse_mux worker.js".into(),
        || tmux_ui::core_submodule_js(s.cfg.frontend_dir.as_deref(), "sse_mux", "worker.js"),
    )
}

async fn handle_view_preset(
    AxumPath(name): AxumPath<String>,
) -> Result<Response, ApiErr> {
    let raw = crate::surface_verify::builtin_view_preset(&name)
        .ok_or_else(|| ApiErr::not_found(format!("unknown view preset: {name}")))?;
    crate::surface_verify::verify_view_spec_json(raw, false)
        .map_err(|diags| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("invalid builtin preset {name}: {diags:?}")))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        raw,
    )
        .into_response())
}

async fn handle_widget_module_js(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath((widget, name)): AxumPath<(String, String)>,
) -> Result<Response, ApiErr> {
    esm_js_response(
        &s,
        &headers,
        &format!("widget:{widget}/{name}"),
        || format!("unknown widget module: {widget}/{name}"),
        || tmux_ui::widget_module_js(s.cfg.frontend_dir.as_deref(), &widget, &name),
    )
}

async fn handle_widgets_js(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let cur_gen = *s.frontend_gen.borrow();
    let act = s.active.borrow().clone();
    let cfg = s.cfg.clone();
    let cache = Arc::clone(&s.read_cache);
    let entry = blocking(move || {
        let disabled =
            crate::plugins::disabled_plugin_names_or_warn(&act.store, cfg.config_path.as_deref());
        let disabled_key: Vec<String> = disabled.iter().cloned().collect();
        Ok(get_or_build_widgets_js_bundle(
            &cache.widgets_js,
            cur_gen,
            &disabled_key,
            || {
                tmux_ui::combined_widgets_js_filtered(
                    cfg.frontend_dir.as_deref(),
                    &cfg.extra_widgets,
                    &disabled,
                )
            },
        ))
    })
    .await?;
    Ok(js_bundle_response(&headers, entry))
}

const SW_VERSION_PLACEHOLDER: &str = "__IMP_UI_VERSION__";
const READYZ_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

fn cached_ui_version(s: &AppState) -> String {
    let gen = *s.frontend_gen.borrow();
    if let Some((cached_gen, ver)) = crate::services::rw_read(&s.read_cache.ui_version).as_ref() {
        if *cached_gen == gen {
            return ver.clone();
        }
    }
    let ver = crate::hot_reload::compute_ui_version(
        s.cfg.frontend_dir.as_deref(),
        None,
        &s.cfg.extra_widgets,
    );
    *crate::services::rw_write(&s.read_cache.ui_version) = Some((gen, ver.clone()));
    ver
}

fn probe_json_response(
    status: StatusCode,
    ok: bool,
    store_ok: bool,
    boot_id: &str,
    ui_version: &str,
) -> Response {
    let body = serde_json::json!({
        "ok": ok,
        "store_ok": store_ok,
        "boot_id": boot_id,
        "ui_version": ui_version,
    });
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body.to_string(),
    )
        .into_response()
}

/// Unauthenticated O(1) process liveness probe (`GET /healthz`).
async fn handle_healthz(State(s): State<AppState>) -> Response {
    let ok = !s.stop.is_cancelled();
    let status = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    let ui_version = cached_ui_version(&s);
    probe_json_response(status, ok, ok, &s.boot_id, &ui_version)
}

/// Check whether the Store responds to an O(1) `head_seq()` probe within `READYZ_PROBE_TIMEOUT`.
async fn probe_store_ready(store: Store) -> bool {
    tokio::time::timeout(
        READYZ_PROBE_TIMEOUT,
        tokio::task::spawn_blocking(move || store.head_seq().is_ok()),
    )
    .await
    .ok()
    .and_then(|res| res.ok())
    .unwrap_or(false)
}

/// Unauthenticated O(1) readiness probe (`GET /readyz`) checking Store `head_seq()`.
async fn handle_readyz(State(s): State<AppState>) -> Response {
    let alive = !s.stop.is_cancelled();
    let store = s.active.borrow().store.clone();
    let store_ok = if alive { probe_store_ready(store).await } else { false };
    let ok = alive && store_ok;
    let status = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    let ui_version = cached_ui_version(&s);
    probe_json_response(status, ok, store_ok, &s.boot_id, &ui_version)
}

async fn handle_static_asset(
    State(s): State<AppState>,
    m: Method,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiErr> {
    let (ct, cc, body) = if matches!(uri.path(), "/" | "/index.html") {
        let ver = cached_ui_version(&s);
        crate::hot_reload::read_index_asset(s.cfg.frontend_dir.as_deref(), &ver)
    } else {
        read_asset(s.cfg.frontend_dir.as_deref(), uri.path(), &s.cfg.extra_widgets)
            .ok_or_else(|| ApiErr::not_found("not found"))?
    };
    if !matches!(m, Method::GET | Method::HEAD) {
        return Err(ApiErr(StatusCode::METHOD_NOT_ALLOWED, "method not allowed".into()));
    }
    let payload = if uri.path() == "/sw.js" {
        let ver = cached_ui_version(&s);
        match std::str::from_utf8(body.as_ref()) {
            Ok(text) if text.contains(SW_VERSION_PLACEHOLDER) => {
                text.replace(SW_VERSION_PLACEHOLDER, &ver).into_bytes()
            }
            _ => body.into_owned(),
        }
    } else {
        body.into_owned()
    };
    let mut resp = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, cc)],
        Body::from(payload),
    )
        .into_response();
    if uri.path() == "/sw.js" {
        resp.headers_mut().insert("service-worker-allowed", HeaderValue::from_static("/"));
    }
    Ok(resp)
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    use impromptu_store::{
        CommitError, CommitOp, CommitResult, Handle, MemoryBackend, Precondition, StoreBackend,
        StoreRead, StoreReadResult, StoreSubscription, TableSchema,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ToggleBackend {
        inner: MemoryBackend,
        fail: Arc<AtomicBool>,
    }

    impl StoreBackend for ToggleBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(preconditions, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if self.fail.load(Ordering::SeqCst) {
                return Err("simulated internal sqlite fault: /secret/db/path.db".into());
            }
            self.inner.read(req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    #[tokio::test]
    async fn readyz_probe_reflects_store_health_and_omits_errors() {
        let fail = Arc::new(AtomicBool::new(false));
        let store = Store::from_backend(Arc::new(ToggleBackend {
            inner: MemoryBackend::new(),
            fail: Arc::clone(&fail),
        }));
        assert!(probe_store_ready(store.clone()).await);

        fail.store(true, Ordering::SeqCst);
        assert!(!probe_store_ready(store.clone()).await);

        let resp = probe_json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            false,
            false,
            "boot-1",
            "0123456789abcdef",
        );
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            resp.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(!text.contains("sqlite") && !text.contains("secret"));
        let v: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(v.as_object().unwrap().len(), 4);
        assert_eq!(v["ok"], false);
        assert_eq!(v["store_ok"], false);

        fail.store(false, Ordering::SeqCst);
        assert!(probe_store_ready(store).await);
    }
}
