//! Per-model accumulation into endpoint, slot, and overall usage rollup accumulators.

use super::match_usage::{
    match_store_usage_for_model, model_surface_prefix, resolve_slot_id, StoreUsageLookup,
};
use super::types::{
    endpoint_matches, extend_str_set, merge_by_source_map, merge_source_links, model_source_links,
    str_field, str_or_meta_field, AggTotals, Counts, EpAcc, SlotAcc, TotalsAcc,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct ModelRollupCtx<'a> {
    pub store_per_model: Option<&'a serde_json::Map<String, Value>>,
    pub store_per_bucket: Option<&'a serde_json::Map<String, Value>>,
    pub collector_claimed_models: &'a BTreeSet<String>,
    pub claimed_models: &'a mut BTreeSet<String>,
    pub claimed_buckets: &'a mut BTreeSet<String>,
    pub endpoint_filter: Option<&'a str>,
    pub rollup_groups: &'a BTreeMap<String, String>,
    pub slots: &'a mut BTreeMap<String, SlotAcc>,
    pub eps: &'a mut BTreeMap<String, EpAcc>,
    pub tot: &'a mut TotalsAcc,
}

pub(super) fn attach_profile_surface_totals(
    eps: &mut BTreeMap<String, EpAcc>,
    quota_profiles: &[crate::events::QuotaProfile],
    endpoint_filter: Option<&str>,
) {
    for p in quota_profiles {
        let Some(surf_map) = p
            .meta
            .as_ref()
            .and_then(|m| m.get("surface_aggregate_totals").or_else(|| m.get("surfaceAggregateTotals")))
            .and_then(Value::as_object)
        else {
            continue;
        };
        for (surf, stats) in surf_map {
            if !endpoint_matches(surf, endpoint_filter) {
                continue;
            }
            let e = eps.entry(surf.clone()).or_default();
            if e.surface_totals.is_none() {
                e.surface_totals = Some(stats.clone());
            }
            if let Some((prov, _)) = surf.split_once(':') {
                e.providers.insert(prov.to_string());
            }
        }
    }
}

struct EndpointAccInput<'a> {
    m: &'a Value,
    id: &'a str,
    provider: &'a str,
    surface: &'a str,
    my_u: Option<&'a Value>,
    m1: &'a Counts,
    m24: &'a Counts,
    mall: &'a Counts,
    matched_store_ep: Option<String>,
    last_ms: Option<i64>,
    agents: &'a [String],
    m_links: &'a [Value],
    has_ep_filter: bool,
}

fn accumulate_model_endpoints(input: EndpointAccInput<'_>, ctx: &mut ModelRollupCtx<'_>) {
    let EndpointAccInput {
        m,
        id,
        provider,
        surface,
        my_u,
        m1,
        m24,
        mall,
        matched_store_ep,
        last_ms,
        agents,
        m_links,
        has_ep_filter,
    } = input;
    let endpoint_filter = ctx.endpoint_filter;
    let rollup_groups = ctx.rollup_groups;
    let mut seen_mine_ep = false;
    if let Some(ep_map) = my_u.and_then(|u| u.get("endpoints")).and_then(Value::as_object) {
        for (ep, ew) in ep_map {
            seen_mine_ep = true;
            if !endpoint_matches(ep, endpoint_filter) {
                continue;
            }
            let ew1 = Counts::from_value(ew.get("w1h"));
            let ew24 = Counts::from_value(ew.get("w24h"));
            let ewall = Counts::from_value(ew.get("wall"));
            let e = ctx.eps.entry(ep.clone()).or_default();
            if ew.get("endpoint_inferred").and_then(Value::as_bool) == Some(true)
                && e.mine_24h.requests == 0
            {
                e.endpoint_inferred = true;
            } else if ew.get("endpoint_inferred").and_then(Value::as_bool) == Some(false) {
                e.endpoint_inferred = false;
            }
            if let Some(lbl) = ew.get("endpoint_label").and_then(Value::as_str).filter(|s| !s.is_empty())
            {
                if e.endpoint_label.is_empty() || !e.endpoint_inferred {
                    e.endpoint_label = lbl.to_string();
                }
            }
            if !provider.is_empty() {
                e.providers.insert(provider.to_string());
            }
            e.models.insert(id.to_string());
            e.mine_1h.merge(&ew1);
            e.mine_24h.merge(&ew24);
            e.mine_all.merge(&ewall);
            e.agents.extend(agents.iter().cloned());
            if let Some(ts) = last_ms {
                e.last_used_ms = Some(e.last_used_ms.map_or(ts, |p| p.max(ts)));
            }
            if has_ep_filter {
                ctx.tot.m1.merge(&ew1);
                ctx.tot.m24.merge(&ew24);
                ctx.tot.mall.merge(&ewall);
                if ew.get("recent_agents_24h").is_some() {
                    extend_str_set(&mut ctx.tot.recent_agents, ew.get("recent_agents_24h"));
                } else {
                    ctx.tot.agents.extend(agents.iter().cloned());
                }
                let ew_now = ew.get("active_agents_now").or_else(|| ew.get("active_agents"));
                if ew_now.is_some() {
                    let set = ctx.tot.agents_now.get_or_insert_with(BTreeSet::new);
                    extend_str_set(set, ew_now);
                }
                merge_by_source_map(&mut ctx.tot.by_source, ew.get("by_source"));
                if let Some(ts) = ew.get("last_used_ms").and_then(Value::as_i64).or(last_ms) {
                    ctx.tot.last_used_ms = Some(ctx.tot.last_used_ms.map_or(ts, |p| p.max(ts)));
                }
                merge_source_links(
                    &mut ctx.tot.source_links,
                    &mut ctx.tot.source_seen,
                    m_links,
                    Some(ep),
                    rollup_groups,
                    24,
                );
            }
            merge_source_links(&mut e.source_links, &mut e.source_seen, m_links, Some(ep), rollup_groups, 16);
        }
    }
    let effective_ep = if !surface.is_empty() {
        Some(surface.to_string())
    } else {
        matched_store_ep.or_else(|| model_surface_prefix(m, id, provider))
    };
    if !seen_mine_ep && m24.requests > 0 {
        if let Some(ep_key) = effective_ep.as_deref().filter(|ep| endpoint_matches(ep, endpoint_filter)) {
            if has_ep_filter {
                if let Some(u) = my_u {
                    if let Some(arr) = u.get("active_agents_now") {
                        let set = ctx.tot.agents_now.get_or_insert_with(BTreeSet::new);
                        extend_str_set(set, Some(arr));
                    }
                    extend_str_set(&mut ctx.tot.recent_agents, u.get("recent_agents_24h"));
                    merge_by_source_map(&mut ctx.tot.by_source, u.get("by_source"));
                }
                ctx.tot.agents.extend(agents.iter().cloned());
                if let Some(ts) = last_ms {
                    ctx.tot.last_used_ms = Some(ctx.tot.last_used_ms.map_or(ts, |p| p.max(ts)));
                }
            }
            let e = ctx.eps.entry(ep_key.to_string()).or_default();
            if !provider.is_empty() {
                e.providers.insert(provider.to_string());
            }
            e.models.insert(id.to_string());
            e.mine_1h.merge(m1);
            e.mine_24h.merge(m24);
            e.mine_all.merge(mall);
            merge_source_links(&mut e.source_links, &mut e.source_seen, m_links, Some(ep_key), rollup_groups, 16);
        }
    }
    accumulate_model_surface_metadata(m, id, provider, surface, m_links, ctx);
}

fn accumulate_model_surface_metadata(
    m: &Value,
    id: &str,
    provider: &str,
    surface: &str,
    m_links: &[Value],
    ctx: &mut ModelRollupCtx<'_>,
) {
    if let Some(arr) = m.get("aggregate_samples").and_then(Value::as_array) {
        for s in arr {
            let surf = str_field(s, "surface");
            if surf.is_empty() || !endpoint_matches(surf, ctx.endpoint_filter) {
                continue;
            }
            let e = ctx.eps.entry(surf.to_string()).or_default();
            if !provider.is_empty() {
                e.providers.insert(provider.to_string());
            }
            e.models.insert(id.to_string());
            e.all_1h.add_sample(s);
            merge_source_links(
                &mut e.source_links,
                &mut e.source_seen,
                m_links,
                Some(surf),
                ctx.rollup_groups,
                16,
            );
        }
    }
    if !surface.is_empty() && endpoint_matches(surface, ctx.endpoint_filter) {
        let e = ctx.eps.entry(surface.to_string()).or_default();
        if !provider.is_empty() {
            e.providers.insert(provider.to_string());
        }
        e.models.insert(id.to_string());
        if let Some(ep_arr) = m.get("endpoints").and_then(Value::as_array) {
            for ep_obj in ep_arr {
                let sp = str_field(ep_obj, "serving_path");
                if !sp.is_empty() {
                    e.serving_paths.insert(sp.to_string());
                }
            }
        }
        merge_source_links(
            &mut e.source_links,
            &mut e.source_seen,
            m_links,
            Some(surface),
            ctx.rollup_groups,
            16,
        );
    }
}

pub(super) fn accumulate_model_rollups(m: &Value, ctx: &mut ModelRollupCtx<'_>) {
    let id = str_field(m, "id");
    let provider = str_field(m, "provider");
    let surface = str_field(m, "surface");
    let slot_id = resolve_slot_id(m, id);
    let my_u = m.get("my_usage");
    if my_u.is_some() {
        ctx.tot.has_collector = true;
    }
    let m1 = Counts::from_value(my_u.and_then(|u| u.get("w1h")));
    let mut m24 = Counts::from_value(my_u.and_then(|u| u.get("w24h")));
    let mut mall = Counts::from_value(my_u.and_then(|u| u.get("wall")));
    let mut matched_store_ep: Option<String> = None;
    if m24.requests == 0 {
        let mut lookup = StoreUsageLookup {
            store_per_model: ctx.store_per_model,
            store_per_bucket: ctx.store_per_bucket,
            collector_claimed_models: ctx.collector_claimed_models,
            claimed_models: ctx.claimed_models,
            claimed_buckets: ctx.claimed_buckets,
        };
        if let Some((sc, ep_hint)) = match_store_usage_for_model(m, id, provider, &mut lookup) {
            m24 = sc.clone();
            if mall.requests == 0 {
                mall = sc;
            }
            matched_store_ep = ep_hint;
        }
    }
    let last_ms = my_u.and_then(|u| u.get("last_used_ms")).and_then(Value::as_i64);
    let agents: Vec<String> = my_u
        .and_then(|u| u.get("active_agents"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();

    let m_links = model_source_links(m);
    let has_ep_filter = ctx.endpoint_filter.is_some_and(|f| !f.trim().is_empty() && f != "all");
    if !has_ep_filter {
        ctx.tot.m1.merge(&m1);
        ctx.tot.m24.merge(&m24);
        ctx.tot.mall.merge(&mall);
        ctx.tot.agents.extend(agents.iter().cloned());
        if let Some(u) = my_u {
            if let Some(arr) = u.get("active_agents_now") {
                let set = ctx.tot.agents_now.get_or_insert_with(BTreeSet::new);
                extend_str_set(set, Some(arr));
            }
            extend_str_set(&mut ctx.tot.recent_agents, u.get("recent_agents_24h"));
            merge_by_source_map(&mut ctx.tot.by_source, u.get("by_source"));
        }
        if let Some(ts) = last_ms {
            ctx.tot.last_used_ms = Some(ctx.tot.last_used_ms.map_or(ts, |p| p.max(ts)));
        }
        merge_source_links(
            &mut ctx.tot.source_links,
            &mut ctx.tot.source_seen,
            m_links,
            None,
            ctx.rollup_groups,
            24,
        );
    }

    accumulate_model_endpoints(
        EndpointAccInput {
            m,
            id,
            provider,
            surface,
            my_u,
            m1: &m1,
            m24: &m24,
            mall: &mall,
            matched_store_ep,
            last_ms,
            agents: &agents,
            m_links,
            has_ep_filter,
        },
        ctx,
    );

    if !slot_id.is_empty() {
        let input = SlotEntryInput {
            m,
            id,
            slot_id,
            m1: &m1,
            m24: &m24,
            mall: &mall,
            last_ms,
            agents,
            endpoint_filter: ctx.endpoint_filter,
            rollup_groups: ctx.rollup_groups,
        };
        accumulate_slot_entry(input, ctx.slots);
    }
}

struct SlotEntryInput<'a> {
    m: &'a Value,
    id: &'a str,
    slot_id: &'a str,
    m1: &'a Counts,
    m24: &'a Counts,
    mall: &'a Counts,
    last_ms: Option<i64>,
    agents: Vec<String>,
    endpoint_filter: Option<&'a str>,
    rollup_groups: &'a BTreeMap<String, String>,
}

pub(super) fn pick_preferred_series_blob(existing: &mut Option<Value>, incoming: &Value, series_key: &str) {
    let incoming_has_series =
        incoming.get(series_key).and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    let existing_has_series = existing
        .as_ref()
        .and_then(|v| v.get(series_key))
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let incoming_updated = incoming.get("updated_ms").and_then(Value::as_i64).unwrap_or(0);
    let existing_updated = existing
        .as_ref()
        .and_then(|v| v.get("updated_ms"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if existing.is_none()
        || (incoming_has_series && !existing_has_series)
        || (incoming_has_series == existing_has_series && incoming_updated > existing_updated)
    {
        *existing = Some(incoming.clone());
    }
}

fn accumulate_slot_entry(input: SlotEntryInput<'_>, slots: &mut BTreeMap<String, SlotAcc>) {
    let SlotEntryInput {
        m,
        id,
        slot_id,
        m1,
        m24,
        mall,
        last_ms,
        agents,
        endpoint_filter,
        rollup_groups,
    } = input;
    let sa = slots.entry(slot_id.to_string()).or_default();
    if sa.label.is_empty() {
        sa.label = str_or_meta_field(m, "slot_label").to_string();
        sa.tier = str_or_meta_field(m, "slot_tier").to_string();
        sa.serving_path = str_or_meta_field(m, "serving_path").to_string();
    }
    if sa.serving_path_display.is_empty() {
        sa.serving_path_display = str_or_meta_field(m, "serving_path_display").to_string();
    }
    merge_source_links(
        &mut sa.source_links,
        &mut sa.source_seen,
        model_source_links(m),
        None,
        rollup_groups,
        16,
    );
    if let Some(gb) = m
        .get("guardrail_bounds")
        .or_else(|| m.get("meta").and_then(|meta| meta.get("guardrail_bounds")))
        .filter(|v| !v.is_null())
    {
        pick_preferred_series_blob(&mut sa.guardrail_bounds, gb, "series_24h");
    }
    if let Some(st) = m
        .get("slot_telemetry")
        .or_else(|| m.get("meta").and_then(|meta| meta.get("slot_telemetry")))
        .filter(|v| !v.is_null())
    {
        pick_preferred_series_blob(&mut sa.slot_telemetry, st, "series_7d");
    }
    let canon_var_id = id.split_once(':').map_or(id, |(_, rest)| rest);
    sa.variants.insert(canon_var_id.to_string());
    let ep_filtered = endpoint_filter.is_some_and(|f| {
        let f = f.trim();
        !f.is_empty() && f != "all"
    });
    let mut has_ep_map = false;
    let (mut eff_m1, mut eff_m24, mut eff_mall) =
        (Counts::default(), Counts::default(), Counts::default());
    let mut ep_last_ms: Option<i64> = None;
    if let Some(ep_map) = m.get("my_usage").and_then(|u| u.get("endpoints")).and_then(Value::as_object)
    {
        has_ep_map = !ep_map.is_empty();
        for (ep, ew) in ep_map {
            if !endpoint_matches(ep, endpoint_filter) {
                continue;
            }
            let ew1 = Counts::from_value(ew.get("w1h"));
            let ew24 = Counts::from_value(ew.get("w24h"));
            let ewall = Counts::from_value(ew.get("wall"));
            eff_m1.merge(&ew1);
            eff_m24.merge(&ew24);
            eff_mall.merge(&ewall);
            let row = sa.by_ep_mine.entry(ep.clone()).or_default();
            row.0.merge(&ew1);
            row.1.merge(&ew24);
            row.2.merge(&ewall);
            if ep_filtered {
                let ew_now = ew.get("active_agents_now").or_else(|| ew.get("active_agents"));
                if ew_now.is_some() {
                    let set = sa.agents_now.get_or_insert_with(BTreeSet::new);
                    extend_str_set(set, ew_now);
                }
                if ew.get("recent_agents_24h").is_some() {
                    extend_str_set(&mut sa.recent_agents, ew.get("recent_agents_24h"));
                } else {
                    sa.recent_agents.extend(agents.iter().cloned());
                    sa.agents.extend(agents.iter().cloned());
                }
                merge_by_source_map(&mut sa.by_source, ew.get("by_source"));
                if let Some(ts) = ew.get("last_used_ms").and_then(Value::as_i64).or(last_ms) {
                    ep_last_ms = Some(ep_last_ms.map_or(ts, |p| p.max(ts)));
                }
            }
        }
    }
    let surface_matches = !ep_filtered || endpoint_matches(str_field(m, "surface"), endpoint_filter);
    if !ep_filtered || (!has_ep_map && surface_matches) {
        if let Some(ts) = last_ms {
            sa.last_used_ms = Some(sa.last_used_ms.map_or(ts, |p| p.max(ts)));
        }
        sa.recent_agents.extend(agents.iter().cloned());
        sa.agents.extend(agents);
        if let Some(my_u) = m.get("my_usage") {
            if my_u.get("active_agents_now").is_some() {
                let set = sa.agents_now.get_or_insert_with(BTreeSet::new);
                extend_str_set(set, my_u.get("active_agents_now"));
            }
            extend_str_set(&mut sa.recent_agents, my_u.get("recent_agents_24h"));
            merge_by_source_map(&mut sa.by_source, my_u.get("by_source"));
        }
    } else if let Some(ts) = ep_last_ms {
        sa.last_used_ms = Some(sa.last_used_ms.map_or(ts, |p| p.max(ts)));
    }
    let (use_m1, use_m24, use_mall) = if !ep_filtered {
        (m1.clone(), m24.clone(), mall.clone())
    } else if has_ep_map {
        (eff_m1, eff_m24, eff_mall)
    } else if surface_matches {
        (m1.clone(), m24.clone(), mall.clone())
    } else {
        (Counts::default(), Counts::default(), Counts::default())
    };
    sa.mine_1h.merge(&use_m1);
    sa.mine_24h.merge(&use_m24);
    sa.mine_all.merge(&use_mall);

    let mut v_all = AggTotals::default();
    if let Some(arr) = m.get("aggregate_samples").and_then(Value::as_array) {
        for s in arr {
            let surf = str_field(s, "surface");
            if surf.is_empty() || !endpoint_matches(surf, endpoint_filter) {
                continue;
            }
            sa.all_1h.add_sample(s);
            v_all.add_sample(s);
            sa.by_ep_all.entry(surf.to_string()).or_default().add_sample(s);
        }
    }
    if use_m24.requests > 0 || v_all.seen {
        let var_entry = sa.variants_rows.entry(canon_var_id.to_string()).or_default();
        var_entry.0.merge(&use_m1);
        var_entry.1.merge(&use_m24);
        if v_all.seen {
            var_entry.2.reqs_1h += v_all.reqs_1h;
            var_entry.2.capacity_429_1h += v_all.capacity_429_1h;
            var_entry.2.user_quota_429_1h += v_all.user_quota_429_1h;
            var_entry.2.errors_5xx_1h += v_all.errors_5xx_1h;
            var_entry.2.seen = true;
        }
    }
}
