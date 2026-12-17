//! `ActorBridge` (Agent scope) & `ActorLiveness` (Store scope): symmetric `Handle::Human` /
//! `Handle::Agent` addressing (`human://` & `agent://`), synchronous `spawn.before` Actor Node
//! pre-commit + constant-time HMAC child token minting, supervisor control-event dispatch,
//! heartbeat TTL liveness, and Store-backed agent lifecycle/escalation wiring.

mod escalation;
mod liveness;
mod relay;
mod review_reconcile;
mod spawn_ext;
mod store_wiring;
mod watchdog;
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
    StoreWireResult, StoreWiringOpts, WiredStore, REPLY_BOUNDARY_PROMPT,
};
pub use watchdog::{
    ephemeral_for_tasks, has_live_child_processes, is_ephemeral_agent, is_paged_out_actor,
    prune_agent_state_nodes, AgentCapacityEntry, CapacitySweepReport, CapacityWatchdogConfig,
    NudgeAction, NudgeKind, SwarmCapacityWatchdog, WatchdogActionKind, WatchdogActionReport,
    WatchdogSkip, WatchdogSkipReason, DEFAULT_PAGE_OUT_IDLE_MINS, EVENT_AGENT_PAGED_IN,
    EVENT_AGENT_PAGED_OUT, EVENT_AGENT_RETIRED, META_LAST_TURN_MS, META_PAGED_OUT,
    META_PAGED_OUT_AT_MS, META_PAGED_OUT_REASON,
};

use crate::actors::{canonical_actor_id, strip_agent_prefix};
use crate::edges::{is_node_ready, EDGE_KIND_ASSIGNED_TO, EVENT_KIND_STEER};
use crate::process::opt_trimmed;
use crate::spawn::{
    SpawnHandle, EVENT_SPAWN_BEFORE, EVENT_SPAWN_EXITED, EVENT_SPAWN_RELOADED, EVENT_SPAWN_STARTED,
};
use crate::task_dispatch::{
    CanaryPromotionGate, TaskDispatchConfig, TAG_CIRCUIT_OPEN, TAG_PARKED, TAG_STATUS_APPROVED,
    TAG_STATUS_BLOCKED, TAG_STATUS_DONE, TAG_STATUS_IN_PROGRESS, TAG_STATUS_IN_REVIEW, TAG_TASK,
};
use impromptu_core::{Context, Event, EventQueue, Func, Input, Output, Plugin};
use impromptu_host::{ContextTurnExt, Message, OutputTurnExt, StatePatch};
use impromptu_store::{epoch_now_ms, watcher::truncate_preview_chars, Handle, Node, Store};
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

#[derive(Default)]
struct BridgeRuntimeState {
    relayed_seq: BTreeMap<String, u64>,
    last_wake: BTreeMap<String, WakeStamp>,
    actors: BTreeMap<String, ActorTurnRecord>,
    fresh_spawn_principals: BTreeSet<String>,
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
    pub(super) canary_gate: Option<Arc<dyn CanaryPromotionGate>>,
    pub(super) control_authorizer: Option<ControlAuthorizer>,
    pub(super) tool_ctx: Arc<RwLock<Option<Context>>>,
    pub(super) paging_lock: Arc<tokio::sync::Mutex<()>>,
    in_progress_nudge_backoff: Duration,
    inproc_heartbeat_interval: Duration,
    runtime: Arc<Mutex<BridgeRuntimeState>>,
}

impl ActorBridge {
    pub fn new(cfg: ActorBridgeConfig) -> Self {
        let this = Self {
            cfg: Arc::new(cfg),
            watchdog: None,
            task_dispatch: None,
            canary_gate: None,
            control_authorizer: None,
            tool_ctx: Arc::new(RwLock::new(None)),
            paging_lock: Arc::new(tokio::sync::Mutex::new(())),
            in_progress_nudge_backoff: Duration::from_millis(DEFAULT_IN_PROGRESS_NUDGE_BACKOFF_MS),
            inproc_heartbeat_interval: Duration::from_secs(DEFAULT_INPROC_HEARTBEAT_INTERVAL_SECS),
            runtime: Arc::new(Mutex::new(BridgeRuntimeState::default())),
        };
        this.cfg.spawn.set_extension(Some(Arc::new(this.clone())));
        this
    }

    pub fn with_watchdog(mut self, cfg: CapacityWatchdogConfig) -> Self {
        self.watchdog = Some(cfg);
        self
    }

    pub fn with_task_dispatcher(mut self, cfg: TaskDispatchConfig) -> Self {
        self.task_dispatch = Some(cfg);
        self
    }

    pub fn with_canary_gate(mut self, gate: Arc<dyn CanaryPromotionGate>) -> Self {
        self.canary_gate = Some(gate);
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

    async fn persist_inproc_turn_state(
        &self,
        store: &Store,
        bare_principal: &str,
        active: bool,
    ) {
        let st = store.clone();
        let extras = self.cfg.extra_stores.clone();
        let bare = bare_principal.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            let patch_one = |target_store: &Store| {
                let prev_turn_ms = crate::actors::actor_get(target_store, &bare)
                    .ok()
                    .flatten()
                    .and_then(|a| {
                        a.meta.get(watchdog::META_LAST_TURN_MS).and_then(Value::as_i64)
                    })
                    .unwrap_or(0);
                let last_turn_ms = epoch_now_ms().max(prev_turn_ms);
                let _ = crate::actors::actor_patch_meta(
                    target_store,
                    &impromptu_store::Caller::new(&bare),
                    &bare,
                    [
                        ("active_turn".into(), active.then(|| json!(true))),
                        (watchdog::META_LAST_TURN_MS.into(), Some(json!(last_turn_ms))),
                    ],
                    None,
                );
            };
            patch_one(&st);
            for ex in &extras {
                patch_one(ex);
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
            "turn.parked" => {
                self.set_local_turn_active(&actor_id, false);
                if is_inproc_child {
                    self.persist_inproc_turn_state(&store, &bare, false).await;
                }
                Output::default()
            }
            "turn.start" => {
                let source = inp.event.payload.get("source").and_then(Value::as_str).unwrap_or("");
                let trigger =
                    inp.event.payload.get("trigger_kind").and_then(Value::as_str).unwrap_or("");
                let is_nudge = source == IN_PROGRESS_NUDGE_SOURCE;
                let is_resume = source == "resume" || trigger == "resume";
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
                    self.persist_inproc_turn_state(&store, &bare, true).await;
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
                    self.persist_inproc_turn_state(&store, &bare, true).await;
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
                    self.persist_inproc_turn_state(&store, &bare, false).await;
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
}

impl Plugin for ActorBridge {
    fn name(&self) -> &str {
        ACTOR_BRIDGE_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        {
            use impromptu_host::{ContextContractExt, EntityScope, PluginContractMeta};
            ctx.declare_plugin_contract(
                PluginContractMeta::new(ACTOR_BRIDGE_NAME, EntityScope::Agent)
                    .kind(impromptu_host::plugin::PluginGroupKind::Policy)
                    .binary("impromptu-swarm")
                    .emit_schemes(&[HUMAN_SCHEME])
                    .requires(&["spawn", "store://"]),
            );
        }
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));

        // Register symmetric `human://<id>` route on `ctx.emit_router` (`agent://<id>` is owned
        // by `Spawn` and falls back through `ActorBridge::send_fallback` for Store actors).
        let hb = self.clone();
        ctx.emit_handler(
            HUMAN_SCHEME,
            impromptu_host::annotate_contract(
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
        ctx.func(impromptu_host::annotate_contract(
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
        ctx.func(impromptu_host::annotate_contract(
            Func::on(
                "actor_bridge.turn_lifecycle",
                ["turn.start", "turn.parked", "turn.resumed", "turn.done"],
                move |inp: Input, _| {
                    let ab_turn = ab_turn.clone();
                    async move { Ok(ab_turn.handle_turn_lifecycle(&inp).await) }
                },
            ),
            "Track per-actor active turns for mid-turn preview routing and inject [in_progress_card] briefings and single-shot nudges.",
            &[],
            &["node:agent:*"],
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
                            ab_bg.spawn_task_dispatcher_loop(
                                td_cfg.clone(),
                                ab_bg.canary_gate.clone(),
                                stop.clone(),
                            );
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
