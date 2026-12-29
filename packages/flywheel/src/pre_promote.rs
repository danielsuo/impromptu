//! Typed pre-promote drain event emission and bounded worker checkpoint-ack coordination.
//!
//! Invoked strictly before a `BatchTier::Binary` restart cutover (never for zero-restart
//! `UiOnly` or `DocsOnly` promotions). Emits [`EVENT_PRE_PROMOTE`] (`flywheel.pre_promote`)
//! targeting [`TARGET_PRE_PROMOTE_DRAIN`] (`node:promote.drain`) and waits up to a bounded grace
//! deadline for every live active-turn agent in the snapshot to emit [`EVENT_PRE_PROMOTE_ACK`]
//! (`flywheel.pre_promote.ack`) targeting [`TARGET_PRE_PROMOTE_ACK`], go idle/offline, or exit.

use crate::cleanup::actor_has_live_active_turn;
use crate::promote_train::EVENT_TRACE_PROMOTE_TRAIN;
use impromptu_core::state::{canonical_caller_principal, is_store_principal};
use impromptu_core::state::{
    Caller, CommitOp, Handle, Node, NodeQuery, StoreBackend, StoreBackendExt, StoreSubscription, WatchFilter,
    STORE_PRINCIPAL,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Wire schema version for pre-promote drain and acknowledgement events.
pub const PRE_PROMOTE_SCHEMA_VERSION: u32 = 1;
/// Store event kind emitted right before a binary auto-promote restart cutover.
pub const EVENT_PRE_PROMOTE: &str = "flywheel.pre_promote";
/// Store event kind emitted by an agent once its pre-promote checkpoint is saved (or it is idle).
pub const EVENT_PRE_PROMOTE_ACK: &str = "flywheel.pre_promote.ack";
/// Bare `Handle::Node` identifier for pre-promote drain broadcasts.
pub const PRE_PROMOTE_DRAIN_NODE: &str = "promote.drain";
/// Bare `Handle::Node` identifier for pre-promote agent acknowledgements.
pub const PRE_PROMOTE_ACK_NODE: &str = "promote.ack";
/// Canonical Store event target for [`EVENT_PRE_PROMOTE`].
pub const TARGET_PRE_PROMOTE_DRAIN: &str = "node:promote.drain";
/// Canonical Store event target for [`EVENT_PRE_PROMOTE_ACK`].
pub const TARGET_PRE_PROMOTE_ACK: &str = "node:promote.ack";
/// Trace action recorded on [`EVENT_TRACE_PROMOTE_TRAIN`] when a pre-promote drain finishes.
pub const ACTION_PRE_PROMOTE_DRAIN_COMPLETE: &str = "pre_promote_drain_complete";
/// Default fallback poll interval for detecting idle/offline/dead-PID transitions between
/// push-delivered ack notifications.
pub const DEFAULT_PRE_PROMOTE_POLL_INTERVAL: Duration = Duration::from_millis(250);

const TAG_ACTOR: &str = "actor";
const TAG_AGENT: &str = "agent";
const TAG_OFFLINE: &str = "offline";
const TAG_RETIRED: &str = "retired";
const TAG_PAGED_OUT: &str = "paged_out";
const TAG_PREFIX_FORK_OF: &str = "fork_of:";
const EVENT_PAGE_LIMIT: usize = 256;
const MAX_EVENT_PAGES_PER_TICK: usize = 64;

fn default_schema_version() -> u32 {
    PRE_PROMOTE_SCHEMA_VERSION
}

/// Typed payload for `flywheel.pre_promote` emitted before a binary restart cutover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrePromoteEvent {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub batch_id: u64,
    pub target_rev: u64,
    pub deadline_ms: i64,
    pub emitted_at_ms: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_agents: Vec<String>,
}

impl PrePromoteEvent {
    /// Validates a `PrePromoteEvent` at the Store event boundary.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != PRE_PROMOTE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported {EVENT_PRE_PROMOTE} schema_version {} (expected {PRE_PROMOTE_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.batch_id == 0 {
            return Err(format!("{EVENT_PRE_PROMOTE} batch_id must be > 0"));
        }
        if self.target_rev == 0 {
            return Err(format!("{EVENT_PRE_PROMOTE} target_rev must be > 0"));
        }
        if self.deadline_ms <= 0 {
            return Err(format!("{EVENT_PRE_PROMOTE} deadline_ms must be > 0"));
        }
        Ok(())
    }

    /// Parses and validates a raw JSON Store event payload into [`PrePromoteEvent`].
    pub fn parse(raw: &Value) -> Result<Self, String> {
        let ev: Self = serde_json::from_value(raw.clone())
            .map_err(|e| format!("invalid {EVENT_PRE_PROMOTE} payload: {e}"))?;
        ev.validate()?;
        Ok(ev)
    }
}

/// Readiness status reported by an agent in [`PrePromoteAckEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrePromoteAckStatus {
    CheckpointSaved,
    Idle,
}

/// Typed payload for `flywheel.pre_promote.ack` emitted after an agent handles a drain event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrePromoteAckEvent {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub batch_id: u64,
    pub target_rev: u64,
    pub agent_id: String,
    pub status: PrePromoteAckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_node_id: Option<String>,
    pub saved_at_ms: i64,
}

impl PrePromoteAckEvent {
    /// Validates a `PrePromoteAckEvent` at the Store event boundary.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != PRE_PROMOTE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported {EVENT_PRE_PROMOTE_ACK} schema_version {} (expected {PRE_PROMOTE_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.batch_id == 0 {
            return Err(format!("{EVENT_PRE_PROMOTE_ACK} batch_id must be > 0"));
        }
        if self.target_rev == 0 {
            return Err(format!("{EVENT_PRE_PROMOTE_ACK} target_rev must be > 0"));
        }
        if self.agent_id.trim().is_empty() {
            return Err(format!("{EVENT_PRE_PROMOTE_ACK} agent_id must not be empty"));
        }
        if self.status == PrePromoteAckStatus::CheckpointSaved
            && self.checkpoint_node_id.as_deref().is_none_or(|s| s.trim().is_empty())
        {
            return Err(format!(
                "{EVENT_PRE_PROMOTE_ACK} checkpoint_saved requires checkpoint_node_id"
            ));
        }
        Ok(())
    }

    /// Parses and validates a raw JSON Store event payload into [`PrePromoteAckEvent`].
    pub fn parse(raw: &Value) -> Result<Self, String> {
        let mut ev: Self = serde_json::from_value(raw.clone())
            .map_err(|e| format!("invalid {EVENT_PRE_PROMOTE_ACK} payload: {e}"))?;
        ev.validate()?;
        ev.agent_id = canonical_agent_id(&ev.agent_id)
            .ok_or_else(|| format!("{EVENT_PRE_PROMOTE_ACK} invalid agent_id '{}'", ev.agent_id))?;
        Ok(ev)
    }
}

/// Terminal outcome of a bounded pre-promote checkpoint drain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrePromoteDrainOutcome {
    /// Zero live active-turn agents were present; proceeded immediately with no wait.
    Idle,
    /// Grace window was `0`; emitted the drain event and proceeded immediately with no wait.
    Disabled,
    /// Every snapshotted active agent emitted a matching, verified ack.
    AllAcked,
    /// Every snapshotted active agent either acked or became idle/offline/exited.
    AllDrained,
    /// Grace deadline elapsed with one or more agents still pending; promotion still proceeds.
    TimedOut,
    /// Cancelled by shutdown token or operator pause before cutover.
    Cancelled,
    /// Emitting the drain event failed; logged and promotion still proceeds safely.
    EmitFailed,
}

impl PrePromoteDrainOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Disabled => "disabled",
            Self::AllAcked => "all_acked",
            Self::AllDrained => "all_drained",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::EmitFailed => "emit_failed",
        }
    }
}

/// Structured summary returned by [`drain_pre_promote`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrePromoteDrainReport {
    pub batch_id: u64,
    pub target_rev: u64,
    pub outcome: PrePromoteDrainOutcome,
    pub active_agents: Vec<String>,
    pub acked: Vec<String>,
    pub exited_or_idle: Vec<String>,
    pub timed_out: Vec<String>,
    pub waited_ms: u64,
    pub deadline_ms: i64,
}

/// Parameters for [`drain_pre_promote`].
pub struct PrePromoteDrainRequest<'a, S = std::sync::Arc<dyn StoreBackend>> {
    pub store: S,
    pub caller: &'a Caller,
    pub batch_id: u64,
    pub target_rev: u64,
    pub grace: Duration,
    pub poll_interval: Duration,
    pub stop: Option<&'a CancellationToken>,
}

fn has_tag(tags: &[String], want: &str) -> bool {
    tags.iter().any(|t| t.eq_ignore_ascii_case(want))
}

fn canonical_agent_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == STORE_PRINCIPAL
        || trimmed == "human"
        || trimmed.starts_with("human:")
    {
        return None;
    }
    let canon = canonical_caller_principal(trimmed).ok()?;
    canon.starts_with("agent:").then_some(canon)
}

fn is_fork_actor(node: &Node) -> bool {
    node.tags.iter().any(|t| {
        t.get(..TAG_PREFIX_FORK_OF.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(TAG_PREFIX_FORK_OF))
    }) || node
        .body
        .get("meta")
        .and_then(|m| m.get("fork_of"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

/// Returns `true` when `node` is an online, non-retired, non-paged-out, non-fork agent actor with
/// an active turn whose recorded local `meta.pid` (if any) is alive and non-zombie.
///
/// Transient `fork_of:<trunk>` prefix forks do not install a pre-promote checkpoint handler and
/// are excluded so the drain never waits out the full grace window for an ack they cannot send.
pub fn is_live_active_agent(node: &Node) -> bool {
    if !node.id.starts_with("agent:") && !has_tag(&node.tags, TAG_AGENT) {
        return false;
    }
    if has_tag(&node.tags, TAG_PAGED_OUT) || is_fork_actor(node) {
        return false;
    }
    let meta = node.body.get("meta");
    if meta.and_then(|m| m.get(TAG_RETIRED)).and_then(Value::as_bool) == Some(true)
        || meta.and_then(|m| m.get(TAG_PAGED_OUT)).and_then(Value::as_bool) == Some(true)
    {
        return false;
    }
    actor_has_live_active_turn(node)
}

/// Snapshots all canonical `agent:<id>` principals currently reporting a live active turn.
pub fn collect_live_active_agents(store: &dyn StoreBackend) -> Result<BTreeSet<String>, String> {
    let nodes = store.node_query(NodeQuery {
        tags: vec![TAG_ACTOR.to_string()],
        exclude_tags: vec![TAG_RETIRED.to_string(), TAG_OFFLINE.to_string()],
        ..Default::default()
    })?;
    let mut active = BTreeSet::new();
    for node in &nodes {
        if is_live_active_agent(node) {
            if let Some(id) = canonical_agent_id(&node.id) {
                active.insert(id);
            }
        }
    }
    Ok(active)
}

fn is_authorized_ack_actor(event_actor: &str, ack_agent_id: &str) -> bool {
    is_store_principal(event_actor)
        || canonical_agent_id(event_actor).as_deref() == Some(ack_agent_id)
}

struct PollDelta {
    next_cursor: u64,
    newly_acked: Vec<String>,
    newly_exited: Vec<String>,
}

fn poll_drain_progress(
    store: &dyn StoreBackend,
    mut cursor: u64,
    batch_id: u64,
    target_rev: u64,
    pending: &BTreeSet<String>,
) -> PollDelta {
    let mut newly_acked = Vec::new();
    let mut remaining = pending.clone();
    for _ in 0..MAX_EVENT_PAGES_PER_TICK {
        let Ok(batch) = store.events_since(cursor, Some(EVENT_PAGE_LIMIT)) else {
            break;
        };
        let Some(last_seq) = batch.last().map(|e| e.seq) else {
            break;
        };
        if last_seq <= cursor {
            break;
        }
        let batch_len = batch.len();
        for ev in batch {
            if ev.kind != EVENT_PRE_PROMOTE_ACK || ev.target != TARGET_PRE_PROMOTE_ACK {
                continue;
            }
            let Ok(ack) = PrePromoteAckEvent::parse(&ev.payload) else {
                continue;
            };
            if ack.batch_id != batch_id || ack.target_rev != target_rev {
                continue;
            }
            if !is_authorized_ack_actor(&ev.actor, &ack.agent_id) {
                eprintln!(
                    "[flywheel.pre_promote] ignoring spoofed ack for {} from actor {}",
                    ack.agent_id, ev.actor
                );
                continue;
            }
            if remaining.remove(&ack.agent_id) {
                newly_acked.push(ack.agent_id);
            }
        }
        cursor = last_seq;
        if remaining.is_empty() || batch_len < EVENT_PAGE_LIMIT {
            break;
        }
    }

    let mut newly_exited = Vec::new();
    for agent_id in &remaining {
        match store.node_get(agent_id) {
            Ok(Some(node)) if is_live_active_agent(&node) => {}
            Ok(Some(_)) | Ok(None) => newly_exited.push(agent_id.clone()),
            Err(_) => {}
        }
    }
    PollDelta { next_cursor: cursor, newly_acked, newly_exited }
}

fn emit_drain_trace(store: &dyn StoreBackend, caller: &Caller, report: &PrePromoteDrainReport) {
    let _ = store.commit_as(
        caller,
        &[],
        &[CommitOp::EmitEvent {
            kind: EVENT_TRACE_PROMOTE_TRAIN.to_string(),
            actor: caller.principal.clone(),
            target: format!("batch:{}", report.batch_id),
            payload: json!({
                "action": ACTION_PRE_PROMOTE_DRAIN_COMPLETE,
                "batch_id": report.batch_id,
                "target_rev": report.target_rev,
                "outcome": report.outcome.as_str(),
                "active_agents": report.active_agents,
                "acked": report.acked,
                "exited_or_idle": report.exited_or_idle,
                "timed_out": report.timed_out,
                "waited_ms": report.waited_ms,
                "deadline_ms": report.deadline_ms,
            }),
        }],
    );
}

async fn wait_for_ack_or_tick(
    sub: &mut Option<StoreSubscription>,
    stop: Option<&CancellationToken>,
    step: Duration,
) -> bool {
    let stop_fut = async {
        match stop {
            Some(tok) => tok.cancelled().await,
            None => std::future::pending::<()>().await,
        }
    };
    let recv_fut = async {
        match sub.as_mut() {
            Some(s) => s.recv().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        () = stop_fut => true,
        msg = recv_fut => {
            if msg.is_none() {
                *sub = None;
            } else if let Some(s) = sub.as_mut() {
                while s.try_recv().is_some() {}
            }
            false
        }
        () = tokio::time::sleep(step) => false,
    }
}

/// Emits [`EVENT_PRE_PROMOTE`] for a binary promotion batch and waits up to `req.grace` for every
/// live active-turn agent to ack, go idle/offline, or exit.
pub async fn drain_pre_promote<F, S>(
    req: PrePromoteDrainRequest<'_, S>,
    is_paused: F,
) -> PrePromoteDrainReport
where
    F: Fn() -> bool,
    S: Into<std::sync::Arc<dyn StoreBackend>>,
{
    let store: std::sync::Arc<dyn StoreBackend> = req.store.into();
    let batch_id = req.batch_id.max(1);
    let target_rev = req.target_rev.max(1);
    let poll_interval = req.poll_interval.max(Duration::from_millis(5));

    if req.stop.is_some_and(CancellationToken::is_cancelled) {
        return PrePromoteDrainReport {
            batch_id,
            target_rev,
            outcome: PrePromoteDrainOutcome::Cancelled,
            active_agents: Vec::new(),
            acked: Vec::new(),
            exited_or_idle: Vec::new(),
            timed_out: Vec::new(),
            waited_ms: 0,
            deadline_ms: store.now_ms().max(1),
        };
    }

    let st_snap = std::sync::Arc::clone(&store);
    let active_set =
        match tokio::task::spawn_blocking(move || collect_live_active_agents(st_snap.as_ref()))
            .await
        {
            Ok(Ok(set)) => set,
            Ok(Err(err)) => {
                eprintln!("[flywheel.pre_promote] failed listing active agents: {err}");
                BTreeSet::new()
            }
            Err(err) => {
                eprintln!("[flywheel.pre_promote] active-agent snapshot task failed: {err}");
                BTreeSet::new()
            }
        };
    let active_agents: Vec<String> = active_set.iter().cloned().collect();

    // Only abort on operator pause when we would actually enter a drain wait; an idle swarm or
    // zero-grace cutover lets an already-verified in-flight batch finish its safe checkpoint.
    if !active_set.is_empty() && !req.grace.is_zero() && is_paused() {
        return PrePromoteDrainReport {
            batch_id,
            target_rev,
            outcome: PrePromoteDrainOutcome::Cancelled,
            active_agents,
            acked: Vec::new(),
            exited_or_idle: Vec::new(),
            timed_out: Vec::new(),
            waited_ms: 0,
            deadline_ms: store.now_ms().max(1),
        };
    }

    // Subscribe strictly before emitting so an immediate ack can never be missed.
    let mut sub = if !active_set.is_empty() && !req.grace.is_zero() {
        let filter = WatchFilter::default().with_include_prefixes([PRE_PROMOTE_ACK_NODE]);
        let handle = Handle::Node(PRE_PROMOTE_ACK_NODE.to_string());
        Some(store.subscribe_filtered(Some(&[handle]), &filter))
    } else {
        None
    };

    let emitted_at_ms = store.now_ms();
    let grace_ms = i64::try_from(req.grace.as_millis()).unwrap_or(i64::MAX);
    let deadline_ms = emitted_at_ms.saturating_add(grace_ms).max(1);
    let event = PrePromoteEvent {
        schema_version: PRE_PROMOTE_SCHEMA_VERSION,
        batch_id,
        target_rev,
        deadline_ms,
        emitted_at_ms,
        active_agents: active_agents.clone(),
    };
    let payload = match serde_json::to_value(&event) {
        Ok(mut v) => {
            // `node:promote.drain` is a virtual target with no backing Store node; stamp
            // explicit unrestricted visibility so scoped-RPC child agents still receive it.
            if let Some(obj) = v.as_object_mut() {
                obj.insert("visibility".to_string(), json!([]));
            }
            v
        }
        Err(err) => {
            eprintln!("[flywheel.pre_promote] failed serializing drain event: {err}");
            return PrePromoteDrainReport {
                batch_id,
                target_rev,
                outcome: PrePromoteDrainOutcome::EmitFailed,
                active_agents,
                acked: Vec::new(),
                exited_or_idle: Vec::new(),
                timed_out: Vec::new(),
                waited_ms: 0,
                deadline_ms,
            };
        }
    };

    let st_emit = std::sync::Arc::clone(&store);
    let caller_emit = req.caller.clone();
    let emit_res = tokio::task::spawn_blocking(move || {
        st_emit.as_ref().commit_as(
            &caller_emit,
            &[],
            &[CommitOp::EmitEvent {
                kind: EVENT_PRE_PROMOTE.to_string(),
                actor: caller_emit.principal.clone(),
                target: TARGET_PRE_PROMOTE_DRAIN.to_string(),
                payload,
            }],
        )
    })
    .await;
    let mut cursor = match emit_res {
        Ok(Ok(res)) => res.head_seq,
        Ok(Err(err)) => {
            eprintln!("[flywheel.pre_promote] failed emitting {EVENT_PRE_PROMOTE}: {err}");
            return PrePromoteDrainReport {
                batch_id,
                target_rev,
                outcome: PrePromoteDrainOutcome::EmitFailed,
                active_agents,
                acked: Vec::new(),
                exited_or_idle: Vec::new(),
                timed_out: Vec::new(),
                waited_ms: 0,
                deadline_ms,
            };
        }
        Err(err) => {
            eprintln!("[flywheel.pre_promote] emit task failed: {err}");
            return PrePromoteDrainReport {
                batch_id,
                target_rev,
                outcome: PrePromoteDrainOutcome::EmitFailed,
                active_agents,
                acked: Vec::new(),
                exited_or_idle: Vec::new(),
                timed_out: Vec::new(),
                waited_ms: 0,
                deadline_ms,
            };
        }
    };

    if active_set.is_empty() || req.grace.is_zero() {
        let outcome = if active_set.is_empty() {
            PrePromoteDrainOutcome::Idle
        } else {
            PrePromoteDrainOutcome::Disabled
        };
        return PrePromoteDrainReport {
            batch_id,
            target_rev,
            outcome,
            active_agents,
            acked: Vec::new(),
            exited_or_idle: Vec::new(),
            timed_out: Vec::new(),
            waited_ms: 0,
            deadline_ms,
        };
    }

    let started = tokio::time::Instant::now();
    let deadline = started + req.grace;
    let mut pending = active_set;
    let mut acked = BTreeSet::new();
    let mut exited_or_idle = BTreeSet::new();

    let outcome = loop {
        if req.stop.is_some_and(CancellationToken::is_cancelled) || is_paused() {
            break PrePromoteDrainOutcome::Cancelled;
        }
        let st_poll = std::sync::Arc::clone(&store);
        let pending_snap = pending.clone();
        if let Ok(delta) = tokio::task::spawn_blocking(move || {
            poll_drain_progress(st_poll.as_ref(), cursor, batch_id, target_rev, &pending_snap)
        })
        .await
        {
            cursor = delta.next_cursor;
            for id in delta.newly_acked {
                if pending.remove(&id) {
                    acked.insert(id);
                }
            }
            for id in delta.newly_exited {
                if pending.remove(&id) {
                    exited_or_idle.insert(id);
                }
            }
        }
        if pending.is_empty() {
            break if exited_or_idle.is_empty() {
                PrePromoteDrainOutcome::AllAcked
            } else {
                PrePromoteDrainOutcome::AllDrained
            };
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break PrePromoteDrainOutcome::TimedOut;
        }
        let step = (deadline - now).min(poll_interval);
        if wait_for_ack_or_tick(&mut sub, req.stop, step).await {
            break PrePromoteDrainOutcome::Cancelled;
        }
    };

    let waited_ms = started.elapsed().as_millis() as u64;
    let timed_out = if outcome == PrePromoteDrainOutcome::TimedOut {
        pending.into_iter().collect()
    } else {
        Vec::new()
    };
    let report = PrePromoteDrainReport {
        batch_id,
        target_rev,
        outcome,
        active_agents,
        acked: acked.into_iter().collect(),
        exited_or_idle: exited_or_idle.into_iter().collect(),
        timed_out,
        waited_ms,
        deadline_ms,
    };
    let st_trace = std::sync::Arc::clone(&store);
    let caller_trace = req.caller.clone();
    let report_trace = report.clone();
    let _ = tokio::task::spawn_blocking(move || {
        emit_drain_trace(st_trace.as_ref(), &caller_trace, &report_trace);
    })
    .await;
    report
}
