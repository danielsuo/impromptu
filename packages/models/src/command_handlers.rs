//! L1 `models.*` `agent_command` handlers (`models.refresh`, `models.list`, `models.quota.status`)
//! implementing canonical [`impromptu_core::state::CommandHandler`].
//!
//! Remains strictly inside `impromptu_models`'s L1 dependency boundary (`impromptu_core` only —
//! zero `impromptu_store`, zero `reqwest`, zero `impromptu_turn`, zero `impromptu_agents`).

use crate::catalog::{
    apply_catalog_delta, apply_catalog_delta_value, apply_legacy_discovery_payload_with_caller,
    emit_quota_updated, CatalogApplyStats, MODELS_REFRESH_EVENT, QUOTA_EVENT_TARGET,
    QUOTA_REFRESH_FAILED_EVENT, QUOTA_REFRESH_STARTED_EVENT,
};
use crate::models::{
    effective_model_health, list_active_models, list_registered_model_options, model_to_ui_json,
    pick_default_model, Model,
};
use crate::policy::{read_shared_quota_marks, QuotaMark};
use crate::quota_io::query_quota_profiles_and_snapshots;
use crate::wire::{CatalogDelta, QuotaProfile, QuotaSnapshot, RegisteredModelOption};
use async_trait::async_trait;
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::state::{
    format_state_node_id, resolve_command_backend, AgentCommandError, AgentCommandResult, Caller,
    CommandContext, CommandHandler, CommandHandlerRegistry, CommitOp, StoreBackend,
    StoreBackendExt, VersionedRow, E_CANCELLED, E_HANDLER_FAILED, E_INVALID_COMMAND,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::RefFut;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const OP_MODELS_REFRESH: &str = "models.refresh";
pub const OP_MODELS_LIST: &str = "models.list";
pub const OP_MODELS_QUOTA_STATUS: &str = "models.quota.status";

pub const MODELS_CATALOG_SUMMARY_STATE_KEY: &str = "models.catalog_summary";
pub const MODELS_QUOTA_SUMMARY_STATE_KEY: &str = "models.quota_summary";

pub const DEFAULT_MODELS_COMMAND_TIMEOUT_MS: u64 = 60_000;
const MAX_SNAPSHOT_QUERY_LIMIT: usize = 500;
const DEFAULT_SNAPSHOT_QUERY_LIMIT: usize = 50;

/// Runtime context supplied to [`ModelsRefreshBackend::refresh_models`].
#[derive(Clone)]
pub struct ModelsCommandContext {
    pub store_id: String,
    pub store: Arc<dyn StoreBackend>,
    pub agent_name: String,
    pub agent_principal: String,
    pub role: Option<String>,
    pub boot_id: String,
    pub command_id: String,
    pub op: String,
    pub door: DoorClass,
    pub fencing_token: u64,
    pub client_op_id: Option<String>,
    pub cancellation: CancellationToken,
    pub now_ms: i64,
}

impl ModelsCommandContext {
    fn from_command_context(ctx: &CommandContext) -> Self {
        Self {
            store_id: ctx.store_id.clone(),
            store: resolve_command_backend(&ctx.store),
            agent_name: ctx.agent_name.clone(),
            agent_principal: ctx.agent_principal.clone(),
            role: ctx.role.clone(),
            boot_id: ctx.boot_id.clone(),
            command_id: ctx.command_id.clone(),
            op: ctx.op.clone(),
            door: ctx.door,
            fencing_token: ctx.fencing_token,
            client_op_id: ctx.client_op_id.clone(),
            cancellation: ctx.cancellation.clone(),
            now_ms: ctx.now_ms,
        }
    }
}

/// Structured, secret-redacted error returned by [`ModelsRefreshBackend::refresh_models`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelsCommandError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Box<Value>>,
}

impl ModelsCommandError {
    pub fn new(code: impl Into<String>, message: impl AsRef<str>) -> Self {
        Self {
            code: code.into(),
            message: redact_secrets(message.as_ref()),
            retryable: false,
            details: None,
        }
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(Box::new(redact_json(&details)));
        self
    }
}

impl From<ModelsCommandError> for AgentCommandError {
    fn from(err: ModelsCommandError) -> Self {
        let mut out = AgentCommandError::new(err.code, redact_secrets(&err.message))
            .with_retryable(err.retryable);
        if let Some(details) = err.details {
            out = out.with_details(redact_json(&details));
        }
        out
    }
}

/// Redacted per-provider refresh failure surfaced during `models.refresh`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ProviderRefreshFailure {
    pub provider: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
}

impl ProviderRefreshFailure {
    pub fn new(
        provider: impl Into<String>,
        message: impl AsRef<str>,
        retryable: bool,
    ) -> Self {
        Self {
            provider: provider.into(),
            message: redact_secrets(message.as_ref()),
            retryable,
        }
    }
}

/// Outcome returned by a [`ModelsRefreshBackend`] discovery/quota refresh pass.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelsRefreshBackendOutcome {
    pub deltas: Vec<CatalogDelta>,
    pub payloads: Vec<(String, Value)>,
    pub provider_errors: Vec<ProviderRefreshFailure>,
    pub warnings: Vec<String>,
}

/// Optional host/provider discovery hook invoked by `models.refresh`.
#[async_trait]
pub trait ModelsRefreshBackend: Send + Sync {
    async fn refresh_models(
        &self,
        ctx: &ModelsCommandContext,
        provider: Option<&str>,
        force: bool,
    ) -> Result<ModelsRefreshBackendOutcome, ModelsCommandError>;
}

fn extra_refresh_backends_slot() -> &'static Mutex<Vec<Arc<dyn ModelsRefreshBackend>>> {
    static EXTRA: OnceLock<Mutex<Vec<Arc<dyn ModelsRefreshBackend>>>> = OnceLock::new();
    EXTRA.get_or_init(|| Mutex::new(Vec::new()))
}

/// Registers an additional process-wide [`ModelsRefreshBackend`] (for example from a downstream
/// provider plugin bundle) so [`CompositeModelsRefreshBackend::with_registered_extras`] invokes it
/// alongside built-in collectors with zero closed provider enum.
pub fn register_extra_models_refresh_backend(backend: Arc<dyn ModelsRefreshBackend>) {
    let mut guard = impromptu_core::lock_or_recover(extra_refresh_backends_slot());
    if !guard
        .iter()
        .any(|existing| std::ptr::addr_eq(Arc::as_ptr(existing), Arc::as_ptr(&backend)))
    {
        guard.push(backend);
    }
}

/// Returns a snapshot of backends registered via [`register_extra_models_refresh_backend`].
pub fn extra_models_refresh_backends() -> Vec<Arc<dyn ModelsRefreshBackend>> {
    impromptu_core::lock_or_recover(extra_refresh_backends_slot()).clone()
}

/// Fans out `models.refresh` concurrently across multiple [`ModelsRefreshBackend`]s, isolating
/// individual backend errors into [`ProviderRefreshFailure`] entries so healthy providers still
/// publish their deltas.
pub struct CompositeModelsRefreshBackend {
    backends: Vec<Arc<dyn ModelsRefreshBackend>>,
    include_registered_extras: bool,
}

impl CompositeModelsRefreshBackend {
    pub fn new(backends: Vec<Arc<dyn ModelsRefreshBackend>>) -> Self {
        Self {
            backends,
            include_registered_extras: false,
        }
    }

    pub fn with_registered_extras(backends: Vec<Arc<dyn ModelsRefreshBackend>>) -> Self {
        Self {
            backends,
            include_registered_extras: true,
        }
    }
}

#[async_trait]
impl ModelsRefreshBackend for CompositeModelsRefreshBackend {
    async fn refresh_models(
        &self,
        ctx: &ModelsCommandContext,
        provider: Option<&str>,
        force: bool,
    ) -> Result<ModelsRefreshBackendOutcome, ModelsCommandError> {
        let mut active = self.backends.clone();
        if self.include_registered_extras {
            for extra in extra_models_refresh_backends() {
                if !active
                    .iter()
                    .any(|b| std::ptr::addr_eq(Arc::as_ptr(b), Arc::as_ptr(&extra)))
                {
                    active.push(extra);
                }
            }
        }
        if active.is_empty() {
            return Ok(ModelsRefreshBackendOutcome::default());
        }
        let mut set = tokio::task::JoinSet::new();
        for (idx, backend) in active.into_iter().enumerate() {
            let b_ctx = ctx.clone();
            let b_prov = provider.map(str::to_string);
            set.spawn(async move {
                (idx, backend.refresh_models(&b_ctx, b_prov.as_deref(), force).await)
            });
        }
        let mut results = Vec::new();
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(item) => results.push(item),
                Err(err) => results.push((
                    usize::MAX,
                    Err(ModelsCommandError::new(
                        E_HANDLER_FAILED,
                        format!("refresh backend task failed: {err}"),
                    )
                    .with_retryable(true)),
                )),
            }
        }
        results.sort_by_key(|(idx, _)| *idx);
        let mut merged = ModelsRefreshBackendOutcome::default();
        let fallback_label = provider.unwrap_or("models");
        for (_, res) in results {
            match res {
                Ok(out) => {
                    merged.deltas.extend(out.deltas);
                    merged.payloads.extend(out.payloads);
                    merged.provider_errors.extend(out.provider_errors.into_iter().map(|e| {
                        ProviderRefreshFailure::new(e.provider, e.message, e.retryable)
                    }));
                    merged
                        .warnings
                        .extend(out.warnings.into_iter().map(|w| redact_secrets(&w)));
                }
                Err(err) => {
                    merged.provider_errors.push(ProviderRefreshFailure::new(
                        fallback_label,
                        err.message,
                        err.retryable,
                    ));
                }
            }
        }
        Ok(merged)
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ModelsRefreshParams {
    pub provider: Option<String>,
    #[serde(default = "default_true")]
    pub force: bool,
    #[serde(default = "default_true")]
    pub emit_event: bool,
}

impl Default for ModelsRefreshParams {
    fn default() -> Self {
        Self {
            provider: None,
            force: true,
            emit_event: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ModelsListParams {
    pub provider: Option<String>,
    pub include_unavailable: bool,
    pub preferred_default: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ModelsQuotaStatusParams {
    pub provider: Option<String>,
    pub bucket_key: Option<String>,
    pub include_snapshots: bool,
    pub snapshot_limit: Option<usize>,
}

fn parse_params<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, ModelsCommandError> {
    let normalized = if params.is_null() { json!({}) } else { params };
    serde_json::from_value(normalized)
        .map_err(|e| ModelsCommandError::new(E_INVALID_COMMAND, format!("invalid params: {e}")))
}

fn validate_opt_filter(kind: &str, raw: Option<&str>) -> Result<Option<String>, ModelsCommandError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let t = s.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if t.len() > 128
        || t.chars().any(char::is_control)
        || t.starts_with('-')
        || t.contains("..")
    {
        return Err(ModelsCommandError::new(
            E_INVALID_COMMAND,
            format!("invalid {kind} filter"),
        ));
    }
    Ok(Some(t.to_string()))
}

fn resolve_caller(ctx: &ModelsCommandContext) -> Result<Caller, ModelsCommandError> {
    Caller::from_external(&ctx.agent_principal).map_err(|e| {
        ModelsCommandError::new(
            E_INVALID_COMMAND,
            format!("invalid command agent_principal '{}': {e}", ctx.agent_principal),
        )
    })
}

fn build_quota_profile_view(profile: &QuotaProfile, now_ms: i64) -> Value {
    let mut val = serde_json::to_value(profile).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("stale_after_ms".into(), json!(profile.effective_stale_after_ms()));
        obj.insert("is_stale".into(), json!(profile.is_stale_at(now_ms)));
        if let Some(until) = profile.active_block_until_ms(now_ms) {
            obj.insert("active_block_until_ms".into(), json!(until));
        }
        if let Some(pressure) = profile.headline_pressure_at(now_ms) {
            obj.insert("headline_pressure".into(), json!(pressure));
        }
    }
    redact_json(&val)
}

fn summarize_catalog_rows(
    rows: &[VersionedRow<Model>],
    preferred_default: &str,
    now_ms: i64,
) -> (Option<String>, usize, usize, Vec<String>, Vec<Value>) {
    let default_model = pick_default_model(rows, preferred_default, now_ms);
    let mut available_count = 0usize;
    let mut providers = BTreeSet::new();
    let mut model_views = Vec::with_capacity(rows.len());
    for row in rows {
        let r = &row.record;
        if !r.provider.trim().is_empty() {
            providers.insert(r.provider.trim().to_string());
        }
        let health = effective_model_health(&r.status, r.available, r.cooldown_until, now_ms);
        if health.is_healthy() {
            available_count += 1;
        }
        model_views.push(redact_json(&model_to_ui_json(row, now_ms)));
    }
    (
        default_model,
        available_count,
        rows.len(),
        providers.into_iter().collect(),
        model_views,
    )
}

/// Summary metadata returned after committing refreshed model and quota summary nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelsSummaryCommit {
    pub catalog_summary_id: String,
    pub quota_summary_id: String,
    pub default_model: Option<String>,
    pub model_count: usize,
    pub available_count: usize,
    pub profile_count: usize,
}

/// Commits refreshed `models.catalog_summary` and `models.quota_summary` state nodes under
/// `state:<caller>:<key>` into `store`.
pub fn commit_models_and_quota_summary_nodes_with_marks(
    store: &dyn StoreBackend,
    caller: &Caller,
    now_ms: i64,
    shared_marks: &BTreeMap<String, QuotaMark>,
) -> Result<ModelsSummaryCommit, String> {
    let rows = list_active_models(store, now_ms)?;
    let (default_model, available_count, model_count, providers, models_json) =
        summarize_catalog_rows(&rows, "", now_ms);
    let (profiles, _) = query_quota_profiles_and_snapshots(store, None, None, false, 0)?;

    let mut stale_profiles = 0usize;
    let mut blocked_profiles = 0usize;
    let profile_views: Vec<Value> = profiles
        .iter()
        .map(|p| {
            if p.is_stale_at(now_ms) {
                stale_profiles += 1;
            }
            if p.active_block_until_ms(now_ms).is_some() {
                blocked_profiles += 1;
            }
            build_quota_profile_view(p, now_ms)
        })
        .collect();

    let catalog_summary_id =
        format_state_node_id(&caller.principal, MODELS_CATALOG_SUMMARY_STATE_KEY)?;
    let quota_summary_id =
        format_state_node_id(&caller.principal, MODELS_QUOTA_SUMMARY_STATE_KEY)?;

    let compact_models: Vec<Value> = models_json
        .into_iter()
        .map(|m| {
            json!({
                "id": m.get("id").cloned().unwrap_or(Value::Null),
                "provider": m.get("provider").cloned().unwrap_or(Value::Null),
                "available": m.get("available").cloned().unwrap_or(Value::Null),
                "status": m.get("status").cloned().unwrap_or(Value::Null),
                "cooldown_until": m.get("cooldown_until").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();

    let catalog_body = redact_json(&json!({
        "kind": "models_catalog_summary",
        "updated_at_ms": now_ms,
        "default_model": default_model,
        "model_count": model_count,
        "available_count": available_count,
        "providers": providers,
        "models": compact_models,
    }));

    let now_u64 = u64::try_from(now_ms.max(0)).unwrap_or(0);
    let active_marks: Vec<&QuotaMark> = shared_marks
        .values()
        .filter(|m| m.is_active(now_u64))
        .collect();

    let quota_body = redact_json(&json!({
        "kind": "models_quota_summary",
        "updated_at_ms": now_ms,
        "total_profiles": profiles.len(),
        "stale_profiles": stale_profiles,
        "blocked_profiles": blocked_profiles,
        "shared_marks_count": active_marks.len(),
        "shared_marks": active_marks,
        "profiles": profile_views,
    }));

    store
        .commit_as(
            caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(catalog_summary_id.clone()),
                    tags: vec!["state".into(), "models_summary".into()],
                    owner: caller.principal.clone(),
                    body: catalog_body,
                },
                CommitOp::PutNode {
                    id: Some(quota_summary_id.clone()),
                    tags: vec!["state".into(), "quota_summary".into()],
                    owner: caller.principal.clone(),
                    body: quota_body,
                },
            ],
        )
        .map_err(|e| redact_secrets(&e.to_string()))?;

    Ok(ModelsSummaryCommit {
        catalog_summary_id,
        quota_summary_id,
        default_model,
        model_count,
        available_count,
        profile_count: profiles.len(),
    })
}

/// Async convenience wrapper reading shared [`QuotaMark`]s before committing refreshed model and
/// quota summary nodes into `store`.
pub async fn commit_models_and_quota_summary_nodes(
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    now_ms: i64,
) -> Result<ModelsSummaryCommit, String> {
    let store_list = Arc::clone(store);
    let model_ids: Vec<String> = tokio::task::spawn_blocking(move || {
        list_active_models(store_list.as_ref(), now_ms)
            .map(|rows| rows.into_iter().map(|r| r.record.id).collect())
    })
    .await
    .map_err(|e| format!("commit_models_and_quota_summary_nodes list join error: {e}"))??;
    let marks = read_shared_quota_marks(&None, Some(store), &model_ids).await?;
    let store_c = Arc::clone(store);
    let caller_c = caller.clone();
    tokio::task::spawn_blocking(move || {
        commit_models_and_quota_summary_nodes_with_marks(store_c.as_ref(), &caller_c, now_ms, &marks)
    })
    .await
    .map_err(|e| format!("commit_models_and_quota_summary_nodes join error: {e}"))?
}

fn merge_stats(dst: &mut CatalogApplyStats, src: CatalogApplyStats) {
    dst.models_upserted += src.models_upserted;
    dst.models_deleted += src.models_deleted;
    dst.profiles_upserted += src.profiles_upserted;
    dst.snapshots_upserted += src.snapshots_upserted;
    dst.usage_applied += src.usage_applied;
}

/// `models.refresh` (`DoorClass::TwoWay`): refreshes model catalog & quota state and commits
/// refreshed summary nodes into the Store.
pub struct ModelsRefreshHandler {
    backend: Option<Arc<dyn ModelsRefreshBackend>>,
}

impl ModelsRefreshHandler {
    pub fn new(backend: Option<Arc<dyn ModelsRefreshBackend>>) -> Self {
        Self { backend }
    }
}

impl CommandHandler for ModelsRefreshHandler {
    fn op(&self) -> &str {
        OP_MODELS_REFRESH
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn timeout(&self) -> Duration {
        Duration::from_millis(DEFAULT_MODELS_COMMAND_TIMEOUT_MS)
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let mctx = ModelsCommandContext::from_command_context(ctx);
            self.run(&mctx, params).await.map_err(AgentCommandError::from)
        })
    }
}

impl ModelsRefreshHandler {
    async fn run(
        &self,
        ctx: &ModelsCommandContext,
        params: Value,
    ) -> Result<Value, ModelsCommandError> {
        if ctx.cancellation.is_cancelled() {
            return Err(ModelsCommandError::new(E_CANCELLED, "models.refresh cancelled"));
        }
        let caller = resolve_caller(ctx)?;
        let req: ModelsRefreshParams = parse_params(params)?;
        let provider = validate_opt_filter("provider", req.provider.as_deref())?;

        let mut deltas: Vec<CatalogDelta> = Vec::new();
        let mut payloads: Vec<(String, Value)> = Vec::new();
        let mut provider_errors: Vec<ProviderRefreshFailure> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();

        let mut emitted_started = false;
        if let Some(ref backend) = self.backend {
            if req.emit_event {
                let store_ev = Arc::clone(&ctx.store);
                let caller_ev = caller.clone();
                let ev_payload = json!({
                    "provider": provider,
                    "force": req.force,
                    "ts_ms": ctx.now_ms,
                });
                let _ = tokio::task::spawn_blocking(move || {
                    store_ev.emit_event(
                        &caller_ev,
                        QUOTA_REFRESH_STARTED_EVENT,
                        QUOTA_EVENT_TARGET,
                        Some(ev_payload),
                    )
                })
                .await;
                emitted_started = true;
            }
            match backend.refresh_models(ctx, provider.as_deref(), req.force).await {
                Ok(out) => {
                    deltas.extend(out.deltas);
                    payloads.extend(out.payloads);
                    provider_errors.extend(out.provider_errors.into_iter().map(|e| {
                        ProviderRefreshFailure::new(e.provider, e.message, e.retryable)
                    }));
                    warnings.extend(out.warnings.into_iter().map(|w| redact_secrets(&w)));
                }
                Err(err) => {
                    let safe_err = ModelsCommandError {
                        code: err.code,
                        message: redact_secrets(&err.message),
                        retryable: err.retryable,
                        details: err.details.map(|d| Box::new(redact_json(&d))),
                    };
                    if req.emit_event {
                        let store_ev = Arc::clone(&ctx.store);
                        let caller_ev = caller.clone();
                        let ev_payload = redact_json(&json!({
                            "provider": provider,
                            "error": safe_err.message,
                            "retryable": safe_err.retryable,
                        }));
                        let _ = tokio::task::spawn_blocking(move || {
                            store_ev.emit_event(
                                &caller_ev,
                                QUOTA_REFRESH_FAILED_EVENT,
                                QUOTA_EVENT_TARGET,
                                Some(ev_payload),
                            )
                        })
                        .await;
                    }
                    return Err(safe_err);
                }
            }
        }

        if !provider_errors.is_empty() && deltas.is_empty() && payloads.is_empty() {
            let retryable = provider_errors.iter().any(|e| e.retryable);
            let msg = provider_errors
                .iter()
                .map(|e| format!("{}: {}", e.provider, e.message))
                .collect::<Vec<_>>()
                .join("; ");
            if req.emit_event {
                let store_ev = Arc::clone(&ctx.store);
                let caller_ev = caller.clone();
                let ev_payload = redact_json(&json!({
                    "provider": provider,
                    "errors": provider_errors,
                    "retryable": retryable,
                }));
                let _ = tokio::task::spawn_blocking(move || {
                    store_ev.emit_event(
                        &caller_ev,
                        QUOTA_REFRESH_FAILED_EVENT,
                        QUOTA_EVENT_TARGET,
                        Some(ev_payload),
                    )
                })
                .await;
            }
            return Err(ModelsCommandError::new(
                E_HANDLER_FAILED,
                format!("models.refresh failed: {msg}"),
            )
            .with_retryable(retryable)
            .with_details(json!({ "provider_errors": provider_errors })));
        }

        let store = ctx.store.clone();
        let caller_c = caller.clone();
        let now_ms = ctx.now_ms;
        let emit_event = req.emit_event;
        let force = req.force;
        let filter_prov = provider.clone();
        let had_no_inputs = deltas.is_empty() && payloads.is_empty();

        let apply_res = tokio::task::spawn_blocking(move || -> Result<_, ModelsCommandError> {
            let mut stats = CatalogApplyStats::default();
            let mut providers_touched = BTreeSet::new();
            for delta in &deltas {
                let st = apply_catalog_delta(store.as_ref(), &caller_c, delta).map_err(|e| {
                    ModelsCommandError::new(E_HANDLER_FAILED, format!("apply_catalog_delta failed: {e}"))
                })?;
                if !delta.provider.trim().is_empty() {
                    providers_touched.insert(delta.provider.trim().to_string());
                }
                merge_stats(&mut stats, st);
            }
            for (prov, payload) in &payloads {
                if let Some(st) = apply_catalog_delta_value(store.as_ref(), &caller_c, payload)
                    .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, e))?
                {
                    providers_touched.insert(prov.clone());
                    merge_stats(&mut stats, st);
                } else if let Some(st) = apply_legacy_discovery_payload_with_caller(
                    store.as_ref(),
                    &caller_c,
                    prov,
                    payload,
                    now_ms,
                )
                .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, e))?
                {
                    providers_touched.insert(prov.clone());
                    merge_stats(&mut stats, st);
                } else {
                    providers_touched.insert(prov.clone());
                }
            }
            let active_model_ids: Vec<String> = list_active_models(store.as_ref(), now_ms)
                .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, e))?
                .into_iter()
                .map(|r| r.record.id)
                .collect();
            Ok((stats, providers_touched, active_model_ids))
        })
        .await
        .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, format!("models.refresh join error: {e}")))
        .and_then(|r| r);

        let finalize_res: Result<(CatalogApplyStats, ModelsSummaryCommit), ModelsCommandError> =
            async {
                let (stats, providers_touched, active_model_ids) = apply_res?;
                let marks = read_shared_quota_marks(&None, Some(&ctx.store), &active_model_ids)
                    .await
                    .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, e))?;
                let store_sum = ctx.store.clone();
                let caller_sum = caller.clone();
                let summary = tokio::task::spawn_blocking(move || {
                    // Commit summary nodes before emitting `quota.updated` so Direct-Store readers
                    // backed by a sibling `telemetry.db` observe the fresh `quota_summary` node.
                    let sum = commit_models_and_quota_summary_nodes_with_marks(
                        store_sum.as_ref(),
                        &caller_sum,
                        now_ms,
                        &marks,
                    )?;
                    if emit_event {
                        let changed = stats.models_upserted
                            + stats.models_deleted
                            + stats.profiles_upserted
                            + stats.snapshots_upserted;
                        if emitted_started || had_no_inputs {
                            let _ = store_sum.emit_event(
                                &caller_sum,
                                MODELS_REFRESH_EVENT,
                                "*",
                                Some(json!({
                                    "requested_by": caller_sum.principal,
                                    "provider": filter_prov,
                                    "force": force,
                                })),
                            );
                        }
                        if changed > 0 || emitted_started {
                            let prov_label = filter_prov
                                .as_deref()
                                .or_else(|| providers_touched.iter().next().map(String::as_str))
                                .unwrap_or("models");
                            emit_quota_updated(
                                store_sum.as_ref(),
                                &caller_sum,
                                prov_label,
                                &stats,
                                None,
                                now_ms,
                            );
                        }
                    }
                    Ok::<_, String>(sum)
                })
                .await
                .map_err(|e| {
                    ModelsCommandError::new(
                        E_HANDLER_FAILED,
                        format!("models.refresh summary join error: {e}"),
                    )
                })?
                .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, e))?;
                Ok((stats, summary))
            }
            .await;

        let (stats, summary) = match finalize_res {
            Ok(ok) => ok,
            Err(err) => {
                if emitted_started {
                    let store_ev = Arc::clone(&ctx.store);
                    let caller_ev = caller.clone();
                    let ev_payload = redact_json(&json!({
                        "provider": provider,
                        "error": err.message,
                        "retryable": err.retryable,
                    }));
                    let _ = tokio::task::spawn_blocking(move || {
                        store_ev.emit_event(
                            &caller_ev,
                            QUOTA_REFRESH_FAILED_EVENT,
                            QUOTA_EVENT_TARGET,
                            Some(ev_payload),
                        )
                    })
                    .await;
                }
                return Err(err);
            }
        };

        Ok(redact_json(&json!({
            "ok": true,
            "provider": provider,
            "force": req.force,
            "applied": {
                "models_upserted": stats.models_upserted,
                "models_deleted": stats.models_deleted,
                "profiles_upserted": stats.profiles_upserted,
                "snapshots_upserted": stats.snapshots_upserted,
                "usage_applied": stats.usage_applied,
            },
            "summary_node_id": summary.catalog_summary_id,
            "quota_summary_node_id": summary.quota_summary_id,
            "default_model": summary.default_model,
            "model_count": summary.model_count,
            "available_count": summary.available_count,
            "profile_count": summary.profile_count,
            "partial_failure": !provider_errors.is_empty(),
            "provider_errors": provider_errors,
            "warnings": warnings,
        })))
    }
}

/// `models.list` (`DoorClass::Read`): lists active catalog models and registered options from Store.
pub struct ModelsListHandler;

impl CommandHandler for ModelsListHandler {
    fn op(&self) -> &str {
        OP_MODELS_LIST
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn timeout(&self) -> Duration {
        Duration::from_millis(DEFAULT_MODELS_COMMAND_TIMEOUT_MS)
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let mctx = ModelsCommandContext::from_command_context(ctx);
            self.run(&mctx, params).await.map_err(AgentCommandError::from)
        })
    }
}

impl ModelsListHandler {
    async fn run(
        &self,
        ctx: &ModelsCommandContext,
        params: Value,
    ) -> Result<Value, ModelsCommandError> {
        if ctx.cancellation.is_cancelled() {
            return Err(ModelsCommandError::new(E_CANCELLED, "models.list cancelled"));
        }
        let req: ModelsListParams = parse_params(params)?;
        let provider = validate_opt_filter("provider", req.provider.as_deref())?;
        let preferred = validate_opt_filter("preferred_default", req.preferred_default.as_deref())?
            .unwrap_or_default();
        let store = ctx.store.clone();
        let now_ms = ctx.now_ms;
        let include_unavailable = req.include_unavailable;

        tokio::task::spawn_blocking(move || -> Result<Value, ModelsCommandError> {
            let active = list_active_models(store.as_ref(), now_ms)
                .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, e))?;
            let filtered: Vec<VersionedRow<Model>> = active
                .into_iter()
                .filter(|r| {
                    provider
                        .as_deref()
                        .is_none_or(|p| r.record.provider.eq_ignore_ascii_case(p))
                })
                .filter(|r| {
                    include_unavailable
                        || effective_model_health(
                            &r.record.status,
                            r.record.available,
                            r.record.cooldown_until,
                            now_ms,
                        )
                        .is_healthy()
                })
                .collect();
            let default_model = pick_default_model(&filtered, &preferred, now_ms);
            let models: Vec<Value> = filtered
                .iter()
                .map(|r| redact_json(&model_to_ui_json(r, now_ms)))
                .collect();
            let options: Vec<RegisteredModelOption> = list_registered_model_options(store.as_ref(), now_ms)
                .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, e))?
                .into_iter()
                .filter(|o| {
                    provider.as_deref().is_none_or(|p| {
                        o.provider.as_deref().is_some_and(|op| op.eq_ignore_ascii_case(p))
                    })
                })
                .filter(|o| include_unavailable || o.available)
                .collect();

            Ok(redact_json(&json!({
                "ok": true,
                "now_ms": now_ms,
                "provider": provider,
                "default_model": default_model,
                "count": models.len(),
                "models": models,
                "options": options,
            })))
        })
        .await
        .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, format!("models.list join error: {e}")))?
    }
}

/// `models.quota.status` (`DoorClass::Read`): returns current quota profiles, optional recent
/// snapshots, and shared quota marks from Store + sibling `telemetry.db`.
pub struct ModelsQuotaStatusHandler;

impl CommandHandler for ModelsQuotaStatusHandler {
    fn op(&self) -> &str {
        OP_MODELS_QUOTA_STATUS
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn timeout(&self) -> Duration {
        Duration::from_millis(DEFAULT_MODELS_COMMAND_TIMEOUT_MS)
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let mctx = ModelsCommandContext::from_command_context(ctx);
            self.run(&mctx, params).await.map_err(AgentCommandError::from)
        })
    }
}

impl ModelsQuotaStatusHandler {
    async fn run(
        &self,
        ctx: &ModelsCommandContext,
        params: Value,
    ) -> Result<Value, ModelsCommandError> {
        if ctx.cancellation.is_cancelled() {
            return Err(ModelsCommandError::new(E_CANCELLED, "models.quota.status cancelled"));
        }
        let req: ModelsQuotaStatusParams = parse_params(params)?;
        let provider = validate_opt_filter("provider", req.provider.as_deref())?;
        let bucket_key = validate_opt_filter("bucket_key", req.bucket_key.as_deref())?;
        let snapshot_limit = req
            .snapshot_limit
            .unwrap_or(DEFAULT_SNAPSHOT_QUERY_LIMIT)
            .clamp(1, MAX_SNAPSHOT_QUERY_LIMIT);
        let include_snapshots = req.include_snapshots;
        let store = ctx.store.clone();
        let store_marks = ctx.store.clone();
        let now_ms = ctx.now_ms;
        let provider_marks = provider.clone();
        let bucket_key_q = bucket_key.clone();

        let (profiles, snapshots, active_model_ids) = tokio::task::spawn_blocking(
            move || -> Result<_, ModelsCommandError> {
                let (profiles, snapshots): (Vec<QuotaProfile>, Vec<QuotaSnapshot>) =
                    query_quota_profiles_and_snapshots(
                        store.as_ref(),
                        provider.as_deref(),
                        bucket_key_q.as_deref(),
                        include_snapshots,
                        snapshot_limit,
                    )
                    .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, e))?;
                let active_model_ids: Vec<String> = list_active_models(store.as_ref(), now_ms)
                    .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, e))?
                    .into_iter()
                    .filter(|r| {
                        provider
                            .as_deref()
                            .is_none_or(|p| r.record.provider.eq_ignore_ascii_case(p))
                    })
                    .map(|r| r.record.id)
                    .collect();
                Ok((profiles, snapshots, active_model_ids))
            },
        )
        .await
        .map_err(|e| {
            ModelsCommandError::new(E_HANDLER_FAILED, format!("models.quota.status join error: {e}"))
        })??;

        let marks_map = read_shared_quota_marks(&None, Some(&store_marks), &active_model_ids)
            .await
            .map_err(|e| ModelsCommandError::new(E_HANDLER_FAILED, e))?;
        let now_u64 = u64::try_from(now_ms.max(0)).unwrap_or(0);
        let marks: Vec<QuotaMark> = marks_map
            .into_values()
            .filter(|m| m.is_active(now_u64))
            .collect();

        let mut stale_profiles = 0usize;
        let mut blocked_profiles = 0usize;
        let profile_views: Vec<Value> = profiles
            .iter()
            .map(|p| {
                if p.is_stale_at(now_ms) {
                    stale_profiles += 1;
                }
                if p.active_block_until_ms(now_ms).is_some() {
                    blocked_profiles += 1;
                }
                build_quota_profile_view(p, now_ms)
            })
            .collect();

        Ok(redact_json(&json!({
            "ok": true,
            "now_ms": now_ms,
            "provider": provider_marks,
            "bucket_key": bucket_key,
            "total_profiles": profiles.len(),
            "stale_profiles": stale_profiles,
            "blocked_profiles": blocked_profiles,
            "profiles": profile_views,
            "snapshots": snapshots,
            "shared_marks": marks,
        })))
    }
}

/// Registers `models.refresh`, `models.list`, and `models.quota.status` into `registry`.
pub fn register_models_command_handlers(
    registry: &mut dyn CommandHandlerRegistry,
    backend: Option<Arc<dyn ModelsRefreshBackend>>,
) -> Result<(), String> {
    registry.register(Arc::new(ModelsRefreshHandler::new(backend)))?;
    registry.register(Arc::new(ModelsListHandler))?;
    registry.register(Arc::new(ModelsQuotaStatusHandler))?;
    Ok(())
}
