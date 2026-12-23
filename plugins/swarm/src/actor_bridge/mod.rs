//! `ActorBridge` (Agent scope) & `ActorLiveness` (Store scope): symmetric `Handle::Human` /
//! `Handle::Agent` addressing (`human://` & `agent://`), synchronous `spawn.before` Actor Node
//! pre-commit + constant-time HMAC child token minting, supervisor control-event dispatch,
//! heartbeat TTL liveness, and Store-backed agent lifecycle/escalation wiring.

pub(crate) mod escalation;
mod liveness;
mod relay;
mod review_reconcile;
mod spawn_ext;
mod store_wiring;
pub(crate) mod watchdog;
pub(crate) use watchdog::{
    collect_active_locks, is_bound_task_retirable, is_infra_node, is_owned_by_supervisor,
    is_terminal_node, is_workspace_dirty_err, is_workspace_not_found_err, live_store_parents,
};

pub use escalation::{attach_error_escalation, ErrorRelay};
pub use liveness::ActorLiveness;
pub use review_reconcile::{
    load_pending_in_review_cards, InReviewReconcileConfig, InReviewReconciler, PendingReviewCard,
    DEFAULT_IN_REVIEW_COOLDOWN_MS, DEFAULT_IN_REVIEW_POLL_INTERVAL_MS,
    DEFAULT_IN_REVIEW_STARTUP_DELAY_MS, IN_REVIEW_RECONCILE_PREFIX, IN_REVIEW_RECONCILE_SOURCE,
};
pub use store_wiring::{
    register_agent_spec, register_agent_tools, wire_store_agent_lifecycle, StoreAgentSpec,
    StoreWireResult, StoreWiringOpts, WiredStore, EVENT_WAKE_RETRY_EXHAUSTED,
    MAX_WAKE_CRASH_ATTEMPTS, REPLY_BOUNDARY_PROMPT,
};
pub use watchdog::{
    ephemeral_for_tasks, has_live_child_processes, is_actor_node_wakeable, is_ephemeral_agent,
    is_paged_out_actor, is_paged_out_wakeable_actor, prune_agent_state_nodes, AgentCapacityEntry,
    CapacitySweepReport, CapacityWatchdogConfig, NudgeAction, NudgeKind, SwarmCapacityWatchdog,
    WatchdogActionKind, WatchdogActionReport, WatchdogSkip, WatchdogSkipReason,
    DEFAULT_PAGE_IN_BACKOFF_MS, DEFAULT_PAGE_IN_MAX_ATTEMPTS, DEFAULT_PAGE_OUT_IDLE_MINS,
    EVENT_AGENT_PAGED_IN, EVENT_AGENT_PAGED_OUT, EVENT_AGENT_PAGE_IN_FAILED, EVENT_AGENT_RETIRED,
    MAX_PAGE_IN_BACKOFF_MS, META_LAST_TURN_MS, META_PAGED_OUT, META_PAGED_OUT_AT_MS,
    META_PAGED_OUT_REASON,
};

use crate::actors::{actor_get, canonical_actor_id, strip_agent_prefix};
use crate::edges::{is_node_ready, EDGE_KIND_ASSIGNED_TO, EVENT_KIND_STEER};
use crate::process::opt_trimmed;
use crate::role_fork::{
    collect_turn_start_appended_messages, consume_pending_tail_receipts,
    extract_turn_active_threads, extract_turn_tape_pointers, format_tail_receipts_message,
    is_fork_actor, is_fork_process_env, load_fork_prefix_snapshot_for_actor,
    record_actor_turn_checkpoint, resolve_actor_role, resolve_committed_turn_id,
    verify_hydrated_fork_prefix_parity, write_fork_prefix_snapshot, ForkHydrationState,
    ForkPrefixSnapshot, RoleForkConfig, RoleForkCoordinator, TurnCheckpoint, WakeForkDecision,
};
use crate::spawn::{
    SpawnHandle, EVENT_SPAWN_BEFORE, EVENT_SPAWN_EXITED, EVENT_SPAWN_RELOADED, EVENT_SPAWN_STARTED,
};
use crate::task_dispatch::{
    TaskDispatchConfig, TAG_CIRCUIT_OPEN, TAG_PARKED, TAG_STATUS_APPROVED, TAG_STATUS_BLOCKED,
    TAG_STATUS_DONE, TAG_STATUS_IN_PROGRESS, TAG_STATUS_IN_REVIEW, TAG_TASK,
};
use impromptu_core::{Context, Event, EventQueue, Func, Input, Output, Plugin};
use impromptu_turn::{ContextTurnExt, FuncToolExt, Message, OutputTurnExt, StatePatch};
use impromptu_store::{
    epoch_now_ms, watcher::truncate_preview_chars, Handle, Node, Store, StoreEvent,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

pub const ACTOR_BRIDGE_NAME: &str = "actor_bridge";
pub const ACTOR_LIVENESS_NAME: &str = "actor_liveness";
pub const HUMAN_SCHEME: &str = "human";
pub const EVENT_TRACE_ACTOR_OFFLINE: &str = "trace.actor_offline";
pub const TAG_STATUS_STARTING: &str = "status:starting";
pub const DEFAULT_ACTOR_TTL_MS: i64 = 120_000;
pub const IN_PROGRESS_CARD_PREFIX: &str = "[in_progress_card]";
pub const IN_PROGRESS_BRIEFING_SOURCE: &str = "actor_bridge:in_progress_card";
pub const IN_PROGRESS_NUDGE_SOURCE: &str = "actor_bridge:in_progress_nudge";
pub const DEFAULT_IN_PROGRESS_NUDGE_BACKOFF_MS: u64 = 30_000;
pub const MAX_IN_PROGRESS_NUDGE_BACKOFF_MS: u64 = 300_000;
pub const DEFAULT_INPROC_HEARTBEAT_INTERVAL_SECS: u64 = 30;
const MAX_BRIEFING_CARDS: usize = 8;
const MAX_BRIEFING_TITLE_CHARS: usize = 120;
const MAX_BRIEFING_ACTIVE_FORM_CHARS: usize = 160;
const MAX_BRIEFING_META_CHARS: usize = 128;

/// Configuration for [`ActorBridge`].
#[derive(Clone)]
pub struct ActorBridgeConfig {
    pub store: Store,
    pub extra_stores: Vec<Store>,
    pub spawn: SpawnHandle,
    pub default_model: Option<String>,
    pub config_path: Option<PathBuf>,
    pub store_socket: Option<PathBuf>,
    /// Optional explicit HMAC secret (used in direct/test mode; otherwise resolved from `store_socket`).
    pub store_secret: Option<Vec<u8>>,
    pub auth_scope: Option<String>,
    pub human_sink: Option<EventQueue>,
    pub poll_control_events: bool,
}

impl ActorBridgeConfig {
    pub fn new(store: Store, spawn: SpawnHandle) -> Self {
        let persistent = spawn.config().persistent;
        let cfg_p = spawn.config().config_path;
        Self {
            store,
            extra_stores: Vec::new(),
            spawn,
            default_model: None,
            config_path: cfg_p,
            store_socket: None,
            store_secret: None,
            auth_scope: None,
            human_sink: None,
            poll_control_events: persistent,
        }
    }
}

/// Optional authorization callback invoked by [`ActorBridge::handle_control_event`] for
/// non-human `supervisor:*` agent-management control events.
pub type ControlAuthorizer = Arc<dyn Fn(&impromptu_store::StoreEvent) -> bool + Send + Sync>;

#[derive(Default)]
struct ActorTurnRecord {
    turn_active: Option<bool>,
    thinking_promoted: bool,
    phase_promoted: bool,
    last_tool: Option<String>,
    last_tool_at: Option<Instant>,
    last_turn_ms: Option<i64>,
    briefed: bool,
    last_turn_was_nudge: bool,
    nudged_tasks: BTreeSet<String>,
    nudge_streak: u32,
    nudge_backoff_until: Option<Instant>,
}

impl ActorTurnRecord {
    fn stamp_turn(&mut self, active: bool) {
        self.turn_active = Some(active);
        self.thinking_promoted = false;
        self.phase_promoted = false;
        self.last_tool = None;
        self.last_tool_at = None;
        let now = epoch_now_ms();
        self.last_turn_ms = Some(self.last_turn_ms.map_or(now, |prev| prev.max(now)));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WakeStamp {
    pub(super) count: u64,
    pub(super) seq: u64,
    pub(super) at_ms: i64,
}

#[derive(Clone, Debug, Default)]
struct PageInRetryState {
    attempts: u32,
    next_retry_at_ms: i64,
    pending_wakes: Vec<StoreEvent>,
    escalated: bool,
    max_escalated_seq: u64,
}

impl PageInRetryState {
    fn push_wake(&mut self, ev: StoreEvent) {
        if ev.seq > 0 && self.pending_wakes.iter().any(|w| w.seq == ev.seq) {
            return;
        }
        if self.pending_wakes.len() >= watchdog::MAX_PENDING_PAGE_IN_WAKES {
            self.pending_wakes.remove(0);
        }
        self.pending_wakes.push(ev);
        self.pending_wakes.sort_by_key(|w| w.seq);
    }
}

#[derive(Default)]
struct BridgeRuntimeState {
    relayed_seq: BTreeMap<String, u64>,
    last_wake: BTreeMap<String, WakeStamp>,
    actors: BTreeMap<String, ActorTurnRecord>,
    fresh_spawn_principals: BTreeSet<String>,
    page_in_retries: BTreeMap<String, PageInRetryState>,
    last_pm_tasks_index: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InProgressCard {
    id: String,
    title: String,
    thread_id: Option<String>,
    channel: Option<String>,
    active_form: Option<String>,
    unblocked: bool,
}

fn has_tag(node: &Node, tag: &str) -> bool {
    node.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(tag))
}

fn load_in_progress_cards_sync(store: &Store, actor_id: &str) -> Result<Vec<InProgressCard>, String> {
    let mut task_ids = BTreeSet::new();
    for e in store.edge_list_kind(None, Some(actor_id), Some(EDGE_KIND_ASSIGNED_TO))? {
        if let Some(id) = opt_trimmed(Some(&e.src)) {
            task_ids.insert(id);
        }
    }
    for e in store.edge_list_kind(Some(actor_id), None, Some(EDGE_KIND_ASSIGNED_TO))? {
        if let Ok(Handle::Node(id)) = Handle::parse(&e.dst) {
            if let Some(clean) = opt_trimmed(Some(&id)) {
                task_ids.insert(clean);
            }
        }
    }
    let mut out = Vec::new();
    for id in task_ids {
        let Some(node) = store.node_get(&id)? else {
            continue;
        };
        if !has_tag(&node, TAG_TASK) || !has_tag(&node, TAG_STATUS_IN_PROGRESS) {
            continue;
        }
        if has_tag(&node, TAG_STATUS_DONE)
            || has_tag(&node, TAG_STATUS_IN_REVIEW)
            || has_tag(&node, TAG_STATUS_APPROVED)
        {
            continue;
        }
        let parked_reason = node
            .body
            .get("parked_reason")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)));
        let unblocked = !has_tag(&node, TAG_STATUS_BLOCKED)
            && !has_tag(&node, TAG_PARKED)
            && !has_tag(&node, TAG_CIRCUIT_OPEN)
            && parked_reason.is_none()
            && is_node_ready(store, &node.id).unwrap_or(false);
        let raw_title = node
            .body
            .get("title")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .unwrap_or_else(|| "(untitled)".into());
        let title = truncate_preview_chars(&raw_title, MAX_BRIEFING_TITLE_CHARS).0;
        let thread_id = node
            .body
            .get("thread_id")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .map(|s| truncate_preview_chars(&s, MAX_BRIEFING_META_CHARS).0);
        let channel = node
            .body
            .get("channel")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .map(|s| truncate_preview_chars(&s, MAX_BRIEFING_META_CHARS).0);
        let active_form = node
            .body
            .get("active_form")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .map(|s| truncate_preview_chars(&s, MAX_BRIEFING_ACTIVE_FORM_CHARS).0);
        out.push(InProgressCard { id: node.id, title, thread_id, channel, active_form, unblocked });
    }
    Ok(out)
}

async fn load_in_progress_cards(store: &Store, actor_id: &str) -> Result<Vec<InProgressCard>, String> {
    let st = store.clone();
    let aid = actor_id.to_string();
    tokio::task::spawn_blocking(move || load_in_progress_cards_sync(&st, &aid))
        .await
        .map_err(|e| e.to_string())?
}

fn format_card_line(c: &InProgressCard) -> String {
    let mut line = format!("- {} — {}", c.id, c.title);
    if let Some(ref ch) = c.channel {
        line.push_str(&format!(" (channel: {ch})"));
    }
    if let Some(ref tid) = c.thread_id {
        line.push_str(&format!(" (thread: {tid})"));
    }
    if let Some(ref af) = c.active_form {
        line.push_str(&format!(" [active: {af}]"));
    }
    if !c.unblocked {
        line.push_str(" [blocked/parked]");
    }
    line
}

fn format_in_progress_briefing(cards: &[InProgressCard]) -> String {
    let mut lines = Vec::with_capacity(cards.len().min(MAX_BRIEFING_CARDS) + 3);
    lines.push(format!(
        "{IN_PROGRESS_CARD_PREFIX} You hold {} assigned status:in_progress task(s):",
        cards.len()
    ));
    for c in cards.iter().take(MAX_BRIEFING_CARDS) {
        lines.push(format_card_line(c));
    }
    if cards.len() > MAX_BRIEFING_CARDS {
        lines.push(format!("- ...and {} more", cards.len() - MAX_BRIEFING_CARDS));
    }
    lines.push(
        "Continue the active task or update its status (in_review, blocked, or done) before going idle."
            .into(),
    );
    lines.join("\n")
}

fn format_in_progress_nudge(cards: &[&InProgressCard]) -> String {
    let mut lines = Vec::with_capacity(cards.len().min(MAX_BRIEFING_CARDS) + 3);
    lines.push(format!(
        "{IN_PROGRESS_CARD_PREFIX} Reminder: your turn ended with {} unblocked assigned task(s) still status:in_progress:",
        cards.len()
    ));
    for c in cards.iter().take(MAX_BRIEFING_CARDS) {
        lines.push(format_card_line(c));
    }
    if cards.len() > MAX_BRIEFING_CARDS {
        lines.push(format!("- ...and {} more", cards.len() - MAX_BRIEFING_CARDS));
    }
    lines.push(
        "Resume work, or transition the card via task_update (e.g. in_review, blocked, or done) before idling."
            .into(),
    );
    lines.join("\n")
}

fn compute_nudge_backoff(base: Duration, streak: u32) -> Duration {
    if base.is_zero() {
        return Duration::ZERO;
    }
    let factor = 1u32 << streak.min(4);
    let scaled = base.saturating_mul(factor);
    let cap = Duration::from_millis(MAX_IN_PROGRESS_NUDGE_BACKOFF_MS);
    scaled.min(cap.max(base))
}

fn spawn_event_actor_id(payload: &Value) -> Option<String> {
    let raw = payload
        .get("principal")
        .or_else(|| payload.get("agent_id"))
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)))?;
    canonical_actor_id(strip_agent_prefix(&raw)).ok()
}

/// Agent-scoped bridge synchronizing [`Spawn`] with symmetric `Store` Actor Nodes,
/// `human://` & `agent://` routes, child HMAC credentials, and `supervisor:*` control events.
#[derive(Clone)]
pub struct ActorBridge {
    pub(super) cfg: Arc<ActorBridgeConfig>,
    pub(super) watchdog: Option<CapacityWatchdogConfig>,
    pub(super) task_dispatch: Option<TaskDispatchConfig>,
    pub(super) dispatch_ledger_lock: Arc<Mutex<()>>,
    pub(super) dispatch_wake: Arc<tokio::sync::Notify>,
    pub(super) role_fork: RoleForkCoordinator,
    pub(super) control_authorizer: Option<ControlAuthorizer>,
    pub(super) tool_ctx: Arc<RwLock<Option<Context>>>,
    pub(super) paging_lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) page_in_max_attempts: u32,
    pub(super) page_in_backoff: Duration,
    in_progress_nudge_backoff: Duration,
    inproc_heartbeat_interval: Duration,
    runtime: Arc<Mutex<BridgeRuntimeState>>,
}

impl ActorBridge {
    pub fn new(cfg: ActorBridgeConfig) -> Self {
        let fork_cfg_path = cfg
            .config_path
            .clone()
            .or_else(|| cfg.spawn.config().config_path);
        let role_fork = RoleForkCoordinator::from_config_path_deferred(fork_cfg_path.as_deref());
        let this = Self {
            cfg: Arc::new(cfg),
            watchdog: None,
            task_dispatch: None,
            dispatch_ledger_lock: Arc::new(Mutex::new(())),
            dispatch_wake: Arc::new(tokio::sync::Notify::new()),
            role_fork,
            control_authorizer: None,
            tool_ctx: Arc::new(RwLock::new(None)),
            paging_lock: Arc::new(tokio::sync::Mutex::new(())),
            page_in_max_attempts: DEFAULT_PAGE_IN_MAX_ATTEMPTS,
            page_in_backoff: Duration::from_millis(DEFAULT_PAGE_IN_BACKOFF_MS),
            in_progress_nudge_backoff: Duration::from_millis(DEFAULT_IN_PROGRESS_NUDGE_BACKOFF_MS),
            inproc_heartbeat_interval: Duration::from_secs(DEFAULT_INPROC_HEARTBEAT_INTERVAL_SECS),
            runtime: Arc::new(Mutex::new(BridgeRuntimeState::default())),
        };
        this.cfg.spawn.set_extension(Some(Arc::new(this.clone())));
        this
    }

    /// Overrides the standing-role prefix-fork configuration (defaults to loading
    /// `[swarm.pools.<role>]` from `config_path`).
    pub fn with_role_fork(mut self, cfg: RoleForkConfig) -> Self {
        self.role_fork = RoleForkCoordinator::new(cfg);
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        self
    }

    /// Returns the shared [`RoleForkCoordinator`] managing standing-role prefix forks.
    pub fn role_fork(&self) -> &RoleForkCoordinator {
        &self.role_fork
    }

    pub fn with_watchdog(mut self, cfg: CapacityWatchdogConfig) -> Self {
        self.watchdog = Some(cfg);
        self
    }

    pub fn with_task_dispatcher(mut self, cfg: TaskDispatchConfig) -> Self {
        self.task_dispatch = Some(cfg);
        self
    }

    pub fn with_control_authorizer(mut self, auth: ControlAuthorizer) -> Self {
        self.control_authorizer = Some(auth);
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        self
    }

    /// Sets the base per-actor exponential backoff cooldown applied after emitting an
    /// `[in_progress_card]` pre-idle nudge (default [`DEFAULT_IN_PROGRESS_NUDGE_BACKOFF_MS`]).
    pub fn with_in_progress_nudge_backoff(mut self, backoff: Duration) -> Self {
        self.in_progress_nudge_backoff = backoff;
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        self
    }

    /// Overrides the periodic heartbeat refresh cadence for running `inproc://` children
    /// (default [`DEFAULT_INPROC_HEARTBEAT_INTERVAL_SECS`]s; `Duration::ZERO` disables).
    pub fn with_inproc_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.inproc_heartbeat_interval = interval;
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        self
    }

    /// Overrides the bounded automatic page-in retry budget and base exponential-backoff delay
    /// (defaults: [`DEFAULT_PAGE_IN_MAX_ATTEMPTS`], [`DEFAULT_PAGE_IN_BACKOFF_MS`]ms; capped at
    /// [`MAX_PAGE_IN_BACKOFF_MS`]ms). `max_attempts` is clamped to at least `1`.
    pub fn with_page_in_retry(mut self, max_attempts: u32, base_backoff: Duration) -> Self {
        self.page_in_max_attempts = max_attempts.max(1);
        self.page_in_backoff = base_backoff;
        self
    }

    pub fn store(&self) -> &Store {
        &self.cfg.store
    }

    pub fn spawn_handle(&self) -> &SpawnHandle {
        &self.cfg.spawn
    }

    pub(super) fn claim_relay_seq(&self, actor_id: &str, seq: u64) -> Option<u64> {
        if seq == 0 {
            return Some(0);
        }
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let prev = st.relayed_seq.get(actor_id).copied().unwrap_or(0);
        if seq <= prev {
            return None;
        }
        st.relayed_seq.insert(actor_id.to_string(), seq);
        Some(prev)
    }

    pub(super) fn release_relay_seq(&self, actor_id: &str, seq: u64, prev: u64) {
        if seq == 0 {
            return;
        }
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if st.relayed_seq.get(actor_id).copied() == Some(seq) {
            if prev == 0 {
                st.relayed_seq.remove(actor_id);
            } else {
                st.relayed_seq.insert(actor_id.to_string(), prev);
            }
        }
    }

    pub(super) fn advance_relayed_seq(&self, actor_id: &str, seq: u64) {
        if seq == 0 {
            return;
        }
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let entry = st.relayed_seq.entry(actor_id.to_string()).or_insert(0);
        *entry = (*entry).max(seq);
    }

    pub(super) fn should_defer_page_in(
        &self,
        actor_id: &str,
        ev: &StoreEvent,
        now_ms: i64,
        is_retry: bool,
    ) -> bool {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = st.page_in_retries.get_mut(actor_id) else {
            return false;
        };
        if entry.escalated {
            if is_retry || (ev.seq > 0 && ev.seq <= entry.max_escalated_seq) {
                return true;
            }
            // A strictly newer wake starts a fresh retry budget once the cooldown elapses.
            entry.push_wake(ev.clone());
            entry.attempts = 0;
            entry.escalated = false;
            return now_ms < entry.next_retry_at_ms;
        }
        if now_ms < entry.next_retry_at_ms {
            entry.push_wake(ev.clone());
            return true;
        }
        false
    }

    pub(super) fn earliest_pending_page_in_seq(&self, actor_id: &str) -> Option<u64> {
        let st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        st.page_in_retries
            .get(actor_id)?
            .pending_wakes
            .iter()
            .map(|w| w.seq)
            .filter(|&s| s > 0)
            .min()
    }

    pub(super) fn earliest_pending_page_in_source_seq(&self, actor_id: &str) -> Option<u64> {
        let st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        st.page_in_retries
            .get(actor_id)?
            .pending_wakes
            .iter()
            .filter_map(watchdog::wake_source_seq)
            .min()
    }

    /// Records a failed page-in attempt and returns `Some((attempts, pending_seqs))` exactly once
    /// when the retry budget is exhausted and `escalation_target` should be alerted.
    pub(super) fn record_page_in_failure(
        &self,
        actor_id: &str,
        ev: &StoreEvent,
        now_ms: i64,
    ) -> Option<(u32, Vec<u64>)> {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let entry = st.page_in_retries.entry(actor_id.to_string()).or_default();
        entry.attempts = entry.attempts.saturating_add(1);
        entry.push_wake(ev.clone());
        let delay_ms = watchdog::page_in_backoff_ms(self.page_in_backoff, entry.attempts);
        entry.next_retry_at_ms = now_ms.saturating_add(delay_ms);
        if entry.attempts >= self.page_in_max_attempts && !entry.escalated {
            entry.escalated = true;
            let pending_seqs: Vec<u64> =
                entry.pending_wakes.iter().map(|w| w.seq).filter(|&s| s > 0).collect();
            if let Some(&max_seq) = pending_seqs.iter().max() {
                entry.max_escalated_seq = entry.max_escalated_seq.max(max_seq);
            }
            return Some((entry.attempts, pending_seqs));
        }
        None
    }

    pub(super) fn due_page_in_retries(&self, now_ms: i64) -> Vec<(String, StoreEvent)> {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let BridgeRuntimeState { relayed_seq, page_in_retries, .. } = &mut *st;
        let mut due = Vec::new();
        let mut empty = Vec::new();
        for (actor_id, entry) in page_in_retries.iter_mut() {
            if entry.escalated || now_ms < entry.next_retry_at_ms {
                continue;
            }
            let floor = relayed_seq.get(actor_id).copied().unwrap_or(0);
            if floor > 0 {
                entry.pending_wakes.retain(|w| w.seq == 0 || w.seq > floor);
            }
            if let Some(first) = entry.pending_wakes.first().cloned() {
                due.push((actor_id.clone(), first));
            } else {
                empty.push(actor_id.clone());
            }
        }
        for actor_id in empty {
            page_in_retries.remove(&actor_id);
        }
        due
    }

    pub(super) fn take_page_in_pending_wakes(&self, actor_id: &str) -> Vec<StoreEvent> {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        st.page_in_retries.remove(actor_id).map(|e| e.pending_wakes).unwrap_or_default()
    }

    pub(super) fn reset_page_in_retry_backoff(&self, actor_id: &str) {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let remove = if let Some(entry) = st.page_in_retries.get_mut(actor_id) {
            entry.attempts = 0;
            entry.escalated = false;
            entry.next_retry_at_ms = 0;
            entry.pending_wakes.is_empty()
        } else {
            false
        };
        if remove {
            st.page_in_retries.remove(actor_id);
        }
    }

    pub(super) fn cancel_page_in_retry(&self, actor_id: &str) {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).page_in_retries.remove(actor_id);
    }

    pub(super) fn local_turn_active(&self, actor_id: &str) -> Option<bool> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .actors
            .get(actor_id)
            .and_then(|r| r.turn_active)
    }

    pub(super) fn local_last_turn_ms(&self, actor_id: &str) -> Option<i64> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .actors
            .get(actor_id)
            .and_then(|r| r.last_turn_ms)
    }

    pub(super) fn record_relayed_wake(&self, actor_id: &str, seq: u64) {
        let now = epoch_now_ms();
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let entry = st.last_wake.entry(actor_id.to_string()).or_default();
        entry.count = entry.count.saturating_add(1);
        entry.seq = entry.seq.max(seq);
        entry.at_ms = entry.at_ms.max(now);
    }

    pub(super) fn last_wake(&self, actor_id: &str) -> Option<WakeStamp> {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).last_wake.get(actor_id).copied()
    }

    pub(super) fn wake_snapshot(&self) -> BTreeMap<String, WakeStamp> {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).last_wake.clone()
    }

    fn set_local_turn_active(&self, actor_id: &str, active: bool) {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        st.actors.entry(actor_id.to_string()).or_default().stamp_turn(active);
    }

    fn reset_actor_session(&self, actor_id: &str) {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = st.actors.get_mut(actor_id) {
            rec.turn_active = None;
            rec.briefed = false;
            rec.last_turn_was_nudge = false;
        }
    }

    fn prune_nudged_tasks(&self, actor_id: &str, active_cards: &[InProgressCard]) {
        let active_ids: BTreeSet<&str> = active_cards.iter().map(|c| c.id.as_str()).collect();
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = st.actors.get_mut(actor_id) {
            rec.nudged_tasks.retain(|id| active_ids.contains(id.as_str()));
            if active_ids.is_empty() {
                rec.nudge_streak = 0;
            }
        }
    }

    pub(super) fn set_fresh_spawn_principal(&self, bare_principal: &str, fresh: bool) {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if fresh {
            st.fresh_spawn_principals.insert(bare_principal.to_string());
        } else {
            st.fresh_spawn_principals.remove(bare_principal);
        }
    }

    pub(super) fn take_fresh_spawn_principal(&self, bare_principal: &str) -> bool {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fresh_spawn_principals
            .remove(bare_principal)
    }

    fn last_relayed_wake_seq(&self, actor_id: &str) -> Option<u64> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_wake
            .get(actor_id)
            .map(|w| w.seq)
            .filter(|&s| s > 0)
    }

    async fn persist_inproc_turn_start(
        &self,
        store: &Store,
        bare_principal: &str,
        actor_id: &str,
        payload: &Value,
    ) {
        let st = store.clone();
        let extras = self.cfg.extra_stores.clone();
        let bare = bare_principal.to_string();
        let pl = payload.clone();
        let wake_seq = crate::activity::extract_store_trigger_seq(&pl)
            .or_else(|| self.last_relayed_wake_seq(actor_id));
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::activity::record_turn_start(&st, &bare, &pl, wake_seq);
            for ex in &extras {
                let _ = crate::activity::record_turn_start(ex, &bare, &pl, wake_seq);
            }
        })
        .await;
    }

    async fn persist_inproc_turn_thinking(&self, store: &Store, bare_principal: &str) {
        let st = store.clone();
        let extras = self.cfg.extra_stores.clone();
        let bare = bare_principal.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::activity::promote_turn_thinking(&st, &bare);
            for ex in &extras {
                let _ = crate::activity::promote_turn_thinking(ex, &bare);
            }
        })
        .await;
    }

    async fn persist_inproc_turn_promote(
        &self,
        store: &Store,
        bare_principal: &str,
        tool_name: Option<String>,
    ) {
        let st = store.clone();
        let extras = self.cfg.extra_stores.clone();
        let bare = bare_principal.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::activity::record_turn_tool_call(&st, &bare, tool_name.as_deref());
            for ex in &extras {
                let _ = crate::activity::record_turn_tool_call(ex, &bare, tool_name.as_deref());
            }
        })
        .await;
    }

    async fn persist_inproc_turn_end(&self, store: &Store, bare_principal: &str) {
        let st = store.clone();
        let extras = self.cfg.extra_stores.clone();
        let bare = bare_principal.to_string();
        // Rely on `meta.active_wake_seq` captured at `turn.start` so a newer wake relayed
        // while this turn was executing is not prematurely marked consumed.
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::activity::record_turn_end(&st, &bare, None);
            for ex in &extras {
                let _ = crate::activity::record_turn_end(ex, &bare, None);
            }
        })
        .await;
    }

    pub(super) fn spawn_inproc_heartbeat_loop(&self, stop: tokio_util::sync::CancellationToken) {
        let interval = self.inproc_heartbeat_interval;
        if interval.is_zero() {
            return;
        }
        let bridge = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                bridge.touch_running_inproc_heartbeats().await;
            }
        });
    }

    async fn touch_running_inproc_heartbeats(&self) {
        let running: Vec<String> = self
            .cfg
            .spawn
            .list(None, false)
            .into_iter()
            .filter(|c| c.running && c.scheme == crate::spawn::INPROC_SCHEME)
            .map(|c| c.principal)
            .collect();
        if running.is_empty() {
            return;
        }
        let st = self.cfg.store.clone();
        let extras = self.cfg.extra_stores.clone();
        let spawn = self.cfg.spawn.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for p in running {
                crate::actors::touch_actor_heartbeat_online_if(&st, &p, || spawn.is_running(&p));
                for ex in &extras {
                    crate::actors::touch_actor_heartbeat_online_if(ex, &p, || spawn.is_running(&p));
                }
            }
        })
        .await;
    }

    async fn handle_turn_lifecycle(&self, inp: &Input) -> Output {
        let fallback = self.cfg.spawn.config().self_principal;
        let (store, caller) = self.resolve_sender_store_and_caller(inp.ctx.as_deref(), &fallback);
        let bare = strip_agent_prefix(&caller.principal).to_string();
        let Ok(actor_id) = canonical_actor_id(&bare) else {
            return Output::default();
        };
        if !actor_id.starts_with("agent:") {
            return Output::default();
        }
        let is_inproc_child =
            inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id"));
        match inp.event.kind.as_str() {
            "step.start" => {
                if !is_inproc_child {
                    return Output::default();
                }
                let should_think = {
                    let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let rec = st.actors.entry(actor_id).or_default();
                    if rec.turn_active == Some(true)
                        && !rec.thinking_promoted
                        && !rec.phase_promoted
                    {
                        rec.thinking_promoted = true;
                        true
                    } else {
                        false
                    }
                };
                if should_think {
                    self.persist_inproc_turn_thinking(&store, &bare).await;
                }
                Output::default()
            }
            "tool.call" => {
                if !is_inproc_child {
                    return Output::default();
                }
                let tool_name = inp
                    .event
                    .payload
                    .get("name")
                    .and_then(Value::as_str)
                    .and_then(crate::activity::sanitize_active_tool_name);
                let should_promote = {
                    let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let rec = st.actors.entry(actor_id).or_default();
                    let now = Instant::now();
                    if rec.turn_active != Some(true) {
                        false
                    } else if !rec.phase_promoted {
                        rec.phase_promoted = true;
                        rec.thinking_promoted = true;
                        rec.last_tool = tool_name.clone();
                        rec.last_tool_at = Some(now);
                        true
                    } else if let Some(ref name) = tool_name {
                        if rec.last_tool.as_deref() != Some(name.as_str())
                            && rec.last_tool_at.is_none_or(|prev| {
                                now.duration_since(prev) >= Duration::from_millis(1_000)
                            })
                        {
                            rec.last_tool = Some(name.clone());
                            rec.last_tool_at = Some(now);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if should_promote {
                    self.persist_inproc_turn_promote(&store, &bare, tool_name).await;
                }
                Output::default()
            }
            "turn.parked" | "turn.error" => {
                self.set_local_turn_active(&actor_id, false);
                if is_inproc_child {
                    self.persist_inproc_turn_end(&store, &bare).await;
                }
                Output::default()
            }
            "turn.start" => {
                let source = inp.event.payload.get("source").and_then(Value::as_str).unwrap_or("");
                let trigger =
                    inp.event.payload.get("trigger_kind").and_then(Value::as_str).unwrap_or("");
                let is_nudge = source == IN_PROGRESS_NUDGE_SOURCE;
                let is_resume = source == "resume" || trigger == "resume";
                if self.role_fork.config().any_enabled() {
                    // Populate active session_id and all active root threads (including coalesced
                    // `items[]`) before flipping `turn_active = true` so a racing wake cannot
                    // double-fork or fork from a stale prior-session checkpoint.
                    let (sid, _, _) = extract_turn_tape_pointers(inp.ctx.as_deref());
                    self.role_fork.set_local_session_id(&actor_id, sid.as_deref());
                    let st_th = store.clone();
                    let pl_th = inp.event.payload.clone();
                    if let Ok(threads) = tokio::task::spawn_blocking(move || {
                        extract_turn_active_threads(&st_th, &pl_th)
                    })
                    .await
                    {
                        self.role_fork.set_local_active_threads(&actor_id, threads);
                    }
                }
                let (should_brief, has_nudged) = {
                    let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let rec = st.actors.entry(actor_id.clone()).or_default();
                    rec.stamp_turn(true);
                    rec.last_turn_was_nudge = is_nudge;
                    let brief = !is_nudge && (!rec.briefed || is_resume);
                    rec.briefed = true;
                    (brief, !rec.nudged_tasks.is_empty())
                };
                if is_inproc_child {
                    self.persist_inproc_turn_start(&store, &bare, &actor_id, &inp.event.payload)
                        .await;
                }
                if is_fork_process_env() || self.role_fork.is_tracked_fork(&bare) {
                    return Output::default();
                }
                if !should_brief && !has_nudged {
                    return Output::default();
                }
                let cards = match load_in_progress_cards(&store, &actor_id).await {
                    Ok(c) => c,
                    Err(err) => {
                        eprintln!("[actor_bridge] in_progress_card lookup failed for {actor_id}: {err}");
                        return Output::default();
                    }
                };
                if has_nudged {
                    self.prune_nudged_tasks(&actor_id, &cards);
                }
                if should_brief && !cards.is_empty() {
                    let briefing = format_in_progress_briefing(&cards);
                    return Output::default().with_patch(StatePatch {
                        append_messages: vec![Message::user(briefing)],
                        ..Default::default()
                    });
                }
                Output::default()
            }
            "turn.resumed" => {
                self.set_local_turn_active(&actor_id, true);
                if is_inproc_child {
                    self.persist_inproc_turn_start(&store, &bare, &actor_id, &inp.event.payload)
                        .await;
                }
                let reason = inp
                    .event
                    .payload
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if matches!(reason, "model_retry" | "tool_retry") {
                    return Output::default();
                }
                let cards = match load_in_progress_cards(&store, &actor_id).await {
                    Ok(c) => c,
                    Err(err) => {
                        eprintln!("[actor_bridge] in_progress_card resume lookup failed for {actor_id}: {err}");
                        return Output::default();
                    }
                };
                self.prune_nudged_tasks(&actor_id, &cards);
                if cards.is_empty() {
                    return Output::default();
                }
                // Deliver as priority-1 `steer` so a turn parked mid-`tool.exec` finishes
                // appending its `ToolResult`s before receiving the briefing message.
                let ev = Event::new(
                    EVENT_KIND_STEER,
                    json!({
                        "source": IN_PROGRESS_BRIEFING_SOURCE,
                        "text": format_in_progress_briefing(&cards),
                        "turn": true,
                    }),
                )
                .with_priority(1);
                Output { emit: vec![ev], ..Default::default() }
            }
            "turn.done" => {
                let (was_nudge, has_nudged) = {
                    let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let rec = st.actors.entry(actor_id.clone()).or_default();
                    rec.stamp_turn(false);
                    (rec.last_turn_was_nudge, !rec.nudged_tasks.is_empty())
                };
                if is_inproc_child {
                    self.persist_inproc_turn_end(&store, &bare).await;
                }
                if is_fork_process_env() || self.role_fork.is_tracked_fork(&bare) {
                    return Output::default();
                }
                let completed =
                    inp.event.payload.get("status").and_then(Value::as_str) == Some("completed");
                let stopping = inp.ctx.as_ref().is_some_and(|c| {
                    c.cancel.is_cancelled() || c.turn_state().shutting_down
                });
                if (!completed || stopping || was_nudge) && !has_nudged {
                    return Output::default();
                }
                let cards = match load_in_progress_cards(&store, &actor_id).await {
                    Ok(c) => c,
                    Err(err) => {
                        eprintln!("[actor_bridge] in_progress_card nudge lookup failed for {actor_id}: {err}");
                        return Output::default();
                    }
                };
                let now = Instant::now();
                let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                let rec = st.actors.entry(actor_id).or_default();
                let active_ids: BTreeSet<&str> = cards.iter().map(|c| c.id.as_str()).collect();
                rec.nudged_tasks.retain(|id| active_ids.contains(id.as_str()));
                if active_ids.is_empty() {
                    rec.nudge_streak = 0;
                    return Output::default();
                }
                if !completed || stopping || was_nudge {
                    return Output::default();
                }
                if rec.nudge_backoff_until.is_some_and(|until| now < until) {
                    return Output::default();
                }
                let eligible: Vec<&InProgressCard> = cards
                    .iter()
                    .filter(|c| c.unblocked && !rec.nudged_tasks.contains(&c.id))
                    .collect();
                if eligible.is_empty() {
                    return Output::default();
                }
                let ids: Vec<String> = eligible.iter().map(|c| c.id.clone()).collect();
                for id in &ids {
                    rec.nudged_tasks.insert(id.clone());
                }
                let next_backoff =
                    compute_nudge_backoff(self.in_progress_nudge_backoff, rec.nudge_streak);
                rec.nudge_streak = rec.nudge_streak.saturating_add(1);
                rec.nudge_backoff_until = (!next_backoff.is_zero()).then(|| now + next_backoff);
                let nudge = Event::new(
                    "external",
                    json!({
                        "source": IN_PROGRESS_NUDGE_SOURCE,
                        "text": format_in_progress_nudge(&eligible),
                        "turn": true,
                        "task_ids": ids,
                        "backoff_ms": next_backoff.as_millis() as u64,
                    }),
                );
                Output { emit: vec![nudge], ..Default::default() }
            }
            _ => Output::default(),
        }
    }

    /// Routes a `wake.deliver` targeting this process's own standing principal through
    /// [`RoleForkCoordinator`] (shared with `relay_wake_deliver` via the per-`seq` decision cache).
    pub(super) async fn decide_self_wake(
        &self,
        ev: &StoreEvent,
    ) -> Result<WakeForkDecision, String> {
        let self_bare = strip_agent_prefix(&self.cfg.spawn.config().self_principal).to_string();
        let canonical = canonical_actor_id(&self_bare).unwrap_or_else(|_| format!("agent:{self_bare}"));
        let mid_turn = self.local_turn_active(&canonical);
        self.role_fork
            .route_wake(&self.cfg.store, &self.cfg.spawn, &canonical, ev, mid_turn, epoch_now_ms())
            .await
    }

    /// Rejects calls from a hydrated prefix fork to a tool schema that was retained strictly for
    /// trunk KV-cache prefix parity (e.g. a host/UI-only plugin tool not installed in the fork).
    fn check_fork_host_only_tool(&self, inp: &Input) -> Result<(), String> {
        let Some(tool_name) = inp.event.payload.get("name").and_then(Value::as_str).map(str::trim)
        else {
            return Ok(());
        };
        if tool_name.is_empty() {
            return Ok(());
        }
        let fallback = self.cfg.spawn.config().self_principal;
        let (_, caller) = self.resolve_sender_store_and_caller(inp.ctx.as_deref(), &fallback);
        let bare = strip_agent_prefix(&caller.principal);
        let Ok(actor_id) = canonical_actor_id(bare) else {
            return Ok(());
        };
        if let Some(trunk) = self.role_fork.host_only_tool_trunk(&actor_id, tool_name) {
            return Err(format!(
                "tool '{tool_name}' is only available on the standing '{trunk}' host process, not in ephemeral prefix fork '{bare}'; defer or route this action back to '{trunk}' via store_reply"
            ));
        }
        Ok(())
    }

    /// Runs at `priority = i32::MAX` (strictly after `oop.tape` at `i32::MAX - 1`) so:
    /// - on `turn.start`, ephemeral prefix forks hydrate their trunk's authoritative committed
    ///   [`ForkPrefixSnapshot`] (`system + tools + turns[0..k]` + compaction state), while standing
    ///   trunks append unconsumed [`crate::role_fork::ForkReceipt`]s strictly at the tail after any
    ///   tape-restored `turns[0..k]` without mutating the KV-cache prefix;
    /// - on `turn.done`, standing trunks atomically persist a [`ForkPrefixSnapshot`] before
    ///   recording `last_committed_turn_id` (only after `tape` has flushed the completed turn).
    async fn handle_fork_tail(&self, inp: &Input) -> Result<Output, String> {
        let spawn_cfg = self.cfg.spawn.config();
        let fallback = spawn_cfg.self_principal.clone();
        let spawn_state_dir = spawn_cfg.state_dir.clone();
        let (store, caller) = self.resolve_sender_store_and_caller(inp.ctx.as_deref(), &fallback);
        let bare = strip_agent_prefix(&caller.principal).to_string();
        let Ok(actor_id) = canonical_actor_id(&bare) else {
            return Ok(Output::default());
        };
        if !actor_id.starts_with("agent:") {
            return Ok(Output::default());
        }
        let is_inproc_child =
            inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id"));
        let (session_id, tape_path, trace_id) = extract_turn_tape_pointers(inp.ctx.as_deref());
        let any_enabled = self.role_fork.config().any_enabled();
        let max_tail = self.role_fork.config().max_tail_receipts;
        let env_fork = is_fork_process_env() || self.role_fork.is_tracked_fork(&bare);
        let payload = inp.event.payload.clone();

        match inp.event.kind.as_str() {
            "step.start" | "model.call" => {
                if !is_inproc_child {
                    if let ForkHydrationState::Pinned(pinned) =
                        self.role_fork.hydrated_fork_prefix_for(&actor_id)
                    {
                        if let Some(ctx) = inp.ctx.as_deref() {
                            verify_hydrated_fork_prefix_parity(&pinned, &ctx.turn_state())?;
                        }
                    }
                }
                Ok(Output::default())
            }
            "turn.start" => {
                if any_enabled && !is_inproc_child {
                    self.role_fork.set_local_session_id(&actor_id, session_id.as_deref());
                }
                let hydration_state = if is_inproc_child {
                    ForkHydrationState::Absent
                } else {
                    self.role_fork.hydrated_fork_prefix_for(&actor_id)
                };
                let need_snapshot = matches!(hydration_state, ForkHydrationState::Unchecked);
                let already_hydrated = match hydration_state {
                    ForkHydrationState::Pinned(pinned) => Some(pinned),
                    ForkHydrationState::Unchecked | ForkHydrationState::Absent => None,
                };
                let st = store.clone();
                let bare_c = bare.clone();
                let caller_c = caller.clone();
                let res = tokio::task::spawn_blocking(move || {
                    let actor = actor_get(&st, &bare_c).ok().flatten();
                    let is_fork = env_fork || actor.as_ref().is_some_and(is_fork_actor);
                    let active_threads = extract_turn_active_threads(&st, &payload);
                    let fork_snap = if is_fork && need_snapshot {
                        load_fork_prefix_snapshot_for_actor(
                            &bare_c,
                            actor.as_ref(),
                            tape_path.as_deref(),
                            spawn_state_dir.as_deref(),
                        )
                    } else {
                        None
                    };
                    if (any_enabled || is_fork)
                        && (session_id.is_some() || tape_path.is_some() || trace_id.is_some())
                    {
                        let _ = record_actor_turn_checkpoint(
                            &st,
                            &bare_c,
                            &TurnCheckpoint {
                                session_id,
                                tape_path,
                                trace_id,
                                ..TurnCheckpoint::default()
                            },
                        );
                    }
                    let batch = if is_fork || actor.is_none() {
                        None
                    } else {
                        match consume_pending_tail_receipts(&st, &caller_c, &bare_c, max_tail) {
                            Ok(b) if !b.receipts.is_empty() || b.older_deferred > 0 => Some(b),
                            Ok(_) => None,
                            Err(err) => {
                                eprintln!(
                                    "[actor_bridge] fork receipt drain failed for {bare_c}: {err}"
                                );
                                None
                            }
                        }
                    };
                    let is_lead_actor = bare_c.eq_ignore_ascii_case("lead")
                        || actor.as_ref().is_some_and(|a| {
                            a.tags
                                .iter()
                                .any(|t| t.eq_ignore_ascii_case(crate::goal_pm::TAG_ROLE_LEAD))
                                || crate::role_fork::fork_parent_of_actor(a)
                                    .is_some_and(|p| strip_agent_prefix(&p).eq_ignore_ascii_case("lead"))
                        });
                    let pm_index = if is_lead_actor {
                        match crate::goal_pm::list_active_pm_tasks(
                            &st,
                            crate::goal_pm::MAX_ACTIVE_PM_TASKS_INDEX_ENTRIES,
                        ) {
                            Ok(entries) => {
                                Some(crate::goal_pm::format_active_pm_tasks_index(&entries))
                            }
                            Err(err) => {
                                eprintln!(
                                    "[actor_bridge] active PM tasks index failed for {bare_c}: {err}"
                                );
                                None
                            }
                        }
                    } else {
                        None
                    };
                    (active_threads, batch, is_fork, fork_snap, pm_index)
                })
                .await;
                let Ok((active_threads, batch, is_fork, fork_snap, pm_index)) = res else {
                    return Ok(Output::default());
                };
                self.role_fork.set_local_active_threads(&actor_id, active_threads);
                let pm_index_msg = pm_index.and_then(|rendered| {
                    let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let prev = rt.last_pm_tasks_index.get(&actor_id).cloned();
                    if !rendered.is_empty() {
                        if prev.as_deref() != Some(rendered.as_str()) {
                            rt.last_pm_tasks_index.insert(actor_id.clone(), rendered.clone());
                            return Some(Message::user(rendered));
                        }
                    } else if prev.as_deref().is_some_and(|p| !p.is_empty()) {
                        rt.last_pm_tasks_index.remove(&actor_id);
                        return Some(Message::user(format!(
                            "{} All previously listed PM-shepherded tasks have closed.",
                            crate::goal_pm::ACTIVE_PM_TASKS_INDEX_TAG
                        )));
                    }
                    None
                });
                if let (Some(snap), Some(ctx)) = (fork_snap, inp.ctx.as_deref()) {
                    let installed_tools: BTreeSet<String> = ctx
                        .funcs
                        .iter()
                        .filter(|f| f.is_tool() && !f.name.is_empty())
                        .map(|f| f.name.clone())
                        .collect();
                    let mut trailing = collect_turn_start_appended_messages(ctx);
                    if let Some(msg) = pm_index_msg {
                        trailing.push(msg);
                    }
                    let next = snap.apply_to_fork_turn_state(ctx.turn_state(), trailing);
                    self.role_fork.record_hydrated_fork_prefix(&actor_id, &snap, &installed_tools);
                    return Ok(Output::default().with_next(next));
                }
                if is_fork && need_snapshot {
                    self.role_fork.record_fork_hydration_absent(&actor_id);
                }
                if let (Some(pinned), Some(ctx)) = (already_hydrated, inp.ctx.as_deref()) {
                    let mut next = ctx.turn_state();
                    next.system_prompt = pinned.system_prompt;
                    next.tool_specs = pinned.tool_specs;
                    next.preserve_wire_tool_specs = true;
                    next.tainted |= pinned.tainted;
                    if let Some(msg) = pm_index_msg {
                        std::sync::Arc::make_mut(&mut next.messages).push(msg);
                    }
                    return Ok(Output::default().with_next(next));
                }
                let mut append_messages = Vec::new();
                if let Some(b) = batch {
                    append_messages.push(Message::user(format_tail_receipts_message(&b)));
                }
                if let Some(msg) = pm_index_msg {
                    append_messages.push(msg);
                }
                if !append_messages.is_empty() {
                    return Ok(Output::default().with_patch(StatePatch {
                        append_messages,
                        ..Default::default()
                    }));
                }
                Ok(Output::default())
            }
            "turn.error" | "turn.done" => {
                self.role_fork.clear_local_active_threads(&actor_id);
                let is_err = inp.event.kind == "turn.error";
                let stopping = inp.ctx().is_some_and(|c| {
                    c.cancel.is_cancelled() || c.shutting_down || c.turn_state().shutting_down
                });
                let force_stop = !is_err
                    && payload.get("status").and_then(Value::as_str) == Some("preempted")
                    && payload.get("force_stop").and_then(Value::as_bool) == Some(true);
                let status = if is_err {
                    Some("error".to_string())
                } else {
                    let raw = opt_trimmed(payload.get("status").and_then(Value::as_str));
                    // Graceful mid-turn `shutdown` emits `turn.done` with `status = "completed"`
                    // after setting `shutting_down = true`; never record an interrupted turn as a
                    // committed checkpoint or completed prefix fork.
                    if (stopping || force_stop) && raw.as_deref() == Some("completed") {
                        Some("aborted".to_string())
                    } else {
                        raw
                    }
                };
                let turn = payload.get("turn").and_then(Value::as_u64);
                let summary = if is_err {
                    payload.get("summary").or_else(|| payload.get("error"))
                } else {
                    payload
                        .get("final_text")
                        .or_else(|| payload.get("reply"))
                        .or_else(|| payload.get("error"))
                }
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)));
                let snapshot_state = if any_enabled
                    && !env_fork
                    && !is_inproc_child
                    && status.as_deref() == Some("completed")
                {
                    inp.ctx.as_deref().map(ContextTurnExt::turn_state)
                } else {
                    None
                };
                let rf_cfg = self.role_fork.config().clone();
                let pinned_turns = if snapshot_state.is_some() {
                    self.role_fork.active_fork_turn_ids_for(&bare)
                } else {
                    BTreeSet::new()
                };
                let mut cp = TurnCheckpoint {
                    status,
                    turn,
                    session_id,
                    tape_path,
                    trace_id,
                    summary,
                    prefix_path: None,
                };
                let _ = tokio::task::spawn_blocking(move || {
                    let actor = actor_get(&store, &bare).ok().flatten();
                    let is_fork = env_fork || actor.as_ref().is_some_and(is_fork_actor);
                    if let (Some(ts), Some(ref a)) = (snapshot_state, &actor) {
                        let role = resolve_actor_role(a);
                        let eligible_trunk = !is_fork
                            && !a.offline
                            && !crate::actors::is_retired_actor(a)
                            && !crate::actors::is_ephemeral_actor(a)
                            && rf_cfg.is_enabled_for_role(role.as_deref());
                        if eligible_trunk {
                            if let Some(turn_id) = resolve_committed_turn_id(&cp) {
                                let snap = ForkPrefixSnapshot::capture(
                                    &bare,
                                    &turn_id,
                                    cp.session_id.as_deref(),
                                    &ts,
                                );
                                match write_fork_prefix_snapshot(
                                    &snap,
                                    cp.tape_path.as_deref(),
                                    spawn_state_dir.as_deref(),
                                    &pinned_turns,
                                ) {
                                    Ok(Some(path)) => {
                                        cp.prefix_path = Some(path.to_string_lossy().into_owned());
                                    }
                                    Ok(None) => {}
                                    Err(err) => {
                                        eprintln!(
                                            "[role_fork] failed writing prefix snapshot for '{bare}' ({turn_id}): {err}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                    if any_enabled || is_fork {
                        let _ = record_actor_turn_checkpoint(&store, &bare, &cp);
                    }
                })
                .await;
                Ok(Output::default())
            }
            _ => Ok(Output::default()),
        }
    }
}

impl Plugin for ActorBridge {
    fn name(&self) -> &str {
        ACTOR_BRIDGE_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.role_fork.check_config()?;
        {
            use impromptu_core::{EntityScope, PluginContractMeta};
            use impromptu_core::contracts::ContextContractExt;
            ctx.declare_plugin_contract(
                PluginContractMeta::new(ACTOR_BRIDGE_NAME, EntityScope::Agent)
                    .kind(impromptu_core::contracts::PluginGroupKind::Policy)
                    .binary("impromptu-swarm")
                    .emit_schemes(&[HUMAN_SCHEME])
                    .requires(&["spawn", "store://"]),
            );
        }
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        if let Some(slot) = ctx.extensions.get::<store_wiring::RoleForkWatcherSlot>() {
            slot.bind(self.clone());
        }

        // Register symmetric `human://<id>` route on `ctx.emit_router` (`agent://<id>` is owned
        // by `Spawn` and falls back through `ActorBridge::send_fallback` for Store actors).
        let hb = self.clone();
        ctx.emit_handler(
            HUMAN_SCHEME,
            impromptu_core::annotate_contract(
                Func::on(
                    "actor_bridge.route_human",
                    std::iter::empty::<&str>(),
                    move |inp: Input, _| {
                        let hb = hb.clone();
                        async move {
                            let raw = inp
                                .name
                                .trim()
                                .strip_prefix("human://")
                                .unwrap_or(inp.name.trim())
                                .trim_end_matches('/');
                            hb.deliver_human_event_from(inp.ctx.as_deref(), raw, inp.event)?;
                            Ok(Output::default())
                        }
                    },
                ),
                "Deliver an event to Handle::Human(id) in Store (and any local human sink) via human://<id>.",
                &[],
                &[],
                &[],
                &["store"],
            ),
        );

        // Register parent-only `actor_bridge` coordination `Func` for `spawn.*` and `store.event`
        // (stripped from forked `inproc://` children via `PARENT_ONLY_INPROC_FUNCS`).
        let ab = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                ACTOR_BRIDGE_NAME,
                [
                    EVENT_SPAWN_BEFORE,
                    EVENT_SPAWN_STARTED,
                    EVENT_SPAWN_EXITED,
                    EVENT_SPAWN_RELOADED,
                    "store.event",
                ],
                move |inp: Input, _| {
                    let ab = ab.clone();
                    async move {
                        if inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                            return Ok(Output::default());
                        }
                        if inp.event.kind == EVENT_SPAWN_STARTED {
                            if let Some(aid) = spawn_event_actor_id(&inp.event.payload) {
                                ab.clear_paged_out_if_set(&aid).await;
                            }
                            return Ok(Output::default());
                        }
                        if matches!(
                            inp.event.kind.as_str(),
                            EVENT_SPAWN_EXITED | EVENT_SPAWN_RELOADED
                        ) {
                            if let Some(aid) = spawn_event_actor_id(&inp.event.payload) {
                                ab.reset_actor_session(&aid);
                            }
                            return Ok(Output::default());
                        }
                        if inp.event.kind == "store.event" {
                            if let Some(ev) = relay::parse_wrapped_store_event(&inp.event.payload) {
                                if ev.kind == crate::attention_cap::EVENT_WAKE_DELIVER {
                                    ab.relay_wake_deliver(&ev).await?;
                                } else {
                                    let _ = ab.handle_control_event(&ev).await?;
                                }
                            }
                        }
                        Ok(Output::default())
                    }
                },
            ),
            "Synchronize Spawn lifecycle events and supervisor store.event commands with symmetric Store Actor nodes.",
            &[],
            &["node:agent:*", "node:human:*"],
            &[],
            &["spawn", "store://"],
        ));

        // Separate per-actor `turn.*` hook so forked `inproc://` children inherit active-turn
        // tracking and `[in_progress_card]` briefings without inheriting parent supervisor logic.
        let ab_turn = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                "actor_bridge.turn_lifecycle",
                ["turn.start", "step.start", "tool.call", "turn.parked", "turn.resumed", "turn.error", "turn.done"],
                move |inp: Input, _| {
                    let ab_turn = ab_turn.clone();
                    async move {
                        if inp.event.kind == "tool.call" {
                            ab_turn.check_fork_host_only_tool(&inp)?;
                        }
                        Ok(ab_turn.handle_turn_lifecycle(&inp).await)
                    }
                },
            ),
            "Track per-actor active turns for mid-turn preview routing and inject [in_progress_card] briefings and single-shot nudges.",
            &[],
            &["node:agent:*"],
            &[],
            &["store://"],
        ));

        // Runs strictly after `oop.tape` (`i32::MAX - 1`) so tail fork receipts append after
        // restored `turns[0..k]` on `turn.start` and committed turn IDs are saved after flush.
        let ab_fork = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                "actor_bridge.fork_tail",
                ["turn.start", "step.start", "model.call", "turn.error", "turn.done"],
                move |inp: Input, _| {
                    let ab_fork = ab_fork.clone();
                    async move { ab_fork.handle_fork_tail(&inp).await }
                },
            )
            .with_priority(i32::MAX),
            "Append unconsumed prefix-fork receipts at the tail of turn.start and record committed tape turn checkpoints on turn.done.",
            &[],
            &["node:agent:*", "node:state:agent:*"],
            &[],
            &["store://"],
        ));

        if self.cfg.poll_control_events {
            let ab_bg = self.clone();
            let boot_seq = self.cfg.store.head_seq().unwrap_or(0);
            ctx.source(move |sink, stop| {
                let ab_bg = ab_bg.clone();
                async move {
                    if ab_bg.cfg.spawn.config().parent_sink.is_none() {
                        ab_bg.cfg.spawn.set_parent_sink(Some(sink));
                    }
                    ab_bg.spawn_control_loop(boot_seq, stop.clone());
                    ab_bg.spawn_inproc_heartbeat_loop(stop.clone());
                    if let Some(ref wd_cfg) = ab_bg.watchdog {
                        if wd_cfg.enabled {
                            ab_bg.spawn_watchdog_loop(wd_cfg.clone(), stop.clone());
                        }
                    }
                    if let Some(ref td_cfg) = ab_bg.task_dispatch {
                        if td_cfg.enabled {
                            ab_bg.spawn_task_dispatcher_loop(td_cfg.clone(), stop.clone());
                        }
                    }
                    stop.cancelled().await;
                    *ab_bg.tool_ctx.write().unwrap_or_else(|e| e.into_inner()) = None;
                }
            });
        }

        if watchdog::context_has_workspace_tools(ctx) {
            *self.tool_ctx.write().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());
        }
        self.cfg.spawn.sync_context(ctx);
        Ok(())
    }
}
