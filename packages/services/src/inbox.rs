//! Canonical typed `Store` `InboxNode` (`kind = "inbox"`), `InboxSubjectEdge`
//! (`kind = "inbox_for"`), `AttentionReason` (`decision | review | triage | stalled`),
//! `GraphSchemaRegistry` registration, unified human-action resolvers, and race-free wait helper.

use crate::computer_approval::{is_actor_node_disabled_or_revoked, is_computer_approval_inbox_body};
use crate::elevations::{
    tenancy_has_human_admin, tenancy_has_human_member_or_above, tenancy_has_human_owner,
};
use crate::input_bridge::INPUT_RESPONDED_EVENT;
use crate::rbac::commit_checks::{encode_query_component, human_review_actor_allowed_after};
use crate::rbac::inbox_guard::{
    read_state_node, resolve_decision_quorum_vote, validate_inbox_commit_ops, DecisionQuorumVoteReq,
};
use crate::rbac::{resolve_store_tenancy, TenancyMode};
use impromptu_core::state::{
    canonical_caller_principal, epoch_now_ms, is_human_principal, normalize_tag, normalize_tags,
    validate_non_empty, ActorHandleKind, Caller, CommitError, CommitMeta, CommitOp, CommitPrivilege,
    CommitProvenance, CommitResult, CommitValidateContext, CommitValidator, Edge, EdgeKind,
    EdgeSchema, GraphSchemaProvider, GraphSchemaRegistry, GraphSchemaSink, Handle, Node, NodeKind,
    NodeQuery, NodeSchema, PipelineFut, Precondition, StoreAfterCommit, StoreBackend,
    StoreBackendExt, StoreEvent, TypedEdge, TypedNode, DEFAULT_HUMAN_PRINCIPAL,
    EVENT_STORE_COMMIT_AFTER, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL, is_multi_user_backend,
    next_numbered_id, register_typed_edge_into, register_typed_node_into,
};
use impromptu_core::{Context, Func, Input, Output, Plugin, StateFn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;
use tokio::time::{interval, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

pub const INBOX_NODE_KIND: &str = "inbox";
pub const EDGE_KIND_INBOX_FOR: &str = "inbox_for";
pub const EDGE_KIND_RESOLVES: &str = "resolves";
pub const EDGE_KIND_SUPERSEDED_BY: &str = "superseded_by";
pub const ATTENTION_TAG_PREFIX: &str = "attention:";

pub const INBOX_KIND_INPUT_REQUEST: &str = "input_request";
pub const INBOX_KIND_DECISION_REQUEST: &str = "decision_request";
pub const INBOX_KIND_TOOL_ACCESS_REQUEST: &str = "tool_access_request";
pub const INBOX_KIND_REVIEW_REQUEST: &str = "review_request";
pub const INBOX_KIND_DIGEST: &str = "digest";
pub const INBOX_KIND_ELEVATION_REQUEST: &str = "elevation_request";
pub const INBOX_KIND_SETUP_REQUIRED: &str = "setup_required";

pub const DECISION_REQUESTED_EVENT: &str = "decision.requested";
pub const DECISION_RESOLVED_EVENT: &str = "decision.resolved";
pub const TOOL_ACCESS_REQUESTED_EVENT: &str = "tool_access.requested";
pub const TOOL_ACCESS_RESOLVED_EVENT: &str = "tool_access.resolved";
pub const REVIEW_REQUESTED_EVENT: &str = "review.requested";
pub const REVIEW_RESPONDED_EVENT: &str = "review.responded";
pub const DIGEST_CREATED_EVENT: &str = "digest.created";
pub const DIGEST_ACKNOWLEDGED_EVENT: &str = "digest.acknowledged";
pub const SETUP_REQUIRED_EVENT: &str = "plugin.setup_required";
pub const SETUP_RESOLVED_EVENT: &str = "plugin.setup_resolved";

/// Registered target node kinds that an [`InboxSubjectEdge`] (`inbox_for`) may reference.
///
/// Kept in lockstep with `packages/swarm::INBOX_SUBJECT_NODE_KINDS` and
/// `packages/flywheel::INBOX_SUBJECT_NODE_KINDS` (no sibling crate dependency).
pub const INBOX_SUBJECT_NODE_KINDS: &[&str] = &[
    "task",
    "goal",
    "message",
    "feedback",
    "knowledge",
    "digest",
    "branch",
    "request",
    "plugin",
    "flywheel_binding",
    "cos.draft",
    "cos.loop_run",
    "cos.commitment",
];

/// Registered source node kinds that may emit a [`ResolvesEdge`] (`resolves`).
pub const RESOLVES_SOURCE_NODE_KINDS: &[&str] = &["inbox", "task", "message", "cos.draft"];

/// Registered target node kinds that a [`ResolvesEdge`] (`resolves`) may reference.
/// Includes `cos.draft` so `inbox --resolves--> node:cos:draft:<id>` validates under
/// `GraphSchemaRegistry` alongside `cos.commitment` and `flywheel_binding`.
pub const RESOLVES_TARGET_NODE_KINDS: &[&str] = &[
    "inbox",
    "message",
    "task",
    "flywheel_binding",
    "cos.draft",
    "cos.commitment",
];

const DEFAULT_INBOX_CATCHUP_INTERVAL: Duration = Duration::from_millis(500);
const MAX_INBOX_ALLOC_ATTEMPTS: usize = 8;
const MAX_TERMINAL_MARK_ATTEMPTS: usize = 4;

/// Canonical 4-bucket human `Needs You` attention classification shared across `inbox`,
/// `decisions`, and `waiting`. Autonomous agent handoffs never carry an [`AttentionReason`]
/// unless explicitly stalled/escalated into [`Self::Stalled`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AttentionReason {
    /// Human input, structured question/choice, or time-boxed access/elevation approval required.
    Decision,
    /// Human review/approval requested on a deliverable or standalone review item.
    Review,
    /// Untrusted/external intake or periodic digest awaiting human triage/acknowledgement.
    Triage,
    /// Autonomous execution stalled, failed, or circuit-opened and escalated to human attention.
    Stalled,
}

impl AttentionReason {
    pub const ALL: [Self; 4] = [Self::Decision, Self::Review, Self::Triage, Self::Stalled];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Review => "review",
            Self::Triage => "triage",
            Self::Stalled => "stalled",
        }
    }

    pub const fn tag_str(self) -> &'static str {
        match self {
            Self::Decision => "attention:decision",
            Self::Review => "attention:review",
            Self::Triage => "attention:triage",
            Self::Stalled => "attention:stalled",
        }
    }

    pub fn to_tag(self) -> String {
        self.tag_str().to_string()
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "decision" => Ok(Self::Decision),
            "review" => Ok(Self::Review),
            "triage" => Ok(Self::Triage),
            "stalled" => Ok(Self::Stalled),
            other => Err(format!(
                "invalid attention_reason '{other}' (expected 'decision', 'review', 'triage', or 'stalled')"
            )),
        }
    }

    pub fn from_tag(tag: &str) -> Option<Result<Self, String>> {
        tag.strip_prefix(ATTENTION_TAG_PREFIX).map(Self::parse)
    }

    pub fn from_tags(tags: &[String]) -> Result<Option<Self>, String> {
        let mut found: Option<Self> = None;
        for tag in tags {
            if let Some(parsed) = Self::from_tag(tag) {
                let reason = parsed?;
                if let Some(prev) = found {
                    if prev != reason {
                        return Err(format!(
                            "conflicting attention:* tags ('{}' vs '{}')",
                            prev.tag_str(),
                            reason.tag_str()
                        ));
                    }
                }
                found = Some(reason);
            }
        }
        Ok(found)
    }
}

impl fmt::Display for AttentionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AttentionReason {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Canonical discriminant of a Store [`InboxNode`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum InboxItemKind {
    InputRequest,
    DecisionRequest,
    ToolAccessRequest,
    ElevationRequest,
    ReviewRequest,
    Digest,
    SetupRequired,
}

impl InboxItemKind {
    pub const ALL: [Self; 7] = [
        Self::InputRequest,
        Self::DecisionRequest,
        Self::ToolAccessRequest,
        Self::ElevationRequest,
        Self::ReviewRequest,
        Self::Digest,
        Self::SetupRequired,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InputRequest => INBOX_KIND_INPUT_REQUEST,
            Self::DecisionRequest => INBOX_KIND_DECISION_REQUEST,
            Self::ToolAccessRequest => INBOX_KIND_TOOL_ACCESS_REQUEST,
            Self::ElevationRequest => INBOX_KIND_ELEVATION_REQUEST,
            Self::ReviewRequest => INBOX_KIND_REVIEW_REQUEST,
            Self::Digest => INBOX_KIND_DIGEST,
            Self::SetupRequired => INBOX_KIND_SETUP_REQUIRED,
        }
    }

    pub const fn default_attention_reason(self) -> AttentionReason {
        match self {
            Self::InputRequest
            | Self::DecisionRequest
            | Self::ToolAccessRequest
            | Self::ElevationRequest
            | Self::SetupRequired => AttentionReason::Decision,
            Self::ReviewRequest => AttentionReason::Review,
            Self::Digest => AttentionReason::Triage,
        }
    }

    /// Infers [`AttentionReason`] deterministically for legacy [`InboxNode`] rows lacking an
    /// explicit `attention_reason` field or `attention:*` tag.
    pub fn infer_attention_reason(self, blocked_kind: Option<&str>) -> AttentionReason {
        if let Some(bk) = blocked_kind.map(str::trim).filter(|s| !s.is_empty()) {
            match bk.to_ascii_lowercase().as_str() {
                "stalled" | "circuit_open" | "escalation_stalled" => {
                    return AttentionReason::Stalled;
                }
                "review" | "review_request" => return AttentionReason::Review,
                "triage" | "digest" | "pulse_digest" => return AttentionReason::Triage,
                "decision"
                | "decision_request"
                | "input_request"
                | "tool_access_request"
                | "elevation_request"
                | "setup_required" => return AttentionReason::Decision,
                _ => {}
            }
        }
        self.default_attention_reason()
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "input_request" => Ok(Self::InputRequest),
            "decision_request" | "decision" => Ok(Self::DecisionRequest),
            "tool_access_request" => Ok(Self::ToolAccessRequest),
            "elevation_request" => Ok(Self::ElevationRequest),
            "review_request" => Ok(Self::ReviewRequest),
            "digest" | "pulse_digest" => Ok(Self::Digest),
            "setup_required" => Ok(Self::SetupRequired),
            other => Err(format!(
                "invalid inbox_kind '{other}' (expected input_request, decision_request, tool_access_request, elevation_request, review_request, digest, or setup_required)"
            )),
        }
    }
}

impl fmt::Display for InboxItemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for InboxItemKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Canonical single-owner lifecycle status of a Store [`InboxNode`], mirrored 1:1 in its single
/// `status:<status>` tag on all typed writes and resolutions.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum InboxItemStatus {
    Pending,
    Responded,
    Approved,
    Denied,
    Resolved,
    Cancelled,
    Expired,
    Dropped,
    Consumed,
}

impl InboxItemStatus {
    pub const ALL_STATUS_TAGS: &'static [&'static str] = &[
        "status:pending",
        "status:responded",
        "status:approved",
        "status:denied",
        "status:resolved",
        "status:cancelled",
        "status:expired",
        "status:dropped",
        "status:consumed",
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Responded => "responded",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Resolved => "resolved",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Dropped => "dropped",
            Self::Consumed => "consumed",
        }
    }

    pub const fn status_tag(self) -> &'static str {
        match self {
            Self::Pending => "status:pending",
            Self::Responded => "status:responded",
            Self::Approved => "status:approved",
            Self::Denied => "status:denied",
            Self::Resolved => "status:resolved",
            Self::Cancelled => "status:cancelled",
            Self::Expired => "status:expired",
            Self::Dropped => "status:dropped",
            Self::Consumed => "status:consumed",
        }
    }

    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    pub const fn is_terminal(self) -> bool {
        !self.is_pending()
    }

    pub const fn is_cancelled(self) -> bool {
        matches!(self, Self::Cancelled)
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" => Ok(Self::Pending),
            "responded" => Ok(Self::Responded),
            "approved" | "active" => Ok(Self::Approved),
            "denied" | "rejected" => Ok(Self::Denied),
            "resolved" | "acknowledged" | "dismissed" => Ok(Self::Resolved),
            "cancelled" | "canceled" => Ok(Self::Cancelled),
            "expired" => Ok(Self::Expired),
            "dropped" => Ok(Self::Dropped),
            "consumed" => Ok(Self::Consumed),
            other => Err(format!("invalid inbox status '{other}'")),
        }
    }

    pub fn from_status_tags(tags: &[String]) -> Result<Option<Self>, String> {
        let mut found: Option<Self> = None;
        for tag in tags {
            let norm = normalize_tag(tag).unwrap_or_else(|_| tag.trim().to_ascii_lowercase());
            if let Some(rest) = norm.strip_prefix("status:") {
                let parsed = Self::parse(rest)?;
                if let Some(prev) = found {
                    if prev != parsed {
                        return Err(format!(
                            "conflicting inbox status:* tags ('{}' vs '{}')",
                            prev.status_tag(),
                            parsed.status_tag()
                        ));
                    }
                }
                found = Some(parsed);
            }
        }
        Ok(found)
    }
}

impl fmt::Display for InboxItemStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for InboxItemStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Structured decision modality for [`InboxItemKind::DecisionRequest`] items.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DecisionPromptKind {
    Question,
    Choice,
    Approval,
    Escalation,
}

impl DecisionPromptKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Choice => "choice",
            Self::Approval => "approval",
            Self::Escalation => "escalation",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "question" => Ok(Self::Question),
            "choice" => Ok(Self::Choice),
            "approval" => Ok(Self::Approval),
            "escalation" => Ok(Self::Escalation),
            other => Err(format!(
                "invalid decision_kind '{other}' (expected question, choice, approval, or escalation)"
            )),
        }
    }
}

/// Canonical typed Store node (`kind = "inbox"`) unifying human prompts (`get_input`), structured
/// decisions, time-boxed AoD/elevation approvals, standalone reviews, and triage digests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InboxNode {
    pub inbox_kind: InboxItemKind,
    pub status: InboxItemStatus,
    pub attention_reason: AttentionReason,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub blocked_kind: String,
    #[serde(flatten)]
    pub payload: Map<String, Value>,
}

impl InboxNode {
    pub fn new(inbox_kind: InboxItemKind, status: InboxItemStatus) -> Self {
        Self {
            inbox_kind,
            status,
            attention_reason: inbox_kind.default_attention_reason(),
            blocked_kind: inbox_kind.as_str().to_string(),
            payload: Map::new(),
        }
    }

    pub fn pending(inbox_kind: InboxItemKind) -> Self {
        Self::new(inbox_kind, InboxItemStatus::Pending)
    }

    pub fn with_attention_reason(mut self, reason: AttentionReason) -> Self {
        self.attention_reason = reason;
        self
    }

    pub fn with_blocked_kind(mut self, blocked_kind: impl AsRef<str>) -> Self {
        self.blocked_kind =
            normalize_blocked_kind(Some(blocked_kind.as_ref()), self.inbox_kind.as_str());
        self
    }

    pub fn with_field(mut self, key: impl Into<String>, value: Value) -> Self {
        self.payload.insert(key.into(), value);
        self
    }

    pub fn with_payload(mut self, mut payload: Map<String, Value>) -> Self {
        for reserved in ["inbox_kind", "status", "attention_reason", "blocked_kind"] {
            payload.remove(reserved);
        }
        self.payload = payload;
        self
    }

    pub fn effective_blocked_kind(&self) -> &str {
        let b = self.blocked_kind.trim();
        if b.is_empty() {
            self.inbox_kind.as_str()
        } else {
            b
        }
    }

    /// Returns `true` when `node` is an inbox (or legacy standalone `digest`) record and not a
    /// domain node that merely carries `"inbox"` as a user topic tag (e.g. a `task` tagged `inbox`).
    pub fn is_inbox_or_digest_node(node: &Node) -> bool {
        if node.has_tag("task") || node.has_tag("goal") || node.has_tag("knowledge") {
            return false;
        }
        node.has_tag(INBOX_NODE_KIND) || node.has_tag(INBOX_KIND_DIGEST)
    }

    /// Converts a raw JSON object body (plus optional existing node tags) into a validated
    /// canonical [`InboxNode`], inferring `attention_reason` on legacy pre-schema rows while
    /// failing closed on malformed or conflicting `inbox_kind`, `status`, or `attention_reason`.
    pub fn from_body_compat(
        body: &Value,
        tags: &[String],
        fallback_kind: Option<InboxItemKind>,
    ) -> Result<Self, String> {
        let obj = body
            .as_object()
            .ok_or_else(|| "inbox node body must be a JSON object".to_string())?;

        let raw_inbox_kind = match obj.get("inbox_kind") {
            Some(Value::Null) | None => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.as_str()),
            Some(Value::String(_)) => return Err("inbox_kind must not be empty".into()),
            Some(_) => return Err("inbox_kind must be a string".into()),
        };
        let raw_legacy_kind = match obj.get("kind") {
            Some(Value::Null) | None => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.as_str()),
            Some(Value::String(_)) => None,
            Some(_) => return Err("inbox kind must be a string".into()),
        };

        let inbox_kind = match (raw_inbox_kind, raw_legacy_kind) {
            (Some(ik), Some(lk)) => {
                let primary = InboxItemKind::parse(ik)?;
                if primary != InboxItemKind::Digest {
                    let legacy = InboxItemKind::parse(lk)?;
                    if legacy != primary {
                        return Err(format!(
                            "conflicting inbox_kind '{}' and kind '{}'",
                            primary.as_str(),
                            legacy.as_str()
                        ));
                    }
                }
                primary
            }
            (Some(ik), None) => InboxItemKind::parse(ik)?,
            (None, Some(lk)) => match InboxItemKind::parse(lk) {
                Ok(k) => k,
                Err(_) if fallback_kind == Some(InboxItemKind::Digest) => InboxItemKind::Digest,
                Err(e) => return Err(e),
            },
            (None, None) => fallback_kind
                .ok_or_else(|| "inbox node missing required 'inbox_kind'".to_string())?,
        };

        let body_status = match obj.get("status") {
            Some(Value::Null) | None => None,
            Some(Value::String(s)) => Some(InboxItemStatus::parse(s)?),
            Some(_) => return Err("inbox status must be a string".into()),
        };
        let tag_status = InboxItemStatus::from_status_tags(tags)?;
        let status = match (body_status, tag_status) {
            (Some(bs), Some(ts)) if bs != ts => {
                return Err(format!(
                    "conflicting inbox status '{}' vs tag '{}'",
                    bs.as_str(),
                    ts.status_tag()
                ));
            }
            (Some(bs), _) => bs,
            (None, Some(ts)) => ts,
            (None, None) => InboxItemStatus::Pending,
        };

        let raw_blocked_kind = match obj.get("blocked_kind") {
            Some(Value::Null) | None => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => return Err("inbox blocked_kind must be a string".into()),
        };
        let blocked_kind = normalize_blocked_kind(raw_blocked_kind, inbox_kind.as_str());

        let body_attention = match obj.get("attention_reason") {
            Some(Value::Null) | None => None,
            Some(Value::String(s)) => Some(AttentionReason::parse(s)?),
            Some(_) => return Err("inbox attention_reason must be a string".into()),
        };
        let tag_attention = AttentionReason::from_tags(tags)?;
        let attention_reason = match (body_attention, tag_attention) {
            (Some(ba), Some(ta)) if ba != ta => {
                return Err(format!(
                    "conflicting inbox attention_reason '{}' vs tag '{}'",
                    ba.as_str(),
                    ta.tag_str()
                ));
            }
            (Some(ba), _) => ba,
            (None, Some(ta)) => ta,
            (None, None) => inbox_kind.infer_attention_reason(Some(blocked_kind.as_str())),
        };

        let mut payload = obj.clone();
        for reserved in ["inbox_kind", "status", "attention_reason", "blocked_kind"] {
            payload.remove(reserved);
        }

        Ok(Self {
            inbox_kind,
            status,
            attention_reason,
            blocked_kind,
            payload,
        })
    }

    /// Decodes a Store [`Node`] (canonical typed [`InboxNode`] or legacy pre-schema `inbox` /
    /// `digest` row) without panics or silent error swallowing.
    pub fn from_node_compat(node: &Node) -> Result<Self, String> {
        if !Self::is_inbox_or_digest_node(node) {
            return Err(format!(
                "node '{}' has tags {:?}, expected '{INBOX_NODE_KIND}'",
                node.id, node.tags
            ));
        }
        let fallback = if node.has_tag(INBOX_KIND_DIGEST) && !node.has_tag(INBOX_NODE_KIND) {
            Some(InboxItemKind::Digest)
        } else {
            Some(InboxItemKind::InputRequest)
        };
        Self::from_body_compat(&node.body, &node.tags, fallback)
            .map_err(|e| format!("inbox node '{}': {e}", node.id))
    }

    /// Transitions this [`InboxNode`] to `next_status` and produces the canonical `(tags, body)`
    /// pair preserving all non-status/non-attention tags (such as wait-target and `channel:*` tags).
    pub fn transition_tags_and_body(
        &mut self,
        existing_tags: &[String],
        next_status: InboxItemStatus,
    ) -> Result<(Vec<String>, Value), String> {
        self.status = next_status;
        let tags = canonical_inbox_tags(existing_tags, self.status, self.attention_reason)?;
        let body = self.to_body()?;
        Ok((tags, body))
    }
}

impl TypedNode for InboxNode {
    const KIND: &'static str = INBOX_NODE_KIND;

    fn schema() -> NodeSchema {
        let schema_json = json!({
            "type": "object",
            "required": ["inbox_kind", "status", "attention_reason"],
            "properties": {
                "inbox_kind": {
                    "type": "string",
                    "enum": InboxItemKind::ALL.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
                },
                "status": {
                    "type": "string",
                    "enum": InboxItemStatus::ALL_STATUS_TAGS
                        .iter()
                        .filter_map(|s| s.strip_prefix("status:"))
                        .collect::<Vec<_>>(),
                },
                "attention_reason": {
                    "type": "string",
                    "enum": AttentionReason::ALL.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
                },
                "blocked_kind": { "type": "string", "minLength": 1 },
            },
            "additionalProperties": true,
        });
        NodeSchema::new(NodeKind::new(INBOX_NODE_KIND).expect("valid inbox NodeKind"))
            .with_required_fields(["inbox_kind", "status", "attention_reason"])
            .with_allowed_status_tags(InboxItemStatus::ALL_STATUS_TAGS.iter().copied())
            .with_require_status_tag(true)
            .with_json_schema(schema_json)
    }

    fn extra_tags(&self) -> Vec<String> {
        let mut tags = if self.status.is_pending() {
            vec![self.status.status_tag().to_string(), self.attention_reason.to_tag()]
        } else {
            vec![self.status.status_tag().to_string()]
        };
        if self.inbox_kind == InboxItemKind::DecisionRequest
            && self
                .payload
                .get(crate::decision::DECISION_PACKET_FIELD)
                .is_some_and(Value::is_object)
        {
            tags.push(crate::decision::DECISION_NODE_TAG.to_string());
        }
        tags
    }
}

/// Canonical typed directed edge (`kind = "inbox_for"`) linking an [`InboxNode`] (`inbox`) to the
/// subject Store entity (`task`, `goal`, `message`, `feedback`, `knowledge`, `digest`, `branch`,
/// `request`) or actor (`human:*`, `agent:*`, `role:*`) it concerns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InboxSubjectEdge;

impl TypedEdge for InboxSubjectEdge {
    const KIND: &'static str = EDGE_KIND_INBOX_FOR;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(
            EdgeKind::new(EDGE_KIND_INBOX_FOR).expect("valid inbox_for EdgeKind"),
            [NodeKind::new(INBOX_NODE_KIND).expect("valid inbox NodeKind")],
            INBOX_SUBJECT_NODE_KINDS
                .iter()
                .map(|k| NodeKind::new(*k).expect("valid inbox_for target NodeKind")),
        )
        .with_to_actors([
            ActorHandleKind::Human,
            ActorHandleKind::Agent,
            ActorHandleKind::Role,
        ])
    }
}

/// Canonical typed directed edge (`kind = "resolves"`) recording durable provenance when a
/// lifecycle transition closes or satisfies a linked Store entity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResolvesEdge;

impl TypedEdge for ResolvesEdge {
    const KIND: &'static str = EDGE_KIND_RESOLVES;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(
            EdgeKind::new(EDGE_KIND_RESOLVES).expect("valid resolves EdgeKind"),
            RESOLVES_SOURCE_NODE_KINDS
                .iter()
                .map(|k| NodeKind::new(*k).expect("valid resolves source NodeKind")),
            RESOLVES_TARGET_NODE_KINDS
                .iter()
                .map(|k| NodeKind::new(*k).expect("valid resolves target NodeKind")),
        )
    }
}

fn superseded_by_edge_schema() -> EdgeSchema {
    // Matches `packages/{tasks,swarm,diff}` (`EdgeSchema::any`) for conflict-free co-registration,
    // allowing `inbox` and `flywheel_binding` endpoints alongside `task` and `diff` nodes.
    EdgeSchema::any(EdgeKind::new(EDGE_KIND_SUPERSEDED_BY).expect("valid superseded_by EdgeKind"))
}

/// [`GraphSchemaProvider`] registering [`InboxNode`], [`InboxSubjectEdge`], [`ResolvesEdge`], and
/// `superseded_by` in O(1) inside `ProtectedWrites` with zero additional `store.commit.before`
/// hooks.
#[derive(Debug, Clone, Copy, Default)]
pub struct InboxGraphSchemas;

impl GraphSchemaProvider for InboxGraphSchemas {
    fn register_graph_schemas(&self, sink: &mut dyn GraphSchemaSink) -> Result<(), String> {
        register_typed_node_into::<InboxNode>(sink)?;
        register_typed_edge_into::<InboxSubjectEdge>(sink)?;
        register_typed_edge_into::<ResolvesEdge>(sink)?;
        sink.register_edge(superseded_by_edge_schema())?;
        Ok(())
    }
}

/// Registers all `packages/services` typed node and edge schemas (`inbox`, `inbox_for`, `tool`,
/// `blob_ref`, and `kind:policy`) into `registry`.
pub fn register_services_graph_schemas(registry: &mut GraphSchemaRegistry) -> Result<(), String> {
    register_inbox_graph_schemas(registry)?;
    for kind in [
        crate::tool_access::TOOL_NODE_KIND,
        crate::blobs::BLOB_REF_TAG,
        "kind:human",
        "kind:agent",
        "kind:policy",
        "kind:rbac_policy",
        "kind:plugin_policy",
        "kind:elevation",
        "kind:channel_acl",
    ] {
        let schema = NodeSchema::new(NodeKind::new(kind)?);
        if registry.node_schema(kind).is_none_or(|cur| cur != &schema) {
            registry.register_node(schema)?;
        }
    }
    Ok(())
}

/// Registers [`InboxNode`] (`inbox`), [`InboxSubjectEdge`] (`inbox_for`), [`ResolvesEdge`]
/// (`resolves`), and `superseded_by` into `registry`.
pub fn register_inbox_graph_schemas(registry: &mut GraphSchemaRegistry) -> Result<(), String> {
    registry.register_typed_node::<InboxNode>()?;
    registry.register_typed_edge::<InboxSubjectEdge>()?;
    registry.register_typed_edge::<ResolvesEdge>()?;
    registry.register_edge(superseded_by_edge_schema())?;
    Ok(())
}

/// Computes canonical normalized tags for an inbox (or legacy standalone `digest`) node: preserves
/// its primary kind and all non-`status:*`/non-`attention:*` tags (e.g. wait-target tags), attaches the
/// single `status:<status>` tag, and carries `attention:<reason>` iff `status.is_pending()`.
pub fn canonical_inbox_tags(
    existing_tags: &[String],
    status: InboxItemStatus,
    attention_reason: AttentionReason,
) -> Result<Vec<String>, String> {
    let mut raw: Vec<String> = existing_tags
        .iter()
        .filter(|t| !t.starts_with("status:") && !t.starts_with(ATTENTION_TAG_PREFIX))
        .cloned()
        .collect();
    if !raw.iter().any(|t| t == INBOX_NODE_KIND || t == INBOX_KIND_DIGEST) {
        raw.push(INBOX_NODE_KIND.to_string());
    }
    raw.push(status.status_tag().to_string());
    if status.is_pending() {
        raw.push(attention_reason.to_tag());
    }
    normalize_tags(&raw)
}

pub fn normalize_blocked_kind(explicit: Option<&str>, inbox_kind: &str) -> String {
    if let Some(b) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return b.to_string();
    }
    let k = inbox_kind.trim();
    if k.is_empty() {
        INBOX_KIND_INPUT_REQUEST.to_string()
    } else {
        k.to_string()
    }
}

/// Returns the first linked subject [`Handle`] referenced by an outgoing [`InboxSubjectEdge`]
/// (`inbox_for`) on `inbox_id`, if any.
pub fn inbox_subject_handle(store: &dyn StoreBackend, inbox_id: &str) -> Result<Option<Handle>, String> {
    let edges = store.edges_typed::<InboxSubjectEdge>(Some(inbox_id), None)?;
    Ok(edges.into_iter().next().map(|e| e.dst))
}

/// Request payload for opening a canonical [`InboxItemKind::DecisionRequest`] [`InboxNode`].
#[derive(Debug, Clone)]
pub struct DecisionInboxReq {
    pub decision_kind: DecisionPromptKind,
    pub question: String,
    pub title: Option<String>,
    pub context: Option<String>,
    pub options: Vec<String>,
    pub requested_by: String,
    pub target_handles: Vec<String>,
    pub subject: Option<Handle>,
    pub metadata: Option<Value>,
}

/// Opens a canonical pending [`InboxItemKind::DecisionRequest`] [`InboxNode`] (`attention_reason =
/// "decision"`), emits [`DECISION_REQUESTED_EVENT`], and links `req.subject` via
/// [`InboxSubjectEdge`] (`inbox_for`) in one atomic commit.
pub fn create_decision_inbox_node(
    store: &dyn StoreBackend,
    req: DecisionInboxReq,
) -> Result<(String, u64), String> {
    let question = validate_non_empty("decision question", &req.question)?.to_string();
    let requested_by = canonical_caller_principal(validate_non_empty(
        "decision requested_by",
        &req.requested_by,
    )?)?;
    let mut clean_options: Vec<String> = Vec::with_capacity(req.options.len());
    for opt in &req.options {
        let trimmed = opt.trim();
        if trimmed.is_empty() {
            return Err("decision options must not contain empty strings".into());
        }
        if !clean_options.iter().any(|o| o == trimmed) {
            clean_options.push(trimmed.to_string());
        }
    }
    if req.decision_kind == DecisionPromptKind::Choice && clean_options.len() < 2 {
        return Err("choice decision requires at least 2 distinct non-empty options".into());
    }
    let explicit_handles = req.target_handles.clone();
    let handles = if req.target_handles.is_empty() {
        vec!["role:human".to_string(), requested_by.clone()]
    } else {
        req.target_handles
    };
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let context = req
        .context
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let metadata = req.metadata.filter(|v| !v.is_null());
    let subject_ref = req.subject.as_ref().map(|h| match h {
        Handle::Node(id) => id.clone(),
        other => other.to_string(),
    });
    let created_at = store.now_ms();
    let dkind = req.decision_kind;

    let spec = InboxCreateSpec {
        id_prefix: "inbox_decision",
        node_owner: requested_by.clone(),
        event_kind: DECISION_REQUESTED_EVENT.to_string(),
        event_actor: requested_by.clone(),
        handles,
    };

    create_typed_inbox_node_and_emit(store, spec, req.subject, move |id| {
        let mut node = InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("request_id", json!(id))
            .with_field("decision_kind", json!(dkind.as_str()))
            .with_field("prompt", json!(question))
            .with_field("principal", json!(requested_by))
            .with_field("requested_by", json!(requested_by))
            .with_field("created_at", json!(created_at));
        if !clean_options.is_empty() {
            node.payload.insert("options".into(), json!(clean_options));
        }
        if let Some(ref t) = title {
            node.payload.insert("title".into(), json!(t));
        }
        if let Some(ref c) = context {
            node.payload.insert("context".into(), json!(c));
        }
        if let Some(ref sr) = subject_ref {
            node.payload.insert("target_ref".into(), json!(sr));
        }
        if let Some(ref m) = metadata {
            node.payload.insert("metadata".into(), m.clone());
        }
        if !explicit_handles.is_empty() {
            node.payload.insert("handles".into(), json!(explicit_handles));
        }
        node
    })
}

/// Validates a human decision answer against a `decision_request` [`InboxNode`]'s canonical
/// non-empty and [`DecisionPromptKind::Choice`] / `options` constraints, returning the trimmed
/// answer string on success.
pub fn validate_decision_answer(inbox: &InboxNode, raw_answer: &str) -> Result<String, String> {
    let ans = raw_answer.trim();
    if ans.is_empty() {
        return Err("decision response requires non-empty 'answer'".to_string());
    }
    // Canonical DecisionPacket nodes accept both declared option_id choices (validated as a
    // strict foreign key by `decision::apply_decision_mutation` and
    // `decision::validate_decision_commit_ops`) and freeform `other_direction` answers.
    if crate::decision::inbox_has_canonical_decision_packet(inbox) {
        return Ok(ans.to_string());
    }
    let dkind = inbox
        .payload
        .get("decision_kind")
        .and_then(Value::as_str)
        .map(DecisionPromptKind::parse)
        .transpose()?;
    let allowed_opts: Vec<&str> = inbox
        .payload
        .get("options")
        .or_else(|| inbox.payload.get("choices"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if (dkind == Some(DecisionPromptKind::Choice) || !allowed_opts.is_empty())
        && !allowed_opts.is_empty()
        && !allowed_opts.contains(&ans)
    {
        return Err(format!(
            "decision answer '{ans}' is not one of allowed options {allowed_opts:?}"
        ));
    }
    Ok(ans.to_string())
}

pub(crate) const EDGE_KIND_AWAITS_READ: &str = "awaits";

/// Caller-supplied target-scoping context for resolving `decision_request` / `input_request` items.
#[derive(Debug, Clone, Copy, Default)]
pub struct InboxResponderScope<'a> {
    /// Canonical human/role wait targets projected by the caller (e.g. from Swarm wait tags).
    pub wait_targets: &'a [String],
    /// Active Store tenancy used to authorize explicit Store `Owner` overrides.
    pub tenancy: Option<&'a TenancyMode>,
    /// Explicit Store `Owner` override flag; when authorized, records `overridden_target`.
    pub override_target: bool,
}

#[derive(Default)]
pub(crate) struct CollectedHumanTargets {
    pub(crate) humans: BTreeSet<String>,
    pub(crate) role_human: bool,
    pub(crate) role_owner: bool,
    pub(crate) role_admin: bool,
}

impl CollectedHumanTargets {
    pub(crate) fn is_empty(&self) -> bool {
        self.humans.is_empty() && !self.role_human && !self.role_owner && !self.role_admin
    }

    pub(crate) fn collect<'a>(&mut self, items: impl IntoIterator<Item = &'a str>) {
        for raw in items {
            let t = raw.trim();
            if is_human_principal(t) {
                self.humans.insert(t.to_ascii_lowercase());
            } else if t.eq_ignore_ascii_case("role:human") {
                self.role_human = true;
            } else if t.eq_ignore_ascii_case("role:owner") {
                self.role_owner = true;
            } else if t.eq_ignore_ascii_case("role:admin") {
                self.role_admin = true;
            }
        }
    }

    pub(crate) fn formatted(&self) -> String {
        let mut parts: Vec<String> = self.humans.iter().cloned().collect();
        if self.role_owner {
            parts.push("role:owner".into());
        }
        if self.role_admin {
            parts.push("role:admin".into());
        }
        parts.join(",")
    }
}

#[derive(Debug, Clone, Copy)]
struct InboxCallerAuth {
    is_owner: bool,
    is_admin: bool,
    multi_user: bool,
}

fn caller_owner_admin_flags(
    store: &dyn StoreBackend,
    caller: &str,
    tenancy: Option<&TenancyMode>,
) -> Result<InboxCallerAuth, String> {
    let p = caller.trim();
    let actor_node = store.node_get(p)?.filter(|n| !n.deleted);
    if actor_node.as_ref().is_some_and(is_actor_node_disabled_or_revoked) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}caller '{p}' is disabled, suspended, or revoked"
        ));
    }
    let resolved = resolve_store_tenancy(store, tenancy)?;
    if let Some(t @ TenancyMode::MultiUser { .. }) = resolved.as_ref() {
        if p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            || !tenancy_has_human_member_or_above(t, p)
        {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}caller '{p}' is not an active non-guest store member"
            ));
        }
        return Ok(InboxCallerAuth {
            is_owner: tenancy_has_human_owner(t, p),
            is_admin: tenancy_has_human_admin(t, p),
            multi_user: true,
        });
    }
    let node_owner = actor_node.as_ref().is_some_and(|n| n.has_tag("role:owner"));
    let node_admin = actor_node.as_ref().is_some_and(|n| n.has_tag("role:admin"));
    if is_multi_user_backend(store)? {
        if p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            || (!node_owner
                && !node_admin
                && actor_node.as_ref().is_some_and(|n| n.has_tag("role:guest")))
        {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}caller '{p}' is not an active non-guest store member"
            ));
        }
        return Ok(InboxCallerAuth {
            is_owner: node_owner,
            is_admin: node_admin,
            multi_user: true,
        });
    }
    if let Some(t) = resolved.as_ref() {
        return Ok(InboxCallerAuth {
            is_owner: tenancy_has_human_owner(t, p),
            is_admin: tenancy_has_human_admin(t, p),
            multi_user: false,
        });
    }
    if node_owner || node_admin {
        return Ok(InboxCallerAuth {
            is_owner: node_owner,
            is_admin: node_admin,
            multi_user: false,
        });
    }
    Ok(InboxCallerAuth {
        is_owner: p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL),
        is_admin: false,
        multi_user: false,
    })
}

fn check_inbox_target_responder_with_auth(
    store: &dyn StoreBackend,
    node: &Node,
    caller: &Caller,
    scope: InboxResponderScope<'_>,
) -> Result<(Option<String>, InboxCallerAuth), String> {
    if !caller.is_human() {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}only human callers may respond to inbox input prompts"
        ));
    }
    let caller_trim = caller.principal.trim();
    let auth = caller_owner_admin_flags(store, caller_trim, scope.tenancy)?;
    let mut targets = CollectedHumanTargets::default();
    targets.collect(scope.wait_targets.iter().map(String::as_str));
    if targets.is_empty() {
        let awaits = store.edge_list_kind(Some(&node.id), None, Some(EDGE_KIND_AWAITS_READ))?;
        targets.collect(awaits.iter().map(|e| e.dst.as_str()));
    }
    if targets.is_empty() {
        for key in ["handles", "target_handles"] {
            if let Some(arr) = node.body.get(key).and_then(Value::as_array) {
                targets.collect(arr.iter().filter_map(Value::as_str));
            }
        }
    }
    let caller_lc = caller_trim.to_ascii_lowercase();
    let overridden = if targets.is_empty()
        || targets.role_human
        || targets.humans.contains(&caller_lc)
        || (targets.role_owner && auth.is_owner)
        || (targets.role_admin && (auth.is_owner || auth.is_admin))
    {
        None
    } else {
        let target_list = targets.formatted();
        if scope.override_target && auth.is_owner {
            Some(target_list)
        } else {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}caller '{caller_trim}' is not a listed target for inbox item '{}' (targeted to [{target_list}]; Store Owner must pass override_target=true)",
                node.id
            ));
        }
    };
    // Keep the Owner-only check after target matching and free of trigger details so
    // untargeted or non-Owner callers never learn whether a card is a computer approval.
    if auth.multi_user && !auth.is_owner && is_computer_approval_inbox_body(&node.body) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}caller '{caller_trim}' cannot resolve inbox item '{}' (requires active Store Owner)",
            node.id
        ));
    }
    Ok((overridden, auth))
}

/// Authorizes `caller` to resolve a targeted `decision_request` or `input_request` node.
///
/// Returns `Ok(None)` when `caller` is a listed target (or the item has no specific human/role
/// restriction), `Ok(Some(overridden_target))` when a Store `Owner` supplies `override_target = true`,
/// and `Err("permission denied: ...")` otherwise.
pub fn check_inbox_target_responder(
    store: &dyn StoreBackend,
    node: &Node,
    caller: &Caller,
    scope: InboxResponderScope<'_>,
) -> Result<Option<String>, String> {
    check_inbox_target_responder_with_auth(store, node, caller, scope).map(|(ot, _)| ot)
}

/// Records an audited `overridden_target` annotation and `decision.resolved` audit event when a
/// Store `Owner` overrides a non-inbox (e.g. task-backed) decision item.
pub fn record_decision_override_audit(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    overridden_target: &str,
) -> Result<(), String> {
    let now = store.now_ms();
    store
        .commit_as(
            caller,
            &[],
            &[
                CommitOp::PatchNode {
                    id: node_id.to_string(),
                    patch: json!({ "overridden_target": overridden_target }),
                    actor: caller.principal.clone(),
                },
                CommitOp::EmitEvent {
                    kind: DECISION_RESOLVED_EVENT.into(),
                    actor: caller.principal.clone(),
                    target: node_id.to_string(),
                    payload: json!({
                        "node_id": node_id,
                        "resolved_by": caller.principal,
                        "resolved_at": now,
                        "overridden_target": overridden_target,
                    }),
                },
            ],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Resolves or cancels a pending [`InboxItemKind::DecisionRequest`] [`InboxNode`] atomically with
/// CAS protection, validating `choice` options, preserving creator `node.owner`, flipping
/// `status:pending -> status:responded|cancelled`, clearing `attention:decision`, and emitting
/// [`DECISION_RESOLVED_EVENT`].
pub fn resolve_decision_inbox_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    answer: Option<&str>,
    cancelled: bool,
) -> Result<Node, String> {
    resolve_decision_inbox_node_scoped(
        store,
        caller,
        node_id,
        answer,
        cancelled,
        InboxResponderScope::default(),
    )
}

/// Like [`resolve_decision_inbox_node`], enforcing [`InboxResponderScope`] target restrictions and
/// auditing explicit Store `Owner` overrides via `overridden_target`.
pub fn resolve_decision_inbox_node_scoped(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    answer: Option<&str>,
    cancelled: bool,
    scope: InboxResponderScope<'_>,
) -> Result<Node, String> {
    if !caller.is_human() {
        return Err("only human callers may resolve decision requests".into());
    }
    let node = store
        .node_get(node_id)
        .map_err(|e| e.to_string())?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("decision inbox item '{node_id}' not found"))?;
    if !node.has_tag(INBOX_NODE_KIND) || node.has_tag("task") {
        return Err(format!(
            "node '{node_id}' has tags {:?}, expected '{INBOX_NODE_KIND}'",
            node.tags
        ));
    }
    let mut inbox = InboxNode::from_node_compat(&node)?;
    if inbox.inbox_kind != InboxItemKind::DecisionRequest {
        return Err(format!(
            "inbox item '{node_id}' has kind '{}', expected '{INBOX_KIND_DECISION_REQUEST}'",
            inbox.inbox_kind.as_str()
        ));
    }
    if crate::decision::is_canonical_decision_node(&node) {
        return Err(format!(
            "canonical decision '{node_id}' must be transitioned via apply_decision_mutation"
        ));
    }
    let (overridden_target, auth) =
        check_inbox_target_responder_with_auth(store, &node, caller, scope)?;
    if !inbox.status.is_pending() {
        return Err(format!(
            "decision '{node_id}' already resolved (status '{}')",
            inbox.status.as_str()
        ));
    }

    if let Some(updated) = resolve_decision_quorum_vote(DecisionQuorumVoteReq {
        store,
        caller,
        node: &node,
        inbox: &mut inbox,
        answer,
        cancelled,
        tenancy: scope.tenancy,
        overridden_target: overridden_target.as_deref(),
    })? {
        return Ok(updated);
    }

    let resolved_at_ms = store.now_ms();
    let requester = inbox
        .payload
        .get("requested_by")
        .or_else(|| inbox.payload.get("principal"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let (next_status, clean_answer) = if cancelled {
        (InboxItemStatus::Cancelled, None)
    } else {
        let raw = answer
            .ok_or_else(|| "decision response requires non-empty 'answer'".to_string())?;
        let ans = validate_decision_answer(&inbox, raw)?;
        (InboxItemStatus::Responded, Some(ans))
    };

    inbox.payload.insert("resolved_by".into(), json!(caller.principal));
    inbox.payload.insert("resolved_at".into(), json!(resolved_at_ms));
    let response_val = if cancelled {
        json!({ "cancelled": true })
    } else {
        let ans = clean_answer.as_deref().unwrap_or_default();
        inbox.payload.insert("answer".into(), json!(ans));
        json!({ "text": ans, "value": ans })
    };
    inbox.payload.insert("response".into(), response_val.clone());
    if let Some(ref ot) = overridden_target {
        inbox.payload.insert("overridden_target".into(), json!(ot));
    }

    let (next_tags, new_body) = inbox.transition_tags_and_body(&node.tags, next_status)?;
    let mut handles = vec![format!("node:{}", node.id)];
    if let Some(ref req_by) = requester {
        if let Ok(canon) = canonical_caller_principal(req_by) {
            handles.push(canon);
        }
    }
    let mut ev_payload = json!({
        "node_id": node.id,
        "request_id": node.id,
        "status": next_status.as_str(),
        "cancelled": cancelled,
        "answer": clean_answer,
        "response": response_val,
        "resolved_by": caller.principal,
        "resolved_at": resolved_at_ms,
        "handles": handles,
    });
    if let Some(ref ot) = overridden_target {
        ev_payload["overridden_target"] = json!(ot);
    }
    let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
    let ops = [
        CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: next_tags,
            owner: node.owner.clone(),
            body: new_body,
        },
        CommitOp::EmitEvent {
            kind: DECISION_RESOLVED_EVENT.into(),
            actor: caller.principal.clone(),
            target: node.id.clone(),
            payload: ev_payload,
        },
    ];
    // Stamp Directive provenance for Store-verified MultiUser Owners resolving computer
    // approvals (including empty-roster store:meta Stores without a CommitAuthResolver);
    // Store::commit_with_meta clamps downward against any tighter default CommitMeta and
    // preserves any pre-set initiating_principal.
    let meta = if auth.multi_user
        && auth.is_owner
        && is_computer_approval_inbox_body(&node.body)
        && crate::rbac::members::is_store_owner_caller(store, &caller.principal)?
    {
        CommitMeta {
            provenance: Some(CommitProvenance::Directive),
            caller_privilege: Some(CommitPrivilege::Owner),
            ..Default::default()
        }
    } else {
        CommitMeta::default()
    };
    store.commit_with_meta(&caller.principal, &pre, &ops, &meta).map_err(|e| e.to_string())?;
    store
        .node_get(&node.id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("node '{}' missing after commit", node.id))
}

/// Resolves or cancels a pending [`InboxItemKind::InputRequest`] [`InboxNode`] atomically with CAS,
/// enforcing [`InboxResponderScope`] target restrictions and emitting [`INPUT_RESPONDED_EVENT`].
pub fn resolve_input_inbox_node_scoped(
    store: &dyn StoreBackend,
    caller: &Caller,
    node: &Node,
    cancelled: bool,
    response_obj: Value,
    scope: InboxResponderScope<'_>,
) -> Result<(CommitResult, Node), String> {
    let overridden_target = check_inbox_target_responder(store, node, caller, scope)?;
    let cur_status = node
        .body
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("pending");
    if !cur_status.eq_ignore_ascii_case("pending") {
        return Err(format!("inbox item '{}' is already {cur_status}", node.id));
    }
    let next_status_enum =
        if cancelled { InboxItemStatus::Cancelled } else { InboxItemStatus::Responded };
    let now = epoch_now_ms();
    let agent = node
        .body
        .get("agent")
        .or_else(|| node.body.get("principal"))
        .and_then(Value::as_str)
        .unwrap_or(&node.owner)
        .trim()
        .to_string();
    let agent_handle = if agent.contains(':') { agent } else { format!("agent:{agent}") };
    let mut inbox =
        InboxNode::from_body_compat(&node.body, &node.tags, Some(InboxItemKind::InputRequest))?;
    inbox.payload.insert("responded_by".into(), Value::String(caller.principal.clone()));
    inbox.payload.insert("responded_ms".into(), json!(now));
    inbox.payload.insert("response".into(), response_obj.clone());
    if let Some(ref ot) = overridden_target {
        inbox.payload.insert("overridden_target".into(), json!(ot));
    }
    let (next_tags, updated_body) =
        inbox.transition_tags_and_body(&node.tags, next_status_enum)?;
    let mut event_payload = json!({
        "node_id": node.id,
        "request_id": node.id,
        "status": next_status_enum.as_str(),
        "cancelled": cancelled,
        "responded_by": caller.principal,
        "responded_ms": now,
        "response": response_obj,
        "handles": ["role:human", agent_handle, format!("node:{}", node.id)],
    });
    if let Some(ref ot) = overridden_target {
        event_payload["overridden_target"] = json!(ot);
    }
    let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
    let ops = [
        CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: next_tags,
            owner: node.owner.clone(),
            body: updated_body,
        },
        CommitOp::EmitEvent {
            kind: INPUT_RESPONDED_EVENT.into(),
            actor: caller.principal.clone(),
            target: node.id.clone(),
            payload: event_payload,
        },
    ];
    let commit_res = store.commit_as(caller, &pre, &ops).map_err(|e| match e {
        CommitError::PreconditionFailed(msg) => format!("precondition failed: {msg}"),
        other => other.to_string(),
    })?;
    let fresh = store
        .node_get(&node.id)?
        .ok_or_else(|| format!("inbox node '{}' not found after commit", node.id))?;
    Ok((commit_res, fresh))
}

pub(crate) fn parse_review_verdict(verdict: &str) -> Result<&'static str, String> {
    match verdict.trim().to_ascii_lowercase().as_str() {
        "approve" | "approved" => Ok("approve"),
        "changes" | "request_changes" | "reject" => Ok("changes"),
        other => Err(format!("invalid review verdict '{other}' (expected 'approve' or 'changes')")),
    }
}

fn build_review_inbox_resolution(
    node: &Node,
    mut inbox: InboxNode,
    resolved_by: &str,
    event_actor: &str,
    clean_verdict: &str,
    clean_comment: Option<&str>,
    resolved_at_ms: i64,
) -> Result<StoreAfterCommit, CommitError> {
    inbox.payload.insert("verdict".into(), json!(clean_verdict));
    if let Some(c) = clean_comment {
        inbox.payload.insert("comment".into(), json!(c));
    }
    inbox.payload.insert("resolved_by".into(), json!(resolved_by));
    inbox.payload.insert("resolved_at".into(), json!(resolved_at_ms));
    inbox.payload.insert(
        "response".into(),
        json!({ "verdict": clean_verdict, "comment": clean_comment }),
    );
    let (next_tags, new_body) = inbox
        .transition_tags_and_body(&node.tags, InboxItemStatus::Resolved)
        .map_err(CommitError::Validation)?;
    Ok(StoreAfterCommit {
        preconditions: vec![Precondition::NodeVersion {
            id: node.id.clone(),
            expected: node.version,
        }],
        ops: vec![
            CommitOp::PutNode {
                id: Some(node.id.clone()),
                tags: next_tags,
                owner: node.owner.clone(),
                body: new_body,
            },
            CommitOp::EmitEvent {
                kind: REVIEW_RESPONDED_EVENT.into(),
                actor: event_actor.to_string(),
                target: node.id.clone(),
                payload: json!({
                    "node_id": node.id,
                    "verdict": clean_verdict,
                    "comment": clean_comment,
                    "resolved_by": resolved_by,
                }),
            },
        ],
        on_ok_emit: Vec::new(),
    })
}

fn commit_review_inbox_resolution(
    store: &dyn StoreBackend,
    caller: &Caller,
    node: &Node,
    inbox: InboxNode,
    clean_verdict: &str,
    clean_comment: Option<&str>,
) -> Result<(), CommitError> {
    let plan = build_review_inbox_resolution(
        node,
        inbox,
        &caller.principal,
        &caller.principal,
        clean_verdict,
        clean_comment,
        epoch_now_ms(),
    )?;
    store.commit_as(caller, &plan.preconditions, &plan.ops).map(|_| ())
}

pub fn resolve_review_inbox_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    verdict: &str,
    comment: Option<&str>,
) -> Result<Node, String> {
    if !caller.is_human() {
        return Err("only human callers may resolve review requests".into());
    }
    let clean_verdict = parse_review_verdict(verdict)?;
    let clean_comment = comment.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let node = store
        .node_get(node_id)
        .map_err(|e| e.to_string())?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("review inbox item '{node_id}' not found"))?;
    if node.has_tag("task") {
        return Err(format!(
            "task '{node_id}' reviews must be routed through canonical task_review"
        ));
    }
    if !node.has_tag(INBOX_NODE_KIND) {
        return Err(format!(
            "node '{node_id}' has tags {:?}, expected '{INBOX_NODE_KIND}'",
            node.tags
        ));
    }
    let inbox = InboxNode::from_node_compat(&node)?;
    if inbox.inbox_kind != InboxItemKind::ReviewRequest {
        return Err(format!(
            "inbox item '{node_id}' has kind '{}', expected '{INBOX_KIND_REVIEW_REQUEST}'",
            inbox.inbox_kind.as_str()
        ));
    }
    if let Some(tid) = inbox
        .payload
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Err(format!(
            "inbox review '{node_id}' targets task '{tid}' and must be routed through canonical task_review"
        ));
    }
    if !inbox.status.is_pending() {
        return Err(format!(
            "inbox review '{node_id}' already resolved (status '{}')",
            inbox.status.as_str()
        ));
    }
    if clean_verdict == "approve"
        && node.owner.trim().eq_ignore_ascii_case(caller.principal.trim())
    {
        return Err(format!(
            "self-approval forbidden on '{node_id}': '{}' is the review requester",
            caller.principal
        ));
    }

    commit_review_inbox_resolution(
        store,
        caller,
        &node,
        inbox,
        clean_verdict,
        clean_comment.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    store
        .node_get(&node.id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("node '{}' missing after commit", node.id))
}

const MAX_LINKED_REVIEW_INBOX_SCAN: usize = 200;

/// Closes pending `review_request` inbox nodes directly linked to `task_id` (via `inbox_for`,
/// `task_id`, `target_ref`, or `node_id`) after canonical `task_review` has already recorded the
/// verdict, enforced task self-approval, and transitioned the task out of `in_review`.
pub fn resolve_task_linked_review_inbox_nodes(
    store: &dyn StoreBackend,
    caller: &Caller,
    task_id: &str,
    verdict: &str,
    comment: Option<&str>,
) -> Result<Vec<String>, String> {
    if !caller.is_human() {
        return Err("only human callers may resolve review requests".into());
    }
    let tid = task_id.trim();
    if tid.is_empty() {
        return Ok(Vec::new());
    }
    let clean_verdict = parse_review_verdict(verdict)?;
    let clean_comment = comment.map(str::trim).filter(|s| !s.is_empty());
    let mut cands = std::collections::BTreeMap::new();
    let dst = Handle::Node(tid.to_string());
    for edge in store.edges_typed::<InboxSubjectEdge>(None, Some(&dst))? {
        if let Some(n) = store.node_get(&edge.src)?.filter(|n| !n.deleted) {
            cands.insert(n.id.clone(), n);
        }
    }
    let exclude_tags = InboxItemStatus::ALL_STATUS_TAGS
        .iter()
        .copied()
        .filter(|t| *t != "status:pending")
        .map(str::to_string)
        .collect();
    let pending = store.node_query(NodeQuery {
        tags: vec![INBOX_NODE_KIND.into()],
        exclude_tags,
        limit: Some(MAX_LINKED_REVIEW_INBOX_SCAN),
        ..Default::default()
    })?;
    for n in pending {
        if !n.deleted && !cands.contains_key(&n.id) && inbox_body_refs_task(&n.body, tid) {
            cands.insert(n.id.clone(), n);
        }
    }
    let mut resolved = Vec::new();
    for node in cands.values() {
        let Some(inbox) = pending_review_request_inbox(node) else { continue };
        match commit_review_inbox_resolution(
            store,
            caller,
            node,
            inbox,
            clean_verdict,
            clean_comment,
        ) {
            Ok(()) => resolved.push(node.id.clone()),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    Ok(resolved)
}

pub fn acknowledge_digest_inbox_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    action: &str,
) -> Result<Node, String> {
    if !caller.is_human() {
        return Err("only human callers may acknowledge inbox digests".into());
    }
    let clean_action = match action.trim().to_ascii_lowercase().as_str() {
        "" | "ack" | "acknowledge" | "read" => "acknowledge",
        "dismiss" | "archive" => "dismiss",
        other => {
            return Err(format!(
                "invalid digest action '{other}' (expected 'acknowledge' or 'dismiss')"
            ))
        }
    };
    let node = store
        .node_get(node_id)
        .map_err(|e| e.to_string())?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("digest inbox item '{node_id}' not found"))?;
    if !node.has_tag(INBOX_NODE_KIND) && !node.has_tag(INBOX_KIND_DIGEST) {
        return Err(format!(
            "node '{node_id}' has tags {:?}, expected '{INBOX_KIND_DIGEST}' or '{INBOX_NODE_KIND}'",
            node.tags
        ));
    }
    let mut inbox = InboxNode::from_node_compat(&node)?;
    if inbox.inbox_kind != InboxItemKind::Digest {
        return Err(format!(
            "inbox item '{node_id}' has kind '{}', expected '{INBOX_KIND_DIGEST}'",
            inbox.inbox_kind.as_str()
        ));
    }
    if !inbox.status.is_pending() {
        return Err(format!(
            "digest '{node_id}' already resolved (status '{}')",
            inbox.status.as_str()
        ));
    }
    let resolved_at_ms = epoch_now_ms();
    inbox.payload.insert("action".into(), json!(clean_action));
    inbox.payload.insert("resolved_by".into(), json!(caller.principal));
    inbox.payload.insert("resolved_at".into(), json!(resolved_at_ms));
    inbox.payload.insert("response".into(), json!({ "action": clean_action }));
    let (next_tags, new_body) =
        inbox.transition_tags_and_body(&node.tags, InboxItemStatus::Resolved)?;

    let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
    let ops = [
        CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: next_tags,
            owner: node.owner.clone(),
            body: new_body,
        },
        CommitOp::EmitEvent {
            kind: DIGEST_ACKNOWLEDGED_EVENT.into(),
            actor: caller.principal.clone(),
            target: node.id.clone(),
            payload: json!({
                "node_id": node.id,
                "action": clean_action,
                "resolved_by": caller.principal,
            }),
        },
    ];
    store.commit_as(caller, &pre, &ops).map_err(|e| e.to_string())?;
    store
        .node_get(&node.id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("node '{}' missing after commit", node.id))
}

#[derive(Debug, Clone)]
pub struct InboxCreateSpec {
    pub id_prefix: &'static str,
    pub node_owner: String,
    pub event_kind: String,
    pub event_actor: String,
    pub handles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxWaitOutcome<T> {
    Pending,
    Resolved(T),
    Rejected(String),
}

/// Allocates a unique canonical [`InboxNode`] ID with CAS `NodeVersion { expected: 0 }` retry,
/// persists the typed node (with `status:*` + `attention:*` tags), optional [`InboxSubjectEdge`]
/// (`inbox_for`), and the initial `StoreEvent` in a single atomic `Store::commit`.
pub fn create_typed_inbox_node_and_emit(
    store: &dyn StoreBackend,
    spec: InboxCreateSpec,
    subject: Option<Handle>,
    build_node: impl Fn(&str) -> InboxNode,
) -> Result<(String, u64), String> {
    let node_owner = validate_non_empty("inbox node_owner", &spec.node_owner)?.to_string();
    let event_kind = validate_non_empty("inbox event_kind", &spec.event_kind)?.to_string();
    let event_actor = validate_non_empty("inbox event_actor", &spec.event_actor)?.to_string();

    for attempt in 0..MAX_INBOX_ALLOC_ATTEMPTS {
        let existing: Vec<String> = store
            .node_query(NodeQuery {
                tags: vec![INBOX_NODE_KIND.into()],
                ..Default::default()
            })?
            .into_iter()
            .map(|n| n.id)
            .collect();
        let mut candidate = next_numbered_id(spec.id_prefix, existing.iter().map(String::as_str));
        if attempt > 0 {
            let suffix = candidate
                .rsplit_once('_')
                .and_then(|(_, n)| n.parse::<u64>().ok())
                .map(|n| n + attempt as u64)
                .unwrap_or(attempt as u64 + 1);
            candidate = format!("{}_{}", spec.id_prefix, suffix);
        }
        let inbox = build_node(&candidate);
        let body = inbox.to_body()?;

        let mut event_payload = body.clone();
        if let Some(obj) = event_payload.as_object_mut() {
            obj.entry("node_id").or_insert_with(|| json!(candidate));
            if !spec.handles.is_empty() && !obj.contains_key("handles") {
                let mut hs = spec.handles.clone();
                let node_h = format!("node:{candidate}");
                if !hs.iter().any(|h| h == &node_h) {
                    hs.push(node_h);
                }
                obj.insert("handles".into(), json!(hs));
            }
        }

        let pre = [Precondition::NodeVersion {
            id: candidate.clone(),
            expected: 0,
        }];
        let commit_principal = canonical_caller_principal(&event_actor)?;
        let owner_principal = if node_owner == event_actor {
            commit_principal.clone()
        } else {
            canonical_caller_principal(&node_owner)?
        };
        let mut ops = Vec::with_capacity(3);
        ops.push(CommitOp::put_typed_node(
            Some(candidate.clone()),
            &owner_principal,
            &inbox,
        )?);
        if let Some(ref subj) = subject {
            ops.push(CommitOp::put_typed_edge::<InboxSubjectEdge>(
                &commit_principal,
                candidate.clone(),
                subj.clone(),
            )?);
        }
        ops.push(CommitOp::EmitEvent {
            kind: event_kind.clone(),
            actor: commit_principal.clone(),
            target: candidate.clone(),
            payload: event_payload,
        });
        match store.commit_as(&Caller::new(&commit_principal), &pre, &ops) {
            Ok(res) => return Ok((candidate, res.head_seq)),
            Err(CommitError::PreconditionFailed(_)) if attempt + 1 < MAX_INBOX_ALLOC_ATTEMPTS => {
                continue;
            }
            Err(err) => return Err(String::from(err)),
        }
    }
    Err(format!(
        "exhausted {MAX_INBOX_ALLOC_ATTEMPTS} attempts allocating unique inbox node id"
    ))
}

/// Value-builder convenience over [`create_typed_inbox_node_and_emit`]: validates and normalizes
/// the built JSON object into a canonical [`InboxNode`] before committing.
pub fn create_inbox_node_and_emit(
    store: &dyn StoreBackend,
    spec: InboxCreateSpec,
    build_body: impl Fn(&str) -> Value,
) -> Result<(String, u64), String> {
    let probe = build_body("__probe_inbox_id");
    InboxNode::from_body_compat(&probe, &[], None)?;
    create_typed_inbox_node_and_emit(store, spec, None, move |id| {
        let raw = build_body(id);
        InboxNode::from_body_compat(&raw, &[], None)
            .expect("inbox body validated on probe id must parse identically")
    })
}

pub(crate) const INBOX_EVENTS_PAGE_LIMIT: usize = 500;
const MAX_TIMEOUT_DRAIN_PAGES: usize = 16;

pub fn event_targets_inbox(ev: &StoreEvent, inbox_id: &str) -> bool {
    let node_handle = format!("node:{inbox_id}");
    ev.target == inbox_id
        || ev.target == node_handle
        || ev.payload["node_id"].as_str() == Some(inbox_id)
        || ev.payload["inbox_node_id"].as_str() == Some(inbox_id)
        || ev.payload["request_id"].as_str() == Some(inbox_id)
}

async fn read_inbox_snapshot(
    store: &std::sync::Arc<dyn StoreBackend>,
    inbox_id: &str,
    since_seq: u64,
) -> Result<(Option<Node>, Vec<StoreEvent>, u64), String> {
    let store = std::sync::Arc::clone(store);
    let id = inbox_id.to_string();
    tokio::task::spawn_blocking(move || {
        // Read `node` before `events_since` so an atomic `(PutNode, EmitEvent)` resolution visible
        // in `node` is also captured in `events` (unless capped by `INBOX_EVENTS_PAGE_LIMIT`).
        let node = store.as_ref().node_get(&id)?;
        let events = store.as_ref().events_since(since_seq, Some(INBOX_EVENTS_PAGE_LIMIT))?;
        let next_seq = events.last().map_or(since_seq, |ev| ev.seq.max(since_seq));
        Ok::<_, String>((node, events, next_seq))
    })
    .await
    .map_err(|e| format!("inbox watch task failed: {e}"))?
}

fn best_effort_mark_terminal(
    store: &dyn StoreBackend,
    caller: &Caller,
    inbox_id: &str,
    status: InboxItemStatus,
    terminal_event_kind: Option<&str>,
) {
    for _ in 0..MAX_TERMINAL_MARK_ATTEMPTS {
        let Ok(Some(node)) = store.node_get(inbox_id) else {
            return;
        };
        if node.deleted {
            return;
        }
        let Ok(mut inbox) = InboxNode::from_node_compat(&node) else {
            return;
        };
        if !inbox.status.is_pending() {
            return;
        }
        let actor = canonical_caller_principal(&caller.principal)
            .unwrap_or_else(|_| caller.principal.trim().to_string());
        if let Some(kind) = terminal_event_kind {
            inbox.payload.insert("decision".into(), json!(status.as_str()));
            if kind == TOOL_ACCESS_RESOLVED_EVENT {
                inbox.payload.insert("grant_kind".into(), Value::Null);
                inbox.payload.insert("one_shot".into(), Value::Null);
                inbox.payload.insert("grant_id".into(), Value::Null);
                inbox.payload.insert("expires_at".into(), Value::Null);
            }
            inbox.payload.insert("resolved_by".into(), json!(actor));
            inbox.payload.insert("resolved_at".into(), json!(store.now_ms()));
            inbox.payload.insert("node_id".into(), json!(inbox_id));
            inbox.payload.insert("inbox_node_id".into(), json!(inbox_id));
        }
        let Ok((next_tags, next_body)) = inbox.transition_tags_and_body(&node.tags, status) else {
            return;
        };
        let mut ops = Vec::with_capacity(if terminal_event_kind.is_some() { 2 } else { 1 });
        ops.push(CommitOp::PutNode {
            id: Some(inbox_id.to_string()),
            tags: next_tags,
            owner: node.owner.clone(),
            body: next_body.clone(),
        });
        if let Some(kind) = terminal_event_kind {
            ops.push(CommitOp::EmitEvent {
                kind: kind.to_string(),
                actor,
                target: inbox_id.to_string(),
                payload: next_body,
            });
        }
        match store.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: inbox_id.to_string(),
                expected: node.version,
            }],
            &ops,
        ) {
            Err(CommitError::PreconditionFailed(_)) => continue,
            _ => return,
        }
    }
}

async fn best_effort_mark_terminal_async(
    store: &std::sync::Arc<dyn StoreBackend>,
    caller: &Caller,
    inbox_id: &str,
    status: InboxItemStatus,
    terminal_event_kind: Option<&'static str>,
) {
    let store = std::sync::Arc::clone(store);
    let caller = caller.clone();
    let inbox_id = inbox_id.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        best_effort_mark_terminal(store.as_ref(), &caller, &inbox_id, status, terminal_event_kind);
    })
    .await;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum InboxTimeoutPolicy {
    #[default]
    Expire,
    KeepPending,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct InboxWaitPolicy<'a> {
    pub timeout_policy: InboxTimeoutPolicy,
    pub terminal_event_kind: Option<&'static str>,
    pub extra_cancel: Option<&'a CancellationToken>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InboxWaitResult<T> {
    Resolved(T),
    TimedOut { last_seq: u64 },
}

fn is_either_cancelled(a: Option<&CancellationToken>, b: Option<&CancellationToken>) -> bool {
    a.is_some_and(CancellationToken::is_cancelled)
        || b.is_some_and(CancellationToken::is_cancelled)
}

async fn wait_either_cancelled(a: Option<&CancellationToken>, b: Option<&CancellationToken>) {
    match (a, b) {
        (Some(a), Some(b)) => tokio::select! {
            biased;
            _ = a.cancelled() => {}
            _ = b.cancelled() => {}
        },
        (Some(tok), None) | (None, Some(tok)) => tok.cancelled().await,
        (None, None) => std::future::pending::<()>().await,
    }
}

struct InboxPendingGuard<'a> {
    store: &'a std::sync::Arc<dyn StoreBackend>,
    caller: &'a Caller,
    inbox_id: &'a str,
    deadline: Instant,
    timeout_policy: InboxTimeoutPolicy,
    terminal_event_kind: Option<&'static str>,
    active: bool,
}

impl Drop for InboxPendingGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let status = if Instant::now() >= self.deadline {
                match self.timeout_policy {
                    InboxTimeoutPolicy::Expire => InboxItemStatus::Expired,
                    InboxTimeoutPolicy::KeepPending => return,
                }
            } else {
                InboxItemStatus::Cancelled
            };
            let store = std::sync::Arc::clone(self.store);
            let caller = self.caller.clone();
            let inbox_id = self.inbox_id.to_string();
            let terminal_event_kind = self.terminal_event_kind;
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || {
                    best_effort_mark_terminal(
                        store.as_ref(),
                        &caller,
                        &inbox_id,
                        status,
                        terminal_event_kind,
                    );
                });
            } else {
                best_effort_mark_terminal(
                    store.as_ref(),
                    &caller,
                    &inbox_id,
                    status,
                    terminal_event_kind,
                );
            }
        }
    }
}

pub struct InboxWaitOpts<'a> {
    pub caller: &'a Caller,
    pub inbox_id: &'a str,
    pub since_seq: u64,
    pub timeout: Duration,
    pub cancel: Option<&'a CancellationToken>,
}

/// Subscribes to `Store` notifications for `opts.inbox_id` and waits until `eval` returns
/// `Resolved` / `Rejected`, `cancel` fires, or `timeout` elapses.
pub async fn wait_for_inbox_resolution<T>(
    store: impl Into<std::sync::Arc<dyn StoreBackend>>,
    opts: InboxWaitOpts<'_>,
    eval: impl FnMut(Option<&Node>, &[StoreEvent]) -> InboxWaitOutcome<T>,
) -> Result<T, String> {
    let store: std::sync::Arc<dyn StoreBackend> = store.into();
    let deadline = Instant::now() + opts.timeout;
    wait_for_inbox_resolution_until(&store, opts, deadline, eval).await
}

/// Variant of [`wait_for_inbox_resolution`] anchored to a caller-captured `deadline` so setup work
/// (e.g. creating the inbox node) cannot shift `deadline` past an enclosing `run_get_input` timer.
pub(crate) async fn wait_for_inbox_resolution_until<T>(
    store: &std::sync::Arc<dyn StoreBackend>,
    opts: InboxWaitOpts<'_>,
    deadline: Instant,
    eval: impl FnMut(Option<&Node>, &[StoreEvent]) -> InboxWaitOutcome<T>,
) -> Result<T, String> {
    match wait_for_inbox_resolution_with_policy(
        store,
        opts,
        deadline,
        InboxWaitPolicy::default(),
        eval,
    )
    .await?
    {
        InboxWaitResult::Resolved(v) => Ok(v),
        InboxWaitResult::TimedOut { .. } => Err("deadline exceeded".into()),
    }
}

/// Variant of [`wait_for_inbox_resolution_until`] supporting [`InboxTimeoutPolicy::KeepPending`],
/// an optional terminal resolution event emitted on cancel/expiry, and a second cancellation token,
/// while preserving [`InboxWaitOpts`] unchanged for external callers.
pub(crate) async fn wait_for_inbox_resolution_with_policy<T>(
    store: &std::sync::Arc<dyn StoreBackend>,
    opts: InboxWaitOpts<'_>,
    deadline: Instant,
    policy: InboxWaitPolicy<'_>,
    mut eval: impl FnMut(Option<&Node>, &[StoreEvent]) -> InboxWaitOutcome<T>,
) -> Result<InboxWaitResult<T>, String> {
    let InboxWaitOpts {
        caller,
        inbox_id,
        since_seq,
        timeout: _,
        cancel,
    } = opts;
    let InboxWaitPolicy {
        timeout_policy,
        terminal_event_kind,
        extra_cancel,
    } = policy;
    let mut handles = vec![
        Handle::Node(inbox_id.to_string()),
        Handle::Agent(inbox_id.to_string()),
        Handle::Role("human".to_string()),
    ];
    if let Ok(p) = validate_non_empty("principal", &caller.principal) {
        if let Ok(h) = Handle::parse(p) {
            handles.push(h);
        } else {
            handles.push(Handle::Agent(p.to_string()));
        }
    }
    let mut sub = store.subscribe(&handles);
    let mut cursor = since_seq;
    let mut guard = InboxPendingGuard {
        store,
        caller,
        inbox_id,
        deadline,
        timeout_policy,
        terminal_event_kind,
        active: true,
    };
    let mut catchup = interval(DEFAULT_INBOX_CATCHUP_INTERVAL);
    catchup.set_missed_tick_behavior(MissedTickBehavior::Delay);
    catchup.tick().await;

    loop {
        let prev_cursor = cursor;
        let (node, events, next_seq) = read_inbox_snapshot(store, inbox_id, cursor).await?;
        let has_more = events.len() >= INBOX_EVENTS_PAGE_LIMIT && next_seq > prev_cursor;
        cursor = next_seq;
        match eval(node.as_ref(), &events) {
            InboxWaitOutcome::Resolved(v) => {
                guard.active = false;
                return Ok(InboxWaitResult::Resolved(v));
            }
            InboxWaitOutcome::Rejected(err) => {
                guard.active = false;
                return Err(err);
            }
            InboxWaitOutcome::Pending => {}
        }

        if is_either_cancelled(cancel, extra_cancel) {
            guard.active = false;
            best_effort_mark_terminal_async(
                store,
                caller,
                inbox_id,
                InboxItemStatus::Cancelled,
                terminal_event_kind,
            )
            .await;
            return Err("cancelled".into());
        }
        if has_more && Instant::now() < deadline {
            continue;
        }
        if Instant::now() >= deadline {
            guard.active = false;
            if timeout_policy == InboxTimeoutPolicy::Expire {
                best_effort_mark_terminal_async(
                    store,
                    caller,
                    inbox_id,
                    InboxItemStatus::Expired,
                    terminal_event_kind,
                )
                .await;
            }
            return Ok(InboxWaitResult::TimedOut { last_seq: cursor });
        }

        // Drain queued notifications without blocking if a newer event already arrived.
        if std::iter::from_fn(|| sub.try_recv()).any(|n| n.head_seq > cursor) {
            continue;
        }

        let sleep_fut = tokio::time::sleep_until(deadline);
        tokio::pin!(sleep_fut);

        tokio::select! {
            biased;
            _ = wait_either_cancelled(cancel, extra_cancel) => {
                guard.active = false;
                best_effort_mark_terminal_async(
                    store,
                    caller,
                    inbox_id,
                    InboxItemStatus::Cancelled,
                    terminal_event_kind,
                )
                .await;
                return Err("cancelled".into());
            }
            _ = &mut sleep_fut => {
                for _ in 0..MAX_TIMEOUT_DRAIN_PAGES {
                    let prev = cursor;
                    let (node, events, next_seq) =
                        read_inbox_snapshot(store, inbox_id, cursor).await?;
                    let more = events.len() >= INBOX_EVENTS_PAGE_LIMIT && next_seq > prev;
                    cursor = next_seq;
                    match eval(node.as_ref(), &events) {
                        InboxWaitOutcome::Resolved(v) => {
                            guard.active = false;
                            return Ok(InboxWaitResult::Resolved(v));
                        }
                        InboxWaitOutcome::Rejected(err) => {
                            guard.active = false;
                            return Err(err);
                        }
                        InboxWaitOutcome::Pending if more => continue,
                        InboxWaitOutcome::Pending => break,
                    }
                }
                guard.active = false;
                if timeout_policy == InboxTimeoutPolicy::Expire {
                    best_effort_mark_terminal_async(
                        store,
                        caller,
                        inbox_id,
                        InboxItemStatus::Expired,
                        terminal_event_kind,
                    )
                    .await;
                }
                return Ok(InboxWaitResult::TimedOut { last_seq: cursor });
            }
            _ = catchup.tick() => {}
            note = sub.recv() => {
                if note.is_none() {
                    guard.active = false;
                    return Err("store subscription closed while waiting for inbox response".into());
                }
            }
        }
    }
}

/// Maximum media attachments (`parts` + `media`) allowed on an `input_request` inbox response.
pub const MAX_INBOX_MEDIA_ATTACHMENTS: usize = 16;
/// Stable identifier returned by [`InboxResponseValidator::name`].
pub const INBOX_RESPONSE_VALIDATOR_NAME: &str = "services.inbox_response";
/// Stable `core::Plugin` and `Func` name for [`InboxReviewResolver`].
pub const INBOX_REVIEW_RESOLVER_NAME: &str = "inbox_review_resolver";
const EVENT_TASK_REVIEWED_READ: &str = "task.reviewed";

fn inbox_body_refs_task(body: &Value, tid: &str) -> bool {
    ["task_id", "target_ref", "node_id"].into_iter().any(|k| {
        body.get(k).and_then(Value::as_str).is_some_and(|raw| {
            let t = raw.trim();
            t.strip_prefix("node:").unwrap_or(t).trim() == tid
        })
    })
}

fn pending_review_request_inbox(node: &Node) -> Option<InboxNode> {
    if node.deleted
        || node.has_tag("task")
        || !node.has_tag(INBOX_NODE_KIND)
        || node.tags.iter().any(|t| t.starts_with("status:") && t != "status:pending")
    {
        return None;
    }
    let inbox = InboxNode::from_node_compat(node).ok()?;
    (inbox.inbox_kind == InboxItemKind::ReviewRequest && inbox.status.is_pending()).then_some(inbox)
}

/// Composable, idempotent [`CommitValidator`] enforcing `InboxNode` `input_schema`,
/// `accept_media` (including `blob:<sha256>` stored MIME and [`MAX_INBOX_MEDIA_ATTACHMENTS`]),
/// `decision_request` answers, and target/`tool_access_request` approver scoping with zero extra
/// `store.commit.before` hooks.
#[derive(Clone, Debug, Default)]
pub struct InboxResponseValidator {
    tenancy: Option<TenancyMode>,
}

impl InboxResponseValidator {
    pub fn new(tenancy: Option<TenancyMode>) -> Self {
        Self { tenancy }
    }
}

impl CommitValidator for InboxResponseValidator {
    fn name(&self) -> &str {
        INBOX_RESPONSE_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        ctx: &'a CommitValidateContext,
        _preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(async move {
            validate_inbox_commit_ops(ctx, self.tenancy.as_ref(), ops, state).await?;
            crate::decision::validate_decision_commit_ops(ctx, self.tenancy.as_ref(), ops, state)
                .await
        })
    }
}

/// Pure, idempotent `store.commit.after` planner mirroring [`resolve_task_linked_review_inbox_nodes`].
///
/// Emits one CAS-guarded [`StoreAfterCommit`] per pending [`InboxItemKind::ReviewRequest`] linked
/// to a task when a `task.reviewed` event from a non-`Guest`, non-`untrusted_data` `human:*` actor
/// exits `in_review` (never resolving `decision_request` or other inbox kinds).
pub async fn plan_task_linked_review_inbox_after_commit(
    event_payload: &Value,
    meta: &Value,
    sf: &StateFn,
) -> Result<Vec<StoreAfterCommit>, String> {
    let Ok(ev) = serde_json::from_value::<StoreEvent>(event_payload.clone()) else {
        return Ok(Vec::new());
    };
    if ev.kind != EVENT_TASK_REVIEWED_READ {
        return Ok(Vec::new());
    }
    let actor = ev.actor.trim();
    if !human_review_actor_allowed_after(actor, meta, &ev.payload, sf).await? {
        return Ok(Vec::new());
    }
    if ev.payload.get("status").and_then(Value::as_str).is_some_and(|s| s.trim().eq_ignore_ascii_case("in_review")) {
        return Ok(Vec::new());
    }
    let Some(verdict) = ev.payload.get("verdict").and_then(Value::as_str).and_then(|v| parse_review_verdict(v).ok()) else {
        return Ok(Vec::new());
    };
    let raw_tid = ev.payload.get("task_id").or_else(|| ev.payload.get("node_id"))
        .and_then(Value::as_str).unwrap_or(&ev.target).trim();
    let tid = raw_tid.strip_prefix("node:").unwrap_or(raw_tid).trim();
    if tid.is_empty() { return Ok(Vec::new()); }
    let state = Some(sf.clone());
    let Some(task) = read_state_node(&state, tid).await.map_err(|e| e.to_string())? else {
        return Ok(Vec::new());
    };
    let task_status = task.tag_value("status").or_else(|| task.body.get("status").and_then(Value::as_str)).unwrap_or("");
    if task_status.trim().eq_ignore_ascii_case("in_review") {
        return Ok(Vec::new());
    }
    let mut cands = std::collections::BTreeMap::new();
    let dst = Handle::Node(tid.to_string()).as_str();
    let eq = format!("edges?dst={}&kind={EDGE_KIND_INBOX_FOR}", encode_query_component(&dst));
    if let Some(val) = sf(eq).await? {
        let edges: Vec<Edge> = serde_json::from_value(val).map_err(|e| format!("invalid inbox_for edges: {e}"))?;
        for edge in edges {
            if let Some(n) = read_state_node(&state, &edge.src).await.map_err(|e| e.to_string())? {
                cands.insert(n.id.clone(), n);
            }
        }
    }
    let excl: Vec<&str> = InboxItemStatus::ALL_STATUS_TAGS.iter().copied().filter(|t| *t != "status:pending").collect();
    let nq = format!("nodes?tag={INBOX_NODE_KIND}&exclude_tags={}&limit={MAX_LINKED_REVIEW_INBOX_SCAN}", excl.join(","));
    if let Some(val) = sf(nq).await? {
        let nodes: Vec<Node> = serde_json::from_value(val).map_err(|e| format!("invalid inbox nodes query: {e}"))?;
        for n in nodes {
            if !n.deleted && !cands.contains_key(&n.id) && inbox_body_refs_task(&n.body, tid) {
                cands.insert(n.id.clone(), n);
            }
        }
    }
    let comment = ev.payload.get("comment").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let resolved_at_ms = if ev.created_at > 0 { ev.created_at } else { epoch_now_ms() };
    let mut out = Vec::new();
    for node in cands.values() {
        let Some(inbox) = pending_review_request_inbox(node) else { continue };
        out.push(
            build_review_inbox_resolution(node, inbox, actor, STORE_PRINCIPAL, verdict, comment, resolved_at_ms)
                .map_err(|e| e.to_string())?,
        );
    }
    Ok(out)
}

/// Pure, idempotent `scope = "store"` `store.commit.after` subscriber resolving pending
/// task-linked `review_request` inbox nodes via [`plan_task_linked_review_inbox_after_commit`].
///
/// Hosts should include `attention:` in `ProtectedWrites::store_mutable_tag_prefixes` (as supplied
/// by swarm's protected-writes rules) so `store` can also clear human-sourced `attention:review`.
#[derive(Clone, Copy, Debug, Default)]
pub struct InboxReviewResolver;

impl Plugin for InboxReviewResolver {
    fn name(&self) -> &str {
        INBOX_REVIEW_RESOLVER_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        ctx.func(
            impromptu_core::annotate_contract(
                Func::on(
                    INBOX_REVIEW_RESOLVER_NAME,
                    [EVENT_STORE_COMMIT_AFTER],
                    |inp: Input, state: Option<StateFn>| async move {
                        let Some(sf) = state else { return Ok(Output::default()); };
                        let commits = plan_task_linked_review_inbox_after_commit(
                            &inp.event.payload,
                            &inp.event.meta,
                            &sf,
                        )
                        .await?;
                        let mut out = Output::default();
                        out.emit.extend(commits.into_iter().map(StoreAfterCommit::into_event));
                        Ok(out)
                    },
                ),
                "Idempotently resolve pending task-linked review_request inbox nodes after a human task.reviewed exits in_review.",
                &[],
                &["node:*", "nodes?*", "edges?*", "table:*"],
                &[],
                &["store"],
            )
            .with_meta_field("scope", json!("store")),
        );
        Ok(())
    }
}
