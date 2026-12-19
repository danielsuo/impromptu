//! `WakeRouter` (Store scope): symmetric `Handle::Human` & `Handle::Agent` wake routing across
//! `@<actor>`, `@role:<r>` (with escalation gating for routine task-thread `@role:lead` replies),
//! unmentioned `human:*` channel-lead routing (`leads` edges / channel responders), `assigned_to`,
//! `review_by`, `subscribes`, `task.unblocked`, `task.approved`, and `review.changes_requested`,
//! honoring self-suppression, [`WakeMode`] (`mentions_only` vs `hybrid`), and sticky opt-outs.

use crate::actors::{canonical_actor_id, TAG_ACTOR, TAG_AGENT, TAG_HUMAN, TAG_OFFLINE};
use crate::conversation::BRANCH_TAG;
use crate::edges::is_non_post_node;
use crate::review_gate::{
    EDGE_ASSIGNED_TO, EDGE_REVIEW_BY, EDGE_WORKING_ON, EVENT_REVIEW_CHANGES_REQUESTED,
    EVENT_TASK_APPROVED,
};
use crate::store_util::{
    has_tag, parse_after_event, read_edges, read_node, read_nodes, read_state_typed,
    sanitize_state_segment, status_of,
};
use crate::task_dag::EVENT_TASK_UNBLOCKED;
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_store::{
    is_human_principal, CommitOp, Handle, Node, StoreAfterCommit, StoreEvent,
    DEFAULT_HUMAN_PRINCIPAL, EVENT_STORE_COMMIT_AFTER, STORE_PRINCIPAL,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const WAKE_ROUTER_NAME: &str = "wake_router";
pub const EVENT_WAKE_DISPATCH: &str = "wake.dispatch";
pub const EVENT_WAKE_PREVIEW: &str = "wake.preview";
pub const EDGE_SUBSCRIBES: &str = "subscribes";
pub const EDGE_LEADS: &str = "leads";
pub const PREVIEW_TARGET_PREFIX: &str = "preview:";

const ROLE_LEAD: &str = "lead";
const PRIMARY_LEAD_ID: &str = "agent:lead";
const PRIMARY_CHANNEL_SCOPE: &str = "channel:main";
const NODE_QUERY_MAX_LIMIT: usize = 500;
const NON_HUMAN_POST_TAGS: &[&str] = &["channel", "task", "goal", "idea", "review", BRANCH_TAG];

const ESCALATION_MARKERS: &[&str] =
    &["[blocker]", "[escalation]", "[security]", "[needs-signoff]", "[scope-change]", "[time-box]"];

const LEAD_ESCALATION_PREFIX_MARKERS: &[&str] = &["[needs-decision]", "[blocked-on:"];

const LEAD_ESCALATION_PHRASES: &[&str] = &["blocker", "ruling", "sign-off", "scope change"];

fn default_true() -> bool {
    true
}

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

    const fn from_mentions_only(mentions_only: bool) -> Self {
        if mentions_only {
            Self::MentionsOnly
        } else {
            Self::Hybrid
        }
    }
}

/// Delivery disposition produced by [`WakeRouter`] for a routed candidate.
///
/// Ordered so [`WakeDelivery::Wake`] outranks [`WakeDelivery::Preview`] when collapsing multiple
/// surviving candidates targeting the same actor.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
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
enum CandidateOrigin {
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
struct WakeCandidate {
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
}

struct CandidateCtx<'a> {
    scopes: &'a [String],
    node_id: &'a str,
    actor: &'a str,
    source_seq: u64,
    summary: &'a str,
    urgent: bool,
}

impl CandidateCtx<'_> {
    fn build(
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
    prose: String,
}

#[derive(Debug, Default)]
struct OptOutSet {
    /// Set when `/meta/opt_out` or `/meta/unsubscribed` is malformed so indirect wakes fail closed.
    all: bool,
    scopes: BTreeSet<String>,
}

impl OptOutSet {
    fn matches_any(&self, scopes: &[String]) -> bool {
        self.all || (!self.scopes.is_empty() && scopes.iter().any(|s| self.scopes.contains(s)))
    }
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
}

impl Default for WakeRouter {
    fn default() -> Self {
        Self {
            enabled: true,
            default_agent_mentions_only: true,
            default_human_mentions_only: false,
        }
    }
}

impl WakeRouter {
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
        ctx.func(impromptu_host::annotate_contract(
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
                        let cands = match inp.event.kind.as_str() {
                            EVENT_STORE_COMMIT_AFTER => {
                                cfg.collect_from_commit(&inp.event.payload, &sf).await?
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
                        cfg.finalize_candidates(cands, &sf).await
                    }
                },
            ),
            "Route mentions, role broadcasts, assignments, reviews, subscriptions, and DAG unblocks to wake.dispatch for humans and agents.",
            &[EVENT_WAKE_DISPATCH],
            &["node:*", "nodes?*", "edges?*", "swarm.wake.cursor.*"],
            &["swarm.wake.cursor.*"],
            &["store"],
        ));
        Ok(())
    }
}

impl WakeRouter {
    async fn collect_from_commit(
        &self,
        payload: &Value,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        let Some(ev) = parse_after_event(payload) else {
            return Ok(Vec::new());
        };
        match ev.kind.as_str() {
            "node.put" => self.collect_node_put(&ev, sf).await,
            "node.tags_added" => self.collect_tags_added(&ev, sf).await,
            "edge.put" => self.collect_edge_put(&ev, sf).await,
            _ => self.collect_custom_event(&ev, sf).await,
        }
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
            || (ev.actor == DEFAULT_HUMAN_PRINCIPAL
                && node.version > 1
                && node.body.get("_consolidated_at_version").and_then(Value::as_u64)
                    == Some(node.version))
        {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let scopes = resolve_node_scopes(&node, sf).await?;
        let text = extract_text(&node.body);
        let mentions = extract_mention_sources(&text, &node.body);
        let urgent = is_urgent_prose(&node.tags, &node.body, &mentions.prose);
        let summary = summarize_text(&text, &node.id);
        let is_human_author = is_human_principal(&ev.actor);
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
        for raw in &mentions.explicit_direct {
            for target in resolve_actor_ref(raw, sf).await? {
                has_resolved_target |= !is_same_actor(&target, &ev.actor);
                out.push(ctx.wake(target, "notify", CandidateOrigin::ExplicitNotify));
            }
        }
        for raw in &mentions.prose_direct {
            if mentions.explicit_direct.contains(raw) {
                continue;
            }
            for target in resolve_actor_ref(raw, sf).await? {
                has_resolved_target |= !is_same_actor(&target, &ev.actor);
                out.push(ctx.wake(target, "mention", CandidateOrigin::Direct));
            }
        }
        for role in &mentions.explicit_roles {
            for target in expand_role(role, sf).await? {
                has_resolved_target |= !is_same_actor(&target, &ev.actor);
                out.push(ctx.wake(target, format!("role:{role}"), CandidateOrigin::ExplicitNotify));
            }
        }
        for role in &mentions.prose_roles {
            if mentions.explicit_roles.contains(role) {
                continue;
            }
            let (delivery, escalated) = if role == ROLE_LEAD {
                let escalated = urgent || has_lead_escalation(&node.body, &mentions.prose);
                let preview_only = !is_human_author
                    && !escalated
                    && is_task_thread_reply(&node, &scopes, sf).await?;
                let delivery = if preview_only {
                    WakeDelivery::Preview
                } else {
                    WakeDelivery::Wake
                };
                (delivery, escalated)
            } else {
                (WakeDelivery::Wake, false)
            };
            for target in expand_role(role, sf).await? {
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
                    if resolve_actor_ref(raw, sf)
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
        if is_human_author && !has_resolved_target && is_human_post_node(&node, &text) {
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
            for e in read_edges(sf, &format!("edges?dst={scope_dst}&kind={EDGE_SUBSCRIBES}")).await? {
                subscribers.insert(e.src);
            }
        }
        for sub in subscribers {
            for target in resolve_actor_ref(&sub, sf).await? {
                out.push(ctx.wake(target, "subscription", CandidateOrigin::Subscription));
            }
        }

        Ok(out)
    }

    async fn collect_tags_added(
        &self,
        ev: &StoreEvent,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        let added: Vec<&str> = ev
            .payload
            .get("tags")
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
            urgent: is_urgent_prose(&node.tags, &node.body, ""),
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
        let urgent = node.as_ref().is_some_and(|n| is_urgent_prose(&n.tags, &n.body, ""));
        let summary = format!("{reason}: {task_id}");
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id: task_id,
            actor: &ev.actor,
            source_seq: ev.seq,
            summary: &summary,
            urgent,
        };
        let mut out = Vec::new();
        for target in resolve_actor_ref(actor_raw, sf).await? {
            out.push(ctx.wake(target, reason, CandidateOrigin::Direct));
        }
        Ok(out)
    }

    async fn collect_custom_event(
        &self,
        ev: &StoreEvent,
        sf: &StateFn,
    ) -> Result<Vec<WakeCandidate>, String> {
        let k = ev.kind.as_str();
        if k.starts_with("node.")
            || k.starts_with("edge.")
            || k.starts_with("table.")
            || k.starts_with("trace.")
            || k.starts_with("wake.")
            || matches!(
                k,
                EVENT_TASK_UNBLOCKED
                    | EVENT_TASK_APPROVED
                    | EVENT_REVIEW_CHANGES_REQUESTED
                    | "shutdown"
            )
            || ev.target.starts_with("supervisor:")
        {
            return Ok(Vec::new());
        }
        let text = extract_text(&ev.payload);
        let prose = strip_markdown_code(&text);
        let urgent = is_urgent_prose(&[], &ev.payload, &prose);
        let summary = summarize_text(&text, &ev.kind);
        let scopes = vec![ev.target.clone()];
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id: &ev.target,
            actor: &ev.actor,
            source_seq: ev.seq,
            summary: &summary,
            urgent,
        };
        let mut out = Vec::new();
        if let Some(role) = ev.target.strip_prefix("role:") {
            for target in expand_role(role, sf).await? {
                out.push(ctx.wake(target, format!("role:{role}"), CandidateOrigin::RoleBroadcast));
            }
        } else if ev.target.starts_with("agent:") || ev.target.starts_with("human:") {
            for target in resolve_actor_ref(&ev.target, sf).await? {
                out.push(ctx.wake(target, format!("event:{k}"), CandidateOrigin::Direct));
            }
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
        let task_id = payload
            .get("task_id")
            .or_else(|| payload.get("node_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if task_id.is_empty() {
            return Ok(Vec::new());
        }
        let source_seq = payload.get("source_seq").and_then(Value::as_u64).unwrap_or(0);
        let actor =
            payload.get("reviewer").and_then(Value::as_str).unwrap_or(STORE_PRINCIPAL).to_string();
        let node = read_node(sf, task_id).await?;
        let scopes = node.as_ref().map(node_scopes).unwrap_or_else(|| vec![task_id.to_string()]);
        let urgent = node.as_ref().is_some_and(|n| is_urgent_prose(&n.tags, &n.body, ""));

        let mut raw_targets = BTreeSet::new();
        if let Some(owner) = payload
            .get("owner")
            .and_then(Value::as_str)
            .or_else(|| node.as_ref().map(|n| n.owner.as_str()))
            .map(str::trim)
            .filter(|o| !o.is_empty() && *o != STORE_PRINCIPAL)
        {
            raw_targets.insert(owner.to_string());
        }
        for e in read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_ASSIGNED_TO}")).await? {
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

        let summary = format!("{reason}: {task_id}");
        let ctx = CandidateCtx {
            scopes: &scopes,
            node_id: task_id,
            actor: &actor,
            source_seq,
            summary: &summary,
            urgent,
        };
        let mut out = Vec::new();
        for raw in raw_targets {
            for target in resolve_actor_ref(&raw, sf).await? {
                out.push(ctx.wake(target, reason, CandidateOrigin::Direct));
            }
        }
        Ok(out)
    }

    async fn finalize_candidates(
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
        for (target, target_cands) in grouped {
            let Some(actor_node) = read_node(sf, &target).await? else {
                continue;
            };
            if !is_actor_wakeable(&actor_node) {
                continue;
            }
            let is_human = has_tag(&actor_node.tags, TAG_HUMAN) || target.starts_with("human:");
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
            for c in target_cands {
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
                        if (c.delivery, c.origin) > (prev.delivery, prev.origin) {
                            *prev = c;
                        }
                        prev.urgent = merged_urgent;
                    }
                }
            }
            let Some(cand) = winner else {
                continue;
            };

            // Deduplicate via per-actor `swarm.wake.cursor.<target>`.
            let ckey = Self::cursor_key(&target);
            let mut cur: WakeCursorState = read_state_typed(sf, &ckey).await?.unwrap_or_default();
            let dedup_id = match cand.delivery {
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
            let handle_kind = if is_human { TAG_HUMAN } else { TAG_AGENT };
            let payload = json!({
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
    !node.deleted && has_tag(&node.tags, TAG_ACTOR) && !has_tag(&node.tags, TAG_OFFLINE)
}

fn is_same_actor(canonical_target: &str, raw_actor: &str) -> bool {
    let a = raw_actor.trim();
    if a.is_empty() || a == STORE_PRINCIPAL {
        return false;
    }
    if a == canonical_target {
        return true;
    }
    if !a.contains(':') {
        return canonical_actor_id(a).ok().as_deref() == Some(canonical_target);
    }
    false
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

fn actor_opt_outs(node: &Node) -> OptOutSet {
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
        }
    }
    out
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix))
    .then(|| &s[prefix.len()..])
}

fn is_safe_query_value(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_control() || matches!(c, '&' | '=' | '?' | '%' | ','))
}

fn is_valid_tag_segment(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '/' | '-'))
}

fn normalize_channel_scope(raw: &str) -> Option<String> {
    let s = raw.trim();
    let s = s.strip_prefix("node:").unwrap_or(s).trim();
    let s = strip_prefix_ci(s, "channel:").unwrap_or(s).trim();
    let ch = s.trim_start_matches('#').trim().to_ascii_lowercase();
    is_valid_tag_segment(&ch).then(|| PRIMARY_CHANNEL_SCOPE.to_string())
}

fn normalize_scope(raw: &str) -> Option<String> {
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

fn scope_edge_dst(scope: &str) -> String {
    if Handle::parse(scope).is_ok() {
        scope.to_string()
    } else {
        format!("node:{scope}")
    }
}

fn body_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn push_unique(out: &mut Vec<String>, item: String) {
    if !out.contains(&item) {
        out.push(item);
    }
}

fn node_scopes(node: &Node) -> Vec<String> {
    let mut out = vec![node.id.clone()];
    let mut has_thread_ref = false;
    for key in ["thread_id", "parent_id"] {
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
    let mut out = node_scopes(node);
    let mut has_channel = out.iter().any(|s| s.starts_with("channel:"));
    let mut in_isolated_branch = is_isolated_branch(node);
    let mut extra_roots = Vec::new();
    let mut visited = BTreeSet::from([node.id.clone()]);

    let has_thread_ref =
        body_str(&node.body, "thread_id").is_some() || body_str(&node.body, "parent_id").is_some();
    let anchor_keys: &[&str] =
        if has_thread_ref { &["thread_id", "parent_id"] } else { &["node_id"] };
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
    Ok(out)
}

fn is_isolated_branch(node: &Node) -> bool {
    has_tag(&node.tags, BRANCH_TAG) && node.body["isolated"].as_bool().unwrap_or(true)
}

fn is_human_post_node(node: &Node, text: &str) -> bool {
    if is_non_post_node(node)
        || node.id.starts_with("channel:")
        || NON_HUMAN_POST_TAGS.iter().any(|t| has_tag(&node.tags, t))
    {
        return false;
    }
    let trimmed = text.trim_start();
    !trimmed.starts_with("[task] ") && !trimmed.starts_with("[goal] ")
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
        let bound = read_edges(sf, &format!("edges?src={PRIMARY_LEAD_ID}&kind={EDGE_LEADS}")).await?;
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

fn extract_text(body: &Value) -> String {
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

fn summarize_text(text: &str, fallback: &str) -> String {
    let t = text.trim();
    if t.is_empty() {
        return fallback.to_string();
    }
    t.chars().take(160).collect()
}

fn is_truthy_decision(val: &Value) -> bool {
    !val.is_null() && val.as_bool() != Some(false)
}

fn has_needs_decision(body: &Value) -> bool {
    body.get("needs_decision").is_some_and(is_truthy_decision)
}

fn has_escalation_marker(lower_prose: &str) -> bool {
    ESCALATION_MARKERS.iter().any(|m| lower_prose.contains(m))
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_word_phrase(lower_prose: &str, phrase: &str) -> bool {
    let bytes = lower_prose.as_bytes();
    lower_prose.match_indices(phrase).any(|(idx, _)| {
        let left_ok = idx == 0 || !is_word_byte(bytes[idx - 1]);
        let end = idx + phrase.len();
        let right_ok = end == bytes.len()
            || !is_word_byte(bytes[end])
            || (bytes[end] == b's' && (end + 1 == bytes.len() || !is_word_byte(bytes[end + 1])));
        left_ok && right_ok
    })
}

fn has_lead_escalation(body: &Value, prose: &str) -> bool {
    if has_needs_decision(body) {
        return true;
    }
    if prose.trim().is_empty() {
        return false;
    }
    let normalized = prose.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    has_escalation_marker(&normalized)
        || LEAD_ESCALATION_PREFIX_MARKERS.iter().any(|m| normalized.contains(m))
        || LEAD_ESCALATION_PHRASES.iter().any(|p| contains_word_phrase(&normalized, p))
}

fn is_urgent_prose(tags: &[String], body: &Value, prose: &str) -> bool {
    if has_tag(tags, "priority:0") || has_tag(tags, "p0") || has_tag(tags, "urgent") {
        return true;
    }
    if body.get("priority").and_then(Value::as_u64) == Some(0)
        || body.get("urgent").and_then(Value::as_bool) == Some(true)
        || has_needs_decision(body)
    {
        return true;
    }
    !prose.is_empty() && has_escalation_marker(&prose.to_ascii_lowercase())
}

fn is_inline_code_tag(html: &str) -> Option<bool> {
    let s = html.trim().strip_prefix('<')?.strip_suffix('>')?.trim();
    if let Some(rest) = s.strip_prefix('/') {
        return matches!(rest.trim().to_ascii_lowercase().as_str(), "code" | "pre")
            .then_some(false);
    }
    let name = s.split(|c: char| c.is_ascii_whitespace() || c == '/').next().unwrap_or("");
    (!s.ends_with('/') && matches!(name.to_ascii_lowercase().as_str(), "code" | "pre"))
        .then_some(true)
}

/// Strips CommonMark inline code spans, fenced/indented code blocks (including indented, tilde,
/// blockquoted, list-nested, and unclosed fences), autolinks, and HTML `<code>`/`<pre>` blocks via
/// `pulldown-cmark` before scanning for `@mention` and `@role:*` tokens.
fn strip_markdown_code(text: &str) -> String {
    use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};
    let mut out = String::with_capacity(text.len());
    let (mut code_depth, mut autolink_depth, mut html_code_depth) = (0usize, 0usize, 0usize);
    for ev in Parser::new(text) {
        match ev {
            Event::Start(Tag::CodeBlock(_)) => code_depth += 1,
            Event::End(TagEnd::CodeBlock) => {
                code_depth = code_depth.saturating_sub(1);
                out.push('\n');
            }
            Event::Start(Tag::Link { link_type: LinkType::Autolink | LinkType::Email, .. }) => {
                autolink_depth += 1;
            }
            Event::End(TagEnd::Link) if autolink_depth > 0 => {
                autolink_depth -= 1;
                out.push(' ');
            }
            Event::InlineHtml(h) => {
                match is_inline_code_tag(&h) {
                    Some(true) => html_code_depth += 1,
                    Some(false) => html_code_depth = html_code_depth.saturating_sub(1),
                    None => {}
                }
                out.push(' ');
            }
            Event::Code(_) | Event::Html(_) => out.push(' '),
            Event::Text(t) if code_depth == 0 && autolink_depth == 0 && html_code_depth == 0 => {
                out.push_str(&t);
            }
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item) => {
                html_code_depth = 0;
                out.push('\n');
            }
            Event::SoftBreak | Event::HardBreak | Event::End(_) => out.push('\n'),
            _ => {}
        }
    }
    out
}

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

    let prose = strip_markdown_code(text);
    let bytes = prose.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let boundary_ok = i == 0 || !is_word_byte(bytes[i - 1]);
            if boundary_ok {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || matches!(bytes[end], b'_' | b'-' | b':' | b'.'))
                {
                    end += 1;
                }
                let tok = prose[start..end].trim_end_matches(['.', ':', '-']);
                if let Some(role) = strip_prefix_ci(tok, "role:") {
                    if !role.is_empty() {
                        src.prose_roles.insert(role.to_ascii_lowercase());
                    }
                } else if !tok.is_empty() {
                    src.prose_direct.insert(tok.to_string());
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    src.prose = prose;
    src
}

/// Extracts `(direct_actor_refs, role_names)` from free text (ignoring `@mention` and `@role:*`
/// tokens inside CommonMark inline code spans, fenced code blocks, and indented code blocks) and
/// explicit structured `notify` / `agents_to_notify` arrays.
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
                return expand_role(&role, sf).await;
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

async fn expand_role(role: &str, sf: &StateFn) -> Result<Vec<String>, String> {
    let r = role.trim().to_ascii_lowercase();
    if !is_valid_tag_segment(&r) {
        return Ok(Vec::new());
    }
    let nodes =
        read_nodes(sf, &format!("nodes?tags=actor,role:{r}&limit={NODE_QUERY_MAX_LIMIT}")).await?;
    Ok(nodes.into_iter().filter(is_actor_wakeable).map(|n| n.id).collect())
}

async fn collect_reviewers(task_id: &str, sf: &StateFn) -> Result<Vec<String>, String> {
    let mut out = BTreeSet::new();
    for e in read_edges(sf, &format!("edges?dst=node:{task_id}&kind={EDGE_REVIEW_BY}")).await? {
        for t in resolve_actor_ref(&e.src, sf).await? {
            out.insert(t);
        }
    }
    for e in read_edges(sf, &format!("edges?src={task_id}&kind={EDGE_REVIEW_BY}")).await? {
        for t in resolve_actor_ref(&e.dst.to_string(), sf).await? {
            out.insert(t);
        }
    }
    Ok(out.into_iter().collect())
}
