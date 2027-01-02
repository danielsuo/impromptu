//! `core::rpc` handlers for `packages/gemini`.

use super::contract::{
    GeminiDiscoveredEventPayload, GeminiGroupConfig, GeminiUsageEventPayload, EVENT_CATALOG_DELTA,
    EVENT_GEMINI_DISCOVERED, EVENT_GEMINI_USAGE, EVENT_MODELS_REFRESH, META_CANONICAL_MODEL,
    META_CATALOG_DELTA, MODEL_NAME_GEMINI, MODEL_PREFIX_COLON, MODEL_PREFIX_SLASH, SCHEME_GEMINI,
    TOOL_GEMINI_DISCOVER, TOOL_GEMINI_DISCOVER_DESC,
};
use super::discover::discover_gemini_models_from_source;
use super::{
    load_gemini_base_config_from_root, load_gemini_config_from_path, resolve_api_key_from_source,
    validate_gemini_config, GeminiConfig, GeminiDiscoverArgs, GeminiError, GeminiModel,
    GeminiSecretSource, GeminiStoreSink, GeminiUsageEvent, GeminiUsageSink,
};
use impromptu_core::agent::models_wire::{
    snapshots_from_profile, CatalogDelta, CatalogHealthEvent, CatalogModelEntry,
    PoolHealthSignals, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaSnapshot, RateAxisLimit,
    RateLimitSource, SharingScope, DEFAULT_QUOTA_STALE_AFTER_MS, QUOTA_EVENT_TARGET,
    QUOTA_REFRESH_FAILED_EVENT, QUOTA_REFRESH_STARTED_EVENT, QUOTA_SNAPSHOT_RETENTION_MS,
    QUOTA_UPDATED_EVENT, TABLE_MODELS,
};
use impromptu_core::agent::ModelReply;
use crate::local_io::resolve_config_path;
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{ModelDecl, PluginPeerSlot, ToolCallResult, ToolDecl};
use impromptu_core::redact::{redact_json, redact_secrets, ScopedSecretEnv};
use impromptu_core::rpc::{schema_for, RpcChunkSink, RpcError, RpcErrorCode};
use impromptu_core::state::{
    epoch_now_ms, Caller, ColSpec, ColType, CommitOp, Filter, IndexSpec, OrderBy, RowData, SqlVal,
    StoreBackend, StoreBackendExt, StoreRead, StoreReadResult, TableQuery, TableSpec,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::agent::{
    ModelCompleteParams, ModelCompleteResult, ModelErrorKind, ModelRpcError, StreamChunk,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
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
        parameters: schema_for::<GeminiDiscoverArgs>(),
        timeout_ms: None,
        door: Some(DoorClass::Read.as_str().to_string()),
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
    store: Option<Arc<dyn StoreBackend>>,
) -> Result<ModelCompleteResult, RpcError> {
    let mut cfg = runtime
        .effective_config()
        .map_err(|err| RpcError::new(RpcErrorCode::InvalidParams, err))?;
    cfg.stream = Some(if cfg.stream == Some(false) { false } else { req.stream });
    let default_model = cfg.resolved_default_model();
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
            if let Some(canonical) = super::canonical_provider_model_id(
                SCHEME_GEMINI,
                None,
                &super::normalize_model_id(target_model),
            ) {
                reply.meta.entry(META_CANONICAL_MODEL.to_string()).or_insert_with(|| json!(canonical));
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
    store: Option<Arc<dyn StoreBackend>>,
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

const TELEMETRY_SIBLING_FILENAME: &str = "telemetry.db";
const TABLE_QUOTA_PROFILES: &str = "quota_profiles";
const TABLE_QUOTA_SNAPSHOTS: &str = "quota_snapshots";
const STORE_PAGE_LIMIT: usize = 500;

#[derive(Default)]
struct DeltaPersistStats {
    models_upserted: usize,
    profiles_upserted: usize,
    snapshots_upserted: usize,
}

fn models_table_spec() -> TableSpec {
    TableSpec::new(
        TABLE_MODELS,
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("provider", ColType::Text),
            ColSpec::new("tier", ColType::Text),
            ColSpec::new("display_name", ColType::Text),
            ColSpec::new("status", ColType::Text),
            ColSpec::new("available", ColType::Bool),
            ColSpec::nullable("cooldown_until", ColType::Int),
            ColSpec::nullable("last_error", ColType::Text),
            ColSpec::nullable("quota_pct", ColType::Real),
            ColSpec::nullable("bucket_id", ColType::Text),
            ColSpec::nullable("bucket_display_name", ColType::Text),
            ColSpec::nullable("surface", ColType::Text),
            ColSpec::nullable("sharing_scope", ColType::Text),
            ColSpec::nullable("reset_time", ColType::Text),
            ColSpec::nullable("capacity", ColType::Int),
            ColSpec::nullable("capacity_unit", ColType::Text),
            ColSpec::nullable("window", ColType::Text),
            ColSpec::new("no_limit", ColType::Bool),
            ColSpec::nullable("remaining_units_est", ColType::Int),
            ColSpec::nullable("max_tokens", ColType::Int),
            ColSpec::nullable("max_output_tokens", ColType::Int),
            ColSpec::nullable("metering", ColType::Text),
            ColSpec::nullable("probe_detail", ColType::Text),
            ColSpec::nullable("ttl_ms", ColType::Int),
            ColSpec::new("meta", ColType::Json),
        ],
    )
    .with_versioned(true)
    .with_indexes(vec![
        IndexSpec::new("idx_models_provider", vec!["provider".into(), "available".into()]),
        IndexSpec::new("idx_models_available_tier", vec!["available".into(), "tier".into()]),
        IndexSpec::new("idx_models_bucket", vec!["bucket_id".into()]),
    ])
}

/// Canonical `schema:telemetry.quota@1` `quota_profiles` table specification (matching
/// `packages/telemetry/plugin.toml`).
fn quota_profiles_table_spec() -> TableSpec {
    TableSpec::new(
        TABLE_QUOTA_PROFILES,
        "bucket_key",
        vec![
            ColSpec::new("bucket_key", ColType::Text),
            ColSpec::nullable("provider", ColType::Text),
            ColSpec::nullable("surface", ColType::Text),
            ColSpec::nullable("bucket_id", ColType::Text),
            ColSpec::nullable("rollup_group", ColType::Text),
            ColSpec::new("display_name", ColType::Text),
            ColSpec::new("pool_kind", ColType::Text),
            ColSpec::new("sharing_scope", ColType::Text),
            ColSpec::new("stale_after_ms", ColType::Int),
            ColSpec::new("updated_ms", ColType::Int),
            ColSpec::new("errors_429_tracked", ColType::Bool),
            ColSpec::nullable("circuit_open_until_ms", ColType::Int),
            ColSpec::new("constraints", ColType::Json),
            ColSpec::nullable("health_signals", ColType::Json),
            ColSpec::nullable("meta", ColType::Json),
        ],
    )
    .with_versioned(true)
    .with_indexes(vec![
        IndexSpec::new("idx_quota_profiles_pool", vec!["pool_kind".into(), "bucket_key".into()]),
        IndexSpec::new(
            "idx_quota_profiles_provider",
            vec!["provider".into(), "surface".into(), "bucket_key".into()],
        ),
    ])
}

/// Canonical `schema:telemetry.quota@1` `quota_snapshots` table specification (matching
/// `packages/telemetry/plugin.toml`).
fn quota_snapshots_table_spec() -> TableSpec {
    TableSpec::new(
        TABLE_QUOTA_SNAPSHOTS,
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("bucket_key", ColType::Text),
            ColSpec::new("constraint_id", ColType::Text),
            ColSpec::new("ts_ms", ColType::Int),
            ColSpec::nullable("remaining_fraction", ColType::Real),
            ColSpec::nullable("remaining_units", ColType::Real),
            ColSpec::nullable("limit_units", ColType::Real),
            ColSpec::nullable("reset_at_ms", ColType::Int),
            ColSpec::nullable("local_mine", ColType::Real),
            ColSpec::nullable("account_mine", ColType::Real),
            ColSpec::nullable("pool_total", ColType::Real),
            ColSpec::new("errors_429", ColType::Int),
            ColSpec::nullable("latency_p50_ms", ColType::Int),
            ColSpec::new("payload", ColType::Json),
        ],
    )
    .with_indexes(vec![
        IndexSpec::new(
            "idx_quota_snapshots_bucket_ts",
            vec!["bucket_key".into(), "ts_ms".into(), "id".into()],
        ),
        IndexSpec::new(
            "idx_quota_snapshots_bucket_constraint_ts",
            vec!["bucket_key".into(), "constraint_id".into(), "ts_ms".into(), "id".into()],
        ),
        IndexSpec::new("idx_quota_snapshots_ts", vec!["ts_ms".into(), "id".into()]),
    ])
}

fn opt_text_sql(v: Option<String>) -> SqlVal {
    match v {
        Some(s) => SqlVal::Text(s),
        None => SqlVal::Null,
    }
}

fn opt_int_sql(v: Option<i64>) -> SqlVal {
    match v {
        Some(n) => SqlVal::Int(n),
        None => SqlVal::Null,
    }
}

fn opt_real_sql(v: Option<f64>) -> SqlVal {
    match v {
        Some(f) => SqlVal::Real(f),
        None => SqlVal::Null,
    }
}

fn opt_json_sql(v: Option<Value>) -> SqlVal {
    match v {
        Some(val) => SqlVal::Json(val),
        None => SqlVal::Null,
    }
}

fn row_opt_str(row: &RowData, col: &str) -> Option<String> {
    match row.columns.get(col) {
        Some(SqlVal::Text(s)) => Some(s.clone()),
        _ => None,
    }
}

fn row_opt_i64(row: &RowData, col: &str) -> Option<i64> {
    row.columns.get(col).and_then(SqlVal::as_i64)
}

fn row_opt_f64(row: &RowData, col: &str) -> Option<f64> {
    match row.columns.get(col) {
        Some(SqlVal::Real(f)) => Some(*f),
        Some(SqlVal::Int(n)) => Some(*n as f64),
        _ => None,
    }
}

fn row_bool(row: &RowData, col: &str) -> bool {
    row.get_bool_lenient(col).unwrap_or(false)
}

fn row_json_obj(row: &RowData, col: &str) -> serde_json::Map<String, Value> {
    match row.get_json(col).ok() {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    }
}

fn decode_quota_profile_row(row: &RowData) -> Result<QuotaProfile, String> {
    let constraints_val = row.get_json("constraints")?;
    let constraints: Vec<QuotaConstraint> =
        serde_json::from_value(constraints_val).map_err(|e| e.to_string())?;
    let health_signals: Option<PoolHealthSignals> = match row.columns.get("health_signals") {
        None | Some(SqlVal::Null) => None,
        Some(_) => Some(
            serde_json::from_value(row.get_json("health_signals")?).map_err(|e| e.to_string())?,
        ),
    };
    let meta = match row.columns.get("meta") {
        None | Some(SqlVal::Null) => None,
        Some(_) => Some(row.get_json("meta")?),
    };
    let pool_kind = serde_json::from_value(Value::String(
        row_opt_str(row, "pool_kind").unwrap_or_default(),
    ))
    .map_err(|e| format!("decode quota_profile pool_kind: {e}"))?;
    let sharing_scope = serde_json::from_value(Value::String(
        row_opt_str(row, "sharing_scope").unwrap_or_default(),
    ))
    .map_err(|e| format!("decode quota_profile sharing_scope: {e}"))?;
    QuotaProfile {
        bucket_key: row_opt_str(row, "bucket_key").unwrap_or_default(),
        provider: row_opt_str(row, "provider").unwrap_or_default(),
        surface: row_opt_str(row, "surface").unwrap_or_default(),
        bucket_id: row_opt_str(row, "bucket_id").unwrap_or_default(),
        rollup_group: row_opt_str(row, "rollup_group"),
        display_name: row_opt_str(row, "display_name").unwrap_or_default(),
        pool_kind,
        sharing_scope,
        stale_after_ms: row_opt_i64(row, "stale_after_ms").unwrap_or(DEFAULT_QUOTA_STALE_AFTER_MS),
        updated_ms: row_opt_i64(row, "updated_ms").unwrap_or(0),
        errors_429_tracked: row_bool(row, "errors_429_tracked"),
        circuit_open_until_ms: row_opt_i64(row, "circuit_open_until_ms"),
        constraints,
        health_signals,
        meta,
    }
    .normalized()
}

fn try_get_quota_profile(target: &Arc<dyn StoreBackend>, bucket_key: &str) -> Result<Option<QuotaProfile>, String> {
    let bk = bucket_key.trim();
    if bk.is_empty() {
        return Ok(None);
    }
    let spec = quota_profiles_table_spec();
    let req = StoreRead::TableGet { table: TABLE_QUOTA_PROFILES.into(), pk: SqlVal::Text(bk.into()) };
    match target.try_read_table_spec(&spec, req)? {
        Some(StoreReadResult::TableRow(Some(row))) => decode_quota_profile_row(&row).map(Some),
        _ => Ok(None),
    }
}

fn merge_quota_meta(existing: Option<&QuotaProfile>, mut incoming: QuotaProfile) -> QuotaProfile {
    if let Some(Some(Value::Object(prev_obj))) = existing.map(|p| p.meta.as_ref()) {
        let mut merged = match incoming.meta.take() {
            Some(Value::Object(cur)) => cur,
            _ => serde_json::Map::new(),
        };
        for (k, v) in prev_obj {
            merged.entry(k.clone()).or_insert_with(|| v.clone());
        }
        if !merged.is_empty() {
            incoming.meta = Some(Value::Object(merged));
        }
    }
    incoming
}

fn ingest_telemetry_quota(
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    profiles: &[QuotaProfile],
    snapshots: &[QuotaSnapshot],
    stats: &mut DeltaPersistStats,
) -> Result<(), String> {
    if profiles.is_empty() && snapshots.is_empty() {
        return Ok(());
    }
    let actor = caller.principal.trim();
    let target = store
        .open_sibling(TELEMETRY_SIBLING_FILENAME)?
        .unwrap_or_else(|| store.clone());
    let p_spec = quota_profiles_table_spec();
    let s_spec = quota_snapshots_table_spec();
    target.ensure_table_spec(&p_spec)?;
    target.ensure_table_spec(&s_spec)?;

    let mut dedup_profiles: BTreeMap<String, QuotaProfile> = BTreeMap::new();
    for p in profiles {
        let clean = p.clone().normalized()?;
        match dedup_profiles.get(&clean.bucket_key) {
            Some(prev) if prev.updated_ms > clean.updated_ms => {}
            _ => {
                dedup_profiles.insert(clean.bucket_key.clone(), clean);
            }
        }
    }
    let mut ops = Vec::with_capacity(dedup_profiles.len() + snapshots.len());
    for (_, clean) in dedup_profiles {
        let skip = target
            .raw_table_get(TABLE_QUOTA_PROFILES, clean.bucket_key.as_str())?
            .and_then(|r| row_opt_i64(&r, "updated_ms"))
            .is_some_and(|prev_ms| prev_ms > clean.updated_ms);
        if skip {
            continue;
        }
        let constraints = serde_json::to_value(&clean.constraints).map_err(|e| e.to_string())?;
        let health_signals = clean
            .health_signals
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|e| e.to_string())?;
        let pk = clean.bucket_key.clone();
        let values = BTreeMap::from([
            ("bucket_key".into(), SqlVal::Text(clean.bucket_key)),
            ("provider".into(), opt_text_sql((!clean.provider.is_empty()).then_some(clean.provider))),
            ("surface".into(), opt_text_sql((!clean.surface.is_empty()).then_some(clean.surface))),
            ("bucket_id".into(), opt_text_sql((!clean.bucket_id.is_empty()).then_some(clean.bucket_id))),
            ("rollup_group".into(), opt_text_sql(clean.rollup_group)),
            ("display_name".into(), SqlVal::Text(clean.display_name)),
            ("pool_kind".into(), SqlVal::Text(clean.pool_kind.as_str().into())),
            ("sharing_scope".into(), SqlVal::Text(clean.sharing_scope.as_str().into())),
            ("stale_after_ms".into(), SqlVal::Int(clean.stale_after_ms)),
            ("updated_ms".into(), SqlVal::Int(clean.updated_ms)),
            ("errors_429_tracked".into(), SqlVal::Bool(clean.errors_429_tracked)),
            ("circuit_open_until_ms".into(), opt_int_sql(clean.circuit_open_until_ms)),
            ("constraints".into(), SqlVal::Json(constraints)),
            ("health_signals".into(), opt_json_sql(health_signals)),
            ("meta".into(), opt_json_sql(clean.meta)),
        ]);
        ops.push(CommitOp::TablePut {
            table: TABLE_QUOTA_PROFILES.into(),
            pk: SqlVal::Text(pk),
            values,
            actor: actor.into(),
            silent: true,
        });
        stats.profiles_upserted += 1;
    }

    let mut dedup_snaps: BTreeMap<String, QuotaSnapshot> = BTreeMap::new();
    let mut max_snap_ts: Option<i64> = None;
    for s in snapshots {
        let clean = s.clone().normalized()?;
        max_snap_ts = Some(max_snap_ts.map_or(clean.ts_ms, |prev| prev.max(clean.ts_ms)));
        dedup_snaps.insert(clean.id.clone(), clean);
    }
    for (_, clean) in dedup_snaps {
        let payload = serde_json::to_value(&clean).map_err(|e| e.to_string())?;
        let pk = clean.id.clone();
        let errors_429 = i64::try_from(clean.errors_429).unwrap_or(i64::MAX);
        let latency_p50_ms = clean.latency_p50_ms.map(|v| i64::try_from(v).unwrap_or(i64::MAX));
        let values = BTreeMap::from([
            ("id".into(), SqlVal::Text(clean.id)),
            ("bucket_key".into(), SqlVal::Text(clean.bucket_key)),
            ("constraint_id".into(), SqlVal::Text(clean.constraint_id)),
            ("ts_ms".into(), SqlVal::Int(clean.ts_ms)),
            ("remaining_fraction".into(), opt_real_sql(clean.remaining_fraction)),
            ("remaining_units".into(), opt_real_sql(clean.remaining_units)),
            ("limit_units".into(), opt_real_sql(clean.limit_units)),
            ("reset_at_ms".into(), opt_int_sql(clean.reset_at_ms)),
            ("local_mine".into(), opt_real_sql(clean.local_mine)),
            ("account_mine".into(), opt_real_sql(clean.account_mine)),
            ("pool_total".into(), opt_real_sql(clean.pool_total)),
            ("errors_429".into(), SqlVal::Int(errors_429)),
            ("latency_p50_ms".into(), opt_int_sql(latency_p50_ms)),
            ("payload".into(), SqlVal::Json(payload)),
        ]);
        ops.push(CommitOp::TablePut {
            table: TABLE_QUOTA_SNAPSHOTS.into(),
            pk: SqlVal::Text(pk),
            values,
            actor: actor.into(),
            silent: true,
        });
        stats.snapshots_upserted += 1;
    }

    for chunk in ops.chunks(STORE_PAGE_LIMIT) {
        target.commit_as(caller, &[], chunk).map_err(|e| e.to_string())?;
    }

    if let Some(latest_ts) = max_snap_ts {
        let cutoff = latest_ts.saturating_sub(QUOTA_SNAPSHOT_RETENTION_MS);
        if cutoff > 0 {
            loop {
                let expired = target.raw_table_query(
                    TABLE_QUOTA_SNAPSHOTS,
                    TableQuery::new()
                        .filter(Filter::lt("ts_ms", cutoff))
                        .order_by(OrderBy::asc("ts_ms"))
                        .order_by(OrderBy::asc("id"))
                        .limit(STORE_PAGE_LIMIT),
                )?;
                if expired.is_empty() {
                    break;
                }
                let batch_len = expired.len();
                let del_ops: Vec<CommitOp> = expired
                    .into_iter()
                    .filter_map(|r| row_opt_str(&r, "id"))
                    .map(|id| CommitOp::TableDelete {
                        table: TABLE_QUOTA_SNAPSHOTS.into(),
                        pk: SqlVal::Text(id),
                        actor: actor.into(),
                        silent: true,
                    })
                    .collect();
                if !del_ops.is_empty() {
                    target.commit_as(caller, &[], &del_ops).map_err(|e| e.to_string())?;
                }
                if batch_len < STORE_PAGE_LIMIT {
                    break;
                }
            }
        }
    }
    Ok(())
}

fn query_provider_model_rows(store: &Arc<dyn StoreBackend>, provider: &str) -> Result<BTreeMap<String, RowData>, String> {
    let mut out = BTreeMap::new();
    let mut after_id: Option<String> = None;
    loop {
        let mut q = TableQuery::where_eq("provider", provider)
            .order_by(OrderBy::asc("id"))
            .limit(STORE_PAGE_LIMIT);
        if let Some(last) = after_id.as_deref() {
            q = q.filter(Filter::gt("id", last));
        }
        let page = store.raw_table_query(TABLE_MODELS, q)?;
        let count = page.len();
        after_id = page.last().and_then(|r| row_opt_str(r, "id"));
        for row in page {
            if let Some(id) = row_opt_str(&row, "id") {
                out.insert(id, row);
            }
        }
        if count < STORE_PAGE_LIMIT {
            break;
        }
    }
    Ok(out)
}

fn build_discovery_model_columns(
    entry: &CatalogModelEntry,
    prev: Option<&RowData>,
    now_ms: i64,
) -> (String, BTreeMap<String, SqlVal>) {
    let clean_id = entry.id.trim().strip_prefix("model:").unwrap_or(entry.id.trim()).to_string();
    let provider = if entry.provider.trim().is_empty() {
        MODEL_NAME_GEMINI.to_string()
    } else {
        entry.provider.trim().to_string()
    };
    let tier = if entry.tier.trim().is_empty() {
        "standard".to_string()
    } else {
        entry.tier.trim().to_string()
    };
    let display_name = if !entry.display_name.trim().is_empty() {
        entry.display_name.clone()
    } else if !entry.bare_id.trim().is_empty() {
        entry.bare_id.clone()
    } else {
        clean_id.clone()
    };
    let mut available = entry.available;
    let status = if entry.status.trim().is_empty() {
        if available { "live" } else { "dead" }.to_string()
    } else {
        entry.status.clone()
    };
    let mut cooldown_until: Option<i64> = None;
    let mut last_error = entry.last_error.as_deref().map(redact_secrets);
    if let Some(old) = prev {
        if let Some(cd) = row_opt_i64(old, "cooldown_until").filter(|&c| c > now_ms) {
            cooldown_until = Some(cd);
            available = false;
            if last_error.is_none() {
                last_error = row_opt_str(old, "last_error").map(|s| redact_secrets(&s));
            }
        }
    }
    let mut aliases = entry.aliases.clone();
    if !entry.bare_id.trim().is_empty() {
        let colon = format!("{provider}:{}", entry.bare_id.trim());
        if !aliases.contains(&colon) {
            aliases.push(colon);
        }
    }
    let surface = (!entry.surface.trim().is_empty()).then(|| entry.surface.trim().to_string());
    let bucket_key =
        (!entry.bucket_key.trim().is_empty()).then(|| entry.bucket_key.trim().to_string());
    let mut meta = match &entry.meta {
        Value::Object(m) => m.clone(),
        _ => serde_json::Map::new(),
    };
    if let Some(ts) = entry.thinking_supported {
        meta.insert("thinking_supported".into(), json!(ts));
    }
    if let Some(ref s) = surface {
        meta.insert("surface".into(), json!(s));
    } else {
        meta.remove("surface");
    }
    if let Some(ref bk) = bucket_key {
        meta.insert("bucket_key".into(), json!(bk));
    } else {
        meta.remove("bucket_key");
    }
    let effective_bucket_keys: Vec<String> = entry
        .effective_bucket_keys
        .iter()
        .map(|bk| redact_secrets(bk.trim()))
        .filter(|s| !s.is_empty())
        .fold(Vec::new(), |mut acc, s| {
            if !acc.contains(&s) {
                acc.push(s);
            }
            acc
        });
    if !effective_bucket_keys.is_empty() {
        meta.insert("effective_bucket_keys".into(), json!(effective_bucket_keys));
    } else {
        meta.remove("effective_bucket_keys");
    }
    if let Some(ref cs) = entry.cost_shorthand {
        meta.insert("cost_shorthand".into(), json!(cs));
    } else {
        meta.remove("cost_shorthand");
    }
    if !entry.cost_weights.is_null() {
        meta.insert("cost_weights".into(), entry.cost_weights.clone());
    } else {
        meta.remove("cost_weights");
    }
    if !aliases.is_empty() {
        meta.insert("aliases".into(), json!(aliases));
    } else {
        meta.remove("aliases");
    }
    meta.insert("in_config".into(), json!(false));
    if let Some(old) = prev {
        for (k, v) in row_json_obj(old, "meta") {
            if matches!(
                k.as_str(),
                "slot_id"
                    | "slot_family"
                    | "slot_label"
                    | "slot_tier"
                    | "serving_path"
                    | "target_id"
                    | "target_ids"
                    | "endpoints"
                    | "my_usage"
                    | "est_weighted_units_1h"
                    | "est_weighted_units_24h"
                    | "weighted_unit_label"
                    | "source_links"
                    | "guardrail_bounds"
                    | "slot_telemetry"
            ) || k.starts_with("aggregate_")
            {
                meta.entry(k).or_insert(v);
            }
        }
    }
    let clean_meta = redact_json(&Value::Object(meta));
    let max_tokens = entry.max_tokens.and_then(|v| i64::try_from(v).ok());
    let max_output_tokens = entry.max_output_tokens.and_then(|v| i64::try_from(v).ok());
    let capacity = entry.capacity.map(|c| c.round() as i64);
    let remaining_units_est = entry.remaining_units_est.map(|r| r.round() as i64).or_else(|| {
        (!entry.no_limit)
            .then(|| {
                capacity
                    .zip(entry.quota_pct)
                    .map(|(c, p)| ((c as f64) * (p / 100.0).clamp(0.0, 1.0)).round() as i64)
            })
            .flatten()
    });
    let cols = BTreeMap::from([
        ("id".into(), SqlVal::Text(clean_id.clone())),
        ("provider".into(), SqlVal::Text(provider)),
        ("tier".into(), SqlVal::Text(tier)),
        ("display_name".into(), SqlVal::Text(display_name)),
        ("status".into(), SqlVal::Text(status)),
        ("available".into(), SqlVal::Bool(available)),
        ("cooldown_until".into(), opt_int_sql(cooldown_until)),
        ("last_error".into(), opt_text_sql(last_error)),
        ("quota_pct".into(), opt_real_sql(entry.quota_pct)),
        ("bucket_id".into(), opt_text_sql((!entry.bucket_id.trim().is_empty()).then(|| entry.bucket_id.clone()))),
        ("bucket_display_name".into(), SqlVal::Null),
        ("surface".into(), opt_text_sql(surface)),
        ("sharing_scope".into(), opt_text_sql(entry.sharing_scope.clone())),
        ("reset_time".into(), opt_text_sql(entry.reset_time.clone())),
        ("capacity".into(), opt_int_sql(capacity)),
        ("capacity_unit".into(), opt_text_sql(entry.capacity_unit.clone())),
        ("window".into(), opt_text_sql(entry.window.clone())),
        ("no_limit".into(), SqlVal::Bool(entry.no_limit)),
        ("remaining_units_est".into(), opt_int_sql(remaining_units_est)),
        ("max_tokens".into(), opt_int_sql(max_tokens)),
        ("max_output_tokens".into(), opt_int_sql(max_output_tokens)),
        ("metering".into(), opt_text_sql(entry.metering.clone())),
        ("probe_detail".into(), SqlVal::Null),
        ("ttl_ms".into(), opt_int_sql(entry.ttl_ms)),
        ("meta".into(), SqlVal::Json(clean_meta)),
    ]);
    (clean_id, cols)
}

fn persist_gemini_health_event(
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    ev: &CatalogHealthEvent,
    stats: &mut DeltaPersistStats,
) -> Result<(), String> {
    let provider =
        if ev.provider.trim().is_empty() { MODEL_NAME_GEMINI } else { ev.provider.trim() };
    let ts_ms = if ev.ts_ms > 0 { ev.ts_ms } else { epoch_now_ms() };
    let bare = if !ev.bare_model.trim().is_empty() {
        ev.bare_model.trim().to_string()
    } else {
        ev.model_id
            .trim()
            .strip_prefix(MODEL_PREFIX_SLASH)
            .or_else(|| ev.model_id.trim().strip_prefix(MODEL_PREFIX_COLON))
            .unwrap_or(ev.model_id.trim())
            .to_string()
    };
    let mut existing = None;
    let mut target_id = ev.model_id.clone();
    for cand in [
        ev.model_id.clone(),
        bare.clone(),
        format!("{provider}:{bare}"),
        format!("{provider}/{bare}"),
    ] {
        if cand.trim().is_empty() {
            continue;
        }
        if let Some(row) = store.raw_table_get(TABLE_MODELS, cand.as_str())? {
            let rp = row_opt_str(&row, "provider").unwrap_or_default();
            if rp.trim().is_empty() || rp.eq_ignore_ascii_case(provider) {
                target_id = row_opt_str(&row, "id").unwrap_or(cand);
                existing = Some(row);
                break;
            }
        }
    }

    let tel_target = store
        .open_sibling(TELEMETRY_SIBLING_FILENAME)?
        .unwrap_or_else(|| store.clone());
    let (bkey_opt, bid_opt, emit_429_snap) = if let Some(qp) = &ev.quota_profile {
        let mut incoming = qp.clone();
        if incoming.provider.trim().is_empty() {
            incoming.provider = provider.to_string();
        }
        if incoming.updated_ms <= 0 {
            incoming.updated_ms = ts_ms;
        }
        if incoming.stale_after_ms <= 0 {
            incoming.stale_after_ms = DEFAULT_QUOTA_STALE_AFTER_MS;
        }
        let incoming = incoming.normalized()?;
        let prev_prof = try_get_quota_profile(&tel_target, &incoming.bucket_key)?;
        let mut merged = incoming;
        let had_constraints = !merged.constraints.is_empty();
        if ev.is_429 {
            let until = ev
                .cooldown_until
                .or_else(|| merged.constraints.iter().find_map(|c| c.reset_at_ms()))
                .unwrap_or_else(|| ts_ms.saturating_add(60_000));
            merged.errors_429_tracked = true;
            if merged.circuit_open_until_ms.is_none() {
                merged.circuit_open_until_ms = Some(until);
            }
            if !had_constraints {
                if let Some(prev) = prev_prof.as_ref() {
                    if !prev.constraints.is_empty() {
                        merged.constraints = prev.constraints.clone();
                        for c in &mut merged.constraints {
                            if let QuotaConstraint::RollingBudget {
                                remaining_fraction,
                                reset_at_ms,
                                ..
                            } = c
                            {
                                *remaining_fraction = Some(0.0);
                                if reset_at_ms.is_none() {
                                    *reset_at_ms = Some(until);
                                }
                            }
                        }
                    }
                }
            } else {
                for c in &mut merged.constraints {
                    if let QuotaConstraint::RollingBudget {
                        remaining_fraction: Some(f),
                        reset_at_ms,
                        ..
                    } = c
                    {
                        if *f <= 0.0 && reset_at_ms.is_none() {
                            *reset_at_ms = Some(until);
                        }
                    }
                }
            }
        } else if let Some(prev) = prev_prof.as_ref() {
            if ev.error.is_some() && merged.circuit_open_until_ms.is_none() {
                merged.circuit_open_until_ms = prev.circuit_open_until_ms;
            }
            if !had_constraints && !prev.constraints.is_empty() {
                merged.constraints = prev.constraints.clone();
            }
            if !merged.errors_429_tracked && prev.errors_429_tracked {
                merged.errors_429_tracked = true;
            }
        }
        let merged = merge_quota_meta(prev_prof.as_ref(), merged).normalized()?;
        let bk = merged.bucket_key.clone();
        let bid = (!merged.bucket_id.is_empty()).then(|| merged.bucket_id.clone());
        let mut snaps =
            if had_constraints { snapshots_from_profile(&merged) } else { Vec::new() };
        if ev.is_429 {
            for s in &mut snaps {
                s.errors_429 = 1;
            }
        }
        let need_cb_snap = ev.is_429 && snaps.is_empty();
        ingest_telemetry_quota(store, caller, &[merged], &snaps, stats)?;
        (Some(bk), bid, need_cb_snap)
    } else if ev.is_429 {
        let bid = existing
            .as_ref()
            .and_then(|r| row_opt_str(r, "bucket_id"))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| if bare.is_empty() { target_id.clone() } else { bare.clone() });
        let bk = existing
            .as_ref()
            .and_then(|r| {
                row_json_obj(r, "meta")
                    .get("bucket_key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| {
            let surf = ev.surface.trim();
            if surf.is_empty() || surf.eq_ignore_ascii_case(provider) {
                format!("{provider}:{bid}")
            } else if surf
                .as_bytes()
                .get(..provider.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(provider.as_bytes()))
                && matches!(surf.as_bytes().get(provider.len()), Some(b':' | b'-'))
            {
                format!("{surf}:{bid}")
            } else {
                format!("{provider}:{surf}:{bid}")
            }
            });
        let until = ev.cooldown_until.unwrap_or_else(|| ts_ms.saturating_add(60_000));
        let mut prof = try_get_quota_profile(&tel_target, &bk)?.unwrap_or_else(|| QuotaProfile {
            bucket_key: bk.clone(),
            provider: provider.to_string(),
            surface: ev.surface.clone(),
            bucket_id: bid.clone(),
            display_name: format!("{provider} ({bid})"),
            pool_kind: if bk.starts_with("slot:") {
                QuotaPoolKind::Slot
            } else {
                QuotaPoolKind::Model
            },
            sharing_scope: SharingScope::Isolated,
            stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
            updated_ms: ts_ms,
            errors_429_tracked: true,
            ..Default::default()
        });
        prof.circuit_open_until_ms = Some(until);
        prof.errors_429_tracked = true;
        if prof.stale_after_ms <= 0 {
            prof.stale_after_ms = DEFAULT_QUOTA_STALE_AFTER_MS;
        }
        for c in &mut prof.constraints {
            if let QuotaConstraint::RollingBudget {
                remaining_fraction,
                reset_at_ms,
                ..
            } = c
            {
                *remaining_fraction = Some(0.0);
                if reset_at_ms.is_none() {
                    *reset_at_ms = Some(until);
                }
            }
        }
        prof.updated_ms = ts_ms;
        ingest_telemetry_quota(store, caller, &[prof], &[], stats)?;
        (Some(bk), Some(bid), true)
    } else {
        let existing_bk = existing
            .as_ref()
            .and_then(|r| {
                row_json_obj(r, "meta")
                    .get("bucket_key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let existing_bid = existing
            .as_ref()
            .and_then(|r| row_opt_str(r, "bucket_id"))
            .filter(|s| !s.trim().is_empty());
        if let Some(bk) = existing_bk {
            if let Some(mut cur) = try_get_quota_profile(&tel_target, &bk)? {
                if ev.error.is_none() && cur.circuit_open_until_ms.is_some() {
                    cur.circuit_open_until_ms = None;
                    cur.updated_ms = ts_ms;
                    ingest_telemetry_quota(store, caller, &[cur], &[], stats)?;
                }
                (Some(bk), existing_bid, false)
            } else {
                (None, existing_bid, false)
            }
        } else {
            (None, existing_bid, false)
        }
    };

    if emit_429_snap {
        if let Some(ref bk) = bkey_opt {
            let snap = QuotaSnapshot {
                bucket_key: bk.clone(),
                constraint_id: "circuit_breaker".into(),
                ts_ms,
                remaining_fraction: Some(0.0),
                reset_at_ms: ev.cooldown_until,
                errors_429: 1,
                ..Default::default()
            };
            ingest_telemetry_quota(store, caller, &[], &[snap], stats)?;
        }
    }

    let prev = existing.as_ref();
    let prev_avail = prev.is_some_and(|r| row_bool(r, "available"));
    let mut tier = prev.and_then(|r| row_opt_str(r, "tier")).unwrap_or_default();
    if tier.trim().is_empty() || (!ev.tier.trim().is_empty() && ev.tier != "default") {
        tier = if ev.tier.trim().is_empty() { "standard".into() } else { ev.tier.clone() };
    }
    let display_name = prev
        .and_then(|r| row_opt_str(r, "display_name"))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| if bare.is_empty() { target_id.clone() } else { bare.clone() });
    let mut surface = prev.and_then(|r| row_opt_str(r, "surface"));
    if !ev.surface.trim().is_empty() && (surface.is_none() || ev.surface != provider) {
        surface = Some(ev.surface.clone());
    }
    let bucket_id = bid_opt.or_else(|| prev.and_then(|r| row_opt_str(r, "bucket_id")));
    let sharing_scope = prev
        .and_then(|r| row_opt_str(r, "sharing_scope"))
        .or_else(|| Some("isolated".into()));
    let mut quota_pct = prev.and_then(|r| row_opt_f64(r, "quota_pct"));
    let mut capacity = prev.and_then(|r| row_opt_i64(r, "capacity"));
    let mut capacity_unit = prev.and_then(|r| row_opt_str(r, "capacity_unit"));
    let mut remaining_units_est = prev.and_then(|r| row_opt_i64(r, "remaining_units_est"));
    let mut reset_time = prev.and_then(|r| row_opt_str(r, "reset_time"));
    if let Some(qp) = &ev.quota_profile {
        quota_pct = qp.min_remaining_fraction_at(ts_ms).map(|f| (f * 100.0).clamp(0.0, 100.0));
        for c in &qp.constraints {
            match c {
                QuotaConstraint::RateLimit { axes, .. } => {
                    if let Some(ax) = axes.first() {
                        capacity = Some(ax.limit.round() as i64);
                        capacity_unit = Some(ax.unit.to_ascii_uppercase());
                        remaining_units_est = ax.remaining.map(|r| r.round() as i64);
                        reset_time = ax.reset_at_ms.map(|ms| ms.to_string());
                        break;
                    }
                }
                QuotaConstraint::RollingBudget {
                    limit_units,
                    remaining_units,
                    unit,
                    reset_at_ms,
                    ..
                } => {
                    capacity = limit_units.map(|c| c.round() as i64);
                    capacity_unit = (!unit.trim().is_empty()).then(|| unit.clone());
                    remaining_units_est = remaining_units.map(|r| r.round() as i64);
                    reset_time = reset_at_ms.map(|ms| ms.to_string());
                    break;
                }
                _ => {}
            }
        }
    }
    let mut meta = prev.map(|r| row_json_obj(r, "meta")).unwrap_or_default();
    if let Some(ref s) = surface {
        meta.insert("surface".into(), json!(s));
    }
    if let Some(ref bk) = bkey_opt {
        meta.insert("bucket_key".into(), json!(bk));
    }
    if !bare.is_empty() {
        let colon = format!("{provider}:{bare}");
        let mut aliases: Vec<String> = meta
            .get("aliases")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        if !aliases.contains(&colon) {
            aliases.push(colon);
        }
        meta.insert("aliases".into(), json!(aliases));
    }
    let prev_status = prev.and_then(|r| row_opt_str(r, "status")).unwrap_or_default();
    let prev_cd = prev.and_then(|r| row_opt_i64(r, "cooldown_until"));
    let (available, status, cooldown_until, last_error) = if ev.is_429 {
        let cd = ev
            .cooldown_until
            .or_else(|| {
                ev.quota_profile.as_ref().and_then(|qp| {
                    qp.circuit_open_until_ms
                        .or_else(|| qp.constraints.iter().find_map(|c| c.reset_at_ms()))
                })
            })
            .or_else(|| Some(ts_ms.saturating_add(60_000)));
        let prev_429 = meta.get("recent_429_count").and_then(Value::as_u64).unwrap_or(0);
        meta.insert("recent_429_count".into(), json!(prev_429 + 1));
        (false, "429_exhausted".to_string(), cd, ev.error.as_deref().map(redact_secrets))
    } else if (200..300).contains(&ev.http_status) && ev.error.is_none() {
        (true, "live".to_string(), None, None)
    } else if matches!(ev.http_status, 400 | 401 | 403 | 404) {
        (false, "dead".to_string(), prev_cd, ev.error.as_deref().map(redact_secrets))
    } else if prev_status == "429_exhausted" && prev_cd.is_some_and(|c| c > ts_ms) {
        (false, prev_status, prev_cd, ev.error.as_deref().map(redact_secrets))
    } else if let Some(st_ov) = ev.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        (false, st_ov.to_string(), prev_cd, ev.error.as_deref().map(redact_secrets))
    } else {
        (prev_avail, "transient".to_string(), prev_cd, ev.error.as_deref().map(redact_secrets))
    };
    let clean_meta = redact_json(&Value::Object(meta));
    let no_limit = prev.is_some_and(|r| row_bool(r, "no_limit"));
    if remaining_units_est.is_none() && !no_limit {
        remaining_units_est = capacity
            .zip(quota_pct)
            .map(|(c, p)| ((c as f64) * (p / 100.0).clamp(0.0, 1.0)).round() as i64);
    }
    let clean_id = target_id.trim().strip_prefix("model:").unwrap_or(target_id.trim()).to_string();
    let values = BTreeMap::from([
        ("id".into(), SqlVal::Text(clean_id.clone())),
        ("provider".into(), SqlVal::Text(provider.to_string())),
        ("tier".into(), SqlVal::Text(tier)),
        ("display_name".into(), SqlVal::Text(display_name)),
        ("status".into(), SqlVal::Text(status)),
        ("available".into(), SqlVal::Bool(available)),
        ("cooldown_until".into(), opt_int_sql(cooldown_until)),
        ("last_error".into(), opt_text_sql(last_error)),
        ("quota_pct".into(), opt_real_sql(quota_pct)),
        ("bucket_id".into(), opt_text_sql(bucket_id)),
        ("bucket_display_name".into(), opt_text_sql(prev.and_then(|r| row_opt_str(r, "bucket_display_name")))),
        ("surface".into(), opt_text_sql(surface)),
        ("sharing_scope".into(), opt_text_sql(sharing_scope)),
        ("reset_time".into(), opt_text_sql(reset_time)),
        ("capacity".into(), opt_int_sql(capacity)),
        ("capacity_unit".into(), opt_text_sql(capacity_unit)),
        ("window".into(), opt_text_sql(prev.and_then(|r| row_opt_str(r, "window")))),
        ("no_limit".into(), SqlVal::Bool(no_limit)),
        ("remaining_units_est".into(), opt_int_sql(remaining_units_est)),
        ("max_tokens".into(), opt_int_sql(prev.and_then(|r| row_opt_i64(r, "max_tokens")))),
        ("max_output_tokens".into(), opt_int_sql(prev.and_then(|r| row_opt_i64(r, "max_output_tokens")))),
        ("metering".into(), opt_text_sql(prev.and_then(|r| row_opt_str(r, "metering")))),
        ("probe_detail".into(), opt_text_sql(prev.and_then(|r| row_opt_str(r, "probe_detail")).map(|s| redact_secrets(&s)))),
        ("ttl_ms".into(), opt_int_sql(prev.and_then(|r| row_opt_i64(r, "ttl_ms")))),
        ("meta".into(), SqlVal::Json(clean_meta)),
    ]);
    let op = CommitOp::TablePut {
        table: TABLE_MODELS.into(),
        pk: SqlVal::Text(clean_id),
        values,
        actor: caller.principal.clone(),
        silent: true,
    };
    store.commit_as(caller, &[], &[op]).map_err(|e| e.to_string())?;
    Ok(())
}

/// Persists a Gemini [`CatalogDelta`] into `models` and `schema:telemetry.quota@1`
/// (`quota_profiles` / `quota_snapshots`) using pure `impromptu_core::state` table specs (zero
/// `impromptu_models` dependency).
fn apply_catalog_delta(
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    delta: &CatalogDelta,
) -> Result<DeltaPersistStats, String> {
    store.ensure_table_spec(&models_table_spec())?;
    let now_ms = if delta.discovered_at_ms > 0 { delta.discovered_at_ms } else { epoch_now_ms() };
    let prov = if delta.provider.trim().is_empty() {
        MODEL_NAME_GEMINI
    } else {
        delta.provider.trim()
    };
    let mut stats = DeltaPersistStats::default();

    if !delta.models.is_empty() || delta.replace_provider_models {
        let prev_by_id = if delta.replace_provider_models {
            query_provider_model_rows(store, prov)?
        } else {
            BTreeMap::new()
        };
        let mut prepared = Vec::with_capacity(delta.models.len());
        for entry in &delta.models {
            let clean_id =
                entry.id.trim().strip_prefix("model:").unwrap_or(entry.id.trim());
            let (id, cols) = build_discovery_model_columns(entry, prev_by_id.get(clean_id), now_ms);
            prepared.push((id, cols));
        }
        let mut ops = Vec::new();
        if delta.replace_provider_models {
            let seen: HashSet<&str> = prepared.iter().map(|(id, _)| id.as_str()).collect();
            for old_id in prev_by_id.keys() {
                if !seen.contains(old_id.as_str()) {
                    ops.push(CommitOp::TableDelete {
                        table: TABLE_MODELS.into(),
                        pk: SqlVal::Text(old_id.clone()),
                        actor: caller.principal.clone(),
                        silent: true,
                    });
                }
            }
        }
        for (id, values) in prepared {
            ops.push(CommitOp::TablePut {
                table: TABLE_MODELS.into(),
                pk: SqlVal::Text(id),
                values,
                actor: caller.principal.clone(),
                silent: true,
            });
            stats.models_upserted += 1;
        }
        if !ops.is_empty() {
            store.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
        }
    }

    if !delta.quota_profiles.is_empty() || !delta.quota_snapshots.is_empty() {
        let tel_target = store
            .open_sibling(TELEMETRY_SIBLING_FILENAME)?
            .unwrap_or_else(|| store.clone());
        let mut profiles = Vec::with_capacity(delta.quota_profiles.len());
        let mut snapshots = Vec::new();
        for p in &delta.quota_profiles {
            let mut out = p.clone();
            if out.provider.trim().is_empty() {
                out.provider = prov.to_string();
            }
            if out.updated_ms <= 0 {
                out.updated_ms = now_ms;
            }
            if out.stale_after_ms <= 0 {
                out.stale_after_ms = DEFAULT_QUOTA_STALE_AFTER_MS;
            }
            let normalized = out.normalized()?;
            let existing = try_get_quota_profile(&tel_target, &normalized.bucket_key)?;
            let merged = merge_quota_meta(existing.as_ref(), normalized).normalized()?;
            if delta.quota_snapshots.is_empty() {
                snapshots.extend(snapshots_from_profile(&merged));
            }
            profiles.push(merged);
        }
        snapshots.extend(delta.quota_snapshots.iter().cloned());
        ingest_telemetry_quota(store, caller, &profiles, &snapshots, &mut stats)?;
    }

    for ev in &delta.health_events {
        persist_gemini_health_event(store, caller, ev, &mut stats)?;
    }
    Ok(stats)
}

fn emit_quota_updated(
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    provider: &str,
    stats: &DeltaPersistStats,
    request_seq: Option<u64>,
    ts_ms: i64,
) {
    let mut payload = serde_json::Map::new();
    payload.insert("provider".into(), json!(provider));
    payload.insert("models".into(), json!(stats.models_upserted));
    payload.insert("profiles".into(), json!(stats.profiles_upserted));
    payload.insert("snapshots".into(), json!(stats.snapshots_upserted));
    payload.insert("ts_ms".into(), json!(ts_ms));
    if let Some(seq) = request_seq {
        payload.insert("request_seq".into(), json!(seq));
    }
    let _ = store.emit_event(
        caller,
        QUOTA_UPDATED_EVENT,
        QUOTA_EVENT_TARGET,
        Some(Value::Object(payload)),
    );
}

fn emit_gemini_refresh_status(
    store: &Arc<dyn StoreBackend>,
    kind: &str,
    request_seq: Option<u64>,
    error: Option<&str>,
) {
    let caller = Caller::new(MODEL_NAME_GEMINI);
    let mut meta = serde_json::Map::new();
    meta.insert("provider".into(), json!(MODEL_NAME_GEMINI));
    meta.insert("ts_ms".into(), json!(epoch_now_ms()));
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
    store: Option<Arc<dyn StoreBackend>>,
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
