//! Loopback-first async HTTP + SSE server over [`impromptu_store::Store`] built on `axum`.

use crate::auth::{
    auth_middleware, authority_host, cors_middleware, csrf_origin_middleware,
    trusted_proxy_middleware,
};
use crate::hot_reload::{
    read_binary_stamp, spawn_ui_watcher, wait_for_binary_update, UiWatchScope,
};
use crate::multistore::{mount_configured_stores, MountedStore};
use crate::services::{UiCachesHook, UiReadCache};
use crate::sse::{handle_get_agent_trajectory, handle_get_events, spawn_trace_tailer};
use crate::trace_rpc::TraceEntry;
use crate::{
    api, api_skills, read_asset,
    upgrade::{ApplyOutcome, PipelineUpdateChecker, UpdateStatus, UpstreamUpdateChecker},
    AgentServices, AgentServicesInitOpts, ServerConfig,
};
use axum::extract::{DefaultBodyLimit, OriginalUri, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{uri::Authority, HeaderMap, Method, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::{body::Body, routing::get, Json};
use impromptu_core::config::{is_loopback_host, opt_trimmed, strip_brackets};
use impromptu_store::{
    epoch_now_ms as now_epoch_ms, validate_non_empty, CommitError, Store, StoreError,
};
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
    pub(crate) listen_port: u16,
    pub(crate) frontend_gen: watch::Sender<u64>,
    pub(crate) boot_id: String,
    pub(crate) boot_warm: watch::Sender<bool>,
    pub(crate) instance_id: String,
    pub(crate) auth_dir: Option<PathBuf>,
    pub(crate) device_auth: Option<Arc<crate::device_auth::DeviceAuthStore>>,
    pub(crate) stop: CancellationToken,
    pub(crate) dev_rebuild: Arc<crate::upgrade::DevRebuildState>,
    pub(crate) update_status: watch::Sender<UpdateStatus>,
    pub(crate) upgrade_logs: Arc<StdMutex<std::collections::VecDeque<String>>>,
    pub(crate) upgrade_events: broadcast::Sender<(String, serde_json::Value)>,
    pub(crate) trace_events: broadcast::Sender<TraceEntry>,
    pub(crate) trace_wake: Arc<Notify>,
    pub(crate) trace_ready: watch::Sender<u64>,
    pub(crate) check_lock: Arc<Mutex<()>>,
    pub(crate) upgrade_lock: Arc<Mutex<()>>,
    pub(crate) models_refresh_lock: Arc<Mutex<()>>,
    pub(crate) effective_checker: Option<Arc<dyn UpstreamUpdateChecker>>,
    pub(crate) restart_target: Arc<StdMutex<Option<PathBuf>>>,
    pub(crate) plugin_host: Arc<impromptu_services::plugin_host::PluginHost>,
    pub(crate) plugin_bridge: Arc<crate::plugins::UiPluginBridge>,
    pub(crate) presence: Arc<crate::api_presence::PresenceRegistry>,
    pub(crate) frames: Arc<crate::frame::FrameRegistry>,
    pub(crate) ui_drive: Arc<crate::api_ui_drive::UiDriveHub>,
    pub(crate) store_opener: Arc<impromptu_store::RpcStoreOpener>,
    pub(crate) read_cache: Arc<UiReadCache>,
    pub(crate) rev_hub: Arc<crate::rev_table::DomainRevHub>,
    pub(crate) settings_state: Arc<crate::api_settings::SettingsRuntimeState>,
    pub(crate) transcribe: Arc<impromptu_speech2text::Speech2TextService>,
    pub(crate) agents: Arc<crate::agents_rpc::AgentsHostState>,
    pub(crate) setup_auth: Arc<impromptu_services::plugin_setup::SetupAuthManager>,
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
            CommitError::PreconditionFailed(_) | CommitError::IdempotencyConflict(_) => {
                StatusCode::CONFLICT
            }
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
        json_ok(
            self.0,
            json!({ "ok": false, "error": impromptu_store::redact_uri_passwords_in_text(&self.1) }),
        )
    }
}

pub(crate) fn json_ok(s: StatusCode, v: impl serde::Serialize) -> Response {
    (s, [(header::CACHE_CONTROL, "no-store")], Json(v)).into_response()
}
pub(crate) fn parse_u64(label: &str, raw: &str) -> Result<u64, ApiErr> {
    raw.parse()
        .map_err(|_| ApiErr::bad(format!("invalid {label} '{raw}'")))
}
pub(crate) fn req_str(field: &str, raw: &str) -> Result<String, ApiErr> {
    validate_non_empty(field, raw)
        .map(str::to_string)
        .map_err(ApiErr::bad)
}
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ApiErr> + Send + 'static,
) -> Result<T, ApiErr> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("worker: {e}"))?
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

#[derive(Clone)]
struct ServerStores {
    active: watch::Receiver<ActiveStore>,
    mounted: watch::Receiver<Vec<MountedStore>>,
    read_cache: Arc<UiReadCache>,
}

impl ServerStores {
    /// Cancels reconnect backoff on every UI-held store so shutdown fails fast when a shared Store
    /// daemon exits concurrently, while leaving live connections usable.
    fn cancel_reconnects(&self) {
        self.active.borrow().store.cancel_reconnect();
        for m in self.mounted.borrow().iter() {
            m.store.cancel_reconnect();
        }
        self.read_cache.cancel_background_store_reconnects();
    }
}

pub struct ServerHandle {
    addr: SocketAddr,
    ui_drive: Arc<crate::api_ui_drive::UiDriveHub>,
    frames: Arc<crate::frame::FrameRegistry>,
    plugin_versions: crate::upgrade::PluginVersionRegistry,
    stop: CancellationToken,
    stores: ServerStores,
    restart_target: Arc<StdMutex<Option<PathBuf>>>,
    task: Option<JoinHandle<()>>,
}
impl ServerHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
    pub fn frame_registry(&self) -> &crate::frame::FrameRegistry {
        &self.frames
    }
    pub fn plugin_versions(&self) -> &crate::upgrade::PluginVersionRegistry {
        &self.plugin_versions
    }
    pub fn mint_turn_token(
        &self,
        spec: crate::api_ui_drive::TurnTokenSpec,
    ) -> Result<String, String> {
        self.ui_drive.mint_turn_token(spec)
    }
    pub fn register_turn_token(
        &self,
        token: &str,
        spec: crate::api_ui_drive::TurnTokenSpec,
    ) -> Result<(), String> {
        self.ui_drive.register_turn_token(token, spec)
    }
    pub fn revoke_turn_token(&self, token: &str) -> bool {
        self.ui_drive.revoke_turn_token(token)
    }
    pub fn mark_turn_tainted(&self, turn_id: &str) -> bool {
        self.ui_drive.mark_turn_tainted(turn_id)
    }
    pub fn is_turn_tainted(&self, turn_id: &str) -> bool {
        self.ui_drive.is_turn_tainted(turn_id)
    }
    pub fn set_surface_tainted(&self, tab_id: &str, tainted: bool) -> bool {
        self.ui_drive.set_surface_tainted(tab_id, tainted)
    }
    pub fn pending_ui_drive_calls(&self) -> usize {
        self.ui_drive.pending_count()
    }
    pub fn live_ui_tabs(&self) -> Vec<crate::api_ui_drive::UiTabInfo> {
        self.ui_drive.list_live_tabs()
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
        self.stores.cancel_reconnects();
        self.stop.cancel();
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
    }
}
impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stores.cancel_reconnects();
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
        return Err(format!(
            "refusing non-loopback bind '{t}' without --allow-remote"
        ));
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
    if cfg.allow_unauthenticated && cfg.device_auth {
        return Err(
            "conflicting [ui].device_auth and --no-auth / [ui].allow_unauthenticated; disable device_auth or omit --no-auth"
                .into(),
        );
    }
    if (cfg.allow_remote || non_loopback)
        && cfg.auth_token.is_none()
        && !cfg.device_auth
        && !cfg.allow_unauthenticated
    {
        return Err(format!(
            "refusing to bind '{t}' with --allow-remote / non-loopback without an auth token or device_auth; pass --auth-token <TOKEN>, set IMP_UI_TOKEN / IMP_UI_AUTH_TOKEN, set [ui].auth_token or [ui].device_auth = true in config, or pass --no-auth / set [ui].allow_unauthenticated = true"
        ));
    }
    if let Some(d) = cfg.frontend_dir.as_ref().filter(|d| !d.is_dir()) {
        return Err(format!("frontend directory not found: {}", d.display()));
    }
    cfg.base_path = crate::settings::normalize_base_path(&cfg.base_path)?;
    if let Some(ref raw_name) = cfg.instance_name {
        cfg.instance_name = Some(crate::settings::validate_instance_name(raw_name)?);
    }
    if let Some(ref raw_url) = cfg.public_url {
        cfg.public_url = Some(crate::settings::validate_public_url(raw_url)?);
    }
    cfg.funnel_allow_paths =
        crate::tailscale::normalize_funnel_allow_paths(&cfg.funnel_allow_paths, &cfg.base_path)?;
    cfg.cors_origins = crate::settings::normalize_cors_origins(&cfg.cors_origins)?;
    if let Some(ref raw_auth_dir) = cfg.auth_dir {
        let clean = crate::settings::validate_auth_dir_path(raw_auth_dir)?;
        let store_paths = std::iter::once(cfg.store_path.as_path())
            .chain(cfg.stores.iter().map(|(_, p)| p.as_path()));
        crate::auth::validate_auth_dir_outside_stores(&clean, store_paths)?;
        cfg.auth_dir = Some(clean);
    } else if cfg.allow_remote
        || non_loopback
        || cfg.auth_token.is_some()
        || cfg.device_auth
        || !cfg.trusted_proxies.is_empty()
    {
        let default_dir = crate::settings::default_auth_dir();
        let store_paths = std::iter::once(cfg.store_path.as_path())
            .chain(cfg.stores.iter().map(|(_, p)| p.as_path()));
        crate::auth::validate_auth_dir_outside_stores(&default_dir, store_paths)?;
    }
    cfg.poll_ms = cfg.poll_ms.max(10);
    Ok(bind_addr)
}

/// Initializes the persistent `0700` `auth_dir` and `0600` `instance_id` outside every mounted
/// store parent directory tree.
///
/// Explicit `[ui].auth_dir` values, as well as any remote, non-loopback, token-authenticated,
/// device-auth-enabled, or trusted-proxy server, fail closed unconditionally on containment
/// conflicts. Strictly for unauthenticated loopback servers where `[ui].auth_dir` is unset and the
/// implicit XDG default happens to sit beneath a mounted `store.db`'s parent directory (e.g.
/// single-tempdir scratch harnesses), this refuses to create or write inside the store tree
/// (`auth_dir = None`) and mints an ephemeral in-memory `instance_id` with a warning.
fn init_auth_dir_and_instance_id(
    cfg: &ServerConfig,
    bind_ip: IpAddr,
    primary_path: &std::path::Path,
    mounted: &[MountedStore],
) -> Result<(Option<PathBuf>, String), String> {
    let mut store_paths: Vec<&std::path::Path> = Vec::with_capacity(mounted.len() + 2);
    store_paths.push(cfg.store_path.as_path());
    store_paths.push(primary_path);
    for m in mounted {
        store_paths.push(m.store_path.as_path());
    }
    if let Some(ref explicit_dir) = cfg.auth_dir {
        let (dir, id) = crate::auth::ensure_auth_dir_and_instance_id(explicit_dir, &store_paths)?;
        return Ok((Some(dir), id));
    }
    let default_dir = crate::settings::default_auth_dir();
    let require_persistent = cfg.allow_remote
        || !bind_ip.is_loopback()
        || cfg.auth_token.is_some()
        || cfg.device_auth
        || !cfg.trusted_proxies.is_empty();
    match crate::auth::check_auth_dir_outside_stores(&default_dir, store_paths.iter().copied()) {
        Ok(canon_dir) => {
            let (dir, id) =
                crate::auth::ensure_auth_dir_and_instance_id(&canon_dir, &store_paths)?;
            Ok((Some(dir), id))
        }
        Err(crate::auth::AuthDirError::InsideStore(msg)) if !require_persistent => {
            // Avoid panicking on EPIPE when a scratch harness closes the child's piped stderr.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "[ui] WARNING: {msg}; refusing to persist auth state inside store tree (using ephemeral in-memory instance_id; set [ui].auth_dir outside the store tree or move store.db into a subdirectory)"
            );
            Ok((None, crate::auth::mint_instance_id()?))
        }
        Err(err) => Err(err.into_message()),
    }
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
    base_path: String,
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
                    let state_url =
                        format!("http://127.0.0.1:{}{}/api/state", ctx.port, ctx.base_path);
                    if let Ok(busy) =
                        impromptu_services::auto_update::probe_busy_live_agents(&state_url, None)
                            .await
                    {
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
    host: Arc<impromptu_services::plugin_host::PluginHost>,
    bridge: Arc<crate::plugins::UiPluginBridge>,
    agents: Arc<crate::agents_rpc::AgentsHostState>,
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
    extra_env.insert(
        "IMP_STORE_PATH".into(),
        act.store_path.to_string_lossy().to_string(),
    );
    if let Some(ref sock) = cfg.store_socket {
        extra_env.insert(
            impromptu_store::STORE_SOCKET_ENV.into(),
            sock.to_string_lossy().into_owned(),
        );
    }
    if let Some(ref cp) = cfg.config_path {
        extra_env.insert("IMP_CONFIG_PATH".into(), cp.to_string_lossy().to_string());
    }
    let user_overlay_path = crate::api_settings::resolve_settings_paths(cfg)
        .user_path
        .filter(|up| cfg.config_path.as_ref() != Some(up));
    if cfg.hot_reload {
        extra_env.insert("IMP_FS_HOT_RELOAD".into(), "1".into());
        let mut watch_paths = Vec::new();
        if let Some(ref root) = cfg.ui_assets_root {
            if root.exists() {
                watch_paths.push(root.to_string_lossy().into_owned());
            }
        } else if let Some(ref fe) = cfg.frontend_dir {
            watch_paths.push(fe.to_string_lossy().into_owned());
        }
        if let Some(ref cp) = cfg.config_path {
            watch_paths.push(cp.to_string_lossy().into_owned());
        }
        if let Some(ref up) = user_overlay_path {
            watch_paths.push(up.to_string_lossy().into_owned());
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
    let host_cfg = impromptu_services::plugin_host::PluginHostConfig {
        agent_id: "ui-plugin-host".into(),
        principal: Some(impromptu_store::human_caller().principal),
        cfg_path: cfg.config_path.clone(),
        user_cfg_path: user_overlay_path,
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
    let host = Arc::new(impromptu_services::plugin_host::PluginHost::new(
        host_cfg,
        desired,
        emit_sink,
        Some(bridge.clone()),
    ));
    host.attach_store(bridge.as_ref())?;
    let setup_rt = match &cfg.plugin_setup {
        Some(custom) => {
            let mut rt = (*custom.0).clone();
            if rt.inbox_store.is_none() {
                rt.inbox_store = Some(Arc::new(act.store.clone()));
            }
            rt
        }
        None => impromptu_services::plugin_host::PluginHostSetup::system(
            Arc::new(impromptu_services::secrets::SecretStore::default_host()),
            Some(Arc::new(act.store.clone())),
        ),
    };
    host.attach_setup(setup_rt);
    if let Some(ref versions) = cfg.plugin_versions {
        host.attach_versions(versions.0.clone());
    }
    let agents = crate::agents_rpc::AgentsHostState::attach(&host, Arc::new(act.store.clone()));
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
    Ok(UiPluginHostHandle {
        host,
        bridge,
        agents,
        task: host_loop_task,
    })
}

fn spawn_trace_and_usage_workers(
    active: &watch::Sender<ActiveStore>,
    plugin_host: &Arc<impromptu_services::plugin_host::PluginHost>,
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
    let _ = impromptu_swarm::consolidate_main_channel(store)
        .map_err(|e| eprintln!("warning: main channel consolidation skipped: {e}"));
    api_skills::seed_bundled_ui_skills(store)?;
    let _ = impromptu_swarm::ensure_read_marker_table(store);
    let _ = impromptu_models::ensure_model_tables(store);
    let _ = impromptu_telemetry::ensure_usage_events_tables(store);
    Ok(())
}

fn init_store_and_skills(
    cfg: &mut ServerConfig,
) -> Result<(Store, PathBuf, Arc<impromptu_store::RpcStoreOpener>), String> {
    if let Some((store, primary_path, opener)) = cfg
        .preopened
        .as_ref()
        .and_then(|h| h.take_for(&cfg.store_path))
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
    let store = services
        .store
        .ok_or_else(|| "AgentServices::init returned no store".to_string())?;
    if let Err(e) = crate::plugins::sync_plugin_channels_to_store(
        &store,
        cfg.config_path.as_deref(),
        &cfg.plugin_roots,
        &cfg.builtin_plugin_roots,
    ) {
        eprintln!("warning: plugin channel sync skipped: {e}");
    }
    seed_store_skills_and_blobs(&store, cfg.config_path.as_deref())?;
    cfg.diagnostics = crate::config::redact_diagnostics(AgentServices::merge_diagnostics(
        &cfg.diagnostics,
        services.diagnostics,
    ));
    let primary_path = services
        .store_path
        .unwrap_or_else(|| cfg.store_path.clone());
    Ok((store, primary_path, store_opener))
}

pub async fn start_server_with(
    mut cfg: ServerConfig,
    stop: CancellationToken,
) -> Result<ServerHandle, String> {
    let bind_addr = validate_bind_and_auth(&mut cfg)?;
    let ln = TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| format!("bind {bind_addr}: {e}"))?;
    let addr = ln
        .local_addr()
        .map_err(|e| format!("local_addr failed: {e}"))?;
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
    if cfg.ui_assets_root.is_some() {
        let init_ver = crate::hot_reload::compute_ui_build_fingerprint(&cfg).ui_build_id;
        *crate::services::rw_write(&read_cache.ui_version) = Some((0, init_ver));
    }
    cfg.caches = Some(UiCachesHook(Arc::clone(&read_cache)));
    let (store, primary_path, store_opener) = init_store_and_skills(&mut cfg)?;
    if let Err(e) = crate::plugins::sync_plugin_channels_to_store(
        &store,
        cfg.config_path.as_deref(),
        &cfg.plugin_roots,
        &cfg.builtin_plugin_roots,
    ) {
        eprintln!("warning: startup plugin channel sync skipped: {e}");
    }
    let (primary_id, mut mounted_vec) = mount_configured_stores(&cfg, &store, &store_opener)?;
    let _ = impromptu_tasks::register_tasks_schemas_on_store(&store);
    for m in &mounted_vec {
        let _ = impromptu_tasks::register_tasks_schemas_on_store(&m.store);
    }
    let rev_hub = Arc::new(crate::rev_table::DomainRevHub::new());
    let mut primary_wrapped = None;
    for m in &mut mounted_vec {
        let (wrapped, _) =
            rev_hub.wrap_and_seed_store(&m.store_id, &m.store_path, &m.store, Some(&cfg));
        if m.store_id == primary_id {
            primary_wrapped = Some(wrapped.clone());
        }
        m.store = wrapped;
    }
    let store = primary_wrapped.unwrap_or_else(|| {
        rev_hub
            .wrap_and_seed_store(&primary_id, &primary_path, &store, Some(&cfg))
            .0
    });
    let (auth_dir, instance_id) =
        init_auth_dir_and_instance_id(&cfg, addr.ip(), &primary_path, &mounted_vec)?;
    let device_auth = if cfg.device_auth {
        let dir = auth_dir.as_deref().ok_or_else(|| {
            "[ui].device_auth requires a persistent ui.auth_dir outside every mounted store.db parent directory".to_string()
        })?;
        Some(Arc::new(crate::device_auth::DeviceAuthStore::open(dir)?))
    } else {
        None
    };
    let (mounted, _) = watch::channel(mounted_vec);
    let (active, _) = watch::channel(ActiveStore {
        store,
        store_path: primary_path,
        store_id: primary_id,
        generation: 1,
    });
    let fs_wake = Arc::new(Notify::new());
    let watch_scope = UiWatchScope::from_server_config(&cfg);
    if (cfg.hot_reload || cfg.ui_assets_root.is_some()) && watch_scope.has_watch_targets() {
        let iv = if cfg.ui_assets_root.is_some() && !cfg.hot_reload {
            Duration::from_millis(cfg.poll_ms.clamp(25, 250))
        } else if cfg.ui_assets_root.is_some() {
            Duration::from_millis(cfg.poll_ms.min(250))
        } else {
            Duration::from_millis(cfg.poll_ms.min(75))
        };
        spawn_ui_watcher(
            watch_scope,
            iv,
            frontend_gen.clone(),
            Arc::clone(&fs_wake),
            stop.clone(),
        );
    }
    if cfg.dev == crate::upgrade::DevConfig::default() && cfg.config_path.is_some() {
        cfg.dev = crate::upgrade::ui_dev_config(cfg.config_path.as_deref())?;
    } else {
        cfg.dev.validate()?;
    }
    let dev_rebuild = Arc::new(crate::upgrade::DevRebuildState::default());
    let seq = BOOT_SEQ.fetch_add(1, Ordering::Relaxed);
    let boot_id = format!("{}-{}-{seq}", std::process::id(), now_epoch_ms());
    let (update_status, update_status_rx) =
        watch::channel(crate::upgrade::normalize_update_status(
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
        agents: agents_state,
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
            base_path: cfg.base_path.clone(),
            upd_tx: update_status.clone(),
            upgrade_logs: Arc::clone(&upgrade_logs),
            upgrade_events: upgrade_events.clone(),
            check_lock: Arc::clone(&check_lock),
            upgrade_lock: Arc::clone(&upgrade_lock),
            restart_target: Arc::clone(&restart_target),
            stop: stop.clone(),
        });
    }

    let ui_drive = Arc::new(crate::api_ui_drive::UiDriveHub::default());
    let frames = Arc::new(crate::frame::FrameRegistry::default());
    let settings_state = crate::api_settings::init_settings_runtime_state(&cfg, &plugin_host);
    let transcribe_backend: Arc<dyn impromptu_speech2text::TranscribeBackend> = cfg
        .transcribe_backend
        .as_ref()
        .map(|h| Arc::clone(&h.0))
        .unwrap_or_else(|| Arc::new(impromptu_speech2text::OssTranscribeBackend));
    let transcribe = Arc::new(impromptu_speech2text::Speech2TextService::from_config_path(
        cfg.config_path.as_deref(),
        transcribe_backend,
    ));
    let setup_auth = Arc::new(impromptu_services::plugin_setup::SetupAuthManager::new(
        stop.clone(),
    ));
    let (boot_warm, _) = watch::channel(false);
    let state = AppState {
        active,
        mounted,
        switch_lock: Arc::new(Mutex::new(())),
        cfg,
        listen_port: addr.port(),
        frontend_gen,
        boot_id,
        boot_warm,
        instance_id,
        auth_dir,
        device_auth,
        stop: stop.clone(),
        dev_rebuild,
        update_status,
        upgrade_logs,
        upgrade_events,
        trace_events,
        trace_wake,
        trace_ready,
        check_lock,
        upgrade_lock,
        models_refresh_lock: Arc::new(Mutex::new(())),
        effective_checker,
        restart_target: Arc::clone(&restart_target),
        plugin_host: Arc::clone(&plugin_host),
        plugin_bridge: Arc::clone(&plugin_bridge),
        agents: agents_state,
        setup_auth: Arc::clone(&setup_auth),
        presence: Arc::new(crate::api_presence::PresenceRegistry::default()),
        frames: Arc::clone(&frames),
        ui_drive: Arc::clone(&ui_drive),
        store_opener,
        read_cache,
        rev_hub,
        settings_state,
        transcribe,
    };
    let stores = ServerStores {
        active: state.active.subscribe(),
        mounted: state.mounted.subscribe(),
        read_cache: Arc::clone(&state.read_cache),
    };
    crate::rev_table::spawn_domain_rev_tailer(
        Arc::clone(&state.rev_hub),
        state.mounted.subscribe(),
        state.frontend_gen.subscribe(),
        state.plugin_host.subscribe_status(),
        state.cfg.clone(),
        stop.clone(),
    );
    crate::api_observatory_usage::spawn_rollup_backfill(
        state.active.subscribe(),
        state.cfg.clone(),
        Arc::clone(&state.read_cache),
        stop.clone(),
    );
    let agents_sync_task = crate::agents_rpc::spawn_auto_sync(state.clone(), stop.clone());
    let warm_state = state.clone();
    let warm_stop = stop.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = warm_stop.cancelled() => return,
            _ = warm_read_caches(&warm_state) => {},
        }
        // Proactively refresh the observatory snapshot off the request path shortly after
        // `usage.synced` / `quota.updated` / `models.refresh` lands so `/api/state`, `/api/quota/summary`, and `/api/usage/series` keep
        // serving pre-encoded warm bytes without sacrificing synchronous post-sync visibility.
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        let mut last_checked_stamp = None;
        loop {
            tokio::select! {
                _ = warm_stop.cancelled() => break,
                _ = tick.tick() => {
                    let act = warm_state.active.borrow().clone();
                    let cur_stamp = crate::services::db_file_stamp(&act.store_path);
                    if cur_stamp.is_none() || cur_stamp == last_checked_stamp {
                        continue;
                    }
                    if crate::flywheel_index::stamp_differs(&act.store_path, cur_stamp) {
                        crate::flywheel_index::spawn_flywheel_bg_refresh(
                            &warm_state.cfg,
                            &act.store,
                            &act.store_path,
                        );
                    }
                    if !warm_state.read_cache.observatory_stamp_differs(&act.store_path, cur_stamp) {
                        last_checked_stamp = cur_stamp;
                        continue;
                    }
                    let cfg_c = warm_state.cfg.clone();
                    let cache_c = Arc::clone(&warm_state.read_cache);
                    let needed = tokio::task::spawn_blocking(move || {
                        if cache_c.observatory_needs_proactive_refresh(&act.store, &act.store_path) {
                            crate::api_observatory::spawn_observatory_bg_refresh(
                                &cfg_c,
                                &act.store,
                                &act.store_path,
                            );
                            true
                        } else {
                            false
                        }
                    })
                    .await
                    .unwrap_or(true);
                    if !needed {
                        last_checked_stamp = cur_stamp;
                    }
                }
            }
        }
    });
    let base_path = state.cfg.base_path.clone();
    let inner = api::routes(&state)
        .layer(middleware::from_fn(project_read_body_mw))
        .route("/healthz", get(handle_healthz))
        .route("/readyz", get(handle_readyz))
        .route("/.well-known/impromptu", get(handle_hello))
        .route("/api/hello", get(handle_hello))
        .route("/api/events", get(handle_get_events))
        .route(
            "/api/dev/rebuild/status",
            get(crate::upgrade::handle_get_dev_rebuild_status),
        )
        .route(
            "/api/dev/rebuild",
            axum::routing::post(crate::upgrade::handle_post_dev_rebuild),
        )
        .route(
            "/api/dev/rebuild/stream",
            get(crate::upgrade::handle_get_dev_rebuild_stream),
        )
        .route(
            "/api/agents/{id}/trajectory",
            get(handle_get_agent_trajectory),
        )
        .route("/guardrails", get(handle_guardrails_redirect))
        .route("/__gallery", get(crate::asset_pack::handle_dev_gallery))
        .route(
            "/__gallery/{*rest}",
            get(crate::asset_pack::handle_dev_gallery_asset),
        )
        .route("/llms.txt", get(handle_llms_txt))
        .route("/custom-elements.json", get(handle_custom_elements_json))
        .route(
            "/api/mvp/plugins",
            get(crate::asset_pack::handle_mvp_plugins),
        )
        .route(
            "/plugin-assets",
            get(crate::asset_pack::handle_immutable_plugin_asset),
        )
        .route(
            "/plugin-assets/{*rest}",
            get(crate::asset_pack::handle_immutable_plugin_asset),
        )
        .fallback(handle_static_asset)
        .with_state(state.clone())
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
        .merge(
            axum::Router::new()
                .route(
                    "/api/transcribe",
                    axum::routing::post(crate::api::handle_post_transcribe),
                )
                .with_state(state.clone())
                .layer(DefaultBodyLimit::max(
                    impromptu_speech2text::MAX_AUDIO_BYTES + 1024,
                )),
        )
        .merge(crate::device_auth::routes(state.clone()))
        .merge(crate::tailscale::routes(state.clone()))
        .merge(crate::api_ui_drive::routes(state.clone()))
        .merge(crate::frame::auth_routes(state.clone()))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            csrf_origin_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        // Serve `/plugin-assets/<plugin>/<sha16>/<cap>/{*rest}` and
        // `/user-assets/<sha16>/<cap>/{*rest}` outside `auth_middleware` only when `<cap>` is
        // 32-hex so `matchit` never shadows authenticated `/plugin-assets/<plugin>/<sha16>/*`.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::frame::cap_asset_middleware,
        ))
        .merge(crate::frame::cap_routes(state.clone()))
        .merge(
            axum::Router::new()
                .route(
                    "/assets",
                    get(crate::asset_pack::handle_immutable_ui_asset)
                        .options(crate::asset_pack::handle_immutable_ui_asset),
                )
                .route(
                    "/assets/{*rest}",
                    get(crate::asset_pack::handle_immutable_ui_asset)
                        .options(crate::asset_pack::handle_immutable_ui_asset),
                )
                .with_state(state.clone()),
        );
    let mounted_app = if base_path.is_empty() {
        inner
    } else {
        // Keep canonical RFC 8615 root discovery alongside `<base_path>/.well-known/impromptu` and
        // `<base_path>/api/hello`. `nest_service` matches `<base_path>`, `<base_path>/`, and
        // `<base_path>/{*rest}` while stripping the prefix from `req.uri()` (preserving
        // `OriginalUri`).
        axum::Router::new()
            .route(
                "/.well-known/impromptu",
                get(handle_hello).with_state(state.clone()),
            )
            .nest_service(&base_path, inner)
    };
    let app = mounted_app
        .layer(middleware::from_fn(
            crate::asset_pack::gzip_response_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            cors_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::asset_pack::security_headers_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state,
            trusted_proxy_middleware,
        ))
        .layer(middleware::from_fn(normalize_http2_authority_middleware));
    let sc = stop.clone();
    let task_stores = stores.clone();
    let plugin_versions = plugin_host.versions().clone();
    let task = tokio::spawn(async move {
        let _keep_upd_rx = update_status_rx;
        let shutdown_stores = task_stores.clone();
        let drain_stop = sc.clone();
        let listener = axum::serve::ListenerExt::tap_io(ln, |tcp| {
            let _ = tcp.set_nodelay(true);
        });
        let serve_fut = std::future::IntoFuture::into_future(
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                sc.cancelled().await;
                shutdown_stores.cancel_reconnects();
            }),
        );
        tokio::pin!(serve_fut);
        tokio::select! {
            res = &mut serve_fut => drop(res),
            () = async {
                drain_stop.cancelled().await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            } => {}
        }
        task_stores.cancel_reconnects();
        setup_auth.shutdown().await;
        let _ = agents_sync_task.await;
        let _ = host_loop_task.await;
        plugin_host.shutdown().await;
    });
    Ok(ServerHandle {
        addr,
        ui_drive,
        frames,
        plugin_versions,
        stop,
        stores,
        restart_target,
        task: Some(task),
    })
}

pub async fn serve_with_hot_reload(
    cfg: ServerConfig,
    watch_bin: Option<PathBuf>,
) -> Result<(), String> {
    let reexec_args = cfg.reexec_args.clone();
    let store_path = cfg.store_path.clone();
    let base_path = crate::settings::normalize_base_path(&cfg.base_path)?;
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
            let Some(ref p) = self.path else {
                return;
            };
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
    let is_mem = store_path.as_os_str().is_empty() || impromptu_store::is_memory_target(&store_raw);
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
            url: format!("http://{connect_addr}{base_path}"),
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
    let discovery_guard = UiDiscoveryGuard {
        path: disc_path,
        pid: own_pid,
    };
    println!("store-ui listening on http://{addr}");
    let stop = handle.stop.clone();
    impromptu_core::child::arm_parent_death_signal(&stop);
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
        eprintln!(
            "store-ui detected updated binary at {}; restarting...",
            bin.display()
        );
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

/// Runs `phase1` while holding `boot_warm` false until either `phase1` finishes or `gate_timeout`
/// elapses; if the gate expires first, opens `boot_warm` and still awaits `phase1` to completion
/// so Phase 2 background scans do not contend with an in-flight `/api/boot` prewarm.
async fn run_boot_warm_gate<F: std::future::Future<Output = ()>>(
    phase1: F,
    boot_warm: &watch::Sender<bool>,
    gate_timeout: Duration,
) -> bool {
    struct OpenOnDrop<'a>(&'a watch::Sender<bool>);
    impl Drop for OpenOnDrop<'_> {
        fn drop(&mut self) {
            self.0.send_replace(true);
        }
    }
    let _open_guard = OpenOnDrop(boot_warm);
    tokio::pin!(phase1);
    let gate = tokio::time::sleep(gate_timeout);
    tokio::pin!(gate);
    let finished_in_time = tokio::select! {
        () = &mut phase1 => true,
        () = &mut gate => false,
    };
    boot_warm.send_replace(true);
    if !finished_in_time {
        eprintln!(
            "[ui] /readyz boot prewarm gate reached {}s; continuing prewarm in background",
            gate_timeout.as_secs()
        );
        phase1.await;
    }
    finished_in_time
}

async fn warm_boot_phase(state: &AppState, act: &ActiveStore) {
    let cfg = state.cfg.clone();
    let cache = Arc::clone(&state.read_cache);

    let cfg_reg = cfg.clone();
    let act_reg = act.clone();
    let cache_reg = Arc::clone(&cache);
    let reg_fut = blocking(move || {
        let _ = cache_reg.get_or_seed_plugin_registry(
            &act_reg.store,
            &act_reg.store_path,
            cfg_reg.config_path.as_deref(),
            &cfg_reg.plugin_roots,
            &cfg_reg.builtin_plugin_roots,
            &cfg_reg.embedded_plugin_assets,
        );
        Ok(())
    });

    let act_fw = act.clone();
    let fw_fut = blocking(move || {
        let bg_store = cache.background_store(&cfg, &act_fw.store, &act_fw.store_path);
        let _ = crate::flywheel_index::seed_dashboard_snapshot_bounded(
            cfg.config_path.as_deref(),
            &bg_store,
            &act_fw.store_path,
            now_epoch_ms(),
        );
        Ok(())
    });

    let target = crate::multistore::MountedStore {
        store_id: act.store_id.clone(),
        store: act.store.clone(),
        store_path: act.store_path.clone(),
        is_primary: true,
    };
    let boot_fut = async {
        let _ = reg_fut.await;
        crate::boot_seed::warm_boot_caches(state, &target).await;
    };
    let _ = tokio::join!(boot_fut, fw_fut);
}

async fn warm_read_caches(state: &AppState) {
    let cfg = state.cfg.clone();
    let act = state.active.borrow().clone();
    let cache = Arc::clone(&state.read_cache);

    // Phase 1: critical `/api/boot` indices and caches ahead of heavy background scans.
    run_boot_warm_gate(
        warm_boot_phase(state, &act),
        &state.boot_warm,
        READYZ_BOOT_WARM_GATE_TIMEOUT,
    )
    .await;

    // Phase 2: heavier observatory, 24h usage, and catalog scans after `/readyz` opens.
    let cfg_obs = cfg.clone();
    let act_obs = act.clone();
    let cache_obs = Arc::clone(&cache);
    let obs_fut = blocking(move || {
        let now = now_epoch_ms();
        let bg_store = cache_obs.background_store(&cfg_obs, &act_obs.store, &act_obs.store_path);
        crate::flywheel_index::warm_flywheel_index(&cfg_obs, &bg_store, &act_obs.store_path);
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
        if crate::api_observatory::collect_usage_query_bytes_swr(
            &cfg_obs,
            &mounted,
            &crate::api_observatory::OwnedUsageQueryParams::default_24h(),
            now,
        )
        .is_err()
        {
            cache_obs.drop_background_store(&act_obs.store_path);
        }
        Ok(())
    });

    let cfg_cat = cfg;
    let act_cat = act.clone();
    let cat_fut = blocking(move || {
        let _ =
            crate::services::get_or_refresh_catalog(&cfg_cat, &act_cat.store, &act_cat.store_path);
        Ok(())
    });

    let _ = tokio::join!(obs_fut, cat_fut);
    cache.mark_prewarmed(&act.store_path);
}

pub(crate) const PRIVATE_API_VARY: &str = "Accept-Encoding, Cookie, Authorization";
pub(crate) const PRIVATE_API_CACHE_CONTROL: &str = "private, no-cache";

pub(crate) fn compute_bundle_etag(body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("\"{}\"", hex::encode(&Sha256::digest(body)[..12]))
}

fn strip_weak_etag(tag: &str) -> Option<&str> {
    let t = tag.trim();
    let core = t.strip_prefix("W/").unwrap_or(t);
    (core.len() >= 2 && core.starts_with('"') && core.ends_with('"')).then_some(core)
}

/// RFC 9110 §8.8.3.2 weak entity-tag comparison for `If-None-Match` (handles `W/"..."`, strong
/// `"..."`, quoted comma-separated lists, and `*`).
pub(crate) fn if_none_match_weak(headers: &HeaderMap, etag: &str) -> bool {
    let Some(want) = strip_weak_etag(etag) else {
        return false;
    };
    for val in headers.get_all(header::IF_NONE_MATCH) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        let mut in_quotes = false;
        let mut escaped = false;
        let mut start = 0usize;
        let bytes = raw.as_bytes();
        for i in 0..=bytes.len() {
            let at_end = i == bytes.len();
            let b = if at_end { b',' } else { bytes[i] };
            if !at_end && in_quotes {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_quotes = false;
                }
                continue;
            }
            if !at_end && b == b'"' {
                in_quotes = true;
                continue;
            }
            if b == b',' {
                let part = raw[start..i].trim();
                if part == "*" || strip_weak_etag(part) == Some(want) {
                    return true;
                }
                start = i + 1;
            }
        }
    }
    false
}

/// Computes an opaque 16-hex per-request viewer/credential scope from verified `AuthContext`,
/// raw `Authorization` / `Cookie` credentials, caller principal, taint, and proxy user headers so
/// distinct sessions, bearer tokens, or principals never share a `304 Not Modified`.
pub(crate) fn compute_viewer_etag_scope(
    cfg: &crate::ServerConfig,
    headers: &HeaderMap,
    auth: Option<&crate::auth::AuthContext>,
) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"imp-viewer-etag-v1\0");
    let put = |h: &mut Sha256, tag: &[u8], val: &[u8]| {
        h.update(tag);
        h.update((val.len() as u32).to_le_bytes());
        h.update(val);
    };
    match auth {
        Some(crate::auth::AuthContext::Static { via }) => {
            put(&mut h, b"as", format!("{via:?}").as_bytes());
        }
        Some(crate::auth::AuthContext::Device(d)) => {
            put(&mut h, b"ad", d.device_id.as_bytes());
            put(&mut h, b"ap", d.principal.as_bytes());
            put(&mut h, b"av", format!("{:?}:{:?}", d.via, d.scopes).as_bytes());
            put(&mut h, b"ah", d.session_hash.as_deref().unwrap_or("").as_bytes());
            put(
                &mut h,
                b"ag",
                format!("{}:{}", d.store_revocation_gen, d.device_revocation_gen).as_bytes(),
            );
        }
        None => put(&mut h, b"an", b""),
    }
    for v in headers.get_all(header::AUTHORIZATION) {
        put(&mut h, b"au", v.as_bytes());
    }
    for v in headers.get_all(header::COOKIE) {
        put(&mut h, b"ck", v.as_bytes());
    }
    if let Ok(caller) = crate::auth::resolve_http_caller(headers) {
        put(&mut h, b"cp", caller.principal.as_bytes());
    }
    let (human, from_hdr) = crate::resolve_request_human_user_with_source(cfg, headers);
    put(&mut h, b"hu", human.as_bytes());
    put(&mut h, b"hf", &[u8::from(from_hdr), u8::from(crate::auth::is_http_untrusted(headers))]);
    for name in [
        "x-impromptu-principal",
        "x-forwarded-user",
        "x-remote-user",
        "remote-user",
        "x-auth-request-user",
        "x-auth-request-email",
        "x-forwarded-email",
        "x-impromptu-taint",
        "x-impromptu-untrusted",
    ] {
        for v in headers.get_all(name) {
            put(&mut h, name.as_bytes(), v.as_bytes());
        }
    }
    hex::encode(&h.finalize()[..8])
}

fn sanitize_etag_token(raw: &str, max_len: usize) -> String {
    let out: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_'))
        .take(max_len)
        .collect();
    if out.is_empty() { "0".to_string() } else { out }
}

pub(crate) fn weak_content_etag(prefix: &str, viewer_scope: &str, extra: &[&str], body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"imp-weak-etag-v1\0");
    h.update(prefix.as_bytes());
    h.update(b"\0");
    h.update(viewer_scope.as_bytes());
    for part in extra {
        h.update(b"\0");
        h.update((part.len() as u32).to_le_bytes());
        h.update(part.as_bytes());
    }
    h.update(b"\0");
    h.update((body.len() as u64).to_le_bytes());
    h.update(body);
    let digest = hex::encode(&h.finalize()[..8]);
    let pfx = sanitize_etag_token(prefix, 20);
    format!("W/\"{pfx}:{viewer_scope}:{digest}\"")
}

pub(crate) fn store_weak_etag(
    store_id: &str,
    meta: &impromptu_store::backend::StoreSyncMeta,
    viewer_scope: &str,
    body: &[u8],
) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"imp-store-etag-v2\0");
    for s in [store_id, meta.store_uid.as_str(), viewer_scope] {
        h.update((s.len() as u32).to_le_bytes());
        h.update(s.as_bytes());
    }
    h.update(meta.schema_version.to_le_bytes());
    h.update((body.len() as u64).to_le_bytes());
    h.update(body);
    let digest = hex::encode(&h.finalize()[..8]);
    let uid = sanitize_etag_token(&meta.store_uid, 12);
    format!("W/\"{uid}:s{}:{viewer_scope}:{digest}\"", meta.schema_version)
}

pub(crate) fn build_private_weak_etag_response(
    method: &axum::http::Method,
    req_headers: &HeaderMap,
    weak_etag: String,
    raw: axum::body::Bytes,
    precomputed_gzip: Option<axum::body::Bytes>,
) -> axum::response::Response {
    debug_assert!(weak_etag.starts_with("W/\""));
    let is_head = *method == axum::http::Method::HEAD;
    let not_modified =
        (*method == axum::http::Method::GET || is_head) && if_none_match_weak(req_headers, &weak_etag);
    let want_gzip =
        (*method == axum::http::Method::GET || is_head) && crate::asset_pack::accepts_gzip(req_headers);
    let gz = if want_gzip && !not_modified {
        precomputed_gzip.or_else(|| crate::asset_pack::gzip_bytes(&raw, flate2::Compression::fast()))
    } else {
        None
    };
    let use_gzip = gz.is_some();
    let wire = gz.unwrap_or(raw);
    let byte_len = wire.len();
    let body = if not_modified || is_head {
        axum::body::Body::empty()
    } else {
        axum::body::Body::from(wire)
    };
    let mut resp = axum::response::Response::new(body);
    *resp.status_mut() = if not_modified { StatusCode::NOT_MODIFIED } else { StatusCode::OK };
    let h = resp.headers_mut();
    if !not_modified {
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(byte_len));
        if use_gzip {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
    }
    h.insert(header::VARY, HeaderValue::from_static(PRIVATE_API_VARY));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(PRIVATE_API_CACHE_CONTROL));
    if let Ok(v) = HeaderValue::from_str(&weak_etag) {
        h.insert(header::ETAG, v);
    }
    resp
}

pub(crate) async fn run_conditional_json_for_store<T: serde::Serialize + Send + 'static>(
    s: &AppState,
    method: &axum::http::Method,
    headers: &HeaderMap,
    auth: Option<&crate::auth::AuthContext>,
    store_id: Option<&str>,
    f: impl FnOnce(
            &crate::ServerConfig,
            &crate::multistore::MountedStore,
        ) -> Result<(StatusCode, T), ApiErr>
        + Send
        + 'static,
) -> Result<axum::response::Response, ApiErr> {
    run_conditional_json_for_store_inner::<T, fn(&mut T)>(s, method, headers, auth, store_id, None, f)
        .await
}

async fn run_conditional_json_for_store_inner<
    T: serde::Serialize + Send + 'static,
    N: FnOnce(&mut T) + Send + 'static,
>(
    s: &AppState,
    method: &axum::http::Method,
    headers: &HeaderMap,
    auth: Option<&crate::auth::AuthContext>,
    store_id: Option<&str>,
    normalize_for_etag: Option<N>,
    f: impl FnOnce(
            &crate::ServerConfig,
            &crate::multistore::MountedStore,
        ) -> Result<(StatusCode, T), ApiErr>
        + Send
        + 'static,
) -> Result<axum::response::Response, ApiErr> {
    let target = crate::multistore::resolve_target_store(s, store_id)?;
    let resolved_sid = target.store_id.clone();
    let cfg = s.cfg.clone();
    let viewer = compute_viewer_etag_scope(&s.cfg, headers, auth);
    let (status, raw, etag) = blocking(move || {
        let pre = target.store.sync_meta().ok();
        let (st, mut val) = f(&cfg, &target)?;
        let raw = axum::body::Bytes::from(
            serde_json::to_vec(&val)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
        );
        let post = target.store.sync_meta().ok();
        let uid_stable = matches!(
            (&pre, &post),
            (Some(p), Some(q)) if p.store_uid == q.store_uid
        ) || (pre.is_none() && post.is_some())
            || (pre.is_some() && post.is_none());
        let meta = match (pre, post) {
            (Some(p), Some(q)) if p.store_uid == q.store_uid => Some((target.store_id, q)),
            (Some(p), _) => Some((target.store_id, p)),
            (None, Some(q)) => Some((target.store_id, q)),
            (None, None) => None,
        };
        let stripped = match normalize_for_etag {
            Some(norm) if st == StatusCode::OK && uid_stable => {
                norm(&mut val);
                Some(
                    serde_json::to_vec(&val)
                        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
                )
            }
            _ => None,
        };
        let hash_bytes = stripped.as_deref().unwrap_or(&raw);
        let etag = match meta {
            Some((ref sid, ref m)) => store_weak_etag(sid, m, &viewer, hash_bytes),
            None => weak_content_etag("store", &viewer, &[&resolved_sid], hash_bytes),
        };
        Ok::<_, ApiErr>((st, raw, etag))
    })
    .await?;
    if status != StatusCode::OK {
        return Ok((
            status,
            [(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"))],
            raw,
        )
            .into_response());
    }
    Ok(build_private_weak_etag_response(method, headers, etag, raw, None))
}

/// Shared revision-keyed & volatile-field-stripped HTTP ETag memoization (`M0.3`).
pub(crate) mod etag_cache {
    use super::*;
    use crate::api_agents::AggregatedModelCatalog;
    use crate::flywheel_index::EncodedPayload;
    use crate::services::{
        config_content_stamp, db_file_stamp, hash_plugin_registry_paths, path_lstat_stamp,
        ConfigFileStamp, PathMetaStamp, SqliteFileStamp, UiReadCache,
    };
    use axum::body::Bytes;
    use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
    use axum::response::Response;
    use impromptu_core::plugin::{ObjectDescriptor, TableAccessDecl, TableDecl};
    use impromptu_services::plugin_bridge::{exec_store_table_rpc, PluginRecord, RowFormat};
    use impromptu_store::rpc::METHOD_STORE_TABLE_QUERY;
    use impromptu_store::{
        Node, NodeQuery, SqlVal, Store, StoreRead, StoreReadResult, StoreRecord, TableQuery,
        TableSpec,
    };
    use impromptu_turn::plugin::ExecPlugins;
    use serde_json::{json, Map, Value};
    use sha2::{Digest, Sha256};
    use std::collections::{BTreeSet, HashMap};
    use std::hash::{Hash, Hasher};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Instant;

    pub(crate) const MAX_PLUGIN_MODEL_ROWS: usize = 1000;
    const MAX_CATALOG_CACHE_ENTRIES: usize = 32;
    const FALLBACK_MODEL_HOOK_TTL_MS: i64 = 5_000;
    const MAX_STRIPPED_STORES: usize = 16;
    pub(crate) const SERVER_NOW_MS_HEADER: &str = "x-imp-server-now-ms";

    #[derive(Clone)]
    pub(crate) struct StrippedPayloadSlot {
        source_raw: Bytes,
        payload: EncodedPayload,
        cached_at: Instant,
    }

    #[derive(Default)]
    struct StrippedStoreSlots {
        invalidated_epoch: u64,
        slim: Option<StrippedPayloadSlot>,
        full: Option<StrippedPayloadSlot>,
    }

    fn stripped_cache() -> &'static Mutex<HashMap<PathBuf, StrippedStoreSlots>> {
        static CACHE: OnceLock<Mutex<HashMap<PathBuf, StrippedStoreSlots>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(crate) fn invalidate_stripped_health(store_path: &Path) {
        if let Ok(mut g) = stripped_cache().lock() {
            if let Some(e) = g.get_mut(store_path) {
                e.invalidated_epoch = e.invalidated_epoch.wrapping_add(1);
                e.slim = None;
                e.full = None;
            }
        }
    }

    pub(crate) fn lookup_stripped_health(
        store_path: &Path, detail_full: bool, source: &EncodedPayload,
    ) -> Option<StrippedPayloadSlot> {
        let g = stripped_cache().lock().ok()?;
        let e = g.get(store_path)?;
        let slot = if detail_full { e.full.as_ref()? } else { e.slim.as_ref()? };
        (std::ptr::eq(slot.source_raw.as_ptr(), source.raw.as_ptr())
            && slot.source_raw.len() == source.raw.len())
        .then(|| slot.clone())
    }

    pub(crate) fn strip_and_cache_health(
        store_path: &Path, detail_full: bool, source: &EncodedPayload, _store: &Store,
    ) -> Result<StrippedPayloadSlot, String> {
        let inv = stripped_cache()
            .lock()
            .ok()
            .and_then(|g| g.get(store_path).map(|e| e.invalidated_epoch))
            .unwrap_or(0);
        let mut val: Value = serde_json::from_slice(&source.raw)
            .map_err(|e| format!("decode health scorecard json: {e}"))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("now_ms");
        }
        let raw = Bytes::from(
            serde_json::to_vec(&val).map_err(|e| format!("encode health scorecard json: {e}"))?,
        );
        let gzip = crate::asset_pack::gzip_bytes(&raw, flate2::Compression::fast());
        let slot = StrippedPayloadSlot {
            source_raw: source.raw.clone(),
            payload: EncodedPayload { raw, gzip },
            cached_at: Instant::now(),
        };
        if let Ok(mut g) = stripped_cache().lock() {
            if !g.contains_key(store_path) && g.len() >= MAX_STRIPPED_STORES {
                let oldest = g
                    .iter()
                    .min_by_key(|(_, e)| {
                        e.slim.as_ref().or(e.full.as_ref()).map(|s| s.cached_at)
                    })
                    .map(|(k, _)| k.clone());
                if let Some(k) = oldest {
                    g.remove(&k);
                }
            }
            let entry = g.entry(store_path.to_path_buf()).or_default();
            if entry.invalidated_epoch == inv {
                if detail_full { entry.full = Some(slot.clone()); } else { entry.slim = Some(slot.clone()); }
            }
        }
        Ok(slot)
    }

    pub(crate) fn build_stripped_health_response(
        method: &Method,
        headers: &HeaderMap,
        etag: String,
        slot: StrippedPayloadSlot,
        now_ms: i64,
    ) -> Response {
        let mut resp = build_private_weak_etag_response(
            method, headers, etag, slot.payload.raw, slot.payload.gzip,
        );
        resp.headers_mut().insert(
            HeaderName::from_static(SERVER_NOW_MS_HEADER),
            HeaderValue::from(now_ms),
        );
        resp
    }

    /// Reads a content + row-version/updated_at digest over the `plugins` registry table.
    pub(crate) fn read_plugins_table_full_rev(store: &Store) -> Result<(bool, u64), String> {
        let spec = TableSpec::from(&PluginRecord::SCHEMA);
        let req = StoreRead::TableQuery {
            table: PluginRecord::SCHEMA.name.to_string(),
            query: TableQuery::new(),
        };
        let Some(res) = store.try_read_table_spec(&spec, req)? else {
            return Ok((false, 0));
        };
        let StoreReadResult::TableRows(rows) = res else {
            return Err("unexpected read result for table 'plugins'".into());
        };
        let base = crate::plugins::hash_plugin_table_rows(&rows);
        let mut versions: Vec<(&str, u64, i64)> = rows
            .iter()
            .map(|r| {
                let name = match r.columns.get("name") {
                    Some(SqlVal::Text(s)) => s.as_str(),
                    _ => "",
                };
                (name, r.version.unwrap_or(0), r.updated_at.unwrap_or(0))
            })
            .collect();
        versions.sort_unstable();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        base.hash(&mut h);
        versions.hash(&mut h);
        Ok((true, h.finish()))
    }

    fn read_models_table_rev(store: &Store) -> Result<(bool, u64), String> {
        let spec = TableSpec::from(&impromptu_models::Model::SCHEMA);
        let req = StoreRead::TableQuery {
            table: impromptu_models::Model::SCHEMA.name.to_string(),
            query: TableQuery::new(),
        };
        let Some(res) = store.try_read_table_spec(&spec, req)? else { return Ok((false, 0)) };
        let StoreReadResult::TableRows(mut rows) = res else {
            return Err("unexpected read result for table 'models'".into());
        };
        rows.sort_by(|a, b| {
            let sa = match a.columns.get("id") { Some(SqlVal::Text(s)) => s.as_str(), _ => "" };
            let sb = match b.columns.get("id") { Some(SqlVal::Text(s)) => s.as_str(), _ => "" };
            sa.cmp(sb)
        });
        let mut h = std::collections::hash_map::DefaultHasher::new();
        rows.len().hash(&mut h);
        for r in &rows {
            (r.version, r.updated_at, r.columns.len()).hash(&mut h);
            for (k, v) in &r.columns {
                k.hash(&mut h);
                match v {
                    SqlVal::Null => 0u8.hash(&mut h),
                    SqlVal::Bool(b) => (1u8, *b).hash(&mut h),
                    SqlVal::Int(i) => (2u8, *i).hash(&mut h),
                    SqlVal::Real(f) => (3u8, f.to_bits()).hash(&mut h),
                    SqlVal::Text(s) => (4u8, s.as_str()).hash(&mut h),
                    SqlVal::Blob(b) => (5u8, b.as_slice()).hash(&mut h),
                    SqlVal::Json(j) => (6u8, j.to_string()).hash(&mut h),
                }
            }
        }
        Ok((true, h.finish()))
    }

    fn collect_manifest_watch_paths(
        cfg: &crate::ServerConfig, store: &Store, models_empty: bool, extra: &[PathBuf],
    ) -> Vec<PathBuf> {
        let mut paths = BTreeSet::new();
        let mut add_root = |root: &Path| {
            if root.as_os_str().is_empty() { return; }
            paths.insert(root.to_path_buf());
            if root.file_name().is_some_and(|n| n == "plugin.toml") { return; }
            let rm = root.join("plugin.toml");
            if rm.exists() {
                paths.insert(rm);
            } else if let Ok(rd) = std::fs::read_dir(root) {
                for mp in rd.flatten().map(|e| e.path().join("plugin.toml")).filter(|p| p.exists()) {
                    paths.insert(mp);
                }
            }
        };
        for r in cfg.plugin_roots.iter().chain(cfg.builtin_plugin_roots.iter()) {
            add_root(r);
        }
        let disc = impromptu_core::plugin::discover_config_and_root_plugins_tolerant(
            cfg.config_path.as_deref(), &[],
        );
        for (spec, _, _) in &disc.plugins { add_root(&spec.root_dir); }
        for issue in &disc.issues {
            if let Some(ref p) = issue.path {
                paths.insert(if p.is_dir() { p.join("plugin.toml") } else { p.clone() });
            }
        }
        for p in extra.iter().filter(|p| !p.as_os_str().is_empty()) {
            paths.insert(if p.file_name().is_some_and(|n| n == "plugin.toml") {
                p.clone()
            } else {
                p.join("plugin.toml")
            });
        }
        if models_empty {
            if let Some(db) = store.path() {
                let dir = db.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
                paths.insert(dir.join("models.json"));
            }
        }
        paths.into_iter().collect()
    }

    fn hash_runtime_objects(runtime_objects: &[ObjectDescriptor]) -> u64 {
        let mut ord: Vec<_> = runtime_objects.iter().collect();
        ord.sort_by(|a, b| (&a.plugin, &a.id).cmp(&(&b.plugin, &b.id)));
        let mut h = std::collections::hash_map::DefaultHasher::new();
        ord.len().hash(&mut h);
        for d in ord {
            if let Ok(b) = serde_json::to_vec(d) { b.hash(&mut h); }
        }
        h.finish()
    }

    fn read_table_digest(
        store: &Store, plugin: &str, table: &str,
        decl: Option<&TableDecl>, access: Option<&TableAccessDecl>,
    ) -> (Option<Value>, Option<u64>) {
        let Ok(val) = exec_store_table_rpc(
            store, plugin, decl, access, METHOD_STORE_TABLE_QUERY,
            json!({ "table": table, "limit": MAX_PLUGIN_MODEL_ROWS }), RowFormat::Flat,
        ) else {
            return (None, None);
        };
        let Ok(bytes) = serde_json::to_vec(&val) else { return (Some(val), None) };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        (Some(val), Some(h.finish()))
    }

    fn read_tags_digest(store: &Store, tags: &[String]) -> (Vec<Node>, Option<u64>) {
        let Ok(nodes) = store.node_query(NodeQuery {
            tags: tags.to_vec(), limit: Some(MAX_PLUGIN_MODEL_ROWS), ..Default::default()
        }) else {
            return (Vec::new(), None);
        };
        let mut revs: Vec<_> =
            nodes.iter().map(|n| (n.id.as_str(), n.version, n.updated_at, n.deleted)).collect();
        revs.sort_unstable();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        revs.hash(&mut h);
        (nodes, Some(h.finish()))
    }

    fn hash_manifest_contents(paths: &[PathBuf]) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        paths.len().hash(&mut h);
        for p in paths {
            p.hash(&mut h);
            let ls = path_lstat_stamp(p);
            ls.hash(&mut h);
            if let Ok(bytes) = std::fs::read(p) {
                (1u8, bytes.len()).hash(&mut h);
                bytes.hash(&mut h);
            } else if let Ok(rd) = std::fs::read_dir(p) {
                let mut names: Vec<_> = rd.flatten().map(|e| e.file_name()).collect();
                names.sort_unstable();
                (2u8, names).hash(&mut h);
            } else {
                0u8.hash(&mut h);
            }
        }
        h.finish()
    }

    fn extras_still_match(extras: &[ExtraSourceRev], store: &Store) -> bool {
        extras.iter().all(|ex| match ex {
            ExtraSourceRev::Table { plugin, table, decl, access, digest } => {
                read_table_digest(store, plugin, table, decl.as_deref(), access.as_deref()).1 == Some(*digest)
            }
            ExtraSourceRev::Tags { tags, digest } => read_tags_digest(store, tags).1 == Some(*digest),
        })
    }

    fn settle_catalog_tables(cfg: &crate::ServerConfig, store: &Store, now_ms: i64) {
        if matches!(read_plugins_table_full_rev(store), Ok((false, _))) {
            let _ = impromptu_services::plugin_bridge::ensure_plugin_registry_tables(store);
        }
        if matches!(read_models_table_rev(store), Ok((false, _))) {
            let models_disabled = store
                .table_query_versioned::<PluginRecord>(TableQuery::new())
                .ok()
                .and_then(|rs| {
                    crate::plugins::disabled_plugin_names_from_records(&rs, cfg.config_path.as_deref()).ok()
                })
                .is_some_and(|d| d.contains(impromptu_models::PLUGIN_NAME));
            if !models_disabled {
                let _ = impromptu_models::list_active_models(store, now_ms);
            }
        }
    }

    #[derive(Clone)]
    enum ExtraSourceRev {
        Table {
            plugin: String, table: String, decl: Option<Box<TableDecl>>,
            access: Option<Box<TableAccessDecl>>, digest: u64,
        },
        Tags { tags: Vec<String>, digest: u64 },
    }

    #[derive(Default)]
    pub(crate) struct CatalogRevTracker {
        next_expiry_ms: Option<i64>,
        models_nonempty: bool,
        used_fallback_hook: bool,
        had_error: bool,
        extras: Vec<ExtraSourceRev>,
    }

    impl CatalogRevTracker {
        pub(crate) fn bump_expiry(&mut self, candidate: i64, now_ms: i64) {
            if candidate > now_ms {
                self.next_expiry_ms = Some(self.next_expiry_ms.map_or(candidate, |c| c.min(candidate)));
            }
        }
        pub(crate) fn bump_ttl(&mut self, updated_at: i64, ttl_ms: i64, now_ms: i64) {
            self.bump_expiry(updated_at.saturating_add(ttl_ms.max(0)), now_ms);
        }
        pub(crate) fn mark_models_nonempty(&mut self) { self.models_nonempty = true; }
        pub(crate) fn mark_fallback_hook(&mut self, now_ms: i64) {
            self.used_fallback_hook = true;
            self.bump_expiry(now_ms.saturating_add(FALLBACK_MODEL_HOOK_TTL_MS), now_ms);
        }
        pub(crate) fn record_row_expiry(&mut self, obj: &Map<String, Value>, now_ms: i64) {
            if let (Some(ttl), Some(upd)) =
                (obj.get("ttl_ms").and_then(Value::as_i64), obj.get("updated_at").and_then(Value::as_i64))
            {
                self.bump_ttl(upd, ttl, now_ms);
            }
            if let Some(cd) = obj.get("cooldown_until").and_then(Value::as_i64) {
                self.bump_expiry(cd, now_ms);
            }
        }
        pub(crate) fn read_table(
            &mut self, store: &Store, plugin: &str, table: &str,
            decl: Option<&TableDecl>, access: Option<&TableAccessDecl>,
        ) -> Option<Value> {
            let (res, digest) = read_table_digest(store, plugin, table, decl, access);
            if let Some(digest) = digest {
                self.extras.push(ExtraSourceRev::Table {
                    plugin: plugin.into(), table: table.into(),
                    decl: decl.cloned().map(Box::new), access: access.cloned().map(Box::new), digest,
                });
            } else {
                self.had_error = true;
            }
            res
        }
        pub(crate) fn read_tags(&mut self, store: &Store, tags: &[String]) -> Vec<Node> {
            let (nodes, digest) = read_tags_digest(store, tags);
            if let Some(digest) = digest {
                self.extras.push(ExtraSourceRev::Tags { tags: tags.to_vec(), digest });
            } else {
                self.had_error = true;
            }
            nodes
        }
    }

    #[derive(Clone, PartialEq, Eq, Hash)]
    struct CatalogCacheKey {
        store_path: PathBuf,
        cfg_path: Option<PathBuf>,
        user_cfg_path: Option<PathBuf>,
        plugin_roots: Vec<PathBuf>,
        builtin_plugin_roots: Vec<PathBuf>,
        hook_id: Option<usize>,
    }

    impl CatalogCacheKey {
        fn capture(cfg: &crate::ServerConfig, store_path: &Path) -> Self {
            Self {
                store_path: store_path.to_path_buf(),
                cfg_path: cfg.config_path.clone(),
                user_cfg_path: cfg.user_config_path.clone(),
                plugin_roots: cfg.plugin_roots.clone(),
                builtin_plugin_roots: cfg.builtin_plugin_roots.clone(),
                hook_id: cfg.model_catalog.as_ref().map(|h| Arc::as_ptr(&h.0) as *const () as usize),
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct CheckedDb {
        stamp: SqliteFileStamp,
        lstat: PathMetaStamp,
        rc_id: usize,
        mvp_epoch: u64,
        settings_epoch: u64,
    }

    fn capture_db(store_path: &Path, rc: Option<&UiReadCache>) -> Option<CheckedDb> {
        let (stamp, lstat) = (db_file_stamp(store_path)?, path_lstat_stamp(store_path)?);
        let (rc_id, mvp_epoch, settings_epoch) = rc
            .map(|c| (std::ptr::from_ref(c) as usize, c.mvp_plugins_epoch(), c.settings_epoch()))
            .unwrap_or_default();
        Some(CheckedDb { stamp, lstat, rc_id, mvp_epoch, settings_epoch })
    }

    #[derive(Clone)]
    struct EncodedVariant {
        store_id: String,
        raw: Bytes,
        /// `None` = not yet attempted; `Some(None)` = below threshold / incompressible; `Some(Some(gz))` = gzipped.
        gzip: Option<Option<Bytes>>,
        body_digest: String,
    }

    pub(crate) struct CachedCatalogEntry {
        build_seq: u64,
        store_uid: String,
        schema_version: u64,
        cfg_stamp: ConfigFileStamp,
        user_cfg_stamp: ConfigFileStamp,
        rt_hash: u64,
        manifest_paths: Vec<PathBuf>,
        manifest_stamp: u64,
        models_rev: (bool, u64),
        plugins_rev: (bool, u64),
        extras: Vec<ExtraSourceRev>,
        next_expiry_ms: Option<i64>,
        used_fallback_hook: bool,
        hook_epochs: Option<(usize, u64, u64)>,
        checked_db: Mutex<Option<CheckedDb>>,
        checked_revs: Mutex<Option<(usize, u64, u64)>>,
        base: AggregatedModelCatalog,
        variants: Mutex<[Option<EncodedVariant>; 4]>,
        cached_at: Instant,
    }

    impl CachedCatalogEntry {
        pub(crate) fn project(&self, include_unavailable: bool) -> AggregatedModelCatalog {
            let models: Vec<_> = self.base.all_models.iter()
                .filter(|m| include_unavailable || m.available)
                .cloned()
                .collect();
            let mut src = BTreeSet::new();
            for m in &models {
                src.insert(m.source_plugin.clone());
                src.extend(m.sources.iter().cloned());
            }
            AggregatedModelCatalog {
                models,
                default_model: self.base.default_model.clone(),
                source_plugins: src.into_iter().collect(),
                all_models: self.base.all_models.clone(),
            }
        }

        fn vidx(inc: bool, full: bool) -> usize { (usize::from(inc) << 1) | usize::from(full) }

        fn peek(&self, store_id: &str, inc: bool, full: bool) -> Option<EncodedVariant> {
            self.variants.lock().ok()?.get(Self::vidx(inc, full))?.as_ref()
                .filter(|v| v.store_id == store_id).cloned()
        }

        fn get_or_encode(
            &self, store_id: &str, inc: bool, full: bool, want_gzip: bool,
        ) -> Result<EncodedVariant, String> {
            let idx = Self::vidx(inc, full);
            if let Ok(mut g) = self.variants.lock() {
                if let Some(ref mut hit) = g[idx] {
                    if hit.store_id == store_id {
                        if want_gzip && hit.gzip.is_none() {
                            hit.gzip = Some(crate::asset_pack::gzip_bytes(&hit.raw, flate2::Compression::fast()));
                        }
                        return Ok(hit.clone());
                    }
                }
            }
            let mut cat = self.project(inc);
            let total = cat.all_models.len();
            if !full { for m in &mut cat.models { m.source_links.clear(); } }
            let raw = Bytes::from(
                serde_json::to_vec(&json!({
                    "store_id": store_id, "models": cat.models, "default_model": cat.default_model,
                    "source_plugins": cat.source_plugins, "total_registered": total,
                })).map_err(|e| e.to_string())?,
            );
            let body_digest = hex::encode(&Sha256::digest(&raw)[..16]);
            let gzip = want_gzip.then(|| crate::asset_pack::gzip_bytes(&raw, flate2::Compression::fast()));
            let enc = EncodedVariant { store_id: store_id.into(), raw, gzip, body_digest };
            if let Ok(mut g) = self.variants.lock() { g[idx] = Some(enc.clone()); }
            Ok(enc)
        }

        fn domain_etag(
            &self,
            viewer: &str,
            store_id: &str,
            domain_rev: u64,
            viewer_rev: u64,
            digest: &str,
        ) -> String {
            let qhash = crate::rev_table::compute_domain_qhash(
                store_id,
                &self.store_uid,
                self.schema_version,
                &[("digest", digest)],
            );
            crate::rev_table::format_domain_rev_etag(
                "models",
                &self.store_uid,
                viewer,
                domain_rev,
                viewer_rev,
                &qhash,
            )
        }

        fn non_store_fresh(
            &self, cfg_s: &ConfigFileStamp, ucfg_s: &ConfigFileStamp,
            rt_hash: u64, now_ms: i64, rc: Option<&UiReadCache>,
        ) -> bool {
            if self.cfg_stamp != *cfg_s || self.user_cfg_stamp != *ucfg_s
                || self.rt_hash != rt_hash || self.next_expiry_ms.is_some_and(|e| now_ms >= e)
            {
                return false;
            }
            if self.used_fallback_hook {
                if let (Some((id, me, se)), Some(c)) = (self.hook_epochs, rc) {
                    if std::ptr::from_ref(c) as usize == id
                        && (c.mvp_plugins_epoch() != me || c.settings_epoch() != se)
                    {
                        return false;
                    }
                }
            }
            hash_plugin_registry_paths(&self.manifest_paths) == self.manifest_stamp
        }

        fn store_fresh(&self, store: &Store) -> bool {
            let Ok(sm) = store.sync_meta() else { return false };
            if sm.store_uid != self.store_uid || sm.schema_version != self.schema_version
                || read_models_table_rev(store).ok() != Some(self.models_rev)
                || read_plugins_table_full_rev(store).ok() != Some(self.plugins_rev)
            {
                return false;
            }
            extras_still_match(&self.extras, store)
        }
    }

    fn catalog_cache() -> &'static Mutex<HashMap<CatalogCacheKey, Arc<CachedCatalogEntry>>> {
        static CACHE: OnceLock<Mutex<HashMap<CatalogCacheKey, Arc<CachedCatalogEntry>>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn next_catalog_build_seq() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        SEQ.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    }

    fn read_cache_epochs(rc: Option<&UiReadCache>) -> Option<(usize, u64, u64)> {
        rc.map(|c| (std::ptr::from_ref(c) as usize, c.mvp_plugins_epoch(), c.settings_epoch()))
    }

    pub(crate) fn get_or_build_catalog(
        cfg: &crate::ServerConfig, store: &Store, store_path: &Path, now_ms: i64,
        runtime_objects: &[ObjectDescriptor], rc: Option<&UiReadCache>,
        build: impl FnOnce(&mut CatalogRevTracker) -> Result<(ExecPlugins, AggregatedModelCatalog), String>,
    ) -> Result<Arc<CachedCatalogEntry>, String> {
        let key = CatalogCacheKey::capture(cfg, store_path);
        let cfg_stamp = config_content_stamp(cfg.config_path.as_deref());
        let user_cfg_stamp = config_content_stamp(cfg.user_config_path.as_deref());
        let rt_hash = hash_runtime_objects(runtime_objects);
        let cur_db = capture_db(store_path, rc);
        if let Some(hit) = catalog_cache().lock().ok().and_then(|g| g.get(&key).cloned()) {
            if hit.non_store_fresh(&cfg_stamp, &user_cfg_stamp, rt_hash, now_ms, rc) {
                if cur_db.is_some() && hit.checked_db.lock().ok().and_then(|g| *g) == cur_db {
                    return Ok(hit);
                }
                if hit.store_fresh(store) {
                    if let (Some(db), Ok(mut g)) = (cur_db, hit.checked_db.lock()) { *g = Some(db); }
                    return Ok(hit);
                }
            }
        }
        // Settle idempotent first-call registry/models DDL before fencing pre-build stamps so
        // concurrent config, manifest, or Store writes during `build()` are detected without TOCTOU.
        settle_catalog_tables(cfg, store, now_ms);
        let build_seq = next_catalog_build_seq();
        let pre_cfg = config_content_stamp(cfg.config_path.as_deref());
        let pre_ucfg = config_content_stamp(cfg.user_config_path.as_deref());
        let pre_epochs = read_cache_epochs(rc);
        let pre_plugin_paths: Option<Vec<PathBuf>> = store
            .try_table_query::<PluginRecord>(TableQuery::new())
            .ok()
            .map(|rs| rs.into_iter().filter(|r| !r.path.is_empty()).map(|r| PathBuf::from(r.path)).collect());
        let pre_manifest_paths = collect_manifest_watch_paths(
            cfg, store, true, pre_plugin_paths.as_deref().unwrap_or(&[]),
        );
        let pre_manifest_content = hash_manifest_contents(&pre_manifest_paths);
        let pre_db = capture_db(store_path, rc);
        let pre_sm = store.sync_meta().ok();
        let pre_models = read_models_table_rev(store).ok();
        let pre_plugins = read_plugins_table_full_rev(store).ok();

        let mut rev = CatalogRevTracker::default();
        let (plugins, base) = build(&mut rev)?;

        // Capture `post_db` strictly BEFORE reading post-build Store revisions so any write
        // landing after the revision checks has a newer WAL stamp than `checked_db`.
        let post_db = capture_db(store_path, rc);
        let post_sm = store.sync_meta().ok();
        let post_models = read_models_table_rev(store).ok();
        let post_plugins = read_plugins_table_full_rev(store).ok();
        let post_cfg = config_content_stamp(cfg.config_path.as_deref());
        let post_ucfg = config_content_stamp(cfg.user_config_path.as_deref());
        let post_epochs = read_cache_epochs(rc);
        let extras_ok = !rev.had_error
            && (post_db.is_some() && post_db == pre_db || extras_still_match(&rev.extras, store));
        let mut extra_paths = pre_plugin_paths.clone().unwrap_or_default();
        extra_paths.extend(
            plugins.specs().iter().filter(|s| !s.root_dir.as_os_str().is_empty()).map(|s| s.root_dir.clone()),
        );
        let manifest_paths = collect_manifest_watch_paths(cfg, store, !rev.models_nonempty, &extra_paths);
        let pre_watch_set: BTreeSet<&PathBuf> = pre_manifest_paths.iter().collect();
        let manifest_stamp = hash_plugin_registry_paths(&manifest_paths);
        let manifests_stable = pre_plugin_paths.is_some()
            && manifest_paths.iter().all(|p| pre_watch_set.contains(p))
            && hash_manifest_contents(&pre_manifest_paths) == pre_manifest_content;
        let cacheable = match (&pre_sm, &post_sm, post_models, post_plugins) {
            (Some(a), Some(b), Some(mr), Some(pr)) => {
                !b.store_uid.is_empty()
                    && a.store_uid == b.store_uid
                    && a.schema_version == b.schema_version
                    && pre_models == Some(mr)
                    && pre_plugins == Some(pr)
                    && post_cfg == pre_cfg
                    && post_ucfg == pre_ucfg
                    && post_epochs == pre_epochs
                    && manifests_stable
                    && extras_ok
            }
            _ => false,
        };
        let (store_uid, schema_version) =
            post_sm.map(|m| (m.store_uid, m.schema_version)).unwrap_or_default();
        let checked_db = if cacheable
            && post_db.is_some()
            && (post_db == pre_db || capture_db(store_path, rc) == post_db)
        {
            post_db
        } else {
            None
        };
        let entry = Arc::new(CachedCatalogEntry {
            build_seq,
            store_uid,
            schema_version,
            cfg_stamp: pre_cfg,
            user_cfg_stamp: pre_ucfg,
            rt_hash,
            manifest_paths,
            manifest_stamp,
            models_rev: post_models.unwrap_or((false, 0)),
            plugins_rev: post_plugins.unwrap_or((false, 0)),
            extras: rev.extras,
            next_expiry_ms: rev.next_expiry_ms,
            used_fallback_hook: rev.used_fallback_hook,
            hook_epochs: pre_epochs,
            checked_db: Mutex::new(checked_db),
            checked_revs: Mutex::new(None),
            base,
            variants: Mutex::new([None, None, None, None]),
            cached_at: Instant::now(),
        });
        if cacheable {
            if let Ok(mut g) = catalog_cache().lock() {
                if read_cache_epochs(rc) == pre_epochs
                    && g.get(&key).is_none_or(|cur| cur.build_seq < build_seq)
                {
                    if !g.contains_key(&key) && g.len() >= MAX_CATALOG_CACHE_ENTRIES {
                        if let Some(k) = g.iter().min_by_key(|(_, e)| e.cached_at).map(|(k, _)| k.clone()) {
                            g.remove(&k);
                        }
                    }
                    g.insert(key, Arc::clone(&entry));
                }
            }
        }
        Ok(entry)
    }

    /// Serves `GET /api/models/catalog`, pre-checking `If-None-Match` against the revision-keyed
    /// cache before touching the blocking pool or recomputing the catalog (`M0.3`).
    pub(crate) async fn serve_cached_model_catalog(
        state: &AppState, sid: Option<&str>, method: &Method,
        headers: &HeaderMap, auth: Option<&crate::auth::AuthContext>,
        opts: (bool, bool),
        build: impl FnOnce(
                &crate::ServerConfig, &Store, &Path, i64, &[ObjectDescriptor], &mut CatalogRevTracker,
            ) -> Result<(ExecPlugins, AggregatedModelCatalog), String>
            + Send + 'static,
    ) -> Result<Response, ApiErr> {
        let (include_unavailable, full_detail) = opts;
        let runtime_objects = state.plugin_host.object_descriptors();
        let target = crate::multistore::resolve_target_store(state, sid)?;
        let rev_tbl = state
            .rev_hub
            .get_or_register(&target.store_id, &target.store_path);
        let tbl_id = Arc::as_ptr(&rev_tbl) as usize;
        let now_ms = impromptu_store::epoch_now_ms();
        let viewer = compute_viewer_etag_scope(&state.cfg, headers, auth);
        let principal = crate::rev_table::resolve_viewer_principal(&state.cfg, headers, auth);
        let vrev = rev_tbl.viewer_rev(&principal, "models");
        let is_read = *method == Method::GET || *method == Method::HEAD;
        let want_gzip = is_read && crate::asset_pack::accepts_gzip(headers);
        let key = CatalogCacheKey::capture(&state.cfg, &target.store_path);
        if let Some(hit) = catalog_cache().lock().ok().and_then(|g| g.get(&key).cloned()) {
            let cfg_s = config_content_stamp(state.cfg.config_path.as_deref());
            let ucfg_s = config_content_stamp(state.cfg.user_config_path.as_deref());
            let rt_h = hash_runtime_objects(&runtime_objects);
            let rc = state.read_cache.as_ref();
            let drev = rev_tbl.core_rev(crate::rev_table::CoreDomain::Models);
            let prev = rev_tbl.core_rev(crate::rev_table::CoreDomain::Plugins);
            let rev_fresh = rev_tbl.is_in_memory_fresh(false, false)
                && hit.checked_revs.lock().ok().and_then(|g| *g) == Some((tbl_id, drev, prev))
                && rev_tbl.meta_snapshot().schema_version == hit.schema_version;
            let db_fresh = if rev_fresh {
                true
            } else {
                let cur_db = capture_db(&target.store_path, Some(rc));
                cur_db.is_some() && hit.checked_db.lock().ok().and_then(|g| *g) == cur_db
            };
            if db_fresh && hit.non_store_fresh(&cfg_s, &ucfg_s, rt_h, now_ms, Some(rc)) {
                if let Some(var) = hit.peek(&target.store_id, include_unavailable, full_detail) {
                    let etag = hit.domain_etag(&viewer, &target.store_id, drev, vrev, &var.body_digest);
                    if is_read && if_none_match_weak(headers, &etag) {
                        return Ok(build_private_weak_etag_response(method, headers, etag, Bytes::new(), None));
                    }
                    if !want_gzip || var.gzip.is_some() {
                        return Ok(build_private_weak_etag_response(
                            method, headers, etag, var.raw, var.gzip.flatten(),
                        ));
                    }
                }
            }
        }
        let rev_tbl = crate::rev_table::ensure_rev_table_fresh(state, &target, false, true).await?;
        let drev_pre = rev_tbl.core_rev(crate::rev_table::CoreDomain::Models);
        let prev_pre = rev_tbl.core_rev(crate::rev_table::CoreDomain::Plugins);
        let vrev = rev_tbl.viewer_rev(&principal, "models");
        let (cfg, rc, hdrs) = (state.cfg.clone(), Arc::clone(&state.read_cache), headers.clone());
        let (etag, raw, gzip) = blocking(move || {
            let entry = get_or_build_catalog(
                &cfg, &target.store, &target.store_path, now_ms, &runtime_objects, Some(rc.as_ref()),
                |rev| build(&cfg, &target.store, &target.store_path, now_ms, &runtime_objects, rev),
            ).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            if let Ok(mut g) = entry.checked_revs.lock() {
                *g = Some((tbl_id, drev_pre, prev_pre));
            }
            if let Some(var) = entry.peek(&target.store_id, include_unavailable, full_detail) {
                let etag =
                    entry.domain_etag(&viewer, &target.store_id, drev_pre, vrev, &var.body_digest);
                if is_read && if_none_match_weak(&hdrs, &etag) {
                    return Ok::<_, ApiErr>((etag, Bytes::new(), None));
                }
            }
            let var = entry.get_or_encode(&target.store_id, include_unavailable, full_detail, want_gzip)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let etag =
                entry.domain_etag(&viewer, &target.store_id, drev_pre, vrev, &var.body_digest);
            Ok((etag, var.raw, var.gzip.flatten()))
        }).await?;
        Ok(build_private_weak_etag_response(method, headers, etag, raw, gzip))
    }
}

pub(crate) fn build_json_etag_response(
    method: &axum::http::Method,
    req_headers: &HeaderMap,
    raw: axum::body::Bytes,
    precomputed_gzip: Option<axum::body::Bytes>,
) -> axum::response::Response {
    let strong_etag = compute_bundle_etag(&raw);
    let not_modified = if_none_match_hit(req_headers, &strong_etag);
    let want_gzip = *method == axum::http::Method::GET && crate::asset_pack::accepts_gzip(req_headers);
    let gz = if want_gzip && !not_modified && *method != axum::http::Method::HEAD {
        precomputed_gzip.or_else(|| crate::asset_pack::gzip_bytes(&raw, flate2::Compression::fast()))
    } else {
        None
    };
    let use_gzip = want_gzip && gz.is_some();
    let (wire_bytes, etag) = match gz {
        Some(g) => (g, format!("W/{strong_etag}")),
        None => (raw, if want_gzip && not_modified { format!("W/{strong_etag}") } else { strong_etag }),
    };
    let byte_len = wire_bytes.len();
    let body = if not_modified || *method == axum::http::Method::HEAD {
        axum::body::Body::empty()
    } else {
        axum::body::Body::from(wire_bytes)
    };
    let mut resp = axum::response::Response::new(body);
    *resp.status_mut() = if not_modified { StatusCode::NOT_MODIFIED } else { StatusCode::OK };
    let h = resp.headers_mut();
    if !not_modified {
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(byte_len));
        if use_gzip {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
    }
    h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    resp
}

pub(crate) fn if_none_match_hit(headers: &HeaderMap, etag: &str) -> bool {
    let Some(raw) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let want = etag.trim();
    raw.split(',').any(|part| {
        let p = part.trim();
        p == "*" || p == want || p.strip_prefix("W/").is_some_and(|w| w.trim() == want)
    })
}

const MAX_UI_DOC_BYTES: u64 = 4 * 1024 * 1024;

/// Loads a generated `ui/dist/<file_name>` doc from `frontend_dir` using `asset_pack`'s confined
/// non-symlink traversal. Falls back to `embedded` only when no on-disk file exists; fails closed on
/// symlinked, oversized, unreadable, or non-UTF-8 overrides.
fn load_ui_dist_doc(
    frontend_dir: Option<&std::path::Path>,
    file_name: &str,
    embedded: &'static str,
) -> Result<std::borrow::Cow<'static, str>, String> {
    if let Some(dir) = frontend_dir {
        let segs = ["dist", file_name];
        for root in crate::asset_pack::ui_roots_for_frontend_dir(dir) {
            match crate::asset_pack::read_confined_file_checked(&root, &segs, MAX_UI_DOC_BYTES) {
                Ok(None) => continue,
                Ok(Some(bytes)) => {
                    let text = String::from_utf8(bytes)
                        .map_err(|e| format!("dist/{file_name} is not valid UTF-8: {e}"))?;
                    return Ok(std::borrow::Cow::Owned(text));
                }
                Err(reason) => return Err(format!("invalid dist/{file_name}: {reason}")),
            }
        }
    }
    Ok(std::borrow::Cow::Borrowed(embedded))
}

fn ui_dist_doc_response(
    headers: &HeaderMap,
    content_type: &'static str,
    loaded: Result<std::borrow::Cow<'static, str>, String>,
) -> Response {
    let body = match loaded {
        Ok(body) => body,
        Err(err) => {
            eprintln!("[impromptu-ui] generated doc error: {err}");
            return (
                StatusCode::FORBIDDEN,
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/plain; charset=utf-8"),
                    ),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                    (
                        header::X_CONTENT_TYPE_OPTIONS,
                        HeaderValue::from_static("nosniff"),
                    ),
                ],
                "invalid generated doc override",
            )
                .into_response();
        }
    };
    let etag = compute_bundle_etag(body.as_bytes());
    let etag_hdr =
        HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"0\""));
    let cc_hdr = HeaderValue::from_static("no-cache");
    if if_none_match_hit(headers, &etag) {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::CACHE_CONTROL, cc_hdr),
                (header::ETAG, etag_hdr),
                (
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                ),
            ],
            Body::empty(),
        )
            .into_response();
    }
    let bytes = match body {
        std::borrow::Cow::Borrowed(s) => Body::from(s),
        std::borrow::Cow::Owned(s) => Body::from(s),
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CACHE_CONTROL, cc_hdr),
            (header::ETAG, etag_hdr),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        bytes,
    )
        .into_response()
}

async fn handle_llms_txt(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let overlay = crate::asset_pack::UiAssetOverlay::from_config(&s.cfg);
    let effective_ui = overlay.effective_ui_dir();
    let body = load_ui_dist_doc(
        effective_ui.as_deref(),
        "llms.txt",
        crate::asset_pack::embedded_llms_txt(),
    );
    ui_dist_doc_response(&headers, "text/plain; charset=utf-8", body)
}

async fn handle_custom_elements_json(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let overlay = crate::asset_pack::UiAssetOverlay::from_config(&s.cfg);
    let effective_ui = overlay.effective_ui_dir();
    let body = load_ui_dist_doc(
        effective_ui.as_deref(),
        "custom-elements.json",
        crate::asset_pack::embedded_custom_elements_json(),
    );
    ui_dist_doc_response(&headers, "application/json", body)
}

pub(crate) const SW_VERSION_PLACEHOLDER: &str = "__IMP_UI_VERSION__";
pub(crate) const SW_INSTANCE_ID_PLACEHOLDER: &str = "__IMP_INSTANCE_ID__";
pub(crate) const SW_BASE_PATH_PLACEHOLDER: &str = "__IMP_BASE_PATH__";
const READYZ_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
/// Maximum time `/readyz` stays gated on Phase 1 `/api/boot` prewarm before opening anyway.
const READYZ_BOOT_WARM_GATE_TIMEOUT: Duration = Duration::from_secs(15);
/// Per-probe wait inside `/readyz` while Phase 1 prewarm is running; combined with
/// `READYZ_PROBE_TIMEOUT` (1.5s) this stays comfortably below `wait-ready`'s 3s request timeout.
const READYZ_BOOT_WARM_PROBE_WAIT: Duration = Duration::from_secs(1);

/// Returns the current `ui_version`. When `IMP_UI_ASSETS_ROOT` is configured, recomputes the
/// stat-cached fingerprint on demand and bumps `frontend_gen` immediately if it changed so
/// `/readyz`, `/healthz`, `/api/state`, and SSE `frontend_reload` never lag behind an atomic swap.
pub(crate) async fn refresh_ui_version(s: &AppState) -> String {
    if s.cfg.ui_assets_root.is_none() {
        let gen = *s.frontend_gen.borrow();
        if let Some((cached_gen, ver)) =
            crate::services::rw_read(&s.read_cache.ui_version).as_ref()
        {
            if *cached_gen == gen {
                return ver.clone();
            }
        }
        let ver = crate::hot_reload::compute_ui_build_fingerprint(&s.cfg).ui_build_id;
        *crate::services::rw_write(&s.read_cache.ui_version) = Some((gen, ver.clone()));
        return ver;
    }
    let scope = UiWatchScope::from_server_config(&s.cfg);
    let ver = match tokio::task::spawn_blocking(move || {
        crate::hot_reload::compute_ui_build_fingerprint_scope(&scope).ui_build_id
    })
    .await
    {
        Ok(v) => v,
        Err(_) => crate::hot_reload::compute_ui_build_fingerprint(&s.cfg).ui_build_id,
    };
    let mut slot = crate::services::rw_write(&s.read_cache.ui_version);
    let changed = slot.as_ref().is_some_and(|(_, prev)| prev != &ver);
    let gen = if changed {
        let mut next_gen = 0;
        s.frontend_gen.send_modify(|g| {
            *g = g.saturating_add(1);
            next_gen = *g;
        });
        next_gen
    } else {
        *s.frontend_gen.borrow()
    };
    *slot = Some((gen, ver.clone()));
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
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let ui_version = refresh_ui_version(&s).await;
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

async fn wait_for_boot_warm(
    boot_warm: &watch::Sender<bool>,
    stop: &CancellationToken,
    max_wait: Duration,
) -> bool {
    if *boot_warm.borrow() {
        return true;
    }
    let mut rx = boot_warm.subscribe();
    tokio::select! {
        () = stop.cancelled() => false,
        res = tokio::time::timeout(max_wait, rx.wait_for(|&warm| warm)) => {
            res.is_ok_and(|r| r.is_ok())
        }
    }
}

async fn evaluate_readyz(
    store: Store,
    boot_warm: &watch::Sender<bool>,
    stop: &CancellationToken,
    warm_wait: Duration,
) -> (StatusCode, bool, bool) {
    let alive = !stop.is_cancelled();
    let store_ok = if alive {
        probe_store_ready(store).await
    } else {
        false
    };
    let warm = if alive && store_ok {
        wait_for_boot_warm(boot_warm, stop, warm_wait).await
    } else {
        false
    };
    let ok = alive && !stop.is_cancelled() && store_ok && warm;
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, ok, store_ok)
}

/// Unauthenticated readiness probe (`GET /readyz`) checking Store `head_seq()` and Phase 1
/// `/api/boot` prewarm (O(1) once warm; returns `503` with `store_ok: true` while warming).
async fn handle_readyz(State(s): State<AppState>) -> Response {
    let store = s.active.borrow().store.clone();
    let (status, ok, store_ok) =
        evaluate_readyz(store, &s.boot_warm, &s.stop, READYZ_BOOT_WARM_PROBE_WAIT).await;
    let ui_version = refresh_ui_version(&s).await;
    probe_json_response(status, ok, store_ok, &s.boot_id, &ui_version)
}

/// Current server/UI discovery protocol major version (`specs/mobile-native.md` §3.1).
pub const DISCOVERY_PROTOCOL_VERSION: u32 = 1;
/// Minimum compatible client discovery protocol major version (`specs/mobile-native.md` §3.1).
pub const DISCOVERY_MIN_PROTOCOL_VERSION: u32 = 1;

/// Capabilities implemented by this server build (intentionally static so unauthenticated
/// discovery never leaks installed/enabled plugin inventory).
const DISCOVERY_CAPABILITIES: &[&str] = &[
    "ops.dedupe_v1",
    "frame.cap_v1",
    "blobs.v1",
    "feedback.v1",
];

const DISCOVERY_CAPABILITIES_DEVICE_AUTH: &[&str] = &[
    "ops.dedupe_v1",
    "auth.device_tokens",
    "auth.session_bridge",
    "frame.cap_v1",
    "blobs.v1",
    "feedback.v1",
];

#[derive(serde::Serialize)]
struct HelloLimits {
    max_blob_bytes: usize,
    sse_max_gap: u64,
}

#[derive(serde::Serialize)]
struct HelloPush {
    enabled: bool,
    modes: &'static [&'static str],
    webpush_vapid_pubkey: Option<&'static str>,
}

#[derive(serde::Serialize)]
struct HelloResponse {
    service: &'static str,
    instance_id: String,
    display_name: Option<String>,
    protocol_version: u32,
    min_protocol_version: u32,
    ui_version: String,
    asset_manifest_hash: String,
    schema_version: u64,
    min_client_schema: u64,
    base_path: String,
    auth_modes: Vec<&'static str>,
    capabilities: &'static [&'static str],
    limits: HelloLimits,
    push: HelloPush,
    oidc: Option<serde_json::Value>,
}

/// Shared unauthenticated discovery & capability handshake handler (`GET /.well-known/impromptu`
/// and `GET /api/hello`, `specs/mobile-native.md` §3.1). Emits `Cache-Control: no-store` and exposes zero
/// secrets, filesystem paths, user handles, store UIDs/data, or plugin inventory.
async fn handle_hello(State(s): State<AppState>) -> Response {
    let store = s.active.borrow().store.clone();
    let overlay = s.cfg.ui_asset_overlay();
    let meta_res = tokio::time::timeout(
        READYZ_PROBE_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            let schema_version = store.sync_meta().ok()?.schema_version;
            let manifest = crate::asset_pack::load_asset_manifest_for_overlay(&overlay).ok()?;
            Some((schema_version, manifest.asset_manifest_hash.clone()))
        }),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .flatten();
    let Some((schema_version, asset_manifest_hash)) = meta_res else {
        return json_ok(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "ok": false, "error": "discovery metadata unavailable" }),
        );
    };
    let ui_version = refresh_ui_version(&s).await;
    let has_device_auth = s.device_auth.is_some();
    let mut auth_modes = Vec::with_capacity(3);
    if has_device_auth {
        auth_modes.push("device_pair");
    }
    if s.cfg.auth_token.is_some() || has_device_auth {
        auth_modes.push("bearer_token");
        auth_modes.push("cookie");
    }
    let capabilities = if has_device_auth {
        DISCOVERY_CAPABILITIES_DEVICE_AUTH
    } else {
        DISCOVERY_CAPABILITIES
    };
    json_ok(
        StatusCode::OK,
        HelloResponse {
            service: "impromptu",
            instance_id: s.instance_id.clone(),
            display_name: s.cfg.instance_name.clone(),
            protocol_version: DISCOVERY_PROTOCOL_VERSION,
            min_protocol_version: DISCOVERY_MIN_PROTOCOL_VERSION,
            ui_version,
            asset_manifest_hash,
            schema_version,
            min_client_schema: crate::asset_pack::MIN_CLIENT_SCHEMA_VERSION,
            base_path: s.cfg.base_path.clone(),
            auth_modes,
            capabilities,
            limits: HelloLimits {
                max_blob_bytes: crate::api_blobs::MAX_BLOB_BYTES,
                sse_max_gap: crate::sse::DEFAULT_SSE_RESYNC_MAX_GAP,
            },
            push: HelloPush {
                enabled: false,
                modes: &[],
                webpush_vapid_pubkey: None,
            },
            oidc: None,
        },
    )
}

fn build_guardrails_redirect_location(query: Option<&str>) -> String {
    let mut loc = String::from("/?view=guardrails");
    let Some(q) = query else {
        return loc;
    };
    let is_safe_query_byte = |b: u8| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'%'
                    | b'!'
                    | b'$'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
                    | b'/'
                    | b'?'
            )
    };
    for pair in q.split('&') {
        if pair.is_empty() || !pair.bytes().all(is_safe_query_byte) {
            continue;
        }
        let (key, val) = pair.split_once('=').unwrap_or((pair, ""));
        if key == "view" || key == "token" || (key == "layout" && val == "mvp") {
            continue;
        }
        loc.push('&');
        loc.push_str(pair);
    }
    loc
}

/// Canonical `GET | HEAD /guardrails` -> `303 See Other` `/?view=guardrails` (preserving extra
/// non-`layout=mvp` deep-link parameters such as `window` and `focus`).
async fn handle_guardrails_redirect(
    State(s): State<AppState>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiErr> {
    let location = crate::settings::prefix_base_path(
        &s.cfg.base_path,
        &build_guardrails_redirect_location(uri.query()),
    );
    let loc_hdr = HeaderValue::from_str(&location).map_err(|_| {
        ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid redirect location".into(),
        )
    })?;
    Ok((
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, loc_hdr),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response())
}

/// Canonical sRGB `--imp-surface-1` hex for `(theme, dark, more_contrast)`
/// matching `ui/theme/theme.ts` `THEME_BOOTSTRAP_SCRIPT`.
pub(crate) fn surface1_hex(theme: &str, dark: bool, more_contrast: bool) -> &'static str {
    if more_contrast {
        return if dark { "#050607" } else { "#ffffff" };
    }
    match (theme, dark) {
        ("warm-paper", true) => "#17130f",
        ("warm-paper", false) => "#f7f3ed",
        ("terminal", true) => "#0c1110",
        ("terminal", false) => "#f2f5f4",
        ("terminal-one-dark", true) => "#282c34",
        ("terminal-one-dark", false) => "#f3f4f6",
        (_, true) => "#101012",
        (_, false) => "#fbfbfa",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedServerUiTheme {
    pub theme: &'static str,
    pub scheme_pref: &'static str,
    pub contrast_pref: &'static str,
    pub color_scheme_meta: &'static str,
    pub surface1_hex: &'static str,
    pub manifest_href: String,
    pub logo: crate::logo::LogoColors,
    pub live_favicon: crate::logo::LogoColors,
    pub logo_overrides: crate::logo::LogoColorOverrides,
}

impl ResolvedServerUiTheme {
    pub(crate) fn apply_server_logo_config(&mut self, cfg: &crate::ServerConfig) {
        let overrides = crate::logo::resolve_server_logo_overrides(cfg);
        let eff_scheme = if self.color_scheme_meta == "light" { "light" } else { "dark" };
        let eff_contrast =
            if matches!(self.surface1_hex, "#050607" | "#ffffff") { "more" } else { "normal" };
        self.logo = overrides.resolve();
        self.live_favicon = overrides.resolve_for_theme(self.theme, eff_scheme, eff_contrast);
        self.logo_overrides = overrides;
    }
}

fn normalize_builtin_theme(raw: &str) -> &'static str {
    match raw.trim() {
        "default" => "default",
        "warm-paper" => "warm-paper",
        "terminal" => "terminal",
        "terminal-one-dark" => "terminal-one-dark",
        _ => crate::settings::DEFAULT_UI_THEME_ID,
    }
}

fn normalize_scheme_pref(raw: &str) -> &'static str {
    match raw.trim() {
        "light" => "light",
        "dark" => "dark",
        _ => "system",
    }
}

fn normalize_contrast_pref(raw: &str) -> &'static str {
    match raw.trim() {
        "normal" => "normal",
        "more" => "more",
        _ => "system",
    }
}

fn parse_imp_theme_cookie(
    headers: Option<&HeaderMap>,
) -> Option<(&'static str, &'static str, &'static str, Option<bool>)> {
    let headers = headers?;
    for hv in headers.get_all(header::COOKIE) {
        let Ok(raw) = hv.to_str() else { continue };
        for pair in raw.split(';') {
            let Some((k, v)) = pair.trim().split_once('=') else {
                continue;
            };
            if k.trim() != "imp_theme" {
                continue;
            }
            let parts: Vec<&str> = v.trim().split('.').collect();
            if parts.len() != 3 && parts.len() != 4 {
                continue;
            }
            let theme = match parts[0] {
                "default" => "default",
                "warm-paper" => "warm-paper",
                "terminal" => "terminal",
                "terminal-one-dark" => "terminal-one-dark",
                _ => continue,
            };
            let scheme = match parts[1] {
                "light" => "light",
                "dark" => "dark",
                "system" => "system",
                _ => continue,
            };
            let contrast = match parts[2] {
                "normal" => "normal",
                "more" => "more",
                "system" => "system",
                _ => continue,
            };
            let eff_dark = match parts.get(3).copied() {
                None => None,
                Some("d") => Some(true),
                Some("l") => Some(false),
                Some(_) => continue,
            };
            return Some((theme, scheme, contrast, eff_dark));
        }
    }
    None
}

/// Compact cache key covering the request headers read by [`resolve_server_ui_theme`] (pair with
/// [`crate::tasks_cache::TasksConfigStamp`] so config/bundle/user theme & logo edits invalidate).
pub(crate) fn request_theme_cache_key(headers: &HeaderMap) -> String {
    let ck = parse_imp_theme_cookie(Some(headers));
    let ch = headers
        .get("sec-ch-prefers-color-scheme")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().trim_matches('"').to_ascii_lowercase())
        .unwrap_or_default();
    match ck {
        Some((t, s, c, d)) => format!("{t}.{s}.{c}.{d:?}|{ch}"),
        None => format!("-|{ch}"),
    }
}

/// Resolves the canonical SSR + PWA manifest theme state from (in descending priority):
/// explicit query overrides (`?theme=&scheme=&contrast=`), sanitized `imp_theme` browser
/// cookie (persisted across runtime switches), and `[ui]` config in `config.toml`.
pub(crate) fn resolve_server_ui_theme(
    cfg_path: Option<&std::path::Path>,
    headers: Option<&HeaderMap>,
    query: Option<&str>,
) -> ResolvedServerUiTheme {
    let ui = crate::settings::load_ui_config(cfg_path).ok();
    let mut theme = ui
        .as_ref()
        .and_then(|c| c.theme.as_deref())
        .map(normalize_builtin_theme)
        .unwrap_or(crate::settings::DEFAULT_UI_THEME_ID);
    let mut scheme_pref = ui
        .as_ref()
        .and_then(|c| c.color_scheme.as_deref())
        .map(normalize_scheme_pref)
        .unwrap_or(crate::settings::DEFAULT_UI_COLOR_SCHEME);
    let mut contrast_pref = ui
        .as_ref()
        .and_then(|c| c.contrast.as_deref())
        .map(normalize_contrast_pref)
        .unwrap_or("system");
    let mut cookie_eff_dark: Option<bool> = None;

    if let Some((ct, cs, cc, ce)) = parse_imp_theme_cookie(headers) {
        theme = ct;
        scheme_pref = cs;
        contrast_pref = cc;
        cookie_eff_dark = ce;
    }

    if let Some(q) = query {
        for pair in q.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            match k {
                "theme" if !v.trim().is_empty() => theme = normalize_builtin_theme(v),
                "scheme" if !v.trim().is_empty() => scheme_pref = normalize_scheme_pref(v),
                "contrast" if !v.trim().is_empty() => contrast_pref = normalize_contrast_pref(v),
                _ => {}
            }
        }
    }

    let ch_dark = headers
        .and_then(|h| h.get("sec-ch-prefers-color-scheme"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            let clean = s.trim().trim_matches('"');
            if clean.eq_ignore_ascii_case("dark") {
                Some(true)
            } else if clean.eq_ignore_ascii_case("light") {
                Some(false)
            } else {
                None
            }
        });

    let effective_dark = match scheme_pref {
        "dark" => true,
        "light" => false,
        _ => ch_dark.or(cookie_eff_dark).unwrap_or(false),
    };
    let effective_scheme = if effective_dark { "dark" } else { "light" };
    let more_contrast = contrast_pref == "more";
    let effective_contrast = if more_contrast { "more" } else { "normal" };
    let color_scheme_meta = match scheme_pref {
        "light" => "light",
        "dark" => "dark",
        _ => "light dark",
    };
    let hex = surface1_hex(theme, effective_dark, more_contrast);
    let manifest_href = if theme == crate::settings::DEFAULT_UI_THEME_ID
        && scheme_pref == crate::settings::DEFAULT_UI_COLOR_SCHEME
        && effective_dark
        && !more_contrast
    {
        "/manifest.webmanifest".to_string()
    } else {
        format!(
                "/manifest.webmanifest?theme={theme}&scheme={effective_scheme}&contrast={effective_contrast}"
            )
    };

    let logo_overrides = crate::logo::resolve_logo_overrides_from_path(cfg_path);
    let logo = logo_overrides.resolve();
    let live_favicon =
        logo_overrides.resolve_for_theme(theme, effective_scheme, effective_contrast);

    ResolvedServerUiTheme {
        theme,
        scheme_pref,
        contrast_pref,
        color_scheme_meta,
        surface1_hex: hex,
        manifest_href,
        logo,
        live_favicon,
        logo_overrides,
    }
}

fn render_themed_manifest(
    raw: &[u8],
    cfg_path: Option<&std::path::Path>,
    logo: crate::logo::LogoColors,
    headers: Option<&HeaderMap>,
    query: Option<&str>,
    base_path: &str,
) -> Vec<u8> {
    let resolved = resolve_server_ui_theme(cfg_path, headers, query);
    let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return raw.to_vec();
    };
    if let Some(obj) = val.as_object_mut() {
        let hex = resolved.surface1_hex;
        obj.insert(
            "background_color".into(),
            serde_json::Value::String(hex.into()),
        );
        obj.insert("theme_color".into(), serde_json::Value::String(hex.into()));
        if !base_path.is_empty() {
            for key in ["id", "start_url", "scope"] {
                if let Some(v) = obj.get_mut(key) {
                    if let Some(s) = v.as_str().filter(|s| s.starts_with('/')) {
                        *v = serde_json::Value::String(crate::settings::prefix_base_path(
                            base_path, s,
                        ));
                    }
                }
            }
        }
        let logo_v = logo.cache_key();
        if let Some(icons) = obj.get_mut("icons").and_then(serde_json::Value::as_array_mut) {
            for icon in icons {
                if let Some(src_val) = icon.get_mut("src") {
                    if let Some(src) = src_val.as_str() {
                        let base = src.split('?').next().unwrap_or(src);
                        if crate::logo::LogoAsset::from_path(base).is_some() {
                            *src_val = serde_json::Value::String(format!(
                                "{base_path}{base}?v={logo_v}"
                            ));
                        } else if !base_path.is_empty() && src.starts_with('/') {
                            *src_val = serde_json::Value::String(
                                crate::settings::prefix_base_path(base_path, src),
                            );
                        }
                    }
                }
            }
        }
        if let Ok(out) = serde_json::to_vec_pretty(&val) {
            return out;
        }
    }
    raw.to_vec()
}

const READ_PROJECT_MAX_REQ_BYTES: usize = 1024 * 1024;
const READ_PROJECT_MAX_RESP_BYTES: usize = 64 * 1024 * 1024;
const READ_PROJECT_BLOCKING_THRESHOLD: usize = 64 * 1024;
const READ_PROJECT_MAX_PATHS: usize = 32;
const READ_PROJECT_MAX_PATH_LEN: usize = 128;
const READ_PROJECT_MAX_SEGMENTS: usize = 4;

enum ReadBodyProjection {
    Single(Vec<Vec<String>>),
    Snapshot(Vec<Vec<Vec<String>>>),
}

impl ReadBodyProjection {
    fn is_empty(&self) -> bool {
        match self {
            Self::Single(paths) => paths.is_empty(),
            Self::Snapshot(slots) => slots.iter().all(Vec::is_empty),
        }
    }
}

fn take_nodes_omit_body(
    read: &mut serde_json::Value,
    stripped: &mut bool,
) -> Result<Vec<Vec<String>>, String> {
    let Some(nodes) = read.get_mut("Nodes").and_then(serde_json::Value::as_object_mut) else {
        return Ok(Vec::new());
    };
    let Some(raw) = nodes.remove("omit_body") else {
        return Ok(Vec::new());
    };
    *stripped = true;
    let Some(items) = raw.as_array() else {
        return Err("invalid read JSON: Nodes.omit_body must be an array of strings".to_string());
    };
    if items.len() > READ_PROJECT_MAX_PATHS {
        return Err(format!(
            "invalid read JSON: Nodes.omit_body exceeds {READ_PROJECT_MAX_PATHS} paths"
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(path) = item.as_str() else {
            return Err(
                "invalid read JSON: Nodes.omit_body entries must be non-empty strings".to_string(),
            );
        };
        if path.is_empty() || path.len() > READ_PROJECT_MAX_PATH_LEN {
            return Err(format!(
                "invalid read JSON: Nodes.omit_body path length must be 1..={READ_PROJECT_MAX_PATH_LEN}"
            ));
        }
        let segs: Vec<String> = path.split('.').map(str::to_owned).collect();
        if segs.len() > READ_PROJECT_MAX_SEGMENTS || segs.iter().any(String::is_empty) {
            return Err(format!(
                "invalid read JSON: Nodes.omit_body path '{path}' must have 1..={READ_PROJECT_MAX_SEGMENTS} non-empty segments"
            ));
        }
        out.push(segs);
    }
    Ok(out)
}

fn extract_read_projection(
    req: &mut serde_json::Value,
) -> Result<(Option<ReadBodyProjection>, bool), String> {
    let mut stripped = false;
    if let Some(reads) = req
        .get_mut("Snapshot")
        .and_then(|s| s.get_mut("reads"))
        .and_then(serde_json::Value::as_array_mut)
    {
        let mut slots = Vec::with_capacity(reads.len());
        for read in reads {
            slots.push(take_nodes_omit_body(read, &mut stripped)?);
        }
        let proj = ReadBodyProjection::Snapshot(slots);
        return Ok(((!proj.is_empty()).then_some(proj), stripped));
    }
    let paths = take_nodes_omit_body(req, &mut stripped)?;
    let proj = ReadBodyProjection::Single(paths);
    Ok(((!proj.is_empty()).then_some(proj), stripped))
}

fn remove_body_path(body: &mut serde_json::Value, path: &[String]) -> bool {
    let Some((last, parents)) = path.split_last() else {
        return false;
    };
    let mut cur = body;
    for seg in parents {
        let Some(next) = cur.as_object_mut().and_then(|m| m.get_mut(seg)) else {
            return false;
        };
        cur = next;
    }
    cur.as_object_mut().is_some_and(|m| m.remove(last).is_some())
}

fn strip_nodes_body(result: &mut serde_json::Value, paths: &[Vec<String>]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let Some(nodes) = result.get_mut("Nodes").and_then(serde_json::Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for node in nodes {
        let Some(body) = node.get_mut("body") else {
            continue;
        };
        for path in paths {
            changed |= remove_body_path(body, path);
        }
    }
    changed
}

fn apply_read_projection(
    bytes: axum::body::Bytes,
    proj: &ReadBodyProjection,
) -> Result<(axum::body::Bytes, bool), serde_json::Error> {
    let mut val: serde_json::Value = serde_json::from_slice(&bytes)?;
    let mut changed = false;
    match proj {
        ReadBodyProjection::Single(paths) => {
            changed = strip_nodes_body(&mut val, paths);
        }
        ReadBodyProjection::Snapshot(slots) => {
            if let Some(results) = val
                .get_mut("Snapshot")
                .and_then(|s| s.get_mut("results"))
                .and_then(serde_json::Value::as_array_mut)
                .filter(|r| r.len() == slots.len())
            {
                for (res, paths) in results.iter_mut().zip(slots) {
                    changed |= strip_nodes_body(res, paths);
                }
            }
        }
    }
    if !changed {
        return Ok((bytes, false));
    }
    Ok((axum::body::Bytes::from(serde_json::to_vec(&val)?), true))
}

/// Applies opt-in, domain-free per-`Nodes` `omit_body` dotted-path projections on `POST /api/read`
/// inside `auth`/`csrf` middleware and ahead of gzip compression, leaving `store_id`, sync-meta
/// headers, and unprojected reads untouched.
async fn project_read_body_mw(
    req: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    if req.method() != Method::POST || req.uri().path() != "/api/read" {
        return next.run(req).await;
    }
    let (mut req_parts, req_body) = req.into_parts();
    let Ok(req_bytes) = axum::body::to_bytes(req_body, READ_PROJECT_MAX_REQ_BYTES).await else {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "read request body exceeds 1 MiB limit" })),
        )
            .into_response();
    };
    if !req_bytes.windows(9).any(|w| w == b"omit_body") {
        return next
            .run(axum::extract::Request::from_parts(req_parts, Body::from(req_bytes)))
            .await;
    }
    let Ok(mut req_val) = serde_json::from_slice::<serde_json::Value>(&req_bytes) else {
        return next
            .run(axum::extract::Request::from_parts(req_parts, Body::from(req_bytes)))
            .await;
    };
    let (proj, stripped) = match extract_read_projection(&mut req_val) {
        Ok(parsed) => parsed,
        Err(msg) => return ApiErr::bad(msg).into_response(),
    };
    let fwd_bytes = if stripped {
        req_parts.headers.remove(header::CONTENT_LENGTH);
        match serde_json::to_vec(&req_val) {
            Ok(buf) => axum::body::Bytes::from(buf),
            Err(e) => return ApiErr::bad(format!("invalid read JSON: {e}")).into_response(),
        }
    } else {
        req_bytes
    };
    let resp = next
        .run(axum::extract::Request::from_parts(req_parts, Body::from(fwd_bytes)))
        .await;
    let Some(proj) = proj else {
        return resp;
    };
    let is_json = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/json"));
    if resp.status() != StatusCode::OK
        || resp.headers().contains_key(header::CONTENT_ENCODING)
        || !is_json
    {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, READ_PROJECT_MAX_RESP_BYTES).await else {
        parts.status = StatusCode::INTERNAL_SERVER_ERROR;
        parts.headers.remove(header::CONTENT_LENGTH);
        return Response::from_parts(parts, Body::empty());
    };
    let projected = if bytes.len() > READ_PROJECT_BLOCKING_THRESHOLD {
        tokio::task::spawn_blocking(move || apply_read_projection(bytes, &proj))
            .await
            .ok()
            .and_then(Result::ok)
    } else {
        apply_read_projection(bytes, &proj).ok()
    };
    let Some((out, changed)) = projected else {
        parts.status = StatusCode::INTERNAL_SERVER_ERROR;
        parts.headers.remove(header::CONTENT_LENGTH);
        return Response::from_parts(parts, Body::empty());
    };
    if changed {
        parts.headers.remove(header::CONTENT_LENGTH);
    }
    Response::from_parts(parts, Body::from(out))
}

/// Populates `Host` from the HTTP/2 `:authority` pseudo-header when a client omits an explicit
/// `host` header field, keeping downstream CSRF, origin, and cookie-security checks identical
/// across HTTP/1.1 and HTTP/2 (`h2c` and ALPN `h2`).
async fn normalize_http2_authority_middleware(
    mut req: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    if !req.headers().contains_key(header::HOST) {
        if let Some(authority) = req
            .uri()
            .authority()
            .map(|a| a.as_str())
            .filter(|a| !a.contains('@'))
        {
            if let Ok(val) = HeaderValue::from_str(authority) {
                req.headers_mut().insert(header::HOST, val);
            }
        }
    }
    next.run(req).await
}

async fn handle_static_asset(
    State(s): State<AppState>,
    m: Method,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>,
) -> Result<Response, ApiErr> {
    let path = crate::settings::strip_base_path(uri.path(), &s.cfg.base_path)
        .ok_or_else(|| ApiErr::not_found("not found"))?;
    if matches!(path, "/" | "/index.html") {
        return Box::pin(crate::asset_pack::handle_shell(
            State(s),
            m,
            headers,
            OriginalUri(uri),
            auth,
        ))
        .await;
    }
    if path == "/shell.html" {
        return Box::pin(crate::asset_pack::handle_static_shell(State(s), m, headers)).await;
    }
    let logo_asset = crate::logo::LogoAsset::from_path(path);
    if logo_asset.is_some() && !matches!(m, Method::GET | Method::HEAD) {
        return Err(ApiErr(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed".into(),
        ));
    }
    let (ct, cc, body) = if let Some(asset) = logo_asset {
        // `/favicon.svg` honors strictly validated `?v=<fg6>-<bg6>-<accent6>-<rev>` tokens for
        // live theme-reactive browser tab icons without touching the static LRU cache; bare
        // `/favicon.svg` and all static PWA/ICO/Apple-Touch routes serve the configured palette
        // (defaulting to M2 Pure Mono Dark `#18181b` / `#fafaf9`).
        let payload = if path == "/favicon.svg" {
            if let Some(live) = crate::logo::LogoColors::from_favicon_query(uri.query()) {
                crate::logo::render_logo_svg(live).into_bytes()
            } else {
                let colors = crate::logo::resolve_server_logo_colors(&s.cfg);
                crate::logo::render_logo_asset(asset, colors).to_vec()
            }
        } else {
            let colors = crate::logo::resolve_server_logo_colors(&s.cfg);
            crate::logo::render_logo_asset(asset, colors).to_vec()
        };
        (asset.content_type(), "no-cache", std::borrow::Cow::Owned(payload))
    } else if path == "/sw.js" {
        let overlay = crate::asset_pack::UiAssetOverlay::from_config(&s.cfg);
        let ui_version = refresh_ui_version(&s).await;
        let sw = crate::asset_pack::read_service_worker(
            &overlay,
            &ui_version,
            &s.instance_id,
            &s.cfg.base_path,
            s.cfg.hot_reload,
        )
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        (
            sw.content_type,
            sw.cache_control,
            std::borrow::Cow::Owned(sw.body),
        )
    } else {
        let overlay = crate::asset_pack::UiAssetOverlay::from_config(&s.cfg);
        if overlay.root.is_some()
            && overlay.overlay_ui_dir_checked() == crate::asset_pack::OverlayDir::Rejected
        {
            return Err(ApiErr::not_found("not found"));
        }
        let effective_ui = overlay.effective_ui_dir();
        read_asset(effective_ui.as_deref(), path)
            .ok_or_else(|| ApiErr::not_found("not found"))?
    };
    if !matches!(m, Method::GET | Method::HEAD) {
        return Err(ApiErr(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed".into(),
        ));
    }
    let is_manifest = matches!(path, "/manifest.webmanifest" | "/manifest.json");
    let payload = if is_manifest {
        let logo = crate::logo::resolve_server_logo_colors(&s.cfg);
        render_themed_manifest(
            body.as_ref(),
            s.cfg.config_path.as_deref(),
            logo,
            Some(&headers),
            uri.query(),
            &s.cfg.base_path,
        )
    } else {
        body.into_owned()
    };
    let sw_allowed = (path == "/sw.js")
        .then(|| HeaderValue::from_str(&format!("{}/", s.cfg.base_path)).ok())
        .flatten();
    let etag = (cc != "no-store").then(|| compute_bundle_etag(&payload));
    if let Some(ref tag) = etag {
        if if_none_match_hit(&headers, tag) {
            let mut resp =
                (StatusCode::NOT_MODIFIED, [(header::CACHE_CONTROL, cc)]).into_response();
            if let Ok(v) = HeaderValue::from_str(tag) {
                resp.headers_mut().insert(header::ETAG, v);
            }
            if let Some(scope) = sw_allowed {
                resp.headers_mut().insert("service-worker-allowed", scope);
            }
            return Ok(resp);
        }
    }
    let resp_body = if m == Method::HEAD {
        Body::empty()
    } else {
        Body::from(payload)
    };
    let mut resp = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, cc)],
        resp_body,
    )
        .into_response();
    if let Some(tag) = etag {
        if let Ok(v) = HeaderValue::from_str(&tag) {
            resp.headers_mut().insert(header::ETAG, v);
        }
    }
    if logo_asset.is_some_and(crate::logo::LogoAsset::is_svg) {
        resp.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(crate::asset_pack::SANDBOX_ASSET_CSP),
        );
    }
    if is_manifest {
        resp.headers_mut().insert(
            header::VARY,
            HeaderValue::from_static("Cookie, Sec-CH-Prefers-Color-Scheme"),
        );
    }
    if let Some(scope) = sw_allowed {
        resp.headers_mut().insert("service-worker-allowed", scope);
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
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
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

    #[tokio::test]
    async fn readyz_boot_warm_gate_holds_then_opens_and_bounds_slow_prewarm() {
        let store = Store::from_backend(Arc::new(MemoryBackend::new()));
        let (boot_warm, _) = watch::channel(false);
        let stop = CancellationToken::new();

        // While Phase 1 is still warming, /readyz returns 503 with store_ok=true and 4 keys.
        let (status, ok, store_ok) =
            evaluate_readyz(store.clone(), &boot_warm, &stop, Duration::from_millis(20)).await;
        assert_eq!((status, ok, store_ok), (StatusCode::SERVICE_UNAVAILABLE, false, true));
        let resp = probe_json_response(status, ok, store_ok, "boot-w", "0123456789abcdef");
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v.as_object().unwrap().len(), 4);
        assert_eq!(v["ok"], false);
        assert_eq!(v["store_ok"], true);

        // Fast Phase 1 flips boot_warm immediately and reports finished_in_time = true.
        assert!(run_boot_warm_gate(async {}, &boot_warm, Duration::from_secs(5)).await);
        assert!(*boot_warm.borrow());
        let (status, ok, store_ok) =
            evaluate_readyz(store.clone(), &boot_warm, &stop, Duration::from_millis(20)).await;
        assert_eq!((status, ok, store_ok), (StatusCode::OK, true, true));

        // Slow Phase 1 opens the gate at gate_timeout without cancelling Phase 1 completion.
        let (slow_warm, mut slow_rx) = watch::channel(false);
        let release = Arc::new(Notify::new());
        let release_bg = Arc::clone(&release);
        let phase1_done = Arc::new(AtomicBool::new(false));
        let phase1_done_bg = Arc::clone(&phase1_done);
        let slow_warm_bg = slow_warm.clone();
        let task = tokio::spawn(async move {
            run_boot_warm_gate(
                async move {
                    release_bg.notified().await;
                    phase1_done_bg.store(true, Ordering::SeqCst);
                },
                &slow_warm_bg,
                Duration::from_millis(30),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(2), slow_rx.wait_for(|&w| w))
            .await
            .expect("gate timeout should open boot_warm")
            .unwrap();
        assert!(!phase1_done.load(Ordering::SeqCst));
        let (status, ok, store_ok) =
            evaluate_readyz(store.clone(), &slow_warm, &stop, Duration::from_millis(10)).await;
        assert_eq!((status, ok, store_ok), (StatusCode::OK, true, true));
        release.notify_one();
        assert!(!task.await.unwrap());
        assert!(phase1_done.load(Ordering::SeqCst));

        // Cancellation while waiting immediately reports not-ready.
        let (cancel_warm, _) = watch::channel(false);
        stop.cancel();
        assert!(!wait_for_boot_warm(&cancel_warm, &stop, Duration::from_secs(5)).await);

        // Dropping an in-flight gate (e.g. unwind) opens boot_warm instead of latching 503.
        let (drop_warm, _) = watch::channel(false);
        {
            let mut fut = std::pin::pin!(run_boot_warm_gate(
                std::future::pending::<()>(),
                &drop_warm,
                Duration::from_secs(5),
            ));
            assert!(tokio::time::timeout(Duration::from_millis(10), &mut fut).await.is_err());
            assert!(!*drop_warm.borrow());
        }
        assert!(*drop_warm.borrow());
    }

    #[tokio::test]
    async fn generated_doc_handler_supports_embedded_etag_304_and_frontend_dir_override() {
        let respond = |dir: Option<&std::path::Path>,
                       rel: &str,
                       ct: &'static str,
                       fb: &'static str,
                       h: &HeaderMap| {
            ui_dist_doc_response(h, ct, load_ui_dist_doc(dir, rel, fb))
        };
        let embedded_llms = crate::asset_pack::embedded_llms_txt();
        let embedded_cem = crate::asset_pack::embedded_custom_elements_json();
        let embedded = respond(
            None,
            "llms.txt",
            "text/plain; charset=utf-8",
            embedded_llms,
            &HeaderMap::new(),
        );
        assert_eq!(embedded.status(), StatusCode::OK);
        assert_eq!(
            embedded
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/plain; charset=utf-8")
        );
        assert_eq!(
            embedded
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            embedded
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-cache")
        );
        let etag = embedded
            .headers()
            .get(header::ETAG)
            .cloned()
            .expect("etag header");
        let bytes = axum::body::to_bytes(embedded.into_body(), 64 * 1024)
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), embedded_llms.as_bytes());

        // Conditional If-None-Match short-circuits to 304 Not Modified with zero body bytes.
        let mut cond = HeaderMap::new();
        cond.insert(header::IF_NONE_MATCH, etag.clone());
        let not_mod = respond(
            None,
            "llms.txt",
            "text/plain; charset=utf-8",
            embedded_llms,
            &cond,
        );
        assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(not_mod.headers().get(header::ETAG), Some(&etag));
        assert!(axum::body::to_bytes(not_mod.into_body(), 1024)
            .await
            .unwrap()
            .is_empty());

        // Embedded CEM parses cleanly as Custom Elements Manifest 2.1.0 with >= 48 v2 components.
        let cem_resp = respond(
            None,
            "custom-elements.json",
            "application/json",
            embedded_cem,
            &HeaderMap::new(),
        );
        assert_eq!(cem_resp.status(), StatusCode::OK);
        assert_eq!(
            cem_resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        let cem_bytes = axum::body::to_bytes(cem_resp.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap();
        let cem: serde_json::Value = serde_json::from_slice(&cem_bytes).expect("valid CEM JSON");
        assert_eq!(cem["schemaVersion"].as_str(), Some("2.1.0"));
        assert!(cem["modules"].as_array().map_or(0, Vec::len) >= 48);

        // When frontend_dir/dist/<file> exists (dev live-rebuild), serves the fresh file + new ETag.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let dist = dir.path().join("dist");
        std::fs::create_dir_all(&dist).expect("mkdir dist");
        std::fs::write(dist.join("llms.txt"), b"# Dev Override\n").expect("write override");
        let over = respond(
            Some(dir.path()),
            "llms.txt",
            "text/plain; charset=utf-8",
            embedded_llms,
            &cond,
        );
        assert_eq!(over.status(), StatusCode::OK);
        assert_ne!(over.headers().get(header::ETAG), Some(&etag));
        let over_bytes = axum::body::to_bytes(over.into_body(), 1024).await.unwrap();
        assert_eq!(over_bytes.as_ref(), b"# Dev Override\n");

        // Non-UTF-8 override fails closed (403 nosniff) instead of silently serving stale embedded bytes.
        std::fs::write(dist.join("llms.txt"), [0xff_u8, 0xfe_u8]).expect("write invalid utf8");
        let bad_utf8 = respond(
            Some(dir.path()),
            "llms.txt",
            "text/plain; charset=utf-8",
            embedded_llms,
            &HeaderMap::new(),
        );
        assert_eq!(bad_utf8.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            bad_utf8
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );

        // Symlinked leaf file and symlinked dist/ directory both fail closed with 403.
        #[cfg(unix)]
        {
            let outside = dir.path().join("outside.txt");
            std::fs::write(&outside, b"# Secret\n").expect("write outside");
            std::fs::remove_file(dist.join("llms.txt")).expect("rm llms.txt");
            std::os::unix::fs::symlink(&outside, dist.join("llms.txt")).expect("symlink leaf");
            let sym_leaf = respond(
                Some(dir.path()),
                "llms.txt",
                "text/plain; charset=utf-8",
                embedded_llms,
                &HeaderMap::new(),
            );
            assert_eq!(sym_leaf.status(), StatusCode::FORBIDDEN);

            let sym_root = tempfile::TempDir::new().expect("tempdir 2");
            let real_dist = sym_root.path().join("real_dist");
            std::fs::create_dir_all(&real_dist).expect("mkdir real_dist");
            std::fs::write(real_dist.join("llms.txt"), b"# Via Symlink Dir\n")
                .expect("write real_dist");
            std::os::unix::fs::symlink(&real_dist, sym_root.path().join("dist"))
                .expect("symlink dist");
            let sym_dir = respond(
                Some(sym_root.path()),
                "llms.txt",
                "text/plain; charset=utf-8",
                embedded_llms,
                &HeaderMap::new(),
            );
            assert_eq!(sym_dir.status(), StatusCode::FORBIDDEN);
        }
    }

    #[test]
    fn guardrails_redirect_targets_canonical_root_without_layout_mvp() {
        assert_eq!(
            build_guardrails_redirect_location(None),
            "/?view=guardrails"
        );
        assert_eq!(
            build_guardrails_redirect_location(Some("")),
            "/?view=guardrails"
        );
        assert_eq!(
            build_guardrails_redirect_location(Some("layout=mvp")),
            "/?view=guardrails"
        );
        assert_eq!(
            build_guardrails_redirect_location(Some("window=5m&focus=slot%3Aalpha")),
            "/?view=guardrails&window=5m&focus=slot%3Aalpha"
        );
        assert_eq!(
            build_guardrails_redirect_location(Some(
                "layout=mvp&view=chat&token=stale&window=5m&focus=slot%3Aalpha"
            )),
            "/?view=guardrails&window=5m&focus=slot%3Aalpha"
        );
        assert_eq!(
            build_guardrails_redirect_location(Some("bad\r\nhdr=1&window=5m")),
            "/?view=guardrails&window=5m"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_cancels_store_reconnects_without_breaking_live_peer() {
        use impromptu_store::{RpcStoreOpener, SharedStoreServer, StoreOpener as _, StoreTarget};

        let dir = tempfile::Builder::new()
            .prefix("ui-rc-")
            .tempdir_in("/tmp")
            .expect("short tempdir for unix socket");
        let sock_path = dir.path().join("s.sock");
        let primary_db = dir.path().join("p.db");
        let secondary_db = dir.path().join("m.db");
        let cfg_path = dir.path().join("cfg.toml");
        std::fs::write(&cfg_path, "[plugins]\npaths = []\n").expect("write cfg");

        let store_srv = {
            let cp = cfg_path.clone();
            let sp = sock_path.clone();
            tokio::task::spawn_blocking(move || {
                SharedStoreServer::spawn(None, Some(&cp), &sp).expect("spawn shared store server")
            })
            .await
            .expect("join spawn shared store server")
        };

        let mut cfg = ServerConfig::new(primary_db.clone());
        cfg.port = 0;
        cfg.hot_reload = false;
        cfg.config_path = Some(cfg_path);
        cfg.store_socket = Some(sock_path.clone());
        cfg.stores = vec![("sec".into(), secondary_db.clone())];

        let handle = start_server(cfg.clone()).await.expect("start ui server");
        let active_store = handle.stores.active.borrow().store.clone();
        let mounted_store = handle
            .stores
            .mounted
            .borrow()
            .iter()
            .find(|m| m.store_id == "sec")
            .expect("secondary mounted store")
            .store
            .clone();
        let bg_store = {
            let cache = Arc::clone(&handle.stores.read_cache);
            let c = cfg.clone();
            let fb = active_store.clone();
            let p = primary_db.clone();
            tokio::task::spawn_blocking(move || cache.background_store(&c, &fb, &p))
                .await
                .expect("join bg_store")
        };
        assert!(
            !Arc::ptr_eq(bg_store.backend(), active_store.backend()),
            "expected dedicated background RPC store connection"
        );

        // Separate driver handles confirm: (a) live peers stay usable after cancel_reconnects(),
        // (b) background_store stops opening new RPC connections once closing, and
        // (c) drop_background_store cancels reconnect on evicted dedicated connections.
        let open_rpc = |path: PathBuf| {
            let sock = sock_path.clone();
            tokio::task::spawn_blocking(move || {
                RpcStoreOpener::default()
                    .with_store_socket(&sock)
                    .open(&StoreTarget::Sqlite(path))
                    .expect("open rpc store")
            })
        };
        let live_active = open_rpc(primary_db.clone()).await.expect("join live_active");
        let live_mounted = open_rpc(secondary_db.clone()).await.expect("join live_mounted");
        let live_cache = Arc::new(UiReadCache::new());
        let (live_act_tx, live_act_rx) = watch::channel(ActiveStore {
            store: live_active.clone(),
            store_path: primary_db.clone(),
            store_id: "default".into(),
            generation: 1,
        });
        let (live_mnt_tx, live_mnt_rx) = watch::channel(vec![MountedStore {
            store_id: "sec".into(),
            store: live_mounted.clone(),
            store_path: secondary_db.clone(),
            is_primary: false,
        }]);
        let live_stores = ServerStores {
            active: live_act_rx,
            mounted: live_mnt_rx,
            read_cache: Arc::clone(&live_cache),
        };
        live_stores.cancel_reconnects();
        let (la, lm) = (live_active.clone(), live_mounted.clone());
        tokio::task::spawn_blocking(move || {
            assert!(la.sync_meta().is_ok(), "live active peer must stay usable");
            assert!(lm.sync_meta().is_ok(), "live mounted peer must stay usable");
        })
        .await
        .expect("join live check");
        let after_close = live_cache.background_store(&cfg, &live_active, &secondary_db);
        assert!(
            Arc::ptr_eq(after_close.backend(), live_active.backend()),
            "closing UiReadCache must return fallback instead of opening a new RPC store"
        );
        drop((live_act_tx, live_mnt_tx, live_stores));

        let evict_cache = Arc::new(UiReadCache::new());
        let evicted_bg = {
            let cache = Arc::clone(&evict_cache);
            let c = cfg.clone();
            let fb = active_store.clone();
            let p = primary_db.clone();
            tokio::task::spawn_blocking(move || cache.background_store(&c, &fb, &p))
                .await
                .expect("join evicted_bg")
        };
        assert!(!Arc::ptr_eq(evicted_bg.backend(), active_store.backend()));

        // Stop and unlink the shared Unix-socket store server to mirror concurrent
        // PR_SET_PDEATHSIG(SIGTERM) exit, then start reads so drivers enter reconnect backoff.
        tokio::task::spawn_blocking(move || drop(store_srv))
            .await
            .expect("join drop shared store server");

        let probes: Vec<_> = [active_store, mounted_store, bg_store, evicted_bg, live_mounted]
            .into_iter()
            .map(|st| tokio::task::spawn_blocking(move || st.sync_meta()))
            .collect();
        tokio::time::sleep(Duration::from_millis(60)).await;

        let started = std::time::Instant::now();
        evict_cache.drop_background_store(&primary_db);
        tokio::time::timeout(Duration::from_secs(3), handle.shutdown())
            .await
            .expect("ServerHandle::shutdown stalled on dead store reconnect backoff");
        for (idx, probe) in probes.into_iter().enumerate() {
            let res = tokio::time::timeout(Duration::from_secs(3), probe)
                .await
                .unwrap_or_else(|_| panic!("store probe {idx} stalled on reconnect backoff"))
                .expect("join probe");
            assert!(res.is_err(), "store probe {idx} should fail once server stops");
        }
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "shutdown + reconnect cancellation took {:?}",
            started.elapsed()
        );
    }
}
