//! Explicit user-facing [`ConversationMessage`] boundary and lightweight branch forking over [`Store`].

use crate::store_host::StoreError;
use crate::activity::normalize_node_ref;
use crate::edges::{
    canonical_channel_for_store, is_non_post_node, list_registered_plugin_channels,
    list_registered_user_channels, resolve_about_tag_plugin_channel, resolve_node_channel,
    RegisteredPluginChannel, RegisteredUserChannel, EDGE_KIND_ABOUT, EDGE_KIND_REPLIES_TO,
    EVENT_KIND_MESSAGE, MAIN_CHANNEL, NON_POST_NODE_TAGS,
};
use impromptu_core::StateFn;
use impromptu_core::state::{
    canonical_caller_principal, is_human_principal, next_node_id, normalize_tag, opt_trimmed,
    validate_id, validate_multi_user_principal, Caller, CommitError, CommitOp, Edge, Handle,
    IncomingTreeQuery, Node, NodeQuery, Precondition, StoreEvent, StoreRead, StoreReadResult,
    TagExclusion, DEFAULT_HUMAN_PRINCIPAL, MAX_SNAPSHOT_READS,
};
use impromptu_core::state::{commit_fresh_numbered_backend, StoreBackend, StoreBackendExt, TagPredicate};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub const MESSAGE_TAG: &str = "message";
pub const BRANCH_TAG: &str = "branch";
pub const VIEW_TAG_PREFIX: &str = "view:";
pub const MAX_SOURCE_VIEW_LEN: usize = 32;
pub const EDGE_KIND_FORKED_FROM: &str = "forked_from";
/// Retired reply edge-kind alias retained solely for read-side matching, write rejection, and
/// idempotent `store_migrate` / `backfill_typed_graph` canonicalization into
/// [`EDGE_KIND_REPLIES_TO`].
pub(crate) const RETIRED_REPLY_EDGE_KIND: &str = "reply_to";
/// JSON body field naming a parent message/node ID on legacy messages and `note` nodes.
pub(crate) const BODY_FIELD_REPLY_TO: &str = "reply_to";
pub(crate) const BODY_PARENT_REF_KEYS: &[&str] =
    &[BODY_FIELD_REPLY_TO, "replyTo", "parent_id", "parentId"];
pub const THREAD_FORKED_EVENT: &str = "thread.forked";
pub(crate) const MAX_THREAD_ROOT_HOPS: usize = 32;
const MAX_LINEAGE_DEPTH: usize = 256;
pub const EXCLUDED_CHAT_POST_TAGS: &[&str] = &[
    BRANCH_TAG,
    "feedback",
    "idea",
    "onboarding_state",
    "ui_tmux_state",
    "ui_construction",
    "task",
    "goal",
    "review",
    "channel",
    "knowledge",
    "artifact",
    "aux",
    "doc",
    "report",
    "plot",
    "dataset",
    "snapshot",
    "decision",
    "runbook",
    "note",
    "brief_note",
    "diff_comment",
    "diff_review",
];

pub const DIFF_COMMENT_TAG: &str = "diff_comment";
pub const DIFF_REVIEW_TAG: &str = "diff_review";

pub fn is_diff_review_entity_node(n: &Node) -> bool {
    n.has_tag(DIFF_COMMENT_TAG) || n.has_tag(DIFF_REVIEW_TAG)
}

pub fn is_excluded_chat_post_node(n: &Node) -> bool {
    EXCLUDED_CHAT_POST_TAGS.iter().any(|t| n.has_tag(t))
}

/// Returns `true` when `n` is an isolated `branch` node (defaulting `isolated` to `true`).
pub fn is_isolated_branch_node(n: &Node) -> bool {
    n.has_tag(BRANCH_TAG) && n.body["isolated"].as_bool().unwrap_or(true)
}

/// Returns `true` when `n` is a live read-only `/btw` side-question `branch` node.
pub fn is_side_question_branch(n: &Node) -> bool {
    !n.deleted
        && n.has_tag(BRANCH_TAG)
        && n.body.get("side_question").and_then(Value::as_bool) == Some(true)
}

/// Returns `true` when `id` resolves to a live `/btw` side-question `branch` node in `s`.
pub fn is_side_question_branch_id(s: &dyn StoreBackend, id: &str) -> bool {
    let t = id.trim();
    !t.is_empty() && s.node_get(t).ok().flatten().is_some_and(|n| is_side_question_branch(&n))
}

pub fn is_chat_message_node(n: &Node) -> bool {
    !n.deleted
        && !is_diff_review_entity_node(n)
        && (n.has_tag(MESSAGE_TAG)
            || (n.has_tag("post") && !is_non_post_node(n) && !is_excluded_chat_post_node(n)))
}

pub(crate) fn is_valid_thread_parent(node: &Node) -> bool {
    !node.deleted
        && !is_non_post_node(node)
        && !is_diff_review_entity_node(node)
        && (node.has_tag(MESSAGE_TAG)
            || (node.has_tag("post") && !is_excluded_chat_post_node(node))
            || node.has_tag(BRANCH_TAG))
}

pub(crate) fn is_reply_edge_kind(kind: &str) -> bool {
    matches!(kind.trim(), EDGE_KIND_REPLIES_TO | RETIRED_REPLY_EDGE_KIND | "parent")
}

pub(crate) const REPLY_PARENT_BODY_KEYS: &[&str] =
    &[BODY_FIELD_REPLY_TO, "replyTo", "parent_id", "parentId", "thread_id", "threadId"];

pub(crate) fn parent_thread_ref(node: &Node) -> Option<String> {
    REPLY_PARENT_BODY_KEYS.iter().find_map(|k| {
        node.body
            .get(*k)
            .and_then(Value::as_str)
            .and_then(normalize_node_ref)
            .filter(|id| id != &node.id)
    })
}

pub(crate) fn is_reply_edge_for_walk(edge: &Edge) -> bool {
    let Some(dst) = edge.dst.strip_prefix("node:") else {
        return false;
    };
    if dst.is_empty() || dst == edge.src {
        return false;
    }
    let kind = edge.kind.trim();
    is_reply_edge_kind(kind) || kind.is_empty()
}

/// Walks reply-parent references and edges from `start` up to the enclosing canonical thread
/// root (up to [`MAX_THREAD_ROOT_HOPS`], stopping at any [`BRANCH_TAG`] node so branch replies
/// remain anchored to that branch).
pub(crate) fn walk_to_thread_root(store: &dyn StoreBackend, start: Node) -> Option<Node> {
    let mut cur = start;
    let mut seen = HashSet::from([cur.id.clone()]);
    for _ in 0..MAX_THREAD_ROOT_HOPS {
        if cur.has_tag(BRANCH_TAG) {
            break;
        }
        let explicit_thread_present = cur
            .body
            .get("thread_id")
            .or_else(|| cur.body.get("threadId"))
            .and_then(Value::as_str)
            .and_then(normalize_node_ref)
            .is_some();
        let next_node = REPLY_PARENT_BODY_KEYS
            .iter()
            .copied()
            .filter_map(|k| cur.body.get(k).and_then(Value::as_str).and_then(normalize_node_ref))
            .filter(|id| id != &cur.id && !seen.contains(id))
            .find_map(|nid| store.node_get(&nid).ok().flatten().filter(is_valid_thread_parent))
            .or_else(|| {
                if explicit_thread_present {
                    return None;
                }
                // Only follow `body.node_id` when `thread_id` is absent and it points to a
                // message/thread parent so root posts tagged `about` a task stay anchored.
                cur.body
                    .get("node_id")
                    .or_else(|| cur.body.get("nodeId"))
                    .and_then(Value::as_str)
                    .and_then(normalize_node_ref)
                    .filter(|id| id != &cur.id && !seen.contains(id))
                    .and_then(|nid| {
                        store.node_get(&nid).ok().flatten().filter(is_valid_thread_parent)
                    })
            })
            .or_else(|| {
                store.edge_list(Some(&cur.id), None).ok().and_then(|es| {
                    es.into_iter().find_map(|e| {
                        if !is_reply_edge_for_walk(&e) {
                            return None;
                        }
                        let nid = normalize_node_ref(&e.dst).filter(|id| !seen.contains(id))?;
                        store.node_get(&nid).ok().flatten().filter(is_valid_thread_parent)
                    })
                })
            });

        let Some(parent) = next_node else {
            break;
        };
        seen.insert(parent.id.clone());
        cur = parent;
    }
    is_valid_thread_parent(&cur).then_some(cur)
}

/// Returns `true` for a canonical single-segment originating view slug
/// (`^[a-z](?:[a-z0-9_-]{0,30}[a-z0-9_])?$`, excluding JS prototype keys).
/// Rejects trailing `-` so `normalize_tag("view:<slug>")` round-trips losslessly,
/// and rejects `:` so two-colon `packages/views` tags (`view:<ns>:*`) can never collide.
pub fn is_valid_source_view(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= MAX_SOURCE_VIEW_LEN
        && bytes.last() != Some(&b'-')
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        && !matches!(raw, "constructor" | "prototype" | "__proto__")
}

/// Validates a canonical single-segment originating view slug fail-closed.
pub fn validate_source_view(raw: &str) -> Result<&str, String> {
    if is_valid_source_view(raw) {
        Ok(raw)
    } else {
        Err(format!(
            "invalid source_view '{raw}': expected canonical single-segment lowercase view slug matching ^[a-z](?:[a-z0-9_-]{{0,30}}[a-z0-9_])?$"
        ))
    }
}

/// Formats a validated canonical `view:<slug>` Store tag.
pub fn source_view_tag(raw: &str) -> Result<String, String> {
    Ok(format!("{VIEW_TAG_PREFIX}{}", validate_source_view(raw)?))
}

/// Extracts the deterministic (lexicographically first) canonical single-segment
/// `view:<slug>` originating view from `Node.tags`, ignoring two-colon `view:<ns>:*` tags.
pub fn source_view_from_tags(tags: &[String]) -> Option<String> {
    tags.iter()
        .filter_map(|t| t.strip_prefix(VIEW_TAG_PREFIX))
        .filter(|slug| is_valid_source_view(slug))
        .min()
        .map(str::to_string)
}

fn tag_enters_view_namespace(tag: &str) -> bool {
    tag.trim_start()
        .get(..VIEW_TAG_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(VIEW_TAG_PREFIX))
        || normalize_tag(tag).ok().is_some_and(|n| n.starts_with(VIEW_TAG_PREFIX))
}

fn chat_kind_tag(tag: &str) -> Option<String> {
    normalize_tag(tag).ok().filter(|n| n == MESSAGE_TAG || n == "post")
}

fn validate_strict_message_view_tag(tag: &str) -> Result<&str, String> {
    let slug = tag.strip_prefix(VIEW_TAG_PREFIX).ok_or_else(|| {
        format!("invalid message view tag '{tag}': expected exact lowercase 'view:<slug>'")
    })?;
    validate_source_view(slug)
        .map_err(|_| format!("invalid message view tag '{tag}': expected canonical single-segment 'view:<slug>'"))
}

fn validate_view_tag_set<'a>(view_tags: impl IntoIterator<Item = &'a str>) -> Result<(), String> {
    let mut seen: Option<&str> = None;
    for raw in view_tags {
        let slug = validate_strict_message_view_tag(raw)?;
        if let Some(prev) = seen {
            if prev != slug {
                return Err(format!(
                    "message node may carry at most one view:<slug> tag (got 'view:{prev}' and 'view:{slug}')"
                ));
            }
        } else {
            seen = Some(slug);
        }
    }
    Ok(())
}

/// Validates `view:*` tags on a `PutNode` tag slice when the node carries `message` or `post`.
/// Non-message nodes (such as `view_*` entities with two-colon `view:<ns>:*` tags) are untouched.
pub fn validate_message_view_tags(tags: &[String]) -> Result<(), String> {
    if !tags.iter().any(|t| chat_kind_tag(t).is_some()) {
        return Ok(());
    }
    validate_view_tag_set(
        tags.iter().filter(|t| tag_enters_view_namespace(t)).map(String::as_str),
    )
}

#[derive(Default)]
struct StagedMsgView {
    chat_tags: BTreeSet<String>,
    view_tags: BTreeSet<String>,
}

impl StagedMsgView {
    fn from_tags(tags: &[String]) -> Self {
        let mut out = Self::default();
        out.add_tags(tags);
        out
    }

    fn add_tags(&mut self, tags: &[String]) {
        for t in tags {
            if let Some(ck) = chat_kind_tag(t) {
                self.chat_tags.insert(ck);
            }
            if tag_enters_view_namespace(t) {
                self.view_tags.insert(t.clone());
            }
        }
    }

    fn remove_tags(&mut self, tags: &[String]) {
        for t in tags {
            if let Some(ck) = chat_kind_tag(t) {
                self.chat_tags.remove(&ck);
            }
            if tag_enters_view_namespace(t) {
                let norm = normalize_tag(t).ok();
                self.view_tags.retain(|cur| {
                    cur != t && !(norm.is_some() && normalize_tag(cur).ok() == norm)
                });
            }
        }
    }
}

async fn load_staged_msg_view<'a>(
    staged: &'a mut BTreeMap<String, StagedMsgView>,
    node_id: &str,
    state: &Option<StateFn>,
) -> Result<&'a mut StagedMsgView, String> {
    if !staged.contains_key(node_id) {
        let existing = match state {
            Some(sf) => crate::store_util::read_node(sf, node_id)
                .await?
                .filter(|n| !n.deleted)
                .map(|n| StagedMsgView::from_tags(&n.tags))
                .unwrap_or_default(),
            None => StagedMsgView::default(),
        };
        staged.insert(node_id.to_string(), existing);
    }
    Ok(staged.entry(node_id.to_string()).or_default())
}

/// Validates inside an existing `store.commit.before` gate (zero new hooks) that every
/// `message`/`post` node carries at most one canonical single-segment `view:<slug>` tag and
/// never a malformed or reserved two-colon `view:<ns>:*` tag.
pub async fn validate_message_view_before_commit_async(
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), String> {
    let relevant = ops.iter().any(|op| match op {
        CommitOp::PutNode { tags, .. } => tags.iter().any(|t| tag_enters_view_namespace(t)),
        CommitOp::AddTags { tags, .. } => {
            tags.iter().any(|t| tag_enters_view_namespace(t) || chat_kind_tag(t).is_some())
        }
        _ => false,
    });
    if !relevant {
        return Ok(());
    }
    let mut staged: BTreeMap<String, StagedMsgView> = BTreeMap::new();
    let mut deleted: BTreeSet<String> = BTreeSet::new();
    let mut dirty: BTreeSet<String> = BTreeSet::new();
    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, .. } => {
                if let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let was_deleted = deleted.remove(nid);
                    if tags.is_empty() && !was_deleted {
                        // Empty PutNode.tags preserves the existing live node's tags.
                        continue;
                    }
                    let next = StagedMsgView::from_tags(tags);
                    let check = !next.chat_tags.is_empty() && !next.view_tags.is_empty();
                    staged.insert(nid.to_string(), next);
                    if check {
                        dirty.insert(nid.to_string());
                    } else {
                        dirty.remove(nid);
                    }
                } else {
                    validate_message_view_tags(tags)?;
                }
            }
            CommitOp::PatchNode { id, .. } => {
                let nid = id.trim();
                if deleted.remove(nid) {
                    staged.insert(nid.to_string(), StagedMsgView::default());
                    dirty.remove(nid);
                }
            }
            CommitOp::AddTags { id, tags, .. } => {
                if tags.iter().any(|t| tag_enters_view_namespace(t) || chat_kind_tag(t).is_some()) {
                    let nid = id.trim();
                    let entry = load_staged_msg_view(&mut staged, nid, state).await?;
                    entry.add_tags(tags);
                    dirty.insert(nid.to_string());
                }
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                if tags.iter().any(|t| tag_enters_view_namespace(t) || chat_kind_tag(t).is_some()) {
                    let nid = id.trim();
                    let entry = load_staged_msg_view(&mut staged, nid, state).await?;
                    entry.remove_tags(tags);
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                let nid = id.trim();
                staged.insert(nid.to_string(), StagedMsgView::default());
                deleted.insert(nid.to_string());
                dirty.remove(nid);
            }
            _ => {}
        }
    }
    for nid in dirty {
        if let Some(entry) = staged.get(&nid) {
            if !entry.chat_tags.is_empty() {
                validate_view_tag_set(entry.view_tags.iter().map(String::as_str))?;
            }
        }
    }
    Ok(())
}

fn de_null_vec<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Option::<Vec<String>>::deserialize(d).map(Option::unwrap_or_default)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationMessage {
    pub id: String,
    pub author: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_view: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<crate::chat_digest::MessageAudience>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_on: Vec<crate::waiting::WaitTarget>,
    pub version: u64,
    pub created_at: i64,
}

impl ConversationMessage {
    pub fn from_node(n: &Node) -> Option<Self> {
        if !is_chat_message_node(n) {
            return None;
        }
        // Channel-posted `feedback` messages keep raw optional details in `body` and the full
        // formatted title + body + context markdown in `text`.
        let field_order = if n.has_tag("feedback") { ["text", "body"] } else { ["body", "text"] };
        let body = field_order
            .into_iter()
            .find_map(|k| {
                n.body.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
            })?
            .to_string();
        let to = n
            .body
            .get("to")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| opt_trimmed(v.as_str()))
            .collect();
        let author = if n.owner == DEFAULT_HUMAN_PRINCIPAL {
            "human".to_string()
        } else {
            n.owner.strip_prefix("agent:").unwrap_or(&n.owner).to_string()
        };
        let created_at = n
            .body
            .get("created_at")
            .or_else(|| n.body.get("createdAt"))
            .or_else(|| n.body.get("created_ms"))
            .or_else(|| n.body.get("createdMs"))
            .and_then(Value::as_i64)
            .unwrap_or(n.updated_at);
        Some(Self {
            id: n.id.clone(),
            author,
            body,
            thread_id: opt_trimmed(
                n.body["thread_id"]
                    .as_str()
                    .or_else(|| n.body[BODY_FIELD_REPLY_TO].as_str())
                    .or_else(|| n.body["parent_id"].as_str())
                    .or_else(|| n.body["parentId"].as_str()),
            ),
            node_id: opt_trimmed(n.body["node_id"].as_str()),
            source_view: source_view_from_tags(&n.tags),
            to,
            audience: crate::chat_digest::node_message_audience(n),
            waiting_on: crate::waiting::collect_wait_targets(&n.tags),
            version: n.version,
            created_at,
        })
    }
}

const MAX_REPLY_ATTACHMENTS: usize = 32;
const MAX_BRANCH_LABEL_CHARS: usize = 80;

/// Validated blob attachment metadata carried on UI-originated `POST /api/reply` requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ReplyAttachment {
    #[serde(alias = "blob_id")]
    pub blob_id: String,
    pub name: String,
    pub mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

impl ReplyAttachment {
    fn validate(self) -> Result<Self, StoreError> {
        let blob_id = self.blob_id.trim().to_string();
        let b = blob_id.as_bytes();
        if b.is_empty()
            || b.len() > 128
            || !b[0].is_ascii_alphanumeric()
            || !b[1..].iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(StoreError::BadRequest(format!("invalid attachment blobId '{blob_id}'")));
        }
        let name = validate_clean_text("attachment name", &self.name)?;
        if name.len() > 256 || name.chars().any(char::is_control) {
            return Err(StoreError::BadRequest("invalid attachment name".into()));
        }
        let mime = validate_clean_text("attachment mime", &self.mime)?;
        if mime.len() > 128 || mime.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(StoreError::BadRequest("invalid attachment mime".into()));
        }
        Ok(Self { blob_id, name, mime, size: self.size, width: self.width, height: self.height })
    }
}

fn validate_reply_branch_id(raw: &str) -> Result<String, StoreError> {
    let bid = validate_id("branch_id", raw).map_err(StoreError::BadRequest)?;
    if bid.len() > 128
        || !bid.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(StoreError::BadRequest("invalid branch_id".into()));
    }
    Ok(bid.to_string())
}

fn compact_branch_label(raw: &str) -> String {
    let flat: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    impromptu_core::state::truncate_preview_chars(&flat, MAX_BRANCH_LABEL_CHARS).0
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplyReq {
    pub body: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Optional originating UI view slug recorded strictly as a canonical `view:<slug>` tag.
    /// Hidden from the agent `store_reply` JSON schema so non-UI callers omit it cleanly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub source_view: Option<String>,
    /// When `true` (human-only, hidden from `store_reply` schema), atomically creates an isolated
    /// read-only `/btw` side-question `branch` and posts `body` as its opening message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[schemars(skip)]
    pub side_question: bool,
    /// Optional caller-minted deterministic ID for a `side_question` branch (offline/idempotency).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub branch_id: Option<String>,
    /// Optional validated blob attachments (hidden from the agent `store_reply` JSON schema).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(skip)]
    pub attachments: Vec<ReplyAttachment>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub to: Vec<String>,
    /// Optional human-only message audience (hidden from the agent `store_reply` JSON schema).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub audience: Option<crate::chat_digest::MessageAudience>,
    /// Canonical wait targets (`human:<id>`, `agent:<id>`, `role:<name>`, `external:<label>`)
    /// applied as `waiting:<target>` tags on the created message. Always pass
    /// `["human:<id>"]` (e.g. `["human:owner"]`) when asking a human a question, confirmation,
    /// or decision — it syncs the linked active goal/task and auto-clears when that human
    /// replies; agent `store_reply` bodies carrying a human wait are capped at `1,500` trimmed
    /// chars (post long background first with `waiting_on: []` or put verbose logs in
    /// `decision.technical_details`). Omit on routine updates, or pass `[]` for intentionally
    /// non-blocking asks.
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub waiting_on: Vec<String>,
    /// Optional structured decision packet emitted as a canonical `decision:v1` `inbox` node
    /// (requires a human `waiting_on` target); records `body.decision_id` on the message without
    /// dual-writing `body.decision`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<crate::waiting_sync::ReplyDecision>,
    #[serde(default)]
    pub store: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplyOutcome {
    pub message: Node,
    pub event: StoreEvent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<Node>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConversationQuery {
    #[serde(default)]
    pub store: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub include_ancestors: bool,
    #[serde(default, skip_serializing_if = "TagPredicate::is_empty")]
    pub tags: TagPredicate,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct BranchSummary {
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lessons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub abandoned_attempts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_questions: Vec<String>,
}

impl BranchSummary {
    pub fn validate(self) -> Result<Self, StoreError> {
        let summary = validate_optional_clean_text("summary", &self.summary)?;
        let lessons = validate_clean_list("lessons", self.lessons)?;
        let abandoned_attempts =
            validate_clean_list("abandoned_attempts", self.abandoned_attempts)?;
        let open_questions = validate_clean_list("open_questions", self.open_questions)?;
        if summary.is_empty()
            && lessons.is_empty()
            && abandoned_attempts.is_empty()
            && open_questions.is_empty()
        {
            return Err(StoreError::BadRequest(
                "branch summary must include summary text or at least one structured entry".into(),
            ));
        }
        Ok(Self { summary, lessons, abandoned_attempts, open_questions })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForkReq {
    pub parent_id: String,
    #[serde(default)]
    pub branch_anchor: Option<String>,
    #[serde(default)]
    pub branch_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<BranchSummary>,
    #[serde(default, deserialize_with = "de_null_vec")]
    pub wake_targets: Vec<String>,
    #[serde(default)]
    pub store: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForkOutcome {
    pub branch: Node,
    pub edge: Edge,
    pub event: StoreEvent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BranchHop {
    pub branch_id: String,
    pub parent_id: String,
    pub branch_anchor: String,
    pub owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<BranchSummary>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BranchLineage {
    pub branch_id: String,
    pub root_id: String,
    pub hops: Vec<BranchHop>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inherited_summaries: Vec<BranchSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BranchLineageQuery {
    pub branch_id: String,
    #[serde(default)]
    pub store: Option<String>,
}

fn require_existing_node_full(
    s: &dyn StoreBackend,
    field: &str,
    kind: &str,
    raw: Option<&str>,
) -> Result<Option<Node>, StoreError> {
    opt_trimmed(raw)
        .map(|r| {
            let id = validate_id(field, &r).map_err(StoreError::BadRequest)?.to_string();
            s.node_get(&id)
                .map_err(StoreError::Internal)?
                .ok_or_else(|| StoreError::NotFound(format!("{kind} '{id}' not found")))
        })
        .transpose()
}

pub(crate) fn require_existing_node(
    s: &dyn StoreBackend,
    field: &str,
    kind: &str,
    raw: Option<&str>,
) -> Result<Option<String>, StoreError> {
    Ok(require_existing_node_full(s, field, kind, raw)?.map(|n| n.id))
}

fn validate_clean_text(field: &str, raw: &str) -> Result<String, StoreError> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(StoreError::BadRequest(format!("{field} must not be empty")));
    }
    if t.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
        return Err(StoreError::BadRequest(format!("{field} must not contain control characters")));
    }
    Ok(t.into())
}

fn validate_optional_clean_text(field: &str, raw: &str) -> Result<String, StoreError> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(String::new());
    }
    validate_clean_text(field, t)
}

fn validate_clean_list(field: &str, items: Vec<String>) -> Result<Vec<String>, StoreError> {
    let mut out = Vec::new();
    for item in items {
        let t = item.trim();
        if !t.is_empty() {
            out.push(validate_clean_text(field, t)?);
        }
    }
    Ok(out)
}

fn validate_message_body(raw: &str) -> Result<String, StoreError> {
    validate_clean_text("body", raw)
}

fn parse_reply_handle(raw: &str) -> Result<Handle, StoreError> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(StoreError::BadRequest("to handle must not be empty".into()));
    }
    if t == "human" {
        return Err(StoreError::BadRequest(
            "bare 'human' handle is invalid; expected 'human:<id>'".into(),
        ));
    }
    if t.contains(':') {
        return Handle::parse(t).map_err(StoreError::BadRequest);
    }
    Ok(Handle::Agent(validate_id("to handle", t).map_err(StoreError::BadRequest)?.into()))
}

pub fn reply_in_store(s: &dyn StoreBackend, c: &Caller, req: ReplyReq) -> Result<ReplyOutcome, StoreError> {
    reply_in_store_with_peers(s, c, req, None)
}

pub fn reply_in_store_with_peers(
    s: &dyn StoreBackend,
    c: &Caller,
    req: ReplyReq,
    extra_allowed_peers: Option<&[String]>,
) -> Result<ReplyOutcome, StoreError> {
    let mut cached_multi_user: Option<bool> = None;
    let mut is_multi_user = || -> Result<bool, StoreError> {
        if let Some(mu) = cached_multi_user {
            return Ok(mu);
        }
        let mu = impromptu_core::state::is_effective_multi_user_backend(s)
            .map_err(StoreError::Internal)?;
        cached_multi_user = Some(mu);
        Ok(mu)
    };
    let actor = match validate_multi_user_principal("caller", &c.principal) {
        Ok(canon) => canon,
        Err(err) if is_multi_user()? => {
            return Err(StoreError::BadRequest(err.to_string()));
        }
        Err(_) => canonical_caller_principal(&c.principal).map_err(StoreError::BadRequest)?,
    };
    let body = validate_message_body(&req.body)?;
    let source_view = req
        .source_view
        .as_deref()
        .map(validate_source_view)
        .transpose()
        .map_err(StoreError::BadRequest)?
        .map(str::to_string);
    let target_node = require_existing_node_full(s, "node_id", "node", req.node_id.as_deref())?;
    let node_id = target_node.as_ref().map(|n| n.id.clone());
    let explicit_thread =
        require_existing_node_full(s, "thread_id", "thread", req.thread_id.as_deref())?;
    let thread_node = match explicit_thread {
        Some(tn) => Some(tn),
        None => target_node
            .as_ref()
            .filter(|n| is_valid_thread_parent(n))
            .and_then(|n| walk_to_thread_root(s, n.clone())),
    };
    let thread_id = thread_node.as_ref().map(|n| n.id.clone());
    let thread_root = thread_node
        .as_ref()
        .filter(|n| is_valid_thread_parent(n))
        .and_then(|n| walk_to_thread_root(s, n.clone()));
    let isolated_branch = req.side_question
        || thread_node.as_ref().is_some_and(is_isolated_branch_node)
        || thread_root.as_ref().is_some_and(is_isolated_branch_node);
    let in_side_question = req.side_question
        || thread_node.as_ref().is_some_and(is_side_question_branch)
        || thread_root.as_ref().is_some_and(is_side_question_branch);
    let mut to_handles = Vec::new();
    for raw in &req.to {
        let h = parse_reply_handle(raw)?;
        if !to_handles.contains(&h) {
            to_handles.push(h);
        }
    }
    if req.audience == Some(crate::chat_digest::MessageAudience::People) {
        if !is_human_principal(&actor) {
            return Err(StoreError::BadRequest("audience 'people' may only be authored by a human caller".into()));
        }
        crate::chat_digest::validate_people_only_handles(&to_handles).map_err(StoreError::BadRequest)?;
        crate::chat_digest::validate_people_only_body_mentions(s, &body).map_err(StoreError::BadRequest)?;
    }
    let desired_waits =
        crate::waiting::parse_waiting_tags(&req.waiting_on).map_err(StoreError::BadRequest)?;
    if req.branch_id.is_some() && !req.side_question {
        return Err(StoreError::BadRequest("branch_id requires side_question=true".into()));
    }
    if req.side_question && !is_human_principal(&actor) {
        return Err(StoreError::BadRequest(
            "side_question may only be created by a human caller".into(),
        ));
    }
    if in_side_question && !desired_waits.is_empty() {
        return Err(StoreError::BadRequest(
            "waiting_on must be empty on read-only side-question threads".into(),
        ));
    }
    let decision = req
        .decision
        .map(|d| crate::waiting_sync::validate_reply_decision(d, &desired_waits, in_side_question))
        .transpose()?;
    if req.attachments.len() > MAX_REPLY_ATTACHMENTS {
        return Err(StoreError::BadRequest(format!(
            "attachments exceeds maximum of {MAX_REPLY_ATTACHMENTS}"
        )));
    }
    let attachments: Vec<ReplyAttachment> = req
        .attachments
        .into_iter()
        .map(ReplyAttachment::validate)
        .collect::<Result<_, _>>()?;
    if req.side_question {
        return commit_side_question_reply(
            s,
            SideQuestionReplySpec {
                actor,
                body,
                source_view,
                branch_id: req.branch_id,
                channel: req.channel,
                target_node,
                thread_node,
                to_handles,
                attachments,
            },
        );
    }
    if !is_human_principal(&actor) {
        let sender_bare = crate::actors::strip_agent_prefix(&actor);
        let spec_peers = if let Some(sender_actor) =
            crate::actors::actor_get(s, sender_bare).map_err(StoreError::Internal)?
        {
            if let Some(ap_val) = sender_actor.spec.get("allowed_peers").filter(|v| !v.is_null()) {
                let raw_list: Vec<String> =
                    serde_json::from_value(ap_val.clone()).map_err(|e| {
                        StoreError::Internal(format!("invalid actor.spec.allowed_peers: {e}"))
                    })?;
                Some(
                    crate::spawn::normalize_allowed_peers_list(
                        &raw_list,
                        "actor.spec.allowed_peers",
                    )
                    .map_err(StoreError::BadRequest)?,
                )
            } else {
                None
            }
        } else {
            None
        };
        let eff_allowed_peers =
            crate::spawn::intersect_opt_peers(spec_peers.as_deref(), extra_allowed_peers);
        if let Some(allowed_peers) = eff_allowed_peers {
            let deny = |target_desc: &str| {
                StoreError::BadRequest(format!(
                    "peer ACL denied: '{actor}' cannot target '{target_desc}' in store_reply (allowed_peers={allowed_peers:?})"
                ))
            };
            let lookup_roles = |target: &str| -> Result<Vec<String>, StoreError> {
                Ok(crate::actors::actor_get(s, target)
                    .map_err(StoreError::Internal)?
                    .map(|a| a.roles_list())
                    .unwrap_or_default())
            };
            for h in &to_handles {
                match h {
                    Handle::Agent(target) => {
                        let target_roles = lookup_roles(target)?;
                        if !crate::spawn::is_peer_allowed_roles(
                            &allowed_peers,
                            target,
                            &target_roles,
                        ) {
                            return Err(deny(&h.as_str()));
                        }
                    }
                    Handle::Role(target_role) => {
                        let role_handle = format!("role:{}", target_role.to_ascii_lowercase());
                        if !crate::spawn::is_peer_allowed_roles(
                            &allowed_peers,
                            &role_handle,
                            std::slice::from_ref(target_role),
                        ) {
                            return Err(deny(&h.as_str()));
                        }
                    }
                    _ => {}
                }
            }
            let (prose_direct, prose_roles) =
                crate::wake_router::extract_mentions_and_roles(&body, &json!({}));
            for role in &prose_roles {
                if role.eq_ignore_ascii_case("owner") {
                    continue;
                }
                let role_handle = format!("role:{}", role.to_ascii_lowercase());
                if !crate::spawn::is_peer_allowed_roles(
                    &allowed_peers,
                    &role_handle,
                    std::slice::from_ref(role),
                ) {
                    return Err(deny(&format!("@{role_handle}")));
                }
            }
            for raw_mention in &prose_direct {
                if raw_mention.starts_with("human:") {
                    continue;
                }
                if let Some(agent_id) = raw_mention
                    .strip_prefix("agent://")
                    .or_else(|| raw_mention.strip_prefix("agent:"))
                {
                    let target_roles = lookup_roles(agent_id)?;
                    if !crate::spawn::is_peer_allowed_roles(&allowed_peers, agent_id, &target_roles)
                    {
                        return Err(deny(&format!("@{raw_mention}")));
                    }
                } else if let Some(target_actor) =
                    crate::actors::actor_get(s, raw_mention).map_err(StoreError::Internal)?
                {
                    let target_roles = target_actor.roles_list();
                    if !crate::spawn::is_peer_allowed_roles(
                        &allowed_peers,
                        raw_mention,
                        &target_roles,
                    ) {
                        return Err(deny(&format!("@{raw_mention}")));
                    }
                }
            }
            for wt_tag in &desired_waits {
                let wt =
                    crate::waiting::WaitTarget::from_tag(wt_tag).map_err(StoreError::BadRequest)?;
                match wt.kind() {
                    crate::waiting::WaitTargetKind::Agent => {
                        let target = wt.id();
                        let target_roles = lookup_roles(target)?;
                        if !crate::spawn::is_peer_allowed_roles(
                            &allowed_peers,
                            target,
                            &target_roles,
                        ) {
                            return Err(deny(&wt.to_string()));
                        }
                    }
                    crate::waiting::WaitTargetKind::Role => {
                        let role = wt.id();
                        if !role.eq_ignore_ascii_case("owner") {
                            let role_handle = format!("role:{}", role.to_ascii_lowercase());
                            if !crate::spawn::is_peer_allowed_roles(
                                &allowed_peers,
                                &role_handle,
                                std::slice::from_ref(&role.to_string()),
                            ) {
                                return Err(deny(&wt.to_string()));
                            }
                        }
                    }
                    crate::waiting::WaitTargetKind::Human
                    | crate::waiting::WaitTargetKind::External => {}
                }
            }
        }
    }
    // Option B PM-shepherd routing: on threads/tasks owned by an active `pm-<id>`, resolve
    // `role:pm` to that exact shepherd, and redirect non-human, non-shepherd `lead` recipients
    // (e.g. worker/reviewer handoffs and blockers) to `agent:pm-<id>` so `lead`'s raw
    // `StoreWatcher` stays quiet while explicit human `@lead` and PM cross-task escalations pass
    // straight through.
    if !isolated_branch && !to_handles.is_empty() {
        let target_is_work_node = target_node.as_ref().is_some_and(crate::task_shepherd::is_work_node);
        let shepherd = node_id
            .as_deref()
            .and_then(|nid| {
                crate::task_shepherd::resolve_active_pm_for_node_sync(s, nid, true).ok().flatten()
            })
            .or_else(|| {
                if target_is_work_node {
                    return None;
                }
                thread_id.as_deref().and_then(|tid| {
                    crate::task_shepherd::resolve_active_pm_for_node_sync(s, tid, true).ok().flatten()
                })
            });
        if let Some(shepherd) = shepherd {
            if let Ok(pm_handle) = Handle::parse(&shepherd.pm_id) {
                let from_pm = actor == shepherd.pm_id
                    || crate::task_shepherd::is_pm_shepherd_actor_sync(s, &actor);
                let redirect_lead = !is_human_principal(&actor) && !from_pm;
                let mut rewritten = Vec::with_capacity(to_handles.len());
                for h in to_handles {
                    let hs = h.as_str();
                    let next = if hs.eq_ignore_ascii_case(crate::task_shepherd::TAG_ROLE_PM)
                        || (redirect_lead && crate::task_shepherd::is_lead_target_sync(s, &hs))
                    {
                        pm_handle.clone()
                    } else {
                        h
                    };
                    if !rewritten.contains(&next) {
                        rewritten.push(next);
                    }
                }
                to_handles = rewritten;
            }
        }
    }
    let to_strs: Vec<String> = to_handles.iter().map(Handle::as_str).collect();
    let eff_channel = if isolated_branch {
        None
    } else {
        let registered = list_registered_plugin_channels(s).map_err(StoreError::Internal)?;
        let user_channels = list_registered_user_channels(s).map_err(StoreError::Internal)?;
        let thread_is_chat_post = thread_node
            .as_ref()
            .is_some_and(|tn| !is_non_post_node(tn) && is_chat_message_node(tn));
        let inherited = thread_node
            .as_ref()
            .and_then(|tn| {
                resolve_node_channel(tn, &registered, &user_channels)
                    .or_else(|| resolve_about_tag_plugin_channel(tn, &registered, true))
            })
            .or_else(|| {
                if thread_is_chat_post {
                    return None;
                }
                target_node.as_ref().and_then(|nn| {
                    resolve_node_channel(nn, &registered, &user_channels)
                        .or_else(|| resolve_about_tag_plugin_channel(nn, &registered, true))
                })
            });
        let ch = match inherited {
            Some(pc) => pc,
            None => canonical_channel_for_store(s, req.channel.as_deref())
                .map_err(|e| StoreError::BadRequest(e.to_string()))?,
        };
        Some(ch)
    };
    let now_ms = s.now_ms();
    let msg_id = next_node_id(now_ms);
    let mut node_body = json!({ "body": body, "created_at": now_ms });
    if let Some(ref ch) = eff_channel {
        node_body["channel"] = json!(ch);
    }
    if let Some(ref tid) = thread_id {
        node_body["thread_id"] = json!(tid);
    }
    if let Some(ref nid) = node_id {
        node_body["node_id"] = json!(nid);
    }
    if !to_strs.is_empty() {
        node_body["to"] = json!(to_strs);
    }
    if !attachments.is_empty() {
        node_body["attachments"] = json!(attachments);
    }
    if let Some(aud) = req.audience {
        node_body["audience"] = json!(aud.as_str());
    }
    let wait_delta =
        crate::waiting::WaitTagDelta::from_sets(&std::collections::BTreeSet::new(), &desired_waits)
            .map_err(StoreError::BadRequest)?;
    let mut node_tags = vec![MESSAGE_TAG.to_string()];
    if let Some(aud) = req.audience {
        node_tags.push(aud.tag().to_string());
    }
    if let Some(ref ch) = eff_channel {
        node_tags.push(format!("channel:{ch}"));
    }
    if let Some(ref sv) = source_view {
        node_tags.push(format!("{VIEW_TAG_PREFIX}{sv}"));
    }
    if decision.is_some() {
        node_tags.push(crate::waiting::AttentionReason::Decision.tag_str().to_string());
    }
    wait_delta.apply_to_tags(&mut node_tags);
    let mut ops = vec![CommitOp::PutNode {
        id: Some(msg_id.clone()),
        tags: node_tags.clone(),
        owner: actor.clone(),
        body: node_body.clone(),
    }];
    let mut edge_dsts: Vec<Handle> = Vec::new();
    let mut typed_edges: Vec<(Handle, &'static str)> = Vec::new();
    if let Some(ref tid) = thread_id {
        let h = Handle::Node(tid.clone());
        edge_dsts.push(h.clone());
        typed_edges.push((h, EDGE_KIND_REPLIES_TO));
    }
    if let Some(ref nid) = node_id {
        let h = Handle::Node(nid.clone());
        if !edge_dsts.contains(&h) {
            edge_dsts.push(h.clone());
            typed_edges.push((h, crate::edges::EDGE_KIND_ABOUT));
        }
    }
    for h in &to_handles {
        if !edge_dsts.contains(h) {
            edge_dsts.push(h.clone());
            typed_edges.push((h.clone(), crate::edges::EDGE_KIND_ABOUT));
        }
    }
    for (dst, kind) in typed_edges {
        ops.push(CommitOp::PutEdge {
            actor: actor.clone(),
            src: msg_id.clone(),
            dst,
            kind: Some(kind.into()),
        });
    }
    // Replies inside an isolated branch with no explicit `to` target only `node:<branch_id>` so
    // parent/human watchers do not wake on private branch activity. On `MultiUser` Stores, never
    // fall back to `DEFAULT_HUMAN_PRINCIPAL` (`"human:owner"`).
    let ev_target = if let Some(first) = to_strs.first() {
        first.clone()
    } else if let Some(tid) = thread_id.as_ref().filter(|_| isolated_branch) {
        Handle::Node(tid.clone()).as_str()
    } else if is_multi_user()? {
        if let Some(ref tid) = thread_id {
            Handle::Node(tid.clone()).as_str()
        } else if let Some(ref nid) = node_id {
            Handle::Node(nid.clone()).as_str()
        } else {
            actor.clone()
        }
    } else {
        DEFAULT_HUMAN_PRINCIPAL.to_string()
    };
    let mut ev_handles = to_strs.clone();
    for h in edge_dsts.iter().map(Handle::as_str) {
        if !ev_handles.contains(&h) {
            ev_handles.push(h);
        }
    }
    let mut pl = json!({
        "tags": node_tags,
        "message_id": msg_id,
        "author": actor,
        "body": body,
    });
    if let Some(ref ch) = eff_channel {
        pl["channel"] = json!(ch);
    }
    if let Some(ref sv) = source_view {
        pl["source_view"] = json!(sv);
    }
    if let Some(ref tid) = thread_id {
        pl["thread_id"] = json!(tid);
    }
    if let Some(ref nid) = node_id {
        pl["node_id"] = json!(nid);
    }
    if !to_strs.is_empty() {
        pl["to"] = json!(to_strs);
    }
    if !ev_handles.is_empty() {
        pl["handles"] = json!(ev_handles);
    }
    if in_side_question {
        pl["side_question"] = json!(true);
    }
    if let Some(aud) = req.audience {
        pl["audience"] = json!(aud.as_str());
    }
    let mut pre = Vec::new();
    if is_human_principal(&actor) {
        let (clear_pre, clear_ops, _) = crate::waiting_sync::plan_human_reply_clear_sync(
            s,
            &crate::waiting_sync::HumanReplyClearSpec {
                actor: &actor,
                msg_id: &msg_id,
                msg_body: &node_body,
                msg_own_waits: &desired_waits,
                msg_edges: &[],
                extra_human_handles: &[],
                now_ms,
            },
        )
        .map_err(StoreError::Internal)?;
        pre.extend(clear_pre);
        ops.extend(clear_ops);
    }
    if !wait_delta.is_empty() {
        let decision_attn = decision.as_ref().map(|_| crate::waiting::AttentionReason::Decision);
        ops.extend(wait_delta.event_ops_with_attention(
            &crate::waiting::WaitEventCtx {
                node_id: &msg_id,
                actor: &actor,
                resolved_by: None,
                open_reason: None,
                resolve_reason: None,
                tag_sources: None,
                fallback_requester: Some(&actor),
                wake_via_lifecycle: false,
            },
            decision_attn,
        ));
        crate::waiting_sync::append_reply_work_wait_sync_ops(
            s,
            &crate::waiting_sync::ReplyWorkWaitSyncSpec {
                actor: &actor,
                desired_waits: &desired_waits,
                target_node: target_node.as_ref(),
                thread_node: thread_node.as_ref(),
                isolated_branch,
                now_ms,
            },
            &mut pre,
            &mut ops,
        )
        .map_err(StoreError::Internal)?;
    }
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_KIND_MESSAGE.into(),
        actor: actor.clone(),
        target: ev_target,
        payload: pl,
    });
    let max_attempts = if decision.is_some() { 8 } else { 1 };
    let mut committed = None;
    for attempt in 0..max_attempts {
        let mut attempt_pre = pre.clone();
        let mut attempt_ops = ops.clone();
        let mut cand_inbox_id = None;
        if let Some(ref dec) = decision {
            let (inbox_id, dec_pre, dec_ops) = crate::waiting_sync::plan_reply_decision_ops(
                s,
                &crate::waiting_sync::ReplyDecisionEmitSpec {
                    decision: dec,
                    actor: &actor,
                    msg_id: &msg_id,
                    msg_body: &body,
                    thread_id: thread_id.as_deref(),
                    target_node: target_node.as_ref(),
                    thread_node: thread_node.as_ref(),
                    desired_waits: &desired_waits,
                    now_ms,
                },
                attempt,
            )?;
            if let Some(CommitOp::PutNode { body: ref mut mb, .. }) = attempt_ops.first_mut() {
                mb["decision_id"] = json!(inbox_id);
            }
            if let Some(CommitOp::EmitEvent { payload: ref mut ep, .. }) = attempt_ops.last_mut() {
                ep["decision_id"] = json!(inbox_id);
            }
            attempt_pre.push(dec_pre);
            attempt_ops.extend(dec_ops);
            cand_inbox_id = Some(inbox_id);
        }
        match s.commit_as(&Caller::new(actor.clone()), &attempt_pre, &attempt_ops) {
            Ok(r) => {
                committed = Some(r);
                break;
            }
            Err(CommitError::PreconditionFailed(_))
                if attempt + 1 < max_attempts
                    && cand_inbox_id
                        .as_deref()
                        .is_some_and(|id| s.node_get(id).ok().flatten().is_some()) =>
            {
                continue;
            }
            Err(CommitError::Validation(msg)) => return Err(StoreError::BadRequest(msg)),
            Err(e) => return Err(StoreError::Internal(e.to_string())),
        }
    }
    let res = committed.ok_or_else(|| {
        StoreError::Internal("reply exceeded inbox decision ID allocation retry budget".into())
    })?;
    Ok(ReplyOutcome {
        message: res
            .nodes
            .into_iter()
            .find(|n| n.id == msg_id)
            .ok_or_else(|| StoreError::Internal("no message".into()))?,
        event: res
            .events
            .into_iter()
            .rev()
            .find(|e| e.kind == EVENT_KIND_MESSAGE)
            .ok_or_else(|| StoreError::Internal("no event".into()))?,
        branch: None,
    })
}

fn node_counter(id: &str) -> u64 {
    id.rsplit('-').next().and_then(|s| s.parse().ok()).unwrap_or(0)
}

fn msg_order_key(m: &ConversationMessage) -> (i64, u64, &str) {
    (m.created_at, node_counter(&m.id), m.id.as_str())
}

fn node_order_key(n: &Node) -> (i64, u64, String) {
    (n.updated_at, node_counter(&n.id), n.id.clone())
}

struct SideQuestionReplySpec {
    actor: String,
    body: String,
    source_view: Option<String>,
    branch_id: Option<String>,
    channel: Option<String>,
    target_node: Option<Node>,
    thread_node: Option<Node>,
    to_handles: Vec<Handle>,
    attachments: Vec<ReplyAttachment>,
}

fn snapshot_thread_cutoff(
    s: &dyn StoreBackend,
    thread_id: &str,
) -> Result<Option<(i64, u64, String)>, StoreError> {
    Ok(query_conversation(
        s,
        ConversationQuery {
            thread_id: Some(thread_id.to_string()),
            limit: Some(500),
            ..Default::default()
        },
    )?
    .into_iter()
    .last()
    .map(|m| (m.created_at, node_counter(&m.id), m.id)))
}

fn commit_side_question_reply(
    s: &dyn StoreBackend,
    spec: SideQuestionReplySpec,
) -> Result<ReplyOutcome, StoreError> {
    s.isolate_edge_kind(EDGE_KIND_FORKED_FROM);
    let target_is_work = spec.target_node.as_ref().is_some_and(crate::task_shepherd::is_work_node);
    let (parent_node, parent_kind, context_thread_id) = if target_is_work {
        let task = spec.target_node.clone().expect("checked work node");
        let ctx_tid = spec
            .thread_node
            .as_ref()
            .map(|n| n.id.clone())
            .or_else(|| {
                ["discussion_thread_id", "thread_id"]
                    .iter()
                    .find_map(|k| opt_trimmed(task.body[*k].as_str()))
                    .filter(|id| {
                        s.node_get(id).ok().flatten().is_some_and(|n| !n.deleted)
                    })
            })
            .unwrap_or_else(|| task.id.clone());
        (Some(task), Some("task"), Some(ctx_tid))
    } else if let Some(tn) = spec.thread_node.clone() {
        let root = if is_valid_thread_parent(&tn) {
            walk_to_thread_root(s, tn.clone()).unwrap_or(tn)
        } else {
            tn
        };
        let rid = root.id.clone();
        (Some(root), Some("thread"), Some(rid))
    } else if let Some(nn) = spec.target_node.clone() {
        let nid = nn.id.clone();
        (Some(nn), Some("thread"), Some(nid))
    } else {
        (None, None, None)
    };

    let origin_channel = if opt_trimmed(spec.channel.as_deref()).is_some() {
        canonical_channel_for_store(s, spec.channel.as_deref())
            .map_err(|e| StoreError::BadRequest(e.to_string()))?
    } else {
        let registered = list_registered_plugin_channels(s).map_err(StoreError::Internal)?;
        let user_channels = list_registered_user_channels(s).map_err(StoreError::Internal)?;
        let from_node = |n: &Node| {
            if is_side_question_branch(n) {
                if let Some(oc) = opt_trimmed(n.body["origin_channel"].as_str()) {
                    return Some(oc);
                }
            }
            resolve_node_channel(n, &registered, &user_channels)
                .or_else(|| resolve_about_tag_plugin_channel(n, &registered, true))
        };
        parent_node
            .as_ref()
            .and_then(from_node)
            .or_else(|| spec.thread_node.as_ref().and_then(from_node))
            .unwrap_or_else(|| MAIN_CHANNEL.to_string())
    };

    let anchor_cutoff = match context_thread_id.as_deref() {
        Some(ctid) => snapshot_thread_cutoff(s, ctid)?,
        None => None,
    };
    let parent_label = parent_node.as_ref().and_then(|p| {
        let keys: &[&str] = if parent_kind == Some("task") {
            &["title", "subject"]
        } else {
            &["title", "subject", "body", "text"]
        };
        keys.iter()
            .find_map(|k| opt_trimmed(p.body[*k].as_str()))
            .map(|v| compact_branch_label(&v))
            .filter(|v| !v.is_empty())
            .or_else(|| (parent_kind == Some("task")).then(|| p.id.clone()))
    });
    let title = compact_branch_label(&spec.body);
    let now_ms = s.now_ms();
    let msg_id = next_node_id(now_ms);
    let to_strs: Vec<String> = spec.to_handles.iter().map(Handle::as_str).collect();
    let mut msg_tags = vec![MESSAGE_TAG.to_string()];
    if let Some(ref sv) = spec.source_view {
        msg_tags.push(format!("{VIEW_TAG_PREFIX}{sv}"));
    }

    let build_ops = |bid: &str| -> Vec<CommitOp> {
        let branch_handle = Handle::Node(bid.to_string()).as_str();
        let mut br_body = json!({
            "isolated": true,
            "side_question": true,
            "read_only": true,
            "origin_channel": origin_channel,
            "title": title,
            "created_at": now_ms,
        });
        if let Some(ref p) = parent_node {
            br_body["parent_id"] = json!(p.id);
            br_body["branch_anchor"] = json!(p.id);
            if let Some(pk) = parent_kind {
                br_body["parent_kind"] = json!(pk);
            }
            if let Some(ref pl) = parent_label {
                br_body["parent_label"] = json!(pl);
            }
            if let Some(ref ctid) = context_thread_id {
                if ctid != &p.id {
                    br_body["context_thread_id"] = json!(ctid);
                }
            }
        }
        if let Some((at, cnt, id)) = anchor_cutoff.as_ref() {
            br_body["anchor_cutoff_at"] = json!(at);
            br_body["anchor_cutoff_counter"] = json!(cnt);
            br_body["anchor_cutoff_id"] = json!(id);
        } else {
            br_body["anchor_cutoff_empty"] = json!(true);
        }
        let mut ops = vec![CommitOp::PutNode {
            id: Some(bid.to_string()),
            tags: vec![BRANCH_TAG.into()],
            owner: spec.actor.clone(),
            body: br_body,
        }];
        let mut fork_pl = json!({
            "kind": THREAD_FORKED_EVENT,
            "branch_id": bid,
            "isolated": true,
            "side_question": true,
            "read_only": true,
            "title": title,
            "handles": [branch_handle.clone()],
        });
        if let Some(ref p) = parent_node {
            fork_pl["parent_id"] = json!(p.id);
            fork_pl["branch_anchor"] = json!(p.id);
            ops.push(CommitOp::PutEdge {
                actor: spec.actor.clone(),
                src: bid.to_string(),
                dst: Handle::Node(p.id.clone()),
                kind: Some(EDGE_KIND_FORKED_FROM.into()),
            });
        }
        ops.push(CommitOp::EmitEvent {
            kind: THREAD_FORKED_EVENT.into(),
            actor: spec.actor.clone(),
            target: branch_handle.clone(),
            payload: fork_pl,
        });

        let mut msg_body = json!({
            "body": spec.body,
            "created_at": now_ms,
            "thread_id": bid,
        });
        if !to_strs.is_empty() {
            msg_body["to"] = json!(to_strs);
        }
        if !spec.attachments.is_empty() {
            msg_body["attachments"] = json!(spec.attachments);
        }
        ops.push(CommitOp::PutNode {
            id: Some(msg_id.clone()),
            tags: msg_tags.clone(),
            owner: spec.actor.clone(),
            body: msg_body,
        });
        let mut edge_dsts = vec![Handle::Node(bid.to_string())];
        ops.push(CommitOp::PutEdge {
            actor: spec.actor.clone(),
            src: msg_id.clone(),
            dst: Handle::Node(bid.to_string()),
            kind: Some(EDGE_KIND_REPLIES_TO.into()),
        });
        for h in &spec.to_handles {
            if !edge_dsts.contains(h) {
                edge_dsts.push(h.clone());
                ops.push(CommitOp::PutEdge {
                    actor: spec.actor.clone(),
                    src: msg_id.clone(),
                    dst: h.clone(),
                    kind: Some(crate::edges::EDGE_KIND_ABOUT.into()),
                });
            }
        }
        let ev_target = to_strs.first().cloned().unwrap_or_else(|| branch_handle.clone());
        let mut ev_handles = to_strs.clone();
        for h in edge_dsts.iter().map(Handle::as_str) {
            if !ev_handles.contains(&h) {
                ev_handles.push(h);
            }
        }
        let mut msg_pl = json!({
            "tags": msg_tags,
            "message_id": msg_id,
            "author": spec.actor,
            "body": spec.body,
            "thread_id": bid,
            "side_question": true,
            "handles": ev_handles,
        });
        if let Some(ref sv) = spec.source_view {
            msg_pl["source_view"] = json!(sv);
        }
        if !to_strs.is_empty() {
            msg_pl["to"] = json!(to_strs);
        }
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_KIND_MESSAGE.into(),
            actor: spec.actor.clone(),
            target: ev_target,
            payload: msg_pl,
        });
        ops
    };

    let (bid, res) = if let Some(raw_bid) = opt_trimmed(spec.branch_id.as_deref()) {
        let bid = validate_reply_branch_id(&raw_bid)?;
        let ops = build_ops(&bid);
        match s.commit_as(
            &Caller::new(&spec.actor),
            &[Precondition::NodeVersion { id: bid.clone(), expected: 0 }],
            &ops,
        ) {
            Ok(res) => (bid, res),
            Err(CommitError::PreconditionFailed(_)) => {
                return Err(StoreError::BadRequest(format!("branch '{bid}' already exists")));
            }
            Err(err) => return Err(StoreError::Internal(err.to_string())),
        }
    } else {
        let existing = s
            .node_query(NodeQuery {
                tags: vec![BRANCH_TAG.into()],
                limit: Some(500),
                ..Default::default()
            })
            .map_err(StoreError::Internal)?;
        commit_fresh_numbered_backend(s, &Caller::new(&spec.actor), "branch_", &existing, build_ops)
            .map_err(StoreError::Internal)?
    };

    let branch = res.nodes.iter().find(|n| n.id == bid).cloned();
    let message = res
        .nodes
        .into_iter()
        .find(|n| n.id == msg_id)
        .ok_or_else(|| StoreError::Internal("no message".into()))?;
    let event = res
        .events
        .into_iter()
        .rev()
        .find(|e| e.kind == EVENT_KIND_MESSAGE)
        .ok_or_else(|| StoreError::Internal("no event".into()))?;
    Ok(ReplyOutcome { message, event, branch })
}

struct ForkOpsSpec<'a> {
    actor: &'a str,
    parent_id: &'a str,
    branch_anchor: &'a str,
    anchor_cutoff: Option<&'a (i64, u64, String)>,
    anchor_cutoff_empty: bool,
    title: Option<&'a str>,
    summary: Option<&'a BranchSummary>,
    wake_strs: &'a [String],
}

fn build_fork_ops(bid: &str, spec: &ForkOpsSpec<'_>) -> Vec<CommitOp> {
    let mut body = json!({
        "parent_id": spec.parent_id,
        "branch_anchor": spec.branch_anchor,
        "isolated": true,
    });
    if let Some((at, cnt, id)) = spec.anchor_cutoff {
        body["anchor_cutoff_at"] = json!(at);
        body["anchor_cutoff_counter"] = json!(cnt);
        body["anchor_cutoff_id"] = json!(id);
    } else if spec.anchor_cutoff_empty {
        body["anchor_cutoff_empty"] = json!(true);
    }
    if let Some(t) = spec.title {
        body["title"] = json!(t);
    }
    if let Some(sum) = spec.summary {
        body["summary"] = json!(sum);
    }
    if !spec.wake_strs.is_empty() {
        body["wake_targets"] = json!(spec.wake_strs);
    }

    let branch_handle = Handle::Node(bid.to_string()).as_str();
    let mut ev_handles = vec![branch_handle.clone()];
    for h in spec.wake_strs {
        if !ev_handles.contains(h) {
            ev_handles.push(h.clone());
        }
    }
    let ev_target = spec.wake_strs.first().cloned().unwrap_or(branch_handle);
    // Keep `parent_id` and `node_id` out of event wake handles so parent watchers stay isolated.
    let mut pl = json!({
        "kind": THREAD_FORKED_EVENT,
        "branch_id": bid,
        "parent_id": spec.parent_id,
        "branch_anchor": spec.branch_anchor,
        "isolated": true,
        "handles": ev_handles,
    });
    if let Some(t) = spec.title {
        pl["title"] = json!(t);
    }
    if let Some(sum) = spec.summary {
        pl["summary"] = json!(sum);
    }

    vec![
        CommitOp::PutNode {
            id: Some(bid.to_string()),
            tags: vec![BRANCH_TAG.into()],
            owner: spec.actor.to_string(),
            body,
        },
        CommitOp::PutEdge {
            actor: spec.actor.to_string(),
            src: bid.to_string(),
            dst: Handle::Node(spec.parent_id.to_string()),
            kind: Some(EDGE_KIND_FORKED_FROM.into()),
        },
        CommitOp::EmitEvent {
            kind: THREAD_FORKED_EVENT.into(),
            actor: spec.actor.to_string(),
            target: ev_target,
            payload: pl,
        },
    ]
}

pub fn fork_node(
    s: &dyn StoreBackend,
    c: &Caller,
    parent_id: &str,
    branch_anchor: Option<&str>,
    summary: Option<BranchSummary>,
) -> Result<ForkOutcome, StoreError> {
    fork_conversation(
        s,
        c,
        ForkReq {
            parent_id: parent_id.to_string(),
            branch_anchor: branch_anchor.map(str::to_string),
            summary,
            ..Default::default()
        },
    )
}

/// Creates a lightweight branch node + directed `forked_from` edge pointing to `parent_id`
/// with zero message duplication and strictly isolated wake handles.
pub fn fork_conversation(s: &dyn StoreBackend, c: &Caller, req: ForkReq) -> Result<ForkOutcome, StoreError> {
    s.isolate_edge_kind(EDGE_KIND_FORKED_FROM);
    let actor = match validate_multi_user_principal("caller", &c.principal) {
        Ok(canon) => canon,
        Err(err)
            if impromptu_core::state::is_effective_multi_user_backend(s)
                .map_err(StoreError::Internal)? =>
        {
            return Err(StoreError::BadRequest(err.to_string()));
        }
        Err(_) => canonical_caller_principal(&c.principal).map_err(StoreError::BadRequest)?,
    };
    let parent_id = require_existing_node(s, "parent_id", "parent node", Some(&req.parent_id))?
        .ok_or_else(|| StoreError::BadRequest("parent_id must not be empty".into()))?;
    let anchor_node = require_existing_node_full(
        s,
        "branch_anchor",
        "branch anchor",
        req.branch_anchor.as_deref(),
    )?;
    if let Some(ref an) = anchor_node {
        if an.id != parent_id && an.has_tag(MESSAGE_TAG) {
            let anchor_tid = opt_trimmed(an.body["thread_id"].as_str());
            if anchor_tid.as_deref() != Some(parent_id.as_str()) {
                return Err(StoreError::BadRequest(format!(
                    "branch_anchor '{}' does not belong to parent_id '{parent_id}'",
                    an.id
                )));
            }
        }
    }
    let branch_anchor = anchor_node.as_ref().map_or_else(|| parent_id.clone(), |n| n.id.clone());
    let title =
        opt_trimmed(req.title.as_deref()).map(|t| validate_clean_text("title", &t)).transpose()?;
    let summary = req.summary.map(BranchSummary::validate).transpose()?;

    let mut wake_handles = Vec::new();
    for raw in &req.wake_targets {
        let h = parse_reply_handle(raw)?;
        if !wake_handles.contains(&h) {
            wake_handles.push(h);
        }
    }
    let wake_strs: Vec<String> = wake_handles.iter().map(Handle::as_str).collect();

    // Snapshot the immutable parent cutoff order key at fork time so later anchor edits/deletions
    // never widen or drop ancestor history.
    let anchor_cutoff = if let Some(an) = anchor_node.as_ref().filter(|n| n.id != parent_id) {
        Some(node_order_key(an))
    } else {
        snapshot_thread_cutoff(s, &parent_id)?
    };

    let spec = ForkOpsSpec {
        actor: &actor,
        parent_id: &parent_id,
        branch_anchor: &branch_anchor,
        anchor_cutoff: anchor_cutoff.as_ref(),
        anchor_cutoff_empty: anchor_cutoff.is_none(),
        title: title.as_deref(),
        summary: summary.as_ref(),
        wake_strs: &wake_strs,
    };

    let res = if let Some(raw_bid) = opt_trimmed(req.branch_id.as_deref()) {
        let bid = validate_id("branch_id", &raw_bid).map_err(StoreError::BadRequest)?.to_string();
        let ops = build_fork_ops(&bid, &spec);
        match s.commit_as(
            &Caller::new(actor),
            &[Precondition::NodeVersion { id: bid.clone(), expected: 0 }],
            &ops,
        ) {
            Ok(res) => res,
            Err(CommitError::PreconditionFailed(_)) => {
                return Err(StoreError::BadRequest(format!("branch '{bid}' already exists")));
            }
            Err(err) => return Err(StoreError::Internal(err.to_string())),
        }
    } else {
        let existing = s
            .node_query(NodeQuery {
                tags: vec![BRANCH_TAG.into()],
                limit: Some(500),
                ..Default::default()
            })
            .map_err(StoreError::Internal)?;
        let (_, res) = commit_fresh_numbered_backend(s, &Caller::new(&actor), "branch_", &existing, |bid| {
            build_fork_ops(bid, &spec)
        })
        .map_err(StoreError::Internal)?;
        res
    };

    Ok(ForkOutcome {
        branch: res
            .nodes
            .into_iter()
            .next()
            .ok_or_else(|| StoreError::Internal("no branch node".into()))?,
        edge: res
            .edges
            .into_iter()
            .next()
            .ok_or_else(|| StoreError::Internal("no forked_from edge".into()))?,
        event: res
            .events
            .into_iter()
            .last()
            .ok_or_else(|| StoreError::Internal("no thread.forked event".into()))?,
    })
}

fn parse_branch_summary_from_body(body: &Value) -> Option<BranchSummary> {
    let val = body.get("summary").filter(|v| !v.is_null())?;
    serde_json::from_value::<BranchSummary>(val.clone()).ok()
}

pub fn branch_lineage(s: &dyn StoreBackend, branch_id: &str) -> Result<BranchLineage, StoreError> {
    let start_id = validate_id("branch_id", branch_id).map_err(StoreError::BadRequest)?.to_string();
    let mut visited = BTreeSet::new();
    let mut cur = start_id.clone();
    let mut hops = Vec::new();

    for _ in 0..MAX_LINEAGE_DEPTH {
        if !visited.insert(cur.clone()) {
            return Err(StoreError::Internal(format!(
                "cycle detected in branch lineage at '{cur}'"
            )));
        }
        let node = s
            .node_get(&cur)
            .map_err(StoreError::Internal)?
            .ok_or_else(|| StoreError::NotFound(format!("branch '{cur}' not found")))?;
        let edges = s
            .edge_list_kind(Some(&cur), None, Some(EDGE_KIND_FORKED_FROM))
            .map_err(StoreError::Internal)?;
        let edge_parent = edges.into_iter().find_map(|e| match Handle::parse(&e.dst) {
            Ok(Handle::Node(pid)) => Some(pid),
            _ => None,
        });
        let parent_id = edge_parent.or_else(|| opt_trimmed(node.body["parent_id"].as_str()));
        let Some(pid) = parent_id else {
            break;
        };
        let branch_anchor =
            opt_trimmed(node.body["branch_anchor"].as_str()).unwrap_or_else(|| pid.clone());
        hops.push(BranchHop {
            branch_id: cur.clone(),
            parent_id: pid.clone(),
            branch_anchor,
            owner: node.owner,
            title: opt_trimmed(node.body["title"].as_str()),
            summary: parse_branch_summary_from_body(&node.body),
            created_at: node.updated_at,
        });
        cur = pid;
    }

    if hops.len() >= MAX_LINEAGE_DEPTH {
        return Err(StoreError::Internal(format!(
            "branch lineage exceeded maximum depth ({MAX_LINEAGE_DEPTH})"
        )));
    }
    hops.reverse();
    let inherited_summaries = hops.iter().filter_map(|h| h.summary.clone()).collect();
    Ok(BranchLineage { branch_id: start_id, root_id: cur, hops, inherited_summaries })
}

/// Projects a canonical JSON summary for a `branch` node (shared by `/api/reply`, `/api/feed`,
/// and `/api/threads/*`).
pub fn summarize_branch_node_json(node: &Node) -> Value {
    let b = &node.body;
    let isolated = b
        .get("isolated")
        .or_else(|| b.get("isolated_branch"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let side_question = is_side_question_branch(node);
    let read_only = side_question || b.get("read_only").and_then(Value::as_bool) == Some(true);
    json!({
        "id": node.id,
        "tags": node.tags,
        "waiting_on": crate::waiting::project_waiting_on(&node.tags),
        "node_version": node.version,
        "owner": node.owner,
        "parent_id": b.get("parent_id").cloned().unwrap_or(Value::Null),
        "parent_kind": b.get("parent_kind").cloned().unwrap_or(Value::Null),
        "parent_label": b.get("parent_label").cloned().unwrap_or(Value::Null),
        "context_thread_id": b.get("context_thread_id").cloned().unwrap_or(Value::Null),
        "origin_channel": b.get("origin_channel").cloned().unwrap_or(Value::Null),
        "branch_anchor": b.get("branch_anchor").cloned().unwrap_or(Value::Null),
        "title": b.get("title").and_then(Value::as_str).unwrap_or(&node.id),
        "summary": b.get("summary").cloned().unwrap_or(Value::Null),
        "wake_targets": b.get("wake_targets").cloned().unwrap_or_else(|| json!([])),
        "isolated": isolated,
        "isolated_branch": isolated,
        "side_question": side_question,
        "read_only": read_only,
        "anchor_cutoff_at": b.get("anchor_cutoff_at").cloned().unwrap_or(Value::Null),
        "anchor_cutoff_counter": b.get("anchor_cutoff_counter").cloned().unwrap_or(Value::Null),
        "anchor_cutoff_id": b.get("anchor_cutoff_id").cloned().unwrap_or(Value::Null),
        "anchor_cutoff_empty": b.get("anchor_cutoff_empty").and_then(Value::as_bool).unwrap_or(false),
        "updated_ms": node.updated_at,
    })
}

/// Lists direct live `branch` children linked to `parent_id` via `forked_from`, newest first.
pub fn list_child_branches_json(store: &dyn StoreBackend, parent_id: &str) -> Result<Vec<Value>, String> {
    let parent_handle = Handle::Node(parent_id.to_string()).as_str();
    let edges = store.edge_list_kind(None, Some(&parent_handle), Some(EDGE_KIND_FORKED_FROM))?;
    let mut seen = HashSet::new();
    let mut nodes = Vec::new();
    for edge in edges {
        if !seen.insert(edge.src.clone()) {
            continue;
        }
        if let Some(n) = store.node_get(&edge.src)?.filter(|n| !n.deleted && n.has_tag(BRANCH_TAG)) {
            nodes.push(n);
        }
    }
    nodes.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    Ok(nodes.iter().map(summarize_branch_node_json).collect())
}

/// Lists all live `branch` nodes whose `branch_lineage` roots at `root_id`, oldest first.
pub fn collect_tree_branches_json(store: &dyn StoreBackend, root_id: &str) -> Result<Vec<Value>, String> {
    let mut all_branches = store.node_query(NodeQuery {
        tags: vec![BRANCH_TAG.into()],
        limit: Some(500),
        ..Default::default()
    })?;
    all_branches.sort_by(|a, b| a.updated_at.cmp(&b.updated_at).then_with(|| a.id.cmp(&b.id)));
    Ok(all_branches
        .iter()
        .filter(|n| branch_lineage(store, &n.id).is_ok_and(|lin| lin.root_id == root_id))
        .map(summarize_branch_node_json)
        .collect())
}

type OrderKey = (i64, u64, String);

fn hop_parent_cutoff(s: &dyn StoreBackend, hop: &BranchHop) -> Result<(String, Option<OrderKey>), StoreError> {
    let Some(bnode) = s.node_get(&hop.branch_id).map_err(StoreError::Internal)? else {
        return Ok((hop.parent_id.clone(), None));
    };
    let ctx_tid = opt_trimmed(bnode.body["context_thread_id"].as_str())
        .unwrap_or_else(|| hop.parent_id.clone());
    if bnode.body["anchor_cutoff_empty"].as_bool() == Some(true) {
        return Ok((ctx_tid, None));
    }
    if let (Some(at), Some(cnt), Some(id)) = (
        bnode.body["anchor_cutoff_at"].as_i64(),
        bnode.body["anchor_cutoff_counter"].as_u64(),
        opt_trimmed(bnode.body["anchor_cutoff_id"].as_str()),
    ) {
        return Ok((ctx_tid, Some((at, cnt, id))));
    }
    if hop.branch_anchor != hop.parent_id {
        if let Some(anchor) = s.node_get(&hop.branch_anchor).map_err(StoreError::Internal)? {
            return Ok((ctx_tid, Some(node_order_key(&anchor))));
        }
    }
    if let Some(cutoff_msg_id) = opt_trimmed(bnode.body["anchor_cutoff_msg"].as_str()) {
        if let Some(mnode) = s.node_get(&cutoff_msg_id).map_err(StoreError::Internal)? {
            return Ok((ctx_tid, Some(node_order_key(&mnode))));
        }
        return Ok((ctx_tid, None));
    }
    Ok((ctx_tid, None))
}

const CONVERSATION_REPLY_EDGE_KINDS: &[&str] =
    &["", "parent", EDGE_KIND_REPLIES_TO, RETIRED_REPLY_EDGE_KIND];
const CONVERSATION_TREE_MAX_NODES: usize = 2_000;
const CONVERSATION_TREE_PAGE_LIMIT: usize = 500;
const CONVERSATION_TREE_MAX_ROUNDS: usize = 4;
const CONVERSATION_ABOUT_MAX_NODES: usize = 2_000;

struct ChannelFilter {
    want: String,
    registered: Vec<RegisteredPluginChannel>,
    user_channels: Vec<RegisteredUserChannel>,
}

struct ConversationFilterCtx<'a> {
    author: Option<&'a str>,
    tags: &'a TagPredicate,
    channel: Option<&'a ChannelFilter>,
    allowed_threads: &'a BTreeMap<String, Option<OrderKey>>,
    nid: Option<&'a str>,
    to: Option<&'a str>,
    isolated_cache: BTreeMap<String, bool>,
}

impl ConversationFilterCtx<'_> {
    fn project_matching(
        &mut self,
        s: &dyn StoreBackend,
        node: &Node,
        tree_root: Option<&str>,
    ) -> Result<Option<ConversationMessage>, StoreError> {
        if node.deleted {
            return Ok(None);
        }
        if self.author.is_some_and(|want| node.owner != want) {
            return Ok(None);
        }
        if !self.tags.is_empty() && !self.tags.matches(&node.tags) {
            return Ok(None);
        }
        if let Some(ch) = self.channel {
            let node_ch = resolve_node_channel(node, &ch.registered, &ch.user_channels)
                .unwrap_or_else(|| MAIN_CHANNEL.to_string());
            if node_ch != ch.want {
                return Ok(None);
            }
        }
        let Some(m) = ConversationMessage::from_node(node) else {
            return Ok(None);
        };
        if self.channel.is_some() && self.allowed_threads.is_empty() {
            if let Some(mtid) = m.thread_id.as_deref() {
                let is_iso = match self.isolated_cache.get(mtid) {
                    Some(&v) => v,
                    None => {
                        let v = s
                            .node_get(mtid)
                            .map_err(StoreError::Internal)?
                            .filter(|n| !n.deleted)
                            .is_some_and(|n| {
                                is_isolated_branch_node(&n)
                                    || (is_valid_thread_parent(&n)
                                        && walk_to_thread_root(s, n)
                                            .is_some_and(|r| is_isolated_branch_node(&r)))
                            });
                        self.isolated_cache.insert(mtid.to_string(), v);
                        v
                    }
                };
                if is_iso {
                    return Ok(None);
                }
            }
        }
        let cutoff_entry = if self.allowed_threads.is_empty() {
            Some(None)
        } else if let Some(mtid) = m.thread_id.as_deref() {
            self.allowed_threads
                .get(mtid)
                .or_else(|| tree_root.and_then(|rt| self.allowed_threads.get(rt)))
                .map(Option::as_ref)
        } else {
            tree_root.and_then(|rt| self.allowed_threads.get(rt)).map(Option::as_ref)
        };
        let Some(cutoff) = cutoff_entry else {
            return Ok(None);
        };
        if let Some(cutoff) = cutoff {
            let mk = msg_order_key(&m);
            if (mk.0, mk.1, mk.2) > (cutoff.0, cutoff.1, cutoff.2.as_str()) {
                return Ok(None);
            }
        }
        if self.nid.is_some_and(|n| m.node_id.as_deref() != Some(n)) {
            return Ok(None);
        }
        if self.to.is_some_and(|h| !m.to.iter().any(|x| x == h)) {
            return Ok(None);
        }
        Ok(Some(m))
    }
}

fn conversation_tree_exclusion() -> TagExclusion {
    let mut conditional: Vec<String> =
        EXCLUDED_CHAT_POST_TAGS.iter().map(|s| (*s).to_string()).collect();
    for t in NON_POST_NODE_TAGS {
        if *t != DIFF_COMMENT_TAG && *t != DIFF_REVIEW_TAG && !conditional.iter().any(|c| c == t) {
            conditional.push((*t).to_string());
        }
    }
    TagExclusion {
        exclude_tags: vec![DIFF_COMMENT_TAG.to_string(), DIFF_REVIEW_TAG.to_string()],
        unless_tag: Some(MESSAGE_TAG.to_string()),
        conditional_exclude_tags: conditional,
    }
}

fn untyped_edge_belongs_to_thread(node: &Node, edge: &Edge, root_tid: &str) -> bool {
    if !edge.kind.trim().is_empty() {
        return true;
    }
    let Some(m) = ConversationMessage::from_node(node) else {
        return false;
    };
    match m.thread_id.as_deref() {
        None => true,
        Some(mtid) => mtid == root_tid || edge.dst.strip_prefix("node:") == Some(mtid),
    }
}

fn collect_thread_tree_messages(
    s: &dyn StoreBackend,
    root_tid: &str,
    lim: usize,
    ctx: &mut ConversationFilterCtx<'_>,
    seen: &mut HashSet<String>,
    msgs: &mut Vec<ConversationMessage>,
) -> Result<(), StoreError> {
    let edge_kinds: Vec<String> =
        CONVERSATION_REPLY_EDGE_KINDS.iter().map(|k| (*k).to_string()).collect();
    let exclusion = conversation_tree_exclusion();
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    let mut matched = 0usize;

    for _ in 0..CONVERSATION_TREE_MAX_ROUNDS {
        let tree = s
            .query_incoming_tree(&IncomingTreeQuery {
                root_id: root_tid.to_string(),
                edge_kinds: edge_kinds.clone(),
                exclusion: exclusion.clone(),
                before_ts,
                before_id: before_id.clone(),
                limit: Some(CONVERSATION_TREE_PAGE_LIMIT),
                max_nodes: Some(CONVERSATION_TREE_MAX_NODES),
                include_tag_entries: false,
            })
            .map_err(StoreError::Internal)?;
        for it in tree.items {
            if !untyped_edge_belongs_to_thread(&it.node, &it.edge, root_tid) {
                continue;
            }
            if seen.contains(&it.node.id) {
                matched += 1;
                continue;
            }
            if let Some(m) = ctx.project_matching(s, &it.node, Some(root_tid))? {
                seen.insert(m.id.clone());
                msgs.push(m);
                matched += 1;
            }
        }
        if matched >= lim || !tree.has_more {
            break;
        }
        let next_ts = tree.next_before_ts;
        let next_id = tree.next_before_id;
        if next_ts.is_none() || (next_ts == before_ts && next_id == before_id) {
            break;
        }
        before_ts = next_ts;
        before_id = next_id;
    }
    Ok(())
}

fn collect_about_node_messages(
    s: &dyn StoreBackend,
    target_nid: &str,
    lim: usize,
    ctx: &mut ConversationFilterCtx<'_>,
    seen: &mut HashSet<String>,
    msgs: &mut Vec<ConversationMessage>,
) -> Result<(), StoreError> {
    let dst = Handle::Node(target_nid.to_string()).as_str();
    let snap = s
        .read_snapshot(vec![
            StoreRead::Edges {
                src: None,
                dst: Some(dst.clone()),
                kind: Some(EDGE_KIND_ABOUT.to_string()),
            },
            StoreRead::Edges {
                src: None,
                dst: Some(dst.clone()),
                kind: Some(EDGE_KIND_REPLIES_TO.to_string()),
            },
            StoreRead::Edges { src: None, dst: Some(dst), kind: Some(String::new()) },
        ])
        .map_err(StoreError::Internal)?;
    let mut edges = Vec::new();
    for res in snap.results {
        if let StoreReadResult::Edges(rows) = res {
            edges.extend(rows);
        }
    }
    edges.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.src.cmp(&a.src)));

    let mut src_ids = Vec::new();
    let mut queued = HashSet::new();
    for e in edges {
        if e.src == target_nid || seen.contains(&e.src) || !queued.insert(e.src.clone()) {
            continue;
        }
        src_ids.push(e.src);
        if src_ids.len() >= CONVERSATION_ABOUT_MAX_NODES {
            break;
        }
    }

    let mut inspected = 0usize;
    let mut matched = 0usize;
    for chunk in src_ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        let node_snap = s.read_snapshot(reads).map_err(StoreError::Internal)?;
        for res in node_snap.results {
            inspected += 1;
            if let StoreReadResult::Node(Some(node)) = res {
                if seen.contains(&node.id) {
                    continue;
                }
                if let Some(m) = ctx.project_matching(s, &node, None)? {
                    seen.insert(m.id.clone());
                    msgs.push(m);
                    matched += 1;
                }
            }
        }
        if inspected >= CONVERSATION_TREE_PAGE_LIMIT && matched >= lim {
            break;
        }
    }
    Ok(())
}

fn query_recent_chat_nodes(
    s: &dyn StoreBackend,
    author_filter: Option<&str>,
    tags: &TagPredicate,
    channel: Option<&ChannelFilter>,
) -> Result<Vec<Node>, StoreError> {
    let mut query_tags = tags.all.clone();
    let mut exclude_tags = tags.none.clone();
    if let Some(ch) = channel {
        if ch.want == MAIN_CHANNEL {
            for rc in &ch.registered {
                exclude_tags.push(format!("channel:{}", rc.id));
            }
            for uc in &ch.user_channels {
                exclude_tags.push(format!("channel:{}", uc.id));
            }
        } else {
            let want_tag = format!("channel:{}", ch.want);
            if !query_tags.iter().any(|t| t.trim().eq_ignore_ascii_case(&want_tag)) {
                query_tags.push(want_tag);
            }
            if !ch.registered.iter().any(|rc| rc.id == ch.want) {
                for rc in &ch.registered {
                    exclude_tags.push(format!("channel:{}", rc.id));
                }
            }
        }
    }
    let has_chat_all_tag = query_tags.iter().any(|t| {
        let trimmed = t.trim();
        trimmed.eq_ignore_ascii_case(MESSAGE_TAG) || trimmed.eq_ignore_ascii_case("post")
    });
    let owner = author_filter.map(str::to_string);
    if tags.any.is_empty() && !has_chat_all_tag {
        s.node_query(NodeQuery {
            owner,
            tags: query_tags,
            any_tags: vec![MESSAGE_TAG.to_string(), "post".to_string()],
            exclude_tags,
            limit: Some(CONVERSATION_TREE_PAGE_LIMIT),
        })
        .map_err(StoreError::Internal)
    } else if !tags.any.is_empty() && !has_chat_all_tag {
        let mut by_id: BTreeMap<String, Node> = BTreeMap::new();
        for kind_tag in [MESSAGE_TAG, "post"] {
            let mut req_tags = query_tags.clone();
            req_tags.push(kind_tag.to_string());
            let batch = s
                .node_query(NodeQuery {
                    owner: owner.clone(),
                    tags: req_tags,
                    any_tags: tags.any.clone(),
                    exclude_tags: exclude_tags.clone(),
                    limit: Some(CONVERSATION_TREE_PAGE_LIMIT),
                })
                .map_err(StoreError::Internal)?;
            for n in batch {
                by_id.entry(n.id.clone()).or_insert(n);
            }
        }
        Ok(by_id.into_values().collect())
    } else {
        s.node_query(NodeQuery {
            owner,
            tags: query_tags,
            any_tags: tags.any.clone(),
            exclude_tags,
            limit: Some(CONVERSATION_TREE_PAGE_LIMIT),
        })
        .map_err(StoreError::Internal)
    }
}

/// Projects [`ConversationMessage`] rows from `"message"`-tagged nodes, filtering on `Node.tags`.
pub fn query_conversation(
    s: &dyn StoreBackend,
    filter: ConversationQuery,
) -> Result<Vec<ConversationMessage>, StoreError> {
    let tid = opt_trimmed(filter.thread_id.as_deref())
        .map(|r| validate_id("thread_id", &r).map(str::to_string))
        .transpose()
        .map_err(StoreError::BadRequest)?;
    let nid = opt_trimmed(filter.node_id.as_deref())
        .map(|r| validate_id("node_id", &r).map(str::to_string))
        .transpose()
        .map_err(StoreError::BadRequest)?;
    let to = opt_trimmed(filter.to.as_deref())
        .map(|r| parse_reply_handle(&r).map(|h| h.as_str()))
        .transpose()?;
    let author_filter = opt_trimmed(filter.author.as_deref());
    let lim = filter.limit.unwrap_or(100).clamp(1, 500);

    let mut allowed_threads: BTreeMap<String, Option<OrderKey>> = BTreeMap::new();
    if let Some(ref t) = tid {
        allowed_threads.insert(t.clone(), None);
        if filter.include_ancestors {
            match branch_lineage(s, t) {
                Ok(lineage) => {
                    for hop in &lineage.hops {
                        let (ctx_tid, cutoff) = hop_parent_cutoff(s, hop)?;
                        if let Some(c) = cutoff {
                            allowed_threads
                                .entry(ctx_tid)
                                .and_modify(|prev| {
                                    if prev.as_ref().is_none_or(|p| c < *p) {
                                        *prev = Some(c.clone());
                                    }
                                })
                                .or_insert(Some(c));
                        }
                    }
                }
                Err(StoreError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }
    }

    let channel_filter = match opt_trimmed(filter.channel.as_deref()) {
        Some(raw) => Some(ChannelFilter {
            want: canonical_channel_for_store(s, Some(&raw))
                .map_err(|e| StoreError::BadRequest(e.to_string()))?,
            registered: list_registered_plugin_channels(s).map_err(StoreError::Internal)?,
            user_channels: list_registered_user_channels(s).map_err(StoreError::Internal)?,
        }),
        None => None,
    };

    let mut ctx = ConversationFilterCtx {
        author: author_filter.as_deref(),
        tags: &filter.tags,
        channel: channel_filter.as_ref(),
        allowed_threads: &allowed_threads,
        nid: nid.as_deref(),
        to: to.as_deref(),
        isolated_cache: BTreeMap::new(),
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut msgs: Vec<ConversationMessage> = Vec::new();

    for root_tid in allowed_threads.keys() {
        collect_thread_tree_messages(s, root_tid, lim, &mut ctx, &mut seen, &mut msgs)?;
    }
    if let Some(ref target_nid) = nid {
        collect_about_node_messages(s, target_nid, lim, &mut ctx, &mut seen, &mut msgs)?;
    }

    let recent_nodes = query_recent_chat_nodes(
        s,
        author_filter.as_deref(),
        &filter.tags,
        channel_filter.as_ref(),
    )?;
    for node in &recent_nodes {
        if seen.contains(&node.id) {
            continue;
        }
        if let Some(m) = ctx.project_matching(s, node, None)? {
            seen.insert(m.id.clone());
            msgs.push(m);
        }
    }

    msgs.sort_by(|a, b| msg_order_key(a).cmp(&msg_order_key(b)));
    if msgs.len() > lim {
        let drop_n = msgs.len() - lim;
        msgs.drain(..drop_n);
    }
    Ok(msgs)
}

/// Loads a bounded, deduplicated JSON thread view (root message plus conversation replies,
/// each enriched with typed `waiting_on`) for a task or legacy goal node.
pub fn load_node_thread_json(
    store: &dyn StoreBackend,
    node: &Node,
    thread_id: Option<String>,
    limit: usize,
) -> (Option<String>, Vec<Value>) {
    fn body_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
        body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    }
    let query = match thread_id {
        Some(ref id) => ConversationQuery {
            thread_id: Some(id.clone()),
            limit: Some(limit),
            ..Default::default()
        },
        None => ConversationQuery {
            node_id: Some(node.id.clone()),
            limit: Some(limit),
            ..Default::default()
        },
    };
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(ref id) = thread_id {
        if let Ok(Some(root)) = store.node_get(id) {
            if !root.deleted && !crate::store_util::has_tag(&root.tags, crate::edges::TAG_TASK) {
                if let Some(body) =
                    body_str(&root.body, "body").or_else(|| body_str(&root.body, "text"))
                {
                    seen.insert(root.id.clone());
                    let mut row = json!({
                        "id": root.id,
                        "author": body_str(&root.body, "author").unwrap_or(&root.owner),
                        "body": body,
                        "thread_id": id,
                        "node_id": root.body.get("node_id").cloned().unwrap_or(Value::Null),
                        "waiting_on": crate::waiting::project_waiting_on(&root.tags),
                        "created_at": root.body.get("created_at").and_then(Value::as_i64).unwrap_or(root.updated_at),
                    });
                    if let Some(sv) = source_view_from_tags(&root.tags) {
                        row["source_view"] = json!(sv);
                    }
                    rows.push(row);
                }
            }
        }
    }
    let push_msg = |rows: &mut Vec<Value>, seen: &mut BTreeSet<String>, q: ConversationQuery| {
        if let Ok(msgs) = query_conversation(store, q) {
            for m in msgs {
                if !seen.insert(m.id.clone()) {
                    continue;
                }
                let mut row = json!({
                    "id": m.id,
                    "author": m.author,
                    "body": m.body,
                    "thread_id": m.thread_id,
                    "node_id": m.node_id,
                    "waiting_on": crate::waiting::project_wait_targets(&m.waiting_on),
                    "created_at": m.created_at,
                });
                if let Some(sv) = m.source_view {
                    row["source_view"] = json!(sv);
                }
                rows.push(row);
            }
        }
    };
    push_msg(&mut rows, &mut seen, query);
    if thread_id.is_some()
        && body_str(&node.body, "discussion_thread_id").is_none()
        && body_str(&node.body, "thread_id").is_none()
    {
        push_msg(
            &mut rows,
            &mut seen,
            ConversationQuery {
                node_id: Some(node.id.clone()),
                limit: Some(limit),
                ..Default::default()
            },
        );
    }
    (thread_id, rows)
}
