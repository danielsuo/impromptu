//! Pure OSS telemetry view aggregation (`summarize_store_usage`, `QuotaWindow`, time-series bucketing,
//! and agent attribution) with zero HTTP/UI or `impromptu_models` coupling.

use crate::query::{
    canonical_usage_source, eq_or_bucket_match, eval_q_ast, model_filter_matches, parse_q_ast,
    record_bucket, record_endpoint, record_group_key, record_slot, split_csv_terms,
    ModelMetaLookup, UsageGroupBy,
};
use crate::usage_store::{query_usage_window, UsageQuery, UsageRecord};
use impromptu_store::{NodeQuery, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const DEFAULT_USAGE_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
pub const ACTIVE_AGENT_WINDOW_MS: i64 = 5 * 60 * 1000;
const COLLECTOR_BUCKET_OVERLAP_MS: i64 = 59_999;
pub const RECENT_AGENT_RATE_WINDOW_MS: i64 = 15 * 60 * 1000;
pub const RECENT_AGENT_1H_WINDOW_MS: i64 = 60 * 60 * 1000;
const STORE_AGENT_STALE_MS: i64 = 120 * 1000;
const TOP_AGENT_SERIES: usize = 10;
const TOP_GROUPED_SERIES: usize = 32;

/// Evaluates whether each same-store `impromptu` agent (`actor` + `agent` node) is currently
/// working (`!offline && !stale && (working_on || active_turn)`).
pub fn live_store_agent_working(store: &Store, now_ms: i64) -> HashMap<String, bool> {
    let mut out = HashMap::new();
    let Ok(nodes) = store.node_query(NodeQuery {
        tags: vec!["actor".to_string(), "agent".to_string()],
        ..Default::default()
    }) else {
        return out;
    };
    let working_srcs: HashSet<String> = store
        .edge_list_by_kind(None, None, Some("working_on"))
        .unwrap_or_default()
        .into_iter()
        .map(|e| e.src)
        .collect();
    for node in nodes {
        let short_id = node.id.strip_prefix("agent:").unwrap_or(&node.id).trim();
        if short_id.is_empty() {
            continue;
        }
        let offline = node.has_tag("offline");
        let heartbeat_ms = node
            .body
            .get("heartbeat_ms")
            .and_then(Value::as_i64)
            .or_else(|| node.body.pointer("/meta/heartbeat_ms").and_then(Value::as_i64))
            .unwrap_or(node.updated_at);
        let stale = heartbeat_ms <= 0 || now_ms.saturating_sub(heartbeat_ms) > STORE_AGENT_STALE_MS;
        let active_turn =
            node.body.pointer("/meta/active_turn").and_then(Value::as_bool) == Some(true);
        let has_working = working_srcs.contains(&node.id);
        let is_working = !offline && !stale && (has_working || active_turn);
        out.insert(short_id.to_string(), is_working);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaWindow {
    W5m,
    W15m,
    W1h,
    W6h,
    W20h,
    W24h,
    WAll,
}

impl QuotaWindow {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("1h") => Ok(Self::W1h),
            Some("5m") => Ok(Self::W5m),
            Some("15m") => Ok(Self::W15m),
            Some("6h") => Ok(Self::W6h),
            Some("20h") => Ok(Self::W20h),
            Some("24h") => Ok(Self::W24h),
            Some("all") => Ok(Self::WAll),
            Some(other) => Err(format!(
                "invalid window '{other}'; expected one of 5m, 15m, 1h, 6h, 20h, 24h, all"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        ["5m", "15m", "1h", "6h", "20h", "24h", "all"][self as usize]
    }

    pub fn duration_ms(self) -> Option<i64> {
        match self {
            Self::W5m => Some(5 * 60_000),
            Self::W15m => Some(15 * 60_000),
            Self::W1h => Some(3_600_000),
            Self::W6h => Some(6 * 3_600_000),
            Self::W20h => Some(20 * 3_600_000),
            Self::W24h => Some(DEFAULT_USAGE_WINDOW_MS),
            Self::WAll => None,
        }
    }

    pub fn fixed_step_ms(self) -> Option<i64> {
        match self {
            Self::W5m | Self::W15m | Self::W1h => Some(60_000),
            Self::W6h => Some(3 * 60_000),
            Self::W20h => Some(10 * 60_000),
            Self::W24h => Some(12 * 60_000),
            Self::WAll => None,
        }
    }
}

pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

pub fn percentile_ms(sorted: &[u64], pct: f64) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((pct / 100.0) * sorted.len() as f64).ceil() as usize;
    Some(sorted[idx.saturating_sub(1).min(sorted.len() - 1)])
}

#[derive(Default)]
struct UsageAccum {
    tokens_in: u64,
    tokens_cached: u64,
    tokens_out: u64,
    tokens_thought: u64,
    requests: u64,
    errors_429: u64,
    latencies_ms: Vec<u64>,
    last_ts_ms: i64,
    last_model: Option<String>,
}

impl UsageAccum {
    fn add_record(&mut self, r: &UsageRecord, model: &str) {
        self.tokens_in = self.tokens_in.saturating_add(u64::try_from(r.tokens_in.max(0)).unwrap_or(0));
        self.tokens_cached = self.tokens_cached.saturating_add(u64::try_from(r.tokens_cached.max(0)).unwrap_or(0));
        self.tokens_out = self.tokens_out.saturating_add(u64::try_from(r.tokens_out.max(0)).unwrap_or(0));
        self.tokens_thought = self.tokens_thought.saturating_add(u64::try_from(r.tokens_thought.max(0)).unwrap_or(0));
        self.requests = self.requests.saturating_add(u64::try_from(r.requests.max(1)).unwrap_or(1));
        self.errors_429 = self.errors_429.saturating_add(u64::try_from(r.errors_429.max(0)).unwrap_or(0));
        if let Some(lat) = r.latency_ms.filter(|&v| v >= 0) {
            self.latencies_ms.push(u64::try_from(lat).unwrap_or(0));
        }
        if r.ts_ms >= self.last_ts_ms {
            self.last_ts_ms = r.ts_ms;
            if !model.is_empty() && model != "unknown" {
                self.last_model = Some(model.to_string());
            }
        }
    }

    fn add_latency_only(&mut self, r: &UsageRecord) {
        if let Some(lat) = r.latency_ms.filter(|&v| v >= 0) {
            self.latencies_ms.push(u64::try_from(lat).unwrap_or(0));
        }
    }

    fn generated_tokens(&self) -> u64 {
        self.tokens_thought.saturating_add(self.tokens_out)
    }

    fn total_tokens(&self) -> u64 {
        self.tokens_in.saturating_add(self.generated_tokens())
    }

    fn non_cached_tokens(&self) -> u64 {
        self.tokens_in.saturating_sub(self.tokens_cached).saturating_add(self.generated_tokens())
    }

    fn into_metrics_value(mut self, window_mins: f64, grand_total: u64) -> Value {
        self.latencies_ms.sort_unstable();
        let uncached = self.tokens_in.saturating_sub(self.tokens_cached);
        let generated = self.generated_tokens();
        let non_cached = uncached.saturating_add(generated);
        let total = self.tokens_in.saturating_add(generated);
        let avg_in = if self.requests > 0 { round2(self.tokens_in as f64 / self.requests as f64) } else { 0.0 };
        let hit = if self.tokens_in > 0 { round4(self.tokens_cached as f64 / self.tokens_in as f64) } else { 0.0 };
        let eff_mins = window_mins.max(1.0);
        let req_pm_raw = self.requests as f64 / eff_mins;
        let share = if grand_total > 0 { round2((total as f64 / grand_total as f64) * 100.0) } else { 0.0 };
        json!({
            "tokens_in": self.tokens_in, "uncached_input_tokens": uncached, "tokens_cached": self.tokens_cached,
            "tokens_out": self.tokens_out, "tokens_thought": self.tokens_thought,
            "non_cached_tokens": non_cached, "generated_tokens": generated, "total_tokens": total,
            "avg_input_per_req": avg_in, "cache_hit_ratio": hit,
            "requests": self.requests, "errors_429": self.errors_429,
            "requests_per_min": round4(req_pm_raw), "requests_per_hr": round2(req_pm_raw * 60.0),
            "tokens_per_min": round2(total as f64 / eff_mins),
            "non_cached_tokens_per_min": round2(non_cached as f64 / eff_mins),
            "generated_tokens_per_min": round2(generated as f64 / eff_mins),
            "share_of_total_tokens_pct": share,
            "latency_p50_ms": percentile_ms(&self.latencies_ms, 50.0),
            "latency_p95_ms": percentile_ms(&self.latencies_ms, 95.0),
            "latency_p99_ms": percentile_ms(&self.latencies_ms, 99.0),
            "last_model": self.last_model,
        })
    }
}

pub struct StoreUsageReport {
    pub summary: Value,
    pub trace_buckets: Vec<Value>,
    pub by_agent_series: Vec<Value>,
    pub grouped_series: Option<Vec<Value>>,
    pub window_ms: i64,
    pub step_ms: i64,
}

pub struct StoreUsageQuery<'a> {
    pub store: &'a Store,
    pub since_ms: i64,
    pub until_ms: Option<i64>,
    pub now_ms: i64,
    pub is_all: bool,
    pub fixed_step_ms: Option<i64>,
    pub endpoint_filter: Option<&'a str>,
    pub bucket_filter: Option<&'a str>,
    pub agent_filter: Option<&'a str>,
    pub model_filter: Option<&'a str>,
    pub slot_filter: Option<&'a str>,
    pub query_filter: Option<&'a str>,
    pub group_by: Option<UsageGroupBy>,
    pub group_focus: Option<&'a str>,
    pub rank_by: Option<&'a str>,
    pub fallback_earliest_ms: Option<i64>,
    pub agent_models: &'a HashMap<String, String>,
    pub model_lookup: &'a ModelMetaLookup,
    pub include_series: bool,
}

pub fn resolved_record_model<'a>(r: &'a UsageRecord, agent_models: &'a HashMap<String, String>) -> &'a str {
    let m = r.model.trim();
    if !m.is_empty() && m != "unknown" {
        return m;
    }
    agent_models.get(&r.agent_id).map(String::as_str).unwrap_or("unknown")
}

pub fn collector_dedup_key(r: &UsageRecord, agent_models: &HashMap<String, String>) -> (i64, String, String) {
    let min_ms = r.ts_ms.div_euclid(60_000) * 60_000;
    let ag = if r.agent_id.is_empty() { "unknown" } else { r.agent_id.as_str() }.to_ascii_lowercase();
    let m = resolved_record_model(r, agent_models);
    let bare = m.split_once(':').map(|(_, b)| b).unwrap_or(m).to_ascii_lowercase();
    (min_ms, ag, bare)
}

#[derive(Clone, Copy)]
enum SeriesPointMode {
    Full,
    Compact,
    CompactWithLatency,
}

fn series_point(
    ts_ms: i64,
    mut acc: UsageAccum,
    step_mins: f64,
    grand_total: u64,
    mode: SeriesPointMode,
) -> Value {
    if acc.requests == 0 && acc.total_tokens() == 0 && acc.latencies_ms.is_empty() {
        return json!({ "ts_ms": ts_ms, "requests": 0 });
    }
    if !matches!(mode, SeriesPointMode::Full) {
        let mut obj = serde_json::Map::new();
        obj.insert("ts_ms".into(), json!(ts_ms));
        obj.insert("requests".into(), json!(acc.requests));
        if acc.tokens_in > 0 { obj.insert("tokens_in".into(), json!(acc.tokens_in)); }
        if acc.tokens_cached > 0 { obj.insert("tokens_cached".into(), json!(acc.tokens_cached)); }
        if acc.tokens_out > 0 { obj.insert("tokens_out".into(), json!(acc.tokens_out)); }
        if acc.tokens_thought > 0 { obj.insert("tokens_thought".into(), json!(acc.tokens_thought)); }
        if acc.errors_429 > 0 { obj.insert("errors_429".into(), json!(acc.errors_429)); }
        if matches!(mode, SeriesPointMode::CompactWithLatency) && !acc.latencies_ms.is_empty() {
            acc.latencies_ms.sort_unstable();
            if let Some(p50) = percentile_ms(&acc.latencies_ms, 50.0) { obj.insert("latency_p50_ms".into(), json!(p50)); }
            if let Some(p95) = percentile_ms(&acc.latencies_ms, 95.0) { obj.insert("latency_p95_ms".into(), json!(p95)); }
            if let Some(p99) = percentile_ms(&acc.latencies_ms, 99.0) { obj.insert("latency_p99_ms".into(), json!(p99)); }
        }
        return Value::Object(obj);
    }
    let mut val = acc.into_metrics_value(step_mins, grand_total);
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ts_ms".into(), json!(ts_ms));
        if obj.get("latency_p50_ms").is_some_and(Value::is_null) { obj.remove("latency_p50_ms"); }
        if obj.get("latency_p95_ms").is_some_and(Value::is_null) { obj.remove("latency_p95_ms"); }
        if obj.get("latency_p99_ms").is_some_and(Value::is_null) { obj.remove("latency_p99_ms"); }
        if obj.get("last_model").is_some_and(Value::is_null) { obj.remove("last_model"); }
    }
    val
}

type RankedAgentRow = (String, u64, u64, u64, u64, Option<String>);

struct SeriesGridArgs<'a> {
    records: &'a [UsageRecord],
    latency_records: &'a [&'a UsageRecord],
    agent_models: &'a HashMap<String, String>,
    model_lookup: &'a ModelMetaLookup,
    ranked_agents: &'a [RankedAgentRow],
    group_by: Option<UsageGroupBy>,
    group_focus: Option<&'a str>,
    rank_by: Option<&'a str>,
    grid_start_ms: i64,
    grid_end_ms: i64,
    step_ms: i64,
    grand_total: u64,
}

struct RankedGroupRow {
    key: String,
    total_tokens: u64,
    non_cached_tokens: u64,
    generated_tokens: u64,
    requests: u64,
    uncached_input_tokens: u64,
    tokens_cached: u64,
    tokens_out: u64,
    tokens_thought: u64,
    latency_p95_ms: u64,
    cache_hit_pct: f64,
    error_429_pct: f64,
}

fn build_series_grid(args: SeriesGridArgs<'_>) -> (Vec<Value>, Vec<Value>, Option<Vec<Value>>) {
    let SeriesGridArgs {
        records,
        latency_records,
        agent_models,
        model_lookup,
        ranked_agents,
        group_by,
        group_focus,
        rank_by,
        grid_start_ms,
        grid_end_ms,
        step_ms,
        grand_total,
    } = args;
    let top_set: HashSet<&str> =
        ranked_agents.iter().take(TOP_AGENT_SERIES).map(|r| r.0.as_str()).collect();
    let mut grid_ts = Vec::new();
    let mut ts = grid_start_ms;
    while ts <= grid_end_ms {
        grid_ts.push(ts);
        ts = ts.saturating_add(step_ms);
    }
    if grid_ts.is_empty() {
        grid_ts.push(grid_end_ms);
    }

    let mut totals_series: BTreeMap<i64, UsageAccum> =
        grid_ts.iter().map(|&t| (t, UsageAccum::default())).collect();
    let mut agent_series: HashMap<String, BTreeMap<i64, UsageAccum>> = HashMap::new();
    let mut group_totals: BTreeMap<String, UsageAccum> = BTreeMap::new();
    let mut group_buckets: HashMap<String, BTreeMap<i64, UsageAccum>> = HashMap::new();
    let custom_group = group_by.filter(|g| !matches!(g, UsageGroupBy::TokenType));

    for r in records {
        let m = resolved_record_model(r, agent_models);
        let ag = if r.agent_id.is_empty() { "unknown" } else { r.agent_id.as_str() };
        let bucket_ts = ((r.ts_ms / step_ms) * step_ms).clamp(grid_start_ms, grid_end_ms);
        totals_series.entry(bucket_ts).or_default().add_record(r, m);
        let ag_key = if top_set.contains(ag) { ag } else { "Others" };
        agent_series.entry(ag_key.to_string()).or_default().entry(bucket_ts).or_default().add_record(r, m);

        if let Some(gb) = custom_group {
            let gkey = record_group_key(r, m, model_lookup, gb);
            group_totals.entry(gkey.clone()).or_default().add_record(r, m);
            group_buckets.entry(gkey).or_default().entry(bucket_ts).or_default().add_record(r, m);
        }
    }
    for r in latency_records {
        let m = resolved_record_model(r, agent_models);
        let ag = if r.agent_id.is_empty() { "unknown" } else { r.agent_id.as_str() };
        let bucket_ts = ((r.ts_ms / step_ms) * step_ms).clamp(grid_start_ms, grid_end_ms);
        totals_series.entry(bucket_ts).or_default().add_latency_only(r);
        let ag_key = if top_set.contains(ag) { ag } else { "Others" };
        agent_series.entry(ag_key.to_string()).or_default().entry(bucket_ts).or_default().add_latency_only(r);
        if let Some(gb) = custom_group {
            let gkey = record_group_key(r, m, model_lookup, gb);
            group_totals.entry(gkey.clone()).or_default().add_latency_only(r);
            group_buckets.entry(gkey).or_default().entry(bucket_ts).or_default().add_latency_only(r);
        }
    }

    let step_mins = (step_ms as f64 / 60_000.0).max(1.0);
    let mut totals_snapshot: BTreeMap<i64, (u64, u64, u64, u64, u64, u64)> = BTreeMap::new();
    let trace_buckets: Vec<Value> = grid_ts
        .iter()
        .map(|t| {
            let acc = totals_series.remove(t).unwrap_or_default();
            let uncached = acc.tokens_in.saturating_sub(acc.tokens_cached);
            totals_snapshot.insert(
                *t,
                (uncached, acc.tokens_cached, acc.tokens_out, acc.tokens_thought, acc.requests, acc.errors_429),
            );
            series_point(*t, acc, step_mins, grand_total, SeriesPointMode::Full)
        })
        .collect();
    let mut build_points = |key: &str| -> Vec<Value> {
        let mut map = agent_series.remove(key).unwrap_or_default();
        grid_ts.iter().map(|&t| {
            series_point(t, map.remove(&t).unwrap_or_default(), step_mins, grand_total, SeriesPointMode::Compact)
        }).collect()
    };
    let mut by_agent_series: Vec<Value> = ranked_agents.iter().take(TOP_AGENT_SERIES)
        .map(|(agent, tot, nc, gen, reqs, last_model)| {
            let share = if grand_total > 0 { round2((*tot as f64 / grand_total as f64) * 100.0) } else { 0.0 };
            json!({
                "agent": agent, "total_tokens": tot, "non_cached_tokens": nc,
                "generated_tokens": gen, "requests": reqs, "share_of_total_tokens_pct": share,
                "last_model": last_model, "is_others": false, "points": build_points(agent),
            })
        }).collect();
    if ranked_agents.len() > TOP_AGENT_SERIES {
        let rest = &ranked_agents[TOP_AGENT_SERIES..];
        let (tot, nc, gen, reqs) = rest.iter().fold((0u64, 0u64, 0u64, 0u64), |a, r| {
            (a.0.saturating_add(r.1), a.1.saturating_add(r.2), a.2.saturating_add(r.3), a.3.saturating_add(r.4))
        });
        let share = if grand_total > 0 { round2((tot as f64 / grand_total as f64) * 100.0) } else { 0.0 };
        by_agent_series.push(json!({
            "agent": "Others", "total_tokens": tot, "non_cached_tokens": nc,
            "generated_tokens": gen, "requests": reqs, "share_of_total_tokens_pct": share,
            "last_model": Value::Null, "is_others": true, "others_count": rest.len(),
            "points": build_points("Others"),
        }));
    }

    let grouped_series = group_by.map(|gb| match gb {
        UsageGroupBy::TokenType => build_token_type_series(&grid_ts, &totals_snapshot, grand_total),
        _ => build_ranked_group_series(
            &grid_ts,
            group_totals,
            group_buckets,
            group_focus,
            rank_by,
            step_mins,
            grand_total,
        ),
    });

    (trace_buckets, by_agent_series, grouped_series)
}

fn build_token_type_series(
    grid_ts: &[i64],
    totals_snapshot: &BTreeMap<i64, (u64, u64, u64, u64, u64, u64)>,
    grand_total: u64,
) -> Vec<Value> {
    let specs = [
        ("uncached_input", "Uncached Input"),
        ("cached_input", "Cached Input"),
        ("output", "Output"),
        ("thought", "Thought"),
    ];
    let mut sum_by_type = [0u64; 4];
    let mut req_total = 0u64;
    for &(uncached, cached, out, thought, reqs, _) in totals_snapshot.values() {
        sum_by_type[0] = sum_by_type[0].saturating_add(uncached);
        sum_by_type[1] = sum_by_type[1].saturating_add(cached);
        sum_by_type[2] = sum_by_type[2].saturating_add(out);
        sum_by_type[3] = sum_by_type[3].saturating_add(thought);
        req_total = req_total.saturating_add(reqs);
    }
    specs
        .iter()
        .enumerate()
        .map(|(idx, (key, label))| {
            let tot = sum_by_type[idx];
            let share = if grand_total > 0 { round2((tot as f64 / grand_total as f64) * 100.0) } else { 0.0 };
            let pts: Vec<Value> = grid_ts
                .iter()
                .map(|t| {
                    let (uncached, cached, out, thought, reqs, e429) =
                        totals_snapshot.get(t).copied().unwrap_or_default();
                    let tok = match idx {
                        0 => uncached,
                        1 => cached,
                        2 => out,
                        _ => thought,
                    };
                    if tok == 0 && reqs == 0 {
                        json!({ "ts_ms": t, "requests": 0, "tokens": 0 })
                    } else {
                        json!({
                            "ts_ms": t,
                            "tokens": tok,
                            "requests": reqs,
                            "errors_429": e429,
                            "tokens_in": if idx <= 1 { tok } else { 0 },
                            "uncached_input_tokens": if idx == 0 { tok } else { 0 },
                            "tokens_cached": if idx == 1 { tok } else { 0 },
                            "tokens_out": if idx == 2 { tok } else { 0 },
                            "tokens_thought": if idx == 3 { tok } else { 0 },
                        })
                    }
                })
                .collect();
            json!({
                "key": key,
                "label": label,
                "tokens": tot,
                "total_tokens": tot,
                "requests": req_total,
                "share_of_total_tokens_pct": share,
                "is_others": false,
                "points": pts,
            })
        })
        .collect()
}

fn build_ranked_group_series(
    grid_ts: &[i64],
    group_totals: BTreeMap<String, UsageAccum>,
    mut group_buckets: HashMap<String, BTreeMap<i64, UsageAccum>>,
    group_focus: Option<&str>,
    rank_by: Option<&str>,
    step_mins: f64,
    grand_total: u64,
) -> Vec<Value> {
    let mut ranked: Vec<RankedGroupRow> = group_totals
        .iter()
        .map(|(k, acc)| {
            let mut lats = acc.latencies_ms.clone();
            lats.sort_unstable();
            let p95 = percentile_ms(&lats, 95.0).unwrap_or(0);
            let cache_hit_pct = if acc.tokens_in > 0 {
                (acc.tokens_cached as f64 / acc.tokens_in as f64) * 100.0
            } else {
                0.0
            };
            let error_429_pct = if acc.requests > 0 {
                (acc.errors_429 as f64 / acc.requests as f64) * 100.0
            } else {
                0.0
            };
            RankedGroupRow {
                key: k.clone(),
                total_tokens: acc.total_tokens(),
                non_cached_tokens: acc.non_cached_tokens(),
                generated_tokens: acc.generated_tokens(),
                requests: acc.requests,
                uncached_input_tokens: acc.tokens_in.saturating_sub(acc.tokens_cached),
                tokens_cached: acc.tokens_cached,
                tokens_out: acc.tokens_out,
                tokens_thought: acc.tokens_thought,
                latency_p95_ms: p95,
                cache_hit_pct,
                error_429_pct,
            }
        })
        .collect();
    let metric_key = rank_by.map(str::trim).unwrap_or("tokens_all");
    ranked.sort_by(|a, b| {
        let primary = match metric_key {
            "requests" | "rpm" | "qps" => b.requests.cmp(&a.requests),
            "tokens_uncached" => b.uncached_input_tokens.cmp(&a.uncached_input_tokens),
            "tokens_cached" => b.tokens_cached.cmp(&a.tokens_cached),
            "tokens_out" => b.tokens_out.cmp(&a.tokens_out),
            "tokens_thought" => b.tokens_thought.cmp(&a.tokens_thought),
            "latency_p95_ms" => b.latency_p95_ms.cmp(&a.latency_p95_ms),
            "cache_hit_pct" => b.cache_hit_pct.total_cmp(&a.cache_hit_pct),
            "error_429_pct" => b.error_429_pct.total_cmp(&a.error_429_pct),
            _ => b.total_tokens.cmp(&a.total_tokens),
        };
        primary
            .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            .then_with(|| b.requests.cmp(&a.requests))
            .then_with(|| a.key.cmp(&b.key))
    });

    let mut selected: Vec<&RankedGroupRow> = ranked.iter().take(TOP_GROUPED_SERIES).collect();
    let mut top_keys: HashSet<String> = selected.iter().map(|r| r.key.clone()).collect();
    if let Some(fk) = group_focus.map(str::trim).filter(|s| !s.is_empty()) {
        if !top_keys.contains(fk) {
            if let Some(focus_row) = ranked.iter().find(|r| r.key == fk) {
                top_keys.insert(focus_row.key.clone());
                selected.push(focus_row);
            }
        }
    }
    let mut others_buckets: BTreeMap<i64, UsageAccum> = BTreeMap::new();
    let rest: Vec<&RankedGroupRow> = ranked.iter().filter(|r| !top_keys.contains(&r.key)).collect();
    if !rest.is_empty() {
        for (k, map) in &group_buckets {
            if !top_keys.contains(k) {
                for (bt, acc) in map {
                    let dst = others_buckets.entry(*bt).or_default();
                    dst.tokens_in = dst.tokens_in.saturating_add(acc.tokens_in);
                    dst.tokens_cached = dst.tokens_cached.saturating_add(acc.tokens_cached);
                    dst.tokens_out = dst.tokens_out.saturating_add(acc.tokens_out);
                    dst.tokens_thought = dst.tokens_thought.saturating_add(acc.tokens_thought);
                    dst.requests = dst.requests.saturating_add(acc.requests);
                    dst.errors_429 = dst.errors_429.saturating_add(acc.errors_429);
                    dst.latencies_ms.extend_from_slice(&acc.latencies_ms);
                }
            }
        }
    }
    let pt_mode = SeriesPointMode::CompactWithLatency;
    let mut out: Vec<Value> = selected
        .iter()
        .map(|r| {
            let mut map = group_buckets.remove(&r.key).unwrap_or_default();
            let pts: Vec<Value> = grid_ts
                .iter()
                .map(|&t| series_point(t, map.remove(&t).unwrap_or_default(), step_mins, grand_total, pt_mode))
                .collect();
            let share = if grand_total > 0 { round2((r.total_tokens as f64 / grand_total as f64) * 100.0) } else { 0.0 };
            json!({
                "key": r.key,
                "label": r.key,
                "total_tokens": r.total_tokens,
                "non_cached_tokens": r.non_cached_tokens,
                "generated_tokens": r.generated_tokens,
                "uncached_input_tokens": r.uncached_input_tokens,
                "tokens_cached": r.tokens_cached,
                "tokens_out": r.tokens_out,
                "tokens_thought": r.tokens_thought,
                "requests": r.requests,
                "share_of_total_tokens_pct": share,
                "is_others": false,
                "points": pts,
            })
        })
        .collect();
    if !rest.is_empty() {
        let (tot, nc, gen, reqs) = rest.iter().fold((0u64, 0u64, 0u64, 0u64), |a, r| {
            (
                a.0.saturating_add(r.total_tokens),
                a.1.saturating_add(r.non_cached_tokens),
                a.2.saturating_add(r.generated_tokens),
                a.3.saturating_add(r.requests),
            )
        });
        let pts: Vec<Value> = grid_ts
            .iter()
            .map(|&t| {
                series_point(t, others_buckets.remove(&t).unwrap_or_default(), step_mins, grand_total, pt_mode)
            })
            .collect();
        let share = if grand_total > 0 { round2((tot as f64 / grand_total as f64) * 100.0) } else { 0.0 };
        out.push(json!({
            "key": "Others",
            "label": "Others",
            "total_tokens": tot,
            "non_cached_tokens": nc,
            "generated_tokens": gen,
            "requests": reqs,
            "share_of_total_tokens_pct": share,
            "is_others": true,
            "others_count": rest.len(),
            "points": pts,
        }));
    }
    out
}

struct StoreAgentStats {
    per_store_agent: BTreeMap<String, UsageAccum>,
    recent: BTreeMap<String, (u64, u64, u64, u64)>,
    grand_total: u64,
}

#[derive(Default)]
struct SlotBreakdownAcc {
    active_agents_now: BTreeSet<String>,
    recent_agents_24h: BTreeSet<String>,
    by_source_24h: BTreeMap<String, UsageAccum>,
    usage_5m: UsageAccum,
    tokens_24h: u64,
}

struct UsageAggMaps {
    totals: UsageAccum,
    per_agent: BTreeMap<String, UsageAccum>,
    per_source: BTreeMap<String, UsageAccum>,
    per_source_24h: BTreeMap<String, UsageAccum>,
    tokens_24h: u64,
    per_model: BTreeMap<String, UsageAccum>,
    per_endpoint: BTreeMap<String, UsageAccum>,
    per_bucket: BTreeMap<String, UsageAccum>,
    per_bucket_1h: BTreeMap<String, UsageAccum>,
    tokens_1h: u64,
    per_slot: BTreeMap<String, UsageAccum>,
    per_slot_meta: BTreeMap<String, SlotBreakdownAcc>,
    active_agents_now: BTreeSet<String>,
    recent_agents_24h: BTreeSet<String>,
    min_usage_ts: Option<i64>,
    has_records: bool,
}

fn is_collector_row(r: &UsageRecord) -> bool {
    r.source == "collector_1m" || r.id.starts_with("collector_1m:")
}

fn filter_usage_records(q: &StoreUsageQuery<'_>, raw_records: Vec<UsageRecord>) -> Vec<UsageRecord> {
    let ep_terms = split_csv_terms(q.endpoint_filter);
    let bk_terms = split_csv_terms(q.bucket_filter);
    let ag_terms = split_csv_terms(q.agent_filter);
    let model_terms = split_csv_terms(q.model_filter);
    let slot_terms = split_csv_terms(q.slot_filter);
    let query_ast = q.query_filter.and_then(parse_q_ast);

    raw_records
        .into_iter()
        .filter(|r| {
            let m = resolved_record_model(r, q.agent_models);
            let ep = record_endpoint(r);
            let bk = record_bucket(r, m, q.model_lookup);
            let slot = record_slot(m, q.model_lookup);
            let ag = if r.agent_id.is_empty() { "unknown" } else { r.agent_id.as_str() };
            (ep_terms.is_empty() || ep_terms.iter().any(|w| ep.eq_ignore_ascii_case(w)))
                && (bk_terms.is_empty() || bk_terms.iter().any(|w| eq_or_bucket_match(bk, w)))
                && (ag_terms.is_empty() || ag_terms.iter().any(|w| ag.eq_ignore_ascii_case(w)))
                && (model_terms.is_empty()
                    || model_terms.iter().any(|w| model_filter_matches(m, w)))
                && (slot_terms.is_empty() || slot_terms.iter().any(|w| slot.eq_ignore_ascii_case(w)))
                && query_ast.as_ref().is_none_or(|ast| eval_q_ast(ast, r, m, q.model_lookup))
        })
        .collect()
}

fn compute_store_agent_stats(
    filtered_records: &[UsageRecord],
    agent_models: &HashMap<String, String>,
    end_ms: i64,
) -> StoreAgentStats {
    let since_15m = end_ms.saturating_sub(RECENT_AGENT_RATE_WINDOW_MS);
    let since_1h = end_ms.saturating_sub(RECENT_AGENT_1H_WINDOW_MS);
    let mut per_store_agent: BTreeMap<String, UsageAccum> = BTreeMap::new();
    let mut recent: BTreeMap<String, (u64, u64, u64, u64)> = BTreeMap::new();
    let mut grand_total: u64 = 0;
    for r in filtered_records {
        if is_collector_row(r) {
            continue;
        }
        let m = resolved_record_model(r, agent_models);
        let ag = if r.agent_id.is_empty() { "unknown".to_string() } else { r.agent_id.clone() };
        per_store_agent.entry(ag.clone()).or_default().add_record(r, m);
        let req = u64::try_from(r.requests.max(1)).unwrap_or(1);
        let tok = u64::try_from(r.tokens_in.max(0))
            .unwrap_or(0)
            .saturating_add(u64::try_from(r.tokens_out.max(0)).unwrap_or(0))
            .saturating_add(u64::try_from(r.tokens_thought.max(0)).unwrap_or(0));
        grand_total = grand_total.saturating_add(tok);
        let rec = recent.entry(ag).or_default();
        if r.ts_ms >= since_15m && r.ts_ms <= end_ms {
            rec.0 = rec.0.saturating_add(req);
            rec.1 = rec.1.saturating_add(tok);
        }
        if r.ts_ms >= since_1h && r.ts_ms <= end_ms {
            rec.2 = rec.2.saturating_add(req);
            rec.3 = rec.3.saturating_add(tok);
        }
    }
    StoreAgentStats { per_store_agent, recent, grand_total }
}

fn dedup_collector_records(
    filtered_records: Vec<UsageRecord>,
    agent_models: &HashMap<String, String>,
) -> (Vec<UsageRecord>, Vec<UsageRecord>) {
    let mut covered_collector_buckets: HashSet<(i64, String, String)> = HashSet::new();
    let mut unknown_agent_collector_models: HashSet<(i64, String)> = HashSet::new();
    for r in filtered_records.iter().filter(|r| is_collector_row(r)) {
        let key = collector_dedup_key(r, agent_models);
        if key.1 == "unknown" {
            unknown_agent_collector_models.insert((key.0, key.2.clone()));
        }
        covered_collector_buckets.insert(key);
    }
    let mut records: Vec<UsageRecord> = Vec::with_capacity(filtered_records.len());
    let mut superseded_live: Vec<UsageRecord> = Vec::new();
    for r in filtered_records {
        let key = collector_dedup_key(&r, agent_models);
        if !is_collector_row(&r)
            && (covered_collector_buckets.contains(&key)
                || unknown_agent_collector_models.contains(&(key.0, key.2)))
        {
            if r.latency_ms.is_some() {
                superseded_live.push(r);
            }
        } else {
            records.push(r);
        }
    }
    (records, superseded_live)
}

fn agent_active_in_window(
    r: &UsageRecord,
    src: &str,
    active_since_ms: i64,
    end_ms: i64,
    store_working: &HashMap<String, bool>,
) -> bool {
    let ts_upper = end_ms.saturating_add(60_000);
    if r.ts_ms > ts_upper {
        return false;
    }
    let in_5m = if is_collector_row(r) {
        r.ts_ms.saturating_add(COLLECTOR_BUCKET_OVERLAP_MS) >= active_since_ms
    } else {
        r.ts_ms >= active_since_ms
    };
    if !in_5m {
        return false;
    }
    let ag = r.agent_id.trim();
    if ag.is_empty() || ag == "unknown" {
        return false;
    }
    if src == "impromptu" && store_working.get(ag) == Some(&false) {
        return false;
    }
    true
}

fn accumulate_usage_maps(
    records: &[UsageRecord],
    latency_refs: &[&UsageRecord],
    agent_models: &HashMap<String, String>,
    model_lookup: &ModelMetaLookup,
    end_ms: i64,
    store_working: &HashMap<String, bool>,
) -> UsageAggMaps {
    let active_since_ms = end_ms.saturating_sub(ACTIVE_AGENT_WINDOW_MS);
    let recent_1h_since_ms = end_ms.saturating_sub(RECENT_AGENT_1H_WINDOW_MS);
    let recent_24h_since_ms = end_ms.saturating_sub(DEFAULT_USAGE_WINDOW_MS);
    let ts_upper = end_ms.saturating_add(60_000);
    let mut agg = UsageAggMaps {
        totals: UsageAccum::default(),
        per_agent: BTreeMap::new(),
        per_source: BTreeMap::new(),
        per_source_24h: BTreeMap::new(),
        tokens_24h: 0,
        per_model: BTreeMap::new(),
        per_endpoint: BTreeMap::new(),
        per_bucket: BTreeMap::new(),
        per_bucket_1h: BTreeMap::new(),
        tokens_1h: 0,
        per_slot: BTreeMap::new(),
        per_slot_meta: BTreeMap::new(),
        active_agents_now: BTreeSet::new(),
        recent_agents_24h: BTreeSet::new(),
        min_usage_ts: None,
        has_records: !records.is_empty(),
    };
    for r in records {
        agg.min_usage_ts = Some(agg.min_usage_ts.map_or(r.ts_ms, |m| m.min(r.ts_ms)));
        let m = resolved_record_model(r, agent_models);
        let ag_trim = r.agent_id.trim();
        let ag = if ag_trim.is_empty() { "unknown".to_string() } else { ag_trim.to_string() };
        let src = canonical_usage_source(r);
        let ep = record_endpoint(r).to_string();
        let bk = record_bucket(r, m, model_lookup).to_string();
        let slot = record_slot(m, model_lookup).to_string();
        agg.totals.add_record(r, m);
        agg.per_agent.entry(ag).or_default().add_record(r, m);
        agg.per_source.entry(src.clone()).or_default().add_record(r, m);
        agg.per_model.entry(m.to_string()).or_default().add_record(r, m);
        agg.per_endpoint.entry(ep).or_default().add_record(r, m);
        agg.per_bucket.entry(bk.clone()).or_default().add_record(r, m);
        if r.ts_ms >= recent_1h_since_ms && r.ts_ms <= ts_upper {
            let b1 = agg.per_bucket_1h.entry(bk).or_default();
            let before = b1.total_tokens();
            b1.add_record(r, m);
            agg.tokens_1h = agg.tokens_1h.saturating_add(b1.total_tokens().saturating_sub(before));
        }
        agg.per_slot.entry(slot.clone()).or_default().add_record(r, m);

        let in_24h = r.ts_ms >= recent_24h_since_ms && r.ts_ms <= ts_upper;
        let in_5m = r.ts_ms >= active_since_ms && r.ts_ms <= ts_upper;
        let smeta = agg.per_slot_meta.entry(slot).or_default();
        if in_5m {
            smeta.usage_5m.add_record(r, m);
        }
        if in_24h {
            let mut rec_tok = UsageAccum::default();
            rec_tok.add_record(r, m);
            let tok = rec_tok.total_tokens();
            agg.per_source_24h.entry(src.clone()).or_default().add_record(r, m);
            agg.tokens_24h = agg.tokens_24h.saturating_add(tok);
            smeta.by_source_24h.entry(src.clone()).or_default().add_record(r, m);
            smeta.tokens_24h = smeta.tokens_24h.saturating_add(tok);
        }
        if !ag_trim.is_empty() && ag_trim != "unknown" {
            if in_24h {
                agg.recent_agents_24h.insert(ag_trim.to_string());
                smeta.recent_agents_24h.insert(ag_trim.to_string());
            }
            if agent_active_in_window(r, &src, active_since_ms, end_ms, store_working) {
                agg.active_agents_now.insert(ag_trim.to_string());
                smeta.active_agents_now.insert(ag_trim.to_string());
            }
        }
    }
    for r in latency_refs {
        let m = resolved_record_model(r, agent_models);
        let ag = if r.agent_id.is_empty() { "unknown".to_string() } else { r.agent_id.clone() };
        let src = canonical_usage_source(r);
        let ep = record_endpoint(r).to_string();
        let bk = record_bucket(r, m, model_lookup).to_string();
        let slot = record_slot(m, model_lookup).to_string();
        agg.totals.add_latency_only(r);
        agg.per_agent.entry(ag).or_default().add_latency_only(r);
        agg.per_source.entry(src.clone()).or_default().add_latency_only(r);
        agg.per_model.entry(m.to_string()).or_default().add_latency_only(r);
        agg.per_endpoint.entry(ep).or_default().add_latency_only(r);
        agg.per_bucket.entry(bk).or_default().add_latency_only(r);
        agg.per_slot.entry(slot.clone()).or_default().add_latency_only(r);
        let in_24h = r.ts_ms >= recent_24h_since_ms && r.ts_ms <= ts_upper;
        if in_24h {
            if let Some(s_acc) = agg.per_source_24h.get_mut(&src) {
                s_acc.add_latency_only(r);
            }
            if let Some(smeta) = agg.per_slot_meta.get_mut(&slot) {
                if let Some(s_acc) = smeta.by_source_24h.get_mut(&src) {
                    s_acc.add_latency_only(r);
                }
            }
        }
    }
    agg
}

fn assemble_usage_summary(
    since_ms: i64,
    end_ms: i64,
    eff_mins: f64,
    grand_total: u64,
    mut agg: UsageAggMaps,
    store_agents: StoreAgentStats,
) -> Value {
    let active_window_covered = since_ms <= end_ms.saturating_sub(ACTIVE_AGENT_WINDOW_MS);
    let covers_1h = since_ms <= end_ms.saturating_sub(RECENT_AGENT_1H_WINDOW_MS);
    let covers_24h = since_ms <= end_ms.saturating_sub(DEFAULT_USAGE_WINDOW_MS);
    let has_records = agg.has_records;
    let tokens_1h = agg.tokens_1h;
    let per_bucket_1h_map: BTreeMap<String, Value> = std::mem::take(&mut agg.per_bucket_1h)
        .into_iter()
        .map(|(k, acc)| (k, acc.into_metrics_value(60.0, tokens_1h)))
        .collect();
    let tokens_24h = agg.tokens_24h;
    let per_source_24h_map: BTreeMap<String, Value> = std::mem::take(&mut agg.per_source_24h)
        .into_iter()
        .map(|(k, acc)| (k, acc.into_metrics_value(1440.0, tokens_24h)))
        .collect();
    let by_token_type = json!({
        "uncached_input": agg.totals.tokens_in.saturating_sub(agg.totals.tokens_cached),
        "cached_input": agg.totals.tokens_cached,
        "output": agg.totals.tokens_out,
        "thought": agg.totals.tokens_thought,
    });
    let mut summary = agg.totals.into_metrics_value(eff_mins, grand_total);
    let to_map = |m: BTreeMap<String, UsageAccum>| -> BTreeMap<String, Value> {
        m.into_iter().map(|(k, acc)| (k, acc.into_metrics_value(eff_mins, grand_total))).collect()
    };
    let mut per_slot_map = to_map(std::mem::take(&mut agg.per_slot));
    for (slot_id, slot_val) in &mut per_slot_map {
        let Some(slot_obj) = slot_val.as_object_mut() else {
            continue;
        };
        let smeta = agg.per_slot_meta.remove(slot_id).unwrap_or_default();
        let slot_total_24h = smeta.tokens_24h;
        let by_source_map: BTreeMap<String, Value> = smeta
            .by_source_24h
            .into_iter()
            .map(|(src, acc)| (src, acc.into_metrics_value(1440.0, slot_total_24h)))
            .collect();
        slot_obj.insert(
            "active_agents_now".into(),
            json!(smeta.active_agents_now.into_iter().collect::<Vec<_>>()),
        );
        slot_obj.insert(
            "recent_agents_24h".into(),
            json!(smeta.recent_agents_24h.into_iter().collect::<Vec<_>>()),
        );
        if active_window_covered {
            let slot_total_5m = smeta.usage_5m.total_tokens();
            slot_obj.insert("mine_5m".into(), smeta.usage_5m.into_metrics_value(5.0, slot_total_5m));
        }
        slot_obj.insert("by_source".into(), json!(by_source_map));
        slot_obj.insert("active_window_covered".into(), json!(active_window_covered));
        slot_obj.insert("covers_24h".into(), json!(covers_24h));
    }
    let per_store_agent_map: BTreeMap<String, Value> = store_agents
        .per_store_agent
        .into_iter()
        .map(|(k, acc)| {
            let last_ts_ms = (acc.last_ts_ms > 0).then_some(acc.last_ts_ms);
            let (r15, t15, r1h, t1h) = store_agents.recent.get(&k).copied().unwrap_or_default();
            let mut v = acc.into_metrics_value(eff_mins, store_agents.grand_total);
            if let Some(m) = v.as_object_mut() {
                m.insert("last_ts_ms".into(), json!(last_ts_ms));
                m.insert("requests_15m".into(), json!(r15));
                m.insert("tokens_15m".into(), json!(t15));
                m.insert("tokens_per_min_15m".into(), json!(round2(t15 as f64 / 15.0)));
                m.insert("requests_1h".into(), json!(r1h));
                m.insert("tokens_1h".into(), json!(t1h));
            }
            (k, v)
        })
        .collect();
    if let Some(obj) = summary.as_object_mut() {
        obj.insert("since_ms".into(), json!(since_ms));
        obj.insert("now_ms".into(), json!(end_ms));
        obj.insert("effective_window_mins".into(), json!(round2(eff_mins)));
        obj.insert("active_window_covered".into(), json!(active_window_covered));
        obj.insert("covers_1h".into(), json!(covers_1h));
        obj.insert("covers_24h".into(), json!(covers_24h));
        obj.insert("has_records".into(), json!(has_records));
        obj.insert(
            "active_agents_now".into(),
            json!(agg.active_agents_now.into_iter().collect::<Vec<_>>()),
        );
        obj.insert(
            "recent_agents_24h".into(),
            json!(agg.recent_agents_24h.into_iter().collect::<Vec<_>>()),
        );
        obj.insert("by_token_type".into(), by_token_type);
        obj.insert("per_agent".into(), json!(to_map(agg.per_agent)));
        obj.insert("per_source".into(), json!(to_map(agg.per_source)));
        obj.insert("per_source_24h".into(), json!(per_source_24h_map));
        obj.insert("per_store_agent".into(), json!(per_store_agent_map));
        obj.insert("per_model".into(), json!(to_map(agg.per_model)));
        obj.insert("per_endpoint".into(), json!(to_map(agg.per_endpoint)));
        obj.insert("per_bucket".into(), json!(to_map(agg.per_bucket)));
        obj.insert("per_bucket_1h".into(), json!(per_bucket_1h_map));
        obj.insert("per_slot".into(), json!(per_slot_map));
    }
    summary
}

fn record_overlapping_active_agents(
    agg: &mut UsageAggMaps,
    overlap_collector: &[UsageRecord],
    agent_models: &HashMap<String, String>,
    model_lookup: &ModelMetaLookup,
    end_ms: i64,
    store_working: &HashMap<String, bool>,
) {
    if overlap_collector.is_empty() {
        return;
    }
    let active_since_ms = end_ms.saturating_sub(ACTIVE_AGENT_WINDOW_MS);
    let recent_24h_since_ms = end_ms.saturating_sub(DEFAULT_USAGE_WINDOW_MS);
    let ts_upper = end_ms.saturating_add(60_000);
    for r in overlap_collector {
        let src = canonical_usage_source(r);
        if !agent_active_in_window(r, &src, active_since_ms, end_ms, store_working) {
            continue;
        }
        let ag_trim = r.agent_id.trim();
        let m = resolved_record_model(r, agent_models);
        let slot = record_slot(m, model_lookup).to_string();
        agg.has_records = true;
        agg.active_agents_now.insert(ag_trim.to_string());
        // Ensure `assemble_usage_summary` emits `per_slot[slot].active_agents_now`
        // even when the slot has zero rows with `ts_ms >= since_ms`.
        agg.per_slot.entry(slot.clone()).or_default();
        let smeta = agg.per_slot_meta.entry(slot).or_default();
        smeta.active_agents_now.insert(ag_trim.to_string());
        if r.ts_ms >= recent_24h_since_ms && r.ts_ms <= ts_upper {
            agg.recent_agents_24h.insert(ag_trim.to_string());
            smeta.recent_agents_24h.insert(ag_trim.to_string());
        }
    }
}

pub fn summarize_store_usage(q: StoreUsageQuery<'_>) -> Result<StoreUsageReport, String> {
    let end_ms = q.until_ms.unwrap_or(q.now_ms);
    let active_since_ms = end_ms.saturating_sub(ACTIVE_AGENT_WINDOW_MS);
    // Widen the read bound only when the query covers the 5m active window so a
    // `collector_1m` bucket straddling `active_since_ms` stays visible to
    // `agent_active_in_window` (matching 1h/24h) without leaking pre-window rows
    // into window totals, `mine_5m`, or series buckets.
    let query_since_ms = if q.since_ms <= active_since_ms {
        q.since_ms.min(active_since_ms.saturating_sub(COLLECTOR_BUCKET_OVERLAP_MS)).max(0)
    } else {
        q.since_ms
    };
    let raw_records = query_usage_window(
        q.store,
        &UsageQuery {
            since_ms: query_since_ms,
            until_ms: q.until_ms,
            endpoint: None,
            bucket_key: None,
            agent_id: None,
            model: None,
            limit: None,
        },
    )?;

    let mut in_window_raw = Vec::with_capacity(raw_records.len());
    let mut overlap_collector_raw = Vec::new();
    for r in raw_records {
        if r.ts_ms >= q.since_ms {
            in_window_raw.push(r);
        } else if is_collector_row(&r)
            && r.ts_ms.saturating_add(COLLECTOR_BUCKET_OVERLAP_MS) >= active_since_ms
        {
            overlap_collector_raw.push(r);
        }
    }
    let filtered_records = filter_usage_records(&q, in_window_raw);
    let overlap_collector = if overlap_collector_raw.is_empty() {
        Vec::new()
    } else {
        filter_usage_records(&q, overlap_collector_raw)
    };
    let store_working = if q.until_ms.is_none() {
        live_store_agent_working(q.store, end_ms)
    } else {
        HashMap::new()
    };
    let store_agents = compute_store_agent_stats(&filtered_records, q.agent_models, end_ms);
    let (records, superseded_live) = dedup_collector_records(filtered_records, q.agent_models);
    let latency_refs: Vec<&UsageRecord> = superseded_live.iter().collect();
    let mut agg = accumulate_usage_maps(
        &records,
        &latency_refs,
        q.agent_models,
        q.model_lookup,
        end_ms,
        &store_working,
    );
    record_overlapping_active_agents(
        &mut agg,
        &overlap_collector,
        q.agent_models,
        q.model_lookup,
        end_ms,
        &store_working,
    );

    let earliest_ts = agg.min_usage_ts.or(q.fallback_earliest_ms).unwrap_or(end_ms - 60_000);
    let span_ms = (end_ms - earliest_ts).max(60_000);
    let step_ms = q.fixed_step_ms.unwrap_or_else(|| (span_ms / 100).max(60_000));
    let window_ms =
        if q.is_all && q.until_ms.is_none() { span_ms } else { (end_ms - q.since_ms).max(60_000) };
    let eff_mins = (window_ms as f64 / 60_000.0).max(1.0);
    let grand_total = agg.totals.total_tokens();

    let mut ranked_agents: Vec<RankedAgentRow> = agg
        .per_agent
        .iter()
        .map(|(k, a)| {
            (
                k.clone(),
                a.total_tokens(),
                a.non_cached_tokens(),
                a.generated_tokens(),
                a.requests,
                a.last_model.clone(),
            )
        })
        .collect();
    ranked_agents.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.4.cmp(&a.4)).then_with(|| a.0.cmp(&b.0)));

    let summary = assemble_usage_summary(q.since_ms, end_ms, eff_mins, grand_total, agg, store_agents);
    let (trace_buckets, by_agent_series, grouped_series) = if q.include_series {
        let max_sample_ts = records.iter().map(|r| r.ts_ms).max().unwrap_or(end_ms).max(end_ms);
        let raw_start = if q.is_all && q.until_ms.is_none() { earliest_ts } else { q.since_ms };
        let grid_start = (raw_start / step_ms) * step_ms;
        let grid_end = (max_sample_ts / step_ms) * step_ms;
        build_series_grid(SeriesGridArgs {
            records: &records,
            latency_records: &latency_refs,
            agent_models: q.agent_models,
            model_lookup: q.model_lookup,
            ranked_agents: &ranked_agents,
            group_by: q.group_by,
            group_focus: q.group_focus,
            rank_by: q.rank_by,
            grid_start_ms: grid_start,
            grid_end_ms: grid_end,
            step_ms,
            grand_total,
        })
    } else {
        (Vec::new(), Vec::new(), None)
    };
    Ok(StoreUsageReport { summary, trace_buckets, by_agent_series, grouped_series, window_ms, step_ms })
}

pub fn agent_effective_model(agent: &Value) -> Option<String> {
    agent
        .get("meta")
        .and_then(|m| m.get("runtime_model"))
        .and_then(Value::as_str)
        .or_else(|| agent.get("spec").and_then(|s| s.get("model")).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn agent_model_map(agents: &[Value]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for a in agents {
        if let (Some(id), Some(model)) =
            (a.get("id").and_then(Value::as_str), agent_effective_model(a))
        {
            out.insert(id.to_string(), model);
        }
    }
    out
}
