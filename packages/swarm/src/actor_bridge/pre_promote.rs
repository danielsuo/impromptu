//! Pre-promote worker/agent state-save handler and durable Store checkpoint resume.
//!
//! Before a binary auto-promote restart cutover, the promoter emits a typed
//! [`EVENT_PRE_PROMOTE`] (`flywheel.pre_promote`) Store event targeting
//! [`TARGET_PRE_PROMOTE_DRAIN`] (`node:promote.drain`). Active standing agents and ephemeral
//! task workers subscribe strictly to that handle (outside `ctx.source`, so single-shot `run -p`
//! agents keep an empty background-source set and idle agents do zero polling or wakeups),
//! non-destructively snapshot their in-flight state into their own canonical
//! `state:agent:<id>:swarm.pre_promote_checkpoint` node, and atomically emit
//! [`EVENT_PRE_PROMOTE_ACK`] (`flywheel.pre_promote.ack`) targeting [`TARGET_PRE_PROMOTE_ACK`].
//!
//! Saving is intentionally non-destructive: detached pool children that survive a rolling restart
//! and agents running when a promotion later fails transiently continue working uninterrupted, and
//! a clean `turn.done` marks the saved checkpoint consumed while preserving its
//! `(batch_id, target_rev)` key for idempotency.

use crate::activity::{META_ACTIVE_NODE, META_ACTIVE_THREAD, META_ACTIVE_WAKE_SEQ};
use crate::actor_bridge::watchdog::ephemeral_for_tasks;
use crate::actors::{actor_get, canonical_actor_id, strip_agent_prefix, Actor};
use crate::checkpoint::{
    capture_dirty_files_with_timeout, capture_workspace_rev_with_timeout,
    extract_pending_change_id, extract_submitted_change_id, format_rehydration_brief,
    strip_shared_host_fields, summarize_tool_args, CheckpointIdentity, CheckpointPartition,
    PartitionedTracker, PauseCheckpoint, PauseCheckpointHandle, ShutdownReason, TrackerState,
    DEFAULT_DIRTY_SCAN_TIMEOUT,
};
use crate::role_fork::{is_fork_process_env, SideQuestionGuard};
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::redact::redact_secrets;
use impromptu_core::{lock_or_recover, Context, ForkHook, Func, Output};
use impromptu_core::state::{is_human_principal, is_store_principal};
use impromptu_core::state::{
    epoch_now_ms, Caller, CommitError, CommitOp, Handle, Node, Precondition, StoreEvent,
    StoreSubscription, WatchFilter,
};
use impromptu_core::agent::model::{push_turn_patch, read_turn_state};
use impromptu_core::agent::{Message, StatePatch};
use impromptu_core::tool::{ContextToolExt, TrustedConfig};
use crate::store_host::resolve_ctx_attached_backend;
use impromptu_core::state::{
    format_state_node_id, truncate_preview_chars, turn_store_scope_from_trusted,
    StoreBackend, StoreBackendExt, DEFAULT_STORE_ALIAS,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Wire schema version for pre-promote drain/ack events and persisted Store checkpoints.
pub const PRE_PROMOTE_SCHEMA_VERSION: u32 = 1;
/// Store event kind emitted right before a binary auto-promote restart cutover.
pub const EVENT_PRE_PROMOTE: &str = "flywheel.pre_promote";
/// Store event kind emitted by an agent once its pre-promote checkpoint is saved (or it is idle).
pub const EVENT_PRE_PROMOTE_ACK: &str = "flywheel.pre_promote.ack";
/// Bare `Handle::Node` identifier for pre-promote drain broadcasts.
pub const PRE_PROMOTE_DRAIN_NODE: &str = "promote.drain";
/// Bare `Handle::Node` identifier for pre-promote agent acknowledgements.
pub const PRE_PROMOTE_ACK_NODE: &str = "promote.ack";
/// Canonical Store event target for [`EVENT_PRE_PROMOTE`].
pub const TARGET_PRE_PROMOTE_DRAIN: &str = "node:promote.drain";
/// Canonical Store event target for [`EVENT_PRE_PROMOTE_ACK`].
pub const TARGET_PRE_PROMOTE_ACK: &str = "node:promote.ack";
/// Target prefix excluded from default turn-triggering `StoreWatcher` filters.
pub const PRE_PROMOTE_TARGET_PREFIX: &str = "node:promote.";
/// Per-actor Store state key (`state:agent:<id>:swarm.pre_promote_checkpoint`).
pub const STATE_PRE_PROMOTE_CHECKPOINT: &str = "swarm.pre_promote_checkpoint";
/// Prefix header on injected post-restart pre-promote checkpoint resume messages.
pub const PRE_PROMOTE_RESUME_PREFIX: &str = "[pre_promote_checkpoint]";

const TAG_STATE: &str = "state";
const MAX_RECENT_ACKED: usize = 8;
const MAX_IN_MEMORY_HANDLED: usize = 64;
const MAX_CAS_ATTEMPTS: usize = 4;
const MAX_ACTIVE_FORM_CHARS: usize = 200;
const MAX_SHORT_FIELD_CHARS: usize = 128;
const MAX_PATH_CHARS: usize = 512;
const MAX_STEPS_ITEMS: usize = 32;
const MAX_STEP_ITEM_CHARS: usize = 240;
const MAX_SUMMARY_CHARS: usize = 512;
const NARROW_EVENT_LOOKBACK: u64 = 16;
/// Covers the 500-event cross-process SQLite notification batch ceiling when a drain event sits
/// at the head of a coalesced batch.
const WIDE_EVENT_LOOKBACK: u64 = 512;
const EVENT_PAGE_LIMIT: usize = 256;

/// Runs after `swarm.pause_checkpoint.track` (`-200`) and before `agent-store-lifecycle` (`0`).
const PRE_PROMOTE_TRACK_PRIORITY: i32 = -150;
/// Runs strictly after `oop.tape` (`i32::MAX - 1`) so resume context appends after restored tape
/// history on `turn.start`.
const PRE_PROMOTE_RESUME_PRIORITY: i32 = i32::MAX;
const PRE_PROMOTE_HOOK_META_KEY: &str = "pre_promote_hook_id";

static NEXT_HOOK_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_INSTANCE_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_schema_version() -> u32 {
    PRE_PROMOTE_SCHEMA_VERSION
}

/// Typed payload for `flywheel.pre_promote` emitted before a binary restart cutover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrePromoteEvent {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub batch_id: u64,
    pub target_rev: u64,
    pub deadline_ms: i64,
    pub emitted_at_ms: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_agents: Vec<String>,
}

impl PrePromoteEvent {
    /// Validates a `PrePromoteEvent` at the Store event boundary.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != PRE_PROMOTE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported {EVENT_PRE_PROMOTE} schema_version {} (expected {PRE_PROMOTE_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.batch_id == 0 {
            return Err(format!("{EVENT_PRE_PROMOTE} batch_id must be > 0"));
        }
        if self.target_rev == 0 {
            return Err(format!("{EVENT_PRE_PROMOTE} target_rev must be > 0"));
        }
        if self.deadline_ms <= 0 {
            return Err(format!("{EVENT_PRE_PROMOTE} deadline_ms must be > 0"));
        }
        Ok(())
    }

    /// Parses and validates a raw JSON Store event payload into [`PrePromoteEvent`].
    pub fn parse(raw: &Value) -> Result<Self, String> {
        let ev: Self = serde_json::from_value(raw.clone())
            .map_err(|e| format!("invalid {EVENT_PRE_PROMOTE} payload: {e}"))?;
        ev.validate()?;
        Ok(ev)
    }

    pub fn key(&self) -> PrePromoteKey {
        PrePromoteKey { batch_id: self.batch_id, target_rev: self.target_rev }
    }
}

/// Readiness status reported by an agent in [`PrePromoteAckEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrePromoteAckStatus {
    CheckpointSaved,
    Idle,
}

/// Typed payload for `flywheel.pre_promote.ack` emitted after an agent handles a drain event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrePromoteAckEvent {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub batch_id: u64,
    pub target_rev: u64,
    pub agent_id: String,
    pub status: PrePromoteAckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_node_id: Option<String>,
    pub saved_at_ms: i64,
}

impl PrePromoteAckEvent {
    /// Validates a `PrePromoteAckEvent` at the Store event boundary.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != PRE_PROMOTE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported {EVENT_PRE_PROMOTE_ACK} schema_version {} (expected {PRE_PROMOTE_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.batch_id == 0 {
            return Err(format!("{EVENT_PRE_PROMOTE_ACK} batch_id must be > 0"));
        }
        if self.target_rev == 0 {
            return Err(format!("{EVENT_PRE_PROMOTE_ACK} target_rev must be > 0"));
        }
        if self.agent_id.trim().is_empty() {
            return Err(format!("{EVENT_PRE_PROMOTE_ACK} agent_id must not be empty"));
        }
        if self.status == PrePromoteAckStatus::CheckpointSaved
            && self.checkpoint_node_id.as_deref().is_none_or(|s| s.trim().is_empty())
        {
            return Err(format!(
                "{EVENT_PRE_PROMOTE_ACK} checkpoint_saved requires checkpoint_node_id"
            ));
        }
        Ok(())
    }

    /// Parses and validates a raw JSON Store event payload into [`PrePromoteAckEvent`].
    pub fn parse(raw: &Value) -> Result<Self, String> {
        let mut ev: Self = serde_json::from_value(raw.clone())
            .map_err(|e| format!("invalid {EVENT_PRE_PROMOTE_ACK} payload: {e}"))?;
        ev.validate()?;
        ev.agent_id = canonical_agent_id(&ev.agent_id)
            .ok_or_else(|| format!("{EVENT_PRE_PROMOTE_ACK} invalid agent_id '{}'", ev.agent_id))?;
        Ok(ev)
    }
}

/// Idempotency key for a single pre-promote drain round (distinct `target_rev`s during bisect
/// remain independent).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PrePromoteKey {
    pub batch_id: u64,
    pub target_rev: u64,
}

/// Durable pre-promote checkpoint persisted at `state:agent:<id>:swarm.pre_promote_checkpoint`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrePromoteCheckpoint {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub batch_id: u64,
    pub target_rev: u64,
    pub agent_id: String,
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_thread: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_wake_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_rev: Option<String>,
    pub resume_summary: String,
    pub checkpoint: PauseCheckpoint,
    pub saved_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_acked: Vec<PrePromoteKey>,
}

impl PrePromoteCheckpoint {
    pub fn key(&self) -> PrePromoteKey {
        PrePromoteKey { batch_id: self.batch_id, target_rev: self.target_rev }
    }

    pub fn has_acked(&self, key: PrePromoteKey) -> bool {
        self.key() == key || self.recent_acked.contains(&key)
    }

    pub fn is_consumed(&self) -> bool {
        self.consumed_at_ms.is_some()
    }
}

/// Outcome of handling a single [`PrePromoteEvent`] on an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrePromoteHandleOutcome {
    CheckpointSaved { node_id: String },
    AckedIdle,
    IgnoredExpired,
    IgnoredDuplicate,
    IgnoredInactive,
}

/// Configuration for [`install_pre_promote_handler`].
#[derive(Clone)]
pub struct PrePromoteConfig {
    pub store: Arc<dyn StoreBackend>,
    pub principal: String,
    pub role: String,
    pub scope_kind: Option<String>,
    pub scope_id: String,
    pub trace_id: String,
    pub session_id: Option<String>,
    pub workspace_id: Option<String>,
    pub pending_cl: Option<String>,
    pub dirty_scan_timeout: Duration,
    /// When `true`, subscribes to [`TARGET_PRE_PROMOTE_DRAIN`] on `app.start` (or first
    /// `turn.start`) outside `ctx.source`.
    pub listen_store: bool,
}

impl PrePromoteConfig {
    /// Builds a config for a Store-backed agent, seeding optional pool/workspace metadata from
    /// the current process environment.
    pub fn from_env(store: Arc<dyn StoreBackend>, principal: &str, role: Option<&str>) -> Self {
        let env_role = opt_trimmed(std::env::var("IMP_POOL_ROLE").ok().as_deref());
        let resolved_role = opt_trimmed(role)
            .or(env_role)
            .map_or_else(|| "agent".to_string(), |r| r.to_ascii_lowercase());
        Self {
            store,
            principal: strip_agent_prefix(principal).trim().to_string(),
            role: resolved_role,
            scope_kind: opt_trimmed(std::env::var("IMP_SCOPE_KIND").ok().as_deref()),
            scope_id: opt_trimmed(std::env::var("IMP_SCOPE_ID").ok().as_deref())
                .unwrap_or_default(),
            trace_id: opt_trimmed(std::env::var("IMP_POOL_TRACE_ID").ok().as_deref())
                .unwrap_or_default(),
            session_id: opt_trimmed(std::env::var("IMP_SESSION_ID").ok().as_deref()),
            workspace_id: opt_trimmed(std::env::var("IMP_WORKSPACE_ID").ok().as_deref()),
            pending_cl: opt_trimmed(std::env::var("IMP_PENDING_CL").ok().as_deref()),
            dirty_scan_timeout: DEFAULT_DIRTY_SCAN_TIMEOUT,
            listen_store: true,
        }
    }
}

fn canonical_agent_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("human:") || trimmed == "human" || trimmed == "store"
    {
        return None;
    }
    let bare = strip_agent_prefix(trimmed).trim();
    if bare.is_empty() {
        return None;
    }
    let id = canonical_actor_id(bare).ok()?;
    id.starts_with("agent:").then_some(id)
}

fn redact_bounded(raw: &str, max_chars: usize) -> String {
    truncate_preview_chars(&redact_secrets(raw), max_chars).0
}

fn push_recent_acked(prior: Option<&PrePromoteCheckpoint>, key: PrePromoteKey) -> Vec<PrePromoteKey> {
    let mut out = Vec::with_capacity(MAX_RECENT_ACKED);
    if let Some(prev) = prior {
        for &k in &prev.recent_acked {
            if k != key && !out.contains(&k) {
                out.push(k);
            }
        }
        let pk = prev.key();
        if pk != key && !out.contains(&pk) {
            out.push(pk);
        }
    }
    out.push(key);
    if out.len() > MAX_RECENT_ACKED {
        let drop_n = out.len() - MAX_RECENT_ACKED;
        out.drain(..drop_n);
    }
    out
}

/// Returns `(canonical_agent_id, state_node_id)` for an `agent:*` principal.
pub fn pre_promote_checkpoint_node_id(principal: &str) -> Option<(String, String)> {
    let owner = canonical_agent_id(principal)?;
    let id = format_state_node_id(&owner, STATE_PRE_PROMOTE_CHECKPOINT).ok()?;
    Some((owner, id))
}

fn read_checkpoint_node(
    store: &dyn StoreBackend,
    owner: &str,
    node_id: &str,
) -> Result<(u64, Option<PrePromoteCheckpoint>), String> {
    let Some(node) = store.node_get(node_id)? else {
        return Ok((0, None));
    };
    if node.deleted {
        return Ok((0, None));
    }
    let ver = node.version;
    if node.owner != owner {
        return Ok((ver, None));
    }
    match serde_json::from_value::<PrePromoteCheckpoint>(node.body) {
        Ok(rec) if rec.schema_version == PRE_PROMOTE_SCHEMA_VERSION && rec.agent_id == owner => {
            Ok((ver, Some(rec)))
        }
        Ok(_) | Err(_) => Ok((ver, None)),
    }
}

/// Loads the persisted [`PrePromoteCheckpoint`] for `principal`, if present and valid.
pub fn load_pre_promote_checkpoint(
    store: &dyn StoreBackend,
    principal: &str,
) -> Result<Option<PrePromoteCheckpoint>, String> {
    let Some((owner, node_id)) = pre_promote_checkpoint_node_id(principal) else {
        return Ok(None);
    };
    Ok(read_checkpoint_node(store, &owner, &node_id)?.1)
}

/// Loads the persisted [`PrePromoteCheckpoint`] for `principal` only when not yet consumed.
pub fn load_unconsumed_pre_promote_checkpoint(
    store: &dyn StoreBackend,
    principal: &str,
) -> Result<Option<PrePromoteCheckpoint>, String> {
    Ok(load_pre_promote_checkpoint(store, principal)?.filter(|r| !r.is_consumed()))
}

/// Marks `principal`'s persisted checkpoint for `key` as consumed while retaining its
/// `(batch_id, target_rev)` and `recent_acked` history for restart-safe idempotency.
pub fn mark_pre_promote_checkpoint_consumed(
    store: &dyn StoreBackend,
    principal: &str,
    key: PrePromoteKey,
) -> Result<bool, String> {
    let Some((owner, node_id)) = pre_promote_checkpoint_node_id(principal) else {
        return Ok(false);
    };
    let caller = Caller::new(strip_agent_prefix(&owner));
    for attempt in 0..MAX_CAS_ATTEMPTS {
        let (ver, Some(mut rec)) = read_checkpoint_node(store, &owner, &node_id)? else {
            return Ok(false);
        };
        if rec.key() != key || rec.is_consumed() {
            return Ok(false);
        }
        rec.consumed_at_ms = Some(store.now_ms());
        let body = serde_json::to_value(&rec)
            .map_err(|e| format!("serialize pre-promote checkpoint: {e}"))?;
        let res = store.commit_as(
            &caller,
            &[Precondition::NodeVersion { id: node_id.clone(), expected: ver }],
            &[CommitOp::PutNode {
                id: Some(node_id.clone()),
                tags: vec![TAG_STATE.to_string()],
                owner: owner.clone(),
                body,
            }],
        );
        match res {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) if attempt + 1 < MAX_CAS_ATTEMPTS => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(false)
}

#[derive(Clone, Debug, Default)]
struct StoreContextEnrichment {
    active_task_id: Option<String>,
    active_thread: Option<String>,
    active_node: Option<String>,
    active_wake_seq: Option<u64>,
}

fn enrich_from_store(
    ckpt: &mut PauseCheckpoint,
    actor: Option<&Actor>,
    task_node: Option<&Node>,
    active_task_id: Option<String>,
    allow_host_paths: bool,
) -> StoreContextEnrichment {
    let mut ctx = StoreContextEnrichment { active_task_id, ..Default::default() };
    if let Some(a) = actor {
        ctx.active_thread = opt_trimmed(a.meta.get(META_ACTIVE_THREAD).and_then(Value::as_str))
            .map(|s| redact_bounded(&s, MAX_SHORT_FIELD_CHARS));
        ctx.active_node = opt_trimmed(a.meta.get(META_ACTIVE_NODE).and_then(Value::as_str))
            .map(|s| redact_bounded(&s, MAX_SHORT_FIELD_CHARS));
        ctx.active_wake_seq =
            a.meta.get(META_ACTIVE_WAKE_SEQ).and_then(Value::as_u64).filter(|&s| s > 0);
        if ckpt.active_form.is_none() {
            ckpt.active_form = opt_trimmed(a.meta.get("active_form").and_then(Value::as_str))
                .map(|s| redact_bounded(&s, MAX_ACTIVE_FORM_CHARS));
        }
        if ckpt.workspace_id.is_none() {
            ckpt.workspace_id = opt_trimmed(a.meta.get("workspace_id").and_then(Value::as_str))
                .map(|s| redact_bounded(&s, MAX_SHORT_FIELD_CHARS));
        }
        if allow_host_paths && ckpt.cwd.is_none() {
            ckpt.cwd = opt_trimmed(a.meta.get("workspace_path").and_then(Value::as_str))
                .map(|s| redact_bounded(&s, MAX_PATH_CHARS));
        }
    }
    if let Some(task) = task_node.filter(|n| !n.deleted) {
        let body = &task.body;
        if ckpt.active_form.is_none() {
            ckpt.active_form = opt_trimmed(body.get("active_form").and_then(Value::as_str))
                .map(|s| redact_bounded(&s, MAX_ACTIVE_FORM_CHARS));
        }
        if ckpt.steps.is_empty() {
            if let Some(arr) = body.get("steps").and_then(Value::as_array) {
                ckpt.steps = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .take(MAX_STEPS_ITEMS)
                    .map(|s| redact_bounded(s, MAX_STEP_ITEM_CHARS))
                    .collect();
            }
        }
        if ckpt.workspace_id.is_none() {
            ckpt.workspace_id = opt_trimmed(body.get("workspace_id").and_then(Value::as_str))
                .map(|s| redact_bounded(&s, MAX_SHORT_FIELD_CHARS));
        }
        if allow_host_paths && ckpt.cwd.is_none() {
            ckpt.cwd = opt_trimmed(body.get("workspace_path").and_then(Value::as_str))
                .map(|s| redact_bounded(&s, MAX_PATH_CHARS));
        }
        if ckpt.pending_cl.is_none() && extract_submitted_change_id(body).is_none() {
            ckpt.pending_cl = extract_pending_change_id(body)
                .map(|s| redact_bounded(&s, MAX_SHORT_FIELD_CHARS));
        }
    }
    ctx
}

fn resolve_active_task_id(ckpt: &PauseCheckpoint, actor: Option<&Actor>) -> Option<String> {
    opt_trimmed(Some(ckpt.scope_id.as_str()))
        .or_else(|| actor.and_then(|a| opt_trimmed(a.working_on.as_deref())))
        .or_else(|| actor.and_then(|a| ephemeral_for_tasks(a).into_iter().next()))
        .map(|s| redact_bounded(&s, MAX_SHORT_FIELD_CHARS))
}

fn build_resume_summary(
    ckpt: &PauseCheckpoint,
    ctx: &StoreContextEnrichment,
    workspace_rev: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if let Some(ref tid) = ctx.active_task_id {
        parts.push(format!("task={tid}"));
    }
    parts.push(format!(
        "turn={} step={} phase={} (done: {} steps, {} tools)",
        ckpt.turn,
        ckpt.step,
        ckpt.phase.as_str(),
        ckpt.completed_steps_in_run,
        ckpt.completed_tool_calls_in_run
    ));
    if let Some(ref af) = ckpt.active_form {
        parts.push(format!("status={af}"));
    }
    if !ckpt.interrupted_tools.is_empty() {
        let names: Vec<&str> = ckpt.interrupted_tools.iter().map(|t| t.name.as_str()).collect();
        parts.push(format!("in_flight_tools=[{}]", names.join(", ")));
    }
    if let Some(ref ws) = ckpt.workspace_id {
        parts.push(format!("workspace={ws}"));
    }
    if let Some(rev) = workspace_rev {
        parts.push(format!("rev={rev}"));
    }
    if let Some(ref pending) = ckpt.pending_cl {
        parts.push(format!("pending_change={pending}"));
    }
    if let Some(ref files) = ckpt.dirty_files {
        let plus = if ckpt.dirty_files_truncated { "+" } else { "" };
        parts.push(format!("dirty_files={}{plus}", files.len()));
    }
    if let Some(ref th) = ctx.active_thread {
        parts.push(format!("thread={th}"));
    }
    if let Some(seq) = ctx.active_wake_seq {
        parts.push(format!("wake_seq={seq}"));
    }
    redact_bounded(&parts.join("; "), MAX_SUMMARY_CHARS)
}

/// Formats a concise post-restart resume brief from a persisted [`PrePromoteCheckpoint`].
pub fn format_pre_promote_resume_brief(rec: &PrePromoteCheckpoint) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{PRE_PROMOTE_RESUME_PREFIX} Saved before binary auto-promote (batch `{}`, target_rev `{}`, agent `{}`).",
        rec.batch_id, rec.target_rev, rec.agent_id
    );
    let _ = writeln!(out, "- Resume summary: {}", rec.resume_summary);
    if let Some(ref tid) = rec.active_task_id {
        let _ = writeln!(out, "- Active task: `{tid}`");
    }
    if let Some(ref rev) = rec.workspace_rev {
        let _ = writeln!(out, "- Workspace revision: `{rev}`");
    }
    if rec.active_thread.is_some() || rec.active_node.is_some() || rec.active_wake_seq.is_some() {
        let th = rec.active_thread.as_deref().unwrap_or("none");
        let node = rec.active_node.as_deref().unwrap_or("none");
        let wake = rec.active_wake_seq.map_or_else(|| "none".to_string(), |s| s.to_string());
        let _ = writeln!(out, "- Active wake context: thread=`{th}`, node=`{node}`, wake_seq=`{wake}`");
    }
    out.push_str(&format_rehydration_brief(&rec.checkpoint));
    out.trim_end().to_string()
}

fn serialize_ack_payload(ack: &PrePromoteAckEvent) -> Result<Value, String> {
    let mut payload =
        serde_json::to_value(ack).map_err(|e| format!("serialize pre-promote ack: {e}"))?;
    // `node:promote.ack` is a virtual target with no backing Store node; stamp explicit
    // unrestricted visibility so scoped-RPC readers can observe acks.
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("visibility".to_string(), json!([]));
    }
    Ok(payload)
}

fn commit_idle_ack(
    store: &dyn StoreBackend,
    owner: &str,
    node_id: &str,
    key: PrePromoteKey,
) -> Result<PrePromoteHandleOutcome, String> {
    let caller = Caller::new(strip_agent_prefix(owner));
    for attempt in 0..MAX_CAS_ATTEMPTS {
        let (ver, existing) = read_checkpoint_node(store, owner, node_id)?;
        if existing.as_ref().is_some_and(|r| r.has_acked(key)) {
            return Ok(PrePromoteHandleOutcome::IgnoredDuplicate);
        }
        let ack = PrePromoteAckEvent {
            schema_version: PRE_PROMOTE_SCHEMA_VERSION,
            batch_id: key.batch_id,
            target_rev: key.target_rev,
            agent_id: owner.to_string(),
            status: PrePromoteAckStatus::Idle,
            checkpoint_node_id: None,
            saved_at_ms: store.now_ms(),
        };
        let ack_payload = serialize_ack_payload(&ack)?;
        let mut ops = Vec::with_capacity(2);
        if let Some(mut prev) = existing {
            prev.recent_acked = push_recent_acked(Some(&prev), key);
            let body = serde_json::to_value(&prev)
                .map_err(|e| format!("serialize pre-promote checkpoint: {e}"))?;
            ops.push(CommitOp::PutNode {
                id: Some(node_id.to_string()),
                tags: vec![TAG_STATE.to_string()],
                owner: owner.to_string(),
                body,
            });
        }
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_PRE_PROMOTE_ACK.to_string(),
            actor: caller.principal.clone(),
            target: TARGET_PRE_PROMOTE_ACK.to_string(),
            payload: ack_payload,
        });
        match store.commit_as(
            &caller,
            &[Precondition::NodeVersion { id: node_id.to_string(), expected: ver }],
            &ops,
        ) {
            Ok(_) => return Ok(PrePromoteHandleOutcome::AckedIdle),
            Err(CommitError::PreconditionFailed(_)) if attempt + 1 < MAX_CAS_ATTEMPTS => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("pre-promote idle ack exceeded CAS retry limit".to_string())
}

fn commit_checkpoint_and_ack(
    store: &dyn StoreBackend,
    owner: &str,
    node_id: &str,
    mut record: PrePromoteCheckpoint,
) -> Result<PrePromoteHandleOutcome, String> {
    let key = record.key();
    let caller = Caller::new(strip_agent_prefix(owner));
    for attempt in 0..MAX_CAS_ATTEMPTS {
        let (ver, existing) = read_checkpoint_node(store, owner, node_id)?;
        if existing.as_ref().is_some_and(|r| r.has_acked(key)) {
            return Ok(PrePromoteHandleOutcome::IgnoredDuplicate);
        }
        let saved_at_ms = store.now_ms();
        record.saved_at_ms = saved_at_ms;
        if record.consumed_at_ms.is_some() {
            record.consumed_at_ms = Some(saved_at_ms);
        }
        record.recent_acked = push_recent_acked(existing.as_ref(), key);
        let body = serde_json::to_value(&record)
            .map_err(|e| format!("serialize pre-promote checkpoint: {e}"))?;
        let ack = PrePromoteAckEvent {
            schema_version: PRE_PROMOTE_SCHEMA_VERSION,
            batch_id: key.batch_id,
            target_rev: key.target_rev,
            agent_id: owner.to_string(),
            status: PrePromoteAckStatus::CheckpointSaved,
            checkpoint_node_id: Some(node_id.to_string()),
            saved_at_ms,
        };
        let ack_payload = serialize_ack_payload(&ack)?;
        let ops = [
            CommitOp::PutNode {
                id: Some(node_id.to_string()),
                tags: vec![TAG_STATE.to_string()],
                owner: owner.to_string(),
                body,
            },
            CommitOp::EmitEvent {
                kind: EVENT_PRE_PROMOTE_ACK.to_string(),
                actor: caller.principal.clone(),
                target: TARGET_PRE_PROMOTE_ACK.to_string(),
                payload: ack_payload,
            },
        ];
        match store.commit_as(
            &caller,
            &[Precondition::NodeVersion { id: node_id.to_string(), expected: ver }],
            &ops,
        ) {
            Ok(_) => {
                return Ok(PrePromoteHandleOutcome::CheckpointSaved {
                    node_id: node_id.to_string(),
                });
            }
            Err(CommitError::PreconditionFailed(_)) if attempt + 1 < MAX_CAS_ATTEMPTS => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("pre-promote checkpoint commit exceeded CAS retry limit".to_string())
}

fn is_authorized_drain_actor(actor: &str) -> bool {
    let trimmed = actor.trim();
    is_store_principal(trimmed) || is_human_principal(trimmed)
}

fn scan_event_range(
    store: &dyn StoreBackend,
    mut since: u64,
    through: u64,
    out: &mut Vec<StoreEvent>,
) -> Result<u64, String> {
    let mut max_seen = since;
    while since < through {
        let batch = store.events_since(since, Some(EVENT_PAGE_LIMIT))?;
        let Some(last_seq) = batch.last().map(|e| e.seq) else {
            break;
        };
        if last_seq <= since {
            break;
        }
        let batch_len = batch.len();
        for ev in batch {
            if ev.seq > max_seen {
                max_seen = ev.seq;
            }
            if ev.kind == EVENT_PRE_PROMOTE && ev.target == TARGET_PRE_PROMOTE_DRAIN {
                if is_authorized_drain_actor(&ev.actor) {
                    out.push(ev);
                } else {
                    eprintln!(
                        "[pre-promote] ignoring unauthorized {EVENT_PRE_PROMOTE} seq={} from actor {}",
                        ev.seq, ev.actor
                    );
                }
            }
        }
        since = last_seq;
        if batch_len < EVENT_PAGE_LIMIT {
            break;
        }
    }
    Ok(max_seen)
}

/// Reads `flywheel.pre_promote` events around a filtered notification's `[min_head, max_head]`
/// without scanning unrelated historical events accumulated since boot.
fn fetch_pre_promote_events_near(
    store: &dyn StoreBackend,
    cursor: u64,
    min_head: u64,
    max_head: u64,
) -> Result<(Vec<StoreEvent>, u64), String> {
    if max_head <= cursor {
        return Ok((Vec::new(), cursor));
    }
    let narrow_start = min_head.saturating_sub(NARROW_EVENT_LOOKBACK).max(cursor);
    let mut found = Vec::new();
    let mut max_seen = scan_event_range(store, narrow_start, max_head, &mut found)?;
    if found.is_empty() && narrow_start > cursor {
        let wide_start = min_head.saturating_sub(WIDE_EVENT_LOOKBACK).max(cursor);
        let mut earlier = Vec::new();
        let wide_seen = scan_event_range(store, wide_start, narrow_start, &mut earlier)?;
        max_seen = max_seen.max(wide_seen);
        found.extend(earlier);
    }
    found.retain(|ev| ev.seq > cursor);
    found.sort_by_key(|ev| ev.seq);
    found.dedup_by_key(|ev| ev.seq);
    Ok((found, cursor.max(max_seen)))
}

const MAX_RESUME_CHECKED_PARTITIONS: usize = 64;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum ActiveTurnScope {
    #[default]
    Idle,
    Bound(Option<CheckpointPartition>),
    Foreign,
}

#[derive(Default)]
struct DedupState {
    handled: BTreeSet<PrePromoteKey>,
    pending_consume: Option<(PrePromoteKey, Option<String>)>,
    saved_in_turn: Option<(PrePromoteKey, Option<String>)>,
    clean_completions: u64,
    resume_checked: BTreeSet<Option<String>>,
}

impl DedupState {
    fn record_handled(&mut self, key: PrePromoteKey) {
        self.handled.insert(key);
        while self.handled.len() > MAX_IN_MEMORY_HANDLED {
            if let Some(oldest) = self.handled.iter().next().copied() {
                self.handled.remove(&oldest);
            }
        }
    }

    fn seed_from_record(&mut self, rec: &PrePromoteCheckpoint) {
        for &k in &rec.recent_acked {
            self.record_handled(k);
        }
        self.record_handled(rec.key());
    }
}

struct PrePromoteInner {
    cfg: PrePromoteConfig,
    agent_id: String,
    node_id: String,
    instance_id: String,
    bound_alias: String,
    bound_shared: bool,
    pause_handle: Option<PauseCheckpointHandle>,
    tracker: Mutex<PartitionedTracker>,
    active_turn: Mutex<ActiveTurnScope>,
    dedup: Mutex<DedupState>,
    handle_lock: tokio::sync::Mutex<()>,
    bg_stop: Mutex<Option<CancellationToken>>,
    shut_down: AtomicBool,
}

impl Drop for PrePromoteInner {
    fn drop(&mut self) {
        self.stop_listener();
    }
}

impl PrePromoteInner {
    fn identity(&self) -> CheckpointIdentity<'_> {
        CheckpointIdentity {
            principal: &self.cfg.principal,
            role: &self.cfg.role,
            scope_kind: self.cfg.scope_kind.as_deref(),
            scope_id: &self.cfg.scope_id,
            trace_id: if self.cfg.trace_id.is_empty() {
                &self.instance_id
            } else {
                &self.cfg.trace_id
            },
            session_id: self.cfg.session_id.as_deref(),
        }
    }

    fn default_partition(&self) -> Option<CheckpointPartition> {
        if !self.bound_shared {
            return None;
        }
        CheckpointPartition::new(
            &self.bound_alias,
            TrustedConfig::TRUST_TIER_SHARED,
            TrustedConfig::DEFAULT_ACL_HASH,
        )
        .ok()
    }

    fn resolve_bound_turn_partition(
        &self,
        ctx: Option<&Context>,
    ) -> Option<Option<CheckpointPartition>> {
        let Some(c) = ctx else {
            return Some(self.default_partition());
        };
        let trusted = c.trusted();
        let part = CheckpointPartition::from_trusted(&trusted).ok()?;
        let scope = turn_store_scope_from_trusted(&trusted).ok()?;
        let origin_alias = match scope {
            Some(ref sc) => sc.origin_alias.clone(),
            None => super::trusted_primary_store(&trusted)
                .ok()?
                .map_or_else(|| self.bound_alias.clone(), |p| p.alias),
        };
        if origin_alias != self.bound_alias {
            return None;
        }
        if self.bound_shared {
            let acl = part
                .as_ref()
                .map_or(TrustedConfig::DEFAULT_ACL_HASH, |p| p.acl_hash.as_str());
            let clamped = CheckpointPartition::new(
                &self.bound_alias,
                TrustedConfig::TRUST_TIER_SHARED,
                acl,
            )
            .ok()?;
            return Some(Some(clamped));
        }
        Some(part)
    }

    fn record_matches_partition(
        &self,
        rec: &PrePromoteCheckpoint,
        part: Option<&CheckpointPartition>,
    ) -> bool {
        match rec.store_alias.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(alias) if alias != self.bound_alias => return false,
            None if self.bound_shared || part.is_some() => return false,
            _ => {}
        }
        if rec.partition_key.is_some()
            && rec.checkpoint.partition_key.is_some()
            && rec.partition_key != rec.checkpoint.partition_key
        {
            return false;
        }
        let rec_pk = rec.partition_key.as_deref().or(rec.checkpoint.partition_key.as_deref());
        let want_pk = part.map(CheckpointPartition::key);
        rec_pk == want_pk.as_deref()
    }

    fn snapshot_live_for(
        &self,
        part: Option<&CheckpointPartition>,
    ) -> (bool, PauseCheckpoint) {
        if let Some(ref ph) = self.pause_handle {
            return ph.snapshot_live_for_partition(part, ShutdownReason::GracefulShutdown);
        }
        let st = lock_or_recover(&self.tracker);
        st.snapshot_for(part, self.identity(), ShutdownReason::GracefulShutdown)
    }

    fn stop_listener(&self) {
        if let Some(tok) = lock_or_recover(&self.bg_stop).take() {
            tok.cancel();
        }
    }

    async fn arm_listener_once(self: &Arc<Self>) {
        if !self.cfg.listen_store || self.shut_down.load(Ordering::Acquire) {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let tok = {
            let mut slot = lock_or_recover(&self.bg_stop);
            if slot.is_some() {
                return;
            }
            let t = CancellationToken::new();
            *slot = Some(t.clone());
            t
        };
        let filter = WatchFilter::default().with_include_prefixes([PRE_PROMOTE_DRAIN_NODE]);
        let handle = Handle::Node(PRE_PROMOTE_DRAIN_NODE.to_string());
        let sub = self.cfg.store.subscribe_filtered(Some(&[handle]), &filter);
        let st = self.cfg.store.clone();
        let boot_head = match tokio::task::spawn_blocking(move || st.head_seq()).await {
            Ok(Ok(seq)) => seq,
            Ok(Err(err)) => {
                eprintln!("[pre-promote] head_seq failed for {}: {err}", self.agent_id);
                *lock_or_recover(&self.bg_stop) = None;
                return;
            }
            Err(err) => {
                eprintln!("[pre-promote] head_seq task failed for {}: {err}", self.agent_id);
                *lock_or_recover(&self.bg_stop) = None;
                return;
            }
        };
        if tok.is_cancelled() || self.shut_down.load(Ordering::Acquire) {
            return;
        }
        let weak = Arc::downgrade(self);
        let store = self.cfg.store.clone();
        let agent_id = self.agent_id.clone();
        tokio::spawn(run_pre_promote_listener(weak, store, agent_id, sub, boot_head, tok));
    }

    async fn handle_event(&self, ev: &PrePromoteEvent) -> Result<PrePromoteHandleOutcome, String> {
        ev.validate()?;
        let _guard = self.handle_lock.lock().await;
        let now_ms = self.cfg.store.now_ms();
        if now_ms > ev.deadline_ms {
            return Ok(PrePromoteHandleOutcome::IgnoredExpired);
        }
        let key = ev.key();
        let snap_clean = {
            let d = lock_or_recover(&self.dedup);
            if d.handled.contains(&key) {
                return Ok(PrePromoteHandleOutcome::IgnoredDuplicate);
            }
            d.clean_completions
        };
        let active_scope = lock_or_recover(&self.active_turn).clone();
        let (foreign_turn, target_part) = match active_scope {
            ActiveTurnScope::Foreign => (true, self.default_partition()),
            ActiveTurnScope::Bound(part) => (false, part),
            ActiveTurnScope::Idle => (false, self.default_partition()),
        };
        let is_shared =
            self.bound_shared || target_part.as_ref().is_some_and(CheckpointPartition::is_shared);
        let (in_turn, ckpt_seed) = if foreign_turn {
            (false, PauseCheckpoint::default())
        } else {
            self.snapshot_live_for(target_part.as_ref())
        };
        let targeted =
            ev.active_agents.iter().any(|a| canonical_agent_id(a).as_deref() == Some(&self.agent_id));

        let st = self.cfg.store.clone();
        let owner = self.agent_id.clone();
        let node_id = self.node_id.clone();
        let bare = self.cfg.principal.clone();
        let pre = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let (_, existing) = read_checkpoint_node(st.as_ref(), &owner, &node_id)?;
            if existing.as_ref().is_some_and(|r| r.has_acked(key)) {
                return Ok(Preflight::Duplicate(existing.map(Box::new)));
            }
            let actor = actor_get(st.as_ref(), &bare).ok().flatten();
            let is_active =
                !foreign_turn && (in_turn || actor.as_ref().is_some_and(Actor::is_turn_active));
            if !is_active && !targeted {
                return Ok(Preflight::Inactive);
            }
            if !is_active {
                let outcome = commit_idle_ack(st.as_ref(), &owner, &node_id, key)?;
                return Ok(Preflight::Done(outcome));
            }
            let mut ckpt = ckpt_seed;
            let active_task_id = resolve_active_task_id(&ckpt, actor.as_ref());
            let task_node =
                active_task_id.as_deref().and_then(|tid| st.node_get(tid).ok().flatten());
            let enrichment = enrich_from_store(
                &mut ckpt,
                actor.as_ref(),
                task_node.as_ref(),
                active_task_id,
                !is_shared,
            );
            Ok(Preflight::Active { ckpt: Box::new(ckpt), enrichment })
        })
        .await
        .map_err(|e| format!("pre-promote preflight task failed: {e}"))??;

        let (mut ckpt, enrichment) = match pre {
            Preflight::Duplicate(existing) => {
                let mut d = lock_or_recover(&self.dedup);
                if let Some(ref rec) = existing {
                    d.seed_from_record(rec);
                }
                d.record_handled(key);
                return Ok(PrePromoteHandleOutcome::IgnoredDuplicate);
            }
            Preflight::Inactive => return Ok(PrePromoteHandleOutcome::IgnoredInactive),
            Preflight::Done(outcome) => {
                lock_or_recover(&self.dedup).record_handled(key);
                return Ok(outcome);
            }
            Preflight::Active { ckpt, enrichment } => (*ckpt, enrichment),
        };

        let remaining_ms = ev.deadline_ms.saturating_sub(self.cfg.store.now_ms());
        let scan_budget = if remaining_ms <= 0 || self.cfg.dirty_scan_timeout.is_zero() {
            Duration::ZERO
        } else {
            let half_rem = Duration::from_millis((remaining_ms as u64 / 2).max(1));
            self.cfg.dirty_scan_timeout.min(half_rem)
        };
        let mut workspace_rev = None;
        if !is_shared && !scan_budget.is_zero() {
            if let Some(ref cwd) = ckpt.cwd {
                let cwd_path = Path::new(cwd);
                let ((dirty, truncated), rev) = tokio::join!(
                    capture_dirty_files_with_timeout(cwd_path, scan_budget),
                    capture_workspace_rev_with_timeout(cwd_path, scan_budget),
                );
                ckpt.dirty_files = dirty;
                ckpt.dirty_files_truncated = truncated;
                workspace_rev = rev;
            }
        }
        if let Some(ref part) = target_part {
            strip_shared_host_fields(&mut ckpt, part);
        } else if is_shared {
            ckpt.cwd = None;
            ckpt.tape_path = None;
            ckpt.dirty_files = None;
            ckpt.dirty_files_truncated = false;
        }
        let target_pk = target_part.as_ref().map(CheckpointPartition::key);

        let resume_summary = build_resume_summary(&ckpt, &enrichment, workspace_rev.as_deref());
        let completed_before_commit = lock_or_recover(&self.dedup).clean_completions != snap_clean;
        let record = PrePromoteCheckpoint {
            schema_version: PRE_PROMOTE_SCHEMA_VERSION,
            batch_id: key.batch_id,
            target_rev: key.target_rev,
            agent_id: self.agent_id.clone(),
            instance_id: self.instance_id.clone(),
            store_alias: Some(self.bound_alias.clone()),
            partition_key: target_pk.clone(),
            active_task_id: enrichment.active_task_id,
            active_thread: enrichment.active_thread,
            active_node: enrichment.active_node,
            active_wake_seq: enrichment.active_wake_seq,
            workspace_rev,
            resume_summary,
            checkpoint: ckpt,
            saved_at_ms: 0,
            consumed_at_ms: completed_before_commit.then_some(0),
            recent_acked: Vec::new(),
        };

        let st = self.cfg.store.clone();
        let owner = self.agent_id.clone();
        let node_id = self.node_id.clone();
        let outcome =
            tokio::task::spawn_blocking(move || commit_checkpoint_and_ack(st.as_ref(), &owner, &node_id, record))
                .await
                .map_err(|e| format!("pre-promote commit task failed: {e}"))??;
        let consume_now = {
            let mut d = lock_or_recover(&self.dedup);
            d.record_handled(key);
            if matches!(outcome, PrePromoteHandleOutcome::CheckpointSaved { .. })
                && !completed_before_commit
            {
                if d.clean_completions != snap_clean {
                    true
                } else {
                    d.saved_in_turn = Some((key, target_pk));
                    false
                }
            } else {
                false
            }
        };
        if consume_now {
            let st = self.cfg.store.clone();
            let owner = self.agent_id.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(err) = mark_pre_promote_checkpoint_consumed(st.as_ref(), &owner, key) {
                    eprintln!(
                        "[pre-promote] failed marking completed-turn checkpoint consumed for {owner}: {err}"
                    );
                }
            })
            .await;
        }
        Ok(outcome)
    }

    async fn maybe_inject_resume(&self, part: Option<&CheckpointPartition>) -> Output {
        let part_key = part.map(CheckpointPartition::key);
        {
            let mut d = lock_or_recover(&self.dedup);
            if !d.resume_checked.insert(part_key.clone()) {
                return Output::default();
            }
            while d.resume_checked.len() > MAX_RESUME_CHECKED_PARTITIONS {
                let victim = d
                    .resume_checked
                    .iter()
                    .find(|k| k.is_some() && *k != &part_key)
                    .cloned();
                if let Some(v) = victim {
                    d.resume_checked.remove(&v);
                } else {
                    break;
                }
            }
        }
        let st = self.cfg.store.clone();
        let owner = self.agent_id.clone();
        let loaded = tokio::task::spawn_blocking(move || load_pre_promote_checkpoint(st.as_ref(), &owner))
            .await;
        let mut rec = match loaded {
            Ok(Ok(Some(r))) => r,
            Ok(Ok(None)) => return Output::default(),
            Ok(Err(err)) => {
                eprintln!("[pre-promote] checkpoint lookup failed for {}: {err}", self.agent_id);
                return Output::default();
            }
            Err(err) => {
                eprintln!("[pre-promote] checkpoint lookup task failed for {}: {err}", self.agent_id);
                return Output::default();
            }
        };
        if !self.record_matches_partition(&rec, part) {
            lock_or_recover(&self.dedup).seed_from_record(&rec);
            return Output::default();
        }
        if let Some(p) = part {
            strip_shared_host_fields(&mut rec.checkpoint, p);
        }
        {
            let mut d = lock_or_recover(&self.dedup);
            d.seed_from_record(&rec);
            if rec.is_consumed() || rec.instance_id == self.instance_id {
                return Output::default();
            }
            d.pending_consume = Some((rec.key(), part_key));
        }
        push_turn_patch(
            Output::default(),
            StatePatch {
                append_messages: vec![Message::user(format_pre_promote_resume_brief(&rec))],
                ..Default::default()
            },
        )
    }

    async fn consume_after_clean_turn(&self, part: Option<&CheckpointPartition>) {
        let part_key = part.map(CheckpointPartition::key);
        let keys: Vec<PrePromoteKey> = {
            let mut d = lock_or_recover(&self.dedup);
            d.clean_completions = d.clean_completions.wrapping_add(1);
            let mut out = Vec::with_capacity(2);
            if d.pending_consume.as_ref().is_some_and(|(_, pk)| *pk == part_key) {
                if let Some((k, _)) = d.pending_consume.take() {
                    out.push(k);
                }
            }
            if d.saved_in_turn.as_ref().is_some_and(|(_, pk)| *pk == part_key) {
                if let Some((k, _)) = d.saved_in_turn.take() {
                    if !out.contains(&k) {
                        out.push(k);
                    }
                }
            }
            out
        };
        if keys.is_empty() {
            return;
        }
        let st = self.cfg.store.clone();
        let owner = self.agent_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for key in keys {
                if let Err(err) = mark_pre_promote_checkpoint_consumed(st.as_ref(), &owner, key) {
                    eprintln!("[pre-promote] failed marking checkpoint consumed for {owner}: {err}");
                }
            }
        })
        .await;
    }
}

enum Preflight {
    Duplicate(Option<Box<PrePromoteCheckpoint>>),
    Inactive,
    Done(PrePromoteHandleOutcome),
    Active { ckpt: Box<PauseCheckpoint>, enrichment: StoreContextEnrichment },
}

async fn run_pre_promote_listener(
    weak: Weak<PrePromoteInner>,
    store: Arc<dyn StoreBackend>,
    agent_id: String,
    mut sub: StoreSubscription,
    boot_head_seq: u64,
    stop: CancellationToken,
) {
    let mut cursor = boot_head_seq;
    loop {
        let first = tokio::select! {
            biased;
            () = stop.cancelled() => return,
            n = sub.recv() => match n {
                Some(n) => n,
                None => return,
            },
        };
        let mut min_head = first.head_seq;
        let mut max_head = first.head_seq;
        while let Some(more) = sub.try_recv() {
            min_head = min_head.min(more.head_seq);
            max_head = max_head.max(more.head_seq);
        }
        if max_head <= cursor {
            continue;
        }
        let st = store.clone();
        let fetched = tokio::task::spawn_blocking(move || {
            fetch_pre_promote_events_near(st.as_ref(), cursor, min_head, max_head)
        })
        .await;
        let (events, next_cursor) = match fetched {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => {
                eprintln!("[pre-promote] event read failed for {agent_id}: {err}");
                continue;
            }
            Err(err) => {
                eprintln!("[pre-promote] event read task failed for {agent_id}: {err}");
                continue;
            }
        };
        cursor = next_cursor;
        for raw_ev in events {
            if stop.is_cancelled() {
                return;
            }
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let parsed = match PrePromoteEvent::parse(&raw_ev.payload) {
                Ok(ev) => ev,
                Err(err) => {
                    eprintln!("[pre-promote] ignoring malformed event seq={}: {err}", raw_ev.seq);
                    continue;
                }
            };
            if let Err(err) = inner.handle_event(&parsed).await {
                eprintln!(
                    "[pre-promote] checkpoint save failed for {agent_id} (batch={}, rev={}): {err}",
                    parsed.batch_id, parsed.target_rev
                );
            }
        }
    }
}

/// Handle stored in `ctx.extensions` for driving or inspecting the agent's pre-promote handler.
#[derive(Clone)]
pub struct PrePromoteHandle {
    inner: Arc<PrePromoteInner>,
}

impl PrePromoteHandle {
    /// Handles a single [`PrePromoteEvent`] idempotently and returns the outcome.
    pub async fn handle_event(
        &self,
        ev: &PrePromoteEvent,
    ) -> Result<PrePromoteHandleOutcome, String> {
        self.inner.handle_event(ev).await
    }

    /// Stops the background Store subscription listener immediately.
    pub fn stop(&self) {
        self.inner.shut_down.store(true, Ordering::Release);
        self.inner.stop_listener();
    }

    pub fn checkpoint_node_id(&self) -> &str {
        &self.inner.node_id
    }

    pub fn instance_id(&self) -> &str {
        &self.inner.instance_id
    }
}

fn is_forked_child(ctx: Option<&Context>) -> bool {
    ctx.is_some_and(|c| c.trusted().contains_key("spawn_id"))
}

/// Installs the pre-promote checkpoint listener and post-restart resume hook on `ctx`.
///
/// Returns `None` when `cfg.principal` is not a valid `agent:*` principal.
pub fn install_pre_promote_handler(
    ctx: &mut Context,
    cfg: PrePromoteConfig,
) -> Option<PrePromoteHandle> {
    let (bound_alias, bound_shared) = match super::trusted_primary_store(&ctx.trusted()) {
        Ok(Some(pri)) => (pri.alias, !pri.personal),
        Ok(None) => {
            let alias = resolve_ctx_attached_backend(ctx, None)
                .map_or_else(|| DEFAULT_STORE_ALIAS.to_string(), |a| a.alias.clone());
            (alias, false)
        }
        Err(_) => return None,
    };
    install_pre_promote_handler_for_store(ctx, cfg, &bound_alias, bound_shared)
}

pub(super) fn install_pre_promote_handler_for_store(
    ctx: &mut Context,
    mut cfg: PrePromoteConfig,
    store_alias: &str,
    bound_shared: bool,
) -> Option<PrePromoteHandle> {
    let bound_alias = store_alias.trim().to_string();
    if !TrustedConfig::is_valid_store_alias(&bound_alias) {
        return None;
    }
    let (agent_id, node_id) = pre_promote_checkpoint_node_id(&cfg.principal)?;
    cfg.principal = strip_agent_prefix(&agent_id).to_string();
    let seq = NEXT_INSTANCE_SEQ.fetch_add(1, Ordering::Relaxed);
    let instance_id = format!("{}-{}-{seq}", std::process::id(), epoch_now_ms());
    let pause_handle = ctx.extensions.get::<PauseCheckpointHandle>().as_deref().cloned();
    let primary_tracker = if bound_shared {
        let part = CheckpointPartition::new(
            &bound_alias,
            TrustedConfig::TRUST_TIER_SHARED,
            TrustedConfig::DEFAULT_ACL_HASH,
        )
        .ok()?;
        TrackerState::new_partitioned(part)
    } else {
        TrackerState::with_seed(cfg.workspace_id.clone(), cfg.pending_cl.clone())
    };
    let tracker = PartitionedTracker::new(primary_tracker);
    let inner = Arc::new(PrePromoteInner {
        cfg,
        agent_id,
        node_id,
        instance_id,
        bound_alias,
        bound_shared,
        pause_handle,
        tracker: Mutex::new(tracker),
        active_turn: Mutex::new(ActiveTurnScope::Idle),
        dedup: Mutex::new(DedupState::default()),
        handle_lock: tokio::sync::Mutex::new(()),
        bg_stop: Mutex::new(None),
        shut_down: AtomicBool::new(false),
    });
    let hook_id = NEXT_HOOK_ID.fetch_add(1, Ordering::Relaxed);

    let track_inner = Arc::clone(&inner);
    let mut track_fn = Func::on(
        "swarm.pre_promote.track",
        [
            "app.start",
            "turn.start",
            "step.start",
            "step.done",
            "tool.call",
            "tool.done",
            "turn.done",
            "app.shutdown",
        ],
        move |inp, _| {
            let inner = Arc::clone(&track_inner);
            async move {
                let c = inp.ctx.as_deref();
                if is_forked_child(c) {
                    return Ok(Output::default());
                }
                let kind = inp.event.kind.as_str();
                let pl = &inp.event.payload;
                let track_local = inner.pause_handle.is_none();
                let bound_part = inner.resolve_bound_turn_partition(c);
                match kind {
                    "app.start" => {
                        if track_local {
                            if let Some(part) = bound_part {
                                lock_or_recover(&inner.tracker)
                                    .slot_mut(part.as_ref())
                                    .capture_tape_path(c);
                            }
                        }
                        inner.arm_listener_once().await;
                    }
                    "turn.start" => {
                        match bound_part {
                            Some(part) => {
                                *lock_or_recover(&inner.active_turn) =
                                    ActiveTurnScope::Bound(part.clone());
                                if track_local {
                                    lock_or_recover(&inner.tracker)
                                        .slot_mut(part.as_ref())
                                        .on_turn_start(pl, c);
                                }
                            }
                            None => {
                                *lock_or_recover(&inner.active_turn) = ActiveTurnScope::Foreign;
                            }
                        }
                        inner.arm_listener_once().await;
                    }
                    "step.start" if track_local => {
                        if let Some(part) = bound_part {
                            lock_or_recover(&inner.tracker)
                                .slot_mut(part.as_ref())
                                .on_step_start(pl, c);
                        }
                    }
                    "step.done" if track_local => {
                        if let Some(part) = bound_part {
                            lock_or_recover(&inner.tracker)
                                .slot_mut(part.as_ref())
                                .on_step_done(pl);
                        }
                    }
                    "tool.call" if track_local => {
                        if let Some(part) = bound_part {
                            let name = pl["name"].as_str().unwrap_or("").trim().to_string();
                            let in_turn = !name.is_empty()
                                && lock_or_recover(&inner.tracker)
                                    .slot(part.as_ref())
                                    .is_some_and(TrackerState::is_in_turn);
                            if in_turn {
                                let args = pl.get("args").unwrap_or(&Value::Null);
                                let summary = summarize_tool_args(args);
                                let raw_id = pl["id"].as_str().unwrap_or("").trim().to_string();
                                lock_or_recover(&inner.tracker).slot_mut(part.as_ref()).on_tool_call(
                                    &inner.cfg.scope_id,
                                    name,
                                    raw_id,
                                    args,
                                    summary,
                                );
                            }
                        }
                    }
                    "tool.done" if track_local => {
                        if let Some(part) = bound_part {
                            lock_or_recover(&inner.tracker)
                                .slot_mut(part.as_ref())
                                .on_tool_done(pl);
                        }
                    }
                    "turn.done" => match bound_part {
                        Some(part) => {
                            if track_local {
                                lock_or_recover(&inner.tracker)
                                    .slot_mut(part.as_ref())
                                    .clear_turn();
                            }
                            let mut active = lock_or_recover(&inner.active_turn);
                            if *active == ActiveTurnScope::Bound(part) {
                                *active = ActiveTurnScope::Idle;
                            }
                        }
                        None => {
                            let mut active = lock_or_recover(&inner.active_turn);
                            if *active == ActiveTurnScope::Foreign {
                                *active = ActiveTurnScope::Idle;
                            }
                        }
                    },
                    "app.shutdown" => {
                        inner.shut_down.store(true, Ordering::Release);
                        inner.stop_listener();
                    }
                    _ => {}
                }
                Ok(Output::default())
            }
        },
    )
    .with_priority(PRE_PROMOTE_TRACK_PRIORITY);
    track_fn.meta[PRE_PROMOTE_HOOK_META_KEY] = json!(hook_id);

    let resume_inner = Arc::clone(&inner);
    let mut resume_fn =
        Func::on("swarm.pre_promote.resume", ["turn.start", "turn.done"], move |inp, _| {
            let inner = Arc::clone(&resume_inner);
            async move {
                let c = inp.ctx.as_deref();
                if is_forked_child(c) || is_fork_process_env() {
                    return Ok(Output::default());
                }
                let Some(bound_part) = inner.resolve_bound_turn_partition(c) else {
                    return Ok(Output::default());
                };
                match inp.event.kind.as_str() {
                    "turn.start" => {
                        if SideQuestionGuard::active_for_ctx(c, &inner.cfg.principal).is_some() {
                            return Ok(Output::default());
                        }
                        Ok(inner.maybe_inject_resume(bound_part.as_ref()).await)
                    }
                    "turn.done" => {
                        let pl = &inp.event.payload;
                        let status = pl.get("status").and_then(Value::as_str).unwrap_or("");
                        let force_stop =
                            pl.get("force_stop").and_then(Value::as_bool) == Some(true);
                        let stopping = c.is_some_and(|ctx| {
                            ctx.cancel.is_cancelled()
                                || ctx.shutting_down
                                || read_turn_state(ctx).shutting_down
                        });
                        let pausing = c
                            .and_then(|ctx| ctx.extensions.get::<PauseCheckpointHandle>())
                            .is_some_and(|h| h.is_pausing());
                        if status == "completed" && !force_stop && !stopping && !pausing {
                            inner.consume_after_clean_turn(bound_part.as_ref()).await;
                        }
                        Ok(Output::default())
                    }
                    _ => Ok(Output::default()),
                }
            }
        })
        .with_priority(PRE_PROMOTE_RESUME_PRIORITY);
    resume_fn.meta[PRE_PROMOTE_HOOK_META_KEY] = json!(hook_id);

    struct PrePromoteForkIsolator(u64);
    impl ForkHook for PrePromoteForkIsolator {
        fn on_fork(&self, _parent: &Context, child: &mut Context) {
            child.funcs.retain(|f| {
                f.meta.get(PRE_PROMOTE_HOOK_META_KEY).and_then(Value::as_u64) != Some(self.0)
            });
            child.extensions.remove::<PrePromoteHandle>();
        }
    }

    let handle = PrePromoteHandle { inner };
    ctx.func(track_fn);
    ctx.func(resume_fn);
    ctx.on_fork(Arc::new(PrePromoteForkIsolator(hook_id)));
    ctx.extensions.insert(handle.clone());
    Some(handle)
}
