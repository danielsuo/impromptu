use super::{decode_params, encode_result};
use crate::rpc::{
    CancelParams, MethodSpec, Response, RpcError, RpcErrorCode, RpcFrame, RpcId,
    RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

type BoxHandlerFuture = Pin<Box<dyn Future<Output = Result<Value, RpcError>> + Send>>;

/// Dynamic handler signature for [`RpcRegistry::register_raw`].
pub type RawRpcHandler = Arc<
    dyn Fn(Value, Option<RawChunkSink>, CancellationToken) -> BoxHandlerFuture + Send + Sync,
>;

/// Server-side streaming chunk emitter validating every chunk against `MethodSpec::chunk_schema`.
#[derive(Clone)]
pub struct RawChunkSink {
    id: RpcId,
    chunk_schema: Value,
    tx_out: mpsc::Sender<RpcFrame>,
}

impl RawChunkSink {
    pub(super) fn new(id: RpcId, chunk_schema: Value, tx_out: mpsc::Sender<RpcFrame>) -> Self {
        Self { id, chunk_schema, tx_out }
    }

    /// Validates `chunk` against `chunk_schema` and enqueues a `done: false` [`Response`].
    pub async fn send(&self, chunk: Value) -> Result<(), RpcError> {
        if let Err(e) = crate::rpc::validate_json_schema(&self.chunk_schema, &chunk) {
            return Err(RpcError::new(
                RpcErrorCode::InvalidResult,
                format!("stream chunk failed schema validation: {e}"),
            ));
        }
        self.tx_out
            .send(RpcFrame::Response(Response::chunk(self.id.clone(), chunk)))
            .await
            .map_err(|_| RpcError::new(RpcErrorCode::Upstream, "rpc writer closed"))
    }
}

/// Typed streaming chunk sink passed to [`RpcRegistry::register_stream`] handlers.
pub struct RpcChunkSink<Chunk> {
    raw: RawChunkSink,
    _marker: PhantomData<fn(Chunk)>,
}

impl<Chunk: Serialize> RpcChunkSink<Chunk> {
    /// Serializes and sends a validated `done: false` chunk to the caller.
    pub async fn send(&self, chunk: Chunk) -> Result<(), RpcError> {
        self.raw.send(encode_result(chunk, "chunk")?).await
    }
}

#[derive(Clone)]
pub(super) struct RegisteredMethod {
    pub(super) spec: MethodSpec,
    pub(super) handler: RawRpcHandler,
}

/// Registry of typed `core::rpc` handlers and [`MethodSpec`] contracts.
#[derive(Clone, Default)]
pub struct RpcRegistry {
    pub(super) methods: BTreeMap<String, RegisteredMethod>,
}

impl RpcRegistry {
    /// Creates an empty [`RpcRegistry`]. Built-in `rpc/methods` and `rpc/cancel` are served
    /// automatically by [`RpcPeer`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a low-level [`RawRpcHandler`] paired with a validated [`MethodSpec`].
    pub fn register_raw(&mut self, spec: MethodSpec, handler: RawRpcHandler) -> Result<(), String> {
        spec.validate()?;
        if spec.method == RPC_METHODS_METHOD || spec.method == RPC_CANCEL_METHOD {
            return Err(format!("method '{}' is reserved by core::rpc", spec.method));
        }
        if self.methods.contains_key(&spec.method) {
            return Err(format!("duplicate RPC method '{}'", spec.method));
        }
        self.methods.insert(spec.method.clone(), RegisteredMethod { spec, handler });
        Ok(())
    }

    /// Registers a typed unary `rpc` handler (`id` required, terminal `done: true` reply).
    pub fn register_rpc<In, Out, F, Fut>(
        &mut self,
        method: impl Into<String>,
        handler: F,
    ) -> Result<(), String>
    where
        In: DeserializeOwned + JsonSchema + Send + 'static,
        Out: Serialize + JsonSchema + Send + 'static,
        F: Fn(In) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Out, RpcError>> + Send + 'static,
    {
        let spec = MethodSpec::rpc::<In, Out>(method);
        let h = Arc::new(handler);
        self.register_raw(
            spec,
            Arc::new(move |params, _sink, _cancel| {
                let h = h.clone();
                Box::pin(async move {
                    let parsed: In = decode_params(params)?;
                    encode_result(h(parsed).await?, "result")
                })
            }),
        )
    }

    /// Registers a typed streaming `rpc` handler (`done: false` chunks followed by `done: true`).
    pub fn register_stream<In, Chunk, Out, F, Fut>(
        &mut self,
        method: impl Into<String>,
        handler: F,
    ) -> Result<(), String>
    where
        In: DeserializeOwned + JsonSchema + Send + 'static,
        Chunk: Serialize + JsonSchema + Send + 'static,
        Out: Serialize + JsonSchema + Send + 'static,
        F: Fn(In, RpcChunkSink<Chunk>, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Out, RpcError>> + Send + 'static,
    {
        let spec = MethodSpec::stream::<In, Chunk, Out>(method);
        let h = Arc::new(handler);
        self.register_raw(
            spec,
            Arc::new(move |params, sink, cancel| {
                let h = h.clone();
                Box::pin(async move {
                    let parsed: In = decode_params(params)?;
                    let raw = sink.ok_or_else(|| {
                        RpcError::new(RpcErrorCode::InternalError, "missing stream chunk sink")
                    })?;
                    let typed_sink = RpcChunkSink { raw, _marker: PhantomData };
                    encode_result(h(parsed, typed_sink, cancel).await?, "result")
                })
            }),
        )
    }

    /// Registers a typed fire-and-forget `notify` handler (`id` omitted, no response).
    pub fn register_notify<In, F, Fut>(
        &mut self,
        method: impl Into<String>,
        handler: F,
    ) -> Result<(), String>
    where
        In: DeserializeOwned + JsonSchema + Send + 'static,
        F: Fn(In) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), RpcError>> + Send + 'static,
    {
        let spec = MethodSpec::notify::<In>(method);
        let h = Arc::new(handler);
        self.register_raw(
            spec,
            Arc::new(move |params, _sink, _cancel| {
                let h = h.clone();
                Box::pin(async move {
                    let parsed: In = decode_params(params)?;
                    h(parsed).await?;
                    Ok(Value::Null)
                })
            }),
        )
    }

    /// Returns all registered [`MethodSpec`] declarations plus built-in `rpc/methods` & `rpc/cancel`.
    pub fn specs(&self) -> Vec<MethodSpec> {
        let mut all: BTreeMap<String, MethodSpec> = self
            .methods
            .iter()
            .map(|(k, v)| (k.clone(), v.spec.clone()))
            .collect();
        all.insert(
            RPC_METHODS_METHOD.into(),
            MethodSpec::rpc::<(), Vec<MethodSpec>>(RPC_METHODS_METHOD),
        );
        all.insert(
            RPC_CANCEL_METHOD.into(),
            MethodSpec::notify::<CancelParams>(RPC_CANCEL_METHOD),
        );
        all.into_values().collect()
    }
}
