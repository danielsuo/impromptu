//! Standalone non-native `impromptu-tape` plugin runtime over `core::plugin` NDJSON.

use crate::friction::{
    FrictionDiagnosisInput, FrictionDiagnosisReport, METHOD_TAPE_DIAGNOSE_FRICTION,
};
use crate::lightbulb::{
    Lightbulb, LightbulbSignals, EVENT_TURN_ERROR, LIGHTBULB_EVENTS, LIGHTBULB_NAME,
    STATE_LIGHTBULB_SIGNALS,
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
        MethodSpec::rpc::<FrictionDiagnosisInput, FrictionDiagnosisReport>(
            METHOD_TAPE_DIAGNOSE_FRICTION,
        ),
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

    fn resolve_target(
        &self,
        agent_id: &str,
    ) -> Result<(Option<TapeTargetSpec>, Option<BranchResume>), String> {
        if self.disabled {
            return Ok((None, None));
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
            return Ok((
                Some(TapeTargetSpec {
                    path: p.clone(),
                    is_append: self.append,
                    parent_tape: self.parent_tape.clone(),
                    parent_node_id: self.parent_node_id.clone(),
                    restore_on_turn_start: self.restore_on_turn_start,
                    branch_summary,
                }),
                None,
            ));
        }
        let Some(dir) = &self.state_dir else {
            return Ok((None, None));
        };
        let bm = crate::BranchMode::resolve_with_summary(
            dir,
            self.resume.as_deref(),
            self.fork.as_deref(),
            self.branch_summary,
        )?;
        let session = self.session.as_deref().or_else(|| non_empty(agent_id)).unwrap_or("agent");
        let target = bm.prepare_tape_target(dir, session)?;
        let resolved_branch = match bm {
            crate::BranchMode::Fresh => {
                if self.prune {
                    // Run retention pruning off the `plugin/hello` critical path so scanning a
                    // large cold `blobs/` directory never blocks a tokio worker or trips
                    // `handshake_timeout_ms`.
                    let prune_dir = dir.clone();
                    let prune_cfg = self.cfg_path.clone();
                    spawn_startup_prune_with(dir, move || {
                        crate::prune_tapes_on_startup("tape", &prune_dir, prune_cfg.as_deref());
                    });
                }
                None
            }
            crate::BranchMode::Resume(br) | crate::BranchMode::Fork(br) => Some(br),
        };
        Ok((Some(target), resolved_branch))
    }
}

fn startup_prune_in_flight() -> &'static Mutex<BTreeSet<PathBuf>> {
    static IN_FLIGHT: OnceLock<Mutex<BTreeSet<PathBuf>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn spawn_startup_prune_with<F>(state_dir: &Path, work: F) -> bool
where
    F: FnOnce() + Send + 'static,
{
    let key = state_dir.to_path_buf();
    if !impromptu_core::lock_or_recover(startup_prune_in_flight()).insert(key.clone()) {
        return false;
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
        Ok(_) => true,
        Err(e) => {
            eprintln!("[tape] failed to spawn startup prune thread: {e}");
            false
        }
    }
}

pub struct TapePluginRuntime {
    pub(crate) recorder: Option<TapeRecorder>,
    pub(crate) tape_path: Option<PathBuf>,
    pub(crate) trajectory: Option<TrajectoryRecorder>,
    pub(crate) pending_trajectory: Option<(PathBuf, String)>,
    pub(crate) pending_restore_messages: Option<Vec<Message>>,
    pub(crate) pending_branch_meta: Option<crate::TapeBranchMeta>,
    pub(crate) branch_summary: Option<TapeBranchSummary>,
    pub(crate) init_error: Option<String>,
    pub(crate) stop: CancellationToken,
    pub(crate) state_cache: State,
    pub(crate) tape_enabled: bool,
    pub(crate) lightbulb: Lightbulb,
    pub(crate) lightbulb_signals: LightbulbSignals,
    pub(crate) store_path: Option<PathBuf>,
    pub(crate) attached_store: Option<Store>,
    pub(crate) agent_id: String,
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
        let (target, resolved_branch) = match cfg.resolve_target(hello_agent_id) {
            Ok(pair) => pair,
            Err(e) => {
                init_error = Some(e);
                (None, None)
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
        // `retry_sqlite_busy`) off the synchronous `plugin/hello` path onto the first trajectory
        // event via `spawn_blocking`, so a contended `traces.db` cannot trip `handshake_timeout_ms`.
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
        let agent_id = explicit_principal.unwrap_or_else(|| "agent".to_string());
        Self {
            recorder,
            tape_path,
            trajectory: None,
            pending_trajectory,
            pending_restore_messages,
            pending_branch_meta: None,
            branch_summary,
            init_error,
            stop,
            state_cache: State::default(),
            tape_enabled,
            lightbulb,
            lightbulb_signals: LightbulbSignals::default(),
            store_path,
            attached_store: None,
            agent_id,
        }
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
        self.state_cache = res.state.clone();
        if let Some(ref bm) = rewound {
            if let Ok(mv) = serde_json::to_value(bm) {
                self.state_cache.plugin_state.insert(crate::TAPE_STATE_KEY.into(), mv);
            }
        }
        self.pending_restore_messages = None;
        self.pending_branch_meta = rewound;
        Ok(())
    }

    async fn ensure_trajectory(&mut self) {
        if self.trajectory.is_some() {
            return;
        }
        let Some((sp, id)) = self.pending_trajectory.take() else {
            return;
        };
        let db_path = traces_db_path_for_store(&sp);
        match tokio::task::spawn_blocking(move || TraceDb::open(db_path)).await {
            Ok(Ok(db)) => {
                self.trajectory = Some(TrajectoryRecorder::new(db, id, self.stop.clone()));
            }
            Ok(Err(e)) => eprintln!("[tape] traces.db {}: {e}", sp.display()),
            Err(e) => eprintln!("[tape] traces.db {}: {e}", sp.display()),
        }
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
            self.lightbulb = self.lightbulb.clone().with_store(store);
        }
    }

    fn parse_event_state(&mut self, kind: &str, raw_state: Option<Value>) -> Result<State, RpcError> {
        let Some(v) = raw_state.filter(|v| !v.is_null()) else {
            return Ok(State::default());
        };
        let parsed = serde_json::from_value::<State>(v.clone()).map_err(|e| {
            RpcError::new(RpcErrorCode::InvalidParams, format!("invalid state payload on '{kind}': {e}"))
        })?;
        let Some(delta) = v.get("__delta") else {
            return Ok(parsed);
        };
        if delta.get("reset").and_then(|x| x.as_bool()) == Some(true) {
            self.state_cache.messages = parsed.messages.clone();
        } else if !parsed.messages.is_empty() {
            Arc::make_mut(&mut self.state_cache.messages).extend(parsed.messages.iter().cloned());
        }
        if v.get("system_prompt").is_some() {
            self.state_cache.system_prompt = parsed.system_prompt.clone();
        }
        self.state_cache.turns = parsed.turns;
        self.state_cache.shutting_down = parsed.shutting_down;
        for (k, val) in parsed.plugin_state {
            self.state_cache.plugin_state.insert(k, val);
        }
        Ok(self.state_cache.clone())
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
            if let Ok(parsed_sig) = serde_json::from_value::<LightbulbSignals>(sv.clone()) {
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
        let eval = self
            .lightbulb
            .evaluate_event(kind, turn, payload, self.lightbulb_signals.clone(), dry_run, agent_id)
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
        if let Some(rec) = &mut self.recorder {
            match kind {
                EVENT_APP_START => {
                    let rid = payload["runtime_id"].as_u64().unwrap_or(0);
                    let bt =
                        serde_json::from_value(payload["base_tools"].clone()).unwrap_or_default();
                    rec.on_app_start(rid, state, bt, Vec::new(), None, None);
                }
                EVENT_APP_SHUTDOWN => rec.on_app_shutdown(payload["runtime_id"].as_u64().unwrap_or(0)),
                k if k == EVENT_TURN_DONE || k.starts_with(EVENT_TRACE_PREFIX) => {
                    rec.on_event(k, payload.clone(), state);
                }
                _ => {}
            }
        }
        if kind == EVENT_APP_SHUTDOWN
            || (kind == EVENT_TURN_DONE
                && payload["status"] == "preempted"
                && payload["force_stop"].as_bool() == Some(true))
        {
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
        if TAPE_TRAJECTORY_EVENTS.contains(&kind) {
            self.ensure_trajectory().await;
        }
        if let Some(traj) = &self.trajectory {
            if TAPE_TRAJECTORY_EVENTS.contains(&kind) {
                traj.handle(kind, turn, payload, state).await;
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
        let (lb_state_patch, lb_emit) =
            self.eval_lightbulb_event(kind, turn, &payload, &state, is_rpc).await;
        self.record_tape_event(kind, turn, payload, &state).await;
        if !is_rpc {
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
        Ok(EventHandleResult { patch, state_patch: lb_state_patch, emit: lb_emit, ..Default::default() })
    }

    pub(crate) async fn shutdown(&mut self) {
        if let Some(traj) = &self.trajectory {
            traj.flush_all().await;
        }
        if let Some(rec) = &mut self.recorder {
            let _ = rec.flush();
        }
        self.stop.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::spawn_startup_prune_with;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn spawn_startup_prune_is_nonblocking_and_deduplicates_per_state_dir() {
        let dir_a = PathBuf::from("/tmp/impromptu-tape-prune-test-a");
        let dir_b = PathBuf::from("/tmp/impromptu-tape-prune-test-b");
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let t0 = Instant::now();
        assert!(spawn_startup_prune_with(&dir_a, move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            let _ = done_tx.send(());
        }));
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "startup prune must return without waiting for work"
        );
        started_rx.recv_timeout(Duration::from_secs(2)).expect("worker started");

        // Concurrent prune for the same state_dir is skipped while in flight.
        assert!(!spawn_startup_prune_with(&dir_a, || panic!("duplicate prune should not run")));

        // Distinct state_dir runs concurrently without blocking.
        let (b_tx, b_rx) = mpsc::channel();
        assert!(spawn_startup_prune_with(&dir_b, move || {
            let _ = b_tx.send(());
        }));
        b_rx.recv_timeout(Duration::from_secs(2)).expect("distinct dir ran");

        // Once the first prune finishes, the same state_dir can be pruned again.
        release_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(2)).expect("first prune finished");
        let deadline = Instant::now() + Duration::from_secs(2);
        let (again_tx, again_rx) = mpsc::channel();
        let mut scheduled = false;
        while Instant::now() < deadline {
            let tx = again_tx.clone();
            if spawn_startup_prune_with(&dir_a, move || {
                let _ = tx.send(());
            }) {
                scheduled = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(scheduled, "in-flight guard should clear after completion");
        again_rx.recv_timeout(Duration::from_secs(2)).expect("second prune finished");
    }
}
