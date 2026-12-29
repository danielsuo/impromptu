//! Shared rollup accumulator types and field/source-link helpers.

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub struct RollupBundle {
    pub slot_rollups: Vec<Value>,
    pub endpoint_rollups: Vec<Value>,
    pub quota_profile_rollups: Vec<Value>,
    pub mine_usage_summary: Value,
}

#[derive(Default, Clone)]
pub(super) struct Counts {
    pub requests: u64,
    pub errors_429: u64,
    pub requests_429_tracked: u64,
    pub tokens_in: u64,
    pub tokens_cached: u64,
    pub tokens_out: u64,
    pub tokens_thought: u64,
    pub non_cached_tokens: u64,
    pub total_tokens: u64,
}

impl Counts {
    pub fn from_value(v: Option<&Value>) -> Self {
        let Some(obj) = v.and_then(Value::as_object) else {
            return Self::default();
        };
        let get_u = |k: &str| obj.get(k).and_then(Value::as_u64).unwrap_or(0);
        let reqs = get_u("requests");
        let e429 = get_u("errors_429");
        let explicitly_untracked = obj.get("errors_429_tracked").and_then(Value::as_bool) == Some(false)
            || obj.get("errors429Tracked").and_then(Value::as_bool) == Some(false);
        let requests_429_tracked = obj
            .get("requests_429_tracked")
            .and_then(Value::as_u64)
            .unwrap_or(if e429 > 0 || !explicitly_untracked { reqs } else { 0 });
        let tin = get_u("tokens_in");
        let tc = get_u("tokens_cached").min(tin);
        let tout = get_u("tokens_out");
        let tth = get_u("tokens_thought");
        let nc = tin.saturating_sub(tc).saturating_add(tout).saturating_add(tth);
        let tot = obj
            .get("total_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| tin.saturating_add(tout).saturating_add(tth));
        Self {
            requests: reqs,
            errors_429: e429,
            requests_429_tracked,
            tokens_in: tin,
            tokens_cached: tc,
            tokens_out: tout,
            tokens_thought: tth,
            non_cached_tokens: nc,
            total_tokens: tot,
        }
    }

    pub fn merge(&mut self, o: &Self) {
        self.requests += o.requests;
        self.errors_429 += o.errors_429;
        self.requests_429_tracked += o.requests_429_tracked;
        self.tokens_in += o.tokens_in;
        self.tokens_cached = self.tokens_cached.saturating_add(o.tokens_cached).min(self.tokens_in);
        self.tokens_out += o.tokens_out;
        self.tokens_thought += o.tokens_thought;
        self.non_cached_tokens += o.non_cached_tokens;
        self.total_tokens += o.total_tokens;
    }

    pub fn to_json_win(&self, window_mins: Option<f64>) -> Value {
        let round2 = |x: f64| (x * 100.0).round() / 100.0;
        let tracked = self.errors_429 > 0 || self.requests_429_tracked > 0 || self.requests == 0;
        let denom = self.requests_429_tracked.max(self.errors_429);
        let throttle_pct = if denom > 0 && tracked {
            round2((self.errors_429 as f64 / denom as f64) * 100.0)
        } else {
            0.0
        };
        let mut obj = serde_json::Map::new();
        obj.insert("requests".into(), json!(self.requests));
        obj.insert("requests_429_tracked".into(), json!(self.requests_429_tracked));
        obj.insert("errors_429".into(), json!(self.errors_429));
        obj.insert("errors_429_tracked".into(), json!(tracked));
        obj.insert("throttle_pct".into(), json!(throttle_pct));
        if let Some(mins) = window_mins.filter(|m| *m > 0.0) {
            obj.insert("rpm".into(), json!(round2(self.requests as f64 / mins)));
        }
        obj.insert("tokens_in".into(), json!(self.tokens_in));
        obj.insert(
            "uncached_input_tokens".into(),
            json!(self.tokens_in.saturating_sub(self.tokens_cached)),
        );
        obj.insert("tokens_cached".into(), json!(self.tokens_cached));
        obj.insert("tokens_out".into(), json!(self.tokens_out));
        obj.insert("tokens_thought".into(), json!(self.tokens_thought));
        obj.insert("non_cached_tokens".into(), json!(self.non_cached_tokens));
        obj.insert("total_tokens".into(), json!(self.total_tokens));
        Value::Object(obj)
    }
}

#[derive(Default, Clone)]
pub(super) struct AggTotals {
    pub reqs_1h: f64,
    pub capacity_429_1h: f64,
    pub user_quota_429_1h: f64,
    pub errors_5xx_1h: f64,
    pub reqs_24h: f64,
    pub tokens_24h: f64,
    pub non_cached_tokens_24h: f64,
    pub has_reqs_24h: bool,
    pub has_tokens_24h: bool,
    pub seen: bool,
}

impl AggTotals {
    pub fn add_sample(&mut self, s: &Value) {
        let reqs = s.get("reqs_1h").and_then(Value::as_f64).unwrap_or(0.0);
        let cap429 = s
            .get("capacity_429_1h")
            .and_then(Value::as_f64)
            .unwrap_or_else(|| s.get("throttled_1h").and_then(Value::as_f64).unwrap_or(0.0));
        let uq429 = s.get("user_quota_429_1h").and_then(Value::as_f64).unwrap_or(0.0);
        let e5xx = s
            .get("errors_5xx_1h")
            .and_then(Value::as_f64)
            .unwrap_or_else(|| s.get("errors_1h").and_then(Value::as_f64).unwrap_or(0.0));
        self.reqs_1h += reqs;
        self.capacity_429_1h += cap429;
        self.user_quota_429_1h += uq429;
        self.errors_5xx_1h += e5xx;
        if let Some(r24) = s.get("reqs_24h").and_then(Value::as_f64) {
            self.reqs_24h += r24;
            self.has_reqs_24h = true;
        }
        if let Some(t24) = s.get("tokens_24h").and_then(Value::as_f64) {
            self.tokens_24h += t24;
            self.has_tokens_24h = true;
        }
        if let Some(nt24) = s.get("non_cached_tokens_24h").and_then(Value::as_f64) {
            self.non_cached_tokens_24h += nt24;
        }
        self.seen = true;
    }

    pub fn to_json(&self) -> Value {
        let round1 = |x: f64| (x * 10.0).round() / 10.0;
        let round2 = |x: f64| (x * 100.0).round() / 100.0;
        let pct = |num: f64| if self.reqs_1h > 0.0 { round2((num / self.reqs_1h) * 100.0) } else { 0.0 };
        let mut obj = serde_json::Map::new();
        obj.insert("reqs_1h".into(), json!(round1(self.reqs_1h)));
        obj.insert("rpm".into(), json!(round2(self.reqs_1h / 60.0)));
        obj.insert("throttled_1h".into(), json!(round1(self.capacity_429_1h)));
        obj.insert("errors_1h".into(), json!(round1(self.errors_5xx_1h)));
        obj.insert("throttle_pct".into(), json!(pct(self.capacity_429_1h)));
        obj.insert("error_pct".into(), json!(pct(self.errors_5xx_1h)));
        obj.insert("capacity_429_1h".into(), json!(round1(self.capacity_429_1h)));
        obj.insert("capacity_429_pct".into(), json!(pct(self.capacity_429_1h)));
        obj.insert("user_quota_429_1h".into(), json!(round1(self.user_quota_429_1h)));
        obj.insert("user_quota_429_pct".into(), json!(pct(self.user_quota_429_1h)));
        obj.insert("errors_5xx_1h".into(), json!(round1(self.errors_5xx_1h)));
        obj.insert("errors_5xx_pct".into(), json!(pct(self.errors_5xx_1h)));
        if self.has_reqs_24h {
            obj.insert("reqs_24h".into(), json!(round1(self.reqs_24h)));
        }
        if self.has_tokens_24h {
            obj.insert("tokens_24h".into(), json!(self.tokens_24h.round()));
            if self.non_cached_tokens_24h > 0.0 {
                obj.insert(
                    "non_cached_tokens_24h".into(),
                    json!(self.non_cached_tokens_24h.round()),
                );
            }
        }
        Value::Object(obj)
    }
}

#[derive(Default)]
pub(super) struct SlotAcc {
    pub label: String,
    pub tier: String,
    pub serving_path: String,
    pub serving_path_display: String,
    pub variants: BTreeSet<String>,
    pub mine_1h: Counts,
    pub mine_24h: Counts,
    pub mine_all: Counts,
    pub last_used_ms: Option<i64>,
    pub agents: BTreeSet<String>,
    pub agents_now: Option<BTreeSet<String>>,
    pub recent_agents: BTreeSet<String>,
    pub by_source: BTreeMap<String, Counts>,
    pub all_1h: AggTotals,
    pub by_ep_mine: BTreeMap<String, (Counts, Counts, Counts)>,
    pub by_ep_all: BTreeMap<String, AggTotals>,
    pub variants_rows: BTreeMap<String, (Counts, Counts, AggTotals)>,
    pub source_links: Vec<Value>,
    pub source_seen: BTreeSet<String>,
    pub pool_kind: Option<String>,
    pub stale_after_ms: Option<i64>,
    pub errors_429_tracked: Option<bool>,
    pub guardrail: Option<Value>,
    pub guardrail_bounds: Option<Value>,
    pub slot_telemetry: Option<Value>,
}

#[derive(Default)]
pub(super) struct EpAcc {
    pub providers: BTreeSet<String>,
    pub serving_paths: BTreeSet<String>,
    pub models: BTreeSet<String>,
    pub mine_1h: Counts,
    pub mine_24h: Counts,
    pub mine_all: Counts,
    pub agents: BTreeSet<String>,
    pub last_used_ms: Option<i64>,
    pub all_1h: AggTotals,
    pub surface_totals: Option<Value>,
    pub endpoint_inferred: bool,
    pub endpoint_label: String,
    pub source_links: Vec<Value>,
    pub source_seen: BTreeSet<String>,
}

#[derive(Default)]
pub(super) struct TotalsAcc {
    pub m1: Counts,
    pub m24: Counts,
    pub mall: Counts,
    pub agents: BTreeSet<String>,
    pub agents_now: Option<BTreeSet<String>>,
    pub recent_agents: BTreeSet<String>,
    pub by_source: BTreeMap<String, Counts>,
    pub last_used_ms: Option<i64>,
    pub has_collector: bool,
    pub source_links: Vec<Value>,
    pub source_seen: BTreeSet<String>,
}

pub(super) fn extend_str_set(dst: &mut BTreeSet<String>, v: Option<&Value>) {
    if let Some(arr) = v.and_then(Value::as_array) {
        for a in arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "unknown")
        {
            dst.insert(a.to_string());
        }
    }
}

pub(super) fn merge_by_source_map(dst: &mut BTreeMap<String, Counts>, v: Option<&Value>) {
    if let Some(src_map) = v.and_then(Value::as_object) {
        for (src, sv) in src_map {
            let sc = Counts::from_value(Some(sv));
            if sc.requests > 0 || sc.total_tokens > 0 || sc.errors_429 > 0 {
                dst.entry(src.clone()).or_default().merge(&sc);
            }
        }
    }
}

pub(super) fn by_source_map_to_json(by_source: BTreeMap<String, Counts>) -> Value {
    if by_source.is_empty() {
        return json!({});
    }
    let map: serde_json::Map<String, Value> = by_source
        .into_iter()
        .map(|(k, c)| (k, c.to_json_win(Some(1440.0))))
        .collect();
    Value::Object(map)
}

pub(super) fn store_summary_has_records(store_usage_summary: &Value) -> bool {
    store_usage_summary
        .get("has_records")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            store_usage_summary.get("requests").and_then(Value::as_u64).unwrap_or(0) > 0
                || store_usage_summary
                    .get("active_agents_now")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                || store_usage_summary
                    .get("recent_agents_24h")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                || store_usage_summary
                    .get("per_source_24h")
                    .or_else(|| store_usage_summary.get("per_source"))
                    .and_then(Value::as_object)
                    .is_some_and(|m| !m.is_empty())
        })
}

pub(super) fn str_field<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("")
}

pub(super) fn str_or_meta_field<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k)
        .or_else(|| v.get("meta").and_then(|meta| meta.get(k)))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

pub(super) fn endpoint_matches(ep: &str, filter: Option<&str>) -> bool {
    let Some(f) = filter.map(str::trim).filter(|s| !s.is_empty() && *s != "all") else {
        return true;
    };
    ep.eq_ignore_ascii_case(f)
}

pub(super) fn model_source_links(m: &Value) -> &[Value] {
    m.get("source_links")
        .or_else(|| m.get("meta").and_then(|meta| meta.get("source_links")))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

pub(super) fn source_link_key(v: &Value) -> String {
    format!(
        "{}|{}|{}|{}",
        str_field(v, "kind"),
        str_field(v, "label"),
        str_field(v, "url"),
        str_field(v, "path")
    )
}

pub(super) fn build_rollup_group_index(
    quota_profiles: &[crate::events::QuotaProfile],
) -> BTreeMap<String, String> {
    let mut index = BTreeMap::new();
    for p in quota_profiles {
        let Some(group) = p.rollup_group.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        index.entry(group.to_ascii_lowercase()).or_insert_with(|| group.to_string());
        let surf = p.surface.trim();
        if !surf.is_empty() {
            index.insert(surf.to_ascii_lowercase(), group.to_string());
            if !p.provider.is_empty() && !surf.contains(':') {
                let qual = format!("{}:{surf}", p.provider);
                index.insert(qual.to_ascii_lowercase(), group.to_string());
                if surf.contains('+') {
                    for part in surf.split('+').filter(|x| !x.trim().is_empty()) {
                        index.insert(
                            format!("{}:{part}", p.provider).to_ascii_lowercase(),
                            group.to_string(),
                        );
                    }
                }
            } else if let Some((prov, rest)) = surf.split_once(':') {
                if rest.contains('+') {
                    for part in rest.split('+').filter(|x| !x.trim().is_empty()) {
                        index.insert(
                            format!("{prov}:{part}").to_ascii_lowercase(),
                            group.to_string(),
                        );
                    }
                }
            }
        }
        if let Some(sat) = p
            .meta
            .as_ref()
            .and_then(|m| {
                m.get("surface_aggregate_totals").or_else(|| m.get("surfaceAggregateTotals"))
            })
            .and_then(Value::as_object)
        {
            for s_key in sat.keys() {
                if !s_key.trim().is_empty() {
                    index.insert(s_key.trim().to_ascii_lowercase(), group.to_string());
                }
            }
        }
    }
    index
}

pub(super) fn merge_source_links(
    dst: &mut Vec<Value>,
    seen: &mut BTreeSet<String>,
    links: &[Value],
    ep_filter: Option<&str>,
    rollup_groups: &BTreeMap<String, String>,
    max_len: usize,
) {
    for link in links {
        if dst.len() >= max_len {
            break;
        }
        let kind = str_field(link, "kind");
        let surf = str_field(link, "surface");
        if let Some(ep) = ep_filter {
            let ep_group = rollup_groups.get(&ep.to_ascii_lowercase()).map(String::as_str);
            let surf_group = rollup_groups
                .get(&surf.to_ascii_lowercase())
                .map(String::as_str)
                .or_else(|| {
                    link.get("rollup_group")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            let matches_ep = surf.is_empty()
                || surf.eq_ignore_ascii_case(ep)
                || (ep_group.is_some() && surf_group == ep_group)
                || kind == "local";
            if !matches_ep {
                continue;
            }
        }
        let key = source_link_key(link);
        if !key.trim_matches('|').is_empty() && seen.insert(key) {
            dst.push(link.clone());
        }
    }
}
