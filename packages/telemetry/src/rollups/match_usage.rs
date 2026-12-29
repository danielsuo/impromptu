//! Model deduplication, slot resolution, and store usage attribution without alias double-counting.

use super::types::{str_field, str_or_meta_field, Counts};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn model_endpoint_keys(m: &Value) -> BTreeSet<&str> {
    m.get("my_usage")
        .and_then(|u| u.get("endpoints"))
        .and_then(Value::as_object)
        .map(|obj| obj.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

fn model_agg_surfaces(m: &Value) -> BTreeSet<&str> {
    m.get("aggregate_samples")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|s| str_field(s, "surface"))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn deduplicated_primary_models(models: &[Value]) -> Vec<&Value> {
    let bare_models: BTreeMap<&str, &Value> = models
        .iter()
        .filter_map(|m| {
            let id = str_field(m, "id");
            (!id.is_empty() && !id.contains(':')).then_some((id, m))
        })
        .collect();
    models
        .iter()
        .filter(|m| {
            let id = str_field(m, "id");
            if id.is_empty() {
                return false;
            }
            if let Some((_, rest)) = id.split_once(':') {
                if let Some(bare) = bare_models.get(rest) {
                    let bare_eps = model_endpoint_keys(bare);
                    let bare_surfs = model_agg_surfaces(bare);
                    let has_disjoint_ep = model_endpoint_keys(m).iter().any(|ep| !bare_eps.contains(ep));
                    let has_disjoint_surf =
                        model_agg_surfaces(m).iter().any(|s| !bare_surfs.contains(s));
                    if !has_disjoint_ep && !has_disjoint_surf {
                        return false;
                    }
                }
            }
            true
        })
        .collect()
}

pub(super) fn bare_model_name(raw: &str) -> &str {
    let t = raw.trim();
    let after_colon = t.rsplit_once(':').map(|(_, r)| r).unwrap_or(t);
    after_colon.rsplit_once('/').map(|(_, r)| r).unwrap_or(after_colon)
}

pub(super) fn model_bare_candidates(m: &Value, id: &str) -> BTreeSet<String> {
    let mut cands = BTreeSet::new();
    let mut push = |raw: &str| {
        let t = raw.trim();
        if !t.is_empty() {
            cands.insert(t.to_string());
            let b = bare_model_name(t);
            if !b.is_empty() {
                cands.insert(b.to_string());
            }
        }
    };
    push(id);
    if let Some(arr) = m.get("aliases").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str() {
                push(s);
            }
        }
    }
    if let Some(arr) = m.get("meta").and_then(|v| v.get("aliases")).and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str() {
                push(s);
            }
        }
    }
    cands
}

pub(super) fn model_surface_prefix<'a>(m: &'a Value, id: &'a str, provider: &'a str) -> Option<String> {
    let surf = str_or_meta_field(m, "surface");
    if !surf.is_empty() {
        return Some(surf.to_string());
    }
    let env = id.split_once('/').map(|(e, _)| e.trim()).filter(|e| !e.is_empty())?;
    if !provider.is_empty() {
        Some(format!("{provider}:{env}"))
    } else {
        None
    }
}

pub(super) fn resolve_slot_id<'a>(m: &'a Value, id: &'a str) -> &'a str {
    let family = str_or_meta_field(m, "slot_family");
    if !family.is_empty() {
        return family;
    }
    let explicit = str_or_meta_field(m, "slot_id");
    if !explicit.is_empty() {
        return explicit;
    }
    let has_guardrail = m
        .get("guardrail_bounds")
        .filter(|v| v.is_object())
        .or_else(|| {
            m.get("meta")
                .and_then(|meta| meta.get("guardrail_bounds"))
                .filter(|v| v.is_object())
        })
        .is_some();
    if has_guardrail {
        return id;
    }
    ""
}

pub(super) struct StoreUsageLookup<'a> {
    pub store_per_model: Option<&'a serde_json::Map<String, Value>>,
    pub store_per_bucket: Option<&'a serde_json::Map<String, Value>>,
    pub collector_claimed_models: &'a BTreeSet<String>,
    pub claimed_models: &'a mut BTreeSet<String>,
    pub claimed_buckets: &'a mut BTreeSet<String>,
}

pub(super) fn match_store_usage_for_model(
    m: &Value,
    id: &str,
    provider: &str,
    lookup: &mut StoreUsageLookup<'_>,
) -> Option<(Counts, Option<String>)> {
    let StoreUsageLookup {
        store_per_model,
        store_per_bucket,
        collector_claimed_models,
        claimed_models,
        claimed_buckets,
    } = lookup;
    let store_per_model = *store_per_model;
    let store_per_bucket = *store_per_bucket;
    let collector_claimed_models = *collector_claimed_models;
    // 1. Exact model key match (`id` or `{provider}:{id}`).
    if let Some(pm) = store_per_model {
        let exact_keys = [
            Some(id.to_string()),
            (!provider.is_empty()).then(|| format!("{provider}:{id}")),
        ];
        for key in exact_keys.into_iter().flatten() {
            if !collector_claimed_models.contains(&key) && !claimed_models.contains(&key) {
                if let Some(sm) = pm.get(&key) {
                    let sc = Counts::from_value(Some(sm));
                    if sc.requests > 0 {
                        claimed_models.insert(key);
                        return Some((sc, None));
                    }
                }
            }
        }
    }

    let cands = model_bare_candidates(m, id);
    let cands_collector_claimed = cands.iter().any(|c| collector_claimed_models.contains(c));

    // 2. Bucket-scoped attribution (`per_bucket`) so env variants (`prod/foo` vs `canary/foo`)
    //    receive their exact bucket counts without double-counting shared bare model IDs.
    if let Some(pb) = store_per_bucket {
        let bk_direct = str_or_meta_field(m, "bucket_key");
        if !bk_direct.is_empty() && !claimed_buckets.contains(bk_direct) {
            if let Some(sb) = pb.get(bk_direct) {
                let sc = Counts::from_value(Some(sb));
                let lm = sb.get("last_model").and_then(Value::as_str).unwrap_or("");
                let bare_lm = bare_model_name(lm);
                let lm_collector_claimed = !lm.is_empty()
                    && (collector_claimed_models.contains(lm)
                        || collector_claimed_models.contains(bare_lm));
                if sc.requests > 0
                    && !lm_collector_claimed
                    && !(lm.is_empty() && cands_collector_claimed)
                    && (lm.is_empty() || cands.contains(bare_lm))
                {
                    claimed_buckets.insert(bk_direct.to_string());
                    let ep = bk_direct.rsplit_once(':').map(|(p, _)| p.to_string());
                    return Some((sc, ep));
                }
            }
        }
        // Infer bucket from env/surface prefix (e.g. `prod/alpha-high` -> `cloud_a:prod+canary:*`
        // whose `last_model` is `alpha-high`).
        if let Some(surf_pref) = model_surface_prefix(m, id, provider) {
            let surf_lc = surf_pref.to_ascii_lowercase();
            let env_part = surf_lc.split_once(':').map(|(_, r)| r).unwrap_or(&surf_lc);
            let prov_lc = provider.to_ascii_lowercase();
            for (bk, sb) in pb {
                if claimed_buckets.contains(bk) {
                    continue;
                }
                let lm = sb.get("last_model").and_then(Value::as_str).unwrap_or("");
                let bare_lm = bare_model_name(lm);
                if lm.is_empty()
                    || !cands.contains(bare_lm)
                    || collector_claimed_models.contains(lm)
                    || collector_claimed_models.contains(bare_lm)
                {
                    continue;
                }
                let bk_lc = bk.to_ascii_lowercase();
                let bk_matches_surf = bk_lc.starts_with(&format!("{surf_lc}:"))
                    || (!prov_lc.is_empty()
                        && bk_lc.starts_with(&format!("{prov_lc}:"))
                        && bk_lc
                            .split(':')
                            .nth(1)
                            .is_some_and(|env_tok| env_tok.split('+').any(|p| p == env_part)));
                if bk_matches_surf {
                    let sc = Counts::from_value(Some(sb));
                    if sc.requests > 0 {
                        claimed_buckets.insert(bk.clone());
                        let ep = bk.rsplit_once(':').map(|(p, _)| p.to_string());
                        return Some((sc, ep));
                    }
                }
            }
        }
    }

    // 3. Fallback to bare model ID / aliases in `per_model` (claimed once to prevent double-count).
    if let Some(pm) = store_per_model {
        for cand in &cands {
            if !collector_claimed_models.contains(cand) && !claimed_models.contains(cand) {
                if let Some(sm) = pm.get(cand) {
                    let sc = Counts::from_value(Some(sm));
                    if sc.requests > 0 {
                        claimed_models.insert(cand.clone());
                        return Some((sc, None));
                    }
                }
            }
        }
    }
    None
}
