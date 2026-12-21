//! Non-native telemetry runtime (`Console`, `Telemetry`, `JsonlOutput`), typed [`usage`] tracking,
//! `stats()` summary, and `impromptu-telemetry` NDJSON plugin runner.

pub mod backfill;
pub mod contract;
pub mod ingest;
pub mod query;
pub mod rollups;
pub mod usage;
pub mod usage_store;
pub mod views;

use chrono::Utc;
use contract::{
    declared_callbacks, parse_null_default, usage_table_decl, TelemetryIoStdoutPayload,
    TelemetryJsonlEvent, TelemetryPluginConfig, CONFIG_SECTION, EVENT_APP_SHUTDOWN,
    EVENT_IO_STDOUT, EVENT_MODEL_CHUNK, EVENT_MODEL_ERROR, EVENT_MODEL_THOUGHT, EVENT_STEP_DONE,
    EVENT_TOOL_DONE, EVENT_TURN_DENIED, EVENT_TURN_DONE, EVENT_TURN_START, PLUGIN_NAME,
    PLUGIN_VERSION, TABLE_MODELS, TABLE_USAGE,
};
use impromptu_core::config::{opt_trimmed, resolve_path, state_dir, try_load_config_section};
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{EmitMsg, EventParams, PluginPeerSlot};
use impromptu_turn::plugin::{EventHandleResult, PluginBuilder};
use impromptu_store::rpc::{
    StoreTableFormat, StoreTableGetParams, StoreTablePutParams, METHOD_STORE_TABLE_GET,
    METHOD_STORE_TABLE_PUT,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::io::{AsyncRead, AsyncWrite};
pub use usage::{
    reply_usage, set_reply_usage, usage_from_map, usage_from_value, write_usage_meta, CostSnapshot,
    CostSource, Usage, UsageAccumulator,
};
pub use usage_store::{
    append_usage_batch, append_usage_record, build_step_usage_record, ensure_usage_tables,
    migrate_legacy_usage_from_primary, prune_usage_records, query_usage_window, telemetry_store,
    UsageQuery, UsageRecord, MAX_USAGE_QUERY_LIMIT,
};
pub const TELEMETRY_DB_FILENAME: &str = "telemetry.db";

/// Resolves the sibling `telemetry.db` path adjacent to a Store file path.
pub fn telemetry_db_path_for_store(store_path: &Path) -> PathBuf {
    impromptu_core::config::sibling_db_path_for_store(store_path, TELEMETRY_DB_FILENAME)
}

pub use backfill::{
    backfill_usage_to_store, backfill_usage_to_store_with_models, cursor_path,
    load_backfill_cursor, save_backfill_cursor, BackfillModelMeta,
};
pub use query::{ModelMetaLookup, UsageGroupBy};
pub use rollups::{
    build_slot_and_endpoint_rollups, build_slot_and_endpoint_rollups_with_buckets,
    project_quota_bucket_rollups, RollupBundle, COARSE_QUOTA_STALE_AFTER_MS,
    DEFAULT_QUOTA_STALE_AFTER_MS,
};
pub use views::{
    agent_effective_model, agent_model_map, live_store_agent_working, summarize_store_usage,
    QuotaWindow, StoreUsageQuery, StoreUsageReport,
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
                    out.push((format!("[{}] #{turn}.{s} thought: {}", self.prefix, clip(&taken)), true));
                }
                if let (true, Some(ft)) = (
                    kind == EVENT_TURN_DONE,
                    p["final_text"].as_str().filter(|s| !s.is_empty()),
                ) {
                    let red = redact_secrets(ft);
                    out.push((
                        format!("[{}] #{turn}: {}", self.prefix, clip(red.lines().next().unwrap_or(""))),
                        true,
                    ));
                }
            }
            EVENT_TURN_START => {
                let s = p["event"]["payload"]["text"].as_str().or(p["user_input"].as_str());
                let red = s.map(redact_secrets);
                out.push((
                    format!("[{}] {}", self.prefix, red.as_deref().unwrap_or("").lines().next().unwrap_or("")),
                    true,
                ));
            }
            _ => {}
        }
        out
    }
}

pub struct Telemetry {
    file: File,
    usage: Arc<Mutex<UsageAccumulator>>,
    env: BTreeMap<String, String>,
}

impl Telemetry {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let _ = path.parent().map(fs::create_dir_all).transpose()?;
        Ok(Self {
            file: OpenOptions::new().create(true).append(true).open(path)?,
            usage: Arc::new(Mutex::new(UsageAccumulator::default())),
            env: BTreeMap::new(),
        })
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
                | "trace.quota_cooldown"
        ) {
            return;
        }
        if kind == "trace.quota_cooldown" && p["errors_429_tracked"].as_bool() == Some(false) {
            return;
        }
        let mut usage = self.usage.lock().unwrap_or_else(|e| e.into_inner());
        if kind == EVENT_TURN_START {
            usage.start_turn();
            return;
        }
        if kind == EVENT_STEP_DONE && !p["error"].is_string() {
            usage.add_step_payload(p);
        } else if kind == EVENT_TURN_DONE {
            let _ = usage.finish_turn();
        }
        drop(usage);
        let agent_fallback = || {
            impromptu_core::plugin::env_or_process(&self.env, "IMP_AGENT_ID")
                .or_else(|| impromptu_core::plugin::env_or_process(&self.env, "SWARM_AGENT_ID"))
                .or_else(|| impromptu_core::plugin::env_or_process(&self.env, "IMP_PRINCIPAL"))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let model_fallback = || {
            impromptu_core::plugin::env_or_process(&self.env, "IMP_MODEL")
                .or_else(|| impromptu_core::plugin::env_or_process(&self.env, "IMP_TAPE_MODEL"))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let agent_val = p["agent"].as_str().map(str::to_string).or_else(agent_fallback);
        let model_val = p["model"]
            .as_str()
            .or_else(|| p["reply"]["model"].as_str())
            .map(str::to_string)
            .or_else(model_fallback);
        let provider_val = p["provider"]
            .as_str()
            .or_else(|| p["reply"]["provider"].as_str())
            .map(str::to_string);
        let endpoint_val = p["endpoint"]
            .as_str()
            .or_else(|| p["reply"]["endpoint"].as_str())
            .map(str::to_string);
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
            EVENT_TURN_DONE => (
                EVENT_TURN_DONE,
                json!({"status": p["status"], "steps": p["steps"]}),
            ),
            "trace.quota_cooldown" => (
                "trace.quota_cooldown",
                json!({
                    "agent": agent_val,
                    "model": model_val,
                    "provider": provider_val,
                    "bucket_key": p["bucket_key"],
                    "regime": p["regime"],
                    "pool_kind": p["pool_kind"],
                    "status": p["status"],
                    "error_kind": p["error_kind"],
                    "cooldown_ms": p["cooldown_ms"],
                    "until_ms": p["until_ms"],
                    "reset_time_ms": p["reset_time_ms"],
                    "errors_429_tracked": p["errors_429_tracked"],
                    "errors_429": p["errors_429"],
                    "slot_id": p["slot_id"],
                    "guardrail_triggered": p["guardrail_triggered"],
                    "pre_dispatch": p["pre_dispatch"],
                    "parked": p["parked"],
                    "next_model": p["next_model"],
                }),
            ),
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
        serde_json::to_value(ev).unwrap_or_else(|_| json!({ "event": kind, "turn": turn, "step": cur }))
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
        use impromptu_core::plugin::env_or_process;
        let hello_cfg = match hello {
            Some(h) => {
                let parsed: TelemetryPluginConfig = parse_null_default(h.config.clone())
                    .map_err(|e| {
                        RpcError::new(
                            RpcErrorCode::InvalidParams,
                            format!("invalid telemetry config: {e}"),
                        )
                    })?;
                parsed
                    .validate()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                parsed
            }
            None => TelemetryPluginConfig::default(),
        };

        let resolved_cfg = cfg_path
            .map(Path::to_path_buf)
            .or_else(|| hello.and_then(|h| h.host.config_path.clone()))
            .or_else(|| env_or_process(env, "IMP_CONFIG_PATH").filter(|v| !v.is_empty()).map(PathBuf::from));
        let sec: TelemetryPluginConfig = match resolved_cfg.as_deref() {
            Some(p) => try_load_config_section(p, CONFIG_SECTION)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?,
            None => TelemetryPluginConfig::default(),
        };
        let default_state_dir = hello
            .and_then(|h| h.host.state_dir.clone())
            .unwrap_or_else(state_dir);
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
        let mut telemetry = tel_path
            .as_deref()
            .map(Telemetry::open)
            .transpose()
            .map_err(|e| {
                RpcError::new(
                    RpcErrorCode::InternalError,
                    format!("failed to open telemetry.jsonl: {e}"),
                )
            })?;
        if let Some(ref mut tel) = telemetry {
            tel.env = env.clone();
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
            .or_else(|| env_or_process(env, "IMP_TELEMETRY_DEFAULT_PREFIX").and_then(|s| opt_trimmed(Some(&s))))
            .unwrap_or_else(|| "imp".into());
        let console = console_on.then(|| Console::new(prefix, verbose));
        let jsonl_on = env_bool(env, "IMP_TELEMETRY_JSONL")
            .or(hello_cfg.jsonl)
            .or(sec.jsonl)
            .unwrap_or(false);
        let trace_id = env_or_process(env, "IMP_TRACE_ID")
            .and_then(|s| opt_trimmed(Some(&s)))
            .or_else(|| opt_trimmed(hello_cfg.trace_id.as_deref()))
            .or_else(|| hello.and_then(|h| opt_trimmed(h.host.trace_id.as_deref())))
            .or_else(|| opt_trimmed(sec.trace_id.as_deref()));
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
    let raw = impromptu_core::plugin::env_or_process(env, key)?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub fn plugin_builder(cfg_path: Option<&Path>) -> PluginBuilder {
    plugin_builder_with_runtime(cfg_path, Arc::default(), BTreeMap::new()).0
}

enum UsageJob {
    Record { principal: String, model_hint: Option<String>, payload: Value },
    Flush(oneshot::Sender<()>),
}

fn plugin_builder_with_runtime(
    cfg_path: Option<&Path>,
    runtime: Arc<Mutex<Option<TelemetryRuntime>>>,
    env: BTreeMap<String, String>,
) -> (PluginBuilder, mpsc::Sender<UsageJob>, tokio::task::JoinHandle<()>) {
    #[derive(Clone, Default)]
    struct HostUsageMeta {
        principal: Option<String>,
        model: Option<String>,
    }
    let cfg_owned = cfg_path.map(Path::to_path_buf);
    let slot = PluginPeerSlot::new();
    let host_meta: Arc<Mutex<HostUsageMeta>> = Arc::default();
    let (usage_tx, mut usage_rx) = mpsc::channel::<UsageJob>(256);
    let worker_slot = slot.clone();
    let usage_worker = tokio::spawn(async move {
        while let Some(job) = usage_rx.recv().await {
            match job {
                UsageJob::Record { principal, model_hint, payload } => {
                    persist_step_usage_via_rpc(
                        &worker_slot,
                        &principal,
                        model_hint.as_deref(),
                        &payload,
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
    let (rt_h, cfg_h, hm_h) = (runtime.clone(), cfg_owned.clone(), host_meta.clone());
    let (rt_obs, cfg_obs, slot_obs, hm_obs, utx_obs) =
        (runtime.clone(), cfg_owned.clone(), slot.clone(), host_meta, usage_tx.clone());
    let (rt_ev, cfg_ev, utx_ev) = (runtime, cfg_owned, usage_tx.clone());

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

    let builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(slot)
        .callbacks(declared_callbacks())
        .table(usage_table_decl())
        .config::<TelemetryPluginConfig>()
        .on_hello(move |hello, _reply, _| {
            let initialized = TelemetryRuntime::from_hello(cfg_h.as_deref(), Some(&hello), &env_h)?;
            *lock_or_recover(&rt_h) = Some(initialized);
            *lock_or_recover(&hm_h) = HostUsageMeta {
                principal: hello
                    .host
                    .principal
                    .clone()
                    .or_else(|| (!hello.agent_id.is_empty()).then(|| hello.agent_id.clone())),
                model: hello.host.model.clone(),
            };
            Ok(())
        })
        .on_event_observe(move |ev: EventParams| {
            let (rt, cfg, slot, hm, utx, env_map) = (
                rt_obs.clone(),
                cfg_obs.clone(),
                slot_obs.clone(),
                hm_obs.clone(),
                utx_obs.clone(),
                env_obs.clone(),
            );
            async move {
                if ev.kind == EVENT_STEP_DONE {
                    let hm = lock_or_recover(&hm).clone();
                    let principal = ev
                        .payload
                        .get("agent_id")
                        .and_then(Value::as_str)
                        .or(hm.principal.as_deref())
                        .unwrap_or("")
                        .to_string();
                    if let Err(e) = utx
                        .send(UsageJob::Record {
                            principal,
                            model_hint: hm.model.clone(),
                            payload: ev.payload.clone(),
                        })
                        .await
                    {
                        eprintln!("[telemetry] usage queue closed before step.done flush: {e}");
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
        })
        .on_event_handle(move |ev: EventParams| {
            let (rt, cfg, utx, env_map) =
                (rt_ev.clone(), cfg_ev.clone(), utx_ev.clone(), env_ev.clone());
            async move {
                if ev.kind == EVENT_APP_SHUTDOWN {
                    let (ftx, frx) = oneshot::channel();
                    if utx.send(UsageJob::Flush(ftx)).await.is_ok() {
                        let _ = frx.await;
                    }
                }
                let out_emits = get_or_init(&rt, &cfg, &env_map, &ev)?
                    .into_iter()
                    .filter_map(|(text, newline)| {
                        let payload = serde_json::to_value(TelemetryIoStdoutPayload { text, newline }).ok()?;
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
    (builder, usage_tx, usage_worker)
}

fn is_store_unattached_or_denied(err: &impromptu_core::rpc::RpcError) -> bool {
    matches!(
        err.error_code(),
        Some(impromptu_core::rpc::RpcErrorCode::Forbidden | impromptu_core::rpc::RpcErrorCode::NotFound)
    ) || err.message.contains("Store is not configured")
}

async fn store_table_get_flat(
    peer: &impromptu_core::rpc::RpcPeer,
    table: &str,
    pk: &str,
) -> Option<Value> {
    if pk.is_empty() {
        return None;
    }
    let req = serde_json::to_value(StoreTableGetParams {
        table: table.into(),
        pk: Value::String(pk.into()),
        format: Some(StoreTableFormat::Flat),
        store_id: None,
        file: None,
    })
    .ok()?;
    match peer.call(METHOD_STORE_TABLE_GET, req, Some(Duration::from_secs(2)), None).await {
        Ok(val) => {
            if val.is_null() { None } else { Some(val) }
        }
        Err(e) => {
            if !is_store_unattached_or_denied(&e) {
                eprintln!("[telemetry] usage store/table_get({table}, {pk}) error: {e}");
            }
            None
        }
    }
}

async fn persist_step_usage_via_rpc(
    slot: &PluginPeerSlot,
    principal: &str,
    model_hint: Option<&str>,
    payload: &Value,
) {
    let Some(peer) = slot.wait().await else { return };
    let clean_agent = principal.trim().strip_prefix("agent:").unwrap_or(principal.trim());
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
    let model_id = usage_store::read_str_step(payload, &["model"])
        .or_else(|| model_hint.and_then(|s| opt_trimmed(Some(s))))
        .or_else(|| agent_row.as_ref().and_then(usage_store::agent_model_from_row))
        .unwrap_or_default();
    let model_row = if model_id.is_empty() || model_id == "unknown" {
        None
    } else if let Some(row) = store_table_get_flat(peer, TABLE_MODELS, &model_id).await {
        Some(row)
    } else if let Some((_, stripped)) = model_id.split_once(':') {
        store_table_get_flat(peer, TABLE_MODELS, stripped).await
    } else {
        None
    };
    let ts_ms = Utc::now().timestamp_millis();
    let rec = match usage_store::build_step_usage_record(
        ts_ms,
        clean_agent,
        model_hint,
        model_row.as_ref(),
        agent_row.as_ref(),
        payload,
    )
    .normalized()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[telemetry] invalid UsageRecord on step.done: {e}");
            return;
        }
    };
    let Ok(row) = serde_json::to_value(&rec) else { return };
    let Ok(req) = serde_json::to_value(StoreTablePutParams {
        table: TABLE_USAGE.into(),
        pk: Some(Value::String(rec.id)),
        row,
        expected_version: None,
        format: None,
        store_id: None,
        file: Some(TELEMETRY_DB_FILENAME.into()),
    }) else {
        return;
    };
    if let Err(e) =
        peer.call(METHOD_STORE_TABLE_PUT, req, Some(Duration::from_secs(2)), None).await
    {
        if !is_store_unattached_or_denied(&e) {
            eprintln!("[telemetry] usage store/table_put error: {e}");
        }
    }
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
    run_plugin_io_with_env(reader, writer, cfg_path, BTreeMap::new()).await
}

/// Runs the `telemetry` plugin in-process over `(reader, writer)` using per-instance `env`.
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
    let runtime: Arc<Mutex<Option<TelemetryRuntime>>> = Arc::default();
    let (builder, usage_tx, usage_worker) =
        plugin_builder_with_runtime(cfg_path, runtime.clone(), env);
    let res = builder.serve_io(reader, writer).await;
    let (ftx, frx) = oneshot::channel();
    if usage_tx.send(UsageJob::Flush(ftx)).await.is_ok() {
        let _ = tokio::time::timeout(Duration::from_secs(2), frx).await;
    }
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
