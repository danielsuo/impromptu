//! Unified, durable `waiting:<target>` node-tag contract and `set_waiting_on` tool.
//!
//! Wait state is stored strictly as canonical `waiting:<target>` tags on any
//! existing Store [`Node`] (orthogonal to `depends_on` edges and node status),
//! paired atomically with `wait.opened` / `wait.resolved` Store events.

use crate::actors::{actor_get, TAG_ACTOR, TAG_HUMAN};
use crate::channel_policy::{parse_channel_scope, TAG_CHANNEL_PREFIX};
use crate::conversation::{
    is_diff_review_entity_node, is_reply_edge_kind, parent_thread_ref, DIFF_COMMENT_TAG,
    DIFF_REVIEW_TAG, MESSAGE_TAG,
};
use crate::dedup::EVENT_TAGS_MERGED;
use crate::edges::workflow::de_null_vec;
use crate::edges::{
    EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO,
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_REQUESTS_CHANGES, TAG_TASK,
};
use crate::review_gate::{STATUS_APPROVED_NAME, STATUS_IN_REVIEW_NAME};
use crate::store_util::{parse_after_event, read_edges, read_node, read_state_typed, statuses_of};
use crate::tool_access_wait::{
    build_explicit_wait_claim_op, is_tool_access_request_node, tool_access_event_inbox_id,
    PulseAodIndex, EVENT_TOOL_ACCESS_REQUESTED, EVENT_TOOL_ACCESS_RESOLVED,
};
use impromptu_core::{Event, StateFn};
use impromptu_core::state::node_tag_entries_backend;
use impromptu_core::state::{
    is_human_principal, is_store_principal, normalize_tag, validate_id, ActorHandleKind, Caller,
    CommitError, CommitOp, EdgeKind, EdgeSchema, Handle, Node, NodeTagEntry, Precondition,
    StoreEvent, StoreRead, StoreReadResult, TypedEdge, DEFAULT_HUMAN_PRINCIPAL, MAX_SNAPSHOT_READS,
    MAX_TAG_LEN, STORE_PRINCIPAL,
};
use impromptu_core::state::{
    list_tag_summaries_backend, GraphSchemaProvider, GraphSchemaSink, StoreAfterCommit,
    StoreBackend, StoreBackendExt,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

/// Canonical tag prefix for durable coordination waits on any Store node.
pub const WAITING_TAG_PREFIX: &str = "waiting:";
/// Canonical tag prefix for the 4-bucket human `Needs You` [`AttentionReason`].
pub const ATTENTION_TAG_PREFIX: &str = "attention:";
/// Canonical typed directed edge kind (`src_node --[awaits]--> actor_handle`) mirroring active
/// non-external [`WaitTarget`]s in the Store graph and validated via [`GraphSchemaRegistry`].
pub const EDGE_KIND_AWAITS: &str = "awaits";
/// Store event emitted atomically when a `waiting:<target>` tag is added.
pub const EVENT_WAIT_OPENED: &str = "wait.opened";
/// Store event emitted atomically when a `waiting:<target>` tag is removed.
pub const EVENT_WAIT_RESOLVED: &str = "wait.resolved";

/// Canonical `reason` values recorded on `wait.opened` / `wait.resolved` payloads.
pub const WAIT_REASON_CLOSED: &str = "closed";
pub const WAIT_REASON_CLEARED: &str = "cleared";
pub const WAIT_REASON_REPLACED: &str = "replaced";
pub const WAIT_REASON_REPLIED: &str = "replied";
pub const WAIT_REASON_DECIDED: &str = "decided";
pub const WAIT_REASON_REVIEW_REQUESTED: &str = "review_requested";
pub const WAIT_REASON_REVIEWED: &str = "reviewed";
pub const WAIT_REASON_CHANGES_REQUESTED: &str = "changes_requested";

/// Maximum simultaneous `waiting:*` tags allowed on a single node.
pub const MAX_WAIT_TARGETS_PER_NODE: usize = 64;
/// Maximum byte length of an optional single-line wait reason.
pub const MAX_WAIT_REASON_LEN: usize = 256;

/// Terminal statuses that automatically clear leftover `waiting:*` tags with `reason = "closed"`.
pub const TERMINAL_WAIT_STATUSES: &[&str] = &["done", "archived", "closed", "cancelled"];

/// Source identifier exposed for optional `pulse.collect.waiting` pull consumers.
pub const PULSE_SOURCE_WAITING: &str = "waiting";
/// Non-tool read-only pull contributor `Func` name for optional `pulse` consumers.
pub const PULSE_COLLECT_WAITING: &str = "pulse.collect.waiting";
const MAX_PULSE_WAITING_ITEMS: usize = 256;
const MAX_PULSE_TITLE_CHARS: usize = 512;
const MAX_PULSE_SUMMARY_CHARS: usize = 4_096;
const PULSE_TAG_ENTRY_LIMIT: usize = 5_000;

/// Additional terminal statuses for `inbox` / `digest` human-request nodes.
const TERMINAL_INBOX_STATUSES: &[&str] = &[
    "responded",
    "approved",
    "denied",
    "expired",
    "acknowledged",
    "dismissed",
    "resolved",
    "rejected",
    "dropped",
    "consumed",
    "canceled",
];

/// Canonical `packages/tasks` review completion event reconciled solely by `packages/swarm`.
const EVENT_TASK_REVIEWED: &str = "task.reviewed";

/// Canonical `packages/diff` lifecycle events whose `await_targets` are mapped solely by
/// `packages/swarm` into typed [`WaitTarget`] tags (`specs/diff-mode.md` §7.3).
pub const EVENT_DIFF_REVIEW_SYNCED: &str = "diff.review.synced";
pub const EVENT_DIFF_COMMENT_PUBLISHED: &str = "diff.comment.published";
pub const EVENT_DIFF_COMMENT_REPLIED: &str = "diff.comment.replied";
pub const EVENT_DIFF_COMMENT_DISPATCHED: &str = "diff.comment.dispatched";
pub const EVENT_DIFF_COMMENT_ADDRESSED: &str = "diff.comment.addressed";
pub const EVENT_DIFF_COMMENT_RESOLVED: &str = "diff.comment.resolved";
pub const EVENT_DIFF_COMMENT_REOPENED: &str = "diff.comment.reopened";

/// Collaborative node kinds on which non-privileged agents may attach/manage waits
/// even when the node was created by `store` (e.g. an auto-created goal).
pub(crate) const COLLABORATIVE_STORE_NODE_TAGS: &[&str] = &[
    "task",
    "goal",
    "message",
    "feedback",
    "knowledge",
    DIFF_COMMENT_TAG,
    DIFF_REVIEW_TAG,
];

/// Node tags that automatically strip leftover `waiting:*` tags on terminal status.
const AUTO_CLEAR_NODE_TAGS: &[&str] = &[
    "task",
    "goal",
    "feedback",
    "request",
    "inbox",
    "digest",
    DIFF_COMMENT_TAG,
    DIFF_REVIEW_TAG,
];

const RESERVED_COMMON_IDS: &[&str] = &[
    "all",
    "anonymous",
    "any",
    "auto",
    "me",
    "none",
    "null",
    "self",
    "store",
    "system",
    "unknown",
];

const RESERVED_HUMAN_IDS: &[&str] = &["agent", "external", "human", "role"];
const RESERVED_AGENT_IDS: &[&str] =
    &["admin", "editor", "external", "human", "owner", "role", "root"];
const RESERVED_ROLE_IDS: &[&str] = &["agent", "external", "role"];

/// Discriminated namespace of a canonical [`WaitTarget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitTargetKind {
    Human,
    Agent,
    Role,
    External,
}

impl WaitTargetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::Role => "role",
            Self::External => "external",
        }
    }

    /// Returns `true` when opening a wait on this target kind should trigger a wake.
    pub fn wakes_on_open(self) -> bool {
        !matches!(self, Self::External)
    }
}

/// Canonical 4-bucket human `Needs You` attention reason (`decision | review | triage | stalled`).
///
/// Autonomous agent/role handoffs (`waiting:agent:*`, `waiting:role:reviewer`, etc.) return `None`
/// from [`classify_human_attention`] unless the node is explicitly stalled/escalated
/// ([`Self::Stalled`]).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AttentionReason {
    Decision,
    Review,
    Triage,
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

/// Canonical typed directed edge (`kind = "awaits"`) from a waiting Store node to a target actor
/// handle (`human:<id>`, `agent:<id>`, `role:<name>`). Enforced in O(1) inside `ProtectedWrites`
/// via [`GraphSchemaRegistry`] with zero additional `store.commit.before` hooks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AwaitsEdge;

/// Canonical Store node kinds permitted as the waiting source of [`AwaitsEdge`] (`kind = "awaits"`).
///
/// Actor/principal kinds (`actor`, `agent`, `human`, `role`) are intentionally excluded so
/// `AwaitsEdge` stays strictly `<waiting work/content node> -> <human|agent|role actor>`.
pub const AWAITS_SOURCE_NODE_KINDS: &[&str] = &[
    "task",
    "goal",
    "message",
    "post",
    "inbox",
    "feedback",
    "knowledge",
    "digest",
    "branch",
    "request",
    "proposal",
    "page",
    "spec",
    "doc",
    "gdoc",
    "artifact",
    "artifact_version",
    "cl_watch",
    "tool",
    "ui_construction",
    "review",
    "note",
    "thread",
    DIFF_COMMENT_TAG,
    DIFF_REVIEW_TAG,
];

/// Returns `true` when `tags` includes at least one canonical [`AWAITS_SOURCE_NODE_KINDS`] kind,
/// allowing callers to mirror [`WaitTarget`] tags into typed [`AwaitsEdge`]s without failing
/// generic `set_waiting_on` mutations on custom-tagged Store nodes.
pub fn node_supports_awaits_edge(tags: &[String]) -> bool {
    tags.iter().any(|t| AWAITS_SOURCE_NODE_KINDS.contains(&t.as_str()))
}

impl TypedEdge for AwaitsEdge {
    const KIND: &'static str = EDGE_KIND_AWAITS;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(
            EdgeKind::new(EDGE_KIND_AWAITS).expect("valid awaits EdgeKind"),
            AWAITS_SOURCE_NODE_KINDS
                .iter()
                .map(|k| impromptu_core::state::NodeKind::new(*k).expect("valid awaits source NodeKind")),
            std::iter::empty(),
        )
        .with_to_actors([
            ActorHandleKind::Human,
            ActorHandleKind::Agent,
            ActorHandleKind::Role,
        ])
    }
}

/// [`GraphSchemaProvider`] registering [`AwaitsEdge`] (`kind = "awaits"`).
#[derive(Debug, Clone, Copy, Default)]
pub struct WaitingGraphSchemas;

impl GraphSchemaProvider for WaitingGraphSchemas {
    fn register_graph_schemas(&self, registry: &mut dyn GraphSchemaSink) -> Result<(), String> {
        register_waiting_graph_schemas(registry)
    }
}

/// Registers the canonical waiting graph schema ([`AwaitsEdge`]) on `registry`.
pub fn register_waiting_graph_schemas(registry: &mut dyn GraphSchemaSink) -> Result<(), String> {
    registry.register_edge(AwaitsEdge::schema())
}

/// Strictly validated wait target (`human:<id>`, `agent:<id>`, `role:<name>`, `external:<label>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WaitTarget {
    kind: WaitTargetKind,
    id: String,
}

impl WaitTarget {
    /// Parses and strictly validates a canonical wait target string.
    ///
    /// Guarantees lossless round-tripping through `impromptu_store::normalize_tag`
    /// when prefixed with [`WAITING_TAG_PREFIX`].
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("wait target must not be empty".into());
        }
        let Some((raw_kind, raw_id)) = trimmed.split_once(':') else {
            return Err(format!(
                "invalid wait target '{trimmed}': expected '<human|agent|role|external>:<id>'"
            ));
        };
        let kind = match raw_kind {
            "human" => WaitTargetKind::Human,
            "agent" => WaitTargetKind::Agent,
            "role" => WaitTargetKind::Role,
            "external" => WaitTargetKind::External,
            _ => {
                return Err(format!(
                    "invalid wait target '{trimmed}': unsupported kind '{raw_kind}' \
                     (expected human, agent, role, or external)"
                ));
            }
        };
        if raw_id.is_empty() {
            return Err(format!("invalid wait target '{trimmed}': empty {raw_kind} identifier"));
        }
        if raw_id.contains(':') {
            return Err(format!(
                "invalid wait target '{trimmed}': identifier must not contain ':'"
            ));
        }
        let allow_slash = matches!(kind, WaitTargetKind::Role | WaitTargetKind::External);
        if !allow_slash && raw_id.contains('/') {
            return Err(format!(
                "invalid wait target '{trimmed}': {raw_kind} identifier must not contain '/'"
            ));
        }
        for seg in raw_id.split('/') {
            validate_target_segment(trimmed, seg)?;
        }
        if is_reserved_target_id(kind, raw_id) {
            return Err(format!(
                "invalid wait target '{trimmed}': '{raw_id}' is a reserved {raw_kind} identifier"
            ));
        }
        let tag = format!("{WAITING_TAG_PREFIX}{raw_kind}:{raw_id}");
        if tag.len() > MAX_TAG_LEN {
            return Err(format!(
                "invalid wait target '{trimmed}': canonical tag exceeds {MAX_TAG_LEN} bytes"
            ));
        }
        let norm = normalize_tag(&tag)
            .map_err(|e| format!("invalid wait target '{trimmed}': {e}"))?;
        if norm != tag {
            return Err(format!(
                "invalid wait target '{trimmed}': does not round-trip losslessly as tag '{norm}'"
            ));
        }
        Ok(Self { kind, id: raw_id.to_string() })
    }

    /// Parses a `waiting:<target>` Store tag back into a [`WaitTarget`].
    pub fn from_tag(tag: &str) -> Result<Self, String> {
        let Some(rest) = tag.trim().strip_prefix(WAITING_TAG_PREFIX) else {
            return Err(format!("tag '{tag}' does not start with '{WAITING_TAG_PREFIX}'"));
        };
        if rest != rest.trim() {
            return Err(format!("invalid waiting tag '{tag}': unexpected whitespace"));
        }
        Self::parse(rest)
    }

    pub fn kind(&self) -> WaitTargetKind {
        self.kind
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn as_target_string(&self) -> String {
        format!("{}:{}", self.kind.as_str(), self.id)
    }

    pub fn to_tag(&self) -> String {
        format!("{WAITING_TAG_PREFIX}{}:{}", self.kind.as_str(), self.id)
    }

    pub fn wakes_on_open(&self) -> bool {
        self.kind.wakes_on_open()
    }
}

impl fmt::Display for WaitTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.kind.as_str(), self.id)
    }
}

impl From<WaitTarget> for String {
    fn from(t: WaitTarget) -> Self {
        t.as_target_string()
    }
}

impl TryFrom<String> for WaitTarget {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

fn validate_target_segment(full: &str, seg: &str) -> Result<(), String> {
    if seg.is_empty() {
        return Err(format!("invalid wait target '{full}': empty path segment"));
    }
    if seg.contains("..") {
        return Err(format!("invalid wait target '{full}': segment must not contain '..'"));
    }
    let bytes = seg.as_bytes();
    let is_lower_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !is_lower_alnum(bytes[0]) || !is_lower_alnum(bytes[bytes.len() - 1]) {
        return Err(format!(
            "invalid wait target '{full}': each segment must start and end with lowercase ASCII alphanumeric"
        ));
    }
    if !bytes.iter().all(|&b| is_lower_alnum(b) || matches!(b, b'.' | b'_' | b'-')) {
        return Err(format!(
            "invalid wait target '{full}': only lowercase ASCII [a-z0-9._-] (and '/' for role/external) are allowed"
        ));
    }
    Ok(())
}

fn is_reserved_target_id(kind: WaitTargetKind, id: &str) -> bool {
    if RESERVED_COMMON_IDS.contains(&id) {
        return true;
    }
    match kind {
        WaitTargetKind::Human => RESERVED_HUMAN_IDS.contains(&id),
        WaitTargetKind::Agent => RESERVED_AGENT_IDS.contains(&id),
        WaitTargetKind::Role => RESERVED_ROLE_IDS.contains(&id),
        WaitTargetKind::External => false,
    }
}

/// Structured API projection of a canonical [`WaitTarget`].
///
/// Uses `kind` + bare `id` (never overloading `target`) alongside the canonical
/// `wait_target` string (`<kind>:<id>`) and optional `node_tag_index` timestamp.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct WaitTargetView {
    pub kind: WaitTargetKind,
    pub id: String,
    #[schemars(with = "String")]
    pub wait_target: WaitTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
}

impl WaitTargetView {
    pub fn from_target(target: WaitTarget, since_ms: Option<i64>) -> Self {
        Self {
            kind: target.kind(),
            id: target.id().to_string(),
            wait_target: target,
            since_ms,
        }
    }
}

impl From<WaitTarget> for WaitTargetView {
    fn from(target: WaitTarget) -> Self {
        Self::from_target(target, None)
    }
}

impl From<&WaitTarget> for WaitTargetView {
    fn from(target: &WaitTarget) -> Self {
        Self::from_target(target.clone(), None)
    }
}

/// Validates a single raw tag if it lies in (or normalizes into) the `waiting:` namespace.
/// Non-`waiting:*` tags pass untouched.
pub fn validate_waiting_tag(tag: &str) -> Result<(), String> {
    if tag_enters_waiting_namespace(tag) {
        WaitTarget::from_tag(tag)?;
    }
    Ok(())
}

/// Validates every `waiting:*` tag in `tags` and enforces [`MAX_WAIT_TARGETS_PER_NODE`].
pub fn validate_waiting_tags(tags: &[String]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for tag in tags {
        if tag_enters_waiting_namespace(tag) {
            seen.insert(WaitTarget::from_tag(tag)?.to_tag());
        }
    }
    check_wait_target_cap(seen.len())
}

fn check_wait_target_cap(count: usize) -> Result<(), String> {
    if count > MAX_WAIT_TARGETS_PER_NODE {
        return Err(format!("too many waiting targets ({count} > {MAX_WAIT_TARGETS_PER_NODE})"));
    }
    Ok(())
}

fn validate_tags_merged_payload(payload: &Value) -> Result<(), String> {
    for key in ["source_tag", "target_tag"] {
        if let Some(raw) = payload.get(key).and_then(Value::as_str) {
            validate_waiting_tag(raw)?;
            if tag_enters_attention_namespace(raw) {
                validate_strict_attention_tag(raw)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn tag_enters_waiting_namespace(tag: &str) -> bool {
    is_waiting_tag(tag)
        || normalize_tag(tag).ok().is_some_and(|norm| norm.starts_with(WAITING_TAG_PREFIX))
}

pub(crate) fn tag_enters_attention_namespace(tag: &str) -> bool {
    is_attention_tag(tag)
        || normalize_tag(tag).ok().is_some_and(|norm| norm.starts_with(ATTENTION_TAG_PREFIX))
}

pub(crate) fn validate_strict_attention_tag(tag: &str) -> Result<AttentionReason, String> {
    let Some(rest) = tag.strip_prefix(ATTENTION_TAG_PREFIX) else {
        return Err(format!(
            "invalid attention tag '{tag}' (expected exact lowercase 'attention:decision|review|triage|stalled')"
        ));
    };
    let reason = match rest {
        "decision" => AttentionReason::Decision,
        "review" => AttentionReason::Review,
        "triage" => AttentionReason::Triage,
        "stalled" => AttentionReason::Stalled,
        _ => {
            return Err(format!(
                "invalid attention tag '{tag}' (expected 'attention:decision', 'attention:review', 'attention:triage', or 'attention:stalled')"
            ));
        }
    };
    Ok(reason)
}

fn validate_attention_tags_in_slice(tags: &[String]) -> Result<Option<AttentionReason>, String> {
    let mut seen: Option<AttentionReason> = None;
    for tag in tags {
        if tag_enters_attention_namespace(tag) {
            let reason = validate_strict_attention_tag(tag)?;
            if let Some(prev) = seen {
                if prev != reason {
                    return Err(format!(
                        "conflicting attention:* tags ('{}' vs '{}')",
                        prev.tag_str(),
                        reason.tag_str()
                    ));
                }
            }
            seen = Some(reason);
        }
    }
    Ok(seen)
}

#[derive(Debug, Default, Clone)]
struct StagedWaitTags {
    waiting: BTreeSet<String>,
    attention: BTreeSet<String>,
    is_inbox_or_digest: bool,
}

impl StagedWaitTags {
    fn from_existing_tags(tags: &[String]) -> Self {
        Self {
            waiting: collect_waiting_tags(tags),
            attention: tags
                .iter()
                .filter(|t| tag_enters_attention_namespace(t))
                .cloned()
                .collect(),
            is_inbox_or_digest: is_inbox_or_digest(tags),
        }
    }

    fn from_validated_put_tags(tags: &[String]) -> Result<Self, String> {
        let mut waiting = BTreeSet::new();
        for tag in tags {
            if tag_enters_waiting_namespace(tag) {
                waiting.insert(WaitTarget::from_tag(tag)?.to_tag());
            }
        }
        let mut attention = BTreeSet::new();
        if let Some(reason) = validate_attention_tags_in_slice(tags)? {
            attention.insert(reason.to_tag());
        }
        Ok(Self {
            waiting,
            attention,
            is_inbox_or_digest: is_inbox_or_digest(tags),
        })
    }

    fn validate_attention(&self) -> Result<(), String> {
        let mut seen: Option<AttentionReason> = None;
        for tag in &self.attention {
            let reason = validate_strict_attention_tag(tag)?;
            if let Some(prev) = seen {
                if prev != reason {
                    return Err(format!(
                        "at most one 'attention:*' tag allowed per node (found '{}' and '{}')",
                        prev.tag_str(),
                        reason.tag_str()
                    ));
                }
            }
            seen = Some(reason);
        }
        if let Some(reason) = seen {
            if reason != AttentionReason::Stalled
                && !self.is_inbox_or_digest
                && !self.waiting.iter().any(|t| is_human_wait_tag(t))
            {
                return Err(format!(
                    "tag '{}' requires a human wait target (waiting:role:human or waiting:human:<id>); autonomous agent waits may only set 'attention:stalled'",
                    reason.tag_str()
                ));
            }
        }
        Ok(())
    }

    fn has_single_valid_non_stalled_attention(&self) -> bool {
        if self.attention.len() != 1 {
            return false;
        }
        self.attention
            .iter()
            .next()
            .and_then(|t| validate_strict_attention_tag(t).ok())
            .is_some_and(|r| r != AttentionReason::Stalled)
    }
}

async fn all_attention_tags_store_sourced(
    node_id: &str,
    attention_tags: &BTreeSet<String>,
    state: &Option<StateFn>,
) -> Result<bool, String> {
    if attention_tags.is_empty() {
        return Ok(false);
    }
    let Some(sf) = state else {
        return Ok(false);
    };
    let entries = read_state_typed::<Vec<NodeTagEntry>>(sf, &format!("tag_entries:{node_id}"))
        .await?
        .unwrap_or_default();
    Ok(attention_tags
        .iter()
        .all(|tag| entries.iter().any(|e| e.tag == *tag && is_store_principal(&e.source))))
}

fn op_touches_waiting(op: &CommitOp) -> bool {
    let managed = |t: &str| tag_enters_waiting_namespace(t) || tag_enters_attention_namespace(t);
    match op {
        CommitOp::PutNode { tags, .. }
        | CommitOp::AddTags { tags, .. }
        | CommitOp::RemoveTags { tags, .. } => tags.iter().any(|t| managed(t)),
        CommitOp::EmitEvent { kind, payload, .. } => {
            kind == EVENT_TAGS_MERGED
                && ["source_tag", "target_tag"]
                    .iter()
                    .any(|k| payload.get(*k).and_then(Value::as_str).is_some_and(managed))
        }
        // `PatchNode` merges only `node.body` (never `node.tags`); remaining ops carry no tags.
        CommitOp::PatchNode { .. }
        | CommitOp::DeleteNode { .. }
        | CommitOp::PutEdge { .. }
        | CommitOp::DeleteEdge { .. }
        | CommitOp::TablePut { .. }
        | CommitOp::TablePatch { .. }
        | CommitOp::TableDelete { .. } => false,
    }
}

/// Validates that every `waiting:*` and `attention:*` tag across all tag-mutating [`CommitOp`]
/// variants (`PutNode`, `AddTags`, `RemoveTags`) and `tags.merged` events is canonical and
/// fail-closed, preserving valid multi-target `waiting:*` tags and leaving other tags untouched.
pub fn validate_waiting_before_commit(ops: &[CommitOp]) -> Result<(), String> {
    if !ops.iter().any(op_touches_waiting) {
        return Ok(());
    }
    let mut staged: BTreeMap<String, StagedWaitTags> = BTreeMap::new();
    let mut check_attn: BTreeSet<String> = BTreeSet::new();
    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, .. } => {
                if tags.is_empty() {
                    if let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        staged.remove(nid);
                        check_attn.remove(nid);
                    }
                    continue;
                }
                let next = StagedWaitTags::from_validated_put_tags(tags)?;
                if let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let has_attn = !next.attention.is_empty();
                    staged.insert(nid.to_string(), next);
                    if has_attn {
                        check_attn.insert(nid.to_string());
                    } else {
                        check_attn.remove(nid);
                    }
                } else {
                    check_wait_target_cap(next.waiting.len())?;
                    next.validate_attention()?;
                }
            }
            CommitOp::AddTags { id, tags, .. } => {
                let added_attn = validate_attention_tags_in_slice(tags)?;
                let mut added_wait = BTreeSet::new();
                for tag in tags {
                    if tag_enters_waiting_namespace(tag) {
                        added_wait.insert(WaitTarget::from_tag(tag)?.to_tag());
                    }
                }
                let adds_inbox = is_inbox_or_digest(tags);
                if !added_wait.is_empty() || added_attn.is_some() || adds_inbox {
                    let nid = id.trim();
                    let entry = staged.entry(nid.to_string()).or_default();
                    entry.waiting.extend(added_wait);
                    if let Some(reason) = added_attn {
                        entry.attention.insert(reason.to_tag());
                        check_attn.insert(nid.to_string());
                    }
                    if adds_inbox {
                        entry.is_inbox_or_digest = true;
                    }
                }
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                let mut removed_attn = Vec::new();
                for tag in tags {
                    if tag_enters_attention_namespace(tag) {
                        removed_attn.push(validate_strict_attention_tag(tag)?.to_tag());
                    }
                }
                let mut removed_wait = Vec::new();
                for tag in tags {
                    if tag_enters_waiting_namespace(tag) {
                        removed_wait.push(WaitTarget::from_tag(tag)?.to_tag());
                    }
                }
                let nid = id.trim();
                if let Some(entry) = staged.get_mut(nid) {
                    if !removed_wait.is_empty() && !entry.attention.is_empty() {
                        check_attn.insert(nid.to_string());
                    }
                    for tag in removed_wait {
                        entry.waiting.remove(&tag);
                    }
                    for tag in removed_attn {
                        entry.attention.remove(&tag);
                    }
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                let nid = id.trim();
                staged.remove(nid);
                check_attn.remove(nid);
            }
            CommitOp::EmitEvent { kind, payload, .. } if kind == EVENT_TAGS_MERGED => {
                validate_tags_merged_payload(payload)?;
            }
            CommitOp::EmitEvent { .. }
            | CommitOp::PatchNode { .. }
            | CommitOp::PutEdge { .. }
            | CommitOp::DeleteEdge { .. }
            | CommitOp::TablePut { .. }
            | CommitOp::TablePatch { .. }
            | CommitOp::TableDelete { .. } => {}
        }
    }
    for (nid, entry) in &staged {
        check_wait_target_cap(entry.waiting.len())?;
        if check_attn.contains(nid) {
            entry.validate_attention()?;
        }
    }
    Ok(())
}

async fn load_staged_wait_tags<'a>(
    staged: &'a mut BTreeMap<String, StagedWaitTags>,
    node_id: &str,
    state: &Option<StateFn>,
) -> Result<&'a mut StagedWaitTags, String> {
    if !staged.contains_key(node_id) {
        let existing = match state {
            Some(sf) => read_node(sf, node_id)
                .await?
                .filter(|n| !n.deleted)
                .map(|n| StagedWaitTags::from_existing_tags(&n.tags))
                .unwrap_or_default(),
            None => StagedWaitTags::default(),
        };
        staged.insert(node_id.to_string(), existing);
    }
    Ok(staged.entry(node_id.to_string()).or_default())
}

/// Authoritative `store.commit.before` validator enforcing canonical [`WaitTarget`] tags,
/// fail-closed [`AttentionReason`] (`attention:*`) tags, and [`MAX_WAIT_TARGETS_PER_NODE`]
/// across existing node state and all tag-mutating ops (`PutNode`, `AddTags`, `RemoveTags`).
///
/// Permits `store` alone to `RemoveTags` a pre-existing malformed `waiting:*` or `attention:*`
/// tag already present on the node so terminal-close cleanup cannot wedge on legacy data; every
/// other malformed tag (from any caller, including `store`) is rejected.
pub async fn validate_waiting_before_commit_async(
    caller: &str,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), String> {
    if !ops.iter().any(op_touches_waiting) {
        return Ok(());
    }
    let is_store = is_store_principal(caller);
    let mut staged: BTreeMap<String, StagedWaitTags> = BTreeMap::new();
    let mut deleted_ids: BTreeSet<String> = BTreeSet::new();
    let mut initial_had_human_wait: BTreeMap<String, bool> = BTreeMap::new();
    let mut grew: BTreeSet<String> = BTreeSet::new();
    let mut check_attn: BTreeSet<String> = BTreeSet::new();
    let mut put_node_ids: BTreeSet<String> = BTreeSet::new();
    let mut added_attn_ids: BTreeSet<String> = BTreeSet::new();
    let mut removed_human_wait_ids: BTreeSet<String> = BTreeSet::new();
    let mut removed_inbox_ids: BTreeSet<String> = BTreeSet::new();
    let mut wait_resolved_ids: BTreeSet<String> = BTreeSet::new();
    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, .. } => {
                if tags.is_empty() {
                    if let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        if deleted_ids.remove(nid) {
                            staged.insert(nid.to_string(), StagedWaitTags::default());
                            grew.remove(nid);
                            check_attn.remove(nid);
                        }
                        // Empty PutNode.tags preserves an existing live node's tags.
                        put_node_ids.insert(nid.to_string());
                    }
                    continue;
                }
                let next = StagedWaitTags::from_validated_put_tags(tags)?;
                if let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    deleted_ids.remove(nid);
                    let has_attn = !next.attention.is_empty();
                    staged.insert(nid.to_string(), next);
                    put_node_ids.insert(nid.to_string());
                    grew.insert(nid.to_string());
                    if has_attn {
                        check_attn.insert(nid.to_string());
                    } else {
                        check_attn.remove(nid);
                    }
                } else {
                    check_wait_target_cap(next.waiting.len())?;
                    next.validate_attention()?;
                }
            }
            CommitOp::AddTags { id, tags, .. } => {
                let added_attn = validate_attention_tags_in_slice(tags)?;
                let mut added_wait = BTreeSet::new();
                for tag in tags {
                    if tag_enters_waiting_namespace(tag) {
                        added_wait.insert(WaitTarget::from_tag(tag)?.to_tag());
                    }
                }
                let adds_inbox = is_inbox_or_digest(tags);
                let nid = id.trim();
                if !added_wait.is_empty() || added_attn.is_some() {
                    let entry = load_staged_wait_tags(&mut staged, nid, state).await?;
                    initial_had_human_wait
                        .entry(nid.to_string())
                        .or_insert_with(|| entry.waiting.iter().any(|t| is_human_wait_tag(t)));
                    if !added_wait.is_empty() {
                        entry.waiting.extend(added_wait);
                        grew.insert(nid.to_string());
                    }
                    if let Some(reason) = added_attn {
                        entry.attention.insert(reason.to_tag());
                        check_attn.insert(nid.to_string());
                        added_attn_ids.insert(nid.to_string());
                    }
                    if adds_inbox {
                        entry.is_inbox_or_digest = true;
                    }
                } else if adds_inbox {
                    if let Some(entry) = staged.get_mut(nid) {
                        entry.is_inbox_or_digest = true;
                    }
                }
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                let touches_wait = tags.iter().any(|t| tag_enters_waiting_namespace(t));
                let touches_attn = tags.iter().any(|t| tag_enters_attention_namespace(t));
                let removes_inbox = tags.iter().any(|t| {
                    normalize_tag(t).is_ok_and(|n| n == "inbox" || n == "digest")
                });
                if !touches_wait && !touches_attn && !removes_inbox {
                    continue;
                }
                let nid = id.trim();
                if !touches_wait && !touches_attn && !staged.contains_key(nid) {
                    continue;
                }
                let entry = load_staged_wait_tags(&mut staged, nid, state).await?;
                initial_had_human_wait
                    .entry(nid.to_string())
                    .or_insert_with(|| entry.waiting.iter().any(|t| is_human_wait_tag(t)));
                for tag in tags {
                    if tag_enters_attention_namespace(tag) {
                        match validate_strict_attention_tag(tag) {
                            Ok(reason) => {
                                entry.attention.remove(reason.tag_str());
                            }
                            Err(err) => {
                                if !(is_store && entry.attention.contains(tag)) {
                                    return Err(err);
                                }
                                entry.attention.remove(tag);
                            }
                        }
                        continue;
                    }
                    if !tag_enters_waiting_namespace(tag) {
                        continue;
                    }
                    match WaitTarget::from_tag(tag) {
                        Ok(target) => {
                            let canonical = target.to_tag();
                            if is_human_wait_tag(&canonical) && entry.waiting.remove(&canonical) {
                                removed_human_wait_ids.insert(nid.to_string());
                            } else {
                                entry.waiting.remove(&canonical);
                            }
                        }
                        Err(err) => {
                            // Allow `store` to strip only an exact pre-existing malformed tag;
                            // never let a non-canonical spelling (e.g. `WAITING:human:owner` or
                            // `-waiting:human:owner`) match a canonical stored tag via normalization.
                            if !(is_store && entry.waiting.contains(tag)) {
                                return Err(err);
                            }
                            entry.waiting.remove(tag);
                        }
                    }
                }
                if removes_inbox {
                    entry.is_inbox_or_digest = false;
                    removed_inbox_ids.insert(nid.to_string());
                }
                if (touches_wait || removes_inbox) && !entry.attention.is_empty() {
                    check_attn.insert(nid.to_string());
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                let nid = id.trim();
                staged.insert(nid.to_string(), StagedWaitTags::default());
                deleted_ids.insert(nid.to_string());
                grew.remove(nid);
                check_attn.remove(nid);
            }
            CommitOp::PatchNode { id, .. } => {
                let nid = id.trim();
                if deleted_ids.remove(nid) {
                    staged.insert(nid.to_string(), StagedWaitTags::default());
                    grew.remove(nid);
                    check_attn.remove(nid);
                }
            }
            CommitOp::EmitEvent { kind, payload, .. } if kind == EVENT_TAGS_MERGED => {
                validate_tags_merged_payload(payload)?;
            }
            CommitOp::EmitEvent { kind, target, payload, .. } if kind == EVENT_WAIT_RESOLVED => {
                if let Some(nid) = non_empty_str(payload, "node_id")
                    .or_else(|| (!target.trim().is_empty()).then_some(target.trim()))
                    .and_then(strip_node_handle)
                {
                    wait_resolved_ids.insert(nid);
                }
            }
            CommitOp::EmitEvent { .. }
            | CommitOp::PutEdge { .. }
            | CommitOp::DeleteEdge { .. }
            | CommitOp::TablePut { .. }
            | CommitOp::TablePatch { .. }
            | CommitOp::TableDelete { .. } => {}
        }
    }
    for nid in grew {
        if let Some(entry) = staged.get(&nid) {
            check_wait_target_cap(entry.waiting.len())?;
        }
    }
    for nid in check_attn {
        if let Some(entry) = staged.get(&nid) {
            if let Err(err) = entry.validate_attention() {
                let can_defer_store_attention = !is_store
                    && !is_human_principal(caller)
                    && !put_node_ids.contains(&nid)
                    && !added_attn_ids.contains(&nid)
                    && !removed_inbox_ids.contains(&nid)
                    && removed_human_wait_ids.contains(&nid)
                    && wait_resolved_ids.contains(&nid)
                    && initial_had_human_wait.get(&nid).copied().unwrap_or(false)
                    && !entry.waiting.iter().any(|t| is_human_wait_tag(t))
                    && entry.has_single_valid_non_stalled_attention()
                    && all_attention_tags_store_sourced(&nid, &entry.attention, state).await?;
                if !can_defer_store_attention {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

/// Returns `true` if `tag` lies in the managed `waiting:` namespace (accounting for
/// leading whitespace and `-` characters stripped by [`normalize_tag`]).
pub fn is_waiting_tag(tag: &str) -> bool {
    tag.trim_start_matches(|c: char| c.is_whitespace() || c == '-')
        .to_ascii_lowercase()
        .starts_with(WAITING_TAG_PREFIX)
}

/// Returns `true` if `tag` lies in the managed `attention:` namespace.
pub fn is_attention_tag(tag: &str) -> bool {
    tag.trim_start_matches(|c: char| c.is_whitespace() || c == '-')
        .to_ascii_lowercase()
        .starts_with(ATTENTION_TAG_PREFIX)
}

/// Converts a canonical `waiting:<target>` tag to its typed Store actor [`Handle`]
/// (`human:<id>`, `agent:<id>`, `role:<name>`), returning `None` for `external:<label>`.
pub fn wait_tag_to_actor_handle(tag: &str) -> Option<Handle> {
    let wt = WaitTarget::from_tag(tag).ok()?;
    match wt.kind() {
        WaitTargetKind::Human => Some(Handle::Human(wt.id().to_string())),
        WaitTargetKind::Agent => Some(Handle::Agent(wt.id().to_string())),
        WaitTargetKind::Role => Some(Handle::Role(wt.id().to_string())),
        WaitTargetKind::External => None,
    }
}

/// Returns `true` when `tag` is a human-directed wait (`waiting:human:<id>`,
/// `waiting:role:human`, `waiting:role:owner`, or `waiting:role:admin`).
pub fn is_human_wait_tag(tag: &str) -> bool {
    let Ok(wt) = WaitTarget::from_tag(tag) else {
        return false;
    };
    matches!(wt.kind(), WaitTargetKind::Human)
        || (matches!(wt.kind(), WaitTargetKind::Role)
            && matches!(wt.id(), "human" | "owner" | "admin"))
}

/// Returns `true` when `tag` addresses `human_principal` (or any human if `human_principal` is `None`).
pub fn is_human_wait_tag_for(tag: &str, human_principal: Option<&str>) -> bool {
    let Ok(wt) = WaitTarget::from_tag(tag) else {
        return false;
    };
    match wt.kind() {
        WaitTargetKind::Human => match human_principal {
            Some(hp) => wt.as_target_string().eq_ignore_ascii_case(hp.trim()),
            None => true,
        },
        WaitTargetKind::Role => match human_principal {
            Some(_) => wt.id() == "human",
            None => matches!(wt.id(), "human" | "owner" | "admin"),
        },
        WaitTargetKind::Agent | WaitTargetKind::External => false,
    }
}

/// Returns `true` if `node` is a `task` listing at least one human reviewer (`human:<id>`,
/// `role:human`, or bare `human`) in `body.reviewers`.
pub fn task_has_human_reviewer(node: &Node) -> bool {
    node.body
        .get("reviewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .any(|r| {
            is_human_principal(r)
                || r.eq_ignore_ascii_case("human")
                || r.eq_ignore_ascii_case("role:human")
        })
}

/// Returns `true` if `node` carries an explicit typed stalled or escalation marker.
pub fn node_is_stalled(node: &Node) -> bool {
    node.has_tag(AttentionReason::Stalled.tag_str())
        || node.has_tag("status:stalled")
        || node.body.get("stalled").and_then(Value::as_bool) == Some(true)
        || node
            .body
            .get("escalation")
            .is_some_and(|v| !v.is_null() && v.as_bool() != Some(false))
}

fn node_has_decision_marker(node: &Node) -> bool {
    node.has_tag("decision")
        || node.has_tag("status:needs_decision")
        || node.body.get("decision").is_some_and(Value::is_object)
        || node
            .body
            .get("needs_decision")
            .is_some_and(|v| v.as_bool() == Some(true) || v.is_object())
}

/// Infers the default [`AttentionReason`] for a node known to be waiting on a human.
pub fn infer_default_human_attention(node: &Node) -> AttentionReason {
    if node_is_stalled(node) {
        return AttentionReason::Stalled;
    }
    if let Ok(Some(explicit)) = AttentionReason::from_tags(&node.tags) {
        return explicit;
    }
    if is_inbox_or_digest(&node.tags) {
        let body_kind = non_empty_str(&node.body, "kind");
        if node.has_tag("review")
            || node.has_tag("review_request")
            || matches!(body_kind, Some("review" | "review_request"))
        {
            return AttentionReason::Review;
        }
        if node.has_tag("digest") || body_kind == Some("digest") {
            return AttentionReason::Triage;
        }
        return AttentionReason::Decision;
    }
    if node.has_tag("task") {
        if node_has_decision_marker(node) {
            return AttentionReason::Decision;
        }
        if node.has_tag("status:in_review") && task_has_human_reviewer(node) {
            return AttentionReason::Review;
        }
        return AttentionReason::Decision;
    }
    if node.has_tag("goal") || node.has_tag("status:waiting_on_human") {
        return AttentionReason::Decision;
    }
    if node.has_tag("feedback") {
        return AttentionReason::Triage;
    }
    if node_has_decision_marker(node) {
        return AttentionReason::Decision;
    }
    if node.has_tag("review")
        || node.has_tag("status:in_review")
        || is_diff_review_entity_node(node)
    {
        return AttentionReason::Review;
    }
    AttentionReason::Triage
}

/// Classifies `node` into one of the 4 canonical human `Needs You` [`AttentionReason`] buckets,
/// or `None` when `node` does not require human attention (including terminal/deleted nodes and
/// autonomous agent/role handoffs such as `status:in_review` tasks with only `waiting:role:reviewer`
/// or `waiting:agent:*` targets and no explicit stalled escalation).
pub fn classify_human_attention(node: &Node) -> Option<AttentionReason> {
    classify_human_attention_for(node, None)
}

/// Same as [`classify_human_attention`], optionally scoped to a specific `human:<id>` principal.
pub fn classify_human_attention_for(
    node: &Node,
    human_principal: Option<&str>,
) -> Option<AttentionReason> {
    if node.deleted || node_should_clear_waits(&node.tags, &node.body) {
        return None;
    }
    if (node.has_tag("task") || node.has_tag("goal")) && is_inactive_work_node(node) {
        return None;
    }
    let has_any_wait = node.tags.iter().any(|t| WaitTarget::from_tag(t).is_ok());
    let has_human_wait = node
        .tags
        .iter()
        .any(|t| is_human_wait_tag_for(t, human_principal));
    let stalled = node_is_stalled(node);
    if stalled && (has_any_wait || node.has_tag(AttentionReason::Stalled.tag_str())) {
        return Some(AttentionReason::Stalled);
    }
    if !has_human_wait {
        return None;
    }
    if let Ok(Some(explicit)) = AttentionReason::from_tags(&node.tags) {
        return Some(explicit);
    }
    Some(infer_default_human_attention(node))
}

pub(crate) fn plan_attention_tag_ops(
    node: &Node,
    actor: &str,
    requested: Option<AttentionReason>,
    remaining_has_human: bool,
    remaining_empty: bool,
) -> Vec<CommitOp> {
    plan_attention_tag_ops_with_skip(
        node,
        actor,
        requested,
        remaining_has_human,
        remaining_empty,
        &BTreeSet::new(),
    )
}

fn plan_attention_tag_ops_with_skip(
    node: &Node,
    actor: &str,
    requested: Option<AttentionReason>,
    remaining_has_human: bool,
    remaining_empty: bool,
    skip_remove: &BTreeSet<String>,
) -> Vec<CommitOp> {
    let existing: BTreeSet<String> = node
        .tags
        .iter()
        .filter(|t| is_attention_tag(t))
        .cloned()
        .collect();
    let existing_reason = AttentionReason::from_tags(&node.tags).ok().flatten();
    let desired_reason = if let Some(req) = requested {
        (remaining_has_human || req == AttentionReason::Stalled).then_some(req)
    } else if remaining_has_human {
        Some(existing_reason.unwrap_or_else(|| infer_default_human_attention(node)))
    } else if remaining_empty {
        None
    } else {
        existing_reason.filter(|r| *r == AttentionReason::Stalled)
    };
    let mut desired = BTreeSet::new();
    if let Some(r) = desired_reason {
        desired.insert(r.to_tag());
    }
    let removed: Vec<String> = existing
        .difference(&desired)
        .filter(|t| !skip_remove.contains(*t))
        .cloned()
        .collect();
    let added: Vec<String> = desired.difference(&existing).cloned().collect();
    let mut ops = Vec::new();
    if !removed.is_empty() {
        ops.push(CommitOp::RemoveTags {
            id: node.id.clone(),
            tags: removed,
            actor: actor.to_string(),
        });
    }
    if !added.is_empty() {
        ops.push(CommitOp::AddTags {
            id: node.id.clone(),
            tags: added,
            actor: actor.to_string(),
        });
    }
    ops
}

pub(crate) fn is_inbox_or_digest(tags: &[String]) -> bool {
    tags.iter().any(|t| t == "inbox" || t == "digest")
}

/// Returns `true` if `status` is one of the canonical terminal wait statuses.
pub fn is_terminal_wait_status(status: &str) -> bool {
    let s = status.trim().to_ascii_lowercase();
    TERMINAL_WAIT_STATUSES.contains(&s.as_str())
}

/// Returns `true` if a node with `tags` and `body` is a terminal task, goal,
/// feedback, or request/inbox/digest node whose leftover `waiting:*` tags must clear.
pub fn node_should_clear_waits(tags: &[String], body: &Value) -> bool {
    let is_auto_clear = tags.iter().any(|t| AUTO_CLEAR_NODE_TAGS.contains(&t.as_str()));
    if !is_auto_clear {
        return false;
    }
    let is_inbox = is_inbox_or_digest(tags);
    let is_goal = tags.iter().any(|t| t == "goal");
    let is_diff_comment = tags.iter().any(|t| t == DIFF_COMMENT_TAG);
    let is_diff_review = tags.iter().any(|t| t == DIFF_REVIEW_TAG);
    let matches_terminal = |raw: &str| {
        let s = raw.trim().to_ascii_lowercase();
        TERMINAL_WAIT_STATUSES.contains(&s.as_str())
            || (is_goal && matches!(s.as_str(), "shipped" | "canceled"))
            || (is_inbox && TERMINAL_INBOX_STATUSES.contains(&s.as_str()))
            || (is_diff_comment && s == "resolved")
    };
    statuses_of(tags, body).iter().any(|s| matches_terminal(s))
        || ((is_inbox || is_diff_comment || is_diff_review)
            && body.get("status").and_then(Value::as_str).is_some_and(matches_terminal))
}

fn terminal_clear_reason(tags: &[String], body: &Value) -> &'static str {
    if is_inbox_or_digest(tags) {
        let pick = |raw: &str| -> Option<&'static str> {
            let s = raw.trim().to_ascii_lowercase();
            if s == "canceled" {
                return Some(WAIT_REASON_CLOSED);
            }
            TERMINAL_INBOX_STATUSES.iter().copied().find(|&cand| cand == s)
        };
        if let Some(r) = body.get("status").and_then(Value::as_str).and_then(pick) {
            return r;
        }
        for st in statuses_of(tags, body) {
            if let Some(r) = pick(&st) {
                return r;
            }
        }
    }
    if tags.iter().any(|t| t == DIFF_COMMENT_TAG)
        && (body
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("resolved"))
            || statuses_of(tags, body).iter().any(|s| s.eq_ignore_ascii_case("resolved")))
    {
        return "resolved";
    }
    WAIT_REASON_CLOSED
}

/// Parses and deduplicates a slice of raw target strings into canonical `waiting:<target>` tags.
pub fn parse_waiting_tags(raw: &[String]) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for item in raw {
        out.insert(WaitTarget::parse(item)?.to_tag());
    }
    if out.len() > MAX_WAIT_TARGETS_PER_NODE {
        return Err(format!(
            "too many waiting targets ({} > {MAX_WAIT_TARGETS_PER_NODE})",
            out.len()
        ));
    }
    Ok(out)
}

/// Collects all existing `waiting:*` tags from `tags` in sorted order.
pub fn collect_waiting_tags(tags: &[String]) -> BTreeSet<String> {
    tags.iter().filter(|t| is_waiting_tag(t)).cloned().collect()
}

/// Decodes all canonical `waiting:*` tags from `tags` into sorted, deduplicated [`WaitTarget`]s.
pub fn collect_wait_targets(tags: &[String]) -> Vec<WaitTarget> {
    tags.iter()
        .filter(|t| is_waiting_tag(t))
        .filter_map(|t| WaitTarget::from_tag(t).ok())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Projects canonical `waiting:*` tags into sorted, deduplicated [`WaitTargetView`]s.
pub fn project_waiting_on(tags: &[String]) -> Vec<WaitTargetView> {
    collect_wait_targets(tags).into_iter().map(WaitTargetView::from).collect()
}

/// Projects canonical `waiting:*` tags with optional `since_ms` from `node_tag_index` entries.
pub fn project_waiting_on_with_entries(
    node_id: &str,
    tags: &[String],
    entries: &[NodeTagEntry],
) -> Vec<WaitTargetView> {
    collect_wait_targets(tags)
        .into_iter()
        .map(|target| {
            let tag = target.to_tag();
            let since_ms =
                entries.iter().find(|e| e.node_id == node_id && e.tag == tag).map(|e| e.created_at);
            WaitTargetView::from_target(target, since_ms)
        })
        .collect()
}

/// Projects already-parsed [`WaitTarget`]s into [`WaitTargetView`]s.
pub fn project_wait_targets(targets: &[WaitTarget]) -> Vec<WaitTargetView> {
    targets.iter().map(WaitTargetView::from).collect()
}

/// Canonical store-wide human escalation target on `TenancyMode::MultiUser` stores when no
/// specific initiating/assigned `human:<id>` exists.
pub const MULTI_USER_FALLBACK_WAIT_TARGET: &str = "role:owner";
/// Canonical tag form of [`MULTI_USER_FALLBACK_WAIT_TARGET`].
pub const MULTI_USER_FALLBACK_WAIT_TAG: &str = "waiting:role:owner";
/// Canonical tag form of `role:admin` waits on `TenancyMode::MultiUser` stores.
pub const MULTI_USER_ADMIN_WAIT_TAG: &str = "waiting:role:admin";

/// Returns `true` when `w` is a human-directed wait (`human:<id>`, `role:human`, `role:owner`,
/// or `role:admin`).
pub fn is_human_wait_view(w: &WaitTargetView) -> bool {
    w.kind == WaitTargetKind::Human
        || (w.kind == WaitTargetKind::Role && matches!(w.id.as_str(), "human" | "owner" | "admin"))
}

pub(crate) fn is_human_or_privileged_role_target(t: &WaitTarget) -> bool {
    t.kind() == WaitTargetKind::Human
        || (t.kind() == WaitTargetKind::Role && matches!(t.id(), "owner" | "admin"))
}

/// Parses an explicitly qualified `human:<id>`, `role:owner`, or `role:admin` wait target
/// (never coercing bare agent IDs such as `"lead"` or `"worker1"` into `human:*`).
pub(crate) fn parse_explicit_human_or_role_target(raw: &str) -> Option<WaitTarget> {
    let low = raw.trim().to_ascii_lowercase();
    WaitTarget::parse(&low).ok().filter(is_human_or_privileged_role_target)
}

/// Extracts the first explicitly qualified `human:<id>`, `role:owner`, or `role:admin` target
/// from `val`'s `decider` (or `decision.decider`), `initiating_principal`, `initiator`, `to`, or
/// `assigned_to` fields (accepting either a string or an array of strings). Skips
/// [`DEFAULT_HUMAN_PRINCIPAL`] when `multi_user` is `true`.
pub(crate) fn extract_explicit_human_target_from_body(
    val: &Value,
    multi_user: bool,
) -> Option<WaitTarget> {
    let parse = |raw: &str| {
        parse_explicit_human_or_role_target(raw)
            .filter(|t| !multi_user || t.as_target_string() != DEFAULT_HUMAN_PRINCIPAL)
    };
    if let Some(raw) = val.pointer("/decision/decider").and_then(Value::as_str) {
        if let Some(t) = parse(raw) {
            return Some(t);
        }
    }
    for key in ["decider", "initiating_principal", "initiator", "to", "assigned_to"] {
        if let Some(raw) = non_empty_str(val, key) {
            if let Some(t) = parse(raw) {
                return Some(t);
            }
        }
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            for raw in arr.iter().filter_map(Value::as_str) {
                if let Some(t) = parse(raw) {
                    return Some(t);
                }
            }
        }
    }
    None
}

/// Returns `true` when `cfg_path` declares `[plugins.rbac.tenancy]` with `mode = "multi_user"`
/// (enforced regardless of `[plugins.rbac].enabled`). Fails closed to `true` when an existing
/// config file cannot be parsed so callers never silently fall back to `human:owner`.
pub fn is_multi_user_config_path(cfg_path: Option<&std::path::Path>) -> bool {
    let Some(p) = cfg_path.filter(|p| p.exists()) else {
        return false;
    };
    let root = match crate::local_io::load_config_json(p) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[swarm] failed to parse config {} for tenancy check: {e}", p.display());
            return true;
        }
    };
    let entry = match impromptu_core::plugin::resolve_named_plugin_group(
        root.as_object(),
        "store",
        "rbac",
        true,
        None,
        None,
    ) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("[swarm] failed to resolve [plugins.rbac] in {}: {e}", p.display());
            return true;
        }
    };
    entry
        .config
        .pointer("/tenancy/mode")
        .and_then(Value::as_str)
        .is_some_and(|m| m.trim().eq_ignore_ascii_case("multi_user"))
}

fn policy_rbac_multi_user(body: &Value) -> Option<bool> {
    let mode = body
        .pointer("/tenancy/mode")
        .or_else(|| body.get("mode"))
        .and_then(Value::as_str)?
        .trim();
    if mode.eq_ignore_ascii_case("multi_user") {
        Some(true)
    } else if mode.eq_ignore_ascii_case("single_user") {
        Some(false)
    } else {
        None
    }
}

fn human_actor_nodes_indicate_multi_user(humans: &[Node]) -> bool {
    let mut non_default = BTreeSet::new();
    for n in humans {
        if n.deleted {
            continue;
        }
        if n.id.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return false;
        }
        if is_human_principal(&n.id) {
            non_default.insert(n.id.trim().to_ascii_lowercase());
        }
    }
    non_default.len() >= 2
}

/// Returns `true` when `store` exhibits multi-user tenancy (a persisted `policy:rbac` node
/// declaring `multi_user`, or multiple distinct concrete `human:<id>` actors without a solo
/// `human:owner` actor when `policy:rbac` does not declare `single_user`).
pub fn is_multi_user_store(store: &dyn StoreBackend) -> bool {
    if let Some(mu) = store
        .node_get("policy:rbac")
        .ok()
        .flatten()
        .filter(|n| !n.deleted)
        .and_then(|n| policy_rbac_multi_user(&n.body))
    {
        return mu;
    }
    store
        .node_query(impromptu_core::state::NodeQuery {
            tags: vec![TAG_ACTOR.into(), TAG_HUMAN.into()],
            limit: Some(64),
            ..Default::default()
        })
        .ok()
        .is_some_and(|rows| human_actor_nodes_indicate_multi_user(&rows))
}

pub(crate) async fn is_multi_user_state(sf: &StateFn) -> bool {
    if let Ok(Some(n)) = read_node(sf, "policy:rbac").await {
        if !n.deleted {
            if let Some(mu) = policy_rbac_multi_user(&n.body) {
                return mu;
            }
        }
    }
    crate::store_util::read_nodes(sf, "nodes?tags=actor,human&limit=64")
        .await
        .ok()
        .is_some_and(|rows| human_actor_nodes_indicate_multi_user(&rows))
}

/// Resolves the default human wait target for `node_id` when no explicit decider is supplied:
/// preserves [`DEFAULT_HUMAN_PRINCIPAL`] on `SingleUser` stores, and on `MultiUser` stores
/// resolves the node's explicit/initiating/origin human (or `role:owner`).
pub fn resolve_default_decision_wait_target(
    store: &dyn StoreBackend,
    node_id: &str,
) -> Result<WaitTarget, String> {
    if !is_multi_user_store(store) {
        return WaitTarget::parse(DEFAULT_HUMAN_PRINCIPAL);
    }
    let Some(node) = store.node_get(node_id).ok().flatten().filter(|n| !n.deleted) else {
        return WaitTarget::parse(MULTI_USER_FALLBACK_WAIT_TARGET);
    };
    let not_default = |t: &WaitTarget| t.as_target_string() != DEFAULT_HUMAN_PRINCIPAL;
    if let Some(t) = extract_explicit_human_target_from_body(&node.body, true) {
        return Ok(t);
    }
    for e in store.edge_list_kind(Some(&node.id), None, Some(EDGE_KIND_ASSIGNED_TO)).unwrap_or_default() {
        if let Some(t) = parse_explicit_human_or_role_target(&e.dst).filter(not_default) {
            return Ok(t);
        }
    }
    let orig_human = |orig: &Node| {
        parse_explicit_human_or_role_target(&orig.owner)
            .filter(not_default)
            .or_else(|| {
                non_empty_str(&orig.body, "author")
                    .and_then(parse_explicit_human_or_role_target)
                    .filter(not_default)
            })
    };
    for key in ["origin_message_id", "origin_thread_id", "thread_id"] {
        if let Some(id) = non_empty_str(&node.body, key).and_then(strip_node_handle) {
            if id != node.id {
                if let Some(t) = store
                    .node_get(&id)
                    .ok()
                    .flatten()
                    .filter(|n| !n.deleted)
                    .and_then(|n| orig_human(&n))
                {
                    return Ok(t);
                }
            }
        }
    }
    for e in store.edge_list_kind(Some(&node.id), None, Some(EDGE_KIND_DERIVED_FROM)).unwrap_or_default() {
        if let Some(id) = strip_node_handle(&e.dst) {
            if let Some(t) = store
                .node_get(&id)
                .ok()
                .flatten()
                .filter(|n| !n.deleted)
                .and_then(|n| orig_human(&n))
            {
                return Ok(t);
            }
        }
    }
    match parse_explicit_human_or_role_target(&node.owner).filter(not_default) {
        Some(t) => Ok(t),
        None => WaitTarget::parse(MULTI_USER_FALLBACK_WAIT_TARGET),
    }
}

/// Derives canonical human/owner wait tags from event/inbox `handles` via [`WaitTarget`],
/// falling back to `fallback_target` (when valid), or `waiting:role:owner` when `multi_user` is
/// `true`, or [`DEFAULT_HUMAN_PRINCIPAL`] in `SingleUser` mode.
pub fn waiting_human_tags_for_handles_with_fallback(
    handles: &[String],
    fallback_target: Option<&str>,
    multi_user: bool,
) -> BTreeSet<String> {
    let mut tags: BTreeSet<String> = handles
        .iter()
        .filter_map(|h| parse_explicit_human_or_role_target(h).map(|t| t.to_tag()))
        .collect();
    if tags.is_empty() {
        if let Some(target) = fallback_target
            .and_then(parse_explicit_human_or_role_target)
            .filter(|t| !multi_user || t.as_target_string() != DEFAULT_HUMAN_PRINCIPAL)
        {
            tags.insert(target.to_tag());
        }
    }
    if tags.is_empty() {
        let default_raw = if multi_user {
            MULTI_USER_FALLBACK_WAIT_TARGET
        } else {
            DEFAULT_HUMAN_PRINCIPAL
        };
        if let Ok(default_target) = WaitTarget::parse(default_raw) {
            tags.insert(default_target.to_tag());
        }
    }
    tags
}

/// Derives canonical `waiting:human:<id>` tags from event/inbox `handles` via [`WaitTarget`],
/// defaulting to [`DEFAULT_HUMAN_PRINCIPAL`] when no valid `human:<id>` handle is supplied.
pub fn waiting_human_tags_for_handles(handles: &[String]) -> BTreeSet<String> {
    waiting_human_tags_for_handles_with_fallback(handles, None, false)
}

/// Converts a canonical `waiting:<target>` tag to its `<target>` string.
pub fn target_from_waiting_tag(tag: &str) -> &str {
    tag.strip_prefix(WAITING_TAG_PREFIX).unwrap_or(tag)
}

/// Best-effort conversion of an actor principal/handle (e.g. `agent:rev1`, `human:owner`,
/// `role:reviewer`, or bare `rev1`) into a canonical [`WaitTarget`].
pub fn wait_target_for_actor(raw: &str) -> Option<WaitTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_store_principal(trimmed) {
        return None;
    }
    if trimmed.contains(':') {
        WaitTarget::parse(&trimmed.to_ascii_lowercase()).ok()
    } else {
        WaitTarget::parse(&format!("agent:{}", trimmed.to_ascii_lowercase())).ok()
    }
}

/// Validates an optional single-line reason string.
pub fn validate_wait_reason(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.len() > MAX_WAIT_REASON_LEN {
        return Err(format!("wait reason must be <= {MAX_WAIT_REASON_LEN} bytes"));
    }
    if s.chars().any(char::is_control) {
        return Err("wait reason must be a single line without control characters".into());
    }
    Ok(Some(s.to_string()))
}

/// Computed delta between current and desired `waiting:*` tags on a node.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WaitTagDelta {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub remaining: Vec<String>,
}

impl WaitTagDelta {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }

    pub fn from_sets(current: &BTreeSet<String>, desired: &BTreeSet<String>) -> Result<Self, String> {
        if desired.len() > MAX_WAIT_TARGETS_PER_NODE {
            return Err(format!(
                "too many waiting targets ({} > {MAX_WAIT_TARGETS_PER_NODE})",
                desired.len()
            ));
        }
        Ok(Self {
            added: desired.difference(current).cloned().collect(),
            removed: current.difference(desired).cloned().collect(),
            remaining: desired.iter().cloned().collect(),
        })
    }

    fn strip_waiting_and_stranded_attention(&self, tags: &mut Vec<String>) {
        let drop_human_attn = self.removed.iter().any(|t| is_human_wait_tag(t))
            && !self.remaining.iter().any(|t| is_human_wait_tag(t));
        let drop_stalled = drop_human_attn && self.remaining.is_empty();
        tags.retain(|t| {
            if is_waiting_tag(t) {
                return false;
            }
            if drop_human_attn && is_attention_tag(t) {
                return !drop_stalled
                    && t.trim().eq_ignore_ascii_case(AttentionReason::Stalled.tag_str());
            }
            true
        });
    }

    /// Replaces all `waiting:*` tags in `tags` with `self.remaining`, stripping any stranded
    /// `attention:*` tags when the last human wait is removed and keeping other tags intact.
    pub fn apply_to_tags(&self, tags: &mut Vec<String>) {
        self.strip_waiting_and_stranded_attention(tags);
        for t in &self.remaining {
            tags.push(t.clone());
        }
    }

    /// Applies this delta to a `PutNode` tag list while preserving `actor` as the
    /// `node_tag_index.source` for newly added `waiting:*` tags and stripping any stranded
    /// `attention:*` tags when the last human wait is removed.
    ///
    /// Because `PutNode` stamps `node_tag_index.source` from `owner`, when
    /// `node_owner != actor` newly added tags are returned as a trailing
    /// `CommitOp::AddTags` stamped with `actor` instead of being folded into `tags`.
    pub fn apply_to_put_node(
        &self,
        tags: &mut Vec<String>,
        node_id: &str,
        node_owner: &str,
        actor: &str,
    ) -> Option<CommitOp> {
        self.strip_waiting_and_stranded_attention(tags);
        if self.added.is_empty() || node_owner == actor {
            tags.extend(self.remaining.iter().cloned());
            return None;
        }
        for t in &self.remaining {
            if !self.added.contains(t) {
                tags.push(t.clone());
            }
        }
        Some(CommitOp::AddTags {
            id: node_id.to_string(),
            tags: self.added.clone(),
            actor: actor.to_string(),
        })
    }

    /// Builds `AddTags` / `RemoveTags` ops touching `waiting:*` tags and clearing any stranded
    /// `attention:*` tags when the last human wait is removed.
    pub fn tag_ops(&self, node_id: &str, actor: &str) -> Vec<CommitOp> {
        self.tag_ops_preserving_stalled(node_id, actor, false)
    }

    fn tag_ops_preserving_stalled(
        &self,
        node_id: &str,
        actor: &str,
        preserve_stalled: bool,
    ) -> Vec<CommitOp> {
        self.tag_ops_preserving_stalled_with_skip(
            node_id,
            actor,
            preserve_stalled,
            &BTreeSet::new(),
        )
    }

    fn tag_ops_preserving_stalled_with_skip(
        &self,
        node_id: &str,
        actor: &str,
        preserve_stalled: bool,
        skip_attention_remove: &BTreeSet<String>,
    ) -> Vec<CommitOp> {
        let mut ops = Vec::new();
        if !self.removed.is_empty() {
            let mut to_remove = self.removed.clone();
            if self.removed.iter().any(|t| is_human_wait_tag(t))
                && !self.remaining.iter().any(|t| is_human_wait_tag(t))
            {
                for r in [AttentionReason::Decision, AttentionReason::Review, AttentionReason::Triage]
                {
                    let tag = r.to_tag();
                    if !skip_attention_remove.contains(&tag) {
                        to_remove.push(tag);
                    }
                }
                if self.remaining.is_empty() && !preserve_stalled {
                    let tag = AttentionReason::Stalled.to_tag();
                    if !skip_attention_remove.contains(&tag) {
                        to_remove.push(tag);
                    }
                }
            }
            ops.push(CommitOp::RemoveTags {
                id: node_id.to_string(),
                tags: to_remove,
                actor: actor.to_string(),
            });
        }
        if !self.added.is_empty() {
            ops.push(CommitOp::AddTags {
                id: node_id.to_string(),
                tags: self.added.clone(),
                actor: actor.to_string(),
            });
        }
        ops
    }

    /// Builds typed [`AwaitsEdge`] (`kind = "awaits"`) `DeleteEdge` / `PutEdge` ops mirroring every
    /// non-external [`WaitTarget`] added or removed by this delta. External targets
    /// (`waiting:external:*`) are not Store actors and remain tag-only.
    pub fn edge_ops(&self, node_id: &str, actor: &str) -> Vec<CommitOp> {
        self.edge_ops_inner(node_id, actor, true)
    }

    fn edge_ops_inner(&self, node_id: &str, actor: &str, emit_puts: bool) -> Vec<CommitOp> {
        let mut ops = Vec::new();
        for tag in &self.removed {
            if let Some(dst) = wait_tag_to_actor_handle(tag) {
                ops.push(CommitOp::DeleteEdge {
                    actor: actor.to_string(),
                    src: node_id.to_string(),
                    dst,
                    kind: Some(EDGE_KIND_AWAITS.to_string()),
                });
            }
        }
        if emit_puts {
            for tag in &self.added {
                if let Some(dst) = wait_tag_to_actor_handle(tag) {
                    if let Ok(op) = CommitOp::put_typed_edge::<AwaitsEdge>(actor, node_id, dst) {
                        ops.push(op);
                    }
                }
            }
        }
        ops
    }

    /// Builds paired `wait.resolved` and `wait.opened` [`CommitOp::EmitEvent`] ops.
    pub fn event_ops(&self, ctx: &WaitEventCtx<'_>) -> Vec<CommitOp> {
        self.event_ops_with_attention(ctx, None)
    }

    /// Builds paired [`AwaitsEdge`] mutations and `wait.resolved` / `wait.opened`
    /// [`CommitOp::EmitEvent`] ops, attaching canonical `attention_reason` onto human-targeted
    /// (or `Stalled`) `wait.opened` events while never tagging autonomous agent/role handoffs with
    /// non-`Stalled` human attention buckets.
    pub fn event_ops_with_attention(
        &self,
        ctx: &WaitEventCtx<'_>,
        attention_reason: Option<AttentionReason>,
    ) -> Vec<CommitOp> {
        self.event_ops_inner(ctx, attention_reason, true)
    }

    pub(crate) fn event_ops_inner(
        &self,
        ctx: &WaitEventCtx<'_>,
        attention_reason: Option<AttentionReason>,
        emit_put_edges: bool,
    ) -> Vec<CommitOp> {
        let mut ops = self.edge_ops_inner(ctx.node_id, ctx.actor, emit_put_edges);
        ops.reserve(self.removed.len() + self.added.len());
        for tag in &self.removed {
            let target = target_from_waiting_tag(tag);
            let kind = target.split_once(':').map(|(k, _)| k).unwrap_or("unknown");
            let mut payload = Map::new();
            payload.insert("node_id".into(), json!(ctx.node_id));
            payload.insert("tag".into(), json!(tag));
            payload.insert("wait_target".into(), json!(target));
            payload.insert("target_kind".into(), json!(kind));
            payload.insert(
                "resolved_by".into(),
                json!(ctx.resolved_by.unwrap_or(ctx.actor)),
            );
            payload.insert(
                "reason".into(),
                json!(ctx.resolve_reason.unwrap_or(WAIT_REASON_CLEARED)),
            );
            if let Some(req) = ctx
                .tag_sources
                .and_then(|m| m.get(tag))
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty() && !is_store_principal(s))
                .or_else(|| {
                    ctx.fallback_requester
                        .filter(|s| !s.trim().is_empty() && !is_store_principal(s))
                })
            {
                payload.insert("requester".into(), json!(req));
            }
            if attention_reason == Some(AttentionReason::Stalled) {
                payload.insert(
                    "attention_reason".into(),
                    json!(AttentionReason::Stalled.as_str()),
                );
            }
            if ctx.wake_via_lifecycle {
                payload.insert("wake_via_lifecycle".into(), json!(true));
            }
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_WAIT_RESOLVED.to_string(),
                target: ctx.node_id.to_string(),
                actor: ctx.actor.to_string(),
                payload: Value::Object(payload),
            });
        }
        for tag in &self.added {
            let target = target_from_waiting_tag(tag);
            let kind = target.split_once(':').map(|(k, _)| k).unwrap_or("unknown");
            let mut payload = Map::new();
            payload.insert("node_id".into(), json!(ctx.node_id));
            payload.insert("tag".into(), json!(tag));
            payload.insert("wait_target".into(), json!(target));
            payload.insert("target_kind".into(), json!(kind));
            let requester = if is_store_principal(ctx.actor) {
                ctx.fallback_requester
                    .filter(|s| !s.trim().is_empty() && !is_store_principal(s))
                    .unwrap_or(ctx.actor)
            } else {
                ctx.actor
            };
            payload.insert("requester".into(), json!(requester));
            if let Some(reason) = ctx.open_reason {
                payload.insert("reason".into(), json!(reason));
            }
            if let Some(attn) = attention_reason {
                if is_human_wait_tag(tag) || attn == AttentionReason::Stalled {
                    payload.insert("attention_reason".into(), json!(attn.as_str()));
                }
            }
            if ctx.wake_via_lifecycle {
                payload.insert("wake_via_lifecycle".into(), json!(true));
            }
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_WAIT_OPENED.to_string(),
                target: ctx.node_id.to_string(),
                actor: ctx.actor.to_string(),
                payload: Value::Object(payload),
            });
        }
        ops
    }
}

/// Metadata passed when emitting paired `wait.opened` / `wait.resolved` events.
pub struct WaitEventCtx<'a> {
    pub node_id: &'a str,
    pub actor: &'a str,
    /// Optional initiating principal recorded as `resolved_by` when `actor` is `store`
    /// (e.g. terminal-status auto-clear hook), preserving self-wake suppression.
    pub resolved_by: Option<&'a str>,
    pub open_reason: Option<&'a str>,
    pub resolve_reason: Option<&'a str>,
    pub tag_sources: Option<&'a BTreeMap<String, String>>,
    pub fallback_requester: Option<&'a str>,
    /// Set by automatic review-lifecycle transitions whose dedicated `WakeRouter` signal
    /// (`review_requested`, `task.approved`, `review.changes_requested`) already dispatches
    /// the wake, preventing duplicate `wake.deliver` events while still recording `wait.*`.
    pub wake_via_lifecycle: bool,
}

/// Reads durable `waiting:*` tag -> `source` principal entries from `node_tag_index`.
pub fn load_waiting_tag_sources(store: &dyn StoreBackend, node_id: &str) -> BTreeMap<String, String> {
    load_wait_and_attention_tag_sources(store, node_id).0
}

fn load_wait_and_attention_tag_sources(
    store: &dyn StoreBackend,
    node_id: &str,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut wait_map = BTreeMap::new();
    let mut attn_map = BTreeMap::new();
    if let Ok(entries) = node_tag_entries_backend(store, Some(node_id), None, None) {
        for entry in entries {
            if entry.source.trim().is_empty() {
                continue;
            }
            if is_waiting_tag(&entry.tag) {
                wait_map.insert(entry.tag, entry.source);
            } else if is_attention_tag(&entry.tag) {
                attn_map.insert(entry.tag, entry.source);
            }
        }
    }
    (wait_map, attn_map)
}

fn can_caller_remove_attention_tag(
    store: &dyn StoreBackend,
    actor: &str,
    node_id: &str,
    tag: &str,
    attn_sources: &BTreeMap<String, String>,
) -> Result<bool, String> {
    let prefixes = crate::store_rules::backend_mutable_tag_prefixes(store);
    can_caller_remove_attention_tag_with_prefixes(
        &prefixes,
        actor,
        false,
        node_id,
        tag,
        attn_sources,
    )
}

pub(crate) fn can_caller_remove_attention_tag_with_prefixes(
    mutable_tag_prefixes: &[String],
    actor: &str,
    untrusted: bool,
    node_id: &str,
    tag: &str,
    attn_sources: &BTreeMap<String, String>,
) -> Result<bool, String> {
    if is_store_principal(actor) || (!untrusted && is_human_principal(actor)) {
        return Ok(true);
    }
    let Some(src) = attn_sources.get(tag) else {
        return Ok(true);
    };
    if is_human_principal(src) {
        return Err(format!(
            "caller '{actor}' cannot clear privileged attention tag '{tag}' placed by '{src}' on '{node_id}'"
        ));
    }
    if is_store_principal(src) {
        let clean = tag.trim().to_ascii_lowercase();
        let mutable = mutable_tag_prefixes
            .iter()
            .any(|p| !p.is_empty() && clean.starts_with(&p.to_ascii_lowercase()));
        return Ok(mutable);
    }
    Ok(true)
}

/// Extracts the best non-`store` requester/author/owner principal from a node.
pub fn node_wait_requester(node: &Node) -> Option<String> {
    for key in ["requester", "requested_by", "principal", "agent", "created_by", "author"] {
        if let Some(raw) = node.body.get(key).and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !is_store_principal(trimmed) {
                return Some(trimmed.to_string());
            }
        }
    }
    let owner = node.owner.trim();
    (!owner.is_empty() && !is_store_principal(owner)).then(|| owner.to_string())
}

/// Arguments for [`set_waiting_on`] and the `set_waiting_on` Store tool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetWaitingOnReq {
    /// Existing Store node ID (goal, task, message/thread root, doc, feedback, etc.).
    pub node_id: String,
    /// Canonical targets to add (`human:<id>`, `agent:<id>`, `role:<name>`, `external:<label>`).
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub add: Vec<String>,
    /// Canonical targets to remove, leaving other `waiting:*` tags intact.
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub remove: Vec<String>,
    /// Replace all `waiting:*` tags on the node with this exact target list (`[]` clears all).
    #[serde(default)]
    pub set: Option<Vec<String>>,
    /// Remove all `waiting:*` tags on the node.
    #[serde(default)]
    pub clear: bool,
    /// Optional concise single-line reason recorded on emitted `wait.*` events.
    #[serde(default)]
    pub reason: Option<String>,
    /// Optional 4-bucket human `Needs You` classification (`decision | review | triage | stalled`).
    /// Rejected fail-closed when non-`stalled` and no `human:*` / `role:human` wait target remains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_reason: Option<AttentionReason>,
    /// Optional CAS version precondition (must match the node's current `version`).
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub store: Option<String>,
}

/// Result returned by [`set_waiting_on`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetWaitingOnResult {
    pub node_id: String,
    pub version: u64,
    pub changed: bool,
    pub waiting_on: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_reason: Option<AttentionReason>,
}

impl SetWaitingOnResult {
    /// Projects remaining canonical targets as sorted structured [`WaitTargetView`]s.
    pub fn waiting_on_views(&self) -> Vec<WaitTargetView> {
        let mut targets: Vec<WaitTarget> =
            self.waiting_on.iter().filter_map(|raw| WaitTarget::parse(raw).ok()).collect();
        targets.sort();
        targets.into_iter().map(WaitTargetView::from).collect()
    }
}

/// Typed error returned by [`set_waiting_on_typed`] and [`plan_waiting_tag_ops_async`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitingError {
    Invalid(String),
    NotFound(String),
    Forbidden(String),
    Conflict(String),
    Internal(String),
}

impl WaitingError {
    pub fn into_message(self) -> String {
        match self {
            Self::Invalid(m)
            | Self::NotFound(m)
            | Self::Forbidden(m)
            | Self::Conflict(m)
            | Self::Internal(m) => m,
        }
    }
}

impl fmt::Display for WaitingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m)
            | Self::NotFound(m)
            | Self::Forbidden(m)
            | Self::Conflict(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

impl SetWaitingOnReq {
    /// Parses a node-scoped JSON body (defaulting `node_id` to `path_id`, rejecting mismatches
    /// and embedded `store` overrides in favor of transport-level `store_id`).
    pub fn from_node_json(path_id: &str, mut val: Value) -> Result<Self, WaitingError> {
        if let Some(obj) = val.as_object_mut() {
            obj.entry("node_id").or_insert_with(|| json!(path_id));
        }
        let req: Self = serde_json::from_value(val)
            .map_err(|e| WaitingError::Invalid(format!("invalid waiting JSON: {e}")))?;
        if req.node_id.trim() != path_id {
            return Err(WaitingError::Invalid("node_id must match request path".into()));
        }
        if req.store.is_some() {
            return Err(WaitingError::Invalid("use store_id instead of store".into()));
        }
        Ok(req)
    }
}

fn compute_desired_tags(
    current: &BTreeSet<String>,
    req: &SetWaitingOnReq,
) -> Result<(BTreeSet<String>, &'static str), String> {
    let has_add_or_remove = !req.add.is_empty() || !req.remove.is_empty();
    if req.set.is_some() && (has_add_or_remove || req.clear) {
        return Err("`set` cannot be combined with `add`, `remove`, or `clear`".into());
    }
    if req.clear && has_add_or_remove {
        return Err("`clear` cannot be combined with `add` or `remove`".into());
    }
    if let Some(ref set_list) = req.set {
        let desired = parse_waiting_tags(set_list)?;
        let default_reason = if desired.is_empty() {
            WAIT_REASON_CLEARED
        } else {
            WAIT_REASON_REPLACED
        };
        return Ok((desired, default_reason));
    }
    if req.clear {
        return Ok((BTreeSet::new(), WAIT_REASON_CLEARED));
    }
    if !has_add_or_remove {
        return Err("specify `set`, `clear: true`, or non-empty `add`/`remove`".into());
    }
    let to_add = parse_waiting_tags(&req.add)?;
    let to_remove = parse_waiting_tags(&req.remove)?;
    if let Some(overlap) = to_add.intersection(&to_remove).next() {
        return Err(format!(
            "target '{}' cannot appear in both `add` and `remove`",
            target_from_waiting_tag(overlap)
        ));
    }
    let mut desired = current.clone();
    for t in &to_remove {
        desired.remove(t);
    }
    for t in to_add {
        desired.insert(t);
    }
    Ok((desired, WAIT_REASON_CLEARED))
}

fn caller_matches_wait_target(store: &dyn StoreBackend, caller: &str, tag: &str) -> bool {
    let Ok(target) = WaitTarget::from_tag(tag) else {
        return false;
    };
    match target.kind() {
        WaitTargetKind::Agent | WaitTargetKind::Human => {
            target.as_target_string().eq_ignore_ascii_case(caller)
        }
        WaitTargetKind::Role => {
            let role_tag = format!("role:{}", target.id());
            actor_get(store, caller)
                .ok()
                .flatten()
                .is_some_and(|a| a.tags.iter().any(|h| h.eq_ignore_ascii_case(&role_tag)))
        }
        WaitTargetKind::External => false,
    }
}

pub(crate) fn check_non_privileged_waiting_node_class(
    caller: &str,
    node_id: Option<&str>,
    owner: &str,
    tags: &[String],
) -> Result<(), String> {
    let label = node_id.unwrap_or("<new>");
    let is_actor = node_id
        .is_some_and(|id| id.starts_with("agent:") || id.starts_with("human:"))
        || tags.iter().any(|t| t == TAG_ACTOR);
    if is_actor && node_id != Some(caller) {
        return Err(format!(
            "caller '{caller}' cannot modify waiting tags on actor node '{label}'"
        ));
    }
    if crate::store_rules::rules_is_protected_node(&crate::store_rules::merged_swarm_protected_writes_rules(), node_id, tags)
    {
        return Err(format!(
            "caller '{caller}' cannot modify waiting tags on protected node '{label}'"
        ));
    }
    if tags.iter().any(|t| t == "inbox") {
        return Err(format!(
            "caller '{caller}' cannot directly modify waiting tags on inbox request '{label}'"
        ));
    }
    if is_store_principal(owner)
        && !tags.iter().any(|t| COLLABORATIVE_STORE_NODE_TAGS.contains(&t.as_str()))
    {
        return Err(format!(
            "caller '{caller}' cannot modify waiting tags on store-owned node '{label}'"
        ));
    }
    Ok(())
}

pub(crate) fn authorize_waiting_mutation(
    store: &dyn StoreBackend,
    caller: &str,
    node: &Node,
    delta: &WaitTagDelta,
    tag_sources: &BTreeMap<String, String>,
) -> Result<(), String> {
    if is_store_principal(caller) {
        return Ok(());
    }
    if is_human_principal(caller) {
        if (!delta.added.is_empty() || !delta.removed.is_empty())
            && crate::commit_policy::is_guarded_pending_inbox_node(node)
        {
            let (multi_user, privilege, provenance) =
                crate::commit_policy::resolve_human_auth_in_store(store, caller)?;
            let prev_waits = collect_waiting_tags(&node.tags);
            let added: BTreeSet<String> = delta.added.iter().cloned().collect();
            let removed: BTreeSet<String> = delta.removed.iter().cloned().collect();
            let next_waits: BTreeSet<String> = delta.remaining.iter().cloned().collect();
            crate::commit_policy::check_human_inbox_waiting_mutation(
                crate::commit_policy::InboxWaitMutation {
                    caller,
                    node_id: &node.id,
                    multi_user,
                    privilege,
                    provenance,
                    prev_waits: &prev_waits,
                    added_waits: &added,
                    removed_waits: &removed,
                    next_waits: &next_waits,
                    next_is_terminal: false,
                },
            )?;
        }
        return Ok(());
    }
    check_non_privileged_waiting_node_class(caller, Some(&node.id), &node.owner, &node.tags)?;
    for tag in &delta.removed {
        if let Some(src) = tag_sources.get(tag) {
            if (is_human_principal(src) || is_store_principal(src))
                && !caller_matches_wait_target(store, caller, tag)
            {
                return Err(format!(
                    "caller '{caller}' cannot clear privileged wait '{tag}' placed by '{src}' on '{}'",
                    node.id
                ));
            }
        }
    }
    Ok(())
}

/// Validates `req` and builds the tag-mutation [`CommitOp`]s needed for RBAC pre-checks.
///
/// Emits a zero-tag `RemoveTags` probe when the delta is empty (or the node is absent) so
/// callers still enforce target-node and channel-ACL RBAC before returning a no-op or 404.
pub async fn plan_waiting_tag_ops_async(
    actor: &str,
    req: &SetWaitingOnReq,
    sf: &StateFn,
) -> Result<Vec<CommitOp>, WaitingError> {
    let node_id = validate_id("node_id", &req.node_id).map_err(WaitingError::Invalid)?.to_string();
    validate_wait_reason(req.reason.as_deref()).map_err(WaitingError::Invalid)?;
    if req.expected_version == Some(0) {
        return Err(WaitingError::Invalid(
            "expected_version must be >= 1 for an existing node".into(),
        ));
    }
    let node = read_node(sf, &node_id).await.map_err(WaitingError::Internal)?.filter(|n| !n.deleted);
    let current = node.as_ref().map(|n| collect_waiting_tags(&n.tags)).unwrap_or_default();
    let (desired, _) = compute_desired_tags(&current, req).map_err(WaitingError::Invalid)?;
    let delta = WaitTagDelta::from_sets(&current, &desired).map_err(WaitingError::Invalid)?;
    let mut ops = delta.tag_ops(&node_id, actor);
    if let Some(ref n) = node {
        ops.extend(crate::waiting_sync::goal_status_ops_for_wait_delta(n, &current, &delta, actor, 0));
    }
    if ops.is_empty() {
        Ok(vec![CommitOp::RemoveTags { id: node_id, tags: Vec::new(), actor: actor.to_string() }])
    } else {
        Ok(ops)
    }
}

/// Atomically updates `waiting:<target>` tags on any existing Store node with
/// CAS protection, paired `wait.opened` / `wait.resolved` events, and typed errors.
pub fn set_waiting_on_typed(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: SetWaitingOnReq,
) -> Result<SetWaitingOnResult, WaitingError> {
    let node_id = validate_id("node_id", &req.node_id).map_err(WaitingError::Invalid)?.to_string();
    let reason = validate_wait_reason(req.reason.as_deref()).map_err(WaitingError::Invalid)?;
    if req.expected_version == Some(0) {
        return Err(WaitingError::Invalid(
            "expected_version must be >= 1 for an existing node".into(),
        ));
    }
    let actor = impromptu_core::state::canonical_caller_principal(&caller.principal)
        .map_err(WaitingError::Invalid)?;
    let node = store
        .node_get(&node_id)
        .map_err(|e| WaitingError::Internal(e.to_string()))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| WaitingError::NotFound(format!("node '{node_id}' not found")))?;
    if let Some(exp) = req.expected_version {
        if node.version != exp {
            return Err(WaitingError::Conflict(format!(
                "PreconditionFailed: node '{node_id}' version is {}, expected {exp}",
                node.version
            )));
        }
    }
    let current = collect_waiting_tags(&node.tags);
    let (desired, default_resolve_reason) =
        compute_desired_tags(&current, &req).map_err(WaitingError::Invalid)?;
    let delta = WaitTagDelta::from_sets(&current, &desired).map_err(WaitingError::Invalid)?;
    let (tag_sources, attn_sources) =
        if !delta.removed.is_empty() || node.tags.iter().any(|t| is_attention_tag(t)) {
            load_wait_and_attention_tag_sources(store, &node_id)
        } else {
            (BTreeMap::new(), BTreeMap::new())
        };
    authorize_waiting_mutation(store, &actor, &node, &delta, &tag_sources)
        .map_err(WaitingError::Forbidden)?;
    if !delta.added.is_empty() && node_should_clear_waits(&node.tags, &node.body) {
        return Err(WaitingError::Invalid(format!(
            "cannot add waiting tags to terminal node '{node_id}'"
        )));
    }
    let remaining_has_human = delta.remaining.iter().any(|t| is_human_wait_tag(t));
    if let Some(attn) = req.attention_reason {
        if !remaining_has_human && attn != AttentionReason::Stalled {
            return Err(WaitingError::Invalid(format!(
                "attention_reason '{}' requires a human wait target (human:<id> or role:human); autonomous agent/role waits may only set 'stalled'",
                attn.as_str()
            )));
        }
    }
    let initial_attn_ops = plan_attention_tag_ops(
        &node,
        &actor,
        req.attention_reason,
        remaining_has_human,
        delta.remaining.is_empty(),
    );
    let planned_adds_attn = initial_attn_ops
        .iter()
        .any(|op| matches!(op, CommitOp::AddTags { tags, .. } if !tags.is_empty()));
    let mut deferred_attention = BTreeSet::new();
    for op in &initial_attn_ops {
        if let CommitOp::RemoveTags { tags, .. } = op {
            for tag in tags {
                let removable =
                    can_caller_remove_attention_tag(store, &actor, &node_id, tag, &attn_sources)
                        .map_err(WaitingError::Forbidden)?;
                if !removable && !delta.removed.is_empty() && !planned_adds_attn {
                    deferred_attention.insert(tag.clone());
                }
            }
        }
    }
    let attn_ops = if deferred_attention.is_empty() {
        initial_attn_ops
    } else {
        plan_attention_tag_ops_with_skip(
            &node,
            &actor,
            req.attention_reason,
            remaining_has_human,
            delta.remaining.is_empty(),
            &deferred_attention,
        )
    };

    let claim_op = build_explicit_wait_claim_op(store, &actor, &node, &req)
        .map_err(WaitingError::Internal)?;
    if delta.is_empty() && attn_ops.is_empty() {
        if let Some(op) = claim_op {
            let expected = req.expected_version.unwrap_or(node.version);
            store
                .commit_as(
                    &Caller::new(&actor),
                    &[Precondition::NodeVersion { id: node_id.clone(), expected }],
                    &[op],
                )
                .map_err(map_waiting_commit_err)?;
        }
        return Ok(SetWaitingOnResult {
            node_id,
            version: node.version,
            changed: false,
            waiting_on: delta
                .remaining
                .iter()
                .map(|t| target_from_waiting_tag(t).to_string())
                .collect(),
            added: Vec::new(),
            removed: Vec::new(),
            attention_reason: classify_human_attention(&node),
        });
    }

    let fallback_requester = node_wait_requester(&node);
    let preserve_stalled = req.attention_reason == Some(AttentionReason::Stalled);
    let emit_put_edges = node_supports_awaits_edge(&node.tags);
    let mut ops = delta.tag_ops_preserving_stalled_with_skip(
        &node_id,
        &actor,
        preserve_stalled,
        &deferred_attention,
    );
    ops.extend(attn_ops);
    ops.extend(crate::waiting_sync::goal_status_ops_for_wait_delta(
        &node,
        &current,
        &delta,
        &actor,
        store.now_ms(),
    ));
    let event_attention = req.attention_reason.or_else(|| {
        remaining_has_human.then(|| infer_default_human_attention(&node))
    });
    ops.extend(delta.event_ops_inner(
        &WaitEventCtx {
            node_id: &node_id,
            actor: &actor,
            resolved_by: None,
            open_reason: reason.as_deref(),
            resolve_reason: reason.as_deref().or(Some(default_resolve_reason)),
            tag_sources: Some(&tag_sources),
            fallback_requester: fallback_requester.as_deref(),
            wake_via_lifecycle: false,
        },
        event_attention,
        emit_put_edges,
    ));
    if let Some(op) = claim_op {
        ops.push(op);
    }

    let expected = req.expected_version.unwrap_or(node.version);
    let outcome = store
        .commit_as(
            &Caller::new(&actor),
            &[Precondition::NodeVersion { id: node_id.clone(), expected }],
            &ops,
        )
        .map_err(map_waiting_commit_err)?;
    let fresh_node = (!deferred_attention.is_empty())
        .then(|| store.node_get(&node_id).ok().flatten())
        .flatten();
    let updated_node =
        fresh_node.as_ref().or_else(|| outcome.nodes.iter().rev().find(|n| n.id == node_id));
    let version = updated_node.map(|n| n.version).unwrap_or(node.version);
    let attention_reason = updated_node
        .and_then(classify_human_attention)
        .or_else(|| store.node_get(&node_id).ok().flatten().as_ref().and_then(classify_human_attention));

    Ok(SetWaitingOnResult {
        node_id,
        version,
        changed: true,
        waiting_on: delta
            .remaining
            .iter()
            .map(|t| target_from_waiting_tag(t).to_string())
            .collect(),
        added: delta.added.iter().map(|t| target_from_waiting_tag(t).to_string()).collect(),
        removed: delta.removed.iter().map(|t| target_from_waiting_tag(t).to_string()).collect(),
        attention_reason,
    })
}

/// Atomically updates `waiting:<target>` tags on any existing Store node with
/// CAS protection and paired `wait.opened` / `wait.resolved` events.
pub fn set_waiting_on(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: SetWaitingOnReq,
) -> Result<SetWaitingOnResult, String> {
    set_waiting_on_typed(store, caller, req).map_err(WaitingError::into_message)
}

fn map_waiting_commit_err(e: CommitError) -> WaitingError {
    match e {
        CommitError::PreconditionFailed(m) | CommitError::IdempotencyConflict(m) => {
            WaitingError::Conflict(m)
        }
        CommitError::PermissionDenied(m) => WaitingError::Forbidden(m),
        CommitError::Vetoed { .. } => WaitingError::Forbidden(e.to_string()),
        CommitError::Validation(m) => WaitingError::Invalid(m),
        CommitError::DepthExceeded { .. } | CommitError::Backend(_) => {
            WaitingError::Internal(e.to_string())
        }
    }
}

pub(crate) fn non_empty_str<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn strip_node_handle(raw: &str) -> Option<String> {
    let t = raw.trim();
    let id = t.strip_prefix("node:").unwrap_or(t).trim();
    (!id.is_empty()).then(|| id.to_string())
}

fn request_event_node_id(ev: &StoreEvent) -> Option<String> {
    if ev.kind.starts_with("elevation.") {
        // Elevation `ev.target` is the `elevations` table PK; inbox linkage lives in payload.
        return ["inbox_node_id", "node_id"]
            .into_iter()
            .find_map(|k| non_empty_str(&ev.payload, k))
            .and_then(strip_node_handle);
    }
    if ev.kind == EVENT_TOOL_ACCESS_REQUESTED || ev.kind == EVENT_TOOL_ACCESS_RESOLVED {
        return tool_access_event_inbox_id(ev);
    }
    ["inbox_node_id", "node_id", "request_id", "task_id"]
        .into_iter()
        .find_map(|k| non_empty_str(&ev.payload, k))
        .or_else(|| {
            let t = ev.target.trim();
            (!t.is_empty()).then_some(t)
        })
        .and_then(strip_node_handle)
}

pub(crate) fn extract_handles(val: &Value) -> Vec<String> {
    val.get("handles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn extract_decision_handles(payload: &Value, body: &Value) -> Vec<String> {
    let mut handles = extract_handles(payload);
    let push_candidate = |raw: &str, out: &mut Vec<String>| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("human:") {
            out.push(lower);
        } else if !lower.contains(':') {
            out.push(format!("human:{lower}"));
        }
    };
    for key in ["from", "decider"] {
        if let Some(raw) = non_empty_str(payload, key) {
            push_candidate(raw, &mut handles);
        }
    }
    // `payload.target` frequently carries a resource/node identifier (e.g. `"task-42"` or
    // `"prod"`); accept it only when explicitly qualified as `human:<id>`.
    if let Some(raw) = non_empty_str(payload, "target") {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.starts_with("human:") {
            handles.push(lower);
        }
    }
    if !handles.iter().any(|h| h.starts_with("human:")) {
        if let Some(nd) = body.get("needs_decision").and_then(Value::as_object) {
            if let Some(from) = nd.get("from").and_then(Value::as_str) {
                push_candidate(from, &mut handles);
            }
        }
        handles.extend(extract_handles(body));
    }
    handles
}

fn open_event_attention_reason(ev: &StoreEvent) -> AttentionReason {
    if let Some(parsed) = non_empty_str(&ev.payload, "attention_reason")
        .and_then(|raw| AttentionReason::parse(raw).ok())
    {
        return parsed;
    }
    match ev.kind.as_str() {
        "review.requested" => AttentionReason::Review,
        "digest.created" => AttentionReason::Triage,
        "input.requested"
        | EVENT_TOOL_ACCESS_REQUESTED
        | "elevation.requested"
        | "decision.requested"
        | "task.needs_decision" => AttentionReason::Decision,
        _ => AttentionReason::Triage,
    }
}

fn is_pending_status_value(raw: Option<&Value>) -> bool {
    raw.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none_or(|s| s.eq_ignore_ascii_case("pending"))
}

pub(crate) fn is_pending_inbox_node(node: &Node) -> bool {
    is_pending_status_value(node.body.get("status"))
        && statuses_of(&node.tags, &node.body)
            .iter()
            .all(|s| s.eq_ignore_ascii_case("pending"))
}

pub(crate) fn is_open_decision_event(ev: &StoreEvent, node: &Node) -> bool {
    let payload_status = ev.payload.get("status");
    let status_ok = is_pending_status_value(payload_status)
        || non_empty_str(&ev.payload, "status")
            .is_some_and(|s| s.eq_ignore_ascii_case("needs_decision"))
        || (ev.kind == "task.needs_decision"
            && payload_status.is_none()
            && (statuses_of(&node.tags, &node.body).contains("needs_decision")
                || node.body.get("decision").and_then(Value::as_object).is_some_and(|d| {
                    !d.contains_key("answer")
                        && !d.contains_key("resolved_at")
                        && d.get("status").and_then(Value::as_str).is_none_or(|s| {
                            matches!(
                                s.trim().to_ascii_lowercase().as_str(),
                                "pending" | "open" | "needs_decision"
                            )
                        })
                })));
    status_ok && (!is_inbox_or_digest(&node.tags) || is_pending_inbox_node(node))
}

fn resolve_event_reason(ev: &StoreEvent) -> &'static str {
    let status = non_empty_str(&ev.payload, "status").map(str::to_ascii_lowercase);
    match ev.kind.as_str() {
        "input.responded" => {
            let cancelled = ev.payload.get("cancelled").and_then(Value::as_bool) == Some(true)
                || ev.payload.get("canceled").and_then(Value::as_bool) == Some(true)
                || matches!(status.as_deref(), Some("cancelled" | "canceled"));
            if cancelled {
                "cancelled"
            } else {
                "responded"
            }
        }
        EVENT_TOOL_ACCESS_RESOLVED => match status.as_deref() {
            Some("approved") => "approved",
            Some("denied") => "denied",
            Some("rejected") => "rejected",
            Some("cancelled" | "canceled") => "cancelled",
            Some("expired") => "expired",
            _ => "resolved",
        },
        "elevation.approved" => "approved",
        "elevation.dropped" => "dropped",
        "elevation.expired" => "expired",
        "elevation.consumed" => "consumed",
        "review.responded" => "responded",
        EVENT_TASK_REVIEWED => WAIT_REASON_REVIEWED,
        "decision.resolved" | "task.decided" => WAIT_REASON_DECIDED,
        "digest.acknowledged" => "resolved",
        _ => WAIT_REASON_CLOSED,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitClearScope<'a> {
    All,
    AllHumans,
    DecisionBy(&'a str),
}

async fn build_clear_waits_commit(
    node: Node,
    sf: &StateFn,
    resolved_by: &str,
    reason: &str,
    scope: WaitClearScope<'_>,
    wake_via_lifecycle: bool,
) -> Result<Option<Event>, String> {
    let cur = collect_waiting_tags(&node.tags);
    let desired: BTreeSet<String> = match scope {
        WaitClearScope::All => BTreeSet::new(),
        WaitClearScope::AllHumans => cur
            .iter()
            .filter(|t| !is_human_wait_tag(t))
            .cloned()
            .collect(),
        WaitClearScope::DecisionBy(actor) => {
            let low = actor.trim().to_ascii_lowercase();
            let specific = is_human_principal(&low)
                .then(|| format!("{WAITING_TAG_PREFIX}{low}"))
                .filter(|t| cur.contains(t));
            if let Some(actor_tag) = specific {
                let drop_generic = !is_multi_user_state(sf).await;
                cur.iter()
                    .filter(|t| {
                        *t != &actor_tag && !(drop_generic && t.as_str() == "waiting:role:human")
                    })
                    .cloned()
                    .collect()
            } else if is_human_principal(&low) && is_multi_user_state(sf).await {
                let actor_node = read_node(sf, &low).await.ok().flatten().filter(|n| !n.deleted);
                let is_owner = actor_node.as_ref().is_some_and(|n| n.has_tag("role:owner"));
                let is_admin = actor_node.as_ref().is_some_and(|n| n.has_tag("role:admin"));
                cur.iter()
                    .filter(|t| match t.as_str() {
                        MULTI_USER_FALLBACK_WAIT_TAG => !is_owner,
                        MULTI_USER_ADMIN_WAIT_TAG => !is_admin,
                        _ => true,
                    })
                    .cloned()
                    .collect()
            } else {
                cur.iter()
                    .filter(|t| !is_human_wait_tag(t))
                    .cloned()
                    .collect()
            }
        }
    };
    let delta = WaitTagDelta::from_sets(&cur, &desired)?;
    let remaining_has_human = delta.remaining.iter().any(|t| is_human_wait_tag(t));
    let attn_ops = plan_attention_tag_ops(
        &node,
        STORE_PRINCIPAL,
        None,
        remaining_has_human,
        delta.remaining.is_empty(),
    );
    let mut stray_edge_deletes = Vec::new();
    if matches!(scope, WaitClearScope::All) {
        let existing_edges =
            read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_AWAITS}", node.id)).await?;
        let already_removing: BTreeSet<String> = delta
            .removed
            .iter()
            .filter_map(|t| wait_tag_to_actor_handle(t).map(|h| h.as_str()))
            .collect();
        for edge in existing_edges {
            if !already_removing.contains(&edge.dst) {
                if let Ok(dst) = Handle::parse(&edge.dst) {
                    stray_edge_deletes.push(CommitOp::DeleteEdge {
                        actor: STORE_PRINCIPAL.to_string(),
                        src: node.id.clone(),
                        dst,
                        kind: Some(EDGE_KIND_AWAITS.to_string()),
                    });
                }
            }
        }
    }
    if delta.is_empty() && attn_ops.is_empty() && stray_edge_deletes.is_empty() {
        return Ok(None);
    }
    let mut tag_sources = BTreeMap::new();
    if !delta.is_empty() {
        if let Ok(Some(entries)) =
            read_state_typed::<Vec<NodeTagEntry>>(sf, &format!("tag_entries:{}", node.id)).await
        {
            for entry in entries {
                if is_waiting_tag(&entry.tag) && !entry.source.trim().is_empty() {
                    tag_sources.insert(entry.tag, entry.source);
                }
            }
        }
    }
    let fallback_requester = node_wait_requester(&node);
    let mut ops = delta.tag_ops(&node.id, STORE_PRINCIPAL);
    ops.extend(attn_ops);
    ops.extend(stray_edge_deletes);
    ops.extend(delta.event_ops(&WaitEventCtx {
        node_id: &node.id,
        actor: STORE_PRINCIPAL,
        resolved_by: Some(resolved_by),
        open_reason: None,
        resolve_reason: Some(reason),
        tag_sources: Some(&tag_sources),
        fallback_requester: fallback_requester.as_deref(),
        wake_via_lifecycle,
    }));
    Ok(Some(
        StoreAfterCommit {
            preconditions: vec![Precondition::NodeVersion { id: node.id, expected: node.version }],
            ops,
            on_ok_emit: Vec::new(),
        }
        .into_event(),
    ))
}

async fn resolve_fallback_human_target_async(
    sf: &StateFn,
    node: &Node,
    ev: &StoreEvent,
    multi_user: bool,
) -> Option<String> {
    // Capability elevations and host-local tool-access requests must never fall back to their
    // own requester/initiating principal when no explicit approver handle is provided; route
    // them to Store `role:owner` (MultiUser) or `human:owner` (SingleUser) instead.
    let inbox_kind = non_empty_str(&node.body, "inbox_kind")
        .or_else(|| non_empty_str(&node.body, "kind"))
        .unwrap_or("");
    if ev.kind == "elevation.requested"
        || inbox_kind.eq_ignore_ascii_case("elevation_request")
        || ev.kind == EVENT_TOOL_ACCESS_REQUESTED
        || is_tool_access_request_node(node)
    {
        return None;
    }
    let accept = |t: WaitTarget| -> Option<String> {
        let s = t.as_target_string();
        (!multi_user || s != DEFAULT_HUMAN_PRINCIPAL).then_some(s)
    };
    let parse_target = |raw: &str| parse_explicit_human_or_role_target(raw).and_then(accept);
    for val in [&ev.payload, &node.body] {
        if let Some(t) = extract_explicit_human_target_from_body(val, multi_user) {
            return Some(t.as_target_string());
        }
    }
    if let Ok(edges) = read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_ASSIGNED_TO}", node.id)).await {
        for e in edges {
            if let Some(t) = parse_target(&e.dst) {
                return Some(t);
            }
        }
    }
    for key in ["origin_message_id", "origin_thread_id", "thread_id", "subject_id", "node_id"] {
        if let Some(id) = non_empty_str(&node.body, key).and_then(strip_node_handle) {
            if id != node.id {
                if let Ok(Some(orig)) = read_node(sf, &id).await {
                    if !orig.deleted {
                        if let Some(t) = parse_target(&orig.owner)
                            .or_else(|| non_empty_str(&orig.body, "author").and_then(parse_target))
                        {
                            return Some(t);
                        }
                    }
                }
            }
        }
    }
    if let Ok(edges) = read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_DERIVED_FROM}", node.id)).await {
        for e in edges {
            if let Some(id) = strip_node_handle(&e.dst) {
                if let Ok(Some(orig)) = read_node(sf, &id).await {
                    if !orig.deleted {
                        if let Some(t) = parse_target(&orig.owner)
                            .or_else(|| non_empty_str(&orig.body, "author").and_then(parse_target))
                        {
                            return Some(t);
                        }
                    }
                }
            }
        }
    }
    parse_target(&node.owner)
}

async fn build_open_human_waits_commit(
    node: Node,
    sf: &StateFn,
    ev: &StoreEvent,
    handles: &[String],
    attn: AttentionReason,
) -> Result<Option<Event>, String> {
    let has_explicit = handles.iter().any(|h| parse_explicit_human_or_role_target(h).is_some());
    let (fallback, multi_user) = if has_explicit {
        (None, false)
    } else {
        let mu = is_multi_user_state(sf).await;
        let fb = resolve_fallback_human_target_async(sf, &node, ev, mu).await;
        (fb, mu)
    };
    let human_tags =
        waiting_human_tags_for_handles_with_fallback(handles, fallback.as_deref(), multi_user);
    let cur = collect_waiting_tags(&node.tags);
    let mut desired = cur.clone();
    desired.extend(human_tags);
    let delta = WaitTagDelta::from_sets(&cur, &desired)?;
    let attn_ops = plan_attention_tag_ops(&node, STORE_PRINCIPAL, Some(attn), true, false);
    let emit_put_edges = node_supports_awaits_edge(&node.tags);
    let mut missing_edge_ops = Vec::new();
    if emit_put_edges && delta.is_empty() {
        let existing: BTreeSet<String> =
            read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_AWAITS}", node.id))
                .await?
                .into_iter()
                .map(|e| e.dst)
                .collect();
        for tag in &desired {
            if let Some(dst) = wait_tag_to_actor_handle(tag) {
                if !existing.contains(&dst.as_str()) {
                    if let Ok(op) =
                        CommitOp::put_typed_edge::<AwaitsEdge>(STORE_PRINCIPAL, &node.id, dst)
                    {
                        missing_edge_ops.push(op);
                    }
                }
            }
        }
    }
    if delta.is_empty() && attn_ops.is_empty() && missing_edge_ops.is_empty() {
        return Ok(None);
    }
    let requester = (!ev.actor.trim().is_empty() && !is_store_principal(&ev.actor))
        .then(|| ev.actor.trim().to_string())
        .or_else(|| node_wait_requester(&node));
    let mut ops = delta.tag_ops(&node.id, STORE_PRINCIPAL);
    ops.extend(attn_ops);
    ops.extend(missing_edge_ops);
    ops.extend(delta.event_ops_inner(
        &WaitEventCtx {
            node_id: &node.id,
            actor: STORE_PRINCIPAL,
            resolved_by: None,
            open_reason: Some(ev.kind.as_str()),
            resolve_reason: None,
            tag_sources: None,
            fallback_requester: requester.as_deref(),
            wake_via_lifecycle: false,
        },
        Some(attn),
        emit_put_edges,
    ));
    Ok(Some(
        StoreAfterCommit {
            preconditions: vec![Precondition::NodeVersion {
                id: node.id,
                expected: node.version,
            }],
            ops,
            on_ok_emit: Vec::new(),
        }
        .into_event(),
    ))
}

async fn sync_awaits_edges_for_node(
    node: Node,
    sf: &StateFn,
    clear_stalled_when_empty: bool,
) -> Result<Option<Event>, String> {
    let cur = collect_waiting_tags(&node.tags);
    let desired_dsts: BTreeMap<String, Handle> = if node_should_clear_waits(&node.tags, &node.body)
    {
        BTreeMap::new()
    } else {
        cur.iter()
            .filter_map(|t| wait_tag_to_actor_handle(t).map(|h| (h.as_str(), h)))
            .collect()
    };
    let existing: BTreeSet<String> =
        read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_AWAITS}", node.id))
            .await?
            .into_iter()
            .map(|e| e.dst)
            .collect();
    let mut ops = Vec::new();
    for dst_str in &existing {
        if !desired_dsts.contains_key(dst_str) {
            if let Ok(dst) = Handle::parse(dst_str) {
                ops.push(CommitOp::DeleteEdge {
                    actor: STORE_PRINCIPAL.to_string(),
                    src: node.id.clone(),
                    dst,
                    kind: Some(EDGE_KIND_AWAITS.to_string()),
                });
            }
        }
    }
    let is_terminal = node_should_clear_waits(&node.tags, &node.body);
    if node_supports_awaits_edge(&node.tags) {
        for (dst_str, dst) in desired_dsts {
            if !existing.contains(&dst_str) {
                if let Ok(op) =
                    CommitOp::put_typed_edge::<AwaitsEdge>(STORE_PRINCIPAL, &node.id, dst)
                {
                    ops.push(op);
                }
            }
        }
    }
    let remaining_has_human = !is_terminal && cur.iter().any(|t| is_human_wait_tag(t));
    // Strip `attention:stalled` on terminal closure, or when `wait.resolved` cleared the last wait
    // without an explicit `attention_reason: Some(AttentionReason::Stalled)` preservation marker.
    let remaining_empty = is_terminal || (clear_stalled_when_empty && cur.is_empty());
    ops.extend(plan_attention_tag_ops(
        &node,
        STORE_PRINCIPAL,
        None,
        remaining_has_human,
        remaining_empty,
    ));
    if ops.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        StoreAfterCommit {
            preconditions: vec![Precondition::NodeVersion { id: node.id, expected: node.version }],
            ops,
            on_ok_emit: Vec::new(),
        }
        .into_event(),
    ))
}

fn diff_wait_event_expected_tag(kind: &str) -> Option<&'static str> {
    match kind {
        EVENT_DIFF_REVIEW_SYNCED => Some(DIFF_REVIEW_TAG),
        EVENT_DIFF_COMMENT_PUBLISHED
        | EVENT_DIFF_COMMENT_REPLIED
        | EVENT_DIFF_COMMENT_DISPATCHED
        | EVENT_DIFF_COMMENT_ADDRESSED
        | EVENT_DIFF_COMMENT_RESOLVED
        | EVENT_DIFF_COMMENT_REOPENED => Some(DIFF_COMMENT_TAG),
        _ => None,
    }
}

fn diff_wait_event_node_id(ev: &StoreEvent) -> Option<String> {
    let keys: &[&str] = match diff_wait_event_expected_tag(&ev.kind)? {
        DIFF_REVIEW_TAG => &["review_id", "node_id"],
        // Intentionally skip `task_id` because `diff.comment.dispatched` carries both.
        _ => &["comment_id", "node_id"],
    };
    keys.iter()
        .find_map(|k| non_empty_str(&ev.payload, k))
        .or_else(|| (!ev.target.trim().is_empty()).then_some(ev.target.trim()))
        .and_then(strip_node_handle)
}

fn diff_wait_event_reason(ev: &StoreEvent) -> String {
    if let Some(raw) = non_empty_str(&ev.payload, "await_reason") {
        if let Ok(Some(clean)) = validate_wait_reason(Some(raw)) {
            return clean;
        }
    }
    ev.kind.clone()
}

/// Maps a `diff.review.synced` or `diff.comment.*` Store event into a canonical
/// [`SetWaitingOnReq`] validated strictly through [`WaitTarget::parse`].
fn build_diff_wait_req(
    ev: &StoreEvent,
    actor: &str,
    node: &Node,
) -> Result<Option<SetWaitingOnReq>, String> {
    let Some(expected_tag) = diff_wait_event_expected_tag(&ev.kind) else {
        return Ok(None);
    };
    if node.deleted || !node.has_tag(expected_tag) {
        return Ok(None);
    }
    if crate::store_rules::rules_is_protected_node(&crate::store_rules::merged_swarm_protected_writes_rules(), Some(&node.id), &node.tags)
    {
        return Ok(None);
    }
    let actor = actor.trim();
    let privileged = is_human_principal(actor) || is_store_principal(actor);
    if node_should_clear_waits(&node.tags, &node.body) {
        return Ok(Some(SetWaitingOnReq {
            node_id: node.id.clone(),
            clear: true,
            reason: Some(terminal_clear_reason(&node.tags, &node.body).to_string()),
            expected_version: Some(node.version),
            ..Default::default()
        }));
    }
    let payload_status = non_empty_str(&ev.payload, "status");
    let explicit_resolved = ev.kind == EVENT_DIFF_COMMENT_RESOLVED
        || (expected_tag == DIFF_COMMENT_TAG
            && payload_status.is_some_and(|s| s.eq_ignore_ascii_case("resolved")));
    let explicit_closed = expected_tag == DIFF_REVIEW_TAG
        && (ev.payload.get("clear_awaits").and_then(Value::as_bool) == Some(true)
            || payload_status.is_some_and(|s| s.eq_ignore_ascii_case("closed")));
    if explicit_resolved || explicit_closed {
        if !privileged {
            return Ok(None);
        }
        let reason = if explicit_resolved { "resolved" } else { WAIT_REASON_CLOSED };
        return Ok(Some(SetWaitingOnReq {
            node_id: node.id.clone(),
            clear: true,
            reason: Some(reason.to_string()),
            expected_version: Some(node.version),
            ..Default::default()
        }));
    }
    let Some(raw_targets) = ev.payload.get("await_targets").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = raw_targets
        .as_array()
        .ok_or_else(|| format!("{}: payload.await_targets must be an array", ev.kind))?;
    let mut parsed = BTreeSet::new();
    for item in arr {
        let raw = item
            .as_str()
            .ok_or_else(|| format!("{}: payload.await_targets entries must be strings", ev.kind))?;
        parsed.insert(WaitTarget::parse(raw)?);
    }
    if parsed.len() > MAX_WAIT_TARGETS_PER_NODE {
        return Err(format!(
            "too many waiting targets ({} > {MAX_WAIT_TARGETS_PER_NODE})",
            parsed.len()
        ));
    }
    let has_human = parsed.iter().any(|t| {
        matches!(t.kind(), WaitTargetKind::Human)
            || (matches!(t.kind(), WaitTargetKind::Role) && t.id() == "human")
    });
    Ok(Some(SetWaitingOnReq {
        node_id: node.id.clone(),
        set: Some(parsed.into_iter().map(|t| t.as_target_string()).collect()),
        reason: Some(diff_wait_event_reason(ev)),
        attention_reason: has_human.then_some(AttentionReason::Review),
        expected_version: Some(node.version),
        ..Default::default()
    }))
}

/// Synchronously applies a `diff.review.synced` or `diff.comment.*` event's `await_targets`
/// through typed [`WaitTarget`] validation and [`set_waiting_on`].
pub fn apply_diff_wait_event(
    store: &dyn StoreBackend,
    caller: &Caller,
    ev: &StoreEvent,
) -> Result<Option<SetWaitingOnResult>, String> {
    let Some(node_id) = diff_wait_event_node_id(ev) else {
        return Ok(None);
    };
    let Some(node) = store.node_get(&node_id)?.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    let Some(req) = build_diff_wait_req(ev, &caller.principal, &node)? else {
        return Ok(None);
    };
    set_waiting_on(store, caller, req).map(Some)
}

pub(crate) async fn caller_matches_wait_target_async(sf: &StateFn, caller: &str, tag: &str) -> bool {
    let Ok(target) = WaitTarget::from_tag(tag) else {
        return false;
    };
    let trimmed = caller.trim();
    if trimmed.is_empty() {
        return false;
    }
    let canon = if trimmed.starts_with("agent:") || trimmed.starts_with("human:") {
        trimmed.to_string()
    } else {
        format!("agent:{trimmed}")
    };
    match target.kind() {
        WaitTargetKind::Agent | WaitTargetKind::Human => {
            target.as_target_string().eq_ignore_ascii_case(&canon)
        }
        WaitTargetKind::Role => {
            let role_tag = format!("role:{}", target.id());
            read_node(sf, &canon)
                .await
                .ok()
                .flatten()
                .is_some_and(|n| !n.deleted && n.tags.iter().any(|t| t.eq_ignore_ascii_case(&role_tag)))
        }
        WaitTargetKind::External => false,
    }
}

async fn resolve_actor_wait_tag_async(sf: &StateFn, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_store_principal(trimmed) {
        return None;
    }
    let target = if trimmed.contains(':') {
        WaitTarget::parse(&trimmed.to_ascii_lowercase()).ok()?
    } else {
        let low = trimmed.to_ascii_lowercase();
        let human_id = format!("human:{low}");
        let is_human = read_node(sf, &human_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|n| !n.deleted && n.has_tag(TAG_HUMAN));
        let qual = if is_human { human_id } else { format!("agent:{low}") };
        WaitTarget::parse(&qual).ok()?
    };
    matches!(target.kind(), WaitTargetKind::Human | WaitTargetKind::Agent | WaitTargetKind::Role)
        .then(|| target.to_tag())
}

fn task_has_dispatched_workers(body: &Value) -> bool {
    body.get("dispatched_workers").and_then(Value::as_array).is_some_and(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .any(|s| !s.trim().is_empty() && !is_store_principal(s.trim()))
    })
}

pub(crate) fn is_pool_dispatched_task(task: &Node) -> bool {
    !task.has_tag(crate::task_dispatch::TAG_MANUAL)
        && (task.body.get("auto_dispatched").and_then(Value::as_bool) == Some(true)
            || non_empty_str(&task.body, "dispatched_worker")
                .is_some_and(|s| !is_store_principal(s))
            || task_has_dispatched_workers(&task.body))
}

pub(crate) fn changes_requested_wake_fallback(
    node: &Node,
    creator: Option<&str>,
    shepherd_pm: Option<&str>,
) -> Option<String> {
    if let Some(owner) = non_empty_str(&node.body, "owner").filter(|s| !is_store_principal(s)) {
        return Some(owner.to_string());
    }
    if is_pool_dispatched_task(node) {
        if let Some(dw) =
            non_empty_str(&node.body, "dispatched_worker").filter(|s| !is_store_principal(s))
        {
            return Some(if dw.contains(':') { dw.to_string() } else { format!("agent:{dw}") });
        }
        return shepherd_pm.map(str::to_string);
    }
    creator.map(str::to_string)
}

async fn current_task_assignee_async(sf: &StateFn, task: &Node) -> Result<Option<String>, String> {
    for edge in read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_ASSIGNED_TO}", task.id)).await?
    {
        let dst = edge.dst.trim();
        if !dst.is_empty() && !is_store_principal(dst) {
            return Ok(Some(dst.to_string()));
        }
    }
    for edge in
        read_edges(sf, &format!("edges?dst=node:{}&kind={EDGE_KIND_ASSIGNED_TO}", task.id)).await?
    {
        let src = edge.src.trim();
        if !src.is_empty() && !is_store_principal(src) {
            return Ok(Some(src.to_string()));
        }
    }
    if let Some(owner) = non_empty_str(&task.body, "owner").filter(|s| !is_store_principal(s)) {
        return Ok(Some(owner.to_string()));
    }
    if !task.has_tag(crate::task_dispatch::TAG_MANUAL) {
        if let Some(worker) =
            non_empty_str(&task.body, "dispatched_worker").filter(|s| !is_store_principal(s))
        {
            return Ok(Some(if worker.contains(':') {
                worker.to_string()
            } else {
                format!("agent:{worker}")
            }));
        }
    }
    Ok(None)
}

async fn reconcile_task_reviewed_after_commit(
    ev: &StoreEvent,
    sf: &StateFn,
) -> Result<Option<Event>, String> {
    let Some(node_id) = request_event_node_id(ev) else {
        return Ok(None);
    };
    let Some(node) = read_node(sf, &node_id).await?.filter(|n| !n.deleted && n.has_tag(TAG_TASK))
    else {
        return Ok(None);
    };
    let actor = ev.actor.trim();
    let is_privileged = is_human_principal(actor) || is_store_principal(actor);
    let reviewer = if is_store_principal(actor) {
        ["reviewer", "resolved_by", "responded_by", "approved_by"]
            .into_iter()
            .find_map(|k| non_empty_str(&ev.payload, k))
            .unwrap_or(actor)
    } else {
        actor
    };
    if node_should_clear_waits(&node.tags, &node.body) {
        let reason = terminal_clear_reason(&node.tags, &node.body);
        return build_clear_waits_commit(node, sf, reviewer, reason, WaitClearScope::All, true)
            .await;
    }
    let verdict = non_empty_str(&ev.payload, "verdict").map(str::to_ascii_lowercase);
    let is_changes = matches!(verdict.as_deref(), Some("changes" | "request_changes"));
    let is_approve = matches!(verdict.as_deref(), Some("approve" | "approved"));
    if !is_changes && !is_approve {
        if !is_privileged {
            return Ok(None);
        }
        return build_clear_waits_commit(
            node,
            sf,
            reviewer,
            WAIT_REASON_REVIEWED,
            WaitClearScope::AllHumans,
            true,
        )
        .await;
    }
    // Fail-closed for non-privileged callers: verify the matching canonical verdict edge exists on
    // the task so a spoofed `task.reviewed` event cannot mutate `waiting:*` without a real review.
    if !is_privileged {
        if reviewer.is_empty() {
            return Ok(None);
        }
        let want_kind = if is_changes { EDGE_KIND_REQUESTS_CHANGES } else { EDGE_KIND_APPROVES };
        let want_dst = format!("node:{}", node.id);
        let has_edge = read_edges(
            sf,
            &format!("edges?src={reviewer}&dst={want_dst}&kind={want_kind}"),
        )
        .await?
        .into_iter()
        .any(|e| e.src == reviewer && e.dst == want_dst && e.kind == want_kind);
        if !has_edge {
            return Ok(None);
        }
    }

    let cur = collect_waiting_tags(&node.tags);
    let mut desired = cur.clone();
    let rev_tag = resolve_actor_wait_tag_async(sf, reviewer).await;
    if let Some(ref tag) = rev_tag {
        desired.remove(tag);
    }
    let statuses = statuses_of(&node.tags, &node.body);
    let payload_quorum = ev.payload.get("quorum_met").and_then(Value::as_bool).unwrap_or(false);
    let quorum_met = statuses.contains(STATUS_APPROVED_NAME)
        || (payload_quorum && (is_privileged || !statuses.contains(STATUS_IN_REVIEW_NAME)));
    if is_changes || quorum_met {
        desired.remove("waiting:role:reviewer");
        if is_human_principal(reviewer) {
            desired.remove("waiting:role:human");
        }
    }
    let cur_owner = current_task_assignee_async(sf, &node).await?;
    if is_changes {
        let pool_dispatched = is_pool_dispatched_task(&node);
        let owner_raw = match cur_owner.as_deref() {
            Some(owner) => owner,
            None if pool_dispatched => "role:worker",
            None => node.owner.as_str(),
        };
        if let Some(owner_tag) = resolve_actor_wait_tag_async(sf, owner_raw).await {
            if rev_tag.as_deref() != Some(owner_tag.as_str()) {
                desired.insert(owner_tag);
            }
        }
    }

    let delta = WaitTagDelta::from_sets(&cur, &desired)?;
    if delta.is_empty() {
        return Ok(None);
    }

    let mut tag_sources = BTreeMap::new();
    if !delta.removed.is_empty() {
        if let Ok(Some(entries)) =
            read_state_typed::<Vec<NodeTagEntry>>(sf, &format!("tag_entries:{}", node.id)).await
        {
            for entry in entries {
                if is_waiting_tag(&entry.tag) && !entry.source.trim().is_empty() {
                    tag_sources.insert(entry.tag, entry.source);
                }
            }
        }
    }
    let resolve_fallback = cur_owner
        .filter(|s| !is_store_principal(s))
        .or_else(|| node_wait_requester(&node));
    let open_requester = (!reviewer.is_empty() && !is_store_principal(reviewer))
        .then_some(reviewer)
        .or(resolve_fallback.as_deref());
    let mut ops = Vec::new();
    if !delta.removed.is_empty() {
        let removed_only = WaitTagDelta {
            added: Vec::new(),
            removed: delta.removed.clone(),
            remaining: delta.remaining.clone(),
        };
        ops.extend(removed_only.tag_ops(&node.id, STORE_PRINCIPAL));
    }
    if !delta.added.is_empty() {
        let add_actor = if !reviewer.is_empty() && !is_store_principal(reviewer) {
            reviewer
        } else {
            STORE_PRINCIPAL
        };
        ops.push(CommitOp::AddTags {
            id: node.id.clone(),
            tags: delta.added.clone(),
            actor: add_actor.to_string(),
        });
        if delta.added.iter().any(|t| is_human_wait_tag(t)) {
            ops.extend(plan_attention_tag_ops(&node, add_actor, None, true, false));
        }
    }
    if !delta.removed.is_empty() {
        let removed_only = WaitTagDelta {
            added: Vec::new(),
            removed: delta.removed,
            remaining: delta.remaining.clone(),
        };
        ops.extend(removed_only.event_ops(&WaitEventCtx {
            node_id: &node.id,
            actor: STORE_PRINCIPAL,
            resolved_by: (!reviewer.is_empty()).then_some(reviewer),
            open_reason: None,
            resolve_reason: Some(WAIT_REASON_REVIEWED),
            tag_sources: Some(&tag_sources),
            fallback_requester: resolve_fallback.as_deref(),
            wake_via_lifecycle: true,
        }));
    }
    if !delta.added.is_empty() {
        let event_attention = delta
            .added
            .iter()
            .any(|t| is_human_wait_tag(t))
            .then(|| infer_default_human_attention(&node));
        let added_only = WaitTagDelta {
            added: delta.added,
            removed: Vec::new(),
            remaining: delta.remaining,
        };
        ops.extend(added_only.event_ops_with_attention(
            &WaitEventCtx {
                node_id: &node.id,
                actor: STORE_PRINCIPAL,
                resolved_by: None,
                open_reason: Some(WAIT_REASON_CHANGES_REQUESTED),
                resolve_reason: None,
                tag_sources: None,
                fallback_requester: open_requester,
                wake_via_lifecycle: true,
            },
            event_attention,
        ));
    }
    Ok(Some(
        StoreAfterCommit {
            preconditions: vec![Precondition::NodeVersion { id: node.id, expected: node.version }],
            ops,
            on_ok_emit: Vec::new(),
        }
        .into_event(),
    ))
}

async fn reconcile_diff_wait_after_commit(
    ev: &StoreEvent,
    sf: &StateFn,
) -> Result<Option<Event>, String> {
    let Some(node_id) = diff_wait_event_node_id(ev) else {
        return Ok(None);
    };
    let Some(node) = read_node(sf, &node_id).await?.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    let Some(req) = build_diff_wait_req(ev, &ev.actor, &node)? else {
        return Ok(None);
    };
    if req.clear {
        let reason = req.reason.as_deref().unwrap_or(WAIT_REASON_CLOSED);
        let resolved_by = non_empty_str(&ev.payload, "resolved_by").unwrap_or(ev.actor.as_str());
        return build_clear_waits_commit(node, sf, resolved_by, reason, WaitClearScope::All, false)
            .await;
    }
    let cur = collect_waiting_tags(&node.tags);
    let (mut desired, default_resolve_reason) = compute_desired_tags(&cur, &req)?;
    let mut tag_sources = BTreeMap::new();
    let would_remove: Vec<String> = cur.difference(&desired).cloned().collect();
    if !would_remove.is_empty() {
        if let Ok(Some(entries)) =
            read_state_typed::<Vec<NodeTagEntry>>(sf, &format!("tag_entries:{}", node.id)).await
        {
            for entry in entries {
                if is_waiting_tag(&entry.tag) && !entry.source.trim().is_empty() {
                    tag_sources.insert(entry.tag, entry.source);
                }
            }
        }
        let actor = ev.actor.trim();
        if !is_human_principal(actor) && !is_store_principal(actor) {
            for tag in &would_remove {
                if let Some(src) = tag_sources.get(tag) {
                    if (is_human_principal(src) || is_store_principal(src))
                        && !caller_matches_wait_target_async(sf, actor, tag).await
                    {
                        desired.insert(tag.clone());
                    }
                }
            }
        }
    }
    let delta = WaitTagDelta::from_sets(&cur, &desired)?;
    let remaining_has_human = delta.remaining.iter().any(|t| is_human_wait_tag(t));
    let event_attention = remaining_has_human.then_some(AttentionReason::Review);
    let attn_ops = plan_attention_tag_ops(
        &node,
        STORE_PRINCIPAL,
        event_attention,
        remaining_has_human,
        delta.remaining.is_empty(),
    );
    let emit_put_edges = node_supports_awaits_edge(&node.tags);
    let mut missing_edge_ops = Vec::new();
    if emit_put_edges && delta.is_empty() {
        let existing: BTreeSet<String> =
            read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_AWAITS}", node.id))
                .await?
                .into_iter()
                .map(|e| e.dst)
                .collect();
        for tag in &desired {
            if let Some(dst) = wait_tag_to_actor_handle(tag) {
                if !existing.contains(&dst.as_str()) {
                    if let Ok(op) =
                        CommitOp::put_typed_edge::<AwaitsEdge>(STORE_PRINCIPAL, &node.id, dst)
                    {
                        missing_edge_ops.push(op);
                    }
                }
            }
        }
    }
    if delta.is_empty() && attn_ops.is_empty() && missing_edge_ops.is_empty() {
        return Ok(None);
    }
    let requester = (!ev.actor.trim().is_empty() && !is_store_principal(&ev.actor))
        .then(|| ev.actor.trim().to_string())
        .or_else(|| node_wait_requester(&node));
    let resolved_by = (!ev.actor.trim().is_empty()).then_some(ev.actor.trim());
    let mut ops = delta.tag_ops(&node.id, STORE_PRINCIPAL);
    ops.extend(attn_ops);
    ops.extend(missing_edge_ops);
    ops.extend(delta.event_ops_inner(
        &WaitEventCtx {
            node_id: &node.id,
            actor: STORE_PRINCIPAL,
            resolved_by,
            open_reason: req.reason.as_deref(),
            resolve_reason: req.reason.as_deref().or(Some(default_resolve_reason)),
            tag_sources: Some(&tag_sources),
            fallback_requester: requester.as_deref(),
            wake_via_lifecycle: false,
        },
        event_attention,
        emit_put_edges,
    ));
    Ok(Some(
        StoreAfterCommit {
            preconditions: vec![Precondition::NodeVersion { id: node.id, expected: node.version }],
            ops,
            on_ok_emit: Vec::new(),
        }
        .into_event(),
    ))
}

/// Idempotently reconciles `waiting:*` tags, `attention:*` tags, and typed [`AwaitsEdge`]s on
/// `store.commit.after` for:
/// - terminal close transitions (`node.put` / `node.tags_added`, including `PatchNode`),
/// - `services` & decision request-open events (`input.requested`, `tool_access.requested`,
///   `elevation.requested`, `review.requested`, `digest.created`, `decision.requested`,
///   `task.needs_decision`),
/// - `services` & decision resolve/close events (`input.responded`, `tool_access.resolved`,
///   `elevation.{approved,dropped,expired,consumed}`, `review.responded`,
///   `digest.acknowledged`, `task.reviewed`, `decision.resolved`, `task.decided`), and
/// - direct `wait.opened` / `wait.resolved` transitions emitted by task/message/goal mutations
///   (ensuring [`AwaitsEdge`] and `attention:*` never drift from `waiting:*`).
///
/// Every follow-up commit is CAS-guarded on `Precondition::NodeVersion` and emits paired
/// `wait.opened` / `wait.resolved` events only for tags that actually flip.
pub async fn reconcile_waiting_after_commit(
    payload: &Value,
    sf: &StateFn,
) -> Result<Option<Event>, String> {
    reconcile_waiting_after_commit_with_meta(payload, &Value::Null, sf).await
}

/// Provenance-aware variant of [`reconcile_waiting_after_commit`] that threads
/// `store.commit.after` `event.meta` into human thread-reply wait resolution so `Guest` and
/// `untrusted_data` replies are skipped fail-closed (falling back to bounded `store_members`
/// lookups when both `meta["provenance"]` and `ev.payload["provenance"]` are absent, such as on
/// `node.put` replay).
pub async fn reconcile_waiting_after_commit_with_meta(
    payload: &Value,
    meta: &Value,
    sf: &StateFn,
) -> Result<Option<Event>, String> {
    let Some(ev) = parse_after_event(payload) else {
        return Ok(None);
    };
    match ev.kind.as_str() {
        "node.put" | "node.tags_added" => {
            let Some(node) = read_node(sf, &ev.target).await?.filter(|n| !n.deleted) else {
                return Ok(None);
            };
            if !node_should_clear_waits(&node.tags, &node.body) {
                if ev.kind == "node.put" {
                    return crate::waiting_sync::reconcile_human_reply_after_commit(
                        &ev, meta, &node, sf,
                    )
                    .await;
                }
                return Ok(None);
            }
            let reason = terminal_clear_reason(&node.tags, &node.body);
            let resolved_by = if is_inbox_or_digest(&node.tags) {
                ["resolved_by", "responded_by"]
                    .into_iter()
                    .find_map(|k| non_empty_str(&node.body, k))
                    .unwrap_or(ev.actor.as_str())
                    .to_string()
            } else {
                ev.actor.clone()
            };
            let wake_via_lifecycle = is_tool_access_request_node(&node);
            build_clear_waits_commit(
                node,
                sf,
                &resolved_by,
                reason,
                WaitClearScope::All,
                wake_via_lifecycle,
            )
            .await
        }
        "input.requested"
        | EVENT_TOOL_ACCESS_REQUESTED
        | "elevation.requested"
        | "review.requested"
        | "digest.created" => {
            let Some(node_id) = request_event_node_id(&ev) else {
                return Ok(None);
            };
            let Some(node) = read_node(sf, &node_id).await?.filter(|n| !n.deleted) else {
                return Ok(None);
            };
            if !is_inbox_or_digest(&node.tags) {
                return Ok(None);
            }
            if node_should_clear_waits(&node.tags, &node.body) {
                let reason = terminal_clear_reason(&node.tags, &node.body);
                let resolved_by = ["resolved_by", "responded_by"]
                    .into_iter()
                    .find_map(|k| non_empty_str(&node.body, k))
                    .unwrap_or(STORE_PRINCIPAL)
                    .to_string();
                let wake_via_lifecycle =
                    ev.kind == EVENT_TOOL_ACCESS_REQUESTED || is_tool_access_request_node(&node);
                return build_clear_waits_commit(
                    node,
                    sf,
                    &resolved_by,
                    reason,
                    WaitClearScope::All,
                    wake_via_lifecycle,
                )
                .await;
            }
            if !is_pending_status_value(ev.payload.get("status")) || !is_pending_inbox_node(&node) {
                return Ok(None);
            }
            let mut handles = extract_handles(&ev.payload);
            if !handles.iter().any(|h| h.to_ascii_lowercase().starts_with("human:")) {
                handles.extend(extract_handles(&node.body));
            }
            let attn = open_event_attention_reason(&ev);
            build_open_human_waits_commit(node, sf, &ev, &handles, attn).await
        }
        "decision.requested" | "task.needs_decision" => {
            let Some(node_id) = request_event_node_id(&ev) else {
                return Ok(None);
            };
            let Some(node) = read_node(sf, &node_id).await?.filter(|n| !n.deleted) else {
                return Ok(None);
            };
            if ev.kind == "task.needs_decision" && !node.has_tag("task") {
                return Ok(None);
            }
            if crate::store_rules::rules_is_protected_node(&crate::store_rules::merged_swarm_protected_writes_rules(), Some(&node.id), &node.tags)
            {
                return Ok(None);
            }
            if node_should_clear_waits(&node.tags, &node.body) {
                let reason = terminal_clear_reason(&node.tags, &node.body);
                return build_clear_waits_commit(
                    node,
                    sf,
                    ev.actor.as_str(),
                    reason,
                    WaitClearScope::All,
                    false,
                )
                .await;
            }
            if !is_open_decision_event(&ev, &node) {
                return Ok(None);
            }
            let handles = extract_decision_handles(&ev.payload, &node.body);
            let attn = open_event_attention_reason(&ev);
            build_open_human_waits_commit(node, sf, &ev, &handles, attn).await
        }
        "decision.resolved" | "task.decided" => {
            let Some(node_id) = request_event_node_id(&ev) else {
                return Ok(None);
            };
            let Some(node) = read_node(sf, &node_id).await?.filter(|n| !n.deleted) else {
                return Ok(None);
            };
            if ev.kind == "task.decided" && !node.has_tag("task") {
                return Ok(None);
            }
            let actor = ev.actor.trim();
            if !node_should_clear_waits(&node.tags, &node.body)
                && !is_human_principal(actor)
                && !is_store_principal(actor)
            {
                return Ok(None);
            }
            let resolved_by = if is_store_principal(actor) {
                ["resolved_by", "decided_by", "responded_by"]
                    .into_iter()
                    .find_map(|k| non_empty_str(&ev.payload, k))
                    .unwrap_or(actor)
                    .to_string()
            } else {
                actor.to_string()
            };
            let scope = if node_should_clear_waits(&node.tags, &node.body) {
                WaitClearScope::All
            } else {
                WaitClearScope::DecisionBy(&resolved_by)
            };
            // `task.decided` already emits its own dedicated `WakeRouter` lifecycle wake; suppress
            // duplicate requester wake delivery on the paired `wait.resolved` event.
            build_clear_waits_commit(
                node,
                sf,
                &resolved_by,
                WAIT_REASON_DECIDED,
                scope,
                ev.kind == "task.decided",
            )
            .await
        }
        EVENT_TASK_REVIEWED => reconcile_task_reviewed_after_commit(&ev, sf).await,
        "input.responded"
        | EVENT_TOOL_ACCESS_RESOLVED
        | "elevation.approved"
        | "elevation.dropped"
        | "elevation.expired"
        | "elevation.consumed"
        | "review.responded"
        | "digest.acknowledged" => {
            let Some(node_id) = request_event_node_id(&ev) else {
                return Ok(None);
            };
            let Some(node) = read_node(sf, &node_id).await?.filter(|n| !n.deleted) else {
                return Ok(None);
            };
            if !is_inbox_or_digest(&node.tags) {
                return Ok(None);
            }
            if !node_should_clear_waits(&node.tags, &node.body) {
                let actor = ev.actor.trim();
                let privileged = is_human_principal(actor) || is_store_principal(actor);
                let self_elevation_close =
                    matches!(ev.kind.as_str(), "elevation.dropped" | "elevation.consumed")
                        && !actor.is_empty()
                        && actor == node.owner.trim();
                if !privileged && !self_elevation_close {
                    return Ok(None);
                }
            }
            let reason = resolve_event_reason(&ev);
            let resolved_by = ["resolved_by", "responded_by", "approved_by", "dropped_by"]
                .into_iter()
                .find_map(|k| non_empty_str(&ev.payload, k))
                .unwrap_or(ev.actor.as_str())
                .to_string();
            let wake_via_lifecycle =
                ev.kind == EVENT_TOOL_ACCESS_RESOLVED || is_tool_access_request_node(&node);
            build_clear_waits_commit(
                node,
                sf,
                &resolved_by,
                reason,
                WaitClearScope::All,
                wake_via_lifecycle,
            )
            .await
        }
        EVENT_DIFF_REVIEW_SYNCED
        | EVENT_DIFF_COMMENT_PUBLISHED
        | EVENT_DIFF_COMMENT_REPLIED
        | EVENT_DIFF_COMMENT_DISPATCHED
        | EVENT_DIFF_COMMENT_ADDRESSED
        | EVENT_DIFF_COMMENT_RESOLVED
        | EVENT_DIFF_COMMENT_REOPENED => reconcile_diff_wait_after_commit(&ev, sf).await,
        EVENT_WAIT_OPENED | EVENT_WAIT_RESOLVED => {
            let Some(node_id) = non_empty_str(&ev.payload, "node_id")
                .or_else(|| (!ev.target.trim().is_empty()).then_some(ev.target.trim()))
                .and_then(strip_node_handle)
            else {
                return Ok(None);
            };
            let Some(node) = read_node(sf, &node_id).await?.filter(|n| !n.deleted) else {
                return Ok(None);
            };
            let preserve_stalled = non_empty_str(&ev.payload, "attention_reason")
                == Some(AttentionReason::Stalled.as_str());
            let clear_stalled_when_empty = ev.kind == EVENT_WAIT_RESOLVED && !preserve_stalled;
            sync_awaits_edges_for_node(node, sf, clear_stalled_when_empty).await
        }
        _ => Ok(None),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitingPulseConfig {
    #[serde(default)]
    store: Option<String>,
    #[serde(default)]
    target: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct WaitingPulseRequest {
    #[serde(default)]
    since_ms: Option<u64>,
    #[serde(default)]
    config: Option<WaitingPulseConfig>,
}

fn parse_waiting_pulse_request(raw: &Value) -> Result<WaitingPulseRequest, String> {
    if raw.is_null() {
        return Ok(WaitingPulseRequest::default());
    }
    serde_json::from_value(raw.clone())
        .map_err(|e| format!("invalid {PULSE_COLLECT_WAITING} request: {e}"))
}

pub(crate) fn waiting_pulse_store_hint(raw: &Value) -> Result<Option<String>, String> {
    Ok(parse_waiting_pulse_request(raw)?.config.and_then(|c| c.store))
}

fn truncate_pulse_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn sanitize_pulse_dedup_key(raw: &str) -> String {
    let cleaned: String = raw.trim().chars().filter(|c| !c.is_control()).take(256).collect();
    if cleaned.is_empty() {
        PULSE_SOURCE_WAITING.to_string()
    } else {
        cleaned
    }
}

/// Optional pull contributor handler for [`PULSE_COLLECT_WAITING`] (zero `pulse` crate dep).
///
/// Returns open `waiting:human:<id>` waits (or a single configured non-external `target`)
/// across non-terminal active nodes in the `{ items, cursor }` `CollectResponse` shape,
/// skipping `waiting:external:*` waits and marking P0 human waits `urgent` (else `digest`).
pub fn collect_waiting_for_pulse(store: &dyn StoreBackend, req: &Value) -> Result<Value, String> {
    let parsed = parse_waiting_pulse_request(req)?;
    let since_ms = parsed.since_ms.unwrap_or(0);
    let target_filter = match parsed.config.and_then(|c| c.target) {
        Some(raw) => Some(WaitTarget::parse(&raw)?),
        None => None,
    };
    if target_filter.as_ref().is_some_and(|t| t.kind() == WaitTargetKind::External) {
        return Ok(json!({ "items": [], "cursor": Value::Null }));
    }

    let summaries = list_tag_summaries_backend(store, Some(WAITING_TAG_PREFIX))?;
    let mut candidates: Vec<(WaitTarget, NodeTagEntry)> = Vec::new();
    let mut node_ids = BTreeSet::new();
    for sum in summaries {
        let Ok(target) = WaitTarget::from_tag(&sum.name) else {
            continue;
        };
        if target.kind() == WaitTargetKind::External {
            continue;
        }
        let wanted = match &target_filter {
            Some(f) => &target == f,
            None => target.kind() == WaitTargetKind::Human,
        };
        if !wanted {
            continue;
        }
        for entry in node_tag_entries_backend(store, None, Some(&sum.name), Some(PULSE_TAG_ENTRY_LIMIT))? {
            if entry.created_at.max(0) as u64 >= since_ms {
                node_ids.insert(entry.node_id.clone());
                candidates.push((target.clone(), entry));
            }
        }
    }

    let id_list: Vec<String> = node_ids.into_iter().collect();
    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    for chunk in id_list.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        for res in store.read_snapshot(reads)?.results {
            if let StoreReadResult::Node(Some(n)) = res {
                if !n.deleted && !node_should_clear_waits(&n.tags, &n.body) {
                    nodes.insert(n.id.clone(), n);
                }
            }
        }
    }

    let aod_idx = PulseAodIndex::load(store, &nodes, &candidates)?;
    let mut seen_keys = BTreeSet::new();
    let mut items: Vec<(u8, u64, String, Value)> = Vec::new();
    let mut suppressed_max_ts: Option<u64> = None;
    for (target, entry) in candidates {
        let Some(node) = nodes.get(&entry.node_id) else {
            continue;
        };
        let tag = target.to_tag();
        if !node.has_tag(&tag) {
            continue;
        }
        let ts_ms = entry.created_at.max(0) as u64;
        if aod_idx.is_suppressed_task_mirror(node, &tag) {
            suppressed_max_ts = Some(suppressed_max_ts.map_or(ts_ms, |prev| prev.max(ts_ms)));
            continue;
        }
        let dkey = sanitize_pulse_dedup_key(&format!("wait:{}:{target}", node.id));
        if !seen_keys.insert(dkey.clone()) {
            continue;
        }
        let prio = aod_idx.effective_priority(node);
        let (tier, tier_rank) = if target.kind() == WaitTargetKind::Human && prio == 0 {
            ("urgent", 0u8)
        } else {
            ("digest", 1u8)
        };
        let aod_label;
        let label = if let Some(found) = ["title", "prompt", "summary", "body", "text"]
            .into_iter()
            .find_map(|k| non_empty_str(&node.body, k))
        {
            found
        } else if let Some(fallback) = PulseAodIndex::fallback_label(node) {
            aod_label = fallback;
            aod_label.as_str()
        } else {
            node.id.as_str()
        };
        let requester = (!entry.source.trim().is_empty() && !is_store_principal(&entry.source))
            .then(|| entry.source.trim().to_string())
            .or_else(|| node_wait_requester(node));
        let mut item = json!({
            "source": PULSE_SOURCE_WAITING,
            "dedup_key": dkey,
            "title": truncate_pulse_chars(&format!("Waiting on {target}: {label}"), MAX_PULSE_TITLE_CHARS),
            "tier": tier,
            "timestamp_ms": ts_ms,
            "meta": {
                "kind": PULSE_SOURCE_WAITING,
                "node_id": node.id,
                "wait_target": target,
                "target_kind": target.kind(),
                "target_id": target.id(),
                "priority": prio,
                "requester": requester,
            },
        });
        aod_idx.annotate_item(node, &tag, &mut item);
        if let Some(summary) =
            ["prompt", "summary", "reason"].into_iter().find_map(|k| non_empty_str(&node.body, k))
        {
            item["summary"] = json!(truncate_pulse_chars(summary, MAX_PULSE_SUMMARY_CHARS));
        }
        items.push((tier_rank, ts_ms, dkey, item));
    }

    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    let truncated = items.len() > MAX_PULSE_WAITING_ITEMS;
    if truncated {
        items.truncate(MAX_PULSE_WAITING_ITEMS);
    }
    items.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
    let mut cursor_ts = items.iter().map(|(_, ts, _, _)| *ts).max();
    if !truncated {
        if let Some(sup_ts) = suppressed_max_ts {
            cursor_ts = Some(cursor_ts.map_or(sup_ts, |cur| cur.max(sup_ts)));
        }
    }
    let cursor = cursor_ts.map(|ts| ts.to_string());
    let out_items: Vec<Value> = items.into_iter().map(|(_, _, _, v)| v).collect();
    Ok(json!({
        "items": out_items,
        "cursor": cursor,
    }))
}

const MAX_ACTIVE_WAIT_NODES: usize = 1_024;
const MAX_WAIT_ROOT_HOPS: usize = 8;
const TERMINAL_WORK_WAIT_STATUSES: &[&str] = &[
    "done",
    "closed",
    "resolved",
    "completed",
    "shipped",
    "cancelled",
    "canceled",
    "archived",
    "superseded",
];
const WAIT_MSG_PARENT_KEYS: &[&str] = &["thread_id", "threadId", "replyTo", "parent_id", "parentId"];
const WAIT_WORK_LINK_KEYS: &[&str] = &[
    "origin_message_id",
    "origin_thread_id",
    "origin_node",
    "origin_thread",
    "source_message_id",
    "feedback_id",
    "message_id",
    "thread_id",
    "threadId",
    "node_id",
];

/// Node kind surfaced in [`ActiveWaitNode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActiveWaitNodeKind {
    Message,
    Task,
    Goal,
    Other,
}

/// Typed summary of one non-terminal Store node carrying active `waiting_on` targets,
/// including resolved thread-root / linked-message IDs for Chat rollup without tag parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActiveWaitNode {
    pub node_id: String,
    pub version: u64,
    pub kind: ActiveWaitNodeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Resolved normalized channel slug (`main`, `imp::<plugin>`, or user slug) for Chat rollup
    /// when the client has not hydrated the thread root message locally (e.g. cold non-Chat boot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Per-linked-message channel slugs for work nodes whose linked messages span > 1 channel.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub linked_channels: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_message_ids: Vec<String>,
    pub waiting_on: Vec<WaitTargetView>,
    /// Canonical 4-bucket human `Needs You` classification (`decision | review | triage | stalled`),
    /// or `None` for autonomous agent/role handoffs not requiring human attention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_reason: Option<AttentionReason>,
}

/// Indexed snapshot of active waits across a Store as of `as_of_seq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActiveWaitsSnapshot {
    pub as_of_seq: u64,
    pub items: Vec<ActiveWaitNode>,
}

fn wait_node_channel(node: &Node) -> Option<String> {
    for tag in &node.tags {
        let trimmed = tag.trim();
        if trimmed.len() > TAG_CHANNEL_PREFIX.len()
            && trimmed.is_char_boundary(TAG_CHANNEL_PREFIX.len())
            && trimmed[..TAG_CHANNEL_PREFIX.len()].eq_ignore_ascii_case(TAG_CHANNEL_PREFIX)
        {
            if let Some(scope) = parse_channel_scope(trimmed) {
                if let Some(slug) = scope.strip_prefix(TAG_CHANNEL_PREFIX) {
                    return Some(slug.to_string());
                }
            }
        }
    }
    if let Some(raw) = non_empty_str(&node.body, "channel") {
        if let Some(scope) = parse_channel_scope(raw) {
            if let Some(slug) = scope.strip_prefix(TAG_CHANNEL_PREFIX) {
                return Some(slug.to_string());
            }
        }
    }
    None
}

pub(crate) fn is_wait_message_node(node: &Node) -> bool {
    !is_diff_review_entity_node(node) && (node.has_tag(MESSAGE_TAG) || node.has_tag("post"))
}

pub(crate) fn is_inactive_work_node(node: &Node) -> bool {
    if node.has_tag("superseded")
        || node.body.get("resolved").and_then(Value::as_bool) == Some(true)
        || non_empty_str(&node.body, "superseded_by").is_some()
    {
        return true;
    }
    let is_term = |s: &str| TERMINAL_WORK_WAIT_STATUSES.contains(&s.trim().to_ascii_lowercase().as_str());
    statuses_of(&node.tags, &node.body).iter().any(|s| is_term(s))
        || node.body.get("status").and_then(Value::as_str).is_some_and(is_term)
        || node.tags.iter().any(|t| is_term(t))
}

fn batch_fetch_nodes(
    store: &dyn StoreBackend,
    ids: impl IntoIterator<Item = String>,
    cache: &mut BTreeMap<String, Option<Node>>,
) -> Result<(), String> {
    let missing: Vec<String> = ids
        .into_iter()
        .filter(|id| !id.is_empty() && !cache.contains_key(id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    for chunk in missing.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        for (id, res) in chunk.iter().zip(store.read_snapshot(reads)?.results) {
            let node = match res {
                StoreReadResult::Node(n) => n.filter(|n| !n.deleted),
                _ => None,
            };
            cache.insert(id.clone(), node);
        }
    }
    Ok(())
}

fn batch_fetch_out_edges(
    store: &dyn StoreBackend,
    ids: impl IntoIterator<Item = String>,
    cache: &mut BTreeMap<String, Vec<impromptu_core::state::Edge>>,
) -> Result<(), String> {
    let missing: Vec<String> = ids
        .into_iter()
        .filter(|id| !id.is_empty() && !cache.contains_key(id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    for chunk in missing.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|id| StoreRead::Edges { src: Some(id.clone()), dst: None, kind: None })
            .collect();
        for (id, res) in chunk.iter().zip(store.read_snapshot(reads)?.results) {
            let rows = match res {
                StoreReadResult::Edges(rows) => rows,
                _ => Vec::new(),
            };
            cache.insert(id.clone(), rows);
        }
    }
    Ok(())
}

fn message_parent_candidates(node: &Node, edges: &[impromptu_core::state::Edge]) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        if let Some(id) = strip_node_handle(raw) {
            if id != node.id && !out.contains(&id) {
                out.push(id);
            }
        }
    };
    for key in &WAIT_MSG_PARENT_KEYS[..2] {
        if let Some(raw) = non_empty_str(&node.body, key) {
            push(raw);
        }
    }
    if let Some(parent) = parent_thread_ref(node) {
        push(&parent);
    }
    for key in &WAIT_MSG_PARENT_KEYS[2..] {
        if let Some(raw) = non_empty_str(&node.body, key) {
            push(raw);
        }
    }
    for e in edges {
        if is_reply_edge_kind(&e.kind) && e.dst.starts_with("node:") {
            push(&e.dst);
        }
    }
    for e in edges {
        if e.kind.trim().is_empty() && e.dst.starts_with("node:") {
            push(&e.dst);
        }
    }
    out
}

fn collect_work_link_ids(node: &Node, edges: &[impromptu_core::state::Edge]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut push = |raw: &str| {
        if let Some(id) = strip_node_handle(raw) {
            if id != node.id {
                out.insert(id);
            }
        }
    };
    for key in WAIT_WORK_LINK_KEYS {
        if let Some(raw) = non_empty_str(&node.body, key) {
            push(raw);
        }
    }
    for key in ["origin_message_ids", "origins"] {
        if let Some(arr) = node.body.get(key).and_then(Value::as_array) {
            for raw in arr.iter().filter_map(Value::as_str) {
                push(raw);
            }
        }
    }
    for e in edges {
        if matches!(e.kind.trim(), EDGE_KIND_DERIVED_FROM | "about" | "relates_to" | "origin")
            && e.dst.starts_with("node:")
        {
            push(&e.dst);
        }
    }
    out
}

/// Lists all active non-terminal nodes carrying canonical `waiting:*` tags using only the
/// `waiting:` tag index, resolving unopened reply roots and linked work message IDs.
pub fn list_active_waits(store: &dyn StoreBackend) -> Result<ActiveWaitsSnapshot, String> {
    let as_of_seq = store.head_seq()?;
    let summaries = list_tag_summaries_backend(store, Some(WAITING_TAG_PREFIX))?;
    let mut entries = Vec::new();
    let mut node_ids = BTreeSet::new();
    for sum in summaries {
        if WaitTarget::from_tag(&sum.name).is_err() {
            continue;
        }
        for entry in node_tag_entries_backend(store, None, Some(&sum.name), Some(PULSE_TAG_ENTRY_LIMIT))? {
            if node_ids.len() < MAX_ACTIVE_WAIT_NODES || node_ids.contains(&entry.node_id) {
                node_ids.insert(entry.node_id.clone());
                entries.push(entry);
            }
        }
    }
    if node_ids.is_empty() {
        return Ok(ActiveWaitsSnapshot { as_of_seq, items: Vec::new() });
    }

    let mut node_cache: BTreeMap<String, Option<Node>> = BTreeMap::new();
    let mut edge_cache: BTreeMap<String, Vec<impromptu_core::state::Edge>> = BTreeMap::new();
    batch_fetch_nodes(store, node_ids.iter().cloned(), &mut node_cache)?;

    let mut active: Vec<(String, u64, ActiveWaitNodeKind, Vec<WaitTargetView>)> = Vec::new();
    let mut edge_seeds = Vec::new();
    for id in node_ids {
        let Some(Some(node)) = node_cache.get(&id) else {
            continue;
        };
        if node_should_clear_waits(&node.tags, &node.body) {
            continue;
        }
        let kind = if node.has_tag("task") {
            ActiveWaitNodeKind::Task
        } else if node.has_tag("goal") {
            ActiveWaitNodeKind::Goal
        } else if is_wait_message_node(node) {
            ActiveWaitNodeKind::Message
        } else {
            ActiveWaitNodeKind::Other
        };
        if matches!(kind, ActiveWaitNodeKind::Task | ActiveWaitNodeKind::Goal)
            && is_inactive_work_node(node)
        {
            continue;
        }
        let waiting_on = project_waiting_on_with_entries(&node.id, &node.tags, &entries);
        if waiting_on.is_empty() {
            continue;
        }
        if kind != ActiveWaitNodeKind::Other {
            edge_seeds.push(id.clone());
        }
        active.push((id, node.version, kind, waiting_on));
    }
    if active.is_empty() {
        return Ok(ActiveWaitsSnapshot { as_of_seq, items: Vec::new() });
    }

    batch_fetch_out_edges(store, edge_seeds, &mut edge_cache)?;

    let mut work_links: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut frontier = BTreeSet::new();
    for (id, _, kind, _) in &active {
        match kind {
            ActiveWaitNodeKind::Message => {
                frontier.insert(id.clone());
            }
            ActiveWaitNodeKind::Task | ActiveWaitNodeKind::Goal => {
                if let Some(Some(node)) = node_cache.get(id) {
                    let edges = edge_cache.get(id).map(Vec::as_slice).unwrap_or(&[]);
                    let links = collect_work_link_ids(node, edges);
                    frontier.extend(links.iter().cloned());
                    work_links.insert(id.clone(), links);
                }
            }
            ActiveWaitNodeKind::Other => {}
        }
    }

    let mut expanded = BTreeSet::new();
    for _ in 0..MAX_WAIT_ROOT_HOPS {
        if frontier.is_empty() {
            break;
        }
        batch_fetch_nodes(store, frontier.iter().cloned(), &mut node_cache)?;
        let msg_ids: Vec<String> = frontier
            .into_iter()
            .filter(|id| {
                expanded.insert(id.clone())
                    && node_cache.get(id).and_then(Option::as_ref).is_some_and(is_wait_message_node)
            })
            .collect();
        if msg_ids.is_empty() {
            break;
        }
        batch_fetch_out_edges(store, msg_ids.iter().cloned(), &mut edge_cache)?;
        let mut next = BTreeSet::new();
        for id in msg_ids {
            if let Some(Some(node)) = node_cache.get(&id) {
                let edges = edge_cache.get(&id).map(Vec::as_slice).unwrap_or(&[]);
                for cand in message_parent_candidates(node, edges) {
                    if !expanded.contains(&cand) {
                        next.insert(cand);
                    }
                }
            }
        }
        frontier = next;
    }

    let resolve_root = |start: &str| -> Option<String> {
        let mut cur = start.to_string();
        let mut seen = BTreeSet::new();
        seen.insert(cur.clone());
        for _ in 0..MAX_WAIT_ROOT_HOPS {
            let node = node_cache.get(&cur).and_then(Option::as_ref)?;
            if !is_wait_message_node(node) {
                break;
            }
            let edges = edge_cache.get(&cur).map(Vec::as_slice).unwrap_or(&[]);
            let parent = message_parent_candidates(node, edges).into_iter().find(|cand| {
                !seen.contains(cand)
                    && node_cache
                        .get(cand)
                        .and_then(Option::as_ref)
                        .is_some_and(is_wait_message_node)
            });
            let Some(next) = parent else {
                break;
            };
            seen.insert(next.clone());
            cur = next;
        }
        (cur != start).then_some(cur)
    };

    let mut items = Vec::with_capacity(active.len());
    for (node_id, version, kind, waiting_on) in active {
        let thread_id =
            if kind == ActiveWaitNodeKind::Message { resolve_root(&node_id) } else { None };
        let linked_message_ids: Vec<String> = if let Some(mut links) = work_links.remove(&node_id) {
            links.retain(|id| {
                node_cache.get(id).and_then(Option::as_ref).is_some_and(is_wait_message_node)
            });
            let roots: Vec<String> = links.iter().filter_map(|id| resolve_root(id)).collect();
            links.extend(roots);
            links.remove(&node_id);
            links.into_iter().collect()
        } else {
            Vec::new()
        };
        let msg_channel = |mid: &str, tid: Option<&str>| -> String {
            let direct = node_cache.get(mid).and_then(Option::as_ref).and_then(wait_node_channel);
            let root = tid.and_then(|r| {
                node_cache.get(r).and_then(Option::as_ref).and_then(wait_node_channel)
            });
            direct.or(root).unwrap_or_else(|| "main".to_string())
        };
        let mut linked_channels = BTreeMap::new();
        let channel = match kind {
            ActiveWaitNodeKind::Message => Some(msg_channel(&node_id, thread_id.as_deref())),
            ActiveWaitNodeKind::Task | ActiveWaitNodeKind::Goal => {
                if !linked_message_ids.is_empty() {
                    let mut per_link = BTreeMap::new();
                    let mut distinct = BTreeSet::new();
                    for mid in &linked_message_ids {
                        let root = resolve_root(mid);
                        let ch = msg_channel(mid, root.as_deref());
                        distinct.insert(ch.clone());
                        if let Some(ref r) = root {
                            per_link.entry(r.clone()).or_insert_with(|| ch.clone());
                        }
                        per_link.insert(mid.clone(), ch);
                    }
                    let primary = distinct.iter().next().cloned();
                    if distinct.len() > 1 {
                        linked_channels = per_link;
                    }
                    primary
                } else {
                    node_cache.get(&node_id).and_then(Option::as_ref).and_then(wait_node_channel)
                }
            }
            ActiveWaitNodeKind::Other => {
                node_cache.get(&node_id).and_then(Option::as_ref).and_then(wait_node_channel)
            }
        };
        let attention_reason = node_cache
            .get(&node_id)
            .and_then(Option::as_ref)
            .and_then(classify_human_attention);
        items.push(ActiveWaitNode {
            node_id,
            version,
            kind,
            thread_id,
            channel,
            linked_channels,
            linked_message_ids,
            waiting_on,
            attention_reason,
        });
    }
    Ok(ActiveWaitsSnapshot { as_of_seq, items })
}

/// Reverse host-RPC method used by the L1 `agents` coordinator to delegate
/// `waiting:*` planning and `set_waiting_on` mutations to `packages/swarm`
/// without taking an L1 -> L2 crate dependency.
pub const METHOD_HOST_AGENT_WAITING: &str = "host/agent_waiting";

/// Canonical `waiting:*` tags and paired [`CommitOp`]s (edges + `wait.opened`
/// events) planned for atomic inclusion in a brand-new message node commit.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlannedInitialWaits {
    pub tags: Vec<String>,
    pub ops: Vec<CommitOp>,
}

/// Validates `targets` and plans canonical `waiting:*` tags plus paired
/// `wait.opened` / [`AwaitsEdge`] ops for a new node `node_id` authored by `actor`.
pub fn plan_initial_waiting_ops(
    node_id: &str,
    actor: &str,
    targets: &[String],
) -> Result<PlannedInitialWaits, String> {
    let node_id = validate_id("node_id", node_id)?;
    let actor = impromptu_core::state::canonical_caller_principal(actor)?;
    let desired = parse_waiting_tags(targets)?;
    let delta = WaitTagDelta::from_sets(&BTreeSet::new(), &desired)?;
    if delta.is_empty() {
        return Ok(PlannedInitialWaits::default());
    }
    let ops = delta.event_ops(&WaitEventCtx {
        node_id,
        actor: &actor,
        resolved_by: None,
        open_reason: None,
        resolve_reason: None,
        tag_sources: None,
        fallback_requester: Some(&actor),
        wake_via_lifecycle: false,
    });
    Ok(PlannedInitialWaits { tags: delta.remaining, ops })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum AgentWaitingRpcReq {
    PlanInitial {
        caller: String,
        node_id: String,
        targets: Vec<String>,
    },
    Set {
        caller: String,
        request: SetWaitingOnReq,
    },
}

fn parse_delegated_agent_caller(raw: &str) -> Result<Caller, String> {
    let bare = raw.strip_prefix("agent:").ok_or_else(|| {
        format!("delegated waiting caller '{raw}' must be an agent:<id> principal")
    })?;
    if bare.is_empty() || bare == STORE_PRINCIPAL || bare == "agents" {
        return Err(format!("delegated waiting caller '{raw}' is not permitted"));
    }
    let caller = Caller::agent(bare)?;
    if caller.principal != raw
        || is_human_principal(&caller.principal)
        || is_store_principal(&caller.principal)
    {
        return Err(format!(
            "delegated waiting caller '{raw}' must be a canonical agent:<id> principal"
        ));
    }
    Ok(caller)
}

/// Handles a delegated [`METHOD_HOST_AGENT_WAITING`] RPC payload from the L1
/// `agents` coordinator, strictly restricting `caller` to a canonical
/// non-coordinator `agent:<id>` principal and rejecting `store` overrides.
pub fn handle_agent_waiting_rpc(store: &dyn StoreBackend, params: Value) -> Result<Value, String> {
    let req: AgentWaitingRpcReq = serde_json::from_value(params)
        .map_err(|e| format!("invalid {METHOD_HOST_AGENT_WAITING} params: {e}"))?;
    match req {
        AgentWaitingRpcReq::PlanInitial { caller, node_id, targets } => {
            let caller = parse_delegated_agent_caller(&caller)?;
            let planned = plan_initial_waiting_ops(&node_id, &caller.principal, &targets)?;
            serde_json::to_value(planned).map_err(|e| e.to_string())
        }
        AgentWaitingRpcReq::Set { caller, request } => {
            let caller = parse_delegated_agent_caller(&caller)?;
            if request.store.is_some() {
                return Err("store override is not allowed on delegated waiting mutation".into());
            }
            let res = set_waiting_on(store, &caller, request)?;
            serde_json::to_value(res).map_err(|e| e.to_string())
        }
    }
}
