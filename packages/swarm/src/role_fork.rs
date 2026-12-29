//! Standing-role ephemeral KV-cache prefix fork (zero Store receipt/inflight nodes).
//!
//! When a standing trunk (`[swarm.pools.<role>]` with `lifecycle = "standing"` and `max_forks > 0`)
//! is mid-turn on thread A and a wake arrives on disjoint thread B, [`RoleForkCoordinator`] spawns
//! a one-shot ephemeral `proc://` fork (`--fork <TAPE@TURN_ID>`) sharing the trunk's byte-exact
//! `system + tools + turns[0..k]` [`ForkPrefixSnapshot`]. Failed forks and queued same-thread
//! follow-ups replay directly to the trunk via `wake.deliver`.

mod side_question;
mod snapshot;

pub use side_question::{
    check_side_question_tool_call, check_side_question_tool_call_for_store,
    format_side_question_boundary,
};
pub(crate) use side_question::{
    install_side_question_guard, side_question_thread_for_payload, wrap_side_question_authorizer,
    SideQuestionGuard,
};
pub use snapshot::{
    derive_state_home_from_tape_path, fork_prefix_partition_dir, fork_prefix_snapshot_path,
    fork_prefix_snapshot_path_for_partition, load_fork_prefix_snapshot,
    load_fork_prefix_snapshot_for_partition, record_actor_turn_checkpoint,
    record_actor_turn_checkpoint_for_partition, resolve_committed_turn_id,
    resolve_partition_prefix_path, resolve_partition_tape_path, write_fork_prefix_snapshot,
    write_fork_prefix_snapshot_for_partition, ForkPrefixSnapshot, TurnCheckpoint,
};
pub(crate) use snapshot::{
    collect_turn_start_appended_messages, extract_turn_tape_parent_node, extract_turn_tape_pointers,
    load_fork_prefix_snapshot_for_actor, persist_turn_done_checkpoint,
    record_actor_turn_checkpoint_inner, resolve_partition_state_root, PartitionCheckpointCtx,
};
use snapshot::{normalize_checkpoint_tape_input, safe_slug, verify_committed_checkpoint};

use crate::activity::{
    parse_user_input_json, resolve_thread_root_id, ActivityPhase, META_ACTIVE_NODE,
    META_ACTIVE_NODES, META_ACTIVE_PHASE, META_ACTIVE_SINCE_MS, META_ACTIVE_THREAD,
    META_ACTIVE_TURN, META_ACTIVE_TURN_STARTED_MS, META_ACTIVE_WAKE_SEQ,
};
use crate::actors::{
    actor_get, is_ephemeral_actor, is_retired_actor, is_standing_lifecycle_tag,
    mark_actor_retired_as, strip_agent_prefix, Actor, META_LIFECYCLE, TAG_ACTOR, TAG_AGENT,
    TAG_EPHEMERAL, TAG_OFFLINE, TAG_PREFIX_MODEL, TAG_PREFIX_ROLE, TAG_RETIRED, TAG_USER_CREATED,
};
use crate::attention_cap::EVENT_WAKE_DELIVER;
use crate::checkpoint::CheckpointPartition;
use crate::conversation::is_side_question_branch_id;
use crate::edges::is_urgent_event;
use crate::process::{opt_trimmed as trimmed, ENV_ORIGIN_STORE_ALIAS, ENV_ORIGIN_STORE_UID};
pub use crate::process::{
    ENV_FORK_OF, ENV_FORK_ORIGIN_THREAD, ENV_FORK_PREFIX_PATH, ENV_FORK_PRINCIPAL,
    ENV_FORK_READ_ONLY, ENV_FORK_TURN_ID,
};
use crate::role_pool::{parse_role_pools_from_root, RoleLifecycle, RolePoolConfig, MAX_ENV_PROMPT_BYTES};
use crate::spawn::{parse_emit_scheme, AgentSpawnArgs, ChildExitInfo, ChildSpec, SpawnHandle, PROC_SCHEME, STDIO_SCHEME};
use crate::wake_router::{is_auto_audit_feedback, is_automated_feedback_label, WAKE_REASON_FEEDBACK_PROMOTED};
use crate::wake_router_mode::strip_prefix_ci;
use crate::local_io::load_config_json;
use impromptu_core::pkg::runtime::match_role_iter;
use impromptu_core::Context;
use impromptu_core::state::{Caller, Node, StoreEvent};
use crate::store_host::{ctx_has_turn_resolver, ctx_swarm_store_host};
use impromptu_core::state::{
    build_wake_origin_for_profile, parse_trusted_stores_map, truncate_preview_chars,
    trusted_stores_primary_alias, AttachedBackend, StoreBackend, StoreBackendExt,
    StoreProfile, WakeOriginContext, DEFAULT_STORE_ALIAS, STORE_PRINCIPAL, TRUSTED_TURN_STORE,
};
use impromptu_core::tool::{ContextToolExt, TrustedConfig};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
const MAX_SETTLED_SEQS_PER_STORE: usize = 256;
const MAX_SETTLED_SEQS_TOTAL: usize = 2048;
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
    pub store_alias: String,
    pub trunk_canonical: String,
    pub trunk_bare: String,
    pub completed_wake: Option<StoreEvent>,
    pub recovery_wake: Option<StoreEvent>,
    pub queued_followups: Vec<StoreEvent>,
}

/// Host-derived Store attachment context for [`RoleForkCoordinator::route_wake_for_store`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkStoreContext {
    pub store_alias: String,
    pub store_uid: String,
    pub primary: bool,
    pub profile: StoreProfile,
    pub origin_remote: bool,
    pub acl_hash: String,
    pub state_root: Option<PathBuf>,
    /// Optional host-configured Store target path/URI for non-primary `proc://` fork spawning when
    /// `store.path()` is absent (never persisted to Shared Store actor nodes).
    pub store_target: Option<String>,
}

impl Default for ForkStoreContext {
    fn default() -> Self {
        Self {
            store_alias: DEFAULT_STORE_ALIAS.to_string(),
            store_uid: String::new(),
            primary: true,
            profile: StoreProfile::Personal,
            origin_remote: false,
            acl_hash: String::new(),
            state_root: None,
            store_target: None,
        }
    }
}

impl ForkStoreContext {
    /// Returns the effective [`StoreProfile`], clamping non-primary attachments to `Shared`.
    pub const fn effective_profile(&self) -> StoreProfile {
        if self.primary { self.profile } else { StoreProfile::Shared }
    }

    /// Returns `true` when this Store attachment is shared or non-primary.
    pub const fn is_shared(&self) -> bool {
        matches!(self.effective_profile(), StoreProfile::Shared)
    }

    /// Validates `store_alias` and `acl_hash` and returns `Ok(Some(partition))` for every
    /// non-default (shared, non-primary, or non-default-ACL) partition.
    pub fn partition(&self) -> Result<Option<CheckpointPartition>, String> {
        let tier = if self.is_shared() {
            TrustedConfig::TRUST_TIER_SHARED
        } else {
            TrustedConfig::TRUST_TIER_OWNER
        };
        let (alias, tier, acl) =
            TrustedConfig::validate_partition(&self.store_alias, tier, &self.acl_hash)?;
        if tier == TrustedConfig::TRUST_TIER_OWNER && acl == TrustedConfig::DEFAULT_ACL_HASH {
            Ok(None)
        } else {
            Ok(Some(CheckpointPartition {
                store_alias: alias,
                trust_tier: tier.to_string(),
                acl_hash: acl,
            }))
        }
    }

    fn from_spawn_default(spawn: &SpawnHandle) -> Self {
        let Some(base) = spawn.base_context() else {
            return Self::default();
        };
        let trusted = base.trusted();
        let Some(map) = parse_trusted_stores_map(Some(&trusted), false).ok().flatten() else {
            return Self::default();
        };
        let Some(alias) = trusted_stores_primary_alias(map)
            .ok()
            .flatten()
            .or_else(|| map.keys().next().map(String::as_str))
        else {
            return Self::default();
        };
        let Some(entry) = map.get(alias).and_then(Value::as_object) else {
            return Self::default();
        };
        let primary = entry.get("primary").and_then(Value::as_bool).unwrap_or(true);
        let origin_remote = entry.get("remote").and_then(Value::as_bool).unwrap_or(false);
        let profile = if !primary {
            StoreProfile::Shared
        } else {
            match entry.get("profile") {
                Some(Value::String(p)) => StoreProfile::parse(p).unwrap_or(StoreProfile::Shared),
                None | Some(Value::Null) => {
                    if origin_remote { StoreProfile::Shared } else { StoreProfile::Personal }
                }
                Some(_) => StoreProfile::Shared,
            }
        };
        let store_uid = trimmed(entry.get("store_uid").and_then(Value::as_str)).unwrap_or_default();
        Self {
            store_alias: alias.to_string(),
            store_uid,
            primary,
            profile,
            origin_remote,
            ..Self::default()
        }
    }
}

/// Request bundle for [`RoleForkCoordinator::route_wake_for_store`].
pub struct ForkWakeRequest<'a> {
    pub store: &'a Arc<dyn StoreBackend>,
    pub spawn: &'a SpawnHandle,
    pub target: &'a str,
    pub event: &'a StoreEvent,
    pub mid_turn_hint: Option<bool>,
    pub now_ms: i64,
    pub store_ctx: &'a ForkStoreContext,
}

/// Stamps canonical replay routing metadata (including `store_alias`) onto a
/// `FORK_FOLLOWUP_SOURCE` or `FORK_RECOVERY_SOURCE` wake payload.
pub(crate) fn stamp_fork_replay_payload(
    payload: &mut Value,
    source: &str,
    target: &str,
    store_alias: &str,
    orig_seq: u64,
) {
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("source".into(), json!(source));
        obj.insert("target".into(), json!(target));
        obj.insert("store_alias".into(), json!(norm_alias(store_alias)));
        if orig_seq > 0 {
            obj.insert(META_RECOVERED_WAKE_SEQ.into(), json!(orig_seq));
        }
    }
}

fn norm_alias(store_alias: &str) -> &str {
    let t = store_alias.trim();
    if t.is_empty() { DEFAULT_STORE_ALIAS } else { t }
}

type ForkSeqKey = (String, String, u64);
type ForkActorKey = (String, String);
type ForkSessionKey = (String, String, Option<String>);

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
    store_alias: String,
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
    tape_key: String,
    prefix_path: Option<String>,
    session_id: Option<String>,
}

impl VerifiedCheckpoint {
    fn matches_local(&self, local: &LocalTapeSession, pctx: Option<PartitionCheckpointCtx<'_>>) -> bool {
        if local.session_id.as_deref().is_some_and(|s| self.session_id.as_deref() != Some(s)) {
            return false;
        }
        match local.tape_path.as_deref() {
            None => true,
            Some(lp) => match pctx {
                Some(pc) => {
                    normalize_checkpoint_tape_input(lp, pc.partition, pc.state_root).as_deref()
                        == Some(self.tape_key.as_str())
                }
                None => lp == self.tape_key,
            },
        }
    }
}

#[derive(Default)]
struct ForkState {
    counter: u64,
    active: BTreeMap<String, ActiveFork>,
    pending_launches: BTreeMap<String, PendingForkLaunch>,
    /// Bounded FIFO cache of finalized routing decisions keyed by
    /// `(store_alias, trunk_bare, wake_seq)` so the wrapped `StoreWatcher` and `ActorBridge`
    /// control loop agree on every `seq > 0` without colliding across Stores.
    decisions: BTreeMap<ForkSeqKey, WakeForkDecision>,
    decision_order: VecDeque<ForkSeqKey>,
    local_threads: BTreeMap<ForkActorKey, BTreeSet<String>>,
    local_turn_epochs: BTreeMap<ForkActorKey, u64>,
    local_sessions: BTreeMap<ForkSessionKey, LocalTapeSession>,
    hydrated: BTreeSet<String>,
    trunk_ackers: BTreeMap<ForkActorKey, TrunkWakeAckFn>,
    orphan_monitors: BTreeSet<ForkSeqKey>,
    /// Forks pruned from `active` after `Spawn` dropped them from `running` but before
    /// `finalize_fork_exit` runs, so completion/recovery and cursor ack are never dropped.
    awaiting_exit: BTreeMap<String, ActiveFork>,
    /// Seqs removed from `active` by `finalize_fork_exit` whose durable completion/recovery write
    /// has not yet completed via `ack_trunk_wake`, keyed by `(store_alias, trunk_bare, wake_seq)`.
    pending_exit_seqs: BTreeSet<ForkSeqKey>,
    /// Bounded set of fork-owned seqs durably settled via `ack_trunk_wake`, keyed by
    /// `(store_alias, trunk_bare, wake_seq)`.
    settled_seqs: BTreeSet<ForkSeqKey>,
    settled_order: VecDeque<ForkSeqKey>,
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
    fn lookup_decision(
        &self,
        store_alias: &str,
        trunk_bare: &str,
        seq: u64,
    ) -> Option<WakeForkDecision> {
        if seq == 0 || trunk_bare.is_empty() {
            return None;
        }
        let alias = norm_alias(store_alias);
        if let Some(cached) =
            self.decisions.get(&(alias.to_string(), trunk_bare.to_string(), seq))
        {
            return Some(cached.clone());
        }
        // Keep wakes owned by a live (non-spawning) fork suppressed even after FIFO eviction;
        // in-flight spawns are omitted so callers wait on `route_lock` for the final outcome.
        for (fp, af) in &self.active {
            if af.store_alias != alias || af.trunk_bare != trunk_bare || af.spawning {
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

    fn record_decision(
        &mut self,
        store_alias: &str,
        trunk_bare: &str,
        seq: u64,
        decision: WakeForkDecision,
    ) {
        if seq == 0 || trunk_bare.is_empty() {
            return;
        }
        let key = (norm_alias(store_alias).to_string(), trunk_bare.to_string(), seq);
        if self.decisions.insert(key.clone(), decision).is_none() {
            self.decision_order.push_back(key);
            while self.decision_order.len() > MAX_DECISION_CACHE {
                if let Some(old) = self.decision_order.pop_front() {
                    self.decisions.remove(&old);
                }
            }
        }
    }

    fn record_settled(&mut self, key: ForkSeqKey) {
        if !self.settled_seqs.insert(key.clone()) {
            return;
        }
        let alias = key.0.clone();
        self.settled_order.push_back(key);
        let mut store_count = self.settled_order.iter().filter(|k| k.0 == alias).count();
        while store_count > MAX_SETTLED_SEQS_PER_STORE {
            if let Some(pos) = self.settled_order.iter().position(|k| k.0 == alias) {
                if let Some(old) = self.settled_order.remove(pos) {
                    self.settled_seqs.remove(&old);
                }
                store_count -= 1;
            } else {
                break;
            }
        }
        while self.settled_order.len() > MAX_SETTLED_SEQS_TOTAL {
            if let Some(old) = self.settled_order.pop_front() {
                self.settled_seqs.remove(&old);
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
                    af.store_alias.clone(),
                    af.trunk_bare.clone(),
                    af.wake.seq,
                    WakeForkDecision::Forked {
                        fork_principal: self.fork_principal.clone(),
                        forked_from_turn_id: af.forked_from_turn_id.clone(),
                        origin_thread: af.origin_thread.clone(),
                    },
                )
            });
            if let Some((alias, tb, seq, decision)) = launched {
                st.record_decision(&alias, &tb, seq, decision);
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
    pub(crate) fn set_trunk_wake_acker(&self, store_alias: &str, trunk: &str, acker: TrunkWakeAckFn) {
        let tb = strip_agent_prefix(trunk).trim().to_string();
        if !tb.is_empty() {
            self.lock().trunk_ackers.insert((norm_alias(store_alias).to_string(), tb), acker);
        }
    }
    pub(crate) fn ack_trunk_wake(&self, store_alias: &str, trunk: &str, seq: u64) {
        if seq == 0 {
            return;
        }
        let alias = norm_alias(store_alias).to_string();
        let tb = strip_agent_prefix(trunk).trim().to_string();
        let acker = {
            let mut st = self.lock();
            if !tb.is_empty() {
                let key = (alias.clone(), tb.clone(), seq);
                st.pending_exit_seqs.remove(&key);
                st.record_settled(key);
            }
            st.trunk_ackers.get(&(alias, tb)).cloned()
        };
        if let Some(f) = acker {
            f(seq);
        }
    }
    pub(crate) fn is_seq_settled(&self, store_alias: &str, trunk: &str, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        let tb = strip_agent_prefix(trunk).trim();
        self.lock()
            .settled_seqs
            .contains(&(norm_alias(store_alias).to_string(), tb.to_string(), seq))
    }
    pub(crate) fn is_seq_in_flight(&self, store_alias: &str, trunk: &str, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        let alias = norm_alias(store_alias);
        let tb = strip_agent_prefix(trunk).trim();
        let key = (alias.to_string(), tb.to_string(), seq);
        let st = self.lock();
        st.orphan_monitors.contains(&key)
            || st.pending_exit_seqs.contains(&key)
            || st.active.values().chain(st.awaiting_exit.values()).any(|af| {
                af.store_alias == alias
                    && af.trunk_bare == tb
                    && (af.wake.seq == seq || af.queued_followups.iter().any(|fu| fu.seq == seq))
            })
    }
    pub(crate) fn claim_orphan_monitor(&self, store_alias: &str, trunk: &str, seq: u64) -> bool {
        let tb = strip_agent_prefix(trunk).trim().to_string();
        if tb.is_empty() || seq == 0 {
            return false;
        }
        let key = (norm_alias(store_alias).to_string(), tb, seq);
        let mut st = self.lock();
        !st.settled_seqs.contains(&key)
            && !st.pending_exit_seqs.contains(&key)
            && st.orphan_monitors.insert(key)
    }
    pub(crate) fn finish_orphan_monitor(&self, store_alias: &str, trunk: &str, seq: u64) {
        let tb = strip_agent_prefix(trunk).trim().to_string();
        if !tb.is_empty() && seq > 0 {
            self.lock().orphan_monitors.remove(&(norm_alias(store_alias).to_string(), tb, seq));
        }
    }
    pub fn take_pending_launch(&self, p: &str) -> Option<PendingForkLaunch> {
        self.lock().pending_launches.remove(strip_agent_prefix(p).trim())
    }
    pub fn claim_first_turn_hydration(&self, a: &str) -> bool {
        self.lock().hydrated.insert(strip_agent_prefix(a).trim().to_string())
    }
    pub fn set_local_active_threads(&self, actor: &str, threads: BTreeSet<String>) {
        self.set_local_active_threads_for_store(DEFAULT_STORE_ALIAS, actor, threads);
    }
    pub fn set_local_active_threads_for_store(
        &self,
        store_alias: &str,
        actor: &str,
        threads: BTreeSet<String>,
    ) {
        let k = (norm_alias(store_alias).to_string(), strip_agent_prefix(actor).trim().to_string());
        let mut st = self.lock();
        if threads.is_empty() { st.local_threads.remove(&k); } else { st.local_threads.insert(k, threads); }
    }
    pub fn clear_local_active_threads(&self, actor: &str) {
        self.clear_local_active_threads_for_store(DEFAULT_STORE_ALIAS, actor);
    }
    pub fn clear_local_active_threads_for_store(&self, store_alias: &str, actor: &str) {
        let k = (norm_alias(store_alias).to_string(), strip_agent_prefix(actor).trim().to_string());
        let mut st = self.lock();
        st.local_threads.remove(&k);
        let epoch = st.local_turn_epochs.entry(k).or_insert(0);
        *epoch = epoch.wrapping_add(1);
    }
    pub(crate) fn reset_local_actor_state(&self, actor: &str) {
        let bare = strip_agent_prefix(actor).trim();
        let mut st = self.lock();
        st.local_threads.retain(|k, _| k.1 != bare);
        for (k, epoch) in &mut st.local_turn_epochs {
            if k.1 == bare {
                *epoch = epoch.wrapping_add(1);
            }
        }
        st.local_sessions.retain(|k, _| k.1 != bare);
    }
    pub(crate) fn add_local_active_threads(
        &self,
        store_alias: &str,
        actor: &str,
        threads: BTreeSet<String>,
    ) {
        if threads.is_empty() {
            return;
        }
        let k = (norm_alias(store_alias).to_string(), strip_agent_prefix(actor).trim().to_string());
        self.lock().local_threads.entry(k).or_default().extend(threads);
    }
    pub(crate) fn local_turn_epoch(&self, store_alias: &str, actor: &str) -> u64 {
        let k = (norm_alias(store_alias).to_string(), strip_agent_prefix(actor).trim().to_string());
        self.lock().local_turn_epochs.get(&k).copied().unwrap_or(0)
    }
    pub(crate) fn add_local_active_threads_at(
        &self,
        store_alias: &str,
        actor: &str,
        epoch: u64,
        threads: BTreeSet<String>,
    ) {
        if threads.is_empty() {
            return;
        }
        let k = (norm_alias(store_alias).to_string(), strip_agent_prefix(actor).trim().to_string());
        let mut st = self.lock();
        if st.local_turn_epochs.get(&k).copied().unwrap_or(0) == epoch {
            st.local_threads.entry(k).or_default().extend(threads);
        }
    }
    /// Returns an already-finalized decision for `(store_alias, target, seq)` (`seq > 0`) without
    /// waiting on an in-flight spawn or mutating state.
    pub(crate) fn cached_decision(
        &self,
        store_alias: &str,
        target: &str,
        seq: u64,
    ) -> Option<WakeForkDecision> {
        let trunk_bare = strip_agent_prefix(target).trim();
        self.lock().lookup_decision(store_alias, trunk_bare, seq)
    }
    /// Atomically pins `(store_alias, target, seq)` (`seq > 0`) to trunk delivery when the watcher
    /// falls back to delivering directly, returning any earlier or in-flight finalized decision.
    pub(crate) async fn claim_trunk_delivery(
        &self,
        store_alias: &str,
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
        if let Some(existing) = st.lookup_decision(store_alias, trunk_bare, seq) {
            return existing;
        }
        st.record_decision(store_alias, trunk_bare, seq, fallback.clone());
        fallback
    }
    pub(crate) fn set_local_session(
        &self,
        store_alias: &str,
        actor: &str,
        partition_key: Option<&str>,
        session_id: Option<&str>,
        tape_path: Option<&str>,
    ) {
        let k = (
            norm_alias(store_alias).to_string(),
            strip_agent_prefix(actor).trim().to_string(),
            partition_key.map(str::to_string),
        );
        let (session_id, tape_path) = (trimmed(session_id), trimmed(tape_path));
        let mut st = self.lock();
        if session_id.is_some() || tape_path.is_some() {
            st.local_sessions.insert(k, LocalTapeSession { session_id, tape_path });
        } else {
            st.local_sessions.remove(&k);
        }
    }

    pub async fn route_wake(
        &self, store: &Arc<dyn StoreBackend>, spawn: &SpawnHandle, target: &str,
        ev: &StoreEvent, mid_turn_hint: Option<bool>, now_ms: i64,
    ) -> Result<WakeForkDecision, String> {
        let store_ctx = ForkStoreContext::from_spawn_default(spawn);
        self.route_wake_for_store(ForkWakeRequest {
            store,
            spawn,
            target,
            event: ev,
            mid_turn_hint,
            now_ms,
            store_ctx: &store_ctx,
        })
        .await
    }

    /// Routes a `wake.deliver` event scoped to an explicit [`ForkStoreContext`], partitioning
    /// decision caches, active-thread sets, committed-turn checkpoints, and child spawn context.
    pub async fn route_wake_for_store(
        &self,
        req: ForkWakeRequest<'_>,
    ) -> Result<WakeForkDecision, String> {
        let partition = req.store_ctx.partition()?;
        let trunk_bare = strip_agent_prefix(req.target).trim().to_string();
        if !self.config.any_enabled() || trunk_bare.is_empty() {
            return Ok(WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::RoleDisabled });
        }
        let alias = req.store_ctx.store_alias.as_str();
        let _route_guard = self.route_lock.lock().await;
        if let Some(cached) = self.lock().lookup_decision(alias, &trunk_bare, req.event.seq) {
            return Ok(cached);
        }
        let decision = self.route_wake_locked(&req, &trunk_bare, partition).await?;
        self.lock().record_decision(alias, &trunk_bare, req.event.seq, decision.clone());
        Ok(decision)
    }

    async fn route_wake_locked(
        &self,
        req: &ForkWakeRequest<'_>,
        trunk_bare: &str,
        partition: Option<CheckpointPartition>,
    ) -> Result<WakeForkDecision, String> {
        let (store, spawn, ev, mid_turn_hint, now_ms, store_ctx) =
            (req.store, req.spawn, req.event, req.mid_turn_hint, req.now_ms, req.store_ctx);
        let store_alias = store_ctx.store_alias.as_str();
        let is_shared = store_ctx.is_shared();
        let cfg = spawn.config();
        let part_state_root = partition.as_ref().map(|_| {
            resolve_partition_state_root(store_ctx.state_root.as_deref(), cfg.state_dir.as_deref())
        });
        let actor_key = (store_alias.to_string(), trunk_bare.to_string());
        let session_key = (
            store_alias.to_string(),
            trunk_bare.to_string(),
            partition.as_ref().map(CheckpointPartition::key),
        );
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
        let local_sess = self.lock().local_sessions.get(&session_key).cloned();
        let (st_c, tb_c, pl_c, ev_actor, cfg_c, wake_seq) = (
            store.clone(), trunk_bare.to_string(), ev.payload.clone(), ev.actor.clone(),
            self.config.clone(), ev.seq,
        );
        let part_c = partition.clone();
        let root_c = part_state_root.clone();
        let need_local_uid =
            store_ctx.store_uid.trim().is_empty() && store_ctx.primary && !store_ctx.origin_remote;
        let (trunk, origin, fallback_thread, persisted, meta_threads, verified, is_side_question, probed_uid) = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let Some(t) = actor_get(st_c.as_ref(), &tb_c)? else {
                return Ok((None, Err(ForkSkipReason::RoleDisabled), None, PersistedForkState::None, BTreeSet::new(), None, false, None));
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
                    None,
                ));
            }
            if is_recovery_src || urgent {
                return Ok((Some(t), Err(ForkSkipReason::InternalWake), None, PersistedForkState::None, BTreeSet::new(), None, false, None));
            }
            let followup_sq = is_followup_src
                && resolve_single_payload_thread(st_c.as_ref(), &pl_c)
                    .is_some_and(|th| is_side_question_branch_id(st_c.as_ref(), &th));
            if is_followup_src && !followup_sq {
                return Ok((Some(t), Err(ForkSkipReason::InternalWake), None, PersistedForkState::None, BTreeSet::new(), None, false, None));
            }
            let orig = if followup_sq {
                let mut stripped = pl_c.clone();
                if let Some(obj) = stripped.as_object_mut() {
                    obj.remove("source");
                }
                let actor_bare = strip_agent_prefix(&ev_actor).trim();
                let trusted_replay_actor = ev_actor == STORE_PRINCIPAL
                    || actor_bare == tb_c
                    || actor_get(st_c.as_ref(), actor_bare)
                        .ok()
                        .flatten()
                        .and_then(|a| fork_parent_of_actor(&a))
                        .is_some_and(|p| strip_agent_prefix(&p).trim() == tb_c);
                let eff_actor = if trusted_replay_actor { STORE_PRINCIPAL } else { ev_actor.as_str() };
                extract_wake_origin(st_c.as_ref(), &stripped, eff_actor)
            } else {
                extract_wake_origin(st_c.as_ref(), &pl_c, &ev_actor)
            };
            let is_sq = orig
                .as_ref()
                .is_ok_and(|(th, _)| is_side_question_branch_id(st_c.as_ref(), th));
            let fb_thread = match &orig {
                Ok((th, _)) => Some(th.clone()),
                Err(_) if is_flywheel_source_reply_wake(st_c.as_ref(), &pl_c) => {
                    resolve_single_payload_thread(st_c.as_ref(), &pl_c)
                }
                Err(_) => None,
            };
            let pstate = inspect_persisted_fork_state(
                st_c.as_ref(),
                &tb_c,
                wake_seq,
                fb_thread.as_deref(),
                now_ms,
            );
            if matches!(pstate, PersistedForkState::Consumed { needs_trunk_record: true }) {
                let _ = crate::activity::record_fork_consumed_wake(st_c.as_ref(), &tb_c, wake_seq, &pl_c);
            }
            let mth = actor_active_threads(st_c.as_ref(), &t);
            let eligible = matches!(pstate, PersistedForkState::None)
                && orig.is_ok()
                && !t.offline
                && !is_retired_actor(&t)
                && !is_ephemeral_actor(&t)
                && !is_fork_actor(&t)
                && cfg_c.is_enabled_for_role(resolve_actor_role(&t).as_deref());
            let pctx = part_c
                .as_ref()
                .zip(root_c.as_deref())
                .map(|(partition, state_root)| PartitionCheckpointCtx { partition, state_root });
            let ckpt = eligible
                .then(|| verify_committed_checkpoint(&t, local_sess.as_ref(), pctx))
                .flatten();
            let uid = (eligible && need_local_uid)
                .then(|| st_c.sync_meta().ok().map(|m| m.store_uid))
                .flatten()
                .filter(|u| !u.trim().is_empty());
            Ok((Some(t), orig, fb_thread, pstate, mth, ckpt, is_sq, uid))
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
            if let Some((fp, af)) = st.active.iter_mut().find(|(_, f)| {
                f.store_alias == store_alias && f.trunk_bare == trunk_bare && &f.origin_thread == ct
            }) {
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
        let has_imp = cfg.can_spawn() && !cfg.imp_binary.as_os_str().is_empty();
        let eff_uid = trimmed(Some(&store_ctx.store_uid)).or(probed_uid).unwrap_or_default();
        let pctx = partition
            .as_ref()
            .zip(part_state_root.as_deref())
            .map(|(partition, state_root)| PartitionCheckpointCtx { partition, state_root });
        let (fork_principal, turn_id, args) = {
            let mut st = self.lock();
            st.prune_exited_active(&running);
            if let Some((fp, af)) = st.active.iter_mut().find(|(_, f)| {
                f.store_alias == store_alias
                    && f.trunk_bare == trunk_bare
                    && f.origin_thread == origin_thread
            }) {
                if af.queued_followups.len() >= MAX_QUEUED_FOLLOWUPS { return skip(ForkSkipReason::MaxForksReached); }
                af.queued_followups.push(ev.clone());
                return Ok(WakeForkDecision::QueuedOnFork { fork_principal: fp.clone(), origin_thread });
            }
            let local_th = st.local_threads.get(&actor_key);
            let trunk_busy = mid_turn_hint.unwrap_or(false) || local_th.is_some_and(|s| !s.is_empty()) || actor_meta_in_turn(&trunk);
            if !(is_side_question || trunk_busy) {
                return skip(ForkSkipReason::TrunkIdle);
            }
            if meta_threads.contains(&origin_thread) || local_th.is_some_and(|s| s.contains(&origin_thread)) {
                return skip(ForkSkipReason::ActiveThreadConflict);
            }
            if st
                .active
                .values()
                .filter(|f| f.store_alias == store_alias && f.trunk_bare == trunk_bare)
                .count()
                >= policy.max_forks
            {
                return skip(ForkSkipReason::MaxForksReached);
            }
            let ckpt = verified.filter(|c| {
                st.local_sessions.get(&session_key).is_none_or(|ls| c.matches_local(ls, pctx))
            });
            let (fork_turn_id, fork_tape_path, fork_prefix_path) = match ckpt {
                Some(c) => (c.turn_id, Some(c.tape_path), c.prefix_path),
                None => {
                    // Fail closed on any set-but-unverified checkpoint and on idle/side-question wakes.
                    if let Some(raw_tid) = trimmed(trunk.meta.get(META_LAST_COMMITTED_TURN_ID).and_then(Value::as_str)) {
                        eprintln!("[role_fork] skipping fork for '{trunk_bare}': checkpoint '{raw_tid}' is unverified or stale for active session/tape");
                        return skip(ForkSkipReason::NoCommittedTurn);
                    }
                    if !trunk_busy || is_side_question { return skip(ForkSkipReason::NoCommittedTurn); }
                    (FRESH_FORK_TURN_ID.to_string(), None, None)
                }
            };
            let Ok(custom_cmd) =
                resolve_fork_command(policy, &trunk, cfg.can_spawn(), has_imp, !is_shared)
            else {
                return skip(ForkSkipReason::UnsupportedRuntime);
            };
            st.counter = st.counter.wrapping_add(1);
            let fp = next_fork_principal(trunk_bare, st.counter);
            let (args, pending) = build_fork_spawn_args(ForkSpawnInput {
                policy,
                trunk: &trunk,
                fork_principal: &fp,
                turn_id: &fork_turn_id,
                tape_path: fork_tape_path.as_deref(),
                prefix_path: fork_prefix_path.as_deref(),
                custom_cmd: custom_cmd.as_deref(),
                origin_thread: &origin_thread,
                origin_node: origin_node.as_deref(),
                read_only: is_side_question,
                wake: ev,
                now_ms,
                store_ctx,
                store_uid: &eff_uid,
                pctx,
                use_partition_state_home: store_ctx.primary
                    || cfg.state_dir.is_none()
                    || cfg.default_env.contains_key("XDG_STATE_HOME"),
            });
            st.pending_launches.insert(fp.clone(), pending);
            st.active.insert(fp.clone(), ActiveFork {
                store_alias: store_alias.to_string(),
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
        let spawn_res = match build_fork_caller_ctx(
            spawn,
            store,
            trunk_bare,
            store_ctx,
            &eff_uid,
            ev,
            partition.as_ref(),
        ) {
            Ok(caller_ctx) => spawn.tool_spawn_with_ctx(args, caller_ctx.as_ref()).await,
            Err(err) => Err(err),
        };
        spawn_guard.armed = false;
        if let Err(err) = spawn_res {
            let orphans = {
                let mut st = self.lock();
                st.pending_launches.remove(&fork_principal);
                st.active.remove(&fork_principal).map(|af| af.queued_followups).unwrap_or_default()
            };
            if !orphans.is_empty() {
                let (st_f, fp, tb, tc, sa, rf) = (
                    store.clone(),
                    fork_principal.clone(),
                    trunk_bare.to_string(),
                    agent_principal(trunk_bare),
                    store_alias.to_string(),
                    self.clone(),
                );
                let _ = tokio::task::spawn_blocking(move || for mut fu in orphans {
                    let orig_seq = fu.seq;
                    stamp_fork_replay_payload(&mut fu.payload, FORK_FOLLOWUP_SOURCE, &tc, &sa, orig_seq);
                    match emit_durable_trunk_wake(st_f.as_ref(), Some(&fp), &tb, &tc, fu.payload) {
                        Ok(_) => rf.ack_trunk_wake(&sa, &tc, orig_seq),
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
        st.local_threads.retain(|k, _| k.1 != bare);
        st.local_turn_epochs.retain(|k, _| k.1 != bare);
        st.local_sessions.retain(|k, _| k.1 != bare);
        let af = st.active.remove(bare).or_else(|| st.awaiting_exit.remove(bare))?;
        if af.wake.seq > 0 {
            st.pending_exit_seqs.insert((af.store_alias.clone(), af.trunk_bare.clone(), af.wake.seq));
        }
        for fu in &af.queued_followups {
            if fu.seq > 0 {
                st.pending_exit_seqs.insert((af.store_alias.clone(), af.trunk_bare.clone(), fu.seq));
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
                store_alias: af.store_alias,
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
    store: &dyn StoreBackend,
    trunk_bare: &str,
    wake_seq: u64,
    origin_thread: Option<&str>,
    now_ms: i64,
) -> PersistedForkState {
    let query = impromptu_core::state::NodeQuery {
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
    store: &dyn StoreBackend,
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

fn is_flywheel_source_reply_wake(store: &dyn StoreBackend, payload: &Value) -> bool {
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

fn resolve_single_payload_thread(store: &dyn StoreBackend, payload: &Value) -> Option<String> {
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
pub(crate) fn is_prioritized_human_wake(store: &dyn StoreBackend, ev: &StoreEvent) -> bool {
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
    store: &dyn StoreBackend,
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
    store: &dyn StoreBackend,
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

fn thread_root(store: &dyn StoreBackend, id: &str) -> String {
    resolve_thread_root_id(store, id).unwrap_or_else(|| id.trim().to_string())
}

fn actor_active_threads(store: &dyn StoreBackend, actor: &Actor) -> BTreeSet<String> {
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
    policy: &RoleForkPolicy,
    trunk: &Actor,
    can_spawn: bool,
    has_imp: bool,
    allow_spec_cmd: bool,
) -> Result<Option<Vec<String>>, ()> {
    if !can_spawn { return Err(()); }
    let spec_cmd = allow_spec_cmd
        .then(|| {
            trunk.spec.get("cmd").and_then(Value::as_array).filter(|a| !a.is_empty())
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>())
        })
        .flatten();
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

fn item_thread(store: &dyn StoreBackend, v: &Value) -> Option<(String, Option<String>)> {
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
pub(crate) fn is_bridged_body(body: &Value) -> bool {
    trimmed(body.get("external_id").and_then(Value::as_str)).is_some()
        || body.get("external").and_then(Value::as_bool) == Some(true)
        || body.get("source").and_then(Value::as_str).is_some_and(is_ext_src)
}
pub(crate) fn node_bridged(n: &Node) -> bool {
    is_bridged_body(&n.body)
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

fn extract_wake_origin(store: &dyn StoreBackend, payload: &Value, wake_actor: &str) -> Result<(String, Option<String>), ForkSkipReason> {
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

pub(crate) fn extract_turn_active_threads(store: &dyn StoreBackend, payload: &Value) -> BTreeSet<String> {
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

fn build_fork_caller_ctx(
    spawn: &SpawnHandle,
    store: &Arc<dyn StoreBackend>,
    trunk_bare: &str,
    store_ctx: &ForkStoreContext,
    store_uid: &str,
    wake: &StoreEvent,
    partition: Option<&CheckpointPartition>,
) -> Result<Option<Context>, String> {
    let eff_profile = store_ctx.effective_profile();
    let is_shared = eff_profile == StoreProfile::Shared;
    if store_ctx.primary
        && !is_shared
        && partition.is_none()
        && store_ctx.store_alias == DEFAULT_STORE_ALIAS
    {
        return Ok(None);
    }
    let alias = &store_ctx.store_alias;
    let mut ctx = spawn.base_context().unwrap_or_default();
    ctx.remove_trusted("spawn_id");
    ctx.remove_trusted(TRUSTED_TURN_STORE);
    let target = trimmed(store_ctx.store_target.as_deref())
        .or_else(|| store.path().map(|p| p.to_string_lossy().into_owned()));
    let existing_stores = {
        let t = ctx.trusted();
        parse_trusted_stores_map(Some(&t), false)?.cloned()
    };
    let mut stores_map = match existing_stores {
        Some(mut map) => {
            let entry = map
                .get_mut(alias)
                .ok_or_else(|| format!("permission denied: unknown origin store '{alias}'"))?
                .as_object_mut()
                .ok_or_else(|| format!("permission denied: malformed trusted store entry '{alias}'"))?;
            if is_shared {
                entry.insert("profile".into(), json!(StoreProfile::Shared.as_str()));
            }
            if entry.get("path").is_none_or(Value::is_null) {
                if let Some(ref p) = target {
                    entry.insert("path".into(), json!(p));
                }
            }
            if !store_uid.is_empty() {
                match trimmed(entry.get("store_uid").and_then(Value::as_str)) {
                    None => {
                        entry.insert("store_uid".into(), json!(store_uid));
                    }
                    Some(existing_uid) if existing_uid != store_uid => {
                        return Err(format!(
                            "permission denied: origin store '{alias}' store_uid mismatches trusted entry"
                        ));
                    }
                    Some(_) => {}
                }
            }
            map
        }
        None => {
            let mut map = Map::new();
            map.insert(
                alias.clone(),
                json!({
                    "principal": agent_principal(trunk_bare),
                    "path": target,
                    "primary": store_ctx.primary,
                    "mode": "rw",
                    "profile": eff_profile.as_str(),
                    "remote": store_ctx.origin_remote,
                    "store_uid": store_uid,
                }),
            );
            map
        }
    };
    if !store_ctx.primary {
        if let Some(entry) = stores_map.get_mut(alias).and_then(Value::as_object_mut) {
            entry.insert("primary".into(), json!(false));
        }
    }
    ctx.set_trusted("stores", Value::Object(stores_map));
    if !ctx_has_turn_resolver(&ctx) {
        let attached = AttachedBackend {
            alias: alias.clone(),
            backend: Arc::clone(store),
            principal: Some(agent_principal(trunk_bare)),
            role: None,
            primary: store_ctx.primary,
            watcher: None,
        };
        if let Some(host) = ctx_swarm_store_host(&ctx) {
            host.attach_backend_extension(&mut ctx, attached);
        } else {
            ctx.extensions.insert(attached);
        }
    }
    let wo = build_wake_origin_for_profile(
        wake,
        WakeOriginContext {
            store_alias: Some(alias),
            store_uid,
            recipient_principal: trunk_bare,
            primary: store_ctx.primary,
            origin_remote: store_ctx.origin_remote,
            profile: eff_profile,
        },
        false,
    );
    let acl = TrustedConfig::normalize_acl_hash(&store_ctx.acl_hash)?;
    let acl_field = if acl == TrustedConfig::DEFAULT_ACL_HASH { "" } else { acl.as_str() };
    ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": alias,
            "origin_uid": store_uid,
            "origin_profile": eff_profile.as_str(),
            "origin_remote": store_ctx.origin_remote,
            "acl_hash": acl_field,
            "allowed_read": [alias],
            "allowed_write": [alias],
            "initiating_principal": wo.initiating_principal,
            "provenance": wo.provenance.as_str(),
        }),
    );
    Ok(Some(ctx))
}

struct ForkSpawnInput<'a> {
    policy: &'a RoleForkPolicy,
    trunk: &'a Actor,
    fork_principal: &'a str,
    turn_id: &'a str,
    tape_path: Option<&'a str>,
    prefix_path: Option<&'a str>,
    custom_cmd: Option<&'a [String]>,
    origin_thread: &'a str,
    origin_node: Option<&'a str>,
    read_only: bool,
    wake: &'a StoreEvent,
    now_ms: i64,
    store_ctx: &'a ForkStoreContext,
    store_uid: &'a str,
    pctx: Option<PartitionCheckpointCtx<'a>>,
    use_partition_state_home: bool,
}

fn build_fork_spawn_args(inp: ForkSpawnInput<'_>) -> (AgentSpawnArgs, PendingForkLaunch) {
    let ForkSpawnInput {
        policy, trunk, fork_principal, turn_id, tape_path, prefix_path, custom_cmd,
        origin_thread, origin_node, read_only, wake, now_ms, store_ctx, store_uid, pctx,
        use_partition_state_home,
    } = inp;
    let is_shared = store_ctx.is_shared();
    let isolated_state = is_shared || !store_ctx.primary || pctx.is_some();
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
    env.remove(ENV_ORIGIN_STORE_ALIAS);
    env.remove(ENV_ORIGIN_STORE_UID);
    env.extend([
        (ENV_FORK_OF.into(), trunk_bare.into()), (ENV_FORK_PRINCIPAL.into(), fork_principal.into()),
        (ENV_FORK_ORIGIN_THREAD.into(), origin_thread.into()),
        (ENV_ORIGIN_STORE_ALIAS.into(), store_ctx.store_alias.clone()),
        (ENV_SWARM_AGENT.into(), fork_principal.into()), ("IMP_SESSION_ID".into(), fork_principal.into()),
    ]);
    if !store_uid.is_empty() {
        env.insert(ENV_ORIGIN_STORE_UID.into(), store_uid.to_string());
    }
    if isolated_state {
        env.remove("XDG_STATE_HOME");
        if use_partition_state_home {
            if let Some(dir) = pctx.and_then(|pc| pc.partition.dir(pc.state_root).ok()) {
                let home = dir.join("forks").join(safe_slug(fork_principal));
                env.insert("XDG_STATE_HOME".into(), home.to_string_lossy().into_owned());
            }
        }
    }
    if read_only {
        env.insert(ENV_FORK_READ_ONLY.into(), "1".into());
        env.insert("IMP_HEADLESS".into(), "1".into());
    }
    let mut tail_args = policy.args.clone();
    if let Some(tape_path) = tape_path {
        env.insert(ENV_FORK_TURN_ID.into(), turn_id.into());
        if !isolated_state {
            if let Some(h) = derive_state_home_from_tape_path(Path::new(tape_path)) {
                env.entry("XDG_STATE_HOME".into()).or_insert_with(|| h.to_string_lossy().into_owned());
            }
        }
        if let Some(pp) = prefix_path {
            env.insert(ENV_FORK_PREFIX_PATH.into(), pp.to_string());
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
            let mut ea = (!is_shared)
                .then(|| trimmed(trunk.spec.get("stack").and_then(Value::as_str)))
                .flatten()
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
        model: policy.model.clone().or_else(|| {
            (!is_shared)
                .then(|| str_spec("model").or_else(|| trimmed(trunk.meta.get("model").and_then(Value::as_str))))
                .flatten()
        }),
        system_prompt: if is_shared { None } else { str_spec("system_prompt") },
        skills: if is_shared { None } else { spec_list("skills") },
        tools: if is_shared { None } else { spec_list("tools") },
        prompt: Some(prompt), cmd,
        cwd: if is_shared { None } else { str_spec("cwd") },
        keep_alive: Some(false),
        channel: trimmed(trunk.meta.get("channel").and_then(Value::as_str)),
        tags: Some(tags.into_iter().collect()), meta: Some(Value::Object(meta)),
        ..AgentSpawnArgs::default()
    };
    (args, PendingForkLaunch { extra_args, env })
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
    store: &dyn StoreBackend, caller: Option<&Caller>, fork_principal: &str, reason: Option<&str>,
) -> Result<bool, String> {
    let bare = strip_agent_prefix(fork_principal).trim();
    if !actor_get(store, bare)?.as_ref().is_some_and(is_fork_actor) { return Ok(false); }
    let fallback = Caller::raw(agent_principal(bare));
    mark_actor_retired_as(store, Some(caller.unwrap_or(&fallback)), bare, Some(reason.unwrap_or("fork_exited")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_wake(seq: u64, thread: &str) -> StoreEvent {
        StoreEvent {
            seq,
            created_at: 1,
            actor: "human:bob".into(),
            kind: EVENT_WAKE_DELIVER.into(),
            target: "agent:lead".into(),
            payload: json!({"target": "agent:lead", "thread_id": thread}),
            client_op_id: None,
        }
    }

    fn mk_exit(principal: &str, clean: bool) -> ChildExitInfo {
        ChildExitInfo {
            principal: principal.into(),
            scheme: PROC_SCHEME.into(),
            endpoint: format!("{PROC_SCHEME}://{principal}"),
            pid: Some(1234),
            exit_code: Some(if clean { 0 } else { 1 }),
            summary: String::new(),
            clean,
            stopped_by_parent: false,
            stop_reason: None,
            delete_actor: false,
            uptime_ms: 10,
            log_tail: None,
            spec: ChildSpec { principal: principal.into(), ..Default::default() },
        }
    }

    #[tokio::test]
    async fn m1_3d2_fork_state_seq_42_isolated_across_stores() {
        let cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(2));
        let rf = RoleForkCoordinator::new(cfg);

        // 1. decisions: personal seq 42 vs team-a seq 42 for identical trunk_bare "lead".
        let d_pri = rf
            .claim_trunk_delivery("personal", "agent:lead", 42, ForkSkipReason::Urgent)
            .await;
        assert_eq!(d_pri, WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::Urgent });
        assert_eq!(rf.cached_decision("team-a", "agent:lead", 42), None);
        let d_team = rf
            .claim_trunk_delivery("team-a", "agent:lead", 42, ForkSkipReason::InternalWake)
            .await;
        assert_eq!(d_team, WakeForkDecision::DeliverToTrunk { reason: ForkSkipReason::InternalWake });
        assert_eq!(rf.cached_decision("personal", "agent:lead", 42), Some(d_pri));

        // 2. orphan_monitors: both stores claim seq 42 independently.
        assert!(rf.claim_orphan_monitor("personal", "agent:lead", 42));
        assert!(!rf.claim_orphan_monitor("personal", "agent:lead", 42));
        assert!(rf.claim_orphan_monitor("team-a", "agent:lead", 42));
        rf.finish_orphan_monitor("team-a", "agent:lead", 42);
        assert!(rf.is_seq_in_flight("personal", "agent:lead", 42));
        assert!(!rf.is_seq_in_flight("team-a", "agent:lead", 42));
        rf.finish_orphan_monitor("personal", "agent:lead", 42);

        // 3. pending_exit_seqs, trunk_ackers & settled_seqs (plus per-store eviction bound).
        let pri_acks = Arc::new(Mutex::new(Vec::new()));
        let team_acks = Arc::new(Mutex::new(Vec::new()));
        let pa = Arc::clone(&pri_acks);
        let ta = Arc::clone(&team_acks);
        rf.set_trunk_wake_acker("personal", "agent:lead", Arc::new(move |s| pa.lock().unwrap().push(s)));
        rf.set_trunk_wake_acker("team-a", "agent:lead", Arc::new(move |s| ta.lock().unwrap().push(s)));
        {
            let mut st = rf.lock();
            for (fp, alias) in [("lead-f-1", "personal"), ("lead-f-2", "team-a")] {
                st.active.insert(
                    fp.into(),
                    ActiveFork {
                        store_alias: alias.into(),
                        trunk_bare: "lead".into(),
                        origin_thread: "t-42".into(),
                        forked_from_turn_id: "sess-1:turn-1".into(),
                        wake: mk_wake(42, "t-42"),
                        queued_followups: vec![mk_wake(43, "t-42")],
                        spawning: false,
                    },
                );
            }
        }
        let p_plan = rf.finalize_fork_exit(&mk_exit("lead-f-1", true), None).unwrap();
        let t_plan = rf.finalize_fork_exit(&mk_exit("lead-f-2", false), None).unwrap();
        assert_eq!(p_plan.store_alias, "personal");
        assert_eq!(t_plan.store_alias, "team-a");
        assert!(rf.is_seq_in_flight("personal", "agent:lead", 42));
        assert!(rf.is_seq_in_flight("team-a", "agent:lead", 42));
        assert!(!rf.claim_orphan_monitor("personal", "agent:lead", 42));

        rf.ack_trunk_wake("personal", "agent:lead", 42);
        assert!(rf.is_seq_settled("personal", "agent:lead", 42));
        assert!(!rf.is_seq_in_flight("personal", "agent:lead", 42));
        assert!(!rf.is_seq_settled("team-a", "agent:lead", 42));
        assert!(rf.is_seq_in_flight("team-a", "agent:lead", 42));
        assert_eq!(*pri_acks.lock().unwrap(), vec![42]);
        assert!(team_acks.lock().unwrap().is_empty());

        // Flooding team-a settled_seqs past MAX_SETTLED_SEQS_PER_STORE must not evict personal 42.
        for s in 100..(100 + MAX_SETTLED_SEQS_PER_STORE as u64 + 50) {
            rf.ack_trunk_wake("team-a", "agent:lead", s);
        }
        assert!(rf.is_seq_settled("personal", "agent:lead", 42));
        assert!(!rf.is_seq_settled("team-a", "agent:lead", 100));

        // 4. local_threads & local_turn_epochs are per-store.
        rf.set_local_active_threads_for_store("personal", "lead", BTreeSet::from(["p-th".into()]));
        rf.set_local_active_threads_for_store("team-a", "lead", BTreeSet::from(["t-th".into()]));
        let pri_ep = rf.local_turn_epoch("personal", "lead");
        rf.clear_local_active_threads_for_store("team-a", "lead");
        assert_eq!(rf.local_turn_epoch("personal", "lead"), pri_ep);
        assert!(rf.lock().local_threads.contains_key(&("personal".into(), "lead".into())));
        assert!(!rf.lock().local_threads.contains_key(&("team-a".into(), "lead".into())));

        // 5. resolve_partition_state_root maps <root>/impromptu/agents -> <root>/impromptu.
        assert_eq!(
            resolve_partition_state_root(None, Some(Path::new("/var/state/impromptu/agents"))),
            PathBuf::from("/var/state/impromptu")
        );
        assert_eq!(
            resolve_partition_state_root(None, Some(Path::new("/var/state/custom"))),
            PathBuf::from("/var/state/custom")
        );
    }
}

