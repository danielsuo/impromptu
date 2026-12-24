//! Non-blocking Store-backed Inbox broker bridging [`InteractionRequest`] -> [`InteractionDecision`]
//! with `DoorClass` policy routing, schema-checked MCP elicitation, and zero leaked waiters.

use crate::config::validate_runtime_config;
use crate::wire::{
    agent_origin, AgentToolPolicy, DoorClass, ElicitationMode, InteractionDecision,
    InteractionPayload, InteractionRequest, InteractionVerdict, PolicyAction,
};
use impromptu_core::lock_or_recover;
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_store::{
    epoch_now_ms, Caller, CommitError, CommitOp, Handle, Precondition, Store, StoreSubscription,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub const INBOX_NODE_KIND: &str = "inbox";
pub const INBOX_KIND_TOOL_ACCESS_REQUEST: &str = "tool_access_request";
pub const INBOX_KIND_INPUT_REQUEST: &str = "input_request";
pub const INBOX_ATTENTION_DECISION: &str = "decision";
pub const EDGE_KIND_INBOX_RELATES_TO: &str = "relates_to";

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
    pub request: InteractionRequest,
    pub timeout_ms: u64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PolicyEvaluation {
    Immediate(Box<InteractionDecision>),
    RequiresInbox,
}

struct PendingEntry {
    info: PendingInteractionInfo,
    tx: Option<oneshot::Sender<InteractionDecision>>,
}

#[derive(Default)]
struct BrokerState {
    default_timeout_ms: u64,
    pending: BTreeMap<String, PendingEntry>,
    always_allow: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Clone)]
pub struct InboxBroker {
    store: Arc<Store>,
    caller: Caller,
    state: Arc<Mutex<BrokerState>>,
}

pub struct PendingInteraction {
    broker: InboxBroker,
    info: PendingInteractionInfo,
    rx: oneshot::Receiver<InteractionDecision>,
    store_sub: StoreSubscription,
    cancel: CancellationToken,
}

impl InboxBroker {
    pub fn new(store: Arc<Store>, caller: Caller, default_timeout_ms: u64) -> Self {
        let s = BrokerState {
            default_timeout_ms: default_timeout_ms.max(1),
            ..Default::default()
        };
        Self {
            store,
            caller,
            state: Arc::new(Mutex::new(s)),
        }
    }
    pub fn set_default_timeout_ms(&self, ms: u64) {
        lock_or_recover(&self.state).default_timeout_ms = ms.max(1);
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

    pub fn evaluate_policy(
        &self,
        sid: &str,
        policy: &AgentToolPolicy,
        req: &InteractionRequest,
    ) -> PolicyEvaluation {
        let InteractionPayload::Permission {
            tool_name,
            door,
            scope,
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
        if *door != DoorClass::OneWay
            && lock_or_recover(&self.state)
                .always_allow
                .get(sid)
                .is_some_and(|s| s.contains(&scope_key(tool_name, scope.as_deref())))
        {
            return PolicyEvaluation::Immediate(Box::new(InteractionDecision::allow_once(
                &req.interaction_id,
            )));
        }
        match policy.action_for_door(*door) {
            PolicyAction::Allow => PolicyEvaluation::Immediate(Box::new(
                InteractionDecision::allow_once(&req.interaction_id),
            )),
            PolicyAction::Deny => PolicyEvaluation::Immediate(Box::new(InteractionDecision::deny(
                &req.interaction_id,
                format!("tool '{tool_name}' ({door:?}) denied"),
            ))),
            PolicyAction::Ask => PolicyEvaluation::RequiresInbox,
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
        let def_ms = {
            let g = lock_or_recover(&self.state);
            if g.pending.contains_key(&iid) {
                return Err(format!("duplicate pending interaction '{iid}'"));
            }
            g.default_timeout_ms
        };
        let timeout_ms = request.timeout_ms.unwrap_or(def_ms).max(1);
        let inbox_kind = match &request.payload {
            InteractionPayload::Permission { .. } => INBOX_KIND_TOOL_ACCESS_REQUEST,
            _ => INBOX_KIND_INPUT_REQUEST,
        };
        let inbox_node_id = format!("inbox-{}-{iid}", ctx.session_id);
        let now = epoch_now_ms();
        let store_sub = self
            .store
            .subscribe(&[Handle::Node(inbox_node_id.clone())])?;
        let pval = redact_json(&serde_json::to_value(&request.payload).map_err(|e| e.to_string())?);
        self.store
            .commit_as(
                &self.caller,
                &[Precondition::NodeVersion {
                    id: inbox_node_id.clone(),
                    expected: 0,
                }],
                &[
                    CommitOp::PutNode {
                        id: Some(inbox_node_id.clone()),
                        owner: self.caller.principal.clone(),
                        tags: vec![
                            INBOX_NODE_KIND.into(),
                            format!("inbox_kind:{inbox_kind}"),
                            "status:pending".into(),
                            format!("attention:{INBOX_ATTENTION_DECISION}"),
                            format!("agent_session:{}", ctx.session_id),
                            format!("runtime:{}", ctx.runtime_id),
                        ],
                        body: json!({
                            "inbox_kind": inbox_kind,
                            "status": "pending",
                            "attention_reason": INBOX_ATTENTION_DECISION,
                            "blocked_kind": inbox_kind,
                            "interaction_id": iid,
                            "title": redact_secrets(&request.title),
                            "session_id": ctx.session_id,
                            "agent_id": ctx.agent_id,
                            "runtime_id": ctx.runtime_id,
                            "origin": agent_origin(&ctx.runtime_id),
                            "turn_id": ctx.turn_id,
                            "timeout_ms": timeout_ms,
                            "created_at_ms": now,
                            "updated_at_ms": now,
                            "payload": pval,
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: self.caller.principal.clone(),
                        src: inbox_node_id.clone(),
                        dst: Handle::Node(ctx.session_id.clone()),
                        kind: Some(EDGE_KIND_INBOX_RELATES_TO.into()),
                    },
                ],
            )
            .map_err(|e| format!("commit inbox '{inbox_node_id}': {e}"))?;
        let info = PendingInteractionInfo {
            interaction_id: iid.clone(),
            inbox_node_id,
            inbox_kind: inbox_kind.into(),
            session_id: ctx.session_id,
            agent_id: ctx.agent_id,
            runtime_id: ctx.runtime_id,
            turn_id: ctx.turn_id,
            request,
            timeout_ms,
            created_at_ms: now,
        };
        let (tx, rx) = oneshot::channel();
        lock_or_recover(&self.state).pending.insert(
            iid,
            PendingEntry {
                info: info.clone(),
                tx: Some(tx),
            },
        );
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
        mut d: InteractionDecision,
    ) -> Result<PendingInteractionInfo, String> {
        d.interaction_id = iid.into();
        let req = lock_or_recover(&self.state)
            .pending
            .get(iid)
            .map(|e| e.info.request.clone())
            .ok_or_else(|| format!("unknown or resolved interaction '{iid}'"))?;
        validate_decision(&req, &d)?;
        let mut e = lock_or_recover(&self.state)
            .pending
            .remove(iid)
            .ok_or_else(|| format!("interaction '{iid}' already resolved"))?;
        if d.verdict == InteractionVerdict::AlwaysAllow {
            if let InteractionPayload::Permission {
                tool_name,
                door,
                scope,
                ..
            } = &e.info.request.payload
            {
                if *door != DoorClass::OneWay {
                    lock_or_recover(&self.state)
                        .always_allow
                        .entry(e.info.session_id.clone())
                        .or_default()
                        .insert(scope_key(tool_name, scope.as_deref()));
                }
            }
        }
        self.mark_terminal(&e.info.inbox_node_id, &d)?;
        if let Some(tx) = e.tx.take() {
            let _ = tx.send(d);
        }
        Ok(e.info)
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

    fn drain_session(
        &self,
        sid: &str,
        reason: &str,
        clear_always_allow: bool,
    ) -> Result<usize, String> {
        let popped: Vec<PendingEntry> = {
            let mut g = lock_or_recover(&self.state);
            if clear_always_allow {
                g.always_allow.remove(sid);
            }
            let ids: Vec<String> = g
                .pending
                .iter()
                .filter(|(_, e)| e.info.session_id == sid)
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter()
                .filter_map(|k| g.pending.remove(&k))
                .collect()
        };
        let n = popped.len();
        for mut e in popped {
            let d = InteractionDecision::cancelled(&e.info.interaction_id, reason);
            self.mark_terminal(&e.info.inbox_node_id, &d)?;
            if let Some(tx) = e.tx.take() {
                let _ = tx.send(d);
            }
        }
        Ok(n)
    }

    fn finish_pending(&self, info: &PendingInteractionInfo, d: &InteractionDecision) -> bool {
        let hit = lock_or_recover(&self.state)
            .pending
            .remove(&info.interaction_id)
            .is_some();
        if hit {
            let _ = self.mark_terminal(&info.inbox_node_id, d);
        }
        hit
    }

    fn external_decision(&self, info: &PendingInteractionInfo) -> Option<InteractionDecision> {
        let node = self.store.node_get(&info.inbox_node_id).ok().flatten()?;
        let status = node
            .body
            .get("status")
            .and_then(Value::as_str)
            .filter(|s| *s != "pending")?;
        let d = node
            .body
            .get("decision")
            .and_then(|v| serde_json::from_value::<InteractionDecision>(v.clone()).ok())
            .filter(|d| validate_decision(&info.request, d).is_ok())
            .unwrap_or_else(|| match status {
                "cancelled" => {
                    InteractionDecision::cancelled(&info.interaction_id, "inbox_cancelled")
                }
                "expired" => InteractionDecision::timed_out(&info.interaction_id, info.timeout_ms),
                _ => InteractionDecision::deny(&info.interaction_id, format!("inbox_{status}")),
            });
        lock_or_recover(&self.state)
            .pending
            .remove(&info.interaction_id)
            .map(|_| d)
    }

    fn mark_terminal(&self, node_id: &str, d: &InteractionDecision) -> Result<(), String> {
        let st = d.verdict.inbox_status();
        let dv = redact_json(&serde_json::to_value(d).map_err(|e| e.to_string())?);
        for _ in 0..8 {
            let Some(n) = self.store.node_get(node_id)? else {
                return Ok(());
            };
            let mut tags: Vec<String> = n
                .tags
                .iter()
                .filter(|t| !t.starts_with("status:") && !t.starts_with("attention:"))
                .cloned()
                .collect();
            tags.push(format!("status:{st}"));
            let mut body = n.body;
            if let Some(m) = body.as_object_mut() {
                m.insert("status".into(), st.into());
                m.insert("decision".into(), dv.clone());
                m.insert("updated_at_ms".into(), epoch_now_ms().into());
            }
            match self.store.commit_as(
                &self.caller,
                &[Precondition::NodeVersion {
                    id: node_id.into(),
                    expected: n.version,
                }],
                &[CommitOp::PutNode {
                    id: Some(node_id.into()),
                    tags,
                    owner: n.owner,
                    body,
                }],
            ) {
                Ok(_) => return Ok(()),
                Err(CommitError::PreconditionFailed(_)) => continue,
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
        loop {
            tokio::select! {
                biased;
                r = &mut self.rx => return r.unwrap_or_else(|_| self.abort("broker_dropped")),
                () = self.cancel.cancelled() => return self.abort("session_cancelled"),
                () = &mut timer => {
                    let d = InteractionDecision::timed_out(&self.info.interaction_id, self.info.timeout_ms);
                    return if self.broker.finish_pending(&self.info, &d) { d } else { self.rx.try_recv().unwrap_or(d) };
                }
                ev = self.store_sub.recv() => match ev {
                    Some(_) => if let Some(d) = self.broker.external_decision(&self.info) { return d; },
                    None => return self.abort("store_closed"),
                }
            }
        }
    }

    fn abort(&mut self, reason: &str) -> InteractionDecision {
        let d = InteractionDecision::cancelled(&self.info.interaction_id, reason);
        if self.broker.finish_pending(&self.info, &d) {
            d
        } else {
            self.rx.try_recv().unwrap_or(d)
        }
    }
}

impl Drop for PendingInteraction {
    fn drop(&mut self) {
        let d = InteractionDecision::cancelled(&self.info.interaction_id, "waiter_dropped");
        let _ = self.broker.finish_pending(&self.info, &d);
    }
}

fn scope_key(tool: &str, scope: Option<&str>) -> String {
    scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| tool.into(), |s| format!("{tool}:{s}"))
}

fn validate_decision(req: &InteractionRequest, d: &InteractionDecision) -> Result<(), String> {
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
