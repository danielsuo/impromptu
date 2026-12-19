//! Finalize accumulated slot and endpoint rollup maps into sorted JSON arrays.

use super::types::{
    by_source_map_to_json, source_link_key, store_summary_has_records, AggTotals, Counts, EpAcc,
    SlotAcc,
};
use crate::views::ACTIVE_AGENT_WINDOW_MS;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

fn json_str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn finalize_slot_rollups(
    slots: BTreeMap<String, SlotAcc>,
    store_usage_summary: &Value,
) -> Vec<Value> {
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
    let store_per_slot = store_usage_summary.get("per_slot").and_then(Value::as_object);
    slots
        .into_iter()
        .map(|(slot_id, mut sa)| {
            let store_slot = store_per_slot
                .and_then(|m| m.get(&slot_id))
                .and_then(Value::as_object);
            let mut ep_keys: BTreeSet<String> = sa.by_ep_mine.keys().cloned().collect();
            ep_keys.extend(sa.by_ep_all.keys().cloned());
            let by_endpoint: Vec<Value> = ep_keys
                .into_iter()
                .map(|ep| {
                    let (em1, em24, emall) = sa.by_ep_mine.remove(&ep).unwrap_or_default();
                    let ea = sa.by_ep_all.get(&ep);
                    json!({
                        "endpoint": ep,
                        "mine_1h": em1.to_json_win(Some(60.0)),
                        "mine_24h": em24.to_json_win(Some(1440.0)),
                        "mine_all": emall.to_json_win(None),
                        "all_users_1h": ea.map(AggTotals::to_json),
                    })
                })
                .collect();
            let mut rows: Vec<(String, Counts, Counts, AggTotals)> = sa
                .variants_rows
                .into_iter()
                .map(|(m, (c1, c24, agg))| (m, c1, c24, agg))
                .collect();
            rows.sort_by(|a, b| {
                let ra = if a.3.seen { a.3.reqs_1h } else { 0.0 };
                let rb = if b.3.seen { b.3.reqs_1h } else { 0.0 };
                rb.total_cmp(&ra)
                    .then_with(|| b.2.requests.cmp(&a.2.requests))
                    .then_with(|| a.0.cmp(&b.0))
            });
            let variant_breakdown: Vec<Value> = rows
                .into_iter()
                .map(|(model, vm1, vm24, va)| {
                    json!({
                        "model": model,
                        "mine_1h": vm1.to_json_win(Some(60.0)),
                        "mine_24h": vm24.to_json_win(Some(1440.0)),
                        "all_users_1h": va.seen.then(|| va.to_json()),
                    })
                })
                .collect();
            let mut recent_24h: BTreeSet<String> = sa.recent_agents.clone();
            recent_24h.extend(sa.agents.iter().cloned());
            if let Some(ss) = store_slot {
                recent_24h.extend(json_str_list(ss.get("recent_agents_24h")));
            }
            let active_now: Vec<String> = if active_covered && store_has_records {
                store_slot
                    .map(|ss| json_str_list(ss.get("active_agents_now")))
                    .unwrap_or_default()
            } else if store_now_ms.is_some_and(|now| {
                sa.last_used_ms
                    .is_some_and(|ts| ts < now.saturating_sub(ACTIVE_AGENT_WINDOW_MS))
            }) {
                Vec::new()
            } else if let Some(now_set) = sa.agents_now {
                now_set.into_iter().collect()
            } else {
                sa.agents.into_iter().collect()
            };
            let store_by_source = store_slot
                .and_then(|ss| ss.get("by_source"))
                .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()));
            let by_source = match store_by_source {
                Some(src) if covers_24h || sa.by_source.is_empty() => src.clone(),
                _ => by_source_map_to_json(sa.by_source),
            };
            if let Some(gb) = sa.guardrail_bounds.as_mut() {
                if let Some(arr) = gb.get_mut("source_links").and_then(Value::as_array_mut) {
                    arr.sort_by_key(|l| l.get("primary").and_then(Value::as_bool) != Some(true));
                    for link in arr.iter() {
                        if link.get("primary").and_then(Value::as_bool) == Some(true) {
                            let key = source_link_key(link);
                            if !key.trim_matches('|').is_empty() && sa.source_seen.insert(key) {
                                sa.source_links.push(link.clone());
                            }
                        }
                    }
                }
            }
            sa.source_links
                .sort_by_key(|l| l.get("primary").and_then(Value::as_bool) != Some(true));
            let mut obj = serde_json::Map::new();
            obj.insert("slot_id".into(), json!(slot_id));
            obj.insert(
                "label".into(),
                json!(if sa.label.is_empty() { slot_id } else { sa.label }),
            );
            obj.insert("tier".into(), json!(sa.tier));
            obj.insert("serving_path".into(), json!(sa.serving_path));
            if !sa.serving_path_display.is_empty() {
                obj.insert(
                    "serving_path_display".into(),
                    json!(sa.serving_path_display),
                );
            }
            obj.insert(
                "variants".into(),
                json!(sa.variants.into_iter().collect::<Vec<_>>()),
            );
            if active_covered && store_has_records {
                let mine_5m = Counts::from_value(store_slot.and_then(|ss| ss.get("mine_5m")));
                obj.insert("mine_5m".into(), mine_5m.to_json_win(Some(5.0)));
            }
            obj.insert("mine_1h".into(), sa.mine_1h.to_json_win(Some(60.0)));
            obj.insert("mine_24h".into(), sa.mine_24h.to_json_win(Some(1440.0)));
            obj.insert("mine_all".into(), sa.mine_all.to_json_win(None));
            obj.insert("last_used_ms".into(), json!(sa.last_used_ms));
            obj.insert("active_agents".into(), json!(active_now));
            obj.insert("active_agents_now".into(), json!(active_now));
            obj.insert(
                "recent_agents_24h".into(),
                json!(recent_24h.into_iter().collect::<Vec<_>>()),
            );
            obj.insert("by_source".into(), by_source);
            obj.insert(
                "all_users_1h".into(),
                json!(sa.all_1h.seen.then(|| sa.all_1h.to_json())),
            );
            obj.insert("by_endpoint".into(), json!(by_endpoint));
            obj.insert("variant_breakdown".into(), json!(variant_breakdown));
            obj.insert("source_links".into(), json!(sa.source_links));
            if let Some(pk) = sa.pool_kind {
                obj.insert("poolKind".into(), json!(pk));
            }
            if let Some(ms) = sa.stale_after_ms {
                obj.insert("staleAfterMs".into(), json!(ms));
            }
            if let Some(tracked) = sa.errors_429_tracked {
                obj.insert("errors429Tracked".into(), json!(tracked));
            }
            if let Some(g) = sa.guardrail {
                obj.insert("guardrail".into(), g);
            }
            if let Some(gb) = sa.guardrail_bounds {
                obj.insert("guardrail_bounds".into(), gb);
            }
            if let Some(st) = sa.slot_telemetry {
                obj.insert("slot_telemetry".into(), st);
            }
            Value::Object(obj)
        })
        .collect()
}

fn endpoint_provider(ep: &str, providers: &BTreeSet<String>) -> String {
    if let Some((prefix, _)) = ep.split_once(':') {
        return prefix.to_string();
    }
    providers.iter().next().cloned().unwrap_or_default()
}

fn is_redundant_composite_endpoint(ep: &str, ea: &EpAcc, present_keys: &BTreeSet<String>) -> bool {
    if ea.mine_1h.requests > 0
        || ea.mine_24h.requests > 0
        || ea.mine_all.requests > 0
        || ea.all_1h.seen
    {
        return false;
    }
    let Some((prov, rest)) = ep.split_once(':') else {
        return false;
    };
    if !rest.contains('+') {
        return false;
    }
    rest.split('+').any(|part| present_keys.contains(&format!("{prov}:{part}")))
}

pub(super) fn finalize_endpoint_rollups(eps: BTreeMap<String, EpAcc>) -> Vec<Value> {
    let present_keys: BTreeSet<String> = eps.keys().cloned().collect();
    let mut endpoint_rollups: Vec<Value> = eps
        .into_iter()
        .filter(|(ep, ea)| !is_redundant_composite_endpoint(ep, ea, &present_keys))
        .map(|(ep, ea)| {
            let status = if ea.all_1h.seen || ea.surface_totals.is_some() {
                "live"
            } else {
                "local_only"
            };
            let provider = endpoint_provider(&ep, &ea.providers);
            let ep_label = if ea.endpoint_label.is_empty() {
                if ea.endpoint_inferred {
                    format!("{ep} (from config)")
                } else {
                    ep.clone()
                }
            } else {
                ea.endpoint_label
            };
            json!({
                "endpoint": ep,
                "endpoint_inferred": ea.endpoint_inferred,
                "endpoint_label": ep_label,
                "provider": provider,
                "serving_paths": ea.serving_paths.into_iter().take(12).collect::<Vec<_>>(),
                "telemetry_status": status,
                "mine_1h": ea.mine_1h.to_json_win(Some(60.0)),
                "mine_24h": ea.mine_24h.to_json_win(Some(1440.0)),
                "mine_all": ea.mine_all.to_json_win(None),
                "active_agents": ea.agents.into_iter().collect::<Vec<_>>(),
                "last_used_ms": ea.last_used_ms,
                "all_users_1h": ea.all_1h.seen.then(|| ea.all_1h.to_json()),
                "surface_totals": ea.surface_totals,
                "model_count": ea.models.len(),
                "source_links": ea.source_links,
            })
        })
        .collect();
    endpoint_rollups.sort_by(|a, b| {
        let ra = a
            .get("surface_totals")
            .and_then(|v| v.get("reqs_1h"))
            .and_then(Value::as_f64)
            .or_else(|| a.get("all_users_1h").and_then(|v| v.get("reqs_1h")).and_then(Value::as_f64))
            .unwrap_or(0.0);
        let rb = b
            .get("surface_totals")
            .and_then(|v| v.get("reqs_1h"))
            .and_then(Value::as_f64)
            .or_else(|| b.get("all_users_1h").and_then(|v| v.get("reqs_1h")).and_then(Value::as_f64))
            .unwrap_or(0.0);
        let ma = a.get("mine_24h").and_then(|v| v.get("requests")).and_then(Value::as_u64).unwrap_or(0);
        let mb = b.get("mine_24h").and_then(|v| v.get("requests")).and_then(Value::as_u64).unwrap_or(0);
        rb.total_cmp(&ra).then_with(|| mb.cmp(&ma))
    });
    endpoint_rollups
}
