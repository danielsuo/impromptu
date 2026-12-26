//! Standalone non-native `impromptu-tape` plugin runtime over `core::plugin` NDJSON.

use crate::friction::{
    DreamDistillInput, DreamDistillReport, FrictionDiagnosisInput,
    FrictionDiagnosisReport, METHOD_TAPE_DIAGNOSE_FRICTION, METHOD_TAPE_DISTILL_DREAM,
};
use crate::lightbulb::{
    Lightbulb, LightbulbSignals, EVENT_TURN_ERROR, LIGHTBULB_EVENTS, LIGHTBULB_NAME,
    STATE_LIGHTBULB_SIGNALS,
};
use crate::skill_telemetry::{
    SkillPruneAudit, SkillPruneAuditInput, SkillPruneAuditReport, SkillPruneAuditState,
    SkillTelemetryInput, SkillTelemetryReport, METHOD_TAPE_SKILL_PRUNE_AUDIT,
    METHOD_TAPE_SKILL_TELEMETRY, SKILL_PRUNE_AUDIT_EVENTS, SKILL_PRUNE_AUDIT_NAME,
    STATE_SKILL_PRUNE_AUDIT,
};
pub use crate::plugin_rpc::{
    build_tape_plugin, run_plugin_io, run_stdio_plugin, TapeBranchSummaryParams,
    TapeBranchSummaryResult, TapeLatestSeqParams, TapeLatestSeqResult, TapeRewindParams,
    TapeSinceSeqParams, TapeSinceSeqResult, TapeSkillUsageParams, TapeSkillUsageResult,
    METHOD_TAPE_LATEST_SEQ, METHOD_TAPE_SINCE_SEQ, METHOD_TAPE_SKILL_USAGE,
};
use crate::replay::{inject_branch_summary_message, reconstruct_branch_from_path};
use crate::trace_db::{traces_db_path_for_store, TraceDb, TrajectoryRecorder};
use crate::{
    non_empty, read_compact_tape_log, summarize_abandoned_branch, BranchResume, RecordOutcome,
    Subscription, TapeBranchSummary, TapeRecorder, TapeRewindResult, TapeTargetSpec,
};
use impromptu_core::config::state_dir;
use impromptu_core::plugin::{
    CallbackDecl,
    CallbackDelivery,
    CallbackMode,
    EmitMsg,
    GroupConfigEntry,
    HelloParams,
    OnTimeout,
    StateMeta,
    StateView,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD,
    METHOD_EVENT_HANDLE,
    METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::{contract_method_spec, EventHandleResult};
use impromptu_core::rpc::{
    MethodSpec,
    RpcError,
    RpcErrorCode,
    RPC_CANCEL_METHOD,
    RPC_METHODS_METHOD,
};
use impromptu_turn::{JsonSchema, Message, StatePatch, TurnState as State};
use impromptu_store::{RpcStoreOpener, Store, StoreOpener, StoreTarget};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle as ThreadJoinHandle;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub const TAPE_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const PLUGIN_NAME: &str = "tape";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

pub const EVENT_APP_START: &str = "app.start";
pub const EVENT_TURN_START: &str = "turn.start";
pub const EVENT_STEP_START: &str = "step.start";
pub const EVENT_MODEL_THOUGHT: &str = "model.thought";
pub const EVENT_MODEL_CHUNK: &str = "model.chunk";
pub const EVENT_STEP_DONE: &str = "step.done";
pub const EVENT_TOOL_CALL: &str = "tool.call";
pub const EVENT_TOOL_DONE: &str = "tool.done";
pub const EVENT_TURN_DONE: &str = "turn.done";
pub const EVENT_COMPACTION_DONE: &str = "compaction.done";
pub const EVENT_APP_SHUTDOWN: &str = "app.shutdown";
pub const EVENT_TRACE_GLOB: &str = "trace.*";
pub const EVENT_TRACE_PREFIX: &str = "trace.";

pub const TAPE_CONSUMED_EVENTS: &[&str] = &[
    EVENT_APP_START,
    EVENT_TURN_START,
    EVENT_STEP_START,
    EVENT_MODEL_THOUGHT,
    EVENT_MODEL_CHUNK,
    EVENT_STEP_DONE,
    EVENT_TOOL_CALL,
    EVENT_TOOL_DONE,
    EVENT_TURN_DONE,
    EVENT_TURN_ERROR,
    EVENT_COMPACTION_DONE,
    EVENT_APP_SHUTDOWN,
    EVENT_TRACE_GLOB,
];

const TAPE_TRAJECTORY_EVENTS: &[&str] = &[
    EVENT_APP_START,
    EVENT_TURN_START,
    EVENT_STEP_START,
    EVENT_MODEL_THOUGHT,
    EVENT_MODEL_CHUNK,
    EVENT_STEP_DONE,
    EVENT_TOOL_CALL,
    EVENT_TOOL_DONE,
    EVENT_TURN_DONE,
    EVENT_COMPACTION_DONE,
    EVENT_APP_SHUTDOWN,
];

pub const METHOD_TAPE_REWIND: &str = "tape/rewind";
pub const METHOD_TAPE_BRANCH_SUMMARY: &str = "tape/branch_summary";
const TAPE_CALLBACK_PRIORITY: i32 = 2_147_483_646;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TapeHelloConfig {
    pub session: Option<String>,
    pub resume: Option<String>,
    pub fork: Option<String>,
    pub tape_path: Option<String>,
    pub mode: Option<String>,
    pub prune: Option<bool>,
    pub disabled: Option<bool>,
    pub restore_on_turn_start: Option<bool>,
    pub branch_summary: Option<bool>,
    #[schemars(range(min = 1))]
    pub retention_days: Option<u64>,
    #[schemars(range(min = 1))]
    pub max_files: Option<usize>,
    pub max_age_secs: Option<u64>,
    pub max_trajectories_bytes: Option<u64>,
    pub max_blobs_bytes: Option<u64>,
    pub prune_on_start: Option<bool>,
}

impl TapeHelloConfig {
    pub fn from_plugin_value(val: &Value) -> Result<Self, String> {
        let cfg: Self = if val.is_null() {
            Self::default()
        } else {
            serde_json::from_value(val.clone()).map_err(|e| format!("invalid tape config: {e}"))?
        };
        if cfg.retention_days == Some(0) {
            return Err("invalid tape config: retention_days must be >= 1".into());
        }
        if cfg.max_files == Some(0) {
            return Err("invalid tape config: max_files must be >= 1".into());
        }
        if let Some(m) = cfg.mode.as_deref().and_then(non_empty) {
            if !matches!(m.to_ascii_lowercase().as_str(), "new" | "fresh" | "append") {
                return Err(format!(
                    "invalid tape config: unsupported mode '{m}' (expected 'new', 'fresh', or 'append')"
                ));
            }
        }
        Ok(cfg)
    }
}

/// Returns the collected [`MethodSpec`] catalog exposed by `impromptu-tape` over `core::rpc`.
pub fn tape_plugin_methods() -> Vec<MethodSpec> {
    let mut specs: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_EVENT_HANDLE,
        METHOD_EVENT_OBSERVE,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .map(|m| contract_method_spec(m).unwrap_or_else(|| panic!("missing contract method spec: {m}")))
    .collect();
    specs.extend([
        MethodSpec::rpc::<TapeLatestSeqParams, TapeLatestSeqResult>(METHOD_TAPE_LATEST_SEQ),
        MethodSpec::rpc::<TapeSinceSeqParams, TapeSinceSeqResult>(METHOD_TAPE_SINCE_SEQ),
        MethodSpec::rpc::<TapeSkillUsageParams, TapeSkillUsageResult>(METHOD_TAPE_SKILL_USAGE),
        MethodSpec::rpc::<SkillTelemetryInput, SkillTelemetryReport>(METHOD_TAPE_SKILL_TELEMETRY),
        MethodSpec::rpc::<SkillPruneAuditInput, SkillPruneAuditReport>(
            METHOD_TAPE_SKILL_PRUNE_AUDIT,
        ),
        MethodSpec::rpc::<FrictionDiagnosisInput, FrictionDiagnosisReport>(
            METHOD_TAPE_DIAGNOSE_FRICTION,
        ),
        MethodSpec::rpc::<DreamDistillInput, DreamDistillReport>(METHOD_TAPE_DISTILL_DREAM),
        MethodSpec::rpc::<TapeRewindParams, TapeRewindResult>(METHOD_TAPE_REWIND),
        MethodSpec::rpc::<TapeBranchSummaryParams, TapeBranchSummaryResult>(
            METHOD_TAPE_BRANCH_SUMMARY,
        ),
    ]);
    specs
}

/// Returns the host-bound [`MethodSpec`] catalog invoked by `impromptu-tape` (currently none).
pub fn tape_host_methods() -> Vec<MethodSpec> {
    Vec::new()
}

/// Returns the deduplicated [`MethodSpec`] contract catalog for `impromptu-tape`.
pub fn methods() -> Vec<MethodSpec> {
    let mut out = tape_plugin_methods();
    for spec in tape_host_methods() {
        if !out.iter().any(|existing| existing.method == spec.method) {
            out.push(spec);
        }
    }
    out
}

fn tape_callback_decl(pattern: &str, mode: CallbackMode, state: StateView) -> CallbackDecl {
    CallbackDecl {
        pattern: pattern.into(),
        mode,
        command: None,
        priority: TAPE_CALLBACK_PRIORITY,
        timeout_ms: None,
        on_timeout: OnTimeout::default(),
        include_state: state != StateView::None,
        state,
        non_lossy: true,
        delivery: CallbackDelivery::Reliable,
    }
}

pub(crate) fn tape_callback_decls() -> Vec<CallbackDecl> {
    vec![
        tape_callback_decl(EVENT_APP_START, CallbackMode::Blocking, StateView::Own),
        tape_callback_decl(EVENT_TURN_START, CallbackMode::Blocking, StateView::Delta),
        tape_callback_decl(EVENT_STEP_START, CallbackMode::Async, StateView::None),
        tape_callback_decl(EVENT_MODEL_THOUGHT, CallbackMode::Async, StateView::None),
        tape_callback_decl(EVENT_MODEL_CHUNK, CallbackMode::Async, StateView::None),
        tape_callback_decl(EVENT_STEP_DONE, CallbackMode::Async, StateView::None),
        tape_callback_decl(EVENT_TOOL_CALL, CallbackMode::Async, StateView::None),
        tape_callback_decl(EVENT_TOOL_DONE, CallbackMode::Async, StateView::None),
        tape_callback_decl(EVENT_TRACE_GLOB, CallbackMode::Async, StateView::Delta),
        tape_callback_decl(EVENT_TURN_DONE, CallbackMode::Blocking, StateView::Delta),
        tape_callback_decl(EVENT_TURN_ERROR, CallbackMode::Blocking, StateView::None),
        tape_callback_decl(EVENT_COMPACTION_DONE, CallbackMode::Async, StateView::None),
        tape_callback_decl(EVENT_APP_SHUTDOWN, CallbackMode::Blocking, StateView::None),
    ]
}

pub(crate) fn parse_lightbulb_group(
    groups: &std::collections::BTreeMap<String, GroupConfigEntry>,
) -> Result<Lightbulb, String> {
    match groups.get(LIGHTBULB_NAME) {
        Some(g) => {
            let mut lb = Lightbulb::from_config_value(&g.config)?;
            if !g.enabled {
                lb.enabled = false;
            }
            Ok(lb)
        }
        None => Ok(Lightbulb::default()),
    }
}

pub(crate) fn parse_skill_prune_audit_group(
    groups: &std::collections::BTreeMap<String, GroupConfigEntry>,
) -> Result<SkillPruneAudit, String> {
    match groups.get(SKILL_PRUNE_AUDIT_NAME) {
        Some(g) => {
            let mut spa = SkillPruneAudit::from_config_value(&g.config)?;
            if !g.enabled {
                spa.enabled = false;
            }
            Ok(spa)
        }
        None => Ok(SkillPruneAudit::default()),
    }
}

pub(crate) fn is_tape_group_enabled(
    groups: &std::collections::BTreeMap<String, GroupConfigEntry>,
) -> bool {
    groups.get(PLUGIN_NAME).is_none_or(|g| g.enabled)
}

#[derive(Debug, Clone, Default)]
pub struct TapeEnvConfig {
    pub tape_path: Option<PathBuf>,
    pub append: bool,
    pub parent_tape: Option<PathBuf>,
    pub parent_node_id: Option<String>,
    pub restore_on_turn_start: bool,
    pub branch_summary: bool,
    pub subscriptions: Vec<Subscription>,
    pub trace_id: Option<String>,
    pub model: Option<String>,
    pub store_path: Option<PathBuf>,
    pub principal: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub resume: Option<String>,
    pub fork: Option<String>,
    pub session: Option<String>,
    pub prune: bool,
    pub disabled: bool,
    pub cfg_path: Option<PathBuf>,
}

impl TapeEnvConfig {
    pub fn from_env() -> Self {
        Self::from_env_map(&std::collections::BTreeMap::new())
    }

    pub fn from_env_map(env: &std::collections::BTreeMap<String, String>) -> Self {
        let env_str = |k: &str| {
            impromptu_core::plugin::env_or_process(env, k)
                .and_then(|v| non_empty(&v).map(str::to_string))
        };
        let env_path = |k: &str| env_str(k).map(PathBuf::from);
        let env_bool = |k: &str| {
            env_str(k).is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        };
        let subs = env_str("IMP_TAPE_SUBSCRIPTIONS")
            .and_then(|raw| serde_json::from_str::<Vec<Subscription>>(&raw).ok())
            .unwrap_or_default();
        let tape_path = env_path("IMP_TAPE_PATH");
        let state_dir = env_path("IMP_STATE_DIR").or_else(|| tape_path.is_none().then(state_dir));
        let restore_on_turn_start = env_bool("IMP_TAPE_RESTORE_ON_TURN_START");
        let branch_summary = env_bool("IMP_TAPE_BRANCH_SUMMARY");
        Self {
            tape_path,
            append: env_str("IMP_TAPE_MODE").is_some_and(|v| v.eq_ignore_ascii_case("append")),
            parent_tape: env_path("IMP_TAPE_PARENT_TAPE"),
            parent_node_id: env_str("IMP_TAPE_PARENT_NODE"),
            restore_on_turn_start,
            branch_summary,
            subscriptions: subs,
            trace_id: env_str("IMP_TAPE_TRACE_ID"),
            model: env_str("IMP_TAPE_MODEL"),
            store_path: env_path("IMP_STORE_PATH"),
            principal: env_str("IMP_PRINCIPAL"),
            state_dir,
            resume: env_str("IMP_TAPE_RESUME"),
            fork: env_str("IMP_TAPE_FORK"),
            session: env_str("IMP_TAPE_SESSION"),
            prune: env_bool("IMP_TAPE_PRUNE"),
            disabled: env_bool("IMP_TAPE_DISABLED"),
            cfg_path: env_path("IMP_CONFIG_PATH"),
        }
    }

    pub fn apply_hello(&mut self, hello: &HelloParams) {
        let _ = self.apply_hello_checked(hello);
    }

    pub fn apply_hello_checked(&mut self, hello: &HelloParams) -> Result<(), String> {
        let parsed = TapeHelloConfig::from_plugin_value(&hello.config)?;
        if let Some(d) = &hello.host.state_dir {
            self.state_dir = Some(d.clone());
        }
        if let Some(p) = &hello.host.config_path {
            self.cfg_path = Some(p.clone());
        }
        if let Some(sp) = hello.host.store_target.as_deref().and_then(non_empty) {
            self.store_path = Some(PathBuf::from(sp));
        }
        if let Some(pr) = hello.host.principal.as_deref().and_then(non_empty) {
            self.principal = Some(pr.to_string());
        }
        if let Some(m) = hello.host.model.as_deref().and_then(non_empty) {
            self.model = Some(m.to_string());
        }
        if let Some(tid) = hello.host.trace_id.as_deref().and_then(non_empty) {
            self.trace_id = Some(tid.to_string());
        }
        if let Some(s) = parsed.session.as_deref().and_then(non_empty) {
            self.session = Some(s.to_string());
        }
        if let Some(r) = parsed.resume.as_deref().and_then(non_empty) {
            self.resume = Some(r.to_string());
        }
        if let Some(f) = parsed.fork.as_deref().and_then(non_empty) {
            self.fork = Some(f.to_string());
        }
        if let Some(p) = parsed.tape_path.as_deref().and_then(non_empty) {
            self.tape_path = Some(PathBuf::from(p));
        }
        if let Some(m) = parsed.mode.as_deref().and_then(non_empty) {
            self.append = m.eq_ignore_ascii_case("append");
        }
        if let Some(b) = parsed.prune {
            self.prune = b;
        }
        if let Some(b) = parsed.disabled {
            self.disabled = b;
        }
        if let Some(b) = parsed.restore_on_turn_start {
            self.restore_on_turn_start = b;
        }
        if let Some(b) = parsed.branch_summary {
            self.branch_summary = b;
        }
        Ok(())
    }

    fn resolve_target(&self, agent_id: &str) -> Result<ResolvedTarget, String> {
        if self.disabled {
            return Ok(ResolvedTarget::default());
        }
        if let Some(p) = &self.tape_path {
            let branch_summary = match (self.branch_summary, &self.parent_tape) {
                (true, Some(pt)) => {
                    let compact = read_compact_tape_log(pt)?;
                    let s = summarize_abandoned_branch(
                        &compact.log,
                        self.parent_node_id.as_deref(),
                    )?;
                    s.has_content().then_some(s)
                }
                _ => None,
            };
            return Ok(ResolvedTarget {
                target: Some(TapeTargetSpec {
                    path: p.clone(),
                    is_append: self.append,
                    parent_tape: self.parent_tape.clone(),
                    parent_node_id: self.parent_node_id.clone(),
                    restore_on_turn_start: self.restore_on_turn_start,
                    branch_summary,
                }),
                branch: None,
                pending_prune: None,
            });
        }
        let Some(dir) = &self.state_dir else {
            return Ok(ResolvedTarget::default());
        };
        let bm = crate::BranchMode::resolve_with_summary(
            dir,
            self.resume.as_deref(),
            self.fork.as_deref(),
            self.branch_summary,
        )?;
        let session = self.session.as_deref().or_else(|| non_empty(agent_id)).unwrap_or("agent");
        let target = bm.prepare_tape_target(dir, session)?;
        let (branch, pending_prune) = match bm {
            crate::BranchMode::Fresh => {
                // Defer retention pruning until `app.start` finishes preparing its reply so
                // scanning a large `blobs/` directory never contends with `plugin/hello` or the
                // blocking `app.start` RPC.
                let prune = self.prune.then(|| (dir.clone(), self.cfg_path.clone()));
                (None, prune)
            }
            crate::BranchMode::Resume(br) | crate::BranchMode::Fork(br) => (Some(br), None),
        };
        Ok(ResolvedTarget { target: Some(target), branch, pending_prune })
    }
}

#[derive(Default)]
struct ResolvedTarget {
    target: Option<TapeTargetSpec>,
    branch: Option<BranchResume>,
    pending_prune: Option<(PathBuf, Option<PathBuf>)>,
}

#[derive(Clone)]
pub(crate) enum TrajectoryInitState {
    Pending,
    Ready(Option<TrajectoryRecorder>),
}

pub(crate) struct TrajectoryInit {
    pub(crate) rx: watch::Receiver<TrajectoryInitState>,
    handle: tokio::task::JoinHandle<()>,
}

pub(crate) async fn wait_trajectory_init(
    mut rx: watch::Receiver<TrajectoryInitState>,
) -> Option<TrajectoryRecorder> {
    loop {
        if let TrajectoryInitState::Ready(ref traj) = *rx.borrow_and_update() {
            return traj.clone();
        }
        if rx.changed().await.is_err() {
            return None;
        }
    }
}

async fn open_trajectory(
    store_path: PathBuf,
    agent_id: String,
    stop: CancellationToken,
) -> Option<TrajectoryRecorder> {
    if stop.is_cancelled() {
        return None;
    }
    let db_path = traces_db_path_for_store(&store_path);
    match tokio::task::spawn_blocking(move || TraceDb::open(db_path)).await {
        Ok(Ok(db)) => Some(TrajectoryRecorder::new(db, agent_id, stop)),
        Ok(Err(e)) => {
            eprintln!(
                "[tape] traces.db {}: {}",
                impromptu_store::redact_store_path(&store_path),
                impromptu_store::redact_uri_passwords_in_text(&e)
            );
            None
        }
        Err(e) => {
            eprintln!(
                "[tape] traces.db {}: {}",
                impromptu_store::redact_store_path(&store_path),
                impromptu_store::redact_uri_passwords_in_text(&e.to_string())
            );
            None
        }
    }
}

fn startup_prune_in_flight() -> &'static Mutex<BTreeSet<PathBuf>> {
    static IN_FLIGHT: OnceLock<Mutex<BTreeSet<PathBuf>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn prune_dir_key(state_dir: &Path) -> PathBuf {
    std::fs::canonicalize(state_dir).unwrap_or_else(|_| state_dir.to_path_buf())
}

fn spawn_startup_prune_with<F>(state_dir: &Path, work: F) -> Option<ThreadJoinHandle<()>>
where
    F: FnOnce() + Send + 'static,
{
    let key = prune_dir_key(state_dir);
    if !impromptu_core::lock_or_recover(startup_prune_in_flight()).insert(key.clone()) {
        return None;
    }
    struct InFlightGuard(PathBuf);
    impl Drop for InFlightGuard {
        fn drop(&mut self) {
            impromptu_core::lock_or_recover(startup_prune_in_flight()).remove(&self.0);
        }
    }
    let guard = InFlightGuard(key);
    match std::thread::Builder::new().name("tape-startup-prune".into()).spawn(move || {
        let _guard = guard;
        work();
    }) {
        Ok(handle) => Some(handle),
        Err(e) => {
            eprintln!("[tape] failed to spawn startup prune thread: {e}");
            None
        }
    }
}

struct PendingAppStart {
    rid: u64,
    state: State,
    base_tools: Vec<Value>,
}

struct PendingInit {
    cfg: TapeEnvConfig,
    hello_agent_id: String,
    app_start: Option<PendingAppStart>,
}

#[derive(Default)]
struct InitializedTarget {
    recorder: Option<TapeRecorder>,
    tape_path: Option<PathBuf>,
    branch_summary: Option<TapeBranchSummary>,
    pending_restore_messages: Option<Vec<Message>>,
    pending_startup_prune: Option<(PathBuf, Option<PathBuf>)>,
}

#[derive(Default)]
struct TapeEventStatus {
    attempted_io: bool,
    newly_activated: bool,
}

fn init_target(cfg: &TapeEnvConfig, hello_agent_id: &str) -> Result<InitializedTarget, String> {
    let ResolvedTarget { target, branch: resolved_branch, pending_prune: pending_startup_prune } =
        cfg.resolve_target(hello_agent_id)?;
    let tape_path = target.as_ref().map(|t| t.path.clone());
    let mut branch_summary = target.as_ref().and_then(|t| t.branch_summary.clone());
    let mut pending_restore_messages = None;
    if let Some(tgt) = target.as_ref().filter(|t| t.restore_on_turn_start) {
        // Reuse the `BranchResume` already reconstructed by `BranchMode::resolve_with_summary`
        // instead of re-reading and re-decoding the parent tape a second time in `plugin/hello`.
        let restored = match resolved_branch {
            Some(br) => Some(Ok(br)),
            None => tgt
                .parent_tape
                .as_deref()
                .or(Some(tgt.path.as_path()))
                .map(|rp| reconstruct_branch_from_path(rp, tgt.parent_node_id.as_deref())),
        };
        if let Some(res) = restored {
            let br = res?;
            let mut msgs = (*br.state.messages).clone();
            if branch_summary.is_none() {
                branch_summary = br.branch_summary;
            }
            if let Some(summary) = &branch_summary {
                inject_branch_summary_message(&mut msgs, summary);
            }
            pending_restore_messages = Some(msgs);
        }
    }
    let recorder = target.map(|spec| {
        TapeRecorder::new(spec, cfg.subscriptions.clone(), cfg.trace_id.clone(), cfg.model.clone())
    });
    Ok(InitializedTarget {
        recorder,
        tape_path,
        branch_summary,
        pending_restore_messages,
        pending_startup_prune,
    })
}

pub struct TapePluginRuntime {
    pub(crate) recorder: Option<TapeRecorder>,
    pub(crate) tape_path: Option<PathBuf>,
    pub(crate) trajectory: Option<TrajectoryRecorder>,
    pub(crate) trajectory_init: Option<TrajectoryInit>,
    pub(crate) pending_trajectory: Option<(PathBuf, String)>,
    pub(crate) pending_restore_messages: Option<Vec<Message>>,
    pub(crate) pending_branch_meta: Option<crate::TapeBranchMeta>,
    pub(crate) branch_summary: Option<TapeBranchSummary>,
    pub(crate) init_error: Option<String>,
    pending_init: Option<PendingInit>,
    pub(crate) stop: CancellationToken,
    pub(crate) state_cache: Arc<State>,
    pub(crate) tape_enabled: bool,
    pub(crate) lightbulb: Lightbulb,
    pub(crate) lightbulb_signals: LightbulbSignals,
    pub(crate) skill_prune_audit: SkillPruneAudit,
    pub(crate) skill_prune_audit_state: SkillPruneAuditState,
    pub(crate) pending_audit_emits: Vec<EmitMsg>,
    pub(crate) store_path: Option<PathBuf>,
    pub(crate) attached_store: Option<Store>,
    pub(crate) agent_id: String,
    pub(crate) trace_id: Option<String>,
    pending_startup_prune: Option<(PathBuf, Option<PathBuf>)>,
    startup_prune_handle: Option<ThreadJoinHandle<()>>,
}

impl Drop for TapePluginRuntime {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(init) = self.trajectory_init.take() {
            init.handle.abort();
        }
    }
}

impl TapePluginRuntime {
    pub fn from_config(cfg: TapeEnvConfig, hello_agent_id: &str) -> Self {
        Self::from_config_with_groups(cfg, hello_agent_id, true, Lightbulb::default())
    }

    pub fn from_config_with_groups(
        mut cfg: TapeEnvConfig,
        hello_agent_id: &str,
        tape_enabled: bool,
        lightbulb: Lightbulb,
    ) -> Self {
        let store_path = cfg.store_path.clone();
        if !tape_enabled {
            cfg.disabled = true;
        }
        let stop = CancellationToken::new();
        let (init, init_error, pending_init) = match init_target(&cfg, hello_agent_id) {
            Ok(init) => (init, None, None),
            Err(e) => (
                InitializedTarget::default(),
                Some(e),
                Some(PendingInit {
                    cfg: cfg.clone(),
                    hello_agent_id: hello_agent_id.to_owned(),
                    app_start: None,
                }),
            ),
        };
        let InitializedTarget {
            recorder,
            tape_path,
            branch_summary,
            pending_restore_messages,
            pending_startup_prune,
        } = init;
        let traj_id = cfg
            .principal
            .as_deref()
            .and_then(non_empty)
            .or_else(|| non_empty(hello_agent_id))
            .map(str::to_owned);
        // Defer `TraceDb::open` (which runs `PRAGMA busy_timeout=5000` + WAL/schema init under
        // `retry_sqlite_busy`) off `plugin/hello` and the blocking `app.start` RPC onto a
        // background task so a contended or checkpointing `traces.db` cannot fail startup.
        let pending_trajectory = if tape_enabled {
            cfg.store_path.clone().zip(traj_id)
        } else {
            None
        };
        let explicit_principal = cfg
            .principal
            .as_deref()
            .and_then(non_empty)
            .or_else(|| non_empty(hello_agent_id))
            .map(str::to_string);
        let lightbulb = match explicit_principal.as_deref() {
            Some(p) => lightbulb.with_principal(p),
            None => lightbulb,
        };
        let skill_prune_audit = {
            let base = SkillPruneAudit::default().with_store_path(store_path.clone());
            match explicit_principal.as_deref() {
                Some(p) => base.with_principal(p),
                None => base,
            }
        };
        let agent_id = explicit_principal.unwrap_or_else(|| "agent".to_string());
        let trace_id = cfg.trace_id.clone();
        Self {
            recorder,
            tape_path,
            trajectory: None,
            trajectory_init: None,
            pending_trajectory,
            pending_restore_messages,
            pending_branch_meta: None,
            branch_summary,
            init_error,
            pending_init,
            stop,
            state_cache: Arc::new(State::default()),
            tape_enabled,
            lightbulb,
            lightbulb_signals: LightbulbSignals::default(),
            skill_prune_audit,
            skill_prune_audit_state: SkillPruneAuditState::default(),
            pending_audit_emits: Vec::new(),
            store_path,
            attached_store: None,
            agent_id,
            trace_id,
            pending_startup_prune,
            startup_prune_handle: None,
        }
    }

    pub fn with_skill_prune_audit(mut self, audit: SkillPruneAudit) -> Self {
        let mut next = audit
            .with_store_path(self.store_path.clone())
            .with_optional_store(self.attached_store.clone());
        if let Some(ref p) = self.skill_prune_audit.principal {
            next = next.with_principal(p.clone());
        }
        self.skill_prune_audit = next;
        self
    }

    pub(crate) fn apply_group_reload(
        &mut self,
        groups: &std::collections::BTreeMap<String, GroupConfigEntry>,
    ) -> Result<(), String> {
        if let Some(tg) = groups.get(PLUGIN_NAME) {
            self.tape_enabled = tg.enabled;
        }
        if groups.contains_key(LIGHTBULB_NAME) {
            let prev_principal = self.lightbulb.principal.clone();
            let mut next =
                parse_lightbulb_group(groups)?.with_optional_store(self.attached_store.clone());
            if let Some(p) = prev_principal {
                next = next.with_principal(p);
            }
            self.lightbulb = next;
        }
        if groups.contains_key(SKILL_PRUNE_AUDIT_NAME) {
            let prev_principal = self.skill_prune_audit.principal.clone();
            let mut next = parse_skill_prune_audit_group(groups)?
                .with_store_path(self.store_path.clone())
                .with_optional_store(self.attached_store.clone());
            if let Some(p) = prev_principal {
                next = next.with_principal(p);
            }
            self.skill_prune_audit = next;
        }
        Ok(())
    }

    pub(crate) fn apply_rewind(
        &mut self,
        target_path: &Path,
        res: &TapeRewindResult,
    ) -> Result<(), String> {
        let rewound =
            crate::branch_state::rewound_tape_branch_meta(target_path, res.target_node_id.as_deref());
        if let Some(rec) = self.recorder.as_mut() {
            rec.set_branch_head(res.target_node_id.clone())?;
            if rewound.is_some() {
                rec.set_branch_meta(rewound.clone());
            }
        }
        let mut next_state = res.state.clone();
        if let Some(ref bm) = rewound {
            if let Ok(mv) = serde_json::to_value(bm) {
                next_state.plugin_state.insert(crate::TAPE_STATE_KEY.into(), mv);
            }
        }
        self.state_cache = Arc::new(next_state);
        self.pending_restore_messages = None;
        self.pending_branch_meta = rewound;
        Ok(())
    }

    fn schedule_app_start_trajectory(&mut self, turn: u64, payload: Value, state: &State) {
        if self.stop.is_cancelled() {
            return;
        }
        let prev_rx = self.trajectory_init.as_ref().map(|i| i.rx.clone());
        let existing = if prev_rx.is_none() { self.trajectory.clone() } else { None };
        let pending = if existing.is_none() && prev_rx.is_none() {
            self.pending_trajectory.take()
        } else {
            None
        };
        if existing.is_none() && prev_rx.is_none() && pending.is_none() {
            return;
        }
        let stop = self.stop.clone();
        let state = state.clone();
        let (tx, rx) = watch::channel(TrajectoryInitState::Pending);
        let handle = tokio::spawn(async move {
            let traj = if let Some(rec) = existing {
                Some(rec)
            } else if let Some(prev) = prev_rx {
                wait_trajectory_init(prev).await
            } else if let Some((sp, id)) = pending {
                open_trajectory(sp, id, stop.clone()).await
            } else {
                None
            };
            if let Some(ref rec) = traj {
                if !stop.is_cancelled() {
                    rec.handle(EVENT_APP_START, turn, payload, &state).await;
                }
            }
            let _ = tx.send(TrajectoryInitState::Ready(traj));
        });
        self.trajectory_init = Some(TrajectoryInit { rx, handle });
    }

    fn schedule_startup_prune(&mut self) {
        if !self.tape_enabled || self.stop.is_cancelled() {
            return;
        }
        let Some((prune_dir, prune_cfg)) = self.pending_startup_prune.take() else {
            return;
        };
        let cancel = self.stop.child_token();
        let key_dir = prune_dir.clone();
        self.startup_prune_handle = spawn_startup_prune_with(&key_dir, move || {
            crate::retention::prune_tapes_on_startup_with_cancel(
                PLUGIN_NAME,
                &prune_dir,
                prune_cfg.as_deref(),
                &cancel,
            );
        });
    }

    /// Waits for an in-flight background startup prune to finish without cancelling it.
    pub async fn wait_for_startup_prune(&mut self) {
        if let Some(handle) = self.startup_prune_handle.take() {
            let _ = tokio::task::spawn_blocking(move || handle.join()).await;
        }
    }

    async fn ensure_trajectory(&mut self) {
        if let Some(rx) = self.trajectory_init.as_ref().map(|i| i.rx.clone()) {
            let resolved = wait_trajectory_init(rx).await;
            self.trajectory_init = None;
            if resolved.is_some() {
                self.trajectory = resolved;
            }
            return;
        }
        if self.trajectory.is_some() {
            return;
        }
        let Some((sp, id)) = self.pending_trajectory.take() else {
            return;
        };
        self.trajectory = open_trajectory(sp, id, self.stop.clone()).await;
    }

    async fn ensure_lightbulb_store(&mut self) {
        if self.attached_store.is_some() {
            return;
        }
        let Some(sp) = self.store_path.clone() else {
            return;
        };
        let raw = sp.to_string_lossy().into_owned();
        let is_remote = impromptu_store::is_remote_store_target(&raw);
        if !is_remote
            && std::env::var_os(impromptu_store::STORE_SOCKET_ENV).is_none()
            && !sp.is_file()
        {
            return;
        }
        let opened = tokio::task::spawn_blocking(move || {
            let target = StoreTarget::parse(&raw)?;
            RpcStoreOpener::default().open(&target)
        })
        .await
        .ok()
        .and_then(Result::ok);
        if let Some(store) = opened {
            self.attached_store = Some(store.clone());
            self.lightbulb = self.lightbulb.clone().with_store(store.clone());
            self.skill_prune_audit = self.skill_prune_audit.clone().with_store(store);
        }
    }

    fn parse_event_state(&mut self, kind: &str, raw_state: Option<Value>) -> Result<Arc<State>, RpcError> {
        let Some(v) = raw_state.filter(|v| !v.is_null()) else {
            return Ok(Arc::new(State::default()));
        };
        let delta_reset = v
            .get("__delta")
            .map(|d| d.get("reset").and_then(Value::as_bool) == Some(true));
        let has_sys = v.get("system_prompt").is_some();
        let parsed = serde_json::from_value::<State>(v).map_err(|e| {
            RpcError::new(RpcErrorCode::InvalidParams, format!("invalid state payload on '{kind}': {e}"))
        })?;
        let Some(reset) = delta_reset else {
            return Ok(Arc::new(parsed));
        };
        let cache = Arc::make_mut(&mut self.state_cache);
        if reset {
            cache.messages = parsed.messages;
        } else if !parsed.messages.is_empty() {
            let dst = Arc::make_mut(&mut cache.messages);
            match Arc::try_unwrap(parsed.messages) {
                Ok(mut msgs) => dst.append(&mut msgs),
                Err(shared) => dst.extend(shared.iter().cloned()),
            }
        }
        if has_sys {
            cache.system_prompt = parsed.system_prompt;
        }
        cache.turns = parsed.turns;
        cache.shutting_down = parsed.shutting_down;
        cache.plugin_state.extend(parsed.plugin_state);
        Ok(Arc::clone(&self.state_cache))
    }

    async fn eval_lightbulb_event(
        &mut self,
        kind: &str,
        turn: u64,
        payload: &Value,
        state: &State,
        is_rpc: bool,
    ) -> (std::collections::BTreeMap<String, Option<Value>>, Vec<EmitMsg>) {
        let mut lb_state_patch = std::collections::BTreeMap::new();
        let mut lb_emit = Vec::new();
        if !(self.lightbulb.enabled && LIGHTBULB_EVENTS.contains(&kind)) {
            return (lb_state_patch, lb_emit);
        }
        if let Some(sv) = state.plugin_state.get(STATE_LIGHTBULB_SIGNALS) {
            if let Ok(parsed_sig) = LightbulbSignals::deserialize(sv) {
                if parsed_sig.turns_observed > self.lightbulb_signals.turns_observed
                    || (self.lightbulb_signals.buckets.is_empty() && !parsed_sig.buckets.is_empty())
                {
                    self.lightbulb_signals = parsed_sig;
                } else {
                    for k in parsed_sig.proposed_keys {
                        self.lightbulb_signals.proposed_keys.insert(k);
                    }
                }
            }
        }
        let force_stop = kind == EVENT_TURN_DONE
            && payload["status"] == "preempted"
            && payload["force_stop"].as_bool() == Some(true);
        if kind == EVENT_APP_SHUTDOWN || force_stop {
            if let Some(ref st) = self.attached_store {
                st.cancel_reconnect();
            }
        }
        if force_stop {
            return (lb_state_patch, lb_emit);
        }
        let dry_run = payload.get("dry_run").and_then(Value::as_bool) == Some(true);
        if kind == EVENT_TURN_DONE && !dry_run {
            self.ensure_lightbulb_store().await;
        }
        let agent_id =
            (!self.agent_id.is_empty() && self.agent_id != "agent").then_some(self.agent_id.as_str());
        let signals = std::mem::take(&mut self.lightbulb_signals);
        let eval = self
            .lightbulb
            .evaluate_event(kind, turn, payload, signals, dry_run, agent_id)
            .await;
        self.lightbulb_signals = eval.signals;
        if eval.signals_changed && is_rpc && matches!(kind, EVENT_TURN_DONE | EVENT_TURN_ERROR) {
            if let Ok(encoded) = serde_json::to_value(&self.lightbulb_signals) {
                lb_state_patch.insert(STATE_LIGHTBULB_SIGNALS.to_string(), Some(encoded));
            }
        }
        for ev in eval.emit {
            lb_emit.push(EmitMsg {
                kind: ev.kind,
                payload: ev.payload,
                parts: Vec::new(),
                priority: 0,
                targets: Vec::new(),
            });
        }
        (lb_state_patch, lb_emit)
    }

    /// Retries a previously failed `init_target` on non-shutdown events and replays a saved
    /// `app.start` if one arrived while initialization was failing. Returns `true` when a saved
    /// `app.start` was replayed against the newly created recorder.
    fn retry_pending_init(&mut self, kind: &str, payload: &Value, state: &State) -> bool {
        if kind == EVENT_APP_SHUTDOWN {
            if let Some(pending) = self.pending_init.as_mut() {
                let rid = payload["runtime_id"].as_u64().unwrap_or(0);
                if pending.app_start.as_ref().is_some_and(|s| s.rid == rid) {
                    pending.app_start = None;
                }
            }
            return false;
        }
        let Some(mut pending) = self.pending_init.take() else {
            return false;
        };
        match init_target(&pending.cfg, &pending.hello_agent_id) {
            Ok(init) => {
                self.recorder = init.recorder;
                self.tape_path = init.tape_path;
                self.branch_summary = init.branch_summary;
                self.pending_restore_messages = init.pending_restore_messages;
                self.pending_startup_prune = init.pending_startup_prune;
                self.init_error = None;
                if kind != EVENT_APP_START {
                    if let (Some(start), Some(rec)) = (pending.app_start, self.recorder.as_mut()) {
                        rec.on_app_start(
                            start.rid,
                            &start.state,
                            start.base_tools,
                            Vec::new(),
                            None,
                            None,
                        );
                        return true;
                    }
                }
                false
            }
            Err(e) => {
                if kind == EVENT_APP_START {
                    let rid = payload["runtime_id"].as_u64().unwrap_or(0);
                    let base_tools =
                        Vec::<Value>::deserialize(&payload["base_tools"]).unwrap_or_default();
                    pending.app_start =
                        Some(PendingAppStart { rid, state: state.clone(), base_tools });
                }
                self.init_error = Some(e);
                self.pending_init = Some(pending);
                false
            }
        }
    }

    fn queue_recovered_branch_meta(&mut self, had_meta: bool, kind: &str) {
        if kind == EVENT_APP_START || had_meta || self.pending_branch_meta.is_some() {
            return;
        }
        if let Some(mut bm) = self.recorder.as_ref().and_then(TapeRecorder::branch_meta).cloned() {
            if bm.branch_summary.is_none() {
                bm.branch_summary = self.branch_summary.clone();
            }
            self.pending_branch_meta = Some(bm);
        }
    }

    async fn record_tape_event(
        &mut self,
        kind: &str,
        turn: u64,
        payload: Value,
        state: &State,
    ) -> TapeEventStatus {
        if !self.tape_enabled {
            return TapeEventStatus::default();
        }
        let had_meta = self.recorder.as_ref().and_then(TapeRecorder::branch_meta).is_some();
        let was_active = self.recorder.as_ref().is_some_and(TapeRecorder::is_active);
        let replayed_start = self.retry_pending_init(kind, &payload, state);
        let mut attempted_io = replayed_start;
        let replay_failed =
            replayed_start && self.recorder.as_ref().is_some_and(|r| r.error().is_some());
        if kind.starts_with(EVENT_TRACE_PREFIX) {
            if !replay_failed {
                if let Some(rec) = &mut self.recorder {
                    if rec.record_event(kind, payload, state) != RecordOutcome::Skipped {
                        attempted_io = true;
                    }
                }
            }
            self.queue_recovered_branch_meta(had_meta, kind);
            let newly_activated =
                !was_active && self.recorder.as_ref().is_some_and(TapeRecorder::is_active);
            return TapeEventStatus { attempted_io, newly_activated };
        }
        let force_stop_preempted = kind == EVENT_TURN_DONE
            && payload["status"] == "preempted"
            && payload["force_stop"].as_bool() == Some(true);
        let traj_active = self.trajectory.is_some()
            || self.trajectory_init.is_some()
            || self.pending_trajectory.is_some();
        let mut payload_opt = Some(payload);
        let mut event_failed = replay_failed;
        if let Some(rec) = &mut self.recorder {
            match kind {
                EVENT_APP_START => {
                    if let Some(pl) = payload_opt.as_ref() {
                        let rid = pl["runtime_id"].as_u64().unwrap_or(0);
                        let bt = Vec::<Value>::deserialize(&pl["base_tools"]).unwrap_or_default();
                        let can_open = rec.can_open();
                        rec.on_app_start(rid, state, bt, Vec::new(), None, None);
                        if can_open {
                            attempted_io = true;
                        }
                    }
                }
                EVENT_APP_SHUTDOWN => {
                    let rid = payload_opt.as_ref().and_then(|p| p["runtime_id"].as_u64()).unwrap_or(0);
                    rec.on_app_shutdown(rid);
                    attempted_io = true;
                }
                EVENT_TURN_DONE if !replay_failed => {
                    let rec_pl = if traj_active {
                        payload_opt.clone().unwrap_or(Value::Null)
                    } else {
                        payload_opt.take().unwrap_or(Value::Null)
                    };
                    match rec.record_event(kind, rec_pl, state) {
                        RecordOutcome::Skipped => {}
                        RecordOutcome::Recorded => attempted_io = true,
                        RecordOutcome::Failed => {
                            attempted_io = true;
                            event_failed = true;
                        }
                    }
                }
                _ => {}
            }
        }
        if kind == EVENT_APP_SHUTDOWN || force_stop_preempted {
            if let Some(ref st) = self.attached_store {
                st.cancel_reconnect();
            }
        }
        if (kind == EVENT_TURN_DONE || kind == EVENT_APP_SHUTDOWN) && !event_failed {
            if let Some(rec) = &mut self.recorder {
                // `TapeRecorder::flush` records transient sync failures on the recorder itself
                // (never in `init_error`) so subsequent writes/probes can clear them.
                if rec.flush().is_err() {
                    attempted_io = true;
                }
            }
        }
        self.queue_recovered_branch_meta(had_meta, kind);
        let status = TapeEventStatus {
            attempted_io,
            newly_activated: !was_active
                && self.recorder.as_ref().is_some_and(TapeRecorder::is_active),
        };
        if kind == EVENT_APP_START {
            // Keep `TraceDb::open` + `app.start` insert (and any WAL autocheckpoint or SQLite
            // `busy_timeout` wait) off the fatal blocking `app.start` RPC; subsequent trajectory
            // events and `tape/*` queries await `trajectory_init` to preserve ordering.
            if let Some(pl) = payload_opt {
                self.schedule_app_start_trajectory(turn, pl, state);
            }
            return status;
        }
        if TAPE_TRAJECTORY_EVENTS.contains(&kind) {
            self.ensure_trajectory().await;
        }
        if let Some(traj) = &self.trajectory {
            if TAPE_TRAJECTORY_EVENTS.contains(&kind) {
                if let Some(mut traj_payload) = payload_opt {
                    if let Some(obj) = traj_payload.as_object_mut() {
                        if !obj.contains_key("trace_id") {
                            if let Some(ref tid) = self.trace_id {
                                obj.insert("trace_id".into(), Value::String(tid.clone()));
                            }
                        }
                        if !obj.contains_key("session_id") {
                            if let Some(sid) = self
                                .recorder
                                .as_ref()
                                .and_then(|r| r.branch_meta().map(|bm| bm.session_id.clone()))
                            {
                                obj.insert("session_id".into(), Value::String(sid));
                            }
                        }
                    }
                    traj.handle(kind, turn, traj_payload, state).await;
                }
            }
            if kind == EVENT_APP_SHUTDOWN {
                traj.flush_all().await;
            }
        }
        status
    }

    fn compute_event_patch(
        &mut self,
        kind: &str,
        state: &State,
        state_meta: Option<&StateMeta>,
    ) -> Option<StatePatch> {
        if !self.tape_enabled {
            return None;
        }
        let msgs_empty =
            state_meta.map_or_else(|| state.messages.is_empty(), |m| m.message_count == 0);
        if kind == EVENT_APP_START {
            if let Some(mut bm) =
                self.recorder.as_ref().and_then(TapeRecorder::branch_meta).cloned()
            {
                if bm.branch_summary.is_none() {
                    bm.branch_summary = self.branch_summary.clone();
                }
                let mut p = StatePatch::default();
                if let Ok(mv) = serde_json::to_value(&bm) {
                    p.plugin_state_patch.insert(crate::TAPE_STATE_KEY.into(), mv);
                }
                return Some(p);
            }
            return self.tape_path.as_ref().map(|tp| {
                let mut p = StatePatch::default();
                let mut meta = serde_json::json!({
                    "path": tp.display().to_string(),
                    "session_id": crate::sess_id(None, tp),
                    "branch_id": crate::DEFAULT_TAPE_BRANCH_ID,
                });
                if let Some(bs) = &self.branch_summary {
                    meta["branch_summary"] = serde_json::json!(bs);
                }
                p.plugin_state_patch.insert(crate::TAPE_STATE_KEY.into(), meta);
                p
            });
        }
        if kind == EVENT_TURN_START {
            let restored_msgs =
                self.pending_restore_messages.take().filter(|_| msgs_empty).map(|mut msgs| {
                    if let Some(m) = msgs.iter_mut().find(|m| m.role == "system") {
                        if !state.system_prompt.trim().is_empty() {
                            m.content = state.system_prompt.clone();
                        }
                    }
                    msgs
                });
            let rewound_meta = self.pending_branch_meta.take();
            if restored_msgs.is_some() || rewound_meta.is_some() {
                let mut p = StatePatch { replace_messages: restored_msgs, ..Default::default() };
                if let Some(bm) = rewound_meta {
                    if let Ok(mv) = serde_json::to_value(&bm) {
                        p.plugin_state_patch.insert(crate::TAPE_STATE_KEY.into(), mv);
                    }
                }
                return Some(p);
            }
        }
        None
    }

    async fn eval_skill_prune_audit_event(
        &mut self,
        kind: &str,
        payload: &Value,
        state: &State,
        is_rpc: bool,
        state_patch: &mut std::collections::BTreeMap<String, Option<Value>>,
        emit: &mut Vec<EmitMsg>,
    ) {
        if is_rpc && !self.pending_audit_emits.is_empty() {
            emit.append(&mut self.pending_audit_emits);
        }
        if !(self.skill_prune_audit.enabled && SKILL_PRUNE_AUDIT_EVENTS.contains(&kind)) {
            return;
        }
        if let Some(sv) = state.plugin_state.get(STATE_SKILL_PRUNE_AUDIT) {
            if let Ok(parsed) = serde_json::from_value::<SkillPruneAuditState>(sv.clone()) {
                if parsed.audits_run > self.skill_prune_audit_state.audits_run
                    || parsed.last_audit_ms > self.skill_prune_audit_state.last_audit_ms
                {
                    self.skill_prune_audit_state = parsed;
                }
            }
        }
        let dry_run = payload.get("dry_run").and_then(Value::as_bool) == Some(true);
        if self.skill_prune_audit.enqueue_backlog_task
            && !dry_run
            && (self.skill_prune_audit.has_configured_roots() || kind != EVENT_TURN_DONE)
        {
            self.ensure_lightbulb_store().await;
        }
        let now_ms = payload
            .get("now_ms")
            .and_then(Value::as_i64)
            .unwrap_or_else(impromptu_store::epoch_now_ms);
        let eval = self
            .skill_prune_audit
            .evaluate_event(kind, payload, self.skill_prune_audit_state.clone(), dry_run, now_ms)
            .await;
        self.skill_prune_audit_state = eval.state;
        if eval.state_changed && is_rpc {
            if let Ok(encoded) = serde_json::to_value(&self.skill_prune_audit_state) {
                state_patch.insert(STATE_SKILL_PRUNE_AUDIT.to_string(), Some(encoded));
            }
        }
        for ev in eval.emit {
            let msg = EmitMsg {
                kind: ev.kind,
                payload: ev.payload,
                parts: Vec::new(),
                priority: 0,
                targets: Vec::new(),
            };
            if is_rpc {
                emit.push(msg);
            } else if self.pending_audit_emits.len() < 8 {
                self.pending_audit_emits.push(msg);
            }
        }
    }

    pub(crate) async fn handle_event(
        &mut self,
        kind: &str,
        turn: u64,
        payload: Value,
        raw_state: Option<Value>,
        state_meta: Option<&StateMeta>,
        is_rpc: bool,
    ) -> Result<EventHandleResult, RpcError> {
        let state = self.parse_event_state(kind, raw_state)?;
        let (mut lb_state_patch, mut lb_emit) =
            self.eval_lightbulb_event(kind, turn, &payload, &state, is_rpc).await;
        self.eval_skill_prune_audit_event(
            kind,
            &payload,
            &state,
            is_rpc,
            &mut lb_state_patch,
            &mut lb_emit,
        )
        .await;
        let mut status = self.record_tape_event(kind, turn, payload, &state).await;
        if !is_rpc {
            if kind == EVENT_APP_START || status.newly_activated {
                self.schedule_startup_prune();
            }
            return Ok(EventHandleResult::default());
        }
        if self.tape_enabled {
            // Blocking events that do not append (e.g. `turn.start`) re-probe only while an
            // earlier error is active, so an ongoing fault stays fail-closed and a cleared fault
            // recovers immediately without masking an event that just failed on this call.
            if self.init_error.is_none() && !status.attempted_io && kind != EVENT_APP_SHUTDOWN {
                let had_meta = self.recorder.as_ref().and_then(TapeRecorder::branch_meta).is_some();
                let was_active = self.recorder.as_ref().is_some_and(TapeRecorder::is_active);
                if let Some(rec) = &mut self.recorder {
                    let _ = rec.probe_recovery();
                }
                self.queue_recovered_branch_meta(had_meta, kind);
                status.newly_activated |=
                    !was_active && self.recorder.as_ref().is_some_and(TapeRecorder::is_active);
            }
            if let Some(err) = self
                .init_error
                .clone()
                .or_else(|| self.recorder.as_ref().and_then(TapeRecorder::error).map(str::to_owned))
            {
                return Err(RpcError::new(RpcErrorCode::InternalError, err));
            }
        }
        let patch = self.compute_event_patch(kind, &state, state_meta);
        if kind == EVENT_APP_START || status.newly_activated {
            self.schedule_startup_prune();
        }
        Ok(EventHandleResult { patch, state_patch: lb_state_patch, emit: lb_emit, ..Default::default() })
    }

    pub(crate) async fn shutdown(&mut self) {
        self.stop.cancel();
        if let Some(init) = self.trajectory_init.take() {
            if init.handle.is_finished() {
                if let TrajectoryInitState::Ready(Some(traj)) = init.rx.borrow().clone() {
                    self.trajectory = Some(traj);
                }
            } else {
                init.handle.abort();
            }
        }
        if let Some(traj) = &self.trajectory {
            traj.flush_all().await;
        }
        if let Some(rec) = &mut self.recorder {
            let _ = rec.flush();
        }
        self.wait_for_startup_prune().await;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        spawn_startup_prune_with, TapeEnvConfig, TapePluginRuntime, EVENT_APP_SHUTDOWN,
        EVENT_APP_START, EVENT_TURN_DONE, EVENT_TURN_START,
    };
    use crate::{
        blobs_dir, read_tape_log, walk_files, write_line_with_rollback, Tape, TapeRecorder,
        TapeSink, TapeTargetSpec, TAPE_STATE_KEY,
    };
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_core::{Context, Event};
    use impromptu_turn::TurnState;
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::fs::{self, File};
    use std::io::{self, BufWriter, ErrorKind, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "impromptu-tape-{label}-{}-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            Self(unique_temp_dir(label))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn enospc() -> io::Error {
        io::Error::new(ErrorKind::StorageFull, "No space left on device (os error 28)")
    }

    #[derive(Clone, Copy, Default)]
    enum FaultMode {
        #[default]
        None,
        /// Writes `prefix` bytes on the first `write` call, then returns `StorageFull` on the
        /// follow-up `write` inside `write_all`. `remaining: None` repeats until cleared.
        ShortWrite {
            prefix: usize,
            remaining: Option<usize>,
        },
        FlushFail {
            remaining: Option<usize>,
        },
        SyncFail {
            remaining: Option<usize>,
        },
    }

    #[derive(Default)]
    struct FaultState {
        mode: FaultMode,
        in_short_write: bool,
        fail_rollbacks: usize,
        write_calls: usize,
    }

    #[derive(Clone, Default)]
    struct FaultControl(Arc<Mutex<FaultState>>);

    impl FaultControl {
        fn set(&self, mode: FaultMode) {
            let mut st = self.0.lock().unwrap();
            st.mode = mode;
            st.in_short_write = false;
        }

        fn fail_next_rollbacks(&self, count: usize) {
            self.0.lock().unwrap().fail_rollbacks = count;
        }

        fn write_calls(&self) -> usize {
            self.0.lock().unwrap().write_calls
        }
    }

    fn consume_remaining(remaining: Option<usize>) -> Option<Option<usize>> {
        match remaining {
            None => Some(None),
            Some(0 | 1) => None,
            Some(n) => Some(Some(n - 1)),
        }
    }

    struct FaultySink {
        inner: Box<dyn TapeSink>,
        ctrl: FaultControl,
    }

    impl FaultySink {
        fn new(inner: Box<dyn TapeSink>, ctrl: FaultControl) -> Self {
            Self { inner, ctrl }
        }
    }

    impl Write for FaultySink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let prefix = {
                let mut st = self.ctrl.0.lock().unwrap();
                st.write_calls += 1;
                match st.mode {
                    FaultMode::ShortWrite { prefix, remaining } => {
                        if st.in_short_write || prefix == 0 || buf.len() <= 1 {
                            st.in_short_write = false;
                            st.mode = match consume_remaining(remaining) {
                                Some(rem) => FaultMode::ShortWrite { prefix, remaining: rem },
                                None => FaultMode::None,
                            };
                            return Err(enospc());
                        }
                        st.in_short_write = true;
                        Some(prefix.min(buf.len() - 1))
                    }
                    _ => None,
                }
            };
            match prefix {
                Some(n) => {
                    self.inner.write_all(&buf[..n])?;
                    Ok(n)
                }
                None => self.inner.write(buf),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            {
                let mut st = self.ctrl.0.lock().unwrap();
                if let FaultMode::FlushFail { remaining } = st.mode {
                    st.mode = match consume_remaining(remaining) {
                        Some(rem) => FaultMode::FlushFail { remaining: rem },
                        None => FaultMode::None,
                    };
                    return Err(enospc());
                }
            }
            self.inner.flush()
        }
    }

    impl TapeSink for FaultySink {
        fn seek_end(&mut self) -> io::Result<u64> {
            self.inner.seek_end()
        }

        fn rollback(&mut self, len: u64) -> io::Result<()> {
            {
                let mut st = self.ctrl.0.lock().unwrap();
                if st.fail_rollbacks > 0 {
                    st.fail_rollbacks -= 1;
                    return Err(io::Error::other("injected rollback failure"));
                }
            }
            self.inner.rollback(len)
        }

        fn sync_data(&mut self) -> io::Result<()> {
            {
                let mut st = self.ctrl.0.lock().unwrap();
                if let FaultMode::SyncFail { remaining } = st.mode {
                    st.mode = match consume_remaining(remaining) {
                        Some(rem) => FaultMode::SyncFail { remaining: rem },
                        None => FaultMode::None,
                    };
                    return Err(enospc());
                }
            }
            self.inner.sync_data()
        }
    }

    struct BufferedSink(Option<BufWriter<Box<dyn TapeSink>>>);

    impl BufferedSink {
        fn new(inner: Box<dyn TapeSink>) -> Self {
            Self(Some(BufWriter::with_capacity(8192, inner)))
        }
    }

    impl Write for BufferedSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.as_mut().expect("buffered sink present").write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.as_mut().expect("buffered sink present").flush()
        }
    }

    impl TapeSink for BufferedSink {
        fn seek_end(&mut self) -> io::Result<u64> {
            self.0.as_mut().expect("buffered sink present").get_mut().seek_end()
        }

        fn rollback(&mut self, len: u64) -> io::Result<()> {
            let (mut inner, _discarded) =
                self.0.take().expect("buffered sink present").into_parts();
            let res = inner.rollback(len);
            self.0 = Some(BufWriter::with_capacity(8192, inner));
            res
        }

        fn sync_data(&mut self) -> io::Result<()> {
            self.0.as_mut().expect("buffered sink present").get_mut().sync_data()
        }
    }

    fn assert_strict_jsonl(path: &Path, expected_lines: usize) {
        let raw = fs::read(path).expect("read tape bytes");
        assert!(!raw.contains(&0), "tape must not contain NUL bytes from un-seeked truncate");
        let text = std::str::from_utf8(&raw).expect("tape must be valid UTF-8");
        if expected_lines == 0 {
            assert!(text.is_empty(), "expected empty tape, got {text:?}");
            return;
        }
        assert!(text.ends_with('\n'), "tape must end with newline: {text:?}");
        let lines: Vec<&str> = text[..text.len() - 1].split('\n').collect();
        assert_eq!(lines.len(), expected_lines, "unexpected line count in {text:?}");
        for (idx, line) in lines.iter().enumerate() {
            assert!(!line.trim().is_empty(), "unexpected blank line at index {idx}");
            serde_json::from_str::<Value>(line)
                .unwrap_or_else(|e| panic!("torn JSONL line {idx}: {e}: {line:?}"));
        }
    }

    #[test]
    fn spawn_startup_prune_is_nonblocking_and_deduplicates_per_state_dir() {
        let dir_a = unique_temp_dir("prune-test-a");
        let dir_b = unique_temp_dir("prune-test-b");
        let dir_a_alias = dir_a.join(".");
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let t0 = Instant::now();
        let first = spawn_startup_prune_with(&dir_a, move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        })
        .expect("first prune spawned");
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "startup prune must return without waiting for work"
        );
        started_rx.recv_timeout(Duration::from_secs(2)).expect("worker started");

        // Concurrent prune for the same state_dir (including non-canonical spelling) is skipped.
        assert!(
            spawn_startup_prune_with(&dir_a, || panic!("duplicate prune should not run")).is_none()
        );
        assert!(
            spawn_startup_prune_with(&dir_a_alias, || panic!("alias prune should not run"))
                .is_none()
        );

        // Distinct state_dir runs concurrently without blocking.
        let (b_tx, b_rx) = mpsc::channel();
        let other = spawn_startup_prune_with(&dir_b, move || {
            let _ = b_tx.send(());
        })
        .expect("distinct dir spawned");
        b_rx.recv_timeout(Duration::from_secs(2)).expect("distinct dir ran");
        other.join().unwrap();

        // Once the first prune finishes, the same state_dir can be pruned again.
        release_tx.send(()).unwrap();
        first.join().unwrap();
        let (again_tx, again_rx) = mpsc::channel();
        let second = spawn_startup_prune_with(&dir_a, move || {
            let _ = again_tx.send(());
        })
        .expect("in-flight guard should clear after completion");
        again_rx.recv_timeout(Duration::from_secs(2)).expect("second prune finished");
        second.join().unwrap();

        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[tokio::test]
    async fn app_start_defers_prune_until_start_dedups_and_shutdown_cancels_and_joins() {
        let dir = unique_temp_dir("prune-lifecycle");
        let cfg = TapeEnvConfig {
            state_dir: Some(dir.clone()),
            session: Some("s1".into()),
            prune: true,
            ..Default::default()
        };
        let mut rt = TapePluginRuntime::from_config(cfg, "lead");
        assert!(rt.pending_startup_prune.is_some(), "prune must stay deferred after from_config");
        assert!(rt.startup_prune_handle.is_none(), "prune must not spawn during plugin/hello");

        // Hold the single-flight slot to confirm two rapid app.start calls never overlap or block.
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let holder = spawn_startup_prune_with(&dir, move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        })
        .expect("holder spawned");
        started_rx.recv_timeout(Duration::from_secs(2)).expect("holder started");

        rt.handle_event(EVENT_APP_START, 0, json!({"runtime_id": 1}), None, None, true)
            .await
            .unwrap();
        assert!(rt.pending_startup_prune.is_none());
        assert!(rt.startup_prune_handle.is_none(), "overlapping prune must be skipped");

        // Release holder; a second rapid app.start on the same runtime must not re-schedule.
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        rt.handle_event(EVENT_APP_START, 0, json!({"runtime_id": 1}), None, None, true)
            .await
            .unwrap();
        assert!(rt.startup_prune_handle.is_none(), "duplicate app.start must not re-spawn prune");

        // Attach a background prune thread observing `rt.stop` and confirm shutdown cancels+joins.
        let cancel = rt.stop.child_token();
        let observed_cancel = Arc::new(AtomicBool::new(false));
        let observed_w = Arc::clone(&observed_cancel);
        let (w_started_tx, w_started_rx) = mpsc::channel();
        let (wake_tx, wake_rx) = mpsc::channel::<()>();
        let cancel_wait = cancel.clone();
        tokio::spawn(async move {
            cancel_wait.cancelled().await;
            let _ = wake_tx.send(());
        });
        rt.startup_prune_handle = spawn_startup_prune_with(&dir, move || {
            let _ = w_started_tx.send(());
            let _ = wake_rx.recv_timeout(Duration::from_secs(5));
            observed_w.store(cancel.is_cancelled(), Ordering::SeqCst);
        });
        w_started_rx.recv_timeout(Duration::from_secs(2)).expect("prune worker started");

        rt.shutdown().await;
        assert!(observed_cancel.load(Ordering::SeqCst), "shutdown must cancel and join prune");
        assert!(rt.startup_prune_handle.is_none());
        // Single-flight slot is released once shutdown finishes joining.
        let after = spawn_startup_prune_with(&dir, || {}).expect("slot released after shutdown");
        after.join().unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_write_enospc_rolls_back_and_preserves_seq_and_delta_baselines() {
        let tmp = TempDirGuard::new("rollback-seq");
        let tape = tmp.path().join("trajectories/2026-12-25/s1.jsonl");
        let spec = TapeTargetSpec {
            path: tape.clone(),
            is_append: false,
            parent_tape: None,
            parent_node_id: None,
            restore_on_turn_start: false,
            branch_summary: None,
        };
        let mut rec = TapeRecorder::new(spec, Vec::new(), None, Some("m1".into()));
        let mut st = TurnState::default();
        assert!(rec.on_app_start(1, &st, Vec::new(), Vec::new(), None, None).is_some());

        let ctrl = FaultControl::default();
        let c = ctrl.clone();
        rec.wrap_sink_for_test(move |inner| Box::new(FaultySink::new(inner, c)));

        let sys = json!({"role": "system", "content": "sys"});
        let u1 = json!({"role": "user", "content": "u1"});
        let m1_failed = json!({"role": "model", "content": "failed"});
        let m1_ok = json!({"role": "model", "content": "ok"});

        st.plugin_state = BTreeMap::from([("a".into(), json!(1)), ("keep".into(), json!("yes"))]);
        rec.on_event(
            "trace.model",
            json!({"input": {"messages": [sys, u1]}, "output": {"text": "r1"}, "ms": 1}),
            &st,
        );
        assert_eq!(rec.error(), None);
        rec.flush().unwrap();
        let good_bytes = fs::read(&tape).unwrap();
        assert_strict_jsonl(&tape, 2);

        // Short write + ENOSPC rolls back partial bytes and does not advance seq or baselines.
        ctrl.set(FaultMode::ShortWrite { prefix: 17, remaining: None });
        let failed_st = TurnState {
            plugin_state: BTreeMap::from([
                ("a".into(), json!(2)),
                ("only_failed".into(), json!(true)),
            ]),
            ..Default::default()
        };
        rec.on_event(
            "trace.model",
            json!({"input": {"messages": [sys, u1, m1_failed]}, "output": {"text": "drop"}}),
            &failed_st,
        );
        assert!(rec.error().unwrap().contains("No space left on device"));
        assert_eq!(fs::read(&tape).unwrap(), good_bytes);
        // A bare flush() must not clear a prior write failure while the sink may still be full.
        assert!(rec.flush().is_ok());
        assert!(rec.error().unwrap().contains("No space left on device"));

        // Flush failure after writing a complete line also rolls back to `good_bytes`.
        ctrl.set(FaultMode::FlushFail { remaining: Some(1) });
        rec.on_event(
            "trace.model",
            json!({"input": {"messages": [sys, u1, m1_failed]}, "output": {"text": "drop2"}}),
            &failed_st,
        );
        assert!(rec.error().unwrap().contains("No space left on device"));
        assert_eq!(fs::read(&tape).unwrap(), good_bytes);

        // Transient rollback failure retains `pending_rollback_len` and truncates on the next write.
        ctrl.set(FaultMode::ShortWrite { prefix: 13, remaining: Some(1) });
        ctrl.fail_next_rollbacks(1);
        rec.on_event(
            "trace.model",
            json!({"input": {"messages": [sys, u1, m1_failed]}, "output": {"text": "drop3"}}),
            &failed_st,
        );
        assert!(rec.error().unwrap().contains("rollback failed"));
        assert_eq!(fs::read(&tape).unwrap().len(), good_bytes.len() + 13);

        // Next append after fault clears truncates the stale 13 bytes and commits contiguous seq 2.
        st.plugin_state = BTreeMap::from([("a".into(), json!(3)), ("keep".into(), json!("yes"))]);
        rec.on_event(
            "trace.model",
            json!({"input": {"messages": [sys, u1, m1_ok]}, "output": {"text": "r2"}, "ms": 2}),
            &st,
        );
        assert_eq!(rec.error(), None);
        assert_strict_jsonl(&tape, 3);
        let log = read_tape_log(&tape).unwrap();
        assert_eq!(log.nodes.len(), 2);
        assert_eq!(log.nodes[0].record.seq, 1);
        assert_eq!(log.nodes[1].record.seq, 2);
        assert_eq!(log.nodes[0].id.as_deref(), Some("s1:r1"));
        assert_eq!(log.nodes[1].id.as_deref(), Some("s1:r2"));
        assert_eq!(log.nodes[1].parent_id.as_deref(), Some("s1:r1"));
        assert_eq!(log.nodes[1].record.plugin_state, st.plugin_state);
        assert_eq!(log.nodes[1].record.input["messages"], json!([sys, u1, m1_ok]));
        rec.on_app_shutdown(1);
        assert_eq!(rec.error(), None);

        // Append mode (`O_APPEND`) also rolls back short writes cleanly and recovers.
        let before_append = fs::read(&tape).unwrap();
        let append_spec = TapeTargetSpec {
            path: tape.clone(),
            is_append: true,
            parent_tape: None,
            parent_node_id: Some("s1:r2".into()),
            restore_on_turn_start: false,
            branch_summary: None,
        };
        let mut rec2 = TapeRecorder::new(append_spec, Vec::new(), None, None);
        assert!(rec2.on_app_start(2, &st, Vec::new(), Vec::new(), None, None).is_some());
        let ctrl2 = FaultControl::default();
        let c2 = ctrl2.clone();
        rec2.wrap_sink_for_test(move |inner| Box::new(FaultySink::new(inner, c2)));

        ctrl2.set(FaultMode::ShortWrite { prefix: 11, remaining: None });
        rec2.on_event("trace.event", json!({"input": null, "output": {"kind": "drop"}}), &st);
        assert!(rec2.error().unwrap().contains("No space left on device"));
        assert_eq!(fs::read(&tape).unwrap(), before_append);

        ctrl2.set(FaultMode::None);
        rec2.on_event("trace.event", json!({"input": null, "output": {"kind": "ok"}}), &st);
        assert_eq!(rec2.error(), None);
        assert_strict_jsonl(&tape, 4);
        let log2 = read_tape_log(&tape).unwrap();
        assert_eq!(log2.nodes.len(), 3);
        assert_eq!(log2.nodes[2].id.as_deref(), Some("s1:r3"));
        assert_eq!(log2.nodes[2].parent_id.as_deref(), Some("s1:r2"));
        assert_eq!(log2.nodes[2].record.seq, 1);
    }

    #[tokio::test]
    async fn runtime_turn_start_fails_closed_while_enospc_and_recovers_automatically() {
        let tmp = TempDirGuard::new("rt-enospc");
        let cfg = TapeEnvConfig {
            state_dir: Some(tmp.path().to_path_buf()),
            session: Some("rt1".into()),
            ..Default::default()
        };
        let mut rt = TapePluginRuntime::from_config(cfg, "lead");
        let tape = rt.tape_path.clone().expect("tape path");
        rt.handle_event(EVENT_APP_START, 0, json!({"runtime_id": 1}), None, None, true)
            .await
            .unwrap();

        let ctrl = FaultControl::default();
        let c = ctrl.clone();
        rt.recorder
            .as_mut()
            .unwrap()
            .wrap_sink_for_test(move |inner| Box::new(FaultySink::new(inner, c)));

        rt.handle_event(
            "trace.event",
            1,
            json!({"input": null, "output": {"n": 1}}),
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let good_bytes = fs::read(&tape).unwrap();

        // Persistent ENOSPC on async trace event leaves blocking turn.start fail-closed.
        ctrl.set(FaultMode::ShortWrite { prefix: 19, remaining: None });
        rt.handle_event(
            "trace.event",
            1,
            json!({"input": null, "output": {"n": "drop"}}),
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert!(rt.recorder.as_ref().unwrap().error().is_some());
        assert_eq!(fs::read(&tape).unwrap(), good_bytes);

        for turn in [2, 3] {
            let err = rt
                .handle_event(EVENT_TURN_START, turn, json!({}), None, None, true)
                .await
                .expect_err("turn.start must fail closed while ENOSPC is active");
            assert_eq!(err.code, RpcErrorCode::InternalError.code());
            assert!(err.message.contains("No space left on device"), "{}", err.message);
            assert_eq!(fs::read(&tape).unwrap(), good_bytes);
        }

        // A non-recorded `turn.done` (denied without `event`) must also stay fail-closed.
        let denied_err = rt
            .handle_event(EVENT_TURN_DONE, 3, json!({"status": "denied"}), None, None, true)
            .await
            .expect_err("skipped turn.done must stay fail-closed while ENOSPC is active");
        assert_eq!(denied_err.code, RpcErrorCode::InternalError.code());
        assert_eq!(fs::read(&tape).unwrap(), good_bytes);

        // Once the fault clears, blocking turn.start recovers directly with no intervening trace.
        ctrl.set(FaultMode::None);
        rt.handle_event(EVENT_TURN_START, 4, json!({}), None, None, true)
            .await
            .expect("turn.start must recover immediately once fault clears");
        assert_eq!(rt.recorder.as_ref().unwrap().error(), None);
        assert_eq!(rt.init_error, None);
        assert_eq!(fs::read(&tape).unwrap(), good_bytes, "probe must leave tape unchanged");

        // Recovery via an intervening async trace append skips probing on the next turn.start.
        ctrl.set(FaultMode::ShortWrite { prefix: 9, remaining: None });
        let rpc_err = rt
            .handle_event(
                "trace.event",
                4,
                json!({"input": null, "output": {"n": "drop2"}}),
                None,
                None,
                true,
            )
            .await
            .expect_err("blocking trace event must return ENOSPC");
        assert_eq!(rpc_err.code, RpcErrorCode::InternalError.code());
        assert_eq!(fs::read(&tape).unwrap(), good_bytes);

        ctrl.set(FaultMode::None);
        rt.handle_event(
            "trace.event",
            4,
            json!({"input": null, "output": {"n": 2}}),
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(rt.recorder.as_ref().unwrap().error(), None);
        let writes_before = ctrl.write_calls();
        rt.handle_event(EVENT_TURN_START, 5, json!({}), None, None, true).await.unwrap();
        assert_eq!(ctrl.write_calls(), writes_before, "healthy turn.start must not probe");

        assert_strict_jsonl(&tape, 3);
        let log = read_tape_log(&tape).unwrap();
        let seqs: Vec<u64> = log.nodes.iter().map(|n| n.record.seq).collect();
        assert_eq!(seqs, vec![1, 2]);
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn runtime_turn_done_oneshot_write_flush_and_sync_errors_fail_event_then_recover() {
        let tmp = TempDirGuard::new("rt-oneshot");
        let cfg = TapeEnvConfig {
            state_dir: Some(tmp.path().to_path_buf()),
            session: Some("rt2".into()),
            ..Default::default()
        };
        let mut rt = TapePluginRuntime::from_config(cfg, "lead");
        let tape = rt.tape_path.clone().expect("tape path");
        rt.handle_event(EVENT_APP_START, 0, json!({"runtime_id": 1}), None, None, true)
            .await
            .unwrap();
        let ctrl = FaultControl::default();
        let c = ctrl.clone();
        rt.recorder
            .as_mut()
            .unwrap()
            .wrap_sink_for_test(move |inner| Box::new(FaultySink::new(inner, c)));
        let header_bytes = fs::read(&tape).unwrap();

        for (turn, fault) in [
            (1, FaultMode::ShortWrite { prefix: 15, remaining: Some(1) }),
            (2, FaultMode::FlushFail { remaining: Some(1) }),
        ] {
            ctrl.set(fault);
            let err = rt
                .handle_event(
                    EVENT_TURN_DONE,
                    turn,
                    json!({"turn": turn, "steps": 1, "status": "completed", "reply": "ok"}),
                    None,
                    None,
                    true,
                )
                .await
                .expect_err("one-shot failure must not be masked on the failing turn.done");
            assert_eq!(err.code, RpcErrorCode::InternalError.code());
            assert_eq!(rt.init_error, None);
            assert_eq!(fs::read(&tape).unwrap(), header_bytes);

            rt.handle_event(EVENT_TURN_START, turn + 1, json!({}), None, None, true)
                .await
                .expect("next turn.start must recover after one-shot write/flush failure");
            assert_eq!(rt.recorder.as_ref().unwrap().error(), None);
        }

        // One-shot sync_data failure on both `completed` (sync_now in record_event) and `error`
        // (post-event `rec.flush()`) must fail that turn.done without latching `init_error` or
        // duplicating `seq` of the already-written complete line.
        for (turn, status) in [(3, "completed"), (4, "error")] {
            ctrl.set(FaultMode::SyncFail { remaining: Some(1) });
            let err = rt
                .handle_event(
                    EVENT_TURN_DONE,
                    turn,
                    json!({"turn": turn, "steps": 1, "status": status, "reply": status}),
                    None,
                    None,
                    true,
                )
                .await
                .expect_err("one-shot sync_data failure must fail turn.done");
            assert_eq!(err.code, RpcErrorCode::InternalError.code());
            assert_eq!(rt.init_error, None, "flush error must never pollute init_error");

            rt.handle_event(EVENT_TURN_START, turn + 1, json!({}), None, None, true)
                .await
                .expect("next turn.start must recover after transient sync_data failure");
            assert_eq!(rt.recorder.as_ref().unwrap().error(), None);
        }

        rt.handle_event(
            "trace.event",
            5,
            json!({"input": null, "output": {"after": true}}),
            None,
            None,
            true,
        )
        .await
        .unwrap();
        assert_strict_jsonl(&tape, 4);
        let log = read_tape_log(&tape).unwrap();
        let seqs: Vec<u64> = log.nodes.iter().map(|n| n.record.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3]);
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn runtime_transient_init_and_open_errors_recover_while_invalid_parent_stays_closed() {
        let tmp = TempDirGuard::new("rt-init");

        // A: `from_config` and `app.start` fail while `state_dir` is blocked by a file, then
        // `turn.start` recovers, replays the saved `app.start`, and emits `TAPE_STATE_KEY`.
        let state_a = tmp.path().join("state-a");
        fs::write(&state_a, b"blocker").unwrap();
        let mut rt_a = TapePluginRuntime::from_config(
            TapeEnvConfig {
                state_dir: Some(state_a.clone()),
                session: Some("sa".into()),
                ..Default::default()
            },
            "lead",
        );
        assert!(rt_a.init_error.is_some());
        assert!(rt_a
            .handle_event(
                EVENT_APP_START,
                0,
                json!({"runtime_id": 7, "base_tools": [{"name": "ping"}]}),
                None,
                None,
                true,
            )
            .await
            .is_err());
        assert!(rt_a
            .handle_event(EVENT_TURN_START, 1, json!({}), None, None, true)
            .await
            .is_err());

        fs::remove_file(&state_a).unwrap();
        let recovered = rt_a
            .handle_event(EVENT_TURN_START, 2, json!({}), None, None, true)
            .await
            .expect("turn.start must recover after state_dir becomes writable");
        assert_eq!(rt_a.init_error, None);
        assert!(rt_a.recorder.as_ref().unwrap().is_active());
        assert_eq!(rt_a.recorder.as_ref().unwrap().error(), None);
        assert!(recovered
            .patch
            .as_ref()
            .is_some_and(|p| p.plugin_state_patch.contains_key(TAPE_STATE_KEY)));

        rt_a.handle_event("trace.event", 2, json!({"output": {"ok": 1}}), None, None, false)
            .await
            .unwrap();
        rt_a.handle_event(
            EVENT_TURN_DONE,
            2,
            json!({"turn": 2, "steps": 1, "status": "completed", "reply": "done"}),
            None,
            None,
            true,
        )
        .await
        .unwrap();
        let tape_a = rt_a.tape_path.clone().expect("recovered tape path");
        assert_strict_jsonl(&tape_a, 3);
        let log_a = read_tape_log(&tape_a).unwrap();
        assert_eq!(log_a.header.base_tools, vec![json!({"name": "ping"})]);
        assert_eq!(
            log_a.nodes.iter().map(|n| n.record.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );
        rt_a.shutdown().await;

        // B: `from_config` fails, blocker clears before `app.start`, `app.start` recovers.
        let state_b = tmp.path().join("state-b");
        fs::write(&state_b, b"blocker").unwrap();
        let mut rt_b = TapePluginRuntime::from_config(
            TapeEnvConfig {
                state_dir: Some(state_b.clone()),
                session: Some("sb".into()),
                ..Default::default()
            },
            "lead",
        );
        assert!(rt_b.init_error.is_some());
        fs::remove_file(&state_b).unwrap();
        rt_b.handle_event(EVENT_APP_START, 0, json!({"runtime_id": 1}), None, None, true)
            .await
            .unwrap();
        assert_eq!(rt_b.init_error, None);
        assert!(rt_b.recorder.as_ref().unwrap().is_active());
        rt_b.shutdown().await;

        // C: `app.shutdown` does not create a fresh tape after a failed init.
        let state_c = tmp.path().join("state-c");
        fs::write(&state_c, b"blocker").unwrap();
        let mut rt_c = TapePluginRuntime::from_config(
            TapeEnvConfig {
                state_dir: Some(state_c.clone()),
                session: Some("sc".into()),
                ..Default::default()
            },
            "lead",
        );
        fs::remove_file(&state_c).unwrap();
        assert!(rt_c
            .handle_event(EVENT_APP_SHUTDOWN, 0, json!({"runtime_id": 1}), None, None, true)
            .await
            .is_err());
        assert!(!state_c.exists(), "shutdown must not lazily initialize a new tape dir");
        rt_c.shutdown().await;

        // D: Explicit `tape_path` fails in `TapeRecorder::on_app_start`, then recovers on
        // `turn.start` once the parent directory is creatable.
        let parent_d = tmp.path().join("parent-d");
        fs::write(&parent_d, b"blocker").unwrap();
        let tape_d = parent_d.join("sd.jsonl");
        let mut rt_d = TapePluginRuntime::from_config(
            TapeEnvConfig { tape_path: Some(tape_d.clone()), ..Default::default() },
            "lead",
        );
        assert_eq!(rt_d.init_error, None);
        assert!(rt_d
            .handle_event(EVENT_APP_START, 0, json!({"runtime_id": 3}), None, None, true)
            .await
            .is_err());
        assert!(rt_d
            .handle_event(EVENT_TURN_START, 1, json!({}), None, None, true)
            .await
            .is_err());
        fs::remove_file(&parent_d).unwrap();
        let rec_d = rt_d
            .handle_event(EVENT_TURN_START, 2, json!({}), None, None, true)
            .await
            .expect("turn.start must retry pending_open and recover");
        assert!(rt_d.recorder.as_ref().unwrap().is_active());
        assert_eq!(rt_d.recorder.as_ref().unwrap().error(), None);
        assert!(rec_d
            .patch
            .as_ref()
            .is_some_and(|p| p.plugin_state_patch.contains_key(TAPE_STATE_KEY)));
        rt_d.handle_event("trace.event", 2, json!({"output": {"ok": 1}}), None, None, true)
            .await
            .unwrap();
        assert_strict_jsonl(&tape_d, 2);
        assert_eq!(read_tape_log(&tape_d).unwrap().nodes[0].record.seq, 1);
        rt_d.shutdown().await;

        // E: Permanent invalid `parent_node_id` remains strictly fail-closed.
        let mut rt_e = TapePluginRuntime::from_config(
            TapeEnvConfig {
                tape_path: Some(tape_a),
                append: true,
                parent_node_id: Some("missing-node".into()),
                ..Default::default()
            },
            "lead",
        );
        for (kind, turn) in [(EVENT_APP_START, 0), (EVENT_TURN_START, 1), (EVENT_TURN_START, 2)] {
            let err = rt_e
                .handle_event(kind, turn, json!({"runtime_id": 9}), None, None, true)
                .await
                .expect_err("invalid parent_node_id must stay fail-closed");
            assert!(err.message.contains("not found"), "{}", err.message);
        }
        rt_e.shutdown().await;
    }

    #[tokio::test]
    async fn runtime_blob_error_recovers_and_truncated_blob_is_replaced() {
        let tmp = TempDirGuard::new("rt-blob");
        let mut rt = TapePluginRuntime::from_config(
            TapeEnvConfig {
                state_dir: Some(tmp.path().to_path_buf()),
                session: Some("sb".into()),
                ..Default::default()
            },
            "lead",
        );
        let tape = rt.tape_path.clone().expect("tape path");
        let bdir = blobs_dir(&tape);
        rt.handle_event(EVENT_APP_START, 0, json!({"runtime_id": 1}), None, None, true)
            .await
            .unwrap();

        // Pre-seed a truncated blob with the exact SHA-256 of `big1`; `spill_value` must replace
        // it instead of reusing the truncated file.
        let big1 = json!("Z".repeat(4096));
        let sha1 = hex::encode(Sha256::digest(big1.to_string().as_bytes()));
        let blob1_path = bdir.join(format!("{sha1}.json"));
        fs::write(&blob1_path, b"\"truncated").unwrap();
        rt.handle_event("trace.event", 1, json!({"output": big1}), None, None, true)
            .await
            .unwrap();
        assert_eq!(read_tape_log(&tape).unwrap().nodes[0].record.output, big1);

        // Block `blobs_dir` with a regular file (while the JSONL file itself remains writable).
        let bdir_bak = tmp.path().join("blobs-bak");
        fs::rename(&bdir, &bdir_bak).unwrap();
        fs::write(&bdir, b"blocker").unwrap();
        let big2 = json!("Y".repeat(4096));
        assert!(rt
            .handle_event("trace.event", 1, json!({"output": big2}), None, None, true)
            .await
            .is_err());
        assert!(rt
            .handle_event(EVENT_TURN_START, 2, json!({}), None, None, true)
            .await
            .is_err());

        // A small non-spilling append commits to JSONL but must not clear the prior `Blob` error
        // while `blobs_dir` remains unwritable.
        rt.handle_event("trace.event", 2, json!({"output": "ok"}), None, None, false)
            .await
            .unwrap();
        assert!(rt
            .handle_event(EVENT_TURN_START, 2, json!({}), None, None, true)
            .await
            .is_err());

        // Removing the blocker lets `turn.start` recreate `blobs_dir`, probe, and recover.
        fs::remove_file(&bdir).unwrap();
        rt.handle_event(EVENT_TURN_START, 3, json!({}), None, None, true)
            .await
            .expect("turn.start must recover once blobs_dir is writable");
        assert_eq!(rt.recorder.as_ref().unwrap().error(), None);
        assert!(bdir.is_dir());
        assert_eq!(fs::read_dir(&bdir).unwrap().count(), 0, "probe temp file must be removed");

        fs::copy(bdir_bak.join(format!("{sha1}.json")), &blob1_path).unwrap();
        rt.handle_event("trace.event", 3, json!({"output": big2}), None, None, true)
            .await
            .unwrap();
        assert_strict_jsonl(&tape, 4);
        let log = read_tape_log(&tape).unwrap();
        assert_eq!(log.nodes.iter().map(|n| n.record.seq).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(log.nodes[0].record.output, big1);
        assert_eq!(log.nodes[1].record.output, json!("ok"));
        assert_eq!(log.nodes[2].record.output, big2);
        let leftovers: Vec<_> = fs::read_dir(&bdir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) != Some("json"))
            .collect();
        assert!(leftovers.is_empty(), "unexpected leftover temp files: {leftovers:?}");
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn write_line_rollback_covers_empty_header_buffered_flush_and_tape_attach() {
        let tmp = TempDirGuard::new("hdr-buf-attach");

        // Short write on an empty file (header write path) truncates cleanly back to 0 bytes, and
        // a buffered sink failing mid-flush discards uncommitted buffered bytes on rollback.
        let path = tmp.path().join("buffered.jsonl");
        let ctrl = FaultControl::default();
        let file = File::create(&path).unwrap();
        let mut sink = BufferedSink::new(Box::new(FaultySink::new(Box::new(file), ctrl.clone())));

        ctrl.set(FaultMode::ShortWrite { prefix: 8, remaining: Some(1) });
        assert!(write_line_with_rollback(&mut sink, b"{\"header\":{\"bad\":true}}\n").is_err());
        assert_strict_jsonl(&path, 0);

        assert!(write_line_with_rollback(&mut sink, b"{\"header\":{\"ok\":true}}\n").is_ok());
        assert_strict_jsonl(&path, 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"header\":{\"ok\":true}}\n");

        // In-process `Tape::attach` recovers when a blocked session root clears before `app.start`,
        // and still reports an error when the root remains blocked.
        let root_ok = tmp.path().join("attach-ok");
        fs::write(&root_ok, b"blocker").unwrap();
        let mut ctx_ok = Context::default();
        ctx_ok.enable_memory_state();
        let tape_ok = Tape::session(&root_ok, "s-ok");
        let err_ok = tape_ok.error_slot();
        tape_ok.attach(&mut ctx_ok);
        fs::remove_file(&root_ok).unwrap();
        ctx_ok.source(|sink, _| async move {
            sink.push(Event::new("shutdown", json!({})));
        });
        ctx_ok.run().await.unwrap();
        assert_eq!(*err_ok.lock().unwrap(), None);
        let tapes: Vec<_> = walk_files(&root_ok.join("trajectories"), None).collect();
        assert_eq!(tapes.len(), 1);
        let log_ok = read_tape_log(&tapes[0]).unwrap();
        assert_eq!(log_ok.header.session_id.as_deref(), Some("s-ok"));
        assert_strict_jsonl(&tapes[0], 1 + log_ok.nodes.len());

        let root_bad = tmp.path().join("attach-bad");
        fs::write(&root_bad, b"blocker").unwrap();
        let mut ctx_bad = Context::default();
        ctx_bad.enable_memory_state();
        let tape_bad = Tape::session(&root_bad, "s-bad");
        let err_bad = tape_bad.error_slot();
        tape_bad.attach(&mut ctx_bad);
        ctx_bad.source(|sink, _| async move {
            sink.push(Event::new("shutdown", json!({})));
        });
        ctx_bad.run().await.unwrap();
        assert!(err_bad.lock().unwrap().is_some());
    }
}
