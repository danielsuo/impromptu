//! Store-driven post-commit [`AfterCommitHandler`] implementations for `packages/tasks`,
//! replacing legacy monolith / `store.commit.after` hooks so `imp agent` runs them over
//! pure Store SSE:
//! 1. [`ReviewGateAfterCommitHandler`] (`tasks.review_gate`): reviewer auto-assignment on
//!    `status:in_review` + verdict edge (`approves` / `requests_changes`) tally and status flip.
//! 2. [`HumanReplyWaitAfterCommitHandler`] (`tasks.human_reply_waits`): clears matching
//!    `waiting:human:*` tags on newly created (`version == 1`) human reply nodes & linked tasks.
//! 3. [`TaskLinkedReviewInboxAfterCommitHandler`] (`tasks.review_inbox_resolver`): resolves pending
//!    task-linked `review_request` inbox nodes on human `task.reviewed` exits from `in_review`.

use crate::review::{is_reserved_store_principal, resolve_actor_controller};
use crate::types::{
    has_tag, is_container_node, status_of_node, TaskStatus, EDGE_KIND_APPROVES,
    EDGE_KIND_ASSIGNED_TO, EDGE_KIND_CLAIMS, EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_REVIEW_BY,
    EDGE_KIND_SUBTASK_OF, EDGE_KIND_WORKING_ON, EVENT_TASK_APPROVED, EVENT_TASK_REVIEWED,
    TAG_BRANCH, TAG_MESSAGE, TAG_SUPERSEDED, TAG_TASK,
};
use impromptu_core::state::{
    is_agent_principal, is_human_principal, normalize_tags, owned_agent_namespace_owner,
    resolve_command_backend, resolve_store_members_caller_auth, AfterCommitContext,
    AfterCommitHandler, AfterCommitRegistry, Caller, CommitError, CommitMeta, CommitOp,
    CommitPrivilege, CommitProvenance, Handle, Node, NodeQuery, Precondition, StoreBackend,
    StoreBackendExt, StoreEvent, StoreEventKind, DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR,
    STORE_PRINCIPAL,
};
use impromptu_core::RefFut;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const HANDLER_TASKS_REVIEW_GATE: &str = "tasks.review_gate";
pub const HANDLER_TASKS_HUMAN_REPLY_WAITS: &str = "tasks.human_reply_waits";
pub const HANDLER_TASKS_REVIEW_INBOX_RESOLVER: &str = "tasks.review_inbox_resolver";
pub const HANDLER_TASKS_TERMINAL_DECISIONS: &str = "tasks.terminal_decisions";

const EVENT_REVIEW_CHANGES_REQUESTED: &str = "review.changes_requested";
const EVENT_WAIT_RESOLVED: &str = "wait.resolved";
const EVENT_REVIEW_RESPONDED: &str = "inbox.review_responded";
const EVENT_DECISION_CLOSED: &str = "decision.closed";
const EVENT_DECISION_APPLIED: &str = "decision.applied";
const EDGE_KIND_INBOX_FOR: &str = "inbox_for";
const EDGE_KIND_REPLIES_TO: &str = "replies_to";
const EDGE_KIND_AWAITS: &str = "awaits";
const EDGE_KIND_RESOLVES: &str = "resolves";
const PROTECTED_ROOT_APPROVALS_NODE_ID: &str = "policy:flywheel.protected_root_approvals";
const TAG_INBOX: &str = "inbox";
const TAG_ACTOR: &str = "actor";
const TAG_RETIRED: &str = "retired";
const TAG_EPHEMERAL: &str = "ephemeral";
const TAG_GOAL: &str = "goal";
const TAG_ATTENTION_PREFIX: &str = "attention:";
const TAG_ORIGIN_EXTERNAL_STORE: &str = "origin:external_store";
const REVOKED_NODE_TAGS: [&str; 4] =
    ["disabled", "status:suspended", "role:revoked", "rbac:denied"];
const MAX_SCAN_LIMIT: usize = 200;
const MAX_THREAD_HOPS: usize = 16;

fn bounded_op_id(prefix: &str, id: &str, extra: u64) -> String {
    let clean: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    format!("{prefix}:{clean}:{extra}")
}

fn norm_actor(raw: &str) -> String {
    let trimmed = raw.trim().strip_prefix("node:").unwrap_or(raw.trim());
    if trimmed.is_empty() || trimmed.contains(':') {
        trimmed.to_ascii_lowercase()
    } else {
        format!("agent:{}", trimmed.to_ascii_lowercase())
    }
}

fn is_reviewable_task(tags: &[String]) -> bool {
    has_tag(tags, TAG_TASK) && !has_tag(tags, TAG_SUPERSEDED)
}

fn has_trimmed_tag_ci(tags: &[String], want: &str) -> bool {
    let want = want.trim();
    !want.is_empty() && tags.iter().any(|t| t.trim().eq_ignore_ascii_case(want))
}

fn is_external_store_origin(tags: &[String]) -> bool {
    has_trimmed_tag_ci(tags, TAG_ORIGIN_EXTERNAL_STORE)
}

fn node_is_deleted_or_revoked(node: &Node) -> bool {
    node.deleted
        || REVOKED_NODE_TAGS
            .iter()
            .any(|t| has_trimmed_tag_ci(&node.tags, t))
}

fn load_actor_nodes(store: &dyn StoreBackend, clean: &str) -> Result<(Option<Node>, Option<Node>), String> {
    let exact = store.node_get(clean)?;
    let lower_id = clean.to_ascii_lowercase();
    let lower = if lower_id != clean {
        store.node_get(&lower_id)?
    } else {
        None
    };
    Ok((exact, lower))
}

fn any_actor_node_revoked(exact: Option<&Node>, lower: Option<&Node>) -> bool {
    exact.is_some_and(node_is_deleted_or_revoked)
        || lower.is_some_and(node_is_deleted_or_revoked)
}

fn payload_provenance_is_untrusted(payload: &Value) -> bool {
    match payload.get("provenance") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => {
            CommitProvenance::parse(s).unwrap_or(CommitProvenance::UntrustedData)
                == CommitProvenance::UntrustedData
        }
        Some(_) => true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HumanActorAuth {
    multi_user: bool,
    is_owner: bool,
    is_admin: bool,
}

/// Fail-closed authority check for a `human:*` actor in post-commit handlers.
///
/// Treats `payload["provenance"]` strictly downward-only: `untrusted_data` or any malformed
/// non-null value skips immediately, while `directive`/`request`/absent/`null` still verify
/// `node:<actor>` (and its lowercase alias), `store_members`, and fallback `store:meta`.
fn resolve_human_actor_auth(
    store: &dyn StoreBackend,
    actor: &str,
    payload: Option<&Value>,
    meta_multi_user: &mut Option<bool>,
) -> Result<Option<HumanActorAuth>, String> {
    let clean = actor.trim();
    if !is_human_principal(clean) || is_reserved_store_principal(clean) {
        return Ok(None);
    }
    if payload.is_some_and(payload_provenance_is_untrusted) {
        return Ok(None);
    }
    let (exact, lower) = load_actor_nodes(store, clean)?;
    if any_actor_node_revoked(exact.as_ref(), lower.as_ref()) {
        return Ok(None);
    }
    if let Some(auth) = resolve_store_members_caller_auth(store, clean)? {
        if clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            || matches!(auth.provenance, None | Some(CommitProvenance::UntrustedData))
        {
            return Ok(None);
        }
        return Ok(Some(HumanActorAuth {
            multi_user: true,
            is_owner: auth.privilege == CommitPrivilege::Owner
                && auth.provenance == Some(CommitProvenance::Directive),
            is_admin: auth.privilege == CommitPrivilege::Admin,
        }));
    }
    let multi_user = match *meta_multi_user {
        Some(v) => v,
        None => {
            let v = store.is_multi_user()?;
            *meta_multi_user = Some(v);
            v
        }
    };
    let is_owner = exact
        .as_ref()
        .is_some_and(|n| has_trimmed_tag_ci(&n.tags, "role:owner"));
    let is_admin = exact
        .as_ref()
        .is_some_and(|n| has_trimmed_tag_ci(&n.tags, "role:admin"));
    if multi_user {
        if clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Ok(None);
        }
        let is_guest = exact
            .as_ref()
            .is_some_and(|n| has_trimmed_tag_ci(&n.tags, "role:guest"))
            || lower
                .as_ref()
                .is_some_and(|n| has_trimmed_tag_ci(&n.tags, "role:guest"));
        if is_guest && !is_owner && !is_admin {
            return Ok(None);
        }
    }
    Ok(Some(HumanActorAuth {
        multi_user,
        is_owner,
        is_admin,
    }))
}

fn is_approver_eligible(
    store: &dyn StoreBackend,
    approver: &str,
    ctrl: Option<&str>,
    meta_multi_user: &mut Option<bool>,
) -> Result<bool, String> {
    let clean = approver.trim();
    if clean.is_empty() || clean == OMITTED_ACTOR || is_reserved_store_principal(clean) {
        return Ok(false);
    }
    if is_human_principal(clean) {
        return Ok(resolve_human_actor_auth(store, clean, None, meta_multi_user)?.is_some());
    }
    if !is_agent_principal(clean) {
        return Ok(false);
    }
    let (exact, lower) = load_actor_nodes(store, clean)?;
    if any_actor_node_revoked(exact.as_ref(), lower.as_ref()) {
        return Ok(false);
    }
    let ns_matches_ctrl = ctrl.is_some_and(|c| {
        owned_agent_namespace_owner(clean).is_some_and(|ns| ns.eq_ignore_ascii_case(c))
    });
    if !ns_matches_ctrl {
        if let Some(auth) = resolve_store_members_caller_auth(store, clean)? {
            if auth.provenance == Some(CommitProvenance::UntrustedData) {
                return Ok(false);
            }
        }
    }
    if let Some(c) = ctrl {
        if resolve_human_actor_auth(store, c, None, meta_multi_user)?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn cached_actor_controller(
    store: &dyn StoreBackend,
    cache: &mut BTreeMap<String, Option<String>>,
    actor: &str,
) -> Result<Option<String>, String> {
    if let Some(hit) = cache.get(actor) {
        return Ok(hit.clone());
    }
    let ctrl = resolve_actor_controller(store, actor)?.map(|c| c.to_ascii_lowercase());
    cache.insert(actor.to_string(), ctrl.clone());
    Ok(ctrl)
}

fn collect_actor_controllers(
    store: &dyn StoreBackend,
    cache: &mut BTreeMap<String, Option<String>>,
    actors: &BTreeSet<String>,
) -> Result<BTreeSet<String>, String> {
    let mut ctrls = BTreeSet::new();
    for actor in actors {
        if let Some(c) = cached_actor_controller(store, cache, actor)? {
            ctrls.insert(c);
        }
    }
    Ok(ctrls)
}

fn explicit_required_approvals(body: &Value) -> Option<usize> {
    body.get("required_approvals")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
}

/// Reviewer assignment mode for [`ReviewGateAfterCommitHandler`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewGateMode {
    #[default]
    None,
    Fixed,
    Pool,
    RoundRobin,
}

/// Configuration for [`ReviewGateAfterCommitHandler`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewGateAfterConfig {
    pub enabled: bool,
    pub default_required_approvals: usize,
    pub block_self_approve: bool,
    pub mode: ReviewGateMode,
    pub reviewers: Vec<String>,
}

impl Default for ReviewGateAfterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_required_approvals: crate::review::DEFAULT_REQUIRED_APPROVALS as usize,
            block_self_approve: true,
            mode: ReviewGateMode::None,
            reviewers: Vec::new(),
        }
    }
}

async fn run_ac_blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("tasks after-commit worker join: {e}"))?
}

/// Store-driven SSE [`AfterCommitHandler`] replacing in-Store `ReviewGate::on_after`.
#[derive(Clone)]
pub struct ReviewGateAfterCommitHandler {
    config: ReviewGateAfterConfig,
}

impl ReviewGateAfterCommitHandler {
    pub fn new(config: ReviewGateAfterConfig) -> Self {
        Self { config }
    }

    fn normalized_reviewers(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for raw in &self.config.reviewers {
            let norm = norm_actor(raw);
            if !norm.is_empty() && seen.insert(norm.clone()) {
                out.push(norm);
            }
        }
        out
    }

    fn effective_required(&self, body: &Value, reviewer_count: usize) -> usize {
        if let Some(req) = explicit_required_approvals(body) {
            return req;
        }
        if reviewer_count > 0 {
            reviewer_count
        } else {
            self.config.default_required_approvals.max(1)
        }
    }

    async fn on_task_in_review(
        &self,
        ctx: &AfterCommitContext,
        ev: &StoreEvent,
        require_added_tag: bool,
    ) -> Result<(), String> {
        if !self.config.enabled
            || self.config.mode == ReviewGateMode::None
            || ev.actor == STORE_PRINCIPAL
        {
            return Ok(());
        }
        if require_added_tag {
            let added_in_review = ev
                .payload
                .get("delta")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|t| t.trim().eq_ignore_ascii_case(TaskStatus::InReview.tag()));
            if !added_in_review {
                return Ok(());
            }
        }
        let task_id = ev.target.trim().strip_prefix("node:").unwrap_or(ev.target.trim());
        if task_id.is_empty() {
            return Ok(());
        }
        let store_arc = resolve_command_backend(ctx.store_backend());
        let handler = self.clone();
        let task_id = task_id.to_string();
        let agent_principal = ctx.agent_principal.clone();
        let ev_seq = ev.seq;
        let Some((preconditions, ops, op_id)) = run_ac_blocking(move || {
            let store = store_arc.as_ref();
            let Some(task) = store.node_get(&task_id)?.filter(|n| !n.deleted) else {
                return Ok(None);
            };
            if !is_reviewable_task(&task.tags)
                || is_external_store_origin(&task.tags)
                || status_of_node(&task) != TaskStatus::InReview
            {
                return Ok(None);
            }
            // Skip containers with live subtask children.
            let dst = Handle::Node(task.id.clone()).as_str();
            let sub_edges = store.edge_list_kind(None, Some(&dst), Some(EDGE_KIND_SUBTASK_OF))?;
            for e in sub_edges {
                if store
                    .node_get(&e.src)?
                    .is_some_and(|c| !c.deleted && !has_tag(&c.tags, TAG_SUPERSEDED))
                {
                    return Ok(None);
                }
            }
            // Preserve existing reviewer assignment.
            let existing_rev_in = store.edge_list_kind(None, Some(&dst), Some(EDGE_KIND_REVIEW_BY))?;
            let existing_rev_out =
                store.edge_list_kind(Some(&task.id), None, Some(EDGE_KIND_REVIEW_BY))?;
            if !existing_rev_in.is_empty() || !existing_rev_out.is_empty() {
                return Ok(None);
            }
            let explicit_req = explicit_required_approvals(&task.body);
            if explicit_req == Some(0) {
                return Ok(None);
            }
            let desired = explicit_req
                .unwrap_or(handler.config.default_required_approvals)
                .max(1);

            let candidates = handler.resolve_candidates(store)?;
            if candidates.is_empty() {
                return Ok(None);
            }
            let excluded = collect_excluded_review_actors(store, &task)?;
            let mut eligible: Vec<String> = candidates
                .into_iter()
                .filter(|c| !excluded.contains(c))
                .collect();
            if handler.config.block_self_approve && !eligible.is_empty() && !excluded.is_empty() {
                let mut ctrl_cache = BTreeMap::new();
                let mut cand_ctrls = Vec::with_capacity(eligible.len());
                let mut any_ctrl = false;
                for cand in eligible {
                    let ctrl = cached_actor_controller(store, &mut ctrl_cache, &cand)?;
                    any_ctrl |= ctrl.is_some();
                    cand_ctrls.push((cand, ctrl));
                }
                eligible = if any_ctrl {
                    let excluded_ctrls =
                        collect_actor_controllers(store, &mut ctrl_cache, &excluded)?;
                    cand_ctrls
                        .into_iter()
                        .filter(|(_, ctrl)| ctrl.as_ref().is_none_or(|c| !excluded_ctrls.contains(c)))
                        .map(|(cand, _)| cand)
                        .collect()
                } else {
                    cand_ctrls.into_iter().map(|(cand, _)| cand).collect()
                };
            }
            if eligible.is_empty() {
                return Ok(None);
            }

            let (picked, next_cursor) = match handler.config.mode {
                ReviewGateMode::None => return Ok(None),
                ReviewGateMode::Fixed => (eligible, None),
                ReviewGateMode::Pool => {
                    let loads = if eligible.len() > desired {
                        count_in_review_loads(store, &eligible, &task.id)?
                    } else {
                        BTreeMap::new()
                    };
                    let mut ranked = eligible;
                    ranked.sort_by(|a, b| {
                        loads
                            .get(a)
                            .copied()
                            .unwrap_or(0)
                            .cmp(&loads.get(b).copied().unwrap_or(0))
                            .then_with(|| a.cmp(b))
                    });
                    ranked.truncate(desired);
                    (ranked, None)
                }
                ReviewGateMode::RoundRobin => {
                    let state_id = format!("state:{}:tasks.review.rr_cursor", agent_principal);
                    let cur_idx = store
                        .node_get(&state_id)?
                        .filter(|n| !n.deleted)
                        .and_then(|n| n.body.get("next").and_then(Value::as_u64))
                        .unwrap_or(0) as usize;
                    let mut chosen = Vec::new();
                    for offset in 0..eligible.len().min(desired) {
                        let idx = (cur_idx + offset) % eligible.len();
                        chosen.push(eligible[idx].clone());
                    }
                    let next = (cur_idx + chosen.len()) % eligible.len();
                    (chosen, Some((state_id, next as u64)))
                }
            };
            if picked.is_empty() {
                return Ok(None);
            }

            let mut preconditions = vec![Precondition::NodeVersion {
                id: task.id.clone(),
                expected: task.version,
            }];
            let mut ops = Vec::with_capacity(picked.len() + 1);
            for rev in picked {
                let r_dst = Handle::parse(&rev)?;
                preconditions.push(Precondition::EdgeExists {
                    src: task.id.clone(),
                    dst: r_dst.clone(),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                    exists: false,
                });
                ops.push(CommitOp::PutEdge {
                    src: task.id.clone(),
                    dst: r_dst,
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                    actor: agent_principal.clone(),
                });
            }
            if let Some((state_id, next_idx)) = next_cursor {
                ops.push(CommitOp::PutNode {
                    id: Some(state_id),
                    tags: vec!["state".to_string()],
                    owner: agent_principal.clone(),
                    body: json!({ "next": next_idx }),
                });
            }
            let op_id = bounded_op_id("rgassign", &task.id, ev_seq);
            Ok(Some((preconditions, ops, op_id)))
        })
        .await?
        else {
            return Ok(());
        };
        match ctx
            .backend
            .commit_with_retry(&preconditions, &ops, &CommitMeta::with_client_op_id(op_id))
            .await
        {
            Ok(_) | Err(CommitError::PreconditionFailed(_)) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn resolve_candidates(&self, store: &dyn StoreBackend) -> Result<Vec<String>, String> {
        let configured = self.normalized_reviewers();
        if !configured.is_empty() {
            if self.config.mode == ReviewGateMode::Fixed {
                return Ok(configured);
            }
            let mut out = Vec::new();
            for cid in configured {
                let unselectable = store.node_get(&cid)?.is_some_and(|n| {
                    node_is_deleted_or_revoked(&n) || has_tag(&n.tags, TAG_RETIRED)
                });
                if !unselectable {
                    out.push(cid);
                }
            }
            return Ok(out);
        }
        let mut exclude_tags = vec![TAG_RETIRED.into(), TAG_EPHEMERAL.into()];
        exclude_tags.extend(REVOKED_NODE_TAGS.iter().map(|t| (*t).to_string()));
        let nodes = store.node_query(NodeQuery {
            tags: vec![TAG_ACTOR.into(), "role:reviewer".into()],
            exclude_tags,
            limit: Some(MAX_SCAN_LIMIT),
            ..Default::default()
        })?;
        let mut set = BTreeSet::new();
        for n in nodes {
            if !node_is_deleted_or_revoked(&n) {
                set.insert(norm_actor(&n.id));
            }
        }
        Ok(set.into_iter().collect())
    }

    async fn on_verdict_edge(
        &self,
        ctx: &AfterCommitContext,
        ev: &StoreEvent,
        is_edge_put: bool,
    ) -> Result<(), String> {
        if !self.config.enabled {
            return Ok(());
        }
        let kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
        if !matches!(kind, EDGE_KIND_APPROVES | EDGE_KIND_REQUESTS_CHANGES) {
            return Ok(());
        }
        let reviewer = ev
            .payload
            .get("src")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let raw_dst = ev.payload.get("dst").and_then(Value::as_str).unwrap_or("");
        let task_id = raw_dst
            .trim()
            .strip_prefix("node:")
            .unwrap_or(raw_dst.trim())
            .to_string();
        if task_id.is_empty() {
            return Ok(());
        }
        let store_arc = resolve_command_backend(ctx.store_backend());
        let handler = self.clone();
        let kind = kind.to_string();
        let agent_principal = ctx.agent_principal.clone();
        let ev_seq = ev.seq;
        let Some((pre, ops, op_id)) = run_ac_blocking(move || {
            let store = store_arc.as_ref();
            let Some(task) = store.node_get(&task_id)?.filter(|n| !n.deleted) else {
                return Ok(None);
            };
            if !is_reviewable_task(&task.tags) {
                return Ok(None);
            }
            let cur_status = status_of_node(&task);

            if is_edge_put && kind == EDGE_KIND_REQUESTS_CHANGES {
                let mut ops = retract_opposite_verdict_ops(
                    store,
                    &task.id,
                    &reviewer,
                    EDGE_KIND_APPROVES,
                    &agent_principal,
                )?;
                if matches!(cur_status, TaskStatus::InReview | TaskStatus::Approved) {
                    append_status_flip_ops(
                        &mut ops,
                        &task,
                        TaskStatus::InProgress,
                        &agent_principal,
                    )?;
                }
                let ev_payload = json!({
                    "task_id": task.id,
                    "reviewer": reviewer,
                    "owner": task.owner,
                    "source_seq": ev_seq,
                });
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_REVIEW_CHANGES_REQUESTED.into(),
                    target: task.id.clone(),
                    payload: ev_payload,
                    actor: agent_principal.clone(),
                });
                let op_id = bounded_op_id("rgchg", &task.id, ev_seq);
                return Ok(Some((
                    Precondition::NodeVersion {
                        id: task.id,
                        expected: task.version,
                    },
                    ops,
                    op_id,
                )));
            }

            let mut ops = if is_edge_put && kind == EDGE_KIND_APPROVES {
                retract_opposite_verdict_ops(
                    store,
                    &task.id,
                    &reviewer,
                    EDGE_KIND_REQUESTS_CHANGES,
                    &agent_principal,
                )?
            } else {
                Vec::new()
            };

            if cur_status == TaskStatus::InReview {
                let dst = Handle::Node(task.id.clone()).as_str();
                let mut raw_approvers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
                for e in store.edge_list_kind(None, Some(&dst), Some(EDGE_KIND_APPROVES))? {
                    let trimmed = e.src.trim();
                    let stripped = trimmed.strip_prefix("node:").unwrap_or(trimmed).trim();
                    if stripped.is_empty()
                        || stripped == OMITTED_ACTOR
                        || is_reserved_store_principal(stripped)
                    {
                        continue;
                    }
                    let norm = norm_actor(stripped);
                    let lookup = if stripped.eq_ignore_ascii_case(&norm) {
                        stripped.to_string()
                    } else {
                        norm.clone()
                    };
                    raw_approvers.entry(norm).or_default().insert(lookup);
                }
                let changes_by: BTreeSet<String> = store
                    .edge_list_kind(None, Some(&dst), Some(EDGE_KIND_REQUESTS_CHANGES))?
                    .into_iter()
                    .map(|e| norm_actor(&e.src))
                    .collect();
                let mut reviewers: BTreeSet<String> = store
                    .edge_list_kind(None, Some(&dst), Some(EDGE_KIND_REVIEW_BY))?
                    .into_iter()
                    .map(|e| norm_actor(&e.src))
                    .collect();
                for e in store.edge_list_kind(Some(&task.id), None, Some(EDGE_KIND_REVIEW_BY))? {
                    reviewers.insert(norm_actor(&e.dst));
                }
                for c in &changes_by {
                    raw_approvers.remove(c);
                }
                let excluded = if handler.config.block_self_approve {
                    let excluded = collect_excluded_review_actors(store, &task)?;
                    for actor in &excluded {
                        raw_approvers.remove(actor);
                    }
                    excluded
                } else {
                    BTreeSet::new()
                };
                let mut approvers = BTreeSet::new();
                if changes_by.is_empty() && !raw_approvers.is_empty() {
                    let mut ctrl_cache = BTreeMap::new();
                    let mut meta_multi_user = None;
                    let mut app_ctrls = Vec::with_capacity(raw_approvers.len());
                    let mut any_ctrl = false;
                    for (norm, lookups) in raw_approvers {
                        let mut ctrl = cached_actor_controller(store, &mut ctrl_cache, &norm)?;
                        let mut eligible = true;
                        for lookup in &lookups {
                            if ctrl.is_none() && lookup != &norm {
                                ctrl = cached_actor_controller(store, &mut ctrl_cache, lookup)?;
                            }
                            if !is_approver_eligible(
                                store,
                                lookup,
                                ctrl.as_deref(),
                                &mut meta_multi_user,
                            )? {
                                eligible = false;
                                break;
                            }
                        }
                        if eligible {
                            any_ctrl |= ctrl.is_some();
                            app_ctrls.push((norm, ctrl));
                        }
                    }
                    if handler.config.block_self_approve && any_ctrl {
                        let excluded_ctrls =
                            collect_actor_controllers(store, &mut ctrl_cache, &excluded)?;
                        let mut seen_ctrls = BTreeSet::new();
                        for (a, ctrl) in app_ctrls {
                            if let Some(c) = ctrl {
                                if excluded_ctrls.contains(&c) || !seen_ctrls.insert(c) {
                                    continue;
                                }
                            }
                            approvers.insert(a);
                        }
                    } else {
                        approvers.extend(app_ctrls.into_iter().map(|(a, _)| a));
                    }
                }
                let needed = handler.effective_required(&task.body, reviewers.len()).max(1);
                if changes_by.is_empty() && approvers.len() >= needed {
                    append_status_flip_ops(
                        &mut ops,
                        &task,
                        TaskStatus::Approved,
                        &agent_principal,
                    )?;
                    let approver_list: Vec<String> = approvers.into_iter().collect();
                    ops.push(CommitOp::EmitEvent {
                        kind: EVENT_TASK_APPROVED.into(),
                        target: task.id.clone(),
                        payload: json!({
                            "task_id": task.id,
                            "owner": task.owner,
                            "approvers": approver_list,
                            "required_approvals": needed,
                            "source_seq": ev_seq,
                        }),
                        actor: agent_principal.clone(),
                    });
                }
            }
            if ops.is_empty() {
                return Ok(None);
            }
            let op_id = bounded_op_id("rgapp", &task.id, ev_seq);
            Ok(Some((
                Precondition::NodeVersion {
                    id: task.id,
                    expected: task.version,
                },
                ops,
                op_id,
            )))
        })
        .await?
        else {
            return Ok(());
        };
        match ctx
            .backend
            .commit_with_retry(&[pre], &ops, &CommitMeta::with_client_op_id(op_id))
            .await
        {
            Ok(_) | Err(CommitError::PreconditionFailed(_)) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

impl AfterCommitHandler for ReviewGateAfterCommitHandler {
    fn name(&self) -> &str {
        HANDLER_TASKS_REVIEW_GATE
    }

    fn handles_event(&self, event: &StoreEvent) -> bool {
        matches!(
            StoreEventKind::parse(&event.kind),
            Some(
                StoreEventKind::NodePut
                    | StoreEventKind::NodeTagsAdded
                    | StoreEventKind::EdgePut
                    | StoreEventKind::EdgeDeleted
            )
        )
    }

    fn on_event<'a>(
        &'a self,
        ctx: &'a AfterCommitContext,
        event: &'a StoreEvent,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            if ctx.backend.is_read_only() {
                return Ok(());
            }
            match StoreEventKind::parse(&event.kind) {
                Some(StoreEventKind::NodePut) => self.on_task_in_review(ctx, event, false).await,
                Some(StoreEventKind::NodeTagsAdded) => self.on_task_in_review(ctx, event, true).await,
                Some(StoreEventKind::EdgePut) => self.on_verdict_edge(ctx, event, true).await,
                Some(StoreEventKind::EdgeDeleted) => self.on_verdict_edge(ctx, event, false).await,
                _ => Ok(()),
            }
        })
    }
}

fn collect_excluded_review_actors(store: &dyn StoreBackend, task: &Node) -> Result<BTreeSet<String>, String> {
    let mut excluded = BTreeSet::new();
    let add = |set: &mut BTreeSet<String>, raw: &str| {
        let trimmed = raw.trim();
        let stripped = trimmed.strip_prefix("node:").unwrap_or(trimmed).trim();
        if stripped.is_empty()
            || stripped == OMITTED_ACTOR
            || is_reserved_store_principal(stripped)
        {
            return;
        }
        let n = norm_actor(stripped);
        if !n.is_empty() && !is_reserved_store_principal(&n) {
            set.insert(n);
        }
    };
    add(&mut excluded, &task.owner);
    if let Some(raw) = task.body.get("owner").and_then(Value::as_str) {
        add(&mut excluded, raw);
    }
    for key in ["created_by", "creator", "dispatched_worker"] {
        if let Some(raw) = task.body.get(key).and_then(Value::as_str) {
            add(&mut excluded, raw);
        }
    }
    if let Some(arr) = task.body.get("dispatched_workers").and_then(Value::as_array) {
        for raw in arr.iter().filter_map(Value::as_str) {
            add(&mut excluded, raw);
        }
    }
    let dst = Handle::Node(task.id.clone()).as_str();
    for kind in [EDGE_KIND_WORKING_ON, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_CLAIMS] {
        for e in store.edge_list_kind(None, Some(&dst), Some(kind))? {
            add(&mut excluded, &e.src);
        }
        for e in store.edge_list_kind(Some(&task.id), None, Some(kind))? {
            add(&mut excluded, &e.dst);
        }
    }
    Ok(excluded)
}

fn count_in_review_loads(
    store: &dyn StoreBackend,
    candidates: &[String],
    exclude_task_id: &str,
) -> Result<BTreeMap<String, usize>, String> {
    let mut loads = BTreeMap::new();
    for cand in candidates {
        let mut task_ids = BTreeSet::new();
        for e in store.edge_list_kind(None, Some(cand), Some(EDGE_KIND_REVIEW_BY))? {
            if e.src != exclude_task_id {
                task_ids.insert(e.src);
            }
        }
        for e in store.edge_list_kind(Some(cand), None, Some(EDGE_KIND_REVIEW_BY))? {
            let tid = e.dst.strip_prefix("node:").unwrap_or(&e.dst);
            if tid != exclude_task_id {
                task_ids.insert(tid.to_string());
            }
        }
        let mut count = 0usize;
        for tid in task_ids {
            if let Some(n) = store.node_get(&tid)? {
                if !n.deleted
                    && is_reviewable_task(&n.tags)
                    && status_of_node(&n) == TaskStatus::InReview
                {
                    count += 1;
                }
            }
        }
        loads.insert(cand.clone(), count);
    }
    Ok(loads)
}

fn retract_opposite_verdict_ops(
    store: &dyn StoreBackend,
    task_id: &str,
    reviewer: &str,
    opposite_kind: &str,
    actor: &str,
) -> Result<Vec<CommitOp>, String> {
    let norm_rev = norm_actor(reviewer);
    let dst = Handle::Node(task_id.to_string()).as_str();
    let mut ops = Vec::new();
    for e in store.edge_list_kind(None, Some(&dst), Some(opposite_kind))? {
        if norm_actor(&e.src) == norm_rev {
            ops.push(CommitOp::DeleteEdge {
                src: e.src,
                dst: Handle::Node(task_id.to_string()),
                kind: Some(opposite_kind.into()),
                actor: actor.to_string(),
            });
        }
    }
    Ok(ops)
}

fn append_status_flip_ops(
    ops: &mut Vec<CommitOp>,
    task: &Node,
    next: TaskStatus,
    actor: &str,
) -> Result<(), String> {
    let old_status_tags: Vec<String> = task
        .tags
        .iter()
        .filter(|t| t.starts_with("status:") && *t != next.tag())
        .cloned()
        .collect();
    if !old_status_tags.is_empty() {
        ops.push(CommitOp::RemoveTags {
            id: task.id.clone(),
            tags: old_status_tags,
            actor: actor.to_string(),
        });
    }
    if !has_tag(&task.tags, next.tag()) {
        ops.push(CommitOp::AddTags {
            id: task.id.clone(),
            tags: vec![next.tag().to_string()],
            actor: actor.to_string(),
        });
    }
    ops.push(CommitOp::PatchNode {
        id: task.id.clone(),
        patch: json!({ "status": next.as_str() }),
        actor: actor.to_string(),
    });
    Ok(())
}

/// Optional L2 hook allowing `imp` / `packages/swarm` to plug `resolve_human_reply_waits_in_store`
/// (which owns `waiting:*` tag semantics) into [`HumanReplyWaitAfterCommitHandler`].
pub type HumanReplyWaitDelegate =
    Arc<dyn Fn(&dyn StoreBackend, &Caller, &Node) -> Result<usize, String> + Send + Sync>;

/// Store-driven SSE [`AfterCommitHandler`] clearing matching human reply waits (`awaits` edges,
/// `waiting_on`, and optional `packages/swarm` wait-tag delegate) when a newly created
/// (`version == 1`) human reply node is committed.
#[derive(Default, Clone)]
pub struct HumanReplyWaitAfterCommitHandler {
    delegate: Option<HumanReplyWaitDelegate>,
}

impl HumanReplyWaitAfterCommitHandler {
    pub fn with_delegate(delegate: HumanReplyWaitDelegate) -> Self {
        Self {
            delegate: Some(delegate),
        }
    }
}

fn is_human_wait_target(raw: &str) -> bool {
    let t = raw.trim().to_ascii_lowercase();
    t.starts_with("human:") || t == "role:owner" || t == "role:admin"
}

fn is_synthetic_status_prefix(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("[task] ")
        || trimmed.starts_with("[goal] ")
        || trimmed.starts_with("[flywheel] ")
}

fn is_non_human_or_synthetic_reply(body: &Value) -> bool {
    if body
        .get("author")
        .and_then(Value::as_str)
        .is_some_and(|a| {
            let low = a.trim().to_ascii_lowercase();
            low.starts_with("agent:") || low == "flywheel" || low == "store"
        })
    {
        return true;
    }
    let has_human_author = body
        .get("author")
        .and_then(Value::as_str)
        .is_some_and(|a| a.trim().to_ascii_lowercase().starts_with("human:"));
    !has_human_author
        && ["body", "text"]
            .into_iter()
            .filter_map(|k| body.get(k).and_then(Value::as_str))
            .any(is_synthetic_status_prefix)
}

fn normalize_node_ref(raw: &str) -> Option<String> {
    let t = raw.trim();
    let stripped = t.strip_prefix("node:").unwrap_or(t).trim();
    (!stripped.is_empty()).then(|| stripped.to_string())
}

fn reply_parent_refs(
    store: &dyn StoreBackend,
    msg: &Node,
) -> Result<(Vec<String>, Option<String>), String> {
    let mut parents = Vec::new();
    let mut push = |id: String| {
        if id != msg.id && !parents.contains(&id) {
            parents.push(id);
        }
    };
    for k in [
        "replyTo",
        "reply_to_id",
        "parent_id",
        "parentId",
        "parent",
        "thread_id",
        "threadId",
    ] {
        if let Some(id) = msg.body.get(k).and_then(Value::as_str).and_then(normalize_node_ref) {
            push(id);
        }
    }
    let explicit_node = ["node_id", "nodeId"]
        .into_iter()
        .find_map(|k| msg.body.get(k).and_then(Value::as_str).and_then(normalize_node_ref))
        .filter(|id| id != &msg.id);
    if let Some(ref nid) = explicit_node {
        push(nid.clone());
    }
    for e in store.edge_list_kind(Some(&msg.id), None, Some(EDGE_KIND_REPLIES_TO))? {
        if let Some(id) = normalize_node_ref(&e.dst) {
            push(id);
        }
    }
    Ok((parents, explicit_node))
}

fn walk_to_thread_root(store: &dyn StoreBackend, start: Node) -> Result<Option<Node>, String> {
    let mut cur = start;
    let mut seen = BTreeSet::from([cur.id.clone()]);
    for _ in 0..MAX_THREAD_HOPS {
        if has_tag(&cur.tags, TAG_BRANCH) {
            break;
        }
        let mut next_node = None;
        for k in ["replyTo", "reply_to_id", "parent_id", "parentId", "parent", "thread_id", "threadId"] {
            if let Some(nid) = cur.body.get(k).and_then(Value::as_str).and_then(normalize_node_ref)
            {
                if nid != cur.id && !seen.contains(&nid) {
                    if let Some(p) = store.node_get(&nid)?.filter(|n| !n.deleted) {
                        next_node = Some(p);
                        break;
                    }
                }
            }
        }
        if next_node.is_none() {
            for e in store.edge_list_kind(Some(&cur.id), None, Some(EDGE_KIND_REPLIES_TO))? {
                if let Some(nid) = normalize_node_ref(&e.dst).filter(|id| !seen.contains(id)) {
                    if let Some(p) = store.node_get(&nid)?.filter(|n| !n.deleted) {
                        next_node = Some(p);
                        break;
                    }
                }
            }
        }
        let Some(parent) = next_node else {
            break;
        };
        seen.insert(parent.id.clone());
        cur = parent;
    }
    Ok((!cur.deleted).then_some(cur))
}

fn work_links_to_root(
    store: &dyn StoreBackend,
    node: &Node,
    root_id: &str,
    parents: &BTreeSet<String>,
) -> Result<bool, String> {
    for k in [
        "discussion_thread_id",
        "origin_thread_id",
        "origin_message_id",
        "activity_thread_id",
        "thread_id",
        "source_post_id",
    ] {
        if let Some(id) = node.body.get(k).and_then(Value::as_str).and_then(normalize_node_ref) {
            if id == root_id || parents.contains(&id) {
                return Ok(true);
            }
            if let Some(ln) = store.node_get(&id)?.filter(|n| !n.deleted) {
                if walk_to_thread_root(store, ln)?.is_some_and(|r| r.id == root_id) {
                    return Ok(true);
                }
            }
        }
    }
    for e in store.edge_list(Some(&node.id), None)? {
        if let Some(id) = normalize_node_ref(&e.dst) {
            if id == root_id || parents.contains(&id) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn compute_human_clear_targets(
    actor: &str,
    msg: &Node,
    thread_root: Option<&Node>,
    auth: HumanActorAuth,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let actor_low = actor.trim().to_ascii_lowercase();
    if !is_human_principal(&actor_low) {
        return out;
    }
    out.insert(actor_low.clone());
    if !auth.multi_user && actor_low == DEFAULT_HUMAN_PRINCIPAL {
        out.insert(DEFAULT_HUMAN_PRINCIPAL.to_string());
        out.insert("role:owner".to_string());
        if let Some(author) = msg.body.get("author").and_then(Value::as_str) {
            let al = author.trim().to_ascii_lowercase();
            if is_human_principal(&al) {
                out.insert(al);
            }
        }
    } else if !auth.multi_user {
        let root_matches_owner = thread_root.is_some_and(|root| {
            root.owner.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                && root
                    .body
                    .get("author")
                    .and_then(Value::as_str)
                    .is_some_and(|a| a.trim().to_ascii_lowercase() == actor_low)
        });
        if auth.is_owner || root_matches_owner {
            out.insert(DEFAULT_HUMAN_PRINCIPAL.to_string());
        }
    } else {
        if auth.is_owner {
            out.insert("role:owner".to_string());
        }
        if auth.is_admin {
            out.insert("role:admin".to_string());
        }
    }
    out
}

impl AfterCommitHandler for HumanReplyWaitAfterCommitHandler {
    fn name(&self) -> &str {
        HANDLER_TASKS_HUMAN_REPLY_WAITS
    }

    fn handles_event(&self, event: &StoreEvent) -> bool {
        event.kind == StoreEventKind::NodePut.as_str() && is_human_principal(&event.actor)
    }

    fn on_event<'a>(
        &'a self,
        ctx: &'a AfterCommitContext,
        event: &'a StoreEvent,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            if ctx.backend.is_read_only() {
                return Ok(());
            }
            let ev_ver = event
                .payload
                .get("version")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            if ev_ver != 1 {
                return Ok(());
            }
            let msg_id = event.target.trim().strip_prefix("node:").unwrap_or(event.target.trim());
            if msg_id.is_empty() {
                return Ok(());
            }
            let store_arc = resolve_command_backend(ctx.store_backend());
            let msg_id = msg_id.to_string();
            let delegate = self.delegate.clone();
            let agent_principal = ctx.agent_principal.clone();
            let ev_actor = event.actor.clone();
            let ev_payload = event.payload.clone();
            let ev_seq = event.seq;
            let planned = run_ac_blocking(move || {
                let store = store_arc.as_ref();
                let mut planned = Vec::new();
                let Some(msg) = store.node_get(&msg_id)?.filter(|n| !n.deleted) else {
                    return Ok(Vec::new());
                };
                if msg.version != 1
                    || !has_tag(&msg.tags, TAG_MESSAGE)
                    || has_tag(&msg.tags, TAG_ACTOR)
                    || has_tag(&msg.tags, TAG_INBOX)
                    || is_external_store_origin(&msg.tags)
                    || !is_human_principal(&msg.owner)
                    || is_non_human_or_synthetic_reply(&msg.body)
                {
                    return Ok(Vec::new());
                }
                let Some(actor_auth) =
                    resolve_human_actor_auth(store, &ev_actor, Some(&ev_payload), &mut None)?
                else {
                    return Ok(Vec::new());
                };
                if let Some(ref delegate) = delegate {
                    let caller = Caller::new(&agent_principal);
                    delegate(store, &caller, &msg)?;
                    return Ok(Vec::new());
                }
                let (parents, explicit_node) = reply_parent_refs(store, &msg)?;
                if parents.is_empty() {
                    return Ok(Vec::new());
                }
                let parent_set: BTreeSet<String> = parents.iter().cloned().collect();
                let mut thread_root = None;
                for pid in &parents {
                    if let Some(p) = store.node_get(pid)?.filter(|n| !n.deleted) {
                        thread_root = walk_to_thread_root(store, p)?;
                        break;
                    }
                }
                let in_isolated_branch = thread_root
                    .as_ref()
                    .is_some_and(|r| has_tag(&r.tags, TAG_BRANCH));
                let clear_targets =
                    compute_human_clear_targets(&ev_actor, &msg, thread_root.as_ref(), actor_auth);
                if clear_targets.is_empty() {
                    return Ok(Vec::new());
                }

                let mut cand_map = BTreeMap::new();
                for target in &clear_targets {
                    for edge in store.edge_list_kind(None, Some(target), Some(EDGE_KIND_AWAITS))? {
                        if let Some(n) = store.node_get(&edge.src)?.filter(|n| !n.deleted) {
                            cand_map.insert(n.id.clone(), n);
                        }
                    }
                }
                for n in store.node_query(NodeQuery {
                    tags: vec![TAG_TASK.into()],
                    limit: Some(MAX_SCAN_LIMIT),
                    ..Default::default()
                })? {
                    if !n.deleted
                        && n.body
                            .get("waiting_on")
                            .and_then(Value::as_array)
                            .is_some_and(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .any(|w| clear_targets.contains(&w.trim().to_ascii_lowercase()))
                            })
                    {
                        cand_map.insert(n.id.clone(), n);
                    }
                }

                for cand in cand_map.into_values() {
                    if cand.deleted
                        || cand.id == msg.id
                        || has_tag(&cand.tags, TAG_ACTOR)
                        || has_tag(&cand.tags, TAG_INBOX)
                    {
                        continue;
                    }
                    let is_work = has_tag(&cand.tags, TAG_TASK) || has_tag(&cand.tags, TAG_GOAL);
                    let matched = if is_work {
                        let st = status_of_node(&cand);
                        if in_isolated_branch
                            || is_container_node(&cand)
                            || st.is_terminal()
                            || has_tag(&cand.tags, TAG_SUPERSEDED)
                        {
                            false
                        } else if let Some(ref wid) = explicit_node {
                            cand.id == *wid
                        } else {
                            thread_root
                                .as_ref()
                                .is_some_and(|r| work_links_to_root(store, &cand, &r.id, &parent_set).unwrap_or(false))
                        }
                    } else if has_tag(&cand.tags, TAG_MESSAGE) {
                        match thread_root.as_ref() {
                            Some(root) => {
                                cand.id == root.id
                                    || walk_to_thread_root(store, cand.clone())?.is_some_and(|r| r.id == root.id)
                            }
                            None => !in_isolated_branch && parent_set.contains(&cand.id),
                        }
                    } else {
                        false
                    };
                    if !matched {
                        continue;
                    }

                    let awaits_edges = store.edge_list_kind(Some(&cand.id), None, Some(EDGE_KIND_AWAITS))?;
                    let mut cleared_targets = BTreeSet::new();
                    let mut ops = Vec::new();
                    let mut has_remaining_human_edge = false;
                    for edge in &awaits_edges {
                        let dst_low = edge.dst.trim().to_ascii_lowercase();
                        if clear_targets.contains(&dst_low) {
                            if let Ok(dst_handle) = Handle::parse(&edge.dst) {
                                cleared_targets.insert(dst_low);
                                ops.push(CommitOp::DeleteEdge {
                                    src: cand.id.clone(),
                                    dst: dst_handle,
                                    kind: Some(EDGE_KIND_AWAITS.to_string()),
                                    actor: agent_principal.clone(),
                                });
                            }
                        } else if is_human_wait_target(&dst_low) {
                            has_remaining_human_edge = true;
                        }
                    }

                    let mut has_remaining_human_body = false;
                    if let Some(arr) = cand.body.get("waiting_on").and_then(Value::as_array) {
                        let mut remaining_wo = Vec::new();
                        for v in arr {
                            if let Some(s) = v.as_str() {
                                let sl = s.trim().to_ascii_lowercase();
                                if clear_targets.contains(&sl) {
                                    cleared_targets.insert(sl);
                                    continue;
                                }
                                if is_human_wait_target(&sl) {
                                    has_remaining_human_body = true;
                                }
                            }
                            remaining_wo.push(v.clone());
                        }
                        if !cleared_targets.is_empty() {
                            ops.push(CommitOp::PatchNode {
                                id: cand.id.clone(),
                                patch: json!({ "waiting_on": remaining_wo }),
                                actor: agent_principal.clone(),
                            });
                        }
                    }
                    if cleared_targets.is_empty() {
                        continue;
                    }
                    if !has_remaining_human_edge
                        && !has_remaining_human_body
                        && has_tag(&cand.tags, "attention:human")
                    {
                        ops.push(CommitOp::RemoveTags {
                            id: cand.id.clone(),
                            tags: vec!["attention:human".to_string()],
                            actor: agent_principal.clone(),
                        });
                    }
                    for target in &cleared_targets {
                        ops.push(CommitOp::EmitEvent {
                            kind: EVENT_WAIT_RESOLVED.into(),
                            actor: agent_principal.clone(),
                            target: cand.id.clone(),
                            payload: json!({
                                "node_id": cand.id,
                                "wait_target": target,
                                "reason": "replied",
                                "resolved_by": ev_actor,
                            }),
                        });
                    }
                    let op_id = bounded_op_id("hrwait", &cand.id, ev_seq);
                    planned.push((
                        Precondition::NodeVersion {
                            id: cand.id.clone(),
                            expected: cand.version,
                        },
                        ops,
                        op_id,
                    ));
                }
                Ok(planned)
            })
            .await?;
            for (pre, ops, op_id) in planned {
                let _ = ctx
                    .backend
                    .commit_with_retry(&[pre], &ops, &CommitMeta::with_client_op_id(op_id))
                    .await;
            }
            Ok(())
        })
    }
}

/// Store-driven SSE [`AfterCommitHandler`] resolving pending task-linked `review_request` inbox
/// nodes after a human `task.reviewed` exits `in_review`.
pub struct TaskLinkedReviewInboxAfterCommitHandler;

fn parse_review_verdict(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "approve" | "approved" => Some("approve"),
        "changes" | "request_changes" | "reject" => Some("changes"),
        _ => None,
    }
}

fn inbox_body_refs_task(body: &Value, tid: &str) -> bool {
    ["task_id", "target_ref", "node_id"].into_iter().any(|k| {
        body.get(k).and_then(Value::as_str).is_some_and(|raw| {
            let t = raw.trim();
            t.strip_prefix("node:").unwrap_or(t).trim() == tid
        })
    })
}

fn is_pending_review_request_inbox(node: &Node) -> bool {
    if node.deleted
        || has_tag(&node.tags, TAG_TASK)
        || !has_tag(&node.tags, TAG_INBOX)
        || node
            .tags
            .iter()
            .any(|t| t.starts_with("status:") && t != "status:pending")
    {
        return false;
    }
    let kind_ok = node
        .body
        .get("inbox_kind")
        .or_else(|| node.body.get("kind"))
        .and_then(Value::as_str)
        .is_some_and(|k| k.trim().eq_ignore_ascii_case("review_request"));
    let status_ok = node
        .body
        .get("status")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().eq_ignore_ascii_case("pending"));
    kind_ok && status_ok
}

impl AfterCommitHandler for TaskLinkedReviewInboxAfterCommitHandler {
    fn name(&self) -> &str {
        HANDLER_TASKS_REVIEW_INBOX_RESOLVER
    }

    fn handles_event(&self, event: &StoreEvent) -> bool {
        event.kind == EVENT_TASK_REVIEWED && is_human_principal(&event.actor)
    }

    fn on_event<'a>(
        &'a self,
        ctx: &'a AfterCommitContext,
        event: &'a StoreEvent,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            if ctx.backend.is_read_only() {
                return Ok(());
            }
            if event
                .payload
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("in_review"))
            {
                return Ok(());
            }
            let Some(verdict) = event
                .payload
                .get("verdict")
                .and_then(Value::as_str)
                .and_then(parse_review_verdict)
            else {
                return Ok(());
            };
            let raw_tid = event
                .payload
                .get("task_id")
                .or_else(|| event.payload.get("node_id"))
                .and_then(Value::as_str)
                .unwrap_or(&event.target);
            let tid = raw_tid.trim().strip_prefix("node:").unwrap_or(raw_tid.trim());
            if tid.is_empty() {
                return Ok(());
            }
            let store_arc = resolve_command_backend(ctx.store_backend());
            let tid = tid.to_string();
            let ev_actor = event.actor.clone();
            let ev_payload = event.payload.clone();
            let Some(cands) = run_ac_blocking(move || {
                let store = store_arc.as_ref();
                if resolve_human_actor_auth(store, &ev_actor, Some(&ev_payload), &mut None)?
                    .is_none()
                {
                    return Ok(None);
                }
                let Some(task) = store.node_get(&tid)?.filter(|n| !n.deleted) else {
                    return Ok(None);
                };
                if status_of_node(&task) == TaskStatus::InReview {
                    return Ok(None);
                }

                let mut cands = BTreeMap::new();
                let dst = Handle::Node(tid.to_string()).as_str();
                for edge in store.edge_list_kind(None, Some(&dst), Some(EDGE_KIND_INBOX_FOR))? {
                    if let Some(n) = store.node_get(&edge.src)?.filter(|n| !n.deleted) {
                        cands.insert(n.id.clone(), n);
                    }
                }
                let pending = store.node_query(NodeQuery {
                    tags: vec![TAG_INBOX.into()],
                    exclude_tags: vec![
                        "status:resolved".into(),
                        "status:rejected".into(),
                        "status:cancelled".into(),
                        "status:expired".into(),
                        "status:dismissed".into(),
                    ],
                    limit: Some(MAX_SCAN_LIMIT),
                    ..Default::default()
                })?;
                for n in pending {
                    if !n.deleted && !cands.contains_key(&n.id) && inbox_body_refs_task(&n.body, &tid) {
                        cands.insert(n.id.clone(), n);
                    }
                }
                let mut with_awaits = Vec::new();
                for n in cands.into_values() {
                    if !is_pending_review_request_inbox(&n) {
                        continue;
                    }
                    let awaits = store.edge_list_kind(Some(&n.id), None, Some(EDGE_KIND_AWAITS))?;
                    with_awaits.push((n, awaits));
                }
                Ok(Some(with_awaits))
            })
            .await?
            else {
                return Ok(());
            };

            let comment = event
                .payload
                .get("comment")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let resolved_at_ms = if event.created_at > 0 {
                event.created_at
            } else {
                ctx.now_ms
            };

            for (node, awaits_edges) in cands {
                let mut next_tags: Vec<String> = node
                    .tags
                    .iter()
                    .filter(|t| !t.starts_with("status:") && !t.starts_with(TAG_ATTENTION_PREFIX))
                    .cloned()
                    .collect();
                next_tags.push("status:resolved".to_string());
                let next_tags = normalize_tags(&next_tags)?;

                let mut next_body = node.body.clone();
                if let Some(obj) = next_body.as_object_mut() {
                    obj.insert("status".into(), json!("resolved"));
                    obj.insert("verdict".into(), json!(verdict));
                    if let Some(c) = comment {
                        obj.insert("comment".into(), json!(c));
                    }
                    obj.insert("resolved_by".into(), json!(event.actor));
                    obj.insert("resolved_at".into(), json!(resolved_at_ms));
                    obj.insert(
                        "response".into(),
                        json!({ "verdict": verdict, "comment": comment }),
                    );
                }

                let mut ops = vec![
                    CommitOp::PutNode {
                        id: Some(node.id.clone()),
                        tags: next_tags,
                        owner: OMITTED_ACTOR.to_string(),
                        body: next_body,
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_REVIEW_RESPONDED.into(),
                        actor: ctx.agent_principal.clone(),
                        target: node.id.clone(),
                        payload: json!({
                            "node_id": node.id,
                            "verdict": verdict,
                            "comment": comment,
                            "resolved_by": event.actor,
                        }),
                    },
                ];
                let mut cleared_targets = BTreeSet::new();
                for edge in &awaits_edges {
                    if let Ok(dst_handle) = Handle::parse(&edge.dst) {
                        cleared_targets.insert(edge.dst.trim().to_ascii_lowercase());
                        ops.push(CommitOp::DeleteEdge {
                            src: node.id.clone(),
                            dst: dst_handle,
                            kind: Some(EDGE_KIND_AWAITS.to_string()),
                            actor: ctx.agent_principal.clone(),
                        });
                    }
                }
                if !cleared_targets.is_empty() {
                    ops.push(CommitOp::EmitEvent {
                        kind: EVENT_WAIT_RESOLVED.into(),
                        actor: ctx.agent_principal.clone(),
                        target: node.id.clone(),
                        payload: json!({
                            "node_id": node.id,
                            "resolved_by": event.actor,
                            "reason": "review_responded",
                            "cleared_targets": cleared_targets,
                        }),
                    });
                }
                let op_id = bounded_op_id("rvinbox", &node.id, event.seq);
                let _ = ctx
                    .backend
                    .commit_with_retry(
                        &[Precondition::NodeVersion {
                            id: node.id.clone(),
                            expected: node.version,
                        }],
                        &ops,
                        &CommitMeta::with_client_op_id(op_id),
                    )
                    .await;
            }
            Ok(())
        })
    }
}

fn append_clear_awaits_ops(
    store: &dyn StoreBackend,
    node_id: &str,
    actor: &str,
    resolved_by: &str,
    reason: &str,
    ops: &mut Vec<CommitOp>,
) -> Result<(), String> {
    let awaits = store.edge_list_kind(Some(node_id), None, Some(EDGE_KIND_AWAITS))?;
    let mut cleared = BTreeSet::new();
    for edge in &awaits {
        if let Ok(dst_handle) = Handle::parse(&edge.dst) {
            cleared.insert(edge.dst.trim().to_ascii_lowercase());
            ops.push(CommitOp::DeleteEdge {
                src: node_id.to_string(),
                dst: dst_handle,
                kind: Some(EDGE_KIND_AWAITS.to_string()),
                actor: actor.to_string(),
            });
        }
    }
    if !cleared.is_empty() {
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_WAIT_RESOLVED.into(),
            actor: actor.to_string(),
            target: node_id.to_string(),
            payload: json!({
                "node_id": node_id,
                "resolved_by": resolved_by,
                "reason": reason,
                "cleared_targets": cleared,
            }),
        });
    }
    Ok(())
}

const POLICY_KIND_TAG: &str = "kind:policy";

struct PlannedDecisionCommit {
    pre: Vec<Precondition>,
    ops: Vec<CommitOp>,
    op_id: String,
    /// True when cancelling an open/clarifying decision not owned by the acting non-human agent;
    /// if the server rejects it with `PermissionDenied`, the server-side `packages/swarm`
    /// `store.after_commit` hook owns the `STORE_PRINCIPAL` cancellation.
    defer_non_owner_deny: bool,
}

fn actor_owns_decision(actor: &str, owner: &str) -> bool {
    let o = owner.trim();
    !o.is_empty()
        && (o == actor
            || impromptu_core::state::canonical_caller_principal(o).is_ok_and(|c| c == actor))
}

fn plan_cancel_open_decision(
    store: &dyn StoreBackend,
    dec: &Node,
    actor: &str,
    reason: &str,
    op_prefix: &str,
    now_ms: i64,
) -> Result<Option<PlannedDecisionCommit>, String> {
    if is_external_store_origin(&dec.tags) {
        return Ok(None);
    }
    let Some(prev_status) = crate::engine::canonical_decision_status_of_node(dec) else {
        return Ok(None);
    };
    if !crate::engine::is_open_canonical_decision_node(dec) {
        return Ok(None);
    }
    let mut next_body = dec.body.clone();
    let Some(obj) = next_body.as_object_mut() else {
        return Ok(None);
    };
    obj.insert("status".into(), json!("cancelled"));
    obj.insert("decision_status".into(), json!("cancelled"));
    obj.insert("close_reason".into(), json!(reason));
    obj.insert("closed_at_ms".into(), json!(now_ms));
    obj.insert("closed_by".into(), json!(actor));
    let mut raw_tags: Vec<String> = dec
        .tags
        .iter()
        .filter(|t| !t.starts_with("status:") && !t.starts_with(TAG_ATTENTION_PREFIX))
        .cloned()
        .collect();
    raw_tags.push("status:cancelled".into());
    let next_tags = normalize_tags(&raw_tags)?;
    let mut ops = vec![
        CommitOp::PutNode {
            id: Some(dec.id.clone()),
            tags: next_tags,
            owner: OMITTED_ACTOR.to_string(),
            body: next_body,
        },
        CommitOp::EmitEvent {
            kind: EVENT_DECISION_CLOSED.into(),
            actor: actor.to_string(),
            target: dec.id.clone(),
            payload: json!({
                "node_id": dec.id,
                "request_id": dec.id,
                "status": "cancelled",
                "prev_decision_status": prev_status.as_str(),
                "decision_status": "cancelled",
                "close_reason": reason,
                "actor": actor,
                "closed_by": actor,
                "at_ms": now_ms,
                "handles": [format!("node:{}", dec.id)],
            }),
        },
    ];
    let can_mutate_awaits = is_reserved_store_principal(actor) || is_human_principal(actor);
    if can_mutate_awaits {
        append_clear_awaits_ops(store, &dec.id, actor, actor, "closed", &mut ops)?;
    }
    let op_id = bounded_op_id(op_prefix, &dec.id, dec.version);
    Ok(Some(PlannedDecisionCommit {
        pre: vec![Precondition::NodeVersion {
            id: dec.id.clone(),
            expected: dec.version,
        }],
        ops,
        op_id,
        defer_non_owner_deny: !can_mutate_awaits && !actor_owns_decision(actor, &dec.owner),
    }))
}

fn commit_planned_sync(
    store: &dyn StoreBackend,
    actor: &str,
    plans: Vec<PlannedDecisionCommit>,
) -> Result<usize, String> {
    let mut applied = 0usize;
    for plan in plans {
        match store.commit_with_meta(
            actor,
            &plan.pre,
            &plan.ops,
            &CommitMeta::with_client_op_id(plan.op_id),
        ) {
            Ok(_) => applied += 1,
            Err(CommitError::PreconditionFailed(_)) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(applied)
}

fn plan_terminal_task_decision_cancels(
    store: &dyn StoreBackend,
    task_id: &str,
    actor: &str,
    now_ms: i64,
) -> Result<Vec<PlannedDecisionCommit>, String> {
    let tid = task_id.trim().strip_prefix("node:").unwrap_or(task_id.trim());
    if tid.is_empty() {
        return Ok(Vec::new());
    }
    let Some(task) = store.node_get(tid)?.filter(|n| !n.deleted) else {
        return Ok(Vec::new());
    };
    if !has_tag(&task.tags, TAG_TASK) || is_external_store_origin(&task.tags) {
        return Ok(Vec::new());
    }
    let status = status_of_node(&task);
    let is_superseded = has_tag(&task.tags, TAG_SUPERSEDED);
    if !status.is_terminal() && !is_superseded {
        return Ok(Vec::new());
    }
    let dst = Handle::Node(task.id.clone()).as_str();
    let label = if !status.is_terminal() && is_superseded {
        TAG_SUPERSEDED
    } else {
        status.as_str()
    };
    let reason = format!("task entered terminal status ({label})");
    let mut seen = BTreeSet::new();
    let mut plans = Vec::new();
    for edge in store
        .edge_list_kind(None, Some(&dst), Some(EDGE_KIND_INBOX_FOR))?
        .into_iter()
        .take(MAX_SCAN_LIMIT)
    {
        if !seen.insert(edge.src.clone()) {
            continue;
        }
        let Some(dec) = store.node_get(&edge.src)?.filter(|n| !n.deleted) else {
            continue;
        };
        if let Some(plan) = plan_cancel_open_decision(store, &dec, actor, &reason, "ttermdec", now_ms)?
        {
            plans.push(plan);
        }
    }
    Ok(plans)
}

/// In-process server-side helper that idempotently cancels all `open` / `clarifying` canonical
/// `decision:v1` inbox nodes linked to terminal (or `superseded`) task `task_id` via `inbox_for`
/// (never inventing `chosen_option_id`), deleting their `awaits` edges and emitting
/// `decision.closed`. Do not call directly against `HttpStoreBackend`;
/// [`TaskTerminalDecisionAfterCommitHandler`] commits via `ctx.backend.commit_with_retry` as
/// `ctx.agent_principal` (with non-owned decisions cancelled server-side by `packages/swarm`).
pub fn cancel_terminal_task_decisions(
    store: &dyn StoreBackend,
    task_id: &str,
    now_ms: i64,
) -> Result<usize, String> {
    let plans = plan_terminal_task_decision_cancels(store, task_id, STORE_PRINCIPAL, now_ms)?;
    commit_planned_sync(store, STORE_PRINCIPAL, plans)
}

fn parse_grant_roots(val: &Value) -> Option<(String, String, BTreeSet<String>)> {
    let task_id = val.get("task_id")?.as_str()?.trim();
    let origin_msg = val.get("origin_message_id")?.as_str()?.trim();
    if task_id.is_empty() || origin_msg.is_empty() {
        return None;
    }
    let arr = val.get("roots")?.as_array()?;
    let mut roots = BTreeSet::new();
    for item in arr {
        let r = item.as_str()?.trim().to_ascii_lowercase();
        if !matches!(r.as_str(), "core" | "imp") {
            return None;
        }
        roots.insert(r);
    }
    if roots.is_empty() {
        return None;
    }
    Some((task_id.to_string(), origin_msg.to_string(), roots))
}

fn plan_protected_root_grant_decision_reconciles(
    store: &dyn StoreBackend,
    actor: &str,
    now_ms: i64,
) -> Result<Vec<PlannedDecisionCommit>, String> {
    let Some(policy) = store
        .node_get(PROTECTED_ROOT_APPROVALS_NODE_ID)?
        .filter(|n| !n.deleted)
    else {
        return Ok(Vec::new());
    };
    let Ok(policy_tags) = normalize_tags(&policy.tags) else {
        return Ok(Vec::new());
    };
    if policy_tags.len() != 1 || policy_tags[0] != POLICY_KIND_TAG {
        return Ok(Vec::new());
    }
    let schema_ver = match policy.body.get("schema_version") {
        None => 1,
        Some(v) => match v.as_u64() {
            Some(n) => n,
            None => return Ok(Vec::new()),
        },
    };
    if schema_ver != 1 {
        return Ok(Vec::new());
    }
    let Some(grants_arr) = policy.body.get("grants").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut grants = BTreeMap::new();
    for raw in grants_arr {
        let Some((tid, origin, roots)) = parse_grant_roots(raw) else {
            return Ok(Vec::new());
        };
        grants.insert(tid, (origin, roots));
    }
    let mut plans = Vec::new();
    for (task_id, (grant_origin, grant_roots)) in grants {
        let Some(task) = store.node_get(&task_id)?.filter(|n| {
            !n.deleted && has_tag(&n.tags, TAG_TASK) && !is_external_store_origin(&n.tags)
        }) else {
            continue;
        };
        let task_origin = task
            .body
            .get("origin_message_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if task_origin != Some(grant_origin.as_str()) {
            continue;
        }
        let dst = Handle::Node(task_id.clone());
        let mut seen = BTreeSet::new();
        for edge in store
            .edge_list_kind(None, Some(&dst.as_str()), Some(EDGE_KIND_INBOX_FOR))?
            .into_iter()
            .take(MAX_SCAN_LIMIT)
        {
            if !seen.insert(edge.src.clone()) {
                continue;
            }
            let Some(dec) = store
                .node_get(&edge.src)?
                .filter(|n| !n.deleted && !is_external_store_origin(&n.tags))
            else {
                continue;
            };
            let Some(dec_status) = crate::engine::canonical_decision_status_of_node(&dec) else {
                continue;
            };
            let Some(spec_val) = dec.body.pointer("/metadata/policy_grant") else {
                continue;
            };
            let Some((spec_tid, spec_origin, spec_roots)) = parse_grant_roots(spec_val) else {
                continue;
            };
            if spec_tid != task_id
                || spec_origin != grant_origin
                || !spec_roots.is_subset(&grant_roots)
            {
                continue;
            }
            let option_matches = spec_val
                .get("option_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none_or(|oid| {
                    dec.body
                        .get("chosen_option_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        == Some(oid)
                });
            if dec_status == crate::types::DecisionStatus::Answered && option_matches {
                let status = dec
                    .body
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("responded");
                let mut ops = vec![
                    CommitOp::PatchNode {
                        id: dec.id.clone(),
                        patch: json!({
                            "decision_status": "resolved",
                            "decision_resolved_at_ms": now_ms,
                            "decision_resolved_by": actor,
                            "resolution_note": format!("protected-root grant recorded for {task_id}"),
                        }),
                        actor: actor.to_string(),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_DECISION_APPLIED.into(),
                        actor: actor.to_string(),
                        target: dec.id.clone(),
                        payload: json!({
                            "node_id": dec.id,
                            "request_id": dec.id,
                            "status": status,
                            "prev_decision_status": "answered",
                            "decision_status": "resolved",
                            "actor": actor,
                            "at_ms": now_ms,
                            "handles": [format!("node:{}", dec.id)],
                        }),
                    },
                ];
                if store
                    .edge_list_kind(Some(&dec.id), Some(&dst.as_str()), Some(EDGE_KIND_RESOLVES))?
                    .is_empty()
                {
                    ops.push(CommitOp::PutEdge {
                        actor: actor.to_string(),
                        src: dec.id.clone(),
                        dst: dst.clone(),
                        kind: Some(EDGE_KIND_RESOLVES.into()),
                    });
                }
                let op_id = bounded_op_id("tgrantdec", &dec.id, dec.version);
                plans.push(PlannedDecisionCommit {
                    pre: vec![Precondition::NodeVersion {
                        id: dec.id.clone(),
                        expected: dec.version,
                    }],
                    ops,
                    op_id,
                    defer_non_owner_deny: false,
                });
            } else if dec_status.is_open_or_clarifying() {
                if let Some(plan) = plan_cancel_open_decision(
                    store,
                    &dec,
                    actor,
                    "protected-root grant already recorded",
                    "tgrantcan",
                    now_ms,
                )? {
                    plans.push(plan);
                }
            }
        }
    }
    Ok(plans)
}

/// In-process server-side helper that idempotently reconciles `inbox_for`-linked `decision:v1`
/// nodes carrying `metadata.policy_grant` against live grants in
/// `policy:flywheel.protected_root_approvals`: advances `answered -> resolved`
/// (`decision.applied` + `inbox --resolves--> node:<task_id>`) and cancels still-`open` grant
/// requests as already satisfied. Do not call directly against `HttpStoreBackend`;
/// [`TaskTerminalDecisionAfterCommitHandler`] commits via `ctx.backend.commit_with_retry` as
/// `ctx.agent_principal`. Matching `waiting:external:*` tag removal and non-owned open-decision
/// cancellation are owned server-side by `packages/swarm`.
pub fn reconcile_protected_root_grant_decisions(
    store: &dyn StoreBackend,
    now_ms: i64,
) -> Result<usize, String> {
    let plans = plan_protected_root_grant_decision_reconciles(store, STORE_PRINCIPAL, now_ms)?;
    commit_planned_sync(store, STORE_PRINCIPAL, plans)
}

/// Store-driven SSE [`AfterCommitHandler`] cancelling open `inbox_for`-linked `decision:v1` nodes
/// when a `task` enters a terminal status, and reconciling `policy:flywheel.protected_root_approvals`
/// grant writes against linked `decision:v1` nodes.
pub struct TaskTerminalDecisionAfterCommitHandler;

impl AfterCommitHandler for TaskTerminalDecisionAfterCommitHandler {
    fn name(&self) -> &str {
        HANDLER_TASKS_TERMINAL_DECISIONS
    }

    fn handles_event(&self, event: &StoreEvent) -> bool {
        matches!(
            StoreEventKind::parse(&event.kind),
            Some(StoreEventKind::NodePut | StoreEventKind::NodeTagsAdded)
        ) || event.kind == crate::types::EVENT_TASK_DONE
            || event.kind == crate::types::EVENT_TASK_UPDATED
    }

    fn on_event<'a>(
        &'a self,
        ctx: &'a AfterCommitContext,
        event: &'a StoreEvent,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            if ctx.backend.is_read_only() || payload_provenance_is_untrusted(&event.payload) {
                return Ok(());
            }
            let raw_id = event
                .payload
                .get("task_id")
                .or_else(|| event.payload.get("node_id"))
                .and_then(Value::as_str)
                .unwrap_or(&event.target);
            let target_id = raw_id
                .trim()
                .strip_prefix("node:")
                .unwrap_or(raw_id.trim())
                .to_string();
            if target_id.is_empty() {
                return Ok(());
            }
            let store_arc = resolve_command_backend(ctx.store_backend());
            let now_ms = if event.created_at > 0 {
                event.created_at
            } else {
                ctx.now_ms
            };
            let actor = ctx.agent_principal.trim().to_string();
            if actor.is_empty() || is_reserved_store_principal(&actor) {
                return Err(format!(
                    "{HANDLER_TASKS_TERMINAL_DECISIONS} requires a non-store agent_principal"
                ));
            }
            let plans = run_ac_blocking(move || {
                let store = store_arc.as_ref();
                if target_id == PROTECTED_ROOT_APPROVALS_NODE_ID {
                    plan_protected_root_grant_decision_reconciles(store, &actor, now_ms)
                } else {
                    plan_terminal_task_decision_cancels(store, &target_id, &actor, now_ms)
                }
            })
            .await?;
            for plan in plans {
                match ctx
                    .backend
                    .commit_with_retry(
                        &plan.pre,
                        &plan.ops,
                        &CommitMeta::with_client_op_id(plan.op_id),
                    )
                    .await
                {
                    Ok(_) | Err(CommitError::PreconditionFailed(_)) => {}
                    Err(CommitError::PermissionDenied(_)) if plan.defer_non_owner_deny => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
            Ok(())
        })
    }
}

/// Registers all `tasks` Store-driven [`AfterCommitHandler`] hooks on `registry` with default
/// [`ReviewGateAfterConfig`].
pub fn register_tasks_after_commit(registry: &AfterCommitRegistry) -> Result<(), String> {
    register_tasks_after_commit_with_config(registry, ReviewGateAfterConfig::default())
}

/// Registers all `tasks` Store-driven [`AfterCommitHandler`] hooks on `registry` with an
/// explicit [`ReviewGateAfterConfig`].
pub fn register_tasks_after_commit_with_config(
    registry: &AfterCommitRegistry,
    review_gate: ReviewGateAfterConfig,
) -> Result<(), String> {
    registry.register(Arc::new(ReviewGateAfterCommitHandler::new(review_gate)))?;
    registry.register(Arc::new(HumanReplyWaitAfterCommitHandler::default()))?;
    registry.register(Arc::new(TaskLinkedReviewInboxAfterCommitHandler))?;
    registry.register(Arc::new(TaskTerminalDecisionAfterCommitHandler))?;
    Ok(())
}
