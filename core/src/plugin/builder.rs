//! LLM-free OOP [`PluginBuilder`] driving `core::rpc` (`PluginPeerSlot`) servers.

use super::lifecycle::{
    ConfigReloadParams, ConfigReloadResult, EventEnvelope, EventHandleResult, EventParams,
    HelloParams, HelloReply, HostContext, ToolCallEnvelope, ToolCallParams, ToolCallResult,
    ToolsListParams, ToolsListResult,
};
use super::peer::{emit_event_msg, PluginPeerSlot};
use super::protocol::{CallbackDecl, EmitMsg, ModelDecl, TableDecl, ToolDecl};
use super::{
    CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD, METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use crate::lock_or_recover;
use crate::rpc::schema::schema_for;
use crate::rpc::{MethodSpec, RpcChunkSink, RpcError, RpcErrorCode, RpcRegistry};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::SetOnce;
use tokio_util::sync::CancellationToken;

type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type HelloHook = Arc<
    dyn Fn(HelloParams, &mut HelloReply, &PluginPeerSlot) -> Result<(), RpcError> + Send + Sync,
>;
type EventHandleHook = Arc<
    dyn Fn(EventParams, BTreeMap<String, Value>) -> BoxFut<Result<EventHandleResult, RpcError>>
        + Send
        + Sync,
>;
type EventObserveHook = Arc<dyn Fn(EventParams) -> BoxFut<Result<(), RpcError>> + Send + Sync>;
type ToolCallHook = Arc<
    dyn Fn(ToolCallEnvelope, CancellationToken) -> BoxFut<Result<ToolCallResult, RpcError>>
        + Send
        + Sync,
>;
type RpcRegHook = Arc<dyn Fn(&mut RpcRegistry) -> Result<(), String> + Send + Sync>;
type SourceHook =
    Arc<dyn Fn(HostContext, PluginEmitter, CancellationToken) -> BoxFut<()> + Send + Sync>;

/// Static capability metadata exported by [`PluginBuilder`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginMetadata {
    pub name: String,
    pub version: Option<String>,
    pub tools: Vec<ToolDecl>,
    pub callbacks: Vec<CallbackDecl>,
    pub tables: Vec<TableDecl>,
    pub models: Vec<ModelDecl>,
    pub config_schema: Option<Value>,
    pub has_background_source: bool,
}

/// Event emitter passed to [`PluginBuilder::source`] tasks.
#[derive(Clone)]
pub struct PluginEmitter(pub PluginPeerSlot);

impl PluginEmitter {
    pub fn peer_slot(&self) -> &PluginPeerSlot {
        &self.0
    }

    pub async fn emit(&self, msg: EmitMsg) -> Result<(), String> {
        if let Some(peer) = self.0.wait().await {
            emit_event_msg(peer, msg).await;
        }
        Ok(())
    }

    pub fn try_emit(&self, msg: EmitMsg) -> Result<(), String> {
        self.0.try_emit(msg);
        Ok(())
    }

    pub async fn emit_event(&self, kind: impl Into<String>, payload: Value) -> Result<(), String> {
        self.emit(EmitMsg {
            kind: kind.into(),
            payload,
            parts: Vec::new(),
            priority: 0,
            targets: Vec::new(),
        })
        .await
    }

    /// Issues a typed JSON-RPC request back to the host peer (used by domain extension traits
    /// such as `ui/prompt` without coupling `core/` to domain payloads).
    pub async fn call_typed<P, R>(
        &self,
        method: &str,
        params: &P,
        timeout: Option<std::time::Duration>,
    ) -> Result<R, RpcError>
    where
        P: Serialize + Sync,
        R: DeserializeOwned,
    {
        let peer = self.0.wait().await.ok_or_else(|| {
            RpcError::new(
                RpcErrorCode::InternalError,
                format!("{method} unavailable: host peer closed"),
            )
        })?;
        peer.call_typed(method, params, timeout, None).await
    }
}

/// Domain-free OOP `core::rpc` plugin builder driving [`Self::serve_stdio`] / [`Self::serve_io`].
/// Domain plugins (such as `packages/turn`) can use this directly; `host/` layers typed helpers
/// (`tool_func`, `on_compact`, `on_model_complete`, `prompt_ui`) on top via generic RPC hooks.
#[derive(Clone)]
pub struct PluginBuilder {
    name: &'static str,
    version: Option<&'static str>,
    slot: PluginPeerSlot,
    tools: Vec<ToolDecl>,
    callbacks: Vec<CallbackDecl>,
    tables: Vec<TableDecl>,
    models: Vec<ModelDecl>,
    config_schema: Option<Value>,
    has_background_source: bool,
    on_hello: Option<HelloHook>,
    on_event_handle: Option<EventHandleHook>,
    on_event_observe: Option<EventObserveHook>,
    on_tool_call: Option<ToolCallHook>,
    extra_rpcs: Vec<RpcRegHook>,
    sources: Vec<SourceHook>,
}

impl PluginBuilder {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            version: None,
            slot: PluginPeerSlot::new(),
            tools: Vec::new(),
            callbacks: Vec::new(),
            tables: Vec::new(),
            models: Vec::new(),
            config_schema: None,
            has_background_source: false,
            on_hello: None,
            on_event_handle: None,
            on_event_observe: None,
            on_tool_call: None,
            extra_rpcs: Vec::new(),
            sources: Vec::new(),
        }
    }

    pub fn version(mut self, version: &'static str) -> Self {
        self.version = Some(version);
        self
    }

    pub fn slot(&self) -> &PluginPeerSlot {
        &self.slot
    }

    pub fn with_slot(mut self, slot: PluginPeerSlot) -> Self {
        self.slot = slot;
        self
    }

    pub fn config_schema(mut self, schema: Value) -> Self {
        self.config_schema = Some(schema);
        self
    }

    pub fn config<C: JsonSchema>(mut self) -> Self {
        self.config_schema = Some(schema_for::<C>());
        self
    }

    pub fn has_background_source(mut self, flag: bool) -> Self {
        self.has_background_source = flag;
        self
    }

    pub fn tool_decl(mut self, decl: ToolDecl) -> Self {
        self.tools.push(decl);
        self
    }

    pub fn tool_decls_extend(mut self, decls: impl IntoIterator<Item = ToolDecl>) -> Self {
        self.tools.extend(decls);
        self
    }

    pub fn on_tool_call<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(ToolCallEnvelope, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ToolCallResult, RpcError>> + Send + 'static,
    {
        self.on_tool_call = Some(Arc::new(move |env, cancel| Box::pin(f(env, cancel))));
        self
    }

    pub fn callback(mut self, decl: CallbackDecl) -> Self {
        self.callbacks.push(decl);
        self
    }

    pub fn callbacks(mut self, decls: impl IntoIterator<Item = CallbackDecl>) -> Self {
        self.callbacks.extend(decls);
        self
    }

    pub fn table(mut self, decl: TableDecl) -> Self {
        self.tables.push(decl);
        self
    }

    pub fn model(mut self, decl: ModelDecl) -> Self {
        self.models.push(decl);
        self
    }

    pub fn on_hello<F>(mut self, f: F) -> Self
    where
        F: Fn(HelloParams, &mut HelloReply, &PluginPeerSlot) -> Result<(), RpcError>
            + Send
            + Sync
            + 'static,
    {
        if let Some(prev) = self.on_hello.take() {
            self.on_hello = Some(Arc::new(move |params, reply, slot| {
                prev(params.clone(), reply, slot)?;
                f(params, reply, slot)
            }));
        } else {
            self.on_hello = Some(Arc::new(f));
        }
        self
    }

    pub fn on_event_handle<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(EventParams) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<EventHandleResult, RpcError>> + Send + 'static,
    {
        self.on_event_handle = Some(Arc::new(move |p, _trusted| Box::pin(f(p))));
        self
    }

    pub fn on_event_handle_with_trusted<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(EventParams, BTreeMap<String, Value>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<EventHandleResult, RpcError>> + Send + 'static,
    {
        self.on_event_handle = Some(Arc::new(move |p, trusted| Box::pin(f(p, trusted))));
        self
    }

    pub fn on_event_observe<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(EventParams) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), RpcError>> + Send + 'static,
    {
        self.on_event_observe = Some(Arc::new(move |p| Box::pin(f(p))));
        self
    }

    pub fn on_config_reload<F, Fut>(self, f: F) -> Self
    where
        F: Fn(ConfigReloadParams) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ConfigReloadResult, RpcError>> + Send + 'static,
    {
        self.rpc_method(METHOD_CONFIG_RELOAD, f)
    }

    pub fn rpc_method<P, R, F, Fut>(mut self, method: &'static str, f: F) -> Self
    where
        P: DeserializeOwned + JsonSchema + Send + 'static,
        R: Serialize + JsonSchema + Send + 'static,
        F: Fn(P) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, RpcError>> + Send + 'static,
    {
        let f = Arc::new(f);
        self.extra_rpcs.push(Arc::new(move |reg| {
            let f = f.clone();
            reg.register_rpc(method, move |params: P| {
                let f = f.clone();
                async move { f(params).await }
            })
        }));
        self
    }

    pub fn rpc_stream_method<P, C, R, F, Fut>(mut self, method: &'static str, f: F) -> Self
    where
        P: DeserializeOwned + JsonSchema + Send + 'static,
        C: Serialize + JsonSchema + Send + 'static,
        R: Serialize + JsonSchema + Send + 'static,
        F: Fn(P, RpcChunkSink<C>, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, RpcError>> + Send + 'static,
    {
        let f = Arc::new(f);
        self.extra_rpcs.push(Arc::new(move |reg| {
            let f = f.clone();
            reg.register_stream(method, move |params: P, sink, cancel| {
                let f = f.clone();
                async move { f(params, sink, cancel).await }
            })
        }));
        self
    }

    pub fn rpc_notify_method<P, F, Fut>(mut self, method: &'static str, f: F) -> Self
    where
        P: DeserializeOwned + JsonSchema + Send + 'static,
        F: Fn(P) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), RpcError>> + Send + 'static,
    {
        let f = Arc::new(f);
        self.extra_rpcs.push(Arc::new(move |reg| {
            let f = f.clone();
            reg.register_notify(method, move |params: P| {
                let f = f.clone();
                async move { f(params).await }
            })
        }));
        self
    }

    pub fn source<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(HostContext, PluginEmitter, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.sources.push(Arc::new(move |host, emitter, stop| Box::pin(f(host, emitter, stop))));
        self
    }

    pub fn tool_decls(&self) -> Vec<ToolDecl> {
        self.tools.clone()
    }

    pub fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: self.name.to_string(),
            version: self.version.map(str::to_string),
            tools: self.tools.clone(),
            callbacks: self.callbacks.clone(),
            tables: self.tables.clone(),
            models: self.models.clone(),
            config_schema: self.config_schema.clone(),
            has_background_source: self.has_background_source || !self.sources.is_empty(),
        }
    }

    fn base_hello_reply(&self) -> HelloReply {
        HelloReply {
            rpc_version: CORE_PLUGIN_RPC_VERSION,
            name: Some(self.name.to_string()),
            version: self.version.map(str::to_string),
            events: self.callbacks.clone(),
            tools: self.tools.clone(),
            tables: self.tables.clone(),
            models: self.models.clone(),
            has_background_source: self.has_background_source,
            config_schema: self.config_schema.clone(),
            ..HelloReply::default()
        }
    }

    fn register_oop_rpcs(
        &self,
        reg: &mut RpcRegistry,
        shared_tools: Arc<Mutex<Vec<ToolDecl>>>,
    ) -> Result<(), String> {
        let list_tools = shared_tools;
        reg.register_rpc(METHOD_TOOLS_LIST, move |_params: ToolsListParams| {
            let list_tools = list_tools.clone();
            async move {
                Ok(ToolsListResult { tools: lock_or_recover(&list_tools).clone() })
            }
        })?;

        if let Some(h) = self.on_tool_call.clone() {
            reg.register_raw(
                MethodSpec::rpc::<ToolCallParams, ToolCallResult>(METHOD_TOOLS_CALL),
                Arc::new(move |raw, _sink, cancel| {
                    let h = h.clone();
                    Box::pin(async move {
                        let env: ToolCallEnvelope = serde_json::from_value(raw).map_err(|e| {
                            RpcError::new(RpcErrorCode::InvalidParams, format!("decode params: {e}"))
                        })?;
                        let res = h(env, cancel).await?;
                        serde_json::to_value(res).map_err(|e| {
                            RpcError::new(RpcErrorCode::InternalError, format!("encode result: {e}"))
                        })
                    })
                }),
            )?;
        }

        if let Some(h) = self.on_event_handle.clone() {
            reg.register_raw(
                MethodSpec::rpc::<EventParams, EventHandleResult>(METHOD_EVENT_HANDLE),
                Arc::new(move |raw, _sink, _cancel| {
                    let h = h.clone();
                    Box::pin(async move {
                        let env: EventEnvelope = serde_json::from_value(raw).map_err(|e| {
                            RpcError::new(RpcErrorCode::InvalidParams, format!("decode params: {e}"))
                        })?;
                        let (params, trusted) = env.into_parts();
                        let res = h(params, trusted).await?;
                        serde_json::to_value(res).map_err(|e| {
                            RpcError::new(RpcErrorCode::InternalError, format!("encode result: {e}"))
                        })
                    })
                }),
            )?;
        }

        if let Some(h) = self.on_event_observe.clone() {
            reg.register_notify(METHOD_EVENT_OBSERVE, move |params: EventParams| {
                let h = h.clone();
                async move { h(params).await }
            })?;
        }

        for hook in &self.extra_rpcs {
            hook(reg)?;
        }
        Ok(())
    }

    pub fn method_specs(&self) -> Result<Vec<MethodSpec>, String> {
        let mut reg = RpcRegistry::new();
        super::peer::register_plugin_lifecycle(
            &mut reg,
            self.name,
            self.version,
            self.slot.stop.clone(),
            |_, _| Ok(()),
        )?;
        let shared_tools = Arc::new(Mutex::new(self.base_hello_reply().tools));
        self.register_oop_rpcs(&mut reg, shared_tools)?;
        Ok(reg.specs())
    }

    pub async fn serve_stdio(self) -> Result<(), String> {
        self.serve_with_transport(None::<(tokio::io::Empty, tokio::io::Sink)>).await
    }

    pub async fn serve_io<R, W>(self, reader: R, writer: W) -> Result<(), String>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        self.serve_with_transport(Some((reader, writer))).await
    }

    async fn serve_with_transport<R, W>(self, io: Option<(R, W)>) -> Result<(), String>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let slot = self.slot.clone();
        let base_reply = self.base_hello_reply();
        let shared_tools = Arc::new(Mutex::new(base_reply.tools.clone()));
        let on_hello_user = self.on_hello.clone();
        let hello_host = Arc::new(SetOnce::<HostContext>::new());

        let sources = self.sources.clone();
        let src_tasks = if sources.is_empty() {
            None
        } else {
            let slot_s = slot.clone();
            let host_s = hello_host.clone();
            Some(tokio::spawn(async move {
                let host = tokio::select! {
                    biased;
                    _ = slot_s.stop.cancelled() => return,
                    h = host_s.wait() => h.clone(),
                };
                if slot_s.wait().await.is_none() {
                    return;
                }
                let mut set = tokio::task::JoinSet::new();
                for src in sources {
                    let h = host.clone();
                    let em = PluginEmitter(slot_s.clone());
                    let stop = slot_s.stop.clone();
                    set.spawn(async move { src(h, em, stop).await });
                }
                while set.join_next().await.is_some() {}
            }))
        };

        let shared_tools_hello = shared_tools.clone();
        let slot_hello = slot.clone();
        let host_hello = hello_host.clone();
        let on_hello = move |params: HelloParams, reply: &mut HelloReply| -> Result<(), RpcError> {
            *reply = base_reply.clone();
            let host = params.host.clone();
            if let Some(user_fn) = &on_hello_user {
                user_fn(params, reply, &slot_hello)?;
            }
            *lock_or_recover(&shared_tools_hello) = reply.tools.clone();
            let _ = host_hello.set(host);
            Ok(())
        };

        let res = match io {
            None => {
                slot.serve_stdio(self.name, self.version, on_hello, |reg, _| {
                    self.register_oop_rpcs(reg, shared_tools)
                })
                .await
            }
            Some((reader, writer)) => {
                slot.serve_io(self.name, self.version, reader, writer, on_hello, |reg, _| {
                    self.register_oop_rpcs(reg, shared_tools)
                })
                .await
            }
        };

        slot.stop.cancel();
        if let Some(t) = src_tasks {
            let _ = t.await;
        }
        res
    }
}
