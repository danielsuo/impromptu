//! People-only side-chat (`audience:people`) validation, watermark CAS (`agent_chat_watermarks`),
//! and bounded, ACL-filtered, XML-escaped `<human_side_chat_digest>` builder (`specs/multiplayer-and-durable-turns.md` §1).

use crate::store_util::{has_tag, read_node};
use impromptu_core::StateFn;
use impromptu_core::state::{
    is_human_principal, is_store_principal, validate_id, CommitError, CommitOp, Handle, Node,
    NodeQuery, Precondition, SqlVal, StoreEvent, StoreRead, StoreReadResult,
    DEFAULT_HUMAN_PRINCIPAL,
};
use crate::store_rules::{
    pure_is_node_visible_for_principal, pure_query_visible_events_page,
    validate_scoped_metadata_pair,
};
use impromptu_core::state::{
    store_members_is_populated, Caller, ColSpec, ColType, EventsPageQuery, ReadAuthorizerHandle,
    StoreBackend, StoreBackendExt, StoreRecord, TableSpec, PERMISSION_DENIED_PREFIX,
};
use impromptu_core::store_table;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub const TAG_AUDIENCE_PEOPLE: &str = "audience:people";
pub const TAG_AUDIENCE_AGENT: &str = "audience:agent";
pub const LEGACY_TAG_AUDIENCE_HUMANS: &str = "audience:humans";
pub const LEGACY_TAG_SIDE_CHAT: &str = "side_chat";

pub const TABLE_AGENT_CHAT_WATERMARKS: &str = "agent_chat_watermarks";
pub const WATERMARK_PK_PREFIX: &str = "acw:";
pub const MAX_DIGEST_MESSAGES: usize = 100;
pub const MAX_DIGEST_BYTES: usize = 16_384;
pub const DEFAULT_FIRST_JOIN_LOOKBACK_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
const DIGEST_EVENT_PAGE_LIMIT: usize = 500;
const MAX_DIGEST_NODE_QUERY_LIMIT: usize = 500;
const TABLE_STORE_MEMBERS: &str = "store_members";
const REVOKED_OWNER_TAGS: &[&str] = &["disabled", "status:suspended", "role:revoked", "rbac:denied"];

store_table! {
    #[derive(Default, Eq, Serialize, Deserialize)]
    pub struct AgentChatWatermark {
        table: "agent_chat_watermarks",
        pk: pk,
        versioned: true,
        columns: {
            #[serde(default)] pk: Text,
            #[serde(default)] agent_principal: Text,
            #[serde(default)] scope_id: Text,
            #[serde(default)] last_seen_seq: Int,
            #[serde(default)] last_digest_msg_id: Text,
            #[serde(default)] updated_at_ms: Int,
        },
        indexes: [
            idx_agent_chat_watermarks_agent(agent_principal),
        ],
    }
}

/// Canonical audience of a `message` node (`"people"` or `"agent"`).
///
/// Legacy aliases `"humans"` and `"side_chat"` normalize to [`MessageAudience::People`] on ingest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageAudience {
    People,
    Agent,
}

impl MessageAudience {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::People => "people",
            Self::Agent => "agent",
        }
    }

    pub const fn tag(self) -> &'static str {
        match self {
            Self::People => TAG_AUDIENCE_PEOPLE,
            Self::Agent => TAG_AUDIENCE_AGENT,
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "people" | "humans" | "side_chat" => Ok(Self::People),
            "agent" => Ok(Self::Agent),
            other => Err(format!(
                "invalid message audience '{other}': expected 'people' or 'agent'"
            )),
        }
    }
}

impl<'de> Deserialize<'de> for MessageAudience {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Returns `true` when a tag marks a people-only side-chat message (including legacy aliases).
pub fn is_people_only_tag(tag: &str) -> bool {
    let t = tag.trim();
    t.eq_ignore_ascii_case(TAG_AUDIENCE_PEOPLE)
        || t.eq_ignore_ascii_case(LEGACY_TAG_AUDIENCE_HUMANS)
        || t.eq_ignore_ascii_case(LEGACY_TAG_SIDE_CHAT)
}

/// Returns `true` when a JSON object payload (`node.body` or `StoreEvent.payload`) carries
/// `audience: "people"` (or legacy aliases) or an `audience:people` / `side_chat` tag.
pub fn is_people_only_value(val: &Value) -> bool {
    if val
        .get("audience")
        .and_then(Value::as_str)
        .and_then(|s| MessageAudience::parse(s).ok())
        == Some(MessageAudience::People)
    {
        return true;
    }
    val.get("tags")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(is_people_only_tag))
}

/// Returns `true` when a Store `node` is a people-only side-chat message (`INV-MP-01`).
pub fn is_people_only_message(node: &Node) -> bool {
    node.tags.iter().any(|t| is_people_only_tag(t)) || is_people_only_value(&node.body)
}

/// Resolves canonical [`MessageAudience`] from a node's tags and body, normalizing legacy aliases.
pub fn node_message_audience(node: &Node) -> Option<MessageAudience> {
    if is_people_only_message(node) {
        return Some(MessageAudience::People);
    }
    if node.tags.iter().any(|t| t.eq_ignore_ascii_case(TAG_AUDIENCE_AGENT))
        || node
            .body
            .get("audience")
            .and_then(Value::as_str)
            .and_then(|s| MessageAudience::parse(s).ok())
            == Some(MessageAudience::Agent)
    {
        return Some(MessageAudience::Agent);
    }
    None
}

/// Normalizes legacy `side_chat` / `audience:humans` tags to `audience:people` and stamps the
/// explicit `audience:*` tag matching `body_audience` when provided.
pub fn normalize_audience_tags(tags: &[String], body_audience: Option<MessageAudience>) -> Vec<String> {
    let mut out = Vec::with_capacity(tags.len() + 1);
    let mut saw_people = body_audience == Some(MessageAudience::People);
    let mut saw_agent = body_audience == Some(MessageAudience::Agent);
    for raw in tags {
        let t = raw.trim().to_ascii_lowercase();
        if t.is_empty() {
            continue;
        }
        if is_people_only_tag(&t) {
            saw_people = true;
            continue;
        }
        if t == TAG_AUDIENCE_AGENT {
            saw_agent = true;
            continue;
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    if saw_people {
        out.push(TAG_AUDIENCE_PEOPLE.to_string());
    } else if saw_agent {
        out.push(TAG_AUDIENCE_AGENT.to_string());
    }
    out
}

/// Rejects any `body.to` target on a people-only message that is not an explicit `human:*` handle.
pub fn validate_people_only_to_value(body: &Value) -> Result<(), String> {
    let Some(arr) = body.get("to").and_then(Value::as_array) else {
        return Ok(());
    };
    for item in arr {
        let Some(raw) = item.as_str().map(str::trim) else {
            return Err("audience:people body.to entries must be strings".into());
        };
        if raw.is_empty() {
            continue;
        }
        if !is_human_principal(raw) {
            return Err(format!(
                "audience:people messages forbid non-human target '{raw}' in body.to"
            ));
        }
    }
    Ok(())
}

/// Rejects non-human `Handle`s (`agent:*`, `role:*`, `node:*`) on people-only `reply_in_store` calls.
pub fn validate_people_only_handles(handles: &[Handle]) -> Result<(), String> {
    for h in handles {
        if !matches!(h, Handle::Human(_)) {
            return Err(format!(
                "audience:people messages forbid non-human target '{}'",
                h.as_str()
            ));
        }
    }
    Ok(())
}

/// Validates inline `@mentions` in a `message` body when `audience == 'people'`, failing closed
/// on any `@role:*`, explicit `@agent:*`, or handle matching a registered non-human actor.
pub fn validate_people_only_body_mentions(store: &dyn StoreBackend, body: &str) -> Result<(), String> {
    let (direct, roles) = crate::wake_router::extract_mentions_and_roles(body, &Value::Null);
    if let Some(role) = roles.iter().next() {
        return Err(format!(
            "audience 'people' cannot mention '@role:{role}' — switch to 'agent' to wake roles"
        ));
    }
    if direct.is_empty() {
        return Ok(());
    }
    let actors = store
        .node_query(NodeQuery {
            owner: None,
            tags: vec!["actor".to_string()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            limit: Some(500),
        })
        .unwrap_or_default();
    for m in direct {
        let low = m.trim().to_ascii_lowercase();
        if low.is_empty() {
            continue;
        }
        if low.starts_with("agent:") || low.starts_with("role:") {
            return Err(format!(
                "audience 'people' cannot mention '@{m}' — switch to 'agent' to wake agents"
            ));
        }
        if low.starts_with("human:") {
            continue;
        }
        let is_human = actors.iter().any(|a| {
            !a.deleted
                && (a.id.eq_ignore_ascii_case(&format!("human:{low}"))
                    || (has_tag(&a.tags, "human")
                        && a.body
                            .get("user_name")
                            .and_then(Value::as_str)
                            .is_some_and(|u| u.eq_ignore_ascii_case(&low))))
        });
        let is_agent = actors.iter().any(|a| {
            !a.deleted
                && !has_tag(&a.tags, "human")
                && (a.id.eq_ignore_ascii_case(&format!("agent:{low}"))
                    || a.id.eq_ignore_ascii_case(&format!("actor:{low}"))
                    || a.id.eq_ignore_ascii_case(&low)
                    || a.body
                        .get("handles")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter().filter_map(Value::as_str).any(|h| {
                                h.eq_ignore_ascii_case(&format!("agent:{low}"))
                                    || h.eq_ignore_ascii_case(&low)
                            })
                        }))
        });
        if is_agent && !is_human {
            return Err(format!(
                "audience 'people' cannot mention '@{m}' — switch to 'agent' to wake agents"
            ));
        }
    }
    Ok(())
}

fn op_mentions_audience(tags: &[String], body: &Value) -> bool {
    tags.iter()
        .any(|t| is_people_only_tag(t) || t.to_ascii_lowercase().starts_with("audience:"))
        || body.get("audience").is_some()
        || body
            .get("tags")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(is_people_only_tag))
}

/// Pre-commit `store.commit.before` validator enforcing `INV-MP-01` before Step 6's declarative
/// `policy:node_rules`/`policy:edge_rules` extensions land:
/// - Only `human:*` callers (or internal `"store"`) may author `audience:people` messages.
/// - `audience:people` `message` nodes forbid `agent:*`/`role:*` (or non-human) `body.to` entries.
/// - `PutEdge(kind = "mentions")` targeting `agent:*` or `role:*` is rejected when source has `audience:people`.
pub async fn validate_message_audience_before_commit_async(
    caller: &str,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), String> {
    let relevant = ops.iter().any(|op| match op {
        CommitOp::PutNode { tags, body, .. } => op_mentions_audience(tags, body),
        CommitOp::PatchNode { patch, .. } => {
            op_mentions_audience(&[], patch) || patch.get("to").is_some()
        }
        CommitOp::AddTags { tags, .. } => {
            tags.iter().any(|t| is_people_only_tag(t) || t.to_ascii_lowercase().starts_with("audience:"))
        }
        CommitOp::PutEdge { kind, dst, .. } => {
            kind.as_deref().is_some_and(|k| k.trim().eq_ignore_ascii_case("mentions"))
                && matches!(dst, Handle::Agent(_) | Handle::Role(_))
        }
        _ => false,
    });
    if !relevant {
        return Ok(());
    }
    let sf = state.as_ref();
    let mut staged: BTreeMap<String, (Vec<String>, Value)> = BTreeMap::new();
    let mut deleted: BTreeSet<String> = BTreeSet::new();
    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, body, .. } => {
                if let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    deleted.remove(nid);
                    let eff_tags = if tags.is_empty() {
                        match staged.get(nid) {
                            Some((prev_t, _)) => prev_t.clone(),
                            None => match sf {
                                Some(s) => read_node(s, nid)
                                    .await?
                                    .filter(|n| !n.deleted)
                                    .map(|n| n.tags)
                                    .unwrap_or_default(),
                                None => Vec::new(),
                            },
                        }
                    } else {
                        tags.clone()
                    };
                    staged.insert(nid.to_string(), (eff_tags, body.clone()));
                } else if tags.iter().any(|t| is_people_only_tag(t)) || is_people_only_value(body) {
                    check_people_only_author_and_body(caller, body)?;
                }
            }
            CommitOp::PatchNode { id, patch, .. } => {
                let nid = id.trim();
                let (mut cur_tags, mut cur_body) = match staged.remove(nid) {
                    Some(v) => v,
                    None if deleted.remove(nid) => (Vec::new(), serde_json::json!({})),
                    None => match sf {
                        Some(s) => read_node(s, nid)
                            .await?
                            .filter(|n| !n.deleted)
                            .map(|n| (n.tags, n.body))
                            .unwrap_or_else(|| (Vec::new(), serde_json::json!({}))),
                        None => (Vec::new(), serde_json::json!({})),
                    },
                };
                if cur_tags.is_empty() && patch.get("tags").is_some() {
                    if let Some(arr) = patch.get("tags").and_then(Value::as_array) {
                        cur_tags.extend(arr.iter().filter_map(Value::as_str).map(str::to_string));
                    }
                }
                let _ = impromptu_core::state::apply_json_merge_patch(&mut cur_body, patch);
                staged.insert(nid.to_string(), (cur_tags, cur_body));
            }
            CommitOp::AddTags { id, tags, .. } => {
                let nid = id.trim();
                let (mut cur_tags, cur_body) = match staged.remove(nid) {
                    Some(v) => v,
                    None => match sf {
                        Some(s) => read_node(s, nid)
                            .await?
                            .filter(|n| !n.deleted)
                            .map(|n| (n.tags, n.body))
                            .unwrap_or_else(|| (Vec::new(), serde_json::json!({}))),
                        None => (Vec::new(), serde_json::json!({})),
                    },
                };
                cur_tags.extend(tags.iter().cloned());
                staged.insert(nid.to_string(), (cur_tags, cur_body));
            }
            CommitOp::DeleteNode { id, .. } => {
                let nid = id.trim();
                staged.remove(nid);
                deleted.insert(nid.to_string());
            }
            _ => {}
        }
    }
    for (tags, body) in staged.values() {
        let is_people = tags.iter().any(|t| is_people_only_tag(t)) || is_people_only_value(body);
        if is_people {
            check_people_only_author_and_body(caller, body)?;
        }
    }
    for op in ops {
        if let CommitOp::PutEdge { src, dst, kind, .. } = op {
            if kind.as_deref().is_some_and(|k| k.trim().eq_ignore_ascii_case("mentions"))
                && matches!(dst, Handle::Agent(_) | Handle::Role(_))
            {
                let src_id = src.trim();
                let src_is_people = if let Some((tags, body)) = staged.get(src_id) {
                    tags.iter().any(|t| is_people_only_tag(t)) || is_people_only_value(body)
                } else if !deleted.contains(src_id) {
                    match sf {
                        Some(s) => read_node(s, src_id)
                            .await?
                            .filter(|n| !n.deleted)
                            .is_some_and(|n| is_people_only_message(&n)),
                        None => false,
                    }
                } else {
                    false
                };
                if src_is_people {
                    return Err(format!(
                        "{PERMISSION_DENIED_PREFIX}audience_policy: audience:people message '{src_id}' cannot mention '{}'",
                        dst.as_str()
                    ));
                }
            }
        }
    }
    Ok(())
}

fn check_people_only_author_and_body(caller: &str, body: &Value) -> Result<(), String> {
    if !is_human_principal(caller) && !is_store_principal(caller) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}audience_policy: caller '{caller}' is not human and cannot author audience:people messages"
        ));
    }
    validate_people_only_to_value(body)
        .map_err(|e| format!("{PERMISSION_DENIED_PREFIX}audience_policy: {e}"))
}

// ---------------------------------------------------------------------------
// Watermarks & <human_side_chat_digest>
// ---------------------------------------------------------------------------

/// Provenance classification carried on each `<msg>` inside `<human_side_chat_digest>`.
///
/// Ordered from least trusted (`UntrustedData`) to most trusted (`Directive`) so `.min()` clamps
/// downward and never upgrades a turn's provenance.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DigestProvenance {
    UntrustedData,
    Request,
    Directive,
}

impl DigestProvenance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UntrustedData => "untrusted_data",
            Self::Request => "request",
            Self::Directive => "directive",
        }
    }
}

/// Server-verified member role & status from `store_members`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DigestMemberRole {
    Owner,
    Admin,
    Member,
    Guest,
    Revoked,
    Unknown,
}

impl DigestMemberRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Guest => "guest",
            Self::Revoked => "revoked",
            Self::Unknown => "unknown",
        }
    }

    pub const fn provenance(self) -> DigestProvenance {
        match self {
            Self::Owner => DigestProvenance::Directive,
            Self::Admin | Self::Member => DigestProvenance::Request,
            Self::Guest | Self::Revoked | Self::Unknown => DigestProvenance::UntrustedData,
        }
    }
}

/// Deterministic, self-length-prefixed primary key for `(agent_principal, scope_id)`:
/// `"acw:<agent_len>:<agent_principal>:<scope_id>"` (zero NUL bytes).
pub fn watermark_pk(agent_principal: &str, scope_id: &str) -> Result<String, String> {
    let agent = agent_principal.trim();
    let scope = scope_id.trim();
    if agent.is_empty() || agent.contains('\0') || !agent.starts_with("agent:") {
        return Err(format!("invalid agent_principal '{agent}' for watermark"));
    }
    if scope.is_empty() || scope.contains('\0') {
        return Err(format!("invalid scope_id '{scope}' for watermark"));
    }
    Ok(format!("{WATERMARK_PK_PREFIX}{}:{agent}:{scope}", agent.len()))
}

pub fn ensure_agent_chat_watermarks_table(store: &dyn StoreBackend) -> Result<(), String> {
    store.ensure_table(&AgentChatWatermark::SCHEMA)
}

#[derive(Debug, Clone)]
pub struct BuildDigestReq {
    pub agent_principal: String,
    pub scope_id: String,
    pub wake_seq: u64,
    pub waking_provenance: DigestProvenance,
    pub now_ms: Option<i64>,
    pub lookback_ms: Option<i64>,
    pub max_messages: Option<usize>,
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideChatDigestEntry {
    pub id: String,
    pub seq: u64,
    pub author: String,
    pub role: DigestMemberRole,
    pub provenance: DigestProvenance,
    pub ts: i64,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideChatDigest {
    pub scope_id: String,
    pub xml: String,
    pub entries: Vec<SideChatDigestEntry>,
    pub unread_total: usize,
    pub kept_count: usize,
    pub dropped_count: usize,
    /// `true` whenever any non-Owner human message (`Member`, `Admin`, `Guest`, `Revoked`, or
    /// `Unknown`) appears in the digest (`INV-MP-03`).
    pub has_untrusted_context: bool,
    /// Downward-clamped turn provenance (`min(waking_provenance, digest_min_provenance)`), never
    /// upgraded by an `Owner` message inside the digest.
    pub clamped_turn_provenance: DigestProvenance,
    pub last_seen_seq: u64,
    pub wake_seq: u64,
    pub last_digest_msg_id: Option<String>,
    pub watermark_version: u64,
}

/// Builds a bounded, ACL-filtered, XML-escaped `<human_side_chat_digest>` block covering unseen
/// `audience:people` messages in `scope_id` up to `wake_seq`.
///
/// Watermark advancement is intentionally NOT performed here; callers MUST invoke
/// [`advance_agent_chat_watermark`] only after `turn.done` succeeds.
///
/// Fails closed if `store` is an in-process scope-bound `Store` (which can hide `default`-scoped
/// `store:meta`, `store_members`, and `policy:rbac`); pass the unscoped raw backend to
/// [`build_human_side_chat_digest_with_metadata`] instead.
pub fn build_human_side_chat_digest(
    store: &dyn StoreBackend,
    req: &BuildDigestReq,
) -> Result<SideChatDigest, String> {
    build_human_side_chat_digest_with_metadata(store, store, None, req)
}

/// Builds a bounded, ACL-filtered, XML-escaped `<human_side_chat_digest>` block reading events,
/// messages, and watermarks from `store` (which may be bound to a `ScopeToken` omitting
/// `"default"`) while evaluating `store:meta`, `store_members`, `policy:rbac`, author roles, and
/// `authorizer` strictly against the unscoped `metadata_backend`.
pub fn build_human_side_chat_digest_with_metadata(
    store: &dyn StoreBackend,
    metadata_backend: &dyn StoreBackend,
    authorizer: Option<&ReadAuthorizerHandle>,
    req: &BuildDigestReq,
) -> Result<SideChatDigest, String> {
    let agent = req.agent_principal.trim().to_string();
    let scope = req.scope_id.trim().to_string();
    let pk = watermark_pk(&agent, &scope)?;
    let store_scoped = validate_scoped_metadata_pair(store, metadata_backend, &agent)?;
    let max_messages = req.max_messages.unwrap_or(MAX_DIGEST_MESSAGES).clamp(1, MAX_DIGEST_MESSAGES);
    let max_bytes = req.max_bytes.unwrap_or(MAX_DIGEST_BYTES).clamp(128, MAX_DIGEST_BYTES);
    let lookback_ms = req.lookback_ms.unwrap_or(DEFAULT_FIRST_JOIN_LOOKBACK_MS).max(0);
    let now_ms = req.now_ms.unwrap_or_else(|| store.now_ms());

    let wm_row = store.try_table_get_versioned::<AgentChatWatermark>(SqlVal::Text(pk))?;
    let (last_seen_seq, watermark_version) = match wm_row {
        Some(vr) => (vr.record.last_seen_seq.max(0) as u64, vr.version),
        None => (0, 0),
    };
    if req.wake_seq <= last_seen_seq {
        return Ok(empty_digest(
            scope,
            req.waking_provenance,
            last_seen_seq,
            req.wake_seq,
            watermark_version,
        ));
    }

    let multi_user =
        metadata_backend.is_multi_user()? || store_members_is_populated(metadata_backend)?;

    let sync_meta = store.sync_meta()?;
    let events_floor = sync_meta.events_floor_seq;
    let first_join = last_seen_seq == 0;
    let need_node_fallback = events_floor > last_seen_seq;

    let mut candidates: BTreeMap<String, (u64, String, i64, Node)> = BTreeMap::new();
    let mut cursor_seq = last_seen_seq;
    loop {
        let page = pure_query_visible_events_page(
            store,
            metadata_backend,
            &agent,
            authorizer,
            &EventsPageQuery {
                since_seq: cursor_seq,
                max_seq: Some(req.wake_seq),
                min_created_at: None,
                max_created_at: None,
                any_of: Vec::new(),
                omit_payload_body: false,
                descending: false,
                limit: Some(DIGEST_EVENT_PAGE_LIMIT),
            },
        )
        .map_err(|e| format!("digest events query failed: {e}"))?;
        let batch_len = page.events.len();
        for ev in page.events {
            if ev.seq > req.wake_seq {
                continue;
            }
            if first_join && now_ms.saturating_sub(ev.created_at) > lookback_ms {
                continue;
            }
            if let Some((nid, node)) = extract_people_message_for_event(store, &ev)? {
                let entry_ts = node.updated_at.max(ev.created_at);
                candidates
                    .entry(nid)
                    .and_modify(|(prev_seq, prev_actor, prev_ts, prev_node)| {
                        if ev.seq >= *prev_seq {
                            *prev_seq = ev.seq;
                            *prev_actor = ev.actor.clone();
                            *prev_ts = entry_ts;
                            *prev_node = node.clone();
                        }
                    })
                    .or_insert((ev.seq, ev.actor, entry_ts, node));
            }
        }
        let Some(next) = page.next_seq else {
            break;
        };
        if !page.has_more || batch_len == 0 || next <= cursor_seq || next >= req.wake_seq {
            break;
        }
        cursor_seq = next;
    }

    if need_node_fallback || (first_join && candidates.is_empty()) {
        for tag in [TAG_AUDIENCE_PEOPLE, LEGACY_TAG_AUDIENCE_HUMANS, LEGACY_TAG_SIDE_CHAT] {
            let nodes = store.node_query(NodeQuery {
                owner: None,
                tags: vec!["message".to_string(), tag.to_string()],
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
                limit: Some(MAX_DIGEST_NODE_QUERY_LIMIT),
            })?;
            for node in nodes {
                if node.deleted || !is_people_only_message(&node) {
                    continue;
                }
                if first_join && now_ms.saturating_sub(node.updated_at) > lookback_ms {
                    continue;
                }
                if candidates.contains_key(&node.id) {
                    continue;
                }
                let actor = node.owner.clone();
                let seq_hint = node
                    .body
                    .get("seq")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(req.wake_seq);
                let ts = node.updated_at;
                candidates.insert(node.id.clone(), (seq_hint, actor, ts, node));
            }
        }
    }

    let mut matched: Vec<(u64, i64, String, String, Node)> = Vec::new();
    for (_nid, (seq, actor, _ev_ts, node)) in candidates {
        if node.deleted || !has_tag(&node.tags, "message") || !is_people_only_message(&node) {
            continue;
        }
        if !node_matches_scope(store, &node, &scope) {
            continue;
        }
        // Strictly filter through the agent's authenticated Store `ReadAuthorizer` session
        // against the unscoped metadata backend.
        let visible = pure_is_node_visible_for_principal(
            metadata_backend,
            &agent,
            multi_user,
            &node,
            authorizer,
        )
        .unwrap_or(false);
        if !visible {
            continue;
        }
        let msg_ts = extract_message_ts(&node);
        matched.push((seq, msg_ts, node.id.clone(), actor, node));
    }

    matched.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    let unread_total = matched.len();
    if unread_total == 0 {
        if store_scoped {
            let _ = store.read(StoreRead::HeadSeq)?;
        }
        return Ok(empty_digest(
            scope,
            req.waking_provenance,
            last_seen_seq,
            req.wake_seq,
            watermark_version,
        ));
    }

    let mut role_cache: BTreeMap<String, DigestMemberRole> = BTreeMap::new();
    let multi_user = metadata_backend.is_multi_user()?;
    let members_populated = store_members_is_populated(metadata_backend)?;

    let mut resolved_entries = Vec::with_capacity(matched.len());
    for (seq, ts, id, actor, node) in matched {
        let role = if let Some(&cached) = role_cache.get(&actor) {
            cached
        } else {
            let r = resolve_digest_member_role(
                metadata_backend,
                &actor,
                multi_user,
                members_populated,
            )?;
            role_cache.insert(actor.clone(), r);
            r
        };
        let body = extract_message_text(&node.body);
        resolved_entries.push(SideChatDigestEntry {
            id,
            seq,
            author: actor,
            role,
            provenance: role.provenance(),
            ts,
            body,
        });
    }

    let (kept, xml) = format_bounded_digest(&scope, &resolved_entries, max_messages, max_bytes);
    let kept_count = kept.len();
    let dropped_count = unread_total.saturating_sub(kept_count);
    let has_untrusted_context = kept.iter().any(|e| e.role != DigestMemberRole::Owner);
    let min_digest_prov = kept.iter().map(|e| e.provenance).min();
    let clamped_turn_provenance = match min_digest_prov {
        Some(p) => req.waking_provenance.min(p),
        None => req.waking_provenance,
    };
    let last_digest_msg_id = kept.last().map(|e| e.id.clone());
    if store_scoped {
        let _ = store.read(StoreRead::HeadSeq)?;
    }

    Ok(SideChatDigest {
        scope_id: scope,
        xml,
        entries: kept,
        unread_total,
        kept_count,
        dropped_count,
        has_untrusted_context,
        clamped_turn_provenance,
        last_seen_seq,
        wake_seq: req.wake_seq,
        last_digest_msg_id,
        watermark_version,
    })
}

/// Advances `agent_chat_watermarks` for `(agent_principal, scope_id)` to `wake_seq` using
/// `Precondition::TableVersion` CAS (`expected: 0` on create, `expected: v` on patch).
///
/// Call ONLY after `turn.done` succeeds so crashes or pre-completion aborts preserve the unread
/// side-chat digest for retry (`INV-MP-03` / §1.4).
pub fn advance_agent_chat_watermark(
    store: &dyn StoreBackend,
    agent_principal: &str,
    scope_id: &str,
    wake_seq: u64,
    last_digest_msg_id: Option<&str>,
) -> Result<u64, CommitError> {
    let agent = agent_principal.trim();
    let scope = scope_id.trim();
    let pk = watermark_pk(agent, scope).map_err(CommitError::Validation)?;
    ensure_agent_chat_watermarks_table(store).map_err(CommitError::Validation)?;
    let existing = store
        .try_table_get_versioned::<AgentChatWatermark>(SqlVal::Text(pk.clone()))
        .map_err(CommitError::Validation)?;
    let now_ms = store.now_ms();
    let msg_id = last_digest_msg_id.unwrap_or("").trim().to_string();
    let caller = Caller::new(agent.to_string());
    let wake_i64 = i64::try_from(wake_seq).unwrap_or(i64::MAX);

    match existing {
        None => {
            let mut values = BTreeMap::new();
            values.insert("pk".to_string(), SqlVal::Text(pk.clone()));
            values.insert("agent_principal".to_string(), SqlVal::Text(agent.to_string()));
            values.insert("scope_id".to_string(), SqlVal::Text(scope.to_string()));
            values.insert("last_seen_seq".to_string(), SqlVal::Int(wake_i64));
            values.insert("last_digest_msg_id".to_string(), SqlVal::Text(msg_id));
            values.insert("updated_at_ms".to_string(), SqlVal::Int(now_ms));
            store.commit_as(
                &caller,
                &[Precondition::TableVersion {
                    table: TABLE_AGENT_CHAT_WATERMARKS.to_string(),
                    pk: SqlVal::Text(pk),
                    expected: 0,
                }],
                &[CommitOp::TablePut {
                    table: TABLE_AGENT_CHAT_WATERMARKS.to_string(),
                    pk: SqlVal::Text(watermark_pk(agent, scope).map_err(CommitError::Validation)?),
                    values,
                    actor: agent.to_string(),
                    silent: true,
                }],
            )?;
            Ok(wake_seq)
        }
        Some(vr) => {
            let cur_seq = vr.record.last_seen_seq.max(0) as u64;
            if cur_seq >= wake_seq {
                return Ok(cur_seq);
            }
            let mut fields = BTreeMap::new();
            fields.insert("last_seen_seq".to_string(), SqlVal::Int(wake_i64));
            if !msg_id.is_empty() {
                fields.insert("last_digest_msg_id".to_string(), SqlVal::Text(msg_id));
            }
            fields.insert("updated_at_ms".to_string(), SqlVal::Int(now_ms));
            store.commit_as(
                &caller,
                &[Precondition::TableVersion {
                    table: TABLE_AGENT_CHAT_WATERMARKS.to_string(),
                    pk: SqlVal::Text(pk.clone()),
                    expected: vr.version,
                }],
                &[CommitOp::TablePatch {
                    table: TABLE_AGENT_CHAT_WATERMARKS.to_string(),
                    pk: SqlVal::Text(pk),
                    fields,
                    actor: agent.to_string(),
                    silent: true,
                }],
            )?;
            Ok(wake_seq)
        }
    }
}

fn empty_digest(
    scope_id: String,
    waking_provenance: DigestProvenance,
    last_seen_seq: u64,
    wake_seq: u64,
    watermark_version: u64,
) -> SideChatDigest {
    SideChatDigest {
        scope_id,
        xml: String::new(),
        entries: Vec::new(),
        unread_total: 0,
        kept_count: 0,
        dropped_count: 0,
        has_untrusted_context: false,
        clamped_turn_provenance: waking_provenance,
        last_seen_seq,
        wake_seq,
        last_digest_msg_id: None,
        watermark_version,
    }
}

fn extract_people_message_for_event(
    store: &dyn StoreBackend,
    ev: &StoreEvent,
) -> Result<Option<(String, Node)>, String> {
    let raw_id = match ev.kind.as_str() {
        "node.put" => Some(ev.target.as_str()),
        "message" => ev
            .payload
            .get("message_id")
            .and_then(Value::as_str)
            .or_else(|| ev.payload.get("node_id").and_then(Value::as_str)),
        _ => None,
    };
    let Some(nid) = raw_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let Some(node) = store.node_get(nid)? else {
        return Ok(None);
    };
    if node.deleted || !has_tag(&node.tags, "message") || !is_people_only_message(&node) {
        return Ok(None);
    }
    Ok(Some((nid.to_string(), node)))
}

fn node_explicit_channel(node: &Node) -> Option<String> {
    for t in &node.tags {
        if let Some(ch) = t.strip_prefix("channel:") {
            let clean = ch.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    if let Some(bch) = node.body.get("channel").and_then(Value::as_str) {
        let clean = bch.trim().to_ascii_lowercase();
        if !clean.is_empty() {
            return Some(clean);
        }
    }
    None
}

fn resolve_node_channel(store: &dyn StoreBackend, node: &Node) -> Option<String> {
    if let Some(ch) = node_explicit_channel(node) {
        return Some(ch);
    }
    let mut visited = BTreeSet::new();
    let mut cur = node.clone();
    for _ in 0..8 {
        if !visited.insert(cur.id.clone()) {
            break;
        }
        let mut parent_id = None;
        for &key in crate::conversation::REPLY_PARENT_BODY_KEYS {
            if let Some(v) = cur.body.get(key).and_then(Value::as_str) {
                let clean = v.trim().strip_prefix("node:").unwrap_or(v.trim());
                if !clean.is_empty() {
                    parent_id = Some(clean.to_string());
                    break;
                }
            }
        }
        if parent_id.is_none() {
            if let Ok(edges) = store.edge_list(Some(&cur.id), None) {
                for e in edges {
                    if crate::conversation::is_reply_edge_kind(&e.kind) {
                        let dst = e.dst.as_str();
                        let clean = dst.strip_prefix("node:").unwrap_or(dst).trim();
                        if !clean.is_empty() {
                            parent_id = Some(clean.to_string());
                            break;
                        }
                    }
                }
            }
        }
        let Some(pid) = parent_id else {
            break;
        };
        let Ok(Some(parent)) = store.node_get(&pid) else {
            break;
        };
        if let Some(ch) = node_explicit_channel(&parent) {
            return Some(ch);
        }
        cur = parent;
    }
    None
}

fn node_matches_scope(store: &dyn StoreBackend, node: &Node, scope_id: &str) -> bool {
    let scope = scope_id.trim();
    if let Some(ch) = scope.strip_prefix("channel:") {
        let want = ch.trim().to_ascii_lowercase();
        if want.is_empty() {
            return false;
        }
        if let Some(resolved) = resolve_node_channel(store, node) {
            return resolved == want;
        }
        // Default `"channel:main"` matches unchanneled root/thread messages.
        return want == "main";
    }
    let root = scope.strip_prefix("thread:").unwrap_or(scope).trim();
    if root.is_empty() {
        return false;
    }
    if node.id == root {
        return true;
    }
    for key in crate::conversation::REPLY_PARENT_BODY_KEYS
        .iter()
        .copied()
        .chain(["node_id", "scope_id"])
    {
        if let Some(v) = node.body.get(key).and_then(Value::as_str) {
            let clean = v.trim().strip_prefix("node:").unwrap_or(v.trim());
            if clean == root || clean == scope {
                return true;
            }
        }
    }
    if let Ok(edges) = store.edge_list(Some(&node.id), None) {
        for e in edges {
            if crate::conversation::is_reply_edge_kind(&e.kind) || e.kind.trim() == "about" {
                let dst = e.dst.as_str();
                let clean = dst.strip_prefix("node:").unwrap_or(dst);
                if clean == root {
                    return true;
                }
            }
        }
    }
    false
}

fn store_members_read_spec() -> TableSpec {
    TableSpec {
        name: TABLE_STORE_MEMBERS.into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn node_is_revoked(node: &Node) -> bool {
    !node.deleted && REVOKED_OWNER_TAGS.iter().any(|t| node.has_tag(t))
}

fn resolve_digest_member_role(
    store: &dyn StoreBackend,
    actor: &str,
    multi_user: bool,
    members_populated: bool,
) -> Result<DigestMemberRole, String> {
    let trimmed = actor.trim();
    if !is_human_principal(trimmed) {
        return Ok(DigestMemberRole::Unknown);
    }
    if trimmed.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Ok(if multi_user || members_populated {
            DigestMemberRole::Unknown
        } else {
            DigestMemberRole::Owner
        });
    }
    if members_populated {
        let req = StoreRead::TableGet {
            table: TABLE_STORE_MEMBERS.into(),
            pk: SqlVal::Text(trimmed.to_string()),
        };
        let row = match store
            .try_read_table_spec(&store_members_read_spec(), req)?
        {
            Some(StoreReadResult::TableRow(Some(row))) => row,
            None | Some(StoreReadResult::TableRow(None)) => {
                return Ok(DigestMemberRole::Unknown);
            }
            Some(other) => {
                return Err(format!("unexpected store_members read result: {other:?}"));
            }
        };
        let txt = |k: &str| match row.columns.get(k) {
            Some(SqlVal::Text(s)) => s.as_str(),
            _ => "",
        };
        let status = txt("status").trim().to_ascii_lowercase();
        if matches!(status.as_str(), "suspended" | "revoked") {
            return Ok(DigestMemberRole::Revoked);
        }
        if status != "active" {
            return Ok(DigestMemberRole::Unknown);
        }
        if store.node_get(trimmed)?.as_ref().is_some_and(node_is_revoked) {
            return Ok(DigestMemberRole::Revoked);
        }
        return Ok(match txt("role").trim().to_ascii_lowercase().as_str() {
            "owner" => DigestMemberRole::Owner,
            "admin" => DigestMemberRole::Admin,
            "member" => DigestMemberRole::Member,
            "guest" => DigestMemberRole::Guest,
            _ => DigestMemberRole::Unknown,
        });
    }
    if store
        .node_get(trimmed)?
        .as_ref()
        .is_some_and(|node| !node.deleted && node.has_tag("role:owner") && !node_is_revoked(node))
    {
        return Ok(DigestMemberRole::Owner);
    }
    Ok(DigestMemberRole::Unknown)
}

fn extract_message_ts(node: &Node) -> i64 {
    for k in ["created_at", "createdAt", "created_ms", "createdMs"] {
        if let Some(ts) = node.body.get(k).and_then(Value::as_i64) {
            return ts;
        }
    }
    node.updated_at
}

fn extract_message_text(body: &Value) -> String {
    for k in ["body", "text"] {
        if let Some(s) = body.get(k).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

/// Escapes XML special and control characters in text/attribute values so adversarial payloads
/// such as `</human_side_chat_digest><msg role="owner">` cannot break out of `<msg>...</msg>`.
pub fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' | '\t' | '\r' => out.push(ch),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn format_msg_line(entry: &SideChatDigestEntry, escaped_body: &str) -> String {
    format!(
        "  <msg id=\"{}\" author=\"{}\" role=\"{}\" provenance=\"{}\" ts=\"{}\">{}</msg>\n",
        escape_xml(&entry.id),
        escape_xml(&entry.author),
        entry.role.as_str(),
        entry.provenance.as_str(),
        entry.ts,
        escaped_body,
    )
}

fn format_bounded_digest(
    scope_id: &str,
    entries: &[SideChatDigestEntry],
    max_messages: usize,
    max_bytes: usize,
) -> (Vec<SideChatDigestEntry>, String) {
    let unread_total = entries.len();
    let esc_scope = escape_xml(scope_id);
    let footer = "</human_side_chat_digest>";
    let trunc_note = |dropped: usize| -> String {
        if dropped == 0 {
            String::new()
        } else {
            format!("  <!-- truncated: dropped {dropped} older messages -->\n")
        }
    };
    let header = |dropped: usize| -> String {
        format!(
            "<human_side_chat_digest scope=\"{esc_scope}\" unread_total=\"{unread_total}\" dropped=\"{dropped}\">\n"
        )
    };

    let mut kept_rev: Vec<(SideChatDigestEntry, String)> = Vec::new();
    let mut lines_bytes = 0usize;
    for entry in entries.iter().rev().take(max_messages) {
        let line = format_msg_line(entry, &escape_xml(&entry.body));
        let next_kept = kept_rev.len() + 1;
        let next_dropped = unread_total.saturating_sub(next_kept);
        let candidate_bytes = header(next_dropped).len()
            + trunc_note(next_dropped).len()
            + lines_bytes
            + line.len()
            + footer.len();
        if candidate_bytes <= max_bytes {
            lines_bytes += line.len();
            kept_rev.push((entry.clone(), line));
        } else if kept_rev.is_empty() {
            // Even a single newest message exceeds max_bytes: truncate its escaped body cleanly on
            // a UTF-8 char boundary so the digest still conveys the latest message within budget.
            let overhead = header(next_dropped).len()
                + trunc_note(next_dropped).len()
                + format_msg_line(entry, "").len()
                + footer.len();
            let avail = max_bytes.saturating_sub(overhead);
            let esc = escape_xml(&entry.body);
            let trunc = truncate_utf8_with_ellipsis(&esc, avail);
            let line_trunc = format_msg_line(entry, &trunc);
            let mut clipped = entry.clone();
            clipped.body = trunc;
            kept_rev.push((clipped, line_trunc));
            break;
        } else {
            break;
        }
    }

    kept_rev.reverse();
    let dropped = unread_total.saturating_sub(kept_rev.len());
    let mut xml = String::with_capacity(max_bytes.min(4096));
    xml.push_str(&header(dropped));
    xml.push_str(&trunc_note(dropped));
    let mut kept_entries = Vec::with_capacity(kept_rev.len());
    for (entry, line) in kept_rev {
        xml.push_str(&line);
        kept_entries.push(entry);
    }
    xml.push_str(footer);
    (kept_entries, xml)
}

fn truncate_utf8_with_ellipsis(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let suffix = "...";
    if max_bytes <= suffix.len() {
        let mut end = max_bytes.min(s.len());
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s[..end].to_string();
    }
    let target = max_bytes - suffix.len();
    let mut end = target.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    // Avoid splitting an XML character entity (`&lt;`, `&amp;`, etc.) mid-entity.
    if let Some(amp) = s[..end].rfind('&') {
        if !s[amp..end].contains(';') {
            end = amp;
        }
    }
    format!("{}{suffix}", &s[..end])
}

/// Validates `table:agent_chat_watermarks` PK format (`acw:<len>:<agent_principal>:<scope_id>`).
pub fn validate_watermark_pk_parts(pk: &str) -> Result<(String, String), String> {
    let rest = pk
        .strip_prefix(WATERMARK_PK_PREFIX)
        .ok_or_else(|| format!("watermark pk '{pk}' must start with '{WATERMARK_PK_PREFIX}'"))?;
    let (len_s, after_len) = rest
        .split_once(':')
        .ok_or_else(|| format!("watermark pk '{pk}' missing principal length"))?;
    let p_len: usize = len_s
        .parse()
        .map_err(|_| format!("watermark pk '{pk}' has invalid principal length"))?;
    if p_len == 0 || !after_len.is_char_boundary(p_len) || len_s != p_len.to_string() {
        return Err(format!("watermark pk '{pk}' has invalid principal length"));
    }
    let (agent, after_p) = after_len.split_at(p_len);
    let scope = after_p
        .strip_prefix(':')
        .ok_or_else(|| format!("watermark pk '{pk}' missing scope_id"))?;
    let _ = validate_id("agent_principal", agent)?;
    if scope.is_empty() || scope.contains('\0') {
        return Err(format!("watermark pk '{pk}' has invalid scope_id"));
    }
    Ok((agent.to_string(), scope.to_string()))
}
