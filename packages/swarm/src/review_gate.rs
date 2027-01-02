//! `ReviewGate` (Store scope): owner/creator/implementer self-approval veto, approval quorum and
//! outstanding `requests_changes` gate on `status:approved`/`status:done`, automatic reviewer
//! assignment (`none` / `fixed` / `pool` / `round_robin`) on `status:in_review` entry, and
//! automatic `status:in_review -> status:approved` / `status:in_progress` transitions.

use crate::actor_bridge::is_actor_node_wakeable;
use crate::actors::{
    canonical_actor_id, is_ephemeral_actor, Actor, TAG_ACTOR, TAG_EPHEMERAL, TAG_RETIRED,
};
use crate::fast_track::{
    extract_change_value_token, extract_pending_change_id, extract_submitted_change_id,
    fast_track_receipt_state_id, is_fast_track_invalidated_for, is_fast_track_receipt_state_id,
    normalize_change_id, select_change_field, FastTrackReceipt, FastTrackStateCheck,
    FastTrackStateReceipt, ReviewFastTrackConfig, BODY_FAST_TRACK_APPROVAL,
    BODY_FAST_TRACK_INVALIDATED,
};
use crate::store_util::{
    has_tag, parse_after_event, parse_before_commit, project_batch_nodes, read_edges, read_node,
    read_nodes, read_state_typed, status_of, ProjectedNode,
};
use crate::task_checks::{check_run_node_id, task_checks, CheckRun, BODY_CHECKS};
use crate::task_dispatch::{
    is_diff_amend_exemption_change, task_terminal_done_resolution, TaskDispatchConfig,
};
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_core::state::{
    check_controller_conflict, effective_controller_backend, effective_controller_state,
};
use impromptu_core::state::{
    is_human_principal, opt_trimmed_str, CommitOp, Handle, Node, Precondition, StoreEvent,
    StoreEventKind, STORE_PRINCIPAL,
};
use impromptu_core::state::{StoreAfterCommit, StoreBackend, StoreBackendExt, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub const REVIEW_GATE_NAME: &str = "review_gate";
pub const EVENT_TASK_APPROVED: &str = "task.approved";
pub const EVENT_REVIEW_CHANGES_REQUESTED: &str = "review.changes_requested";
pub const STATE_REVIEW_RR_CURSOR: &str = "swarm.review.rr_cursor";
pub const DEFAULT_REVIEWER_ROLE_TAG: &str = "role:reviewer";
/// Fail-closed default approval quorum when a task omits `body.required_approvals` and
/// `[plugins.review_gate]` omits `default_required_approvals`.
pub const DEFAULT_REQUIRED_APPROVALS: usize = 1;

fn default_required_approvals() -> usize {
    DEFAULT_REQUIRED_APPROVALS
}

const TAG_ROLE_WORKER: &str = "role:worker";
/// Coordinator role tags permitted to close tasks directly to `status:done` with an explicit
/// terminal-done resolution (mirrors `packages/tasks` `DEFAULT_FORCE_OVERRIDE_ROLES` without adding
/// an L2 crate dependency).
const TERMINAL_CLOSEOUT_ROLES: &[&str] =
    &["role:lead", "role:pm", "role:program_manager", "role:owner", "role:admin"];

pub(crate) fn is_terminal_closeout_coordinator(actor_node: &Node) -> bool {
    !actor_node.deleted
        && has_tag(&actor_node.tags, TAG_ACTOR)
        && !has_tag(&actor_node.tags, TAG_ROLE_WORKER)
        && TERMINAL_CLOSEOUT_ROLES.iter().any(|role| has_tag(&actor_node.tags, role))
}

pub const EDGE_APPROVES: &str = "approves";
pub const EDGE_REQUESTS_CHANGES: &str = "requests_changes";
pub const EDGE_REVIEW_BY: &str = "review_by";
pub const EDGE_WORKING_ON: &str = "working_on";
pub const EDGE_ASSIGNED_TO: &str = "assigned_to";
pub const EDGE_SUBTASK_OF: &str = "subtask_of";

pub(crate) const STATUS_IN_REVIEW_NAME: &str = "in_review";
const STATUS_IN_REVIEW_TAG: &str = "status:in_review";
pub(crate) const STATUS_APPROVED_NAME: &str = "approved";
const STATUS_IN_PROGRESS_NAME: &str = "in_progress";
const STATUS_DONE_NAME: &str = "done";
const REVIEWER_DISCOVERY_LIMIT: usize = 500;

fn default_true() -> bool {
    true
}

/// Reviewer auto-assignment policy mode for [`ReviewGate`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    /// Do not auto-assign reviewers (default; backwards-compatible).
    #[default]
    None,
    /// Assign every eligible actor listed in `reviewers`.
    Fixed,
    /// Assign the least-loaded eligible reviewer(s) by active `status:in_review` task count,
    /// breaking ties deterministically by canonical actor ID.
    Pool,
    /// Rotate across eligible reviewers using the persisted [`STATE_REVIEW_RR_CURSOR`] state key.
    RoundRobin,
}

/// Persisted cursor state for [`ReviewMode::RoundRobin`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundRobinCursor {
    pub next: u64,
}

/// Store-scoped review quorum, reviewer assignment & self-approve veto rule
/// (`name() == "review_gate"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct ReviewGate {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_required_approvals")]
    pub default_required_approvals: usize,
    #[serde(default = "default_true")]
    pub block_self_approve: bool,
    #[serde(default)]
    pub mode: ReviewMode,
    #[serde(default)]
    pub reviewers: Vec<String>,
    /// Host `config.toml` path supplied via `plugin/hello` (or [`Self::with_config_path`]) so
    /// unpinned dynamic auto-assignment yields when an ephemeral `task_review` role pool is active
    /// and `[swarm.review_fast_track]` is enforced server-side.
    #[serde(skip)]
    pub config_path: Option<PathBuf>,
    /// Optional explicit `[swarm.review_fast_track]` override (takes precedence over
    /// `config_path`; kept `#[serde(skip)]` so `[plugins.review_gate]` stays rollback-compatible).
    #[serde(skip)]
    #[schemars(skip)]
    pub fast_track: Option<ReviewFastTrackConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReviewGate {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_required_approvals")]
    default_required_approvals: usize,
    #[serde(default = "default_true")]
    block_self_approve: bool,
    #[serde(default)]
    mode: ReviewMode,
    #[serde(default)]
    reviewers: Vec<String>,
}

impl<'de> Deserialize<'de> for ReviewGate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawReviewGate::deserialize(deserializer)?;
        let cfg = Self {
            enabled: raw.enabled,
            default_required_approvals: raw.default_required_approvals,
            block_self_approve: raw.block_self_approve,
            mode: raw.mode,
            reviewers: raw.reviewers,
            config_path: None,
            fast_track: None,
        };
        cfg.validate().map_err(serde::de::Error::custom)?;
        Ok(cfg)
    }
}

impl Default for ReviewGate {
    fn default() -> Self {
        Self {
            enabled: true,
            default_required_approvals: DEFAULT_REQUIRED_APPROVALS,
            block_self_approve: true,
            mode: ReviewMode::None,
            reviewers: Vec::new(),
            config_path: None,
            fast_track: None,
        }
    }
}

impl ReviewGate {
    pub fn with_required_approvals(required: usize) -> Self {
        Self { default_required_approvals: required, ..Self::default() }
    }

    /// Binds and validates the host `config.toml` path used to detect an active ephemeral
    /// `task_review` pool under `[swarm.pools.<role>]` and load `[swarm.review_fast_track]`.
    pub fn with_config_path(mut self, config_path: Option<PathBuf>) -> Result<Self, String> {
        let _ = TaskDispatchConfig::has_ephemeral_review_pool_in_config_path(
            config_path.as_deref(),
        )?;
        let _ = ReviewFastTrackConfig::from_config_path(config_path.as_deref())?;
        self.config_path = config_path;
        Ok(self)
    }

    /// Overrides `[swarm.review_fast_track]` directly (validated strictly).
    pub fn with_fast_track(mut self, cfg: ReviewFastTrackConfig) -> Result<Self, String> {
        cfg.validate()?;
        self.fast_track = Some(cfg);
        Ok(self)
    }

    fn resolve_fast_track_dispatcher(&self) -> Result<String, String> {
        TaskDispatchConfig::dispatcher_principal_in_config_path(self.config_path.as_deref())
    }

    fn resolve_fast_track_config(&self) -> Result<ReviewFastTrackConfig, String> {
        if let Some(ref cfg) = self.fast_track {
            cfg.validate()?;
            return Ok(cfg.clone());
        }
        ReviewFastTrackConfig::from_config_path(self.config_path.as_deref())
    }

    /// Validates configuration strictly, failing closed on malformed reviewer actor IDs or
    /// `mode = "fixed"` with an empty `reviewers` list.
    pub fn validate(&self) -> Result<(), String> {
        let normalized = self.normalized_reviewers()?;
        if self.mode == ReviewMode::Fixed && normalized.is_empty() {
            return Err(
                "review_gate mode 'fixed' requires at least one reviewer in 'reviewers'".into(),
            );
        }
        if let Some(ref ft) = self.fast_track {
            ft.validate()?;
        }
        Ok(())
    }

    fn normalized_reviewers(&self) -> Result<Vec<String>, String> {
        let mut out = Vec::with_capacity(self.reviewers.len());
        for raw in &self.reviewers {
            let stripped = raw.trim().trim_start_matches('@').trim();
            if stripped.is_empty() {
                return Err(format!("invalid review_gate reviewer '{raw}': must not be empty"));
            }
            let cid = canonical_actor_id(stripped)
                .map_err(|e| format!("invalid review_gate reviewer '{raw}': {e}"))?;
            if !matches!(Handle::parse(&cid), Ok(Handle::Agent(_) | Handle::Human(_))) {
                return Err(format!(
                    "invalid review_gate reviewer '{raw}': expected an agent or human actor ID"
                ));
            }
            if !out.contains(&cid) {
                out.push(cid);
            }
        }
        Ok(out)
    }

    fn effective_required(&self, body: &Value, reviewer_count: usize) -> usize {
        match explicit_required_approvals(body) {
            Some(n) => n,
            None => reviewer_count.max(self.default_required_approvals),
        }
    }
}

impl Plugin for ReviewGate {
    fn name(&self) -> &str {
        REVIEW_GATE_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.validate()?;
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                REVIEW_GATE_NAME,
                [EVENT_STORE_COMMIT_BEFORE, EVENT_STORE_COMMIT_AFTER],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        match inp.event.kind.as_str() {
                            EVENT_STORE_COMMIT_BEFORE => {
                                cfg.on_before(&inp.event.payload, &sf).await
                            }
                            EVENT_STORE_COMMIT_AFTER => cfg.on_after(&inp.event.payload, &sf).await,
                            _ => Ok(Output::default()),
                        }
                    }
                },
            ),
            "Veto self-approval and unapproved status:approved/status:done transitions; assign reviewers and advance status:in_review on quorum or changes.",
            &[EVENT_TASK_APPROVED, EVENT_REVIEW_CHANGES_REQUESTED],
            &[
                "node:*",
                "nodes?*",
                "edges?*",
                crate::commit_policy::STATE_STORE_MEMBERS_GLOB,
                "head_seq",
                "events?*",
                STATE_REVIEW_RR_CURSOR,
            ],
            &[STATE_REVIEW_RR_CURSOR],
            &["store"],
        ));
        Ok(())
    }
}

impl ReviewGate {
    async fn on_before(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let (caller, ops) = parse_before_commit(payload)?;
        let projected = project_batch_nodes(&ops, sf).await?;

        // 0. Prevent verdict forgery: only the reviewer (`caller == src`) or authoritative `"store"`
        //    may create or retract an `approves` / `requests_changes` edge on a reviewable task.
        //    Also reject a single batch leaving both verdicts recorded for the same reviewer/task.
        let mut batch_verdicts: BTreeMap<(String, String), (bool, bool)> = BTreeMap::new();
        let norm_caller = (caller != STORE_PRINCIPAL).then(|| norm_actor(&caller));
        for op in &ops {
            let (src, task_id, kind, is_put) = match op {
                CommitOp::PutEdge { src, dst: Handle::Node(tid), kind: Some(k), .. } => {
                    (src.trim(), tid.trim(), k.trim(), true)
                }
                CommitOp::DeleteEdge { src, dst: Handle::Node(tid), kind: Some(k), .. } => {
                    (src.trim(), tid.trim(), k.trim(), false)
                }
                _ => continue,
            };
            if !matches!(kind, EDGE_APPROVES | EDGE_REQUESTS_CHANGES) {
                continue;
            }
            let norm_src = norm_actor(src);
            if let Some(ref nc) = norm_caller {
                if let Some(meta) = resolve_task_meta(task_id, &projected, sf).await? {
                    if is_reviewable_task(&meta.tags) && &norm_src != nc {
                        let action = if is_put { "record" } else { "remove" };
                        return Err(format!(
                            "review verdict forgery forbidden on '{task_id}': caller '{caller}' cannot {action} '{kind}' for '{src}'"
                        ));
                    }
                }
            }
            let slot = batch_verdicts.entry((norm_src, task_id.to_string())).or_default();
            if kind == EDGE_APPROVES {
                slot.0 = is_put;
            } else {
                slot.1 = is_put;
            }
        }
        for ((actor, task_id), (put_approve, put_changes)) in batch_verdicts {
            if put_approve && put_changes {
                if let Some(meta) = resolve_task_meta(&task_id, &projected, sf).await? {
                    if is_reviewable_task(&meta.tags) {
                        return Err(format!(
                            "conflicting review verdicts on '{task_id}': '{actor}' cannot record both '{EDGE_APPROVES}' and '{EDGE_REQUESTS_CHANGES}' in one commit"
                        ));
                    }
                }
            }
        }

        // 1. Veto self-approval by task owner, creator, or any actor holding `working_on` /
        //    `assigned_to` (including pre-batch `body.owner`/`created_by`/`creator` so a caller
        //    cannot strip authorship and self-approve atomically).
        if self.block_self_approve {
            for op in &ops {
                if let CommitOp::PutEdge { src, dst: Handle::Node(raw_task_id), kind, .. } = op {
                    if kind.as_deref().map(str::trim) != Some(EDGE_APPROVES) {
                        continue;
                    }
                    let task_id = raw_task_id.trim();
                    let src_trimmed = src.trim();
                    let Some(meta) = resolve_task_meta(task_id, &projected, sf).await? else {
                        continue;
                    };
                    if !is_reviewable_task(&meta.tags) {
                        continue;
                    }
                    let approver = norm_actor(src_trimmed);
                    if meta.owners().contains(&approver) {
                        return Err(format!(
                            "self-approval forbidden on '{task_id}': '{src_trimmed}' is the task owner"
                        ));
                    }
                    if meta.creators().contains(&approver) {
                        return Err(format!(
                            "self-approval forbidden on '{task_id}': '{src_trimmed}' is the task creator"
                        ));
                    }
                    if meta.dispatched_workers().contains(&approver) {
                        return Err(format!(
                            "self-approval forbidden on '{task_id}': '{src_trimmed}' is a dispatched implementer"
                        ));
                    }
                    let impls = collect_implementers(task_id, &ops, sf).await?;
                    if impls.contains(&approver) {
                        return Err(format!(
                            "self-approval forbidden on '{task_id}': '{src_trimmed}' is an implementer (working_on/assigned_to)"
                        ));
                    }
                    check_approver_controller_conflicts_async(
                        task_id,
                        src_trimmed,
                        &approver,
                        &meta,
                        &impls,
                        &ops,
                        sf,
                    )
                    .await?;
                }
            }
        }

        // Allow authoritative `"store"` transitions after review tally passes.
        if caller == STORE_PRINCIPAL {
            return Ok(Output::default());
        }

        // 2. Guard `state:*:swarm.fast_track_receipt.*` writes (only the configured supervisor/
        //    dispatcher principal may commit a pure O(1)-verified `FastTrackStateReceipt`, never an
        //    implementer or arbitrary peer agent).
        for (node_id, proj) in &projected {
            if is_fast_track_receipt_state_id(node_id) {
                self.verify_fast_track_state_write(node_id, proj, &caller, &projected, &ops, sf)
                    .await?;
            }
        }

        // 3. Veto conflicting multi-status tags, fast-track receipt forgery/tampering, and
        //    transitions into `status:approved` or `status:done` when approvals < required or any
        //    `requests_changes` edge remains.
        if !projected.values().any(|p| !p.deleted && is_reviewable_task(&p.tags)) {
            return Ok(Output::default());
        }
        let is_human = is_human_principal(&caller);
        for (task_id, proj) in &projected {
            if proj.deleted || !is_reviewable_task(&proj.tags) {
                continue;
            }
            proj.validate_single_status()?;
            if proj.existed
                && !is_human
                && is_reviewable_task(&proj.prev_tags)
                && is_diff_amend_exemption_change(
                    &proj.prev_tags,
                    &proj.prev_body,
                    &proj.tags,
                    &proj.body,
                )
            {
                let nc = norm_actor(&caller);
                let prev_meta = TaskMeta {
                    tags: proj.prev_tags.clone(),
                    owner: proj.owner.clone(),
                    body: proj.body.clone(),
                    prev_body: Some(proj.prev_body.clone()),
                };
                let authorized = !prev_meta.dispatched_workers().contains(&nc)
                    && read_node(sf, &nc)
                        .await?
                        .is_some_and(|n| is_terminal_closeout_coordinator(&n));
                if !authorized {
                    return Err(format!(
                        "caller '{caller}' cannot self-exempt or alter amend diff_context on existing task '{task_id}'"
                    ));
                }
            }
            if !is_human {
                self.verify_check_fields_unchanged(task_id, proj, &caller, &ops, sf).await?;
            }
            let next_sts = proj.statuses();
            let prev_sts = proj.prev_statuses();
            let gated_status = [STATUS_DONE_NAME, STATUS_APPROVED_NAME]
                .into_iter()
                .find(|s| next_sts.contains(*s) && !prev_sts.contains(*s));
            let prev_ft_raw = proj
                .existed
                .then(|| proj.prev_body.get(BODY_FAST_TRACK_APPROVAL))
                .flatten()
                .filter(|v| !v.is_null());
            let next_ft_raw = proj.body.get(BODY_FAST_TRACK_APPROVAL).filter(|v| !v.is_null());
            let prev_inv_raw = proj
                .existed
                .then(|| proj.prev_body.get(BODY_FAST_TRACK_INVALIDATED))
                .flatten()
                .filter(|v| !v.is_null());
            let next_inv_raw = proj.body.get(BODY_FAST_TRACK_INVALIDATED).filter(|v| !v.is_null());
            let in_gated_prev =
                prev_sts.contains(STATUS_APPROVED_NAME) || prev_sts.contains(STATUS_DONE_NAME);
            let in_gated_next =
                next_sts.contains(STATUS_APPROVED_NAME) || next_sts.contains(STATUS_DONE_NAME);
            let ft_modified = next_ft_raw.is_some() && next_ft_raw != prev_ft_raw;
            let ft_guarded_stay = prev_ft_raw.is_some() && in_gated_prev && in_gated_next;
            let stripped_terminal_res = proj.existed
                && !is_human
                && prev_sts.contains(STATUS_DONE_NAME)
                && next_sts.contains(STATUS_DONE_NAME)
                && task_terminal_done_resolution(&proj.prev_body).is_some()
                && task_terminal_done_resolution(&proj.body).is_none();

            // Prevent non-human callers from clearing/rewriting `fast_track_invalidated` while a
            // task remains `in_review` on the same `pending_cl`.
            if !is_human
                && prev_inv_raw.is_some()
                && next_inv_raw != prev_inv_raw
                && next_sts.contains(STATUS_IN_REVIEW_NAME)
            {
                if let Some(next_cl) = extract_pending_change_id(&proj.body)
                    .or_else(|| proj.body.get("pending_cl").and_then(extract_change_value_token))
                {
                    if is_fast_track_invalidated_for(&proj.prev_body, &next_cl)
                        && !is_fast_track_invalidated_for(&proj.body, &next_cl)
                    {
                        return Err(format!(
                            "cannot clear body.{BODY_FAST_TRACK_INVALIDATED} on '{task_id}' while status:in_review for the same pending_cl"
                        ));
                    }
                }
            }

            if gated_status.is_none() && !ft_modified && !ft_guarded_stay && !stripped_terminal_res {
                continue;
            }
            if !ft_modified
                && !ft_guarded_stay
                && (gated_status.is_some() || stripped_terminal_res)
                && has_live_subtask_children(task_id, &ops, &projected, sf).await?
            {
                continue;
            }
            let meta = TaskMeta {
                tags: proj.tags.clone(),
                owner: proj.owner.clone(),
                body: proj.body.clone(),
                prev_body: proj.existed.then(|| proj.prev_body.clone()),
            };
            // Guard against same-batch `required_approvals` or `review_by` strip: honor the higher
            // of pre- and post-batch effective requirements when entering/staying in a gated status
            // as a non-human caller.
            let mut tally = self.compute_tally(task_id, &meta, &ops, None, sf).await?;
            if proj.existed && (!is_human || self.block_self_approve) {
                let prev_req = self.effective_required(&proj.prev_body, tally.prev_reviewer_count);
                tally.required = tally.required.max(prev_req);
            }
            let has_real_quorum =
                tally.changes_by.is_empty() && tally.approvers.len() >= tally.required;

            let ft_ctx =
                FastTrackCheckCtx { task_id, caller: &caller, proj, meta: &meta, ops: &ops, sf };

            // Writing or altering `body.fast_track_approval` is permitted ONLY on a freshly
            // server-verified `in_review -> approved` transition.
            let mut freshly_verified_ft = false;
            if ft_modified {
                let entering_approved_from_review = proj.existed
                    && prev_sts.contains(STATUS_IN_REVIEW_NAME)
                    && !in_gated_prev
                    && gated_status == Some(STATUS_APPROVED_NAME);
                if !entering_approved_from_review {
                    return Err(format!(
                        "body.{BODY_FAST_TRACK_APPROVAL} on '{task_id}' may only be written on an in_review -> approved transition"
                    ));
                }
                self.verify_fast_track_entry(&ft_ctx, &tally).await?;
                freshly_verified_ft = true;
            }

            let terminal_closeout_ok = (gated_status == Some(STATUS_DONE_NAME)
                || (ft_guarded_stay && next_sts.contains(STATUS_DONE_NAME)))
                && !ft_modified
                && self.can_close_with_terminal_resolution(&ft_ctx, is_human).await?;

            // Preserve fast-track receipt and bound `pending_cl` while `approved`/`done` unless a
            // real reviewer quorum (or human caller / authorized terminal closeout) is present.
            if ft_guarded_stay
                && !is_human
                && !terminal_closeout_ok
                && (tally.required == 0 || !has_real_quorum)
            {
                self.verify_fast_track_retained(&ft_ctx).await?;
            }

            let Some(gated_status) =
                gated_status.or_else(|| stripped_terminal_res.then_some(STATUS_DONE_NAME))
            else {
                continue;
            };
            if terminal_closeout_ok {
                continue;
            }
            // A person may overrule the checks. Nobody else can finish without them.
            if !is_human {
                if let Some(problem) = self.unmet_checks(task_id, &proj.body, sf).await? {
                    return Err(format!(
                        "cannot move '{task_id}' to status:{gated_status}: {problem}"
                    ));
                }
            }
            if !tally.changes_by.is_empty() {
                let who: Vec<&str> = tally.changes_by.iter().map(String::as_str).collect();
                return Err(format!(
                    "cannot move '{task_id}' to status:{gated_status}: outstanding requests_changes from [{}]",
                    who.join(", ")
                ));
            }
            if tally.required > 0 && tally.approvers.len() < tally.required {
                if freshly_verified_ft && gated_status == STATUS_APPROVED_NAME {
                    continue;
                }
                if gated_status == STATUS_APPROVED_NAME && next_ft_raw.is_some() {
                    if self.is_post_submit_canary_unpark(proj, &prev_sts, &tally)
                        && !self.is_fast_track_implementer(&ft_ctx).await?
                    {
                        if !is_human {
                            self.verify_fast_track_retained(&ft_ctx).await?;
                        }
                        continue;
                    }
                    if proj.existed
                        && prev_sts.contains(STATUS_IN_REVIEW_NAME)
                        && !in_gated_prev
                    {
                        self.verify_fast_track_entry(&ft_ctx, &tally).await?;
                        continue;
                    }
                }
                if gated_status == STATUS_DONE_NAME
                    && prev_sts.contains(STATUS_APPROVED_NAME)
                    && prev_ft_raw.is_some()
                    && next_ft_raw == prev_ft_raw
                    && tally.required <= 1
                {
                    if !is_human {
                        self.verify_fast_track_retained(&ft_ctx).await?;
                    }
                    if self.is_fast_track_implementer(&ft_ctx).await?
                    {
                        return Err(format!(
                            "cannot move fast-tracked task '{task_id}' to status:done: implementer '{caller}' may not complete its own fast-tracked task"
                        ));
                    }
                    continue;
                }
                return Err(format!(
                    "cannot move '{task_id}' to status:{gated_status}: {}/{} required approvals",
                    tally.approvers.len(),
                    tally.required
                ));
            }
        }
        Ok(Output::default())
    }

    /// Says why `body`'s declared checks do not yet allow approval, or `None` when they do.
    async fn unmet_checks(
        &self,
        task_id: &str,
        body: &Value,
        sf: &StateFn,
    ) -> Result<Option<String>, String> {
        let commands = task_checks(body);
        if commands.is_empty() {
            return Ok(None);
        }
        let dispatcher = self.resolve_fast_track_dispatcher()?;
        let run = read_node(sf, &check_run_node_id(&dispatcher, task_id)?).await?;
        Ok(match run.and_then(|n| CheckRun::from_node(&n, &dispatcher, task_id)) {
            Some(run) if run.passed && run.is_current(&commands) => None,
            Some(run) if !run.passed && run.is_current(&commands) => {
                Some(format!("the system ran its checks (run {}) and they failed", run.run))
            }
            _ => Some(
                "the system has not run its checks on the current work. They run after the task moves to status:in_review while task dispatch is on; a `verified_receipt` does not count"
                    .into(),
            ),
        })
    }

    /// Stops whoever does the work from changing what it is judged against: the commands the system
    /// runs, where it runs them, and the message that asked for it.
    async fn verify_check_fields_unchanged(
        &self,
        task_id: &str,
        proj: &ProjectedNode,
        caller: &str,
        ops: &[CommitOp],
        sf: &StateFn,
    ) -> Result<(), String> {
        if !proj.existed {
            return Ok(());
        }
        let had_checks = !task_checks(&proj.prev_body).is_empty();
        let changed = |key: &str| {
            proj.prev_body.get(key).filter(|v| !v.is_null())
                != proj.body.get(key).filter(|v| !v.is_null())
        };
        let field = if changed(BODY_CHECKS) {
            BODY_CHECKS
        } else if had_checks && changed("workspace_path") {
            "workspace_path"
        } else if proj.prev_body.get("origin_message_id").is_some_and(|v| !v.is_null())
            && changed("origin_message_id")
        {
            "origin_message_id"
        } else {
            return Ok(());
        };
        let nc = norm_actor(caller);
        if nc == norm_actor(&proj.owner) {
            return Ok(());
        }
        let meta = TaskMeta {
            tags: proj.tags.clone(),
            owner: proj.owner.clone(),
            body: proj.body.clone(),
            prev_body: Some(proj.prev_body.clone()),
        };
        let does_the_work = meta.dispatched_workers().contains(&nc)
            || meta.assigned_body_owners().contains(&nc)
            || collect_implementers(task_id, ops, sf).await?.contains(&nc);
        let is_coordinator = !does_the_work
            && read_node(sf, &nc).await?.is_some_and(|n| is_terminal_closeout_coordinator(&n));
        if does_the_work || (field == BODY_CHECKS && !is_coordinator) {
            return Err(format!(
                "caller '{caller}' cannot change body.{field} on '{task_id}': only a person, the task's creator or a coordinator who is not doing the work may"
            ));
        }
        Ok(())
    }

    /// Allows direct `status:done` closeout (never `status:approved`) for explicit terminal-done
    /// resolutions (`already_shipped`, `superseded`, `duplicate`) when `submitted_cl` /
    /// `submitted_change` are neither stripped nor newly altered, strictly for `human:*` callers
    /// or non-implementer actors carrying a pre-batch committed coordinator `role:*` tag.
    async fn can_close_with_terminal_resolution(
        &self,
        ctx: &FastTrackCheckCtx<'_>,
        is_human: bool,
    ) -> Result<bool, String> {
        if task_terminal_done_resolution(&ctx.proj.body).is_none() {
            return Ok(false);
        }
        let next_sub = submitted_change_pair(&ctx.proj.body);
        let prev_sub = if ctx.proj.existed {
            submitted_change_pair(&ctx.proj.prev_body)
        } else {
            (None, None)
        };
        if next_sub != prev_sub {
            return Ok(false);
        }
        if is_human {
            return Ok(true);
        }
        let nc = norm_actor(ctx.caller);
        if ctx.meta.dispatched_workers().contains(&nc)
            || ctx.meta.assigned_body_owners().contains(&nc)
            || collect_implementers(ctx.task_id, ctx.ops, ctx.sf).await?.contains(&nc)
        {
            return Ok(false);
        }
        // Read strictly from pre-batch committed Store state so a caller cannot self-grant a
        // coordinator role in the same commit.
        let Some(actor_node) = read_node(ctx.sf, &nc).await?.filter(|n| !n.deleted) else {
            return Ok(false);
        };
        Ok(is_terminal_closeout_coordinator(&actor_node))
    }

    async fn is_fast_track_implementer(&self, ctx: &FastTrackCheckCtx<'_>) -> Result<bool, String> {
        if !self.block_self_approve {
            return Ok(false);
        }
        let nc = norm_actor(ctx.caller);
        let dispatched = ctx.meta.dispatched_workers();
        if dispatched.contains(&nc) {
            return Ok(true);
        }
        let body_owners = ctx.meta.assigned_body_owners();
        if body_owners.contains(&nc) {
            return Ok(true);
        }
        let impls = collect_implementers(ctx.task_id, ctx.ops, ctx.sf).await?;
        if impls.contains(&nc) {
            return Ok(true);
        }
        // When no worker/assignee/body.owner is recorded, fall back to immutable `node.owner` so
        // an unassigned task author cannot self-fast-track. When a separate worker is recorded,
        // `node.owner` stays the task creator (commonly `agent:lead` running `TaskDispatcher`).
        if dispatched.is_empty()
            && body_owners.is_empty()
            && impls.is_empty()
            && ctx.meta.owners().contains(&nc)
        {
            return Ok(true);
        }
        let sf_opt = Some(ctx.sf.clone());
        if let Some(caller_ctrl) = effective_controller_state(&sf_opt, &nc, ctx.ops).await? {
            let mut cache = BTreeMap::new();
            let (existing_app, existing_chg) =
                projected_verdict_sets(ctx.task_id, ctx.ops, ctx.sf).await?;
            let counting_app = existing_app
                .into_iter()
                .filter(|a| a != &nc && !existing_chg.contains(a));
            for actor in ctx
                .meta
                .owners()
                .into_iter()
                .chain(ctx.meta.creators())
                .chain(dispatched)
                .chain(body_owners)
                .chain(impls)
                .chain(counting_app)
            {
                let ac = cached_controller_state(&mut cache, &sf_opt, &actor, ctx.ops).await?;
                if check_controller_conflict(
                    ctx.task_id,
                    ctx.caller,
                    Some(&caller_ctrl),
                    &actor,
                    ac.as_deref(),
                    "participant",
                )
                .is_err()
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn is_post_submit_canary_unpark(
        &self,
        proj: &ProjectedNode,
        prev_sts: &BTreeSet<String>,
        tally: &ReviewTally,
    ) -> bool {
        if !proj.existed || !prev_sts.contains("blocked") || tally.required > 1 {
            return false;
        }
        let prev_ft = proj.prev_body.get(BODY_FAST_TRACK_APPROVAL).filter(|v| !v.is_null());
        let next_ft = proj.body.get(BODY_FAST_TRACK_APPROVAL).filter(|v| !v.is_null());
        if prev_ft.is_none() || prev_ft != next_ft {
            return false;
        }
        if FastTrackReceipt::from_task_body(&proj.prev_body).ok().flatten().is_none() {
            return false;
        }
        let prev_sub = normalized_submitted_change(&proj.prev_body);
        let next_sub = normalized_submitted_change(&proj.body);
        prev_sub.is_some()
            && prev_sub == next_sub
            && select_change_field(&proj.prev_body, "pending_change", "pending_cl").is_none()
            && select_change_field(&proj.body, "pending_change", "pending_cl").is_none()
    }

    async fn verify_fast_track_entry(
        &self,
        ctx: &FastTrackCheckCtx<'_>,
        tally: &ReviewTally,
    ) -> Result<(), String> {
        let (task_id, caller, proj) = (ctx.task_id, ctx.caller, ctx.proj);
        let claimed = FastTrackReceipt::from_task_body(&proj.body)?.ok_or_else(|| {
            format!("fast-track rejected on '{task_id}': missing body.{BODY_FAST_TRACK_APPROVAL}")
        })?;
        if has_tag(&proj.tags, "manual") || has_tag(&proj.prev_tags, "manual") {
            return Err(format!(
                "fast-track rejected on '{task_id}': manual tasks require 1/1 review"
            ));
        }
        if !tally.changes_by.is_empty() {
            let who: Vec<&str> = tally.changes_by.iter().map(String::as_str).collect();
            return Err(format!(
                "fast-track rejected on '{task_id}': outstanding requests_changes from [{}]",
                who.join(", ")
            ));
        }
        if tally.required > 1 {
            return Err(format!(
                "fast-track rejected on '{task_id}': requires {} approvals (> 1)",
                tally.required
            ));
        }
        if self.is_fast_track_implementer(ctx).await? {
            return Err(format!(
                "fast-track rejected on '{task_id}': implementer '{caller}' cannot fast-track its own task"
            ));
        }
        if has_submitted_change(&proj.prev_body) || has_submitted_change(&proj.body) {
            return Err(format!(
                "fast-track rejected on '{task_id}': task already has submitted_cl"
            ));
        }
        let prev_cl = extract_pending_change_id(&proj.prev_body)
            .ok_or_else(|| format!("fast-track rejected on '{task_id}': missing pending_cl"))
            .and_then(|s| normalize_change_id(&s))?;
        let next_cl = extract_pending_change_id(&proj.body)
            .ok_or_else(|| format!("fast-track rejected on '{task_id}': missing pending_cl"))
            .and_then(|s| normalize_change_id(&s))?;
        if prev_cl != next_cl || claimed.change_id != next_cl {
            return Err(format!(
                "fast-track rejected on '{task_id}': pending_cl mismatch (prev '{prev_cl}', next '{next_cl}', receipt '{}')",
                claimed.change_id
            ));
        }
        if is_fast_track_invalidated_for(&proj.prev_body, &next_cl)
            || is_fast_track_invalidated_for(&proj.body, &next_cl)
        {
            return Err(format!(
                "fast-track rejected on '{task_id}': prior fast-track approval for '{next_cl}' was invalidated; requires 1/1 review"
            ));
        }
        let base_ft_cfg = self.resolve_fast_track_config()?;
        let dispatcher = self.resolve_fast_track_dispatcher()?;
        if norm_actor(caller) != dispatcher {
            return Err(format!(
                "fast-track rejected on '{task_id}': caller '{caller}' is not authorized fast-track dispatcher '{dispatcher}'"
            ));
        }
        let sid = fast_track_receipt_state_id(&dispatcher, task_id)
            .map_err(|e| format!("fast-track rejected on '{task_id}': {e}"))?;
        if batch_touches_node(ctx.ops, &sid) {
            return Err(format!(
                "fast-track rejected on '{task_id}': supervisor FastTrackReceipt '{sid}' must be pre-committed before transitioning to status:approved"
            ));
        }
        let task_node = read_node(ctx.sf, task_id)
            .await?
            .filter(|n| !n.deleted)
            .ok_or_else(|| format!("fast-track rejected on '{task_id}': task not found"))?;
        let state_node = read_node(ctx.sf, &sid)
            .await?
            .filter(|n| !n.deleted && has_tag(&n.tags, "state"))
            .ok_or_else(|| {
                format!(
                    "fast-track rejected on '{task_id}': missing pre-committed supervisor FastTrackReceipt '{sid}'"
                )
            })?;
        if norm_actor(&state_node.owner) != dispatcher {
            return Err(format!(
                "fast-track rejected on '{task_id}': FastTrackReceipt '{sid}' owner '{}' is not authorized dispatcher '{dispatcher}'",
                state_node.owner
            ));
        }
        let state_receipt = FastTrackStateReceipt::from_state_body(&state_node.body)
            .map_err(|e| format!("fast-track rejected on '{task_id}': {e}"))?;
        state_receipt
            .verify_entry(
                &FastTrackStateCheck {
                    base_cfg: &base_ft_cfg,
                    task_id,
                    expected_task_version: task_node.version,
                    expected_revision: &next_cl,
                    expected_verifier: &dispatcher,
                },
                &claimed,
            )
            .map_err(|e| format!("fast-track rejected on '{task_id}': {e}"))?;
        Ok(())
    }

    async fn verify_fast_track_state_write(
        &self,
        node_id: &str,
        proj: &ProjectedNode,
        caller: &str,
        projected: &BTreeMap<String, ProjectedNode>,
        ops: &[CommitOp],
        sf: &StateFn,
    ) -> Result<(), String> {
        let dispatcher = self.resolve_fast_track_dispatcher()?;
        if norm_actor(caller) != dispatcher {
            return Err(format!(
                "permission denied: '{caller}' cannot modify supervisor FastTrackReceipt '{node_id}' (only '{dispatcher}')"
            ));
        }
        if proj.deleted {
            return Err(format!(
                "permission denied: supervisor FastTrackReceipt '{node_id}' cannot be deleted"
            ));
        }
        if proj.anonymous || !has_tag(&proj.tags, "state") || norm_actor(&proj.owner) != dispatcher
        {
            return Err(format!(
                "invalid supervisor FastTrackReceipt '{node_id}': must be a named 'state' node owned by '{dispatcher}'"
            ));
        }
        let state_receipt = FastTrackStateReceipt::from_state_body(&proj.body)?;
        let expected_id = fast_track_receipt_state_id(&dispatcher, &state_receipt.task_id)?;
        if node_id != expected_id {
            return Err(format!(
                "invalid supervisor FastTrackReceipt id '{node_id}': expected '{expected_id}' for task '{}'",
                state_receipt.task_id
            ));
        }
        if projected.contains_key(&state_receipt.task_id) {
            return Err(format!(
                "supervisor FastTrackReceipt '{node_id}' must be pre-committed separately from task '{}'",
                state_receipt.task_id
            ));
        }
        let task = read_node(sf, &state_receipt.task_id)
            .await?
            .filter(|n| !n.deleted && is_reviewable_task(&n.tags))
            .ok_or_else(|| {
                format!(
                    "supervisor FastTrackReceipt '{node_id}' references missing task '{}'",
                    state_receipt.task_id
                )
            })?;
        if status_of(&task.tags, &task.body).as_deref() != Some(STATUS_IN_REVIEW_NAME) {
            return Err(format!(
                "supervisor FastTrackReceipt '{node_id}' requires task '{}' to be status:in_review",
                state_receipt.task_id
            ));
        }
        let pending_cl = extract_pending_change_id(&task.body)
            .ok_or_else(|| {
                format!(
                    "supervisor FastTrackReceipt '{node_id}' rejected: task '{}' missing pending_cl",
                    state_receipt.task_id
                )
            })
            .and_then(|s| normalize_change_id(&s))?;
        let task_proj = ProjectedNode {
            id: task.id.clone(),
            anonymous: false,
            existed: true,
            deleted: false,
            prev_tags: task.tags.clone(),
            tags: task.tags.clone(),
            prev_body: task.body.clone(),
            body: task.body.clone(),
            owner: task.owner.clone(),
        };
        let meta = TaskMeta {
            tags: task.tags,
            owner: task.owner,
            body: task.body.clone(),
            prev_body: Some(task.body),
        };
        let ft_ctx = FastTrackCheckCtx {
            task_id: &state_receipt.task_id,
            caller,
            proj: &task_proj,
            meta: &meta,
            ops,
            sf,
        };
        if self.is_fast_track_implementer(&ft_ctx).await? {
            return Err(format!(
                "supervisor FastTrackReceipt '{node_id}' rejected: implementer '{caller}' cannot attest its own task '{}'",
                state_receipt.task_id
            ));
        }
        let base_ft_cfg = self.resolve_fast_track_config()?;
        state_receipt.verify_binding(&FastTrackStateCheck {
            base_cfg: &base_ft_cfg,
            task_id: &state_receipt.task_id,
            expected_task_version: task.version,
            expected_revision: &pending_cl,
            expected_verifier: &dispatcher,
        })
    }

    async fn verify_fast_track_retained(&self, ctx: &FastTrackCheckCtx<'_>) -> Result<(), String> {
        let (task_id, caller, proj) = (ctx.task_id, ctx.caller, ctx.proj);
        let prev_ft = FastTrackReceipt::from_task_body(&proj.prev_body)?.ok_or_else(|| {
            format!("invalid prior body.{BODY_FAST_TRACK_APPROVAL} on '{task_id}'")
        })?;
        let next_ft = FastTrackReceipt::from_task_body(&proj.body)?.ok_or_else(|| {
            format!(
                "cannot remove body.{BODY_FAST_TRACK_APPROVAL} on '{task_id}' while approved/done without reviewer approval quorum"
            )
        })?;
        if next_ft != prev_ft {
            return Err(format!(
                "cannot modify body.{BODY_FAST_TRACK_APPROVAL} on '{task_id}' while approved/done"
            ));
        }
        let dispatcher = self.resolve_fast_track_dispatcher()?;
        let sid = fast_track_receipt_state_id(&dispatcher, task_id)?;
        let state_node = read_node(ctx.sf, &sid)
            .await?
            .filter(|n| !n.deleted && has_tag(&n.tags, "state"))
            .ok_or_else(|| {
                format!(
                    "missing supervisor FastTrackReceipt '{sid}' for fast-tracked task '{task_id}'"
                )
            })?;
        if norm_actor(&state_node.owner) != dispatcher {
            return Err(format!(
                "supervisor FastTrackReceipt '{sid}' owner '{}' is not authorized dispatcher '{dispatcher}'",
                state_node.owner
            ));
        }
        let state_receipt = FastTrackStateReceipt::from_state_body(&state_node.body)?;
        state_receipt.verify_retained(task_id, &dispatcher, &prev_ft)?;
        let next_pending = match select_change_field(&proj.body, "pending_change", "pending_cl") {
            None => None,
            Some((_, val)) => {
                let raw = extract_change_value_token(val).ok_or_else(|| {
                    format!("invalid pending_cl on fast-tracked task '{task_id}'")
                })?;
                Some(normalize_change_id(&raw)?)
            }
        };
        let prev_sub = normalized_submitted_change(&proj.prev_body);
        let next_sub = normalized_submitted_change(&proj.body);
        if select_change_field(&proj.body, "submitted_change", "submitted_cl").is_some()
            && next_sub.is_none()
        {
            return Err(format!("invalid submitted_cl on fast-tracked task '{task_id}'"));
        }
        if let Some(ref np) = next_pending {
            if np != &prev_ft.change_id {
                return Err(format!(
                    "cannot change pending_cl on fast-tracked task '{task_id}' from '{}' to '{np}' while approved/done",
                    prev_ft.change_id
                ));
            }
        } else if next_sub.is_none() {
            return Err(format!(
                "cannot clear pending_cl on fast-tracked task '{task_id}' without recording submitted_cl"
            ));
        }
        if prev_sub.is_none() && next_sub.is_some() && self.is_fast_track_implementer(ctx).await? {
            return Err(format!(
                "implementer '{caller}' cannot record submitted_cl on fast-tracked task '{task_id}'"
            ));
        }
        if prev_sub.is_some() && next_sub != prev_sub {
            return Err(format!(
                "cannot alter submitted_cl on fast-tracked task '{task_id}' while approved/done"
            ));
        }
        if next_sub.is_none() {
            for field in ["workspace_id", "workspace_path"] {
                let prev_v = opt_trimmed_str(proj.prev_body.get(field).and_then(Value::as_str));
                let next_v = opt_trimmed_str(proj.body.get(field).and_then(Value::as_str));
                if prev_v != next_v {
                    return Err(format!(
                        "cannot change {field} on fast-tracked task '{task_id}' before submit"
                    ));
                }
            }
        }
        Ok(())
    }

    async fn on_after(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let Some(ev) = parse_after_event(payload) else {
            return Ok(Output::default());
        };
        match StoreEventKind::parse(&ev.kind) {
            Some(StoreEventKind::NodePut) => self.on_after_task_in_review(&ev, false, sf).await,
            Some(StoreEventKind::NodeTagsAdded) => {
                self.on_after_task_in_review(&ev, true, sf).await
            }
            Some(StoreEventKind::EdgePut) => self.on_after_verdict_edge(&ev, true, sf).await,
            Some(StoreEventKind::EdgeDeleted) => self.on_after_verdict_edge(&ev, false, sf).await,
            _ if ev.kind == EVENT_TASK_APPROVED && ev.actor != STORE_PRINCIPAL => {
                // `workflow::task_review` flips `in_review -> approved` and persists
                // `task.approved` atomically in one commit; forward it onto the in-memory event
                // bus (matching `on_ok_emit` below) once verified the task is `status:approved`.
                let task_id = ev.target.strip_prefix("node:").unwrap_or(&ev.target);
                let Some(task) = read_node(sf, task_id).await? else {
                    return Ok(Output::default());
                };
                if task.deleted
                    || status_of(&task.tags, &task.body).as_deref() != Some(STATUS_APPROVED_NAME)
                {
                    return Ok(Output::default());
                }
                let mut ev_payload = ev.payload.clone();
                if let Some(obj) = ev_payload.as_object_mut() {
                    obj.entry("source_seq").or_insert_with(|| json!(ev.seq));
                }
                Ok(Output::default().with_emit(Event::new(EVENT_TASK_APPROVED, ev_payload)))
            }
            _ => Ok(Output::default()),
        }
    }

    async fn on_after_task_in_review(
        &self,
        ev: &StoreEvent,
        require_added_tag: bool,
        sf: &StateFn,
    ) -> Result<Output, String> {
        if self.mode == ReviewMode::None || ev.actor == STORE_PRINCIPAL {
            return Ok(Output::default());
        }
        if require_added_tag {
            let added_in_review = ev
                .payload
                .get("delta")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|t| t.trim().eq_ignore_ascii_case(STATUS_IN_REVIEW_TAG));
            if !added_in_review {
                return Ok(Output::default());
            }
        }
        let task_id = ev.target.trim();
        if task_id.is_empty() {
            return Ok(Output::default());
        }
        let Some(task) = read_node(sf, task_id).await? else {
            return Ok(Output::default());
        };
        if task.deleted
            || !is_reviewable_task(&task.tags)
            || status_of(&task.tags, &task.body).as_deref() != Some(STATUS_IN_REVIEW_NAME)
        {
            return Ok(Output::default());
        }
        if has_live_subtask_children(&task.id, &[], &BTreeMap::new(), sf).await? {
            return Ok(Output::default());
        }
        // Preserve any existing reviewer assignment (explicit or from an earlier review round).
        if !read_task_reviewers(&task.id, sf).await?.is_empty() {
            return Ok(Output::default());
        }
        // When an ephemeral `task_review` pool is active and no explicit reviewer list is pinned
        // on `ReviewGate`, let `TaskDispatcher` spawn and assign task-scoped reviewer(s).
        if self.reviewers.is_empty()
            && self.config_path.is_some()
            && TaskDispatchConfig::has_ephemeral_review_pool_in_config_path(
                self.config_path.as_deref(),
            )?
        {
            return Ok(Output::default());
        }
        let desired =
            explicit_required_approvals(&task.body).unwrap_or(self.default_required_approvals);
        if desired == 0 {
            return Ok(Output::default());
        }

        let candidates = self.resolve_candidates(sf).await?;
        if candidates.is_empty() {
            return Ok(Output::default());
        }
        let meta = TaskMeta::from_node(&task);
        let mut excluded = meta.owners();
        excluded.extend(meta.creators());
        excluded.extend(meta.dispatched_workers());
        excluded.extend(collect_implementers(&task.id, &[], sf).await?);

        let (picked, next_cursor) = match self.mode {
            ReviewMode::None => return Ok(Output::default()),
            ReviewMode::Fixed => {
                let list: Vec<String> =
                    candidates.into_iter().filter(|c| !excluded.contains(c)).collect();
                (list, None)
            }
            ReviewMode::Pool => {
                let eligible: Vec<String> =
                    candidates.into_iter().filter(|c| !excluded.contains(c)).collect();
                if eligible.is_empty() {
                    return Ok(Output::default());
                }
                let loads = if eligible.len() > desired {
                    count_in_review_loads(&eligible, &task.id, sf).await?
                } else {
                    BTreeMap::new()
                };
                (select_least_loaded(&eligible, &loads, desired), None)
            }
            ReviewMode::RoundRobin => {
                if candidates.iter().all(|c| excluded.contains(c)) {
                    return Ok(Output::default());
                }
                let cur: RoundRobinCursor =
                    read_state_typed(sf, STATE_REVIEW_RR_CURSOR).await?.unwrap_or_default();
                select_round_robin(&candidates, &excluded, cur.next, desired)
            }
        };
        if picked.is_empty() {
            return Ok(Output::default());
        }

        let mut preconditions =
            vec![Precondition::NodeVersion { id: task.id.clone(), expected: task.version }];
        let mut ops = Vec::with_capacity(picked.len());
        for rev in picked {
            let dst = Handle::parse(&rev)?;
            preconditions.push(Precondition::EdgeExists {
                src: task.id.clone(),
                dst: dst.clone(),
                kind: Some(EDGE_REVIEW_BY.into()),
                exists: false,
            });
            ops.push(CommitOp::PutEdge {
                src: task.id.clone(),
                dst,
                kind: Some(EDGE_REVIEW_BY.into()),
                actor: STORE_PRINCIPAL.into(),
            });
        }
        let mut out = Output::default();
        if let Some(next) = next_cursor {
            out = out.with_state_put(STATE_REVIEW_RR_CURSOR, json!(RoundRobinCursor { next }));
        }
        Ok(out.with_emit(
            StoreAfterCommit { preconditions, ops, on_ok_emit: Vec::new() }.into_event(),
        ))
    }

    async fn resolve_candidates(&self, sf: &StateFn) -> Result<Vec<String>, String> {
        let configured = self.normalized_reviewers()?;
        if !configured.is_empty() {
            if self.mode == ReviewMode::Fixed {
                return Ok(configured);
            }
            let mut out = Vec::with_capacity(configured.len());
            for cid in configured {
                let unselectable =
                    read_node(sf, &cid).await?.is_some_and(|n| !is_actor_node_wakeable(&n));
                if !unselectable {
                    out.push(cid);
                }
            }
            return Ok(out);
        }
        let nodes = read_nodes(
            sf,
            &format!(
                "nodes?tags={TAG_ACTOR},{DEFAULT_REVIEWER_ROLE_TAG}&exclude_tags={TAG_RETIRED},{TAG_EPHEMERAL}&limit={REVIEWER_DISCOVERY_LIMIT}"
            ),
        )
        .await?;
        let mut set = BTreeSet::new();
        for n in nodes {
            if !is_actor_node_wakeable(&n) || is_ephemeral_actor(&Actor::from_node(&n, None)) {
                continue;
            }
            if let Ok(cid) = canonical_actor_id(&n.id) {
                set.insert(cid);
            }
        }
        Ok(set.into_iter().collect())
    }

    async fn on_after_verdict_edge(
        &self,
        ev: &StoreEvent,
        is_edge_put: bool,
        sf: &StateFn,
    ) -> Result<Output, String> {
        let kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
        if !matches!(kind, EDGE_APPROVES | EDGE_REQUESTS_CHANGES)
            || (!is_edge_put && kind == EDGE_APPROVES)
        {
            return Ok(Output::default());
        }
        let reviewer = ev.payload.get("src").and_then(Value::as_str).unwrap_or("").to_string();
        let raw_dst = ev.payload.get("dst").and_then(Value::as_str).unwrap_or("");
        let task_id = raw_dst.strip_prefix("node:").unwrap_or(raw_dst).to_string();
        if task_id.is_empty() {
            return Ok(Output::default());
        }
        let Some(task) = read_node(sf, &task_id).await? else {
            return Ok(Output::default());
        };
        if task.deleted || !is_reviewable_task(&task.tags) {
            return Ok(Output::default());
        }
        let cur_status = status_of(&task.tags, &task.body);

        // `requests_changes` edge added -> clear same reviewer's prior `approves` and move
        // `status:in_review` (or `status:approved`) back to `status:in_progress`.
        if is_edge_put && kind == EDGE_REQUESTS_CHANGES {
            let mut ops =
                retract_opposite_verdict_ops(&task_id, &reviewer, EDGE_APPROVES, sf).await?;
            if matches!(cur_status.as_deref(), Some(STATUS_IN_REVIEW_NAME | STATUS_APPROVED_NAME)) {
                append_status_flip_ops(&mut ops, &task, STATUS_IN_PROGRESS_NAME);
            }
            let ev_payload = json!({
                "task_id": task.id,
                "reviewer": reviewer,
                "owner": task.owner,
                "source_seq": ev.seq,
            });
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_REVIEW_CHANGES_REQUESTED.into(),
                target: task.id.clone(),
                payload: ev_payload.clone(),
                actor: STORE_PRINCIPAL.into(),
            });
            return Ok(Output::default().with_emit(
                StoreAfterCommit {
                    preconditions: vec![Precondition::NodeVersion {
                        id: task.id,
                        expected: task.version,
                    }],
                    ops,
                    on_ok_emit: vec![Event::new(EVENT_REVIEW_CHANGES_REQUESTED, ev_payload)],
                }
                .into_event(),
            ));
        }

        // Symmetrically clear any earlier `requests_changes` from the same reviewer on `approves`
        // so a single reviewer holds one verdict (other reviewers' `requests_changes` stay intact).
        let mut ops = if is_edge_put && kind == EDGE_APPROVES {
            retract_opposite_verdict_ops(&task_id, &reviewer, EDGE_REQUESTS_CHANGES, sf).await?
        } else {
            Vec::new()
        };
        let mut on_ok_emit = Vec::new();

        // `approves` added or `requests_changes` cleared while `status:in_review` -> check quorum.
        if cur_status.as_deref() == Some(STATUS_IN_REVIEW_NAME) {
            let meta = TaskMeta::from_node(&task);
            let min_approval_ts = (!is_edge_put && kind == EDGE_REQUESTS_CHANGES)
                .then(|| {
                    task.body
                        .get("stage_entered_ms")
                        .and_then(Value::as_i64)
                        .filter(|&v| v > 0)
                })
                .flatten();
            let tally = self.compute_tally(&task.id, &meta, &ops, min_approval_ts, sf).await?;
            let needed = tally.required;
            // With checks outstanding the approval is kept, and `TaskDispatcher` makes this move
            // once they pass.
            if tally.changes_by.is_empty()
                && tally.approvers.len() >= needed
                && self.unmet_checks(&task.id, &task.body, sf).await?.is_none()
            {
                append_status_flip_ops(&mut ops, &task, STATUS_APPROVED_NAME);
                let approvers: Vec<String> = tally.approvers.into_iter().collect();
                let ev_payload = json!({
                    "task_id": task.id,
                    "owner": task.owner,
                    "approvers": approvers,
                    "required_approvals": needed,
                    "source_seq": ev.seq,
                });
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TASK_APPROVED.into(),
                    target: task.id.clone(),
                    payload: ev_payload.clone(),
                    actor: STORE_PRINCIPAL.into(),
                });
                on_ok_emit.push(Event::new(EVENT_TASK_APPROVED, ev_payload));
            }
        }
        if ops.is_empty() {
            return Ok(Output::default());
        }
        Ok(Output::default().with_emit(
            StoreAfterCommit {
                preconditions: vec![Precondition::NodeVersion {
                    id: task.id,
                    expected: task.version,
                }],
                ops,
                on_ok_emit,
            }
            .into_event(),
        ))
    }

    async fn compute_tally(
        &self,
        task_id: &str,
        meta: &TaskMeta,
        ops: &[CommitOp],
        min_approval_ts: Option<i64>,
        sf: &StateFn,
    ) -> Result<ReviewTally, String> {
        let mut approvers: BTreeSet<String> =
            read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_APPROVES}"))
                .await?
                .into_iter()
                .filter(|e| min_approval_ts.is_none_or(|min_ts| e.created_at >= min_ts))
                .map(|e| norm_actor(&e.src))
                .collect();
        let mut changes_by: BTreeSet<String> =
            read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_REQUESTS_CHANGES}"))
                .await?
                .into_iter()
                .map(|e| norm_actor(&e.src))
                .collect();
        let mut reviewers = read_task_reviewers(task_id, sf).await?;
        let prev_reviewer_count = reviewers.len();

        for op in ops {
            match op {
                CommitOp::PutEdge { src, dst: Handle::Node(d), kind, .. }
                    if d.trim() == task_id =>
                {
                    match kind.as_deref().map(str::trim) {
                        Some(EDGE_APPROVES) => {
                            approvers.insert(norm_actor(src));
                        }
                        Some(EDGE_REQUESTS_CHANGES) => {
                            changes_by.insert(norm_actor(src));
                        }
                        Some(EDGE_REVIEW_BY) => {
                            reviewers.insert(norm_actor(src));
                        }
                        _ => {}
                    }
                }
                CommitOp::PutEdge { src, dst, kind, .. }
                    if src.trim() == task_id
                        && kind.as_deref().map(str::trim) == Some(EDGE_REVIEW_BY) =>
                {
                    reviewers.insert(norm_actor(&dst.as_str()));
                }
                CommitOp::DeleteEdge { src, dst: Handle::Node(d), kind, .. }
                    if d.trim() == task_id =>
                {
                    match kind.as_deref().map(str::trim) {
                        Some(EDGE_APPROVES) => {
                            approvers.remove(&norm_actor(src));
                        }
                        Some(EDGE_REQUESTS_CHANGES) => {
                            changes_by.remove(&norm_actor(src));
                        }
                        Some(EDGE_REVIEW_BY) => {
                            reviewers.remove(&norm_actor(src));
                        }
                        _ => {}
                    }
                }
                CommitOp::DeleteEdge { src, dst, kind, .. }
                    if src.trim() == task_id
                        && kind.as_deref().map(str::trim) == Some(EDGE_REVIEW_BY) =>
                {
                    reviewers.remove(&norm_actor(&dst.as_str()));
                }
                _ => {}
            }
        }

        for c in &changes_by {
            approvers.remove(c);
        }
        if self.block_self_approve {
            let mut excluded: BTreeSet<String> = meta
                .owners()
                .into_iter()
                .chain(meta.creators())
                .chain(meta.dispatched_workers())
                .collect();
            excluded.extend(collect_implementers(task_id, ops, sf).await?);
            for actor in &excluded {
                approvers.remove(actor);
            }
            if !approvers.is_empty() {
                let sf_opt = Some(sf.clone());
                let mut cache = BTreeMap::new();
                let mut app_ctrls = Vec::with_capacity(approvers.len());
                let mut any_ctrl = false;
                for a in &approvers {
                    let ctrl = cached_controller_state(&mut cache, &sf_opt, a, ops).await?;
                    any_ctrl |= ctrl.is_some();
                    app_ctrls.push((a.clone(), ctrl));
                }
                if any_ctrl {
                    let mut excluded_ctrls = BTreeSet::new();
                    for ex in &excluded {
                        if let Some(c) =
                            cached_controller_state(&mut cache, &sf_opt, ex, ops).await?
                        {
                            excluded_ctrls.insert(c);
                        }
                    }
                    let mut seen_ctrls = BTreeSet::new();
                    let mut filtered = BTreeSet::new();
                    for (a, ctrl) in app_ctrls {
                        if let Some(c) = ctrl {
                            if excluded_ctrls.contains(&c) || !seen_ctrls.insert(c) {
                                continue;
                            }
                        }
                        filtered.insert(a);
                    }
                    approvers = filtered;
                }
            }
        }

        let required = self.effective_required(&meta.body, reviewers.len());
        Ok(ReviewTally { required, prev_reviewer_count, approvers, changes_by })
    }
}

struct FastTrackCheckCtx<'a> {
    task_id: &'a str,
    caller: &'a str,
    proj: &'a ProjectedNode,
    meta: &'a TaskMeta,
    ops: &'a [CommitOp],
    sf: &'a StateFn,
}

struct ReviewTally {
    required: usize,
    prev_reviewer_count: usize,
    approvers: BTreeSet<String>,
    changes_by: BTreeSet<String>,
}

struct TaskMeta {
    tags: Vec<String>,
    owner: String,
    body: Value,
    prev_body: Option<Value>,
}

impl TaskMeta {
    fn from_node(node: &Node) -> Self {
        Self {
            tags: node.tags.clone(),
            owner: node.owner.clone(),
            body: node.body.clone(),
            prev_body: None,
        }
    }

    fn owners(&self) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        insert_actor_if_present(&mut set, &self.owner);
        for body in std::iter::once(&self.body).chain(self.prev_body.iter()) {
            if let Some(raw) = body.get("owner").and_then(Value::as_str) {
                insert_actor_if_present(&mut set, raw);
            }
        }
        set
    }

    fn assigned_body_owners(&self) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        for body in std::iter::once(&self.body).chain(self.prev_body.iter()) {
            if let Some(raw) = body.get("owner").and_then(Value::as_str) {
                insert_actor_if_present(&mut set, raw);
            }
        }
        set
    }

    fn creators(&self) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        for body in std::iter::once(&self.body).chain(self.prev_body.iter()) {
            for key in ["created_by", "creator"] {
                if let Some(raw) = body.get(key).and_then(Value::as_str) {
                    insert_actor_if_present(&mut set, raw);
                }
            }
        }
        set
    }

    fn dispatched_workers(&self) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        for body in std::iter::once(&self.body).chain(self.prev_body.iter()) {
            if let Some(raw) = body.get("dispatched_worker").and_then(Value::as_str) {
                insert_actor_if_present(&mut set, raw);
            }
            if let Some(arr) = body.get("dispatched_workers").and_then(Value::as_array) {
                for raw in arr.iter().filter_map(Value::as_str) {
                    insert_actor_if_present(&mut set, raw);
                }
            }
        }
        set
    }
}

fn insert_actor_if_present(set: &mut BTreeSet<String>, raw: &str) {
    let t = raw.trim();
    if !t.is_empty() && t != STORE_PRINCIPAL {
        set.insert(norm_actor(t));
    }
}

fn explicit_required_approvals(body: &Value) -> Option<usize> {
    body.get("required_approvals").and_then(Value::as_u64).map(|n| n as usize)
}

fn normalized_submitted_change(body: &Value) -> Option<String> {
    extract_submitted_change_id(body).and_then(|raw| normalize_change_id(&raw).ok())
}

fn has_submitted_change(body: &Value) -> bool {
    select_change_field(body, "submitted_change", "submitted_cl").is_some()
}

fn submitted_change_token(body: &Value, key: &str) -> Option<String> {
    match body.get(key)? {
        Value::Number(n) => n.as_u64().filter(|&v| v > 0).map(|v| v.to_string()),
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty() && t != "0").then(|| t.to_string())
        }
        _ => None,
    }
}

fn submitted_change_pair(body: &Value) -> (Option<String>, Option<String>) {
    (
        submitted_change_token(body, "submitted_cl"),
        submitted_change_token(body, "submitted_change"),
    )
}

/// Enforces the canonical [`ReviewGate`] self-approval veto directly against `store` (used by
/// surfaces such as `/api/inbox/:id/respond` that may also operate on a standalone Store without an
/// in-process `ReviewGate` hook installed).
pub fn check_not_self_approver(store: &dyn StoreBackend, task: &Node, reviewer: &str) -> Result<(), String> {
    if !is_reviewable_task(&task.tags) {
        return Ok(());
    }
    let meta = TaskMeta {
        tags: task.tags.clone(),
        owner: task.owner.clone(),
        body: task.body.clone(),
        prev_body: None,
    };
    let trimmed = reviewer.trim();
    let approver = norm_actor(trimmed);
    if meta.owners().contains(&approver) {
        return Err(format!(
            "self-approval forbidden on '{}': '{trimmed}' is the task owner",
            task.id
        ));
    }
    if meta.creators().contains(&approver) {
        return Err(format!(
            "self-approval forbidden on '{}': '{trimmed}' is the task creator",
            task.id
        ));
    }
    if meta.dispatched_workers().contains(&approver) {
        return Err(format!(
            "self-approval forbidden on '{}': '{trimmed}' is a dispatched implementer",
            task.id
        ));
    }
    let dst = format!("node:{}", task.id);
    let mut impls = BTreeSet::new();
    for kind in [EDGE_WORKING_ON, EDGE_ASSIGNED_TO] {
        for edge in store.edge_list_kind(None, Some(&dst), Some(kind))? {
            impls.insert(norm_actor(&edge.src));
        }
        for edge in store.edge_list_kind(Some(&task.id), None, Some(kind))? {
            impls.insert(norm_actor(&edge.dst));
        }
    }
    if impls.contains(&approver) {
        return Err(format!(
            "self-approval forbidden on '{}': '{trimmed}' is an implementer (working_on/assigned_to)",
            task.id
        ));
    }
    if let Some(rev_ctrl) = effective_controller_backend(store, &approver)? {
        let groups: [(&str, BTreeSet<String>); 4] = [
            ("task owner", meta.owners()),
            ("task creator", meta.creators()),
            ("dispatched implementer", meta.dispatched_workers()),
            ("implementer (working_on/assigned_to)", impls),
        ];
        for (rel, actors) in groups {
            for cand in actors {
                let cc = effective_controller_backend(store, &cand)?;
                check_controller_conflict(
                    &task.id,
                    trimmed,
                    Some(&rev_ctrl),
                    &cand,
                    cc.as_deref(),
                    rel,
                )?;
            }
        }
        let changers: BTreeSet<String> = store
            .edge_list_kind(None, Some(&dst), Some(EDGE_REQUESTS_CHANGES))?
            .into_iter()
            .map(|e| norm_actor(&e.src))
            .collect();
        for edge in store.edge_list_kind(None, Some(&dst), Some(EDGE_APPROVES))? {
            let other = norm_actor(&edge.src);
            if other == approver || changers.contains(&other) {
                continue;
            }
            let oc = effective_controller_backend(store, &other)?;
            check_controller_conflict(
                &task.id,
                trimmed,
                Some(&rev_ctrl),
                &other,
                oc.as_deref(),
                "existing approver",
            )?;
        }
    }
    Ok(())
}

async fn cached_controller_state(
    cache: &mut BTreeMap<String, Option<String>>,
    sf_opt: &Option<StateFn>,
    actor: &str,
    ops: &[CommitOp],
) -> Result<Option<String>, String> {
    if let Some(hit) = cache.get(actor) {
        return Ok(hit.clone());
    }
    let ctrl = effective_controller_state(sf_opt, actor, ops).await?;
    cache.insert(actor.to_string(), ctrl.clone());
    Ok(ctrl)
}

async fn projected_verdict_sets(
    task_id: &str,
    ops: &[CommitOp],
    sf: &StateFn,
) -> Result<(BTreeSet<String>, BTreeSet<String>), String> {
    let mut approvers: BTreeSet<String> =
        read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_APPROVES}"))
            .await?
            .into_iter()
            .map(|e| norm_actor(&e.src))
            .collect();
    let mut changes_by: BTreeSet<String> =
        read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_REQUESTS_CHANGES}"))
            .await?
            .into_iter()
            .map(|e| norm_actor(&e.src))
            .collect();
    for op in ops {
        match op {
            CommitOp::PutEdge { src, dst: Handle::Node(d), kind, .. } if d.trim() == task_id => {
                match kind.as_deref().map(str::trim) {
                    Some(EDGE_APPROVES) => {
                        approvers.insert(norm_actor(src));
                    }
                    Some(EDGE_REQUESTS_CHANGES) => {
                        changes_by.insert(norm_actor(src));
                    }
                    _ => {}
                }
            }
            CommitOp::DeleteEdge { src, dst: Handle::Node(d), kind, .. } if d.trim() == task_id => {
                match kind.as_deref().map(str::trim) {
                    Some(EDGE_APPROVES) => {
                        approvers.remove(&norm_actor(src));
                    }
                    Some(EDGE_REQUESTS_CHANGES) => {
                        changes_by.remove(&norm_actor(src));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok((approvers, changes_by))
}

async fn check_approver_controller_conflicts_async(
    task_id: &str,
    reviewer_raw: &str,
    approver: &str,
    meta: &TaskMeta,
    impls: &BTreeSet<String>,
    ops: &[CommitOp],
    sf: &StateFn,
) -> Result<(), String> {
    let sf_opt = Some(sf.clone());
    let mut cache = BTreeMap::new();
    let Some(rev_ctrl) = cached_controller_state(&mut cache, &sf_opt, approver, ops).await? else {
        return Ok(());
    };
    let groups: [(&str, BTreeSet<String>); 4] = [
        ("task owner", meta.owners()),
        ("task creator", meta.creators()),
        ("dispatched implementer", meta.dispatched_workers()),
        ("implementer (working_on/assigned_to)", impls.clone()),
    ];
    for (rel, actors) in groups {
        for cand in actors {
            let cc = cached_controller_state(&mut cache, &sf_opt, &cand, ops).await?;
            check_controller_conflict(
                task_id,
                reviewer_raw,
                Some(&rev_ctrl),
                &cand,
                cc.as_deref(),
                rel,
            )?;
        }
    }
    let (approvers, changes_by) = projected_verdict_sets(task_id, ops, sf).await?;
    for other in approvers {
        if other == approver || changes_by.contains(&other) {
            continue;
        }
        let oc = cached_controller_state(&mut cache, &sf_opt, &other, ops).await?;
        check_controller_conflict(
            task_id,
            reviewer_raw,
            Some(&rev_ctrl),
            &other,
            oc.as_deref(),
            "existing approver",
        )?;
    }
    Ok(())
}

fn is_reviewable_task(tags: &[String]) -> bool {
    has_tag(tags, "task")
}

fn batch_touches_node(ops: &[CommitOp], target_id: &str) -> bool {
    ops.iter().any(|op| match op {
        CommitOp::PutNode { id: Some(id), .. }
        | CommitOp::DeleteNode { id, .. }
        | CommitOp::AddTags { id, .. }
        | CommitOp::RemoveTags { id, .. } => id.trim() == target_id,
        _ => false,
    })
}

fn norm_actor(raw: &str) -> String {
    let t = raw.trim();
    if t.starts_with("human:") || t.starts_with("agent:") {
        t.to_string()
    } else {
        canonical_actor_id(t).unwrap_or_else(|_| t.to_string())
    }
}

async fn resolve_task_meta(
    task_id: &str,
    projected: &BTreeMap<String, ProjectedNode>,
    sf: &StateFn,
) -> Result<Option<TaskMeta>, String> {
    if let Some(p) = projected.get(task_id) {
        if p.deleted {
            return Ok(None);
        }
        return Ok(Some(TaskMeta {
            tags: p.tags.clone(),
            owner: p.owner.clone(),
            body: p.body.clone(),
            prev_body: p.existed.then(|| p.prev_body.clone()),
        }));
    }
    Ok(read_node(sf, task_id).await?.filter(|n| !n.deleted).map(|n| TaskMeta::from_node(&n)))
}

async fn read_task_reviewers(task_id: &str, sf: &StateFn) -> Result<BTreeSet<String>, String> {
    let mut reviewers: BTreeSet<String> =
        read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_REVIEW_BY}"))
            .await?
            .into_iter()
            .map(|e| norm_actor(&e.src))
            .collect();
    // Also support `task --(review_by)--> agent:<r>` edge direction.
    for e in read_edges(sf, &format!("edges?src={task_id}&kind={EDGE_REVIEW_BY}")).await? {
        reviewers.insert(norm_actor(&e.dst));
    }
    Ok(reviewers)
}

async fn has_live_subtask_children(
    task_id: &str,
    ops: &[CommitOp],
    projected: &BTreeMap<String, ProjectedNode>,
    sf: &StateFn,
) -> Result<bool, String> {
    let mut children: BTreeSet<String> =
        read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_SUBTASK_OF}"))
            .await?
            .into_iter()
            .map(|e| e.src.trim().to_string())
            .filter(|id| !id.is_empty())
            .collect();
    for op in ops {
        match op {
            CommitOp::PutEdge { src, dst: Handle::Node(d), kind: Some(k), .. }
                if k.trim().eq_ignore_ascii_case(EDGE_SUBTASK_OF) && d.trim() == task_id =>
            {
                let child = src.trim();
                if !child.is_empty() {
                    children.insert(child.to_string());
                }
            }
            CommitOp::DeleteEdge { src, dst: Handle::Node(d), kind: Some(k), .. }
                if k.trim().eq_ignore_ascii_case(EDGE_SUBTASK_OF) && d.trim() == task_id =>
            {
                children.remove(src.trim());
            }
            _ => {}
        }
    }
    for child_id in children {
        let is_live = if let Some(p) = projected.get(&child_id) {
            !p.deleted && !has_tag(&p.tags, "superseded")
        } else {
            read_node(sf, &child_id)
                .await?
                .is_some_and(|n| !n.deleted && !has_tag(&n.tags, "superseded"))
        };
        if is_live {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn retract_opposite_verdict_ops(
    task_id: &str,
    reviewer: &str,
    opposite_kind: &str,
    sf: &StateFn,
) -> Result<Vec<CommitOp>, String> {
    let norm_rev = norm_actor(reviewer);
    let mut ops = Vec::new();
    for e in read_edges(sf, &format!("edges?dst=node:{task_id}&kind={opposite_kind}")).await? {
        if norm_actor(&e.src) == norm_rev {
            ops.push(CommitOp::DeleteEdge {
                src: e.src,
                dst: Handle::Node(task_id.to_string()),
                kind: Some(opposite_kind.into()),
                actor: STORE_PRINCIPAL.into(),
            });
        }
    }
    Ok(ops)
}

async fn count_in_review_loads(
    candidates: &[String],
    exclude_task_id: &str,
    sf: &StateFn,
) -> Result<BTreeMap<String, usize>, String> {
    let mut loads = BTreeMap::new();
    let mut in_review_cache: BTreeMap<String, bool> = BTreeMap::new();
    for cand in candidates {
        // Uncapped indexed edge lookup (both directions) so `nodes?` 100/500 caps and body-only
        // `status: "in_review"` tasks never skew reviewer load.
        let mut task_ids = BTreeSet::new();
        for e in read_edges(sf, &format!("edges?dst={cand}&kind={EDGE_REVIEW_BY}")).await? {
            let tid = e.src.trim();
            if !tid.is_empty() && tid != exclude_task_id {
                task_ids.insert(tid.to_string());
            }
        }
        for e in read_edges(sf, &format!("edges?src={cand}&kind={EDGE_REVIEW_BY}")).await? {
            if let Ok(Handle::Node(tid)) = Handle::parse(&e.dst) {
                if tid != exclude_task_id {
                    task_ids.insert(tid);
                }
            }
        }
        let mut count = 0usize;
        for tid in task_ids {
            let active = match in_review_cache.get(&tid) {
                Some(&cached) => cached,
                None => {
                    let is_active = read_node(sf, &tid).await?.is_some_and(|n| {
                        !n.deleted
                            && is_reviewable_task(&n.tags)
                            && status_of(&n.tags, &n.body).as_deref() == Some(STATUS_IN_REVIEW_NAME)
                    });
                    in_review_cache.insert(tid, is_active);
                    is_active
                }
            };
            if active {
                count += 1;
            }
        }
        loads.insert(cand.clone(), count);
    }
    Ok(loads)
}

/// Selects up to `desired` least-loaded eligible reviewers, breaking ties deterministically by
/// lowercase canonical actor ID then exact canonical actor ID.
fn select_least_loaded(
    eligible: &[String],
    loads: &BTreeMap<String, usize>,
    desired: usize,
) -> Vec<String> {
    let mut ranked = eligible.to_vec();
    ranked.sort_by(|a, b| {
        let la = loads.get(a).copied().unwrap_or(0);
        let lb = loads.get(b).copied().unwrap_or(0);
        la.cmp(&lb)
            .then_with(|| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()))
            .then_with(|| a.cmp(b))
    });
    ranked.truncate(desired);
    ranked
}

/// Scans `candidates` starting at `cursor % candidates.len()`, skipping `excluded`, and returns
/// up to `desired` reviewers together with the next cursor index (one past the last picked slot).
fn select_round_robin(
    candidates: &[String],
    excluded: &BTreeSet<String>,
    cursor: u64,
    desired: usize,
) -> (Vec<String>, Option<u64>) {
    if candidates.is_empty() || desired == 0 {
        return (Vec::new(), None);
    }
    let len = candidates.len();
    let start = (cursor % len as u64) as usize;
    let mut picked = Vec::with_capacity(desired.min(len));
    let mut last_idx = None;
    for offset in 0..len {
        let idx = (start + offset) % len;
        let cand = &candidates[idx];
        if excluded.contains(cand) {
            continue;
        }
        picked.push(cand.clone());
        last_idx = Some(idx);
        if picked.len() == desired {
            break;
        }
    }
    let next = last_idx.map(|idx| ((idx + 1) % len) as u64);
    (picked, next)
}

async fn collect_implementers(
    task_id: &str,
    ops: &[CommitOp],
    sf: &StateFn,
) -> Result<BTreeSet<String>, String> {
    let mut set = BTreeSet::new();
    for kind in [EDGE_WORKING_ON, EDGE_ASSIGNED_TO] {
        for e in read_edges(sf, &format!("edges?dst=node:{task_id}&kind={kind}")).await? {
            set.insert(norm_actor(&e.src));
        }
        for e in read_edges(sf, &format!("edges?src={task_id}&kind={kind}")).await? {
            set.insert(norm_actor(&e.dst.to_string()));
        }
    }
    for op in ops {
        match op {
            CommitOp::PutEdge { src, dst: Handle::Node(d), kind, .. }
                if d.trim() == task_id
                    && matches!(
                        kind.as_deref().map(str::trim),
                        Some(EDGE_WORKING_ON | EDGE_ASSIGNED_TO)
                    ) =>
            {
                set.insert(norm_actor(src));
            }
            CommitOp::PutEdge { src, dst, kind, .. }
                if src.trim() == task_id
                    && matches!(
                        kind.as_deref().map(str::trim),
                        Some(EDGE_WORKING_ON | EDGE_ASSIGNED_TO)
                    ) =>
            {
                set.insert(norm_actor(&dst.as_str()));
            }
            // Intentionally keep pre-batch implementers even if `DeleteEdge` appears in the same
            // batch so an implementer cannot drop `working_on` and self-approve atomically.
            _ => {}
        }
    }
    Ok(set)
}

fn append_status_flip_ops(ops: &mut Vec<CommitOp>, task: &Node, next_status: &str) {
    let next_tag = format!("status:{next_status}");
    let remove: Vec<String> = task
        .tags
        .iter()
        .filter(|t| t.starts_with("status:") && *t != &next_tag)
        .cloned()
        .collect();
    let clear_ft =
        next_status == STATUS_IN_PROGRESS_NAME && task.body.get(BODY_FAST_TRACK_APPROVAL).is_some();
    if task.body.get("status").is_some() || clear_ft {
        let mut new_tags: Vec<String> = task
            .tags
            .iter()
            .filter(|t| !t.starts_with("status:"))
            .cloned()
            .collect();
        new_tags.push(next_tag);
        let mut body = task.body.clone();
        if task.body.get("status").is_some() {
            body["status"] = Value::String(next_status.to_string());
        }
        if clear_ft {
            if let Some(obj) = body.as_object_mut() {
                obj.remove(BODY_FAST_TRACK_APPROVAL);
            }
        }
        ops.push(CommitOp::PutNode {
            id: Some(task.id.clone()),
            tags: new_tags,
            owner: task.owner.clone(),
            body,
        });
    } else {
        if !remove.is_empty() {
            ops.push(CommitOp::RemoveTags {
                id: task.id.clone(),
                tags: remove,
                actor: STORE_PRINCIPAL.into(),
            });
        }
        if !has_tag(&task.tags, &next_tag) {
            let tag_actor = if task.owner.starts_with("agent:") {
                task.owner.clone()
            } else {
                STORE_PRINCIPAL.to_string()
            };
            ops.push(CommitOp::AddTags {
                id: task.id.clone(),
                tags: vec![next_tag],
                actor: tag_actor,
            });
        }
    }
}

#[cfg(test)]
mod zero_subprocess_tests {
    use super::ReviewGate;

    #[test]
    fn review_gate_source_contains_zero_subprocess_or_diff_stat_spawns() {
        assert_eq!(ReviewGate::default().default_required_approvals, 1);
        let full = include_str!("review_gate.rs");
        let prod = full
            .split_once("#[cfg(test)]\nmod zero_subprocess_tests")
            .map(|(head, _)| head)
            .expect("split production source");
        for banned in [
            "std::process::Command",
            "tokio::process::Command",
            "DiffStatProvider",
            "OptionalDiffProvider",
            "inspect_and_evaluate(",
            "default_diff_provider(",
        ] {
            assert!(
                !prod.contains(banned),
                "review_gate.rs must remain zero-subprocess pure O(1), found '{banned}'"
            );
        }
    }
}
