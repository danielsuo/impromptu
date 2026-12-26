//! Standing-role ephemeral KV-cache prefix fork (zero Store receipt/inflight nodes).
//!
//! When a standing trunk (`[swarm.pools.<role>]` with `lifecycle = "standing"` and `max_forks > 0`)
//! is mid-turn on thread A and a wake arrives on disjoint thread B, [`RoleForkCoordinator`] spawns
//! a one-shot ephemeral `proc://` fork (`--fork <TAPE@TURN_ID>`) sharing the trunk's byte-exact
//! `system + tools + turns[0..k]` [`ForkPrefixSnapshot`]. Failed forks and queued same-thread
//! follow-ups replay directly to the trunk via `wake.deliver`.

use crate::activity::{
    parse_user_input_json, resolve_thread_root_id, ActivityPhase, META_ACTIVE_NODE,
    META_ACTIVE_NODES, META_ACTIVE_PHASE, META_ACTIVE_SINCE_MS, META_ACTIVE_THREAD,
    META_ACTIVE_TURN, META_ACTIVE_TURN_STARTED_MS, META_ACTIVE_WAKE_SEQ,
};
use crate::actors::{
    actor_get, actor_patch_meta, is_ephemeral_actor, is_retired_actor, is_standing_lifecycle_tag,
    mark_actor_retired_as, strip_agent_prefix, Actor, META_LIFECYCLE, TAG_ACTOR, TAG_AGENT,
    TAG_EPHEMERAL, TAG_OFFLINE, TAG_PREFIX_MODEL, TAG_PREFIX_ROLE, TAG_RETIRED, TAG_USER_CREATED,
};
use crate::conversation::is_side_question_branch_id;
use crate::process::opt_trimmed as trimmed;
pub use crate::process::{
    ENV_FORK_OF, ENV_FORK_ORIGIN_THREAD, ENV_FORK_PREFIX_PATH, ENV_FORK_PRINCIPAL,
    ENV_FORK_READ_ONLY, ENV_FORK_TURN_ID,
};
use crate::role_pool::{parse_role_pools_from_root, RoleLifecycle, RolePoolConfig, MAX_ENV_PROMPT_BYTES};
use crate::spawn::{parse_emit_scheme, AgentSpawnArgs, ChildExitInfo, ChildSpec, SpawnHandle, PROC_SCHEME, STDIO_SCHEME};
use crate::attention_cap::EVENT_WAKE_DELIVER;
use crate::edges::is_urgent_event;
use crate::wake_router::{is_auto_audit_feedback, is_automated_feedback_label, WAKE_REASON_FEEDBACK_PROMOTED};
use crate::wake_router_mode::strip_prefix_ci;
use impromptu_core::config::{load_config_json, match_role_iter, state_dir, trace_id, write_file_atomic_mode};
use impromptu_core::{Context, Func, Input, Output, RefFut};
use impromptu_store::backend::{Caller, Node, StoreEvent};
use impromptu_store::watcher::truncate_preview_chars;
use impromptu_store::{Store, DEFAULT_STORE_ALIAS, STORE_PRINCIPAL};
use impromptu_turn::{
    ContextTurnExt, DoorClass, FuncToolExt, Message, OutputTurnExt, StatePatch, ToolAuthorizer,
    ToolCall, TurnDirective, TurnMutation, TurnState,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const TAG_PREFIX_FORK_OF: &str = "fork_of:";
pub const META_FORK_OF: &str = "fork_of";
pub const META_FORK_ORIGIN_THREAD: &str = "fork_origin_thread";
pub const META_FORK_ORIGIN_NODE: &str = "fork_origin_node";
pub const META_FORK_WAKE_SEQ: &str = "fork_wake_seq";
pub const META_FORK_READ_ONLY: &str = "fork_read_only";
pub const META_RECOVERED_WAKE_SEQ: &str = "recovered_wake_seq";
pub const META_FORKED_FROM_TURN_ID: &str = "forked_from_turn_id";
pub const META_LAST_COMMITTED_TURN_ID: &str = "last_committed_turn_id";
pub const META_LAST_COMMITTED_SESSION_ID: &str = "last_committed_session_id";
pub const META_LAST_COMMITTED_TAPE_PATH: &str = "last_committed_tape_path";
pub const META_LAST_COMMITTED_PREFIX_PATH: &str = "last_committed_prefix_path";
pub const META_SESSION_ID: &str = "session_id";
pub const META_LAST_TURN_STATUS: &str = "last_turn_status";
pub const ENV_SWARM_AGENT: &str = "SWARM_AGENT";
pub const FORK_WAKE_PREFIX: &str = "[prefix-fork]";
pub const SIDE_QUESTION_BOUNDARY_TAG: &str = "[side-question-boundary]";
pub const FORK_RECOVERY_SOURCE: &str = "fork_recovery";
pub const FORK_FOLLOWUP_SOURCE: &str = "fork_followup";
/// Sentinel `forked_from_turn_id` for a fresh Turn-1 fork (no `--fork` or fork turn/prefix env).
pub const FRESH_FORK_TURN_ID: &str = "fresh";
pub const FORK_PREFIX_SNAPSHOT_VERSION: u32 = 1;
pub const MAX_FORK_PREFIX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_FORK_PRINCIPAL_LEN: usize = 64;
pub const MAX_QUEUED_FOLLOWUPS: usize = 64;
const FORK_PREFIX_DIR: &str = "fork_prefixes";
const MAX_RETAINED_SNAPSHOTS: usize = 16;
const MAX_DECISION_CACHE: usize = 512;
const TAG_FLYWHEEL_SOURCE_REPLY: &str = "flywheel_source_reply";
const FEEDBACK_INGEST_PRINCIPAL: &str = "agent:feedback";
const COMPACTION_STATE_KEY: &str = "compaction";
const TAPE_STATE_KEY: &str = "tape";
const TAPE_SCAN_CHUNK_BYTES: usize = 64 * 1024;
const TAPE_SCAN_MAX_BYTES: u64 = 16 * 1024 * 1024;
const COMMITTED_META_KEYS: [&str; 4] = [
    META_LAST_COMMITTED_TURN_ID,
    META_LAST_COMMITTED_SESSION_ID,
    META_LAST_COMMITTED_TAPE_PATH,
    META_LAST_COMMITTED_PREFIX_PATH,
];

fn agent_principal(bare: &str) -> String { format!("agent:{}", strip_agent_prefix(bare).trim()) }

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct RoleForkPolicy {
    pub max_forks: usize,
    #[serde(skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub command: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub args: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")] pub env: BTreeMap<String, String>,
    pub supports_fork: bool,
}

impl RoleForkPolicy {
    pub fn with_max_forks(max_forks: usize) -> Self { Self { max_forks, ..Self::default() } }
}

impl From<&RolePoolConfig> for RoleForkPolicy {
    fn from(p: &RolePoolConfig) -> Self {
        Self {
            max_forks: p.max_forks, model: trimmed(p.model.as_deref()),
            command: (!p.command.is_empty()).then(|| p.command.clone()),
            args: p.args.clone(), env: p.env.clone(), supports_fork: p.supports_fork,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct RoleForkConfig { pub roles: BTreeMap<String, RoleForkPolicy> }

impl RoleForkConfig {
    pub fn with_role(mut self, role: impl AsRef<str>, policy: RoleForkPolicy) -> Self {
        let key = role.as_ref().trim().to_ascii_lowercase();
        if !key.is_empty() { self.roles.insert(key, policy); }
        self
    }
    pub fn policy_for_role(&self, role: Option<&str>) -> Option<&RoleForkPolicy> {
        let s = role.map(|r| r.trim().strip_prefix(TAG_PREFIX_ROLE).unwrap_or(r.trim()));
        match_role_iter(self.roles.iter(), s)
    }
    pub fn is_enabled_for_role(&self, role: Option<&str>) -> bool {
        self.policy_for_role(role).is_some_and(|p| p.max_forks > 0)
    }
    pub fn any_enabled(&self) -> bool { self.roles.values().any(|p| p.max_forks > 0) }
    pub fn from_config_path(path: Option<&Path>) -> Result<Self, String> {
        let Some(cp) = path.filter(|p| p.exists()) else { return Ok(Self::default()) };
        Self::from_root(&load_config_json(cp)?, cp)
    }
    pub fn from_config_value(root: &Value) -> Result<Self, String> { Self::from_root(root, Path::new("<config>")) }
    fn from_root(root: &Value, cp: &Path) -> Result<Self, String> {
        let roles = parse_role_pools_from_root(root, cp)?.into_iter()
            .filter(|(_, p)| p.lifecycle == RoleLifecycle::Standing)
            .map(|(k, p)| (k, RoleForkPolicy::from(&p))).collect();
        Ok(Self { roles })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForkSkipReason {
    RoleDisabled, TrunkIdle, NoCommittedTurn, ActiveThreadConflict,
    InternalWake, Urgent, NoOriginThread, MaxForksReached, UnsupportedRuntime, SpawnFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WakeForkDecision {
    DeliverToTrunk { reason: ForkSkipReason },
    Forked { fork_principal: String, forked_from_turn_id: String, origin_thread: String },
    QueuedOnFork { fork_principal: String, origin_thread: String },
    AlreadyConsumed,
}

impl WakeForkDecision {
    pub fn suppresses_trunk_delivery(&self) -> bool {
        matches!(self, Self::Forked { .. } | Self::QueuedOnFork { .. } | Self::AlreadyConsumed)
    }
}

#[derive(Clone, Debug, Default)]
pub struct PendingForkLaunch { pub extra_args: Vec<String>, pub env: BTreeMap<String, String> }

#[derive(Clone, Debug)]
pub struct ForkExitPlan {
    pub trunk_canonical: String, pub trunk_bare: String,
    pub completed_wake: Option<StoreEvent>,
    pub recovery_wake: Option<StoreEvent>, pub queued_followups: Vec<StoreEvent>,
}

pub(crate) type TrunkWakeAckFn = Arc<dyn Fn(u64) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum PersistedForkState {
    None,
    Consumed { needs_trunk_record: bool },
    LiveOwner { fork_principal: String, forked_from_turn_id: String, origin_thread: String },
    LiveThreadOwner { fork_principal: String, origin_thread: String },
    FailedOrphan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OrphanForkPoll {
    Running,
    Completed,
    NeedsReplay,
}

#[derive(Clone, Debug)]
struct ActiveFork {
    trunk_bare: String,
    origin_thread: String,
    forked_from_turn_id: String,
    wake: StoreEvent,
    queued_followups: Vec<StoreEvent>,
    spawning: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LocalTapeSession {
    session_id: Option<String>,
    tape_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VerifiedCheckpoint {
    turn_id: String,
    tape_path: String,
    session_id: Option<String>,
}

impl VerifiedCheckpoint {
    fn matches_local(&self, local: &LocalTapeSession) -> bool {
        local.session_id.as_deref().is_none_or(|s| self.session_id.as_deref() == Some(s))
            && local.tape_path.as_deref().is_none_or(|p| p == self.tape_path)
    }
}

#[derive(Default)]
struct ForkState {
    counter: u64,
    active: BTreeMap<String, ActiveFork>,
    pending_launches: BTreeMap<String, PendingForkLaunch>,
    /// Bounded FIFO cache of finalized routing decisions keyed by `(trunk_bare, wake_seq)` so the
    /// wrapped `StoreWatcher` and `ActorBridge` control loop agree on every `seq > 0`.
    decisions: BTreeMap<(String, u64), WakeForkDecision>,
    decision_order: VecDeque<(String, u64)>,
    local_threads: BTreeMap<String, BTreeSet<String>>,
    local_turn_epochs: BTreeMap<String, u64>,
    local_sessions: BTreeMap<String, LocalTapeSession>,
    hydrated: BTreeSet<String>,
    trunk_ackers: BTreeMap<String, TrunkWakeAckFn>,
    orphan_monitors: BTreeSet<(String, u64)>,
    /// Forks pruned from `active` after `Spawn` dropped them from `running` but before
    /// `finalize_fork_exit` runs, so completion/recovery and cursor ack are never dropped.
    awaiting_exit: BTreeMap<String, ActiveFork>,
    /// Seqs removed from `active` by `finalize_fork_exit` whose durable completion/recovery write
    /// has not yet completed via `ack_trunk_wake`.
    pending_exit_seqs: BTreeSet<(String, u64)>,
    /// Bounded set of fork-owned seqs durably settled via `ack_trunk_wake`.
    settled_seqs: BTreeSet<(String, u64)>,
}

impl ForkState {
    fn prune_exited_active(&mut self, running: &BTreeSet<String>) {
        let exited: Vec<String> = self
            .active
            .iter()
            .filter(|(fp, af)| {
                !af.spawning && af.queued_followups.is_empty() && !running.contains(*fp)
            })
            .map(|(fp, _)| fp.clone())
            .collect();
        for fp in exited {
            if let Some(af) = self.active.remove(&fp) {
                self.awaiting_exit.insert(fp, af);
                while self.awaiting_exit.len() > 64 {
                    self.awaiting_exit.pop_first();
                }
            }
        }
    }
    fn lookup_decision(&self, trunk_bare: &str, seq: u64) -> Option<WakeForkDecision> {
        if seq == 0 || trunk_bare.is_empty() {
            return None;
        }
        if let Some(cached) = self.decisions.get(&(trunk_bare.to_string(), seq)) {
            return Some(cached.clone());
        }
        // Keep wakes owned by a live (non-spawning) fork suppressed even after FIFO eviction;
        // in-flight spawns are omitted so callers wait on `route_lock` for the final outcome.
        for (fp, af) in &self.active {
            if af.trunk_bare != trunk_bare || af.spawning {
                continue;
            }
            if af.wake.seq == seq {
                return Some(WakeForkDecision::Forked {
                    fork_principal: fp.clone(),
                    forked_from_turn_id: af.forked_from_turn_id.clone(),
                    origin_thread: af.origin_thread.clone(),
                });
            }
            if af.queued_followups.iter().any(|fu| fu.seq == seq) {
                return Some(WakeForkDecision::QueuedOnFork {
                    fork_principal: fp.clone(),
                    origin_thread: af.origin_thread.clone(),
                });
            }
        }
        None
    }

    fn record_decision(&mut self, trunk_bare: &str, seq: u64, decision: WakeForkDecision) {
        if seq == 0 || trunk_bare.is_empty() {
            return;
        }
        let key = (trunk_bare.to_string(), seq);
        if self.decisions.insert(key.clone(), decision).is_none() {
            self.decision_order.push_back(key);
            while self.decision_order.len() > MAX_DECISION_CACHE {
                if let Some(old) = self.decision_order.pop_front() {
                    self.decisions.remove(&old);
                }
            }
        }
    }
}

/// Clears a reserved `spawning` slot if `route_wake` is cancelled while awaiting `tool_spawn`.
struct PendingSpawnGuard<'a> {
    state: &'a Arc<Mutex<ForkState>>,
    spawn: &'a SpawnHandle,
    fork_principal: String,
    armed: bool,
}

impl Drop for PendingSpawnGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let running = self.spawn.is_running(&self.fork_principal);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending_launches.remove(&self.fork_principal);
        if running {
            let launched = st.active.get_mut(&self.fork_principal).map(|af| {
                af.spawning = false;
                (
                    af.trunk_bare.clone(),
                    af.wake.seq,
                    WakeForkDecision::Forked {
                        fork_principal: self.fork_principal.clone(),
                        forked_from_turn_id: af.forked_from_turn_id.clone(),
                        origin_thread: af.origin_thread.clone(),
                    },
                )
            });
            if let Some((tb, seq, decision)) = launched {
                st.record_decision(&tb, seq, decision);
            }
        } else {
            st.active.remove(&self.fork_principal);
        }
    }
}

#[derive(Clone)]
pub struct RoleForkCoordinator {
    config: RoleForkConfig,
    config_error: Option<String>,
    state: Arc<Mutex<ForkState>>,
    /// Serializes `route_wake` and `claim_trunk_delivery` so concurrent callers agree on every
    /// `(trunk_bare, seq)`. Lock order: `ActorBridge::paging_lock` -> `route_lock` -> `state`.
    /// Never acquired from `SpawnExtension` hooks (`before_spawn`, `after_started`, `after_exit`).
    route_lock: Arc<tokio::sync::Mutex<()>>,
}

impl RoleForkCoordinator {
    pub fn new(config: RoleForkConfig) -> Self {
        Self {
            config,
            config_error: None,
            state: Arc::new(Mutex::new(ForkState::default())),
            route_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn from_config_path_deferred(path: Option<&Path>) -> Self {
        match RoleForkConfig::from_config_path(path) {
            Ok(cfg) => Self::new(cfg),
            Err(e) => Self { config_error: Some(e), ..Self::new(RoleForkConfig::default()) },
        }
    }

    pub fn config(&self) -> &RoleForkConfig { &self.config }
    pub fn check_config(&self) -> Result<(), String> { self.config_error.as_ref().map_or(Ok(()), |e| Err(e.clone())) }
    fn lock(&self) -> std::sync::MutexGuard<'_, ForkState> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }
    pub fn active_fork_count(&self, trunk: &str) -> usize {
        let tb = strip_agent_prefix(trunk).trim();
        self.lock().active.values().filter(|f| f.trunk_bare == tb).count()
    }
    pub fn is_tracked_fork(&self, p: &str) -> bool { self.lock().active.contains_key(strip_agent_prefix(p).trim()) }
    pub(crate) fn set_trunk_wake_acker(&self, trunk: &str, acker: TrunkWakeAckFn) {
        let tb = strip_agent_prefix(trunk).trim().to_string();
        if !tb.is_empty() {
            self.lock().trunk_ackers.insert(tb, acker);
        }
    }
    pub(crate) fn ack_trunk_wake(&self, trunk: &str, seq: u64) {
        if seq == 0 {
            return;
        }
        let tb = strip_agent_prefix(trunk).trim().to_string();
        let acker = {
            let mut st = self.lock();
            if !tb.is_empty() {
                let key = (tb.clone(), seq);
                st.pending_exit_seqs.remove(&key);
                st.settled_seqs.insert(key);
                while st.settled_seqs.len() > 256 {
                    st.settled_seqs.pop_first();
                }
            }
            st.trunk_ackers.get(&tb).cloned()
        };
        if let Some(f) = acker {
            f(seq);
        }
    }
    pub(crate) fn is_seq_settled(&self, trunk: &str, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        let tb = strip_agent_prefix(trunk).trim();
        self.lock().settled_seqs.contains(&(tb.to_string(), seq))
    }
    pub(crate) fn is_seq_in_flight(&self, trunk: &str, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        let tb = strip_agent_prefix(trunk).trim();
        let key = (tb.to_string(), seq);
        let st = self.lock();
        st.orphan_monitors.contains(&key)
            || st.pending_exit_seqs.contains(&key)
            || st.active.values().chain(st.awaiting_exit.values()).any(|af| {
                af.trunk_bare == tb
                    && (af.wake.seq == seq || af.queued_followups.iter().any(|fu| fu.seq == seq))
            })
    }
    pub(crate) fn claim_orphan_monitor(&self, trunk: &str, seq: u64) -> bool {
        let tb = strip_agent_prefix(trunk).trim().to_string();
        if tb.is_empty() || seq == 0 {
            return false;
        }
        let key = (tb, seq);
        let mut st = self.lock();
        !st.settled_seqs.contains(&key)
            && !st.pending_exit_seqs.contains(&key)
            && st.orphan_monitors.insert(key)
    }
    pub(crate) fn finish_orphan_monitor(&self, trunk: &str, seq: u64) {
        let tb = strip_agent_prefix(trunk).trim().to_string();
        if !tb.is_empty() && seq > 0 {
            self.lock().orphan_monitors.remove(&(tb, seq));
        }
    }
    pub fn take_pending_launch(&self, p: &str) -> Option<PendingForkLaunch> {
        self.lock().pending_launches.remove(strip_agent_prefix(p).trim())
    }
    pub fn claim_first_turn_hydration(&self, a: &str) -> bool {
        self.lock().hydrated.insert(strip_agent_prefix(a).trim().to_string())
    }
    pub fn set_local_active_threads(&self, actor: &str, threads: BTreeSet<String>) {
        let (k, mut st) = (strip_agent_prefix(actor).trim().to_string(), self.lock());
        if threads.is_empty() { st.local_threads.remove(&k); } else { st.local_threads.insert(k, threads); }
    }
    pub fn clear_local_active_threads(&self, actor: &str) {
        let k = strip_agent_prefix(actor).trim().to_string();
        let mut st = self.lock();
        st.local_threads.remove(&k);
        let epoch = st.local_turn_epochs.entry(k).or_insert(0);
        *epoch = epoch.wrapping_add(1);
    }
    pub(crate) fn add_local_active_threads(&self, actor: &str, threads: BTreeSet<String>) {
        if threads.is_empty() {
            return;
        }
        let k = strip_agent_prefix(actor).trim().to_string();
        self.lock().local_threads.entry(k).or_default().extend(threads);
    }
    pub(crate) fn local_turn_epoch(&self, actor: &str) -> u64 {
        let k = strip_agent_prefix(actor).trim();
        self.lock().local_turn_epochs.get(k).copied().unwrap_or(0)
    }
    pub(crate) fn add_local_active_threads_at(
        &self,
        actor: &str,
        epoch: u64,
        threads: BTreeSet<String>,
    ) {
        if threads.is_empty() {
            return;
        }
        let k = strip_agent_prefix(actor).trim().to_string();
        let mut st = self.lock();
        if st.local_turn_epochs.get(&k).copied().unwrap_or(0) == epoch {
            st.local_threads.entry(k).or_default().extend(threads);
        }
    }
    /// Returns an already-finalized decision for `(target, seq)` (`seq > 0`) without waiting on
    /// an in-flight spawn or mutating state.
    pub(crate) fn cached_decision(&self, target: &str, seq: u64) -> Option<WakeForkDecision> {
        let trunk_bare = strip_agent_prefix(target).trim();
        self.lock().lookup_decision(trunk_bare, seq)
    }
    /// Atomically pins `(target, seq)` (`seq > 0`) to trunk delivery when the watcher falls back
    /// to delivering directly, returning any earlier or in-flight finalized decision instead.
    pub(crate) async fn claim_trunk_delivery(
        &self,
        target: &str,
        seq: u64,
        reason: ForkSkipReason,
    ) -> WakeForkDecision {
        let fallback = WakeForkDecision::DeliverToTrunk { reason };
        let trunk_bare = strip_agent_prefix(target).trim();
        if !self.config.any_enabled() || trunk_bare.is_empty() || seq == 0 {
            return fallback;
        }
        let _route_guard = self.route_lock.lock().await;
        let mut st = self.lock();
        if let Some(existing) = st.lookup_decision(trunk_bare, seq) {
            return existing;
        }
        st.record_decision(trunk_bare, seq, fallback.clone());
        fallback
    }
    pub(crate) fn set_local_session(
        &self, actor: &str, session_id: Option<&str>, tape_path: Option<&str>,
    ) {
        let k = strip_agent_prefix(actor).trim().to_string();
        let (session_id, tape_path) = (trimmed(session_id), trimmed(tape_path));
        let mut st = self.lock();
        if session_id.is_some() || tape_path.is_some() {
            st.local_sessions.insert(k, LocalTapeSession { session_id, tape_path });
        } else {
            st.local_sessions.remove(&k);
        }
    }

    pub async fn route_wake(
        &self, store: &Store, spawn: &SpawnHandle, target: &str,
        ev: &StoreEvent, mid_turn_hint: Option<bool>, now_ms: i64,
    ) -> Result<WakeForkDecision, String> {
        let trunk_bare = strip_agent_prefix(target).trim().to_string();
        if !self.config.any_enabled() || trunk_bare.is_empty() {
            return Ok(WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::RoleDisabled });
        }
        let _route_guard = self.route_lock.lock().await;
        if let Some(cached) = self.lock().lookup_decision(&trunk_bare, ev.seq) {
            return Ok(cached);
        }
        let decision = self
            .route_wake_locked(store, spawn, &trunk_bare, ev, mid_turn_hint, now_ms)
            .await?;
        self.lock().record_decision(&trunk_bare, ev.seq, decision.clone());
        Ok(decision)
    }

    async fn route_wake_locked(
        &self, store: &Store, spawn: &SpawnHandle, trunk_bare: &str,
        ev: &StoreEvent, mid_turn_hint: Option<bool>, now_ms: i64,
    ) -> Result<WakeForkDecision, String> {
        let skip = |reason| Ok(WakeForkDecision::DeliverToTrunk { reason });
        let src = ev.payload.get("source").and_then(Value::as_str);
        let is_recovery_src = src == Some(FORK_RECOVERY_SOURCE);
        let is_followup_src = src == Some(FORK_FOLLOWUP_SOURCE);
        let recovered_seq = ev
            .payload
            .get(META_RECOVERED_WAKE_SEQ)
            .and_then(Value::as_u64)
            .filter(|&s| s > 0);
        let urgent = is_urgent_wake_event(ev);
        let local_sess = self.lock().local_sessions.get(trunk_bare).cloned();
        let (st_c, tb_c, pl_c, ev_actor, cfg_c, wake_seq) = (
            store.clone(), trunk_bare.to_string(), ev.payload.clone(), ev.actor.clone(),
            self.config.clone(), ev.seq,
        );
        let (trunk, origin, fallback_thread, persisted, meta_threads, verified, is_side_question) = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let Some(t) = actor_get(&st_c, &tb_c)? else {
                return Ok((None, Err(ForkSkipReason::RoleDisabled), None, PersistedForkState::None, BTreeSet::new(), None, false));
            };
            if (wake_seq > 0 && crate::activity::actor_fork_consumed_contains(&t, wake_seq))
                || recovered_seq.is_some_and(|rs| crate::activity::actor_fork_consumed_contains(&t, rs))
            {
                return Ok((
                    Some(t),
                    Err(ForkSkipReason::InternalWake),
                    None,
                    PersistedForkState::Consumed { needs_trunk_record: false },
                    BTreeSet::new(),
                    None,
                    false,
                ));
            }
            if is_recovery_src || urgent {
                return Ok((Some(t), Err(ForkSkipReason::InternalWake), None, PersistedForkState::None, BTreeSet::new(), None, false));
            }
            let followup_sq = is_followup_src
                && resolve_single_payload_thread(&st_c, &pl_c)
                    .is_some_and(|th| is_side_question_branch_id(&st_c, &th));
            if is_followup_src && !followup_sq {
                return Ok((Some(t), Err(ForkSkipReason::InternalWake), None, PersistedForkState::None, BTreeSet::new(), None, false));
            }
            let orig = if followup_sq {
                let mut stripped = pl_c.clone();
                if let Some(obj) = stripped.as_object_mut() {
                    obj.remove("source");
                }
                let actor_bare = strip_agent_prefix(&ev_actor).trim();
                let trusted_replay_actor = ev_actor == STORE_PRINCIPAL
                    || actor_bare == tb_c
                    || actor_get(&st_c, actor_bare)
                        .ok()
                        .flatten()
                        .and_then(|a| fork_parent_of_actor(&a))
                        .is_some_and(|p| strip_agent_prefix(&p).trim() == tb_c);
                let eff_actor = if trusted_replay_actor { STORE_PRINCIPAL } else { ev_actor.as_str() };
                extract_wake_origin(&st_c, &stripped, eff_actor)
            } else {
                extract_wake_origin(&st_c, &pl_c, &ev_actor)
            };
            let is_sq = orig
                .as_ref()
                .is_ok_and(|(th, _)| is_side_question_branch_id(&st_c, th));
            let fb_thread = match &orig {
                Ok((th, _)) => Some(th.clone()),
                Err(_) if is_flywheel_source_reply_wake(&st_c, &pl_c) => {
                    resolve_single_payload_thread(&st_c, &pl_c)
                }
                Err(_) => None,
            };
            let pstate = inspect_persisted_fork_state(
                &st_c,
                &tb_c,
                wake_seq,
                fb_thread.as_deref(),
                now_ms,
            );
            if matches!(pstate, PersistedForkState::Consumed { needs_trunk_record: true }) {
                let _ = crate::activity::record_fork_consumed_wake(&st_c, &tb_c, wake_seq, &pl_c);
            }
            let mth = actor_active_threads(&st_c, &t);
            let eligible = matches!(pstate, PersistedForkState::None)
                && orig.is_ok()
                && !t.offline
                && !is_retired_actor(&t)
                && !is_ephemeral_actor(&t)
                && !is_fork_actor(&t)
                && cfg_c.is_enabled_for_role(resolve_actor_role(&t).as_deref());
            let ckpt = eligible
                .then(|| verify_committed_checkpoint(&t, local_sess.as_ref()))
                .flatten();
            Ok((Some(t), orig, fb_thread, pstate, mth, ckpt, is_sq))
        }).await.map_err(|e| e.to_string())??;
        let Some(trunk) = trunk else { return skip(ForkSkipReason::RoleDisabled) };
        match persisted {
            PersistedForkState::Consumed { .. } => return Ok(WakeForkDecision::AlreadyConsumed),
            PersistedForkState::LiveOwner { fork_principal, forked_from_turn_id, origin_thread } => {
                return Ok(WakeForkDecision::Forked { fork_principal, forked_from_turn_id, origin_thread });
            }
            _ => {}
        }
        if is_recovery_src || (is_followup_src && !is_side_question) {
            return skip(ForkSkipReason::InternalWake);
        }
        if urgent {
            return skip(ForkSkipReason::Urgent);
        }
        if trunk.offline || is_retired_actor(&trunk) || is_ephemeral_actor(&trunk) || is_fork_actor(&trunk) {
            return skip(ForkSkipReason::RoleDisabled);
        }
        let role = resolve_actor_role(&trunk);
        let Some(policy) = self.config.policy_for_role(role.as_deref()).filter(|p| p.max_forks > 0) else {
            return skip(ForkSkipReason::RoleDisabled);
        };
        let running: BTreeSet<String> = spawn.list(None, false).into_iter().filter(|i| i.running).map(|i| i.principal).collect();
        if let Some(ref ct) = fallback_thread {
            let mut st = self.lock();
            st.prune_exited_active(&running);
            if let Some((fp, af)) = st.active.iter_mut().find(|(_, f)| f.trunk_bare == trunk_bare && &f.origin_thread == ct) {
                if af.queued_followups.len() >= MAX_QUEUED_FOLLOWUPS {
                    return skip(ForkSkipReason::MaxForksReached);
                }
                af.queued_followups.push(ev.clone());
                return Ok(WakeForkDecision::QueuedOnFork {
                    fork_principal: fp.clone(),
                    origin_thread: ct.clone(),
                });
            }
        }
        match persisted {
            PersistedForkState::LiveThreadOwner { fork_principal, origin_thread } => {
                return Ok(WakeForkDecision::QueuedOnFork { fork_principal, origin_thread });
            }
            PersistedForkState::FailedOrphan => return skip(ForkSkipReason::SpawnFailed),
            _ => {}
        }
        let (origin_thread, origin_node) = match origin { Ok(v) => v, Err(r) => return skip(r) };
        let cfg = spawn.config();
        let has_imp = cfg.can_spawn() && !cfg.imp_binary.as_os_str().is_empty();
        let (fork_principal, turn_id, args) = {
            let mut st = self.lock();
            st.prune_exited_active(&running);
            if let Some((fp, af)) = st.active.iter_mut().find(|(_, f)| f.trunk_bare == trunk_bare && f.origin_thread == origin_thread) {
                if af.queued_followups.len() >= MAX_QUEUED_FOLLOWUPS { return skip(ForkSkipReason::MaxForksReached); }
                af.queued_followups.push(ev.clone());
                return Ok(WakeForkDecision::QueuedOnFork { fork_principal: fp.clone(), origin_thread });
            }
            let local_th = st.local_threads.get(trunk_bare);
            let trunk_busy = mid_turn_hint.unwrap_or(false) || local_th.is_some_and(|s| !s.is_empty()) || actor_meta_in_turn(&trunk);
            if !(is_side_question || trunk_busy) {
                return skip(ForkSkipReason::TrunkIdle);
            }
            if meta_threads.contains(&origin_thread) || local_th.is_some_and(|s| s.contains(&origin_thread)) {
                return skip(ForkSkipReason::ActiveThreadConflict);
            }
            if st.active.values().filter(|f| f.trunk_bare == trunk_bare).count() >= policy.max_forks {
                return skip(ForkSkipReason::MaxForksReached);
            }
            let ckpt = verified.filter(|c| st.local_sessions.get(trunk_bare).is_none_or(|ls| c.matches_local(ls)));
            let (fork_turn_id, fork_tape_path) = match ckpt {
                Some(c) => (c.turn_id, Some(c.tape_path)),
                None => {
                    // Fail closed on any set-but-unverified checkpoint and on idle/side-question wakes.
                    if let Some(raw_tid) = trimmed(trunk.meta.get(META_LAST_COMMITTED_TURN_ID).and_then(Value::as_str)) {
                        eprintln!("[role_fork] skipping fork for '{trunk_bare}': checkpoint '{raw_tid}' is unverified or stale for active session/tape");
                        return skip(ForkSkipReason::NoCommittedTurn);
                    }
                    if !trunk_busy || is_side_question { return skip(ForkSkipReason::NoCommittedTurn); }
                    (FRESH_FORK_TURN_ID.to_string(), None)
                }
            };
            let Ok(custom_cmd) = resolve_fork_command(policy, &trunk, cfg.can_spawn(), has_imp) else {
                return skip(ForkSkipReason::UnsupportedRuntime);
            };
            st.counter = st.counter.wrapping_add(1);
            let fp = next_fork_principal(trunk_bare, st.counter);
            let (args, pending) = build_fork_spawn_args(
                policy, &trunk, (&fp, &fork_turn_id, fork_tape_path.as_deref()),
                custom_cmd.as_deref(), (&origin_thread, origin_node.as_deref(), is_side_question), ev, now_ms,
            );
            st.pending_launches.insert(fp.clone(), pending);
            st.active.insert(fp.clone(), ActiveFork {
                trunk_bare: trunk_bare.to_string(),
                origin_thread: origin_thread.clone(),
                forked_from_turn_id: fork_turn_id.clone(),
                wake: ev.clone(),
                queued_followups: Vec::new(),
                spawning: true,
            });
            (fp, fork_turn_id, args)
        };
        let mut spawn_guard = PendingSpawnGuard {
            state: &self.state,
            spawn,
            fork_principal: fork_principal.clone(),
            armed: true,
        };
        let spawn_res = spawn.tool_spawn(args).await;
        spawn_guard.armed = false;
        if let Err(err) = spawn_res {
            let orphans = {
                let mut st = self.lock();
                st.pending_launches.remove(&fork_principal);
                st.active.remove(&fork_principal).map(|af| af.queued_followups).unwrap_or_default()
            };
            if !orphans.is_empty() {
                let (st_f, fp, tb, tc, rf) = (
                    store.clone(),
                    fork_principal.clone(),
                    trunk_bare.to_string(),
                    agent_principal(trunk_bare),
                    self.clone(),
                );
                let _ = tokio::task::spawn_blocking(move || for mut fu in orphans {
                    let orig_seq = fu.seq;
                    if let Some(o) = fu.payload.as_object_mut() {
                        o.extend([("source".into(), json!(FORK_FOLLOWUP_SOURCE)), ("target".into(), json!(tc))]);
                        if orig_seq > 0 {
                            o.insert(META_RECOVERED_WAKE_SEQ.into(), json!(orig_seq));
                        }
                    }
                    match emit_durable_trunk_wake(&st_f, Some(&fp), &tb, &tc, fu.payload) {
                        Ok(_) => rf.ack_trunk_wake(&tc, orig_seq),
                        Err(e) => eprintln!("[role_fork] failed to replay orphaned follow-up for '{tc}': {e}"),
                    }
                }).await;
            }
            eprintln!("[role_fork] fork spawn '{fork_principal}' failed, delivering to trunk: {err}");
            return skip(ForkSkipReason::SpawnFailed);
        }
        if let Some(af) = self.lock().active.get_mut(&fork_principal) { af.spawning = false; }
        Ok(WakeForkDecision::Forked { fork_principal, forked_from_turn_id: turn_id, origin_thread })
    }

    pub fn finalize_fork_exit(&self, info: &ChildExitInfo, actor: Option<&Actor>) -> Option<ForkExitPlan> {
        let bare = strip_agent_prefix(&info.spec.principal).trim();
        let mut st = self.lock();
        st.pending_launches.remove(bare);
        st.hydrated.remove(bare);
        st.local_threads.remove(bare);
        st.local_turn_epochs.remove(bare);
        st.local_sessions.remove(bare);
        let af = st.active.remove(bare).or_else(|| st.awaiting_exit.remove(bare))?;
        if af.wake.seq > 0 {
            st.pending_exit_seqs.insert((af.trunk_bare.clone(), af.wake.seq));
        }
        for fu in &af.queued_followups {
            if fu.seq > 0 {
                st.pending_exit_seqs.insert((af.trunk_bare.clone(), fu.seq));
            }
        }
        let turn_failed = actor.and_then(|a| a.meta.get(META_LAST_TURN_STATUS)).and_then(Value::as_str)
            .is_some_and(|s| matches!(s, "error" | "failed" | "aborted" | "cancelled" | "preempted"));
        let failed = !info.clean || info.exit_code.is_some_and(|c| c != 0)
            || info.stopped_by_parent || turn_failed;
        let completed_wake = (!failed && af.wake.seq > 0).then(|| af.wake.clone());
        let recovery_wake = failed.then_some(af.wake);
        (completed_wake.is_some() || recovery_wake.is_some() || !af.queued_followups.is_empty())
            .then(|| ForkExitPlan {
                trunk_canonical: agent_principal(&af.trunk_bare),
                trunk_bare: af.trunk_bare,
                completed_wake,
                recovery_wake,
                queued_followups: af.queued_followups,
            })
    }
}

fn fork_owned_wake_seq(actor: &Actor) -> Option<u64> {
    actor
        .meta
        .get(META_FORK_WAKE_SEQ)
        .or_else(|| actor.meta.get(META_ACTIVE_WAKE_SEQ))
        .and_then(Value::as_u64)
        .filter(|&s| s > 0)
}

fn is_persisted_fork_live(actor: &Actor, now_ms: i64) -> bool {
    if actor.offline || is_retired_actor(actor) {
        return false;
    }
    if let Some(pid) = actor
        .meta
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0)
    {
        return crate::role_pool::is_live_non_zombie_pid(pid);
    }
    let (online, _, _) =
        crate::actors::eval_actor_liveness(actor, crate::edges::DEFAULT_STALE_AFTER_SECS, now_ms);
    online
}

fn is_persisted_fork_completed(actor: &Actor) -> bool {
    actor.meta.get(META_LAST_TURN_STATUS).and_then(Value::as_str) == Some("completed")
}

fn inspect_persisted_fork_state(
    store: &Store,
    trunk_bare: &str,
    wake_seq: u64,
    origin_thread: Option<&str>,
    now_ms: i64,
) -> PersistedForkState {
    let query = impromptu_store::NodeQuery {
        tags: vec![TAG_ACTOR.into(), fork_of_tag(trunk_bare)],
        ..Default::default()
    };
    let Ok(nodes) = store.node_query(query) else {
        return PersistedForkState::None;
    };
    let forks: Vec<Actor> = nodes.into_iter().filter(|n| !n.deleted).map(|n| Actor::from_node(&n, None)).collect();
    if wake_seq > 0 {
        let mut saw_failed = false;
        for f in &forks {
            if fork_owned_wake_seq(f) != Some(wake_seq) {
                continue;
            }
            if is_persisted_fork_completed(f) {
                return PersistedForkState::Consumed { needs_trunk_record: true };
            }
            if is_persisted_fork_live(f, now_ms) {
                let ot = trimmed(f.meta.get(META_FORK_ORIGIN_THREAD).and_then(Value::as_str))
                    .or_else(|| origin_thread.map(str::to_string))
                    .unwrap_or_default();
                let turn_id = trimmed(f.meta.get(META_FORKED_FROM_TURN_ID).and_then(Value::as_str))
                    .unwrap_or_default();
                return PersistedForkState::LiveOwner {
                    fork_principal: f.short_id().to_string(),
                    forked_from_turn_id: turn_id,
                    origin_thread: ot,
                };
            }
            saw_failed = true;
        }
        if saw_failed {
            return PersistedForkState::FailedOrphan;
        }
    }
    if let Some(ot) = origin_thread.filter(|s| !s.is_empty()) {
        for f in &forks {
            let f_thread = trimmed(f.meta.get(META_FORK_ORIGIN_THREAD).and_then(Value::as_str))
                .map(|raw| thread_root(store, &raw));
            if f_thread.as_deref() == Some(ot) && is_persisted_fork_live(f, now_ms) {
                return PersistedForkState::LiveThreadOwner {
                    fork_principal: f.short_id().to_string(),
                    origin_thread: ot.to_string(),
                };
            }
        }
    }
    PersistedForkState::None
}

pub(crate) fn poll_orphaned_fork(
    store: &Store,
    fork_principal: &str,
    wake_seq: u64,
    is_followup: bool,
    now_ms: i64,
) -> OrphanForkPoll {
    let Ok(Some(fork)) = actor_get(store, fork_principal) else {
        return OrphanForkPoll::NeedsReplay;
    };
    if !is_followup && fork_owned_wake_seq(&fork) == Some(wake_seq) && is_persisted_fork_completed(&fork) {
        return OrphanForkPoll::Completed;
    }
    if is_persisted_fork_live(&fork, now_ms) {
        OrphanForkPoll::Running
    } else {
        OrphanForkPoll::NeedsReplay
    }
}

fn is_flywheel_source_reply_wake(store: &Store, payload: &Value) -> bool {
    let item_is_fw = |v: &Value| {
        let node = trimmed(v.get("node_id").and_then(Value::as_str))
            .and_then(|id| store.node_get(&id).ok().flatten());
        is_flywheel_source_reply_item(v, node.as_ref())
    };
    if item_is_fw(payload) {
        return true;
    }
    payload
        .get("items")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .is_some_and(|items| {
            let mut saw = false;
            items.iter().filter(|i| !is_audit_item(i)).all(|it| {
                saw = true;
                item_is_fw(it)
            }) && saw
        })
}

fn resolve_single_payload_thread(store: &Store, payload: &Value) -> Option<String> {
    if let Some(items) = payload.get("items").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        let mut threads = BTreeSet::new();
        for it in items {
            if let Some((tid, _)) = item_thread(store, it) {
                threads.insert(tid);
            }
        }
        return (threads.len() == 1).then(|| threads.into_iter().next().unwrap_or_default());
    }
    item_thread(store, payload).map(|(tid, _)| tid)
}

/// Returns `true` when `ev` carries an urgent/interrupt signal on either the top-level payload or
/// any coalesced `items[*]` entry.
pub(crate) fn is_urgent_wake_event(ev: &StoreEvent) -> bool {
    is_urgent_event(ev)
        || ev
            .payload
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|it| {
                crate::edges::SWARM_URGENT_FIELDS
                    .iter()
                    .any(|f| it.get(*f).and_then(Value::as_bool) == Some(true))
            })
}

/// Returns `true` when a `wake.deliver` event represents a genuine human/external message or
/// feedback wake (including a `fork_recovery` / `fork_followup` replay of one), excluding
/// internal/background wakes and automated `[flywheel]` source-reply echoes.
pub(crate) fn is_prioritized_human_wake(store: &Store, ev: &StoreEvent) -> bool {
    if ev.kind != EVENT_WAKE_DELIVER {
        return false;
    }
    let mut owned;
    let payload = if matches!(
        ev.payload.get("source").and_then(Value::as_str),
        Some(FORK_RECOVERY_SOURCE | FORK_FOLLOWUP_SOURCE)
    ) {
        owned = ev.payload.clone();
        if let Some(obj) = owned.as_object_mut() {
            obj.remove("source");
        }
        &owned
    } else {
        &ev.payload
    };
    let wake_actor = trimmed(payload.get("actor").and_then(Value::as_str))
        .filter(|_| !ev.actor.is_empty() && matches!(
            ev.payload.get("source").and_then(Value::as_str),
            Some(FORK_RECOVERY_SOURCE | FORK_FOLLOWUP_SOURCE)
        ))
        .unwrap_or_else(|| ev.actor.clone());
    let load = |v: &Value| {
        trimmed(v.get("node_id").and_then(Value::as_str))
            .and_then(|id| store.node_get(&id).ok().flatten())
    };
    if is_audit_item(payload)
        || payload.get("auto_audit").and_then(Value::as_bool) == Some(true)
        || is_flywheel_source_reply_item(payload, None)
    {
        return false;
    }
    if let Some(items) = payload.get("items").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        return items
            .iter()
            .filter(|i| !is_audit_item(i))
            .any(|it| is_human_or_external_wake_item(it, load(it).as_ref(), &wake_actor));
    }
    is_human_or_external_wake_item(payload, load(payload).as_ref(), &wake_actor)
}

/// Returns `true` on startup catch-up when every human message in `ev` already has a non-error
/// `replies_to` response posted after `ev` by `self_canon` (or one of its prefix forks) and no
/// newer unanswered human reply on that node.
pub(crate) fn is_already_answered_human_wake(
    store: &Store,
    self_canon: &str,
    ev: &StoreEvent,
) -> bool {
    if ev.seq == 0 || !is_prioritized_human_wake(store, ev) {
        return false;
    }
    let self_bare = strip_agent_prefix(self_canon).trim();
    if self_bare.is_empty() {
        return false;
    }
    let fork_prefix = format!("agent:{self_bare}-f-");
    let is_self_or_fork = |owner: &str| {
        let t = owner.trim();
        t == self_canon
            || (t.starts_with(&fork_prefix)
                && actor_get(store, t)
                    .ok()
                    .flatten()
                    .and_then(|a| fork_parent_of_actor(&a))
                    .is_some_and(|p| p == self_bare))
    };
    let node_ts = |n: &Node| {
        if n.updated_at > 0 {
            n.updated_at
        } else {
            n.body.get("created_at").and_then(Value::as_i64).unwrap_or(0)
        }
    };
    let node_ids: Vec<String> = match ev
        .payload
        .get("items")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        Some(items) => {
            let mut ids = Vec::new();
            for it in items.iter().filter(|i| !is_audit_item(i)) {
                let Some(id) = trimmed(it.get("node_id").and_then(Value::as_str)) else {
                    return false;
                };
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            ids
        }
        None => match trimmed(ev.payload.get("node_id").and_then(Value::as_str)) {
            Some(id) => vec![id],
            None => return false,
        },
    };
    if node_ids.is_empty() {
        return false;
    }
    let post_wake_puts = |reply_id: &str| -> bool {
        store
            .events_since(ev.seq, Some(512))
            .ok()
            .is_some_and(|evs| {
                evs.iter().any(|e| e.kind == "node.put" && e.target == reply_id)
            })
    };
    for nid in node_ids {
        let Ok(Some(target_node)) = store.node_get(&nid) else {
            return false;
        };
        if target_node.deleted
            || !(target_node.has_tag("message") || target_node.has_tag("post") || is_feedback_node(&target_node))
            || ["task", "review", "goal", "actor", "agent", "state", "lock"]
                .iter()
                .any(|t| target_node.has_tag(t))
        {
            return false;
        }
        let dst = format!("node:{nid}");
        let Ok(edges) =
            store.edge_list_by_kind(None, Some(&dst), Some(crate::edges::EDGE_KIND_REPLIES_TO))
        else {
            return false;
        };
        let mut latest_agent_reply_ts: Option<i64> = None;
        let mut latest_human_reply_ts: Option<i64> = None;
        for edge in edges {
            let Ok(Some(reply)) = store.node_get(&edge.src) else {
                continue;
            };
            if reply.deleted || !(reply.has_tag("message") || reply.has_tag("post")) {
                continue;
            }
            if is_flywheel_source_reply_item(&Value::Null, Some(&reply)) {
                continue;
            }
            let rts = node_ts(&reply);
            if is_self_or_fork(&reply.owner) {
                let is_err_reply = reply.has_tag("error")
                    || reply.has_tag("turn_error")
                    || reply
                        .body
                        .get("body")
                        .or_else(|| reply.body.get("text"))
                        .and_then(Value::as_str)
                        .is_some_and(|b| b.contains("could not respond"));
                if is_err_reply {
                    continue;
                }
                let after_wake = if ev.created_at > 0 && rts > ev.created_at {
                    true
                } else if ev.created_at > 0 && rts < ev.created_at {
                    false
                } else {
                    post_wake_puts(&reply.id)
                };
                if after_wake {
                    latest_agent_reply_ts =
                        Some(latest_agent_reply_ts.map_or(rts, |prev| prev.max(rts)));
                }
            } else if is_human_or_ext(&reply.owner) {
                latest_human_reply_ts =
                    Some(latest_human_reply_ts.map_or(rts, |prev| prev.max(rts)));
            }
        }
        let Some(agent_ts) = latest_agent_reply_ts else {
            return false;
        };
        if latest_human_reply_ts.is_some_and(|hts| hts >= agent_ts) {
            return false;
        }
    }
    true
}

/// Emits a durable `fork_recovery` / `fork_followup` `wake.deliver` to `trunk_canonical`.
///
/// Prefers `STORE_PRINCIPAL` (in-memory stores), then `preferred_actor` (the exiting fork's
/// principal) on RPC stores that reject external `"store"` callers so a trunk `StoreWatcher`
/// configured with `exclude_self = true` does not silently drop the replayed wake, falling back to
/// `fallback_caller` only if both are rejected.
pub(crate) fn emit_durable_trunk_wake(
    store: &Store,
    preferred_actor: Option<&str>,
    fallback_caller: &str,
    trunk_canonical: &str,
    payload: Value,
) -> Result<StoreEvent, String> {
    if let Ok(ev) = store.emit_event(
        &Caller::raw(STORE_PRINCIPAL),
        EVENT_WAKE_DELIVER,
        trunk_canonical,
        Some(payload.clone()),
    ) {
        return Ok(ev);
    }
    let fallback_bare = strip_agent_prefix(fallback_caller).trim();
    let trunk_bare = strip_agent_prefix(trunk_canonical).trim();
    if let Some(pref) = preferred_actor
        .map(|p| strip_agent_prefix(p).trim())
        .filter(|p| !p.is_empty() && *p != fallback_bare && *p != trunk_bare)
    {
        if let Ok(ev) = store.emit_event(
            &Caller::new(pref),
            EVENT_WAKE_DELIVER,
            trunk_canonical,
            Some(payload.clone()),
        ) {
            return Ok(ev);
        }
    }
    store.emit_event(
        &Caller::new(fallback_caller),
        EVENT_WAKE_DELIVER,
        trunk_canonical,
        Some(payload),
    )
}

fn actor_meta_in_turn(actor: &Actor) -> bool {
    actor.meta.get(META_ACTIVE_TURN).and_then(Value::as_bool).unwrap_or(false)
        || actor.meta.get(META_ACTIVE_PHASE).and_then(Value::as_str).map(str::trim)
            .is_some_and(|p| !p.is_empty() && !p.eq_ignore_ascii_case("idle"))
}

fn thread_root(store: &Store, id: &str) -> String {
    resolve_thread_root_id(store, id).unwrap_or_else(|| id.trim().to_string())
}

fn actor_active_threads(store: &Store, actor: &Actor) -> BTreeSet<String> {
    [META_ACTIVE_THREAD, META_ACTIVE_NODE]
        .into_iter()
        .filter_map(|k| trimmed(actor.meta.get(k).and_then(Value::as_str)))
        .chain(
            actor
                .meta
                .get(META_ACTIVE_NODES)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| trimmed(v.as_str())),
        )
        .map(|id| thread_root(store, &id))
        .collect()
}

fn resolve_fork_command(
    policy: &RoleForkPolicy, trunk: &Actor, can_spawn: bool, has_imp: bool,
) -> Result<Option<Vec<String>>, ()> {
    if !can_spawn { return Err(()); }
    let spec_cmd = trunk.spec.get("cmd").and_then(Value::as_array).filter(|a| !a.is_empty())
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>());
    if let Some(cmd) = policy.command.clone().or(spec_cmd) {
        return (policy.supports_fork && cmd.first().is_some_and(|c| !c.trim().is_empty()))
            .then_some(Some(cmd)).ok_or(());
    }
    if trunk.endpoints.iter().filter_map(|e| parse_emit_scheme(e))
        .any(|s| !matches!(s.as_str(), PROC_SCHEME | STDIO_SCHEME | "inproc" | "store" | ""))
    {
        return Err(());
    }
    has_imp.then_some(None).ok_or(())
}

fn item_thread(store: &Store, v: &Value) -> Option<(String, Option<String>)> {
    let nid = trimmed(v.get("node_id").and_then(Value::as_str));
    let tid = trimmed(v.get("thread_id").and_then(Value::as_str)).or_else(|| nid.clone())?;
    Some((thread_root(store, &tid), nid))
}

fn is_human_or_ext(p: &str) -> bool {
    ["human:", "external:", "ext:", "user:"].iter().any(|k| p.trim().strip_prefix(k).is_some_and(|r| !r.trim().is_empty()))
}
fn is_agent_p(p: &str) -> bool {
    strip_prefix_ci(p.trim(), "agent:").is_some_and(|r| !r.trim().is_empty())
}
fn is_feedback_node(n: &Node) -> bool {
    n.has_tag("feedback") || n.has_tag("source:human_feedback")
}
pub(crate) fn is_flywheel_source_reply_item(v: &Value, node: Option<&Node>) -> bool {
    let is_reply_tag = |s: &str| s.trim().eq_ignore_ascii_case(TAG_FLYWHEEL_SOURCE_REPLY);
    node.is_some_and(|n| {
        n.tags.iter().any(|t| is_reply_tag(t))
            || n.body.get("source").and_then(Value::as_str).is_some_and(is_reply_tag)
    }) || v.get("source").and_then(Value::as_str).is_some_and(is_reply_tag)
        || v.get("tags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(is_reply_tag)
}
pub(crate) fn is_non_human_author(raw: &str, allow_feedback_ingest: bool, bridged: bool) -> bool {
    let t = raw.trim();
    if is_agent_p(t) {
        return !(allow_feedback_ingest && t.eq_ignore_ascii_case(FEEDBACK_INGEST_PRINCIPAL));
    }
    !bridged
        && (t.eq_ignore_ascii_case(STORE_PRINCIPAL)
            || t.eq_ignore_ascii_case("system")
            || t.eq_ignore_ascii_case("flywheel"))
}
fn is_ext_src(s: &str) -> bool {
    let l = s.trim().to_ascii_lowercase();
    matches!(l.as_str(), "external" | "bridge" | "bridged") || l.starts_with("external:") || l.starts_with("bridge:")
}
fn is_feedback_reason(r: &str) -> bool {
    let l = r.trim().to_ascii_lowercase();
    let s = l.strip_prefix("event:").unwrap_or(&l);
    s == WAKE_REASON_FEEDBACK_PROMOTED || matches!(s, "trace.feedback_promoted" | "user_feedback" | "human_feedback")
}
fn is_internal_reason(r: &str) -> bool {
    if is_feedback_reason(r) { return false; }
    let l = r.trim().to_ascii_lowercase();
    let s = l.strip_prefix("event:").unwrap_or(&l);
    matches!(s, "audit" | "changes_requested" | "assigned_to" | "review_by" | "heartbeat"
        | "watchdog" | "spare_quota" | "reconcile" | "error_relay" | "wake.retry_exhausted")
        || ["task.", "task_", "dispatch.", "review.", "review_", "goal.", "goal_", "worker.",
            "worker_", "agent.", "agent_", "edge.", "edge_", "spawn.", "supervisor.",
            "supervisor:", "cron.", "cron:", "watchdog.", "wait.", "wait_", "table.", "trace.", "node.",
            "tool_access.", "tool_access_"]
            .iter().any(|p| s.starts_with(p))
}
fn is_audit_item(v: &Value) -> bool {
    v.get("source").and_then(Value::as_str).is_some_and(is_automated_feedback_label)
        || v.get("reason").and_then(Value::as_str).is_some_and(|r| {
            matches!(r.trim().to_ascii_lowercase().as_str(), "audit" | "task_audit" | "goal_audit")
        })
}
pub(crate) fn node_bridged(n: &Node) -> bool {
    trimmed(n.body.get("external_id").and_then(Value::as_str)).is_some()
        || n.body.get("external").and_then(Value::as_bool) == Some(true)
        || n.body.get("source").and_then(Value::as_str).is_some_and(is_ext_src)
        || n.tags.iter().any(|t| matches!(t.trim().to_ascii_lowercase().as_str(),
            "external" | "source:external" | "source:human" | "bridged" | "inbound"))
}

pub fn is_human_or_external_wake_item(v: &Value, node: Option<&Node>, wake_actor: &str) -> bool {
    if is_audit_item(v) || v.get("auto_audit").and_then(Value::as_bool) == Some(true)
        || is_flywheel_source_reply_item(v, node)
        || v.get("source").and_then(Value::as_str).is_some_and(|s| {
            s.trim().to_ascii_lowercase().starts_with("cron:")
                || matches!(s.trim(), FORK_RECOVERY_SOURCE | FORK_FOLLOWUP_SOURCE)
        })
        || node.is_some_and(is_auto_audit_feedback)
        || ["reason", "event_kind", "source_kind", "kind"].iter()
            .filter_map(|k| trimmed(v.get(*k).and_then(Value::as_str)))
            .any(|k| is_internal_reason(&k))
    {
        return false;
    }
    let origin_low = v.get("origin").and_then(Value::as_str).map(|o| o.trim().to_ascii_lowercase());
    let ext_only = v.get("external").and_then(Value::as_bool) == Some(true)
        || v.get("source").and_then(Value::as_str).is_some_and(is_ext_src)
        || matches!(origin_low.as_deref(), Some("external" | "bridge" | "bridged"));
    let ext_pl = ext_only || origin_low.as_deref() == Some("human");
    let bridged_node = node.is_some_and(node_bridged);
    let reason = trimmed(v.get("reason").and_then(Value::as_str)).map(|s| s.to_ascii_lowercase());
    let feedback_ctx =
        node.is_some_and(is_feedback_node) || reason.as_deref().is_some_and(is_feedback_reason);
    let explicit_auth = trimmed(v.get("author").and_then(Value::as_str));
    let body_auth = node.and_then(|n| trimmed(n.body.get("author").and_then(Value::as_str)));
    // Reject explicit non-human content authors (e.g. `agent:flywheel` or non-bridged
    // `flywheel`/`store`/`system` echoes written under `owner: "human:owner"`) before trusting a
    // `human:*` commit actor or `human_post` wake reason.
    if explicit_auth
        .as_deref()
        .is_some_and(|a| is_non_human_author(a, false, bridged_node || ext_only))
        || body_auth
            .as_deref()
            .is_some_and(|a| is_non_human_author(a, feedback_ctx, bridged_node))
    {
        return false;
    }
    let non_post = node.is_some_and(|n| ["task", "review", "goal", "actor", "agent", "state", "lock"].iter().any(|t| n.has_tag(t)));
    let terminal_task = node.is_some_and(|n| n.has_tag("task") && (n.deleted || crate::actor_bridge::watchdog::is_terminal_node(n)));
    if non_post && (!feedback_ctx || terminal_task) { return false; }
    let wa = trimmed(Some(wake_actor));
    let eff = if wa.as_deref().is_some_and(is_agent_p) {
        wa
    } else {
        trimmed(v.get("actor").or_else(|| v.get("from")).and_then(Value::as_str)).or(wa)
    };
    if eff.as_deref().is_some_and(is_human_or_ext) { return true; }
    let actor_agent = eff.as_deref().is_some_and(is_agent_p);
    let auth = v.get("author").or_else(|| v.get("from")).and_then(Value::as_str);
    let (auth_human, auth_agent) = (auth.is_some_and(is_human_or_ext), auth.is_some_and(is_agent_p));
    let fb_ingest =
        eff.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(FEEDBACK_INGEST_PRINCIPAL));
    if reason.as_deref().is_some_and(is_feedback_reason) {
        return !auth_agent && (!actor_agent || fb_ingest);
    }
    if !actor_agent && !auth_agent && (ext_pl || auth_human || matches!(reason.as_deref(),
        Some("human_post" | "external" | "external_message" | "external_request" | "external_post")))
    {
        return true;
    }
    let Some(n) = node else { return false };
    if non_post { return false; }
    if is_feedback_node(n)
        && (!is_agent_p(&n.owner)
            || n.owner.trim().eq_ignore_ascii_case(FEEDBACK_INGEST_PRINCIPAL))
        && (!actor_agent || fb_ingest)
    {
        return true;
    }
    if body_auth.as_deref().is_some_and(is_agent_p) { return false; }
    let internal_env = eff.as_deref().is_none_or(|a| a == STORE_PRINCIPAL || a.eq_ignore_ascii_case("system"));
    (internal_env && (is_human_or_ext(&n.owner) || body_auth.as_deref().is_some_and(is_human_or_ext) || bridged_node))
        || (actor_agent && eff.as_deref() == Some(n.owner.trim()) && bridged_node)
}

fn extract_wake_origin(store: &Store, payload: &Value, wake_actor: &str) -> Result<(String, Option<String>), ForkSkipReason> {
    let load = |v: &Value| -> Result<Option<Node>, ForkSkipReason> {
        match trimmed(v.get("node_id").and_then(Value::as_str)) {
            Some(id) => store.node_get(&id).map_err(|_| ForkSkipReason::InternalWake),
            None => Ok(None),
        }
    };
    if let Some(items) = payload.get("items").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        if is_audit_item(payload)
            || payload.get("auto_audit").and_then(Value::as_bool) == Some(true)
            || is_flywheel_source_reply_item(payload, None)
        {
            return Err(ForkSkipReason::InternalWake);
        }
        let (mut threads, mut first_node, mut saw) = (BTreeSet::new(), None, false);
        for it in items.iter().filter(|i| !is_audit_item(i)) {
            saw = true;
            if !is_human_or_external_wake_item(it, load(it)?.as_ref(), wake_actor) {
                return Err(ForkSkipReason::InternalWake);
            }
            if let Some((tid, nid)) = item_thread(store, it) {
                first_node = first_node.or(nid);
                threads.insert(tid);
            }
        }
        if !saw { return Err(ForkSkipReason::InternalWake); }
        return (threads.len() == 1)
            .then(|| (threads.into_iter().next().unwrap_or_default(), first_node))
            .ok_or(ForkSkipReason::NoOriginThread);
    }
    if !is_human_or_external_wake_item(payload, load(payload)?.as_ref(), wake_actor) {
        return Err(ForkSkipReason::InternalWake);
    }
    item_thread(store, payload).ok_or(ForkSkipReason::NoOriginThread)
}

pub(crate) fn extract_turn_active_threads(store: &Store, payload: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let parsed_ui = parse_user_input_json(payload);
    for src in [Some(payload), payload.get("payload"), parsed_ui.as_ref()].into_iter().flatten() {
        if let Some((tid, _)) = item_thread(store, src) { out.insert(tid); }
        for it in src.get("items").and_then(Value::as_array).into_iter().flatten() {
            if let Some((tid, _)) = item_thread(store, it) { out.insert(tid); }
        }
    }
    out
}

pub(crate) fn resolve_actor_role(actor: &Actor) -> Option<String> {
    trimmed(actor.spec.get("role").and_then(Value::as_str))
        .or_else(|| trimmed(actor.meta.get("role").and_then(Value::as_str)))
        .or_else(|| actor.tags.iter().find_map(|t| {
            trimmed(t.trim().strip_prefix(TAG_PREFIX_ROLE)).map(|r| r.to_ascii_lowercase())
        }))
}

pub fn format_fork_wake_prompt(
    wake: &StoreEvent, origin_thread: &str, origin_node: Option<&str>,
    trunk_bare: &str, fork_principal: &str, turn_id: &str,
) -> String {
    let np = origin_node.map(|n| format!(" node={n}")).unwrap_or_default();
    let hdr = format!("{FORK_WAKE_PREFIX} trunk=agent:{trunk_bare} fork=agent:{fork_principal} from_turn={turn_id} thread={origin_thread}{np} seq={}", wake.seq);
    match trimmed(wake.payload.get("summary").or_else(|| wake.payload.get("content")).and_then(Value::as_str)) {
        Some(s) => format!("{hdr}\n{s}"),
        None => format!("{hdr}\n{}", wake.payload),
    }
}

fn build_fork_spawn_args(
    policy: &RoleForkPolicy, trunk: &Actor, (fork_principal, turn_id, tape_path): (&str, &str, Option<&str>),
    custom_cmd: Option<&[String]>, (origin_thread, origin_node, read_only): (&str, Option<&str>, bool),
    wake: &StoreEvent, now_ms: i64,
) -> (AgentSpawnArgs, PendingForkLaunch) {
    let trunk_bare = strip_agent_prefix(&trunk.id).trim();
    let base_prompt = format_fork_wake_prompt(wake, origin_thread, origin_node, trunk_bare, fork_principal, turn_id);
    let boundary = read_only.then(|| format_side_question_boundary(origin_thread));
    let prompt = match &boundary {
        Some(b) => format!("{base_prompt}\n\n{b}"),
        None => base_prompt.clone(),
    };
    let spec_list = |k: &str| trunk.spec.get(k).and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok());
    let mut tags = BTreeSet::from([TAG_EPHEMERAL.to_string(), fork_of_tag(trunk_bare)]);
    tags.extend(trunk.tags.iter().map(|t| t.trim().to_ascii_lowercase()).filter(|l| {
        !l.is_empty() && !is_standing_lifecycle_tag(l)
            && !matches!(l.as_str(), TAG_ACTOR | TAG_AGENT | TAG_OFFLINE | TAG_RETIRED | TAG_USER_CREATED | "status:starting" | "paged_out")
            && ![TAG_PREFIX_ROLE, TAG_PREFIX_MODEL, TAG_PREFIX_FORK_OF, "channel:"].iter().any(|p| l.starts_with(p))
    }));
    let since_ms = if wake.created_at > 0 && now_ms > 0 { wake.created_at.min(now_ms) } else { now_ms.max(wake.created_at) };
    let mut meta = Map::from_iter([
        (TAG_EPHEMERAL.into(), json!(true)), (META_LIFECYCLE.into(), json!(TAG_EPHEMERAL)),
        (META_FORK_OF.into(), json!(trunk_bare)), (META_FORK_ORIGIN_THREAD.into(), json!(origin_thread)),
        (META_FORKED_FROM_TURN_ID.into(), json!(turn_id)), (META_ACTIVE_TURN.into(), json!(true)),
        (META_ACTIVE_PHASE.into(), json!(ActivityPhase::Looking)), (META_ACTIVE_THREAD.into(), json!(origin_thread)),
        (META_ACTIVE_TURN_STARTED_MS.into(), json!(now_ms)), (META_ACTIVE_SINCE_MS.into(), json!(since_ms)),
    ]);
    if let Some(nid) = origin_node {
        meta.extend([(META_FORK_ORIGIN_NODE.into(), json!(nid)), (META_ACTIVE_NODE.into(), json!(nid))]);
    }
    if wake.seq > 0 {
        meta.extend([
            (META_ACTIVE_WAKE_SEQ.into(), json!(wake.seq)),
            (META_FORK_WAKE_SEQ.into(), json!(wake.seq)),
        ]);
    }
    if read_only {
        meta.insert(META_FORK_READ_ONLY.into(), json!(true));
    }
    let mut env = policy.env.clone();
    env.remove(ENV_FORK_PREFIX_PATH);
    env.remove(ENV_FORK_TURN_ID);
    env.remove(ENV_FORK_READ_ONLY);
    env.extend([
        (ENV_FORK_OF.into(), trunk_bare.into()), (ENV_FORK_PRINCIPAL.into(), fork_principal.into()),
        (ENV_FORK_ORIGIN_THREAD.into(), origin_thread.into()),
        (ENV_SWARM_AGENT.into(), fork_principal.into()), ("IMP_SESSION_ID".into(), fork_principal.into()),
    ]);
    if read_only {
        env.insert(ENV_FORK_READ_ONLY.into(), "1".into());
        env.insert("IMP_HEADLESS".into(), "1".into());
    }
    let mut tail_args = policy.args.clone();
    if let Some(tape_path) = tape_path {
        env.insert(ENV_FORK_TURN_ID.into(), turn_id.into());
        if let Some(h) = derive_state_home_from_tape_path(Path::new(tape_path)) {
            env.entry("XDG_STATE_HOME".into()).or_insert_with(|| h.to_string_lossy().into_owned());
        }
        if let Some(pp) = trimmed(trunk.meta.get(META_LAST_COMMITTED_PREFIX_PATH).and_then(Value::as_str)).filter(|p| Path::new(p).is_file()) {
            env.insert(ENV_FORK_PREFIX_PATH.into(), pp);
        }
        tail_args.extend(["--fork".into(), format!("{tape_path}@{turn_id}")]);
    }
    let (cmd, extra_args) = match custom_cmd {
        Some(base) => {
            let env_prompt = match &boundary {
                Some(b) => {
                    let cap = MAX_ENV_PROMPT_BYTES.saturating_sub(b.len() + 2);
                    format!("{}\n\n{b}", truncate_preview_chars(&base_prompt, cap).0)
                }
                None => truncate_preview_chars(&prompt, MAX_ENV_PROMPT_BYTES).0,
            };
            env.insert("IMP_PROMPT".into(), env_prompt);
            (Some(base.iter().cloned().chain(tail_args).collect()), Vec::new())
        }
        None => {
            let mut ea = trimmed(trunk.spec.get("stack").and_then(Value::as_str))
                .map_or_else(Vec::new, |st| vec!["--stack".into(), st]);
            ea.extend(tail_args);
            (None, ea)
        }
    };
    let str_spec = |k: &str| trimmed(trunk.spec.get(k).and_then(Value::as_str));
    let args = AgentSpawnArgs {
        target: Some(format!("{PROC_SCHEME}://{fork_principal}")),
        principal: Some(fork_principal.into()),
        role: resolve_actor_role(trunk),
        model: policy.model.clone().or_else(|| str_spec("model"))
            .or_else(|| trimmed(trunk.meta.get("model").and_then(Value::as_str))),
        system_prompt: str_spec("system_prompt"),
        skills: spec_list("skills"), tools: spec_list("tools"),
        prompt: Some(prompt), cmd, cwd: str_spec("cwd"), keep_alive: Some(false),
        channel: trimmed(trunk.meta.get("channel").and_then(Value::as_str)),
        tags: Some(tags.into_iter().collect()), meta: Some(Value::Object(meta)),
        ..AgentSpawnArgs::default()
    };
    (args, PendingForkLaunch { extra_args, env })
}

fn derive_state_root_from_tape_path(tape: &Path) -> Option<PathBuf> {
    fn dir_name(p: &Path) -> Option<&str> { p.file_name().and_then(|s| s.to_str()) }
    let parent = tape.parent()?;
    let root = if matches!(dir_name(parent), Some("tapes" | "trajectories")) {
        parent.parent()
    } else {
        let grand = parent.parent()?;
        (dir_name(grand) == Some("trajectories")).then(|| grand.parent()).flatten()
    };
    root.filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
}

pub fn derive_state_home_from_tape_path(tape: &Path) -> Option<PathBuf> {
    let imp = derive_state_root_from_tape_path(tape)?;
    (imp.file_name().and_then(|s| s.to_str()) == Some("impromptu"))
        .then(|| imp.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf))
        .flatten()
}

pub fn fork_of_tag(trunk: &str) -> String {
    format!("{TAG_PREFIX_FORK_OF}{}", strip_agent_prefix(trunk).trim())
}
pub fn fork_parent_of_tags(tags: &[String]) -> Option<String> {
    tags.iter().find_map(|t| {
        trimmed(t.trim().strip_prefix(TAG_PREFIX_FORK_OF)).map(|p| strip_agent_prefix(&p).to_string())
    })
}
fn fork_parent(meta: &Value, tags: &[String]) -> Option<String> {
    trimmed(meta.get(META_FORK_OF).and_then(Value::as_str))
        .map(|p| strip_agent_prefix(&p).to_string())
        .or_else(|| fork_parent_of_tags(tags))
}
pub fn fork_parent_of_actor(a: &Actor) -> Option<String> { fork_parent(&a.meta, &a.tags) }
pub fn fork_parent_of_spec(s: &ChildSpec) -> Option<String> { fork_parent(&s.meta, &s.tags) }
pub fn is_fork_actor(actor: &Actor) -> bool { fork_parent_of_actor(actor).is_some() }
pub fn is_fork_spec(spec: &ChildSpec) -> bool { fork_parent_of_spec(spec).is_some() }
pub fn is_fork_node(node: &Node) -> bool {
    fork_parent_of_tags(&node.tags).is_some()
        || node.body.get("meta").is_some_and(|m| fork_parent(m, &[]).is_some())
}
pub fn is_fork_actor_retired(actor: &Actor) -> bool {
    is_fork_actor(actor) && (actor.offline || is_retired_actor(actor))
}
pub fn is_fork_process_env() -> bool {
    std::env::var(ENV_FORK_OF).ok().is_some_and(|v| !v.trim().is_empty())
}

pub fn next_fork_principal(trunk: &str, counter: u64) -> String {
    crate::edges::format_fork_principal(strip_agent_prefix(trunk), counter, MAX_FORK_PRINCIPAL_LEN)
}

pub fn retire_fork_actor(
    store: &Store, caller: Option<&Caller>, fork_principal: &str, reason: Option<&str>,
) -> Result<bool, String> {
    let bare = strip_agent_prefix(fork_principal).trim();
    if !actor_get(store, bare)?.as_ref().is_some_and(is_fork_actor) { return Ok(false); }
    let fallback = Caller::raw(agent_principal(bare));
    mark_actor_retired_as(store, Some(caller.unwrap_or(&fallback)), bare, Some(reason.unwrap_or("fork_exited")))
}

#[derive(Clone, Debug, Default)]
pub struct TurnCheckpoint {
    pub status: Option<String>,
    pub turn: Option<u64>,
    pub session_id: Option<String>,
    pub tape_path: Option<String>,
    /// Retained for caller compatibility; never used as a tape node ID.
    pub trace_id: Option<String>,
    pub prefix_path: Option<String>,
}

pub(crate) fn extract_turn_tape_pointers(ctx: Option<&Context>) -> (Option<String>, Option<String>, Option<String>) {
    let Some(c) = ctx else { return (None, None, None) };
    let ts = c.turn_state();
    let tape = ts.plugin_state.get(TAPE_STATE_KEY);
    (tape.and_then(|v| trimmed(v.get("session_id").and_then(Value::as_str))),
     tape.and_then(|v| trimmed(v.get("path").and_then(Value::as_str))),
     trace_id(&c.trusted()).and_then(|s| trimmed(Some(s))))
}

pub(crate) fn extract_turn_tape_parent_node(ctx: Option<&Context>) -> Option<String> {
    ctx?.turn_state().plugin_state.get(TAPE_STATE_KEY)
        .and_then(|v| trimmed(v.get("parent_node_id").and_then(Value::as_str)))
}

fn meta_str(actor: &Actor, key: &str) -> Option<String> {
    trimmed(actor.meta.get(key).and_then(Value::as_str))
}

fn session_id_from_turn_id(turn_id: &str) -> Option<&str> {
    let (sid, rest) = turn_id.rsplit_once(":turn-")?;
    let sid = sid.trim();
    (!sid.is_empty() && rest.as_bytes().first().is_some_and(u8::is_ascii_digit)).then_some(sid)
}

#[derive(Deserialize)]
struct TapeHeaderMeta {
    #[serde(default)] session_id: Option<String>,
}

#[derive(Deserialize)]
struct TapeHeaderLine {
    #[serde(default)] header: Option<TapeHeaderMeta>,
}

#[derive(Deserialize)]
struct TapeInputProbe {
    #[serde(default)] kind: Option<String>,
    #[serde(default)] turn: Option<u64>,
    #[serde(default)] status: Option<String>,
}

#[derive(Deserialize)]
struct TapeLineProbe {
    #[serde(default)] header: Option<TapeHeaderMeta>,
    #[serde(default)] id: Option<String>,
    #[serde(default)] kind: Option<String>,
    #[serde(default)] input: Option<TapeInputProbe>,
    #[serde(default)] turn: Option<u64>,
}

impl TapeLineProbe {
    fn is_completed_turn_done(&self) -> bool {
        self.header.is_none()
            && self.kind.as_deref() == Some("turn.done")
            && self.input.as_ref().and_then(|i| i.status.as_deref()) == Some("completed")
    }
}

fn open_tape_with_header(path: &Path) -> Option<(std::fs::File, u64, Option<String>)> {
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 { return None; }
    let len = meta.len();
    let mut line = Vec::new();
    {
        let mut reader = BufReader::new((&mut file).take(TAPE_SCAN_MAX_BYTES + 1));
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line).ok()? == 0 { return None; }
            if line.len() as u64 > TAPE_SCAN_MAX_BYTES { return None; }
            if !line.iter().all(u8::is_ascii_whitespace) { break; }
        }
    }
    let parsed: TapeHeaderLine = serde_json::from_slice(&line).ok()?;
    let hdr_sid = parsed.header.and_then(|h| trimmed(h.session_id.as_deref()));
    Some((file, len, hdr_sid))
}

/// Scans non-empty UTF-8 JSONL lines backwards from EOF within [`TAPE_SCAN_MAX_BYTES`],
/// skipping any partial leading line when the scan stops before byte 0.
fn scan_tape_lines_rev<T>(
    file: &mut std::fs::File,
    len: u64,
    mut visit: impl FnMut(&str) -> ControlFlow<Option<T>>,
) -> Option<T> {
    let mut run = |bytes: &[u8]| -> ControlFlow<Option<T>> {
        let Ok(text) = std::str::from_utf8(bytes) else { return ControlFlow::Continue(()) };
        let line = text.trim();
        if line.is_empty() { ControlFlow::Continue(()) } else { visit(line) }
    };
    let join_carry = |prefix: &[u8], carry: &mut Vec<Vec<u8>>| -> Vec<u8> {
        let total = prefix.len() + carry.iter().map(Vec::len).sum::<usize>();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(prefix);
        for part in carry.drain(..).rev() {
            out.extend_from_slice(&part);
        }
        out
    };
    let floor = len.saturating_sub(TAPE_SCAN_MAX_BYTES);
    let mut pos = len;
    let mut carry: Vec<Vec<u8>> = Vec::new();
    let mut chunk = vec![0u8; TAPE_SCAN_CHUNK_BYTES];
    while pos > floor {
        let step = (pos - floor).min(TAPE_SCAN_CHUNK_BYTES as u64) as usize;
        pos -= step as u64;
        file.seek(SeekFrom::Start(pos)).ok()?;
        let buf = &mut chunk[..step];
        file.read_exact(buf).ok()?;
        let mut end = buf.len();
        while let Some(nl) = buf[..end].iter().rposition(|&b| b == b'\n') {
            let tail = &buf[nl + 1..end];
            let flow = if carry.is_empty() {
                run(tail)
            } else {
                let full = join_carry(tail, &mut carry);
                run(&full)
            };
            if let ControlFlow::Break(res) = flow { return res; }
            end = nl;
        }
        if end > 0 {
            carry.push(buf[..end].to_vec());
        }
    }
    if pos == 0 && !carry.is_empty() {
        let full = join_carry(&[], &mut carry);
        if let ControlFlow::Break(res) = run(&full) { return res; }
    }
    None
}

fn resolve_committed_turn_in_tape(
    path: &Path, turn: Option<u64>, expected_session: Option<&str>,
) -> Option<(String, Option<String>)> {
    let turn = turn.filter(|&n| n > 0)?;
    let (mut file, len, hdr_sid) = open_tape_with_header(path)?;
    if let (Some(exp), Some(ref actual)) = (expected_session, &hdr_sid) {
        if exp != actual { return None; }
    }
    let id = scan_tape_lines_rev(&mut file, len, |line| {
        if !line.contains("\"turn.done\"")
            && !line.contains("\"turn.start\"")
            && !line.contains("\"step.start\"")
        {
            return ControlFlow::Continue(());
        }
        let Ok(probe) = serde_json::from_str::<TapeLineProbe>(line) else {
            return ControlFlow::Continue(());
        };
        if probe.header.is_some() { return ControlFlow::Continue(()); }
        match probe.kind.as_deref() {
            Some("turn.done") => {
                let rec_turn = probe.input.as_ref().and_then(|i| i.turn).or(probe.turn);
                let id = (rec_turn == Some(turn) && probe.is_completed_turn_done())
                    .then(|| trimmed(probe.id.as_deref()))
                    .flatten();
                ControlFlow::Break(id)
            }
            Some("callback") => {
                // Stop before reusing a prior branch's `turn.done` when a rewound/replayed
                // turn with the same number has started but not yet flushed its `turn.done`.
                let started_same_turn = probe.input.as_ref().is_some_and(|i| {
                    matches!(i.kind.as_deref(), Some("turn.start" | "step.start"))
                        && i.turn == Some(turn)
                });
                if started_same_turn { ControlFlow::Break(None) } else { ControlFlow::Continue(()) }
            }
            _ => ControlFlow::Continue(()),
        }
    })?;
    Some((id, hdr_sid))
}

fn tape_contains_completed_turn_node(file: &mut std::fs::File, len: u64, node_id: &str) -> bool {
    let Ok(needle) = serde_json::to_string(node_id) else { return false };
    scan_tape_lines_rev(file, len, |line| {
        if !line.contains(&needle) || !line.contains("\"id\"") {
            return ControlFlow::Continue(());
        }
        let Ok(probe) = serde_json::from_str::<TapeLineProbe>(line) else {
            return ControlFlow::Continue(());
        };
        if probe.header.is_none() && trimmed(probe.id.as_deref()).as_deref() == Some(node_id) {
            return ControlFlow::Break(Some(probe.is_completed_turn_done()));
        }
        ControlFlow::Continue(())
    })
    .unwrap_or(false)
}

fn verify_committed_checkpoint(
    trunk: &Actor, local: Option<&LocalTapeSession>,
) -> Option<VerifiedCheckpoint> {
    let turn_id = meta_str(trunk, META_LAST_COMMITTED_TURN_ID)?;
    let tape_path = meta_str(trunk, META_LAST_COMMITTED_TAPE_PATH)?;
    if local.and_then(|l| l.tape_path.as_deref()).is_some_and(|lp| lp != tape_path) {
        return None;
    }
    let meta_sid = meta_str(trunk, META_SESSION_ID);
    let meta_csid = meta_str(trunk, META_LAST_COMMITTED_SESSION_ID);
    let local_sid = local.and_then(|l| l.session_id.as_deref());
    let active_sid = local_sid.or(meta_sid.as_deref());
    if let Some(act) = active_sid {
        if meta_csid.as_deref().is_some_and(|c| c != act) { return None; }
    }
    if let (Some(ls), Some(ms)) = (local_sid, meta_sid.as_deref()) {
        if ls != ms && meta_csid.as_deref() != Some(ls) { return None; }
    }
    let (mut file, len, hdr_sid) = open_tape_with_header(Path::new(&tape_path))?;
    if let Some(ref hs) = hdr_sid {
        if active_sid.is_some_and(|a| a != hs) || meta_csid.as_deref().is_some_and(|c| c != hs) {
            return None;
        }
    }
    let session_id = meta_csid
        .or(hdr_sid)
        .or_else(|| session_id_from_turn_id(&turn_id).map(str::to_string))
        .or_else(|| meta_sid.clone());
    if let Some(act) = active_sid {
        if session_id.as_deref() != Some(act) { return None; }
    }
    tape_contains_completed_turn_node(&mut file, len, &turn_id)
        .then_some(VerifiedCheckpoint { turn_id, tape_path, session_id })
}

/// Resolves the exact flushed, completed `turn.done` `TapeNode.id` from `cp.tape_path`
/// (preserving `.b2` branch suffixes and custom IDs). Never falls back to `trace_id` or a
/// synthetic ID.
pub fn resolve_committed_turn_id(cp: &TurnCheckpoint) -> Option<String> {
    if cp.status.as_deref() != Some("completed") { return None; }
    let tp = trimmed(cp.tape_path.as_deref())?;
    let sid = trimmed(cp.session_id.as_deref());
    resolve_committed_turn_in_tape(Path::new(&tp), cp.turn, sid.as_deref()).map(|(id, _)| id)
}

pub fn record_actor_turn_checkpoint(store: &Store, actor_id: &str, cp: &TurnCheckpoint) -> Result<bool, String> {
    record_actor_turn_checkpoint_inner(store, actor_id, cp, None, |_, _| trimmed(cp.prefix_path.as_deref()))
}

pub(crate) fn record_actor_turn_checkpoint_inner(
    store: &Store,
    actor_id: &str,
    cp: &TurnCheckpoint,
    expected_resume_head: Option<&str>,
    make_prefix: impl FnOnce(&str, &str) -> Option<String>,
) -> Result<bool, String> {
    let bare = strip_agent_prefix(actor_id).trim();
    let Some(ex) = actor_get(store, bare)? else { return Ok(false) };
    let cp_sid = trimmed(cp.session_id.as_deref());
    let cp_tp = trimmed(cp.tape_path.as_deref());
    let prev_sid = meta_str(&ex, META_SESSION_ID);
    let prev_csid = meta_str(&ex, META_LAST_COMMITTED_SESSION_ID);
    let prev_tp = meta_str(&ex, META_LAST_COMMITTED_TAPE_PATH);
    let prev_tid = meta_str(&ex, META_LAST_COMMITTED_TURN_ID);
    let has_prev_committed = COMMITTED_META_KEYS.iter().any(|k| ex.meta.get(*k).is_some());

    let sid_changed = cp_sid.as_deref().is_some_and(|s| {
        prev_sid.as_deref().is_some_and(|p| p != s)
            || prev_csid.as_deref().is_some_and(|p| p != s)
    });
    let tp_changed = cp_tp.as_deref().is_some_and(|tp| prev_tp.as_deref().is_some_and(|p| p != tp));
    let head_changed = expected_resume_head
        .and_then(|h| trimmed(Some(h)))
        .is_some_and(|h| prev_tid.as_deref() != Some(h.as_str()));
    let active_sid = cp_sid.clone().or_else(|| prev_sid.clone());
    let eff_tp = if sid_changed || tp_changed {
        cp_tp.clone()
    } else {
        cp_tp.clone().or(prev_tp)
    };

    let mut patches: Vec<(String, Option<Value>)> = Vec::new();
    if let Some(ref s) = cp_sid {
        if prev_sid.as_deref() != Some(s.as_str()) {
            patches.push((META_SESSION_ID.into(), Some(json!(s))));
        }
    }
    if let Some(st) = trimmed(cp.status.as_deref()) {
        patches.push((META_LAST_TURN_STATUS.into(), Some(json!(st))));
    }

    let resolved = (cp.status.as_deref() == Some("completed"))
        .then(|| {
            let tp = eff_tp.as_deref()?;
            let (tid, hdr_sid) =
                resolve_committed_turn_in_tape(Path::new(tp), cp.turn, active_sid.as_deref())?;
            Some((tid, tp.to_string(), active_sid.clone().or(hdr_sid)))
        })
        .flatten();

    if let Some((tid, tp, csid)) = resolved {
        let prefix_path = make_prefix(&tid, &tp);
        patches.push((META_LAST_COMMITTED_TURN_ID.into(), Some(json!(tid))));
        patches.push((META_LAST_COMMITTED_SESSION_ID.into(), csid.map(|s| json!(s))));
        patches.push((META_LAST_COMMITTED_TAPE_PATH.into(), Some(json!(tp))));
        patches.push((META_LAST_COMMITTED_PREFIX_PATH.into(), prefix_path.map(|p| json!(p))));
    } else if has_prev_committed {
        let local = LocalTapeSession { session_id: active_sid, tape_path: cp_tp };
        if sid_changed
            || tp_changed
            || head_changed
            || verify_committed_checkpoint(&ex, Some(&local)).is_none()
        {
            for k in COMMITTED_META_KEYS {
                if ex.meta.get(k).is_some() {
                    patches.push((k.into(), None));
                }
            }
        }
    }
    if patches.is_empty() { return Ok(true); }
    actor_patch_meta(store, &Caller::raw(agent_principal(bare)), bare, patches, None).map(|o| o.is_some())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForkPrefixSnapshot {
    pub version: u32, pub trunk: String, pub turn_id: String,
    pub system_prompt: String, pub tool_specs: Vec<Value>, pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub compaction_state: Option<Value>,
    #[serde(default)] pub tainted: bool,
}

impl ForkPrefixSnapshot {
    pub fn capture(trunk: &str, turn_id: &str, s: &TurnState) -> Self {
        Self {
            version: FORK_PREFIX_SNAPSHOT_VERSION, trunk: strip_agent_prefix(trunk).trim().into(),
            turn_id: turn_id.trim().into(), system_prompt: s.system_prompt.clone(),
            tool_specs: s.tool_specs.clone(), messages: (*s.messages).clone(),
            compaction_state: s.plugin_state.get(COMPACTION_STATE_KEY).cloned(), tainted: s.tainted,
        }
    }
    pub fn apply_to_fork_turn_state(&self, mut next: TurnState, tail: Vec<Message>) -> TurnState {
        next.system_prompt = self.system_prompt.clone();
        next.tool_specs = self.tool_specs.clone();
        next.preserve_wire_tool_specs = true;
        next.tainted |= self.tainted;
        let mut msgs = self.messages.clone();
        msgs.extend(tail);
        next.messages = Arc::new(msgs);
        match &self.compaction_state {
            Some(v) => { next.plugin_state.insert(COMPACTION_STATE_KEY.into(), v.clone()); }
            None => { next.plugin_state.remove(COMPACTION_STATE_KEY); }
        }
        next
    }
}

pub(crate) fn collect_turn_start_appended_messages(ctx: &Context) -> Vec<Message> {
    let Some(dir) = ctx.extensions.get::<TurnDirective>() else { return Vec::new() };
    let mut out = Vec::new();
    for m in &dir.mutations {
        match m {
            TurnMutation::Next(_) => out.clear(),
            TurnMutation::Patch(p) => {
                if p.replace_messages.is_some() { out.clear(); }
                out.extend(p.append_messages.iter().cloned());
            }
            TurnMutation::StatePatch(_) => {}
        }
    }
    out
}

fn safe_slug(raw: &str) -> String {
    let s: String = raw.trim().chars().take(48)
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' }).collect();
    if s.is_empty() { "snap".into() } else { s }
}

fn fnv1a_64(raw: &str) -> u64 {
    raw.as_bytes().iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

pub fn fork_prefix_snapshot_path(state_root: &Path, trunk_bare: &str, turn_id: &str) -> PathBuf {
    let tid = turn_id.trim();
    state_root.join(FORK_PREFIX_DIR).join(safe_slug(strip_agent_prefix(trunk_bare)))
        .join(format!("{}-{:016x}.json", safe_slug(tid), fnv1a_64(tid)))
}

pub fn write_fork_prefix_snapshot(
    snap: &ForkPrefixSnapshot, tape_path: Option<&str>, spawn_state_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let bytes = serde_json::to_vec(snap).map_err(|e| format!("serialize fork prefix snapshot '{}': {e}", snap.turn_id))?;
    if bytes.len() > MAX_FORK_PREFIX_SNAPSHOT_BYTES { return Ok(None); }
    let base = trimmed(tape_path)
        .and_then(|tp| derive_state_root_from_tape_path(Path::new(&tp)))
        .or_else(|| spawn_state_dir.filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf))
        .unwrap_or_else(state_dir);
    let path = fork_prefix_snapshot_path(&base, &snap.trunk, &snap.turn_id);
    write_file_atomic_mode(&path, &bytes, true)?;
    if let Some(rd) = path.parent().and_then(|d| std::fs::read_dir(d).ok()) {
        let mut files: Vec<_> = rd.flatten().filter_map(|e| {
            let n = e.file_name().to_str()?.to_string();
            let m = e.metadata().ok().filter(|m| m.is_file())?;
            (!n.starts_with('.') && n.ends_with(".json")).then(|| (m.modified().unwrap_or(std::time::UNIX_EPOCH), e.path()))
        }).collect();
        files.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, p) in files.into_iter().skip(MAX_RETAINED_SNAPSHOTS) {
            if p != path { let _ = std::fs::remove_file(p); }
        }
    }
    Ok(Some(path))
}

pub fn load_fork_prefix_snapshot(path: &Path, expected_trunk: &str, expected_turn_id: &str) -> Result<ForkPrefixSnapshot, String> {
    let lm = std::fs::symlink_metadata(path).map_err(|e| format!("stat fork prefix snapshot '{}': {e}", path.display()))?;
    if !lm.file_type().is_file() || lm.len() > MAX_FORK_PREFIX_SNAPSHOT_BYTES as u64 {
        return Err(format!("invalid fork prefix snapshot '{}'", path.display()));
    }
    let mut buf = Vec::new();
    std::fs::File::open(path).map_err(|e| format!("open fork prefix snapshot '{}': {e}", path.display()))?
        .take(MAX_FORK_PREFIX_SNAPSHOT_BYTES as u64 + 1).read_to_end(&mut buf)
        .map_err(|e| format!("read fork prefix snapshot '{}': {e}", path.display()))?;
    if buf.len() > MAX_FORK_PREFIX_SNAPSHOT_BYTES {
        return Err(format!("fork prefix snapshot '{}' exceeds limit", path.display()));
    }
    let snap: ForkPrefixSnapshot = serde_json::from_slice(&buf)
        .map_err(|e| format!("decode fork prefix snapshot '{}': {e}", path.display()))?;
    if snap.version != FORK_PREFIX_SNAPSHOT_VERSION
        || !snap.trunk.eq_ignore_ascii_case(strip_agent_prefix(expected_trunk).trim())
        || snap.turn_id != expected_turn_id.trim()
    {
        return Err(format!("fork prefix snapshot '{}' identity mismatch", path.display()));
    }
    Ok(snap)
}

pub(crate) fn load_fork_prefix_snapshot_for_actor(actor: Option<&Actor>) -> Option<ForkPrefixSnapshot> {
    let path = std::env::var(ENV_FORK_PREFIX_PATH).ok().and_then(|v| trimmed(Some(&v)))?;
    let trunk = std::env::var(ENV_FORK_OF).ok().and_then(|v| trimmed(Some(&v)))
        .or_else(|| actor.and_then(fork_parent_of_actor))?;
    let turn_id = std::env::var(ENV_FORK_TURN_ID).ok().and_then(|v| trimmed(Some(&v)))
        .or_else(|| actor.and_then(|a| trimmed(a.meta.get(META_FORKED_FROM_TURN_ID).and_then(Value::as_str))))?;
    load_fork_prefix_snapshot(Path::new(&path), &trunk, &turn_id).ok()
}

fn env_flag_true(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

pub(crate) fn read_only_fork_env_branch() -> Option<String> {
    env_flag_true(ENV_FORK_READ_ONLY).then(|| {
        std::env::var(ENV_FORK_ORIGIN_THREAD)
            .ok()
            .and_then(|v| trimmed(Some(&v)))
            .unwrap_or_default()
    })
}

/// Formats the tail-only `/btw` boundary reminder appended after the wake/user message so
/// `system_prompt`, `tool_specs`, and prior turns stay byte-identical for prompt-cache reuse.
pub fn format_side_question_boundary(branch_id: &str) -> String {
    let bid = branch_id.trim();
    format!(
        "{SIDE_QUESTION_BOUNDARY_TAG} This is an isolated, read-only /btw side-question turn on \
         thread '{bid}'. Answer ONLY this side question; do NOT continue, resume, or mutate parent \
         tasks or work. Use only read-only inspection tools (for example \
         store_conversation(thread_id=\"{bid}\", include_ancestors=true) for parent context up to \
         the fork cutoff). All mutating, shell, task-edit, spawn, send, and interactive approval \
         or input tools are blocked. Reply strictly via \
         store_reply(thread_id=\"{bid}\", body=..., waiting_on=[]) with no `to`, `node_id`, \
         `channel`, or `store`."
    )
}

fn is_absent_or_empty_str(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(_) => false,
    }
}

fn is_absent_or_empty_array(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::Array(a)) => a.is_empty(),
        Some(_) => false,
    }
}

/// Fail-closed tool-call guard for read-only `/btw` side-question turns.
/// Permits `DoorClass::Read` inspection tools (excluding interactive `get_input`,
/// `request_tool_access`, and `wait` with `commands`) plus `store_reply` scoped strictly to
/// `branch_id` with empty `waiting_on` and no cross-thread/cross-store routing fields.
pub fn check_side_question_tool_call(
    branch_id: &str,
    tool_name: &str,
    door: DoorClass,
    args: &Value,
) -> Result<(), String> {
    let name = tool_name.trim();
    let bid = branch_id.trim();
    let deny = |why: &str| {
        Err(format!("read-only /btw side-question turn denied tool '{name}': {why}"))
    };
    if name == "store_reply" {
        if bid.is_empty() {
            return deny("missing side-question branch_id");
        }
        let Some(obj) = args.as_object() else {
            return deny("store_reply arguments must be an object");
        };
        let tid = obj.get("thread_id").and_then(Value::as_str).map(str::trim).unwrap_or("");
        if tid != bid {
            return deny(&format!("store_reply must target strictly thread_id='{bid}'"));
        }
        if !is_absent_or_empty_array(obj.get("waiting_on")) {
            return deny("store_reply waiting_on must be empty");
        }
        if !is_absent_or_empty_array(obj.get("to")) {
            return deny("store_reply to must be empty");
        }
        if !is_absent_or_empty_str(obj.get("node_id"))
            || !is_absent_or_empty_str(obj.get("channel"))
        {
            return deny("store_reply may not set node_id or channel");
        }
        let store_ok = match obj.get("store") {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.trim().is_empty() || s.trim() == DEFAULT_STORE_ALIAS,
            Some(_) => false,
        };
        if !store_ok {
            return deny("store_reply may not target another store");
        }
        if !matches!(obj.get("side_question"), None | Some(Value::Null) | Some(Value::Bool(false)))
            || !is_absent_or_empty_str(obj.get("branch_id"))
            || !is_absent_or_empty_array(obj.get("attachments"))
        {
            return deny("store_reply may not set side_question, branch_id, or attachments");
        }
        return Ok(());
    }
    if matches!(name, "get_input" | "request_tool_access") {
        return deny("interactive input and approval tools are disabled");
    }
    if door != DoorClass::Read {
        return deny(&format!("only read-only tools are permitted (got door={})", door.as_str()));
    }
    if name == "wait" && !is_absent_or_empty_array(args.get("commands")) {
        return deny("wait commands are disabled");
    }
    Ok(())
}

fn fork_header_thread(payload: &Value) -> Option<String> {
    let first = payload.get("user_input").and_then(Value::as_str)?.trim_start().lines().next()?;
    let rest = first.strip_prefix(FORK_WAKE_PREFIX)?;
    rest.split_whitespace().find_map(|tok| trimmed(tok.strip_prefix("thread=")))
}

pub(crate) fn side_question_thread_for_payload(store: &Store, payload: &Value) -> Option<String> {
    extract_turn_active_threads(store, payload)
        .into_iter()
        .find(|t| is_side_question_branch_id(store, t))
}

fn resolve_turn_side_question_thread(
    store: &Store,
    bare: &str,
    payload: &Value,
    is_inproc_child: bool,
) -> Option<String> {
    if !is_inproc_child {
        if let Some(bid) = read_only_fork_env_branch() {
            return Some(bid);
        }
    }
    let actor = actor_get(store, bare).ok().flatten();
    if let Some(ref a) = actor {
        if a.meta.get(META_FORK_READ_ONLY).and_then(Value::as_bool) == Some(true) {
            return Some(
                trimmed(a.meta.get(META_FORK_ORIGIN_THREAD).and_then(Value::as_str))
                    .unwrap_or_default(),
            );
        }
    }
    let is_fork = (!is_inproc_child && is_fork_process_env())
        || actor.as_ref().is_some_and(is_fork_actor);
    if !is_inproc_child {
        if let Some(ot) = std::env::var(ENV_FORK_ORIGIN_THREAD).ok().and_then(|v| trimmed(Some(&v))) {
            if is_side_question_branch_id(store, &ot) {
                return Some(ot);
            }
        }
    }
    side_question_thread_for_payload(store, payload).or_else(|| {
        is_fork
            .then(|| fork_header_thread(payload))
            .flatten()
            .filter(|t| is_side_question_branch_id(store, t))
    })
}

#[derive(Clone, Debug)]
struct SideQuestionTurn {
    branch_id: String,
    reminder_injected: bool,
}

/// Shared per-actor `/btw` side-question turn state installed once in [`Context::extensions`].
#[derive(Clone, Default)]
pub(crate) struct SideQuestionGuard {
    active: Arc<Mutex<BTreeMap<String, SideQuestionTurn>>>,
}

impl SideQuestionGuard {
    pub(crate) fn active_branch(&self, actor_id: &str) -> Option<String> {
        let key = agent_principal(actor_id);
        impromptu_core::lock_or_recover(&self.active)
            .get(&key)
            .map(|t| t.branch_id.clone())
    }

    pub(crate) fn active_for_ctx(ctx: Option<&Context>, fallback: &str) -> Option<String> {
        let is_child = ctx.is_some_and(|c| c.trusted().contains_key("spawn_id"));
        let bare = guard_actor_bare(ctx, fallback);
        ctx.and_then(|c| c.extensions.get::<Self>())
            .and_then(|g| g.active_branch(&bare))
            .or_else(|| (!is_child).then(read_only_fork_env_branch).flatten())
    }

    fn set(&self, bare: &str, turn: Option<SideQuestionTurn>) {
        let key = agent_principal(bare);
        let mut map = impromptu_core::lock_or_recover(&self.active);
        match turn {
            Some(t) => { map.insert(key, t); }
            None => { map.remove(&key); }
        }
    }

    fn take_pending_reminder(&self, bare: &str) -> Option<String> {
        let key = agent_principal(bare);
        let mut map = impromptu_core::lock_or_recover(&self.active);
        let entry = map.get_mut(&key)?;
        if entry.reminder_injected {
            return None;
        }
        entry.reminder_injected = true;
        Some(entry.branch_id.clone())
    }
}

fn guard_actor_bare(ctx: Option<&Context>, fallback: &str) -> String {
    let from_ctx = ctx.and_then(|c| {
        let t = c.trusted();
        t.get("spawn_id")
            .or_else(|| t.get("principal"))
            .and_then(Value::as_str)
            .and_then(|s| trimmed(Some(s)))
    });
    strip_agent_prefix(from_ctx.as_deref().unwrap_or(fallback)).trim().to_string()
}

fn lookup_tool_door_fail_closed(ctx: Option<&Context>, name: &str) -> DoorClass {
    ctx.and_then(|c| c.funcs.iter().find(|f| f.is_tool() && f.name == name))
        .map_or(DoorClass::TwoWay, FuncToolExt::door)
}

struct SideQuestionAuthorizer {
    inner: Arc<dyn ToolAuthorizer>,
    guard: SideQuestionGuard,
    actor_bare: String,
}

impl ToolAuthorizer for SideQuestionAuthorizer {
    fn filter_tool_names(&self, s: &TurnState, d: &BTreeMap<String, DoorClass>) -> Option<Vec<String>> {
        self.inner.filter_tool_names(s, d)
    }
    fn filter_visible_tool_names(&self, s: &TurnState, d: &BTreeMap<String, DoorClass>) -> Option<Vec<String>> {
        self.inner.filter_visible_tool_names(s, d)
    }
    fn check_call<'a>(&'a self, s: &'a TurnState, c: &'a ToolCall, d: DoorClass) -> RefFut<'a, Result<(), String>> {
        if let Some(bid) = self.guard.active_branch(&self.actor_bare).or_else(read_only_fork_env_branch) {
            if let Err(err) = check_side_question_tool_call(&bid, &c.name, d, &c.args) {
                return Box::pin(async move { Err(err) });
            }
        }
        self.inner.check_call(s, c, d)
    }
    fn check_call_dry_run<'a>(&'a self, s: &'a TurnState, c: &'a ToolCall, d: DoorClass) -> RefFut<'a, Result<(), String>> {
        if let Some(bid) = self.guard.active_branch(&self.actor_bare).or_else(read_only_fork_env_branch) {
            if let Err(err) = check_side_question_tool_call(&bid, &c.name, d, &c.args) {
                return Box::pin(async move { Err(err) });
            }
        }
        self.inner.check_call_dry_run(s, c, d)
    }
}

pub(crate) fn wrap_side_question_authorizer(ctx: &mut Context, guard: &SideQuestionGuard, principal: &str) {
    if let Some(existing) = ctx.extensions.get::<Arc<dyn ToolAuthorizer>>() {
        let wrapped: Arc<dyn ToolAuthorizer> = Arc::new(SideQuestionAuthorizer {
            inner: Arc::clone(&existing),
            guard: guard.clone(),
            actor_bare: strip_agent_prefix(principal).trim().to_string(),
        });
        ctx.extensions.insert(wrapped);
    }
}

async fn handle_side_question_guard(
    guard: SideQuestionGuard,
    default_store: Store,
    fallback: String,
    inp: Input,
) -> Result<Output, String> {
    let ctx = inp.ctx.as_deref();
    let is_child = ctx.is_some_and(|c| c.trusted().contains_key("spawn_id"));
    let bare = guard_actor_bare(ctx, &fallback);
    if bare.is_empty() {
        return Ok(Output::default());
    }
    match inp.event.kind.as_str() {
        "turn.start" => {
            let store = ctx
                .and_then(|c| c.extensions.get::<impromptu_store::AttachedStore>())
                .map_or(default_store, |a| a.store.clone());
            let pl = inp.event.payload.clone();
            let bare_c = bare.clone();
            let found = tokio::task::spawn_blocking(move || {
                resolve_turn_side_question_thread(&store, &bare_c, &pl, is_child)
            })
            .await
            .map_err(|e| format!("side-question guard lookup failed: {e}"))?;
            let turn = found.map(|branch_id| {
                let boundary = format_side_question_boundary(&branch_id);
                let already = inp
                    .event
                    .payload
                    .get("user_input")
                    .and_then(Value::as_str)
                    .is_some_and(|u| u.trim_end().ends_with(&boundary));
                SideQuestionTurn { branch_id, reminder_injected: already }
            });
            guard.set(&bare, turn);
            Ok(Output::default())
        }
        "step.start" => {
            let Some(bid) = guard.take_pending_reminder(&bare) else {
                return Ok(Output::default());
            };
            Ok(Output::default().with_patch(StatePatch {
                append_messages: vec![Message::user(format_side_question_boundary(&bid))],
                ..Default::default()
            }))
        }
        "step.done" => {
            if env_flag_true("IMP_HEADLESS") {
                return Ok(Output::default());
            }
            let Some(bid) = guard
                .active_branch(&bare)
                .or_else(|| (!is_child).then(read_only_fork_env_branch).flatten())
            else {
                return Ok(Output::default());
            };
            let Some(c) = ctx else { return Ok(Output::default()); };
            let Some(auth) = c.extensions.get::<Arc<dyn ToolAuthorizer>>() else {
                return Ok(Output::default());
            };
            let calls_val = inp
                .event
                .payload
                .get("calls")
                .or_else(|| inp.event.payload.pointer("/reply/calls"))
                .and_then(Value::as_array);
            let Some(calls) = calls_val else { return Ok(Output::default()); };
            let st = c.turn_state();
            for raw in calls {
                let Ok(tc) = serde_json::from_value::<ToolCall>(raw.clone()) else { continue };
                let door = lookup_tool_door_fail_closed(Some(c), &tc.name);
                let Err(deny) = check_side_question_tool_call(&bid, &tc.name, door, &tc.args) else {
                    continue;
                };
                if let Err(reason) = auth.check_call_dry_run(&st, &tc, door).await {
                    if reason.contains("interactive confirmation")
                        || reason.contains("explicit confirmation")
                    {
                        return Err(deny);
                    }
                }
            }
            Ok(Output::default())
        }
        "tool.call" => {
            let Some(bid) = guard
                .active_branch(&bare)
                .or_else(|| (!is_child).then(read_only_fork_env_branch).flatten())
            else {
                return Ok(Output::default());
            };
            let name = inp.event.payload.get("name").and_then(Value::as_str).unwrap_or("");
            let args = inp.event.payload.get("args").unwrap_or(&Value::Null);
            let door = lookup_tool_door_fail_closed(ctx, name);
            check_side_question_tool_call(&bid, name, door, args)?;
            Ok(Output::default())
        }
        "turn.error" | "turn.done" => {
            guard.set(&bare, None);
            Ok(Output::default())
        }
        _ => Ok(Output::default()),
    }
}

/// Idempotently installs the fail-closed `/btw` side-question read-only guard on `ctx`.
pub(crate) fn install_side_question_guard(
    ctx: &mut Context,
    store: Store,
    fallback_principal: &str,
) -> SideQuestionGuard {
    if let Some(existing) = ctx.extensions.get::<SideQuestionGuard>() {
        return (*existing).clone();
    }
    let guard = SideQuestionGuard::default();
    ctx.extensions.insert(guard.clone());
    let g = guard.clone();
    let fb = fallback_principal.to_string();
    ctx.func(
        Func::on(
            "actor_bridge.side_question_guard",
            ["turn.start", "step.start", "step.done", "tool.call", "turn.error", "turn.done"],
            move |inp, _| {
                handle_side_question_guard(g.clone(), store.clone(), fb.clone(), inp)
            },
        )
        .with_priority(i32::MIN),
    );
    guard
}
