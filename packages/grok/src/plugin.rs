//! `core::rpc` v1 handlers and standalone/in-process server (`impromptu-grok`).

use crate::contract::{
    GrokDiscoverArgs, GrokDiscoveredEventPayload, GrokGroupConfig, GrokUsageEventPayload,
    CAPABILITY_EVENTS_EMIT, EVENT_CATALOG_DELTA, EVENT_GROK_DISCOVERED, EVENT_GROK_USAGE,
    EVENT_MODELS_REFRESH, EVENT_STORE_EVENT, GROK_NAME, GROK_PLUGIN_VERSION, META_CATALOG_DELTA,
    MODEL_NAME_GROK, MODEL_PREFIX_COLON, MODEL_PREFIX_SLASH, SCHEME_GROK, TOOL_GROK_DISCOVER,
    TOOL_GROK_DISCOVER_DESC,
};
use crate::discover::discover_grok_models_from_source;
use crate::{
    current_epoch_ms, load_grok_base_config_from_root, load_grok_config_from_path,
    redact_grok_text, resolve_config_path, try_load_config, validate_grok_config,
    DiscoveredGrokModel, GrokConfig, GrokError, GrokModel, GrokSecretSource, GrokUsageEvent,
};
use impromptu_core::agent::models_wire::{
    CatalogDelta, CatalogHealthEvent, CatalogModelEntry, MODELS_REFRESH_EVENT,
};
use impromptu_core::agent::{
    ModelCompleteParams, ModelCompleteResult, ModelErrorKind, ModelReply, ModelRpcError,
    StreamChunk, METHOD_MODEL_COMPLETE,
};
use impromptu_core::lock_or_recover;
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, ConfigReloadParams, ConfigReloadResult, EventHandleResult,
    EventParams, GroupConfigEntry, ModelDecl, PluginBuilder, PluginPeerSlot, StateView,
    ToolCallResult, ToolDecl,
};
use impromptu_core::redact::ScopedSecretEnv;
use impromptu_core::rpc::{schema_for, RpcChunkSink, RpcError, RpcErrorCode};
use impromptu_core::tool::{parse_null_default, DoorClass};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
pub struct GrokRuntime {
    pub cfg: GrokConfig,
    pub config_err: Option<String>,
    pub emit_granted: Arc<AtomicBool>,
    pub(crate) secret_source: GrokSecretSource,
    group_cfg_override: Arc<Mutex<Option<GrokConfig>>>,
}

impl GrokRuntime {
    pub fn from_config_path(explicit_cfg: Option<&Path>) -> Self {
        let cfg_path = resolve_grok_config_path(explicit_cfg);
        match load_grok_config_from_path(cfg_path.as_deref()) {
            Ok(cfg) => Self { cfg, ..Default::default() },
            Err(err) => Self { config_err: Some(redact_grok_text(&err)), ..Default::default() },
        }
    }

    pub fn from_root(root: &serde_json::Map<String, Value>, source: Option<&Path>) -> Self {
        match load_grok_base_config_from_root(root, source) {
            Ok(cfg) => Self { cfg, ..Default::default() },
            Err(err) => Self { config_err: Some(redact_grok_text(&err)), ..Default::default() },
        }
    }

    pub fn from_config(cfg: GrokConfig) -> Self {
        let config_err = validate_grok_config(&cfg)
            .err()
            .map(|e| redact_grok_text(&e.to_string()));
        Self { cfg, config_err, ..Default::default() }
    }

    /// Attaches authoritative `SecretStore` [`ScopedSecretEnv`] bindings (`XAI_API_KEY`).
    pub fn with_scoped_secrets(mut self, scoped_secrets: Vec<ScopedSecretEnv>) -> Self {
        self.secret_source = GrokSecretSource::scoped(scoped_secrets);
        self
    }

    pub(crate) fn with_secret_source(mut self, secret_source: GrokSecretSource) -> Self {
        self.secret_source = secret_source;
        self
    }

    /// Validates a `[plugins.grok]` group config overlay without mutating live state.
    pub fn validate_group_config(&self, raw: &Value) -> Result<Option<GrokConfig>, RpcError> {
        if raw.is_null() {
            if let Some(ref err) = self.config_err {
                return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
            }
            return Ok(None);
        }
        let overlay = GrokGroupConfig::from_group_value(raw)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, redact_grok_text(&e)))?;
        if let Some(ref err) = self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        let mut merged = self.cfg.clone();
        overlay.apply_to(&mut merged);
        validate_grok_config(&merged).map_err(|e| {
            RpcError::new(RpcErrorCode::InvalidParams, redact_grok_text(&e.to_string()))
        })?;
        Ok(Some(merged))
    }

    pub fn commit_group_config(&self, next: Option<GrokConfig>) {
        *lock_or_recover(&self.group_cfg_override) = next;
    }

    pub fn apply_group_config(&self, raw: &Value) -> Result<(), RpcError> {
        let next = self.validate_group_config(raw)?;
        self.commit_group_config(next);
        Ok(())
    }

    /// Returns the effective validated [`GrokConfig`].
    pub fn effective_config(&self) -> Result<GrokConfig, String> {
        if let Some(ov) = lock_or_recover(&self.group_cfg_override).clone() {
            return Ok(ov);
        }
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        Ok(self.cfg.clone())
    }
}

pub fn grok_model_decl() -> ModelDecl {
    ModelDecl {
        name: MODEL_NAME_GROK.into(),
        schemes: vec![SCHEME_GROK.into()],
        models: Vec::new(),
        timeout_ms: None,
    }
}

pub fn grok_discover_tool_decl() -> ToolDecl {
    ToolDecl {
        name: TOOL_GROK_DISCOVER.into(),
        description: TOOL_GROK_DISCOVER_DESC.into(),
        parameters: schema_for::<GrokDiscoverArgs>(),
        timeout_ms: None,
        door: Some(DoorClass::Read.as_str().to_string()),
        ..Default::default()
    }
}

/// Returns `true` when `model_spec` targets `grok` (`grok:*`, `grok/*`, or bare `"grok"`).
pub fn is_grok_model_spec(model_spec: &str) -> bool {
    let trimmed = model_spec.trim();
    if trimmed.eq_ignore_ascii_case(MODEL_NAME_GROK) {
        return true;
    }
    trimmed.get(..MODEL_PREFIX_COLON.len()).is_some_and(|p| {
        p.eq_ignore_ascii_case(MODEL_PREFIX_COLON) || p.eq_ignore_ascii_case(MODEL_PREFIX_SLASH)
    })
}

fn resolve_grok_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    if let Some(p) = opt_trimmed(std::env::var("IMP_CONFIG_PATH").ok().as_deref()) {
        return Some(PathBuf::from(p));
    }
    resolve_config_path(None)
}

/// Converts a [`GrokUsageEvent`] into a normalized [`CatalogDelta`] health event.
pub fn usage_to_catalog_delta(ev: &GrokUsageEvent) -> CatalogDelta {
    let cooldown_until = ev.is_429.then(|| {
        let delay = ev
            .retry_after_ms
            .and_then(|ms| i64::try_from(ms).ok())
            .unwrap_or(60_000);
        ev.ts_ms.saturating_add(delay)
    });
    CatalogDelta {
        provider: MODEL_NAME_GROK.into(),
        discovered_at_ms: ev.ts_ms,
        health_events: vec![CatalogHealthEvent {
            model_id: ev.model_id.clone(),
            bare_model: ev.bare_model.clone(),
            provider: MODEL_NAME_GROK.into(),
            tier: ev.tier.clone(),
            surface: ev.surface.clone(),
            ts_ms: ev.ts_ms,
            http_status: ev.http_status.unwrap_or(0),
            is_429: ev.is_429,
            error: ev.error.clone(),
            cooldown_until,
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// Converts discovered Grok models into a normalized [`CatalogDelta`].
pub fn discovery_catalog_delta(models: &[DiscoveredGrokModel]) -> CatalogDelta {
    CatalogDelta {
        provider: MODEL_NAME_GROK.into(),
        discovered_at_ms: current_epoch_ms(),
        replace_provider_models: true,
        models: models
            .iter()
            .map(|m| CatalogModelEntry {
                id: m.id.clone(),
                bare_id: m.bare_id.clone(),
                display_name: m.display_name.clone(),
                provider: MODEL_NAME_GROK.into(),
                tier: "default".into(),
                surface: SCHEME_GROK.into(),
                available: true,
                status: "live".into(),
                max_tokens: m.context_length.and_then(|v| u64::try_from(v).ok()),
                thinking_supported: m.thinking_supported,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn grok_err_to_rpc(err: &GrokError, reply: Option<ModelReply>) -> RpcError {
    let msg = redact_grok_text(&err.to_string());
    let mut rpc = match err {
        GrokError::InvalidConfig(_)
        | GrokError::InvalidModelSpec(_)
        | GrokError::MissingApiKey { .. }
        | GrokError::InsecureTransport(_) => ModelRpcError::invalid_config(msg),
        GrokError::HttpStatus { status: 429, model, retry_after_ms, .. } => {
            let mut e = ModelRpcError::rate_limited(
                msg,
                retry_after_ms.and_then(|ms| i64::try_from(ms).ok()),
            );
            e.model = Some(model.clone());
            e
        }
        GrokError::HttpStatus { status, model, .. }
            if matches!(*status, 300..=399 | 400 | 401 | 403 | 404 | 422) =>
        {
            let mut e = ModelRpcError::permanent(msg, Some(*status));
            e.model = Some(model.clone());
            e
        }
        GrokError::HttpStatus { status, model, retry_after_ms, .. } => ModelRpcError {
            kind: ModelErrorKind::Transient,
            message: msg,
            http_status: Some(*status),
            retry_after_ms: retry_after_ms.and_then(|ms| i64::try_from(ms).ok()),
            model: Some(model.clone()),
            ..Default::default()
        },
        GrokError::Transport { model, .. } | GrokError::InvalidResponse { model, .. } => {
            ModelRpcError {
                kind: ModelErrorKind::Transient,
                message: msg,
                model: Some(model.clone()),
                ..Default::default()
            }
        }
    };
    rpc.provider = Some(MODEL_NAME_GROK.into());
    rpc.with_reply(reply).into_rpc_error()
}

pub async fn complete_grok_rpc(
    runtime: GrokRuntime,
    req: ModelCompleteParams,
    sink: RpcChunkSink<StreamChunk>,
    cancel: CancellationToken,
    slot: PluginPeerSlot,
) -> Result<ModelCompleteResult, RpcError> {
    let mut cfg = runtime
        .effective_config()
        .map_err(|err| RpcError::new(RpcErrorCode::InvalidParams, err))?;
    cfg.stream = Some(if cfg.stream == Some(false) { false } else { req.stream });
    let default_model = cfg.resolved_default_model();
    let model = GrokModel::new(cfg)
        .map_err(|e| grok_err_to_rpc(&e, None))?
        .with_secret_source(runtime.secret_source.clone());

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

    let trimmed = req.model.trim();
    let target_model = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(MODEL_NAME_GROK) {
        default_model.as_str()
    } else {
        trimmed
    };

    let (outcome, usage_ev) = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            drop(chunk_tx);
            let _ = fwd.await;
            return Err(RpcError::new(RpcErrorCode::Cancelled, "cancelled"));
        }
        res = model.complete_model_with_usage(
            target_model,
            &req.messages,
            &req.tool_specs,
            req.effort,
            &mut on_chunk,
        ) => res,
    };
    drop(chunk_tx);
    let _ = fwd.await;

    match outcome {
        Ok(mut reply) => {
            if let Some(ev) = usage_ev {
                if let Ok(val) = serde_json::to_value(usage_to_catalog_delta(&ev)) {
                    reply.meta.insert(META_CATALOG_DELTA.into(), val);
                }
            }
            Ok(ModelCompleteResult { reply })
        }
        Err(err) => {
            let mut err_reply = None;
            if let Some(ev) = usage_ev {
                let delta = usage_to_catalog_delta(&ev);
                if runtime.emit_granted.load(Ordering::Acquire) {
                    if let Ok(dv) = serde_json::to_value(&delta) {
                        slot.emit(EVENT_CATALOG_DELTA, dv).await;
                    }
                    if let Ok(uv) =
                        serde_json::to_value(GrokUsageEventPayload { event: ev, turn: false })
                    {
                        slot.emit(EVENT_GROK_USAGE, uv).await;
                    }
                }
                if let Ok(val) = serde_json::to_value(&delta) {
                    let mut reply = ModelReply::default();
                    reply.meta.insert(META_CATALOG_DELTA.into(), val);
                    err_reply = Some(reply);
                }
            }
            Err(grok_err_to_rpc(&err, err_reply))
        }
    }
}

async fn emit_discovery_events(
    slot: &PluginPeerSlot,
    endpoint: &str,
    models: &[DiscoveredGrokModel],
    delta: &CatalogDelta,
) {
    if let Ok(dv) = serde_json::to_value(delta) {
        slot.emit(EVENT_CATALOG_DELTA, dv).await;
    }
    if let Ok(ev) = serde_json::to_value(GrokDiscoveredEventPayload {
        endpoint: endpoint.to_string(),
        models: models.to_vec(),
        catalog_delta: Some(delta.clone()),
        turn: false,
    }) {
        slot.emit(EVENT_GROK_DISCOVERED, ev).await;
    }
}

pub async fn discover_grok_rpc(
    runtime: GrokRuntime,
    args: GrokDiscoverArgs,
    slot: PluginPeerSlot,
) -> Result<ToolCallResult, RpcError> {
    let cfg = runtime
        .effective_config()
        .map_err(|err| RpcError::new(RpcErrorCode::InvalidParams, err))?;
    let report = discover_grok_models_from_source(&cfg, &runtime.secret_source)
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::Upstream, redact_grok_text(&e.to_string())))?;
    let write_store = args.write_store.unwrap_or(true);
    let delta = discovery_catalog_delta(&report.models);
    if write_store && runtime.emit_granted.load(Ordering::Acquire) {
        emit_discovery_events(&slot, &report.endpoint, &report.models, &delta).await;
    }
    let val = json!({
        "endpoint": report.endpoint,
        "count": report.models.len(),
        "models": report.models,
        "catalog_delta": delta,
    });
    let body = serde_json::to_string_pretty(&val)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?;
    Ok(ToolCallResult { text: Some(body), ..Default::default() })
}

/// Returns `true` when a `models.refresh` or `store.event` payload asks `grok` to probe its
/// upstream discovery endpoint (rather than carrying an already-fetched `payload`).
pub fn is_grok_refresh_trigger(kind: &str, payload: &Value) -> bool {
    if kind == EVENT_MODELS_REFRESH && payload.get("payload").is_some() {
        return false;
    }
    let eff_kind = payload["kind"].as_str().filter(|s| !s.is_empty()).unwrap_or(kind);
    if eff_kind != EVENT_MODELS_REFRESH {
        return false;
    }
    let target = payload["target"]
        .as_str()
        .or_else(|| payload["payload"]["target"].as_str())
        .unwrap_or("*");
    let specific = target
        .strip_prefix(MODEL_PREFIX_SLASH)
        .or_else(|| target.strip_prefix(MODEL_PREFIX_COLON))
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "*");
    target == "*" || target == MODEL_NAME_GROK || specific.is_some()
}

pub async fn handle_grok_refresh_event(
    runtime: GrokRuntime,
    kind: String,
    payload: Value,
    slot: PluginPeerSlot,
) {
    if !is_grok_refresh_trigger(&kind, &payload) || !runtime.emit_granted.load(Ordering::Acquire) {
        return;
    }
    let Ok(cfg) = runtime.effective_config() else {
        return;
    };
    let Ok(report) = discover_grok_models_from_source(&cfg, &runtime.secret_source).await else {
        return;
    };
    let delta = discovery_catalog_delta(&report.models);
    emit_discovery_events(&slot, &report.endpoint, &report.models, &delta).await;
}

struct GrokOopState {
    grok: GrokRuntime,
    secret_source: GrokSecretSource,
    seeded: bool,
    enabled: bool,
}

impl Default for GrokOopState {
    fn default() -> Self {
        Self {
            grok: GrokRuntime::default(),
            secret_source: GrokSecretSource::AmbientEnv,
            seeded: false,
            enabled: true,
        }
    }
}

fn apply_group_configs(
    g: &mut GrokOopState,
    group_configs: &BTreeMap<String, GroupConfigEntry>,
) -> Result<Vec<String>, RpcError> {
    if !group_configs.is_empty() {
        let next_enabled = group_configs.get(GROK_NAME).map(|c| c.enabled).unwrap_or(true);
        let next_cfg = if next_enabled {
            let raw = group_configs.get(GROK_NAME).map(|c| &c.config).unwrap_or(&Value::Null);
            Some(g.grok.validate_group_config(raw)?)
        } else {
            None
        };
        g.enabled = next_enabled;
        if let Some(cfg) = next_cfg {
            g.grok.commit_group_config(cfg);
        }
    } else if g.enabled {
        g.grok.apply_group_config(&Value::Null)?;
    }
    Ok(if g.enabled { vec![GROK_NAME.to_string()] } else { Vec::new() })
}

fn active_models(g: &GrokOopState) -> Vec<ModelDecl> {
    if g.enabled { vec![grok_model_decl()] } else { Vec::new() }
}

fn active_tools(g: &GrokOopState) -> Vec<ToolDecl> {
    if g.enabled { vec![grok_discover_tool_decl()] } else { Vec::new() }
}

fn active_events(g: &GrokOopState) -> Vec<CallbackDecl> {
    if !g.enabled {
        return Vec::new();
    }
    vec![
        CallbackDecl {
            pattern: MODELS_REFRESH_EVENT.into(),
            mode: CallbackMode::Observe,
            state: StateView::None,
            ..Default::default()
        },
        CallbackDecl {
            pattern: EVENT_STORE_EVENT.into(),
            mode: CallbackMode::Observe,
            state: StateView::None,
            ..Default::default()
        },
    ]
}

fn load_runtime_from_hello(cfg_path: Option<PathBuf>, inline_cfg: &Value) -> Option<GrokRuntime> {
    if let Some(p) = cfg_path.as_deref().filter(|p| p.exists()) {
        return match try_load_config::<Value>(p) {
            Ok(root_val) => match root_val.as_object() {
                Some(root_map) => Some(GrokRuntime::from_root(root_map, Some(p))),
                None => Some(GrokRuntime {
                    config_err: Some(format!("config root in {} must be a table", p.display())),
                    ..Default::default()
                }),
            },
            Err(err) => Some(GrokRuntime {
                config_err: Some(redact_grok_text(&err)),
                ..Default::default()
            }),
        };
    }
    if let Some(obj) = inline_cfg.as_object().filter(|m| !m.is_empty()) {
        let mut root = serde_json::Map::new();
        root.insert(GROK_NAME.into(), Value::Object(obj.clone()));
        return Some(GrokRuntime::from_root(&root, cfg_path.as_deref()));
    }
    if let Some(env_p) = std::env::var("IMP_CONFIG_PATH")
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty() && p.exists())
    {
        return Some(GrokRuntime::from_config_path(Some(&env_p)));
    }
    None
}

pub fn build_grok_plugin() -> PluginBuilder {
    build_grok_plugin_inner(None, GrokSecretSource::AmbientEnv)
}

/// Constructs the `grok` [`PluginBuilder`] with a pre-seeded [`GrokRuntime`].
pub fn build_grok_plugin_with_runtime(runtime: GrokRuntime) -> PluginBuilder {
    let source = runtime.secret_source.clone();
    build_grok_plugin_inner(Some(runtime), source)
}

fn build_grok_plugin_inner(
    seeded: Option<GrokRuntime>,
    secret_source: GrokSecretSource,
) -> PluginBuilder {
    let mut init = GrokOopState {
        secret_source: secret_source.clone(),
        ..Default::default()
    };
    if let Some(rt) = seeded {
        init.grok = rt.with_secret_source(secret_source);
        init.seeded = true;
    } else {
        init.grok = init.grok.with_secret_source(secret_source);
    }
    let state = Arc::new(Mutex::new(init));
    let s_hello = Arc::clone(&state);
    let s_reload = Arc::clone(&state);
    let s_tool = Arc::clone(&state);
    let s_comp = Arc::clone(&state);
    let s_ev_h = Arc::clone(&state);
    let s_ev_o = Arc::clone(&state);
    let slot = PluginPeerSlot::new();
    let slot_tool = slot.clone();
    let slot_comp = slot.clone();
    let slot_ev_h = slot.clone();
    let slot_ev_o = slot.clone();

    PluginBuilder::new(GROK_NAME)
        .version(GROK_PLUGIN_VERSION)
        .with_slot(slot)
        .model(grok_model_decl())
        .on_tool_call(move |env, cancel| {
            let st = Arc::clone(&s_tool);
            let slot_t = slot_tool.clone();
            async move {
                let (enabled, rt) = {
                    let g = lock_or_recover(&st);
                    (g.enabled, g.grok.clone())
                };
                if env.name != TOOL_GROK_DISCOVER || !enabled {
                    return Err(RpcError::new(
                        RpcErrorCode::MethodNotFound,
                        format!("{GROK_NAME}: unknown tool '{}'", env.name),
                    ));
                }
                let args: GrokDiscoverArgs = parse_null_default(env.args).map_err(|e| {
                    RpcError::new(
                        RpcErrorCode::InvalidParams,
                        format!("{TOOL_GROK_DISCOVER}: {e}"),
                    )
                })?;
                if cancel.is_cancelled() {
                    return Err(RpcError::new(RpcErrorCode::Cancelled, "cancelled"));
                }
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        Err(RpcError::new(RpcErrorCode::Cancelled, "cancelled"))
                    }
                    res = discover_grok_rpc(rt, args, slot_t) => res,
                }
            }
        })
        .on_hello(move |hello, reply, _slot| {
            let loaded = load_runtime_from_hello(hello.host.config_path.clone(), &hello.config);
            let mut g = lock_or_recover(&s_hello);
            let emit_granted = hello.granted.iter().any(|cap| cap == CAPABILITY_EVENTS_EMIT);
            if !g.seeded {
                if let Some(rt) = loaded {
                    let source = g.secret_source.clone();
                    g.grok = rt.with_secret_source(source);
                }
            }
            g.grok.emit_granted.store(emit_granted, Ordering::Release);
            let _ = apply_group_configs(&mut g, &hello.group_configs)?;
            reply.models = active_models(&g);
            reply.tools = active_tools(&g);
            reply.events = active_events(&g);
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let st = Arc::clone(&s_reload);
            async move {
                let (active_groups, tools, events) = {
                    let mut g = lock_or_recover(&st);
                    let active = apply_group_configs(&mut g, &params.group_configs)?;
                    (active, active_tools(&g), active_events(&g))
                };
                Ok(ConfigReloadResult { ok: true, active_groups, tools, events })
            }
        })
        .rpc_stream_method(METHOD_MODEL_COMPLETE, move |params: ModelCompleteParams, sink, cancel| {
            let slot_c = slot_comp.clone();
            let (enabled, rt) = {
                let g = lock_or_recover(&s_comp);
                (g.enabled, g.grok.clone())
            };
            async move {
                if !enabled {
                    return Err(ModelRpcError::invalid_config(
                        "model provider group 'grok' is disabled",
                    )
                    .into_rpc_error());
                }
                complete_grok_rpc(rt, params, sink, cancel, slot_c).await
            }
        })
        .on_event_handle(move |ev: EventParams| {
            let st = Arc::clone(&s_ev_h);
            let slot_h = slot_ev_h.clone();
            async move {
                let (enabled, rt) = {
                    let g = lock_or_recover(&st);
                    (g.enabled, g.grok.clone())
                };
                if enabled
                    && matches!(ev.kind.as_str(), MODELS_REFRESH_EVENT | EVENT_STORE_EVENT)
                    && is_grok_refresh_trigger(&ev.kind, &ev.payload)
                {
                    tokio::spawn(handle_grok_refresh_event(rt, ev.kind, ev.payload, slot_h));
                }
                Ok(EventHandleResult::default())
            }
        })
        .on_event_observe(move |ev: EventParams| {
            let st = Arc::clone(&s_ev_o);
            let slot_o = slot_ev_o.clone();
            async move {
                let (enabled, rt) = {
                    let g = lock_or_recover(&st);
                    (g.enabled, g.grok.clone())
                };
                if enabled
                    && matches!(ev.kind.as_str(), MODELS_REFRESH_EVENT | EVENT_STORE_EVENT)
                    && is_grok_refresh_trigger(&ev.kind, &ev.payload)
                {
                    tokio::spawn(handle_grok_refresh_event(rt, ev.kind, ev.payload, slot_o));
                }
                Ok(())
            }
        })
}

pub async fn run_grok_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    build_grok_plugin().serve_io(reader, writer).await
}

/// Serves the `grok` `core::rpc` v1 plugin in-process with authoritative `SecretStore`-resolved
/// [`ScopedSecretEnv`] bindings (`XAI_API_KEY`), matching post-scrub OOP behavior and surviving
/// `plugin/hello` base config loading and `config/reload`.
pub async fn run_grok_plugin_io_with_scoped_secrets<R, W>(
    reader: R,
    writer: W,
    scoped_secrets: Vec<ScopedSecretEnv>,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    build_grok_plugin_inner(None, GrokSecretSource::scoped(scoped_secrets))
        .serve_io(reader, writer)
        .await
}

pub async fn run_grok_plugin_io_with_runtime<R, W>(
    reader: R,
    writer: W,
    runtime: GrokRuntime,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    build_grok_plugin_with_runtime(runtime).serve_io(reader, writer).await
}

pub async fn run_grok_plugin_stdio() -> Result<(), String> {
    build_grok_plugin().serve_stdio().await
}
