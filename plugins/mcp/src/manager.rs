//! Stateless MCP server connection manager, pagination, tool dispatch, and lifecycle cleanup.

use crate::config::{
    namespaced_tool_name, validate_resource_uri, validate_server_name, validate_tool_name,
    McpConfig, McpInlineImageLimits, McpServerConfig, McpTransportKind,
};
use crate::guard::{
    format_prompt_result, format_resource_output, format_tool_output, McpFormattedOutput,
};
use crate::protocol::{
    ClientCapabilities, ImplementationInfo, InitializeParams, InitializeResult, McpCallToolResult,
    McpGetPromptResult, McpPromptInfo, McpPromptsListResult, McpReadResourceResult,
    McpResourceInfo, McpResourceSubscribeParams, McpResourceUnsubscribeParams,
    McpResourcesListResult, McpToolInfo, McpToolsListResult, MCP_PROTOCOL_VERSION,
};
use crate::reconnect::{best_effort_unsubscribe, resubscribe_uris, ReconnectTask};
use crate::transport::{
    HttpTransport, McpNotification, McpTransport, McpTransportDrop, StdioTransport,
};
use impromptu_core::redact::redact_secrets;
use impromptu_core::plugin::ToolDecl;
use impromptu_turn::plugin::DoorClass;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock, Weak};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, RwLock};

const MAX_LIST_PAGES: usize = 64;
pub(super) const SHUTDOWN_UNSUBSCRIBE_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Serialize)]
pub struct McpServerSnapshot {
    pub name: String,
    pub enabled: bool,
    pub transport: String,
    pub connected: bool,
    pub tool_count: usize,
    pub tools: Vec<String>,
    pub subscribed_resources: Vec<String>,
    pub reconnect_attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_info: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub(super) struct ConnectedServer {
    pub(super) epoch: u64,
    pub(super) config: McpServerConfig,
    pub(super) transport_kind: McpTransportKind,
    pub(super) transport: Arc<McpTransport>,
    pub(super) init: InitializeResult,
    pub(super) tools: Vec<McpToolInfo>,
}

struct RegisteredTool {
    server: String,
    remote_name: String,
    decl: ToolDecl,
}

#[derive(Default)]
pub(super) struct McpState {
    pub(super) config: McpConfig,
    pub(super) servers: BTreeMap<String, ConnectedServer>,
    pub(super) errors: BTreeMap<String, String>,
    tools_by_full_name: BTreeMap<String, RegisteredTool>,
    pub(super) subscriptions: BTreeMap<String, BTreeSet<String>>,
    pub(super) reconnect_attempts: BTreeMap<String, u32>,
    pub(super) reconnecting: BTreeSet<String>,
    pub(super) server_epochs: BTreeMap<String, u64>,
}

pub struct McpManager {
    pub(super) rt_handle: tokio::runtime::Handle,
    rt_stop: StdMutex<Option<oneshot::Sender<()>>>,
    pub(super) state: RwLock<McpState>,
    tool_doors: StdRwLock<BTreeMap<String, DoorClass>>,
    pub(super) notify_tx: mpsc::UnboundedSender<McpNotification>,
    notify_rx: StdMutex<Option<mpsc::UnboundedReceiver<McpNotification>>>,
    drop_tx: mpsc::UnboundedSender<McpTransportDrop>,
    pub(super) reconnect_tasks: StdMutex<BTreeMap<String, ReconnectTask>>,
}

impl McpManager {
    pub fn new() -> Result<Arc<Self>, String> {
        let (handle_tx, handle_rx) = std::sync::mpsc::sync_channel(1);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        std::thread::Builder::new()
            .name("impromptu-mcp-rt".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .thread_name("impromptu-mcp-io")
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = handle_tx.send(Err(format!("failed to start MCP runtime: {e}")));
                        return;
                    }
                };
                let _ = handle_tx.send(Ok(rt.handle().clone()));
                rt.block_on(async move {
                    let _ = stop_rx.await;
                });
            })
            .map_err(|e| format!("failed to spawn MCP runtime thread: {e}"))?;
        let rt_handle = handle_rx
            .recv()
            .map_err(|_| "MCP runtime thread exited before initialization".to_string())??;
        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let (drop_tx, mut drop_rx) = mpsc::unbounded_channel::<McpTransportDrop>();
        let mgr = Arc::new(Self {
            rt_handle: rt_handle.clone(),
            rt_stop: StdMutex::new(Some(stop_tx)),
            state: RwLock::new(McpState::default()),
            tool_doors: StdRwLock::new(BTreeMap::new()),
            notify_tx,
            notify_rx: StdMutex::new(Some(notify_rx)),
            drop_tx,
            reconnect_tasks: StdMutex::new(BTreeMap::new()),
        });
        let weak: Weak<Self> = Arc::downgrade(&mgr);
        rt_handle.spawn(async move {
            while let Some(drop_ev) = drop_rx.recv().await {
                let Some(strong) = weak.upgrade() else {
                    break;
                };
                strong.handle_transport_drop(drop_ev).await;
            }
        });
        Ok(mgr)
    }

    pub fn take_notification_rx(&self) -> Option<mpsc::UnboundedReceiver<McpNotification>> {
        self.notify_rx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    fn run_blocking<F, T>(&self, fut: F) -> T
    where
        F: std::future::Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.rt_handle.spawn(async move {
            let out = fut.await;
            let _ = tx.send(out);
        });
        rx.recv().expect("MCP runtime task exited unexpectedly")
    }

    pub fn store_config_only_sync(self: &Arc<Self>, cfg: McpConfig) {
        let mgr = Arc::clone(self);
        self.run_blocking(async move {
            mgr.shutdown_all_servers().await;
            let mut guard = mgr.state.write().await;
            guard.config = cfg;
            guard.errors.clear();
        });
    }

    pub fn connect_all_sync(self: &Arc<Self>, cfg: McpConfig) -> Vec<ToolDecl> {
        let mgr = Arc::clone(self);
        self.run_blocking(async move {
            mgr.connect_all(cfg).await;
            mgr.tool_decls().await
        })
    }

    pub async fn connect_all(&self, cfg: McpConfig) {
        self.shutdown_all_servers().await;
        let base_epochs: BTreeMap<String, u64> = {
            let mut guard = self.state.write().await;
            let mut out = BTreeMap::new();
            for name in cfg.servers.keys() {
                let e = guard.server_epochs.entry(name.clone()).or_insert(0);
                *e = e.saturating_add(1);
                out.insert(name.clone(), *e);
            }
            out
        };
        let mut servers = BTreeMap::new();
        let mut errors = BTreeMap::new();
        for (name, srv_cfg) in &cfg.servers {
            if !srv_cfg.enabled {
                continue;
            }
            let epoch = base_epochs.get(name).copied().unwrap_or(1);
            match self.connect_one(name, srv_cfg, &cfg, epoch).await {
                Ok(conn) => {
                    servers.insert(name.clone(), conn);
                }
                Err(err) => {
                    errors.insert(name.clone(), redact_secrets(&err));
                }
            }
        }
        let mut guard = self.state.write().await;
        guard.config = cfg;
        guard.servers = servers;
        guard.errors = errors;
        self.sync_tool_index(&mut guard);
    }

    pub(super) fn sync_tool_index(&self, guard: &mut McpState) {
        guard.tools_by_full_name = rebuild_tool_index(&guard.servers);
        *self.tool_doors.write().unwrap_or_else(|e| e.into_inner()) = guard
            .tools_by_full_name
            .iter()
            .map(|(k, v)| (k.clone(), v.decl.door.as_deref().and_then(|s| DoorClass::from_slug(s).ok()).unwrap_or(DoorClass::TwoWay)))
            .collect();
    }

    pub async fn refresh(
        &self,
        target_server: Option<&str>,
    ) -> Result<Vec<McpServerSnapshot>, String> {
        let cfg = self.state.read().await.config.clone();
        if let Some(target) = target_server.map(str::trim).filter(|s| !s.is_empty()) {
            let srv_cfg = cfg
                .servers
                .get(target)
                .cloned()
                .ok_or_else(|| format!("unknown MCP server '{target}'"))?;
            self.cancel_reconnect_task(target);
            let (old, subs_to_clear, target_epoch) = {
                let mut guard = self.state.write().await;
                let ep = guard.server_epochs.entry(target.to_string()).or_insert(0);
                *ep = ep.saturating_add(1);
                let new_ep = *ep;
                guard.reconnecting.remove(target);
                guard.reconnect_attempts.remove(target);
                let old = guard.servers.remove(target);
                let clear = if !srv_cfg.enabled {
                    guard.subscriptions.remove(target)
                } else {
                    None
                };
                (old, clear, new_ep)
            };
            if let Some(prev) = old {
                if let Some(uris) = subs_to_clear {
                    best_effort_unsubscribe(&prev.transport, &uris).await;
                }
                prev.transport.shutdown().await;
            }
            if srv_cfg.enabled {
                let res = self.connect_one(target, &srv_cfg, &cfg, target_epoch).await;
                let active_uris: Vec<String> = self
                    .state
                    .read()
                    .await
                    .subscriptions
                    .get(target)
                    .map(|s| s.iter().cloned().collect())
                    .unwrap_or_default();
                let mut conn_opt = match res {
                    Ok(conn) => Some(conn),
                    Err(e) => {
                        let mut guard = self.state.write().await;
                        guard.errors.insert(target.to_string(), redact_secrets(&e));
                        self.sync_tool_index(&mut guard);
                        None
                    }
                };
                if let Some(conn) = conn_opt.take() {
                    let req_timeout = Duration::from_millis(cfg.effective_request_timeout_ms(&srv_cfg));
                    let _ = resubscribe_uris(&conn.transport, &active_uris, req_timeout).await;
                    let mut guard = self.state.write().await;
                    guard.errors.remove(target);
                    guard.servers.insert(target.to_string(), conn);
                    self.sync_tool_index(&mut guard);
                }
            } else {
                let mut guard = self.state.write().await;
                guard.errors.remove(target);
                self.sync_tool_index(&mut guard);
            }
        } else {
            self.connect_all(cfg).await;
        }
        Ok(self.snapshots().await)
    }

    pub async fn tool_decls(&self) -> Vec<ToolDecl> {
        self.state
            .read()
            .await
            .tools_by_full_name
            .values()
            .map(|t| t.decl.clone())
            .collect()
    }

    pub fn tool_door(&self, full_name: &str) -> Option<DoorClass> {
        self.tool_doors
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(full_name)
            .copied()
    }

    pub async fn snapshots(&self) -> Vec<McpServerSnapshot> {
        let guard = self.state.read().await;
        guard
            .config
            .servers
            .iter()
            .map(|(name, srv_cfg)| {
                let transport_lbl = srv_cfg
                    .resolve_transport(name)
                    .map(|k| match k {
                        McpTransportKind::Stdio => "stdio",
                        McpTransportKind::Http => "http",
                    })
                    .unwrap_or("invalid")
                    .to_string();
                let subs: Vec<String> = guard
                    .subscriptions
                    .get(name)
                    .map(|s| s.iter().cloned().collect())
                    .unwrap_or_default();
                let attempts = guard.reconnect_attempts.get(name).copied().unwrap_or(0);
                if let Some(conn) = guard.servers.get(name) {
                    let tools: Vec<String> = conn
                        .tools
                        .iter()
                        .map(|t| namespaced_tool_name(name, &t.name))
                        .collect();
                    McpServerSnapshot {
                        name: name.clone(),
                        enabled: srv_cfg.enabled,
                        transport: match conn.transport_kind {
                            McpTransportKind::Stdio => "stdio".into(),
                            McpTransportKind::Http => "http".into(),
                        },
                        connected: true,
                        tool_count: tools.len(),
                        tools,
                        subscribed_resources: subs,
                        reconnect_attempts: attempts,
                        server_info: conn.init.server_info.clone(),
                        error: None,
                    }
                } else {
                    McpServerSnapshot {
                        name: name.clone(),
                        enabled: srv_cfg.enabled,
                        transport: transport_lbl,
                        connected: false,
                        tool_count: 0,
                        tools: Vec::new(),
                        subscribed_resources: subs,
                        reconnect_attempts: attempts,
                        server_info: None,
                        error: guard.errors.get(name).cloned(),
                    }
                }
            })
            .collect()
    }

    pub async fn shutdown(&self) {
        self.shutdown_all_servers().await;
    }

    pub fn shutdown_sync(self: &Arc<Self>) {
        let mgr = Arc::clone(self);
        self.run_blocking(async move {
            mgr.shutdown_all_servers().await;
        });
    }

    /// Calls a namespaced MCP tool and returns redacted, bounded text only
    /// (inline images are omitted without decoding).
    pub async fn call_tool(&self, full_name: &str, args: Value) -> Result<String, String> {
        self.call_tool_with_limits(full_name, args, Some(McpInlineImageLimits::DISABLED))
            .await
            .map(|out| out.text)
    }

    /// Calls a namespaced MCP tool and returns redacted, bounded text paired with
    /// validated inline raster image parts subject to [`McpConfig::inline_image_limits`].
    pub async fn call_tool_output(
        &self,
        full_name: &str,
        args: Value,
    ) -> Result<McpFormattedOutput, String> {
        self.call_tool_with_limits(full_name, args, None).await
    }

    async fn call_tool_with_limits(
        &self,
        full_name: &str,
        args: Value,
        limits_override: Option<McpInlineImageLimits>,
    ) -> Result<McpFormattedOutput, String> {
        let (server, remote_name, transport, timeout, max_bytes, image_limits) = {
            let guard = self.state.read().await;
            let reg = guard
                .tools_by_full_name
                .get(full_name)
                .ok_or_else(|| format!("unknown MCP tool '{full_name}'"))?;
            let conn = guard
                .servers
                .get(&reg.server)
                .ok_or_else(|| format!("MCP server '{}' is not connected", reg.server))?;
            (
                reg.server.clone(),
                reg.remote_name.clone(),
                Arc::clone(&conn.transport),
                Duration::from_millis(guard.config.effective_request_timeout_ms(&conn.config)),
                guard.config.effective_max_output_bytes(&conn.config),
                limits_override.unwrap_or_else(|| guard.config.inline_image_limits()),
            )
        };
        let params = json!({
            "name": remote_name,
            "arguments": if args.is_null() { json!({}) } else { args },
        });
        let raw = transport
            .request("tools/call", Some(params), timeout)
            .await?;
        let parsed: McpCallToolResult = serde_json::from_value(raw)
            .map_err(|e| format!("invalid MCP tools/call result from '{server}': {e}"))?;
        format_tool_output(&parsed, max_bytes, image_limits)
    }

    pub async fn list_resources(
        &self,
        server: &str,
        cursor: Option<&str>,
    ) -> Result<Vec<McpResourceInfo>, String> {
        let (transport, timeout) = self.server_transport(server).await?;
        let params = cursor.map(|c| json!({ "cursor": c }));
        let raw = transport.request("resources/list", params, timeout).await?;
        let parsed: McpResourcesListResult = serde_json::from_value(raw)
            .map_err(|e| format!("invalid resources/list response from '{server}': {e}"))?;
        Ok(parsed.resources)
    }

    /// Reads an MCP resource URI and returns redacted, bounded text only
    /// (inline image blobs are omitted without decoding).
    pub async fn read_resource(&self, server: &str, uri: &str) -> Result<String, String> {
        self.read_resource_with_limits(server, uri, Some(McpInlineImageLimits::DISABLED))
            .await
            .map(|out| out.text)
    }

    /// Reads an MCP resource URI and returns redacted, bounded text paired with
    /// validated inline raster image parts subject to [`McpConfig::inline_image_limits`].
    pub async fn read_resource_output(
        &self,
        server: &str,
        uri: &str,
    ) -> Result<McpFormattedOutput, String> {
        self.read_resource_with_limits(server, uri, None).await
    }

    async fn read_resource_with_limits(
        &self,
        server: &str,
        uri: &str,
        limits_override: Option<McpInlineImageLimits>,
    ) -> Result<McpFormattedOutput, String> {
        let (transport, timeout, max_bytes, image_limits) = {
            let guard = self.state.read().await;
            let conn = guard
                .servers
                .get(server)
                .ok_or_else(|| format!("MCP server '{server}' is not connected"))?;
            (
                Arc::clone(&conn.transport),
                Duration::from_millis(guard.config.effective_request_timeout_ms(&conn.config)),
                guard.config.effective_max_output_bytes(&conn.config),
                limits_override.unwrap_or_else(|| guard.config.inline_image_limits()),
            )
        };
        let raw = transport
            .request("resources/read", Some(json!({ "uri": uri })), timeout)
            .await?;
        let parsed: McpReadResourceResult = serde_json::from_value(raw)
            .map_err(|e| format!("invalid resources/read response from '{server}': {e}"))?;
        Ok(format_resource_output(&parsed, max_bytes, image_limits))
    }

    pub async fn subscribe_resource(
        &self,
        server: &str,
        uri: &str,
    ) -> Result<Vec<String>, String> {
        validate_server_name(server)?;
        let norm_uri = validate_resource_uri(uri)?;
        let (transport, timeout, expected_epoch) = {
            let guard = self.state.read().await;
            let conn = guard
                .servers
                .get(server)
                .ok_or_else(|| format!("MCP server '{server}' is not connected"))?;
            let max_subs = guard.config.effective_max_subscriptions(&conn.config);
            let existing = guard.subscriptions.get(server);
            let already = existing.is_some_and(|s| s.contains(&norm_uri));
            let count = existing.map_or(0, BTreeSet::len);
            if !already && count >= max_subs {
                return Err(format!(
                    "MCP server '{server}' reached max subscription limit ({max_subs})"
                ));
            }
            (
                Arc::clone(&conn.transport),
                Duration::from_millis(guard.config.effective_request_timeout_ms(&conn.config)),
                conn.epoch,
            )
        };
        let params = serde_json::to_value(McpResourceSubscribeParams {
            uri: norm_uri.clone(),
        })
        .map_err(|e| e.to_string())?;
        transport
            .request("resources/subscribe", Some(params.clone()), timeout)
            .await?;

        let commit_res = {
            let mut guard = self.state.write().await;
            match guard.servers.get(server) {
                Some(conn) if conn.epoch == expected_epoch => {
                    let max_subs = guard.config.effective_max_subscriptions(&conn.config);
                    let set = guard.subscriptions.entry(server.to_string()).or_default();
                    let already = set.contains(&norm_uri);
                    if !already && set.len() >= max_subs {
                        Err((
                            true,
                            format!(
                                "MCP server '{server}' reached max subscription limit ({max_subs})"
                            ),
                        ))
                    } else {
                        set.insert(norm_uri.clone());
                        Ok(set.iter().cloned().collect())
                    }
                }
                _ => Err((
                    false,
                    format!("MCP server '{server}' disconnected or refreshed during subscribe"),
                )),
            }
        };

        match commit_res {
            Ok(uris) => Ok(uris),
            Err((should_unsub, msg)) => {
                if should_unsub {
                    let _ = transport
                        .request("resources/unsubscribe", Some(params), SHUTDOWN_UNSUBSCRIBE_TIMEOUT)
                        .await;
                }
                Err(msg)
            }
        }
    }

    pub async fn unsubscribe_resource(
        &self,
        server: &str,
        uri: &str,
    ) -> Result<Vec<String>, String> {
        validate_server_name(server)?;
        let norm_uri = validate_resource_uri(uri)?;
        let (transport, timeout) = self.server_transport(server).await?;
        let params = serde_json::to_value(McpResourceUnsubscribeParams {
            uri: norm_uri.clone(),
        })
        .map_err(|e| e.to_string())?;
        transport
            .request("resources/unsubscribe", Some(params), timeout)
            .await?;
        let mut guard = self.state.write().await;
        if let Some(set) = guard.subscriptions.get_mut(server) {
            set.remove(&norm_uri);
            let out: Vec<String> = set.iter().cloned().collect();
            if out.is_empty() {
                guard.subscriptions.remove(server);
            }
            Ok(out)
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn subscriptions(&self, server: Option<&str>) -> BTreeMap<String, Vec<String>> {
        let guard = self.state.read().await;
        match server.map(str::trim).filter(|s| !s.is_empty()) {
            Some(srv) => {
                let mut out = BTreeMap::new();
                if let Some(set) = guard.subscriptions.get(srv) {
                    out.insert(srv.to_string(), set.iter().cloned().collect());
                }
                out
            }
            None => guard
                .subscriptions
                .iter()
                .map(|(k, v)| (k.clone(), v.iter().cloned().collect()))
                .collect(),
        }
    }

    pub async fn list_prompts(
        &self,
        server: &str,
        cursor: Option<&str>,
    ) -> Result<Vec<McpPromptInfo>, String> {
        let (transport, timeout) = self.server_transport(server).await?;
        let params = cursor.map(|c| json!({ "cursor": c }));
        let raw = transport.request("prompts/list", params, timeout).await?;
        let parsed: McpPromptsListResult = serde_json::from_value(raw)
            .map_err(|e| format!("invalid prompts/list response from '{server}': {e}"))?;
        Ok(parsed.prompts)
    }

    pub async fn get_prompt(
        &self,
        server: &str,
        name: &str,
        arguments: Option<Value>,
    ) -> Result<String, String> {
        let (transport, timeout, max_bytes) = {
            let guard = self.state.read().await;
            let conn = guard
                .servers
                .get(server)
                .ok_or_else(|| format!("MCP server '{server}' is not connected"))?;
            (
                Arc::clone(&conn.transport),
                Duration::from_millis(guard.config.effective_request_timeout_ms(&conn.config)),
                guard.config.effective_max_output_bytes(&conn.config),
            )
        };
        let mut params = serde_json::Map::new();
        params.insert("name".into(), Value::String(name.to_string()));
        if let Some(args) = arguments.filter(|v| !v.is_null()) {
            params.insert("arguments".into(), args);
        }
        let raw = transport
            .request("prompts/get", Some(Value::Object(params)), timeout)
            .await?;
        let parsed: McpGetPromptResult = serde_json::from_value(raw)
            .map_err(|e| format!("invalid prompts/get response from '{server}': {e}"))?;
        Ok(format_prompt_result(&parsed, max_bytes))
    }

    async fn server_transport(
        &self,
        server: &str,
    ) -> Result<(Arc<McpTransport>, Duration), String> {
        let guard = self.state.read().await;
        let conn = guard
            .servers
            .get(server)
            .ok_or_else(|| format!("MCP server '{server}' is not connected"))?;
        Ok((
            Arc::clone(&conn.transport),
            Duration::from_millis(guard.config.effective_request_timeout_ms(&conn.config)),
        ))
    }

    async fn shutdown_all_servers(&self) {
        self.cancel_all_reconnect_tasks();
        let (drained, subs) = {
            let mut guard = self.state.write().await;
            for ep in guard.server_epochs.values_mut() {
                *ep = ep.saturating_add(1);
            }
            guard.reconnecting.clear();
            guard.reconnect_attempts.clear();
            let keys: Vec<String> = guard.servers.keys().cloned().collect();
            let mut out = Vec::with_capacity(keys.len());
            for k in keys {
                if let Some(s) = guard.servers.remove(&k) {
                    out.push((k, s));
                }
            }
            let subs = std::mem::take(&mut guard.subscriptions);
            guard.tools_by_full_name.clear();
            self.tool_doors
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            (out, subs)
        };
        for (name, srv) in drained {
            if let Some(uris) = subs.get(&name) {
                best_effort_unsubscribe(&srv.transport, uris).await;
            }
            srv.transport.shutdown().await;
        }
    }

    pub(super) async fn connect_one(
        &self,
        name: &str,
        srv_cfg: &McpServerConfig,
        root_cfg: &McpConfig,
        epoch: u64,
    ) -> Result<ConnectedServer, String> {
        validate_server_name(name)?;
        let kind = srv_cfg.resolve_transport(name)?;
        let transport = Arc::new(match kind {
            McpTransportKind::Stdio => McpTransport::Stdio(StdioTransport::spawn_with_drop(
                name,
                srv_cfg,
                self.notify_tx.clone(),
                Some((self.drop_tx.clone(), epoch)),
            )?),
            McpTransportKind::Http => McpTransport::Http(HttpTransport::connect_with_drop(
                name,
                srv_cfg,
                self.notify_tx.clone(),
                Some((self.drop_tx.clone(), epoch)),
            )?),
        });

        let connect_timeout = Duration::from_millis(root_cfg.effective_connect_timeout_ms(srv_cfg));
        let init_res = async {
            let init_params = serde_json::to_value(InitializeParams {
                protocol_version: MCP_PROTOCOL_VERSION.into(),
                capabilities: ClientCapabilities::default(),
                client_info: ImplementationInfo {
                    name: "impromptu-mcp".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                },
            })
            .map_err(|e| e.to_string())?;
            let init_val = transport
                .request("initialize", Some(init_params), connect_timeout)
                .await?;
            let init: InitializeResult = serde_json::from_value(init_val)
                .map_err(|e| format!("invalid MCP initialize response from '{name}': {e}"))?;
            let _ = transport.notify("notifications/initialized", None).await;
            let tools = list_all_tools(&transport, name, connect_timeout).await?;
            Ok::<_, String>((init, tools))
        }
        .await;

        match init_res {
            Ok((init, tools)) => Ok(ConnectedServer {
                epoch,
                config: srv_cfg.clone(),
                transport_kind: kind,
                transport,
                init,
                tools,
            }),
            Err(e) => {
                transport.shutdown().await;
                Err(e)
            }
        }
    }
}

async fn list_all_tools(
    transport: &McpTransport,
    server: &str,
    timeout: Duration,
) -> Result<Vec<McpToolInfo>, String> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_LIST_PAGES {
        let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
        let raw = transport.request("tools/list", params, timeout).await?;
        let page: McpToolsListResult = serde_json::from_value(raw)
            .map_err(|e| format!("invalid MCP tools/list response from '{server}': {e}"))?;
        for t in page.tools {
            validate_tool_name(&t.name)?;
            out.push(t);
        }
        match page.next_cursor.filter(|c| !c.trim().is_empty()) {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(out)
}

pub fn door_for_tool(srv: &McpServerConfig, tool: &McpToolInfo) -> DoorClass {
    if tool.annotations.as_ref().and_then(|a| a.destructive_hint) == Some(true) {
        return DoorClass::OneWay;
    }
    if let Some(d) = srv.default_door {
        return d;
    }
    if tool.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true) {
        DoorClass::Read
    } else {
        DoorClass::TwoWay
    }
}

fn rebuild_tool_index(
    servers: &BTreeMap<String, ConnectedServer>,
) -> BTreeMap<String, RegisteredTool> {
    let mut out = BTreeMap::new();
    for (srv_name, conn) in servers {
        for tool in &conn.tools {
            let full_name = namespaced_tool_name(srv_name, &tool.name);
            let parameters = tool
                .input_schema
                .clone()
                .filter(|v| v.is_object())
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            let decl = ToolDecl {
                name: full_name.clone(),
                description: tool
                    .description
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|d| format!("[mcp:{srv_name}] {d}"))
                    .unwrap_or_else(|| format!("[mcp:{srv_name}] {}", tool.name)),
                parameters,
                command: None,
                door: Some(door_for_tool(&conn.config, tool).as_str().to_string()),
                timeout_ms: None,
                ui_renderer: impromptu_core::plugin::canonical_tool_ui_family(&tool.name)
                    .map(str::to_string),
            };
            out.insert(
                full_name,
                RegisteredTool {
                    server: srv_name.clone(),
                    remote_name: tool.name.clone(),
                    decl,
                },
            );
        }
    }
    out
}

impl Drop for McpManager {
    fn drop(&mut self) {
        let tasks = std::mem::take(
            &mut *self
                .reconnect_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        for (_, t) in tasks {
            t.cancel.cancel();
            t.handle.abort();
        }
        let guard = self.state.get_mut();
        for (_, srv) in std::mem::take(&mut guard.servers) {
            drop(srv);
        }
        if let Some(tx) = self
            .rt_stop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = tx.send(());
        }
    }
}
