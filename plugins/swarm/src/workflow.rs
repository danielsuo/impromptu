//! Canonical typed workflow primitives (`task_create`, `task_update`, `task_review`,
//! `channel_subscribe`, `channel_unsubscribe`) composed over the `impromptu_store` graph.

use super::{
    EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_RELATES_TO, EDGE_KIND_REQUESTS_CHANGES,
    EDGE_KIND_REVIEW_BY, EDGE_KIND_SUBSCRIBES, EDGE_KIND_WORKING_ON, EVENT_KIND_MESSAGE,
};
use crate::actors::{canonical_actor_id, TAG_ACTOR, TAG_AGENT, TAG_HUMAN, TAG_OFFLINE};
use crate::channel_policy::{CHANNEL_POLICY_NAME, TAG_CHANNEL};
use crate::conversation::{is_excluded_chat_post_node, MESSAGE_TAG};
use crate::edges::is_non_post_node;
use crate::goal_sync::TAG_GOAL;
use crate::review_gate::EVENT_TASK_APPROVED;
use crate::task_dispatch::{TAG_CIRCUIT_OPEN, TAG_PARKED};
use impromptu_store::backend::{
    canonical_caller_principal, is_actor_principal, is_human_principal, next_node_id,
    normalize_tag, normalize_tags, opt_trimmed, validate_id, DEFAULT_HUMAN_PRINCIPAL,
    STORE_PRINCIPAL,
};
use impromptu_store::{
    human_caller, list_tag_summaries, next_numbered_id, Caller, CommitError, CommitOp, Edge,
    Handle, Node, NodeQuery, Precondition, Store,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub const TAG_TASK: &str = "task";
pub const TAG_REVIEW: &str = "review";
const TAG_STATE: &str = "state";
/// Durable, CAS-guarded high-water mark node (`{"max_seq": <u64>}`) keeping auto-allocated
/// `task-<N>` IDs strictly monotonic across soft-deletes, store compaction, and worker reaping.
/// Uses the `swarm:` prefix (not `state:store:` or `state:agent:*`) with `tags: ["state"]` so any
/// authenticated caller (including over `RpcStoreBackend` with `ProtectedWrites`) can advance it
/// atomically inside `task_create` while preserving its existing owner.
pub const TASK_SEQ_NODE_ID: &str = "swarm:task_seq";
const TASK_SEQ_BOOTSTRAP_EVENT_PAGE: usize = 5_000;
const TASK_SEQ_BOOTSTRAP_MAX_PAGES: usize = 100;
pub const TAG_PREFIX_WL: &str = "wl:";
pub const TAG_PREFIX_WL_MODEL: &str = "wl:model:";
pub const MAIN_CHANNEL: &str = "main";
pub const MAIN_CHANNEL_TAG: &str = "channel:main";
pub const TAG_PLUGIN_CHANNEL: &str = "plugin_channel";
pub const TAG_USER_CHANNEL: &str = "user_channel";
pub const PLUGIN_CHANNEL_PREFIX: &str = "imp::";
pub const MAX_CHANNEL_DESCRIPTION_CHARS: usize = 240;
pub const EVENT_CHANNEL_CREATED: &str = "channel.created";
pub const EVENT_CHANNEL_UPDATED: &str = "channel.updated";
pub const EVENT_CHANNEL_RENAMED: &str = "channel.renamed";
pub const EVENT_CHANNEL_DELETED: &str = "channel.deleted";
pub const SELF_CLAIM_GRACE_MS: i64 = 60_000;
pub const STALLED_OWNER_STEAL_MS: i64 = 600_000;
const MAX_ACTIVE_FORM_CHARS: usize = 160;
const MAX_TASK_STEPS: usize = 20;
const MAX_TASK_STEP_CHARS: usize = 200;
const MAX_CHANNEL_LEN: usize = 64;
const FORCE_OVERRIDE_ROLES: &[&str] =
    &["role:lead", "role:program_manager", "role:owner", "role:admin"];

pub(crate) fn de_null_vec<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Option::<Vec<String>>::deserialize(d).map(Option::unwrap_or_default)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Todo,
    InProgress,
    InReview,
    Approved,
    Blocked,
    Done,
}

impl TaskStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::InReview => "in_review",
            Self::Approved => "approved",
            Self::Blocked => "blocked",
            Self::Done => "done",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    Changes,
}

impl ReviewVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Changes => "changes",
        }
    }

    pub const fn edge_kind(self) -> &'static str {
        match self {
            Self::Approve => EDGE_KIND_APPROVES,
            Self::Changes => EDGE_KIND_REQUESTS_CHANGES,
        }
    }

    pub const fn opposite(self) -> Self {
        match self {
            Self::Approve => Self::Changes,
            Self::Changes => Self::Approve,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCreateReq {
    pub title: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub status: Option<TaskStatus>,
    #[serde(default)]
    #[schemars(range(min = 0, max = 4))]
    pub priority: Option<u8>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub acceptance: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub tags: Vec<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub reviewers: Vec<String>,
    #[serde(default)]
    pub required_approvals: Option<usize>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub active_form: Option<String>,
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub steps: Vec<String>,
    /// Optional goal binding directive (`"new"`, `"none"`, or an existing goal ID).
    #[serde(default)]
    pub goal_id: Option<String>,
    /// Optional override permitting `goal_id = "none"` on human-originated tasks (enforced by `GoalSync`).
    #[serde(default)]
    pub allow_unbound: bool,
    /// Optional title used when `GoalSync` auto-creates a goal for this task.
    #[serde(default)]
    pub goal_title: Option<String>,
    /// Optional summary used when `GoalSync` auto-creates a goal for this task.
    #[serde(default)]
    pub goal_summary: Option<String>,
    #[serde(default)]
    pub store: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskUpdateReq {
    pub task_id: String,
    #[serde(default)]
    pub status: Option<TaskStatus>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    #[schemars(range(min = 0, max = 4))]
    pub priority: Option<u8>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub acceptance: Option<Vec<String>>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub reviewers: Option<Vec<String>>,
    #[serde(default)]
    pub required_approvals: Option<usize>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub parked_reason: Option<String>,
    /// Optional pending changelist / change identifier produced by this task (pass `""` to clear).
    #[serde(default)]
    pub pending_cl: Option<String>,
    /// Optional outcome resolution marker (e.g. `"already_shipped"` for verified 0-diff tasks; pass `""` to clear).
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub active_form: Option<String>,
    #[serde(default)]
    pub steps: Option<Vec<String>>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub claim_if_unassigned: bool,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub store: Option<String>,
}

impl TaskUpdateReq {
    fn has_audited_mutation(&self) -> bool {
        self.claim_if_unassigned
            || self.status.is_some()
            || self.owner.is_some()
            || self.title.is_some()
            || self.description.is_some()
            || self.priority.is_some()
            || self.channel.is_some()
            || self.thread_id.is_some()
            || self.acceptance.is_some()
            || self.tags.is_some()
            || self.reviewers.is_some()
            || self.required_approvals.is_some()
            || self.model.is_some()
            || self.parked_reason.is_some()
            || self.pending_cl.is_some()
            || self.resolution.is_some()
            || self.comment.as_deref().is_some_and(|s| !s.trim().is_empty())
    }

    pub fn is_quiet_progress_only(&self) -> bool {
        (self.active_form.is_some() || self.steps.is_some()) && !self.has_audited_mutation()
    }

    fn has_any_mutation(&self) -> bool {
        self.has_audited_mutation() || self.active_form.is_some() || self.steps.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskOutcome {
    pub task: Node,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_post_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskReviewReq {
    pub task_id: String,
    pub verdict: ReviewVerdict,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub store: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskReviewOutcome {
    pub task: Node,
    pub review: Node,
    pub edge: Edge,
    pub verdict: ReviewVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retracted_verdict: Option<ReviewVerdict>,
    pub approvals: usize,
    pub outstanding_changes: usize,
    pub required_approvals: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_post_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelSubReq {
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub store: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionStatus {
    Subscribed,
    Unsubscribed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionTargetKind {
    Channel,
    Thread,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSubOutcome {
    pub status: SubscriptionStatus,
    pub target_type: SubscriptionTargetKind,
    pub target_id: String,
    pub scope: String,
    pub subscriber: String,
    pub changed: bool,
    pub opt_out: bool,
}

pub(crate) fn workflow_caller(c: &Caller) -> Result<String, CommitError> {
    if c.principal.trim() == STORE_PRINCIPAL {
        return Err(CommitError::PermissionDenied(
            "permission denied: Swarm tools cannot act as reserved 'store' principal".into(),
        ));
    }
    let actor = canonical_caller_principal(&c.principal).map_err(CommitError::Validation)?;
    if actor == STORE_PRINCIPAL {
        return Err(CommitError::PermissionDenied(
            "permission denied: Swarm tools cannot act as reserved 'store' principal".into(),
        ));
    }
    Ok(actor)
}

pub(crate) fn parse_actor(field: &str, raw: &str) -> Result<String, CommitError> {
    let stripped = raw.trim().trim_start_matches('@').trim();
    if stripped.is_empty() {
        return Err(CommitError::Validation(format!("{field} must not be empty")));
    }
    canonical_actor_id(stripped)
        .map_err(|e| CommitError::Validation(format!("invalid {field} '{raw}': {e}")))
}

fn parse_actor_list(field: &str, items: &[String]) -> Result<Vec<String>, CommitError> {
    let mut out = Vec::new();
    for raw in items {
        if raw.trim().is_empty() {
            continue;
        }
        let aid = parse_actor(field, raw)?;
        if !out.contains(&aid) {
            out.push(aid);
        }
    }
    Ok(out)
}

fn actor_handle(canonical: &str) -> Result<Handle, CommitError> {
    Handle::parse(canonical).map_err(CommitError::Validation)
}

pub(crate) fn clean_multiline(field: &str, raw: &str) -> Result<String, CommitError> {
    let t = raw.trim();
    if t.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
        return Err(CommitError::Validation(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(t.to_string())
}

fn clean_non_empty_multiline(field: &str, raw: &str) -> Result<String, CommitError> {
    let t = clean_multiline(field, raw)?;
    if t.is_empty() {
        return Err(CommitError::Validation(format!("{field} must not be empty")));
    }
    Ok(t)
}

pub(crate) fn clean_single_line(field: &str, raw: &str) -> Result<String, CommitError> {
    let t = raw.trim();
    if t.chars().any(char::is_control) {
        return Err(CommitError::Validation(format!(
            "{field} must be a single line without control characters"
        )));
    }
    Ok(t.to_string())
}

fn validate_priority(p: u8) -> Result<u8, CommitError> {
    if p > 4 {
        Err(CommitError::Validation(format!("priority must be 0..=4 (got {p})")))
    } else {
        Ok(p)
    }
}

/// Returns `true` when `name` is a single lowercase `[a-z0-9_-]+` channel identifier segment.
pub fn is_valid_channel_ident(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// Returns `true` when `name` uses the reserved plugin-contributed `imp::<plugin>` namespace.
pub fn is_valid_plugin_channel_name(name: &str) -> bool {
    name.len() <= MAX_CHANNEL_LEN
        && name.strip_prefix(PLUGIN_CHANNEL_PREFIX).is_some_and(is_valid_channel_ident)
}

/// Returns `true` for either a plain channel name (`[a-z0-9_-]+`) or a plugin-namespaced
/// `imp::<plugin>` channel name within `1..=64` bytes.
pub fn is_valid_channel_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_CHANNEL_LEN
        && (is_valid_channel_ident(name) || is_valid_plugin_channel_name(name))
}

/// Returns `true` when `name` is a canonical user-created channel ID (`1..=64` bytes,
/// `[a-z0-9]` leading/trailing so `normalize_tag("channel:<name>")` never trims `-`,
/// `[a-z0-9_-]` interior, excluding reserved `main` and `imp::*`).
pub fn is_valid_user_channel_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > MAX_CHANNEL_LEN
        || name == MAIN_CHANNEL
        || name.starts_with(PLUGIN_CHANNEL_PREFIX)
        || !is_valid_channel_ident(name)
    {
        return false;
    }
    let bytes = name.as_bytes();
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && (last.is_ascii_lowercase() || last.is_ascii_digit())
}

/// Validated Store projection of a user-created `channel:<name>` node tagged `channel` + `user_channel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredUserChannel {
    pub id: String,
    pub label: String,
    pub description: String,
    pub version: u64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renamed_at: Option<i64>,
}

/// Live content/subscription counts for a channel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelUsageCounts {
    pub message_count: usize,
    pub task_count: usize,
    pub subscription_count: usize,
}

/// Request payload for [`channel_create`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelCreateReq {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// Request payload for [`channel_update`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelUpdateReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

/// Outcome returned by [`channel_update`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelUpdateOutcome {
    pub channel: RegisteredUserChannel,
    pub previous_id: String,
    pub renamed: bool,
    pub changed: bool,
    pub migrated_messages: usize,
    pub migrated_tasks: usize,
    pub migrated_subscriptions: usize,
}

/// Outcome returned by [`channel_delete`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDeleteOutcome {
    pub id: String,
    pub deleted: bool,
    pub moved_messages: usize,
    pub moved_tasks: usize,
    pub removed_subscriptions: usize,
}

/// Typed error returned by user-channel CRUD primitives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelCrudError {
    Invalid(String),
    Protected(String),
    PermissionDenied(String),
    NotFound(String),
    Conflict(String),
    Store(String),
}

impl std::fmt::Display for ChannelCrudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(m)
            | Self::Protected(m)
            | Self::PermissionDenied(m)
            | Self::NotFound(m)
            | Self::Conflict(m)
            | Self::Store(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ChannelCrudError {}

impl From<CommitError> for ChannelCrudError {
    fn from(err: CommitError) -> Self {
        match err {
            CommitError::Validation(m) => Self::Invalid(m),
            CommitError::PermissionDenied(m) => Self::PermissionDenied(m),
            CommitError::Vetoed { .. } => Self::PermissionDenied(err.to_string()),
            CommitError::PreconditionFailed(m) | CommitError::IdempotencyConflict(m) => {
                Self::Conflict(m)
            }
            CommitError::DepthExceeded { .. } => Self::Store(err.to_string()),
            CommitError::Backend(m) => Self::Store(m),
        }
    }
}

/// Validated Store projection of a plugin-contributed `imp::<plugin>` channel node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredPluginChannel {
    pub id: String,
    pub label: String,
    pub description: String,
    pub plugin: String,
    pub enabled: bool,
    pub show_in_chat: bool,
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_about_tags: Vec<String>,
    pub order: i64,
}

/// Parses and validates a Store `channel:imp::<plugin>` node tagged `channel` + `plugin_channel`.
/// Rejects spoofed or mismatched plugin namespaces and fails closed on non-boolean visibility flags.
pub fn parse_plugin_channel_node(node: &Node) -> Option<RegisteredPluginChannel> {
    if node.deleted || !node.has_tag(TAG_CHANNEL) || !node.has_tag(TAG_PLUGIN_CHANNEL) {
        return None;
    }
    let id = node.id.strip_prefix("channel:")?;
    if !is_valid_plugin_channel_name(id) {
        return None;
    }
    let plugin_slug = id.strip_prefix(PLUGIN_CHANNEL_PREFIX)?;
    if node.body.get("source").and_then(Value::as_str) != Some("plugin") {
        return None;
    }
    let plugin = node.body.get("plugin").and_then(Value::as_str)?.trim().to_ascii_lowercase();
    if plugin != plugin_slug {
        return None;
    }
    let enabled = node.body.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let show_in_chat = node.body.get("show_in_chat").and_then(Value::as_bool).unwrap_or(false);
    let visible = enabled
        && show_in_chat
        && node.body.get("visible").and_then(Value::as_bool).unwrap_or(true);
    let label = node
        .body
        .get("label")
        .or_else(|| node.body.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id)
        .to_string();
    let description = node
        .body
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let mut route_about_tags = Vec::new();
    if let Some(arr) = node.body.get("route_about_tags").and_then(Value::as_array) {
        for item in arr {
            if let Some(raw) = item.as_str() {
                if let Ok(tag) = normalize_tag(raw) {
                    if !route_about_tags.contains(&tag) {
                        route_about_tags.push(tag);
                    }
                }
            }
        }
    }
    let order = node.body.get("order").and_then(Value::as_i64).unwrap_or(100);
    Some(RegisteredPluginChannel {
        id: id.to_string(),
        label,
        description,
        plugin,
        enabled,
        show_in_chat,
        visible,
        route_about_tags,
        order,
    })
}

/// Lists all valid plugin-contributed channels currently projected into `store`, ordered by
/// `(order, id)`.
pub fn list_registered_plugin_channels(
    store: &Store,
) -> Result<Vec<RegisteredPluginChannel>, String> {
    let entries = store.tag_entries_page(TAG_PLUGIN_CHANNEL, None, None, Some(64))?;
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in entries {
        if !seen.insert(entry.node_id.clone()) {
            continue;
        }
        if let Some(node) = store.node_get(&entry.node_id)? {
            if let Some(ch) = parse_plugin_channel_node(&node) {
                out.push(ch);
            }
        }
    }
    out.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

/// Returns the matching registered plugin channel ID on `node` (checking `channel:*` tags and
/// `body.channel`), even when that channel is currently hidden, so hidden plugin-channel traffic
/// never leaks into `main`.
pub fn resolve_node_plugin_channel(
    node: &Node,
    registered: &[RegisteredPluginChannel],
) -> Option<String> {
    if registered.is_empty() {
        return None;
    }
    for raw in node.tag_values("channel:") {
        if let Ok(name) = parse_channel_name(raw) {
            if registered.iter().any(|rc| rc.id == name) {
                return Some(name);
            }
        }
    }
    if let Some(raw) = node.body.get("channel").and_then(Value::as_str) {
        if let Ok(name) = parse_channel_name(raw) {
            if registered.iter().any(|rc| rc.id == name) {
                return Some(name);
            }
        }
    }
    None
}

/// Returns the first registered plugin channel whose `route_about_tags` matches `target`.
pub fn resolve_about_tag_plugin_channel(
    target: &Node,
    registered: &[RegisteredPluginChannel],
    require_enabled: bool,
) -> Option<String> {
    if target.deleted {
        return None;
    }
    registered
        .iter()
        .find(|rc| {
            (!require_enabled || rc.enabled)
                && rc.route_about_tags.iter().any(|tag| target.has_tag(tag))
        })
        .map(|rc| rc.id.clone())
}

/// Parses and validates a Store `channel:<name>` node tagged `channel` + `user_channel`.
pub fn parse_user_channel_node(node: &Node) -> Option<RegisteredUserChannel> {
    if node.deleted
        || !node.has_tag(TAG_CHANNEL)
        || !node.has_tag(TAG_USER_CHANNEL)
        || node.has_tag(TAG_PLUGIN_CHANNEL)
    {
        return None;
    }
    let id = node.id.strip_prefix("channel:")?;
    if !is_valid_user_channel_name(id) {
        return None;
    }
    if node.body.get("source").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let label = node
        .body
        .get("label")
        .or_else(|| node.body.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id)
        .to_string();
    let description = node
        .body
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let created_at = node
        .body
        .get("created_at")
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at);
    let updated_at = node
        .body
        .get("updated_at")
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at);
    let created_by = opt_trimmed(node.body.get("created_by").and_then(Value::as_str));
    let renamed_from = opt_trimmed(node.body.get("renamed_from").and_then(Value::as_str))
        .filter(|s| is_valid_user_channel_name(s));
    let renamed_at = node.body.get("renamed_at").and_then(Value::as_i64);
    Some(RegisteredUserChannel {
        id: id.to_string(),
        label,
        description,
        version: node.version,
        created_at,
        updated_at,
        created_by,
        renamed_from,
        renamed_at,
    })
}

/// Lists all valid user-created channels currently stored in `store`, ordered by `id`.
pub fn list_registered_user_channels(
    store: &Store,
) -> Result<Vec<RegisteredUserChannel>, String> {
    let mut nodes = BTreeMap::new();
    collect_nodes_with_tag(store, TAG_USER_CHANNEL, &mut nodes).map_err(|e| e.to_string())?;
    let mut out: Vec<RegisteredUserChannel> =
        nodes.values().filter_map(parse_user_channel_node).collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// Returns the matching registered plugin or user channel ID on `node` (checking `channel:*` tags
/// and `body.channel`). Plugin channels (including hidden ones) take precedence.
pub fn resolve_node_channel(
    node: &Node,
    registered: &[RegisteredPluginChannel],
    user_channels: &[RegisteredUserChannel],
) -> Option<String> {
    if let Some(pc) = resolve_node_plugin_channel(node, registered) {
        return Some(pc);
    }
    if user_channels.is_empty() {
        return None;
    }
    for raw in node.tag_values("channel:") {
        if let Ok(name) = parse_channel_name(raw) {
            if user_channels.iter().any(|uc| uc.id == name) {
                return Some(name);
            }
        }
    }
    if let Some(raw) = node.body.get("channel").and_then(Value::as_str) {
        if let Ok(name) = parse_channel_name(raw) {
            if user_channels.iter().any(|uc| uc.id == name) {
                return Some(name);
            }
        }
    }
    None
}

fn strip_channel_prefix(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower
        .strip_prefix("channel:")
        .or_else(|| lower.strip_prefix('#'))
        .unwrap_or(&lower)
        .trim()
        .to_string()
}

/// Normalizes and validates a channel name (`main`, `[a-z0-9_-]+`, or `imp::<plugin>`).
pub fn parse_channel_name(raw: &str) -> Result<String, CommitError> {
    let stripped = strip_channel_prefix(raw);
    if stripped.is_empty() || stripped.len() > MAX_CHANNEL_LEN {
        return Err(CommitError::Validation(format!(
            "channel name '{raw}' must be 1..={MAX_CHANNEL_LEN} characters"
        )));
    }
    if !is_valid_channel_name(&stripped) {
        return Err(CommitError::Validation(format!(
            "channel name '{raw}' may contain only lowercase letters, digits, '-', '_', or 'imp::<plugin>'"
        )));
    }
    Ok(stripped)
}

/// Normalizes and validates a user-created channel name, rejecting empty, malformed,
/// built-in `main`, and reserved `imp::*` names with user-facing messages.
pub fn parse_user_channel_name(raw: &str) -> Result<String, ChannelCrudError> {
    let stripped = strip_channel_prefix(raw);
    if stripped.is_empty() {
        return Err(ChannelCrudError::Invalid("channel name is required".into()));
    }
    if stripped == MAIN_CHANNEL {
        return Err(ChannelCrudError::Protected(
            "'main' is the built-in default channel and cannot be created or overwritten".into(),
        ));
    }
    if stripped.starts_with(PLUGIN_CHANNEL_PREFIX) {
        return Err(ChannelCrudError::Protected(
            "the 'imp::' prefix is reserved for plugin-managed channels".into(),
        ));
    }
    if stripped.len() > MAX_CHANNEL_LEN {
        return Err(ChannelCrudError::Invalid(format!(
            "channel name must be at most {MAX_CHANNEL_LEN} characters"
        )));
    }
    if !is_valid_user_channel_name(&stripped) {
        return Err(ChannelCrudError::Invalid(
            "channel name must start and end with a letter or number and contain only lowercase letters, numbers, '-', or '_'".into(),
        ));
    }
    Ok(stripped)
}

fn validate_channel_description(raw: &str) -> Result<String, ChannelCrudError> {
    let clean = raw.trim();
    if clean.chars().any(char::is_control) {
        return Err(ChannelCrudError::Invalid(
            "channel topic must be a single line without control characters".into(),
        ));
    }
    let count = clean.chars().count();
    if count > MAX_CHANNEL_DESCRIPTION_CHARS {
        return Err(ChannelCrudError::Invalid(format!(
            "channel topic must be at most {MAX_CHANNEL_DESCRIPTION_CHARS} characters (got {count})"
        )));
    }
    Ok(clean.to_string())
}

/// Resolves `raw` to an enabled registered `imp::<plugin>` channel or a registered user channel
/// in `store`, folding `main`, disabled plugin channels, and every other legacy/unregistered
/// channel name (including `imp::unknown`) to `main` so new writes never disappear.
pub fn canonical_channel_for_store(
    store: &Store,
    raw: Option<&str>,
) -> Result<String, CommitError> {
    if let Some(ch) = opt_trimmed(raw) {
        let parsed = parse_channel_name(&ch)?;
        if parsed != MAIN_CHANNEL {
            let node_id = format!("channel:{parsed}");
            if let Some(node) = store.node_get(&node_id).map_err(CommitError::Backend)? {
                if is_valid_plugin_channel_name(&parsed) {
                    if parse_plugin_channel_node(&node).is_some_and(|rc| rc.enabled) {
                        return Ok(parsed);
                    }
                } else if parse_user_channel_node(&node).is_some() {
                    return Ok(parsed);
                }
            }
        }
    }
    Ok(MAIN_CHANNEL.to_string())
}

pub(crate) fn canonical_main_channel(raw: Option<&str>) -> Result<String, CommitError> {
    if let Some(ch) = opt_trimmed(raw) {
        let _ = parse_channel_name(&ch)?;
    }
    Ok(MAIN_CHANNEL.to_string())
}

fn validate_active_form(raw: &str) -> Result<Option<String>, CommitError> {
    let clean = clean_single_line("active_form", raw)?;
    if clean.is_empty() {
        return Ok(None);
    }
    let count = clean.chars().count();
    if count > MAX_ACTIVE_FORM_CHARS {
        return Err(CommitError::Validation(format!(
            "active_form exceeds {MAX_ACTIVE_FORM_CHARS} characters (got {count})"
        )));
    }
    Ok(Some(clean))
}

fn validate_steps(raw: &[String]) -> Result<Vec<String>, CommitError> {
    if raw.len() > MAX_TASK_STEPS {
        return Err(CommitError::Validation(format!(
            "steps exceeds maximum of {MAX_TASK_STEPS} items (got {})",
            raw.len()
        )));
    }
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        if item.chars().any(char::is_control) {
            return Err(CommitError::Validation(
                "step items must not contain newlines or control characters".into(),
            ));
        }
        let count = item.chars().count();
        if count > MAX_TASK_STEP_CHARS {
            return Err(CommitError::Validation(format!(
                "step item exceeds {MAX_TASK_STEP_CHARS} characters (got {count})"
            )));
        }
        let body = item
            .strip_prefix("[x] ")
            .or_else(|| item.strip_prefix("[~] "))
            .or_else(|| item.strip_prefix("[ ] "))
            .ok_or_else(|| {
                CommitError::Validation(
                    "each step must start with '[x] ', '[~] ', or '[ ] '".into(),
                )
            })?;
        if body.trim().is_empty() {
            return Err(CommitError::Validation("step item description must not be empty".into()));
        }
        out.push(item.clone());
    }
    Ok(out)
}

fn validate_acceptance(raw: &[String]) -> Result<Vec<String>, CommitError> {
    let mut out = Vec::new();
    for item in raw {
        let c = clean_multiline("acceptance", item)?;
        if !c.is_empty() {
            out.push(c);
        }
    }
    Ok(out)
}

fn is_reserved_task_tag(tag: &str) -> bool {
    matches!(tag, TAG_TASK | TAG_PARKED | TAG_CIRCUIT_OPEN)
        || tag == "wl"
        || tag.starts_with(TAG_PREFIX_WL)
        || tag.starts_with("status:")
        || tag.starts_with("priority:")
        || tag.starts_with("channel:")
}

/// Normalizes caller-supplied task topic tags, stripping reserved engine-only `wl:*` lifecycle
/// tags and typed structural tags (`task`, `status:*`, `priority:*`, `channel:*`, `parked`,
/// `circuit-open`) so callers cannot forge engine tags or create duplicate structural tags.
fn sanitize_caller_task_tags(raw: &[String]) -> Result<Vec<String>, CommitError> {
    let mut set = BTreeSet::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if low == "wl" || low.starts_with(TAG_PREFIX_WL) {
            continue;
        }
        let norm = normalize_tag(trimmed).map_err(CommitError::Validation)?;
        if !is_reserved_task_tag(&norm) {
            set.insert(norm);
        }
    }
    Ok(set.into_iter().collect())
}

fn model_to_wl_tag(raw: &str) -> Result<(String, String), CommitError> {
    let trimmed = clean_single_line("model", raw)?;
    if trimmed.is_empty() {
        return Err(CommitError::Validation("model must not be empty".into()));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(CommitError::Validation("model must not contain whitespace".into()));
    }
    let tag = normalize_tag(&format!("{TAG_PREFIX_WL_MODEL}{trimmed}"))
        .map_err(|e| CommitError::Validation(format!("invalid model '{trimmed}': {e}")))?;
    let id = tag
        .strip_prefix(TAG_PREFIX_WL_MODEL)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CommitError::Validation(format!("invalid model '{trimmed}'")))?
        .to_string();
    Ok((id, tag))
}

fn require_existing_thread(store: &Store, raw: &str) -> Result<Node, CommitError> {
    let id = validate_id("thread_id", raw).map_err(CommitError::Validation)?;
    store
        .node_get(id)
        .map_err(CommitError::Backend)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| CommitError::Validation(format!("thread '{id}' not found")))
}

fn require_existing_task(store: &Store, raw: &str) -> Result<Node, CommitError> {
    let id = validate_id("task_id", raw).map_err(CommitError::Validation)?;
    let node = store
        .node_get(id)
        .map_err(CommitError::Backend)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| CommitError::Validation(format!("task '{id}' not found")))?;
    if !node.has_tag(TAG_TASK) {
        return Err(CommitError::Validation(format!("node '{id}' is not a task")));
    }
    Ok(node)
}

pub(crate) fn append_audit_post_ops(
    ops: &mut Vec<CommitOp>,
    actor: &str,
    audit_id: &str,
    task_id: &str,
    parent_thread_id: Option<&str>,
    channel: Option<&str>,
    text: String,
) -> Result<(), CommitError> {
    let mut tags = vec![MESSAGE_TAG.to_string()];
    if let Some(ch) = channel {
        tags.push(format!("channel:{ch}"));
    }
    tags = normalize_tags(&tags).map_err(CommitError::Validation)?;
    let thread_id = parent_thread_id.unwrap_or(audit_id);
    let mut body = json!({ "body": text, "node_id": task_id, "thread_id": thread_id });
    if let Some(ch) = channel {
        body["channel"] = json!(ch);
    }
    ops.push(CommitOp::PutNode {
        id: Some(audit_id.to_string()),
        tags: tags.clone(),
        owner: actor.to_string(),
        body,
    });
    let mut handles = Vec::new();
    if let Some(tid) = parent_thread_id {
        let th = Handle::Node(tid.to_string());
        handles.push(th.as_str());
        ops.push(CommitOp::PutEdge {
            actor: actor.to_string(),
            src: audit_id.to_string(),
            dst: th,
            kind: None,
        });
    }
    if parent_thread_id != Some(task_id) {
        let nh = Handle::Node(task_id.to_string());
        handles.push(nh.as_str());
        ops.push(CommitOp::PutEdge {
            actor: actor.to_string(),
            src: audit_id.to_string(),
            dst: nh,
            kind: None,
        });
    }
    let target_node = parent_thread_id.unwrap_or(task_id);
    let mut payload = json!({
        "tags": tags,
        "message_id": audit_id,
        "author": actor,
        "body": text,
        "node_id": task_id,
        "handles": handles,
    });
    if let Some(tid) = parent_thread_id {
        payload["thread_id"] = json!(tid);
    }
    if let Some(ch) = channel {
        payload["channel"] = json!(ch);
    }
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_KIND_MESSAGE.into(),
        actor: actor.to_string(),
        target: Handle::Node(target_node.to_string()).as_str(),
        payload,
    });
    Ok(())
}

fn validate_custom_task_id(raw: &str) -> Result<String, CommitError> {
    let id = validate_id("id", raw).map_err(CommitError::Validation)?;
    if ["agent:", "human:", "state:", "channel:", "tool:"].iter().any(|p| id.starts_with(p)) {
        return Err(CommitError::Validation(format!(
            "task id '{id}' cannot use reserved namespace prefix"
        )));
    }
    Ok(id.to_string())
}

fn current_task_status(node: &Node) -> String {
    crate::store_util::status_of(&node.tags, &node.body).unwrap_or_else(|| "todo".into())
}

pub(crate) fn current_task_channel(node: &Node) -> Option<String> {
    node.tag_value("channel:").filter(|s| !s.is_empty()).map(str::to_string).or_else(|| {
        node.body.get("channel").and_then(Value::as_str).and_then(|s| parse_channel_name(s).ok())
    })
}

#[derive(Default)]
pub(crate) struct TaskActorEdges {
    forward: Vec<Handle>,
    /// `(raw_src, canonical_actor)` for reverse `actor --kind--> node:<task_id>` edges.
    reverse: Vec<(String, String)>,
    pub(crate) actors: Vec<String>,
}

pub(crate) fn read_task_actor_edges(
    store: &Store,
    task_id: &str,
    kind: &str,
) -> Result<TaskActorEdges, CommitError> {
    let mut out = TaskActorEdges::default();
    for e in store.edge_list_kind(Some(task_id), None, Some(kind)).map_err(CommitError::Backend)? {
        if let Ok(h) = Handle::parse(&e.dst) {
            let s = h.as_str();
            if !out.actors.contains(&s) {
                out.actors.push(s);
            }
            if !out.forward.contains(&h) {
                out.forward.push(h);
            }
        }
    }
    let task_dst = Handle::Node(task_id.to_string()).as_str();
    for e in
        store.edge_list_kind(None, Some(&task_dst), Some(kind)).map_err(CommitError::Backend)?
    {
        if let Ok(aid) = canonical_actor_id(&e.src) {
            if !out.actors.contains(&aid) {
                out.actors.push(aid.clone());
            }
            if !out.reverse.iter().any(|(raw, _)| raw == &e.src) {
                out.reverse.push((e.src, aid));
            }
        }
    }
    Ok(out)
}

fn sync_task_actor_edges(
    ops: &mut Vec<CommitOp>,
    actor: &str,
    task_id: &str,
    kind: &str,
    cur: &TaskActorEdges,
    want_actors: &[String],
) -> Result<(), CommitError> {
    let want: Vec<Handle> =
        want_actors.iter().map(|a| actor_handle(a)).collect::<Result<_, _>>()?;
    let task_handle = Handle::Node(task_id.to_string());
    // Retract reverse `src --kind--> node:<task_id>` edges not in `want_actors`; fail closed if
    // another actor's self-asserted edge cannot be deleted under `ProtectedWrites` actor-subject rules.
    for (raw_src, canon_src) in &cur.reverse {
        if !want_actors.contains(canon_src) {
            let trimmed = raw_src.trim();
            if is_actor_principal(trimmed) && trimmed != actor {
                return Err(CommitError::PermissionDenied(format!(
                    "caller '{actor}' cannot retract reverse '{kind}' edge owned by '{canon_src}' on '{task_id}'"
                )));
            }
            ops.push(CommitOp::DeleteEdge {
                actor: actor.to_string(),
                src: raw_src.clone(),
                dst: task_handle.clone(),
                kind: Some(kind.into()),
            });
        }
    }
    for h in &cur.forward {
        if !want.contains(h) {
            ops.push(CommitOp::DeleteEdge {
                actor: actor.to_string(),
                src: task_id.to_string(),
                dst: h.clone(),
                kind: Some(kind.into()),
            });
        }
    }
    for (want_actor, h) in want_actors.iter().zip(want) {
        let already_reverse = cur.reverse.iter().any(|(_, c)| c == want_actor);
        if !cur.forward.contains(&h) && !already_reverse {
            ops.push(CommitOp::PutEdge {
                actor: actor.to_string(),
                src: task_id.to_string(),
                dst: h,
                kind: Some(kind.into()),
            });
        }
    }
    Ok(())
}

fn current_task_assignees(
    store: &Store,
    node: &Node,
) -> Result<(TaskActorEdges, Option<String>), CommitError> {
    let edges = read_task_actor_edges(store, &node.id, EDGE_KIND_ASSIGNED_TO)?;
    let primary = edges.actors.first().cloned().or_else(|| {
        node.body
            .get("owner")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .and_then(|s| canonical_actor_id(&s).ok())
    });
    Ok((edges, primary))
}

/// Prunes stale `actor --working_on--> node:<other>` edges left behind when another actor closes
/// or reassigns a task (keeping edges on `status:in_review` so implementer self-approval remains
/// blocked, on `status:in_progress` tasks still assigned to `actor`, and on live non-task nodes).
fn append_prune_stale_working_on_ops(
    store: &Store,
    ops: &mut Vec<CommitOp>,
    actor: &str,
    skip_task_id: &str,
) -> Result<(), CommitError> {
    for edge in store
        .edge_list_kind(Some(actor), None, Some(EDGE_KIND_WORKING_ON))
        .map_err(CommitError::Backend)?
    {
        let Ok(Handle::Node(other_id)) = Handle::parse(&edge.dst) else {
            continue;
        };
        if other_id == skip_task_id {
            continue;
        }
        let keep = match store.node_get(&other_id).map_err(CommitError::Backend)? {
            None => false,
            Some(node) if node.deleted => false,
            Some(node) if !node.has_tag(TAG_TASK) => true,
            Some(node) => match current_task_status(&node).as_str() {
                "in_review" => true,
                "in_progress" => {
                    let (edges, primary) = current_task_assignees(store, &node)?;
                    edges.actors.iter().any(|a| a == actor) || primary.as_deref() == Some(actor)
                }
                _ => false,
            },
        };
        if !keep {
            ops.push(CommitOp::DeleteEdge {
                actor: actor.to_string(),
                src: actor.to_string(),
                dst: Handle::Node(other_id),
                kind: Some(EDGE_KIND_WORKING_ON.into()),
            });
        }
    }
    Ok(())
}

/// Finds the first unoccupied `<prefix><N>` (`N >= floor.max(1)`) via exponential gallop + binary
/// search over read-only `node_get` probes (`O(log N)` reads, zero write transactions, no size cliff).
pub(crate) fn next_free_numbered_seq(
    store: &Store,
    prefix: &str,
    floor: usize,
) -> Result<usize, CommitError> {
    next_free_seq_with(prefix, floor, |n| {
        store
            .node_get(&format!("{prefix}{n}"))
            .map(|opt| opt.is_some())
            .map_err(CommitError::Backend)
    })
}

fn next_free_seq_with(
    prefix: &str,
    floor: usize,
    occupied: impl Fn(usize) -> Result<bool, CommitError>,
) -> Result<usize, CommitError> {
    let start = floor.max(1);
    if !occupied(start)? {
        return Ok(start);
    }
    let mut lo = start;
    let mut step = 1usize;
    let mut hi = loop {
        let cand = lo
            .checked_add(step)
            .ok_or_else(|| CommitError::Backend(format!("{prefix} sequence space exhausted")))?;
        if !occupied(cand)? {
            break cand;
        }
        lo = cand;
        step = step.saturating_mul(2);
    };
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if occupied(mid)? {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Ok(hi)
}

fn parse_task_seq(raw: &str) -> Option<usize> {
    let rest = raw.trim().strip_prefix("task-")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<usize>().ok().filter(|&n| n > 0)
}

struct TaskSeqHwm {
    max_seq: usize,
    version: u64,
    owner: Option<String>,
}

fn read_task_seq_hwm(store: &Store) -> Result<TaskSeqHwm, CommitError> {
    let Some(node) = store.node_get(TASK_SEQ_NODE_ID).map_err(CommitError::Backend)? else {
        return Ok(TaskSeqHwm { max_seq: 0, version: 0, owner: None });
    };
    let raw = node.body.get("max_seq").and_then(Value::as_u64).ok_or_else(|| {
        CommitError::Backend(format!("corrupt {TASK_SEQ_NODE_ID}: missing unsigned integer max_seq"))
    })?;
    let max_seq = usize::try_from(raw).map_err(|_| {
        CommitError::Backend(format!("corrupt {TASK_SEQ_NODE_ID}: max_seq {raw} overflows usize"))
    })?;
    let owner = opt_trimmed(Some(node.owner.as_str()));
    Ok(TaskSeqHwm { max_seq, version: node.version, owner })
}

/// One-time read-only scan used only when [`TASK_SEQ_NODE_ID`] does not exist yet (e.g. upgrading a
/// store with previously soft-deleted `task-<N>` rows, since `StoreRead::Node`/`Nodes` exclude
/// `deleted = 1`). Recovers the highest numeric `task-<N>` referenced by retained edges or events.
fn bootstrap_legacy_task_seq_max(store: &Store) -> Result<usize, CommitError> {
    let mut max_seq = 0usize;
    for edge in store.edge_list(None, None).map_err(CommitError::Backend)? {
        if let Some(n) = parse_task_seq(&edge.src) {
            max_seq = max_seq.max(n);
        }
        if let Some(n) = edge.dst.strip_prefix("node:").and_then(parse_task_seq) {
            max_seq = max_seq.max(n);
        }
    }
    let mut cursor = 0u64;
    for _ in 0..TASK_SEQ_BOOTSTRAP_MAX_PAGES {
        let batch = store
            .events_since(cursor, Some(TASK_SEQ_BOOTSTRAP_EVENT_PAGE))
            .map_err(CommitError::Backend)?;
        let Some(last_seq) = batch.last().map(|ev| ev.seq) else {
            break;
        };
        let count = batch.len();
        for ev in batch {
            let target = ev.target.strip_prefix("node:").unwrap_or(&ev.target);
            if let Some(n) = parse_task_seq(target) {
                max_seq = max_seq.max(n);
            }
        }
        if count < TASK_SEQ_BOOTSTRAP_EVENT_PAGE || last_seq <= cursor {
            break;
        }
        cursor = last_seq;
    }
    Ok(max_seq)
}

fn task_seq_occupied(store: &Store, seq: usize) -> Result<bool, CommitError> {
    let id = format!("task-{seq}");
    if store.node_get(&id).map_err(CommitError::Backend)?.is_some() {
        return Ok(true);
    }
    // Treat dangling edges (e.g. prior audit posts or goal/assignment links left by a soft-deleted
    // task) as occupied so auto-allocation never cross-attaches stale history onto a new task.
    let dst = format!("node:{id}");
    if !store.edge_list(None, Some(&dst)).map_err(CommitError::Backend)?.is_empty() {
        return Ok(true);
    }
    Ok(!store.edge_list(Some(&id), None).map_err(CommitError::Backend)?.is_empty())
}

fn task_seq_put_op(hwm: &TaskSeqHwm, actor: &str, max_seq: usize, now_ms: i64) -> CommitOp {
    CommitOp::PutNode {
        id: Some(TASK_SEQ_NODE_ID.to_string()),
        tags: vec![TAG_STATE.to_string()],
        owner: hwm.owner.clone().unwrap_or_else(|| actor.to_string()),
        body: json!({ "max_seq": max_seq as u64, "updated_at_ms": now_ms }),
    }
}

fn task_is_parked(node: &Node) -> bool {
    node.has_tag(TAG_PARKED)
        || node.has_tag(TAG_CIRCUIT_OPEN)
        || node
            .body
            .get("parked_reason")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

fn task_last_activity_ms(node: &Node) -> i64 {
    node.body
        .get("updated_at_ms")
        .and_then(Value::as_i64)
        .map_or(node.updated_at, |ts| ts.max(node.updated_at))
}

fn task_in_progress_since_ms(node: &Node) -> i64 {
    node.body.get("in_progress_at_ms").and_then(Value::as_i64).unwrap_or(node.updated_at)
}

fn owner_is_stalled_for_todo_steal(
    store: &Store,
    task_id: &str,
    owner: &str,
    now_ms: i64,
) -> Result<bool, CommitError> {
    let mut checked = HashSet::new();
    let mut has_fresh_in_progress = false;

    // 1. Uncapped indexed edge lookup (`task -> owner` and `owner -> node:task`) so the oldest
    //    stalled `in_progress` task is never missed even when >500 fresher tasks exist.
    let mut edge_task_ids = BTreeSet::new();
    for e in store
        .edge_list_kind(None, Some(owner), Some(EDGE_KIND_ASSIGNED_TO))
        .map_err(CommitError::Backend)?
    {
        edge_task_ids.insert(e.src);
    }
    for e in store
        .edge_list_kind(Some(owner), None, Some(EDGE_KIND_ASSIGNED_TO))
        .map_err(CommitError::Backend)?
    {
        if let Ok(Handle::Node(tid)) = Handle::parse(&e.dst) {
            edge_task_ids.insert(tid);
        }
    }
    for tid in edge_task_ids {
        if tid == task_id || !checked.insert(tid.clone()) {
            continue;
        }
        if let Some(other) = store.node_get(&tid).map_err(CommitError::Backend)? {
            if !other.deleted
                && other.has_tag(TAG_TASK)
                && current_task_status(&other) == TaskStatus::InProgress.as_str()
            {
                if now_ms.saturating_sub(task_in_progress_since_ms(&other)) > STALLED_OWNER_STEAL_MS
                {
                    return Ok(true);
                }
                has_fresh_in_progress = true;
            }
        }
    }

    // 2. Fallback scan (`limit: Some(500)`) for legacy edge-free tasks carrying only `body.owner`.
    let active = store
        .node_query(NodeQuery {
            tags: vec![TAG_TASK.into(), "status:in_progress".into()],
            limit: Some(500),
            ..Default::default()
        })
        .map_err(CommitError::Backend)?;
    for other in active {
        if other.deleted || other.id == task_id || !checked.insert(other.id.clone()) {
            continue;
        }
        let body_matches = other
            .body
            .get("owner")
            .and_then(Value::as_str)
            .and_then(|s| canonical_actor_id(s).ok())
            .as_deref()
            == Some(owner);
        if body_matches && current_task_assignees(store, &other)?.1.as_deref() == Some(owner) {
            if now_ms.saturating_sub(task_in_progress_since_ms(&other)) > STALLED_OWNER_STEAL_MS {
                return Ok(true);
            }
            has_fresh_in_progress = true;
        }
    }
    if owner.starts_with("agent:") {
        if let Some(actor_node) = store.node_get(owner).map_err(CommitError::Backend)? {
            if !actor_node.deleted && actor_node.has_tag(TAG_ACTOR) {
                if actor_node.has_tag(TAG_OFFLINE) {
                    return Ok(true);
                }
                if !has_fresh_in_progress {
                    let last_seen = actor_node
                        .body
                        .get("heartbeat_ms")
                        .and_then(Value::as_i64)
                        .unwrap_or(actor_node.updated_at);
                    if now_ms.saturating_sub(last_seen) > STALLED_OWNER_STEAL_MS {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

fn validate_self_claim(
    store: &Store,
    task: &Node,
    cur_status: &str,
    cur_owner: Option<&str>,
    actor: &str,
    now_ms: i64,
) -> Result<(), CommitError> {
    if task_is_parked(task) {
        return Err(CommitError::PreconditionFailed(format!(
            "task '{}' is parked and cannot be self-claimed",
            task.id
        )));
    }
    match (cur_status, cur_owner) {
        ("todo", None) => Ok(()),
        ("todo", Some(owner)) if owner != actor => {
            if owner_is_stalled_for_todo_steal(store, &task.id, owner, now_ms)? {
                Ok(())
            } else {
                Err(CommitError::PreconditionFailed(format!(
                    "task '{}' is already assigned to '{owner}' (owner not stalled >10m)",
                    task.id
                )))
            }
        }
        ("in_progress", Some(owner)) if owner != actor => {
            let idle_ms = now_ms.saturating_sub(task_last_activity_ms(task));
            if idle_ms > STALLED_OWNER_STEAL_MS {
                Ok(())
            } else {
                Err(CommitError::PreconditionFailed(format!(
                    "task '{}' is already claimed by '{owner}' (active {}s ago, <= 600s)",
                    task.id,
                    idle_ms / 1000
                )))
            }
        }
        (st, Some(owner)) => Err(CommitError::PreconditionFailed(format!(
            "task '{}' cannot be self-claimed (status: {st}, owner: '{owner}')",
            task.id
        ))),
        (st, None) => Err(CommitError::PreconditionFailed(format!(
            "task '{}' cannot be self-claimed in status '{st}'",
            task.id
        ))),
    }
}

fn can_force_override_grace(store: &Store, actor: &str) -> Result<bool, CommitError> {
    if is_human_principal(actor) {
        return Ok(true);
    }
    let Some(node) = store.node_get(actor).map_err(CommitError::Backend)? else {
        return Ok(false);
    };
    Ok(!node.deleted
        && node.has_tag(TAG_ACTOR)
        && FORCE_OVERRIDE_ROLES.iter().any(|r| node.has_tag(r)))
}

fn check_self_claim_overwrite_grace(
    store: &Store,
    task: &Node,
    cur_owner: Option<&str>,
    actor: &str,
    force: bool,
    now_ms: i64,
) -> Result<(), CommitError> {
    let Some(cur) = cur_owner else {
        return Ok(());
    };
    if cur == actor {
        return Ok(());
    }
    let claimed_by = task.body.get("self_claimed_by").and_then(Value::as_str);
    let claimed_at = task.body.get("self_claimed_at_ms").and_then(Value::as_i64);
    let (Some(cb), Some(at_ms)) = (claimed_by, claimed_at) else {
        return Ok(());
    };
    if cb != cur {
        return Ok(());
    }
    let age_ms = now_ms.saturating_sub(at_ms);
    if age_ms > SELF_CLAIM_GRACE_MS {
        return Ok(());
    }
    if force {
        if can_force_override_grace(store, actor)? {
            return Ok(());
        }
        return Err(CommitError::PermissionDenied(format!(
            "force override of self-claim grace window on '{}' requires human, role:lead, or role:program_manager caller",
            task.id
        )));
    }
    Err(CommitError::PreconditionFailed(format!(
        "self-claim grace window: '{}' was self-claimed by '{cur}' {}s ago (<= 60s); pass force=true to override",
        task.id,
        age_ms / 1000
    )))
}

/// Creates a typed `task` `Node` with canonical `status:*`/`priority:*`/`channel:*` tags, engine
/// `wl:model:<id>` tag (stripping caller-supplied `wl:*`), `assigned_to`/`review_by` edges, and a
/// `[task]` audit message in a single atomic commit.
pub fn task_create(
    store: &Store,
    caller: &Caller,
    req: TaskCreateReq,
) -> Result<TaskOutcome, CommitError> {
    let actor = workflow_caller(caller)?;
    let title = clean_single_line("title", &req.title)?;
    if title.is_empty() {
        return Err(CommitError::Validation("title must not be empty".into()));
    }
    let explicit_id =
        opt_trimmed(req.id.as_deref()).map(|s| validate_custom_task_id(&s)).transpose()?;
    let description = req
        .description
        .as_deref()
        .map(|d| clean_multiline("description", d))
        .transpose()?
        .filter(|s| !s.is_empty());
    let status = req.status.unwrap_or_default();
    let priority = validate_priority(req.priority.unwrap_or(2))?;
    let assignee =
        opt_trimmed(req.owner.as_deref()).map(|o| parse_actor("owner", &o)).transpose()?;
    let parent_thread = opt_trimmed(req.thread_id.as_deref())
        .map(|t| require_existing_thread(store, &t))
        .transpose()?;
    let mut resolved_channel = canonical_channel_for_store(store, req.channel.as_deref())?;
    if resolved_channel == MAIN_CHANNEL {
        let registered = list_registered_plugin_channels(store).map_err(CommitError::Backend)?;
        let user_channels = list_registered_user_channels(store).map_err(CommitError::Backend)?;
        if let Some(ref pt) = parent_thread {
            if let Some(ch) = resolve_node_channel(pt, &registered, &user_channels) {
                resolved_channel = ch;
            }
        }
        if resolved_channel == MAIN_CHANNEL && parent_thread.is_none() {
            if let Some(rc) = registered
                .iter()
                .find(|rc| rc.enabled && rc.route_about_tags.iter().any(|t| t == TAG_TASK))
            {
                resolved_channel = rc.id.clone();
            }
        }
    }
    let channel = Some(resolved_channel);
    let acceptance = validate_acceptance(&req.acceptance)?;
    let topic_tags = sanitize_caller_task_tags(&req.tags)?;
    let reviewers = parse_actor_list("reviewers", &req.reviewers)?;
    let model = opt_trimmed(req.model.as_deref()).map(|m| model_to_wl_tag(&m)).transpose()?;
    let active_form = req.active_form.as_deref().map(validate_active_form).transpose()?.flatten();
    let steps = validate_steps(&req.steps)?;
    let goal_id = opt_trimmed(req.goal_id.as_deref())
        .map(|g| clean_single_line("goal_id", &g))
        .transpose()?;
    let goal_title = req
        .goal_title
        .as_deref()
        .map(|t| clean_single_line("goal_title", t))
        .transpose()?
        .filter(|s| !s.is_empty());
    let goal_summary = req
        .goal_summary
        .as_deref()
        .map(|s| clean_multiline("goal_summary", s))
        .transpose()?
        .filter(|s| !s.is_empty());
    let allow_unbound = req.allow_unbound;

    let now_ms = store.now_ms();
    let mut tags = vec![
        TAG_TASK.to_string(),
        format!("status:{}", status.as_str()),
        format!("priority:{priority}"),
    ];
    if let Some(ref ch) = channel {
        tags.push(format!("channel:{ch}"));
    }
    if let Some((_, ref mtag)) = model {
        tags.push(mtag.clone());
    }
    tags.extend(topic_tags);
    tags = normalize_tags(&tags).map_err(CommitError::Validation)?;

    let parent_tid = parent_thread.as_ref().map(|n| n.id.clone());

    let build_ops = |task_id: &str, aid: &str| -> Result<Vec<CommitOp>, CommitError> {
        let eff_tid = parent_tid.as_deref().unwrap_or(aid);
        let mut obj = Map::new();
        obj.insert("title".into(), json!(title));
        obj.insert("status".into(), json!(status.as_str()));
        obj.insert("priority".into(), json!(priority));
        obj.insert("created_by".into(), json!(actor));
        obj.insert("created_ms".into(), json!(now_ms));
        obj.insert("updated_at_ms".into(), json!(now_ms));
        obj.insert("thread_id".into(), json!(eff_tid));
        if status == TaskStatus::InProgress {
            obj.insert("in_progress_at_ms".into(), json!(now_ms));
        }
        if let Some(ref d) = description {
            obj.insert("description".into(), json!(d));
        }
        if let Some(ref o) = assignee {
            obj.insert("owner".into(), json!(o));
        }
        if let Some(ref ch) = channel {
            obj.insert("channel".into(), json!(ch));
        }
        if !acceptance.is_empty() {
            obj.insert("acceptance".into(), json!(acceptance));
        }
        if !reviewers.is_empty() {
            obj.insert("reviewers".into(), json!(reviewers));
        }
        if let Some(req_app) = req.required_approvals {
            obj.insert("required_approvals".into(), json!(req_app));
        }
        if let Some((ref mid, _)) = model {
            obj.insert("model".into(), json!(mid));
        }
        if let Some(ref af) = active_form {
            obj.insert("active_form".into(), json!(af));
            obj.insert("active_form_at_ms".into(), json!(now_ms));
        }
        if !steps.is_empty() {
            obj.insert("steps".into(), json!(steps));
        }
        if let Some(ref gid) = goal_id {
            obj.insert("goal_id".into(), json!(gid));
        }
        if allow_unbound {
            obj.insert("allow_unbound".into(), json!(true));
        }
        if let Some(ref gt) = goal_title {
            obj.insert("goal_title".into(), json!(gt));
        }
        if let Some(ref gs) = goal_summary {
            obj.insert("goal_summary".into(), json!(gs));
        }

        let mut ops = vec![CommitOp::PutNode {
            id: Some(task_id.to_string()),
            tags: tags.clone(),
            owner: actor.clone(),
            body: Value::Object(obj),
        }];
        if let Some(ref o) = assignee {
            ops.push(CommitOp::PutEdge {
                actor: actor.clone(),
                src: task_id.to_string(),
                dst: actor_handle(o)?,
                kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
            });
            if status == TaskStatus::InProgress && o == &actor {
                ops.push(CommitOp::PutEdge {
                    actor: actor.clone(),
                    src: actor.clone(),
                    dst: Handle::Node(task_id.to_string()),
                    kind: Some(EDGE_KIND_WORKING_ON.into()),
                });
            }
        }
        append_prune_stale_working_on_ops(store, &mut ops, &actor, task_id)?;
        for rev in &reviewers {
            ops.push(CommitOp::PutEdge {
                actor: actor.clone(),
                src: task_id.to_string(),
                dst: actor_handle(rev)?,
                kind: Some(EDGE_KIND_REVIEW_BY.into()),
            });
        }
        let mut meta = vec![status.as_str().to_string(), format!("P{priority}")];
        if let Some(ref o) = assignee {
            meta.push(format!("owner: {o}"));
        }
        if !reviewers.is_empty() {
            meta.push(format!("reviewers: {}", reviewers.join(", ")));
        }
        let audit_text =
            format!("[task] {task_id} created ({}): {title} by {actor}", meta.join(", "));
        append_audit_post_ops(
            &mut ops,
            &actor,
            aid,
            task_id,
            parent_tid.as_deref(),
            channel.as_deref(),
            audit_text,
        )?;
        Ok(ops)
    };

    let commit_caller = Caller::new(&actor);
    let make_pre = |id: &str, aid: &str, seq_ver: Option<u64>| {
        let mut pre = vec![
            Precondition::NodeVersion {
                id: id.to_string(),
                expected: 0,
            },
            Precondition::NodeVersion {
                id: aid.to_string(),
                expected: 0,
            },
        ];
        if let Some(expected) = seq_ver {
            pre.push(Precondition::NodeVersion {
                id: TASK_SEQ_NODE_ID.to_string(),
                expected,
            });
        }
        pre
    };
    let (task_id, audit_id, res) = if let Some(id) = explicit_id {
        let explicit_seq = parse_task_seq(&id);
        let mut legacy_max: Option<usize> = None;
        let mut attempts = 0usize;
        loop {
            let aid = next_node_id(now_ms);
            let mut ops = build_ops(&id, &aid)?;
            let seq_ver = if let Some(n) = explicit_seq {
                let hwm = read_task_seq_hwm(store)?;
                let boot = if hwm.version == 0 {
                    match legacy_max {
                        Some(v) => v,
                        None => *legacy_max.insert(bootstrap_legacy_task_seq_max(store)?),
                    }
                } else {
                    0
                };
                let next_max = n.max(boot);
                if next_max > hwm.max_seq {
                    ops.push(task_seq_put_op(&hwm, &actor, next_max, now_ms));
                    Some(hwm.version)
                } else {
                    None
                }
            } else {
                None
            };
            match store.commit_as(&commit_caller, &make_pre(&id, &aid, seq_ver), &ops) {
                Ok(res) => break (id, aid, res),
                Err(CommitError::PreconditionFailed(msg)) if seq_ver.is_some() && attempts < 64 => {
                    if store.node_get(&id).map_err(CommitError::Backend)?.is_some() {
                        return Err(crate::goal_sync::map_goal_sync_commit_error(
                            CommitError::PreconditionFailed(msg),
                        ));
                    }
                    attempts += 1;
                }
                Err(err) => return Err(crate::goal_sync::map_goal_sync_commit_error(err)),
            }
        }
    } else {
        let existing = store
            .node_query(NodeQuery {
                tags: vec![TAG_TASK.into()],
                limit: Some(500),
                ..Default::default()
            })
            .map_err(CommitError::Backend)?;
        let first = next_numbered_id("task-", existing.iter().map(|n| n.id.as_str()));
        let mut floor = parse_task_seq(&first).unwrap_or(1);
        let mut legacy_max: Option<usize> = None;
        let mut attempts = 0usize;
        loop {
            let hwm = read_task_seq_hwm(store)?;
            let boot = if hwm.version == 0 {
                match legacy_max {
                    Some(v) => v,
                    None => *legacy_max.insert(bootstrap_legacy_task_seq_max(store)?),
                }
            } else {
                0
            };
            floor = floor.max(hwm.max_seq.max(boot).saturating_add(1));
            let seq = next_free_seq_with("task-", floor, |n| task_seq_occupied(store, n))?;
            let id = format!("task-{seq}");
            let aid = next_node_id(now_ms);
            let mut ops = build_ops(&id, &aid)?;
            ops.push(task_seq_put_op(&hwm, &actor, seq.max(hwm.max_seq), now_ms));
            match store.commit_as(&commit_caller, &make_pre(&id, &aid, Some(hwm.version)), &ops) {
                Ok(res) => break (id, aid, res),
                Err(CommitError::PreconditionFailed(_)) if attempts < 64 => {
                    attempts += 1;
                    floor = seq.saturating_add(1);
                }
                Err(err) => return Err(crate::goal_sync::map_goal_sync_commit_error(err)),
            }
        }
    };
    let eff_thread_id = parent_tid.unwrap_or_else(|| audit_id.clone());

    let task = res
        .nodes
        .into_iter()
        .find(|n| n.id == task_id)
        .ok_or_else(|| CommitError::Backend("missing created task node".into()))?;
    Ok(TaskOutcome {
        task,
        owner: assignee,
        reviewers,
        thread_id: Some(eff_thread_id),
        audit_post_id: Some(audit_id),
    })
}

struct TaskTransition<'a> {
    actor: &'a str,
    cur_status: &'a str,
    next_status: &'a str,
    cur_owner: Option<&'a str>,
    next_owner: Option<&'a str>,
    owner_explicit: bool,
    now_ms: i64,
}

struct TaskFieldPatch {
    obj: Map<String, Value>,
    tags: Vec<String>,
    channel: Option<String>,
    reviewers: Option<Vec<String>>,
    changes: Vec<String>,
}

fn set_opt_json(obj: &mut Map<String, Value>, key: &str, val: Option<Value>) {
    match val {
        Some(v) => {
            obj.insert(key.into(), v);
        }
        None => {
            obj.remove(key);
        }
    }
}

fn apply_task_field_patch(
    store: &Store,
    task: &Node,
    req: &TaskUpdateReq,
    tr: &TaskTransition<'_>,
) -> Result<TaskFieldPatch, CommitError> {
    let status_changed = tr.next_status != tr.cur_status;
    let owner_changed = tr.next_owner != tr.cur_owner;
    let mut obj = task.body.as_object().cloned().unwrap_or_default();
    let mut changes = Vec::new();

    if let Some(ref raw) = req.title {
        let t = clean_single_line("title", raw)?;
        if t.is_empty() {
            return Err(CommitError::Validation("title must not be empty".into()));
        }
        obj.insert("title".into(), json!(t));
        changes.push("title".into());
    }
    if let Some(ref raw) = req.description {
        let d = clean_multiline("description", raw)?;
        set_opt_json(&mut obj, "description", (!d.is_empty()).then(|| json!(d)));
        changes.push("description".into());
    }
    let priority_tag = match req.priority {
        Some(p) => {
            validate_priority(p)?;
            obj.insert("priority".into(), json!(p));
            changes.push(format!("P{p}"));
            Some(format!("priority:{p}"))
        }
        None => task.tags.iter().find(|t| t.starts_with("priority:")).cloned(),
    };
    let channel = if let Some(ref raw) = req.channel {
        let next = canonical_channel_for_store(store, Some(raw))?;
        obj.insert("channel".into(), json!(next));
        changes.push(format!("channel: {next}"));
        Some(next)
    } else {
        current_task_channel(task)
    };
    if let Some(ref raw) = req.thread_id {
        if raw.trim().is_empty() {
            obj.remove("thread_id");
            changes.push("thread cleared".into());
        } else {
            let tnode = require_existing_thread(store, raw)?;
            obj.insert("thread_id".into(), json!(tnode.id));
            changes.push(format!("thread: {}", tnode.id));
        }
    }
    if let Some(ref raw) = req.acceptance {
        let acc = validate_acceptance(raw)?;
        set_opt_json(&mut obj, "acceptance", (!acc.is_empty()).then(|| json!(acc)));
        changes.push("acceptance".into());
    }
    if let Some(n) = req.required_approvals {
        obj.insert("required_approvals".into(), json!(n));
        changes.push(format!("required_approvals: {n}"));
    }

    // Preserve engine-owned `wl:*` lifecycle tags, strip caller-supplied `wl:*`, and update
    // `wl:model:<id>` exclusively via `req.model`.
    let preserved_wl: Vec<String> = task
        .tags
        .iter()
        .filter(|t| {
            t.as_str() == "wl"
                || (t.starts_with(TAG_PREFIX_WL) && !t.starts_with(TAG_PREFIX_WL_MODEL))
        })
        .cloned()
        .collect();
    let model_tags: Vec<String> = match req.model.as_deref() {
        None => task.tags.iter().filter(|t| t.starts_with(TAG_PREFIX_WL_MODEL)).cloned().collect(),
        Some(raw) if raw.trim().is_empty() => {
            obj.remove("model");
            changes.push("model cleared".into());
            Vec::new()
        }
        Some(raw) => {
            let (mid, mtag) = model_to_wl_tag(raw)?;
            obj.insert("model".into(), json!(mid));
            changes.push(format!("model: {mid}"));
            vec![mtag]
        }
    };
    // Mutate `TAG_PARKED` / `parked_reason` only when `req.parked_reason` is explicitly passed
    // (`Some("")` clears); status transitions never strip human/store/agent park state silently.
    let parked = match req.parked_reason.as_deref() {
        Some(raw) => {
            let r = clean_single_line("parked_reason", raw)?;
            let is_parked = !r.is_empty();
            changes.push(if is_parked {
                format!("parked: {r}")
            } else {
                "unparked".into()
            });
            set_opt_json(&mut obj, "parked_reason", is_parked.then(|| json!(r)));
            is_parked
        }
        None => task.has_tag(TAG_PARKED),
    };
    if let Some(raw) = req.pending_cl.as_deref() {
        let cl = clean_single_line("pending_cl", raw)?;
        if cl.chars().any(char::is_whitespace) {
            return Err(CommitError::Validation("pending_cl must not contain whitespace".into()));
        }
        changes.push(if cl.is_empty() {
            "pending_cl: cleared".into()
        } else {
            format!("pending_cl: {cl}")
        });
        set_opt_json(&mut obj, "pending_cl", (!cl.is_empty()).then(|| json!(cl)));
    }
    if let Some(raw) = req.resolution.as_deref() {
        let res = clean_single_line("resolution", raw)?;
        if res.chars().any(char::is_whitespace) {
            return Err(CommitError::Validation("resolution must not contain whitespace".into()));
        }
        changes.push(if res.is_empty() {
            "resolution: cleared".into()
        } else {
            format!("resolution: {res}")
        });
        set_opt_json(&mut obj, "resolution", (!res.is_empty()).then(|| json!(res)));
    }
    let topic_tags = match req.tags.as_deref() {
        Some(raw) => {
            changes.push("tags".into());
            sanitize_caller_task_tags(raw)?
        }
        None => task.tags.iter().filter(|t| !is_reserved_task_tag(t)).cloned().collect(),
    };
    match req.active_form.as_deref() {
        Some(raw) => match validate_active_form(raw)? {
            Some(af) => {
                obj.insert("active_form".into(), json!(af));
                obj.insert("active_form_at_ms".into(), json!(tr.now_ms));
            }
            None => {
                obj.remove("active_form");
                obj.remove("active_form_at_ms");
            }
        },
        None if status_changed && tr.next_status == TaskStatus::Done.as_str() => {
            obj.remove("active_form");
            obj.remove("active_form_at_ms");
        }
        None => {}
    }
    if let Some(ref raw) = req.steps {
        let st = validate_steps(raw)?;
        set_opt_json(&mut obj, "steps", (!st.is_empty()).then(|| json!(st)));
    }
    if req.claim_if_unassigned {
        obj.insert("self_claimed_by".into(), json!(tr.actor));
        obj.insert("self_claimed_at_ms".into(), json!(tr.now_ms));
        changes.push(match tr.cur_owner {
            Some(prev) => format!("self-claimed by {} from stalled {prev}", tr.actor),
            None => format!("self-claimed by {}", tr.actor),
        });
    } else if tr.owner_explicit && owner_changed {
        obj.remove("self_claimed_by");
        obj.remove("self_claimed_at_ms");
        changes
            .push(tr.next_owner.map_or_else(|| "owner cleared".into(), |o| format!("owner: {o}")));
    }
    set_opt_json(&mut obj, "owner", tr.next_owner.map(|o| json!(o)));
    if status_changed || obj.contains_key("status") {
        obj.insert("status".into(), json!(tr.next_status));
    }
    if status_changed {
        changes.push(format!("{} -> {}", tr.cur_status, tr.next_status));
    }
    if tr.next_status == TaskStatus::InProgress.as_str() {
        if status_changed || req.claim_if_unassigned || owner_changed {
            obj.insert("in_progress_at_ms".into(), json!(tr.now_ms));
        }
    } else {
        obj.remove("in_progress_at_ms");
    }
    obj.insert("updated_at_ms".into(), json!(tr.now_ms));

    let reviewers = req
        .reviewers
        .as_deref()
        .map(|raw| {
            let list = parse_actor_list("reviewers", raw)?;
            set_opt_json(&mut obj, "reviewers", (!list.is_empty()).then(|| json!(list)));
            changes.push("reviewers".into());
            Ok::<_, CommitError>(list)
        })
        .transpose()?;

    let mut tags = vec![TAG_TASK.to_string(), format!("status:{}", tr.next_status)];
    tags.extend(priority_tag);
    tags.extend(channel.as_deref().map(|c| format!("channel:{c}")));
    if parked {
        tags.push(TAG_PARKED.into());
    }
    if task.has_tag(TAG_CIRCUIT_OPEN) {
        tags.push(TAG_CIRCUIT_OPEN.into());
    }
    tags.extend(preserved_wl);
    tags.extend(model_tags);
    tags.extend(topic_tags);
    let tags = normalize_tags(&tags).map_err(CommitError::Validation)?;

    Ok(TaskFieldPatch {
        obj,
        tags,
        channel,
        reviewers,
        changes,
    })
}

/// Partially updates a `task` `Node` and its `assigned_to`/`review_by`/`working_on` edges with
/// atomic `NodeVersion` CAS, `claim_if_unassigned` (60s overwrite grace + >10m stalled-owner
/// steal), `wl:*` engine-tag stripping, and quiet `active_form`/`steps`-only progress updates.
pub fn task_update(
    store: &Store,
    caller: &Caller,
    req: TaskUpdateReq,
) -> Result<TaskOutcome, CommitError> {
    let actor = workflow_caller(caller)?;
    if !req.has_any_mutation() {
        return Err(CommitError::Validation(
            "task_update requires at least one field to update".into(),
        ));
    }
    let quiet = req.is_quiet_progress_only();
    let task = require_existing_task(store, &req.task_id)?;
    let expected_version = req.expected_version.unwrap_or(task.version);
    if expected_version != task.version {
        return Err(CommitError::PreconditionFailed(impromptu_store::cas_conflict(
            "node",
            &task.id,
            expected_version,
            task.version,
        )));
    }

    let now_ms = store.now_ms();
    let cur_status = current_task_status(&task);
    let (cur_assignees, cur_owner) = current_task_assignees(store, &task)?;
    let cur_reviewer_edges = read_task_actor_edges(store, &task.id, EDGE_KIND_REVIEW_BY)?;

    if req.claim_if_unassigned {
        if let Some(st) = req.status.filter(|s| *s != TaskStatus::InProgress) {
            return Err(CommitError::Validation(format!(
                "claim_if_unassigned cannot be combined with status='{}'",
                st.as_str()
            )));
        }
        if let Some(ref raw_o) = req.owner {
            let parsed = parse_actor("owner", raw_o)?;
            if parsed != actor {
                return Err(CommitError::Validation(format!(
                    "claim_if_unassigned cannot assign task to another actor '{parsed}'"
                )));
            }
        }
        validate_self_claim(store, &task, &cur_status, cur_owner.as_deref(), &actor, now_ms)?;
    }

    let requested_owner: Option<Option<String>> = if req.claim_if_unassigned {
        Some(Some(actor.clone()))
    } else {
        match req.owner.as_deref() {
            None => None,
            Some(raw) if raw.trim().is_empty() => Some(None),
            Some(raw) => Some(Some(parse_actor("owner", raw)?)),
        }
    };
    if !req.claim_if_unassigned {
        if let Some(ref next_o) = requested_owner {
            if next_o.as_deref() != cur_owner.as_deref() {
                check_self_claim_overwrite_grace(
                    store,
                    &task,
                    cur_owner.as_deref(),
                    &actor,
                    req.force,
                    now_ms,
                )?;
            }
        }
    }

    let next_status = if req.claim_if_unassigned {
        TaskStatus::InProgress.as_str().to_string()
    } else {
        req.status.map(|s| s.as_str().to_string()).unwrap_or_else(|| cur_status.clone())
    };
    let status_changed = next_status != cur_status;
    let next_owner = requested_owner.clone().unwrap_or_else(|| cur_owner.clone());
    let owner_changed = next_owner != cur_owner;

    let TaskFieldPatch {
        mut obj,
        tags: next_tags,
        channel: next_channel,
        reviewers: next_reviewers,
        changes,
    } = apply_task_field_patch(
        store,
        &task,
        &req,
        &TaskTransition {
            actor: &actor,
            cur_status: &cur_status,
            next_status: &next_status,
            cur_owner: cur_owner.as_deref(),
            next_owner: next_owner.as_deref(),
            owner_explicit: requested_owner.is_some(),
            now_ms,
        },
    )?;
    if status_changed && matches!(next_status.as_str(), "todo" | "in_progress" | "in_review") {
        obj.remove(crate::fast_track::BODY_FAST_TRACK_APPROVAL);
    }
    let comment = req
        .comment
        .as_deref()
        .map(|c| clean_multiline("comment", c))
        .transpose()?
        .filter(|s| !s.is_empty());

    let task_handle = Handle::Node(task.id.clone());
    let mut pre = vec![Precondition::NodeVersion {
        id: task.id.clone(),
        expected: expected_version,
    }];
    if req.claim_if_unassigned {
        for h in &cur_assignees.forward {
            pre.push(Precondition::EdgeExists {
                src: task.id.clone(),
                dst: h.clone(),
                kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
                exists: true,
            });
        }
        for (raw_src, _) in &cur_assignees.reverse {
            pre.push(Precondition::EdgeExists {
                src: raw_src.clone(),
                dst: task_handle.clone(),
                kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
                exists: true,
            });
        }
    }

    let mut ops = vec![CommitOp::PutNode {
        id: Some(task.id.clone()),
        tags: next_tags,
        owner: task.owner.clone(),
        body: Value::Object(obj.clone()),
    }];

    if requested_owner.is_some() {
        let want: Vec<String> = next_owner.iter().cloned().collect();
        sync_task_actor_edges(
            &mut ops,
            &actor,
            &task.id,
            EDGE_KIND_ASSIGNED_TO,
            &cur_assignees,
            &want,
        )?;
    }

    if matches!(next_status.as_str(), "in_progress" | "in_review")
        && next_owner.as_deref() == Some(actor.as_str())
    {
        if req.claim_if_unassigned || status_changed || owner_changed {
            ops.push(CommitOp::PutEdge {
                actor: actor.clone(),
                src: actor.clone(),
                dst: task_handle.clone(),
                kind: Some(EDGE_KIND_WORKING_ON.into()),
            });
        }
    } else if matches!(next_status.as_str(), "todo" | "blocked" | "approved" | "done")
        || (next_status == TaskStatus::InProgress.as_str()
            && owner_changed
            && cur_owner.as_deref() == Some(actor.as_str()))
    {
        ops.push(CommitOp::DeleteEdge {
            actor: actor.clone(),
            src: actor.clone(),
            dst: task_handle.clone(),
            kind: Some(EDGE_KIND_WORKING_ON.into()),
        });
    }
    append_prune_stale_working_on_ops(store, &mut ops, &actor, &task.id)?;

    if let Some(ref revs) = next_reviewers {
        sync_task_actor_edges(
            &mut ops,
            &actor,
            &task.id,
            EDGE_KIND_REVIEW_BY,
            &cur_reviewer_edges,
            revs,
        )?;
    }

    let thread_id = obj.get("thread_id").and_then(Value::as_str).and_then(|s| opt_trimmed(Some(s)));
    let audit_post_id = if quiet {
        None
    } else {
        let aid = next_node_id(now_ms);
        let summary = if changes.is_empty() { "comment".to_string() } else { changes.join(", ") };
        let audit_text = match comment.as_deref() {
            Some(c) => format!("[task] {} updated ({summary}) by {actor}: {c}", task.id),
            None => format!("[task] {} updated ({summary}) by {actor}", task.id),
        };
        append_audit_post_ops(
            &mut ops,
            &actor,
            &aid,
            &task.id,
            thread_id.as_deref(),
            next_channel.as_deref(),
            audit_text,
        )?;
        pre.push(Precondition::NodeVersion {
            id: aid.clone(),
            expected: 0,
        });
        Some(aid)
    };

    let res = store.commit_as(&Caller::new(&actor), &pre, &ops)?;
    let updated = res
        .nodes
        .into_iter()
        .find(|n| n.id == task.id)
        .ok_or_else(|| CommitError::Backend("missing updated task node".into()))?;
    Ok(TaskOutcome {
        task: updated,
        owner: next_owner,
        reviewers: next_reviewers.unwrap_or(cur_reviewer_edges.actors),
        thread_id,
        audit_post_id,
    })
}

fn read_verdict_sets(
    store: &Store,
    task_dst: &str,
) -> Result<(BTreeSet<String>, BTreeSet<String>), CommitError> {
    let actors_for = |kind: &str| -> Result<BTreeSet<String>, CommitError> {
        Ok(store
            .edge_list_kind(None, Some(task_dst), Some(kind))
            .map_err(CommitError::Backend)?
            .into_iter()
            .filter_map(|e| canonical_actor_id(&e.src).ok())
            .collect())
    };
    Ok((actors_for(EDGE_KIND_APPROVES)?, actors_for(EDGE_KIND_REQUESTS_CHANGES)?))
}

/// Records a structured review verdict on `req.task_id`, writing the `review` `Node` and typed
/// `approves`/`requests_changes` `Edge` while retracting any prior opposite verdict edge from the
/// same reviewer in a single atomic commit.
pub fn task_review(
    store: &Store,
    caller: &Caller,
    req: TaskReviewReq,
) -> Result<TaskReviewOutcome, CommitError> {
    let actor = workflow_caller(caller)?;
    let task = require_existing_task(store, &req.task_id)?;
    let comment =
        req.comment.as_deref().map(|c| clean_non_empty_multiline("comment", c)).transpose()?;

    let verdict = req.verdict;
    let opposite = verdict.opposite();
    let task_handle = Handle::Node(task.id.clone());
    let task_dst = task_handle.as_str();

    let (mut approvers, mut changes_by) = read_verdict_sets(store, &task_dst)?;
    let reviewers = read_task_actor_edges(store, &task.id, EDGE_KIND_REVIEW_BY)?.actors;

    let had_opposite = match verdict {
        ReviewVerdict::Approve => {
            let had = changes_by.remove(&actor);
            approvers.insert(actor.clone());
            had
        }
        ReviewVerdict::Changes => {
            let had = approvers.remove(&actor);
            changes_by.insert(actor.clone());
            had
        }
    };
    let required_approvals = task
        .body
        .get("required_approvals")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or_else(|| reviewers.len().max(1));
    let predicted_approvals = approvers.difference(&changes_by).count();

    let now_ms = store.now_ms();
    let review_id = format!("review-{}", next_node_id(now_ms));
    let registered = list_registered_plugin_channels(store).map_err(CommitError::Backend)?;
    let channel = Some(match resolve_node_plugin_channel(&task, &registered) {
        Some(pc) => pc,
        None => canonical_channel_for_store(store, current_task_channel(&task).as_deref())?,
    });
    let mut review_tags = vec![TAG_REVIEW.to_string(), format!("verdict:{}", verdict.as_str())];
    if let Some(ref ch) = channel {
        review_tags.push(format!("channel:{ch}"));
    }
    review_tags = normalize_tags(&review_tags).map_err(CommitError::Validation)?;

    let mut review_body = json!({
        "task_id": task.id,
        "reviewer": actor,
        "verdict": verdict.as_str(),
        "created_ms": now_ms,
    });
    if let Some(ref c) = comment {
        review_body["comment"] = json!(c);
    }

    let mut ops = vec![
        CommitOp::PutNode {
            id: Some(review_id.clone()),
            tags: review_tags,
            owner: actor.clone(),
            body: review_body,
        },
        CommitOp::PutEdge {
            actor: actor.clone(),
            src: review_id.clone(),
            dst: task_handle.clone(),
            kind: Some(EDGE_KIND_RELATES_TO.into()),
        },
        CommitOp::DeleteEdge {
            actor: actor.clone(),
            src: actor.clone(),
            dst: task_handle.clone(),
            kind: Some(opposite.edge_kind().into()),
        },
        CommitOp::PutEdge {
            actor: actor.clone(),
            src: actor.clone(),
            dst: task_handle.clone(),
            kind: Some(verdict.edge_kind().into()),
        },
    ];
    append_prune_stale_working_on_ops(store, &mut ops, &actor, &task.id)?;

    let live_thread =
        match task.body.get("thread_id").and_then(Value::as_str).and_then(|s| opt_trimmed(Some(s)))
        {
            Some(tid) => store
                .node_get(&tid)
                .map_err(CommitError::Backend)?
                .filter(|n| !n.deleted)
                .map(|n| n.id),
            None => None,
        };
    let audit_post_id = if let Some(ref tid) = live_thread {
        let aid = next_node_id(now_ms);
        let base = format!(
            "[task] {} review: {} by {actor} ({predicted_approvals}/{required_approvals} approvals)",
            task.id,
            verdict.as_str()
        );
        let text = match comment.as_deref() {
            Some(c) => format!("{base}: {c}"),
            None => base,
        };
        append_audit_post_ops(
            &mut ops,
            &actor,
            &aid,
            &task.id,
            Some(tid.as_str()),
            channel.as_deref(),
            text,
        )?;
        Some(aid)
    } else {
        None
    };

    let mut pre = vec![
        Precondition::NodeVersion {
            id: task.id.clone(),
            expected: task.version,
        },
        Precondition::NodeVersion {
            id: review_id.clone(),
            expected: 0,
        },
    ];
    if let Some(ref aid) = audit_post_id {
        pre.push(Precondition::NodeVersion {
            id: aid.clone(),
            expected: 0,
        });
    }
    let needed_approvals = required_approvals.max(1);
    let should_auto_approve = verdict == ReviewVerdict::Approve
        && current_task_status(&task) == TaskStatus::InReview.as_str()
        && changes_by.is_empty()
        && predicted_approvals >= needed_approvals;
    let res = if should_auto_approve {
        let mut approve_ops = ops.clone();
        let mut next_tags: Vec<String> =
            task.tags.iter().filter(|t| !t.starts_with("status:")).cloned().collect();
        next_tags.push(format!("status:{}", TaskStatus::Approved.as_str()));
        next_tags = normalize_tags(&next_tags).map_err(CommitError::Validation)?;
        let mut next_body = if task.body.is_object() { task.body.clone() } else { json!({}) };
        next_body["status"] = json!(TaskStatus::Approved.as_str());
        next_body["updated_at_ms"] = json!(now_ms);
        approve_ops.push(CommitOp::PutNode {
            id: Some(task.id.clone()),
            tags: next_tags,
            owner: task.owner.clone(),
            body: next_body,
        });
        let approver_list: Vec<String> = approvers.iter().cloned().collect();
        approve_ops.push(CommitOp::EmitEvent {
            kind: EVENT_TASK_APPROVED.into(),
            target: task.id.clone(),
            actor: actor.clone(),
            payload: json!({
                "task_id": task.id,
                "owner": task.owner,
                "approvers": approver_list,
                "required_approvals": needed_approvals,
            }),
        });
        match store.commit_as(&Caller::new(&actor), &pre, &approve_ops) {
            Ok(committed) => committed,
            Err(err) if should_defer_auto_approve_to_hook(&err, &task.id) => {
                // An attached `ReviewGate` may enforce a stricter `default_required_approvals`
                // (or exclude a legacy owner/implementer approval edge), and `channel_policy` may
                // forbid a cross-channel lead from directly mutating the task node while still
                // permitting `task_review` (so `ReviewGate` flips `status:approved` as `store`).
                store.commit_as(&Caller::new(&actor), &pre, &ops)?
            }
            Err(err) => return Err(err),
        }
    } else {
        store.commit_as(&Caller::new(&actor), &pre, &ops)?
    };
    let review = res
        .nodes
        .into_iter()
        .find(|n| n.id == review_id)
        .ok_or_else(|| CommitError::Backend("missing review node".into()))?;
    let edge = res
        .edges
        .into_iter()
        .find(|e| e.kind == verdict.edge_kind() && e.src == actor)
        .ok_or_else(|| CommitError::Backend("missing review verdict edge".into()))?;
    let refreshed = store.node_get(&task.id).map_err(CommitError::Backend)?.unwrap_or(task);
    let (post_app, post_chg) = read_verdict_sets(store, &task_dst)?;
    let approvals = post_app.difference(&post_chg).count();
    let outstanding_changes = post_chg.len();

    Ok(TaskReviewOutcome {
        task: refreshed,
        review,
        edge,
        verdict,
        retracted_verdict: had_opposite.then_some(opposite),
        approvals,
        outstanding_changes,
        required_approvals,
        audit_post_id,
    })
}

fn should_defer_auto_approve_to_hook(err: &CommitError, task_id: &str) -> bool {
    if let CommitError::Vetoed { func, reason } = err {
        if func == CHANNEL_POLICY_NAME
            && reason.contains(&format!("cannot update task '{task_id}'"))
        {
            return true;
        }
    }
    let msg = err.to_string();
    let prefix = format!("cannot move '{task_id}' to status:approved: ");
    msg.contains(&prefix) && msg.contains(" required approvals")
}

fn parse_subscription_target(
    store: &Store,
    req: &ChannelSubReq,
) -> Result<(SubscriptionTargetKind, String, String), CommitError> {
    let ch = opt_trimmed(req.channel.as_deref());
    let tid = opt_trimmed(req.thread_id.as_deref());
    match (ch, tid) {
        (Some(_), Some(_)) => {
            Err(CommitError::Validation("channel and thread_id are mutually exclusive".into()))
        }
        (None, None) => {
            Err(CommitError::Validation("either channel or thread_id is required".into()))
        }
        (Some(raw_ch), None) => {
            let name = canonical_channel_for_store(store, Some(&raw_ch))?;
            let scope = format!("channel:{name}");
            Ok((SubscriptionTargetKind::Channel, name, scope))
        }
        (None, Some(raw_tid)) => {
            let id =
                validate_id("thread_id", &raw_tid).map_err(CommitError::Validation)?.to_string();
            if id.starts_with("channel:") || id.starts_with('#') {
                return Err(CommitError::Validation(
                    "pass channel names via 'channel', not 'thread_id'".into(),
                ));
            }
            Ok((SubscriptionTargetKind::Thread, id.clone(), id))
        }
    }
}

fn patch_opt_out_body(
    store: &Store,
    existing: Option<&Node>,
    scope: &str,
    alt_hash: Option<&str>,
    insert: bool,
) -> Option<Value> {
    let mut body = existing.and_then(|n| n.body.as_object().cloned()).unwrap_or_default();
    let mut meta = body.get("meta").and_then(Value::as_object).cloned().unwrap_or_default();

    let mut set: BTreeSet<String> = meta
        .get("opt_out")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let before = set.clone();
    let mut unsub_changed = false;

    if insert {
        set.insert(scope.to_string());
    } else {
        let matches_target = |raw: &str| {
            let s = raw.trim();
            s == scope
                || alt_hash.is_some_and(|h| s == h)
                || (scope == MAIN_CHANNEL_TAG
                    && (s.starts_with("channel:") || s.starts_with('#'))
                    && canonical_channel_for_store(store, Some(s))
                        .is_ok_and(|c| c == MAIN_CHANNEL))
        };
        set.retain(|s| !matches_target(s));
        if let Some(arr) = meta.get("unsubscribed").and_then(Value::as_array) {
            let filtered: Vec<Value> = arr
                .iter()
                .filter(|v| v.as_str().is_none_or(|s| !matches_target(s)))
                .cloned()
                .collect();
            if filtered.len() != arr.len() {
                unsub_changed = true;
                if filtered.is_empty() {
                    meta.remove("unsubscribed");
                } else {
                    meta.insert("unsubscribed".into(), Value::Array(filtered));
                }
            }
        }
    }

    if existing.is_some() && set == before && !unsub_changed {
        return None;
    }
    if !insert && existing.is_none() {
        return None;
    }
    if set.is_empty() {
        meta.remove("opt_out");
    } else {
        meta.insert("opt_out".into(), json!(set.into_iter().collect::<Vec<_>>()));
    }
    body.insert("meta".into(), Value::Object(meta));
    Some(Value::Object(body))
}

fn mutate_subscription(
    store: &Store,
    caller: &Caller,
    req: ChannelSubReq,
    subscribe: bool,
) -> Result<ChannelSubOutcome, CommitError> {
    let actor = workflow_caller(caller)?;
    let (target_type, target_id, scope) = parse_subscription_target(store, &req)?;
    let alt_hash =
        (target_type == SubscriptionTargetKind::Channel).then(|| format!("#{target_id}"));
    let dst = Handle::Node(scope.clone());
    let dst_str = dst.as_str();
    let commit_caller = Caller::new(&actor);

    for attempt in 0..4 {
        let had_edge = !store
            .edge_list_kind(Some(&actor), Some(&dst_str), Some(EDGE_KIND_SUBSCRIBES))
            .map_err(CommitError::Backend)?
            .is_empty();
        let actor_node =
            store.node_get(&actor).map_err(CommitError::Backend)?.filter(|n| !n.deleted);
        let body_patch =
            patch_opt_out_body(store, actor_node.as_ref(), &scope, alt_hash.as_deref(), !subscribe);

        let mut pre = Vec::new();
        let mut ops = Vec::new();
        if subscribe {
            if !had_edge {
                ops.push(CommitOp::PutEdge {
                    actor: actor.clone(),
                    src: actor.clone(),
                    dst: dst.clone(),
                    kind: Some(EDGE_KIND_SUBSCRIBES.into()),
                });
            }
        } else if had_edge {
            ops.push(CommitOp::DeleteEdge {
                actor: actor.clone(),
                src: actor.clone(),
                dst: dst.clone(),
                kind: Some(EDGE_KIND_SUBSCRIBES.into()),
            });
        }
        let had_body_patch = body_patch.is_some();
        if let Some(next_body) = body_patch {
            let (expected, tags, owner) = match actor_node.as_ref() {
                Some(cur) => (cur.version, cur.tags.clone(), cur.owner.clone()),
                None => {
                    let kind_tag = if is_human_principal(&actor) {
                        TAG_HUMAN
                    } else {
                        TAG_AGENT
                    };
                    (0, vec![TAG_ACTOR.into(), kind_tag.into()], actor.clone())
                }
            };
            pre.push(Precondition::NodeVersion {
                id: actor.clone(),
                expected,
            });
            ops.push(CommitOp::PutNode {
                id: Some(actor.clone()),
                tags,
                owner,
                body: next_body,
            });
        }

        if !ops.is_empty() {
            match store.commit_as(&commit_caller, &pre, &ops) {
                Ok(_) => {}
                Err(CommitError::PreconditionFailed(_)) if attempt < 3 => continue,
                Err(err) => return Err(err),
            }
        }
        return Ok(ChannelSubOutcome {
            status: if subscribe {
                SubscriptionStatus::Subscribed
            } else {
                SubscriptionStatus::Unsubscribed
            },
            target_type,
            target_id,
            scope,
            subscriber: actor,
            changed: (if subscribe { !had_edge } else { had_edge }) || had_body_patch,
            opt_out: !subscribe,
        });
    }
    Err(CommitError::Backend("subscription update exceeded CAS retry limit".into()))
}

/// Subscribes `caller` to a channel (`channel:<name>`) or thread node via a typed `subscribes`
/// `Edge` and clears any prior sticky `/meta/opt_out` entry for that target on the caller's actor node.
pub fn channel_subscribe(
    store: &Store,
    caller: &Caller,
    req: ChannelSubReq,
) -> Result<ChannelSubOutcome, CommitError> {
    mutate_subscription(store, caller, req, true)
}

/// Unsubscribes `caller` from a channel (`channel:<name>`) or thread node, atomically retracting
/// its `subscribes` `Edge` and recording a sticky `/meta/opt_out` entry on the caller's actor node.
pub fn channel_unsubscribe(
    store: &Store,
    caller: &Caller,
    req: ChannelSubReq,
) -> Result<ChannelSubOutcome, CommitError> {
    mutate_subscription(store, caller, req, false)
}

fn require_human_channel_caller(caller: &Caller) -> Result<String, ChannelCrudError> {
    let actor = workflow_caller(caller)?;
    if !is_human_principal(&actor) {
        return Err(ChannelCrudError::PermissionDenied(format!(
            "permission denied: caller '{actor}' cannot manage channels (requires human caller)"
        )));
    }
    Ok(actor)
}

fn parse_mutable_user_channel_id(raw: &str, action: &str) -> Result<String, ChannelCrudError> {
    let stripped = strip_channel_prefix(raw);
    if stripped.is_empty() {
        return Err(ChannelCrudError::Invalid("channel name is required".into()));
    }
    if stripped == MAIN_CHANNEL {
        return Err(ChannelCrudError::Protected(format!(
            "'main' is the built-in default channel and cannot be {action}"
        )));
    }
    if stripped.starts_with(PLUGIN_CHANNEL_PREFIX) {
        return Err(ChannelCrudError::Protected(format!(
            "plugin-managed channel '{stripped}' cannot be {action}"
        )));
    }
    parse_user_channel_name(&stripped)
}

fn matches_channel_ref(raw: &str, channel_id: &str) -> bool {
    let t = raw.trim();
    let without_node = t.strip_prefix("node:").unwrap_or(t);
    strip_channel_prefix(without_node) == channel_id
}

fn is_channel_opt_out_for(raw: &str, channel_id: &str) -> bool {
    let t = raw.trim();
    (t.starts_with("channel:") || t.starts_with('#') || t.starts_with("node:channel:"))
        && matches_channel_ref(t, channel_id)
}

fn rewrite_opt_out_for_channel(
    arr: &[Value],
    old_id: &str,
    new_id: Option<&str>,
) -> (Vec<String>, bool) {
    let mut out = BTreeSet::new();
    let mut changed = false;
    for item in arr {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if is_channel_opt_out_for(t, old_id) {
            changed = true;
            if let Some(next) = new_id {
                out.insert(format!("channel:{next}"));
            }
            continue;
        }
        out.insert(t.to_string());
    }
    (out.into_iter().collect(), changed)
}

/// Counts live messages, tasks, and `subscribes` edges currently bound to `channel_id`.
pub fn channel_usage_counts(
    store: &Store,
    channel_id: &str,
) -> Result<ChannelUsageCounts, String> {
    let tag = format!("channel:{channel_id}");
    let mut nodes = BTreeMap::new();
    collect_nodes_with_tag(store, &tag, &mut nodes).map_err(|e| e.to_string())?;
    let mut counts = ChannelUsageCounts::default();
    for node in nodes.values() {
        if node.id == tag || node.has_tag(TAG_CHANNEL) {
            continue;
        }
        if is_chat_post_candidate(node) {
            counts.message_count += 1;
        } else if node.has_tag(TAG_TASK) {
            counts.task_count += 1;
        }
    }
    let dst = format!("node:{tag}");
    counts.subscription_count =
        store.edge_list_kind(None, Some(&dst), Some(EDGE_KIND_SUBSCRIBES))?.len();
    Ok(counts)
}

struct ChannelMigrationPlan {
    pre: Vec<Precondition>,
    ops: Vec<CommitOp>,
    deferred_actor_tags: Vec<(String, String)>,
    other_edge_ops: Vec<(String, &'static str, CommitOp)>,
    messages: usize,
    tasks: usize,
    subscriptions: usize,
}

fn plan_channel_member_migration(
    store: &Store,
    actor: &str,
    old_id: &str,
    target_id: &str,
    repoint_edges: bool,
) -> Result<ChannelMigrationPlan, CommitError> {
    let old_tag = format!("channel:{old_id}");
    let target_tag = format!("channel:{target_id}");
    let mut nodes = BTreeMap::new();
    for tag in [old_tag.as_str(), MESSAGE_TAG, "post", TAG_TASK, TAG_GOAL, TAG_REVIEW, TAG_ACTOR] {
        collect_nodes_with_tag(store, tag, &mut nodes)?;
    }

    let mut plan = ChannelMigrationPlan {
        pre: Vec::new(),
        ops: Vec::new(),
        deferred_actor_tags: Vec::new(),
        other_edge_ops: Vec::new(),
        messages: 0,
        tasks: 0,
        subscriptions: 0,
    };

    for node in nodes.values() {
        if node.id == old_tag || node.has_tag(TAG_CHANNEL) {
            continue;
        }
        let has_old_tag = node.has_tag(&old_tag);
        let has_old_body = node
            .body
            .get("channel")
            .and_then(Value::as_str)
            .is_some_and(|s| matches_channel_ref(s, old_id));
        let is_actor = node.has_tag(TAG_ACTOR);
        let has_old_meta_ch = is_actor
            && node
                .body
                .get("meta")
                .and_then(|m| m.get("channel"))
                .and_then(Value::as_str)
                .is_some_and(|s| matches_channel_ref(s, old_id));
        let has_old_opt_out = is_actor
            && ["opt_out", "unsubscribed"].iter().any(|key| {
                node.body
                    .get("meta")
                    .and_then(|m| m.get(*key))
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .any(|s| is_channel_opt_out_for(s, old_id))
                    })
            });
        if !has_old_tag && !has_old_body && !has_old_meta_ch && !has_old_opt_out {
            continue;
        }

        let mut next_tags: Vec<String> =
            node.tags.iter().filter(|t| t.as_str() != old_tag).cloned().collect();
        let is_post = is_chat_post_candidate(node);
        let is_work = node.has_tag(TAG_TASK) || node.has_tag(TAG_GOAL) || node.has_tag(TAG_REVIEW);
        let needs_target_tag = (has_old_tag || (has_old_body && (is_post || is_work)))
            && !next_tags.iter().any(|t| t == &target_tag);
        let is_self_owned_agent =
            is_actor && node.id.starts_with("agent:") && node.owner == node.id;
        if needs_target_tag {
            if is_self_owned_agent {
                plan.deferred_actor_tags.push((node.id.clone(), target_tag.clone()));
            } else {
                next_tags.push(target_tag.clone());
            }
        }
        let next_tags = normalize_tags(&next_tags).map_err(CommitError::Validation)?;
        let mut next_body = node.body.clone();
        if let Some(obj) = next_body.as_object_mut() {
            if is_post || is_work {
                preserve_created_at(node, obj);
                if has_old_body || has_old_tag {
                    obj.insert("channel".into(), json!(target_id));
                }
                obj.insert("_consolidated_at_version".into(), json!(node.version + 1));
            } else if has_old_body {
                obj.insert("channel".into(), json!(target_id));
            }
            if is_actor && (has_old_meta_ch || has_old_opt_out) {
                if let Some(meta) = obj.get_mut("meta").and_then(Value::as_object_mut) {
                    if has_old_meta_ch {
                        meta.insert("channel".into(), json!(target_id));
                    }
                    if has_old_opt_out {
                        let next_opt = repoint_edges.then_some(target_id);
                        for key in ["opt_out", "unsubscribed"] {
                            if let Some(arr) = meta.get(key).and_then(Value::as_array) {
                                let (rewritten, changed) =
                                    rewrite_opt_out_for_channel(arr, old_id, next_opt);
                                if changed {
                                    if rewritten.is_empty() {
                                        meta.remove(key);
                                    } else {
                                        meta.insert(key.into(), json!(rewritten));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        plan.pre.push(Precondition::NodeVersion { id: node.id.clone(), expected: node.version });
        plan.ops.push(CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: next_tags,
            owner: node.owner.clone(),
            body: next_body,
        });
        if is_post {
            plan.messages += 1;
        } else if node.has_tag(TAG_TASK) {
            plan.tasks += 1;
        }
    }

    let old_dst = Handle::Node(old_tag);
    let old_dst_str = old_dst.as_str();
    let new_dst = Handle::Node(target_tag);
    let new_dst_str = new_dst.as_str();
    for kind in [EDGE_KIND_SUBSCRIBES, "leads"] {
        let edges =
            store.edge_list_kind(None, Some(&old_dst_str), Some(kind)).map_err(CommitError::Backend)?;
        if edges.is_empty() {
            continue;
        }
        let existing_new: HashSet<String> = if repoint_edges {
            store
                .edge_list_kind(None, Some(&new_dst_str), Some(kind))
                .map_err(CommitError::Backend)?
                .into_iter()
                .map(|e| e.src)
                .collect()
        } else {
            HashSet::new()
        };
        for e in edges {
            let same_actor = e.src == actor && kind == EDGE_KIND_SUBSCRIBES;
            if repoint_edges && !existing_new.contains(&e.src) {
                let put = CommitOp::PutEdge {
                    actor: e.src.clone(),
                    src: e.src.clone(),
                    dst: new_dst.clone(),
                    kind: Some(kind.into()),
                };
                if same_actor {
                    plan.ops.push(put);
                } else {
                    plan.other_edge_ops.push((e.src.clone(), kind, put));
                }
            }
            let del = CommitOp::DeleteEdge {
                actor: e.src.clone(),
                src: e.src.clone(),
                dst: old_dst.clone(),
                kind: Some(kind.into()),
            };
            if same_actor {
                plan.ops.push(del);
            } else {
                plan.other_edge_ops.push((e.src.clone(), kind, del));
            }
            if kind == EDGE_KIND_SUBSCRIBES {
                plan.subscriptions += 1;
            }
        }
    }
    Ok(plan)
}

fn apply_channel_migration_followups(
    store: &Store,
    human_actor: &Caller,
    deferred_actor_tags: Vec<(String, String)>,
    other_edge_ops: Vec<(String, &'static str, CommitOp)>,
) -> Result<(), CommitError> {
    for (actor_id, tag) in deferred_actor_tags {
        let self_op = CommitOp::AddTags {
            id: actor_id.clone(),
            tags: vec![tag.clone()],
            actor: actor_id.clone(),
        };
        match store.commit_as(&Caller::new(&actor_id), &[], &[self_op]) {
            Ok(_) => {}
            Err(CommitError::PermissionDenied(_)) => {
                let fallback = CommitOp::AddTags {
                    id: actor_id,
                    tags: vec![tag],
                    actor: human_actor.principal.clone(),
                };
                store.commit_as(human_actor, &[], &[fallback])?;
            }
            Err(err) => return Err(err),
        }
    }
    if !other_edge_ops.is_empty() {
        let all_ops: Vec<CommitOp> = other_edge_ops.iter().map(|(_, _, op)| op.clone()).collect();
        match store.commit_as(&Caller::store(), &[], &all_ops) {
            Ok(_) => {}
            Err(CommitError::PermissionDenied(_)) => {
                let mut by_src: BTreeMap<String, Vec<CommitOp>> = BTreeMap::new();
                for (src, kind, op) in other_edge_ops {
                    if kind == EDGE_KIND_SUBSCRIBES
                        && (src.starts_with("agent:") || src.starts_with("human:"))
                    {
                        by_src.entry(src).or_default().push(op);
                    }
                }
                for (src, ops) in by_src {
                    store.commit_as(&Caller::new(&src), &[], &ops)?;
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Creates a new persisted user channel (`channel:<name>`) tagged `channel` + `user_channel`.
pub fn channel_create(
    store: &Store,
    caller: &Caller,
    req: ChannelCreateReq,
) -> Result<RegisteredUserChannel, ChannelCrudError> {
    let actor = require_human_channel_caller(caller)?;
    let id = parse_user_channel_name(&req.name)?;
    let description = validate_channel_description(req.description.as_deref().unwrap_or(""))?;
    let node_id = format!("channel:{id}");
    if let Some(existing) = store.node_get(&node_id).map_err(ChannelCrudError::Store)? {
        if !existing.deleted {
            return Err(ChannelCrudError::Conflict(format!("channel '#{id}' already exists")));
        }
    }
    let now_ms = store.now_ms();
    let tags = normalize_tags([TAG_CHANNEL, TAG_USER_CHANNEL, node_id.as_str()])
        .map_err(ChannelCrudError::Invalid)?;
    let body = json!({
        "name": id,
        "label": id,
        "description": description,
        "source": "user",
        "created_by": actor,
        "created_at": now_ms,
        "updated_at": now_ms,
    });
    let commit_caller = Caller::new(&actor);
    let pre = [Precondition::NodeVersion { id: node_id.clone(), expected: 0 }];
    let ops = [
        CommitOp::PutNode { id: Some(node_id.clone()), tags, owner: actor.clone(), body },
        CommitOp::EmitEvent {
            actor,
            kind: EVENT_CHANNEL_CREATED.into(),
            target: format!("node:{node_id}"),
            payload: json!({ "channel": id, "description": description }),
        },
    ];
    match store.commit_as(&commit_caller, &pre, &ops) {
        Ok(_) => {}
        Err(CommitError::PreconditionFailed(_)) => {
            return Err(ChannelCrudError::Conflict(format!("channel '#{id}' already exists")));
        }
        Err(err) => return Err(err.into()),
    }
    let saved = store
        .node_get(&node_id)
        .map_err(ChannelCrudError::Store)?
        .and_then(|n| parse_user_channel_node(&n))
        .ok_or_else(|| ChannelCrudError::Store(format!("created channel '{id}' missing")))?;
    Ok(saved)
}

/// Atomically updates a user channel's topic/description and/or renames it while migrating all
/// member messages, tasks, goals, reviews, actor channel refs/opt-outs, and subscriptions.
pub fn channel_update(
    store: &Store,
    caller: &Caller,
    raw_id: &str,
    req: ChannelUpdateReq,
) -> Result<ChannelUpdateOutcome, ChannelCrudError> {
    let actor = require_human_channel_caller(caller)?;
    let old_id = parse_mutable_user_channel_id(raw_id, "renamed or edited")?;
    let next_id = match req.name.as_deref() {
        Some(raw) => parse_user_channel_name(raw)?,
        None => old_id.clone(),
    };
    let next_desc_opt = req.description.as_deref().map(validate_channel_description).transpose()?;
    let old_node_id = format!("channel:{old_id}");
    let next_node_id = format!("channel:{next_id}");
    let commit_caller = Caller::new(&actor);

    for attempt in 0..4 {
        let Some(old_node) = store
            .node_get(&old_node_id)
            .map_err(ChannelCrudError::Store)?
            .filter(|n| !n.deleted)
        else {
            // Idempotent retry: if `old_id` was already renamed to `next_id` with matching topic.
            if next_id != old_id && req.expected_version.is_none() {
                if let Some(existing_next) = store
                    .node_get(&next_node_id)
                    .map_err(ChannelCrudError::Store)?
                    .and_then(|n| parse_user_channel_node(&n))
                {
                    if existing_next.renamed_from.as_deref() == Some(old_id.as_str())
                        && next_desc_opt
                            .as_deref()
                            .is_none_or(|d| d == existing_next.description)
                    {
                        return Ok(ChannelUpdateOutcome {
                            channel: existing_next,
                            previous_id: old_id,
                            renamed: false,
                            changed: false,
                            migrated_messages: 0,
                            migrated_tasks: 0,
                            migrated_subscriptions: 0,
                        });
                    }
                }
            }
            return Err(ChannelCrudError::NotFound(format!("channel '#{old_id}' not found")));
        };
        if old_node.has_tag(TAG_PLUGIN_CHANNEL) {
            return Err(ChannelCrudError::Protected(format!(
                "plugin-managed channel '{old_id}' cannot be renamed or edited"
            )));
        }
        let Some(cur) = parse_user_channel_node(&old_node) else {
            return Err(ChannelCrudError::NotFound(format!("channel '#{old_id}' not found")));
        };
        if let Some(expected) = req.expected_version {
            if old_node.version != expected {
                return Err(ChannelCrudError::Conflict(format!(
                    "channel '#{old_id}' was modified (expected version {expected}, got {})",
                    old_node.version
                )));
            }
        }
        let next_desc = next_desc_opt.clone().unwrap_or_else(|| cur.description.clone());
        let renaming = next_id != old_id;
        if !renaming && next_desc == cur.description {
            return Ok(ChannelUpdateOutcome {
                channel: cur,
                previous_id: old_id,
                renamed: false,
                changed: false,
                migrated_messages: 0,
                migrated_tasks: 0,
                migrated_subscriptions: 0,
            });
        }
        let now_ms = store.now_ms();
        let mut next_body = old_node.body.as_object().cloned().unwrap_or_default();
        next_body.insert("name".into(), json!(next_id));
        next_body.insert("label".into(), json!(next_id));
        next_body.insert("description".into(), json!(next_desc));
        next_body.insert("source".into(), json!("user"));
        next_body.entry("created_at").or_insert_with(|| json!(cur.created_at));
        next_body.insert("updated_at".into(), json!(now_ms));

        if !renaming {
            let pre = [Precondition::NodeVersion {
                id: old_node_id.clone(),
                expected: old_node.version,
            }];
            let ops = [
                CommitOp::PutNode {
                    id: Some(old_node_id.clone()),
                    tags: old_node.tags.clone(),
                    owner: old_node.owner.clone(),
                    body: Value::Object(next_body),
                },
                CommitOp::EmitEvent {
                    actor: actor.clone(),
                    kind: EVENT_CHANNEL_UPDATED.into(),
                    target: format!("node:{old_node_id}"),
                    payload: json!({ "channel": old_id, "description": next_desc }),
                },
            ];
            match store.commit_as(&commit_caller, &pre, &ops) {
                Ok(_) => {
                    let saved = store
                        .node_get(&old_node_id)
                        .map_err(ChannelCrudError::Store)?
                        .and_then(|n| parse_user_channel_node(&n))
                        .ok_or_else(|| {
                            ChannelCrudError::Store(format!("updated channel '{old_id}' missing"))
                        })?;
                    return Ok(ChannelUpdateOutcome {
                        channel: saved,
                        previous_id: old_id,
                        renamed: false,
                        changed: true,
                        migrated_messages: 0,
                        migrated_tasks: 0,
                        migrated_subscriptions: 0,
                    });
                }
                Err(CommitError::PreconditionFailed(_))
                    if req.expected_version.is_none() && attempt < 3 =>
                {
                    continue;
                }
                Err(err) => return Err(err.into()),
            }
        }

        if let Some(conflict) = store.node_get(&next_node_id).map_err(ChannelCrudError::Store)? {
            if !conflict.deleted {
                return Err(ChannelCrudError::Conflict(format!(
                    "channel '#{next_id}' already exists"
                )));
            }
        }
        next_body.insert("renamed_from".into(), json!(old_id));
        next_body.insert("renamed_at".into(), json!(now_ms));
        let mut next_tags: Vec<String> =
            old_node.tags.iter().filter(|t| t.as_str() != old_node_id).cloned().collect();
        for req_tag in [TAG_CHANNEL, TAG_USER_CHANNEL, next_node_id.as_str()] {
            if !next_tags.iter().any(|t| t == req_tag) {
                next_tags.push(req_tag.to_string());
            }
        }
        let next_tags = normalize_tags(&next_tags).map_err(ChannelCrudError::Invalid)?;
        let plan = plan_channel_member_migration(store, &actor, &old_id, &next_id, true)?;

        let mut pre = Vec::with_capacity(plan.pre.len() + 2);
        pre.push(Precondition::NodeVersion { id: old_node_id.clone(), expected: old_node.version });
        pre.push(Precondition::NodeVersion { id: next_node_id.clone(), expected: 0 });
        pre.extend(plan.pre);

        let mut ops = Vec::with_capacity(plan.ops.len() + 3);
        ops.push(CommitOp::PutNode {
            id: Some(next_node_id.clone()),
            tags: next_tags,
            owner: actor.clone(),
            body: Value::Object(next_body),
        });
        ops.extend(plan.ops);
        ops.push(CommitOp::DeleteNode { id: old_node_id.clone(), actor: actor.clone() });
        ops.push(CommitOp::EmitEvent {
            actor: actor.clone(),
            kind: EVENT_CHANNEL_RENAMED.into(),
            target: format!("node:{next_node_id}"),
            payload: json!({
                "from": old_id,
                "channel": next_id,
                "description": next_desc,
                "migrated_messages": plan.messages,
                "migrated_tasks": plan.tasks,
                "migrated_subscriptions": plan.subscriptions,
            }),
        });

        match store.commit_as(&commit_caller, &pre, &ops) {
            Ok(_) => {
                apply_channel_migration_followups(
                    store,
                    &commit_caller,
                    plan.deferred_actor_tags,
                    plan.other_edge_ops,
                )?;
                let saved = store
                    .node_get(&next_node_id)
                    .map_err(ChannelCrudError::Store)?
                    .and_then(|n| parse_user_channel_node(&n))
                    .ok_or_else(|| {
                        ChannelCrudError::Store(format!("renamed channel '{next_id}' missing"))
                    })?;
                return Ok(ChannelUpdateOutcome {
                    channel: saved,
                    previous_id: old_id,
                    renamed: true,
                    changed: true,
                    migrated_messages: plan.messages,
                    migrated_tasks: plan.tasks,
                    migrated_subscriptions: plan.subscriptions,
                });
            }
            Err(CommitError::PreconditionFailed(_)) if attempt < 3 => {
                if store
                    .node_get(&next_node_id)
                    .map_err(ChannelCrudError::Store)?
                    .is_some_and(|n| !n.deleted)
                {
                    return Err(ChannelCrudError::Conflict(format!(
                        "channel '#{next_id}' already exists"
                    )));
                }
                if req.expected_version.is_some() {
                    let cur_ver = store
                        .node_get(&old_node_id)
                        .map_err(ChannelCrudError::Store)?
                        .filter(|n| !n.deleted)
                        .map(|n| n.version);
                    if cur_ver != req.expected_version {
                        return Err(ChannelCrudError::Conflict(format!(
                            "channel '#{old_id}' was modified concurrently"
                        )));
                    }
                }
                continue;
            }
            Err(err) => return Err(err.into()),
        }
    }
    Err(ChannelCrudError::Conflict(format!(
        "channel '#{old_id}' update exceeded CAS retry limit"
    )))
}

/// Idempotently deletes a user channel, moving any existing messages/tasks/goals/reviews back to
/// `main` (so nothing is lost and recreating the same name starts empty) and removing its
/// channel-scoped subscriptions and opt-outs.
pub fn channel_delete(
    store: &Store,
    caller: &Caller,
    raw_id: &str,
) -> Result<ChannelDeleteOutcome, ChannelCrudError> {
    let actor = require_human_channel_caller(caller)?;
    let id = parse_mutable_user_channel_id(raw_id, "deleted")?;
    let node_id = format!("channel:{id}");
    let commit_caller = Caller::new(&actor);

    for attempt in 0..4 {
        let Some(node) =
            store.node_get(&node_id).map_err(ChannelCrudError::Store)?.filter(|n| !n.deleted)
        else {
            return Ok(ChannelDeleteOutcome {
                id,
                deleted: false,
                moved_messages: 0,
                moved_tasks: 0,
                removed_subscriptions: 0,
            });
        };
        if node.has_tag(TAG_PLUGIN_CHANNEL) {
            return Err(ChannelCrudError::Protected(format!(
                "plugin-managed channel '{id}' cannot be deleted"
            )));
        }
        if parse_user_channel_node(&node).is_none() {
            return Ok(ChannelDeleteOutcome {
                id,
                deleted: false,
                moved_messages: 0,
                moved_tasks: 0,
                removed_subscriptions: 0,
            });
        }
        let plan = plan_channel_member_migration(store, &actor, &id, MAIN_CHANNEL, false)?;
        let mut pre = Vec::with_capacity(plan.pre.len() + 1);
        pre.push(Precondition::NodeVersion { id: node_id.clone(), expected: node.version });
        pre.extend(plan.pre);

        let mut ops = Vec::with_capacity(plan.ops.len() + 2);
        ops.extend(plan.ops);
        ops.push(CommitOp::DeleteNode { id: node_id.clone(), actor: actor.clone() });
        ops.push(CommitOp::EmitEvent {
            actor: actor.clone(),
            kind: EVENT_CHANNEL_DELETED.into(),
            target: format!("node:{node_id}"),
            payload: json!({
                "channel": id,
                "moved_messages": plan.messages,
                "moved_tasks": plan.tasks,
                "removed_subscriptions": plan.subscriptions,
            }),
        });

        match store.commit_as(&commit_caller, &pre, &ops) {
            Ok(_) => {
                apply_channel_migration_followups(
                    store,
                    &commit_caller,
                    plan.deferred_actor_tags,
                    plan.other_edge_ops,
                )?;
                return Ok(ChannelDeleteOutcome {
                    id,
                    deleted: true,
                    moved_messages: plan.messages,
                    moved_tasks: plan.tasks,
                    removed_subscriptions: plan.subscriptions,
                });
            }
            Err(CommitError::PreconditionFailed(_)) if attempt < 3 => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(ChannelCrudError::Conflict(format!(
        "channel '#{id}' delete exceeded CAS retry limit"
    )))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolidateMainChannelReport {
    pub deleted_channel_nodes: usize,
    pub migrated_messages: usize,
    pub migrated_tasks_goals: usize,
    pub migrated_actors: usize,
    pub migrated_subscriptions: usize,
}

fn collect_nodes_with_tag(
    store: &Store,
    tag: &str,
    out: &mut BTreeMap<String, Node>,
) -> Result<(), CommitError> {
    let mut before_ts = None;
    let mut before_id: Option<String> = None;
    loop {
        let page = store
            .tag_entries_page(tag, before_ts, before_id.as_deref(), Some(200))
            .map_err(CommitError::Backend)?;
        if page.is_empty() {
            break;
        }
        let exhausted = page.len() < 200;
        let last = page.last().expect("page non-empty");
        before_ts = Some(last.created_at);
        before_id = Some(last.node_id.clone());
        for entry in page {
            if out.contains_key(&entry.node_id) {
                continue;
            }
            if let Some(node) =
                store.node_get(&entry.node_id).map_err(CommitError::Backend)?.filter(|n| !n.deleted)
            {
                out.insert(node.id.clone(), node);
            }
        }
        if exhausted {
            break;
        }
    }
    Ok(())
}

fn is_chat_post_candidate(node: &Node) -> bool {
    node.has_tag(MESSAGE_TAG)
        || (node.has_tag("post") && !is_non_post_node(node) && !is_excluded_chat_post_node(node))
}

fn preserve_created_at(node: &Node, obj: &mut serde_json::Map<String, Value>) {
    if obj.get("created_at").and_then(Value::as_i64).is_some() {
        return;
    }
    let orig_ts = obj
        .get("createdAt")
        .or_else(|| obj.get("created_ms"))
        .or_else(|| obj.get("createdMs"))
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at);
    obj.insert("created_at".into(), json!(orig_ts));
}

fn is_legacy_non_main_channel_opt_out(raw: &str, preserved: &BTreeSet<String>) -> bool {
    let t = raw.trim();
    let is_ch = t.starts_with("channel:") || t.starts_with('#') || t.starts_with("node:channel:");
    if !is_ch {
        return false;
    }
    let bare = strip_channel_prefix(t.strip_prefix("node:").unwrap_or(t));
    bare != MAIN_CHANNEL && !preserved.contains(&bare)
}

fn clean_opt_out_array(arr: &[Value], preserved: &BTreeSet<String>) -> (Vec<String>, bool) {
    let mut cleaned = BTreeSet::new();
    let mut dropped_legacy = false;
    for item in arr {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if is_legacy_non_main_channel_opt_out(t, preserved) {
            dropped_legacy = true;
            continue;
        }
        cleaned.insert(t.to_string());
    }
    (cleaned.into_iter().collect(), dropped_legacy)
}

fn commit_chunked_node_ops(
    store: &Store,
    caller: &Caller,
    ops_with_pre: Vec<(Precondition, CommitOp)>,
) -> Result<(), CommitError> {
    for chunk in ops_with_pre.chunks(100) {
        let pre: Vec<Precondition> = chunk.iter().map(|(p, _)| p.clone()).collect();
        let ops: Vec<CommitOp> = chunk.iter().map(|(_, o)| o.clone()).collect();
        store.commit_as(caller, &pre, &ops)?;
    }
    Ok(())
}

/// Idempotently consolidates any legacy multi-channel store state onto the single `main`
/// channel (`channel:main`):
/// - Soft-deletes explicit `channel` directory nodes (`channel:general`, `channel:ops`, etc.).
/// - Normalizes legacy `post` and non-`main` `channel:*` messages/tasks/goals/reviews onto
///   `channel:main` + `body.channel = "main"` while preserving existing `"post"` tags (so
///   `node_tag_index` keeps original timestamps), `created_at`, and thread links.
/// - Drops legacy non-`main` channel opt-outs (`channel:general`, `#ops`, etc.) from actor
///   `meta.opt_out` / `meta.unsubscribed` while preserving thread opt-outs.
/// - Migrates `subscribes` and `leads` edges targeting `node:channel:<other>` -> `node:channel:main`
///   (requiring an in-process `Store` for `leads` edges so `Caller::store()` bypasses RPC restrictions).
pub fn consolidate_main_channel(
    store: &Store,
) -> Result<ConsolidateMainChannelReport, CommitError> {
    let mut last_err = None;
    for _ in 0..4 {
        let mut pass_report = ConsolidateMainChannelReport::default();
        match consolidate_main_channel_pass(store, &mut pass_report) {
            Ok(()) => return Ok(pass_report),
            Err(e @ CommitError::PreconditionFailed(_)) => {
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.expect("retry loop recorded CAS precondition failure"))
}

fn consolidate_main_channel_pass(
    store: &Store,
    report: &mut ConsolidateMainChannelReport,
) -> Result<(), CommitError> {
    let summaries = list_tag_summaries(store, None).map_err(CommitError::Backend)?;
    let mut candidate_tags: BTreeSet<String> = BTreeSet::new();
    for s in summaries {
        if matches!(
            s.name.as_str(),
            "channel" | "post" | "message" | "task" | "goal" | "review" | "actor"
        ) || (s.name.starts_with("channel:") && s.name != MAIN_CHANNEL_TAG)
        {
            candidate_tags.insert(s.name);
        }
    }

    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    for tag in &candidate_tags {
        collect_nodes_with_tag(store, tag, &mut nodes)?;
    }

    let human = human_caller();

    // Phase 1: Preserve valid plugin-contributed `channel:imp::<plugin>` and user-created
    // `user_channel` directory nodes, and soft-delete all legacy `channel` directory nodes
    // (`channel:main` is a tag/scope rather than a `TAG_CHANNEL` node).
    let mut preserved_channels: BTreeSet<String> = BTreeSet::new();
    let mut channel_deletes: Vec<(Precondition, CommitOp)> = Vec::new();
    for node in nodes.values() {
        if node.has_tag(TAG_CHANNEL) {
            if let Some(pc) = parse_plugin_channel_node(node) {
                preserved_channels.insert(pc.id);
                continue;
            }
            if let Some(uc) = parse_user_channel_node(node) {
                preserved_channels.insert(uc.id);
                continue;
            }
            channel_deletes.push((
                Precondition::NodeVersion { id: node.id.clone(), expected: node.version },
                CommitOp::DeleteNode { id: node.id.clone(), actor: DEFAULT_HUMAN_PRINCIPAL.into() },
            ));
        }
    }
    let is_preserved_channel = |ch: &str| preserved_channels.contains(ch);
    let pick_preserved_channel = |node: &Node, body_ch: Option<&str>| -> Option<String> {
        for raw in node.tag_values("channel:") {
            if is_preserved_channel(raw) {
                return Some(raw.to_string());
            }
        }
        body_ch.filter(|ch| is_preserved_channel(ch)).map(str::to_string)
    };
    if !channel_deletes.is_empty() {
        let deleted_count = channel_deletes.len();
        commit_chunked_node_ops(store, &human, channel_deletes)?;
        report.deleted_channel_nodes += deleted_count;
    }

    // Phase 2: Normalize chat messages, tasks/goals/reviews, and actor opt-outs while preserving
    // registered plugin-contributed `imp::<plugin>` channels.
    let mut node_updates: Vec<(String, Precondition, CommitOp)> = Vec::new();
    let mut deferred_actor_updates: Vec<(Precondition, CommitOp, String, String)> = Vec::new();
    let mut pending_messages = 0usize;
    let mut pending_tasks_goals = 0usize;
    let mut pending_actors = 0usize;
    for node in nodes.values() {
        if node.has_tag(TAG_CHANNEL) {
            continue;
        }
        if is_chat_post_candidate(node) {
            let body_channel = node
                .body
                .get("channel")
                .and_then(Value::as_str)
                .map(|s| s.trim().trim_start_matches('#').to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let target_ch = pick_preserved_channel(node, body_channel.as_deref())
                .unwrap_or_else(|| MAIN_CHANNEL.to_string());
            let target_tag = format!("channel:{target_ch}");
            let has_other_ch_tag =
                node.tags.iter().any(|t| t.starts_with("channel:") && t != &target_tag);
            let has_legacy_post_channel = node.has_tag("post")
                && body_channel
                    .as_deref()
                    .is_some_and(|ch| ch != "post" && ch != MESSAGE_TAG && node.has_tag(ch));
            let has_other_body = body_channel.as_deref().is_some_and(|ch| ch != target_ch);
            let needs_target_channel_tag =
                (has_other_ch_tag || body_channel.is_some() || node.has_tag("post"))
                    && !node.has_tag(&target_tag);

            if has_other_ch_tag
                || has_legacy_post_channel
                || has_other_body
                || needs_target_channel_tag
            {
                // Preserve `"post"` as-is (do NOT synthesize `"message"`) so `node_tag_index`
                // keeps the legacy `"post"` row's original `created_at` and avoids jumping to `now`
                // or duplicating across `/api/feed` pages.
                let mut next_tags: Vec<String> = node
                    .tags
                    .iter()
                    .filter(|t| {
                        let is_other_ch = t.starts_with("channel:") && t.as_str() != target_tag;
                        let is_bare_ch = node.has_tag("post")
                            && body_channel.as_deref().is_some_and(|ch| {
                                ch != "post" && ch != MESSAGE_TAG && t.as_str() == ch
                            });
                        !is_other_ch && !is_bare_ch
                    })
                    .cloned()
                    .collect();
                if (has_other_ch_tag || body_channel.is_some() || node.has_tag("post"))
                    && !next_tags.iter().any(|t| t == &target_tag)
                {
                    next_tags.push(target_tag);
                }
                let next_tags = normalize_tags(&next_tags).map_err(CommitError::Validation)?;
                let mut next_body = node.body.clone();
                if let Some(obj) = next_body.as_object_mut() {
                    preserve_created_at(node, obj);
                    if obj.contains_key("channel") || has_other_ch_tag || node.has_tag("post") {
                        obj.insert("channel".into(), json!(target_ch));
                    }
                    obj.insert("_consolidated_at_version".into(), json!(node.version + 1));
                }
                node_updates.push((
                    DEFAULT_HUMAN_PRINCIPAL.to_string(),
                    Precondition::NodeVersion { id: node.id.clone(), expected: node.version },
                    CommitOp::PutNode {
                        id: Some(node.id.clone()),
                        tags: next_tags,
                        owner: node.owner.clone(),
                        body: next_body,
                    },
                ));
                pending_messages += 1;
            }
            continue;
        }

        if node.has_tag(TAG_TASK) || node.has_tag(TAG_GOAL) || node.has_tag(TAG_REVIEW) {
            let body_channel = node
                .body
                .get("channel")
                .and_then(Value::as_str)
                .map(|s| s.trim().trim_start_matches('#').to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let target_ch = pick_preserved_channel(node, body_channel.as_deref())
                .unwrap_or_else(|| MAIN_CHANNEL.to_string());
            let target_tag = format!("channel:{target_ch}");
            let has_other_ch_tag =
                node.tags.iter().any(|t| t.starts_with("channel:") && t != &target_tag);
            let has_other_body = body_channel.as_deref().is_some_and(|ch| ch != target_ch);
            if has_other_ch_tag || has_other_body {
                let mut next_tags: Vec<String> = node
                    .tags
                    .iter()
                    .filter(|t| !(t.starts_with("channel:") && t.as_str() != target_tag))
                    .cloned()
                    .collect();
                if !next_tags.iter().any(|t| t == &target_tag) {
                    next_tags.push(target_tag);
                }
                let next_tags = normalize_tags(&next_tags).map_err(CommitError::Validation)?;
                let mut next_body = node.body.clone();
                if let Some(obj) = next_body.as_object_mut() {
                    preserve_created_at(node, obj);
                    obj.insert("channel".into(), json!(target_ch));
                    obj.insert("_consolidated_at_version".into(), json!(node.version + 1));
                }
                node_updates.push((
                    DEFAULT_HUMAN_PRINCIPAL.to_string(),
                    Precondition::NodeVersion { id: node.id.clone(), expected: node.version },
                    CommitOp::PutNode {
                        id: Some(node.id.clone()),
                        tags: next_tags,
                        owner: node.owner.clone(),
                        body: next_body,
                    },
                ));
                pending_tasks_goals += 1;
            }
            continue;
        }

        if node.has_tag(TAG_ACTOR) {
            let norm_ch = |v: Option<&Value>| {
                v.and_then(Value::as_str)
                    .map(|s| s.trim().trim_start_matches('#').to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
            };
            let body_channel = norm_ch(node.body.get("channel"));
            let meta_channel = norm_ch(node.body.get("meta").and_then(|m| m.get("channel")));
            let target_ch = pick_preserved_channel(node, body_channel.as_deref())
                .or_else(|| {
                    meta_channel
                        .as_deref()
                        .filter(|ch| is_preserved_channel(ch))
                        .map(str::to_string)
                })
                .unwrap_or_else(|| MAIN_CHANNEL.to_string());
            let target_tag = format!("channel:{target_ch}");
            let has_other_ch_tag =
                node.tags.iter().any(|t| t.starts_with("channel:") && t != &target_tag);
            let has_other_body = body_channel.as_deref().is_some_and(|ch| ch != target_ch);
            let has_legacy_opt_out = ["opt_out", "unsubscribed"].iter().any(|key| {
                node.body
                    .get("meta")
                    .and_then(|m| m.get(*key))
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .any(|s| is_legacy_non_main_channel_opt_out(s, &preserved_channels))
                    })
            });
            if has_other_ch_tag || has_other_body || has_legacy_opt_out {
                let mut next_tags: Vec<String> = node
                    .tags
                    .iter()
                    .filter(|t| !(t.starts_with("channel:") && *t != &target_tag))
                    .cloned()
                    .collect();
                let needs_target_tag =
                    has_other_ch_tag && !next_tags.iter().any(|t| t == &target_tag);
                let is_self_owned_agent = node.id.starts_with("agent:") && node.owner == node.id;
                let mut deferred_tag = None;
                if needs_target_tag {
                    if is_self_owned_agent {
                        // Omit `target_tag` from the `human:owner` `PutNode` so `ProtectedWrites`
                        // does not pin it as a privileged tag blocking ephemeral self-reap; stamp
                        // it under `agent:<id>` immediately after `PutNode` (matching `TAG_OFFLINE`).
                        deferred_tag = Some(target_tag);
                    } else {
                        next_tags.push(target_tag);
                    }
                }
                let next_tags = normalize_tags(&next_tags).map_err(CommitError::Validation)?;
                let mut next_body = node.body.clone();
                if let Some(obj) = next_body.as_object_mut() {
                    if has_other_body {
                        obj.insert("channel".into(), json!(target_ch));
                    }
                    if has_legacy_opt_out {
                        if let Some(meta) = obj.get_mut("meta").and_then(Value::as_object_mut) {
                            for key in ["opt_out", "unsubscribed"] {
                                if let Some(arr) = meta.get(key).and_then(Value::as_array) {
                                    let (cleaned, dropped) =
                                        clean_opt_out_array(arr, &preserved_channels);
                                    if dropped {
                                        meta.insert(key.into(), json!(cleaned));
                                    }
                                }
                            }
                        }
                    }
                }
                let pre = Precondition::NodeVersion { id: node.id.clone(), expected: node.version };
                let put_op = CommitOp::PutNode {
                    id: Some(node.id.clone()),
                    tags: next_tags,
                    owner: node.owner.clone(),
                    body: next_body,
                };
                if let Some(tag) = deferred_tag {
                    deferred_actor_updates.push((pre, put_op, node.id.clone(), tag));
                } else {
                    node_updates.push((DEFAULT_HUMAN_PRINCIPAL.to_string(), pre, put_op));
                }
                pending_actors += 1;
            }
        }
    }

    let mut by_actor: BTreeMap<String, Vec<(Precondition, CommitOp)>> = BTreeMap::new();
    for (actor, pre, op) in node_updates {
        by_actor.entry(actor).or_default().push((pre, op));
    }
    for (actor, batch) in by_actor {
        commit_chunked_node_ops(store, &Caller::new(&actor), batch)?;
    }
    for (pre, put_op, actor_id, tag) in deferred_actor_updates {
        store.commit_as(&human, &[pre], &[put_op])?;
        let self_op = CommitOp::AddTags {
            id: actor_id.clone(),
            tags: vec![tag.clone()],
            actor: actor_id.clone(),
        };
        match store.commit_as(&Caller::new(&actor_id), &[], &[self_op]) {
            Ok(_) => {}
            Err(CommitError::PermissionDenied(_)) => {
                // Protected actors (e.g. `disabled`/`pinned`/`status:suspended`) reject agent
                // writes; fall back to `human:owner` so the migration stays complete.
                let human_op = CommitOp::AddTags {
                    id: actor_id,
                    tags: vec![tag],
                    actor: DEFAULT_HUMAN_PRINCIPAL.into(),
                };
                store.commit_as(&human, &[], &[human_op])?;
            }
            Err(err) => return Err(err),
        }
    }
    report.migrated_messages += pending_messages;
    report.migrated_tasks_goals += pending_tasks_goals;
    report.migrated_actors += pending_actors;

    // Phase 3: Migrate `subscribes` and `leads` edges targeting `node:channel:<other>` -> `node:channel:main`.
    let main_dst = Handle::Node(MAIN_CHANNEL_TAG.to_string());
    let main_dst_str = main_dst.as_str();
    for kind in [EDGE_KIND_SUBSCRIBES, "leads"] {
        let edges = store.edge_list_kind(None, None, Some(kind)).map_err(CommitError::Backend)?;
        let existing_main: HashSet<String> =
            edges.iter().filter(|e| e.dst == main_dst_str).map(|e| e.src.clone()).collect();
        let mut ops_by_src: BTreeMap<String, Vec<CommitOp>> = BTreeMap::new();
        let mut newly_added: HashSet<String> = HashSet::new();
        for e in edges {
            if let Some(dst_ch) = e.dst.strip_prefix("node:channel:") {
                if e.dst == main_dst_str || is_preserved_channel(dst_ch) {
                    continue;
                }
                let entry = ops_by_src.entry(e.src.clone()).or_default();
                if !existing_main.contains(&e.src) && newly_added.insert(e.src.clone()) {
                    entry.push(CommitOp::PutEdge {
                        actor: e.src.clone(),
                        src: e.src.clone(),
                        dst: main_dst.clone(),
                        kind: Some(kind.into()),
                    });
                }
                if let Ok(old_dst) = Handle::parse(&e.dst) {
                    entry.push(CommitOp::DeleteEdge {
                        actor: e.src.clone(),
                        src: e.src.clone(),
                        dst: old_dst,
                        kind: Some(kind.into()),
                    });
                }
                if kind == EDGE_KIND_SUBSCRIBES {
                    report.migrated_subscriptions += 1;
                }
            }
        }
        for (src, ops) in ops_by_src {
            if !ops.is_empty() {
                let caller = if kind == EDGE_KIND_SUBSCRIBES
                    && (src.starts_with("agent:") || src.starts_with("human:"))
                {
                    Caller::new(&src)
                } else {
                    Caller::store()
                };
                store.commit_as(&caller, &[], &ops)?;
            }
        }
    }

    Ok(())
}
