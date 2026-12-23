//! Pure OSS rollup builder for slot-family (`slot_family`) and endpoint/surface usage
//! comparing local (`mine`) vs aggregate (`all_users_1h`) metrics without alias double-counting.

mod accumulate;
mod buckets;
mod finalize;
mod match_usage;
mod types;

pub use buckets::{
    project_quota_profile_rollups, COARSE_QUOTA_STALE_AFTER_MS, DEFAULT_QUOTA_STALE_AFTER_MS,
};
pub use types::RollupBundle;

use crate::events::QuotaProfile;
use crate::views::ACTIVE_AGENT_WINDOW_MS;
use accumulate::{accumulate_model_rollups, attach_profile_surface_totals, ModelRollupCtx};
use buckets::attach_slot_profile_meta;
use finalize::{finalize_endpoint_rollups, finalize_slot_rollups};
use match_usage::{deduplicated_primary_models, model_bare_candidates};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use types::{
    build_rollup_group_index, by_source_map_to_json, store_summary_has_records, str_field,
    str_or_meta_field, Counts, EpAcc, SlotAcc, TotalsAcc,
};

pub fn build_slot_and_endpoint_rollups(
    models: &[Value],
    store_usage_summary: &Value,
    endpoint_filter: Option<&str>,
) -> RollupBundle {
    build_slot_and_endpoint_rollups_with_profiles(models, store_usage_summary, &[], endpoint_filter)
}

pub fn build_slot_and_endpoint_rollups_with_profiles(
    models: &[Value],
    store_usage_summary: &Value,
    quota_profiles: &[QuotaProfile],
    endpoint_filter: Option<&str>,
) -> RollupBundle {
    let primary = deduplicated_primary_models(models);
    let rollup_groups = build_rollup_group_index(quota_profiles);
    let store_per_model = store_usage_summary.get("per_model").and_then(Value::as_object);
    let store_per_bucket = store_usage_summary.get("per_bucket").and_then(Value::as_object);
    let mut collector_claimed_models: BTreeSet<String> = BTreeSet::new();
    let mut claimed_models: BTreeSet<String> = BTreeSet::new();
    let mut claimed_buckets: BTreeSet<String> = BTreeSet::new();
    // Pre-claim exact `{provider}:{id}`, bare IDs, aliases, and buckets already attributed via
    // collector `my_usage.w24h` in `collector_claimed_models` (separate from step-3 `claimed_models`)
    // so cross-surface aliases lacking `my_usage` skip step-2 `store_per_bucket` double-counting
    // while multi-env models that both lack `my_usage` still attribute to disjoint buckets.
    for m in &primary {
        let my_u = m.get("my_usage");
        let m24_reqs = Counts::from_value(my_u.and_then(|u| u.get("w24h"))).requests;
        if my_u.is_some() && m24_reqs > 0 {
            let id = str_field(m, "id");
            let provider = str_field(m, "provider");
            if !provider.is_empty() && !id.is_empty() {
                collector_claimed_models.insert(format!("{provider}:{id}"));
            }
            for cand in model_bare_candidates(m, id) {
                collector_claimed_models.insert(cand);
            }
            let bk = str_or_meta_field(m, "bucket_key");
            if !bk.is_empty() {
                claimed_buckets.insert(bk.to_string());
            }
        }
    }
    let mut slots: BTreeMap<String, SlotAcc> = BTreeMap::new();
    let mut eps: BTreeMap<String, EpAcc> = BTreeMap::new();
    let mut tot = TotalsAcc::default();

    let mut rollup_ctx = ModelRollupCtx {
        store_per_model,
        store_per_bucket,
        collector_claimed_models: &collector_claimed_models,
        claimed_models: &mut claimed_models,
        claimed_buckets: &mut claimed_buckets,
        endpoint_filter,
        rollup_groups: &rollup_groups,
        slots: &mut slots,
        eps: &mut eps,
        tot: &mut tot,
    };
    for m in &primary {
        accumulate_model_rollups(m, &mut rollup_ctx);
    }

    attach_profile_surface_totals(&mut eps, quota_profiles, endpoint_filter);
    attach_slot_profile_meta(&mut slots, quota_profiles);

    let active_covered = store_usage_summary
        .get("active_window_covered")
        .and_then(Value::as_bool)
        == Some(true);
    let covers_24h = store_usage_summary
        .get("covers_24h")
        .and_then(Value::as_bool)
        == Some(true);
    let store_has_records = store_summary_has_records(store_usage_summary);
    let store_now_ms = store_usage_summary.get("now_ms").and_then(Value::as_i64);
    let mut recent_24h: BTreeSet<String> = tot.recent_agents;
    recent_24h.extend(tot.agents.iter().cloned());
    if let Some(arr) = store_usage_summary.get("recent_agents_24h").and_then(Value::as_array) {
        for x in arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "unknown")
        {
            recent_24h.insert(x.to_string());
        }
    }
    let active_now: Vec<String> = if active_covered && store_has_records {
        store_usage_summary
            .get("active_agents_now")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "unknown")
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    } else if store_now_ms.is_some_and(|now| {
        tot.last_used_ms
            .is_some_and(|ts| ts < now.saturating_sub(ACTIVE_AGENT_WINDOW_MS))
    }) {
        Vec::new()
    } else if let Some(now_set) = tot.agents_now {
        now_set.into_iter().collect()
    } else {
        tot.agents.into_iter().collect()
    };
    let store_src_24h = store_usage_summary
        .get("per_source_24h")
        .or_else(|| covers_24h.then(|| store_usage_summary.get("per_source")).flatten())
        .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()));
    let summary_by_source = match store_src_24h {
        Some(src) if covers_24h || tot.by_source.is_empty() => src.clone(),
        _ => by_source_map_to_json(tot.by_source),
    };

    let rollup_now_ms = store_now_ms.unwrap_or(0);
    let quota_profile_rollups =
        project_quota_profile_rollups(quota_profiles, store_usage_summary, rollup_now_ms);

    RollupBundle {
        slot_rollups: finalize_slot_rollups(slots, store_usage_summary),
        endpoint_rollups: finalize_endpoint_rollups(eps),
        quota_profile_rollups,
        mine_usage_summary: json!({
            "source": if tot.has_collector { "collector" } else { "store" },
            "w1h": tot.m1.to_json_win(Some(60.0)),
            "w24h": tot.m24.to_json_win(Some(1440.0)),
            "wall": tot.mall.to_json_win(None),
            "active_agents": active_now,
            "active_agents_now": active_now,
            "recent_agents_24h": recent_24h.into_iter().collect::<Vec<_>>(),
            "by_source": summary_by_source,
            "source_links": tot.source_links,
        }),
    }
}
