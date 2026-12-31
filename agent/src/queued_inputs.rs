//! Per-sender `queued_input` draft return, atomic `status:aborted` partial-output
//! preservation, dead-agent fallback reconciliation, and single-device `NodeVersion` CAS claim
//! (`specs/multiplayer-and-durable-turns.md` §2, `INV-MP-04`, `INV-MP-05`).

use impromptu_core::agent::{
    turn_checkpoint_node_id, turn_lease_node_id, PARK_REASON_SELF_UPDATE_DRAIN,
    TURN_CHECKPOINT_STATUS_TAGS,
};
use crate::generate_random_uid as generate_store_uid;
use impromptu_core::state::{
    epoch_now_ms, is_agent_principal, is_human_principal, validate_id, Caller, CommitError,
    CommitOp, EventFilter, EventQuery, FieldType, GraphSchemaRegistry, Handle, Node, NodeKind,
    NodeQuery, NodeSchema, Precondition, StoreBackend, StoreBackendExt, OMITTED_ACTOR,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const NODE_KIND_QUEUED_INPUT: &str = "queued_input";
pub const QUEUED_INPUT_ID_PREFIX: &str = "qinput:";
const MESSAGE_NODE_KIND: &str = "message";
pub const MESSAGE_ID_PREFIX: &str = "msg:";
const REPLIES_TO_EDGE_KIND: &str = "replies_to";
pub const TAG_VISIBILITY_PRIVATE: &str = "visibility:private";
pub const TAG_STATUS_ABORTED: &str = "status:aborted";
pub const AUDIENCE_AGENT: &str = "agent";
pub const AUDIENCE_PEOPLE: &str = "people";
const MAX_TEXT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueuedInputStatus {
    Queued,
    Placed,
    Returned,
    Claimed,
    Kept,
}

impl QueuedInputStatus {
    pub const ALL_STATUS_TAGS: &'static [&'static str] = &[
        "status:queued",
        "status:placed",
        "status:returned",
        "status:claimed",
        "status:kept",
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Placed => "placed",
            Self::Returned => "returned",
            Self::Claimed => "claimed",
            Self::Kept => "kept",
        }
    }

    pub const fn status_tag(self) -> &'static str {
        match self {
            Self::Queued => "status:queued",
            Self::Placed => "status:placed",
            Self::Returned => "status:returned",
            Self::Claimed => "status:claimed",
            Self::Kept => "status:kept",
        }
    }

    pub fn from_status_tag(tag: &str) -> Option<Self> {
        match tag.trim().to_ascii_lowercase().as_str() {
            "status:queued" => Some(Self::Queued),
            "status:placed" => Some(Self::Placed),
            "status:returned" => Some(Self::Returned),
            "status:claimed" => Some(Self::Claimed),
            "status:kept" => Some(Self::Kept),
            _ => None,
        }
    }

    pub fn from_tags(tags: &[String]) -> Result<Self, String> {
        let mut found: Option<Self> = None;
        for tag in tags {
            if tag.starts_with("status:") {
                let parsed = Self::from_status_tag(tag)
                    .ok_or_else(|| format!("unknown queued_input status tag '{tag}'"))?;
                if let Some(prev) = found {
                    if prev != parsed {
                        return Err(format!(
                            "conflicting queued_input status tags '{}' and '{}'",
                            prev.status_tag(),
                            parsed.status_tag()
                        ));
                    }
                }
                found = Some(parsed);
            }
        }
        found.ok_or_else(|| "queued_input node missing required 'status:*' tag".to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnAbortPolicy {
    Return,
    Keep,
}

impl OnAbortPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Return => "return",
            Self::Keep => "keep",
        }
    }

    pub fn default_for_caller(caller: &str) -> Self {
        if is_human_principal(caller) {
            Self::Return
        } else {
            Self::Keep
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueuedInputClaimState {
    None,
    Pending,
    Claimed,
}

impl QueuedInputClaimState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pending => "pending",
            Self::Claimed => "claimed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedInputAttachment {
    pub sha256: String,
    pub name: String,
    pub mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedInputBody {
    pub scope_id: String,
    pub target_agent: String,
    pub sender_principal: String,
    #[serde(default)]
    pub sender_device_id: String,
    #[serde(default)]
    pub client_op_id: String,
    #[serde(default = "default_audience")]
    pub audience: String,
    pub on_abort: OnAbortPolicy,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<QueuedInputAttachment>,
    pub claim_state: QueuedInputClaimState,
    #[serde(default)]
    pub claimed_by_device: Option<String>,
    #[serde(default)]
    pub returned_from_turn_id: Option<String>,
    pub created_at_ms: i64,
}

fn default_audience() -> String {
    AUDIENCE_AGENT.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedInputSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub scope_id: String,
    pub target_agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_principal: Option<String>,
    #[serde(default)]
    pub sender_device_id: String,
    #[serde(default)]
    pub client_op_id: String,
    #[serde(default = "default_audience")]
    pub audience: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_abort: Option<OnAbortPolicy>,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<QueuedInputAttachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedInputRecord {
    pub id: String,
    pub owner: String,
    pub version: u64,
    pub status: QueuedInputStatus,
    pub visibility_private: bool,
    pub body: QueuedInputBody,
}

impl QueuedInputRecord {
    pub fn from_node(node: &Node) -> Result<Self, String> {
        if node.deleted {
            return Err(format!("queued_input '{}' is deleted", node.id));
        }
        if !node.has_tag(NODE_KIND_QUEUED_INPUT) {
            return Err(format!(
                "node '{}' missing '{NODE_KIND_QUEUED_INPUT}' tag",
                node.id
            ));
        }
        let status = QueuedInputStatus::from_tags(&node.tags)?;
        let body: QueuedInputBody = serde_json::from_value(node.body.clone())
            .map_err(|e| format!("invalid queued_input '{}' body: {e}", node.id))?;
        Ok(Self {
            id: node.id.clone(),
            owner: node.owner.clone(),
            version: node.version,
            status,
            visibility_private: node.has_tag(TAG_VISIBILITY_PRIVATE),
            body,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AbortedPartialOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub text: String,
    pub last_trace_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbortTurnParams {
    pub turn_id: String,
    pub scope_id: String,
    pub target_agent: Option<String>,
    pub aborted_by: String,
    pub abort_reason: String,
    pub partial: Option<AbortedPartialOutput>,
    pub lease_precondition: Option<(String, u64)>,
    pub update_turn_checkpoint: bool,
    pub now_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AbortTurnCommitOutcome {
    pub partial_message_id: Option<String>,
    pub returned_input_ids: Vec<String>,
    pub kept_input_ids: Vec<String>,
    pub checkpoint_aborted: bool,
    pub head_seq: u64,
}

/// Validates a `qinput:<suffix>` node ID.
pub fn validate_queued_input_id(raw: &str) -> Result<String, String> {
    let id = validate_id("queued_input id", raw)?;
    let suffix = id.strip_prefix(QUEUED_INPUT_ID_PREFIX).ok_or_else(|| {
        format!("queued_input id '{id}' must start with '{QUEUED_INPUT_ID_PREFIX}'")
    })?;
    if suffix.is_empty()
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "queued_input suffix '{suffix}' must be non-empty [A-Za-z0-9._-]"
        ));
    }
    Ok(id.to_string())
}

/// Registers the declarative `queued_input` [`NodeSchema`] onto `reg`.
pub fn register_queued_input_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    if reg.node_schema(NODE_KIND_QUEUED_INPUT).is_some() {
        return Ok(());
    }
    let schema = NodeSchema::new(NodeKind::new(NODE_KIND_QUEUED_INPUT)?)
        .with_required_fields([
            "scope_id",
            "target_agent",
            "sender_principal",
            "on_abort",
            "text",
            "claim_state",
            "created_at_ms",
        ])
        .with_field_type("scope_id", FieldType::NonEmptyString)
        .with_field_type("target_agent", FieldType::NonEmptyString)
        .with_field_type("sender_principal", FieldType::NonEmptyString)
        .with_field_type("sender_device_id", FieldType::String)
        .with_field_type("client_op_id", FieldType::String)
        .with_field_type("audience", FieldType::NonEmptyString)
        .with_field_type("on_abort", FieldType::NonEmptyString)
        .with_field_type("text", FieldType::String)
        .with_field_type("attachments", FieldType::Array)
        .with_field_type("claim_state", FieldType::NonEmptyString)
        .with_field_type("claimed_by_device", FieldType::String)
        .with_field_type("returned_from_turn_id", FieldType::String)
        .with_field_type("created_at_ms", FieldType::Integer)
        .with_allowed_status_tags(QueuedInputStatus::ALL_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true);
    reg.register_node(schema)
}

fn validate_audience(raw: &str) -> Result<String, CommitError> {
    let clean = raw.trim().to_ascii_lowercase();
    match clean.as_str() {
        AUDIENCE_AGENT | AUDIENCE_PEOPLE => Ok(clean),
        other => Err(CommitError::Validation(format!(
            "invalid queued_input audience '{other}' (expected 'agent' or 'people')"
        ))),
    }
}

fn normalize_non_empty(field: &str, raw: &str) -> Result<String, CommitError> {
    let clean = raw.trim();
    if clean.is_empty() {
        return Err(CommitError::Validation(format!(
            "queued_input '{field}' must not be empty"
        )));
    }
    Ok(clean.to_string())
}

/// Persists a new `queued_input` node in `status:queued`.
///
/// Enforces:
/// - `sender_principal == caller` (never client-spoofed),
/// - `on_abort == "keep"` is mandatory for non-human (`agent:*`) callers,
/// - `qinput:<uuid>` ID prefix and `Precondition::NodeVersion { expected: 0 }`.
pub fn enqueue_queued_input(
    store: &dyn StoreBackend,
    caller: &str,
    spec: QueuedInputSpec,
) -> Result<QueuedInputRecord, CommitError> {
    let caller_clean = caller.trim();
    if caller_clean.is_empty() {
        return Err(CommitError::Validation(
            "caller principal must not be empty".into(),
        ));
    }
    if let Some(ref sp) = spec.sender_principal {
        if sp.trim() != caller_clean {
            return Err(CommitError::PermissionDenied(format!(
                "sender_principal '{}' does not match authenticated caller '{caller_clean}'",
                sp.trim()
            )));
        }
    }
    let scope_id = normalize_non_empty("scope_id", &spec.scope_id)?;
    let target_agent = normalize_non_empty("target_agent", &spec.target_agent)?;
    if !is_agent_principal(&target_agent) {
        return Err(CommitError::Validation(format!(
            "queued_input target_agent '{target_agent}' must be 'agent:*'"
        )));
    }
    let audience = validate_audience(&spec.audience)?;
    let on_abort = spec
        .on_abort
        .unwrap_or_else(|| OnAbortPolicy::default_for_caller(caller_clean));
    if !is_human_principal(caller_clean) && on_abort != OnAbortPolicy::Keep {
        return Err(CommitError::PermissionDenied(format!(
            "non-human caller '{caller_clean}' must emit queued_input with on_abort='keep'"
        )));
    }
    if spec.text.len() > MAX_TEXT_BYTES {
        return Err(CommitError::Validation(
            "queued_input text exceeds 256 KiB".into(),
        ));
    }
    if spec.text.trim().is_empty() && spec.attachments.is_empty() {
        return Err(CommitError::Validation(
            "queued_input requires non-empty text or attachments".into(),
        ));
    }

    let id = match spec.id {
        Some(raw) => validate_queued_input_id(&raw).map_err(CommitError::Validation)?,
        None => {
            let uid = generate_store_uid().map_err(CommitError::Backend)?;
            format!("{QUEUED_INPUT_ID_PREFIX}{uid}")
        }
    };
    let created_at_ms = spec.created_at_ms.unwrap_or_else(epoch_now_ms);
    let body = QueuedInputBody {
        scope_id,
        target_agent,
        sender_principal: caller_clean.to_string(),
        sender_device_id: spec.sender_device_id.trim().to_string(),
        client_op_id: spec.client_op_id.trim().to_string(),
        audience,
        on_abort,
        text: spec.text,
        attachments: spec.attachments,
        claim_state: QueuedInputClaimState::None,
        claimed_by_device: None,
        returned_from_turn_id: None,
        created_at_ms,
    };
    let body_json = serde_json::to_value(&body)
        .map_err(|e| CommitError::Validation(format!("serialize queued_input: {e}")))?;

    let pre = [Precondition::NodeVersion {
        id: id.clone(),
        expected: 0,
    }];
    let ops = [CommitOp::PutNode {
        id: Some(id.clone()),
        tags: vec![
            NODE_KIND_QUEUED_INPUT.to_string(),
            QueuedInputStatus::Queued.status_tag().to_string(),
        ],
        owner: OMITTED_ACTOR.to_string(),
        body: body_json,
    }];
    let caller_obj = Caller::from_external(caller_clean).map_err(CommitError::PermissionDenied)?;
    store.commit_as(&caller_obj, &pre, &ops)?;

    let node = store
        .node_get(&id)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .ok_or_else(|| CommitError::Backend(format!("queued_input '{id}' missing after commit")))?;
    QueuedInputRecord::from_node(&node).map_err(CommitError::Backend)
}

fn query_queued_inputs(
    store: &dyn StoreBackend,
    scope_id: &str,
    status: QueuedInputStatus,
    target_agent: Option<&str>,
    owner_filter: Option<&str>,
) -> Result<Vec<QueuedInputRecord>, CommitError> {
    let nodes = store
        .node_query(NodeQuery {
            tags: vec![
                NODE_KIND_QUEUED_INPUT.to_string(),
                status.status_tag().to_string(),
            ],
            owner: owner_filter.map(str::to_string),
            ..Default::default()
        })
        .map_err(|e| CommitError::Backend(e.to_string()))?;

    let mut out = Vec::new();
    for n in nodes {
        let rec = QueuedInputRecord::from_node(&n).map_err(CommitError::Validation)?;
        if rec.body.scope_id != scope_id {
            continue;
        }
        if let Some(ta) = target_agent {
            if rec.body.target_agent != ta {
                continue;
            }
        }
        if let Some(own) = owner_filter {
            if rec.owner != own {
                continue;
            }
        }
        out.push(rec);
    }
    out.sort_by(|a, b| {
        a.body
            .created_at_ms
            .cmp(&b.body.created_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

/// Lists `queued_input` records in `scope_id` matching `status` (and optional `target_agent`),
/// sorted in ascending causal order (`created_at_ms`, then `id`).
pub fn list_queued_inputs_for_scope(
    store: &dyn StoreBackend,
    scope_id: &str,
    status: QueuedInputStatus,
    target_agent: Option<&str>,
) -> Result<Vec<QueuedInputRecord>, CommitError> {
    let scope_clean = normalize_non_empty("scope_id", scope_id)?;
    query_queued_inputs(store, &scope_clean, status, target_agent, None)
}

/// Lists all `queued_input` records across all scopes targeted to `target_agent` matching `status`,
/// sorted in exact ascending causal order (`created_at_ms`, Store `node.put` `seq`, then `id`).
pub fn list_all_queued_inputs_for_agent(
    store: &dyn StoreBackend,
    target_agent: &str,
    status: QueuedInputStatus,
) -> Result<Vec<QueuedInputRecord>, CommitError> {
    let target_clean = normalize_non_empty("target_agent", target_agent)?;
    let nodes = store
        .node_query(NodeQuery {
            tags: vec![
                NODE_KIND_QUEUED_INPUT.to_string(),
                status.status_tag().to_string(),
            ],
            ..Default::default()
        })
        .map_err(|e| CommitError::Backend(e.to_string()))?;

    let mut out = Vec::new();
    for n in nodes {
        let rec = QueuedInputRecord::from_node(&n).map_err(CommitError::Validation)?;
        if rec.body.target_agent == target_clean {
            out.push(rec);
        }
    }
    if out.len() <= 1 {
        return Ok(out);
    }

    let targets: Vec<String> = out.iter().map(|r| r.id.clone()).collect();
    let mut seq_by_id = std::collections::BTreeMap::new();
    if let Ok(events) = store.events_query(EventQuery {
        any_of: vec![EventFilter {
            kinds: vec!["node.put".to_string()],
            targets,
            ..Default::default()
        }],
        ..Default::default()
    }) {
        for ev in events {
            seq_by_id.entry(ev.target).or_insert(ev.seq);
        }
    }

    out.sort_by(|a, b| {
        a.body
            .created_at_ms
            .cmp(&b.body.created_at_ms)
            .then_with(|| {
                seq_by_id
                    .get(&a.id)
                    .copied()
                    .unwrap_or(u64::MAX)
                    .cmp(&seq_by_id.get(&b.id).copied().unwrap_or(u64::MAX))
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

fn push_queued_transition_ops(
    rec: &QueuedInputRecord,
    turn_id: &str,
    actor: &str,
    preconditions: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
    returned_ids: &mut Vec<String>,
    kept_ids: &mut Vec<String>,
) {
    preconditions.push(Precondition::NodeVersion {
        id: rec.id.clone(),
        expected: rec.version,
    });
    match rec.body.on_abort {
        OnAbortPolicy::Return => {
            ops.push(CommitOp::PatchNode {
                id: rec.id.clone(),
                patch: json!({
                    "returned_from_turn_id": turn_id,
                    "claim_state": QueuedInputClaimState::Pending.as_str(),
                }),
                actor: actor.to_string(),
            });
            ops.push(CommitOp::RemoveTags {
                id: rec.id.clone(),
                tags: vec![QueuedInputStatus::Queued.status_tag().to_string()],
                actor: actor.to_string(),
            });
            ops.push(CommitOp::AddTags {
                id: rec.id.clone(),
                tags: vec![
                    QueuedInputStatus::Returned.status_tag().to_string(),
                    TAG_VISIBILITY_PRIVATE.to_string(),
                ],
                actor: actor.to_string(),
            });
            returned_ids.push(rec.id.clone());
        }
        OnAbortPolicy::Keep => {
            ops.push(CommitOp::RemoveTags {
                id: rec.id.clone(),
                tags: vec![QueuedInputStatus::Queued.status_tag().to_string()],
                actor: actor.to_string(),
            });
            ops.push(CommitOp::AddTags {
                id: rec.id.clone(),
                tags: vec![QueuedInputStatus::Kept.status_tag().to_string()],
                actor: actor.to_string(),
            });
            kept_ids.push(rec.id.clone());
        }
    }
}

fn validate_message_id(raw: &str) -> Result<String, CommitError> {
    let id = validate_id("message id", raw).map_err(CommitError::Validation)?;
    if !id.starts_with(MESSAGE_ID_PREFIX) {
        return Err(CommitError::Validation(format!(
            "partial message id '{id}' must start with '{MESSAGE_ID_PREFIX}'"
        )));
    }
    Ok(id.to_string())
}

fn strip_node_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("node:").unwrap_or(trimmed)
}

fn checkpoint_non_terminal_status_tags(node: &Node) -> Vec<String> {
    node.tags
        .iter()
        .filter(|t| {
            t.starts_with("status:")
                && TURN_CHECKPOINT_STATUS_TAGS.contains(&t.as_str())
                && t.as_str() != TAG_STATUS_ABORTED
        })
        .cloned()
        .collect()
}

fn checkpoint_is_terminal(node: &Node) -> bool {
    node.has_tag("status:done")
        || node.has_tag("status:aborted")
        || node.has_tag("status:failed")
        || matches!(
            node.body.get("phase").and_then(Value::as_str),
            Some("done" | "aborted" | "failed")
        )
}

/// Live-agent atomic turn abort (`INV-MP-04`):
///
/// In a single Store `Commit` batch:
/// 1. If `partial` has `last_trace_seq > 0` and non-empty `text`, creates `message:<uuid>` with
///    `tags: ["message", "status:aborted"]` (plus `channel:<ch>` and `replies_to` edge if
///    threaded), `body: { text, partial: true, abort_reason, aborted_by, turn_id, last_trace_seq, ... }`.
/// 2. Transitions every `status:queued` `queued_input` in `scope_id`:
///    - `on_abort == "return"` -> `status:returned` + `visibility:private` + `returned_from_turn_id` + `claim_state = "pending"` (preserving `node.owner == original_sender`),
///    - `on_abort == "keep"` -> `status:kept`.
/// 3. Updates `turn_checkpoint:<turn_id>` (when present and `update_turn_checkpoint` is true) to
///    `status:aborted`, fenced by `lease_precondition` if supplied.
pub fn abort_turn_atomically(
    store: &dyn StoreBackend,
    executor_principal: &str,
    params: AbortTurnParams,
) -> Result<AbortTurnCommitOutcome, CommitError> {
    let exec_clean = normalize_non_empty("executor_principal", executor_principal)?;
    let turn_id = normalize_non_empty("turn_id", &params.turn_id)?;
    let scope_id = normalize_non_empty("scope_id", &params.scope_id)?;
    let aborted_by = normalize_non_empty("aborted_by", &params.aborted_by)?;
    let abort_reason = if params.abort_reason.trim().is_empty() {
        "user_requested".to_string()
    } else {
        params.abort_reason.trim().to_string()
    };
    let now_ms = params.now_ms.unwrap_or_else(epoch_now_ms);

    let mut preconditions = Vec::new();
    let mut ops = Vec::new();
    let mut outcome = AbortTurnCommitOutcome::default();

    if let Some((lease_id, expected_ver)) = params.lease_precondition {
        preconditions.push(Precondition::NodeVersion {
            id: lease_id,
            expected: expected_ver,
        });
    }

    if let Some(partial) = params.partial {
        if partial.last_trace_seq > 0 && !partial.text.is_empty() {
            if partial.text.len() > MAX_TEXT_BYTES {
                return Err(CommitError::Validation(
                    "aborted partial text exceeds 256 KiB".into(),
                ));
            }
            let msg_id = match partial.message_id {
                Some(raw) => validate_message_id(&raw)?,
                None => {
                    let uid = generate_store_uid().map_err(CommitError::Backend)?;
                    format!("{MESSAGE_ID_PREFIX}{uid}")
                }
            };
            let thread_id = partial
                .thread_id
                .as_deref()
                .map(strip_node_prefix)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let channel = partial
                .channel
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let author = partial
                .author
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&exec_clean)
                .to_string();

            let mut tags = vec![MESSAGE_NODE_KIND.to_string(), TAG_STATUS_ABORTED.to_string()];
            if let Some(ref ch) = channel {
                tags.push(format!("channel:{ch}"));
            }

            let mut body = json!({
                "text": partial.text,
                "partial": true,
                "abort_reason": abort_reason,
                "aborted_by": aborted_by,
                "turn_id": turn_id,
                "last_trace_seq": partial.last_trace_seq,
                "author": author,
                "scope_id": scope_id,
                "created_at": now_ms,
            });
            if let Some(ref tid) = thread_id {
                body["thread_id"] = json!(tid);
            }
            if let Some(ref ch) = channel {
                body["channel"] = json!(ch);
            }

            preconditions.push(Precondition::NodeVersion {
                id: msg_id.clone(),
                expected: 0,
            });
            ops.push(CommitOp::PutNode {
                id: Some(msg_id.clone()),
                tags,
                owner: OMITTED_ACTOR.to_string(),
                body,
            });
            if let Some(ref tid) = thread_id {
                ops.push(CommitOp::PutEdge {
                    actor: exec_clean.clone(),
                    src: msg_id.clone(),
                    dst: Handle::Node(tid.clone()),
                    kind: Some(REPLIES_TO_EDGE_KIND.to_string()),
                });
            }
            outcome.partial_message_id = Some(msg_id);
        }
    }

    if abort_reason != PARK_REASON_SELF_UPDATE_DRAIN {
        let target_filter = params.target_agent.as_deref().map(str::trim);
        let queued =
            query_queued_inputs(store, &scope_id, QueuedInputStatus::Queued, target_filter, None)?;
        for rec in &queued {
            push_queued_transition_ops(
                rec,
                &turn_id,
                &exec_clean,
                &mut preconditions,
                &mut ops,
                &mut outcome.returned_input_ids,
                &mut outcome.kept_input_ids,
            );
        }
    }

    if params.update_turn_checkpoint {
        if let Ok(cp_id) = turn_checkpoint_node_id(&turn_id) {
            if let Some(cp_node) = store
                .node_get(&cp_id)
                .map_err(|e| CommitError::Backend(e.to_string()))?
                .filter(|n| !n.deleted)
            {
                if !checkpoint_is_terminal(&cp_node) {
                    preconditions.push(Precondition::NodeVersion {
                        id: cp_id.clone(),
                        expected: cp_node.version,
                    });
                    ops.push(CommitOp::PatchNode {
                        id: cp_id.clone(),
                        patch: json!({
                            "phase": "aborted",
                            "clean_shutdown": true,
                            "abort_reason": abort_reason,
                            "aborted_by": aborted_by,
                            "updated_at_ms": now_ms,
                        }),
                        actor: exec_clean.clone(),
                    });
                    let old_tags = checkpoint_non_terminal_status_tags(&cp_node);
                    if !old_tags.is_empty() {
                        ops.push(CommitOp::RemoveTags {
                            id: cp_id.clone(),
                            tags: old_tags,
                            actor: exec_clean.clone(),
                        });
                    }
                    ops.push(CommitOp::AddTags {
                        id: cp_id,
                        tags: vec![TAG_STATUS_ABORTED.to_string()],
                        actor: exec_clean.clone(),
                    });
                    outcome.checkpoint_aborted = true;
                }
            }
        }
    }

    if ops.is_empty() && preconditions.is_empty() {
        return Ok(outcome);
    }

    let exec_caller = Caller::from_external(&exec_clean).map_err(CommitError::PermissionDenied)?;
    let res = store.commit_as(&exec_caller, &preconditions, &ops)?;
    outcome.head_seq = res.head_seq;
    Ok(outcome)
}

/// Dead-agent / expired-lease fallback abort path (`§2.1(2)`):
///
/// Marks `turn_checkpoint:<turn_id>` as `status:aborted` (`abort_requested_by = caller`)
/// **without** reading or mutating any `queued_input` nodes belonging to other users.
pub fn request_dead_agent_turn_abort(
    store: &dyn StoreBackend,
    caller: &str,
    turn_id: &str,
    abort_reason: &str,
) -> Result<bool, CommitError> {
    let caller_clean = normalize_non_empty("caller", caller)?;
    let tid = normalize_non_empty("turn_id", turn_id)?;
    let cp_id = turn_checkpoint_node_id(&tid).map_err(CommitError::Validation)?;
    let Some(cp_node) = store
        .node_get(&cp_id)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .filter(|n| !n.deleted)
    else {
        return Ok(false);
    };
    if checkpoint_is_terminal(&cp_node) {
        return Ok(false);
    }

    let now_ms = epoch_now_ms();
    if let Ok(lease_id) = turn_lease_node_id(&tid) {
        if let Some(lease_node) = store
            .node_get(&lease_id)
            .map_err(|e| CommitError::Backend(e.to_string()))?
            .filter(|n| !n.deleted)
        {
            let boot = lease_node
                .body
                .get("holder_boot_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let expires_at_ms = lease_node
                .body
                .get("expires_at_ms")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if !boot.is_empty() && expires_at_ms > now_ms {
                return Err(CommitError::PreconditionFailed(format!(
                    "turn '{tid}' still has an active lease held by boot '{boot}'"
                )));
            }
        }
    }
    let reason = if abort_reason.trim().is_empty() {
        "dead_agent_abort".to_string()
    } else {
        abort_reason.trim().to_string()
    };
    let pre = [Precondition::NodeVersion {
        id: cp_id.clone(),
        expected: cp_node.version,
    }];
    let mut ops = vec![CommitOp::PatchNode {
        id: cp_id.clone(),
        patch: json!({
            "phase": "aborted",
            "clean_shutdown": true,
            "abort_requested_by": caller_clean,
            "abort_reason": reason,
            "updated_at_ms": now_ms,
        }),
        actor: caller_clean.clone(),
    }];
    let old_tags = checkpoint_non_terminal_status_tags(&cp_node);
    if !old_tags.is_empty() {
        ops.push(CommitOp::RemoveTags {
            id: cp_id.clone(),
            tags: old_tags,
            actor: caller_clean.clone(),
        });
    }
    ops.push(CommitOp::AddTags {
        id: cp_id,
        tags: vec![TAG_STATUS_ABORTED.to_string()],
        actor: caller_clean.clone(),
    });

    let caller_obj = Caller::from_external(&caller_clean).map_err(CommitError::PermissionDenied)?;
    store.commit_as(&caller_obj, &pre, &ops)?;
    Ok(true)
}

/// Dead-agent boot reconciliation path (a) (`§2.1(2)`):
///
/// When `target_agent` boots and observes `turn_checkpoint:<turn_id>` in `status:aborted`,
/// seals/returns all `status:queued` inputs in `scope_id` targeted to `agent_principal`
/// (`on_abort == "return"` -> `status:returned` + `visibility:private`, `on_abort == "keep"` ->
/// `status:kept`) preserving `node.owner == original_sender`.
pub fn reconcile_aborted_turn_queued_inputs(
    store: &dyn StoreBackend,
    agent_principal: &str,
    turn_id: &str,
    scope_id: &str,
) -> Result<AbortTurnCommitOutcome, CommitError> {
    let agent_clean = normalize_non_empty("agent_principal", agent_principal)?;
    if !is_agent_principal(&agent_clean) {
        return Err(CommitError::PermissionDenied(format!(
            "reconcile_aborted_turn_queued_inputs requires agent:* principal, got '{agent_clean}'"
        )));
    }
    let tid = normalize_non_empty("turn_id", turn_id)?;
    let cp_id = turn_checkpoint_node_id(&tid).map_err(CommitError::Validation)?;
    let Some(cp_node) = store
        .node_get(&cp_id)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .filter(|n| !n.deleted)
    else {
        return Ok(AbortTurnCommitOutcome::default());
    };
    if !cp_node.has_tag(TAG_STATUS_ABORTED) {
        return Ok(AbortTurnCommitOutcome::default());
    }
    let aborted_by = cp_node
        .body
        .get("abort_requested_by")
        .or_else(|| cp_node.body.get("aborted_by"))
        .and_then(Value::as_str)
        .unwrap_or(&agent_clean)
        .to_string();
    let abort_reason = cp_node
        .body
        .get("abort_reason")
        .and_then(Value::as_str)
        .unwrap_or("dead_agent_abort")
        .to_string();

    abort_turn_atomically(
        store,
        &agent_clean,
        AbortTurnParams {
            turn_id: tid,
            scope_id: scope_id.to_string(),
            target_agent: Some(agent_clean.clone()),
            aborted_by,
            abort_reason,
            partial: None,
            lease_precondition: None,
            update_turn_checkpoint: false,
            now_ms: None,
        },
    )
}

/// Dead-agent sender self-withdrawal path (b) (`§2.1(2)`):
///
/// When `sender_caller`'s own client observes `turn_checkpoint:<turn_id>` in `status:aborted`,
/// self-withdraws **strictly** `node.owner == sender_caller` `status:queued` (`on_abort == "return"`)
/// inputs in `scope_id` into `status:returned` + `visibility:private` via `NodeVersion` CAS.
pub fn self_withdraw_queued_inputs_for_sender(
    store: &dyn StoreBackend,
    sender_caller: &str,
    scope_id: &str,
    turn_id: &str,
) -> Result<Vec<QueuedInputRecord>, CommitError> {
    let caller_clean = normalize_non_empty("sender_caller", sender_caller)?;
    let scope_clean = normalize_non_empty("scope_id", scope_id)?;
    let tid = normalize_non_empty("turn_id", turn_id)?;

    let cp_id = turn_checkpoint_node_id(&tid).map_err(CommitError::Validation)?;
    let Some(cp_node) = store
        .node_get(&cp_id)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .filter(|n| !n.deleted)
    else {
        return Ok(Vec::new());
    };
    if !cp_node.has_tag(TAG_STATUS_ABORTED) {
        return Ok(Vec::new());
    }

    let mine = query_queued_inputs(
        store,
        &scope_clean,
        QueuedInputStatus::Queued,
        None,
        Some(&caller_clean),
    )?;
    let caller_obj = Caller::from_external(&caller_clean).map_err(CommitError::PermissionDenied)?;
    let mut returned = Vec::new();
    for rec in mine {
        if rec.body.on_abort != OnAbortPolicy::Return {
            continue;
        }
        let pre = [Precondition::NodeVersion {
            id: rec.id.clone(),
            expected: rec.version,
        }];
        let ops = [
            CommitOp::PatchNode {
                id: rec.id.clone(),
                patch: json!({
                    "returned_from_turn_id": tid,
                    "claim_state": QueuedInputClaimState::Pending.as_str(),
                }),
                actor: caller_clean.clone(),
            },
            CommitOp::RemoveTags {
                id: rec.id.clone(),
                tags: vec![QueuedInputStatus::Queued.status_tag().to_string()],
                actor: caller_clean.clone(),
            },
            CommitOp::AddTags {
                id: rec.id.clone(),
                tags: vec![
                    QueuedInputStatus::Returned.status_tag().to_string(),
                    TAG_VISIBILITY_PRIVATE.to_string(),
                ],
                actor: caller_clean.clone(),
            },
        ];
        store.commit_as(&caller_obj, &pre, &ops)?;
        let updated = store
            .node_get(&rec.id)
            .map_err(|e| CommitError::Backend(e.to_string()))?
            .ok_or_else(|| CommitError::Backend(format!("queued_input '{}' missing", rec.id)))?;
        returned.push(QueuedInputRecord::from_node(&updated).map_err(CommitError::Backend)?);
    }
    Ok(returned)
}

/// Sender manually withdraws an unplaced `status:queued` input before `Stop` (`§2.2(2)`):
/// `status:queued -> status:returned + visibility:private` via `Precondition::NodeVersion`.
pub fn withdraw_queued_input(
    store: &dyn StoreBackend,
    caller: &str,
    qinput_id: &str,
    expected_version: u64,
) -> Result<QueuedInputRecord, CommitError> {
    let caller_clean = normalize_non_empty("caller", caller)?;
    let id = validate_queued_input_id(qinput_id).map_err(CommitError::Validation)?;
    let node = store
        .node_get(&id)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| CommitError::PreconditionFailed(format!("queued_input '{id}' not found")))?;
    if node.owner != caller_clean {
        return Err(CommitError::PermissionDenied(format!(
            "caller '{caller_clean}' cannot withdraw queued_input '{id}' owned by '{}'",
            node.owner
        )));
    }
    let rec = QueuedInputRecord::from_node(&node).map_err(CommitError::Validation)?;
    if rec.status != QueuedInputStatus::Queued {
        return Err(CommitError::PreconditionFailed(format!(
            "queued_input '{id}' is '{}', expected 'queued'",
            rec.status.as_str()
        )));
    }
    if rec.body.on_abort != OnAbortPolicy::Return {
        return Err(CommitError::PermissionDenied(format!(
            "queued_input '{id}' with on_abort='keep' cannot be withdrawn to private draft"
        )));
    }
    let pre = [Precondition::NodeVersion {
        id: id.clone(),
        expected: expected_version,
    }];
    let ops = [
        CommitOp::PatchNode {
            id: id.clone(),
            patch: json!({
                "claim_state": QueuedInputClaimState::Pending.as_str(),
            }),
            actor: caller_clean.clone(),
        },
        CommitOp::RemoveTags {
            id: id.clone(),
            tags: vec![QueuedInputStatus::Queued.status_tag().to_string()],
            actor: caller_clean.clone(),
        },
        CommitOp::AddTags {
            id: id.clone(),
            tags: vec![
                QueuedInputStatus::Returned.status_tag().to_string(),
                TAG_VISIBILITY_PRIVATE.to_string(),
            ],
            actor: caller_clean.clone(),
        },
    ];
    let caller_obj = Caller::from_external(&caller_clean).map_err(CommitError::PermissionDenied)?;
    store.commit_as(&caller_obj, &pre, &ops)?;
    let updated = store
        .node_get(&id)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .ok_or_else(|| CommitError::Backend(format!("queued_input '{id}' missing")))?;
    QueuedInputRecord::from_node(&updated).map_err(CommitError::Backend)
}

/// Single-device atomic CAS claim (`INV-MP-05`):
///
/// Transitions `status:returned -> status:claimed`, setting `body.claim_state = "claimed"` and
/// `body.claimed_by_device = <device_id>` under `Precondition::NodeVersion { id, expected }`.
/// Strictly checks `node.owner == caller`; concurrent second devices receive `PreconditionFailed`.
pub fn claim_returned_draft(
    store: &dyn StoreBackend,
    caller: &str,
    qinput_id: &str,
    expected_version: u64,
    device_id: &str,
) -> Result<QueuedInputRecord, CommitError> {
    let caller_clean = normalize_non_empty("caller", caller)?;
    let dev_clean = normalize_non_empty("device_id", device_id)?;
    let id = validate_queued_input_id(qinput_id).map_err(CommitError::Validation)?;
    let node = store
        .node_get(&id)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| CommitError::PreconditionFailed(format!("queued_input '{id}' not found")))?;
    if node.owner != caller_clean {
        return Err(CommitError::PermissionDenied(format!(
            "caller '{caller_clean}' cannot claim private draft '{id}'"
        )));
    }
    let rec = QueuedInputRecord::from_node(&node).map_err(CommitError::Validation)?;
    if rec.status != QueuedInputStatus::Returned {
        return Err(CommitError::PreconditionFailed(format!(
            "queued_input '{id}' status is '{}', expected 'returned'",
            rec.status.as_str()
        )));
    }
    let pre = [Precondition::NodeVersion {
        id: id.clone(),
        expected: expected_version,
    }];
    let ops = [
        CommitOp::PatchNode {
            id: id.clone(),
            patch: json!({
                "claim_state": QueuedInputClaimState::Claimed.as_str(),
                "claimed_by_device": dev_clean,
            }),
            actor: caller_clean.clone(),
        },
        CommitOp::RemoveTags {
            id: id.clone(),
            tags: vec![QueuedInputStatus::Returned.status_tag().to_string()],
            actor: caller_clean.clone(),
        },
        CommitOp::AddTags {
            id: id.clone(),
            tags: vec![QueuedInputStatus::Claimed.status_tag().to_string()],
            actor: caller_clean.clone(),
        },
    ];
    let caller_obj = Caller::from_external(&caller_clean).map_err(CommitError::PermissionDenied)?;
    store.commit_as(&caller_obj, &pre, &ops)?;
    let updated = store
        .node_get(&id)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .ok_or_else(|| CommitError::Backend(format!("queued_input '{id}' missing")))?;
    QueuedInputRecord::from_node(&updated).map_err(CommitError::Backend)
}

/// Marks a `status:queued` or `status:kept` input as `status:placed` once consumed into a turn.
pub fn mark_queued_input_placed(
    store: &dyn StoreBackend,
    agent_caller: &str,
    qinput_id: &str,
    expected_version: u64,
) -> Result<QueuedInputRecord, CommitError> {
    if crate::maintenance_drain::is_maintenance_draining(store) {
        return Err(CommitError::PreconditionFailed(
            "system:maintenance is draining; retaining status:queued input".into(),
        ));
    }
    let caller_clean = normalize_non_empty("agent_caller", agent_caller)?;
    let id = validate_queued_input_id(qinput_id).map_err(CommitError::Validation)?;
    let node = store
        .node_get(&id)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| CommitError::PreconditionFailed(format!("queued_input '{id}' not found")))?;
    let rec = QueuedInputRecord::from_node(&node).map_err(CommitError::Validation)?;
    if rec.body.target_agent != caller_clean {
        return Err(CommitError::PermissionDenied(format!(
            "agent '{caller_clean}' cannot mark queued_input '{id}' targeted to '{}' as placed",
            rec.body.target_agent
        )));
    }
    if rec.status != QueuedInputStatus::Queued && rec.status != QueuedInputStatus::Kept {
        return Err(CommitError::PreconditionFailed(format!(
            "queued_input '{id}' status is '{}', expected 'queued' or 'kept'",
            rec.status.as_str()
        )));
    }
    let pre = [Precondition::NodeVersion {
        id: id.clone(),
        expected: expected_version,
    }];
    let ops = [
        CommitOp::RemoveTags {
            id: id.clone(),
            tags: vec![rec.status.status_tag().to_string()],
            actor: caller_clean.clone(),
        },
        CommitOp::AddTags {
            id: id.clone(),
            tags: vec![QueuedInputStatus::Placed.status_tag().to_string()],
            actor: caller_clean.clone(),
        },
    ];
    let caller_obj = Caller::from_external(&caller_clean).map_err(CommitError::PermissionDenied)?;
    store.commit_as(&caller_obj, &pre, &ops)?;
    let updated = store
        .node_get(&id)
        .map_err(|e| CommitError::Backend(e.to_string()))?
        .ok_or_else(|| CommitError::Backend(format!("queued_input '{id}' missing")))?;
    QueuedInputRecord::from_node(&updated).map_err(CommitError::Backend)
}

/// Derives the canonical `scope_id` for a session (`thread:<id>` when threaded, else `session:<id>`).
pub fn scope_id_for_session(session_id: &str, thread_id: Option<&str>) -> String {
    if let Some(tid) = thread_id.map(str::trim).filter(|s| !s.is_empty()) {
        if tid.starts_with("thread:") || tid.starts_with("channel:") || tid.starts_with("session:") {
            tid.to_string()
        } else {
            format!("thread:{tid}")
        }
    } else {
        format!("session:{}", session_id.trim())
    }
}
