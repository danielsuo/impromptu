//! `ChannelPolicy` (Store scope): vetoes creating or re-tagging/moving `task` nodes onto
//! `channel-kind:human` channels and enforces channel-scoped `leads` ownership in
//! `store.commit.before`.

use crate::actors::{canonical_actor_id, TAG_ACTOR};
use crate::edges::{EDGE_KIND_ASSIGNED_TO, EDGE_KIND_REVIEW_BY, TAG_PREFIX_WL_MODEL, TAG_TASK};
use crate::store_util::{
    has_tag, parse_before_commit, project_batch_nodes, read_edges, read_node, ProjectedNode,
};
use crate::wake_router::EDGE_LEADS;
use impromptu_core::{Context, Func, Input, Output, Plugin, StateFn};
use impromptu_store::backend::{
    canonical_caller_principal, is_actor_principal, is_human_principal, is_store_principal,
};
use impromptu_store::{CommitOp, Handle, Node, EVENT_STORE_COMMIT_BEFORE, STORE_PRINCIPAL};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const CHANNEL_POLICY_NAME: &str = "channel_policy";
pub const TAG_CHANNEL: &str = "channel";
pub const TAG_CHANNEL_PREFIX: &str = "channel:";
pub const TAG_CHANNEL_KIND_PREFIX: &str = "channel-kind:";
pub const TAG_CHANNEL_KIND_HUMAN: &str = "channel-kind:human";
pub const TAG_CHANNEL_KIND_AGENT: &str = "channel-kind:agent";
pub const DEFAULT_PRIMARY_LEAD: &str = "agent:lead";
pub const DEFAULT_PRIMARY_CHANNEL: &str = "channel:main";

const TAG_ROLE_PREFIX: &str = "role:";
const TAG_ROLE_LEAD: &str = "role:lead";
const TAG_ROLE_OWNER: &str = "role:owner";
const TAG_ROLE_ADMIN: &str = "role:admin";
const UNSCOPED_CHANNEL: &str = "unscoped";
const MAX_CHANNEL_NAME_LEN: usize = 64;

fn default_true() -> bool {
    true
}

fn default_primary_lead() -> String {
    DEFAULT_PRIMARY_LEAD.to_string()
}

fn default_primary_channel() -> String {
    DEFAULT_PRIMARY_CHANNEL.to_string()
}

/// Classification of a `channel:<name>` node (`channel-kind:agent` vs `channel-kind:human`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    /// Work/feature channel that permits `task` nodes (default when unannotated).
    #[default]
    Agent,
    /// Human intake/discussion channel where `task` nodes are forbidden.
    Human,
}

impl ChannelKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Human => "human",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agent" => Some(Self::Agent),
            "human" => Some(Self::Human),
            _ => None,
        }
    }
}

/// Task mutation class reported in [`ChannelPolicyError`] vetoes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskAction {
    Create,
    Move,
    Staff,
    Update,
    Delete,
}

impl TaskAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Move => "move",
            Self::Staff => "staff",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }
}

/// Typed fail-closed veto returned by [`ChannelPolicy::check_commit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelPolicyError {
    MissingState,
    InvalidPayload(String),
    InvalidCaller {
        caller: String,
        detail: String,
    },
    InvalidChannelName {
        subject: String,
        raw: String,
    },
    InvalidChannelKind {
        channel: String,
        detail: String,
    },
    HumanChannelTask {
        task_id: String,
        channel: String,
        action: TaskAction,
    },
    HumanChannelDowngrade {
        caller: String,
        channel: String,
    },
    CrossChannelLead {
        caller: String,
        task_id: String,
        channel: String,
        action: TaskAction,
        caller_channels: Vec<String>,
        channel_leads: Vec<String>,
    },
    LeadsEdgeForbidden {
        caller: String,
        src: String,
        channel: String,
        detail: String,
    },
    StateRead(String),
}

impl fmt::Display for ChannelPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingState => {
                write!(f, "channel_policy requires Store state reader (fail-closed)")
            }
            Self::InvalidPayload(msg) => write!(f, "channel_policy invalid commit payload: {msg}"),
            Self::InvalidCaller { caller, detail } => {
                write!(f, "channel_policy rejected caller '{caller}': {detail}")
            }
            Self::InvalidChannelName { subject, raw } => {
                write!(f, "invalid channel '{raw}' on '{subject}'")
            }
            Self::InvalidChannelKind { channel, detail } => {
                write!(f, "invalid channel kind on '{channel}': {detail}")
            }
            Self::HumanChannelTask { task_id, channel, action } => write!(
                f,
                "cannot {} task '{task_id}' on human channel '{channel}' ({TAG_CHANNEL_KIND_HUMAN} channels do not allow tasks)",
                action.as_str()
            ),
            Self::HumanChannelDowngrade { caller, channel } => write!(
                f,
                "caller '{caller}' cannot remove {TAG_CHANNEL_KIND_HUMAN} from or delete human channel '{channel}' (requires human board owner)"
            ),
            Self::CrossChannelLead {
                caller,
                task_id,
                channel,
                action,
                caller_channels,
                channel_leads,
            } => {
                let bound = if caller_channels.is_empty() {
                    "unbound".to_string()
                } else {
                    format!("leads: [{}]", caller_channels.join(", "))
                };
                let owners = if channel_leads.is_empty() {
                    "unowned".to_string()
                } else {
                    format!("owned by: [{}]", channel_leads.join(", "))
                };
                write!(
                    f,
                    "channel lead '{caller}' ({bound}) cannot {} task '{task_id}' in '{channel}' ({owners})",
                    action.as_str()
                )
            }
            Self::LeadsEdgeForbidden { caller, src, channel, detail } => write!(
                f,
                "caller '{caller}' cannot modify '{EDGE_LEADS}' edge '{src}' -> '{channel}': {detail}"
            ),
            Self::StateRead(msg) => write!(f, "channel_policy state read failed: {msg}"),
        }
    }
}

impl std::error::Error for ChannelPolicyError {}

/// Store-scoped channel-kind and channel-lead ownership policy (`name() == "channel_policy"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct ChannelPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Primary lead actor ID retaining board-wide scope when unbound or bound only to
    /// [`Self::primary_channel`].
    #[serde(default = "default_primary_lead")]
    pub primary_lead: String,
    /// Primary channel scope (e.g. `"channel:main"`) whose sole `leads` binding preserves
    /// board-wide scope for [`Self::primary_lead`].
    #[serde(default = "default_primary_channel")]
    pub primary_channel: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChannelPolicy {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_primary_lead")]
    primary_lead: String,
    #[serde(default = "default_primary_channel")]
    primary_channel: String,
}

impl<'de> Deserialize<'de> for ChannelPolicy {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawChannelPolicy::deserialize(deserializer)?;
        let cfg = Self {
            enabled: raw.enabled,
            primary_lead: raw.primary_lead,
            primary_channel: raw.primary_channel,
        };
        cfg.validate().map_err(serde::de::Error::custom)?;
        Ok(cfg)
    }
}

impl Default for ChannelPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            primary_lead: default_primary_lead(),
            primary_channel: default_primary_channel(),
        }
    }
}

#[derive(Clone, Debug)]
struct ResolvedConfig {
    primary_lead: String,
    primary_channel: String,
}

impl ChannelPolicy {
    /// Validates configuration strictly, failing closed on malformed `primary_lead` or
    /// `primary_channel` values.
    pub fn validate(&self) -> Result<(), String> {
        self.resolve_config().map(|_| ())
    }

    fn resolve_config(&self) -> Result<ResolvedConfig, String> {
        let stripped = self.primary_lead.trim().trim_start_matches('@').trim();
        if stripped.is_empty() {
            return Err("invalid channel_policy primary_lead: must not be empty".into());
        }
        if stripped == STORE_PRINCIPAL {
            return Err(
                "invalid channel_policy primary_lead: reserved 'store' principal is not allowed"
                    .into(),
            );
        }
        let primary_lead = canonical_actor_id(stripped).map_err(|e| {
            format!("invalid channel_policy primary_lead '{}': {e}", self.primary_lead)
        })?;
        if !matches!(Handle::parse(&primary_lead), Ok(Handle::Agent(_) | Handle::Human(_)))
            || !is_safe_query_value(&primary_lead)
        {
            return Err(format!(
                "invalid channel_policy primary_lead '{}': expected an agent or human actor ID",
                self.primary_lead
            ));
        }
        let primary_channel = parse_channel_scope(&self.primary_channel).ok_or_else(|| {
            format!(
                "invalid channel_policy primary_channel '{}': expected a valid channel name",
                self.primary_channel
            )
        })?;
        Ok(ResolvedConfig { primary_lead, primary_channel })
    }

    /// Evaluates a proposed `store.commit.before` batch against `channel-kind:human` and
    /// channel-scoped `leads` ownership, returning a typed [`ChannelPolicyError`] on veto.
    pub async fn check_commit(
        &self,
        raw_caller: &str,
        ops: &[CommitOp],
        sf: &StateFn,
    ) -> Result<(), ChannelPolicyError> {
        if !self.enabled || ops.is_empty() || is_store_principal(raw_caller) {
            return Ok(());
        }
        let resolved = self.resolve_config().map_err(ChannelPolicyError::InvalidPayload)?;
        let projected =
            project_batch_nodes(ops, sf).await.map_err(ChannelPolicyError::StateRead)?;

        let mut ctx = EvalCtx {
            cfg: &resolved,
            raw_caller,
            projected: &projected,
            sf,
            caller: None,
            scope: None,
            channel_leads_cache: BTreeMap::new(),
        };

        // 1. Validate `channel-kind:*` tags/body on mutated channel nodes and prevent non-owner
        //    callers from stripping `channel-kind:human` or deleting a human channel node.
        ctx.check_channel_node_mutations().await?;

        // 2. Collect task node mutations and check `channel-kind:human` first, then `leads` scope.
        let mut scoped_checks: Vec<(String, String, TaskAction)> = Vec::new();
        for (id, proj) in &projected {
            let was_task = proj.existed && has_tag(&proj.prev_tags, TAG_TASK);
            let is_task = !proj.deleted && has_tag(&proj.tags, TAG_TASK);
            if !was_task && !is_task {
                continue;
            }
            if was_task && is_task && proj.prev_tags == proj.tags && proj.prev_body == proj.body {
                continue;
            }
            if was_task
                && is_task
                && proj.prev_body == proj.body
                && proj
                    .prev_tags
                    .iter()
                    .filter(|t| !crate::waiting::is_waiting_tag(t))
                    .eq(proj.tags.iter().filter(|t| !crate::waiting::is_waiting_tag(t)))
            {
                continue;
            }
            let prev_channels = if was_task {
                extract_task_channels_lossy(&proj.prev_tags, &proj.prev_body)
            } else {
                BTreeSet::new()
            };
            let next_channels = if is_task {
                extract_task_channels(id, &proj.tags, &proj.body)?
            } else {
                BTreeSet::new()
            };
            let action = classify_task_action(proj, was_task, is_task, &prev_channels, &next_channels);

            if is_task {
                for ch in next_channels.difference(&prev_channels) {
                    if ctx.effective_channel_kind(ch).await? == ChannelKind::Human {
                        return Err(ChannelPolicyError::HumanChannelTask {
                            task_id: id.clone(),
                            channel: ch.clone(),
                            action: if was_task { TaskAction::Move } else { TaskAction::Create },
                        });
                    }
                }
            }

            for ch in prev_channels.union(&next_channels) {
                scoped_checks.push((id.clone(), ch.clone(), action));
            }
            if (was_task && prev_channels.is_empty()) || (is_task && next_channels.is_empty()) {
                scoped_checks.push((id.clone(), UNSCOPED_CHANNEL.to_string(), action));
            }
        }

        // 3. Guard `leads` edge mutations against self-escalation, unbinding, forgery, or hijack.
        ctx.check_leads_edge_mutations(ops).await?;

        // 4. Enforce channel-scoped `leads` ownership on task node mutations.
        for (task_id, ch, action) in scoped_checks {
            ctx.check_task_channel_access(&task_id, &ch, action).await?;
        }

        // 5. Enforce channel-scoped `leads` ownership on standalone `assigned_to`/`review_by`
        //    staffing edge mutations (both `task -> actor` and `actor -> node:task`).
        ctx.check_staffing_edge_mutations(ops).await?;

        Ok(())
    }
}

impl Plugin for ChannelPolicy {
    fn name(&self) -> &str {
        CHANNEL_POLICY_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.validate()?;
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                CHANNEL_POLICY_NAME,
                [EVENT_STORE_COMMIT_BEFORE],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let (caller, ops) = parse_before_commit(&inp.event.payload)
                            .map_err(|e| ChannelPolicyError::InvalidPayload(e).to_string())?;
                        if ops.is_empty() || is_store_principal(&caller) {
                            return Ok(Output::default());
                        }
                        let Some(sf) = state else {
                            return Err(ChannelPolicyError::MissingState.to_string());
                        };
                        cfg.check_commit(&caller, &ops, &sf)
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok(Output::default())
                    }
                },
            ),
            "Veto task creation/moves onto channel-kind:human channels and enforce channel-scoped leads ownership.",
            &[],
            &["node:*", "edges?kind=leads"],
            &[],
            &["store"],
        ));
        Ok(())
    }
}

#[derive(Clone, Debug)]
enum CallerScope {
    BoardWide { is_human_owner: bool },
    ScopedLead(BTreeSet<String>),
    UnboundLead,
    NonLead { has_explicit_role: bool },
}

struct EvalCtx<'a> {
    cfg: &'a ResolvedConfig,
    raw_caller: &'a str,
    projected: &'a BTreeMap<String, ProjectedNode>,
    sf: &'a StateFn,
    caller: Option<String>,
    scope: Option<CallerScope>,
    channel_leads_cache: BTreeMap<String, Vec<String>>,
}

impl<'a> EvalCtx<'a> {
    fn canonical_caller(&mut self) -> Result<String, ChannelPolicyError> {
        if let Some(ref c) = self.caller {
            return Ok(c.clone());
        }
        let c = canonical_caller_principal(self.raw_caller).map_err(|detail| {
            ChannelPolicyError::InvalidCaller { caller: self.raw_caller.to_string(), detail }
        })?;
        if !is_safe_query_value(&c) {
            return Err(ChannelPolicyError::InvalidCaller {
                caller: self.raw_caller.to_string(),
                detail: "principal contains disallowed query delimiter characters".into(),
            });
        }
        self.caller = Some(c.clone());
        Ok(c)
    }

    /// Resolves caller scope strictly from pre-batch committed Store state so a caller cannot
    /// self-promote (`role:owner`) or self-bind (`leads`) in the same commit to bypass checks.
    async fn caller_scope(&mut self) -> Result<(String, CallerScope), ChannelPolicyError> {
        let caller = self.canonical_caller()?;
        if let Some(ref s) = self.scope {
            return Ok((caller, s.clone()));
        }
        let actor_node = read_node(self.sf, &caller)
            .await
            .map_err(ChannelPolicyError::StateRead)?
            .filter(|n| !n.deleted);
        let scope = if is_human_board_owner(&caller, actor_node.as_ref()) {
            CallerScope::BoardWide { is_human_owner: true }
        } else {
            let edges = read_edges(self.sf, &format!("edges?src={caller}&kind={EDGE_LEADS}"))
                .await
                .map_err(ChannelPolicyError::StateRead)?;
            let mut bound = BTreeSet::new();
            for e in edges {
                if let Some(ch) = leads_edge_channel_target(&e.dst) {
                    bound.insert(ch);
                }
            }
            if caller == self.cfg.primary_lead
                && bound.iter().all(|ch| ch == &self.cfg.primary_channel)
            {
                CallerScope::BoardWide { is_human_owner: false }
            } else if !bound.is_empty() {
                CallerScope::ScopedLead(bound)
            } else if actor_node
                .as_ref()
                .is_some_and(|n| has_tag(&n.tags, TAG_ACTOR) && has_tag(&n.tags, TAG_ROLE_LEAD))
            {
                CallerScope::UnboundLead
            } else {
                let has_explicit_role = actor_node
                    .as_ref()
                    .is_some_and(|n| has_tag(&n.tags, TAG_ACTOR) && has_any_role_tag(&n.tags));
                CallerScope::NonLead { has_explicit_role }
            }
        };
        self.scope = Some(scope.clone());
        Ok((caller, scope))
    }

    async fn is_human_owner(&mut self) -> Result<bool, ChannelPolicyError> {
        let (_, scope) = self.caller_scope().await?;
        Ok(matches!(scope, CallerScope::BoardWide { is_human_owner: true }))
    }

    async fn channel_leads(&mut self, channel: &str) -> Result<Vec<String>, ChannelPolicyError> {
        if let Some(cached) = self.channel_leads_cache.get(channel) {
            return Ok(cached.clone());
        }
        let edges = read_edges(self.sf, &format!("edges?dst=node:{channel}&kind={EDGE_LEADS}"))
            .await
            .map_err(ChannelPolicyError::StateRead)?;
        let mut leads = BTreeSet::new();
        for e in edges {
            let raw = e.src.trim();
            if raw.is_empty() {
                continue;
            }
            let norm = canonical_actor_id(raw).unwrap_or_else(|_| raw.to_string());
            leads.insert(norm);
        }
        let out: Vec<String> = leads.into_iter().collect();
        self.channel_leads_cache.insert(channel.to_string(), out.clone());
        Ok(out)
    }

    async fn check_channel_node_mutations(&mut self) -> Result<(), ChannelPolicyError> {
        for (id, proj) in self.projected {
            let was_channel = proj.existed && is_channel_node(id, &proj.prev_tags);
            let is_channel = !proj.deleted && is_channel_node(id, &proj.tags);
            if !was_channel && !is_channel {
                continue;
            }
            // Enforce exact canonical lowercase `channel:<name>` IDs on live channel nodes so
            // case-sensitive Store lookups in `effective_channel_kind` cannot be bypassed; leave
            // deletions allowed so legacy mixed-case nodes remain cleanable.
            if !proj.deleted && strip_prefix_ci(id.trim(), TAG_CHANNEL_PREFIX).is_some() {
                let canonical = parse_channel_scope(id).ok_or_else(|| {
                    ChannelPolicyError::InvalidChannelName {
                        subject: id.clone(),
                        raw: id.clone(),
                    }
                })?;
                if id != &canonical {
                    return Err(ChannelPolicyError::InvalidChannelName {
                        subject: id.clone(),
                        raw: id.clone(),
                    });
                }
            }
            let now_kind = if is_channel {
                Some(parse_channel_kind(id, &proj.tags, &proj.body)?)
            } else {
                None
            };
            if was_channel && now_kind != Some(ChannelKind::Human) {
                // Fail closed on malformed/conflicting prior channel-kind so only a human board
                // owner can reclassify or delete it down to an agent channel.
                let was_human_or_invalid = parse_channel_kind(id, &proj.prev_tags, &proj.prev_body)
                    .map(|k| k == ChannelKind::Human)
                    .unwrap_or(true);
                if was_human_or_invalid && !self.is_human_owner().await? {
                    let caller = self.canonical_caller()?;
                    return Err(ChannelPolicyError::HumanChannelDowngrade {
                        caller,
                        channel: id.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    async fn effective_channel_kind(
        &self,
        channel: &str,
    ) -> Result<ChannelKind, ChannelPolicyError> {
        if let Some(proj) = self.projected.get(channel) {
            // `check_channel_node_mutations` already vetoed non-owner downgrades/deletes of
            // `channel-kind:human` (or malformed) channel nodes in this batch.
            return if proj.deleted {
                Ok(ChannelKind::Agent)
            } else {
                parse_channel_kind(channel, &proj.tags, &proj.body)
            };
        }
        match read_node(self.sf, channel).await.map_err(ChannelPolicyError::StateRead)? {
            Some(node) if !node.deleted => parse_channel_kind(channel, &node.tags, &node.body),
            _ => Ok(ChannelKind::Agent),
        }
    }

    async fn check_leads_edge_mutations(
        &mut self,
        ops: &[CommitOp],
    ) -> Result<(), ChannelPolicyError> {
        for op in ops {
            let (src, raw_dst_id, is_put) = match op {
                CommitOp::PutEdge { src, dst: Handle::Node(nid), kind: Some(k), .. }
                    if k.trim().eq_ignore_ascii_case(EDGE_LEADS) =>
                {
                    (src.trim(), nid.as_str(), true)
                }
                CommitOp::DeleteEdge { src, dst: Handle::Node(nid), kind: Some(k), .. }
                    if k.trim().eq_ignore_ascii_case(EDGE_LEADS) =>
                {
                    (src.trim(), nid.as_str(), false)
                }
                _ => continue,
            };
            let dst_id = raw_dst_id.trim();
            if strip_prefix_ci(dst_id, TAG_CHANNEL_PREFIX).is_none() {
                continue;
            }
            // Enforce exact canonical lowercase `channel:<name>` targets on `PutEdge` so
            // case-sensitive `edges?dst=node:channel:<name>` queries in `channel_leads` cannot
            // miss a binding; allow `DeleteEdge` on legacy non-canonical targets for cleanup.
            let channel = if is_put {
                let canonical = parse_channel_scope(dst_id).ok_or_else(|| {
                    ChannelPolicyError::InvalidChannelName {
                        subject: format!("{EDGE_LEADS}:{src}"),
                        raw: raw_dst_id.to_string(),
                    }
                })?;
                if raw_dst_id != canonical {
                    return Err(ChannelPolicyError::InvalidChannelName {
                        subject: format!("{EDGE_LEADS}:{src}"),
                        raw: raw_dst_id.to_string(),
                    });
                }
                canonical
            } else {
                parse_channel_scope(dst_id).unwrap_or_else(|| dst_id.to_ascii_lowercase())
            };
            let (caller, scope) = self.caller_scope().await?;
            match scope {
                CallerScope::BoardWide { .. } => continue,
                CallerScope::ScopedLead(bound) => {
                    let norm_src = canonical_actor_id(src).unwrap_or_else(|_| src.to_string());
                    if is_put && norm_src == caller && bound.contains(&channel) {
                        continue;
                    }
                    let list: Vec<String> = bound.into_iter().collect();
                    return Err(ChannelPolicyError::LeadsEdgeForbidden {
                        caller,
                        src: src.to_string(),
                        channel,
                        detail: format!(
                            "channel-scoped lead (leads: [{}]) cannot reassign or drop channel leadership",
                            list.join(", ")
                        ),
                    });
                }
                CallerScope::UnboundLead | CallerScope::NonLead { .. } => {
                    if !is_put {
                        return Err(ChannelPolicyError::LeadsEdgeForbidden {
                            caller,
                            src: src.to_string(),
                            channel,
                            detail: "only store, a human board owner, or primary lead may remove a leads edge".into(),
                        });
                    }
                    if matches!(scope, CallerScope::NonLead { has_explicit_role: true }) {
                        return Err(ChannelPolicyError::LeadsEdgeForbidden {
                            caller,
                            src: src.to_string(),
                            channel,
                            detail: format!(
                                "registered non-lead actor (missing '{TAG_ROLE_LEAD}') cannot claim channel leadership"
                            ),
                        });
                    }
                    let norm_src = canonical_actor_id(src).unwrap_or_else(|_| src.to_string());
                    if norm_src != caller {
                        return Err(ChannelPolicyError::LeadsEdgeForbidden {
                            caller,
                            src: src.to_string(),
                            channel,
                            detail: "cannot assign channel leadership for another actor".into(),
                        });
                    }
                    let existing = self.channel_leads(&channel).await?;
                    if !existing.is_empty() {
                        return Err(ChannelPolicyError::LeadsEdgeForbidden {
                            caller,
                            src: src.to_string(),
                            channel,
                            detail: format!(
                                "channel is already owned by [{}]",
                                existing.join(", ")
                            ),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    async fn check_task_channel_access(
        &mut self,
        task_id: &str,
        channel: &str,
        action: TaskAction,
    ) -> Result<(), ChannelPolicyError> {
        let (caller, scope) = self.caller_scope().await?;
        match scope {
            CallerScope::BoardWide { .. } | CallerScope::NonLead { .. } => Ok(()),
            CallerScope::ScopedLead(bound) => {
                if bound.contains(channel) {
                    return Ok(());
                }
                let channel_leads = if channel == UNSCOPED_CHANNEL {
                    Vec::new()
                } else {
                    self.channel_leads(channel).await?
                };
                Err(ChannelPolicyError::CrossChannelLead {
                    caller,
                    task_id: task_id.to_string(),
                    channel: channel.to_string(),
                    action,
                    caller_channels: bound.into_iter().collect(),
                    channel_leads,
                })
            }
            CallerScope::UnboundLead => {
                if channel == UNSCOPED_CHANNEL {
                    return Ok(());
                }
                let channel_leads = self.channel_leads(channel).await?;
                if channel_leads.is_empty() || channel_leads.iter().any(|l| l == &caller) {
                    return Ok(());
                }
                Err(ChannelPolicyError::CrossChannelLead {
                    caller,
                    task_id: task_id.to_string(),
                    channel: channel.to_string(),
                    action,
                    caller_channels: Vec::new(),
                    channel_leads,
                })
            }
        }
    }

    async fn check_staffing_edge_mutations(
        &mut self,
        ops: &[CommitOp],
    ) -> Result<(), ChannelPolicyError> {
        let mut candidates = BTreeSet::new();
        for op in ops {
            let (src, dst, kind) = match op {
                CommitOp::PutEdge { src, dst, kind: Some(k), .. }
                | CommitOp::DeleteEdge { src, dst, kind: Some(k), .. } => {
                    (src.trim(), dst, k.trim())
                }
                _ => continue,
            };
            if !kind.eq_ignore_ascii_case(EDGE_KIND_ASSIGNED_TO)
                && !kind.eq_ignore_ascii_case(EDGE_KIND_REVIEW_BY)
            {
                continue;
            }
            if !src.is_empty() && !is_actor_principal(src) {
                candidates.insert(src.to_string());
            }
            if let Handle::Node(nid) = dst {
                let clean = nid.trim();
                if !clean.is_empty() {
                    candidates.insert(clean.to_string());
                }
            }
        }
        if candidates.is_empty() {
            return Ok(());
        }
        // Avoid extra task-node reads when the caller is unrestricted by `leads` ownership.
        let (_, scope) = self.caller_scope().await?;
        if matches!(scope, CallerScope::BoardWide { .. } | CallerScope::NonLead { .. }) {
            return Ok(());
        }
        for tid in candidates {
            let channels = if let Some(proj) = self.projected.get(&tid) {
                let was_task = proj.existed && has_tag(&proj.prev_tags, TAG_TASK);
                let is_task = !proj.deleted && has_tag(&proj.tags, TAG_TASK);
                if !was_task && !is_task {
                    continue;
                }
                let mut set = if was_task {
                    extract_task_channels_lossy(&proj.prev_tags, &proj.prev_body)
                } else {
                    BTreeSet::new()
                };
                if is_task {
                    set.extend(extract_task_channels(&tid, &proj.tags, &proj.body)?);
                }
                set
            } else {
                let Some(node) = read_node(self.sf, &tid)
                    .await
                    .map_err(ChannelPolicyError::StateRead)?
                    .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK))
                else {
                    continue;
                };
                extract_task_channels(&tid, &node.tags, &node.body)?
            };
            if channels.is_empty() {
                self.check_task_channel_access(&tid, UNSCOPED_CHANNEL, TaskAction::Staff).await?;
            } else {
                for ch in channels {
                    self.check_task_channel_access(&tid, &ch, TaskAction::Staff).await?;
                }
            }
        }
        Ok(())
    }
}

fn is_human_board_owner(caller: &str, actor_node: Option<&Node>) -> bool {
    if !is_human_principal(caller) {
        return false;
    }
    let Some(node) = actor_node else {
        return true;
    };
    if has_tag(&node.tags, TAG_ROLE_OWNER) || has_tag(&node.tags, TAG_ROLE_ADMIN) {
        return true;
    }
    // Preserve single-user `human:*` board-wide scope unless the actor node carries explicit
    // non-owner `role:*` tags (e.g. a `role:lead` or `role:member` human on a multi-user board).
    !has_any_role_tag(&node.tags)
}

fn has_any_role_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| strip_prefix_ci(t.trim(), TAG_ROLE_PREFIX).is_some())
}

fn is_channel_node(id: &str, tags: &[String]) -> bool {
    strip_prefix_ci(id.trim(), TAG_CHANNEL_PREFIX).is_some() || has_tag(tags, TAG_CHANNEL)
}

fn parse_channel_kind(
    channel: &str,
    tags: &[String],
    body: &Value,
) -> Result<ChannelKind, ChannelPolicyError> {
    let mut found: Option<ChannelKind> = None;
    for tag in tags {
        let Some(rest) = strip_prefix_ci(tag.trim(), TAG_CHANNEL_KIND_PREFIX) else {
            continue;
        };
        let kind = ChannelKind::parse(rest).ok_or_else(|| {
            ChannelPolicyError::InvalidChannelKind {
                channel: channel.to_string(),
                detail: format!("unknown tag '{tag}' (expected '{TAG_CHANNEL_KIND_AGENT}' or '{TAG_CHANNEL_KIND_HUMAN}')"),
            }
        })?;
        if let Some(prev) = found {
            if prev != kind {
                return Err(ChannelPolicyError::InvalidChannelKind {
                    channel: channel.to_string(),
                    detail: format!(
                        "conflicting '{TAG_CHANNEL_KIND_AGENT}' and '{TAG_CHANNEL_KIND_HUMAN}' tags"
                    ),
                });
            }
        }
        found = Some(kind);
    }
    if let Some(val) = body.get("channel_kind").filter(|v| !v.is_null()) {
        let raw = val.as_str().ok_or_else(|| ChannelPolicyError::InvalidChannelKind {
            channel: channel.to_string(),
            detail: "body.channel_kind must be a string ('agent' or 'human')".into(),
        })?;
        let kind = ChannelKind::parse(raw).ok_or_else(|| {
            ChannelPolicyError::InvalidChannelKind {
                channel: channel.to_string(),
                detail: format!(
                    "unknown body.channel_kind '{raw}' (expected 'agent' or 'human')"
                ),
            }
        })?;
        if let Some(prev) = found {
            if prev != kind {
                return Err(ChannelPolicyError::InvalidChannelKind {
                    channel: channel.to_string(),
                    detail: format!(
                        "body.channel_kind '{}' conflicts with tag '{TAG_CHANNEL_KIND_PREFIX}{}'",
                        kind.as_str(),
                        prev.as_str()
                    ),
                });
            }
        }
        found = Some(kind);
    }
    Ok(found.unwrap_or(ChannelKind::Agent))
}

fn extract_task_channels(
    task_id: &str,
    tags: &[String],
    body: &Value,
) -> Result<BTreeSet<String>, ChannelPolicyError> {
    let mut out = BTreeSet::new();
    for tag in tags {
        let trimmed = tag.trim();
        if strip_prefix_ci(trimmed, TAG_CHANNEL_PREFIX).is_some() {
            let scope = parse_channel_scope(trimmed).ok_or_else(|| {
                ChannelPolicyError::InvalidChannelName {
                    subject: task_id.to_string(),
                    raw: tag.clone(),
                }
            })?;
            out.insert(scope);
        }
    }
    if let Some(val) = body.get("channel").filter(|v| !v.is_null()) {
        let raw = val.as_str().ok_or_else(|| ChannelPolicyError::InvalidChannelName {
            subject: task_id.to_string(),
            raw: val.to_string(),
        })?;
        if !raw.trim().is_empty() {
            let scope = parse_channel_scope(raw).ok_or_else(|| {
                ChannelPolicyError::InvalidChannelName {
                    subject: task_id.to_string(),
                    raw: raw.to_string(),
                }
            })?;
            out.insert(scope);
        }
    }
    Ok(out)
}

/// Best-effort extraction of prior channels on a pre-existing task so malformed legacy values
/// written while `channel_policy` was disabled can still be cleaned up without dropping valid
/// prior channel ownership checks.
fn extract_task_channels_lossy(tags: &[String], body: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for tag in tags {
        let trimmed = tag.trim();
        if strip_prefix_ci(trimmed, TAG_CHANNEL_PREFIX).is_some() {
            if let Some(scope) = parse_channel_scope(trimmed) {
                out.insert(scope);
            }
        }
    }
    if let Some(raw) = body.get("channel").and_then(Value::as_str) {
        if let Some(scope) = parse_channel_scope(raw) {
            out.insert(scope);
        }
    }
    out
}

fn classify_task_action(
    proj: &ProjectedNode,
    was_task: bool,
    is_task: bool,
    prev_channels: &BTreeSet<String>,
    next_channels: &BTreeSet<String>,
) -> TaskAction {
    if !was_task && is_task {
        return TaskAction::Create;
    }
    if was_task && !is_task {
        return TaskAction::Delete;
    }
    if prev_channels != next_channels {
        return TaskAction::Move;
    }
    if is_staffing_change(proj) {
        return TaskAction::Staff;
    }
    TaskAction::Update
}

fn is_staffing_change(proj: &ProjectedNode) -> bool {
    for key in ["owner", "reviewers", "required_approvals", "model"] {
        if proj.prev_body.get(key) != proj.body.get(key) {
            return true;
        }
    }
    let prev_models: BTreeSet<&str> =
        proj.prev_tags.iter().map(String::as_str).filter(|t| t.starts_with(TAG_PREFIX_WL_MODEL)).collect();
    let next_models: BTreeSet<&str> =
        proj.tags.iter().map(String::as_str).filter(|t| t.starts_with(TAG_PREFIX_WL_MODEL)).collect();
    prev_models != next_models
}

fn leads_edge_channel_target(dst: &str) -> Option<String> {
    let node_id = dst.trim().strip_prefix("node:")?.trim();
    strip_prefix_ci(node_id, TAG_CHANNEL_PREFIX)?;
    Some(parse_channel_scope(node_id).unwrap_or_else(|| node_id.to_ascii_lowercase()))
}

/// Normalizes `"x"`, `"#x"`, `"channel:x"`, or `"node:channel:x"` into `"channel:x"`.
fn parse_channel_scope(raw: &str) -> Option<String> {
    let s = raw.trim();
    let s = s.strip_prefix("node:").unwrap_or(s).trim();
    let s = strip_prefix_ci(s, TAG_CHANNEL_PREFIX).unwrap_or(s).trim();
    let name = s.strip_prefix('#').unwrap_or(s).trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > MAX_CHANNEL_NAME_LEN {
        return None;
    }
    let ident = name.strip_prefix("imp::").unwrap_or(&name);
    if ident.is_empty()
        || !ident
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    Some(format!("{TAG_CHANNEL_PREFIX}{name}"))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn is_safe_query_value(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_control() || matches!(c, '&' | '=' | '?' | '%' | ','))
}
