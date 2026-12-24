//! `core::rpc` handlers for the `gemini` capability group inside `plugins/models`.

use super::contract::{
    GeminiDiscoveredEventPayload, GeminiGroupConfig, GeminiUsageEventPayload, EVENT_CATALOG_DELTA,
    EVENT_GEMINI_DISCOVERED, EVENT_GEMINI_USAGE, EVENT_MODELS_REFRESH, META_CATALOG_DELTA,
    MODEL_NAME_GEMINI, MODEL_PREFIX_COLON, MODEL_PREFIX_SLASH, SCHEME_GEMINI, TOOL_GEMINI_DISCOVER,
    TOOL_GEMINI_DISCOVER_DESC,
};
use super::discover::discover_gemini_models_from_source;
use super::{
    load_gemini_base_config_from_root, load_gemini_config_from_path, resolve_api_key_from_source,
    validate_gemini_config, GeminiConfig, GeminiDiscoverArgs, GeminiError, GeminiModel,
    GeminiSecretSource, GeminiStoreSink, GeminiUsageEvent, GeminiUsageSink,
};
use impromptu_core::child::ScopedSecretEnv;
use impromptu_models::catalog::{apply_catalog_delta, emit_quota_updated};
use impromptu_models::wire::{
    CatalogDelta, CatalogHealthEvent, CatalogModelEntry, QuotaConstraint, QuotaPoolKind,
    QuotaProfile, RateAxisLimit, RateLimitSource, SharingScope, DEFAULT_QUOTA_STALE_AFTER_MS,
    QUOTA_EVENT_TARGET, QUOTA_REFRESH_FAILED_EVENT, QUOTA_REFRESH_STARTED_EVENT,
};
use impromptu_core::config::{opt_trimmed, resolve_config_path};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{ModelDecl, PluginPeerSlot, ToolDecl};
use impromptu_core::redact::redact_secrets;
use impromptu_core::rpc::{RpcChunkSink, RpcError, RpcErrorCode};
use impromptu_store::{Caller, Store};
use impromptu_turn::plugin::{
    ModelCompleteParams, ModelCompleteResult, ModelErrorKind, ModelRpcError, ToolCallResult,
};
use impromptu_turn::{ModelReply, StreamChunk};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
pub struct GeminiRuntime {
    pub cfg: GeminiConfig,
    pub config_err: Option<String>,
    pub emit_granted: Arc<AtomicBool>,
    pub store_sink: Option<GeminiStoreSink>,
    pub usage_sink: Option<GeminiUsageSink>,
    pub(crate) secret_source: GeminiSecretSource,
    group_cfg_override: Arc<Mutex<Option<GeminiConfig>>>,
    last_seq: Arc<AtomicU64>,
}

impl GeminiRuntime {
    pub fn from_config_path(explicit_cfg: Option<&Path>) -> Self {
        let cfg_path = resolve_gemini_config_path(explicit_cfg);
        match load_gemini_config_from_path(cfg_path.as_deref()) {
            Ok(cfg) => Self { cfg, ..Default::default() },
            Err(err) => Self { config_err: Some(redact_secrets(&err)), ..Default::default() },
        }
    }

    pub fn from_root(root: &serde_json::Map<String, Value>, source: Option<&Path>) -> Self {
        match load_gemini_base_config_from_root(root, source) {
            Ok(cfg) => Self { cfg, ..Default::default() },
            Err(err) => Self { config_err: Some(redact_secrets(&err)), ..Default::default() },
        }
    }

    pub fn from_config(cfg: GeminiConfig) -> Self {
        let config_err = validate_gemini_config(&cfg).err().map(|e| redact_secrets(&e.to_string()));
        Self { cfg, config_err, ..Default::default() }
    }

    pub fn with_store_sink(mut self, sink: GeminiStoreSink) -> Self {
        self.store_sink = Some(sink);
        self
    }

    pub fn with_usage_sink(mut self, sink: GeminiUsageSink) -> Self {
        self.usage_sink = Some(sink);
        self
    }

    /// Attaches authoritative `SecretStore` [`ScopedSecretEnv`] bindings (`GEMINI_API_KEY`),
    /// resolving API keys exclusively from `scoped_secrets` across completions, discovery, and
    /// `models.refresh` runs when `cfg.api_key` is unset.
    pub fn with_scoped_secrets(mut self, scoped_secrets: Vec<ScopedSecretEnv>) -> Self {
        self.secret_source = GeminiSecretSource::scoped(scoped_secrets);
        self
    }

    pub(crate) fn with_secret_source(mut self, secret_source: GeminiSecretSource) -> Self {
        self.secret_source = secret_source;
        self
    }

    /// Validates a `gemini` group config overlay without mutating live state so multi-group
    /// `config/reload` can validate every group atomically before committing.
    pub fn validate_group_config(&self, raw: &Value) -> Result<Option<GeminiConfig>, RpcError> {
        if raw.is_null() {
            if let Some(ref err) = self.config_err {
                return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
            }
            return Ok(None);
        }
        let overlay = GeminiGroupConfig::from_group_value(raw)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, redact_secrets(&e)))?;
        if let Some(ref err) = self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        let mut merged = self.cfg.clone();
        overlay.apply_to(&mut merged);
        validate_gemini_config(&merged).map_err(|e| {
            RpcError::new(RpcErrorCode::InvalidParams, redact_secrets(&e.to_string()))
        })?;
        Ok(Some(merged))
    }

    pub fn commit_group_config(&self, next: Option<GeminiConfig>) {
        *lock_or_recover(&self.group_cfg_override) = next;
    }

    /// Validates and applies a `[plugins.gemini]` group configuration payload, defaulting
    /// `Value::Null` to preserve base `[gemini]` / `[models.gemini]` config and failing closed
    /// (`-32602`) on malformed or unknown values.
    pub fn apply_group_config(&self, raw: &Value) -> Result<(), RpcError> {
        let next = self.validate_group_config(raw)?;
        self.commit_group_config(next);
        Ok(())
    }

    /// Returns the effective validated [`GeminiConfig`].
    pub fn effective_config(&self) -> Result<GeminiConfig, String> {
        if let Some(ov) = lock_or_recover(&self.group_cfg_override).clone() {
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
        parameters: impromptu_turn::schema_for::<GeminiDiscoverArgs>(),
        timeout_ms: None,
        door: Some(impromptu_turn::DoorClass::Read.as_str().to_string()),
        ..Default::default()
    }
}

/// Returns `true` when `model_spec` targets the `gemini` provider scheme (`gemini:*`, `gemini/*`,
/// or bare `"gemini"`).
pub fn is_gemini_model_spec(model_spec: &str) -> bool {
    let trimmed = model_spec.trim();
    if trimmed.eq_ignore_ascii_case(MODEL_NAME_GEMINI) {
        return true;
    }
    trimmed.get(..MODEL_PREFIX_COLON.len()).is_some_and(|p| {
        p.eq_ignore_ascii_case(MODEL_PREFIX_COLON) || p.eq_ignore_ascii_case(MODEL_PREFIX_SLASH)
    })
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

/// Converts a single [`GeminiUsageEvent`] into a normalized [`CatalogDelta`] stamped with a
/// compositional [`QuotaProfile`] (`RateLimit` for RPM/TPM headers, `RollingBudget` for fractional
/// quota headers, and `circuit_open_until_ms` on HTTP 429).
pub fn usage_to_catalog_delta(ev: &GeminiUsageEvent) -> CatalogDelta {
    let cooldown_until = ev.is_429.then(|| {
        ev.quota
            .as_ref()
            .and_then(|q| q.reset_time_ms)
            .unwrap_or_else(|| ev.ts_ms.saturating_add(60_000))
    });
    let quota_profile = ev.quota.as_ref().map(|q| {
        let display_name = format!("{MODEL_NAME_GEMINI} ({})", q.bucket_id);
        let parsed = parse_gemini_headers_profile(
            &q.ratelimit_headers,
            &q.bucket_key,
            &display_name,
            ev.is_429,
            ev.ts_ms,
        );
        if let Some(mut profile) = parsed {
            profile.provider = MODEL_NAME_GEMINI.into();
            profile.surface = q.surface.clone();
            profile.bucket_id = q.bucket_id.clone();
            profile.errors_429_tracked = true;
            profile.circuit_open_until_ms = profile.circuit_open_until_ms.or(cooldown_until);
            return profile;
        }
        let valid_cap = q.capacity.filter(|c| c.is_finite() && *c > 0.0);
        let valid_rem = q.remaining_units_est.filter(|r| r.is_finite() && *r >= 0.0).or_else(|| {
            valid_cap
                .zip(q.remaining_fraction.filter(|f| f.is_finite()))
                .map(|(c, f)| (c * f.clamp(0.0, 1.0)).max(0.0))
        });
        let rem_frac =
            q.remaining_fraction.filter(|f| f.is_finite()).map(|f| f.clamp(0.0, 1.0));
        let constraints = if rem_frac.is_some() || q.reset_time_ms.is_some() {
            vec![QuotaConstraint::RollingBudget {
                id: "window_1m".into(),
                window_ms: 60_000,
                unit: q.capacity_unit.clone().unwrap_or_else(|| "requests".into()),
                remaining_fraction: rem_frac,
                remaining_units: valid_rem,
                limit_units: valid_cap,
                reset_at_ms: q.reset_time_ms,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: Vec::new(),
            }]
        } else {
            Vec::new()
        };
        QuotaProfile {
            bucket_key: q.bucket_key.clone(),
            provider: MODEL_NAME_GEMINI.into(),
            surface: q.surface.clone(),
            bucket_id: q.bucket_id.clone(),
            display_name,
            sharing_scope: SharingScope::Isolated,
            constraints,
            stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
            updated_ms: ev.ts_ms,
            rollup_group: None,
            pool_kind: QuotaPoolKind::Model,
            errors_429_tracked: true,
            circuit_open_until_ms: cooldown_until,
            health_signals: None,
            meta: None,
        }
    });
    CatalogDelta {
        provider: MODEL_NAME_GEMINI.into(),
        discovered_at_ms: ev.ts_ms,
        health_events: vec![CatalogHealthEvent {
            model_id: ev.model_id.clone(),
            bare_model: ev.bare_model.clone(),
            provider: MODEL_NAME_GEMINI.into(),
            tier: ev.tier.clone(),
            surface: ev.surface.clone(),
            ts_ms: ev.ts_ms,
            http_status: ev.http_status,
            is_429: ev.is_429,
            error: ev.error.clone(),
            cooldown_until,
            quota_profile,
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn discovery_catalog_delta(models: &[super::DiscoveredGeminiModel]) -> CatalogDelta {
    CatalogDelta {
        provider: MODEL_NAME_GEMINI.into(),
        discovered_at_ms: super::current_epoch_ms(),
        replace_provider_models: true,
        models: models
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
    }
}

fn gemini_err_to_rpc(err: &GeminiError, reply: Option<ModelReply>) -> RpcError {
    let msg = redact_secrets(&err.to_string());
    let mut rpc = match err {
        GeminiError::InvalidConfig(_)
        | GeminiError::InvalidModelSpec(_)
        | GeminiError::MissingApiKey { .. }
        | GeminiError::InsecureTransport(_) => ModelRpcError::invalid_config(msg),
        GeminiError::HttpStatus { status: 429, model, retry_after_ms, .. } => {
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
        GeminiError::HttpStatus { status, model, retry_after_ms, .. } => ModelRpcError {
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

pub async fn complete_gemini_rpc(
    runtime: GeminiRuntime,
    req: ModelCompleteParams,
    sink: RpcChunkSink<StreamChunk>,
    cancel: CancellationToken,
    slot: PluginPeerSlot,
    store: Option<Store>,
) -> Result<ModelCompleteResult, RpcError> {
    let mut cfg = runtime
        .effective_config()
        .map_err(|err| RpcError::new(RpcErrorCode::InvalidParams, err))?;
    cfg.stream = Some(if cfg.stream == Some(false) { false } else { req.stream });
    let default_model = cfg.effective_default_model().unwrap_or_default();
    let captured = Arc::new(Mutex::new(None::<GeminiUsageEvent>));
    let cap_c = Arc::clone(&captured);
    let extra_sink = runtime.usage_sink.clone();
    let base_model = GeminiModel::new(cfg)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, redact_secrets(&e.to_string())))?
        .with_secret_source(runtime.secret_source.clone())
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

    let trimmed = req.model.trim();
    let target_model = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(MODEL_NAME_GEMINI) {
        default_model.as_str()
    } else {
        trimmed
    };

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            drop(chunk_tx);
            let _ = fwd.await;
            return Err(RpcError::new(RpcErrorCode::Cancelled, "cancelled"));
        }
        res = base_model.complete_model_with_effort(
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
                if let Some(st) = store {
                    let delta_c = delta.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let caller = Caller::new(MODEL_NAME_GEMINI);
                        let _ = apply_catalog_delta(&st, &caller, &delta_c);
                    })
                    .await;
                }
                if runtime.emit_granted.load(Ordering::Acquire) {
                    if let Ok(dv) = serde_json::to_value(&delta) {
                        slot.emit(EVENT_CATALOG_DELTA, dv).await;
                    }
                    if let Ok(uv) =
                        serde_json::to_value(GeminiUsageEventPayload { event: ev, turn: false })
                    {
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

pub async fn discover_gemini_rpc(
    runtime: GeminiRuntime,
    args: GeminiDiscoverArgs,
    slot: PluginPeerSlot,
    store: Option<Store>,
) -> Result<ToolCallResult, RpcError> {
    let cfg = runtime
        .effective_config()
        .map_err(|err| RpcError::new(RpcErrorCode::InvalidParams, err))?;

    let report = discover_gemini_models_from_source(&cfg, &runtime.secret_source)
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::Upstream, redact_secrets(&e.to_string())))?;
    let write_store = args.write_store.unwrap_or(true);
    let delta = discovery_catalog_delta(&report.models);
    let mut persisted = if write_store {
        runtime
            .store_sink
            .as_ref()
            .map(|f| f(&report.models))
            .transpose()
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
    } else {
        None
    };
    if write_store && persisted.is_none() {
        if let Some(st) = store {
            let delta_c = delta.clone();
            let stats = tokio::task::spawn_blocking(move || {
                let caller = Caller::new(MODEL_NAME_GEMINI);
                let stats = apply_catalog_delta(&st, &caller, &delta_c)?;
                emit_quota_updated(
                    &st,
                    &caller,
                    MODEL_NAME_GEMINI,
                    &stats,
                    None,
                    delta_c.discovered_at_ms,
                );
                Ok::<_, String>(stats)
            })
            .await
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
            persisted = Some(stats.models_upserted);
        }
    }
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
    Ok(ToolCallResult { text: Some(body), ..Default::default() })
}

/// Returns `true` when a `models.refresh` or `store.event` payload asks the `gemini` group to
/// probe its upstream discovery endpoint (as opposed to carrying an already-fetched discovery
/// `payload` for the `models` catalog applier).
pub fn is_gemini_refresh_trigger(kind: &str, payload: &Value) -> bool {
    if kind == EVENT_MODELS_REFRESH && payload.get("payload").is_some() {
        return false;
    }
    let eff_kind = payload["kind"].as_str().filter(|s| !s.is_empty()).unwrap_or(kind);
    if eff_kind != EVENT_MODELS_REFRESH {
        return false;
    }
    let target =
        payload["target"].as_str().or_else(|| payload["payload"]["target"].as_str()).unwrap_or("*");
    let specific = target
        .strip_prefix(MODEL_PREFIX_SLASH)
        .or_else(|| target.strip_prefix(MODEL_PREFIX_COLON))
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "*");
    target == "*" || target == MODEL_NAME_GEMINI || specific.is_some()
}

fn emit_gemini_refresh_status(
    store: &Store,
    kind: &str,
    request_seq: Option<u64>,
    error: Option<&str>,
) {
    let caller = Caller::new(MODEL_NAME_GEMINI);
    let mut meta = serde_json::Map::new();
    meta.insert("provider".into(), json!(MODEL_NAME_GEMINI));
    meta.insert("ts_ms".into(), json!(impromptu_store::epoch_now_ms()));
    if let Some(seq) = request_seq {
        meta.insert("request_seq".into(), json!(seq));
    }
    if let Some(msg) = error {
        meta.insert("error".into(), json!(redact_secrets(msg)));
    }
    let _ = store.emit_event(&caller, kind, QUOTA_EVENT_TARGET, Some(Value::Object(meta)));
}

fn is_wildcard_refresh_target(payload: &Value) -> bool {
    payload["target"]
        .as_str()
        .or_else(|| payload["payload"]["target"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("*")
        == "*"
}

pub async fn handle_gemini_refresh_event(
    runtime: GeminiRuntime,
    kind: String,
    payload: Value,
    slot: PluginPeerSlot,
    store: Option<Store>,
) {
    let Ok(cfg) = runtime.effective_config() else {
        return;
    };
    if let Some(n) = payload["seq"].as_u64() {
        if n == 0 || runtime.last_seq.fetch_max(n, Ordering::AcqRel) >= n {
            return;
        }
    }
    if !is_gemini_refresh_trigger(&kind, &payload) {
        return;
    }
    // `gemini` is default-enabled even when no API key is configured; stay silent on wildcard
    // `models.refresh` broadcasts so other active collectors (or the unconfigured no-collector
    // notice) are never preempted by a spurious missing-key failure.
    if is_wildcard_refresh_target(&payload)
        && matches!(
            resolve_api_key_from_source(&cfg, &runtime.secret_source),
            Err(GeminiError::MissingApiKey { .. })
        )
    {
        return;
    }
    let req_seq = payload
        .get("request_seq")
        .and_then(Value::as_u64)
        .or_else(|| payload.get("seq").and_then(Value::as_u64));
    let track_store = runtime.store_sink.is_none();
    if track_store {
        if let Some(st) = store.clone() {
            let _ = tokio::task::spawn_blocking(move || {
                emit_gemini_refresh_status(&st, QUOTA_REFRESH_STARTED_EVENT, req_seq, None);
            })
            .await;
        }
    }
    match discover_gemini_models_from_source(&cfg, &runtime.secret_source).await {
        Ok(report) => {
            let delta = discovery_catalog_delta(&report.models);
            if let Some(sink) = &runtime.store_sink {
                let _ = sink(&report.models);
            } else if let Some(st) = store {
                let delta_c = delta.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let caller = Caller::new(MODEL_NAME_GEMINI);
                    match apply_catalog_delta(&st, &caller, &delta_c) {
                        Ok(stats) => emit_quota_updated(
                            &st,
                            &caller,
                            MODEL_NAME_GEMINI,
                            &stats,
                            req_seq,
                            delta_c.discovered_at_ms,
                        ),
                        Err(err) => emit_gemini_refresh_status(
                            &st,
                            QUOTA_REFRESH_FAILED_EVENT,
                            req_seq,
                            Some(&err),
                        ),
                    }
                })
                .await;
            }
            if runtime.emit_granted.load(Ordering::Acquire) {
                let ev_payload = GeminiDiscoveredEventPayload {
                    endpoint: report.endpoint,
                    models: report.models,
                    catalog_delta: Some(delta),
                    turn: false,
                };
                if let Ok(ev) = serde_json::to_value(ev_payload) {
                    slot.emit(EVENT_GEMINI_DISCOVERED, ev).await;
                }
            }
        }
        Err(err) if track_store => {
            if let Some(st) = store {
                let msg = err.to_string();
                let _ = tokio::task::spawn_blocking(move || {
                    emit_gemini_refresh_status(
                        &st,
                        QUOTA_REFRESH_FAILED_EVENT,
                        req_seq,
                        Some(&msg),
                    );
                })
                .await;
            }
        }
        Err(_) => {}
    }
}

fn header_get<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

fn header_f64(headers: &[(String, String)], name: &str) -> Option<f64> {
    header_get(headers, name)?.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

fn parse_reset_header_ms(raw: &str, now_ms: i64) -> Option<i64> {
    if let Some(delay) = crate::parse_quota_reset_delay(raw) {
        return Some(now_ms.saturating_add(i64::try_from(delay.as_millis()).unwrap_or(i64::MAX)));
    }
    let secs = raw.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)?;
    if secs > 1_000_000_000.0 {
        Some((secs * 1000.0).round() as i64)
    } else {
        Some(now_ms.saturating_add((secs * 1000.0).round() as i64))
    }
}

/// Parses Gemini `x-ratelimit-*` / `retry-after` response headers into a compositional
/// [`QuotaProfile`] (`RateLimit` axes for `rpm`/`tpm`/`rpd`).
fn parse_gemini_headers_profile(
    headers: &[(String, String)],
    bucket_key: &str,
    display_name: &str,
    is_429: bool,
    now_ms: i64,
) -> Option<QuotaProfile> {
    let retry_ms = header_get(headers, "retry-after")
        .and_then(|r| parse_reset_header_ms(r, now_ms))
        .map(|at| at.saturating_sub(now_ms).max(1));
    let mut constraints = Vec::new();
    for (lim_h, rem_h, rst_h, cid, win_ms) in [
        ("x-ratelimit-limit-requests", "x-ratelimit-remaining-requests", "x-ratelimit-reset-requests", "rpm", 60_000_i64),
        ("x-ratelimit-limit-tokens", "x-ratelimit-remaining-tokens", "x-ratelimit-reset-tokens", "tpm", 60_000_i64),
        ("x-ratelimit-limit-requests-per-day", "x-ratelimit-remaining-requests-per-day", "x-ratelimit-reset-requests-per-day", "rpd", 86_400_000_i64),
    ] {
        let lim = header_f64(headers, lim_h);
        let rem = header_f64(headers, rem_h);
        let rst = header_get(headers, rst_h).and_then(|r| parse_reset_header_ms(r, now_ms));
        if lim.is_some() || rem.is_some() || rst.is_some() {
            constraints.push(QuotaConstraint::RateLimit {
                id: cid.into(),
                window_ms: win_ms,
                source: RateLimitSource::ResponseHeaders,
                retry_after_ms: is_429.then_some(retry_ms).flatten(),
                axes: vec![RateAxisLimit {
                    unit: cid.into(),
                    limit: lim.unwrap_or(0.0),
                    remaining: rem.or_else(|| is_429.then_some(0.0)),
                    reset_at_ms: rst,
                    burndown_multiplier: None,
                }],
            });
        }
    }
    if constraints.is_empty() {
        return None;
    }
    Some(QuotaProfile {
        bucket_key: bucket_key.into(),
        display_name: display_name.into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::Isolated,
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms: now_ms,
        errors_429_tracked: true,
        circuit_open_until_ms: is_429.then(|| retry_ms.map(|d| now_ms.saturating_add(d))).flatten(),
        constraints,
        ..Default::default()
    })
}
