//! Vendor-neutral `quota_buckets` (`QuotaBucketMeta`) normalization & rollup projection
//! (`specs/workbench.md` §§4.2–4.3).
//!
//! Keeps `impromptu_telemetry` free of any `impromptu_models` runtime dependency while enforcing
//! identical field types, camelCase `QuotaBucketMeta` semantics, reset-window expiry, staleness,
//! and `errors429Tracked` honesty (`false` -> `null`, never fake `0%`).

use super::accumulate::pick_preferred_series_blob;
use super::types::{source_link_key, str_field, Counts, SlotAcc};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Default freshness SLA (`15 min`) when `QuotaBucketMeta.staleAfterMs` is omitted.
pub const DEFAULT_QUOTA_STALE_AFTER_MS: i64 = 900_000;
/// Extended freshness SLA (`45 min`) for coarse hourly pollers.
pub const COARSE_QUOTA_STALE_AFTER_MS: i64 = 2_700_000;

const VALID_REGIMES: &[&str] =
    &["windowed_pool", "shared_guardrail", "rate_ceiling", "unmetered", "unknown"];

fn clean_non_neg(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite() && *x >= 0.0)
}

fn clean_pct(v: Option<&Value>) -> Option<f64> {
    clean_non_neg(v).map(|x| x.clamp(0.0, 100.0))
}

fn clean_unit_fraction(v: Option<&Value>) -> Option<f64> {
    clean_non_neg(v).map(|x| x.clamp(0.0, 1.0))
}

fn clean_guardrail(v: Option<&Value>) -> Option<Value> {
    let obj = v.and_then(Value::as_object)?;
    let slot_id = obj.get("slotId").and_then(Value::as_str)?.trim();
    if slot_id.is_empty() {
        return None;
    }
    let dims = obj.get("dims").and_then(Value::as_object)?;
    for req_dim in ["qps", "input_tps", "output_tps"] {
        let d = dims.get(req_dim).and_then(Value::as_object)?;
        for fld in ["mine", "pool", "minFloor", "shareFraction", "effectiveCeiling", "proximity"] {
            clean_non_neg(d.get(fld))?;
        }
    }
    Some(Value::Object(obj.clone()))
}

fn infer_pool_kind(bucket_key: &str, meta: Option<&Map<String, Value>>, has_guardrail: bool) -> &'static str {
    if let Some(pk) = meta.and_then(|m| m.get("poolKind")).and_then(Value::as_str) {
        match pk.trim() {
            "slot" => return "slot",
            "model" => return "model",
            _ => {}
        }
    }
    if has_guardrail || bucket_key.starts_with("slot:") {
        "slot"
    } else {
        "model"
    }
}

fn is_short_rate_window(window: &str, capacity_unit: &str) -> bool {
    let u = capacity_unit.trim().to_ascii_lowercase();
    if matches!(u.as_str(), "rpm" | "tpm" | "qps" | "qpm" | "rps" | "tps")
        || u.ends_with("/min")
        || u.ends_with("/s")
    {
        return true;
    }
    let w = window.trim().to_ascii_lowercase();
    matches!(
        w.as_str(),
        "1s" | "10s" | "30s" | "60s" | "1m" | "5m" | "10m" | "15m" | "per_minute" | "per_second"
    )
}

fn infer_regime(b: &Value, meta: Option<&Map<String, Value>>, has_guardrail: bool) -> &'static str {
    let no_limit = b.get("no_limit").and_then(Value::as_bool).unwrap_or(false);
    let window = str_field(b, "window");
    if no_limit || window.trim().eq_ignore_ascii_case("no_limit") {
        return "unmetered";
    }
    if let Some(explicit) = meta.and_then(|m| m.get("regime")).and_then(Value::as_str) {
        if let Some(&hit) = VALID_REGIMES.iter().find(|&&r| r == explicit.trim()) {
            return hit;
        }
    }
    if has_guardrail {
        return "shared_guardrail";
    }
    let has_rate_meta = meta.is_some_and(|m| {
        clean_non_neg(m.get("rpmLimit")).is_some()
            || clean_non_neg(m.get("tpmLimit")).is_some()
            || clean_pct(m.get("utilizationPct15m")).is_some()
    });
    if has_rate_meta || is_short_rate_window(window, str_field(b, "capacity_unit")) {
        return "rate_ceiling";
    }
    let has_pool_signal = clean_unit_fraction(b.get("remaining_fraction")).is_some()
        || b.get("reset_time_ms").and_then(Value::as_i64).is_some_and(|t| t > 0)
        || clean_non_neg(b.get("capacity")).is_some();
    if has_pool_signal {
        return "windowed_pool";
    }
    "unknown"
}

/// Projects normalized `quota_buckets` Store rows (with typed `QuotaBucketMeta`) and optional
/// `query_usage_summary` / `query_usage_series` output into capability-driven bucket rollup views.
///
/// Signal-to-noise invariants (`specs/workbench.md` §§4.2–4.3):
/// - `unmetered` (`no_limit == true`) and `unknown` buckets preserve `remainingFraction: null`
///   and never coerce omitted/null fractions into fake `0%`.
/// - `errors429Tracked == false` clears `userQuota429Count1h` and `userQuota429Pct1h` to `null`;
///   `errors429Tracked == true` preserves verified `0` counts and `0.0%` rates distinctly.
/// - Non-positive `staleAfterMs` falls back to [`DEFAULT_QUOTA_STALE_AFTER_MS`]; buckets whose
///   `reset_time_ms <= now_ms` mark `windowExpired: true` and report
///   `effectiveRemainingFraction: null` so stale pre-reset `0%` readings never masquerade as
///   active exhaustion.
pub fn project_quota_bucket_rollups(
    quota_buckets: &[Value],
    store_usage_summary: &Value,
    now_ms: i64,
) -> Vec<Value> {
    let covers_1h =
        store_usage_summary.get("covers_1h").and_then(Value::as_bool).unwrap_or(false);
    let per_bucket = store_usage_summary.get("per_bucket").and_then(Value::as_object);
    let per_bucket_1h = if covers_1h {
        store_usage_summary.get("per_bucket_1h").and_then(Value::as_object)
    } else {
        None
    };
    let round2 = |x: f64| (x * 100.0).round() / 100.0;
    let mut out = Vec::with_capacity(quota_buckets.len());

    for b in quota_buckets {
        let bucket_key = str_field(b, "bucket_key");
        if bucket_key.is_empty() {
            continue;
        }
        let meta = b.get("meta").and_then(Value::as_object);
        let no_limit = b.get("no_limit").and_then(Value::as_bool).unwrap_or(false);
        let window = str_field(b, "window");
        let capacity_unit = str_field(b, "capacity_unit");
        let raw_rem = if no_limit { None } else { clean_unit_fraction(b.get("remaining_fraction")) };
        let reset_time_ms = if no_limit {
            None
        } else {
            b.get("reset_time_ms").and_then(Value::as_i64).filter(|&t| t > 0)
        };
        let guardrail = clean_guardrail(meta.and_then(|m| m.get("guardrail")));
        let pool_kind = infer_pool_kind(bucket_key, meta, guardrail.is_some());
        let regime = infer_regime(b, meta, guardrail.is_some());
        let remaining_fraction = if regime == "unmetered" { None } else { raw_rem };
        let stale_after_ms = meta
            .and_then(|m| m.get("staleAfterMs"))
            .and_then(Value::as_i64)
            .filter(|&ms| ms > 0)
            .unwrap_or(DEFAULT_QUOTA_STALE_AFTER_MS);
        let updated_ms = b.get("updated_ms").and_then(Value::as_i64).unwrap_or(0);
        let age_ms = if now_ms > 0 && updated_ms > 0 {
            Some(now_ms.saturating_sub(updated_ms).max(0))
        } else {
            None
        };
        let is_stale = updated_ms <= 0 || age_ms.is_some_and(|age| age > stale_after_ms);
        let window_expired = now_ms > 0
            && reset_time_ms.is_some_and(|rt| rt <= now_ms && updated_ms <= rt);
        let effective_remaining = if window_expired { None } else { remaining_fraction };

        let hidden = meta.and_then(|m| m.get("hidden")).and_then(Value::as_bool).unwrap_or(false);
        let circuit_open_until_ms = meta
            .and_then(|m| m.get("circuitOpenUntilMs"))
            .and_then(Value::as_i64)
            .filter(|&t| t >= 0);
        let rpm_limit = clean_non_neg(meta.and_then(|m| m.get("rpmLimit")));
        let tpm_limit = clean_non_neg(meta.and_then(|m| m.get("tpmLimit")));
        let utilization_pct_15m = clean_pct(meta.and_then(|m| m.get("utilizationPct15m")));
        let capacity_429_pct_1h = clean_pct(meta.and_then(|m| m.get("capacity429Pct1h")));
        let errors_429_tracked =
            meta.and_then(|m| m.get("errors429Tracked")).and_then(Value::as_bool);

        // Resolve real 1h usage slice only — never coerce the 24h flat `per_bucket` as 1h and
        // never fabricate `Counts(0, 0)` when 1h usage is missing or uncovered. When `covers_1h`
        // is true and `per_bucket` saw earlier (>1h) traffic for this bucket with zero rows in
        // `per_bucket_1h`, that is a verified 0-request / 0-429 trailing hour.
        let store_w1h: Option<Counts> = per_bucket_1h
            .and_then(|m1| {
                if let Some(entry) = m1.get(bucket_key) {
                    Some(Counts::from_value(Some(entry)))
                } else if per_bucket.is_some_and(|m24| m24.contains_key(bucket_key)) {
                    Some(Counts::default())
                } else {
                    None
                }
            })
            .or_else(|| {
                per_bucket
                    .and_then(|m| m.get(bucket_key))
                    .and_then(|entry| entry.get("w1h"))
                    .filter(|v| v.is_object())
                    .map(|w| Counts::from_value(Some(w)))
            });

        // Verified 1h user-quota 429s are emitted strictly when `errors429Tracked == Some(true)`.
        // Only `requests_429_tracked` contributes to the 1h rate denominator (never untracked
        // legacy/import rows), and explicit count vs `store_w1h` rate sources are never mixed.
        let (user_429_count_1h, user_429_pct_1h) = match errors_429_tracked {
            Some(true) => {
                let explicit_cnt =
                    meta.and_then(|m| m.get("userQuota429Count1h")).and_then(Value::as_u64);
                let explicit_pct = clean_pct(meta.and_then(|m| m.get("userQuota429Pct1h")));
                let cnt = explicit_cnt.or_else(|| store_w1h.as_ref().map(|c| c.errors_429));
                let pct = explicit_pct.or_else(|| match explicit_cnt {
                    Some(0) => Some(0.0),
                    Some(_) => None,
                    None => {
                        let c = store_w1h.as_ref()?;
                        let denom = c.requests_429_tracked.max(c.errors_429);
                        if denom > 0 {
                            Some(round2(
                                ((c.errors_429 as f64 / denom as f64) * 100.0).clamp(0.0, 100.0),
                            ))
                        } else if c.requests == 0 {
                            Some(0.0)
                        } else {
                            None
                        }
                    }
                });
                (cnt, pct)
            }
            Some(false) | None => (None, None),
        };

        let mut normalized_meta = Map::new();
        normalized_meta.insert("regime".into(), json!(regime));
        normalized_meta.insert("poolKind".into(), json!(pool_kind));
        normalized_meta.insert("staleAfterMs".into(), json!(stale_after_ms));
        if hidden {
            normalized_meta.insert("hidden".into(), json!(true));
        }
        if let Some(v) = circuit_open_until_ms {
            normalized_meta.insert("circuitOpenUntilMs".into(), json!(v));
        }
        if let Some(v) = rpm_limit {
            normalized_meta.insert("rpmLimit".into(), json!(v));
        }
        if let Some(v) = tpm_limit {
            normalized_meta.insert("tpmLimit".into(), json!(v));
        }
        if let Some(v) = utilization_pct_15m {
            normalized_meta.insert("utilizationPct15m".into(), json!(v));
        }
        if let Some(v) = user_429_count_1h {
            normalized_meta.insert("userQuota429Count1h".into(), json!(v));
        }
        if let Some(v) = user_429_pct_1h {
            normalized_meta.insert("userQuota429Pct1h".into(), json!(v));
        }
        if let Some(v) = capacity_429_pct_1h {
            normalized_meta.insert("capacity429Pct1h".into(), json!(v));
        }
        if let Some(v) = errors_429_tracked {
            normalized_meta.insert("errors429Tracked".into(), json!(v));
        }
        if let Some(ref g) = guardrail {
            normalized_meta.insert("guardrail".into(), g.clone());
        }
        let metrics_5m = meta
            .and_then(|m| m.get("metrics5m"))
            .and_then(Value::as_array)
            .filter(|arr| !arr.is_empty())
            .map(|arr| Value::Array(arr.clone()));
        if let Some(ref m5) = metrics_5m {
            normalized_meta.insert("metrics5m".into(), m5.clone());
        }
        if let Some(dial) = meta
            .and_then(|m| m.get("dial"))
            .and_then(Value::as_object)
            .filter(|obj| {
                obj.get("source")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
            })
        {
            normalized_meta.insert("dial".into(), Value::Object(dial.clone()));
        }

        out.push(json!({
            "bucket_key": bucket_key,
            "provider": str_field(b, "provider"),
            "surface": str_field(b, "surface"),
            "rollup_group": str_field(b, "rollup_group"),
            "bucket_id": str_field(b, "bucket_id"),
            "display_name": str_field(b, "display_name"),
            "sharing_scope": str_field(b, "sharing_scope"),
            "capacity": clean_non_neg(b.get("capacity")),
            "capacity_unit": capacity_unit,
            "window": window,
            "no_limit": regime == "unmetered",
            "remaining_fraction": remaining_fraction,
            "effective_remaining_fraction": effective_remaining,
            "remaining_units_est": if regime == "unmetered" || window_expired {
                None
            } else {
                clean_non_neg(b.get("remaining_units_est"))
            },
            "reset_time_ms": reset_time_ms,
            "burn_pct_per_hr": b.get("burn_pct_per_hr").and_then(Value::as_f64).filter(|x| x.is_finite()),
            "delta_pct": b.get("delta_pct").and_then(Value::as_f64).filter(|x| x.is_finite()),
            "updated_ms": updated_ms,
            "regime": regime,
            "poolKind": pool_kind,
            "staleAfterMs": stale_after_ms,
            "hidden": hidden,
            "isStale": is_stale,
            "windowExpired": window_expired,
            "errors429Tracked": errors_429_tracked,
            "userQuota429Count1h": user_429_count_1h,
            "userQuota429Pct1h": user_429_pct_1h,
            "capacity429Pct1h": capacity_429_pct_1h,
            "guardrail": guardrail,
            "metrics5m": metrics_5m,
            "meta": Value::Object(normalized_meta),
        }));
    }

    out.sort_by(|a, b| str_field(a, "bucket_key").cmp(str_field(b, "bucket_key")));
    out
}

/// Enriches slot-family rollups from normalized slot-kind `quota_buckets` rows
/// (`meta.poolKind == "slot"` or populated `meta.guardrail`) without vendor branches.
pub(super) fn attach_slot_bucket_meta(
    slots: &mut BTreeMap<String, SlotAcc>,
    quota_buckets: &[Value],
) {
    for b in quota_buckets {
        let meta = b.get("meta").and_then(Value::as_object);
        if meta.and_then(|m| m.get("hidden")).and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let guardrail = clean_guardrail(meta.and_then(|m| m.get("guardrail")));
        let bucket_key = str_field(b, "bucket_key");
        let pool_kind = infer_pool_kind(bucket_key, meta, guardrail.is_some());
        if pool_kind != "slot" {
            continue;
        }
        let slot_id = guardrail
            .as_ref()
            .and_then(|g| g.get("slotId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| bucket_key.strip_prefix("slot:").filter(|s| !s.is_empty()))
            .or_else(|| {
                let bid = str_field(b, "bucket_id");
                (!bid.is_empty()).then_some(bid)
            });
        let Some(slot_id) = slot_id else {
            continue;
        };
        let sa = slots.entry(slot_id.to_string()).or_default();
        if sa.label.is_empty() {
            let disp = str_field(b, "display_name");
            if !disp.is_empty() {
                sa.label = disp.to_string();
            }
        }
        sa.pool_kind = Some("slot".to_string());
        if let Some(ms) = meta
            .and_then(|m| m.get("staleAfterMs"))
            .and_then(Value::as_i64)
            .filter(|&ms| ms > 0)
        {
            sa.stale_after_ms = Some(ms);
        } else if sa.stale_after_ms.is_none() {
            sa.stale_after_ms = Some(DEFAULT_QUOTA_STALE_AFTER_MS);
        }
        if let Some(tracked) =
            meta.and_then(|m| m.get("errors429Tracked")).and_then(Value::as_bool)
        {
            sa.errors_429_tracked = Some(tracked);
        }
        if let Some(ref g) = guardrail {
            if let Some(links) = g.get("sourceLinks").and_then(Value::as_array) {
                for link in links {
                    if sa.source_links.len() >= 16 {
                        break;
                    }
                    let key = source_link_key(link);
                    if !key.trim_matches('|').is_empty() && sa.source_seen.insert(key) {
                        sa.source_links.push(link.clone());
                    }
                }
            }
            pick_preferred_series_blob(&mut sa.guardrail, g, "series24h");
        }
    }
}
