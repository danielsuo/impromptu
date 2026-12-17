use super::super::protocol::EmitMsg;
use super::methods::{
    validate_rpc_version, HelloParams, HelloReply, ShutdownParams, CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_STATE_GET,
};
use super::payloads::{StateGetParams, StateGetResult};
use crate::rpc::{MethodSpec, RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use crate::TurnState;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::sync::SetOnce;
use tokio_util::sync::CancellationToken;

/// Registers standard `plugin/hello` (with `rpc_version` verification) and `plugin/shutdown`
/// (cancelling `shutdown` token) on a plugin's [`RpcRegistry`].
pub fn register_plugin_lifecycle<F>(
    registry: &mut RpcRegistry,
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    shutdown: CancellationToken,
    on_hello: F,
) -> Result<(), String>
where
    F: Fn(HelloParams, &mut HelloReply) -> Result<(), RpcError> + Send + Sync + 'static,
{
    let on_hello = Arc::new(on_hello);
    registry.register_rpc(METHOD_PLUGIN_HELLO, move |params: HelloParams| {
        let on_hello = on_hello.clone();
        async move {
            validate_rpc_version(plugin_name, params.rpc_version)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let mut reply = HelloReply {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                name: Some(plugin_name.to_string()),
                version: plugin_version.map(str::to_string),
                ..Default::default()
            };
            on_hello(params, &mut reply)?;
            Ok(reply)
        }
    })?;
    registry.register_notify(METHOD_PLUGIN_SHUTDOWN, move |_params: ShutdownParams| {
        let shutdown = shutdown.clone();
        async move {
            shutdown.cancel();
            Ok(())
        }
    })?;
    Ok(())
}

/// Parses `--config <path>` or `--config=<path>` from CLI arguments.
pub fn parse_config_cli_arg<I>(args: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = String>,
{
    let mut take_next = false;
    for arg in args.into_iter().skip(1) {
        if take_next {
            return Some(PathBuf::from(arg));
        }
        if arg == "--config" {
            take_next = true;
        } else if let Some(rest) = arg.strip_prefix("--config=").filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

/// Parses required [`TurnState`] from an `event/handle` payload (`include_state = true`).
pub fn parse_agent_state(
    plugin_name: &str,
    kind: &str,
    state: Option<Value>,
) -> Result<TurnState, RpcError> {
    let raw = state.ok_or_else(|| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!("{plugin_name} '{kind}' callback requires include_state = true (missing state)"),
        )
    })?;
    serde_json::from_value::<TurnState>(raw).map_err(|e| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!("{plugin_name} '{kind}' callback received invalid agent State: {e}"),
        )
    })
}

/// Sends an `event/emit` notification to `peer` if serialization succeeds.
pub async fn emit_event_msg(peer: &RpcPeer, msg: EmitMsg) {
    if let Ok(v) = serde_json::to_value(msg) {
        let _ = peer.notify(METHOD_EVENT_EMIT, v).await;
    }
}

/// Shared shutdown token and late-bound [`RpcPeer`] handle for out-of-process plugin servers.
#[derive(Clone, Default)]
pub struct PluginPeerSlot {
    pub stop: CancellationToken,
    peer: Arc<SetOnce<RpcPeer>>,
}

impl PluginPeerSlot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads `key` from the host's active `StateFn` via bidirectional [`METHOD_STATE_GET`] (`state/get`).
    pub async fn state_get(&self, key: impl Into<String>) -> Result<Option<Value>, RpcError> {
        let key = key.into();
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, "missing 'key'"));
        }
        if let Some(peer) = self.peer.get() {
            let res: StateGetResult = peer
                .call_typed(
                    METHOD_STATE_GET,
                    &StateGetParams { key: trimmed.to_string() },
                    None,
                    None,
                )
                .await?;
            return Ok(res.value);
        }
        Ok(None)
    }

    pub async fn wait(&self) -> Option<&RpcPeer> {
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => None,
            peer = self.peer.wait() => Some(peer),
        }
    }

    pub async fn emit(&self, kind: impl Into<String>, payload: Value) {
        if let Some(peer) = self.wait().await {
            let msg = EmitMsg {
                kind: kind.into(),
                payload,
                parts: Vec::new(),
                priority: 0,
                targets: Vec::new(),
            };
            emit_event_msg(peer, msg).await;
        }
    }

    pub fn try_emit(&self, msg: EmitMsg) {
        if let (Some(peer), Ok(v)) = (self.peer.get(), serde_json::to_value(msg)) {
            let _ = peer.try_notify(METHOD_EVENT_EMIT, v);
        }
    }

    async fn serve_with<H, Reg, F>(
        &self,
        plugin_name: &'static str,
        plugin_version: Option<&'static str>,
        on_hello: H,
        register: Reg,
        spawn_peer: F,
    ) -> Result<(), String>
    where
        H: Fn(HelloParams, &mut HelloReply) -> Result<(), RpcError> + Send + Sync + 'static,
        Reg: FnOnce(&mut RpcRegistry, &PluginPeerSlot) -> Result<(), String>,
        F: FnOnce(RpcRegistry) -> RpcPeer,
    {
        let mut reg = RpcRegistry::new();
        let advertised_methods: Arc<std::sync::OnceLock<Vec<MethodSpec>>> =
            Arc::new(std::sync::OnceLock::new());
        let advertised_for_hello = advertised_methods.clone();
        register_plugin_lifecycle(
            &mut reg,
            plugin_name,
            plugin_version,
            self.stop.clone(),
            move |params, reply| {
                on_hello(params, reply)?;
                if reply.methods.is_empty() {
                    if let Some(methods) = advertised_for_hello.get() {
                        reply.methods = methods.clone();
                    }
                }
                Ok(())
            },
        )?;
        register(&mut reg, self)?;
        let _ = advertised_methods.set(reg.specs());
        let peer = spawn_peer(reg);
        let _ = self.peer.set(peer.clone());
        tokio::select! {
            _ = self.stop.cancelled() => {
                peer.close();
                peer.wait_closed().await;
            }
            _ = peer.wait_closed() => {
                self.stop.cancel();
            }
        }
        Ok(())
    }

    pub async fn serve_stdio<H, Reg>(
        &self,
        plugin_name: &'static str,
        plugin_version: Option<&'static str>,
        on_hello: H,
        register: Reg,
    ) -> Result<(), String>
    where
        H: Fn(HelloParams, &mut HelloReply) -> Result<(), RpcError> + Send + Sync + 'static,
        Reg: FnOnce(&mut RpcRegistry, &PluginPeerSlot) -> Result<(), String>,
    {
        let sig_task = crate::process::spawn_signal_shutdown(&self.stop);
        crate::process::arm_parent_death_signal(&self.stop);
        let res = if self.stop.is_cancelled() {
            Ok(())
        } else {
            self.serve_with(plugin_name, plugin_version, on_hello, register, RpcPeer::stdio).await
        };
        self.stop.cancel();
        let _ = sig_task.await;
        res
    }

    pub async fn serve_io<R, W, H, Reg>(
        &self,
        plugin_name: &'static str,
        plugin_version: Option<&'static str>,
        reader: R,
        writer: W,
        on_hello: H,
        register: Reg,
    ) -> Result<(), String>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
        H: Fn(HelloParams, &mut HelloReply) -> Result<(), RpcError> + Send + Sync + 'static,
        Reg: FnOnce(&mut RpcRegistry, &PluginPeerSlot) -> Result<(), String>,
    {
        self.serve_with(plugin_name, plugin_version, on_hello, register, |reg| {
            RpcPeer::spawn(BufReader::new(reader), writer, reg)
        })
        .await
    }
}

/// Runs a `core::rpc` OOP plugin server over process `stdin`/`stdout`.
pub async fn serve_stdio_plugin<H, Reg>(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    on_hello: H,
    register: Reg,
) -> Result<(), String>
where
    H: Fn(HelloParams, &mut HelloReply) -> Result<(), RpcError> + Send + Sync + 'static,
    Reg: FnOnce(&mut RpcRegistry, &PluginPeerSlot) -> Result<(), String>,
{
    PluginPeerSlot::new().serve_stdio(plugin_name, plugin_version, on_hello, register).await
}

/// Runs a `core::rpc` OOP plugin server over arbitrary async `reader`/`writer` streams.
pub async fn serve_plugin_io<R, W, H, Reg>(
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    reader: R,
    writer: W,
    on_hello: H,
    register: Reg,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
    H: Fn(HelloParams, &mut HelloReply) -> Result<(), RpcError> + Send + Sync + 'static,
    Reg: FnOnce(&mut RpcRegistry, &PluginPeerSlot) -> Result<(), String>,
{
    PluginPeerSlot::new().serve_io(plugin_name, plugin_version, reader, writer, on_hello, register).await
}
