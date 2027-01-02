//! `WakeRouter` (Store scope): symmetric `Handle::Human` & `Handle::Agent` wake routing across
//! `@<actor>`, `@role:<r>` (with escalation gating for routine task-thread `@role:lead` replies),
//! unmentioned `human:*` channel-lead routing (`leads` edges / channel responders), standing-mode
//! human `trace.feedback_promoted` lead wakes, `assigned_to`, `review_by`, `subscribes`,
//! `task.unblocked`, `task.approved`, and `review.changes_requested`, honoring self-suppression,
//! [`WakeMode`] (`mentions_only` vs `hybrid`), and sticky opt-outs.

use crate::activity::EVENT_WORKER_ERROR;
use crate::actor_bridge::watchdog::{
    is_actor_node_wakeable, EVENT_AGENT_ERROR, EVENT_AGENT_PAGED_IN, EVENT_AGENT_PAGED_OUT,
    EVENT_AGENT_PAGE_IN_FAILED, EVENT_AGENT_RETIRED,
};
use crate::actors::{canonical_actor_id, TAG_ACTOR, TAG_AGENT, TAG_HUMAN};
use crate::conversation::{
    is_diff_review_entity_node, is_isolated_branch_node, is_reply_edge_kind,
    is_side_question_branch, BODY_FIELD_REPLY_TO, BODY_PARENT_REF_KEYS, BRANCH_TAG, MESSAGE_TAG,
};
use crate::edges::{is_non_post_node, EVENT_KIND_MESSAGE};
use crate::task_shepherd::{
    body_to_targets_other_owner, is_lead_target_state, is_pm_shepherd_actor_state, is_same_actor,
    resolve_active_pm_for_node_state, resolve_active_pm_for_task_state,
    resolve_event_goal_shepherd, ShepherdCandidateView, ShepherdRouteCtx, ShepherdTargetCache,
    ShepherdWakeAction, TaskShepherd, EVENT_TASK_PM_RECEIPT, ROLE_PM,
};
use crate::review_gate::{
    EDGE_ASSIGNED_TO, EDGE_REVIEW_BY, EDGE_WORKING_ON, EVENT_REVIEW_CHANGES_REQUESTED,
    EVENT_TASK_APPROVED,
};
use crate::store_util::{
    has_tag, parse_after_event, read_edges, read_node, read_nodes, read_state_typed,
    sanitize_state_segment, status_of,
};
use crate::edges::EVENT_TASK_UNBLOCKED;
use crate::task_dispatch::{
    TaskDispatchConfig, EVENT_TASK_DISPATCH_RESUME, EVENT_TASK_PROMOTED, TAG_PARKED,
};
use crate::tool_access_wait::{
    append_waiting_reconcile_events, extract_paused_decision_resolved_wake,
    extract_tool_access_resolved_wake, is_brokered_inbox_interaction_node,
    is_tool_access_request_node, EVENT_DECISION_ANSWERED, EVENT_TOOL_ACCESS_RESOLVED,
    STATE_WAITING_AOD_GLOB,
};
use crate::waiting::{
    node_wait_requester, WaitTarget, WaitTargetKind, EVENT_WAIT_OPENED, EVENT_WAIT_RESOLVED,
};
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_core::state::{
    is_human_principal, is_store_principal, CommitOp, Handle, Node, StoreEvent, STORE_PRINCIPAL,
};
use impromptu_core::state::{StoreAfterCommit, EVENT_STORE_COMMIT_AFTER};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::edges::workflow::{is_valid_user_channel_name, parse_user_channel_node, strip_channel_prefix};
use crate::wake_router_mode::{
    actor_opt_outs, body_str, extract_text, filter_role_candidates,
    is_human_originated_promoted_task, is_human_post_node, is_people_only_message,
    is_people_only_value, is_valid_tag_segment, normalize_channel_scope, normalize_scope,
    promoted_task_id, promoted_task_summary, scope_edge_dst, strip_prefix_ci, summarize_text,
    RoleScope, WakeProvenanceCache, WakeTrust,
};
pub(crate) use crate::wake_router_mode::{is_auto_audit_feedback, is_automated_feedback_label};
pub use crate::wake_router_mode::{parse_actor_wake_mode, WakeMode};

const EVENT_TASK_DECIDED: &str = "task.decided";
const EVENT_TASK_NEEDS_DECISION: &str = "task.needs_decision";

pub const WAKE_ROUTER_NAME: &str = "wake_router";
pub const EVENT_WAKE_DISPATCH: &str = "wake.dispatch";
pub const EVENT_WAKE_PREVIEW: &str = "wake.preview";
pub const EVENT_TRACE_FEEDBACK_PROMOTED: &str = "trace.feedback_promoted";
pub const WAKE_REASON_FEEDBACK_PROMOTED: &str = "feedback_promoted";
pub const WAKE_REASON_TOOL_ACCESS_RESOLVED: &str = "tool_access_resolved";
pub const EDGE_SUBSCRIBES: &str = "subscribes";
pub const EDGE_LEADS: &str = "leads";
pub const PREVIEW_TARGET_PREFIX: &str = "preview:";

const ROLE_LEAD: &str = "lead";
const PRIMARY_LEAD_ID: &str = "agent:lead";
const PRIMARY_CHANNEL_SCOPE: &str = "channel:main";
const TAG_FEEDBACK: &str = "feedback";
const TAG_LOCK: &str = "lock";
const TAG_FLYWHEEL_BINDING: &str = "flywheel_binding";
const FLYWHEEL_BINDING_PREFIX: &str = "flywheel_binding:";
const TAG_SOURCE_HUMAN_FEEDBACK: &str = "source:human_feedback";
const NODE_QUERY_MAX_LIMIT: usize = 500;

fn default_true() -> bool {
    true
}

/// Delivery disposition produced by [`WakeRouter`] for a routed candidate.
///
/// Ordered so [`WakeDelivery::Wake`] outranks [`WakeDelivery::Preview`] when collapsing multiple
/// surviving candidates targeting the same actor.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WakeDelivery {
    /// Persist a non-waking [`EVENT_WAKE_PREVIEW`] Store event without emitting `wake.dispatch`.
    Preview,
    /// Emit [`EVENT_WAKE_DISPATCH`] (forwarded through `AttentionCap` into `wake.deliver`).
    #[default]
    Wake,
}

impl WakeDelivery {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Wake => "wake",
        }
    }
}

/// Precedence-ordered routing origin for a single wake candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CandidateOrigin {
    Subscription,
    RoleBroadcast,
    ChannelLead,
    ExplicitNotify,
    Direct,
}

impl CandidateOrigin {
    const fn is_direct(self) -> bool {
        !matches!(self, Self::Subscription)
    }

    const fn suppressed_by_opt_out(self, urgent: bool, escalated: bool) -> bool {
        match self {
            Self::Subscription => true,
            Self::RoleBroadcast => !urgent && !escalated,
            Self::ChannelLead | Self::ExplicitNotify | Self::Direct => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeCursorState {
    pub last_seq: u64,
    #[serde(default)]
    pub recent_keys: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct WakeCandidate {
    target: String,
    reason: String,
    origin: CandidateOrigin,
    delivery: WakeDelivery,
    urgent: bool,
    escalated: bool,
    scopes: Vec<String>,
    node_id: String,
    actor: String,
    source_seq: u64,
    summary: String,
    tool_access: Option<Value>,
    people_only: bool,
    pub(crate) trust: WakeTrust,
}

pub(crate) struct CandidateCtx<'a> {
    pub(crate) scopes: &'a [String],
    pub(crate) node_id: &'a str,
    pub(crate) actor: &'a str,
    pub(crate) source_seq: u64,
    pub(crate) summary: &'a str,
    pub(crate) urgent: bool,
}

impl CandidateCtx<'_> {
    pub(crate) fn build(
        &self,
        target: String,
        reason: impl Into<String>,
        origin: CandidateOrigin,
        delivery: WakeDelivery,
        escalated: bool,
    ) -> WakeCandidate {
        WakeCandidate {
            target,
            reason: reason.into(),
            origin,
            delivery,
            urgent: self.urgent,
            escalated,
            scopes: self.scopes.to_vec(),
            node_id: self.node_id.to_string(),
            actor: self.actor.to_string(),
            source_seq: self.source_seq,
            summary: self.summary.to_string(),
            tool_access: None,
            people_only: false,
            trust: WakeTrust::default(),
        }
    }

    fn wake(
        &self,
        target: String,
        reason: impl Into<String>,
        origin: CandidateOrigin,
    ) -> WakeCandidate {
        self.build(target, reason, origin, WakeDelivery::Wake, false)
    }
}

#[derive(Debug, Default)]
struct MentionSources {
    explicit_direct: BTreeSet<String>,
    explicit_roles: BTreeSet<String>,
    prose_direct: BTreeSet<String>,
    prose_roles: BTreeSet<String>,
}

#[derive(Debug)]
struct ChannelRoutingConfig {
    wake_on_human_posts: bool,
    responders: Vec<String>,
}

impl Default for ChannelRoutingConfig {
    fn default() -> Self {
        Self { wake_on_human_posts: true, responders: Vec::new() }
    }
}

/// Store-scoped wake-routing rule (`name() == "wake_router"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WakeRouter {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub default_agent_mentions_only: bool,
    #[serde(default)]
    pub default_human_mentions_only: bool,
    /// Host `config.toml` path supplied via `plugin/hello` (or [`Self::with_config_path`]) so
    /// standing-mode `trace.feedback_promoted` wakes yield automatically when
    /// `[swarm.task_dispatch].enabled = true` (ephemeral mode).
    #[serde(skip)]
    config_path: Option<PathBuf>,
}

impl Default for WakeRouter {
    fn default() -> Self {
        Self {
            enabled: true,
            default_agent_mentions_only: true,
            default_human_mentions_only: false,
            config_path: None,
        }
    }
}

impl WakeRouter {
    /// Binds and validates the host `config.toml` path used to inspect
    /// `[swarm.task_dispatch].enabled` when routing `trace.feedback_promoted`.
    pub fn with_config_path(mut self, config_path: Option<PathBuf>) -> Result<Self, String> {
        let _ = TaskDispatchConfig::is_enabled_in_config_path(config_path.as_deref())?;
        self.config_path = config_path;
        Ok(self)
    }

    pub fn cursor_key(actor_id: &str) -> String {
        format!("swarm.wake.cursor.{}", sanitize_state_segment(actor_id))
    }

    /// Store event target for non-waking [`EVENT_WAKE_PREVIEW`] records. Prefixed so
    /// `StoreWatcher` principal/handle filters do not wake `actor_id` when `watch_kinds` is empty.
    pub fn preview_target(actor_id: &str) -> String {
        format!("{PREVIEW_TARGET_PREFIX}{actor_id}")
    }
}

impl Plugin for WakeRouter {
    fn name(&self) -> &str {
        WAKE_ROUTER_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                WAKE_ROUTER_NAME,
                [
                    EVENT_STORE_COMMIT_AFTER,
                    EVENT_TASK_UNBLOCKED,
                    EVENT_TASK_APPROVED,
                    EVENT_REVIEW_CHANGES_REQUESTED,
                ],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        let mut cands = match inp.event.kind.as_str() {
                            EVENT_STORE_COMMIT_AFTER => {
                                cfg.collect_from_commit(&inp.event.payload, &inp.event.meta, &sf)
                                    .await?
                            }
                            EVENT_TASK_UNBLOCKED => {
                                cfg.collect_from_task_signal(
                                    &inp.event.payload,
                                    "task_unblocked",
                                    false,
                                    &sf,
                                )
                                .await?
                            }
                            EVENT_TASK_APPROVED => {
                                cfg.collect_from_task_signal(
                                    &inp.event.payload,
                                    "task_approved",
                                    true,
                                    &sf,
                                )
                                .await?
                            }
                            EVENT_REVIEW_CHANGES_REQUESTED => {
                                cfg.collect_from_task_signal(
                                    &inp.event.payload,
                                    "changes_requested",
                                    true,
                                    &sf,
                                )
                                .await?
                            }
                            _ => Vec::new(),
                        };
                        if inp.event.kind != EVENT_STORE_COMMIT_AFTER {
                            for c in &mut cands {
                                c.trust = WakeTrust::from_signal(
                                    &inp.event.payload,
                                    &inp.event.meta,
                                    &c.actor,
                                );
                            }
                        }
                        let mut out = cfg.finalize_candidates(cands, &sf).await?;
                        if inp.event.kind == EVENT_STORE_COMMIT_AFTER {
                            let p = &inp.event.payload;
                            out = append_waiting_reconcile_events(p, &inp.event.meta, &sf, out)
                                .await?;
                            out = crate::attention_cap::append_cursor_prune_events(p, &sf, out)
                                .await?;
                        }
                        Ok(out)
                    }
                },
            ),
            "Route mentions, role broadcasts, assignments, reviews, subscriptions, waits, and DAG unblocks to wake.dispatch for humans and agents.",
            &[EVENT_WAKE_DISPATCH],
            &[
                "node:*",
                "nodes?*",
                "edges?*",
                "tag_entries:*",
                crate::commit_policy::STATE_STORE_MEMBERS_GLOB,
                "swarm.wake.cursor.*",
                STATE_WAITING_AOD_GLOB,
            ],
            &["swarm.wake.cursor.*", STATE_WAITING_AOD_GLOB],
            &["store"],
        ));
        Ok(())
    }
}

impl WakeRouter {
    async fn collect_from_commit(
        &self,
        payload: &Value,
        meta: &Value,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        let Some(ev) = parse_after_event(payload) else {
            return Ok(Vec::new());
        };
        if (is_store_principal(&ev.actor) || is_human_principal(&ev.actor))
            && crate::migrate::is_migration_client_op_id(ev.client_op_id.as_deref())
        {
            return Ok(Vec::new());
        }
        let mut cands = match ev.kind.as_str() {
            "node.put" => self.collect_node_put(&ev, sf).await,
            "node.tags_added" => self.collect_tags_added(&ev, sf).await,
            "edge.put" => self.collect_edge_put(&ev, sf).await,
            EVENT_TRACE_FEEDBACK_PROMOTED => self.collect_feedback_promoted(&ev, sf).await,
            EVENT_WAIT_OPENED => self.collect_wait_opened(&ev, sf).await,
            EVENT_WAIT_RESOLVED => self.collect_wait_resolved(&ev, sf).await,
            k if k.eq_ignore_ascii_case(EVENT_TOOL_ACCESS_RESOLVED) => {
                self.collect_tool_access_resolved(&ev, sf, false).await
            }
            k if k.eq_ignore_ascii_case(EVENT_DECISION_ANSWERED) => {
                self.collect_tool_access_resolved(&ev, sf, true).await
            }
            _ => self.collect_custom_event(&ev, sf).await,
        }?;
        for c in &mut cands {
            c.trust = WakeTrust::from_after_event(&ev, meta, &c.actor);
        }
        Ok(cands)
    }

    async fn collect_node_put(
        &self,
        ev: &StoreEvent,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        let Some(node) = read_node(sf, &ev.target).await? else {
            return Ok(Vec::new());
        };
        if node.deleted
            || has_tag(&node.tags, TAG_ACTOR)
            || has_tag(&node.tags, "state")
            || has_tag(&node.tags, TAG_LOCK)
            || has_tag(&node.tags, TAG_FLYWHEEL_BINDING)
            || node.id.starts_with(FLYWHEEL_BINDING_PREFIX)
            || ((is_store_principal(&ev.actor) || is_human_principal(&ev.actor))
                && node.version > 1
                && node.body.get("_consolidated_at_version").and_then(Value::as_u64)
                    == Some(node.version))
        {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let people_only = is_people_only_message(&node);
        let (scopes, side_question_branch) = resolve_node_scopes_with_branch(&node, sf).await?;
        let text = extract_text(&node.body);
        let mentions = extract_mention_sources(&text, &node.body);
        let urgent = side_question_branch.is_none()
            && !is_side_question_branch(&node)
            && is_urgent_signal(&node.tags, &node.body);
        let summary = summarize_text(&text, &node.id);
        let is_human_author = is_human_principal(&ev.actor);
        let shepherd = if is_isolated_branch(&node) || side_question_branch.is_some() {
            None
        } else {
            resolve_active_pm_for_node_state(&node.id, false, sf).await?
        };
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id: &node.id,
            actor: &ev.actor,
            source_seq: ev.seq,
            summary: &summary,
            urgent,
        };
        let mut has_resolved_target = false;

        // 1. Explicit `notify`/`agents_to_notify` + prose `@<actor>` and `@role:<r>` expansions.
        //    Suppress prose `@mention` fan-out on `feedback` records, promoted
        //    `source:human_feedback` tasks, and store-mirrored auto-goals so a single promoted
        //    human feedback item delivers one canonical `feedback_promoted` wake (instead of
        //    repeating across open/triaged/resolved/hook/auto-goal writes or fighting
        //    `TaskDispatcher` when feedback text happens to name `@lead` or a worker).
        let skip_prose_mentions = suppresses_prose_mentions(&node, &ev.actor)
            || (side_question_branch.is_some() && !is_human_author);
        for raw in &mentions.explicit_direct {
            for target in resolve_actor_ref(raw, sf).await? {
                has_resolved_target |= !is_same_actor(&target, &ev.actor);
                out.push(ctx.wake(target, "notify", CandidateOrigin::ExplicitNotify));
            }
        }
        if !skip_prose_mentions {
            for raw in &mentions.prose_direct {
                if mentions.explicit_direct.contains(raw) {
                    continue;
                }
                for target in resolve_actor_ref(raw, sf).await? {
                    has_resolved_target |= !is_same_actor(&target, &ev.actor);
                    out.push(ctx.wake(target, "mention", CandidateOrigin::Direct));
                }
            }
        }
        let role_scope = RoleScope::from_node(&node, &scopes, side_question_branch.is_some());
        let is_pm_author = shepherd.as_ref().is_some_and(|s| is_same_actor(&s.pm_id, &ev.actor))
            || is_pm_shepherd_actor_state(&ev.actor, sf).await?;
        let redirect_lead_to_pm = shepherd.is_some() && !is_human_author && !is_pm_author;
        for role in &mentions.explicit_roles {
            for target in expand_role_for_scope(
                role,
                shepherd.as_ref(),
                redirect_lead_to_pm,
                &role_scope,
                sf,
            )
            .await?
            {
                has_resolved_target |= !is_same_actor(&target, &ev.actor);
                out.push(ctx.wake(target, format!("role:{role}"), CandidateOrigin::ExplicitNotify));
            }
        }
        if !skip_prose_mentions {
            for role in &mentions.prose_roles {
                if mentions.explicit_roles.contains(role) {
                    continue;
                }
                let (delivery, escalated) = if role == ROLE_LEAD && !redirect_lead_to_pm {
                    let escalated = urgent
                        || is_pm_author
                        || node.tags.iter().any(|t| crate::waiting::is_waiting_tag(t));
                    let preview_only = !is_human_author
                        && !escalated
                        && is_task_thread_reply(&node, &scopes, sf).await?;
                    let delivery =
                        if preview_only { WakeDelivery::Preview } else { WakeDelivery::Wake };
                    (delivery, escalated)
                } else {
                    (WakeDelivery::Wake, false)
                };
                for target in expand_role_for_scope(
                    role,
                    shepherd.as_ref(),
                    redirect_lead_to_pm,
                    &role_scope,
                    sf,
                )
                .await?
                {
                    has_resolved_target |= !is_same_actor(&target, &ev.actor);
                    out.push(ctx.build(
                        target,
                        format!("role:{role}"),
                        CandidateOrigin::RoleBroadcast,
                        delivery,
                        escalated,
                    ));
                }
            }
        }

        // 2. Explicit `needs_decision` targeting a human (or `role:owner`).
        if let Some(nd) = node.body.get("needs_decision").filter(|v| is_truthy_decision(v)) {
            let from =
                nd.get("from").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let targets = match from {
                Some(h) => {
                    let key = if h.starts_with("human:") || h.starts_with("agent:") {
                        h.to_string()
                    } else {
                        format!("human:{h}")
                    };
                    resolve_actor_ref(&key, sf).await?
                }
                None => expand_role("owner", sf).await?,
            };
            let urgent_ctx = CandidateCtx { urgent: true, ..ctx };
            for target in targets {
                has_resolved_target |= !is_same_actor(&target, &ev.actor);
                out.push(urgent_ctx.wake(target, "needs_decision", CandidateOrigin::Direct));
            }
        }

        // 3. Unmentioned `human:*` posts on a channel route to the channel's `leads`/responder
        //    (or primary lead fallback when no channel-specific lead/responder is bound).
        //    Count resolved non-self `body["to"]` handles (written by `reply_in_store`, which emits
        //    its own message event) so addressed replies do not also wake the channel lead.
        if is_human_author && !has_resolved_target {
            if let Some(arr) = node.body.get("to").and_then(Value::as_array) {
                for raw in arr.iter().filter_map(Value::as_str) {
                    if resolve_actor_ref_for_scope(raw, &role_scope, sf)
                        .await?
                        .iter()
                        .any(|target| !is_same_actor(target, &ev.actor))
                    {
                        has_resolved_target = true;
                        break;
                    }
                }
            }
        }
        let event_version =
            ev.payload.get("version").and_then(Value::as_u64).unwrap_or(node.version);
        if !people_only
            && is_human_author
            && !has_resolved_target
            && is_human_post_node(&node, &text, event_version)
        {
            if let Some(ref s) = shepherd {
                // Option B direct thread ownership: unmentioned human follow-ups on a thread owned
                // by an active `pm-<id>` wake strictly that shepherd instead of the channel lead.
                out.push(ctx.wake(s.pm_id.clone(), "human_post", CandidateOrigin::ChannelLead));
            } else if let Some(ref sq) = side_question_branch {
                // Side-question (`/btw`) branches keep `channel:*` out of `scopes` so channel and
                // parent subscribers never wake, while routing unmentioned human turns/follow-ups
                // strictly to the branch's explicit `wake_targets` or origin channel responder.
                let mut sq_targets = BTreeSet::new();
                if let Some(arr) = sq.body.get("wake_targets").and_then(Value::as_array) {
                    for raw in arr.iter().filter_map(Value::as_str) {
                        for target in resolve_actor_ref(raw, sf).await? {
                            sq_targets.insert(target);
                        }
                    }
                }
                if sq_targets.is_empty() {
                    let ch_scope = body_str(&sq.body, "origin_channel")
                        .and_then(normalize_channel_scope)
                        .unwrap_or_else(|| PRIMARY_CHANNEL_SCOPE.to_string());
                    for target in resolve_channel_human_post_targets(&ch_scope, sf).await? {
                        sq_targets.insert(target);
                    }
                }
                for target in sq_targets {
                    out.push(ctx.wake(target, "human_post", CandidateOrigin::ChannelLead));
                }
            } else {
                let mut channel_targets = BTreeSet::new();
                for ch_scope in scopes.iter().filter(|s| s.starts_with("channel:")) {
                    for target in resolve_channel_human_post_targets(ch_scope, sf).await? {
                        channel_targets.insert(target);
                    }
                }
                for target in channel_targets {
                    out.push(ctx.wake(target, "human_post", CandidateOrigin::ChannelLead));
                }
            }
        }

        // 4. Task created/updated in `status:in_review` -> wake `review_by` actors.
        if has_tag(&node.tags, "task")
            && status_of(&node.tags, &node.body).as_deref() == Some("in_review")
            && ev.actor != STORE_PRINCIPAL
        {
            for target in collect_reviewers(&node.id, sf).await? {
                out.push(ctx.wake(target, "review_requested", CandidateOrigin::Direct));
            }
        }

        // 5. `subscribes` edges on node, thread/parent, or channel (filtered by `WakeMode` + opt-out).
        let mut subscribers = BTreeSet::new();
        for scope in &scopes {
            let scope_dst = scope_edge_dst(scope);
            for e in
                read_edges(sf, &format!("edges?dst={scope_dst}&kind={EDGE_SUBSCRIBES}")).await?
            {
                subscribers.insert(e.src);
            }
        }
        for sub in subscribers {
            for target in resolve_actor_ref(&sub, sf).await? {
                out.push(ctx.wake(target, "subscription", CandidateOrigin::Subscription));
            }
        }
        // Only for new posts and tasks: a rename rewrites every message in the channel.
        if event_version <= 1
            && !has_tag(&node.tags, "channel")
            && scopes.iter().any(|s| s.starts_with("channel:"))
        {
            if let Some(channel) = resolve_user_channel(&node, sf).await? {
                let mut own_scopes: Vec<String> =
                    scopes.iter().filter(|s| !s.starts_with("channel:")).cloned().collect();
                own_scopes.push(channel.id.clone());
                let own = CandidateCtx { scopes: &own_scopes, ..ctx };
                for sub in user_channel_followers(&channel, sf).await? {
                    for target in resolve_actor_ref(&sub, sf).await? {
                        out.push(own.wake(target, "subscription", CandidateOrigin::Subscription));
                    }
                }
            }
        }

        if let Some(ref s) = shepherd {
            let targets_other_owner =
                body_to_targets_other_owner(&node.body, s, redirect_lead_to_pm, sf).await?;
            let rctx = ShepherdRouteCtx {
                shepherd: s,
                is_human_author,
                from_pm: is_pm_author,
                actor: &ev.actor,
                targets_other_owner,
            };
            out = apply_goal_shepherd_routing(out, rctx, sf).await?;
        } else {
            out = drop_non_owning_scoped_pm_subscriptions(out, sf).await?;
        }
        if people_only {
            for c in &mut out { c.people_only = true; }
        }

        Ok(out)
    }

    async fn collect_tags_added(
        &self,
        ev: &StoreEvent,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        // `node_tags_delta_payload` stores newly added tags in `delta` and the full
        // post-commit tag set in `tags`; inspect `delta` so adding unrelated tags
        // (such as `waiting:*`) to an already-`in_review` task does not re-wake reviewers.
        let added: Vec<&str> = ev
            .payload
            .get("delta")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !added.contains(&"status:in_review") {
            return Ok(Vec::new());
        }
        let Some(node) = read_node(sf, &ev.target).await? else {
            return Ok(Vec::new());
        };
        if node.deleted || !has_tag(&node.tags, "task") {
            return Ok(Vec::new());
        }
        let scopes = node_scopes(&node);
        let summary = format!("review requested on {}", node.id);
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id: &node.id,
            actor: &ev.actor,
            source_seq: ev.seq,
            summary: &summary,
            urgent: is_urgent_signal(&node.tags, &node.body),
        };
        let mut out = Vec::new();
        for target in collect_reviewers(&node.id, sf).await? {
            out.push(ctx.wake(target, "review_requested", CandidateOrigin::Direct));
        }
        Ok(out)
    }

    async fn collect_edge_put(
        &self,
        ev: &StoreEvent,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        let src = ev.payload.get("src").and_then(Value::as_str).unwrap_or("");
        let dst = ev.payload.get("dst").and_then(Value::as_str).unwrap_or("");
        let kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
        let (actor_raw, raw_tid, reason) = match kind {
            EDGE_ASSIGNED_TO => {
                if src.starts_with("agent:") || src.starts_with("human:") {
                    (src, dst, "assigned")
                } else {
                    (dst, src, "assigned")
                }
            }
            EDGE_REVIEW_BY => {
                let (rev, raw_tid) = if src.starts_with("agent:") || src.starts_with("human:") {
                    (src, dst)
                } else {
                    (dst, src)
                };
                let tid = raw_tid.strip_prefix("node:").unwrap_or(raw_tid);
                let in_review = read_node(sf, tid).await?.is_some_and(|n| {
                    !n.deleted && status_of(&n.tags, &n.body).as_deref() == Some("in_review")
                });
                if !in_review {
                    return Ok(Vec::new());
                }
                (rev, tid, "review_requested")
            }
            _ => return Ok(Vec::new()),
        };
        let task_id = raw_tid.strip_prefix("node:").unwrap_or(raw_tid);
        let node = read_node(sf, task_id).await?;
        let scopes = node.as_ref().map(node_scopes).unwrap_or_else(|| vec![task_id.to_string()]);
        let urgent = node.as_ref().is_some_and(|n| is_urgent_signal(&n.tags, &n.body));
        let summary = format!("{reason}: {task_id}");
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id: task_id,
            actor: &ev.actor,
            source_seq: ev.seq,
            summary: &summary,
            urgent,
        };
        let role_scope = RoleScope::from_node_opt(node.as_ref(), task_id, &scopes);
        let mut out = Vec::new();
        for target in resolve_actor_ref_for_scope(actor_raw, &role_scope, sf).await? {
            out.push(ctx.wake(target, reason, CandidateOrigin::Direct));
        }
        Ok(out)
    }

    async fn collect_feedback_promoted(
        &self,
        ev: &StoreEvent,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        // In ephemeral mode (`[swarm.task_dispatch].enabled = true`), `TaskDispatcher` polls and
        // claims `status:todo` feedback tasks directly; yield so standing lead triage does not race.
        if TaskDispatchConfig::is_enabled_in_config_path(self.config_path.as_deref())? {
            return Ok(Vec::new());
        }
        let task_id = ev
            .payload
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let t = ev.target.trim();
                (!t.is_empty()).then_some(t)
            });
        let Some(task_id) = task_id else {
            return Ok(Vec::new());
        };
        let Some(task) = read_node(sf, task_id).await?.filter(|n| !n.deleted) else {
            return Ok(Vec::new());
        };
        if !has_tag(&task.tags, "task")
            || !is_human_feedback_task(&task)
            || has_tag(&task.tags, TAG_PARKED)
            || status_of(&task.tags, &task.body).as_deref() != Some("todo")
            || is_auto_audit_feedback(&task)
        {
            return Ok(Vec::new());
        }
        if !read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_ASSIGNED_TO}"))
            .await?
            .is_empty()
            || !read_edges(sf, &format!("edges?src={task_id}&kind={EDGE_ASSIGNED_TO}"))
                .await?
                .is_empty()
        {
            return Ok(Vec::new());
        }

        let feedback_id = ev
            .payload
            .get("feedback_id")
            .and_then(Value::as_str)
            .or_else(|| body_str(&task.body, "feedback_id"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let feedback = match feedback_id {
            Some(fid) => read_node(sf, fid).await?.filter(|n| !n.deleted),
            None => None,
        };
        if feedback
            .as_ref()
            .is_some_and(|fb| is_auto_audit_feedback(fb) || has_tag(&fb.tags, MESSAGE_TAG))
        {
            return Ok(Vec::new());
        }

        let submitter = feedback
            .as_ref()
            .map(|fb| fb.owner.as_str())
            .filter(|p| is_human_principal(p))
            .or_else(|| is_human_principal(&task.owner).then_some(task.owner.as_str()))
            .or_else(|| is_human_principal(&ev.actor).then_some(ev.actor.as_str()));
        let Some(submitter) = submitter else {
            return Ok(Vec::new());
        };

        let mut scopes = resolve_node_scopes(&task, sf).await?;
        let mut channel_scopes: Vec<String> =
            scopes.iter().filter(|s| s.starts_with("channel:")).cloned().collect();
        if channel_scopes.is_empty() {
            if let Some(ref fb) = feedback {
                for s in resolve_node_scopes(fb, sf).await? {
                    if s.starts_with("channel:") && !channel_scopes.contains(&s) {
                        scopes.push(s.clone());
                        channel_scopes.push(s);
                    }
                }
            }
        }
        if channel_scopes.is_empty() {
            channel_scopes.push(PRIMARY_CHANNEL_SCOPE.to_string());
        }

        let mut lead_targets = BTreeSet::new();
        for ch_scope in &channel_scopes {
            for target in resolve_channel_human_post_targets(ch_scope, sf).await? {
                lead_targets.insert(target);
            }
        }
        if lead_targets.is_empty() {
            return Ok(Vec::new());
        }

        let detail = body_str(&task.body, "title")
            .map(str::to_string)
            .unwrap_or_else(|| extract_text(&task.body));
        let summary_src = if detail.is_empty() {
            format!("feedback promoted: {}", task.id)
        } else {
            format!("feedback promoted ({}): {detail}", task.id)
        };
        let summary = summarize_text(&summary_src, &task.id);
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id: &task.id,
            actor: submitter,
            source_seq: ev.seq,
            summary: &summary,
            // Non-preempting: human `actor` delivers immediately through `AttentionCap` (<1s)
            // without setting `urgent: true` (so active lead turns are never cancelled mid-step).
            urgent: false,
        };
        Ok(lead_targets
            .into_iter()
            .filter(|target| !is_same_actor(target, &ev.actor))
            .map(|target| {
                ctx.wake(target, WAKE_REASON_FEEDBACK_PROMOTED, CandidateOrigin::ChannelLead)
            })
            .collect())
    }

    async fn collect_wait_opened(
        &self,
        ev: &StoreEvent,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        if ev.payload.get("wake_via_lifecycle").and_then(Value::as_bool) == Some(true) {
            return Ok(Vec::new());
        }
        let Some(raw_target) = ev.payload.get("wait_target").and_then(Value::as_str) else {
            return Ok(Vec::new());
        };
        let Ok(target) = WaitTarget::parse(raw_target) else {
            return Ok(Vec::new());
        };
        if !target.wakes_on_open() {
            return Ok(Vec::new());
        }
        let node_id = ev
            .payload
            .get("node_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ev.target.trim());
        if node_id.is_empty() {
            return Ok(Vec::new());
        }
        let node = read_node(sf, node_id).await?.filter(|n| !n.deleted);
        let scopes = node.as_ref().map_or_else(|| vec![node_id.to_string()], node_scopes);
        let fallback = format!("waiting on {target}: {node_id}");
        let summary = ev
            .payload
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|r| format!("{fallback} ({r})"))
            .unwrap_or_else(|| {
                node.as_ref()
                    .map(|n| summarize_text(&extract_text(&n.body), &fallback))
                    .unwrap_or(fallback)
            });
        let actor = ev
            .payload
            .get("requester")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(ev.actor.as_str());
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id,
            actor,
            source_seq: ev.seq,
            summary: &summary,
            urgent: false,
        };
        let shepherd = resolve_active_pm_for_node_state(node_id, true, sf).await?;
        let is_human_author = is_human_principal(actor);
        let is_pm_author = shepherd.as_ref().is_some_and(|s| is_same_actor(&s.pm_id, actor))
            || is_pm_shepherd_actor_state(actor, sf).await?;
        let redirect_lead_to_pm = shepherd.is_some() && !is_human_author && !is_pm_author;
        let role_scope = RoleScope::from_node_opt(node.as_ref(), node_id, &scopes);
        let mut out = Vec::new();
        match target.kind() {
            WaitTargetKind::Role => {
                let origin = if is_pm_author && target.id().eq_ignore_ascii_case(ROLE_LEAD) {
                    CandidateOrigin::ExplicitNotify
                } else {
                    CandidateOrigin::RoleBroadcast
                };
                for dest in expand_role_for_scope(
                    target.id(),
                    shepherd.as_ref(),
                    redirect_lead_to_pm,
                    &role_scope,
                    sf,
                )
                .await?
                {
                    out.push(ctx.wake(dest, "wait_opened", origin));
                }
            }
            WaitTargetKind::Human | WaitTargetKind::Agent => {
                let raw = target.as_target_string();
                if redirect_lead_to_pm
                    && !is_same_actor(&raw, actor)
                    && is_lead_target_state(&raw, sf).await?
                {
                    if let Some(ref s) = shepherd {
                        out.push(ctx.wake(s.pm_id.clone(), "wait_opened", CandidateOrigin::Direct));
                    }
                } else {
                    for dest in resolve_actor_ref(&raw, sf).await? {
                        if !is_same_actor(&dest, actor) {
                            out.push(ctx.wake(dest, "wait_opened", CandidateOrigin::Direct));
                        }
                    }
                }
            }
            WaitTargetKind::External => {}
        }
        if let Some(ref s) = shepherd {
            let rctx = ShepherdRouteCtx {
                shepherd: s,
                is_human_author,
                from_pm: is_pm_author,
                actor,
                targets_other_owner: false,
            };
            out = apply_goal_shepherd_routing(out, rctx, sf).await?;
        }
        Ok(out)
    }

    async fn collect_wait_resolved(
        &self,
        ev: &StoreEvent,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        if ev.payload.get("wake_via_lifecycle").and_then(Value::as_bool) == Some(true) {
            return Ok(Vec::new());
        }
        let node_id = ev
            .payload
            .get("node_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ev.target.trim());
        if node_id.is_empty() {
            return Ok(Vec::new());
        }
        let node = read_node(sf, node_id).await?.filter(|n| !n.deleted);
        // Brokered agent interaction nodes either unblock the live turn directly or resume via
        // the dedicated deduplicated `tool_access_resolved` wake on `decision.answered`.
        if node.as_ref().is_some_and(is_brokered_inbox_interaction_node) {
            return Ok(Vec::new());
        }
        if node.as_ref().is_some_and(is_diff_review_entity_node)
            && ev
                .payload
                .get("wait_target")
                .and_then(Value::as_str)
                .and_then(|raw| WaitTarget::parse(raw).ok())
                .is_some_and(|t| !t.wakes_on_open())
        {
            return Ok(Vec::new());
        }
        let requester = ev
            .payload
            .get("requester")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !is_store_principal(s))
            .map(str::to_string)
            .or_else(|| node.as_ref().and_then(node_wait_requester));
        let Some(requester) = requester else {
            return Ok(Vec::new());
        };
        let resolved_by = ev
            .payload
            .get("resolved_by")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(ev.actor.as_str());
        let scopes = node.as_ref().map_or_else(|| vec![node_id.to_string()], node_scopes);
        let wait_target = ev.payload.get("wait_target").and_then(Value::as_str).unwrap_or("target");
        let reason = ev.payload.get("reason").and_then(Value::as_str).unwrap_or("cleared");
        let summary = format!("wait resolved ({wait_target}, {reason}): {node_id}");
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id,
            actor: resolved_by,
            source_seq: ev.seq,
            summary: &summary,
            urgent: false,
        };
        let mut out = Vec::new();
        for dest in resolve_actor_ref(&requester, sf).await? {
            if !is_same_actor(&dest, resolved_by) {
                out.push(ctx.wake(dest, "wait_resolved", CandidateOrigin::Direct));
            }
        }
        if let Some(ref s) = resolve_active_pm_for_node_state(node_id, true, sf).await? {
            // Route resolved waits on a PM-owned goal/thread (e.g. a wait opened by `lead` before
            // handoff) to the active `pm-<id>` rather than `lead`, unless `pm-<id>` itself
            // resolved it.
            let from_pm = is_same_actor(&s.pm_id, resolved_by)
                || is_pm_shepherd_actor_state(resolved_by, sf).await?;
            let rctx = ShepherdRouteCtx {
                shepherd: s,
                is_human_author: false,
                from_pm,
                actor: resolved_by,
                targets_other_owner: false,
            };
            out = apply_goal_shepherd_routing(out, rctx, sf).await?;
        }
        Ok(out)
    }

    async fn collect_tool_access_resolved(
        &self,
        ev: &StoreEvent,
        sf: &StateFn,
        paused_decision: bool,
    ) -> Result<Vec<WakeCandidate>, String> {
        let wake = if paused_decision {
            extract_paused_decision_resolved_wake(ev, sf).await?
        } else {
            extract_tool_access_resolved_wake(ev, sf).await?
        };
        let Some(wake) = wake else {
            return Ok(Vec::new());
        };
        let scopes = node_scopes(&wake.node);
        // Keep `urgent: false`: `AttentionCap` delivers human-authored wakes immediately without
        // preempting or cancelling an active agent turn.
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id: &wake.inbox_id,
            actor: &wake.actor,
            source_seq: ev.seq,
            summary: &wake.summary,
            urgent: false,
        };
        let mut cand = ctx.wake(
            wake.agent_target,
            WAKE_REASON_TOOL_ACCESS_RESOLVED,
            CandidateOrigin::Direct,
        );
        cand.tool_access = Some(wake.detail);
        Ok(vec![cand])
    }

    async fn collect_custom_event(
        &self,
        ev: &StoreEvent,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        let k = ev.kind.as_str();
        if k == EVENT_TASK_NEEDS_DECISION {
            return self
                .collect_from_task_signal_with_meta(
                    &ev.payload,
                    "task_needs_decision",
                    false,
                    Some(ev.seq),
                    Some(&ev.actor),
                    sf,
                )
                .await;
        }
        if k == EVENT_TASK_DECIDED {
            return self
                .collect_from_task_signal_with_meta(
                    &ev.payload,
                    "task_decided",
                    true,
                    Some(ev.seq),
                    Some(&ev.actor),
                    sf,
                )
                .await;
        }
        if k.starts_with("node.")
            || k.starts_with("edge.")
            || k.starts_with("table.")
            || k.starts_with("trace.")
            || k.starts_with("wake.")
            || k.starts_with("diff.")
            || matches!(
                k,
                EVENT_TASK_UNBLOCKED
                    | EVENT_TASK_APPROVED
                    | EVENT_REVIEW_CHANGES_REQUESTED
                    | EVENT_AGENT_PAGED_OUT
                    | EVENT_AGENT_PAGED_IN
                    | EVENT_AGENT_RETIRED
                    | EVENT_AGENT_ERROR
                    | "shutdown"
            )
            || ev.target.starts_with("supervisor:")
        {
            return Ok(Vec::new());
        }
        let text = extract_text(&ev.payload);
        let urgent = ev.payload.get("side_question").and_then(Value::as_bool) != Some(true)
            && is_urgent_signal(&[], &ev.payload);
        let promoted_tid = (k == EVENT_TASK_PROMOTED).then(|| promoted_task_id(ev)).flatten();
        let summary = match promoted_tid.as_deref() {
            Some(tid) => promoted_task_summary(&ev.kind, tid, &text),
            None => summarize_text(&text, &ev.kind),
        };
        let ref_node_id = promoted_tid.as_deref().unwrap_or_else(|| {
            ["node_id", "task_id", "goal_id", "scope_id", "thread_id", "message_id"]
                .into_iter()
                .find_map(|key| {
                    ev.payload
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or(ev.target.as_str())
        });
        let mut scopes = vec![ev.target.clone()];
        if ref_node_id != ev.target {
            scopes.push(ref_node_id.to_string());
        }
        // `agent.page_in_failed` and `goal.pm_receipt` are automated supervisor events often
        // emitted under `agent:lead` targeting `role:lead`. Attribute self-suppression to the
        // subject `actor_id`/`pm_id`/`principal` so it never self-wakes while `lead` receives it.
        let suppressed_actor = matches!(k, EVENT_AGENT_PAGE_IN_FAILED | EVENT_TASK_PM_RECEIPT)
            .then(|| {
                ev.payload
                    .get("pm_id")
                    .or_else(|| ev.payload.get("actor_id"))
                    .or_else(|| ev.payload.get("principal"))
                    .and_then(Value::as_str)
                    .and_then(|raw| canonical_actor_id(raw).ok())
            })
            .flatten();
        let wake_actor = suppressed_actor.as_deref().unwrap_or(ev.actor.as_str());
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id: ref_node_id,
            actor: wake_actor,
            source_seq: ev.seq,
            summary: &summary,
            urgent,
        };
        let mut raw_targets = BTreeSet::new();
        let primary = ev.target.trim();
        if !primary.is_empty() {
            raw_targets.insert(primary.to_string());
        }
        if k == EVENT_KIND_MESSAGE {
            if let Some(arr) = ev.payload.get("to").and_then(Value::as_array) {
                for raw in arr.iter().filter_map(Value::as_str).map(str::trim) {
                    if !raw.is_empty() {
                        raw_targets.insert(raw.to_string());
                    }
                }
            }
        }
        let is_global_circuit = k == EVENT_TASK_DISPATCH_RESUME
            || ev.payload.get("global_circuit_open").and_then(Value::as_bool) == Some(true);
        let is_receipt = k == EVENT_TASK_PM_RECEIPT;
        if is_receipt
            && !raw_targets.iter().any(|t| {
                t.starts_with("role:") || t.starts_with("agent:") || t.starts_with("human:")
            })
        {
            let recipient = ev
                .payload
                .get("recipient")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(crate::task_shepherd::TAG_ROLE_LEAD);
            raw_targets.insert(recipient.to_string());
        }
        let receipt_escalated = is_receipt
            && (urgent || ev.payload.get("escalation").and_then(Value::as_bool) == Some(true));
        let receipt_delivery = if is_receipt && !receipt_escalated {
            WakeDelivery::Preview
        } else {
            WakeDelivery::Wake
        };
        let shepherd = if is_receipt {
            None
        } else {
            resolve_event_goal_shepherd(ev, ref_node_id, sf).await?
        };
        let mut out = Vec::new();
        if k == EVENT_TASK_PROMOTED {
            if let Some(ref s) = shepherd {
                if suppressed_actor.as_deref() != Some(s.pm_id.as_str()) {
                    out.push(ctx.wake(
                        s.pm_id.clone(),
                        format!("event:{k}"),
                        CandidateOrigin::Direct,
                    ));
                }
            } else if let Some(tid) = promoted_tid.as_deref() {
                if is_human_originated_promoted_task(tid, sf).await? {
                    let prom_ctx = CandidateCtx { urgent: false, ..ctx };
                    for lead in resolve_primary_leads(sf).await? {
                        if suppressed_actor.as_deref() == Some(lead.as_str())
                            || is_same_actor(&lead, wake_actor)
                        {
                            continue;
                        }
                        out.push(prom_ctx.wake(
                            lead,
                            format!("event:{k}"),
                            CandidateOrigin::Direct,
                        ));
                    }
                }
            }
        }
        let role_scope = RoleScope::from_event(ev, ref_node_id);
        let is_human_author = is_human_principal(&ev.actor);
        let is_pm_author = shepherd.as_ref().is_some_and(|s| is_same_actor(&s.pm_id, wake_actor))
            || is_pm_shepherd_actor_state(wake_actor, sf).await?;
        let redirect_lead_to_pm =
            !is_global_circuit && shepherd.is_some() && !is_human_author && !is_pm_author;
        for raw_target in raw_targets {
            if let Some(role) = raw_target.strip_prefix("role:") {
                let pm_lead_handoff =
                    !is_receipt && is_pm_author && role.trim().eq_ignore_ascii_case(ROLE_LEAD);
                let origin = if pm_lead_handoff {
                    CandidateOrigin::ExplicitNotify
                } else {
                    CandidateOrigin::RoleBroadcast
                };
                let escalated = receipt_escalated || pm_lead_handoff;
                for target in expand_role_for_scope(
                    role,
                    shepherd.as_ref(),
                    redirect_lead_to_pm,
                    &role_scope,
                    sf,
                )
                .await?
                {
                    if suppressed_actor.as_deref() == Some(target.as_str()) {
                        continue;
                    }
                    out.push(ctx.build(
                        target,
                        format!("role:{role}"),
                        origin,
                        receipt_delivery,
                        escalated,
                    ));
                }
            } else if raw_target.starts_with("agent:")
                || raw_target.starts_with("human:")
                || (k == EVENT_WORKER_ERROR
                    && redirect_lead_to_pm
                    && is_lead_target_state(&raw_target, sf).await?)
            {
                if redirect_lead_to_pm && is_lead_target_state(&raw_target, sf).await? {
                    if let Some(ref s) = shepherd {
                        if suppressed_actor.as_deref() != Some(s.pm_id.as_str()) {
                            out.push(ctx.build(
                                s.pm_id.clone(),
                                format!("event:{k}"),
                                CandidateOrigin::Direct,
                                receipt_delivery,
                                receipt_escalated,
                            ));
                        }
                        continue;
                    }
                }
                for target in resolve_actor_ref(&raw_target, sf).await? {
                    if suppressed_actor.as_deref() == Some(target.as_str()) {
                        continue;
                    }
                    out.push(ctx.build(
                        target,
                        format!("event:{k}"),
                        CandidateOrigin::Direct,
                        receipt_delivery,
                        receipt_escalated,
                    ));
                }
            }
        }
        if let Some(ref s) = shepherd {
            if !is_global_circuit {
                let rctx = ShepherdRouteCtx {
                    shepherd: s,
                    is_human_author,
                    from_pm: is_pm_author,
                    actor: wake_actor,
                    targets_other_owner: false,
                };
                out = apply_goal_shepherd_routing(out, rctx, sf).await?;
            }
        }
        if k == EVENT_KIND_MESSAGE
            && (is_people_only_value(&ev.payload)
                || read_node(sf, ref_node_id).await?.as_ref().is_some_and(is_people_only_message))
        {
            for c in &mut out { c.people_only = true; }
        }
        Ok(out)
    }

    async fn collect_from_task_signal(
        &self,
        payload: &Value,
        reason: &str,
        include_working_on: bool,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        self.collect_from_task_signal_with_meta(payload, reason, include_working_on, None, None, sf)
            .await
    }

    async fn collect_from_task_signal_with_meta(
        &self,
        payload: &Value,
        reason: &str,
        include_working_on: bool,
        fallback_seq: Option<u64>,
        fallback_actor: Option<&str>,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        let task_id = payload
            .get("task_id")
            .or_else(|| payload.get("node_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if task_id.is_empty() {
            return Ok(Vec::new());
        }
        let source_seq =
            payload.get("source_seq").and_then(Value::as_u64).or(fallback_seq).unwrap_or(0);
        let actor = payload
            .get("reviewer")
            .or_else(|| payload.get("requested_by"))
            .or_else(|| payload.get("resolved_by"))
            .and_then(Value::as_str)
            .or(fallback_actor)
            .unwrap_or(STORE_PRINCIPAL)
            .to_string();
        let node = read_node(sf, task_id).await?;
        let scopes = node.as_ref().map(node_scopes).unwrap_or_else(|| vec![task_id.to_string()]);
        let urgent = node.as_ref().is_some_and(|n| is_urgent_signal(&n.tags, &n.body));

        let mut raw_targets = BTreeSet::new();
        for e in
            read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_ASSIGNED_TO}")).await?
        {
            raw_targets.insert(e.src);
        }
        for e in read_edges(sf, &format!("edges?src={task_id}&kind={EDGE_ASSIGNED_TO}")).await? {
            raw_targets.insert(e.dst.to_string());
        }
        if include_working_on {
            for e in
                read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_WORKING_ON}")).await?
            {
                raw_targets.insert(e.src);
            }
        }
        let creator = payload
            .get("owner")
            .and_then(Value::as_str)
            .or_else(|| node.as_ref().map(|n| n.owner.as_str()))
            .map(str::trim)
            .filter(|o| !o.is_empty() && *o != STORE_PRINCIPAL);
        let shepherd = resolve_active_pm_for_task_state(task_id, sf).await?;
        // On `changes_requested`, route strictly to the active assignee(s) when present so the
        // task creator (e.g. `agent:lead` or a human feedback author) isn't spuriously woken on
        // internal review rework.
        if reason != "changes_requested" {
            if let Some(owner) = creator {
                raw_targets.insert(owner.to_string());
            }
        } else if raw_targets.is_empty() {
            let fallback = match node.as_ref() {
                Some(n) => crate::waiting::changes_requested_wake_fallback(
                    n,
                    creator,
                    shepherd.as_ref().map(|s| s.pm_id.as_str()),
                ),
                None => creator.map(str::to_string),
            };
            if let Some(target) = fallback {
                raw_targets.insert(target);
            }
        }
        // When a task reaches `approved`, wake its active `pm-<id>` shepherd (if any); otherwise,
        // for human-created tasks, wake the primary lead so standing swarms close it out cleanly.
        if reason == "task_approved" {
            if let Some(ref s) = shepherd {
                raw_targets.insert(s.pm_id.clone());
            } else if creator.is_some_and(is_human_principal) {
                for lead in resolve_primary_leads(sf).await? {
                    raw_targets.insert(lead);
                }
            }
        }

        let summary = format!("{reason}: {task_id}");
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id: task_id,
            actor: &actor,
            source_seq,
            summary: &summary,
            urgent,
        };
        let role_scope = RoleScope::from_node_opt(node.as_ref(), task_id, &scopes);
        let mut out = Vec::new();
        for raw in raw_targets {
            if let Some(ref s) = shepherd {
                if is_lead_target_state(&raw, sf).await? {
                    out.push(ctx.wake(s.pm_id.clone(), reason, CandidateOrigin::Direct));
                    continue;
                }
            }
            for target in resolve_actor_ref_for_scope(&raw, &role_scope, sf).await? {
                out.push(ctx.wake(target, reason, CandidateOrigin::Direct));
            }
        }
        Ok(out)
    }

    pub(crate) async fn finalize_candidates(
        &self,
        cands: Vec<WakeCandidate>,
        sf: &StateFn,
    ) -> Result<Output, String> {
        if cands.is_empty() {
            return Ok(Output::default());
        }
        // Group per target first, then filter each candidate against `WakeMode` and sticky
        // `actor_opt_outs` *before* collapsing so a dropped subscription wake never masks a
        // surviving preview (and a preview never masks a surviving hybrid subscription wake).
        let mut grouped: BTreeMap<String, Vec<WakeCandidate>> = BTreeMap::new();
        for c in cands {
            if !is_same_actor(&c.target, &c.actor) {
                grouped.entry(c.target.clone()).or_default().push(c);
            }
        }

        let mut out = Output::default();
        let mut preview_ops = Vec::new();
        let mut thread_id_cache: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut sender_peers_cache: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
        let mut prov_cache = WakeProvenanceCache::default();
        for (target, target_cands) in grouped {
            let Some(actor_node) = read_node(sf, &target).await? else {
                continue;
            };
            if !is_actor_wakeable(&actor_node) {
                continue;
            }
            let is_human = has_tag(&actor_node.tags, TAG_HUMAN) || target.starts_with("human:");
            let target_roles = roles_from_actor_node(&actor_node);
            let default_mentions_only = if is_human {
                self.default_human_mentions_only
            } else {
                self.default_agent_mentions_only
            };
            // Fail closed per actor on malformed wake-mode metadata so one bad actor node does not
            // suppress wakes for other valid targets on the same commit.
            let wake_mode = match parse_actor_wake_mode(&actor_node, default_mentions_only) {
                Ok(mode) => mode,
                Err(_) => WakeMode::MentionsOnly,
            };
            let opt_outs = actor_opt_outs(&actor_node);

            let mut winner: Option<WakeCandidate> = None;
            for mut c in target_cands {
                if c.people_only && !is_human {
                    continue;
                }
                if !is_human && !is_human_principal(&c.actor) && c.actor != STORE_PRINCIPAL {
                    if let Some(peers) =
                        resolve_sender_allowed_peers(&c.actor, sf, &mut sender_peers_cache).await?
                    {
                        if !crate::spawn::is_peer_allowed_roles(&peers, &target, &target_roles) {
                            continue;
                        }
                    }
                }
                if !c.origin.is_direct() && !wake_mode.allows_subscriptions() {
                    continue;
                }
                if opt_outs.matches_any(&c.scopes)
                    && c.origin.suppressed_by_opt_out(c.urgent, c.escalated)
                {
                    continue;
                }
                match winner {
                    None => winner = Some(c),
                    Some(ref mut prev) => {
                        let merged_urgent = prev.urgent || c.urgent;
                        let merged_trust =
                            std::mem::take(&mut prev.trust).merge(std::mem::take(&mut c.trust));
                        if (c.delivery, c.origin) > (prev.delivery, prev.origin) {
                            *prev = c;
                        }
                        prev.urgent = merged_urgent;
                        prev.trust = merged_trust;
                    }
                }
            }
            let Some(mut cand) = winner else {
                continue;
            };

            // Deduplicate via per-actor `swarm.wake.cursor.<target>`.
            let ckey = Self::cursor_key(&target);
            let mut cur: WakeCursorState = read_state_typed(sf, &ckey).await?.unwrap_or_default();
            let dedup_id = match cand.delivery {
                WakeDelivery::Wake
                    if matches!(
                        cand.reason.as_str(),
                        WAKE_REASON_FEEDBACK_PROMOTED | WAKE_REASON_TOOL_ACCESS_RESOLVED
                    ) =>
                {
                    format!("{}:{}", cand.reason, cand.node_id)
                }
                WakeDelivery::Wake => {
                    format!("{}:{}:{}", cand.source_seq, cand.reason, cand.node_id)
                }
                WakeDelivery::Preview => format!(
                    "{}:{}:{}:{}",
                    cand.source_seq,
                    cand.delivery.as_str(),
                    cand.reason,
                    cand.node_id
                ),
            };
            if cand.source_seq > 0 && cur.recent_keys.iter().any(|k| k == &dedup_id) {
                continue;
            }
            if cand.source_seq > cur.last_seq {
                cur.last_seq = cand.source_seq;
            }
            if cand.source_seq > 0 {
                cur.recent_keys.push(dedup_id);
                if cur.recent_keys.len() > 32 {
                    let drop_n = cur.recent_keys.len() - 32;
                    cur.recent_keys.drain(0..drop_n);
                }
            }
            let thread_id = if let Some(cached) = thread_id_cache.get(&cand.node_id) {
                cached.clone()
            } else {
                let resolved = resolve_wake_thread_id(&cand.node_id, sf).await?;
                thread_id_cache.insert(cand.node_id.clone(), resolved.clone());
                resolved
            };
            cand.trust.resolve(sf, &mut prov_cache).await;
            let handle_kind = if is_human { TAG_HUMAN } else { TAG_AGENT };
            let mut payload = json!({
                "target": target,
                "actor_kind": handle_kind,
                "delivery": cand.delivery,
                "reason": cand.reason,
                "urgent": cand.urgent,
                "node_id": cand.node_id,
                "actor": cand.actor,
                "source_seq": cand.source_seq,
                "summary": cand.summary,
            });
            if let Some(obj) = payload.as_object_mut() {
                if let Some(tid) = thread_id {
                    obj.insert("thread_id".into(), json!(tid));
                }
                cand.trust.stamp_into(obj);
                if let Some(detail) = cand.tool_access {
                    obj.insert("tool_access".into(), detail);
                }
            }
            out = out.with_state_put(ckey, json!(cur));
            match cand.delivery {
                WakeDelivery::Wake => {
                    out = out.with_emit(Event::new(EVENT_WAKE_DISPATCH, payload));
                }
                WakeDelivery::Preview => {
                    preview_ops.push(CommitOp::EmitEvent {
                        kind: EVENT_WAKE_PREVIEW.into(),
                        target: Self::preview_target(&target),
                        payload,
                        actor: STORE_PRINCIPAL.into(),
                    });
                }
            }
        }
        if !preview_ops.is_empty() {
            // Persist previews through `store.commit.apply` (already permitted in OOP `emit_allow`)
            // with empty `on_ok_emit` so `AttentionCap` never turns a preview into `wake.deliver`.
            out = out.with_emit(
                StoreAfterCommit {
                    preconditions: Vec::new(),
                    ops: preview_ops,
                    on_ok_emit: Vec::new(),
                }
                .into_event(),
            );
        }
        Ok(out)
    }
}

fn is_actor_wakeable(node: &Node) -> bool {
    // Ephemeral prefix-forked actors (`fork_of:*`) handle only their single routed wake and must
    // never be targeted by `@role:<r>` expansions, channel fallbacks, or subscriptions.
    !crate::role_fork::is_fork_node(node) && is_actor_node_wakeable(node)
}

fn push_unique(out: &mut Vec<String>, item: String) {
    if !out.contains(&item) {
        out.push(item);
    }
}

/// Resolves the originating root thread ID for a wake's `node_id` (when distinct from `node_id`)
/// so `wake.dispatch`, `wake.deliver`, and projected `swarm_wake` nodes carry `thread_id` for
/// thread-initiated replies even before a UI client has hydrated the child reply node.
async fn resolve_wake_thread_id(node_id: &str, sf: &StateFn) -> Result<Option<String>, String> {
    const MAX_HOPS: usize = 8;
    let Some(start) = crate::activity::normalize_node_ref(node_id) else {
        return Ok(None);
    };
    let Some(mut cur) = read_node(sf, &start).await?.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    let mut seen = BTreeSet::from([cur.id.clone()]);
    let mut last_post: Option<String> = None;
    for _ in 0..MAX_HOPS {
        if has_tag(&cur.tags, BRANCH_TAG) {
            break;
        }
        let body_thread = body_str(&cur.body, "thread_id")
            .or_else(|| body_str(&cur.body, "threadId"))
            .and_then(crate::activity::normalize_node_ref);
        let body_parent = BODY_PARENT_REF_KEYS
            .iter()
            .copied()
            .find_map(|k| body_str(&cur.body, k).and_then(crate::activity::normalize_node_ref))
            .filter(|id| id != &cur.id);
        let mut next_id = body_parent.or_else(|| body_thread.clone().filter(|id| id != &cur.id));
        if next_id.is_none() && body_thread.is_none() {
            next_id = body_str(&cur.body, "node_id")
                .and_then(crate::activity::normalize_node_ref)
                .filter(|id| id != &cur.id);
        }
        if next_id.is_none() {
            for e in read_edges(sf, &format!("edges?src={}", cur.id)).await? {
                if is_reply_edge_kind(&e.kind) && e.dst.starts_with("node:") {
                    if let Some(dst) =
                        crate::activity::normalize_node_ref(&e.dst).filter(|id| id != &cur.id)
                    {
                        next_id = Some(dst);
                        break;
                    }
                }
            }
        }
        let Some(nid) = next_id.filter(|id| seen.insert(id.clone())) else {
            break;
        };
        let Some(parent) = read_node(sf, &nid).await?.filter(|n| !n.deleted) else {
            break;
        };
        if has_tag(&parent.tags, BRANCH_TAG) {
            last_post = Some(parent.id.clone());
            break;
        }
        if !is_non_post_node(&parent)
            && (has_tag(&parent.tags, MESSAGE_TAG) || has_tag(&parent.tags, "post"))
        {
            last_post = Some(parent.id.clone());
        }
        cur = parent;
    }
    Ok(last_post.filter(|root| root != &start))
}

fn node_scopes(node: &Node) -> Vec<String> {
    if is_isolated_branch(node) {
        return vec![node.id.clone()];
    }
    let mut out = vec![node.id.clone()];
    let mut has_thread_ref = false;
    for key in ["thread_id", "parent_id", BODY_FIELD_REPLY_TO] {
        if let Some(s) = body_str(&node.body, key).and_then(normalize_scope) {
            has_thread_ref = true;
            push_unique(&mut out, s);
        }
    }
    if !has_thread_ref {
        if let Some(s) = body_str(&node.body, "node_id").and_then(normalize_scope) {
            push_unique(&mut out, s);
        }
    }
    if let Some(ch) = body_str(&node.body, "channel").and_then(normalize_channel_scope) {
        push_unique(&mut out, ch);
    }
    for t in &node.tags {
        if strip_prefix_ci(t, "channel:").is_some() {
            if let Some(ch) = normalize_channel_scope(t) {
                push_unique(&mut out, ch);
            }
        }
    }
    out
}

/// Resolves `node`'s scopes with bounded parent/thread-root inheritance so replies that omit
/// `thread_id` or `channel` still match thread/channel subscriptions, sticky opt-outs, and
/// channel-lead routing.
async fn resolve_node_scopes(node: &Node, sf: &StateFn) -> Result<Vec<String>, String> {
    Ok(resolve_node_scopes_with_branch(node, sf).await?.0)
}

async fn resolve_node_scopes_with_branch(
    node: &Node,
    sf: &StateFn,
) -> Result<(Vec<String>, Option<Node>), String> {
    if is_isolated_branch(node) {
        return Ok((vec![node.id.clone()], None));
    }
    let mut out = node_scopes(node);
    let mut has_channel = out.iter().any(|s| s.starts_with("channel:"));
    let mut in_isolated_branch = false;
    let mut side_question_branch: Option<Node> = None;
    let mut extra_roots = Vec::new();
    let mut visited = BTreeSet::from([node.id.clone()]);

    let has_thread_ref = body_str(&node.body, "thread_id").is_some()
        || body_str(&node.body, "parent_id").is_some()
        || body_str(&node.body, BODY_FIELD_REPLY_TO).is_some();
    let anchor_keys: &[&str] = if has_thread_ref {
        &["thread_id", "parent_id", BODY_FIELD_REPLY_TO]
    } else {
        &["node_id"]
    };
    for key in anchor_keys {
        let Some(ref_id) = body_str(&node.body, key).and_then(normalize_scope) else {
            continue;
        };
        if !visited.insert(ref_id.clone()) {
            continue;
        }
        let Some(anchor) = read_node(sf, &ref_id).await?.filter(|n| !n.deleted) else {
            continue;
        };
        if is_isolated_branch(&anchor) {
            in_isolated_branch = true;
            if side_question_branch.is_none() && is_side_question_branch(&anchor) {
                side_question_branch = Some(anchor);
            }
            continue;
        }
        if let Some(tid) = body_str(&anchor.body, "thread_id").and_then(normalize_scope) {
            push_unique(&mut out, tid.clone());
            if !visited.contains(&tid) {
                extra_roots.push(tid);
            }
        }
        if !has_channel {
            for ch in node_scopes(&anchor).into_iter().filter(|s| s.starts_with("channel:")) {
                push_unique(&mut out, ch);
                has_channel = true;
            }
        }
    }
    if !extra_roots.is_empty() {
        for root_id in extra_roots {
            if !visited.insert(root_id.clone()) {
                continue;
            }
            if let Some(root) = read_node(sf, &root_id).await?.filter(|n| !n.deleted) {
                if is_isolated_branch(&root) {
                    in_isolated_branch = true;
                    if side_question_branch.is_none() && is_side_question_branch(&root) {
                        side_question_branch = Some(root);
                    }
                    continue;
                }
                if !has_channel {
                    for ch in node_scopes(&root).into_iter().filter(|s| s.starts_with("channel:")) {
                        push_unique(&mut out, ch);
                        has_channel = true;
                    }
                }
            }
        }
    }
    if !has_channel
        && !in_isolated_branch
        && !node.id.starts_with("channel:")
        && (has_tag(&node.tags, "message") || has_tag(&node.tags, "post"))
    {
        push_unique(&mut out, PRIMARY_CHANNEL_SCOPE.to_string());
    }
    if in_isolated_branch {
        out.retain(|s| !s.starts_with("channel:"));
    }
    Ok((out, side_question_branch))
}

fn is_isolated_branch(node: &Node) -> bool {
    is_isolated_branch_node(node)
}

fn is_human_feedback_task(node: &Node) -> bool {
    has_tag(&node.tags, "task") && has_tag(&node.tags, TAG_SOURCE_HUMAN_FEEDBACK)
}

fn suppresses_prose_mentions(node: &Node, actor: &str) -> bool {
    has_tag(&node.tags, TAG_FEEDBACK)
        || is_tool_access_request_node(node)
        || is_brokered_inbox_interaction_node(node)
        || is_diff_review_entity_node(node)
        || node.id.starts_with("channel:")
        || has_tag(&node.tags, "channel")
        || is_side_question_branch(node)
        || is_human_feedback_task(node)
        || (actor == STORE_PRINCIPAL
            && has_tag(&node.tags, "goal")
            && body_str(&node.body, "origin_task_id").is_some())
}

fn parse_channel_routing(channel_node: &Node) -> Result<ChannelRoutingConfig, String> {
    let mut cfg = ChannelRoutingConfig::default();
    for ptr in ["/wake_on_human_posts", "/meta/wake_on_human_posts"] {
        if let Some(val) = channel_node.body.pointer(ptr).filter(|v| !v.is_null()) {
            let b = val
                .as_bool()
                .ok_or_else(|| format!("invalid {ptr} on '{}': expected bool", channel_node.id))?;
            cfg.wake_on_human_posts &= b;
        }
    }
    for ptr in ["/responder", "/meta/responder"] {
        if let Some(val) = channel_node.body.pointer(ptr).filter(|v| !v.is_null()) {
            let s = val.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
                format!("invalid {ptr} on '{}': expected non-empty string", channel_node.id)
            })?;
            cfg.responders.push(s.to_string());
        }
    }
    for ptr in ["/responders", "/meta/responders"] {
        if let Some(val) = channel_node.body.pointer(ptr).filter(|v| !v.is_null()) {
            let arr = val.as_array().ok_or_else(|| {
                format!("invalid {ptr} on '{}': expected array of strings", channel_node.id)
            })?;
            for item in arr {
                let s =
                    item.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
                        format!(
                            "invalid {ptr} entry on '{}': expected non-empty string",
                            channel_node.id
                        )
                    })?;
                cfg.responders.push(s.to_string());
            }
        }
    }
    Ok(cfg)
}

/// Body key listing a renamed channel's earlier names as `{ "name", "until_ms" }`, newest last.
pub const CHANNEL_PREVIOUS_NAMES: &str = "previous_names";

/// Returns the live user-created channel `node` was posted in, inheriting from its thread root or
/// parent. `scopes` can't tell: it folds every user-created channel into `channel:main`.
async fn resolve_user_channel(node: &Node, sf: &StateFn) -> Result<Option<Node>, String> {
    let named = |n: &Node| {
        body_str(&n.body, "channel")
            .into_iter()
            .chain(n.tags.iter().filter_map(|t| strip_prefix_ci(t, "channel:")))
            .map(strip_channel_prefix)
            .next()
    };
    let mut name = named(node);
    for key in ["thread_id", "parent_id"] {
        if name.is_some() {
            break;
        }
        if let Some(id) = body_str(&node.body, key).and_then(normalize_scope) {
            name = read_node(sf, &id).await?.filter(|n| !n.deleted).and_then(|n| named(&n));
        }
    }
    let Some(name) = name.filter(|n| is_valid_user_channel_name(n)) else {
        return Ok(None);
    };
    let channel = read_node(sf, &format!("channel:{name}")).await?;
    Ok(channel.filter(|n| parse_user_channel_node(n).is_some()))
}

/// Returns who follows the user-created `channel`, including under its earlier names: only an agent
/// may move its own `subscribes` edge, so a rename leaves it on the old name. If an earlier name is
/// in use again, edges made after the rename belong to that newer channel.
async fn user_channel_followers(
    channel: &Node,
    sf: &StateFn,
) -> Result<BTreeSet<String>, String> {
    let current =
        read_edges(sf, &format!("edges?dst=node:{}&kind={EDGE_SUBSCRIBES}", channel.id)).await?;
    let mut followers: BTreeSet<String> = current.into_iter().map(|e| e.src).collect();
    let previous = channel.body.get(CHANNEL_PREVIOUS_NAMES).and_then(Value::as_array);
    for prev in previous.into_iter().flatten() {
        let Some(name) = prev
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| is_valid_user_channel_name(n))
        else {
            continue;
        };
        let old = format!("channel:{name}");
        let until = prev.get("until_ms").and_then(Value::as_i64).unwrap_or(0);
        let reused = read_node(sf, &old).await?.is_some_and(|n| !n.deleted);
        for e in read_edges(sf, &format!("edges?dst=node:{old}&kind={EDGE_SUBSCRIBES}")).await? {
            if !reused || e.created_at <= until {
                followers.insert(e.src);
            }
        }
    }
    Ok(followers)
}

async fn resolve_channel_human_post_targets(
    ch_scope: &str,
    sf: &StateFn,
) -> Result<Vec<String>, String> {
    let cfg = match read_node(sf, ch_scope).await?.filter(|n| !n.deleted) {
        Some(ch_node) => match parse_channel_routing(&ch_node) {
            Ok(cfg) => cfg,
            // Fail closed on malformed channel routing config instead of waking unintended leads.
            Err(_) => return Ok(Vec::new()),
        },
        None => ChannelRoutingConfig::default(),
    };
    if !cfg.wake_on_human_posts {
        return Ok(Vec::new());
    }

    let leads_edges =
        read_edges(sf, &format!("edges?dst=node:{ch_scope}&kind={EDGE_LEADS}")).await?;
    if !leads_edges.is_empty() || !cfg.responders.is_empty() {
        let mut targets = BTreeSet::new();
        for e in leads_edges {
            for t in resolve_actor_ref(&e.src, sf).await? {
                targets.insert(t);
            }
        }
        for resp in &cfg.responders {
            for t in resolve_actor_ref(resp, sf).await? {
                targets.insert(t);
            }
        }
        return Ok(targets.into_iter().collect());
    }

    resolve_primary_leads(sf).await
}

async fn resolve_primary_leads(sf: &StateFn) -> Result<Vec<String>, String> {
    let leads = expand_role(ROLE_LEAD, sf).await?;
    let primary_dst = format!("node:{PRIMARY_CHANNEL_SCOPE}");

    if leads.iter().any(|id| id == PRIMARY_LEAD_ID) {
        let bound =
            read_edges(sf, &format!("edges?src={PRIMARY_LEAD_ID}&kind={EDGE_LEADS}")).await?;
        let scoped_elsewhere = bound.iter().any(|e| e.dst != primary_dst);
        if !scoped_elsewhere {
            return Ok(vec![PRIMARY_LEAD_ID.to_string()]);
        }
    }

    let mut general_leads = BTreeSet::new();
    for e in read_edges(sf, &format!("edges?dst={primary_dst}&kind={EDGE_LEADS}")).await? {
        for t in resolve_actor_ref(&e.src, sf).await? {
            general_leads.insert(t);
        }
    }
    if !general_leads.is_empty() {
        return Ok(general_leads.into_iter().collect());
    }

    // Fall back to `role:lead` actors not pinned to a specific channel via `leads`.
    let mut unbound = Vec::new();
    for id in leads {
        if read_edges(sf, &format!("edges?src={id}&kind={EDGE_LEADS}")).await?.is_empty() {
            unbound.push(id);
        }
    }
    Ok(unbound)
}

async fn is_live_task_id(id: &str, sf: &StateFn) -> Result<bool, String> {
    Ok(read_node(sf, id).await?.is_some_and(|n| !n.deleted && has_tag(&n.tags, "task")))
}

async fn is_task_or_task_linked_node(node: &Node, sf: &StateFn) -> Result<bool, String> {
    if has_tag(&node.tags, "task") || body_str(&node.body, "task_id").is_some() {
        return Ok(true);
    }
    if let Some(nid) = body_str(&node.body, "node_id").and_then(normalize_scope) {
        if nid != node.id && is_live_task_id(&nid, sf).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns `true` when `node` is a reply inside a thread backed by a `task` node (direct task
/// thread, task-linked audit/root message, incoming task/audit edge, or edgeless `task.thread_id`).
async fn is_task_thread_reply(
    node: &Node,
    scopes: &[String],
    sf: &StateFn,
) -> Result<bool, String> {
    if has_tag(&node.tags, "task") {
        return Ok(false);
    }
    let parent_id = body_str(&node.body, "parent_id").and_then(normalize_scope);
    let thread_id = body_str(&node.body, "thread_id").and_then(normalize_scope);
    let ref_node_id = body_str(&node.body, "node_id").and_then(normalize_scope);
    let is_reply = parent_id.as_deref().is_some_and(|p| p != node.id)
        || thread_id.as_deref().is_some_and(|t| t != node.id)
        || (thread_id.is_none() && ref_node_id.as_deref().is_some_and(|n| n != node.id));
    if !is_reply {
        return Ok(false);
    }
    if body_str(&node.body, "task_id").is_some() {
        return Ok(true);
    }
    if let Some(ref nid) = ref_node_id {
        if nid != &node.id && is_live_task_id(nid, sf).await? {
            return Ok(true);
        }
    }

    let mut roots = BTreeSet::new();
    let mut extra = Vec::new();
    for aid in [thread_id, parent_id].into_iter().flatten() {
        if aid == node.id || !roots.insert(aid.clone()) {
            continue;
        }
        if let Some(anchor) = read_node(sf, &aid).await?.filter(|n| !n.deleted) {
            if is_isolated_branch(&anchor) {
                continue;
            }
            if is_task_or_task_linked_node(&anchor, sf).await? {
                return Ok(true);
            }
            for key in ["thread_id", "parent_id"] {
                if let Some(rid) = body_str(&anchor.body, key).and_then(normalize_scope) {
                    if rid != node.id && !roots.contains(&rid) {
                        extra.push(rid);
                    }
                }
            }
        }
    }
    for rid in extra {
        if !roots.insert(rid.clone()) {
            continue;
        }
        if let Some(root) = read_node(sf, &rid).await?.filter(|n| !n.deleted) {
            if is_task_or_task_linked_node(&root, sf).await? {
                return Ok(true);
            }
        }
    }
    if roots.is_empty() {
        return Ok(false);
    }

    // Check edges connecting the thread root to a task or a task-linked audit message (avoids
    // hitting the `StoreRead::Nodes` result cap when tasks are attached to existing threads).
    let mut checked = BTreeSet::from([node.id.clone()]);
    for root_id in &roots {
        for e in read_edges(sf, &format!("edges?src={root_id}")).await? {
            if let Some(dst_id) = e.dst.strip_prefix("node:") {
                if checked.insert(dst_id.to_string()) && is_live_task_id(dst_id, sf).await? {
                    return Ok(true);
                }
            }
        }
        for e in read_edges(sf, &format!("edges?dst=node:{root_id}")).await? {
            if matches!(e.kind.as_str(), EDGE_SUBSCRIBES | EDGE_LEADS)
                || e.src.starts_with("agent:")
                || e.src.starts_with("human:")
                || !checked.insert(e.src.clone())
            {
                continue;
            }
            if let Some(src_node) = read_node(sf, &e.src).await?.filter(|n| !n.deleted) {
                if is_task_or_task_linked_node(&src_node, sf).await? {
                    return Ok(true);
                }
            }
        }
    }

    // Fallback for edgeless task nodes that only record `body.thread_id`.
    let matches_root = |t: &Node| {
        !t.deleted
            && body_str(&t.body, "thread_id")
                .and_then(normalize_scope)
                .is_some_and(|tid| roots.contains(&tid))
    };
    let channels: Vec<&str> =
        scopes.iter().map(String::as_str).filter(|s| s.starts_with("channel:")).collect();
    for ch in &channels {
        let tasks =
            read_nodes(sf, &format!("nodes?tags=task,{ch}&limit={NODE_QUERY_MAX_LIMIT}")).await?;
        if tasks.iter().any(matches_root) {
            return Ok(true);
        }
    }
    let tasks = read_nodes(sf, &format!("nodes?tags=task&limit={NODE_QUERY_MAX_LIMIT}")).await?;
    Ok(tasks.iter().any(matches_root))
}

fn is_truthy_decision(val: &Value) -> bool {
    !val.is_null() && val.as_bool() != Some(false)
}

fn has_needs_decision(body: &Value) -> bool {
    body.get("needs_decision").is_some_and(is_truthy_decision)
}

fn is_urgent_signal(tags: &[String], body: &Value) -> bool {
    has_tag(tags, "priority:0")
        || body.get("priority").and_then(Value::as_u64) == Some(0)
        || body.get("urgent").and_then(Value::as_bool) == Some(true)
        || body.get("escalation").and_then(Value::as_bool) == Some(true)
        || has_needs_decision(body)
}

use crate::mention_mask::{
    is_blocked_mention_lead, is_inside_url_span, strip_markdown_code, MAX_PROSE_MENTION_LEN,
};

fn extract_mention_sources(text: &str, body: &Value) -> MentionSources {
    let mut src = MentionSources::default();
    for key in ["agents_to_notify", "notify"] {
        if let Some(arr) = body.get(key).and_then(Value::as_array) {
            for raw in arr.iter().filter_map(Value::as_str) {
                let tok = raw.trim().trim_start_matches('@');
                if let Some(r) = strip_prefix_ci(tok, "role:").map(str::trim) {
                    if !r.is_empty() {
                        src.explicit_roles.insert(r.to_ascii_lowercase());
                    }
                } else if !tok.is_empty() {
                    src.explicit_direct.insert(tok.to_string());
                }
            }
        }
    }

    if !text.contains('@') {
        return src;
    }
    let prose = strip_markdown_code(text);
    let bytes = prose.as_bytes();
    let mut url_cache: (usize, usize, Option<usize>) = (0, 0, None);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' && (i == 0 || !is_blocked_mention_lead(bytes[i - 1])) {
            let start = i + 1;
            if start < bytes.len() && bytes[start].is_ascii_alphanumeric() {
                let mut end = start + 1;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || matches!(bytes[end], b'_' | b'-' | b':' | b'.'))
                {
                    end += 1;
                }
                if bytes.get(end) != Some(&b'@') && !is_inside_url_span(bytes, i, &mut url_cache) {
                    let raw_tok = &prose[start..end];
                    if let Some(raw_role) = strip_prefix_ci(raw_tok, "role:") {
                        let role = raw_role.trim_end_matches(['.', ':', '-']);
                        if !role.is_empty()
                            && !role.contains(':')
                            && role.as_bytes()[0].is_ascii_alphanumeric()
                            && 5 + role.len() <= MAX_PROSE_MENTION_LEN
                        {
                            src.prose_roles.insert(role.to_ascii_lowercase());
                        }
                    } else {
                        let tok = raw_tok.trim_end_matches(['.', ':', '-']);
                        if !tok.is_empty() && tok.len() <= MAX_PROSE_MENTION_LEN {
                            src.prose_direct.insert(tok.to_string());
                        }
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    src
}

/// Extracts `(direct_actor_refs, role_names)` from free text (ignoring `@mention` and `@role:*`
/// tokens inside CommonMark code spans/fences/indented blocks, URLs/emails, HTML
/// `<code>`/`<pre>`/`<script>`, and `<html-inline>`/`<html-widget>`) and explicit structured
/// `notify` / `agents_to_notify` arrays.
pub fn extract_mentions_and_roles(
    text: &str,
    body: &Value,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut src = extract_mention_sources(text, body);
    src.explicit_direct.extend(src.prose_direct);
    src.explicit_roles.extend(src.prose_roles);
    (src.explicit_direct, src.explicit_roles)
}

async fn resolve_actor_ref(raw: &str, sf: &StateFn) -> Result<Vec<String>, String> {
    resolve_actor_ref_for_scope(raw, &RoleScope::default(), sf).await
}

async fn resolve_actor_ref_for_scope(
    raw: &str,
    scope: &RoleScope,
    sf: &StateFn,
) -> Result<Vec<String>, String> {
    let t = raw.trim().trim_start_matches('@');
    if t.is_empty() || t == STORE_PRINCIPAL {
        return Ok(Vec::new());
    }
    if !t.contains(':') {
        // Bare `@alice` resolves symmetrically to any live `human:alice` and/or `agent:alice`.
        let mut out = Vec::new();
        for prefix in ["human:", "agent:"] {
            let cid = format!("{prefix}{t}");
            if read_node(sf, &cid).await?.as_ref().is_some_and(is_actor_wakeable) {
                out.push(cid);
            }
        }
        return Ok(out);
    }
    if let Ok(h) = Handle::parse(t) {
        match h {
            Handle::Agent(id) => {
                let cid = format!("agent:{id}");
                if read_node(sf, &cid).await?.as_ref().is_some_and(is_actor_wakeable) {
                    return Ok(vec![cid]);
                }
                return Ok(Vec::new());
            }
            Handle::Human(id) => {
                let cid = format!("human:{id}");
                if read_node(sf, &cid).await?.as_ref().is_some_and(is_actor_wakeable) {
                    return Ok(vec![cid]);
                }
                return Ok(Vec::new());
            }
            Handle::Role(role) => {
                return expand_role_scoped(&role, scope, sf).await;
            }
            Handle::Node(id) => {
                // Bare `@alice` resolves symmetrically to any live `human:alice` / `agent:alice`.
                let mut out = Vec::new();
                for prefix in ["human:", "agent:"] {
                    let cid = format!("{prefix}{id}");
                    if read_node(sf, &cid).await?.as_ref().is_some_and(is_actor_wakeable) {
                        out.push(cid);
                    }
                }
                return Ok(out);
            }
        }
    }
    Ok(Vec::new())
}

async fn drop_non_owning_scoped_pm_subscriptions(
    cands: Vec<WakeCandidate>,
    sf: &StateFn,
) -> Result<Vec<WakeCandidate>, String> {
    let mut cache = ShepherdTargetCache::default();
    let mut out = Vec::with_capacity(cands.len());
    for c in cands {
        if c.origin == CandidateOrigin::Subscription && cache.is_scoped_pm(&c.target, sf).await? {
            continue;
        }
        out.push(c);
    }
    Ok(out)
}

/// Applies Option B per-task `pm-task-<id>` (or legacy `pm-<id>`) wake isolation to candidates:
/// - Human authors: explicit `@lead` / `role:lead` mentions and `to`/`notify` keep waking `lead`;
///   indirect `ChannelLead` routes to `pm-<id>` and `lead` `Subscription` wakes are suppressed.
/// - The owning `pm-<id>` itself: explicit `lead` targets (cross-task escalations) pass through;
///   `lead` `Subscription` wakes on routine in-thread replies are suppressed.
/// - All other authors (workers, reviewers, `store`, supervisor escalations): `lead` targets
///   redirect to `pm-<id>` (upgrading preview-gated `@role:lead` handoffs to direct wakes), while
///   dropping self-authored `lead` `Subscription` candidates.
/// - Single-default-PM & peel-off policy ([`ShepherdRouteCtx::decide`]): spun-off `role:pm`
///   shepherds also pass explicit `lead` targets straight through and never receive passive
///   `Subscription`/`ChannelLead` wakes; the default PM's passive `Subscription` wake is dropped
///   when a sibling PM posts or when another PM or `lead` is explicitly addressed.
async fn apply_goal_shepherd_routing(
    cands: Vec<WakeCandidate>,
    ctx: ShepherdRouteCtx<'_>,
    sf: &StateFn,
) -> Result<Vec<WakeCandidate>, String> {
    let mut cache = ShepherdTargetCache::default();
    let mut suppress_default_pm_sub = ctx.targets_other_owner
        || (ctx.from_pm && !is_same_actor(&ctx.shepherd.pm_id, ctx.actor));
    if !suppress_default_pm_sub {
        for c in &cands {
            let explicit = matches!(
                c.origin,
                CandidateOrigin::Direct
                    | CandidateOrigin::ExplicitNotify
                    | CandidateOrigin::RoleBroadcast
            );
            if explicit && ctx.is_other_owner_target(&c.target, &mut cache, sf).await? {
                suppress_default_pm_sub = true;
                break;
            }
        }
    }
    let mut out = Vec::with_capacity(cands.len());
    for mut c in cands {
        let view = ShepherdCandidateView {
            target: &c.target,
            is_subscription: c.origin == CandidateOrigin::Subscription,
            is_channel_lead: c.origin == CandidateOrigin::ChannelLead,
            is_self_target: is_same_actor(&c.target, &c.actor),
            is_mention: c.reason == "mention",
        };
        match ctx.decide(view, suppress_default_pm_sub, &mut cache, sf).await? {
            ShepherdWakeAction::Keep => out.push(c),
            ShepherdWakeAction::Drop => {}
            ShepherdWakeAction::Redirect { promote_wake } => {
                c.target = ctx.shepherd.pm_id.clone();
                if promote_wake {
                    c.delivery = WakeDelivery::Wake;
                    if c.origin == CandidateOrigin::RoleBroadcast {
                        c.origin = CandidateOrigin::Direct;
                    }
                }
                out.push(c);
            }
        }
    }
    Ok(out)
}

async fn expand_role_for_scope(
    role: &str,
    shepherd: Option<&TaskShepherd>,
    redirect_lead: bool,
    scope: &RoleScope,
    sf: &StateFn,
) -> Result<Vec<String>, String> {
    let r = role.trim().to_ascii_lowercase();
    if let Some(s) = shepherd {
        if r == ROLE_PM || (redirect_lead && r == ROLE_LEAD) {
            return Ok(vec![s.pm_id.clone()]);
        }
    }
    expand_role_scoped(&r, scope, sf).await
}

async fn expand_role(role: &str, sf: &StateFn) -> Result<Vec<String>, String> {
    expand_role_scoped(role, &RoleScope::default(), sf).await
}

async fn expand_role_scoped(
    role: &str,
    scope: &RoleScope,
    sf: &StateFn,
) -> Result<Vec<String>, String> {
    let r = role.trim().to_ascii_lowercase();
    if !is_valid_tag_segment(&r) {
        return Ok(Vec::new());
    }
    let nodes: Vec<Node> =
        read_nodes(sf, &format!("nodes?tags=actor,role:{r}&limit={NODE_QUERY_MAX_LIMIT}"))
            .await?
            .into_iter()
            .filter(is_actor_wakeable)
            .collect();
    filter_role_candidates(&r, nodes, scope, sf).await
}

async fn collect_reviewers(task_id: &str, sf: &StateFn) -> Result<Vec<String>, String> {
    let scope = RoleScope::for_id(task_id);
    let mut out = BTreeSet::new();
    for e in read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_REVIEW_BY}")).await? {
        for t in resolve_actor_ref_for_scope(&e.src, &scope, sf).await? {
            out.insert(t);
        }
    }
    for e in read_edges(sf, &format!("edges?src={task_id}&kind={EDGE_REVIEW_BY}")).await? {
        for t in resolve_actor_ref_for_scope(&e.dst.to_string(), &scope, sf).await? {
            out.insert(t);
        }
    }
    Ok(out.into_iter().collect())
}

fn roles_from_actor_node(node: &Node) -> Vec<String> {
    let mut roles = Vec::new();
    let mut push_role = |raw: &str| {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !roles.iter().any(|r: &String| r.eq_ignore_ascii_case(trimmed)) {
            roles.push(trimmed.to_string());
        }
    };
    for t in &node.tags {
        if let Some(rest) = t.get(..5).filter(|p| p.eq_ignore_ascii_case("role:")).map(|_| &t[5..])
        {
            push_role(rest);
        }
    }
    if let Some(extra) = node.body.get("handles").and_then(Value::as_array) {
        for h in extra.iter().filter_map(Value::as_str) {
            if let Some(rest) =
                h.get(..5).filter(|p| p.eq_ignore_ascii_case("role:")).map(|_| &h[5..])
            {
                push_role(rest);
            }
        }
    }
    if let Some(spec_role) = node.body.pointer("/spec/role").and_then(Value::as_str) {
        push_role(spec_role);
    }
    roles
}

async fn resolve_sender_allowed_peers(
    sender: &str,
    sf: &StateFn,
    cache: &mut BTreeMap<String, Option<Vec<String>>>,
) -> Result<Option<Vec<String>>, String> {
    if let Some(cached) = cache.get(sender) {
        return Ok(cached.clone());
    }
    let key = if sender.starts_with("agent:") {
        sender.to_string()
    } else {
        format!("agent:{}", crate::strip_agent_prefix(sender))
    };
    let resolved = match read_node(sf, &key).await? {
        Some(node) => match node.body.pointer("/spec/allowed_peers").filter(|v| !v.is_null()) {
            Some(ap_val) => {
                match serde_json::from_value::<Vec<String>>(ap_val.clone()).and_then(|raw| {
                    crate::spawn::normalize_allowed_peers_list(&raw, "actor.spec.allowed_peers")
                        .map_err(|e| serde_json::Error::io(std::io::Error::other(e)))
                }) {
                    Ok(list) => Some(list),
                    Err(_) => Some(Vec::new()),
                }
            }
            None => None,
        },
        None => None,
    };
    cache.insert(sender.to_string(), resolved.clone());
    Ok(resolved)
}
