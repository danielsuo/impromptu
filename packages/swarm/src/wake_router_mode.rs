//! Per-actor wake subscription mode, sticky opt-out parsing, human-authorship / promoted-task
//! origin checks, and scope normalization helpers extracted from `wake_router.rs`.

pub use crate::chat_digest::{is_people_only_message, is_people_only_value};
use crate::activity::normalize_node_ref;
use crate::actor_bridge::watchdog::ephemeral_for_tasks;
use crate::actors::{is_ephemeral_actor, Actor};
use crate::commit_policy::{
    clamp_provenance, effective_after_event_provenance, node_is_revoked, parse_provenance_field,
    resolve_store_member_human_state,
};
use crate::conversation::{
    is_isolated_branch_node, BODY_FIELD_REPLY_TO, BRANCH_TAG, DIFF_COMMENT_TAG, DIFF_REVIEW_TAG,
    MESSAGE_TAG,
};
use crate::edges::{is_non_post_node, is_valid_plugin_channel_name};
use crate::store_util::{has_tag, read_node};
use crate::task_shepherd::{is_scoped_pm_shepherd_node, ROLE_PM};
use crate::tool_access_wait::{is_brokered_inbox_interaction_node, is_tool_access_request_node};
use crate::edges::workflow::{is_valid_user_channel_name, strip_channel_prefix};
use impromptu_core::StateFn;
use impromptu_core::state::owned_agent_namespace_owner;
use impromptu_core::state::{
    is_human_principal, is_store_principal, CommitProvenance, Handle, Node, StoreEvent,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const PRIMARY_CHANNEL_SCOPE: &str = "channel:main";
const TAG_FEEDBACK: &str = "feedback";
const SOURCE_AUTO_AUDIT: &str = "auto_audit";
const TAG_FLYWHEEL_SOURCE_REPLY: &str = "flywheel_source_reply";
const FEEDBACK_INGEST_PRINCIPAL: &str = "agent:feedback";
const NON_HUMAN_POST_TAGS: &[&str] = &[
    "channel",
    "task",
    "goal",
    "idea",
    "review",
    TAG_FLYWHEEL_SOURCE_REPLY,
    BRANCH_TAG,
    DIFF_COMMENT_TAG,
    DIFF_REVIEW_TAG,
];

/// Per-actor wake subscription mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WakeMode {
    /// Default mode: wake only on direct mentions, explicit `notify`, role/channel-lead routing,
    /// and task/review transitions (never on passive `subscribes` edges).
    #[default]
    MentionsOnly,
    /// Opt-in mode: also wake on `subscribes` edges unless suppressed by sticky opt-out.
    Hybrid,
}

impl WakeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MentionsOnly => "mentions_only",
            Self::Hybrid => "hybrid",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mentions_only" => Ok(Self::MentionsOnly),
            "hybrid" => Ok(Self::Hybrid),
            other => {
                Err(format!("invalid wake_mode '{other}': expected 'mentions_only' or 'hybrid'"))
            }
        }
    }

    pub const fn allows_subscriptions(self) -> bool {
        matches!(self, Self::Hybrid)
    }

    pub(crate) const fn from_mentions_only(mentions_only: bool) -> Self {
        if mentions_only {
            Self::MentionsOnly
        } else {
            Self::Hybrid
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct OptOutSet {
    /// Set when `/meta/opt_out` or `/meta/unsubscribed` is malformed so indirect wakes fail closed.
    pub all: bool,
    pub scopes: BTreeSet<String>,
}

impl OptOutSet {
    pub(crate) fn matches_any(&self, scopes: &[String]) -> bool {
        self.all || (!self.scopes.is_empty() && scopes.iter().any(|s| self.scopes.contains(s)))
    }
}

/// Parses an actor node's effective [`WakeMode`] from `/meta/wake_mode` and `/meta/mentions_only`,
/// returning an error on unknown, wrong-typed, or conflicting values so callers can fail closed.
pub fn parse_actor_wake_mode(
    actor_node: &Node,
    default_mentions_only: bool,
) -> Result<WakeMode, String> {
    let explicit_mode = match actor_node.body.pointer("/meta/wake_mode").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::String(s)) => Some(WakeMode::parse(s)?),
        Some(other) => {
            return Err(format!(
                "invalid /meta/wake_mode on '{}': expected string, got {other}",
                actor_node.id
            ));
        }
    };
    let flag_mode = match actor_node.body.pointer("/meta/mentions_only").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::Bool(b)) => Some(WakeMode::from_mentions_only(*b)),
        Some(other) => {
            return Err(format!(
                "invalid /meta/mentions_only on '{}': expected bool, got {other}",
                actor_node.id
            ));
        }
    };
    match (explicit_mode, flag_mode) {
        (Some(a), Some(b)) if a != b => Err(format!(
            "conflicting /meta/wake_mode ('{}') and /meta/mentions_only ('{}') on '{}'",
            a.as_str(),
            b.as_str(),
            actor_node.id
        )),
        (Some(m), _) | (None, Some(m)) => Ok(m),
        (None, None) => Ok(WakeMode::from_mentions_only(default_mentions_only)),
    }
}

pub(crate) fn actor_opt_outs(node: &Node) -> OptOutSet {
    let mut out = OptOutSet::default();
    for ptr in ["/meta/opt_out", "/meta/unsubscribed"] {
        let Some(val) = node.body.pointer(ptr).filter(|v| !v.is_null()) else {
            continue;
        };
        let Some(arr) = val.as_array() else {
            out.all = true;
            continue;
        };
        for item in arr {
            let Some(raw) = item.as_str() else {
                out.all = true;
                continue;
            };
            if let Some(norm) = normalize_scope(raw) {
                out.scopes.insert(norm);
            }
            // `normalize_scope` folds user-created channels into `channel:main`; keep the real one too.
            let name = strip_channel_prefix(raw.trim().trim_start_matches("node:"));
            if is_valid_user_channel_name(&name) {
                out.scopes.insert(format!("channel:{name}"));
            }
        }
    }
    out
}

pub(crate) fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix))
    .then(|| &s[prefix.len()..])
}

pub(crate) fn is_safe_query_value(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_control() || matches!(c, '&' | '=' | '?' | '%' | ','))
}

pub(crate) fn is_valid_tag_segment(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '/' | '-'))
}

pub(crate) fn normalize_channel_scope(raw: &str) -> Option<String> {
    let s = raw.trim();
    let s = s.strip_prefix("node:").unwrap_or(s).trim();
    let s = strip_prefix_ci(s, "channel:").unwrap_or(s).trim();
    let ch = s.trim_start_matches('#').trim().to_ascii_lowercase();
    if is_valid_plugin_channel_name(&ch) {
        return Some(format!("channel:{ch}"));
    }
    is_valid_tag_segment(&ch).then(|| PRIMARY_CHANNEL_SCOPE.to_string())
}

pub(crate) fn normalize_scope(raw: &str) -> Option<String> {
    let s = raw.trim();
    let s = s.strip_prefix("node:").unwrap_or(s).trim();
    if s.is_empty() {
        return None;
    }
    if s.starts_with('#') || strip_prefix_ci(s, "channel:").is_some() {
        return normalize_channel_scope(s);
    }
    is_safe_query_value(s).then(|| s.to_string())
}

pub(crate) fn scope_edge_dst(scope: &str) -> String {
    if Handle::parse(scope).is_ok() {
        scope.to_string()
    } else {
        format!("node:{scope}")
    }
}

pub(crate) fn body_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn extract_text(body: &Value) -> String {
    let mut parts = Vec::new();
    for key in ["text", "content", "body", "comment", "summary", "title", "description"] {
        if let Some(s) = body.get(key).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                // Preserve first-line leading spaces/tabs so CommonMark indented code blocks
                // at BOF (`    @alice`) remain recognized by `strip_markdown_code`.
                parts.push(s.trim_matches(['\r', '\n']).trim_end());
            }
        }
    }
    parts.join("\n\n")
}

pub(crate) fn summarize_text(text: &str, fallback: &str) -> String {
    let t = text.trim();
    if t.is_empty() {
        return fallback.to_string();
    }
    t.chars().take(160).collect()
}

pub(crate) fn is_automated_feedback_label(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    matches!(low.as_str(), "auto_audit" | "auto-audit" | "audit" | "automated" | "cron")
        || low.starts_with("demo-audit")
        || low.starts_with("demo_audit")
        || low.starts_with("impromptu-demo-audit")
        || low.starts_with("impromptu_demo_audit")
}

pub(crate) fn is_auto_audit_feedback(node: &Node) -> bool {
    node.tags.iter().any(|t| {
        let trimmed = t.trim();
        is_automated_feedback_label(trimmed.strip_prefix("source:").unwrap_or(trimmed))
    }) || node.body.get(SOURCE_AUTO_AUDIT).and_then(Value::as_bool) == Some(true)
        || body_str(&node.body, "source").is_some_and(is_automated_feedback_label)
        || node
            .body
            .pointer("/context/source")
            .and_then(Value::as_str)
            .is_some_and(is_automated_feedback_label)
        || node
            .body
            .pointer("/context/reporter")
            .and_then(Value::as_str)
            .is_some_and(is_automated_feedback_label)
        || node
            .body
            .pointer("/context/check_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

fn is_human_authored_post_base(node: &Node, text: &str) -> bool {
    if node.deleted
        || is_non_post_node(node)
        || is_tool_access_request_node(node)
        || is_brokered_inbox_interaction_node(node)
        || node.id.starts_with("channel:")
        || NON_HUMAN_POST_TAGS.iter().any(|t| has_tag(&node.tags, t))
        || is_auto_audit_feedback(node)
    {
        return false;
    }
    if node
        .body
        .get("source")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(TAG_FLYWHEEL_SOURCE_REPLY))
    {
        return false;
    }
    let is_feedback = has_tag(&node.tags, TAG_FEEDBACK);
    if body_str(&node.body, "author").is_some_and(|a| {
        crate::role_fork::is_non_human_author(a, is_feedback, crate::role_fork::node_bridged(node))
    }) {
        return false;
    }
    let trimmed = text.trim_start();
    !trimmed.starts_with("[task] ")
        && !trimmed.starts_with("[goal] ")
        && !trimmed.starts_with("[flywheel] ")
}

pub(crate) fn is_human_post_node(node: &Node, text: &str, event_version: u64) -> bool {
    if !is_human_authored_post_base(node, text) {
        return false;
    }
    // Standalone `feedback` records rely on `trace.feedback_promoted`; channel-posted `feedback`
    // messages wake the channel lead strictly once on initial creation (`version == 1`) so later
    // async hook/triage/resolution `node.put` writes never re-wake.
    if has_tag(&node.tags, TAG_FEEDBACK)
        && (!has_tag(&node.tags, MESSAGE_TAG) || event_version != 1)
    {
        return false;
    }
    true
}

fn is_human_authored_origin_node(node: &Node) -> bool {
    let text = extract_text(&node.body);
    if !is_human_authored_post_base(node, &text) {
        return false;
    }
    let is_feedback = has_tag(&node.tags, TAG_FEEDBACK);
    let owner_human = is_human_principal(&node.owner);
    if owner_human {
        return true;
    }
    let owner_store = is_store_principal(&node.owner);
    let owner_fb_ingest =
        is_feedback && node.owner.trim().eq_ignore_ascii_case(FEEDBACK_INGEST_PRINCIPAL);
    let author_human = body_str(&node.body, "author").is_some_and(is_human_principal);
    (owner_store || owner_fb_ingest) && (author_human || crate::role_fork::node_bridged(node))
}

/// Resolves the normalized task node ID for a `task.promoted` event from `payload.task_id`,
/// `payload.node_id`, or `ev.target` (supporting both `<task_id>` and `node:<task_id>`).
pub(crate) fn promoted_task_id(ev: &StoreEvent) -> Option<String> {
    for key in ["task_id", "node_id"] {
        if let Some(id) =
            ev.payload.get(key).and_then(Value::as_str).and_then(normalize_node_ref)
        {
            return Some(id);
        }
    }
    normalize_node_ref(&ev.target)
}

/// Builds a concise wake summary for a `task.promoted` event that always includes `task_id`.
pub(crate) fn promoted_task_summary(kind: &str, task_id: &str, text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        format!("{kind}: {task_id}")
    } else if trimmed.contains(task_id) {
        summarize_text(trimmed, task_id)
    } else {
        summarize_text(&format!("{kind}: {task_id} — {trimmed}"), task_id)
    }
}

/// Returns `true` when `task_id` resolves to a live, non-`auto_audit` task that originated from a
/// human-authored message/feedback node (`origin_message_id`, `origin_thread_id`, or `feedback_id`)
/// or, when no explicit origin node is set, has a `human:*` owner.
pub(crate) async fn is_human_originated_promoted_task(
    task_id: &str,
    sf: &StateFn,
) -> Result<bool, String> {
    let Some(task) = read_node(sf, task_id).await?.filter(|n| !n.deleted) else {
        return Ok(false);
    };
    if !has_tag(&task.tags, "task") || is_auto_audit_feedback(&task) {
        return Ok(false);
    }
    let fb_ref = body_str(&task.body, "feedback_id");
    let primary_origin = body_str(&task.body, "origin_message_id")
        .or_else(|| body_str(&task.body, "origin_thread_id"))
        .or(fb_ref);
    if let Some(raw_origin) = primary_origin {
        let Some(origin_id) = normalize_node_ref(raw_origin) else {
            return Ok(false);
        };
        let Some(origin) = read_node(sf, &origin_id).await?.filter(|n| !n.deleted) else {
            return Ok(false);
        };
        if !is_human_authored_origin_node(&origin) {
            return Ok(false);
        }
        if let Some(raw_fb) = fb_ref {
            let Some(fb_id) = normalize_node_ref(raw_fb) else {
                return Ok(false);
            };
            if fb_id != origin_id {
                let Some(fb) = read_node(sf, &fb_id).await?.filter(|n| !n.deleted) else {
                    return Ok(false);
                };
                if is_auto_audit_feedback(&fb) {
                    return Ok(false);
                }
            }
        }
        return Ok(true);
    }
    Ok(is_human_principal(&task.owner))
}

const MAX_LAZY_SCOPE_READS: usize = 4;

const SCOPE_ENTITY_KEYS: &[&str] = &["node_id", "nodeId", "task_id", "taskId", "goal_id", "scope_id"];
const SCOPE_THREAD_KEYS: &[&str] = &["thread_id", "threadId", "parent_id", BODY_FIELD_REPLY_TO];

fn norm_scope_key(raw: &str) -> Option<String> {
    normalize_node_ref(raw).map(|id| id.to_ascii_lowercase())
}

/// Event scope context used to filter ephemeral scope-bound actors during `role:<r>` expansion.
#[derive(Clone, Debug, Default)]
pub(crate) struct RoleScope {
    /// Lowercased normalized scope IDs for case-insensitive matching against `normalize_tag`-lowercased
    /// `ephemeral_for:*` tags.
    pub(crate) direct_ids: BTreeSet<String>,
    /// Exact-case candidate anchor node IDs read lazily (bounded) only when needed.
    pub(crate) lazy_anchors: Vec<String>,
    pub(crate) isolated: bool,
}

impl RoleScope {
    /// Scope bound to a single already-known node/task ID (no lazy root reads required).
    pub(crate) fn for_id(id: &str) -> Self {
        let mut direct_ids = BTreeSet::new();
        if let Some(key) = norm_scope_key(id) {
            direct_ids.insert(key);
        }
        Self { direct_ids, lazy_anchors: Vec::new(), isolated: false }
    }

    /// Builds a [`RoleScope`] from a committed `Node` and its resolved `scopes`.
    pub(crate) fn from_node(node: &Node, scopes: &[String], isolated_branch: bool) -> Self {
        let isolated = isolated_branch || is_isolated_branch_node(node);
        let mut direct_ids = BTreeSet::new();
        let mut lazy_anchors = Vec::new();
        let mut push_anchor = |id: String| {
            if id != node.id && !lazy_anchors.contains(&id) {
                lazy_anchors.push(id);
            }
        };
        if let Some(key) = norm_scope_key(&node.id) {
            direct_ids.insert(key);
        }
        for s in scopes {
            if let Some(id) = normalize_node_ref(s) {
                direct_ids.insert(id.to_ascii_lowercase());
                if !isolated {
                    push_anchor(id);
                }
            }
        }
        if !isolated {
            for key in SCOPE_ENTITY_KEYS {
                if let Some(id) = body_str(&node.body, key).and_then(norm_scope_key) {
                    direct_ids.insert(id);
                }
            }
            for key in SCOPE_THREAD_KEYS {
                if let Some(id) = body_str(&node.body, key).and_then(normalize_node_ref) {
                    direct_ids.insert(id.to_ascii_lowercase());
                    push_anchor(id);
                }
            }
        }
        Self { direct_ids, lazy_anchors, isolated }
    }

    /// Builds a [`RoleScope`] when the target node may already be missing/deleted (e.g. `wait.opened`).
    pub(crate) fn from_node_opt(node: Option<&Node>, fallback_id: &str, scopes: &[String]) -> Self {
        match node {
            Some(n) => Self::from_node(n, scopes, false),
            None => Self::for_id(fallback_id),
        }
    }

    /// Builds a [`RoleScope`] from a custom `StoreEvent` (e.g. `message` emitted by `reply_in_store`).
    pub(crate) fn from_event(ev: &StoreEvent, ref_node_id: &str) -> Self {
        let isolated = ev.payload.get("side_question").and_then(Value::as_bool) == Some(true);
        let mut direct_ids = BTreeSet::new();
        let mut lazy_anchors = Vec::new();
        let mut push_anchor = |id: String| {
            if !lazy_anchors.contains(&id) {
                lazy_anchors.push(id);
            }
        };
        for raw in [ref_node_id, ev.target.as_str()] {
            if let Some(key) = norm_scope_key(raw) {
                direct_ids.insert(key);
            }
        }
        for key in SCOPE_ENTITY_KEYS.iter().chain(SCOPE_THREAD_KEYS).chain(["message_id"].iter()) {
            if let Some(id) = body_str(&ev.payload, key).and_then(norm_scope_key) {
                direct_ids.insert(id);
            }
        }
        if !isolated {
            let mut has_thread_anchor = false;
            for key in SCOPE_THREAD_KEYS {
                if let Some(id) = body_str(&ev.payload, key).and_then(normalize_node_ref) {
                    has_thread_anchor = true;
                    push_anchor(id);
                }
            }
            for key in ["node_id", "nodeId"] {
                if let Some(id) = body_str(&ev.payload, key).and_then(normalize_node_ref) {
                    push_anchor(id);
                }
            }
            if !has_thread_anchor {
                if let Some(id) = body_str(&ev.payload, "message_id").and_then(normalize_node_ref) {
                    push_anchor(id);
                }
                if let Some(id) = normalize_node_ref(ref_node_id) {
                    push_anchor(id);
                }
            }
        }
        Self { direct_ids, lazy_anchors, isolated }
    }
}

/// Returns the non-empty set of bound scope IDs when `node` is an ephemeral scope-bound actor
/// (`is_ephemeral_actor` with `ephemeral_for:*`, `meta.ephemeral_for`, `meta.task_id`, or
/// `meta.scope_id`), or `None` for standing actors and unscoped ephemeral actors.
pub(crate) fn ephemeral_bound_scopes(node: &Node) -> Option<BTreeSet<String>> {
    let actor = Actor::from_node(node, None);
    if !is_ephemeral_actor(&actor) {
        return None;
    }
    let mut bound = BTreeSet::new();
    for tid in ephemeral_for_tasks(&actor) {
        if let Some(key) = norm_scope_key(&tid) {
            bound.insert(key);
        }
    }
    if let Some(raw) = actor.meta.get("scope_id").and_then(Value::as_str) {
        if let Some(key) = norm_scope_key(raw) {
            bound.insert(key);
        }
    }
    (!bound.is_empty()).then_some(bound)
}

async fn resolve_lazy_role_scopes(
    scope: &RoleScope,
    sf: &StateFn,
) -> Result<BTreeSet<String>, String> {
    let mut out = scope.direct_ids.clone();
    if scope.isolated || scope.lazy_anchors.is_empty() {
        return Ok(out);
    }
    let mut visited = BTreeSet::new();
    let mut queue = scope.lazy_anchors.clone();
    let mut reads = 0usize;
    while reads < MAX_LAZY_SCOPE_READS {
        let Some(anchor_id) = queue.first().cloned() else {
            break;
        };
        queue.remove(0);
        if !visited.insert(anchor_id.clone()) {
            continue;
        }
        reads += 1;
        let Some(anchor) = read_node(sf, &anchor_id).await?.filter(|n| !n.deleted) else {
            continue;
        };
        if is_isolated_branch_node(&anchor) {
            return Ok(scope.direct_ids.clone());
        }
        for key in SCOPE_ENTITY_KEYS {
            if let Some(id) = body_str(&anchor.body, key).and_then(norm_scope_key) {
                out.insert(id);
            }
        }
        for key in SCOPE_THREAD_KEYS {
            if let Some(next_id) = body_str(&anchor.body, key).and_then(normalize_node_ref) {
                out.insert(next_id.to_ascii_lowercase());
                if !visited.contains(&next_id) && !queue.contains(&next_id) {
                    queue.push(next_id);
                }
            }
        }
    }
    Ok(out)
}

/// Filters wakeable `role:<r>` actor candidates against `scope`, excluding scoped `pm-*` shepherds
/// and ephemeral scope-bound actors unless one of their bound scopes matches `scope`.
/// Resolves thread-root task/scope IDs lazily only when an ephemeral scope-bound candidate is
/// present and not already matched by `scope.direct_ids`.
pub(crate) async fn filter_role_candidates(
    role: &str,
    nodes: Vec<Node>,
    scope: &RoleScope,
    sf: &StateFn,
) -> Result<Vec<String>, String> {
    let mut matched: Vec<(usize, String)> = Vec::new();
    let mut deferred: Vec<(usize, String, BTreeSet<String>)> = Vec::new();
    for (idx, node) in nodes.into_iter().enumerate() {
        if role == ROLE_PM && is_scoped_pm_shepherd_node(&node) {
            continue;
        }
        match ephemeral_bound_scopes(&node) {
            None => matched.push((idx, node.id)),
            Some(bound) => {
                if bound.iter().any(|b| scope.direct_ids.contains(b)) {
                    matched.push((idx, node.id));
                } else if !scope.isolated && !scope.lazy_anchors.is_empty() {
                    deferred.push((idx, node.id, bound));
                }
            }
        }
    }
    if !deferred.is_empty() {
        let resolved = resolve_lazy_role_scopes(scope, sf).await?;
        for (idx, id, bound) in deferred {
            if bound.iter().any(|b| resolved.contains(b)) {
                matched.push((idx, id));
            }
        }
        matched.sort_by_key(|(idx, _)| *idx);
    }
    Ok(matched.into_iter().map(|(_, id)| id).collect())
}

const FIELD_PROVENANCE: &str = "provenance";
const FIELD_INITIATING_PRINCIPAL: &str = "initiating_principal";

#[derive(Clone, Debug, PartialEq, Eq)]
struct FallbackSubject {
    human: String,
    agent: Option<String>,
    cap_request: bool,
}

impl FallbackSubject {
    fn from_actor(actor: &str) -> Option<Self> {
        let trimmed = actor.trim();
        if is_human_principal(trimmed) {
            Some(Self { human: trimmed.to_string(), agent: None, cap_request: false })
        } else {
            owned_agent_namespace_owner(trimmed).map(|human| Self {
                human,
                agent: Some(trimmed.to_string()),
                cap_request: true,
            })
        }
    }
}

fn push_fallback_subject(subjects: &mut Vec<FallbackSubject>, next: FallbackSubject) {
    if let Some(existing) =
        subjects.iter_mut().find(|s| s.human == next.human && s.agent == next.agent)
    {
        existing.cap_request |= next.cap_request;
    } else {
        subjects.push(next);
    }
}

fn collect_fallback_subjects<'a>(actors: impl IntoIterator<Item = &'a str>) -> Vec<FallbackSubject> {
    let mut subjects = Vec::new();
    for actor in actors {
        if let Some(sub) = FallbackSubject::from_actor(actor) {
            push_fallback_subject(&mut subjects, sub);
        }
    }
    subjects
}

fn extract_initiating_principal(meta: &Value, payload: &Value) -> Option<String> {
    body_str(meta, FIELD_INITIATING_PRINCIPAL)
        .or_else(|| body_str(payload, FIELD_INITIATING_PRINCIPAL))
        .map(str::to_string)
}

/// Per-invocation memoization cache for bounded `table:store_members` provenance and owned-agent
/// actor-node revocation lookups.
#[derive(Debug, Default)]
pub(crate) struct WakeProvenanceCache {
    humans: BTreeMap<String, Option<CommitProvenance>>,
    revoked_agents: BTreeMap<String, bool>,
    roster_empty: bool,
}

impl WakeProvenanceCache {
    async fn resolve_human(&mut self, sf: &StateFn, human: &str) -> Option<CommitProvenance> {
        if self.roster_empty {
            return None;
        }
        if let Some(&cached) = self.humans.get(human) {
            return cached;
        }
        let resolved = match resolve_store_member_human_state(sf, human).await {
            Ok(None) => {
                self.roster_empty = true;
                None
            }
            Ok(Some((_, prov))) => Some(prov),
            Err(_) => Some(CommitProvenance::UntrustedData),
        };
        self.humans.insert(human.to_string(), resolved);
        resolved
    }

    async fn is_agent_revoked(&mut self, sf: &StateFn, agent: &str) -> bool {
        if let Some(&cached) = self.revoked_agents.get(agent) {
            return cached;
        }
        let revoked = match read_node(sf, agent).await {
            Ok(node) => node.as_ref().is_some_and(node_is_revoked),
            Err(_) => true,
        };
        self.revoked_agents.insert(agent.to_string(), revoked);
        revoked
    }
}

/// Downward-clamped `provenance` and optional `initiating_principal` propagated onto
/// `wake.dispatch`, `wake.preview`, and `wake.deliver` payloads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WakeTrust {
    provenance: Option<CommitProvenance>,
    initiating_principal: Option<String>,
    fallback_subjects: Vec<FallbackSubject>,
}

impl WakeTrust {
    /// Extracts explicit provenance and `initiating_principal` for a `store.commit.after`
    /// candidate, deferring `store_members` fallback subjects only when both `meta["provenance"]`
    /// and `ev.payload["provenance"]` are absent.
    pub(crate) fn from_after_event(ev: &StoreEvent, meta: &Value, candidate_actor: &str) -> Self {
        let provenance = effective_after_event_provenance(ev, meta);
        let initiating_principal = extract_initiating_principal(meta, &ev.payload);
        let fallback_subjects = if provenance.is_none() {
            collect_fallback_subjects([ev.actor.as_str(), candidate_actor])
        } else {
            Vec::new()
        };
        Self { provenance, initiating_principal, fallback_subjects }
    }

    /// Extracts explicit provenance and `initiating_principal` for a lifecycle wake signal
    /// (`task.unblocked`, `task.approved`, `review.changes_requested`), deferring a
    /// `store_members` fallback subject only when both `meta` and `payload` omit `provenance`.
    pub(crate) fn from_signal(payload: &Value, meta: &Value, candidate_actor: &str) -> Self {
        let provenance =
            clamp_provenance(parse_provenance_field(meta), parse_provenance_field(payload));
        let initiating_principal = extract_initiating_principal(meta, payload);
        let fallback_subjects = if provenance.is_none() {
            collect_fallback_subjects([candidate_actor])
        } else {
            Vec::new()
        };
        Self { provenance, initiating_principal, fallback_subjects }
    }

    /// Computes top-level `wake.deliver` trust across `head` and all coalesced `items`, taking the
    /// minimum provenance (malformed/non-string including `null` -> `UntrustedData`) and keeping
    /// `initiating_principal` only for a single wake or when every item agrees on the same
    /// non-empty initiator.
    pub(crate) fn from_delivery(head: &Value, coalesced_count: usize, items: &[Value]) -> Self {
        let mut provenance = parse_provenance_field(head);
        for item in items {
            provenance = clamp_provenance(provenance, parse_provenance_field(item));
        }
        let initiating_principal =
            if coalesced_count == 1 || (coalesced_count > 1 && items.len() >= coalesced_count) {
                body_str(head, FIELD_INITIATING_PRINCIPAL)
                    .filter(|first| {
                        items
                            .iter()
                            .all(|item| body_str(item, FIELD_INITIATING_PRINCIPAL) == Some(*first))
                    })
                    .map(str::to_string)
            } else {
                None
            };
        Self { provenance, initiating_principal, fallback_subjects: Vec::new() }
    }

    /// Merges two surviving candidates for the same target, preserving the minimum provenance,
    /// any unresolved fallback subjects, and `initiating_principal` only when both agree.
    pub(crate) fn merge(mut self, other: Self) -> Self {
        self.provenance = clamp_provenance(self.provenance, other.provenance);
        if self.initiating_principal != other.initiating_principal {
            self.initiating_principal = None;
        }
        if self.provenance == Some(CommitProvenance::UntrustedData) {
            self.fallback_subjects.clear();
        } else {
            for sub in other.fallback_subjects {
                push_fallback_subject(&mut self.fallback_subjects, sub);
            }
        }
        self
    }

    /// Lazily resolves any deferred `store_members` fallback subjects for an emitted candidate,
    /// clamping `agent:<owner>--*` to `min(ctrl, Request)` and revoked actors or read errors to
    /// `UntrustedData`.
    pub(crate) async fn resolve(&mut self, sf: &StateFn, cache: &mut WakeProvenanceCache) {
        if self.fallback_subjects.is_empty() {
            return;
        }
        let subjects = std::mem::take(&mut self.fallback_subjects);
        for sub in subjects {
            if self.provenance == Some(CommitProvenance::UntrustedData) {
                break;
            }
            let Some(human_prov) = cache.resolve_human(sf, &sub.human).await else {
                continue;
            };
            let mut effective =
                if sub.cap_request { human_prov.min(CommitProvenance::Request) } else { human_prov };
            if human_prov != CommitProvenance::UntrustedData {
                if let Some(ref agent) = sub.agent {
                    if cache.is_agent_revoked(sf, agent).await {
                        effective = CommitProvenance::UntrustedData;
                    }
                }
            }
            self.provenance = clamp_provenance(self.provenance, Some(effective));
        }
    }

    /// Writes `provenance` and `initiating_principal` into `obj`, omitting absent fields.
    pub(crate) fn stamp_into(&self, obj: &mut Map<String, Value>) {
        if let Some(prov) = self.provenance {
            obj.insert(FIELD_PROVENANCE.into(), Value::String(prov.as_str().to_string()));
        }
        if let Some(ref init) = self.initiating_principal {
            obj.insert(FIELD_INITIATING_PRINCIPAL.into(), Value::String(init.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn mk_node(id: &str, tags: &[&str], body: Value) -> Node {
        Node {
            id: id.into(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: "agent:lead".into(),
            body,
            version: 1,
            updated_at: 1,
            deleted: false,
        }
    }

    fn counting_state_fn(nodes: BTreeMap<String, Node>) -> (StateFn, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let reads_c = Arc::clone(&reads);
        let sf: StateFn = Arc::new(move |key: String| {
            let nodes = nodes.clone();
            let reads_c = Arc::clone(&reads_c);
            Box::pin(async move {
                reads_c.fetch_add(1, Ordering::SeqCst);
                let id = key.strip_prefix("node:").unwrap_or(&key);
                Ok(nodes.get(id).map(|n| serde_json::to_value(n).unwrap()))
            })
        });
        (sf, reads)
    }

    #[tokio::test]
    async fn filter_role_candidates_resolves_thread_roots_lazily_only_when_needed() {
        let standing = mk_node(
            "agent:worker-standing",
            &["actor", "agent", "role:worker"],
            json!({ "meta": { "task_id": "task-b" } }),
        );
        let unscoped = mk_node(
            "agent:worker-unscoped",
            &["actor", "agent", "role:worker", "ephemeral"],
            json!({}),
        );
        let scoped_a = mk_node(
            "agent:worker-a",
            &["actor", "agent", "role:worker", "ephemeral", "ephemeral_for:task-a"],
            json!({}),
        );
        let scoped_b = mk_node(
            "agent:worker-b",
            &["actor", "agent", "role:worker", "ephemeral", "ephemeral_for:task-b"],
            json!({}),
        );
        let root_a = mk_node(
            "thread-task-a",
            &["message"],
            json!({ "node_id": "task-a", "thread_id": "thread-task-a" }),
        );
        let reply = mk_node("msg-1", &["message"], json!({ "thread_id": "thread-task-a" }));
        let scope = RoleScope::from_node(&reply, &["msg-1".into(), "thread-task-a".into()], false);

        // 1. Standing + unscoped candidates perform 0 Store reads.
        let (sf, reads) = counting_state_fn(BTreeMap::from([(root_a.id.clone(), root_a.clone())]));
        let got = filter_role_candidates("worker", vec![standing.clone(), unscoped.clone()], &scope, &sf)
            .await
            .unwrap();
        assert_eq!(got, vec!["agent:worker-standing", "agent:worker-unscoped"]);
        assert_eq!(reads.load(Ordering::SeqCst), 0);

        // 2. Direct task-a match performs 0 Store reads.
        let direct_scope = RoleScope::for_id("task-a");
        let got = filter_role_candidates("worker", vec![scoped_a.clone()], &direct_scope, &sf)
            .await
            .unwrap();
        assert_eq!(got, vec!["agent:worker-a"]);
        assert_eq!(reads.load(Ordering::SeqCst), 0);

        // 3. Unscoped expansion performs 0 Store reads and excludes scoped ephemeral candidates.
        let got = filter_role_candidates(
            "worker",
            vec![standing.clone(), scoped_a.clone(), scoped_b.clone()],
            &RoleScope::default(),
            &sf,
        )
        .await
        .unwrap();
        assert_eq!(got, vec!["agent:worker-standing"]);
        assert_eq!(reads.load(Ordering::SeqCst), 0);

        // 4. Reply omitting `node_id` lazily reads `thread-task-a` once to match `worker-a` and exclude `worker-b`.
        let got = filter_role_candidates("worker", vec![scoped_a, scoped_b], &scope, &sf)
            .await
            .unwrap();
        assert_eq!(got, vec!["agent:worker-a"]);
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn finalize_candidates_keeps_min_provenance_and_unanimous_initiator_on_merge() {
        use crate::wake_router::{
            CandidateCtx, CandidateOrigin, WakeDelivery, WakeRouter, EVENT_WAKE_DISPATCH,
        };

        let lead = mk_node(
            "agent:lead",
            &["actor", "agent", "role:lead"],
            json!({ "status": "online" }),
        );
        let lead_val = serde_json::to_value(&lead).unwrap();
        let member_reads = Arc::new(AtomicUsize::new(0));
        let member_reads_c = Arc::clone(&member_reads);
        let sf: StateFn = Arc::new(move |key: String| {
            let lead_val = lead_val.clone();
            let member_reads_c = Arc::clone(&member_reads_c);
            Box::pin(async move {
                match key.as_str() {
                    "node:agent:lead" => Ok(Some(lead_val)),
                    "table:store_members?pk=human%3Aguest" => {
                        member_reads_c.fetch_add(1, Ordering::SeqCst);
                        Ok(Some(json!({ "role": "guest", "status": "active" })))
                    }
                    _ if key.starts_with("table:store_members") => {
                        member_reads_c.fetch_add(1, Ordering::SeqCst);
                        Ok(None)
                    }
                    _ => Ok(None),
                }
            })
        });
        let router = WakeRouter::default();
        let scopes = ["t-1".to_string()];
        let mk_cand = |actor: &str,
                       seq: u64,
                       reason: &str,
                       origin: CandidateOrigin,
                       delivery: WakeDelivery,
                       trust: WakeTrust| {
            let ctx = CandidateCtx {
                scopes: &scopes,
                node_id: "m-1",
                actor,
                source_seq: seq,
                summary: "ping",
                urgent: false,
            };
            let mut c = ctx.build("agent:lead".into(), reason, origin, delivery, false);
            c.trust = trust;
            c
        };

        // 1. Later higher-precedence `Request` wake must not overwrite earlier `UntrustedData`.
        let earlier = mk_cand(
            "human:guest",
            1,
            "role:lead",
            CandidateOrigin::RoleBroadcast,
            WakeDelivery::Preview,
            WakeTrust {
                provenance: Some(CommitProvenance::UntrustedData),
                initiating_principal: Some("human:guest".into()),
                fallback_subjects: Vec::new(),
            },
        );
        let later = mk_cand(
            "human:bob",
            1,
            "mention",
            CandidateOrigin::Direct,
            WakeDelivery::Wake,
            WakeTrust {
                provenance: Some(CommitProvenance::Request),
                initiating_principal: Some("human:bob".into()),
                fallback_subjects: Vec::new(),
            },
        );
        let out = router.finalize_candidates(vec![earlier, later], &sf).await.unwrap();
        assert_eq!(out.emit.len(), 1);
        assert_eq!(out.emit[0].kind, EVENT_WAKE_DISPATCH);
        assert_eq!(out.emit[0].payload["reason"], json!("mention"));
        assert_eq!(out.emit[0].payload["provenance"], json!("untrusted_data"));
        assert!(out.emit[0].payload.get("initiating_principal").is_none());
        assert_eq!(member_reads.load(Ordering::SeqCst), 0);

        // 2. Later lower-precedence `Request` still clamps earlier `Directive` winner,
        //    and matching initiators survive.
        let win = mk_cand(
            "human:alice",
            2,
            "mention",
            CandidateOrigin::Direct,
            WakeDelivery::Wake,
            WakeTrust {
                provenance: Some(CommitProvenance::Directive),
                initiating_principal: Some("human:alice".into()),
                fallback_subjects: Vec::new(),
            },
        );
        let low = mk_cand(
            "human:alice",
            2,
            "role:lead",
            CandidateOrigin::RoleBroadcast,
            WakeDelivery::Preview,
            WakeTrust {
                provenance: Some(CommitProvenance::Request),
                initiating_principal: Some("human:alice".into()),
                fallback_subjects: Vec::new(),
            },
        );
        let out = router.finalize_candidates(vec![win, low], &sf).await.unwrap();
        assert_eq!(out.emit[0].payload["reason"], json!("mention"));
        assert_eq!(out.emit[0].payload["provenance"], json!("request"));
        assert_eq!(out.emit[0].payload["initiating_principal"], json!("human:alice"));

        // 3. Deferred fallback subject on an earlier unstamped candidate still clamps a later
        //    explicit `Request` winner once resolved.
        let deferred = mk_cand(
            "human:guest",
            3,
            "role:lead",
            CandidateOrigin::RoleBroadcast,
            WakeDelivery::Preview,
            WakeTrust::from_signal(&json!({}), &json!({}), "human:guest"),
        );
        let explicit = mk_cand(
            "human:bob",
            3,
            "mention",
            CandidateOrigin::Direct,
            WakeDelivery::Wake,
            WakeTrust::from_signal(
                &json!({ "provenance": "request", "initiating_principal": "human:bob" }),
                &json!({}),
                "human:bob",
            ),
        );
        let out = router.finalize_candidates(vec![deferred, explicit], &sf).await.unwrap();
        assert_eq!(out.emit[0].payload["provenance"], json!("untrusted_data"));
        assert!(out.emit[0].payload.get("initiating_principal").is_none());
        assert_eq!(member_reads.load(Ordering::SeqCst), 1);

        // 4. Filtered-out `Subscription` candidate (mentions_only) does not taint winner or read.
        member_reads.store(0, Ordering::SeqCst);
        let dropped = mk_cand(
            "human:guest",
            4,
            "subscription",
            CandidateOrigin::Subscription,
            WakeDelivery::Wake,
            WakeTrust::from_signal(&json!({}), &json!({}), "human:guest"),
        );
        let kept = mk_cand(
            "human:bob",
            4,
            "mention",
            CandidateOrigin::Direct,
            WakeDelivery::Wake,
            WakeTrust::from_signal(&json!({ "provenance": "request" }), &json!({}), "human:bob"),
        );
        let out = router.finalize_candidates(vec![dropped, kept], &sf).await.unwrap();
        assert_eq!(out.emit[0].payload["provenance"], json!("request"));
        assert_eq!(member_reads.load(Ordering::SeqCst), 0);

        // 5. `from_delivery` clamps against `head` itself and refuses to attribute truncated
        //    coalesced batches, while honoring `coalesced_count == 1` with empty `items`.
        let head_lower = WakeTrust::from_delivery(
            &json!({ "provenance": "untrusted_data", "initiating_principal": "human:guest" }),
            2,
            &[
                json!({ "provenance": "request", "initiating_principal": "human:bob" }),
                json!({ "provenance": "directive", "initiating_principal": "human:bob" }),
            ],
        );
        assert_eq!(head_lower.provenance, Some(CommitProvenance::UntrustedData));
        assert_eq!(head_lower.initiating_principal, None);

        let truncated = WakeTrust::from_delivery(
            &json!({ "provenance": "request", "initiating_principal": "human:alice" }),
            3,
            &[
                json!({ "provenance": "request", "initiating_principal": "human:alice" }),
                json!({ "provenance": "request", "initiating_principal": "human:alice" }),
            ],
        );
        assert_eq!(truncated.provenance, Some(CommitProvenance::Request));
        assert_eq!(truncated.initiating_principal, None);

        let single_empty = WakeTrust::from_delivery(
            &json!({ "provenance": "directive", "initiating_principal": "human:alice" }),
            1,
            &[],
        );
        assert_eq!(single_empty.provenance, Some(CommitProvenance::Directive));
        assert_eq!(single_empty.initiating_principal.as_deref(), Some("human:alice"));

        // 6. Once `store_members` proves empty/absent, later subjects in the same invocation skip
        //    redundant `store_members` reads.
        member_reads.store(0, Ordering::SeqCst);
        let mut cache = WakeProvenanceCache::default();
        let mut two_humans = WakeTrust {
            provenance: None,
            initiating_principal: None,
            fallback_subjects: collect_fallback_subjects(["human:alice", "human:bob"]),
        };
        two_humans.resolve(&sf, &mut cache).await;
        assert_eq!(two_humans.provenance, None);
        assert_eq!(member_reads.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn m2_2a27_wake_trust_revocation_dedup_memoization_and_errors() {
        use crate::wake_router::{CandidateCtx, CandidateOrigin, WakeDelivery, WakeRouter};
        use std::sync::Mutex;

        const REVOCATION_TAGS: [&str; 8] = [
            "disabled",
            "status:suspended",
            "role:revoked",
            "rbac:denied",
            " DISABLED ",
            "STATUS:SUSPENDED",
            " Role:Revoked ",
            "\tRBAC:DENIED\n",
        ];

        // 1. Deduplication keys on (human, trimmed agent).
        assert_eq!(collect_fallback_subjects(["agent:alice--bot", " agent:alice--bot "]).len(), 1);
        assert_eq!(collect_fallback_subjects(["agent:alice--ok", "agent:alice--rev"]).len(), 2);
        assert_eq!(collect_fallback_subjects(["human:alice", "agent:alice--rev"]).len(), 2);
        let merged_pair = WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--ok")
            .merge(WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--rev"));
        assert_eq!(merged_pair.fallback_subjects.len(), 2);

        type StateEntries = BTreeMap<String, Result<Option<Value>, String>>;
        let entries: Arc<Mutex<StateEntries>> = Arc::new(Mutex::new(BTreeMap::new()));
        let reads: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let entries_c = Arc::clone(&entries);
        let reads_c = Arc::clone(&reads);
        let sf: StateFn = Arc::new(move |key: String| {
            reads_c.lock().unwrap().push(key.clone());
            let res = entries_c.lock().unwrap().get(&key).cloned().unwrap_or(Ok(None));
            Box::pin(async move { res })
        });
        let count_key = |k: &str| reads.lock().unwrap().iter().filter(|r| r.as_str() == k).count();
        let seed_populated = |map: &mut BTreeMap<String, Result<Option<Value>, String>>| {
            map.clear();
            map.insert(
                "table:store_members?limit=1".into(),
                Ok(Some(json!([{ "principal": "human:alice", "role": "owner", "status": "active" }]))),
            );
            for (pk, role, status) in [
                ("human%3Aalice", "owner", "active"),
                ("human%3Acarol", "admin", "active"),
                ("human%3Abob", "member", "active"),
                ("human%3Aguest", "guest", "active"),
                ("human%3Asusp", "owner", "suspended"),
                ("human%3Arev", "member", "revoked"),
                ("human%3Aowner", "owner", "active"),
            ] {
                map.insert(
                    format!("table:store_members?pk={pk}"),
                    Ok(Some(json!({ "role": role, "status": status }))),
                );
            }
        };
        let mk_ev = |actor: &str| StoreEvent {
            seq: 10,
            kind: "wait.opened".into(),
            actor: actor.into(),
            target: "t-1".into(),
            payload: json!({}),
            created_at: 1,
            client_op_id: None,
        };

        // 2. Absent and empty store_members (SingleUser): 0 node reads.
        for empty_array in [false, true] {
            {
                let mut map = entries.lock().unwrap();
                map.clear();
                if empty_array {
                    map.insert("table:store_members?limit=1".into(), Ok(Some(json!([]))));
                }
                map.insert("node:human:alice".into(), Err("must not read".into()));
                map.insert("node:agent:alice--bot".into(), Err("must not read".into()));
            }
            reads.lock().unwrap().clear();
            let mut cache = WakeProvenanceCache::default();
            let mut t = WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--bot");
            t.resolve(&sf, &mut cache).await;
            assert_eq!(t.provenance, None);
            assert!(cache.roster_empty);
            assert!(reads.lock().unwrap().iter().all(|k| !k.starts_with("node:")));
        }

        // 3. Owned-agent revocation across all 4 canonical + 4 raw unnormalized tags, plus
        //    absent, null, unrevoked, and deleted: true controls.
        for tag in REVOCATION_TAGS {
            {
                let mut map = entries.lock().unwrap();
                seed_populated(&mut map);
                let rev = mk_node("agent:alice--bot", &["actor", "agent", tag], json!({}));
                map.insert(
                    "node:agent:alice--bot".into(),
                    Ok(Some(serde_json::to_value(rev).unwrap())),
                );
            }
            let mut cache = WakeProvenanceCache::default();
            let mut t = WakeTrust::from_signal(&json!({}), &json!({}), " agent:alice--bot ");
            t.resolve(&sf, &mut cache).await;
            assert_eq!(t.provenance, Some(CommitProvenance::UntrustedData), "tag={tag:?}");
            assert!(!cache.roster_empty);
        }
        let mut deleted_bot = mk_node(
            "agent:alice--bot",
            &["actor", "agent", "disabled", "status:suspended", "role:revoked", "rbac:denied"],
            json!({}),
        );
        deleted_bot.deleted = true;
        let ok_bot = mk_node("agent:alice--bot", &["actor", "agent"], json!({}));
        for (label, val) in [
            ("absent", None),
            ("null", Some(Value::Null)),
            ("unrevoked", Some(serde_json::to_value(ok_bot).unwrap())),
            ("deleted", Some(serde_json::to_value(deleted_bot).unwrap())),
        ] {
            {
                let mut map = entries.lock().unwrap();
                seed_populated(&mut map);
                map.insert("node:agent:alice--bot".into(), Ok(val));
            }
            let mut cache = WakeProvenanceCache::default();
            let mut t = WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--bot");
            t.resolve(&sf, &mut cache).await;
            assert_eq!(t.provenance, Some(CommitProvenance::Request), "{label}");
        }

        // 4. Same-controller multi-agent dedup, merge, and short-circuiting.
        {
            let mut map = entries.lock().unwrap();
            seed_populated(&mut map);
            let rev = mk_node("agent:alice--rev", &["actor", "agent", " ROLE:REVOKED "], json!({}));
            let ok = mk_node("agent:alice--ok", &["actor", "agent"], json!({}));
            map.insert("node:agent:alice--rev".into(), Ok(Some(serde_json::to_value(rev).unwrap())));
            map.insert("node:agent:alice--ok".into(), Ok(Some(serde_json::to_value(ok).unwrap())));
        }
        reads.lock().unwrap().clear();
        let mut cache = WakeProvenanceCache::default();
        let mut t =
            WakeTrust::from_after_event(&mk_ev("agent:alice--ok"), &json!({}), "agent:alice--rev");
        t.resolve(&sf, &mut cache).await;
        assert_eq!(t.provenance, Some(CommitProvenance::UntrustedData));
        assert_eq!(count_key("table:store_members?pk=human%3Aalice"), 1);
        assert_eq!(count_key("node:human:alice"), 1);
        assert_eq!(count_key("node:agent:alice--ok"), 1);
        assert_eq!(count_key("node:agent:alice--rev"), 1);

        // Reverse order short-circuits before reading node:agent:alice--ok.
        reads.lock().unwrap().clear();
        let mut cache = WakeProvenanceCache::default();
        let mut t_rev =
            WakeTrust::from_after_event(&mk_ev("agent:alice--rev"), &json!({}), "agent:alice--ok");
        t_rev.resolve(&sf, &mut cache).await;
        assert_eq!(t_rev.provenance, Some(CommitProvenance::UntrustedData));
        assert_eq!(count_key("node:agent:alice--rev"), 1);
        assert_eq!(count_key("node:agent:alice--ok"), 0);

        // WakeTrust::merge: (ok + rev), (human:alice + rev), and (explicit request + rev).
        for mut merged in [
            WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--ok")
                .merge(WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--rev")),
            WakeTrust::from_signal(&json!({}), &json!({}), "human:alice")
                .merge(WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--rev")),
            WakeTrust::from_signal(&json!({ "provenance": "request" }), &json!({}), "human:bob")
                .merge(WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--rev")),
        ] {
            let mut cache = WakeProvenanceCache::default();
            merged.resolve(&sf, &mut cache).await;
            assert_eq!(merged.provenance, Some(CommitProvenance::UntrustedData));
        }

        // Revoked controller human:alice clamps agent:alice--ok without reading node:agent:alice--ok.
        {
            let mut map = entries.lock().unwrap();
            seed_populated(&mut map);
            let rev_alice = mk_node("human:alice", &["actor", "human", " DISABLED "], json!({}));
            map.insert(
                "node:human:alice".into(),
                Ok(Some(serde_json::to_value(rev_alice).unwrap())),
            );
            map.insert("node:agent:alice--ok".into(), Err("must not read".into()));
        }
        reads.lock().unwrap().clear();
        let mut cache = WakeProvenanceCache::default();
        let mut t = WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--ok");
        t.resolve(&sf, &mut cache).await;
        assert_eq!(t.provenance, Some(CommitProvenance::UntrustedData));
        assert!(!cache.roster_empty);
        assert_eq!(count_key("node:human:alice"), 1);
        assert_eq!(count_key("node:agent:alice--ok"), 0);

        // 5. Read/decode errors on node:<h> and node:<agent> fail closed to UntrustedData,
        //    keep roster_empty == false, and memoize per WakeProvenanceCache.
        let mk_faults = |id: &str| {
            [
                Err(format!("boom {id}")),
                Ok(Some(json!("bad-node"))),
                Ok(Some(json!([]))),
                Ok(Some(json!({ "id": id }))),
                Ok(Some(json!({
                    "id": id,
                    "tags": "disabled",
                    "owner": "store",
                    "body": {},
                    "version": 1,
                    "updated_at": 1,
                }))),
            ]
        };
        for fault in mk_faults("human:alice") {
            {
                let mut map = entries.lock().unwrap();
                seed_populated(&mut map);
                map.insert("node:human:alice".into(), fault.clone());
                map.insert("node:agent:alice--ok".into(), Err("must not read".into()));
            }
            reads.lock().unwrap().clear();
            let mut cache = WakeProvenanceCache::default();
            let mut t = WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--ok");
            t.resolve(&sf, &mut cache).await;
            assert_eq!(t.provenance, Some(CommitProvenance::UntrustedData), "{fault:?}");
            assert!(!cache.roster_empty, "{fault:?}");
            assert_eq!(count_key("node:agent:alice--ok"), 0);

            let mut bob = WakeTrust::from_signal(&json!({}), &json!({}), "human:bob");
            bob.resolve(&sf, &mut cache).await;
            assert_eq!(bob.provenance, Some(CommitProvenance::Request), "{fault:?}");
        }
        for fault in mk_faults("agent:alice--bot") {
            {
                let mut map = entries.lock().unwrap();
                seed_populated(&mut map);
                map.insert("node:agent:alice--bot".into(), fault.clone());
            }
            reads.lock().unwrap().clear();
            let mut cache = WakeProvenanceCache::default();
            for _ in 0..2 {
                let mut t = WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--bot");
                t.resolve(&sf, &mut cache).await;
                assert_eq!(t.provenance, Some(CommitProvenance::UntrustedData), "{fault:?}");
            }
            assert!(!cache.roster_empty, "{fault:?}");
            assert_eq!(count_key("node:agent:alice--bot"), 1);

            let mut ok = WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--ok");
            ok.resolve(&sf, &mut cache).await;
            assert_eq!(ok.provenance, Some(CommitProvenance::Request), "{fault:?}");
            assert_eq!(count_key("table:store_members?pk=human%3Aalice"), 1);
            assert_eq!(count_key("node:human:alice"), 1);

            let mut bob = WakeTrust::from_signal(&json!({}), &json!({}), "human:bob");
            bob.resolve(&sf, &mut cache).await;
            assert_eq!(bob.provenance, Some(CommitProvenance::Request), "{fault:?}");
        }

        // 6. finalize_candidates merges same-controller owned agents and preserves roster_empty ==
        //    false across distinct targets when node:<h> errors.
        {
            let mut map = entries.lock().unwrap();
            seed_populated(&mut map);
            for hid in ["human:h1", "human:h2", "human:h3"] {
                let h = mk_node(hid, &["actor", "human"], json!({ "status": "online" }));
                map.insert(format!("node:{hid}"), Ok(Some(serde_json::to_value(h).unwrap())));
            }
            let rev = mk_node("agent:alice--rev", &["actor", "agent", "disabled"], json!({}));
            map.insert("node:agent:alice--rev".into(), Ok(Some(serde_json::to_value(rev).unwrap())));
            map.insert("node:human:carol".into(), Err("carol node boom".into()));
        }
        let scopes = ["t-1".to_string()];
        let mk_cand = |target: &str, actor: &str, origin: CandidateOrigin| {
            let ctx = CandidateCtx {
                scopes: &scopes,
                node_id: "m-1",
                actor,
                source_seq: 1,
                summary: "ping",
                urgent: false,
            };
            let mut c = ctx.build(target.into(), "mention", origin, WakeDelivery::Wake, false);
            c.trust = WakeTrust::from_signal(&json!({}), &json!({}), actor);
            c
        };
        let out = WakeRouter::default()
            .finalize_candidates(
                vec![
                    mk_cand("human:h1", "agent:alice--ok", CandidateOrigin::Direct),
                    mk_cand("human:h1", "agent:alice--rev", CandidateOrigin::RoleBroadcast),
                    mk_cand("human:h2", "human:carol", CandidateOrigin::Direct),
                    mk_cand("human:h3", "human:bob", CandidateOrigin::Direct),
                ],
                &sf,
            )
            .await
            .unwrap();
        let by_target: BTreeMap<String, Option<Value>> = out
            .emit
            .iter()
            .map(|e| {
                (
                    e.payload["target"].as_str().unwrap().to_string(),
                    e.payload.get("provenance").cloned(),
                )
            })
            .collect();
        assert_eq!(by_target.get("human:h1"), Some(&Some(json!("untrusted_data"))));
        assert_eq!(by_target.get("human:h2"), Some(&Some(json!("untrusted_data"))));
        assert_eq!(by_target.get("human:h3"), Some(&Some(json!("request"))));

        // 7. Fanout memoization (<= 1 read per WakeProvenanceCache) and 0 node reads for
        //    already-untrusted, unlisted, default human, unprefixed agent, store, and stamped.
        {
            let mut map = entries.lock().unwrap();
            seed_populated(&mut map);
        }
        reads.lock().unwrap().clear();
        let mut cache = WakeProvenanceCache::default();
        for _ in 0..3 {
            let mut t = WakeTrust::from_signal(&json!({}), &json!({}), "agent:alice--bot");
            t.resolve(&sf, &mut cache).await;
            assert_eq!(t.provenance, Some(CommitProvenance::Request));
        }
        assert_eq!(count_key("table:store_members?pk=human%3Aalice"), 1);
        assert_eq!(count_key("node:human:alice"), 1);
        assert_eq!(count_key("node:agent:alice--bot"), 1);

        let untrusted_actors = [
            "human:guest",
            "human:susp",
            "human:rev",
            "human:stranger",
            "human:OWNER",
            "agent:guest--bot",
            "agent:susp--bot",
            "agent:rev--bot",
            "agent:stranger--bot",
        ];
        {
            let mut map = entries.lock().unwrap();
            seed_populated(&mut map);
            for a in untrusted_actors.iter().copied().chain(["agent:w1", "store"]) {
                map.insert(format!("node:{a}"), Err("must not read".into()));
            }
        }
        for actor in untrusted_actors {
            reads.lock().unwrap().clear();
            let mut cache = WakeProvenanceCache::default();
            let mut t = WakeTrust::from_signal(&json!({}), &json!({}), actor);
            t.resolve(&sf, &mut cache).await;
            assert_eq!(t.provenance, Some(CommitProvenance::UntrustedData), "{actor}");
            assert!(
                reads.lock().unwrap().iter().all(|k| !k.starts_with("node:")),
                "{actor}: {:?}",
                *reads.lock().unwrap()
            );
        }
        for actor in ["agent:w1", "store"] {
            reads.lock().unwrap().clear();
            let mut cache = WakeProvenanceCache::default();
            let mut t = WakeTrust::from_signal(&json!({}), &json!({}), actor);
            t.resolve(&sf, &mut cache).await;
            assert_eq!(t.provenance, None, "{actor}");
            assert!(reads.lock().unwrap().is_empty(), "{actor}");
        }
        reads.lock().unwrap().clear();
        let mut cache = WakeProvenanceCache::default();
        let mut stamped =
            WakeTrust::from_signal(&json!({}), &json!({ "provenance": "request" }), "agent:alice--bot");
        stamped.resolve(&sf, &mut cache).await;
        assert_eq!(stamped.provenance, Some(CommitProvenance::Request));
        assert!(reads.lock().unwrap().is_empty());
    }
}
