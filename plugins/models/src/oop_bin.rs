//! Standalone OOP `plugin.toml` server (`impromptu-models`) powered by [`PluginBuilder`].

use crate::advisor::{
    advisor_tool_decl, run_advisor_consultation, AdvisorConfig, AdvisorInvocation, AdvisorLedger,
    ADVISOR_TOOL_NAME,
};
use crate::catalog::{apply_discovery_payload, record_completion_err, record_completion_ok};
use crate::gemini::{
    complete_gemini_rpc, discover_gemini_rpc, gemini_discover_tool_decl, gemini_model_decl,
    handle_gemini_refresh_event, GeminiDiscoverArgs, GeminiRuntime, CAPABILITY_EVENTS_EMIT,
    GEMINI_NAME, TOOL_GEMINI_DISCOVER,
};
use crate::virtual_model::{
    fork_branch_virtual_state, load_branch_virtual_state, plan_model_fork,
    resolve_branch_lineage_from_state, save_branch_virtual_state, BranchScope, BranchVirtualState,
    DeclarativeVirtualModel, RouteReason, VirtualModelState, EVENT_MODEL_FORK, STATE_MODELS_BRANCH,
};
use impromptu_core::child::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use impromptu_core::config::{resolve_role_and_swarm_models, try_load_config};
use impromptu_core::plugin::{EventParams, ModelDecl, PluginPeerSlot};
use impromptu_core::redact::redact_secrets;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::{Func, Output, StateFn, StatePutFn};
use impromptu_store::{open_store_target, Store};
use impromptu_turn::plugin::{
    EventHandleResult, ModelCompleteParams, ModelCompleteResult, ModelRpcError, PluginBuilder,
};
use impromptu_turn::{FuncToolExt, InputTurnExt, Message, ModelReply, OutputTurnExt, StreamChunk};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub const EVENT_CATALOG_DELTA: &str = "catalog.delta";
pub const EVENT_MODELS_REFRESH: &str = "models.refresh";

#[derive(Default, Deserialize)]
#[serde(default)]
struct ModelsExecConfig {
    default: Option<String>,
    cmd: Option<String>,
    timeout_secs: Option<u64>,
    #[serde(default, rename = "virtual")]
    virtual_models: Vec<DeclarativeVirtualModel>,
    advisor: Option<AdvisorConfig>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RootModelsExecCfg {
    models: ModelsExecConfig,
}

struct ExecModel {
    cmd: String,
    timeout_secs: u64,
}

impl ExecModel {
    async fn complete(
        &self,
        msgs: &[Message],
        tools: &[Value],
        effort: Option<impromptu_turn::ReasoningEffort>,
        on_chunk: &mut (dyn FnMut(StreamChunk) + Send),
    ) -> Result<ModelReply, String> {
        let t0 = Instant::now();
        let mut payload = json!({"messages": msgs, "tools": tools});
        if let Some(ef) = effort {
            payload["effort"] = json!(ef.as_str());
        }
        let body = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        let mut pc = Command::new("bash");
        pc.args(["-c", &self.cmd]);
        let secs = self.timeout_secs.max(1);
        let (code, stdout, stderr) =
            match run_command_pgid(pc, Some(&body), Duration::from_secs(secs), None)
                .await
                .map_err(|e| e.to_string())?
            {
                CommandRunOutcome::Exited { code, stdout, stderr } => (
                    code,
                    String::from_utf8_lossy(&stdout).into_owned(),
                    String::from_utf8_lossy(&stderr).into_owned(),
                ),
                CommandRunOutcome::TimedOut => {
                    return Err(format!("Command timed out after {secs}s."));
                }
                CommandRunOutcome::Cancelled => return Err("Command cancelled.".into()),
            };
        if code != 0 {
            return Err(format!("exited {code}: {}", redact_secrets(stderr.trim())));
        }
        let t = stdout.trim();
        let mut rep: ModelReply = serde_json::from_str(t)
            .unwrap_or_else(|_| ModelReply { text: t.into(), ..Default::default() });
        rep.ms = if rep.ms == 0 { t0.elapsed().as_millis() as u64 } else { rep.ms };
        if !rep.thought.is_empty() {
            on_chunk(StreamChunk::Thought(rep.thought.clone()));
        }
        if !rep.text.is_empty() {
            on_chunk(StreamChunk::Text(rep.text.clone()));
        }
        Ok(rep)
    }
}

fn complete_echo(msgs: &[Message], on_chunk: &mut (dyn FnMut(StreamChunk) + Send)) -> ModelReply {
    let text = format!(
        "echo: {}",
        msgs.iter().rev().find(|m| m.role == "user").map_or("", |m| &m.content)
    );
    on_chunk(StreamChunk::Text(text.clone()));
    ModelReply {
        text,
        meta: [("tokens_in".into(), json!(1)), ("tokens_out".into(), json!(1))]
            .into_iter()
            .collect(),
        ..Default::default()
    }
}

fn load_exec_cfg(
    root_val: &Value,
    cfg_path: Option<&Path>,
    role: Option<&str>,
    model_override: Option<String>,
) -> Result<ModelsExecConfig, String> {
    let (role_m, sw_m) = match cfg_path {
        Some(p) => resolve_role_and_swarm_models(root_val, p, role)?,
        None => (None, None),
    };
    let root: RootModelsExecCfg =
        serde_json::from_value(root_val.clone()).map_err(|e| match cfg_path {
            Some(p) => format!("invalid [models] in {}: {e}", p.display()),
            None => format!("invalid [models]: {e}"),
        })?;
    let mut mc = root.models;
    mc.default = model_override.or(role_m).or(sw_m).or(mc.default);
    Ok(mc)
}

enum ActiveModelRuntime {
    Exec(ExecModel),
    Error(String),
    Echo { default_spec: Option<String> },
}

#[derive(Debug, Clone)]
struct OopVirtualInFlight {
    scope: BranchScope,
    logical_model: String,
    physical_model: String,
    reason: RouteReason,
}

/// Validated `[plugins.models]` capability-group config overlay.
///
/// Uses `exec_cmd` rather than `cmd` so it never collides with the host-reserved
/// `PLUGIN_POLICY_KEYS` (`cmd = ["..."]` OOP binary override in `core/src/plugin/lifecycle.rs`,
/// enforced in `core/src/plugin/manifest.rs`).
/// Permits additional keys (matching `additionalProperties = true` in `plugin.toml`) because
/// `resolve_named_plugin_group` layers open root `[models]` / `[models.<provider>]` tables first.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct ModelsGroupConfig {
    default: Option<String>,
    exec_cmd: Option<String>,
    timeout_secs: Option<u64>,
    quota_dial: Option<String>,
}

impl ModelsGroupConfig {
    fn from_group_value(raw: &Value) -> Result<Self, String> {
        if raw.is_null() {
            return Ok(Self::default());
        }
        if !raw.is_object() {
            return Err("invalid [plugins.models] config: expected object or null".into());
        }
        let parsed: Self = serde_json::from_value(raw.clone()).map_err(|e| {
            format!("invalid [plugins.models] config: {}", redact_secrets(&e.to_string()))
        })?;
        if parsed.default.as_deref().is_some_and(|s| s.trim().is_empty()) {
            return Err("invalid [plugins.models] config: default must not be empty".into());
        }
        if parsed.exec_cmd.as_deref().is_some_and(|s| s.trim().is_empty()) {
            return Err("invalid [plugins.models] config: exec_cmd must not be empty".into());
        }
        if parsed.timeout_secs.is_some_and(|t| t == 0 || t > 3600) {
            return Err("invalid [plugins.models] config: timeout_secs must be in 1..=3600".into());
        }
        if parsed.quota_dial.as_deref().is_some_and(|s| s.trim().is_empty()) {
            return Err("invalid [plugins.models] config: quota_dial must not be empty".into());
        }
        Ok(parsed)
    }
}

struct LoadedModelsCfg {
    runtime: Arc<ActiveModelRuntime>,
    gemini: Option<GeminiRuntime>,
    virtual_models: BTreeMap<String, DeclarativeVirtualModel>,
    advisor: Option<AdvisorConfig>,
    validate_err: Option<String>,
}

struct ModelsRuntimeState {
    runtime: Option<Arc<ActiveModelRuntime>>,
    models_group_cfg: Option<ModelsGroupConfig>,
    gemini: GeminiRuntime,
    gemini_seeded: bool,
    store_target: Option<String>,
    config_path: Option<PathBuf>,
    store: Option<Store>,
    role: Option<String>,
    models_enabled: bool,
    gemini_enabled: bool,
    quota_guard: Option<crate::policy::QuotaGuard>,
    budget: crate::policy::QuotaBudget,
    marks: BTreeMap<String, crate::policy::QuotaMark>,
    virtual_models: BTreeMap<String, DeclarativeVirtualModel>,
    virtual_in_flight: Option<OopVirtualInFlight>,
    advisor: Option<AdvisorConfig>,
    advisor_ledger: AdvisorLedger,
    transcript: Vec<Message>,
    tool_names: Vec<String>,
}

impl Default for ModelsRuntimeState {
    fn default() -> Self {
        Self {
            runtime: None,
            models_group_cfg: None,
            gemini: GeminiRuntime::default(),
            gemini_seeded: false,
            store_target: None,
            config_path: None,
            store: None,
            role: None,
            models_enabled: true,
            gemini_enabled: true,
            quota_guard: Some(crate::policy::QuotaGuard::default()),
            budget: crate::policy::QuotaBudget::default(),
            marks: BTreeMap::new(),
            virtual_models: BTreeMap::new(),
            virtual_in_flight: None,
            advisor: None,
            advisor_ledger: AdvisorLedger::default(),
            transcript: Vec::new(),
            tool_names: Vec::new(),
        }
    }
}

fn slot_state_fn(slot: &PluginPeerSlot) -> Option<StateFn> {
    let slot = slot.clone();
    Some(Arc::new(move |k: String| {
        let slot = slot.clone();
        Box::pin(async move { Ok(slot.state_get(&k).await.ok().flatten()) })
    }))
}

fn store_state_put_fn(store: Option<&Store>, role: Option<&str>) -> Option<StatePutFn> {
    let st = store?;
    let principal = crate::policy::resolve_store_state_principal(st, role);
    Some(crate::policy::delegated_state_put_fn(st, &principal))
}

/// Applies a `PluginHost` `StateView::Delta` (`{ "messages", "__delta": { "reset", "from_index",
/// "total_len" } }`) or `StateView::Full` (`{ "messages" }`) envelope onto `transcript`, and
/// refreshes cached executor `tool_names` when tool specs are included.
fn apply_state_delta(
    transcript: &mut Vec<Message>,
    tool_names: &mut Vec<String>,
    state_val: Option<&Value>,
    payload: &Value,
) {
    if let Some(specs) = payload.get("tools").and_then(Value::as_array) {
        *tool_names = crate::advisor::extract_executor_tool_names(specs);
    }
    let Some(obj) = state_val.and_then(Value::as_object) else {
        return;
    };
    if let Some(specs) =
        obj.get("tool_specs").or_else(|| obj.get("tool_names")).and_then(Value::as_array)
    {
        *tool_names = crate::advisor::extract_executor_tool_names(specs);
    }
    if let Some(delta) = obj.get("__delta").and_then(Value::as_object) {
        if delta.get("reset").and_then(Value::as_bool) == Some(true) {
            transcript.clear();
        } else if let Some(from) =
            delta.get("from_index").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok())
        {
            // Also replaces any synthetic assistant turn appended on `model.done` once the
            // authoritative `[assistant, tool_results]` slice arrives on the next `model.call`.
            transcript.truncate(from);
        }
        if let Some(slice) = obj.get("messages").and_then(Value::as_array) {
            if let Ok(parsed) = serde_json::from_value::<Vec<Message>>(Value::Array(slice.clone()))
            {
                transcript.extend(parsed);
            }
        }
        return;
    }
    if let Some(full) = obj.get("messages").and_then(Value::as_array) {
        if let Ok(parsed) = serde_json::from_value::<Vec<Message>>(Value::Array(full.clone())) {
            *transcript = parsed;
        }
    }
}

fn logical_vm_hint(
    logical_id: &str,
    virtual_models: &BTreeMap<String, DeclarativeVirtualModel>,
) -> Value {
    let mut hint = json!({ "model": logical_id });
    if let Some(ct) = virtual_models.get(logical_id).and_then(|vm| vm.context_tokens) {
        hint["context_tokens"] = json!(ct);
    }
    hint
}

async fn run_advisor_cmd(
    cmd: &[String],
    model: &str,
    msgs: &[Message],
    timeout_ms: u64,
    cancel: CancellationToken,
) -> Result<ModelReply, String> {
    let Some((prog, args)) = cmd.split_first() else {
        return Err("advisor 'cmd' must not be empty".into());
    };
    let t0 = Instant::now();
    // Advisor strictly passes `tools: []` (no tools).
    let empty_tools: [&Value; 0] = [];
    let body = serde_json::to_vec(&json!({
        "model": model,
        "route_reason": RouteReason::Direct.as_str(),
        "messages": msgs,
        "tools": empty_tools,
    }))
    .map_err(|e| e.to_string())?;
    let mut pc = Command::new(prog);
    scrub_std_child_env(&mut pc, &[]);
    pc.args(args);
    let dur = Duration::from_millis(timeout_ms.max(1));
    let (code, stdout, stderr) = match run_command_pgid(pc, Some(&body), dur, Some(&cancel))
        .await
        .map_err(|e| e.to_string())?
    {
        CommandRunOutcome::Exited { code, stdout, stderr } => (
            code,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        ),
        CommandRunOutcome::TimedOut => {
            return Err(format!("advisor command timed out after {timeout_ms}ms"));
        }
        CommandRunOutcome::Cancelled => return Err("advisor command cancelled".into()),
    };
    if code != 0 {
        return Err(format!("exited {code}: {}", redact_secrets(stderr.trim())));
    }
    let t = stdout.trim();
    let mut rep: ModelReply = serde_json::from_str(t)
        .unwrap_or_else(|_| ModelReply { text: t.into(), ..Default::default() });
    rep.ms = if rep.ms == 0 { t0.elapsed().as_millis() as u64 } else { rep.ms };
    Ok(rep)
}

fn active_oop_events(g: &ModelsRuntimeState) -> Vec<impromptu_core::plugin::CallbackDecl> {
    use impromptu_core::plugin::{CallbackDecl, CallbackMode, StateView};
    let m = g.models_enabled;
    let gem = g.gemini_enabled;
    let q = g.quota_guard.is_some();
    let cb = |pattern: &str, mode: CallbackMode, priority: i32, state: StateView| CallbackDecl {
        pattern: pattern.into(),
        mode,
        priority,
        state,
        ..Default::default()
    };
    let mut out = Vec::new();
    if m {
        out.push(cb(EVENT_CATALOG_DELTA, CallbackMode::Blocking, 0, StateView::None));
    }
    if m || gem {
        out.push(cb(EVENT_MODELS_REFRESH, CallbackMode::Blocking, 0, StateView::None));
    }
    if m {
        out.push(cb("model.swap", CallbackMode::Blocking, -25, StateView::Delta));
        out.push(cb("model.fork", CallbackMode::Blocking, -25, StateView::Delta));
    }
    if m || q {
        out.push(cb("model.call", CallbackMode::Blocking, -20, StateView::Delta));
        out.push(cb("model.error", CallbackMode::Blocking, -20, StateView::Delta));
        out.push(cb("model.done", CallbackMode::Blocking, -20, StateView::Delta));
    }
    if q {
        out.push(cb("quota.cleared", CallbackMode::Blocking, -20, StateView::Own));
    }
    if q || gem {
        out.push(cb(
            "store.event",
            CallbackMode::Blocking,
            -20,
            if q { StateView::Own } else { StateView::None },
        ));
    }
    if m {
        out.push(cb("*.discovered", CallbackMode::Observe, 0, StateView::None));
        out.push(cb("*.usage", CallbackMode::Observe, 0, StateView::None));
    }
    out
}

fn resolve_active_model_runtime(g: &ModelsRuntimeState) -> Arc<ActiveModelRuntime> {
    let base = g.runtime.clone();
    if let Some(ref mcfg) = g.models_group_cfg {
        if let Some(cmd) = mcfg.exec_cmd.as_deref().map(str::trim) {
            let base_timeout = match base.as_deref() {
                Some(ActiveModelRuntime::Exec(exec)) => exec.timeout_secs,
                _ => 120,
            };
            return Arc::new(ActiveModelRuntime::Exec(ExecModel {
                cmd: cmd.to_string(),
                timeout_secs: mcfg.timeout_secs.unwrap_or(base_timeout),
            }));
        }
        match base.as_deref() {
            Some(ActiveModelRuntime::Exec(exec)) => {
                // Never shadow a configured `[models].cmd` `Exec` runtime with `Echo` when
                // `[plugins.models]` sets only `default` or `timeout_secs`.
                if let Some(timeout_secs) = mcfg.timeout_secs {
                    return Arc::new(ActiveModelRuntime::Exec(ExecModel {
                        cmd: exec.cmd.clone(),
                        timeout_secs,
                    }));
                }
                if let Some(rt) = base {
                    return rt;
                }
            }
            Some(ActiveModelRuntime::Error(_)) => {
                if let Some(rt) = base {
                    return rt;
                }
            }
            Some(ActiveModelRuntime::Echo { .. }) | None => {
                if let Some(d) = mcfg.default.as_deref().map(str::trim) {
                    return Arc::new(ActiveModelRuntime::Echo {
                        default_spec: Some(d.to_string()),
                    });
                }
            }
        }
    }
    base.unwrap_or_else(|| Arc::new(ActiveModelRuntime::Echo { default_spec: None }))
}

fn apply_models_group_configs(
    g: &mut ModelsRuntimeState,
    group_configs: &std::collections::BTreeMap<String, impromptu_core::plugin::GroupConfigEntry>,
) -> Result<Vec<String>, RpcError> {
    if !group_configs.is_empty() {
        // Phase 1: validate every enabled group's config BEFORE mutating `g` so any `-32602`
        // failure leaves live runtime state untouched.
        let next_models_enabled =
            group_configs.get(crate::policy::MODELS_NAME).map(|c| c.enabled).unwrap_or(true);
        let next_models_cfg = if next_models_enabled {
            let raw_models = group_configs
                .get(crate::policy::MODELS_NAME)
                .map(|c| &c.config)
                .unwrap_or(&Value::Null);
            let mcfg = ModelsGroupConfig::from_group_value(raw_models)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            (!raw_models.is_null()).then_some(mcfg)
        } else {
            None
        };
        let next_gemini_enabled = group_configs.get(GEMINI_NAME).map(|c| c.enabled).unwrap_or(true);
        let next_gemini_cfg = if next_gemini_enabled {
            let raw_gemini =
                group_configs.get(GEMINI_NAME).map(|c| &c.config).unwrap_or(&Value::Null);
            Some(g.gemini.validate_group_config(raw_gemini)?)
        } else {
            None
        };
        let qg_en =
            group_configs.get(crate::policy::QUOTA_GUARD_NAME).map(|c| c.enabled).unwrap_or(true);
        let next_qg = if qg_en {
            let raw = group_configs
                .get(crate::policy::QUOTA_GUARD_NAME)
                .map(|c| &c.config)
                .unwrap_or(&Value::Null);
            Some(
                crate::policy::QuotaGuard::from_config_value(raw)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?,
            )
        } else {
            None
        };

        // Phase 2: commit atomically across all three groups.
        g.models_enabled = next_models_enabled;
        g.models_group_cfg = next_models_cfg;
        if !next_models_enabled {
            g.virtual_in_flight = None;
        }
        g.gemini_enabled = next_gemini_enabled;
        if let Some(gem_cfg) = next_gemini_cfg {
            g.gemini.commit_group_config(gem_cfg);
        }
        g.quota_guard = next_qg;
    } else if g.gemini_enabled {
        g.gemini.apply_group_config(&Value::Null)?;
    }
    let mut active = Vec::new();
    if g.models_enabled {
        active.push(crate::policy::MODELS_NAME.to_string());
    }
    if g.gemini_enabled {
        active.push(GEMINI_NAME.to_string());
    }
    if g.quota_guard.is_some() {
        active.push(crate::policy::QUOTA_GUARD_NAME.to_string());
    }
    Ok(active)
}

fn lock_state<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

async fn resolve_store(state: &Arc<Mutex<ModelsRuntimeState>>) -> Result<Option<Store>, String> {
    let (target, cfg_path) = {
        let g = lock_state(state);
        if let Some(ref s) = g.store {
            return Ok(Some(s.clone()));
        }
        (g.store_target.clone(), g.config_path.clone())
    };
    let Some(t) = target.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let store = tokio::task::spawn_blocking(move || open_store_target(&t, cfg_path.as_deref()))
        .await
        .map_err(|e| format!("open_store_target join error: {e}"))??;
    let mut g = lock_state(state);
    if g.store.is_none() {
        g.store = Some(store.clone());
    }
    Ok(g.store.clone().or(Some(store)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CatalogDeltaEventPayload {
    provider: String,
    target: String,
    #[serde(default)]
    meta: Value,
    #[serde(default)]
    error: Option<ModelRpcError>,
    #[serde(default)]
    is_discovery: bool,
}

async fn apply_catalog_event(
    state: &Arc<Mutex<ModelsRuntimeState>>,
    kind: &str,
    payload: Value,
) -> Result<(), String> {
    let Some(store) = resolve_store(state).await? else {
        return Ok(());
    };
    if kind == EVENT_MODELS_REFRESH {
        let prov = payload.get("provider").and_then(Value::as_str).unwrap_or("models").to_string();
        let p_val = payload.get("payload").cloned().unwrap_or(payload);
        tokio::task::spawn_blocking(move || apply_discovery_payload(&store, &prov, &p_val))
            .await
            .map_err(|e| format!("models.refresh join error: {e}"))?;
        return Ok(());
    }
    if let Some(prov) = kind.strip_suffix(".discovered").filter(|s| !s.is_empty()) {
        let prov = prov.to_string();
        tokio::task::spawn_blocking(move || apply_discovery_payload(&store, &prov, &payload))
            .await
            .map_err(|e| format!("{kind} join error: {e}"))?;
        return Ok(());
    }
    if let Some(prov) = kind.strip_suffix(".usage").filter(|s| !s.is_empty()) {
        let map = match payload {
            Value::Object(m) => m,
            other => {
                let mut m = serde_json::Map::new();
                m.insert("catalog_delta".into(), other);
                m
            }
        };
        record_completion_ok(&store, prov, "", map).await;
        return Ok(());
    }
    if kind == EVENT_CATALOG_DELTA {
        let parsed: CatalogDeltaEventPayload = serde_json::from_value(payload.clone())
            .unwrap_or_else(|_| CatalogDeltaEventPayload {
                provider: payload
                    .get("provider")
                    .and_then(Value::as_str)
                    .unwrap_or("models")
                    .into(),
                target: String::new(),
                meta: payload,
                error: None,
                is_discovery: false,
            });
        let prov =
            if parsed.provider.trim().is_empty() { "models".to_string() } else { parsed.provider };
        if let Some(ref err) = parsed.error {
            record_completion_err(&store, &prov, &parsed.target, err).await;
            return Ok(());
        }
        if parsed.is_discovery {
            let mv = parsed.meta;
            tokio::task::spawn_blocking(move || apply_discovery_payload(&store, &prov, &mv))
                .await
                .map_err(|e| format!("catalog.delta discovery join error: {e}"))?;
            return Ok(());
        }
        let map = match parsed.meta {
            Value::Object(m) => m,
            other => {
                let mut m = serde_json::Map::new();
                m.insert("catalog_delta".into(), other);
                m
            }
        };
        record_completion_ok(&store, &prov, &parsed.target, map).await;
    }
    Ok(())
}

fn build_runtime_from_hello(
    cfg_path: Option<PathBuf>,
    inline_cfg: Value,
    role: Option<String>,
    model_override: Option<String>,
) -> LoadedModelsCfg {
    let mut gemini = None;
    let loaded = (|| -> Result<ModelsExecConfig, String> {
        if let Some(p) = cfg_path.as_deref().filter(|p| p.exists()) {
            let root_val: Value = try_load_config(p)?;
            if let Some(root_map) = root_val.as_object() {
                gemini = Some(GeminiRuntime::from_root(root_map, Some(p)));
            }
            load_exec_cfg(&root_val, Some(p), role.as_deref(), model_override)
        } else {
            if let Some(env_p) = std::env::var("IMP_CONFIG_PATH")
                .ok()
                .map(|s| PathBuf::from(s.trim()))
                .filter(|p| !p.as_os_str().is_empty() && p.exists())
            {
                gemini = Some(GeminiRuntime::from_config_path(Some(&env_p)));
            }
            let root_val =
                if inline_cfg.is_object() { json!({ "models": inline_cfg }) } else { json!({}) };
            load_exec_cfg(&root_val, None, role.as_deref(), model_override)
        }
    })();

    let mc = match loaded {
        Ok(c) => c,
        Err(err) => {
            return LoadedModelsCfg {
                runtime: Arc::new(ActiveModelRuntime::Error(redact_secrets(&err))),
                gemini,
                virtual_models: BTreeMap::new(),
                advisor: None,
                validate_err: None,
            };
        }
    };
    let mut virtual_models = BTreeMap::new();
    let mut validate_err = None;
    for mut vm in mc.virtual_models {
        if let Err(e) = vm.validate() {
            validate_err = Some(redact_secrets(&e));
            break;
        }
        vm.id = vm.id.trim().to_string();
        vm.candidates = vm
            .candidates
            .into_iter()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
        virtual_models.insert(vm.id.clone(), vm);
    }
    if validate_err.is_none() {
        if let Some(ref adv) = mc.advisor {
            if let Err(e) = adv.validate() {
                validate_err = Some(redact_secrets(&e));
            }
        }
    }
    let runtime = if let Some(cmd) = mc.cmd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Arc::new(ActiveModelRuntime::Exec(ExecModel {
            cmd: cmd.into(),
            timeout_secs: mc.timeout_secs.unwrap_or(120),
        }))
    } else {
        let default_spec =
            mc.default.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        Arc::new(ActiveModelRuntime::Echo { default_spec })
    };
    LoadedModelsCfg { runtime, gemini, virtual_models, advisor: mc.advisor, validate_err }
}

fn models_model_decl() -> ModelDecl {
    ModelDecl { name: "models".into(), schemes: vec!["echo".into()], ..Default::default() }
}

fn active_oop_models(g: &ModelsRuntimeState) -> Vec<ModelDecl> {
    let mut out = Vec::new();
    if g.models_enabled {
        out.push(models_model_decl());
    }
    if g.gemini_enabled {
        out.push(gemini_model_decl());
    }
    out
}

fn active_oop_tools(g: &ModelsRuntimeState) -> Vec<impromptu_core::plugin::ToolDecl> {
    let mut out = Vec::new();
    if g.gemini_enabled {
        out.push(gemini_discover_tool_decl());
    }
    if g.models_enabled && g.advisor.as_ref().is_some_and(|a| a.enabled) {
        out.push(advisor_tool_decl());
    }
    out
}

async fn resolve_oop_virtual_call(
    vm: &DeclarativeVirtualModel,
    ev: &EventParams,
    slot: &PluginPeerSlot,
    open_store: Option<&Store>,
    in_mem_marks: &BTreeMap<String, crate::policy::QuotaMark>,
    has_tool_results: bool,
    now_ms: u64,
) -> Result<(OopVirtualInFlight, Option<(String, Value)>), String> {
    let sf = slot_state_fn(slot);
    let lineage = resolve_branch_lineage_from_state(&sf).await?;
    let scope = match lineage.as_ref() {
        Some(l) => l.scope.clone(),
        None => {
            let env_sid = ["IMP_SESSION_ID", "SWARM_AGENT_ID", "SWARM_AGENT", "IMP_AGENT_ID"]
                .iter()
                .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()));
            match env_sid {
                Some(sid) => BranchScope::root(sid),
                None => BranchScope::default(),
            }
        }
    };
    let step = ev.payload["step"].as_u64().unwrap_or(1);
    let attempt = ev.payload["attempt"].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
    let reason = RouteReason::from_turn_step(step, attempt, has_tool_results);

    let (branch, seed_patch) = match load_branch_virtual_state(&sf, &scope).await? {
        Some(existing) => (existing, None),
        None => {
            if let Some(seed) = lineage.as_ref().and_then(|l| l.fork_seed.clone()) {
                let f = seed.fork_to(scope.clone(), now_ms);
                let p = serde_json::to_value(&f).ok().map(|v| (scope.state_key(), v));
                (f, p)
            } else if let Some(ps) =
                lineage.as_ref().and_then(|l| l.parent_scope.clone()).filter(|p| p != &scope)
            {
                if let Some(parent_state) = load_branch_virtual_state(&sf, &ps).await? {
                    let f = parent_state.fork_to(scope.clone(), now_ms);
                    let p = serde_json::to_value(&f).ok().map(|v| (scope.state_key(), v));
                    (f, p)
                } else {
                    let mut b = BranchVirtualState::new(scope.clone());
                    b.parent_scope = Some(ps);
                    (b, None)
                }
            } else {
                (BranchVirtualState::new(scope.clone()), None)
            }
        }
    };
    let (mut marks, cleared) =
        crate::policy::read_shared_quota_marks_and_cleared(&sf, open_store, &vm.candidates)
            .await
            .unwrap_or_default();
    for (k, v) in in_mem_marks {
        if marks.get(k).is_none_or(|prev| v.until_ms > prev.until_ms) {
            marks.insert(k.clone(), v.clone());
        }
    }
    let store_profiles = crate::policy::read_normalized_store_profiles(
        open_store,
        &vm.candidates,
        now_ms,
        crate::policy::DEFAULT_QUOTA_COOLDOWN_MS,
    );
    let now_i64 = i64::try_from(now_ms).unwrap_or(i64::MAX);
    let def_cd_i64 = i64::try_from(crate::policy::DEFAULT_QUOTA_COOLDOWN_MS).unwrap_or(i64::MAX);
    let is_healthy = |id: &str| {
        let clr = cleared.get(id).copied().unwrap_or(0);
        !marks.get(id).is_some_and(|m| m.is_active(now_ms))
            && store_profiles
                .get(id)
                .filter(|p| {
                    !(clr > 0
                        && p.updated_ms > 0
                        && u64::try_from(p.updated_ms).ok().is_some_and(|u| u <= clr))
                })
                .and_then(|p| p.routing_block_until_ms(now_i64, def_cd_i64))
                .is_none()
    };

    let entry = branch.entries.get(&vm.id);
    let sticky_hit = if vm.sticky.pins_reason(reason) {
        entry
            .and_then(|e| e.resolved_model.as_deref())
            .filter(|id| vm.candidates.iter().any(|c| c == id) && is_healthy(id))
            .map(String::from)
    } else {
        None
    };
    let ordered_candidates = vm.ordered_candidates_for_scope(&scope);
    let chosen = match sticky_hit {
        Some(s) => s,
        None => ordered_candidates
            .iter()
            .find(|c| is_healthy(c.as_str()))
            .or_else(|| ordered_candidates.first())
            .cloned()
            .ok_or_else(|| format!("virtual model '{}' has no candidates", vm.id))?,
    };
    Ok((
        OopVirtualInFlight { scope, logical_model: vm.id.clone(), physical_model: chosen, reason },
        seed_patch,
    ))
}

pub fn build_models_plugin() -> PluginBuilder {
    build_models_plugin_inner(None)
}

/// Constructs the consolidated `models` (`models` + `gemini` + `quota_guard`) [`PluginBuilder`]
/// with a pre-seeded [`GeminiRuntime`] (used by hermetic duplex RPC contract tests).
pub fn build_models_plugin_with_gemini(gemini: GeminiRuntime) -> PluginBuilder {
    build_models_plugin_inner(Some(gemini))
}

fn build_models_plugin_inner(seeded_gemini: Option<GeminiRuntime>) -> PluginBuilder {
    let mut init = ModelsRuntimeState::default();
    if let Some(rt) = seeded_gemini {
        init.gemini = rt;
        init.gemini_seeded = true;
    }
    let state = Arc::new(Mutex::new(init));
    let s_hello = Arc::clone(&state);
    let s_comp = Arc::clone(&state);
    let s_ev_h = Arc::clone(&state);
    let s_ev_o = Arc::clone(&state);
    let s_reload = Arc::clone(&state);
    let s_tool = Arc::clone(&state);
    let slot = PluginPeerSlot::new();
    let slot_comp = slot.clone();
    let slot_ev = slot.clone();
    let slot_ev_o = slot.clone();
    let slot_tool = slot.clone();

    PluginBuilder::new("models")
        .version("0.1.0")
        .with_slot(slot)
        .model(models_model_decl())
        .model(gemini_model_decl())
        .dynamic_tool_resolver(move |name| {
            if name == TOOL_GEMINI_DISCOVER {
                let st = Arc::clone(&s_tool);
                let slot_t = slot_tool.clone();
                let (enabled, gem_rt, models_enabled) = {
                    let g = lock_state(&st);
                    (g.gemini_enabled, g.gemini.clone(), g.models_enabled)
                };
                if !enabled {
                    return None;
                }
                return Some(Func::tool_typed_null_safe_with_door::<GeminiDiscoverArgs, _, _>(
                    TOOL_GEMINI_DISCOVER,
                    crate::gemini::TOOL_GEMINI_DISCOVER_DESC,
                    impromptu_turn::DoorClass::Read,
                    move |args: GeminiDiscoverArgs, _| {
                        let st = Arc::clone(&st);
                        let rt = gem_rt.clone();
                        let slot_t = slot_t.clone();
                        async move {
                            let store_opt = if models_enabled {
                                resolve_store(&st).await.ok().flatten()
                            } else {
                                None
                            };
                            let res = discover_gemini_rpc(rt, args, slot_t, store_opt)
                                .await
                                .map_err(|e| e.message)?;
                            let out = match res.text {
                                Some(t) => Output::text(t),
                                None => Output::default(),
                            };
                            Ok(out.with_parts(res.parts))
                        }
                    },
                ));
            }
            if name != ADVISOR_TOOL_NAME {
                return None;
            }
            let st = Arc::clone(&s_tool);
            let slot_t = slot_tool.clone();
            let (cfg, ledger, history, tool_names, enabled) = {
                let g = lock_state(&st);
                (
                    g.advisor.clone(),
                    g.advisor_ledger.clone(),
                    g.transcript.clone(),
                    g.tool_names.clone(),
                    g.models_enabled,
                )
            };
            let cfg = cfg.filter(|c| enabled && c.enabled)?;
            Some(Func::on(ADVISOR_TOOL_NAME, [ADVISOR_TOOL_NAME], move |inp, _state| {
                let cfg = cfg.clone();
                let ledger = ledger.clone();
                let history = history.clone();
                let tool_names = tool_names.clone();
                let slot_t = slot_t.clone();
                async move {
                    let sf = slot_state_fn(&slot_t);
                    let scope = resolve_branch_lineage_from_state(&sf)
                        .await?
                        .map(|l| l.scope)
                        .unwrap_or_default();
                    let cancel = inp.ctx().map(|c| c.cancel.clone()).unwrap_or_default();
                    let cmd = cfg.cmd.clone();
                    let model_id = cfg.model.trim().to_string();
                    let timeout_ms = cfg.timeout_ms;
                    let guidance = run_advisor_consultation(
                        &cfg,
                        &ledger,
                        AdvisorInvocation {
                            router_instance_id: 0,
                            scope: &scope,
                            turn: inp.turn(),
                            history: &history,
                            tool_names: &tool_names,
                            raw_args: inp.payload(),
                            cancel,
                        },
                        move |msgs, call_cancel| async move {
                            if !cmd.is_empty() {
                                run_advisor_cmd(&cmd, &model_id, &msgs, timeout_ms, call_cancel)
                                    .await
                            } else if model_id.eq_ignore_ascii_case("echo") {
                                let mut noop = |_: StreamChunk| {};
                                Ok(complete_echo(&msgs, &mut noop))
                            } else {
                                Err(format!(
                                    "standalone OOP advisor model '{model_id}' requires [models.advisor].cmd or in-process Models::with_advisor"
                                ))
                            }
                        },
                    )
                    .await?;
                    Ok(Output::text(guidance))
                }
            }))
        })
        .on_hello(move |hello, reply, _slot| {
            let loaded = build_runtime_from_hello(
                hello.host.config_path.clone(),
                hello.config.clone(),
                hello.host.role.clone(),
                hello.host.model.clone(),
            );
            if let Some(err) = loaded.validate_err {
                return Err(RpcError::new(RpcErrorCode::InvalidParams, err));
            }
            let mut g = lock_state(&s_hello);
            let emit_granted = hello.granted.iter().any(|cap| cap == CAPABILITY_EVENTS_EMIT);
            if !g.gemini_seeded {
                if let Some(gem_rt) = loaded.gemini {
                    g.gemini = gem_rt;
                }
            }
            g.gemini.emit_granted.store(emit_granted, Ordering::Release);
            let _ = apply_models_group_configs(&mut g, &hello.group_configs)?;
            g.runtime = Some(loaded.runtime);
            g.virtual_models = loaded.virtual_models;
            g.virtual_in_flight = None;
            g.advisor = loaded.advisor;
            g.advisor_ledger.clear();
            g.transcript.clear();
            g.tool_names.clear();
            g.role = hello.host.role.clone();
            if g.store_target != hello.host.store_target
                || g.config_path != hello.host.config_path
            {
                g.store = None;
            }
            g.store_target = hello.host.store_target.clone();
            g.config_path = hello.host.config_path.clone();
            reply.tools = active_oop_tools(&g);
            reply.models = active_oop_models(&g);
            reply.events = active_oop_events(&g);
            Ok(())
        })
        .on_config_reload(move |params: impromptu_core::plugin::ConfigReloadParams| {
            let st = Arc::clone(&s_reload);
            async move {
                let (active_groups, tools, events) = {
                    let mut g = lock_state(&st);
                    let active = apply_models_group_configs(&mut g, &params.group_configs)?;
                    let tools = active_oop_tools(&g);
                    let events = active_oop_events(&g);
                    (active, tools, events)
                };
                Ok(impromptu_core::plugin::ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools,
                    events,
                })
            }
        })
        .on_model_complete(move |params: ModelCompleteParams, sink, cancel| {
            let st_c = Arc::clone(&s_comp);
            let slot_c = slot_comp.clone();
            let (rt, models_enabled, gemini_enabled, gem_rt) = {
                let mut g = lock_state(&s_comp);
                if !params.tool_specs.is_empty() {
                    g.tool_names = crate::advisor::extract_executor_tool_names(&params.tool_specs);
                }
                let rt = resolve_active_model_runtime(&g);
                (rt, g.models_enabled, g.gemini_enabled, g.gemini.clone())
            };
            async move {
                let is_gemini_req = crate::gemini::plugin::is_gemini_model_spec(&params.model)
                    || (!models_enabled && gemini_enabled && params.model.trim().is_empty());
                if is_gemini_req {
                    if !gemini_enabled {
                        return Err(ModelRpcError::invalid_config(
                            "model provider group 'gemini' is disabled",
                        )
                        .into_rpc_error());
                    }
                    let store_opt = if models_enabled {
                        resolve_store(&st_c).await.ok().flatten()
                    } else {
                        None
                    };
                    return complete_gemini_rpc(gem_rt, params, sink, cancel, slot_c, store_opt)
                        .await;
                }
                if !models_enabled {
                    return Err(ModelRpcError::invalid_config(
                        "model provider group 'models' is disabled",
                    )
                    .into_rpc_error());
                }
                let (tx, mut rx) = mpsc::unbounded_channel::<StreamChunk>();
                let fwd = tokio::spawn(async move {
                    while let Some(c) = rx.recv().await {
                        let _ = sink.send(c).await;
                    }
                });
                let mut sink_fn = |chunk: StreamChunk| {
                    let _ = tx.send(chunk);
                };
                let spec = Some(params.model.trim())
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("models"));
                let res: Result<ModelReply, RpcError> = match rt.as_ref() {
                    ActiveModelRuntime::Error(err) => {
                        Err(ModelRpcError::invalid_config(err.clone()).into_rpc_error())
                    }
                    ActiveModelRuntime::Exec(exec) => exec
                        .complete(&params.messages, &params.tool_specs, params.effort, &mut sink_fn)
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::Upstream, e)),
                    ActiveModelRuntime::Echo { default_spec } => match spec {
                        Some(s) if s.eq_ignore_ascii_case("echo") => {
                            Ok(complete_echo(&params.messages, &mut sink_fn))
                        }
                        None => match default_spec.as_deref() {
                            None => Ok(complete_echo(&params.messages, &mut sink_fn)),
                            Some(d) if d.eq_ignore_ascii_case("echo") => {
                                Ok(complete_echo(&params.messages, &mut sink_fn))
                            }
                            Some(d) => Err(ModelRpcError::invalid_config(format!(
                                "invalid model spec '{d}': requires [models].cmd or an external [[models]] plugin"
                            ))
                            .into_rpc_error()),
                        },
                        Some(s) => Err(ModelRpcError::invalid_config(format!(
                            "invalid model spec '{s}': requires [models].cmd or an external [[models]] plugin"
                        ))
                        .into_rpc_error()),
                    },
                };
                drop(tx);
                let _ = fwd.await;
                res.map(|reply| ModelCompleteResult { reply })
            }
        })
        .on_event_handle(move |ev: EventParams| {
            let st = Arc::clone(&s_ev_h);
            let slot_ev = slot_ev.clone();
            async move {
                let is_quota_cleared_relay = ev.kind == "store.event"
                    && ev.payload["kind"].as_str() == Some(crate::policy::EVENT_QUOTA_CLEARED);
                if matches!(
                    ev.kind.as_str(),
                    "model.call"
                        | "model.error"
                        | "model.done"
                        | crate::policy::EVENT_QUOTA_CLEARED
                ) || is_quota_cleared_relay
                {
                    let (
                        models_enabled,
                        policy,
                        mut budget,
                        mut marks,
                        virtual_models,
                        prev_in_flight,
                        role,
                        has_tool_results,
                    ) = {
                        let mut g = lock_state(&st);
                        let gr = &mut *g;
                        apply_state_delta(
                            &mut gr.transcript,
                            &mut gr.tool_names,
                            ev.state.as_ref(),
                            &ev.payload,
                        );
                        if ev.kind == "model.done" {
                            if let Ok(rep) =
                                serde_json::from_value::<ModelReply>(ev.payload["reply"].clone())
                            {
                                let mut m = Message::user(&rep.text);
                                m.role = "model".into();
                                m.calls = rep.calls;
                                m.model = ev.payload["model"].as_str().map(String::from);
                                g.transcript.push(m);
                            }
                        }
                        let has_tr =
                            crate::virtual_model::messages_have_tool_results(&g.transcript);
                        let prev = match ev.kind.as_str() {
                            "model.done" | "model.error" => g.virtual_in_flight.take(),
                            "model.call" => {
                                // Clear any stale in-flight record left behind by a step
                                // cancelled before `model.done` / `model.error`.
                                g.virtual_in_flight = None;
                                None
                            }
                            _ => None,
                        };
                        (
                            g.models_enabled,
                            g.quota_guard.clone(),
                            g.budget.clone(),
                            g.marks.clone(),
                            g.virtual_models.clone(),
                            prev,
                            g.role.clone(),
                            has_tr,
                        )
                    };

                    let mut virt_patch: BTreeMap<String, Option<Value>> = BTreeMap::new();
                    let mut routed_phys: Option<String> = None;
                    let mut restored_logical_vm = false;
                    let mut staged_inflight: Option<OopVirtualInFlight> = None;
                    let mut active_vm_candidates: Option<Vec<String>> = None;
                    if models_enabled && !virtual_models.is_empty() {
                        let now_ms = crate::policy::now_epoch_ms();
                        let open_store = resolve_store(&st).await.ok().flatten();
                        let put = store_state_put_fn(open_store.as_ref(), role.as_deref());
                        match ev.kind.as_str() {
                            "model.call" => {
                                let req_model = ev.payload["model"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(String::from);
                                let resolved_logical = match req_model {
                                    Some(m) => Some(m),
                                    None => slot_ev
                                        .state_get("model_hint")
                                        .await
                                        .ok()
                                        .flatten()
                                        .and_then(|v| {
                                            v.get("model")
                                                .and_then(Value::as_str)
                                                .map(|s| s.trim().to_string())
                                        })
                                        .filter(|s| !s.is_empty()),
                                };
                                if let Some(vm) = resolved_logical
                                    .as_deref()
                                    .and_then(|id| virtual_models.get(id))
                                {
                                    let (inflight, seed) = resolve_oop_virtual_call(
                                        vm,
                                        &ev,
                                        &slot_ev,
                                        open_store.as_ref(),
                                        &marks,
                                        has_tool_results,
                                        now_ms,
                                    )
                                    .await
                                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                                    if let Some((sk, sv)) = seed {
                                        virt_patch.insert(sk, Some(sv));
                                    }
                                    let mut hint = json!({ "model": inflight.physical_model });
                                    if let Some(ct) = vm.context_tokens {
                                        hint["context_tokens"] = json!(ct);
                                    }
                                    virt_patch.insert("model_hint".into(), Some(hint));
                                    routed_phys = Some(inflight.physical_model.clone());
                                    active_vm_candidates = Some(vm.candidates.clone());
                                    staged_inflight = Some(inflight);
                                }
                            }
                            "model.done" => {
                                if let Some(inf) = prev_in_flight {
                                    let sf = slot_state_fn(&slot_ev);
                                    let mut branch =
                                        load_branch_virtual_state(&sf, &inf.scope)
                                            .await
                                            .ok()
                                            .flatten()
                                            .unwrap_or_else(|| {
                                                BranchVirtualState::new(inf.scope.clone())
                                            });
                                    let init_custom = virtual_models
                                        .get(&inf.logical_model)
                                        .map(|vm| vm.initial_state.clone())
                                        .unwrap_or(Value::Null);
                                    let mut entry = branch
                                        .entries
                                        .get(&inf.logical_model)
                                        .cloned()
                                        .unwrap_or_else(|| VirtualModelState {
                                            logical_model: inf.logical_model.clone(),
                                            custom: init_custom,
                                            ..Default::default()
                                        });
                                    let actual = ev.payload["model"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or(inf.physical_model.as_str());
                                    entry.logical_model = inf.logical_model.clone();
                                    entry.resolved_model = Some(actual.to_string());
                                    entry.last_reason = Some(inf.reason);
                                    entry.dispatches = entry.dispatches.saturating_add(1);
                                    entry.updated_at_ms = now_ms;
                                    branch.scope = inf.scope.clone();
                                    branch.logical_model = Some(inf.logical_model.clone());
                                    branch.entries.insert(inf.logical_model.clone(), entry);
                                    branch.updated_at_ms = now_ms;
                                    branch.revision = branch.revision.saturating_add(1);
                                    let _ = save_branch_virtual_state(&put, &branch).await;
                                    if let Ok(bv) = serde_json::to_value(&branch) {
                                        virt_patch.insert(inf.scope.state_key(), Some(bv));
                                    }
                                    active_vm_candidates = virtual_models
                                        .get(&inf.logical_model)
                                        .map(|vm| vm.candidates.clone());
                                    let hint =
                                        logical_vm_hint(&inf.logical_model, &virtual_models);
                                    virt_patch.insert("model_hint".into(), Some(hint));
                                    routed_phys = Some(inf.physical_model);
                                    restored_logical_vm = true;
                                }
                            }
                            "model.error" => {
                                if let Some(inf) = prev_in_flight {
                                    active_vm_candidates = virtual_models
                                        .get(&inf.logical_model)
                                        .map(|vm| vm.candidates.clone());
                                    let hint =
                                        logical_vm_hint(&inf.logical_model, &virtual_models);
                                    virt_patch.insert("model_hint".into(), Some(hint));
                                    routed_phys = Some(inf.physical_model);
                                    restored_logical_vm = true;
                                }
                            }
                            _ => {}
                        }
                    }

                    let Some(policy) = policy else {
                        if let Some(inf) = staged_inflight {
                            lock_state(&st).virtual_in_flight = Some(inf);
                        }
                        return Ok(EventHandleResult {
                            state_patch: virt_patch,
                            ..Default::default()
                        });
                    };
                    match slot_ev.state_get(crate::policy::STATE_QUOTA_BUDGET).await {
                        Ok(Some(v)) => {
                            if let Ok(b) = serde_json::from_value::<crate::policy::QuotaBudget>(v) {
                                budget = b;
                            }
                        }
                        Ok(None) => {
                            budget = crate::policy::QuotaBudget::default();
                        }
                        Err(_) => {}
                    }
                    let model_hint_val = slot_ev.state_get("model_hint").await.ok().flatten();
                    let hint_model = model_hint_val
                        .as_ref()
                        .and_then(|v| v.get("model"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let mut payload = ev.payload;
                    if let Some(ref phys) = routed_phys {
                        payload["model"] = json!(phys);
                    }
                    let is_clear =
                        ev.kind == crate::policy::EVENT_QUOTA_CLEARED || is_quota_cleared_relay;
                    let payload_has_model = payload
                        .get("model")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    if !is_clear && !payload_has_model {
                        if let Some(ref hm) = hint_model {
                            if let Some(obj) = payload.as_object_mut() {
                                obj.insert("model".into(), json!(hm));
                            }
                        }
                    }
                    let mut eval_policy = policy;
                    if let Some(ref vm_cands) = active_vm_candidates {
                        eval_policy.candidates = vm_cands.clone();
                    }
                    let mut check = eval_policy.candidates.clone();
                    if let Some(m) = payload["model"].as_str().filter(|s| !s.trim().is_empty()) {
                        let ms = m.trim().to_string();
                        if !check.contains(&ms) {
                            check.push(ms);
                        }
                    }
                    if let Some(ref am) = budget.active_model {
                        if !check.contains(am) {
                            check.push(am.clone());
                        }
                    }
                    let open_store = resolve_store(&st).await.ok().flatten();
                    let slot_failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let slot_sf: Option<impromptu_core::StateFn> = {
                        let slot = slot_ev.clone();
                        let failed = Arc::clone(&slot_failed);
                        Some(Arc::new(move |k: String| {
                            let slot = slot.clone();
                            let failed = Arc::clone(&failed);
                            Box::pin(async move {
                                // OOP `state/get` is own-namespace scoped; sibling Store marks are
                                // folded directly from `open_store` below.
                                if k.starts_with("nodes?") {
                                    return Ok(None);
                                }
                                match slot.state_get(&k).await {
                                    Ok(v) => Ok(v),
                                    Err(_) => {
                                        failed.store(true, std::sync::atomic::Ordering::Relaxed);
                                        Ok(None)
                                    }
                                }
                            })
                        }))
                    };
                    // For `model.done`, read raw `Store` marks without local `quota.cleared.*`
                    // watermark suppression so a live sibling `Store` mark is still cleared and
                    // broadcast via `StoreEvent("quota.cleared")`; for `model.call` / `model.error`,
                    // honor local `quota.cleared.*` watermarks so stale marks never re-park.
                    let mark_reader = if ev.kind == "model.done" { &None } else { &slot_sf };
                    let mut cleared = BTreeMap::new();
                    if let Ok((shared, shared_cleared)) =
                        crate::policy::read_shared_quota_marks_and_cleared(
                            mark_reader,
                            open_store.as_ref(),
                            &check,
                        )
                        .await
                    {
                        cleared = shared_cleared;
                        if ev.kind == "model.done"
                            || slot_failed.load(std::sync::atomic::Ordering::Relaxed)
                        {
                            for (k, v) in shared {
                                let replace = marks
                                    .get(&k)
                                    .is_none_or(|prev| v.until_ms > prev.until_ms);
                                if replace {
                                    marks.insert(k, v);
                                }
                            }
                        } else {
                            marks = shared;
                        }
                    }
                    let eval_now_ms = crate::policy::now_epoch_ms();
                    let store_profiles = crate::policy::read_normalized_store_profiles(
                        open_store.as_ref(),
                        &check,
                        eval_now_ms,
                        eval_policy.default_cooldown_ms,
                    );
                    let mut dec = eval_policy
                        .evaluate_with_profiles(
                            &ev.kind,
                            &payload,
                            budget,
                            crate::policy::QuotaEvalCtx {
                                marks: &marks,
                                profiles: &store_profiles,
                                cleared: &cleared,
                                now_ms: eval_now_ms,
                            },
                        )
                        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                    if let Some(mut inf) = staged_inflight {
                        let proceeds = !dec.is_retry() && dec.decision.is_none();
                        if proceeds {
                            if let Some(ref next_id) = dec.switch_model {
                                inf.physical_model = next_id.clone();
                            }
                            lock_state(&st).virtual_in_flight = Some(inf);
                        } else {
                            // `model.call` did not proceed (`Park` / `Retry` / `Fail`): never leave
                            // a transient physical candidate in `model_hint` or a stale
                            // `virtual_in_flight` that would overwrite the next turn's model.
                            virt_patch.insert(
                                "model_hint".into(),
                                Some(logical_vm_hint(&inf.logical_model, &virtual_models)),
                            );
                            restored_logical_vm = true;
                        }
                    }
                    if let Some(ref next_id) = dec.switch_model {
                        let mut hint_obj = model_hint_val
                            .and_then(|v| v.as_object().cloned())
                            .unwrap_or_default();
                        hint_obj.insert("model".into(), json!(next_id));
                        dec.state_patch
                            .insert("model_hint".into(), Some(Value::Object(hint_obj)));
                    }
                    {
                        let mut g = lock_state(&st);
                        for (k, v) in &dec.state_patch {
                            if k == crate::policy::STATE_QUOTA_BUDGET {
                                match v {
                                    Some(val) => {
                                        if let Ok(b) = serde_json::from_value(val.clone()) {
                                            g.budget = b;
                                        }
                                    }
                                    None => {
                                        g.budget = crate::policy::QuotaBudget::default();
                                    }
                                }
                            } else if let Some(m) =
                                k.strip_prefix(crate::policy::STATE_QUOTA_MARK_PREFIX)
                            {
                                match v {
                                    Some(val) => {
                                        if let Ok(mk) = serde_json::from_value(val.clone()) {
                                            g.marks.insert(m.to_string(), mk);
                                        }
                                    }
                                    None => {
                                        g.marks.remove(m);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(ref store) = open_store {
                        for (k, v) in &dec.state_patch {
                            if let Some(model_key) =
                                k.strip_prefix(crate::policy::STATE_QUOTA_MARK_PREFIX)
                            {
                                match v {
                                    Some(val) => {
                                        if let Ok(mk) =
                                            serde_json::from_value::<crate::policy::QuotaMark>(
                                                val.clone(),
                                            )
                                        {
                                            let _ = crate::policy::write_shared_quota_mark(
                                                &None,
                                                Some(store),
                                                &mk,
                                            )
                                            .await;
                                        }
                                    }
                                    None if ev.kind == "model.done" => {
                                        let _ = crate::policy::clear_shared_quota_mark(
                                            &None,
                                            Some(store),
                                            model_key,
                                            eval_now_ms,
                                        )
                                        .await;
                                    }
                                    None => {}
                                }
                            }
                        }
                    }
                    let mut res = EventHandleResult {
                        retry: dec.is_retry(),
                        decision: dec.decision,
                        emit: dec.emit.into_iter().map(Into::into).collect(),
                        ..Default::default()
                    };
                    for (k, v) in virt_patch {
                        res.state_patch.insert(k, v);
                    }
                    for (k, v) in dec.state_patch {
                        if restored_logical_vm && k == "model_hint" {
                            // Keep the user's logical virtual model active so retry/next step
                            // re-routes across `vm.candidates` using the new physical cooldown mark.
                            continue;
                        }
                        res.state_patch.insert(k, v);
                    }
                    return Ok(res);
                }
                if ev.kind == EVENT_MODEL_FORK {
                    if ev.payload.get("untrusted").and_then(Value::as_bool) == Some(true) {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            "permission denied: untrusted event cannot fork model",
                        ));
                    }
                    let (enabled, role) = {
                        let mut g = lock_state(&st);
                        if g.models_enabled {
                            g.virtual_in_flight = None;
                        }
                        (g.models_enabled, g.role.clone())
                    };
                    if !enabled {
                        return Ok(EventHandleResult::default());
                    }
                    let sf = slot_state_fn(&slot_ev);
                    let store_opt = resolve_store(&st).await.ok().flatten();
                    let put = store_state_put_fn(store_opt.as_ref(), role.as_deref());
                    let fallback_logical = slot_ev
                        .state_get("model_hint")
                        .await
                        .ok()
                        .flatten()
                        .and_then(|v| {
                            v.get("model")
                                .and_then(Value::as_str)
                                .map(|s| s.trim().to_string())
                        })
                        .filter(|s| !s.is_empty());
                    let now_ms = crate::policy::now_epoch_ms();
                    let planned = plan_model_fork(&sf, &ev.payload, None, |parent, idx| {
                        format!("{}-fork-{idx}", parent.branch_id)
                    })
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    let mut forked = fork_branch_virtual_state(
                        &sf,
                        &put,
                        &planned.parent_scope,
                        &planned.child_scope,
                        now_ms,
                    )
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    if forked.logical_model.is_none() {
                        if let Some(m) = fallback_logical {
                            forked.logical_model = Some(m);
                            forked.updated_at_ms = now_ms;
                            let _ = save_branch_virtual_state(&put, &forked).await;
                        }
                    }
                    let mut res = EventHandleResult::default();
                    if let Ok(rv) = serde_json::to_value(&planned.branch_rec) {
                        res.state_patch.insert(STATE_MODELS_BRANCH.into(), Some(rv));
                    }
                    if let Ok(fv) = serde_json::to_value(&forked) {
                        res.state_patch.insert(planned.child_scope.state_key(), Some(fv));
                    }
                    return Ok(res);
                }
                if ev.kind == crate::policy::EVENT_MODEL_SWAP {
                    if ev.payload.get("untrusted").and_then(Value::as_bool) == Some(true) {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            "permission denied: untrusted event cannot swap model",
                        ));
                    }
                    let (enabled, virt_hit, role) = {
                        let mut g = lock_state(&st);
                        let target_peek = ev.payload["model"].as_str().unwrap_or("").trim();
                        if g.models_enabled {
                            g.virtual_in_flight = None;
                        }
                        (
                            g.models_enabled,
                            g.virtual_models.get(target_peek).cloned(),
                            g.role.clone(),
                        )
                    };
                    if !enabled {
                        return Ok(EventHandleResult::default());
                    }
                    let target = ev.payload["model"].as_str().unwrap_or("").trim();
                    if target.is_empty() {
                        return Err(RpcError::new(
                            RpcErrorCode::InvalidParams,
                            "model.swap requires a non-empty 'model' identifier",
                        ));
                    }
                    let allow_unlisted = ev.payload["allow_unlisted"].as_bool().unwrap_or(false)
                        || virt_hit.is_some();
                    let mut ctx_tokens = ev.payload["context_tokens"]
                        .as_u64()
                        .or_else(|| virt_hit.as_ref().and_then(|vm| vm.context_tokens));
                    let now_ms = crate::policy::now_epoch_ms();
                    let store_opt = resolve_store(&st).await.ok().flatten();
                    if let Some(ref store) = store_opt {
                        if let Ok(active) = crate::models::list_active_models(
                            store,
                            i64::try_from(now_ms).unwrap_or(i64::MAX),
                        ) {
                            if !active.is_empty() {
                                match active
                                    .iter()
                                    .find(|m| crate::models::model_row_matches_target(&m.record, target))
                                {
                                    Some(found) => {
                                        ctx_tokens = ctx_tokens.or_else(|| {
                                            found
                                                .record
                                                .max_tokens
                                                .and_then(|n| u64::try_from(n).ok())
                                                .filter(|&n| n > 0)
                                        });
                                    }
                                    None if !allow_unlisted => {
                                        return Err(RpcError::new(
                                            RpcErrorCode::InvalidParams,
                                            format!("unknown catalog model '{target}'"),
                                        ));
                                    }
                                    None => {}
                                }
                            }
                        }
                    }
                    let hint_val = slot_ev.state_get("model_hint").await.ok().flatten();
                    let prev_model = hint_val
                        .as_ref()
                        .and_then(|v| v.get("model").and_then(Value::as_str).map(String::from));
                    let mut hint_obj =
                        hint_val.and_then(|v| v.as_object().cloned()).unwrap_or_default();
                    hint_obj.insert("model".into(), json!(target));
                    if let Some(ct) = ctx_tokens {
                        hint_obj.insert("context_tokens".into(), json!(ct));
                    }
                    let reason = ev.payload["reason"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(crate::policy::EVENT_MODEL_SWAP);
                    let sf = slot_state_fn(&slot_ev);
                    let lin = resolve_branch_lineage_from_state(&sf).await.ok().flatten();
                    let active_scope =
                        lin.as_ref().map(|l| l.scope.clone()).unwrap_or_default();
                    let meta = crate::router::ActiveModelMeta {
                        model: target.to_string(),
                        previous_model: prev_model.filter(|p| p != target),
                        context_tokens: ctx_tokens,
                        reason: reason.to_string(),
                        updated_at_ms: now_ms,
                        scope: (!active_scope.is_default()).then(|| active_scope.clone()),
                        ..Default::default()
                    };
                    let mut res = EventHandleResult::default();
                    res.state_patch
                        .insert("model_hint".into(), Some(Value::Object(hint_obj)));
                    if let Ok(mv) = serde_json::to_value(&meta) {
                        res.state_patch
                            .insert(crate::policy::STATE_MODELS_ACTIVE.into(), Some(mv));
                    }
                    {
                        let existing =
                            load_branch_virtual_state(&sf, &active_scope).await.ok().flatten();
                        if virt_hit.is_some() || !active_scope.is_default() || existing.is_some() {
                            let switched = meta.previous_model.is_some();
                            let mut branch = existing.unwrap_or_else(|| {
                                let mut b = BranchVirtualState::new(active_scope.clone());
                                b.parent_scope = lin.and_then(|l| l.parent_scope);
                                b
                            });
                            branch.logical_model = Some(target.to_string());
                            branch.updated_at_ms = now_ms;
                            branch.revision = branch.revision.saturating_add(1);
                            if switched && virt_hit.is_some() {
                                if let Some(e) = branch.entries.get_mut(target) {
                                    e.resolved_model = None;
                                    e.updated_at_ms = now_ms;
                                }
                            }
                            if let Ok(bv) = serde_json::to_value(&branch) {
                                res.state_patch.insert(active_scope.state_key(), Some(bv));
                            }
                        }
                    }
                    if reason != "inproc_spawn" {
                        if let Some(ref store) = store_opt {
                            let principal =
                                crate::policy::resolve_store_state_principal(store, role.as_deref());
                            let _ = crate::policy::delegated_state_put_fn(store, &principal)(
                                res.state_patch.clone(),
                            )
                            .await;
                        }
                    }
                    return Ok(res);
                }
                let (models_enabled, gemini_enabled, gem_rt) = {
                    let g = lock_state(&st);
                    (g.models_enabled, g.gemini_enabled, g.gemini.clone())
                };
                if gemini_enabled
                    && matches!(ev.kind.as_str(), EVENT_MODELS_REFRESH | "store.event")
                    && crate::gemini::plugin::is_gemini_refresh_trigger(&ev.kind, &ev.payload)
                {
                    let slot_g = slot_ev.clone();
                    let store_g =
                        if models_enabled { resolve_store(&st).await.ok().flatten() } else { None };
                    tokio::spawn(handle_gemini_refresh_event(
                        gem_rt,
                        ev.kind.clone(),
                        ev.payload.clone(),
                        slot_g,
                        store_g,
                    ));
                }
                if !models_enabled || ev.kind == "store.event" {
                    return Ok(EventHandleResult::default());
                }
                apply_catalog_event(&st, &ev.kind, ev.payload)
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                Ok(EventHandleResult::default())
            }
        })
        .on_event_observe(move |ev: EventParams| {
            let st = Arc::clone(&s_ev_o);
            let slot_o = slot_ev_o.clone();
            async move {
                let (models_enabled, gemini_enabled, gem_rt) = {
                    let g = lock_state(&st);
                    (g.models_enabled, g.gemini_enabled, g.gemini.clone())
                };
                if gemini_enabled
                    && matches!(ev.kind.as_str(), EVENT_MODELS_REFRESH | "store.event")
                    && crate::gemini::plugin::is_gemini_refresh_trigger(&ev.kind, &ev.payload)
                {
                    let store_g =
                        if models_enabled { resolve_store(&st).await.ok().flatten() } else { None };
                    tokio::spawn(handle_gemini_refresh_event(
                        gem_rt,
                        ev.kind.clone(),
                        ev.payload.clone(),
                        slot_o,
                        store_g,
                    ));
                }
                if !models_enabled || ev.kind == "store.event" {
                    return Ok(());
                }
                if let Err(err) = apply_catalog_event(&st, &ev.kind, ev.payload).await {
                    eprintln!("[models] {} error: {err}", ev.kind);
                }
                Ok(())
            }
        })
}

pub async fn run_models_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    build_models_plugin().serve_io(reader, writer).await
}

pub async fn run_models_plugin_io_with_gemini<R, W>(
    reader: R,
    writer: W,
    gemini: GeminiRuntime,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    build_models_plugin_with_gemini(gemini).serve_io(reader, writer).await
}

pub async fn run_models_plugin_stdio() -> Result<(), String> {
    build_models_plugin().serve_stdio().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::list_active_models;
    use impromptu_telemetry::{
        query_quota_profiles, query_quota_snapshots, QuotaConstraint, QuotaPoolKind, QuotaProfile,
        RateAxisLimit, RateLimitSource,
    };
    use impromptu_core::plugin::{
        HelloParams, HostContext, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_store::open_store_path;
    use impromptu_turn::plugin::METHOD_MODEL_COMPLETE;
    use impromptu_turn::Message;
    use tokio::io::BufReader;

    async fn spawn_duplex_models_peer() -> (RpcPeer, tokio::task::JoinHandle<Result<(), String>>) {
        let (agent_read, plugin_write) = tokio::io::duplex(64 * 1024);
        let (plugin_read, agent_write) = tokio::io::duplex(64 * 1024);
        let srv =
            tokio::spawn(
                async move { build_models_plugin().serve_io(plugin_read, plugin_write).await },
            );
        let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, RpcRegistry::new());
        (peer, srv)
    }

    async fn send_hello(peer: &RpcPeer, host: HostContext, config: Value) {
        let params = HelloParams {
            rpc_version: 1,
            agent_id: "test".into(),
            config,
            host,
            ..Default::default()
        };
        peer.call(METHOD_PLUGIN_HELLO, serde_json::to_value(params).unwrap(), None, None)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn oop_models_handles_empty_models_alias_echo_and_exec_model() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("model.sh");
        std::fs::write(&script, "#!/bin/sh\nprintf '{\"text\":\"exec-ok\"}'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();
        }

        // 1) Configured [models].cmd: empty & "models" route to ExecModel.
        let cfg_path = tmp.path().join("exec.toml");
        std::fs::write(&cfg_path, format!("[models]\ncmd = \"/bin/sh {}\"\n", script.display()))
            .unwrap();
        let (peer, _srv) = spawn_duplex_models_peer().await;
        send_hello(
            &peer,
            HostContext { config_path: Some(cfg_path.clone()), ..Default::default() },
            Value::Null,
        )
        .await;
        for req_model in ["", "models"] {
            let res: ModelCompleteResult = peer
                .stream_typed::<ModelCompleteParams, Value, ModelCompleteResult, _>(
                    METHOD_MODEL_COMPLETE,
                    &ModelCompleteParams {
                        model: req_model.into(),
                        messages: vec![Message::user("ping")],
                        tool_specs: Vec::new(),
                        stream: false,
                        effort: None,
                    },
                    None,
                    None,
                    |_| Ok(()),
                )
                .await
                .unwrap();
            assert_eq!(res.reply.text, "exec-ok", "model={req_model:?}");
        }

        // 2) Empty config (no [models]): "", "models", and "echo" all fall back to EchoModel.
        send_hello(&peer, HostContext::default(), Value::Null).await;
        for req_model in ["", "models", "echo"] {
            let res: ModelCompleteResult = peer
                .stream_typed::<ModelCompleteParams, Value, ModelCompleteResult, _>(
                    METHOD_MODEL_COMPLETE,
                    &ModelCompleteParams {
                        model: req_model.into(),
                        messages: vec![Message::user("hello-oop")],
                        tool_specs: Vec::new(),
                        stream: false,
                        effort: None,
                    },
                    None,
                    None,
                    |_| Ok(()),
                )
                .await
                .unwrap();
            assert_eq!(res.reply.text, "echo: hello-oop", "model={req_model:?}");
        }

        // 3) Configured non-echo [models].default without cmd returns clear invalid_config error
        //    for "" / "models", while explicit model = "echo" still succeeds.
        let http_cfg = tmp.path().join("unsupported.toml");
        std::fs::write(&http_cfg, "[models]\ndefault = \"dummy/m1\"\n").unwrap();
        send_hello(
            &peer,
            HostContext { config_path: Some(http_cfg), ..Default::default() },
            Value::Null,
        )
        .await;
        let echo_res: ModelCompleteResult = peer
            .stream_typed::<ModelCompleteParams, Value, ModelCompleteResult, _>(
                METHOD_MODEL_COMPLETE,
                &ModelCompleteParams {
                    model: "echo".into(),
                    messages: vec![Message::user("hi")],
                    tool_specs: Vec::new(),
                    stream: false,
                    effort: None,
                },
                None,
                None,
                |_| Ok(()),
            )
            .await
            .unwrap();
        assert_eq!(echo_res.reply.text, "echo: hi");
        let err = peer
            .stream_typed::<ModelCompleteParams, Value, ModelCompleteResult, _>(
                METHOD_MODEL_COMPLETE,
                &ModelCompleteParams {
                    model: "".into(),
                    messages: vec![Message::user("hi")],
                    tool_specs: Vec::new(),
                    stream: false,
                    effort: None,
                },
                None,
                None,
                |_| Ok(()),
            )
            .await
            .unwrap_err();
        assert!(err.message.contains("invalid model spec"));
    }

    #[tokio::test]
    async fn oop_models_catalog_delta_refresh_and_rehello_store_target_switch() {
        use crate::catalog_rpc::{CatalogDelta, CatalogHealthEvent, CatalogModelEntry};
        let tmp = tempfile::tempdir().unwrap();
        let db_a = tmp.path().join("a.db");
        let db_b = tmp.path().join("b.db");
        let (peer, _srv) = spawn_duplex_models_peer().await;

        send_hello(
            &peer,
            HostContext { store_target: Some(db_a.display().to_string()), ..Default::default() },
            Value::Null,
        )
        .await;

        // catalog.delta completion payload -> writes models, quota_profiles, quota_snapshots into db_a.
        let profile = QuotaProfile {
            bucket_key: "gemini:127.0.0.1:rpm-bucket".into(),
            provider: "gemini".into(),
            surface: "127.0.0.1".into(),
            bucket_id: "rpm-bucket".into(),
            display_name: "RPM Bucket".into(),
            pool_kind: QuotaPoolKind::default(),
            constraints: vec![QuotaConstraint::RateLimit {
                id: "rpm".into(),
                window_ms: 60_000,
                axes: vec![RateAxisLimit {
                    unit: "rpm".into(),
                    remaining: Some(75.0),
                    limit: 100.0,
                    reset_at_ms: None,
                    burndown_multiplier: None,
                }],
                retry_after_ms: None,
                source: RateLimitSource::ResponseHeaders,
            }],
            errors_429_tracked: true,
            ..Default::default()
        };
        let delta = CatalogDelta {
            provider: "gemini".into(),
            discovered_at_ms: 1_700_000_000_000,
            models: vec![CatalogModelEntry {
                id: "gemini/gemini-2.5-flash".into(),
                bare_id: "gemini-2.5-flash".into(),
                display_name: "Gemini 2.5 Flash".into(),
                provider: "gemini".into(),
                tier: "paid".into(),
                surface: "127.0.0.1".into(),
                bucket_id: "rpm-bucket".into(),
                bucket_key: "gemini:127.0.0.1:rpm-bucket".into(),
                available: true,
                status: "live".into(),
                quota_pct: Some(75.0),
                ..Default::default()
            }],
            quota_profiles: vec![profile],
            health_events: vec![CatalogHealthEvent {
                model_id: "gemini/gemini-2.5-flash".into(),
                bare_model: "gemini-2.5-flash".into(),
                provider: "gemini".into(),
                surface: "127.0.0.1".into(),
                tier: "paid".into(),
                ts_ms: 1_700_000_000_000,
                http_status: 200,
                ..Default::default()
            }],
            ..Default::default()
        };
        let ev_delta = EventParams {
            kind: EVENT_CATALOG_DELTA.into(),
            payload: json!({
                "provider": "gemini",
                "target": "gemini/gemini-2.5-flash",
                "meta": { "_plugin_usage": delta }
            }),
            ..Default::default()
        };
        peer.call(METHOD_EVENT_HANDLE, serde_json::to_value(ev_delta).unwrap(), None, None)
            .await
            .unwrap();
        let store_a = open_store_path(&db_a).unwrap();
        let models_a = list_active_models(&store_a, 0).unwrap();
        assert!(models_a.iter().any(|m| m.record.id == "gemini/gemini-2.5-flash"));
        let profiles_a = query_quota_profiles(&store_a).unwrap();
        assert_eq!(profiles_a.len(), 1);
        let snaps_a =
            query_quota_snapshots(&store_a, Some(&profiles_a[0].bucket_key), 0, 10).unwrap();
        assert_eq!(snaps_a.len(), 1);

        // Re-hello with new store_target db_b -> clears stale Store cache and writes into db_b!
        send_hello(
            &peer,
            HostContext { store_target: Some(db_b.display().to_string()), ..Default::default() },
            Value::Null,
        )
        .await;
        let ev_refresh = EventParams {
            kind: EVENT_MODELS_REFRESH.into(),
            payload: json!({
                "provider": "gemini",
                "payload": {
                    "models": [
                        { "id": "gemini/gemini-2.5-pro", "display_name": "Gemini 2.5 Pro" }
                    ]
                }
            }),
            ..Default::default()
        };
        peer.call(METHOD_EVENT_HANDLE, serde_json::to_value(ev_refresh).unwrap(), None, None)
            .await
            .unwrap();
        let store_b = open_store_path(&db_b).unwrap();
        let models_b = list_active_models(&store_b, 0).unwrap();
        assert!(models_b.iter().any(|m| m.record.id == "gemini/gemini-2.5-pro"));
        assert!(
            !list_active_models(&store_a, 0)
                .unwrap()
                .iter()
                .any(|m| m.record.id == "gemini/gemini-2.5-pro"),
            "re-hello must reset cached Store so db_a does not receive db_b writes"
        );
    }

    #[tokio::test]
    async fn quota_guard_cooldown_failover_budget_and_oop_group_toggle() {
        use crate::policy::{
            quota_mark_key, QuotaBudget, QuotaGuard, EVENT_TRACE_QUOTA_COOLDOWN,
            EVENT_TRACE_QUOTA_WARNING, MODELS_NAME, QUOTA_GUARD_NAME, STATE_QUOTA_BUDGET,
        };
        use impromptu_core::plugin::{
            ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, METHOD_CONFIG_RELOAD,
        };
        use serde_json::json;
        use std::collections::BTreeMap;

        // 1. Direct `QuotaGuard`: 429 marks primary cooldown + emits `trace.quota_cooldown` +
        //    fails over to secondary; `model.done` tracks tokens, emits `trace.quota_warning`
        //    at 80%, and blocks subsequent `model.call` once budget is exhausted.
        let guard = QuotaGuard::default()
            .with_candidates(["gemini/pro", "gemini/flash"])
            .with_cooldown_ms(30_000, 60_000)
            .with_max_total_tokens(100);
        let err_dec = guard
            .evaluate(
                "model.error",
                &json!({"model": "gemini/pro", "status": 429, "error_kind": "rate_limit", "retry_after_ms": 20_000}),
                QuotaBudget::default(),
                &BTreeMap::new(),
                1_000,
            )
            .unwrap();
        assert!(err_dec.is_retry());
        assert_eq!(err_dec.switch_model.as_deref(), Some("gemini/flash"));
        assert!(err_dec.state_patch.contains_key(&quota_mark_key("gemini/pro")));
        assert_eq!(err_dec.emit[0].kind, EVENT_TRACE_QUOTA_COOLDOWN);

        let budget_after_switch: QuotaBudget =
            serde_json::from_value(err_dec.state_patch[STATE_QUOTA_BUDGET].clone().unwrap())
                .unwrap();
        let done1 = guard
            .evaluate(
                "model.done",
                &json!({"model": "gemini/flash", "usage": {"input_tokens": 50, "output_tokens": 35}}),
                budget_after_switch,
                &BTreeMap::new(),
                1_100,
            )
            .unwrap();
        assert_eq!(done1.emit.len(), 1);
        assert_eq!(done1.emit[0].kind, EVENT_TRACE_QUOTA_WARNING);

        let budget_85: QuotaBudget =
            serde_json::from_value(done1.state_patch[STATE_QUOTA_BUDGET].clone().unwrap()).unwrap();
        let done2 = guard
            .evaluate(
                "model.done",
                &json!({"model": "gemini/flash", "usage": {"total_tokens": 20}}),
                budget_85,
                &BTreeMap::new(),
                1_200,
            )
            .unwrap();
        let budget_105: QuotaBudget =
            serde_json::from_value(done2.state_patch[STATE_QUOTA_BUDGET].clone().unwrap()).unwrap();
        let exhausted = guard
            .evaluate("model.call", &json!({}), budget_105, &BTreeMap::new(), 1_300)
            .expect_err("token budget cap must block model.call");
        assert!(exhausted.contains("token budget exhausted"), "{exhausted}");

        // 2. OOP `impromptu-models`: default-on `quota_guard` enforces cooldown on 429; live
        //    `config/reload` with `quota_guard.enabled = false` disables cooldown while keeping
        //    `echo` completion 100% functional.
        let (peer, _srv) = spawn_duplex_models_peer().await;
        send_hello(&peer, HostContext::default(), json!({})).await;
        let res: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.error".into(),
                    payload: json!({"model": "echo", "status": 429, "error_kind": "rate_limit"}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(res.state_patch.contains_key(&quota_mark_key("echo")));
        assert_eq!(res.emit[0].kind, EVENT_TRACE_QUOTA_COOLDOWN);

        assert!(
            matches!(res.decision, Some(impromptu_turn::StepDecision::Park(_))),
            "exhausted OOP 429 must return StepDecision::Park, got {:?}",
            res.decision
        );

        let parked: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({"model": "echo"}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(
            matches!(parked.decision, Some(impromptu_turn::StepDecision::Park(_))),
            "default-on OOP quota_guard must proactively park cooled model, got {:?}",
            parked.decision
        );

        let mut groups = BTreeMap::new();
        groups.insert(MODELS_NAME.into(), GroupConfigEntry { enabled: true, config: json!({}) });
        groups.insert(
            QUOTA_GUARD_NAME.into(),
            GroupConfigEntry { enabled: false, config: json!({}) },
        );
        let reloaded: ConfigReloadResult = peer
            .call_typed(
                METHOD_CONFIG_RELOAD,
                &ConfigReloadParams { config: Value::Null, group_configs: groups },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(reloaded.active_groups, vec!["models", "gemini"]);

        peer.call(
            METHOD_EVENT_HANDLE,
            serde_json::to_value(EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "echo"}),
                ..Default::default()
            })
            .unwrap(),
            None,
            None,
        )
        .await
        .expect("quota_guard disabled allows model.call immediately");

        let echo_val = peer
            .stream(
                METHOD_MODEL_COMPLETE,
                serde_json::to_value(ModelCompleteParams {
                    model: "echo".into(),
                    messages: vec![Message::user("still-works")],
                    tool_specs: Vec::new(),
                    stream: false,
                    effort: None,
                })
                .unwrap(),
                None,
                None,
                |_| Ok(()),
            )
            .await
            .unwrap();
        let echo: ModelCompleteResult = serde_json::from_value(echo_val).unwrap();
        assert!(echo.reply.text.contains("still-works"));
    }

    #[tokio::test]
    async fn oop_quota_guard_syncs_shared_store_marks_clears_watermarks_and_swap_caller() {
        use crate::policy::{quota_cleared_key, quota_mark_key, EVENT_QUOTA_CLEARED};
        use impromptu_core::plugin::{StateGetParams, METHOD_STATE_GET};
        use impromptu_turn::StepDecision;
        use std::collections::BTreeMap;
        use std::sync::Mutex;

        async fn spawn_peer_with_state() -> (
            RpcPeer,
            Arc<Mutex<BTreeMap<String, Value>>>,
            tokio::task::JoinHandle<Result<(), String>>,
        ) {
            let session_state: Arc<Mutex<BTreeMap<String, Value>>> =
                Arc::new(Mutex::new(BTreeMap::new()));
            let st_c = Arc::clone(&session_state);
            let mut host_reg = RpcRegistry::new();
            host_reg
                .register_rpc(METHOD_STATE_GET, move |raw: Value| {
                    let st_c = Arc::clone(&st_c);
                    async move {
                        let p: StateGetParams = serde_json::from_value(raw).unwrap();
                        let val = st_c.lock().unwrap().get(&p.key).cloned();
                        Ok(impromptu_core::plugin::StateGetResult { value: val })
                    }
                })
                .unwrap();
            let (agent_read, plugin_write) = tokio::io::duplex(64 * 1024);
            let (plugin_read, agent_write) = tokio::io::duplex(64 * 1024);
            let srv = tokio::spawn(async move {
                build_models_plugin().serve_io(plugin_read, plugin_write).await
            });
            let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);
            (peer, session_state, srv)
        }
        fn apply_patch(
            st: &Mutex<BTreeMap<String, Value>>,
            patch: &BTreeMap<String, Option<Value>>,
        ) {
            let mut g = st.lock().unwrap();
            for (k, v) in patch {
                match v {
                    Some(val) => {
                        g.insert(k.clone(), val.clone());
                    }
                    None => {
                        g.remove(k);
                    }
                }
            }
        }

        // Shared SQLite `Store` opened via `HostContext.store_target` (`resolve_store`).
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("shared.db");
        let shared = open_store_path(&db_path).unwrap();

        let (peer_a, st_a, _srv_a) = spawn_peer_with_state().await;
        send_hello(
            &peer_a,
            HostContext { store_target: Some(db_path.display().to_string()), ..Default::default() },
            json!({}),
        )
        .await;

        let (peer_b, st_b, _srv_b) = spawn_peer_with_state().await;
        send_hello(
            &peer_b,
            HostContext { store_target: Some(db_path.display().to_string()), ..Default::default() },
            json!({}),
        )
        .await;

        // 1. Agent A OOP `model.error` 429 persists shared quota mark to `Store`.
        let r_err: EventHandleResult = peer_a
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.error".into(),
                    payload: json!({"model": "gemini/oop-m", "status": 429, "error": "HTTP 429"}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&st_a, &r_err.state_patch);
        assert!(matches!(r_err.decision, Some(StepDecision::Park(_))));
        let actor = shared.default_caller().principal.clone();
        let mark_id = format!("state:{actor}:{}", quota_mark_key("gemini/oop-m"));
        assert!(
            shared.node_get(&mark_id).unwrap().is_some(),
            "OOP quota_guard must persist shared quota mark ({mark_id}) to Store"
        );

        // 2. Agent B OOP `model.call` sees Agent A's shared `Store` mark and parks proactively.
        let r_b_park: EventHandleResult = peer_b
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({"model": "gemini/oop-m"}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(
            matches!(r_b_park.decision, Some(StepDecision::Park(_))),
            "sibling OOP quota_guard must observe shared Store quota mark: {r_b_park:?}"
        );

        // 3. Direct `quota.cleared` on Agent B writes local `quota.cleared.<m>` watermark into
        //    `st_b`, and the next `model.call` merges host `state/get` + `Store` so the older
        //    sibling Store mark does NOT re-park Agent B.
        let r_b_clear: EventHandleResult = peer_b
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_QUOTA_CLEARED.into(),
                    payload: json!({"turn": false, "model": "gemini/oop-m"}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&st_b, &r_b_clear.state_patch);
        assert!(st_b.lock().unwrap().contains_key(&quota_cleared_key("gemini/oop-m")));

        let r_b_resumed: EventHandleResult = peer_b
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({"model": "gemini/oop-m"}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(
            r_b_resumed.decision.is_none(),
            "local quota.cleared watermark must suppress older shared Store mark: {r_b_resumed:?}"
        );

        // 4. Agent B OOP `model.done` deletes shared `Store` mark AND appends `quota.cleared` event.
        let r_b_done: EventHandleResult = peer_b
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.done".into(),
                    payload: json!({"model": "gemini/oop-m"}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&st_b, &r_b_done.state_patch);
        assert!(
            shared.node_get(&mark_id).unwrap().is_none(),
            "OOP model.done must clear shared Store quota mark ({mark_id})"
        );
        let cleared_evs = shared.events_since(0, None).unwrap();
        assert!(
            cleared_evs
                .iter()
                .any(|e| e.kind == EVENT_QUOTA_CLEARED && e.payload["model"] == "gemini/oop-m"),
            "OOP model.done must emit quota.cleared StoreEvent: {cleared_evs:?}"
        );

        // 5. `model.swap` ignores untrusted `payload["actor"]` and writes strictly to own caller.
        let r_swap: EventHandleResult = peer_a
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.swap".into(),
                    payload: json!({
                        "turn": false,
                        "model": "echo",
                        "actor": "agent:victim",
                    }),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&st_a, &r_swap.state_patch);
        assert!(
            shared.node_get("state:agent:victim:model_hint").unwrap().is_none(),
            "model.swap must ignore untrusted payload.actor"
        );
        assert_eq!(
            shared
                .node_get(&format!("state:{actor}:model_hint"))
                .unwrap()
                .expect("model.swap must persist model_hint under store default_caller")
                .body["model"],
            "echo"
        );

        // 6. Untrusted `payload.untrusted = true` is rejected on both `model.swap` and `model.fork`.
        let err_swap = peer_a
            .call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.swap".into(),
                    payload: json!({"model": "echo", "untrusted": true}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .expect_err("untrusted payload on model.swap must be refused");
        assert!(err_swap.message.contains("untrusted"), "{err_swap:?}");

        let err_fork = peer_a
            .call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_MODEL_FORK.into(),
                    payload: json!({"branch": "b2", "untrusted": true}),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .expect_err("untrusted payload on model.fork must be refused");
        assert!(err_fork.message.contains("untrusted"), "{err_fork:?}");

        // 7. `delegated_state_put_fn` on an ambient-caller Store binds to `principal` instead of
        //    elevating to `"store"`.
        struct CallerRecorder(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
        impl impromptu_core::Plugin for CallerRecorder {
            fn name(&self) -> &str {
                "caller_recorder"
            }
            fn register(
                &self,
                ctx: &mut impromptu_core::Context,
            ) -> std::result::Result<(), String> {
                let log = std::sync::Arc::clone(&self.0);
                ctx.func(impromptu_core::Func::on(
                    "caller_recorder.before",
                    ["store.commit.before"],
                    move |inp, _| {
                        let log = std::sync::Arc::clone(&log);
                        async move {
                            let caller = inp.payload()["caller"].as_str().unwrap_or("").to_string();
                            log.lock().unwrap().push(caller.clone());
                            if caller == impromptu_store::STORE_PRINCIPAL {
                                return Err("must not write as store".into());
                            }
                            Ok(impromptu_core::Output::default())
                        }
                    },
                ));
                Ok(())
            }
        }
        let seen_callers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let ambient_store = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()))
            .ensure_hooks("mem")
            .unwrap();
        ambient_store
            .install_hook_plugin(&CallerRecorder(std::sync::Arc::clone(&seen_callers)))
            .unwrap();
        let mut patch = BTreeMap::new();
        patch.insert("model_hint".into(), Some(json!({"model": "echo"})));
        let put_fn = crate::policy::delegated_state_put_fn(&ambient_store, "agent:worker-x");
        put_fn(patch).await.expect("delegated_state_put_fn should succeed as bound agent");
        assert_eq!(seen_callers.lock().unwrap().as_slice(), ["agent:worker-x"]);
        assert_eq!(
            ambient_store.node_get("state:agent:worker-x:model_hint").unwrap().unwrap().body
                ["model"],
            "echo"
        );
    }
}
