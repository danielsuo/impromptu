//! Non-native `impromptu-net` ingress plugin (`plugin.toml`), `core::rpc` handlers, and
//! `unix://` / `http(s)://` `core::emit` `Func` & serve helpers (`register_emit_handlers`,
//! `emit_event_tool`, `NetEventsConfig`, `wire_client`).

pub mod client;
pub mod contract;
mod plugin;
pub mod policy;
pub mod server;
pub mod tailscale;
pub mod watchdog;
pub mod workspace_lock;

pub use policy::{Net, SafeNet, EVENT_NET_REQUEST_BEFORE, NET_NAME, SAFE_NET_NAME};
pub use tailscale::{
    authenticate_tailscale_unix_request, parse_single_forwarded_ip, query_tailscaled_whois,
    sanitize_tailscale_login, verify_unix_peer_uid, TailscaleAccessLevel, TailscaleAuthError,
    TailscaleServeUnixListener, TailscaleUnixPeerCred, TailscaleWhoisIdentity,
    VerifiedTailscaleCaller, DEFAULT_TAILSCALED_SOCKET, DEFAULT_WHOIS_TIMEOUT,
    TAILSCALE_FUNNEL_HEADER, TAILSCALE_USER_LOGIN_HEADER,
};

pub use client::{
    emit_event_tool, has_ingress, load_net_config, load_net_config_from_path, probe_http_ok,
    register_emit_handlers, wire_client, NetEventsConfig, NetRes,
};
pub use contract::{
    NetEmitParams, NetEmptyParams, NetHeartbeatParams, NetHeartbeatResult, NetOkResult,
    NetPluginConfig, NetProbeParams, NetReconcileParams, NetReconcileResult, NetServeParams,
    NetServeResult, NetUnlockResult, NetWatchdogEventPayload, NetWorkspaceLockParams,
    NetWorkspaceUnlockParams,
};
pub use workspace_lock::{
    normalize_workspace_path, WorkspaceLeaseLock, WorkspaceLockTable, DEFAULT_LEASE_TTL_MS,
    MAX_LEASE_TTL_MS,
};
pub use server::{start_listeners, EmitMsgSink, EventSink, ServeHandle, ServerState};
pub use watchdog::{
    spawn_source_watchdog_loop, watchdog_transition_event, BoundedFallbackCache, CachePushOutcome,
    CachedEvent, FallbackCacheStats, ReconcileResult, SourceStreamState, SourceWatchdog,
    SourceWatchdogConfig, WatchdogSnapshot, WatchdogTickReport, WatchdogTransition,
};

use impromptu_core::plugin::{PluginBuilder, PluginPeerSlot};
use impromptu_core::Event;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{oneshot, Mutex};

pub(crate) fn emit_msg_or_buffer(
    ps: &PluginPeerSlot,
    peer_ready: &AtomicBool,
    wd: &SourceWatchdog,
    msg: impromptu_core::plugin::EmitMsg,
    track_source: bool,
) -> bool {
    let source_id = watchdog::extract_source_id(&msg.payload).to_string();
    let cursor = watchdog::extract_cursor(&msg.payload);
    let now_ms = watchdog::now_epoch_ms();
    if peer_ready.load(Ordering::Acquire) && !ps.stop.is_cancelled() {
        if msg.targets.is_empty() {
            let Ok(ev) = msg.into_event() else {
                return false;
            };
            ps.try_emit(ev.into());
        } else {
            if msg.kind.trim().is_empty() {
                return false;
            }
            ps.try_emit(msg);
        }
        if track_source {
            if let Some(tr) = wd.register_or_heartbeat(&source_id, cursor.as_deref(), true, now_ms)
            {
                ps.try_emit(watchdog_transition_event(&tr).into());
            }
        }
        return true;
    }
    if track_source {
        let _ = wd.register_or_heartbeat(&source_id, None, true, now_ms);
    }
    if let Ok(ev) = msg.into_event() {
        let idem = watchdog::extract_idempotency_key(&ev.payload, &source_id, cursor.as_deref());
        let _ = wd.buffer_fallback(&source_id, cursor, idem, ev, now_ms);
    }
    false
}

pub(crate) fn emit_or_buffer(
    ps: &PluginPeerSlot,
    peer_ready: &AtomicBool,
    wd: &SourceWatchdog,
    ev: Event,
    track_source: bool,
) -> bool {
    emit_msg_or_buffer(ps, peer_ready, wd, ev.into(), track_source)
}

/// Runs the `core::rpc` bidirectional NDJSON loop for `impromptu-net`, optionally notifying
/// `bound_tx` with the bound HTTP listener address once listeners are ready.
pub async fn run_plugin_io_with_bound<R, W>(
    reader: R,
    writer: W,
    cfg: NetEventsConfig,
    bound_tx: Option<oneshot::Sender<Option<SocketAddr>>>,
) -> NetRes<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_with_opts(reader, writer, cfg, bound_tx, false).await
}

pub async fn run_plugin_io_with_opts<R, W>(
    reader: R,
    writer: W,
    cfg: NetEventsConfig,
    bound_tx: Option<oneshot::Sender<Option<SocketAddr>>>,
    defer_listen: bool,
) -> NetRes<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let slot = PluginPeerSlot::new();
    let peer_ready = Arc::new(AtomicBool::new(false));
    let wd_cfg = SourceWatchdogConfig::from_net_config(&cfg);
    let watchdog = Arc::new(SourceWatchdog::new(wd_cfg.clone()));
    let mut initial_handle = None;
    if has_ingress(&cfg) && !defer_listen {
        let (ps, ready, wd) = (slot.clone(), peer_ready.clone(), watchdog.clone());
        let msg_sink: EmitMsgSink = Arc::new(move |msg| {
            let _ = emit_msg_or_buffer(&ps, &ready, &wd, msg, true);
        });
        let st = ServerState {
            msg_sink: Some(msg_sink),
            ..Default::default()
        };
        let h = start_listeners(&cfg, st, slot.stop.clone()).await?;
        if let Some(tx) = bound_tx {
            let _ = tx.send(h.http_addr());
        }
        initial_handle = Some(h);
    } else if let Some(tx) = bound_tx {
        let _ = tx.send(None);
    }

    let has_bg = initial_handle.is_some();
    let wd_task =
        if has_bg || cfg.stall_threshold_ms.is_some() || cfg.reconcile_interval_ms.is_some() {
            let min_window = match (wd_cfg.stall_threshold_ms, wd_cfg.reconcile_interval_ms) {
                (0, 0) => 5_000,
                (s, 0) => s / 2,
                (0, r) => r / 2,
                (s, r) => s.min(r) / 2,
            };
            let poll = Duration::from_millis(min_window.clamp(25, 5_000));
            let (ps_emit, r_emit, wd_emit) = (slot.clone(), peer_ready.clone(), watchdog.clone());
            let (ps_rec, r_rec, wd_rec) = (slot.clone(), peer_ready.clone(), watchdog.clone());
            Some(spawn_source_watchdog_loop(
                (*watchdog).clone(),
                poll,
                move |ev| {
                    let _ = emit_or_buffer(&ps_emit, &r_emit, &wd_emit, ev, false);
                },
                move |source_id| {
                    let (ps, ready, wd) = (ps_rec.clone(), r_rec.clone(), wd_rec.clone());
                    async move {
                        let res =
                            wd.reconcile_source(&source_id, None, false, watchdog::now_epoch_ms());
                        for item in res.replayed {
                            let _ = emit_or_buffer(&ps, &ready, &wd, item.event, true);
                        }
                    }
                },
                slot.stop.clone(),
            ))
        } else {
            None
        };

    let serve_handle: Arc<Mutex<Option<ServeHandle>>> = Arc::new(Mutex::new(initial_handle));
    let locks = Arc::new(std::sync::Mutex::new(WorkspaceLockTable::default()));
    let res = plugin::net_plugin_builder(
        has_bg,
        slot.clone(),
        peer_ready.clone(),
        watchdog.clone(),
        serve_handle.clone(),
        locks,
    )
    .serve_io(reader, writer)
    .await;
    slot.stop.cancel();
    if let Some(t) = wd_task {
        let _ = t.await;
    }
    if let Some(h) = serve_handle.lock().await.take() {
        h.shutdown().await;
    }
    res?;
    Ok(())
}

/// Builds the typed [`PluginBuilder`] for `impromptu-net` (shared by runtime & contract tests).
pub fn plugin_builder() -> PluginBuilder {
    let slot = PluginPeerSlot::new();
    let peer_ready = Arc::new(AtomicBool::new(false));
    let watchdog = Arc::new(SourceWatchdog::new(SourceWatchdogConfig::default()));
    let serve_handle: Arc<Mutex<Option<ServeHandle>>> = Arc::new(Mutex::new(None));
    let locks = Arc::new(std::sync::Mutex::new(WorkspaceLockTable::default()));
    plugin::net_plugin_builder(false, slot, peer_ready, watchdog, serve_handle, locks)
}

/// Runs the `core::rpc` NDJSON loop for `impromptu-net` over an arbitrary async reader/writer.
pub async fn run_plugin_io<R, W>(reader: R, writer: W, cfg: NetEventsConfig) -> NetRes<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_with_bound(reader, writer, cfg, None).await
}

fn resolve_net_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    if let Some(env_p) = std::env::var_os("IMP_CONFIG_PATH").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(env_p));
    }
    let default_path = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::config_dir)
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("impromptu/config.toml");
    default_path.exists().then_some(default_path)
}

/// Entrypoint for the `impromptu-net` stdio `core::rpc` plugin binary.
pub async fn run_stdio_plugin(explicit_cfg: Option<&Path>) -> NetRes<()> {
    run_stdio_plugin_with_opts(explicit_cfg, false).await
}

/// Entrypoint for running `impromptu-net` over arbitrary async I/O streams from a config path.
pub async fn run_plugin_io_from_config<R, W>(
    reader: R,
    writer: W,
    explicit_cfg: Option<&Path>,
    defer_listen: bool,
) -> NetRes<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let cfg_path = resolve_net_config_path(explicit_cfg);
    let cfg = load_net_config_from_path(cfg_path.as_deref())?;
    run_plugin_io_with_opts(reader, writer, cfg, None, defer_listen).await
}

/// Entrypoint for the `impromptu-net` stdio `core::rpc` plugin binary with deferred-listen support.
pub async fn run_stdio_plugin_with_opts(
    explicit_cfg: Option<&Path>,
    defer_listen: bool,
) -> NetRes<()> {
    run_plugin_io_from_config(
        tokio::io::stdin(),
        tokio::io::stdout(),
        explicit_cfg,
        defer_listen,
    )
    .await
}
