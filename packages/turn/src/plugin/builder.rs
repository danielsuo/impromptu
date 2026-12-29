//! Concrete OOP [`PluginBuilder`] driving `core::rpc` (`PluginPeerSlot`) servers from a single
//! typed declaration.

use super::protocol::{CallbackDecl, EmitMsg, ModelDecl, TableDecl, ToolDecl};
use super::rpc::{
    ConfigReloadParams, ConfigReloadResult, EventHandleResult, EventParams, HelloParams,
    HelloReply, HostContext, ModelCompleteParams, ModelCompleteResult, PluginPeerSlot,
    ToolCallParams, ToolCallResult, ToolsListParams, ToolsListResult, CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD, METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE, METHOD_MODEL_COMPLETE,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use super::runtime::{EventEnvelope, ToolCallEnvelope};
use impromptu_core::rpc::{MethodSpec, RpcChunkSink, RpcError, RpcErrorCode, RpcRegistry};
use crate::{
    Context, ContextTurnExt, DoorClass, Event, Func, FuncToolExt, Input, Output, OutputTurnExt,
    StateFn, StreamChunk,
};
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
type EventObserveHook = Arc<
    dyn Fn(EventParams, BTreeMap<String, Value>) -> BoxFut<Result<(), RpcError>> + Send + Sync,
>;
type ModelCompleteHook = Arc<
    dyn Fn(
            ModelCompleteParams,
            RpcChunkSink<StreamChunk>,
            CancellationToken,
        ) -> BoxFut<Result<ModelCompleteResult, RpcError>>
        + Send
        + Sync,
>;
type DynamicToolResolver = Arc<dyn Fn(&str) -> Option<Func> + Send + Sync>;
type RpcRegHook = Arc<dyn Fn(&mut RpcRegistry) -> Result<(), String> + Send + Sync>;
type SourceHook =
    Arc<dyn Fn(HostContext, PluginEmitter, CancellationToken) -> BoxFut<()> + Send + Sync>;

/// Static capability metadata exported by [`PluginBuilder`] for `HelloReply` and
/// `imp plugin check / sync-manifest`.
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
pub struct PluginEmitter(PluginPeerSlot);

impl PluginEmitter {
    pub async fn emit(&self, msg: EmitMsg) -> Result<(), String> {
        if let Some(peer) = self.0.wait().await {
            super::rpc::emit_event_msg(peer, msg).await;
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

    pub async fn call_host(&self, method: &str, params: Value) -> Result<Value, String> {
        let peer = self
            .0
            .wait()
            .await
            .ok_or_else(|| format!("plugin RPC peer closed before calling '{method}'"))?;
        peer.call(
            method,
            params,
            Some(std::time::Duration::from_secs(30)),
            None,
        )
        .await
        .map_err(|e| e.message)
    }

    pub async fn notify_host(&self, method: &str, params: Value) -> Result<(), String> {
        let peer = self
            .0
            .wait()
            .await
            .ok_or_else(|| format!("plugin RPC peer closed before notifying '{method}'"))?;
        peer.notify(method, params).await.map_err(|e| e.to_string())
    }
}

fn decode_event_envelope(raw: Value) -> Result<(EventParams, BTreeMap<String, Value>), RpcError> {
    let env: EventEnvelope = serde_json::from_value(raw)
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, format!("decode params: {e}")))?;
    Ok(env.into_parts())
}

async fn invoke_event_observe(hook: &EventObserveHook, raw: Value) -> Result<Value, RpcError> {
    let (params, trusted) = decode_event_envelope(raw)?;
    hook(params, trusted).await?;
    Ok(Value::Null)
}

/// Extracts a [`ToolDecl`] from a [`Func`] (`name`, `description`, `parameters`, `door`, `ui_renderer`).
pub use impromptu_core::tool::tool_decl_from_func;

/// Out-of-process `core::rpc` plugin builder driving [`Self::serve_stdio`] / [`Self::serve_io`]
/// from a single typed declaration of tools, callbacks, background sources, tables, models, and
/// config schema.
#[derive(Clone)]
pub struct PluginBuilder {
    name: &'static str,
    version: Option<&'static str>,
    slot: PluginPeerSlot,
    tools: Vec<(ToolDecl, Option<Func>)>,
    dynamic_tools: Option<DynamicToolResolver>,
    callbacks: Vec<CallbackDecl>,
    tables: Vec<TableDecl>,
    models: Vec<ModelDecl>,
    config_schema: Option<Value>,
    has_background_source: bool,
    on_hello: Option<HelloHook>,
    on_event_handle: Option<EventHandleHook>,
    on_event_observe: Option<EventObserveHook>,
    on_model_complete: Option<ModelCompleteHook>,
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
            dynamic_tools: None,
            callbacks: Vec::new(),
            tables: Vec::new(),
            models: Vec::new(),
            config_schema: None,
            has_background_source: false,
            on_hello: None,
            on_event_handle: None,
            on_event_observe: None,
            on_model_complete: None,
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
        self.config_schema = Some(crate::schema_for::<C>());
        self
    }

    pub fn has_background_source(mut self, flag: bool) -> Self {
        self.has_background_source = flag;
        self
    }

    pub fn tool_func(self, func: Func) -> Self {
        self.tool_func_with_timeout(func, None)
    }

    pub fn tool_func_with_timeout(mut self, func: Func, timeout_ms: Option<u64>) -> Self {
        let decl = tool_decl_from_func(&func, timeout_ms);
        self.tools.push((decl, Some(func)));
        self
    }

    pub fn tool_funcs(mut self, funcs: impl IntoIterator<Item = Func>) -> Self {
        for f in funcs {
            let decl = tool_decl_from_func(&f, None);
            self.tools.push((decl, Some(f)));
        }
        self
    }

    pub fn tool_typed<A, F, Fut>(self, name: &str, desc: &str, door: DoorClass, f: F) -> Self
    where
        A: JsonSchema + DeserializeOwned + Send + 'static,
        F: Fn(A, Input) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Output, String>> + Send + 'static,
    {
        self.tool_func(Func::tool_typed_with_door(name, desc, door, f))
    }

    pub fn tool_decl(mut self, decl: ToolDecl) -> Self {
        self.tools.push((decl, None));
        self
    }

    pub fn dynamic_tool_resolver<F>(mut self, resolver: F) -> Self
    where
        F: Fn(&str) -> Option<Func> + Send + Sync + 'static,
    {
        self.dynamic_tools = Some(Arc::new(resolver));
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

    /// Registers a blocking `event/handle` hook that also receives the host-owned, allowlisted
    /// per-call `trusted` map forwarded outside `EventParams::payload`.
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
        self.on_event_observe = Some(Arc::new(move |p, _trusted| Box::pin(f(p))));
        self
    }

    /// Registers a fire-and-forget `event/observe` hook that also receives the host-owned,
    /// allowlisted per-call `trusted` map forwarded outside `EventParams::payload`.
    pub fn on_event_observe_with_trusted<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(EventParams, BTreeMap<String, Value>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), RpcError>> + Send + 'static,
    {
        self.on_event_observe = Some(Arc::new(move |p, trusted| Box::pin(f(p, trusted))));
        self
    }

    pub fn on_model_complete<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(ModelCompleteParams, RpcChunkSink<StreamChunk>, CancellationToken) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = Result<ModelCompleteResult, RpcError>> + Send + 'static,
    {
        self.on_model_complete = Some(Arc::new(move |p, sink, cancel| {
            Box::pin(f(p, sink, cancel))
        }));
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

    pub fn source<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(HostContext, PluginEmitter, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.sources.push(Arc::new(move |host, emitter, stop| {
            Box::pin(f(host, emitter, stop))
        }));
        self
    }

    pub fn tool_decls(&self) -> Vec<ToolDecl> {
        self.tools.iter().map(|(d, _)| d.clone()).collect()
    }

    pub fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: self.name.to_string(),
            version: self.version.map(str::to_string),
            tools: self.tool_decls(),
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
            tools: self.tool_decls(),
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
        tool_map: Arc<BTreeMap<String, Func>>,
    ) -> Result<(), String> {
        let list_tools = shared_tools.clone();
        reg.register_rpc(METHOD_TOOLS_LIST, move |_params: ToolsListParams| {
            let list_tools = list_tools.clone();
            async move {
                let tools = crate::lock_or_recover(&list_tools).clone();
                Ok(ToolsListResult { tools })
            }
        })?;

        if !tool_map.is_empty() || self.dynamic_tools.is_some() {
            let dyn_tools = self.dynamic_tools.clone();
            let plugin_name = self.name;
            let slot_tool = self.slot.clone();
            reg.register_raw(
                MethodSpec::rpc::<ToolCallParams, ToolCallResult>(METHOD_TOOLS_CALL),
                Arc::new(move |raw, _sink, cancel| {
                    let tool_map = tool_map.clone();
                    let dyn_tools = dyn_tools.clone();
                    let slot_tool = slot_tool.clone();
                    Box::pin(async move {
                        let params: ToolCallEnvelope = serde_json::from_value(raw).map_err(|e| {
                            RpcError::new(
                                RpcErrorCode::InvalidParams,
                                format!("decode params: {e}"),
                            )
                        })?;
                        let func = tool_map
                            .get(&params.name)
                            .cloned()
                            .or_else(|| dyn_tools.as_ref().and_then(|r| r(&params.name)));
                        let Some(func) = func else {
                            return Err(RpcError::new(
                                RpcErrorCode::MethodNotFound,
                                format!("{plugin_name}: unknown tool '{}'", params.name),
                            ));
                        };
                        let mut inp = Input::new(
                            params.name,
                            Event::new("tool.call", params.args),
                            params.turn,
                        );
                        if !params.trusted.is_empty() {
                            let mut ctx = Context::default();
                            ctx.cancel = cancel;
                            ctx.set_trusted_map(Arc::new(params.trusted));
                            inp = inp.with_ctx(Arc::new(ctx));
                        }
                        let state_fn: StateFn = Arc::new(move |key: String| {
                            let slot_tool = slot_tool.clone();
                            Box::pin(async move {
                                slot_tool.state_get(key).await.map_err(|e| e.message)
                            })
                        });
                        let out = func
                            .invoke(inp, Some(state_fn))
                            .await
                            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                        let parts = out.parts();
                        let text = match &out.value {
                            Value::Null => None,
                            Value::String(s) => Some(s.clone()),
                            other => Some(other.to_string()),
                        };
                        let res = ToolCallResult { text, parts, state_patch: out.state_patch };
                        serde_json::to_value(res).map_err(|e| {
                            RpcError::new(
                                RpcErrorCode::InternalError,
                                format!("encode result: {e}"),
                            )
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
                        let (params, trusted) = decode_event_envelope(raw)?;
                        let res = h(params, trusted).await?;
                        serde_json::to_value(res).map_err(|e| {
                            RpcError::new(
                                RpcErrorCode::InternalError,
                                format!("encode result: {e}"),
                            )
                        })
                    })
                }),
            )?;
        }
        if let Some(h) = self.on_event_observe.clone() {
            reg.register_raw(
                MethodSpec::notify::<EventParams>(METHOD_EVENT_OBSERVE),
                Arc::new(move |raw, _sink, _cancel| {
                    let h = h.clone();
                    Box::pin(async move { invoke_event_observe(&h, raw).await })
                }),
            )?;
        }
        if let Some(h) = self.on_model_complete.clone() {
            reg.register_stream(
                METHOD_MODEL_COMPLETE,
                move |params: ModelCompleteParams, sink, cancel| {
                    let h = h.clone();
                    async move { h(params, sink, cancel).await }
                },
            )?;
        }
        for hook in &self.extra_rpcs {
            hook(reg)?;
        }
        Ok(())
    }

    pub fn method_specs(&self) -> Result<Vec<MethodSpec>, String> {
        let mut reg = RpcRegistry::new();
        super::rpc::register_plugin_lifecycle(
            &mut reg,
            self.name,
            self.version,
            self.slot.stop.clone(),
            |_, _| Ok(()),
        )?;
        let shared_tools = Arc::new(Mutex::new(self.base_hello_reply().tools));
        let mut tool_map = BTreeMap::new();
        for (decl, func) in &self.tools {
            if let Some(f) = func {
                tool_map.insert(decl.name.clone(), f.clone());
            }
        }
        self.register_oop_rpcs(&mut reg, shared_tools, Arc::new(tool_map))?;
        Ok(reg.specs())
    }

    pub async fn serve_stdio(self) -> Result<(), String> {
        self.serve_with_transport(None::<(tokio::io::Empty, tokio::io::Sink)>)
            .await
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
        let plugin_name = self.name;
        let plugin_version = self.version;
        let base_reply = self.base_hello_reply();
        let shared_tools = Arc::new(Mutex::new(base_reply.tools.clone()));
        let mut tool_map = BTreeMap::new();
        for (decl, func) in &self.tools {
            if let Some(f) = func {
                tool_map.insert(decl.name.clone(), f.clone());
            }
        }
        let tool_map = Arc::new(tool_map);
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
            *crate::lock_or_recover(&shared_tools_hello) = reply.tools.clone();
            let _ = host_hello.set(host);
            Ok(())
        };

        let res = match io {
            None => {
                slot.serve_stdio(plugin_name, plugin_version, on_hello, |reg, _| {
                    self.register_oop_rpcs(reg, shared_tools, tool_map)
                })
                .await
            }
            Some((reader, writer)) => {
                slot.serve_io(
                    plugin_name,
                    plugin_version,
                    reader,
                    writer,
                    on_hello,
                    |reg, _| self.register_oop_rpcs(reg, shared_tools, tool_map),
                )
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn invoke_event_observe_rejects_malformed_envelope_with_invalid_params() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cb = Arc::clone(&calls);
        let hook: EventObserveHook = Arc::new(move |_params, _trusted| {
            calls_cb.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        });
        for bad_trusted in [json!("bad"), json!([]), json!(123), json!(null)] {
            let raw = json!({"kind": "step.done", "turn": 1, "payload": {}, "trusted": bad_trusted});
            let err = invoke_event_observe(&hook, raw)
                .await
                .expect_err("malformed EventEnvelope must fail");
            assert_eq!(err.error_code(), Some(RpcErrorCode::InvalidParams));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
