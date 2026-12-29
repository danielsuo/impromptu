//! Vendor-neutral [`QuotaProfile`] rollup projection and slot-family metadata attachment.

use super::accumulate::pick_preferred_series_blob;
use super::types::{source_link_key, Counts, SlotAcc};
use crate::events::{QuotaConstraint, QuotaPoolKind, QuotaProfile};
use crate::quota_burn::{QuotaMetric5m, QuotaProfileMeta};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub use crate::events::{COARSE_QUOTA_STALE_AFTER_MS, DEFAULT_QUOTA_STALE_AFTER_MS};

/// Projects typed [`QuotaProfile`] rows and an optional `query_usage_summary` output into
/// capability-driven profile rollup views (zero null-to-`0` coercion).
pub fn project_quota_profile_rollups(
    profiles: &[QuotaProfile],
    store_usage_summary: &Value,
    now_ms: i64,
) -> Vec<Value> {
    let store_per_bucket = store_usage_summary.get("per_bucket").and_then(Value::as_object);
    let store_per_bucket_1h = store_usage_summary.get("per_bucket_1h").and_then(Value::as_object);
    let covers_1h =
        store_usage_summary.get("covers_1h").and_then(Value::as_bool).unwrap_or(false);
    let mut out = Vec::with_capacity(profiles.len());

    for raw in profiles {
        let Ok(p) = raw.clone().normalized() else {
            continue;
        };
        let stale_after_ms =
            if p.stale_after_ms > 0 { p.stale_after_ms } else { DEFAULT_QUOTA_STALE_AFTER_MS };
        let is_stale =
            now_ms > 0 && p.updated_ms > 0 && now_ms.saturating_sub(p.updated_ms) > stale_after_ms;
        let is_unmetered = p.is_purely_unmetered();
        let active_block_until_ms = p.active_block_until_ms(now_ms);
        let headline = if is_stale { None } else { p.headline_pressure_at(now_ms) };
        let effective_remaining =
            if is_stale || is_unmetered { None } else { p.min_remaining_fraction_at(now_ms) };
        let window_expired = !is_unmetered && {
            let mut saw_reset = false;
            let mut all_expired = true;
            for c in &p.constraints {
                if matches!(c, QuotaConstraint::RateLimit { window_ms, .. } if *window_ms <= 900_000)
                {
                    continue;
                }
                if let Some(r) = c.reset_at_ms().filter(|&r| r > 0) {
                    saw_reset = true;
                    if !(now_ms > 0 && r <= now_ms && p.updated_ms <= r) {
                        all_expired = false;
                    }
                }
            }
            saw_reset && all_expired
        };

        let bucket_entry = store_per_bucket.and_then(|pb| pb.get(&p.bucket_key));
        let local_counts = bucket_entry.map(|v| Counts::from_value(Some(v)));
        let local_w1h = if covers_1h {
            if let Some(pb1) = store_per_bucket_1h {
                Some(Counts::from_value(pb1.get(&p.bucket_key)))
            } else {
                bucket_entry.and_then(|v| v.get("w1h")).map(|w| Counts::from_value(Some(w)))
            }
        } else {
            None
        };
        let (user_429_count_1h, user_429_pct_1h) = if !p.errors_429_tracked {
            (None, None)
        } else {
            let hs = p.health_signals.as_ref();
            let explicit_cnt = hs
                .and_then(|h| h.user_quota_429_count_1h)
                .or_else(|| hs.and_then(|h| h.errors_429.value().copied()));
            let explicit_pct = hs.and_then(|h| h.user_quota_429_pct_1h);
            if let Some(cnt) = explicit_cnt {
                let pct = explicit_pct.or_else(|| (cnt == 0).then_some(0.0));
                (Some(cnt), pct)
            } else if let Some(ref w1) = local_w1h {
                if w1.requests > 0 {
                    let pct = ((w1.errors_429 as f64 / w1.requests as f64) * 10_000.0).round()
                        / 100.0;
                    (Some(w1.errors_429), Some(pct))
                } else if local_counts.as_ref().is_some_and(|c| c.requests > 0) {
                    (Some(0), Some(0.0))
                } else {
                    (None, explicit_pct)
                }
            } else {
                (None, explicit_pct)
            }
        };
        let capacity_429_pct_1h = p.health_signals.as_ref().and_then(|h| h.capacity_429_pct_1h);

        let meta_typed = QuotaProfileMeta::from_profile(&p);
        let metrics_5m: Vec<QuotaMetric5m> = meta_typed
            .as_ref()
            .filter(|m| !m.metrics_5m.is_empty())
            .map(|m| m.metrics_5m.clone())
            .or_else(|| {
                p.shared_pool_guardrail().and_then(|c| match c {
                    QuotaConstraint::SharedPoolGuardrail { axes, .. } if !axes.is_empty() => {
                        Some(axes.iter().map(QuotaMetric5m::from_axis).collect())
                    }
                    _ => None,
                })
            })
            .unwrap_or_default();

        let constraints_json: Vec<Value> = p
            .constraints
            .iter()
            .map(|c| {
                let mut v = serde_json::to_value(c).unwrap_or(Value::Null);
                if let QuotaConstraint::SharedPoolGuardrail { axes, .. } = c {
                    if let Some(arr) = v.get_mut("axes").and_then(Value::as_array_mut) {
                        for (ax_val, ax) in arr.iter_mut().zip(axes.iter()) {
                            if let Some(obj) = ax_val.as_object_mut() {
                                let prox =
                                    ax.proximity().map(|x| (x * 1_000_000.0).round() / 1_000_000.0);
                                obj.insert("proximity".into(), json!(prox));
                            }
                        }
                    }
                }
                v
            })
            .collect();

        out.push(json!({
            "bucket_key": p.bucket_key,
            "provider": p.provider,
            "surface": p.surface,
            "bucket_id": p.bucket_id,
            "rollup_group": p.rollup_group,
            "display_name": p.display_name,
            "pool_kind": p.pool_kind,
            "sharing_scope": p.sharing_scope,
            "quota_scope": p.quota_scope(),
            "stale_after_ms": stale_after_ms,
            "updated_ms": p.updated_ms,
            "is_stale": is_stale,
            "is_unmetered": is_unmetered,
            "window_expired": window_expired,
            "circuit_open_until_ms": active_block_until_ms,
            "effective_remaining_fraction": effective_remaining,
            "headline_pressure": headline,
            "errors_429_tracked": p.errors_429_tracked,
            "user_quota_429_count_1h": user_429_count_1h,
            "user_quota_429_pct_1h": user_429_pct_1h,
            "capacity_429_pct_1h": capacity_429_pct_1h,
            "constraints": constraints_json,
            "health_signals": p.health_signals,
            "metrics_5m": metrics_5m,
            "local_usage": local_counts.map(|c| c.to_json_win(None)),
            "meta": p.meta,
        }));
    }

    out.sort_by(|a, b| {
        let ka = a.get("bucket_key").and_then(Value::as_str).unwrap_or("");
        let kb = b.get("bucket_key").and_then(Value::as_str).unwrap_or("");
        ka.cmp(kb)
    });
    out
}

/// Enriches slot-family rollups from `QuotaPoolKind::Slot` (or `SharedPoolGuardrail`-bearing)
/// [`QuotaProfile`] rows without vendor branches.
pub(super) fn attach_slot_profile_meta(
    slots: &mut BTreeMap<String, SlotAcc>,
    profiles: &[QuotaProfile],
) {
    for p in profiles {
        let guardrail = p.shared_pool_guardrail();
        if p.pool_kind != QuotaPoolKind::Slot && guardrail.is_none() {
            continue;
        }
        let slot_id = p
            .bucket_key
            .strip_prefix("slot:")
            .filter(|s| !s.is_empty())
            .or_else(|| (!p.bucket_id.is_empty()).then_some(p.bucket_id.as_str()))
            .or_else(|| guardrail.map(QuotaConstraint::constraint_id).filter(|s| !s.is_empty()));
        let Some(slot_id) = slot_id else {
            continue;
        };
        let sa = slots.entry(slot_id.to_string()).or_default();
        if sa.label.is_empty() && !p.display_name.is_empty() {
            sa.label = p.display_name.clone();
        }
        sa.pool_kind = Some("slot".to_string());
        if p.stale_after_ms > 0 {
            sa.stale_after_ms = Some(p.stale_after_ms);
        } else if sa.stale_after_ms.is_none() {
            sa.stale_after_ms = Some(DEFAULT_QUOTA_STALE_AFTER_MS);
        }
        sa.errors_429_tracked = Some(p.errors_429_tracked);
        let meta = QuotaProfileMeta::from_profile(p);
        if let Some(ref m) = meta {
            for link in &m.source_links {
                if sa.source_links.len() >= 16 {
                    break;
                }
                let lv = json!({ "label": link.label, "url": link.url });
                let key = source_link_key(&lv);
                if !key.trim_matches('|').is_empty() && sa.source_seen.insert(key) {
                    sa.source_links.push(lv);
                }
            }
        }
        if let Some(g) = guardrail {
            let mut blob = serde_json::to_value(g).unwrap_or_else(|_| json!({}));
            if let (Some(obj), Some(ref m)) = (blob.as_object_mut(), meta) {
                obj.insert("slotId".into(), json!(slot_id));
                if !m.series_24h.is_empty() {
                    if let Ok(sv) = serde_json::to_value(&m.series_24h) {
                        obj.insert("series24h".into(), sv);
                    }
                }
                if !m.windows.is_empty() {
                    if let Ok(wv) = serde_json::to_value(&m.windows) {
                        obj.insert("windows".into(), wv);
                    }
                }
                if let Some(h) = m.guardrail_health {
                    obj.insert("health".into(), json!(h));
                }
                if let Some(ref rule) = m.guardrail_rule {
                    obj.insert("rule".into(), json!(rule));
                }
            }
            pick_preferred_series_blob(&mut sa.guardrail, &blob, "series24h");
        }
    }
}
