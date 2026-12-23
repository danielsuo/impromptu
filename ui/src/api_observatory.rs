//! Thin UI projection & SWR cache wrapper for model observatory telemetry, quota history,
//! and switch-plan enrichment. Pure usage ingestion, query AST, rollups, and aggregation
//! live in `impromptu_telemetry`.

use crate::api::QuotaWindow;
use crate::multistore::MountedStore;
use crate::services::ObservatoryCacheEntry;
use crate::ServerConfig;
use impromptu_models::{
    compute_burn_pct_per_hr_1h, effective_model_health, list_quota_buckets, telemetry_store,
    QuotaBucket, QuotaSample,
};
use impromptu_store::{
    Filter, NodeQuery, OrderBy, RowData, SqlVal, Store, StoreRead, StoreReadResult, StoreRecord,
    TableQuery, VersionedRow,
};
use impromptu_swarm::{actor_to_ui_json, agent_list, is_roster_visible_actor};
use impromptu_telemetry::query::model_bucket_key;
pub(crate) use impromptu_telemetry::query::{ModelMetaLookup, UsageGroupBy};
use impromptu_telemetry::rollups::build_slot_and_endpoint_rollups_with_buckets;
use impromptu_telemetry::views::{
    agent_effective_model, agent_model_map, query_usage_summary, round4, UsageQuery,
    DEFAULT_USAGE_WINDOW_MS,
};
pub(crate) use crate::api_observatory_usage::{
    collect_usage_events_json, collect_usage_query_bytes_swr, OwnedUsageQueryParams,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

const BOUNDED_BURN_LOOKBACK_MS: i64 = 60 * 60 * 1000;
const LOW_HEADROOM_THRESHOLD: f64 = 0.15;
const CRITICAL_HEADROOM_THRESHOLD: f64 = 0.05;
const HEALTHY_ALT_HEADROOM: f64 = 0.50;
const MAX_ETA_EXHAUST_MS: i64 = 365 * 24 * 60 * 60 * 1000;

fn find_model_entry<'a>(models: &'a [Value], needle: &str) -> Option<&'a Value> {
    let matches_alias = |m: &&Value| {
        m.get("aliases")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|a| a.as_str() == Some(needle)))
            || m.get("meta")
                .and_then(|meta| meta.get("aliases"))
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|a| a.as_str() == Some(needle)))
    };
    models
        .iter()
        .find(|m| {
            m.get("id").and_then(Value::as_str) == Some(needle)
                || m.get("slug").and_then(Value::as_str) == Some(needle)
        })
        .or_else(|| models.iter().find(matches_alias))
        .or_else(|| {
            models
                .iter()
                .find(|m| m.get("display_name").and_then(Value::as_str) == Some(needle))
        })
}

fn model_is_healthy(m: &Value, now_ms: i64) -> bool {
    let avail = m.get("available").and_then(Value::as_bool).unwrap_or(true);
    let status = m.get("status").and_then(Value::as_str).unwrap_or("");
    let cooldown = m.get("cooldown_until").and_then(Value::as_i64);
    effective_model_health(status, avail, cooldown, now_ms).is_healthy()
}

pub(super) fn round_pct(fraction: Option<f64>) -> Option<f64> {
    fraction.map(|f| (f.clamp(0.0, 1.0) * 1000.0).round() / 10.0)
}

pub(super) fn compute_burn_pct_per_hr(samples: &[QuotaSample], now_ms: i64) -> Option<f64> {
    compute_burn_pct_per_hr_1h(samples, now_ms)
}

fn compute_eta_exhaust_ms(
    no_limit: bool,
    rem_pct: Option<f64>,
    burn_pct_per_hr: Option<f64>,
    delta_pct: Option<f64>,
) -> Option<i64> {
    if no_limit {
        return None;
    }
    let rp = rem_pct?;
    let rate = burn_pct_per_hr.and_then(|r| {
        if r > 0.001 {
            Some(r)
        } else if r < -0.001 && delta_pct.is_some_and(|d| d < 0.0) {
            Some(r.abs())
        } else {
            None
        }
    })?;
    Some(if rp <= 0.0 { 0 } else { (((rp / rate) * 3_600_000.0).round() as i64).min(MAX_ETA_EXHAUST_MS) })
}

fn enrich_quota_bucket(
    row: &VersionedRow<QuotaBucket>,
    active_counts: &HashMap<String, usize>,
    assigned_counts: &HashMap<String, usize>,
    derived_burn: Option<f64>,
    prefer_derived: bool,
    now_ms: i64,
) -> Value {
    let b = &row.record;
    let rem_pct = if b.no_limit { Some(100.0) } else { round_pct(b.remaining_fraction) };
    let used_pct = rem_pct.map(|p| ((100.0 - p) * 10.0).round() / 10.0);
    let used_units_est = match (b.capacity, b.remaining_units_est) {
        (Some(cap), Some(rem)) => Some((cap - rem).max(0.0)),
        _ => None,
    };
    let is_stale = now_ms.saturating_sub(b.updated_ms) > impromptu_models::QUOTA_BURN_WINDOW_MS;
    let burn_pct_per_hr = if b.no_limit {
        None
    } else if prefer_derived || is_stale {
        derived_burn
    } else {
        match b.burn_pct_per_hr {
            Some(r) if r >= 0.0 => Some(r),
            Some(neg) => derived_burn.or_else(|| Some((-neg).max(0.0))),
            None => derived_burn,
        }
    };
    let eta_exhaust_ms = compute_eta_exhaust_ms(b.no_limit, rem_pct, burn_pct_per_hr, b.delta_pct);
    json!({
        "bucket_key": b.bucket_key, "provider": b.provider, "surface": b.surface,
        "rollup_group": b.rollup_group,
        "bucket_id": b.bucket_id, "display_name": b.display_name, "sharing_scope": b.sharing_scope,
        "capacity": b.capacity, "capacity_unit": b.capacity_unit, "window": b.window, "no_limit": b.no_limit,
        "remaining_fraction": b.remaining_fraction, "remaining_pct": rem_pct, "used_pct": used_pct,
        "remaining_units_est": b.remaining_units_est, "used_units_est": used_units_est,
        "reset_time_ms": b.reset_time_ms, "reset_in_ms": b.reset_time_ms.map(|ts| (ts - now_ms).max(0)),
        "burn_pct_per_hr": burn_pct_per_hr, "eta_exhaust_ms": eta_exhaust_ms, "delta_pct": b.delta_pct,
        "active_agents_count": active_counts.get(&b.bucket_key).copied().unwrap_or(0),
        "assigned_agents_count": assigned_counts.get(&b.bucket_key).copied().unwrap_or(0),
        "meta": b.meta, "updated_ms": b.updated_ms, "updated_at": row.updated_at, "version": row.version,
    })
}

struct SwitchCandidate<'a> {
    score: (u8, i64, u8, u8),
    model: &'a Value,
    bucket: Option<&'a QuotaBucket>,
    headroom_pct: Option<f64>,
}

fn pick_switch_candidate<'a>(
    cur_model_name: &str,
    cur_provider: Option<&str>,
    cur_fraction: Option<f64>,
    models: &'a [Value],
    bucket_by_key: &HashMap<String, &'a QuotaBucket>,
    now_ms: i64,
) -> Option<(&'a Value, Option<&'a QuotaBucket>, Option<f64>)> {
    let mut best: Option<SwitchCandidate<'a>> = None;
    for cand in models {
        let cand_id = cand
            .get("slug")
            .and_then(Value::as_str)
            .or_else(|| cand.get("id").and_then(Value::as_str))
            .unwrap_or("");
        let is_low = cand.get("status").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case("low"));
        if cand_id.is_empty() || cand_id == cur_model_name || is_low || !model_is_healthy(cand, now_ms) {
            continue;
        }
        let bkey = model_bucket_key(cand);
        let bucket = bkey.as_deref().and_then(|k| bucket_by_key.get(k).copied());
        let (no_limit, rem_frac) = match bucket {
            Some(b) if b.no_limit => (true, Some(1.0)),
            Some(b) => (false, b.remaining_fraction),
            None => (false, None),
        };
        if !no_limit {
            if let Some(f) = rem_frac {
                if (f < HEALTHY_ALT_HEADROOM && cur_fraction.is_some_and(|cf| f <= cf + 0.15))
                    || f <= LOW_HEADROOM_THRESHOLD
                {
                    continue;
                }
            }
        }
        let status_live = u8::from(
            cand.get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("live")),
        );
        let headroom_bps =
            if no_limit { 10_000 } else { (rem_frac.unwrap_or(0.5) * 10_000.0).round() as i64 };
        let in_cfg = u8::from(
            cand.get("in_config")
                .and_then(Value::as_bool)
                .or_else(|| {
                    cand.get("meta").and_then(|m| m.get("in_config")).and_then(Value::as_bool)
                })
                .unwrap_or(true),
        );
        let same_prov = u8::from(
            cur_provider.is_some() && cand.get("provider").and_then(Value::as_str) == cur_provider,
        );
        let score = (status_live, headroom_bps, in_cfg, same_prov);
        if best.as_ref().is_none_or(|b| score > b.score) {
            best = Some(SwitchCandidate {
                score,
                model: cand,
                bucket,
                headroom_pct: round_pct(rem_frac),
            });
        }
    }
    best.map(|c| (c.model, c.bucket, c.headroom_pct))
}

#[derive(Serialize)]
struct SwitchRecommendation {
    #[serde(skip_serializing_if = "Option::is_none")]
    store_id: Option<String>,
    agent_id: String,
    current_model: String,
    current_bucket: Option<String>,
    current_headroom_pct: Option<f64>,
    reason: String,
    severity: &'static str,
    recommended_model: Option<String>,
    recommended_bucket: Option<String>,
    recommended_headroom_pct: Option<f64>,
}

pub(crate) fn build_switch_plan(
    agents: &[Value],
    models: &[Value],
    bucket_rows: &[VersionedRow<QuotaBucket>],
    now_ms: i64,
) -> Vec<Value> {
    let bucket_by_key: HashMap<String, &QuotaBucket> =
        bucket_rows.iter().map(|r| (r.record.bucket_key.clone(), &r.record)).collect();
    let bucket_by_id: HashMap<String, &QuotaBucket> =
        bucket_rows.iter().map(|r| (r.record.bucket_id.clone(), &r.record)).collect();

    let mut recs = Vec::new();
    for agent in agents {
        let Some(agent_id) = agent.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(cur_model_name) = agent_effective_model(agent) else {
            continue;
        };
        let cur_entry = find_model_entry(models, &cur_model_name);
        let cur_bucket_key = cur_entry.and_then(model_bucket_key);
        let cur_bucket = cur_bucket_key
            .as_deref()
            .and_then(|k| bucket_by_key.get(k).or_else(|| bucket_by_id.get(k)))
            .copied();

        let is_unavailable = cur_entry.is_some_and(|m| !model_is_healthy(m, now_ms));
        let recent_429 = agent
            .get("meta")
            .and_then(|m| m.get("recent_429_count"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cur_frac =
            cur_bucket.and_then(|b| if b.no_limit { Some(1.0) } else { b.remaining_fraction });
        let status_low = cur_entry
            .and_then(|m| m.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("low"));
        let low_headroom = status_low
            || (cur_bucket.is_some_and(|b| !b.no_limit)
                && cur_frac.is_some_and(|f| f <= LOW_HEADROOM_THRESHOLD));

        if !is_unavailable && recent_429 == 0 && !low_headroom {
            continue;
        }

        let mut reasons = Vec::new();
        if is_unavailable {
            let status = cur_entry
                .and_then(|m| m.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("unavailable");
            reasons.push(format!("model status is {status}"));
        }
        if recent_429 > 0 {
            reasons.push(format!("{recent_429} recent 429 rate-limit error(s)"));
        }
        if low_headroom {
            let pct = round_pct(cur_frac).unwrap_or(0.0);
            reasons.push(format!("bucket headroom {pct:.1}%"));
        }

        let severity = if is_unavailable
            || recent_429 > 0
            || cur_frac.is_some_and(|f| f <= CRITICAL_HEADROOM_THRESHOLD)
        {
            "P0"
        } else {
            "P1"
        };

        let cur_provider = cur_entry.and_then(|m| m.get("provider")).and_then(Value::as_str);
        let alt = pick_switch_candidate(
            &cur_model_name,
            cur_provider,
            cur_frac,
            models,
            &bucket_by_key,
            now_ms,
        );
        let (rec_model, rec_bucket, rec_pct) = match alt {
            Some((m, b, pct)) => (
                m.get("slug")
                    .and_then(Value::as_str)
                    .or_else(|| m.get("id").and_then(Value::as_str))
                    .map(str::to_string),
                b.map(|bk| bk.bucket_key.clone()),
                pct,
            ),
            None => (None, None, None),
        };

        let rec = SwitchRecommendation {
            store_id: agent.get("store_id").and_then(Value::as_str).map(str::to_string),
            agent_id: agent_id.to_string(),
            current_model: cur_model_name,
            current_bucket: cur_bucket.map(|b| b.bucket_key.clone()).or(cur_bucket_key),
            current_headroom_pct: round_pct(cur_frac),
            reason: reasons.join("; "),
            severity,
            recommended_model: rec_model,
            recommended_bucket: rec_bucket,
            recommended_headroom_pct: rec_pct,
        };
        if let Ok(v) = serde_json::to_value(rec) {
            recs.push(v);
        }
    }
    recs
}

const ACTIVE_AGENT_STATUSES: &[&str] =
    &["working", "running", "busy", "streaming", "thinking", "active", "in_progress"];
const EXITED_AGENT_STATUSES: &[&str] = &["retired", "exited", "dead", "reaped", "terminated"];
const OFFLINE_AGENT_STATUSES: &[&str] = &["offline", "stopped"];
const EFFORT_SUFFIXES: &[&str] = &["-xhigh", "-high", "-medium", "-low", "-minimal", "-none"];

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn agent_tags(agent: &Value) -> Vec<&str> {
    agent
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::trim).collect())
        .unwrap_or_default()
}

fn find_model_entry_for_provider<'a>(
    models: &'a [Value],
    provider: &str,
    bare: &str,
) -> Option<&'a Value> {
    models.iter().find(|m| {
        let same_prov = non_empty_str(m.get("provider"))
            .is_some_and(|p| p.eq_ignore_ascii_case(provider));
        if !same_prov {
            return false;
        }
        let id = non_empty_str(m.get("id")).unwrap_or("");
        let slug = non_empty_str(m.get("slug")).unwrap_or("");
        let id_bare = id.split_once(':').map_or(id, |(_, rest)| rest);
        id == bare || slug == bare || id_bare == bare
    })
}

fn resolve_model_entry<'a>(models: &'a [Value], raw_needle: &str) -> Option<&'a Value> {
    let trimmed = raw_needle.trim();
    let needle = trimmed.strip_prefix("model:").unwrap_or(trimmed);
    if needle.is_empty() {
        return None;
    }
    if let Some(hit) = find_model_entry(models, needle) {
        return Some(hit);
    }
    let (prov, after_colon) = match needle.split_once(':') {
        Some((p, rest)) if !p.is_empty() && !rest.is_empty() => (Some(p), rest),
        _ => (None, needle),
    };
    if let Some(p) = prov {
        if let Some(hit) =
            find_model_entry_for_provider(models, p, after_colon).or_else(|| find_model_entry(models, after_colon))
        {
            return Some(hit);
        }
    }
    if let Some((_, bare)) = after_colon.rsplit_once('/') {
        if !bare.is_empty() {
            if let Some(p) = prov {
                if let Some(hit) = find_model_entry_for_provider(models, p, bare) {
                    return Some(hit);
                }
            }
            if let Some(hit) = find_model_entry(models, bare) {
                return Some(hit);
            }
        }
    }
    None
}

fn model_slot_id(m: &Value) -> Option<&str> {
    let meta = m.get("meta");
    non_empty_str(m.get("slot_id"))
        .or_else(|| non_empty_str(meta.and_then(|x| x.get("slot_id"))))
        .or_else(|| non_empty_str(m.get("slot_family")))
        .or_else(|| non_empty_str(meta.and_then(|x| x.get("slot_family"))))
        .or_else(|| non_empty_str(meta.and_then(|x| x.get("slotFamily"))))
        .or_else(|| non_empty_str(m.get("guardrail_bounds").and_then(|g| g.get("slot_id"))))
        .or_else(|| non_empty_str(m.get("slot_telemetry").and_then(|s| s.get("slot_id"))))
        .or_else(|| {
            non_empty_str(meta.and_then(|x| x.get("slot_telemetry")).and_then(|s| s.get("slot_id")))
        })
}

fn bucket_slot_id(b: &QuotaBucket) -> Option<&str> {
    b.bucket_key
        .strip_prefix("slot:")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            non_empty_str(
                b.meta
                    .get("guardrail")
                    .and_then(|g| g.get("slotId").or_else(|| g.get("slot_id"))),
            )
        })
        .or_else(|| non_empty_str(b.meta.get("slot_id").or_else(|| b.meta.get("slotId"))))
}

fn agent_model_candidates<'a>(
    agent: &'a Value,
    tags: &[&'a str],
    default_model: Option<&'a str>,
) -> Vec<Cow<'a, str>> {
    let meta = agent.get("meta");
    let spec = agent.get("spec");
    let mut out: Vec<Cow<'a, str>> = Vec::new();
    let mut push = |raw: Option<&'a str>| {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        let val = if s.eq_ignore_ascii_case("default") {
            match default_model {
                Some(dm) if !dm.trim().is_empty() => dm.trim(),
                _ => s,
            }
        } else {
            s
        };
        if !out.iter().any(|existing| existing.as_ref() == val) {
            out.push(Cow::Borrowed(val));
        }
    };
    push(non_empty_str(meta.and_then(|m| m.get("resolved_model"))));
    push(non_empty_str(agent.get("resolved_model")));
    push(non_empty_str(meta.and_then(|m| m.get("runtime_model"))));
    push(non_empty_str(agent.get("runtime_model")));
    push(non_empty_str(meta.and_then(|m| m.get("active_model"))));
    push(non_empty_str(agent.get("active_model")));
    push(non_empty_str(agent.get("model")));
    push(non_empty_str(meta.and_then(|m| m.get("model"))));
    push(non_empty_str(spec.and_then(|s| s.get("model"))));
    for t in tags {
        if let Some(m) = t.strip_prefix("model:") {
            push(Some(m));
        }
    }
    push(non_empty_str(meta.and_then(|m| m.get("last_model"))));
    if let Some(prov) = non_empty_str(agent.get("provider"))
        .or_else(|| non_empty_str(meta.and_then(|m| m.get("provider"))))
        .or_else(|| non_empty_str(spec.and_then(|s| s.get("provider"))))
    {
        let mut with_prov = Vec::with_capacity(out.len() * 2);
        for c in out {
            if !c.contains(':') {
                let p = format!("{prov}:{c}");
                if !with_prov.iter().any(|existing: &Cow<'a, str>| existing.as_ref() == p.as_str()) {
                    with_prov.push(Cow::Owned(p));
                }
            }
            if !with_prov.iter().any(|existing| existing.as_ref() == c.as_ref()) {
                with_prov.push(c);
            }
        }
        out = with_prov;
    }
    out
}

fn follow_virtual_model<'a>(models: &'a [Value], mut entry: &'a Value) -> &'a Value {
    for _ in 0..3 {
        if model_bucket_key(entry).is_some() || model_slot_id(entry).is_some() {
            break;
        }
        let meta = entry.get("meta");
        let target = non_empty_str(entry.get("resolved_model"))
            .or_else(|| non_empty_str(meta.and_then(|m| m.get("resolved_model"))))
            .or_else(|| non_empty_str(entry.get("target_model")))
            .or_else(|| non_empty_str(meta.and_then(|m| m.get("target_model"))))
            .or_else(|| {
                entry
                    .get("targets")
                    .or_else(|| meta.and_then(|m| m.get("targets")))
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.iter().find_map(|v| non_empty_str(Some(v))))
            });
        let Some(next) = target.and_then(|t| resolve_model_entry(models, t)) else {
            break;
        };
        if std::ptr::eq(next, entry) {
            break;
        }
        entry = next;
    }
    entry
}

/// Classifies an agent UI row into `(is_assigned, is_active, is_working)` for quota-bucket
/// counters (`[P2-3]` equations: `working_agents <= active_agents <= assigned_agents`):
/// - offline / stale standing agents count in `assigned_agents` only
/// - idle online agents count in `assigned_agents` and `active_agents`
/// - currently running turns count in all three (`assigned`, `active`, `working`)
fn classify_agent_for_bucket_counts(agent: &Value, tags: &[&str]) -> (bool, bool, bool) {
    let raw_id = non_empty_str(agent.get("id")).or_else(|| non_empty_str(agent.get("name")));
    if raw_id.is_some_and(|id| id.starts_with("human:"))
        || non_empty_str(agent.get("actor_kind")) == Some("human")
        || tags.contains(&"human")
    {
        return (false, false, false);
    }
    let meta = agent.get("meta");
    let live_status = non_empty_str(agent.get("live_status")).map(str::to_ascii_lowercase);
    let raw_status = non_empty_str(agent.get("status"))
        .or_else(|| non_empty_str(agent.get("state")))
        .map(str::to_ascii_lowercase);
    let meta_status =
        non_empty_str(meta.and_then(|m| m.get("status"))).map(str::to_ascii_lowercase);
    let lifecycle = non_empty_str(agent.get("lifecycle")).map(str::to_ascii_lowercase);
    let in_set = |s: &Option<String>, set: &[&str]| s.as_deref().is_some_and(|v| set.contains(&v));

    let retired = agent.get("retired").and_then(Value::as_bool) == Some(true)
        || meta.and_then(|m| m.get("retired")).and_then(Value::as_bool) == Some(true)
        || tags.contains(&"retired")
        || lifecycle.as_deref() == Some("ephemeral_retired")
        || in_set(&live_status, EXITED_AGENT_STATUSES)
        || in_set(&raw_status, EXITED_AGENT_STATUSES)
        || in_set(&meta_status, EXITED_AGENT_STATUSES);
    if retired {
        return (false, false, false);
    }

    let ephemeral = agent.get("ephemeral").and_then(Value::as_bool) == Some(true)
        || meta.and_then(|m| m.get("ephemeral")).and_then(Value::as_bool) == Some(true)
        || tags.contains(&"ephemeral")
        || lifecycle.as_deref() == Some("ephemeral_active");
    let online_flag = agent.get("online").and_then(Value::as_bool);
    let offline = agent.get("offline").and_then(Value::as_bool) == Some(true)
        || meta.and_then(|m| m.get("offline")).and_then(Value::as_bool) == Some(true)
        || meta.and_then(|m| m.get("manually_stopped")).and_then(Value::as_bool) == Some(true)
        || tags.contains(&"offline")
        || in_set(&live_status, OFFLINE_AGENT_STATUSES)
        || in_set(&raw_status, OFFLINE_AGENT_STATUSES)
        || in_set(&meta_status, OFFLINE_AGENT_STATUSES);
    let stale = agent.get("stale").and_then(Value::as_bool) == Some(true)
        || live_status.as_deref() == Some("stale");
    let paged_out = meta.and_then(|m| m.get("paged_out")).and_then(Value::as_bool) == Some(true)
        || tags.contains(&"paged_out");
    if ephemeral && !paged_out && (offline || stale || online_flag == Some(false)) {
        return (false, false, false);
    }

    if offline || stale || online_flag == Some(false) {
        return (true, false, false);
    }
    let status = live_status
        .as_deref()
        .or(raw_status.as_deref())
        .or(meta_status.as_deref());
    let active_turn = meta.and_then(|m| m.get("active_turn")).and_then(Value::as_bool);
    let has_working_on = non_empty_str(agent.get("working_on")).is_some();
    let is_working = match status {
        Some(st) => ACTIVE_AGENT_STATUSES.contains(&st),
        None => has_working_on || active_turn == Some(true),
    };
    (true, true, is_working)
}

struct BucketAgentCounts {
    working: HashMap<String, usize>,
    active: HashMap<String, usize>,
    assigned: HashMap<String, usize>,
}

fn resolve_agent_bucket_keys(
    entry: &Value,
    known_keys: &HashSet<&str>,
    by_provider_bucket_id: &HashMap<(String, &str), Vec<&str>>,
    by_slot_id: &HashMap<&str, Vec<&str>>,
) -> BTreeSet<String> {
    let mut matched = BTreeSet::new();
    let meta_obj = entry.get("meta").and_then(Value::as_object);
    let prov = non_empty_str(entry.get("provider")).map(str::to_ascii_lowercase);
    let mut resolve_key = |raw: &str| {
        let k = raw.trim();
        if k.is_empty() {
            return;
        }
        if known_keys.contains(k) {
            matched.insert(k.to_string());
            return;
        }
        if let Some(sid) = k.strip_prefix("slot:").map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(keys) = by_slot_id.get(sid) {
                for sk in keys {
                    matched.insert((*sk).to_string());
                }
                return;
            }
        }
        if let Some(ref p) = prov {
            if let Some(keys) = by_provider_bucket_id.get(&(p.clone(), k)) {
                for pk in keys {
                    matched.insert((*pk).to_string());
                }
                return;
            }
        }
        matched.insert(k.to_string());
    };

    let mut had_explicit_effective = false;
    for src in [entry.get("effective_bucket_keys"), meta_obj.and_then(|m| m.get("effective_bucket_keys"))] {
        if let Some(arr) = src.and_then(Value::as_array) {
            for item in arr.iter().filter_map(Value::as_str) {
                had_explicit_effective = true;
                resolve_key(item);
            }
        }
    }
    if !had_explicit_effective {
        let keys = impromptu_models::extract_effective_bucket_keys(
            entry.as_object(),
            meta_obj,
            non_empty_str(entry.get("provider")),
            non_empty_str(entry.get("surface")).or_else(|| meta_obj.and_then(|m| non_empty_str(m.get("surface")))),
            non_empty_str(entry.get("bucket_id")),
        );
        for k in keys {
            resolve_key(&k);
        }
    }
    if let Some(bk) = model_bucket_key(entry) {
        if known_keys.contains(bk.as_str()) {
            matched.insert(bk);
        } else if let Some(ref p) = prov {
            if let Some(keys) = by_provider_bucket_id.get(&(p.clone(), bk.as_str())) {
                for pk in keys {
                    matched.insert((*pk).to_string());
                }
            } else {
                matched.insert(bk);
            }
        } else {
            matched.insert(bk);
        }
    }
    if let Some(sid) = model_slot_id(entry) {
        if let Some(keys) = by_slot_id.get(sid) {
            for sk in keys {
                matched.insert((*sk).to_string());
            }
        } else {
            let slot_key = format!("slot:{sid}");
            if known_keys.contains(slot_key.as_str()) {
                matched.insert(slot_key);
            }
        }
    }
    if let Some(arr) = entry
        .get("buckets")
        .or_else(|| meta_obj.and_then(|m| m.get("buckets")))
        .and_then(Value::as_array)
    {
        for b in arr.iter().filter_map(Value::as_str) {
            if known_keys.contains(b) {
                matched.insert(b.to_string());
            }
        }
    }
    matched
}

fn count_bucket_agents(
    agents: &[Value],
    models: &[Value],
    bucket_rows: &[VersionedRow<QuotaBucket>],
    default_model: Option<&str>,
) -> BucketAgentCounts {
    let mut counts = BucketAgentCounts {
        working: HashMap::new(),
        active: HashMap::new(),
        assigned: HashMap::new(),
    };
    if agents.is_empty() {
        return counts;
    }
    let known_keys: HashSet<&str> =
        bucket_rows.iter().map(|r| r.record.bucket_key.as_str()).collect();
    let mut by_provider_bucket_id: HashMap<(String, &str), Vec<&str>> = HashMap::new();
    let mut by_slot_id: HashMap<&str, Vec<&str>> = HashMap::new();
    for row in bucket_rows {
        let b = &row.record;
        if !b.bucket_id.is_empty() {
            by_provider_bucket_id
                .entry((b.provider.to_ascii_lowercase(), b.bucket_id.as_str()))
                .or_default()
                .push(b.bucket_key.as_str());
        }
        if let Some(sid) = bucket_slot_id(b) {
            by_slot_id.entry(sid).or_default().push(b.bucket_key.as_str());
        }
    }
    let mut agents_by_id: HashMap<&str, &Value> = HashMap::with_capacity(agents.len());
    for a in agents {
        if let Some(raw_id) = non_empty_str(a.get("id")).or_else(|| non_empty_str(a.get("name"))) {
            let clean = raw_id.strip_prefix("agent:").unwrap_or(raw_id);
            agents_by_id.entry(clean).or_insert(a);
        }
    }
    let mut seen_agents: HashSet<&str> = HashSet::with_capacity(agents.len());
    for agent in agents {
        let tags = agent_tags(agent);
        let (is_assigned, is_active, is_working) = classify_agent_for_bucket_counts(agent, &tags);
        if !is_assigned {
            continue;
        }
        if let Some(raw_id) =
            non_empty_str(agent.get("id")).or_else(|| non_empty_str(agent.get("name")))
        {
            let clean = raw_id.strip_prefix("agent:").unwrap_or(raw_id);
            if !seen_agents.insert(clean) {
                continue;
            }
        }
        let mut candidates = agent_model_candidates(agent, &tags, default_model);
        if candidates.is_empty() {
            let meta = agent.get("meta");
            let parent_id = non_empty_str(agent.get("parent_agent_id"))
                .or_else(|| non_empty_str(meta.and_then(|m| m.get("parent_agent_id"))))
                .or_else(|| non_empty_str(meta.and_then(|m| m.get("parent_actor_id"))))
                .or_else(|| tags.iter().find_map(|t| t.strip_prefix("fork_of:")))
                .map(|p| p.strip_prefix("agent:").unwrap_or(p));
            if let Some(parent) = parent_id.and_then(|pid| agents_by_id.get(pid).copied()) {
                let ptags = agent_tags(parent);
                candidates = agent_model_candidates(parent, &ptags, default_model);
            }
        }
        if candidates.is_empty() {
            continue;
        }
        let resolved_entry = candidates
            .iter()
            .find_map(|c| resolve_model_entry(models, c.as_ref()))
            .map(|e| follow_virtual_model(models, e));
        let mut matched_buckets = match resolved_entry {
            Some(entry) => resolve_agent_bucket_keys(
                entry,
                &known_keys,
                &by_provider_bucket_id,
                &by_slot_id,
            ),
            None => BTreeSet::new(),
        };
        let has_known_slot = matched_buckets.iter().any(|k| k.starts_with("slot:"));
        if !has_known_slot {
            // Fallback when an agent references a direct bucket key or an uncatalogued effort suffix
            // (e.g. `pool-b-xhigh` -> `slot:pool-b`).
            let entry_id = resolved_entry.and_then(|e| non_empty_str(e.get("id")));
            for raw_cand in entry_id.into_iter().chain(candidates.iter().map(Cow::as_ref)) {
                let raw = raw_cand.strip_prefix("model:").unwrap_or(raw_cand);
                if resolved_entry.is_none() && known_keys.contains(raw) {
                    matched_buckets.insert(raw.to_string());
                    break;
                }
                let after_colon = raw.split_once(':').map_or(raw, |(_, r)| r);
                let bare = after_colon.rsplit_once('/').map_or(after_colon, |(_, r)| r);
                let mut hit_keys = by_slot_id.get(bare);
                if hit_keys.is_none() {
                    for suffix in EFFORT_SUFFIXES {
                        if let Some(stem) = bare.strip_suffix(suffix) {
                            if let Some(ks) = by_slot_id.get(stem) {
                                hit_keys = Some(ks);
                                break;
                            }
                        }
                    }
                }
                if let Some(keys) = hit_keys {
                    for k in keys {
                        matched_buckets.insert((*k).to_string());
                    }
                    break;
                }
            }
        }
        for bkey in matched_buckets {
            *counts.assigned.entry(bkey.clone()).or_insert(0) += 1;
            if is_active {
                *counts.active.entry(bkey.clone()).or_insert(0) += 1;
            }
            if is_working {
                *counts.working.entry(bkey).or_insert(0) += 1;
            }
        }
    }
    counts
}

fn sort_quota_bucket_rows(rows: &mut [VersionedRow<QuotaBucket>]) {
    rows.sort_by(|a, b| {
        (
            a.record.provider.to_ascii_lowercase(),
            a.record.surface.to_ascii_lowercase(),
            a.record.bucket_key.to_ascii_lowercase(),
        )
            .cmp(&(
                b.record.provider.to_ascii_lowercase(),
                b.record.surface.to_ascii_lowercase(),
                b.record.bucket_key.to_ascii_lowercase(),
            ))
    });
}

fn list_quota_buckets_readonly(store: &Store) -> Result<Vec<VersionedRow<QuotaBucket>>, String> {
    let target = telemetry_store(store)?;
    let mut rows = target.try_table_query_versioned::<QuotaBucket>(TableQuery::new().limit(2000))?;
    sort_quota_bucket_rows(&mut rows);
    Ok(rows)
}

fn normalize_introspected_quota_bucket_row(mut r: RowData) -> RowData {
    if let Some(v) = r.columns.get_mut("no_limit") {
        if let SqlVal::Int(n) = *v {
            *v = SqlVal::Bool(n != 0);
        }
    }
    if let Some(v) = r.columns.get_mut("meta") {
        if let SqlVal::Text(ref s) = *v {
            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                *v = SqlVal::Json(parsed);
            }
        }
    }
    r
}

type QuotaBucketsAndMarker = (Vec<VersionedRow<QuotaBucket>>, Option<(i64, String, u64)>);

fn try_parse_buckets_and_samples_snapshot(
    bucket_raw: &[RowData],
    sample_raw: &[RowData],
) -> Result<QuotaBucketsAndMarker, String> {
    let mut rows = bucket_raw
        .iter()
        .map(|r| {
            let norm = normalize_introspected_quota_bucket_row(r.clone());
            Ok(VersionedRow {
                record: QuotaBucket::from_row(&norm)?,
                version: norm.version.unwrap_or(1),
                updated_at: norm.updated_at.unwrap_or(0),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    sort_quota_bucket_rows(&mut rows);
    let sample_marker = sample_raw
        .first()
        .map(QuotaSample::from_row)
        .transpose()?
        .as_ref()
        .map(crate::services::quota_sample_marker_from_row);
    Ok((rows, sample_marker))
}

fn read_quota_buckets_and_samples_marker(
    store: &Store,
) -> Result<QuotaBucketsAndMarker, String> {
    let target = telemetry_store(store)?;
    if let Ok(snap) = target.read_snapshot(vec![
        StoreRead::TableQuery {
            table: QuotaBucket::SCHEMA.name.to_string(),
            query: TableQuery::new().limit(2000),
        },
        StoreRead::TableQuery {
            table: QuotaSample::SCHEMA.name.to_string(),
            query: TableQuery::new().order_by(OrderBy::desc("ts_ms")).limit(1),
        },
    ]) {
        if let [StoreReadResult::TableRows(bucket_raw), StoreReadResult::TableRows(sample_raw)] =
            snap.results.as_slice()
        {
            if let Ok(parsed) = try_parse_buckets_and_samples_snapshot(bucket_raw, sample_raw) {
                return Ok(parsed);
            }
        }
    }
    let rows = list_quota_buckets_readonly(store)?;
    let sample_marker = crate::services::query_quota_samples_marker(store);
    Ok((rows, sample_marker))
}

fn query_quota_samples_since_readonly(
    store: &Store,
    since_ms: i64,
) -> Result<Vec<QuotaSample>, String> {
    const PAGE: usize = 5000;
    const CAP: usize = 100_000;
    let target = telemetry_store(store)?;
    let mut out = Vec::new();
    let mut cursor_ts = since_ms;
    let mut prev_key: Option<(i64, String)> = None;
    while out.len() < CAP {
        let q = TableQuery::new()
            .filter(Filter::gte("ts_ms", cursor_ts))
            .order_by(OrderBy::asc("ts_ms"))
            .order_by(OrderBy::asc("id"))
            .limit(PAGE);
        let batch = target.try_table_query::<QuotaSample>(q)?;
        let raw_len = batch.len();
        if raw_len == 0 {
            break;
        }
        let last_key = batch.last().map(|s| (s.ts_ms, s.id.clone()));
        for s in batch {
            if let Some(ref pk) = prev_key {
                if (s.ts_ms, s.id.clone()) <= *pk {
                    continue;
                }
            }
            out.push(s);
            if out.len() >= CAP {
                break;
            }
        }
        if raw_len < PAGE || out.len() >= CAP {
            break;
        }
        if let Some((last_ts, _)) = &last_key {
            cursor_ts = *last_ts;
            prev_key = last_key;
        } else {
            break;
        }
    }
    Ok(out)
}

fn resolve_missing_bucket_burns(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &Path,
    bucket_rows: &[VersionedRow<QuotaBucket>],
    samples_marker: Option<Option<(i64, String, u64)>>,
    now_ms: i64,
) -> Result<HashMap<String, Option<f64>>, String> {
    let missing: Vec<&str> = bucket_rows
        .iter()
        .filter(|r| {
            !r.record.no_limit
                && (r.record.burn_pct_per_hr.is_none_or(|v| v < 0.0)
                    || now_ms.saturating_sub(r.record.updated_ms)
                        > impromptu_models::QUOTA_BURN_WINDOW_MS)
        })
        .map(|r| r.record.bucket_key.as_str())
        .collect();
    if missing.is_empty() {
        return Ok(HashMap::new());
    }
    let mut burn_map =
        cfg.caches.as_ref().map(|c| c.0.snapshot_burn_map(store_path)).unwrap_or_default();
    if samples_marker != Some(None) {
        let floor = (now_ms - BOUNDED_BURN_LOOKBACK_MS).max(0);
        let since_ms = if missing.iter().any(|k| !burn_map.contains_key(*k)) {
            floor
        } else {
            missing
                .iter()
                .filter_map(|k| burn_map.get(*k))
                .map(|b| b.last_sample_ts_ms.unwrap_or(b.checked_at_ms))
                .min()
                .unwrap_or(now_ms)
                .saturating_sub(60_000)
                .max(floor)
        };
        let mut new_samples = query_quota_samples_since_readonly(store, since_ms)?;
        new_samples.sort_by_key(|s| s.ts_ms);
        for s in &new_samples {
            if let Some(frac) = s.remaining_fraction {
                burn_map.entry(s.bucket_key.clone()).or_default().push_sample(s.ts_ms, frac);
            }
        }
    }
    for k in &missing {
        burn_map.entry((*k).to_string()).or_default().checked_at_ms = now_ms;
    }
    let out = missing
        .iter()
        .map(|k| ((*k).to_string(), burn_map.get(*k).and_then(|b| b.burn_pct_per_hr_at(now_ms))))
        .collect();
    if let Some(ref c) = cfg.caches {
        c.0.store_burn_map(store_path, burn_map);
    }
    Ok(out)
}

pub(super) fn enrich_sorted_quota_buckets(
    bucket_rows: &[VersionedRow<QuotaBucket>],
    agents: &[Value],
    models: &[Value],
    default_model: Option<&str>,
    derived_burns: &HashMap<String, Option<f64>>,
    prefer_derived: bool,
    now_ms: i64,
) -> Vec<Value> {
    let counts = count_bucket_agents(agents, models, bucket_rows, default_model);
    let mut enriched: Vec<(usize, f64, String, Value)> = bucket_rows
        .iter()
        .map(|row| {
            let active = counts.working.get(&row.record.bucket_key).copied().unwrap_or(0);
            let rem =
                if row.record.no_limit { 1.0 } else { row.record.remaining_fraction.unwrap_or(0.0) };
            let burn = derived_burns.get(&row.record.bucket_key).copied().flatten();
            let val = enrich_quota_bucket(
                row,
                &counts.working,
                &counts.assigned,
                burn,
                prefer_derived,
                now_ms,
            );
            (active, rem, row.record.bucket_key.clone(), val)
        })
        .collect();
    enriched.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| b.1.total_cmp(&a.1)).then_with(|| a.2.cmp(&b.2))
    });
    enriched.into_iter().map(|e| e.3).collect()
}

fn hash_str_map(h: &mut std::collections::hash_map::DefaultHasher, m: &HashMap<String, String>) {
    use std::hash::Hash;
    let mut pairs: Vec<(&str, &str)> = m.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    pairs.sort_unstable();
    pairs.hash(h);
}

fn usage_summary_meta_digest(
    agent_models: &HashMap<String, String>,
    model_lookup: &ModelMetaLookup,
    store_working: &HashMap<String, bool>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    hash_str_map(&mut h, agent_models);
    hash_str_map(&mut h, &model_lookup.slots);
    hash_str_map(&mut h, &model_lookup.buckets);
    hash_str_map(&mut h, &model_lookup.model_regimes);
    hash_str_map(&mut h, &model_lookup.bucket_regimes);
    let mut working: Vec<(&str, bool)> =
        store_working.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    working.sort_unstable();
    working.hash(&mut h);
    h.finish()
}

pub(crate) fn get_or_refresh_observatory_snapshot(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &Path,
    agents_opt: Option<&[Value]>,
    now_ms: i64,
) -> Result<std::sync::Arc<ObservatoryCacheEntry>, String> {
    build_observatory_snapshot(cfg, store, store_path, agents_opt, now_ms, false)
}

/// Collects `(roster_agents, all_agents)` from `agent_list` plus any `agent`/`actor` graph nodes
/// (excluding `human`), preserving top-level `body.{model,provider,status,role,...}` fields that
/// `ActorBody` omits when nodes are written directly via `PutNode`.
pub(super) fn collect_observatory_agents(
    store: &Store,
    stale_after_secs: u64,
    now_ms: i64,
) -> Result<(Vec<Value>, Vec<Value>), String> {
    let all = agent_list(store, None, None)?;
    let raw_nodes = store.node_query(NodeQuery {
        any_tags: vec!["agent".into(), "actor".into()],
        exclude_tags: vec!["human".into()],
        ..Default::default()
    })?;
    let mut node_by_id: HashMap<&str, &impromptu_store::Node> =
        HashMap::with_capacity(raw_nodes.len());
    for n in &raw_nodes {
        if !n.deleted {
            node_by_id.insert(n.id.as_str(), n);
        }
    }
    let merge_body_fields = |val: &mut Value, raw_id: &str| {
        let Some(node) = node_by_id.get(raw_id) else { return };
        let Some(body) = node.body.as_object() else { return };
        let Some(obj) = val.as_object_mut() else { return };
        for k in [
            "model",
            "provider",
            "status",
            "role",
            "resolved_model",
            "runtime_model",
            "active_model",
        ] {
            if !obj.contains_key(k) {
                if let Some(v) = body.get(k) {
                    obj.insert(k.to_string(), v.clone());
                }
            }
        }
    };

    let mut roster = Vec::with_capacity(all.len());
    let mut all_json = Vec::with_capacity(all.len());
    let mut seen_ids: HashSet<String> = HashSet::with_capacity(all.len());
    for row in &all {
        let mut val = actor_to_ui_json(row, stale_after_secs, now_ms).3;
        merge_body_fields(&mut val, &row.id);
        let clean_id = row.short_id().to_string();
        seen_ids.insert(clean_id);
        if is_roster_visible_actor(row, stale_after_secs, now_ms) {
            roster.push(val.clone());
        }
        all_json.push(val);
    }
    for n in &raw_nodes {
        if n.deleted || n.id.starts_with("human:") || n.tags.iter().any(|t| t == "human") {
            continue;
        }
        let clean_id = n.id.strip_prefix("agent:").unwrap_or(n.id.as_str()).trim();
        if clean_id.is_empty() || !seen_ids.insert(clean_id.to_string()) {
            continue;
        }
        let mut obj = n.body.as_object().cloned().unwrap_or_default();
        obj.insert("id".into(), Value::String(clean_id.to_string()));
        if !n.tags.is_empty() {
            obj.insert("tags".into(), json!(n.tags));
        }
        let val = Value::Object(obj);
        roster.push(val.clone());
        all_json.push(val);
    }
    Ok((roster, all_json))
}

fn build_observatory_snapshot(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &Path,
    agents_opt: Option<&[Value]>,
    now_ms: i64,
    allow_stale_usage: bool,
) -> Result<std::sync::Arc<ObservatoryCacheEntry>, String> {
    if let Some(snap) = cfg.caches.as_ref().and_then(|c| c.0.try_get_observatory(store, store_path)) {
        return Ok(snap);
    }
    // Only serialize behind `observatory_flight_lock` when no stale `usage_summary` can satisfy
    // a fast foreground rebuild; otherwise a 24h background usage scan would stall foreground
    // `models`/`quota_buckets` refreshes.
    let can_fast_reuse_usage = allow_stale_usage
        && cfg
            .caches
            .as_ref()
            .is_some_and(|c| c.0.has_stale_usage_summary(store_path));
    let flight = if can_fast_reuse_usage {
        None
    } else {
        cfg.caches.as_ref().map(|c| c.0.observatory_flight_lock(store_path))
    };
    let _flight_guard = flight.as_ref().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(snap) = cfg.caches.as_ref().and_then(|c| c.0.try_get_observatory(store, store_path)) {
        return Ok(snap);
    }
    // Snapshot file stamps BEFORE `head_seq` and queries so concurrent writes during a scan cannot
    // be pinned as already reflected in the cached entry.
    let db_stamp = crate::services::db_file_stamp(store_path);
    let tel_stamp = crate::services::telemetry_db_stamp(store_path);
    let head_seq = store.head_seq().unwrap_or(0);
    let mut cat = crate::load_ui_models(cfg, store, store_path, now_ms)?;
    let (agents, usage_agents): (Cow<'_, [Value]>, Cow<'_, [Value]>) = match agents_opt {
        Some(a) => {
            let (_, all_json) = collect_observatory_agents(store, cfg.stale_after_secs, now_ms)?;
            (Cow::Borrowed(a), Cow::Owned(all_json))
        }
        None => {
            let (roster, all_json) =
                collect_observatory_agents(store, cfg.stale_after_secs, now_ms)?;
            (Cow::Owned(roster), Cow::Owned(all_json))
        }
    };
    let bucket_rows = list_quota_buckets(store)?;
    let derived_burns =
        resolve_missing_bucket_burns(cfg, store, store_path, &bucket_rows, None, now_ms)?;
    let quota_buckets = enrich_sorted_quota_buckets(
        &bucket_rows,
        &agents,
        &cat.models,
        cat.default_model.as_deref(),
        &derived_burns,
        false,
        now_ms,
    );
    let switch_plan = build_switch_plan(&agents, &cat.models, &bucket_rows, now_ms);
    let since_ms = (now_ms - DEFAULT_USAGE_WINDOW_MS).max(0);
    let agent_models = agent_model_map(&usage_agents);
    let model_lookup = ModelMetaLookup::from_models_and_buckets(&cat.models, &quota_buckets);
    let meta_digest = if tel_stamp.is_some() && cfg.caches.is_some() {
        let working = impromptu_telemetry::views::live_store_agent_working(store, now_ms);
        Some(usage_summary_meta_digest(&agent_models, &model_lookup, &working))
    } else {
        None
    };
    let cached_usage = meta_digest.and_then(|digest| {
        cfg.caches.as_ref()?.0.try_get_usage_summary(store_path, tel_stamp, digest, now_ms)
    });
    let (usage_summary, usage_stale) = match cached_usage {
        Some(summary) => (summary, false),
        None => {
            if let Some(stale) = allow_stale_usage
                .then(|| cfg.caches.as_ref()?.0.try_get_stale_usage_summary(store_path))
                .flatten()
            {
                (stale, true)
            } else {
                let uflight = cfg.caches.as_ref().map(|c| c.0.usage_flight_lock(store_path));
                let _uguard = uflight.as_ref().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
                let recheck = meta_digest.and_then(|digest| {
                    cfg.caches
                        .as_ref()?
                        .0
                        .try_get_usage_summary(store_path, tel_stamp, digest, now_ms)
                });
                if let Some(summary) = recheck {
                    (summary, false)
                } else {
                    let usage = query_usage_summary(UsageQuery {
                        store,
                        since_ms,
                        until_ms: None,
                        now_ms,
                        is_all: false,
                        is_peak_hour: false,
                        fixed_step_ms: None,
                        endpoint_filter: None,
                        bucket_filter: None,
                        agent_filter: None,
                        model_filter: None,
                        slot_filter: None,
                        query_filter: None,
                        group_by: None,
                        group_focus: None,
                        rank_by: None,
                        fallback_earliest_ms: None,
                        agent_models: &agent_models,
                        model_lookup: &model_lookup,
                    })?;
                    if let Some(ref cache) = cfg.caches {
                        #[cfg(test)]
                        cache.0.usage_scans.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if let Some(digest) = meta_digest {
                            cache.0.put_usage_summary(
                                store_path,
                                tel_stamp,
                                digest,
                                now_ms,
                                usage.summary.clone(),
                            );
                        }
                    }
                    (usage.summary, false)
                }
            }
        }
    };
    let rollups = build_slot_and_endpoint_rollups_with_buckets(
        &cat.models,
        &usage_summary,
        &quota_buckets,
        None,
    );
    let slim_slot_rollups: Vec<Value> = rollups
        .slot_rollups
        .iter()
        .map(slim_slot_rollup)
        .collect();
    let rollup_slot_ids: HashSet<String> = rollups
        .slot_rollups
        .iter()
        .filter(|sr| sr.get("guardrail_bounds").is_some_and(Value::is_object))
        .filter_map(|sr| non_empty_str(sr.get("slot_id")).map(str::to_string))
        .collect();
    let slim_quota_buckets: Vec<Value> = quota_buckets.iter().map(slim_quota_bucket).collect();
    // Strip heavy time-series arrays (`guardrail_bounds.series_24h` and
    // `slot_telemetry.series_7d`) from cached `models` after precomputing `totals_24h` so
    // `/api/state` serves `slim_models`, `slim_quota_buckets`, and `slim_slot_rollups`
    // (full series remain on `/api/usage/series`).
    for m in &mut cat.models {
        if let Some(gb) = m.get_mut("guardrail_bounds").and_then(Value::as_object_mut) {
            inject_guardrail_totals_24h(gb);
            gb.remove("series_24h");
        }
        if let Some(st) = m.get_mut("slot_telemetry").and_then(Value::as_object_mut) {
            st.remove("series_7d");
        }
    }
    let slim_models =
        cat.models.iter().map(|m| slim_model_for_summary(m, &rollup_slot_ids)).collect();
    let entry = std::sync::Arc::new(ObservatoryCacheEntry {
        cached_at: Instant::now(),
        models: cat.models,
        slim_models,
        default_model: cat.default_model,
        quota_buckets,
        slim_quota_buckets,
        bucket_rows,
        switch_plan,
        usage_summary,
        usage_stale,
        slot_rollups: rollups.slot_rollups,
        slim_slot_rollups,
        endpoint_rollups: rollups.endpoint_rollups,
        mine_usage_summary: rollups.mine_usage_summary,
    });
    if let Some(ref cache) = cfg.caches {
        cache.0.put_models_summary_projection(
            store,
            store_path,
            cfg.config_path.as_deref(),
            entry.slim_models.clone(),
            entry.default_model.clone(),
        );
        cache.0.put_observatory_with_stamps(
            store_path,
            head_seq,
            db_stamp,
            tel_stamp,
            std::sync::Arc::clone(&entry),
        );
    }
    Ok(entry)
}

pub(crate) fn spawn_observatory_bg_refresh(cfg: &ServerConfig, store: &Store, store_path: &Path) {
    let Some(ref cache) = cfg.caches else { return };
    let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
    let Some(_refresh_guard) = cache.0.begin_observatory_refresh(store_path) else { return };
    let cfg_c = cfg.clone();
    let store_c = store.clone();
    let path_c = store_path.to_path_buf();
    let cache_c = std::sync::Arc::clone(&cache.0);
    handle.spawn_blocking(move || {
        let _guard = _refresh_guard;
        let bg_store = cache_c.background_store(&cfg_c, &store_c, &path_c);
        if get_or_refresh_observatory_snapshot(
            &cfg_c,
            &bg_store,
            &path_c,
            None,
            impromptu_store::epoch_now_ms(),
        )
        .is_err()
        {
            cache_c.drop_background_store(&path_c);
        }
    });
}

/// Stale-while-revalidate Observatory lookup for `/api/state`: returns the
/// cached snapshot immediately whenever `models`/`quota_buckets` haven't changed, triggering at
/// most one background refresh when TTL elapses or usage/quota/agent activity ticked.
pub(crate) fn get_or_refresh_observatory_snapshot_swr_at(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &Path,
    agents_opt: Option<&[Value]>,
    cur_seq: u64,
    now_ms: i64,
) -> Result<std::sync::Arc<ObservatoryCacheEntry>, String> {
    let mut allow_stale_usage = false;
    if let Some(ref cache) = cfg.caches {
        let (cached, needs_bg) = cache.0.try_get_observatory_swr_at(store, store_path, cur_seq);
        if let Some(snap) = cached {
            if needs_bg {
                spawn_observatory_bg_refresh(cfg, store, store_path);
            }
            return Ok(snap);
        }
        allow_stale_usage = !cache.0.observatory_saw_usage_synced(store, store_path, cur_seq);
    }
    let snap =
        build_observatory_snapshot(cfg, store, store_path, agents_opt, now_ms, allow_stale_usage)?;
    if snap.usage_stale {
        spawn_observatory_bg_refresh(cfg, store, store_path);
    }
    Ok(snap)
}

fn slim_slot_rollup(item: &Value) -> Value {
    let mut cloned = item.clone();
    if let Some(gb) = cloned.get_mut("guardrail_bounds").and_then(Value::as_object_mut) {
        inject_guardrail_totals_24h(gb);
        gb.remove("series_24h");
    }
    if let Some(st) = cloned.get_mut("slot_telemetry").and_then(Value::as_object_mut) {
        st.remove("series_7d");
    }
    if let Some(g) = cloned.get_mut("guardrail").and_then(Value::as_object_mut) {
        g.remove("series24h");
    }
    cloned
}

fn slim_quota_bucket(bucket: &Value) -> Value {
    let mut cloned = bucket.clone();
    if let Some(g) = cloned
        .get_mut("meta")
        .and_then(|m| m.get_mut("guardrail"))
        .and_then(Value::as_object_mut)
    {
        g.remove("series24h");
    }
    cloned
}

fn slim_model_for_summary(m: &Value, rollup_slot_ids: &HashSet<String>) -> Value {
    let has_slot_rollup = model_slot_id(m).is_some_and(|sid| rollup_slot_ids.contains(sid));
    let mut cloned = m.clone();
    if let Some(obj) = cloned.as_object_mut() {
        obj.remove("slot_telemetry");
        obj.remove("source_links");
        obj.remove("aggregate_samples");
        obj.remove("endpoints");
        if has_slot_rollup {
            obj.remove("guardrail_bounds");
        } else if let Some(gb) = obj.get_mut("guardrail_bounds").and_then(Value::as_object_mut) {
            inject_guardrail_totals_24h(gb);
            gb.remove("series_24h");
            gb.remove("source_links");
        }
    }
    cloned
}

fn inject_guardrail_totals_24h(gb: &mut serde_json::Map<String, Value>) {
    if gb.contains_key("totals_24h")
        || gb.get("endpoint_source").and_then(Value::as_str) == Some("unavailable")
    {
        return;
    }
    let Some(series) = gb.get("series_24h").and_then(Value::as_array) else {
        return;
    };
    if series.is_empty() {
        return;
    }
    let ws = gb
        .get("window_seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 1.0)
        .unwrap_or(300.0);
    let mut reqs_24h = 0.0_f64;
    let mut tokens_24h = 0.0_f64;
    let mut uncached_24h = 0.0_f64;
    let mut has_uncached = false;
    for pt in series {
        let qps = pt.get("endpoint_qps").and_then(Value::as_f64).unwrap_or(0.0);
        let in_tps = pt.get("endpoint_input_tps").and_then(Value::as_f64).unwrap_or(0.0);
        let out_tps = pt.get("endpoint_output_tps").and_then(Value::as_f64).unwrap_or(0.0);
        reqs_24h += qps * ws;
        tokens_24h += (in_tps + out_tps) * ws;
        if let Some(uncached_in) = pt.get("endpoint_uncached_input_tps").and_then(Value::as_f64) {
            has_uncached = true;
            uncached_24h += (uncached_in + out_tps) * ws;
        }
    }
    gb.insert(
        "totals_24h".into(),
        json!({
            "reqs_24h": reqs_24h.round() as i64,
            "tokens_24h": tokens_24h.round() as i64,
            "non_cached_tokens_24h": has_uncached.then(|| uncached_24h.round() as i64),
        }),
    );
}

#[derive(Debug, Clone)]
pub(crate) struct QuotaSummaryParams {
    pub win: QuotaWindow,
    pub provider: Option<String>,
    pub surface: Option<String>,
    pub bucket_key: Option<String>,
}

impl QuotaSummaryParams {
    pub(crate) fn cache_key(&self, m: &MountedStore) -> crate::services::QuotaSummaryCacheKey {
        crate::services::QuotaSummaryCacheKey {
            store_path: m.store_path.clone(),
            store_id: m.store_id.clone(),
            window: self.win.as_str().to_string(),
            provider: self.provider.as_deref().map(str::to_ascii_lowercase),
            surface: self.surface.as_deref().map(str::to_ascii_lowercase),
            bucket_key: self.bucket_key.clone(),
        }
    }
}

fn opt_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn build_axis_entry(
    axis: &str,
    mine: Option<f64>,
    pool: Option<f64>,
    min_floor: Option<f64>,
    limit_share: Option<f64>,
    explicit_ceiling: Option<f64>,
    explicit_proximity: Option<f64>,
) -> Value {
    let effective_ceiling = explicit_ceiling.or_else(|| match (min_floor, limit_share, pool) {
        (Some(f), Some(s), Some(p)) => Some(f.max(s * p)),
        (None, Some(s), Some(p)) => Some(s * p),
        (Some(f), _, _) => Some(f),
        _ => None,
    });
    let share = match (mine, pool) {
        (Some(m), Some(p)) if p > 0.0 => Some(round4(m / p)),
        _ => None,
    };
    let proximity = explicit_proximity.or_else(|| match (mine, effective_ceiling) {
        (Some(m), Some(c)) if c > 0.0 => Some(round4(m / c)),
        _ => None,
    });
    json!({
        "axis": axis,
        "local_mine": Value::Null,
        "account_mine": mine,
        "pool_total": pool,
        "share": share,
        "limit_share": limit_share,
        "min_floor": min_floor,
        "effective_ceiling": effective_ceiling,
        "proximity": proximity,
    })
}

fn extract_guardrail_summary_fields(
    meta: &Value,
) -> (Vec<Value>, Option<Value>, Vec<Value>) {
    let mut axes: Vec<Value> = Vec::new();
    let mut uncached_axis: Option<Value> = None;
    let mut metrics5m: Vec<Value> = meta
        .get("metrics5m")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let gr = meta.get("guardrail");
    let dims = gr.and_then(|g| g.get("dims")).and_then(Value::as_object);
    let latest_series = gr
        .and_then(|g| g.get("series24h"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.last());
    let w5m = gr
        .and_then(|g| g.get("windows"))
        .and_then(|w| w.get("w5m"))
        .and_then(Value::as_object);

    if let Some(dmap) = dims {
        for axis in ["qps", "input_tps", "uncached_input_tps", "output_tps"] {
            if let Some(dim) = dmap.get(axis).and_then(Value::as_object) {
                let entry = build_axis_entry(
                    axis,
                    opt_f64(dim.get("mine")),
                    opt_f64(dim.get("pool")),
                    opt_f64(dim.get("minFloor").or_else(|| dim.get("min_floor"))),
                    opt_f64(dim.get("shareFraction").or_else(|| dim.get("share_fraction"))),
                    opt_f64(dim.get("effectiveCeiling").or_else(|| dim.get("effective_ceiling"))),
                    opt_f64(dim.get("proximity")),
                );
                if axis == "uncached_input_tps" {
                    uncached_axis = Some(entry.clone());
                }
                axes.push(entry);
            }
        }
    }

    if uncached_axis.is_none() {
        let m5_unc = metrics5m
            .iter()
            .find(|m| m.get("id").and_then(Value::as_str) == Some("uncached_input_tps"));
        let in_dim = dims.and_then(|d| d.get("input_tps")).and_then(Value::as_object);
        let fallback_share = in_dim.and_then(|d| {
            opt_f64(d.get("shareFraction").or_else(|| d.get("share_fraction")))
        });
        let fallback_floor =
            in_dim.and_then(|d| opt_f64(d.get("minFloor").or_else(|| d.get("min_floor"))));
        let (mine_u, pool_u, floor_u, share_u, ceil_u) = if let Some(m5) = m5_unc {
            (
                opt_f64(m5.get("usage")),
                opt_f64(m5.get("pool")),
                opt_f64(m5.get("minFloor").or_else(|| m5.get("min_floor"))).or(fallback_floor),
                opt_f64(m5.get("shareLimit").or_else(|| m5.get("share_limit")))
                    .or(fallback_share),
                opt_f64(m5.get("level")),
            )
        } else if let Some(pt) = latest_series {
            (
                opt_f64(pt.get("mineUncachedInTps").or_else(|| pt.get("mine_uncached_in_tps"))),
                opt_f64(pt.get("poolUncachedInTps").or_else(|| pt.get("pool_uncached_in_tps"))),
                fallback_floor,
                fallback_share,
                None,
            )
        } else if let Some(w) = w5m {
            let mu = opt_f64(w.get("mineUncachedIn").or_else(|| w.get("mine_uncached_in")))
                .map(|v| round4(v / 300.0));
            let pu = opt_f64(w.get("poolUncachedIn").or_else(|| w.get("pool_uncached_in")))
                .map(|v| round4(v / 300.0));
            (mu, pu, fallback_floor, fallback_share, None)
        } else {
            (None, None, None, None, None)
        };
        if mine_u.is_some() || pool_u.is_some() {
            let entry = build_axis_entry(
                "uncached_input_tps",
                mine_u,
                pool_u,
                floor_u,
                share_u,
                ceil_u,
                None,
            );
            uncached_axis = Some(entry.clone());
            // Insert after input_tps (or at end) so axes keep canonical order.
            let pos = axes
                .iter()
                .position(|a| a.get("axis").and_then(Value::as_str) == Some("output_tps"))
                .unwrap_or(axes.len());
            axes.insert(pos, entry);
            if m5_unc.is_none() {
                let mut m5_obj = serde_json::Map::new();
                m5_obj.insert("id".into(), json!("uncached_input_tps"));
                m5_obj.insert("label".into(), json!("Uncached input tok/s"));
                m5_obj.insert("unit".into(), json!("tok/s"));
                if let Some(mu) = mine_u {
                    m5_obj.insert("usage".into(), json!(mu));
                }
                if let Some(pu) = pool_u {
                    m5_obj.insert("pool".into(), json!(pu));
                }
                if let Some(su) = share_u {
                    m5_obj.insert("shareLimit".into(), json!(su));
                }
                if let Some(fu) = floor_u {
                    m5_obj.insert("minFloor".into(), json!(fu));
                }
                if let Some(ce) = ceil_u.or_else(|| match (floor_u, share_u, pool_u) {
                    (Some(f), Some(s), Some(p)) => Some(f.max(s * p)),
                    (None, Some(s), Some(p)) => Some(s * p),
                    (Some(f), _, _) => Some(f),
                    _ => None,
                }) {
                    m5_obj.insert("level".into(), json!(ce));
                }
                metrics5m.push(Value::Object(m5_obj));
            }
        }
    }

    (axes, uncached_axis, metrics5m)
}

fn active_guardrail_window_key(win: QuotaWindow) -> &'static str {
    match win {
        QuotaWindow::W5m | QuotaWindow::W15m => "w5m",
        QuotaWindow::W1h => "w1h",
        QuotaWindow::W6h => "w6h",
        QuotaWindow::W24h | QuotaWindow::W30d | QuotaWindow::WAll => "w24h",
        QuotaWindow::W7d => "w7d",
        QuotaWindow::PeakHour => "peak_hour",
    }
}

fn prune_summary_bucket_meta(meta: &mut Value, win: QuotaWindow, metrics5m: Vec<Value>) {
    let Some(meta_obj) = meta.as_object_mut() else {
        return;
    };
    for key in [
        "source_links",
        "sourceLinks",
        "surface_aggregate_totals",
        "how_usage_affects_quota",
        "mechanics",
        "top_models",
        "aggregate_samples",
        "slot_telemetry",
        "guardrail_bounds",
    ] {
        meta_obj.remove(key);
    }
    if let Some(g) = meta_obj.get_mut("guardrail").and_then(Value::as_object_mut) {
        g.remove("series24h");
        g.remove("sourceLinks");
        g.remove("source_links");
        let keep_win = active_guardrail_window_key(win);
        if let Some(wins) = g.get_mut("windows").and_then(Value::as_object_mut) {
            wins.retain(|k, _| k == "w5m" || k == keep_win);
        }
    }
    if !metrics5m.is_empty() {
        meta_obj.insert("metrics5m".into(), Value::Array(metrics5m));
    }
}

fn enrich_quota_summary_bucket(
    row: &VersionedRow<QuotaBucket>,
    counts: &BucketAgentCounts,
    derived_burn: Option<f64>,
    prefer_derived: bool,
    win: QuotaWindow,
    now_ms: i64,
) -> Value {
    let mut val = enrich_quota_bucket(
        row,
        &counts.working,
        &counts.assigned,
        derived_burn,
        prefer_derived,
        now_ms,
    );
    let bkey = &row.record.bucket_key;
    let assigned = counts.assigned.get(bkey).copied().unwrap_or(0);
    let active = counts.active.get(bkey).copied().unwrap_or(0);
    let working = counts.working.get(bkey).copied().unwrap_or(0);
    let (guardrail_axes, uncached_input_tps, metrics5m) =
        extract_guardrail_summary_fields(&row.record.meta);
    if let Some(obj) = val.as_object_mut() {
        obj.remove("active_agents_count");
        obj.remove("assigned_agents_count");
        obj.remove("reset_in_ms");
        obj.insert("assigned_agents".into(), json!(assigned));
        obj.insert("active_agents".into(), json!(active));
        obj.insert("working_agents".into(), json!(working));
        if !guardrail_axes.is_empty() {
            obj.insert("guardrail_axes".into(), Value::Array(guardrail_axes));
        }
        if let Some(unc) = uncached_input_tps {
            obj.insert("uncached_input_tps".into(), unc);
        }
        if let Some(meta) = obj.get_mut("meta") {
            prune_summary_bucket_meta(meta, win, metrics5m);
        }
    }
    val
}

fn strip_model_for_summary_projection(mut m: Value) -> Value {
    if let Some(obj) = m.as_object_mut() {
        obj.remove("slot_telemetry");
        obj.remove("source_links");
        obj.remove("aggregate_samples");
        obj.remove("endpoints");
        obj.remove("guardrail_bounds");
    }
    m
}

struct PreloadedQuotaSummaryInputs {
    bucket_rows: Vec<VersionedRow<QuotaBucket>>,
    qb_marker: u64,
    head_seq: u64,
    db_stamp: crate::services::DbFileStamp,
    samples_marker: Option<(i64, String, u64)>,
}

/// Builds the slim `GET /api/quota/summary` payload WITHOUT scanning the raw `usage` table.
/// Strictly read-only (never mutates `store.head_seq()`).
fn collect_quota_summary_inner(
    cfg: &ServerConfig,
    m: &MountedStore,
    p: &QuotaSummaryParams,
    preloaded_buckets: Option<Vec<VersionedRow<QuotaBucket>>>,
    samples_marker: Option<Option<(i64, String, u64)>>,
    now_ms: i64,
) -> Result<(Value, u64), String> {
    let cached_obs = if preloaded_buckets.is_some() {
        None
    } else {
        cfg.caches.as_ref().and_then(|c| c.0.try_get_observatory(&m.store, &m.store_path))
    };
    let (models, default_model, all_bucket_rows) = match cached_obs.as_ref() {
        Some(obs) => (obs.slim_models.clone(), obs.default_model.clone(), obs.bucket_rows.clone()),
        None => {
            let bucket_rows = match preloaded_buckets {
                Some(rows) => rows,
                None => list_quota_buckets_readonly(&m.store)?,
            };
            let cached_proj = cfg.caches.as_ref().and_then(|c| {
                c.0.try_get_models_summary_projection(
                    &m.store,
                    &m.store_path,
                    cfg.config_path.as_deref(),
                )
            });
            let (models, default_model) = match cached_proj {
                Some(pair) => pair,
                None => {
                    let cat = crate::load_ui_models(cfg, &m.store, &m.store_path, now_ms)?;
                    let proj: Vec<Value> = cat
                        .models
                        .into_iter()
                        .map(strip_model_for_summary_projection)
                        .collect();
                    if let Some(ref cache) = cfg.caches {
                        cache.0.put_models_summary_projection(
                            &m.store,
                            &m.store_path,
                            cfg.config_path.as_deref(),
                            proj.clone(),
                            cat.default_model.clone(),
                        );
                    }
                    (proj, cat.default_model)
                }
            };
            (models, default_model, bucket_rows)
        }
    };
    let agents = match cfg.caches.as_ref().and_then(|c| {
        c.0.try_get_agents_summary_projection(&m.store, &m.store_path, cfg.stale_after_secs)
    }) {
        Some(a) => a,
        None => {
            let (a, _) = collect_observatory_agents(&m.store, cfg.stale_after_secs, now_ms)?;
            if let Some(ref cache) = cfg.caches {
                cache.0.put_agents_summary_projection(
                    &m.store,
                    &m.store_path,
                    cfg.stale_after_secs,
                    a.clone(),
                );
            }
            a
        }
    };
    let filtered_rows: Vec<_> = all_bucket_rows
        .iter()
        .filter(|r| {
            let b = &r.record;
            p.provider
                .as_deref()
                .is_none_or(|want| b.provider.eq_ignore_ascii_case(want))
                && p.surface
                    .as_deref()
                    .is_none_or(|want| b.surface.eq_ignore_ascii_case(want))
                && p.bucket_key
                    .as_deref()
                    .is_none_or(|want| b.bucket_key == want || b.bucket_id == want)
        })
        .cloned()
        .collect();
    let derived_burns = resolve_missing_bucket_burns(
        cfg,
        &m.store,
        &m.store_path,
        &filtered_rows,
        samples_marker,
        now_ms,
    )?;
    let counts = count_bucket_agents(&agents, &models, &all_bucket_rows, default_model.as_deref());
    let prefer_derived = p
        .win
        .duration_ms()
        .is_none_or(|d| d >= impromptu_models::QUOTA_BURN_WINDOW_MS);

    let mut ranked: Vec<(usize, f64, String, Value)> = filtered_rows
        .iter()
        .map(|row| {
            let bkey = &row.record.bucket_key;
            let working = counts.working.get(bkey).copied().unwrap_or(0);
            let rem =
                if row.record.no_limit { 1.0 } else { row.record.remaining_fraction.unwrap_or(0.0) };
            let burn = derived_burns.get(bkey).copied().flatten();
            let val = enrich_quota_summary_bucket(row, &counts, burn, prefer_derived, p.win, now_ms);
            (working, rem, bkey.clone(), val)
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| b.1.total_cmp(&a.1)).then_with(|| a.2.cmp(&b.2))
    });
    let quota_buckets: Vec<Value> = ranked.into_iter().map(|e| e.3).collect();

    let matching_keys: HashSet<&str> =
        filtered_rows.iter().map(|r| r.record.bucket_key.as_str()).collect();
    let mut switch_plan = match cached_obs.as_ref() {
        Some(obs) => obs.switch_plan.clone(),
        None => build_switch_plan(&agents, &models, &all_bucket_rows, now_ms),
    };
    if p.provider.is_some() || p.surface.is_some() || p.bucket_key.is_some() {
        switch_plan.retain(|rec| {
            let cur = rec.get("current_bucket").and_then(Value::as_str);
            let next = rec.get("recommended_bucket").and_then(Value::as_str);
            cur.is_some_and(|k| matching_keys.contains(k))
                || next.is_some_and(|k| matching_keys.contains(k))
        });
    }

    let qb_marker = crate::services::quota_buckets_marker_from_rows(&all_bucket_rows);
    Ok((
        json!({
            "ok": true,
            "store_id": m.store_id,
            "window": p.win.as_str(),
            "default_model": default_model,
            "quota_buckets": quota_buckets,
            "switch_plan": switch_plan,
        }),
        qb_marker,
    ))
}

fn build_and_cache_quota_summary_bytes(
    cfg: &ServerConfig,
    m: &MountedStore,
    params: &QuotaSummaryParams,
    preloaded: Option<PreloadedQuotaSummaryInputs>,
    now_ms: i64,
) -> Result<(axum::body::Bytes, Option<axum::body::Bytes>), String> {
    let (head_seq, db_stamp, samples_marker, preloaded_buckets, precomputed_qb_marker) =
        match preloaded {
            Some(pre) => (
                pre.head_seq,
                pre.db_stamp,
                pre.samples_marker,
                Some(pre.bucket_rows),
                Some(pre.qb_marker),
            ),
            None => {
                let (rows, sm) = read_quota_buckets_and_samples_marker(&m.store)?;
                let qb = crate::services::quota_buckets_marker_from_rows(&rows);
                (
                    m.store.head_seq().unwrap_or(0),
                    crate::services::db_file_stamp(&m.store_path),
                    sm,
                    Some(rows),
                    Some(qb),
                )
            }
        };
    let (val, qb_marker) = collect_quota_summary_inner(
        cfg,
        m,
        params,
        preloaded_buckets,
        Some(samples_marker.clone()),
        now_ms,
    )?;
    let bytes = axum::body::Bytes::from(
        serde_json::to_vec(&val).map_err(|e| format!("serialize quota summary: {e}"))?,
    );
    let gz = crate::asset_pack::gzip_bytes(&bytes, flate2::Compression::fast());
    if let Some(ref cache) = cfg.caches {
        cache.0.put_quota_summary(
            &m.store,
            crate::services::QuotaSummaryPut {
                key: params.cache_key(m),
                head_seq,
                db_stamp,
                silent_marker: (None, samples_marker),
                quota_buckets_marker: Some(precomputed_qb_marker.unwrap_or(qb_marker)),
                body: bytes.clone(),
                gzip_body: gz.clone(),
            },
        );
    }
    Ok((bytes, gz))
}

fn spawn_quota_summary_bg_refresh(
    cfg: &ServerConfig,
    m: &MountedStore,
    params: &QuotaSummaryParams,
    cache: &std::sync::Arc<crate::services::UiReadCache>,
    key: &crate::services::QuotaSummaryCacheKey,
) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        if let Some(_refresh_guard) = cache.begin_quota_summary_refresh(key) {
            let cfg_c = cfg.clone();
            let mut m_c = m.clone();
            let params_c = params.clone();
            let cache_c = std::sync::Arc::clone(cache);
            handle.spawn_blocking(move || {
                let _guard = _refresh_guard;
                m_c.store = cache_c.background_store(&cfg_c, &m_c.store, &m_c.store_path);
                if build_and_cache_quota_summary_bytes(
                    &cfg_c,
                    &m_c,
                    &params_c,
                    None,
                    impromptu_store::epoch_now_ms(),
                )
                .is_err()
                {
                    cache_c.drop_background_store(&m_c.store_path);
                }
            });
        }
    }
}

/// Stamp-validated SWR lookup for `GET /api/quota/summary` (`< 1ms` warm, `< 15ms` cold; zero
/// raw `usage` scans).
pub(crate) fn collect_quota_summary_bytes_swr(
    cfg: &ServerConfig,
    m: &MountedStore,
    params: &QuotaSummaryParams,
    now_ms: i64,
) -> Result<(axum::body::Bytes, Option<axum::body::Bytes>), String> {
    if let Some(ref cache) = cfg.caches {
        let key = params.cache_key(m);
        match cache.0.probe_quota_summary_swr(&m.store, &key) {
            crate::services::QuotaSummarySwrProbe::Hit { pair, needs_bg } => {
                if needs_bg {
                    spawn_quota_summary_bg_refresh(cfg, m, params, &cache.0, &key);
                }
                return Ok(pair);
            }
            crate::services::QuotaSummarySwrProbe::TelemetryOnlyChanged {
                head_seq,
                db_stamp,
                prev_qb_marker,
                prev_samples_marker,
                pair,
                ttl_expired,
            } => {
                let (bucket_rows, samples_marker) = read_quota_buckets_and_samples_marker(&m.store)?;
                let qb_marker = crate::services::quota_buckets_marker_from_rows(&bucket_rows);
                if qb_marker == prev_qb_marker && samples_marker == prev_samples_marker {
                    cache.0.touch_quota_summary_telemetry_stamp(&key);
                    if ttl_expired {
                        spawn_quota_summary_bg_refresh(cfg, m, params, &cache.0, &key);
                    }
                    return Ok(pair);
                }
                return build_and_cache_quota_summary_bytes(
                    cfg,
                    m,
                    params,
                    Some(PreloadedQuotaSummaryInputs {
                        bucket_rows,
                        qb_marker,
                        head_seq,
                        db_stamp,
                        samples_marker,
                    }),
                    now_ms,
                );
            }
            crate::services::QuotaSummarySwrProbe::Miss => {}
        }
    }
    build_and_cache_quota_summary_bytes(cfg, m, params, None, now_ms)
}
