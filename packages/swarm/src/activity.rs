//! Live pre-LLM per-thread and per-message agent activity tracking and aggregation.
//!
//! Combines two ground-truth `Store` signals without fake timers or extra tables:
//! 1. Unconsumed `wake.deliver` events (and their `state:store:swarm.attention.wake.<seg>`
//!    node projection tagged [`TAG_SWARM_WAKE`]) delivered synchronously by `AttentionCap`
//!    before the target agent even starts its first model request.
//! 2. Per-actor active-turn metadata (`meta.active_turn`, `meta.active_thread`,
//!    `meta.active_node`, `meta.active_nodes`, `meta.active_phase`,
//!    `meta.active_turn_started_ms`, `meta.active_since_ms`, `meta.active_wake_seq`) written at
//!    `turn.start` (pre-LLM, [`ActivityPhase::Looking`]), promoted once per turn on the first
//!    `tool.call` ([`ActivityPhase::Reviewing`] for reviewers, else [`ActivityPhase::Working`]),
//!    and cleared alongside a monotonic `meta.consumed_wake_seq` / `meta.last_turn_done_ms` on
//!    turn completion, error, abort, offline/retire, or mid-turn restart.

use crate::actor_bridge::escalation::extract_store_trigger_node_id;
use crate::actor_bridge::watchdog::{
    ephemeral_for_tasks, is_paged_out_wakeable_actor, EVENT_AGENT_PAGE_IN_FAILED, META_LAST_TURN_MS,
};
use crate::actors::{
    actor_get, actor_patch_meta, canonical_actor_id, classify_actor_lifecycle, eval_actor_liveness,
    is_retired_actor, strip_agent_prefix, Actor, ActorLifecycle, META_LIFECYCLE, META_RETIRED,
    TAG_ACTOR, TAG_AGENT, TAG_RETIRED,
};
use crate::attention_cap::EVENT_WAKE_DELIVER;
use crate::conversation::{is_reply_edge_for_walk, BODY_PARENT_REF_KEYS, BRANCH_TAG, MESSAGE_TAG};
use crate::edges::{is_non_post_node, DEFAULT_STALE_AFTER_SECS, EDGE_KIND_WORKING_ON};
use crate::process::{now_epoch_ms, opt_trimmed};
use crate::store_util::sanitize_state_segment;
use impromptu_core::state::{
    is_human_principal, Caller, CommitError, CommitOp, Node, Precondition, StoreRead,
    StoreReadResult, MAX_SNAPSHOT_READS, STORE_PRINCIPAL,
};
use impromptu_core::state::{StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Tag applied (alongside `"state"`) to projected per-agent pending-wake nodes so reactive
/// UI clients can subscribe via `any_tags: ["swarm_wake"]` and receive `node.put` SSE deltas.
pub const TAG_SWARM_WAKE: &str = "swarm_wake";
/// Internal `StateFn` tag matching `impromptu_store` state nodes.
const TAG_STATE: &str = "state";
/// Store event kind emitted on worker error escalation / fatal exit.
pub const EVENT_WORKER_ERROR: &str = "worker.error";
/// Default TTL (ms) after which an unconsumed `wake.deliver` expires from live feed status.
pub const DEFAULT_PENDING_WAKE_TTL_MS: i64 = 30_000;
/// Maximum number of recent delivered wakes retained per agent projection node.
pub const MAX_DELIVERED_WAKES_PER_ACTOR: usize = 16;
/// Maximum number of trailing `StoreEvent`s scanned by [`collect_thread_activity`].
const RECENT_EVENT_SCAN_LIMIT: u64 = 256;
/// Maximum parent/task hops traversed when resolving a node to its feed root thread ID.
const MAX_THREAD_ROOT_HOPS: usize = 16;
/// Tag applied to legacy feed posts alongside [`MESSAGE_TAG`].
const TAG_POST: &str = "post";

/// Actor `meta` boolean indicating an active turn is in flight.
pub const META_ACTIVE_TURN: &str = "active_turn";
/// Actor `meta` resolved feed root thread ID for the current turn.
pub const META_ACTIVE_THREAD: &str = "active_thread";
/// Actor `meta` raw triggering node/task ID for the current turn.
pub const META_ACTIVE_NODE: &str = "active_node";
/// Actor `meta` deduplicated triggering node/task IDs when a turn handles a coalesced wake batch.
pub const META_ACTIVE_NODES: &str = "active_nodes";
/// Actor `meta` serialized [`ActivityPhase`] for the current turn.
pub const META_ACTIVE_PHASE: &str = "active_phase";
/// Actor `meta` bounded name of the most recent tool invoked during the current turn.
pub const META_ACTIVE_TOOL: &str = "active_tool";
/// Actor `meta` epoch-ms timestamp when the current turn started.
pub const META_ACTIVE_TURN_STARTED_MS: &str = "active_turn_started_ms";
/// Actor `meta` earliest active wake/turn epoch-ms timestamp anchoring the sticky first-in slot.
pub const META_ACTIVE_SINCE_MS: &str = "active_since_ms";
/// Actor `meta` triggering `StoreEvent` sequence number for the current turn.
pub const META_ACTIVE_WAKE_SEQ: &str = "active_wake_seq";
/// Actor `meta` monotonic high-water sequence of wakes consumed/ended by this agent.
/// Strictly for live UI status clearing; never alters `watcher_cursors` delivery semantics.
pub const META_CONSUMED_WAKE_SEQ: &str = "consumed_wake_seq";
/// Actor `meta` bounded list of individual wake/source sequence numbers already handled by
/// completed prefix forks (`fork_of:<trunk>`), without advancing `consumed_wake_seq` past
/// unrelated earlier wakes still queued for the trunk.
pub const META_FORK_CONSUMED_SEQS: &str = "fork_consumed_seqs";
/// Actor `meta` monotonic epoch-ms timestamp when the agent's most recent turn ended.
pub const META_LAST_TURN_DONE_MS: &str = "last_turn_done_ms";

const MAX_ACTIVE_TOOL_CHARS: usize = 64;
const MAX_FORK_CONSUMED_SEQS: usize = 512;

/// All ephemeral per-turn `meta` keys cleared on turn end, offline, retire, or restart.
pub const ACTIVE_TURN_META_KEYS: &[&str] = &[
    META_ACTIVE_TURN,
    META_ACTIVE_THREAD,
    META_ACTIVE_NODE,
    META_ACTIVE_NODES,
    META_ACTIVE_PHASE,
    META_ACTIVE_TOOL,
    META_ACTIVE_TURN_STARTED_MS,
    META_ACTIVE_SINCE_MS,
    META_ACTIVE_WAKE_SEQ,
];

/// Typed live agent activity phase for a feed root message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActivityPhase {
    /// Agent has been woken (`wake.deliver`) or started a turn before its first model step.
    #[default]
    Looking,
    /// Agent is actively running a model step / reasoning before its first tool call.
    Thinking,
    /// Agent is actively executing tools/steps on the thread or a linked task.
    Working,
    /// Reviewer agent is actively executing a review turn on the thread or a linked task.
    Reviewing,
    /// Agent turn is paused waiting on a human permission/interaction approval.
    Waiting,
}

impl ActivityPhase {
    /// Canonical lowercase wire label (`"looking"`, `"thinking"`, `"working"`, `"reviewing"`, or `"waiting"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Looking => "looking",
            Self::Thinking => "thinking",
            Self::Working => "working",
            Self::Reviewing => "reviewing",
            Self::Waiting => "waiting",
        }
    }

    /// Parses a serialized phase string, returning `None` for unknown values.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "looking" => Some(Self::Looking),
            "thinking" => Some(Self::Thinking),
            "working" => Some(Self::Working),
            "reviewing" => Some(Self::Reviewing),
            "waiting" => Some(Self::Waiting),
            _ => None,
        }
    }

    /// Precedence rank when merging multiple signals for the same agent (lower is stronger).
    const fn tie_rank(self) -> u8 {
        match self {
            Self::Waiting => 0,
            Self::Working => 1,
            Self::Reviewing => 2,
            Self::Thinking => 3,
            Self::Looking => 4,
        }
    }
}

/// Compact live activity summary attached to a feed root message or specific thread message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadActivity {
    /// Current phase of the primary (first-active) agent in [`Self::agents`].
    pub phase: ActivityPhase,
    /// Deduplicated canonical agent handles (without `agent:` prefix), ordered deterministically
    /// by earliest active wake/turn start timestamp (sticky first-in), then handle.
    pub agents: Vec<String>,
}

/// Compact live queue summary for an unconsumed, unclaimed human message wake waiting on an agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadWaiting {
    /// Canonical target agent handle (without `agent:` prefix).
    pub agent: String,
    /// Number of distinct earlier queued human threads/messages ahead of this item (`0` = next up).
    pub ahead: usize,
    /// `true` when the target agent is currently offline or heartbeat-stale (and non-retired).
    pub offline: bool,
    /// Epoch-ms timestamp when this wake was first queued.
    pub since_ms: i64,
}

/// Compact `swarm_wake` projection seed emitted on `/api/feed` so reactive UI clients restore
/// queued human wakes immediately on reload or SSE `resync` with zero extra `POST /api/read` scans.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedWakeSeed {
    pub id: String,
    pub version: u64,
    pub updated_at: i64,
    pub body: DeliveredWakeState,
}

/// Combined live agent activity snapshot keyed by thread root and by specific message `node_id`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActivitySnapshot {
    /// Channel/feed-level activity rolled up to each originating thread root message ID.
    pub by_thread: BTreeMap<String, ThreadActivity>,
    /// Per-message activity keyed by the specific woken or actively handled message `node_id`
    /// (covering both thread root messages and individual thread replies).
    pub by_message: BTreeMap<String, ThreadActivity>,
    /// Channel/feed-level queued human-message waiting status keyed by thread root message ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub waiting_by_thread: BTreeMap<String, ThreadWaiting>,
    /// Per-message queued human-message waiting status keyed by specific message `node_id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub waiting_by_message: BTreeMap<String, ThreadWaiting>,
    /// Non-retired agents' `swarm_wake` projection seeds containing unconsumed human wakes
    /// (including currently claimed wakes so interrupt recovery works without a new wake delta).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_wakes: Vec<QueuedWakeSeed>,
}

/// Options controlling [`collect_thread_activity`] staleness windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadActivityOpts {
    /// Heartbeat staleness threshold (seconds) passed to [`eval_actor_liveness`].
    pub stale_after_secs: u64,
    /// Maximum age (ms) of an unconsumed `wake.deliver` before it expires from `Looking`
    /// (and before non-human wakes expire). Unconsumed human message wakes have no TTL.
    pub pending_wake_ttl_ms: i64,
}

impl Default for ThreadActivityOpts {
    fn default() -> Self {
        Self {
            stale_after_secs: DEFAULT_STALE_AFTER_SECS,
            pending_wake_ttl_ms: DEFAULT_PENDING_WAKE_TTL_MS,
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Single delivered-wake entry stored inside [`DeliveredWakeState`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveredWake {
    pub node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub source_seq: u64,
    pub at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub urgent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_at_ms: Option<i64>,
}

impl DeliveredWake {
    /// Returns `true` when this wake represents a genuine human-authored message wake,
    /// falling back to `reason == "human_post"` for legacy entries written before `human` existed.
    pub fn is_human(&self) -> bool {
        self.human.unwrap_or_else(|| {
            self.reason.as_deref().is_some_and(|r| r.trim().eq_ignore_ascii_case("human_post"))
        })
    }

    /// Returns the earliest recorded queue timestamp, falling back to `at_ms` or `fallback_ms`.
    pub fn effective_queued_at_ms(&self, fallback_ms: i64) -> i64 {
        let fallback = if self.at_ms > 0 { self.at_ms } else { fallback_ms };
        self.queued_at_ms.filter(|&t| t > 0).unwrap_or(fallback)
    }
}

/// Per-agent projection of recently delivered `wake.deliver` signals stored at
/// `state:store:swarm.attention.wake.<seg>` (`tags: ["state", "swarm_wake"]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveredWakeState {
    pub target: String,
    #[serde(default)]
    pub wakes: Vec<DeliveredWake>,
}

/// Returns the `StateFn` key for an agent's projected delivered-wake node.
pub fn delivered_wake_state_key(target: &str) -> String {
    format!("swarm.attention.wake.{}", sanitize_state_segment(target))
}

/// Returns the canonical `Store` node ID for an agent's projected delivered-wake node.
pub fn delivered_wake_node_id(target: &str) -> String {
    format!("state:store:{}", delivered_wake_state_key(target))
}

/// Normalizes a candidate node/thread reference, rejecting empty and non-node principals.
pub fn normalize_node_ref(raw: &str) -> Option<String> {
    let s = raw.trim();
    let id = s.strip_prefix("node:").unwrap_or(s).trim();
    if id.is_empty()
        || id == "human"
        || id.starts_with("human:")
        || id.starts_with("agent:")
        || id.starts_with("role:")
        || id.starts_with("supervisor:")
        || id.starts_with("state:")
        || id.starts_with("trace:")
        || id.starts_with("channel:")
    {
        None
    } else {
        Some(id.to_string())
    }
}

fn first_node_ref(val: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| val.get(*k).and_then(Value::as_str).and_then(normalize_node_ref))
}

fn meta_str<'a>(actor: &'a Actor, key: &str) -> Option<&'a str> {
    actor.meta.get(key).and_then(Value::as_str)
}

fn meta_ref(actor: &Actor, key: &str) -> Option<String> {
    meta_str(actor, key).and_then(normalize_node_ref)
}

fn meta_u64(actor: &Actor, key: &str) -> u64 {
    actor.meta.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn meta_i64(actor: &Actor, key: &str) -> i64 {
    actor.meta.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn read_nodes_by_tags(tags: &[&str]) -> StoreRead {
    StoreRead::Nodes {
        owner: None,
        tags: tags.iter().map(|t| (*t).into()).collect(),
        any_tags: Vec::new(),
        exclude_tags: Vec::new(),
        order_by: None,
        limit: None,
    }
}

/// Returns `true` when `actor` carries an explicit retirement marker or is classified
/// `EphemeralRetired` — unlike `is_retired_actor`, explicit `retired` markers also apply to
/// retired standing actors so wake projections and queue indicators never linger for them.
pub(crate) fn is_activity_actor_retired(actor: &Actor, stale_secs: u64, now_ms: i64) -> bool {
    is_retired_actor(actor)
        || classify_actor_lifecycle(actor, stale_secs, now_ms) == ActorLifecycle::EphemeralRetired
        || actor.meta.get(META_RETIRED).and_then(Value::as_bool) == Some(true)
        || [META_LIFECYCLE, "status"]
            .iter()
            .any(|k| meta_str(actor, k).is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_RETIRED)))
        || actor.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(TAG_RETIRED))
}

/// Returns `true` when `actor` should no longer retain projected wakes or queue indicators
/// (retired and not a wakeable paged-out actor).
pub(crate) fn is_wake_target_retired(actor: &Actor, stale_secs: u64, now_ms: i64) -> bool {
    is_activity_actor_retired(actor, stale_secs, now_ms) && !is_paged_out_wakeable_actor(actor)
}

/// Returns `true` when a `wake.dispatch` / `wake.deliver` item represents a genuine
/// human-authored message wake (excluding internal lifecycle wakes such as `task_approved`,
/// `role:*`, non-message `event:*`, `auto_audit`, and automated flywheel echoes even when the
/// commit actor is `human:*`).
pub fn is_human_message_wake_payload(item: &Value, head: Option<&Value>) -> bool {
    let pick_str = |k: &str| {
        item.get(k).and_then(Value::as_str).or_else(|| head.and_then(|h| h.get(k)?.as_str()))
    };
    if item.get("auto_audit").and_then(Value::as_bool) == Some(true)
        || head.is_some_and(|h| h.get("auto_audit").and_then(Value::as_bool) == Some(true))
        || crate::role_fork::is_flywheel_source_reply_item(item, None)
        || head.is_some_and(|h| crate::role_fork::is_flywheel_source_reply_item(h, None))
        || pick_str("author").is_some_and(|a| crate::role_fork::is_non_human_author(a, false, false))
    {
        return false;
    }
    let reason = pick_str("reason").map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
    let actor = pick_str("actor").map(str::trim).unwrap_or("");
    if reason == "human_post" {
        return !actor.starts_with("agent:");
    }
    is_human_principal(actor)
        && matches!(
            reason.as_str(),
            "mention" | "notify" | "needs_decision" | "subscription" | "event:message"
        )
}

#[derive(Clone, Debug)]
pub(crate) struct ExtractedWakeItem {
    pub node_id: String,
    pub thread_id: Option<String>,
    pub source_seq: u64,
    pub reason: Option<String>,
    pub human: bool,
    pub urgent: bool,
}

fn extract_one_wake_item(item: &Value, head: &Value) -> Option<ExtractedWakeItem> {
    const WAKE_NODE_KEYS: &[&str] = &["message_id", "node_id", "task_id", "thread_id"];
    let node_id = first_node_ref(item, WAKE_NODE_KEYS)?;
    let thread_id = item
        .get("thread_id")
        .and_then(Value::as_str)
        .and_then(normalize_node_ref)
        .filter(|t| t != &node_id);
    let source_seq = item
        .get("source_seq")
        .and_then(Value::as_u64)
        .or_else(|| head.get("source_seq").and_then(Value::as_u64))
        .unwrap_or(0);
    let reason = opt_trimmed(item.get("reason").and_then(Value::as_str))
        .or_else(|| opt_trimmed(head.get("reason").and_then(Value::as_str)));
    let human = is_human_message_wake_payload(item, Some(head));
    let urgent = item
        .get("urgent")
        .and_then(Value::as_bool)
        .or_else(|| head.get("urgent").and_then(Value::as_bool))
        .unwrap_or(false);
    Some(ExtractedWakeItem { node_id, thread_id, source_seq, reason, human, urgent })
}

/// Extracts wake entries from a `wake.deliver` payload or its coalesced `items` slice.
pub(crate) fn extract_wake_items(head: &Value, items: &[Value]) -> Vec<ExtractedWakeItem> {
    let mut out = Vec::new();
    let iter: Box<dyn Iterator<Item = &Value>> = if items.is_empty() {
        Box::new(std::iter::once(head))
    } else {
        Box::new(items.iter())
    };
    for item in iter {
        if let Some(entry) = extract_one_wake_item(item, head) {
            out.push(entry);
        }
    }
    if out.is_empty() {
        if let Some(entry) = extract_one_wake_item(head, head) {
            out.push(entry);
        }
    }
    out
}

/// Prunes expired non-human wakes (30s TTL) and caps non-human wakes at
/// [`MAX_DELIVERED_WAKES_PER_ACTOR`] while retaining every unconsumed human-authored message wake
/// with zero TTL and zero count cap. When `actor` is provided, consumed wakes (by
/// `consumed_wake_seq`, `fork_consumed_seqs`, or `last_turn_done_ms` when `source_seq == 0`) are
/// also removed.
pub(crate) fn prune_delivered_wakes(
    wakes: &mut Vec<DeliveredWake>,
    actor: Option<&Actor>,
    now_ms: i64,
) {
    let meta = actor.map(agent_meta_from_actor);
    wakes.retain(|w| {
        if w.node_id.is_empty() {
            return false;
        }
        if let Some(ref m) = meta {
            if is_wake_consumed(0, w.source_seq, w.at_ms, m, (0, 0)) {
                return false;
            }
        }
        w.is_human()
            || w.at_ms > now_ms
            || now_ms.saturating_sub(w.at_ms) <= DEFAULT_PENDING_WAKE_TTL_MS
    });
    let non_human_count = wakes.iter().filter(|w| !w.is_human()).count();
    if non_human_count > MAX_DELIVERED_WAKES_PER_ACTOR {
        let mut nh_indices: Vec<(usize, i64, u64)> = wakes
            .iter()
            .enumerate()
            .filter(|(_, w)| !w.is_human())
            .map(|(idx, w)| (idx, w.at_ms, w.source_seq))
            .collect();
        nh_indices.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
        let drop_n = non_human_count - MAX_DELIVERED_WAKES_PER_ACTOR;
        let drop_set: HashSet<usize> = nh_indices.into_iter().take(drop_n).map(|(i, _, _)| i).collect();
        let mut idx = 0usize;
        wakes.retain(|_| {
            let keep = !drop_set.contains(&idx);
            idx += 1;
            keep
        });
    }
}

/// Builds an updated [`CommitOp::PutNode`] for `state:store:swarm.attention.wake.<seg>` when
/// delivering a `wake.deliver` to an `agent:<id>` target with at least one node reference.
pub fn build_delivered_wake_put_op(
    target: &str,
    prev: DeliveredWakeState,
    head: &Value,
    items: &[Value],
    now_ms: i64,
) -> Option<CommitOp> {
    build_delivered_wake_put_op_with_actor(target, prev, None, head, items, now_ms).map(|(op, _)| op)
}

/// Actor-aware variant of [`build_delivered_wake_put_op`] that also prunes already-consumed wakes
/// against `actor` before merging incoming items, returning `(CommitOp, has_wakes)`.
pub(crate) fn build_delivered_wake_put_op_with_actor(
    target: &str,
    mut prev: DeliveredWakeState,
    actor: Option<&Actor>,
    head: &Value,
    items: &[Value],
    now_ms: i64,
) -> Option<(CommitOp, bool)> {
    let trimmed = target.trim();
    if !trimmed.starts_with("agent:") || strip_agent_prefix(trimmed).is_empty() {
        return None;
    }
    let incoming = extract_wake_items(head, items);
    if incoming.is_empty() {
        return None;
    }
    prev.target = trimmed.to_string();
    prune_delivered_wakes(&mut prev.wakes, actor, now_ms);
    for item in incoming {
        if let Some(existing) = prev.wakes.iter_mut().find(|w| w.node_id == item.node_id) {
            existing.source_seq = existing.source_seq.max(item.source_seq);
            let prev_queued = existing.effective_queued_at_ms(now_ms);
            existing.queued_at_ms = Some(prev_queued.min(now_ms));
            existing.at_ms = existing.at_ms.max(now_ms);
            existing.human = Some(existing.is_human() || item.human);
            existing.urgent |= item.urgent;
            if item.thread_id.is_some() {
                existing.thread_id = item.thread_id;
            }
            if item.reason.is_some() {
                existing.reason = item.reason;
            }
        } else {
            prev.wakes.push(DeliveredWake {
                node_id: item.node_id,
                thread_id: item.thread_id,
                source_seq: item.source_seq,
                at_ms: now_ms,
                reason: item.reason,
                human: Some(item.human),
                urgent: item.urgent,
                queued_at_ms: Some(now_ms),
            });
        }
    }
    prune_delivered_wakes(&mut prev.wakes, None, now_ms);
    let has_human = prev.wakes.iter().any(DeliveredWake::is_human);
    Some((
        CommitOp::PutNode {
            id: Some(delivered_wake_node_id(trimmed)),
            tags: vec![TAG_STATE.into(), TAG_SWARM_WAKE.into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!(prev),
        },
        has_human,
    ))
}

/// Immediately prunes consumed/expired wakes from `state:store:swarm.attention.wake.<seg>` via
/// `Caller::store()` + `Precondition::NodeVersion` CAS when running against an in-process Store.
/// Strictly no-ops over remote RPC (`store.is_remote_rpc()`) so external clients never
/// hit `PermissionDenied`; Store-scoped `AttentionCap` handles remote-RPC/OOP pruning instead.
pub(crate) fn prune_delivered_wake_node_if_local(store: &dyn StoreBackend, principal: &str, actor: &Actor) {
    if store.is_remote_rpc() {
        return;
    }
    let clean = strip_agent_prefix(principal).trim();
    if clean.is_empty() {
        return;
    }
    let target = format!("agent:{clean}");
    let nid = delivered_wake_node_id(&target);
    let mut cur_actor = actor.clone();
    for attempt in 0..4u8 {
        if attempt > 0 {
            if let Ok(Some(fresh)) = actor_get(store, clean) {
                cur_actor = fresh;
            }
        }
        let Some(node) = store.node_get(&nid).ok().flatten().filter(|n| !n.deleted) else { return };
        let Ok(mut st) = serde_json::from_value::<DeliveredWakeState>(node.body) else { return };
        let orig_len = st.wakes.len();
        prune_delivered_wakes(&mut st.wakes, Some(&cur_actor), store_clock_ms(store));
        if st.wakes.len() == orig_len {
            return;
        }
        let op = if st.wakes.is_empty() {
            CommitOp::DeleteNode { id: nid.clone(), actor: STORE_PRINCIPAL.into() }
        } else {
            CommitOp::PutNode {
                id: Some(nid.clone()),
                tags: vec![TAG_STATE.into(), TAG_SWARM_WAKE.into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!(st),
            }
        };
        match store.commit_as(
            &Caller::store(),
            &[Precondition::NodeVersion { id: nid.clone(), expected: node.version }],
            &[op],
        ) {
            Ok(_) => return,
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(_) => return,
        }
    }
}

/// Removes all ephemeral per-turn activity keys from an actor `meta` object.
/// Returns `true` if any key was removed.
pub fn clear_active_turn_meta(obj: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    for key in ACTIVE_TURN_META_KEYS {
        changed |= obj.remove(*key).is_some();
    }
    changed
}

/// Returns `actor_patch_meta` entries that remove all ephemeral per-turn activity keys.
pub fn clear_active_turn_patch() -> Vec<(String, Option<Value>)> {
    ACTIVE_TURN_META_KEYS.iter().map(|k| ((*k).to_string(), None)).collect()
}

/// Returns `true` if `actor` has the `lead` role or canonical `lead` / `lead-*` handle.
pub fn is_lead_actor(actor: &Actor) -> bool {
    actor_has_role(actor, "lead")
}

/// Returns `true` if `actor` has the `reviewer` role or canonical `reviewer` / `reviewer-*` handle.
pub fn is_reviewer_actor(actor: &Actor) -> bool {
    actor_has_role(actor, "reviewer")
}

fn actor_has_role(actor: &Actor, role: &str) -> bool {
    let role_tag = format!("role:{role}");
    let short = actor.short_id().trim().to_ascii_lowercase();
    actor.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(&role_tag))
        || [actor.meta.get("role"), actor.spec.get("role")]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|r| r.trim().eq_ignore_ascii_case(role))
        || short == role
        || short.strip_prefix(role).is_some_and(|rest| rest.starts_with('-'))
}

fn store_clock_ms(store: &dyn StoreBackend) -> i64 {
    let ts = store.now_ms();
    if ts > 0 { ts } else { now_epoch_ms() }
}

fn parse_first_json(raw: &str) -> Option<Value> {
    let t = raw.trim();
    serde_json::from_str::<Value>(t)
        .ok()
        .or_else(|| t.lines().next().and_then(|l| serde_json::from_str::<Value>(l.trim()).ok()))
}

pub(crate) fn parse_user_input_json(payload: &Value) -> Option<Value> {
    let trimmed = payload.get("user_input").and_then(Value::as_str)?.trim_start();
    if trimmed.starts_with('{') {
        parse_first_json(trimmed)
    } else if let Some(inner) = trimmed
        .strip_prefix("<system-reminder>")
        .and_then(|s| s.trim_end().strip_suffix("</system-reminder>"))
    {
        parse_first_json(inner)
            .filter(|v| v.get("type").and_then(Value::as_str) == Some("STORE_EVENT"))
    } else if trimmed.starts_with("[store") {
        let (_, raw_json) = trimmed.split_once("] ")?;
        parse_first_json(raw_json)
    } else if trimmed.starts_with(crate::role_fork::FORK_WAKE_PREFIX) {
        let (_, raw_json) = trimmed.split_once('\n')?;
        parse_first_json(raw_json)
    } else if trimmed.starts_with("[fork_recovery]") {
        let (_, raw_json) = trimmed.rsplit_once("\noriginal_wake=")?;
        parse_first_json(raw_json)
    } else if trimmed.starts_with("[fork_followup]") {
        let (_, raw_json) = trimmed.split_once("): ")?;
        parse_first_json(raw_json)
    } else {
        None
    }
}

/// Extracts all positive `source_seq` values from a `wake.deliver` payload and its `items`.
pub(crate) fn extract_payload_source_seqs(payload: &Value) -> Vec<u64> {
    let mut out = Vec::new();
    let mut push = |v: Option<u64>| {
        if let Some(s) = v.filter(|&s| s > 0) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
    };
    push(payload.get("source_seq").and_then(Value::as_u64));
    if let Some(items) = payload.get("items").and_then(Value::as_array) {
        for item in items {
            push(item.get("source_seq").and_then(Value::as_u64));
        }
    }
    out
}

fn bump_payload_seqs(v: &Value, bump: &mut impl FnMut(Option<u64>)) {
    for k in ["seq", "source_seq", "wake_seq"] {
        bump(v.get(k).and_then(Value::as_u64));
    }
    for sub in [v.get("wake_payload"), Some(v)].into_iter().flatten() {
        for k in ["seq", "source_seq"] {
            bump(sub.get(k).and_then(Value::as_u64));
        }
        for item in sub.get("items").and_then(Value::as_array).into_iter().flatten() {
            bump(item.get("seq").and_then(Value::as_u64));
            bump(item.get("source_seq").and_then(Value::as_u64));
        }
    }
}

/// Parses a `StoreEvent` sequence number from a `turn.start` payload (`seq`, `source_seq`,
/// coalesced `items[*].source_seq`, or the `[store[:alias] seq=<N> ...]` prefix emitted by
/// `StoreWatcher`).
pub fn extract_store_trigger_seq(payload: &Value) -> Option<u64> {
    let mut best: Option<u64> = None;
    let mut bump = |v: Option<u64>| {
        if let Some(n) = v.filter(|&n| n > 0) {
            best = Some(best.map_or(n, |b| b.max(n)));
        }
    };
    bump_payload_seqs(payload, &mut bump);
    if let Some(ui) = payload.get("user_input").and_then(Value::as_str) {
        let trimmed = ui.trim_start();
        if trimmed.starts_with("[store") {
            if let Some((header, _)) = trimmed.split_once("] ") {
                for tok in header.split_whitespace() {
                    if let Some(num) = tok.strip_prefix("seq=") {
                        bump(num.parse::<u64>().ok());
                    }
                }
            }
        } else if trimmed.starts_with("[fork_recovery]") || trimmed.starts_with("[fork_followup]") {
            if let Some(first_line) = trimmed.lines().next() {
                for tok in first_line.split_whitespace() {
                    if let Some(num) = tok.strip_prefix("seq=") {
                        bump(num.trim_end_matches(|c: char| !c.is_ascii_digit()).parse::<u64>().ok());
                    }
                }
            }
        }
    }
    if let Some(v) = parse_user_input_json(payload) {
        bump_payload_seqs(&v, &mut bump);
    }
    best
}

fn collect_object_trigger_nodes(v: &Value, keys: &[&str], out: &mut Vec<String>) {
    if let Some(items) = v.get("items").and_then(Value::as_array) {
        for item in items {
            if let Some(id) = first_node_ref(item, keys)
                .or_else(|| first_node_ref(item, &["thread_id"]))
            {
                if !out.iter().any(|cur| cur == &id) {
                    out.push(id);
                }
            }
        }
    }
    if out.is_empty() {
        if let Some(id) = first_node_ref(v, keys) {
            out.push(id);
        }
    }
}

/// Extracts specific triggering node IDs (preferring `message_id`/`node_id` and coalesced `items`
/// over `thread_id` so thread-reply turns stay anchored to the reply) plus an optional
/// `thread_id` fallback hint.
pub(crate) fn extract_explicit_trigger_refs(payload: &Value) -> (Vec<String>, Option<String>) {
    const TOP_KEYS: &[&str] = &["message_id", "node_id", "task_id"];
    const INNER_KEYS: &[&str] = &["message_id", "node_id", "src", "task_id", "id"];
    let mut nodes = Vec::new();
    let mut thread_hint = first_node_ref(payload, &["thread_id"]);
    collect_object_trigger_nodes(payload, TOP_KEYS, &mut nodes);
    if let Some(v) = parse_user_input_json(payload) {
        if let Some(wp) = v.get("wake_payload").filter(|w| w.is_object()) {
            if thread_hint.is_none() {
                thread_hint = first_node_ref(wp, &["thread_id"]);
            }
            if nodes.is_empty() {
                collect_object_trigger_nodes(wp, INNER_KEYS, &mut nodes);
            }
        }
        if thread_hint.is_none() {
            thread_hint = first_node_ref(&v, &["thread_id", "origin_thread"]);
        }
        if nodes.is_empty() {
            collect_object_trigger_nodes(&v, INNER_KEYS, &mut nodes);
        }
        if nodes.is_empty() {
            if let Some(origin) = first_node_ref(&v, &["origin_node"]) {
                nodes.push(origin);
            }
        }
    }
    if nodes.is_empty() {
        if let Some(id) = extract_store_trigger_node_id(payload).and_then(|s| normalize_node_ref(&s))
        {
            nodes.push(id);
        } else if let Some(ref tid) = thread_hint {
            nodes.push(tid.clone());
        }
    }
    (nodes, thread_hint)
}

fn is_feed_post_node(node: &Node) -> bool {
    !node.deleted && !is_non_post_node(node) && (node.has_tag(MESSAGE_TAG) || node.has_tag(TAG_POST))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedMessageTarget {
    /// Nearest `message`/`post` node encountered when walking from a trigger ref.
    message_id: String,
    /// Outermost originating feed root `message`/`post` node ID.
    root_id: String,
}

type TargetCache = HashMap<String, Option<ResolvedMessageTarget>>;

/// Resolves a message, reply, or task node ID to its originating feed root message ID.
/// Returns `None` if the node is missing/deleted or does not terminate at a `message`/`post` node.
pub fn resolve_thread_root_id(store: &dyn StoreBackend, raw_id: &str) -> Option<String> {
    let mut cache = HashMap::new();
    resolve_thread_root_cached(store, raw_id, &mut cache)
}

fn resolve_thread_root_cached(store: &dyn StoreBackend, raw_id: &str, cache: &mut TargetCache) -> Option<String> {
    resolve_message_target_cached(store, raw_id, cache).map(|t| t.root_id)
}

#[derive(Default)]
struct TargetWalkCache {
    nodes: HashMap<String, Option<Node>>,
    reply_parent: HashMap<String, Option<String>>,
}

impl TargetWalkCache {
    fn prefetch_nodes(&mut self, store: &dyn StoreBackend, ids: &[String]) {
        let mut missing = Vec::new();
        for id in ids.iter().filter_map(|r| normalize_node_ref(r)) {
            if !self.nodes.contains_key(&id) && !missing.contains(&id) {
                missing.push(id);
            }
        }
        for chunk in missing.chunks(MAX_SNAPSHOT_READS) {
            let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
            let Ok(snap) = store.read_snapshot(reads) else { break };
            for (id, res) in chunk.iter().zip(snap.results) {
                let node = match res {
                    StoreReadResult::Node(n) => n.filter(|n| !n.deleted),
                    _ => None,
                };
                self.nodes.insert(id.clone(), node);
            }
        }
    }

    fn prefetch_reply_edges(&mut self, store: &dyn StoreBackend, ids: &[String]) {
        let mut missing = Vec::new();
        for id in ids {
            if !self.reply_parent.contains_key(id) && !missing.contains(id) {
                missing.push(id.clone());
            }
        }
        for chunk in missing.chunks(MAX_SNAPSHOT_READS) {
            let reads = chunk
                .iter()
                .map(|id| StoreRead::Edges { src: Some(id.clone()), dst: None, kind: None })
                .collect();
            let Ok(snap) = store.read_snapshot(reads) else { break };
            for (id, res) in chunk.iter().zip(snap.results) {
                let parent = match res {
                    StoreReadResult::Edges(edges) => edges
                        .into_iter()
                        .filter(is_reply_edge_for_walk)
                        .find_map(|e| normalize_node_ref(&e.dst)),
                    _ => None,
                };
                self.reply_parent.insert(id.clone(), parent);
            }
        }
    }

    fn prefetch_frontier(&mut self, store: &dyn StoreBackend, seeds: &[String], resolved: &TargetCache) {
        let mut frontier: Vec<String> = seeds
            .iter()
            .filter_map(|r| normalize_node_ref(r))
            .filter(|id| !resolved.contains_key(id))
            .collect();
        for _ in 0..=MAX_THREAD_ROOT_HOPS {
            if frontier.is_empty() {
                break;
            }
            self.prefetch_nodes(store, &frontier);
            let (mut need_edges, mut next) = (Vec::new(), Vec::new());
            let mut enqueue = |pid: &str, nodes: &HashMap<String, Option<Node>>| {
                if !resolved.contains_key(pid)
                    && !nodes.contains_key(pid)
                    && !next.iter().any(|x: &String| x == pid)
                {
                    next.push(pid.to_string());
                }
            };
            for id in &frontier {
                let Some(Some(node)) = self.nodes.get(id) else { continue };
                if node.has_tag(BRANCH_TAG) {
                    continue;
                }
                if let Some(pid) = next_parent_from_body(node) {
                    enqueue(&pid, &self.nodes);
                } else {
                    need_edges.push(node.id.clone());
                }
            }
            if !need_edges.is_empty() {
                self.prefetch_reply_edges(store, &need_edges);
                for id in need_edges {
                    if let Some(Some(pid)) = self.reply_parent.get(&id) {
                        enqueue(pid, &self.nodes);
                    }
                }
            }
            frontier = next;
        }
    }

    fn node_get(&mut self, store: &dyn StoreBackend, id: &str) -> Option<Node> {
        if let Some(hit) = self.nodes.get(id) {
            return hit.clone();
        }
        let n = store.node_get(id).ok().flatten().filter(|n| !n.deleted);
        self.nodes.insert(id.to_string(), n.clone());
        n
    }

    fn reply_edge_parent(&mut self, store: &dyn StoreBackend, id: &str) -> Option<String> {
        if let Some(hit) = self.reply_parent.get(id) {
            return hit.clone();
        }
        let p = store.edge_list(Some(id), None).ok().and_then(|edges| {
            edges
                .into_iter()
                .filter(is_reply_edge_for_walk)
                .find_map(|e| normalize_node_ref(&e.dst))
        });
        self.reply_parent.insert(id.to_string(), p.clone());
        p
    }
}

fn next_parent_from_body(cur: &Node) -> Option<String> {
    let body_thread = cur
        .body
        .get("thread_id")
        .or_else(|| cur.body.get("threadId"))
        .and_then(Value::as_str)
        .and_then(normalize_node_ref);
    let body_parent = BODY_PARENT_REF_KEYS
        .iter()
        .copied()
        .find_map(|k| cur.body.get(k).and_then(Value::as_str).and_then(normalize_node_ref))
        .filter(|id| id != &cur.id);
    body_parent
        .or_else(|| body_thread.clone().filter(|id| id != &cur.id))
        .or_else(|| {
            // Only fall back to `body.node_id` when `thread_id` is absent so root task-audit
            // posts (`{ node_id: task, thread_id: self }`) stay anchored to themselves.
            if body_thread.is_some() {
                return None;
            }
            cur.body
                .get("node_id")
                .and_then(Value::as_str)
                .and_then(normalize_node_ref)
                .filter(|id| id != &cur.id)
        })
}

fn resolve_message_target_cached(
    store: &dyn StoreBackend,
    raw_id: &str,
    cache: &mut TargetCache,
) -> Option<ResolvedMessageTarget> {
    let mut walk = TargetWalkCache::default();
    resolve_message_target_with(store, raw_id, cache, &mut walk)
}

fn resolve_message_target_with(
    store: &dyn StoreBackend,
    raw_id: &str,
    cache: &mut TargetCache,
    walk: &mut TargetWalkCache,
) -> Option<ResolvedMessageTarget> {
    let start = normalize_node_ref(raw_id)?;
    if let Some(hit) = cache.get(&start) {
        return hit.clone();
    }
    let Some(mut cur) = walk.node_get(store, &start) else {
        cache.insert(start, None);
        return None;
    };
    let mut seen = HashSet::from([cur.id.clone()]);
    let mut first_post = is_feed_post_node(&cur).then(|| cur.id.clone());
    let mut last_post = first_post.clone();

    for _ in 0..MAX_THREAD_ROOT_HOPS {
        if cur.has_tag(BRANCH_TAG) {
            break;
        }
        let next_id =
            next_parent_from_body(&cur).or_else(|| walk.reply_edge_parent(store, &cur.id));
        let Some(nid) = next_id.filter(|id| !seen.contains(id)) else {
            break;
        };
        if let Some(hit) = cache.get(&nid).cloned() {
            if let Some(target) = hit {
                let resolved = Some(ResolvedMessageTarget {
                    message_id: first_post.unwrap_or(target.message_id),
                    root_id: target.root_id,
                });
                cache.insert(start, resolved.clone());
                return resolved;
            }
            break;
        }
        let Some(parent) = walk.node_get(store, &nid) else {
            break;
        };
        seen.insert(parent.id.clone());
        if is_feed_post_node(&parent) {
            if first_post.is_none() {
                first_post = Some(parent.id.clone());
            }
            last_post = Some(parent.id.clone());
        }
        cur = parent;
    }

    let root = if is_feed_post_node(&cur) || cur.has_tag(BRANCH_TAG) {
        Some(cur.id)
    } else {
        last_post
    };
    let resolved = root.map(|root_id| ResolvedMessageTarget {
        message_id: first_post.unwrap_or_else(|| root_id.clone()),
        root_id,
    });
    cache.insert(start, resolved.clone());
    resolved
}

fn resolve_actor_target_from_refs(
    store: &dyn StoreBackend,
    actor: &Actor,
    trigger_nodes: &[&str],
    cache: &mut TargetCache,
) -> Option<ResolvedMessageTarget> {
    let mut walk = TargetWalkCache::default();
    resolve_actor_target_with(store, actor, trigger_nodes, cache, &mut walk)
}

fn resolve_actor_target_with(
    store: &dyn StoreBackend,
    actor: &Actor,
    trigger_nodes: &[&str],
    cache: &mut TargetCache,
    walk: &mut TargetWalkCache,
) -> Option<ResolvedMessageTarget> {
    let mut try_ref = |r: &str| resolve_message_target_with(store, r, cache, walk);
    trigger_nodes
        .iter()
        .find_map(|nid| try_ref(nid))
        .or_else(|| actor.working_on.as_deref().and_then(&mut try_ref))
        .or_else(|| ephemeral_for_tasks(actor).iter().find_map(|t| try_ref(t)))
        .or_else(|| {
            crate::role_fork::is_fork_actor(actor)
                .then(|| {
                    [
                        crate::role_fork::META_FORK_ORIGIN_NODE,
                        crate::role_fork::META_FORK_ORIGIN_THREAD,
                    ]
                    .into_iter()
                    .filter_map(|k| meta_str(actor, k))
                    .find_map(&mut try_ref)
                })
                .flatten()
        })
        .or_else(|| meta_str(actor, crate::task_shepherd::META_ORIGIN_THREAD_ID).and_then(try_ref))
}

fn actor_active_node_refs(actor: &Actor) -> Vec<String> {
    let mut out = Vec::new();
    let arr = actor.meta.get(META_ACTIVE_NODES).and_then(Value::as_array);
    for raw in arr.into_iter().flatten().filter_map(Value::as_str).chain(meta_str(actor, META_ACTIVE_NODE)) {
        if let Some(id) = normalize_node_ref(raw) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

struct TurnStartAnchor<'a> {
    principal: &'a str,
    existing: Option<&'a Actor>,
    active_thread: Option<&'a str>,
    active_nodes: &'a [String],
    wake_seq: Option<u64>,
    now_ms: i64,
}

/// Finds the earliest still-active wake/turn start timestamp for the starting turn so an agent
/// that woke first keeps its sticky first-in slot even after its pending wake TTL elapses mid-turn.
fn earliest_turn_since_ms(
    store: &dyn StoreBackend,
    anchor: &TurnStartAnchor<'_>,
    cache: &mut TargetCache,
) -> i64 {
    let mut best = anchor.now_ms;
    if let Some(actor) = anchor.existing.filter(|a| a.is_turn_active()) {
        if anchor.active_thread.is_some()
            && meta_ref(actor, META_ACTIVE_THREAD).as_deref() == anchor.active_thread
        {
            if let Some(prev) = actor
                .meta
                .get(META_ACTIVE_SINCE_MS)
                .and_then(Value::as_i64)
                .or_else(|| actor.meta.get(META_ACTIVE_TURN_STARTED_MS).and_then(Value::as_i64))
                .filter(|&ts| ts > 0 && ts < best)
            {
                best = prev;
            }
        }
    }
    let mut consider_wake = |ts: i64| {
        if ts > 0 && ts < best && is_wake_fresh(ts, anchor.now_ms, DEFAULT_PENDING_WAKE_TTL_MS) {
            best = ts;
        }
    };
    let target = format!("agent:{}", anchor.principal);
    let meta = anchor.existing.map(agent_meta_from_actor).unwrap_or_else(|| TargetAgentMeta {
        handle: anchor.principal.to_string(),
        consumed_wake_seq: 0,
        fork_consumed_seqs: HashSet::new(),
        last_turn_done_ms: 0,
        live_or_wakeable: true,
        offline: false,
        busy: false,
        active_roots: HashSet::new(),
        active_msgs: HashSet::new(),
    });
    let matches_turn = |node_id: &str, thread_hint: Option<&str>, cache: &mut TargetCache| {
        anchor.active_nodes.iter().any(|n| n == node_id)
            || anchor.active_thread.is_some_and(|tid| {
                thread_hint
                    .and_then(|t| resolve_thread_root_cached(store, t, cache))
                    .or_else(|| resolve_thread_root_cached(store, node_id, cache))
                    .as_deref()
                    == Some(tid)
            })
    };
    // Prefer authoritative `StoreEvent::created_at` over projected `DeliveredWake::at_ms`.
    let mut seen_event_wakes: HashSet<(String, u64)> = HashSet::new();
    let scan_event = |ev: &impromptu_core::state::StoreEvent,
                      seen: &mut HashSet<(String, u64)>,
                      cache: &mut TargetCache,
                      consider: &mut dyn FnMut(i64)| {
        if ev.kind != EVENT_WAKE_DELIVER || ev.target.trim() != target {
            return;
        }
        let items =
            ev.payload.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        for item in extract_wake_items(&ev.payload, items) {
            if anchor.wake_seq.is_some_and(|ws| {
                if item.source_seq > 0 { item.source_seq > ws } else { ev.seq > ws }
            }) {
                continue;
            }
            seen.insert((item.node_id.clone(), item.source_seq));
            if !is_wake_consumed(ev.seq, item.source_seq, ev.created_at, &meta, (0, 0))
                && matches_turn(&item.node_id, item.thread_id.as_deref(), cache)
            {
                consider(ev.created_at);
            }
        }
    };
    if let Some(ws) = anchor.wake_seq.filter(|&s| s > 0) {
        if let Ok(evs) = store.events_since(ws - 1, Some(1)) {
            if let Some(ev) = evs.first().filter(|e| e.seq == ws) {
                scan_event(ev, &mut seen_event_wakes, cache, &mut consider_wake);
            }
        }
    }
    let mut fallback_wakes: Vec<(String, u64, i64)> = Vec::new();
    if let Some(node) = store.node_get(&delivered_wake_node_id(&target)).ok().flatten().filter(|n| !n.deleted) {
        if let Ok(st) = serde_json::from_value::<DeliveredWakeState>(node.body) {
            for w in st.wakes {
                let at_ms = effective_wake_at_ms(w.at_ms, node.updated_at, anchor.now_ms);
                if anchor.wake_seq.is_some_and(|ws| w.source_seq > ws)
                    || seen_event_wakes.contains(&(w.node_id.clone(), w.source_seq))
                    || is_wake_consumed(0, w.source_seq, at_ms, &meta, (0, 0))
                {
                    continue;
                }
                if matches_turn(&w.node_id, w.thread_id.as_deref(), cache) {
                    fallback_wakes.push((w.node_id, w.source_seq, at_ms));
                }
            }
        }
    }
    if !fallback_wakes.is_empty() {
        if let Ok(head_seq) = store.head_seq() {
            let since = head_seq.saturating_sub(RECENT_EVENT_SCAN_LIMIT);
            if let Ok(evs) = store.events_since(since, Some(RECENT_EVENT_SCAN_LIMIT as usize)) {
                for ev in &evs {
                    scan_event(ev, &mut seen_event_wakes, cache, &mut consider_wake);
                }
            }
        }
        for (node_id, source_seq, at_ms) in fallback_wakes {
            if !seen_event_wakes.contains(&(node_id, source_seq)) {
                consider_wake(at_ms);
            }
        }
    }
    best
}

/// Returns `true` when turn-scoped activity/cursor updates may target `store_alias`: `Some(orig)`
/// matches strictly when non-empty (`Some("")` fails closed); unscoped `None` targets `primary` only.
pub fn store_matches_turn_origin(store_alias: &str, primary: bool, origin_alias: Option<&str>) -> bool {
    match origin_alias {
        Some(orig) => !orig.is_empty() && orig == orig.trim() && orig == store_alias.trim(),
        None => primary,
    }
}

/// Persists pre-LLM active-turn metadata (`active_turn = true`, `active_phase = "looking"`,
/// resolved `active_thread`, `active_node`, optional coalesced `active_nodes`,
/// `active_turn_started_ms`, `active_since_ms`, `active_wake_seq`) on `agent:<principal>` at
/// `turn.start` / `turn.resumed`.
pub fn record_turn_start(
    store: &dyn StoreBackend,
    principal: &str,
    payload: &Value,
    explicit_wake_seq: Option<u64>,
) -> Result<Option<Actor>, String> {
    let clean = strip_agent_prefix(principal);
    if clean.is_empty() {
        return Ok(None);
    }
    let existing = actor_get(store, clean).ok().flatten();
    let now_ms = store_clock_ms(store);
    let last_turn_ms = now_ms.max(existing.as_ref().map_or(0, |a| meta_i64(a, META_LAST_TURN_MS)));
    let (mut raw_triggers, thread_hint) = extract_explicit_trigger_refs(payload);
    if raw_triggers.is_empty() {
        if let Some(origin_node) = existing
            .as_ref()
            .filter(|a| crate::role_fork::is_fork_actor(a))
            .and_then(|a| meta_ref(a, crate::role_fork::META_FORK_ORIGIN_NODE))
        {
            raw_triggers.push(origin_node);
        }
    }
    let mut active_nodes: Vec<String> = Vec::new();
    for nid in &raw_triggers {
        if let Some(node) = store.node_get(nid).ok().flatten().filter(|n| !n.deleted) {
            if !active_nodes.iter().any(|cur| cur == &node.id) {
                active_nodes.push(node.id);
            }
        }
    }
    let active_node = active_nodes.first().cloned();
    let mut trigger_refs: Vec<&str> = raw_triggers.iter().map(String::as_str).collect();
    if let Some(ref hint) = thread_hint {
        trigger_refs.push(hint.as_str());
    }
    let mut cache = HashMap::new();
    let active_thread = match existing.as_ref() {
        Some(actor) => resolve_actor_target_from_refs(store, actor, &trigger_refs, &mut cache)
            .map(|t| t.root_id)
            .or_else(|| {
                crate::role_fork::is_fork_actor(actor)
                    .then(|| meta_ref(actor, crate::role_fork::META_FORK_ORIGIN_THREAD))
                    .flatten()
            }),
        None => trigger_refs.iter().find_map(|nid| resolve_thread_root_cached(store, nid, &mut cache)),
    };
    let wake_seq = match (explicit_wake_seq.filter(|&s| s > 0), extract_store_trigger_seq(payload)) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => store.head_seq().ok().filter(|&s| s > 0),
    };
    let active_since_ms = earliest_turn_since_ms(
        store,
        &TurnStartAnchor {
            principal: clean,
            existing: existing.as_ref(),
            active_thread: active_thread.as_deref(),
            active_nodes: &active_nodes,
            wake_seq,
            now_ms,
        },
        &mut cache,
    );
    let patch = [
        (META_ACTIVE_TURN.into(), Some(json!(true))),
        (META_ACTIVE_PHASE.into(), Some(json!(ActivityPhase::Looking))),
        (META_ACTIVE_TOOL.into(), None),
        (META_ACTIVE_THREAD.into(), active_thread.map(|t| json!(t))),
        (META_ACTIVE_NODE.into(), active_node.map(|n| json!(n))),
        (META_ACTIVE_NODES.into(), (active_nodes.len() > 1).then(|| json!(active_nodes))),
        (META_ACTIVE_TURN_STARTED_MS.into(), Some(json!(now_ms))),
        (META_ACTIVE_SINCE_MS.into(), Some(json!(active_since_ms))),
        (META_ACTIVE_WAKE_SEQ.into(), wake_seq.map(|s| json!(s))),
        (META_LAST_TURN_MS.into(), Some(json!(last_turn_ms))),
    ];
    actor_patch_meta(store, &Caller::new(clean), clean, patch, None)
}

/// Normalizes an active tool name for ephemeral `meta.active_tool` display.
pub fn sanitize_active_tool_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/'))
        .take(MAX_ACTIVE_TOOL_CHARS)
        .collect();
    (!clean.is_empty()).then_some(clean)
}

fn backfill_active_thread_for_nodes(
    store: &dyn StoreBackend,
    actor: &Actor,
    active_nodes: &[String],
    patch: &mut Vec<(String, Option<Value>)>,
) {
    if meta_ref(actor, META_ACTIVE_THREAD).is_none() {
        let refs: Vec<&str> = active_nodes.iter().map(String::as_str).collect();
        let mut cache = HashMap::new();
        if let Some(target) = resolve_actor_target_from_refs(store, actor, &refs, &mut cache) {
            patch.push((META_ACTIVE_THREAD.into(), Some(json!(target.root_id))));
        }
    }
}

/// Promotes an active turn's `meta.active_phase` from [`ActivityPhase::Looking`] to
/// [`ActivityPhase::Thinking`] when the first model step starts (never regressing `Working` or
/// `Reviewing`).
pub fn promote_turn_thinking(store: &dyn StoreBackend, principal: &str) -> Result<Option<Actor>, String> {
    flush_step_start_activity(store, principal, true, &[])
}

/// Appends deduplicated mid-turn steered message/task node IDs into an active turn's
/// `meta.active_nodes` (and backfills `meta.active_node`/`meta.active_thread` only when unset),
/// preserving any existing primary `active_node` and `active_thread` with no count cap.
pub fn record_turn_steered_nodes(
    store: &dyn StoreBackend,
    principal: &str,
    node_ids: &[String],
) -> Result<Option<Actor>, String> {
    if node_ids.is_empty() {
        return Ok(None);
    }
    flush_step_start_activity(store, principal, false, node_ids)
}

/// Atomically promotes `Looking` -> `Thinking` (when `promote_thinking` is `true`) and flushes any
/// buffered mid-turn steered `node_ids` into `meta.active_nodes` in a single `actor_patch_meta`.
pub(crate) fn flush_step_start_activity(
    store: &dyn StoreBackend,
    principal: &str,
    promote_thinking: bool,
    steered_nodes: &[String],
) -> Result<Option<Actor>, String> {
    let clean = strip_agent_prefix(principal);
    if clean.is_empty() {
        return Ok(None);
    }
    let Some(actor) = actor_get(store, clean)?.filter(Actor::is_turn_active) else {
        return Ok(None);
    };
    let mut patch = Vec::new();
    if promote_thinking
        && matches!(
            meta_str(&actor, META_ACTIVE_PHASE).and_then(ActivityPhase::parse),
            None | Some(ActivityPhase::Looking)
        )
    {
        patch.push((META_ACTIVE_PHASE.into(), Some(json!(ActivityPhase::Thinking))));
    }
    let mut merged_nodes = actor_active_node_refs(&actor);
    let mut nodes_changed = false;
    for raw in steered_nodes {
        let Some(nid) = normalize_node_ref(raw) else { continue };
        if !merged_nodes.iter().any(|cur| cur == &nid) {
            if let Some(node) = store.node_get(&nid).ok().flatten().filter(|n| !n.deleted) {
                merged_nodes.push(node.id);
                nodes_changed = true;
            }
        }
    }
    if nodes_changed {
        if meta_ref(&actor, META_ACTIVE_NODE).is_none() {
            if let Some(first) = merged_nodes.first() {
                patch.push((META_ACTIVE_NODE.into(), Some(json!(first))));
            }
        }
        if merged_nodes.len() > 1 {
            patch.push((META_ACTIVE_NODES.into(), Some(json!(merged_nodes))));
        }
    }
    backfill_active_thread_for_nodes(store, &actor, &merged_nodes, &mut patch);
    if patch.is_empty() {
        return Ok(Some(actor));
    }
    actor_patch_meta(store, &Caller::new(clean), clean, patch, None)
}

/// Clears a mid-turn steered thread (other than the turn's primary `active_node`/`active_thread`)
/// from `meta.active_nodes` after a successful `store_reply`, recording the answered wake's
/// `source_seq` in `meta.fork_consumed_seqs` and pruning `swarm_wake` locally while preserving
/// the primary turn target and any newer un-replied wake on the same thread.
pub fn clear_steered_active_thread(
    store: &dyn StoreBackend,
    principal: &str,
    replied_ref: &str,
    reply_seq: Option<u64>,
    extra_consumed_by_node: &[(String, Vec<u64>)],
) -> Result<Option<Actor>, String> {
    let clean = strip_agent_prefix(principal);
    let Some(norm_ref) = normalize_node_ref(replied_ref) else {
        return Ok(None);
    };
    if clean.is_empty() {
        return Ok(None);
    }
    let Some(actor) = actor_get(store, clean)?.filter(Actor::is_turn_active) else {
        return Ok(None);
    };
    let mut cache = HashMap::new();
    let replied_root =
        resolve_thread_root_cached(store, &norm_ref, &mut cache).unwrap_or_else(|| norm_ref.clone());
    let primary_node = meta_ref(&actor, META_ACTIVE_NODE);
    let primary_thread = meta_str(&actor, META_ACTIVE_THREAD)
        .and_then(|t| resolve_thread_root_cached(store, t, &mut cache).or_else(|| normalize_node_ref(t)))
        .or_else(|| primary_node.as_deref().and_then(|n| resolve_thread_root_cached(store, n, &mut cache)));
    if primary_thread.as_deref() == Some(replied_root.as_str()) {
        return Ok(Some(actor));
    }
    let wake_state: Option<DeliveredWakeState> = store
        .node_get(&delivered_wake_node_id(&format!("agent:{clean}")))
        .ok()
        .flatten()
        .filter(|n| !n.deleted)
        .and_then(|n| serde_json::from_value(n.body).ok());
    let wake_seq_for_node = |nid: &str| {
        wake_state
            .as_ref()
            .and_then(|st| st.wakes.iter().find(|w| w.node_id == nid))
            .map(|w| w.source_seq)
            .filter(|&s| s > 0)
    };
    let active_nodes = actor_active_node_refs(&actor);
    let mut remaining = Vec::with_capacity(active_nodes.len());
    let (mut removed_any, mut consumed_to_add) = (false, Vec::new());
    let rseq = reply_seq.filter(|&s| s > 0);
    for nid in active_nodes {
        let nid_root =
            resolve_thread_root_cached(store, &nid, &mut cache).unwrap_or_else(|| nid.clone());
        let matches =
            primary_node.as_deref() != Some(nid.as_str()) && (nid == norm_ref || nid_root == replied_root);
        let wseq = matches.then(|| wake_seq_for_node(&nid)).flatten();
        let extra_seqs: Vec<u64> = if matches {
            extra_consumed_by_node
                .iter()
                .filter(|(enid, _)| enid == &nid)
                .flat_map(|(_, seqs)| seqs.iter().copied())
                .filter(|&s| s > 0)
                .collect()
        } else {
            Vec::new()
        };
        let max_seq = wseq.into_iter().chain(extra_seqs.iter().copied()).max();
        if !matches || rseq.zip(max_seq).is_some_and(|(rs, ws)| ws > rs) {
            remaining.push(nid);
            continue;
        }
        removed_any = true;
        if let Some(ws) = wseq {
            consumed_to_add.push(ws);
        }
        consumed_to_add.extend(extra_seqs);
    }
    let mut patch = Vec::new();
    if removed_any {
        patch.push((META_ACTIVE_NODES.into(), (remaining.len() > 1).then(|| json!(remaining))));
    }
    let floor = meta_u64(&actor, META_CONSUMED_WAKE_SEQ);
    if let Some(next_seqs) =
        merge_fork_consumed_seqs_for_store(store, clean, Some(&actor), floor, consumed_to_add)
    {
        patch.push((META_FORK_CONSUMED_SEQS.into(), Some(json!(next_seqs))));
    }
    if patch.is_empty() {
        return Ok(Some(actor));
    }
    let updated = actor_patch_meta(store, &Caller::new(clean), clean, patch, None)?;
    if let Some(ref a) = updated {
        prune_delivered_wake_node_if_local(store, clean, a);
    }
    Ok(updated)
}

/// Promotes an active turn's `meta.active_phase` from [`ActivityPhase::Looking`] /
/// [`ActivityPhase::Thinking`] to [`ActivityPhase::Reviewing`] (for reviewers) or
/// [`ActivityPhase::Working`] (all other agents).
pub fn promote_turn_activity(store: &dyn StoreBackend, principal: &str) -> Result<Option<Actor>, String> {
    record_turn_tool_call(store, principal, None)
}

/// Promotes an active turn to [`ActivityPhase::Reviewing`] / [`ActivityPhase::Working`] and
/// optionally records the bounded `meta.active_tool` name for reconnect/refresh visibility.
pub fn record_turn_tool_call(
    store: &dyn StoreBackend,
    principal: &str,
    tool_name: Option<&str>,
) -> Result<Option<Actor>, String> {
    let clean = strip_agent_prefix(principal);
    if clean.is_empty() {
        return Ok(None);
    }
    let Some(actor) = actor_get(store, clean)?.filter(Actor::is_turn_active) else {
        return Ok(None);
    };
    let target_phase =
        if is_reviewer_actor(&actor) { ActivityPhase::Reviewing } else { ActivityPhase::Working };
    let mut patch = Vec::new();
    if meta_str(&actor, META_ACTIVE_PHASE).and_then(ActivityPhase::parse) != Some(target_phase) {
        patch.push((META_ACTIVE_PHASE.into(), Some(json!(target_phase))));
    }
    if let Some(tool) = tool_name.and_then(sanitize_active_tool_name) {
        if meta_str(&actor, META_ACTIVE_TOOL) != Some(tool.as_str()) {
            patch.push((META_ACTIVE_TOOL.into(), Some(json!(tool))));
        }
    }
    let active_nodes = actor_active_node_refs(&actor);
    backfill_active_thread_for_nodes(store, &actor, &active_nodes, &mut patch);
    if patch.is_empty() {
        return Ok(Some(actor));
    }
    actor_patch_meta(store, &Caller::new(clean), clean, patch, None)
}

/// Returns `true` when `actor.meta.fork_consumed_seqs` already records `seq` (`seq > 0`).
pub(crate) fn actor_fork_consumed_contains(actor: &Actor, seq: u64) -> bool {
    seq > 0
        && actor
            .meta
            .get(META_FORK_CONSUMED_SEQS)
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().filter_map(Value::as_u64).any(|s| s == seq))
}

fn unpruned_wake_source_seqs(store: &dyn StoreBackend, clean_principal: &str) -> HashSet<u64> {
    let nid = delivered_wake_node_id(&format!("agent:{clean_principal}"));
    store
        .node_get(&nid)
        .ok()
        .flatten()
        .filter(|n| !n.deleted)
        .and_then(|n| serde_json::from_value::<DeliveredWakeState>(n.body).ok())
        .map(|st| st.wakes.into_iter().filter_map(|w| (w.source_seq > 0).then_some(w.source_seq)).collect())
        .unwrap_or_default()
}

fn merge_fork_consumed_seqs_for_store(
    store: &dyn StoreBackend,
    clean_principal: &str,
    existing: Option<&Actor>,
    consumed_floor: u64,
    add: impl IntoIterator<Item = u64>,
) -> Option<Vec<u64>> {
    let orig: Vec<u64> = existing
        .and_then(|a| a.meta.get(META_FORK_CONSUMED_SEQS))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_u64).filter(|&s| s > 0).collect())
        .unwrap_or_default();
    let mut seqs = orig.clone();
    for s in add {
        if s > 0 && !seqs.contains(&s) {
            seqs.push(s);
        }
    }
    if seqs.len() > MAX_FORK_CONSUMED_SEQS {
        // Prune entries already at or below the contiguous `consumed_wake_seq` floor before
        // FIFO-evicting so stale entries never displace out-of-order consumed wakes above the
        // floor (while retaining recent entries below the cap for `recovered_wake_seq` dedup).
        seqs.retain(|&s| s > consumed_floor);
    }
    if seqs.len() > MAX_FORK_CONSUMED_SEQS {
        // Never evict a `source_seq` still present in the unpruned `swarm_wake` node (e.g. over
        // remote RPC before `AttentionCap` runs its next prune) so consumed wakes never resurrect.
        let pinned = unpruned_wake_source_seqs(store, clean_principal);
        let mut drop_needed = seqs.len() - MAX_FORK_CONSUMED_SEQS;
        seqs.retain(|s| {
            if drop_needed > 0 && !pinned.contains(s) {
                drop_needed -= 1;
                false
            } else {
                true
            }
        });
    }
    (seqs != orig).then_some(seqs)
}

/// Monotonically advances `actor.meta.consumed_wake_seq` to at least `floor_seq` when the
/// contiguous watcher cursor advances outside a trunk turn (e.g. via `ack_seq`), pruning
/// `fork_consumed_seqs` entries `<= floor_seq` if the list exceeds `MAX_FORK_CONSUMED_SEQS`.
pub(crate) fn advance_consumed_wake_seq(
    store: &dyn StoreBackend,
    principal: &str,
    floor_seq: u64,
) -> Result<Option<Actor>, String> {
    let clean = strip_agent_prefix(principal);
    if floor_seq == 0 || clean.is_empty() {
        return Ok(None);
    }
    let Some(actor) = actor_get(store, clean)? else {
        return Ok(None);
    };
    let prev = actor.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0);
    let next = prev.max(floor_seq);
    let mut patch = Vec::new();
    if next > prev {
        patch.push((META_CONSUMED_WAKE_SEQ.into(), Some(json!(next))));
    }
    if let Some(pruned) =
        merge_fork_consumed_seqs_for_store(store, clean, Some(&actor), next, std::iter::empty())
    {
        patch.push((META_FORK_CONSUMED_SEQS.into(), Some(json!(pruned))));
    }
    let updated = if patch.is_empty() {
        Some(actor)
    } else {
        actor_patch_meta(store, &Caller::new(clean), clean, patch, None)?
    };
    if let Some(ref a) = updated {
        prune_delivered_wake_node_if_local(store, clean, a);
    }
    Ok(updated)
}

/// Records the `wake.seq` and `source_seq` values handled by a completed prefix fork (or
/// permanently skipped retry-exhausted wake) on `trunk_principal`'s `meta.fork_consumed_seqs` so
/// the projected `swarm_wake` clears immediately without advancing `consumed_wake_seq` past
/// unrelated earlier wakes.
pub fn record_fork_consumed_wake(
    store: &dyn StoreBackend,
    trunk_principal: &str,
    wake_seq: u64,
    wake_payload: &Value,
) -> Result<Option<Actor>, String> {
    let clean = strip_agent_prefix(trunk_principal);
    if clean.is_empty() {
        return Ok(None);
    }
    let Some(actor) = actor_get(store, clean)? else {
        return Ok(None);
    };
    let mut extra = Vec::new();
    if wake_seq > 0 {
        extra.push(wake_seq);
    }
    bump_payload_seqs(wake_payload, &mut |v| {
        if let Some(s) = v.filter(|&s| s > 0) {
            extra.push(s);
        }
    });
    let floor = actor.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0);
    let updated = match merge_fork_consumed_seqs_for_store(store, clean, Some(&actor), floor, extra)
    {
        Some(seqs) => actor_patch_meta(
            store,
            &Caller::new(clean),
            clean,
            [(META_FORK_CONSUMED_SEQS.into(), Some(json!(seqs)))],
            None,
        )?,
        None => Some(actor),
    };
    if let Some(ref a) = updated {
        prune_delivered_wake_node_if_local(store, clean, a);
    }
    Ok(updated)
}

/// Clears all ephemeral active-turn metadata on `agent:<principal>` and monotonically advances
/// `meta.consumed_wake_seq` and `meta.last_turn_done_ms` so consumed `wake.deliver` signals
/// disappear immediately on silent completion, error, or abort.
pub fn record_turn_end(
    store: &dyn StoreBackend,
    principal: &str,
    consumed_seq_hint: Option<u64>,
) -> Result<Option<Actor>, String> {
    record_turn_end_bounded(store, principal, consumed_seq_hint, None, &[])
}

/// Bounded variant of [`record_turn_end`] used by `DeferredWatcherCursor` so out-of-order
/// completion of a prioritized urgent/`human_post` wake records its exact seqs in
/// `meta.fork_consumed_seqs` without advancing `meta.consumed_wake_seq` past older unacked trunk or
/// prefix-fork wakes.
pub(crate) fn record_turn_end_bounded(
    store: &dyn StoreBackend,
    principal: &str,
    consumed_seq_hint: Option<u64>,
    max_contiguous_seq: Option<u64>,
    out_of_order_seqs: &[u64],
) -> Result<Option<Actor>, String> {
    let clean = strip_agent_prefix(principal);
    if clean.is_empty() {
        return Ok(None);
    }
    let existing = actor_get(store, clean).ok().flatten();
    let now_ms = store_clock_ms(store);
    let prev_turn_ms = existing.as_ref().map_or(0, |a| meta_i64(a, META_LAST_TURN_MS));
    let prev_done_ms = existing.as_ref().map_or(0, |a| meta_i64(a, META_LAST_TURN_DONE_MS));
    let prev_consumed = existing.as_ref().map_or(0, |a| meta_u64(a, META_CONSUMED_WAKE_SEQ));
    let prev_active_seq = existing.as_ref().map_or(0, |a| meta_u64(a, META_ACTIVE_WAKE_SEQ));
    let raw_candidate = prev_active_seq.max(consumed_seq_hint.unwrap_or(0));
    let bounded_candidate = max_contiguous_seq.map_or(raw_candidate, |cap| raw_candidate.min(cap));
    let next_consumed = prev_consumed.max(bounded_candidate);

    let mut patch = clear_active_turn_patch();
    patch.push((META_LAST_TURN_MS.into(), Some(json!(now_ms.max(prev_turn_ms)))));
    patch.push((META_LAST_TURN_DONE_MS.into(), Some(json!(now_ms.max(prev_done_ms)))));
    if next_consumed > 0 {
        patch.push((META_CONSUMED_WAKE_SEQ.into(), Some(json!(next_consumed))));
    }
    if let Some(next_fork_seqs) = merge_fork_consumed_seqs_for_store(
        store,
        clean,
        existing.as_ref(),
        next_consumed,
        out_of_order_seqs.iter().copied(),
    ) {
        patch.push((META_FORK_CONSUMED_SEQS.into(), Some(json!(next_fork_seqs))));
    }
    let updated = actor_patch_meta(store, &Caller::new(clean), clean, patch, None)?;
    if let Some(ref a) = updated {
        prune_delivered_wake_node_if_local(store, clean, a);
    }
    Ok(updated)
}

/// Clears live active-turn metadata after a turn is interrupted by graceful shutdown or
/// `force_stop` **without** advancing `meta.consumed_wake_seq` or `meta.last_turn_done_ms`, since
/// the uncommitted wake remains eligible for replay on restart.
pub fn clear_interrupted_turn(store: &dyn StoreBackend, principal: &str) -> Result<Option<Actor>, String> {
    let clean = strip_agent_prefix(principal);
    if clean.is_empty() {
        return Ok(None);
    }
    actor_patch_meta(store, &Caller::new(clean), clean, clear_active_turn_patch(), None)
}

#[derive(Clone, Debug)]
struct LiveAgentEntry {
    handle: String,
    phase: ActivityPhase,
    started_ms: i64,
}

impl LiveAgentEntry {
    fn sort_ts(&self) -> i64 {
        if self.started_ms > 0 { self.started_ms } else { i64::MAX }
    }

    /// Deterministic sticky first-in ordering: earliest active wake/turn start wins regardless of
    /// role or subsequent phase transitions, breaking equal-timestamp ties strictly by handle.
    fn cmp_first_in(&self, other: &Self) -> Ordering {
        self.sort_ts()
            .cmp(&other.sort_ts())
            .then_with(|| self.handle.cmp(&other.handle))
    }

    /// Merges another signal for the same agent, keeping the strongest phase (so a newer pending
    /// wake never regresses `working` -> `looking`) and earliest positive start timestamp.
    fn merge_from(&mut self, incoming: &Self) {
        if incoming.phase.tie_rank() < self.phase.tie_rank() {
            self.phase = incoming.phase;
        }
        if incoming.started_ms > 0 && (self.started_ms <= 0 || incoming.started_ms < self.started_ms)
        {
            self.started_ms = incoming.started_ms;
        }
    }
}

struct TargetAgentMeta {
    handle: String,
    consumed_wake_seq: u64,
    fork_consumed_seqs: HashSet<u64>,
    last_turn_done_ms: i64,
    live_or_wakeable: bool,
    offline: bool,
    busy: bool,
    active_roots: HashSet<String>,
    active_msgs: HashSet<String>,
}

fn agent_meta_from_actor(actor: &Actor) -> TargetAgentMeta {
    TargetAgentMeta {
        handle: strip_agent_prefix(actor.short_id()).trim().to_string(),
        consumed_wake_seq: actor.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0),
        fork_consumed_seqs: actor
            .meta
            .get(META_FORK_CONSUMED_SEQS)
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_u64).filter(|&s| s > 0).collect())
            .unwrap_or_default(),
        last_turn_done_ms: actor.meta.get(META_LAST_TURN_DONE_MS).and_then(Value::as_i64).unwrap_or(0),
        live_or_wakeable: false,
        offline: actor.offline,
        busy: actor.is_turn_active(),
        active_roots: HashSet::new(),
        active_msgs: HashSet::new(),
    }
}

struct FinishedForkWake {
    origin_node: Option<String>,
    origin_thread: Option<String>,
    consumed_seq: u64,
    done_ms: i64,
}

struct PendingWake {
    target: String,
    node_id: String,
    thread_hint: Option<String>,
    wake_seq: u64,
    source_seq: u64,
    at_ms: i64,
    queued_at_ms: i64,
    human: bool,
    urgent: bool,
}

struct QueuedHumanWake {
    root_id: String,
    msg_id: String,
    node_id: String,
    source_seq: u64,
    queued_at_ms: i64,
    urgent: bool,
}

fn upsert_waiting(
    buckets: &mut BTreeMap<String, ThreadWaiting>,
    key: String,
    cand: ThreadWaiting,
) {
    let replace = buckets.get(&key).is_none_or(|cur| {
        (cand.offline, cand.ahead, cand.since_ms, &cand.agent)
            < (cur.offline, cur.ahead, cur.since_ms, &cur.agent)
    });
    if replace {
        buckets.insert(key, cand);
    }
}

fn upsert_entry(
    buckets: &mut BTreeMap<String, HashMap<String, LiveAgentEntry>>,
    key: String,
    entry: LiveAgentEntry,
) {
    let slot = buckets.entry(key).or_default();
    if let Some(existing) = slot.get_mut(&entry.handle) {
        existing.merge_from(&entry);
    } else {
        slot.insert(entry.handle.clone(), entry);
    }
}

fn finalize_buckets(
    raw: BTreeMap<String, HashMap<String, LiveAgentEntry>>,
) -> BTreeMap<String, ThreadActivity> {
    let mut out = BTreeMap::new();
    for (id, map) in raw {
        let mut entries: Vec<LiveAgentEntry> = map.into_values().collect();
        if entries.is_empty() {
            continue;
        }
        entries.sort_by(LiveAgentEntry::cmp_first_in);
        let phase = entries[0].phase;
        let agents = entries.into_iter().map(|e| e.handle).collect();
        out.insert(id, ThreadActivity { phase, agents });
    }
    out
}

fn effective_wake_at_ms(raw_at_ms: i64, node_updated_at: i64, now_ms: i64) -> i64 {
    if raw_at_ms <= 0 {
        return node_updated_at;
    }
    if raw_at_ms > now_ms && node_updated_at > 0 && node_updated_at <= now_ms {
        node_updated_at
    } else {
        raw_at_ms
    }
}

fn is_wake_fresh(at_ms: i64, now_ms: i64, ttl_ms: i64) -> bool {
    if ttl_ms <= 0 || at_ms <= 0 {
        return false;
    }
    at_ms > now_ms || now_ms.saturating_sub(at_ms) <= ttl_ms
}

fn is_wake_consumed(
    wake_seq: u64,
    source_seq: u64,
    at_ms: i64,
    meta: &TargetAgentMeta,
    last_err: (u64, i64),
) -> bool {
    let floor = meta.consumed_wake_seq.max(last_err.0);
    if wake_seq > 0 && (wake_seq <= floor || meta.fork_consumed_seqs.contains(&wake_seq)) {
        return true;
    }
    if source_seq > 0 && (source_seq <= floor || meta.fork_consumed_seqs.contains(&source_seq)) {
        return true;
    }
    let done_ms = meta.last_turn_done_ms.max(last_err.1);
    wake_seq == 0 && source_seq == 0 && done_ms > 0 && at_ms <= done_ms
}

fn is_wake_handled_by_finished_fork(
    forks: Option<&Vec<FinishedForkWake>>,
    node_id: &str,
    root_id: &str,
    wake_seq: u64,
    source_seq: u64,
    at_ms: i64,
) -> bool {
    let Some(list) = forks else {
        return false;
    };
    list.iter().any(|f| {
        let same_target = match f.origin_node.as_deref() {
            Some(on) => on == node_id,
            None => f.origin_thread.as_deref() == Some(root_id),
        };
        if !same_target {
            return false;
        }
        (wake_seq > 0 && f.consumed_seq > 0 && wake_seq <= f.consumed_seq)
            || (source_seq > 0 && f.consumed_seq > 0 && source_seq <= f.consumed_seq)
            || (wake_seq == 0 && source_seq == 0 && f.done_ms > 0 && at_ms <= f.done_ms)
    })
}

/// Aggregates live per-thread agent activity from `Store` actor nodes, projected
/// [`TAG_SWARM_WAKE`] nodes, and recent `wake.deliver` / `worker.error` `StoreEvent`s.
///
/// Cost is `O(agents + recent_events + active_refs)` — independent of total feed post count.
pub fn collect_thread_activity(
    store: &dyn StoreBackend,
    now_ms: i64,
    opts: ThreadActivityOpts,
) -> Result<BTreeMap<String, ThreadActivity>, String> {
    Ok(collect_activity_snapshot(store, now_ms, opts)?.by_thread)
}

/// Aggregates live per-thread and per-message agent activity in a single pass over `Store` actor
/// nodes, projected [`TAG_SWARM_WAKE`] nodes, and recent `wake.deliver` / `worker.error` events.
///
/// Cost is `O(agents + recent_events + active_refs)` — independent of total feed post count.
pub fn collect_activity_snapshot(
    store: &dyn StoreBackend,
    now_ms: i64,
    opts: ThreadActivityOpts,
) -> Result<ActivitySnapshot, String> {
    collect_activity_snapshot_scoped(store, now_ms, opts, None)
}

/// Thread-scoped variant of [`collect_activity_snapshot`] for `GET /api/feed?thread_root_id=...`.
/// Batches actor/`working_on`/`swarm_wake` reads and target-chain frontier prefetch via
/// `TargetWalkCache`, restricting emitted entries to `thread_root_id` and `thread_message_ids`
/// while preserving exact `by_thread[thread_root_id]` and `by_message[id]` parity.
pub fn collect_activity_snapshot_for_thread(
    store: &dyn StoreBackend,
    now_ms: i64,
    opts: ThreadActivityOpts,
    thread_root_id: &str,
    thread_message_ids: &HashSet<&str>,
) -> Result<ActivitySnapshot, String> {
    let root = normalize_node_ref(thread_root_id);
    collect_activity_snapshot_scoped(
        store,
        now_ms,
        opts,
        root.as_deref().map(|r| (r, thread_message_ids)),
    )
}

fn collect_activity_snapshot_scoped(
    store: &dyn StoreBackend,
    now_ms: i64,
    opts: ThreadActivityOpts,
    thread_scope: Option<(&str, &HashSet<&str>)>,
) -> Result<ActivitySnapshot, String> {
    let snap = store.read_snapshot(vec![
        read_nodes_by_tags(&[TAG_ACTOR, TAG_AGENT]),
        StoreRead::Edges { src: None, dst: None, kind: Some(EDGE_KIND_WORKING_ON.into()) },
        read_nodes_by_tags(&[TAG_SWARM_WAKE]),
    ])?;
    let head_seq = snap.seq;
    let [a_res, e_res, w_res]: [StoreReadResult; 3] = snap
        .results
        .try_into()
        .map_err(|_| "unexpected activity snapshot result count".to_string())?;
    let StoreReadResult::Nodes(actor_nodes) = a_res else {
        return Err(format!("unexpected actor Nodes result: {a_res:?}"));
    };
    if actor_nodes.is_empty() {
        return Ok(ActivitySnapshot::default());
    }
    let StoreReadResult::Edges(wo_edges) = e_res else {
        return Err(format!("unexpected working_on Edges result: {e_res:?}"));
    };
    let StoreReadResult::Nodes(wake_nodes) = w_res else {
        return Err(format!("unexpected swarm_wake Nodes result: {w_res:?}"));
    };
    let mut wo_best: BTreeMap<String, (i64, String)> = BTreeMap::new();
    for e in wo_edges {
        if let Some(target) = e.dst.strip_prefix("node:") {
            if wo_best.get(&e.src).is_none_or(|(ts, _)| e.created_at >= *ts) {
                wo_best.insert(e.src, (e.created_at, target.to_string()));
            }
        }
    }
    let actors: Vec<Actor> = actor_nodes
        .into_iter()
        .filter(|n| !n.deleted)
        .map(|n| Actor::from_node(&n, wo_best.get(&n.id).map(|(_, v)| v.clone())))
        .collect();
    if actors.is_empty() {
        return Ok(ActivitySnapshot::default());
    }

    let mut targets_by_id: HashMap<String, TargetAgentMeta> = HashMap::new();
    let mut finished_forks_by_trunk: HashMap<String, Vec<FinishedForkWake>> = HashMap::new();
    let mut active_fork_claims: HashMap<String, (HashSet<String>, HashSet<String>)> = HashMap::new();
    let mut by_thread: BTreeMap<String, HashMap<String, LiveAgentEntry>> = BTreeMap::new();
    let mut by_message: BTreeMap<String, HashMap<String, LiveAgentEntry>> = BTreeMap::new();
    let mut target_cache: TargetCache = HashMap::new();
    let mut walk_cache = TargetWalkCache::default();
    let in_thread_scope = |root: &str| thread_scope.is_none_or(|(sr, _)| root == sr);
    let in_msg_scope = |mid: &str| thread_scope.is_none_or(|(sr, sm)| mid == sr || sm.contains(mid));
    {
        let mut seeds = Vec::new();
        for actor in &actors {
            let (online, _, _) = eval_actor_liveness(actor, opts.stale_after_secs, now_ms);
            if !actor.is_turn_active()
                || !online
                || is_activity_actor_retired(actor, opts.stale_after_secs, now_ms)
            {
                continue;
            }
            let refs = actor_active_node_refs(actor);
            let has_refs = !refs.is_empty();
            seeds.extend(refs);
            if let Some(t) = meta_str(actor, META_ACTIVE_THREAD) {
                seeds.push(t.to_string());
            } else if !has_refs {
                if let Some(ref wo) = actor.working_on {
                    seeds.push(wo.clone());
                } else {
                    seeds.extend(ephemeral_for_tasks(actor));
                }
            }
        }
        walk_cache.prefetch_frontier(store, &seeds, &target_cache);
    }

    for actor in &actors {
        let fork_parent = crate::role_fork::fork_parent_of_actor(actor)
            .map(|p| strip_agent_prefix(&p).trim().to_string())
            .filter(|p| !p.is_empty());
        let consumed_wake_seq = meta_u64(actor, META_CONSUMED_WAKE_SEQ);
        let last_turn_done_ms = meta_i64(actor, META_LAST_TURN_DONE_MS);
        if let Some(ref trunk) = fork_parent {
            if !actor.is_turn_active() {
                let status = meta_str(actor, crate::role_fork::META_LAST_TURN_STATUS).map(str::trim);
                let errored = status
                    .is_some_and(|s| matches!(s, "error" | "denied" | "preempted" | "aborted"));
                let completed = last_turn_done_ms > 0 || status == Some("completed");
                let done_ms = last_turn_done_ms.max(meta_i64(actor, crate::actors::META_RETIRED_AT_MS));
                if !errored && completed && (consumed_wake_seq > 0 || done_ms > 0) {
                    finished_forks_by_trunk.entry(format!("agent:{trunk}")).or_default().push(
                        FinishedForkWake {
                            origin_node: meta_ref(actor, crate::role_fork::META_FORK_ORIGIN_NODE),
                            origin_thread: meta_ref(actor, crate::role_fork::META_FORK_ORIGIN_THREAD),
                            consumed_seq: consumed_wake_seq,
                            done_ms,
                        },
                    );
                }
            }
        }
        let (online, _, _) = eval_actor_liveness(actor, opts.stale_after_secs, now_ms);
        let paged_out_wakeable = !online && is_paged_out_wakeable_actor(actor);
        if is_activity_actor_retired(actor, opts.stale_after_secs, now_ms) && !paged_out_wakeable {
            continue;
        }
        let raw_handle = strip_agent_prefix(actor.short_id()).trim().to_string();
        if raw_handle.is_empty() {
            continue;
        }
        let handle = fork_parent.clone().unwrap_or(raw_handle);
        let (mut claimed_roots, mut claimed_msgs) = (HashSet::new(), HashSet::new());

        if online && actor.is_turn_active() {
            let active_refs = actor_active_node_refs(actor);
            let mut targets: Vec<ResolvedMessageTarget> = active_refs
                .iter()
                .filter_map(|nid| resolve_message_target_with(store, nid, &mut target_cache, &mut walk_cache))
                .collect();
            let explicit_thread = meta_str(actor, META_ACTIVE_THREAD)
                .and_then(|t| resolve_message_target_with(store, t, &mut target_cache, &mut walk_cache));
            let had_specific_refs = !active_refs.is_empty();
            let fallback = targets.is_empty().then(|| {
                explicit_thread.clone().or_else(|| {
                    resolve_actor_target_with(store, actor, &[], &mut target_cache, &mut walk_cache)
                })
            }).flatten();
            if !targets.is_empty() || fallback.is_some() {
                let phase = meta_str(actor, META_ACTIVE_PHASE)
                    .and_then(ActivityPhase::parse)
                    .unwrap_or_else(|| {
                        if meta_str(actor, META_ACTIVE_TOOL).is_some_and(|s| !s.trim().is_empty()) {
                            if is_reviewer_actor(actor) { ActivityPhase::Reviewing } else { ActivityPhase::Working }
                        } else {
                            ActivityPhase::Looking
                        }
                    });
                let turn_started_ms = actor
                    .meta
                    .get(META_ACTIVE_TURN_STARTED_MS)
                    .and_then(Value::as_i64)
                    .or_else(|| actor.meta.get(META_LAST_TURN_MS).and_then(Value::as_i64))
                    .unwrap_or(actor.updated_at);
                let started_ms = match meta_i64(actor, META_ACTIVE_SINCE_MS) {
                    s if s > 0 && turn_started_ms > 0 => s.min(turn_started_ms),
                    s if s > 0 => s,
                    _ => turn_started_ms,
                };
                let entry = LiveAgentEntry { handle: handle.clone(), phase, started_ms };
                if let Some(fb) = fallback {
                    claimed_roots.insert(fb.root_id.clone());
                    let all_missing = had_specific_refs
                        && active_refs.iter().all(|nid| walk_cache.node_get(store, nid).is_none());
                    if !all_missing {
                        claimed_msgs.insert(fb.message_id.clone());
                    }
                    if in_thread_scope(&fb.root_id) {
                        upsert_entry(&mut by_thread, fb.root_id, entry.clone());
                    }
                    if !all_missing && in_msg_scope(&fb.message_id) {
                        upsert_entry(&mut by_message, fb.message_id, entry);
                    }
                } else {
                    if let Some(et) = explicit_thread {
                        claimed_roots.insert(et.root_id.clone());
                        if in_thread_scope(&et.root_id)
                            && !targets.iter().any(|t| t.root_id == et.root_id)
                        {
                            upsert_entry(&mut by_thread, et.root_id, entry.clone());
                        }
                    }
                    for t in targets.drain(..) {
                        claimed_roots.insert(t.root_id.clone());
                        claimed_msgs.insert(t.message_id.clone());
                        if in_thread_scope(&t.root_id) {
                            upsert_entry(&mut by_thread, t.root_id, entry.clone());
                        }
                        if in_msg_scope(&t.message_id) {
                            upsert_entry(&mut by_message, t.message_id, entry.clone());
                        }
                    }
                }
            }
        }

        if let Some(ref trunk) = fork_parent {
            if !claimed_roots.is_empty() || !claimed_msgs.is_empty() {
                let slot = active_fork_claims.entry(format!("agent:{trunk}")).or_default();
                slot.0.extend(claimed_roots);
                slot.1.extend(claimed_msgs);
            }
            continue;
        }
        let mut meta = agent_meta_from_actor(actor);
        meta.handle = handle;
        meta.live_or_wakeable = online || paged_out_wakeable;
        meta.offline = !online;
        meta.busy = online && actor.is_turn_active();
        meta.active_roots = claimed_roots;
        meta.active_msgs = claimed_msgs;
        targets_by_id.insert(actor.id.clone(), meta);
    }
    for (trunk_id, (roots, msgs)) in active_fork_claims {
        if let Some(meta) = targets_by_id.get_mut(&trunk_id) {
            meta.active_roots.extend(roots);
            meta.active_msgs.extend(msgs);
        }
    }
    if targets_by_id.is_empty() {
        return Ok(ActivitySnapshot::default());
    }

    let since = head_seq.saturating_sub(RECENT_EVENT_SCAN_LIMIT);
    let recent_events = store.events_since(since, Some(RECENT_EVENT_SCAN_LIMIT as usize))?;
    let mut last_err: HashMap<String, (u64, i64)> = HashMap::new();
    for ev in &recent_events {
        let err_actor = if ev.kind == EVENT_WORKER_ERROR {
            canonical_actor_id(&ev.actor).ok()
        } else if ev.kind == EVENT_AGENT_PAGE_IN_FAILED {
            ev.payload
                .get("actor_id")
                .or_else(|| ev.payload.get("principal"))
                .and_then(Value::as_str)
                .and_then(|raw| canonical_actor_id(raw).ok())
        } else {
            None
        };
        if let Some(aid) = err_actor {
            let slot = last_err.entry(aid).or_insert((0, 0));
            slot.0 = slot.0.max(ev.seq);
            slot.1 = slot.1.max(ev.created_at);
        }
    }

    let mut pending_wakes: Vec<PendingWake> = Vec::new();
    let mut pending_idx: HashMap<(String, String, u64), usize> = HashMap::new();
    let mut seen_event_wakes: HashMap<(String, String, u64), bool> = HashMap::new();
    for ev in recent_events.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER) {
        let target = ev.target.trim();
        let Some(meta) = targets_by_id.get(target) else { continue };
        let fresh = opts.pending_wake_ttl_ms > 0 && is_wake_fresh(ev.created_at, now_ms, opts.pending_wake_ttl_ms);
        let items = ev.payload.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        for item in extract_wake_items(&ev.payload, items) {
            let key = (target.to_string(), item.node_id.clone(), item.source_seq);
            let consumed = is_wake_consumed(ev.seq, item.source_seq, ev.created_at, meta, (0, 0));
            seen_event_wakes.insert(key.clone(), consumed);
            if consumed || (!item.human && !fresh) {
                continue;
            }
            if let Some(&idx) = pending_idx.get(&key) {
                let p = &mut pending_wakes[idx];
                p.wake_seq = p.wake_seq.max(ev.seq);
                p.at_ms = p.at_ms.max(ev.created_at);
                p.queued_at_ms = p.queued_at_ms.min(ev.created_at);
                p.human |= item.human;
                p.urgent |= item.urgent;
            } else {
                pending_idx.insert(key, pending_wakes.len());
                pending_wakes.push(PendingWake {
                    target: target.to_string(), node_id: item.node_id, thread_hint: item.thread_id,
                    wake_seq: ev.seq, source_seq: item.source_seq, at_ms: ev.created_at,
                    queued_at_ms: ev.created_at, human: item.human, urgent: item.urgent,
                });
            }
        }
    }

    let mut raw_seeds: Vec<(String, u64, i64, String, Vec<DeliveredWake>)> = Vec::new();
    let normalize_seed = |mut w: DeliveredWake, q_ms: i64| {
        w.human = Some(true);
        if w.queued_at_ms.is_none() && q_ms > 0 { w.queued_at_ms = Some(q_ms); }
        w
    };
    for node in wake_nodes.into_iter().filter(|n| !n.deleted) {
        let Ok(st) = serde_json::from_value::<DeliveredWakeState>(node.body) else { continue };
        let target = st.target.trim().to_string();
        let Some(meta) = targets_by_id.get(&target) else { continue };
        let mut seed_wakes = Vec::new();
        for w in st.wakes {
            let at_ms = effective_wake_at_ms(w.at_ms, node.updated_at, now_ms);
            let queued_at_ms = w.effective_queued_at_ms(at_ms);
            let human = w.is_human();
            let key = (target.clone(), w.node_id.clone(), w.source_seq);
            if let Some(&ev_consumed) = seen_event_wakes.get(&key) {
                if !ev_consumed {
                    if let Some(&idx) = pending_idx.get(&key) {
                        let p = &mut pending_wakes[idx];
                        if queued_at_ms > 0 { p.queued_at_ms = p.queued_at_ms.min(queued_at_ms); }
                        p.human |= human;
                        p.urgent |= w.urgent;
                    }
                    if human { seed_wakes.push(normalize_seed(w, queued_at_ms)); }
                }
                continue;
            }
            if is_wake_consumed(0, w.source_seq, at_ms, meta, (0, 0)) {
                continue;
            }
            let fresh = opts.pending_wake_ttl_ms > 0 && is_wake_fresh(at_ms, now_ms, opts.pending_wake_ttl_ms);
            if !human && !fresh {
                continue;
            }
            if human { seed_wakes.push(normalize_seed(w.clone(), queued_at_ms)); }
            pending_idx.insert(key, pending_wakes.len());
            pending_wakes.push(PendingWake {
                target: target.clone(), node_id: w.node_id, thread_hint: w.thread_id, wake_seq: 0,
                source_seq: w.source_seq, at_ms, queued_at_ms, human, urgent: w.urgent,
            });
        }
        if !seed_wakes.is_empty() {
            raw_seeds.push((node.id, node.version, node.updated_at, target, seed_wakes));
        }
    }

    let mut wake_seeds = Vec::with_capacity(pending_wakes.len() * 2 + raw_seeds.len());
    let mut add_seed = |nid: &String, th: Option<&String>| {
        wake_seeds.push(nid.clone());
        if let Some(t) = th {
            wake_seeds.push(t.clone());
        }
    };
    for pw in &pending_wakes {
        add_seed(&pw.node_id, pw.thread_hint.as_ref());
    }
    for (_, _, _, _, wakes) in &raw_seeds {
        for w in wakes {
            add_seed(&w.node_id, w.thread_id.as_ref());
        }
    }
    if !wake_seeds.is_empty() {
        walk_cache.prefetch_frontier(store, &wake_seeds, &target_cache);
    }

    let mut waiting_by_agent: HashMap<String, Vec<QueuedHumanWake>> = HashMap::new();
    for pw in pending_wakes {
        let node_target =
            resolve_message_target_with(store, &pw.node_id, &mut target_cache, &mut walk_cache);
        let thread_target = pw
            .thread_hint
            .as_deref()
            .and_then(|t| resolve_message_target_with(store, t, &mut target_cache, &mut walk_cache));
        let Some(root_id) = thread_target
            .as_ref()
            .or(node_target.as_ref())
            .map(|t| t.root_id.clone())
        else {
            continue;
        };
        if is_wake_handled_by_finished_fork(
            finished_forks_by_trunk.get(&pw.target),
            &pw.node_id,
            &root_id,
            pw.wake_seq,
            pw.source_seq,
            pw.at_ms,
        ) {
            continue;
        }
        let Some(meta) = targets_by_id.get(&pw.target) else { continue };
        let fresh = opts.pending_wake_ttl_ms > 0
            && is_wake_fresh(pw.at_ms, now_ms, opts.pending_wake_ttl_ms);
        let err = last_err.get(&pw.target).copied().unwrap_or((0, 0));
        let err_cleared = is_wake_consumed(pw.wake_seq, pw.source_seq, pw.at_ms, meta, err);
        let busy_other_thread = meta.busy && !meta.active_roots.contains(&root_id);
        if meta.live_or_wakeable && fresh && !err_cleared && !busy_other_thread {
            let entry = LiveAgentEntry {
                handle: meta.handle.clone(),
                phase: ActivityPhase::Looking,
                started_ms: pw.at_ms,
            };
            if in_thread_scope(&root_id) {
                upsert_entry(&mut by_thread, root_id, entry.clone());
            }
            if let Some(msg_id) = node_target.map(|t| t.message_id).or_else(|| {
                walk_cache
                    .node_get(store, &pw.node_id)
                    .is_some()
                    .then(|| thread_target.map(|t| t.message_id))
                    .flatten()
            }) {
                if in_msg_scope(&msg_id) {
                    upsert_entry(&mut by_message, msg_id, entry);
                }
            }
        } else if pw.human {
            if !walk_cache.node_get(store, &pw.node_id).is_some_and(|n| is_feed_post_node(&n)) {
                continue;
            }
            let msg_id = node_target.map(|t| t.message_id).unwrap_or_else(|| pw.node_id.clone());
            let claimed = meta.active_msgs.contains(&msg_id)
                || (meta.active_msgs.is_empty() && meta.active_roots.contains(&root_id));
            if !claimed {
                waiting_by_agent.entry(pw.target).or_default().push(QueuedHumanWake {
                    root_id,
                    msg_id,
                    node_id: pw.node_id,
                    source_seq: pw.source_seq,
                    queued_at_ms: pw.queued_at_ms,
                    urgent: pw.urgent,
                });
            }
        }
    }

    let by_thread_final = finalize_buckets(by_thread);
    let by_message_final = finalize_buckets(by_message);
    let (mut waiting_by_thread, mut waiting_by_message) = (BTreeMap::new(), BTreeMap::new());
    for (target, mut list) in waiting_by_agent {
        let Some(meta) = targets_by_id.get(&target) else { continue };
        list.sort_by(|a, b| {
            b.urgent
                .cmp(&a.urgent)
                .then_with(|| a.source_seq.cmp(&b.source_seq))
                .then_with(|| a.queued_at_ms.cmp(&b.queued_at_ms))
                .then_with(|| a.node_id.cmp(&b.node_id))
        });
        let (mut slot_by_root, mut next_slot) = (HashMap::<String, (usize, i64)>::new(), 0usize);
        for q in list {
            let (ahead, thread_since) = *slot_by_root.entry(q.root_id.clone()).or_insert_with(|| {
                let s = next_slot;
                next_slot += 1;
                (s, q.queued_at_ms)
            });
            if in_thread_scope(&q.root_id) && !by_thread_final.contains_key(&q.root_id) {
                upsert_waiting(&mut waiting_by_thread, q.root_id, ThreadWaiting {
                    agent: meta.handle.clone(), ahead, offline: meta.offline, since_ms: thread_since,
                });
            }
            if in_msg_scope(&q.msg_id) && !by_message_final.contains_key(&q.msg_id) {
                upsert_waiting(&mut waiting_by_message, q.msg_id, ThreadWaiting {
                    agent: meta.handle.clone(), ahead, offline: meta.offline, since_ms: q.queued_at_ms,
                });
            }
        }
    }

    let mut queued_wakes: Vec<QueuedWakeSeed> = Vec::new();
    for (id, version, updated_at, target, mut wakes) in raw_seeds {
        wakes.retain(|w| {
            if !walk_cache.node_get(store, &w.node_id).is_some_and(|n| is_feed_post_node(&n)) {
                return false;
            }
            let root_id = w
                .thread_id
                .as_deref()
                .and_then(|t| resolve_message_target_with(store, t, &mut target_cache, &mut walk_cache))
                .or_else(|| resolve_message_target_with(store, &w.node_id, &mut target_cache, &mut walk_cache))
                .map(|t| t.root_id)
                .unwrap_or_else(|| w.node_id.clone());
            let at_ms = effective_wake_at_ms(w.at_ms, updated_at, now_ms);
            !is_wake_handled_by_finished_fork(
                finished_forks_by_trunk.get(&target),
                &w.node_id,
                &root_id,
                0,
                w.source_seq,
                at_ms,
            )
        });
        if !wakes.is_empty() {
            queued_wakes.push(QueuedWakeSeed {
                id,
                version,
                updated_at,
                body: DeliveredWakeState { target, wakes },
            });
        }
    }
    queued_wakes.sort_by(|a, b| a.id.cmp(&b.id));

    Ok(ActivitySnapshot {
        by_thread: by_thread_final,
        by_message: by_message_final,
        waiting_by_thread,
        waiting_by_message,
        queued_wakes,
    })
}
