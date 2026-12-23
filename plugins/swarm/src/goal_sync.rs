//! `GoalSync` (Store scope) and graph-only `goal_upsert` / `goal_timeline` capability helpers.
//!
//! Goals are plain `Store` `Node`s tagged `goal` + `status:{active,waiting_on_human,shipped,archived}`,
//! steps are `task --step_of--> node:<goal>` edges, and timelines are queried directly from
//! `StoreEvent`s (zero new `Store` tables).
//!
//! Capability (`goal_upsert`, `goal_steps`, `goal_timeline`) is strictly decoupled from policy
//! (`GoalSync`): disabling `[plugins.goal_sync]` leaves `task_create` and `goal_upsert` working.

use crate::actors::{canonical_actor_id, TAG_ACTOR, TAG_OFFLINE};
use crate::attention_cap::EVENT_WAKE_DELIVER;
use crate::edges::{
    append_origin_edge_ops, apply_origin_plan_to_body, canonical_main_channel, clean_multiline,
    clean_single_line, de_null_vec, next_free_numbered_seq, parse_actor, parse_channel_name,
    plan_origin_mutation, workflow_caller, EDGE_KIND_DERIVED_FROM, MAIN_CHANNEL, TAG_PREFIX_WL,
    TAG_TASK,
};
use crate::path_locks::EVENT_CRON_TICK;
use crate::process::now_epoch_ms;
use crate::store_util::{
    has_tag, parse_after_event, parse_before_commit, project_batch_nodes, read_edges, read_node,
    read_nodes, read_state_typed, sanitize_state_segment, status_tags, ProjectedNode,
};
use crate::wake_router::EDGE_LEADS;
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_store::backend::{
    canonical_caller_principal, is_human_principal, is_store_principal, normalize_tag,
    normalize_tags, opt_trimmed, validate_id,
};
use impromptu_store::{
    next_numbered_id, Caller, ClockFn, CommitError, CommitOp, Edge, Handle, Node, NodeQuery,
    Precondition, Store, StoreAfterCommit, StoreEvent, StoreEventKind, EVENT_STORE_COMMIT_AFTER,
    EVENT_STORE_COMMIT_BEFORE, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

pub const GOAL_SYNC_NAME: &str = "goal_sync";
pub const TAG_GOAL: &str = "goal";
pub const EDGE_KIND_STEP_OF: &str = "step_of";
pub const EVENT_TRACE_GOAL_NUDGE: &str = "trace.goal_nudge";
pub const STATE_GOAL_SYNC_NUDGES: &str = "swarm.goal_sync.nudges";
const STATE_GOAL_SYNC_PIN_PREFIX: &str = "swarm.goal_sync.pin.";
const STATE_GOAL_SYNC_PIN_HASH_PREFIX: &str = "swarm.goal_sync.pinh.";
const STORE_STATE_NODE_PREFIX: &str = "state:store:";

pub const DEFAULT_GOAL_STALE_AFTER_MS: i64 = 60 * 60 * 1_000;
pub const DEFAULT_GOAL_NUDGE_COOLDOWN_MS: i64 = 60 * 60 * 1_000;
/// Hard upper bound on freshness nudges emitted in a single `cron.tick` sweep.
pub const MAX_NUDGES_PER_SWEEP: usize = 5;
/// Hard upper bound on freshness nudges emitted within [`NUDGE_RATE_WINDOW_MS`].
pub const MAX_NUDGES_PER_WINDOW: usize = 20;
/// Rolling rate-limit window (10 minutes) for [`MAX_NUDGES_PER_WINDOW`].
pub const NUDGE_RATE_WINDOW_MS: i64 = 10 * 60 * 1_000;

pub const MAX_GOAL_TITLE_CHARS: usize = 160;
pub const MAX_GOAL_SUMMARY_CHARS: usize = 1024;
const AUTO_GOAL_TITLE_CHARS: usize = 80;
const AUTO_GOAL_SUMMARY_CHARS: usize = 200;
const MAX_NODE_ID_BYTES: usize = 256;
const MAX_TRACKED_GOAL_COOLDOWNS: usize = 4096;
/// Matches the `StoreRead::Nodes` backend clamp (`1..=500`, ordered `updated_at DESC, id ASC` with
/// no cursor/offset parameter in `plugins/store`). Boards with `> 500` simultaneously active goals
/// only sweep the 500 most recently updated active goals until `StoreRead::Nodes` adds pagination
/// or ascending order.
const SWEEP_QUERY_LIMIT: usize = 500;
const TIMELINE_PAGE_SIZE: usize = 500;
const MAX_THREAD_WALK_HOPS: usize = 32;

const TAG_CHANNEL_PREFIX: &str = "channel:";
const TAG_STATUS_PREFIX: &str = "status:";
const TAG_ROLE_PREFIX: &str = "role:";
const TAG_ROLE_LEAD: &str = "role:lead";
const TAG_ROLE_OWNER: &str = "role:owner";
const TAG_ROLE_ADMIN: &str = "role:admin";
const TAG_ROLE_PROGRAM_MANAGER: &str = "role:program_manager";
const TAG_ORIGIN_HUMAN: &str = "origin:human";
const TAG_HUMAN_ORIGINATED: &str = "human-originated";
const RESERVED_ID_PREFIXES: &[&str] = &["agent:", "human:", "state:", "channel:", "tool:"];

fn default_true() -> bool {
    true
}
fn default_stale_after_ms() -> i64 {
    DEFAULT_GOAL_STALE_AFTER_MS
}
fn default_nudge_cooldown_ms() -> i64 {
    DEFAULT_GOAL_NUDGE_COOLDOWN_MS
}
fn default_max_nudges_per_sweep() -> usize {
    MAX_NUDGES_PER_SWEEP
}
fn default_max_nudges_per_window() -> usize {
    MAX_NUDGES_PER_WINDOW
}

/// Lifecycle status of a `goal` `Node` (stored as `status:<variant>` tag and `body.status`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    #[default]
    Active,
    WaitingOnHuman,
    Shipped,
    Archived,
}

impl GoalStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::WaitingOnHuman => "waiting_on_human",
            Self::Shipped => "shipped",
            Self::Archived => "archived",
        }
    }

    pub const fn tag(self) -> &'static str {
        match self {
            Self::Active => "status:active",
            Self::WaitingOnHuman => "status:waiting_on_human",
            Self::Shipped => "status:shipped",
            Self::Archived => "status:archived",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Some(Self::Active),
            "waiting_on_human" => Some(Self::WaitingOnHuman),
            "shipped" => Some(Self::Shipped),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// Parsed `body.goal_id` directive on a `task` `Node`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalDirective {
    /// `goal_id = "new"`: create a deterministic goal node and bind `task --step_of--> node:<goal>`.
    New,
    /// `goal_id = "none"`: skip auto-goal binding (requires lead/owner `allow_unbound` on human-originated tasks).
    None,
    /// `goal_id = "<id>"`: bind `task --step_of--> node:<id>` to an existing live `goal` node.
    Pin(String),
}

impl GoalDirective {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let t = raw.trim();
        if t.is_empty() {
            return Err("goal_id must not be empty (expected 'new', 'none', or a goal ID)".into());
        }
        if t.eq_ignore_ascii_case("new") {
            return Ok(Self::New);
        }
        if t.eq_ignore_ascii_case("none") {
            return Ok(Self::None);
        }
        validate_goal_id(t).map(Self::Pin)
    }
}

/// Typed fail-closed veto returned by [`GoalSync::check_commit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalSyncError {
    MissingState,
    InvalidPayload(String),
    InvalidCaller {
        caller: String,
        detail: String,
    },
    InvalidGoalStatus {
        goal_id: String,
        detail: String,
    },
    InvalidGoalDirective {
        subject: String,
        detail: String,
    },
    GoalNotFound {
        task_id: String,
        goal_id: String,
    },
    NotAGoal {
        task_id: String,
        goal_id: String,
    },
    UnboundHumanTask {
        task_id: String,
    },
    PermissionDenied {
        caller: String,
        task_id: String,
        detail: String,
    },
    StateRead(String),
}

impl fmt::Display for GoalSyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingState => {
                write!(f, "{GOAL_SYNC_NAME} requires Store state reader (fail-closed)")
            }
            Self::InvalidPayload(msg) => write!(f, "{GOAL_SYNC_NAME} invalid commit payload: {msg}"),
            Self::InvalidCaller { caller, detail } => {
                write!(f, "{GOAL_SYNC_NAME} rejected caller '{caller}': {detail}")
            }
            Self::InvalidGoalStatus { goal_id, detail } => {
                write!(f, "invalid goal status on '{goal_id}': {detail}")
            }
            Self::InvalidGoalDirective { subject, detail } => {
                write!(f, "invalid goal directive on '{subject}': {detail}")
            }
            Self::GoalNotFound { task_id, goal_id } => {
                write!(f, "task '{task_id}' references missing or deleted goal '{goal_id}'")
            }
            Self::NotAGoal { task_id, goal_id } => {
                write!(f, "task '{task_id}' cannot bind to '{goal_id}': node is not tagged '{TAG_GOAL}'")
            }
            Self::UnboundHumanTask { task_id } => write!(
                f,
                "human-originated task '{task_id}' cannot set goal_id='none' without allow_unbound=true"
            ),
            Self::PermissionDenied { caller, task_id, detail } => write!(
                f,
                "{PERMISSION_DENIED_PREFIX}{GOAL_SYNC_NAME}: caller '{caller}' on task '{task_id}': {detail}"
            ),
            Self::StateRead(msg) => write!(f, "{GOAL_SYNC_NAME} state read failed: {msg}"),
        }
    }
}

impl std::error::Error for GoalSyncError {}

/// Returns `true` iff a `CommitError::Vetoed` reason originated from
/// [`GoalSyncError::PermissionDenied`] (either in-process or wrapped by the OOP `event/handle` RPC
/// error envelope), preventing untrusted substrings inside titles or IDs from spoofing it.
pub(crate) fn is_goal_sync_permission_denied(reason: &str) -> bool {
    let deny_prefix = format!("{PERMISSION_DENIED_PREFIX}{GOAL_SYNC_NAME}: ");
    if reason.starts_with(&deny_prefix) {
        return true;
    }
    if let Some((_, tail)) = reason
        .strip_prefix("plugin '")
        .and_then(|rest| rest.split_once("' event/handle: rpc error "))
    {
        if let Some((code, msg)) = tail.split_once(": ") {
            if code.parse::<i64>().is_ok() && msg.starts_with(&deny_prefix) {
                return true;
            }
        }
    }
    false
}

/// Converts a `GoalSync` permission-denied veto into [`CommitError::PermissionDenied`].
pub(crate) fn map_goal_sync_commit_error(err: CommitError) -> CommitError {
    match err {
        CommitError::Vetoed { ref reason, .. } if is_goal_sync_permission_denied(reason) => {
            CommitError::PermissionDenied(reason.clone())
        }
        other => other,
    }
}

/// Persisted cooldown and rolling 10-minute rate-limit ledger under [`STATE_GOAL_SYNC_NUDGES`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalNudgeState {
    /// Last trusted epoch-ms timestamp when each goal ID was nudged.
    pub last_nudged_ms: BTreeMap<String, i64>,
    /// Trusted epoch-ms timestamps of nudges emitted inside the rolling 10-minute window.
    pub recent_nudge_ms: Vec<i64>,
}

/// Optional injectable trusted clock (defaults to [`now_epoch_ms`]); skipped in serde/schema.
#[derive(Clone, Default)]
struct ClockSlot(Option<ClockFn>);

impl fmt::Debug for ClockSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(_) => f.write_str("ClockSlot(custom)"),
            None => f.write_str("ClockSlot(system)"),
        }
    }
}

impl PartialEq for ClockSlot {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for ClockSlot {}

/// Store-scoped goal binding, `allow_unbound` authorization, and `cron.tick` freshness sweep
/// policy (`name() == "goal_sync"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct GoalSync {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Inactivity threshold in ms before an `active` goal is flagged stale on `cron.tick`.
    #[serde(default = "default_stale_after_ms")]
    pub stale_after_ms: i64,
    /// Minimum cooldown in ms between freshness nudges for the same goal.
    #[serde(default = "default_nudge_cooldown_ms")]
    pub nudge_cooldown_ms: i64,
    /// Maximum freshness nudges emitted in a single `cron.tick` sweep (`0..=5`).
    #[serde(default = "default_max_nudges_per_sweep")]
    pub max_nudges_per_sweep: usize,
    /// Maximum freshness nudges emitted within the rolling 10-minute window (`0..=20`).
    #[serde(default = "default_max_nudges_per_window")]
    pub max_nudges_per_window: usize,
    #[serde(skip)]
    #[schemars(skip)]
    clock: ClockSlot,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGoalSync {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_stale_after_ms")]
    stale_after_ms: i64,
    #[serde(default = "default_nudge_cooldown_ms")]
    nudge_cooldown_ms: i64,
    #[serde(default = "default_max_nudges_per_sweep")]
    max_nudges_per_sweep: usize,
    #[serde(default = "default_max_nudges_per_window")]
    max_nudges_per_window: usize,
}

impl<'de> Deserialize<'de> for GoalSync {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawGoalSync::deserialize(deserializer)?;
        let cfg = Self {
            enabled: raw.enabled,
            stale_after_ms: raw.stale_after_ms,
            nudge_cooldown_ms: raw.nudge_cooldown_ms,
            max_nudges_per_sweep: raw.max_nudges_per_sweep,
            max_nudges_per_window: raw.max_nudges_per_window,
            clock: ClockSlot::default(),
        };
        cfg.validate().map_err(serde::de::Error::custom)?;
        Ok(cfg)
    }
}

impl Default for GoalSync {
    fn default() -> Self {
        Self {
            enabled: true,
            stale_after_ms: default_stale_after_ms(),
            nudge_cooldown_ms: default_nudge_cooldown_ms(),
            max_nudges_per_sweep: default_max_nudges_per_sweep(),
            max_nudges_per_window: default_max_nudges_per_window(),
            clock: ClockSlot::default(),
        }
    }
}

impl GoalSync {
    /// Overrides the trusted epoch-ms clock used by `cron.tick` sweeps and auto-goal timestamps.
    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = ClockSlot(Some(clock));
        self
    }

    fn trusted_now_ms(&self) -> i64 {
        match &self.clock.0 {
            Some(c) => c(),
            None => now_epoch_ms(),
        }
    }

    /// Validates configuration strictly (including when `enabled = false`).
    pub fn validate(&self) -> Result<(), String> {
        if self.stale_after_ms < 1 {
            return Err(format!(
                "invalid {GOAL_SYNC_NAME} stale_after_ms {}: must be >= 1",
                self.stale_after_ms
            ));
        }
        if self.nudge_cooldown_ms < 1 {
            return Err(format!(
                "invalid {GOAL_SYNC_NAME} nudge_cooldown_ms {}: must be >= 1",
                self.nudge_cooldown_ms
            ));
        }
        if self.max_nudges_per_sweep > MAX_NUDGES_PER_SWEEP {
            return Err(format!(
                "invalid {GOAL_SYNC_NAME} max_nudges_per_sweep {}: must be <= {MAX_NUDGES_PER_SWEEP}",
                self.max_nudges_per_sweep
            ));
        }
        if self.max_nudges_per_window > MAX_NUDGES_PER_WINDOW {
            return Err(format!(
                "invalid {GOAL_SYNC_NAME} max_nudges_per_window {}: must be <= {MAX_NUDGES_PER_WINDOW}",
                self.max_nudges_per_window
            ));
        }
        Ok(())
    }

    /// Validates `goal` status invariants, `task` `goal_id` directives, and `allow_unbound`
    /// authorization on a proposed `store.commit.before` batch.
    pub async fn check_commit(
        &self,
        raw_caller: &str,
        ops: &[CommitOp],
        sf: &StateFn,
    ) -> Result<(), GoalSyncError> {
        if !self.enabled || ops.is_empty() || is_store_principal(raw_caller) {
            return Ok(());
        }
        self.validate().map_err(GoalSyncError::InvalidPayload)?;
        let projected = project_batch_nodes(ops, sf).await.map_err(GoalSyncError::StateRead)?;
        let mut ctx = BeforeCtx {
            raw_caller,
            projected: &projected,
            sf,
            caller: None,
            authority: None,
        };

        for (id, proj) in &projected {
            let was_goal = proj.existed && has_tag(&proj.prev_tags, TAG_GOAL);
            let is_goal = !proj.deleted && has_tag(&proj.tags, TAG_GOAL);
            if is_goal {
                if !was_goal && !proj.anonymous && is_reserved_directive_id(id) {
                    return Err(GoalSyncError::InvalidGoalDirective {
                        subject: id.clone(),
                        detail: format!("goal id '{id}' is reserved for goal_id directives"),
                    });
                }
                let status_changed = !was_goal
                    || status_tags(&proj.prev_tags) != status_tags(&proj.tags)
                    || proj.prev_body.get("status") != proj.body.get("status");
                if status_changed {
                    validate_goal_status(id, &proj.tags, &proj.body)?;
                }
            }

            let was_task = proj.existed && has_tag(&proj.prev_tags, TAG_TASK);
            let is_task = !proj.deleted && has_tag(&proj.tags, TAG_TASK);
            if !is_task || (was_task && proj.prev_tags == proj.tags && proj.prev_body == proj.body) {
                continue;
            }
            ctx.check_task(id, proj, was_task).await?;
        }
        Ok(())
    }

    async fn on_after(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let Some(ev) = parse_after_event(payload) else {
            return Ok(Output::default());
        };
        let is_put = ev.kind == StoreEventKind::NodePut.as_str();
        let is_tags_added = ev.kind == StoreEventKind::NodeTagsAdded.as_str();
        if !is_put && !is_tags_added {
            return Ok(Output::default());
        }
        // Fast-skip non-task events without reading the node.
        if !payload_tag_list_contains(&ev.payload, "tags", TAG_TASK) {
            return Ok(Output::default());
        }
        let task_id = ev.target.trim();
        if task_id.is_empty() {
            return Ok(Output::default());
        }
        let Some(task) = read_node(sf, task_id).await?.filter(|n| !n.deleted) else {
            return Ok(Output::default());
        };
        if !has_tag(&task.tags, TAG_TASK) {
            return Ok(Output::default());
        }

        let directive = match parse_body_goal_directive(&task.id, &task.body) {
            Ok(d) => d,
            // Ignore malformed legacy values written while `goal_sync` was disabled.
            Err(_) => return Ok(Output::default()),
        };
        let allow_unbound = parse_body_allow_unbound(&task.id, &task.body).unwrap_or(false);
        let pin_key = pin_state_key(&task.id);
        // `Some("<gid>")` records the last applied explicit pin so detaching the `step_of` edge
        // (via `goal_upsert(remove_steps)` or raw `DeleteEdge`) is never resurrected by a later
        // `task_update`, `AddTags`, or replay. `Some("")` is a cleared-pin tombstone: it prevents
        // stale `v1` replay from auto-creating a goal after `body.goal_id` is cleared, while still
        // allowing a later explicit re-pin to the same `<gid>`.
        let last_pinned: Option<String> = read_state_typed(sf, &pin_key).await?;
        let clear_pin_output = || -> Output {
            if last_pinned.as_deref().is_some_and(|p| !p.is_empty()) {
                Output::default().with_state_put(pin_key.clone(), json!(""))
            } else {
                Output::default()
            }
        };

        let is_initial_task = (is_put
            && ev.payload.get("version").and_then(Value::as_u64) == Some(1))
            || (is_tags_added && payload_tag_list_contains(&ev.payload, "delta", TAG_TASK));

        let action = match directive {
            Some(GoalDirective::None) => return Ok(clear_pin_output()),
            Some(GoalDirective::Pin(gid)) => BindAction::Pin(gid),
            Some(GoalDirective::New) => BindAction::CreateNew,
            None if is_initial_task
                && !allow_unbound
                && last_pinned.is_none()
                && resolve_task_origin(
                    Some(&task.owner),
                    &task.tags,
                    &task.body,
                    None,
                    false,
                    sf,
                )
                .await?
                .human =>
            {
                BindAction::CreateNew
            }
            None => return Ok(clear_pin_output()),
        };

        match action {
            BindAction::Pin(gid) => {
                if last_pinned.as_deref() == Some(gid.as_str()) {
                    return Ok(Output::default());
                }
                let existing_steps = read_task_step_edges(&task.id, sf).await?;
                let dst = Handle::Node(gid.clone());
                let dst_str = dst.as_str();
                if existing_steps.iter().any(|e| e.dst == dst_str) {
                    return Ok(Output::default().with_state_put(pin_key, json!(gid)));
                }
                let Some(goal) = read_node(sf, &gid).await?.filter(|n| !n.deleted) else {
                    return Ok(Output::default());
                };
                if !has_tag(&goal.tags, TAG_GOAL) {
                    return Ok(Output::default());
                }
                let commit = StoreAfterCommit {
                    preconditions: vec![Precondition::EdgeExists {
                        src: task.id.clone(),
                        dst: dst.clone(),
                        kind: Some(EDGE_KIND_STEP_OF.into()),
                        exists: false,
                    }],
                    ops: vec![CommitOp::PutEdge {
                        actor: STORE_PRINCIPAL.into(),
                        src: task.id,
                        dst,
                        kind: Some(EDGE_KIND_STEP_OF.into()),
                    }],
                    on_ok_emit: Vec::new(),
                };
                Ok(Output::default()
                    .with_state_put(pin_key, json!(gid))
                    .with_emit(commit.into_event()))
            }
            BindAction::CreateNew => {
                let base_out = clear_pin_output();
                let existing_steps = read_task_step_edges(&task.id, sf).await?;
                if !existing_steps.is_empty() {
                    return Ok(base_out);
                }
                let gid = auto_goal_id(&task.id);
                if let Some(existing) = read_node(sf, &gid).await?.filter(|n| !n.deleted) {
                    if has_tag(&existing.tags, TAG_GOAL)
                        && existing.body.get("origin_task_id").and_then(Value::as_str)
                            == Some(task.id.as_str())
                    {
                        // Atomic `PutNode` + `PutEdge` already committed for this task; do not
                        // duplicate or resurrect a step edge that was later detached.
                        return Ok(base_out);
                    }
                    return Err(format!(
                        "{GOAL_SYNC_NAME}: auto-goal id '{gid}' for task '{}' is already occupied",
                        task.id
                    ));
                }
                let now_ms = self.trusted_now_ms();
                let (tags, body) = build_auto_goal_node(&task, now_ms)?;
                let origin_mid = body
                    .get("origin_message_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .map(|s| s.strip_prefix("node:").unwrap_or(s).trim())
                    .filter(|s| !s.is_empty() && validate_id("origin_message_id", s).is_ok())
                    .map(str::to_string);
                let dst = Handle::Node(gid.clone());
                let mut ops = vec![
                    CommitOp::PutNode {
                        id: Some(gid.clone()),
                        tags,
                        owner: STORE_PRINCIPAL.into(),
                        body,
                    },
                    CommitOp::PutEdge {
                        actor: STORE_PRINCIPAL.into(),
                        src: task.id.clone(),
                        dst: dst.clone(),
                        kind: Some(EDGE_KIND_STEP_OF.into()),
                    },
                ];
                if let Some(mid) = origin_mid {
                    ops.push(CommitOp::PutEdge {
                        actor: STORE_PRINCIPAL.into(),
                        src: gid.clone(),
                        dst: Handle::Node(mid),
                        kind: Some(EDGE_KIND_DERIVED_FROM.into()),
                    });
                }
                let commit = StoreAfterCommit {
                    preconditions: vec![
                        Precondition::NodeVersion { id: gid, expected: 0 },
                        Precondition::EdgeExists {
                            src: task.id,
                            dst,
                            kind: Some(EDGE_KIND_STEP_OF.into()),
                            exists: false,
                        },
                    ],
                    ops,
                    on_ok_emit: Vec::new(),
                };
                Ok(base_out.with_emit(commit.into_event()))
            }
        }
    }

    /// Runs the `cron.tick` freshness sweep using the trusted clock. Intentionally takes no event
    /// payload so an untrusted `cron.tick` `now_ms` field can never influence staleness, cooldowns,
    /// or rate limits.
    async fn on_tick(&self, sf: &StateFn) -> Result<Output, String> {
        self.sweep_freshness_at(self.trusted_now_ms(), sf).await
    }

    /// Evaluates active goal freshness at a caller-supplied trusted `now_ms`, emitting at most
    /// `min(max_nudges_per_sweep, 5)` nudges per sweep and `min(max_nudges_per_window, 20)` per
    /// rolling 10-minute window, at most once per goal per `nudge_cooldown_ms`.
    pub async fn sweep_freshness_at(&self, now_ms: i64, sf: &StateFn) -> Result<Output, String> {
        if !self.enabled {
            return Ok(Output::default());
        }
        self.validate()?;

        let mut st: GoalNudgeState =
            read_state_typed(sf, STATE_GOAL_SYNC_NUDGES).await?.unwrap_or_default();
        let prev_recent = st.recent_nudge_ms.len();
        let prev_goals = st.last_nudged_ms.len();
        // `saturating_sub` stays negative on backward clock jumps, so neither the rolling window
        // nor per-goal cooldowns can be bypassed by a clock step backward.
        st.recent_nudge_ms.retain(|&ts| now_ms.saturating_sub(ts) < NUDGE_RATE_WINDOW_MS);
        st.last_nudged_ms.retain(|_, &mut ts| now_ms.saturating_sub(ts) < self.nudge_cooldown_ms);
        let pruned =
            st.recent_nudge_ms.len() != prev_recent || st.last_nudged_ms.len() != prev_goals;

        let pruned_or_empty = |pruned: bool, st: &GoalNudgeState| {
            if pruned {
                Output::default().with_state_put(STATE_GOAL_SYNC_NUDGES, json!(st))
            } else {
                Output::default()
            }
        };

        let window_cap = self.max_nudges_per_window.min(MAX_NUDGES_PER_WINDOW);
        let sweep_cap = self.max_nudges_per_sweep.min(MAX_NUDGES_PER_SWEEP);
        let budget = sweep_cap.min(window_cap.saturating_sub(st.recent_nudge_ms.len()));
        if budget == 0 {
            return Ok(pruned_or_empty(pruned, &st));
        }

        let goals = read_nodes(
            sf,
            &format!(
                "nodes?tags={TAG_GOAL}&exclude_tags={},{},{}&limit={SWEEP_QUERY_LIMIT}",
                GoalStatus::WaitingOnHuman.tag(),
                GoalStatus::Shipped.tag(),
                GoalStatus::Archived.tag(),
            ),
        )
        .await?;
        let active_goals: Vec<Node> = goals
            .into_iter()
            .filter(|g| {
                !g.deleted
                    && has_tag(&g.tags, TAG_GOAL)
                    && effective_goal_status(&g.tags, &g.body) == GoalStatus::Active
            })
            .collect();
        if active_goals.is_empty() {
            return Ok(pruned_or_empty(pruned, &st));
        }

        let step_edges = read_edges(sf, &format!("edges?kind={EDGE_KIND_STEP_OF}")).await?;
        let mut steps_by_goal: BTreeMap<String, Vec<Edge>> = BTreeMap::new();
        for e in step_edges {
            if let Some(gid) = e.dst.trim().strip_prefix("node:") {
                steps_by_goal.entry(gid.trim().to_string()).or_default().push(e);
            }
        }

        let mut step_ts_cache: BTreeMap<String, Option<i64>> = BTreeMap::new();
        let mut stale: Vec<(i64, usize, Node)> = Vec::new();
        for goal in active_goals {
            if st
                .last_nudged_ms
                .get(&goal.id)
                .is_some_and(|&last| now_ms.saturating_sub(last) < self.nudge_cooldown_ms)
            {
                continue;
            }
            // Freshness uses strictly authoritative Store-stamped timestamps (never `body.*_ms`).
            let mut last_activity_ms = goal.updated_at;
            let edges = steps_by_goal.get(&goal.id).map(Vec::as_slice).unwrap_or(&[]);
            for e in edges {
                last_activity_ms = last_activity_ms.max(e.created_at);
                let step_ts = match step_ts_cache.get(&e.src) {
                    Some(&cached) => cached,
                    None => {
                        let ts = read_node(sf, &e.src)
                            .await?
                            .filter(|n| !n.deleted)
                            .map(|n| n.updated_at);
                        step_ts_cache.insert(e.src.clone(), ts);
                        ts
                    }
                };
                if let Some(ts) = step_ts {
                    last_activity_ms = last_activity_ms.max(ts);
                }
            }
            if now_ms.saturating_sub(last_activity_ms) >= self.stale_after_ms {
                stale.push((last_activity_ms, edges.len(), goal));
            }
        }
        if stale.is_empty() {
            return Ok(pruned_or_empty(pruned, &st));
        }
        // Stalest first; deterministic tie-break by goal ID.
        stale.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.id.cmp(&b.2.id)));

        let mut directory = RecipientDirectory::load(sf).await?;
        let mut ops = Vec::new();
        let mut emits = Vec::new();
        let mut sent = 0usize;

        for (last_activity_ms, step_count, goal) in stale {
            if sent >= budget {
                break;
            }
            let Some(recipient) = directory.resolve_for_goal(&goal, sf).await? else {
                continue;
            };
            let stale_for_ms = now_ms.saturating_sub(last_activity_ms);
            let title = goal
                .body
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&goal.id);
            let summary = format!(
                "[goal] {} ({title}) has been inactive for {}s ({step_count} step{})",
                goal.id,
                stale_for_ms / 1_000,
                if step_count == 1 { "" } else { "s" }
            );
            let item = json!({
                "target": recipient,
                "reason": "goal_stale",
                "urgent": false,
                "node_id": goal.id,
                "goal_id": goal.id,
                "step_count": step_count,
                "last_activity_ms": last_activity_ms,
                "stale_for_ms": stale_for_ms,
                "nudged_at_ms": now_ms,
                "summary": summary,
            });
            let wake_payload = json!({
                "target": recipient,
                "reason": "goal_stale",
                "urgent": false,
                "node_id": goal.id,
                "goal_id": goal.id,
                "actor": STORE_PRINCIPAL,
                "source_seq": 0,
                "step_count": step_count,
                "last_activity_ms": last_activity_ms,
                "stale_for_ms": stale_for_ms,
                "summary": summary,
                "coalesced_count": 1,
                "items": [item.clone()],
            });
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_WAKE_DELIVER.into(),
                target: recipient,
                payload: wake_payload.clone(),
                actor: STORE_PRINCIPAL.into(),
            });
            emits.push(Event::new(EVENT_WAKE_DELIVER, wake_payload));
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_TRACE_GOAL_NUDGE.into(),
                target: goal.id.clone(),
                payload: item.clone(),
                actor: STORE_PRINCIPAL.into(),
            });
            emits.push(Event::new(EVENT_TRACE_GOAL_NUDGE, item));

            st.last_nudged_ms.insert(goal.id, now_ms);
            st.recent_nudge_ms.push(now_ms);
            sent += 1;
        }

        if st.last_nudged_ms.len() > MAX_TRACKED_GOAL_COOLDOWNS {
            let mut by_age: Vec<(i64, String)> =
                st.last_nudged_ms.iter().map(|(k, &v)| (v, k.clone())).collect();
            by_age.sort();
            let drop_n = by_age.len() - MAX_TRACKED_GOAL_COOLDOWNS;
            for (_, k) in by_age.into_iter().take(drop_n) {
                st.last_nudged_ms.remove(&k);
            }
        }

        let mut out = Output::default();
        if pruned || sent > 0 {
            out = out.with_state_put(STATE_GOAL_SYNC_NUDGES, json!(st));
        }
        if !ops.is_empty() {
            out = out.with_emit(
                StoreAfterCommit { preconditions: Vec::new(), ops, on_ok_emit: emits }.into_event(),
            );
        }
        Ok(out)
    }
}

impl Plugin for GoalSync {
    fn name(&self) -> &str {
        GOAL_SYNC_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.validate()?;
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                GOAL_SYNC_NAME,
                [EVENT_STORE_COMMIT_BEFORE, EVENT_STORE_COMMIT_AFTER, EVENT_CRON_TICK],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        match inp.event.kind.as_str() {
                            EVENT_STORE_COMMIT_BEFORE => {
                                let sf = state.ok_or_else(|| GoalSyncError::MissingState.to_string())?;
                                let (caller, ops) = parse_before_commit(&inp.event.payload)
                                    .map_err(|e| GoalSyncError::InvalidPayload(e).to_string())?;
                                cfg.check_commit(&caller, &ops, &sf)
                                    .await
                                    .map_err(|e| e.to_string())?;
                                Ok(Output::default())
                            }
                            EVENT_STORE_COMMIT_AFTER => {
                                let Some(sf) = state else {
                                    return Ok(Output::default());
                                };
                                cfg.on_after(&inp.event.payload, &sf).await
                            }
                            EVENT_CRON_TICK => {
                                let Some(sf) = state else {
                                    return Ok(Output::default());
                                };
                                cfg.on_tick(&sf).await
                            }
                            _ => Ok(Output::default()),
                        }
                    }
                },
            ),
            "Enforce goal status and allow_unbound authorization, idempotently auto-bind task step_of edges, and nudge stale active goals on cron.tick.",
            &[EVENT_WAKE_DELIVER, EVENT_TRACE_GOAL_NUDGE],
            &["node:*", "nodes?*", "edges?*", "swarm.goal_sync.*"],
            &["swarm.goal_sync.*"],
            &["store"],
        ));
        Ok(())
    }
}

enum BindAction {
    Pin(String),
    CreateNew,
}

#[derive(Clone, Debug)]
enum UnboundAuthority {
    BoardWide,
    /// Caller holds no `role:*` tag and derives lead authority solely from committed canonical
    /// `node:channel:<ch>` `leads` edges.
    Channels(BTreeSet<String>),
    Denied,
}

impl UnboundAuthority {
    fn allows(&self, required_channels: &BTreeSet<String>) -> bool {
        match self {
            Self::BoardWide => true,
            Self::Channels(bound) => {
                !required_channels.is_empty() && required_channels.is_subset(bound)
            }
            Self::Denied => false,
        }
    }
}

struct BeforeCtx<'a> {
    raw_caller: &'a str,
    projected: &'a BTreeMap<String, ProjectedNode>,
    sf: &'a StateFn,
    caller: Option<String>,
    authority: Option<UnboundAuthority>,
}

impl<'a> BeforeCtx<'a> {
    fn canonical_caller(&mut self) -> Result<String, GoalSyncError> {
        if let Some(ref c) = self.caller {
            return Ok(c.clone());
        }
        let c = canonical_caller_principal(self.raw_caller).map_err(|detail| {
            GoalSyncError::InvalidCaller { caller: self.raw_caller.to_string(), detail }
        })?;
        self.caller = Some(c.clone());
        Ok(c)
    }

    /// Resolves lead/owner authority strictly from pre-batch committed Store state so a caller
    /// cannot self-grant `role:lead`/`role:owner` or a `leads` edge in the same commit. Callers
    /// whose only authority is `leads` edges are restricted to their committed canonical
    /// `node:channel:<ch>` targets (never non-channel targets, unchanneled tasks, or other channels).
    async fn resolve_authority(&mut self) -> Result<(String, UnboundAuthority), GoalSyncError> {
        let caller = self.canonical_caller()?;
        if let Some(ref auth) = self.authority {
            return Ok((caller, auth.clone()));
        }
        let actor_node = read_node(self.sf, &caller)
            .await
            .map_err(GoalSyncError::StateRead)?
            .filter(|n| !n.deleted);
        let auth = if is_human_board_owner(&caller, actor_node.as_ref()) {
            UnboundAuthority::BoardWide
        } else if let Some(ref node) = actor_node {
            if has_tag(&node.tags, TAG_ACTOR)
                && (has_tag(&node.tags, TAG_ROLE_LEAD)
                    || has_tag(&node.tags, TAG_ROLE_OWNER)
                    || has_tag(&node.tags, TAG_ROLE_ADMIN))
            {
                UnboundAuthority::BoardWide
            } else if has_any_role_tag(&node.tags) {
                UnboundAuthority::Denied
            } else {
                self.committed_leads_authority(&caller).await?
            }
        } else {
            self.committed_leads_authority(&caller).await?
        };
        self.authority = Some(auth.clone());
        Ok((caller, auth))
    }

    async fn committed_leads_authority(
        &self,
        caller: &str,
    ) -> Result<UnboundAuthority, GoalSyncError> {
        let edges = if is_safe_query_value(caller) {
            read_edges(self.sf, &format!("edges?src={caller}&kind={EDGE_LEADS}"))
                .await
                .map_err(GoalSyncError::StateRead)?
        } else {
            read_edges(self.sf, &format!("edges?kind={EDGE_LEADS}"))
                .await
                .map_err(GoalSyncError::StateRead)?
                .into_iter()
                .filter(|e| e.src == caller)
                .collect()
        };
        let channels: BTreeSet<String> =
            edges.into_iter().filter_map(|e| canonical_leads_channel(&e.dst)).collect();
        if channels.is_empty() {
            Ok(UnboundAuthority::Denied)
        } else {
            Ok(UnboundAuthority::Channels(channels))
        }
    }

    async fn check_task(
        &mut self,
        id: &str,
        proj: &ProjectedNode,
        was_task: bool,
    ) -> Result<(), GoalSyncError> {
        let goal_field_changed =
            !was_task || proj.prev_body.get("goal_id") != proj.body.get("goal_id");
        let allow_field_changed =
            !was_task || proj.prev_body.get("allow_unbound") != proj.body.get("allow_unbound");

        if !was_task || proj.prev_body.get("goal_title") != proj.body.get("goal_title") {
            validate_optional_goal_text(id, &proj.body, "goal_title", true, MAX_GOAL_TITLE_CHARS)?;
        }
        if !was_task || proj.prev_body.get("goal_summary") != proj.body.get("goal_summary") {
            validate_optional_goal_text(
                id,
                &proj.body,
                "goal_summary",
                false,
                MAX_GOAL_SUMMARY_CHARS,
            )?;
        }

        let prev_directive =
            if was_task { parse_body_goal_directive(id, &proj.prev_body).ok().flatten() } else { None };
        let next_directive = match parse_body_goal_directive(id, &proj.body) {
            Ok(d) => d,
            Err(e) if goal_field_changed => return Err(e),
            Err(_) => None,
        };
        let prev_allow =
            if was_task { parse_body_allow_unbound(id, &proj.prev_body).unwrap_or(false) } else { false };
        let next_allow = match parse_body_allow_unbound(id, &proj.body) {
            Ok(b) => b,
            Err(e) if allow_field_changed => return Err(e),
            Err(_) => false,
        };

        let directive_changed = !was_task || prev_directive != next_directive;
        let allow_added = next_allow && (!was_task || !prev_allow);

        if directive_changed {
            if let Some(GoalDirective::Pin(ref gid)) = next_directive {
                self.require_live_goal(id, gid).await?;
            }
        }

        if allow_added || next_directive == Some(GoalDirective::None) {
            let prev_origin = if proj.existed {
                resolve_task_origin(
                    Some(&proj.owner),
                    &proj.prev_tags,
                    &proj.prev_body,
                    None,
                    true,
                    self.sf,
                )
                .await
                .map_err(GoalSyncError::StateRead)?
            } else {
                TaskOrigin::default()
            };
            let creator_hint = if proj.existed && !proj.owner.is_empty() {
                proj.owner.clone()
            } else {
                self.canonical_caller()?
            };
            let now_origin = resolve_task_origin(
                Some(&creator_hint),
                &proj.tags,
                &proj.body,
                Some(self.projected),
                true,
                self.sf,
            )
            .await
            .map_err(GoalSyncError::StateRead)?;
            let was_human = prev_origin.human;
            let now_human = is_human_principal(&proj.owner) || now_origin.human;

            // Require a `leads`-edge-only caller to own every channel associated with the task
            // (current, prior, and origin thread chain) so attaching to a cross-channel thread or
            // re-tagging a task cannot bypass channel-scoped authority.
            let mut required_channels = node_channels(&proj.tags, &proj.body);
            if proj.existed {
                required_channels.extend(node_channels(&proj.prev_tags, &proj.prev_body));
            }
            required_channels.extend(prev_origin.thread_channels);
            required_channels.extend(now_origin.thread_channels);

            if allow_added {
                let (caller, auth) = self.resolve_authority().await?;
                if !auth.allows(&required_channels) {
                    return Err(GoalSyncError::PermissionDenied {
                        caller,
                        task_id: id.to_string(),
                        detail: "allow_unbound requires a lead or board owner for the task's channel"
                            .into(),
                    });
                }
            }

            if next_directive == Some(GoalDirective::None) {
                let effective_human = was_human || now_human;
                let needs_check =
                    directive_changed || (!was_human && now_human) || (prev_allow && !next_allow);
                if effective_human && needs_check {
                    let (caller, auth) = self.resolve_authority().await?;
                    let allowed = auth.allows(&required_channels);
                    if !next_allow {
                        if !allowed {
                            return Err(GoalSyncError::PermissionDenied {
                                caller,
                                task_id: id.to_string(),
                                detail: "human-originated task cannot set goal_id='none' without lead/owner allow_unbound=true".into(),
                            });
                        }
                        return Err(GoalSyncError::UnboundHumanTask { task_id: id.to_string() });
                    }
                    if !allowed {
                        return Err(GoalSyncError::PermissionDenied {
                            caller,
                            task_id: id.to_string(),
                            detail: "allow_unbound on a human-originated task requires a lead or board owner for the task's channel".into(),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    async fn require_live_goal(&self, task_id: &str, goal_id: &str) -> Result<(), GoalSyncError> {
        if let Some(proj) = self.projected.get(goal_id) {
            if proj.deleted {
                return Err(GoalSyncError::GoalNotFound {
                    task_id: task_id.to_string(),
                    goal_id: goal_id.to_string(),
                });
            }
            if !has_tag(&proj.tags, TAG_GOAL) {
                return Err(GoalSyncError::NotAGoal {
                    task_id: task_id.to_string(),
                    goal_id: goal_id.to_string(),
                });
            }
            return Ok(());
        }
        let Some(node) = read_node(self.sf, goal_id)
            .await
            .map_err(GoalSyncError::StateRead)?
            .filter(|n| !n.deleted)
        else {
            return Err(GoalSyncError::GoalNotFound {
                task_id: task_id.to_string(),
                goal_id: goal_id.to_string(),
            });
        };
        if !has_tag(&node.tags, TAG_GOAL) {
            return Err(GoalSyncError::NotAGoal {
                task_id: task_id.to_string(),
                goal_id: goal_id.to_string(),
            });
        }
        Ok(())
    }
}

struct RecipientDirectory {
    online_ids: BTreeSet<String>,
    program_managers: Vec<Node>,
    leads: Vec<Node>,
    channel_leads: BTreeMap<String, Vec<String>>,
    deliverable_cache: BTreeMap<String, bool>,
}

impl RecipientDirectory {
    async fn load(sf: &StateFn) -> Result<Self, String> {
        let mut actors = read_nodes(
            sf,
            &format!("nodes?tags={TAG_ACTOR}&exclude_tags={TAG_OFFLINE}&limit={SWEEP_QUERY_LIMIT}"),
        )
        .await?;
        actors.retain(|n| {
            !crate::role_fork::is_fork_node(n)
                && crate::actor_bridge::watchdog::is_actor_node_wakeable(n)
                && !has_tag(&n.tags, TAG_OFFLINE)
        });
        actors.sort_by(|a, b| a.id.cmp(&b.id));

        let mut online_ids = BTreeSet::new();
        let mut program_managers = Vec::new();
        let mut leads = Vec::new();
        for a in actors {
            online_ids.insert(a.id.clone());
            if has_tag(&a.tags, TAG_ROLE_PROGRAM_MANAGER) {
                program_managers.push(a.clone());
            }
            if has_tag(&a.tags, TAG_ROLE_LEAD) {
                leads.push(a);
            }
        }

        let lead_edges = read_edges(sf, &format!("edges?kind={EDGE_LEADS}")).await?;
        let mut channel_leads: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for e in lead_edges {
            let Some(ch) = canonical_leads_channel(&e.dst) else {
                continue;
            };
            let Ok(actor) = canonical_actor_id(&e.src) else {
                continue;
            };
            let list = channel_leads.entry(ch).or_default();
            if !list.contains(&actor) {
                list.push(actor);
            }
        }
        for list in channel_leads.values_mut() {
            list.sort();
        }

        Ok(Self {
            online_ids,
            program_managers,
            leads,
            channel_leads,
            deliverable_cache: BTreeMap::new(),
        })
    }

    async fn is_deliverable(&mut self, actor_id: &str, sf: &StateFn) -> Result<bool, String> {
        if actor_id == STORE_PRINCIPAL {
            return Ok(false);
        }
        if self.online_ids.contains(actor_id) {
            return Ok(true);
        }
        if let Some(&cached) = self.deliverable_cache.get(actor_id) {
            return Ok(cached);
        }
        let ok = match read_node(sf, actor_id).await? {
            Some(n) if has_tag(&n.tags, TAG_ACTOR) => {
                !crate::role_fork::is_fork_node(&n)
                    && crate::actor_bridge::watchdog::is_actor_node_wakeable(&n)
            }
            Some(n) => !n.deleted && !has_tag(&n.tags, TAG_OFFLINE),
            // Missing/reaped `pm-<id>` shepherds fall back to `lead` so stale-goal nudges are never
            // dropped; other unregistered explicit owners / `leads` actors remain deliverable.
            None => !crate::goal_pm::is_pm_instance_principal(actor_id),
        };
        self.deliverable_cache.insert(actor_id.to_string(), ok);
        Ok(ok)
    }

    /// Resolves the nudge recipient in order: explicit `goal.body.owner` -> channel-tagged
    /// `role:program_manager` -> board `role:program_manager` -> channel `leads` edge ->
    /// channel-tagged `role:lead` -> board `role:lead`.
    async fn resolve_for_goal(
        &mut self,
        goal: &Node,
        sf: &StateFn,
    ) -> Result<Option<String>, String> {
        if let Some(raw_owner) = goal.body.get("owner").and_then(Value::as_str) {
            if let Some(trimmed) = opt_trimmed(Some(raw_owner)) {
                if let Ok(cid) = canonical_actor_id(&trimmed) {
                    if self.is_deliverable(&cid, sf).await? {
                        return Ok(Some(cid));
                    }
                }
            }
        }
        let ch = node_channel(&goal.tags, &goal.body);
        if let Some(pm) = pick_role_actor(&self.program_managers, ch.as_deref()) {
            return Ok(Some(pm));
        }
        if let Some(ref ch_name) = ch {
            if let Some(cands) = self.channel_leads.get(ch_name).cloned() {
                for cand in cands {
                    if self.is_deliverable(&cand, sf).await? {
                        return Ok(Some(cand));
                    }
                }
            }
        }
        Ok(pick_role_actor(&self.leads, ch.as_deref()))
    }
}

fn pick_role_actor(actors: &[Node], channel: Option<&str>) -> Option<String> {
    if let Some(ch) = channel {
        let ch_tag = format!("{TAG_CHANNEL_PREFIX}{ch}");
        if let Some(a) = actors.iter().find(|a| has_tag(&a.tags, &ch_tag)) {
            return Some(a.id.clone());
        }
    }
    actors.first().map(|a| a.id.clone())
}

// --- Capability tool: `goal_upsert` + graph/timeline queries ---

/// Arguments for the `goal_upsert` capability tool (creates or updates a `goal` `Node` and
/// optionally attaches/detaches `task --step_of--> node:<goal>` edges atomically via CAS).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalUpsertReq {
    /// Goal node ID (omit to allocate `goal-<N>` on create; required when updating).
    #[serde(default)]
    pub id: Option<String>,
    /// Goal title (required on create; single line, `<= 160` chars).
    #[serde(default)]
    #[schemars(length(max = 160))]
    pub title: Option<String>,
    /// Optional goal summary (`<= 1024` chars; pass `""` to clear on update).
    #[serde(default)]
    #[schemars(length(max = 1024))]
    pub summary: Option<String>,
    /// Goal status (defaults to `active` on create; preserved on update).
    #[serde(default)]
    pub status: Option<GoalStatus>,
    /// Optional owning `pm-task-<id>`, `program_manager`, or lead actor ID (pass `"pm:new"` or
    /// `"role:pm"` to assign a dedicated `agent:pm-task-<id>` shepherd, or `""` to clear).
    #[serde(default)]
    pub owner: Option<String>,
    /// Optional channel name (pass `""` to clear on update).
    #[serde(default)]
    pub channel: Option<String>,
    /// Optional topic tags (replaces topic tags on update; `goal`/`status:*`/`channel:*`/`wl:*` are managed).
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Existing `task` node IDs to attach via `task --step_of--> node:<goal>`.
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub add_steps: Vec<String>,
    /// Task node IDs whose `task --step_of--> node:<goal>` edge should be removed.
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub remove_steps: Vec<String>,
    /// Optional originating message ID; atomically records `<goal> --derived_from--> node:<id>` and
    /// derives `origin_thread_id` (sets primary origin only when absent on update).
    #[serde(default)]
    pub origin_message_id: Option<String>,
    /// Optional follow-up message IDs to attach via `<goal> --derived_from--> node:<id>` without
    /// overwriting primary `origin_message_id`.
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub add_origins: Vec<String>,
    /// Optional message IDs whose `<goal> --derived_from--> node:<id>` edge should be removed.
    #[serde(default, deserialize_with = "de_null_vec")]
    #[schemars(with = "Option<Vec<String>>")]
    pub remove_origins: Vec<String>,
    /// Optional CAS version precondition (`0` forces create-only; `> 0` requires `id`).
    #[serde(default)]
    pub expected_version: Option<u64>,
    /// When `true`, includes the goal's `StoreEvent` timeline in the returned outcome.
    #[serde(default)]
    pub include_timeline: bool,
    /// Optional canonical wait targets replacing all `waiting:*` tags on the goal
    /// (pass `[]` to clear; omitted preserves existing waits on update).
    #[serde(default)]
    pub waiting_on: Option<Vec<String>>,
    #[serde(default)]
    pub store: Option<String>,
}

/// Result returned by [`goal_upsert`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalOutcome {
    pub goal: Node,
    pub status: GoalStatus,
    pub created: bool,
    pub owner: Option<String>,
    pub channel: Option<String>,
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeline: Option<Vec<StoreEvent>>,
}

/// Creates or updates a plain `goal` `Node` and its `task --step_of--> node:<goal>` edges in a
/// single CAS-guarded `Store` commit (zero new `Store` tables, zero policy coupling).
pub fn goal_upsert(
    store: &Store,
    caller: &Caller,
    req: GoalUpsertReq,
) -> Result<GoalOutcome, CommitError> {
    let actor = workflow_caller(caller)?;
    let explicit_id = opt_trimmed(req.id.as_deref())
        .map(|s| validate_goal_id(&s).map_err(CommitError::Validation))
        .transpose()?;
    if explicit_id.is_none() && req.expected_version.is_some_and(|v| v > 0) {
        return Err(CommitError::Validation("expected_version > 0 requires goal id".into()));
    }

    let add_steps = parse_step_ids("add_steps", &req.add_steps)?;
    let remove_steps = parse_step_ids("remove_steps", &req.remove_steps)?;
    if let Some(dup) = add_steps.intersection(&remove_steps).next() {
        return Err(CommitError::Validation(format!(
            "step '{dup}' cannot appear in both add_steps and remove_steps"
        )));
    }
    for tid in &add_steps {
        let Some(node) = store.node_get(tid).map_err(CommitError::Backend)?.filter(|n| !n.deleted)
        else {
            return Err(CommitError::Validation(format!(
                "add_steps task '{tid}' does not exist or is deleted"
            )));
        };
        if !node.has_tag(TAG_TASK) {
            return Err(CommitError::Validation(format!(
                "add_steps node '{tid}' is not tagged '{TAG_TASK}'"
            )));
        }
    }

    let title_arg = req.title.as_deref().map(|t| validate_goal_title("title", t)).transpose()?;
    let summary_arg =
        req.summary.as_deref().map(|s| validate_goal_summary("summary", s)).transpose()?;
    let mut allocate_pm_owner = false;
    let owner_arg = req
        .owner
        .as_deref()
        .map(|o| {
            let t = o.trim();
            if t.is_empty() {
                Ok(None)
            } else if t == STORE_PRINCIPAL {
                Err(CommitError::Validation("owner cannot be reserved 'store' principal".into()))
            } else if crate::goal_pm::is_pm_owner_directive(t) {
                allocate_pm_owner = true;
                Ok(None)
            } else {
                parse_actor("owner", t).map(Some)
            }
        })
        .transpose()?;
    let channel_arg = Some(canonical_main_channel(req.channel.as_deref())?);
    let tags_arg = req.tags.as_deref().map(sanitize_caller_goal_tags).transpose()?;

    let existing = match explicit_id.as_deref() {
        Some(id) => store.node_get(id).map_err(CommitError::Backend)?.filter(|n| !n.deleted),
        None => None,
    };
    let migrated = store
        .node_get(crate::goal_sync_tasks::TASKS_MIGRATION_V1_NODE_ID)
        .map_err(CommitError::Backend)?
        .is_some_and(|n| !n.deleted);
    let delegate_to_tasks = match existing.as_ref() {
        Some(cur) => {
            cur.has_tag(TAG_TASK)
                && !cur.has_tag(TAG_GOAL)
                && (migrated || cur.has_tag(crate::goal_sync_tasks::TAG_TASK_CONTAINER))
        }
        None => migrated,
    };
    if delegate_to_tasks {
        return crate::goal_sync_tasks::goal_upsert_via_tasks(
            store,
            &actor,
            crate::goal_sync_tasks::TasksGoalUpsert {
                explicit_id,
                existing: existing.as_ref(),
                req: &req,
                add_steps: &add_steps,
                remove_steps: &remove_steps,
                title: title_arg,
                summary: summary_arg,
                owner: owner_arg,
                allocate_pm_owner,
                channel: channel_arg,
                tags: tags_arg,
            },
        );
    }
    if let Some(ref cur) = existing {
        if !cur.has_tag(TAG_GOAL) {
            return Err(CommitError::Validation(format!(
                "node '{}' exists and is not tagged '{TAG_GOAL}'",
                cur.id
            )));
        }
    }

    let now_ms = store.now_ms();
    let commit_caller = Caller::new(&actor);
    let created = existing.is_none();
    let origin_plan = plan_origin_mutation(
        store,
        existing.as_ref().map(|n| n.id.as_str()).or(explicit_id.as_deref()),
        existing.as_ref().and_then(|n| n.body.as_object()),
        req.origin_message_id.as_deref(),
        &req.add_origins,
        &req.remove_origins,
    )?;
    if !origin_plan.to_add.is_empty() || !origin_plan.to_remove.is_empty() {
        store.isolate_edge_kind(EDGE_KIND_DERIVED_FROM);
    }

    let (status, owner, channel, mut tags, body, node_owner) = match existing.as_ref() {
        Some(cur) => {
            let status = req.status.unwrap_or_else(|| effective_goal_status(&cur.tags, &cur.body));
            let title = match title_arg {
                Some(t) => t,
                None => cur
                    .body
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| cur.id.clone()),
            };
            let owner = if allocate_pm_owner {
                // Preserve an already-assigned distinct `pm-<id>` shepherd idempotently.
                crate::goal_pm::goal_declared_pm_owner(cur)
            } else {
                match owner_arg {
                    Some(v) => v,
                    None => cur
                        .body
                        .get("owner")
                        .and_then(Value::as_str)
                        .and_then(|s| opt_trimmed(Some(s)))
                        .filter(|s| s != STORE_PRINCIPAL)
                        .map(|s| parse_actor("owner", &s).unwrap_or(s)),
                }
            };
            let channel = channel_arg.or_else(|| Some(MAIN_CHANNEL.to_string()));
            let topic_tags = match tags_arg {
                Some(t) => t,
                None => cur.tags.iter().filter(|t| !is_managed_goal_tag(t)).cloned().collect(),
            };
            let preserved_wl: Vec<String> =
                cur.tags.iter().filter(|t| t.starts_with(TAG_PREFIX_WL)).cloned().collect();
            let tags = assemble_goal_tags(status, channel.as_deref(), topic_tags, preserved_wl)?;

            let mut obj = cur.body.as_object().cloned().unwrap_or_default();
            obj.insert("title".into(), json!(title));
            obj.insert("status".into(), json!(status.as_str()));
            obj.insert("updated_at_ms".into(), json!(now_ms));
            if let Some(sum) = summary_arg {
                if sum.is_empty() {
                    obj.remove("summary");
                } else {
                    obj.insert("summary".into(), json!(sum));
                }
            }
            match &owner {
                Some(o) => {
                    obj.insert("owner".into(), json!(o));
                }
                None => {
                    obj.remove("owner");
                }
            }
            match &channel {
                Some(ch) => {
                    obj.insert("channel".into(), json!(ch));
                }
                None => {
                    obj.remove("channel");
                }
            }
            if origin_plan.changed {
                apply_origin_plan_to_body(&mut obj, &origin_plan);
            }
            (status, owner, channel, tags, Value::Object(obj), cur.owner.clone())
        }
        None => {
            let title = title_arg.ok_or_else(|| {
                CommitError::Validation("title is required when creating a goal".into())
            })?;
            let status = req.status.unwrap_or_default();
            let owner = owner_arg.flatten();
            let channel = channel_arg;
            let tags = assemble_goal_tags(
                status,
                channel.as_deref(),
                tags_arg.unwrap_or_default(),
                Vec::new(),
            )?;
            let mut obj = Map::new();
            obj.insert("title".into(), json!(title));
            obj.insert("status".into(), json!(status.as_str()));
            obj.insert("created_by".into(), json!(actor));
            obj.insert("created_ms".into(), json!(now_ms));
            obj.insert("updated_at_ms".into(), json!(now_ms));
            if let Some(sum) = summary_arg.filter(|s| !s.is_empty()) {
                obj.insert("summary".into(), json!(sum));
            }
            if let Some(ref o) = owner {
                obj.insert("owner".into(), json!(o));
            }
            if let Some(ref ch) = channel {
                obj.insert("channel".into(), json!(ch));
            }
            apply_origin_plan_to_body(&mut obj, &origin_plan);
            (status, owner, channel, tags, Value::Object(obj), actor.clone())
        }
    };

    let explicit_waits = req
        .waiting_on
        .as_deref()
        .map(crate::waiting::parse_waiting_tags)
        .transpose()
        .map_err(CommitError::Validation)?;
    let cur_waits = existing
        .as_ref()
        .map(|n| crate::waiting::collect_waiting_tags(&n.tags))
        .unwrap_or_default();
    let is_terminal = crate::waiting::is_terminal_wait_status(status.as_str());
    let (desired_waits, wait_resolve_reason) = if is_terminal {
        (BTreeSet::new(), Some(crate::waiting::WAIT_REASON_CLOSED))
    } else if let Some(explicit) = explicit_waits {
        let reason = if explicit.is_empty() {
            crate::waiting::WAIT_REASON_CLEARED
        } else {
            crate::waiting::WAIT_REASON_REPLACED
        };
        (explicit, Some(reason))
    } else {
        (cur_waits.clone(), None)
    };
    let wait_delta = crate::waiting::WaitTagDelta::from_sets(&cur_waits, &desired_waits)
        .map_err(CommitError::Validation)?;
    let wait_tag_sources = match existing.as_ref() {
        Some(cur) if !wait_delta.removed.is_empty() => {
            crate::waiting::load_waiting_tag_sources(store, &cur.id)
        }
        _ => std::collections::BTreeMap::new(),
    };
    if let Some(cur) = existing.as_ref() {
        if req.waiting_on.is_some() && !is_terminal {
            crate::waiting::authorize_waiting_mutation(
                store,
                &actor,
                cur,
                &wait_delta,
                &wait_tag_sources,
            )
            .map_err(CommitError::PermissionDenied)?;
        }
    }
    let wait_fallback_requester = owner
        .clone()
        .or_else(|| existing.as_ref().and_then(crate::waiting::node_wait_requester))
        .or_else(|| Some(actor.clone()));
    let needs_trailing_wait_add =
        wait_delta.apply_to_put_node(&mut tags, "", &node_owner, &actor).is_some();
    tags = normalize_tags(&tags).map_err(CommitError::Validation)?;
    let prev_had_active_pm = crate::goal_pm::had_active_pm_owner(store, existing.as_ref());

    let resolve_owner_for_id = |gid: &str| -> Result<Option<String>, CommitError> {
        if allocate_pm_owner && owner.is_none() {
            crate::goal_pm::allocate_pm_actor_id(store, gid).map(Some).map_err(CommitError::Backend)
        } else {
            Ok(owner.clone())
        }
    };
    let build_ops = |gid: &str, cur_steps: &BTreeSet<String>, resolved_owner: Option<&str>| {
        let mut node_body = body.clone();
        if let Some(resolved_owner) = resolved_owner {
            if let Some(obj) = node_body.as_object_mut() {
                obj.insert("owner".into(), json!(resolved_owner));
            }
        }
        if let Some(obj) = node_body.as_object_mut() {
            crate::goal_pm::sync_pm_assigned_ms(obj, prev_had_active_pm, now_ms);
        }
        let mut ops = vec![CommitOp::PutNode {
            id: Some(gid.to_string()),
            tags: tags.clone(),
            owner: node_owner.clone(),
            body: node_body,
        }];
        if needs_trailing_wait_add {
            ops.push(CommitOp::AddTags {
                id: gid.to_string(),
                tags: wait_delta.added.clone(),
                actor: actor.clone(),
            });
        }
        let dst = Handle::Node(gid.to_string());
        for tid in &add_steps {
            if !cur_steps.contains(tid) {
                ops.push(CommitOp::PutEdge {
                    actor: actor.clone(),
                    src: tid.clone(),
                    dst: dst.clone(),
                    kind: Some(EDGE_KIND_STEP_OF.into()),
                });
            }
        }
        for tid in &remove_steps {
            if cur_steps.contains(tid) {
                ops.push(CommitOp::DeleteEdge {
                    actor: actor.clone(),
                    src: tid.clone(),
                    dst: dst.clone(),
                    kind: Some(EDGE_KIND_STEP_OF.into()),
                });
            }
        }
        append_origin_edge_ops(&mut ops, &actor, gid, &origin_plan);
        if !wait_delta.is_empty() {
            ops.extend(wait_delta.event_ops(&crate::waiting::WaitEventCtx {
                node_id: gid,
                actor: &actor,
                resolved_by: None,
                open_reason: None,
                resolve_reason: wait_resolve_reason,
                tag_sources: Some(&wait_tag_sources),
                fallback_requester: wait_fallback_requester.as_deref(),
                wake_via_lifecycle: false,
            }));
        }
        ops
    };

    let (goal_id, owner, res) = if let Some(id) = explicit_id {
        let cur_steps: BTreeSet<String> = if existing.is_some() {
            goal_steps(store, &id).map_err(CommitError::Backend)?.into_iter().collect()
        } else {
            BTreeSet::new()
        };
        let expected = req.expected_version.unwrap_or_else(|| existing.as_ref().map_or(0, |n| n.version));
        let mut pre = vec![Precondition::NodeVersion { id: id.clone(), expected }];
        let resolved_owner = resolve_owner_for_id(&id)?;
        let mut ops = build_ops(&id, &cur_steps, resolved_owner.as_deref());
        // Clear a matching `body.goal_id == id` pin on detached tasks so their stored directive
        // stays consistent with the removed `step_of` edge and a later explicit re-pin succeeds.
        if existing.is_some() {
            for tid in &remove_steps {
                if tid == &id {
                    continue;
                }
                let Some(task) =
                    store.node_get(tid).map_err(CommitError::Backend)?.filter(|n| !n.deleted)
                else {
                    continue;
                };
                if !task.has_tag(TAG_TASK) {
                    continue;
                }
                let matches_pin = task
                    .body
                    .get("goal_id")
                    .and_then(Value::as_str)
                    .is_some_and(|g| g.trim() == id);
                if matches_pin {
                    if let Some(mut obj) = task.body.as_object().cloned() {
                        obj.remove("goal_id");
                        pre.push(Precondition::NodeVersion {
                            id: task.id.clone(),
                            expected: task.version,
                        });
                        ops.push(CommitOp::PutNode {
                            id: Some(task.id),
                            tags: task.tags,
                            owner: task.owner,
                            body: Value::Object(obj),
                        });
                    }
                }
            }
        }
        let res =
            store.commit_as(&commit_caller, &pre, &ops).map_err(map_goal_sync_commit_error)?;
        (id, resolved_owner, res)
    } else if allocate_pm_owner {
        // Allocate a fresh `task-<N>` ID from `tasks:seq` so a newly spawned `pm-task-<N>`
        // shepherd matches its own node ID and never reuses an unrelated task's number.
        let empty_steps = BTreeSet::new();
        let mut attempts = 0usize;
        loop {
            let (id, seq_pre, seq_op) =
                crate::goal_sync_tasks::allocate_task_id_and_seq_op_in_store(store, &actor, now_ms)
                    .map_err(CommitError::Backend)?;
            let resolved_owner = resolve_owner_for_id(&id)?;
            let pre = [Precondition::NodeVersion { id: id.clone(), expected: 0 }, seq_pre];
            let mut ops = build_ops(&id, &empty_steps, resolved_owner.as_deref());
            ops.push(seq_op);
            match store.commit_as(&commit_caller, &pre, &ops) {
                Ok(res) => break (id, resolved_owner, res),
                Err(CommitError::PreconditionFailed(_)) if attempts < 64 => attempts += 1,
                Err(err) => return Err(map_goal_sync_commit_error(err)),
            }
        }
    } else {
        let existing_goals = store
            .node_query(NodeQuery {
                tags: vec![TAG_GOAL.into()],
                limit: Some(SWEEP_QUERY_LIMIT),
                ..Default::default()
            })
            .map_err(CommitError::Backend)?;
        let first = next_numbered_id("goal-", existing_goals.iter().map(|n| n.id.as_str()));
        let mut floor = first.strip_prefix("goal-").and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
        let empty_steps = BTreeSet::new();
        let mut attempts = 0usize;
        loop {
            let seq = next_free_numbered_seq(store, "goal-", floor)?;
            let id = format!("goal-{seq}");
            let pre = [Precondition::NodeVersion { id: id.clone(), expected: 0 }];
            let ops = build_ops(&id, &empty_steps, owner.as_deref());
            match store.commit_as(&commit_caller, &pre, &ops) {
                Ok(res) => break (id, owner.clone(), res),
                Err(CommitError::PreconditionFailed(_)) if attempts < 64 => {
                    attempts += 1;
                    floor = seq.saturating_add(1);
                }
                Err(err) => return Err(map_goal_sync_commit_error(err)),
            }
        }
    };

    let goal = res
        .nodes
        .into_iter()
        .rev()
        .find(|n| n.id == goal_id)
        .ok_or_else(|| CommitError::Backend("missing upserted goal node".into()))?;
    let steps = goal_steps(store, &goal_id).map_err(CommitError::Backend)?;
    let timeline = if req.include_timeline {
        Some(goal_timeline(store, &goal_id, 0, None).map_err(CommitError::Backend)?)
    } else {
        None
    };
    Ok(GoalOutcome {
        goal,
        status,
        created,
        owner,
        channel,
        steps,
        origin_message_id: origin_plan.primary_message_id,
        origin_thread_id: origin_plan.primary_thread_id,
        origins: origin_plan.final_origins,
        timeline,
    })
}

/// Lists sorted task IDs currently attached to `goal_id` via `task --subtask_of/step_of--> node:<goal_id>`.
pub fn goal_steps(store: &Store, goal_id: &str) -> Result<Vec<String>, String> {
    let gid = validate_id("goal_id", goal_id)?;
    let dst = Handle::Node(gid.to_string()).as_str();
    let mut out: BTreeSet<String> = BTreeSet::new();
    for kind in [crate::goal_sync_tasks::EDGE_KIND_SUBTASK_OF, EDGE_KIND_STEP_OF] {
        for e in store.edge_list_kind(None, Some(&dst), Some(kind))? {
            out.insert(e.src);
        }
    }
    Ok(out.into_iter().collect())
}

/// Queries a goal's chronological history directly from `StoreEvent`s (goal node mutations,
/// `step_of` edge additions/removals targeting `node:<goal_id>`, and `trace.goal_nudge` events).
pub fn goal_timeline(
    store: &Store,
    goal_id: &str,
    since_seq: u64,
    limit: Option<usize>,
) -> Result<Vec<StoreEvent>, String> {
    let gid = validate_id("goal_id", goal_id)?;
    if limit == Some(0) {
        return Ok(Vec::new());
    }
    let goal_handle = Handle::Node(gid.to_string()).as_str();
    let mut cursor = since_seq;
    let mut out = Vec::new();
    loop {
        let page = store.events_since(cursor, Some(TIMELINE_PAGE_SIZE))?;
        if page.is_empty() {
            break;
        }
        let fetched = page.len();
        let last_seq = page.last().map_or(cursor, |e| e.seq);
        for ev in page {
            if is_goal_timeline_event(&ev, gid, &goal_handle) {
                out.push(ev);
                if limit.is_some_and(|lim| out.len() >= lim) {
                    return Ok(out);
                }
            }
        }
        if fetched < TIMELINE_PAGE_SIZE || last_seq <= cursor {
            break;
        }
        cursor = last_seq;
    }
    Ok(out)
}

/// Pure filter selecting `StoreEvent`s belonging to `goal_id`'s timeline in input order.
pub fn goal_timeline_from_events(events: &[StoreEvent], goal_id: &str) -> Vec<StoreEvent> {
    let gid = goal_id.trim();
    if gid.is_empty() {
        return Vec::new();
    }
    let goal_handle = Handle::Node(gid.to_string()).as_str();
    events.iter().filter(|ev| is_goal_timeline_event(ev, gid, &goal_handle)).cloned().collect()
}

fn is_goal_timeline_event(ev: &StoreEvent, goal_id: &str, goal_handle: &str) -> bool {
    if ev.target == goal_id {
        return true;
    }
    if ev.kind == crate::goal_pm::EVENT_GOAL_PM_RECEIPT && ev.target == goal_handle {
        return true;
    }
    if ev.kind == StoreEventKind::EdgePut.as_str()
        || ev.kind == StoreEventKind::EdgeDeleted.as_str()
    {
        let matches_dst = ev.target == goal_handle
            || ev.payload.get("dst").and_then(Value::as_str) == Some(goal_handle);
        let matches_kind = matches!(
            ev.payload.get("kind").and_then(Value::as_str),
            Some(EDGE_KIND_STEP_OF) | Some(crate::goal_sync_tasks::EDGE_KIND_SUBTASK_OF)
        );
        return matches_dst && matches_kind;
    }
    false
}

/// Deterministic, collision-free goal node ID derived from an origin `task_id` so `goal_id = "new"`
/// and human-originated auto-binding are idempotent across `after_cursor` replay.
pub fn auto_goal_id(task_id: &str) -> String {
    let seg = sanitize_state_segment(task_id);
    let candidate = format!("goal-auto-{seg}");
    if candidate.len() <= MAX_NODE_ID_BYTES {
        candidate
    } else {
        // Disjoint prefix `goal-autoh-` keeps hashed IDs non-colliding with verbatim `goal-auto-`.
        format!("goal-autoh-{:032x}", fnv1a_128(task_id.trim().as_bytes()))
    }
}

fn pin_state_key(task_id: &str) -> String {
    let seg = sanitize_state_segment(task_id);
    let candidate = format!("{STATE_GOAL_SYNC_PIN_PREFIX}{seg}");
    if STORE_STATE_NODE_PREFIX.len() + candidate.len() <= MAX_NODE_ID_BYTES {
        candidate
    } else {
        // Disjoint prefix `swarm.goal_sync.pinh.` avoids colliding with `swarm.goal_sync.pin.*`.
        format!("{STATE_GOAL_SYNC_PIN_HASH_PREFIX}{:032x}", fnv1a_128(task_id.trim().as_bytes()))
    }
}

fn fnv1a_128(bytes: &[u8]) -> u128 {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for &b in bytes {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    hash
}

// --- Pure validation & helper functions ---

pub(crate) fn validate_goal_id(raw: &str) -> Result<String, String> {
    let id = validate_id("goal id", raw)?;
    if is_reserved_directive_id(id) {
        return Err(format!("goal id '{id}' is reserved (cannot be 'new' or 'none')"));
    }
    if RESERVED_ID_PREFIXES.iter().any(|p| id.starts_with(p)) {
        return Err(format!("goal id '{id}' cannot use reserved namespace prefix"));
    }
    if !is_safe_query_value(id) {
        return Err(format!(
            "goal id '{id}' contains disallowed control or query delimiter characters"
        ));
    }
    Ok(id.to_string())
}

fn is_reserved_directive_id(id: &str) -> bool {
    let t = id.trim();
    t.eq_ignore_ascii_case("new") || t.eq_ignore_ascii_case("none")
}

fn is_safe_query_value(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_control() || matches!(c, '&' | '=' | '?' | '%' | ','))
}

fn validate_goal_title(field: &str, raw: &str) -> Result<String, CommitError> {
    let clean = clean_single_line(field, raw)?;
    if clean.is_empty() {
        return Err(CommitError::Validation(format!("{field} must not be empty")));
    }
    if clean.chars().count() > MAX_GOAL_TITLE_CHARS {
        return Err(CommitError::Validation(format!(
            "{field} must be <= {MAX_GOAL_TITLE_CHARS} characters"
        )));
    }
    Ok(clean)
}

fn validate_goal_summary(field: &str, raw: &str) -> Result<String, CommitError> {
    let clean = clean_multiline(field, raw)?;
    if clean.chars().count() > MAX_GOAL_SUMMARY_CHARS {
        return Err(CommitError::Validation(format!(
            "{field} must be <= {MAX_GOAL_SUMMARY_CHARS} characters"
        )));
    }
    Ok(clean)
}

fn validate_optional_goal_text(
    subject: &str,
    body: &Value,
    field: &str,
    single_line: bool,
    max_chars: usize,
) -> Result<(), GoalSyncError> {
    let Some(val) = body.get(field).filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let Some(s) = val.as_str() else {
        return Err(GoalSyncError::InvalidGoalDirective {
            subject: subject.to_string(),
            detail: format!("{field} must be a string"),
        });
    };
    let clean = if single_line {
        clean_single_line(field, s)
    } else {
        clean_multiline(field, s)
    }
    .map_err(|e| GoalSyncError::InvalidGoalDirective {
        subject: subject.to_string(),
        detail: e.to_string(),
    })?;
    if clean.chars().count() > max_chars {
        return Err(GoalSyncError::InvalidGoalDirective {
            subject: subject.to_string(),
            detail: format!("{field} must be <= {max_chars} characters"),
        });
    }
    Ok(())
}

fn validate_goal_status(goal_id: &str, tags: &[String], body: &Value) -> Result<(), GoalSyncError> {
    let sts = status_tags(tags);
    if sts.len() > 1 {
        let joined: Vec<String> = sts.into_iter().map(|s| format!("status:{s}")).collect();
        return Err(GoalSyncError::InvalidGoalStatus {
            goal_id: goal_id.to_string(),
            detail: format!("conflicting status tags [{}]", joined.join(", ")),
        });
    }
    let tag_status = match sts.iter().next() {
        Some(s) => Some(GoalStatus::parse(s).ok_or_else(|| GoalSyncError::InvalidGoalStatus {
            goal_id: goal_id.to_string(),
            detail: format!(
                "unknown tag 'status:{s}' (expected active, waiting_on_human, shipped, or archived)"
            ),
        })?),
        None => None,
    };
    let body_status = match body.get("status").filter(|v| !v.is_null()) {
        Some(Value::String(s)) => {
            Some(GoalStatus::parse(s).ok_or_else(|| GoalSyncError::InvalidGoalStatus {
                goal_id: goal_id.to_string(),
                detail: format!(
                    "unknown body.status '{s}' (expected active, waiting_on_human, shipped, or archived)"
                ),
            })?)
        }
        Some(_) => {
            return Err(GoalSyncError::InvalidGoalStatus {
                goal_id: goal_id.to_string(),
                detail: "body.status must be a string".into(),
            });
        }
        None => None,
    };
    if let (Some(ts), Some(bs)) = (tag_status, body_status) {
        if ts != bs {
            return Err(GoalSyncError::InvalidGoalStatus {
                goal_id: goal_id.to_string(),
                detail: format!("tag '{}' conflicts with body.status '{}'", ts.tag(), bs.as_str()),
            });
        }
    }
    Ok(())
}

fn effective_goal_status(tags: &[String], body: &Value) -> GoalStatus {
    if let Some(s) = status_tags(tags).iter().find_map(|s| GoalStatus::parse(s)) {
        return s;
    }
    body.get("status")
        .and_then(Value::as_str)
        .and_then(GoalStatus::parse)
        .unwrap_or(GoalStatus::Active)
}

fn parse_body_goal_directive(
    subject: &str,
    body: &Value,
) -> Result<Option<GoalDirective>, GoalSyncError> {
    match body.get("goal_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => GoalDirective::parse(s).map(Some).map_err(|detail| {
            GoalSyncError::InvalidGoalDirective { subject: subject.to_string(), detail }
        }),
        Some(_) => Err(GoalSyncError::InvalidGoalDirective {
            subject: subject.to_string(),
            detail: "goal_id must be a string ('new', 'none', or a goal ID)".into(),
        }),
    }
}

fn parse_body_allow_unbound(subject: &str, body: &Value) -> Result<bool, GoalSyncError> {
    match body.get("allow_unbound") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(GoalSyncError::InvalidGoalDirective {
            subject: subject.to_string(),
            detail: "allow_unbound must be a boolean".into(),
        }),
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
    !has_any_role_tag(&node.tags)
}

fn has_any_role_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| {
        let trimmed = t.trim();
        trimmed.len() >= TAG_ROLE_PREFIX.len()
            && trimmed.is_char_boundary(TAG_ROLE_PREFIX.len())
            && trimmed[..TAG_ROLE_PREFIX.len()].eq_ignore_ascii_case(TAG_ROLE_PREFIX)
    })
}

fn is_human_authored_fields(owner: Option<&str>, body: &Value) -> bool {
    if owner.is_some_and(is_human_principal) {
        return true;
    }
    for key in ["created_by", "author", "requested_by"] {
        if body.get(key).and_then(Value::as_str).is_some_and(is_human_principal) {
            return true;
        }
    }
    if let Some(origin) = body.get("origin").and_then(Value::as_str) {
        let t = origin.trim();
        if t.eq_ignore_ascii_case("human") || is_human_principal(t) {
            return true;
        }
    }
    false
}

#[derive(Clone, Debug, Default)]
struct TaskOrigin {
    human: bool,
    thread_channels: BTreeSet<String>,
}

async fn resolve_task_origin(
    owner: Option<&str>,
    tags: &[String],
    body: &Value,
    projected: Option<&BTreeMap<String, ProjectedNode>>,
    collect_channels: bool,
    sf: &StateFn,
) -> Result<TaskOrigin, String> {
    let mut origin = TaskOrigin {
        human: has_tag(tags, TAG_ORIGIN_HUMAN)
            || has_tag(tags, TAG_HUMAN_ORIGINATED)
            || is_human_authored_fields(owner, body),
        thread_channels: BTreeSet::new(),
    };
    if origin.human && !collect_channels {
        return Ok(origin);
    }
    let starts: Vec<String> = ["origin_message_id", "origin_thread_id", "thread_id"]
        .into_iter()
        .filter_map(|k| {
            body.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .map(|s| s.strip_prefix("node:").unwrap_or(s).trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .collect();
    if starts.is_empty() {
        return Ok(origin);
    }
    // `reply_in_store` stores `thread_id` verbatim without flattening reply-to-reply chains, so
    // walk each ancestor chain with a cycle guard up to `MAX_THREAD_WALK_HOPS`.
    let mut visited = BTreeSet::new();
    for start in starts {
        let mut tid = start;
        for _ in 0..MAX_THREAD_WALK_HOPS {
            if !visited.insert(tid.clone()) {
                break;
            }
            let Some((t_owner, t_tags, t_body)) = lookup_node_meta(&tid, projected, sf).await?
            else {
                break;
            };
            if is_human_authored_fields(Some(&t_owner), &t_body) {
                origin.human = true;
            }
            if collect_channels {
                origin.thread_channels.extend(node_channels(&t_tags, &t_body));
            } else if origin.human {
                return Ok(origin);
            }
            let Some(parent) = t_body
                .get("thread_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !visited.contains(*s))
            else {
                break;
            };
            tid = parent.to_string();
        }
    }
    Ok(origin)
}

async fn lookup_node_meta(
    id: &str,
    projected: Option<&BTreeMap<String, ProjectedNode>>,
    sf: &StateFn,
) -> Result<Option<(String, Vec<String>, Value)>, String> {
    if let Some(proj) = projected.and_then(|m| m.get(id)) {
        if proj.deleted {
            return Ok(None);
        }
        return Ok(Some((proj.owner.clone(), proj.tags.clone(), proj.body.clone())));
    }
    Ok(read_node(sf, id).await?.filter(|n| !n.deleted).map(|n| (n.owner, n.tags, n.body)))
}

async fn read_task_step_edges(task_id: &str, sf: &StateFn) -> Result<Vec<Edge>, String> {
    if is_safe_query_value(task_id) {
        read_edges(sf, &format!("edges?src={task_id}&kind={EDGE_KIND_STEP_OF}")).await
    } else {
        Ok(read_edges(sf, &format!("edges?kind={EDGE_KIND_STEP_OF}"))
            .await?
            .into_iter()
            .filter(|e| e.src == task_id)
            .collect())
    }
}

fn payload_tag_list_contains(payload: &Value, field: &str, want: &str) -> bool {
    payload
        .get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|t| t.trim().eq_ignore_ascii_case(want))
}

/// Parses an exact canonical lowercase `node:channel:<name>` `leads` edge destination.
/// Non-channel destinations and non-canonical forms (whitespace, uppercase, `#`, duplicate prefix)
/// return `None`.
fn canonical_leads_channel(dst: &str) -> Option<String> {
    let raw_ch = dst.strip_prefix("node:channel:")?;
    let ch = parse_channel_name(raw_ch).ok()?;
    (raw_ch == ch).then_some(ch)
}

fn node_channels(tags: &[String], body: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for tag in tags {
        if let Some(rest) = tag.trim().strip_prefix(TAG_CHANNEL_PREFIX) {
            if let Ok(ch) = parse_channel_name(rest) {
                out.insert(ch);
            }
        }
    }
    if let Some(ch) = body.get("channel").and_then(Value::as_str).and_then(|s| parse_channel_name(s).ok()) {
        out.insert(ch);
    }
    out
}

fn node_channel(tags: &[String], body: &Value) -> Option<String> {
    for tag in tags {
        if let Some(rest) = tag.trim().strip_prefix(TAG_CHANNEL_PREFIX) {
            if let Ok(ch) = parse_channel_name(rest) {
                return Some(ch);
            }
        }
    }
    body.get("channel").and_then(Value::as_str).and_then(|s| parse_channel_name(s).ok())
}

fn build_auto_goal_node(task: &Node, now_ms: i64) -> Result<(Vec<String>, Value), String> {
    let title = task
        .body
        .get("goal_title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, MAX_GOAL_TITLE_CHARS))
        .or_else(|| {
            task.body
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(s, AUTO_GOAL_TITLE_CHARS))
        })
        .unwrap_or_else(|| truncate_chars(&task.id, AUTO_GOAL_TITLE_CHARS));

    let summary = task
        .body
        .get("goal_summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, MAX_GOAL_SUMMARY_CHARS))
        .or_else(|| {
            task.body
                .get("description")
                .and_then(Value::as_str)
                .and_then(|d| d.lines().map(str::trim).find(|l| !l.is_empty()))
                .map(|l| truncate_chars(l, AUTO_GOAL_SUMMARY_CHARS))
        });

    let channel = node_channel(&task.tags, &task.body);
    let mut tags = vec![TAG_GOAL.to_string(), GoalStatus::Active.tag().to_string()];
    if let Some(ref ch) = channel {
        tags.push(format!("{TAG_CHANNEL_PREFIX}{ch}"));
    }
    let tags = normalize_tags(&tags)?;

    let created_by = task
        .body
        .get("created_by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&task.owner);

    let mut obj = Map::new();
    obj.insert("title".into(), json!(title));
    obj.insert("status".into(), json!(GoalStatus::Active.as_str()));
    obj.insert("origin_task_id".into(), json!(task.id));
    obj.insert("created_by".into(), json!(created_by));
    obj.insert("created_ms".into(), json!(now_ms));
    obj.insert("updated_at_ms".into(), json!(now_ms));
    if let Some(sum) = summary {
        obj.insert("summary".into(), json!(sum));
    }
    if let Some(ch) = channel {
        obj.insert("channel".into(), json!(ch));
    }
    for key in ["origin_message_id", "origin_thread_id"] {
        if let Some(val) = task
            .body
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert(key.into(), json!(val));
        }
    }
    Ok((tags, Value::Object(obj)))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect::<String>().trim_end().to_string()
}

fn parse_step_ids(field: &str, raw: &[String]) -> Result<BTreeSet<String>, CommitError> {
    let mut out = BTreeSet::new();
    for item in raw {
        let id = validate_id(field, item).map_err(CommitError::Validation)?;
        out.insert(id.to_string());
    }
    Ok(out)
}

fn is_managed_goal_tag(tag: &str) -> bool {
    tag == TAG_GOAL
        || tag == "wl"
        || tag.starts_with(TAG_STATUS_PREFIX)
        || tag.starts_with(TAG_CHANNEL_PREFIX)
        || tag.starts_with(TAG_PREFIX_WL)
        || crate::waiting::is_waiting_tag(tag)
}

fn sanitize_caller_goal_tags(raw: &[String]) -> Result<Vec<String>, CommitError> {
    let mut set = BTreeSet::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if low == "wl" || low.starts_with(TAG_PREFIX_WL) {
            continue;
        }
        let norm = normalize_tag(trimmed).map_err(CommitError::Validation)?;
        if !is_managed_goal_tag(&norm) {
            set.insert(norm);
        }
    }
    Ok(set.into_iter().collect())
}

fn assemble_goal_tags(
    status: GoalStatus,
    channel: Option<&str>,
    topic_tags: Vec<String>,
    preserved_wl: Vec<String>,
) -> Result<Vec<String>, CommitError> {
    let mut tags = vec![TAG_GOAL.to_string(), status.tag().to_string()];
    if let Some(ch) = channel {
        tags.push(format!("{TAG_CHANNEL_PREFIX}{ch}"));
    }
    tags.extend(preserved_wl);
    tags.extend(topic_tags);
    normalize_tags(&tags).map_err(CommitError::Validation)
}
