//! `core::rpc` `PluginBuilder` registration for `impromptu-net`.

use crate::client::{self, NetEventsConfig};
use crate::contract::{
    parse_null_default, NetEmitParams, NetEmptyParams, NetHeartbeatParams, NetHeartbeatResult,
    NetOkResult, NetPluginConfig, NetProbeParams, NetReconcileParams, NetReconcileResult,
    NetServeParams, NetServeResult, NetUnlockResult, NetWorkspaceLockParams,
    NetWorkspaceUnlockParams, PLUGIN_NAME, PLUGIN_VERSION, RPC_NET_EMIT, RPC_NET_HEARTBEAT,
    RPC_NET_HOST_HEARTBEAT, RPC_NET_PLACEMENT_POLICY, RPC_NET_PLACEMENT_SNAPSHOT,
    RPC_NET_PLACE_EMIT, RPC_NET_PROBE, RPC_NET_RECONCILE, RPC_NET_SERVE, RPC_NET_WATCHDOG,
    RPC_NET_WORKSPACE_LOCK, RPC_NET_WORKSPACE_UNLOCK,
};
use crate::placement::{
    place_and_emit_with, redact_target_string, HostEndpoint, HostRoutingPolicy, NetPlaceEmitParams,
    PlacementRegistry, PlacementTarget,
};
use crate::policy::{SafeNet, NET_NAME, SAFE_NET_NAME};
use crate::server::{start_listeners, EmitMsgSink, ServeHandle, ServerState};
use crate::watchdog::{self, watchdog_transition_event, SourceWatchdog};
use crate::{emit_msg_or_buffer, emit_or_buffer};
use impromptu_core::emit::{EmitReceipt, EmitStatus};
use impromptu_core::Event;
use impromptu_host::plugin::{
    ConfigReloadParams, ConfigReloadResult, EmitMsg, EventHandleResult, EventParams,
    GroupConfigEntry, HelloParams, PluginBuilder, PluginPeerSlot, METHOD_EVENT_EMIT,
};
use impromptu_host::rpc::{RpcError, RpcErrorCode};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::Mutex;

fn resolve_safe_net(
    group_configs: &BTreeMap<String, GroupConfigEntry>,
) -> Result<Option<SafeNet>, RpcError> {
    let enabled = group_configs
        .get(SAFE_NET_NAME)
        .map(|g| g.enabled)
        .unwrap_or(true);
    if !enabled {
        return Ok(None);
    }
    let cfg = group_configs.get(SAFE_NET_NAME).map(|g| &g.config);
    SafeNet::from_config_value(cfg)
        .map(Some)
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
}

fn register_lifecycle_handlers(
    builder: PluginBuilder,
    peer_ready: Arc<AtomicBool>,
    net_enabled: Arc<AtomicBool>,
    safe_net_state: Arc<RwLock<Option<SafeNet>>>,
) -> PluginBuilder {
    let (hello_net_en, hello_safe_net, hello_ready) = (
        net_enabled.clone(),
        safe_net_state.clone(),
        peer_ready,
    );
    let ev_safe_net = safe_net_state.clone();
    builder
        .on_hello(move |params: HelloParams, _, _| {
            let parsed = parse_null_default::<NetPluginConfig>(params.config).map_err(|e| {
                RpcError::new(
                    RpcErrorCode::InvalidParams,
                    format!("invalid net plugin config: {e}"),
                )
            })?;
            parsed
                .validate()
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let cap_enabled = params
                .group_configs
                .get(NET_NAME)
                .map(|g| g.enabled)
                .unwrap_or(true);
            let next_safe = if cap_enabled {
                resolve_safe_net(&params.group_configs)?
            } else {
                None
            };
            hello_net_en.store(cap_enabled, Ordering::Release);
            *hello_safe_net.write().unwrap_or_else(|e| e.into_inner()) = next_safe;
            hello_ready.store(true, Ordering::Release);
            Ok(())
        })
        .on_event_handle(move |ev: EventParams| {
            let state = ev_safe_net.clone();
            async move {
                let policy = state.read().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(safe_net) = policy {
                    safe_net
                        .check_event(&ev.kind, &ev.payload)
                        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                }
                Ok(EventHandleResult::default())
            }
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let net_en = net_enabled.clone();
            let safe_state = safe_net_state.clone();
            async move {
                if !params.config.is_null() {
                    let parsed =
                        parse_null_default::<NetPluginConfig>(params.config).map_err(|e| {
                            RpcError::new(
                                RpcErrorCode::InvalidParams,
                                format!("invalid net plugin config: {e}"),
                            )
                        })?;
                    parsed
                        .validate()
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                }
                let cap_enabled = params
                    .group_configs
                    .get(NET_NAME)
                    .map(|g| g.enabled)
                    .unwrap_or(true);
                let next_safe = if cap_enabled {
                    resolve_safe_net(&params.group_configs)?
                } else {
                    None
                };
                net_en.store(cap_enabled, Ordering::Release);
                *safe_state.write().unwrap_or_else(|e| e.into_inner()) = next_safe.clone();
                let mut active = Vec::new();
                if cap_enabled {
                    active.push(NET_NAME.to_string());
                }
                if next_safe.is_some() {
                    active.push(SAFE_NET_NAME.to_string());
                }
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups: active,
                    tools: Vec::new(),
                    events: Vec::new(),
                })
            }
        })
}

fn register_serve_and_watchdog_rpcs(
    builder: PluginBuilder,
    slot: &PluginPeerSlot,
    peer_ready: &Arc<AtomicBool>,
    watchdog: &Arc<SourceWatchdog>,
    serve_handle: &Arc<Mutex<Option<ServeHandle>>>,
) -> PluginBuilder {
    let (serve_slot, serve_ready, serve_holder, serve_wd) = (
        slot.clone(),
        peer_ready.clone(),
        serve_handle.clone(),
        watchdog.clone(),
    );
    let (wd_snap, wd_rec, ps_rec, r_rec) =
        (watchdog.clone(), watchdog.clone(), slot.clone(), peer_ready.clone());
    let (wd_hb, ps_hb, r_hb) = (watchdog.clone(), slot.clone(), peer_ready.clone());

    builder
        .rpc_method(RPC_NET_SERVE, move |params: NetServeParams| {
            let (slot, ready, holder, wd) = (
                serve_slot.clone(),
                serve_ready.clone(),
                serve_holder.clone(),
                serve_wd.clone(),
            );
            async move {
                params
                    .validate()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                // Tear down any pre-bound ingress or earlier serve listener before binding.
                if let Some(prev) = holder.lock().await.take() {
                    prev.shutdown().await;
                }
                let net_cfg = NetEventsConfig {
                    http_listen: params.http_listen,
                    unix_listen: params.unix_listen,
                    bearer_token: params.bearer_token,
                    ..Default::default()
                };
                let (ps_emit, r_emit, wd_emit) = (slot.clone(), ready.clone(), wd.clone());
                let msg_sink: EmitMsgSink = Arc::new(move |msg| {
                    let _ = emit_msg_or_buffer(&ps_emit, &r_emit, &wd_emit, msg, true);
                });
                let st = ServerState {
                    msg_sink: Some(msg_sink),
                    ..Default::default()
                };
                let h = start_listeners(&net_cfg, st, slot.stop.clone())
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let res = NetServeResult {
                    http_addr: h.http_addr().map(|a| a.to_string()),
                    unix_path: h.unix_path().map(|p| p.display().to_string()),
                };
                *holder.lock().await = Some(h);
                Ok(res)
            }
        })
        .rpc_method(RPC_NET_WATCHDOG, move |_params: Option<NetEmptyParams>| {
            let wd = wd_snap.clone();
            async move { Ok(wd.snapshot(watchdog::now_epoch_ms())) }
        })
        .rpc_method(RPC_NET_RECONCILE, move |params: NetReconcileParams| {
            let (wd, ps, ready) = (wd_rec.clone(), ps_rec.clone(), r_rec.clone());
            async move {
                let id = params.source_id.trim();
                if id.is_empty() {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidParams,
                        "missing 'source_id'",
                    ));
                }
                let now_ms = params.now_ms.unwrap_or_else(watchdog::now_epoch_ms);
                let rec =
                    wd.reconcile_source(id, params.cursor.as_deref(), params.reopen, now_ms);
                let (mut replayed, mut rebuffered) = (0usize, 0usize);
                for item in rec.replayed {
                    if emit_or_buffer(&ps, &ready, &wd, item.event, true) {
                        replayed += 1;
                    } else {
                        rebuffered += 1;
                    }
                }
                let state = wd
                    .snapshot(now_ms)
                    .sources
                    .into_iter()
                    .find(|s| s.source_id == id)
                    .unwrap_or(rec.state);
                Ok(NetReconcileResult { state, replayed, rebuffered })
            }
        })
        .rpc_method(RPC_NET_HEARTBEAT, move |params: NetHeartbeatParams| {
            let (wd, ps, ready) = (wd_hb.clone(), ps_hb.clone(), r_hb.clone());
            async move {
                let id = params.source_id.trim();
                if id.is_empty() {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidParams,
                        "missing 'source_id'",
                    ));
                }
                let now_ms = params.now_ms.unwrap_or_else(watchdog::now_epoch_ms);
                let tr = wd.register_or_heartbeat(
                    id,
                    params.cursor.as_deref(),
                    params.had_event,
                    now_ms,
                );
                if let Some(ref transition) = tr {
                    let _ = emit_or_buffer(
                        &ps,
                        &ready,
                        &wd,
                        watchdog_transition_event(transition),
                        false,
                    );
                }
                Ok(NetHeartbeatResult { ok: true, recovered: tr.is_some() })
            }
        })
}

fn register_emit_and_probe_rpcs(
    builder: PluginBuilder,
    net_enabled: &Arc<AtomicBool>,
    safe_net_state: &Arc<RwLock<Option<SafeNet>>>,
) -> PluginBuilder {
    let (emit_net_en, emit_safe_net) = (net_enabled.clone(), safe_net_state.clone());
    let (probe_net_en, probe_safe_net) = (net_enabled.clone(), safe_net_state.clone());
    builder
        .rpc_method(RPC_NET_EMIT, move |params: NetEmitParams| {
            let (net_en, safe_state) = (emit_net_en.clone(), emit_safe_net.clone());
            async move {
                if !net_en.load(Ordering::Acquire) {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidRequest,
                        "net capability group is disabled",
                    ));
                }
                params
                    .validate()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let policy = safe_state.read().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(safe_net) = policy {
                    safe_net
                        .check_target(&params.target)
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                }
                let ev = impromptu_host::EventPartsExt::with_parts(
                    Event::new(params.kind, params.payload).with_priority(params.priority),
                    params.parts,
                );
                let to = Duration::from_secs(params.timeout_secs.unwrap_or(10));
                client::send_ev_with_targets(
                    &params.target,
                    &ev,
                    &params.targets,
                    params.bearer_token.as_deref(),
                    to,
                )
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                Ok(NetOkResult { ok: true })
            }
        })
        .rpc_method(RPC_NET_PROBE, move |params: NetProbeParams| {
            let (net_en, safe_state) = (probe_net_en.clone(), probe_safe_net.clone());
            async move {
                if !net_en.load(Ordering::Acquire) {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidRequest,
                        "net capability group is disabled",
                    ));
                }
                params
                    .validate()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let policy = safe_state.read().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(safe_net) = policy {
                    safe_net
                        .check_target(&params.url)
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                }
                let to = Duration::from_millis(params.timeout_ms.max(1));
                let ok = client::probe_http_ok(&params.url, to).await;
                Ok(NetOkResult { ok })
            }
        })
}

async fn dispatch_place_emit_target(
    ps: &PluginPeerSlot,
    target: PlacementTarget,
    ev: Event,
    req_targets: Vec<String>,
    bearer: Option<String>,
    to: Duration,
) -> Result<Vec<EmitReceipt>, String> {
    match target {
        PlacementTarget::Local => {
            let Some(peer) = ps.wait().await else {
                return Err("net plugin peer unavailable".into());
            };
            let parts = impromptu_host::EventPartsExt::parts(&ev);
            let msg = EmitMsg {
                kind: ev.kind,
                payload: ev.payload,
                parts,
                priority: ev.priority,
                targets: req_targets.clone(),
            };
            let msg_val = serde_json::to_value(&msg).map_err(|e| e.to_string())?;
            peer.notify(METHOD_EVENT_EMIT, msg_val)
                .await
                .map_err(|e| e.to_string())?;
            if req_targets.is_empty() {
                Ok(vec![EmitReceipt {
                    status: EmitStatus::Queued,
                    target: "self".into(),
                }])
            } else {
                Ok(req_targets
                    .into_iter()
                    .map(|t| EmitReceipt {
                        status: EmitStatus::Sent,
                        target: redact_target_string(&t),
                    })
                    .collect())
            }
        }
        PlacementTarget::Http { url, bearer_token } => {
            let tok = bearer_token.as_deref().or(bearer.as_deref());
            client::send_ev_with_targets(&url, &ev, &req_targets, tok, to).await?;
            Ok(vec![EmitReceipt {
                status: EmitStatus::Sent,
                target: redact_target_string(&url),
            }])
        }
        PlacementTarget::Unix { path, bearer_token } => {
            let uri = format!("unix://{}", path.display());
            let tok = bearer_token.as_deref().or(bearer.as_deref());
            client::send_ev_with_targets(&uri, &ev, &req_targets, tok, to).await?;
            Ok(vec![EmitReceipt {
                status: EmitStatus::Sent,
                target: redact_target_string(&uri),
            }])
        }
        PlacementTarget::Uri(uri) => {
            let Some(peer) = ps.wait().await else {
                return Err("net plugin peer unavailable".into());
            };
            let parts = impromptu_host::EventPartsExt::parts(&ev);
            let msg = EmitMsg {
                kind: ev.kind,
                payload: ev.payload,
                parts,
                priority: ev.priority,
                targets: vec![uri.clone()],
            };
            let msg_val = serde_json::to_value(&msg).map_err(|e| e.to_string())?;
            peer.notify(METHOD_EVENT_EMIT, msg_val)
                .await
                .map_err(|e| e.to_string())?;
            Ok(vec![EmitReceipt {
                status: EmitStatus::Sent,
                target: redact_target_string(&uri),
            }])
        }
    }
}

fn register_placement_rpcs(
    builder: PluginBuilder,
    placement: &PlacementRegistry,
    slot: &PluginPeerSlot,
) -> PluginBuilder {
    let (pl_hb, pl_pol, pl_snap, pl_lock, pl_unlock, pl_emit) = (
        placement.clone(),
        placement.clone(),
        placement.clone(),
        placement.clone(),
        placement.clone(),
        placement.clone(),
    );
    let ps_emit = slot.clone();

    builder
        .rpc_method(RPC_NET_HOST_HEARTBEAT, move |params: HostEndpoint| {
            let pl = pl_hb.clone();
            async move {
                pl.upsert_host(params, watchdog::now_epoch_ms())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            }
        })
        .rpc_method(RPC_NET_PLACEMENT_POLICY, move |params: HostRoutingPolicy| {
            let pl = pl_pol.clone();
            async move {
                pl.set_policy(params.clone());
                Ok(params)
            }
        })
        .rpc_method(
            RPC_NET_PLACEMENT_SNAPSHOT,
            move |_params: Option<NetEmptyParams>| {
                let pl = pl_snap.clone();
                async move { Ok(pl.snapshot(watchdog::now_epoch_ms())) }
            },
        )
        .rpc_method(RPC_NET_WORKSPACE_LOCK, move |params: NetWorkspaceLockParams| {
            let pl = pl_lock.clone();
            async move {
                let now_ms = params.now_ms.unwrap_or_else(watchdog::now_epoch_ms);
                pl.acquire_workspace_lock(
                    &params.host_id,
                    &params.workspace_path,
                    &params.holder_id,
                    params.ttl_ms,
                    now_ms,
                )
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            }
        })
        .rpc_method(
            RPC_NET_WORKSPACE_UNLOCK,
            move |params: NetWorkspaceUnlockParams| {
                let pl = pl_unlock.clone();
                async move {
                    let now_ms = params.now_ms.unwrap_or_else(watchdog::now_epoch_ms);
                    let released = pl
                        .release_workspace_lock(
                            &params.host_id,
                            &params.workspace_path,
                            &params.holder_id,
                            params.lease_token.as_deref(),
                            now_ms,
                        )
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    Ok(NetUnlockResult { released })
                }
            },
        )
        .rpc_method(RPC_NET_PLACE_EMIT, move |params: NetPlaceEmitParams| {
            let (pl, ps) = (pl_emit.clone(), ps_emit.clone());
            async move {
                let bearer = params.bearer_token.clone();
                let req_targets = params.targets.clone();
                place_and_emit_with(&pl, &params, |target, ev, to| {
                    let ps = ps.clone();
                    let req_targets = req_targets.clone();
                    let bearer = bearer.clone();
                    async move {
                        dispatch_place_emit_target(&ps, target, ev, req_targets, bearer, to).await
                    }
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
            }
        })
}

pub(crate) fn net_plugin_builder(
    has_bg: bool,
    slot: PluginPeerSlot,
    peer_ready: Arc<AtomicBool>,
    watchdog: Arc<SourceWatchdog>,
    serve_handle: Arc<Mutex<Option<ServeHandle>>>,
    placement: PlacementRegistry,
) -> PluginBuilder {
    let net_enabled = Arc::new(AtomicBool::new(true));
    let safe_net_state: Arc<RwLock<Option<SafeNet>>> =
        Arc::new(RwLock::new(Some(SafeNet::default())));

    let builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config_schema(impromptu_host::schema_for::<NetPluginConfig>())
        .with_slot(slot.clone())
        .has_background_source(has_bg);
    let builder = register_lifecycle_handlers(
        builder,
        peer_ready.clone(),
        net_enabled.clone(),
        safe_net_state.clone(),
    );
    let builder =
        register_serve_and_watchdog_rpcs(builder, &slot, &peer_ready, &watchdog, &serve_handle);
    let builder = register_emit_and_probe_rpcs(builder, &net_enabled, &safe_net_state);
    register_placement_rpcs(builder, &placement, &slot)
}
