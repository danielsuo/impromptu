//! Single unified Store applier for typed [`CatalogDelta`] discovery and turn-usage updates.

use crate::{
    ensure_model_tables, upsert_models_for_provider, CatalogDelta, CatalogHealthEvent,
    CatalogModelEntry, Model, ModelMeta,
};
use crate::quota_io::{get_quota_profile, ingest_catalog_quota as ingest_quota};
use crate::wire::{
    snapshots_from_profile, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaSnapshot,
    SharingScope, DEFAULT_QUOTA_STALE_AFTER_MS,
};
pub use crate::wire::{
    CATALOG_DELTA_EVENT, MODELS_REFRESH_EVENT, QUOTA_EVENT_TARGET, QUOTA_REFRESH_FAILED_EVENT,
    QUOTA_REFRESH_STARTED_EVENT, QUOTA_UPDATED_EVENT, USAGE_META_KEY,
};
use impromptu_core::agent::{ModelErrorKind, ModelRpcError};
use impromptu_core::state::{epoch_now_ms, Caller, StoreBackend, StoreBackendExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct LegacyDiscoveryModel {
    id: String,
    #[serde(default)]
    bare_id: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    input_token_limit: Option<i64>,
    #[serde(default)]
    output_token_limit: Option<i64>,
    #[serde(default)]
    thinking_supported: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct LegacyDiscoveryReport {
    models: Vec<LegacyDiscoveryModel>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CatalogApplyStats {
    pub models_upserted: usize,
    pub models_deleted: usize,
    pub profiles_upserted: usize,
    pub snapshots_upserted: usize,
    pub usage_applied: usize,
}

fn entry_to_model(provider: &str, m: &CatalogModelEntry) -> Model {
    let prov = if m.provider.trim().is_empty() { provider.trim() } else { m.provider.trim() };
    let mut aliases = m.aliases.clone();
    if !m.bare_id.trim().is_empty() {
        let colon = format!("{prov}:{}", m.bare_id.trim());
        if !aliases.contains(&colon) {
            aliases.push(colon);
        }
    }
    let bkey = if m.bucket_key.trim().is_empty() {
        None
    } else {
        Some(m.bucket_key.trim().to_string())
    };
    let slot_id = m
        .meta
        .get("slot_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let meta_in = ModelMeta {
        aliases,
        effective_bucket_keys: m.effective_bucket_keys.clone(),
        slot_id,
        surface: (!m.surface.trim().is_empty()).then(|| m.surface.trim().to_string()),
        bucket_key: bkey,
        cost_shorthand: m.cost_shorthand.clone(),
        cost_weights: (!m.cost_weights.is_null()).then(|| m.cost_weights.clone()),
        ..Default::default()
    };
    let mut row = Model {
        id: m.id.clone(),
        provider: prov.to_string(),
        tier: m.tier.clone(),
        display_name: if m.display_name.trim().is_empty() {
            m.bare_id.clone()
        } else {
            m.display_name.clone()
        },
        available: m.available,
        status: if m.status.trim().is_empty() {
            if m.available { "live" } else { "dead" }.into()
        } else {
            m.status.clone()
        },
        surface: meta_in.surface.clone(),
        bucket_id: (!m.bucket_id.trim().is_empty()).then(|| m.bucket_id.clone()),
        sharing_scope: m.sharing_scope.clone(),
        quota_pct: m.quota_pct,
        capacity: m.capacity.map(|c| c.round() as i64),
        capacity_unit: m.capacity_unit.clone(),
        remaining_units_est: m.remaining_units_est.map(|r| r.round() as i64),
        reset_time: m.reset_time.clone(),
        no_limit: m.no_limit,
        metering: m.metering.clone(),
        window: m.window.clone(),
        ttl_ms: m.ttl_ms,
        last_error: m.last_error.clone(),
        max_tokens: m.max_tokens.and_then(|v| i64::try_from(v).ok()),
        max_output_tokens: m.max_output_tokens.and_then(|v| i64::try_from(v).ok()),
        meta: if m.meta.is_object() { m.meta.clone() } else { Value::Null },
        ..Default::default()
    };
    if let Some(ts) = m.thinking_supported {
        if let Some(obj) = row.meta.as_object_mut() {
            obj.insert("thinking_supported".into(), json!(ts));
        } else {
            row.meta = json!({ "thinking_supported": ts });
        }
    }
    row.set_typed_meta(&meta_in);
    row.normalized()
}

fn normalize_delta_profile(
    default_provider: &str,
    p: &QuotaProfile,
    now_ms: i64,
) -> Result<QuotaProfile, String> {
    let mut out = p.clone();
    if out.provider.trim().is_empty() {
        out.provider = default_provider.trim().to_string();
    }
    if out.updated_ms <= 0 {
        out.updated_ms = now_ms;
    }
    if out.stale_after_ms <= 0 {
        out.stale_after_ms = DEFAULT_QUOTA_STALE_AFTER_MS;
    }
    out.normalized()
}

fn merge_profile_preserving_meta(existing: Option<&QuotaProfile>, mut incoming: QuotaProfile) -> QuotaProfile {
    if let Some(prev) = existing {
        if let Some(Value::Object(prev_obj)) = prev.meta.as_ref() {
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
    }
    incoming
}

const KNOWN_ENV_LANES: &[&str] = &["prod", "daily", "staging", "canary", "dev", "preview", "nightly"];

fn is_known_env_lane(segment: &str) -> bool {
    let t = segment.trim();
    KNOWN_ENV_LANES.iter().any(|lane| t.eq_ignore_ascii_case(lane))
}

fn surface_has_lane(surface: &str, segment: &str) -> bool {
    let seg = segment.trim();
    if seg.is_empty() {
        return false;
    }
    let Some((_, lane)) = surface.trim().split_once(':') else {
        return false;
    };
    lane.split('+').any(|part| part.trim().eq_ignore_ascii_case(seg))
}

fn split_provider_and_env_target(
    provider: &str,
    model_id: &str,
    raw_bare: &str,
    surface_hint: &str,
) -> (Option<String>, String) {
    let trimmed = model_id.trim();
    let prov = provider.trim();
    let after_prov = if !prov.is_empty()
        && trimmed.len() > prov.len()
        && trimmed[..prov.len()].eq_ignore_ascii_case(prov)
        && matches!(trimmed.as_bytes().get(prov.len()), Some(b':' | b'/'))
    {
        &trimmed[prov.len() + 1..]
    } else if let Some((_, rhs)) = trimmed.split_once(':') {
        rhs
    } else {
        trimmed
    }
    .trim();
    if let Some((env, rhs)) = after_prov.split_once('/') {
        let env_t = env.trim();
        let bare_t = rhs.trim();
        if !env_t.is_empty()
            && !bare_t.is_empty()
            && (is_known_env_lane(env_t) || surface_has_lane(surface_hint, env_t))
        {
            return (Some(env_t.to_string()), bare_t.to_string());
        }
    }
    let bare = if !after_prov.is_empty() {
        after_prov
    } else if !raw_bare.trim().is_empty() {
        raw_bare.trim()
    } else {
        trimmed
    };
    (None, bare.to_string())
}

fn resolve_health_target(
    store: &dyn StoreBackend,
    provider: &str,
    ev: &CatalogHealthEvent,
) -> (String, String, Option<Model>) {
    let (env_opt, bare) =
        split_provider_and_env_target(provider, &ev.model_id, &ev.bare_model, &ev.surface);
    let matches_prov = |m: &Model| {
        m.provider.trim().is_empty() || m.provider.eq_ignore_ascii_case(provider)
    };
    if let Ok(Some(m)) = store.table_get::<Model>(ev.model_id.as_str()) {
        if matches_prov(&m) {
            return (m.id.clone(), bare, Some(m));
        }
    }
    let mut candidates = Vec::new();
    if let Some(env) = env_opt.as_deref() {
        candidates.push(format!("{bare}@{env}"));
        candidates.push(format!("{provider}:{bare}@{env}"));
    }
    candidates.push(bare.clone());
    candidates.push(format!("{provider}:{bare}"));
    candidates.push(format!("{provider}/{bare}"));
    for cand in candidates {
        if cand.trim().is_empty() {
            continue;
        }
        if let Ok(Some(m)) = store.table_get::<Model>(cand.as_str()) {
            if matches_prov(&m) {
                return (m.id.clone(), bare, Some(m));
            }
        }
    }
    // Data-driven fallback for provider-defined lanes (e.g. `<lane>/<bare>`) already present
    // in the catalog as `<bare>@<lane>` or on the model's recorded `surface`/`surfaces`.
    if env_opt.is_none() {
        if let Some((maybe_env, maybe_bare)) = bare.split_once('/') {
            let env_t = maybe_env.trim();
            let bare_t = maybe_bare.trim();
            if !env_t.is_empty() && !bare_t.is_empty() {
                for cand in [format!("{bare_t}@{env_t}"), format!("{provider}:{bare_t}@{env_t}")] {
                    if let Ok(Some(m)) = store.table_get::<Model>(cand.as_str()) {
                        if matches_prov(&m) {
                            return (m.id.clone(), bare_t.to_string(), Some(m));
                        }
                    }
                }
                if let Ok(Some(m)) = store.table_get::<Model>(bare_t) {
                    let has_lane = m.surface.as_deref().is_some_and(|s| surface_has_lane(s, env_t))
                        || m.meta
                            .get("surfaces")
                            .and_then(|v| v.as_array())
                            .is_some_and(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str())
                                    .any(|s| surface_has_lane(s, env_t))
                            });
                    if matches_prov(&m) && has_lane {
                        return (m.id.clone(), bare_t.to_string(), Some(m));
                    }
                }
            }
        }
    }
    let canonical_id = if env_opt.is_some() && !bare.is_empty() {
        bare.clone()
    } else {
        ev.model_id.clone()
    };
    (canonical_id, bare, None)
}

fn apply_health_event(
    store: &dyn StoreBackend,
    caller: &Caller,
    default_provider: &str,
    ev: &CatalogHealthEvent,
    stats: &mut CatalogApplyStats,
) -> Result<(), String> {
    let provider =
        if ev.provider.trim().is_empty() { default_provider } else { ev.provider.trim() };
    let ts_ms = if ev.ts_ms > 0 { ev.ts_ms } else { epoch_now_ms() };
    let (target_id, bare, existing_model) = resolve_health_target(store, provider, ev);
    let (bkey_opt, bid_opt, emit_429_snapshot) = match &ev.quota_profile {
        Some(qp) => {
            let mut incoming = normalize_delta_profile(provider, qp, ts_ms)?;
            let existing = get_quota_profile(store, &incoming.bucket_key)?;
            let cooldown_429 = ev.is_429.then(|| {
                ev.cooldown_until
                    .or_else(|| incoming.constraints.iter().find_map(|c| c.reset_at_ms()))
                    .unwrap_or_else(|| ts_ms.saturating_add(60_000))
            });
            let had_incoming_constraints = !incoming.constraints.is_empty();
            if let Some(until) = cooldown_429 {
                incoming.errors_429_tracked = true;
                if incoming.circuit_open_until_ms.is_none() {
                    incoming.circuit_open_until_ms = Some(until);
                }
                for c in &mut incoming.constraints {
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
            } else if let Some(prev) = existing.as_ref() {
                if ev.error.is_none() && incoming.circuit_open_until_ms.is_none() {
                    incoming.circuit_open_until_ms = None;
                } else if incoming.circuit_open_until_ms.is_none() {
                    incoming.circuit_open_until_ms = prev.circuit_open_until_ms;
                }
                if !had_incoming_constraints && !prev.constraints.is_empty() {
                    incoming.constraints = prev.constraints.clone();
                }
                if !incoming.errors_429_tracked && prev.errors_429_tracked {
                    incoming.errors_429_tracked = true;
                }
            }
            let merged = merge_profile_preserving_meta(existing.as_ref(), incoming)
                .normalized()?;
            let bk = merged.bucket_key.clone();
            let bid = (!merged.bucket_id.is_empty()).then(|| merged.bucket_id.clone());
            let mut snaps =
                if had_incoming_constraints { snapshots_from_profile(&merged) } else { Vec::new() };
            if ev.is_429 {
                for s in &mut snaps {
                    s.errors_429 = 1;
                }
            }
            let emit_429 = ev.is_429 && snaps.is_empty();
            let res = ingest_quota(store, caller, &[merged], &snaps)?;
            stats.profiles_upserted += res.profiles_upserted;
            stats.snapshots_upserted += res.snapshots_upserted;
            (Some(bk), bid, emit_429)
        }
        None => {
            let existing_bk = existing_model
                .as_ref()
                .and_then(|r| r.typed_meta().bucket_key)
                .filter(|s| !s.trim().is_empty());
            let existing_bid = existing_model
                .as_ref()
                .and_then(|r| r.bucket_id.clone())
                .filter(|s| !s.trim().is_empty());
            let reset_429 = ev
                .cooldown_until
                .or_else(|| ev.is_429.then_some(ts_ms.saturating_add(60_000)));
            let default_bid =
                if bare.trim().is_empty() { target_id.as_str() } else { bare.as_str() };
            let (resolved_bk, existing_profile) = match existing_bk {
                Some(bk) => {
                    let cur = get_quota_profile(store, bk.as_str()).ok().flatten();
                    let keep = cur.is_some() || ev.is_429;
                    (keep.then_some(bk), cur)
                }
                None if ev.is_429 => {
                    let bid = existing_bid.as_deref().unwrap_or(default_bid);
                    let surf = ev.surface.trim();
                    let bk = if surf.is_empty() || surf.eq_ignore_ascii_case(provider) {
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
                    };
                    (Some(bk), None)
                }
                None => (None, None),
            };
            let mut active_bid = existing_bid;
            if let Some(bk) = resolved_bk.as_ref() {
                let bid_val = active_bid.get_or_insert_with(|| default_bid.to_string()).clone();
                // Skip no-op `quota_profiles` writes on healthy/non-429 turns without quota
                // headers when no circuit breaker needs clearing; otherwise every turn bumps the
                // profile version and hard-invalidates UI observatory SWR caches.
                let needs_profile_write = ev.is_429
                    || reset_429.is_some()
                    || (ev.error.is_none()
                        && existing_profile
                            .as_ref()
                            .is_some_and(|p| p.circuit_open_until_ms.is_some()));
                if needs_profile_write {
                    let mut next = existing_profile.unwrap_or_else(|| QuotaProfile {
                        bucket_key: bk.clone(),
                        provider: provider.to_string(),
                        surface: ev.surface.clone(),
                        bucket_id: bid_val.clone(),
                        rollup_group: None,
                        display_name: format!("{provider} ({bid_val})"),
                        pool_kind: if bk.starts_with("slot:") {
                            QuotaPoolKind::Slot
                        } else {
                            QuotaPoolKind::Model
                        },
                        sharing_scope: SharingScope::Isolated,
                        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
                        updated_ms: ts_ms,
                        errors_429_tracked: ev.is_429,
                        circuit_open_until_ms: None,
                        constraints: Vec::new(),
                        health_signals: None,
                        meta: None,
                    });
                    if ev.is_429 {
                        next.circuit_open_until_ms = reset_429;
                        next.errors_429_tracked = true;
                        if next.stale_after_ms <= 0 {
                            next.stale_after_ms = DEFAULT_QUOTA_STALE_AFTER_MS;
                        }
                        if let Some(until) = reset_429 {
                            for c in &mut next.constraints {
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
                    } else if ev.error.is_none() {
                        next.circuit_open_until_ms = None;
                    }
                    next.updated_ms = ts_ms;
                    let res = ingest_quota(store, caller, &[next], &[])?;
                    stats.profiles_upserted += res.profiles_upserted;
                }
            }
            (resolved_bk, active_bid, ev.is_429)
        }
    };
    if emit_429_snapshot {
        if let Some(bkey) = bkey_opt.as_ref() {
            let snap = QuotaSnapshot {
                bucket_key: bkey.clone(),
                constraint_id: "circuit_breaker".into(),
                ts_ms,
                remaining_fraction: Some(0.0),
                reset_at_ms: ev.cooldown_until,
                errors_429: 1,
                ..Default::default()
            };
            let res = ingest_quota(store, caller, &[], &[snap])?;
            stats.snapshots_upserted += res.snapshots_upserted;
        }
    }
    // Avoid rewriting an unchanged `models` row on every healthy turn (which churns the Store WAL
    // stamp and forces silent-write cache misses); still refresh `updated_at` once past half TTL
    // so usage-only models never silently expire.
    let skip_model_write = existing_model.as_ref().is_some_and(|prev| {
        let candidate = merge_health_row(
            Some(prev.clone()),
            HealthMergeCtx {
                provider,
                target_id: &target_id,
                bare: &bare,
                ev,
                ts_ms,
                bkey: bkey_opt.as_deref(),
                bid: bid_opt.as_deref(),
            },
        )
        .normalized();
        if &candidate != prev {
            return false;
        }
        let refresh_after_ms =
            prev.ttl_ms.filter(|&t| t > 0).map_or(300_000, |t| (t / 2).clamp(1, 300_000));
        store
            .table_get_versioned::<Model>(target_id.as_str())
            .ok()
            .flatten()
            .is_some_and(|vr| {
                &vr.record == prev && ts_ms.saturating_sub(vr.updated_at) < refresh_after_ms
            })
    });
    if !skip_model_write {
        store.table_upsert_cas::<Model>(caller, target_id.clone(), None, true, |existing| {
            Ok(merge_health_row(
                existing,
                HealthMergeCtx {
                    provider,
                    target_id: &target_id,
                    bare: &bare,
                    ev,
                    ts_ms,
                    bkey: bkey_opt.as_deref(),
                    bid: bid_opt.as_deref(),
                },
            )
            .normalized())
        })?;
    }
    stats.usage_applied += 1;
    Ok(())
}

struct HealthMergeCtx<'a> {
    provider: &'a str,
    target_id: &'a str,
    bare: &'a str,
    ev: &'a CatalogHealthEvent,
    ts_ms: i64,
    bkey: Option<&'a str>,
    bid: Option<&'a str>,
}

fn merge_health_row(existing: Option<Model>, ctx: HealthMergeCtx<'_>) -> Model {
    let HealthMergeCtx { provider, target_id, bare, ev, ts_ms, bkey, bid } = ctx;
    let prev_avail = existing.as_ref().is_some_and(|r| r.available);
    let mut row = existing.unwrap_or_else(|| Model {
        id: target_id.to_string(),
        provider: provider.to_string(),
        tier: ev.tier.clone(),
        display_name: bare.to_string(),
        surface: (!ev.surface.trim().is_empty()).then(|| ev.surface.clone()),
        sharing_scope: Some("isolated".into()),
        ..Default::default()
    });
    row.provider = provider.to_string();
    if row.tier.trim().is_empty() || (!ev.tier.trim().is_empty() && ev.tier != "default") {
        row.tier = ev.tier.clone();
    }
    if !ev.surface.trim().is_empty() && (row.surface.is_none() || ev.surface != provider) {
        row.surface = Some(ev.surface.clone());
    }
    if let Some(b) = bid {
        row.bucket_id = Some(b.to_string());
    }
    if let Some(qp) = &ev.quota_profile {
        row.quota_pct = qp.min_remaining_fraction_at(ts_ms).map(|f| (f * 100.0).clamp(0.0, 100.0));
        for c in &qp.constraints {
            match c {
                QuotaConstraint::RateLimit { axes, .. } => {
                    if let Some(ax) = axes.first() {
                        row.capacity = Some(ax.limit.round() as i64);
                        row.capacity_unit = Some(ax.unit.to_ascii_uppercase());
                        row.remaining_units_est = ax.remaining.map(|r| r.round() as i64);
                        row.reset_time = ax.reset_at_ms.map(|ms| ms.to_string());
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
                    row.capacity = limit_units.map(|c| c.round() as i64);
                    row.capacity_unit = (!unit.trim().is_empty()).then(|| unit.clone());
                    row.remaining_units_est = remaining_units.map(|r| r.round() as i64);
                    row.reset_time = reset_at_ms.map(|ms| ms.to_string());
                    break;
                }
                _ => {}
            }
        }
    }
    let mut meta = row.typed_meta();
    if !ev.surface.trim().is_empty() && (meta.surface.is_none() || ev.surface != provider) {
        meta.surface = Some(ev.surface.clone());
    }
    if let Some(bk) = bkey {
        meta.bucket_key = Some(bk.to_string());
    }
    let colon_alias = format!("{provider}:{bare}");
    if !bare.trim().is_empty() && !meta.aliases.contains(&colon_alias) {
        meta.aliases.push(colon_alias);
    }
    if ev.is_429 {
        row.available = false;
        row.status = "429_exhausted".into();
        row.last_error = ev.error.clone();
        row.cooldown_until = ev
            .cooldown_until
            .or_else(|| {
                ev.quota_profile
                    .as_ref()
                    .and_then(|qp| {
                        qp.circuit_open_until_ms
                            .or_else(|| qp.constraints.iter().find_map(|c| c.reset_at_ms()))
                    })
            })
            .or_else(|| Some(ts_ms.saturating_add(60_000)));
        let prev_429 = row.meta.get("recent_429_count").and_then(Value::as_u64).unwrap_or(0);
        if let Some(obj) = row.meta.as_object_mut() {
            obj.insert("recent_429_count".into(), json!(prev_429 + 1));
        } else {
            row.meta = json!({ "recent_429_count": prev_429 + 1 });
        }
    } else if (200..300).contains(&ev.http_status) && ev.error.is_none() {
        row.available = true;
        row.status = "live".into();
        row.last_error = None;
        row.cooldown_until = None;
    } else if matches!(ev.http_status, 400 | 401 | 403 | 404) {
        row.available = false;
        row.status = "dead".into();
        row.last_error = ev.error.clone();
    } else if row.status == "429_exhausted" && row.cooldown_until.is_some_and(|c| c > ts_ms) {
        row.available = false;
        row.last_error = ev.error.clone();
    } else if let Some(st_ov) = ev.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        row.available = false;
        row.status = st_ov.to_string();
        row.last_error = ev.error.clone();
    } else {
        row.available = prev_avail;
        row.status = "transient".into();
        row.last_error = ev.error.clone();
    }
    row.set_typed_meta(&meta);
    row
}

pub fn apply_catalog_delta(
    store: &dyn StoreBackend,
    caller: &Caller,
    delta: &CatalogDelta,
) -> Result<CatalogApplyStats, String> {
    ensure_model_tables(store)?;
    let now_ms = if delta.discovered_at_ms > 0 { delta.discovered_at_ms } else { epoch_now_ms() };
    let prov = delta.provider.trim();
    let mut stats = CatalogApplyStats::default();

    if !delta.models.is_empty() {
        let rows: Vec<Model> = delta.models.iter().map(|m| entry_to_model(prov, m)).collect();
        if delta.replace_provider_models {
            let mut by_provider: std::collections::BTreeMap<String, Vec<Model>> =
                std::collections::BTreeMap::new();
            for row in rows {
                by_provider.entry(row.provider.clone()).or_default().push(row);
            }
            for (p, p_rows) in by_provider {
                if !p.trim().is_empty() {
                    let (up, del) = upsert_models_for_provider(store, caller, &p, &p_rows, now_ms)?;
                    stats.models_upserted += up;
                    stats.models_deleted += del;
                }
            }
        } else {
            for row in rows {
                let id = row.id.clone();
                store.table_upsert_cas::<Model>(caller, id, None, true, |_| Ok(row.clone()))?;
                stats.models_upserted += 1;
            }
        }
    } else if delta.replace_provider_models && !prov.is_empty() {
        let (up, del) = upsert_models_for_provider(store, caller, prov, &[], now_ms)?;
        stats.models_upserted += up;
        stats.models_deleted += del;
    }

    if !delta.quota_profiles.is_empty() || !delta.quota_snapshots.is_empty() {
        let mut profiles = Vec::with_capacity(delta.quota_profiles.len());
        let mut snapshots = Vec::new();
        for p in &delta.quota_profiles {
            let normalized = normalize_delta_profile(prov, p, now_ms)?;
            let existing = get_quota_profile(store, &normalized.bucket_key)?;
            let merged = merge_profile_preserving_meta(existing.as_ref(), normalized)
                .normalized()?;
            if delta.quota_snapshots.is_empty() {
                snapshots.extend(snapshots_from_profile(&merged));
            }
            profiles.push(merged);
        }
        snapshots.extend(delta.quota_snapshots.iter().cloned());
        let res = ingest_quota(store, caller, &profiles, &snapshots)?;
        stats.profiles_upserted += res.profiles_upserted;
        stats.snapshots_upserted += res.snapshots_upserted;
    }
    for ev in &delta.health_events {
        apply_health_event(store, caller, prov, ev, &mut stats)?;
    }
    Ok(stats)
}

fn parse_catalog_delta_value(val: &Value) -> Result<Option<CatalogDelta>, String> {
    if let Some(sub) = val.get("catalog_delta") {
        let delta: CatalogDelta =
            serde_json::from_value(sub.clone()).map_err(|e| format!("invalid catalog_delta: {e}"))?;
        return Ok(Some(delta));
    }
    if val.get("provider").and_then(Value::as_str).is_some()
        && (val.get("models").is_some()
            || val.get("quota_profiles").is_some()
            || val.get("quota_snapshots").is_some()
            || val.get("health_events").is_some())
    {
        let delta: CatalogDelta =
            serde_json::from_value(val.clone()).map_err(|e| format!("invalid CatalogDelta: {e}"))?;
        return Ok(Some(delta));
    }
    Ok(None)
}

pub fn apply_catalog_delta_value(
    store: &dyn StoreBackend,
    caller: &Caller,
    val: &Value,
) -> Result<Option<CatalogApplyStats>, String> {
    match parse_catalog_delta_value(val)? {
        Some(delta) => apply_catalog_delta(store, caller, &delta).map(Some),
        None => Ok(None),
    }
}

pub(crate) fn record_reply_delta(
    store: &dyn StoreBackend,
    caller: &Caller,
    provider: &str,
    model_id: &str,
) -> Result<(), String> {
    let (_, bare) = split_provider_and_env_target(provider, model_id, "", "");
    let now = epoch_now_ms();
    let delta = CatalogDelta {
        provider: provider.to_string(),
        discovered_at_ms: now,
        health_events: vec![CatalogHealthEvent {
            model_id: model_id.to_string(),
            bare_model: bare,
            provider: provider.to_string(),
            tier: "default".into(),
            surface: provider.to_string(),
            ts_ms: now,
            http_status: 200,
            is_429: false,
            ..Default::default()
        }],
        ..Default::default()
    };
    apply_catalog_delta(store, caller, &delta).map(|_| ())
}

pub(crate) fn record_error_delta(
    store: &dyn StoreBackend,
    caller: &Caller,
    provider: &str,
    model_id: &str,
    err: &ModelRpcError,
) -> Result<(), String> {
    let (_, bare) = split_provider_and_env_target(provider, model_id, "", "");
    let now = epoch_now_ms();
    let is_429 = err.kind == ModelErrorKind::RateLimited || err.http_status == Some(429);
    let http_status = err.http_status.unwrap_or(match err.kind {
        ModelErrorKind::RateLimited => 429,
        ModelErrorKind::InvalidConfig | ModelErrorKind::Permanent => 400,
        ModelErrorKind::Transient | ModelErrorKind::Upstream => 503,
    });
    let delta = CatalogDelta {
        provider: provider.to_string(),
        discovered_at_ms: now,
        health_events: vec![CatalogHealthEvent {
            model_id: model_id.to_string(),
            bare_model: bare,
            provider: provider.to_string(),
            tier: "default".into(),
            surface: provider.to_string(),
            ts_ms: now,
            http_status,
            is_429,
            error: Some(err.message.clone()),
            cooldown_until: err.retry_after_ms.map(|ms| now.saturating_add(ms)),
            quota_profile: None,
            ..Default::default()
        }],
        ..Default::default()
    };
    apply_catalog_delta(store, caller, &delta).map(|_| ())
}

pub(crate) async fn try_record_completion_ok_with_caller(
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    provider: &str,
    target: &str,
    meta: serde_json::Map<String, Value>,
) -> Result<(), String> {
    let prov = provider.to_string();
    let tgt = target.to_string();
    let mut meta_val = Value::Object(meta);
    tokio::task::spawn_blocking(move || {
        if let Ok(Some(delta)) = parse_catalog_delta_value(&meta_val) {
            apply_catalog_delta(store.as_ref(), &caller, &delta)?;
            return Ok(());
        }
        if let Some(raw) = meta_val.as_object_mut().and_then(|o| o.remove(USAGE_META_KEY)) {
            if let Ok(Some(delta)) = parse_catalog_delta_value(&raw) {
                apply_catalog_delta(store.as_ref(), &caller, &delta)?;
            }
            return Ok(());
        }
        record_reply_delta(store.as_ref(), &caller, &prov, &tgt)
    })
    .await
    .map_err(|e| format!("record_completion_ok join error: {e}"))?
}

pub async fn record_completion_ok<S: Clone + Into<Arc<dyn StoreBackend>>>(
    store: &S,
    provider: &str,
    target: &str,
    meta: serde_json::Map<String, Value>,
) {
    let caller = Caller::new(provider);
    let _ = try_record_completion_ok_with_caller(store.clone().into(), caller, provider, target, meta)
        .await;
}

pub(crate) async fn try_record_completion_err_with_caller(
    store: Arc<dyn StoreBackend>,
    caller_override: Option<Caller>,
    provider: &str,
    target: &str,
    err: &ModelRpcError,
) -> Result<(), String> {
    if err.kind == ModelErrorKind::InvalidConfig {
        return Ok(());
    }
    let prov = err
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(provider)
        .to_string();
    let tgt = target.to_string();
    let err_c = err.clone();
    tokio::task::spawn_blocking(move || {
        let caller = caller_override.unwrap_or_else(|| Caller::new(&prov));
        if let Some(delta) = err_c
            .reply
            .as_ref()
            .and_then(|r| parse_catalog_delta_value(&Value::Object(r.meta.clone())).ok().flatten())
        {
            apply_catalog_delta(store.as_ref(), &caller, &delta)?;
            return Ok(());
        }
        record_error_delta(store.as_ref(), &caller, &prov, &tgt, &err_c)
    })
    .await
    .map_err(|e| format!("record_completion_err join error: {e}"))?
}

pub async fn record_completion_err<S: Clone + Into<Arc<dyn StoreBackend>>>(
    store: &S,
    provider: &str,
    target: &str,
    err: &ModelRpcError,
) {
    let _ =
        try_record_completion_err_with_caller(store.clone().into(), None, provider, target, err)
            .await;
}

fn try_emit_quota_updated(
    store: &dyn StoreBackend,
    caller: &Caller,
    provider: &str,
    stats: &CatalogApplyStats,
    request_seq: Option<u64>,
    ts_ms: i64,
) -> Result<(), String> {
    let mut payload = serde_json::Map::new();
    payload.insert("provider".into(), json!(provider));
    payload.insert("models".into(), json!(stats.models_upserted));
    payload.insert("profiles".into(), json!(stats.profiles_upserted));
    payload.insert("snapshots".into(), json!(stats.snapshots_upserted));
    payload.insert("ts_ms".into(), json!(ts_ms));
    if let Some(seq) = request_seq {
        payload.insert("request_seq".into(), json!(seq));
    }
    store
        .emit_event(caller, QUOTA_UPDATED_EVENT, QUOTA_EVENT_TARGET, Some(Value::Object(payload)))
        .map(|_| ())
}

pub fn emit_quota_updated(
    store: &dyn StoreBackend,
    caller: &Caller,
    provider: &str,
    stats: &CatalogApplyStats,
    request_seq: Option<u64>,
    ts_ms: i64,
) {
    let _ = try_emit_quota_updated(store, caller, provider, stats, request_seq, ts_ms);
}

pub(crate) fn apply_legacy_discovery_payload_with_caller(
    store: &dyn StoreBackend,
    caller: &Caller,
    provider: &str,
    payload: &Value,
    now_ms: i64,
) -> Result<Option<CatalogApplyStats>, String> {
    let Ok(rep) = serde_json::from_value::<LegacyDiscoveryReport>(payload.clone()) else {
        return Ok(None);
    };
    if rep.models.is_empty() {
        return Ok(None);
    }
    let delta = CatalogDelta {
        provider: provider.to_string(),
        discovered_at_ms: now_ms,
        replace_provider_models: true,
        models: rep
            .models
            .into_iter()
            .map(|m| CatalogModelEntry {
                id: m.id,
                bare_id: m.bare_id,
                display_name: m.display_name,
                provider: provider.to_string(),
                tier: "default".into(),
                surface: provider.to_string(),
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
    let stats = apply_catalog_delta(store, caller, &delta)?;
    Ok(Some(stats))
}

pub(crate) fn try_apply_discovery_payload_with_caller(
    store: &dyn StoreBackend,
    caller: &Caller,
    provider: &str,
    payload: &Value,
    emit_updated: bool,
) -> Result<(), String> {
    let req_seq = payload
        .get("request_seq")
        .and_then(Value::as_u64)
        .or_else(|| payload.get("seq").and_then(Value::as_u64));
    if let Ok(Some(delta)) = parse_catalog_delta_value(payload) {
        let stats = apply_catalog_delta(store, caller, &delta)?;
        let changed = stats.models_upserted
            + stats.models_deleted
            + stats.profiles_upserted
            + stats.snapshots_upserted;
        if changed > 0 && emit_updated {
            try_emit_quota_updated(store, caller, provider, &stats, req_seq, epoch_now_ms())?;
        }
        return Ok(());
    }
    let now = epoch_now_ms();
    if let Some(stats) =
        apply_legacy_discovery_payload_with_caller(store, caller, provider, payload, now)?
    {
        if stats.models_upserted + stats.models_deleted > 0 && emit_updated {
            try_emit_quota_updated(store, caller, provider, &stats, req_seq, now)?;
        }
    }
    Ok(())
}

pub fn apply_discovery_payload(store: &dyn StoreBackend, provider: &str, payload: &Value) {
    let caller = Caller::new(provider);
    let _ = try_apply_discovery_payload_with_caller(store, &caller, provider, payload, true);
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::list_active_models;
    use impromptu_store::open_store_path;
    use crate::wire::{QuotaConstraint, QuotaPoolKind, QuotaProfile};
    use crate::quota_io::{
        get_quota_profile, query_quota_profiles_and_snapshots, telemetry_store, QuotaProfileRow,
    };

    fn list_quota_profiles_helper(store: &dyn StoreBackend) -> Vec<QuotaProfile> {
        query_quota_profiles_and_snapshots(store, None, None, false, 0).unwrap().0
    }

    fn query_quota_snapshots_helper(
        store: &dyn StoreBackend,
        bucket_key: Option<&str>,
        limit: usize,
    ) -> Vec<QuotaSnapshot> {
        query_quota_profiles_and_snapshots(store, None, bucket_key, true, limit).unwrap().1
    }

    fn test_profile(
        bucket_key: &str,
        provider: &str,
        surface: &str,
        bucket_id: &str,
        display_name: &str,
        rollup_group: Option<&str>,
        remaining_fraction: f64,
    ) -> QuotaProfile {
        QuotaProfile {
            bucket_key: bucket_key.into(),
            provider: provider.into(),
            surface: surface.into(),
            bucket_id: bucket_id.into(),
            display_name: display_name.into(),
            rollup_group: rollup_group.map(Into::into),
            pool_kind: QuotaPoolKind::default(),
            constraints: vec![QuotaConstraint::RollingBudget {
                id: "pool".into(),
                window_ms: 18_000_000,
                unit: "percent".into(),
                remaining_fraction: Some(remaining_fraction),
                remaining_units: None,
                limit_units: None,
                reset_at_ms: None,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
            errors_429_tracked: true,
            ..Default::default()
        }
    }

    #[test]
    fn catalog_delta_applies_models_profiles_snapshots_and_429_cooldown() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_store_path(dir.path().join("cat.db")).unwrap();
        let caller = Caller::new("alpha");
        let delta = CatalogDelta {
            provider: "alpha".into(),
            discovered_at_ms: 1_000_000,
            replace_provider_models: true,
            models: vec![CatalogModelEntry {
                id: "alpha:m1".into(),
                bare_id: "m1".into(),
                display_name: "Alpha M1".into(),
                provider: "alpha".into(),
                tier: "pro".into(),
                surface: "alpha:prod".into(),
                bucket_id: "b1".into(),
                bucket_key: "alpha:prod:b1".into(),
                available: true,
                status: "live".into(),
                ..Default::default()
            }],
            quota_profiles: vec![test_profile(
                "alpha:prod:b1",
                "alpha",
                "alpha:prod",
                "b1",
                "Alpha Pool",
                Some("alpha"),
                0.8,
            )],
            quota_snapshots: vec![],
            health_events: vec![],
        };
        let st = apply_catalog_delta(&store, &caller, &delta).unwrap();
        assert_eq!((st.models_upserted, st.profiles_upserted, st.snapshots_upserted), (1, 1, 1));
        assert_eq!(list_active_models(&store, 1_000_000).unwrap().len(), 1);
        let profiles = list_quota_profiles_helper(&store);
        assert_eq!(profiles[0].rollup_group.as_deref(), Some("alpha"));

        let usage_delta = CatalogDelta {
            provider: "alpha".into(),
            discovered_at_ms: 1_001_000,
            health_events: vec![CatalogHealthEvent {
                model_id: "alpha:m1".into(),
                bare_model: "m1".into(),
                provider: "alpha".into(),
                tier: "pro".into(),
                surface: "alpha:prod".into(),
                ts_ms: 1_001_000,
                http_status: 429,
                is_429: true,
                error: Some("quota exceeded".into()),
                cooldown_until: Some(1_061_000),
                quota_profile: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        let ust = apply_catalog_delta(&store, &caller, &usage_delta).unwrap();
        assert_eq!(ust.usage_applied, 1);
        let m = list_active_models(&store, 1_001_000).unwrap();
        assert!(!m[0].record.available);
        assert_eq!(m[0].record.status, "429_exhausted");
        assert_eq!(m[0].record.cooldown_until, Some(1_061_000));
        let hist = query_quota_snapshots_helper(&store, Some("alpha:prod:b1"), 10);
        assert!(hist.len() >= 2, "hist={hist:?}");
        assert!(hist.iter().any(|s| s.errors_429 == 1), "hist={hist:?}");
    }

    #[test]
    fn env_prefixed_usage_resolves_canonical_model_without_ghost_rows_or_fake_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_store_path(dir.path().join("canon.db")).unwrap();
        let caller = Caller::new("alpha");
        let delta = CatalogDelta {
            provider: "alpha".into(),
            discovered_at_ms: 1_000_000,
            replace_provider_models: true,
            models: vec![CatalogModelEntry {
                id: "m1-high".into(),
                bare_id: "m1-high".into(),
                display_name: "M1 High".into(),
                provider: "alpha".into(),
                tier: "high".into(),
                surface: "alpha:prod+canary".into(),
                bucket_id: "shared-pool".into(),
                bucket_key: "alpha:prod+canary:shared-pool".into(),
                available: true,
                status: "live".into(),
                ..Default::default()
            }],
            quota_profiles: vec![test_profile(
                "alpha:prod+canary:shared-pool",
                "alpha",
                "alpha:prod+canary",
                "shared-pool",
                "Alpha Shared Pool",
                None,
                0.41,
            )],
            ..Default::default()
        };
        apply_catalog_delta(&store, &caller, &delta).unwrap();

        // Fallback reply/error deltas with env-prefixed targets must resolve to canonical `m1-high`
        // and never synthesize ghost `prod/m1-high` or `alpha:alpha:m1-high` profiles.
        record_reply_delta(&store, &caller, "alpha", "alpha:prod/m1-high").unwrap();
        record_error_delta(
            &store,
            &caller,
            "alpha",
            "staging/m1-high",
            &ModelRpcError::rate_limited("429", Some(60_000)),
        )
        .unwrap();

        let models = list_active_models(&store, 1_000_000).unwrap();
        assert_eq!(models.len(), 1, "unexpected ghost models created: {models:?}");
        assert_eq!(models[0].record.id, "m1-high");
        assert_eq!(models[0].record.surface.as_deref(), Some("alpha:prod+canary"));
        assert_eq!(models[0].record.status, "429_exhausted");
        assert_eq!(
            models[0].record.typed_meta().bucket_key.as_deref(),
            Some("alpha:prod+canary:shared-pool")
        );

        let profiles = list_quota_profiles_helper(&store);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].bucket_key, "alpha:prod+canary:shared-pool");

        // An unbucketed model without quota_profile must not fabricate a fake isolated profile.
        record_reply_delta(&store, &caller, "beta", "beta:prod/new-model").unwrap();
        let beta_models = list_active_models(&store, 1_000_000).unwrap();
        assert!(
            beta_models.iter().any(|r| r.record.id == "new-model"),
            "env-prefixed target without catalog entry should canonicalize to bare id"
        );
        assert!(
            !beta_models.iter().any(|r| r.record.id == "prod/new-model"),
            "must never persist env-prefixed ghost id"
        );
        assert_eq!(list_quota_profiles_helper(&store).len(), 1);

        // Multi-segment <org>/<model> IDs must NEVER have their org namespace stripped.
        record_reply_delta(&store, &caller, "openrouter", "openrouter:org-a/model-x").unwrap();
        record_reply_delta(&store, &caller, "openrouter", "openrouter:org-b/model-x").unwrap();
        let all_models = list_active_models(&store, 1_000_000).unwrap();
        assert!(all_models.iter().any(|r| r.record.id == "openrouter:org-a/model-x"), "{all_models:?}");
        assert!(all_models.iter().any(|r| r.record.id == "openrouter:org-b/model-x"), "{all_models:?}");
        assert!(!all_models.iter().any(|r| r.record.id == "model-x"), "org namespace must not be stripped: {all_models:?}");
    }

    #[test]
    fn pre_discovery_429_without_quota_payload_persists_profile_exhaustion_and_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_store_path(dir.path().join("pre429.db")).unwrap();
        let caller = Caller::new("alpha");

        // Normal 200 OK without quota telemetry must still not fabricate a QuotaProfile.
        record_reply_delta(&store, &caller, "alpha", "alpha:prod/ok-before-discovery").unwrap();
        assert!(list_quota_profiles_helper(&store).is_empty());

        // Pre-discovery 429 without `quota_profile` must persist RetryCooldown QuotaProfile + QuotaSnapshot.
        record_error_delta(
            &store,
            &caller,
            "alpha",
            "alpha:prod/model-a",
            &ModelRpcError::rate_limited("429 quota reached", Some(45_000)),
        )
        .unwrap();

        let m = store.table_get::<Model>("model-a").unwrap().unwrap();
        assert!(!m.available);
        assert_eq!(m.status, "429_exhausted");
        assert!(m.cooldown_until.is_some());

        let profiles = list_quota_profiles_helper(&store);
        assert_eq!(profiles.len(), 1);
        let p = &profiles[0];
        assert_eq!(p.bucket_key, "alpha:model-a");
        assert_eq!(p.min_remaining_fraction_at(p.updated_ms), Some(0.0));
        assert!(p.active_block_until_ms(p.updated_ms).is_some());

        let snapshots = query_quota_snapshots_helper(&store, Some(&p.bucket_key), 100);
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].errors_429, 1);
        assert_eq!(snapshots[0].remaining_fraction, Some(0.0));

        // Multibyte UTF-8 in `ev.surface` must never panic on prefix matching.
        let utf8_delta = CatalogDelta {
            provider: "a".into(),
            discovered_at_ms: 1_000_500,
            health_events: vec![CatalogHealthEvent {
                model_id: "a:model-utf8".into(),
                bare_model: "model-utf8".into(),
                provider: "a".into(),
                surface: "éx".into(),
                ts_ms: 1_000_500,
                http_status: 429,
                is_429: true,
                error: Some("429".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        apply_catalog_delta(&store, &caller, &utf8_delta).unwrap();
        assert!(get_quota_profile(&store, "a:éx:model-utf8").unwrap().is_some());
    }

    #[tokio::test]
    async fn apply_discovery_payload_and_completion_helpers_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_store_path(dir.path().join("comp.db")).unwrap();

        apply_discovery_payload(
            &store,
            "gamma",
            &json!({
                "models": [{
                    "id": "gamma:m1",
                    "bare_id": "m1",
                    "display_name": "Gamma M1",
                    "input_token_limit": 8192,
                    "output_token_limit": 2048,
                    "thinking_supported": true
                }]
            }),
        );
        let m = store.table_get::<Model>("gamma:m1").unwrap().unwrap();
        assert_eq!(m.max_tokens, Some(8192));
        assert_eq!(m.max_output_tokens, Some(2048));
        assert!(m.available);

        // InvalidConfig must be skipped without cooling down the model.
        record_completion_err(
            &store,
            "gamma",
            "gamma:m1",
            &ModelRpcError::invalid_config("bad cfg"),
        )
        .await;
        assert!(store.table_get::<Model>("gamma:m1").unwrap().unwrap().available);

        // Rate-limited error marks exhaustion; completion ok recovers or records delta.
        record_completion_err(
            &store,
            "gamma",
            "gamma:m1",
            &ModelRpcError::rate_limited("429 limited", Some(30_000)),
        )
        .await;
        let err_m = store.table_get::<Model>("gamma:m1").unwrap().unwrap();
        assert_eq!(err_m.status, "429_exhausted");

        record_completion_ok(&store, "gamma", "gamma:m1", serde_json::Map::new()).await;
        let ok_m = store.table_get::<Model>("gamma:m1").unwrap().unwrap();
        assert!(ok_m.available);

        // Subsequent healthy completions without quota headers must not churn `models` or
        // `quota_profiles` versions (which would hard-invalidate UI observatory SWR caches).
        let m_v1 = store.table_get_versioned::<Model>("gamma:m1").unwrap().unwrap().version;
        let bk = ok_m.typed_meta().bucket_key.clone().expect("bucket_key linked after 429");
        let ts = telemetry_store(&store.as_hooked_backend()).unwrap();
        let b_v1 = ts.table_get_versioned::<QuotaProfileRow>(bk.as_str()).unwrap().unwrap().version;
        record_completion_ok(&store, "gamma", "gamma:m1", serde_json::Map::new()).await;
        let m_v2 = store.table_get_versioned::<Model>("gamma:m1").unwrap().unwrap().version;
        let b_v2 = ts.table_get_versioned::<QuotaProfileRow>(bk.as_str()).unwrap().unwrap().version;
        assert_eq!(m_v2, m_v1, "healthy no-op completion should not bump models version");
        assert_eq!(b_v2, b_v1, "healthy no-op completion should not bump quota_profiles version");
    }
}
