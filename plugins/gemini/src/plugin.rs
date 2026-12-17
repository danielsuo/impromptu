//! Standalone non-native [`GeminiRuntime`] speaking `core::rpc`.

use crate::contract::{
    GeminiDiscoveredEventPayload, GeminiPluginConfig, GeminiUsageEventPayload,
    CAPABILITY_EVENTS_EMIT, EVENT_CATALOG_DELTA, EVENT_GEMINI_DISCOVERED, EVENT_GEMINI_USAGE,
    EVENT_MODELS_REFRESH, GEMINI_OBSERVED_EVENTS, META_CATALOG_DELTA, MODEL_NAME_GEMINI,
    MODEL_PREFIX_COLON, MODEL_PREFIX_SLASH, PLUGIN_NAME, PLUGIN_VERSION, SCHEME_GEMINI,
    TOOL_GEMINI_DISCOVER, TOOL_GEMINI_DISCOVER_DESC,
};
use crate::{
    discover_gemini_models, load_gemini_config_from_path, validate_gemini_config, GeminiConfig,
    GeminiDiscoverArgs, GeminiError, GeminiModel, GeminiStoreSink, GeminiUsageEvent,
};
use impromptu_host::config::{opt_trimmed, redact_secrets, resolve_config_path};
use impromptu_host::plugin::{
    CallbackDecl, CallbackMode, CatalogBucketEntry, CatalogDelta, CatalogModelEntry,
    CatalogUsageEvent, EventHandleResult, EventParams, ModelCompleteParams, ModelCompleteResult,
    ModelDecl, ModelErrorKind, ModelRpcError, PluginBuilder, PluginPeerSlot, StateView,
    ToolCallResult, ToolDecl,
};
use impromptu_host::rpc::{RpcChunkSink, RpcError, RpcErrorCode};
use impromptu_core::{lock_or_recover, Func, Output};
use impromptu_host::{FuncToolExt, ModelReply, StreamChunk};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
pub struct GeminiRuntime {
    pub cfg: GeminiConfig,
    pub config_err: Option<String>,
    pub emit_granted: Arc<AtomicBool>,
    pub store_sink: Option<GeminiStoreSink>,
    pub usage_sink: Option<crate::GeminiUsageSink>,
    hello_cfg_override: Arc<Mutex<Option<GeminiConfig>>>,
    last_seq: Arc<AtomicU64>,
}

impl GeminiRuntime {
    pub fn from_config_path(explicit_cfg: Option<&Path>) -> Self {
        let cfg_path = resolve_gemini_config_path(explicit_cfg);
        match load_gemini_config_from_path(cfg_path.as_deref()) {
            Ok(cfg) => Self {
                cfg,
                ..Default::default()
            },
            Err(err) => Self {
                config_err: Some(redact_secrets(&err)),
                ..Default::default()
            },
        }
    }

    pub fn from_config(cfg: GeminiConfig) -> Self {
        let config_err = validate_gemini_config(&cfg)
            .err()
            .map(|e| redact_secrets(&e.to_string()));
        Self {
            cfg,
            config_err,
            ..Default::default()
        }
    }

    pub fn with_store_sink(mut self, sink: GeminiStoreSink) -> Self {
        self.store_sink = Some(sink);
        self
    }

    pub fn with_usage_sink(mut self, sink: crate::GeminiUsageSink) -> Self {
        self.usage_sink = Some(sink);
        self
    }

    /// Validates and applies a `plugin/hello` `params.config` payload, defaulting `Value::Null`
    /// to preserve pre-loaded configuration and failing closed (`-32602`) on invalid inputs.
    pub fn apply_hello_config(&self, raw: &Value) -> Result<(), RpcError> {
        if raw.is_null() {
            *lock_or_recover(&self.hello_cfg_override) = None;
            return Ok(());
        }
        let overlay = GeminiPluginConfig::from_plugin_value(raw)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, redact_secrets(&e)))?;
        let mut merged = self.cfg.clone();
        overlay.apply_to(&mut merged);
        validate_gemini_config(&merged).map_err(|e| {
            RpcError::new(RpcErrorCode::InvalidParams, redact_secrets(&e.to_string()))
        })?;
        *lock_or_recover(&self.hello_cfg_override) = Some(merged);
        Ok(())
    }

    /// Returns the effective runtime [`GeminiConfig`] (`plugin/hello` override if present, else
    /// pre-loaded config or initial load error).
    pub fn effective_config(&self) -> Result<GeminiConfig, String> {
        if let Some(ov) = lock_or_recover(&self.hello_cfg_override).clone() {
            return Ok(ov);
        }
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        Ok(self.cfg.clone())
    }
}

pub fn gemini_model_decl() -> ModelDecl {
    ModelDecl {
        name: MODEL_NAME_GEMINI.into(),
        schemes: vec![SCHEME_GEMINI.into()],
        models: Vec::new(),
        timeout_ms: None,
    }
}

pub fn gemini_discover_tool_decl() -> ToolDecl {
    ToolDecl {
        name: TOOL_GEMINI_DISCOVER.into(),
        description: TOOL_GEMINI_DISCOVER_DESC.into(),
        parameters: impromptu_host::schema_for::<GeminiDiscoverArgs>(),
        timeout_ms: None,
        door: Some(impromptu_host::DoorClass::Read),
        ..Default::default()
    }
}

pub fn resolve_gemini_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    if let Some(p) = opt_trimmed(std::env::var("IMP_CONFIG_PATH").ok().as_deref()) {
        return Some(PathBuf::from(p));
    }
    resolve_config_path(None)
}

fn usage_to_catalog_delta(ev: &GeminiUsageEvent) -> CatalogDelta {
    let cooldown_until = ev.is_429.then(|| {
        ev.quota
            .as_ref()
            .and_then(|q| q.reset_time_ms)
            .unwrap_or(ev.ts_ms + 60_000)
    });
    CatalogDelta {
        provider: MODEL_NAME_GEMINI.into(),
        discovered_at_ms: ev.ts_ms,
        usage_events: vec![CatalogUsageEvent {
            model_id: ev.model_id.clone(),
            bare_model: ev.bare_model.clone(),
            provider: MODEL_NAME_GEMINI.into(),
            tier: ev.tier.clone(),
            surface: ev.surface.clone(),
            ts_ms: ev.ts_ms,
            http_status: ev.http_status,
            is_429: ev.is_429,
            tokens_in: ev.usage.tokens_in as i64,
            tokens_cached: ev.usage.tokens_cached as i64,
            tokens_out: ev.usage.tokens_out as i64,
            error: ev.error.clone(),
            cooldown_until,
            quota: ev.quota.as_ref().map(|q| CatalogBucketEntry {
                bucket_key: q.bucket_key.clone(),
                provider: MODEL_NAME_GEMINI.into(),
                surface: q.surface.clone(),
                rollup_group: None,
                bucket_id: q.bucket_id.clone(),
                display_name: format!("{MODEL_NAME_GEMINI} ({})", q.bucket_id),
                sharing_scope: Some("isolated".into()),
                capacity: q.capacity,
                capacity_unit: q.capacity_unit.clone(),
                window: "1m".into(),
                no_limit: false,
                remaining_fraction: q.remaining_fraction,
                remaining_units_est: q.remaining_units_est,
                reset_time_ms: q.reset_time_ms,
                meta: Value::Null,
            }),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn gemini_err_to_rpc(err: &GeminiError, reply: Option<ModelReply>) -> RpcError {
    let msg = redact_secrets(&err.to_string());
    let mut rpc = match err {
        GeminiError::InvalidConfig(_)
        | GeminiError::InvalidModelSpec(_)
        | GeminiError::MissingApiKey { .. }
        | GeminiError::InsecureTransport(_) => ModelRpcError::invalid_config(msg),
        GeminiError::HttpStatus {
            status: 429,
            model,
            retry_after_ms,
            ..
        } => {
            let mut e = ModelRpcError::rate_limited(msg, retry_after_ms.map(|ms| ms as i64));
            e.model = Some(model.clone());
            e
        }
        GeminiError::HttpStatus { status, model, .. }
            if matches!(*status, 400 | 401 | 403 | 404) =>
        {
            let mut e = ModelRpcError::permanent(msg, Some(*status));
            e.model = Some(model.clone());
            e
        }
        GeminiError::HttpStatus {
            status,
            model,
            retry_after_ms,
            ..
        } => ModelRpcError {
            kind: ModelErrorKind::Transient,
            message: msg,
            http_status: Some(*status),
            retry_after_ms: retry_after_ms.map(|ms| ms as i64),
            model: Some(model.clone()),
            ..Default::default()
        },
        GeminiError::Transport { model, .. }
        | GeminiError::InvalidFunctionCall { model, .. }
        | GeminiError::InvalidResponse { model, .. } => ModelRpcError {
            kind: ModelErrorKind::Transient,
            message: msg,
            model: Some(model.clone()),
            ..Default::default()
        },
    };
    rpc.provider = Some(MODEL_NAME_GEMINI.into());
    rpc.with_reply(reply).into_rpc_error()
}

async fn run_model_complete(
    runtime: GeminiRuntime,
    req: ModelCompleteParams,
    sink: RpcChunkSink<StreamChunk>,
    cancel: CancellationToken,
    slot: PluginPeerSlot,
) -> Result<ModelCompleteResult, RpcError> {
    let mut cfg = runtime
        .effective_config()
        .map_err(|err| RpcError::new(RpcErrorCode::InvalidParams, err))?;
    cfg.stream = Some(if cfg.stream == Some(false) {
        false
    } else {
        req.stream
    });
    let captured = Arc::new(Mutex::new(None::<GeminiUsageEvent>));
    let cap_c = Arc::clone(&captured);
    let extra_sink = runtime.usage_sink.clone();
    let base_model = GeminiModel::new(cfg)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, redact_secrets(&e.to_string())))?
        .with_usage_sink(Arc::new(move |ev| {
            *lock_or_recover(&cap_c) = Some(ev.clone());
            let extra = extra_sink.clone();
            Box::pin(async move {
                if let Some(s) = extra {
                    s(ev).await?;
                }
                Ok(())
            })
        }));

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel::<StreamChunk>();
    let fwd = tokio::spawn(async move {
        while let Some(c) = chunk_rx.recv().await {
            if sink.send(c).await.is_err() {
                break;
            }
        }
    });
    let mut on_chunk = |chunk: StreamChunk| {
        let _ = chunk_tx.send(chunk);
    };

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            drop(chunk_tx);
            let _ = fwd.await;
            return Err(RpcError::new(RpcErrorCode::Cancelled, "cancelled"));
        }
        res = base_model.complete_model(&req.model, &req.messages, &req.tool_specs, &mut on_chunk) => res,
    };
    drop(chunk_tx);
    let _ = fwd.await;

    match outcome {
        Ok(mut reply) => {
            if let Some(ev) = lock_or_recover(&captured).take() {
                if let Ok(val) = serde_json::to_value(usage_to_catalog_delta(&ev)) {
                    reply.meta.insert(META_CATALOG_DELTA.into(), val);
                }
            }
            Ok(ModelCompleteResult { reply })
        }
        Err(err) => {
            let mut err_reply = None;
            let ev_opt = lock_or_recover(&captured).take();
            if let Some(ev) = ev_opt {
                let delta = usage_to_catalog_delta(&ev);
                if runtime.emit_granted.load(Ordering::Acquire) {
                    if let Ok(dv) = serde_json::to_value(&delta) {
                        slot.emit(EVENT_CATALOG_DELTA, dv).await;
                    }
                    if let Ok(uv) = serde_json::to_value(GeminiUsageEventPayload {
                        event: ev,
                        turn: false,
                    }) {
                        slot.emit(EVENT_GEMINI_USAGE, uv).await;
                    }
                }
                if let Ok(val) = serde_json::to_value(&delta) {
                    let mut reply = ModelReply::default();
                    reply.meta.insert(META_CATALOG_DELTA.into(), val);
                    err_reply = Some(reply);
                }
            }
            Err(gemini_err_to_rpc(&err, err_reply))
        }
    }
}

async fn run_discover_tool_typed(
    runtime: GeminiRuntime,
    args: GeminiDiscoverArgs,
    slot: PluginPeerSlot,
) -> Result<ToolCallResult, RpcError> {
    let cfg = runtime
        .effective_config()
        .map_err(|err| RpcError::new(RpcErrorCode::InvalidParams, err))?;

    let report = discover_gemini_models(&cfg)
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::Upstream, redact_secrets(&e.to_string())))?;
    let write_store = args.write_store.unwrap_or(true);
    let persisted = if write_store {
        runtime
            .store_sink
            .as_ref()
            .map(|f| f(&report.models))
            .transpose()
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
    } else {
        None
    };
    let delta = CatalogDelta {
        provider: MODEL_NAME_GEMINI.into(),
        discovered_at_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64),
        replace_provider_models: true,
        models: report
            .models
            .iter()
            .map(|m| CatalogModelEntry {
                id: m.id.clone(),
                bare_id: m.bare_id.clone(),
                display_name: m.display_name.clone(),
                provider: MODEL_NAME_GEMINI.into(),
                tier: "default".into(),
                surface: SCHEME_GEMINI.into(),
                available: true,
                status: "live".into(),
                max_tokens: m.input_token_limit.and_then(|v| u64::try_from(v).ok()),
                max_output_tokens: m.output_token_limit.and_then(|v| u64::try_from(v).ok()),
                thinking_supported: Some(m.thinking_supported),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    if write_store && runtime.emit_granted.load(Ordering::Acquire) {
        if let Ok(dv) = serde_json::to_value(&delta) {
            slot.emit(EVENT_CATALOG_DELTA, dv).await;
        }
        if let Ok(ev) = serde_json::to_value(GeminiDiscoveredEventPayload {
            endpoint: report.endpoint.clone(),
            models: report.models.clone(),
            catalog_delta: Some(delta.clone()),
            turn: false,
        }) {
            slot.emit(EVENT_GEMINI_DISCOVERED, ev).await;
        }
    }
    let val = json!({
        "endpoint": report.endpoint,
        "count": report.models.len(),
        "persisted": persisted,
        "models": report.models,
        "catalog_delta": delta,
    });
    let body = serde_json::to_string_pretty(&val)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?;
    Ok(ToolCallResult {
        text: Some(body),
        ..Default::default()
    })
}

async fn run_model_event(
    runtime: GeminiRuntime,
    kind: String,
    payload: Value,
    slot: PluginPeerSlot,
) {
    let Ok(cfg) = runtime.effective_config() else {
        return;
    };
    if let Some(n) = payload["seq"].as_u64() {
        if n == 0 || runtime.last_seq.fetch_max(n, Ordering::AcqRel) >= n {
            return;
        }
    }
    let eff_kind = payload["kind"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(&kind);
    let target = payload["target"].as_str().unwrap_or("*");
    let specific = target
        .strip_prefix(MODEL_PREFIX_SLASH)
        .or_else(|| target.strip_prefix(MODEL_PREFIX_COLON))
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "*");
    let matches_gemini = target == "*" || target == MODEL_NAME_GEMINI || specific.is_some();
    if !matches_gemini || eff_kind != EVENT_MODELS_REFRESH {
        return;
    }
    if let Ok(report) = discover_gemini_models(&cfg).await {
        if let Some(sink) = &runtime.store_sink {
            let _ = sink(&report.models);
        }
        if runtime.emit_granted.load(Ordering::Acquire) {
            if let Ok(ev) = serde_json::to_value(GeminiDiscoveredEventPayload {
                endpoint: report.endpoint,
                models: report.models,
                catalog_delta: None,
                turn: false,
            }) {
                slot.emit(EVENT_GEMINI_DISCOVERED, ev).await;
            }
        }
    }
}

pub fn plugin_builder(runtime: GeminiRuntime) -> PluginBuilder {
    let slot = PluginPeerSlot::new();
    let rt_hello = runtime.clone();
    let rt_mc = runtime.clone();
    let slot_mc = slot.clone();
    let rt_tc = runtime.clone();
    let slot_tc = slot.clone();
    let rt_ev = runtime.clone();
    let slot_ev = slot.clone();
    let rt_obs = runtime;
    let slot_obs = slot.clone();

    let obs_cb = |pattern: &str| CallbackDecl {
        pattern: pattern.into(),
        mode: CallbackMode::Observe,
        state: StateView::None,
        ..CallbackDecl::default()
    };

    let discover_func = Func::tool_typed_null_safe_with_door::<GeminiDiscoverArgs, _, _>(
        TOOL_GEMINI_DISCOVER,
        TOOL_GEMINI_DISCOVER_DESC,
        impromptu_host::DoorClass::Read,
        move |args: GeminiDiscoverArgs, _| {
            let rt = rt_tc.clone();
            let slot = slot_tc.clone();
            async move {
                let res = run_discover_tool_typed(rt, args, slot)
                    .await
                    .map_err(|e| e.message)?;
                use impromptu_host::OutputTurnExt;
                let out = match res.text {
                    Some(t) => Output::text(t),
                    None => Output::default(),
                };
                Ok(out.with_parts(res.parts))
            }
        },
    );

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config::<GeminiPluginConfig>()
        .with_slot(slot)
        .model(gemini_model_decl())
        .tool_func(discover_func)
        .callbacks(GEMINI_OBSERVED_EVENTS.iter().copied().map(obs_cb))
        .on_hello(move |p, _reply, _| {
            rt_hello.apply_hello_config(&p.config)?;
            rt_hello.emit_granted.store(
                p.granted.iter().any(|g| g == CAPABILITY_EVENTS_EMIT),
                Ordering::Release,
            );
            Ok(())
        })
        .on_model_complete(move |req: ModelCompleteParams, sink, cancel| {
            run_model_complete(rt_mc.clone(), req, sink, cancel, slot_mc.clone())
        })
        .on_event_handle(move |ev: EventParams| {
            let (rt, slot) = (rt_ev.clone(), slot_ev.clone());
            async move {
                tokio::spawn(run_model_event(rt, ev.kind, ev.payload, slot));
                Ok(EventHandleResult::default())
            }
        })
        .on_event_observe(move |ev: EventParams| {
            let (rt, slot) = (rt_obs.clone(), slot_obs.clone());
            async move {
                tokio::spawn(run_model_event(rt, ev.kind, ev.payload, slot));
                Ok(())
            }
        })
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W, runtime: GeminiRuntime) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder(runtime).serve_io(reader, writer).await
}

pub async fn run_stdio_plugin(explicit_cfg: Option<&Path>) -> Result<(), String> {
    let cfg_path = resolve_gemini_config_path(explicit_cfg);
    let runtime = GeminiRuntime::from_config_path(cfg_path.as_deref());
    run_plugin_io(tokio::io::stdin(), tokio::io::stdout(), runtime).await
}
