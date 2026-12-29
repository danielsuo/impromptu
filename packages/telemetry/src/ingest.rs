//! Store-scoped token & request usage ingestion (`traces.db` records, plus
//! `<store_dir>/trajectories/*/*.jsonl` and `<store_dir>/telemetry.jsonl` strictly scoped
//! to agents registered in that store's `agents` table).

use crate::usage::usage_from_payload;
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;
use std::time::UNIX_EPOCH;

pub const MAX_TRACE_SCAN_ROWS: usize = 200_000;
const MAX_TELEMETRY_BYTES: u64 = 128 * 1024 * 1024;
const MAX_BLOB_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSample {
    pub created_at: i64,
    pub agent_id: String,
    pub model: String,
    pub requests: u64,
    pub tokens_in: u64,
    pub tokens_cached: u64,
    pub tokens_out: u64,
    pub tokens_thought: u64,
    pub latency_ms: Option<u64>,
    pub errors_429: u64,
}

pub trait TraceUsageSource {
    fn created_at(&self) -> i64;
    fn agent_id(&self) -> &str;
    fn kind(&self) -> &str;
    fn payload(&self) -> &Value;
}

#[derive(Clone, Copy, Debug)]
pub struct TraceRecord<'a> {
    pub created_at: i64,
    pub agent_id: &'a str,
    pub kind: &'a str,
    pub payload: &'a Value,
}

impl TraceUsageSource for TraceRecord<'_> {
    fn created_at(&self) -> i64 {
        self.created_at
    }
    fn agent_id(&self) -> &str {
        self.agent_id
    }
    fn kind(&self) -> &str {
        self.kind
    }
    fn payload(&self) -> &Value {
        self.payload
    }
}

fn opt_trimmed(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn file_key(path: &Path) -> Option<((u64, u128), i64)> {
    let meta = fs::metadata(path).ok().filter(fs::Metadata::is_file)?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    Some((
        (meta.len(), mtime.map_or(0, |d| d.as_nanos())),
        mtime.map_or(0, |d| d.as_millis() as i64),
    ))
}

fn read_latency_ms(payload: &Value) -> Option<u64> {
    ["ms", "latency_ms", "model_ms"]
        .iter()
        .find_map(|k| payload.get(*k).and_then(Value::as_u64))
        .or_else(|| payload.pointer("/reply/ms").and_then(Value::as_u64))
        .or_else(|| payload.get("ttft_ms").and_then(Value::as_u64))
}

fn is_429_text(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    !low.is_empty() && ["429", "rate limit", "quota", "exhausted"].iter().any(|k| low.contains(k))
}

fn is_429_entry(kind: &str, payload: &Value) -> bool {
    if payload.get("is_429").and_then(Value::as_bool) == Some(true)
        || payload.get("status").and_then(Value::as_u64) == Some(429)
        || payload.get("code").and_then(Value::as_u64) == Some(429)
    {
        return true;
    }
    let err_str = payload
        .get("error")
        .and_then(|v| v.as_str().map(str::to_string).or_else(|| Some(v.to_string())))
        .unwrap_or_default();
    (kind == "model.error" || kind == "step.done") && is_429_text(&err_str)
}

fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw.trim()).ok().map(|dt| dt.timestamp_millis())
}

fn epoch_to_ms(n: i64) -> i64 {
    if n > 1_000_000_000_000 {
        n
    } else {
        n * 1000
    }
}

fn parse_abs_ts_ms(val: &Value) -> Option<i64> {
    if let Some(n) = val.get("ts_ms").and_then(Value::as_i64).filter(|&n| n > 1_000_000_000_000) {
        return Some(n);
    }
    if let Some(n) = val.get("created_at").and_then(Value::as_i64) {
        return Some(epoch_to_ms(n));
    }
    if let Some(n) = val.get("epoch_secs").and_then(Value::as_i64) {
        return Some(n * 1000);
    }
    match val.get("ts") {
        Some(Value::Number(num)) => num.as_i64().map(epoch_to_ms),
        Some(Value::String(s)) => {
            s.trim().parse::<i64>().ok().map(epoch_to_ms).or_else(|| parse_rfc3339_ms(s))
        }
        _ => None,
    }
}

fn sample_from_payload(
    created_at: i64,
    agent_id: String,
    fallback_model: Option<&str>,
    payload: &Value,
    errors_429: u64,
) -> UsageSample {
    let u = usage_from_payload(payload);
    UsageSample {
        created_at,
        agent_id,
        model: u
            .model
            .or_else(|| fallback_model.map(str::to_string))
            .unwrap_or_else(|| "unknown".into()),
        requests: 1,
        tokens_in: u.tokens_in,
        tokens_cached: u.tokens_cached,
        tokens_out: u.tokens_out,
        tokens_thought: u.tokens_thought,
        latency_ms: read_latency_ms(payload),
        errors_429,
    }
}

fn agent_from_traj_filename(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("unknown");
    let parts: Vec<&str> = stem.rsplitn(3, '-').collect();
    if parts.len() == 3
        && parts[0].chars().all(|c| c.is_ascii_digit())
        && parts[1].chars().all(|c| c.is_ascii_digit())
    {
        return parts[2].to_string();
    }
    stem.to_string()
}

fn resolve_traj_output(output: Option<&Value>, blobs_dir: Option<&Path>) -> Option<Value> {
    let out = output?;
    if let Some(hash) = out.get("$blob").and_then(Value::as_str) {
        let p = blobs_dir?.join(hash);
        if fs::metadata(&p).ok()?.len() > MAX_BLOB_BYTES {
            return None;
        }
        return fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok());
    }
    Some(out.clone())
}

type TrajectoryTurnSample =
    (UsageSample, Option<String>, Option<String>, Option<impromptu_core::agent::TokenJob>);

fn parse_trajectory_file(
    path: &Path,
    blobs_dir: Option<&Path>,
    mtime_ms: i64,
    store_agents: &HashSet<String>,
    managed_sessions: &HashSet<String>,
) -> Option<Vec<TrajectoryTurnSample>> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut line = String::new();
    let (mut header_agent, mut header_model, mut header_session, mut header_trace) =
        (None, None, None, None);
    if reader.read_line(&mut line).ok().is_some_and(|n| n > 0) {
        if let Ok(hdr) = serde_json::from_str::<Value>(&line) {
            header_model =
                opt_trimmed(hdr.pointer("/header/init_state/plugin_state/model_hint/model"));
            header_agent = opt_trimmed(
                hdr.pointer("/header/agent").or_else(|| hdr.pointer("/header/init_state/agent")),
            );
            header_session = opt_trimmed(
                hdr.pointer("/header/session_id")
                    .or_else(|| hdr.pointer("/header/init_state/session_id")),
            );
            header_trace = opt_trimmed(
                hdr.pointer("/header/trace_id")
                    .or_else(|| hdr.pointer("/header/init_state/trace_id")),
            );
        }
    }
    let file_stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if header_session.as_deref().is_some_and(|s| managed_sessions.contains(s))
        || header_trace.as_deref().is_some_and(|s| managed_sessions.contains(s))
        || (!file_stem.is_empty() && managed_sessions.contains(file_stem))
    {
        return None;
    }
    let parent_agent = path
        .parent()
        .and_then(|d| d.file_name())
        .and_then(|s| s.to_str())
        .filter(|name| store_agents.contains(*name))
        .map(str::to_string);
    let default_agent =
        header_agent.or(parent_agent).unwrap_or_else(|| agent_from_traj_filename(path));
    if !store_agents.contains(&default_agent) {
        return None;
    }

    let (mut pending, mut max_rel_ms) = (Vec::new(), 0i64);
    loop {
        line.clear();
        if reader.read_line(&mut line).ok().unwrap_or(0) == 0 {
            break;
        }
        if !line.contains("\"model\"") {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(&line) else { continue };
        if val.get("kind").and_then(Value::as_str) != Some("model") {
            continue;
        }
        let abs_ts = parse_abs_ts_ms(&val);
        let rel_ms = val.get("ts_ms").and_then(Value::as_i64).unwrap_or(0);
        if abs_ts.is_none() {
            max_rel_ms = max_rel_ms.max(rel_ms);
        }
        let agent = opt_trimmed(val.get("agent").or_else(|| val.get("agent_id")))
            .unwrap_or_else(|| default_agent.clone());
        let model =
            opt_trimmed(val.pointer("/plugin_state/model_hint/model").or_else(|| val.get("model")))
                .or_else(|| header_model.clone());
        let line_sid = opt_trimmed(val.get("session_id"));
        let line_tid = opt_trimmed(val.get("trace_id")).or_else(|| header_trace.clone());
        if line_sid.as_deref().is_some_and(|s| managed_sessions.contains(s))
            || line_tid.as_deref().is_some_and(|s| managed_sessions.contains(s))
        {
            continue;
        }
        let Some(out_val) = resolve_traj_output(val.get("output"), blobs_dir) else { continue };
        let (ok_val, is_429) = if let Some(ok) = out_val.get("Ok") {
            (ok, false)
        } else if let Some(err) = out_val.get("Err") {
            let err_txt = err.as_str().map(str::to_string).unwrap_or_else(|| err.to_string());
            if !is_429_text(&err_txt) {
                continue;
            }
            (err, true)
        } else {
            continue;
        };
        let meta = backfill_meta_from_payload(ok_val);
        let mut dedup_key = meta.dedup_key;
        let provider_request_id = meta.provider_request_id;
        let token_job = meta.token_job.or_else(|| parse_token_job_opt(val.get("token_job")));
        let sample = sample_from_payload(0, agent, model.as_deref(), ok_val, u64::from(is_429));
        let has_tokens = sample.tokens_in > 0 || sample.tokens_out > 0 || sample.tokens_thought > 0;
        if is_429 || !has_tokens {
            dedup_key = None;
        } else if dedup_key.is_none() {
            if let Some(tid) = line_tid.as_deref() {
                let turn_n = val.get("turn").and_then(Value::as_u64).unwrap_or(0);
                let step_n = val.get("step").and_then(Value::as_u64).unwrap_or(0);
                dedup_key = Some(format!("turn:{tid}:{turn_n}:{step_n}"));
            }
        }
        pending.push((abs_ts, rel_ms, sample, dedup_key, provider_request_id, token_job));
    }
    Some(
        pending
            .into_iter()
            .map(|(abs_ts, rel_ms, mut s, dk, prid, tj)| {
                s.created_at = abs_ts.unwrap_or_else(|| (mtime_ms - (max_rel_ms - rel_ms)).max(0));
                (s, dk, prid, tj)
            })
            .collect(),
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileLineCursor {
    pub size: u64,
    pub mtime_ns: u128,
    pub lines_read: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBackfillCursor {
    pub trace_seq: u64,
    pub telemetry_offset: u64,
    pub telemetry_size: u64,
    pub traj_files: BTreeMap<String, FileLineCursor>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BackfillSample {
    pub id: String,
    pub source: &'static str,
    pub sample: UsageSample,
    pub tokens_cache_write: u64,
    pub cost_usd: Option<f64>,
    pub cost_source: Option<String>,
    pub dedup_key: Option<String>,
    pub provider_request_id: Option<String>,
    pub token_job: Option<impromptu_core::agent::TokenJob>,
}

fn parse_token_job_opt(v: Option<&Value>) -> Option<impromptu_core::agent::TokenJob> {
    opt_trimmed(v).and_then(|s| impromptu_core::agent::TokenJob::parse(&s).ok())
}

struct BackfillPayloadMeta {
    cache_write: u64,
    cost_usd: Option<f64>,
    cost_source: Option<String>,
    dedup_key: Option<String>,
    provider_request_id: Option<String>,
    token_job: Option<impromptu_core::agent::TokenJob>,
}

fn backfill_meta_from_payload(payload: &Value) -> BackfillPayloadMeta {
    let u = usage_from_payload(payload);
    let cost_usd =
        payload.get("cost_usd").and_then(Value::as_f64).filter(|c| c.is_finite() && *c >= 0.0);
    let cost_source = opt_trimmed(payload.get("cost_source"));
    let dedup_key = opt_trimmed(payload.get("dedup_key").or_else(|| payload.get("turn_call_id")));
    let provider_request_id = opt_trimmed(
        payload
            .get("provider_request_id")
            .or_else(|| payload.get("request_id"))
            .or_else(|| payload.get("x_request_id"))
            .or_else(|| payload.pointer("/reply/provider_request_id"))
            .or_else(|| payload.pointer("/reply/request_id")),
    );
    let token_job = parse_token_job_opt(payload.get("token_job"));
    BackfillPayloadMeta {
        cache_write: u
            .tokens_cache_write_5m
            .saturating_add(u.tokens_cache_write_1h)
            .saturating_add(u.tokens_cache_write_other),
        cost_usd,
        cost_source,
        dedup_key,
        provider_request_id,
        token_job,
    }
}

fn scan_telemetry_incremental(
    store_dir: &Path,
    store_agents: &HashSet<String>,
    managed_sessions: &HashSet<String>,
    cursor: &UsageBackfillCursor,
    next: &mut UsageBackfillCursor,
) -> Vec<BackfillSample> {
    if store_agents.is_empty() {
        return Vec::new();
    }
    let path = store_dir.join("telemetry.jsonl");
    let Some((key, _)) = file_key(&path).filter(|(k, _)| k.0 <= MAX_TELEMETRY_BYTES) else {
        return Vec::new();
    };
    let file_size = key.0;
    let start_offset =
        if file_size < cursor.telemetry_offset { 0 } else { cursor.telemetry_offset };
    if file_size == start_offset {
        next.telemetry_offset = start_offset;
        next.telemetry_size = file_size;
        return Vec::new();
    }
    let Ok(mut file) = File::open(&path) else { return Vec::new() };
    if file.seek(SeekFrom::Start(start_offset)).is_err() {
        return Vec::new();
    }
    let mut reader = BufReader::new(file);
    let mut offset = start_offset;
    let mut line = String::new();
    let mut out = Vec::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).ok().unwrap_or(0);
        if n == 0 {
            break;
        }
        let line_off = offset;
        offset = offset.saturating_add(n as u64);
        if line.contains("\"agent\"")
            && (line.contains("\"step.done\"") || line.contains("\"model.error\""))
        {
            if let Ok(val) = serde_json::from_str::<Value>(&line) {
                let kind = val.get("kind").and_then(Value::as_str).unwrap_or("");
                if matches!(kind, "step.done" | "model.error") {
                    if kind == "step.done" && val.get("error").is_some_and(|v| !v.is_null()) {
                        continue;
                    }
                    if let (Some(agent), Some(ts_ms)) = (
                        opt_trimmed(val.get("agent").or_else(|| val.get("agent_id"))),
                        parse_abs_ts_ms(&val),
                    ) {
                        let session_id = opt_trimmed(val.get("session_id"));
                        let trace_id = opt_trimmed(val.get("trace_id"));
                        if session_id.as_deref().is_some_and(|s| managed_sessions.contains(s))
                            || trace_id.as_deref().is_some_and(|s| managed_sessions.contains(s))
                        {
                            continue;
                        }
                        if store_agents.contains(&agent) {
                            let sample = sample_from_payload(
                                ts_ms,
                                agent,
                                None,
                                &val,
                                u64::from(is_429_entry(kind, &val)),
                            );
                            let BackfillPayloadMeta {
                                cache_write: cw,
                                cost_usd,
                                cost_source,
                                mut dedup_key,
                                provider_request_id,
                                token_job,
                            } = backfill_meta_from_payload(&val);
                            let has_tokens = sample.tokens_in > 0
                                || sample.tokens_out > 0
                                || sample.tokens_thought > 0
                                || cw > 0;
                            if sample.errors_429 > 0 || !has_tokens {
                                dedup_key = None;
                            } else if dedup_key.is_none() {
                                if let Some(tid) = trace_id.as_deref() {
                                    let turn_n =
                                        val.get("turn").and_then(Value::as_u64).unwrap_or(0);
                                    let step_n =
                                        val.get("step").and_then(Value::as_u64).unwrap_or(0);
                                    dedup_key = Some(format!("turn:{tid}:{turn_n}:{step_n}"));
                                }
                            }
                            out.push(BackfillSample {
                                id: format!("tel:{line_off}"),
                                source: "backfill_telemetry",
                                sample,
                                tokens_cache_write: cw,
                                cost_usd,
                                cost_source,
                                dedup_key,
                                provider_request_id,
                                token_job,
                            });
                        }
                    }
                }
            }
        }
    }
    next.telemetry_offset = offset;
    next.telemetry_size = file_size;
    out
}

fn scan_trajectories_incremental(
    store_dir: &Path,
    store_agents: &HashSet<String>,
    managed_sessions: &HashSet<String>,
    cursor: &UsageBackfillCursor,
    next: &mut UsageBackfillCursor,
) -> Vec<BackfillSample> {
    if store_agents.is_empty() {
        return Vec::new();
    }
    let traj_root = store_dir.join("trajectories");
    let Ok(sub_dirs) = fs::read_dir(&traj_root) else { return Vec::new() };
    let blobs_dir = store_dir.join("blobs");
    let blobs_opt = blobs_dir.is_dir().then_some(blobs_dir.as_path());
    let mut out = Vec::new();
    for sub_path in sub_dirs.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        let Ok(files) = fs::read_dir(&sub_path) else { continue };
        for p in files
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
        {
            let Some((key, mtime_ms)) = file_key(&p) else { continue };
            let rel = p
                .strip_prefix(&traj_root)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| p.to_string_lossy().into_owned());
            if let Some(prev) = cursor.traj_files.get(&rel) {
                if prev.size == key.0 && prev.mtime_ns == key.1 {
                    continue;
                }
            }
            let skip_items = cursor
                .traj_files
                .get(&rel)
                .filter(|prev| key.0 >= prev.size)
                .map_or(0, |prev| prev.lines_read);
            let Some(parsed) =
                parse_trajectory_file(&p, blobs_opt, mtime_ms, store_agents, managed_sessions)
            else {
                continue;
            };
            let total_items = parsed.len();
            for (idx, (s, dedup_key, provider_request_id, token_job)) in
                parsed.into_iter().enumerate().skip(skip_items)
            {
                if store_agents.contains(&s.agent_id) {
                    out.push(BackfillSample {
                        id: format!("traj:{rel}:{idx}"),
                        source: "backfill_traj",
                        sample: s,
                        tokens_cache_write: 0,
                        cost_usd: None,
                        cost_source: None,
                        dedup_key,
                        provider_request_id,
                        token_job,
                    });
                }
            }
            next.traj_files.insert(
                rel,
                FileLineCursor { size: key.0, mtime_ns: key.1, lines_read: total_items },
            );
        }
    }
    out
}

pub fn collect_usage_samples_incremental<T: TraceUsageSource>(
    store_path: &Path,
    store_agents: &HashSet<String>,
    agent_models: &HashMap<String, String>,
    trace_entries: &[(u64, T)],
    cursor: &UsageBackfillCursor,
) -> (Vec<BackfillSample>, UsageBackfillCursor) {
    collect_usage_samples_incremental_with_managed(
        store_path,
        store_agents,
        agent_models,
        trace_entries,
        cursor,
        &HashSet::new(),
    )
}

pub fn collect_usage_samples_incremental_with_managed<T: TraceUsageSource>(
    store_path: &Path,
    store_agents: &HashSet<String>,
    agent_models: &HashMap<String, String>,
    trace_entries: &[(u64, T)],
    cursor: &UsageBackfillCursor,
    managed_sessions: &HashSet<String>,
) -> (Vec<BackfillSample>, UsageBackfillCursor) {
    let raw_store = store_path.to_string_lossy();
    let local_store_dir = (!impromptu_core::state::is_remote_store_target(&raw_store)
        && !impromptu_core::state::is_memory_target(&raw_store))
        .then(|| store_path.parent().unwrap_or_else(|| Path::new(".")));
    let mut next = cursor.clone();
    let mut out = Vec::new();
    let mut prior_budget: HashMap<(i64, String, u64, u64), usize> = HashMap::new();

    let mut trace_batch = Vec::new();
    for (seq, entry) in trace_entries {
        if *seq <= cursor.trace_seq {
            continue;
        }
        next.trace_seq = next.trace_seq.max(*seq);
        if !matches!(entry.kind(), "step.done" | "model.error") {
            continue;
        }
        if entry.kind() == "step.done" && entry.payload().get("error").is_some_and(|v| !v.is_null())
        {
            continue;
        }
        if !store_agents.is_empty() && !store_agents.contains(entry.agent_id()) {
            continue;
        }
        if opt_trimmed(entry.payload().get("session_id"))
            .as_deref()
            .is_some_and(|s| managed_sessions.contains(s))
            || opt_trimmed(entry.payload().get("trace_id"))
                .as_deref()
                .is_some_and(|s| managed_sessions.contains(s))
        {
            continue;
        }
        let sample = sample_from_payload(
            entry.created_at(),
            entry.agent_id().to_string(),
            agent_models.get(entry.agent_id()).map(String::as_str),
            entry.payload(),
            u64::from(is_429_entry(entry.kind(), entry.payload())),
        );
        let BackfillPayloadMeta {
            cache_write: cw,
            cost_usd,
            cost_source,
            mut dedup_key,
            provider_request_id,
            token_job,
        } = backfill_meta_from_payload(entry.payload());
        let has_tokens =
            sample.tokens_in > 0 || sample.tokens_out > 0 || sample.tokens_thought > 0 || cw > 0;
        if sample.errors_429 > 0 || !has_tokens {
            dedup_key = None;
        } else if dedup_key.is_none() {
            if let Some(tid) = opt_trimmed(entry.payload().get("trace_id")) {
                let turn_n = entry.payload().get("turn").and_then(Value::as_u64).unwrap_or(0);
                let step_n = entry.payload().get("step").and_then(Value::as_u64).unwrap_or(0);
                dedup_key = Some(format!("turn:{tid}:{turn_n}:{step_n}"));
            }
        }
        trace_batch.push(BackfillSample {
            id: format!("trace:{seq}"),
            source: "backfill_trace",
            sample,
            tokens_cache_write: cw,
            cost_usd,
            cost_source,
            dedup_key,
            provider_request_id,
            token_job,
        });
    }
    let (traj_batch, tel_batch) = match local_store_dir {
        Some(store_dir) => (
            scan_trajectories_incremental(
                store_dir,
                store_agents,
                managed_sessions,
                cursor,
                &mut next,
            ),
            scan_telemetry_incremental(
                store_dir,
                store_agents,
                managed_sessions,
                cursor,
                &mut next,
            ),
        ),
        None => (Vec::new(), Vec::new()),
    };

    for layer in [trace_batch, traj_batch, tel_batch] {
        let mut next_add: HashMap<(i64, String, u64, u64), usize> = HashMap::new();
        for mut item in layer {
            // Only deduplicate historical offline layers when tokens > 0 (never zero-token / 429 bursts).
            if item.sample.tokens_in > 0 || item.sample.tokens_out > 0 {
                let key = (
                    item.sample.created_at / 1000,
                    item.sample.agent_id.clone(),
                    item.sample.tokens_in,
                    item.sample.tokens_out,
                );
                if let Some(cnt) = prior_budget.get_mut(&key).filter(|c| **c > 0) {
                    *cnt -= 1;
                    continue;
                }
                *next_add.entry(key).or_insert(0) += 1;
            }
            if item.sample.model.is_empty() || item.sample.model == "unknown" {
                if let Some(m) = agent_models.get(&item.sample.agent_id) {
                    item.sample.model = m.clone();
                }
            }
            out.push(item);
        }
        for (k, v) in next_add {
            *prior_budget.entry(k).or_insert(0) += v;
        }
    }
    (out, next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_rfc3339_offsets_and_fractional_ms() {
        let z = parse_rfc3339_ms("2026-12-02T01:42:38.500Z").unwrap();
        let plus = parse_rfc3339_ms("2026-12-02T01:42:38.500+00:00").unwrap();
        let minus = parse_rfc3339_ms("2026-12-01T17:42:38.500-08:00").unwrap();
        assert_eq!(z, plus);
        assert_eq!(z, minus);
    }

    #[test]
    fn scopes_trajectories_and_telemetry_to_store_agents_and_dedups_without_usage_store_leak() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("store.db");
        let now_ms = 1_764_640_000_000i64;
        let min_sec = ((now_ms / 60_000) * 60_000) / 1000;

        let p_w1 = json!({"model": "m-w1", "tokens_in": 100, "tokens_out": 20});
        let p_chat =
            json!({"model": "m-chat", "tokens_in": 300, "tokens_cached": 100, "tokens_out": 50});
        let trace_entries = vec![
            (
                1u64,
                TraceRecord {
                    created_at: now_ms,
                    agent_id: "worker1",
                    kind: "step.done",
                    payload: &p_w1,
                },
            ),
            (
                2u64,
                TraceRecord {
                    created_at: now_ms,
                    agent_id: "chat",
                    kind: "step.done",
                    payload: &p_chat,
                },
            ),
        ];

        fs::write(
            dir.path().join("usage_store.json"),
            serde_json::to_vec(&json!({
                "minute_buckets": {
                    min_sec.to_string(): {
                        "ext13\0m-pro": { "agent": "ext13", "model": "m-pro", "requests": 9, "in_tok": 9000, "out_tok": 900 }
                    }
                },
                "events": [
                    { "ts_ms": now_ms + 5_000, "agent": "ext99", "model": "m-ev", "input_tokens": 500, "output_tokens": 40 }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let traj_day = dir.path().join("trajectories").join("2026-12-02");
        let traj_w2 = dir.path().join("trajectories").join("worker2");
        fs::create_dir_all(&traj_day).unwrap();
        fs::create_dir_all(&traj_w2).unwrap();
        fs::write(
            traj_day.join("worker5-1234-1.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"header": {"init_state": {"plugin_state": {"model_hint": {"model": "m-traj"}}}}}),
                json!({"kind": "model", "ts_ms": 1500, "output": {"Ok": {"tokens_in": 700, "tokens_cached": 200, "tokens_out": 80, "tokens_thought": 20, "ms": 310}}})
            ),
        )
        .unwrap();
        fs::write(
            traj_w2.join("sess-1.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"header": {"init_state": {"plugin_state": {"model_hint": {"model": "m-w2"}}}}}),
                json!({"kind": "model", "ts_ms": 1800, "output": {"Ok": {"tokens_in": 450, "tokens_out": 45, "ms": 120}}})
            ),
        )
        .unwrap();
        fs::write(
            traj_day.join("ext-9999-1.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"header": {"init_state": {"plugin_state": {"model_hint": {"model": "m-leak"}}}}}),
                json!({"kind": "model", "ts_ms": 2000, "output": {"Ok": {"tokens_in": 9999, "tokens_out": 999}}})
            ),
        )
        .unwrap();

        fs::write(
            dir.path().join("telemetry.jsonl"),
            format!(
                "{}\n{}\n{}\n{}\n",
                json!({"kind": "step.done", "agent": "worker4", "model": "m-tel", "ts_ms": now_ms + 7_000, "tokens_in": 600, "tokens_out": 60}),
                json!({"kind": "step.done", "agent": "ext13", "model": "m-leak", "ts_ms": now_ms + 7_500, "tokens_in": 8888, "tokens_out": 888}),
                json!({"kind": "step.done", "ts_ms": now_ms + 8_000, "tokens_in": 9999, "tokens_out": 999}),
                json!({"kind": "step.done", "agent": "worker1", "model": "m-w1", "ts_ms": now_ms, "tokens_in": 100, "tokens_out": 20}),
            ),
        )
        .unwrap();

        let store_agents: HashSet<String> = ["worker1", "worker2", "worker4", "worker5", "chat"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let models = HashMap::new();
        let (samples, _) = collect_usage_samples_incremental(
            &store_path,
            &store_agents,
            &models,
            &trace_entries,
            &UsageBackfillCursor::default(),
        );

        let by_ag: HashMap<String, (u64, u64)> =
            samples.iter().fold(HashMap::new(), |mut m, item| {
                let s = &item.sample;
                let e = m.entry(s.agent_id.clone()).or_insert((0, 0));
                e.0 += s.requests;
                e.1 += s.tokens_in;
                m
            });
        assert_eq!(by_ag.get("worker1"), Some(&(1, 100)));
        assert_eq!(by_ag.get("worker2"), Some(&(1, 450)));
        assert_eq!(by_ag.get("worker4"), Some(&(1, 600)));
        assert_eq!(by_ag.get("worker5"), Some(&(1, 700)));
        assert_eq!(by_ag.get("chat"), Some(&(1, 300)));
        assert!(!by_ag.contains_key("ext"));
        assert!(!by_ag.contains_key("ext13"));
        assert!(!by_ag.contains_key("ext99"));
        assert!(!by_ag.contains_key("unknown"));
    }

    #[test]
    fn preserves_same_second_identical_token_retries_within_same_source() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("store.db");
        let err_payload = json!({"model": "m-p", "status": 429});
        let trace_entries = vec![
            (
                1u64,
                TraceRecord {
                    created_at: 1000,
                    agent_id: "retry-ag",
                    kind: "model.error",
                    payload: &err_payload,
                },
            ),
            (
                2u64,
                TraceRecord {
                    created_at: 1000,
                    agent_id: "retry-ag",
                    kind: "model.error",
                    payload: &err_payload,
                },
            ),
        ];

        let store_agents: HashSet<String> = ["retry-ag".to_string()].into_iter().collect();
        let models = HashMap::new();
        let (samples, _) = collect_usage_samples_incremental(
            &store_path,
            &store_agents,
            &models,
            &trace_entries,
            &UsageBackfillCursor::default(),
        );
        assert_eq!(samples.len(), 2);
        assert_eq!(samples.iter().map(|item| item.sample.errors_429).sum::<u64>(), 2);
    }

    #[test]
    fn incremental_backfill_tracks_cursors_and_skips_unchanged_sources() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("store.db");
        let now_ms = 1_764_640_000_000i64;
        let traj_dir = dir.path().join("trajectories").join("w1");
        fs::create_dir_all(&traj_dir).unwrap();
        let traj_file = traj_dir.join("s1.jsonl");
        fs::write(
            &traj_file,
            format!(
                "{}\n{}\n",
                json!({"header": {"init_state": {"plugin_state": {"model_hint": {"model": "m-traj"}}}}}),
                json!({"kind": "model", "ts_ms": 1500, "output": {"Ok": {"tokens_in": 300, "tokens_out": 30}}})
            ),
        )
        .unwrap();
        let tel_file = dir.path().join("telemetry.jsonl");
        fs::write(
            &tel_file,
            format!(
                "{}\n",
                json!({"kind": "step.done", "agent": "w2", "model": "m-tel", "ts_ms": now_ms + 1000, "tokens_in": 400, "tokens_out": 40}),
            ),
        )
        .unwrap();
        let p_t1 = json!({"model": "m-tr", "tokens_in": 200, "tokens_out": 20});
        let trace_entries = vec![(
            10u64,
            TraceRecord { created_at: now_ms, agent_id: "w1", kind: "step.done", payload: &p_t1 },
        )];
        let agents: HashSet<String> = ["w1", "w2"].into_iter().map(str::to_string).collect();
        let models = HashMap::new();

        let (first, c1) = collect_usage_samples_incremental(
            &store_path,
            &agents,
            &models,
            &trace_entries,
            &UsageBackfillCursor::default(),
        );
        assert_eq!(first.len(), 3);
        assert_eq!(c1.trace_seq, 10);
        assert!(c1.telemetry_offset > 0);
        assert_eq!(c1.traj_files.len(), 1);

        // Re-run with same inputs -> zero items emitted.
        let (second, c2) =
            collect_usage_samples_incremental(&store_path, &agents, &models, &trace_entries, &c1);
        assert!(second.is_empty());
        assert_eq!(c2, c1);

        // Append one new telemetry line + one new trace seq -> only the 2 new items emitted.
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(&tel_file).unwrap();
        writeln!(
            f,
            "{}",
            json!({"kind": "step.done", "agent": "w2", "model": "m-tel", "ts_ms": now_ms + 5000, "tokens_in": 500, "tokens_out": 50})
        )
        .unwrap();
        let trace_entries2 = vec![
            (
                10u64,
                TraceRecord {
                    created_at: now_ms,
                    agent_id: "w1",
                    kind: "step.done",
                    payload: &p_t1,
                },
            ),
            (
                11u64,
                TraceRecord {
                    created_at: now_ms + 6000,
                    agent_id: "w1",
                    kind: "step.done",
                    payload: &p_t1,
                },
            ),
        ];
        let (third, c3) =
            collect_usage_samples_incremental(&store_path, &agents, &models, &trace_entries2, &c2);
        assert_eq!(third.len(), 2);
        assert_eq!(c3.trace_seq, 11);
        assert!(c3.telemetry_offset > c2.telemetry_offset);
    }
}
