//! Standalone OOP `plugin.toml` server (`impromptu-models`) powered by [`PluginBuilder`].

use crate::advisor::{
    advisor_tool_decl, run_advisor_consultation_metered, AdvisorConfig, AdvisorInvocation,
    AdvisorLedger, ADVISOR_TOOL_NAME, EVENT_MODEL_ADVISOR_COMPLETED,
};
use crate::catalog::{
    apply_discovery_payload, record_completion_err, record_completion_ok,
    try_apply_discovery_payload_with_caller, try_record_completion_err_with_caller,
    try_record_completion_ok_with_caller,
};
use crate::virtual_model::{
    branch_scope_state_key, fork_branch_virtual_state, load_branch_virtual_state, plan_model_fork,
    resolve_branch_lineage_from_state, save_branch_virtual_state, sticky_policy_pins_reason,
    BranchScope, BranchVirtualState, DeclarativeVirtualModel, RouteReason, VirtualModelState,
    EVENT_MODEL_FORK, STATE_MODELS_BRANCH,
};
use crate::local_io::{
    run_command_pgid, scrub_std_child_env, try_load_optional_config_value, CommandRunOutcome,
};
use impromptu_core::agent::{
    Message, ModelCompleteParams, ModelCompleteResult, ModelReply, ModelRpcError, ReasoningEffort,
    StreamChunk, METHOD_MODEL_COMPLETE,
};
use impromptu_core::pkg::runtime::resolve_role_and_swarm_models;
use impromptu_core::plugin::{
    Capability, EmitMsg, EventHandleResult, EventParams, ModelDecl, PluginBuilder, PluginPeerSlot,
    ToolCallEnvelope, ToolCallResult,
};
use impromptu_core::redact::redact_secrets;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    is_noop_target, redact_uri_passwords_in_text, BridgeStoreBackend, Caller, Node, NodeQuery,
    PluginStoreHost, StoreBackend, StoreBackendExt, StoreTarget, PERMISSION_DENIED_PREFIX,
};
use impromptu_core::{StateFn, StatePutFn};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub const EVENT_CATALOG_DELTA: &str = "catalog.delta";
pub const EVENT_MODELS_REFRESH: &str = "models.refresh";

/// Outer callback timeout declared in lockstep with `packages/models/plugin.toml` for
/// `model.call`, `model.error`, and `model.done` (with `OnTimeout::FailClosed`).
const MODEL_LIFECYCLE_CALLBACK_TIMEOUT_MS: u64 = 15_000;

/// Shared inner deadline bounding all `state/get` and synchronous `Store` I/O inside
/// `model.call`, `model.error`, and `model.done` strictly below both the `15 s` callback timeout
/// and the `5 s` `DEFAULT_CALLBACK_TIMEOUT_MS` fallback so transient stalls degrade to LKG state.
const DEFAULT_INNER_IO_DEADLINE_MS: u64 = 3_000;

const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);
const BRIDGE_PLUGIN_CALLER: &str = "agent:plugin.models";
const BRIDGE_TABLES_DENIED_MSG: &str = "models: capability 'tables' denied for Store bridge";

type StoreOpener = Arc<
    dyn Fn(&str, Option<&Path>) -> Result<Arc<dyn StoreBackend>, String> + Send + Sync + 'static,
>;

#[derive(Clone)]
enum StoreSource {
    Direct(StoreOpener),
    Bridge,
}

#[derive(Clone)]
enum OpenedStore {
    Direct(Arc<dyn StoreBackend>),
    Bridged { backend: Arc<dyn StoreBackend>, emit_granted: bool },
}

impl OpenedStore {
    fn backend(&self) -> &Arc<dyn StoreBackend> {
        match self {
            Self::Direct(st) | Self::Bridged { backend: st, .. } => st,
        }
    }

    fn direct(&self) -> Option<&Arc<dyn StoreBackend>> {
        match self {
            Self::Direct(st) => Some(st),
            Self::Bridged { .. } => None,
        }
    }
}

fn expand_home_path(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

fn resolve_host_store_config_path(cfg_path: Option<&Path>, target: &StoreTarget) -> Option<PathBuf> {
    if let Some(p) = cfg_path {
        return Some(p.to_path_buf());
    }
    if let Some(raw) = std::env::var("IMP_CONFIG_PATH")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        return Some(expand_home_path(&raw));
    }
    if matches!(target, StoreTarget::Uri(_)) {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|s| !s.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            })
            .unwrap_or_else(|| PathBuf::from(".config"));
        let default = base.join("impromptu/config.toml");
        return default.exists().then_some(default);
    }
    None
}

fn host_store_opener(host: Arc<dyn PluginStoreHost>) -> StoreOpener {
    Arc::new(move |raw: &str, cfg_path: Option<&Path>| {
        let target = StoreTarget::parse(raw).map_err(|e| redact_uri_passwords_in_text(&e))?;
        let eff_cfg = resolve_host_store_config_path(cfg_path, &target);
        host.open_from_config(&target, eff_cfg.as_deref())
            .map_err(|e| redact_uri_passwords_in_text(&e))
    })
}

fn build_bridge_store_backend(
    slot: PluginPeerSlot,
    handle: tokio::runtime::Handle,
) -> Arc<dyn StoreBackend> {
    Arc::new(BridgeStoreBackend::new(Arc::new(move |method: &str, params: Value| {
        let slot = slot.clone();
        let method = method.to_string();
        let cancel = slot.stop.clone();
        handle.block_on(async move {
            let peer = tokio::time::timeout(STORE_BRIDGE_TIMEOUT, slot.wait())
                .await
                .map_err(|_| {
                    RpcError::new(
                        RpcErrorCode::InternalError,
                        "timed out waiting for Store bridge peer",
                    )
                })?
                .ok_or_else(|| {
                    RpcError::new(RpcErrorCode::InternalError, "Store bridge peer unavailable")
                })?
                .clone();
            peer.call(&method, params, Some(STORE_BRIDGE_TIMEOUT), Some(cancel)).await
        })
    })))
}

#[derive(Clone)]
struct OopIoHooks {
    inner_deadline: Duration,
    store_source: StoreSource,
}

impl Default for OopIoHooks {
    fn default() -> Self {
        Self {
            inner_deadline: Duration::from_millis(DEFAULT_INNER_IO_DEADLINE_MS),
            store_source: StoreSource::Bridge,
        }
    }
}

/// Single-flight gate for offloading synchronous `Store` calls to `spawn_blocking` under a
/// deadline without accumulating blocking threads when a prior call is still wedged.
#[derive(Clone)]
struct SingleFlightGate {
    sem: Arc<tokio::sync::Semaphore>,
    current_gen: Arc<std::sync::atomic::AtomicU64>,
    wedged_gen: Arc<std::sync::atomic::AtomicU64>,
}

impl SingleFlightGate {
    fn new() -> Self {
        Self {
            sem: Arc::new(tokio::sync::Semaphore::new(1)),
            current_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            wedged_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    fn is_wedged(&self) -> bool {
        let cur = self.current_gen.load(std::sync::atomic::Ordering::Acquire);
        cur != 0 && self.wedged_gen.load(std::sync::atomic::Ordering::Acquire) == cur
    }

    async fn run_blocking<T, F>(
        &self,
        deadline: Option<tokio::time::Instant>,
        f: F,
    ) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        if deadline.is_some_and(|dl| tokio::time::Instant::now() >= dl) {
            return Err("inner I/O deadline exhausted".into());
        }
        let permit = match self.sem.clone().try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
                if self.is_wedged() {
                    return Err("store blocking gate wedged".into());
                }
                match deadline {
                    Some(dl) => {
                        match tokio::time::timeout_at(dl, self.sem.clone().acquire_owned()).await {
                            Ok(Ok(p)) => p,
                            Ok(Err(_)) => return Err("store blocking gate closed".into()),
                            Err(_) => return Err("store blocking gate timed out".into()),
                        }
                    }
                    None => self
                        .sem
                        .clone()
                        .acquire_owned()
                        .await
                        .map_err(|_| "store blocking gate closed".to_string())?,
                }
            }
        };
        let my_gen = self.current_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let out = f();
            let _ = tx.send(out);
        });
        match deadline {
            Some(dl) => match tokio::time::timeout_at(dl, rx).await {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(_)) => Err("store blocking task cancelled".into()),
                Err(_) => {
                    self.wedged_gen.store(my_gen, std::sync::atomic::Ordering::Release);
                    Err("store blocking task timed out".into())
                }
            },
            None => rx.await.map_err(|_| "store blocking task cancelled".to_string()),
        }
    }
}

/// Deadline-bounded host `state/get` reader that short-circuits subsequent calls after a timeout
/// and records failures so callers preserve LKG state instead of resetting to defaults.
#[derive(Clone)]
struct BoundedSlotReader {
    slot: PluginPeerSlot,
    deadline: tokio::time::Instant,
    failed: Arc<std::sync::atomic::AtomicBool>,
    timed_out: Arc<std::sync::atomic::AtomicBool>,
}

impl BoundedSlotReader {
    fn new(slot: PluginPeerSlot, deadline: tokio::time::Instant) -> Self {
        Self {
            slot,
            deadline,
            failed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            timed_out: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    fn is_failed(&self) -> bool {
        self.failed.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn is_timed_out(&self) -> bool {
        self.timed_out.load(std::sync::atomic::Ordering::Relaxed)
    }

    async fn get(&self, key: &str) -> Result<Option<Value>, ()> {
        if self.is_timed_out() || tokio::time::Instant::now() >= self.deadline {
            self.failed.store(true, std::sync::atomic::Ordering::Relaxed);
            self.timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
            return Err(());
        }
        match tokio::time::timeout_at(self.deadline, self.slot.state_get(key)).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => {
                self.failed.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(())
            }
            Err(_) => {
                self.failed.store(true, std::sync::atomic::Ordering::Relaxed);
                self.timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(())
            }
        }
    }

    fn as_state_fn(&self) -> Option<StateFn> {
        let reader = self.clone();
        Some(Arc::new(move |k: String| {
            let reader = reader.clone();
            Box::pin(async move {
                // OOP `state/get` is own-namespace scoped; sibling Store marks are folded
                // directly from `open_store` in `fetch_shared_quota_state`.
                if k.starts_with("nodes?") {
                    return Ok(None);
                }
                Ok(reader.get(&k).await.ok().flatten())
            })
        }))
    }
}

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
        effort: Option<ReasoningEffort>,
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
    virtual_models: BTreeMap<String, DeclarativeVirtualModel>,
    advisor: Option<AdvisorConfig>,
    validate_err: Option<String>,
}

struct ModelsRuntimeState {
    runtime: Option<Arc<ActiveModelRuntime>>,
    models_group_cfg: Option<ModelsGroupConfig>,
    store_target: Option<String>,
    config_path: Option<PathBuf>,
    store: Option<OpenedStore>,
    store_gen: u64,
    bridge_tables_granted: bool,
    bridge_emit_granted: bool,
    open_gate: SingleFlightGate,
    read_gate: SingleFlightGate,
    write_gate: SingleFlightGate,
    role: Option<String>,
    models_enabled: bool,
    quota_guard: Option<crate::policy::QuotaGuard>,
    budget: crate::policy::QuotaBudget,
    scope_usage: crate::quota_scope::PersonalCapUsage,
    marks: BTreeMap<String, crate::policy::QuotaMark>,
    cleared: BTreeMap<String, u64>,
    profiles: BTreeMap<String, crate::wire::QuotaProfile>,
    last_model_hint: Option<Value>,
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
            store_target: None,
            config_path: None,
            store: None,
            store_gen: 0,
            bridge_tables_granted: false,
            bridge_emit_granted: false,
            open_gate: SingleFlightGate::new(),
            read_gate: SingleFlightGate::new(),
            write_gate: SingleFlightGate::new(),
            role: None,
            models_enabled: true,
            quota_guard: Some(crate::policy::QuotaGuard::default()),
            budget: crate::policy::QuotaBudget::default(),
            scope_usage: crate::quota_scope::PersonalCapUsage::default(),
            marks: BTreeMap::new(),
            cleared: BTreeMap::new(),
            profiles: BTreeMap::new(),
            last_model_hint: None,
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

fn store_state_put_fn(store: Option<&OpenedStore>, role: Option<&str>) -> Option<StatePutFn> {
    let st = store?.direct()?;
    let principal = crate::policy::resolve_store_state_principal(st.as_ref(), role);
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
    scrub_std_child_env(&mut pc);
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
    use impromptu_core::plugin::{CallbackDecl, CallbackMode, OnTimeout, StateView};
    let m = g.models_enabled;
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
        out.push(cb(EVENT_MODELS_REFRESH, CallbackMode::Blocking, 0, StateView::None));
        out.push(cb("model.swap", CallbackMode::Blocking, -25, StateView::Delta));
        out.push(cb("model.fork", CallbackMode::Blocking, -25, StateView::Delta));
    }
    if m || q {
        for pat in ["model.call", "model.error", "model.done"] {
            let mut decl = cb(pat, CallbackMode::Blocking, -20, StateView::Delta);
            decl.timeout_ms = Some(MODEL_LIFECYCLE_CALLBACK_TIMEOUT_MS);
            decl.on_timeout = OnTimeout::FailClosed;
            out.push(decl);
        }
    }
    if q {
        out.push(cb("quota.cleared", CallbackMode::Blocking, -20, StateView::Own));
    }
    if q {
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

        // Phase 2: commit atomically across both groups (`models` + `quota_guard`).
        g.models_enabled = next_models_enabled;
        g.models_group_cfg = next_models_cfg;
        if !next_models_enabled {
            g.virtual_in_flight = None;
        }
        g.quota_guard = next_qg;
    }
    let mut active = Vec::new();
    if g.models_enabled {
        active.push(crate::policy::MODELS_NAME.to_string());
    }
    if g.quota_guard.is_some() {
        active.push(crate::policy::QUOTA_GUARD_NAME.to_string());
    }
    Ok(active)
}

fn lock_state<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

async fn resolve_store(
    state: &Arc<Mutex<ModelsRuntimeState>>,
    source: &StoreSource,
    slot: &PluginPeerSlot,
    deadline: Option<tokio::time::Instant>,
) -> Result<Option<OpenedStore>, String> {
    let (target, cfg_path, store_gen, gate, tables_granted, emit_granted) = {
        let g = lock_state(state);
        if let Some(ref s) = g.store {
            return Ok(Some(s.clone()));
        }
        (
            g.store_target.clone(),
            g.config_path.clone(),
            g.store_gen,
            g.open_gate.clone(),
            g.bridge_tables_granted,
            g.bridge_emit_granted,
        )
    };
    let Some(t) = target.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if is_noop_target(&t) {
        return Ok(None);
    }
    match source {
        StoreSource::Direct(opener) => {
            let opener = Arc::clone(opener);
            let state_bg = Arc::clone(state);
            let opened = gate
                .run_blocking(deadline, move || {
                    let backend = (opener)(&t, cfg_path.as_deref())
                        .map_err(|e| redact_uri_passwords_in_text(&e))?;
                    let store = OpenedStore::Direct(backend);
                    let mut g = lock_state(&state_bg);
                    if g.store_gen == store_gen && g.store.is_none() {
                        g.store = Some(store.clone());
                    }
                    Ok::<OpenedStore, String>(store)
                })
                .await??;
            let g = lock_state(state);
            if g.store_gen == store_gen {
                Ok(g.store.clone().or(Some(opened)))
            } else {
                Ok(None)
            }
        }
        StoreSource::Bridge => {
            StoreTarget::parse(&t).map_err(|e| redact_uri_passwords_in_text(&e))?;
            if !tables_granted {
                return Err(BRIDGE_TABLES_DENIED_MSG.into());
            }
            let backend =
                build_bridge_store_backend(slot.clone(), tokio::runtime::Handle::current());
            let opened = OpenedStore::Bridged { backend, emit_granted };
            let mut g = lock_state(state);
            if g.store_gen == store_gen {
                if g.store.is_none() {
                    g.store = Some(opened.clone());
                }
                Ok(g.store.clone().or(Some(opened)))
            } else {
                Ok(None)
            }
        }
    }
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

async fn apply_discovery_to_opened(
    opened: OpenedStore,
    label: &str,
    prov: String,
    payload: Value,
) -> Result<(), String> {
    match opened {
        OpenedStore::Direct(store) => {
            tokio::task::spawn_blocking(move || {
                apply_discovery_payload(store.as_ref(), &prov, &payload);
            })
            .await
            .map_err(|e| format!("{label} join error: {e}"))
        }
        OpenedStore::Bridged { backend, emit_granted } => {
            tokio::task::spawn_blocking(move || {
                let caller = Caller::raw(BRIDGE_PLUGIN_CALLER);
                try_apply_discovery_payload_with_caller(
                    backend.as_ref(),
                    &caller,
                    &prov,
                    &payload,
                    emit_granted,
                )
            })
            .await
            .map_err(|e| format!("{label} join error: {e}"))?
            .map_err(|e| redact_uri_passwords_in_text(&e))
        }
    }
}

async fn record_ok_to_opened(
    opened: OpenedStore,
    prov: &str,
    target: &str,
    meta: serde_json::Map<String, Value>,
) -> Result<(), String> {
    match opened {
        OpenedStore::Direct(store) => {
            record_completion_ok(&store, prov, target, meta).await;
            Ok(())
        }
        OpenedStore::Bridged { backend, .. } => try_record_completion_ok_with_caller(
            backend,
            Caller::raw(BRIDGE_PLUGIN_CALLER),
            prov,
            target,
            meta,
        )
        .await
        .map_err(|e| redact_uri_passwords_in_text(&e)),
    }
}

async fn record_err_to_opened(
    opened: OpenedStore,
    prov: &str,
    target: &str,
    err: &ModelRpcError,
) -> Result<(), String> {
    match opened {
        OpenedStore::Direct(store) => {
            record_completion_err(&store, prov, target, err).await;
            Ok(())
        }
        OpenedStore::Bridged { backend, .. } => try_record_completion_err_with_caller(
            backend,
            Some(Caller::raw(BRIDGE_PLUGIN_CALLER)),
            prov,
            target,
            err,
        )
        .await
        .map_err(|e| redact_uri_passwords_in_text(&e)),
    }
}

fn catalog_rpc_error(err: String) -> RpcError {
    let redacted = redact_uri_passwords_in_text(&err);
    let code = if redacted == BRIDGE_TABLES_DENIED_MSG
        || redacted.starts_with(PERMISSION_DENIED_PREFIX)
    {
        RpcErrorCode::Forbidden
    } else {
        RpcErrorCode::InternalError
    };
    RpcError::new(code, redacted)
}

async fn apply_catalog_event(
    state: &Arc<Mutex<ModelsRuntimeState>>,
    source: &StoreSource,
    slot: &PluginPeerSlot,
    kind: &str,
    payload: Value,
) -> Result<(), String> {
    let Some(store) = resolve_store(state, source, slot, None).await? else {
        return Ok(());
    };
    if kind == EVENT_MODELS_REFRESH {
        let prov = payload.get("provider").and_then(Value::as_str).unwrap_or("models").to_string();
        let p_val = payload.get("payload").cloned().unwrap_or(payload);
        return apply_discovery_to_opened(store, "models.refresh", prov, p_val).await;
    }
    if let Some(prov) = kind.strip_suffix(".discovered").filter(|s| !s.is_empty()) {
        return apply_discovery_to_opened(store, kind, prov.to_string(), payload).await;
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
        return record_ok_to_opened(store, prov, "", map).await;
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
            return record_err_to_opened(store, &prov, &parsed.target, err).await;
        }
        if parsed.is_discovery {
            return apply_discovery_to_opened(store, "catalog.delta discovery", prov, parsed.meta)
                .await;
        }
        let map = match parsed.meta {
            Value::Object(m) => m,
            other => {
                let mut m = serde_json::Map::new();
                m.insert("catalog_delta".into(), other);
                m
            }
        };
        return record_ok_to_opened(store, &prov, &parsed.target, map).await;
    }
    Ok(())
}

fn build_runtime_from_hello(
    cfg_path: Option<PathBuf>,
    inline_cfg: Value,
    role: Option<String>,
    model_override: Option<String>,
) -> LoadedModelsCfg {
    let loaded = (|| -> Result<ModelsExecConfig, String> {
        let file_cfg = match cfg_path.as_deref() {
            Some(p) => try_load_optional_config_value(p)?.map(|root_val| (p, root_val)),
            None => None,
        };
        if let Some((p, root_val)) = file_cfg {
            load_exec_cfg(&root_val, Some(p), role.as_deref(), model_override)
        } else {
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
    LoadedModelsCfg { runtime, virtual_models, advisor: mc.advisor, validate_err }
}

fn models_model_decl() -> ModelDecl {
    ModelDecl { name: "models".into(), schemes: vec!["echo".into()], ..Default::default() }
}

fn active_oop_models(g: &ModelsRuntimeState) -> Vec<ModelDecl> {
    let mut out = Vec::new();
    if g.models_enabled {
        out.push(models_model_decl());
    }
    out
}

fn active_oop_tools(g: &ModelsRuntimeState) -> Vec<impromptu_core::plugin::ToolDecl> {
    let mut out = Vec::new();
    if g.models_enabled && g.advisor.as_ref().is_some_and(|a| a.enabled) {
        out.push(advisor_tool_decl());
    }
    out
}

struct BoundedQuotaSnapshot {
    marks: BTreeMap<String, crate::policy::QuotaMark>,
    cleared: BTreeMap<String, u64>,
    profiles: BTreeMap<String, crate::wire::QuotaProfile>,
    authoritative: bool,
    fresh_profiles: bool,
}

fn sync_lkg_quota_snapshot(
    g: &mut ModelsRuntimeState,
    queried_models: &[String],
    snap: &BoundedQuotaSnapshot,
    had_store: bool,
) {
    if snap.authoritative {
        for m in queried_models {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(mk) = snap.marks.get(trimmed) {
                g.marks.insert(trimmed.to_string(), mk.clone());
            } else {
                g.marks.remove(trimmed);
            }
            if let Some(&ts) = snap.cleared.get(trimmed) {
                g.cleared.insert(trimmed.to_string(), ts);
            } else {
                g.cleared.remove(trimmed);
            }
        }
        if had_store {
            for (k, v) in &snap.marks {
                g.marks.insert(k.clone(), v.clone());
            }
            for (k, &ts) in &snap.cleared {
                let entry = g.cleared.entry(k.clone()).or_insert(0);
                *entry = (*entry).max(ts);
            }
        }
    }
    if snap.fresh_profiles {
        for m in queried_models {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(p) = snap.profiles.get(trimmed) {
                g.profiles.insert(trimmed.to_string(), p.clone());
            } else {
                g.profiles.remove(trimmed);
            }
        }
    }
}

struct BoundedQuotaQuery<'a> {
    slot_reader: &'a BoundedSlotReader,
    skip_slot_marks: bool,
    read_sibling_marks_via_slot: bool,
    open_store: Option<&'a OpenedStore>,
    store_open_failed: bool,
    read_gate: &'a SingleFlightGate,
    deadline: tokio::time::Instant,
    models: &'a [String],
    now_ms: u64,
    default_cooldown_ms: u64,
}

struct LkgQuotaState {
    marks: BTreeMap<String, crate::policy::QuotaMark>,
    cleared: BTreeMap<String, u64>,
    profiles: BTreeMap<String, crate::wire::QuotaProfile>,
}

async fn fetch_bounded_quota_snapshot(
    q: BoundedQuotaQuery<'_>,
    lkg: LkgQuotaState,
) -> BoundedQuotaSnapshot {
    let mut fresh_marks: BTreeMap<String, crate::policy::QuotaMark> = BTreeMap::new();
    let mut fresh_cleared: BTreeMap<String, u64> = BTreeMap::new();

    if !q.skip_slot_marks {
        for m in q.models {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                continue;
            }
            if q.slot_reader.is_timed_out() {
                break;
            }
            if let Ok(Some(val)) = q.slot_reader.get(&crate::policy::quota_mark_key(trimmed)).await
            {
                if let Ok(mut mk) = serde_json::from_value::<crate::policy::QuotaMark>(val) {
                    if mk.model.is_empty() {
                        mk.model = trimmed.to_string();
                    }
                    let replace = fresh_marks.get(trimmed).is_none_or(|prev| {
                        mk.until_ms > prev.until_ms
                            || (mk.until_ms == prev.until_ms
                                && mk.marked_at_ms > prev.marked_at_ms)
                    });
                    let strikes = fresh_marks
                        .get(trimmed)
                        .map_or(mk.strikes, |prev| prev.strikes.max(mk.strikes));
                    if replace {
                        mk.strikes = strikes;
                        fresh_marks.insert(trimmed.to_string(), mk);
                    } else if let Some(prev) = fresh_marks.get_mut(trimmed) {
                        prev.strikes = strikes;
                    }
                }
            }
            if q.slot_reader.is_timed_out() {
                break;
            }
            if let Ok(Some(val)) =
                q.slot_reader.get(&crate::policy::quota_cleared_key(trimmed)).await
            {
                if let Some(ts) =
                    val.get("cleared_at_ms").and_then(Value::as_u64).or_else(|| val.as_u64())
                {
                    let entry = fresh_cleared.entry(trimmed.to_string()).or_insert(0);
                    *entry = (*entry).max(ts);
                }
            }
        }
    }

    let mut store_failed = q.store_open_failed;
    if q.read_sibling_marks_via_slot {
        // The A2 Store bridge scrubs `state:*` nodes from `StoreRead::Nodes`, so standalone
        // bridged OOP reads sibling `quota_state` marks through `state/get` instead of
        // requesting `graph.read`.
        if q.slot_reader.is_timed_out() {
            store_failed = true;
        } else {
            match q.slot_reader.get(crate::policy::NODES_QUOTA_STATE_QUERY).await {
                Ok(Some(raw_nodes)) => {
                    if let Ok(nodes) = serde_json::from_value::<Vec<Node>>(raw_nodes) {
                        crate::policy::fold_state_nodes_into_marks(
                            &nodes,
                            &mut fresh_marks,
                            &mut fresh_cleared,
                        );
                    }
                }
                Ok(None) => {}
                Err(()) => {
                    store_failed = true;
                }
            }
        }
    }
    let mut fresh_profiles: Option<BTreeMap<String, crate::wire::QuotaProfile>> = None;
    match q.open_store {
        Some(OpenedStore::Direct(st)) => {
            let st_bg = Arc::clone(st);
            let models_owned = q.models.to_vec();
            let now_ms = q.now_ms;
            let default_cooldown_ms = q.default_cooldown_ms;
            match q
                .read_gate
                .run_blocking(Some(q.deadline), move || {
                    let nodes = st_bg.node_query(NodeQuery {
                        tags: vec![crate::policy::TAG_QUOTA_STATE.into()],
                        limit: Some(500),
                        ..Default::default()
                    })?;
                    let profiles = crate::policy::read_normalized_store_profiles(
                        Some(st_bg.as_ref()),
                        &models_owned,
                        now_ms,
                        default_cooldown_ms,
                    );
                    Ok::<_, String>((nodes, profiles))
                })
                .await
            {
                Ok(Ok((nodes, profiles))) => {
                    crate::policy::fold_state_nodes_into_marks(
                        &nodes,
                        &mut fresh_marks,
                        &mut fresh_cleared,
                    );
                    fresh_profiles = Some(profiles);
                }
                Ok(Err(_)) | Err(_) => {
                    store_failed = true;
                }
            }
        }
        Some(OpenedStore::Bridged { backend, .. }) => {
            let st_bg = Arc::clone(backend);
            let models_owned = q.models.to_vec();
            let now_ms = q.now_ms;
            let default_cooldown_ms = q.default_cooldown_ms;
            match q
                .read_gate
                .run_blocking(Some(q.deadline), move || {
                    crate::policy::try_read_normalized_store_profiles(
                        st_bg.as_ref(),
                        &models_owned,
                        now_ms,
                        default_cooldown_ms,
                    )
                })
                .await
            {
                Ok(Ok(profiles)) => {
                    fresh_profiles = Some(profiles);
                }
                Ok(Err(_)) | Err(_) => {
                    store_failed = true;
                }
            }
        }
        None => {}
    }

    crate::policy::apply_cleared_watermarks(&mut fresh_marks, &fresh_cleared);
    let slot_failed = !q.skip_slot_marks && q.slot_reader.is_failed();
    if !q.skip_slot_marks && !slot_failed && !store_failed {
        return BoundedQuotaSnapshot {
            marks: fresh_marks,
            cleared: fresh_cleared,
            profiles: fresh_profiles.unwrap_or_default(),
            authoritative: true,
            fresh_profiles: true,
        };
    }

    let mut out_marks = lkg.marks;
    for (k, v) in fresh_marks {
        if out_marks.get(&k).is_none_or(|prev| v.until_ms > prev.until_ms) {
            out_marks.insert(k, v);
        }
    }
    let mut out_cleared = lkg.cleared;
    for (k, ts) in fresh_cleared {
        let entry = out_cleared.entry(k).or_insert(0);
        *entry = (*entry).max(ts);
    }
    if !q.skip_slot_marks {
        crate::policy::apply_cleared_watermarks(&mut out_marks, &out_cleared);
    }
    let has_fresh_profiles = fresh_profiles.is_some();
    let out_profiles = fresh_profiles.unwrap_or(lkg.profiles);
    BoundedQuotaSnapshot {
        marks: out_marks,
        cleared: out_cleared,
        profiles: out_profiles,
        authoritative: false,
        fresh_profiles: has_fresh_profiles,
    }
}

struct VirtualRouteCtx<'a> {
    slot_reader: &'a BoundedSlotReader,
    marks: &'a BTreeMap<String, crate::policy::QuotaMark>,
    cleared: &'a BTreeMap<String, u64>,
    store_profiles: &'a BTreeMap<String, crate::wire::QuotaProfile>,
    has_tool_results: bool,
    now_ms: u64,
    default_cooldown_ms: u64,
}

async fn resolve_oop_virtual_call(
    vm: &DeclarativeVirtualModel,
    ev: &EventParams,
    rctx: VirtualRouteCtx<'_>,
) -> Result<(OopVirtualInFlight, Option<(String, Value)>), String> {
    let sf = rctx.slot_reader.as_state_fn();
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
    let reason = RouteReason::from_turn_step(step, attempt, rctx.has_tool_results);

    let (branch, seed_patch) = match load_branch_virtual_state(&sf, &scope).await? {
        Some(existing) => (existing, None),
        None => {
            if let Some(seed) = lineage.as_ref().and_then(|l| l.fork_seed.clone()) {
                let f = seed.fork_to(scope.clone(), rctx.now_ms);
                let p = serde_json::to_value(&f).ok().map(|v| (branch_scope_state_key(&scope), v));
                (f, p)
            } else if let Some(ps) =
                lineage.as_ref().and_then(|l| l.parent_scope.clone()).filter(|p| p != &scope)
            {
                if let Some(parent_state) = load_branch_virtual_state(&sf, &ps).await? {
                    let f = parent_state.fork_to(scope.clone(), rctx.now_ms);
                    let p = serde_json::to_value(&f).ok().map(|v| (branch_scope_state_key(&scope), v));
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
    let now_i64 = i64::try_from(rctx.now_ms).unwrap_or(i64::MAX);
    let def_cd_i64 = i64::try_from(rctx.default_cooldown_ms).unwrap_or(i64::MAX);
    let is_healthy = |id: &str| {
        let clr = rctx.cleared.get(id).copied().unwrap_or(0);
        !rctx.marks.get(id).is_some_and(|m| m.is_active(rctx.now_ms))
            && rctx
                .store_profiles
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
    let sticky_hit = if sticky_policy_pins_reason(vm.sticky, reason) {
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
    build_models_plugin_with_hooks(OopIoHooks::default())
}

pub fn build_models_plugin_with_host(host: Arc<dyn PluginStoreHost>) -> PluginBuilder {
    build_models_plugin_with_hooks(OopIoHooks {
        inner_deadline: Duration::from_millis(DEFAULT_INNER_IO_DEADLINE_MS),
        store_source: StoreSource::Direct(host_store_opener(host)),
    })
}

#[doc(hidden)]
pub fn build_models_plugin_for_test(
    inner_deadline: Duration,
    store_opener: impl Fn(&str, Option<&Path>) -> Result<Arc<dyn StoreBackend>, String>
        + Send
        + Sync
        + 'static,
) -> PluginBuilder {
    build_models_plugin_with_hooks(OopIoHooks {
        inner_deadline,
        store_source: StoreSource::Direct(Arc::new(store_opener)),
    })
}

fn build_models_plugin_with_hooks(hooks: OopIoHooks) -> PluginBuilder {
    let state = Arc::new(Mutex::new(ModelsRuntimeState::default()));
    let s_hello = Arc::clone(&state);
    let s_comp = Arc::clone(&state);
    let s_ev_h = Arc::clone(&state);
    let s_ev_o = Arc::clone(&state);
    let s_reload = Arc::clone(&state);
    let s_tool = Arc::clone(&state);
    let hooks_ev_h = hooks.clone();
    let hooks_ev_o = hooks;
    let slot = PluginPeerSlot::new();
    let slot_ev = slot.clone();
    let slot_ev_o = slot.clone();
    let slot_tool = slot.clone();

    PluginBuilder::new("models")
        .version("0.1.0")
        .with_slot(slot)
        .model(models_model_decl())
        .on_tool_call(move |env: ToolCallEnvelope, cancel: CancellationToken| {
            let st = Arc::clone(&s_tool);
            let slot_t = slot_tool.clone();
            async move {
                if env.name != ADVISOR_TOOL_NAME {
                    return Err(RpcError::new(
                        RpcErrorCode::MethodNotFound,
                        format!("models: unknown tool '{}'", env.name),
                    ));
                }
                let (cfg, ledger, history, tool_names, enabled, emit_granted) = {
                    let g = lock_state(&st);
                    (
                        g.advisor.clone(),
                        g.advisor_ledger.clone(),
                        g.transcript.clone(),
                        g.tool_names.clone(),
                        g.models_enabled,
                        g.bridge_emit_granted,
                    )
                };
                let Some(cfg) = cfg.filter(|c| enabled && c.enabled) else {
                    return Err(RpcError::new(
                        RpcErrorCode::MethodNotFound,
                        format!("models: unknown tool '{}'", env.name),
                    ));
                };
                let sf = slot_state_fn(&slot_t);
                let scope = resolve_branch_lineage_from_state(&sf)
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
                    .map(|l| l.scope)
                    .unwrap_or_default();
                let cmd = cfg.cmd.clone();
                let model_id = cfg.model.trim().to_string();
                let timeout_ms = cfg.timeout_ms;
                let res = run_advisor_consultation_metered(
                    &cfg,
                    &ledger,
                    AdvisorInvocation {
                        router_instance_id: 0,
                        scope: &scope,
                        turn: env.turn,
                        history: &history,
                        tool_names: &tool_names,
                        raw_args: &env.args,
                        cancel,
                    },
                    move |msgs, call_cancel| async move {
                        if !cmd.is_empty() {
                            run_advisor_cmd(&cmd, &model_id, &msgs, timeout_ms, call_cancel).await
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
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                if emit_granted {
                    slot_t.try_emit(EmitMsg {
                        kind: EVENT_MODEL_ADVISOR_COMPLETED.into(),
                        payload: res.usage.to_payload(),
                        parts: Vec::new(),
                        priority: 0,
                        targets: Vec::new(),
                    });
                }
                Ok(ToolCallResult { text: Some(res.guidance), ..Default::default() })
            }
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
            let _ = apply_models_group_configs(&mut g, &hello.group_configs)?;
            g.runtime = Some(loaded.runtime);
            g.virtual_models = loaded.virtual_models;
            g.virtual_in_flight = None;
            g.advisor = loaded.advisor;
            g.advisor_ledger.clear();
            g.transcript.clear();
            g.tool_names.clear();
            let tables_granted =
                hello.granted.iter().any(|c| c == Capability::Tables.as_str());
            let emit_granted =
                hello.granted.iter().any(|c| c == Capability::EventsEmit.as_str());
            g.role = hello.host.role.clone();
            if g.store_target != hello.host.store_target
                || g.config_path != hello.host.config_path
            {
                g.store = None;
                g.store_gen = g.store_gen.saturating_add(1);
                g.budget = crate::policy::QuotaBudget::default();
                g.marks.clear();
                g.cleared.clear();
                g.profiles.clear();
                g.last_model_hint = None;
                g.open_gate = SingleFlightGate::new();
                g.read_gate = SingleFlightGate::new();
                g.write_gate = SingleFlightGate::new();
            } else if g.bridge_tables_granted != tables_granted
                || g.bridge_emit_granted != emit_granted
            {
                g.store = None;
                g.store_gen = g.store_gen.saturating_add(1);
            }
            g.bridge_tables_granted = tables_granted;
            g.bridge_emit_granted = emit_granted;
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
        .rpc_stream_method(METHOD_MODEL_COMPLETE, move |params: ModelCompleteParams, sink, _cancel| {
            let (rt, models_enabled) = {
                let mut g = lock_state(&s_comp);
                if !params.tool_specs.is_empty() {
                    g.tool_names = crate::advisor::extract_executor_tool_names(&params.tool_specs);
                }
                let rt = resolve_active_model_runtime(&g);
                (rt, g.models_enabled)
            };
            async move {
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
        .on_event_handle_with_trusted(move |ev: EventParams, trusted: BTreeMap<String, Value>| {
            let st = Arc::clone(&s_ev_h);
            let slot_ev = slot_ev.clone();
            let hooks = hooks_ev_h.clone();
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
                        lkg_marks,
                        lkg_cleared,
                        lkg_profiles,
                        lkg_model_hint,
                        virtual_models,
                        prev_in_flight,
                        role,
                        has_tool_results,
                        read_gate,
                        write_gate,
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
                            g.cleared.clone(),
                            g.profiles.clone(),
                            g.last_model_hint.clone(),
                            g.virtual_models.clone(),
                            prev,
                            g.role.clone(),
                            has_tr,
                            g.read_gate.clone(),
                            g.write_gate.clone(),
                        )
                    };

                    let has_virtual = models_enabled && !virtual_models.is_empty();
                    if policy.is_none() && !has_virtual {
                        return Ok(EventHandleResult::default());
                    }

                    let deadline = tokio::time::Instant::now() + hooks.inner_deadline;
                    let slot_reader = BoundedSlotReader::new(slot_ev.clone(), deadline);
                    let (open_store, store_open_failed) = match resolve_store(
                        &st,
                        &hooks.store_source,
                        &slot_ev,
                        Some(deadline),
                    )
                    .await
                    {
                        Ok(s) => (s, false),
                        Err(_) => (None, true),
                    };
                    let read_sibling_marks_via_slot =
                        matches!(hooks.store_source, StoreSource::Bridge)
                            && (open_store.is_some() || store_open_failed);

                    // Read `STATE_QUOTA_BUDGET` once up front when `quota_guard` is active so a
                    // virtual-model `model.call` can include `budget.active_model` in its single
                    // shared quota snapshot pass. Never reset LKG `budget` on error/timeout.
                    let mut budget_authoritative = false;
                    if policy.is_some() {
                        match slot_reader.get(crate::policy::STATE_QUOTA_BUDGET).await {
                            Ok(Some(v)) => {
                                if let Ok(b) =
                                    serde_json::from_value::<crate::policy::QuotaBudget>(v)
                                {
                                    budget = b;
                                    budget_authoritative = true;
                                }
                            }
                            Ok(None) => {
                                budget = crate::policy::QuotaBudget::default();
                                budget_authoritative = true;
                            }
                            Err(()) => {}
                        }
                    }

                    let mut fetched_model_hint: Option<Option<Value>> = None;
                    let mut model_hint_authoritative = false;
                    let is_clear =
                        ev.kind == crate::policy::EVENT_QUOTA_CLEARED || is_quota_cleared_relay;
                    let payload_model_str = ev.payload["model"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    if !is_clear && payload_model_str.is_none() {
                        match slot_reader.get("model_hint").await {
                            Ok(v) => {
                                model_hint_authoritative = true;
                                fetched_model_hint = Some(v);
                            }
                            Err(()) => {
                                fetched_model_hint = Some(lkg_model_hint.clone());
                            }
                        }
                    }
                    let hint_model = fetched_model_hint
                        .as_ref()
                        .and_then(Option::as_ref)
                        .and_then(|v| v.get("model"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);

                    let mut virt_patch: BTreeMap<String, Option<Value>> = BTreeMap::new();
                    let mut routed_phys: Option<String> = None;
                    let mut restored_logical_vm = false;
                    let mut staged_inflight: Option<OopVirtualInFlight> = None;
                    let mut active_vm_candidates: Option<Vec<String>> = None;
                    let mut prefetched_snapshot: Option<(Vec<String>, BoundedQuotaSnapshot)> = None;
                    let mut pending_branch_save: Option<(String, Value)> = None;

                    if has_virtual {
                        let now_ms = crate::policy::now_epoch_ms();
                        match ev.kind.as_str() {
                            "model.call" => {
                                let resolved_logical =
                                    payload_model_str.clone().or_else(|| hint_model.clone());
                                if let Some(vm) = resolved_logical
                                    .as_deref()
                                    .and_then(|id| virtual_models.get(id))
                                {
                                    let mut vm_check = vm.candidates.clone();
                                    if let Some(ref am) = budget.active_model {
                                        if !vm_check.contains(am) {
                                            vm_check.push(am.clone());
                                        }
                                    }
                                    let def_cd = policy
                                        .as_ref()
                                        .map_or(crate::policy::DEFAULT_QUOTA_COOLDOWN_MS, |p| {
                                            p.default_cooldown_ms
                                        });
                                    let snap = fetch_bounded_quota_snapshot(
                                        BoundedQuotaQuery {
                                            slot_reader: &slot_reader,
                                            skip_slot_marks: false,
                                            read_sibling_marks_via_slot,
                                            open_store: open_store.as_ref(),
                                            store_open_failed,
                                            read_gate: &read_gate,
                                            deadline,
                                            models: &vm_check,
                                            now_ms,
                                            default_cooldown_ms: def_cd,
                                        },
                                        LkgQuotaState {
                                            marks: lkg_marks.clone(),
                                            cleared: lkg_cleared.clone(),
                                            profiles: lkg_profiles.clone(),
                                        },
                                    )
                                    .await;
                                    let (inflight, seed) = resolve_oop_virtual_call(
                                        vm,
                                        &ev,
                                        VirtualRouteCtx {
                                            slot_reader: &slot_reader,
                                            marks: &snap.marks,
                                            cleared: &snap.cleared,
                                            store_profiles: &snap.profiles,
                                            has_tool_results,
                                            now_ms,
                                            default_cooldown_ms: def_cd,
                                        },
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
                                    prefetched_snapshot = Some((vm_check, snap));
                                }
                            }
                            "model.done" => {
                                if let Some(inf) = prev_in_flight {
                                    let sf = slot_reader.as_state_fn();
                                    let mut branch = load_branch_virtual_state(&sf, &inf.scope)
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
                                    if let Ok(bv) = serde_json::to_value(&branch) {
                                        let sk = branch_scope_state_key(&inf.scope);
                                        pending_branch_save = Some((sk.clone(), bv.clone()));
                                        virt_patch.insert(sk, Some(bv));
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
                        if let (Some(store), Some((bk, bv))) =
                            (open_store.as_ref().and_then(OpenedStore::direct), pending_branch_save)
                        {
                            let st_bg = Arc::clone(store);
                            let principal = crate::policy::resolve_store_state_principal(
                                st_bg.as_ref(),
                                role.as_deref(),
                            );
                            let mut patch = BTreeMap::new();
                            patch.insert(bk, Some(bv));
                            let _ = write_gate
                                .run_blocking(Some(deadline), move || {
                                    crate::policy::commit_delegated_state_patch_sync(
                                        st_bg.as_ref(),
                                        &principal,
                                        patch,
                                    )
                                })
                                .await;
                        }
                        let mut g = lock_state(&st);
                        if model_hint_authoritative {
                            if let Some(v) = fetched_model_hint {
                                g.last_model_hint = v;
                            }
                        }
                        if let Some((ref queried, ref snap)) = prefetched_snapshot {
                            sync_lkg_quota_snapshot(&mut g, queried, snap, open_store.is_some());
                        }
                        if let Some(inf) = staged_inflight {
                            g.virtual_in_flight = Some(inf);
                        }
                        return Ok(EventHandleResult {
                            state_patch: virt_patch,
                            ..Default::default()
                        });
                    };

                    let mut payload = ev.payload;
                    crate::quota_scope::apply_host_trusted(&mut payload, Some(&trusted));
                    if let Some(ref phys) = routed_phys {
                        payload["model"] = json!(phys);
                    }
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

                    let eval_now_ms = crate::policy::now_epoch_ms();
                    let (queried_models, snap) = match prefetched_snapshot {
                        Some((vm_models, vm_snap))
                            if check.iter().all(|m| vm_models.contains(m)) =>
                        {
                            (vm_models, vm_snap)
                        }
                        _ => {
                            // For `model.done`, read raw `Store` marks without local
                            // `quota.cleared.*` watermark suppression so a live sibling `Store`
                            // mark is still cleared and broadcast via `StoreEvent("quota.cleared")`;
                            // for `model.call` / `model.error`, honor local `quota.cleared.*`
                            // watermarks so stale marks never re-park.
                            let snap = fetch_bounded_quota_snapshot(
                                BoundedQuotaQuery {
                                    slot_reader: &slot_reader,
                                    skip_slot_marks: ev.kind == "model.done",
                                    read_sibling_marks_via_slot,
                                    open_store: open_store.as_ref(),
                                    store_open_failed,
                                    read_gate: &read_gate,
                                    deadline,
                                    models: &check,
                                    now_ms: eval_now_ms,
                                    default_cooldown_ms: eval_policy.default_cooldown_ms,
                                },
                                LkgQuotaState {
                                    marks: lkg_marks,
                                    cleared: lkg_cleared,
                                    profiles: lkg_profiles,
                                },
                            )
                            .await;
                            (check, snap)
                        }
                    };
                    let mut scope_usage = crate::quota_scope::PersonalCapUsage::default();
                    let mut scope_usage_authoritative = false;
                    let eval_model = eval_policy.resolve_model_id(&payload, &budget);
                    if crate::quota_scope::needs_quota_scope_usage(
                        &eval_policy,
                        &ev.kind,
                        &payload,
                        &snap.profiles,
                        &eval_model,
                    ) {
                        scope_usage = lock_state(&st).scope_usage.clone();
                        match slot_reader.get(crate::quota_scope::STATE_QUOTA_SCOPE_USAGE).await {
                            Ok(Some(v)) => {
                                if let Ok(u) = serde_json::from_value::<
                                    crate::quota_scope::PersonalCapUsage,
                                >(v)
                                {
                                    scope_usage = u;
                                    scope_usage_authoritative = true;
                                }
                            }
                            Ok(None) => {
                                scope_usage = crate::quota_scope::PersonalCapUsage::default();
                                scope_usage_authoritative = true;
                            }
                            Err(()) => {}
                        }
                    }
                    let mut dec = eval_policy
                        .evaluate_with_profiles_and_scope(
                            &ev.kind,
                            &payload,
                            budget.clone(),
                            crate::policy::QuotaEvalCtx {
                                marks: &snap.marks,
                                profiles: &snap.profiles,
                                cleared: &snap.cleared,
                                now_ms: eval_now_ms,
                            },
                            scope_usage.clone(),
                        )
                        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                    let mut active_virtual_inflight = false;
                    if let Some(mut inf) = staged_inflight {
                        let proceeds = !dec.is_retry() && dec.decision.is_none();
                        if proceeds {
                            if let Some(ref next_id) = dec.switch_model {
                                inf.physical_model = next_id.clone();
                            }
                            lock_state(&st).virtual_in_flight = Some(inf);
                            active_virtual_inflight = true;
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
                        if !restored_logical_vm {
                            let mut hint_obj = if active_virtual_inflight {
                                virt_patch
                                    .get("model_hint")
                                    .and_then(Option::as_ref)
                                    .and_then(Value::as_object)
                                    .cloned()
                                    .unwrap_or_default()
                            } else {
                                let hint_val = match fetched_model_hint.clone() {
                                    Some(v) => v,
                                    None => match slot_reader.get("model_hint").await {
                                        Ok(v) => {
                                            model_hint_authoritative = true;
                                            fetched_model_hint = Some(v.clone());
                                            v
                                        }
                                        Err(()) => lkg_model_hint.clone(),
                                    },
                                };
                                hint_val
                                    .and_then(|v| v.as_object().cloned())
                                    .unwrap_or_default()
                            };
                            hint_obj.insert("model".into(), json!(next_id));
                            dec.state_patch
                                .insert("model_hint".into(), Some(Value::Object(hint_obj)));
                        }
                    }
                    {
                        let mut g = lock_state(&st);
                        if budget_authoritative {
                            g.budget = budget;
                        }
                        if scope_usage_authoritative {
                            g.scope_usage = scope_usage;
                        }
                        if model_hint_authoritative {
                            if let Some(v) = fetched_model_hint {
                                g.last_model_hint = v;
                            }
                        }
                        sync_lkg_quota_snapshot(&mut g, &queried_models, &snap, open_store.is_some());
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
                            } else if k == crate::quota_scope::STATE_QUOTA_SCOPE_USAGE {
                                match v {
                                    Some(val) => {
                                        if let Ok(u) = serde_json::from_value(val.clone()) {
                                            g.scope_usage = u;
                                        }
                                    }
                                    None => {
                                        g.scope_usage =
                                            crate::quota_scope::PersonalCapUsage::default();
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
                            } else if let Some(m) =
                                k.strip_prefix(crate::policy::STATE_QUOTA_CLEARED_PREFIX)
                            {
                                if let Some(ts) = v.as_ref().and_then(|val| {
                                    val.get("cleared_at_ms")
                                        .and_then(Value::as_u64)
                                        .or_else(|| val.as_u64())
                                }) {
                                    let entry = g.cleared.entry(m.to_string()).or_insert(0);
                                    *entry = (*entry).max(ts);
                                }
                            }
                        }
                        if let Some(Some(vh)) = virt_patch.get("model_hint") {
                            if !active_virtual_inflight {
                                g.last_model_hint = Some(vh.clone());
                            }
                        } else if let Some(Some(dh)) = dec.state_patch.get("model_hint") {
                            if !active_virtual_inflight {
                                g.last_model_hint = Some(dh.clone());
                            }
                        }
                    }
                    if let Some(ref store) = open_store {
                        enum PendingMarkOp {
                            Write(crate::policy::QuotaMark),
                            Clear(String),
                        }
                        let mut mark_ops = Vec::new();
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
                                            mark_ops.push(PendingMarkOp::Write(mk));
                                        }
                                    }
                                    None if ev.kind == "model.done" => {
                                        mark_ops.push(PendingMarkOp::Clear(model_key.to_string()));
                                    }
                                    None => {}
                                }
                            }
                        }
                        match store {
                            OpenedStore::Direct(direct_store)
                                if pending_branch_save.is_some() || !mark_ops.is_empty() =>
                            {
                                let st_bg = Arc::clone(direct_store);
                                let branch_save = pending_branch_save.map(|(bk, bv)| {
                                    let principal = crate::policy::resolve_store_state_principal(
                                        st_bg.as_ref(),
                                        role.as_deref(),
                                    );
                                    (principal, bk, bv)
                                });
                                let _ = write_gate
                                    .run_blocking(Some(deadline), move || {
                                        if let Some((principal, bk, bv)) = branch_save {
                                            let mut patch = BTreeMap::new();
                                            patch.insert(bk, Some(bv));
                                            let _ =
                                                crate::policy::commit_delegated_state_patch_sync(
                                                    st_bg.as_ref(),
                                                    &principal,
                                                    patch,
                                                );
                                        }
                                        for op in mark_ops {
                                            match op {
                                                PendingMarkOp::Write(mk) => {
                                                    let _ =
                                                        crate::policy::write_shared_quota_mark_sync(
                                                            st_bg.as_ref(),
                                                            &mk,
                                                        );
                                                }
                                                PendingMarkOp::Clear(model_key) => {
                                                    let _ =
                                                        crate::policy::clear_shared_quota_mark_sync(
                                                            st_bg.as_ref(),
                                                            &model_key,
                                                            eval_now_ms,
                                                        );
                                                }
                                            }
                                        }
                                    })
                                    .await;
                            }
                            OpenedStore::Bridged { backend, emit_granted } if *emit_granted => {
                                // `state:*` writes and `delegated_tags` are forbidden over the A2
                                // Store bridge (the host applies `res.state_patch`), so only emit
                                // `quota.cleared` events to wake `StoreWatcher` siblings.
                                let clears: Vec<String> = mark_ops
                                    .into_iter()
                                    .filter_map(|op| match op {
                                        PendingMarkOp::Clear(model_key) => Some(model_key),
                                        PendingMarkOp::Write(_) => None,
                                    })
                                    .collect();
                                if !clears.is_empty() {
                                    let st_bg = Arc::clone(backend);
                                    let _ = write_gate
                                        .run_blocking(Some(deadline), move || {
                                            let caller = Caller::raw(BRIDGE_PLUGIN_CALLER);
                                            for model_key in clears {
                                                let _ = crate::policy::emit_quota_cleared_sync(
                                                    st_bg.as_ref(),
                                                    &caller,
                                                    &model_key,
                                                    eval_now_ms,
                                                );
                                            }
                                        })
                                        .await;
                                }
                            }
                            _ => {}
                        }
                    }
                    let decision = dec
                        .decision
                        .as_ref()
                        .map(serde_json::to_value)
                        .transpose()
                        .map_err(|e| {
                            RpcError::new(
                                RpcErrorCode::InternalError,
                                format!("encode decision: {e}"),
                            )
                        })?;
                    let mut res = EventHandleResult {
                        retry: dec.is_retry(),
                        decision,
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
                    let store_opt = resolve_store(&st, &hooks.store_source, &slot_ev, None).await.ok().flatten();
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
                        res.state_patch
                            .insert(branch_scope_state_key(&planned.child_scope), Some(fv));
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
                    let store_opt = resolve_store(&st, &hooks.store_source, &slot_ev, None).await.ok().flatten();
                    if let Some(ref store) = store_opt {
                        let st_list = Arc::clone(store.backend());
                        let now_i64 = i64::try_from(now_ms).unwrap_or(i64::MAX);
                        if let Ok(Ok(active)) = tokio::task::spawn_blocking(move || {
                            crate::models::list_active_models(st_list.as_ref(), now_i64)
                        })
                        .await
                        {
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
                    let hint_value = Value::Object(hint_obj);
                    lock_state(&st).last_model_hint = Some(hint_value.clone());
                    res.state_patch.insert("model_hint".into(), Some(hint_value));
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
                                res.state_patch
                                    .insert(branch_scope_state_key(&active_scope), Some(bv));
                            }
                        }
                    }
                    if reason != "inproc_spawn" {
                        if let Some(store) = store_opt.as_ref().and_then(OpenedStore::direct) {
                            let principal = crate::policy::resolve_store_state_principal(
                                store.as_ref(),
                                role.as_deref(),
                            );
                            let _ = crate::policy::delegated_state_put_fn(store, &principal)(
                                res.state_patch.clone(),
                            )
                            .await;
                        }
                    }
                    return Ok(res);
                }
                let models_enabled = lock_state(&st).models_enabled;
                if !models_enabled || ev.kind == "store.event" {
                    return Ok(EventHandleResult::default());
                }
                apply_catalog_event(&st, &hooks.store_source, &slot_ev, &ev.kind, ev.payload)
                    .await
                    .map_err(catalog_rpc_error)?;
                Ok(EventHandleResult::default())
            }
        })
        .on_event_observe(move |ev: EventParams| {
            let st = Arc::clone(&s_ev_o);
            let hooks = hooks_ev_o.clone();
            let slot_o = slot_ev_o.clone();
            async move {
                let models_enabled = lock_state(&st).models_enabled;
                if !models_enabled || ev.kind == "store.event" {
                    return Ok(());
                }
                if let Err(err) =
                    apply_catalog_event(&st, &hooks.store_source, &slot_o, &ev.kind, ev.payload)
                        .await
                {
                    eprintln!("[models] {} error: {}", ev.kind, redact_uri_passwords_in_text(&err));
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

pub async fn run_models_plugin_io_with_host<R, W>(
    reader: R,
    writer: W,
    host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    build_models_plugin_with_host(host).serve_io(reader, writer).await
}

pub async fn run_models_plugin_stdio() -> Result<(), String> {
    build_models_plugin().serve_stdio().await
}

#[cfg(test)]
#[path = "oop_bin_tests.rs"]
mod tests;
