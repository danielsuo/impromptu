//! Task-level `waiting:human:*` propagation, durable ownership ledger (`swarm.waiting.aod.*`),
//! and verified `tool_access.resolved` wake extraction.
//!
//! Keeps `impromptu_swarm` decoupled from `impromptu_services` (zero runtime crate edge) while
//! preserving `packages/swarm` as the sole owner of `waiting:*`, `attention:*`, and [`AwaitsEdge`].

use crate::actor_bridge::watchdog::ephemeral_for_tasks;
use crate::actors::Actor;
use crate::edges::{EDGE_KIND_ASSIGNED_TO, EDGE_KIND_WORKING_ON};
use crate::role_pool::truncate_utf8_bytes;
use crate::store_util::{
    parse_after_event, read_edges, read_node, read_state_typed, sanitize_state_segment,
    status_tags, statuses_of,
};
use crate::waiting::{
    collect_waiting_tags, extract_decision_handles, extract_handles, is_human_wait_tag,
    is_inactive_work_node, is_open_decision_event, is_pending_inbox_node, is_waiting_tag,
    node_should_clear_waits, node_supports_awaits_edge, node_wait_requester, non_empty_str,
    parse_waiting_tags, plan_attention_tag_ops, reconcile_waiting_after_commit_with_meta,
    strip_node_handle,
    wait_tag_to_actor_handle, waiting_human_tags_for_handles, AttentionReason, AwaitsEdge,
    SetWaitingOnReq, WaitEventCtx, WaitTagDelta, EDGE_KIND_AWAITS, EVENT_WAIT_OPENED,
    MAX_WAIT_REASON_LEN, WAIT_REASON_CLOSED,
};
use crate::wake_router_mode::{is_safe_query_value, strip_prefix_ci};
use impromptu_core::{Event, Output, StateFn};
use impromptu_core::state::{
    canonical_agent_principal, is_human_principal, is_store_principal, CommitOp, Node, NodeTagEntry,
    Precondition, StoreEvent, STORE_PRINCIPAL,
};
use impromptu_core::state::{format_state_node_id, StoreAfterCommit, StoreBackend, StoreBackendExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const EVENT_TOOL_ACCESS_REQUESTED: &str = "tool_access.requested";
pub(crate) const EVENT_TOOL_ACCESS_RESOLVED: &str = "tool_access.resolved";
pub(crate) const EVENT_DECISION_ANSWERED: &str = "decision.answered";
/// Non-waking Store trace event emitted by `set_waiting_on` when a caller explicitly claims a
/// `waiting:human:*` tag currently owned by a propagated `tool_access_request` wait, allowing the
/// Store-scoped hook to flip `owned = false` on `state:store:swarm.waiting.aod.task.*` over RPC.
pub(crate) const EVENT_TRACE_WAIT_CLAIMED: &str = "trace.wait_claimed";
pub(crate) const INBOX_KIND_TOOL_ACCESS_REQUEST: &str = "tool_access_request";
const INBOX_KIND_DECISION_REQUEST: &str = "decision_request";
pub(crate) const STATE_WAITING_AOD_GLOB: &str = "swarm.waiting.aod.*";
pub(crate) const AWAITING_TOOL_ACCESS_SUMMARY: &str =
    "paused awaiting pending tool_access_request approval";

const STATE_WAITING_AOD_TASK_PREFIX: &str = "swarm.waiting.aod.task.";
const STATE_WAITING_AOD_INBOX_PREFIX: &str = "swarm.waiting.aod.inbox.";
const TAG_INBOX: &str = "inbox";
const TAG_TASK: &str = "task";
const TAG_GOAL: &str = "goal";
const TAG_KNOWLEDGE: &str = "knowledge";
const TAG_STATE: &str = "state";
const ACTION_NET: &str = "net";
const NET_SCOPE_PREFIX: &str = "net:";
const STATUS_APPROVED: &str = "approved";
const STATUS_DENIED: &str = "denied";
const STATUS_REJECTED: &str = "rejected";
const STATUS_CANCELLED: &str = "cancelled";
const STATUS_CANCELED: &str = "canceled";
const STATUS_EXPIRED: &str = "expired";
const DECISION_ALLOW_ONCE: &str = "allow_once";
const DECISION_ALLOW_SESSION: &str = "allow_session";
const DECISION_AMEND: &str = "amend";
const DECISION_DENY: &str = "deny";
const MAX_WAKE_FIELD_CHARS: usize = 256;

/// Single-sentence OSS-pure worker prompt rule for sandboxed outbound network escalation.
pub(crate) const NETWORK_ESCALATION_GUIDANCE: &str = "If a command fails with \
    [safe_shell:network_blocked] or blocked outbound network access, call \
    request_tool_access(tool=\"run_shell_command\", action=\"net\", target=\"<domain>\", \
    command=\"...\", reason=\"...\") immediately (on pending_human_approval, continue offline work \
    or call wait(kinds=[\"tool_access.resolved\"], targets=[\"node:<inbox_node_id>\"], \
    since_seq=...) instead of exiting; on denial or mandatory isolation, adapt or report the \
    blocker without looping or bypassing the sandbox).";

/// Per-tag ownership entry stored under `swarm.waiting.aod.task.<task_id>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AodTagOwnership {
    pub(crate) owned: bool,
    #[serde(default)]
    pub(crate) inbox_ids: BTreeSet<String>,
}

/// Map of canonical `waiting:human:<id>` tag -> [`AodTagOwnership`] for one task.
pub(crate) type AodTaskLedger = BTreeMap<String, AodTagOwnership>;

/// Reverse index entry stored under `swarm.waiting.aod.inbox.<inbox_id>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AodInboxLink {
    pub(crate) task_id: String,
    #[serde(default)]
    pub(crate) tags: BTreeSet<String>,
}

/// Verified human `tool_access.resolved` wake details extracted for `WakeRouter`.
#[derive(Clone, Debug)]
pub(crate) struct ToolAccessResolvedWake {
    pub(crate) agent_target: String,
    pub(crate) inbox_id: String,
    pub(crate) actor: String,
    pub(crate) summary: String,
    pub(crate) detail: Value,
    pub(crate) node: Node,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolvedAodStatus {
    Approved,
    Denied,
}

impl ResolvedAodStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => STATUS_APPROVED,
            Self::Denied => STATUS_DENIED,
        }
    }
}

struct VersionedState<T> {
    sid: String,
    version: u64,
    value: Option<T>,
}

fn aod_state_node_id(prefix: &str, raw_id: &str) -> Option<String> {
    let trimmed = raw_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let key = format!("{prefix}{}", sanitize_state_segment(trimmed));
    format_state_node_id(STORE_PRINCIPAL, &key).ok()
}

fn aod_task_state_node_id(task_id: &str) -> Option<String> {
    aod_state_node_id(STATE_WAITING_AOD_TASK_PREFIX, task_id)
}

fn aod_inbox_state_node_id(inbox_id: &str) -> Option<String> {
    aod_state_node_id(STATE_WAITING_AOD_INBOX_PREFIX, inbox_id)
}

async fn read_versioned_state<T: serde::de::DeserializeOwned>(
    sf: &StateFn,
    sid: String,
) -> Result<VersionedState<T>, String> {
    match read_node(sf, &sid).await? {
        Some(node) if !node.deleted => {
            let value = if node.body.is_null() {
                None
            } else {
                Some(
                    serde_json::from_value::<T>(node.body)
                        .map_err(|e| format!("corrupt {sid}: {e}"))?,
                )
            };
            Ok(VersionedState { sid, version: node.version, value })
        }
        _ => Ok(VersionedState { sid, version: 0, value: None }),
    }
}

fn put_state_op(sid: &str, body: Value) -> CommitOp {
    CommitOp::PutNode {
        id: Some(sid.to_string()),
        tags: vec![TAG_STATE.to_string()],
        owner: STORE_PRINCIPAL.to_string(),
        body,
    }
}

fn delete_state_op(sid: &str) -> CommitOp {
    CommitOp::DeleteNode { id: sid.to_string(), actor: STORE_PRINCIPAL.to_string() }
}

/// Returns `true` when `node` is a live `inbox` node of kind `tool_access_request` (matching on
/// tag + `inbox_kind`/`kind` rather than any `inbox_aod_` ID prefix, and excluding domain nodes
/// that merely carry `inbox` as a topic tag).
pub(crate) fn is_tool_access_request_node(node: &Node) -> bool {
    if node.deleted
        || !node.has_tag(TAG_INBOX)
        || node.has_tag(TAG_TASK)
        || node.has_tag(TAG_GOAL)
        || node.has_tag(TAG_KNOWLEDGE)
    {
        return false;
    }
    let inbox_kind = non_empty_str(&node.body, "inbox_kind");
    let legacy_kind = non_empty_str(&node.body, "kind");
    match (inbox_kind, legacy_kind) {
        (Some(ik), Some(lk)) => {
            ik.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST)
                && lk.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST)
        }
        (Some(k), None) | (None, Some(k)) => k.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST),
        (None, None) => false,
    }
}

/// Returns `true` for canonical `inbox` `decision_request` nodes owned by a live agent
/// interaction broker (`blocked_kind == "tool_access_request"` or non-empty `interaction_id`
/// paired with `session_id`), whose resolution unblocks the active turn directly rather than
/// representing a new human Chat post or prose-mention source.
pub(crate) fn is_brokered_inbox_interaction_node(node: &Node) -> bool {
    if node.deleted
        || !node.has_tag(TAG_INBOX)
        || node.has_tag(TAG_TASK)
        || node.has_tag(TAG_GOAL)
        || node.has_tag(TAG_KNOWLEDGE)
    {
        return false;
    }
    if !non_empty_str(&node.body, "inbox_kind")
        .is_some_and(|k| k.eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST))
    {
        return false;
    }
    non_empty_str(&node.body, "blocked_kind")
        .is_some_and(|k| k.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST))
        || (non_empty_str(&node.body, "interaction_id").is_some()
            && non_empty_str(&node.body, "session_id").is_some())
}

/// Returns `true` for canonical brokered `inbox` `decision_request` nodes representing a tool
/// permission request (`blocked_kind == "tool_access_request"`).
pub(crate) fn is_brokered_tool_access_decision_node(node: &Node) -> bool {
    if node.deleted
        || !node.has_tag(TAG_INBOX)
        || node.has_tag(TAG_TASK)
        || node.has_tag(TAG_GOAL)
        || node.has_tag(TAG_KNOWLEDGE)
    {
        return false;
    }
    non_empty_str(&node.body, "inbox_kind")
        .is_some_and(|k| k.eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST))
        && non_empty_str(&node.body, "blocked_kind")
            .is_some_and(|k| k.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST))
}

/// Returns `true` for either a legacy `tool_access_request` inbox node or a brokered
/// `decision_request` with `blocked_kind == "tool_access_request"`.
pub(crate) fn is_any_tool_access_request_node(node: &Node) -> bool {
    is_tool_access_request_node(node) || is_brokered_tool_access_decision_node(node)
}

pub(crate) fn is_pending_tool_access_request_node(node: &Node) -> bool {
    is_any_tool_access_request_node(node)
        && !node_should_clear_waits(&node.tags, &node.body)
        && is_pending_inbox_node(node)
}

/// Extracts the inbox node ID from a `tool_access.*` event, intentionally skipping
/// `payload.task_id` so an explicit task hint never masks `ev.target`.
pub(crate) fn tool_access_event_inbox_id(ev: &StoreEvent) -> Option<String> {
    ["inbox_node_id", "node_id", "request_id"]
        .into_iter()
        .find_map(|k| non_empty_str(&ev.payload, k))
        .or_else(|| {
            let t = ev.target.trim();
            (!t.is_empty()).then_some(t)
        })
        .and_then(strip_node_handle)
}

/// Canonicalizes a bare or `agent:`-prefixed principal strictly into `agent:<id>`, rejecting
/// `human*`, `role:*`, `store`, wildcards, and broadcast/reserved names.
pub(crate) fn parse_agent_principal(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty()
        || is_store_principal(t)
        || t.eq_ignore_ascii_case("human")
        || t.eq_ignore_ascii_case("all")
        || t == "*"
    {
        return None;
    }
    let canon = canonical_agent_principal(t).ok()?;
    let bare = canon.strip_prefix("agent:")?;
    if bare == "*" || bare.eq_ignore_ascii_case("all") || bare.contains('*') {
        return None;
    }
    Some(canon)
}

fn is_protected_swarm_node(node: &Node) -> bool {
    crate::store_rules::rules_is_protected_node(&crate::store_rules::merged_swarm_protected_writes_rules(), Some(&node.id), &node.tags)
}

fn is_active_task_node(node: &Node) -> bool {
    !node.deleted
        && node.has_tag(TAG_TASK)
        && !node_should_clear_waits(&node.tags, &node.body)
        && !is_inactive_work_node(node)
        && !is_protected_swarm_node(node)
}

fn is_tool_access_open_reason(reason: &str) -> bool {
    reason == EVENT_TOOL_ACCESS_REQUESTED
        || reason
            .strip_prefix(EVENT_TOOL_ACCESS_REQUESTED)
            .is_some_and(|rest| rest.starts_with(": "))
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped == ' ' && prev_space {
            continue;
        }
        if count >= max_chars {
            break;
        }
        out.push(mapped);
        prev_space = mapped == ' ';
        count += 1;
    }
    out.trim().to_string()
}

fn format_tool_access_wait_reason(inbox: &Node, ev: &StoreEvent) -> String {
    let field = |k: &str| non_empty_str(&inbox.body, k).or_else(|| non_empty_str(&ev.payload, k));
    let action = field("action");
    let scope = field("scope");
    let scope_domain = scope.and_then(|s| strip_prefix_ci(s, NET_SCOPE_PREFIX)).map(str::trim);
    let is_net =
        action.is_some_and(|a| a.eq_ignore_ascii_case(ACTION_NET)) || scope_domain.is_some();
    if is_net {
        let raw_domain = field("domain")
            .or(scope_domain.filter(|d| !d.is_empty()))
            .or_else(|| field("target"));
        if let Some(raw) = raw_domain {
            let clean = sanitize_single_line(raw, MAX_WAIT_REASON_LEN);
            if !clean.is_empty() {
                return truncate_utf8_bytes(
                    &format!("{EVENT_TOOL_ACCESS_REQUESTED}: {NET_SCOPE_PREFIX}{clean}"),
                    MAX_WAIT_REASON_LEN,
                )
                .trim_end()
                .to_string();
            }
        }
    }
    EVENT_TOOL_ACCESS_REQUESTED.to_string()
}

fn tool_access_clear_reason(status_hint: Option<&str>, fallback: &'static str) -> &'static str {
    let Some(raw) = status_hint.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback;
    };
    match raw.to_ascii_lowercase().as_str() {
        STATUS_APPROVED => STATUS_APPROVED,
        STATUS_DENIED => STATUS_DENIED,
        STATUS_REJECTED => STATUS_REJECTED,
        STATUS_CANCELLED | STATUS_CANCELED => STATUS_CANCELLED,
        STATUS_EXPIRED => STATUS_EXPIRED,
        _ => fallback,
    }
}

fn inbox_terminal_clear_reason(node: &Node, fallback: &'static str) -> &'static str {
    if let Some(st) = non_empty_str(&node.body, "status") {
        let r = tool_access_clear_reason(Some(st), "");
        if !r.is_empty() {
            return r;
        }
    }
    for st in statuses_of(&node.tags, &node.body) {
        let r = tool_access_clear_reason(Some(&st), "");
        if !r.is_empty() {
            return r;
        }
    }
    fallback
}

fn resolve_requesting_agent(inbox: &Node, ev: &StoreEvent) -> Option<String> {
    let actor = ev.actor.trim();
    let privileged = is_human_principal(actor) || is_store_principal(actor);
    let requester = match non_empty_str(&inbox.body, "principal") {
        Some(raw) => parse_agent_principal(raw)?,
        None => (!privileged)
            .then(|| parse_agent_principal(actor))
            .flatten()
            .or_else(|| parse_agent_principal(&inbox.owner))?,
    };
    if !privileged {
        if parse_agent_principal(actor).as_deref() != Some(requester.as_str()) {
            return None;
        }
        let owner = inbox.owner.trim();
        if !owner.is_empty()
            && !is_human_principal(owner)
            && !is_store_principal(owner)
            && parse_agent_principal(owner).as_deref() != Some(requester.as_str())
        {
            return None;
        }
    }
    Some(requester)
}

async fn is_agent_assigned_to_task(
    sf: &StateFn,
    requester: &str,
    task_id: &str,
) -> Result<bool, String> {
    if !is_safe_query_value(task_id) {
        return Ok(false);
    }
    for e in read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_KIND_ASSIGNED_TO}")).await?
    {
        if parse_agent_principal(&e.src).as_deref() == Some(requester) {
            return Ok(true);
        }
    }
    for e in read_edges(sf, &format!("edges?src={task_id}&kind={EDGE_KIND_ASSIGNED_TO}")).await? {
        if parse_agent_principal(&e.dst).as_deref() == Some(requester) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn resolve_linked_active_task(
    sf: &StateFn,
    requester: &str,
    inbox: &Node,
    ev: &StoreEvent,
    existing_link: Option<&AodInboxLink>,
) -> Result<Option<Node>, String> {
    if let Some(link) = existing_link {
        return Ok(read_node(sf, &link.task_id).await?.filter(is_active_task_node));
    }
    let mut working_on_ids = Vec::new();
    if is_safe_query_value(requester) {
        let mut edges =
            read_edges(sf, &format!("edges?src={requester}&kind={EDGE_KIND_WORKING_ON}")).await?;
        edges.retain(|e| e.kind == EDGE_KIND_WORKING_ON);
        edges.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.dst.cmp(&b.dst)));
        for e in edges {
            if let Some(tid) = e.dst.strip_prefix("node:").and_then(strip_node_handle) {
                if !working_on_ids.contains(&tid) {
                    working_on_ids.push(tid);
                }
            }
        }
    }
    let (bound_ids, actor_meta_task) = match read_node(sf, requester).await?.filter(|n| !n.deleted) {
        Some(actor_node) => {
            let actor = Actor::from_node(&actor_node, working_on_ids.first().cloned());
            let bound: Vec<String> = ephemeral_for_tasks(&actor)
                .into_iter()
                .filter_map(|raw| strip_node_handle(&raw))
                .collect();
            let meta_tid = non_empty_str(&actor.meta, "task_id")
                .and_then(strip_node_handle)
                .filter(|tid| bound.contains(tid));
            (bound, meta_tid)
        }
        None => (Vec::new(), None),
    };

    let mut candidates = Vec::new();
    let mut push_cand = |id: String| {
        if !candidates.contains(&id) {
            candidates.push(id);
        }
    };
    let explicit_hint = non_empty_str(&ev.payload, "task_id")
        .or_else(|| non_empty_str(&inbox.body, "task_id"))
        .and_then(strip_node_handle);
    if let Some(hint) = explicit_hint {
        let verified = working_on_ids.contains(&hint)
            || bound_ids.contains(&hint)
            || is_agent_assigned_to_task(sf, requester, &hint).await?;
        if verified {
            push_cand(hint);
        }
    }
    for tid in working_on_ids {
        push_cand(tid);
    }
    if let Some(meta_tid) = actor_meta_task {
        push_cand(meta_tid);
    }
    if bound_ids.len() == 1 {
        if let Some(only) = bound_ids.into_iter().next() {
            push_cand(only);
        }
    }
    for cand in candidates {
        if let Some(task) = read_node(sf, &cand).await?.filter(is_active_task_node) {
            return Ok(Some(task));
        }
    }
    Ok(None)
}

async fn read_waiting_tag_sources(
    sf: &StateFn,
    node_id: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    if let Some(entries) =
        read_state_typed::<Vec<NodeTagEntry>>(sf, &format!("tag_entries:{node_id}")).await?
    {
        for entry in entries {
            if is_waiting_tag(&entry.tag) && !entry.source.trim().is_empty() {
                out.insert(entry.tag, entry.source);
            }
        }
    }
    Ok(out)
}

async fn is_inbox_pending_cached(
    sf: &StateFn,
    inbox_id: &str,
    cache: &mut BTreeMap<String, bool>,
) -> Result<bool, String> {
    if let Some(&cached) = cache.get(inbox_id) {
        return Ok(cached);
    }
    let pending =
        read_node(sf, inbox_id).await?.as_ref().is_some_and(is_pending_tool_access_request_node);
    cache.insert(inbox_id.to_string(), pending);
    Ok(pending)
}

async fn append_stale_inbox_link_deletes(
    sf: &StateFn,
    task_id: &str,
    stale_ids: &BTreeSet<String>,
    preconditions: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> Result<(), String> {
    for stale_id in stale_ids {
        let Some(sid) = aod_inbox_state_node_id(stale_id) else {
            continue;
        };
        let st = read_versioned_state::<AodInboxLink>(sf, sid).await?;
        if st.version > 0 && st.value.as_ref().is_some_and(|l| l.task_id == task_id) {
            preconditions.push(Precondition::NodeVersion { id: st.sid.clone(), expected: st.version });
            ops.push(delete_state_op(&st.sid));
        }
    }
    Ok(())
}

async fn handle_tool_access_requested(
    ev: &StoreEvent,
    sf: &StateFn,
) -> Result<Option<Event>, String> {
    let Some(inbox_id) = tool_access_event_inbox_id(ev) else {
        return Ok(None);
    };
    let Some(inbox) = read_node(sf, &inbox_id).await?.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    if !is_any_tool_access_request_node(&inbox) {
        return Ok(None);
    }
    if node_should_clear_waits(&inbox.tags, &inbox.body) {
        let reason = inbox_terminal_clear_reason(&inbox, WAIT_REASON_CLOSED);
        let resolved_by = ["resolved_by", "responded_by"]
            .into_iter()
            .find_map(|k| non_empty_str(&inbox.body, k))
            .unwrap_or(STORE_PRINCIPAL);
        return clear_inbox_link(sf, &inbox.id, Some(&inbox), resolved_by, reason).await;
    }
    let payload_pending = non_empty_str(&ev.payload, "status")
        .is_none_or(|s| s.eq_ignore_ascii_case("pending"));
    if !payload_pending || !is_pending_inbox_node(&inbox) {
        return Ok(None);
    }
    let Some(requester) = resolve_requesting_agent(&inbox, ev) else {
        return Ok(None);
    };
    let Some(inbox_sid) = aod_inbox_state_node_id(&inbox.id) else {
        return Ok(None);
    };
    let inbox_state = read_versioned_state::<AodInboxLink>(sf, inbox_sid).await?;
    let Some(task) =
        resolve_linked_active_task(sf, &requester, &inbox, ev, inbox_state.value.as_ref()).await?
    else {
        return Ok(None);
    };
    let Some(task_sid) = aod_task_state_node_id(&task.id) else {
        return Ok(None);
    };
    let task_state = read_versioned_state::<AodTaskLedger>(sf, task_sid).await?;

    let mut handles = extract_handles(&ev.payload);
    if !handles.iter().any(|h| h.to_ascii_lowercase().starts_with("human:")) {
        handles.extend(extract_handles(&inbox.body));
    }
    let human_tags = waiting_human_tags_for_handles(&handles);
    let cur = collect_waiting_tags(&task.tags);
    let mut desired = cur.clone();
    desired.extend(human_tags.iter().cloned());
    let delta = WaitTagDelta::from_sets(&cur, &desired)?;

    // Preserve any explicit `attention:*` tag already carried by the task; otherwise stamp
    // `attention:decision` so the approval surfaces in `Needs You`.
    let attn = AttentionReason::from_tags(&task.tags)
        .ok()
        .flatten()
        .unwrap_or(AttentionReason::Decision);
    let attn_ops = plan_attention_tag_ops(&task, STORE_PRINCIPAL, Some(attn), true, false);
    let emit_put_edges = node_supports_awaits_edge(&task.tags);
    let mut missing_edge_ops = Vec::new();
    if emit_put_edges && delta.is_empty() && is_safe_query_value(&task.id) {
        let existing: BTreeSet<String> =
            read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_AWAITS}", task.id))
                .await?
                .into_iter()
                .map(|e| e.dst)
                .collect();
        for tag in &human_tags {
            if let Some(dst) = wait_tag_to_actor_handle(tag) {
                if !existing.contains(&dst.as_str()) {
                    if let Ok(op) =
                        CommitOp::put_typed_edge::<AwaitsEdge>(STORE_PRINCIPAL, &task.id, dst)
                    {
                        missing_edge_ops.push(op);
                    }
                }
            }
        }
    }

    let mut task_ops = Vec::new();
    if !delta.is_empty() || !attn_ops.is_empty() || !missing_edge_ops.is_empty() {
        let open_reason = format_tool_access_wait_reason(&inbox, ev);
        task_ops.extend(delta.tag_ops(&task.id, STORE_PRINCIPAL));
        task_ops.extend(attn_ops);
        task_ops.extend(missing_edge_ops);
        task_ops.extend(delta.event_ops_inner(
            &WaitEventCtx {
                node_id: &task.id,
                actor: STORE_PRINCIPAL,
                resolved_by: None,
                open_reason: Some(&open_reason),
                resolve_reason: None,
                tag_sources: None,
                fallback_requester: Some(&requester),
                // The inbox node's own `wait.opened` already notifies the human target.
                wake_via_lifecycle: true,
            },
            Some(attn),
            emit_put_edges,
        ));
    }

    let mut next_ledger = task_state.value.clone().unwrap_or_else(BTreeMap::new);
    let mut pending_cache = BTreeMap::new();
    let mut stale_ids = BTreeSet::new();
    let mut tag_sources: Option<BTreeMap<String, String>> = None;
    for tag in &human_tags {
        let present = cur.contains(tag);
        let entry = next_ledger.entry(tag.clone()).or_insert_with(|| AodTagOwnership {
            owned: !present,
            inbox_ids: BTreeSet::new(),
        });
        if !present {
            entry.owned = true;
        } else if entry.owned {
            let sources = match tag_sources {
                Some(ref s) => s,
                None => tag_sources.insert(read_waiting_tag_sources(sf, &task.id).await?),
            };
            if sources.get(tag).is_some_and(|src| !is_store_principal(src)) {
                entry.owned = false;
            }
        }
        let prior_ids: Vec<String> = entry.inbox_ids.iter().cloned().collect();
        for other_id in prior_ids {
            if other_id != inbox.id && !is_inbox_pending_cached(sf, &other_id, &mut pending_cache).await?
            {
                entry.inbox_ids.remove(&other_id);
                stale_ids.insert(other_id);
            }
        }
        entry.inbox_ids.insert(inbox.id.clone());
    }
    stale_ids.retain(|id| !next_ledger.values().any(|e| e.inbox_ids.contains(id)));

    let mut next_link_tags =
        inbox_state.value.as_ref().map_or_else(BTreeSet::new, |l| l.tags.clone());
    next_link_tags.extend(human_tags);
    let next_link = AodInboxLink { task_id: task.id.clone(), tags: next_link_tags };

    let ledger_changed = task_state.value.as_ref() != Some(&next_ledger);
    let link_changed = inbox_state.value.as_ref() != Some(&next_link);
    if task_ops.is_empty() && !ledger_changed && !link_changed && stale_ids.is_empty() {
        return Ok(None);
    }

    let mut preconditions = Vec::new();
    let mut ops = Vec::new();
    if !task_ops.is_empty() {
        preconditions.push(Precondition::NodeVersion { id: task.id.clone(), expected: task.version });
        ops.extend(task_ops);
    }
    if ledger_changed {
        preconditions.push(Precondition::NodeVersion {
            id: task_state.sid.clone(),
            expected: task_state.version,
        });
        ops.push(put_state_op(&task_state.sid, json!(next_ledger)));
    }
    if link_changed {
        preconditions.push(Precondition::NodeVersion {
            id: inbox_state.sid.clone(),
            expected: inbox_state.version,
        });
        ops.push(put_state_op(&inbox_state.sid, json!(next_link)));
    }
    append_stale_inbox_link_deletes(sf, &task.id, &stale_ids, &mut preconditions, &mut ops).await?;
    Ok(Some(StoreAfterCommit { preconditions, ops, on_ok_emit: Vec::new() }.into_event()))
}

async fn clear_inbox_link(
    sf: &StateFn,
    inbox_id: &str,
    inbox_node: Option<&Node>,
    resolved_by: &str,
    reason: &str,
) -> Result<Option<Event>, String> {
    let Some(inbox_sid) = aod_inbox_state_node_id(inbox_id) else {
        return Ok(None);
    };
    let inbox_state = read_versioned_state::<AodInboxLink>(sf, inbox_sid).await?;
    let Some(link) = inbox_state.value else {
        return Ok(None);
    };
    let mut preconditions = vec![Precondition::NodeVersion {
        id: inbox_state.sid.clone(),
        expected: inbox_state.version,
    }];
    let mut ops = Vec::new();

    let Some(task_sid) = aod_task_state_node_id(&link.task_id) else {
        ops.push(delete_state_op(&inbox_state.sid));
        return Ok(Some(StoreAfterCommit { preconditions, ops, on_ok_emit: Vec::new() }.into_event()));
    };
    let task_state = read_versioned_state::<AodTaskLedger>(sf, task_sid).await?;
    let Some(orig_ledger) = task_state.value else {
        ops.push(delete_state_op(&inbox_state.sid));
        return Ok(Some(StoreAfterCommit { preconditions, ops, on_ok_emit: Vec::new() }.into_event()));
    };

    let mut next_ledger = orig_ledger.clone();
    let mut pending_cache = BTreeMap::new();
    let mut stale_ids = BTreeSet::new();
    let mut candidate_remove = BTreeSet::new();
    let tags_to_check: Vec<String> = next_ledger
        .iter()
        .filter(|(tag, entry)| link.tags.contains(*tag) || entry.inbox_ids.contains(inbox_id))
        .map(|(tag, _)| tag.clone())
        .collect();
    for tag in tags_to_check {
        let Some(mut entry) = next_ledger.remove(&tag) else {
            continue;
        };
        entry.inbox_ids.remove(inbox_id);
        let remaining_ids: Vec<String> = entry.inbox_ids.iter().cloned().collect();
        for other_id in remaining_ids {
            if !is_inbox_pending_cached(sf, &other_id, &mut pending_cache).await? {
                entry.inbox_ids.remove(&other_id);
                stale_ids.insert(other_id);
            }
        }
        if entry.inbox_ids.is_empty() {
            if entry.owned {
                candidate_remove.insert(tag);
            }
        } else {
            next_ledger.insert(tag, entry);
        }
    }
    stale_ids.retain(|id| id != inbox_id && !next_ledger.values().any(|e| e.inbox_ids.contains(id)));

    if !candidate_remove.is_empty() {
        if let Some(task) = read_node(sf, &link.task_id).await?.filter(|n| !n.deleted) {
            let cur = collect_waiting_tags(&task.tags);
            let tag_sources = read_waiting_tag_sources(sf, &task.id).await?;
            let desired: BTreeSet<String> = cur
                .iter()
                .filter(|tag| {
                    if !candidate_remove.contains(*tag) {
                        return true;
                    }
                    tag_sources.get(*tag).is_some_and(|src| !is_store_principal(src))
                })
                .cloned()
                .collect();
            let delta = WaitTagDelta::from_sets(&cur, &desired)?;
            if !delta.is_empty() {
                let remaining_has_human = delta.remaining.iter().any(|t| is_human_wait_tag(t));
                let attn_ops = plan_attention_tag_ops(
                    &task,
                    STORE_PRINCIPAL,
                    None,
                    remaining_has_human,
                    delta.remaining.is_empty(),
                );
                let fallback_requester = inbox_node
                    .and_then(|n| {
                        non_empty_str(&n.body, "principal")
                            .and_then(parse_agent_principal)
                            .or_else(|| node_wait_requester(n))
                    })
                    .or_else(|| node_wait_requester(&task));
                preconditions.push(Precondition::NodeVersion {
                    id: task.id.clone(),
                    expected: task.version,
                });
                ops.extend(delta.tag_ops(&task.id, STORE_PRINCIPAL));
                ops.extend(attn_ops);
                ops.extend(delta.event_ops(&WaitEventCtx {
                    node_id: &task.id,
                    actor: STORE_PRINCIPAL,
                    resolved_by: Some(resolved_by),
                    open_reason: None,
                    resolve_reason: Some(reason),
                    tag_sources: Some(&tag_sources),
                    fallback_requester: fallback_requester.as_deref(),
                    // `WakeRouter` dispatches the dedicated `tool_access_resolved` wake directly.
                    wake_via_lifecycle: true,
                }));
            }
        }
    }

    if next_ledger != orig_ledger {
        preconditions.push(Precondition::NodeVersion {
            id: task_state.sid.clone(),
            expected: task_state.version,
        });
        if next_ledger.is_empty() {
            ops.push(delete_state_op(&task_state.sid));
        } else {
            ops.push(put_state_op(&task_state.sid, json!(next_ledger)));
        }
    }
    ops.push(delete_state_op(&inbox_state.sid));
    append_stale_inbox_link_deletes(sf, &link.task_id, &stale_ids, &mut preconditions, &mut ops)
        .await?;
    Ok(Some(StoreAfterCommit { preconditions, ops, on_ok_emit: Vec::new() }.into_event()))
}

async fn clear_task_ledger(sf: &StateFn, task_id: &str) -> Result<Option<Event>, String> {
    let Some(task_sid) = aod_task_state_node_id(task_id) else {
        return Ok(None);
    };
    let task_state = read_versioned_state::<AodTaskLedger>(sf, task_sid).await?;
    let Some(ledger) = task_state.value else {
        return Ok(None);
    };
    let inbox_ids: BTreeSet<String> =
        ledger.into_values().flat_map(|e| e.inbox_ids.into_iter()).collect();
    let mut preconditions = vec![Precondition::NodeVersion {
        id: task_state.sid.clone(),
        expected: task_state.version,
    }];
    let mut ops = vec![delete_state_op(&task_state.sid)];
    append_stale_inbox_link_deletes(sf, task_id, &inbox_ids, &mut preconditions, &mut ops).await?;
    Ok(Some(StoreAfterCommit { preconditions, ops, on_ok_emit: Vec::new() }.into_event()))
}

async fn relinquish_task_tag_ownership(
    sf: &StateFn,
    task_id: &str,
    tags: &BTreeSet<String>,
) -> Result<Option<Event>, String> {
    if tags.is_empty() {
        return Ok(None);
    }
    let Some(task_sid) = aod_task_state_node_id(task_id) else {
        return Ok(None);
    };
    let task_state = read_versioned_state::<AodTaskLedger>(sf, task_sid).await?;
    let Some(mut ledger) = task_state.value else {
        return Ok(None);
    };
    let mut changed = false;
    for tag in tags {
        if let Some(entry) = ledger.get_mut(tag) {
            if entry.owned {
                entry.owned = false;
                changed = true;
            }
        }
    }
    if !changed {
        return Ok(None);
    }
    Ok(Some(
        StoreAfterCommit {
            preconditions: vec![Precondition::NodeVersion {
                id: task_state.sid.clone(),
                expected: task_state.version,
            }],
            ops: vec![put_state_op(&task_state.sid, json!(ledger))],
            on_ok_emit: Vec::new(),
        }
        .into_event(),
    ))
}

fn payload_may_be_inbox_or_task(payload: &Value) -> bool {
    match payload.get("tags").and_then(Value::as_array) {
        Some(tags) => tags.iter().any(|t| matches!(t.as_str(), Some(TAG_INBOX | TAG_TASK))),
        None => true,
    }
}

fn is_ignored_node_target(target: &str) -> bool {
    let t = target.trim();
    t.is_empty() || t.starts_with("state:") || t.starts_with("agent:") || t.starts_with("human:")
}

/// Reconciles propagated task-level `waiting:human:*` tags and `swarm.waiting.aod.*` ownership
/// ledgers on `store.commit.after`.
pub(crate) async fn reconcile_tool_access_after_commit(
    payload: &Value,
    sf: &StateFn,
) -> Result<Option<Event>, String> {
    let Some(ev) = parse_after_event(payload) else {
        return Ok(None);
    };
    match ev.kind.as_str() {
        EVENT_TOOL_ACCESS_REQUESTED => handle_tool_access_requested(&ev, sf).await,
        EVENT_TOOL_ACCESS_RESOLVED
        | EVENT_DECISION_ANSWERED
        | "decision.resolved"
        | "decision.closed" => {
            let Some(inbox_id) = tool_access_event_inbox_id(&ev) else {
                return Ok(None);
            };
            let inbox = read_node(sf, &inbox_id).await?.filter(|n| !n.deleted);
            let actor = ev.actor.trim();
            if let Some(ref node) = inbox {
                if !is_any_tool_access_request_node(node) {
                    return Ok(None);
                }
                if !node_should_clear_waits(&node.tags, &node.body)
                    && !is_human_principal(actor)
                    && !is_store_principal(actor)
                {
                    return Ok(None);
                }
            }
            let reason = tool_access_clear_reason(
                non_empty_str(&ev.payload, "status"),
                inbox.as_ref().map_or("resolved", |n| inbox_terminal_clear_reason(n, "resolved")),
            );
            let resolved_by = ["resolved_by", "responded_by"]
                .into_iter()
                .find_map(|k| non_empty_str(&ev.payload, k))
                .unwrap_or(actor);
            clear_inbox_link(sf, &inbox_id, inbox.as_ref(), resolved_by, reason).await
        }
        "node.put" | "node.tags_added" => {
            if is_ignored_node_target(&ev.target) || !payload_may_be_inbox_or_task(&ev.payload) {
                return Ok(None);
            }
            let Some(node) = read_node(sf, &ev.target).await?.filter(|n| !n.deleted) else {
                return Ok(None);
            };
            if is_any_tool_access_request_node(&node) {
                if !node_should_clear_waits(&node.tags, &node.body) {
                    return Ok(None);
                }
                let reason = inbox_terminal_clear_reason(&node, WAIT_REASON_CLOSED);
                let resolved_by = ["resolved_by", "responded_by"]
                    .into_iter()
                    .find_map(|k| non_empty_str(&node.body, k))
                    .unwrap_or(ev.actor.as_str());
                return clear_inbox_link(sf, &node.id, Some(&node), resolved_by, reason).await;
            }
            if !node.has_tag(TAG_TASK) {
                return Ok(None);
            }
            if node_should_clear_waits(&node.tags, &node.body) {
                return clear_task_ledger(sf, &node.id).await;
            }
            if ev.kind == "node.tags_added" && !is_store_principal(&ev.actor) {
                let claimed: BTreeSet<String> = ev
                    .payload
                    .get("delta")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|t| is_human_wait_tag(t))
                    .map(str::to_string)
                    .collect();
                return relinquish_task_tag_ownership(sf, &node.id, &claimed).await;
            }
            Ok(None)
        }
        "node.deleted" => {
            if is_ignored_node_target(&ev.target) {
                return Ok(None);
            }
            if let Some(ev_out) =
                clear_inbox_link(sf, &ev.target, None, ev.actor.trim(), WAIT_REASON_CLOSED).await?
            {
                return Ok(Some(ev_out));
            }
            clear_task_ledger(sf, &ev.target).await
        }
        "decision.requested" | "task.needs_decision" => {
            let Some(node_id) = ["inbox_node_id", "node_id", "request_id", "task_id"]
                .into_iter()
                .find_map(|k| non_empty_str(&ev.payload, k))
                .or_else(|| (!ev.target.trim().is_empty()).then_some(ev.target.trim()))
                .and_then(strip_node_handle)
            else {
                return Ok(None);
            };
            let Some(node) = read_node(sf, &node_id).await?.filter(|n| !n.deleted) else {
                return Ok(None);
            };
            if ev.kind == "decision.requested" && is_brokered_tool_access_decision_node(&node) {
                return handle_tool_access_requested(&ev, sf).await;
            }
            if !is_active_task_node(&node) {
                return Ok(None);
            }
            if !is_open_decision_event(&ev, &node) {
                return Ok(None);
            }
            let handles = extract_decision_handles(&ev.payload, &node.body);
            let tags = waiting_human_tags_for_handles(&handles);
            relinquish_task_tag_ownership(sf, &node.id, &tags).await
        }
        EVENT_WAIT_OPENED => {
            let reason = non_empty_str(&ev.payload, "reason").unwrap_or("");
            if is_store_principal(&ev.actor) && is_tool_access_open_reason(reason) {
                return Ok(None);
            }
            let Some(tag) = non_empty_str(&ev.payload, "tag")
                .filter(|t| is_human_wait_tag(t))
                .map(str::to_string)
            else {
                return Ok(None);
            };
            let Some(node_id) = non_empty_str(&ev.payload, "node_id")
                .or_else(|| (!ev.target.trim().is_empty()).then_some(ev.target.trim()))
                .and_then(strip_node_handle)
            else {
                return Ok(None);
            };
            if is_ignored_node_target(&node_id) {
                return Ok(None);
            }
            relinquish_task_tag_ownership(sf, &node_id, &BTreeSet::from([tag])).await
        }
        EVENT_TRACE_WAIT_CLAIMED => {
            let actor = ev.actor.trim();
            if actor.is_empty() || is_store_principal(actor) {
                return Ok(None);
            }
            let Some(node_id) = non_empty_str(&ev.payload, "node_id")
                .or_else(|| (!ev.target.trim().is_empty()).then_some(ev.target.trim()))
                .and_then(strip_node_handle)
            else {
                return Ok(None);
            };
            let Some(node) = read_node(sf, &node_id).await?.filter(is_active_task_node) else {
                return Ok(None);
            };
            let claimed: BTreeSet<String> = ev
                .payload
                .get("tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|t| is_human_wait_tag(t) && node.has_tag(t))
                .map(str::to_string)
                .collect();
            relinquish_task_tag_ownership(sf, &node.id, &claimed).await
        }
        _ => Ok(None),
    }
}

/// Runs both core `waiting:*` reconciliation and propagated `tool_access` task-wait
/// reconciliation, keeping `WakeRouter` and the `swarm.waiting_reconcile` fallback identical.
pub(crate) async fn append_waiting_reconcile_events(
    payload: &Value,
    meta: &Value,
    sf: &StateFn,
    mut out: Output,
) -> Result<Output, String> {
    if let Some(wait_ev) = reconcile_waiting_after_commit_with_meta(payload, meta, sf).await? {
        out = out.with_emit(wait_ev);
    }
    if let Some(aod_ev) = reconcile_tool_access_after_commit(payload, sf).await? {
        out = out.with_emit(aod_ev);
    }
    Ok(out)
}

fn read_task_ledger_sync(store: &dyn StoreBackend, task_id: &str) -> Result<Option<AodTaskLedger>, String> {
    let Some(sid) = aod_task_state_node_id(task_id) else {
        return Ok(None);
    };
    match store.node_get(&sid)? {
        Some(node) if !node.deleted && !node.body.is_null() => {
            serde_json::from_value::<AodTaskLedger>(node.body)
                .map(Some)
                .map_err(|e| format!("corrupt {sid}: {e}"))
        }
        _ => Ok(None),
    }
}

/// Builds a non-waking [`EVENT_TRACE_WAIT_CLAIMED`] op when a non-`store` `set_waiting_on` call
/// explicitly requests (`add` or `set`) a `waiting:human:*` tag currently owned by a propagated
/// `tool_access_request` wait on `node`. Returns `None` when no owned AoD tag overlaps.
pub(crate) fn build_explicit_wait_claim_op(
    store: &dyn StoreBackend,
    actor: &str,
    node: &Node,
    req: &SetWaitingOnReq,
) -> Result<Option<CommitOp>, String> {
    if is_store_principal(actor) || !node.has_tag(TAG_TASK) || node_should_clear_waits(&node.tags, &node.body) {
        return Ok(None);
    }
    let raw_explicit: &[String] = match req.set.as_deref() {
        Some(list) => list,
        None => req.add.as_slice(),
    };
    if raw_explicit.is_empty() {
        return Ok(None);
    }
    let explicit_human: BTreeSet<String> = parse_waiting_tags(raw_explicit)?
        .into_iter()
        .filter(|t| is_human_wait_tag(t))
        .collect();
    if explicit_human.is_empty() {
        return Ok(None);
    }
    let Some(ledger) = read_task_ledger_sync(store, &node.id)? else {
        return Ok(None);
    };
    let claimed: Vec<String> = explicit_human
        .into_iter()
        .filter(|t| ledger.get(t).is_some_and(|e| e.owned && !e.inbox_ids.is_empty()))
        .collect();
    if claimed.is_empty() {
        return Ok(None);
    }
    Ok(Some(CommitOp::EmitEvent {
        kind: EVENT_TRACE_WAIT_CLAIMED.to_string(),
        actor: actor.to_string(),
        target: node.id.clone(),
        payload: json!({ "node_id": node.id, "tags": claimed }),
    }))
}

/// Returns `true` when `task_id` has at least one live pending `tool_access_request` inbox node
/// recorded in its `swarm.waiting.aod.task.*` ledger.
pub(crate) fn task_has_pending_tool_access(store: &dyn StoreBackend, task_id: &str) -> Result<bool, String> {
    let Some(ledger) = read_task_ledger_sync(store, task_id)? else {
        return Ok(false);
    };
    let inbox_ids: BTreeSet<String> =
        ledger.into_values().flat_map(|e| e.inbox_ids.into_iter()).collect();
    for inbox_id in inbox_ids {
        if store.node_get(&inbox_id)?.as_ref().is_some_and(is_pending_tool_access_request_node) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns `true` when `events` contains a human-authored `approved`/`denied`
/// `tool_access.resolved` event for `principal` strictly after `after_seq`.
pub(crate) fn has_human_tool_access_resolved_in_events(
    events: &[StoreEvent],
    principal: &str,
    after_seq: u64,
) -> bool {
    let Some(want) = parse_agent_principal(principal) else {
        return false;
    };
    events.iter().any(|ev| {
        ev.seq > after_seq
            && ev.kind.eq_ignore_ascii_case(EVENT_TOOL_ACCESS_RESOLVED)
            && is_human_principal(&ev.actor)
            && non_empty_str(&ev.payload, "status").is_some_and(|s| {
                s.eq_ignore_ascii_case(STATUS_APPROVED) || s.eq_ignore_ascii_case(STATUS_DENIED)
            })
            && non_empty_str(&ev.payload, "principal")
                .and_then(parse_agent_principal)
                .as_deref()
                == Some(want.as_str())
    })
}

fn parse_resolved_aod_status(node: &Node, ev: &StoreEvent) -> Option<ResolvedAodStatus> {
    let body_status = non_empty_str(&node.body, "status").map(str::to_ascii_lowercase);
    let tags = status_tags(&node.tags);
    if tags.len() > 1 {
        return None;
    }
    let tag_status = tags.into_iter().next();
    let effective = match (body_status, tag_status) {
        (Some(bs), Some(ts)) if bs != ts => return None,
        (Some(bs), _) => bs,
        (None, Some(ts)) => ts,
        (None, None) => return None,
    };
    let status = match effective.as_str() {
        STATUS_APPROVED => ResolvedAodStatus::Approved,
        STATUS_DENIED => ResolvedAodStatus::Denied,
        _ => return None,
    };
    if let Some(ev_status) = non_empty_str(&ev.payload, "status") {
        if !ev_status.eq_ignore_ascii_case(status.as_str()) {
            return None;
        }
    }
    Some(status)
}

fn parse_resolved_aod_decision(
    status: ResolvedAodStatus,
    node: &Node,
    ev: &StoreEvent,
    one_shot: Option<bool>,
) -> Option<&'static str> {
    let raw = non_empty_str(&node.body, "decision")
        .or_else(|| non_empty_str(&ev.payload, "decision"))
        .map(str::to_ascii_lowercase);
    match (status, raw.as_deref()) {
        (ResolvedAodStatus::Approved, Some(DECISION_ALLOW_ONCE)) => Some(DECISION_ALLOW_ONCE),
        (ResolvedAodStatus::Approved, Some(DECISION_ALLOW_SESSION)) => Some(DECISION_ALLOW_SESSION),
        (ResolvedAodStatus::Approved, Some(DECISION_AMEND | "amended")) => Some(DECISION_AMEND),
        (ResolvedAodStatus::Approved, Some(STATUS_APPROVED)) => Some(STATUS_APPROVED),
        (ResolvedAodStatus::Approved, None) => {
            Some(if one_shot == Some(true) { DECISION_ALLOW_ONCE } else { STATUS_APPROVED })
        }
        (ResolvedAodStatus::Denied, Some(DECISION_DENY | STATUS_DENIED) | None) => {
            Some(DECISION_DENY)
        }
        _ => None,
    }
}

/// Validates a `tool_access.resolved` event against its persisted `inbox` node and returns a
/// single direct wake payload for the requesting `agent:<principal>`, or `None` when the event is
/// non-human/spoofed, non-terminal/cancelled/expired, conflicting, or targets a non-agent.
pub(crate) async fn extract_tool_access_resolved_wake(
    ev: &StoreEvent,
    sf: &StateFn,
) -> Result<Option<ToolAccessResolvedWake>, String> {
    let actor = ev.actor.trim();
    if !is_human_principal(actor) {
        return Ok(None);
    }
    let Some(inbox_id) = tool_access_event_inbox_id(ev) else {
        return Ok(None);
    };
    let Some(node) = read_node(sf, &inbox_id).await?.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    if !is_tool_access_request_node(&node) {
        return Ok(None);
    }
    let Some(status) = parse_resolved_aod_status(&node, ev) else {
        return Ok(None);
    };
    if let Some(resolved_by) = non_empty_str(&node.body, "resolved_by") {
        if !is_human_principal(resolved_by) {
            return Ok(None);
        }
    }
    let Some(agent_target) =
        non_empty_str(&node.body, "principal").and_then(parse_agent_principal)
    else {
        return Ok(None);
    };
    if agent_target == actor {
        return Ok(None);
    }

    let one_shot = node
        .body
        .get("one_shot")
        .and_then(Value::as_bool)
        .or_else(|| ev.payload.get("one_shot").and_then(Value::as_bool));
    let Some(decision) = parse_resolved_aod_decision(status, &node, ev, one_shot) else {
        return Ok(None);
    };
    let clean_opt = |key: &str| -> Option<String> {
        non_empty_str(&node.body, key)
            .or_else(|| non_empty_str(&ev.payload, key))
            .map(|raw| sanitize_single_line(raw, MAX_WAKE_FIELD_CHARS))
            .filter(|s| !s.is_empty())
    };
    let tool = clean_opt("tool");
    let action = clean_opt("action");
    let scope = clean_opt("scope");
    let target = clean_opt("target");
    let grant_id = (status == ResolvedAodStatus::Approved).then(|| clean_opt("grant_id")).flatten();
    let expires_at = (status == ResolvedAodStatus::Approved)
        .then(|| {
            node.body
                .get("expires_at")
                .and_then(Value::as_i64)
                .or_else(|| ev.payload.get("expires_at").and_then(Value::as_i64))
        })
        .flatten();
    let eff_one_shot = (status == ResolvedAodStatus::Approved).then_some(one_shot).flatten();

    let mut summary = format!(
        "tool_access {decision} ({}): tool={} action={} scope={} target={}",
        node.id,
        tool.as_deref().unwrap_or("-"),
        action.as_deref().unwrap_or("-"),
        scope.as_deref().unwrap_or("-"),
        target.as_deref().unwrap_or("-"),
    );
    if let Some(ref gid) = grant_id {
        summary.push_str(&format!(" grant_id={gid}"));
    }
    if let Some(os) = eff_one_shot {
        summary.push_str(&format!(" one_shot={os}"));
    }
    if let Some(exp) = expires_at {
        summary.push_str(&format!(" expires_at={exp}"));
    }
    let detail = json!({
        "inbox_id": node.id,
        "status": status.as_str(),
        "decision": decision,
        "tool": tool,
        "action": action,
        "scope": scope,
        "target": target,
        "grant_id": grant_id,
        "one_shot": eff_one_shot,
        "expires_at": expires_at,
    });
    Ok(Some(ToolAccessResolvedWake {
        agent_target,
        inbox_id: node.id.clone(),
        actor: actor.to_string(),
        summary,
        detail,
        node,
    }))
}

/// Returns `true` when `node` is a brokered permission `decision_request` that cleanly paused
/// its live runtime connection (`resumable == true && delivery_mode == "paused"`) and is awaiting
/// a fresh-connection resume once a human answers it. Live fast-path nodes always return `false`.
pub(crate) fn is_paused_resumable_decision_node(node: &Node) -> bool {
    is_brokered_inbox_interaction_node(node)
        && non_empty_str(&node.body, "blocked_kind")
            .is_some_and(|k| k.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST))
        && node.body.get("resumable").and_then(Value::as_bool) == Some(true)
        && non_empty_str(&node.body, "delivery_mode")
            .is_some_and(|m| m.eq_ignore_ascii_case("paused"))
}

/// Validates a human `decision.answered` event for a paused resumable permission `decision:v1`
/// node and returns a single direct `tool_access_resolved` wake for its owning `agent:<principal>`.
///
/// Returns `None` for live fast-path resolutions (preventing spurious second turns), non-human or
/// spoofed actors, already-applied (`decision_status != "answered"`) nodes, or non-agent targets.
pub(crate) async fn extract_paused_decision_resolved_wake(
    ev: &StoreEvent,
    sf: &StateFn,
) -> Result<Option<ToolAccessResolvedWake>, String> {
    let actor = ev.actor.trim();
    if !is_human_principal(actor) {
        return Ok(None);
    }
    let Some(inbox_id) = tool_access_event_inbox_id(ev) else {
        return Ok(None);
    };
    let Some(node) = read_node(sf, &inbox_id).await?.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    if !is_paused_resumable_decision_node(&node) {
        return Ok(None);
    }
    let inbox_status = non_empty_str(&node.body, "status");
    let decision_status = non_empty_str(&node.body, "decision_status");
    if !inbox_status.is_some_and(|s| s.eq_ignore_ascii_case("responded"))
        || !decision_status.is_some_and(|s| s.eq_ignore_ascii_case("answered"))
    {
        return Ok(None);
    }
    for key in ["answered_by", "resolved_by"] {
        if let Some(by) = non_empty_str(&node.body, key) {
            if !is_human_principal(by) {
                return Ok(None);
            }
        }
    }
    let resume_ctx = node.body.get("resume_context");
    let Some(agent_target) = resume_ctx
        .and_then(|rc| non_empty_str(rc, "agent_principal"))
        .or_else(|| non_empty_str(&node.body, "principal"))
        .and_then(parse_agent_principal)
    else {
        return Ok(None);
    };
    if agent_target == actor {
        return Ok(None);
    }
    let chosen = non_empty_str(&node.body, "chosen_option_id").map(str::to_ascii_lowercase);
    let (status, decision, one_shot) = match chosen.as_deref() {
        Some("allow_once") => (ResolvedAodStatus::Approved, DECISION_ALLOW_ONCE, Some(true)),
        Some("always_allow" | "allow_session") => {
            (ResolvedAodStatus::Approved, DECISION_ALLOW_SESSION, Some(false))
        }
        Some("deny") => (ResolvedAodStatus::Denied, DECISION_DENY, None),
        None if non_empty_str(&node.body, "answer_text").is_some() => {
            (ResolvedAodStatus::Denied, DECISION_DENY, None)
        }
        _ => return Ok(None),
    };
    let clean = |raw: Option<&str>| -> Option<String> {
        raw.map(|s| sanitize_single_line(s, MAX_WAKE_FIELD_CHARS)).filter(|s| !s.is_empty())
    };
    let tool = clean(
        resume_ctx
            .and_then(|rc| non_empty_str(rc, "tool"))
            .or_else(|| node.body.pointer("/payload/tool_name").and_then(Value::as_str)),
    );
    let scope = clean(
        resume_ctx
            .and_then(|rc| non_empty_str(rc, "scope_key"))
            .or_else(|| node.body.pointer("/payload/scope").and_then(Value::as_str)),
    );
    let session_id = clean(
        resume_ctx
            .and_then(|rc| non_empty_str(rc, "session_id"))
            .or_else(|| non_empty_str(&node.body, "session_id")),
    );
    let thread_id = clean(
        resume_ctx
            .and_then(|rc| non_empty_str(rc, "thread_id"))
            .or_else(|| non_empty_str(&node.body, "thread_id")),
    );
    let origin_message_id = clean(
        resume_ctx
            .and_then(|rc| non_empty_str(rc, "origin_message_id"))
            .or_else(|| non_empty_str(&node.body, "origin_message_id")),
    );
    let summary = format!(
        "paused permission {decision} ({}): tool={} scope={}",
        node.id,
        tool.as_deref().unwrap_or("-"),
        scope.as_deref().unwrap_or("-"),
    );
    let detail = json!({
        "inbox_id": node.id,
        "status": status.as_str(),
        "decision": decision,
        "resumed": true,
        "tool": tool,
        "scope": scope,
        "session_id": session_id,
        "thread_id": thread_id,
        "origin_message_id": origin_message_id,
        "one_shot": one_shot,
    });
    Ok(Some(ToolAccessResolvedWake {
        agent_target,
        inbox_id: node.id.clone(),
        actor: actor.to_string(),
        summary,
        detail,
        node,
    }))
}
