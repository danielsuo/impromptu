//! Canonical channel, subscription, and conversation workflow primitives (`channel_subscribe`,
//! `channel_unsubscribe`, `channel_create`, `channel_update`, `channel_delete`) composed over the
//! `impromptu_store` graph. Task CRUD, DAG, and review live solely in `plugins/tasks`.

use super::{EDGE_KIND_DERIVED_FROM, EDGE_KIND_SUBSCRIBES, EVENT_KIND_MESSAGE};
use crate::actors::{canonical_actor_id, TAG_ACTOR, TAG_AGENT, TAG_HUMAN};
use crate::channel_policy::{TAG_CHANNEL, TAG_CHANNEL_PREFIX};
use crate::conversation::{
    is_excluded_chat_post_node, is_valid_thread_parent, walk_to_thread_root, BRANCH_TAG,
    MESSAGE_TAG,
};
use crate::dedup::TAG_SUPERSEDED;
use crate::edges::{
    is_non_post_node, EDGE_KIND_ABOUT, EDGE_KIND_REPLIES_TO, EDGE_KIND_SUBTASK_OF,
};
use crate::goal_sync::{EDGE_KIND_STEP_OF, TAG_GOAL};
use impromptu_store::backend::{
    canonical_caller_principal, is_human_principal, normalize_tag, normalize_tags, opt_trimmed, validate_id, DEFAULT_HUMAN_PRINCIPAL,
    STORE_PRINCIPAL,
};
use impromptu_store::{
    human_caller, list_tag_summaries, Caller, CommitError, CommitOp, Handle, Node,
    NodeQuery, Precondition, Store, StoreRead, StoreReadResult, MAX_SNAPSHOT_READS,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub const TAG_TASK: &str = "task";
pub const TAG_REVIEW: &str = "review";
pub const TAG_PREFIX_DEFECT: &str = "defect:";
pub const TAG_DEFECT_ROLLUP: &str = "defect_rollup";
pub const DEFECT_ROLLUP_NODE_PREFIX: &str = "swarm:defect_rollup:";
pub const EVENT_REVIEW_DEFECT_RECORDED: &str = "review.defect_recorded";
pub const EVENT_REVIEW_SHIFT_LEFT: &str = "review.shift_left";
pub const DEFAULT_SHIFT_LEFT_THRESHOLD: usize = 2;
pub const DEFAULT_SHIFT_LEFT_WINDOW_MS: i64 = 14 * 24 * 60 * 60 * 1_000;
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
const MAX_CHANNEL_LEN: usize = 64;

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

pub(crate) fn clean_multiline(field: &str, raw: &str) -> Result<String, CommitError> {
    let t = raw.trim();
    if t.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
        return Err(CommitError::Validation(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(t.to_string())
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
    let nodes = store.node_query(NodeQuery {
        tags: vec![TAG_PLUGIN_CHANNEL.into()],
        limit: Some(64),
        ..Default::default()
    })?;
    let mut out: Vec<RegisteredPluginChannel> =
        nodes.iter().filter_map(parse_plugin_channel_node).collect();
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
    let first = store.node_query(NodeQuery {
        tags: vec![TAG_USER_CHANNEL.into()],
        limit: Some(500),
        ..Default::default()
    })?;
    let mut out: Vec<RegisteredUserChannel> = if first.len() < 500 {
        first.iter().filter_map(parse_user_channel_node).collect()
    } else {
        let mut nodes = BTreeMap::new();
        collect_nodes_with_tag(store, TAG_USER_CHANNEL, &mut nodes).map_err(|e| e.to_string())?;
        nodes.values().filter_map(parse_user_channel_node).collect()
    };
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

const MAX_ORIGIN_SNIPPET_CHARS: usize = 96;

/// Kind of work node linked to an originating message via [`EDGE_KIND_DERIVED_FROM`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DerivedWorkKind {
    Task,
    Goal,
}

/// Compact summary of a `task` or `goal` linked from a message via `<work> --derived_from--> node:<msg>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DerivedWorkRef {
    pub id: String,
    pub kind: DerivedWorkKind,
    pub title: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_on: Vec<crate::waiting::WaitTargetView>,
    pub updated_at: i64,
}

/// Compact back-link summary of a message referenced by `<work> --derived_from--> node:<msg>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OriginMessageRef {
    pub message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    pub primary: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedOrigin {
    pub(crate) message_id: String,
    pub(crate) thread_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OriginMutationPlan {
    pub(crate) to_add: Vec<String>,
    pub(crate) to_remove: Vec<String>,
    pub(crate) primary_message_id: Option<String>,
    pub(crate) primary_thread_id: Option<String>,
    pub(crate) final_origins: Vec<String>,
    pub(crate) changed: bool,
}

fn parse_origin_id(field: &str, raw: &str) -> Result<String, CommitError> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("node:").unwrap_or(trimmed).trim();
    validate_id(field, stripped).map(str::to_string).map_err(CommitError::Validation)
}

fn resolve_origin_message(
    store: &Store,
    field: &str,
    raw: &str,
) -> Result<ResolvedOrigin, CommitError> {
    let id = parse_origin_id(field, raw)?;
    let node = store
        .node_get(&id)
        .map_err(CommitError::Backend)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            CommitError::Validation(format!("{field} message '{id}' does not exist or is deleted"))
        })?;
    if !is_valid_thread_parent(&node) {
        return Err(CommitError::Validation(format!(
            "{field} node '{id}' is not a message or thread node"
        )));
    }
    let thread_id = walk_to_thread_root(store, node).map(|r| r.id).unwrap_or_else(|| id.clone());
    Ok(ResolvedOrigin { message_id: id, thread_id })
}

fn body_origin_ref(body: &Map<String, Value>, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .map(|s| s.strip_prefix("node:").unwrap_or(s).trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Validates and computes an atomic, idempotent `derived_from` provenance patch for a `task` or
/// `goal`, keeping an existing primary `origin_message_id` / `origin_thread_id` pinned unless it is
/// explicitly listed in `remove_origins`.
pub(crate) fn plan_origin_mutation(
    store: &Store,
    existing_id: Option<&str>,
    existing_body: Option<&Map<String, Value>>,
    origin_message_id: Option<&str>,
    add_origins: &[String],
    remove_origins: &[String],
) -> Result<OriginMutationPlan, CommitError> {
    let mut requested_add: Vec<ResolvedOrigin> = Vec::new();
    let mut requested_add_ids: BTreeSet<String> = BTreeSet::new();
    if let Some(raw) = opt_trimmed(origin_message_id) {
        let resolved = resolve_origin_message(store, "origin_message_id", &raw)?;
        if existing_id == Some(resolved.message_id.as_str()) {
            return Err(CommitError::Validation("origin_message_id cannot reference self".into()));
        }
        if requested_add_ids.insert(resolved.message_id.clone()) {
            requested_add.push(resolved);
        }
    }
    for raw in add_origins {
        if raw.trim().is_empty() {
            continue;
        }
        let resolved = resolve_origin_message(store, "add_origins", raw)?;
        if existing_id == Some(resolved.message_id.as_str()) {
            return Err(CommitError::Validation("add_origins cannot reference self".into()));
        }
        if requested_add_ids.insert(resolved.message_id.clone()) {
            requested_add.push(resolved);
        }
    }
    let mut requested_remove: BTreeSet<String> = BTreeSet::new();
    for raw in remove_origins {
        if raw.trim().is_empty() {
            continue;
        }
        requested_remove.insert(parse_origin_id("remove_origins", raw)?);
    }
    if let Some(dup) = requested_add_ids.intersection(&requested_remove).next() {
        return Err(CommitError::Validation(format!(
            "origin '{dup}' cannot be both added and removed in the same call"
        )));
    }

    let cur_edges = match existing_id {
        Some(id) => origin_message_ids(store, id).map_err(CommitError::Backend)?,
        None => Vec::new(),
    };
    let cur_edge_set: BTreeSet<String> = cur_edges.iter().cloned().collect();
    let cur_primary = existing_body.and_then(|b| body_origin_ref(b, "origin_message_id"));
    let cur_thread = existing_body.and_then(|b| body_origin_ref(b, "origin_thread_id"));

    if requested_add.is_empty() && requested_remove.is_empty() {
        let mut final_origins = cur_edges;
        if let Some(ref pm) = cur_primary {
            if let Some(pos) = final_origins.iter().position(|id| id == pm) {
                if pos > 0 {
                    let item = final_origins.remove(pos);
                    final_origins.insert(0, item);
                }
            } else {
                final_origins.insert(0, pm.clone());
            }
        }
        return Ok(OriginMutationPlan {
            to_add: Vec::new(),
            to_remove: Vec::new(),
            primary_message_id: cur_primary,
            primary_thread_id: cur_thread,
            final_origins,
            changed: false,
        });
    }

    let mut to_add = Vec::new();
    for r in &requested_add {
        if !cur_edge_set.contains(&r.message_id) {
            to_add.push(r.message_id.clone());
        }
    }
    let to_remove: Vec<String> =
        requested_remove.iter().filter(|id| cur_edge_set.contains(*id)).cloned().collect();

    let mut remaining: Vec<String> =
        cur_edges.into_iter().filter(|id| !requested_remove.contains(id)).collect();
    for id in &to_add {
        if !remaining.contains(id) {
            remaining.push(id.clone());
        }
    }

    let (primary_message_id, primary_thread_id) = match cur_primary.as_deref() {
        Some(cp) if !requested_remove.contains(cp) => {
            let tid = cur_thread.clone().or_else(|| {
                requested_add
                    .iter()
                    .find(|r| r.message_id == cp)
                    .map(|r| r.thread_id.clone())
            });
            (Some(cp.to_string()), tid)
        }
        _ => {
            let next_id = remaining.first().cloned().or_else(|| {
                requested_add.first().map(|r| r.message_id.clone())
            });
            let next_tid = match next_id.as_deref() {
                None => None,
                Some(nid) => requested_add
                    .iter()
                    .find(|r| r.message_id == nid)
                    .map(|r| r.thread_id.clone())
                    .or_else(|| {
                        store
                            .node_get(nid)
                            .ok()
                            .flatten()
                            .filter(|n| !n.deleted)
                            .and_then(|n| walk_to_thread_root(store, n))
                            .map(|r| r.id)
                    }),
            };
            (next_id, next_tid)
        }
    };

    if let Some(ref pm) = primary_message_id {
        if let Some(pos) = remaining.iter().position(|id| id == pm) {
            if pos > 0 {
                let item = remaining.remove(pos);
                remaining.insert(0, item);
            }
        } else {
            remaining.insert(0, pm.clone());
        }
    }

    let changed = !to_add.is_empty()
        || !to_remove.is_empty()
        || primary_message_id != cur_primary
        || primary_thread_id != cur_thread;

    Ok(OriginMutationPlan {
        to_add,
        to_remove,
        primary_message_id,
        primary_thread_id,
        final_origins: remaining,
        changed,
    })
}

pub(crate) fn apply_origin_plan_to_body(obj: &mut Map<String, Value>, plan: &OriginMutationPlan) {
    match &plan.primary_message_id {
        Some(mid) => {
            obj.insert("origin_message_id".into(), json!(mid));
        }
        None => {
            obj.remove("origin_message_id");
        }
    }
    match &plan.primary_thread_id {
        Some(tid) => {
            obj.insert("origin_thread_id".into(), json!(tid));
        }
        None => {
            obj.remove("origin_thread_id");
        }
    }
}

pub(crate) fn append_origin_edge_ops(
    ops: &mut Vec<CommitOp>,
    actor: &str,
    src_id: &str,
    plan: &OriginMutationPlan,
) {
    for mid in &plan.to_add {
        ops.push(CommitOp::PutEdge {
            actor: actor.to_string(),
            src: src_id.to_string(),
            dst: Handle::Node(mid.clone()),
            kind: Some(EDGE_KIND_DERIVED_FROM.into()),
        });
    }
    for mid in &plan.to_remove {
        ops.push(CommitOp::DeleteEdge {
            actor: actor.to_string(),
            src: src_id.to_string(),
            dst: Handle::Node(mid.clone()),
            kind: Some(EDGE_KIND_DERIVED_FROM.into()),
        });
    }
}

/// Lists originating message IDs linked from `node_id` via `<node_id> --derived_from--> node:<msg>`,
/// ordered by edge creation time then message ID.
pub fn origin_message_ids(store: &Store, node_id: &str) -> Result<Vec<String>, String> {
    let id = validate_id("node_id", node_id)?;
    let mut edges = store.edge_list_kind(Some(id), None, Some(EDGE_KIND_DERIVED_FROM))?;
    edges.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.dst.cmp(&b.dst)));
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for e in edges {
        let Some(mid) = e.dst.strip_prefix("node:").map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if seen.insert(mid.to_string()) {
            out.push(mid.to_string());
        }
    }
    Ok(out)
}

fn compact_message_snippet(node: &Node) -> Option<String> {
    let raw = ["title", "body", "text", "prompt"]
        .into_iter()
        .find_map(|k| node.body.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))?;
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(MAX_ORIGIN_SNIPPET_CHARS).collect();
    if chars.next().is_some() {
        Some(format!("{}…", head.trim_end()))
    } else {
        Some(head)
    }
}

/// Resolves human-readable back-links for all originating messages of a `task` or `goal` node
/// (primary `body.origin_message_id` first, then remaining `derived_from` edges). Missing or
/// deleted origin messages are returned with `deleted: true` instead of failing.
pub fn origin_messages_for(store: &Store, node: &Node) -> Result<Vec<OriginMessageRef>, String> {
    let body_obj = node.body.as_object();
    let primary_id = body_obj.and_then(|b| body_origin_ref(b, "origin_message_id"));
    let primary_thread = body_obj.and_then(|b| body_origin_ref(b, "origin_thread_id"));
    let mut ids = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(ref pid) = primary_id {
        if seen.insert(pid.clone()) {
            ids.push(pid.clone());
        }
    }
    for mid in origin_message_ids(store, &node.id)? {
        if seen.insert(mid.clone()) {
            ids.push(mid);
        }
    }
    let effective_primary = primary_id.as_deref().or_else(|| ids.first().map(String::as_str));
    let mut out = Vec::with_capacity(ids.len());
    for mid in &ids {
        let is_primary = effective_primary == Some(mid.as_str());
        let stored_tid = if primary_id.as_deref() == Some(mid.as_str()) {
            primary_thread.clone()
        } else {
            None
        };
        match store.node_get(mid)?.filter(|n| !n.deleted) {
            Some(msg) => {
                let author = msg
                    .body
                    .get("author")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&msg.owner)
                    .to_string();
                let channel = msg
                    .body
                    .get("channel")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| msg.tag_value(TAG_CHANNEL_PREFIX))
                    .map(str::to_string);
                let snippet = compact_message_snippet(&msg);
                let thread_id = stored_tid
                    .or_else(|| walk_to_thread_root(store, msg).map(|r| r.id))
                    .or_else(|| Some(mid.clone()));
                out.push(OriginMessageRef {
                    message_id: mid.clone(),
                    thread_id,
                    author: (!author.is_empty()).then_some(author),
                    channel,
                    snippet,
                    primary: is_primary,
                    deleted: false,
                });
            }
            None => out.push(OriginMessageRef {
                message_id: mid.clone(),
                thread_id: stored_tid,
                author: None,
                channel: None,
                snippet: None,
                primary: is_primary,
                deleted: true,
            }),
        }
    }
    Ok(out)
}

fn derived_status_rank(status: &str) -> u8 {
    match status.trim().to_ascii_lowercase().as_str() {
        "waiting_on_human" | "needs_decision" => 0,
        "blocked" => 1,
        "in_progress" | "active" => 2,
        "in_review" | "approved" => 3,
        "todo" => 4,
        _ => 5,
    }
}

fn summarize_derived_work(node: &Node) -> Option<DerivedWorkRef> {
    let is_superseded = node.has_tag(TAG_SUPERSEDED)
        || node
            .body
            .get("superseded_by")
            .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()));
    if node.deleted || is_superseded {
        return None;
    }
    let kind = if node.has_tag(TAG_TASK) {
        DerivedWorkKind::Task
    } else if node.has_tag(TAG_GOAL) {
        DerivedWorkKind::Goal
    } else {
        return None;
    };
    let default_status = match kind {
        DerivedWorkKind::Task => TaskStatus::Todo.as_str(),
        DerivedWorkKind::Goal => "active",
    };
    let status = node
        .tag_value("status:")
        .or_else(|| node.body.get("status").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| default_status.to_string());
    if status == TAG_SUPERSEDED {
        return None;
    }
    let title = node
        .body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&node.id)
        .to_string();
    let body_str = |k: &str| {
        node.body
            .get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let goal_id = body_str("goal_id")
        .filter(|g| !g.eq_ignore_ascii_case("new") && !g.eq_ignore_ascii_case("none"));
    let channel = body_str("channel").or_else(|| node.tag_value(TAG_CHANNEL_PREFIX).map(str::to_string));
    let body_obj = node.body.as_object();
    Some(DerivedWorkRef {
        id: node.id.clone(),
        kind,
        title,
        status,
        active_form: body_str("active_form"),
        summary: body_str("summary"),
        thread_id: body_str("thread_id"),
        channel,
        goal_id,
        origin_task_id: body_str("origin_task_id"),
        origin_message_id: body_obj.and_then(|b| body_origin_ref(b, "origin_message_id")),
        origin_thread_id: body_obj.and_then(|b| body_origin_ref(b, "origin_thread_id")),
        waiting_on: crate::waiting::collect_wait_targets(&node.tags)
            .into_iter()
            .map(crate::waiting::WaitTargetView::from)
            .collect(),
        updated_at: node.updated_at,
    })
}

/// Projects non-deleted, non-superseded `task` and `goal` nodes linked via incoming `derived_from`
/// edges strictly for the supplied `message_ids` (`O(message_ids.len())` targeted lookups batched
/// via `Store::read_snapshot` in chunks of `MAX_SNAPSHOT_READS`; never scans the full `nodes` or
/// `edges` tables). Keys with zero linked items are omitted.
pub fn derived_work_for_messages(
    store: &Store,
    message_ids: &[String],
) -> Result<BTreeMap<String, Vec<DerivedWorkRef>>, String> {
    let mut out: BTreeMap<String, Vec<DerivedWorkRef>> = BTreeMap::new();
    let mut seen_msgs: HashSet<&str> = HashSet::with_capacity(message_ids.len());
    let mut unique_msgs: Vec<&str> = Vec::with_capacity(message_ids.len());
    for raw in message_ids {
        let mid = raw.trim();
        if !mid.is_empty() && seen_msgs.insert(mid) {
            unique_msgs.push(mid);
        }
    }
    if unique_msgs.is_empty() {
        return Ok(out);
    }

    let mut srcs_by_msg: Vec<(&str, Vec<String>)> = Vec::new();
    let mut all_src_ids: BTreeSet<String> = BTreeSet::new();
    for chunk in unique_msgs.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|mid| StoreRead::Edges {
                src: None,
                dst: Some(Handle::Node((*mid).to_string()).as_str()),
                kind: Some(EDGE_KIND_DERIVED_FROM.to_string()),
            })
            .collect();
        let snap = store.read_snapshot(reads)?;
        for (mid, res) in chunk.iter().zip(snap.results) {
            let edges = match res {
                StoreReadResult::Edges(rows) => rows,
                other => return Err(format!("unexpected derived_from Edges result: {other:?}")),
            };
            if edges.is_empty() {
                continue;
            }
            let mut seen_src = BTreeSet::new();
            let mut srcs = Vec::new();
            for e in edges {
                if seen_src.insert(e.src.clone()) {
                    all_src_ids.insert(e.src.clone());
                    srcs.push(e.src);
                }
            }
            srcs_by_msg.push((*mid, srcs));
        }
    }
    if srcs_by_msg.is_empty() {
        return Ok(out);
    }

    let src_vec: Vec<String> = all_src_ids.into_iter().collect();
    let mut node_cache: BTreeMap<String, DerivedWorkRef> = BTreeMap::new();
    for chunk in src_vec.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        let snap = store.read_snapshot(reads)?;
        for res in snap.results {
            if let StoreReadResult::Node(Some(node)) = res {
                if let Some(summary) = summarize_derived_work(&node) {
                    node_cache.insert(summary.id.clone(), summary);
                }
            }
        }
    }

    let mut pending: Vec<(&str, Vec<DerivedWorkRef>, bool)> = Vec::with_capacity(srcs_by_msg.len());
    let mut need_step_goals: BTreeSet<String> = BTreeSet::new();
    for (mid, srcs) in srcs_by_msg {
        let mut items = Vec::new();
        let mut has_task = false;
        let mut has_goal = false;
        for sid in srcs {
            if let Some(item) = node_cache.get(&sid) {
                match item.kind {
                    DerivedWorkKind::Task => has_task = true,
                    DerivedWorkKind::Goal => has_goal = true,
                }
                items.push(item.clone());
            }
        }
        let mixed = has_task && has_goal;
        if mixed {
            for item in &items {
                if item.kind == DerivedWorkKind::Task && item.goal_id.is_none() {
                    need_step_goals.insert(item.id.clone());
                }
            }
        }
        if !items.is_empty() {
            pending.push((mid, items, mixed));
        }
    }

    let mut step_goal_cache: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if !need_step_goals.is_empty() {
        let task_ids: Vec<String> = need_step_goals.into_iter().collect();
        for chunk in task_ids.chunks(MAX_SNAPSHOT_READS / 2) {
            let mut reads = Vec::with_capacity(chunk.len() * 2);
            for tid in chunk {
                reads.push(StoreRead::Edges {
                    src: Some(tid.clone()),
                    dst: None,
                    kind: Some(EDGE_KIND_SUBTASK_OF.to_string()),
                });
                reads.push(StoreRead::Edges {
                    src: Some(tid.clone()),
                    dst: None,
                    kind: Some(EDGE_KIND_STEP_OF.to_string()),
                });
            }
            let snap = store.read_snapshot(reads)?;
            for (tid, pair) in chunk.iter().zip(snap.results.chunks_exact(2)) {
                let mut parents = Vec::new();
                for res in pair {
                    if let StoreReadResult::Edges(edges) = res {
                        for e in edges {
                            if let Some(gid) = e.dst.strip_prefix("node:") {
                                let g = gid.to_string();
                                if !parents.contains(&g) {
                                    parents.push(g);
                                }
                            }
                        }
                    }
                }
                step_goal_cache.insert(tid.clone(), parents);
            }
        }
    }

    for (mid, mut items, mixed) in pending {
        if mixed {
            let goal_ids: BTreeSet<String> = items
                .iter()
                .filter(|i| i.kind == DerivedWorkKind::Goal)
                .map(|i| i.id.clone())
                .collect();
            for item in &mut items {
                if item.kind == DerivedWorkKind::Task && item.goal_id.is_none() {
                    if let Some(parents) = step_goal_cache.get(&item.id) {
                        item.goal_id = parents.iter().find(|gid| goal_ids.contains(*gid)).cloned();
                    }
                }
            }
        }
        items.sort_by(|a, b| {
            derived_status_rank(&a.status)
                .cmp(&derived_status_rank(&b.status))
                .then_with(|| a.id.cmp(&b.id))
        });
        out.insert(mid.to_string(), items);
    }
    Ok(out)
}

/// Projects non-deleted, non-superseded `task` and `goal` nodes derived from a single message.
pub fn derived_work_for_message(
    store: &Store,
    message_id: &str,
) -> Result<Vec<DerivedWorkRef>, String> {
    let id = validate_id("message_id", message_id)?.to_string();
    Ok(derived_work_for_messages(store, std::slice::from_ref(&id))?.remove(&id).unwrap_or_default())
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
            kind: Some(EDGE_KIND_REPLIES_TO.into()),
        });
    }
    if parent_thread_id != Some(task_id) {
        let nh = Handle::Node(task_id.to_string());
        handles.push(nh.as_str());
        ops.push(CommitOp::PutEdge {
            actor: actor.to_string(),
            src: audit_id.to_string(),
            dst: nh,
            kind: Some(EDGE_KIND_ABOUT.into()),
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

/// Prunes stale `actor --working_on--> node:<other>` edges left behind when another actor closes
/// or reassigns a task (keeping edges on `status:in_review` so implementer self-approval remains
/// blocked, on `status:in_progress` tasks still assigned to `actor`, and on live non-task nodes).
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
        if node.id.starts_with(TAG_CHANNEL_PREFIX) {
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
        if node.id.starts_with(TAG_CHANNEL_PREFIX) {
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
        let missing: Vec<String> = page
            .into_iter()
            .map(|e| e.node_id)
            .filter(|id| !out.contains_key(id))
            .collect();
        for chunk in missing.chunks(MAX_SNAPSHOT_READS) {
            let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
            let snap = store.read_snapshot(reads).map_err(CommitError::Backend)?;
            for res in snap.results {
                if let StoreReadResult::Node(Some(node)) = res {
                    if !node.deleted {
                        out.insert(node.id.clone(), node);
                    }
                }
            }
        }
        if exhausted {
            break;
        }
    }
    Ok(())
}

const NON_CHANNEL_ENTITY_TAGS: &[&str] = &[
    TAG_TASK,
    TAG_GOAL,
    MESSAGE_TAG,
    "post",
    TAG_REVIEW,
    "feedback",
    "idea",
    "knowledge",
    "artifact",
    BRANCH_TAG,
];

/// Returns `true` only for genuine `channel:*` metadata nodes eligible for legacy/malformed
/// channel cleanup — never non-`channel:*` records or nodes carrying reserved entity tags that
/// happen to use the bare `"channel"` topic tag.
fn is_channel_metadata_node(node: &Node) -> bool {
    node.id.starts_with(TAG_CHANNEL_PREFIX)
        && node.has_tag(TAG_CHANNEL)
        && !is_non_post_node(node)
        && !NON_CHANNEL_ENTITY_TAGS.iter().any(|t| node.has_tag(t))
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
        if !node.id.starts_with(TAG_CHANNEL_PREFIX) || !node.has_tag(TAG_CHANNEL) {
            continue;
        }
        if let Some(pc) = parse_plugin_channel_node(node) {
            preserved_channels.insert(pc.id);
            continue;
        }
        if let Some(uc) = parse_user_channel_node(node) {
            preserved_channels.insert(uc.id);
            continue;
        }
        if is_channel_metadata_node(node) {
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
        if node.id.starts_with(TAG_CHANNEL_PREFIX) {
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
