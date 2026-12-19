//! Opt-in native Impromptu `task` watcher & dispatcher (`TaskDispatcher`):
//! watches `task` nodes (`status:todo` / `status:approved`), enforces file-scope locks
//! (`PathLocks::patterns_overlap`: exclusive serialization on shared working trees, or
//! disjoint-first scheduling with `LockMode::Shared` across isolated `dev_workspace` sandboxes)
//! and WIP caps, spawns ephemeral workers inside isolated `dev` sandboxes
//! (`SpawnWorkspace` + `IMP_TIER=dev`), trips a circuit breaker on `>=2` consecutive failures,
//! and routes `status:approved` tasks through pluggable `:7701` canary verification before LKG
//! promotion (`status:done`).

use super::actor_bridge::{
    collect_active_locks, ephemeral_for_tasks, is_bound_task_retirable, is_ephemeral_agent,
    is_infra_node, is_owned_by_supervisor, is_paged_out_actor, is_terminal_node,
    is_workspace_dirty_err, is_workspace_not_found_err, live_store_parents,
    prune_agent_state_nodes, ActorBridge, EVENT_AGENT_RETIRED,
};
use crate::actors::{actor_delete, agent_list, canonical_actor_id, strip_agent_prefix};
use crate::edges::{
    dependency_pair, is_node_resolved_default, EDGE_KIND_BLOCKS, EDGE_KIND_CLAIMS,
    EDGE_KIND_DEPENDS_ON, TAG_PREFIX_WL_MODEL,
};
use crate::host_placement::HOST_PLACEMENT_NAME;
use crate::path_locks::{patterns_overlap, LockIndex, LockMode, STATE_LOCKS_INDEX};
use crate::process::now_epoch_ms;
use crate::spawn::{
    AgentSpawnArgs, AgentStopArgs, InprocForkMode, InprocOptions, SpawnHandle, SpawnWorkspace,
    INPROC_SCHEME,
};
use crate::store_util::{has_tag, sanitize_state_segment, status_of};
use async_trait::async_trait;
use impromptu_core::{lock_or_recover, EventQueue};
use impromptu_host::config::{resolve_role_and_swarm_models, try_load_config};
use impromptu_host::{ContextToolExt, FuncToolExt, ToolCall};
use impromptu_store::{
    format_state_node_id, normalize_tags, opt_trimmed_str, Caller, CommitError, CommitOp, Edge,
    Handle, Node, NodePutReq, NodeQuery, Precondition, Store, StoreEvent, STORE_PRINCIPAL,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

static NEXT_BOOT_SEQ: AtomicU64 = AtomicU64::new(1);

pub const TASK_DISPATCH_NAME: &str = "task_dispatch";
pub const GATE_TEMPFAIL_EXIT_CODE: i32 = 75;
pub const STATE_TASK_DISPATCH_STATE: &str = "swarm.task_dispatch.state";
pub const STATE_TASK_DISPATCH_PAUSE: &str = "swarm.task_dispatch.pause";

pub const EVENT_TASK_DISPATCHED: &str = "task.dispatched";
pub const EVENT_TASK_PROMOTED: &str = "task.promoted";
pub const EVENT_TASK_CIRCUIT_OPEN: &str = "task_dispatch.circuit_open";
pub const EVENT_TASK_DISPATCH_FAILED: &str = "task_dispatch.failed";
pub const EVENT_TASK_DISPATCH_PAUSE: &str = "task_dispatch.pause";
pub const EVENT_TASK_DISPATCH_RESUME: &str = "task_dispatch.resume";

pub const TAG_TASK: &str = "task";
pub const TAG_LOCK: &str = "lock";
const TAG_STATE: &str = "state";
const STATE_QUOTA_MARK_PREFIX: &str = "quota.mark.";
const STATE_QUOTA_CLEARED_PREFIX: &str = "quota.cleared.";
const EVENT_QUOTA_CLEARED: &str = "quota.cleared";
pub const TAG_STATUS_TODO: &str = "status:todo";
pub const TAG_STATUS_IN_PROGRESS: &str = "status:in_progress";
pub const TAG_STATUS_IN_REVIEW: &str = "status:in_review";
pub const TAG_STATUS_APPROVED: &str = "status:approved";
pub const TAG_STATUS_BLOCKED: &str = "status:blocked";
pub const TAG_STATUS_DONE: &str = "status:done";
pub const TAG_PARKED: &str = "parked";
pub const TAG_CIRCUIT_OPEN: &str = "circuit-open";
pub const TAG_MANUAL: &str = "manual";
/// Resolution marker for approved tasks explicitly verified to need no code change (0-diff).
pub const RESOLUTION_ALREADY_SHIPPED: &str = "already_shipped";
const TOOL_WORKSPACE_GC: &str = "workspace_gc";
const MAX_WORKSPACE_GC_PER_SWEEP: usize = 8;
const WORKSPACE_GC_COOLDOWN_MS: i64 = 600_000;

pub const DEFAULT_MAX_CONCURRENT_TASKS: usize = 2;
pub const DEFAULT_MAX_CONSECUTIVE_FAILURES: u32 = 2;
pub const DEFAULT_MAX_GLOBAL_CANARY_FAILURES: u32 = 2;
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 15;
pub const DEFAULT_LOCK_TTL_MS: i64 = 300_000;
pub const DEFAULT_CANARY_RETRY_BACKOFF_MS: i64 = 30_000;
pub const DEFAULT_GATE_CMD_TIMEOUT_SECS: u64 = 120;

fn default_max_concurrent_tasks() -> usize {
    DEFAULT_MAX_CONCURRENT_TASKS
}
fn default_max_consecutive_failures() -> u32 {
    DEFAULT_MAX_CONSECUTIVE_FAILURES
}
fn default_max_global_canary_failures() -> u32 {
    DEFAULT_MAX_GLOBAL_CANARY_FAILURES
}
fn default_poll_interval_secs() -> u64 {
    DEFAULT_POLL_INTERVAL_SECS
}
fn default_worker_role() -> String {
    "worker".into()
}
fn default_worker_scheme() -> String {
    "inproc".into()
}
fn default_dev_workspace() -> Option<SpawnWorkspace> {
    Some(SpawnWorkspace { backend: Some("tempdir".into()), fork: true, ..Default::default() })
}
fn default_lock_ttl_ms() -> i64 {
    DEFAULT_LOCK_TTL_MS
}
fn default_canary_retry_backoff_ms() -> i64 {
    DEFAULT_CANARY_RETRY_BACKOFF_MS
}
fn default_gate_cmd_timeout_secs() -> u64 {
    DEFAULT_GATE_CMD_TIMEOUT_SECS
}
fn default_escalation_target() -> String {
    "role:lead".into()
}
fn default_true() -> bool {
    true
}

/// Host-side configuration for [`TaskDispatcher`] (opt-in; `enabled` defaults to `false`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskDispatchConfig {
    pub enabled: bool,
    #[serde(default = "default_max_concurrent_tasks")]
    pub max_concurrent_tasks: usize,
    #[serde(default = "default_max_consecutive_failures")]
    pub max_consecutive_failures: u32,
    #[serde(default = "default_max_global_canary_failures")]
    pub max_global_canary_failures: u32,
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_worker_model: Option<String>,
    /// Deterministic tag -> model routing table consulted after `wl:model:<id>` / `body.model`
    /// and before `[roles.<default_worker_role>].model` and `default_worker_model`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_by_tag: BTreeMap<String, String>,
    /// Resolved `[roles.<default_worker_role>].model` loaded from the root config file
    /// (never serialized into `[swarm.task_dispatch]`).
    #[serde(skip)]
    pub role_worker_model: Option<String>,
    /// Resolved `[swarm].model` loaded from the root config file as fallback after
    /// `default_worker_model` (never serialized into `[swarm.task_dispatch]`).
    #[serde(skip)]
    pub swarm_model: Option<String>,
    /// Resolved `[models].default` loaded from the root config file as fallback after
    /// `[swarm].model` (never serialized into `[swarm.task_dispatch]`).
    #[serde(skip)]
    pub models_default_model: Option<String>,
    #[serde(default = "default_worker_role")]
    pub default_worker_role: String,
    #[serde(default = "default_worker_scheme")]
    pub worker_target_scheme: String,
    #[serde(default = "default_dev_workspace", skip_serializing_if = "Option::is_none")]
    pub dev_workspace: Option<SpawnWorkspace>,
    #[serde(default = "default_lock_ttl_ms")]
    pub lock_ttl_ms: i64,
    #[serde(default = "default_canary_retry_backoff_ms")]
    pub canary_retry_backoff_ms: i64,
    #[serde(default = "default_gate_cmd_timeout_secs")]
    pub gate_cmd_timeout_secs: u64,
    #[serde(default = "default_escalation_target")]
    pub escalation_target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatcher_principal: Option<String>,
    /// Optional command invoked before `canary_verify_cmd` to submit an approved task's
    /// `pending_cl` and emit a JSON [`SubmitReceipt`] (`{"submitted_cl": <u64>, ...}`) on stdout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit_cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canary_verify_cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lkg_promote_cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_cmd: Option<Vec<String>>,
    #[serde(default = "default_true")]
    pub require_review_approval: bool,
    /// When `true`, automatically resets a non-external-pause `circuit_open` breaker and unparks
    /// canary-blocked tasks whenever the supervisor binary or `promotion_rev` upgrades.
    #[serde(default)]
    pub auto_clear_circuit_on_upgrade: bool,
    /// Optional explicit promotion/build revision tag used with `auto_clear_circuit_on_upgrade`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promotion_rev: Option<String>,
}

impl Default for TaskDispatchConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_concurrent_tasks: DEFAULT_MAX_CONCURRENT_TASKS,
            max_consecutive_failures: DEFAULT_MAX_CONSECUTIVE_FAILURES,
            max_global_canary_failures: DEFAULT_MAX_GLOBAL_CANARY_FAILURES,
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            default_worker_model: None,
            model_by_tag: BTreeMap::new(),
            role_worker_model: None,
            swarm_model: None,
            models_default_model: None,
            default_worker_role: default_worker_role(),
            worker_target_scheme: default_worker_scheme(),
            dev_workspace: default_dev_workspace(),
            lock_ttl_ms: DEFAULT_LOCK_TTL_MS,
            canary_retry_backoff_ms: DEFAULT_CANARY_RETRY_BACKOFF_MS,
            gate_cmd_timeout_secs: DEFAULT_GATE_CMD_TIMEOUT_SECS,
            escalation_target: default_escalation_target(),
            dispatcher_principal: None,
            submit_cmd: None,
            canary_verify_cmd: None,
            lkg_promote_cmd: None,
            rollback_cmd: None,
            require_review_approval: true,
            auto_clear_circuit_on_upgrade: false,
            promotion_rev: None,
        }
    }
}

impl TaskDispatchConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_concurrent_tasks == 0 {
            return Err("task_dispatch.max_concurrent_tasks must be >= 1".into());
        }
        if self.max_consecutive_failures == 0 {
            return Err("task_dispatch.max_consecutive_failures must be >= 1".into());
        }
        if self.max_global_canary_failures == 0 {
            return Err("task_dispatch.max_global_canary_failures must be >= 1".into());
        }
        if self.gate_cmd_timeout_secs == 0 {
            return Err("task_dispatch.gate_cmd_timeout_secs must be >= 1".into());
        }
        if self.worker_target_scheme.trim().is_empty() {
            return Err("task_dispatch.worker_target_scheme must be non-empty".into());
        }
        if self.submit_cmd.as_ref().is_some_and(Vec::is_empty) {
            return Err("task_dispatch.submit_cmd must be non-empty when set".into());
        }
        let mut seen_tags = HashSet::new();
        for (raw_tag, raw_model) in &self.model_by_tag {
            let tag = raw_tag.trim().to_ascii_lowercase();
            if tag.is_empty() {
                return Err("task_dispatch.model_by_tag keys must be non-empty".into());
            }
            if raw_model.trim().is_empty() {
                return Err(format!(
                    "task_dispatch.model_by_tag['{raw_tag}'] must be a non-empty model id"
                ));
            }
            if !seen_tags.insert(tag.clone()) {
                return Err(format!(
                    "task_dispatch.model_by_tag contains duplicate tag '{tag}' (case-insensitive)"
                ));
            }
        }
        if self.enabled
            && self.worker_target_scheme.trim().eq_ignore_ascii_case("inproc")
            && self.dev_workspace.is_none()
        {
            return Err(
                "task_dispatch.dev_workspace must be configured for isolated dev sandbox execution when worker_target_scheme == 'inproc'"
                    .into(),
            );
        }
        Ok(())
    }

    /// Loads `[swarm.task_dispatch]` and `[roles.<default_worker_role>].model` from `config_path`,
    /// failing loudly on unknown fields or invalid values.
    pub fn from_config_path(config_path: Option<&Path>) -> Result<Self, String> {
        let Some(cp) = config_path.filter(|p| p.exists()) else {
            return Ok(Self::default());
        };
        let root: Value = try_load_config(cp)?;
        let mut parsed = match root.get("swarm").and_then(|s| s.get("task_dispatch")) {
            Some(td) => serde_json::from_value::<Self>(td.clone())
                .map_err(|e| format!("invalid [swarm.task_dispatch] in {}: {e}", cp.display()))?,
            None => Self::default(),
        };
        let (role_m, swarm_m) =
            resolve_role_and_swarm_models(&root, cp, Some(&parsed.default_worker_role))?;
        parsed.role_worker_model = role_m;
        parsed.swarm_model = swarm_m;
        parsed.models_default_model = resolve_models_default_from_root(&root);
        parsed.validate()?;
        Ok(parsed)
    }
}

fn resolve_models_default_from_root(root: &Value) -> Option<String> {
    opt_trimmed_str(root.get("models").and_then(|m| m.get("default")).and_then(Value::as_str))
        .map(str::to_string)
}

/// Result of submitting an approved task's `pending_cl` before canary verification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitReceipt {
    pub submitted_cl: u64,
    #[serde(default)]
    pub already_submitted: bool,
    #[serde(default)]
    pub summary: String,
}

/// Result of running `:7701` canary verification and LKG promotion for an approved task.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromotionReceipt {
    pub canary_passed: bool,
    pub promoted: bool,
    pub rolled_back: bool,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_cl: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_verified_cl: Option<u64>,
    #[serde(default)]
    pub details: Value,
}

/// Outcome error from [`CanaryPromotionGate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateError {
    /// Transient contention / lock-busy deferral (gate command exited `75` / `EX_TEMPFAIL`):
    /// task remains `status:approved` in retry backoff without incrementing failure budgets.
    TempFail(String),
    /// Per-task submit failure (merge conflict, presubmit failure, missing `pending_cl`, etc.):
    /// returns the task to `status:in_progress` preserving `pending_cl` (or parks it after
    /// `max_consecutive_failures`) without tripping the global canary circuit breaker.
    SubmitFailed(String),
    Fatal(String),
}

impl GateError {
    pub fn is_tempfail(&self) -> bool {
        matches!(self, Self::TempFail(_))
    }
}

impl fmt::Display for GateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TempFail(msg) | Self::SubmitFailed(msg) | Self::Fatal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for GateError {}

impl From<String> for GateError {
    fn from(msg: String) -> Self {
        Self::Fatal(msg)
    }
}

/// Pluggable gate invoked for `status:approved` tasks before advancing them to `status:done`.
#[async_trait]
pub trait CanaryPromotionGate: Send + Sync {
    /// Optional submit stage executed before [`Self::verify_and_promote`]. When it returns
    /// `Ok(Some(receipt))`, [`TaskDispatcher`] durably persists `submitted_cl` on the task node
    /// before invoking `verify_and_promote` and requires `dev_verified_cl >= submitted_cl`.
    async fn submit(&self, _task: &Node) -> Result<Option<SubmitReceipt>, GateError> {
        Ok(None)
    }

    async fn verify_and_promote(&self, task: &Node) -> Result<PromotionReceipt, GateError>;
}

/// Command-backed [`CanaryPromotionGate`] running optional `submit_cmd`, `canary_verify_cmd`,
/// `lkg_promote_cmd`, and optional `rollback_cmd` on failure.
#[derive(Clone, Debug, Default)]
pub struct CmdCanaryPromotionGate {
    pub submit_cmd: Option<Vec<String>>,
    pub canary_verify_cmd: Option<Vec<String>>,
    pub lkg_promote_cmd: Option<Vec<String>>,
    pub rollback_cmd: Option<Vec<String>>,
    pub timeout_secs: u64,
}

impl CmdCanaryPromotionGate {
    pub fn from_config(cfg: &TaskDispatchConfig) -> Self {
        Self {
            submit_cmd: cfg.submit_cmd.clone(),
            canary_verify_cmd: cfg.canary_verify_cmd.clone(),
            lkg_promote_cmd: cfg.lkg_promote_cmd.clone(),
            rollback_cmd: cfg.rollback_cmd.clone(),
            timeout_secs: cfg.gate_cmd_timeout_secs,
        }
    }
}

fn parse_positive_cl_str(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let digits = if trimmed.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("cl/")) {
        &trimmed[3..]
    } else {
        trimmed
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|&n| n > 0)
}

fn parse_positive_cl_value(val: &Value) -> Option<u64> {
    match val {
        Value::Number(n) => n.as_u64().filter(|&v| v > 0),
        Value::String(s) => parse_positive_cl_str(s),
        _ => None,
    }
}

fn task_pending_cl(body: &Value) -> Option<String> {
    match body.get("pending_cl")? {
        Value::String(s) => opt_trimmed_str(Some(s)).map(str::to_string),
        Value::Number(n) => n.as_u64().filter(|&v| v > 0).map(|v| v.to_string()),
        _ => None,
    }
}

fn task_submitted_cl(body: &Value) -> Option<u64> {
    body.get("submitted_cl").and_then(parse_positive_cl_value)
}

fn task_is_already_shipped(body: &Value) -> bool {
    body.get("resolution")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(RESOLUTION_ALREADY_SHIPPED))
}

fn task_needs_redispatch(body: &Value) -> bool {
    body.get("auto_dispatched").and_then(Value::as_bool) == Some(true)
        && body.get("needs_redispatch").and_then(Value::as_bool) == Some(true)
        && opt_trimmed_str(body.get("dispatched_worker").and_then(Value::as_str)).is_none()
}

fn parse_submit_receipt(stdout: &str) -> Result<SubmitReceipt, String> {
    let trimmed = stdout.trim();
    let val: Value = serde_json::from_str(trimmed).or_else(|first_err| {
        trimmed
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| l.starts_with('{') && l.ends_with('}'))
            .ok_or(first_err)
            .and_then(serde_json::from_str)
    }).map_err(|e| format!("expected JSON submit receipt on stdout: {e}"))?;
    let submitted_cl = val
        .get("submitted_cl")
        .and_then(parse_positive_cl_value)
        .ok_or_else(|| "submit receipt missing positive `submitted_cl`".to_string())?;
    let already_submitted =
        val.get("already_submitted").and_then(Value::as_bool).unwrap_or(false);
    let summary = val
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("submitted {submitted_cl}"));
    Ok(SubmitReceipt { submitted_cl, already_submitted, summary })
}

fn parse_dev_verified_cl(output: &str) -> Option<u64> {
    let trimmed = output.trim();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        for cand in [
            val.get("dev_verified_cl"),
            val.get("dev_verified_receipt").and_then(|r| r.get("build_cl")),
            val.get("dev_verified").and_then(|r| r.get("build_cl")),
            val.get("dev_verified").and_then(|r| r.get("cl")),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(cl) = parse_positive_cl_value(cand) {
                return Some(cl);
            }
        }
    }
    for marker in ["dev_verified=[cl=", "dev_verified="] {
        if let Some(idx) = trimmed.rfind(marker) {
            let rest = &trimmed[idx + marker.len()..];
            let token_end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ']' | ')' | ',' | ';'))
                .unwrap_or(rest.len());
            if let Some(cl) = parse_positive_cl_str(&rest[..token_end]) {
                return Some(cl);
            }
        }
    }
    None
}

fn set_or_remove_env(cmd: &mut tokio::process::Command, key: &str, val: Option<&str>) {
    match val.filter(|s| !s.is_empty()) {
        Some(v) => {
            cmd.env(key, v);
        }
        None => {
            cmd.env_remove(key);
        }
    }
}

async fn run_gate_cmd(
    argv: &[String],
    task: &Node,
    stage: &str,
    timeout_secs: u64,
) -> Result<String, GateError> {
    let Some((prog, args)) = argv.split_first() else {
        return Err(GateError::Fatal(format!("{stage} command cannot be empty")));
    };
    let task_json = serde_json::to_vec(task).unwrap_or_else(|_| b"{}".to_vec());
    let title = task.body.get("title").and_then(Value::as_str).unwrap_or("");
    let status = status_of(&task.tags, &task.body).unwrap_or_default();
    let pending_cl = task_pending_cl(&task.body);
    let submitted_cl = task_submitted_cl(&task.body).map(|c| c.to_string());
    let workspace_id = opt_trimmed_str(task.body.get("workspace_id").and_then(Value::as_str));
    let workspace_path = opt_trimmed_str(task.body.get("workspace_path").and_then(Value::as_str));
    let mut cmd = tokio::process::Command::new(prog);
    cmd.args(args)
        .env("IMP_TASK_ID", &task.id)
        .env("IMP_TASK_TITLE", title)
        .env("IMP_TASK_STATUS", status)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    set_or_remove_env(&mut cmd, "IMP_PENDING_CL", pending_cl.as_deref());
    set_or_remove_env(&mut cmd, "IMP_SUBMITTED_CL", submitted_cl.as_deref());
    set_or_remove_env(&mut cmd, "IMP_WORKSPACE_ID", workspace_id);
    set_or_remove_env(&mut cmd, "IMP_WORKSPACE_PATH", workspace_path);
    let mut child = cmd
        .spawn()
        .map_err(|e| GateError::Fatal(format!("{stage} failed to execute '{prog}': {e}")))?;
    let mut stdin = child.stdin.take();
    let dur = Duration::from_secs(timeout_secs.max(1));
    let output = tokio::time::timeout(dur, async {
        let write_fut = async {
            if let Some(mut s) = stdin.take() {
                let _ = s.write_all(&task_json).await;
                let _ = s.shutdown().await;
            }
        };
        let (_, res) = tokio::join!(write_fut, child.wait_with_output());
        res
    })
    .await
    .map_err(|_| GateError::TempFail(format!("{stage} timed out after {}s", dur.as_secs())))?
    .map_err(|e| GateError::Fatal(format!("{stage} failed waiting for '{prog}': {e}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !output.status.success() {
        let detail = if stderr.is_empty() { stdout } else { stderr };
        if output.status.code() == Some(GATE_TEMPFAIL_EXIT_CODE) {
            return Err(GateError::TempFail(format!(
                "{stage} deferred (exit {GATE_TEMPFAIL_EXIT_CODE}): {detail}"
            )));
        }
        return Err(GateError::Fatal(format!(
            "{stage} exited with {:?}: {detail}",
            output.status.code(),
        )));
    }
    Ok(if stdout.is_empty() { format!("{stage} ok") } else { stdout })
}

#[async_trait]
impl CanaryPromotionGate for CmdCanaryPromotionGate {
    async fn submit(&self, task: &Node) -> Result<Option<SubmitReceipt>, GateError> {
        let Some(cmd) = self.submit_cmd.as_ref() else {
            return Ok(None);
        };
        if let Some(submitted_cl) = task_submitted_cl(&task.body) {
            return Ok(Some(SubmitReceipt {
                submitted_cl,
                already_submitted: true,
                summary: format!("reusing verified submitted_cl {submitted_cl}"),
            }));
        }
        if task_pending_cl(&task.body).is_none() {
            return Err(GateError::SubmitFailed(format!(
                "missing pending_cl on approved task '{}' (set pending_cl via task_update, or resolution=\"{RESOLUTION_ALREADY_SHIPPED}\" if verified 0-diff)",
                task.id
            )));
        }
        let timeout_secs =
            if self.timeout_secs == 0 { DEFAULT_GATE_CMD_TIMEOUT_SECS } else { self.timeout_secs };
        let out = match run_gate_cmd(cmd, task, "submit", timeout_secs).await {
            Ok(out) => out,
            Err(GateError::TempFail(msg)) => return Err(GateError::TempFail(msg)),
            Err(GateError::Fatal(msg) | GateError::SubmitFailed(msg)) => {
                return Err(GateError::SubmitFailed(msg));
            }
        };
        parse_submit_receipt(&out)
            .map(Some)
            .map_err(|e| GateError::SubmitFailed(format!("submit returned invalid receipt: {e}")))
    }

    async fn verify_and_promote(&self, task: &Node) -> Result<PromotionReceipt, GateError> {
        let timeout_secs =
            if self.timeout_secs == 0 { DEFAULT_GATE_CMD_TIMEOUT_SECS } else { self.timeout_secs };
        let canary_executed = self.canary_verify_cmd.is_some();
        let canary_summary = match self.canary_verify_cmd.as_ref() {
            Some(cmd) => run_gate_cmd(cmd, task, "canary_verify", timeout_secs).await?,
            None => "canary check skipped (no canary_verify_cmd configured)".into(),
        };
        let promote_executed = self.lkg_promote_cmd.is_some();
        let promote_summary = match self.lkg_promote_cmd.as_ref() {
            Some(cmd) => match run_gate_cmd(cmd, task, "lkg_promote", timeout_secs).await {
                Ok(out) => out,
                Err(GateError::TempFail(msg)) => return Err(GateError::TempFail(msg)),
                Err(GateError::Fatal(promote_err) | GateError::SubmitFailed(promote_err)) => {
                    let rb_note = if let Some(rb) = self.rollback_cmd.as_ref() {
                        match run_gate_cmd(rb, task, "lkg_rollback", timeout_secs).await {
                            Ok(msg) => format!("; rollback ok: {msg}"),
                            Err(rb_err) => format!("; rollback error: {rb_err}"),
                        }
                    } else {
                        String::new()
                    };
                    return Err(GateError::Fatal(format!("{promote_err}{rb_note}")));
                }
            },
            None => "lkg promotion skipped (no lkg_promote_cmd configured)".into(),
        };
        let submitted_cl = task_submitted_cl(&task.body);
        let dev_verified_cl = if promote_executed {
            parse_dev_verified_cl(&promote_summary)
        } else {
            parse_dev_verified_cl(&canary_summary)
        };
        Ok(PromotionReceipt {
            canary_passed: canary_executed,
            promoted: promote_executed,
            rolled_back: false,
            summary: format!("{canary_summary}; {promote_summary}"),
            submitted_cl,
            dev_verified_cl,
            details: json!({
                "canary": canary_summary,
                "canary_executed": canary_executed,
                "promote": promote_summary,
                "promote_executed": promote_executed,
            }),
        })
    }
}

/// Persistent per-task failure/circuit-breaker bookkeeping stored at `STATE_TASK_DISPATCH_STATE`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDispatchRecord {
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default)]
    pub dispatch_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_worker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dispatched_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_workspace_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prior_workspace_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub gc_cleaned_workspaces: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_cl: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_cl: Option<u64>,
    #[serde(default)]
    pub parked: bool,
}

impl TaskDispatchRecord {
    fn record_workspace(&mut self, ws_id: Option<&str>, ws_path: Option<&str>) {
        if let Some(id) = opt_trimmed_str(ws_id) {
            self.last_workspace_id = Some(id.to_string());
            self.gc_cleaned_workspaces.remove(id);
            if !self.prior_workspace_ids.iter().any(|existing| existing == id) {
                self.prior_workspace_ids.push(id.to_string());
            }
        }
        if let Some(path) = opt_trimmed_str(ws_path) {
            self.last_workspace_path = Some(path.to_string());
        }
    }

    fn sync_from_task_body(&mut self, body: &Value) {
        if let Some(sub) = task_submitted_cl(body) {
            self.submitted_cl = Some(sub);
            self.pending_cl = None;
        } else if let Some(pending) = task_pending_cl(body) {
            self.pending_cl = Some(pending);
        } else if task_is_already_shipped(body) {
            self.pending_cl = None;
        }
        self.record_workspace(
            body.get("workspace_id").and_then(Value::as_str),
            body.get("workspace_path").and_then(Value::as_str),
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchLedger {
    #[serde(default)]
    pub tasks: BTreeMap<String, TaskDispatchRecord>,
    #[serde(default)]
    pub global_canary_failures: u32,
    #[serde(default)]
    pub circuit_open: bool,
    #[serde(default)]
    pub circuit_opened_by_external_pause: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_opened_at_ms: Option<i64>,
    /// Highest `(updated_at, version)` already consumed per `STATE_TASK_DISPATCH_PAUSE` node
    /// carrying `reset_circuit: true`, so a stale reset flag never clears a later circuit trip.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub consumed_circuit_resets: BTreeMap<String, (i64, u64)>,
    /// Per-process boot token of the active `TaskDispatcher` instance, used to distinguish
    /// supervisor restarts (re-queue cleanly) from mid-run worker crashes (count against retries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_boot_token: Option<String>,
    /// Last observed supervisor binary/promotion revision, used to auto-clear stale
    /// non-external-pause `circuit_open` state after a new build lands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_promotion_rev: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedDispatch {
    pub task_id: String,
    pub worker_id: String,
    pub scopes: Vec<String>,
    pub priority: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleWorkerFailure {
    pub task_id: String,
    pub worker_id: String,
}

/// Pure deterministic plan produced by [`plan_dispatch_cycle`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DispatchPlan {
    pub active_in_flight: usize,
    pub stale_failures: Vec<StaleWorkerFailure>,
    pub orphan_locks: Vec<String>,
    pub promotions: Vec<Node>,
    pub dispatches: Vec<PlannedDispatch>,
    pub deferred_lock_conflicts: Vec<String>,
    pub deferred_wip_cap: Vec<String>,
    pub deferred_blocked: Vec<String>,
    pub deferred_cooldown: Vec<String>,
}

/// Summary returned by [`TaskDispatcher::run_once`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchSweepReport {
    pub swept_at_ms: i64,
    pub active_in_flight: usize,
    pub dispatched: Vec<PlannedDispatch>,
    pub promoted: Vec<String>,
    pub failed: Vec<String>,
    pub circuit_opened: Vec<String>,
    pub deferred_lock_conflicts: Vec<String>,
    pub deferred_wip_cap: Vec<String>,
    pub deferred_blocked: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred_cooldown: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred_pool_cap: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred_promotions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_already_shipped: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reaped_workers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gc_removed_workspaces: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gc_skipped_dirty: Vec<String>,
    pub global_circuit_open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_circuit_reason: Option<String>,
}

/// Canonicalizes a component/path token into a file-scope glob suitable for `PathLocks`.
fn normalize_scope_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches("./").trim_end_matches('/');
    if trimmed.is_empty() || trimmed.contains("..") || trimmed.bytes().any(|b| b == 0) {
        return None;
    }
    let normalized = match trimmed.to_ascii_lowercase().as_str() {
        "ui" => "ui/**".to_string(),
        "impromptu_demo_tools" | "demo_tools" | "demo-tools" => {
            "impromptu_demo_tools/**".to_string()
        }
        "host" => "host/**".to_string(),
        "core" => "core/**".to_string(),
        "imp" => "imp/**".to_string(),
        "swarm" | "plugins/swarm" => "plugins/swarm/**".to_string(),
        "store" | "plugins/store" => "plugins/store/**".to_string(),
        "services" | "plugins/services" => "plugins/services/**".to_string(),
        _ => trimmed.replace('\\', "/"),
    };
    Some(normalized)
}

fn push_scope(out: &mut Vec<String>, raw: &str) {
    if let Some(norm) = normalize_scope_token(raw) {
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
}

/// Extracts disjoint file-scope patterns for a `task` node from `body.{file_scopes,paths,scopes,component}`
/// and `scope:*` / component tags, defaulting conservatively to `["**"]` when unscoped.
pub fn extract_task_file_scopes(node: &Node) -> Vec<String> {
    let mut scopes = Vec::new();
    for key in ["file_scopes", "paths", "scopes"] {
        match node.body.get(key) {
            Some(Value::Array(arr)) => {
                for v in arr {
                    if let Some(s) = v.as_str() {
                        push_scope(&mut scopes, s);
                    }
                }
            }
            Some(Value::String(s)) => {
                for part in s.split(',') {
                    push_scope(&mut scopes, part);
                }
            }
            _ => {}
        }
    }
    if let Some(comp) = node.body.get("component").and_then(Value::as_str) {
        push_scope(&mut scopes, comp);
    }
    for tag in &node.tags {
        let lower = tag.trim().to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("scope:") {
            push_scope(&mut scopes, rest);
        } else if lower == "ui" || lower.starts_with("ui-") {
            push_scope(&mut scopes, "ui");
        } else if matches!(
            lower.as_str(),
            "impromptu_demo_tools"
                | "demo_tools"
                | "demo-tools"
                | "host"
                | "core"
                | "imp"
                | "swarm"
                | "store"
                | "services"
        ) || lower.starts_with("plugins/")
        {
            push_scope(&mut scopes, &lower);
        }
    }
    if scopes.is_empty() {
        scopes.push("**".into());
    }
    scopes
}

fn scopes_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|pa| b.iter().any(|pb| patterns_overlap(pa, pb)))
}

fn task_priority(body: &Value) -> i64 {
    body.get("priority").and_then(Value::as_i64).unwrap_or(2)
}

fn task_created_ms(node: &Node) -> i64 {
    node.body.get("created_ms").and_then(Value::as_i64).unwrap_or(node.updated_at)
}

pub fn lock_node_id_for_task(task_id: &str) -> String {
    format!("lock-{}", sanitize_state_segment(task_id))
}

fn short_id_hash(raw: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in raw.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn bounded_slug_with_hash(raw: &str, max_len: usize, allow_dot: bool) -> String {
    let mut slug = String::new();
    let mut truncated = false;
    for ch in raw.trim().chars() {
        if slug.len() >= max_len {
            truncated = true;
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || (allow_dot && ch == '.') {
            slug.push(ch.to_ascii_lowercase());
        } else {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "task".into()
    } else if truncated || trimmed.len() != raw.trim().len() {
        format!("{trimmed}-{:06x}", short_id_hash(raw) & 0xff_ffff)
    } else {
        trimmed.to_string()
    }
}

fn worker_id_for_task(task_id: &str, attempt: u32) -> String {
    let base = bounded_slug_with_hash(task_id, 30, false);
    format!("w-{base}-a{attempt}")
}

fn workspace_name_for_task(task_id: &str, attempt: u32) -> String {
    let core = bounded_slug_with_hash(task_id, 36, true);
    format!("dev-{core}-a{attempt}")
}

fn task_is_parked(node: &Node, ledger: &DispatchLedger) -> bool {
    has_tag(&node.tags, TAG_PARKED)
        || has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || ledger.tasks.get(&node.id).is_some_and(|r| r.parked)
}

fn has_incomplete_deps(task_id: &str, edges: &[Edge], node_map: &HashMap<&str, &Node>) -> bool {
    edges.iter().any(|e| {
        let Some((dep, prereq)) = dependency_pair(&e.src, &e.dst, &e.kind) else {
            return false;
        };
        if dep != task_id {
            return false;
        }
        match node_map.get(prereq.as_str()).copied() {
            Some(node) => !is_node_resolved_default(node),
            None => true,
        }
    })
}

fn is_active_lock_task(node: &Node) -> bool {
    !node.deleted
        && matches!(
            status_of(&node.tags, &node.body).as_deref(),
            Some("in_progress" | "in_review" | "approved")
        )
}

fn is_lock_ttl_live(body: &Value, now_ms: i64) -> bool {
    match body.get("expires_at_ms").and_then(Value::as_i64) {
        Some(exp) if exp > 0 => exp > now_ms,
        _ => true,
    }
}

/// Parses a `lock` node's `mode`, failing closed to [`LockMode::Exclusive`] when omitted or invalid.
fn lock_mode_of(body: &Value) -> LockMode {
    body.get("mode")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_value::<LockMode>(json!(raw.trim())).ok())
        .unwrap_or(LockMode::Exclusive)
}

fn dispatch_lock_mode(cfg: &TaskDispatchConfig) -> LockMode {
    if cfg.dev_workspace.is_some() {
        LockMode::Shared
    } else {
        LockMode::Exclusive
    }
}

fn build_planned_dispatch(
    cand: &Node,
    scopes: Vec<String>,
    model: Option<String>,
    ledger: &DispatchLedger,
) -> PlannedDispatch {
    let attempt = ledger.tasks.get(&cand.id).map_or(1, |r| r.dispatch_attempts + 1);
    PlannedDispatch {
        task_id: cand.id.clone(),
        worker_id: worker_id_for_task(&cand.id, attempt),
        scopes,
        priority: task_priority(&cand.body),
        model,
    }
}

/// Resolves the worker model for `task` using strict precedence:
/// `wl:model:<id>` tag > `body.model` > `model_by_tag` > `[roles.<worker_role>].model` >
/// `default_worker_model` > `[swarm].model` > `[models].default`.
pub fn resolve_dispatch_model(task: &Node, cfg: &TaskDispatchConfig) -> Option<String> {
    let prefix_len = TAG_PREFIX_WL_MODEL.len();
    let wl_model = task
        .tags
        .iter()
        .filter_map(|raw| {
            let t = raw.trim();
            if t.len() > prefix_len
                && t.is_char_boundary(prefix_len)
                && t[..prefix_len].eq_ignore_ascii_case(TAG_PREFIX_WL_MODEL)
            {
                opt_trimmed_str(Some(&t[prefix_len..])).map(str::to_string)
            } else {
                None
            }
        })
        .min();
    if wl_model.is_some() {
        return wl_model;
    }
    if let Some(m) = opt_trimmed_str(task.body.get("model").and_then(Value::as_str)) {
        return Some(m.to_string());
    }
    if !cfg.model_by_tag.is_empty() {
        let task_tags: HashSet<String> = task
            .tags
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let matched = cfg
            .model_by_tag
            .iter()
            .filter_map(|(k, v)| {
                let norm_k = k.trim().to_ascii_lowercase();
                let norm_v = opt_trimmed_str(Some(v))?;
                task_tags.contains(&norm_k).then(|| (norm_k, norm_v.to_string()))
            })
            .min_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, model)| model);
        if matched.is_some() {
            return matched;
        }
    }
    opt_trimmed_str(cfg.role_worker_model.as_deref())
        .or_else(|| opt_trimmed_str(cfg.default_worker_model.as_deref()))
        .or_else(|| opt_trimmed_str(cfg.swarm_model.as_deref()))
        .or_else(|| opt_trimmed_str(cfg.models_default_model.as_deref()))
        .map(str::to_string)
}

fn split_state_node_key(id: &str) -> Option<&str> {
    let rest = id.strip_prefix("state:")?;
    if let Some(k) = rest.strip_prefix("store:").or_else(|| rest.strip_prefix("swarm:")) {
        return Some(k);
    }
    let after_kind = rest.strip_prefix("agent:").or_else(|| rest.strip_prefix("human:"))?;
    let (_, key) = after_kind.split_once(':')?;
    Some(key)
}

fn is_quota_state_node(id: &str) -> bool {
    split_state_node_key(id).is_some_and(|k| {
        k.starts_with(STATE_QUOTA_MARK_PREFIX) || k.starts_with(STATE_QUOTA_CLEARED_PREFIX)
    })
}

/// Collects lowercased model IDs with an active (unexpired, uncleared) shared `quota.mark.*`
/// cooldown across `state:{store,swarm,agent:*,human:*}:quota.mark.*` nodes.
pub fn active_model_cooldowns(nodes: &[Node], now_ms: i64) -> BTreeSet<String> {
    let now_u = u64::try_from(now_ms.max(0)).unwrap_or(0);
    let mut marks: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut cleared: BTreeMap<String, u64> = BTreeMap::new();
    for node in nodes {
        if node.deleted {
            continue;
        }
        let Some(sk) = split_state_node_key(&node.id) else {
            continue;
        };
        if let Some(target) = sk.strip_prefix(STATE_QUOTA_MARK_PREFIX).map(str::trim) {
            if target.is_empty() {
                continue;
            }
            let until = node.body.get("until_ms").and_then(Value::as_u64).unwrap_or(0);
            if until <= now_u {
                continue;
            }
            let stamped = node
                .body
                .get("marked_at_ms")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| u64::try_from(node.updated_at.max(0)).unwrap_or(0));
            let entry = marks.entry(target.to_ascii_lowercase()).or_insert((0, 0));
            entry.0 = entry.0.max(until);
            entry.1 = entry.1.max(stamped);
        } else if let Some(target) = sk.strip_prefix(STATE_QUOTA_CLEARED_PREFIX).map(str::trim) {
            if target.is_empty() {
                continue;
            }
            if let Some(ts) = node
                .body
                .get("cleared_at_ms")
                .and_then(Value::as_u64)
                .or_else(|| node.body.as_u64())
                .or_else(|| u64::try_from(node.updated_at).ok().filter(|&v| v > 0))
            {
                let entry = cleared.entry(target.to_ascii_lowercase()).or_insert(0);
                *entry = (*entry).max(ts);
            }
        }
    }
    marks
        .into_iter()
        .filter(|(k, (_, stamped))| {
            cleared.get(k).is_none_or(|&clr| *stamped > 0 && clr < *stamped)
        })
        .map(|(k, _)| k)
        .collect()
}

fn extract_task_channel(task: &Node) -> Option<String> {
    let clean = |raw: &str| {
        let s = raw.trim().trim_start_matches('#').trim();
        (!s.is_empty()).then(|| s.to_string())
    };
    if let Some(ch) = task.body.get("channel").and_then(Value::as_str).and_then(clean) {
        return Some(ch);
    }
    task.tags.iter().find_map(|t| {
        let trimmed = t.trim();
        let rest = trimmed.strip_prefix("channel:").or_else(|| {
            (trimmed.len() > 8
                && trimmed.is_char_boundary(8)
                && trimmed[..8].eq_ignore_ascii_case("channel:"))
            .then(|| &trimmed[8..])
        })?;
        clean(rest)
    })
}

fn is_reserved_worker_tag(tag: &str) -> bool {
    matches!(
        tag,
        "task"
            | "lock"
            | "state"
            | "actor"
            | "agent"
            | "human"
            | "offline"
            | "standing"
            | "service"
            | "no-page-out"
            | "no_page_out"
            | "parked"
            | "circuit-open"
            | "manual"
            | "ephemeral"
            | "goal"
            | "channel"
    ) || [
        "status:",
        "wl:",
        "model:",
        "channel:",
        "channel-kind:",
        "role:",
        "ephemeral_for:",
        "sandbox:",
        "priority:",
    ]
    .iter()
    .any(|p| tag.starts_with(p))
}

fn build_worker_spawn_tags(task: &Node) -> Vec<String> {
    let mut tags = vec![
        "ephemeral".to_string(),
        format!("ephemeral_for:{}", task.id),
        "sandbox:dev".to_string(),
    ];
    for raw in &task.tags {
        let norm = raw.trim().to_ascii_lowercase();
        if !norm.is_empty() && !is_reserved_worker_tag(&norm) && !tags.contains(&norm) {
            tags.push(norm);
        }
    }
    tags
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DispatchDeferral {
    PoolCap,
    Cooldown,
}

fn classify_transient_veto(err: &str) -> Option<DispatchDeferral> {
    let low = err.to_ascii_lowercase();
    if low.contains("pool cap exceeded")
        || low.contains("model_pool_caps exceeded")
        || low.contains("model_pool_caps global limit exceeded")
        || (low.contains(HOST_PLACEMENT_NAME) && low.contains("at capacity"))
        || (low.contains("max child agents (") && low.contains(") reached"))
    {
        return Some(DispatchDeferral::PoolCap);
    }
    if low.contains("http 429")
        || low.contains("status 429")
        || low.contains("rate_limit")
        || low.contains("quota_cooldown")
        || low.contains("quota cooldown")
        || low.contains("resource_exhausted")
    {
        return Some(DispatchDeferral::Cooldown);
    }
    None
}

/// Pure, side-effect-free scheduling planner for one dispatcher tick.
pub fn plan_dispatch_cycle(
    now_ms: i64,
    cfg: &TaskDispatchConfig,
    nodes: &[Node],
    lock_index: &LockIndex,
    edges: &[Edge],
    running_workers: &HashSet<String>,
    ledger: &DispatchLedger,
) -> DispatchPlan {
    let mut plan = DispatchPlan::default();
    let node_map: HashMap<&str, &Node> =
        nodes.iter().filter(|n| !n.deleted).map(|n| (n.id.as_str(), n)).collect();
    let claims_lock_ids: HashSet<&str> = edges
        .iter()
        .filter(|e| e.kind == EDGE_KIND_CLAIMS)
        .filter_map(|e| e.dst.strip_prefix("node:"))
        .collect();

    // Seed file-scope locks from non-expired `PathLocks` leases, live backed `lock` nodes, and
    // tasks currently in `in_progress`, `in_review`, or `approved`. Shared working trees
    // (`dev_workspace: None`) serialize every overlapping scope exclusively. When each worker is
    // provisioned an isolated `dev_workspace`, only `LockMode::Exclusive` leases/lock nodes hard
    // block; `LockMode::Shared` leases and active task scopes act as soft hints so disjoint tasks
    // dispatch first while overlapping tasks can fill remaining WIP slots.
    let isolated = cfg.dev_workspace.is_some();
    let mut exclusive_scopes: Vec<String> = Vec::new();
    let mut soft_scopes: Vec<String> = Vec::new();
    let mut active_lease_ids: HashSet<&str> = HashSet::new();
    for lease in &lock_index.leases {
        let ttl_live = lease.expires_at_ms <= 0 || lease.expires_at_ms > now_ms;
        let task_live = lease
            .task_id
            .as_deref()
            .is_none_or(|tid| node_map.get(tid).copied().is_none_or(is_active_lock_task));
        if ttl_live && task_live {
            active_lease_ids.insert(lease.lock_id.as_str());
            let target = if !isolated || lease.mode == LockMode::Exclusive {
                &mut exclusive_scopes
            } else {
                &mut soft_scopes
            };
            for p in &lease.paths {
                push_scope(target, p);
            }
        }
    }
    for n in nodes.iter().filter(|n| !n.deleted && has_tag(&n.tags, TAG_LOCK)) {
        let has_backing =
            claims_lock_ids.contains(n.id.as_str()) || active_lease_ids.contains(n.id.as_str());
        let ttl_live = is_lock_ttl_live(&n.body, now_ms);
        let bound_tid = n.body.get("task_id").and_then(Value::as_str).map(str::trim);
        let task_live = match bound_tid {
            Some(tid) if !tid.is_empty() => {
                node_map.get(tid).copied().is_some_and(is_active_lock_task)
            }
            _ => !n.id.starts_with("lock-"),
        };
        if has_backing && ttl_live && task_live {
            let target = if !isolated || lock_mode_of(&n.body) == LockMode::Exclusive {
                &mut exclusive_scopes
            } else {
                &mut soft_scopes
            };
            if let Some(arr) = n.body.get("paths").and_then(Value::as_array) {
                for p in arr.iter().filter_map(Value::as_str) {
                    push_scope(target, p);
                }
            }
        } else if n.id.starts_with("lock-") || !ttl_live || !task_live {
            plan.orphan_locks.push(n.id.clone());
        }
    }

    let mut todo_candidates: Vec<&Node> = Vec::new();
    let mut promo_candidates: Vec<&Node> = Vec::new();

    for node in nodes.iter().filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK)) {
        let st = status_of(&node.tags, &node.body).unwrap_or_else(|| "todo".into());
        let retry_ready = ledger
            .tasks
            .get(&node.id)
            .and_then(|r| r.next_retry_at_ms)
            .is_none_or(|until| now_ms >= until);
        match st.as_str() {
            "in_progress" | "in_review" => {
                if st == "in_progress" && task_needs_redispatch(&node.body) {
                    if !has_tag(&node.tags, TAG_MANUAL)
                        && !task_is_parked(node, ledger)
                        && retry_ready
                    {
                        todo_candidates.push(node);
                    }
                    continue;
                }
                plan.active_in_flight += 1;
                let target = if isolated { &mut soft_scopes } else { &mut exclusive_scopes };
                for s in extract_task_file_scopes(node) {
                    push_scope(target, &s);
                }
                if st == "in_progress"
                    && node.body.get("auto_dispatched").and_then(Value::as_bool) == Some(true)
                {
                    if let Some(worker) = node
                        .body
                        .get("dispatched_worker")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if !running_workers.contains(worker) {
                            plan.stale_failures.push(StaleWorkerFailure {
                                task_id: node.id.clone(),
                                worker_id: worker.to_string(),
                            });
                        }
                    }
                }
                if !cfg.require_review_approval
                    && st == "in_review"
                    && !task_is_parked(node, ledger)
                    && !ledger.circuit_open
                    && retry_ready
                {
                    promo_candidates.push(node);
                }
            }
            "approved" => {
                let target = if isolated { &mut soft_scopes } else { &mut exclusive_scopes };
                for s in extract_task_file_scopes(node) {
                    push_scope(target, &s);
                }
                if !task_is_parked(node, ledger) && !ledger.circuit_open && retry_ready {
                    promo_candidates.push(node);
                }
            }
            "todo" => {
                if !has_tag(&node.tags, TAG_MANUAL) && !task_is_parked(node, ledger) && retry_ready
                {
                    todo_candidates.push(node);
                }
            }
            _ => {}
        }
    }

    promo_candidates.sort_by(|a, b| {
        (task_priority(&a.body), task_created_ms(a), a.id.as_str()).cmp(&(
            task_priority(&b.body),
            task_created_ms(b),
            b.id.as_str(),
        ))
    });
    plan.promotions = promo_candidates.into_iter().cloned().collect();

    if ledger.circuit_open {
        return plan;
    }

    todo_candidates.sort_by(|a, b| {
        (task_priority(&a.body), task_created_ms(a), a.id.as_str()).cmp(&(
            task_priority(&b.body),
            task_created_ms(b),
            b.id.as_str(),
        ))
    });

    let cooled_models = active_model_cooldowns(nodes, now_ms);
    let mut soft_overlap_candidates: Vec<(&Node, Vec<String>, Option<String>)> = Vec::new();

    for cand in todo_candidates {
        if has_incomplete_deps(&cand.id, edges, &node_map) {
            plan.deferred_blocked.push(cand.id.clone());
            continue;
        }
        let model = resolve_dispatch_model(cand, cfg);
        if model.as_deref().is_some_and(|m| cooled_models.contains(&m.to_ascii_lowercase())) {
            plan.deferred_cooldown.push(cand.id.clone());
            continue;
        }
        let scopes = extract_task_file_scopes(cand);
        if scopes_overlap(&scopes, &exclusive_scopes) {
            plan.deferred_lock_conflicts.push(cand.id.clone());
            continue;
        }
        if isolated && scopes_overlap(&scopes, &soft_scopes) {
            soft_overlap_candidates.push((cand, scopes, model));
            continue;
        }
        if plan.active_in_flight + plan.dispatches.len() >= cfg.max_concurrent_tasks {
            plan.deferred_wip_cap.push(cand.id.clone());
            continue;
        }
        let target = if isolated { &mut soft_scopes } else { &mut exclusive_scopes };
        for s in &scopes {
            push_scope(target, s);
        }
        plan.dispatches.push(build_planned_dispatch(cand, scopes, model, ledger));
    }

    for (cand, scopes, model) in soft_overlap_candidates {
        if plan.active_in_flight + plan.dispatches.len() >= cfg.max_concurrent_tasks {
            plan.deferred_lock_conflicts.push(cand.id.clone());
            continue;
        }
        plan.dispatches.push(build_planned_dispatch(cand, scopes, model, ledger));
    }

    plan
}

fn replace_status_tag(tags: &[String], next_status: &str) -> Vec<String> {
    let mut out: Vec<String> = tags
        .iter()
        .filter(|t| !t.trim().to_ascii_lowercase().starts_with("status:"))
        .cloned()
        .collect();
    out.push(format!("status:{next_status}"));
    normalize_tags(&out).unwrap_or(out)
}

struct RetryContext<'a> {
    attempt: u32,
    pending_cl: Option<&'a str>,
    workspace_id: Option<&'a str>,
    workspace_path: Option<&'a str>,
    reused_workspace: bool,
    last_error: Option<&'a str>,
}

fn format_worker_prompt(
    task: &Node,
    worker_id: &str,
    scopes: &[String],
    require_review_approval: bool,
    retry: &RetryContext<'_>,
) -> String {
    let title = task.body.get("title").and_then(Value::as_str).unwrap_or(&task.id);
    let desc = task.body.get("description").and_then(Value::as_str).unwrap_or("");
    let acc = task
        .body
        .get("acceptance")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| format!("- {s}"))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let retry_section = if retry.attempt > 1
        || retry.pending_cl.is_some()
        || retry.workspace_path.is_some()
        || retry.last_error.is_some()
    {
        let mut lines = vec![format!(
            "Prior Attempt Context (attempt {} — resume existing work; do NOT start from scratch or upload a duplicate change):",
            retry.attempt
        )];
        if let Some(cl) = retry.pending_cl {
            lines.push(format!(
                "- Existing pending_cl: `{cl}` (inspect, rebase/update, and keep this `pending_cl` on `{}` instead of creating a duplicate).",
                task.id
            ));
        }
        if retry.workspace_id.is_some() || retry.workspace_path.is_some() {
            let ws_label = match (retry.workspace_id, retry.workspace_path) {
                (Some(id), Some(path)) => format!("`{id}` at `{path}`"),
                (Some(id), None) => format!("`{id}`"),
                (None, Some(path)) => format!("`{path}`"),
                (None, None) => String::new(),
            };
            let reuse_note = if retry.reused_workspace {
                " (reused as your active `cwd`)"
            } else {
                ""
            };
            lines.push(format!("- Prior workspace: {ws_label}{reuse_note}."));
        }
        if let Some(err) = retry.last_error {
            lines.push(format!("- Previous failure / submit error: {err}"));
        }
        format!("{}\n\n", lines.join("\n"))
    } else {
        String::new()
    };
    let record_note = format!(
        "Record your uploaded change via `task_update(task_id=\"{id}\", pending_cl=\"<cl>\")` as soon as you upload a draft so retries resume it. \
         If you verify that no code change is needed (0-diff / already shipped), pass `resolution=\"{RESOLUTION_ALREADY_SHIPPED}\"` (with no `pending_cl`) instead.",
        id = task.id
    );
    let handoff = if require_review_approval {
        format!(
            "When implementation and verification pass:\n\
             1. {record_note}\n\
             2. Transition `{}` to `status:in_review` with `pending_cl` (or `resolution=\"{RESOLUTION_ALREADY_SHIPPED}\"` for verified 0-diff) — do NOT mark `status:approved` or `status:done` yourself.\n\
             3. Attach a review report and notify reviewers (`role:reviewer`) so `task_review(verdict=\"approve\")` transitions `{}` to `status:approved` (NEVER directly to `status:done`) and `TaskDispatcher` runs submit, canary verification, and LKG promotion before marking `status:done`.",
            task.id, task.id
        )
    } else {
        format!(
            "When implementation and verification pass:\n\
             1. {record_note}\n\
             2. Transition `{}` to `status:in_review` (do NOT mark `status:done` yourself) so `TaskDispatcher` runs submit, canary verification, and LKG promotion before marking `status:done`.",
            task.id
        )
    };
    format!(
        "Execute Impromptu task `{}` inside your isolated `dev` sandbox.\n\
         Title: {title}\n\
         Worker principal: {worker_id}\n\
         Allowed file scopes: {}\n\n\
         {retry_section}\
         Description:\n{desc}\n\n\
         Acceptance Criteria:\n{acc}\n\n\
         {handoff}",
        task.id,
        scopes.join(", "),
    )
}

/// Canonical Store state node IDs checked for an external pause override (`{"paused": true}`)
/// or one-shot internal circuit reset (`{"paused": false, "reset_circuit": true}`).
pub fn external_pause_state_ids(dispatcher_principal: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for p in ["human:owner", dispatcher_principal] {
        if let Ok(sid) = format_state_node_id(p, STATE_TASK_DISPATCH_PAUSE) {
            if !ids.contains(&sid) {
                ids.push(sid);
            }
        }
    }
    ids
}

fn is_relevant_dispatch_event(ev: &StoreEvent) -> bool {
    if ev.kind == EVENT_TASK_DISPATCH_PAUSE
        || ev.kind == EVENT_TASK_DISPATCH_RESUME
        || ev.target.ends_with(STATE_TASK_DISPATCH_PAUSE)
    {
        return true;
    }
    if ev.target.starts_with("state:")
        || ev.target.starts_with("node:state:")
        || ev.target.ends_with(STATE_TASK_DISPATCH_STATE)
    {
        return false;
    }
    // Routine actor heartbeats (`node.put` / tag updates on `agent:*` / `human:*` without
    // `offline`) do not create tasks or release locks; only wake when an actor goes `offline`.
    if matches!(ev.kind.as_str(), "node.put" | "node.tags_added" | "node.tags_removed")
        && (ev.target.starts_with("agent:") || ev.target.starts_with("human:"))
    {
        return ev
            .payload
            .get("tags")
            .and_then(Value::as_array)
            .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some("offline")));
    }
    matches!(
        ev.kind.as_str(),
        "node.put"
            | "node.tags_added"
            | "node.tags_removed"
            | "node.deleted"
            | "edge.put"
            | "edge.deleted"
            | "task.approved"
            | "task.unblocked"
            | "agent.exit"
            | "spawn.exited"
            | EVENT_QUOTA_CLEARED
    )
}

fn is_deferred_rollback_event(
    ev: &StoreEvent,
    self_principal: &str,
    deferred_ids: &HashSet<String>,
    deferred_workers: &HashSet<String>,
) -> bool {
    if deferred_ids.is_empty() && deferred_workers.is_empty() {
        return false;
    }
    if !matches!(
        ev.kind.as_str(),
        "node.put"
            | "node.tags_added"
            | "node.tags_removed"
            | "node.deleted"
            | "edge.put"
            | "edge.deleted"
    ) {
        return false;
    }
    let bare_target = ev.target.strip_prefix("node:").unwrap_or(&ev.target);
    if deferred_workers.contains(bare_target)
        && (ev.actor == self_principal
            || ev.actor == STORE_PRINCIPAL
            || ev.actor == bare_target
            || ev.actor == crate::actors::strip_agent_prefix(bare_target))
    {
        return true;
    }
    if ev.actor != self_principal {
        return false;
    }
    let matches_id = |raw: &str| {
        let bare = raw.strip_prefix("node:").unwrap_or(raw);
        deferred_ids.contains(bare)
            || deferred_ids.iter().any(|tid| bare == lock_node_id_for_task(tid))
    };
    matches_id(&ev.target)
        || ev.payload.get("dst").and_then(Value::as_str).is_some_and(matches_id)
        || ev.payload.get("id").and_then(Value::as_str).is_some_and(matches_id)
}

/// Host-side watcher & bounded dispatcher for Store `task` nodes.
#[derive(Clone)]
pub struct TaskDispatcher {
    store: Store,
    spawn: SpawnHandle,
    cfg: TaskDispatchConfig,
    gate: Arc<dyn CanaryPromotionGate>,
    boot_token: String,
    effective_promotion_rev: Option<String>,
    ledger_lock: Arc<std::sync::Mutex<()>>,
    in_flight_promotions: Arc<std::sync::Mutex<HashSet<String>>>,
    gc_cooldown_until: Arc<std::sync::Mutex<HashMap<String, i64>>>,
    bg_wake: Arc<tokio::sync::Notify>,
}

fn current_exe_upgrade_fingerprint() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let meta = std::fs::metadata(exe).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(format!("{}:{}:{mtime_ns}", env!("CARGO_PKG_VERSION"), meta.len()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureKind {
    Dispatch,
    Submit,
    Canary,
}

impl FailureKind {
    const fn stage_name(self) -> &'static str {
        match self {
            Self::Dispatch => "dispatch",
            Self::Submit => "submit",
            Self::Canary => "canary",
        }
    }
}

enum PromotionOutcome {
    AlreadyShipped,
    Promoted(PromotionReceipt),
    Failed(GateError),
}

struct TaskFailure<'a> {
    now_ms: i64,
    task_id: &'a str,
    reason: &'a str,
    kind: FailureKind,
    apply_backoff: bool,
    release_lock: bool,
    best_effort_node_update: bool,
}

fn preserve_node_owner(node: &Node, fallback: &Caller) -> String {
    let trimmed = node.owner.trim();
    if trimmed.is_empty() {
        fallback.principal.clone()
    } else {
        trimmed.to_string()
    }
}

type GraphSnapshot = (Vec<Node>, Vec<Edge>, LockIndex, HashSet<String>);

struct PromotionCtx<'a> {
    caller: &'a Caller,
    ledger: &'a mut DispatchLedger,
    saved_snapshot: &'a mut Option<DispatchLedger>,
    now_ms: i64,
    report: &'a mut DispatchSweepReport,
}

impl TaskDispatcher {
    pub fn new(
        store: Store,
        spawn: SpawnHandle,
        mut cfg: TaskDispatchConfig,
    ) -> Result<Self, String> {
        if cfg.role_worker_model.is_none()
            || cfg.swarm_model.is_none()
            || cfg.models_default_model.is_none()
        {
            if let Some(cp) = spawn.config().config_path.filter(|p| p.exists()) {
                let root: Value = try_load_config(&cp)?;
                if cfg.role_worker_model.is_none() || cfg.swarm_model.is_none() {
                    let (role_m, swarm_m) =
                        resolve_role_and_swarm_models(&root, &cp, Some(&cfg.default_worker_role))?;
                    if cfg.role_worker_model.is_none() {
                        cfg.role_worker_model = role_m;
                    }
                    if cfg.swarm_model.is_none() {
                        cfg.swarm_model = swarm_m;
                    }
                }
                if cfg.models_default_model.is_none() {
                    cfg.models_default_model = resolve_models_default_from_root(&root);
                }
            }
        }
        cfg.validate()?;
        let gate = Arc::new(CmdCanaryPromotionGate::from_config(&cfg));
        let boot_token = format!(
            "{}-{}-{}",
            std::process::id(),
            now_epoch_ms(),
            NEXT_BOOT_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let effective_promotion_rev =
            if let Some(rev) = opt_trimmed_str(cfg.promotion_rev.as_deref()) {
                Some(rev.to_string())
            } else if cfg.auto_clear_circuit_on_upgrade {
                current_exe_upgrade_fingerprint()
            } else {
                None
            };
        Ok(Self {
            store,
            spawn,
            cfg,
            gate,
            boot_token,
            effective_promotion_rev,
            ledger_lock: Arc::new(std::sync::Mutex::new(())),
            in_flight_promotions: Arc::new(std::sync::Mutex::new(HashSet::new())),
            gc_cooldown_until: Arc::new(std::sync::Mutex::new(HashMap::new())),
            bg_wake: Arc::new(tokio::sync::Notify::new()),
        })
    }

    pub fn with_canary_gate(mut self, gate: Arc<dyn CanaryPromotionGate>) -> Self {
        self.gate = gate;
        self
    }

    fn caller(&self) -> Caller {
        let p = opt_trimmed_str(self.cfg.dispatcher_principal.as_deref())
            .map(str::to_string)
            .unwrap_or_else(|| self.spawn.config().self_principal);
        Caller::new(p)
    }

    fn ledger_node_id(&self, caller: &Caller) -> Result<String, String> {
        format_state_node_id(&caller.principal, STATE_TASK_DISPATCH_STATE)
    }

    pub fn load_ledger(&self) -> Result<DispatchLedger, String> {
        let caller = self.caller();
        let sid = self.ledger_node_id(&caller)?;
        match self.store.node_get(&sid)? {
            Some(n) if !n.deleted && !n.body.is_null() => serde_json::from_value(n.body)
                .map_err(|e| format!("corrupt {STATE_TASK_DISPATCH_STATE}: {e}")),
            _ => Ok(DispatchLedger::default()),
        }
    }

    fn save_ledger(&self, ledger: &DispatchLedger) -> Result<(), String> {
        let caller = self.caller();
        let sid = self.ledger_node_id(&caller)?;
        self.store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(sid),
                    tags: vec!["state".into()],
                    body: serde_json::to_value(ledger).unwrap_or_default(),
                    expected_version: None,
                },
            )
            .map(|_| ())
    }

    fn save_ledger_if_dirty(
        &self,
        ledger: &DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
    ) -> Result<(), String> {
        if saved_snapshot.as_ref() == Some(ledger) {
            return Ok(());
        }
        self.save_ledger(ledger)?;
        *saved_snapshot = Some(ledger.clone());
        Ok(())
    }

    fn release_lock_node(&self, caller: &Caller, lock_id: &str) {
        let mut ops = Vec::new();
        let dst_str = format!("node:{lock_id}");
        if let Ok(edges) = self.store.edge_list_kind(None, Some(&dst_str), Some(EDGE_KIND_CLAIMS)) {
            for e in edges {
                ops.push(CommitOp::DeleteEdge {
                    actor: caller.principal.clone(),
                    src: e.src,
                    dst: Handle::Node(lock_id.to_string()),
                    kind: Some(EDGE_KIND_CLAIMS.into()),
                });
            }
        }
        ops.push(CommitOp::DeleteEdge {
            actor: caller.principal.clone(),
            src: caller.principal.clone(),
            dst: Handle::Node(lock_id.to_string()),
            kind: Some(EDGE_KIND_CLAIMS.into()),
        });
        ops.push(CommitOp::DeleteNode { id: lock_id.to_string(), actor: caller.principal.clone() });
        let _ = self.store.commit_as(caller, &[], &ops);
    }

    fn release_task_lock(&self, caller: &Caller, task_id: &str) {
        let lock_id = lock_node_id_for_task(task_id);
        self.release_lock_node(caller, &lock_id);
    }

    fn rollback_deferred_claim(
        &self,
        caller: &Caller,
        task_id: &str,
        worker_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        self.release_task_lock(caller, task_id);
        if let Some(fresh) = self.store.node_get(task_id)? {
            let still_ours = !fresh.deleted
                && status_of(&fresh.tags, &fresh.body).as_deref() == Some("in_progress")
                && fresh.body.get("dispatched_worker").and_then(Value::as_str) == Some(worker_id);
            if still_ours {
                self.transition_task_status(caller, &fresh, "todo", &[], |body| {
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("dispatched_worker");
                        obj.remove("dispatched_model");
                        obj.remove("auto_dispatched");
                    }
                    body["last_dispatch_deferred"] = json!(reason);
                })?;
            }
        }
        Ok(())
    }

    fn transition_task_status(
        &self,
        caller: &Caller,
        task: &Node,
        next_status: &str,
        extra_tags: &[&str],
        patch_body: impl FnOnce(&mut Value),
    ) -> Result<(), String> {
        let mut tags = replace_status_tag(&task.tags, next_status);
        for t in extra_tags {
            if !tags.iter().any(|x| x == t) {
                tags.push((*t).to_string());
            }
        }
        let mut body = if task.body.is_object() { task.body.clone() } else { json!({}) };
        body["status"] = json!(next_status);
        patch_body(&mut body);
        let pre = [Precondition::NodeVersion { id: task.id.clone(), expected: task.version }];
        let ops = [CommitOp::PutNode {
            id: Some(task.id.clone()),
            tags,
            owner: preserve_node_owner(task, caller),
            body,
        }];
        self.store
            .commit_as(caller, &pre, &ops)
            .map(|_| ())
            .map_err(|e| format!("failed updating task '{}': {e}", task.id))
    }

    fn handle_task_failure(
        &self,
        caller: &Caller,
        ledger: &mut DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
        failure: TaskFailure<'_>,
        report: &mut DispatchSweepReport,
    ) -> Result<(), String> {
        let TaskFailure {
            now_ms,
            task_id,
            reason,
            kind,
            apply_backoff,
            release_lock,
            best_effort_node_update,
        } = failure;
        let is_canary_failure = kind == FailureKind::Canary;
        let is_submit_failure = kind == FailureKind::Submit;
        let fresh_before = self.store.node_get(task_id)?;
        let submit_worker_running = is_submit_failure
            && fresh_before
                .as_ref()
                .filter(|n| !n.deleted)
                .and_then(|n| opt_trimmed_str(n.body.get("dispatched_worker").and_then(Value::as_str)))
                .is_some_and(|w| self.spawn.is_running(w));
        eprintln!("[task_dispatch] task '{task_id}' failure: {reason}");
        let (consecutive_failures, trip_circuit, trip_global, global_failures) = {
            let rec = ledger.tasks.entry(task_id.to_string()).or_default();
            if let Some(ref node) = fresh_before {
                if !node.deleted {
                    rec.sync_from_task_body(&node.body);
                }
            }
            rec.consecutive_failures = rec.consecutive_failures.saturating_add(1);
            rec.last_error = Some(reason.to_string());
            if is_canary_failure {
                ledger.global_canary_failures = ledger.global_canary_failures.saturating_add(1);
            }
            let trip_circuit = rec.consecutive_failures >= self.cfg.max_consecutive_failures;
            let trip_global = is_canary_failure
                && ledger.global_canary_failures >= self.cfg.max_global_canary_failures;
            if trip_circuit {
                rec.parked = true;
                rec.next_retry_at_ms = None;
                report.circuit_opened.push(task_id.to_string());
            } else {
                if (is_canary_failure || apply_backoff) && self.cfg.canary_retry_backoff_ms > 0 {
                    rec.next_retry_at_ms =
                        Some(now_ms.saturating_add(self.cfg.canary_retry_backoff_ms));
                }
                report.failed.push(task_id.to_string());
            }
            if trip_circuit && is_canary_failure {
                ledger.circuit_open = true;
                ledger.circuit_opened_by_external_pause = false;
                ledger.circuit_opened_at_ms = Some(now_ms);
                ledger.circuit_reason = Some(format!("{task_id}: {reason}"));
                report.global_circuit_open = true;
                report.global_circuit_reason = ledger.circuit_reason.clone();
            } else if trip_global {
                ledger.circuit_open = true;
                ledger.circuit_opened_by_external_pause = false;
                ledger.circuit_opened_at_ms = Some(now_ms);
                ledger.circuit_reason = Some(format!(
                    "global canary circuit opened after {} consecutive canary failures (latest {task_id}: {reason})",
                    ledger.global_canary_failures
                ));
                report.global_circuit_open = true;
                report.global_circuit_reason = ledger.circuit_reason.clone();
            }
            (rec.consecutive_failures, trip_circuit, trip_global, ledger.global_canary_failures)
        };

        // Retain the file-scope lock when a canary failure leaves the task `approved` in backoff
        // for retry, or when a submit failure returns the task to a still-running worker; release
        // it when returning a failed worker to `todo` / `needs_redispatch` or tripping circuit,
        // unless `release_lock` is false (e.g. atomic claim `commit_as` failed before lock acquisition).
        if release_lock
            && ((!is_canary_failure && !submit_worker_running) || trip_circuit || trip_global)
        {
            self.release_task_lock(caller, task_id);
        }

        // Persist ledger progress before any CAS update that could return Err.
        self.save_ledger_if_dirty(ledger, saved_snapshot)?;

        if let Some(fresh) = fresh_before {
            let fresh_status = status_of(&fresh.tags, &fresh.body).unwrap_or_else(|| "todo".into());
            if !fresh.deleted && (!best_effort_node_update || fresh_status == "todo") {
                let update_res = if trip_circuit {
                    self.transition_task_status(
                        caller,
                        &fresh,
                        "blocked",
                        &[TAG_PARKED, TAG_CIRCUIT_OPEN],
                        |body| {
                            if let Some(obj) = body.as_object_mut() {
                                obj.remove("needs_redispatch");
                            }
                            body["circuit_open"] = json!(true);
                            body["parked_reason"] = json!(reason);
                            body["parked_stage"] = json!(kind.stage_name());
                            if is_submit_failure {
                                body["last_submit_error"] = json!(reason);
                            }
                            body["consecutive_failures"] = json!(consecutive_failures);
                        },
                    )
                } else if is_submit_failure {
                    let auto_dispatched =
                        fresh.body.get("auto_dispatched").and_then(Value::as_bool) == Some(true);
                    self.transition_task_status(caller, &fresh, "in_progress", &[], |body| {
                        if let Some(obj) = body.as_object_mut() {
                            obj.remove("last_canary_deferred");
                            obj.remove("next_canary_retry_at_ms");
                            if auto_dispatched && !submit_worker_running {
                                // Clear the exited ephemeral worker so the next sweep re-dispatches
                                // after backoff instead of double-counting a stale-worker exit.
                                obj.remove("dispatched_worker");
                                obj.insert("needs_redispatch".into(), json!(true));
                            }
                        }
                        body["last_submit_error"] = json!(reason);
                        body["consecutive_failures"] = json!(consecutive_failures);
                    })
                } else if !is_canary_failure && !best_effort_node_update {
                    self.transition_task_status(caller, &fresh, "todo", &[], |body| {
                        if let Some(obj) = body.as_object_mut() {
                            obj.remove("dispatched_worker");
                            obj.remove("auto_dispatched");
                        }
                        body["last_dispatch_error"] = json!(reason);
                        body["consecutive_failures"] = json!(consecutive_failures);
                    })
                } else if !is_canary_failure {
                    // Best-effort node diagnostic on claim `commit_as` failure: avoid overwriting
                    // `status:todo` or aborting the sweep if the underlying Store policy vetoed it.
                    let cur_status =
                        status_of(&fresh.tags, &fresh.body).unwrap_or_else(|| "todo".into());
                    self.transition_task_status(caller, &fresh, &cur_status, &[], |body| {
                        body["last_dispatch_error"] = json!(reason);
                        body["consecutive_failures"] = json!(consecutive_failures);
                    })
                } else {
                    let cur_status =
                        status_of(&fresh.tags, &fresh.body).unwrap_or_else(|| "approved".into());
                    self.transition_task_status(caller, &fresh, &cur_status, &[], |body| {
                        body["last_canary_error"] = json!(reason);
                        body["consecutive_failures"] = json!(consecutive_failures);
                        if let Some(until) =
                            ledger.tasks.get(task_id).and_then(|r| r.next_retry_at_ms)
                        {
                            body["next_canary_retry_at_ms"] = json!(until);
                        }
                    })
                };
                if let Err(err) = update_res {
                    if best_effort_node_update {
                        eprintln!(
                            "[task_dispatch] best-effort failure annotation skipped for '{task_id}': {err}"
                        );
                    } else {
                        return Err(err);
                    }
                }
            }
        }

        let event_kind = if trip_circuit || trip_global {
            EVENT_TASK_CIRCUIT_OPEN
        } else {
            EVENT_TASK_DISPATCH_FAILED
        };
        let _ = self.store.emit_event(
            caller,
            event_kind,
            &self.cfg.escalation_target,
            Some(json!({
                "task_id": task_id,
                "reason": reason,
                "consecutive_failures": consecutive_failures,
                "global_canary_failures": global_failures,
                "circuit_open": trip_circuit,
                "global_circuit_open": ledger.circuit_open,
            })),
        );
        Ok(())
    }

    fn handle_canary_deferral(
        &self,
        ctx: &mut PromotionCtx<'_>,
        task_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        let PromotionCtx { caller, ledger, saved_snapshot, now_ms, report } = ctx;
        let caller = *caller;
        let now_ms = *now_ms;
        eprintln!(
            "[task_dispatch] task '{task_id}' canary/promote deferred (EX_TEMPFAIL): {reason}"
        );
        let next_retry_at_ms = {
            let rec = ledger.tasks.entry(task_id.to_string()).or_default();
            rec.last_error = Some(reason.to_string());
            if self.cfg.canary_retry_backoff_ms > 0 {
                rec.next_retry_at_ms =
                    Some(now_ms.saturating_add(self.cfg.canary_retry_backoff_ms));
            }
            rec.next_retry_at_ms
        };
        report.deferred_promotions.push(task_id.to_string());
        self.save_ledger_if_dirty(ledger, saved_snapshot)?;

        if let Some(fresh) = self.store.node_get(task_id)? {
            if !fresh.deleted {
                let cur_status =
                    status_of(&fresh.tags, &fresh.body).unwrap_or_else(|| "approved".into());
                self.transition_task_status(caller, &fresh, &cur_status, &[], |body| {
                    body["last_canary_deferred"] = json!(reason);
                    if let Some(until) = next_retry_at_ms {
                        body["next_canary_retry_at_ms"] = json!(until);
                    }
                })?;
            }
        }
        Ok(())
    }

    fn snapshot_graph(&self) -> Result<GraphSnapshot, String> {
        let mut nodes = self.store.node_query(NodeQuery {
            tags: vec![TAG_TASK.into()],
            exclude_tags: vec![TAG_STATUS_DONE.into()],
            limit: None,
            ..Default::default()
        })?;
        let locks = self.store.node_query(NodeQuery {
            tags: vec![TAG_LOCK.into()],
            limit: None,
            ..Default::default()
        })?;
        let mut seen_ids: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
        for l in locks {
            if seen_ids.insert(l.id.clone()) {
                nodes.push(l);
            }
        }
        let state_nodes = self.store.node_query(NodeQuery {
            tags: vec![TAG_STATE.into()],
            limit: None,
            ..Default::default()
        })?;
        for sn in state_nodes {
            if !sn.deleted && is_quota_state_node(&sn.id) && seen_ids.insert(sn.id.clone()) {
                nodes.push(sn);
            }
        }
        let mut edges = self.store.edge_list_kind(None, None, Some(EDGE_KIND_DEPENDS_ON))?;
        edges.extend(self.store.edge_list_kind(None, None, Some(EDGE_KIND_BLOCKS))?);
        edges.extend(self.store.edge_list_kind(None, None, Some(EDGE_KIND_CLAIMS))?);

        // Fetch any prerequisite nodes (e.g., `status:done` tasks or `goal` nodes) referenced by
        // dependency edges that were excluded from the active-task query.
        let mut missing_prereqs = Vec::new();
        for e in &edges {
            if let Some((_, prereq)) = dependency_pair(&e.src, &e.dst, &e.kind) {
                if seen_ids.insert(prereq.clone()) {
                    missing_prereqs.push(prereq);
                }
            }
        }
        for prereq_id in missing_prereqs {
            if let Some(n) = self.store.node_get(&prereq_id)? {
                if !n.deleted {
                    nodes.push(n);
                }
            }
        }

        let locks_sid = format_state_node_id(STORE_PRINCIPAL, STATE_LOCKS_INDEX)?;
        let lock_index: LockIndex = match self.store.node_get(&locks_sid)? {
            Some(n) if !n.deleted && !n.body.is_null() => serde_json::from_value(n.body)
                .map_err(|e| format!("corrupt {STATE_LOCKS_INDEX}: {e}"))?,
            _ => LockIndex::default(),
        };
        let running_workers: HashSet<String> = self
            .spawn
            .list(None, false)
            .into_iter()
            .filter(|c| c.running)
            .map(|c| c.principal)
            .collect();
        Ok((nodes, edges, lock_index, running_workers))
    }

    fn apply_external_pause_override(
        &self,
        caller: &Caller,
        ledger: &mut DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
        now_ms: i64,
    ) -> Result<bool, String> {
        let mut pending_resets: Vec<(String, (i64, u64))> = Vec::new();
        for sid in external_pause_state_ids(&caller.principal) {
            if let Some(node) = self.store.node_get(&sid)? {
                if node.deleted {
                    continue;
                }
                match node.body.get("paused").and_then(Value::as_bool) {
                    Some(true) => {
                        let reason = node
                            .body
                            .get("reason")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("external pause override");
                        if !ledger.circuit_open {
                            ledger.circuit_open = true;
                            ledger.circuit_opened_by_external_pause = true;
                            ledger.circuit_opened_at_ms = Some(now_ms);
                            ledger.circuit_reason = Some(reason.to_string());
                            self.save_ledger_if_dirty(ledger, saved_snapshot)?;
                            let _ = self.store.emit_event(
                                caller,
                                EVENT_TASK_CIRCUIT_OPEN,
                                &self.cfg.escalation_target,
                                Some(json!({
                                    "reason": reason,
                                    "source": "external_pause",
                                    "state_id": sid,
                                    "triggered_at_ms": now_ms,
                                })),
                            );
                        }
                        return Ok(true);
                    }
                    Some(false)
                        if node.body.get("reset_circuit").and_then(Value::as_bool)
                            == Some(true) =>
                    {
                        let stamp = (node.updated_at, node.version);
                        if ledger.consumed_circuit_resets.get(&sid).is_none_or(|prev| stamp > *prev)
                        {
                            pending_resets.push((sid, stamp));
                        }
                    }
                    _ => {}
                }
            }
        }
        if !pending_resets.is_empty() {
            let opened_at = ledger.circuit_opened_at_ms.unwrap_or(0);
            let mut reset_source: Option<String> = None;
            for (sid, stamp) in pending_resets {
                ledger.consumed_circuit_resets.insert(sid.clone(), stamp);
                if stamp.0 >= opened_at && reset_source.is_none() {
                    reset_source = Some(sid);
                }
            }
            if let Some(reset_sid) = reset_source {
                let was_open = ledger.circuit_open;
                if was_open || ledger.global_canary_failures > 0 {
                    ledger.circuit_open = false;
                    ledger.circuit_opened_by_external_pause = false;
                    ledger.circuit_opened_at_ms = None;
                    ledger.circuit_reason = None;
                    ledger.global_canary_failures = 0;
                }
                self.save_ledger_if_dirty(ledger, saved_snapshot)?;
                if was_open {
                    eprintln!("[task_dispatch] global circuit breaker reset via {reset_sid}");
                    let _ = self.store.emit_event(
                        caller,
                        EVENT_TASK_DISPATCH_RESUME,
                        &self.cfg.escalation_target,
                        Some(json!({
                            "source": "circuit_reset",
                            "state_id": reset_sid,
                            "resumed_at_ms": now_ms,
                        })),
                    );
                }
                return Ok(false);
            }
            self.save_ledger_if_dirty(ledger, saved_snapshot)?;
        }
        if ledger.circuit_open && ledger.circuit_opened_by_external_pause {
            ledger.circuit_open = false;
            ledger.circuit_opened_by_external_pause = false;
            ledger.circuit_opened_at_ms = None;
            ledger.circuit_reason = None;
            self.save_ledger_if_dirty(ledger, saved_snapshot)?;
            let _ = self.store.emit_event(
                caller,
                EVENT_TASK_DISPATCH_RESUME,
                &self.cfg.escalation_target,
                Some(json!({
                    "source": "external_pause_cleared",
                    "resumed_at_ms": now_ms,
                })),
            );
        }
        Ok(false)
    }

    fn apply_upgrade_circuit_auto_clear(
        &self,
        caller: &Caller,
        ledger: &mut DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
        now_ms: i64,
    ) -> Result<bool, String> {
        let Some(cur_rev) = self.effective_promotion_rev.as_deref() else {
            return Ok(false);
        };
        if ledger.last_promotion_rev.as_deref() == Some(cur_rev) {
            return Ok(false);
        }
        let mut graph_changed = false;
        let should_clear = !ledger.circuit_opened_by_external_pause
            && (ledger.circuit_open || ledger.global_canary_failures > 0);
        if should_clear {
            let was_open = ledger.circuit_open;
            ledger.circuit_open = false;
            ledger.circuit_opened_at_ms = None;
            ledger.circuit_reason = None;
            ledger.global_canary_failures = 0;

            if was_open {
                let blocked_tasks = self.store.node_query(NodeQuery {
                    tags: vec![TAG_TASK.into(), TAG_CIRCUIT_OPEN.into()],
                    exclude_tags: vec![TAG_STATUS_DONE.into()],
                    limit: None,
                    ..Default::default()
                })?;
                for task in blocked_tasks {
                    if task.deleted
                        || status_of(&task.tags, &task.body).as_deref() != Some("blocked")
                        || !has_tag(&task.tags, TAG_PARKED)
                    {
                        continue;
                    }
                    let is_canary_parked =
                        task.body.get("parked_stage").and_then(Value::as_str) == Some("canary");
                    if !is_canary_parked {
                        continue;
                    }
                    if let Some(rec) = ledger.tasks.get_mut(&task.id) {
                        rec.parked = false;
                        rec.consecutive_failures = 0;
                        rec.next_retry_at_ms = None;
                        rec.last_error = None;
                    }
                    let mut next_tags: Vec<String> = task
                        .tags
                        .iter()
                        .filter(|t| *t != TAG_PARKED && *t != TAG_CIRCUIT_OPEN)
                        .cloned()
                        .collect();
                    next_tags = replace_status_tag(&next_tags, "approved");
                    let mut body = if task.body.is_object() { task.body.clone() } else { json!({}) };
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("circuit_open");
                        obj.remove("parked_reason");
                        obj.remove("parked_stage");
                        obj.remove("last_canary_error");
                        obj.remove("next_canary_retry_at_ms");
                        obj.insert("status".into(), json!("approved"));
                        obj.insert("consecutive_failures".into(), json!(0));
                    }
                    let pre = [Precondition::NodeVersion {
                        id: task.id.clone(),
                        expected: task.version,
                    }];
                    let ops = [CommitOp::PutNode {
                        id: Some(task.id.clone()),
                        tags: next_tags,
                        owner: preserve_node_owner(&task, caller),
                        body,
                    }];
                    match self.store.commit_as(caller, &pre, &ops) {
                        Ok(_) => graph_changed = true,
                        Err(err) => {
                            eprintln!(
                                "[task_dispatch] upgrade auto-clear failed to restore '{}': {err}",
                                task.id
                            );
                        }
                    }
                }

                eprintln!(
                    "[task_dispatch] global circuit breaker auto-cleared on upgrade ({:?} -> {cur_rev})",
                    ledger.last_promotion_rev
                );
                let _ = self.store.emit_event(
                    caller,
                    EVENT_TASK_DISPATCH_RESUME,
                    &self.cfg.escalation_target,
                    Some(json!({
                        "source": "upgrade_auto_clear",
                        "previous_rev": ledger.last_promotion_rev,
                        "promotion_rev": cur_rev,
                        "resumed_at_ms": now_ms,
                    })),
                );
            }
        }
        ledger.last_promotion_rev = Some(cur_rev.to_string());
        self.save_ledger_if_dirty(ledger, saved_snapshot)?;
        Ok(graph_changed)
    }

    fn recover_interrupted_worker_task(
        &self,
        caller: &Caller,
        ledger: &mut DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
        task_id: &str,
        worker_id: &str,
    ) -> Result<(), String> {
        self.release_task_lock(caller, task_id);
        let fresh = self.store.node_get(task_id)?;
        if let Some(rec) = ledger.tasks.get_mut(task_id) {
            if let Some(ref node) = fresh {
                if !node.deleted {
                    rec.sync_from_task_body(&node.body);
                }
            }
            rec.next_retry_at_ms = None;
            rec.last_error = None;
        }
        self.save_ledger_if_dirty(ledger, saved_snapshot)?;

        if let Some(fresh) = fresh {
            if !fresh.deleted && status_of(&fresh.tags, &fresh.body).as_deref() == Some("in_progress")
            {
                self.transition_task_status(caller, &fresh, "todo", &[], |body| {
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("dispatched_worker");
                        obj.remove("dispatched_model");
                        obj.remove("auto_dispatched");
                        obj.remove("parked_stage");
                    }
                    body["last_dispatch_deferred"] =
                        json!("supervisor restart recovery; re-queued");
                })?;
            }
        }

        let worker_bare = strip_agent_prefix(worker_id);
        if let Ok(Some(actor)) = crate::actors::actor_get(&self.store, worker_bare) {
            if crate::is_ephemeral_agent(&actor) && !is_paged_out_actor(&actor) {
                let _ = crate::actors::mark_actor_retired_as(
                    &self.store,
                    Some(&Caller::new(worker_bare)),
                    worker_bare,
                    Some("supervisor_restart_recovery"),
                );
                let has_other_active_task = match self.store.node_query(NodeQuery {
                    tags: vec![TAG_TASK.into()],
                    ..Default::default()
                }) {
                    Ok(nodes) => nodes.iter().any(|n| {
                        !n.deleted
                            && n.id != task_id
                            && matches!(
                                status_of(&n.tags, &n.body).as_deref(),
                                Some("in_progress" | "in_review" | "approved")
                            )
                            && (strip_agent_prefix(&n.owner) == worker_bare
                                || n.body
                                    .get("dispatched_worker")
                                    .and_then(Value::as_str)
                                    .map(strip_agent_prefix)
                                    == Some(worker_bare))
                    }),
                    Err(_) => true,
                };
                if !has_other_active_task {
                    let _ = crate::actors::actor_delete(
                        &self.store,
                        &Caller::new(worker_bare),
                        worker_bare,
                    );
                }
            }
        }
        Ok(())
    }

    /// Durably records a verified `submitted_cl` on both the task node and [`DispatchLedger`]
    /// *before* canary verification / LKG promotion runs so a `TempFail` or supervisor restart
    /// during promotion never loses `submitted_cl` or re-submits the change.
    fn persist_submitted_cl(&self, task_id: &str, submitted_cl: u64) -> Result<Option<Node>, String> {
        let caller = self.caller();
        let _lg = lock_or_recover(&self.ledger_lock);
        let mut ledger = self.load_ledger()?;
        let mut snap = Some(ledger.clone());
        {
            let rec = ledger.tasks.entry(task_id.to_string()).or_default();
            rec.submitted_cl = Some(submitted_cl);
            rec.pending_cl = None;
        }
        self.save_ledger_if_dirty(&ledger, &mut snap)?;
        if let Some(fresh) = self.store.node_get(task_id)? {
            if !fresh.deleted {
                let already_saved = task_submitted_cl(&fresh.body) == Some(submitted_cl)
                    && task_pending_cl(&fresh.body).is_none()
                    && fresh.body.get("cl_verified").and_then(Value::as_bool) == Some(true);
                if already_saved {
                    return Ok(Some(fresh));
                }
                let cur_status =
                    status_of(&fresh.tags, &fresh.body).unwrap_or_else(|| "approved".into());
                self.transition_task_status(&caller, &fresh, &cur_status, &[], |body| {
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("pending_cl");
                        obj.remove("last_submit_error");
                        obj.remove("needs_redispatch");
                    }
                    body["submitted_cl"] = json!(submitted_cl);
                    body["cl_verified"] = json!(true);
                })?;
                return self.store.node_get(task_id);
            }
        }
        Ok(None)
    }

    async fn execute_promotion_pipeline(&self, approved_task: &Node) -> PromotionOutcome {
        if task_is_already_shipped(&approved_task.body)
            && task_submitted_cl(&approved_task.body).is_none()
        {
            if task_pending_cl(&approved_task.body).is_some() {
                return PromotionOutcome::Failed(GateError::SubmitFailed(format!(
                    "task '{}' sets resolution=\"{RESOLUTION_ALREADY_SHIPPED}\" while pending_cl is still set; clear pending_cl or resolution",
                    approved_task.id
                )));
            }
            return PromotionOutcome::AlreadyShipped;
        }

        let mut task_for_promote = approved_task.clone();
        let mut submitted_cl = task_submitted_cl(&approved_task.body);
        match self.gate.submit(approved_task).await {
            Ok(Some(sub)) => {
                if sub.submitted_cl == 0 {
                    return PromotionOutcome::Failed(GateError::SubmitFailed(
                        "submit receipt returned submitted_cl=0".into(),
                    ));
                }
                submitted_cl = Some(sub.submitted_cl);
                match self.persist_submitted_cl(&approved_task.id, sub.submitted_cl) {
                    Ok(Some(updated)) => task_for_promote = updated,
                    Ok(None) => {
                        if let Some(obj) = task_for_promote.body.as_object_mut() {
                            obj.remove("pending_cl");
                            obj.insert("submitted_cl".into(), json!(sub.submitted_cl));
                            obj.insert("cl_verified".into(), json!(true));
                        }
                    }
                    Err(err) => {
                        return PromotionOutcome::Failed(GateError::TempFail(format!(
                            "submitted {} but failed persisting submitted_cl on task '{}': {err}",
                            sub.submitted_cl, approved_task.id
                        )));
                    }
                }
            }
            Ok(None) => {}
            Err(err) => return PromotionOutcome::Failed(err),
        }

        match self.gate.verify_and_promote(&task_for_promote).await {
            Ok(mut receipt) => {
                let expected_sub = receipt
                    .submitted_cl
                    .or(submitted_cl)
                    .or_else(|| task_submitted_cl(&task_for_promote.body));
                receipt.submitted_cl = expected_sub;
                if let Some(sub_cl) = expected_sub {
                    if receipt.dev_verified_cl.is_none_or(|dev_cl| dev_cl < sub_cl) {
                        return PromotionOutcome::Failed(GateError::Fatal(format!(
                            "refusing to mark '{}' done: dev_verified CL {:?} is older than or missing for submitted_cl {sub_cl}",
                            approved_task.id, receipt.dev_verified_cl
                        )));
                    }
                }
                PromotionOutcome::Promoted(receipt)
            }
            Err(err) => PromotionOutcome::Failed(err),
        }
    }

    fn apply_promotion_outcome(
        &self,
        ctx: &mut PromotionCtx<'_>,
        task_id: &str,
        outcome: PromotionOutcome,
    ) -> Result<(), String> {
        let PromotionCtx { caller, ledger, saved_snapshot, now_ms, report } = ctx;
        let caller = *caller;
        let now_ms = *now_ms;
        match outcome {
            PromotionOutcome::AlreadyShipped => {
                if let Some(rec) = ledger.tasks.get_mut(task_id) {
                    rec.consecutive_failures = 0;
                    rec.next_retry_at_ms = None;
                    rec.last_error = None;
                    rec.pending_cl = None;
                }
                self.save_ledger_if_dirty(ledger, saved_snapshot)?;
                if let Some(fresh) = self.store.node_get(task_id)? {
                    if !fresh.deleted {
                        self.transition_task_status(caller, &fresh, "done", &[], |body| {
                            if let Some(obj) = body.as_object_mut() {
                                obj.remove("last_canary_deferred");
                                obj.remove("next_canary_retry_at_ms");
                                obj.remove("last_submit_error");
                                obj.remove("needs_redispatch");
                                obj.remove("parked_stage");
                                obj.remove("promotion_receipt");
                            }
                            body["resolution"] = json!(RESOLUTION_ALREADY_SHIPPED);
                            body["completed_at_ms"] = json!(now_epoch_ms());
                        })?;
                    }
                }
                self.release_task_lock(caller, task_id);
                report.skipped_already_shipped.push(task_id.to_string());
            }
            PromotionOutcome::Promoted(receipt) => {
                if let Some(rec) = ledger.tasks.get_mut(task_id) {
                    rec.consecutive_failures = 0;
                    rec.next_retry_at_ms = None;
                    rec.last_error = None;
                    if let Some(sub_cl) = receipt.submitted_cl {
                        rec.submitted_cl = Some(sub_cl);
                        rec.pending_cl = None;
                    }
                }
                ledger.global_canary_failures = 0;
                self.save_ledger_if_dirty(ledger, saved_snapshot)?;
                let sub_cl = receipt.submitted_cl;
                if let Some(fresh) = self.store.node_get(task_id)? {
                    if !fresh.deleted {
                        self.transition_task_status(caller, &fresh, "done", &[], |body| {
                            if let Some(obj) = body.as_object_mut() {
                                obj.remove("last_canary_deferred");
                                obj.remove("next_canary_retry_at_ms");
                                obj.remove("last_submit_error");
                                obj.remove("needs_redispatch");
                                obj.remove("parked_stage");
                                if sub_cl.is_some() {
                                    obj.remove("pending_cl");
                                }
                            }
                            if let Some(cl) = sub_cl {
                                body["submitted_cl"] = json!(cl);
                                body["cl_verified"] = json!(true);
                            }
                            body["promotion_receipt"] = json!(receipt);
                            body["promoted_at_ms"] = json!(now_epoch_ms());
                        })?;
                    }
                }
                self.release_task_lock(caller, task_id);
                let mut ev_payload = json!({ "task_id": task_id });
                if let Some(cl) = sub_cl {
                    ev_payload["submitted_cl"] = json!(cl);
                }
                let _ = self.store.emit_event(
                    caller,
                    EVENT_TASK_PROMOTED,
                    &format!("node:{task_id}"),
                    Some(ev_payload),
                );
                report.promoted.push(task_id.to_string());
            }
            PromotionOutcome::Failed(GateError::TempFail(reason)) => {
                let mut defer_ctx =
                    PromotionCtx { caller, ledger, saved_snapshot, now_ms, report };
                self.handle_canary_deferral(&mut defer_ctx, task_id, &reason)?;
            }
            PromotionOutcome::Failed(GateError::SubmitFailed(err)) => {
                let reason = format!("submit failed: {err}");
                self.handle_task_failure(
                    caller,
                    ledger,
                    saved_snapshot,
                    TaskFailure {
                        now_ms,
                        task_id,
                        reason: &reason,
                        kind: FailureKind::Submit,
                        apply_backoff: true,
                        release_lock: true,
                        best_effort_node_update: false,
                    },
                    report,
                )?;
            }
            PromotionOutcome::Failed(GateError::Fatal(err)) => {
                let reason = format!("canary/LKG promotion failed: {err}");
                self.handle_task_failure(
                    caller,
                    ledger,
                    saved_snapshot,
                    TaskFailure {
                        now_ms,
                        task_id,
                        reason: &reason,
                        kind: FailureKind::Canary,
                        apply_backoff: true,
                        release_lock: true,
                        best_effort_node_update: false,
                    },
                    report,
                )?;
            }
        }
        Ok(())
    }

    /// Runs one bounded dispatch & promotion sweep.
    pub async fn run_once(&self) -> Result<DispatchSweepReport, String> {
        self.run_sweep(false).await
    }

    async fn run_sweep(&self, spawn_bg_promotions: bool) -> Result<DispatchSweepReport, String> {
        let now_ms = now_epoch_ms();
        let caller = self.caller();
        let (mut nodes, mut ledger, mut saved_snapshot, mut plan, mut report, supervisor_restarted) = {
            let _lg = lock_or_recover(&self.ledger_lock);
            let (mut nodes, mut edges, mut lock_index, mut running_workers) =
                self.snapshot_graph()?;
            let mut ledger = self.load_ledger()?;
            let mut saved_snapshot = Some(ledger.clone());
            self.apply_external_pause_override(&caller, &mut ledger, &mut saved_snapshot, now_ms)?;
            if self.apply_upgrade_circuit_auto_clear(
                &caller,
                &mut ledger,
                &mut saved_snapshot,
                now_ms,
            )? {
                let fresh = self.snapshot_graph()?;
                nodes = fresh.0;
                edges = fresh.1;
                lock_index = fresh.2;
                running_workers = fresh.3;
            }

            let supervisor_restarted =
                ledger.active_boot_token.as_deref() != Some(self.boot_token.as_str());

            let plan = plan_dispatch_cycle(
                now_ms,
                &self.cfg,
                &nodes,
                &lock_index,
                &edges,
                &running_workers,
                &ledger,
            );
            if supervisor_restarted
                && (!plan.stale_failures.is_empty()
                    || !plan.promotions.is_empty()
                    || !plan.dispatches.is_empty()
                    || ledger != DispatchLedger::default())
            {
                ledger.active_boot_token = Some(self.boot_token.clone());
                self.save_ledger_if_dirty(&ledger, &mut saved_snapshot)?;
            }
            let report = DispatchSweepReport {
                swept_at_ms: now_ms,
                active_in_flight: plan.active_in_flight,
                deferred_lock_conflicts: plan.deferred_lock_conflicts.clone(),
                deferred_wip_cap: plan.deferred_wip_cap.clone(),
                deferred_blocked: plan.deferred_blocked.clone(),
                deferred_cooldown: plan.deferred_cooldown.clone(),
                global_circuit_open: ledger.circuit_open,
                global_circuit_reason: ledger.circuit_reason.clone(),
                ..Default::default()
            };
            (nodes, ledger, saved_snapshot, plan, report, supervisor_restarted)
        };

        for orphan_lock_id in &plan.orphan_locks {
            self.release_lock_node(&caller, orphan_lock_id);
        }

        if !plan.stale_failures.is_empty() {
            let _lg = lock_or_recover(&self.ledger_lock);
            ledger = self.load_ledger()?;
            saved_snapshot = Some(ledger.clone());
            for stale in &plan.stale_failures {
                if supervisor_restarted {
                    self.recover_interrupted_worker_task(
                        &caller,
                        &mut ledger,
                        &mut saved_snapshot,
                        &stale.task_id,
                        &stale.worker_id,
                    )?;
                } else {
                    let reason = format!(
                        "worker '{}' exited without completing review handoff",
                        stale.worker_id
                    );
                    self.handle_task_failure(
                        &caller,
                        &mut ledger,
                        &mut saved_snapshot,
                        TaskFailure {
                            now_ms,
                            task_id: &stale.task_id,
                            reason: &reason,
                            kind: FailureKind::Dispatch,
                            apply_backoff: false,
                            release_lock: true,
                            best_effort_node_update: false,
                        },
                        &mut report,
                    )?;
                }
            }
        }

        if spawn_bg_promotions {
            // Launch at most one non-blocking background promotion task while continuing
            // immediately to dispatch disjoint `status:todo` tasks.
            let next_promo = if !ledger.circuit_open {
                let in_flight = lock_or_recover(&self.in_flight_promotions);
                if in_flight.is_empty() {
                    plan.promotions.iter().find(|t| !in_flight.contains(&t.id)).cloned()
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(approved_task) = next_promo {
                let task_id = approved_task.id.clone();
                let should_spawn = {
                    let mut in_flight = lock_or_recover(&self.in_flight_promotions);
                    if in_flight.is_empty() {
                        in_flight.insert(task_id.clone());
                        true
                    } else {
                        false
                    }
                };
                if should_spawn {
                    let this = self.clone();
                    tokio::spawn(async move {
                        struct InFlightGuard {
                            set: Arc<std::sync::Mutex<HashSet<String>>>,
                            wake: Arc<tokio::sync::Notify>,
                            id: String,
                        }
                        impl Drop for InFlightGuard {
                            fn drop(&mut self) {
                                let mut s = lock_or_recover(&self.set);
                                s.remove(&self.id);
                                drop(s);
                                self.wake.notify_one();
                            }
                        }
                        let _guard = InFlightGuard {
                            set: this.in_flight_promotions.clone(),
                            wake: this.bg_wake.clone(),
                            id: task_id.clone(),
                        };
                        let res = this.execute_promotion_pipeline(&approved_task).await;
                        let caller = this.caller();
                        let _lg = lock_or_recover(&this.ledger_lock);
                        match this.load_ledger() {
                            Ok(mut bg_ledger) => {
                                let mut bg_snap = Some(bg_ledger.clone());
                                let mut bg_rep = DispatchSweepReport::default();
                                let mut bg_ctx = PromotionCtx {
                                    caller: &caller,
                                    ledger: &mut bg_ledger,
                                    saved_snapshot: &mut bg_snap,
                                    now_ms: now_epoch_ms(),
                                    report: &mut bg_rep,
                                };
                                if let Err(err) =
                                    this.apply_promotion_outcome(&mut bg_ctx, &task_id, res)
                                {
                                    eprintln!(
                                        "[task_dispatch] background promotion commit failed for '{task_id}': {err}"
                                    );
                                }
                            }
                            Err(err) => {
                                eprintln!(
                                    "[task_dispatch] background promotion ledger load failed for '{task_id}': {err}"
                                );
                            }
                        }
                    });
                }
            }
        } else {
            for approved_task in &plan.promotions {
                if ledger.circuit_open {
                    break;
                }
                let res = self.execute_promotion_pipeline(approved_task).await;
                let _lg = lock_or_recover(&self.ledger_lock);
                // Reload ledger because `execute_promotion_pipeline` may have persisted
                // `submitted_cl` before running canary verification/promotion.
                ledger = self.load_ledger()?;
                saved_snapshot = Some(ledger.clone());
                let mut promo_ctx = PromotionCtx {
                    caller: &caller,
                    ledger: &mut ledger,
                    saved_snapshot: &mut saved_snapshot,
                    now_ms,
                    report: &mut report,
                };
                self.apply_promotion_outcome(&mut promo_ctx, &approved_task.id, res)?;
            }
        }

        // If Phase 1 cleaned orphan locks, promoted tasks, or processed stale failures, re-plan
        // Phase 2 dispatches against the updated graph and ledger state.
        if !plan.orphan_locks.is_empty()
            || (!spawn_bg_promotions && !plan.promotions.is_empty())
            || !plan.stale_failures.is_empty()
        {
            let _lg = lock_or_recover(&self.ledger_lock);
            let fresh = self.snapshot_graph()?;
            nodes = fresh.0;
            let edges = fresh.1;
            let lock_index = fresh.2;
            let running_workers = fresh.3;
            plan = plan_dispatch_cycle(
                now_ms,
                &self.cfg,
                &nodes,
                &lock_index,
                &edges,
                &running_workers,
                &ledger,
            );
            report.active_in_flight = plan.active_in_flight;
            report.deferred_lock_conflicts = plan.deferred_lock_conflicts.clone();
            report.deferred_wip_cap = plan.deferred_wip_cap.clone();
            report.deferred_blocked = plan.deferred_blocked.clone();
            report.deferred_cooldown = plan.deferred_cooldown.clone();
        }
        report.global_circuit_open = ledger.circuit_open;
        report.global_circuit_reason = ledger.circuit_reason.clone();

        let node_by_id: HashMap<&str, &Node> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        for item in plan.dispatches {
            if ledger.circuit_open {
                break;
            }
            let Some(task) = node_by_id.get(item.task_id.as_str()).copied() else {
                continue;
            };
            let model = item.model.clone().or_else(|| resolve_dispatch_model(task, &self.cfg));
            let lock_id = lock_node_id_for_task(&task.id);
            let mut next_tags = replace_status_tag(&task.tags, "in_progress");
            next_tags = normalize_tags(&next_tags).unwrap_or(next_tags);
            let mut next_body = if task.body.is_object() { task.body.clone() } else { json!({}) };
            let prior_rec = ledger.tasks.get(&task.id).cloned();
            let ledger_failures = prior_rec.as_ref().map_or(0, |r| r.consecutive_failures);
            let carried_pending_cl = task_pending_cl(&task.body).or_else(|| {
                if task_is_already_shipped(&task.body) || task_submitted_cl(&task.body).is_some() {
                    None
                } else {
                    prior_rec.as_ref().and_then(|r| r.pending_cl.clone())
                }
            });
            let prior_ws_id = opt_trimmed_str(task.body.get("workspace_id").and_then(Value::as_str))
                .map(str::to_string)
                .or_else(|| prior_rec.as_ref().and_then(|r| r.last_workspace_id.clone()));
            let prior_ws_path =
                opt_trimmed_str(task.body.get("workspace_path").and_then(Value::as_str))
                    .map(str::to_string)
                    .or_else(|| prior_rec.as_ref().and_then(|r| r.last_workspace_path.clone()));
            let prior_error = opt_trimmed_str(
                task.body.get("last_submit_error").and_then(Value::as_str),
            )
            .or_else(|| opt_trimmed_str(task.body.get("last_dispatch_error").and_then(Value::as_str)))
            .map(str::to_string)
            .or_else(|| prior_rec.as_ref().and_then(|r| r.last_error.clone()));
            if let Some(obj) = next_body.as_object_mut() {
                obj.remove("last_dispatch_deferred");
                obj.remove("needs_redispatch");
                obj.remove("circuit_open");
                obj.remove("parked_reason");
                obj.remove("parked_stage");
                if ledger_failures == 0 {
                    obj.remove("last_dispatch_error");
                    obj.remove("last_submit_error");
                    obj.remove("consecutive_failures");
                }
                if let Some(ref cl) = carried_pending_cl {
                    obj.insert("pending_cl".into(), json!(cl));
                }
                if let Some(ref ws_id) = prior_ws_id {
                    obj.entry("workspace_id").or_insert_with(|| json!(ws_id));
                }
                if let Some(ref ws_path) = prior_ws_path {
                    obj.entry("workspace_path").or_insert_with(|| json!(ws_path));
                }
            }
            next_body["status"] = json!("in_progress");
            next_body["auto_dispatched"] = json!(true);
            next_body["dispatched_worker"] = json!(item.worker_id);
            if let Some(ref m) = model {
                next_body["dispatched_model"] = json!(m);
            }
            next_body["sandbox_tier"] = json!("dev");
            next_body["file_scopes"] = json!(item.scopes);

            let mut lock_body = json!({
                "paths": item.scopes,
                "mode": dispatch_lock_mode(&self.cfg),
                "task_id": task.id,
                "worker": item.worker_id,
                "ttl_ms": self.cfg.lock_ttl_ms,
            });
            if self.cfg.lock_ttl_ms > 0 {
                lock_body["expires_at_ms"] = json!(now_ms.saturating_add(self.cfg.lock_ttl_ms));
            }
            let ops = vec![
                CommitOp::PutNode {
                    id: Some(lock_id.clone()),
                    tags: vec![TAG_LOCK.into()],
                    owner: caller.principal.clone(),
                    body: lock_body,
                },
                CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: caller.principal.clone(),
                    dst: Handle::Node(lock_id),
                    kind: Some(EDGE_KIND_CLAIMS.into()),
                },
                CommitOp::PutNode {
                    id: Some(task.id.clone()),
                    tags: next_tags,
                    owner: preserve_node_owner(task, &caller),
                    body: next_body,
                },
            ];
            let pre =
                vec![Precondition::NodeVersion { id: task.id.clone(), expected: task.version }];
            match self.store.commit_as(&caller, &pre, &ops) {
                Ok(_) => {}
                Err(CommitError::PreconditionFailed(msg)) => {
                    eprintln!(
                        "[task_dispatch] task '{}' claim CAS conflict skipped ({msg}); will re-read on next sweep",
                        task.id
                    );
                    continue;
                }
                Err(err) => {
                    let moved_past_todo = match self.store.node_get(&task.id)? {
                        None => true,
                        Some(fresh) => {
                            let st = status_of(&fresh.tags, &fresh.body);
                            let st = st.as_deref().unwrap_or("todo");
                            fresh.deleted
                                || !(st == "todo"
                                    || (st == "in_progress" && task_needs_redispatch(&fresh.body)))
                        }
                    };
                    if moved_past_todo {
                        eprintln!(
                            "[task_dispatch] task '{}' claim race skipped ({err}); task moved past todo",
                            task.id
                        );
                        continue;
                    }
                    let err_str = err.to_string();
                    if let Some(deferral) = classify_transient_veto(&err_str) {
                        eprintln!("[task_dispatch] task '{}' claim deferred ({err_str})", task.id);
                        match deferral {
                            DispatchDeferral::PoolCap => {
                                report.deferred_pool_cap.push(task.id.clone());
                            }
                            DispatchDeferral::Cooldown => {
                                report.deferred_cooldown.push(task.id.clone());
                            }
                        }
                        continue;
                    }
                    let reason = format!("claim commit failed: {err_str}");
                    self.handle_task_failure(
                        &caller,
                        &mut ledger,
                        &mut saved_snapshot,
                        TaskFailure {
                            now_ms,
                            task_id: &task.id,
                            reason: &reason,
                            kind: FailureKind::Dispatch,
                            apply_backoff: true,
                            release_lock: false,
                            best_effort_node_update: true,
                        },
                        &mut report,
                    )?;
                    continue;
                }
            }

            let attempt = ledger.tasks.get(&task.id).map_or(1, |r| r.dispatch_attempts + 1);
            let mut env = BTreeMap::new();
            env.insert("IMP_TIER".into(), "dev".into());
            env.insert("IMP_TASK_ID".into(), task.id.clone());
            env.insert("IMP_FILE_SCOPES".into(), item.scopes.join(","));
            if let Some(ref cl) = carried_pending_cl {
                env.insert("IMP_PENDING_CL".into(), cl.clone());
            }
            let reused_ws_path = if self.cfg.dev_workspace.is_some() {
                prior_ws_path.as_deref().filter(|p| {
                    let path = Path::new(p);
                    path.is_dir() && self.spawn.allows_child_cwd(path)
                })
            } else {
                None
            };
            let (cwd, workspace) = match reused_ws_path {
                Some(path) => (Some(path.to_string()), None),
                None => (
                    None,
                    self.cfg.dev_workspace.clone().map(|mut ws| {
                        ws.name = Some(workspace_name_for_task(&task.id, attempt));
                        ws
                    }),
                ),
            };
            let scheme = self.cfg.worker_target_scheme.trim();
            let inproc = scheme.eq_ignore_ascii_case(INPROC_SCHEME).then_some(InprocOptions {
                fork_mode: InprocForkMode::Cold,
                ..Default::default()
            });
            let mut spawn_meta = json!({
                "sandbox_tier": "dev",
                "task_id": task.id,
                "file_scopes": item.scopes,
                "ephemeral": true,
                "lifecycle": "ephemeral",
            });
            if reused_ws_path.is_some() {
                if let Some(ref ws_id) = prior_ws_id {
                    spawn_meta["workspace_id"] = json!(ws_id);
                }
            }
            if let Some(ref cl) = carried_pending_cl {
                spawn_meta["pending_cl"] = json!(cl);
            }
            let retry_ctx = RetryContext {
                attempt,
                pending_cl: carried_pending_cl.as_deref(),
                workspace_id: prior_ws_id.as_deref(),
                workspace_path: prior_ws_path.as_deref(),
                reused_workspace: reused_ws_path.is_some(),
                last_error: prior_error.as_deref(),
            };
            let spawn_args = AgentSpawnArgs {
                target: Some(format!("{scheme}://{}", item.worker_id)),
                principal: Some(item.worker_id.clone()),
                inproc,
                role: Some(self.cfg.default_worker_role.clone()),
                model: model.clone(),
                prompt: Some(format_worker_prompt(
                    task,
                    &item.worker_id,
                    &item.scopes,
                    self.cfg.require_review_approval,
                    &retry_ctx,
                )),
                cwd,
                workspace,
                env: Some(env),
                channel: extract_task_channel(task),
                tags: Some(build_worker_spawn_tags(task)),
                meta: Some(spawn_meta),
                keep_alive: Some(false),
                ..Default::default()
            };

            match self.spawn.tool_spawn(spawn_args).await {
                Ok(reply) => {
                    let spawned_ws_id = opt_trimmed_str(
                        reply
                            .get("workspace_id")
                            .or_else(|| reply.get("workspace").and_then(|w| w.get("id")))
                            .and_then(Value::as_str),
                    )
                    .map(str::to_string)
                    .or_else(|| reused_ws_path.and(prior_ws_id.as_deref()).map(str::to_string));
                    let spawned_ws_path = opt_trimmed_str(
                        reply
                            .get("workspace")
                            .and_then(|w| w.get("path"))
                            .or_else(|| {
                                (spawned_ws_id.is_some() || reused_ws_path.is_some())
                                    .then(|| reply.get("cwd"))
                                    .flatten()
                            })
                            .and_then(Value::as_str),
                    )
                    .map(str::to_string)
                    .or_else(|| reused_ws_path.map(str::to_string));
                    {
                        let _lg = lock_or_recover(&self.ledger_lock);
                        ledger = self.load_ledger()?;
                        saved_snapshot = Some(ledger.clone());
                        let rec = ledger.tasks.entry(task.id.clone()).or_default();
                        rec.dispatch_attempts = attempt;
                        rec.next_retry_at_ms = None;
                        rec.last_worker = Some(item.worker_id.clone());
                        rec.last_dispatched_ms = Some(now_ms);
                        if let Some(ref cl) = carried_pending_cl {
                            rec.pending_cl = Some(cl.clone());
                        }
                        rec.record_workspace(spawned_ws_id.as_deref(), spawned_ws_path.as_deref());
                        self.save_ledger_if_dirty(&ledger, &mut saved_snapshot)?;
                    }
                    if spawned_ws_id.is_some() || spawned_ws_path.is_some() {
                        if let Ok(Some(fresh)) = self.store.node_get(&task.id) {
                            let id_changed = spawned_ws_id.as_deref().is_some_and(|id| {
                                fresh.body.get("workspace_id").and_then(Value::as_str) != Some(id)
                            });
                            let path_changed = spawned_ws_path.as_deref().is_some_and(|p| {
                                fresh.body.get("workspace_path").and_then(Value::as_str) != Some(p)
                            });
                            if !fresh.deleted && (id_changed || path_changed) {
                                let cur_status = status_of(&fresh.tags, &fresh.body)
                                    .unwrap_or_else(|| "in_progress".into());
                                let _ = self.transition_task_status(
                                    &caller,
                                    &fresh,
                                    &cur_status,
                                    &[],
                                    |body| {
                                        if let Some(ref id) = spawned_ws_id {
                                            body["workspace_id"] = json!(id);
                                        }
                                        if let Some(ref p) = spawned_ws_path {
                                            body["workspace_path"] = json!(p);
                                        }
                                    },
                                );
                            }
                        }
                    }
                    let mut payload = json!({
                        "task_id": task.id,
                        "worker_id": item.worker_id,
                        "scopes": item.scopes,
                        "sandbox_tier": "dev",
                    });
                    if let Some(ref m) = model {
                        payload["model"] = json!(m);
                    }
                    let _ = self.store.emit_event(
                        &caller,
                        EVENT_TASK_DISPATCHED,
                        &format!("node:{}", task.id),
                        Some(payload),
                    );
                    report.dispatched.push(item);
                }
                Err(spawn_err) => {
                    if let Some(deferral) = classify_transient_veto(&spawn_err) {
                        eprintln!(
                            "[task_dispatch] task '{}' spawn deferred ({spawn_err})",
                            task.id
                        );
                        self.rollback_deferred_claim(
                            &caller,
                            &task.id,
                            &item.worker_id,
                            &spawn_err,
                        )?;
                        match deferral {
                            DispatchDeferral::PoolCap => {
                                report.deferred_pool_cap.push(task.id.clone());
                            }
                            DispatchDeferral::Cooldown => {
                                report.deferred_cooldown.push(task.id.clone());
                            }
                        }
                        continue;
                    }
                    let _lg = lock_or_recover(&self.ledger_lock);
                    ledger = self.load_ledger()?;
                    saved_snapshot = Some(ledger.clone());
                    let rec = ledger.tasks.entry(task.id.clone()).or_default();
                    rec.dispatch_attempts = attempt;
                    let reason = format!("worker spawn failed: {spawn_err}");
                    self.handle_task_failure(
                        &caller,
                        &mut ledger,
                        &mut saved_snapshot,
                        TaskFailure {
                            now_ms,
                            task_id: &task.id,
                            reason: &reason,
                            kind: FailureKind::Dispatch,
                            apply_backoff: true,
                            release_lock: true,
                            best_effort_node_update: false,
                        },
                        &mut report,
                    )?;
                }
            }
        }

        {
            let _lg = lock_or_recover(&self.ledger_lock);
            self.save_ledger_if_dirty(&ledger, &mut saved_snapshot)?;
        }
        if let Err(err) = self.reap_stale_ephemeral_workers(now_ms, &mut report).await {
            eprintln!("[task_dispatch] ephemeral worker reap sweep skipped: {err}");
        }
        if let Err(err) = self.gc_stale_workspaces(now_ms, &mut report).await {
            eprintln!("[task_dispatch] workspace GC sweep skipped: {err}");
        }
        Ok(report)
    }

    /// Reaps exited ephemeral task workers owned by this supervisor whose bound task(s) are
    /// terminal (`done`/`cancelled`/`closed`/`archived`), `blocked`, requeued to `todo`,
    /// superseded by a newer `dispatched_worker`, or deleted — plus already-offline unbound
    /// ephemeral workers with zero open work. Never touches standing (`keep_alive`/`user_created`/
    /// `lead`/`reviewer`/`chat`), paged-out, lock-holding, or currently running workers, and
    /// preserves all task history, conversation threads, and trace/telemetry event attribution.
    async fn reap_stale_ephemeral_workers(
        &self,
        now_ms: i64,
        report: &mut DispatchSweepReport,
    ) -> Result<(), String> {
        let caller = self.caller();
        let self_principal = caller.principal.clone();
        let self_bare = strip_agent_prefix(&self_principal).to_string();
        let running_workers: HashSet<String> = self
            .spawn
            .list(None, false)
            .into_iter()
            .filter(|c| c.running)
            .map(|c| strip_agent_prefix(&c.principal).to_string())
            .collect();
        let in_flight_promos = lock_or_recover(&self.in_flight_promotions).clone();

        let agents = agent_list(&self.store, None, None)?;
        let nodes = self.store.node_query(NodeQuery::default())?;
        let mut nodes_by_id: HashMap<&str, &Node> = HashMap::new();
        let mut open_counts: HashMap<String, usize> = HashMap::new();
        let mut open_task_ids: HashMap<String, Vec<String>> = HashMap::new();
        for n in &nodes {
            if n.deleted {
                continue;
            }
            nodes_by_id.insert(n.id.as_str(), n);
            if !is_infra_node(n) && !is_terminal_node(n) {
                let owner = strip_agent_prefix(&n.owner).to_string();
                if !owner.is_empty() {
                    *open_counts.entry(owner.clone()).or_insert(0) += 1;
                    if n.has_tag(TAG_TASK) {
                        open_task_ids.entry(owner).or_default().push(n.id.clone());
                    }
                }
            }
        }
        let locks = collect_active_locks(&self.store, &nodes, now_ms)?;
        let live_parents = live_store_parents(&agents);

        let mut candidates: Vec<(String, Vec<String>)> = Vec::new();
        for actor in &agents {
            let bare = actor.short_id();
            if bare.is_empty()
                || bare == self_bare
                || running_workers.contains(bare)
                || !is_owned_by_supervisor(actor, &self.spawn, &self_principal)
                || !is_ephemeral_agent(actor)
                || is_paged_out_actor(actor)
                || live_parents.contains(bare)
            {
                continue;
            }
            let bound_tasks = ephemeral_for_tasks(actor);
            if locks.blocks(bare, &bound_tasks) {
                continue;
            }
            let eligible = if !bound_tasks.is_empty() {
                if bound_tasks.iter().any(|tid| in_flight_promos.contains(tid)) {
                    false
                } else {
                    let all_retirable = bound_tasks.iter().all(|tid| {
                        is_bound_task_retirable(
                            nodes_by_id.get(tid.as_str()).copied(),
                            bare,
                            actor.offline,
                            false,
                        )
                    });
                    let quiescent =
                        actor.offline || (!actor.is_turn_active() && actor.working_on.is_none());
                    let has_other_open_task = open_task_ids.get(bare).is_some_and(|ids| {
                        ids.iter().any(|id| !bound_tasks.iter().any(|tid| tid == id))
                    });
                    all_retirable && quiescent && !has_other_open_task
                }
            } else {
                actor.offline && open_counts.get(bare).copied().unwrap_or(0) == 0
            };
            if eligible {
                candidates.push((bare.to_string(), bound_tasks));
            }
        }

        for (bare, bound_tasks) in candidates {
            if self.spawn.saved_spec(&bare).is_some() {
                let _ = self
                    .spawn
                    .tool_stop(AgentStopArgs {
                        principal: bare.clone(),
                        delete: Some(true),
                        reason: Some("ephemeral_task_reaped".into()),
                    })
                    .await;
            }
            let pruned = match prune_agent_state_nodes(&self.store, &bare) {
                Ok(ids) => ids,
                Err(err) => {
                    eprintln!("[task_dispatch] failed to prune state for '{bare}': {err}");
                    Vec::new()
                }
            };
            match actor_delete(&self.store, &Caller::new(&bare), &bare) {
                Ok(true) => {
                    let canonical =
                        canonical_actor_id(&bare).unwrap_or_else(|_| format!("agent:{bare}"));
                    let _ = self.store.emit_event(
                        &caller,
                        EVENT_AGENT_RETIRED,
                        &canonical,
                        Some(json!({
                            "principal": bare,
                            "reason": "ephemeral_task_reaped",
                            "task_ids": bound_tasks,
                            "pruned_state_nodes": pruned.len(),
                        })),
                    );
                    report.reaped_workers.push(bare);
                }
                Ok(false) => {}
                Err(err) => {
                    eprintln!("[task_dispatch] failed to reap ephemeral worker '{bare}': {err}");
                }
            }
        }
        Ok(())
    }

    /// Safely garbage-collects isolated `dev` workspaces belonging to terminal
    /// (`done`/`cancelled`) tasks (with no unsubmitted `pending_cl`) or superseded retry attempts,
    /// always delegating to `workspace_gc(id, force=false)` so dirty/unsubmitted workspaces and
    /// active workers are never deleted.
    async fn gc_stale_workspaces(
        &self,
        now_ms: i64,
        report: &mut DispatchSweepReport,
    ) -> Result<(), String> {
        let Some(ws_ctx) = self.spawn.base_context().filter(|ctx| {
            ctx.funcs.iter().any(|f| f.is_tool() && f.name == TOOL_WORKSPACE_GC)
        }) else {
            return Ok(());
        };
        let running_workers: HashSet<String> = self
            .spawn
            .list(None, false)
            .into_iter()
            .filter(|c| c.running)
            .map(|c| crate::actors::strip_agent_prefix(&c.principal).to_string())
            .collect();
        let is_worker_running = |w: &str| {
            running_workers.contains(crate::actors::strip_agent_prefix(w.trim()))
        };
        let in_flight_promos = lock_or_recover(&self.in_flight_promotions).clone();
        let cooldowns = lock_or_recover(&self.gc_cooldown_until).clone();
        let probe_legacy_names = self.cfg.dev_workspace.is_some();

        let candidates: Vec<(String, String)> = {
            let _lg = lock_or_recover(&self.ledger_lock);
            let ledger = self.load_ledger()?;
            let mut out = Vec::new();
            'tasks: for (task_id, rec) in &ledger.tasks {
                if in_flight_promos.contains(task_id) {
                    continue;
                }
                let Some(task) = self.store.node_get(task_id)? else {
                    continue;
                };
                if task.deleted {
                    continue;
                }
                let st = status_of(&task.tags, &task.body);
                let is_terminal = matches!(st.as_deref(), Some("done" | "cancelled" | "canceled"));
                let has_unsubmitted_pending_cl = (task_pending_cl(&task.body).is_some()
                    || rec.pending_cl.is_some())
                    && task_submitted_cl(&task.body).is_none()
                    && rec.submitted_cl.is_none();
                let body_ws_id =
                    opt_trimmed_str(task.body.get("workspace_id").and_then(Value::as_str))
                        .map(str::to_string);
                let active_ws_id = rec
                    .last_workspace_id
                    .clone()
                    .or_else(|| body_ws_id.clone())
                    .or_else(|| {
                        (rec.dispatch_attempts > 0)
                            .then(|| workspace_name_for_task(task_id, rec.dispatch_attempts))
                    });
                let task_has_running_worker = rec
                    .last_worker
                    .as_deref()
                    .is_some_and(is_worker_running)
                    || opt_trimmed_str(task.body.get("dispatched_worker").and_then(Value::as_str))
                        .is_some_and(is_worker_running);

                if is_terminal && (task_has_running_worker || has_unsubmitted_pending_cl) {
                    continue;
                }

                let mut seen = HashSet::new();
                let mut ws_items: Vec<(String, Option<u32>)> = Vec::new();
                let mut push_ws = |id: String, attempt: Option<u32>| {
                    if !id.is_empty() && seen.insert(id.clone()) {
                        ws_items.push((id, attempt));
                    }
                };
                if probe_legacy_names {
                    for k in 1..=rec.dispatch_attempts {
                        push_ws(workspace_name_for_task(task_id, k), Some(k));
                    }
                }
                for id in &rec.prior_workspace_ids {
                    push_ws(id.clone(), None);
                }
                if let Some(ref id) = rec.last_workspace_id {
                    push_ws(id.clone(), None);
                }
                if let Some(ref id) = body_ws_id {
                    push_ws(id.clone(), None);
                }

                for (ws_id, attempt_opt) in ws_items {
                    if rec.gc_cleaned_workspaces.contains(&ws_id) {
                        continue;
                    }
                    if cooldowns.get(&ws_id).is_some_and(|&until| until > now_ms) {
                        continue;
                    }
                    if attempt_opt
                        .is_some_and(|k| is_worker_running(&worker_id_for_task(task_id, k)))
                    {
                        continue;
                    }
                    if !is_terminal {
                        // Only GC superseded attempts for non-terminal tasks; never touch the
                        // active workspace or an ambiguous legacy task holding a pending CL.
                        if active_ws_id.as_deref() == Some(ws_id.as_str())
                            || body_ws_id.as_deref() == Some(ws_id.as_str())
                            || (has_unsubmitted_pending_cl && rec.last_workspace_id.is_none())
                        {
                            continue;
                        }
                    }
                    out.push((task_id.clone(), ws_id));
                    if out.len() >= MAX_WORKSPACE_GC_PER_SWEEP {
                        break 'tasks;
                    }
                }
            }
            out
        };

        if candidates.is_empty() {
            return Ok(());
        }

        let shutdown = self.spawn.config().shutdown;
        let mut cleaned: Vec<(String, String)> = Vec::new();
        let mut newly_cooled: Vec<String> = Vec::new();
        for (task_id, ws_id) in candidates {
            let mut ctx = ws_ctx.clone();
            let queue = EventQueue::default();
            let call = ToolCall {
                id: format!("task-dispatch-gc-{ws_id}"),
                name: TOOL_WORKSPACE_GC.into(),
                args: json!({ "id": ws_id, "force": false }),
                signature: None,
            };
            let res = match ctx.invoke_tool_checked(call, 0, 0, &queue, &shutdown).await {
                Ok(r) => r.output,
                Err(_) => break,
            };
            match res {
                Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                    Ok(val) => {
                        let skipped_dirty = val
                            .get("skipped_dirty")
                            .and_then(Value::as_array)
                            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(ws_id.as_str())));
                        let removed = val
                            .get("removed")
                            .and_then(Value::as_array)
                            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(ws_id.as_str())));
                        if skipped_dirty {
                            newly_cooled.push(ws_id.clone());
                            report.gc_skipped_dirty.push(ws_id);
                        } else if removed {
                            cleaned.push((task_id, ws_id.clone()));
                            report.gc_removed_workspaces.push(ws_id);
                        } else {
                            newly_cooled.push(ws_id);
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[task_dispatch] invalid {TOOL_WORKSPACE_GC} payload for '{ws_id}': {err}"
                        );
                        newly_cooled.push(ws_id);
                    }
                },
                Err(err) if is_workspace_not_found_err(&err) => {
                    cleaned.push((task_id, ws_id));
                }
                Err(err) if is_workspace_dirty_err(&err) => {
                    newly_cooled.push(ws_id.clone());
                    report.gc_skipped_dirty.push(ws_id);
                }
                Err(err) => {
                    eprintln!("[task_dispatch] {TOOL_WORKSPACE_GC} failed for '{ws_id}': {err}");
                    newly_cooled.push(ws_id);
                }
            }
        }

        if !newly_cooled.is_empty() {
            let mut map = lock_or_recover(&self.gc_cooldown_until);
            let until = now_ms.saturating_add(WORKSPACE_GC_COOLDOWN_MS);
            for ws_id in newly_cooled {
                map.insert(ws_id, until);
            }
        }
        if !cleaned.is_empty() {
            let _lg = lock_or_recover(&self.ledger_lock);
            let mut ledger = self.load_ledger()?;
            let mut snap = Some(ledger.clone());
            for (task_id, ws_id) in cleaned {
                if let Some(rec) = ledger.tasks.get_mut(&task_id) {
                    rec.prior_workspace_ids.retain(|id| id != &ws_id);
                    rec.gc_cleaned_workspaces.insert(ws_id.clone());
                    if rec.last_workspace_id.as_deref() == Some(ws_id.as_str()) {
                        rec.last_workspace_id = None;
                        rec.last_workspace_path = None;
                    }
                }
            }
            self.save_ledger_if_dirty(&ledger, &mut snap)?;
        }
        Ok(())
    }

    /// Runs a continuous event-driven + periodic reconcile dispatch loop until `stop` is cancelled.
    pub async fn run_loop(&self, stop: CancellationToken) {
        let mut cursor = self.store.head_seq().unwrap_or(0);
        let self_principal = self.caller().principal;
        let mut deferred_ids: HashSet<String> = HashSet::new();
        let mut deferred_workers: HashSet<String> = HashSet::new();
        let mut deferred_seq: u64 = 0;
        let mut last_logged_circuit: Option<(bool, Option<String>)> = None;
        let mut last_logged_summary: Option<(usize, usize, usize, usize, usize, usize)> = None;
        let reconcile_every = Duration::from_secs(self.cfg.poll_interval_secs.max(1));
        let mut last_sweep = tokio::time::Instant::now() - reconcile_every;
        let mut bg_woken = false;
        loop {
            if stop.is_cancelled() {
                break;
            }
            let st = self.store.clone();
            let since = cursor;
            let batch = tokio::task::spawn_blocking(move || st.events_since(since, Some(128)).ok())
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            let mut wake = bg_woken;
            bg_woken = false;
            for ev in batch {
                if ev.seq > cursor {
                    cursor = ev.seq;
                }
                if ev.seq <= deferred_seq
                    && is_deferred_rollback_event(
                        &ev,
                        &self_principal,
                        &deferred_ids,
                        &deferred_workers,
                    )
                {
                    continue;
                }
                if is_relevant_dispatch_event(&ev) {
                    wake = true;
                }
            }
            if wake || last_sweep.elapsed() >= reconcile_every {
                match self.run_sweep(true).await {
                    Ok(rep) => {
                        let circuit_state = (
                            rep.global_circuit_open,
                            rep.global_circuit_open
                                .then(|| rep.global_circuit_reason.clone())
                                .flatten(),
                        );
                        if last_logged_circuit.as_ref() != Some(&circuit_state) {
                            if circuit_state.0 {
                                let reason = circuit_state.1.as_deref().unwrap_or("unspecified");
                                eprintln!(
                                    "[task_dispatch] global circuit breaker OPEN — halting dispatch & promotion (reason: {reason})"
                                );
                            } else if last_logged_circuit.as_ref().is_some_and(|(open, _)| *open) {
                                eprintln!(
                                    "[task_dispatch] global circuit breaker CLOSED — resuming dispatch & promotion"
                                );
                            }
                            last_logged_circuit = Some(circuit_state);
                        }
                        let summary = (
                            rep.active_in_flight + rep.dispatched.len(),
                            rep.deferred_lock_conflicts.len(),
                            rep.deferred_wip_cap.len(),
                            rep.deferred_blocked.len(),
                            rep.deferred_cooldown.len(),
                            rep.deferred_pool_cap.len(),
                        );
                        let has_deferrals =
                            summary.1 + summary.2 + summary.3 + summary.4 + summary.5 > 0;
                        if !rep.dispatched.is_empty()
                            || (has_deferrals && last_logged_summary != Some(summary))
                        {
                            eprintln!(
                                "[task_dispatch] sweep: in_flight={}/{} dispatched={} deferred(lock={}, wip={}, blocked={}, cooldown={}, pool={})",
                                summary.0,
                                self.cfg.max_concurrent_tasks,
                                rep.dispatched.len(),
                                summary.1,
                                summary.2,
                                summary.3,
                                summary.4,
                                summary.5,
                            );
                        }
                        last_logged_summary = Some(summary);
                        deferred_ids.clear();
                        deferred_workers.clear();
                        deferred_ids.extend(rep.deferred_pool_cap);
                        deferred_ids.extend(rep.deferred_cooldown);
                        if deferred_ids.is_empty() {
                            deferred_seq = 0;
                        } else {
                            let ledger = self.load_ledger().unwrap_or_default();
                            for tid in &deferred_ids {
                                let attempt =
                                    ledger.tasks.get(tid).map_or(1, |r| r.dispatch_attempts + 1);
                                deferred_workers
                                    .insert(format!("agent:{}", worker_id_for_task(tid, attempt)));
                            }
                            deferred_seq = self.store.head_seq().unwrap_or(cursor);
                        }
                    }
                    Err(err) => {
                        eprintln!("[task_dispatch] run_once failed: {err}");
                    }
                }
                last_sweep = tokio::time::Instant::now();
            }
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = self.bg_wake.notified() => { bg_woken = true; }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }
}

impl ActorBridge {
    pub(super) fn spawn_task_dispatcher_loop(
        &self,
        td_cfg: TaskDispatchConfig,
        gate: Option<Arc<dyn CanaryPromotionGate>>,
        stop: CancellationToken,
    ) {
        let st = self.cfg.store.clone();
        let sh = self.cfg.spawn.clone();
        tokio::spawn(async move {
            let mut dispatcher = match TaskDispatcher::new(st, sh, td_cfg) {
                Ok(d) => d,
                Err(err) => {
                    eprintln!("[task_dispatch] failed to initialize TaskDispatcher: {err}");
                    return;
                }
            };
            if let Some(g) = gate {
                dispatcher = dispatcher.with_canary_gate(g);
            }
            dispatcher.run_loop(stop).await;
        });
    }
}
