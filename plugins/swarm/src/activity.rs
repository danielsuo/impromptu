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
    strip_agent_prefix, Actor, ActorLifecycle, TAG_ACTOR, TAG_AGENT,
};
use crate::attention_cap::EVENT_WAKE_DELIVER;
use crate::conversation::{is_reply_edge_for_walk, BODY_PARENT_REF_KEYS, BRANCH_TAG, MESSAGE_TAG};
use crate::edges::{is_non_post_node, DEFAULT_STALE_AFTER_SECS, EDGE_KIND_WORKING_ON};
use crate::process::{now_epoch_ms, opt_trimmed};
use crate::store_util::sanitize_state_segment;
use impromptu_store::{
    Caller, CommitOp, Node, Store, StoreRead, StoreReadResult, STORE_PRINCIPAL,
};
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
}

impl ActivityPhase {
    /// Canonical lowercase wire label (`"looking"`, `"thinking"`, `"working"`, or `"reviewing"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Looking => "looking",
            Self::Thinking => "thinking",
            Self::Working => "working",
            Self::Reviewing => "reviewing",
        }
    }

    /// Parses a serialized phase string, returning `None` for unknown values.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "looking" => Some(Self::Looking),
            "thinking" => Some(Self::Thinking),
            "working" => Some(Self::Working),
            "reviewing" => Some(Self::Reviewing),
            _ => None,
        }
    }

    /// Precedence rank when merging multiple signals for the same agent (lower is stronger).
    const fn tie_rank(self) -> u8 {
        match self {
            Self::Working => 0,
            Self::Reviewing => 1,
            Self::Thinking => 2,
            Self::Looking => 3,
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

/// Combined live agent activity snapshot keyed by thread root and by specific message `node_id`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActivitySnapshot {
    /// Channel/feed-level activity rolled up to each originating thread root message ID.
    pub by_thread: BTreeMap<String, ThreadActivity>,
    /// Per-message activity keyed by the specific woken or actively handled message `node_id`
    /// (covering both thread root messages and individual thread replies).
    pub by_message: BTreeMap<String, ThreadActivity>,
}

/// Options controlling [`collect_thread_activity`] staleness windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadActivityOpts {
    /// Heartbeat staleness threshold (seconds) passed to [`eval_actor_liveness`].
    pub stale_after_secs: u64,
    /// Maximum age (ms) of an unconsumed `wake.deliver` before it expires.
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

/// Single delivered-wake entry stored inside [`DeliveredWakeState`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveredWake {
    pub node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub source_seq: u64,
    pub at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Per-agent projection of recently delivered `wake.deliver` signals stored at
/// `state:store:swarm.attention.wake.<seg>` (`tags: ["state", "swarm_wake"]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// Extracts `(node_id, thread_id, source_seq, reason)` entries from a `wake.deliver` payload
/// or its coalesced `items` slice.
fn extract_wake_items(head: &Value, items: &[Value]) -> Vec<(String, Option<String>, u64, Option<String>)> {
    const WAKE_NODE_KEYS: &[&str] = &["message_id", "node_id", "task_id", "thread_id"];
    let mut out = Vec::new();
    let iter: Box<dyn Iterator<Item = &Value>> = if items.is_empty() {
        Box::new(std::iter::once(head))
    } else {
        Box::new(items.iter())
    };
    for item in iter {
        let Some(node_id) = first_node_ref(item, WAKE_NODE_KEYS) else {
            continue;
        };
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
        let reason = opt_trimmed(item.get("reason").and_then(Value::as_str));
        out.push((node_id, thread_id, source_seq, reason));
    }
    if out.is_empty() {
        if let Some(node_id) = first_node_ref(head, WAKE_NODE_KEYS) {
            let thread_id = head
                .get("thread_id")
                .and_then(Value::as_str)
                .and_then(normalize_node_ref)
                .filter(|t| t != &node_id);
            let source_seq = head.get("source_seq").and_then(Value::as_u64).unwrap_or(0);
            let reason = opt_trimmed(head.get("reason").and_then(Value::as_str));
            out.push((node_id, thread_id, source_seq, reason));
        }
    }
    out
}

/// Builds an updated [`CommitOp::PutNode`] for `state:store:swarm.attention.wake.<seg>` when
/// delivering a `wake.deliver` to an `agent:<id>` target with at least one node reference.
pub fn build_delivered_wake_put_op(
    target: &str,
    mut prev: DeliveredWakeState,
    head: &Value,
    items: &[Value],
    now_ms: i64,
) -> Option<CommitOp> {
    let trimmed = target.trim();
    if !trimmed.starts_with("agent:") || strip_agent_prefix(trimmed).is_empty() {
        return None;
    }
    let incoming = extract_wake_items(head, items);
    if incoming.is_empty() {
        return None;
    }
    prev.target = trimmed.to_string();
    prev.wakes.retain(|w| {
        !w.node_id.is_empty()
            && (w.at_ms > now_ms || now_ms.saturating_sub(w.at_ms) <= DEFAULT_PENDING_WAKE_TTL_MS)
    });
    for (node_id, thread_id, source_seq, reason) in incoming {
        if let Some(existing) = prev.wakes.iter_mut().find(|w| w.node_id == node_id) {
            existing.source_seq = existing.source_seq.max(source_seq);
            existing.at_ms = existing.at_ms.max(now_ms);
            if thread_id.is_some() {
                existing.thread_id = thread_id;
            }
            if reason.is_some() {
                existing.reason = reason;
            }
        } else {
            prev.wakes.push(DeliveredWake { node_id, thread_id, source_seq, at_ms: now_ms, reason });
        }
    }
    if prev.wakes.len() > MAX_DELIVERED_WAKES_PER_ACTOR {
        prev.wakes.sort_by(|a, b| a.at_ms.cmp(&b.at_ms).then_with(|| a.source_seq.cmp(&b.source_seq)));
        let drop_n = prev.wakes.len() - MAX_DELIVERED_WAKES_PER_ACTOR;
        prev.wakes.drain(0..drop_n);
    }
    Some(CommitOp::PutNode {
        id: Some(delivered_wake_node_id(trimmed)),
        tags: vec![TAG_STATE.into(), TAG_SWARM_WAKE.into()],
        owner: STORE_PRINCIPAL.into(),
        body: json!(prev),
    })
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
    if actor.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(&role_tag)) {
        return true;
    }
    for slot in [actor.meta.get("role"), actor.spec.get("role")] {
        if slot.and_then(Value::as_str).is_some_and(|r| r.trim().eq_ignore_ascii_case(role)) {
            return true;
        }
    }
    let short = actor.short_id().trim().to_ascii_lowercase();
    short == role || short.strip_prefix(role).is_some_and(|rest| rest.starts_with('-'))
}

fn store_clock_ms(store: &Store) -> i64 {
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

fn bump_payload_seqs(v: &Value, bump: &mut impl FnMut(Option<u64>)) {
    bump(v.get("seq").and_then(Value::as_u64));
    bump(v.get("source_seq").and_then(Value::as_u64));
    bump(v.get("wake_seq").and_then(Value::as_u64));
    if let Some(wp) = v.get("wake_payload") {
        bump(wp.get("seq").and_then(Value::as_u64));
        bump(wp.get("source_seq").and_then(Value::as_u64));
        if let Some(items) = wp.get("items").and_then(Value::as_array) {
            for item in items {
                bump(item.get("seq").and_then(Value::as_u64));
                bump(item.get("source_seq").and_then(Value::as_u64));
            }
        }
    }
    if let Some(items) = v.get("items").and_then(Value::as_array) {
        for item in items {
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
                if out.len() < MAX_DELIVERED_WAKES_PER_ACTOR && !out.iter().any(|cur| cur == &id) {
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
pub fn resolve_thread_root_id(store: &Store, raw_id: &str) -> Option<String> {
    let mut cache = HashMap::new();
    resolve_thread_root_cached(store, raw_id, &mut cache)
}

fn resolve_thread_root_cached(store: &Store, raw_id: &str, cache: &mut TargetCache) -> Option<String> {
    resolve_message_target_cached(store, raw_id, cache).map(|t| t.root_id)
}

fn resolve_message_target_cached(
    store: &Store,
    raw_id: &str,
    cache: &mut TargetCache,
) -> Option<ResolvedMessageTarget> {
    let start = normalize_node_ref(raw_id)?;
    if let Some(hit) = cache.get(&start) {
        return hit.clone();
    }
    let Some(mut cur) = store.node_get(&start).ok().flatten().filter(|n| !n.deleted) else {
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
        let next_from_body = body_parent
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
            });
        let next_id = next_from_body.or_else(|| {
            store.edge_list(Some(&cur.id), None).ok().and_then(|edges| {
                edges
                    .into_iter()
                    .filter(is_reply_edge_for_walk)
                    .find_map(|e| normalize_node_ref(&e.dst))
            })
        });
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
        let Some(parent) = store.node_get(&nid).ok().flatten().filter(|n| !n.deleted) else {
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
    store: &Store,
    actor: &Actor,
    trigger_nodes: &[&str],
    cache: &mut TargetCache,
) -> Option<ResolvedMessageTarget> {
    for nid in trigger_nodes {
        if let Some(target) = resolve_message_target_cached(store, nid, cache) {
            return Some(target);
        }
    }
    if let Some(ref wo) = actor.working_on {
        if let Some(target) = resolve_message_target_cached(store, wo, cache) {
            return Some(target);
        }
    }
    for task_id in ephemeral_for_tasks(actor) {
        if let Some(target) = resolve_message_target_cached(store, &task_id, cache) {
            return Some(target);
        }
    }
    if crate::role_fork::is_fork_actor(actor) {
        for key in [
            crate::role_fork::META_FORK_ORIGIN_NODE,
            crate::role_fork::META_FORK_ORIGIN_THREAD,
        ] {
            if let Some(raw) = actor.meta.get(key).and_then(Value::as_str) {
                if let Some(target) = resolve_message_target_cached(store, raw, cache) {
                    return Some(target);
                }
            }
        }
    }
    if let Some(raw) = actor.meta.get(crate::task_shepherd::META_ORIGIN_THREAD_ID).and_then(Value::as_str)
    {
        if let Some(target) = resolve_message_target_cached(store, raw, cache) {
            return Some(target);
        }
    }
    None
}

fn actor_active_node_refs(actor: &Actor) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        if let Some(id) = normalize_node_ref(raw) {
            if out.len() < MAX_DELIVERED_WAKES_PER_ACTOR && !out.iter().any(|cur| cur == &id) {
                out.push(id);
            }
        }
    };
    if let Some(arr) = actor.meta.get(META_ACTIVE_NODES).and_then(Value::as_array) {
        for item in arr {
            if let Some(raw) = item.as_str() {
                push(raw);
            }
        }
    }
    if let Some(raw) = actor.meta.get(META_ACTIVE_NODE).and_then(Value::as_str) {
        push(raw);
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
    store: &Store,
    anchor: &TurnStartAnchor<'_>,
    cache: &mut TargetCache,
) -> i64 {
    let mut best = anchor.now_ms;
    if let Some(actor) = anchor.existing.filter(|a| a.is_turn_active()) {
        let same_thread = anchor.active_thread.is_some()
            && actor
                .meta
                .get(META_ACTIVE_THREAD)
                .and_then(Value::as_str)
                .and_then(normalize_node_ref)
                .as_deref()
                == anchor.active_thread;
        if same_thread {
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
    let meta = OnlineAgentMeta {
        handle: anchor.principal.to_string(),
        consumed_wake_seq: anchor
            .existing
            .and_then(|a| a.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64))
            .unwrap_or(0),
        fork_consumed_seqs: anchor
            .existing
            .and_then(|a| a.meta.get(META_FORK_CONSUMED_SEQS).and_then(Value::as_array))
            .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
            .unwrap_or_default(),
        last_turn_done_ms: anchor
            .existing
            .and_then(|a| a.meta.get(META_LAST_TURN_DONE_MS).and_then(Value::as_i64))
            .unwrap_or(0),
    };
    let matches_turn = |node_id: &str, thread_hint: Option<&str>, cache: &mut TargetCache| {
        if anchor.active_nodes.iter().any(|n| n == node_id) {
            return true;
        }
        let Some(tid) = anchor.active_thread else {
            return false;
        };
        thread_hint
            .and_then(|t| resolve_thread_root_cached(store, t, cache))
            .or_else(|| resolve_thread_root_cached(store, node_id, cache))
            .as_deref()
            == Some(tid)
    };
    // Prefer authoritative `StoreEvent::created_at` over projected `DeliveredWake::at_ms` so
    // hook wall-clock skew (or injected Store clocks) never backdates an active turn's anchor.
    let mut seen_event_wakes: HashSet<(String, u64)> = HashSet::new();
    let scan_event = |ev: &impromptu_store::StoreEvent,
                      seen: &mut HashSet<(String, u64)>,
                      cache: &mut TargetCache,
                      consider: &mut dyn FnMut(i64)| {
        if ev.kind != EVENT_WAKE_DELIVER || ev.target.trim() != target {
            return;
        }
        let items =
            ev.payload.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        for (node_id, thread_hint, source_seq, _) in extract_wake_items(&ev.payload, items) {
            let after_turn = anchor.wake_seq.is_some_and(|ws| {
                if source_seq > 0 { source_seq > ws } else { ev.seq > ws }
            });
            if after_turn {
                continue;
            }
            seen.insert((node_id.clone(), source_seq));
            if !is_wake_consumed(ev.seq, source_seq, ev.created_at, &meta, (0, 0))
                && matches_turn(&node_id, thread_hint.as_deref(), cache)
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
    if let Ok(Some(node)) = store.node_get(&delivered_wake_node_id(&target)) {
        if !node.deleted {
            if let Ok(st) = serde_json::from_value::<DeliveredWakeState>(node.body) {
                for w in st.wakes {
                    if anchor.wake_seq.is_some_and(|ws| w.source_seq > ws) {
                        continue;
                    }
                    if seen_event_wakes.contains(&(w.node_id.clone(), w.source_seq)) {
                        continue;
                    }
                    let at_ms = effective_wake_at_ms(w.at_ms, node.updated_at, anchor.now_ms);
                    if is_wake_consumed(0, w.source_seq, at_ms, &meta, (0, 0)) {
                        continue;
                    }
                    if matches_turn(&w.node_id, w.thread_id.as_deref(), cache) {
                        fallback_wakes.push((w.node_id, w.source_seq, at_ms));
                    }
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

/// Persists pre-LLM active-turn metadata (`active_turn = true`, `active_phase = "looking"`,
/// resolved `active_thread`, `active_node`, optional coalesced `active_nodes`,
/// `active_turn_started_ms`, `active_since_ms`, `active_wake_seq`) on `agent:<principal>` at
/// `turn.start` / `turn.resumed`.
pub fn record_turn_start(
    store: &Store,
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
    let prev_turn_ms = existing
        .as_ref()
        .and_then(|a| a.meta.get(META_LAST_TURN_MS).and_then(Value::as_i64))
        .unwrap_or(0);
    let last_turn_ms = now_ms.max(prev_turn_ms);

    let (mut raw_triggers, thread_hint) = extract_explicit_trigger_refs(payload);
    if raw_triggers.is_empty() {
        if let Some(origin_node) = existing
            .as_ref()
            .filter(|a| crate::role_fork::is_fork_actor(a))
            .and_then(|a| {
                a.meta
                    .get(crate::role_fork::META_FORK_ORIGIN_NODE)
                    .and_then(Value::as_str)
                    .and_then(normalize_node_ref)
            })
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
                    .then(|| {
                        actor
                            .meta
                            .get(crate::role_fork::META_FORK_ORIGIN_THREAD)
                            .and_then(Value::as_str)
                            .and_then(normalize_node_ref)
                    })
                    .flatten()
            }),
        None => trigger_refs
            .iter()
            .find_map(|nid| resolve_thread_root_cached(store, nid, &mut cache)),
    };
    let wake_seq = match (
        explicit_wake_seq.filter(|&s| s > 0),
        extract_store_trigger_seq(payload),
    ) {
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
    let active_nodes_val = (active_nodes.len() > 1).then(|| json!(active_nodes));

    let patch = [
        (META_ACTIVE_TURN.into(), Some(json!(true))),
        (META_ACTIVE_PHASE.into(), Some(json!(ActivityPhase::Looking))),
        (META_ACTIVE_TOOL.into(), None),
        (META_ACTIVE_THREAD.into(), active_thread.map(|t| json!(t))),
        (META_ACTIVE_NODE.into(), active_node.map(|n| json!(n))),
        (META_ACTIVE_NODES.into(), active_nodes_val),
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

fn backfill_active_thread_patch(
    store: &Store,
    actor: &Actor,
    patch: &mut Vec<(String, Option<Value>)>,
) {
    let has_thread = actor
        .meta
        .get(META_ACTIVE_THREAD)
        .and_then(Value::as_str)
        .and_then(normalize_node_ref)
        .is_some();
    if !has_thread {
        let active_nodes = actor_active_node_refs(actor);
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
pub fn promote_turn_thinking(store: &Store, principal: &str) -> Result<Option<Actor>, String> {
    let clean = strip_agent_prefix(principal);
    if clean.is_empty() {
        return Ok(None);
    }
    let Some(actor) = actor_get(store, clean)? else {
        return Ok(None);
    };
    if !actor.is_turn_active() {
        return Ok(None);
    }
    let cur_phase =
        actor.meta.get(META_ACTIVE_PHASE).and_then(Value::as_str).and_then(ActivityPhase::parse);
    let mut patch = Vec::new();
    if matches!(cur_phase, None | Some(ActivityPhase::Looking)) {
        patch.push((META_ACTIVE_PHASE.into(), Some(json!(ActivityPhase::Thinking))));
    }
    backfill_active_thread_patch(store, &actor, &mut patch);
    if patch.is_empty() {
        return Ok(Some(actor));
    }
    actor_patch_meta(store, &Caller::new(clean), clean, patch, None)
}

/// Promotes an active turn's `meta.active_phase` from [`ActivityPhase::Looking`] /
/// [`ActivityPhase::Thinking`] to [`ActivityPhase::Reviewing`] (for reviewers) or
/// [`ActivityPhase::Working`] (all other agents).
pub fn promote_turn_activity(store: &Store, principal: &str) -> Result<Option<Actor>, String> {
    record_turn_tool_call(store, principal, None)
}

/// Promotes an active turn to [`ActivityPhase::Reviewing`] / [`ActivityPhase::Working`] and
/// optionally records the bounded `meta.active_tool` name for reconnect/refresh visibility.
pub fn record_turn_tool_call(
    store: &Store,
    principal: &str,
    tool_name: Option<&str>,
) -> Result<Option<Actor>, String> {
    let clean = strip_agent_prefix(principal);
    if clean.is_empty() {
        return Ok(None);
    }
    let Some(actor) = actor_get(store, clean)? else {
        return Ok(None);
    };
    if !actor.is_turn_active() {
        return Ok(None);
    }
    let target_phase =
        if is_reviewer_actor(&actor) { ActivityPhase::Reviewing } else { ActivityPhase::Working };
    let cur_phase =
        actor.meta.get(META_ACTIVE_PHASE).and_then(Value::as_str).and_then(ActivityPhase::parse);
    let mut patch = Vec::new();
    if cur_phase != Some(target_phase) {
        patch.push((META_ACTIVE_PHASE.into(), Some(json!(target_phase))));
    }
    if let Some(tool) = tool_name.and_then(sanitize_active_tool_name) {
        if actor.meta.get(META_ACTIVE_TOOL).and_then(Value::as_str) != Some(tool.as_str()) {
            patch.push((META_ACTIVE_TOOL.into(), Some(json!(tool))));
        }
    }
    backfill_active_thread_patch(store, &actor, &mut patch);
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

fn merge_fork_consumed_seqs(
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
        let drop_n = seqs.len() - MAX_FORK_CONSUMED_SEQS;
        seqs.drain(0..drop_n);
    }
    (seqs != orig).then_some(seqs)
}

/// Monotonically advances `actor.meta.consumed_wake_seq` to at least `floor_seq` when the
/// contiguous watcher cursor advances outside a trunk turn (e.g. via `ack_seq`), pruning
/// `fork_consumed_seqs` entries `<= floor_seq` if the list exceeds `MAX_FORK_CONSUMED_SEQS`.
pub(crate) fn advance_consumed_wake_seq(
    store: &Store,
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
    if let Some(pruned) = merge_fork_consumed_seqs(Some(&actor), next, std::iter::empty()) {
        patch.push((META_FORK_CONSUMED_SEQS.into(), Some(json!(pruned))));
    }
    if patch.is_empty() {
        return Ok(Some(actor));
    }
    actor_patch_meta(store, &Caller::new(clean), clean, patch, None)
}

/// Records the `wake.seq` and `source_seq` values handled by a completed prefix fork on its trunk
/// actor's `meta.fork_consumed_seqs` so the trunk's projected `swarm_wake` clears immediately
/// without advancing `consumed_wake_seq` past unrelated earlier wakes.
pub fn record_fork_consumed_wake(
    store: &Store,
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
    let Some(seqs) = merge_fork_consumed_seqs(Some(&actor), floor, extra) else {
        return Ok(Some(actor));
    };
    actor_patch_meta(
        store,
        &Caller::new(clean),
        clean,
        [(META_FORK_CONSUMED_SEQS.into(), Some(json!(seqs)))],
        None,
    )
}

/// Clears all ephemeral active-turn metadata on `agent:<principal>` and monotonically advances
/// `meta.consumed_wake_seq` and `meta.last_turn_done_ms` so consumed `wake.deliver` signals
/// disappear immediately on silent completion, error, or abort.
pub fn record_turn_end(
    store: &Store,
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
    store: &Store,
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
    let prev_turn_ms = existing
        .as_ref()
        .and_then(|a| a.meta.get(META_LAST_TURN_MS).and_then(Value::as_i64))
        .unwrap_or(0);
    let prev_done_ms = existing
        .as_ref()
        .and_then(|a| a.meta.get(META_LAST_TURN_DONE_MS).and_then(Value::as_i64))
        .unwrap_or(0);
    let prev_consumed = existing
        .as_ref()
        .and_then(|a| a.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64))
        .unwrap_or(0);
    let prev_active_seq = existing
        .as_ref()
        .and_then(|a| a.meta.get(META_ACTIVE_WAKE_SEQ).and_then(Value::as_u64))
        .unwrap_or(0);
    let raw_candidate = prev_active_seq.max(consumed_seq_hint.unwrap_or(0));
    let bounded_candidate = max_contiguous_seq.map_or(raw_candidate, |cap| raw_candidate.min(cap));
    let next_consumed = prev_consumed.max(bounded_candidate);

    let mut patch = clear_active_turn_patch();
    patch.push((META_LAST_TURN_MS.into(), Some(json!(now_ms.max(prev_turn_ms)))));
    patch.push((META_LAST_TURN_DONE_MS.into(), Some(json!(now_ms.max(prev_done_ms)))));
    if next_consumed > 0 {
        patch.push((META_CONSUMED_WAKE_SEQ.into(), Some(json!(next_consumed))));
    }
    if let Some(next_fork_seqs) = merge_fork_consumed_seqs(
        existing.as_ref(),
        next_consumed,
        out_of_order_seqs.iter().copied(),
    ) {
        patch.push((META_FORK_CONSUMED_SEQS.into(), Some(json!(next_fork_seqs))));
    }
    actor_patch_meta(store, &Caller::new(clean), clean, patch, None)
}

/// Clears live active-turn metadata after a turn is interrupted by graceful shutdown or
/// `force_stop` **without** advancing `meta.consumed_wake_seq` or `meta.last_turn_done_ms`, since
/// the uncommitted wake remains eligible for replay on restart.
pub fn clear_interrupted_turn(store: &Store, principal: &str) -> Result<Option<Actor>, String> {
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

struct OnlineAgentMeta {
    handle: String,
    consumed_wake_seq: u64,
    fork_consumed_seqs: HashSet<u64>,
    last_turn_done_ms: i64,
}

struct FinishedForkWake {
    origin_node: Option<String>,
    origin_thread: Option<String>,
    consumed_seq: u64,
    done_ms: i64,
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
    meta: &OnlineAgentMeta,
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
    store: &Store,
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
    store: &Store,
    now_ms: i64,
    opts: ThreadActivityOpts,
) -> Result<ActivitySnapshot, String> {
    let mut init_reads = vec![
        StoreRead::Nodes {
            owner: None,
            tags: vec![TAG_ACTOR.into(), TAG_AGENT.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: None,
        },
        StoreRead::Edges {
            src: None,
            dst: None,
            kind: Some(EDGE_KIND_WORKING_ON.into()),
        },
    ];
    if opts.pending_wake_ttl_ms > 0 {
        init_reads.push(StoreRead::Nodes {
            owner: None,
            tags: vec![TAG_SWARM_WAKE.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: None,
        });
    }
    let snap = store.read_snapshot(init_reads)?;
    let head_seq = snap.seq;
    let mut snap_iter = snap.results.into_iter();
    let actor_nodes = match snap_iter.next() {
        Some(StoreReadResult::Nodes(rows)) => rows,
        other => return Err(format!("unexpected actor Nodes result: {other:?}")),
    };
    if actor_nodes.is_empty() {
        return Ok(ActivitySnapshot::default());
    }
    let wo_edges = match snap_iter.next() {
        Some(StoreReadResult::Edges(rows)) => rows,
        other => return Err(format!("unexpected working_on Edges result: {other:?}")),
    };
    let wake_nodes = if opts.pending_wake_ttl_ms > 0 {
        match snap_iter.next() {
            Some(StoreReadResult::Nodes(rows)) => rows,
            other => return Err(format!("unexpected swarm_wake Nodes result: {other:?}")),
        }
    } else {
        Vec::new()
    };
    let mut wo_best: BTreeMap<String, (i64, String)> = BTreeMap::new();
    for e in wo_edges {
        let Some(target) = e.dst.strip_prefix("node:") else { continue };
        if wo_best.get(&e.src).is_none_or(|(ts, _)| e.created_at >= *ts) {
            wo_best.insert(e.src, (e.created_at, target.to_string()));
        }
    }
    let actors: Vec<Actor> = actor_nodes
        .into_iter()
        .filter(|n| !n.deleted)
        .map(|n| {
            let wo = wo_best.get(&n.id).map(|(_, v)| v.clone());
            Actor::from_node(&n, wo)
        })
        .collect();
    if actors.is_empty() {
        return Ok(ActivitySnapshot::default());
    }

    let mut online_by_id: HashMap<String, OnlineAgentMeta> = HashMap::new();
    let mut finished_forks_by_trunk: HashMap<String, Vec<FinishedForkWake>> = HashMap::new();
    let mut by_thread: BTreeMap<String, HashMap<String, LiveAgentEntry>> = BTreeMap::new();
    let mut by_message: BTreeMap<String, HashMap<String, LiveAgentEntry>> = BTreeMap::new();
    let mut target_cache: TargetCache = HashMap::new();

    for actor in &actors {
        let fork_parent = crate::role_fork::fork_parent_of_actor(actor)
            .map(|p| strip_agent_prefix(&p).trim().to_string())
            .filter(|p| !p.is_empty());
        let consumed_wake_seq =
            actor.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0);
        let last_turn_done_ms =
            actor.meta.get(META_LAST_TURN_DONE_MS).and_then(Value::as_i64).unwrap_or(0);
        if let Some(ref trunk) = fork_parent {
            if !actor.is_turn_active() {
                let status = actor
                    .meta
                    .get(crate::role_fork::META_LAST_TURN_STATUS)
                    .and_then(Value::as_str)
                    .map(str::trim);
                let errored = status
                    .is_some_and(|s| matches!(s, "error" | "denied" | "preempted" | "aborted"));
                let completed = last_turn_done_ms > 0 || status == Some("completed");
                let done_ms = last_turn_done_ms.max(
                    actor
                        .meta
                        .get(crate::actors::META_RETIRED_AT_MS)
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                );
                if !errored && completed && (consumed_wake_seq > 0 || done_ms > 0) {
                    finished_forks_by_trunk
                        .entry(format!("agent:{trunk}"))
                        .or_default()
                        .push(FinishedForkWake {
                            origin_node: actor
                                .meta
                                .get(crate::role_fork::META_FORK_ORIGIN_NODE)
                                .and_then(Value::as_str)
                                .and_then(normalize_node_ref),
                            origin_thread: actor
                                .meta
                                .get(crate::role_fork::META_FORK_ORIGIN_THREAD)
                                .and_then(Value::as_str)
                                .and_then(normalize_node_ref),
                            consumed_seq: consumed_wake_seq,
                            done_ms,
                        });
                }
            }
        }
        let (online, _stale, _age) = eval_actor_liveness(actor, opts.stale_after_secs, now_ms);
        let paged_out_wakeable = !online && is_paged_out_wakeable_actor(actor);
        if !paged_out_wakeable
            && (!online
                || classify_actor_lifecycle(actor, opts.stale_after_secs, now_ms)
                    == ActorLifecycle::EphemeralRetired)
        {
            continue;
        }
        let raw_handle = strip_agent_prefix(actor.short_id()).trim().to_string();
        if raw_handle.is_empty() {
            continue;
        }
        // Fold ephemeral prefix-fork display handles (`lead-f-<hex>`) onto their owning trunk so
        // the trunk's pending wake and the fork's live turn merge into one `@lead working…` badge.
        let handle = fork_parent.unwrap_or(raw_handle);
        let fork_consumed_seqs: HashSet<u64> = actor
            .meta
            .get(META_FORK_CONSUMED_SEQS)
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_u64).filter(|&s| s > 0).collect())
            .unwrap_or_default();

        if online && actor.is_turn_active() {
            let active_refs = actor_active_node_refs(actor);
            let mut targets: Vec<ResolvedMessageTarget> = active_refs
                .iter()
                .filter_map(|nid| resolve_message_target_cached(store, nid, &mut target_cache))
                .collect();
            let explicit_thread = actor
                .meta
                .get(META_ACTIVE_THREAD)
                .and_then(Value::as_str)
                .and_then(|t| resolve_message_target_cached(store, t, &mut target_cache));
            let had_specific_refs = !active_refs.is_empty();
            let fallback = if targets.is_empty() {
                explicit_thread
                    .clone()
                    .or_else(|| resolve_actor_target_from_refs(store, actor, &[], &mut target_cache))
            } else {
                None
            };
            if !targets.is_empty() || fallback.is_some() {
                let phase = actor
                    .meta
                    .get(META_ACTIVE_PHASE)
                    .and_then(Value::as_str)
                    .and_then(ActivityPhase::parse)
                    .unwrap_or_else(|| {
                        let has_tool = actor
                            .meta
                            .get(META_ACTIVE_TOOL)
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty());
                        if has_tool {
                            if is_reviewer_actor(actor) {
                                ActivityPhase::Reviewing
                            } else {
                                ActivityPhase::Working
                            }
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
                let started_ms = actor
                    .meta
                    .get(META_ACTIVE_SINCE_MS)
                    .and_then(Value::as_i64)
                    .filter(|&ts| ts > 0)
                    .map_or(turn_started_ms, |since| {
                        if turn_started_ms > 0 { since.min(turn_started_ms) } else { since }
                    });
                let entry = LiveAgentEntry { handle: handle.clone(), phase, started_ms };
                if let Some(fb) = fallback {
                    upsert_entry(&mut by_thread, fb.root_id, entry.clone());
                    let all_missing = had_specific_refs
                        && active_refs.iter().all(|nid| {
                            store.node_get(nid).ok().flatten().is_none_or(|n| n.deleted)
                        });
                    if !all_missing {
                        upsert_entry(&mut by_message, fb.message_id, entry);
                    }
                } else {
                    if let Some(et) = explicit_thread {
                        if !targets.iter().any(|t| t.root_id == et.root_id) {
                            upsert_entry(&mut by_thread, et.root_id, entry.clone());
                        }
                    }
                    for t in targets.drain(..) {
                        upsert_entry(&mut by_thread, t.root_id, entry.clone());
                        upsert_entry(&mut by_message, t.message_id, entry.clone());
                    }
                }
            }
        }

        online_by_id.insert(
            actor.id.clone(),
            OnlineAgentMeta { handle, consumed_wake_seq, fork_consumed_seqs, last_turn_done_ms },
        );
    }

    if online_by_id.is_empty() {
        return Ok(ActivitySnapshot::default());
    }

    // Scan trailing StoreEvents for `worker.error` clears and direct/unprojected `wake.deliver`s.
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

    if opts.pending_wake_ttl_ms > 0 {
        let mut record_wake = |target: &str,
                               handle: &str,
                               node_id: &str,
                               thread_hint: Option<&str>,
                               wake_seq: u64,
                               source_seq: u64,
                               at_ms: i64| {
            let node_target = resolve_message_target_cached(store, node_id, &mut target_cache);
            let thread_target =
                thread_hint.and_then(|t| resolve_message_target_cached(store, t, &mut target_cache));
            let Some(root_id) = thread_target
                .as_ref()
                .map(|t| t.root_id.clone())
                .or_else(|| node_target.as_ref().map(|t| t.root_id.clone()))
            else {
                return;
            };
            if is_wake_handled_by_finished_fork(
                finished_forks_by_trunk.get(target),
                node_id,
                &root_id,
                wake_seq,
                source_seq,
                at_ms,
            ) {
                return;
            }
            let entry = LiveAgentEntry {
                handle: handle.to_string(),
                phase: ActivityPhase::Looking,
                started_ms: at_ms,
            };
            upsert_entry(&mut by_thread, root_id, entry.clone());
            if let Some(msg_id) = node_target.map(|t| t.message_id).or_else(|| {
                let exists = store.node_get(node_id).ok().flatten().is_some_and(|n| !n.deleted);
                exists.then(|| thread_target.map(|t| t.message_id)).flatten()
            }) {
                upsert_entry(&mut by_message, msg_id, entry);
            }
        };

        // 1. Recent `wake.deliver` StoreEvents (authoritative `ev.seq` and `ev.created_at`).
        let mut seen_event_wakes: HashSet<(String, String, u64)> = HashSet::new();
        for ev in &recent_events {
            if ev.kind != EVENT_WAKE_DELIVER {
                continue;
            }
            let target = ev.target.trim();
            let Some(meta) = online_by_id.get(target) else {
                continue;
            };
            let fresh = is_wake_fresh(ev.created_at, now_ms, opts.pending_wake_ttl_ms);
            let err = last_err.get(target).copied().unwrap_or((0, 0));
            let items = ev.payload.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            for (node_id, thread_hint, source_seq, _reason) in extract_wake_items(&ev.payload, items) {
                seen_event_wakes.insert((target.to_string(), node_id.clone(), source_seq));
                if !fresh || is_wake_consumed(ev.seq, source_seq, ev.created_at, meta, err) {
                    continue;
                }
                record_wake(
                    target,
                    &meta.handle,
                    &node_id,
                    thread_hint.as_deref(),
                    ev.seq,
                    source_seq,
                    ev.created_at,
                );
            }
        }

        // 2. Projected `swarm_wake` state nodes (covers wakes past the 256-event tail window).
        for node in wake_nodes {
            if node.deleted {
                continue;
            }
            let Ok(st) = serde_json::from_value::<DeliveredWakeState>(node.body) else {
                continue;
            };
            let target = st.target.trim();
            let Some(meta) = online_by_id.get(target) else {
                continue;
            };
            let err = last_err.get(target).copied().unwrap_or((0, 0));
            for w in st.wakes {
                if seen_event_wakes.contains(&(target.to_string(), w.node_id.clone(), w.source_seq)) {
                    continue;
                }
                let at_ms = effective_wake_at_ms(w.at_ms, node.updated_at, now_ms);
                if !is_wake_fresh(at_ms, now_ms, opts.pending_wake_ttl_ms) {
                    continue;
                }
                if is_wake_consumed(0, w.source_seq, at_ms, meta, err) {
                    continue;
                }
                record_wake(
                    target,
                    &meta.handle,
                    &w.node_id,
                    w.thread_id.as_deref(),
                    0,
                    w.source_seq,
                    at_ms,
                );
            }
        }
    }

    Ok(ActivitySnapshot {
        by_thread: finalize_buckets(by_thread),
        by_message: finalize_buckets(by_message),
    })
}
