//! Non-native telemetry runtime (`Console`, `Telemetry`, `JsonlOutput`), typed [`usage`] tracking,
//! `stats()` summary, and `impromptu-telemetry` NDJSON plugin runner.

pub mod contract;
pub mod events;
pub mod ingest;
mod local_io;
mod observatory_rpc;
pub mod observatory_visibility;
pub mod provider_quota;
pub mod query;
pub mod quota_burn;
pub mod quota_types;
pub mod rollups;
pub mod rollups_store;
pub mod usage;
pub mod usage_cursors;
pub mod usage_events_store;
pub mod views;

use chrono::Utc;
use contract::{
    declared_callbacks, declared_tables, parse_null_default, IngestQuotaParams, IngestQuotaResult,
    IngestUsageParams, IngestUsageResult, QuotaProfilesParams, QuotaProfilesResult,
    QuotaSnapshotsParams, QuotaSnapshotsResult, TelemetryIoStdoutPayload, TelemetryJsonlEvent,
    TelemetryPluginConfig, CONFIG_SECTION, EVENT_APP_SHUTDOWN, EVENT_APP_START, EVENT_IO_STDOUT,
    EVENT_MODEL_ADVISOR_COMPLETED, EVENT_MODEL_CHUNK, EVENT_MODEL_ERROR,
    EVENT_MODEL_JUDGE_COMPLETED, EVENT_MODEL_THOUGHT, EVENT_STEP_DONE, EVENT_TOOL_DONE,
    EVENT_TURN_DENIED, EVENT_TURN_DONE, EVENT_TURN_START, METHOD_TELEMETRY_INGEST_QUOTA,
    METHOD_TELEMETRY_INGEST_USAGE, METHOD_TELEMETRY_QUOTA_PROFILES,
    METHOD_TELEMETRY_QUOTA_SNAPSHOTS, PLUGIN_NAME, PLUGIN_VERSION, TABLE_MODELS,
};
pub use events::{
    canonical_quota_bucket_key, derive_guardrail_share, harness_transcript_event_id,
    headline_pressure_across_profiles, live_turn_event_id, provider_sync_event_id,
    split_quota_bucket_key, AttributedUsageEvent, BillingScope, CallOutcome, CapabilityValue,
    ConstraintPressure, ContextTier, CostAccounting, DerivationKind, GuardrailAxis,
    GuardrailAxisKind, GuardrailCompleteness, ModalityTokens, ModelTargetRef,
    ObservationProvenance, OverflowPolicy, PoolHealthSignals, QuotaConstraint, QuotaPoolKind,
    QuotaProfile, QuotaScope, QuotaSnapshot, RateAxisLimit, RateLimitSource, SharingScope,
    SourceKind, TokenUsage, UnavailableReason, UnmeteredReason, UsageAttribution, UsageEvent,
    WeightedUnits,
};
pub use observatory_visibility::{extract_attribution_from_json, ObservatoryVisibility};
pub use provider_quota::{
    anthropic_itpm_charged_tokens, classify_anthropic_context_tier, classify_openai_context_tier,
    compute_anthropic_cost, extract_openai_response_meta, parse_anthropic_ratelimit_headers,
    parse_duration_ms, parse_gemini_quota_response, parse_gemini_usage_metadata,
    parse_local_prometheus_metrics, parse_ollama_completion_metrics, parse_ollama_ps_json,
    parse_openai_ratelimit_headers, parse_provider_quota_observation, parse_ratelimit_reset_ms,
    parse_retry_after_ms, parse_sglang_prometheus_metrics, parse_vllm_prometheus_metrics,
    unreachable_local_engine_profile, AnthropicPricingRates, OllamaCompletionMetrics,
    ANTHROPIC_LONG_CONTEXT_TOKENS, API_HEADER_STALE_AFTER_MS, GEMINI_LONG_CONTEXT_TOKENS,
    LOCAL_ENGINE_STALE_AFTER_MS, OPENAI_DEFAULT_LONG_CONTEXT_TOKENS,
};
pub use quota_burn::{
    apply_reset_epoch_burn, compute_eta_to_exhaust_ms, compute_reset_epoch_burn,
    hydrate_profile_burn_from_store, overlay_local_mine_from_rollups,
    overlay_local_mine_from_rollups_with_visibility, snapshots_from_profile,
    ConstraintBurnEstimate, GuardrailHealth, GuardrailSeriesPoint, QuotaDialSignal, QuotaMetric5m,
    QuotaProfileMeta, QuotaSourceLink, SlotWindowSummary, MAX_ETA_EXHAUST_MS, MAX_QUOTA_SNAPSHOTS_PER_CONSTRAINT, MAX_QUOTA_SNAPSHOT_QUERY_LIMIT,
    QUOTA_BURN_MIN_SPAN_MS, QUOTA_BURN_WINDOW_LABEL, QUOTA_BURN_WINDOW_MS, QUOTA_DIAL_DEFAULT_MODE,
    QUOTA_RESET_CYCLE_TOLERANCE_MS, QUOTA_RESET_JUMP_FRACTION, QUOTA_SNAPSHOT_RETENTION_MS,
    TRAILING_5M_WINDOW_MS,
};
pub use impromptu_core::agent::TokenJob;
use crate::local_io::{env_or_process, resolve_path, state_dir, try_load_config_section};
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{
    EmitMsg, EventEnvelope, EventHandleResult, EventParams, PluginBuilder, PluginPeerSlot,
    METHOD_EVENT_OBSERVE,
};
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    is_memory_target, is_remote_store_target, resolve_store_sidecar_path_with, PluginStoreHost,
    RowData, SqlVal, StoreBackend, StoreBackendExt, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
pub use usage::{
    reply_usage, set_reply_usage, usage_from_map, usage_from_value, write_usage_meta, CostSnapshot,
    CostSource, Usage, UsageAccumulator,
};
pub use usage_cursors::{
    cursor_key, cursor_matches_file_stat, cursor_matches_stat, cursor_overlaps_minutes,
    ensure_usage_cursor_table, file_stat, file_stat_full, load_usage_cursors,
    migrate_legacy_usage_cursors_from_primary, safe_tail_seek_offset, FileStat, UsageSourceCursor,
};
pub use usage_events_store::{
    agent_model_from_row, build_live_usage_event, build_live_usage_event_attributed,
    delete_quota_profile, drop_legacy_quota_tables, ensure_usage_events_tables,
    ensure_usage_events_tables as ensure_telemetry_tables, get_quota_profile, ingest_quota,
    ingest_usage, ingest_usage_attributed, migrate_legacy_usage_to_events, prune_quota_snapshots,
    prune_usage_events, query_live_turn_dedup_keys, query_quota_profiles,
    query_quota_profiles_with_burn, query_quota_snapshots, query_quota_snapshots_filtered,
    query_usage_events, query_usage_events_filtered, query_usage_events_filtered_attributed,
    read_str_step, scan_usage_events_filtered, telemetry_store, IngestQuotaStats, IngestUsageStats,
    LiveEventContext, QuotaProfileRecord, QuotaSnapshotRecord, TelemetryStore, UsageEventQuery,
    UsageEventRecord, MAX_USAGE_QUERY_LIMIT,
};
pub use impromptu_core::agent::models_wire::TELEMETRY_DB_FILENAME;

/// Embedded `packages/telemetry/plugin.toml` manifest for in-process `BuiltinEntry` registration.
pub const TELEMETRY_PLUGIN_TOML: &str = include_str!("../plugin.toml");

/// Resolves the sibling `telemetry.db` path adjacent to a local Store file path,
/// or a credential-free hashed sidecar path under the state directory for remote
/// store URIs.
pub fn telemetry_db_path_for_store(store_path: &Path) -> PathBuf {
    resolve_store_sidecar_path_with(store_path, TELEMETRY_DB_FILENAME, || {
        std::env::var("IMP_STATE_DIR")
            .ok()
            .and_then(|v| opt_trimmed(Some(&v)))
            .map(PathBuf::from)
            .unwrap_or_else(state_dir)
    })
}

/// Returns the distinct on-disk sibling `telemetry.db` path when `store` is a
/// local file-backed primary store (returning `None` for remote URIs, in-memory
/// targets, distributed single-namespace backends, and `telemetry.db` itself).
pub fn local_telemetry_sibling_path(store: &dyn StoreBackend) -> Option<PathBuf> {
    if store.is_distributed() {
        return None;
    }
    let p = store.path()?;
    let raw = p.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || is_remote_store_target(trimmed)
        || is_memory_target(trimmed)
        || (trimmed.starts_with("file:") && trimmed.contains("mode=memory"))
        || p.file_name().and_then(|n| n.to_str()) == Some(TELEMETRY_DB_FILENAME)
    {
        return None;
    }
    let tpath = telemetry_db_path_for_store(p);
    (tpath != p).then_some(tpath)
}

pub use query::{ModelMetaLookup, UsageGroupBy};
pub use quota_types::{
    compute_errors_429_cap, slot_windows_serde, BudgetRule, BudgetUnit, ContextSummary,
    CostSummary, LatencyStats, QuotaLedger, QuotaUsageResponse, QuotaWindow, RequestSummary,
    ResetKind, RollingBudget, SummaryReport, TokenSummary, UsageRow, DEFAULT_USAGE_WINDOW_MS,
};
pub use rollups::{
    build_slot_and_endpoint_rollups, build_slot_and_endpoint_rollups_with_profiles,
    project_quota_profile_rollups, RollupBundle, COARSE_QUOTA_STALE_AFTER_MS,
    DEFAULT_QUOTA_STALE_AFTER_MS,
};
pub use rollups_store::{
    build_attributed_rollup_commit_ops, build_rollup_commit_ops, ensure_usage_rollup_tables,
    hist_bin_index, hist_merge, hist_percentile_u64, latency_stats_from_hist, prune_usage_rollups,
    query_rollup_tier_rows, query_rollup_tier_rows_versioned, rebuild_usage_rollups_from_events,
    rollup_backfill_pending_frontier, rollup_backfill_step, rollup_backfill_step_paced,
    RollupBackfillStep, RollupTier, UsageRollup1dRecord, UsageRollup1hRecord, UsageRollup1mRecord,
    UsageRollupRow, CONTEXT_IN_HIST_EDGES, HIST_BINS, LATENCY_HIST_EDGES, ROLLUP_1H_RETENTION_MS,
    ROLLUP_1M_RETENTION_MS,
};
pub use usage_events_store::USAGE_EVENT_RETENTION_MS;
pub use views::{
    agent_effective_model, agent_model_map, live_store_agent_working, query_usage_events_by_filter,
    query_usage_series, query_usage_summary, UsageEventsFilter, UsageQuery, UsageReport,
};

#[derive(Debug, Default)]
pub struct Console {
    pub prefix: String,
    pub verbose: bool,
    thought: String,
}

impl Console {
    pub fn new(prefix: impl Into<String>, verbose: bool) -> Self {
        Self { prefix: prefix.into(), verbose, thought: String::new() }
    }

    pub fn format_event(&mut self, kind: &str, turn: u64, p: &Value) -> Vec<(String, bool)> {
        let clip = |s: &str| {
            redact_secrets(s).trim().replace('\n', " ").chars().take(160).collect::<String>()
        };
        let mut out = Vec::new();
        match kind {
            EVENT_MODEL_THOUGHT => {
                if let Some(s) = p["text"].as_str() {
                    self.thought.push_str(s);
                }
            }
            EVENT_MODEL_CHUNK if self.verbose => {
                if let Some(s) = p["text"].as_str().filter(|s| !s.is_empty()) {
                    out.push((redact_secrets(s), false));
                }
            }
            EVENT_STEP_DONE | EVENT_TURN_DONE => {
                if !self.thought.trim().is_empty() {
                    let s = p["step"].as_u64().unwrap_or(0);
                    let taken = std::mem::take(&mut self.thought);
                    out.push((
                        format!("[{}] #{turn}.{s} thought: {}", self.prefix, clip(&taken)),
                        true,
                    ));
                }
                if let (true, Some(ft)) =
                    (kind == EVENT_TURN_DONE, p["final_text"].as_str().filter(|s| !s.is_empty()))
                {
                    let red = redact_secrets(ft);
                    out.push((
                        format!(
                            "[{}] #{turn}: {}",
                            self.prefix,
                            clip(red.lines().next().unwrap_or(""))
                        ),
                        true,
                    ));
                }
            }
            EVENT_TURN_START => {
                let s = p["event"]["payload"]["text"].as_str().or(p["user_input"].as_str());
                let red = s.map(redact_secrets);
                out.push((
                    format!(
                        "[{}] {}",
                        self.prefix,
                        red.as_deref().unwrap_or("").lines().next().unwrap_or("")
                    ),
                    true,
                ));
            }
            _ => {}
        }
        out
    }
}

const MAX_SIDE_CHANNEL_DEDUP_KEYS: usize = 1024;

pub struct Telemetry {
    file: File,
    usage: Arc<Mutex<UsageAccumulator>>,
    env: BTreeMap<String, String>,
    default_agent: Option<String>,
    default_prefix: Option<String>,
    trace_id: Option<String>,
    seen_dedup: HashSet<String>,
    seen_dedup_order: VecDeque<String>,
}

fn clean_agent_name(raw: &str) -> Option<String> {
    let t = raw.trim();
    let t = t.strip_prefix("agent:").unwrap_or(t).trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn non_blank_principal(raw: &str) -> Option<String> {
    let t = raw.trim();
    let clean = clean_agent_name(t)?;
    Some(if t.starts_with("agent:") { format!("agent:{clean}") } else { clean })
}

impl Telemetry {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let _ = path.parent().map(fs::create_dir_all).transpose()?;
        Ok(Self {
            file: OpenOptions::new().create(true).append(true).open(path)?,
            usage: Arc::new(Mutex::new(UsageAccumulator::default())),
            env: BTreeMap::new(),
            default_agent: None,
            default_prefix: None,
            trace_id: None,
            seen_dedup: HashSet::new(),
            seen_dedup_order: VecDeque::new(),
        })
    }

    fn remember_dedup_key(&mut self, key: &str) -> bool {
        if !self.seen_dedup.insert(key.to_string()) {
            return false;
        }
        self.seen_dedup_order.push_back(key.to_string());
        if self.seen_dedup_order.len() > MAX_SIDE_CHANNEL_DEDUP_KEYS {
            if let Some(old) = self.seen_dedup_order.pop_front() {
                self.seen_dedup.remove(&old);
            }
        }
        true
    }

    pub fn with_trace_id(mut self, trace_id: Option<String>) -> Self {
        self.trace_id = trace_id.and_then(|s| opt_trimmed(Some(&s)));
        self
    }

    pub fn usage_handle(&self) -> Arc<Mutex<UsageAccumulator>> {
        Arc::clone(&self.usage)
    }

    pub fn record_event(&mut self, kind: &str, turn: u64, p: &Value) {
        if !matches!(
            kind,
            EVENT_TURN_START
                | EVENT_STEP_DONE
                | EVENT_TOOL_DONE
                | EVENT_TURN_DONE
                | EVENT_MODEL_JUDGE_COMPLETED
                | EVENT_MODEL_ADVISOR_COMPLETED
                | "trace.quota_cooldown"
        ) {
            return;
        }
        if kind == "trace.quota_cooldown" && p["errors_429_tracked"].as_bool() == Some(false) {
            return;
        }
        let is_side_channel =
            matches!(kind, EVENT_MODEL_JUDGE_COMPLETED | EVENT_MODEL_ADVISOR_COMPLETED);
        let side_dedup_key = if is_side_channel {
            opt_trimmed(p["dedup_key"].as_str())
        } else {
            None
        };
        if let Some(ref dk) = side_dedup_key {
            if !self.remember_dedup_key(dk) {
                return;
            }
        }
        let side_usage = is_side_channel.then(|| usage::side_channel_usage_from_payload(p));
        let mut usage = self.usage.lock().unwrap_or_else(|e| e.into_inner());
        if kind == EVENT_TURN_START {
            usage.start_turn();
            return;
        }
        if kind == EVENT_STEP_DONE && !p["error"].is_string() {
            usage.add_step_payload(p);
        } else if let Some(ref su) = side_usage {
            let has_err = p.get("error").is_some_and(|v| !v.is_null());
            if kind == EVENT_MODEL_ADVISOR_COMPLETED {
                usage.add_advisor_call(su, has_err);
            } else {
                usage.add_judge_call(su, has_err);
            }
        } else if kind == EVENT_TURN_DONE {
            let _ = usage.finish_turn();
        }
        drop(usage);
        let is_specific = |name: &String| self.default_prefix.as_deref() != Some(name.as_str());
        let env_agent = |key: &str| {
            env_or_process(&self.env, key)
                .and_then(|s| clean_agent_name(&s))
        };
        let agent_fallback = || {
            let candidates = [
                env_agent("IMP_AGENT_ID"),
                env_agent("SWARM_AGENT_ID"),
                env_agent("IMP_PRINCIPAL"),
            ];
            candidates
                .iter()
                .flatten()
                .find(|c| is_specific(c))
                .cloned()
                .or_else(|| candidates.into_iter().flatten().next())
        };
        let model_fallback = || {
            env_or_process(&self.env, "IMP_MODEL")
                .or_else(|| env_or_process(&self.env, "IMP_TAPE_MODEL"))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let payload_agent_id = p["agent_id"].as_str().and_then(clean_agent_name);
        let payload_agent = p["agent"].as_str().and_then(clean_agent_name);
        let agent_val = payload_agent_id
            .or_else(|| payload_agent.clone().filter(is_specific))
            .or_else(|| self.default_agent.clone().filter(is_specific))
            .or_else(agent_fallback)
            .or_else(|| self.default_agent.clone())
            .or(payload_agent);
        let model_val = p["model"]
            .as_str()
            .or_else(|| p["reply"]["model"].as_str())
            .map(str::to_string)
            .or_else(model_fallback);
        let provider_val =
            p["provider"].as_str().or_else(|| p["reply"]["provider"].as_str()).map(str::to_string);
        let endpoint_val =
            p["endpoint"].as_str().or_else(|| p["reply"]["endpoint"].as_str()).map(str::to_string);
        let (out_kind, mut row) = match kind {
            EVENT_STEP_DONE if p["error"].is_string() => (
                EVENT_MODEL_ERROR,
                json!({
                    "error": p["error"],
                    "model_ms": p["ms"],
                    "agent": agent_val,
                    "model": model_val,
                    "provider": provider_val,
                    "endpoint": endpoint_val,
                }),
            ),
            EVENT_STEP_DONE => (
                EVENT_STEP_DONE,
                json!({
                    "tokens_in": p["tokens_in"],
                    "tokens_out": p["tokens_out"],
                    "tokens_thought": p["tokens_thought"],
                    "tokens_cached": p["tokens_cached"],
                    "tokens_cache_write_5m": p["tokens_cache_write_5m"],
                    "tokens_cache_write_1h": p["tokens_cache_write_1h"],
                    "tokens_cache_write_other": p["tokens_cache_write_other"],
                    "model_ms": p["ms"],
                    "ttft_ms": p["ttft_ms"],
                    "cost_usd": p["cost_usd"],
                    "cost_source": p["cost_source"],
                    "agent": agent_val,
                    "model": model_val,
                    "provider": provider_val,
                    "endpoint": endpoint_val,
                }),
            ),
            EVENT_TOOL_DONE => (
                EVENT_TOOL_DONE,
                json!({"tool": p["result"]["name"], "tool_ms": p["ms"], "ok": p["ok"]}),
            ),
            EVENT_TURN_DONE if p["status"] == "denied" => (
                EVENT_TURN_DENIED,
                json!({"trigger_event": p["event"], "plugin": p["plugin"], "reason": p["reason"]}),
            ),
            EVENT_TURN_DONE => {
                (EVENT_TURN_DONE, json!({"status": p["status"], "steps": p["steps"]}))
            }
            "trace.quota_cooldown" => (
                "trace.quota_cooldown",
                json!({
                    "agent": agent_val,
                    "model": model_val,
                    "provider": provider_val,
                    "bucket_key": p["bucket_key"],
                    "constraint_id": p["constraint_id"],
                    "constraint_kind": p["constraint_kind"],
                    "headroom_fraction": p["headroom_fraction"],
                    "pool_kind": p["pool_kind"],
                    "status": p["status"],
                    "error_kind": p["error_kind"],
                    "cooldown_ms": p["cooldown_ms"],
                    "until_ms": p["until_ms"],
                    "reset_at_ms": p["reset_at_ms"],
                    "errors_429_tracked": p["errors_429_tracked"],
                    "errors_429": p["errors_429"],
                    "slot_id": p["slot_id"],
                    "guardrail_triggered": p["guardrail_triggered"],
                    "pre_dispatch": p["pre_dispatch"],
                    "parked": p["parked"],
                    "next_model": p["next_model"],
                }),
            ),
            EVENT_MODEL_JUDGE_COMPLETED | EVENT_MODEL_ADVISOR_COMPLETED => {
                let su = side_usage.unwrap_or_default();
                let default_route =
                    if kind == EVENT_MODEL_ADVISOR_COMPLETED { "advisor" } else { "judge" };
                let default_endpoint = if kind == EVENT_MODEL_ADVISOR_COMPLETED {
                    "models.advisor"
                } else {
                    "auto_mode.judge"
                };
                let route = opt_trimmed(p["route"].as_str())
                    .unwrap_or_else(|| default_route.to_string());
                let model_ms = p["ms"]
                    .as_u64()
                    .or_else(|| p["latency_ms"].as_u64())
                    .or_else(|| p.pointer("/usage/latency_ms").and_then(Value::as_u64));
                let side_agent = p["principal"].as_str().and_then(clean_agent_name).or(agent_val);
                let side_model = su.model.or(model_val);
                let side_provider = su.provider.or(provider_val);
                let side_endpoint = su
                    .endpoint
                    .or(endpoint_val)
                    .or_else(|| Some(default_endpoint.to_string()));
                let nz = |n: u64| (n > 0).then_some(n);
                let http_status = p["http_status"]
                    .as_u64()
                    .or_else(|| p.pointer("/usage/http_status").and_then(Value::as_u64));
                let is_429 = p["is_429"]
                    .as_bool()
                    .or_else(|| p.pointer("/usage/is_429").and_then(Value::as_bool));
                (
                    kind,
                    json!({
                        "route": route,
                        "calls": 1u64,
                        "tokens_in": su.tokens_in,
                        "tokens_out": su.tokens_out,
                        "tokens_thought": su.tokens_thought,
                        "tokens_cached": su.tokens_cached,
                        "tokens_cache_write_5m": nz(su.tokens_cache_write_5m),
                        "tokens_cache_write_1h": nz(su.tokens_cache_write_1h),
                        "tokens_cache_write_other": nz(su.tokens_cache_write_other),
                        "model_ms": model_ms,
                        "cost_usd": su.cost_usd,
                        "cost_source": su.cost_source,
                        "agent": side_agent,
                        "model": side_model,
                        "provider": side_provider,
                        "endpoint": side_endpoint,
                        "http_status": http_status,
                        "is_429": is_429,
                        "error": p["error"],
                        "dedup_key": side_dedup_key,
                    }),
                )
            }
            k => (k, json!({})),
        };
        if let Some(m) = row.as_object_mut() {
            m.retain(|_, v| !v.is_null());
            m.extend([
                ("ts".into(), json!(Utc::now().to_rfc3339())),
                ("kind".into(), json!(out_kind)),
                ("turn".into(), json!(turn)),
                ("step".into(), p["step"].clone()),
            ]);
            if let Some(ref tid) = self.trace_id {
                m.insert("trace_id".into(), json!(tid));
                let has_tokens = [
                    "tokens_in",
                    "tokens_out",
                    "tokens_thought",
                    "tokens_cache_write_5m",
                    "tokens_cache_write_1h",
                    "tokens_cache_write_other",
                    "tokens_tool_use",
                ]
                .iter()
                .any(|k| p.get(*k).and_then(Value::as_u64).unwrap_or(0) > 0);
                if out_kind == EVENT_STEP_DONE
                    && p.get("error").is_none_or(Value::is_null)
                    && has_tokens
                {
                    let step_num = p["step"].as_u64().unwrap_or(0);
                    m.insert("dedup_key".into(), json!(format!("turn:{tid}:{turn}:{step_num}")));
                }
            }
        }
        let row = redact_json(&row);
        let _ = writeln!(self.file, "{row}");
    }

    pub fn flush(&mut self) {
        let _ = self.file.flush();
    }
}

#[derive(Debug, Clone, Default)]
pub struct JsonlOutput {
    step: u32,
    trace_id: Option<String>,
}

impl JsonlOutput {
    pub fn new(trace_id: Option<String>) -> Self {
        Self { step: 0, trace_id }
    }

    pub fn format_event(&mut self, kind: &str, turn: u64, payload: &Value) -> Value {
        let cur = match kind {
            EVENT_TURN_START => {
                self.step = 0;
                0
            }
            "step.start" => {
                self.step += 1;
                self.step
            }
            _ => self.step,
        };
        let ev = TelemetryJsonlEvent {
            event: kind.to_string(),
            turn,
            step: cur,
            payload: redact_json(payload),
            trace_id: self.trace_id.as_deref().and_then(|s| opt_trimmed(Some(s))),
        };
        serde_json::to_value(ev)
            .unwrap_or_else(|_| json!({ "event": kind, "turn": turn, "step": cur }))
    }
}

struct TelemetryRuntime {
    telemetry: Option<Telemetry>,
    console: Option<Console>,
    jsonl: Option<JsonlOutput>,
}

impl TelemetryRuntime {
    fn from_config(
        cfg_path: Option<&Path>,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, RpcError> {
        Self::from_hello(cfg_path, None, env)
    }

    fn from_hello(
        cfg_path: Option<&Path>,
        hello: Option<&impromptu_core::plugin::HelloParams>,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, RpcError> {
        let hello_cfg = match hello {
            Some(h) => {
                let parsed: TelemetryPluginConfig =
                    parse_null_default(h.config.clone()).map_err(|e| {
                        RpcError::new(
                            RpcErrorCode::InvalidParams,
                            format!("invalid telemetry config: {e}"),
                        )
                    })?;
                parsed.validate().map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                parsed
            }
            None => TelemetryPluginConfig::default(),
        };

        let resolved_cfg = cfg_path
            .map(Path::to_path_buf)
            .or_else(|| hello.and_then(|h| h.host.config_path.clone()))
            .or_else(|| {
                env_or_process(env, "IMP_CONFIG_PATH").filter(|v| !v.is_empty()).map(PathBuf::from)
            });
        let sec: TelemetryPluginConfig = match resolved_cfg.as_deref() {
            Some(p) => try_load_config_section(p, CONFIG_SECTION)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?,
            None => TelemetryPluginConfig::default(),
        };
        let default_state_dir =
            hello.and_then(|h| h.host.state_dir.clone()).unwrap_or_else(state_dir);
        let enabled_cfg = hello_cfg.enabled.or(sec.enabled);
        let tel_path = match env_or_process(env, "IMP_TELEMETRY_PATH") {
            Some(v) if v.trim().is_empty() => None,
            Some(v) => Some(resolve_path(v.trim()).unwrap_or_else(|| PathBuf::from(v.trim()))),
            None if enabled_cfg == Some(false) => None,
            None => Some(
                opt_trimmed(sec.path.as_deref())
                    .or_else(|| opt_trimmed(hello_cfg.path.as_deref()))
                    .as_deref()
                    .and_then(resolve_path)
                    .or_else(|| {
                        opt_trimmed(hello_cfg.default_path.as_deref())
                            .map(|v| resolve_path(&v).unwrap_or_else(|| PathBuf::from(v)))
                    })
                    .or_else(|| {
                        env_or_process(env, "IMP_TELEMETRY_DEFAULT_PATH")
                            .and_then(|v| opt_trimmed(Some(&v)))
                            .map(|v| resolve_path(&v).unwrap_or_else(|| PathBuf::from(v)))
                    })
                    .unwrap_or_else(|| default_state_dir.join("telemetry.jsonl")),
            ),
        };
        let mut telemetry = tel_path.as_deref().map(Telemetry::open).transpose().map_err(|e| {
            RpcError::new(
                RpcErrorCode::InternalError,
                format!("failed to open telemetry.jsonl: {e}"),
            )
        })?;
        let trace_id = env_or_process(env, "IMP_TRACE_ID")
            .and_then(|s| opt_trimmed(Some(&s)))
            .or_else(|| opt_trimmed(hello_cfg.trace_id.as_deref()))
            .or_else(|| hello.and_then(|h| opt_trimmed(h.host.trace_id.as_deref())))
            .or_else(|| opt_trimmed(sec.trace_id.as_deref()));
        let managed_trace_id = trace_id.clone().or_else(|| {
            hello
                .and_then(|h| h.host.store_target.as_deref())
                .and_then(|s| opt_trimmed(Some(s)))
                .map(|_| format!("live-{}-{}", std::process::id(), Utc::now().timestamp_millis()))
        });
        if let Some(ref mut tel) = telemetry {
            tel.env = env.clone();
            tel.default_prefix = opt_trimmed(hello_cfg.default_prefix.as_deref());
            tel.default_agent = hello
                .and_then(|h| h.host.principal.as_deref())
                .and_then(clean_agent_name)
                .or_else(|| hello.and_then(|h| clean_agent_name(&h.agent_id)));
            tel.trace_id = managed_trace_id.clone();
        }
        let console_on = env_bool(env, "IMP_TELEMETRY_CONSOLE")
            .or(sec.console)
            .or(hello_cfg.console)
            .or(hello_cfg.default_console)
            .or_else(|| env_bool(env, "IMP_TELEMETRY_DEFAULT_CONSOLE"))
            .unwrap_or(false);
        let verbose = env_bool(env, "IMP_TELEMETRY_VERBOSE")
            .or(hello_cfg.verbose)
            .or(sec.verbose)
            .unwrap_or(false);
        let prefix = env_or_process(env, "IMP_TELEMETRY_PREFIX")
            .and_then(|s| opt_trimmed(Some(&s)))
            .or_else(|| opt_trimmed(sec.console_prefix.as_deref()))
            .or_else(|| opt_trimmed(hello_cfg.console_prefix.as_deref()))
            .or_else(|| opt_trimmed(hello_cfg.default_prefix.as_deref()))
            .or_else(|| {
                env_or_process(env, "IMP_TELEMETRY_DEFAULT_PREFIX")
                    .and_then(|s| opt_trimmed(Some(&s)))
            })
            .unwrap_or_else(|| "imp".into());
        let console = console_on.then(|| Console::new(prefix, verbose));
        let jsonl_on =
            env_bool(env, "IMP_TELEMETRY_JSONL").or(hello_cfg.jsonl).or(sec.jsonl).unwrap_or(false);
        let jsonl = jsonl_on.then(|| JsonlOutput::new(trace_id));
        Ok(Self { telemetry, console, jsonl })
    }

    fn on_event(&mut self, kind: &str, turn: u64, payload: &Value) -> Vec<(String, bool)> {
        if let Some(tel) = self.telemetry.as_mut() {
            tel.record_event(kind, turn, payload);
        }
        let mut out = Vec::new();
        if let Some(j) = self.jsonl.as_mut() {
            let line = j.format_event(kind, turn, payload);
            out.push((line.to_string(), true));
        }
        if let Some(c) = self.console.as_mut() {
            out.extend(c.format_event(kind, turn, payload));
        }
        out
    }

    fn flush(&mut self) {
        if let Some(tel) = self.telemetry.as_mut() {
            tel.flush();
        }
    }
}

fn env_bool(env: &BTreeMap<String, String>, key: &str) -> Option<bool> {
    let raw = env_or_process(env, key)?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub fn plugin_builder(cfg_path: Option<&Path>) -> PluginBuilder {
    plugin_builder_with_runtime(cfg_path, Arc::default(), BTreeMap::new(), None).0
}

/// Builds the `telemetry` plugin wired with a host-injected [`PluginStoreHost`] for in-process
/// execution (while [`plugin_builder`] operates strictly over the host reverse-RPC Store bridge).
pub fn plugin_builder_with_host(
    cfg_path: Option<&Path>,
    store_host: Arc<dyn PluginStoreHost>,
) -> PluginBuilder {
    plugin_builder_with_runtime(cfg_path, Arc::default(), BTreeMap::new(), Some(store_host)).0
}

struct UsageRecordJob {
    principal: String,
    role: Option<String>,
    trace_id: Option<String>,
    model_hint: Option<String>,
    turn: u64,
    is_error_event: bool,
    attribution: UsageAttribution,
    payload: Value,
}

enum UsageJob {
    Record(Box<UsageRecordJob>),
    RegisterManagedSessions { actor: String, session_ids: Vec<String> },
    Flush(oneshot::Sender<()>),
}

#[derive(serde::Deserialize)]
struct ObserveEventEnvelope(EventEnvelope);

impl schemars::JsonSchema for ObserveEventEnvelope {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        <EventParams as schemars::JsonSchema>::schema_name()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        <EventParams as schemars::JsonSchema>::schema_id()
    }

    fn json_schema(gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
        <EventParams as schemars::JsonSchema>::json_schema(gen)
    }

    fn inline_schema() -> bool {
        <EventParams as schemars::JsonSchema>::inline_schema()
    }
}

fn plugin_builder_with_runtime(
    cfg_path: Option<&Path>,
    runtime: Arc<Mutex<Option<TelemetryRuntime>>>,
    env: BTreeMap<String, String>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
) -> (
    PluginBuilder,
    mpsc::Sender<UsageJob>,
    tokio::task::JoinHandle<()>,
    Arc<observatory_rpc::ObservatoryRpcState>,
) {
    #[derive(Clone, Default)]
    struct HostUsageMeta {
        principal: Option<String>,
        role: Option<String>,
        trace_id: Option<String>,
        model: Option<String>,
        store_target: Option<String>,
    }
    let cfg_owned = cfg_path.map(Path::to_path_buf);
    let slot = PluginPeerSlot::new();
    let host_meta: Arc<Mutex<HostUsageMeta>> = Arc::default();
    let obs_state = Arc::new(observatory_rpc::ObservatoryRpcState::default());
    let (usage_tx, mut usage_rx) = mpsc::channel::<UsageJob>(256);
    let worker_slot = slot.clone();
    let worker_obs = Arc::clone(&obs_state);
    let usage_worker = tokio::spawn(async move {
        while let Some(job) = usage_rx.recv().await {
            match job {
                UsageJob::Record(rec) => {
                    persist_step_usage(&worker_slot, &worker_obs, *rec).await;
                }
                UsageJob::RegisterManagedSessions { actor, session_ids } => {
                    persist_managed_sessions(
                        &worker_obs,
                        &actor,
                        &session_ids,
                        Utc::now().timestamp_millis(),
                    )
                    .await;
                }
                UsageJob::Flush(tx) => {
                    let _ = tx.send(());
                }
            }
        }
    });
    let env = Arc::new(env);
    let (env_h, env_obs, env_ev) = (env.clone(), env.clone(), env);
    let (rt_h, cfg_h, hm_h, slot_h) =
        (runtime.clone(), cfg_owned.clone(), host_meta.clone(), slot.clone());
    let (rt_obs, cfg_obs, slot_obs, hm_obs, utx_obs) =
        (runtime.clone(), cfg_owned.clone(), slot.clone(), host_meta, usage_tx.clone());
    let (rt_ev, cfg_ev, utx_ev) = (runtime, cfg_owned, usage_tx.clone());
    let (obs_h, obs_ev, obs_iu, obs_iq, obs_qp, obs_qs, obs_reg) = (
        Arc::clone(&obs_state),
        Arc::clone(&obs_state),
        Arc::clone(&obs_state),
        Arc::clone(&obs_state),
        Arc::clone(&obs_state),
        Arc::clone(&obs_state),
        Arc::clone(&obs_state),
    );
    // Seed initial host context with `bridge: None` and `tables_granted: false` so any Store RPC
    // invoked before `plugin/hello` grants `"tables"` fails closed with `RpcErrorCode::Forbidden`.
    obs_state.set_host_ctx(observatory_rpc::ObservatoryHostCtx {
        config_path: cfg_path.map(Path::to_path_buf),
        store_host: store_host.clone(),
        bridge: None,
        ..Default::default()
    });

    let get_or_init = |rt: &Arc<Mutex<Option<TelemetryRuntime>>>,
                       cfg: &Option<PathBuf>,
                       env_map: &BTreeMap<String, String>,
                       _ev: &EventParams|
     -> Result<Vec<(String, bool)>, RpcError> {
        let mut g = lock_or_recover(rt);
        let r = match g.as_mut() {
            Some(r) => r,
            None => {
                let init = TelemetryRuntime::from_config(cfg.as_deref(), env_map)?;
                g.insert(init)
            }
        };
        Ok(r.on_event(&_ev.kind, _ev.turn, &_ev.payload))
    };

    let mut builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(slot)
        .callbacks(declared_callbacks());
    for decl in declared_tables() {
        builder = builder.table(decl);
    }
    let builder = builder
        .config::<TelemetryPluginConfig>()
        .on_hello(move |hello, _reply, _| {
            let initialized = TelemetryRuntime::from_hello(cfg_h.as_deref(), Some(&hello), &env_h)?;
            let effective_trace_id = initialized
                .telemetry
                .as_ref()
                .and_then(|t| t.trace_id.clone())
                .or_else(|| hello.host.trace_id.clone());
            *lock_or_recover(&rt_h) = Some(initialized);
            let principal = hello
                .host
                .principal
                .as_deref()
                .and_then(non_blank_principal)
                .or_else(|| non_blank_principal(&hello.agent_id));
            let store_socket = env_h
                .get(STORE_SOCKET_ENV)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let store_socket_backend = env_h
                .get(STORE_SOCKET_BACKEND_ENV)
                .cloned()
                .or_else(|| std::env::var(STORE_SOCKET_BACKEND_ENV).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let bridge = tokio::runtime::Handle::try_current()
                .ok()
                .map(|h| observatory_rpc::build_bridge_store_backend(slot_h.clone(), h));
            let tables_granted = hello.granted.iter().any(|c| c == "tables");
            obs_h.set_host_ctx(observatory_rpc::ObservatoryHostCtx {
                principal: principal.clone(),
                state_dir: hello.host.state_dir.clone(),
                store_target: hello.host.store_target.clone(),
                config_path: cfg_h.clone().or_else(|| hello.host.config_path.clone()),
                store_socket,
                store_socket_backend,
                store_host: store_host.clone(),
                bridge: tables_granted.then_some(bridge).flatten(),
                tables_granted,
            });
            *lock_or_recover(&hm_h) = HostUsageMeta {
                principal,
                role: hello.host.role.clone(),
                trace_id: effective_trace_id,
                model: hello.host.model.clone(),
                store_target: hello.host.store_target.clone(),
            };
            Ok(())
        })
        .rpc_method::<IngestUsageParams, IngestUsageResult, _, _>(
            METHOD_TELEMETRY_INGEST_USAGE,
            move |params: IngestUsageParams| {
                let obs = Arc::clone(&obs_iu);
                async move { ingest_usage_rpc(obs, params.events).await }
            },
        )
        .rpc_method::<IngestQuotaParams, IngestQuotaResult, _, _>(
            METHOD_TELEMETRY_INGEST_QUOTA,
            move |params: IngestQuotaParams| {
                let obs = Arc::clone(&obs_iq);
                async move { ingest_quota_rpc(obs, params.profiles, params.snapshots).await }
            },
        )
        .rpc_method::<QuotaProfilesParams, QuotaProfilesResult, _, _>(
            METHOD_TELEMETRY_QUOTA_PROFILES,
            move |params: QuotaProfilesParams| {
                let obs = Arc::clone(&obs_qp);
                async move { query_quota_profiles_rpc(obs, params).await }
            },
        )
        .rpc_method::<QuotaSnapshotsParams, QuotaSnapshotsResult, _, _>(
            METHOD_TELEMETRY_QUOTA_SNAPSHOTS,
            move |params: QuotaSnapshotsParams| {
                let obs = Arc::clone(&obs_qs);
                async move { query_quota_snapshots_rpc(obs, params).await }
            },
        )
        .rpc_notify_method::<ObserveEventEnvelope, _, _>(
            METHOD_EVENT_OBSERVE,
            move |ObserveEventEnvelope(env)| {
                let (ev, trusted) = env.into_parts();
                let (rt, cfg, slot, hm, utx, env_map) = (
                    rt_obs.clone(),
                    cfg_obs.clone(),
                    slot_obs.clone(),
                    hm_obs.clone(),
                    utx_obs.clone(),
                    env_obs.clone(),
                );
            async move {
                if ev.kind == EVENT_APP_START || ev.kind == EVENT_TURN_START {
                    let hm = lock_or_recover(&hm).clone();
                    if hm.store_target.is_some() {
                        let mut session_ids: Vec<String> = Vec::new();
                        for cand in [
                            hm.trace_id.clone(),
                            ev.state
                                .as_ref()
                                .and_then(|s| s.pointer("/plugin_state/tape/session_id"))
                                .and_then(Value::as_str)
                                .and_then(|s| opt_trimmed(Some(s))),
                            ev.payload
                                .get("tape_session_id")
                                .and_then(Value::as_str)
                                .and_then(|s| opt_trimmed(Some(s))),
                        ]
                        .into_iter()
                        .flatten()
                        {
                            if !session_ids.contains(&cand) {
                                session_ids.push(cand);
                            }
                        }
                        if !session_ids.is_empty() {
                            let actor = hm
                                .principal
                                .as_deref()
                                .and_then(clean_agent_name)
                                .unwrap_or_else(|| PLUGIN_NAME.to_string());
                            let _ = utx
                                .send(UsageJob::RegisterManagedSessions { actor, session_ids })
                                .await;
                        }
                    }
                }
                // Persist `model.advisor.completed` into `usage_events` (keyed by its unique
                // `dedup_key`); `model.judge.completed` is intentionally omitted here because
                // `auto_mode_telemetry_sink` already writes it directly into `telemetry.db`.
                if matches!(
                    ev.kind.as_str(),
                    EVENT_STEP_DONE | EVENT_MODEL_ERROR | EVENT_MODEL_ADVISOR_COMPLETED
                ) {
                    let hm = lock_or_recover(&hm).clone();
                    let principal = trusted
                        .get("principal")
                        .and_then(Value::as_str)
                        .and_then(non_blank_principal)
                        .or_else(|| {
                            trusted
                                .get("agent_id")
                                .and_then(Value::as_str)
                                .and_then(non_blank_principal)
                        })
                        .or_else(|| hm.principal.as_deref().and_then(non_blank_principal))
                        .unwrap_or_default();
                    let trusted_val = (!trusted.is_empty())
                        .then(|| Value::Object(trusted.into_iter().collect()));
                    let attribution = extract_attribution_from_json(trusted_val.as_ref());
                    if let Err(e) = utx
                        .send(UsageJob::Record(Box::new(UsageRecordJob {
                            principal,
                            role: hm.role,
                            trace_id: hm.trace_id,
                            model_hint: hm.model,
                            turn: if ev.turn > 0 {
                                ev.turn
                            } else {
                                ev.payload["turn_seq"].as_u64().unwrap_or(0)
                            },
                            is_error_event: ev.kind == EVENT_MODEL_ERROR,
                            attribution,
                            payload: ev.payload.clone(),
                        })))
                        .await
                    {
                        eprintln!("[telemetry] usage queue closed before {} flush: {e}", ev.kind);
                    }
                }
                for (text, newline) in get_or_init(&rt, &cfg, &env_map, &ev)? {
                    let out = TelemetryIoStdoutPayload { text, newline };
                    if let Ok(payload) = serde_json::to_value(out) {
                        slot.emit(EVENT_IO_STDOUT, payload).await;
                    }
                }
                Ok(())
            }
            },
        )
        .on_event_handle(move |ev: EventParams| {
            let (rt, cfg, utx, env_map, obs) = (
                rt_ev.clone(),
                cfg_ev.clone(),
                utx_ev.clone(),
                env_ev.clone(),
                obs_ev.clone(),
            );
            async move {
                if ev.kind == EVENT_APP_SHUTDOWN {
                    obs.cancel_active();
                    let (ftx, frx) = oneshot::channel();
                    if utx.send(UsageJob::Flush(ftx)).await.is_ok() {
                        let _ = frx.await;
                    }
                }
                let out_emits = get_or_init(&rt, &cfg, &env_map, &ev)?
                    .into_iter()
                    .filter_map(|(text, newline)| {
                        let payload =
                            serde_json::to_value(TelemetryIoStdoutPayload { text, newline })
                                .ok()?;
                        Some(EmitMsg {
                            kind: EVENT_IO_STDOUT.into(),
                            payload,
                            parts: Vec::new(),
                            priority: 0,
                            ..Default::default()
                        })
                    })
                    .collect();
                Ok(EventHandleResult { emit: out_emits, ..Default::default() })
            }
        });
    let builder = observatory_rpc::register_observatory_rpc_methods(builder, obs_reg);
    (builder, usage_tx, usage_worker, obs_state)
}

fn sql_val_to_flat_json(v: SqlVal) -> Value {
    match v {
        SqlVal::Null => Value::Null,
        SqlVal::Text(s) => Value::String(s),
        SqlVal::Int(i) => json!(i),
        SqlVal::Real(f) => serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number),
        SqlVal::Bool(b) => Value::Bool(b),
        SqlVal::Blob(b) => Value::Array(b.into_iter().map(Value::from).collect()),
        SqlVal::Json(v) => v,
    }
}

fn row_data_to_flat_json(row: RowData) -> Value {
    let mut map = serde_json::Map::with_capacity(row.columns.len());
    for (k, v) in row.columns {
        map.insert(k, sql_val_to_flat_json(v));
    }
    Value::Object(map)
}

fn lookup_model_row(store: &dyn StoreBackend, model_id: &str) -> Option<Value> {
    if model_id.is_empty() || model_id == "unknown" {
        return None;
    }
    let fetch = |pk: &str| -> Option<Value> {
        if pk.is_empty() {
            return None;
        }
        match store.raw_table_get(TABLE_MODELS, pk) {
            Ok(opt) => {
                observatory_rpc::clear_last_bridge_err();
                opt.map(row_data_to_flat_json)
            }
            Err(err) => {
                let rpc_err = observatory_rpc::map_bridge_err(err);
                if !observatory_rpc::is_store_unattached_or_denied(&rpc_err) {
                    eprintln!("[telemetry] usage models lookup({pk}) error: {rpc_err}");
                }
                None
            }
        }
    };
    if let Some(row) = fetch(model_id) {
        Some(row)
    } else if let Some((_, stripped)) = model_id.split_once(':') {
        fetch(stripped)
    } else {
        None
    }
}

async fn persist_step_usage(
    slot: &PluginPeerSlot,
    obs: &Arc<observatory_rpc::ObservatoryRpcState>,
    job: UsageRecordJob,
) {
    let UsageRecordJob {
        principal,
        role,
        trace_id,
        model_hint,
        turn,
        is_error_event,
        attribution,
        payload,
    } = job;
    // Canonical per-attempt `usage_events` row on `model.error` (every retryable/terminal HTTP
    // error attempt) and successful `step.done` (without `"error"`, avoiding double-counting the
    // terminal failed attempt already emitted via `model.error`).
    if !is_error_event && payload.get("error").is_some_and(|v| !v.is_null()) {
        return;
    }
    let Some(peer) = slot.wait().await else { return };
    let clean_agent =
        principal.trim().strip_prefix("agent:").unwrap_or(principal.trim()).to_string();
    let agent_row = if clean_agent.is_empty() {
        None
    } else {
        peer.call(
            impromptu_core::plugin::METHOD_STATE_GET,
            json!({ "key": format!("node:agent:{clean_agent}") }),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .ok()
        .and_then(|res| res.get("value")?.get("body").cloned())
    };
    let model_id = read_str_step(&payload, &["model"])
        .or_else(|| model_hint.as_deref().and_then(|s| opt_trimmed(Some(s))))
        .or_else(|| agent_row.as_ref().and_then(agent_model_from_row))
        .unwrap_or_default();
    let ts_ms = Utc::now().timestamp_millis();
    let host = std::env::var("HOSTNAME")
        .ok()
        .and_then(|s| opt_trimmed(Some(&s)))
        .unwrap_or_else(|| "local".into());
    let task_id_hint = read_str_step(&payload, &["task_id"]);
    let actor = if clean_agent.is_empty() {
        PLUGIN_NAME.to_string()
    } else {
        clean_agent.clone()
    };
    let obs = Arc::clone(obs);
    let res = tokio::task::spawn_blocking(move || {
        static LAST_LIVE_PRUNE_MS: std::sync::atomic::AtomicI64 =
            std::sync::atomic::AtomicI64::new(0);
        obs.run_with_default_store(Some(&actor), false, |store, caller| {
            let model_row = lookup_model_row(store, &model_id);
            let ctx = LiveEventContext {
                ts_ms,
                host: &host,
                agent_id: &clean_agent,
                role: role.as_deref(),
                session_id: trace_id.as_deref(),
                task_id: task_id_hint.as_deref(),
                turn_seq: (turn > 0).then_some(turn),
                model_hint: model_hint.as_deref(),
                model_row: model_row.as_ref(),
                agent_row: agent_row.as_ref(),
                is_error_event,
            };
            let ev = build_live_usage_event_attributed(&ctx, &attribution, &payload);
            let mut managed_sids: Vec<String> = Vec::new();
            for cand in [
                ev.event.provenance.session_id.clone(),
                read_str_step(&payload, &["harness_session_id"]),
                read_str_step(&payload, &["tape_session_id"]),
            ]
            .into_iter()
            .flatten()
            {
                if !managed_sids.contains(&cand) {
                    managed_sids.push(cand);
                }
            }
            let managed_cursors = build_managed_session_cursors(&managed_sids, ts_ms);
            let live_quota = extract_live_provider_quota(&ev.event, &payload, ts_ms);
            let out = ingest_usage_attributed(store, caller, &[ev])?;
            if let Some((profile, snaps)) = live_quota {
                let _ = ingest_quota(store, caller, &[profile], &snaps);
            }
            if !managed_cursors.is_empty() {
                if let Ok(target) = telemetry_store(store) {
                    let _ = target.ensure_record_table::<UsageSourceCursor>();
                    for cur in &managed_cursors {
                        let _ = target.table_put(caller, cur, None, true);
                    }
                }
            }
            let prev = LAST_LIVE_PRUNE_MS.load(std::sync::atomic::Ordering::Relaxed);
            if ts_ms.saturating_sub(prev) >= 3_600_000
                && LAST_LIVE_PRUNE_MS
                    .compare_exchange(
                        prev,
                        ts_ms,
                        std::sync::atomic::Ordering::SeqCst,
                        std::sync::atomic::Ordering::Relaxed,
                    )
                    .is_ok()
            {
                let _ = prune_usage_rollups(store, caller, ts_ms);
            }
            Ok(out)
        })
    })
    .await;
    match res {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => {
            if !observatory_rpc::is_store_unattached_or_denied(&e) {
                eprintln!("[telemetry] usage_events store ingest error: {e}");
            }
        }
        Err(e) => eprintln!("[telemetry] usage_events join error: {e}"),
    }
}

/// Extracts a live compositional [`QuotaProfile`] and its [`QuotaSnapshot`] rows from an event
/// payload carrying OpenAI/Anthropic/Gemini rate-limit headers, vLLM/SGLang Prometheus `/metrics`,
/// or Ollama `/api/ps` payloads (or explicit local probe failure markers).
pub fn extract_live_provider_quota(
    ev: &UsageEvent,
    payload: &Value,
    now_ms: i64,
) -> Option<(QuotaProfile, Vec<QuotaSnapshot>)> {
    let provider = ev.target.provider.trim();
    if provider.is_empty() {
        return None;
    }
    let surface = {
        let s = ev.target.endpoint.trim();
        if s.is_empty() { "api" } else { s }
    };
    let bk_raw = ev.target.bucket_key.trim();
    let bucket_id = bk_raw
        .rsplit_once(':')
        .map(|(_, id)| id)
        .filter(|s| !s.is_empty())
        .or_else(|| (!ev.target.model.trim().is_empty()).then_some(ev.target.model.trim()))?;
    let bucket_key = if bk_raw.matches(':').count() >= 2 {
        bk_raw.to_string()
    } else {
        canonical_quota_bucket_key(provider, surface, bucket_id)
    };
    let display_name = read_str_step(payload, &["bucket_display_name"])
        .unwrap_or_else(|| format!("{provider} ({bucket_id})"));

    if let Some(metrics) = payload.get("prometheus_metrics").and_then(Value::as_str) {
        let profile = parse_local_prometheus_metrics(metrics, &bucket_key, &display_name, now_ms)?;
        let snaps = snapshots_from_profile(&profile);
        return Some((profile, snaps));
    }
    if let Some(ps) = payload.get("ollama_ps").filter(|v| v.is_object()) {
        let profile = parse_ollama_ps_json(ps, &bucket_key, &display_name, now_ms).ok()?;
        let snaps = snapshots_from_profile(&profile);
        return Some((profile, snaps));
    }
    if payload.get("local_probe_failed").and_then(Value::as_bool) == Some(true) {
        let profile =
            unreachable_local_engine_profile(provider, &bucket_key, &display_name, now_ms).ok()?;
        let snaps = snapshots_from_profile(&profile);
        return Some((profile, snaps));
    }

    let mut headers: Vec<(String, String)> = Vec::new();
    if let Some(raw_hdrs) =
        payload.get("ratelimit_headers").or_else(|| payload.get("response_headers"))
    {
        if let Some(obj) = raw_hdrs.as_object() {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    headers.push((k.clone(), s.to_string()));
                } else if v.is_number() {
                    headers.push((k.clone(), v.to_string()));
                }
            }
        } else if let Some(arr) = raw_hdrs.as_array() {
            for pair in arr {
                if let Some(items) = pair.as_array() {
                    if items.len() == 2 {
                        if let (Some(k), Some(v)) = (items[0].as_str(), items[1].as_str()) {
                            headers.push((k.to_string(), v.to_string()));
                        }
                    }
                }
            }
        }
    }
    let error_body = payload.get("error_body").filter(|v| v.is_object());
    if headers.is_empty() && error_body.is_none() {
        return None;
    }
    parse_provider_quota_observation(
        &bucket_key,
        &display_name,
        &headers,
        error_body,
        ev.outcome.http_status,
        now_ms,
    )
}

fn build_managed_session_cursors(session_ids: &[String], ts_ms: i64) -> Vec<UsageSourceCursor> {
    session_ids
        .iter()
        .map(|sid| UsageSourceCursor {
            key: cursor_key("managed_session", std::path::Path::new(sid)),
            source_id: "managed_session".into(),
            path: sid.clone(),
            mtime_ms: 0,
            size_bytes: 0,
            byte_offset: 0,
            processed_count: 1,
            min_ts_ms: ts_ms,
            max_ts_ms: ts_ms,
            updated_at_ms: ts_ms,
            inode: 0,
        })
        .collect()
}

async fn persist_managed_sessions(
    obs: &Arc<observatory_rpc::ObservatoryRpcState>,
    actor: &str,
    session_ids: &[String],
    ts_ms: i64,
) {
    if session_ids.is_empty() {
        return;
    }
    let managed_cursors = build_managed_session_cursors(session_ids, ts_ms);
    let actor_owned = actor.to_string();
    let obs = Arc::clone(obs);
    let _ = tokio::task::spawn_blocking(move || {
        obs.run_with_default_store(Some(&actor_owned), false, |store, caller| {
            let target = telemetry_store(store)?;
            target.ensure_record_table::<UsageSourceCursor>()?;
            for cur in &managed_cursors {
                let _ = target.table_put(caller, cur, None, true);
            }
            Ok(())
        })
    })
    .await;
}

async fn ingest_usage_rpc(
    obs: Arc<observatory_rpc::ObservatoryRpcState>,
    events: Vec<UsageEvent>,
) -> Result<IngestUsageResult, RpcError> {
    // Validate first so invalid input always maps to `InvalidParams` regardless of backend path.
    for ev in &events {
        crate::events::normalize_usage_event(ev.clone())
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    }
    let stats = tokio::task::spawn_blocking(move || {
        obs.run_with_default_store(None, true, |store, caller| ingest_usage(store, caller, &events))
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;
    Ok(IngestUsageResult {
        inserted: stats.inserted,
        upgraded: stats.upgraded,
        deduped: stats.deduped,
    })
}

async fn ingest_quota_rpc(
    obs: Arc<observatory_rpc::ObservatoryRpcState>,
    profiles: Vec<QuotaProfile>,
    snapshots: Vec<QuotaSnapshot>,
) -> Result<IngestQuotaResult, RpcError> {
    for p in &profiles {
        QuotaProfileRecord::from_profile(p)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    }
    for s in &snapshots {
        QuotaSnapshotRecord::from_snapshot(s)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    }
    let stats = tokio::task::spawn_blocking(move || {
        obs.run_with_default_store(None, true, |store, caller| {
            ingest_quota(store, caller, &profiles, &snapshots)
        })
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;
    Ok(IngestQuotaResult {
        profiles_upserted: stats.profiles_upserted,
        snapshots_upserted: stats.snapshots_upserted,
    })
}

async fn query_quota_profiles_rpc(
    obs: Arc<observatory_rpc::ObservatoryRpcState>,
    params: QuotaProfilesParams,
) -> Result<QuotaProfilesResult, RpcError> {
    let now_ms = params.now_ms.unwrap_or_else(|| Utc::now().timestamp_millis());
    let bucket_filter =
        params.bucket_key.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let mut profiles = tokio::task::spawn_blocking(move || {
        obs.run_with_default_store(None, true, |store, _| {
            query_quota_profiles_with_burn(store, now_ms)
        })
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;
    if let Some(ref bk) = bucket_filter {
        profiles.retain(|p| p.bucket_key == *bk);
    }
    Ok(QuotaProfilesResult { now_ms, profiles })
}

async fn query_quota_snapshots_rpc(
    obs: Arc<observatory_rpc::ObservatoryRpcState>,
    params: QuotaSnapshotsParams,
) -> Result<QuotaSnapshotsResult, RpcError> {
    let since_ms = params.since_ms.unwrap_or(0).max(0);
    let until_ms = params.until_ms;
    let limit = params
        .limit
        .unwrap_or(MAX_QUOTA_SNAPSHOT_QUERY_LIMIT)
        .clamp(1, MAX_QUOTA_SNAPSHOT_QUERY_LIMIT);
    let bk = params.bucket_key;
    let cid = params.constraint_id;
    let snapshots = tokio::task::spawn_blocking(move || {
        obs.run_with_default_store(None, true, |store, _| {
            query_quota_snapshots_filtered(
                store,
                bk.as_deref(),
                cid.as_deref(),
                since_ms,
                until_ms,
                limit,
            )
        })
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;
    Ok(QuotaSnapshotsResult { snapshots })
}

pub async fn run_plugin_io<R, W>(
    reader: R,
    writer: W,
    cfg_path: Option<&Path>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_inner(reader, writer, cfg_path, BTreeMap::new(), None).await
}

/// Runs the `telemetry` plugin over `(reader, writer)` using per-instance `env` and host
/// reverse-RPC Store bridging (zero direct host filesystem Store opens).
pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    cfg_path: Option<&Path>,
    env: BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_inner(reader, writer, cfg_path, env, None).await
}

/// Runs the `telemetry` plugin in-process over `(reader, writer)` using per-instance `env` and a
/// host-injected [`PluginStoreHost`] for Store opening and shared-socket pooling.
pub async fn run_plugin_io_with_env_and_host<R, W>(
    reader: R,
    writer: W,
    cfg_path: Option<&Path>,
    env: BTreeMap<String, String>,
    store_host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_inner(reader, writer, cfg_path, env, Some(store_host)).await
}

async fn run_plugin_io_inner<R, W>(
    reader: R,
    writer: W,
    cfg_path: Option<&Path>,
    env: BTreeMap<String, String>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let runtime: Arc<Mutex<Option<TelemetryRuntime>>> = Arc::default();
    let (builder, usage_tx, usage_worker, obs_state) =
        plugin_builder_with_runtime(cfg_path, runtime.clone(), env, store_host);
    struct TelemetryShutdownGuard {
        obs_state: Arc<observatory_rpc::ObservatoryRpcState>,
        usage_worker: tokio::task::AbortHandle,
    }
    impl Drop for TelemetryShutdownGuard {
        fn drop(&mut self) {
            self.obs_state.cancel_all();
            self.usage_worker.abort();
        }
    }
    let _shutdown_guard = TelemetryShutdownGuard {
        obs_state: Arc::clone(&obs_state),
        usage_worker: usage_worker.abort_handle(),
    };
    let res = builder.serve_io(reader, writer).await;
    obs_state.cancel_active();
    let (ftx, frx) = oneshot::channel();
    if usage_tx.send(UsageJob::Flush(ftx)).await.is_ok() {
        let _ = tokio::time::timeout(Duration::from_secs(2), frx).await;
    }
    obs_state.cancel_all();
    usage_worker.abort();
    if let Some(mut rt) = lock_or_recover(&runtime).take() {
        rt.flush();
    }
    res
}

pub async fn run_stdio_plugin(cfg_path: Option<&Path>) -> Result<(), String> {
    run_plugin_io(tokio::io::stdin(), tokio::io::stdout(), cfg_path).await
}

pub fn stats(path: &Path) -> Result<String, String> {
    let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (mut n, mut tok, mut cost, mut kinds) =
        (0u64, [0u64; 4], 0.0f64, BTreeMap::<String, u64>::new());
    let (mut cnt, mut sum, mut l) = ([(0u64, 0u64); 3], [(0u64, 0u64); 2], Vec::new());
    let ks = ["tokens_in", "tokens_out", "tokens_thought", "tokens_cached"];
    for ln in BufReader::new(f).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&ln) else { continue };
        n += 1;
        let kind = v["kind"].as_str().unwrap_or("?");
        *kinds.entry(kind.into()).or_default() += 1;
        (0..4).for_each(|i| tok[i] += v[ks[i]].as_u64().unwrap_or(0));
        cost += v["cost_usd"].as_f64().filter(|c| c.is_finite() && *c >= 0.0).unwrap_or(0.0);
        let (idx, err, lk) = match kind {
            EVENT_STEP_DONE | EVENT_MODEL_ERROR => (0, kind == EVENT_MODEL_ERROR, "ttft_ms"),
            EVENT_MODEL_JUDGE_COMPLETED | EVENT_MODEL_ADVISOR_COMPLETED => {
                (0, v["error"].is_string(), "ttft_ms")
            }
            EVENT_TOOL_DONE => (1, v["ok"].as_bool() == Some(false), "tool_ms"),
            EVENT_TURN_DONE => (2, v["status"].as_str().is_some_and(|s| s != "completed"), ""),
            _ => continue,
        };
        cnt[idx] = (cnt[idx].0 + 1, cnt[idx].1 + u64::from(err));
        l.extend(v["model_ms"].as_u64().filter(|_| idx == 0));
        if let (true, Some(x)) = (idx < 2, v[lk].as_u64()) {
            sum[idx] = (sum[idx].0 + x, sum[idx].1 + 1);
        }
    }
    let avg = |(s, c)| if c == 0 { "n/a".into() } else { format!("{:.0}ms", s as f64 / c as f64) };
    let grp = |(c, e)| {
        format!(
            "{c} errors={e}/{c} ({:.1}%)",
            if c == 0 { 0.0 } else { e as f64 * 100.0 / c as f64 }
        )
    };
    l.sort_unstable();
    let p95 =
        l.get(l.len().saturating_sub(1) * 95 / 100).map_or("n/a".into(), |x| format!("{x}ms"));
    let ttft = if sum[0].1 == 0 { String::new() } else { format!(" ttft_avg={}", avg(sum[0])) };
    let m_avg = avg((l.iter().copied().sum(), l.len() as u64));
    Ok(format!(
        "events={n} tokens_in={} tokens_out={} tokens_thought={} tokens_cached={} cost_usd={cost:.6} kinds={kinds:?}\nmodel: calls={} latency_avg={m_avg} latency_p95={p95}{ttft} | tools: calls={} latency_avg={} | turns: total={}",
        tok[0], tok[1], tok[2], tok[3], grp(cnt[0]), grp(cnt[1]), avg(sum[1]), grp(cnt[2])
    ))
}
