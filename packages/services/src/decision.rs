//! Canonical typed `Decision` contract and explicit 6-state lifecycle
//! (`open -> clarifying -> answered -> resolved`, plus `superseded` / `cancelled`).
//!
//! Canonical decisions are persisted as typed [`InboxNode`] records (`kind = "inbox"`,
//! `inbox_kind = "decision_request"`) linked to their subject via [`InboxSubjectEdge`]
//! (`inbox_for`) and indexed by the immutable [`DECISION_NODE_TAG`] (`decision:v1`) marker
//! alongside the envelope's mutable `status:*` tag. `body.decision_status` is the single source
//! of truth for the 6-state lifecycle (avoiding mutable human-sourced tags that `ProtectedWrites`
//! would block agents or `store` hooks from removing on `clarifying -> open` or
//! `answered -> resolved`). Reusing `InboxNode` preserves existing `GraphSchemaRegistry` schemas,
//! `InboxResponseValidator` enforcement (zero extra `store.commit.before` hooks), and inbox
//! revision-table invalidation while remaining 100% backward-compatible with legacy
//! `decision_request` rows.

use crate::computer_approval::{
    is_actor_node_disabled_or_revoked, is_computer_approval_inbox_body,
    is_computer_approval_trigger,
};
use crate::inbox::{
    canonical_inbox_tags, check_inbox_target_responder, create_typed_inbox_node_and_emit,
    CollectedHumanTargets, DecisionPromptKind, InboxCreateSpec, InboxItemKind, InboxItemStatus,
    InboxNode, InboxResponderScope, DECISION_REQUESTED_EVENT, DECISION_RESOLVED_EVENT,
    EDGE_KIND_AWAITS_READ, EDGE_KIND_RESOLVES, EDGE_KIND_SUPERSEDED_BY,
    INBOX_KIND_DECISION_REQUEST, INBOX_NODE_KIND,
};
use crate::rbac::commit_checks::{encode_query_component, resolve_inbox_human_authority};
use crate::rbac::inbox_guard::read_state_node;
use crate::rbac::{
    has_matching_protected_root_grant, plan_protected_root_grant_upsert, PolicyGrantSpec,
    TenancyMode, PROTECTED_ROOT_APPROVALS_NODE_ID,
};
use impromptu_core::state::{
    apply_json_merge_patch, canonical_caller_principal, cas_conflict, is_human_principal,
    is_store_principal, normalize_tag, normalize_tags, validate_client_op_id, validate_id,
    validate_non_empty, ApprovalPolicy, Caller, CommitError, CommitMeta, CommitOp,
    CommitProvenance, CommitValidateContext, Edge, Handle, Node, PolicyRole, Precondition,
    StoreBackend, StoreBackendExt, DEFAULT_HUMAN_PRINCIPAL, PERMISSION_DENIED_PREFIX,
};
use impromptu_core::StateFn;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

/// Immutable marker tag indexing a canonical [`Decision`] [`InboxNode`] alongside the envelope's
/// mutable `status:*` tag. Added once at creation and never removed, so `ProtectedWrites` never
/// blocks non-human callers from transitioning `body.decision_status` after a human commit.
pub const DECISION_NODE_TAG: &str = "decision:v1";
/// Body field storing the serialized [`DecisionPacket`] on a canonical decision node.
pub const DECISION_PACKET_FIELD: &str = "decision_packet";
/// Body field storing the canonical [`DecisionStatus`] string.
pub const DECISION_STATUS_FIELD: &str = "decision_status";
/// Body field storing inline [`DecisionClarification`] Q&A entries.
pub const DECISION_CLARIFICATIONS_FIELD: &str = "clarifications";
/// Body field storing the write-once deterministic root `message` ID for a linked discussion thread.
pub const DECISION_DISCUSSION_THREAD_FIELD: &str = "discussion_thread_id";
/// Body field storing the optional idempotency key that committed an `answered` resolution.
pub const DECISION_RESOLUTION_OP_ID_FIELD: &str = "resolution_client_op_id";

/// Event emitted when a human asks a clarifying question or starts a discussion thread
/// (`open | clarifying -> clarifying`).
pub const DECISION_CLARIFYING_EVENT: &str = "decision.clarifying";
/// Event emitted when a human spawns a linked discussion thread for a decision.
pub const DECISION_DISCUSSION_STARTED_EVENT: &str = "decision.discussion_started";
/// Event emitted when a clarifying question is answered (`clarifying -> open`).
pub const DECISION_REOPENED_EVENT: &str = "decision.reopened";
/// Event emitted when a human commits a decision (`open | clarifying -> answered`).
pub const DECISION_ANSWERED_EVENT: &str = "decision.answered";
/// Event emitted when an agent applies an answered decision (`answered -> resolved`).
/// Distinct from [`DECISION_RESOLVED_EVENT`], which is reserved for human-only resolution of a
/// pending `InboxNode`.
pub const DECISION_APPLIED_EVENT: &str = "decision.applied";
/// Event emitted when a decision closes without action (`-> superseded | cancelled`).
pub const DECISION_CLOSED_EVENT: &str = "decision.closed";

const EDGE_KIND_ABOUT: &str = "about";
const MESSAGE_NODE_KIND: &str = "message";
const DEFAULT_DISCUSSION_CHANNEL: &str = "main";

/// Maximum canonical `snoozed_until_ms` horizon ahead of `now_ms` (365 days, matching
/// `packages/swarm::MAX_BRIEF_SNOOZE_HORIZON_MS`).
pub const MAX_DECISION_SNOOZE_HORIZON_MS: i64 = 365 * 24 * 3_600_000;

/// Validates a canonical `snoozed_until_ms` value (`None` clears; `Some(ts)` must be positive and
/// within [`MAX_DECISION_SNOOZE_HORIZON_MS`] of `now_ms` when `now_ms > 0`).
pub fn validate_decision_snooze_until(
    snoozed_until_ms: Option<i64>,
    now_ms: i64,
) -> Result<(), String> {
    let Some(ts) = snoozed_until_ms else {
        return Ok(());
    };
    if ts <= 0 {
        return Err(format!("decision snoozed_until_ms must be positive, got {ts}"));
    }
    if now_ms > 0 {
        let max_ts = now_ms.saturating_add(MAX_DECISION_SNOOZE_HORIZON_MS);
        if ts > max_ts {
            return Err(format!(
                "decision snoozed_until_ms {ts} exceeds maximum 365-day horizon ({max_ts})"
            ));
        }
    }
    Ok(())
}

fn parse_top_level_snooze(body: &Value) -> Result<Option<i64>, String> {
    match body.get("snoozed_until_ms") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(Some)
            .ok_or_else(|| "decision snoozed_until_ms must be an i64 epoch-ms integer".into()),
        Some(_) => Err("decision snoozed_until_ms must be an integer or null".into()),
    }
}

/// Parses and validates an optional typed [`PolicyGrantSpec`] from `body.metadata.policy_grant`.
pub fn decision_policy_grant(body: &Value) -> Result<Option<PolicyGrantSpec>, String> {
    let Some(raw) = body.pointer("/metadata/policy_grant").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let spec: PolicyGrantSpec = serde_json::from_value(raw.clone())
        .map_err(|e| format!("invalid decision metadata.policy_grant: {e}"))?;
    spec.validate()?;
    Ok(Some(spec))
}

const DECISION_TOUCH_FIELDS: &[&str] = &[
    DECISION_PACKET_FIELD,
    DECISION_STATUS_FIELD,
    DECISION_CLARIFICATIONS_FIELD,
    DECISION_DISCUSSION_THREAD_FIELD,
    DECISION_RESOLUTION_OP_ID_FIELD,
    "snoozed_until_ms",
    "chosen_option_id",
    "answer_text",
    "answered_at_ms",
    "answered_by",
    "approval",
    "decision_resolved_at_ms",
    "decision_resolved_by",
    "resolution_note",
    "close_reason",
    "replacement_id",
    "closed_at_ms",
    "closed_by",
];

const ANSWER_IMMUTABLE_FIELDS: &[&str] = &[
    "chosen_option_id",
    "answer_text",
    "answered_at_ms",
    "answered_by",
    DECISION_RESOLUTION_OP_ID_FIELD,
    "approval",
    "response",
    "answer",
    "verdict",
    "decision",
];

const DECISION_TARGET_FIELDS: &[&str] = &["handles", "target_handles"];

/// Explicit 6-state lifecycle for a canonical [`Decision`].
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStatus {
    /// Awaiting the human's decision; surfaces in Brief and counts toward `decide_count`.
    #[default]
    Open,
    /// Human asked a clarifying question; options and `waiting:human:*` remain intact until
    /// answered, then returns to [`Self::Open`] with the Q&A attached inline.
    Clarifying,
    /// Human chose an option (with optional note) or supplied a freeform `other_direction`.
    /// Immediately excluded from `Needs You` / `decide_count` while the agent executes.
    Answered,
    /// Agent applied the answered decision and resumed or closed the subject.
    Resolved,
    /// Closed without action because a newer decision replaced it.
    Superseded,
    /// Closed without action.
    #[serde(alias = "canceled")]
    Cancelled,
}

impl DecisionStatus {
    pub const ALL: [Self; 6] = [
        Self::Open,
        Self::Clarifying,
        Self::Answered,
        Self::Resolved,
        Self::Superseded,
        Self::Cancelled,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Clarifying => "clarifying",
            Self::Answered => "answered",
            Self::Resolved => "resolved",
            Self::Superseded => "superseded",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "clarifying" => Ok(Self::Clarifying),
            "answered" => Ok(Self::Answered),
            "resolved" => Ok(Self::Resolved),
            "superseded" => Ok(Self::Superseded),
            "cancelled" | "canceled" => Ok(Self::Cancelled),
            other => Err(format!(
                "invalid decision_status '{other}' (expected open, clarifying, answered, resolved, superseded, or cancelled)"
            )),
        }
    }

    /// Returns `true` when the decision is still awaiting a human choice (including while a
    /// clarifying question is in flight, keeping options and `waiting:human:*` intact).
    pub const fn is_open_or_clarifying(self) -> bool {
        matches!(self, Self::Open | Self::Clarifying)
    }

    /// Returns `true` when the human has decided and the agent has not yet applied/closed it.
    pub const fn is_answered(self) -> bool {
        matches!(self, Self::Answered)
    }

    /// Returns `true` when the decision lifecycle has reached a terminal state.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Resolved | Self::Superseded | Self::Cancelled)
    }

    /// Returns `true` when `self -> next` is a permitted lifecycle transition.
    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Open, Self::Clarifying | Self::Answered | Self::Superseded | Self::Cancelled,)
                | (
                    Self::Clarifying,
                    Self::Clarifying
                        | Self::Open
                        | Self::Answered
                        | Self::Superseded
                        | Self::Cancelled,
                )
                | (Self::Answered, Self::Resolved | Self::Superseded | Self::Cancelled)
        )
    }

    /// Computes the envelope [`InboxItemStatus`] paired with `self` when transitioning from
    /// `prev_inbox`. `Answered -> Resolved | Superseded | Cancelled` keeps
    /// [`InboxItemStatus::Responded`] so the underlying human-response envelope stays immutable.
    pub const fn target_inbox_status(self, prev_inbox: InboxItemStatus) -> InboxItemStatus {
        match self {
            Self::Open | Self::Clarifying => InboxItemStatus::Pending,
            Self::Answered | Self::Resolved => InboxItemStatus::Responded,
            Self::Superseded | Self::Cancelled => {
                if prev_inbox.is_pending() {
                    InboxItemStatus::Cancelled
                } else {
                    prev_inbox
                }
            }
        }
    }

    /// Returns `true` when `inbox_status` is a valid envelope status for `self`.
    pub const fn matches_inbox_status(self, inbox_status: InboxItemStatus) -> bool {
        match self {
            Self::Open | Self::Clarifying => matches!(inbox_status, InboxItemStatus::Pending),
            Self::Answered | Self::Resolved => matches!(inbox_status, InboxItemStatus::Responded),
            Self::Superseded | Self::Cancelled => {
                matches!(inbox_status, InboxItemStatus::Cancelled | InboxItemStatus::Responded)
            }
        }
    }

    fn from_legacy_inbox_status(status: InboxItemStatus) -> Self {
        match status {
            InboxItemStatus::Pending => Self::Open,
            InboxItemStatus::Responded
            | InboxItemStatus::Approved
            | InboxItemStatus::Denied
            | InboxItemStatus::Resolved
            | InboxItemStatus::Consumed => Self::Resolved,
            InboxItemStatus::Cancelled | InboxItemStatus::Expired | InboxItemStatus::Dropped => {
                Self::Cancelled
            }
        }
    }
}

impl fmt::Display for DecisionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DecisionStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Kind of clickable or inline evidence attached to a [`DecisionPacket`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DecisionEvidenceKind {
    Diff,
    Log,
    Link,
    Error,
    Thread,
}

/// Typed evidence item supporting a [`DecisionPacket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionEvidence {
    pub label: String,
    pub kind: DecisionEvidenceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

/// Reversibility classification for a [`DecisionOption`].
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DecisionDoor {
    #[default]
    TwoWay,
    OneWay,
}

/// Typed selectable option in a [`DecisionPacket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tradeoff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what_happens_next: Option<String>,
    #[serde(default)]
    pub door: DecisionDoor,
}

/// Canonical human-facing decision packet validated at creation and commit time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionPacket {
    pub headline: String,
    pub context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_ignored: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<DecisionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub technical_details: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<DecisionOption>,
    /// Foreign key into `options[].id`, validated fail-closed at commit time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_option_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation_rationale: Option<String>,
    /// Single canonical snooze deadline (epoch milliseconds) shared across surfaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until_ms: Option<i64>,
}

fn trim_opt(val: Option<&str>) -> Option<String> {
    val.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn validate_evidence_url(label: &str, url: &str) -> Result<(), String> {
    let compact: String = url
        .chars()
        .filter(|c| !c.is_ascii_control() && !c.is_ascii_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    if compact.is_empty() {
        return Err(format!("decision evidence '{label}' url must not be empty"));
    }
    let allowed = compact.starts_with("https://")
        || compact.starts_with("http://")
        || compact.starts_with("aux://")
        || (compact.starts_with('/') && !compact.starts_with("//") && !compact.starts_with("/\\"))
        || compact.starts_with('?')
        || compact.starts_with('#');
    if !allowed {
        return Err(format!("decision evidence '{label}' url uses a disallowed scheme"));
    }
    Ok(())
}

fn is_uuid_token(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() == 32 {
        return b.iter().all(u8::is_ascii_hexdigit);
    }
    b.len() == 36
        && b.iter().enumerate().all(|(i, ch)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *ch == b'-'
            } else {
                ch.is_ascii_hexdigit()
            }
        })
}

fn is_epoch_ts_token(s: &str) -> bool {
    let mut parts = s.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    first.len() >= 10
        && first.bytes().all(|b| b.is_ascii_digit())
        && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Returns the first raw `msg-<uuid>` / `msg-<ts>` or `node-<ts>` machine-ID token in `text`,
/// if any. Normal short identifiers (such as `msg-1`, `node-1`, `node-js`, or `task-42`) pass.
pub fn find_raw_machine_id(text: &str) -> Option<&str> {
    for raw in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
        let tok = raw.trim_matches('-');
        if tok.len() > 4 && tok[..4].eq_ignore_ascii_case("msg-") {
            let rest = &tok[4..];
            if is_uuid_token(rest) || is_epoch_ts_token(rest) {
                return Some(tok);
            }
        } else if tok.len() > 5
            && tok[..5].eq_ignore_ascii_case("node-")
            && is_epoch_ts_token(&tok[5..])
        {
            return Some(tok);
        }
    }
    None
}

fn validate_no_raw_machine_ids(field: &str, text: &str) -> Result<(), String> {
    if let Some(tok) = find_raw_machine_id(text) {
        return Err(format!(
            "decision {field} must not contain raw machine ID '{tok}'; place IDs in evidence[] or technical_details"
        ));
    }
    Ok(())
}

impl DecisionPacket {
    /// Validates structural invariants (required fields, unique non-empty option IDs, evidence
    /// URLs, positive `snoozed_until_ms`, and the `recommended_option_id` foreign key) without
    /// rejecting pre-existing stored packets on newer write-time prose hygiene checks.
    fn validate_structural(&self) -> Result<(), String> {
        validate_non_empty("decision headline", &self.headline)?;
        validate_non_empty("decision context", &self.context)?;
        let mut seen_ids = BTreeSet::new();
        for opt in &self.options {
            let id = opt.id.trim();
            if id.is_empty() {
                return Err("decision option id must not be empty".into());
            }
            if id != opt.id {
                return Err(format!(
                    "decision option id '{}' must not have leading or trailing whitespace",
                    opt.id
                ));
            }
            if !seen_ids.insert(id) {
                return Err(format!("duplicate decision option id '{id}'"));
            }
            if opt.label.trim().is_empty() {
                return Err(format!("decision option '{id}' label must not be empty"));
            }
        }
        if let Some(ref rec) = self.recommended_option_id {
            if rec.trim().is_empty() || !seen_ids.contains(rec.as_str()) {
                let valid: Vec<&str> = seen_ids.into_iter().collect();
                return Err(format!(
                    "recommended_option_id '{rec}' does not match any option id in {valid:?}"
                ));
            }
        }
        for ev in &self.evidence {
            if ev.label.trim().is_empty() {
                return Err("decision evidence label must not be empty".into());
            }
            if let Some(ref url) = ev.url {
                validate_evidence_url(&ev.label, url)?;
            }
        }
        if let Some(ts) = self.snoozed_until_ms {
            if ts <= 0 {
                return Err(format!("decision snoozed_until_ms must be positive, got {ts}"));
            }
        }
        Ok(())
    }

    fn validate_prose_hygiene(&self) -> Result<(), String> {
        validate_no_raw_machine_ids("headline", &self.headline)?;
        validate_no_raw_machine_ids("context", &self.context)?;
        Ok(())
    }

    /// Validates required fields, absence of raw `msg-<uuid>` / `node-<ts>` machine IDs in
    /// `headline` and `context`, unique non-empty option IDs, evidence URLs, positive
    /// `snoozed_until_ms`, and the `recommended_option_id` foreign key into `options[].id`.
    pub fn validate(&self) -> Result<(), String> {
        self.validate_structural()?;
        self.validate_prose_hygiene()
    }

    /// Returns a whitespace-trimmed copy and validates all packet invariants.
    pub fn normalized(&self) -> Result<Self, String> {
        let out = Self {
            headline: self.headline.trim().to_string(),
            context: self.context.trim().to_string(),
            if_ignored: trim_opt(self.if_ignored.as_deref()),
            evidence: self
                .evidence
                .iter()
                .map(|ev| DecisionEvidence {
                    label: ev.label.trim().to_string(),
                    kind: ev.kind,
                    url: ev.url.as_deref().map(|u| u.trim().to_string()),
                    snippet: trim_opt(ev.snippet.as_deref()),
                })
                .collect(),
            technical_details: trim_opt(self.technical_details.as_deref()),
            options: self
                .options
                .iter()
                .map(|o| DecisionOption {
                    id: o.id.trim().to_string(),
                    label: o.label.trim().to_string(),
                    summary: trim_opt(o.summary.as_deref()),
                    tradeoff: trim_opt(o.tradeoff.as_deref()),
                    what_happens_next: trim_opt(o.what_happens_next.as_deref()),
                    door: o.door,
                })
                .collect(),
            recommended_option_id: self
                .recommended_option_id
                .as_deref()
                .map(|r| r.trim().to_string()),
            recommendation_rationale: trim_opt(self.recommendation_rationale.as_deref()),
            snoozed_until_ms: self.snoozed_until_ms,
        };
        out.validate()?;
        Ok(out)
    }

    /// Looks up an option by exact `id`.
    pub fn option_by_id(&self, id: &str) -> Option<&DecisionOption> {
        self.options.iter().find(|o| o.id == id)
    }

    /// Resolves `recommended_option_id` against `options[].id` (never falls back to `options[0]`).
    pub fn recommended_option(&self) -> Option<&DecisionOption> {
        self.recommended_option_id.as_deref().and_then(|id| self.option_by_id(id))
    }

    /// Returns `true` when `snoozed_until_ms` is strictly in the future relative to `now_ms`.
    pub fn is_snoozed_at(&self, now_ms: i64) -> bool {
        self.snoozed_until_ms.is_some_and(|ts| ts > now_ms)
    }

    /// Compares all immutable prompt fields (everything except `snoozed_until_ms`).
    pub fn prompt_eq(&self, other: &Self) -> bool {
        self.headline == other.headline
            && self.context == other.context
            && self.if_ignored == other.if_ignored
            && self.evidence == other.evidence
            && self.technical_details == other.technical_details
            && self.options == other.options
            && self.recommended_option_id == other.recommended_option_id
            && self.recommendation_rationale == other.recommendation_rationale
    }
}

/// Inline clarifying Q&A exchange attached to a [`Decision`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionClarification {
    pub question: String,
    pub asked_by: String,
    pub asked_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_message_id: Option<String>,
}

/// Full canonical decision state decoded from a Store [`InboxNode`] (or legacy row via
/// [`Self::from_inbox_node_compat`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Decision {
    pub id: String,
    pub status: DecisionStatus,
    pub packet: DecisionPacket,
    pub requested_by: String,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discussion_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clarifications: Vec<DecisionClarification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_option_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_client_op_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_by: Option<String>,
}

/// Human choice submitted to [`DecisionMutation::Decide`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionChoice {
    /// Selects a declared option by `options[].id`, with an optional nuance note.
    Option {
        option_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Supplies a freeform decision outside the declared `options[]`.
    OtherDirection { text: String },
}

/// Typed lifecycle mutation applied to a canonical [`Decision`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionMutation {
    /// `Open | Clarifying -> Clarifying`: appends a Q&A question, preserving options and waits.
    AskQuestion { question: String, message_id: Option<String> },
    /// `Open | Clarifying -> Clarifying`: links a write-once deterministic discussion thread
    /// (idempotent no-op when `discussion_thread_id` is already set), preserving options and waits.
    StartDiscussion { channel: Option<String> },
    /// `Clarifying -> Open`: attaches an answer to the latest unanswered Q&A entry.
    AnswerQuestion { answer: String, message_id: Option<String> },
    /// `Open | Clarifying -> Answered`: records the human's choice and removes from `Needs You`.
    Decide { choice: DecisionChoice },
    /// `Answered -> Resolved`: records that the agent applied the decision.
    Resolve { note: Option<String> },
    /// `Open | Clarifying | Answered -> Superseded`: closes because a newer decision replaced it.
    Supersede { reason: Option<String>, replacement_id: Option<String> },
    /// `Open | Clarifying | Answered -> Cancelled`: closes without action.
    Cancel { reason: Option<String> },
}

/// Optional parameters for [`start_decision_discussion`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartDiscussionReq<'a> {
    pub channel: Option<&'a str>,
    pub client_op_id: Option<&'a str>,
}

/// Result of atomically starting (or idempotently reusing) a decision discussion thread.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionDiscussionOutcome {
    pub node: Node,
    pub thread_id: String,
    pub channel: String,
    pub created: bool,
}

/// Request payload for opening a canonical [`Decision`] [`InboxNode`].
#[derive(Debug, Clone)]
pub struct DecisionCreateReq {
    pub decision_kind: DecisionPromptKind,
    pub packet: DecisionPacket,
    pub requested_by: String,
    pub target_handles: Vec<String>,
    pub subject: Option<Handle>,
    pub thread_id: Option<String>,
    pub metadata: Option<Value>,
}

/// Optional CAS + responder-scoping parameters for [`apply_decision_mutation`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DecisionMutationOpts<'a> {
    pub expected_version: Option<u64>,
    pub scope: InboxResponderScope<'a>,
}

fn non_null<'a>(body: &'a Value, key: &str) -> Option<&'a Value> {
    body.get(key).filter(|v| !v.is_null())
}

fn opt_str(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).and_then(|s| trim_opt(Some(s)))
}

fn opt_pos_i64(map: &Map<String, Value>, key: &str) -> Option<i64> {
    map.get(key).and_then(Value::as_i64).filter(|&v| v > 0)
}

fn parse_clarifications(raw: Option<&Value>) -> Result<Vec<DecisionClarification>, String> {
    match raw.filter(|v| !v.is_null()) {
        None => Ok(Vec::new()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid decision clarifications: {e}")),
    }
}

fn parse_decision_status_body(body: &Value) -> Result<Option<DecisionStatus>, String> {
    match body.get(DECISION_STATUS_FIELD) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => DecisionStatus::parse(s).map(Some),
        Some(_) => Err("decision_status must be a string".into()),
    }
}

fn parse_discussion_thread_id(body: &Value) -> Result<Option<String>, String> {
    match body.get(DECISION_DISCUSSION_THREAD_FIELD) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let clean = validate_id(DECISION_DISCUSSION_THREAD_FIELD, s)?;
            if clean != s {
                return Err(format!(
                    "{DECISION_DISCUSSION_THREAD_FIELD} must not have leading or trailing whitespace"
                ));
            }
            Ok(Some(clean.to_string()))
        }
        Some(_) => Err(format!("{DECISION_DISCUSSION_THREAD_FIELD} must be a string or null")),
    }
}

/// Derives the deterministic root `message` node ID for a decision's linked discussion thread.
/// Mirrors `deriveDecisionDiscussionThreadId` in `clients/web/components/decision_commit.ts` bit-for-bit.
pub fn derive_decision_discussion_thread_id(decision_id: &str) -> String {
    let mut h1: u32 = 0x811c_9dc5;
    let mut h2: u32 = 0x9e37_79b9;
    for &b in decision_id.trim().as_bytes() {
        h1 = (h1 ^ u32::from(b)).wrapping_mul(0x0100_0193);
        h2 = (h2 ^ u32::from(b)).wrapping_mul(0x85eb_ca6b);
    }
    format!("msg-discuss-{h1:08x}{h2:08x}")
}

/// Formats the seeded Markdown body for a decision's linked discussion thread root message.
/// Mirrors `formatDecisionDiscussionSeed` in `clients/web/components/decision_commit.ts`.
pub fn format_decision_discussion_seed(packet: &DecisionPacket) -> String {
    let mut parts = vec![format!("**Decision:** {}", packet.headline.trim())];
    let ctx = packet.context.trim();
    if !ctx.is_empty() {
        parts.push(ctx.to_string());
    }
    if !packet.options.is_empty() {
        let rec = packet.recommended_option_id.as_deref().map(str::trim).unwrap_or("");
        let mut lines = Vec::with_capacity(packet.options.len() + 1);
        lines.push("**Options:**".to_string());
        for opt in &packet.options {
            let mut line = format!("- **{}**", opt.label.trim());
            if !rec.is_empty() && opt.id == rec {
                line.push_str(" *(Recommended)*");
            }
            if let Some(sum) = opt.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                line.push_str(" \u{2014} ");
                line.push_str(sum);
            }
            if let Some(tr) = opt.tradeoff.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                line.push_str(" (Trade-off: ");
                line.push_str(tr);
                line.push(')');
            }
            lines.push(line);
        }
        parts.push(lines.join("\n"));
    }
    parts.join("\n\n")
}

fn parse_channel_slug(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    let stripped = t.strip_prefix("channel:").or_else(|| t.strip_prefix('#')).unwrap_or(t).trim();
    if stripped.is_empty() {
        return Ok(DEFAULT_DISCUSSION_CHANNEL.to_string());
    }
    let lc = stripped.to_ascii_lowercase();
    let tag = normalize_tag(&format!("channel:{lc}"))?;
    let slug = tag.strip_prefix("channel:").unwrap_or(DEFAULT_DISCUSSION_CHANNEL);
    let ident = slug.strip_prefix("imp::").unwrap_or(slug);
    if ident.is_empty() || slug.len() > 64 || ident.contains(':') || ident.contains('/') {
        return Err(format!("invalid discussion channel '{raw}'"));
    }
    Ok(slug.to_string())
}

fn normalize_discussion_channel(raw: Option<&str>, node: &Node) -> Result<String, String> {
    if let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        return parse_channel_slug(s);
    }
    if let Some(ch) = node.body.get("channel").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(slug) = parse_channel_slug(ch) {
            return Ok(slug);
        }
    }
    for tag in &node.tags {
        if let Some(rest) = norm_tag(tag).strip_prefix("channel:").map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(slug) = parse_channel_slug(rest) {
                return Ok(slug);
            }
        }
    }
    Ok(DEFAULT_DISCUSSION_CHANNEL.to_string())
}

fn is_cos_draft_linked_body(body: &Value) -> bool {
    let is_draft = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .map(|s| s.trim().strip_prefix("node:").unwrap_or(s.trim()).starts_with("cos:draft:"))
            .unwrap_or(false)
    };
    is_draft(body.get("target_ref"))
        || is_draft(body.get("draft_id"))
        || is_draft(body.pointer("/metadata/draft_id"))
        || body
            .pointer("/metadata/subject_kind")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("cos.draft"))
}

fn is_cos_draft_linked_node(store: &dyn StoreBackend, node: &Node) -> Result<bool, String> {
    if is_cos_draft_linked_body(&node.body) {
        return Ok(true);
    }
    Ok(store.edge_list_kind(Some(&node.id), None, Some("inbox_for"))?.iter().any(|e| {
        let dst = e.dst.as_str().trim();
        dst.strip_prefix("node:").unwrap_or(dst).starts_with("cos:draft:")
    }))
}

fn choice_matches_decision(dec: &Decision, choice: &DecisionChoice) -> bool {
    match choice {
        DecisionChoice::Option { option_id, note } => {
            dec.chosen_option_id.as_deref() == Some(option_id.trim())
                && dec.answer_text == trim_opt(note.as_deref())
        }
        DecisionChoice::OtherDirection { text } => {
            dec.chosen_option_id.is_none() && dec.answer_text == trim_opt(Some(text.as_str()))
        }
    }
}

/// Returns `true` when `node` is a canonical [`Decision`] [`InboxNode`] carrying a
/// `decision_packet` (and not a domain node such as `task`, `goal`, or `knowledge`).
pub fn is_canonical_decision_node(node: &Node) -> bool {
    !node.deleted
        && InboxNode::is_inbox_or_digest_node(node)
        && node.has_tag(INBOX_NODE_KIND)
        && node
            .body
            .get("inbox_kind")
            .and_then(Value::as_str)
            .is_some_and(|k| k.trim().eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST))
        && node.body.get(DECISION_PACKET_FIELD).is_some_and(Value::is_object)
        && !is_computer_approval_inbox_body(&node.body)
}

/// Returns `true` when an [`InboxNode`] payload carries a non-null `decision_packet` and is not a
/// computer-use approval (used by [`crate::inbox::validate_decision_answer`]).
pub(crate) fn inbox_has_canonical_decision_packet(inbox: &InboxNode) -> bool {
    if inbox.inbox_kind != InboxItemKind::DecisionRequest {
        return false;
    }
    if !inbox.payload.get(DECISION_PACKET_FIELD).is_some_and(Value::is_object) {
        return false;
    }
    let is_cu = inbox
        .payload
        .get("metadata")
        .and_then(|m| m.get("trigger"))
        .and_then(Value::as_str)
        .is_some_and(|t| is_computer_approval_trigger(t.trim()));
    !is_cu
}

/// Reads the canonical positive `snoozed_until_ms` timestamp from a decision node body, if set.
pub fn decision_snoozed_until_ms(body: &Value) -> Option<i64> {
    body.get(DECISION_PACKET_FIELD)
        .and_then(|p| p.get("snoozed_until_ms"))
        .or_else(|| body.get("snoozed_until_ms"))
        .and_then(Value::as_i64)
        .filter(|&v| v > 0)
}

/// Reads a canonical [`DecisionStatus`] from `node` if it is a canonical decision node.
pub fn decision_status_of_node(node: &Node) -> Option<DecisionStatus> {
    if !is_canonical_decision_node(node) {
        return None;
    }
    parse_decision_status_body(&node.body).ok().flatten()
}

/// Computes canonical normalized tags for a decision [`InboxNode`], preserving all
/// non-`status:*` and non-`attention:*` tags (including wait-target tags) and ensuring the
/// immutable [`DECISION_NODE_TAG`] marker is attached.
pub fn canonical_decision_tags(
    existing_tags: &[String],
    inbox_status: InboxItemStatus,
    attention_reason: crate::inbox::AttentionReason,
) -> Result<Vec<String>, String> {
    let mut tags = canonical_inbox_tags(existing_tags, inbox_status, attention_reason)?;
    if !tags.iter().any(|t| norm_tag(t) == DECISION_NODE_TAG) {
        tags.push(DECISION_NODE_TAG.to_string());
    }
    normalize_tags(&tags)
}

fn has_quorum_or_command_policy(body: &Value) -> Result<bool, String> {
    if body.get("command_id").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()) {
        return Ok(true);
    }
    let (_, explicit_or_multi) = ApprovalPolicy::from_node_body(body, PolicyRole::Owner)?;
    Ok(explicit_or_multi)
}

fn is_requester_owner(caller: &str, owner: &str) -> bool {
    let o = owner.trim();
    !o.is_empty() && (o == caller || canonical_caller_principal(o).is_ok_and(|c| c == caller))
}

fn transition_err(id: &str, from: DecisionStatus, to: DecisionStatus) -> String {
    format!(
        "decision '{id}' is already '{}' and cannot transition to '{}'",
        from.as_str(),
        to.as_str()
    )
}

impl Decision {
    /// Returns `true` when this decision is still awaiting a human choice and has a linked
    /// discussion thread (`open | clarifying` with `discussion_thread_id` set).
    pub fn is_discussing(&self) -> bool {
        self.status.is_open_or_clarifying() && self.discussion_thread_id.is_some()
    }

    /// Strictly decodes a canonical [`Decision`] from a Store [`Node`].
    pub fn from_node(node: &Node) -> Result<Self, String> {
        let inbox = InboxNode::from_node_compat(node)?;
        if inbox.inbox_kind != InboxItemKind::DecisionRequest {
            return Err(format!(
                "inbox item '{}' has kind '{}', expected '{INBOX_KIND_DECISION_REQUEST}'",
                node.id,
                inbox.inbox_kind.as_str()
            ));
        }
        if is_computer_approval_inbox_body(&node.body) {
            return Err(format!(
                "inbox item '{}' is a computer approval and cannot use canonical Decision lifecycle",
                node.id
            ));
        }
        let raw_packet =
            inbox.payload.get(DECISION_PACKET_FIELD).filter(|v| !v.is_null()).ok_or_else(|| {
                format!("decision node '{}' missing '{DECISION_PACKET_FIELD}'", node.id)
            })?;
        let packet: DecisionPacket = serde_json::from_value(raw_packet.clone())
            .map_err(|e| format!("decision node '{}' invalid packet: {e}", node.id))?;
        packet.validate_structural().map_err(|e| format!("decision node '{}': {e}", node.id))?;
        let status = parse_decision_status_body(&node.body)
            .map_err(|e| format!("decision node '{}': {e}", node.id))?
            .ok_or_else(|| {
                format!("decision node '{}' missing '{DECISION_STATUS_FIELD}'", node.id)
            })?;
        if !status.matches_inbox_status(inbox.status) {
            return Err(format!(
                "decision node '{}' has decision_status '{}' incompatible with inbox status '{}'",
                node.id,
                status.as_str(),
                inbox.status.as_str()
            ));
        }
        let p = &inbox.payload;
        let clarifications = parse_clarifications(p.get(DECISION_CLARIFICATIONS_FIELD))
            .map_err(|e| format!("decision node '{}': {e}", node.id))?;
        let discussion_thread_id = parse_discussion_thread_id(&node.body)
            .map_err(|e| format!("decision node '{}': {e}", node.id))?;
        let requested_by = opt_str(p, "requested_by")
            .or_else(|| opt_str(p, "principal"))
            .unwrap_or_else(|| node.owner.clone());
        let created_at_ms = opt_pos_i64(p, "created_at").unwrap_or(node.updated_at);
        Ok(Self {
            id: node.id.clone(),
            status,
            packet,
            requested_by,
            created_at_ms,
            thread_id: opt_str(p, "thread_id"),
            discussion_thread_id,
            subject_ref: opt_str(p, "target_ref"),
            clarifications,
            chosen_option_id: opt_str(p, "chosen_option_id"),
            answer_text: opt_str(p, "answer_text"),
            answered_at_ms: opt_pos_i64(p, "answered_at_ms"),
            answered_by: opt_str(p, "answered_by"),
            resolution_client_op_id: opt_str(p, DECISION_RESOLUTION_OP_ID_FIELD),
            resolved_at_ms: opt_pos_i64(p, "decision_resolved_at_ms"),
            resolved_by: opt_str(p, "decision_resolved_by"),
            resolution_note: opt_str(p, "resolution_note"),
            close_reason: opt_str(p, "close_reason"),
            replacement_id: opt_str(p, "replacement_id"),
            closed_at_ms: opt_pos_i64(p, "closed_at_ms"),
            closed_by: opt_str(p, "closed_by"),
        })
    }

    /// Decodes either a canonical [`Decision`] node or a legacy pre-packet `decision_request`
    /// [`InboxNode`] without requiring a Store migration. Unmatched prose `recommendation` values
    /// on legacy rows are preserved in `recommendation_rationale` and never mapped to `options[0]`.
    pub fn from_inbox_node_compat(node: &Node) -> Result<Self, String> {
        if node.body.get(DECISION_PACKET_FIELD).is_some_and(|v| !v.is_null()) {
            return Self::from_node(node);
        }
        let inbox = InboxNode::from_node_compat(node)?;
        if inbox.inbox_kind != InboxItemKind::DecisionRequest {
            return Err(format!(
                "inbox item '{}' has kind '{}', expected '{INBOX_KIND_DECISION_REQUEST}'",
                node.id,
                inbox.inbox_kind.as_str()
            ));
        }
        let p = &inbox.payload;
        let headline = opt_str(p, "title")
            .or_else(|| opt_str(p, "prompt"))
            .or_else(|| opt_str(p, "question"))
            .unwrap_or_default();
        let context = opt_str(p, "context")
            .or_else(|| opt_str(p, "summary"))
            .or_else(|| opt_str(p, "reason"))
            .unwrap_or_default();
        let options = parse_legacy_options(p.get("options").or_else(|| p.get("choices")))?;
        let raw_rec = opt_str(p, "recommendation").or_else(|| opt_str(p, "default"));
        let recommended_option_id = raw_rec.as_deref().and_then(|rec| {
            options
                .iter()
                .find(|o| o.id == rec || o.label.eq_ignore_ascii_case(rec))
                .map(|o| o.id.clone())
        });
        let recommendation_rationale = if recommended_option_id.is_none() { raw_rec } else { None };
        let status = parse_decision_status_body(&node.body)?
            .unwrap_or_else(|| DecisionStatus::from_legacy_inbox_status(inbox.status));
        let answer_text = opt_str(p, "answer_text").or_else(|| opt_str(p, "answer"));
        let resolved_at_ms = opt_pos_i64(p, "resolved_at");
        let resolved_by = opt_str(p, "resolved_by");
        Ok(Self {
            id: node.id.clone(),
            status,
            packet: DecisionPacket {
                headline,
                context,
                if_ignored: opt_str(p, "if_ignored"),
                evidence: Vec::new(),
                technical_details: opt_str(p, "technical_details"),
                options,
                recommended_option_id,
                recommendation_rationale,
                snoozed_until_ms: opt_pos_i64(p, "snoozed_until_ms")
                    .or_else(|| opt_pos_i64(p, "deferred_until_ms")),
            },
            requested_by: opt_str(p, "requested_by")
                .or_else(|| opt_str(p, "principal"))
                .unwrap_or_else(|| node.owner.clone()),
            created_at_ms: opt_pos_i64(p, "created_at").unwrap_or(node.updated_at),
            thread_id: opt_str(p, "thread_id"),
            discussion_thread_id: opt_str(p, DECISION_DISCUSSION_THREAD_FIELD),
            subject_ref: opt_str(p, "target_ref"),
            clarifications: parse_clarifications(p.get(DECISION_CLARIFICATIONS_FIELD))?,
            chosen_option_id: opt_str(p, "chosen_option_id"),
            answer_text,
            answered_at_ms: opt_pos_i64(p, "answered_at_ms").or(resolved_at_ms),
            answered_by: opt_str(p, "answered_by").or_else(|| resolved_by.clone()),
            resolution_client_op_id: opt_str(p, DECISION_RESOLUTION_OP_ID_FIELD),
            resolved_at_ms,
            resolved_by,
            resolution_note: opt_str(p, "resolution_note"),
            close_reason: opt_str(p, "close_reason"),
            replacement_id: opt_str(p, "replacement_id"),
            closed_at_ms: opt_pos_i64(p, "closed_at_ms"),
            closed_by: opt_str(p, "closed_by"),
        })
    }

    /// Pure state-machine reducer applying `mutation` to `self`. Returns `Ok(false)` when a
    /// `message_id`-keyed clarification mutation was already recorded (idempotent replay).
    pub fn apply_transition(
        &mut self,
        mutation: DecisionMutation,
        actor: &str,
        now_ms: i64,
    ) -> Result<bool, String> {
        let actor = validate_non_empty("decision actor", actor)?.to_string();
        if now_ms <= 0 {
            return Err(format!("decision timestamp must be positive, got {now_ms}"));
        }
        match mutation {
            DecisionMutation::AskQuestion { question, message_id } => {
                if !self.status.can_transition_to(DecisionStatus::Clarifying) {
                    return Err(transition_err(&self.id, self.status, DecisionStatus::Clarifying));
                }
                let q = validate_non_empty("clarifying question", &question)?.to_string();
                let mid = trim_opt(message_id.as_deref());
                if let Some(ref id) = mid {
                    if self
                        .clarifications
                        .iter()
                        .any(|c| c.question_message_id.as_deref() == Some(id.as_str()))
                    {
                        return Ok(false);
                    }
                }
                self.clarifications.push(DecisionClarification {
                    question: q,
                    asked_by: actor,
                    asked_at_ms: now_ms,
                    question_message_id: mid,
                    answer: None,
                    answered_by: None,
                    answered_at_ms: None,
                    answer_message_id: None,
                });
                self.status = DecisionStatus::Clarifying;
                Ok(true)
            }
            DecisionMutation::StartDiscussion { .. } => {
                if self.discussion_thread_id.is_some() {
                    return Ok(false);
                }
                if !self.status.can_transition_to(DecisionStatus::Clarifying) {
                    return Err(transition_err(&self.id, self.status, DecisionStatus::Clarifying));
                }
                self.discussion_thread_id = Some(derive_decision_discussion_thread_id(&self.id));
                self.status = DecisionStatus::Clarifying;
                Ok(true)
            }
            DecisionMutation::AnswerQuestion { answer, message_id } => {
                let mid = trim_opt(message_id.as_deref());
                if self.status.is_open_or_clarifying() {
                    if let Some(ref id) = mid {
                        if self
                            .clarifications
                            .iter()
                            .any(|c| c.answer_message_id.as_deref() == Some(id.as_str()))
                        {
                            return Ok(false);
                        }
                    }
                }
                if !self.status.can_transition_to(DecisionStatus::Open) {
                    return Err(transition_err(&self.id, self.status, DecisionStatus::Open));
                }
                let ans = validate_non_empty("clarification answer", &answer)?.to_string();
                let entry =
                    self.clarifications.iter_mut().rev().find(|c| c.answer.is_none()).ok_or_else(
                        || format!("decision '{}' has no unanswered clarifying question", self.id),
                    )?;
                entry.answer = Some(ans);
                entry.answered_by = Some(actor);
                entry.answered_at_ms = Some(now_ms);
                entry.answer_message_id = mid;
                self.status = DecisionStatus::Open;
                Ok(true)
            }
            DecisionMutation::Decide { choice } => {
                if !self.status.can_transition_to(DecisionStatus::Answered) {
                    return Err(transition_err(&self.id, self.status, DecisionStatus::Answered));
                }
                match choice {
                    DecisionChoice::Option { option_id, note } => {
                        let oid = option_id.trim();
                        if oid.is_empty() || self.packet.option_by_id(oid).is_none() {
                            let valid: Vec<&str> =
                                self.packet.options.iter().map(|o| o.id.as_str()).collect();
                            return Err(format!(
                                "decision option_id '{oid}' does not match any option id in {valid:?}"
                            ));
                        }
                        self.chosen_option_id = Some(oid.to_string());
                        self.answer_text = trim_opt(note.as_deref());
                    }
                    DecisionChoice::OtherDirection { text } => {
                        let clean = validate_non_empty("other_direction", &text)?.to_string();
                        self.chosen_option_id = None;
                        self.answer_text = Some(clean);
                    }
                }
                self.answered_at_ms = Some(now_ms);
                self.answered_by = Some(actor);
                self.status = DecisionStatus::Answered;
                Ok(true)
            }
            DecisionMutation::Resolve { note } => {
                if !self.status.can_transition_to(DecisionStatus::Resolved) {
                    return Err(transition_err(&self.id, self.status, DecisionStatus::Resolved));
                }
                self.resolved_at_ms = Some(now_ms);
                self.resolved_by = Some(actor);
                self.resolution_note = trim_opt(note.as_deref());
                self.status = DecisionStatus::Resolved;
                Ok(true)
            }
            DecisionMutation::Supersede { reason, replacement_id } => {
                if !self.status.can_transition_to(DecisionStatus::Superseded) {
                    return Err(transition_err(&self.id, self.status, DecisionStatus::Superseded));
                }
                self.close_reason = trim_opt(reason.as_deref());
                self.replacement_id = trim_opt(replacement_id.as_deref());
                self.closed_at_ms = Some(now_ms);
                self.closed_by = Some(actor);
                self.status = DecisionStatus::Superseded;
                Ok(true)
            }
            DecisionMutation::Cancel { reason } => {
                if !self.status.can_transition_to(DecisionStatus::Cancelled) {
                    return Err(transition_err(&self.id, self.status, DecisionStatus::Cancelled));
                }
                self.close_reason = trim_opt(reason.as_deref());
                self.closed_at_ms = Some(now_ms);
                self.closed_by = Some(actor);
                self.status = DecisionStatus::Cancelled;
                Ok(true)
            }
        }
    }
}

fn parse_legacy_options(raw: Option<&Value>) -> Result<Vec<DecisionOption>, String> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        match item {
            Value::String(s) => {
                let label = s.trim();
                if !label.is_empty() {
                    out.push(DecisionOption {
                        id: format!("opt_{idx}"),
                        label: label.to_string(),
                        summary: None,
                        tradeoff: None,
                        what_happens_next: None,
                        door: DecisionDoor::TwoWay,
                    });
                }
            }
            Value::Object(_) => {
                let opt: DecisionOption = serde_json::from_value(item.clone())
                    .map_err(|e| format!("invalid legacy decision option at index {idx}: {e}"))?;
                out.push(opt);
            }
            _ => {
                return Err(format!(
                    "invalid legacy decision option at index {idx}: expected string or object"
                ));
            }
        }
    }
    Ok(out)
}

/// Opens a canonical `open` [`Decision`] [`InboxNode`], validating [`DecisionPacket`] (including
/// the `recommended_option_id` foreign key), attaching [`DECISION_NODE_TAG`], linking `req.subject`
/// via `inbox_for`, and emitting [`DECISION_REQUESTED_EVENT`] in one atomic commit.
pub fn create_decision_node(
    store: &dyn StoreBackend,
    req: DecisionCreateReq,
) -> Result<(String, u64), String> {
    let packet = req.packet.normalized()?;
    if req.decision_kind == DecisionPromptKind::Choice && packet.options.len() < 2 {
        return Err("choice decision requires at least 2 distinct options".into());
    }
    let requested_by = canonical_caller_principal(validate_non_empty(
        "decision requested_by",
        &req.requested_by,
    )?)?;
    let metadata = req.metadata.filter(|v| !v.is_null());
    if metadata
        .as_ref()
        .and_then(|m| m.get("trigger"))
        .and_then(Value::as_str)
        .is_some_and(|t| is_computer_approval_trigger(t.trim()))
    {
        return Err(
            "computer-use approvals must use create_decision_inbox_node, not DecisionPacket".into(),
        );
    }
    let explicit_handles = req.target_handles.clone();
    let handles = if req.target_handles.is_empty() {
        vec!["role:human".to_string(), requested_by.clone()]
    } else {
        req.target_handles
    };
    let subject_ref = req.subject.as_ref().map(|h| match h {
        Handle::Node(id) => id.clone(),
        other => other.to_string(),
    });
    let thread_id = trim_opt(req.thread_id.as_deref());
    let created_at = store.now_ms();
    let dkind = req.decision_kind;
    let packet_val = serde_json::to_value(&packet).map_err(|e| e.to_string())?;
    let options_val = serde_json::to_value(&packet.options).map_err(|e| e.to_string())?;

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
            .with_field("title", json!(packet.headline))
            .with_field("prompt", json!(packet.headline))
            .with_field("context", json!(packet.context))
            .with_field("principal", json!(requested_by))
            .with_field("requested_by", json!(requested_by))
            .with_field("created_at", json!(created_at))
            .with_field(DECISION_PACKET_FIELD, packet_val.clone())
            .with_field(DECISION_STATUS_FIELD, json!(DecisionStatus::Open.as_str()));
        if !packet.options.is_empty() {
            node.payload.insert("options".into(), options_val.clone());
        }
        if let Some(ref sr) = subject_ref {
            node.payload.insert("target_ref".into(), json!(sr));
        }
        if let Some(ref th) = thread_id {
            node.payload.insert("thread_id".into(), json!(th));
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

fn write_opt_str(map: &mut Map<String, Value>, key: &str, val: Option<&str>) {
    match val {
        Some(s) => {
            map.insert(key.into(), Value::String(s.to_string()));
        }
        None => {
            map.remove(key);
        }
    }
}

fn write_opt_i64(map: &mut Map<String, Value>, key: &str, val: Option<i64>) {
    match val {
        Some(v) => {
            map.insert(key.into(), json!(v));
        }
        None => {
            map.remove(key);
        }
    }
}

fn sync_decision_fields_into_payload(
    dec: &Decision,
    payload: &mut Map<String, Value>,
) -> Result<(), String> {
    payload.insert(DECISION_STATUS_FIELD.into(), json!(dec.status.as_str()));
    if dec.clarifications.is_empty() {
        payload.remove(DECISION_CLARIFICATIONS_FIELD);
    } else {
        payload.insert(
            DECISION_CLARIFICATIONS_FIELD.into(),
            serde_json::to_value(&dec.clarifications).map_err(|e| e.to_string())?,
        );
    }
    write_opt_str(payload, DECISION_DISCUSSION_THREAD_FIELD, dec.discussion_thread_id.as_deref());
    write_opt_str(payload, "chosen_option_id", dec.chosen_option_id.as_deref());
    write_opt_str(payload, "answer_text", dec.answer_text.as_deref());
    write_opt_i64(payload, "answered_at_ms", dec.answered_at_ms);
    write_opt_str(payload, "answered_by", dec.answered_by.as_deref());
    write_opt_str(
        payload,
        DECISION_RESOLUTION_OP_ID_FIELD,
        dec.resolution_client_op_id.as_deref(),
    );
    write_opt_i64(payload, "decision_resolved_at_ms", dec.resolved_at_ms);
    write_opt_str(payload, "decision_resolved_by", dec.resolved_by.as_deref());
    write_opt_str(payload, "resolution_note", dec.resolution_note.as_deref());
    write_opt_str(payload, "close_reason", dec.close_reason.as_deref());
    write_opt_str(payload, "replacement_id", dec.replacement_id.as_deref());
    write_opt_i64(payload, "closed_at_ms", dec.closed_at_ms);
    write_opt_str(payload, "closed_by", dec.closed_by.as_deref());
    Ok(())
}

struct PlannedDecisionMutation {
    node: Node,
    decision: Decision,
    actor: String,
    now_ms: i64,
    preconditions: Vec<Precondition>,
    ops: Vec<CommitOp>,
}

struct DiscussionThreadSpec<'a> {
    decision_id: &'a str,
    thread_id: &'a str,
    channel: &'a str,
    packet: &'a DecisionPacket,
    actor: &'a str,
    caller_principal: &'a str,
    now_ms: i64,
    handles: &'a [String],
    client_op_id: Option<&'a str>,
}

/// Builds the root `message` node, `about` edge (strictly to `node:<decision_id>`), and
/// `decision.discussion_started` + `message` events for a newly spawned discussion thread.
/// Intentionally omits `decision_id`, `reply_to`, `thread_id`, `work_id`, and `task_id` from the
/// root message body so `waiting_sync` never treats the seed or replies as an auto-resolution and
/// thread walkers treat it as a standalone root.
fn build_discussion_thread_ops(spec: DiscussionThreadSpec<'_>) -> Vec<CommitOp> {
    let seed = format_decision_discussion_seed(spec.packet);
    let mut tags = vec![MESSAGE_NODE_KIND.to_string()];
    if spec.channel != DEFAULT_DISCUSSION_CHANNEL {
        tags.push(format!("channel:{}", spec.channel));
    }
    let mut msg_body = json!({
        "body": seed,
        "text": seed,
        "author": spec.actor,
        "channel": spec.channel,
        "created_at": spec.now_ms,
    });
    let mut started_payload = json!({
        "node_id": spec.decision_id,
        "request_id": spec.decision_id,
        "discussion_thread_id": spec.thread_id,
        "channel": spec.channel,
        "actor": spec.actor,
        "at_ms": spec.now_ms,
        "handles": spec.handles,
    });
    let mut msg_ev_payload = json!({
        "message_id": spec.thread_id,
        "channel": spec.channel,
    });
    if let Some(op_id) = spec.client_op_id {
        msg_body["client_op_id"] = json!(op_id);
        started_payload["client_op_id"] = json!(op_id);
        msg_ev_payload["client_op_id"] = json!(op_id);
    }
    vec![
        CommitOp::PutNode {
            id: Some(spec.thread_id.to_string()),
            tags,
            owner: spec.actor.to_string(),
            body: msg_body,
        },
        CommitOp::PutEdge {
            actor: spec.caller_principal.to_string(),
            src: spec.thread_id.to_string(),
            dst: Handle::Node(spec.decision_id.to_string()),
            kind: Some(EDGE_KIND_ABOUT.into()),
        },
        CommitOp::EmitEvent {
            kind: DECISION_DISCUSSION_STARTED_EVENT.into(),
            actor: spec.caller_principal.to_string(),
            target: spec.decision_id.to_string(),
            payload: started_payload,
        },
        CommitOp::EmitEvent {
            kind: MESSAGE_NODE_KIND.into(),
            actor: spec.caller_principal.to_string(),
            target: spec.thread_id.to_string(),
            payload: msg_ev_payload,
        },
    ]
}

fn plan_decision_mutation(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    mutation: DecisionMutation,
    opts: DecisionMutationOpts<'_>,
) -> Result<PlannedDecisionMutation, String> {
    plan_decision_mutation_with_op_id(store, caller, node_id, mutation, opts, None)
}

fn plan_decision_mutation_with_op_id(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    mutation: DecisionMutation,
    opts: DecisionMutationOpts<'_>,
    client_op_id: Option<&str>,
) -> Result<PlannedDecisionMutation, String> {
    let clean_op_id = client_op_id.map(|raw| validate_client_op_id(raw.trim())).transpose()?;
    let node = store
        .node_get(node_id)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("decision inbox item '{node_id}' not found"))?;
    if has_quorum_or_command_policy(&node.body)? {
        return Err(format!(
            "decision '{node_id}' uses a quorum/command approval policy and cannot carry decision_packet"
        ));
    }
    if matches!(mutation, DecisionMutation::StartDiscussion { .. })
        && is_cos_draft_linked_node(store, &node)?
    {
        return Err(format!(
            "decision '{node_id}' targets a cos.draft and must route through cos.control"
        ));
    }
    let mut inbox = InboxNode::from_node_compat(&node)?;
    let mut dec = Decision::from_node(&node)?;
    let actor = canonical_caller_principal(&caller.principal)?;

    let mut overridden_target = None;
    match &mutation {
        DecisionMutation::AskQuestion { .. }
        | DecisionMutation::StartDiscussion { .. }
        | DecisionMutation::Decide { .. } => {
            if !caller.is_human() {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}only human callers may decide or ask clarifying questions"
                ));
            }
            overridden_target = check_inbox_target_responder(store, &node, caller, opts.scope)?;
        }
        DecisionMutation::Supersede { .. } | DecisionMutation::Cancel { .. } => {
            if caller.is_human() {
                overridden_target = check_inbox_target_responder(store, &node, caller, opts.scope)?;
            } else if !is_requester_owner(&actor, &node.owner) {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}caller '{actor}' cannot close decision '{node_id}' owned by '{}'",
                    node.owner
                ));
            }
        }
        DecisionMutation::AnswerQuestion { .. } | DecisionMutation::Resolve { .. } => {
            if caller.is_human() {
                overridden_target = check_inbox_target_responder(store, &node, caller, opts.scope)?;
            }
        }
    }

    let now_ms = store.now_ms();
    let noop = |node: Node, decision: Decision, actor: String| PlannedDecisionMutation {
        node,
        decision,
        actor,
        now_ms,
        preconditions: Vec::new(),
        ops: Vec::new(),
    };

    // Idempotent replay before CAS so retries/double-clicks carrying a stale expected_version
    // return the already-committed discussion thread or matching resolution cleanly.
    if matches!(mutation, DecisionMutation::StartDiscussion { .. })
        && dec.discussion_thread_id.is_some()
    {
        return Ok(noop(node, dec, actor));
    }
    if let (DecisionMutation::Decide { choice }, Some(op_id)) = (&mutation, clean_op_id.as_deref())
    {
        if matches!(dec.status, DecisionStatus::Answered | DecisionStatus::Resolved)
            && dec.resolution_client_op_id.as_deref() == Some(op_id)
        {
            if choice_matches_decision(&dec, choice) {
                return Ok(noop(node, dec, actor));
            }
            return Err(format!(
                "client_op_id '{op_id}' was already used for a different resolution on decision '{node_id}'"
            ));
        }
    }

    if let Some(expected) = opts.expected_version {
        if node.version != expected {
            return Err(cas_conflict("node", node_id, expected, node.version));
        }
    }

    let disc_req_channel = match &mutation {
        DecisionMutation::StartDiscussion { channel } => {
            Some(normalize_discussion_channel(channel.as_deref(), &node)?)
        }
        _ => None,
    };
    let is_decide_mut = matches!(mutation, DecisionMutation::Decide { .. });
    let prev_status = dec.status;
    let prev_inbox_status = inbox.status;
    let changed = dec.apply_transition(mutation, &actor, now_ms)?;
    if !changed {
        return Ok(noop(node, dec, actor));
    }
    if is_decide_mut {
        dec.resolution_client_op_id = clean_op_id.clone();
    }

    let next_inbox_status = dec.status.target_inbox_status(prev_inbox_status);
    sync_decision_fields_into_payload(&dec, &mut inbox.payload)?;
    if let Some(ref ot) = overridden_target {
        inbox.payload.insert("overridden_target".into(), json!(ot));
    }

    let mut handles = vec![format!("node:{}", node.id)];
    if let Ok(req_canon) = canonical_caller_principal(&dec.requested_by) {
        if !handles.contains(&req_canon) {
            handles.push(req_canon);
        }
    }
    if dec.status == DecisionStatus::Open {
        if let Some(arr) = node.body.get("handles").and_then(Value::as_array) {
            for h in arr.iter().filter_map(Value::as_str) {
                let t = h.trim();
                if !t.is_empty() && !handles.iter().any(|x| x == t) {
                    handles.push(t.to_string());
                }
            }
        } else {
            handles.push("role:human".into());
        }
    }

    let mut extra_events = Vec::new();
    let event_kind = match dec.status {
        DecisionStatus::Clarifying => DECISION_CLARIFYING_EVENT,
        DecisionStatus::Open => DECISION_REOPENED_EVENT,
        DecisionStatus::Answered => {
            let (legacy_answer, response_val) = build_answered_envelope(&dec);
            inbox.payload.insert("answer".into(), json!(legacy_answer));
            inbox.payload.insert("response".into(), response_val.clone());
            inbox.payload.insert("resolved_by".into(), json!(actor));
            inbox.payload.insert("resolved_at".into(), json!(now_ms));
            let mut resolved_ev = json!({
                "node_id": node.id,
                "request_id": node.id,
                "status": next_inbox_status.as_str(),
                "decision_status": dec.status.as_str(),
                "cancelled": false,
                "answer": legacy_answer,
                "response": response_val,
                "chosen_option_id": dec.chosen_option_id,
                "answer_text": dec.answer_text,
                "resolved_by": actor,
                "resolved_at": now_ms,
                "handles": handles,
            });
            if let Some(ref ot) = overridden_target {
                resolved_ev["overridden_target"] = json!(ot);
            }
            extra_events.push(CommitOp::EmitEvent {
                kind: DECISION_RESOLVED_EVENT.into(),
                actor: caller.principal.clone(),
                target: node.id.clone(),
                payload: resolved_ev,
            });
            DECISION_ANSWERED_EVENT
        }
        DecisionStatus::Resolved => DECISION_APPLIED_EVENT,
        DecisionStatus::Superseded | DecisionStatus::Cancelled => DECISION_CLOSED_EVENT,
    };

    inbox.status = next_inbox_status;
    let next_tags = canonical_decision_tags(&node.tags, next_inbox_status, inbox.attention_reason)?;
    let new_body = impromptu_core::state::TypedNode::to_body(&inbox)?;

    let mut ev_payload = json!({
        "node_id": node.id,
        "request_id": node.id,
        "status": next_inbox_status.as_str(),
        "prev_decision_status": prev_status.as_str(),
        "decision_status": dec.status.as_str(),
        "actor": actor,
        "at_ms": now_ms,
        "handles": handles,
    });
    if let Some(ref oid) = dec.chosen_option_id {
        ev_payload["chosen_option_id"] = json!(oid);
    }
    if let Some(ref txt) = dec.answer_text {
        ev_payload["answer_text"] = json!(txt);
    }
    if let Some(ref reason) = dec.close_reason {
        ev_payload["close_reason"] = json!(reason);
    }
    if let Some(ref rep) = dec.replacement_id {
        ev_payload["replacement_id"] = json!(rep);
    }
    if let Some(ref ot) = overridden_target {
        ev_payload["overridden_target"] = json!(ot);
    }
    if let Some(ref tid) = dec.discussion_thread_id {
        ev_payload[DECISION_DISCUSSION_THREAD_FIELD] = json!(tid);
    }
    if let Some(ref ch) = disc_req_channel {
        ev_payload["discussion_started"] = json!(true);
        ev_payload["channel"] = json!(ch);
    } else if matches!(dec.status, DecisionStatus::Clarifying | DecisionStatus::Open) {
        if let Some(last) = dec.clarifications.last() {
            ev_payload["clarification"] = serde_json::to_value(last).map_err(|e| e.to_string())?;
        }
    }

    let mut pre = vec![Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
    let mut ops = vec![
        CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: next_tags,
            owner: node.owner.clone(),
            body: new_body,
        },
        CommitOp::EmitEvent {
            kind: event_kind.into(),
            actor: caller.principal.clone(),
            target: node.id.clone(),
            payload: ev_payload,
        },
    ];
    if let (Some(ref ch), Some(ref tid)) = (&disc_req_channel, &dec.discussion_thread_id) {
        pre.push(Precondition::NodeVersion { id: tid.clone(), expected: 0 });
        ops.extend(build_discussion_thread_ops(DiscussionThreadSpec {
            decision_id: &node.id,
            thread_id: tid,
            channel: ch,
            packet: &dec.packet,
            actor: &actor,
            caller_principal: &caller.principal,
            now_ms,
            handles: &handles,
            client_op_id: clean_op_id.as_deref(),
        }));
    }
    if dec.status == DecisionStatus::Superseded {
        if let Some(ref rep) = dec.replacement_id {
            let bare = rep.trim().strip_prefix("node:").unwrap_or(rep.trim()).trim();
            if let Ok(clean) = validate_id("replacement_id", bare) {
                if clean != node.id {
                    ops.push(CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: node.id.clone(),
                        dst: Handle::Node(clean.to_string()),
                        kind: Some(EDGE_KIND_SUPERSEDED_BY.into()),
                    });
                }
            }
        }
    }
    ops.extend(extra_events);

    Ok(PlannedDecisionMutation {
        node,
        decision: dec,
        actor,
        now_ms,
        preconditions: pre,
        ops,
    })
}

/// Atomically applies a typed, CAS-guarded [`DecisionMutation`] to a canonical [`Decision`]
/// [`InboxNode`], enforcing caller authorization, target scoping, and the 6-state transition
/// table.
pub fn apply_decision_mutation(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    mutation: DecisionMutation,
    opts: DecisionMutationOpts<'_>,
) -> Result<Node, String> {
    apply_decision_mutation_with_op_id(store, caller, node_id, mutation, opts, None)
}

fn commit_decision_plan(
    store: &dyn StoreBackend,
    caller: &Caller,
    pre: &[Precondition],
    ops: &[CommitOp],
    client_op_id: Option<&str>,
) -> Result<bool, CommitError> {
    match client_op_id {
        Some(op_id) => {
            let actor =
                canonical_caller_principal(&caller.principal).map_err(CommitError::Validation)?;
            store
                .commit_with_meta(&actor, pre, ops, &CommitMeta::with_client_op_id(op_id))
                .map(|r| r.deduped)
        }
        None => store.commit_as(caller, pre, ops).map(|r| r.deduped),
    }
}

/// Like [`apply_decision_mutation`], passing an optional `client_op_id` for idempotent replay on
/// `StartDiscussion` and `Decide` retries (including concurrent CAS/idempotency races).
pub fn apply_decision_mutation_with_op_id(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    mutation: DecisionMutation,
    opts: DecisionMutationOpts<'_>,
    client_op_id: Option<&str>,
) -> Result<Node, String> {
    let clean_op_id = client_op_id.map(|raw| validate_client_op_id(raw.trim())).transpose()?;
    let replay_check = mutation.clone();
    let plan = plan_decision_mutation_with_op_id(
        store,
        caller,
        node_id,
        mutation,
        opts,
        clean_op_id.as_deref(),
    )?;
    if plan.ops.is_empty() {
        return Ok(plan.node);
    }
    if let Err(err) =
        commit_decision_plan(store, caller, &plan.preconditions, &plan.ops, clean_op_id.as_deref())
    {
        if matches!(err, CommitError::PreconditionFailed(_) | CommitError::IdempotencyConflict(_)) {
            if let Some(fresh) = store.node_get(&plan.node.id)?.filter(|n| !n.deleted) {
                if let Ok(fresh_dec) = Decision::from_node(&fresh) {
                    match (&replay_check, clean_op_id.as_deref()) {
                        (DecisionMutation::StartDiscussion { .. }, _)
                            if fresh_dec.discussion_thread_id.is_some() =>
                        {
                            return Ok(fresh);
                        }
                        (DecisionMutation::Decide { choice }, Some(op_id))
                            if matches!(
                                fresh_dec.status,
                                DecisionStatus::Answered | DecisionStatus::Resolved
                            ) && fresh_dec.resolution_client_op_id.as_deref() == Some(op_id)
                                && choice_matches_decision(&fresh_dec, choice) =>
                        {
                            return Ok(fresh);
                        }
                        _ => {}
                    }
                }
            }
        }
        return Err(err.to_string());
    }
    store
        .node_get(&plan.node.id)?
        .ok_or_else(|| format!("node '{}' missing after commit", plan.node.id))
}

fn read_existing_discussion_channel(
    store: &dyn StoreBackend,
    thread_id: &str,
    fallback: &str,
) -> String {
    store
        .node_get(thread_id)
        .ok()
        .flatten()
        .and_then(|n| n.body.get("channel").and_then(Value::as_str).map(str::to_string))
        .and_then(|raw| parse_channel_slug(&raw).ok())
        .unwrap_or_else(|| fallback.to_string())
}

/// Atomically spawns (or idempotently returns) a linked root discussion thread for a canonical
/// `decision:v1` or legacy pre-packet `decision_request` [`InboxNode`].
///
/// Canonical decisions transition `open | clarifying -> clarifying` with options and waits intact;
/// legacy `decision_request` rows record `discussion_thread_id` without attaching
/// `decision_packet` or `decision_status`. Concurrent/duplicate calls return the single existing
/// `discussion_thread_id` with `created: false`.
pub fn start_decision_discussion(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    req: StartDiscussionReq<'_>,
    opts: DecisionMutationOpts<'_>,
) -> Result<DecisionDiscussionOutcome, String> {
    let clean_op_id = req.client_op_id.map(|raw| validate_client_op_id(raw.trim())).transpose()?;
    let node = store
        .node_get(node_id)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("decision inbox item '{node_id}' not found"))?;
    if is_cos_draft_linked_node(store, &node)? {
        return Err(format!(
            "decision '{node_id}' targets a cos.draft and must route through cos.control"
        ));
    }
    if is_computer_approval_inbox_body(&node.body) {
        return Err(format!(
            "inbox item '{node_id}' is a computer approval and cannot start a decision discussion"
        ));
    }
    if has_quorum_or_command_policy(&node.body)? {
        return Err(format!(
            "decision '{node_id}' uses a quorum/command approval policy and cannot start a decision discussion"
        ));
    }
    let channel = normalize_discussion_channel(req.channel, &node)?;
    if is_canonical_decision_node(&node) {
        let had_thread = parse_discussion_thread_id(&node.body)?.is_some();
        let plan = plan_decision_mutation_with_op_id(
            store,
            caller,
            node_id,
            DecisionMutation::StartDiscussion { channel: Some(channel.clone()) },
            opts,
            clean_op_id.as_deref(),
        )?;
        if plan.ops.is_empty() {
            let tid = plan
                .decision
                .discussion_thread_id
                .ok_or_else(|| format!("decision '{node_id}' missing discussion_thread_id"))?;
            let eff_ch = read_existing_discussion_channel(store, &tid, &channel);
            return Ok(DecisionDiscussionOutcome {
                node: plan.node,
                thread_id: tid,
                channel: eff_ch,
                created: false,
            });
        }
        let tid = plan
            .decision
            .discussion_thread_id
            .clone()
            .ok_or_else(|| format!("decision '{node_id}' missing discussion_thread_id"))?;
        let deduped = match commit_decision_plan(
            store,
            caller,
            &plan.preconditions,
            &plan.ops,
            clean_op_id.as_deref(),
        ) {
            Ok(d) => d,
            Err(err) => {
                if matches!(
                    err,
                    CommitError::PreconditionFailed(_) | CommitError::IdempotencyConflict(_)
                ) {
                    if let Some(fresh) = store.node_get(&plan.node.id)?.filter(|n| !n.deleted) {
                        if let Some(existing) = parse_discussion_thread_id(&fresh.body)? {
                            let eff_ch =
                                read_existing_discussion_channel(store, &existing, &channel);
                            return Ok(DecisionDiscussionOutcome {
                                node: fresh,
                                thread_id: existing,
                                channel: eff_ch,
                                created: false,
                            });
                        }
                    }
                }
                return Err(err.to_string());
            }
        };
        let updated = store
            .node_get(&plan.node.id)?
            .ok_or_else(|| format!("node '{}' missing after commit", plan.node.id))?;
        return Ok(DecisionDiscussionOutcome {
            node: updated,
            thread_id: tid,
            channel,
            created: !had_thread && !deduped,
        });
    }

    // Legacy pre-packet `decision_request` inbox node.
    if !InboxNode::is_inbox_or_digest_node(&node) || !node.has_tag(INBOX_NODE_KIND) {
        return Err(format!("node '{node_id}' is not a decision inbox item"));
    }
    let mut inbox = InboxNode::from_node_compat(&node)?;
    if inbox.inbox_kind != InboxItemKind::DecisionRequest {
        return Err(format!(
            "inbox item '{node_id}' has kind '{}', expected '{INBOX_KIND_DECISION_REQUEST}'",
            inbox.inbox_kind.as_str()
        ));
    }
    if !caller.is_human() {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}only human callers may start a decision discussion"
        ));
    }
    let overridden_target = check_inbox_target_responder(store, &node, caller, opts.scope)?;
    if let Some(existing) = parse_discussion_thread_id(&node.body)? {
        let eff_ch = read_existing_discussion_channel(store, &existing, &channel);
        return Ok(DecisionDiscussionOutcome {
            node,
            thread_id: existing,
            channel: eff_ch,
            created: false,
        });
    }
    if let Some(expected) = opts.expected_version {
        if node.version != expected {
            return Err(cas_conflict("node", node_id, expected, node.version));
        }
    }
    if !inbox.status.is_pending() {
        return Err(format!(
            "decision '{node_id}' is already '{}' and cannot start a discussion",
            inbox.status.as_str()
        ));
    }
    let dec = Decision::from_inbox_node_compat(&node)?;
    let actor = canonical_caller_principal(&caller.principal)?;
    let now_ms = store.now_ms();
    if now_ms <= 0 {
        return Err(format!("decision timestamp must be positive, got {now_ms}"));
    }
    let thread_id = derive_decision_discussion_thread_id(&node.id);
    inbox.payload.insert(DECISION_DISCUSSION_THREAD_FIELD.into(), json!(thread_id));
    if let Some(ref ot) = overridden_target {
        inbox.payload.insert("overridden_target".into(), json!(ot));
    }
    let next_tags = canonical_inbox_tags(&node.tags, inbox.status, inbox.attention_reason)?;
    let new_body = impromptu_core::state::TypedNode::to_body(&inbox)?;
    let mut handles = vec![format!("node:{}", node.id)];
    if let Ok(req_canon) = canonical_caller_principal(&dec.requested_by) {
        if !handles.contains(&req_canon) {
            handles.push(req_canon);
        }
    }
    let pre = [
        Precondition::NodeVersion { id: node.id.clone(), expected: node.version },
        Precondition::NodeVersion { id: thread_id.clone(), expected: 0 },
    ];
    let mut ops = vec![CommitOp::PutNode {
        id: Some(node.id.clone()),
        tags: next_tags,
        owner: node.owner.clone(),
        body: new_body,
    }];
    ops.extend(build_discussion_thread_ops(DiscussionThreadSpec {
        decision_id: &node.id,
        thread_id: &thread_id,
        channel: &channel,
        packet: &dec.packet,
        actor: &actor,
        caller_principal: &caller.principal,
        now_ms,
        handles: &handles,
        client_op_id: clean_op_id.as_deref(),
    }));
    let deduped = match commit_decision_plan(store, caller, &pre, &ops, clean_op_id.as_deref()) {
        Ok(d) => d,
        Err(err) => {
            if matches!(
                err,
                CommitError::PreconditionFailed(_) | CommitError::IdempotencyConflict(_)
            ) {
                if let Some(fresh) = store.node_get(&node.id)?.filter(|n| !n.deleted) {
                    if let Some(existing) = parse_discussion_thread_id(&fresh.body)? {
                        let eff_ch = read_existing_discussion_channel(store, &existing, &channel);
                        return Ok(DecisionDiscussionOutcome {
                            node: fresh,
                            thread_id: existing,
                            channel: eff_ch,
                            created: false,
                        });
                    }
                }
            }
            return Err(err.to_string());
        }
    };
    let updated = store
        .node_get(&node.id)?
        .ok_or_else(|| format!("node '{}' missing after commit", node.id))?;
    Ok(DecisionDiscussionOutcome { node: updated, thread_id, channel, created: !deduped })
}

fn build_answered_envelope(dec: &Decision) -> (String, Value) {
    if let Some(ref oid) = dec.chosen_option_id {
        let label = dec.packet.option_by_id(oid).map(|o| o.label.as_str()).unwrap_or(oid.as_str());
        let mut resp = Map::new();
        resp.insert("option_id".into(), json!(oid));
        resp.insert("label".into(), json!(label));
        resp.insert("value".into(), json!(oid));
        resp.insert("text".into(), json!(label));
        if let Some(ref note) = dec.answer_text {
            resp.insert("note".into(), json!(note));
        }
        (label.to_string(), Value::Object(resp))
    } else {
        let text = dec.answer_text.as_deref().unwrap_or_default();
        (text.to_string(), json!({ "other_direction": text, "text": text, "value": text }))
    }
}

/// Convenience wrapper for `Open | Clarifying -> Clarifying`.
pub fn ask_decision_question(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    question: &str,
    message_id: Option<&str>,
    opts: DecisionMutationOpts<'_>,
) -> Result<Node, String> {
    apply_decision_mutation(
        store,
        caller,
        node_id,
        DecisionMutation::AskQuestion {
            question: question.to_string(),
            message_id: message_id.map(str::to_string),
        },
        opts,
    )
}

/// Convenience wrapper for `Clarifying -> Open`.
pub fn answer_decision_question(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    answer: &str,
    message_id: Option<&str>,
    opts: DecisionMutationOpts<'_>,
) -> Result<Node, String> {
    apply_decision_mutation(
        store,
        caller,
        node_id,
        DecisionMutation::AnswerQuestion {
            answer: answer.to_string(),
            message_id: message_id.map(str::to_string),
        },
        opts,
    )
}

/// Convenience wrapper for `Open | Clarifying -> Answered`.
pub fn decide_decision_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    choice: DecisionChoice,
    opts: DecisionMutationOpts<'_>,
) -> Result<Node, String> {
    apply_decision_mutation(store, caller, node_id, DecisionMutation::Decide { choice }, opts)
}

/// Convenience wrapper for `Answered -> Resolved`.
pub fn resolve_decision_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    note: Option<&str>,
    opts: DecisionMutationOpts<'_>,
) -> Result<Node, String> {
    apply_decision_mutation(
        store,
        caller,
        node_id,
        DecisionMutation::Resolve { note: note.map(str::to_string) },
        opts,
    )
}

/// Canonical `decision.snooze` verb: CAS-guarded `PatchNode` setting or clearing
/// `decision_packet.snoozed_until_ms` (and clearing any stale top-level `snoozed_until_ms`),
/// bounded to [`MAX_DECISION_SNOOZE_HORIZON_MS`] (365 days).
pub fn snooze_decision_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    snoozed_until_ms: Option<i64>,
    opts: DecisionMutationOpts<'_>,
) -> Result<Node, String> {
    if !caller.is_human() {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}only human callers may snooze canonical decisions"
        ));
    }
    let node = store
        .node_get(node_id)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("decision inbox item '{node_id}' not found"))?;
    if let Some(expected) = opts.expected_version {
        if node.version != expected {
            return Err(cas_conflict("node", node_id, expected, node.version));
        }
    }
    let dec = Decision::from_node(&node)?;
    let overridden_target = check_inbox_target_responder(store, &node, caller, opts.scope)?;
    validate_decision_snooze_until(snoozed_until_ms, store.now_ms())?;
    let prev_top = parse_top_level_snooze(&node.body)?;
    if dec.packet.snoozed_until_ms == snoozed_until_ms && prev_top.is_none() {
        return Ok(node);
    }
    let mut patch = json!({
        DECISION_PACKET_FIELD: { "snoozed_until_ms": snoozed_until_ms },
    });
    if prev_top.is_some() {
        patch["snoozed_until_ms"] = Value::Null;
    }
    if let Some(ot) = overridden_target {
        patch["overridden_target"] = json!(ot);
    }
    let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
    let ops = [CommitOp::PatchNode {
        id: node.id.clone(),
        patch,
        actor: caller.principal.clone(),
    }];
    store.commit_as(caller, &pre, &ops).map_err(|e| e.to_string())?;
    store.node_get(&node.id)?.ok_or_else(|| format!("node '{}' missing after commit", node.id))
}

fn select_policy_grant_spec(
    node: &Node,
    dec: &Decision,
    option_id: &str,
    explicit: Option<&PolicyGrantSpec>,
) -> Result<PolicyGrantSpec, String> {
    let opt = dec
        .packet
        .option_by_id(option_id)
        .ok_or_else(|| format!("decision '{}' has no option '{option_id}'", node.id))?;
    if opt.door != DecisionDoor::OneWay {
        return Err(format!(
            "policy_grant decision option '{option_id}' on '{}' must carry door = 'one_way'",
            node.id
        ));
    }
    let embedded = decision_policy_grant(&node.body)?;
    let spec = match (embedded, explicit) {
        (Some(emb), Some(exp)) => {
            exp.validate()?;
            if &emb != exp {
                return Err(format!(
                    "explicit policy_grant does not match decision '{}' metadata.policy_grant",
                    node.id
                ));
            }
            emb
        }
        (Some(emb), None) => emb,
        (None, Some(exp)) => {
            exp.validate()?;
            exp.clone()
        }
        (None, None) => {
            return Err(format!(
                "decision '{}' carries no typed metadata.policy_grant",
                node.id
            ));
        }
    };
    if let Some(ref pinned) = spec.option_id {
        if pinned.trim() != option_id.trim() {
            return Err(format!(
                "policy_grant on '{}' is pinned to option '{}', not '{option_id}'",
                node.id,
                pinned.trim()
            ));
        }
    }
    Ok(spec)
}

/// Builds step 1 of the RBAC-preserving two-step `policy_grant` transition: a single atomic
/// commit that upserts the `ApprovalGrant` (`granted_by == caller`) into
/// [`PROTECTED_ROOT_APPROVALS_NODE_ID`] **and** transitions `node_id` to `answered`, leaving
/// `task_id`, `origin_message_id`, and `msg_owner` completely untouched.
pub fn build_policy_grant_decision_commit(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    choice: DecisionChoice,
    explicit_grant: Option<&PolicyGrantSpec>,
    opts: DecisionMutationOpts<'_>,
) -> Result<(Vec<Precondition>, Vec<CommitOp>, PolicyGrantSpec), String> {
    let option_id = match &choice {
        DecisionChoice::Option { option_id, .. } => option_id.trim().to_string(),
        DecisionChoice::OtherDirection { .. } => {
            return Err("policy_grant requires selecting a declared one_way option".into());
        }
    };
    let mut plan = plan_decision_mutation(
        store,
        caller,
        node_id,
        DecisionMutation::Decide { choice },
        opts,
    )?;
    if plan.ops.is_empty() {
        return Err(format!("decision '{node_id}' is not open for a policy_grant transition"));
    }
    let spec = select_policy_grant_spec(&plan.node, &plan.decision, &option_id, explicit_grant)?;
    let (policy_pre, policy_op) = plan_protected_root_grant_upsert(
        store,
        &plan.actor,
        opts.scope.tenancy,
        &plan.node.id,
        &spec,
        plan.now_ms,
    )?;
    plan.preconditions.push(policy_pre);
    if let Some(op) = policy_op {
        plan.ops.insert(0, op);
    }
    Ok((plan.preconditions, plan.ops, spec))
}

/// Executes step 1 of the RBAC-preserving two-step `policy_grant` transition atomically. If RBAC
/// or grant validation fails, the whole commit aborts and `node_id` remains `open`.
pub fn decide_decision_with_policy_grant(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    choice: DecisionChoice,
    explicit_grant: Option<&PolicyGrantSpec>,
    opts: DecisionMutationOpts<'_>,
) -> Result<Node, String> {
    let (pre, ops, _) =
        build_policy_grant_decision_commit(store, caller, node_id, choice, explicit_grant, opts)?;
    store.commit_as(caller, &pre, &ops).map_err(|e| e.to_string())?;
    store.node_get(node_id)?.ok_or_else(|| format!("node '{node_id}' missing after commit"))
}

/// Step-2 decision resolution helper for a `policy_grant` decision: verifies the matching grant is
/// live in [`PROTECTED_ROOT_APPROVALS_NODE_ID`] (otherwise leaving `node_id` `answered`), then
/// idempotently advances `answered -> resolved` (`decision.applied`) and writes
/// `inbox --resolves--> node:<task_id>`.
///
/// Wait-tag clearing on `task_id` and `origin_message_id` is owned by `packages/swarm`
/// (`apply_policy_grant_follow_up` / `reconcile_waiting_after_commit`).
pub fn resolve_policy_grant_decision(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_id: &str,
    explicit_grant: Option<&PolicyGrantSpec>,
    opts: DecisionMutationOpts<'_>,
) -> Result<Node, String> {
    let node = store
        .node_get(node_id)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("decision inbox item '{node_id}' not found"))?;
    let dec = Decision::from_node(&node)?;
    let spec = match (decision_policy_grant(&node.body)?, explicit_grant) {
        (Some(emb), Some(exp)) => {
            exp.validate()?;
            if &emb != exp {
                return Err(format!(
                    "explicit policy_grant does not match decision '{node_id}' metadata.policy_grant"
                ));
            }
            emb
        }
        (Some(emb), None) => emb,
        (None, Some(exp)) => {
            exp.validate()?;
            exp.clone()
        }
        (None, None) => {
            return Err(format!(
                "decision '{node_id}' lacks a typed policy_grant and remains '{}'",
                dec.status.as_str()
            ));
        }
    };
    if !has_matching_protected_root_grant(store, &spec)? {
        return Err(format!(
            "decision '{node_id}' remains '{}': matching grant for '{}' is absent from '{PROTECTED_ROOT_APPROVALS_NODE_ID}'",
            dec.status.as_str(),
            spec.task_id
        ));
    }
    let dst = Handle::Node(spec.task_id.clone());
    let has_resolves = !store
        .edge_list_kind(Some(&node.id), Some(&dst.as_str()), Some(EDGE_KIND_RESOLVES))?
        .is_empty();
    if dec.status == DecisionStatus::Resolved {
        if has_resolves {
            return Ok(node);
        }
        store
            .commit_as(
                caller,
                &[Precondition::NodeVersion { id: node.id.clone(), expected: node.version }],
                &[CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: node.id.clone(),
                    dst,
                    kind: Some(EDGE_KIND_RESOLVES.into()),
                }],
            )
            .map_err(|e| e.to_string())?;
        return store
            .node_get(&node.id)?
            .ok_or_else(|| format!("node '{}' missing after commit", node.id));
    }
    let mut plan = plan_decision_mutation(
        store,
        caller,
        node_id,
        DecisionMutation::Resolve {
            note: Some(format!("protected-root grant recorded for {}", spec.task_id)),
        },
        opts,
    )?;
    if !has_resolves {
        plan.ops.push(CommitOp::PutEdge {
            actor: caller.principal.clone(),
            src: node.id.clone(),
            dst,
            kind: Some(EDGE_KIND_RESOLVES.into()),
        });
    }
    store
        .commit_as(caller, &plan.preconditions, &plan.ops)
        .map_err(|e| e.to_string())?;
    store.node_get(&node.id)?.ok_or_else(|| format!("node '{}' missing after commit", node.id))
}

// ---------------------------------------------------------------------------
// Raw-commit validation invoked from `InboxResponseValidator`
// ---------------------------------------------------------------------------

fn norm_tag(raw: &str) -> String {
    normalize_tag(raw).unwrap_or_else(|_| raw.trim().to_ascii_lowercase())
}

fn is_inbox_domain_tags(tags: &[String]) -> bool {
    let has_inbox = tags.iter().any(|t| norm_tag(t) == INBOX_NODE_KIND);
    let exempt = tags.iter().any(|t| matches!(norm_tag(t).as_str(), "task" | "goal" | "knowledge"));
    has_inbox && !exempt
}

fn has_decision_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| norm_tag(t) == DECISION_NODE_TAG)
}

fn touches_decision_body(body: &Value) -> bool {
    body.as_object().is_some_and(|o| DECISION_TOUCH_FIELDS.iter().any(|k| o.contains_key(*k)))
}

fn is_untrusted_ctx(ctx: &CommitValidateContext) -> bool {
    ctx.auth.provenance == Some(CommitProvenance::UntrustedData)
        || ctx.meta.provenance == Some(CommitProvenance::UntrustedData)
}

fn decode_staged_packet(
    tags: &[String],
    body: &Value,
) -> Result<Option<(DecisionPacket, DecisionStatus, InboxItemStatus)>, CommitError> {
    let raw_packet = non_null(body, DECISION_PACKET_FIELD);
    let status_opt = parse_decision_status_body(body).map_err(CommitError::Validation)?;
    let has_marker = has_decision_tag(tags);
    let Some(raw_packet) = raw_packet else {
        if status_opt.is_some() || has_marker {
            return Err(CommitError::Validation(format!(
                "inbox node cannot set decision_status or '{DECISION_NODE_TAG}' tag without decision_packet"
            )));
        }
        return Ok(None);
    };
    if !has_marker {
        return Err(CommitError::Validation(format!(
            "canonical decision node must carry '{DECISION_NODE_TAG}' tag"
        )));
    }
    let inbox = InboxNode::from_body_compat(body, tags, Some(InboxItemKind::InputRequest))
        .map_err(CommitError::Validation)?;
    if inbox.inbox_kind != InboxItemKind::DecisionRequest {
        return Err(CommitError::Validation(format!(
            "decision_packet is only valid on '{INBOX_KIND_DECISION_REQUEST}' inbox nodes, got '{}'",
            inbox.inbox_kind.as_str()
        )));
    }
    if is_computer_approval_inbox_body(body) {
        return Err(CommitError::Validation(
            "computer-use approvals cannot carry decision_packet".into(),
        ));
    }
    if has_quorum_or_command_policy(body).map_err(CommitError::Validation)? {
        return Err(CommitError::Validation(
            "quorum- or command-gated decision requests cannot carry decision_packet".into(),
        ));
    }
    let packet: DecisionPacket = serde_json::from_value(raw_packet.clone())
        .map_err(|e| CommitError::Validation(format!("invalid decision_packet: {e}")))?;
    packet.validate_structural().map_err(CommitError::Validation)?;
    let status = status_opt.ok_or_else(|| {
        CommitError::Validation("canonical decision node missing decision_status".into())
    })?;
    if !status.matches_inbox_status(inbox.status) {
        return Err(CommitError::Validation(format!(
            "decision_status '{}' is incompatible with inbox status '{}'",
            status.as_str(),
            inbox.status.as_str()
        )));
    }
    Ok(Some((packet, status, inbox.status)))
}

fn validate_answered_fields(
    packet: &DecisionPacket,
    body: &Value,
    expected_caller: Option<&str>,
) -> Result<(), CommitError> {
    let chosen = match non_null(body, "chosen_option_id") {
        None => None,
        Some(Value::String(s)) => {
            if s.trim().is_empty() || packet.option_by_id(s).is_none() {
                return Err(CommitError::Validation(format!(
                    "chosen_option_id '{s}' does not match any option id in decision_packet"
                )));
            }
            Some(s.as_str())
        }
        Some(_) => {
            return Err(CommitError::Validation("chosen_option_id must be a string".into()));
        }
    };
    let answer_text = match non_null(body, "answer_text") {
        None => None,
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                return Err(CommitError::Validation("answer_text must not be empty".into()));
            }
            Some(t)
        }
        Some(_) => return Err(CommitError::Validation("answer_text must be a string".into())),
    };
    if chosen.is_none() && answer_text.is_none() {
        return Err(CommitError::Validation(
            "answered decision requires chosen_option_id or non-empty answer_text".into(),
        ));
    }
    if body.get("answered_at_ms").and_then(Value::as_i64).is_none_or(|v| v <= 0) {
        return Err(CommitError::Validation(
            "answered decision requires positive answered_at_ms".into(),
        ));
    }
    let Some(answered_by) =
        body.get("answered_by").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    else {
        return Err(CommitError::Validation(
            "answered decision requires non-empty answered_by".into(),
        ));
    };
    if let Some(caller) = expected_caller {
        let canon_ab = canonical_caller_principal(answered_by).map_err(CommitError::Validation)?;
        let canon_caller = canonical_caller_principal(caller).map_err(CommitError::Validation)?;
        if canon_ab != canon_caller {
            return Err(CommitError::PermissionDenied(format!(
                "{PERMISSION_DENIED_PREFIX}answered_by '{answered_by}' must match caller '{caller}'"
            )));
        }
    }
    match non_null(body, DECISION_RESOLUTION_OP_ID_FIELD) {
        None => {}
        Some(Value::String(s)) => {
            validate_client_op_id(s).map_err(CommitError::Validation)?;
        }
        Some(_) => {
            return Err(CommitError::Validation(format!(
                "{DECISION_RESOLUTION_OP_ID_FIELD} must be a string"
            )));
        }
    }
    Ok(())
}

fn validate_clarifications_monotonic(
    prev: &[DecisionClarification],
    next: &[DecisionClarification],
    allow_append: bool,
    allow_answer: bool,
) -> Result<bool, CommitError> {
    if next.len() < prev.len() {
        return Err(CommitError::Validation("cannot remove prior decision clarifications".into()));
    }
    if !allow_append && next.len() > prev.len() {
        return Err(CommitError::Validation(
            "cannot append clarifying questions in this transition".into(),
        ));
    }
    let mut answered_any = false;
    for (p, n) in prev.iter().zip(next.iter()) {
        if p.question != n.question
            || p.asked_by != n.asked_by
            || p.asked_at_ms != n.asked_at_ms
            || p.question_message_id != n.question_message_id
        {
            return Err(CommitError::Validation("cannot alter prior clarifying question".into()));
        }
        if p.answer.is_some() {
            if p != n {
                return Err(CommitError::Validation(
                    "cannot alter an already-answered clarification".into(),
                ));
            }
        } else if n.answer.is_some() {
            if !allow_answer {
                return Err(CommitError::Validation(
                    "cannot attach clarification answer in this transition".into(),
                ));
            }
            if n.answer.as_deref().is_none_or(|a| a.trim().is_empty()) {
                return Err(CommitError::Validation(
                    "clarification answer must not be empty".into(),
                ));
            }
            answered_any = true;
        } else if p != n {
            return Err(CommitError::Validation(
                "cannot alter answer metadata on an unanswered clarification".into(),
            ));
        }
    }
    for added in &next[prev.len()..] {
        if added.question.trim().is_empty() || added.asked_by.trim().is_empty() {
            return Err(CommitError::Validation(
                "clarifying question requires non-empty question and asked_by".into(),
            ));
        }
        if added.answer.is_some() {
            return Err(CommitError::Validation(
                "newly asked clarifying question cannot include a pre-filled answer".into(),
            ));
        }
    }
    Ok(answered_any)
}

async fn check_decision_human_target_state(
    prev: &Node,
    caller: &str,
    auth: (bool, bool, bool),
    overridden_target: Option<&str>,
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let (is_owner, is_admin, _) = auth;
    let mut targets = CollectedHumanTargets::default();
    if let Some(sf) = state {
        let q =
            format!("edges?src={}&kind={EDGE_KIND_AWAITS_READ}", encode_query_component(&prev.id));
        if let Some(raw) = sf(q).await.map_err(CommitError::Backend)? {
            let edges: Vec<Edge> = serde_json::from_value(raw)
                .map_err(|e| CommitError::Backend(format!("decode awaits edges: {e}")))?;
            targets.collect(edges.iter().map(|e| e.dst.as_str()));
        }
    }
    if targets.is_empty() {
        for key in ["handles", "target_handles"] {
            if let Some(arr) = prev.body.get(key).and_then(Value::as_array) {
                targets.collect(arr.iter().filter_map(Value::as_str));
            }
        }
    }
    let caller_lc = caller.to_ascii_lowercase();
    let allowed = targets.is_empty()
        || targets.role_human
        || targets.humans.contains(&caller_lc)
        || (targets.role_owner && is_owner)
        || (targets.role_admin && (is_owner || is_admin))
        || (is_owner && overridden_target.is_some_and(|s| !s.trim().is_empty()));
    if !allowed {
        return Err(CommitError::PermissionDenied(format!(
            "{PERMISSION_DENIED_PREFIX}caller '{caller}' is not a listed target for decision '{}'",
            prev.id
        )));
    }
    Ok(())
}

fn looks_inbox_id(nid: &str) -> bool {
    nid.starts_with("inbox_") || nid.starts_with("inbox:") || nid.starts_with("inbox-")
}

fn awaits_edge_src(op: &CommitOp) -> Option<&str> {
    let src = match op {
        CommitOp::PutEdge { src, kind, .. }
            if kind
                .as_deref()
                .is_some_and(|k| k.trim().eq_ignore_ascii_case(EDGE_KIND_AWAITS_READ)) =>
        {
            src.trim()
        }
        CommitOp::DeleteEdge { src, dst, kind, .. } => {
            let k = kind.as_deref().map(str::trim).unwrap_or("");
            let is_awaits = k.eq_ignore_ascii_case(EDGE_KIND_AWAITS_READ);
            let is_untyped_target =
                k.is_empty() && matches!(dst, Handle::Human(_) | Handle::Role(_));
            if !is_awaits && !is_untyped_target {
                return None;
            }
            src.trim()
        }
        _ => return None,
    };
    (!src.is_empty() && !src.starts_with("state:")).then_some(src)
}

async fn validate_decision_awaits_edges(
    ctx: &CommitValidateContext,
    tenancy: Option<&TenancyMode>,
    awaits_srcs: &BTreeSet<String>,
    state: &Option<StateFn>,
    prev_map: &mut BTreeMap<String, Option<Node>>,
) -> Result<(), CommitError> {
    if awaits_srcs.is_empty() {
        return Ok(());
    }
    let caller = ctx.caller.principal.trim();
    let deny = |m: String| CommitError::PermissionDenied(format!("{PERMISSION_DENIED_PREFIX}{m}"));
    for src in awaits_srcs {
        if state.is_none() && !looks_inbox_id(src) {
            continue;
        }
        if !prev_map.contains_key(src) {
            prev_map.insert(src.clone(), read_state_node(state, src).await?);
        }
        let Some(prev) = prev_map.get(src).and_then(Option::as_ref) else {
            continue;
        };
        if !is_inbox_domain_tags(&prev.tags) || non_null(&prev.body, DECISION_PACKET_FIELD).is_none()
        {
            continue;
        }
        if is_untrusted_ctx(ctx) {
            return Err(deny(format!(
                "untrusted_data provenance cannot mutate awaits edges on canonical decision '{src}'"
            )));
        }
        if !is_human_principal(caller) {
            return Err(deny(format!(
                "caller '{caller}' cannot mutate awaits edges on canonical decision '{src}'"
            )));
        }
        let (is_owner, _, multi_user) =
            resolve_inbox_human_authority(ctx, tenancy, state).await?;
        if multi_user && caller.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Err(deny(format!(
                "caller '{caller}' is not an active non-guest store member"
            )));
        }
        if state.is_some() {
            if let Some(node) = read_state_node(state, caller).await? {
                if is_actor_node_disabled_or_revoked(&node) {
                    return Err(deny(format!(
                        "caller '{caller}' is disabled, suspended, or revoked"
                    )));
                }
            }
        }
        if !is_owner {
            return Err(deny(format!(
                "caller '{caller}' cannot mutate awaits edges on canonical decision '{src}' (requires Store Owner)"
            )));
        }
    }
    Ok(())
}

/// Validates canonical [`DecisionPacket`] invariants (including `recommended_option_id` FK),
/// prompt/target/domain-tag/answer immutability, `awaits` wait-target edge mutations, and 6-state
/// lifecycle transitions for staged `inbox` node commits.
pub(crate) async fn validate_decision_commit_ops(
    ctx: &CommitValidateContext,
    tenancy: Option<&TenancyMode>,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let caller = ctx.caller.principal.trim();
    let is_store = is_store_principal(caller);
    let looks_inbox = looks_inbox_id;
    let mut ids = BTreeSet::new();
    let mut strict_ids = BTreeSet::new();
    let mut awaits_srcs = BTreeSet::new();
    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, body, .. } => {
                let inbox_tagged = is_inbox_domain_tags(tags);
                let has_inbox = tags.iter().any(|t| norm_tag(t) == INBOX_NODE_KIND);
                let rel = has_inbox || has_decision_tag(tags) || touches_decision_body(body);
                match id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(nid) if !nid.starts_with("state:") && (rel || looks_inbox(nid)) => {
                        if inbox_tagged || looks_inbox(nid) {
                            strict_ids.insert(nid.to_string());
                        }
                        ids.insert(nid.to_string());
                    }
                    None if inbox_tagged => {
                        if let Some((packet, st, _)) = decode_staged_packet(tags, body)? {
                            validate_new_decision_state(ctx, is_store, &packet, st, body)?;
                        } else if !is_store
                            && non_null(body, DECISION_DISCUSSION_THREAD_FIELD).is_some()
                        {
                            return Err(CommitError::Validation(format!(
                                "new inbox item cannot pre-fill '{DECISION_DISCUSSION_THREAD_FIELD}'"
                            )));
                        }
                    }
                    _ => {}
                }
            }
            CommitOp::PatchNode { id, patch, .. } => {
                let nid = id.trim();
                let rel = touches_decision_body(patch)
                    || patch.get("status").is_some()
                    || patch.get("metadata").is_some()
                    || patch.as_object().is_some_and(|o| {
                        DECISION_TARGET_FIELDS
                            .iter()
                            .chain(ANSWER_IMMUTABLE_FIELDS.iter())
                            .any(|k| o.contains_key(*k))
                    })
                    || looks_inbox(nid);
                if !nid.is_empty() && !nid.starts_with("state:") && rel {
                    if looks_inbox(nid) {
                        strict_ids.insert(nid.to_string());
                    }
                    ids.insert(nid.to_string());
                }
            }
            CommitOp::AddTags { id, tags, .. } | CommitOp::RemoveTags { id, tags, .. } => {
                let nid = id.trim();
                let rel = has_decision_tag(tags)
                    || tags.iter().any(|t| {
                        let nt = norm_tag(t);
                        nt.starts_with("status:")
                            || matches!(nt.as_str(), INBOX_NODE_KIND | "task" | "goal" | "knowledge")
                    });
                if !nid.is_empty() && !nid.starts_with("state:") && rel {
                    if looks_inbox(nid) {
                        strict_ids.insert(nid.to_string());
                    }
                    ids.insert(nid.to_string());
                }
            }
            CommitOp::DeleteNode { id, .. } if !is_store && state.is_some() => {
                let nid = id.trim();
                if !nid.is_empty() && !nid.starts_with("state:") {
                    ids.insert(nid.to_string());
                }
            }
            CommitOp::EmitEvent { kind, .. }
                if !is_store
                    && kind.trim().eq_ignore_ascii_case(DECISION_DISCUSSION_STARTED_EVENT) =>
            {
                if is_untrusted_ctx(ctx) || !is_human_principal(caller) {
                    return Err(CommitError::PermissionDenied(format!(
                        "{PERMISSION_DENIED_PREFIX}only human callers may emit '{DECISION_DISCUSSION_STARTED_EVENT}'"
                    )));
                }
            }
            _ if !is_store => {
                if let Some(src) = awaits_edge_src(op) {
                    awaits_srcs.insert(src.to_string());
                }
            }
            _ => {}
        }
    }
    if ids.is_empty() && awaits_srcs.is_empty() {
        return Ok(());
    }

    let mut prev_map: BTreeMap<String, Option<Node>> = BTreeMap::new();
    let mut staged: BTreeMap<String, (Vec<String>, Value, bool)> = BTreeMap::new();
    for nid in ids {
        if state.is_none() && (is_store || !strict_ids.contains(&nid)) {
            continue;
        }
        let prev = read_state_node(state, &nid).await?;
        match &prev {
            Some(n) => {
                staged.insert(nid.clone(), (n.tags.clone(), n.body.clone(), false));
            }
            None => {
                staged.insert(nid.clone(), (Vec::new(), Value::Object(Map::new()), false));
            }
        }
        prev_map.insert(nid, prev);
    }
    for op in ops {
        match op {
            CommitOp::PutNode { id: Some(id), tags, body, .. } => {
                if let Some(s) = staged.get_mut(id.trim()) {
                    if s.2 {
                        s.0.clear();
                    }
                    let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                    if !norm.is_empty() {
                        s.0 = norm;
                    }
                    s.1 = body.clone();
                    s.2 = false;
                }
            }
            CommitOp::PatchNode { id, patch, .. } => {
                if let Some(s) = staged.get_mut(id.trim()) {
                    if s.2 {
                        s.2 = false;
                        s.0.clear();
                        s.1 = Value::Object(Map::new());
                    }
                    apply_json_merge_patch(&mut s.1, patch).map_err(CommitError::Validation)?;
                }
            }
            CommitOp::AddTags { id, tags, .. } => {
                if let Some(s) = staged.get_mut(id.trim()) {
                    for t in tags {
                        let nt = norm_tag(t);
                        if !s.0.iter().any(|cur| norm_tag(cur) == nt) {
                            s.0.push(nt);
                        }
                    }
                }
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                if let Some(s) = staged.get_mut(id.trim()) {
                    let drop_set: BTreeSet<String> = tags.iter().map(|t| norm_tag(t)).collect();
                    s.0.retain(|cur| !drop_set.contains(&norm_tag(cur)));
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                if let Some(s) = staged.get_mut(id.trim()) {
                    s.2 = true;
                }
            }
            _ => {}
        }
    }

    for (nid, (next_tags, next_body, deleted)) in &staged {
        let prev = prev_map.get(nid).and_then(Option::as_ref);
        let prev_is_inbox = prev.is_some_and(|n| is_inbox_domain_tags(&n.tags));
        if *deleted {
            if let Some(prev) = prev.filter(|p| {
                !is_store && prev_is_inbox && non_null(&p.body, DECISION_PACKET_FIELD).is_some()
            }) {
                if is_untrusted_ctx(ctx) {
                    return Err(CommitError::PermissionDenied(format!(
                        "{PERMISSION_DENIED_PREFIX}untrusted_data provenance cannot delete decision '{nid}'"
                    )));
                }
                if is_human_principal(caller) {
                    let auth = resolve_inbox_human_authority(ctx, tenancy, state).await?;
                    check_decision_human_target_state(prev, caller, auth, None, state).await?;
                } else {
                    let prev_pending = parse_decision_status_body(&prev.body)
                        .ok()
                        .flatten()
                        .is_some_and(|s| matches!(s, DecisionStatus::Open | DecisionStatus::Clarifying));
                    if !prev_pending || !is_requester_owner(caller, &prev.owner) {
                        return Err(CommitError::PermissionDenied(format!(
                            "{PERMISSION_DENIED_PREFIX}caller '{caller}' cannot delete decision '{nid}'"
                        )));
                    }
                }
            }
            continue;
        }
        let next_is_inbox = is_inbox_domain_tags(next_tags);
        if !prev_is_inbox && !next_is_inbox {
            continue;
        }
        let Some(prev) = prev else {
            if let Some((packet, st, _)) = decode_staged_packet(next_tags, next_body)? {
                validate_new_decision_state(ctx, is_store, &packet, st, next_body)?;
                if let Some(tid) =
                    parse_discussion_thread_id(next_body).map_err(CommitError::Validation)?
                {
                    let expected = derive_decision_discussion_thread_id(nid);
                    if tid != expected {
                        return Err(CommitError::Validation(format!(
                            "decision '{nid}' {DECISION_DISCUSSION_THREAD_FIELD} must be '{expected}', got '{tid}'"
                        )));
                    }
                }
            } else if let Some(tid) =
                parse_discussion_thread_id(next_body).map_err(CommitError::Validation)?
            {
                if !is_store {
                    return Err(CommitError::Validation(format!(
                        "new inbox item '{nid}' cannot pre-fill '{DECISION_DISCUSSION_THREAD_FIELD}'"
                    )));
                }
                let expected = derive_decision_discussion_thread_id(nid);
                if tid != expected {
                    return Err(CommitError::Validation(format!(
                        "decision '{nid}' {DECISION_DISCUSSION_THREAD_FIELD} must be '{expected}', got '{tid}'"
                    )));
                }
            }
            continue;
        };
        let prev_has_packet = non_null(&prev.body, DECISION_PACKET_FIELD).is_some();
        if prev_has_packet && prev_is_inbox && !next_is_inbox {
            return Err(CommitError::Validation(format!(
                "cannot strip 'inbox' tag or add task/goal/knowledge tag on canonical decision '{nid}'"
            )));
        }
        let next_decoded = decode_staged_packet(next_tags, next_body)?;
        match (prev_has_packet, next_decoded) {
            (false, None) => {
                validate_legacy_discussion_thread_update(
                    ctx, tenancy, state, ops, prev, next_body, is_store,
                )
                .await?;
                continue;
            }
            (false, Some(_)) => {
                return Err(CommitError::Validation(format!(
                    "cannot attach decision_packet to existing legacy inbox item '{nid}'"
                )));
            }
            (true, None) => {
                return Err(CommitError::Validation(format!(
                    "cannot strip decision_packet from canonical decision '{nid}'"
                )));
            }
            (true, Some((next_packet, next_st, next_inbox_st))) => {
                let (prev_packet, prev_st, prev_inbox_st) =
                    decode_staged_packet(&prev.tags, &prev.body)?.ok_or_else(|| {
                        CommitError::Validation(format!(
                            "canonical decision '{nid}' missing prior decision_packet"
                        ))
                    })?;
                validate_decision_update(DecisionUpdateCheck {
                    ctx,
                    tenancy,
                    state,
                    prev,
                    prev_packet: &prev_packet,
                    prev_st,
                    prev_inbox_st,
                    next_packet: &next_packet,
                    next_st,
                    next_inbox_st,
                    next_body,
                    ops,
                    is_store,
                })
                .await?;
            }
        }
    }
    validate_decision_awaits_edges(ctx, tenancy, &awaits_srcs, state, &mut prev_map).await
}

fn validate_new_decision_state(
    ctx: &CommitValidateContext,
    is_store: bool,
    packet: &DecisionPacket,
    status: DecisionStatus,
    body: &Value,
) -> Result<(), CommitError> {
    packet.validate_prose_hygiene().map_err(CommitError::Validation)?;
    validate_decision_snooze_until(packet.snoozed_until_ms, ctx.server_now_ms)
        .map_err(CommitError::Validation)?;
    let top_snooze = parse_top_level_snooze(body).map_err(CommitError::Validation)?;
    validate_decision_snooze_until(top_snooze, ctx.server_now_ms)
        .map_err(CommitError::Validation)?;
    let _ = decision_policy_grant(body).map_err(CommitError::Validation)?;
    let _ = parse_clarifications(body.get(DECISION_CLARIFICATIONS_FIELD))
        .map_err(CommitError::Validation)?;
    let _ = parse_discussion_thread_id(body).map_err(CommitError::Validation)?;
    if status == DecisionStatus::Open {
        for field in ANSWER_IMMUTABLE_FIELDS {
            if non_null(body, field).is_some() {
                return Err(CommitError::Validation(format!(
                    "new 'open' canonical decision cannot pre-fill '{field}'"
                )));
            }
        }
        if non_null(body, DECISION_DISCUSSION_THREAD_FIELD).is_some() {
            return Err(CommitError::Validation(format!(
                "new 'open' canonical decision cannot pre-fill '{DECISION_DISCUSSION_THREAD_FIELD}'"
            )));
        }
        return Ok(());
    }
    if is_store {
        if matches!(status, DecisionStatus::Answered | DecisionStatus::Resolved) {
            validate_answered_fields(packet, body, None)?;
        }
        return Ok(());
    }
    if !is_human_principal(ctx.caller.principal.trim()) || is_untrusted_ctx(ctx) {
        return Err(CommitError::PermissionDenied(format!(
            "{PERMISSION_DENIED_PREFIX}new canonical decision must start in 'open', got '{}'",
            status.as_str()
        )));
    }
    Err(CommitError::Validation(format!(
        "new canonical decision must start in 'open', got '{}'",
        status.as_str()
    )))
}

async fn validate_new_discussion_thread_id(
    nid: &str,
    tid: &str,
    state: &Option<StateFn>,
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    let expected = derive_decision_discussion_thread_id(nid);
    if tid != expected {
        return Err(CommitError::Validation(format!(
            "decision '{nid}' {DECISION_DISCUSSION_THREAD_FIELD} must be '{expected}', got '{tid}'"
        )));
    }
    if state.is_some() && read_state_node(state, tid).await?.is_some() {
        return Err(CommitError::PreconditionFailed(format!(
            "discussion thread node '{tid}' already exists for decision '{nid}'"
        )));
    }
    let mut staged_msg = false;
    for op in ops {
        match op {
            CommitOp::PutNode { id: Some(id), tags, .. } if id.trim() == tid => {
                staged_msg = tags.iter().any(|t| norm_tag(t) == "message");
            }
            CommitOp::DeleteNode { id, .. } if id.trim() == tid => {
                staged_msg = false;
            }
            _ => {}
        }
    }
    if !staged_msg {
        return Err(CommitError::Validation(format!(
            "starting a discussion on decision '{nid}' must co-commit message node '{tid}'"
        )));
    }
    Ok(())
}

async fn validate_legacy_discussion_thread_update(
    ctx: &CommitValidateContext,
    tenancy: Option<&TenancyMode>,
    state: &Option<StateFn>,
    ops: &[CommitOp],
    prev: &Node,
    next_body: &Value,
    is_store: bool,
) -> Result<(), CommitError> {
    let nid = &prev.id;
    let prev_disc = parse_discussion_thread_id(&prev.body).map_err(CommitError::Validation)?;
    let next_disc = parse_discussion_thread_id(next_body).map_err(CommitError::Validation)?;
    if prev_disc == next_disc {
        return Ok(());
    }
    if !is_store && is_untrusted_ctx(ctx) {
        return Err(CommitError::PermissionDenied(format!(
            "{PERMISSION_DENIED_PREFIX}untrusted_data provenance cannot mutate decision '{nid}'"
        )));
    }
    if prev_disc.is_some() {
        return Err(CommitError::Validation(format!(
            "cannot alter or clear immutable {DECISION_DISCUSSION_THREAD_FIELD} on decision '{nid}'"
        )));
    }
    let Some(tid) = next_disc.as_deref() else {
        return Ok(());
    };
    let prev_inbox = InboxNode::from_node_compat(prev).map_err(CommitError::Validation)?;
    if prev_inbox.inbox_kind != InboxItemKind::DecisionRequest
        || is_computer_approval_inbox_body(&prev.body)
        || is_cos_draft_linked_body(&prev.body)
        || has_quorum_or_command_policy(&prev.body).map_err(CommitError::Validation)?
    {
        return Err(CommitError::Validation(format!(
            "inbox item '{nid}' cannot link '{DECISION_DISCUSSION_THREAD_FIELD}'"
        )));
    }
    if !prev_inbox.status.is_pending() {
        return Err(CommitError::Validation(format!(
            "decision '{nid}' is already '{}' and cannot start a discussion",
            prev_inbox.status.as_str()
        )));
    }
    if !is_store {
        let caller = ctx.caller.principal.trim();
        let auth = resolve_inbox_human_authority(ctx, tenancy, state).await?;
        let ot = next_body.get("overridden_target").and_then(Value::as_str);
        check_decision_human_target_state(prev, caller, auth, ot, state).await?;
    }
    validate_new_discussion_thread_id(nid, tid, state, ops).await
}

struct DecisionUpdateCheck<'a> {
    ctx: &'a CommitValidateContext,
    tenancy: Option<&'a TenancyMode>,
    state: &'a Option<StateFn>,
    prev: &'a Node,
    prev_packet: &'a DecisionPacket,
    prev_st: DecisionStatus,
    prev_inbox_st: InboxItemStatus,
    next_packet: &'a DecisionPacket,
    next_st: DecisionStatus,
    next_inbox_st: InboxItemStatus,
    next_body: &'a Value,
    ops: &'a [CommitOp],
    is_store: bool,
}

async fn validate_decision_update(chk: DecisionUpdateCheck<'_>) -> Result<(), CommitError> {
    let nid = &chk.prev.id;
    if !chk.prev_packet.prompt_eq(chk.next_packet) {
        return Err(CommitError::Validation(format!(
            "cannot alter immutable decision_packet prompt/options on '{nid}'"
        )));
    }
    for field in DECISION_TARGET_FIELDS {
        if non_null(&chk.prev.body, field) != non_null(chk.next_body, field) {
            return Err(CommitError::Validation(format!(
                "cannot alter immutable target field '{field}' on canonical decision '{nid}'"
            )));
        }
    }
    if chk.prev.body.pointer("/metadata/policy_grant").filter(|v| !v.is_null())
        != chk.next_body.pointer("/metadata/policy_grant").filter(|v| !v.is_null())
    {
        return Err(CommitError::Validation(format!(
            "cannot alter immutable metadata.policy_grant on canonical decision '{nid}'"
        )));
    }
    let prev_top_snooze = non_null(&chk.prev.body, "snoozed_until_ms");
    let next_top_snooze_raw = non_null(chk.next_body, "snoozed_until_ms");
    let packet_snooze_changed =
        chk.prev_packet.snoozed_until_ms != chk.next_packet.snoozed_until_ms;
    let top_snooze_changed = prev_top_snooze != next_top_snooze_raw;
    let snooze_changed = packet_snooze_changed || top_snooze_changed;
    if packet_snooze_changed {
        validate_decision_snooze_until(chk.next_packet.snoozed_until_ms, chk.ctx.server_now_ms)
            .map_err(CommitError::Validation)?;
    }
    if top_snooze_changed {
        let next_top = parse_top_level_snooze(chk.next_body).map_err(CommitError::Validation)?;
        validate_decision_snooze_until(next_top, chk.ctx.server_now_ms)
            .map_err(CommitError::Validation)?;
    }
    let prev_qa = parse_clarifications(chk.prev.body.get(DECISION_CLARIFICATIONS_FIELD))
        .map_err(CommitError::Validation)?;
    let next_qa = parse_clarifications(chk.next_body.get(DECISION_CLARIFICATIONS_FIELD))
        .map_err(CommitError::Validation)?;
    let qa_changed = prev_qa != next_qa;
    let prev_disc = parse_discussion_thread_id(&chk.prev.body).map_err(CommitError::Validation)?;
    let next_disc = parse_discussion_thread_id(chk.next_body).map_err(CommitError::Validation)?;
    let disc_changed = prev_disc != next_disc;
    let answer_changed = ANSWER_IMMUTABLE_FIELDS
        .iter()
        .any(|k| non_null(&chk.prev.body, k) != non_null(chk.next_body, k));
    let status_changed = chk.prev_st != chk.next_st;
    let inbox_status_changed = chk.prev_inbox_st != chk.next_inbox_st;

    if !status_changed
        && !inbox_status_changed
        && !qa_changed
        && !disc_changed
        && !answer_changed
        && !snooze_changed
    {
        return Ok(());
    }
    if !chk.is_store && is_untrusted_ctx(chk.ctx) {
        return Err(CommitError::PermissionDenied(format!(
            "{PERMISSION_DENIED_PREFIX}untrusted_data provenance cannot mutate decision '{nid}'"
        )));
    }
    if prev_disc.is_some() && disc_changed {
        return Err(CommitError::Validation(format!(
            "cannot alter or clear immutable {DECISION_DISCUSSION_THREAD_FIELD} on decision '{nid}'"
        )));
    }
    let is_start_discussion = prev_disc.is_none() && next_disc.is_some();
    if is_start_discussion {
        if !chk.prev_st.is_open_or_clarifying() || chk.next_st != DecisionStatus::Clarifying {
            return Err(CommitError::Validation(format!(
                "starting a discussion on decision '{nid}' requires open/clarifying -> clarifying"
            )));
        }
        if is_cos_draft_linked_body(&chk.prev.body) {
            return Err(CommitError::Validation(format!(
                "decision '{nid}' targets a cos.draft and must route through cos.control"
            )));
        }
    }
    if status_changed && !chk.prev_st.can_transition_to(chk.next_st) {
        return Err(CommitError::Validation(transition_err(nid, chk.prev_st, chk.next_st)));
    }
    let is_ask = chk.next_st == DecisionStatus::Clarifying
        && (chk.prev_st == DecisionStatus::Open
            || (chk.prev_st == DecisionStatus::Clarifying && qa_changed));
    let is_reopen =
        chk.prev_st == DecisionStatus::Clarifying && chk.next_st == DecisionStatus::Open;
    let is_decide = status_changed && chk.next_st == DecisionStatus::Answered;
    let caller = chk.ctx.caller.principal.trim();

    if !chk.is_store
        && (snooze_changed || is_ask || is_start_discussion || is_human_principal(caller))
    {
        let auth = resolve_inbox_human_authority(chk.ctx, chk.tenancy, chk.state).await?;
        let ot = chk.next_body.get("overridden_target").and_then(Value::as_str);
        check_decision_human_target_state(chk.prev, caller, auth, ot, chk.state).await?;
    }

    if let Some(tid) = next_disc.as_deref().filter(|_| is_start_discussion) {
        validate_new_discussion_thread_id(nid, tid, chk.state, chk.ops).await?;
    }

    if is_ask {
        validate_clarifications_monotonic(&prev_qa, &next_qa, true, false)?;
        if (qa_changed || !is_start_discussion) && next_qa.len() <= prev_qa.len() {
            return Err(CommitError::Validation(format!(
                "transitioning decision '{nid}' to 'clarifying' requires appending a question or starting a discussion thread"
            )));
        }
    } else if is_reopen {
        let answered_any = validate_clarifications_monotonic(&prev_qa, &next_qa, false, true)?;
        if !answered_any {
            return Err(CommitError::Validation(format!(
                "reopening decision '{nid}' from 'clarifying' requires answering a question"
            )));
        }
    } else if qa_changed {
        validate_clarifications_monotonic(&prev_qa, &next_qa, false, false)?;
    }

    if !chk.is_store && !is_human_principal(caller) {
        let closing = status_changed
            && matches!(chk.next_st, DecisionStatus::Cancelled | DecisionStatus::Superseded);
        if closing && !is_requester_owner(caller, &chk.prev.owner) {
            return Err(CommitError::PermissionDenied(format!(
                "{PERMISSION_DENIED_PREFIX}caller '{caller}' cannot close decision '{nid}' owned by '{}'",
                chk.prev.owner
            )));
        }
        if !chk.prev_inbox_st.is_pending() && inbox_status_changed {
            return Err(CommitError::PermissionDenied(format!(
                "{PERMISSION_DENIED_PREFIX}caller '{caller}' cannot change inbox status of non-pending decision '{nid}'"
            )));
        }
    }

    if is_decide {
        if !chk.is_store && !is_human_principal(caller) {
            return Err(CommitError::PermissionDenied(format!(
                "{PERMISSION_DENIED_PREFIX}only human callers may answer decision '{nid}'"
            )));
        }
        let expected_caller = (!chk.is_store).then_some(caller);
        validate_answered_fields(chk.next_packet, chk.next_body, expected_caller)?;
    } else if answer_changed {
        return Err(CommitError::Validation(format!(
            "cannot alter answer fields on decision '{nid}' outside open/clarifying -> answered"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::Store;
    use crate::inbox::InboxResponseValidator;
    use std::sync::Arc;

    fn sample_packet() -> DecisionPacket {
        DecisionPacket {
            headline: "Allow startup-order fix in protected wiring file?".into(),
            context: "Diagnostics caught a startup race where the worker listener starts late."
                .into(),
            if_ignored: Some("Task stays paused and remote tests keep flaking ~2/10.".into()),
            evidence: vec![DecisionEvidence {
                label: "Remote test log".into(),
                kind: DecisionEvidenceKind::Log,
                url: Some("https://example.com/runs/42".into()),
                snippet: Some("2/10 runs skipped early worker spawn".into()),
            }],
            technical_details: Some("Move listener registration before online marker.".into()),
            options: vec![
                DecisionOption {
                    id: "a".into(),
                    label: "Fix startup order + raise 5s timeout to 30s".into(),
                    summary: Some("Fixes both flakes.".into()),
                    tradeoff: None,
                    what_happens_next: Some("Resumes task for review.".into()),
                    door: DecisionDoor::TwoWay,
                },
                DecisionOption {
                    id: "b".into(),
                    label: "Fix startup order only (keep 5s timeout)".into(),
                    summary: Some("Minimal scoped fix.".into()),
                    tradeoff: Some("Timeout test may still flake under load.".into()),
                    what_happens_next: Some("Resumes task with startup-order edit only.".into()),
                    door: DecisionDoor::TwoWay,
                },
                DecisionOption {
                    id: "c".into(),
                    label: "Stay test-only (land diagnostics only)".into(),
                    summary: None,
                    tradeoff: Some("Leaves both flakes open.".into()),
                    what_happens_next: None,
                    door: DecisionDoor::OneWay,
                },
            ],
            recommended_option_id: Some("b".into()),
            recommendation_rationale: Some("Option B keeps the change minimal.".into()),
            snoozed_until_ms: None,
        }
    }

    fn validated_store() -> Store {
        let store = impromptu_store::in_memory_store();
        store.register_graph_schemas(crate::inbox::register_inbox_graph_schemas).unwrap();
        store.register_commit_validator(Arc::new(InboxResponseValidator::default())).unwrap();
        store
    }

    #[test]
    fn packet_validation_enforces_fk_uniqueness_and_urls() {
        let ok = sample_packet();
        assert!(ok.validate().is_ok());
        assert_eq!(ok.recommended_option().unwrap().id, "b");

        let mut bad_fk = sample_packet();
        bad_fk.recommended_option_id = Some("Option B: prose".into());
        assert!(bad_fk.validate().unwrap_err().contains("recommended_option_id"));

        let mut empty_fk = sample_packet();
        empty_fk.recommended_option_id = Some("   ".into());
        assert!(empty_fk.normalized().is_err());

        let mut dup = sample_packet();
        dup.options[1].id = "a".into();
        dup.recommended_option_id = Some("a".into());
        assert!(dup.validate().unwrap_err().contains("duplicate"));

        for bad in [
            "javascript:alert(1)",
            "data:text/html,hi",
            "vbscript:msgbox(1)",
            "file:///etc/passwd",
            "blob:https://example.com/1",
            "//evil.example/x",
            "/\\evil.example/x",
            "/\t\\evil.example/x",
        ] {
            let mut bad_url = sample_packet();
            bad_url.evidence[0].url = Some(bad.into());
            assert!(
                bad_url.validate().unwrap_err().contains("disallowed scheme"),
                "expected disallowed scheme for {bad}"
            );
        }
        let mut ctrl_url = sample_packet();
        ctrl_url.evidence[0].url = Some("\u{0000}".into());
        assert!(ctrl_url.validate().unwrap_err().contains("must not be empty"));
        for ok in [
            "https://example.com/r",
            "http://example.com/r",
            "aux://kn-000001",
            "/diff/1",
            "?tab=logs",
            "#L42",
        ] {
            let mut ok_url = sample_packet();
            ok_url.evidence[0].url = Some(ok.into());
            assert!(ok_url.validate().is_ok(), "expected allowed url for {ok}");
        }

        let mut bad_snooze = sample_packet();
        bad_snooze.snoozed_until_ms = Some(0);
        assert!(bad_snooze.validate().unwrap_err().contains("snoozed_until_ms"));
    }

    #[test]
    fn full_lifecycle_and_commit_validator_guards() {
        let store = validated_store();
        let lead = Caller::agent("lead").unwrap();
        let other_agent = Caller::agent("worker1").unwrap();
        let owner = Caller::human("owner").unwrap();

        // Invalid FK rejected on create_decision_node AND raw PutNode.
        let mut bad = sample_packet();
        bad.recommended_option_id = Some("missing".into());
        assert!(create_decision_node(
            &store,
            DecisionCreateReq {
                decision_kind: DecisionPromptKind::Choice,
                packet: bad.clone(),
                requested_by: "agent:lead".into(),
                target_handles: vec![],
                subject: None,
                thread_id: None,
                metadata: None,
            },
        )
        .is_err());
        let raw_err = store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some("inbox_decision_bad".into()),
                    tags: vec![
                        "inbox".into(),
                        "status:pending".into(),
                        "attention:decision".into(),
                        DECISION_NODE_TAG.into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "pending",
                        "attention_reason": "decision",
                        "decision_status": "open",
                        "decision_packet": bad,
                    }),
                }],
            )
            .unwrap_err();
        assert!(raw_err.to_string().contains("recommended_option_id"), "{raw_err}");

        // Create canonical decision with a preserved non-managed tag (e.g. channel/wait-target).
        let (id, _) = create_decision_node(
            &store,
            DecisionCreateReq {
                decision_kind: DecisionPromptKind::Choice,
                packet: sample_packet(),
                requested_by: "agent:lead".into(),
                target_handles: vec!["human:owner".into()],
                subject: None,
                thread_id: Some("msg-root".into()),
                metadata: None,
            },
        )
        .unwrap();
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::AddTags {
                    id: id.clone(),
                    tags: vec!["channel:main".into(), "external:keep".into()],
                    actor: "agent:lead".into(),
                }],
            )
            .unwrap();

        // Agent cannot ask_question or decide.
        assert!(ask_decision_question(
            &store,
            &lead,
            &id,
            "What is wiring?",
            None,
            Default::default()
        )
        .is_err());
        assert!(decide_decision_node(
            &store,
            &lead,
            &id,
            DecisionChoice::Option { option_id: "b".into(), note: None },
            Default::default()
        )
        .is_err());

        // Non-owner agent cannot cancel pending decision.
        assert!(apply_decision_mutation(
            &store,
            &other_agent,
            &id,
            DecisionMutation::Cancel { reason: Some("nope".into()) },
            Default::default(),
        )
        .is_err());

        // Raw prompt tampering fails closed.
        let mut tampered = sample_packet();
        tampered.recommended_option_id = Some("a".into());
        assert!(store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PatchNode {
                    id: id.clone(),
                    patch: json!({ "decision_packet": tampered }),
                    actor: "agent:lead".into(),
                }],
            )
            .is_err());

        // Open -> Clarifying preserves options and waiting:human:owner, and is idempotent on msg_id.
        let n1 = ask_decision_question(
            &store,
            &owner,
            &id,
            "What is wiring?",
            Some("msg-q1"),
            Default::default(),
        )
        .unwrap();
        assert!(n1.has_tag("status:pending"));
        assert!(n1.has_tag("attention:decision"));
        assert!(n1.has_tag(DECISION_NODE_TAG));
        assert!(n1.has_tag("channel:main") && n1.has_tag("external:keep"));
        let d1 = Decision::from_node(&n1).unwrap();
        assert_eq!(d1.status, DecisionStatus::Clarifying);
        assert_eq!(d1.packet.options.len(), 3);
        assert_eq!(d1.clarifications.len(), 1);

        let n1_dup = ask_decision_question(
            &store,
            &owner,
            &id,
            "What is wiring?",
            Some("msg-q1"),
            Default::default(),
        )
        .unwrap();
        assert_eq!(n1_dup.version, n1.version);

        // Clarifying -> Clarifying follow-up appends second question.
        let n1b = ask_decision_question(
            &store,
            &owner,
            &id,
            "Is it reversible?",
            Some("msg-q2"),
            Default::default(),
        )
        .unwrap();
        assert_eq!(Decision::from_node(&n1b).unwrap().clarifications.len(), 2);

        // Clarifying -> Open by agent attaches answer inline.
        let n2 = answer_decision_question(
            &store,
            &lead,
            &id,
            "Wiring is startup setup code, and yes it is reversible.",
            Some("msg-a1"),
            Default::default(),
        )
        .unwrap();
        assert!(n2.has_tag(DECISION_NODE_TAG));
        assert!(n2.has_tag("status:pending"));
        assert!(n2.has_tag("channel:main") && n2.has_tag("external:keep"));
        let d2 = Decision::from_node(&n2).unwrap();
        assert_eq!(d2.status, DecisionStatus::Open);
        assert_eq!(
            d2.clarifications[1].answer.as_deref(),
            Some("Wiring is startup setup code, and yes it is reversible.")
        );

        // Unknown option_id fails closed.
        assert!(decide_decision_node(
            &store,
            &owner,
            &id,
            DecisionChoice::Option { option_id: "z".into(), note: None },
            Default::default(),
        )
        .is_err());

        // Open -> Answered with option_id + nuance note.
        let n3 = decide_decision_node(
            &store,
            &owner,
            &id,
            DecisionChoice::Option {
                option_id: "b".into(),
                note: Some("Please add a unit test too.".into()),
            },
            Default::default(),
        )
        .unwrap();
        assert!(n3.has_tag("status:responded"));
        assert!(n3.has_tag(DECISION_NODE_TAG));
        assert!(!n3.has_tag("attention:decision"));
        let d3 = Decision::from_node(&n3).unwrap();
        assert_eq!(d3.status, DecisionStatus::Answered);
        assert_eq!(d3.chosen_option_id.as_deref(), Some("b"));
        assert_eq!(d3.answer_text.as_deref(), Some("Please add a unit test too."));
        assert_eq!(d3.answered_by.as_deref(), Some("human:owner"));
        assert!(d3.answered_at_ms.is_some_and(|ts| ts > 0));

        // Agent cannot tamper with chosen_option_id after Answered.
        assert!(store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PatchNode {
                    id: id.clone(),
                    patch: json!({ "chosen_option_id": "a" }),
                    actor: "agent:lead".into(),
                }],
            )
            .is_err());

        // Answered -> Resolved by agent succeeds and preserves answer fields.
        let n4 = resolve_decision_node(
            &store,
            &lead,
            &id,
            Some("Applied and resumed task."),
            Default::default(),
        )
        .unwrap();
        assert!(n4.has_tag(DECISION_NODE_TAG));
        assert!(n4.has_tag("status:responded"));
        let d4 = Decision::from_node(&n4).unwrap();
        assert_eq!(d4.status, DecisionStatus::Resolved);
        assert_eq!(d4.chosen_option_id.as_deref(), Some("b"));
        assert_eq!(d4.resolved_by.as_deref(), Some("agent:lead"));

        // Terminal Resolved cannot transition further.
        assert!(apply_decision_mutation(
            &store,
            &owner,
            &id,
            DecisionMutation::Cancel { reason: None },
            Default::default(),
        )
        .is_err());
    }

    #[test]
    fn other_direction_supersede_cancel_and_legacy_compat() {
        let store = validated_store();
        let lead = Caller::agent("lead").unwrap();
        let owner = Caller::human("owner").unwrap();

        // Freeform other_direction from Clarifying -> Answered -> Superseded.
        let (id, _) = create_decision_node(
            &store,
            DecisionCreateReq {
                decision_kind: DecisionPromptKind::Choice,
                packet: sample_packet(),
                requested_by: "agent:lead".into(),
                target_handles: vec![],
                subject: None,
                thread_id: None,
                metadata: None,
            },
        )
        .unwrap();
        ask_decision_question(&store, &owner, &id, "Any other path?", None, Default::default())
            .unwrap();
        let ans = decide_decision_node(
            &store,
            &owner,
            &id,
            DecisionChoice::OtherDirection { text: "Defer until next milestone.".into() },
            Default::default(),
        )
        .unwrap();
        let da = Decision::from_node(&ans).unwrap();
        assert_eq!(da.status, DecisionStatus::Answered);
        assert_eq!(da.chosen_option_id, None);
        assert_eq!(da.answer_text.as_deref(), Some("Defer until next milestone."));

        let sup = apply_decision_mutation(
            &store,
            &lead,
            &id,
            DecisionMutation::Supersede {
                reason: Some("Replaced by narrower plan".into()),
                replacement_id: Some("inbox_decision_99".into()),
            },
            Default::default(),
        )
        .unwrap();
        assert_eq!(Decision::from_node(&sup).unwrap().status, DecisionStatus::Superseded);

        // Open -> Cancelled by requester agent.
        let (id2, _) = create_decision_node(
            &store,
            DecisionCreateReq {
                decision_kind: DecisionPromptKind::Question,
                packet: sample_packet(),
                requested_by: "agent:lead".into(),
                target_handles: vec![],
                subject: None,
                thread_id: None,
                metadata: None,
            },
        )
        .unwrap();
        // Open -> Clarifying (human) -> Cancelled by requester agent (proves attention:decision
        // keeps its original agent source and remains removable under ProtectedWrites).
        ask_decision_question(&store, &owner, &id2, "Still needed?", None, Default::default())
            .unwrap();
        let can = apply_decision_mutation(
            &store,
            &lead,
            &id2,
            DecisionMutation::Cancel { reason: Some("No longer needed".into()) },
            Default::default(),
        )
        .unwrap();
        assert!(can.has_tag("status:cancelled"));
        assert!(can.has_tag(DECISION_NODE_TAG));
        assert_eq!(Decision::from_node(&can).unwrap().status, DecisionStatus::Cancelled);

        // Legacy decision_request row decodes cleanly without guessing options[0], and cannot
        // have decision_packet injected onto it.
        let (legacy_id, _) = crate::inbox::create_decision_inbox_node(
            &store,
            crate::inbox::DecisionInboxReq {
                decision_kind: DecisionPromptKind::Choice,
                question: "Pick rollout?".into(),
                title: Some("Rollout".into()),
                context: Some("Two paths".into()),
                options: vec!["Option A".into(), "Option B".into()],
                requested_by: "agent:lead".into(),
                target_handles: vec![],
                subject: None,
                metadata: None,
            },
        )
        .unwrap();
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PatchNode {
                    id: legacy_id.clone(),
                    patch: json!({ "recommendation": "Option B because it is safer" }),
                    actor: "agent:lead".into(),
                }],
            )
            .unwrap();
        let legacy_node = store.node_get(&legacy_id).unwrap().unwrap();
        assert!(!is_canonical_decision_node(&legacy_node));
        let compat = Decision::from_inbox_node_compat(&legacy_node).unwrap();
        assert_eq!(compat.status, DecisionStatus::Open);
        assert_eq!(compat.packet.options.len(), 2);
        assert_eq!(compat.packet.recommended_option_id, None);
        assert_eq!(
            compat.packet.recommendation_rationale.as_deref(),
            Some("Option B because it is safer")
        );
        assert!(store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PatchNode {
                    id: legacy_id,
                    patch: json!({
                        "decision_packet": sample_packet(),
                        "decision_status": "open",
                    }),
                    actor: "agent:lead".into(),
                }],
            )
            .is_err());

        // P1.2 & P2.7(b): raw-committed canonical decisions carrying quorum/command policy,
        // malformed required_approvals, or pre-filled answer fields on `open` are rejected.
        for (idx, extra) in [
            json!({ "command_id": "cmd-1" }),
            json!({ "approval_policy": { "required_approvals": 2 } }),
            json!({ "proposed_by": "human:owner" }),
            json!({ "candidate_approvers": ["human:bob"] }),
            json!({ "required_approvals": "2" }),
            json!({ "chosen_option_id": "b" }),
            json!({ "answered_by": "human:owner" }),
        ]
        .into_iter()
        .enumerate()
        {
            let mut body = json!({
                "inbox_kind": "decision_request",
                "status": "pending",
                "attention_reason": "decision",
                "decision_status": "open",
                "decision_packet": sample_packet(),
            });
            for (k, v) in extra.as_object().unwrap() {
                body.as_object_mut().unwrap().insert(k.clone(), v.clone());
            }
            let res = store.commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some(format!("inbox_decision_guard_{idx}")),
                    tags: vec![
                        "inbox".into(),
                        "status:pending".into(),
                        "attention:decision".into(),
                        DECISION_NODE_TAG.into(),
                    ],
                    owner: "agent:lead".into(),
                    body,
                }],
            );
            assert!(res.is_err(), "expected rejection for extra={extra}");
        }

        // P2.3: Q1 -> A1(m1) -> Q2 -> replay A1(m1) is a no-op and keeps Q2 unanswered.
        let (id3, _) = create_decision_node(
            &store,
            DecisionCreateReq {
                decision_kind: DecisionPromptKind::Choice,
                packet: sample_packet(),
                requested_by: "agent:lead".into(),
                target_handles: vec![],
                subject: None,
                thread_id: None,
                metadata: None,
            },
        )
        .unwrap();
        // P2.7(d): direct legacy resolver refuses canonical decision nodes.
        assert!(crate::inbox::resolve_decision_inbox_node(&store, &owner, &id3, Some("b"), false,)
            .unwrap_err()
            .contains("apply_decision_mutation"));

        let q1 = ask_decision_question(&store, &owner, &id3, "Q1?", Some("q1"), Default::default())
            .unwrap();
        // P2.7(a): cannot mutate answer metadata while answer stays None.
        let mut bad_qa = q1.body["clarifications"].clone();
        bad_qa[0]["answered_by"] = json!("agent:spoof");
        assert!(store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PatchNode {
                    id: id3.clone(),
                    patch: json!({ "clarifications": bad_qa }),
                    actor: "human:owner".into(),
                }],
            )
            .is_err());
        answer_decision_question(&store, &lead, &id3, "A1", Some("m1"), Default::default())
            .unwrap();
        let q2 = ask_decision_question(&store, &owner, &id3, "Q2?", Some("q2"), Default::default())
            .unwrap();
        let replay =
            answer_decision_question(&store, &lead, &id3, "A1", Some("m1"), Default::default())
                .unwrap();
        assert_eq!(replay.version, q2.version);
        let d_replay = Decision::from_node(&replay).unwrap();
        assert_eq!(d_replay.status, DecisionStatus::Clarifying);
        assert!(d_replay.clarifications[1].answer.is_none());

        // P2.7(c): human caller cannot spoof answered_by as another principal.
        let mut spoof_body = replay.body.clone();
        let sobj = spoof_body.as_object_mut().unwrap();
        sobj.insert("status".into(), json!("responded"));
        sobj.insert("decision_status".into(), json!("answered"));
        sobj.insert("chosen_option_id".into(), json!("b"));
        sobj.insert("answered_at_ms".into(), json!(store.now_ms()));
        sobj.insert("answered_by".into(), json!("human:bob"));
        sobj.insert("answer".into(), json!("Option B"));
        sobj.insert("resolved_by".into(), json!("human:owner"));
        sobj.insert("resolved_at".into(), json!(store.now_ms()));
        let spoof_err = store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id3),
                    tags: vec!["inbox".into(), "status:responded".into(), DECISION_NODE_TAG.into()],
                    owner: replay.owner,
                    body: spoof_body,
                }],
            )
            .unwrap_err();
        assert!(spoof_err.to_string().contains("answered_by"), "{spoof_err}");
    }

    #[test]
    fn packet_rejects_raw_machine_ids_in_headline_and_context_without_stranding_legacy() {
        let bad_tokens = [
            "msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641",
            "MSG-01A2AD8D-0624-7E9D-9D59-30522F3BA641",
            "msg-01a2ad8d06247e9d9d5930522f3ba641",
            "msg-1798423519450-000001-deadbeef",
            "node-1798423519450-25",
            "node-1798423519450",
            "node-1798423519",
        ];
        for tok in bad_tokens {
            let mut bad_h = sample_packet();
            bad_h.headline = format!("Approve change from `{tok}`?");
            let err_h = bad_h.validate().expect_err(tok);
            assert!(err_h.contains("headline") && err_h.contains(tok), "{err_h}");

            let mut bad_c = sample_packet();
            bad_c.context = format!("Waiting on (node:{tok}) before proceeding.");
            let err_c = bad_c.validate().expect_err(tok);
            assert!(err_c.contains("context") && err_c.contains(tok), "{err_c}");
        }

        // Allowed in evidence[] and technical_details, and normal short prose tokens pass.
        let mut ok = sample_packet();
        ok.headline = "Keep msg-dec-root and node-1 routing for task-42?".into();
        ok.context = "Affects msg-1, node-2026, and node-js runtime only.".into();
        ok.evidence[0].snippet = Some("See msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641".into());
        ok.technical_details = Some("Origin node-1798423519450-25".into());
        assert!(ok.validate().is_ok());

        // Commit-time validator rejects new raw PutNode (both explicit and auto-generated id).
        let store = validated_store();
        let lead = Caller::new("agent:lead");
        let mut bad = sample_packet();
        bad.headline = "Decide on msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641?".into();
        for id in [Some("inbox_decision_bad_mid".to_string()), None] {
            let err = store
                .commit_as(
                    &lead,
                    &[],
                    &[CommitOp::PutNode {
                        id,
                        tags: vec![
                            "inbox".into(),
                            "status:pending".into(),
                            "attention:decision".into(),
                            DECISION_NODE_TAG.into(),
                        ],
                        owner: "agent:lead".into(),
                        body: json!({
                            "inbox_kind": "decision_request",
                            "status": "pending",
                            "attention_reason": "decision",
                            "decision_kind": "choice",
                            "prompt": bad.headline,
                            "decision_packet": bad,
                            "decision_status": "open",
                        }),
                    }],
                )
                .unwrap_err();
            assert!(err.to_string().contains("raw machine ID"), "{err}");
        }

        // Pre-existing canonical row seeded before validator registration remains readable and
        // answerable when prompt fields are unchanged.
        let legacy_store = impromptu_store::in_memory_store();
        legacy_store
            .register_graph_schemas(crate::inbox::register_inbox_graph_schemas)
            .unwrap();
        legacy_store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some("inbox_decision_legacy_mid".into()),
                    tags: vec![
                        "inbox".into(),
                        "status:pending".into(),
                        "attention:decision".into(),
                        DECISION_NODE_TAG.into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "pending",
                        "attention_reason": "decision",
                        "blocked_kind": "decision_request",
                        "request_id": "inbox_decision_legacy_mid",
                        "decision_kind": "choice",
                        "title": bad.headline,
                        "prompt": bad.headline,
                        "context": bad.context,
                        "requested_by": "agent:lead",
                        "created_at": legacy_store.now_ms(),
                        "decision_packet": bad,
                        "decision_status": "open",
                    }),
                }],
            )
            .unwrap();
        legacy_store
            .register_commit_validator(Arc::new(InboxResponseValidator::default()))
            .unwrap();
        let owner = Caller::new("human:owner");
        let answered = apply_decision_mutation(
            &legacy_store,
            &owner,
            "inbox_decision_legacy_mid",
            DecisionMutation::Decide {
                choice: DecisionChoice::Option { option_id: "b".into(), note: None },
            },
            Default::default(),
        )
        .unwrap();
        assert_eq!(Decision::from_node(&answered).unwrap().status, DecisionStatus::Answered);
    }

    struct TestDecisionOnlyValidator {
        tenancy: Option<TenancyMode>,
    }

    impl impromptu_store::CommitValidator for TestDecisionOnlyValidator {
        fn name(&self) -> &str {
            "test.decision_only"
        }

        fn validate<'a>(
            &'a self,
            ctx: &'a CommitValidateContext,
            _preconditions: &'a [Precondition],
            ops: &'a [CommitOp],
            state: &'a Option<StateFn>,
        ) -> impromptu_store::PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async move {
                validate_decision_commit_ops(ctx, self.tenancy.as_ref(), ops, state).await
            })
        }
    }

    #[test]
    fn standalone_decision_commit_validator_guards_targets_tags_responses_close_and_delete() {
        let store = impromptu_store::in_memory_store();
        let tenancy = TenancyMode::MultiUser {
            owners: BTreeSet::from(["human:alice".into()]),
            members: BTreeMap::from([("human:bob".into(), crate::rbac::PrincipalRole::Member)]),
        };
        store
            .register_commit_validator(Arc::new(TestDecisionOnlyValidator {
                tenancy: Some(tenancy.clone()),
            }))
            .unwrap();
        let lead = Caller::new("agent:lead");
        let other = Caller::new("agent:other");
        let alice = Caller::new("human:alice");
        let bob = Caller::new("human:bob");

        // Pre-filled legacy response fields rejected on new open canonical decision.
        for field in ["response", "answer", "verdict", "decision"] {
            let mut body = json!({
                "inbox_kind": INBOX_KIND_DECISION_REQUEST,
                "status": "pending",
                "attention_reason": "decision",
                "decision_status": "open",
                "decision_packet": sample_packet(),
            });
            body[field] = json!("forged");
            let err = store
                .commit_as(
                    &lead,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(format!("inbox_decision_prefill_{field}")),
                        tags: vec![
                            "inbox".into(),
                            "inbox_kind:decision_request".into(),
                            "status:pending".into(),
                            DECISION_NODE_TAG.into(),
                        ],
                        owner: "agent:lead".into(),
                        body,
                    }],
                )
                .unwrap_err().to_string();
            assert!(err.contains(field), "expected {field} rejection, got: {err}");
        }

        let (id, _) = create_decision_node(
            &store,
            DecisionCreateReq {
                decision_kind: DecisionPromptKind::Question,
                packet: sample_packet(),
                requested_by: "agent:lead".into(),
                target_handles: vec!["role:owner".into()],
                subject: None,
                thread_id: None,
                metadata: None,
            },
        )
        .unwrap();

        // Target immutability (handles / target_handles).
        for field in ["handles", "target_handles"] {
            let err = store
                .commit_as(
                    &lead,
                    &[],
                    &[CommitOp::PatchNode {
                        id: id.clone(),
                        patch: json!({ field: ["role:human"] }),
                        actor: "agent:lead".into(),
                    }],
                )
                .unwrap_err().to_string();
            assert!(err.contains("immutable target field"), "got: {err}");
        }

        // Domain-tag stripping (remove inbox / add task).
        let err = store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::RemoveTags {
                    id: id.clone(),
                    tags: vec!["inbox".into()],
                    actor: "agent:lead".into(),
                }],
            )
            .unwrap_err().to_string();
        assert!(err.contains("cannot strip 'inbox' tag"), "got: {err}");
        let err = store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::AddTags {
                    id: id.clone(),
                    tags: vec!["task".into()],
                    actor: "agent:lead".into(),
                }],
            )
            .unwrap_err().to_string();
        assert!(err.contains("task/goal/knowledge"), "got: {err}");

        // Legacy response mutation outside is_decide.
        let err = store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PatchNode {
                    id: id.clone(),
                    patch: json!({ "verdict": "approve" }),
                    actor: "agent:lead".into(),
                }],
            )
            .unwrap_err().to_string();
        assert!(err.contains("cannot alter answer fields"), "got: {err}");

        // Non-owner agent cannot raw-cancel or raw-supersede.
        for next in ["cancelled", "superseded"] {
            let err = store
                .commit_as(
                    &other,
                    &[],
                    &[
                        CommitOp::PatchNode {
                            id: id.clone(),
                            patch: json!({ "status": "cancelled", "decision_status": next }),
                            actor: "agent:other".into(),
                        },
                        CommitOp::RemoveTags {
                            id: id.clone(),
                            tags: vec!["status:pending".into()],
                            actor: "agent:other".into(),
                        },
                        CommitOp::AddTags {
                            id: id.clone(),
                            tags: vec!["status:cancelled".into()],
                            actor: "agent:other".into(),
                        },
                    ],
                )
                .unwrap_err().to_string();
            assert!(err.contains("cannot close decision"), "got: {err}");
        }

        // Non-owner human cannot delete role:owner-targeted decision; owner can answer;
        // requester agent cannot delete an answered decision.
        let err = store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::DeleteNode { id: id.clone(), actor: "human:bob".into() }],
            )
            .unwrap_err().to_string();
        assert!(err.contains("not a listed target"), "got: {err}");
        apply_decision_mutation(
            &store,
            &alice,
            &id,
            DecisionMutation::Decide {
                choice: DecisionChoice::Option { option_id: "a".into(), note: None },
            },
            DecisionMutationOpts {
                scope: InboxResponderScope { tenancy: Some(&tenancy), ..Default::default() },
                ..Default::default()
            },
        )
        .unwrap();
        let err = store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::DeleteNode { id: id.clone(), actor: "agent:lead".into() }],
            )
            .unwrap_err().to_string();
        assert!(err.contains("permission denied"), "got: {err}");
    }

    #[test]
    fn canonical_decision_awaits_edges_reject_tampering_on_open_and_answered() {
        let tenancy = TenancyMode::MultiUser {
            owners: BTreeSet::from(["human:alice".into()]),
            members: BTreeMap::from([
                ("human:bob".into(), crate::rbac::PrincipalRole::Member),
                ("human:carol".into(), crate::rbac::PrincipalRole::Admin),
            ]),
        };
        for full in [false, true] {
            let label = if full { "InboxResponseValidator" } else { "decision_only" };
            let store = impromptu_store::in_memory_store();
            if full {
                store
                    .register_commit_validator(Arc::new(InboxResponseValidator::new(Some(
                        tenancy.clone(),
                    ))))
                    .unwrap();
            } else {
                store
                    .register_commit_validator(Arc::new(TestDecisionOnlyValidator {
                        tenancy: Some(tenancy.clone()),
                    }))
                    .unwrap();
            }
            let lead = Caller::new("agent:lead");
            let alice = Caller::new("human:alice");
            let bob = Caller::new("human:bob");
            let carol = Caller::new("human:carol");
            let default_human = Caller::new(DEFAULT_HUMAN_PRINCIPAL);

            // Creation-batch initial `awaits` edge is allowed.
            let id = "inbox_decision_awaits_guard".to_string();
            store
                .commit_as(
                    &lead,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(id.clone()),
                            tags: vec![
                                "inbox".into(),
                                "inbox_kind:decision_request".into(),
                                "status:pending".into(),
                                "attention:decision".into(),
                                DECISION_NODE_TAG.into(),
                            ],
                            owner: "agent:lead".into(),
                            body: json!({
                                "inbox_kind": INBOX_KIND_DECISION_REQUEST,
                                "status": "pending",
                                "attention_reason": "decision",
                                "decision_status": "open",
                                "target_handles": ["role:owner"],
                                "decision_packet": sample_packet(),
                            }),
                        },
                        CommitOp::PutEdge {
                            src: id.clone(),
                            dst: Handle::Role("owner".into()),
                            kind: Some(EDGE_KIND_AWAITS_READ.into()),
                            actor: "agent:lead".into(),
                        },
                    ],
                )
                .unwrap_or_else(|e| panic!("[{label}] creation-batch awaits edge: {e}"));

            let assert_blocked = |phase: &str, store: &Store| {
                for actor in [&lead, &bob, &carol, &default_human] {
                    let ops = [
                        CommitOp::PutEdge {
                            src: id.clone(),
                            dst: Handle::Human("bob".into()),
                            kind: Some(EDGE_KIND_AWAITS_READ.into()),
                            actor: actor.principal.clone(),
                        },
                        CommitOp::DeleteEdge {
                            src: id.clone(),
                            dst: Handle::Human("bob".into()),
                            kind: None,
                            actor: actor.principal.clone(),
                        },
                        CommitOp::DeleteEdge {
                            src: id.clone(),
                            dst: Handle::Role("owner".into()),
                            kind: Some(EDGE_KIND_AWAITS_READ.into()),
                            actor: actor.principal.clone(),
                        },
                        CommitOp::DeleteEdge {
                            src: id.clone(),
                            dst: Handle::Role("owner".into()),
                            kind: None,
                            actor: actor.principal.clone(),
                        },
                    ];
                    for op in ops {
                        let err = store
                            .commit_as(actor, &[], std::slice::from_ref(&op))
                            .expect_err(&format!(
                                "[{label}/{phase}] {} must not execute {op:?}",
                                actor.principal
                            ));
                        assert!(
                            matches!(err, CommitError::PermissionDenied(_)),
                            "[{label}/{phase}] expected PermissionDenied for {}, got {err:?}",
                            actor.principal
                        );
                    }
                }
                // Untrusted provenance is rejected even for the Store Owner.
                let untrusted_err = store
                    .commit_with_meta(
                        &alice,
                        &[],
                        &[CommitOp::PutEdge {
                            src: id.clone(),
                            dst: Handle::Human("bob".into()),
                            kind: Some(EDGE_KIND_AWAITS_READ.into()),
                            actor: alice.principal.clone(),
                        }],
                        impromptu_store::CommitMeta {
                            provenance: Some(CommitProvenance::UntrustedData),
                            ..Default::default()
                        },
                    )
                    .expect_err(&format!("[{label}/{phase}] untrusted_data owner must fail"));
                assert!(
                    matches!(untrusted_err, CommitError::PermissionDenied(_)),
                    "[{label}/{phase}] got {untrusted_err:?}"
                );
            };

            // Mixed-case / padded `awaits` kind is still matched by `awaits_edge_src` (and
            // rejected by Store edge-kind validation before reaching the backend).
            let padded_op = CommitOp::PutEdge {
                src: id.clone(),
                dst: Handle::Role("human".into()),
                kind: Some(" AWAITS ".into()),
                actor: lead.principal.clone(),
            };
            assert_eq!(awaits_edge_src(&padded_op), Some(id.as_str()));
            assert!(store.commit_as(&lead, &[], &[padded_op]).is_err());

            // 1. Edge-only commits blocked while Open (pending); bob still cannot answer.
            assert_blocked("open", &store);
            let bob_ans = apply_decision_mutation(
                &store,
                &bob,
                &id,
                DecisionMutation::Decide {
                    choice: DecisionChoice::Option { option_id: "a".into(), note: None },
                },
                DecisionMutationOpts {
                    scope: InboxResponderScope { tenancy: Some(&tenancy), ..Default::default() },
                    ..Default::default()
                },
            )
            .expect_err(&format!("[{label}] untargeted bob must not answer"));
            assert!(bob_ans.to_ascii_lowercase().contains("permission denied"), "{bob_ans}");

            // 2. Owner answers -> still blocked on Answered (non-pending) so bob cannot retarget
            //    to bypass `check_decision_human_target_state` on `DeleteNode` or `Resolved`.
            apply_decision_mutation(
                &store,
                &alice,
                &id,
                DecisionMutation::Decide {
                    choice: DecisionChoice::Option { option_id: "a".into(), note: None },
                },
                DecisionMutationOpts {
                    scope: InboxResponderScope { tenancy: Some(&tenancy), ..Default::default() },
                    ..Default::default()
                },
            )
            .unwrap_or_else(|e| panic!("[{label}] alice answer: {e}"));
            assert_blocked("answered", &store);
            let bob_del = store
                .commit_as(
                    &bob,
                    &[],
                    &[CommitOp::DeleteNode { id: id.clone(), actor: bob.principal.clone() }],
                )
                .expect_err(&format!("[{label}] untargeted bob must not delete answered decision"));
            assert!(matches!(bob_del, CommitError::PermissionDenied(_)), "{bob_del:?}");

            // 3. Active Store Owner and Caller::store() may mutate awaits edges.
            store
                .commit_as(
                    &alice,
                    &[],
                    &[CommitOp::PutEdge {
                        src: id.clone(),
                        dst: Handle::Human("bob".into()),
                        kind: Some(EDGE_KIND_AWAITS_READ.into()),
                        actor: alice.principal.clone(),
                    }],
                )
                .unwrap_or_else(|e| panic!("[{label}] owner PutEdge: {e}"));
            store
                .commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::DeleteEdge {
                        src: id.clone(),
                        dst: Handle::Human("bob".into()),
                        kind: Some(EDGE_KIND_AWAITS_READ.into()),
                        actor: Caller::store().principal,
                    }],
                )
                .unwrap_or_else(|e| panic!("[{label}] store DeleteEdge: {e}"));

            // 4. Disabled/revoked Store Owner actor node is rejected even on Answered decision.
            for tag in ["disabled", "role:revoked"] {
                store
                    .commit_as(
                        &Caller::store(),
                        &[],
                        &[CommitOp::PutNode {
                            id: Some("human:alice".into()),
                            tags: vec!["actor".into(), "human".into(), tag.into()],
                            owner: Caller::store().principal,
                            body: json!({ "status": tag }),
                        }],
                    )
                    .unwrap();
                let rev_err = store
                    .commit_as(
                        &alice,
                        &[],
                        &[CommitOp::PutEdge {
                            src: id.clone(),
                            dst: Handle::Human("bob".into()),
                            kind: Some(EDGE_KIND_AWAITS_READ.into()),
                            actor: alice.principal.clone(),
                        }],
                    )
                    .expect_err(&format!(
                        "[{label}] {tag} owner must not mutate awaits edges"
                    ));
                assert!(matches!(rev_err, CommitError::PermissionDenied(_)), "{rev_err:?}");
            }
        }
    }

    #[test]
    fn discussion_thread_id_and_seed_match_ts_golden_vectors() {
        assert_eq!(
            derive_decision_discussion_thread_id("inb-dec-42"),
            "msg-discuss-74824fa6f4f4e512"
        );
        assert_eq!(
            derive_decision_discussion_thread_id("  inb-dec-42 "),
            "msg-discuss-74824fa6f4f4e512"
        );
        assert_eq!(
            derive_decision_discussion_thread_id("inbox:a"),
            "msg-discuss-7c7e6cf6e068f75a"
        );
        assert_eq!(
            derive_decision_discussion_thread_id("inbox_a"),
            "msg-discuss-717298773368a5f3"
        );
        assert_eq!(
            derive_decision_discussion_thread_id("inbox_decision_legacy_1"),
            "msg-discuss-4b8cf1e4032545b0"
        );
        assert_eq!(find_raw_machine_id("msg-discuss-74824fa6f4f4e512"), None);

        let seed = format_decision_discussion_seed(&sample_packet());
        assert!(seed.starts_with("**Decision:** Allow startup-order fix in protected wiring file?"));
        assert!(seed.contains("Diagnostics caught a startup race"));
        assert!(seed.contains(
            "- **Fix startup order only (keep 5s timeout)** *(Recommended)* \u{2014} Minimal scoped fix. (Trade-off: Timeout test may still flake under load.)"
        ));

        let mut empty_opts = sample_packet();
        empty_opts.options.clear();
        empty_opts.recommended_option_id = None;
        let empty_seed = format_decision_discussion_seed(&empty_opts);
        assert!(!empty_seed.contains("**Options:**"), "{empty_seed}");
    }

    #[test]
    fn discussion_lifecycle_idempotency_immutability_and_ts_ops_parity() {
        let tenancy = TenancyMode::MultiUser {
            owners: BTreeSet::from(["human:alice".into()]),
            members: BTreeMap::from([
                ("human:bob".into(), crate::rbac::PrincipalRole::Member),
                ("human:carol".into(), crate::rbac::PrincipalRole::Member),
            ]),
        };
        for full in [false, true] {
            let label = if full { "InboxResponseValidator" } else { "decision_only" };
            let store = impromptu_store::in_memory_store();
            store.register_graph_schemas(crate::inbox::register_inbox_graph_schemas).unwrap();
            if full {
                store
                    .register_commit_validator(Arc::new(InboxResponseValidator::new(Some(
                        tenancy.clone(),
                    ))))
                    .unwrap();
            } else {
                store
                    .register_commit_validator(Arc::new(TestDecisionOnlyValidator {
                        tenancy: Some(tenancy.clone()),
                    }))
                    .unwrap();
            }
            let lead = Caller::new("agent:lead");
            let bob = Caller::new("human:bob");
            let carol = Caller::new("human:carol");
            let scope = InboxResponderScope { tenancy: Some(&tenancy), ..Default::default() };

            // Pre-filled discussion_thread_id on a new open decision is rejected.
            let prefill_id = "inbox_decision_prefill";
            let prefill_err = store
                .commit_as(
                    &lead,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(prefill_id.into()),
                        tags: vec![
                            "inbox".into(),
                            "status:pending".into(),
                            "attention:decision".into(),
                            DECISION_NODE_TAG.into(),
                        ],
                        owner: lead.principal.clone(),
                        body: json!({
                            "inbox_kind": "decision_request",
                            "status": "pending",
                            "attention_reason": "decision",
                            "decision_status": "open",
                            "decision_packet": sample_packet(),
                            "discussion_thread_id": derive_decision_discussion_thread_id(prefill_id),
                        }),
                    }],
                )
                .expect_err(&format!("[{label}] pre-filled discussion_thread_id must fail"));
            assert!(prefill_err.to_string().contains("pre-fill"), "{prefill_err:?}");

            // Create canonical decision targeted at bob with an existing origin thread_id.
            store
                .commit_as(
                    &lead,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("task-77".into()),
                        tags: vec!["task".into()],
                        owner: lead.principal.clone(),
                        body: json!({ "title": "Task 77", "status": "todo" }),
                    }],
                )
                .unwrap();
            let (id, _) = create_decision_node(
                &store,
                DecisionCreateReq {
                    decision_kind: DecisionPromptKind::Choice,
                    packet: sample_packet(),
                    requested_by: "agent:lead".into(),
                    target_handles: vec!["human:bob".into()],
                    subject: Some(Handle::Node("task-77".into())),
                    thread_id: Some("msg-origin-77".into()),
                    metadata: None,
                },
            )
            .unwrap();
            let expected_tid = derive_decision_discussion_thread_id(&id);

            // Agent cannot start discussion, raw-patch discussion_thread_id, or spoof the event.
            let agent_err = start_decision_discussion(
                &store,
                &lead,
                &id,
                StartDiscussionReq::default(),
                DecisionMutationOpts { expected_version: Some(1), scope },
            )
            .expect_err(&format!("[{label}] agent must not start discussion"));
            assert!(agent_err.contains("permission denied"), "{agent_err}");
            let spoof_ev = store
                .commit_as(
                    &lead,
                    &[],
                    &[CommitOp::EmitEvent {
                        kind: DECISION_DISCUSSION_STARTED_EVENT.into(),
                        actor: lead.principal.clone(),
                        target: id.clone(),
                        payload: json!({ "node_id": id, "discussion_thread_id": expected_tid }),
                    }],
                )
                .expect_err(&format!("[{label}] agent must not spoof discussion_started"));
            assert!(matches!(spoof_ev, CommitError::PermissionDenied(_)), "{spoof_ev:?}");

            // Non-target human carol and untrusted_data provenance are rejected.
            let carol_err = store
                .commit_as(
                    &carol,
                    &[],
                    &[CommitOp::PatchNode {
                        id: id.clone(),
                        patch: json!({
                            "decision_status": "clarifying",
                            "discussion_thread_id": expected_tid,
                        }),
                        actor: carol.principal.clone(),
                    }],
                )
                .expect_err(&format!("[{label}] non-target human must be denied"));
            assert!(matches!(carol_err, CommitError::PermissionDenied(_)), "{carol_err:?}");
            let untrusted_err = store
                .commit_with_meta(
                    &bob,
                    &[],
                    &[CommitOp::PatchNode {
                        id: id.clone(),
                        patch: json!({
                            "decision_status": "clarifying",
                            "discussion_thread_id": expected_tid,
                        }),
                        actor: bob.principal.clone(),
                    }],
                    CommitMeta {
                        provenance: Some(CommitProvenance::UntrustedData),
                        ..Default::default()
                    },
                )
                .expect_err(&format!("[{label}] untrusted provenance must be denied"));
            assert!(matches!(untrusted_err, CommitError::PermissionDenied(_)), "{untrusted_err:?}");

            // Arbitrary/mismatched discussion_thread_id is rejected.
            let bad_tid = store
                .commit_as(
                    &bob,
                    &[],
                    &[CommitOp::PatchNode {
                        id: id.clone(),
                        patch: json!({
                            "decision_status": "clarifying",
                            "discussion_thread_id": "msg-arbitrary-other",
                        }),
                        actor: bob.principal.clone(),
                    }],
                )
                .expect_err(&format!("[{label}] mismatched discussion_thread_id must fail"));
            assert!(bad_tid.to_string().contains(&expected_tid), "{bad_tid:?}");

            // Dangling discussion_thread_id without co-committed message PutNode is rejected.
            let dangling = store
                .commit_as(
                    &bob,
                    &[],
                    &[CommitOp::PatchNode {
                        id: id.clone(),
                        patch: json!({
                            "decision_status": "clarifying",
                            "discussion_thread_id": expected_tid,
                        }),
                        actor: bob.principal.clone(),
                    }],
                )
                .expect_err(&format!("[{label}] dangling discussion_thread_id must fail"));
            assert!(dangling.to_string().contains("co-commit message node"), "{dangling:?}");

            // Spawn discussion thread in channel "design" with client_op_id.
            let out = start_decision_discussion(
                &store,
                &bob,
                &id,
                StartDiscussionReq {
                    channel: Some("#design"),
                    client_op_id: Some("op-disc-1"),
                },
                DecisionMutationOpts { expected_version: Some(1), scope },
            )
            .unwrap_or_else(|e| panic!("[{label}] start_decision_discussion failed: {e}"));
            assert!(out.created);
            assert_eq!(out.thread_id, expected_tid);
            assert_eq!(out.channel, "design");
            let dec = Decision::from_node(&out.node).unwrap();
            assert_eq!(dec.status, DecisionStatus::Clarifying);
            assert!(dec.is_discussing());
            assert_eq!(dec.thread_id.as_deref(), Some("msg-origin-77"));
            assert_eq!(dec.discussion_thread_id.as_deref(), Some(expected_tid.as_str()));
            assert_eq!(dec.packet.options.len(), 3);
            assert!(out.node.has_tag("status:pending"));

            // Root message node has zero auto-resolve / duplicate link fields and `about` edge
            // points strictly at `node:<decision_id>` (never `task-77`).
            let msg = store.node_get(&expected_tid).unwrap().expect("root message exists");
            assert!(msg.has_tag("message"));
            assert!(msg.has_tag("channel:design"));
            assert_eq!(msg.body["author"], "human:bob");
            assert_eq!(msg.body["channel"], "design");
            assert_eq!(msg.body["client_op_id"], "op-disc-1");
            for forbidden in [
                "decision_id",
                "reply_to",
                "thread_id",
                "work_id",
                "task_id",
                "discussion_for_decision_id",
            ] {
                assert!(msg.body.get(forbidden).is_none(), "[{label}] unexpected {forbidden}");
            }
            let about = store.edge_list_kind(Some(&expected_tid), None, Some("about")).unwrap();
            assert_eq!(about.len(), 1);
            assert_eq!(about[0].dst.as_str(), format!("node:{id}"));

            let evs = store.events_since(0, Some(100)).unwrap();
            assert_eq!(
                evs.iter().filter(|e| e.kind == DECISION_DISCUSSION_STARTED_EVENT && e.target == id).count(),
                1
            );
            assert!(evs.iter().any(|e| {
                e.kind == DECISION_CLARIFYING_EVENT
                    && e.target == id
                    && e.payload["discussion_thread_id"] == expected_tid
                    && e.payload["discussion_started"] == true
            }));
            assert!(evs.iter().any(|e| e.kind == "message" && e.target == expected_tid));

            // Idempotent retry with same client_op_id, different client_op_id, and stale version 1.
            for op in [Some("op-disc-1"), Some("op-disc-2"), None] {
                let dup = start_decision_discussion(
                    &store,
                    &bob,
                    &id,
                    StartDiscussionReq { channel: Some("main"), client_op_id: op },
                    DecisionMutationOpts { expected_version: Some(1), scope },
                )
                .unwrap();
                assert!(!dup.created);
                assert_eq!(dup.thread_id, expected_tid);
                assert_eq!(dup.channel, "design");
                assert_eq!(dup.node.version, out.node.version);
            }
            let evs_after = store.events_since(0, Some(100)).unwrap();
            assert_eq!(
                evs_after
                    .iter()
                    .filter(|e| e.kind == DECISION_DISCUSSION_STARTED_EVENT && e.target == id)
                    .count(),
                1
            );

            // Helper: clearing or overwriting discussion_thread_id is rejected in every state.
            let assert_immutable = |nid: &str, stage: &str| {
                for val in [Value::Null, json!("msg-other")] {
                    let err = store
                        .commit_as(
                            &bob,
                            &[],
                            &[CommitOp::PatchNode {
                                id: nid.to_string(),
                                patch: json!({ "discussion_thread_id": val }),
                                actor: bob.principal.clone(),
                            }],
                        )
                        .expect_err(&format!("[{label}] must stay immutable in {stage}"));
                    assert!(
                        err.to_string().contains("immutable")
                            || err.to_string().contains("permission denied"),
                        "[{label}] {stage}: {err:?}"
                    );
                }
            };
            assert_immutable(&id, "clarifying");

            // Blank custom "Something else..." is rejected.
            assert!(apply_decision_mutation_with_op_id(
                &store,
                &bob,
                &id,
                DecisionMutation::Decide {
                    choice: DecisionChoice::OtherDirection { text: "   \t ".into() },
                },
                DecisionMutationOpts { expected_version: Some(out.node.version), scope },
                Some("op-blank"),
            )
            .is_err());

            // Resolve after Discuss with custom text + client_op_id; keeps discussion_thread_id.
            let custom = DecisionChoice::OtherDirection {
                text: "Ship startup fix behind a flag first".into(),
            };
            let ans = apply_decision_mutation_with_op_id(
                &store,
                &bob,
                &id,
                DecisionMutation::Decide { choice: custom.clone() },
                DecisionMutationOpts { expected_version: Some(out.node.version), scope },
                Some("op-res-1"),
            )
            .unwrap();
            let ans_dec = Decision::from_node(&ans).unwrap();
            assert_eq!(ans_dec.status, DecisionStatus::Answered);
            assert!(!ans_dec.is_discussing());
            assert_eq!(ans_dec.discussion_thread_id.as_deref(), Some(expected_tid.as_str()));
            assert_eq!(ans_dec.resolution_client_op_id.as_deref(), Some("op-res-1"));
            assert_eq!(ans_dec.chosen_option_id, None);
            assert_eq!(
                ans_dec.answer_text.as_deref(),
                Some("Ship startup fix behind a flag first")
            );
            assert_immutable(&id, "answered");

            // Same client_op_id + same choice (even stale expected_version) replays idempotently.
            let replay = apply_decision_mutation_with_op_id(
                &store,
                &bob,
                &id,
                DecisionMutation::Decide { choice: custom },
                DecisionMutationOpts { expected_version: Some(out.node.version), scope },
                Some("op-res-1"),
            )
            .unwrap();
            assert_eq!(replay.version, ans.version);

            // Same client_op_id + different choice fails closed; different client_op_id conflicts.
            let mismatch = apply_decision_mutation_with_op_id(
                &store,
                &bob,
                &id,
                DecisionMutation::Decide {
                    choice: DecisionChoice::Option { option_id: "b".into(), note: None },
                },
                DecisionMutationOpts { expected_version: Some(out.node.version), scope },
                Some("op-res-1"),
            )
            .expect_err("reused client_op_id with different choice must fail");
            assert!(mismatch.contains("different resolution"), "{mismatch}");
            assert!(apply_decision_mutation_with_op_id(
                &store,
                &bob,
                &id,
                DecisionMutation::Decide {
                    choice: DecisionChoice::Option { option_id: "b".into(), note: None },
                },
                DecisionMutationOpts { expected_version: Some(ans.version), scope },
                Some("op-res-2"),
            )
            .is_err());

            // Advance answered -> resolved; discussion_thread_id stays intact & immutable,
            // and start_decision_discussion still returns the existing thread.
            let res = resolve_decision_node(&store, &lead, &id, Some("Applied"), Default::default())
                .unwrap();
            assert_eq!(
                Decision::from_node(&res).unwrap().discussion_thread_id.as_deref(),
                Some(expected_tid.as_str())
            );
            assert_immutable(&id, "resolved");
            let post_res = start_decision_discussion(
                &store,
                &bob,
                &id,
                StartDiscussionReq::default(),
                DecisionMutationOpts { expected_version: Some(1), scope },
            )
            .unwrap();
            assert!(!post_res.created);
            assert_eq!(post_res.thread_id, expected_tid);

            // Exact TS buildCanonicalDecisionRespondCommit JSON ops shape (omitted PutEdge.actor)
            // is accepted by both validators, and discussion_thread_id stays immutable across
            // cancelled and superseded.
            for (suffix, close_mut) in [
                ("cancelled", DecisionMutation::Cancel { reason: Some("no longer needed".into()) }),
                (
                    "superseded",
                    DecisionMutation::Supersede {
                        reason: Some("replaced".into()),
                        replacement_id: None,
                    },
                ),
            ] {
                let (cid, _) = create_decision_node(
                    &store,
                    DecisionCreateReq {
                        decision_kind: DecisionPromptKind::Choice,
                        packet: sample_packet(),
                        requested_by: "agent:lead".into(),
                        target_handles: vec!["human:bob".into()],
                        subject: None,
                        thread_id: None,
                        metadata: None,
                    },
                )
                .unwrap();
                let cur = store.node_get(&cid).unwrap().unwrap();
                let ctid = derive_decision_discussion_thread_id(&cid);
                let mut next_body = cur.body.clone();
                next_body["decision_status"] = json!("clarifying");
                next_body["discussion_thread_id"] = json!(ctid);
                let seed = format_decision_discussion_seed(&sample_packet());
                let ts_pre: Vec<Precondition> = serde_json::from_value(json!([
                    { "NodeVersion": { "id": cid, "expected": cur.version } },
                    { "NodeVersion": { "id": ctid, "expected": 0 } },
                ]))
                .unwrap();
                let ts_ops: Vec<CommitOp> = serde_json::from_value(json!([
                    { "PutNode": { "id": cid, "tags": cur.tags, "owner": cur.owner, "body": next_body } },
                    { "EmitEvent": {
                        "kind": "decision.clarifying",
                        "actor": "human:bob",
                        "target": cid,
                        "payload": {
                            "node_id": cid, "request_id": cid, "status": "pending",
                            "prev_decision_status": "open", "decision_status": "clarifying",
                            "actor": "human:bob", "at_ms": 5000,
                            "handles": [format!("node:{cid}"), "agent:lead"],
                            "discussion_thread_id": ctid, "discussion_started": true, "channel": "main",
                        },
                    } },
                    { "PutNode": {
                        "id": ctid,
                        "tags": ["message"],
                        "owner": "human:bob",
                        "body": { "body": seed, "text": seed, "author": "human:bob", "channel": "main", "created_at": 5000 },
                    } },
                    { "PutEdge": { "src": ctid, "dst": format!("node:{cid}"), "kind": "about" } },
                    { "EmitEvent": {
                        "kind": "decision.discussion_started",
                        "actor": "human:bob",
                        "target": cid,
                        "payload": {
                            "node_id": cid, "request_id": cid, "discussion_thread_id": ctid,
                            "channel": "main", "actor": "human:bob", "at_ms": 5000,
                            "handles": [format!("node:{cid}"), "agent:lead"],
                        },
                    } },
                    { "EmitEvent": {
                        "kind": "message",
                        "actor": "human:bob",
                        "target": ctid,
                        "payload": { "message_id": ctid, "channel": "main" },
                    } },
                ]))
                .unwrap();
                store
                    .commit_as(&bob, &ts_pre, &ts_ops)
                    .unwrap_or_else(|e| panic!("[{label}] TS ops shape rejected: {e:?}"));
                let closed = apply_decision_mutation(
                    &store,
                    &bob,
                    &cid,
                    close_mut,
                    DecisionMutationOpts { expected_version: None, scope },
                )
                .unwrap();
                assert_eq!(
                    Decision::from_node(&closed).unwrap().discussion_thread_id.as_deref(),
                    Some(ctid.as_str())
                );
                assert_immutable(&cid, suffix);
            }

            // Pre-existing node at deterministic thread_id is never overwritten (even without pre).
            let (col_id, _) = create_decision_node(
                &store,
                DecisionCreateReq {
                    decision_kind: DecisionPromptKind::Choice,
                    packet: sample_packet(),
                    requested_by: "agent:lead".into(),
                    target_handles: vec!["human:bob".into()],
                    subject: None,
                    thread_id: None,
                    metadata: None,
                },
            )
            .unwrap();
            let col_tid = derive_decision_discussion_thread_id(&col_id);
            store
                .commit_as(
                    &bob,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(col_tid.clone()),
                        tags: vec!["message".into()],
                        owner: bob.principal.clone(),
                        body: json!({ "body": "pre-existing sentinel", "author": "human:bob" }),
                    }],
                )
                .unwrap();
            assert!(start_decision_discussion(
                &store,
                &bob,
                &col_id,
                StartDiscussionReq::default(),
                DecisionMutationOpts { expected_version: None, scope },
            )
            .is_err());
            let raw_col = store
                .commit_as(
                    &bob,
                    &[],
                    &[
                        CommitOp::PatchNode {
                            id: col_id.clone(),
                            patch: json!({
                                "decision_status": "clarifying",
                                "discussion_thread_id": col_tid,
                            }),
                            actor: bob.principal.clone(),
                        },
                        CommitOp::PutNode {
                            id: Some(col_tid.clone()),
                            tags: vec!["message".into()],
                            owner: bob.principal.clone(),
                            body: json!({ "body": "clobber", "author": "human:bob" }),
                        },
                    ],
                )
                .expect_err(&format!("[{label}] raw collision overwrite must fail"));
            assert!(matches!(raw_col, CommitError::PreconditionFailed(_)), "{raw_col:?}");
            assert_eq!(
                store.node_get(&col_tid).unwrap().unwrap().body["body"],
                "pre-existing sentinel"
            );
        }
    }

    #[test]
    fn discussion_legacy_zero_option_guards_and_concurrent_race() {
        let store = Arc::new(validated_store());
        let owner = Caller::new("human:owner");

        // Legacy zero-option decision_request (no decision_packet) supports Discuss + freeform
        // resolution without attaching decision_packet/decision_status/decision:v1.
        let (leg_id, _) = crate::inbox::create_decision_inbox_node(
            store.as_ref(),
            crate::inbox::DecisionInboxReq {
                decision_kind: DecisionPromptKind::Question,
                question: "Which release window works best?".into(),
                title: Some("Release window".into()),
                context: Some("No fixed options yet.".into()),
                options: vec![],
                requested_by: "agent:lead".into(),
                target_handles: vec![],
                subject: None,
                metadata: None,
            },
        )
        .unwrap();
        let leg_out = start_decision_discussion(
            store.as_ref(),
            &owner,
            &leg_id,
            StartDiscussionReq { channel: None, client_op_id: Some("op-leg-1") },
            DecisionMutationOpts { expected_version: Some(1), ..Default::default() },
        )
        .unwrap();
        assert!(leg_out.created);
        assert_eq!(leg_out.channel, "main");
        assert!(!leg_out.node.has_tag(DECISION_NODE_TAG));
        assert!(leg_out.node.body.get(DECISION_PACKET_FIELD).is_none());
        assert!(leg_out.node.body.get(DECISION_STATUS_FIELD).is_none());
        assert_eq!(leg_out.node.body[DECISION_DISCUSSION_THREAD_FIELD], leg_out.thread_id);
        let leg_dup = start_decision_discussion(
            store.as_ref(),
            &owner,
            &leg_id,
            StartDiscussionReq { channel: None, client_op_id: Some("op-leg-1") },
            DecisionMutationOpts { expected_version: Some(1), ..Default::default() },
        )
        .unwrap();
        assert!(!leg_dup.created);
        assert_eq!(leg_dup.thread_id, leg_out.thread_id);
        let leg_res = crate::inbox::resolve_decision_inbox_node(
            store.as_ref(),
            &owner,
            &leg_id,
            Some("Thursday 10am"),
            false,
        )
        .unwrap();
        assert_eq!(leg_res.body[DECISION_DISCUSSION_THREAD_FIELD], leg_out.thread_id);
        assert_eq!(leg_res.body["answer"], "Thursday 10am");

        // Already-answered decision without prior discussion cannot open a new thread.
        let (done_id, _) = create_decision_node(
            store.as_ref(),
            DecisionCreateReq {
                decision_kind: DecisionPromptKind::Choice,
                packet: sample_packet(),
                requested_by: "agent:lead".into(),
                target_handles: vec![],
                subject: None,
                thread_id: None,
                metadata: None,
            },
        )
        .unwrap();
        decide_decision_node(
            store.as_ref(),
            &owner,
            &done_id,
            DecisionChoice::Option { option_id: "b".into(), note: None },
            Default::default(),
        )
        .unwrap();
        assert!(start_decision_discussion(
            store.as_ref(),
            &owner,
            &done_id,
            StartDiscussionReq::default(),
            Default::default(),
        )
        .is_err());

        // cos.draft-linked decision is rejected (must route through cos.control).
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PutNode {
                    id: Some("cos:draft:default:d1".into()),
                    tags: vec!["cos.draft".into()],
                    owner: owner.principal.clone(),
                    body: json!({ "title": "Draft 1", "status": "pending" }),
                }],
            )
            .unwrap();
        let (draft_id, _) = create_decision_node(
            store.as_ref(),
            DecisionCreateReq {
                decision_kind: DecisionPromptKind::Choice,
                packet: sample_packet(),
                requested_by: "agent:lead".into(),
                target_handles: vec![],
                subject: Some(Handle::Node("cos:draft:default:d1".into())),
                thread_id: None,
                metadata: None,
            },
        )
        .unwrap();
        let draft_err = start_decision_discussion(
            store.as_ref(),
            &owner,
            &draft_id,
            StartDiscussionReq::default(),
            Default::default(),
        )
        .expect_err("cos.draft must be rejected");
        assert!(draft_err.contains("cos.control"), "{draft_err}");
        let draft_mut_err = apply_decision_mutation_with_op_id(
            store.as_ref(),
            &owner,
            &draft_id,
            DecisionMutation::StartDiscussion { channel: None },
            Default::default(),
            Some("op-draft-disc"),
        )
        .expect_err("apply_decision_mutation_with_op_id must reject cos.draft StartDiscussion");
        assert!(draft_mut_err.contains("cos.control"), "{draft_mut_err}");

        // Plugin-namespaced imp::<plugin> channels are accepted; empty body.channel falls through to channel:* tag.
        assert_eq!(parse_channel_slug("imp::flywheel").unwrap(), "imp::flywheel");
        assert!(parse_channel_slug("imp::").is_err());
        assert!(parse_channel_slug("other:ns").is_err());
        let mut ch_node = store.node_get(&draft_id).unwrap().unwrap();
        ch_node.body["channel"] = json!("   ");
        ch_node.tags.push("channel:imp::flywheel".into());
        assert_eq!(normalize_discussion_channel(None, &ch_node).unwrap(), "imp::flywheel");

        // Concurrent 4-thread race on start_decision_discussion creates exactly 1 thread.
        let (race_id, _) = create_decision_node(
            store.as_ref(),
            DecisionCreateReq {
                decision_kind: DecisionPromptKind::Choice,
                packet: sample_packet(),
                requested_by: "agent:lead".into(),
                target_handles: vec![],
                subject: None,
                thread_id: None,
                metadata: None,
            },
        )
        .unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let mut joins = Vec::new();
        for i in 0..4 {
            let st = Arc::clone(&store);
            let br = Arc::clone(&barrier);
            let rid = race_id.clone();
            joins.push(std::thread::spawn(move || {
                let c = Caller::new("human:owner");
                let op = format!("op-race-{i}");
                br.wait();
                start_decision_discussion(
                    st.as_ref(),
                    &c,
                    &rid,
                    StartDiscussionReq { channel: Some("main"), client_op_id: Some(&op) },
                    DecisionMutationOpts { expected_version: Some(1), ..Default::default() },
                )
                .unwrap()
            }));
        }
        let results: Vec<_> = joins.into_iter().map(|j| j.join().unwrap()).collect();
        let expected_race_tid = derive_decision_discussion_thread_id(&race_id);
        assert!(results.iter().all(|r| r.thread_id == expected_race_tid));
        assert_eq!(results.iter().filter(|r| r.created).count(), 1);
        let race_evs = store.events_since(0, Some(200)).unwrap();
        assert_eq!(
            race_evs
                .iter()
                .filter(|e| e.kind == DECISION_DISCUSSION_STARTED_EVENT && e.target == race_id)
                .count(),
            1
        );
    }
}
