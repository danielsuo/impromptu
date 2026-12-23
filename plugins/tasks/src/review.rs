//! Single-owner typed task review workflow (`review_task_in_store`, `check_not_self_approver`,
//! [`ReviewGraphNode`], [`ApprovesEdge`], [`RequestsChangesEdge`], [`AboutEdge`]).

use crate::dag::format_commit_err;
use crate::engine::{get_live_task_node_in_store, node_to_task};
use crate::schema::{
    resolve_task_actor_handle, AboutEdge, ApprovesEdge, RequestsChangesEdge, ReviewGraphNode,
    ReviewVerdict,
};
use crate::types::{
    clean_multiline, status_of_node, TaskStatus, TaskView, EDGE_KIND_ABOUT, EDGE_KIND_APPROVES,
    EDGE_KIND_ASSIGNED_TO, EDGE_KIND_CLAIMS, EDGE_KIND_REPLIES_TO, EDGE_KIND_REQUESTS_CHANGES,
    EDGE_KIND_WORKING_ON, EVENT_TASK_APPROVED, EVENT_TASK_UPDATED, TAG_PREFIX_CHANNEL,
    TAG_PREFIX_STATUS, TAG_REVIEW,
};
use impromptu_store::backend::{next_node_id, normalize_tag};
use impromptu_store::{
    normalize_tags, Caller, CommitError, CommitOp, Edge, Handle, Node, Precondition, Store,
    StoreRead, StoreReadResult,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Canonical single-pass review quorum default (`1/1`) when `required_approvals` is omitted.
pub const DEFAULT_REQUIRED_APPROVALS: u32 = 1;
pub const MAX_REVIEW_COMMENT_CHARS: usize = 16_384;
pub const TAG_PREFIX_DEFECT: &str = "defect:";
pub const TAG_DEFECT_ROLLUP: &str = "defect_rollup";
pub const DEFECT_ROLLUP_NODE_PREFIX: &str = "swarm:defect_rollup:";
pub const EVENT_REVIEW_DEFECT_RECORDED: &str = "review.defect_recorded";
pub const EVENT_REVIEW_SHIFT_LEFT: &str = "review.shift_left";
pub const DEFAULT_SHIFT_LEFT_THRESHOLD: usize = 2;
pub const DEFAULT_SHIFT_LEFT_WINDOW_MS: i64 = 14 * 24 * 60 * 60 * 1_000;
const DEFECT_ROLLUP_MAX_RETRIES: usize = 64;
const DEFECT_ROLLUP_TAG_PAGE_SIZE: usize = 200;
const DEFECT_ROLLUP_MAX_SAMPLE_IDS: usize = 32;
const DEFECT_ROLLUP_SNAPSHOT_CHUNK: usize = 64;
const TAG_MESSAGE: &str = "message";
const EVENT_MESSAGE: &str = "message";
const EDGE_KIND_AWAITS: &str = "awaits";
pub(crate) const TAG_PREFIX_WAITING: &str = "waiting:";
const WAITING_ROLE_REVIEWER: &str = "waiting:role:reviewer";
const EVENT_WAIT_OPENED: &str = "wait.opened";
const EVENT_WAIT_RESOLVED: &str = "wait.resolved";
const WAIT_REASON_CLOSED: &str = "closed";
const WAIT_REASON_REVIEWED: &str = "reviewed";
const WAIT_REASON_CHANGES_REQUESTED: &str = "changes_requested";
const ATTENTION_CLEAR_ON_NO_HUMAN: &[&str] =
    &["attention:decision", "attention:review", "attention:triage"];
const ATTENTION_STALLED_TAG: &str = "attention:stalled";
const CHANNEL_POLICY_FUNC: &str = "channel_policy";

/// Closed taxonomy of recurring review-rejection defect classes for shift-left automation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DefectClass {
    Correctness,
    Safety,
    Boundary,
    MissingTest,
    SpecGap,
    Hygiene,
    Scope,
    Concurrency,
    DocDrift,
    Performance,
    OssPurity,
    Other,
}

impl DefectClass {
    pub const ALL: &'static [Self] = &[
        Self::Correctness,
        Self::Safety,
        Self::Boundary,
        Self::MissingTest,
        Self::SpecGap,
        Self::Hygiene,
        Self::Scope,
        Self::Concurrency,
        Self::DocDrift,
        Self::Performance,
        Self::OssPurity,
        Self::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Correctness => "correctness",
            Self::Safety => "safety",
            Self::Boundary => "boundary",
            Self::MissingTest => "missing_test",
            Self::SpecGap => "spec_gap",
            Self::Hygiene => "hygiene",
            Self::Scope => "scope",
            Self::Concurrency => "concurrency",
            Self::DocDrift => "doc_drift",
            Self::Performance => "performance",
            Self::OssPurity => "oss_purity",
            Self::Other => "other",
        }
    }

    pub fn tag(self) -> String {
        format!("{TAG_PREFIX_DEFECT}{}", self.as_str())
    }
}

/// Deterministic Store node ID for the rolling repeat-defect rollup of `defect_class`.
pub fn defect_rollup_node_id(defect_class: DefectClass) -> String {
    format!("{DEFECT_ROLLUP_NODE_PREFIX}{}", defect_class.as_str())
}

/// Query parameters for [`review_defect_rollup`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DefectRollupQuery {
    /// Restrict to a single defect class (defaults to all classes with at least one hit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defect_class: Option<DefectClass>,
    /// Rolling lookback window in milliseconds (defaults to [`DEFAULT_SHIFT_LEFT_WINDOW_MS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_ms: Option<i64>,
    /// Minimum distinct occurrences to flag `shift_left` (defaults to [`DEFAULT_SHIFT_LEFT_THRESHOLD`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<usize>,
    /// Reference timestamp in Unix epoch milliseconds (defaults to `store.now_ms()`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<i64>,
    /// When `true`, return only entries whose `count >= threshold`.
    #[serde(default)]
    pub shift_left_only: bool,
}

/// Deterministic windowed rollup of distinct `(task_id, reviewer, task_revision)`
/// `verdict = "changes"` reviews sharing a [`DefectClass`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DefectRollup {
    pub defect_class: DefectClass,
    pub defect_tag: String,
    pub count: usize,
    pub threshold: usize,
    pub shift_left: bool,
    pub window_ms: i64,
    pub window_start_ms: i64,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
    pub task_ids: Vec<String>,
    pub review_ids: Vec<String>,
    pub reviewers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskReviewReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub task_id: String,
    pub verdict: ReviewVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defect_class: Option<DefectClass>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskReviewResp {
    pub task: TaskView,
    pub node: Node,
    pub review: Node,
    pub edge: Edge,
    pub verdict: ReviewVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defect_class: Option<DefectClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift_left: Option<DefectRollup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retracted_verdict: Option<ReviewVerdict>,
    pub approvals: u32,
    pub outstanding_changes: u32,
    pub required_approvals: u32,
    pub quorum_met: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_post_id: Option<String>,
}

fn principal_matches(store: &Store, candidate: &str, reviewer: &str) -> bool {
    let cand = candidate.trim().trim_start_matches('@').trim();
    let rev = reviewer.trim().trim_start_matches('@').trim();
    if cand.is_empty() || rev.is_empty() {
        return false;
    }
    if cand.eq_ignore_ascii_case(rev) {
        return true;
    }
    let cand_h = resolve_task_actor_handle(store, cand).ok().map(|h| h.as_str());
    let rev_h = resolve_task_actor_handle(store, rev).ok().map(|h| h.as_str());
    matches!((cand_h, rev_h), (Some(a), Some(b)) if a.eq_ignore_ascii_case(&b))
}

/// Rejects self-approval when `reviewer_principal` created, owns, is `assigned_to`, is
/// `working_on`, `claims`, or was `dispatched_worker` for `task`.
pub fn check_not_self_approver(
    store: &Store,
    task: &Node,
    reviewer_principal: &str,
) -> Result<(), String> {
    let rev = reviewer_principal.trim();
    if rev.is_empty() {
        return Err("PermissionDenied: reviewer principal must not be empty".into());
    }
    if principal_matches(store, &task.owner, rev) {
        return Err(format!(
            "PermissionDenied: reviewer '{rev}' cannot self-approve task '{}' created by '{}'",
            task.id, task.owner
        ));
    }
    for field in ["owner", "dispatched_worker"] {
        if let Some(val) = task.body.get(field).and_then(Value::as_str) {
            if principal_matches(store, val, rev) {
                return Err(format!(
                    "PermissionDenied: reviewer '{rev}' cannot self-approve own task '{}' ({field}='{val}')",
                    task.id
                ));
            }
        }
    }
    for edge in store.edge_list_kind(Some(&task.id), None, Some(EDGE_KIND_ASSIGNED_TO))? {
        if principal_matches(store, &edge.dst, rev) {
            return Err(format!(
                "PermissionDenied: reviewer '{rev}' cannot self-approve assigned task '{}'",
                task.id
            ));
        }
    }
    let task_dst = Handle::Node(task.id.clone()).as_str();
    for kind in [EDGE_KIND_WORKING_ON, EDGE_KIND_CLAIMS] {
        for edge in store.edge_list_kind(None, Some(&task_dst), Some(kind))? {
            if principal_matches(store, &edge.src, rev) {
                return Err(format!(
                    "PermissionDenied: reviewer '{rev}' cannot self-approve task '{}' with active '{kind}' edge",
                    task.id
                ));
            }
        }
    }
    Ok(())
}

fn is_reserved_store_principal(raw: &str) -> bool {
    let t = raw.trim();
    t.eq_ignore_ascii_case("store")
        || t.eq_ignore_ascii_case("agent:store")
        || t.eq_ignore_ascii_case("human:store")
}

/// Resolves a caller principal (`"agent:rev1"`, `"human:alice"`, or bare `"rev1"` / `"alice"`) to
/// a canonical `agent:<id>` or `human:<id>` reviewer principal compatible with [`ApprovesEdge`] and
/// [`RequestsChangesEdge`] (`from_actors = [Human, Agent]`).
fn resolve_reviewer_principal(store: &Store, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("PermissionDenied: caller principal must not be empty".into());
    }
    if is_reserved_store_principal(trimmed) {
        return Err(
            "PermissionDenied: reserved system principal 'store' cannot invoke task_review".into(),
        );
    }
    if trimmed.eq_ignore_ascii_case("human") {
        return Ok(impromptu_store::backend::DEFAULT_HUMAN_PRINCIPAL.to_string());
    }
    if trimmed.starts_with("role:") || trimmed.starts_with("node:") {
        return Err(format!(
            "PermissionDenied: non-actor principal '{trimmed}' cannot invoke task_review"
        ));
    }
    let handle = resolve_task_actor_handle(store, trimmed)
        .map_err(|e| format!("Validation: invalid reviewer principal '{trimmed}': {e}"))?;
    match handle {
        Handle::Human(_) | Handle::Agent(_) => {
            let s = handle.as_str();
            if is_reserved_store_principal(&s) {
                return Err(
                    "PermissionDenied: reserved system principal 'store' cannot invoke task_review"
                        .into(),
                );
            }
            Ok(s)
        }
        Handle::Role(_) | Handle::Node(_) => Err(format!(
            "PermissionDenied: non-actor principal '{trimmed}' cannot invoke task_review"
        )),
    }
}

fn canonical_verdict_actor(store: &Store, raw: &str) -> String {
    match resolve_task_actor_handle(store, raw) {
        Ok(h @ (Handle::Human(_) | Handle::Agent(_))) => h.as_str(),
        _ => raw.trim().to_string(),
    }
}

fn read_verdict_sets(
    store: &Store,
    task_dst: &str,
) -> Result<(BTreeSet<String>, BTreeSet<String>), String> {
    let approvers = store
        .edge_list_kind(None, Some(task_dst), Some(EDGE_KIND_APPROVES))?
        .into_iter()
        .map(|e| canonical_verdict_actor(store, &e.src))
        .collect();
    let changers = store
        .edge_list_kind(None, Some(task_dst), Some(EDGE_KIND_REQUESTS_CHANGES))?
        .into_iter()
        .map(|e| canonical_verdict_actor(store, &e.src))
        .collect();
    Ok((approvers, changers))
}

fn task_channel_name(task: &Node) -> Option<String> {
    if let Some(ch) = task
        .body
        .get("channel")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(ch.to_ascii_lowercase());
    }
    task.tags.iter().find_map(|t| {
        t.strip_prefix(TAG_PREFIX_CHANNEL)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
    })
}

fn current_task_assignee(store: &Store, task: &Node) -> Result<Option<String>, String> {
    if let Some(edge) = store
        .edge_list_kind(Some(&task.id), None, Some(EDGE_KIND_ASSIGNED_TO))?
        .into_iter()
        .next()
    {
        let s = edge.dst.trim();
        if !s.is_empty() && !is_reserved_store_principal(s) {
            return Ok(Some(s.to_string()));
        }
    }
    if let Some(raw) = task
        .body
        .get("owner")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_reserved_store_principal(s))
    {
        if let Ok(h) = resolve_task_actor_handle(store, raw) {
            return Ok(Some(h.as_str()));
        }
    }
    Ok(None)
}

fn node_fallback_requester(task: &Node) -> Option<String> {
    for key in ["requester", "requested_by", "principal", "agent", "created_by", "author"] {
        if let Some(raw) = task.body.get(key).and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !is_reserved_store_principal(trimmed) {
                return Some(trimmed.to_string());
            }
        }
    }
    let owner = task.owner.trim();
    (!owner.is_empty() && !is_reserved_store_principal(owner)).then(|| owner.to_string())
}

fn collect_waiting_tags(tags: &[String]) -> BTreeSet<String> {
    tags.iter()
        .filter_map(|t| {
            let clean = t.trim().to_ascii_lowercase();
            (clean.starts_with(TAG_PREFIX_WAITING) && clean.len() > TAG_PREFIX_WAITING.len())
                .then_some(clean)
        })
        .collect()
}

fn wait_tag_for_actor(store: &Store, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_reserved_store_principal(trimmed) {
        return None;
    }
    let h = resolve_task_actor_handle(store, trimmed).ok()?;
    match h {
        Handle::Human(_) | Handle::Agent(_) | Handle::Role(_) => {
            normalize_tag(&format!("{TAG_PREFIX_WAITING}{}", h.as_str())).ok()
        }
        Handle::Node(_) => None,
    }
}

fn wait_tag_actor_handle(tag: &str) -> Option<Handle> {
    let target = tag.strip_prefix(TAG_PREFIX_WAITING)?;
    match Handle::parse(target).ok()? {
        h @ (Handle::Human(_) | Handle::Agent(_) | Handle::Role(_)) => Some(h),
        Handle::Node(_) => None,
    }
}

fn is_human_wait_tag(tag: &str) -> bool {
    tag.starts_with("waiting:human:") || tag == "waiting:role:human"
}

#[derive(Debug, Clone)]
struct ReviewWaitDelta {
    removed: Vec<String>,
    added: Vec<String>,
    remaining: Vec<String>,
}

impl ReviewWaitDelta {
    fn compute(
        store: &Store,
        task: &Node,
        prev_status: TaskStatus,
        actor: &str,
        verdict: ReviewVerdict,
        clear_reviewer_role: bool,
        cur_owner: Option<&str>,
    ) -> Self {
        let cur = collect_waiting_tags(&task.tags);
        let mut desired = cur.clone();
        if prev_status.is_terminal() {
            desired.clear();
        } else {
            if let Some(rev_tag) = wait_tag_for_actor(store, actor) {
                desired.remove(&rev_tag);
            }
            if clear_reviewer_role {
                desired.remove(WAITING_ROLE_REVIEWER);
            }
            if verdict == ReviewVerdict::Changes {
                let owner_raw = cur_owner.unwrap_or(task.owner.as_str());
                if let Some(owner_tag) = wait_tag_for_actor(store, owner_raw) {
                    let owner_target = owner_tag.strip_prefix(TAG_PREFIX_WAITING).unwrap_or("");
                    if !owner_target.eq_ignore_ascii_case(actor) {
                        desired.insert(owner_tag);
                    }
                }
            }
        }
        Self {
            removed: cur.difference(&desired).cloned().collect(),
            added: desired.difference(&cur).cloned().collect(),
            remaining: desired.into_iter().collect(),
        }
    }

    fn clears_last_human_wait(&self) -> bool {
        !self.remaining.iter().any(|t| is_human_wait_tag(t))
            && self.removed.iter().any(|t| is_human_wait_tag(t))
    }

    fn apply_to_put_node(
        &self,
        tags: &mut Vec<String>,
        node_id: &str,
        node_owner: &str,
        actor: &str,
    ) -> Option<CommitOp> {
        tags.retain(|t| !t.trim().to_ascii_lowercase().starts_with(TAG_PREFIX_WAITING));
        if self.clears_last_human_wait() {
            tags.retain(|t| {
                let low = t.trim().to_ascii_lowercase();
                if ATTENTION_CLEAR_ON_NO_HUMAN.contains(&low.as_str()) {
                    return false;
                }
                if self.remaining.is_empty() && low == ATTENTION_STALLED_TAG {
                    return false;
                }
                true
            });
        }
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

    fn tag_ops(&self, task: &Node, actor: &str) -> Vec<CommitOp> {
        let mut ops = Vec::new();
        if !self.removed.is_empty() {
            let mut to_remove = self.removed.clone();
            if self.clears_last_human_wait() {
                for tag in ATTENTION_CLEAR_ON_NO_HUMAN {
                    if task.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                        to_remove.push((*tag).to_string());
                    }
                }
                if self.remaining.is_empty()
                    && task
                        .tags
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(ATTENTION_STALLED_TAG))
                {
                    to_remove.push(ATTENTION_STALLED_TAG.to_string());
                }
            }
            ops.push(CommitOp::RemoveTags {
                id: task.id.clone(),
                tags: to_remove,
                actor: actor.to_string(),
            });
        }
        if !self.added.is_empty() {
            ops.push(CommitOp::AddTags {
                id: task.id.clone(),
                tags: self.added.clone(),
                actor: actor.to_string(),
            });
        }
        ops
    }

    fn edge_and_event_ops(
        &self,
        store: &Store,
        task: &Node,
        prev_status: TaskStatus,
        actor: &str,
        fallback_requester: Option<&str>,
    ) -> Vec<CommitOp> {
        if self.removed.is_empty() && self.added.is_empty() {
            return Vec::new();
        }
        let mut tag_sources: BTreeMap<String, String> = BTreeMap::new();
        if !self.removed.is_empty() {
            if let Ok(entries) = impromptu_store::node_tag_entries(store, Some(&task.id), None, None)
            {
                for e in entries {
                    if e.tag.starts_with(TAG_PREFIX_WAITING) && !e.source.trim().is_empty() {
                        tag_sources.insert(e.tag, e.source);
                    }
                }
            }
        }
        let resolve_reason = if prev_status.is_terminal() {
            WAIT_REASON_CLOSED
        } else {
            WAIT_REASON_REVIEWED
        };
        let mut ops = Vec::new();
        for tag in &self.removed {
            if let Some(dst) = wait_tag_actor_handle(tag) {
                ops.push(CommitOp::DeleteEdge {
                    actor: actor.to_string(),
                    src: task.id.clone(),
                    dst,
                    kind: Some(EDGE_KIND_AWAITS.to_string()),
                });
            }
        }
        for tag in &self.added {
            if let Some(dst) = wait_tag_actor_handle(tag) {
                ops.push(CommitOp::PutEdge {
                    actor: actor.to_string(),
                    src: task.id.clone(),
                    dst,
                    kind: Some(EDGE_KIND_AWAITS.to_string()),
                });
            }
        }
        for tag in &self.removed {
            let target = tag.strip_prefix(TAG_PREFIX_WAITING).unwrap_or(tag.as_str());
            let kind = target.split_once(':').map_or("unknown", |(k, _)| k);
            let mut payload = Map::new();
            payload.insert("node_id".into(), json!(task.id));
            payload.insert("tag".into(), json!(tag));
            payload.insert("wait_target".into(), json!(target));
            payload.insert("target_kind".into(), json!(kind));
            payload.insert("resolved_by".into(), json!(actor));
            payload.insert("reason".into(), json!(resolve_reason));
            if let Some(req) = tag_sources
                .get(tag)
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty() && !is_reserved_store_principal(s))
                .or_else(|| {
                    fallback_requester
                        .filter(|s| !s.trim().is_empty() && !is_reserved_store_principal(s))
                })
            {
                payload.insert("requester".into(), json!(req));
            }
            payload.insert("wake_via_lifecycle".into(), json!(true));
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_WAIT_RESOLVED.to_string(),
                target: task.id.clone(),
                actor: actor.to_string(),
                payload: Value::Object(payload),
            });
        }
        for tag in &self.added {
            let target = tag.strip_prefix(TAG_PREFIX_WAITING).unwrap_or(tag.as_str());
            let kind = target.split_once(':').map_or("unknown", |(k, _)| k);
            let mut payload = Map::new();
            payload.insert("node_id".into(), json!(task.id));
            payload.insert("tag".into(), json!(tag));
            payload.insert("wait_target".into(), json!(target));
            payload.insert("target_kind".into(), json!(kind));
            payload.insert("requester".into(), json!(actor));
            payload.insert("reason".into(), json!(WAIT_REASON_CHANGES_REQUESTED));
            payload.insert("wake_via_lifecycle".into(), json!(true));
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_WAIT_OPENED.to_string(),
                target: task.id.clone(),
                actor: actor.to_string(),
                payload: Value::Object(payload),
            });
        }
        ops
    }
}

fn append_review_audit_post_ops(
    ops: &mut Vec<CommitOp>,
    actor: &str,
    audit_id: &str,
    task_id: &str,
    thread_id: &str,
    channel: Option<&str>,
    text: String,
) -> Result<(), String> {
    let mut tags = vec![TAG_MESSAGE.to_string()];
    if let Some(ch) = channel {
        tags.push(format!("{TAG_PREFIX_CHANNEL}{ch}"));
    }
    tags = normalize_tags(&tags)?;
    let mut body = json!({
        "body": text,
        "node_id": task_id,
        "thread_id": thread_id,
    });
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
    let th = Handle::Node(thread_id.to_string());
    handles.push(th.as_str());
    ops.push(CommitOp::PutEdge {
        actor: actor.to_string(),
        src: audit_id.to_string(),
        dst: th,
        kind: Some(EDGE_KIND_REPLIES_TO.to_string()),
    });
    if thread_id != task_id {
        let nh = Handle::Node(task_id.to_string());
        handles.push(nh.as_str());
        ops.push(CommitOp::PutEdge {
            actor: actor.to_string(),
            src: audit_id.to_string(),
            dst: nh,
            kind: Some(EDGE_KIND_ABOUT.to_string()),
        });
    }
    let mut payload = json!({
        "tags": tags,
        "message_id": audit_id,
        "author": actor,
        "body": text,
        "node_id": task_id,
        "thread_id": thread_id,
        "handles": handles,
    });
    if let Some(ch) = channel {
        payload["channel"] = json!(ch);
    }
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_MESSAGE.to_string(),
        actor: actor.to_string(),
        target: Handle::Node(thread_id.to_string()).as_str(),
        payload,
    });
    Ok(())
}

fn is_channel_policy_task_update_veto(err: &CommitError, task_id: &str) -> bool {
    matches!(
        err,
        CommitError::Vetoed { func, reason }
            if func == CHANNEL_POLICY_FUNC
                && reason.contains(&format!("cannot update task '{task_id}'"))
    )
}

fn is_review_gate_quorum_veto(err: &CommitError, task_id: &str) -> bool {
    let msg = err.to_string();
    let prefix = format!("cannot move '{task_id}' to status:approved: ");
    msg.contains(&prefix) && msg.contains(" required approvals")
}

fn should_defer_task_flip_to_hook(err: &CommitError, task_id: &str) -> bool {
    is_channel_policy_task_update_veto(err, task_id) || is_review_gate_quorum_veto(err, task_id)
}

struct StatusFlipSpec<'a> {
    prev_status: TaskStatus,
    next_status: TaskStatus,
    actor: &'a str,
    now_ms: i64,
    verdict: ReviewVerdict,
    approvals: u32,
    required_approvals: u32,
    needed_approvals: u32,
    approvers: &'a BTreeSet<String>,
    comment: Option<&'a str>,
    wait_delta: &'a ReviewWaitDelta,
    wait_edge_events: &'a [CommitOp],
}

fn build_status_flip(
    base_ops: &[CommitOp],
    task: &Node,
    spec: &StatusFlipSpec<'_>,
) -> Result<(Vec<CommitOp>, u64), String> {
    let mut ops = base_ops.to_vec();
    let mut next_tags: Vec<String> = task
        .tags
        .iter()
        .filter(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS))
        .cloned()
        .collect();
    next_tags.push(spec.next_status.tag().to_string());
    let trailing_wait_add =
        spec.wait_delta
            .apply_to_put_node(&mut next_tags, &task.id, &task.owner, spec.actor);
    next_tags = normalize_tags(&next_tags)?;
    let mut next_body = if task.body.is_object() {
        task.body.clone()
    } else {
        json!({})
    };
    next_body["status"] = json!(spec.next_status.as_str());
    next_body["updated_at_ms"] = json!(spec.now_ms);
    if next_body.get("updated_at").is_some() {
        next_body["updated_at"] = json!(spec.now_ms);
    }
    let task_owner = if task.owner.trim().is_empty() {
        spec.actor.to_string()
    } else {
        task.owner.clone()
    };
    ops.push(CommitOp::PutNode {
        id: Some(task.id.clone()),
        tags: next_tags,
        owner: task_owner,
        body: next_body,
    });
    let mut version_delta = 1u64;
    if let Some(add_op) = trailing_wait_add {
        ops.push(add_op);
        version_delta += 1;
    }
    ops.extend_from_slice(spec.wait_edge_events);
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_TASK_UPDATED.into(),
        target: task.id.clone(),
        payload: json!({
            "task_id": task.id,
            "prev_status": spec.prev_status.as_str(),
            "status": spec.next_status.as_str(),
            "verdict": spec.verdict.as_str(),
            "approvals": spec.approvals,
            "required_approvals": spec.required_approvals,
            "comment": spec.comment,
        }),
        actor: spec.actor.to_string(),
    });
    if spec.next_status == TaskStatus::Approved && spec.prev_status == TaskStatus::InReview {
        let approver_list: Vec<String> = spec.approvers.iter().cloned().collect();
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_TASK_APPROVED.into(),
            target: task.id.clone(),
            actor: spec.actor.to_string(),
            payload: json!({
                "task_id": task.id,
                "owner": task.owner,
                "approvers": approver_list,
                "required_approvals": spec.needed_approvals,
            }),
        });
    }
    Ok((ops, version_delta))
}

/// Records a structured review verdict on `req.task_id`, writing a typed [`ReviewGraphNode`],
/// typed [`AboutEdge`] (`review -> node:<task>`), and exclusive [`ApprovesEdge`] /
/// [`RequestsChangesEdge`] (`<reviewer> -> node:<task>`), reconciling `waiting:*` tags and typed
/// `awaits` edges, appending a `[task] <id> review: ...` audit reply when `task.thread_id` is live,
/// and advancing `in_review -> approved` (emitting `task.approved`) once quorum is reached with
/// zero outstanding changes or bouncing `in_review`/`approved -> in_progress` on `changes`.
pub fn review_task_in_store(
    store: &Store,
    caller: &Caller,
    req: TaskReviewReq,
) -> Result<TaskReviewResp, String> {
    let _ = crate::schema::register_tasks_schemas_on_store(store);
    let actor = resolve_reviewer_principal(store, &caller.principal)?;
    let commit_caller = if caller.principal == actor {
        caller.clone()
    } else {
        let mut c = caller.clone();
        c.principal = actor.clone();
        c
    };
    if req.defect_class.is_some() && req.verdict != ReviewVerdict::Changes {
        return Err("Validation: defect_class is only allowed when verdict is 'changes'".into());
    }
    let task = get_live_task_node_in_store(store, &req.task_id)?;
    let prev_status = status_of_node(&task);
    if prev_status.is_terminal() {
        return Err(format!(
            "Validation: cannot review task '{}' in terminal status '{prev_status}'",
            task.id
        ));
    }
    if req.verdict == ReviewVerdict::Approve {
        check_not_self_approver(store, &task, &actor)?;
    }

    let comment = match req.comment.as_deref() {
        Some(raw) => {
            let cleaned = clean_multiline("comment", raw, MAX_REVIEW_COMMENT_CHARS)?;
            (!cleaned.is_empty()).then_some(cleaned)
        }
        None => None,
    };
    let defect_class = req.defect_class;

    let task_handle = Handle::Node(task.id.clone());
    let task_dst = task_handle.as_str();
    let (mut approvers, mut changers) = read_verdict_sets(store, &task_dst)?;
    let opposite = req.verdict.opposite();

    let had_opposite = match req.verdict {
        ReviewVerdict::Approve => {
            let removed = changers.remove(&actor);
            approvers.insert(actor.clone());
            removed
        }
        ReviewVerdict::Changes => {
            let removed = approvers.remove(&actor);
            changers.insert(actor.clone());
            removed
        }
    };

    let reviewers_len = task
        .body
        .get("reviewers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .count() as u32
        })
        .unwrap_or(0);
    let required_approvals = task
        .body
        .get("required_approvals")
        .and_then(Value::as_u64)
        .map(|n| n as u32)
        .unwrap_or_else(|| reviewers_len.max(DEFAULT_REQUIRED_APPROVALS));
    let needed_approvals = required_approvals.max(1);
    let predicted_approvals = approvers.difference(&changers).count() as u32;
    let predicted_changes = changers.len() as u32;
    let predicted_quorum = predicted_approvals >= needed_approvals && predicted_changes == 0;

    let next_status = match req.verdict {
        ReviewVerdict::Changes
            if matches!(prev_status, TaskStatus::InReview | TaskStatus::Approved) =>
        {
            TaskStatus::InProgress
        }
        ReviewVerdict::Approve if prev_status == TaskStatus::InReview && predicted_quorum => {
            TaskStatus::Approved
        }
        _ => prev_status,
    };

    let now_ms = store.now_ms();
    let review_id = next_node_id(now_ms);
    let review_node = ReviewGraphNode {
        task_id: task.id.clone(),
        verdict: req.verdict,
        reviewer: Some(actor.clone()),
        comment: comment.clone(),
        defect_class: defect_class.map(|dc| dc.as_str().to_string()),
        created_ms: Some(now_ms),
    };
    let mut review_put = CommitOp::put_typed_node(Some(review_id.clone()), &actor, &review_node)?;
    let channel = task_channel_name(&task);
    if let CommitOp::PutNode {
        ref mut tags,
        ref mut body,
        ..
    } = review_put
    {
        if let Some(ref ch) = channel {
            tags.push(format!("{TAG_PREFIX_CHANNEL}{ch}"));
            *tags = normalize_tags(tags.as_slice())?;
            body["channel"] = json!(ch);
        }
        if defect_class.is_some() {
            body["task_version"] = json!(task.version);
            body["task_status"] = json!(prev_status.as_str());
            if let Some(ts) = task.body.get("updated_at_ms").and_then(Value::as_i64) {
                body["task_updated_at_ms"] = json!(ts);
            }
            if let Some(cl) = task_pending_cl_str(&task) {
                body["pending_cl"] = json!(cl);
            }
        }
    }

    let mut base_ops = vec![
        review_put,
        CommitOp::put_typed_edge::<AboutEdge>(&actor, review_id.clone(), task_handle.clone())?,
        CommitOp::DeleteEdge {
            actor: actor.clone(),
            src: actor.clone(),
            dst: task_handle.clone(),
            kind: Some(opposite.edge_kind().to_string()),
        },
        match req.verdict {
            ReviewVerdict::Approve => {
                CommitOp::put_typed_edge::<ApprovesEdge>(&actor, &actor, task_handle.clone())?
            }
            ReviewVerdict::Changes => CommitOp::put_typed_edge::<RequestsChangesEdge>(
                &actor,
                &actor,
                task_handle.clone(),
            )?,
        },
    ];
    // Prune any stale `working_on` edge held by this reviewer on the task.
    if store
        .edge_list_kind(Some(&actor), Some(&task_dst), Some(EDGE_KIND_WORKING_ON))?
        .into_iter()
        .any(|e| e.src == actor)
    {
        base_ops.push(CommitOp::DeleteEdge {
            actor: actor.clone(),
            src: actor.clone(),
            dst: task_handle,
            kind: Some(EDGE_KIND_WORKING_ON.to_string()),
        });
    }

    let live_thread = match task
        .body
        .get("thread_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(tid) => store
            .node_get(tid)?
            .filter(|n| !n.deleted)
            .map(|n| n.id),
        None => None,
    };
    let audit_post_id = if let Some(ref tid) = live_thread {
        let aid = next_node_id(now_ms);
        let defect_suffix =
            defect_class.map_or_else(String::new, |dc| format!(" [{}]", dc.tag()));
        let base = format!(
            "[task] {} review: {}{defect_suffix} by {actor} ({predicted_approvals}/{required_approvals} approvals)",
            task.id,
            req.verdict.as_str()
        );
        let text = match comment.as_deref() {
            Some(c) => format!("{base}: {c}"),
            None => base,
        };
        append_review_audit_post_ops(
            &mut base_ops,
            &actor,
            &aid,
            &task.id,
            tid,
            channel.as_deref(),
            text,
        )?;
        Some(aid)
    } else {
        None
    };

    let mut preconditions = vec![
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
        preconditions.push(Precondition::NodeVersion {
            id: aid.clone(),
            expected: 0,
        });
    }

    let cur_owner = current_task_assignee(store, &task)?;
    let fallback_requester = cur_owner
        .clone()
        .or_else(|| node_fallback_requester(&task));
    let clear_role =
        req.verdict == ReviewVerdict::Changes || predicted_approvals >= needed_approvals;
    let wait_delta = ReviewWaitDelta::compute(
        store,
        &task,
        prev_status,
        &actor,
        req.verdict,
        clear_role,
        cur_owner.as_deref(),
    );
    let wait_edge_events = wait_delta.edge_and_event_ops(
        store,
        &task,
        prev_status,
        &actor,
        fallback_requester.as_deref(),
    );
    let wait_tag_ops = wait_delta.tag_ops(&task, &actor);
    let mut edge_with_wait_ops = base_ops.clone();
    let edge_wait_version_delta = wait_tag_ops.len() as u64;
    edge_with_wait_ops.extend(wait_tag_ops);
    edge_with_wait_ops.extend(wait_edge_events.iter().cloned());

    let commit_edge_fallback = |defer_err: &CommitError| -> Result<impromptu_store::CommitResult, String> {
        let fallback_ops = if is_review_gate_quorum_veto(defer_err, &task.id) {
            // ReviewGate enforces a stricter quorum (e.g. default_required_approvals > 1): clear
            // this reviewer's direct `waiting:<actor>` tag but preserve `waiting:role:reviewer`
            // until the remaining reviewer(s) approve.
            let partial_wait = ReviewWaitDelta::compute(
                store,
                &task,
                prev_status,
                &actor,
                req.verdict,
                false,
                cur_owner.as_deref(),
            );
            let mut ops = base_ops.clone();
            ops.extend(partial_wait.tag_ops(&task, &actor));
            ops.extend(partial_wait.edge_and_event_ops(
                store,
                &task,
                prev_status,
                &actor,
                fallback_requester.as_deref(),
            ));
            ops
        } else {
            edge_with_wait_ops.clone()
        };
        match store.commit_as(&commit_caller, &preconditions, &fallback_ops) {
            Ok(res) => Ok(res),
            Err(err) if is_channel_policy_task_update_veto(&err, &task.id) => store
                .commit_as(&commit_caller, &preconditions, &base_ops)
                .map_err(format_commit_err),
            Err(err) => Err(format_commit_err(err)),
        }
    };

    let (res, shift_left) = if let Some(dc) = defect_class {
        let (primary_ops, primary_delta, fallback) = if next_status != prev_status {
            let (flip_ops, flip_delta) = build_status_flip(
                &base_ops,
                &task,
                &StatusFlipSpec {
                    prev_status,
                    next_status,
                    actor: &actor,
                    now_ms,
                    verdict: req.verdict,
                    approvals: predicted_approvals,
                    required_approvals,
                    needed_approvals,
                    approvers: &approvers,
                    comment: comment.as_deref(),
                    wait_delta: &wait_delta,
                    wait_edge_events: &wait_edge_events,
                },
            )?;
            (
                flip_ops,
                flip_delta,
                Some((edge_with_wait_ops.as_slice(), edge_wait_version_delta, base_ops.as_slice())),
            )
        } else {
            (edge_with_wait_ops.clone(), edge_wait_version_delta, Some((base_ops.as_slice(), 0, base_ops.as_slice())))
        };
        commit_review_with_defect(
            store,
            &commit_caller,
            DefectCommitCtx {
                task: &task,
                prev_status,
                review_id: &review_id,
                dc,
                now_ms,
                task_version_delta: primary_delta,
                base_pre: &preconditions,
                base_ops: &primary_ops,
                fallback,
            },
        )?
    } else if next_status != prev_status {
        let (flip_ops, _) = build_status_flip(
            &base_ops,
            &task,
            &StatusFlipSpec {
                prev_status,
                next_status,
                actor: &actor,
                now_ms,
                verdict: req.verdict,
                approvals: predicted_approvals,
                required_approvals,
                needed_approvals,
                approvers: &approvers,
                comment: comment.as_deref(),
                wait_delta: &wait_delta,
                wait_edge_events: &wait_edge_events,
            },
        )?;
        let committed = match store.commit_as(&commit_caller, &preconditions, &flip_ops) {
            Ok(committed) => committed,
            Err(err) if should_defer_task_flip_to_hook(&err, &task.id) => {
                commit_edge_fallback(&err)?
            }
            Err(err) => return Err(format_commit_err(err)),
        };
        (committed, None)
    } else {
        let committed = match store.commit_as(&commit_caller, &preconditions, &edge_with_wait_ops) {
            Ok(committed) => committed,
            Err(err) if is_channel_policy_task_update_veto(&err, &task.id) => store
                .commit_as(&commit_caller, &preconditions, &base_ops)
                .map_err(format_commit_err)?,
            Err(err) => return Err(format_commit_err(err)),
        };
        (committed, None)
    };

    let review = res
        .nodes
        .iter()
        .find(|n| n.id == review_id)
        .cloned()
        .ok_or_else(|| "missing committed review node".to_string())?;
    let edge = res
        .edges
        .iter()
        .find(|e| e.kind == req.verdict.edge_kind() && e.src == actor)
        .cloned()
        .ok_or_else(|| "missing committed review verdict edge".to_string())?;
    let updated_node = store
        .node_get(&task.id)?
        .ok_or_else(|| format!("task '{}' disappeared after review", task.id))?;
    let (post_app, post_chg) = read_verdict_sets(store, &task_dst)?;
    let approvals = post_app.difference(&post_chg).count() as u32;
    let outstanding_changes = post_chg.len() as u32;
    let post_status = status_of_node(&updated_node);
    let quorum_met = outstanding_changes == 0
        && approvals >= needed_approvals
        && (prev_status != TaskStatus::InReview || post_status == TaskStatus::Approved);
    Ok(TaskReviewResp {
        task: node_to_task(&updated_node)?,
        node: updated_node,
        review,
        edge,
        verdict: req.verdict,
        defect_class,
        shift_left,
        retracted_verdict: had_opposite.then_some(opposite),
        approvals,
        outstanding_changes,
        required_approvals,
        quorum_met,
        audit_post_id,
    })
}

struct DefectRec {
    review_id: String,
    task_id: String,
    reviewer: String,
    task_revision: String,
    task_version: Option<u64>,
    task_post_version: Option<u64>,
    task_status: Option<String>,
    task_updated_at_ms: Option<i64>,
    pending_cl: Option<String>,
    created_ms: i64,
}

impl DefectRec {
    fn dedup_key(&self) -> (&str, &str, &str) {
        (&self.task_id, &self.reviewer, &self.task_revision)
    }
}

fn task_pending_cl_str(task: &Node) -> Option<String> {
    for key in ["pending_cl", "pending_change"] {
        match task.body.get(key) {
            Some(Value::String(s)) if !s.trim().is_empty() => return Some(s.trim().to_string()),
            Some(Value::Number(n)) => return Some(n.to_string()),
            _ => {}
        }
    }
    None
}

fn parse_defect_rec(store: &Store, n: &Node, defect_tag: &str) -> Option<DefectRec> {
    let changes_tag = format!("verdict:{}", ReviewVerdict::Changes.as_str());
    if n.deleted
        || !n.has_tag(TAG_REVIEW)
        || !n.has_tag(defect_tag)
        || !(n.has_tag(&changes_tag)
            || n.body.get("verdict").and_then(Value::as_str)
                == Some(ReviewVerdict::Changes.as_str()))
    {
        return None;
    }
    let task_id = n
        .body
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let raw_reviewer = n
        .body
        .get("reviewer")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let o = n.owner.trim();
            (!o.is_empty()).then_some(o)
        })?;
    let reviewer = canonical_verdict_actor(store, raw_reviewer);
    let task_version = n.body.get("task_version").and_then(Value::as_u64);
    let task_post_version = n
        .body
        .get("task_post_version")
        .and_then(Value::as_u64)
        .or(task_version);
    let task_revision = n
        .body
        .get("task_revision")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| task_version.map(|v| format!("v{v}")))
        .unwrap_or_else(|| format!("review:{}", n.id));
    let task_status = n
        .body
        .get("task_status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let task_updated_at_ms = n.body.get("task_updated_at_ms").and_then(Value::as_i64);
    let pending_cl = n
        .body
        .get("pending_cl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let created_ms = n
        .body
        .get("created_ms")
        .and_then(Value::as_i64)
        .unwrap_or(n.updated_at);
    Some(DefectRec {
        review_id: n.id.clone(),
        task_id,
        reviewer,
        task_revision,
        task_version,
        task_post_version,
        task_status,
        task_updated_at_ms,
        pending_cl,
        created_ms,
    })
}

fn load_window_defect_records(
    store: &Store,
    dc: DefectClass,
    window_start_ms: i64,
    now_ms: i64,
) -> Result<Vec<DefectRec>, String> {
    let defect_tag = normalize_tag(&dc.tag())?;
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    loop {
        let page = store.tag_entries_page(
            &defect_tag,
            before_ts,
            before_id.as_deref(),
            Some(DEFECT_ROLLUP_TAG_PAGE_SIZE),
        )?;
        if page.is_empty() {
            break;
        }
        let last = page.last().expect("page non-empty");
        let past_window = last.created_at < window_start_ms;
        let exhausted = page.len() < DEFECT_ROLLUP_TAG_PAGE_SIZE || past_window;
        before_ts = Some(last.created_at);
        before_id = Some(last.node_id.clone());
        let candidate_ids: Vec<String> = page
            .into_iter()
            .filter(|e| e.created_at >= window_start_ms)
            .map(|e| e.node_id)
            .filter(|id| seen_ids.insert(id.clone()))
            .collect();
        for chunk in candidate_ids.chunks(DEFECT_ROLLUP_SNAPSHOT_CHUNK) {
            let reads = chunk
                .iter()
                .map(|id| StoreRead::Node { id: id.clone() })
                .collect();
            let snap = store.read_snapshot(reads)?;
            for res in snap.results {
                if let StoreReadResult::Node(Some(node)) = res {
                    if let Some(rec) = parse_defect_rec(store, &node, &defect_tag) {
                        if rec.created_ms >= window_start_ms && rec.created_ms <= now_ms {
                            out.push(rec);
                        }
                    }
                }
            }
        }
        if exhausted {
            break;
        }
    }
    out.sort_by(|a, b| a.created_ms.cmp(&b.created_ms).then_with(|| a.review_id.cmp(&b.review_id)));
    Ok(out)
}

fn resolve_task_revision(task: &Node, prior: &[DefectRec]) -> String {
    if let Some(same_ver) = prior.iter().rev().find(|r| {
        r.task_id == task.id
            && (r.task_post_version == Some(task.version) || r.task_version == Some(task.version))
    }) {
        return same_ver.task_revision.clone();
    }
    let cur_status = status_of_node(task);
    if cur_status == TaskStatus::InProgress && task.body.get("in_progress_at_ms").is_none() {
        let max_flip_delta = if task.body.get("status").is_some() { 1 } else { 2 };
        let cur_updated_at_ms = task.body.get("updated_at_ms").and_then(Value::as_i64);
        let cur_pending_cl = task_pending_cl_str(task);
        if let Some(flipped) = prior.iter().rev().find(|r| {
            r.task_id == task.id
                && matches!(
                    r.task_status.as_deref(),
                    Some("in_review" | "approved")
                )
                && r.task_post_version.or(r.task_version).is_some_and(|pv| {
                    task.version > pv && task.version <= pv.saturating_add(max_flip_delta)
                })
                && r.task_updated_at_ms == cur_updated_at_ms
                && r.pending_cl == cur_pending_cl
        }) {
            return flipped.task_revision.clone();
        }
    }
    format!("v{}", task.version)
}

fn recent_unique(
    occurrences: &[&DefectRec],
    pick: impl Fn(&DefectRec) -> &str,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for rec in occurrences.iter().rev() {
        let val = pick(rec);
        if seen.insert(val.to_string()) {
            out.push(val.to_string());
            if out.len() >= DEFECT_ROLLUP_MAX_SAMPLE_IDS {
                break;
            }
        }
    }
    out.reverse();
    out
}

fn build_defect_rollup(
    dc: DefectClass,
    mut records: Vec<DefectRec>,
    window_ms: i64,
    window_start_ms: i64,
    threshold: usize,
) -> Option<DefectRollup> {
    records
        .sort_by(|a, b| a.created_ms.cmp(&b.created_ms).then_with(|| a.review_id.cmp(&b.review_id)));
    let mut seen_keys: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut distinct: Vec<&DefectRec> = Vec::new();
    for rec in &records {
        let (tid, rev, trev) = rec.dedup_key();
        if seen_keys.insert((tid.to_string(), rev.to_string(), trev.to_string())) {
            distinct.push(rec);
        }
    }
    let first = distinct.first()?;
    let last = distinct.last()?;
    let count = distinct.len();
    Some(DefectRollup {
        defect_class: dc,
        defect_tag: dc.tag(),
        count,
        threshold,
        shift_left: count >= threshold,
        window_ms,
        window_start_ms,
        first_seen_ms: first.created_ms,
        last_seen_ms: last.created_ms,
        task_ids: recent_unique(&distinct, |r| &r.task_id),
        review_ids: recent_unique(&distinct, |r| &r.review_id),
        reviewers: recent_unique(&distinct, |r| &r.reviewer),
    })
}

/// Computes deterministic windowed repeat-defect rollups from historical `verdict:changes`
/// review nodes tagged `defect:<class>`, deduplicated by `(task_id, reviewer, task_revision)`.
///
/// Subsequent `approve` reviews retract only the active `requests_changes` edge and leave
/// historical defect review nodes intact, so retracted findings remain counted here.
pub fn review_defect_rollup(
    store: &Store,
    query: DefectRollupQuery,
) -> Result<Vec<DefectRollup>, String> {
    let window_ms = query.window_ms.unwrap_or(DEFAULT_SHIFT_LEFT_WINDOW_MS);
    if window_ms < 0 {
        return Err("Validation: window_ms must be >= 0".into());
    }
    let threshold = query.threshold.unwrap_or(DEFAULT_SHIFT_LEFT_THRESHOLD);
    if threshold == 0 {
        return Err("Validation: threshold must be >= 1".into());
    }
    let now_ms = query.now_ms.unwrap_or_else(|| store.now_ms());
    let window_start_ms = now_ms.saturating_sub(window_ms);
    let classes: &[DefectClass] = match query.defect_class.as_ref() {
        Some(dc) => std::slice::from_ref(dc),
        None => DefectClass::ALL,
    };
    let mut out = Vec::new();
    for &dc in classes {
        let records = load_window_defect_records(store, dc, window_start_ms, now_ms)?;
        if let Some(rollup) =
            build_defect_rollup(dc, records, window_ms, window_start_ms, threshold)
        {
            if !query.shift_left_only || rollup.shift_left {
                out.push(rollup);
            }
        }
    }
    out.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.defect_class.as_str().cmp(b.defect_class.as_str()))
    });
    Ok(out)
}

type DefectFallbackOps<'a> = (&'a [CommitOp], u64, &'a [CommitOp]);

struct DefectCommitCtx<'a> {
    task: &'a Node,
    prev_status: TaskStatus,
    review_id: &'a str,
    dc: DefectClass,
    now_ms: i64,
    task_version_delta: u64,
    base_pre: &'a [Precondition],
    base_ops: &'a [CommitOp],
    fallback: Option<DefectFallbackOps<'a>>,
}

fn commit_review_with_defect(
    store: &Store,
    caller: &Caller,
    ctx: DefectCommitCtx<'_>,
) -> Result<(impromptu_store::CommitResult, Option<DefectRollup>), String> {
    let DefectCommitCtx {
        task,
        prev_status,
        review_id,
        dc,
        now_ms,
        mut task_version_delta,
        base_pre,
        mut base_ops,
        mut fallback,
    } = ctx;
    let actor = caller.principal.trim();
    let rollup_id = format!("{DEFECT_ROLLUP_NODE_PREFIX}{}", dc.as_str());
    let defect_tag = normalize_tag(&dc.tag())?;
    let task_updated_at_ms = task.body.get("updated_at_ms").and_then(Value::as_i64);
    let pending_cl = task_pending_cl_str(task);
    let mut attempts = 0usize;
    loop {
        let existing = store.node_get(&rollup_id)?;
        let eval_now = store.now_ms().max(now_ms);
        let window_start = eval_now.saturating_sub(DEFAULT_SHIFT_LEFT_WINDOW_MS);
        let rollup_ver = existing.as_ref().map_or(0, |n| n.version);
        let rollup_owner = existing
            .as_ref()
            .map(|n| n.owner.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(actor)
            .to_string();
        let mut rollup_tags = vec!["state".to_string(), TAG_DEFECT_ROLLUP.to_string()];
        if let Some(ref cur) = existing {
            rollup_tags.extend(cur.tags.iter().cloned());
        }
        rollup_tags = normalize_tags(&rollup_tags)?;

        let mut records = load_window_defect_records(store, dc, window_start, eval_now)?;
        let task_rev = resolve_task_revision(task, &records);
        let post_ver = task.version.saturating_add(task_version_delta);
        let cur_rec = DefectRec {
            review_id: review_id.to_string(),
            task_id: task.id.clone(),
            reviewer: actor.to_string(),
            task_revision: task_rev.clone(),
            task_version: Some(task.version),
            task_post_version: Some(post_ver),
            task_status: Some(prev_status.as_str().to_string()),
            task_updated_at_ms,
            pending_cl: pending_cl.clone(),
            created_ms: eval_now,
        };
        let is_new = !records.iter().any(|r| r.dedup_key() == cur_rec.dedup_key());
        records.push(cur_rec);
        let rollup = build_defect_rollup(
            dc,
            records,
            DEFAULT_SHIFT_LEFT_WINDOW_MS,
            window_start,
            DEFAULT_SHIFT_LEFT_THRESHOLD,
        )
        .expect("records contains cur_rec");

        let mut attempt_ops = base_ops.to_vec();
        if let Some(CommitOp::PutNode { body, .. }) = attempt_ops
            .iter_mut()
            .find(|op| matches!(op, CommitOp::PutNode { id: Some(id), .. } if id == review_id))
        {
            body["task_revision"] = json!(task_rev);
            body["task_version"] = json!(task.version);
            if post_ver != task.version {
                body["task_post_version"] = json!(post_ver);
            }
            body["created_ms"] = json!(eval_now);
        }
        let mut rollup_body = serde_json::to_value(&rollup).map_err(|e| e.to_string())?;
        rollup_body["updated_at_ms"] = json!(eval_now);
        rollup_body["latest_review_id"] = json!(review_id);
        attempt_ops.push(CommitOp::PutNode {
            id: Some(rollup_id.clone()),
            tags: rollup_tags,
            owner: rollup_owner,
            body: rollup_body,
        });
        attempt_ops.push(CommitOp::EmitEvent {
            kind: EVENT_REVIEW_DEFECT_RECORDED.into(),
            target: task.id.clone(),
            actor: actor.to_string(),
            payload: json!({
                "task_id": task.id,
                "review_id": review_id,
                "reviewer": actor,
                "verdict": ReviewVerdict::Changes.as_str(),
                "defect_class": dc.as_str(),
                "defect_tag": defect_tag,
                "task_revision": task_rev,
                "task_version": task.version,
                "duplicate": !is_new,
                "window_count": rollup.count,
                "window_ms": DEFAULT_SHIFT_LEFT_WINDOW_MS,
                "threshold": DEFAULT_SHIFT_LEFT_THRESHOLD,
                "created_ms": eval_now,
            }),
        });
        let emitted = (is_new && rollup.shift_left).then(|| rollup.clone());
        if let Some(ref sig) = emitted {
            let mut sig_payload = serde_json::to_value(sig).map_err(|e| e.to_string())?;
            sig_payload["rollup_node_id"] = json!(rollup_id);
            sig_payload["trigger_task_id"] = json!(task.id);
            sig_payload["trigger_review_id"] = json!(review_id);
            sig_payload["trigger_reviewer"] = json!(actor);
            attempt_ops.push(CommitOp::EmitEvent {
                kind: EVENT_REVIEW_SHIFT_LEFT.into(),
                target: format!("node:{rollup_id}"),
                actor: actor.to_string(),
                payload: sig_payload,
            });
        }
        let mut attempt_pre = base_pre.to_vec();
        attempt_pre.push(Precondition::NodeVersion {
            id: rollup_id.clone(),
            expected: rollup_ver,
        });
        match store.commit_as(caller, &attempt_pre, &attempt_ops) {
            Ok(res) => return Ok((res, emitted)),
            Err(CommitError::PreconditionFailed(msg))
                if attempts < DEFECT_ROLLUP_MAX_RETRIES && msg.contains(&rollup_id) =>
            {
                attempts += 1;
            }
            Err(ref err)
                if fallback.is_some() && is_channel_policy_task_update_veto(err, &task.id) =>
            {
                let (next_ops, next_delta, bare_ops) = fallback.take().expect("checked Some");
                base_ops = next_ops;
                task_version_delta = next_delta;
                if !std::ptr::eq(next_ops, bare_ops) {
                    fallback = Some((bare_ops, 0, bare_ops));
                }
            }
            Err(err) => return Err(format_commit_err(err)),
        }
    }
}
