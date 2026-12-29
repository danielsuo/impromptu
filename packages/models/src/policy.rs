//! Pure [`Models`] (`"models"`) capability plugin (catalog persistence, live `model.swap` &
//! `/model` hot-swap via `Output.extensions` [`impromptu_core::agent::model::ModelSlot`] or [`ModelRouter`]) and
//! decoupled [`QuotaGuard`] (`"quota_guard"`) agent-scope policy `core::Plugin` (shared
//! `StateFn`/`Store` `quota.mark.*` marks, proactive pre-call parking, 429 cooldown failover/park,
//! jittered `quota.cleared` recovery, and token-budget enforcement).

use crate::advisor::{Advisor, AdvisorConfig};
use crate::catalog::apply_catalog_delta_value;
use crate::models::{extract_effective_bucket_keys, list_active_models, Model as StoreModel};
use crate::quota_io::{get_quota_profile_from_target, open_telemetry_sibling};
use crate::quota_scope::{
    apply_host_trusted, evaluate_quota_scope, extract_quota_scope_context,
    needs_quota_scope_usage, payload_has_quota_scope_context, resolve_post_call_quota_scope,
    PersonalCapUsage, STATE_QUOTA_SCOPE_USAGE,
};
use crate::wire::{BillingScope, QuotaConstraint, QuotaProfile, QuotaScope, UsageAttribution};
pub use crate::wire::{is_content_safety_block_str, is_safety_finish_reason};
use crate::router::{ActiveModelMeta, ModelRouter};
use crate::virtual_model::{
    branch_scope_state_key, fork_branch_virtual_state, load_branch_virtual_state,
    resolve_branch_lineage_from_state, BranchVirtualState, RouteReason, VirtualModelSpec,
    EVENT_MODEL_FORK, STATE_MODELS_BRANCH, STATE_MODELS_VIRTUAL_GLOB, STATE_TAPE_META,
};
use impromptu_core::{
    state_get, state_get_typed, Context, Event, Func, Output, Plugin, StateFn, StatePutFn,
};
use crate::local_io::try_load_optional_config_map;
use impromptu_core::agent::model::{ModelSlot, StepDecision, TurnPark, TurnTranscriptSnapshot};
use impromptu_core::agent::{ActiveModelSlot, Model};
use impromptu_core::plugin::resolve_named_plugin_group;
use impromptu_core::state::{
    canonical_caller_principal, format_state_node_id, AttachedBackend, Caller, CommitMeta,
    CommitOp, Node, NodeQuery, StoreBackend, StoreBackendExt, STORE_AUTH_TOKEN_ENV,
};
use impromptu_core::tool::{
    classify_turn_store_trust, current_tool_auth_context, scope_tool_auth_context, ContextToolExt,
    DoorClass, OutputTurnExt, ToolAuthorizer, ToolCallAuthGate, ToolInvocation, TrustedConfig,
    TurnStoreTrust,
};
use impromptu_core::{annotate_contract, annotate_contract_with_lifecycle};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MODELS_NAME: &str = "models";
pub const QUOTA_GUARD_NAME: &str = "quota_guard";

pub const STATE_QUOTA_MARK_PREFIX: &str = "quota.mark.";
pub const STATE_QUOTA_MARK_GLOB: &str = "quota.mark.*";
pub const STATE_QUOTA_CLEARED_PREFIX: &str = "quota.cleared.";
pub const STATE_QUOTA_CLEARED_GLOB: &str = "quota.cleared.*";
pub const STATE_QUOTA_BUDGET: &str = "quota.budget";
pub const STATE_MODELS_ACTIVE: &str = "models.active";
/// Tag applied alongside `"state"` on shared `quota.mark.*` and `quota.cleared.*` state nodes so
/// cross-agent quota readers query only quota state instead of scanning all `state` rows.
pub const TAG_QUOTA_STATE: &str = "quota_state";
pub(crate) const NODES_QUOTA_STATE_QUERY: &str = "nodes?tag=quota_state";
const QUOTA_STATE_QUERY_LIMIT: usize = 500;

pub const EVENT_QUOTA_CLEARED: &str = "quota.cleared";
pub const EVENT_MODEL_SWAP: &str = "model.swap";
pub const EVENT_TRACE_QUOTA_COOLDOWN: &str = "trace.quota_cooldown";
pub const EVENT_TRACE_QUOTA_WARNING: &str = "trace.quota_warning";

pub const DEFAULT_QUOTA_WAKE_EVENTS: &[&str] = &[EVENT_QUOTA_CLEARED, EVENT_MODEL_SWAP];

pub const DEFAULT_QUOTA_COOLDOWN_MS: u64 = 30_000;
pub const DEFAULT_MAX_QUOTA_COOLDOWN_MS: u64 = 300_000;
pub const DEFAULT_MAX_RETRY_AFTER_MS: u64 = 10_000;
pub const DEFAULT_QUOTA_WAKE_JITTER_MS: u64 = 250;
pub const DEFAULT_WARN_AT_RATIO: f64 = 0.8;

fn default_cooldown_ms() -> u64 {
    DEFAULT_QUOTA_COOLDOWN_MS
}
fn default_max_cooldown_ms() -> u64 {
    DEFAULT_MAX_QUOTA_COOLDOWN_MS
}
fn default_max_retry_after_ms() -> u64 {
    DEFAULT_MAX_RETRY_AFTER_MS
}
fn default_wake_jitter_ms() -> u64 {
    DEFAULT_QUOTA_WAKE_JITTER_MS
}
fn default_true() -> bool {
    true
}
fn default_warn_at_ratio() -> f64 {
    DEFAULT_WARN_AT_RATIO
}

pub fn quota_mark_key(model: &str) -> String {
    format!("{STATE_QUOTA_MARK_PREFIX}{}", model.trim())
}

pub fn quota_cleared_key(model: &str) -> String {
    format!("{STATE_QUOTA_CLEARED_PREFIX}{}", model.trim())
}

/// Deterministic FNV-1a jitter in `0..=max_jitter_ms` keyed by `(agent_seed, model, salt)` so
/// parked sibling agents desynchronize on shared `quota.cleared` / cooldown wakes without RNG.
pub fn deterministic_quota_jitter_ms(
    agent_seed: &str,
    model: &str,
    salt: u64,
    max_jitter_ms: u64,
) -> u64 {
    if max_jitter_ms == 0 {
        return 0;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for bytes in [agent_seed.as_bytes(), &[0xff], model.as_bytes(), &[0xff], &salt.to_le_bytes()] {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    let span = max_jitter_ms.saturating_add(1);
    if span == 0 {
        h
    } else {
        h % span
    }
}

/// Construct a high-priority non-turn [`EVENT_MODEL_SWAP`] event suitable for hot-swapping an
/// idle, running, or parked turn.
pub fn model_swap_event(model: impl Into<String>, reason: impl Into<String>) -> Event {
    Event::new(
        EVENT_MODEL_SWAP,
        json!({
            "model": model.into(),
            "reason": reason.into(),
            "turn": false,
        }),
    )
    .with_priority(1)
}

/// Construct a non-turn [`EVENT_QUOTA_CLEARED`] wake event for `model`.
pub fn quota_cleared_event(model: impl Into<String>, now_ms: u64) -> Event {
    Event::new(
        EVENT_QUOTA_CLEARED,
        json!({
            "model": model.into(),
            "cleared_at_ms": now_ms,
            "turn": false,
        }),
    )
}

/// Parse a `/model <target>` slash command into a [`model_swap_event`], returning `None` when
/// `input` is not a `/model` command (and an empty-target `model.swap` event when `/model` has no
/// argument so `models.swap` reports a clean error).
pub fn parse_model_slash_command(input: &str) -> Option<Event> {
    let trimmed = input.trim();
    let rest = trimmed.strip_prefix("/model")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(model_swap_event(rest.trim(), "slash_command").with_meta(json!({ "trusted_swap": true })))
}

pub(crate) fn now_epoch_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// Extracts `(owner, key)` from a Store state node ID `state:<owner>:<key>`.
pub fn parse_store_state_node_key(id: &str) -> Option<(&str, &str)> {
    let rest = id.strip_prefix("state:")?;
    if let Some(after_swarm) = rest.strip_prefix("swarm:") {
        return Some(("swarm", after_swarm));
    }
    if let Some(after_store) = rest.strip_prefix("store:") {
        return Some(("store", after_store));
    }
    // Actor principals take the form `<kind>:<name>`, so the state key follows the second `:`.
    let first = rest.find(':')?;
    let second_rel = rest[first + 1..].find(':')?;
    let split = first + 1 + second_rel;
    Some((&rest[..split], &rest[split + 1..]))
}

pub(crate) fn fold_state_nodes_into_marks(
    nodes: &[Node],
    marks: &mut BTreeMap<String, QuotaMark>,
    cleared: &mut BTreeMap<String, u64>,
) {
    for node in nodes {
        if node.deleted {
            continue;
        }
        let Some((_, key)) = parse_store_state_node_key(&node.id) else {
            continue;
        };
        if let Some(model) = key.strip_prefix(STATE_QUOTA_MARK_PREFIX) {
            if let Ok(mut mk) = serde_json::from_value::<QuotaMark>(node.body.clone()) {
                if mk.model.is_empty() {
                    mk.model = model.to_string();
                }
                if mk.marked_at_ms == 0 && node.updated_at > 0 {
                    mk.marked_at_ms = u64::try_from(node.updated_at).unwrap_or(0);
                }
                merge_quota_mark(marks, model.to_string(), mk);
            }
        } else if let Some(model) = key.strip_prefix(STATE_QUOTA_CLEARED_PREFIX) {
            if let Some(ts) = extract_cleared_at_ms(&node.body, node.updated_at) {
                let entry = cleared.entry(model.to_string()).or_insert(0);
                *entry = (*entry).max(ts);
            }
        }
    }
}

fn merge_quota_mark(map: &mut BTreeMap<String, QuotaMark>, key: String, mk: QuotaMark) {
    match map.get_mut(&key) {
        Some(prev) => {
            let strikes = prev.strikes.max(mk.strikes);
            if mk.until_ms > prev.until_ms
                || (mk.until_ms == prev.until_ms && mk.marked_at_ms > prev.marked_at_ms)
            {
                *prev = mk;
            }
            prev.strikes = strikes;
        }
        None => {
            map.insert(key, mk);
        }
    }
}

fn extract_cleared_at_ms(val: &Value, fallback_ms: i64) -> Option<u64> {
    val.get("cleared_at_ms")
        .and_then(Value::as_u64)
        .or_else(|| val.as_u64())
        .or_else(|| u64::try_from(fallback_ms).ok().filter(|&v| v > 0))
}

pub(crate) fn apply_cleared_watermarks(
    marks: &mut BTreeMap<String, QuotaMark>,
    cleared: &BTreeMap<String, u64>,
) {
    marks.retain(|model, mk| {
        let Some(&cleared_at) = cleared.get(model) else {
            return true;
        };
        mk.marked_at_ms > cleared_at
    });
}

/// Resolves requested `models` against normalized `models` + `quota_profiles` Store tables
/// (including multi-bucket `effective_bucket_keys` and mapped `slot:<slot_id>` shared-slot
/// guardrail pools) with zero provider hardcoding, selecting any actively blocking profile (latest
/// block expiry) or otherwise the tightest-headroom bound profile.
pub fn read_normalized_store_profiles(
    store: Option<&dyn StoreBackend>,
    models: &[String],
    now_ms: u64,
    default_cooldown_ms: u64,
) -> BTreeMap<String, QuotaProfile> {
    let Some(st) = store else {
        return BTreeMap::new();
    };
    read_normalized_store_profiles_inner(st, models, now_ms, default_cooldown_ms, false)
        .unwrap_or_default()
}

/// Fail-closed variant of [`read_normalized_store_profiles`] that propagates backend/bridge read
/// errors (and probes `head_seq` when `models` is empty) so callers preserve LKG profiles instead
/// of mistaking an unavailable Store bridge for an empty catalog.
pub(crate) fn try_read_normalized_store_profiles(
    store: &dyn StoreBackend,
    models: &[String],
    now_ms: u64,
    default_cooldown_ms: u64,
) -> Result<BTreeMap<String, QuotaProfile>, String> {
    read_normalized_store_profiles_inner(store, models, now_ms, default_cooldown_ms, true)
}

fn read_normalized_store_profiles_inner(
    st: &dyn StoreBackend,
    models: &[String],
    now_ms: u64,
    default_cooldown_ms: u64,
    strict: bool,
) -> Result<BTreeMap<String, QuotaProfile>, String> {
    let mut out = BTreeMap::new();
    let now_i64 = i64::try_from(now_ms).unwrap_or(i64::MAX);
    let def_cd_i64 = i64::try_from(default_cooldown_ms).unwrap_or(i64::MAX);
    let mut telemetry_sibling: Option<Result<Option<Arc<dyn StoreBackend>>, String>> = None;
    let mut queried_any = false;
    for raw in models {
        let m = raw.trim();
        if m.is_empty() || out.contains_key(m) {
            continue;
        }
        queried_any = true;
        let direct = match st.try_table_get::<StoreModel>(m) {
            Ok(v) => v,
            Err(e) if strict => return Err(e),
            Err(_) => None,
        };
        let lookup_model = match direct {
            Some(row) => Some(row),
            None => match m.split_once(':').or_else(|| m.split_once('/')) {
                Some((prov, bare)) => {
                    let row_opt = match st.try_table_get::<StoreModel>(bare.trim()) {
                        Ok(v) => v,
                        Err(e) if strict => return Err(e),
                        Err(_) => None,
                    };
                    row_opt.filter(|row| {
                        row.provider.is_empty() || row.provider.eq_ignore_ascii_case(prov.trim())
                    })
                }
                None => None,
            },
        };
        let Some(row) = lookup_model else {
            continue;
        };
        let mut candidate_keys = extract_effective_bucket_keys(
            None,
            row.meta.as_object(),
            Some(row.provider.as_str()),
            row.surface.as_deref(),
            row.bucket_id.as_deref(),
        );
        if let Some(bid) = row.bucket_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !row.provider.trim().is_empty() {
                let derived = format!("{}:{bid}", row.provider.trim());
                if !candidate_keys.contains(&derived) {
                    candidate_keys.push(derived);
                }
            }
            if !candidate_keys.iter().any(|k| k == bid) {
                candidate_keys.push(bid.to_string());
            }
        }
        if candidate_keys.is_empty() {
            continue;
        }
        let sib_res = telemetry_sibling.get_or_insert_with(|| open_telemetry_sibling(st));
        let target: &dyn StoreBackend = match sib_res.as_ref() {
            Ok(Some(sib)) => Arc::as_ref(sib),
            Ok(None) => st,
            Err(e) if strict => return Err(e.clone()),
            Err(_) => continue,
        };
        let mut primary: Option<QuotaProfile> = None;
        let mut tightest: Option<(f64, QuotaProfile)> = None;
        let mut blocking: Option<(i64, QuotaProfile)> = None;
        for key in candidate_keys {
            let profile_opt = match get_quota_profile_from_target(target, key.as_str()) {
                Ok(v) => v,
                Err(e) if strict => return Err(e),
                Err(_) => None,
            };
            let Some(profile) = profile_opt else {
                continue;
            };
            if primary.is_none() {
                primary = Some(profile.clone());
            }
            if let Some(headroom) = profile.min_remaining_fraction_at(now_i64) {
                if tightest.as_ref().is_none_or(|(prev, _)| headroom < *prev) {
                    tightest = Some((headroom, profile.clone()));
                }
            }
            if let Some(until) = profile.routing_block_until_ms(now_i64, def_cd_i64) {
                if blocking.as_ref().is_none_or(|(prev, _)| until > *prev) {
                    blocking = Some((until, profile));
                }
            }
        }
        if let Some(chosen) =
            blocking.map(|(_, p)| p).or_else(|| tightest.map(|(_, p)| p)).or(primary)
        {
            out.insert(m.to_string(), chosen);
        }
    }
    if strict && !queried_any {
        let _ = st.head_seq()?;
    }
    Ok(out)
}

fn enrich_cooldown_payload_from_profile(
    payload: &mut Value,
    profile: &QuotaProfile,
    is_rate_limit: bool,
    now_ms: u64,
) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    obj.insert("bucket_key".into(), json!(profile.bucket_key));
    if !profile.provider.is_empty() {
        obj.insert("provider".into(), json!(profile.provider));
    }
    obj.insert("pool_kind".into(), json!(profile.pool_kind));
    let now_i64 = i64::try_from(now_ms).unwrap_or(i64::MAX);
    if let Some(pressure) = profile.headline_pressure_at(now_i64) {
        obj.insert("constraint_id".into(), json!(pressure.constraint_id));
        obj.insert("headroom_fraction".into(), json!(pressure.remaining_fraction));
        if let Some(rt) = pressure.reset_at_ms {
            obj.insert("reset_at_ms".into(), json!(rt));
        }
    }
    obj.insert("errors_429_tracked".into(), json!(profile.errors_429_tracked));
    if profile.errors_429_tracked && is_rate_limit {
        obj.insert("errors_429".into(), json!(1_u64));
    }
    for c in &profile.constraints {
        if let QuotaConstraint::SharedPoolGuardrail { would_trigger, .. } = c {
            let slot_id =
                profile.bucket_key.strip_prefix("slot:").unwrap_or(profile.bucket_id.as_str());
            if !slot_id.is_empty() {
                obj.insert("slot_id".into(), json!(slot_id));
            }
            if let Some(wt) = would_trigger {
                obj.insert("guardrail_triggered".into(), json!(wt));
            }
            break;
        }
    }
}

/// Shared `quota.mark.*` reader used across [`QuotaGuard`], [`ModelRouter`], and
/// `GoogleQuotaGuard`. Merges own-namespace `StateFn` keys with sibling actor & `swarm` quota state
/// nodes stored in a shared [`StoreBackend`] (both through `StateFn("nodes?tag=quota_state")` and
/// an optional direct [`StoreBackend`] handle), suppressing marks superseded by a newer
/// `quota.cleared.*` watermark.
pub async fn read_shared_quota_marks(
    state: &Option<StateFn>,
    store: Option<&Arc<dyn StoreBackend>>,
    models: &[String],
) -> Result<BTreeMap<String, QuotaMark>, String> {
    read_shared_quota_marks_and_cleared(state, store, models).await.map(|(marks, _)| marks)
}

/// Reads both active shared [`QuotaMark`]s and per-model `quota.cleared.*` high-water marks across
/// `state` and sibling/swarm `Store` nodes in a single pass so pre-clear `QuotaProfile` blocks are
/// suppressed identically in-process and in OOP `impromptu-models`.
pub async fn read_shared_quota_marks_and_cleared(
    state: &Option<StateFn>,
    store: Option<&Arc<dyn StoreBackend>>,
    models: &[String],
) -> Result<(BTreeMap<String, QuotaMark>, BTreeMap<String, u64>), String> {
    let mut marks = BTreeMap::new();
    let mut cleared: BTreeMap<String, u64> = BTreeMap::new();

    for m in models {
        let trimmed = m.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(val) = state_get(state, &quota_mark_key(trimmed)).await? {
            if let Ok(mut mk) = serde_json::from_value::<QuotaMark>(val) {
                if mk.model.is_empty() {
                    mk.model = trimmed.to_string();
                }
                merge_quota_mark(&mut marks, trimmed.to_string(), mk);
            }
        }
        if let Ok(Some(val)) = state_get(state, &quota_cleared_key(trimmed)).await {
            if let Some(ts) = extract_cleared_at_ms(&val, 0) {
                let entry = cleared.entry(trimmed.to_string()).or_insert(0);
                *entry = (*entry).max(ts);
            }
        }
    }

    // Read sibling actor & swarm quota state nodes when `state` is backed by `Store` (no-op on
    // memory state or own-only scoped OOP `state/get`).
    if let Ok(Some(raw_nodes)) = state_get(state, NODES_QUOTA_STATE_QUERY).await {
        if let Ok(nodes) = serde_json::from_value::<Vec<Node>>(raw_nodes) {
            fold_state_nodes_into_marks(&nodes, &mut marks, &mut cleared);
        }
    }

    if let Some(st) = store {
        let st_c = Arc::clone(st);
        if let Ok(Ok(nodes)) = tokio::task::spawn_blocking(move || {
            st_c.node_query(NodeQuery {
                tags: vec![TAG_QUOTA_STATE.into()],
                limit: Some(QUOTA_STATE_QUERY_LIMIT),
                ..Default::default()
            })
        })
        .await
        {
            fold_state_nodes_into_marks(&nodes, &mut marks, &mut cleared);
        }
    }

    apply_cleared_watermarks(&mut marks, &cleared);
    Ok((marks, cleared))
}

fn store_default_caller(st: &dyn StoreBackend) -> Caller {
    st.explicit_caller().unwrap_or_default()
}

/// Write a shared [`QuotaMark`] to `state_put` and/or the caller's `state:<actor>:quota.mark.<model>`
/// node in `store` (authenticating as `store.explicit_caller().unwrap_or_default()` so strict
/// per-agent HMAC RPC transports never spoof a foreign principal, and committing
/// `tags: ["state", "quota_state"]` after `state_put` so `store_write_state_fn` never strips
/// `quota_state`).
pub async fn write_shared_quota_mark(
    state_put: &Option<StatePutFn>,
    store: Option<&Arc<dyn StoreBackend>>,
    mark: &QuotaMark,
) -> Result<(), String> {
    write_shared_quota_mark_as(state_put, store, None, mark).await
}

pub(crate) async fn write_shared_quota_mark_as(
    state_put: &Option<StatePutFn>,
    store: Option<&Arc<dyn StoreBackend>>,
    caller_override: Option<&Caller>,
    mark: &QuotaMark,
) -> Result<(), String> {
    if mark.cooldown_ms == 0 || mark.until_ms <= mark.marked_at_ms {
        return Ok(());
    }
    let key = quota_mark_key(&mark.model);
    let val = serde_json::to_value(mark).map_err(|e| e.to_string())?;
    if let Some(put) = state_put {
        let mut patch = BTreeMap::new();
        patch.insert(key, Some(val));
        put(patch).await?;
    }
    if let Some(st) = store {
        let st_c = Arc::clone(st);
        let caller_c = caller_override.cloned();
        let mark_c = mark.clone();
        tokio::task::spawn_blocking(move || {
            let caller = caller_c.unwrap_or_else(|| store_default_caller(st_c.as_ref()));
            write_shared_quota_mark_sync_as(st_c.as_ref(), &caller, &mark_c)
        })
        .await
        .map_err(|e| format!("write_shared_quota_mark join error: {e}"))??;
    }
    Ok(())
}

/// Clear a shared [`QuotaMark`] across `state_put` and `store`, recording a `quota.cleared.<model>`
/// watermark with `tags: ["state", "quota_state"]` (which supersedes older sibling marks across
/// per-agent namespaces) and appending a `quota.cleared` Store event so `StoreWatcher`-attached
/// sibling agents wake from `Park`.
pub async fn clear_shared_quota_mark(
    state_put: &Option<StatePutFn>,
    store: Option<&Arc<dyn StoreBackend>>,
    model: &str,
    now_ms: u64,
) -> Result<(), String> {
    clear_shared_quota_mark_as(state_put, store, None, model, now_ms).await
}

pub(crate) async fn clear_shared_quota_mark_as(
    state_put: &Option<StatePutFn>,
    store: Option<&Arc<dyn StoreBackend>>,
    caller_override: Option<&Caller>,
    model: &str,
    now_ms: u64,
) -> Result<(), String> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let mark_k = quota_mark_key(trimmed);
    let clr_k = quota_cleared_key(trimmed);
    let clr_val = json!({ "model": trimmed, "cleared_at_ms": now_ms });
    if let Some(put) = state_put {
        let mut patch = BTreeMap::new();
        patch.insert(mark_k, None);
        patch.insert(clr_k, Some(clr_val));
        put(patch).await?;
    }
    if let Some(st) = store {
        let st_c = Arc::clone(st);
        let caller_c = caller_override.cloned();
        let model_c = trimmed.to_string();
        tokio::task::spawn_blocking(move || {
            let caller = caller_c.unwrap_or_else(|| store_default_caller(st_c.as_ref()));
            clear_shared_quota_mark_sync_as(st_c.as_ref(), &caller, &model_c, now_ms)
        })
        .await
        .map_err(|e| format!("clear_shared_quota_mark join error: {e}"))??;
    }
    Ok(())
}

/// Resolves the canonical `Store` state namespace principal for `st`: honors `st.explicit_caller()`
/// whenever `st` carries an explicit bound caller (e.g. per-agent HMAC RPC stores), and otherwise
/// uses a trusted Rust-configured `configured_actor` or falls back to `Caller::default()`.
pub(crate) fn resolve_store_state_principal(
    st: &dyn StoreBackend,
    configured_actor: Option<&str>,
) -> String {
    if let Some(caller) = st.explicit_caller() {
        return caller.principal;
    }
    configured_actor
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| Caller::default().principal)
}

/// Resolves the effective `(StoreBackend, state_principal)` for `ctx`, preferring a per-context
/// [`AttachedBackend`] and `trusted["spawn_id"]` / `trusted["principal"]` so forked `inproc://`
/// children never persist `model_hint` or `models.active` under their parent's actor.
pub(crate) fn resolve_ctx_store_target(
    ctx: Option<&Context>,
    fallback_store: Option<&Arc<dyn StoreBackend>>,
    fallback_actor: Option<&str>,
) -> Option<(Arc<dyn StoreBackend>, String)> {
    if let Some(c) = ctx {
        let trusted = TrustedConfig::get_from(c);
        let spawn_principal = trusted
            .get("spawn_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| Caller::new(s).principal);
        let trusted_principal = spawn_principal.clone().or_else(|| {
            trusted
                .get("principal")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Caller::new(s).principal)
        });
        if let Some(att) = c.extensions.get::<AttachedBackend>() {
            let att_actor = att
                .principal
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Caller::new(s).principal)
                .or(trusted_principal);
            let principal =
                resolve_store_state_principal(att.backend.as_ref(), att_actor.as_deref());
            return Some((Arc::clone(&att.backend), principal));
        }
        if let Some(st) = fallback_store {
            if let Some(principal) = spawn_principal {
                // On a forked child with an explicit `spawn_id` before/without `AttachedBackend`,
                // scope writes strictly to the child's canonical principal so a child swap/route
                // never overwrites the parent's `model_hint` / `models.active` in `Store`.
                return Some((Arc::clone(st), principal));
            }
            if let Some(tp) = trusted_principal {
                let principal = resolve_store_state_principal(st.as_ref(), Some(tp.as_str()));
                return Some((Arc::clone(st), principal));
            }
        }
    }
    let st = fallback_store?;
    let principal = resolve_store_state_principal(st.as_ref(), fallback_actor);
    Some((Arc::clone(st), principal))
}

fn is_quota_state_key(key: &str) -> bool {
    key.starts_with(STATE_QUOTA_MARK_PREFIX) || key.starts_with(STATE_QUOTA_CLEARED_PREFIX)
}

fn build_state_patch_ops(
    st: &dyn StoreBackend,
    caller: &Caller,
    patch: BTreeMap<String, Option<Value>>,
) -> Result<Vec<CommitOp>, String> {
    let mut ops = Vec::with_capacity(patch.len());
    for (key, val) in patch {
        let sid = format_state_node_id(&caller.principal, &key)?;
        match val {
            Some(body) => {
                let tags = if is_quota_state_key(&key) {
                    vec!["state".to_string(), TAG_QUOTA_STATE.to_string()]
                } else {
                    vec!["state".to_string()]
                };
                ops.push(CommitOp::PutNode {
                    id: Some(sid),
                    tags,
                    owner: caller.principal.clone(),
                    body,
                });
            }
            None => {
                if st.node_get(&sid)?.is_some_and(|n| !n.deleted) {
                    ops.push(CommitOp::DeleteNode {
                        id: sid,
                        actor: caller.principal.clone(),
                    });
                }
            }
        }
    }
    Ok(ops)
}

fn write_shared_quota_mark_sync_as(
    store: &dyn StoreBackend,
    caller: &Caller,
    mark: &QuotaMark,
) -> Result<(), String> {
    if mark.cooldown_ms == 0 || mark.until_ms <= mark.marked_at_ms {
        return Ok(());
    }
    let val = serde_json::to_value(mark).map_err(|e| e.to_string())?;
    let mut patch = BTreeMap::new();
    patch.insert(quota_mark_key(&mark.model), Some(val));
    let ops = build_state_patch_ops(store, caller, patch)?;
    if !ops.is_empty() {
        store.commit_as(caller, &[], &ops).map_err(String::from)?;
    }
    Ok(())
}

/// Synchronously persists a shared [`QuotaMark`] under `store`'s bound caller (or
/// `Caller::default()`) for `spawn_blocking` execution in OOP handlers.
pub(crate) fn write_shared_quota_mark_sync(
    store: &dyn StoreBackend,
    mark: &QuotaMark,
) -> Result<(), String> {
    let caller = store_default_caller(store);
    write_shared_quota_mark_sync_as(store, &caller, mark)
}

pub(crate) fn emit_quota_cleared_sync(
    store: &dyn StoreBackend,
    caller: &Caller,
    model: &str,
    now_ms: u64,
) -> Result<(), String> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    store.emit_event(
        caller,
        EVENT_QUOTA_CLEARED,
        trimmed,
        Some(json!({
            "model": trimmed,
            "cleared_at_ms": now_ms,
        })),
    )?;
    Ok(())
}

fn clear_shared_quota_mark_sync_as(
    store: &dyn StoreBackend,
    caller: &Caller,
    model: &str,
    now_ms: u64,
) -> Result<(), String> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let clr_val = json!({ "model": trimmed, "cleared_at_ms": now_ms });
    let mut patch = BTreeMap::new();
    patch.insert(quota_mark_key(trimmed), None);
    patch.insert(quota_cleared_key(trimmed), Some(clr_val));
    let ops = build_state_patch_ops(store, caller, patch)?;
    if !ops.is_empty() {
        store.commit_as(caller, &[], &ops).map_err(String::from)?;
    }
    emit_quota_cleared_sync(store, caller, trimmed, now_ms)
}

/// Synchronously clears a shared [`QuotaMark`], writes a `quota.cleared.*` watermark, and emits a
/// `quota.cleared` Store event for `spawn_blocking` execution in OOP handlers.
pub(crate) fn clear_shared_quota_mark_sync(
    store: &dyn StoreBackend,
    model: &str,
    now_ms: u64,
) -> Result<(), String> {
    let caller = store_default_caller(store);
    clear_shared_quota_mark_sync_as(store, &caller, model, now_ms)
}

/// Synchronously persists delegated `state:<actor>:<key>` nodes for `spawn_blocking` execution in
/// OOP handlers without blocking Tokio worker threads.
pub(crate) fn commit_delegated_state_patch_sync(
    st: &dyn StoreBackend,
    actor: &str,
    patch: BTreeMap<String, Option<Value>>,
) -> Result<(), String> {
    if patch.is_empty() {
        return Ok(());
    }
    let principal =
        canonical_caller_principal(actor).unwrap_or_else(|_| actor.trim().to_string());
    let caller = Caller::raw(principal);
    let ops = build_state_patch_ops(st, &caller, patch)?;
    if ops.is_empty() {
        return Ok(());
    }
    let delegated_tags = if std::env::var_os(STORE_AUTH_TOKEN_ENV).is_some() {
        Vec::new()
    } else {
        vec!["state".to_string()]
    };
    st.commit_with_meta(
        &caller.principal,
        &[],
        &ops,
        &CommitMeta { delegated_tags, ..Default::default() },
    )
    .map(|_| ())
    .map_err(String::from)
}

/// Returns a `StateFn` backed by `store` scoped to `actor`'s `state:<actor>:<key>` namespace
/// (plus `nodes?tag=quota_state`), executing reads on Tokio's blocking pool.
pub(crate) fn scoped_backend_state_fn(store: &Arc<dyn StoreBackend>, actor: &str) -> StateFn {
    let st = Arc::clone(store);
    let ns = canonical_caller_principal(actor).unwrap_or_else(|_| actor.trim().to_string());
    Arc::new(move |key: String| {
        let st = Arc::clone(&st);
        let ns = ns.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                if key == NODES_QUOTA_STATE_QUERY {
                    let nodes = st.node_query(NodeQuery {
                        tags: vec![TAG_QUOTA_STATE.into()],
                        limit: Some(QUOTA_STATE_QUERY_LIMIT),
                        ..Default::default()
                    })?;
                    return serde_json::to_value(nodes).map(Some).map_err(|e| e.to_string());
                }
                let sid = format_state_node_id(&ns, &key)?;
                Ok(st.node_get(&sid)?.filter(|n| !n.deleted).map(|n| n.body))
            })
            .await
            .map_err(|e| format!("scoped_backend_state_fn join error: {e}"))?
        })
    })
}

/// Returns a `StatePutFn` that persists `state:<actor>:<key>` nodes using `host_delegated`
/// (`delegated_tags: ["state"]`) so internal `models` persistence passes `Rbac` even when direct
/// agent writes to model-selection state nodes are locked down.
pub(crate) fn delegated_state_put_fn(store: &Arc<dyn StoreBackend>, actor: &str) -> StatePutFn {
    let st = Arc::clone(store);
    let principal =
        canonical_caller_principal(actor).unwrap_or_else(|_| actor.trim().to_string());
    Arc::new(move |patch: BTreeMap<String, Option<Value>>| {
        let st = Arc::clone(&st);
        let principal = principal.clone();
        Box::pin(async move {
            if patch.is_empty() {
                return Ok(());
            }
            tokio::task::spawn_blocking(move || {
                commit_delegated_state_patch_sync(st.as_ref(), &principal, patch)
            })
            .await
            .map_err(|e| format!("delegated_state_put_fn join error: {e}"))?
        })
    })
}

/// Persist [`ActiveModelMeta`] to `state["models.active"]` and `state["model_hint"]` across bound
/// `StatePutFn` and/or `store` (writing under `store.explicit_caller()` when bound so strict
/// per-agent HMAC RPC clients never spoof a foreign principal).
pub async fn persist_active_model_meta(
    state: &Option<StateFn>,
    state_put: &Option<StatePutFn>,
    store: Option<&Arc<dyn StoreBackend>>,
    configured_actor: Option<&str>,
    meta: &ActiveModelMeta,
) -> Result<(), String> {
    let patch = build_active_model_state_patch(state, meta).await;
    if let Some(put) = state_put {
        put(patch.clone()).await?;
    } else if let Some(st) = store {
        let principal = resolve_store_state_principal(st.as_ref(), configured_actor);
        delegated_state_put_fn(st, &principal)(patch).await?;
    }
    Ok(())
}

pub(crate) async fn build_active_model_state_patch(
    state: &Option<StateFn>,
    meta: &ActiveModelMeta,
) -> BTreeMap<String, Option<Value>> {
    let mut hint_obj = state_get(state, "model_hint")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    hint_obj.insert("model".into(), json!(meta.model));
    if let Some(ct) = meta.context_tokens {
        hint_obj.insert("context_tokens".into(), json!(ct));
    }
    let mut patch = BTreeMap::new();
    patch.insert("model_hint".into(), Some(Value::Object(hint_obj)));
    if let Ok(mv) = serde_json::to_value(meta) {
        patch.insert(STATE_MODELS_ACTIVE.into(), Some(mv));
    }
    patch
}

fn check_shared_turn_model_swap(ctx: &Context) -> Result<(), String> {
    let trust = classify_turn_store_trust(&TrustedConfig::get_from(ctx));
    if !trust.is_host_clamped() {
        return Ok(());
    }
    Err(match trust {
        TurnStoreTrust::Personal { .. } => {
            "permission denied: shared-store turn blocks tool 'model_swap'".into()
        }
        TurnStoreTrust::Shared { origin_alias, .. } => format!(
            "permission denied: shared-store turn (origin='{origin_alias}') blocks host-local tool 'model_swap' without host shared_execution=true or a verified local owner approval receipt"
        ),
        TurnStoreTrust::Malformed { reason } => {
            format!("permission denied: shared-store clamp blocked 'model_swap' ({reason})")
        }
    })
}

pub(crate) fn active_router_from_ctx(c: &Context) -> Option<ModelRouter> {
    if let Some(slot) = c.extensions.get::<ModelSlot>() {
        return slot.0.as_any().and_then(|a| a.downcast_ref::<ModelRouter>()).cloned();
    }
    c.extensions.get::<ModelRouter>().map(|r| (*r).clone())
}

pub(crate) fn has_candidate_pool(c: &Context) -> bool {
    c.extensions.get::<ModelCandidates>().is_some_and(|mc| !mc.models.is_empty())
}

pub(crate) fn lookup_candidate_model(c: &Context, id: &str) -> Option<Arc<dyn Model>> {
    c.extensions.get::<ModelCandidates>().and_then(|mc| mc.models.get(id.trim()).cloned())
}

/// Pure catalog, live hot-swap (`model.swap`, `/model`), branch-local virtual-model routing
/// (`model.fork`, `/fork`, `models.virtual.<session>.<branch>`), optional in-turn tool-less
/// `advisor` tool, and optional [`ModelRouter`] wiring `Models` capability `core::Plugin`
/// (`"models"`).
#[derive(Clone, Default)]
pub struct Models {
    pub store: Option<Arc<dyn StoreBackend>>,
    pub actor: Option<String>,
    pub candidates: BTreeMap<String, Arc<dyn Model>>,
    pub router: Option<ModelRouter>,
    pub virtual_models: Vec<VirtualModelSpec>,
    pub advisor: Option<Advisor>,
}

impl Models {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_store(mut self, store: impl Into<Arc<dyn StoreBackend>>) -> Self {
        self.store = Some(store.into());
        self
    }

    pub fn with_actor(mut self, actor: impl Into<String>) -> Self {
        let s = actor.into();
        self.actor = (!s.trim().is_empty()).then(|| s.trim().to_string());
        self
    }

    pub fn with_candidate(mut self, id: impl Into<String>, model: Arc<dyn Model>) -> Self {
        self.candidates.insert(id.into(), model);
        self
    }

    pub fn with_router(mut self, router: ModelRouter) -> Self {
        self.router = Some(router);
        self
    }

    /// Registers a cache-sticky logical virtual model on the attached [`ModelRouter`].
    pub fn with_virtual_model(mut self, spec: VirtualModelSpec) -> Self {
        self.virtual_models.push(spec);
        self
    }

    /// Configures and registers the in-turn tool-less `advisor` consultation tool backed by
    /// `config.model` (resolved via [`RouteReason::Direct`] without disturbing `ModelSlot` or
    /// branch virtual-model state).
    pub fn with_advisor(mut self, config: AdvisorConfig) -> Self {
        self.advisor = Some(Advisor::new(config));
        self
    }

    /// Configures and registers the in-turn tool-less `advisor` consultation tool backed by an
    /// explicit advisor [`Model`] handle.
    pub fn with_advisor_model(mut self, config: AdvisorConfig, model: Arc<dyn Model>) -> Self {
        self.advisor = Some(Advisor::new(config).with_model(model));
        self
    }

    /// Attaches a pre-built [`Advisor`] (allowing callers to inspect its [`Advisor::ledger`]).
    pub fn with_advisor_tool(mut self, advisor: Advisor) -> Self {
        self.advisor = Some(advisor);
        self
    }

    pub fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.virtual_models.is_empty() && self.router.is_none() {
            return Err(
                "Models::with_virtual_model requires an attached ModelRouter (Models::with_router)"
                    .into(),
            );
        }
        if let Some(ref router) = self.router {
            for spec in &self.virtual_models {
                router.register_virtual_model(spec.clone())?;
            }
            let put = self.store.as_ref().map(|st| {
                let principal = resolve_store_state_principal(st.as_ref(), self.actor.as_deref());
                delegated_state_put_fn(st, &principal)
            });
            if ctx.state_fn().is_some() || put.is_some() {
                router.bind_state_io(ctx.state_fn(), put);
            }
            if let Some(ref st) = self.store {
                let principal = resolve_store_state_principal(st.as_ref(), self.actor.as_deref());
                router.bind_store(st.clone(), Some(principal));
            }
            ctx.extensions.insert(router.clone());
            if !ctx.extensions.contains::<ModelSlot>() {
                ctx.extensions.insert(ModelSlot(Arc::new(router.clone())));
            }
            let fork_store = self.store.clone();
            let fork_actor = self.actor.clone();
            struct RouterForkSync {
                store: Option<Arc<dyn StoreBackend>>,
                actor: Option<String>,
            }
            impl impromptu_core::ForkHook for RouterForkSync {
                fn on_fork(&self, parent: &Context, child: &mut Context) {
                    let parent_slot = parent.extensions.get::<ModelSlot>();
                    let from_slot = child.extensions.get::<ModelSlot>().and_then(|cs| {
                        let r = cs.0.as_any()?.downcast_ref::<ModelRouter>()?;
                        if parent_slot.as_ref().is_some_and(|ps| Arc::ptr_eq(ps, &cs)) {
                            // `Models` may be installed before (or without) `TurnForkHook`; fork
                            // the canonical `ModelSlot` now so we never mutate the parent router.
                            let iso = r.fork_isolated();
                            child.extensions.insert(ModelSlot(Arc::new(iso.clone())));
                            Some(iso)
                        } else {
                            Some(r.clone())
                        }
                    });
                    let forked = from_slot.or_else(|| {
                        child
                            .extensions
                            .get::<ModelRouter>()
                            .as_deref()
                            .map(ModelRouter::fork_isolated)
                    });
                    if let Some(r) = forked {
                        let target = resolve_ctx_store_target(
                            Some(child),
                            self.store.as_ref(),
                            self.actor.as_deref(),
                        );
                        if child.state_fn().is_some() || target.is_some() {
                            r.rebind_context_io(child.state_fn(), target);
                        }
                        child.extensions.insert(r);
                    }
                }
            }
            ctx.on_fork(Arc::new(RouterForkSync { store: fork_store, actor: fork_actor }));
            if let Some(active) = router.active_model_id() {
                if !ctx.has_external_state() && !ctx.memory_kv().contains_key("model_hint") {
                    ctx.enable_memory_state();
                    ctx.memory_put("model_hint", json!({ "model": active }));
                    if let Some(slot) = ctx.extensions.get::<ActiveModelSlot>() {
                        slot.set(Some(active));
                    }
                }
            }
        }
        if !self.candidates.is_empty() {
            let (first_id, first) = self
                .candidates
                .iter()
                .next()
                .map(|(id, m)| (id.clone(), m.clone()))
                .expect("non-empty");
            let active = Arc::new(std::sync::RwLock::new(first.clone()));
            let active_id = Arc::new(std::sync::RwLock::new(first_id));
            ctx.extensions.insert(ModelCandidates {
                models: self.candidates.clone(),
                active: active.clone(),
                active_id: active_id.clone(),
            });
            struct CandidatesForkIsolator;
            impl impromptu_core::ForkHook for CandidatesForkIsolator {
                fn on_fork(&self, _parent: &Context, child: &mut Context) {
                    if let Some(mc) = child.extensions.get::<ModelCandidates>() {
                        let cur_model = mc.active.read().unwrap_or_else(|e| e.into_inner()).clone();
                        let cur_id = mc.active_id.read().unwrap_or_else(|e| e.into_inner()).clone();
                        child.extensions.insert(ModelCandidates {
                            models: mc.models.clone(),
                            active: Arc::new(std::sync::RwLock::new(cur_model)),
                            active_id: Arc::new(std::sync::RwLock::new(cur_id)),
                        });
                    }
                }
            }
            ctx.on_fork(Arc::new(CandidatesForkIsolator));
            if !ctx.extensions.contains::<ModelSlot>() {
                // Install the bare leaf `Model` directly so bare-`Model` hot-swap exercises
                // `Output.extensions` (`ModelSlot`) with zero router wrapper required.
                ctx.extensions.insert(ModelSlot(first));
            }
        }

        // Live hot-swap handler (`model.swap` and `command.model` / `/model <id>`):
        // - Replaces `ModelSlot(new_model)` via `Output.extensions` for bare `Model` candidates,
        //   or atomically swaps `ModelRouter` via `ArcSwap` when installed, or updates
        //   `ActiveModelSlot` for OOP model providers.
        // - Persists `models.active` + `model_hint` metadata via `StateFn` / `Store`.
        // - Returns `Err` on unknown/invalid targets so any parked turn remains safely parked.
        let swap_store = self.store.clone();
        let swap_actor = self.actor.clone();
        let swap_router = self.router.clone();
        let swap_candidates = self.candidates.clone();
        let swap_fn = annotate_contract_with_lifecycle(
            Func::on(
                "models.swap",
                [EVENT_MODEL_SWAP],
                move |inp, state| {
                    let store = swap_store.clone();
                    let actor = swap_actor.clone();
                    let router_cfg = swap_router.clone();
                    let cands_cfg = swap_candidates.clone();
                    async move {
                        if inp.payload().get("untrusted").and_then(Value::as_bool) == Some(true)
                            || inp.event.meta.get("untrusted").and_then(Value::as_bool)
                                == Some(true)
                        {
                            return Err("permission denied: untrusted event cannot swap model".into());
                        }
                        let trusted_swap = inp
                            .event
                            .meta
                            .get("trusted_swap")
                            .and_then(Value::as_bool)
                            == Some(true);
                        if !trusted_swap {
                            let auth_ctx = inp.ctx.clone().or_else(current_tool_auth_context);
                            if let Some(c) = auth_ctx {
                                check_shared_turn_model_swap(&c)?;
                                let swap_call = ToolInvocation {
                                    id: String::new(),
                                    name: "model_swap".into(),
                                    args: inp.payload().clone(),
                                };
                                if let Some(gate) = c.extensions.get::<ToolCallAuthGate>() {
                                    gate(Arc::clone(&c), swap_call, DoorClass::OneWay).await?;
                                } else if let Some(auth) =
                                    c.extensions.get::<Arc<dyn ToolAuthorizer>>()
                                {
                                    let st = c.tool_auth_state();
                                    scope_tool_auth_context(Arc::clone(&c), async {
                                        auth.check_call(&st, &swap_call, DoorClass::OneWay).await
                                    })
                                    .await?;
                                }
                            }
                        }
                        let target = inp.payload()["model"].as_str().unwrap_or("").trim();
                        if target.is_empty() {
                            return Err("model.swap requires a non-empty 'model' identifier".into());
                        }
                        let reason = inp.payload()["reason"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or(EVENT_MODEL_SWAP)
                            .to_string();
                        let now_ms = now_epoch_ms();
                        let prev_hint = state_get(&state, "model_hint")
                            .await
                            .ok()
                            .flatten()
                            .and_then(|v| v.get("model").and_then(Value::as_str).map(String::from));

                        let ctx_router = match inp.ctx() {
                            Some(c) => active_router_from_ctx(c),
                            None => router_cfg,
                        };

                        let ctx_store_target = resolve_ctx_store_target(
                            inp.ctx(),
                            store.as_ref(),
                            actor.as_deref(),
                        );

                        let mut out = Output::default();
                        let mut branch_patches: Vec<(String, Value)> = Vec::new();
                        let mut meta = if let Some(router) = ctx_router {
                            router.rebind_context_io(state.clone(), ctx_store_target.clone());
                            let scope = router.sync_branch_from_state(&state).await?;
                            let _ = router.branch_virtual_state_for(&scope).await?;
                            let m = router.swap_now(target, &reason)?;
                            branch_patches = router.take_dirty_branch_patches();
                            m
                        } else {
                            let ctx_cands =
                                inp.ctx().and_then(|c| c.extensions.get::<ModelCandidates>());
                            let has_candidate_set = !cands_cfg.is_empty()
                                || ctx_cands.as_ref().is_some_and(|c| !c.models.is_empty());
                            if has_candidate_set {
                                let chosen = cands_cfg.get(target).cloned().or_else(|| {
                                    ctx_cands
                                        .as_ref()
                                        .and_then(|c| c.models.get(target).cloned())
                                });
                                let Some(new_model) = chosen else {
                                    return Err(format!("unknown model '{target}'"));
                                };
                                if let Some(ref c) = ctx_cands {
                                    c.switch_to(target);
                                }
                                out.extensions.insert(ModelSlot(new_model));
                                ActiveModelMeta {
                                    model: target.to_string(),
                                    previous_model: prev_hint.filter(|p| p != target),
                                    context_tokens: inp.payload()["context_tokens"].as_u64(),
                                    reason,
                                    updated_at_ms: now_ms,
                                    ..Default::default()
                                }
                            } else if let Some(slot) = inp.ctx().and_then(|c| {
                                c.extensions.get::<ActiveModelSlot>()
                            }) {
                                let mut ctx_tokens = inp.payload()["context_tokens"].as_u64();
                                if let Some((ref st, _)) = ctx_store_target {
                                    let allow_unlisted = inp.payload()["allow_unlisted"]
                                        .as_bool()
                                        .unwrap_or(false);
                                    let st_list = Arc::clone(st);
                                    let now_i64 = i64::try_from(now_ms).unwrap_or(i64::MAX);
                                    if let Ok(Ok(active)) = tokio::task::spawn_blocking(move || {
                                        list_active_models(st_list.as_ref(), now_i64)
                                    })
                                    .await
                                    {
                                        if !active.is_empty() {
                                            match active.iter().find(|m| {
                                                crate::models::model_row_matches_target(
                                                    &m.record, target,
                                                )
                                            }) {
                                                Some(found) => {
                                                    ctx_tokens = ctx_tokens.or_else(|| {
                                                        found
                                                            .record
                                                            .max_tokens
                                                            .and_then(|n| u64::try_from(n).ok())
                                                            .filter(|&n| n > 0)
                                                    });
                                                }
                                                None if !allow_unlisted => {
                                                    return Err(format!(
                                                        "unknown catalog model '{target}'"
                                                    ));
                                                }
                                                None => {}
                                            }
                                        }
                                    }
                                }
                                slot.set(Some(target.to_string()));
                                ActiveModelMeta {
                                    model: target.to_string(),
                                    previous_model: prev_hint.filter(|p| p != target),
                                    context_tokens: ctx_tokens,
                                    reason,
                                    updated_at_ms: now_ms,
                                    ..Default::default()
                                }
                            } else {
                                return Err(format!(
                                    "model.swap failed: unknown model '{target}' (no swap target registered)"
                                ));
                            }
                        };

                        if branch_patches.is_empty() {
                            if let Ok(Some(lin)) = resolve_branch_lineage_from_state(&state).await {
                                if !lin.scope.is_default() {
                                    meta.scope.get_or_insert_with(|| lin.scope.clone());
                                    let mut br = load_branch_virtual_state(&state, &lin.scope)
                                        .await
                                        .ok()
                                        .flatten()
                                        .unwrap_or_else(|| {
                                            let mut b = BranchVirtualState::new(lin.scope.clone());
                                            b.parent_scope = lin.parent_scope;
                                            b
                                        });
                                    br.logical_model = Some(meta.model.clone());
                                    br.revision = br.revision.saturating_add(1);
                                    br.updated_at_ms = now_ms;
                                    if let Ok(bv) = serde_json::to_value(&br) {
                                        branch_patches.push((branch_scope_state_key(&lin.scope), bv));
                                    }
                                }
                            }
                        }

                        if let Some(slot) = inp.ctx().and_then(|c| {
                            c.extensions.get::<ActiveModelSlot>()
                        }) {
                            slot.set(Some(meta.model.clone()));
                        }

                        let mut patch = build_active_model_state_patch(&state, &meta).await;
                        for (k, v) in branch_patches {
                            patch.insert(k, Some(v));
                        }
                        if let Some((ref st, ref principal)) = ctx_store_target {
                            let _ = delegated_state_put_fn(st, principal)(patch.clone()).await;
                        }
                        for (k, v) in patch {
                            if let Some(val) = v {
                                out = out.with_plugin_state(k, &val);
                            }
                        }
                        out.value = serde_json::to_value(&meta).unwrap_or(Value::Null);
                        Ok(out)
                    }
                },
            )
            .with_priority(-25),
            "Live model hot-swap handler replacing ModelSlot/ModelRouter/ActiveModelSlot and persisting active model metadata",
            &[],
            &[EVENT_MODEL_SWAP],
            &[
                "model_hint",
                STATE_MODELS_ACTIVE,
                STATE_TAPE_META,
                STATE_MODELS_BRANCH,
                STATE_MODELS_VIRTUAL_GLOB,
            ],
            &["model_hint", STATE_MODELS_ACTIVE, STATE_MODELS_VIRTUAL_GLOB],
            &[],
        )
        .with_meta_field("scope", json!("agent"));
        ctx.func(swap_fn);

        // Branch-local virtual-model fork handler (`model.fork` and `/fork [branch_id]`):
        // clones the current branch's `models.virtual.<session>.<branch>` state into a fresh
        // collision-free child branch key and switches this context's active branch without
        // mutating the parent branch record.
        let fork_store = self.store.clone();
        let fork_actor = self.actor.clone();
        let fork_router = self.router.clone();
        let fork_fn = annotate_contract_with_lifecycle(
            Func::on("models.fork", [EVENT_MODEL_FORK], move |inp, state| {
                let store = fork_store.clone();
                let actor = fork_actor.clone();
                let router_cfg = fork_router.clone();
                async move {
                    if inp.payload().get("untrusted").and_then(Value::as_bool) == Some(true)
                        || inp.event.meta.get("untrusted").and_then(Value::as_bool) == Some(true)
                    {
                        return Err("permission denied: untrusted event cannot fork model".into());
                    }
                    let ctx_router = match inp.ctx() {
                        Some(c) => active_router_from_ctx(c),
                        None => router_cfg,
                    };
                    let planned = crate::virtual_model::plan_model_fork(
                        &state,
                        inp.payload(),
                        ctx_router.as_ref().map(ModelRouter::branch_scope),
                        |parent, idx| match ctx_router.as_ref() {
                            Some(r) => r.allocate_child_branch_id(parent),
                            None => format!("{}-fork-{idx}", parent.branch_id),
                        },
                    )
                    .await?;
                    let crate::virtual_model::PlannedModelFork {
                        parent_scope,
                        child_scope,
                        branch_rec,
                    } = planned;
                    let store_put =
                        resolve_ctx_store_target(inp.ctx(), store.as_ref(), actor.as_deref())
                            .map(|(st, principal)| delegated_state_put_fn(&st, &principal));
                    let mut extra_patches: Vec<(String, Value)> = Vec::new();
                    let forked = if let Some(ref router) = ctx_router {
                        router.set_branch_scope(parent_scope.clone());
                        let f = router
                            .fork_branch_with_io(&state, &store_put, child_scope.clone())
                            .await?;
                        extra_patches = router.take_dirty_branch_patches();
                        f
                    } else {
                        fork_branch_virtual_state(
                            &state,
                            &store_put,
                            &parent_scope,
                            &child_scope,
                            now_epoch_ms(),
                        )
                        .await?
                    };
                    let child_key = branch_scope_state_key(&child_scope);
                    let mut out =
                        Output::default().with_plugin_state(STATE_MODELS_BRANCH, &branch_rec);
                    for (k, v) in extra_patches {
                        if k != child_key {
                            out = out.with_plugin_state(k, &v);
                        }
                    }
                    out = out.with_plugin_state(child_key.clone(), &forked);
                    out.value = json!({
                        "scope": child_scope,
                        "parent_scope": parent_scope,
                        "state_key": child_key,
                        "logical_model": forked.logical_model,
                    });
                    Ok(out)
                }
            })
            .with_priority(-25),
            "Fork branch-local virtual-model state into an isolated child (session, branch) key",
            &[],
            &[EVENT_MODEL_FORK],
            &[STATE_TAPE_META, STATE_MODELS_BRANCH, STATE_MODELS_VIRTUAL_GLOB],
            &[STATE_MODELS_BRANCH, STATE_MODELS_VIRTUAL_GLOB],
            &[],
        )
        .with_meta_field("scope", json!("agent"));
        ctx.func(fork_fn);

        // Per-step virtual-model hook (`model.call`, `model.done`):
        // - Stages the exact `RouteReason` (`user` | `continuation` | `retry`) and active branch
        //   lineage on `ModelRouter` before physical model dispatch.
        // - Flushes updated `models.virtual.<session>.<branch>` state into `TurnState.plugin_state`
        //   (and therefore `Tape` node snapshots) on `model.done` while leaving `models.active` /
        //   `model_hint` pinned to the logical model ID.
        if self.router.is_some() {
            let route_fn = annotate_contract(
                Func::on(
                    "models.route",
                    ["model.call", "model.done"],
                    move |inp, state| async move {
                        let Some(router) = inp.ctx().and_then(active_router_from_ctx) else {
                            return Ok(Output::default());
                        };
                        match inp.kind() {
                            "model.call" => {
                                let route_store = resolve_ctx_store_target(inp.ctx(), None, None);
                                if route_store.is_some() {
                                    router.rebind_context_io(state.clone(), route_store);
                                } else {
                                    router.refresh_live_state(state.clone());
                                }
                                let mut out = Output::default();
                                if let Some(meta) = router.hydrate_branch_only(&state, true).await?
                                {
                                    let hint = match meta.context_tokens {
                                        Some(ct) => {
                                            json!({ "model": meta.model, "context_tokens": ct })
                                        }
                                        None => json!({ "model": meta.model }),
                                    };
                                    out = out.with_plugin_state("model_hint", &hint);
                                }
                                let step = inp.payload()["step"].as_u64().unwrap_or(1);
                                let attempt = inp.payload()["attempt"]
                                    .as_u64()
                                    .and_then(|n| u32::try_from(n).ok())
                                    .unwrap_or(0);
                                let has_tool_results = inp.ctx().is_some_and(|c| {
                                    c.extensions
                                        .get::<TurnTranscriptSnapshot>()
                                        .is_some_and(|s| {
                                            crate::virtual_model::messages_have_tool_results(
                                                &s.messages,
                                            )
                                        })
                                });
                                router.stage_next_reason(RouteReason::from_turn_step(
                                    step,
                                    attempt,
                                    has_tool_results,
                                ));
                                Ok(out)
                            }
                            "model.done" => {
                                let mut out = Output::default();
                                for (k, v) in router.take_dirty_branch_patches() {
                                    out = out.with_plugin_state(k, &v);
                                }
                                Ok(out)
                            }
                            _ => Ok(Output::default()),
                        }
                    },
                )
                .with_priority(-20),
                "Branch-local virtual-model RouteReason staging and state synchronization",
                &[],
                &[
                    "model_hint",
                    STATE_MODELS_ACTIVE,
                    STATE_TAPE_META,
                    STATE_MODELS_BRANCH,
                    STATE_MODELS_VIRTUAL_GLOB,
                ],
                &["model_hint", STATE_MODELS_VIRTUAL_GLOB],
                &[],
            )
            .with_meta_field("scope", json!("agent"));
            ctx.func(route_fn);
        }

        if let Some(ref advisor) = self.advisor {
            let mut wired = advisor.clone();
            if let Some(ref r) = self.router {
                wired = wired.with_router(r.clone());
            }
            wired.register(ctx)?;
        }

        if let Some(store) = self.store.clone() {
            let func = annotate_contract(
                Func::on("models.catalog", ["catalog.delta"], move |inp, _state| {
                    let store = store.clone();
                    async move {
                        let payload = inp.payload().clone();
                        let stats = tokio::task::spawn_blocking(move || {
                            let caller = Caller::new("models");
                            apply_catalog_delta_value(store.as_ref(), &caller, &payload)
                        })
                        .await
                        .map_err(|e| format!("models.catalog join error: {e}"))??
                        .unwrap_or_default();
                        Ok(Output {
                            value: json!({
                                "models_upserted": stats.models_upserted,
                                "profiles_upserted": stats.profiles_upserted,
                                "snapshots_upserted": stats.snapshots_upserted,
                            }),
                            ..Default::default()
                        })
                    }
                }),
                "Model catalog delta persistence",
                &[],
                &[],
                &[],
                &[],
            )
            .with_meta_field("scope", json!("agent"));
            ctx.func(func);
        }
        Ok(())
    }
}

impl Plugin for Models {
    fn name(&self) -> &str {
        MODELS_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        Models::register(self, ctx)
    }
}

/// Optional named candidate [`Model`] handles on [`Context::extensions`] so [`Models`] (`models.swap`)
/// and [`QuotaGuard`] can hot-swap bare [`Model`] providers via `Output.extensions` (`ModelSlot`)
/// with zero coupling to any provider crate.
#[derive(Clone)]
pub struct ModelCandidates {
    pub models: BTreeMap<String, Arc<dyn Model>>,
    pub active: Arc<std::sync::RwLock<Arc<dyn Model>>>,
    pub active_id: Arc<std::sync::RwLock<String>>,
}

impl ModelCandidates {
    pub fn get(&self, id: &str) -> Option<Arc<dyn Model>> {
        self.models.get(id).cloned()
    }

    pub fn active_id(&self) -> String {
        self.active_id.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn switch_to(&self, id: &str) -> Option<Arc<dyn Model>> {
        let m = self.models.get(id)?.clone();
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = m.clone();
        *self.active_id.write().unwrap_or_else(|e| e.into_inner()) = id.to_string();
        Some(m)
    }
}

/// Per-model cooldown mark stored at `state["quota.mark.<model>"]` (and shared across sibling
/// agents via `Store` state nodes).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuotaMark {
    pub model: String,
    pub status: Option<u16>,
    pub error_kind: Option<String>,
    pub until_ms: u64,
    pub cooldown_ms: u64,
    pub retry_after_ms: Option<u64>,
    pub strikes: u32,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub marked_at_ms: u64,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

impl QuotaMark {
    pub fn is_active(&self, now_ms: u64) -> bool {
        self.until_ms > now_ms
    }

    pub fn is_rate_limit(&self) -> bool {
        self.status == Some(429) || self.error_kind.as_deref() == Some("rate_limit")
    }
}

/// Cumulative per-agent token budget and active candidate stored at `state["quota.budget"]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuotaBudget {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub calls: u64,
    pub warned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_model: Option<String>,
}

/// Outcome of evaluating a single `model.call`, `model.error`, `model.done`, or `quota.cleared`
/// event under [`QuotaGuard`].
#[derive(Debug, Clone, Default)]
pub struct QuotaDecision {
    pub state_patch: BTreeMap<String, Option<Value>>,
    pub emit: Vec<Event>,
    pub decision: Option<StepDecision>,
    pub switch_model: Option<String>,
    pub attribution: Option<UsageAttribution>,
}

impl QuotaDecision {
    pub fn is_retry(&self) -> bool {
        matches!(self.decision, Some(StepDecision::Retry { .. }))
    }

    pub fn is_park(&self) -> bool {
        matches!(self.decision, Some(StepDecision::Park(_)))
    }

    pub fn park(&self) -> Option<&TurnPark> {
        match &self.decision {
            Some(StepDecision::Park(p)) => Some(p),
            _ => None,
        }
    }
}

/// Shared mark, Store [`QuotaProfile`], and `quota.cleared.*` inputs for [`QuotaGuard`] evaluation.
#[derive(Clone, Copy)]
pub struct QuotaEvalCtx<'a> {
    pub marks: &'a BTreeMap<String, QuotaMark>,
    pub profiles: &'a BTreeMap<String, QuotaProfile>,
    pub cleared: &'a BTreeMap<String, u64>,
    pub now_ms: u64,
}

/// Decoupled agent-scope 429/503 cooldown, candidate failover, exhausted-quota turn parking,
/// shared `StateFn`/`Store` mark propagation, and token-budget cap policy `core::Plugin`
/// (`"quota_guard"`), living solely in `packages/models/src/policy.rs`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QuotaGuard {
    #[serde(default = "default_cooldown_ms")]
    pub default_cooldown_ms: u64,
    #[serde(default = "default_max_cooldown_ms")]
    pub max_cooldown_ms: u64,
    #[serde(default = "default_max_retry_after_ms")]
    pub max_retry_after_ms: u64,
    #[serde(default = "default_wake_jitter_ms")]
    pub wake_jitter_ms: u64,
    #[serde(default = "default_true")]
    pub park_on_exhausted: bool,
    #[serde(default)]
    pub candidates: Vec<String>,
    #[serde(default)]
    pub max_total_tokens: Option<u64>,
    #[serde(default = "default_warn_at_ratio")]
    pub warn_at_ratio: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_scope: Option<QuotaScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller_principal: Option<String>,
    #[serde(default)]
    pub has_team_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_cap_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_cap_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_cap_window_ms: Option<u64>,
    #[serde(skip)]
    pub store: Option<Arc<dyn StoreBackend>>,
}

impl std::fmt::Debug for QuotaGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuotaGuard")
            .field("default_cooldown_ms", &self.default_cooldown_ms)
            .field("max_cooldown_ms", &self.max_cooldown_ms)
            .field("max_retry_after_ms", &self.max_retry_after_ms)
            .field("wake_jitter_ms", &self.wake_jitter_ms)
            .field("park_on_exhausted", &self.park_on_exhausted)
            .field("candidates", &self.candidates)
            .field("max_total_tokens", &self.max_total_tokens)
            .field("warn_at_ratio", &self.warn_at_ratio)
            .field("agent_id", &self.agent_id)
            .field("quota_scope", &self.quota_scope)
            .field("controller_principal", &self.controller_principal)
            .field("has_team_key", &self.has_team_key)
            .field("personal_cap_tokens", &self.personal_cap_tokens)
            .field("personal_cap_requests", &self.personal_cap_requests)
            .field("personal_cap_window_ms", &self.personal_cap_window_ms)
            .field("has_store", &self.store.is_some())
            .finish()
    }
}

impl PartialEq for QuotaGuard {
    fn eq(&self, other: &Self) -> bool {
        self.default_cooldown_ms == other.default_cooldown_ms
            && self.max_cooldown_ms == other.max_cooldown_ms
            && self.max_retry_after_ms == other.max_retry_after_ms
            && self.wake_jitter_ms == other.wake_jitter_ms
            && self.park_on_exhausted == other.park_on_exhausted
            && self.candidates == other.candidates
            && self.max_total_tokens == other.max_total_tokens
            && self.warn_at_ratio == other.warn_at_ratio
            && self.agent_id == other.agent_id
            && self.quota_scope == other.quota_scope
            && self.controller_principal == other.controller_principal
            && self.has_team_key == other.has_team_key
            && self.personal_cap_tokens == other.personal_cap_tokens
            && self.personal_cap_requests == other.personal_cap_requests
            && self.personal_cap_window_ms == other.personal_cap_window_ms
    }
}

impl Default for QuotaGuard {
    fn default() -> Self {
        Self {
            default_cooldown_ms: DEFAULT_QUOTA_COOLDOWN_MS,
            max_cooldown_ms: DEFAULT_MAX_QUOTA_COOLDOWN_MS,
            max_retry_after_ms: DEFAULT_MAX_RETRY_AFTER_MS,
            wake_jitter_ms: DEFAULT_QUOTA_WAKE_JITTER_MS,
            park_on_exhausted: true,
            candidates: Vec::new(),
            max_total_tokens: None,
            warn_at_ratio: DEFAULT_WARN_AT_RATIO,
            agent_id: None,
            quota_scope: None,
            controller_principal: None,
            has_team_key: false,
            personal_cap_tokens: None,
            personal_cap_requests: None,
            personal_cap_window_ms: None,
            store: None,
        }
    }
}

impl QuotaGuard {
    pub fn from_config_value(val: &Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        let Some(obj) = val.as_object() else {
            return Err(format!("invalid quota_guard config: expected object or null, got {val}"));
        };
        let mut clean = obj.clone();
        clean.remove("enabled");
        let parsed: Self = serde_json::from_value(Value::Object(clean))
            .map_err(|e| format!("invalid quota_guard config: {e}"))?;
        parsed.validate()?;
        Ok(parsed)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.warn_at_ratio.is_finite() || !(0.0..=1.0).contains(&self.warn_at_ratio) {
            return Err("quota_guard.warn_at_ratio must be within [0.0, 1.0]".into());
        }
        if self.max_cooldown_ms < self.default_cooldown_ms && self.max_cooldown_ms > 0 {
            return Err("quota_guard.max_cooldown_ms must be >= default_cooldown_ms (or 0)".into());
        }
        Ok(())
    }

    pub fn from_config_path(cfg_path: Option<&Path>) -> Result<Option<Self>, String> {
        Self::from_config_path_for_role(cfg_path, None)
    }

    pub fn from_config_path_for_role(
        cfg_path: Option<&Path>,
        role: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let root: Option<serde_json::Map<String, Value>> = match cfg_path {
            Some(p) => try_load_optional_config_map(p)?,
            None => None,
        };
        let entry =
            resolve_named_plugin_group(root.as_ref(), "agent", QUOTA_GUARD_NAME, true, role, None)?;
        if !entry.enabled {
            return Ok(None);
        }
        Self::from_config_value(&entry.config).map(Some)
    }

    pub fn with_candidates<I: IntoIterator<Item = S>, S: Into<String>>(mut self, cands: I) -> Self {
        self.candidates = cands.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_max_total_tokens(mut self, max: u64) -> Self {
        self.max_total_tokens = Some(max);
        self
    }

    pub fn with_cooldown_ms(mut self, default_ms: u64, max_ms: u64) -> Self {
        self.default_cooldown_ms = default_ms;
        self.max_cooldown_ms = max_ms.max(default_ms);
        self
    }

    pub fn with_max_retry_after_ms(mut self, max_ms: u64) -> Self {
        self.max_retry_after_ms = max_ms;
        self
    }

    pub fn with_wake_jitter_ms(mut self, max_jitter_ms: u64) -> Self {
        self.wake_jitter_ms = max_jitter_ms;
        self
    }

    pub fn with_park_on_exhausted(mut self, park: bool) -> Self {
        self.park_on_exhausted = park;
        self
    }

    pub fn with_agent_id(mut self, agent_id: impl Into<String>) -> Self {
        let s = agent_id.into();
        self.agent_id = (!s.trim().is_empty()).then(|| s.trim().to_string());
        self
    }

    pub fn with_store(mut self, store: impl Into<Arc<dyn StoreBackend>>) -> Self {
        self.store = Some(store.into());
        self
    }

    pub fn with_quota_scope(mut self, scope: QuotaScope) -> Self {
        self.quota_scope = Some(scope);
        self
    }

    pub fn with_controller_principal(mut self, principal: impl Into<String>) -> Self {
        let s = principal.into();
        self.controller_principal = (!s.trim().is_empty()).then(|| s.trim().to_string());
        self
    }

    pub fn with_has_team_key(mut self, has_team_key: bool) -> Self {
        self.has_team_key = has_team_key;
        self
    }

    pub fn with_personal_cap(
        mut self,
        tokens: Option<u64>,
        requests: Option<u64>,
        window_ms: Option<u64>,
    ) -> Self {
        self.personal_cap_tokens = tokens;
        self.personal_cap_requests = requests;
        self.personal_cap_window_ms = window_ms;
        self
    }

    pub(crate) fn resolve_model_id(&self, payload: &Value, budget: &QuotaBudget) -> String {
        payload["model"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| budget.active_model.clone())
            .or_else(|| self.candidates.first().cloned())
            .unwrap_or_else(|| "default".to_string())
    }

    fn resolve_agent_seed<'a>(&'a self, payload: &'a Value) -> &'a str {
        self.agent_id
            .as_deref()
            .or_else(|| payload["agent"].as_str())
            .or_else(|| payload["agent_id"].as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(QUOTA_GUARD_NAME)
    }

    fn build_quota_decision(
        &self,
        payload: &Value,
        model: &str,
        rem_ms: u64,
        salt: u64,
    ) -> Result<StepDecision, String> {
        let reason = format!("QuotaGuard policy: model '{model}' in quota cooldown for {rem_ms}ms");
        if !self.park_on_exhausted {
            return Err(reason);
        }
        let seed = self.resolve_agent_seed(payload);
        let jitter = deterministic_quota_jitter_ms(seed, model, salt, self.wake_jitter_ms);
        let park = TurnPark::new(
            reason,
            DEFAULT_QUOTA_WAKE_EVENTS.iter().copied(),
            Some(rem_ms.saturating_add(jitter)),
        )
        .with_jitter(jitter, [EVENT_QUOTA_CLEARED]);
        Ok(StepDecision::Park(park))
    }

    fn profile_block_until_ms(
        &self,
        profile: &QuotaProfile,
        prev_cleared_ms: u64,
        now_ms: u64,
    ) -> Option<u64> {
        let now_i64 = i64::try_from(now_ms).unwrap_or(i64::MAX);
        if prev_cleared_ms > 0
            && profile.updated_ms > 0
            && u64::try_from(profile.updated_ms).ok().is_some_and(|upd| upd <= prev_cleared_ms)
        {
            return None;
        }
        let def_cd = i64::try_from(self.default_cooldown_ms).unwrap_or(i64::MAX);
        let raw_until = profile.routing_block_until_ms(now_i64, def_cd)?;
        let until_u64 = u64::try_from(raw_until).ok().filter(|&u| u > now_ms)?;
        let raw_rem = until_u64.saturating_sub(now_ms);
        let rem = if self.max_cooldown_ms == 0 {
            return None;
        } else {
            raw_rem.min(self.max_cooldown_ms)
        };
        (rem > 0).then(|| now_ms.saturating_add(rem))
    }

    fn pick_healthy_candidate(
        &self,
        exclude: &str,
        eval: &QuotaEvalCtx<'_>,
    ) -> Option<String> {
        self.candidates
            .iter()
            .filter(|c| c.as_str() != exclude)
            .find(|c| {
                let clr = eval.cleared.get(c.as_str()).copied().unwrap_or(0);
                eval.marks.get(c.as_str()).is_none_or(|m| !m.is_active(eval.now_ms))
                    && eval
                        .profiles
                        .get(c.as_str())
                        .and_then(|p| self.profile_block_until_ms(p, clr, eval.now_ms))
                        .is_none()
            })
            .cloned()
    }

    pub fn evaluate(
        &self,
        kind: &str,
        payload: &Value,
        budget: QuotaBudget,
        marks: &BTreeMap<String, QuotaMark>,
        now_ms: u64,
    ) -> Result<QuotaDecision, String> {
        let empty = BTreeMap::new();
        let empty_cleared = BTreeMap::new();
        self.evaluate_inner_with_scope(
            kind,
            payload,
            budget,
            QuotaEvalCtx { marks, profiles: &empty, cleared: &empty_cleared, now_ms },
            PersonalCapUsage::default(),
        )
    }

    /// Evaluates `kind` against shared `quota.mark.*` marks, normalized Store [`QuotaProfile`] rows,
    /// and per-model `quota.cleared.*` high-water marks.
    pub fn evaluate_with_profiles(
        &self,
        kind: &str,
        payload: &Value,
        budget: QuotaBudget,
        eval: QuotaEvalCtx<'_>,
    ) -> Result<QuotaDecision, String> {
        self.evaluate_with_profiles_and_scope(
            kind,
            payload,
            budget,
            eval,
            PersonalCapUsage::default(),
        )
    }

    /// Evaluates `kind` with an explicit persisted [`PersonalCapUsage`] rolling ledger.
    pub fn evaluate_with_profiles_and_scope(
        &self,
        kind: &str,
        payload: &Value,
        budget: QuotaBudget,
        eval: QuotaEvalCtx<'_>,
        scope_usage: PersonalCapUsage,
    ) -> Result<QuotaDecision, String> {
        self.evaluate_inner_with_scope(kind, payload, budget, eval, scope_usage)
    }

    pub(crate) fn has_quota_scope_context(&self, payload: &Value) -> bool {
        self.quota_scope.is_some()
            || self.controller_principal.is_some()
            || self.has_team_key
            || payload_has_quota_scope_context(payload)
    }

    fn evaluate_inner_with_scope(
        &self,
        kind: &str,
        payload: &Value,
        mut budget: QuotaBudget,
        eval: QuotaEvalCtx<'_>,
        mut scope_usage: PersonalCapUsage,
    ) -> Result<QuotaDecision, String> {
        let QuotaEvalCtx { marks, profiles, cleared, now_ms } = eval;
        let mut dec = QuotaDecision::default();
        let has_scope_cfg = self.has_quota_scope_context(payload);
        match kind {
            "model.call" => {
                if let Some(cap) = self.max_total_tokens {
                    if budget.total_tokens >= cap {
                        return Err(format!(
                            "QuotaGuard policy: token budget exhausted ({} >= {} tokens)",
                            budget.total_tokens, cap
                        ));
                    }
                }
                let attempt = payload["attempt"].as_u64().unwrap_or(0);
                let has_explicit_model =
                    payload["model"].as_str().is_some_and(|s| !s.trim().is_empty())
                        || budget.active_model.is_some()
                        || !self.candidates.is_empty();
                let model = self.resolve_model_id(payload, &budget);
                if has_scope_cfg {
                    let scope_ctx = extract_quota_scope_context(self, payload, profiles, &model);
                    let outcome = evaluate_quota_scope(&scope_ctx, &scope_usage, now_ms)?;
                    dec.attribution = Some(outcome.attribution);
                }
                if let Some(mark) = marks.get(&model).filter(|m| m.is_active(now_ms)) {
                    if let Some(next) = self.pick_healthy_candidate(&model, &eval)
                    {
                        budget.active_model = Some(next.clone());
                        dec.state_patch.insert(STATE_QUOTA_BUDGET.into(), Some(json!(budget)));
                        dec.switch_model = Some(next);
                        return Ok(dec);
                    }
                    // Cooperate with bounded in-step `TurnRetry` on a single-candidate transient
                    // 5xx (without explicit `Retry-After`) while proactively parking 429 rate-limit
                    // marks, explicit `Retry-After` cooldowns, and new turns (`attempt == 0`) —
                    // including sibling agents that observe shared `quota.mark.*` marks via Store.
                    if attempt > 0
                        && self.candidates.len() <= 1
                        && mark.retry_after_ms.is_none()
                        && !mark.is_rate_limit()
                    {
                        return Ok(dec);
                    }
                    if has_explicit_model || mark.retry_after_ms.is_some() {
                        let rem = mark.until_ms.saturating_sub(now_ms);
                        dec.decision =
                            Some(self.build_quota_decision(payload, &model, rem, mark.until_ms)?);
                        return Ok(dec);
                    }
                }
                if has_explicit_model {
                    let prev_cleared_ms = cleared.get(&model).copied().unwrap_or(0);
                    if let Some((profile, until_ms)) = profiles.get(&model).and_then(|p| {
                        self.profile_block_until_ms(p, prev_cleared_ms, now_ms).map(|u| (p, u))
                    }) {
                        let rem = until_ms.saturating_sub(now_ms);
                        let next_model = self.pick_healthy_candidate(&model, &eval);
                        if let Some(ref next) = next_model {
                            budget.active_model = Some(next.clone());
                            dec.state_patch.insert(STATE_QUOTA_BUDGET.into(), Some(json!(budget)));
                            dec.switch_model = Some(next.clone());
                        } else {
                            dec.decision =
                                Some(self.build_quota_decision(payload, &model, rem, until_ms)?);
                        }
                        if profile.errors_429_tracked {
                            let guardrail_hit = profile.constraints.iter().any(|c| {
                                matches!(
                                    c,
                                    QuotaConstraint::SharedPoolGuardrail {
                                        would_trigger: Some(true),
                                        ..
                                    }
                                )
                            });
                            let error_kind = if guardrail_hit {
                                "shared_guardrail"
                            } else {
                                "bucket_exhausted"
                            };
                            let mut ev_payload = json!({
                                "model": model,
                                "error_kind": error_kind,
                                "cooldown_ms": rem,
                                "until_ms": until_ms,
                                "next_model": next_model,
                                "parked": dec.is_park(),
                                "pre_dispatch": true,
                            });
                            enrich_cooldown_payload_from_profile(
                                &mut ev_payload,
                                profile,
                                false,
                                now_ms,
                            );
                            dec.emit.push(Event::new(EVENT_TRACE_QUOTA_COOLDOWN, ev_payload));
                        }
                        return Ok(dec);
                    }
                }
                if budget.active_model.is_none() && !self.candidates.is_empty() {
                    budget.active_model = Some(model.clone());
                    dec.state_patch.insert(STATE_QUOTA_BUDGET.into(), Some(json!(budget)));
                    dec.switch_model = Some(model);
                }
                Ok(dec)
            }
            "model.error" => {
                let (status, error_kind, retry_after_ms) = classify_quota_error(payload);
                let is_rate_limit =
                    status == Some(429) || error_kind.as_deref() == Some("rate_limit");
                let is_quota_or_overload = is_rate_limit
                    || matches!(status, Some(502..=504))
                    || error_kind.as_deref() == Some("server_error");
                if !is_quota_or_overload {
                    return Ok(dec);
                }
                let has_explicit_model =
                    payload["model"].as_str().is_some_and(|s| !s.trim().is_empty())
                        || budget.active_model.is_some()
                        || !self.candidates.is_empty();
                if !has_explicit_model && retry_after_ms.is_none() {
                    // Never synthesize a global `"default"` lockout when neither `model` nor
                    // `candidates` nor `retry_after_ms` was supplied.
                    return Ok(dec);
                }
                let attempt = payload["attempt"].as_u64().unwrap_or(0);
                let model = self.resolve_model_id(payload, &budget);
                let prev_strikes = marks.get(&model).map_or(0, |m| m.strikes);

                // Short `Retry-After` retries are expressed declaratively as
                // `StepDecision::Retry { after_ms }` (never sleeping inside the handler) and
                // capped by strike + attempt index so zero-delay 429s never spin.
                let short_retry_ms =
                    retry_after_ms.filter(|&ms| ms <= self.max_retry_after_ms).filter(|&ra| {
                        if ra == 0 {
                            prev_strikes == 0 && attempt == 0
                        } else {
                            prev_strikes < 2 && attempt < 2
                        }
                    });

                let raw_cd = if let Some(ra) = short_retry_ms {
                    ra
                } else {
                    retry_after_ms.filter(|&ms| ms > 0).unwrap_or(self.default_cooldown_ms)
                };
                let cooldown_ms =
                    if self.max_cooldown_ms == 0 { 0 } else { raw_cd.min(self.max_cooldown_ms) };
                let until_ms = now_ms.saturating_add(cooldown_ms);
                let prev_cleared_ms = cleared.get(&model).copied().unwrap_or(0);
                let marked_at_ms = if prev_cleared_ms > 0 && now_ms <= prev_cleared_ms {
                    prev_cleared_ms.saturating_add(1)
                } else {
                    now_ms
                };
                let mark = QuotaMark {
                    model: model.clone(),
                    status,
                    error_kind: error_kind.clone(),
                    until_ms,
                    cooldown_ms,
                    retry_after_ms,
                    strikes: prev_strikes.saturating_add(1),
                    marked_at_ms,
                };
                dec.state_patch.insert(quota_mark_key(&model), Some(json!(mark)));

                let mut updated_marks = marks.clone();
                updated_marks.insert(model.clone(), mark);
                let next_eval =
                    QuotaEvalCtx { marks: &updated_marks, profiles, cleared, now_ms };
                let next_model = self.pick_healthy_candidate(&model, &next_eval);
                if let Some(ref next) = next_model {
                    budget.active_model = Some(next.clone());
                    dec.state_patch.insert(STATE_QUOTA_BUDGET.into(), Some(json!(budget)));
                    dec.switch_model = Some(next.clone());
                    dec.decision = Some(StepDecision::Retry { after_ms: Some(0) });
                } else if let Some(ra) = short_retry_ms {
                    dec.decision = Some(StepDecision::Retry { after_ms: Some(ra) });
                } else if self.park_on_exhausted
                    && cooldown_ms > 0
                    && (is_rate_limit || retry_after_ms.is_some())
                {
                    dec.decision =
                        Some(self.build_quota_decision(payload, &model, cooldown_ms, until_ms)?);
                }
                let mut cooldown_payload = json!({
                    "model": model,
                    "status": status,
                    "error_kind": error_kind,
                    "cooldown_ms": cooldown_ms,
                    "until_ms": until_ms,
                    "next_model": next_model,
                    "parked": dec.is_park(),
                });
                if let Some(profile) = profiles.get(&model) {
                    enrich_cooldown_payload_from_profile(
                        &mut cooldown_payload,
                        profile,
                        is_rate_limit,
                        now_ms,
                    );
                }
                dec.emit.push(Event::new(EVENT_TRACE_QUOTA_COOLDOWN, cooldown_payload));
                Ok(dec)
            }
            "model.done" => {
                let model = self.resolve_model_id(payload, &budget);
                if marks.contains_key(&model) {
                    dec.state_patch.insert(quota_mark_key(&model), None);
                    dec.state_patch.insert(
                        quota_cleared_key(&model),
                        Some(json!({ "model": model, "cleared_at_ms": now_ms })),
                    );
                    dec.emit.push(quota_cleared_event(&model, now_ms));
                }
                let (in_tok, out_tok, tot_tok) = extract_token_usage(payload);
                budget.input_tokens = budget.input_tokens.saturating_add(in_tok);
                budget.output_tokens = budget.output_tokens.saturating_add(out_tok);
                budget.total_tokens = budget.total_tokens.saturating_add(tot_tok);
                budget.calls = budget.calls.saturating_add(1);
                if let Some(cap) = self.max_total_tokens.filter(|&c| c > 0) {
                    let ratio = (budget.total_tokens as f64) / (cap as f64);
                    if !budget.warned && ratio >= self.warn_at_ratio {
                        budget.warned = true;
                        dec.emit.push(Event::new(
                            EVENT_TRACE_QUOTA_WARNING,
                            json!({
                                "model": model,
                                "total_tokens": budget.total_tokens,
                                "max_total_tokens": cap,
                                "ratio": ratio,
                            }),
                        ));
                    }
                }
                dec.state_patch.insert(STATE_QUOTA_BUDGET.into(), Some(json!(budget)));
                if has_scope_cfg {
                    let scope_ctx = extract_quota_scope_context(self, payload, profiles, &model);
                    let outcome = resolve_post_call_quota_scope(&scope_ctx);
                    if outcome.is_teammate_wake
                        && outcome.billing_scope == BillingScope::Personal
                        && scope_ctx.quota_scope == QuotaScope::PersonalCapped
                    {
                        scope_usage.record(now_ms, scope_ctx.personal_cap_window_ms, tot_tok, 1);
                        dec.state_patch
                            .insert(STATE_QUOTA_SCOPE_USAGE.into(), Some(json!(scope_usage)));
                    }
                    dec.attribution = Some(outcome.attribution);
                }
                Ok(dec)
            }
            EVENT_QUOTA_CLEARED => {
                let cleared_at = payload["cleared_at_ms"].as_u64().unwrap_or(now_ms).max(now_ms);
                let explicit = payload["model"].as_str().map(str::trim).filter(|s| !s.is_empty());
                let targets: Vec<String> = match explicit {
                    Some(m) => vec![m.to_string()],
                    None => {
                        let mut all: Vec<String> = marks.keys().cloned().collect();
                        for c in &self.candidates {
                            if !all.contains(c) {
                                all.push(c.clone());
                            }
                        }
                        if let Some(ref act) = budget.active_model {
                            if !all.contains(act) {
                                all.push(act.clone());
                            }
                        }
                        all
                    }
                };
                for m in targets {
                    dec.state_patch.insert(quota_mark_key(&m), None);
                    dec.state_patch.insert(
                        quota_cleared_key(&m),
                        Some(json!({ "model": m, "cleared_at_ms": cleared_at })),
                    );
                }
                Ok(dec)
            }
            "store.event" if payload["kind"].as_str() == Some(EVENT_QUOTA_CLEARED) => self
                .evaluate_inner_with_scope(
                    EVENT_QUOTA_CLEARED,
                    &payload["payload"],
                    budget,
                    QuotaEvalCtx { marks, profiles, cleared, now_ms },
                    scope_usage,
                ),
            _ => Ok(dec),
        }
    }

    pub async fn evaluate_with_state(
        &self,
        kind: &str,
        payload: &Value,
        state: &Option<StateFn>,
        now_ms: u64,
    ) -> Result<QuotaDecision, String> {
        let budget: QuotaBudget = state_get(state, STATE_QUOTA_BUDGET)
            .await?
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let mut to_check: Vec<String> = self.candidates.clone();
        let cur = self.resolve_model_id(payload, &budget);
        if !to_check.contains(&cur) {
            to_check.push(cur.clone());
        }
        let (mut marks, cleared) =
            read_shared_quota_marks_and_cleared(state, self.store.as_ref(), &to_check).await?;
        if kind == "model.done" && self.store.is_some() {
            if let Ok(raw_store) =
                read_shared_quota_marks(&None, self.store.as_ref(), &to_check).await
            {
                for (k, v) in raw_store {
                    marks.entry(k).or_insert(v);
                }
            }
        }
        let profiles = match self.store.as_ref() {
            Some(st) => {
                let st_c = Arc::clone(st);
                let models_c = to_check.clone();
                let def_cd = self.default_cooldown_ms;
                tokio::task::spawn_blocking(move || {
                    read_normalized_store_profiles(Some(st_c.as_ref()), &models_c, now_ms, def_cd)
                })
                .await
                .map_err(|e| format!("read_normalized_store_profiles join error: {e}"))?
            }
            None => BTreeMap::new(),
        };
        let mut scope_usage = PersonalCapUsage::default();
        if needs_quota_scope_usage(self, kind, payload, &profiles, &cur) {
            if let Some(saved) = state_get_typed(state, STATE_QUOTA_SCOPE_USAGE).await? {
                scope_usage = saved;
            }
        }
        self.evaluate_inner_with_scope(
            kind,
            payload,
            budget,
            QuotaEvalCtx { marks: &marks, profiles: &profiles, cleared: &cleared, now_ms },
            scope_usage,
        )
    }

    pub fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.validate()?;
        ctx.extensions.insert(self.clone());
        let policy = self.clone();
        let func = annotate_contract_with_lifecycle(
            Func::on(
                "quota_guard.policy",
                [
                    "model.call",
                    "model.error",
                    "model.done",
                    EVENT_QUOTA_CLEARED,
                    "store.event",
                ],
                move |mut inp, state| {
                    let policy = policy.clone();
                    async move {
                        let now_ms = now_epoch_ms();
                        let trusted = inp.ctx().map(TrustedConfig::get_from);
                        apply_host_trusted(&mut inp.event.payload, trusted.as_deref());
                        let mut dec = policy
                            .evaluate_with_state(inp.kind(), inp.payload(), &state, now_ms)
                            .await?;
                        let mut out = Output::default();
                        if let Some(ref next_id) = dec.switch_model {
                            if let Some(ctx_ref) = inp.ctx() {
                                if let Some(cands) = ctx_ref.extensions.get::<ModelCandidates>() {
                                    if let Some(new_model) = cands.switch_to(next_id) {
                                        out.extensions.insert(ModelSlot(new_model));
                                    }
                                }
                                if let Some(router) = active_router_from_ctx(ctx_ref) {
                                    let _ = router.swap_now(next_id, "quota_guard");
                                }
                                if let Some(slot) = ctx_ref
                                    .extensions
                                    .get::<ActiveModelSlot>()
                                {
                                    slot.set(Some(next_id.clone()));
                                }
                            }
                            let mut hint_obj = state_get(&state, "model_hint")
                                .await
                                .ok()
                                .flatten()
                                .and_then(|v| v.as_object().cloned())
                                .unwrap_or_default();
                            hint_obj.insert("model".into(), json!(next_id));
                            dec.state_patch
                                .insert("model_hint".into(), Some(Value::Object(hint_obj)));
                        }
                        if let Some(ref st) = policy.store {
                            for (k, v) in &dec.state_patch {
                                if let Some(model) = k.strip_prefix(STATE_QUOTA_MARK_PREFIX) {
                                    match v {
                                        Some(val) => {
                                            if let Ok(mk) =
                                                serde_json::from_value::<QuotaMark>(val.clone())
                                            {
                                                let _ =
                                                    write_shared_quota_mark(&None, Some(st), &mk)
                                                        .await;
                                            }
                                        }
                                        None if inp.kind() == "model.done" => {
                                            let _ = clear_shared_quota_mark(
                                                &None,
                                                Some(st),
                                                model,
                                                now_ms,
                                            )
                                            .await;
                                        }
                                        None => {}
                                    }
                                }
                            }
                        }
                        for (k, v) in dec.state_patch {
                            out = match v {
                                Some(val) => out.with_plugin_state(k, &val),
                                None => out.with_state_delete(k),
                            };
                        }
                        if let Some(decision) = dec.decision {
                            let merged = match out.extensions.get::<StepDecision>() {
                                Some(prev) => StepDecision::merge(&prev, &decision),
                                None => decision,
                            };
                            out.extensions.insert(merged);
                        }
                        out.emit = dec.emit;
                        Ok(out)
                    }
                },
            )
            .with_priority(-20),
            "QuotaGuard model cooldown, shared quota.mark.* propagation, exhausted-quota turn parking, jittered recovery, fallback routing, and token/cost budget policy",
            &[EVENT_TRACE_QUOTA_COOLDOWN, EVENT_TRACE_QUOTA_WARNING],
            &[EVENT_QUOTA_CLEARED],
            &[
                STATE_QUOTA_MARK_GLOB,
                STATE_QUOTA_CLEARED_GLOB,
                STATE_QUOTA_BUDGET,
                STATE_QUOTA_SCOPE_USAGE,
            ],
            &[
                STATE_QUOTA_MARK_GLOB,
                STATE_QUOTA_CLEARED_GLOB,
                STATE_QUOTA_BUDGET,
                STATE_QUOTA_SCOPE_USAGE,
            ],
            &["turn"],
        )
        .with_meta_field("scope", json!("agent"));
        ctx.func(func);
        Ok(())
    }
}

impl Plugin for QuotaGuard {
    fn name(&self) -> &str {
        QUOTA_GUARD_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        QuotaGuard::register(self, ctx)
    }
}

pub(crate) fn classify_quota_error_str(err: &str) -> Option<(u16, String, Option<u64>)> {
    let retry_after_ms = parse_retry_after_ms_from_error(err);
    let up = err.to_ascii_uppercase();
    if up.contains("HTTP 429")
        || up.contains("STATUS=429")
        || up.contains("STATUS 429")
        || up.contains("429 TOO MANY")
        || up.contains("RESOURCE_EXHAUSTED")
        || up.contains("RATE_LIMIT")
        || up.contains("RATE LIMIT")
        || up.contains("QUOTA EXHAUSTED")
        || up.contains("QUOTA EXCEEDED")
    {
        Some((429, "rate_limit".into(), retry_after_ms))
    } else if up.contains("HTTP 503")
        || up.contains("STATUS=503")
        || up.contains("STATUS 503")
        || up.contains("SERVICE UNAVAILABLE")
        || up.contains("OVERLOADED")
    {
        Some((503, "server_error".into(), retry_after_ms))
    } else {
        None
    }
}

fn parse_retry_after_ms_from_error(err: &str) -> Option<u64> {
    let low = err.to_ascii_lowercase();
    for marker in ["retry_after_ms=", "retry_after_ms:", "retry-after-ms=", "retry-after-ms:"] {
        if let Some(pos) = low.find(marker) {
            let tail = low[pos + marker.len()..].trim_start();
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(ms) = digits.parse::<u64>() {
                return Some(ms);
            }
        }
    }
    for marker in ["retry-after=", "retry-after:", "retry_after=", "retry_after:"] {
        if let Some(pos) = low.find(marker) {
            let tail = low[pos + marker.len()..].trim_start();
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(secs) = digits.parse::<u64>() {
                return Some(secs.saturating_mul(1_000));
            }
        }
    }
    None
}

fn classify_quota_error(payload: &Value) -> (Option<u16>, Option<String>, Option<u64>) {
    let mut status = payload["status"]
        .as_u64()
        .or_else(|| payload["http_status"].as_u64())
        .and_then(|n| u16::try_from(n).ok());
    let mut kind = payload["error_kind"]
        .as_str()
        .filter(|k| !k.is_empty() && *k != "unknown")
        .map(String::from);
    let mut retry_after_ms = payload["retry_after_ms"].as_u64();
    if let Some(err) = payload["error"].as_str() {
        if status.is_none() && kind.is_none() {
            if let Some((s, k, ra)) = classify_quota_error_str(err) {
                status = Some(s);
                kind = Some(k);
                retry_after_ms = retry_after_ms.or(ra);
            }
        } else if retry_after_ms.is_none() {
            retry_after_ms = parse_retry_after_ms_from_error(err);
        }
    }
    if kind.is_none() {
        kind = match status {
            Some(429) => Some("rate_limit".into()),
            Some(500..=599) => Some("server_error".into()),
            _ => None,
        };
    }
    (status, kind, retry_after_ms)
}

fn extract_token_usage(payload: &Value) -> (u64, u64, u64) {
    let src = if payload["usage"].is_object() {
        &payload["usage"]
    } else if payload["reply"]["usage"].is_object() {
        &payload["reply"]["usage"]
    } else if payload["reply"].is_object() {
        &payload["reply"]
    } else {
        payload
    };
    let in_tok =
        src["input_tokens"].as_u64().or_else(|| src["prompt_tokens"].as_u64()).unwrap_or(0);
    let out_tok =
        src["output_tokens"].as_u64().or_else(|| src["completion_tokens"].as_u64()).unwrap_or(0);
    let total = src["total_tokens"].as_u64().unwrap_or_else(|| in_tok.saturating_add(out_tok));
    (in_tok, out_tok, total)
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
