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
    non_empty, read_compact_tape_log, summarize_abandoned_branch, BranchResume, Subscription,
    TapeBranchSummary, TapeRecorder, TapeRewindResult, TapeTargetSpec,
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
            eprintln!("[tape] traces.db {}: {e}", store_path.display());
            None
        }
        Err(e) => {
            eprintln!("[tape] traces.db {}: {e}", store_path.display());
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
        let mut init_error = None;
        let ResolvedTarget { target, branch: resolved_branch, pending_prune: pending_startup_prune } =
            match cfg.resolve_target(hello_agent_id) {
                Ok(resolved) => resolved,
                Err(e) => {
                    init_error = Some(e);
                    ResolvedTarget::default()
                }
            };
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
                match res {
                    Ok(br) => {
                        let mut msgs = (*br.state.messages).clone();
                        if branch_summary.is_none() {
                            branch_summary = br.branch_summary;
                        }
                        if let Some(summary) = &branch_summary {
                            inject_branch_summary_message(&mut msgs, summary);
                        }
                        pending_restore_messages = Some(msgs);
                    }
                    Err(e) => {
                        init_error.get_or_insert(e);
                    }
                }
            }
        }
        let recorder = target.map(|spec| {
            TapeRecorder::new(spec, cfg.subscriptions.clone(), cfg.trace_id.clone(), cfg.model.clone())
        });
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

    async fn record_tape_event(&mut self, kind: &str, turn: u64, payload: Value, state: &State) {
        if !self.tape_enabled {
            return;
        }
        if kind.starts_with(EVENT_TRACE_PREFIX) {
            if let Some(rec) = &mut self.recorder {
                rec.on_event(kind, payload, state);
            }
            return;
        }
        let force_stop_preempted = kind == EVENT_TURN_DONE
            && payload["status"] == "preempted"
            && payload["force_stop"].as_bool() == Some(true);
        let traj_active = self.trajectory.is_some()
            || self.trajectory_init.is_some()
            || self.pending_trajectory.is_some();
        let mut payload_opt = Some(payload);
        if let Some(rec) = &mut self.recorder {
            match kind {
                EVENT_APP_START => {
                    if let Some(pl) = payload_opt.as_ref() {
                        let rid = pl["runtime_id"].as_u64().unwrap_or(0);
                        let bt = Vec::<Value>::deserialize(&pl["base_tools"]).unwrap_or_default();
                        rec.on_app_start(rid, state, bt, Vec::new(), None, None);
                    }
                }
                EVENT_APP_SHUTDOWN => {
                    let rid = payload_opt.as_ref().and_then(|p| p["runtime_id"].as_u64()).unwrap_or(0);
                    rec.on_app_shutdown(rid);
                }
                EVENT_TURN_DONE => {
                    let rec_pl = if traj_active {
                        payload_opt.clone().unwrap_or(Value::Null)
                    } else {
                        payload_opt.take().unwrap_or(Value::Null)
                    };
                    rec.on_event(kind, rec_pl, state);
                }
                _ => {}
            }
        }
        if kind == EVENT_APP_SHUTDOWN || force_stop_preempted {
            if let Some(ref st) = self.attached_store {
                st.cancel_reconnect();
            }
        }
        if kind == EVENT_TURN_DONE || kind == EVENT_APP_SHUTDOWN {
            if let Some(rec) = &mut self.recorder {
                if let Err(e) = rec.flush() {
                    self.init_error.get_or_insert(e);
                }
            }
        }
        if kind == EVENT_APP_START {
            // Keep `TraceDb::open` + `app.start` insert (and any WAL autocheckpoint or SQLite
            // `busy_timeout` wait) off the fatal blocking `app.start` RPC; subsequent trajectory
            // events and `tape/*` queries await `trajectory_init` to preserve ordering.
            if let Some(pl) = payload_opt {
                self.schedule_app_start_trajectory(turn, pl, state);
            }
            return;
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
        self.record_tape_event(kind, turn, payload, &state).await;
        if !is_rpc {
            if kind == EVENT_APP_START {
                self.schedule_startup_prune();
            }
            return Ok(EventHandleResult::default());
        }
        if let Some(err) = self
            .init_error
            .clone()
            .or_else(|| self.recorder.as_ref().and_then(TapeRecorder::error).map(str::to_owned))
        {
            return Err(RpcError::new(RpcErrorCode::InternalError, err));
        }
        let patch = self.compute_event_patch(kind, &state, state_meta);
        if kind == EVENT_APP_START {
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
    use super::{spawn_startup_prune_with, TapeEnvConfig, TapePluginRuntime, EVENT_APP_START};
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant, SystemTime};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "impromptu-tape-{label}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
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
}
