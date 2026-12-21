//! Generic standing-role prefix-forked burst concurrency (`max_forks` + `--fork <TURN_ID>`)
//! and append-only tail receipt / trajectory-pointer merging.
//!
//! Any standing role configured under `[swarm.pools.<role>]` with `lifecycle = "standing"` and
//! `max_forks > 0` may spawn ephemeral `<principal>-f-<short>` subprocess branches
//! when the standing trunk is actively mid-turn on a different root thread. Forks inherit the
//! trunk's committed tape prefix `0..k` via `--fork <TURN_ID>` (writing `k+1..` to a fresh
//! session tape without mutating the trunk's tape head), retire immediately on exit, and merge
//! only a compact durable [`ForkReceipt`] strictly at the tail of the trunk's next natural turn.

use crate::activity::{
    clear_active_turn_meta, normalize_node_ref, resolve_thread_root_id, ActivityPhase,
    META_ACTIVE_NODE, META_ACTIVE_NODES, META_ACTIVE_PHASE, META_ACTIVE_THREAD, META_ACTIVE_TURN,
    META_ACTIVE_TURN_STARTED_MS, META_ACTIVE_WAKE_SEQ,
};
use crate::actors::{
    actor_get, actor_patch_meta, canonical_actor_id, is_ephemeral_actor, is_retired_actor,
    mark_actor_retired_as, strip_agent_prefix, Actor, ActorBody, META_LIFECYCLE, META_RETIRED,
    META_RETIRED_AT_MS, META_RETIRED_REASON, TAG_ACTOR, TAG_AGENT, TAG_EPHEMERAL, TAG_OFFLINE,
    TAG_PREFIX_MODEL, TAG_PREFIX_ROLE, TAG_RETIRED, TAG_STANDING, TAG_USER_CREATED,
};
use crate::attention_cap::EVENT_WAKE_DELIVER;
use crate::edges::{is_non_post_node, is_urgent_event};
use crate::process::{opt_trimmed, validate_child_id};
use crate::role_pool::{
    parse_role_pools_from_root, RoleLifecycle, RolePoolConfig, MAX_ENV_PROMPT_BYTES,
};
use crate::spawn::{
    parse_emit_scheme, AgentSpawnArgs, ChildExitInfo, ChildSpec, SpawnHandle, PROC_SCHEME,
    STDIO_SCHEME,
};
use crate::store_util::status_of;
use impromptu_core::config::{load_config_json, match_role_iter, state_dir, trace_id};
use impromptu_core::{lock_or_recover, Context, Event};
use impromptu_store::backend::{
    canonical_caller_principal, is_human_principal, Caller, CommitError, CommitOp, Node, NodeQuery,
    Precondition, StoreEvent, StoreEventKind,
};
use impromptu_store::watcher::truncate_preview_chars;
use impromptu_store::{format_state_node_id, Store, STORE_PRINCIPAL};
use impromptu_turn::ContextTurnExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Tag prefix marking an ephemeral prefix-forked actor with its owning standing trunk short ID.
pub const TAG_PREFIX_FORK_OF: &str = "fork_of:";
/// Tag marking a durable [`ForkReceipt`] node in Store.
pub const TAG_FORK_RECEIPT: &str = "fork_receipt";
/// Tag marking a [`ForkReceipt`] waiting to be appended to its trunk's next natural turn.
pub const TAG_FORK_RECEIPT_UNCONSUMED: &str = "fork_receipt:unconsumed";
/// Tag marking a [`ForkReceipt`] already appended to a trunk turn (or embedded in recovery).
pub const TAG_FORK_RECEIPT_CONSUMED: &str = "fork_receipt:consumed";
/// Tag marking an older [`ForkReceipt`] skipped by the per-turn tail cap (still queryable in Store).
pub const TAG_FORK_RECEIPT_DEFERRED: &str = "fork_receipt:deferred";
/// Tag prefix indexing [`ForkReceipt`] nodes by owning standing trunk short ID.
pub const TAG_PREFIX_FORK_TRUNK: &str = "fork_trunk:";

pub const META_FORK_OF: &str = "fork_of";
pub const META_FORK_ORIGIN_THREAD: &str = "fork_origin_thread";
pub const META_FORK_ORIGIN_NODE: &str = "fork_origin_node";
pub const META_FORKED_FROM_TURN_ID: &str = "forked_from_turn_id";
pub const META_LAST_COMMITTED_TURN_ID: &str = "last_committed_turn_id";
pub const META_LAST_COMMITTED_TAPE_PATH: &str = "last_committed_tape_path";
pub const META_TAPE_STATE_HOME: &str = "tape_state_home";
pub const META_SESSION_ID: &str = "session_id";
pub const META_TRACE_ID: &str = "trace_id";
pub const META_LAST_TURN_SUMMARY: &str = "last_turn_summary";
pub const META_LAST_TURN_STATUS: &str = "last_turn_status";

/// Environment marker injected into spawned prefix-fork subprocesses (`<trunk_short_id>`).
pub const ENV_FORK_OF: &str = "IMP_FORK_OF";
/// Environment variable carrying the forked-from turn ID for opt-in custom fork commands.
pub const ENV_FORK_TURN_ID: &str = "IMP_FORK_TURN_ID";
/// Environment variable carrying the routed origin root thread ID for opt-in custom fork commands.
pub const ENV_FORK_ORIGIN_THREAD: &str = "IMP_FORK_ORIGIN_THREAD";
/// Environment variable carrying the routed origin node ID for opt-in custom fork commands.
pub const ENV_FORK_ORIGIN_NODE: &str = "IMP_FORK_ORIGIN_NODE";

/// Leading marker on trailing trunk messages injected from unconsumed [`ForkReceipt`] nodes.
pub const FORK_RECEIPT_PREFIX: &str = "[fork_receipts]";
/// Leading marker on trailing wake prompts passed to a spawned prefix fork.
pub const FORK_WAKE_PREFIX: &str = "[fork_wake]";
/// Event `source` stamped on immediate recovery wakes after a fork fails before handling a wake.
pub const FORK_RECOVERY_SOURCE: &str = "swarm.role_fork.recovery";
/// Event `source` stamped on serialized same-thread follow-ups drained after a fork exits.
pub const FORK_FOLLOWUP_SOURCE: &str = "swarm.role_fork.followup";

/// Payload flag marking a re-delivered wake from a failed fork (never re-forked).
pub const PAYLOAD_FORK_RECOVERY: &str = "fork_recovery";
/// Payload flag marking a serialized follow-up drained after a fork exits (never re-forked).
pub const PAYLOAD_FORK_FOLLOWUP: &str = "fork_followup";
/// Payload key carrying a deduplication ID for recovery/follow-up wakes pushed to `parent_sink`.
pub const PAYLOAD_FORK_DISPATCH_ID: &str = "fork_dispatch_id";

/// Default cap on unconsumed [`ForkReceipt`]s folded into a single trunk turn's tail message.
pub const DEFAULT_MAX_TAIL_RECEIPTS: usize = 16;
/// Maximum Unicode scalar values retained in a [`ForkReceipt::summary`].
pub const MAX_RECEIPT_SUMMARY_CHARS: usize = 240;
/// Maximum created/updated node or task IDs listed on a single [`ForkReceipt`].
pub const MAX_RECEIPT_NODES: usize = 32;
/// Maximum length of a generated `<principal>-f-<short>` actor ID (matches `validate_child_id`).
pub const MAX_FORK_PRINCIPAL_LEN: usize = 64;

const MAX_DECISION_CACHE: usize = 512;
const MAX_DISPATCH_DEDUP: usize = 256;
const MAX_RECENT_COMPLETED: usize = 256;
const MAX_CORRELATED_EDGES_SCAN: usize = 32;
const MAX_QUEUED_FOLLOWUPS_PER_THREAD: usize = 64;
const MAX_FORK_EVENT_SCAN: usize = 1024;
const MAX_RECEIPT_QUERY_LIMIT: usize = 500;
const TAPE_TAIL_SCAN_INITIAL_BYTES: u64 = 64 * 1024;
const TAPE_TAIL_SCAN_MAX_BYTES: u64 = 4 * 1024 * 1024;
const ENV_CUSTOM_PROMPT: &str = "IMP_PROMPT";
const MAX_TURN_THREAD_NESTING: usize = 3;
const TAG_STATE: &str = "state";
const TAG_TASK: &str = "task";
const TAG_STATUS_STARTING: &str = "status:starting";
const TAG_PAGED_OUT: &str = "paged_out";
const TAPE_PLUGIN_STATE_KEY: &str = "tape";

/// Per-role standing prefix-fork policy parsed from `[swarm.pools.<role>]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct RoleForkPolicy {
    /// Maximum concurrent ephemeral prefix forks for a single standing trunk (`0` disables).
    pub max_forks: usize,
    /// Optional model override (falls back to the trunk actor's saved model).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional skills override (falls back to the trunk actor's saved skills).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    /// Optional tools override (falls back to the trunk actor's saved tools).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// Optional comma-separated `[[stack]]` layer selector forwarded via `--stack`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
    /// Optional config file path override forwarded via `--config` when distinct from host config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<PathBuf>,
    /// Optional custom non-`imp` command (`[program, arg...]`). Degrades cleanly to trunk delivery
    /// unless [`Self::supports_fork`] is explicitly `true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// Additional CLI arguments (appended to `command` when set, or before `run` for `imp`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Additional deterministic environment variables passed to spawned forks.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Explicit opt-in indicating a custom non-`imp` [`Self::command`] accepts `--fork <TURN_ID>`.
    pub supports_fork: bool,
}

impl RoleForkPolicy {
    pub fn with_max_forks(max_forks: usize) -> Self {
        Self { max_forks, ..Self::default() }
    }
}

impl From<&RolePoolConfig> for RoleForkPolicy {
    fn from(pool: &RolePoolConfig) -> Self {
        let skills = clean_trimmed_list(&pool.skills);
        let tools = clean_trimmed_list(&pool.tools);
        let stack = clean_trimmed_list(&pool.stack);
        Self {
            max_forks: pool.max_forks,
            // Only copy explicit `[swarm.pools.<role>]` overrides so omitted fields inherit the
            // live trunk actor's saved spec (preserving the trunk's `0..k` KV-cache prefix).
            model: opt_trimmed(pool.model.as_deref()),
            skills: (!skills.is_empty()).then_some(skills),
            tools: (!tools.is_empty()).then_some(tools),
            stack: (!stack.is_empty()).then(|| stack.join(",")),
            config: pool.config.clone(),
            command: (!pool.command.is_empty()).then(|| pool.command.clone()),
            args: pool.args.clone(),
            env: pool.env.clone(),
            supports_fork: pool.supports_fork,
        }
    }
}

fn clean_trimmed_list(items: &[String]) -> Vec<String> {
    items.iter().filter_map(|s| opt_trimmed(Some(s))).collect()
}

/// Role-agnostic standing prefix-fork configuration (zero hardcoded role names).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct RoleForkConfig {
    /// Standing role policies keyed by normalized lowercase role name.
    pub roles: BTreeMap<String, RoleForkPolicy>,
    /// Maximum unconsumed receipts folded into the tail of a single trunk turn (`>= 1`).
    pub max_tail_receipts: usize,
}

impl Default for RoleForkConfig {
    fn default() -> Self {
        Self {
            roles: BTreeMap::new(),
            max_tail_receipts: DEFAULT_MAX_TAIL_RECEIPTS,
        }
    }
}

impl RoleForkConfig {
    /// Inserts or replaces a standing role's fork policy (normalizing the role name to lowercase).
    pub fn with_role(mut self, role: impl AsRef<str>, policy: RoleForkPolicy) -> Self {
        let key = role.as_ref().trim().to_ascii_lowercase();
        if !key.is_empty() {
            self.roles.insert(key, policy);
        }
        self
    }

    /// Overrides the per-turn tail receipt cap (clamped to at least `1`).
    pub fn with_max_tail_receipts(mut self, cap: usize) -> Self {
        self.max_tail_receipts = cap.max(1);
        self
    }

    /// Returns the standing fork policy for `role` (case-insensitive, optional `role:` prefix).
    pub fn policy_for_role(&self, role: Option<&str>) -> Option<&RoleForkPolicy> {
        let stripped = role.map(|r| {
            let t = r.trim();
            t.strip_prefix(TAG_PREFIX_ROLE).unwrap_or(t)
        });
        match_role_iter(self.roles.iter(), stripped)
    }

    /// Returns `true` when `role` is configured with `max_forks > 0`.
    pub fn is_enabled_for_role(&self, role: Option<&str>) -> bool {
        self.policy_for_role(role).is_some_and(|p| p.max_forks > 0)
    }

    /// Returns `true` when at least one role has `max_forks > 0`.
    pub fn any_enabled(&self) -> bool {
        self.roles.values().any(|p| p.max_forks > 0)
    }

    /// Loads standing role fork policies from `[swarm.pools.<role>]` in `config.toml` / JSON via
    /// the canonical [`parse_role_pools_from_root`] / [`RolePoolConfig`] parser.
    ///
    /// Fails closed on malformed tables, duplicate case-insensitive role keys, invalid values, or
    /// unknown fields; only entries with explicit `lifecycle = "standing"` are retained.
    pub fn from_config_path(path: Option<&Path>) -> Result<Self, String> {
        let Some(cp) = path.filter(|p| p.exists()) else {
            return Ok(Self::default());
        };
        let root = load_config_json(cp)?;
        Self::from_config_root(&root, cp)
    }

    /// Parses standing role fork policies from a decoded root config JSON object via
    /// [`parse_role_pools_from_root`].
    pub fn from_config_value(root: &Value) -> Result<Self, String> {
        Self::from_config_root(root, Path::new("<config>"))
    }

    fn from_config_root(root: &Value, cp: &Path) -> Result<Self, String> {
        if let Some(raw_swarm) = root.get("swarm").filter(|v| !v.is_null()) {
            let Some(swarm) = raw_swarm.as_object() else {
                return Err(format!("invalid config [swarm] in {}: expected table", cp.display()));
            };
            if swarm.get("pools").is_some_and(Value::is_null) {
                return Ok(Self::default());
            }
        }
        let pools = parse_role_pools_from_root(root, cp)?;
        let mut cfg = Self::default();
        for (role, pool) in &pools {
            if pool.lifecycle == RoleLifecycle::Standing {
                cfg.roles.insert(role.clone(), RoleForkPolicy::from(pool));
            }
        }
        Ok(cfg)
    }
}

/// Returns `true` if `role` is declared under `[swarm.pools.<role>]` in `path`.
pub(crate) fn config_declares_pool_role(path: &Path, role: &str) -> Result<bool, String> {
    if !path.exists() {
        return Ok(false);
    }
    let root = load_config_json(path)?;
    if root.get("swarm").and_then(|s| s.get("pools")).is_some_and(Value::is_null) {
        return Ok(false);
    }
    let pools = parse_role_pools_from_root(&root, path)?;
    Ok(match_role_iter(pools.iter(), Some(role)).is_some())
}

/// Terminal status recorded on a durable [`ForkReceipt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForkReceiptStatus {
    Completed,
    Failed,
    Aborted,
    SpawnFailed,
}

impl ForkReceiptStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
            Self::SpawnFailed => "spawn_failed",
        }
    }
}

/// Compact durable Store receipt emitted when an ephemeral prefix fork exits (or fails to spawn).
/// Never stores raw tool transcripts or stderr log tails; full trajectories stay pullable by
/// `trace_id` / `session_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForkReceipt {
    pub id: String,
    pub trunk: String,
    pub origin_thread: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_node: Option<String>,
    pub fork_principal: String,
    pub forked_from_turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tape_path: Option<String>,
    pub status: ForkReceiptStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Whether the fork completed cleanly or already wrote a reply/task before exiting.
    pub handled: bool,
    /// Sorted, bounded list of non-actor, non-state Store node IDs created or updated by the fork.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_nodes: Vec<String>,
    /// Sorted, bounded list of `task` node IDs created or updated by the fork.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_tasks: Vec<String>,
    /// Concise 1–2 line outcome summary (capped at [`MAX_RECEIPT_SUMMARY_CHARS`]).
    pub summary: String,
    pub source_wake_seq: u64,
    pub created_at_ms: i64,
    #[serde(default)]
    pub consumed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_via: Option<String>,
}

/// Batch of latest unconsumed [`ForkReceipt`]s drained on a trunk's `turn.start`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConsumedForkReceipts {
    pub trunk: String,
    pub receipts: Vec<ForkReceipt>,
    /// Count of older unconsumed receipts deferred past `max_tail_receipts` (still in Store).
    pub older_deferred: usize,
}

/// Reason a wake was delivered normally to the standing trunk instead of spawning a prefix fork.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkSkipReason {
    Disabled,
    NestedFork,
    NotStanding,
    Recovery,
    Followup,
    Urgent,
    AuditNoise,
    MultiThreadCoalesced,
    NoThread,
    TrunkIdle,
    SameThreadAsTrunk,
    CustomCommandUnsupported,
    ColdTrunk,
    MaxForksReached,
    QueueFull,
    SpawnFailed(String),
}

/// Outcome of routing an incoming `wake.deliver` through [`RoleForkCoordinator`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WakeForkDecision {
    /// Spawned a new ephemeral prefix fork owning `origin_thread`; do NOT deliver to trunk.
    Forked {
        fork_principal: String,
        origin_thread: String,
        forked_from_turn_id: String,
    },
    /// Serialized behind an already-live fork owning `origin_thread`; do NOT deliver to trunk yet.
    QueuedOnFork {
        fork_principal: String,
        origin_thread: String,
        queued_len: usize,
    },
    /// Already handled cleanly by a recently completed fork for the same task/scope; suppress
    /// duplicate trunk delivery without spawning another fork.
    AlreadyHandledByFork {
        fork_principal: String,
        origin_thread: String,
    },
    /// Deliver normally to the standing trunk.
    DeliverToTrunk(ForkSkipReason),
}

impl WakeForkDecision {
    /// Returns `true` when the wake was claimed by a fork (spawned, queued behind one, or already
    /// handled cleanly by a completed fork) and must not be delivered to the standing trunk.
    pub const fn suppresses_trunk_delivery(&self) -> bool {
        matches!(
            self,
            Self::Forked { .. } | Self::QueuedOnFork { .. } | Self::AlreadyHandledByFork { .. }
        )
    }
}

/// Host-only launch overrides injected via `BeforeSpawnPatch` (never read from untrusted `meta`).
#[derive(Clone, Debug, Default)]
pub(crate) struct PendingForkLaunch {
    pub(crate) extra_args: Vec<String>,
    pub(crate) env: BTreeMap<String, String>,
}

/// Follow-up actions produced when a tracked prefix fork finishes in `after_exit`.
#[derive(Clone, Debug)]
pub(crate) struct ForkExitPlan {
    pub(crate) trunk_canonical: String,
    pub(crate) trunk_bare: String,
    pub(crate) fork_principal: String,
    pub(crate) receipt: Option<ForkReceipt>,
    /// Immediate recovery wake for the original message when the fork failed before handling it.
    pub(crate) recovery_wake: Option<StoreEvent>,
    /// Same-thread follow-ups queued while the fork owned `origin_thread` (FIFO order).
    pub(crate) queued_followups: Vec<StoreEvent>,
}

/// Snapshot of a tracked live prefix fork.
#[derive(Clone, Debug)]
struct ActiveFork {
    fork_principal: String,
    trunk_canonical: String,
    trunk_bare: String,
    origin_thread: String,
    origin_node: Option<String>,
    scopes: BTreeSet<String>,
    terminal_eligible_tasks: BTreeSet<String>,
    forked_from_turn_id: String,
    start_seq: u64,
    original_wake: StoreEvent,
    spawning: bool,
    queued_followups: VecDeque<StoreEvent>,
}

/// Bounded record of a fork that completed cleanly so immediate duplicate/corollary task-lifecycle
/// wakes (`status:done`, `task.promoted`, duplicate `task.approved`) do not re-wake trunk.
#[derive(Clone, Debug)]
struct CompletedForkEntry {
    trunk_canonical: String,
    fork_principal: String,
    origin_thread: String,
    handled_tasks: BTreeSet<String>,
    source_wake_seq: u64,
    orig_source_seq: u64,
    start_seq: u64,
}

#[derive(Default)]
struct ForkState {
    next_counter: u64,
    /// `fork_principal` (bare) -> active fork record.
    active_by_principal: BTreeMap<String, ActiveFork>,
    /// `(trunk_canonical, correlated_scope_id)` -> `fork_principal` (bare).
    active_by_scope: BTreeMap<(String, String), String>,
    /// Bounded recent completed-fork index for suppressing post-exit duplicate task wakes.
    recent_completed: VecDeque<CompletedForkEntry>,
    /// Host-only CLI args/env staged for `ActorBridge::before_spawn`.
    pending_launches: BTreeMap<String, PendingForkLaunch>,
    /// Bounded cache of routing decisions keyed by `(trunk_canonical, wake_seq)` so a trunk's
    /// `StoreWatcher` wrapper and `ActorBridge` control loop agree on every `seq > 0`.
    decisions: BTreeMap<(String, u64), WakeForkDecision>,
    decision_order: VecDeque<(String, u64)>,
    /// Bounded set of `fork_dispatch_id`s already pushed directly to `parent_sink` so the
    /// `StoreWatcher` wrapper skips the mirrored durable Store `wake.deliver`.
    pushed_dispatch_ids: BTreeSet<String>,
    pushed_dispatch_order: VecDeque<String>,
    /// All local active root threads & correlated scopes observed on `turn.start` (including
    /// coalesced `items[]`), supplementing single-valued Store `meta.active_thread`.
    local_active_threads: BTreeMap<String, BTreeSet<String>>,
}

impl ForkState {
    fn insert_active_fork(&mut self, active: ActiveFork) {
        let fp = active.fork_principal.clone();
        let trunk = active.trunk_canonical.clone();
        self.active_by_scope.insert((trunk.clone(), active.origin_thread.clone()), fp.clone());
        for scope in &active.scopes {
            self.active_by_scope.insert((trunk.clone(), scope.clone()), fp.clone());
        }
        self.active_by_principal.insert(fp, active);
    }

    fn remove_active_fork(&mut self, fork_bare: &str) -> Option<ActiveFork> {
        let removed = self.active_by_principal.remove(fork_bare)?;
        self.active_by_scope.retain(|(t, _), owner| {
            !(t == &removed.trunk_canonical && owner == fork_bare)
        });
        Some(removed)
    }

    fn find_live_fork_for_scopes(
        &self,
        trunk_canonical: &str,
        scopes: &BTreeSet<String>,
        spawn: &SpawnHandle,
    ) -> Option<String> {
        for scope in scopes {
            let key = (trunk_canonical.to_string(), scope.clone());
            if let Some(owner) = self.active_by_scope.get(&key) {
                let still_live = self
                    .active_by_principal
                    .get(owner)
                    .is_some_and(|f| f.spawning || spawn.is_running(&f.fork_principal));
                if still_live {
                    return Some(owner.clone());
                }
            }
        }
        None
    }

    fn record_completed_fork(&mut self, entry: CompletedForkEntry) {
        self.recent_completed.push_back(entry);
        while self.recent_completed.len() > MAX_RECENT_COMPLETED {
            self.recent_completed.pop_front();
        }
    }

    fn record_decision(&mut self, key: (String, u64), decision: WakeForkDecision) {
        if key.1 == 0 {
            return;
        }
        if self.decisions.insert(key.clone(), decision).is_none() {
            self.decision_order.push_back(key);
            while self.decision_order.len() > MAX_DECISION_CACHE {
                if let Some(old) = self.decision_order.pop_front() {
                    self.decisions.remove(&old);
                }
            }
        }
    }

    fn mark_dispatch_pushed(&mut self, id: String) {
        if self.pushed_dispatch_ids.insert(id.clone()) {
            self.pushed_dispatch_order.push_back(id);
            while self.pushed_dispatch_order.len() > MAX_DISPATCH_DEDUP {
                if let Some(old) = self.pushed_dispatch_order.pop_front() {
                    self.pushed_dispatch_ids.remove(&old);
                }
            }
        }
    }

    fn was_dispatch_pushed(&self, id: &str) -> bool {
        self.pushed_dispatch_ids.contains(id)
    }

    fn live_count_for_trunk(&self, trunk_canonical: &str, spawn: &SpawnHandle) -> usize {
        self.active_by_principal
            .values()
            .filter(|f| {
                f.trunk_canonical == trunk_canonical
                    && (f.spawning || spawn.is_running(&f.fork_principal))
            })
            .count()
    }
}

/// Coordinates standing-role prefix forks, per-thread serialization, and durable tail receipts.
#[derive(Clone)]
pub struct RoleForkCoordinator {
    config: Arc<RoleForkConfig>,
    config_error: Option<String>,
    state: Arc<Mutex<ForkState>>,
    /// Serializes `route_wake` decisions (never acquired from `after_exit`, preventing deadlock).
    route_lock: Arc<tokio::sync::Mutex<()>>,
}

impl Default for RoleForkCoordinator {
    fn default() -> Self {
        Self::new(RoleForkConfig::default())
    }
}

impl RoleForkCoordinator {
    pub fn new(config: RoleForkConfig) -> Self {
        let mut cfg = config;
        cfg.max_tail_receipts = cfg.max_tail_receipts.max(1);
        Self {
            config: Arc::new(cfg),
            config_error: None,
            state: Arc::new(Mutex::new(ForkState::default())),
            route_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn from_config_path_deferred(path: Option<&Path>) -> Self {
        match RoleForkConfig::from_config_path(path) {
            Ok(cfg) => Self::new(cfg),
            Err(err) => Self {
                config: Arc::new(RoleForkConfig::default()),
                config_error: Some(err),
                state: Arc::new(Mutex::new(ForkState::default())),
                route_lock: Arc::new(tokio::sync::Mutex::new(())),
            },
        }
    }

    pub fn config(&self) -> &RoleForkConfig {
        &self.config
    }

    pub fn check_config(&self) -> Result<(), String> {
        match &self.config_error {
            Some(err) => Err(err.clone()),
            None => Ok(()),
        }
    }

    /// Returns the number of currently tracked live/spawning forks for `trunk`.
    pub fn active_fork_count(&self, trunk: &str, spawn: &SpawnHandle) -> usize {
        let canonical = canonical_actor_id(strip_agent_prefix(trunk))
            .unwrap_or_else(|_| trunk.trim().to_string());
        lock_or_recover(&self.state).live_count_for_trunk(&canonical, spawn)
    }

    /// Returns the sorted list of active fork principals currently tracked for `trunk`.
    pub fn active_forks_for(&self, trunk: &str) -> Vec<String> {
        let canonical = canonical_actor_id(strip_agent_prefix(trunk))
            .unwrap_or_else(|_| trunk.trim().to_string());
        lock_or_recover(&self.state)
            .active_by_principal
            .values()
            .filter(|f| f.trunk_canonical == canonical)
            .map(|f| f.fork_principal.clone())
            .collect()
    }

    pub(crate) fn set_local_active_threads(&self, actor_id: &str, threads: BTreeSet<String>) {
        lock_or_recover(&self.state).local_active_threads.insert(actor_id.to_string(), threads);
    }

    pub(crate) fn clear_local_active_threads(&self, actor_id: &str) {
        lock_or_recover(&self.state).local_active_threads.remove(actor_id);
    }

    pub(crate) fn take_pending_launch(&self, principal: &str) -> Option<PendingForkLaunch> {
        lock_or_recover(&self.state).pending_launches.remove(strip_agent_prefix(principal))
    }

    pub(crate) fn is_tracked_fork(&self, principal: &str) -> bool {
        lock_or_recover(&self.state)
            .active_by_principal
            .contains_key(strip_agent_prefix(principal))
    }

    pub(crate) fn mark_dispatch_pushed(&self, id: String) {
        lock_or_recover(&self.state).mark_dispatch_pushed(id);
    }

    pub(crate) fn was_dispatch_pushed(&self, id: &str) -> bool {
        lock_or_recover(&self.state).was_dispatch_pushed(id)
    }

    /// Evaluates `ev` (a `wake.deliver` targeting `trunk_canonical`) and spawns a prefix fork or
    /// queues behind an existing thread-owning fork when eligible.
    ///
    /// Returns the cached decision if `(trunk_canonical, ev.seq)` (`ev.seq > 0`) was already
    /// decided by this coordinator (e.g. racing `StoreWatcher` wrapper vs control loop).
    pub async fn route_wake(
        &self,
        store: &Store,
        spawn: &SpawnHandle,
        trunk_canonical: &str,
        ev: &StoreEvent,
        mid_turn_hint: Option<bool>,
        now_ms: i64,
    ) -> Result<WakeForkDecision, String> {
        self.check_config()?;
        if !self.config.any_enabled() {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::Disabled));
        }
        let _route_guard = self.route_lock.lock().await;
        let cache_key = (trunk_canonical.to_string(), ev.seq);
        if ev.seq > 0 {
            if let Some(cached) = lock_or_recover(&self.state).decisions.get(&cache_key).cloned() {
                return Ok(cached);
            }
        }
        let decision = self
            .route_wake_locked(store, spawn, trunk_canonical, ev, mid_turn_hint, now_ms)
            .await?;
        lock_or_recover(&self.state).record_decision(cache_key, decision.clone());
        Ok(decision)
    }

    async fn route_wake_locked(
        &self,
        store: &Store,
        spawn: &SpawnHandle,
        trunk_canonical: &str,
        ev: &StoreEvent,
        mid_turn_hint: Option<bool>,
        now_ms: i64,
    ) -> Result<WakeForkDecision, String> {
        if ev.payload.get(PAYLOAD_FORK_RECOVERY).and_then(Value::as_bool) == Some(true) {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::Recovery));
        }
        if ev.payload.get(PAYLOAD_FORK_FOLLOWUP).and_then(Value::as_bool) == Some(true) {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::Followup));
        }
        if is_urgent_event(ev) {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::Urgent));
        }
        let trunk_bare = strip_agent_prefix(trunk_canonical).to_string();
        if trunk_bare.is_empty() {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::NotStanding));
        }

        let st = store.clone();
        let ev_c = ev.clone();
        let trunk_c = trunk_canonical.to_string();
        let inspected = tokio::task::spawn_blocking(move || inspect_wake(&st, &trunk_c, &ev_c))
            .await
            .map_err(|e| format!("role_fork inspect join: {e}"))??;
        let Some(trunk_actor) = inspected.trunk_actor else {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::NotStanding));
        };
        if is_fork_actor(&trunk_actor) {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::NestedFork));
        }
        if trunk_actor.offline
            || is_retired_actor(&trunk_actor)
            || is_ephemeral_actor(&trunk_actor)
        {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::NotStanding));
        }
        let role = resolve_actor_role(&trunk_actor);
        let Some(policy) = self.config.policy_for_role(role.as_deref()).cloned() else {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::Disabled));
        };
        if policy.max_forks == 0 {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::Disabled));
        }
        if inspected.is_audit_noise {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::AuditNoise));
        }

        // Serialize same-thread and same-task/correlated-scope follow-ups behind any active fork
        // (even before checking `MultiThreadCoalesced` or if trunk just went idle), preventing
        // sibling-fork or trunk/fork concurrent double-handling across correlated IDs (`task-*`,
        // `lock-*`, `review-*`, thread root).
        {
            let mut st_guard = lock_or_recover(&self.state);
            if let Some(owner) =
                st_guard.find_live_fork_for_scopes(trunk_canonical, &inspected.scopes, spawn)
            {
                if let Some(entry) = st_guard.active_by_principal.get_mut(&owner) {
                    let owner_thread = entry.origin_thread.clone();
                    let already_tracked = ev.seq > 0
                        && (entry.original_wake.seq == ev.seq
                            || entry.queued_followups.iter().any(|q| q.seq == ev.seq));
                    if already_tracked {
                        return Ok(WakeForkDecision::QueuedOnFork {
                            fork_principal: owner,
                            origin_thread: owner_thread,
                            queued_len: entry.queued_followups.len(),
                        });
                    }
                    if entry.queued_followups.len() >= MAX_QUEUED_FOLLOWUPS_PER_THREAD {
                        return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::QueueFull));
                    }
                    entry.queued_followups.push_back(ev.clone());
                    return Ok(WakeForkDecision::QueuedOnFork {
                        fork_principal: owner,
                        origin_thread: owner_thread,
                        queued_len: entry.queued_followups.len(),
                    });
                }
            }
        }

        if inspected.multi_thread {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::MultiThreadCoalesced));
        }
        let Some(origin_thread) = inspected.origin_thread.clone() else {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::NoThread));
        };

        let completed_match = {
            let st_guard = lock_or_recover(&self.state);
            find_already_handled_completed_fork(
                &st_guard,
                trunk_canonical,
                inspected.pure_lifecycle_tasks.as_ref(),
                ev,
            )
        };
        if let Some((fork_principal, handled_thread, start_seq, check_tasks)) = completed_match {
            let st_chk = store.clone();
            let ev_chk = ev.clone();
            let still_redundant = tokio::task::spawn_blocking(move || {
                confirm_completed_task_wake_redundant(&st_chk, start_seq, &check_tasks, &ev_chk)
            })
            .await
            .map_err(|e| format!("role_fork completed check join: {e}"))?;
            if still_redundant {
                let st_ack = store.clone();
                let tb_ack = trunk_bare.clone();
                let ev_seq = ev.seq;
                let ev_pl = ev.payload.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = crate::activity::record_fork_consumed_wake(
                        &st_ack, &tb_ack, ev_seq, &ev_pl,
                    );
                })
                .await;
                return Ok(WakeForkDecision::AlreadyHandledByFork {
                    fork_principal,
                    origin_thread: handled_thread,
                });
            }
        }

        let mid_turn = mid_turn_hint.unwrap_or_else(|| trunk_actor.is_turn_active());
        if !mid_turn {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::TrunkIdle));
        }
        let same_as_local = lock_or_recover(&self.state)
            .local_active_threads
            .get(trunk_canonical)
            .is_some_and(|threads| {
                threads.contains(&origin_thread) || !inspected.scopes.is_disjoint(threads)
            });
        if inspected.trunk_active_thread.as_deref() == Some(origin_thread.as_str())
            || !inspected.scopes.is_disjoint(&inspected.trunk_active_scopes)
            || same_as_local
        {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::SameThreadAsTrunk));
        }
        let spawn_cfg = spawn.config();
        let custom_cmd = resolve_custom_command(&policy, &trunk_actor, &spawn_cfg.imp_binary);
        if (custom_cmd.is_some() || has_stdio_endpoint(&trunk_actor)) && !policy.supports_fork {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::CustomCommandUnsupported));
        }
        if custom_cmd.is_some() && !spawn_cfg.allow_custom_cmd {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::CustomCommandUnsupported));
        }
        let Some(turn_id) =
            opt_trimmed(trunk_actor.meta.get(META_LAST_COMMITTED_TURN_ID).and_then(Value::as_str))
        else {
            return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::ColdTrunk));
        };

        let counter = {
            let mut st_guard = lock_or_recover(&self.state);
            if st_guard.live_count_for_trunk(trunk_canonical, spawn) >= policy.max_forks {
                return Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::MaxForksReached));
            }
            st_guard.next_counter = st_guard.next_counter.saturating_add(1);
            st_guard.next_counter
        };

        let st_id = store.clone();
        let spawn_id = spawn.clone();
        let tb_id = trunk_bare.clone();
        let ot_id = origin_thread.clone();
        let fork_principal = tokio::task::spawn_blocking(move || {
            next_fork_principal(&tb_id, &st_id, &spawn_id, counter, &ot_id)
        })
        .await
        .map_err(|e| format!("role_fork id join: {e}"))??;

        let (fork_arg, tape_state_home) = resolve_fork_target(&trunk_actor, &turn_id);
        let (args, pending) = build_fork_spawn_args(ForkSpawnInput {
            fork_principal: &fork_principal,
            trunk_bare: &trunk_bare,
            trunk_actor: &trunk_actor,
            role: role.as_deref(),
            policy: &policy,
            custom_cmd: custom_cmd.as_deref(),
            host_config_path: spawn_cfg.config_path.as_deref(),
            turn_id: &turn_id,
            fork_arg: &fork_arg,
            tape_state_home: tape_state_home.as_deref(),
            origin_thread: &origin_thread,
            origin_node: inspected.origin_node.as_deref(),
            wake: ev,
            now_ms,
        });

        let active = ActiveFork {
            fork_principal: fork_principal.clone(),
            trunk_canonical: trunk_canonical.to_string(),
            trunk_bare: trunk_bare.clone(),
            origin_thread: origin_thread.clone(),
            origin_node: inspected.origin_node.clone(),
            scopes: inspected.scopes,
            terminal_eligible_tasks: inspected.terminal_eligible_tasks,
            forked_from_turn_id: turn_id.clone(),
            start_seq: inspected.head_seq,
            original_wake: ev.clone(),
            spawning: true,
            queued_followups: VecDeque::new(),
        };
        {
            let mut st_guard = lock_or_recover(&self.state);
            st_guard.pending_launches.insert(fork_principal.clone(), pending);
            st_guard.insert_active_fork(active);
        }

        match spawn.tool_spawn(args).await {
            Ok(_) => {
                let mut st_guard = lock_or_recover(&self.state);
                st_guard.pending_launches.remove(&fork_principal);
                if let Some(entry) = st_guard.active_by_principal.get_mut(&fork_principal) {
                    entry.spawning = false;
                }
                Ok(WakeForkDecision::Forked {
                    fork_principal,
                    origin_thread,
                    forked_from_turn_id: turn_id,
                })
            }
            Err(err) => {
                {
                    let mut st_guard = lock_or_recover(&self.state);
                    st_guard.pending_launches.remove(&fork_principal);
                    st_guard.remove_active_fork(&fork_principal);
                }
                if !is_capacity_limit_error(&err) {
                    let receipt = ForkReceipt {
                        id: fork_receipt_id(trunk_canonical, &fork_principal),
                        trunk: trunk_canonical.to_string(),
                        origin_thread,
                        origin_node: inspected.origin_node,
                        fork_principal,
                        forked_from_turn_id: turn_id,
                        session_id: None,
                        trace_id: None,
                        tape_path: None,
                        status: ForkReceiptStatus::SpawnFailed,
                        exit_code: None,
                        handled: false,
                        touched_nodes: Vec::new(),
                        touched_tasks: Vec::new(),
                        summary: compact_summary(&format!("fork spawn failed: {err}")),
                        source_wake_seq: ev.seq,
                        created_at_ms: now_ms,
                        consumed: false,
                        consumed_at_ms: None,
                        delivered_via: None,
                    };
                    let st_r = store.clone();
                    let tb_r = trunk_bare.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        persist_fork_receipt(&st_r, &Caller::new(&tb_r), &receipt, true)
                    })
                    .await;
                }
                Ok(WakeForkDecision::DeliverToTrunk(ForkSkipReason::SpawnFailed(err)))
            }
        }
    }

    /// Finalizes a fork's exit synchronously (run inside `spawn_blocking` from `after_exit`):
    /// removes tracking state, collects created/updated Store nodes/tasks, persists a compact
    /// durable [`ForkReceipt`], and returns any immediate recovery wake + queued follow-ups.
    pub(crate) fn finalize_fork_exit_sync(
        &self,
        store: &Store,
        info: &ChildExitInfo,
        fork_actor: Option<&Actor>,
    ) -> Option<ForkExitPlan> {
        let bare = strip_agent_prefix(&info.principal).to_string();
        let tracked = {
            let mut st_guard = lock_or_recover(&self.state);
            st_guard.pending_launches.remove(&bare);
            st_guard.remove_active_fork(&bare)
        };

        let Some(active) = tracked else {
            // Untracked fork (e.g. restored across supervisor restart): still suppress noisy
            // generic parent wake if it carries `fork_of:*`.
            let trunk_bare = fork_actor
                .and_then(fork_parent_of_actor)
                .or_else(|| fork_parent_of_spec(&info.spec))?;
            let trunk_canonical = canonical_actor_id(&trunk_bare)
                .unwrap_or_else(|_| format!("agent:{trunk_bare}"));
            return Some(ForkExitPlan {
                trunk_canonical,
                trunk_bare,
                fork_principal: bare,
                receipt: None,
                recovery_wake: None,
                queued_followups: Vec::new(),
            });
        };

        let touched = collect_fork_touched_nodes(store, &bare, active.start_seq);
        let acted = !touched.nodes.is_empty() || !touched.tasks.is_empty();
        let meta = fork_actor.map(|a| &a.meta);
        let session_id = meta.and_then(|m| opt_trimmed(m.get(META_SESSION_ID).and_then(Value::as_str)));
        let fork_trace_id =
            meta.and_then(|m| opt_trimmed(m.get(META_TRACE_ID).and_then(Value::as_str)));
        let tape_path = meta
            .and_then(|m| opt_trimmed(m.get(META_LAST_COMMITTED_TAPE_PATH).and_then(Value::as_str)));
        let last_turn_status =
            meta.and_then(|m| opt_trimmed(m.get(META_LAST_TURN_STATUS).and_then(Value::as_str)));
        let last_turn_summary =
            meta.and_then(|m| opt_trimmed(m.get(META_LAST_TURN_SUMMARY).and_then(Value::as_str)));

        let turn_errored = last_turn_status
            .as_deref()
            .is_some_and(|s| matches!(s, "error" | "denied" | "preempted" | "aborted"));
        let status = if info.stopped_by_parent {
            ForkReceiptStatus::Aborted
        } else if info.clean && !turn_errored {
            ForkReceiptStatus::Completed
        } else {
            ForkReceiptStatus::Failed
        };
        let handled = status == ForkReceiptStatus::Completed || acted;
        let needs_recovery = status != ForkReceiptStatus::Completed && !handled;

        let mut terminal_handled_tasks = active.terminal_eligible_tasks.clone();
        terminal_handled_tasks.extend(touched.terminal_tasks);
        let check_since_seq = active.start_seq.max(touched.last_terminal_seq);
        let orig_source_seq =
            active.original_wake.payload.get("source_seq").and_then(Value::as_u64).unwrap_or(0);
        let mut surviving_followups = Vec::with_capacity(active.queued_followups.len());
        let mut absorbed_followups = Vec::new();
        for fu in active.queued_followups {
            if status == ForkReceiptStatus::Completed
                && is_redundant_completed_task_followup(
                    store,
                    check_since_seq,
                    active.original_wake.seq,
                    orig_source_seq,
                    &terminal_handled_tasks,
                    &fu,
                )
            {
                absorbed_followups.push(fu);
            } else {
                surviving_followups.push(fu);
            }
        }
        if status == ForkReceiptStatus::Completed {
            let entry = CompletedForkEntry {
                trunk_canonical: active.trunk_canonical.clone(),
                fork_principal: bare.clone(),
                origin_thread: active.origin_thread.clone(),
                handled_tasks: terminal_handled_tasks,
                source_wake_seq: active.original_wake.seq,
                orig_source_seq,
                start_seq: check_since_seq,
            };
            lock_or_recover(&self.state).record_completed_fork(entry);
        }

        let summary = build_receipt_summary(
            status,
            &info.summary,
            last_turn_summary.as_deref(),
            touched.nodes.len(),
            touched.tasks.len(),
        );
        let now_ms = store.now_ms();
        let receipt = ForkReceipt {
            id: fork_receipt_id(&active.trunk_canonical, &bare),
            trunk: active.trunk_canonical.clone(),
            origin_thread: active.origin_thread.clone(),
            origin_node: active.origin_node.clone(),
            fork_principal: bare.clone(),
            forked_from_turn_id: active.forked_from_turn_id.clone(),
            session_id,
            trace_id: fork_trace_id,
            tape_path,
            status,
            exit_code: info.exit_code,
            handled,
            touched_nodes: touched.nodes,
            touched_tasks: touched.tasks,
            summary,
            source_wake_seq: active.original_wake.seq,
            created_at_ms: now_ms,
            consumed: needs_recovery,
            consumed_at_ms: needs_recovery.then_some(now_ms),
            delivered_via: needs_recovery.then(|| "recovery".to_string()),
        };

        let caller = Caller::new(&active.trunk_bare);
        if let Err(err) = persist_fork_receipt(store, &caller, &receipt, !needs_recovery) {
            eprintln!("[role_fork] failed to persist receipt '{}': {err}", receipt.id);
        }
        if !needs_recovery {
            if let Err(err) = crate::activity::record_fork_consumed_wake(
                store,
                &active.trunk_bare,
                active.original_wake.seq,
                &active.original_wake.payload,
            ) {
                eprintln!(
                    "[role_fork] failed to mark wake seq={} consumed on '{}': {err}",
                    active.original_wake.seq, active.trunk_bare
                );
            }
            for absorbed in &absorbed_followups {
                let _ = crate::activity::record_fork_consumed_wake(
                    store,
                    &active.trunk_bare,
                    absorbed.seq,
                    &absorbed.payload,
                );
            }
        }

        Some(ForkExitPlan {
            trunk_canonical: active.trunk_canonical,
            trunk_bare: active.trunk_bare,
            fork_principal: bare,
            receipt: Some(receipt),
            recovery_wake: needs_recovery.then_some(active.original_wake),
            queued_followups: surviving_followups,
        })
    }
}

struct WakeInspection {
    trunk_actor: Option<Actor>,
    trunk_active_thread: Option<String>,
    trunk_active_scopes: BTreeSet<String>,
    origin_node: Option<String>,
    origin_thread: Option<String>,
    scopes: BTreeSet<String>,
    pure_lifecycle_tasks: Option<BTreeSet<String>>,
    terminal_eligible_tasks: BTreeSet<String>,
    is_audit_noise: bool,
    multi_thread: bool,
    head_seq: u64,
}

fn inspect_wake(
    store: &Store,
    trunk_canonical: &str,
    ev: &StoreEvent,
) -> Result<WakeInspection, String> {
    let head_seq = store.head_seq().unwrap_or(0);
    let trunk_actor = actor_get(store, trunk_canonical)?;
    let mut trunk_active_scopes = BTreeSet::new();
    let trunk_active_thread = trunk_actor.as_ref().and_then(|a| {
        if let Some(th) = a
            .meta
            .get(META_ACTIVE_THREAD)
            .and_then(Value::as_str)
            .and_then(normalize_node_ref)
        {
            collect_correlated_scopes(store, &th, &mut trunk_active_scopes);
        }
        if let Some(nid) =
            a.meta.get(META_ACTIVE_NODE).and_then(Value::as_str).and_then(normalize_node_ref)
        {
            collect_correlated_scopes(store, &nid, &mut trunk_active_scopes);
        }
        if let Some(arr) = a.meta.get(META_ACTIVE_NODES).and_then(Value::as_array) {
            for nid in arr.iter().filter_map(Value::as_str).filter_map(normalize_node_ref) {
                collect_correlated_scopes(store, &nid, &mut trunk_active_scopes);
            }
        }
        if let Some(wo) = a.working_on.as_deref().and_then(normalize_node_ref) {
            collect_correlated_scopes(store, &wo, &mut trunk_active_scopes);
        }
        a.meta
            .get(META_ACTIVE_THREAD)
            .and_then(Value::as_str)
            .and_then(normalize_node_ref)
            .or_else(|| {
                a.meta
                    .get(META_ACTIVE_NODE)
                    .and_then(Value::as_str)
                    .and_then(|nid| resolve_correlated_thread_root(store, nid))
            })
            .or_else(|| {
                a.working_on.as_deref().and_then(|nid| resolve_correlated_thread_root(store, nid))
            })
    });

    let items = ev.payload.get("items").and_then(Value::as_array);
    let mut threads = BTreeSet::new();
    let mut scopes = BTreeSet::new();
    let mut first_node: Option<String> = None;
    let mut any_non_audit = false;
    let mut saw_item = false;

    if let Some(arr) = items.filter(|a| !a.is_empty()) {
        for item in arr {
            saw_item = true;
            let (nid, tid, audit) = inspect_wake_item_with_scopes(store, item, &mut scopes);
            if !audit {
                any_non_audit = true;
            }
            if first_node.is_none() {
                first_node = nid;
            }
            if let Some(t) = tid {
                threads.insert(t);
            }
        }
    }
    if !saw_item {
        let (nid, tid, audit) = inspect_wake_item_with_scopes(store, &ev.payload, &mut scopes);
        any_non_audit = !audit;
        first_node = nid;
        if let Some(t) = tid {
            threads.insert(t);
        }
    } else if first_node.is_none() || threads.is_empty() {
        let (nid, tid, _) = inspect_wake_item_with_scopes(store, &ev.payload, &mut scopes);
        if first_node.is_none() {
            first_node = nid;
        }
        if let Some(t) = tid {
            threads.insert(t);
        }
    }

    let pure_lifecycle_tasks = extract_pure_lifecycle_tasks(store, ev);
    let mut terminal_eligible_tasks = BTreeSet::new();
    if let Some(ref lifecycle_tasks) = pure_lifecycle_tasks {
        for tid in lifecycle_tasks {
            let is_terminal_at_spawn = store
                .node_get(tid)
                .ok()
                .flatten()
                .filter(|n| !n.deleted)
                .is_some_and(|n| {
                    n.has_tag(TAG_TASK)
                        && matches!(status_of(&n.tags, &n.body).as_deref(), Some("approved" | "done"))
                });
            if is_terminal_at_spawn {
                terminal_eligible_tasks.insert(tid.clone());
            }
        }
    }
    let multi_thread = threads.len() > 1;
    let origin_thread = if threads.len() == 1 { threads.into_iter().next() } else { None };
    Ok(WakeInspection {
        trunk_actor,
        trunk_active_thread,
        trunk_active_scopes,
        origin_node: first_node,
        origin_thread,
        scopes,
        pure_lifecycle_tasks,
        terminal_eligible_tasks,
        is_audit_noise: !any_non_audit,
        multi_thread,
        head_seq,
    })
}

/// Collects every root thread referenced by a `turn.start` payload — covering top-level fields,
/// nested `payload`/`event` objects, all coalesced `items[]` entries, and `[store...] <json>` (or
/// raw JSON / `[fork_recovery]` / `[fork_followup]`) `user_input` strings — plus correlated task,
/// lock, review, and thread scopes so mid-turn follow-ups serialize onto the trunk instead of
/// double-forking.
pub(crate) fn extract_turn_active_threads(store: &Store, payload: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    collect_threads_from_value(store, payload, &mut out, 0);
    for key in ["user_input", "text"] {
        if let Some(raw) = payload.get(key).and_then(Value::as_str) {
            if let Some(parsed) = parse_embedded_wake_json(raw) {
                collect_threads_from_value(store, &parsed, &mut out, 1);
            }
        }
    }
    if let Some(raw_ref) = crate::activity::extract_explicit_trigger_node(payload) {
        collect_correlated_scopes(store, &raw_ref, &mut out);
    }
    out
}

fn parse_embedded_wake_json(raw: &str) -> Option<Value> {
    let parse_first = |s: &str| {
        let t = s.trim();
        serde_json::from_str::<Value>(t)
            .ok()
            .or_else(|| t.lines().next().and_then(|l| serde_json::from_str::<Value>(l.trim()).ok()))
    };
    let trimmed = raw.trim_start();
    if trimmed.starts_with('{') {
        return parse_first(trimmed);
    }
    if trimmed.starts_with("[store") {
        if let Some((_, rest)) = trimmed.split_once("] ") {
            return parse_first(rest);
        }
    }
    if trimmed.starts_with("[fork_recovery]") {
        if let Some((_, rest)) = trimmed.rsplit_once("\noriginal_wake=") {
            return parse_first(rest);
        }
    }
    if trimmed.starts_with("[fork_followup]") {
        if let Some((_, rest)) = trimmed.split_once("): ") {
            return parse_first(rest);
        }
    }
    None
}

fn collect_threads_from_value(
    store: &Store,
    val: &Value,
    out: &mut BTreeSet<String>,
    depth: usize,
) {
    if depth > MAX_TURN_THREAD_NESTING || !val.is_object() {
        return;
    }
    let (_, tid, _) = inspect_wake_item_with_scopes(store, val, out);
    if let Some(t) = tid {
        out.insert(t);
    }
    for key in ["task_id", "src", "dst", "id"] {
        if let Some(raw) = val.get(key).and_then(Value::as_str) {
            if key == "dst" && !raw.trim().starts_with("node:") {
                continue;
            }
            if let Some(id) = normalize_node_ref(raw) {
                collect_correlated_scopes(store, &id, out);
            }
        }
    }
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            let (_, item_tid, _) = inspect_wake_item_with_scopes(store, item, out);
            if let Some(t) = item_tid {
                out.insert(t);
            }
            if let Some(task_id) =
                item.get("task_id").and_then(Value::as_str).and_then(normalize_node_ref)
            {
                collect_correlated_scopes(store, &task_id, out);
            }
        }
    }
    for nested_key in ["payload", "event"] {
        if let Some(nested) = val.get(nested_key) {
            collect_threads_from_value(store, nested, out, depth + 1);
        }
    }
}

fn resolve_correlated_thread_root(store: &Store, raw_ref: &str) -> Option<String> {
    let id = normalize_node_ref(raw_ref)?;
    if let Some(tid) = id.strip_prefix("lock-") {
        if let Some(lock_node) = store.node_get(&id).ok().flatten().filter(|n| !n.deleted) {
            if let Some(body_tid) =
                lock_node.body.get("task_id").and_then(Value::as_str).and_then(normalize_node_ref)
            {
                return resolve_thread_root_id(store, &body_tid).or(Some(body_tid));
            }
        }
        if tid.starts_with("task-")
            || store.node_get(tid).ok().flatten().is_some_and(|n| !n.deleted)
        {
            return resolve_thread_root_id(store, tid).or_else(|| Some(tid.to_string()));
        }
    }
    if let Some(node) = store.node_get(&id).ok().flatten().filter(|n| !n.deleted) {
        if node.has_tag("review") || id.starts_with("review-") {
            if let Some(tid) =
                node.body.get("task_id").and_then(Value::as_str).and_then(normalize_node_ref)
            {
                return resolve_thread_root_id(store, &tid).or(Some(tid));
            }
        }
    }
    resolve_thread_root_id(store, &id)
}

fn collect_correlated_scopes(store: &Store, raw_ref: &str, out: &mut BTreeSet<String>) {
    let Some(id) = normalize_node_ref(raw_ref) else {
        return;
    };
    out.insert(id.clone());
    if let Some(tid) = id.strip_prefix("lock-") {
        if tid.starts_with("task-")
            || store.node_get(tid).ok().flatten().is_some_and(|n| !n.deleted)
        {
            out.insert(tid.to_string());
            if let Some(root) = resolve_thread_root_id(store, tid) {
                out.insert(root);
            }
        }
    }
    let Some(node) = store.node_get(&id).ok().flatten().filter(|n| !n.deleted) else {
        return;
    };
    if let Some(root) = resolve_thread_root_id(store, &id) {
        out.insert(root);
    }
    if let Some(tid) =
        node.body.get("task_id").and_then(Value::as_str).and_then(normalize_node_ref)
    {
        out.insert(tid.clone());
        if let Some(root) = resolve_thread_root_id(store, &tid) {
            out.insert(root);
        }
    }
    if let Some(th) =
        node.body.get("thread_id").and_then(Value::as_str).and_then(normalize_node_ref)
    {
        out.insert(th.clone());
        if let Some(root) = resolve_thread_root_id(store, &th) {
            out.insert(root);
        }
    }
    if node.has_tag("review") || id.starts_with("review-") {
        if let Ok(edges) = store.edge_list_kind(Some(&id), None, None) {
            for e in edges.into_iter().take(MAX_CORRELATED_EDGES_SCAN) {
                if let Some(target_id) = normalize_node_ref(e.dst.as_str()) {
                    let is_task = target_id.starts_with("task-")
                        || store
                            .node_get(&target_id)
                            .ok()
                            .flatten()
                            .is_some_and(|n| !n.deleted && n.has_tag(TAG_TASK));
                    if is_task {
                        out.insert(target_id.clone());
                        if let Some(root) = resolve_thread_root_id(store, &target_id) {
                            out.insert(root);
                        }
                    }
                }
            }
        }
    }
}

fn collect_task_ids_from_scopes(store: &Store, scopes: &BTreeSet<String>) -> BTreeSet<String> {
    let mut tasks = BTreeSet::new();
    for s in scopes {
        let is_task = store
            .node_get(s)
            .ok()
            .flatten()
            .is_some_and(|n| !n.deleted && n.has_tag(TAG_TASK));
        if is_task {
            tasks.insert(s.clone());
        }
    }
    tasks
}

fn is_task_lifecycle_reason(reason: &str) -> bool {
    matches!(
        reason.trim().to_ascii_lowercase().as_str(),
        "task_approved"
            | "task.approved"
            | "task_promoted"
            | "task.promoted"
            | "task_done"
            | "task.done"
            | "subscription"
            | "audit"
            | "task_audit"
    )
}

fn extract_item_node_and_reason(val: &Value) -> (Option<String>, Option<String>) {
    let node_id = ["node_id", "post_id", "message_id", "task_id"]
        .into_iter()
        .find_map(|k| val.get(k).and_then(Value::as_str).and_then(normalize_node_ref));
    let reason =
        opt_trimmed(val.get("reason").and_then(Value::as_str)).map(|s| s.to_ascii_lowercase());
    (node_id, reason)
}

fn item_is_urgent(val: &Value) -> bool {
    val.get("urgent").and_then(Value::as_bool).unwrap_or(false)
        || val
            .get("priority")
            .and_then(Value::as_str)
            .is_some_and(|p| matches!(p.trim().to_ascii_lowercase().as_str(), "urgent" | "high"))
        || val.get("needs_decision").and_then(Value::as_bool).unwrap_or(false)
        || val.get("escalated").and_then(Value::as_bool).unwrap_or(false)
}

fn is_human_or_message_item(store: &Store, val: &Value, wake_actor: &str) -> bool {
    if is_human_principal(wake_actor) || item_is_urgent(val) {
        return true;
    }
    if val.get("actor").and_then(Value::as_str).is_some_and(is_human_principal) {
        return true;
    }
    let (node_id, reason) = extract_item_node_and_reason(val);
    if matches!(
        reason.as_deref(),
        Some("human_post" | "needs_decision" | "changes_requested" | "task_unblocked")
    ) {
        return true;
    }
    if let Some(ref nid) = node_id {
        if let Some(node) = store.node_get(nid).ok().flatten().filter(|n| !n.deleted) {
            let task_lifecycle_on_task_node = (node.has_tag(TAG_TASK) || node.has_tag("review"))
                && reason.as_deref().is_some_and(is_task_lifecycle_reason);
            if !task_lifecycle_on_task_node
                && !is_non_post_node(&node)
                && !is_audit_noise_item(val, Some(&node))
            {
                return true;
            }
        }
    }
    false
}

fn is_human_or_message_wake(store: &Store, ev: &StoreEvent) -> bool {
    if is_urgent_event(ev) || is_human_principal(&ev.actor) {
        return true;
    }
    if is_human_or_message_item(store, &ev.payload, &ev.actor) {
        return true;
    }
    if let Some(arr) = ev.payload.get("items").and_then(Value::as_array) {
        for item in arr {
            if is_human_or_message_item(store, item, &ev.actor) {
                return true;
            }
        }
    }
    false
}

/// Returns `Some(task_ids)` iff `val` represents a pure non-human task-lifecycle wake item
/// (zero human/urgent flags, `is_task_lifecycle_reason`, no non-task post/message node, and at
/// least one resolved `task` node with no unrelated `thread_id`).
fn pure_task_lifecycle_item_tasks(
    store: &Store,
    val: &Value,
    wake_actor: &str,
) -> Option<BTreeSet<String>> {
    if is_human_or_message_item(store, val, wake_actor) {
        return None;
    }
    let (_, reason) = extract_item_node_and_reason(val);
    if !reason.as_deref().is_some_and(is_task_lifecycle_reason) {
        return None;
    }
    let mut item_scopes = BTreeSet::new();
    let (raw_node, resolved_thread, audit) =
        inspect_wake_item_with_scopes(store, val, &mut item_scopes);
    if audit {
        return None;
    }
    if let Some(ref nid) = raw_node {
        if let Some(node) = store.node_get(nid).ok().flatten().filter(|n| !n.deleted) {
            if !node.has_tag(TAG_TASK) && !node.has_tag("review") && !is_non_post_node(&node) {
                return None;
            }
        }
    }
    let tasks = collect_task_ids_from_scopes(store, &item_scopes);
    if tasks.is_empty() {
        return None;
    }
    if let Some(ref th) = resolved_thread {
        let matches_task_thread = tasks.iter().any(|tid| {
            tid == th || resolve_thread_root_id(store, tid).as_deref() == Some(th.as_str())
        });
        if !matches_task_thread {
            return None;
        }
    }
    Some(tasks)
}

/// Returns `Some(all_tasks)` iff the entire `wake.deliver` event (including EVERY entry in
/// `items[]` when non-empty) consists solely of pure task-lifecycle items targeting task nodes.
/// Any mixed batch containing a human post, non-lifecycle ping, or non-task message returns
/// `None` so partial batches are never dropped.
fn extract_pure_lifecycle_tasks(store: &Store, ev: &StoreEvent) -> Option<BTreeSet<String>> {
    if is_urgent_event(ev) || is_human_principal(&ev.actor) {
        return None;
    }
    if let Some(arr) = ev.payload.get("items").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        let mut all_tasks = BTreeSet::new();
        for item in arr {
            let item_tasks = pure_task_lifecycle_item_tasks(store, item, &ev.actor)?;
            all_tasks.extend(item_tasks);
        }
        return (!all_tasks.is_empty()).then_some(all_tasks);
    }
    pure_task_lifecycle_item_tasks(store, &ev.payload, &ev.actor)
}

fn event_has_non_terminal_task_status(payload: &Value) -> bool {
    let is_non_terminal = |s: &str| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "todo" | "in_progress" | "in_review" | "blocked"
        )
    };
    if payload.get("tags").and_then(Value::as_array).is_some_and(|tags| {
        tags.iter().filter_map(Value::as_str).any(|t| {
            t.trim()
                .strip_prefix("status:")
                .is_some_and(is_non_terminal)
        })
    }) {
        return true;
    }
    for slot in [payload.get("status"), payload.get("body").and_then(|b| b.get("status"))] {
        if slot.and_then(Value::as_str).is_some_and(is_non_terminal) {
            return true;
        }
    }
    false
}

fn task_reopened_since(store: &Store, start_seq: u64, task_ids: &[String]) -> bool {
    if task_ids.is_empty() {
        return false;
    }
    let task_set: BTreeSet<&str> = task_ids.iter().map(String::as_str).collect();
    for tid in task_ids {
        let Some(node) = store.node_get(tid).ok().flatten().filter(|n| !n.deleted) else {
            return true;
        };
        if !matches!(status_of(&node.tags, &node.body).as_deref(), Some("approved" | "done")) {
            return true;
        }
    }
    let Ok(evs) = store.events_since(start_seq, Some(MAX_FORK_EVENT_SCAN)) else {
        // Fail-open if event log scan errors: never drop a wake on uncertainty.
        return true;
    };
    if evs.len() >= MAX_FORK_EVENT_SCAN {
        // Fail-open on scan truncation so old entries never suppress future R2 approvals.
        return true;
    }
    for e in evs {
        if matches!(e.kind.as_str(), "review.changes_requested" | "task.unblocked")
            && normalize_node_ref(&e.target).is_some_and(|t| task_set.contains(t.as_str()))
        {
            return true;
        }
        if matches!(e.kind.as_str(), "node.put" | "node.tags_added")
            && normalize_node_ref(&e.target).is_some_and(|t| task_set.contains(t.as_str()))
            && event_has_non_terminal_task_status(&e.payload)
        {
            return true;
        }
    }
    false
}

fn is_redundant_completed_task_followup(
    store: &Store,
    start_seq: u64,
    orig_wake_seq: u64,
    orig_source_seq: u64,
    handled_tasks: &BTreeSet<String>,
    fu: &StoreEvent,
) -> bool {
    if fu.seq > 0 && orig_wake_seq > 0 && fu.seq == orig_wake_seq && !is_human_principal(&fu.actor)
    {
        return true;
    }
    let Some(fu_tasks) = extract_pure_lifecycle_tasks(store, fu) else {
        return false;
    };
    if handled_tasks.is_empty() || !fu_tasks.iter().all(|t| handled_tasks.contains(t)) {
        return false;
    }
    let fu_source_seq = fu.payload.get("source_seq").and_then(Value::as_u64).unwrap_or(0);
    let single_item =
        fu.payload.get("items").and_then(Value::as_array).is_none_or(|a| a.is_empty());
    if single_item && orig_source_seq > 0 && fu_source_seq == orig_source_seq {
        return true;
    }
    let check_list: Vec<String> = fu_tasks.into_iter().collect();
    !task_reopened_since(store, start_seq, &check_list)
}

fn find_already_handled_completed_fork(
    state: &ForkState,
    trunk_canonical: &str,
    pure_lifecycle_tasks: Option<&BTreeSet<String>>,
    ev: &StoreEvent,
) -> Option<(String, String, u64, Vec<String>)> {
    if is_urgent_event(ev) || is_human_principal(&ev.actor) {
        return None;
    }
    if ev.payload.get("actor").and_then(Value::as_str).is_some_and(is_human_principal) {
        return None;
    }
    let ev_source_seq = ev.payload.get("source_seq").and_then(Value::as_u64).unwrap_or(0);
    let single_item =
        ev.payload.get("items").and_then(Value::as_array).is_none_or(|a| a.is_empty());
    for entry in state.recent_completed.iter().rev() {
        if entry.trunk_canonical != trunk_canonical {
            continue;
        }
        if ev.seq > 0 && entry.source_wake_seq > 0 && ev.seq == entry.source_wake_seq {
            return Some((
                entry.fork_principal.clone(),
                entry.origin_thread.clone(),
                entry.start_seq,
                Vec::new(),
            ));
        }
        let Some(wake_tasks) = pure_lifecycle_tasks else {
            continue;
        };
        if wake_tasks.is_empty()
            || entry.handled_tasks.is_empty()
            || !wake_tasks.iter().all(|t| entry.handled_tasks.contains(t))
        {
            continue;
        }
        if single_item && ev_source_seq > 0 && entry.orig_source_seq == ev_source_seq {
            return Some((
                entry.fork_principal.clone(),
                entry.origin_thread.clone(),
                entry.start_seq,
                Vec::new(),
            ));
        }
        let check_list: Vec<String> = wake_tasks.iter().cloned().collect();
        return Some((
            entry.fork_principal.clone(),
            entry.origin_thread.clone(),
            entry.start_seq,
            check_list,
        ));
    }
    None
}

fn confirm_completed_task_wake_redundant(
    store: &Store,
    start_seq: u64,
    check_tasks: &[String],
    ev: &StoreEvent,
) -> bool {
    if check_tasks.is_empty() {
        return !is_human_principal(&ev.actor)
            && !ev.payload.get("actor").and_then(Value::as_str).is_some_and(is_human_principal);
    }
    if is_human_or_message_wake(store, ev) {
        return false;
    }
    !task_reopened_since(store, start_seq, check_tasks)
}

fn inspect_wake_item_with_scopes(
    store: &Store,
    val: &Value,
    scopes: &mut BTreeSet<String>,
) -> (Option<String>, Option<String>, bool) {
    let raw_node = ["node_id", "post_id", "message_id", "task_id"]
        .into_iter()
        .find_map(|k| val.get(k).and_then(Value::as_str).and_then(normalize_node_ref));
    let raw_thread = ["thread_id", "threadId", "root_id"]
        .into_iter()
        .find_map(|k| val.get(k).and_then(Value::as_str).and_then(normalize_node_ref));
    let raw_task = val.get("task_id").and_then(Value::as_str).and_then(normalize_node_ref);
    if let Some(ref rn) = raw_node {
        collect_correlated_scopes(store, rn, scopes);
    }
    if let Some(ref rt) = raw_thread {
        collect_correlated_scopes(store, rt, scopes);
    }
    if let Some(ref rk) = raw_task {
        collect_correlated_scopes(store, rk, scopes);
    }
    let node = raw_node
        .as_deref()
        .and_then(|id| store.node_get(id).ok().flatten().filter(|n| !n.deleted));
    let resolved_thread = raw_node
        .as_deref()
        .and_then(|id| resolve_correlated_thread_root(store, id))
        .or_else(|| {
            raw_thread
                .as_deref()
                .and_then(|id| resolve_correlated_thread_root(store, id).or_else(|| Some(id.to_string())))
        })
        .or_else(|| raw_node.clone());
    let audit = is_audit_noise_item(val, node.as_ref());
    (raw_node, resolved_thread, audit)
}

/// Returns `true` when a wake payload (and optional referenced Store node) represents internal
/// `[task]`/`[goal]` audit chatter that must not spawn an ephemeral prefix fork.
pub fn is_audit_noise_item(payload: &Value, node: Option<&Node>) -> bool {
    if let Some(reason) = payload.get("reason").and_then(Value::as_str) {
        let low = reason.trim().to_ascii_lowercase();
        if matches!(low.as_str(), "audit" | "task_audit" | "goal_audit") {
            return true;
        }
    }
    for key in ["summary", "text", "body", "content"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str) {
            if is_audit_prefix_text(s) {
                return true;
            }
        }
    }
    if let Some(n) = node {
        if n.tags.iter().any(|t| {
            matches!(
                t.trim().to_ascii_lowercase().as_str(),
                "audit" | "task_audit" | "goal_audit" | TAG_STATE | TAG_FORK_RECEIPT
            )
        }) {
            return true;
        }
        for key in ["body", "text", "content"] {
            if let Some(s) = n.body.get(key).and_then(Value::as_str) {
                if is_audit_prefix_text(s) {
                    return true;
                }
            }
        }
    }
    false
}

fn is_audit_prefix_text(raw: &str) -> bool {
    let t = raw.trim_start();
    t.starts_with("[task] ") || t == "[task]" || t.starts_with("[goal] ") || t == "[goal]"
}

struct ForkSpawnInput<'a> {
    fork_principal: &'a str,
    trunk_bare: &'a str,
    trunk_actor: &'a Actor,
    role: Option<&'a str>,
    policy: &'a RoleForkPolicy,
    custom_cmd: Option<&'a [String]>,
    host_config_path: Option<&'a Path>,
    turn_id: &'a str,
    fork_arg: &'a str,
    tape_state_home: Option<&'a str>,
    origin_thread: &'a str,
    origin_node: Option<&'a str>,
    wake: &'a StoreEvent,
    now_ms: i64,
}

fn build_fork_spawn_args(inp: ForkSpawnInput<'_>) -> (AgentSpawnArgs, PendingForkLaunch) {
    let prompt = format_fork_wake_prompt(
        inp.wake,
        inp.origin_thread,
        inp.origin_node,
        inp.trunk_bare,
        inp.fork_principal,
        inp.turn_id,
    );
    let model = inp
        .policy
        .model
        .clone()
        .or_else(|| opt_trimmed(inp.trunk_actor.spec.get("model").and_then(Value::as_str)))
        .or_else(|| opt_trimmed(inp.trunk_actor.meta.get("model").and_then(Value::as_str)));
    let system_prompt =
        opt_trimmed(inp.trunk_actor.spec.get("system_prompt").and_then(Value::as_str));
    let skills = inp.policy.skills.clone().or_else(|| {
        inp.trunk_actor
            .spec
            .get("skills")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
    });
    let tools = inp.policy.tools.clone().or_else(|| {
        inp.trunk_actor
            .spec
            .get("tools")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
    });
    let cwd = opt_trimmed(inp.trunk_actor.spec.get("cwd").and_then(Value::as_str));
    let channel = opt_trimmed(inp.trunk_actor.meta.get("channel").and_then(Value::as_str));

    let mut tags = BTreeSet::new();
    tags.insert(TAG_EPHEMERAL.to_string());
    tags.insert(fork_of_tag(inp.trunk_bare));
    for t in &inp.trunk_actor.tags {
        let low = t.trim().to_ascii_lowercase();
        if low.is_empty()
            || matches!(
                low.as_str(),
                TAG_ACTOR
                    | TAG_AGENT
                    | TAG_OFFLINE
                    | TAG_RETIRED
                    | TAG_STANDING
                    | TAG_USER_CREATED
                    | TAG_STATUS_STARTING
                    | TAG_PAGED_OUT
                    | "service"
                    | "role:standing"
                    | "role:service"
            )
            || low.starts_with(TAG_PREFIX_ROLE)
            || low.starts_with(TAG_PREFIX_MODEL)
            || low.starts_with(TAG_PREFIX_FORK_OF)
            || low.starts_with("channel:")
        {
            continue;
        }
        tags.insert(low);
    }

    let mut meta = Map::new();
    meta.insert(TAG_EPHEMERAL.into(), json!(true));
    meta.insert(META_LIFECYCLE.into(), json!(TAG_EPHEMERAL));
    meta.insert(META_FORK_OF.into(), json!(inp.trunk_bare));
    meta.insert(META_FORK_ORIGIN_THREAD.into(), json!(inp.origin_thread));
    if let Some(nid) = inp.origin_node {
        meta.insert(META_FORK_ORIGIN_NODE.into(), json!(nid));
        meta.insert(META_ACTIVE_NODE.into(), json!(nid));
    }
    meta.insert(META_FORKED_FROM_TURN_ID.into(), json!(inp.turn_id));
    meta.insert(META_ACTIVE_TURN.into(), json!(true));
    meta.insert(META_ACTIVE_PHASE.into(), json!(ActivityPhase::Looking));
    meta.insert(META_ACTIVE_THREAD.into(), json!(inp.origin_thread));
    meta.insert(META_ACTIVE_TURN_STARTED_MS.into(), json!(inp.now_ms));
    let since_ms = if inp.wake.created_at > 0 && inp.now_ms > 0 {
        inp.wake.created_at.min(inp.now_ms)
    } else if inp.wake.created_at > 0 {
        inp.wake.created_at
    } else {
        inp.now_ms
    };
    meta.insert(crate::activity::META_ACTIVE_SINCE_MS.into(), json!(since_ms));
    if inp.wake.seq > 0 {
        meta.insert(META_ACTIVE_WAKE_SEQ.into(), json!(inp.wake.seq));
    }

    let mut env = inp.policy.env.clone();
    env.insert(ENV_FORK_OF.into(), inp.trunk_bare.to_string());
    env.insert(ENV_FORK_TURN_ID.into(), inp.turn_id.to_string());
    env.insert(ENV_FORK_ORIGIN_THREAD.into(), inp.origin_thread.to_string());
    if let Some(nid) = inp.origin_node {
        env.insert(ENV_FORK_ORIGIN_NODE.into(), nid.to_string());
    }
    if let Some(home) = inp.tape_state_home {
        env.entry("XDG_STATE_HOME".into()).or_insert_with(|| home.to_string());
    }

    let (cmd, extra_args) = if let Some(base_cmd) = inp.custom_cmd {
        // `proc://` custom commands bypass `build_process_command`'s `-p` flag (and have no stdin
        // pipe), so forward the routed wake prompt via bounded UTF-8 `IMP_PROMPT`.
        env.insert(
            ENV_CUSTOM_PROMPT.into(),
            truncate_utf8_bytes(&prompt, MAX_ENV_PROMPT_BYTES).to_string(),
        );
        let mut full = base_cmd.to_vec();
        full.extend(inp.policy.args.iter().cloned());
        full.extend(["--fork".to_string(), inp.fork_arg.to_string()]);
        (Some(full), Vec::new())
    } else {
        let mut ea = Vec::new();
        if let Some(ref cfg_override) = inp.policy.config {
            if inp.host_config_path != Some(cfg_override.as_path()) {
                ea.extend(["--config".into(), cfg_override.to_string_lossy().into_owned()]);
            }
        }
        let stack = inp
            .policy
            .stack
            .clone()
            .or_else(|| opt_trimmed(inp.trunk_actor.spec.get("stack").and_then(Value::as_str)));
        if let Some(st) = stack {
            ea.extend(["--stack".into(), st]);
        }
        ea.extend(inp.policy.args.iter().cloned());
        ea.extend(["--fork".into(), inp.fork_arg.to_string()]);
        (None, ea)
    };

    let spawn_args = AgentSpawnArgs {
        target: Some(format!("{PROC_SCHEME}://{}", inp.fork_principal)),
        principal: Some(inp.fork_principal.to_string()),
        role: inp.role.map(str::to_string),
        model,
        system_prompt,
        skills,
        tools,
        prompt: Some(prompt),
        cmd,
        cwd,
        keep_alive: Some(false),
        channel,
        tags: Some(tags.into_iter().collect()),
        meta: Some(Value::Object(meta)),
        ..AgentSpawnArgs::default()
    };
    (spawn_args, PendingForkLaunch { extra_args, env })
}

fn resolve_fork_target(trunk_actor: &Actor, turn_id: &str) -> (String, Option<String>) {
    let tape_path = opt_trimmed(
        trunk_actor.meta.get(META_LAST_COMMITTED_TAPE_PATH).and_then(Value::as_str),
    );
    let explicit_home =
        opt_trimmed(trunk_actor.meta.get(META_TAPE_STATE_HOME).and_then(Value::as_str));
    if let Some(ref tp) = tape_path {
        let p = Path::new(tp);
        let home = derive_state_home_from_tape_path(p)
            .map(|h| h.to_string_lossy().into_owned())
            .or_else(|| explicit_home.clone());
        if p.is_file() {
            return (format!("{tp}@{turn_id}"), home);
        }
        if home.is_some() {
            return (turn_id.to_string(), home);
        }
    }
    (turn_id.to_string(), explicit_home)
}

/// Derives `XDG_STATE_HOME` from a standard `<home>/impromptu/trajectories/<day>/<session>.jsonl`
/// tape path so a spawned `proc://` fork resolves `--fork <TURN_ID>` against the trunk's tape root
/// while still writing its own fresh `<session>.jsonl` file.
pub fn derive_state_home_from_tape_path(tape_path: &Path) -> Option<PathBuf> {
    let mut cur = tape_path.parent()?;
    while let Some(name) = cur.file_name().and_then(|n| n.to_str()) {
        if name == "trajectories" {
            let imp_dir = cur.parent()?;
            if imp_dir.file_name().and_then(|n| n.to_str()) == Some("impromptu") {
                return imp_dir.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf);
            }
            return None;
        }
        cur = cur.parent()?;
    }
    None
}

fn resolve_actor_role(actor: &Actor) -> Option<String> {
    let is_lifecycle_role = |r: &str| {
        r.eq_ignore_ascii_case(TAG_STANDING) || r.eq_ignore_ascii_case("service")
    };
    let normalize = |raw: &str| {
        let t = raw.trim();
        opt_trimmed(Some(t.strip_prefix(TAG_PREFIX_ROLE).unwrap_or(t)))
            .map(|r| r.to_ascii_lowercase())
    };
    actor
        .tags
        .iter()
        .chain(actor.handles_list().iter())
        .filter_map(|t| t.trim().strip_prefix(TAG_PREFIX_ROLE).and_then(normalize))
        .find(|r| !is_lifecycle_role(r))
        .or_else(|| {
            actor
                .spec
                .get("role")
                .and_then(Value::as_str)
                .and_then(normalize)
                .filter(|r| !is_lifecycle_role(r))
        })
        .or_else(|| {
            actor
                .meta
                .get("role")
                .and_then(Value::as_str)
                .and_then(normalize)
                .filter(|r| !is_lifecycle_role(r))
        })
}

fn resolve_custom_command(
    policy: &RoleForkPolicy,
    trunk: &Actor,
    imp_binary: &Path,
) -> Option<Vec<String>> {
    if let Some(ref cmd) = policy.command {
        if !cmd.is_empty() {
            return Some(cmd.clone());
        }
    }
    if let Some(items) = trunk.spec.get("cmd").and_then(extract_spec_command_items) {
        return Some(items);
    }
    if let Some(items) = trunk.spec.get("command").and_then(extract_spec_command_items) {
        // `register_agent_spec` records `spec["command"] = current_exe()` (plus `spec["args"]`) on
        // every native standing `imp` trunk; those must use the native `cmd: None` branch so
        // `build_process_command` emits `--principal`, `--role`, `--config`, `--store`, `run`, `-p`.
        if !is_native_host_command(&items, trunk, imp_binary) {
            return Some(items);
        }
    }
    None
}

fn extract_spec_command_items(v: &Value) -> Option<Vec<String>> {
    if let Some(arr) = v.as_array() {
        let items: Vec<String> = arr.iter().filter_map(|x| opt_trimmed(x.as_str())).collect();
        return (!items.is_empty()).then_some(items);
    }
    opt_trimmed(v.as_str()).map(|s| vec![s])
}

fn is_native_host_command(items: &[String], trunk: &Actor, imp_binary: &Path) -> bool {
    let [prog_raw] = items else {
        return false;
    };
    let prog = Path::new(prog_raw);
    if paths_match_binary(prog, imp_binary) {
        return true;
    }
    if std::env::current_exe().ok().is_some_and(|exe| paths_match_binary(prog, &exe)) {
        return true;
    }
    has_native_imp_spec_args(trunk)
}

fn paths_match_binary(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let strip_deleted = |p: &Path| {
        p.to_str()
            .and_then(|s| s.strip_suffix(" (deleted)"))
            .map(PathBuf::from)
            .unwrap_or_else(|| p.to_path_buf())
    };
    let (ac, bc) = (strip_deleted(a), strip_deleted(b));
    if ac == bc {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(&ac), std::fs::canonicalize(&bc)) {
        if ca == cb {
            return true;
        }
    }
    (ac.components().count() == 1 || bc.components().count() == 1)
        && ac.file_name().is_some()
        && ac.file_name() == bc.file_name()
}

fn has_native_imp_spec_args(trunk: &Actor) -> bool {
    let Some(args) = trunk.spec.get("args").and_then(Value::as_array) else {
        return false;
    };
    let has = |needle: &str| args.iter().any(|a| a.as_str() == Some(needle));
    has("--principal") && (has("run") || has("--keep-alive"))
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn has_stdio_endpoint(trunk: &Actor) -> bool {
    trunk
        .endpoints
        .iter()
        .any(|ep| parse_emit_scheme(ep).as_deref() == Some(STDIO_SCHEME))
        || trunk
            .spec
            .get("target")
            .and_then(Value::as_str)
            .is_some_and(|t| parse_emit_scheme(t).as_deref() == Some(STDIO_SCHEME))
}

fn is_capacity_limit_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("max child agents (")
        || low.contains("max spawn depth (")
        || low.contains("pool cap exceeded")
        || low.contains("max_children")
        || low.contains("max_depth")
        || low.contains("spawn limit")
}

/// Returns the canonical `fork_of:<trunk>` tag for a standing trunk principal.
pub fn fork_of_tag(trunk: &str) -> String {
    format!("{TAG_PREFIX_FORK_OF}{}", strip_agent_prefix(trunk).trim().to_ascii_lowercase())
}

/// Returns the canonical `fork_trunk:<trunk>` tag used to index [`ForkReceipt`] nodes.
pub fn fork_trunk_tag(trunk: &str) -> String {
    format!("{TAG_PREFIX_FORK_TRUNK}{}", strip_agent_prefix(trunk).trim().to_ascii_lowercase())
}

fn canonical_trunk_actor_id(trunk: &str) -> String {
    let bare = strip_agent_prefix(trunk).trim();
    canonical_actor_id(bare).unwrap_or_else(|_| format!("agent:{bare}"))
}

fn fork_receipt_id_prefix(trunk_canonical: &str) -> String {
    format!("state:{trunk_canonical}:fork-receipt:")
}

/// Returns the canonical Store node ID for a fork's [`ForkReceipt`] inside the owning trunk's
/// `ProtectedWrites`-guarded state namespace (`state:agent:<trunk>:fork-receipt:<fork>`).
pub fn fork_receipt_id(trunk: &str, fork_principal: &str) -> String {
    let trunk_canonical = canonical_trunk_actor_id(trunk);
    let key = format!("fork-receipt:{}", strip_agent_prefix(fork_principal).trim());
    format_state_node_id(&trunk_canonical, &key)
        .unwrap_or_else(|_| format!("state:{trunk_canonical}:{key}"))
}

/// Extracts the owning trunk short ID from a `fork_of:<trunk>` tag list, if present.
pub fn fork_parent_of_tags(tags: &[String]) -> Option<String> {
    tags.iter().find_map(|t| {
        let low = t.trim().to_ascii_lowercase();
        low.strip_prefix(TAG_PREFIX_FORK_OF).and_then(|p| opt_trimmed(Some(p)))
    })
}

/// Extracts the owning trunk short ID from an [`Actor`], if it is an ephemeral prefix fork.
pub fn fork_parent_of_actor(actor: &Actor) -> Option<String> {
    fork_parent_of_tags(&actor.tags)
        .or_else(|| {
            opt_trimmed(actor.meta.get(META_FORK_OF).and_then(Value::as_str))
                .map(|s| strip_agent_prefix(&s).to_ascii_lowercase())
        })
        .or_else(|| {
            [actor.meta.get("tags"), actor.spec.get("tags")].into_iter().find_map(|val| {
                let arr = val?.as_array()?;
                let list: Vec<String> =
                    arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
                fork_parent_of_tags(&list)
            })
        })
}

/// Extracts the owning trunk short ID from a [`ChildSpec`], if it is an ephemeral prefix fork.
pub fn fork_parent_of_spec(spec: &ChildSpec) -> Option<String> {
    fork_parent_of_tags(&spec.tags).or_else(|| {
        opt_trimmed(spec.meta.get(META_FORK_OF).and_then(Value::as_str))
            .map(|s| strip_agent_prefix(&s).to_ascii_lowercase())
    })
}

/// Returns `true` when `actor` is an ephemeral prefix fork (`fork_of:*`).
pub fn is_fork_actor(actor: &Actor) -> bool {
    fork_parent_of_actor(actor).is_some()
}

/// Returns `true` when a raw Store [`Node`] is an ephemeral prefix fork (`fork_of:*`).
pub fn is_fork_node(node: &Node) -> bool {
    fork_parent_of_tags(&node.tags).is_some()
        || node
            .body
            .pointer("/meta/fork_of")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

/// Returns `true` when `spec` describes an ephemeral prefix fork (`fork_of:*`).
pub fn is_fork_spec(spec: &ChildSpec) -> bool {
    fork_parent_of_spec(spec).is_some()
}

/// Returns `true` when a fork actor carries both offline and retired markers.
pub fn is_fork_actor_retired(actor: &Actor) -> bool {
    is_fork_actor(actor)
        && actor.offline
        && (actor.tags.iter().any(|t| t.eq_ignore_ascii_case(TAG_RETIRED))
            || actor.meta.get(META_RETIRED).and_then(Value::as_bool) == Some(true))
}

/// Returns `true` when the current process was launched as an ephemeral prefix fork.
pub fn is_fork_process_env() -> bool {
    std::env::var(ENV_FORK_OF).ok().and_then(|s| opt_trimmed(Some(&s))).is_some()
}

/// Generates a unique `<trunk>-f-<short>` principal ID (`<= 64` chars, validated).
pub fn next_fork_principal(
    trunk: &str,
    store: &Store,
    spawn: &SpawnHandle,
    counter: u64,
    origin_thread: &str,
) -> Result<String, String> {
    let bare = strip_agent_prefix(trunk).trim().to_ascii_lowercase();
    if bare.is_empty() {
        return Err("cannot generate fork principal for empty trunk id".into());
    }
    let max_prefix = MAX_FORK_PRINCIPAL_LEN.saturating_sub(3 + 6);
    let prefix: String = bare.chars().take(max_prefix).collect();
    let prefix = prefix.trim_end_matches(['-', '_', '.']);
    let prefix = if prefix.is_empty() { "a" } else { prefix };
    let self_p = spawn.config().self_principal;
    for salt in 0..1024u64 {
        let h = fnv1a_64(&format!("{bare}:{origin_thread}:{counter}:{salt}"));
        let short = format!("{:06x}", h & 0x00ff_ffff);
        let cand = format!("{prefix}-f-{short}");
        if cand == self_p || spawn.is_running(&cand) || validate_child_id(&cand).is_err() {
            continue;
        }
        if actor_get(store, &cand)?.is_none() {
            return Ok(cand);
        }
    }
    Err(format!("failed to allocate unique fork principal for '{bare}'"))
}

fn fnv1a_64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in input.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Retires an ephemeral prefix-fork actor (`ephemeral` + `retired` + `offline` + `fork_of:<trunk>`),
/// clearing active-turn metadata and endpoints.
///
/// Delegates to [`mark_actor_retired_as`] first; if a role-level standing guard declines (e.g.
/// prior to `actors.rs` exempting explicitly-ephemeral role-tagged actors), applies the identical
/// CAS retirement commit provided the actor is a `fork_of:*` without `standing`/`user_created`/
/// `service` markers.
pub fn retire_fork_actor(
    store: &Store,
    caller: Option<&Caller>,
    id: &str,
    reason: Option<&str>,
) -> Result<bool, String> {
    let Ok(aid) = canonical_actor_id(id) else {
        return Ok(false);
    };
    let caller_principal = caller
        .and_then(|c| canonical_caller_principal(&c.principal).ok())
        .unwrap_or_else(|| aid.clone());
    let retired_via_helper = mark_actor_retired_as(store, caller, id, reason)?;
    for _ in 0..4 {
        let Some(cur) = store.node_get(&aid)?.filter(|n| !n.deleted && n.has_tag(TAG_ACTOR)) else {
            return Ok(false);
        };
        let actor = Actor::from_node(&cur, None);
        let Some(trunk_bare) = fork_parent_of_actor(&actor) else {
            return Ok(retired_via_helper);
        };
        if actor.tags.iter().any(|t| {
            matches!(
                t.trim().to_ascii_lowercase().as_str(),
                TAG_STANDING | TAG_USER_CREATED | "service" | "role:standing" | "role:service"
            )
        }) {
            return Ok(false);
        }
        let ftag = fork_of_tag(&trunk_bare);
        let mut add_tags = Vec::new();
        for needed in [TAG_EPHEMERAL, TAG_RETIRED, TAG_OFFLINE, ftag.as_str()] {
            if !cur.has_tag(needed) {
                add_tags.push(needed.to_string());
            }
        }
        let had_starting = cur.has_tag(TAG_STATUS_STARTING);
        let cur_owner = cur.owner;
        let cur_version = cur.version;
        let mut body: ActorBody = serde_json::from_value(cur.body)
            .map_err(|e| format!("decode fork actor '{aid}' body: {e}"))?;
        if !body.meta.is_object() {
            body.meta = json!({});
        }
        let mut body_changed = !body.endpoints.is_empty();
        body.endpoints.clear();
        if let Some(obj) = body.meta.as_object_mut() {
            body_changed |= clear_active_turn_meta(obj);
            if obj.get(TAG_EPHEMERAL).and_then(Value::as_bool) != Some(true) {
                obj.insert(TAG_EPHEMERAL.into(), json!(true));
                body_changed = true;
            }
            if obj.get(META_RETIRED).and_then(Value::as_bool) != Some(true) {
                obj.insert(META_RETIRED.into(), json!(true));
                body_changed = true;
            }
            if obj.get(META_LIFECYCLE).and_then(Value::as_str) != Some(TAG_RETIRED) {
                obj.insert(META_LIFECYCLE.into(), json!(TAG_RETIRED));
                body_changed = true;
            }
            if !obj.contains_key(META_RETIRED_AT_MS) {
                obj.insert(META_RETIRED_AT_MS.into(), json!(store.now_ms()));
                body_changed = true;
            }
            if !obj.contains_key(META_RETIRED_REASON) {
                if let Some(r) = opt_trimmed(reason) {
                    obj.insert(META_RETIRED_REASON.into(), json!(r));
                    body_changed = true;
                }
            }
            if obj.get(META_FORK_OF).and_then(Value::as_str).is_none() {
                obj.insert(META_FORK_OF.into(), json!(trunk_bare));
                body_changed = true;
            }
        }
        let mut ops = Vec::new();
        if body_changed {
            ops.push(CommitOp::PutNode {
                id: Some(aid.clone()),
                tags: Vec::new(),
                owner: cur_owner,
                body: serde_json::to_value(&body).map_err(|e| e.to_string())?,
            });
        }
        if !add_tags.is_empty() {
            ops.push(CommitOp::AddTags {
                id: aid.clone(),
                tags: add_tags,
                actor: caller_principal.clone(),
            });
        }
        let retire_caller = Caller::raw(caller_principal.clone());
        if !ops.is_empty() {
            match store.commit_as(
                &retire_caller,
                &[Precondition::NodeVersion { id: aid.clone(), expected: cur_version }],
                &ops,
            ) {
                Ok(_) => {}
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        if had_starting {
            crate::actor_bridge::watchdog::remove_actor_tags_host(
                store,
                &retire_caller,
                &aid,
                vec![TAG_STATUS_STARTING.to_string()],
            )?;
        }
        return Ok(true);
    }
    Err(format!("retire_fork_actor CAS contention exceeded for '{aid}'"))
}

#[derive(Default)]
struct ForkTouchedSummary {
    nodes: Vec<String>,
    tasks: Vec<String>,
    terminal_tasks: BTreeSet<String>,
    last_terminal_seq: u64,
}

fn event_has_terminal_task_status(payload: &Value) -> bool {
    let is_terminal = |s: &str| matches!(s.trim().to_ascii_lowercase().as_str(), "approved" | "done");
    if payload.get("tags").and_then(Value::as_array).is_some_and(|tags| {
        tags.iter()
            .filter_map(Value::as_str)
            .any(|t| t.trim().strip_prefix("status:").is_some_and(is_terminal))
    }) {
        return true;
    }
    for slot in [payload.get("status"), payload.get("body").and_then(|b| b.get("status"))] {
        if slot.and_then(Value::as_str).is_some_and(is_terminal) {
            return true;
        }
    }
    false
}

fn collect_fork_touched_nodes(
    store: &Store,
    fork_bare: &str,
    start_seq: u64,
) -> ForkTouchedSummary {
    let fork_canonical = format!("agent:{fork_bare}");
    let Ok(events) = store.events_since(start_seq, Some(MAX_FORK_EVENT_SCAN)) else {
        return ForkTouchedSummary::default();
    };
    let mut candidate_ids = BTreeSet::new();
    let mut terminal_candidates = BTreeSet::new();
    let mut last_terminal_seq = 0u64;
    for ev in events {
        let actor = ev.actor.trim();
        if actor != fork_canonical && actor != fork_bare {
            continue;
        }
        if matches!(ev.kind.as_str(), "task.approved" | "task.promoted" | "task.done") {
            if let Some(id) = normalize_node_ref(&ev.target) {
                terminal_candidates.insert(id);
                last_terminal_seq = last_terminal_seq.max(ev.seq);
            }
            continue;
        }
        if !matches!(
            StoreEventKind::parse(&ev.kind),
            Some(
                StoreEventKind::NodePut
                    | StoreEventKind::NodeTagsAdded
                    | StoreEventKind::NodeTagsRemoved
            )
        ) {
            continue;
        }
        let raw_id = ev
            .payload
            .get("id")
            .and_then(Value::as_str)
            .or(Some(ev.target.as_str()))
            .and_then(normalize_node_ref);
        if let Some(id) = raw_id {
            if !id.starts_with("agent:")
                && !id.starts_with("human:")
                && !id.starts_with("state:")
                && !id.starts_with("fork-receipt:")
            {
                if matches!(
                    StoreEventKind::parse(&ev.kind),
                    Some(StoreEventKind::NodePut | StoreEventKind::NodeTagsAdded)
                ) && event_has_terminal_task_status(&ev.payload)
                {
                    terminal_candidates.insert(id.clone());
                    last_terminal_seq = last_terminal_seq.max(ev.seq);
                }
                candidate_ids.insert(id);
            }
        }
    }
    let mut summary = ForkTouchedSummary { last_terminal_seq, ..ForkTouchedSummary::default() };
    for id in candidate_ids {
        let Some(node) = store.node_get(&id).ok().flatten().filter(|n| !n.deleted) else {
            continue;
        };
        if is_non_post_node(&node) || node.has_tag(TAG_FORK_RECEIPT) {
            continue;
        }
        if node.has_tag(TAG_TASK) {
            if terminal_candidates.contains(&id) {
                summary.terminal_tasks.insert(id.clone());
            }
            if summary.tasks.len() < MAX_RECEIPT_NODES {
                summary.tasks.push(id.clone());
            }
        }
        if summary.nodes.len() < MAX_RECEIPT_NODES {
            summary.nodes.push(id);
        }
    }
    for id in terminal_candidates {
        if !summary.terminal_tasks.contains(&id)
            && store
                .node_get(&id)
                .ok()
                .flatten()
                .filter(|n| !n.deleted)
                .is_some_and(|n| n.has_tag(TAG_TASK))
        {
            summary.terminal_tasks.insert(id);
        }
    }
    summary
}

fn build_receipt_summary(
    status: ForkReceiptStatus,
    exit_summary: &str,
    last_turn_summary: Option<&str>,
    node_count: usize,
    task_count: usize,
) -> String {
    match status {
        ForkReceiptStatus::Completed => {
            if let Some(s) = last_turn_summary.filter(|s| !s.trim().is_empty()) {
                compact_summary(s)
            } else {
                format!("completed cleanly (nodes: {node_count}, tasks: {task_count})")
            }
        }
        ForkReceiptStatus::Failed | ForkReceiptStatus::Aborted | ForkReceiptStatus::SpawnFailed => {
            let base = match last_turn_summary.filter(|s| !s.trim().is_empty()) {
                Some(s) => format!("fork {} ({exit_summary}): {s}", status.as_str()),
                None => format!("fork {} ({exit_summary})", status.as_str()),
            };
            compact_summary(&base)
        }
    }
}

/// Collapses arbitrary text into a concise single-line summary capped at
/// [`MAX_RECEIPT_SUMMARY_CHARS`] (never embedding multi-line raw tool transcripts).
pub fn compact_summary(raw: &str) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_preview_chars(&collapsed, MAX_RECEIPT_SUMMARY_CHARS).0
}

/// Persists a [`ForkReceipt`] node inside the owning trunk's `ProtectedWrites`-guarded state
/// namespace (`state:agent:<trunk>:fork-receipt:<fork>`) with deterministic tags (`state`,
/// `fork_receipt`, `fork_trunk:<trunk>`, and `fork_receipt:unconsumed` or
/// `fork_receipt:consumed`).
pub fn persist_fork_receipt(
    store: &Store,
    caller: &Caller,
    receipt: &ForkReceipt,
    unconsumed: bool,
) -> Result<(), String> {
    let trunk_bare = strip_agent_prefix(&receipt.trunk).trim();
    let owner = canonical_actor_id(trunk_bare)?;
    let fork_bare = strip_agent_prefix(&receipt.fork_principal).trim();
    if fork_bare.is_empty() {
        return Err("fork receipt missing fork_principal".into());
    }
    let expected_id = format_state_node_id(&owner, &format!("fork-receipt:{fork_bare}"))?;
    if receipt.id != expected_id {
        return Err(format!(
            "fork receipt id '{}' must match protected state id '{expected_id}'",
            receipt.id
        ));
    }
    let state_tag = if unconsumed {
        TAG_FORK_RECEIPT_UNCONSUMED
    } else {
        TAG_FORK_RECEIPT_CONSUMED
    };
    let tags = vec![
        TAG_STATE.to_string(),
        TAG_FORK_RECEIPT.to_string(),
        fork_trunk_tag(trunk_bare),
        state_tag.to_string(),
    ];
    let body = if receipt.trunk == owner {
        serde_json::to_value(receipt)
    } else {
        let mut normalized = receipt.clone();
        normalized.trunk = owner.clone();
        serde_json::to_value(&normalized)
    }
    .map_err(|e| e.to_string())?;
    let op = CommitOp::PutNode {
        id: Some(expected_id),
        tags,
        owner,
        body,
    };
    store.commit_as(caller, &[], &[op]).map(|_| ()).map_err(|e| e.to_string())
}

/// Lists durable [`ForkReceipt`] nodes owned by `trunk` inside its protected
/// `state:agent:<trunk>:fork-receipt:*` namespace, sorted deterministically oldest-to-newest by
/// `(created_at_ms, source_wake_seq, id)`.
///
/// Foreign-owned, out-of-namespace, mismatched, and malformed nodes are skipped so spoofed or
/// corrupt entries can neither inject into the trunk's prompt nor stall receipt draining.
pub fn list_fork_receipts(
    store: &Store,
    trunk: &str,
    only_unconsumed: bool,
) -> Result<Vec<ForkReceipt>, String> {
    let trunk_canonical = canonical_trunk_actor_id(trunk);
    let id_prefix = fork_receipt_id_prefix(&trunk_canonical);
    let mut tags = vec![TAG_FORK_RECEIPT.to_string(), fork_trunk_tag(trunk)];
    if only_unconsumed {
        tags.push(TAG_FORK_RECEIPT_UNCONSUMED.to_string());
    }
    let nodes = store.node_query(NodeQuery {
        owner: Some(trunk_canonical.clone()),
        tags,
        limit: Some(MAX_RECEIPT_QUERY_LIMIT),
        ..NodeQuery::default()
    })?;
    let mut out = Vec::with_capacity(nodes.len());
    for n in nodes {
        if n.deleted || n.owner != trunk_canonical || !n.id.starts_with(&id_prefix) {
            continue;
        }
        let rec: ForkReceipt = match serde_json::from_value(n.body) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[role_fork] skipping malformed fork receipt '{}': {e}", n.id);
                continue;
            }
        };
        if rec.trunk != trunk_canonical || rec.id != n.id {
            eprintln!("[role_fork] skipping mismatched fork receipt '{}'", n.id);
            continue;
        }
        out.push(rec);
    }
    out.sort_by(|a, b| {
        (a.created_at_ms, a.source_wake_seq, &a.id)
            .cmp(&(b.created_at_ms, b.source_wake_seq, &b.id))
    });
    Ok(out)
}

/// Atomically drains up to the latest `max_receipts` unconsumed [`ForkReceipt`]s for `trunk`.
///
/// Older unconsumed receipts past `max_receipts` are re-tagged [`TAG_FORK_RECEIPT_DEFERRED`]
/// (keeping `fork_receipt` + `fork_trunk:<trunk>` and `consumed = false`) so they remain linked and
/// queryable in Store without flooding subsequent turns.
pub fn consume_pending_tail_receipts(
    store: &Store,
    caller: &Caller,
    trunk: &str,
    max_receipts: usize,
) -> Result<ConsumedForkReceipts, String> {
    let cap = max_receipts.max(1);
    let trunk_bare = strip_agent_prefix(trunk).trim().to_string();
    let trunk_canonical = canonical_trunk_actor_id(&trunk_bare);
    let all = list_fork_receipts(store, &trunk_canonical, true)?;
    if all.is_empty() {
        return Ok(ConsumedForkReceipts {
            trunk: trunk_bare,
            receipts: Vec::new(),
            older_deferred: 0,
        });
    }
    let split = all.len().saturating_sub(cap);
    let (older, latest) = all.split_at(split);
    let now_ms = store.now_ms();
    let actor_p = canonical_caller_principal(&caller.principal)
        .unwrap_or_else(|_| format!("agent:{trunk_bare}"));

    let mut deferred_count = 0usize;
    for rec in older {
        if transition_receipt_tag(store, caller, &actor_p, rec, TAG_FORK_RECEIPT_DEFERRED, None)? {
            deferred_count += 1;
        }
    }
    let mut consumed = Vec::with_capacity(latest.len());
    for rec in latest {
        if transition_receipt_tag(
            store,
            caller,
            &actor_p,
            rec,
            TAG_FORK_RECEIPT_CONSUMED,
            Some(now_ms),
        )? {
            let mut updated = rec.clone();
            updated.consumed = true;
            updated.consumed_at_ms = Some(now_ms);
            updated.delivered_via = Some("tail".to_string());
            consumed.push(updated);
        }
    }
    Ok(ConsumedForkReceipts {
        trunk: trunk_bare,
        receipts: consumed,
        older_deferred: deferred_count,
    })
}

fn transition_receipt_tag(
    store: &Store,
    caller: &Caller,
    actor_p: &str,
    rec: &ForkReceipt,
    new_tag: &str,
    consumed_at_ms: Option<i64>,
) -> Result<bool, String> {
    let expected_prefix = fork_receipt_id_prefix(&rec.trunk);
    for _ in 0..4 {
        let Some(cur) = store.node_get(&rec.id)?.filter(|n| !n.deleted) else {
            return Ok(false);
        };
        if cur.owner != rec.trunk
            || !cur.id.starts_with(&expected_prefix)
            || !cur.has_tag(TAG_FORK_RECEIPT_UNCONSUMED)
        {
            return Ok(false);
        }
        let mut ops = Vec::with_capacity(3);
        if let Some(ts) = consumed_at_ms {
            ops.push(CommitOp::PatchNode {
                id: rec.id.clone(),
                patch: json!({
                    "consumed": true,
                    "consumed_at_ms": ts,
                    "delivered_via": "tail",
                }),
                actor: actor_p.to_string(),
            });
        }
        ops.push(CommitOp::RemoveTags {
            id: rec.id.clone(),
            tags: vec![TAG_FORK_RECEIPT_UNCONSUMED.to_string()],
            actor: actor_p.to_string(),
        });
        ops.push(CommitOp::AddTags {
            id: rec.id.clone(),
            tags: vec![new_tag.to_string()],
            actor: actor_p.to_string(),
        });
        match store.commit_as(
            caller,
            &[Precondition::NodeVersion { id: rec.id.clone(), expected: cur.version }],
            &ops,
        ) {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!("fork receipt CAS contention exceeded for '{}'", rec.id))
}

/// Formats a deterministic, append-only trailing message summarizing drained [`ForkReceipt`]s.
/// Contains zero dynamic wall-clock timestamps and never alters `system` or prior turns `0..k`.
pub fn format_tail_receipts_message(batch: &ConsumedForkReceipts) -> String {
    let mut lines = Vec::with_capacity(batch.receipts.len() + 2);
    lines.push(format!(
        "{FORK_RECEIPT_PREFIX} {} prefix-fork outcome(s) since your last turn (already handled by the listed fork(s) — informational context only, do not re-reply or re-act on status=completed; full trajectories remain queryable in Store by trace_id/session_id):",
        batch.receipts.len()
    ));
    for r in &batch.receipts {
        lines.push(format_receipt_line(r));
    }
    if batch.older_deferred > 0 {
        lines.push(format!(
            "- ...and {} older fork receipt(s) remain queryable in Store (tags: {TAG_FORK_RECEIPT},{}).",
            batch.older_deferred,
            fork_trunk_tag(&batch.trunk)
        ));
    }
    lines.join("\n")
}

/// Formats a single [`ForkReceipt`] as one deterministic, compact line.
pub fn format_receipt_line(r: &ForkReceipt) -> String {
    let mut parts = vec![
        format!("id={}", r.id),
        format!("fork={}", r.fork_principal),
        format!("status={}", r.status.as_str()),
        format!("thread={}", r.origin_thread),
        format!("from_turn={}", r.forked_from_turn_id),
    ];
    if let Some(ref sid) = r.session_id {
        parts.push(format!("session_id={sid}"));
    }
    if let Some(ref tid) = r.trace_id {
        parts.push(format!("trace_id={tid}"));
    }
    if !r.touched_tasks.is_empty() {
        parts.push(format!("tasks=[{}]", r.touched_tasks.join(",")));
    }
    if !r.touched_nodes.is_empty() {
        parts.push(format!("nodes=[{}]", r.touched_nodes.join(",")));
    }
    let quoted = serde_json::to_string(&r.summary).unwrap_or_else(|_| "\"\"".to_string());
    parts.push(format!("summary={quoted}"));
    format!("- {}", parts.join(" "))
}

/// Formats the deterministic trailing turn prompt passed to a spawned prefix fork.
/// All dynamic wake/fork metadata lives strictly here (never in `system_prompt` or turns `0..k`).
pub fn format_fork_wake_prompt(
    wake: &StoreEvent,
    origin_thread: &str,
    origin_node: Option<&str>,
    trunk_bare: &str,
    fork_principal: &str,
    forked_from_turn_id: &str,
) -> String {
    let mut envelope = BTreeMap::new();
    envelope.insert("fork_of", json!(trunk_bare));
    envelope.insert("fork_principal", json!(fork_principal));
    envelope.insert("forked_from_turn_id", json!(forked_from_turn_id));
    envelope.insert("origin_thread", json!(origin_thread));
    if let Some(nid) = origin_node {
        envelope.insert("origin_node", json!(nid));
    }
    envelope.insert("wake_seq", json!(wake.seq));
    envelope.insert("wake_kind", json!(wake.kind));
    envelope.insert("wake_actor", json!(wake.actor));
    envelope.insert("wake_payload", canonicalize_json(&wake.payload));
    let encoded = serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".to_string());
    format!(
        "{FORK_WAKE_PREFIX} You are an ephemeral prefix-forked branch of '{trunk_bare}' handling ONLY thread '{origin_thread}' for this single wake. Reply or act on '{origin_thread}' as needed, then finish with a concise 1-2 line outcome summary.\n{encoded}"
    )
}

/// Recursively sorts JSON object keys via [`BTreeMap`] for byte-deterministic prompt formatting.
pub fn canonicalize_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> =
                map.iter().map(|(k, v)| (k.clone(), canonicalize_json(v))).collect();
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// Builds a recovery `wake.deliver` payload + immediate in-process `Event` for a failed fork.
pub(crate) fn build_recovery_wake(
    trunk_canonical: &str,
    original: &StoreEvent,
    receipt: &ForkReceipt,
) -> (String, Value, Event) {
    let dispatch_id = format!("recovery:{}:{}", receipt.fork_principal, original.seq);
    let mut payload = match original.payload.clone() {
        Value::Object(map) => map,
        other => {
            let mut m = Map::new();
            m.insert("original_payload".into(), other);
            m
        }
    };
    payload.insert("target".into(), json!(trunk_canonical));
    payload.insert(PAYLOAD_FORK_RECOVERY.into(), json!(true));
    payload.insert(PAYLOAD_FORK_DISPATCH_ID.into(), json!(dispatch_id));
    payload.insert("error_receipt_id".into(), json!(receipt.id));
    payload.insert("error_receipt".into(), serde_json::to_value(receipt).unwrap_or(Value::Null));
    payload.insert("original_wake_seq".into(), json!(original.seq));
    let payload_val = canonicalize_json(&Value::Object(payload));
    let text = format!(
        "[fork_recovery] Prefix fork '{}' failed before handling wake seq={} on thread '{}'; handle the original wake now.\n{}\noriginal_wake={}",
        receipt.fork_principal,
        original.seq,
        receipt.origin_thread,
        format_receipt_line(receipt),
        serde_json::to_string(&canonicalize_json(&original.payload))
            .unwrap_or_else(|_| "{}".to_string()),
    );
    let mut ev_payload = Map::new();
    ev_payload.insert("source".into(), json!(FORK_RECOVERY_SOURCE));
    ev_payload.insert("text".into(), json!(text));
    ev_payload.insert("turn".into(), json!(true));
    ev_payload.insert("kind".into(), json!(EVENT_WAKE_DELIVER));
    ev_payload.insert("target".into(), json!(trunk_canonical));
    ev_payload.insert(PAYLOAD_FORK_RECOVERY.into(), json!(true));
    ev_payload.insert(PAYLOAD_FORK_DISPATCH_ID.into(), json!(dispatch_id));
    ev_payload.insert("error_receipt_id".into(), json!(receipt.id));
    ev_payload.insert("thread_id".into(), json!(receipt.origin_thread));
    if let Some(ref nid) = receipt.origin_node {
        ev_payload.insert("node_id".into(), json!(nid));
    }
    ev_payload.insert("payload".into(), payload_val.clone());
    (dispatch_id, payload_val, Event::new("external", Value::Object(ev_payload)))
}

/// Builds a follow-up `wake.deliver` payload + in-process `Event` for a queued same-thread wake
/// drained after the owning fork exits.
pub(crate) fn build_followup_wake(
    trunk_canonical: &str,
    original: &StoreEvent,
    prior_receipt_id: Option<&str>,
    index: usize,
) -> (String, Value, Event) {
    let dispatch_id = format!(
        "followup:{}:{}:{index}",
        prior_receipt_id.unwrap_or("fork"),
        original.seq
    );
    let mut payload = match original.payload.clone() {
        Value::Object(map) => map,
        other => {
            let mut m = Map::new();
            m.insert("original_payload".into(), other);
            m
        }
    };
    payload.insert("target".into(), json!(trunk_canonical));
    payload.insert(PAYLOAD_FORK_FOLLOWUP.into(), json!(true));
    payload.insert(PAYLOAD_FORK_DISPATCH_ID.into(), json!(dispatch_id));
    payload.insert("original_wake_seq".into(), json!(original.seq));
    if let Some(rid) = prior_receipt_id {
        payload.insert("prior_fork_receipt_id".into(), json!(rid));
    }
    let payload_val = canonicalize_json(&Value::Object(payload));
    let text = format!(
        "[fork_followup] Serialized same-thread follow-up wake seq={} (after prior fork completed): {}",
        original.seq,
        serde_json::to_string(&canonicalize_json(&original.payload))
            .unwrap_or_else(|_| "{}".to_string()),
    );
    let mut ev_payload = Map::new();
    ev_payload.insert("source".into(), json!(FORK_FOLLOWUP_SOURCE));
    ev_payload.insert("text".into(), json!(text));
    ev_payload.insert("turn".into(), json!(true));
    ev_payload.insert("kind".into(), json!(EVENT_WAKE_DELIVER));
    ev_payload.insert("target".into(), json!(trunk_canonical));
    ev_payload.insert(PAYLOAD_FORK_FOLLOWUP.into(), json!(true));
    ev_payload.insert(PAYLOAD_FORK_DISPATCH_ID.into(), json!(dispatch_id));
    if let Some(nid) = original.payload.get("node_id").and_then(Value::as_str) {
        ev_payload.insert("node_id".into(), json!(nid));
    }
    if let Some(tid) = original.payload.get("thread_id").and_then(Value::as_str) {
        ev_payload.insert("thread_id".into(), json!(tid));
    }
    ev_payload.insert("payload".into(), payload_val.clone());
    (dispatch_id, payload_val, Event::new("external", Value::Object(ev_payload)))
}

/// Emits a durable `wake.deliver` to `Store`, preferring `STORE_PRINCIPAL`, then `preferred_actor`
/// (the exited `fork_principal`, keeping `ev.actor != trunk_canonical` on armed Admin RPC where
/// `STORE_PRINCIPAL` is rejected so `exclude_self` watchers still receive it after restart), and
/// finally `fallback_caller` over scoped RPC.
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
    if let Some(pref) = preferred_actor
        .map(|p| strip_agent_prefix(p).trim())
        .filter(|p| !p.is_empty() && *p != fallback_bare)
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

/// Extracts `(session_id, tape_path, trace_id)` from a turn's [`Context`].
pub(crate) fn extract_turn_tape_pointers(
    ctx: Option<&Context>,
) -> (Option<String>, Option<String>, Option<String>) {
    let Some(c) = ctx else {
        return (None, None, None);
    };
    let ts = c.turn_state();
    let tape = ts.plugin_state.get(TAPE_PLUGIN_STATE_KEY);
    let session_id = tape.and_then(|v| opt_trimmed(v.get("session_id").and_then(Value::as_str)));
    let tape_path = tape.and_then(|v| opt_trimmed(v.get("path").and_then(Value::as_str)));
    let tid = trace_id(&c.trusted()).and_then(|s| opt_trimmed(Some(s)));
    (session_id, tape_path, tid)
}

/// Records `session_id`/`trace_id` (and on `status == "completed"`, the exact committed tape
/// `turn_id`, `tape_path`, and `tape_state_home`) onto `agent:<principal>`'s `meta`.
///
/// Never advances `last_committed_turn_id` on errored, denied, or preempted turns.
pub fn record_actor_turn_checkpoint(
    store: &Store,
    principal: &str,
    checkpoint: &TurnCheckpoint,
) -> Result<Option<Actor>, String> {
    let bare = strip_agent_prefix(principal);
    if bare.is_empty() {
        return Ok(None);
    }
    let mut patch: Vec<(String, Option<Value>)> = Vec::new();
    if let Some(ref sid) = checkpoint.session_id {
        patch.push((META_SESSION_ID.into(), Some(json!(sid))));
    }
    if let Some(ref tid) = checkpoint.trace_id {
        patch.push((META_TRACE_ID.into(), Some(json!(tid))));
    }
    if let Some(ref st) = checkpoint.status {
        patch.push((META_LAST_TURN_STATUS.into(), Some(json!(st))));
    }
    if let Some(ref sum) = checkpoint.summary {
        let compact = compact_summary(sum);
        if !compact.is_empty() {
            patch.push((META_LAST_TURN_SUMMARY.into(), Some(json!(compact))));
        }
    }
    if checkpoint.status.as_deref() == Some("completed") {
        if let Some(turn_id) = resolve_committed_turn_id(checkpoint) {
            patch.push((META_LAST_COMMITTED_TURN_ID.into(), Some(json!(turn_id))));
            if let Some(ref tp) = checkpoint.tape_path {
                patch.push((META_LAST_COMMITTED_TAPE_PATH.into(), Some(json!(tp))));
                if let Some(home) = derive_state_home_from_tape_path(Path::new(tp)) {
                    patch.push((
                        META_TAPE_STATE_HOME.into(),
                        Some(json!(home.to_string_lossy().into_owned())),
                    ));
                }
            } else if let Some(home) = state_dir().parent().filter(|p| !p.as_os_str().is_empty()) {
                patch.push((
                    META_TAPE_STATE_HOME.into(),
                    Some(json!(home.to_string_lossy().into_owned())),
                ));
            }
        }
    } else if let Some(ref tp) = checkpoint.tape_path {
        let has_committed = actor_get(store, bare)?
            .is_some_and(|a| {
                opt_trimmed(a.meta.get(META_LAST_COMMITTED_TURN_ID).and_then(Value::as_str))
                    .is_some()
            });
        if !has_committed {
            patch.push((META_LAST_COMMITTED_TAPE_PATH.into(), Some(json!(tp))));
        }
    }
    if patch.is_empty() {
        return Ok(None);
    }
    actor_patch_meta(store, &Caller::new(bare), bare, patch, None)
}

/// Turn-boundary tape/trace metadata persisted by [`record_actor_turn_checkpoint`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnCheckpoint {
    pub status: Option<String>,
    pub turn: Option<u64>,
    pub session_id: Option<String>,
    pub tape_path: Option<String>,
    pub trace_id: Option<String>,
    pub summary: Option<String>,
}

fn resolve_committed_turn_id(cp: &TurnCheckpoint) -> Option<String> {
    let turn = cp.turn.filter(|&n| n > 0)?;
    if let Some(tp) = cp.tape_path.as_deref().and_then(|s| opt_trimmed(Some(s))) {
        // When `tape_path` is set, only commit a verified ID read from disk so `.b2` branch
        // suffixes are preserved and missing/pruned/unflushed tapes never overwrite the last
        // verified checkpoint with a synthetic `{sid}:turn-{turn}` ID.
        return find_turn_done_id_in_tape_tail(Path::new(&tp), turn);
    }
    let sid = cp.session_id.as_deref().and_then(|s| opt_trimmed(Some(s)))?;
    Some(format!("{sid}:turn-{turn}"))
}

/// Scans the trailing bytes of a flushed tape `.jsonl` with a bounded doubling window
/// (`64 KiB` up to `4 MiB`) for the exact `turn.done` record `id` matching `turn`, preserving
/// `.b2` branch-collision suffixes even when `plugin_state` pushes a record past `64 KiB`.
fn find_turn_done_id_in_tape_tail(path: &Path, turn: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let mut window = TAPE_TAIL_SCAN_INITIAL_BYTES;
    loop {
        let start = len.saturating_sub(window);
        // Include one byte before `start` when non-zero so dropping through the first newline
        // never discards a complete record that starts right on the window boundary.
        let read_from = start.saturating_sub(1);
        file.seek(SeekFrom::Start(read_from)).ok()?;
        let to_read = len - read_from;
        let mut buf = Vec::with_capacity(to_read as usize);
        (&mut file).take(to_read).read_to_end(&mut buf).ok()?;
        let slice = if start > 0 {
            match buf.iter().position(|&b| b == b'\n') {
                Some(nl) => &buf[nl + 1..],
                None => &[][..],
            }
        } else {
            &buf[..]
        };
        let text = String::from_utf8_lossy(slice);
        let collected: Vec<&str> = text.lines().collect();
        for line in collected.into_iter().rev() {
            if !line.contains("\"turn.done\"") {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if val.get("kind").and_then(Value::as_str) != Some("turn.done") {
                continue;
            }
            let rec_turn = val
                .pointer("/input/turn")
                .or_else(|| val.get("turn"))
                .and_then(Value::as_u64);
            if rec_turn == Some(turn) {
                if let Some(id) = opt_trimmed(val.get("id").and_then(Value::as_str)) {
                    return Some(id);
                }
            }
        }
        if start == 0 || window >= TAPE_TAIL_SCAN_MAX_BYTES {
            break;
        }
        window = window.saturating_mul(2).min(TAPE_TAIL_SCAN_MAX_BYTES);
    }
    None
}
