//! Pure, Store-free [`impromptu_core::protocol::Protocol`] implementation for
//! the `permissions@1` approval handshake (`bind` + `on(&event) -> Vec<Action>`).

use crate::policy::{
    is_valid_rule_id, PermissionRule, RuleEffect, RuleLifetime, PERMISSION_RULES_NODE_ID,
};
use impromptu_core::protocol::{Action, Binding, Event, Protocol};
use impromptu_core::state::{is_agent_principal, is_human_principal, is_store_principal};
use impromptu_core::tool::{DoorClass, ToolSpec};
use impromptu_core::types::AgentId;
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Canonical `permissions@1` protocol namespace and default agent ID.
pub const PROTOCOL_NAMESPACE: &str = "permissions";
/// Pinned `protocol/PROTOCOL.md` instructions returned by [`PermissionsProtocol::bind`].
pub const PROTOCOL_MD: &str = include_str!("../protocol/PROTOCOL.md");

/// Inbound fabric event requesting approval for a tool or shell invocation.
pub const EVENT_PERMISSION_REQUESTED: &str = "permission.requested";
/// Inbound fabric event delivering a human answer to a pending Decision Card.
pub const EVENT_DECISION_ANSWERED: &str = "decision.answered";
/// Inbound fabric event recording human revocation of a persisted rule.
pub const EVENT_PERMISSION_RULE_REVOKED: &str = "permission.rule_revoked";

/// Outbound topic for Decision Card lifecycle events and expiry timers.
pub const TOPIC_DECISIONS: &str = "permissions.decisions";
/// Outbound topic for durable permission rule persistence requests.
pub const TOPIC_RULES: &str = "permissions.rules";
/// Outbound topic for scoped grants, denials, and session-grant invalidations.
pub const TOPIC_GRANTS: &str = "permissions.grants";

/// Outbound action kind opening a durable Decision Card.
pub const ACTION_DECISION_OPEN: &str = "permissions.decision_open";
/// Outbound action kind suspending the waiting requester.
pub const ACTION_SUSPEND: &str = "permissions.suspend";
/// Outbound action kind persisting a validated non-`Once` [`PermissionRule`].
pub const ACTION_RULE_PERSIST: &str = "permissions.rule_persist";
/// Outbound action kind issuing a scoped permission grant.
pub const ACTION_GRANTED: &str = "permissions.granted";
/// Outbound action kind issuing a permission denial.
pub const ACTION_DENIED: &str = "permissions.denied";
/// Outbound action kind waking/resuming the waiting requester.
pub const ACTION_RESUME: &str = "permissions.resume";
/// Outbound action kind invalidating active session grants after rule revocation.
pub const ACTION_GRANTS_INVALIDATED: &str = "permissions.grants_invalidated";
/// Scheduled timer payload kind for an expiring permission request.
pub const ACTION_DECISION_EXPIRED: &str = "permissions.decision_expired";

/// Typed tool names exposed in [`PermissionsProtocol::bind`] and `plugin.toml`.
pub const TOOL_PERMISSIONS_LIST: &str = "permissions.list";
pub const TOOL_PERMISSIONS_CHECK: &str = "permissions.check";
pub const TOOL_PERMISSIONS_REVOKE: &str = "permissions.revoke";
pub const TOOL_PERMISSIONS_SANDBOX_STATUS: &str = "permissions.sandbox_status";

const MAX_ID_BYTES: usize = 256;
const MAX_TEXT_BYTES: usize = 4096;
const MAX_AFFECTED_AGENTS: usize = 128;

/// Request schema for `permissions.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionsListReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub include_expired: bool,
}

/// Request schema for `permissions.check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionsCheckReq {
    pub tool_name: String,
    pub door: DoorClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

/// Request schema for `permissions.revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionsRevokeReq {
    pub rule_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Request schema for `permissions.sandbox_status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionsSandboxStatusReq {}

/// Human verdict carried by a `decision.answered` fabric event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    Allow,
    Deny,
}

impl PermissionDecision {
    const fn expected_effect(self) -> RuleEffect {
        match self {
            Self::Allow => RuleEffect::Allow,
            Self::Deny => RuleEffect::Deny,
        }
    }
}

/// Strict payload for [`EVENT_PERMISSION_REQUESTED`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionRequestedPayload {
    pub request_id: String,
    pub requester: AgentId,
    pub session_id: String,
    pub tool_name: String,
    pub door: DoorClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

/// Strict payload for [`EVENT_DECISION_ANSWERED`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionAnsweredPayload {
    pub request_id: String,
    pub requester: AgentId,
    pub session_id: String,
    pub decision: PermissionDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<PermissionRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<i64>,
}

/// Strict payload for [`EVENT_PERMISSION_RULE_REVOKED`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleRevokedPayload {
    pub rule_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_agents: Vec<AgentId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Pure, stateless, Store-free `permissions@1` protocol handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionsProtocol {
    agent_id: AgentId,
}

impl PermissionsProtocol {
    /// Creates a [`PermissionsProtocol`] bound to `agent_id`.
    pub fn new(agent_id: AgentId) -> Self {
        Self { agent_id }
    }

    /// Returns the protocol-local [`AgentId`] returned by [`Protocol::bind`].
    pub fn agent_id(&self) -> &AgentId {
        &self.agent_id
    }
}

impl Default for PermissionsProtocol {
    fn default() -> Self {
        Self {
            agent_id: AgentId::new(PROTOCOL_NAMESPACE)
                .expect("PROTOCOL_NAMESPACE is a valid ASCII AgentId"),
        }
    }
}

fn schema_value<T: JsonSchema>() -> Value {
    let mut val =
        serde_json::to_value(schema_for!(T)).unwrap_or_else(|_| json!({ "type": "object" }));
    if let Some(obj) = val.as_object_mut() {
        obj.entry("properties")
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
    }
    val
}

/// Returns the four typed [`ToolSpec`]s declared by `permissions@1`.
pub fn permission_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new(
            TOOL_PERMISSIONS_LIST,
            "List persisted (What, Where, When) permission rules and any default policy override.",
            schema_value::<PermissionsListReq>(),
        )
        .with_door(DoorClass::Read),
        ToolSpec::new(
            TOOL_PERMISSIONS_CHECK,
            "Evaluate a permission request against active rules and report its effective class and sandbox profile.",
            schema_value::<PermissionsCheckReq>(),
        )
        .with_door(DoorClass::Read),
        ToolSpec::new(
            TOOL_PERMISSIONS_REVOKE,
            "Revoke a persisted permission rule by ID (human-only) and invalidate matching active session grants.",
            schema_value::<PermissionsRevokeReq>(),
        )
        .with_door(DoorClass::TwoWay),
        ToolSpec::new(
            TOOL_PERMISSIONS_SANDBOX_STATUS,
            "Probe and report the host kernel OS shell sandbox backend, fallback, and network isolation level.",
            schema_value::<PermissionsSandboxStatusReq>(),
        )
        .with_door(DoorClass::Read),
    ]
}

fn is_valid_token(raw: &str, max_bytes: usize) -> bool {
    let t = raw.trim();
    !t.is_empty() && t.len() <= max_bytes && !raw.chars().any(char::is_control)
}

fn is_valid_optional_token(raw: Option<&str>, max_bytes: usize) -> bool {
    raw.is_none_or(|s| is_valid_token(s, max_bytes))
}

fn is_valid_optional_text(raw: Option<&str>, max_bytes: usize) -> bool {
    raw.is_none_or(|s| s.len() <= max_bytes && !s.contains('\0'))
}

fn verified_human_sender<'a>(event: &'a Event, claimed: Option<&str>) -> Option<&'a str> {
    let sender = event.sender.as_deref()?.trim();
    if !is_human_principal(sender) {
        return None;
    }
    if let Some(c) = claimed {
        if c.trim() != sender {
            return None;
        }
    }
    Some(sender)
}

fn is_authorized_request_sender(event: &Event, requester: &AgentId) -> bool {
    let Some(sender) = event.sender.as_deref().map(str::trim) else {
        return false;
    };
    if is_store_principal(sender) {
        return true;
    }
    is_agent_principal(sender) && sender.strip_prefix("agent:") == Some(requester.as_str())
}

fn handle_permission_requested(event: &Event) -> Vec<Action> {
    let Ok(req) = serde_json::from_value::<PermissionRequestedPayload>(event.payload.clone())
    else {
        return Vec::new();
    };
    if !is_valid_token(&req.request_id, MAX_ID_BYTES)
        || !is_valid_token(&req.session_id, MAX_ID_BYTES)
        || !is_valid_token(&req.tool_name, MAX_ID_BYTES)
        || !AgentId::is_valid_str(req.requester.as_str())
        || !is_authorized_request_sender(event, &req.requester)
        || !is_valid_optional_text(req.command.as_deref(), MAX_TEXT_BYTES)
        || !is_valid_optional_token(req.scope.as_deref(), MAX_ID_BYTES)
        || !is_valid_optional_token(req.workspace_root.as_deref(), MAX_TEXT_BYTES)
        || !is_valid_optional_token(req.channel.as_deref(), MAX_ID_BYTES)
        || !is_valid_optional_token(req.thread_id.as_deref(), MAX_ID_BYTES)
        || !is_valid_optional_text(req.reason.as_deref(), MAX_TEXT_BYTES)
        || req.expires_at_ms.is_some_and(|ts| ts <= 0)
    {
        return Vec::new();
    }

    let request_id = req.request_id.trim();
    let session_id = req.session_id.trim();
    let tool_name = req.tool_name.trim();

    let mut actions = vec![
        Action::Emit {
            topic: TOPIC_DECISIONS.to_string(),
            kind: ACTION_DECISION_OPEN.to_string(),
            payload: json!({
                "request_id": request_id,
                "requester": req.requester.as_str(),
                "session_id": session_id,
                "tool_name": tool_name,
                "door": req.door,
                "command": req.command,
                "scope": req.scope.as_deref().map(str::trim),
                "workspace_root": req.workspace_root.as_deref().map(str::trim),
                "channel": req.channel.as_deref().map(str::trim),
                "thread_id": req.thread_id.as_deref().map(str::trim),
                "reason": req.reason,
                "expires_at_ms": req.expires_at_ms,
                "source_seq": event.seq,
            }),
        },
        Action::Send {
            to: req.requester.clone(),
            kind: ACTION_SUSPEND.to_string(),
            payload: json!({
                "request_id": request_id,
                "session_id": session_id,
                "tool_name": tool_name,
                "door": req.door,
                "source_seq": event.seq,
            }),
        },
    ];

    if let Some(at_ms) = req.expires_at_ms {
        actions.push(Action::Schedule {
            timer_id: format!("permissions:expire:{request_id}"),
            at_ms,
            topic: TOPIC_DECISIONS.to_string(),
            payload: json!({
                "kind": ACTION_DECISION_EXPIRED,
                "request_id": request_id,
                "requester": req.requester.as_str(),
                "session_id": session_id,
            }),
        });
    }

    actions
}

fn handle_decision_answered(event: &Event) -> Vec<Action> {
    let Ok(ans) = serde_json::from_value::<DecisionAnsweredPayload>(event.payload.clone()) else {
        return Vec::new();
    };
    let Some(sender) = verified_human_sender(event, ans.decided_by.as_deref()) else {
        return Vec::new();
    };
    if !is_valid_token(&ans.request_id, MAX_ID_BYTES)
        || !is_valid_token(&ans.session_id, MAX_ID_BYTES)
        || !AgentId::is_valid_str(ans.requester.as_str())
        || !is_valid_optional_text(ans.reason.as_deref(), MAX_TEXT_BYTES)
    {
        return Vec::new();
    }

    let mut actions = Vec::with_capacity(3);
    let mut persisted_rule_id: Option<&str> = None;
    let mut lifetime = RuleLifetime::Once;

    if let Some(ref rule) = ans.rule {
        if rule.created_by.trim() != sender || rule.effect != ans.decision.expected_effect() {
            return Vec::new();
        }
        if matches!(rule.when, RuleLifetime::Once) {
            if rule.validate_shape().is_err() {
                return Vec::new();
            }
        } else {
            if rule.validate_persisted().is_err() {
                return Vec::new();
            }
            if let (RuleLifetime::Until(expires_at_ms), Some(now_ms)) = (&rule.when, ans.now_ms) {
                if *expires_at_ms <= now_ms {
                    return Vec::new();
                }
            }
            persisted_rule_id = Some(rule.id.as_str());
            actions.push(Action::Emit {
                topic: TOPIC_RULES.to_string(),
                kind: ACTION_RULE_PERSIST.to_string(),
                payload: json!({
                    "node_id": PERMISSION_RULES_NODE_ID,
                    "request_id": ans.request_id.trim(),
                    "decided_by": sender,
                    "rule": rule,
                    "source_seq": event.seq,
                }),
            });
        }
        lifetime = rule.when.clone();
    }

    let request_id = ans.request_id.trim();
    let session_id = ans.session_id.trim();
    let grant_kind = match ans.decision {
        PermissionDecision::Allow => ACTION_GRANTED,
        PermissionDecision::Deny => ACTION_DENIED,
    };

    actions.push(Action::Emit {
        topic: TOPIC_GRANTS.to_string(),
        kind: grant_kind.to_string(),
        payload: json!({
            "request_id": request_id,
            "requester": ans.requester.as_str(),
            "session_id": session_id,
            "decision": ans.decision,
            "decided_by": sender,
            "rule_id": persisted_rule_id,
            "what": ans.rule.as_ref().map(|r| &r.what),
            "where": ans.rule.as_ref().map(|r| &r.where_scopes),
            "when": lifetime,
            "reason": ans.reason,
            "source_seq": event.seq,
        }),
    });

    actions.push(Action::Send {
        to: ans.requester,
        kind: ACTION_RESUME.to_string(),
        payload: json!({
            "request_id": request_id,
            "session_id": session_id,
            "decision": ans.decision,
            "decided_by": sender,
            "rule_id": persisted_rule_id,
            "when": lifetime,
            "reason": ans.reason,
            "source_seq": event.seq,
        }),
    });

    actions
}

fn handle_rule_revoked(event: &Event) -> Vec<Action> {
    let Ok(rev) = serde_json::from_value::<RuleRevokedPayload>(event.payload.clone()) else {
        return Vec::new();
    };
    let Some(sender) = verified_human_sender(event, rev.revoked_by.as_deref()) else {
        return Vec::new();
    };
    let rule_id = rev.rule_id.trim();
    if !is_valid_rule_id(rule_id)
        || !is_valid_optional_token(rev.session_id.as_deref(), MAX_ID_BYTES)
        || !is_valid_optional_text(rev.reason.as_deref(), MAX_TEXT_BYTES)
        || rev.affected_agents.len() > MAX_AFFECTED_AGENTS
        || rev
            .affected_agents
            .iter()
            .any(|a| !AgentId::is_valid_str(a.as_str()))
    {
        return Vec::new();
    }

    let payload = json!({
        "rule_id": rule_id,
        "session_id": rev.session_id.as_deref().map(str::trim),
        "revoked_by": sender,
        "reason": rev.reason,
        "source_seq": event.seq,
    });

    let mut actions = vec![Action::Emit {
        topic: TOPIC_GRANTS.to_string(),
        kind: ACTION_GRANTS_INVALIDATED.to_string(),
        payload: payload.clone(),
    }];

    let mut seen = BTreeSet::new();
    for agent in rev.affected_agents {
        if seen.insert(agent.as_str().to_string()) {
            actions.push(Action::Send {
                to: agent,
                kind: ACTION_GRANTS_INVALIDATED.to_string(),
                payload: payload.clone(),
            });
        }
    }

    actions
}

impl Protocol for PermissionsProtocol {
    fn bind(&self) -> Binding {
        Binding {
            agent_id: self.agent_id.clone(),
            pinned_instructions: PROTOCOL_MD.to_string(),
            tools: permission_tool_specs(),
        }
    }

    fn on(&self, event: &Event) -> Vec<Action> {
        match event.kind.as_str() {
            EVENT_PERMISSION_REQUESTED => handle_permission_requested(event),
            EVENT_DECISION_ANSWERED => handle_decision_answered(event),
            EVENT_PERMISSION_RULE_REVOKED => handle_rule_revoked(event),
            _ => Vec::new(),
        }
    }
}
