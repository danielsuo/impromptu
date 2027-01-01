//! Non-blocking Store-backed Inbox broker bridging [`InteractionRequest`] -> [`InteractionDecision`]
//! with `DoorClass` policy routing, schema-checked MCP elicitation, and zero leaked waiters.

use crate::config::validate_runtime_config;
use crate::coordinator::{AgentSessionRecord, NODE_KIND_AGENT_SESSION};
use crate::inbox_decision::{
    build_decision_spec, decode_canonical_answer, encode_canonical_answer,
    is_canonical_decision_body, DECISION_STATUS_ANSWERED,
    DECISION_STATUS_CANCELLED, DECISION_STATUS_OPEN,
    DECISION_STATUS_RESOLVED, DECISION_STATUS_SUPERSEDED, EVENT_DECISION_ANSWERED,
    EVENT_DECISION_APPLIED, EVENT_DECISION_CLOSED, EVENT_DECISION_REQUESTED,
    EVENT_DECISION_RESOLVED, INBOX_STATUS_CANCELLED, INBOX_STATUS_PENDING,
    INBOX_STATUS_RESPONDED,
};
pub use crate::inbox_decision::{
    DECISION_NODE_TAG, DECISION_PACKET_FIELD, DECISION_STATUS_FIELD, INBOX_KIND_DECISION_REQUEST,
};
use crate::permission_policy::{
    classify_shell_permission, is_provably_read_only_shell_command,
    is_workspace_scoped_non_destructive_shell_command, AgentPermissionPolicy, ShellPermissionMatch,
    DECIDED_BY_POLICY_TIMEOUT,
};
use crate::wire::{
    agent_origin, AgentToolPolicy, DoorClass, ElicitationMode, InteractionDecision,
    InteractionPayload, InteractionRequest, InteractionVerdict, PolicyAction, SessionStatus,
};
use impromptu_core::lock_or_recover;
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::state::{
    epoch_now_ms, normalize_tags, Caller, CommitError, CommitOp, Handle, Precondition,
    StoreBackend, StoreBackendExt, StoreSubscription, TypedNode, DEFAULT_STORE_POLL_MS,
    PERMISSION_DENIED_PREFIX,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{oneshot, Notify};
use tokio_util::sync::CancellationToken;

pub const INBOX_NODE_KIND: &str = "inbox";
pub const INBOX_KIND_TOOL_ACCESS_REQUEST: &str = "tool_access_request";
pub const INBOX_KIND_INPUT_REQUEST: &str = "input_request";
pub const INBOX_ATTENTION_DECISION: &str = "decision";
pub const EDGE_KIND_INBOX_RELATES_TO: &str = "relates_to";
const SESSION_CAS_RETRIES: usize = 8;

/// Active waking conversation origin propagated onto Inbox interaction nodes for a turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

impl TurnContext {
    pub fn normalized(self) -> Self {
        let thread_id = self
            .thread_id
            .as_deref()
            .map(str::trim)
            .map(|s| s.strip_prefix("node:").unwrap_or(s).trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let channel = self
            .channel
            .as_deref()
            .map(str::trim)
            .map(|s| s.strip_prefix("channel:").unwrap_or(s).trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Self { thread_id, channel }
    }

    pub fn is_empty(&self) -> bool {
        self.thread_id.is_none() && self.channel.is_none()
    }
}

/// Formats a millisecond duration concisely (`60s` for whole seconds, else `150ms`).
pub fn format_timeout_duration(timeout_ms: u64) -> String {
    if timeout_ms >= 1_000 && timeout_ms.is_multiple_of(1_000) {
        format!("{}s", timeout_ms / 1_000)
    } else {
        format!("{timeout_ms}ms")
    }
}

/// Builds the actionable, non-fatal denial message returned to a model when a permission
/// prompt expires without user approval.
pub fn format_permission_timeout_denial(timeout_ms: u64) -> String {
    let dur = format_timeout_duration(timeout_ms);
    format!(
        "Permission request timed out after {dur} without user approval; tool was not executed. \
         Explain what you were trying to do or ask the user how to proceed."
    )
}

/// Builds a non-fatal structured [`InteractionVerdict::Deny`] decision for a timed-out
/// permission request so peer runtimes reject the single tool call (instead of cancelling
/// the turn) and allow the model to reply to the user.
pub fn permission_timeout_denial_decision(
    interaction_id: &str,
    timeout_ms: u64,
) -> InteractionDecision {
    let mut d = InteractionDecision::deny(
        interaction_id,
        format_permission_timeout_denial(timeout_ms),
    );
    d.decided_by = Some(DECIDED_BY_POLICY_TIMEOUT.into());
    d.content = Some(json!({
        "code": "permission_timeout",
        "timed_out": true,
        "timeout_ms": timeout_ms,
        "executed": false,
    }));
    d
}

fn auto_allow_decision(
    interaction_id: &str,
    policy: AgentPermissionPolicy,
    reason: &str,
) -> InteractionDecision {
    let mut d = InteractionDecision::allow_once(interaction_id);
    d.decided_by = Some(policy.decided_by().into());
    d.reason = Some(reason.into());
    d
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractionContext {
    pub session_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    pub turn_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PendingInteractionInfo {
    pub interaction_id: String,
    pub inbox_node_id: String,
    pub inbox_kind: String,
    pub session_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    pub request: InteractionRequest,
    pub timeout_ms: u64,
    pub created_at_ms: i64,
    #[serde(default)]
    pub deadline_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PolicyEvaluation {
    Immediate(Box<InteractionDecision>),
    RequiresInbox,
}

struct PendingEntry {
    info: PendingInteractionInfo,
    tx: Option<oneshot::Sender<InteractionDecision>>,
    resolving: bool,
    deferred_finish: Option<InteractionDecision>,
    suppress_always_allow: bool,
}

#[derive(Debug, Clone)]
struct ScopedTurnContext {
    turn_id: Option<String>,
    context: TurnContext,
}

#[derive(Default)]
struct BrokerState {
    default_timeout_ms: u64,
    permission_policy: AgentPermissionPolicy,
    pending: BTreeMap<String, PendingEntry>,
    opening: BTreeMap<String, String>,
    always_allow: BTreeMap<String, BTreeSet<String>>,
    turn_contexts: BTreeMap<String, ScopedTurnContext>,
}

struct OpeningGuard {
    state: Arc<Mutex<BrokerState>>,
    interaction_id: String,
    active: bool,
}

impl OpeningGuard {
    fn enter(
        state: &Arc<Mutex<BrokerState>>,
        session_id: &str,
        iid: &str,
    ) -> Result<(Self, u64), String> {
        let mut g = lock_or_recover(state);
        if g.pending.contains_key(iid) || g.opening.contains_key(iid) {
            return Err(format!("duplicate pending interaction '{iid}'"));
        }
        g.opening.insert(iid.to_string(), session_id.to_string());
        let def_ms = g.default_timeout_ms;
        Ok((
            Self {
                state: Arc::clone(state),
                interaction_id: iid.to_string(),
                active: true,
            },
            def_ms,
        ))
    }

    fn finish_with_insert(mut self, entry: PendingEntry) {
        let mut g = lock_or_recover(&self.state);
        g.opening.remove(&self.interaction_id);
        self.active = false;
        g.pending.insert(self.interaction_id.clone(), entry);
    }
}

impl Drop for OpeningGuard {
    fn drop(&mut self) {
        if self.active {
            lock_or_recover(&self.state)
                .opening
                .remove(&self.interaction_id);
            self.active = false;
        }
    }
}

#[derive(Clone)]
pub struct InboxBroker {
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    state: Arc<Mutex<BrokerState>>,
    drain_notify: Arc<Notify>,
}

/// Panic-safe guard ensuring an interaction with `resolving == true` never stays stuck in
/// `BrokerState::pending` if `mark_terminal` unwinds; notifies any `wait_for_session_drained`
/// waiters when the in-flight resolution finishes or aborts.
struct ResolvingGuard {
    state: Arc<Mutex<BrokerState>>,
    drain_notify: Arc<Notify>,
    interaction_id: String,
    active: bool,
}

impl ResolvingGuard {
    fn new(
        state: &Arc<Mutex<BrokerState>>,
        drain_notify: &Arc<Notify>,
        interaction_id: impl Into<String>,
    ) -> Self {
        Self {
            state: Arc::clone(state),
            drain_notify: Arc::clone(drain_notify),
            interaction_id: interaction_id.into(),
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for ResolvingGuard {
    fn drop(&mut self) {
        if self.active {
            let mut g = lock_or_recover(&self.state);
            if let Some(e) = g.pending.get_mut(&self.interaction_id) {
                if e.deferred_finish.is_some() {
                    g.pending.remove(&self.interaction_id);
                } else {
                    e.resolving = false;
                }
            }
            drop(g);
            self.drain_notify.notify_waiters();
        }
    }
}

pub struct PendingInteraction {
    broker: InboxBroker,
    info: PendingInteractionInfo,
    rx: oneshot::Receiver<InteractionDecision>,
    store_sub: StoreSubscription,
    cancel: CancellationToken,
}

impl InboxBroker {
    pub fn new(
        store: impl crate::IntoStoreBackend,
        caller: Caller,
        default_timeout_ms: u64,
    ) -> Self {
        let store = store.into_store_backend();
        let s = BrokerState {
            default_timeout_ms: default_timeout_ms.max(1),
            ..Default::default()
        };
        Self {
            store,
            caller,
            state: Arc::new(Mutex::new(s)),
            drain_notify: Arc::new(Notify::new()),
        }
    }
    pub fn set_default_timeout_ms(&self, ms: u64) {
        lock_or_recover(&self.state).default_timeout_ms = ms.max(1);
    }
    pub fn default_timeout_ms(&self) -> u64 {
        lock_or_recover(&self.state).default_timeout_ms
    }
    pub fn set_permission_policy(&self, policy: AgentPermissionPolicy) {
        lock_or_recover(&self.state).permission_policy = policy;
    }
    pub fn permission_policy(&self) -> AgentPermissionPolicy {
        lock_or_recover(&self.state).permission_policy
    }
    /// Associates the active waking [`TurnContext`] (`thread_id`, `channel`) with `sid`
    /// (scoped to `turn_id` when supplied) so both peer-runtime and loopback-MCP permission
    /// prompts opened during the turn carry the exact conversation origin.
    pub fn set_session_turn_context(&self, sid: &str, turn_id: Option<&str>, ctx: TurnContext) {
        let norm = ctx.normalized();
        let mut g = lock_or_recover(&self.state);
        if norm.is_empty() {
            g.turn_contexts.remove(sid);
        } else {
            g.turn_contexts.insert(
                sid.to_string(),
                ScopedTurnContext {
                    turn_id: turn_id
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    context: norm,
                },
            );
        }
    }
    /// Clears `sid`'s active [`TurnContext`] when `turn_id` is `None` or matches the stored turn.
    pub fn clear_session_turn_context(&self, sid: &str, turn_id: Option<&str>) {
        let mut g = lock_or_recover(&self.state);
        let should_remove = match (turn_id, g.turn_contexts.get(sid)) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(tid), Some(entry)) => entry.turn_id.as_deref() == Some(tid.trim()),
        };
        if should_remove {
            g.turn_contexts.remove(sid);
        }
    }
    /// Returns `sid`'s active [`TurnContext`] if compatible with `turn_id`.
    pub fn session_turn_context(&self, sid: &str, turn_id: Option<&str>) -> TurnContext {
        let g = lock_or_recover(&self.state);
        let Some(entry) = g.turn_contexts.get(sid) else {
            return TurnContext::default();
        };
        match (
            turn_id.map(str::trim).filter(|s| !s.is_empty()),
            entry.turn_id.as_deref(),
        ) {
            (Some(req_tid), Some(stored_tid)) if req_tid != stored_tid => TurnContext::default(),
            _ => entry.context.clone(),
        }
    }
    pub(crate) fn is_remote_rpc(&self) -> bool {
        self.store.is_remote_rpc()
    }
    pub fn pending_count(&self) -> usize {
        lock_or_recover(&self.state).pending.len()
    }
    pub fn list_pending(&self) -> Vec<PendingInteractionInfo> {
        lock_or_recover(&self.state)
            .pending
            .values()
            .map(|e| e.info.clone())
            .collect()
    }
    pub fn pending_for_session(&self, sid: &str) -> Vec<PendingInteractionInfo> {
        lock_or_recover(&self.state)
            .pending
            .values()
            .filter(|e| e.info.session_id == sid)
            .map(|e| e.info.clone())
            .collect()
    }
    /// Returns `true` when `sid` has at least one pending or in-flight opening interaction.
    pub fn has_active_for_session(&self, sid: &str) -> bool {
        let g = lock_or_recover(&self.state);
        g.opening.values().any(|s| s == sid)
            || g.pending.values().any(|e| e.info.session_id == sid)
    }

    pub(crate) fn pending_session_target(&self, iid: &str) -> Option<(String, Option<String>)> {
        lock_or_recover(&self.state)
            .pending
            .get(iid)
            .map(|e| (e.info.session_id.clone(), e.info.turn_id.clone()))
    }

    pub fn evaluate_policy(
        &self,
        sid: &str,
        policy: &AgentToolPolicy,
        req: &InteractionRequest,
    ) -> PolicyEvaluation {
        self.evaluate_policy_in_workspace(sid, policy, req, None)
    }

    pub fn evaluate_policy_in_workspace(
        &self,
        sid: &str,
        policy: &AgentToolPolicy,
        req: &InteractionRequest,
        workspace_root: Option<&Path>,
    ) -> PolicyEvaluation {
        let InteractionPayload::Permission {
            tool_name,
            door,
            scope,
            input_preview,
            ..
        } = &req.payload
        else {
            return PolicyEvaluation::RequiresInbox;
        };
        if policy.denied_tools.iter().any(|t| t == tool_name) {
            return PolicyEvaluation::Immediate(Box::new(InteractionDecision::deny(
                &req.interaction_id,
                format!("tool '{tool_name}' denied"),
            )));
        }
        if policy.always_ask_tools.iter().any(|t| t == tool_name) {
            return PolicyEvaluation::RequiresInbox;
        }
        let door_action = policy.action_for_door(*door);
        if door_action == PolicyAction::Deny {
            return PolicyEvaluation::Immediate(Box::new(InteractionDecision::deny(
                &req.interaction_id,
                format!("tool '{tool_name}' ({door:?}) denied"),
            )));
        }
        let (perm_policy, has_session_allow) = {
            let g = lock_or_recover(&self.state);
            let allowed = *door != DoorClass::OneWay
                && g.always_allow
                    .get(sid)
                    .is_some_and(|s| s.contains(&scope_key(tool_name, scope.as_deref())));
            (g.permission_policy, allowed)
        };
        match classify_shell_permission(tool_name, scope.as_deref(), input_preview) {
            ShellPermissionMatch::Shell(inv) => match perm_policy {
                AgentPermissionPolicy::AlwaysAsk => PolicyEvaluation::RequiresInbox,
                AgentPermissionPolicy::AutoAllowReadOnly => {
                    if policy.read_only == PolicyAction::Allow
                        && is_provably_read_only_shell_command(&inv.command)
                    {
                        PolicyEvaluation::Immediate(Box::new(auto_allow_decision(
                            &req.interaction_id,
                            perm_policy,
                            "auto-allowed provably read-only shell command",
                        )))
                    } else if has_session_allow {
                        PolicyEvaluation::Immediate(Box::new(InteractionDecision::allow_once(
                            &req.interaction_id,
                        )))
                    } else {
                        PolicyEvaluation::RequiresInbox
                    }
                }
                AgentPermissionPolicy::AutoAllowInWorkspace => {
                    let is_ro = is_provably_read_only_shell_command(&inv.command);
                    if is_ro && policy.read_only == PolicyAction::Allow {
                        PolicyEvaluation::Immediate(Box::new(auto_allow_decision(
                            &req.interaction_id,
                            perm_policy,
                            "auto-allowed provably read-only shell command",
                        )))
                    } else if !is_ro
                        && policy.read_only == PolicyAction::Allow
                        && policy.two_way != PolicyAction::Deny
                        && workspace_root.is_some_and(|ws| {
                            is_workspace_scoped_non_destructive_shell_command(
                                &inv.command,
                                inv.cwd.as_deref().map(Path::new),
                                ws,
                            )
                        })
                    {
                        PolicyEvaluation::Immediate(Box::new(auto_allow_decision(
                            &req.interaction_id,
                            perm_policy,
                            "auto-allowed workspace-scoped non-destructive shell command",
                        )))
                    } else if has_session_allow {
                        PolicyEvaluation::Immediate(Box::new(InteractionDecision::allow_once(
                            &req.interaction_id,
                        )))
                    } else {
                        PolicyEvaluation::RequiresInbox
                    }
                }
            },
            ShellPermissionMatch::ShellUnparseable => {
                if perm_policy != AgentPermissionPolicy::AlwaysAsk && has_session_allow {
                    PolicyEvaluation::Immediate(Box::new(InteractionDecision::allow_once(
                        &req.interaction_id,
                    )))
                } else {
                    PolicyEvaluation::RequiresInbox
                }
            }
            ShellPermissionMatch::NotShell => {
                if has_session_allow {
                    return PolicyEvaluation::Immediate(Box::new(InteractionDecision::allow_once(
                        &req.interaction_id,
                    )));
                }
                match door_action {
                    PolicyAction::Allow => PolicyEvaluation::Immediate(Box::new(
                        InteractionDecision::allow_once(&req.interaction_id),
                    )),
                    PolicyAction::Deny => PolicyEvaluation::Immediate(Box::new(
                        InteractionDecision::deny(
                            &req.interaction_id,
                            format!("tool '{tool_name}' ({door:?}) denied"),
                        ),
                    )),
                    PolicyAction::Ask => PolicyEvaluation::RequiresInbox,
                }
            }
        }
    }

    pub fn open(
        &self,
        ctx: InteractionContext,
        request: InteractionRequest,
        cancel: CancellationToken,
    ) -> Result<PendingInteraction, String> {
        let iid = request.interaction_id.trim().to_string();
        if iid.is_empty() || request.title.trim().is_empty() {
            return Err("interaction_id and title must not be empty".into());
        }
        if matches!(&request.payload, InteractionPayload::Question { questions } if questions.is_empty())
        {
            return Err(format!(
                "question interaction '{iid}' must have >= 1 question"
            ));
        }
        let (opening_guard, def_ms) = OpeningGuard::enter(&self.state, &ctx.session_id, &iid)?;
        // Bound permission approval waits by the coordinator's `default_timeout_ms` so longer
        // peer-runtime hints (e.g. ACP's 300s safety deadline) cannot bypass the 60s default or
        // race our non-fatal denial reply with a runtime-side `cancelled` outcome.
        let timeout_ms = if matches!(&request.payload, InteractionPayload::Permission { .. }) {
            request.timeout_ms.map_or(def_ms, |ms| ms.min(def_ms))
        } else {
            request.timeout_ms.unwrap_or(def_ms)
        }
        .max(1);
        let inbox_kind = INBOX_KIND_DECISION_REQUEST;
        let spec = build_decision_spec(&ctx, &request, timeout_ms);
        let inbox_node_id = format!("inbox-{}-{iid}", ctx.session_id);
        let now = epoch_now_ms();
        let deadline_ms = now.saturating_add(i64::try_from(timeout_ms).unwrap_or(i64::MAX));
        let turn_ctx = self.session_turn_context(&ctx.session_id, ctx.turn_id.as_deref());
        let store_sub = self
            .store
            .subscribe(&[Handle::Node(inbox_node_id.clone())]);
        let pval = redact_json(&serde_json::to_value(&request.payload).map_err(|e| e.to_string())?);
        let inbox_tags = normalize_tags(&[
            INBOX_NODE_KIND.into(),
            DECISION_NODE_TAG.into(),
            format!("inbox_kind:{inbox_kind}"),
            format!("status:{INBOX_STATUS_PENDING}"),
            format!("attention:{INBOX_ATTENTION_DECISION}"),
            format!("agent_session:{}", ctx.session_id),
            format!("runtime:{}", ctx.runtime_id),
        ])?;
        let mut base_inbox_body = json!({
            "inbox_kind": inbox_kind,
            "status": INBOX_STATUS_PENDING,
            "attention_reason": INBOX_ATTENTION_DECISION,
            "blocked_kind": spec.blocked_kind,
            "request_id": inbox_node_id,
            "decision_kind": spec.decision_kind,
            "title": spec.headline,
            "prompt": spec.headline,
            "context": spec.context,
            "principal": self.caller.principal,
            "requested_by": self.caller.principal,
            "created_at": now,
            DECISION_PACKET_FIELD: spec.packet,
            DECISION_STATUS_FIELD: DECISION_STATUS_OPEN,
            "target_ref": ctx.session_id,
            "interaction_id": iid,
            "session_id": ctx.session_id,
            "agent_id": ctx.agent_id,
            "runtime_id": ctx.runtime_id,
            "origin": agent_origin(&ctx.runtime_id),
            "turn_id": ctx.turn_id,
            "timeout_ms": timeout_ms,
            "created_at_ms": now,
            "deadline_ms": deadline_ms,
            "updated_at_ms": now,
            "payload": pval,
            "metadata": {
                "interaction_id": iid,
                "interaction_kind": spec.interaction_kind,
                "session_id": ctx.session_id,
                "agent_id": ctx.agent_id,
                "runtime_id": ctx.runtime_id,
            },
        });
        if let (Some(opts), Some(obj)) = (spec.options, base_inbox_body.as_object_mut()) {
            obj.insert("options".into(), opts);
        }
        let mut resolved_thread_id = turn_ctx.thread_id.clone();
        let resolved_channel = turn_ctx.channel.clone();
        for attempt in 0..SESSION_CAS_RETRIES {
            let mut preconditions = vec![Precondition::NodeVersion {
                id: inbox_node_id.clone(),
                expected: 0,
            }];
            let mut inbox_body = base_inbox_body.clone();
            let mut session_op = None;
            let mut bundled_session = false;
            let mut attempt_thread_id = turn_ctx.thread_id.clone();
            if let Some(session_node) = self
                .store
                .node_get(&ctx.session_id)?
                .filter(|n| !n.deleted && n.has_tag(NODE_KIND_AGENT_SESSION))
            {
                let mut rec = AgentSessionRecord::from_node(&session_node)?;
                if let Some(obj) = inbox_body.as_object_mut() {
                    if let Some(tid) = rec
                        .task_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        obj.insert("task_id".into(), tid.into());
                    }
                    if attempt_thread_id.is_none() {
                        attempt_thread_id = rec
                            .thread_id
                            .as_deref()
                            .map(str::trim)
                            .map(|s| s.strip_prefix("node:").unwrap_or(s).trim())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                    }
                }
                if matches!(
                    rec.status,
                    SessionStatus::Running | SessionStatus::WaitingInteraction
                ) {
                    rec.status = SessionStatus::WaitingInteraction;
                    rec.updated_at_ms = epoch_now_ms();
                    let mut tags = vec![NODE_KIND_AGENT_SESSION.into()];
                    tags.extend(rec.extra_tags());
                    preconditions.push(Precondition::NodeVersion {
                        id: ctx.session_id.clone(),
                        expected: session_node.version,
                    });
                    session_op = Some(CommitOp::PutNode {
                        id: Some(ctx.session_id.clone()),
                        tags,
                        owner: session_node.owner,
                        body: rec.to_body()?,
                    });
                    bundled_session = true;
                }
            }
            if let Some(obj) = inbox_body.as_object_mut() {
                if let Some(ref th) = attempt_thread_id {
                    obj.insert("thread_id".into(), th.clone().into());
                }
                if let Some(ref ch) = resolved_channel {
                    obj.insert("channel".into(), ch.clone().into());
                }
                if let Some(meta) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
                    if let Some(ref th) = attempt_thread_id {
                        meta.insert("thread_id".into(), th.clone().into());
                    }
                    if let Some(ref ch) = resolved_channel {
                        meta.insert("channel".into(), ch.clone().into());
                    }
                }
            }
            let mut ev_payload = inbox_body.clone();
            if let Some(ev_obj) = ev_payload.as_object_mut() {
                ev_obj.insert("node_id".into(), inbox_node_id.clone().into());
                ev_obj.insert(
                    "handles".into(),
                    json!([
                        "role:human",
                        self.caller.principal,
                        format!("node:{inbox_node_id}")
                    ]),
                );
            }
            let attempt_tags = if let Some(ref th) = attempt_thread_id {
                let mut with_thread = inbox_tags.clone();
                with_thread.push(format!("thread:{th}"));
                normalize_tags(&with_thread).unwrap_or_else(|_| inbox_tags.clone())
            } else {
                inbox_tags.clone()
            };
            let mut ops = vec![
                CommitOp::PutNode {
                    id: Some(inbox_node_id.clone()),
                    owner: self.caller.principal.clone(),
                    tags: attempt_tags,
                    body: inbox_body,
                },
                CommitOp::PutEdge {
                    actor: self.caller.principal.clone(),
                    src: inbox_node_id.clone(),
                    dst: Handle::Node(ctx.session_id.clone()),
                    kind: Some(EDGE_KIND_INBOX_RELATES_TO.into()),
                },
                CommitOp::EmitEvent {
                    kind: EVENT_DECISION_REQUESTED.into(),
                    actor: self.caller.principal.clone(),
                    target: inbox_node_id.clone(),
                    payload: ev_payload,
                },
            ];
            if let Some(op) = session_op {
                ops.push(op);
            }
            match self.store.commit_as(&self.caller, &preconditions, &ops) {
                Ok(_) => {
                    resolved_thread_id = attempt_thread_id;
                    break;
                }
                Err(CommitError::PreconditionFailed(e)) => {
                    if bundled_session
                        && attempt + 1 < SESSION_CAS_RETRIES
                        && self
                            .store
                            .node_get(&inbox_node_id)?
                            .filter(|n| !n.deleted)
                            .is_none()
                    {
                        continue;
                    }
                    return Err(format!("commit inbox '{inbox_node_id}': {e}"));
                }
                Err(e) => return Err(format!("commit inbox '{inbox_node_id}': {e}")),
            }
        }
        let info = PendingInteractionInfo {
            interaction_id: iid.clone(),
            inbox_node_id,
            inbox_kind: inbox_kind.into(),
            session_id: ctx.session_id,
            agent_id: ctx.agent_id,
            runtime_id: ctx.runtime_id,
            turn_id: ctx.turn_id,
            thread_id: resolved_thread_id,
            channel: resolved_channel,
            request,
            timeout_ms,
            created_at_ms: now,
            deadline_ms,
        };
        let (tx, rx) = oneshot::channel();
        opening_guard.finish_with_insert(PendingEntry {
            info: info.clone(),
            tx: Some(tx),
            resolving: false,
            deferred_finish: None,
            suppress_always_allow: false,
        });
        Ok(PendingInteraction {
            broker: self.clone(),
            info,
            rx,
            store_sub,
            cancel,
        })
    }

    pub fn resolve(
        &self,
        iid: &str,
        d: InteractionDecision,
    ) -> Result<PendingInteractionInfo, String> {
        self.resolve_as(&self.caller, iid, d)
    }

    /// Resolves a pending interaction by committing its terminal inbox update as `caller`.
    ///
    /// Commits to the Store before removing the pending waiter or recording a session-scoped
    /// `AlwaysAllow` grant, so rejected commits (for example unauthorized or spoofed callers)
    /// leave the interaction pending and never leak grants or drop waiters.
    pub fn resolve_as(
        &self,
        caller: &Caller,
        iid: &str,
        mut d: InteractionDecision,
    ) -> Result<PendingInteractionInfo, String> {
        d.interaction_id = iid.into();
        let req = lock_or_recover(&self.state)
            .pending
            .get(iid)
            .map(|e| e.info.request.clone())
            .ok_or_else(|| format!("unknown or resolved interaction '{iid}'"))?;
        validate_decision(&req, &d)?;
        let info = {
            let mut g = lock_or_recover(&self.state);
            let e = g
                .pending
                .get_mut(iid)
                .ok_or_else(|| format!("interaction '{iid}' already resolved"))?;
            if e.resolving {
                return Err(format!(
                    "interaction '{iid}' resolution already in progress"
                ));
            }
            e.resolving = true;
            e.info.clone()
        };
        let mut guard = ResolvingGuard::new(&self.state, &self.drain_notify, iid);
        if let Err(err) = self.mark_terminal(caller, &info, &d, false) {
            let deferred = {
                let mut g = lock_or_recover(&self.state);
                if let Some(e) = g.pending.get_mut(iid) {
                    if let Some(pending_finish) = e.deferred_finish.take() {
                        // Keep `resolving = true` while we complete the deferred cancel/timeout
                        // so no concurrent caller observes a half-torn-down entry.
                        Some(pending_finish)
                    } else {
                        e.resolving = false;
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(pending_finish) = deferred {
                let _ = self.mark_terminal(&self.caller, &info, &pending_finish, true);
                let tx = lock_or_recover(&self.state)
                    .pending
                    .remove(iid)
                    .and_then(|mut e| e.tx.take());
                guard.disarm();
                self.drain_notify.notify_waiters();
                if let Some(tx) = tx {
                    let _ = tx.send(pending_finish);
                }
                return Err(err);
            }
            guard.disarm();
            self.drain_notify.notify_waiters();
            // Re-check after clearing `resolving` so an external terminal commit whose
            // subscription wakeup saw `resolving == true` is never missed by the waiter.
            if let Some(ed) = self.read_external_decision(&info) {
                let ext_tx = {
                    let mut g = lock_or_recover(&self.state);
                    if g.pending.get(iid).is_some_and(|e| !e.resolving) {
                        let mut entry = g.pending.remove(iid);
                        record_always_allow_if_eligible(&mut g, entry.as_ref(), &info, &ed);
                        entry.as_mut().and_then(|e| e.tx.take())
                    } else {
                        None
                    }
                };
                if let Some(tx) = ext_tx {
                    self.drain_notify.notify_waiters();
                    let _ = tx.send(ed);
                }
            }
            return Err(err);
        }
        let tx = {
            let mut g = lock_or_recover(&self.state);
            let mut entry = g.pending.remove(iid);
            record_always_allow_if_eligible(&mut g, entry.as_ref(), &info, &d);
            entry.as_mut().and_then(|e| e.tx.take())
        };
        guard.disarm();
        self.drain_notify.notify_waiters();
        if let Some(tx) = tx {
            let _ = tx.send(d);
        }
        Ok(info)
    }

    /// Atomically cancels every pending interaction for `sid` (fail-closed, zero leaked waiters)
    /// while preserving session-scoped `AlwaysAllow` grants across subsequent turns.
    pub fn cancel_pending_for_session(&self, sid: &str, reason: &str) -> Result<usize, String> {
        self.drain_session(sid, reason, false)
    }

    /// Tears down all session-scoped broker state for `sid`: clears session `AlwaysAllow` grants
    /// and atomically cancels every pending interaction (fail-closed, zero leaked waiters).
    pub fn cancel_session(&self, sid: &str, reason: &str) -> Result<usize, String> {
        self.drain_session(sid, reason, true)
    }

    /// Awaits completion of any in-flight `resolving` interactions for `sid` (for example a
    /// `finish_pending_async` or `resolve_as` commit still finishing when `drain_session` ran).
    ///
    /// Waits strictly on the entries that were already `resolving` for `sid` when called, so a
    /// concurrent future interaction on another turn can never starve this waiter.
    pub(crate) async fn wait_for_session_drained(&self, sid: &str) {
        let tracked: Vec<String> = {
            let g = lock_or_recover(&self.state);
            g.pending
                .values()
                .filter(|e| e.info.session_id == sid && e.resolving)
                .map(|e| e.info.interaction_id.clone())
                .collect()
        };
        if tracked.is_empty() {
            return;
        }
        loop {
            let notified = self.drain_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let still_resolving = {
                let g = lock_or_recover(&self.state);
                tracked
                    .iter()
                    .any(|iid| g.pending.get(iid).is_some_and(|e| e.resolving))
            };
            if !still_resolving {
                return;
            }
            notified.await;
        }
    }

    fn drain_session(
        &self,
        sid: &str,
        reason: &str,
        clear_always_allow: bool,
    ) -> Result<usize, String> {
        let mut to_commit: Vec<(PendingInteractionInfo, InteractionDecision, ResolvingGuard)> =
            Vec::new();
        let mut immediate_notify: Vec<(oneshot::Sender<InteractionDecision>, InteractionDecision)> =
            Vec::new();
        let mut n = 0usize;
        {
            let mut g = lock_or_recover(&self.state);
            if clear_always_allow {
                g.always_allow.remove(sid);
                g.turn_contexts.remove(sid);
            }
            for e in g.pending.values_mut() {
                if e.info.session_id != sid {
                    continue;
                }
                n += 1;
                let d = InteractionDecision::cancelled(&e.info.interaction_id, reason);
                if e.resolving {
                    if clear_always_allow {
                        e.suppress_always_allow = true;
                    }
                    if e.deferred_finish.is_none() {
                        e.deferred_finish = Some(d.clone());
                    }
                    if let Some(tx) = e.tx.take() {
                        immediate_notify.push((tx, d));
                    }
                } else {
                    e.resolving = true;
                    let guard =
                        ResolvingGuard::new(&self.state, &self.drain_notify, &e.info.interaction_id);
                    to_commit.push((e.info.clone(), d, guard));
                }
            }
        }
        for (tx, d) in immediate_notify {
            let _ = tx.send(d);
        }
        let mut first_err: Option<String> = None;
        for (info, d, mut guard) in to_commit {
            if let Err(err) = self.mark_terminal(&self.caller, &info, &d, true) {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
            let tx = lock_or_recover(&self.state)
                .pending
                .remove(&info.interaction_id)
                .and_then(|mut e| e.tx.take());
            guard.disarm();
            self.drain_notify.notify_waiters();
            if let Some(tx) = tx {
                let _ = tx.send(d);
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(n)
    }

    fn claim_finish_pending(&self, info: &PendingInteractionInfo, d: &InteractionDecision) -> bool {
        let mut g = lock_or_recover(&self.state);
        let Some(e) = g.pending.get_mut(&info.interaction_id) else {
            return false;
        };
        if e.resolving {
            // Another resolution commit (`resolve_as` or an earlier `finish_pending`) is in
            // flight. Record this terminal fallback so if `resolve_as` fails (e.g. an
            // unauthorized caller), it completes teardown without leaking the waiter; if
            // `resolve_as` succeeds, it drops the entry and wins cleanly.
            if e.deferred_finish.is_none() {
                e.deferred_finish = Some(d.clone());
            }
            return false;
        }
        e.resolving = true;
        true
    }

    fn complete_finish_pending(
        &self,
        info: &PendingInteractionInfo,
        d: &InteractionDecision,
    ) -> bool {
        let mut guard = ResolvingGuard::new(&self.state, &self.drain_notify, &info.interaction_id);
        let _ = self.mark_terminal(&self.caller, info, d, true);
        let removed = lock_or_recover(&self.state)
            .pending
            .remove(&info.interaction_id)
            .is_some();
        guard.disarm();
        self.drain_notify.notify_waiters();
        removed
    }

    fn finish_pending(&self, info: &PendingInteractionInfo, d: &InteractionDecision) -> bool {
        if !self.claim_finish_pending(info, d) {
            return false;
        }
        self.complete_finish_pending(info, d)
    }

    async fn finish_pending_async(
        &self,
        info: &PendingInteractionInfo,
        d: &InteractionDecision,
    ) -> bool {
        if !self.claim_finish_pending(info, d) {
            return false;
        }
        let broker = self.clone();
        let iid = info.interaction_id.clone();
        let info = info.clone();
        let d = d.clone();
        match tokio::task::spawn_blocking(move || broker.complete_finish_pending(&info, &d)).await {
            Ok(done) => done,
            Err(_) => {
                let removed = lock_or_recover(&self.state).pending.remove(&iid).is_some();
                self.drain_notify.notify_waiters();
                removed
            }
        }
    }

    async fn external_decision_async(
        &self,
        info: &PendingInteractionInfo,
    ) -> Option<InteractionDecision> {
        let broker = self.clone();
        let info = info.clone();
        tokio::task::spawn_blocking(move || broker.external_decision(&info))
            .await
            .unwrap_or(None)
    }

    fn read_external_decision(&self, info: &PendingInteractionInfo) -> Option<InteractionDecision> {
        let node = self.store.node_get(&info.inbox_node_id).ok().flatten()?;
        if node.deleted {
            return Some(InteractionDecision::cancelled(
                &info.interaction_id,
                "inbox_deleted",
            ));
        }
        let status = node
            .body
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(INBOX_STATUS_PENDING))?;
        let decision_status = node
            .body
            .get(DECISION_STATUS_FIELD)
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase());
        let close_reason = |fallback: &'static str| {
            node.body
                .get("close_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(fallback)
        };
        if matches!(
            decision_status.as_deref(),
            Some(DECISION_STATUS_CANCELLED | "canceled")
        ) {
            if node.body.get("timed_out").and_then(Value::as_bool) == Some(true) {
                return Some(InteractionDecision::timed_out(
                    &info.interaction_id,
                    info.timeout_ms,
                ));
            }
            return Some(InteractionDecision::cancelled(
                &info.interaction_id,
                close_reason("decision_cancelled"),
            ));
        }
        if decision_status.as_deref() == Some(DECISION_STATUS_SUPERSEDED) {
            return Some(InteractionDecision::cancelled(
                &info.interaction_id,
                close_reason("decision_superseded"),
            ));
        }
        let explicit = node
            .body
            .get("decision")
            .and_then(|v| serde_json::from_value::<InteractionDecision>(v.clone()).ok())
            .filter(|d| validate_decision(&info.request, d).is_ok());
        if let Some(d) = explicit {
            return Some(d);
        }
        if matches!(
            decision_status.as_deref(),
            Some(DECISION_STATUS_ANSWERED | DECISION_STATUS_RESOLVED)
        ) {
            if let Some(d) = decode_canonical_answer(&info.request, &node.body) {
                return Some(d);
            }
        }
        let d = match status {
            INBOX_STATUS_CANCELLED | "canceled" => {
                InteractionDecision::cancelled(&info.interaction_id, close_reason("inbox_cancelled"))
            }
            "expired" => InteractionDecision::timed_out(&info.interaction_id, info.timeout_ms),
            _ => InteractionDecision::deny(&info.interaction_id, format!("inbox_{status}")),
        };
        Some(d)
    }

    fn external_decision(&self, info: &PendingInteractionInfo) -> Option<InteractionDecision> {
        let d = self.read_external_decision(info)?;
        let removed = {
            let mut g = lock_or_recover(&self.state);
            if g.pending
                .get(&info.interaction_id)
                .is_some_and(|e| e.resolving)
            {
                return None;
            }
            let entry = g.pending.remove(&info.interaction_id);
            record_always_allow_if_eligible(&mut g, entry.as_ref(), info, &d);
            entry.map(|_| d)
        };
        if removed.is_some() {
            self.drain_notify.notify_waiters();
        }
        removed
    }

    /// Advances an `answered` canonical `decision:v1` node to `resolved` (`decision.applied`)
    /// after the waiting agent has received the decision, leaving the human response envelope
    /// and `discussion_thread_id` untouched and clearing any stale `attention:*` tags (wait tags
    /// are reconciled by the swarm waiting hook).
    pub(crate) fn mark_applied(&self, node_id: &str) -> Result<(), String> {
        for _ in 0..SESSION_CAS_RETRIES {
            let Some(n) = self.store.node_get(node_id)?.filter(|n| !n.deleted) else {
                return Ok(());
            };
            if !is_canonical_decision_body(&n.body) {
                return Ok(());
            }
            let inbox_st = n.body.get("status").and_then(Value::as_str).map(str::trim);
            let dec_st = n
                .body
                .get(DECISION_STATUS_FIELD)
                .and_then(Value::as_str)
                .map(str::trim);
            if !inbox_st.is_some_and(|s| s.eq_ignore_ascii_case(INBOX_STATUS_RESPONDED))
                || !dec_st.is_some_and(|s| s.eq_ignore_ascii_case(DECISION_STATUS_ANSWERED))
            {
                return Ok(());
            }
            let now = epoch_now_ms().max(1);
            let actor = self.caller.principal.clone();
            let raw_tags: Vec<String> = n
                .tags
                .iter()
                .filter(|t| !t.starts_with("attention:"))
                .cloned()
                .collect();
            let tags = normalize_tags(&raw_tags)?;
            let mut body = n.body;
            if let Some(m) = body.as_object_mut() {
                m.insert(DECISION_STATUS_FIELD.into(), DECISION_STATUS_RESOLVED.into());
                m.insert("decision_resolved_at_ms".into(), now.into());
                m.insert("decision_resolved_by".into(), actor.clone().into());
                m.insert("updated_at_ms".into(), now.into());
            }
            let ops = [
                CommitOp::PutNode {
                    id: Some(node_id.into()),
                    tags,
                    owner: n.owner,
                    body,
                },
                CommitOp::EmitEvent {
                    kind: EVENT_DECISION_APPLIED.into(),
                    actor: actor.clone(),
                    target: node_id.into(),
                    payload: json!({
                        "node_id": node_id,
                        "request_id": node_id,
                        "status": INBOX_STATUS_RESPONDED,
                        "prev_decision_status": DECISION_STATUS_ANSWERED,
                        "decision_status": DECISION_STATUS_RESOLVED,
                        "actor": actor,
                        "at_ms": now,
                        "handles": [format!("node:{node_id}")],
                    }),
                },
            ];
            match self.store.commit_as(
                &self.caller,
                &[Precondition::NodeVersion {
                    id: node_id.into(),
                    expected: n.version,
                }],
                &ops,
            ) {
                Ok(_) => return Ok(()),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(e) => return Err(format!("mark decision '{node_id}' applied: {e}")),
            }
        }
        Err(format!("CAS contention marking decision '{node_id}' applied"))
    }

    fn mark_terminal(
        &self,
        caller: &Caller,
        info: &PendingInteractionInfo,
        d: &InteractionDecision,
        allow_already_terminal: bool,
    ) -> Result<(), String> {
        let node_id = info.inbox_node_id.as_str();
        let is_timeout = d.verdict == InteractionVerdict::Timeout;
        let is_close = is_timeout || d.verdict == InteractionVerdict::Cancel;
        let resolution_payload = if is_close {
            None
        } else {
            let dv = redact_json(&serde_json::to_value(d).map_err(|e| e.to_string())?);
            let resp_val = canonical_response_value(d, &dv)?;
            Some((dv, json!({ "value": resp_val, "parts": [] })))
        };
        let close_reason = is_close
            .then(|| {
                d.reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(redact_secrets)
            })
            .flatten();
        for _ in 0..SESSION_CAS_RETRIES {
            let Some(n) = self.store.node_get(node_id)?.filter(|n| !n.deleted) else {
                return if allow_already_terminal {
                    Ok(())
                } else {
                    Err(format!("inbox item '{node_id}' not found"))
                };
            };
            if let Some(cur) = n
                .body
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| n.tag_value("status:"))
            {
                if cur != INBOX_STATUS_PENDING {
                    return if allow_already_terminal {
                        Ok(())
                    } else {
                        Err(format!("inbox item '{node_id}' is already {cur}"))
                    };
                }
            }
            let is_canonical = is_canonical_decision_body(&n.body);
            let st = if is_canonical {
                if is_close {
                    INBOX_STATUS_CANCELLED
                } else {
                    INBOX_STATUS_RESPONDED
                }
            } else {
                d.verdict.inbox_status()
            };
            let mut raw_tags: Vec<String> = n
                .tags
                .iter()
                .filter(|t| !t.starts_with("status:") && !t.starts_with("attention:"))
                .cloned()
                .collect();
            raw_tags.push(format!("status:{st}"));
            if is_canonical && !raw_tags.iter().any(|t| t == DECISION_NODE_TAG) {
                raw_tags.push(DECISION_NODE_TAG.into());
            }
            let tags = normalize_tags(&raw_tags)?;
            let now = epoch_now_ms().max(1);
            let actor = caller.principal.clone();
            let prev_dec_status = n
                .body
                .get(DECISION_STATUS_FIELD)
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DECISION_STATUS_OPEN.to_string());
            let mut body = n.body;
            let mut events = Vec::new();
            if is_canonical {
                let mut handles = vec![format!("node:{node_id}"), actor.clone()];
                if !n.owner.trim().is_empty() && n.owner != actor {
                    handles.push(n.owner.clone());
                }
                if let Some((ref dv, ref resp)) = resolution_payload {
                    let encoded = encode_canonical_answer(&info.request, &body, d);
                    if let Some(m) = body.as_object_mut() {
                        m.insert("status".into(), st.into());
                        m.insert(DECISION_STATUS_FIELD.into(), DECISION_STATUS_ANSWERED.into());
                        match &encoded.chosen_option_id {
                            Some(oid) => {
                                m.insert("chosen_option_id".into(), oid.clone().into());
                            }
                            None => {
                                m.remove("chosen_option_id");
                            }
                        }
                        match &encoded.answer_text {
                            Some(txt) => {
                                m.insert("answer_text".into(), txt.clone().into());
                            }
                            None => {
                                m.remove("answer_text");
                            }
                        }
                        m.insert("answered_at_ms".into(), now.into());
                        m.insert("answered_by".into(), actor.clone().into());
                        m.insert("answer".into(), encoded.legacy_answer.clone().into());
                        m.insert("resolved_by".into(), actor.clone().into());
                        m.insert("resolved_at".into(), now.into());
                        m.insert("decision".into(), dv.clone());
                        m.insert("response".into(), resp.clone());
                        m.insert("updated_at_ms".into(), now.into());
                    }
                    let mut answered_ev = json!({
                        "node_id": node_id,
                        "request_id": node_id,
                        "status": st,
                        "prev_decision_status": prev_dec_status,
                        "decision_status": DECISION_STATUS_ANSWERED,
                        "actor": actor,
                        "at_ms": now,
                        "handles": handles,
                    });
                    if let Some(ref oid) = encoded.chosen_option_id {
                        answered_ev["chosen_option_id"] = oid.clone().into();
                    }
                    if let Some(ref txt) = encoded.answer_text {
                        answered_ev["answer_text"] = txt.clone().into();
                    }
                    events.push(CommitOp::EmitEvent {
                        kind: EVENT_DECISION_ANSWERED.into(),
                        actor: actor.clone(),
                        target: node_id.into(),
                        payload: answered_ev,
                    });
                    events.push(CommitOp::EmitEvent {
                        kind: EVENT_DECISION_RESOLVED.into(),
                        actor: actor.clone(),
                        target: node_id.into(),
                        payload: json!({
                            "node_id": node_id,
                            "request_id": node_id,
                            "status": st,
                            "decision_status": DECISION_STATUS_ANSWERED,
                            "cancelled": false,
                            "answer": encoded.legacy_answer,
                            "response": resp,
                            "chosen_option_id": encoded.chosen_option_id,
                            "answer_text": encoded.answer_text,
                            "resolved_by": actor,
                            "resolved_at": now,
                            "handles": handles,
                        }),
                    });
                } else {
                    if let Some(m) = body.as_object_mut() {
                        m.insert("status".into(), st.into());
                        m.insert(DECISION_STATUS_FIELD.into(), DECISION_STATUS_CANCELLED.into());
                        if let Some(ref reason) = close_reason {
                            m.insert("close_reason".into(), reason.clone().into());
                        }
                        if is_timeout {
                            m.insert("timed_out".into(), true.into());
                            m.insert("expired_at_ms".into(), now.into());
                        }
                        m.insert("closed_at_ms".into(), now.into());
                        m.insert("closed_by".into(), actor.clone().into());
                        m.insert("updated_at_ms".into(), now.into());
                    }
                    let mut closed_ev = json!({
                        "node_id": node_id,
                        "request_id": node_id,
                        "status": st,
                        "prev_decision_status": prev_dec_status,
                        "decision_status": DECISION_STATUS_CANCELLED,
                        "actor": actor,
                        "closed_by": actor,
                        "at_ms": now,
                        "handles": handles,
                    });
                    if let Some(ref reason) = close_reason {
                        closed_ev["close_reason"] = reason.clone().into();
                    }
                    if is_timeout {
                        closed_ev["timed_out"] = true.into();
                        closed_ev["expired_at_ms"] = now.into();
                    }
                    events.push(CommitOp::EmitEvent {
                        kind: EVENT_DECISION_CLOSED.into(),
                        actor,
                        target: node_id.into(),
                        payload: closed_ev,
                    });
                }
            } else if let Some(m) = body.as_object_mut() {
                m.insert("status".into(), st.into());
                if let Some((ref dv, ref resp)) = resolution_payload {
                    m.insert("decision".into(), dv.clone());
                    m.insert("response".into(), resp.clone());
                } else if let Some(ref reason) = close_reason {
                    m.insert("close_reason".into(), reason.clone().into());
                }
                if is_timeout {
                    m.insert("timed_out".into(), true.into());
                    m.insert("expired_at_ms".into(), now.into());
                }
                m.insert("updated_at_ms".into(), now.into());
            }
            let mut ops = Vec::with_capacity(1 + events.len());
            ops.push(CommitOp::PutNode {
                id: Some(node_id.into()),
                tags,
                owner: n.owner,
                body,
            });
            ops.extend(events);
            match self.store.commit_as(
                caller,
                &[Precondition::NodeVersion {
                    id: node_id.into(),
                    expected: n.version,
                }],
                &ops,
            ) {
                Ok(_) => return Ok(()),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(CommitError::PermissionDenied(e)) => {
                    return Err(if e.starts_with(PERMISSION_DENIED_PREFIX) {
                        e
                    } else {
                        format!("{PERMISSION_DENIED_PREFIX}{e}")
                    });
                }
                Err(e) => return Err(format!("update inbox '{node_id}': {e}")),
            }
        }
        Err(format!("CAS contention updating inbox '{node_id}'"))
    }
}

impl PendingInteraction {
    pub fn info(&self) -> &PendingInteractionInfo {
        &self.info
    }

    pub async fn wait(mut self) -> InteractionDecision {
        let timer = tokio::time::sleep(Duration::from_millis(self.info.timeout_ms));
        tokio::pin!(timer);
        let mut poll_remote = false;
        loop {
            tokio::select! {
                biased;
                r = &mut self.rx => return match r {
                    Ok(d) => d,
                    Err(_) => self.abort_async("broker_dropped").await,
                },
                () = self.cancel.cancelled() => return self.abort_async("session_cancelled").await,
                () = &mut timer => {
                    let d = InteractionDecision::timed_out(&self.info.interaction_id, self.info.timeout_ms);
                    return if self.broker.finish_pending_async(&self.info, &d).await {
                        d
                    } else {
                        self.rx.try_recv().unwrap_or(d)
                    };
                }
                ev = self.store_sub.recv(), if !poll_remote => match ev {
                    Some(_) => {
                        if let Some(d) = self.broker.external_decision_async(&self.info).await {
                            return d;
                        }
                    }
                    // Remote bridge backends (`BridgeStoreBackend`) do not carry a push channel and
                    // return a closed subscription; switch to bounded off-thread polling for
                    // external Store resolutions while keeping instant `oneshot` wakeups.
                    None if self.broker.store.is_remote_rpc() => {
                        poll_remote = true;
                    }
                    None => return self.abort_async("store_closed").await,
                },
                () = tokio::time::sleep(Duration::from_millis(DEFAULT_STORE_POLL_MS)), if poll_remote => {
                    if let Some(d) = self.broker.external_decision_async(&self.info).await {
                        return d;
                    }
                }
            }
        }
    }

    async fn abort_async(&mut self, reason: &str) -> InteractionDecision {
        let d = InteractionDecision::cancelled(&self.info.interaction_id, reason);
        if self.broker.finish_pending_async(&self.info, &d).await {
            d
        } else {
            self.rx.try_recv().unwrap_or(d)
        }
    }
}

impl Drop for PendingInteraction {
    fn drop(&mut self) {
        let d = InteractionDecision::cancelled(&self.info.interaction_id, "waiter_dropped");
        if self.broker.store.is_remote_rpc() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                if self.broker.claim_finish_pending(&self.info, &d) {
                    let broker = self.broker.clone();
                    let info = self.info.clone();
                    // Keep `e.resolving = true` until `mark_terminal` returns, then clear from
                    // `pending` off the Tokio worker so `BridgeStoreBackend::block_on` never panics.
                    handle.spawn_blocking(move || {
                        broker.complete_finish_pending(&info, &d);
                    });
                }
                return;
            }
        }
        let _ = self.broker.finish_pending(&self.info, &d);
    }
}

fn record_always_allow_if_eligible(
    state: &mut BrokerState,
    entry: Option<&PendingEntry>,
    info: &PendingInteractionInfo,
    d: &InteractionDecision,
) {
    if entry.is_none_or(|e| e.suppress_always_allow)
        || d.verdict != InteractionVerdict::AlwaysAllow
    {
        return;
    }
    if let InteractionPayload::Permission {
        tool_name,
        door,
        scope,
        ..
    } = &info.request.payload
    {
        if *door != DoorClass::OneWay {
            state
                .always_allow
                .entry(info.session_id.clone())
                .or_default()
                .insert(scope_key(tool_name, scope.as_deref()));
        }
    }
}

fn scope_key(tool: &str, scope: Option<&str>) -> String {
    scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| tool.into(), |s| format!("{tool}:{s}"))
}

fn canonical_response_value(
    d: &InteractionDecision,
    redacted_decision: &Value,
) -> Result<Value, String> {
    match d.verdict {
        InteractionVerdict::Answer => {
            let raw = serde_json::to_value(&d.answers).map_err(|e| e.to_string())?;
            Ok(redact_json(&raw))
        }
        InteractionVerdict::Accept => Ok(d
            .content
            .as_ref()
            .filter(|v| !v.is_null())
            .map_or_else(|| redacted_decision.clone(), redact_json)),
        _ => Ok(redacted_decision.clone()),
    }
}

pub(crate) fn validate_decision(
    req: &InteractionRequest,
    d: &InteractionDecision,
) -> Result<(), String> {
    use InteractionVerdict as V;
    match (&req.payload, d.verdict) {
        (
            InteractionPayload::Permission {
                door: DoorClass::OneWay,
                tool_name,
                ..
            },
            V::AlwaysAllow,
        ) => Err(format!(
            "OneWay tool '{tool_name}' cannot be resolved with always_allow"
        )),
        (
            InteractionPayload::Permission { .. },
            V::AllowOnce | V::AlwaysAllow | V::Deny | V::Cancel | V::Timeout,
        ) => Ok(()),
        (InteractionPayload::Question { questions }, V::Answer) => {
            for q in questions {
                let ans = d
                    .answers
                    .get(&q.id)
                    .filter(|a| !a.is_empty())
                    .ok_or_else(|| format!("missing answer for question '{}'", q.id))?;
                if !q.multi_select && ans.len() > 1 {
                    return Err(format!("question '{}' accepts one option", q.id));
                }
                if !q.options.is_empty()
                    && !q.allow_free_text
                    && ans
                        .iter()
                        .any(|a| !q.options.iter().any(|o| o.id == *a || o.label == *a))
                {
                    return Err(format!("invalid option for question '{}'", q.id));
                }
            }
            Ok(())
        }
        (
            InteractionPayload::Elicitation {
                mode,
                requested_schema,
                server_name,
                ..
            },
            V::Accept,
        ) => {
            if *mode == ElicitationMode::Form {
                if let Some(sc) = requested_schema {
                    let c = d
                        .content
                        .as_ref()
                        .ok_or_else(|| format!("elicitation '{server_name}' requires content"))?;
                    validate_runtime_config(server_name, sc, c, "elicitation.content")
                        .map_err(|e| e.to_string())?;
                }
            }
            Ok(())
        }
        (
            InteractionPayload::Question { .. } | InteractionPayload::Elicitation { .. },
            V::Decline | V::Deny | V::Cancel | V::Timeout,
        ) => Ok(()),
        (_, v) => Err(format!(
            "verdict {v:?} invalid for interaction '{}'",
            req.interaction_id
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::in_memory_store;

    #[test]
    fn external_decision_returns_none_while_finish_pending_resolving() {
        let store = in_memory_store().as_hooked_backend();
        let caller = Caller::agent("agents").unwrap();
        let broker = InboxBroker::new(store.clone(), caller.clone(), 5_000);
        let req = InteractionRequest {
            interaction_id: "ix-ext-guard".into(),
            title: "Confirm action".into(),
            payload: InteractionPayload::Permission {
                tool_name: "node_delete".into(),
                door: DoorClass::OneWay,
                scope: None,
                input_preview: json!({}),
                reason: None,
            },
            timeout_ms: None,
        };
        let pending = broker
            .open(
                InteractionContext {
                    session_id: "asess-ext-guard".into(),
                    agent_id: "alpha".into(),
                    runtime_id: "alpha".into(),
                    turn_id: None,
                },
                req,
                CancellationToken::new(),
            )
            .unwrap();
        let info = pending.info().clone();

        // Simulate `finish_pending` holding `e.resolving = true` while `mark_terminal` commits
        // a terminal status into Store before removing the waiter from `pending`.
        {
            let mut g = lock_or_recover(&broker.state);
            g.pending
                .get_mut(&info.interaction_id)
                .unwrap()
                .resolving = true;
        }
        let cancel = InteractionDecision::cancelled(&info.interaction_id, "waiter_dropped");
        broker
            .mark_terminal(&caller, &info, &cancel, true)
            .unwrap();
        assert!(
            broker.external_decision(&info).is_none(),
            "external_decision must return None while resolving == true"
        );
        assert_eq!(broker.pending_for_session("asess-ext-guard").len(), 1);

        // Clear `resolving` before dropping `pending` so `Drop` completes cleanly.
        {
            let mut g = lock_or_recover(&broker.state);
            g.pending
                .get_mut(&info.interaction_id)
                .unwrap()
                .resolving = false;
        }
        drop(pending);
        assert!(broker.pending_for_session("asess-ext-guard").is_empty());
    }

    #[tokio::test]
    async fn wait_for_session_drained_wakes_if_mark_terminal_panics() {
        use impromptu_core::state::{
            CommitError, CommitMeta, CommitOp, CommitResult, Precondition, StoreRead,
            StoreReadResult, StoreSubscription, TableSchema, TableSpec,
        };
        use std::sync::atomic::{AtomicBool, Ordering};

        struct PanickingCommitBackend {
            inner: Arc<impromptu_store::MemoryBackend>,
            panic_on_cancel: AtomicBool,
        }

        impl StoreBackend for PanickingCommitBackend {
            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }
            fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
                self.inner.ensure_table_spec(spec)
            }
            fn commit(
                &self,
                preconditions: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.inner.commit(preconditions, ops)
            }
            fn commit_with_meta(
                &self,
                caller: &str,
                preconditions: &[Precondition],
                ops: &[CommitOp],
                meta: &CommitMeta,
            ) -> Result<CommitResult, CommitError> {
                if self.panic_on_cancel.load(Ordering::SeqCst)
                    && ops.iter().any(|op| {
                        matches!(
                            op,
                            CommitOp::PutNode { body, .. }
                                if body.get("status").and_then(Value::as_str) == Some("cancelled")
                        )
                    })
                {
                    panic!("injected mark_terminal panic");
                }
                self.inner
                    .commit_with_meta(caller, preconditions, ops, meta)
            }
            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                self.inner.read(req)
            }
            fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(handles)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
        }

        let backend = Arc::new(PanickingCommitBackend {
            inner: Arc::new(impromptu_store::MemoryBackend::new()),
            panic_on_cancel: AtomicBool::new(false),
        });
        let caller = Caller::agent("agents").unwrap();
        let broker = InboxBroker::new(backend.clone(), caller, 5_000);
        let sid = "asess-panic-guard";
        let req = InteractionRequest {
            interaction_id: "ix-panic-guard".into(),
            title: "Confirm action".into(),
            payload: InteractionPayload::Permission {
                tool_name: "edit_file".into(),
                door: DoorClass::TwoWay,
                scope: None,
                input_preview: json!({}),
                reason: None,
            },
            timeout_ms: None,
        };
        let cancel = CancellationToken::new();
        let pending = broker
            .open(
                InteractionContext {
                    session_id: sid.into(),
                    agent_id: "alpha".into(),
                    runtime_id: "alpha".into(),
                    turn_id: None,
                },
                req,
                cancel.clone(),
            )
            .unwrap();
        let info = pending.info().clone();

        backend.panic_on_cancel.store(true, Ordering::SeqCst);
        let d = InteractionDecision::cancelled(&info.interaction_id, "session_cancelled");
        assert!(broker.claim_finish_pending(&info, &d));
        assert_eq!(
            broker
                .cancel_pending_for_session(sid, "session_cancelled")
                .unwrap(),
            1
        );

        let broker_wait = broker.clone();
        let waiter = tokio::spawn(async move {
            broker_wait.wait_for_session_drained(sid).await;
        });

        let broker_panic = broker.clone();
        let panic_res = tokio::task::spawn_blocking(move || {
            broker_panic.complete_finish_pending(&info, &d)
        })
        .await;
        assert!(panic_res.is_err(), "expected injected panic JoinError");

        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("wait_for_session_drained must wake when mark_terminal panics")
            .unwrap();
        assert_eq!(broker.pending_count(), 0);
        drop(pending);
    }
}
