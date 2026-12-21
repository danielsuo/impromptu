//! Role-agnostic agent pool & arbitrary-process lifecycle primitive (`[swarm.pools.<role>]`).
//!
//! Every pooled role — whether a task-claiming implementer, a task-reviewing auditor, a custom
//! `imp` role with bespoke `skills`/`stack`/`config`, or an arbitrary external `command` binary —
//! is configured and executed through the same [`RolePoolConfig`], [`RoleLifecycle`],
//! [`PoolBinding`], [`RoleSlotState`], [`RoleRunReceipt`], snapshot, and model-mutation APIs.

use crate::actors::{
    agent_list, classify_actor_lifecycle, is_task_dispatch_worker_id, Actor, ActorLifecycle,
};
use crate::edges::TAG_PREFIX_WL_MODEL;
use crate::process::{ENV_STORE_ADMIN_TOKEN, ENV_STORE_AUTH_TOKEN};
use crate::spawn::{
    ChildSpec, InprocForkMode, InprocOptions, SpawnWorkspace, INPROC_SCHEME, PROC_SCHEME,
    STDIO_SCHEME,
};
use crate::task_dispatch::{
    bounded_slug_with_hash, external_pause_state_ids, split_state_node_key, DispatchLedger,
    TaskDispatchConfig, STATE_TASK_DISPATCH_STATE,
};
use impromptu_core::config::{
    is_bundle_default_config_path, load_config_json, match_role_iter, parse_toml_str,
    resolve_role_and_swarm_models, resolve_symlink_target, save_config_json, write_file_atomic,
};
use impromptu_core::lock_or_recover;
use impromptu_store::{
    format_state_node_id, opt_trimmed_str, watcher::truncate_preview_chars, Caller, Node,
    NodeQuery, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

pub const DEFAULT_POOL_MAX_CONCURRENT: usize = 4;
pub const MAX_ROLE_RUN_RECEIPTS: usize = 32;
pub const MAX_ENV_PROMPT_BYTES: usize = 65_536;
const MAX_COMMAND_SUMMARY_CHARS: usize = 160;
const MAX_POOL_PRINCIPAL_LEN: usize = 64;
const TAG_STATE: &str = "state";
const TAG_PREFIX_POOL: &str = "pool:";
const TAG_PREFIX_FORK_OF: &str = "fork_of:";

pub const EVENT_ROLE_DISPATCHED: &str = "role_pool.dispatched";
pub const EVENT_ROLE_COMPLETED: &str = "role_pool.completed";
pub const EVENT_ROLE_FAILED: &str = "role_pool.failed";
pub const EVENT_ROLE_ESCALATED: &str = "role_pool.escalated";

static NEXT_TRACE_SEQ: AtomicU64 = AtomicU64::new(1);
static ROLE_POOL_CONFIG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Lifecycle policy for a configured `[swarm.pools.<role>]` entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleLifecycle {
    /// Long-lived standing actor (optional `max_forks` burst concurrency wired separately).
    Standing,
    /// Ephemeral instance scoped to a task/thread; resumes the same tape via `--resume` across
    /// clean repeated rounds within the scope and retires once the scope reaches a terminal state.
    #[default]
    Scoped,
    /// Ephemeral fresh process per wake/invocation; retires immediately on exit.
    Oneshot,
}

impl RoleLifecycle {
    pub fn is_ephemeral(self) -> bool {
        !matches!(self, Self::Standing)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standing => "standing",
            Self::Scoped => "scoped",
            Self::Oneshot => "oneshot",
        }
    }
}

/// Scope entity that bounds a [`RoleLifecycle::Scoped`] or [`RoleLifecycle::Oneshot`] instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolScope {
    #[default]
    Task,
    Thread,
}

impl PoolScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Thread => "thread",
        }
    }
}

/// Dispatch trigger binding for a pooled role.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolBinding {
    /// Claims `status:todo` (and review-returned / `needs_redispatch` `status:in_progress`) tasks,
    /// acquires file-scope locks, and transitions the task to `status:in_progress`.
    TaskClaim,
    /// Dispatches on `status:in_review` tasks (supporting multi-seat `required_approvals > 1`,
    /// preserving explicit live standing reviewer pins, and requiring a verdict edge on exit).
    TaskReview,
    /// Generic routing via `role:<name>` tag, `body.role` / `body.roles`, or `role:<name>` events,
    /// optionally gated on `on_status`.
    #[default]
    Role,
}

impl PoolBinding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TaskClaim => "task_claim",
            Self::TaskReview => "task_review",
            Self::Role => "role",
        }
    }
}

/// Workspace provisioning mode for spawned pool instances.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    /// Use the supervisor's default `cwd` without provisioning or inheriting a workspace.
    #[default]
    None,
    /// Provision an isolated workspace from [`RolePoolConfig::workspace`] (reusing the task's
    /// existing workspace path on subsequent rounds/retries when it still exists).
    Isolated,
    /// Inherit the task's `workspace_path` as `cwd` when present and allowed by parent jail rules.
    Inherit,
}

/// Compact lifecycle outcome recorded on [`RoleRunReceipt`] and [`RoleSlotState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Running,
    Completed,
    HandedOff,
    Approved,
    ChangesRequested,
    Failed,
    Interrupted,
    Retired,
}

impl RunOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::HandedOff => "handed_off",
            Self::Approved => "approved",
            Self::ChangesRequested => "changes_requested",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Retired => "retired",
        }
    }
}

/// Declarative per-role pool & process specification parsed from `[swarm.pools.<role>]`.
///
/// Inherits `model`, `skills`, `stack`, and `config` metadata from `[roles.<role>]`
/// (case-insensitive, matching `impromptu_core::config::resolve_role_and_swarm_models`).
/// For `proc://` `imp` children, prefer setting `system_prompt` under `[roles.<role>]` so the
/// child loads the byte-identical static prompt directly from config via `--role <role>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RolePoolConfig {
    pub lifecycle: RoleLifecycle,
    #[serde(skip_serializing_if = "is_default_scope")]
    pub scope: PoolScope,
    #[serde(skip_serializing_if = "is_default_binding")]
    pub binding: PoolBinding,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<usize>,
    /// Maximum concurrent prefix-forked branches for `lifecycle = "standing"` (0 disables).
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub max_forks: usize,
    /// Opt-in flag indicating an external `command` supports `--fork <TURN_ID>` (used by standing
    /// prefix-fork burst concurrency).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_fork: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_consecutive_failures: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_scheme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub model_by_tag: BTreeMap<String, String>,
    /// Explicit static system prompt override (never interpolated with scope/task metadata).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stack: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<PathBuf>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub read_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_mode: Option<WorkspaceMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<SpawnWorkspace>,
    /// Arbitrary external agent process argv (`[program, arg1, ...]`). When non-empty, `imp` CLI
    /// flags (`--role`, `--model`, `--resume`, `--stack`, `--config`) are never injected; scope
    /// and wake context are passed via `IMP_*` environment variables (and stdin for `stdio://`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Extra argv appended to `command` (or to `imp` `extra_args` when `command` is empty).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,

    /// Inherited `[roles.<role>].model` (never serialized into `[swarm.pools.<role>]`).
    #[serde(skip)]
    pub role_model: Option<String>,
    /// Inherited `[roles.<role>].skills` (never serialized into `[swarm.pools.<role>]`).
    #[serde(skip)]
    pub role_skills: Vec<String>,
    /// Inherited `[roles.<role>].stack` (never serialized into `[swarm.pools.<role>]`).
    #[serde(skip)]
    pub role_stack: Vec<String>,
    /// Inherited `[roles.<role>].config` (never serialized into `[swarm.pools.<role>]`).
    #[serde(skip)]
    pub role_config: Option<PathBuf>,
}

fn is_default_scope(s: &PoolScope) -> bool {
    *s == PoolScope::Task
}

fn is_default_binding(b: &PoolBinding) -> bool {
    *b == PoolBinding::Role
}

/// Validates a role pool key (ASCII `[A-Za-z0-9_-]`, non-empty, no leading `-`, `<= 32` chars).
pub fn normalize_pool_role(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("pool role name must be non-empty".into());
    }
    if trimmed.len() > 32 {
        return Err(format!("pool role name '{trimmed}' exceeds 32 characters"));
    }
    if trimmed.starts_with('-')
        || !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "invalid pool role name '{trimmed}': expected [A-Za-z0-9_-] without leading '-'"
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

impl RolePoolConfig {
    pub fn validate(&self, role: &str) -> Result<(), String> {
        let _ = normalize_pool_role(role)?;
        if self.max_concurrent == Some(0) {
            return Err(format!("swarm.pools.{role}.max_concurrent must be >= 1"));
        }
        if self.max_consecutive_failures == Some(0) {
            return Err(format!("swarm.pools.{role}.max_consecutive_failures must be >= 1"));
        }
        if let Some(ref m) = self.model {
            if m.trim().is_empty() {
                return Err(format!("swarm.pools.{role}.model must be non-empty when set"));
            }
        }
        if let Some(ref s) = self.target_scheme {
            if s.trim().is_empty() {
                return Err(format!("swarm.pools.{role}.target_scheme must be non-empty when set"));
            }
        }
        if let Some(ref p) = self.id_prefix {
            let _ = normalize_pool_role(p)
                .map_err(|e| format!("invalid swarm.pools.{role}.id_prefix: {e}"))?;
        }
        if let Some(ref st) = self.on_status {
            if st.trim().is_empty() {
                return Err(format!("swarm.pools.{role}.on_status must be non-empty when set"));
            }
        }
        if let Some(ref sb) = self.sandbox {
            if sb.trim().is_empty() {
                return Err(format!("swarm.pools.{role}.sandbox must be non-empty when set"));
            }
        }
        if let Some(ref cp) = self.config {
            if cp.as_os_str().is_empty() {
                return Err(format!("swarm.pools.{role}.config must be non-empty when set"));
            }
        }
        if !self.command.is_empty() {
            if self.command[0].trim().is_empty() {
                return Err(format!("swarm.pools.{role}.command[0] must be non-empty"));
            }
            if self
                .target_scheme
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case(INPROC_SCHEME))
            {
                return Err(format!(
                    "swarm.pools.{role}: external 'command' cannot use target_scheme = 'inproc'"
                ));
            }
        }
        if matches!(self.binding, PoolBinding::TaskClaim | PoolBinding::TaskReview)
            && self.scope != PoolScope::Task
        {
            return Err(format!(
                "swarm.pools.{role}: binding '{}' requires scope = 'task'",
                self.binding.as_str()
            ));
        }
        if matches!(self.binding, PoolBinding::TaskClaim | PoolBinding::TaskReview)
            && self.lifecycle == RoleLifecycle::Standing
        {
            return Err(format!(
                "swarm.pools.{role}: binding '{}' requires an ephemeral lifecycle ('scoped' or 'oneshot')",
                self.binding.as_str()
            ));
        }
        let mut seen_tags = HashSet::new();
        for (raw_tag, raw_model) in &self.model_by_tag {
            let tag = raw_tag.trim().to_ascii_lowercase();
            if tag.is_empty() {
                return Err(format!("swarm.pools.{role}.model_by_tag keys must be non-empty"));
            }
            if raw_model.trim().is_empty() {
                return Err(format!(
                    "swarm.pools.{role}.model_by_tag['{raw_tag}'] must be a non-empty model id"
                ));
            }
            if !seen_tags.insert(tag.clone()) {
                return Err(format!(
                    "swarm.pools.{role}.model_by_tag contains duplicate tag '{tag}' (case-insensitive)"
                ));
            }
        }
        for k in self.env.keys() {
            if k.trim().is_empty() || k.contains('=') || k.contains('\0') {
                return Err(format!("swarm.pools.{role}.env contains invalid key '{k}'"));
            }
        }
        Ok(())
    }
}

/// Fully resolved pool entry with defaults and `[roles.<role>]` / `[swarm.task_dispatch]`
/// inheritance applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRolePool {
    pub role: String,
    pub lifecycle: RoleLifecycle,
    pub scope: PoolScope,
    pub binding: PoolBinding,
    pub on_status: Option<String>,
    pub max_concurrent: usize,
    pub max_forks: usize,
    pub supports_fork: bool,
    pub max_consecutive_failures: u32,
    pub id_prefix: Option<String>,
    pub target_scheme: String,
    pub model: Option<String>,
    pub role_model: Option<String>,
    pub model_by_tag: BTreeMap<String, String>,
    pub system_prompt: Option<String>,
    pub explicit_skills: Vec<String>,
    pub skills: Vec<String>,
    pub tools: Vec<String>,
    pub stack: Vec<String>,
    pub plugins: Vec<String>,
    pub config: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub sandbox: Option<String>,
    pub read_only: bool,
    pub workspace_mode: WorkspaceMode,
    pub workspace: Option<SpawnWorkspace>,
    pub command: Vec<String>,
    pub args: Vec<String>,
    /// `true` only for the legacy auto-synthesized `default_worker_role` pool when
    /// `[swarm.pools]` did not explicitly configure it (preserves `w-<slug>-a<N>` IDs).
    pub legacy_id_format: bool,
}

impl ResolvedRolePool {
    pub fn is_custom_cmd(&self) -> bool {
        !self.command.is_empty()
    }

    pub fn is_isolated(&self) -> bool {
        self.workspace_mode == WorkspaceMode::Isolated && self.workspace.is_some()
    }

    pub fn has_explicit_model(&self) -> bool {
        opt_trimmed_str(self.role_model.as_deref()).is_some()
            || opt_trimmed_str(self.model.as_deref()).is_some()
    }

    pub fn effective_model(&self, cfg: &TaskDispatchConfig) -> Option<String> {
        opt_trimmed_str(self.role_model.as_deref())
            .or_else(|| opt_trimmed_str(self.model.as_deref()))
            .or_else(|| opt_trimmed_str(cfg.swarm_model.as_deref()))
            .or_else(|| opt_trimmed_str(cfg.models_default_model.as_deref()))
            .map(str::to_string)
    }

    /// Resolves the model for a specific scope node:
    /// `body.role_models[<role>]` > (for `TaskClaim`: `wl:model:<id>` > `body.model`) >
    /// `pool.model_by_tag` > `[roles.<role>].model` > `[swarm.pools.<role>].model` >
    /// `[swarm].model` > `[models].default`.
    pub fn resolve_model_for_node(
        &self,
        node: &Node,
        cfg: &TaskDispatchConfig,
    ) -> Option<String> {
        if let Some(rm) = node.body.get("role_models").and_then(Value::as_object) {
            if let Some(v) = match_role_iter(rm.iter(), Some(&self.role))
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed_str(Some(s)))
            {
                return Some(v.to_string());
            }
        }
        if self.binding == PoolBinding::TaskClaim {
            let prefix_len = TAG_PREFIX_WL_MODEL.len();
            let wl_model = node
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
            if let Some(m) = opt_trimmed_str(node.body.get("model").and_then(Value::as_str)) {
                return Some(m.to_string());
            }
        }
        if !self.model_by_tag.is_empty() {
            let node_tags: HashSet<String> = node
                .tags
                .iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect();
            let matched = self
                .model_by_tag
                .iter()
                .filter_map(|(k, v)| {
                    let norm_k = k.trim().to_ascii_lowercase();
                    let norm_v = opt_trimmed_str(Some(v))?;
                    node_tags.contains(&norm_k).then(|| (norm_k, norm_v.to_string()))
                })
                .min_by(|a, b| a.0.cmp(&b.0))
                .map(|(_, model)| model);
            if matched.is_some() {
                return matched;
            }
        }
        self.effective_model(cfg)
    }

    pub fn command_summary(&self) -> Option<String> {
        if self.command.is_empty() {
            return None;
        }
        let joined = self
            .command
            .iter()
            .chain(self.args.iter())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        let (preview, truncated) = truncate_preview_chars(joined.trim(), MAX_COMMAND_SUMMARY_CHARS);
        if truncated {
            Some(format!("{preview}..."))
        } else {
            Some(preview)
        }
    }

    pub fn sandbox_tier(&self) -> &str {
        opt_trimmed_str(self.sandbox.as_deref()).unwrap_or("dev")
    }
}

fn parse_string_array(val: Option<&Value>, label: &str, cp: &Path) -> Result<Vec<String>, String> {
    let Some(v) = val.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = v
        .as_array()
        .ok_or_else(|| format!("invalid {label} in {}: expected array", cp.display()))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("invalid {label} in {}: expected string items", cp.display()))?;
        if let Some(clean) = opt_trimmed_str(Some(s)) {
            out.push(clean.to_string());
        }
    }
    Ok(out)
}

fn parse_string_list(val: Option<&Value>, label: &str, cp: &Path) -> Result<Vec<String>, String> {
    let Some(v) = val.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    if let Some(s) = v.as_str() {
        return Ok(opt_trimmed_str(Some(s)).into_iter().map(str::to_string).collect());
    }
    if !v.is_array() {
        return Err(format!("invalid {label} in {}: expected string or array", cp.display()));
    }
    parse_string_array(Some(v), label, cp)
}

/// Parses `[roles.<role>].skills` accepting string, array, or table `{ paths = [...] }` syntax
/// (matching `plugins/skills` role discovery).
fn parse_role_skills(val: Option<&Value>, label: &str, cp: &Path) -> Result<Vec<String>, String> {
    if let Some(obj) = val.and_then(Value::as_object) {
        return parse_string_array(obj.get("paths"), &format!("{label}.paths"), cp);
    }
    parse_string_list(val, label, cp)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RoleTemplateDefaults {
    pub(crate) skills: Vec<String>,
    pub(crate) stack: Vec<String>,
    pub(crate) config: Option<PathBuf>,
}

/// Loads inheritable `skills`, `stack`, and `config` template fields from `[roles.<role>]`
/// (case-insensitive via `match_role_iter`).
pub(crate) fn parse_role_template_from_root(
    root: &Value,
    cp: &Path,
    raw_role: &str,
) -> Result<RoleTemplateDefaults, String> {
    let Some(rc) = root
        .get("roles")
        .and_then(Value::as_object)
        .and_then(|rmap| match_role_iter(rmap.iter(), Some(raw_role)))
        .and_then(Value::as_object)
    else {
        return Ok(RoleTemplateDefaults::default());
    };
    let role = raw_role.trim().to_ascii_lowercase();
    let skills = parse_role_skills(rc.get("skills"), &format!("roles.{role}.skills"), cp)?;
    let stack = parse_string_list(rc.get("stack"), &format!("roles.{role}.stack"), cp)?;
    let config = match rc.get("config").filter(|v| !v.is_null()) {
        None => None,
        Some(cfg_v) => {
            let s = cfg_v.as_str().ok_or_else(|| {
                format!("invalid roles.{role}.config in {}: expected string", cp.display())
            })?;
            let clean = opt_trimmed_str(Some(s)).ok_or_else(|| {
                format!("invalid roles.{role}.config in {}: must not be empty", cp.display())
            })?;
            Some(PathBuf::from(clean))
        }
    };
    Ok(RoleTemplateDefaults { skills, stack, config })
}

fn clean_vec(items: &[String]) -> Vec<String> {
    items.iter().filter_map(|s| opt_trimmed_str(Some(s)).map(str::to_string)).collect()
}

/// Parses `[swarm.pools.<role>]` from a loaded root config `Value` and inherits template fields
/// from `[roles.<role>]` (case-insensitive). Fails closed on malformed tables, duplicate
/// case-insensitive pool keys, or unknown fields.
pub fn parse_role_pools_from_root(
    root: &Value,
    cp: &Path,
) -> Result<BTreeMap<String, RolePoolConfig>, String> {
    let Some(pools_val) = root.get("swarm").and_then(|s| s.get("pools")) else {
        return Ok(BTreeMap::new());
    };
    let pools_obj = pools_val
        .as_object()
        .ok_or_else(|| format!("invalid [swarm.pools] in {}: expected table", cp.display()))?;
    let mut out: BTreeMap<String, RolePoolConfig> = BTreeMap::new();
    for (raw_role, raw_cfg) in pools_obj {
        let role = normalize_pool_role(raw_role)
            .map_err(|e| format!("invalid [swarm.pools.{raw_role}] in {}: {e}", cp.display()))?;
        if out.contains_key(&role) {
            return Err(format!(
                "duplicate [swarm.pools.{raw_role}] in {} (case-insensitive collision on '{role}')",
                cp.display()
            ));
        }
        let mut parsed: RolePoolConfig = serde_json::from_value(raw_cfg.clone()).map_err(|e| {
            format!("invalid [swarm.pools.{raw_role}] in {}: {e}", cp.display())
        })?;
        let (role_m, _) = resolve_role_and_swarm_models(root, cp, Some(raw_role))?;
        parsed.role_model = role_m;
        let tmpl = parse_role_template_from_root(root, cp, raw_role)?;
        parsed.role_skills = tmpl.skills;
        parsed.role_stack = tmpl.stack;
        parsed.role_config = tmpl.config;
        parsed.validate(&role)?;
        out.insert(role, parsed);
    }
    Ok(out)
}

/// Resolves all configured pools from `cfg` in deterministic `BTreeMap` order.
///
/// When `cfg.pools` neither declares `cfg.default_worker_role` nor any `binding = "task_claim"`
/// pool, synthesizes the backward-compatible `TaskClaim` pool from legacy `[swarm.task_dispatch]`
/// fields (`default_worker_role`, `default_worker_model`, `max_concurrent_tasks`,
/// `worker_target_scheme`, `dev_workspace`, `model_by_tag`).
pub fn resolve_role_pools(cfg: &TaskDispatchConfig) -> BTreeMap<String, ResolvedRolePool> {
    let default_role = opt_trimmed_str(Some(&cfg.default_worker_role))
        .unwrap_or("worker")
        .to_ascii_lowercase();
    let mut out = BTreeMap::new();
    for (raw_role, raw) in &cfg.pools {
        let role = raw_role.trim().to_ascii_lowercase();
        let is_default_claim = role == default_role && raw.binding == PoolBinding::TaskClaim;
        let is_custom_cmd = !raw.command.is_empty();
        let target_scheme = opt_trimmed_str(raw.target_scheme.as_deref())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if is_custom_cmd {
                    PROC_SCHEME.to_string()
                } else {
                    cfg.worker_target_scheme.trim().to_string()
                }
            });
        let workspace = raw.workspace.clone().or_else(|| {
            if is_default_claim && raw.workspace_mode != Some(WorkspaceMode::None) {
                cfg.dev_workspace.clone()
            } else {
                None
            }
        });
        let workspace_mode = raw.workspace_mode.unwrap_or_else(|| {
            if workspace.is_some() {
                WorkspaceMode::Isolated
            } else if raw.binding == PoolBinding::TaskReview {
                WorkspaceMode::Inherit
            } else {
                WorkspaceMode::None
            }
        });
        let explicit_skills = clean_vec(&raw.skills);
        let skills = if !explicit_skills.is_empty() {
            explicit_skills.clone()
        } else {
            clean_vec(&raw.role_skills)
        };
        let stack = if !raw.stack.is_empty() {
            clean_vec(&raw.stack)
        } else {
            clean_vec(&raw.role_stack)
        };
        let model = opt_trimmed_str(raw.model.as_deref()).map(str::to_string).or_else(|| {
            is_default_claim
                .then(|| opt_trimmed_str(cfg.default_worker_model.as_deref()).map(str::to_string))
                .flatten()
        });
        let role_model =
            opt_trimmed_str(raw.role_model.as_deref()).map(str::to_string).or_else(|| {
                (role == default_role)
                    .then(|| opt_trimmed_str(cfg.role_worker_model.as_deref()).map(str::to_string))
                    .flatten()
            });
        let model_by_tag = if !raw.model_by_tag.is_empty() {
            raw.model_by_tag.clone()
        } else if is_default_claim {
            cfg.model_by_tag.clone()
        } else {
            BTreeMap::new()
        };
        let max_concurrent = raw.max_concurrent.unwrap_or(if is_default_claim {
            cfg.max_concurrent_tasks
        } else {
            DEFAULT_POOL_MAX_CONCURRENT
        });
        out.insert(
            role.clone(),
            ResolvedRolePool {
                role,
                lifecycle: raw.lifecycle,
                scope: raw.scope,
                binding: raw.binding,
                on_status: opt_trimmed_str(raw.on_status.as_deref())
                    .map(|s| s.to_ascii_lowercase()),
                max_concurrent,
                max_forks: raw.max_forks,
                supports_fork: raw.supports_fork,
                max_consecutive_failures: raw
                    .max_consecutive_failures
                    .unwrap_or(cfg.max_consecutive_failures),
                id_prefix: opt_trimmed_str(raw.id_prefix.as_deref())
                    .map(|s| s.to_ascii_lowercase()),
                target_scheme,
                model,
                role_model,
                model_by_tag,
                system_prompt: opt_trimmed_str(raw.system_prompt.as_deref()).map(str::to_string),
                explicit_skills,
                skills,
                tools: clean_vec(&raw.tools),
                stack,
                plugins: clean_vec(&raw.plugins),
                config: raw.config.clone().or_else(|| raw.role_config.clone()),
                env: raw.env.clone(),
                sandbox: opt_trimmed_str(raw.sandbox.as_deref()).map(str::to_string),
                read_only: raw.read_only,
                workspace_mode,
                workspace,
                command: raw.command.clone(),
                args: raw.args.clone(),
                legacy_id_format: false,
            },
        );
    }

    let has_claim_pool = out.values().any(|p| p.binding == PoolBinding::TaskClaim);
    if !has_claim_pool && !out.contains_key(&default_role) {
        let workspace = cfg.dev_workspace.clone();
        let workspace_mode =
            if workspace.is_some() { WorkspaceMode::Isolated } else { WorkspaceMode::None };
        out.insert(
            default_role.clone(),
            ResolvedRolePool {
                role: default_role,
                lifecycle: RoleLifecycle::Scoped,
                scope: PoolScope::Task,
                binding: PoolBinding::TaskClaim,
                on_status: None,
                max_concurrent: cfg.max_concurrent_tasks,
                max_forks: 0,
                supports_fork: false,
                max_consecutive_failures: cfg.max_consecutive_failures,
                id_prefix: None,
                target_scheme: cfg.worker_target_scheme.trim().to_string(),
                model: opt_trimmed_str(cfg.default_worker_model.as_deref()).map(str::to_string),
                role_model: opt_trimmed_str(cfg.role_worker_model.as_deref()).map(str::to_string),
                model_by_tag: cfg.model_by_tag.clone(),
                system_prompt: None,
                explicit_skills: Vec::new(),
                skills: clean_vec(&cfg.role_worker_skills),
                tools: Vec::new(),
                stack: clean_vec(&cfg.role_worker_stack),
                plugins: Vec::new(),
                config: cfg.role_worker_config.clone(),
                env: BTreeMap::new(),
                sandbox: None,
                read_only: false,
                workspace_mode,
                workspace,
                command: Vec::new(),
                args: Vec::new(),
                legacy_id_format: true,
            },
        );
    }
    out
}

/// Canonical slot key (`"<role>#<seat>"`) inside a scope's `role_slots` map.
pub fn role_slot_key(role: &str, seat: u32) -> String {
    format!("{}#{}", role.trim().to_ascii_lowercase(), seat.max(1))
}

/// Generates a deterministic, `<= 64`-char principal ID for a pool slot.
///
/// - Legacy synthesized `TaskClaim` pool: `w-<slug>-a<attempt>`.
/// - `Scoped`: `<prefix>-<slug>` (or `<prefix>-<slug>-<seat>` when multi-seat), appending
///   `-a<attempt>` on fresh-tape crash fallback (`attempt > 1`).
/// - `Oneshot`: `<prefix>-<slug>[-<seat>]-r<round>[-a<attempt>]` (always fresh per invocation).
pub fn pool_principal_for_scope(
    pool: &ResolvedRolePool,
    scope_id: &str,
    seat: u32,
    total_seats: u32,
    round: u32,
    attempt: u32,
) -> String {
    let seat = seat.max(1);
    let round = round.max(1);
    let attempt = attempt.max(1);
    if pool.legacy_id_format && total_seats <= 1 && seat == 1 && pool.lifecycle == RoleLifecycle::Scoped
    {
        let base = bounded_slug_with_hash(scope_id, 30, false);
        return format!("w-{base}-a{attempt}");
    }
    let raw_prefix = pool.id_prefix.as_deref().unwrap_or(&pool.role);
    let prefix = bounded_slug_with_hash(raw_prefix, 16, false);
    let seat_suffix = if total_seats > 1 || seat > 1 { format!("-{seat}") } else { String::new() };
    let run_suffix = match pool.lifecycle {
        RoleLifecycle::Oneshot => {
            if attempt > 1 {
                format!("-r{round}-a{attempt}")
            } else {
                format!("-r{round}")
            }
        }
        RoleLifecycle::Scoped | RoleLifecycle::Standing => {
            if attempt > 1 {
                format!("-a{attempt}")
            } else {
                String::new()
            }
        }
    };
    // Reserve 1 byte for '-' and 7 bytes for `bounded_slug_with_hash`'s optional `-<6 hex>` suffix.
    let overhead = prefix.len() + 1 + 7 + seat_suffix.len() + run_suffix.len();
    let max_slug = 30usize.min(MAX_POOL_PRINCIPAL_LEN.saturating_sub(overhead)).max(4);
    let slug = bounded_slug_with_hash(scope_id, max_slug, false);
    format!("{prefix}-{slug}{seat_suffix}{run_suffix}")
}

/// Allocates a unique trace ID for a single role-pool invocation.
pub fn next_role_trace_id(principal: &str, round: u32, now_ms: i64) -> String {
    let seq = NEXT_TRACE_SEQ.fetch_add(1, Ordering::Relaxed);
    let slug = bounded_slug_with_hash(principal, 28, false);
    format!("tr-{slug}-r{round}-{now_ms}-{seq}")
}

/// Persistent per-`(scope, role, seat)` state tracked by `TaskDispatcher`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleSlotState {
    pub role: String,
    #[serde(default = "default_one_u32")]
    pub seat: u32,
    #[serde(default)]
    pub binding: PoolBinding,
    #[serde(default)]
    pub lifecycle: RoleLifecycle,
    pub principal: String,
    /// Fresh-tape generation (increments on crash/fatal/overflow/verdict-less exit, NOT on clean
    /// same-tape `--resume`).
    #[serde(default = "default_one_u32")]
    pub attempt: u32,
    /// Invocation counter within this scope (increments on every dispatch including `--resume`).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub round: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub active: bool,
    /// `true` when the previous round exited cleanly and may be resumed via `--resume`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub resumable: bool,
    /// `true` when a clean round was re-triggered (e.g. review `requests_changes` returned a task
    /// to `in_progress`, or a new `role:<name>` wake arrived).
    #[serde(default, skip_serializing_if = "is_false")]
    pub pending_resume: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub retired: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub parked: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub consecutive_failures: u32,
    /// Consecutive pause-checkpoint resumes without observable forward progress; capped by
    /// [`crate::checkpoint::MAX_CONSECUTIVE_CHECKPOINT_RESUMES`] to prevent pause/resume spin loops.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub consecutive_checkpoint_resumes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tape_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub dispatch_seq: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub last_trigger_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status_seen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<RunOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
    /// Revision key (`"<updated_at_ms>:<pending_cl>"`) scoping [`Self::orphan_rewakes`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orphan_rewake_key: Option<String>,
    /// Number of grace-window orphan `in_review` re-wakes dispatched for
    /// [`Self::orphan_rewake_key`].
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub orphan_rewakes: u32,
}

fn default_one_u32() -> u32 {
    1
}

/// Compact durable receipt for a single role-pool invocation, linking `session_id` & `trace_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleRunReceipt {
    pub role: String,
    #[serde(default)]
    pub scope_kind: PoolScope,
    pub scope_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default = "default_one_u32")]
    pub seat: u32,
    pub principal: String,
    pub round: u32,
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub resumed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tape_path: Option<String>,
    pub trace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub outcome: RunOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Persistent bookkeeping for non-task (`PoolScope::Thread`) role-pool scopes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeDispatchRecord {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_slots: BTreeMap<String, RoleSlotState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<RoleRunReceipt>,
}

/// Summary of a single non-`TaskClaim` role-pool dispatch executed during a sweep.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleDispatchEntry {
    pub role: String,
    pub binding: PoolBinding,
    pub scope_kind: PoolScope,
    pub scope_id: String,
    pub seat: u32,
    pub principal: String,
    pub round: u32,
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub resumed: bool,
    pub trace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Appends `receipt` to `runs`, keeping at most [`MAX_ROLE_RUN_RECEIPTS`] newest entries.
pub fn push_bounded_receipt(runs: &mut Vec<RoleRunReceipt>, receipt: RoleRunReceipt) {
    runs.push(receipt);
    if runs.len() > MAX_ROLE_RUN_RECEIPTS {
        let drop_n = runs.len() - MAX_ROLE_RUN_RECEIPTS;
        runs.drain(0..drop_n);
    }
}

/// Updates the matching `trace_id` receipt in `runs` (and `latest_runs` if it is still newest).
pub fn finalize_receipt(
    runs: &mut [RoleRunReceipt],
    latest_runs: &mut BTreeMap<String, RoleRunReceipt>,
    slot: &RoleSlotState,
    outcome: RunOutcome,
    summary: Option<String>,
    now_ms: i64,
) {
    let Some(ref tid) = slot.trace_id else {
        return;
    };
    if let Some(r) = runs.iter_mut().rev().find(|r| &r.trace_id == tid) {
        r.outcome = outcome;
        r.finished_at_ms = Some(now_ms);
        if slot.session_id.is_some() {
            r.session_id = slot.session_id.clone();
        }
        if slot.tape_path.is_some() {
            r.tape_path = slot.tape_path.clone();
        }
        if summary.is_some() {
            r.summary = summary.clone();
        }
        if latest_runs.get(&slot.role).is_some_and(|cur| &cur.trace_id == tid) {
            latest_runs.insert(slot.role.clone(), r.clone());
        }
    }
}

/// Returns `true` when an error message indicates context-window exhaustion.
pub fn is_context_overflow_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    [
        "context length",
        "context_length_exceeded",
        "context window",
        "context overflow",
        "context exhausted",
        "maximum context",
        "token limit",
        "prompt is too long",
        "too many tokens",
    ]
    .iter()
    .any(|needle| low.contains(needle))
}

/// Returns `true` when `status` is a terminal scope state for scoped role-pool instances.
pub fn is_scope_terminal_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "approved" | "done" | "cancelled" | "canceled" | "closed" | "archived" | "blocked"
    )
}

/// Returns `true` when a local PID recorded for a spawned process is still alive and not a zombie.
pub fn is_live_non_zombie_pid(pid: u32) -> bool {
    if pid <= 1 || pid == std::process::id() {
        return false;
    }
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    if !impromptu_core::child::is_pid_alive(raw) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some((_, after_comm)) = stat.rsplit_once(')') {
                if let Some(state_ch) = after_comm.trim_start().chars().next() {
                    if matches!(state_ch, 'Z' | 'X' | 'x') {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Returns `true` when `pid` is a live non-zombie local process and (on Linux, whenever
/// `expected_trace_id` is non-empty) its `/proc/<pid>/environ` carries a matching
/// `IMP_POOL_TRACE_ID`, guarding against PID recycling across supervisor restarts.
pub fn is_live_pool_child_pid(pid: u32, expected_trace_id: Option<&str>) -> bool {
    if !is_live_non_zombie_pid(pid) {
        return false;
    }
    let Some(want) = expected_trace_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    #[cfg(target_os = "linux")]
    {
        std::fs::read(format!("/proc/{pid}/environ"))
            .is_ok_and(|raw| crate::process::environ_value(&raw, "IMP_POOL_TRACE_ID") == Some(want))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = want;
        true
    }
}

/// Returns `true` when `pid` is a live non-zombie detached ephemeral pool child
/// (`IMP_DIE_WITH_PARENT=0`, non-empty `IMP_POOL_ROLE` and `IMP_SCOPE_ID`) and, when
/// `expected_trace_id` is non-empty, its `IMP_POOL_TRACE_ID` matches.
pub fn is_live_detached_pool_child_pid(pid: u32, expected_trace_id: Option<&str>) -> bool {
    if !is_live_non_zombie_pid(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(raw) = std::fs::read(format!("/proc/{pid}/environ")) else {
            return false;
        };
        if !crate::process::environ_is_detached_pool_child(&raw) {
            return false;
        }
        match expected_trace_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(want) => crate::process::environ_value(&raw, "IMP_POOL_TRACE_ID") == Some(want),
            None => true,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = expected_trace_id;
        false
    }
}

/// Terminates a live local pool child process (and its process group when it is the group leader)
/// that may have been adopted across a supervisor restart.
///
/// On Linux, verifies `/proc/<pid>/environ` carries `IMP_POOL_TRACE_ID == expected_trace_id`
/// before signaling so a recycled PID can never be killed. Returns `true` when a matching process
/// was signaled.
pub fn terminate_pool_child_pid(pid: u32, expected_trace_id: &str, grace: std::time::Duration) -> bool {
    let want = expected_trace_id.trim();
    if want.is_empty() || !is_live_pool_child_pid(pid, Some(want)) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(raw) = i32::try_from(pid) else {
            return false;
        };
        let target_pid = nix::unistd::Pid::from_raw(raw);
        let is_pg_leader = nix::unistd::getpgid(Some(target_pid)).ok() == Some(target_pid);
        let sig_target = if is_pg_leader {
            nix::unistd::Pid::from_raw(-raw)
        } else {
            target_pid
        };
        let _ = nix::sys::signal::kill(sig_target, nix::sys::signal::Signal::SIGTERM);
        let deadline = std::time::Instant::now() + grace;
        while std::time::Instant::now() < deadline && is_live_non_zombie_pid(pid) {
            std::thread::sleep(std::time::Duration::from_millis(crate::process::REAP_POLL_MS));
        }
        if is_live_pool_child_pid(pid, Some(want)) {
            let _ = nix::sys::signal::kill(sig_target, nix::sys::signal::Signal::SIGKILL);
            let kill_dl = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < kill_dl && is_live_non_zombie_pid(pid) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        true
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = grace;
        false
    }
}

/// Returns `true` when `path` exists as a regular file with at least one byte (excluding 0-byte
/// placeholder tapes left behind by nested CLI invocations).
pub(crate) fn is_non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn stem_matches_pid(stem: &str, pid: u32) -> bool {
    let needle = format!("-{pid}-");
    stem.contains(&needle)
}

fn find_newest_tape_in_dir(
    traj_dir: &Path,
    exact_stem: Option<&str>,
    preferred_principal: Option<&str>,
    preferred_pid: Option<u32>,
) -> Option<(u8, String, PathBuf, SystemTime)> {
    let entries = std::fs::read_dir(traj_dir).ok()?;
    let mut best: Option<(u8, String, PathBuf, SystemTime)> = None;
    let mut consider = |path: PathBuf| {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        if !name.ends_with(".jsonl") || name.ends_with(".segments.jsonl") {
            return;
        }
        let Some(stem) = name.strip_suffix(".jsonl").filter(|s| !s.is_empty()) else {
            return;
        };
        if exact_stem.is_some_and(|want| stem != want) {
            return;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            return;
        };
        if !meta.is_file() || meta.len() == 0 {
            return;
        }
        let rank = if preferred_pid.is_some_and(|pid| stem_matches_pid(stem, pid)) {
            2
        } else if preferred_principal.is_some_and(|p| stem == p) {
            1
        } else {
            0
        };
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let replace = match &best {
            None => true,
            Some((best_rank, _, best_path, best_mtime)) => {
                (rank, mtime, &path) > (*best_rank, *best_mtime, best_path)
            }
        };
        if replace {
            best = Some((rank, stem.to_string(), path, mtime));
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&path) {
                for se in sub.flatten() {
                    consider(se.path());
                }
            }
        } else {
            consider(path);
        }
    }
    best
}

/// Discovers the best non-empty `plugins/tape` `.jsonl` trajectory file written by `principal` for
/// a local `proc://`, `stdio://`, or `inproc://` run, returning `(session_id, tape_path)`.
///
/// For `proc://` / `stdio://`, ignores 0-byte files and prefers stems matching `*-<preferred_pid>-*`
/// (the spawned agent's `<bin>-<pid>-<seq>.jsonl` session) or `== principal` ahead of newer sibling
/// tapes left behind by nested CLI subcommands sharing `XDG_STATE_HOME`.
pub fn discover_principal_tape(
    spawn_state_dir: Option<&Path>,
    principal: &str,
    scheme: &str,
    preferred_pid: Option<u32>,
) -> Option<(String, PathBuf)> {
    let low = scheme.trim().to_ascii_lowercase();
    if low == PROC_SCHEME || low == STDIO_SCHEME {
        let base = spawn_state_dir?;
        let traj = base.join(principal).join("impromptu").join("trajectories");
        return find_newest_tape_in_dir(&traj, None, Some(principal), preferred_pid)
            .map(|(_, stem, path, _)| (stem, path));
    }
    if low == INPROC_SCHEME {
        let mut dirs = Vec::new();
        if let Some(base) = spawn_state_dir {
            dirs.push(base.join("trajectories"));
            if base.file_name().is_some_and(|n| n == "agents") {
                if let Some(parent) = base.parent() {
                    dirs.push(parent.join("trajectories"));
                }
            }
        }
        dirs.push(impromptu_core::config::state_dir().join("trajectories"));
        let mut best: Option<(u8, String, PathBuf, SystemTime)> = None;
        for dir in dirs {
            if let Some(cand) = find_newest_tape_in_dir(&dir, Some(principal), None, None) {
                if best.as_ref().is_none_or(|b| (cand.0, cand.3, &cand.2) > (b.0, b.3, &b.2)) {
                    best = Some(cand);
                }
            }
        }
        return best.map(|(_, stem, path, _)| (stem, path));
    }
    None
}

/// Returns `true` when `scheme` runs on the local host filesystem (`proc`, `inproc`, `stdio`).
pub fn is_local_tape_scheme(scheme: &str) -> bool {
    let low = scheme.trim();
    low.eq_ignore_ascii_case(PROC_SCHEME)
        || low.eq_ignore_ascii_case(INPROC_SCHEME)
        || low.eq_ignore_ascii_case(STDIO_SCHEME)
}

/// Resolves the `--resume` target (or `IMP_RESUME_SESSION` for custom external commands) for a
/// clean, resumable [`RoleLifecycle::Scoped`] slot. For local `imp` schemes, requires an existing
/// non-empty `.jsonl` tape file on disk so `plugins/tape` never fails initialization on a missing
/// tape or silently discards prior context on a 0-byte file.
pub fn resolve_resume_target(
    slot: &RoleSlotState,
    spawn_state_dir: Option<&Path>,
    scheme: &str,
    is_custom_cmd: bool,
) -> Option<String> {
    if slot.lifecycle != RoleLifecycle::Scoped || !slot.resumable || slot.retired {
        return None;
    }
    if is_custom_cmd {
        return slot.session_id.clone().or_else(|| Some(slot.principal.clone()));
    }
    if is_local_tape_scheme(scheme) {
        if let Some(ref tp) = slot.tape_path {
            if is_non_empty_file(Path::new(tp)) {
                return Some(tp.clone());
            }
        }
        return discover_principal_tape(spawn_state_dir, &slot.principal, scheme, slot.pid)
            .map(|(_, path)| path.to_string_lossy().into_owned());
    }
    slot.session_id.clone().or_else(|| Some(slot.principal.clone()))
}

/// Parameters for the single role-agnostic [`build_pool_child_spec`] builder.
pub struct PoolSpawnRequest<'a> {
    pub pool: &'a ResolvedRolePool,
    pub scope_kind: PoolScope,
    pub scope_id: &'a str,
    pub principal: &'a str,
    pub seat: u32,
    pub round: u32,
    pub attempt: u32,
    pub trace_id: &'a str,
    pub session_id: &'a str,
    pub resume_target: Option<&'a str>,
    pub model: Option<&'a str>,
    pub prompt: String,
    pub cwd: Option<PathBuf>,
    pub workspace: Option<SpawnWorkspace>,
    pub reused_workspace_id: Option<&'a str>,
    pub pending_cl: Option<&'a str>,
    pub file_scopes: &'a [String],
    pub channel: Option<String>,
    pub extra_tags: &'a [String],
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Builds a [`ChildSpec`] for any [`ResolvedRolePool`] (`imp` or arbitrary external `command`).
///
/// Static role `system_prompt` is copied verbatim without interpolating any task/scope metadata,
/// preserving byte-identical prefix KV-cache reuse across instances and rounds; all dynamic scope
/// context lives strictly in `prompt` (user turn payload) and `IMP_*` environment variables.
pub fn build_pool_child_spec(req: PoolSpawnRequest<'_>) -> Result<ChildSpec, String> {
    let pool = req.pool;
    let scheme = pool.target_scheme.trim();
    let is_custom = pool.is_custom_cmd();
    let (target, cmd, extra_args) = if is_custom {
        let mut full_cmd = pool.command.clone();
        full_cmd.extend(pool.args.iter().cloned());
        let Some(prog) = full_cmd.first().map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            return Err(format!("swarm.pools.{}.command[0] must be non-empty", pool.role));
        };
        if scheme.eq_ignore_ascii_case(STDIO_SCHEME) {
            let rest = full_cmd[1..].to_vec();
            (format!("{STDIO_SCHEME}://{prog}"), (!rest.is_empty()).then_some(rest), Vec::new())
        } else {
            (format!("{scheme}://{}", req.principal), Some(full_cmd), Vec::new())
        }
    } else {
        let mut ea = Vec::new();
        if let Some(ref cp) = pool.config {
            ea.extend(["--config".to_string(), cp.to_string_lossy().into_owned()]);
        }
        if !pool.stack.is_empty() {
            ea.extend(["--stack".to_string(), pool.stack.join(",")]);
        }
        if let Some(resume_ref) = req.resume_target {
            ea.extend(["--resume".to_string(), resume_ref.to_string()]);
        }
        ea.extend(pool.args.iter().cloned());
        (format!("{scheme}://{}", req.principal), None, ea)
    };

    let tier = pool.sandbox_tier();
    let mut env = BTreeMap::new();
    for (k, v) in &pool.env {
        if k != ENV_STORE_ADMIN_TOKEN && k != ENV_STORE_AUTH_TOKEN {
            env.insert(k.clone(), v.clone());
        }
    }
    env.insert("IMP_TIER".into(), tier.to_string());
    env.insert("IMP_POOL_ROLE".into(), pool.role.clone());
    env.insert("IMP_POOL_LIFECYCLE".into(), pool.lifecycle.as_str().to_string());
    env.insert("IMP_SCOPE_KIND".into(), req.scope_kind.as_str().to_string());
    env.insert("IMP_SCOPE_ID".into(), req.scope_id.to_string());
    if req.scope_kind == PoolScope::Task {
        env.insert("IMP_TASK_ID".into(), req.scope_id.to_string());
    }
    env.insert("IMP_SEAT".into(), req.seat.to_string());
    env.insert("IMP_ROUND".into(), req.round.to_string());
    env.insert("IMP_ATTEMPT".into(), req.attempt.to_string());
    env.insert("IMP_POOL_TRACE_ID".into(), req.trace_id.to_string());
    env.insert("IMP_SESSION_ID".into(), req.session_id.to_string());
    if let Some(r) = req.resume_target {
        env.insert("IMP_RESUME_SESSION".into(), r.to_string());
    }
    if !req.file_scopes.is_empty() || pool.binding == PoolBinding::TaskClaim {
        env.insert("IMP_FILE_SCOPES".into(), req.file_scopes.join(","));
    }
    if let Some(ws_id) = req.reused_workspace_id {
        env.insert("IMP_WORKSPACE_ID".into(), ws_id.to_string());
    }
    if let Some(cl) = req.pending_cl {
        env.insert("IMP_PENDING_CL".into(), cl.to_string());
    }
    if let Some(ref sb) = pool.sandbox {
        env.insert("IMP_SANDBOX".into(), sb.clone());
    }
    if pool.read_only {
        env.insert("IMP_READ_ONLY".into(), "1".into());
    }
    if is_custom {
        if let Some(m) = req.model {
            env.insert("IMP_POOL_MODEL".into(), m.to_string());
        }
        env.insert(
            "IMP_PROMPT".into(),
            truncate_utf8_bytes(&req.prompt, MAX_ENV_PROMPT_BYTES).to_string(),
        );
    }

    let mut tags = vec![
        "ephemeral".to_string(),
        format!("ephemeral_for:{}", req.scope_id),
        format!("sandbox:{}", tier.to_ascii_lowercase()),
        format!("{TAG_PREFIX_POOL}{}", pool.role),
    ];
    for t in req.extra_tags {
        if !tags.contains(t) {
            tags.push(t.clone());
        }
    }

    let mut meta = json!({
        "sandbox_tier": tier,
        "scope_kind": req.scope_kind.as_str(),
        "scope_id": req.scope_id,
        "pool_role": pool.role,
        "pool_lifecycle": pool.lifecycle.as_str(),
        "pool_binding": pool.binding.as_str(),
        "seat": req.seat,
        "round": req.round,
        "attempt": req.attempt,
        "trace_id": req.trace_id,
        "session_id": req.session_id,
        "resumed": req.resume_target.is_some(),
        "ephemeral": true,
        "ephemeral_for": req.scope_id,
        "lifecycle": "ephemeral",
    });
    if req.scope_kind == PoolScope::Task {
        meta["task_id"] = json!(req.scope_id);
    }
    if !req.file_scopes.is_empty() || pool.binding == PoolBinding::TaskClaim {
        meta["file_scopes"] = json!(req.file_scopes);
    }
    if let Some(r) = req.resume_target {
        meta["resume_session_id"] = json!(r);
    }
    if let Some(ws_id) = req.reused_workspace_id {
        meta["workspace_id"] = json!(ws_id);
    }
    if let Some(cl) = req.pending_cl {
        meta["pending_cl"] = json!(cl);
    }
    if pool.read_only {
        meta["read_only"] = json!(true);
    }
    if !pool.skills.is_empty() {
        meta["skills"] = json!(pool.skills);
    }
    if !pool.tools.is_empty() {
        meta["tools"] = json!(pool.tools);
    }
    if !pool.stack.is_empty() {
        meta["stack"] = json!(pool.stack);
    }
    if !pool.plugins.is_empty() {
        meta["plugins"] = json!(pool.plugins);
    }
    if let Some(summary) = pool.command_summary() {
        meta["command"] = json!(summary);
    }

    let inproc = scheme.eq_ignore_ascii_case(INPROC_SCHEME).then_some(InprocOptions {
        fork_mode: InprocForkMode::Cold,
        ..Default::default()
    });
    let skills = (!is_custom && !pool.explicit_skills.is_empty())
        .then(|| pool.explicit_skills.clone());
    let tools = (!is_custom && !pool.tools.is_empty()).then(|| pool.tools.clone());

    Ok(ChildSpec {
        target,
        principal: req.principal.to_string(),
        inproc,
        role: Some(pool.role.clone()),
        model: req.model.map(str::to_string),
        system_prompt: if is_custom { None } else { pool.system_prompt.clone() },
        skills,
        tools,
        prompt: Some(req.prompt),
        cmd,
        cwd: req.cwd,
        workspace: req.workspace,
        env,
        extra_args,
        keep_alive: Some(false),
        channel: req.channel,
        tags,
        meta,
        reset_circuit: false,
        detach_on_shutdown: pool.lifecycle.is_ephemeral()
            && scheme.eq_ignore_ascii_case(PROC_SCHEME),
    })
}

/// Read-only snapshot of a single configured ephemeral role pool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolePoolSnapshot {
    pub role: String,
    pub lifecycle: RoleLifecycle,
    pub scope: PoolScope,
    pub binding: PoolBinding,
    pub active_count: usize,
    pub max_concurrent: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_principals: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stack: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    pub workspace_mode: WorkspaceMode,
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only: bool,
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_run: Option<RoleRunReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    pub config_writable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_writable_reason: Option<String>,
    pub model_editable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_readonly_reason: Option<String>,
}

/// Read-only snapshot of all configured ephemeral role pools in deterministic `BTreeMap` order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolePoolsSnapshot {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    pub pools: BTreeMap<String, RolePoolSnapshot>,
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub paused_by_external_override: bool,
    pub config_writable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_writable_reason: Option<String>,
}

/// Typed error returned by [`set_role_pool_model`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RolePoolConfigError {
    Disabled,
    UnknownRole(String),
    Standing(String),
    ExternalCommandOnly(String),
    NotFound(String),
    ReadOnly(String),
    Invalid(String),
    Io(String),
}

impl fmt::Display for RolePoolConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => f.write_str("ephemeral role-pool dispatch is disabled"),
            Self::UnknownRole(r) => write!(f, "unknown ephemeral role pool '{r}'"),
            Self::Standing(r) => {
                write!(f, "role pool '{r}' is standing; update its standing agent model instead")
            }
            Self::ExternalCommandOnly(r) => {
                write!(f, "role pool '{r}' runs an external command without a configured model")
            }
            Self::NotFound(m) | Self::ReadOnly(m) | Self::Invalid(m) | Self::Io(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for RolePoolConfigError {}

/// Outcome of persisting a new model for a role pool via [`set_role_pool_model`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolePoolModelUpdate {
    pub role: String,
    pub model: String,
    pub updated_role_model: bool,
    pub updated_pool_model: bool,
    pub updated_legacy_default: bool,
}

fn is_json_config_path(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "json" || e == "jsonc")
}

fn config_parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

fn is_file_writable(path: &Path, meta: &std::fs::Metadata) -> bool {
    if !meta.is_file() || meta.permissions().readonly() {
        return false;
    }
    #[cfg(unix)]
    {
        use nix::unistd::{access, AccessFlags};
        use std::os::unix::fs::PermissionsExt;
        if (meta.permissions().mode() & 0o222) == 0 {
            return false;
        }
        access(path, AccessFlags::W_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        true
    }
}

fn is_dir_writable(dir: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || meta.permissions().readonly() {
        return false;
    }
    #[cfg(unix)]
    {
        use nix::unistd::{access, AccessFlags};
        use std::os::unix::fs::PermissionsExt;
        if (meta.permissions().mode() & 0o222) == 0 {
            return false;
        }
        access(dir, AccessFlags::W_OK | AccessFlags::X_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn role_pool_config_unwritable_reason(
    config_path: Option<&Path>,
    protected_paths: &[PathBuf],
) -> Option<String> {
    let Some(cp) = config_path else {
        return Some("config_path is not configured on this server".to_string());
    };
    if is_bundle_default_config_path(cp, protected_paths) {
        return Some(format!("config file {} is a protected bundle default", cp.display()));
    }
    let resolved = match resolve_symlink_target(cp) {
        Ok(p) => p,
        Err(e) => return Some(format!("cannot resolve config path {}: {e}", cp.display())),
    };
    if is_bundle_default_config_path(&resolved, protected_paths) {
        return Some(format!(
            "config target {} is a protected bundle default",
            resolved.display()
        ));
    }
    let meta = match std::fs::metadata(&resolved) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Some(format!("config file {} does not exist", cp.display()));
        }
        Err(e) => return Some(format!("cannot access config file {}: {e}", cp.display())),
    };
    if !is_file_writable(&resolved, &meta) {
        return Some(format!("config file {} is read-only", cp.display()));
    }
    let parent = config_parent_dir(&resolved);
    if !is_dir_writable(parent) {
        return Some(format!("config directory {} is read-only", parent.display()));
    }
    None
}

fn map_atomic_write_err(parent: &Path, err: String) -> RolePoolConfigError {
    let low = err.to_ascii_lowercase();
    if !is_dir_writable(parent)
        || low.contains("permission denied")
        || low.contains("read-only file system")
    {
        RolePoolConfigError::ReadOnly(err)
    } else {
        RolePoolConfigError::Io(err)
    }
}

fn set_toml_string_in_table(tbl: &mut dyn toml_edit::TableLike, key: &str, value: &str) {
    if let Some(toml_edit::Item::Value(slot)) = tbl.get_mut(key) {
        let prefix = slot.decor().prefix().and_then(|r| r.as_str()).map(str::to_string);
        let suffix = slot.decor().suffix().and_then(|r| r.as_str()).map(str::to_string);
        let mut next = toml_edit::Value::from(value);
        let decor = next.decor_mut();
        if let Some(p) = prefix {
            decor.set_prefix(p);
        }
        if let Some(s) = suffix {
            decor.set_suffix(s);
        }
        *slot = next;
    } else {
        tbl.insert(key, toml_edit::value(value));
    }
}

fn patch_role_pool_toml(
    raw: &str,
    resolved: &Path,
    role: &str,
    is_default_worker_role: bool,
    clean_model: &str,
) -> Result<(String, bool, bool, bool), RolePoolConfigError> {
    let mut doc: toml_edit::DocumentMut = raw
        .parse()
        .map_err(|e| RolePoolConfigError::Invalid(format!("invalid TOML: {e}")))?;

    // 1. Patch any case-insensitively matching `[roles.<Role>].model`, or insert `[roles.<role>]`
    //    if absent so `[roles.<role>].model` stays the single authoritative role model.
    if doc.get("roles").is_some_and(|item| !item.is_none() && item.as_table_like().is_none()) {
        return Err(RolePoolConfigError::Invalid("[roles] must be a table".into()));
    }
    if doc.get("roles").is_none_or(toml_edit::Item::is_none) {
        let mut tbl = toml_edit::Table::new();
        tbl.set_implicit(true);
        doc.insert("roles", toml_edit::Item::Table(tbl));
    }
    let mut updated_role_model = false;
    if let Some(roles_tbl) = doc.get_mut("roles").and_then(toml_edit::Item::as_table_like_mut) {
        let matching: Vec<String> = roles_tbl
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(role))
            .map(|(k, _)| k.to_string())
            .collect();
        if matching.is_empty() {
            let mut rt = toml_edit::Table::new();
            rt.insert("model", toml_edit::value(clean_model));
            roles_tbl.insert(role, toml_edit::Item::Table(rt));
            updated_role_model = true;
        } else {
            for key in matching {
                let role_tbl = roles_tbl
                    .get_mut(&key)
                    .and_then(toml_edit::Item::as_table_like_mut)
                    .ok_or_else(|| {
                        RolePoolConfigError::Invalid(format!("[roles.{key}] must be a table"))
                    })?;
                set_toml_string_in_table(role_tbl, "model", clean_model);
                updated_role_model = true;
            }
        }
    }

    // 2. Patch any already-present `[swarm.pools.<Role>].model` override in lockstep.
    let mut updated_pool_model = false;
    let mut has_explicit_pool = false;
    if let Some(pools_tbl) = doc
        .get_mut("swarm")
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|s| s.get_mut("pools"))
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        let matching: Vec<String> = pools_tbl
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(role))
            .map(|(k, _)| k.to_string())
            .collect();
        has_explicit_pool = !matching.is_empty();
        for key in matching {
            if let Some(pt) = pools_tbl.get_mut(&key).and_then(toml_edit::Item::as_table_like_mut) {
                if pt.get("model").is_some_and(|item| !item.is_none()) {
                    set_toml_string_in_table(pt, "model", clean_model);
                    updated_pool_model = true;
                }
            }
        }
    }

    // 3. Keep legacy `[swarm.task_dispatch].default_worker_model` synchronized when updating the
    //    default worker role (if set, or when the pool is synthesized from `[swarm.task_dispatch]`).
    let mut updated_legacy_default = false;
    if is_default_worker_role {
        if let Some(td_tbl) = doc
            .get_mut("swarm")
            .and_then(toml_edit::Item::as_table_like_mut)
            .and_then(|s| s.get_mut("task_dispatch"))
            .and_then(toml_edit::Item::as_table_like_mut)
        {
            if !has_explicit_pool
                || td_tbl.get("default_worker_model").is_some_and(|item| !item.is_none())
            {
                set_toml_string_in_table(td_tbl, "default_worker_model", clean_model);
                updated_legacy_default = true;
            }
        }
    }

    let rendered = doc.to_string();
    let parsed: Value = parse_toml_str(&rendered).map_err(RolePoolConfigError::Invalid)?;
    let _ = TaskDispatchConfig::from_config_root(&parsed, resolved)
        .map_err(RolePoolConfigError::Invalid)?;
    Ok((rendered, updated_role_model, updated_pool_model, updated_legacy_default))
}

fn patch_role_pool_json(
    existing: &Value,
    resolved: &Path,
    role: &str,
    is_default_worker_role: bool,
    clean_model: &str,
) -> Result<(Value, bool, bool, bool), RolePoolConfigError> {
    let mut next = existing.clone();
    let root = next
        .as_object_mut()
        .ok_or_else(|| RolePoolConfigError::Invalid("config root must be an object".into()))?;

    if root.get("roles").is_some_and(|v| !v.is_null() && !v.is_object()) {
        return Err(RolePoolConfigError::Invalid("roles must be an object".into()));
    }
    let roles_entry = root.entry("roles").or_insert_with(|| json!({}));
    if roles_entry.is_null() {
        *roles_entry = json!({});
    }
    let roles_tbl = roles_entry
        .as_object_mut()
        .ok_or_else(|| RolePoolConfigError::Invalid("roles must be an object".into()))?;
    let mut updated_role_model = false;
    let mut matched_role = false;
    for (name, val) in roles_tbl.iter_mut() {
        if !name.eq_ignore_ascii_case(role) {
            continue;
        }
        matched_role = true;
        let rt = val
            .as_object_mut()
            .ok_or_else(|| RolePoolConfigError::Invalid(format!("roles.{name} must be an object")))?;
        rt.insert("model".into(), Value::String(clean_model.to_string()));
        updated_role_model = true;
    }
    if !matched_role {
        roles_tbl.insert(role.to_string(), json!({ "model": clean_model }));
        updated_role_model = true;
    }

    let mut updated_pool_model = false;
    let mut has_explicit_pool = false;
    if let Some(pools_tbl) = root
        .get_mut("swarm")
        .and_then(Value::as_object_mut)
        .and_then(|s| s.get_mut("pools"))
        .and_then(Value::as_object_mut)
    {
        for (name, val) in pools_tbl.iter_mut() {
            if !name.eq_ignore_ascii_case(role) {
                continue;
            }
            has_explicit_pool = true;
            if let Some(pt) = val.as_object_mut() {
                if pt.get("model").is_some_and(|v| !v.is_null()) {
                    pt.insert("model".into(), Value::String(clean_model.to_string()));
                    updated_pool_model = true;
                }
            }
        }
    }

    let mut updated_legacy_default = false;
    if is_default_worker_role {
        if let Some(td_tbl) = root
            .get_mut("swarm")
            .and_then(Value::as_object_mut)
            .and_then(|s| s.get_mut("task_dispatch"))
            .and_then(Value::as_object_mut)
        {
            if !has_explicit_pool
                || td_tbl.get("default_worker_model").is_some_and(|v| !v.is_null())
            {
                td_tbl.insert("default_worker_model".into(), Value::String(clean_model.to_string()));
                updated_legacy_default = true;
            }
        }
    }

    let _ = TaskDispatchConfig::from_config_root(&next, resolved)
        .map_err(RolePoolConfigError::Invalid)?;
    Ok((next, updated_role_model, updated_pool_model, updated_legacy_default))
}

/// Atomically updates `[roles.<role>].model` (case-insensitive match mirroring
/// `impromptu_core::config::resolve_role_and_swarm_models`) and any configured
/// `[swarm.pools.<role>].model` override (plus legacy `[swarm.task_dispatch].default_worker_model`
/// when `role` is the default worker role) in `config_path`.
///
/// Preserves TOML comments, formatting, and dotfile symlinks via `toml_edit::DocumentMut` and
/// [`resolve_symlink_target`], supports JSON/JSONC configs, and fails closed on missing, protected,
/// read-only (file or parent directory), malformed, disabled, or unknown-role configs.
pub fn set_role_pool_model(
    config_path: &Path,
    protected_paths: &[PathBuf],
    role: &str,
    model: &str,
) -> Result<RolePoolModelUpdate, RolePoolConfigError> {
    let norm_role = normalize_pool_role(role).map_err(RolePoolConfigError::Invalid)?;
    let clean_model = opt_trimmed_str(Some(model))
        .ok_or_else(|| RolePoolConfigError::Invalid("model must be non-empty".into()))?;
    let _guard = lock_or_recover(&ROLE_POOL_CONFIG_LOCK);
    if is_bundle_default_config_path(config_path, protected_paths) {
        return Err(RolePoolConfigError::ReadOnly(format!(
            "refusing to mutate protected config {}",
            config_path.display()
        )));
    }
    let resolved = resolve_symlink_target(config_path).map_err(RolePoolConfigError::ReadOnly)?;
    if is_bundle_default_config_path(&resolved, protected_paths) {
        return Err(RolePoolConfigError::ReadOnly(format!(
            "refusing to mutate protected config target {}",
            resolved.display()
        )));
    }
    let meta = std::fs::metadata(&resolved).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => RolePoolConfigError::NotFound(format!(
            "config file {} does not exist",
            config_path.display()
        )),
        std::io::ErrorKind::PermissionDenied => RolePoolConfigError::ReadOnly(format!(
            "config file {} is not writable: {e}",
            config_path.display()
        )),
        _ => RolePoolConfigError::Io(format!("failed to stat {}: {e}", config_path.display())),
    })?;
    if !is_file_writable(&resolved, &meta) {
        return Err(RolePoolConfigError::ReadOnly(format!(
            "config file {} is not writable",
            config_path.display()
        )));
    }
    let parent = config_parent_dir(&resolved);
    if !is_dir_writable(parent) {
        return Err(RolePoolConfigError::ReadOnly(format!(
            "config directory {} is not writable",
            parent.display()
        )));
    }

    let check_pool = |cur_cfg: &TaskDispatchConfig| -> Result<bool, RolePoolConfigError> {
        if !cur_cfg.enabled {
            return Err(RolePoolConfigError::Disabled);
        }
        let pools = resolve_role_pools(cur_cfg);
        match pools.get(&norm_role) {
            Some(p) if !p.lifecycle.is_ephemeral() => {
                return Err(RolePoolConfigError::Standing(norm_role.clone()));
            }
            Some(p) if p.is_custom_cmd() && !p.has_explicit_model() => {
                return Err(RolePoolConfigError::ExternalCommandOnly(norm_role.clone()));
            }
            Some(_) => {}
            None => return Err(RolePoolConfigError::UnknownRole(norm_role.clone())),
        }
        let def_role = opt_trimmed_str(Some(&cur_cfg.default_worker_role)).unwrap_or("worker");
        Ok(def_role.eq_ignore_ascii_case(&norm_role))
    };

    if is_json_config_path(&resolved) {
        let existing = load_config_json(&resolved).map_err(RolePoolConfigError::Invalid)?;
        let cur_cfg = TaskDispatchConfig::from_config_root(&existing, &resolved)
            .map_err(RolePoolConfigError::Invalid)?;
        let is_default_worker = check_pool(&cur_cfg)?;
        let (next, updated_role_model, updated_pool_model, updated_legacy_default) =
            patch_role_pool_json(&existing, &resolved, &norm_role, is_default_worker, clean_model)?;
        save_config_json(&resolved, &next, Some(&existing))
            .map_err(|e| map_atomic_write_err(parent, e))?;
        return Ok(RolePoolModelUpdate {
            role: norm_role,
            model: clean_model.to_string(),
            updated_role_model,
            updated_pool_model,
            updated_legacy_default,
        });
    }

    let raw = std::fs::read_to_string(&resolved).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => RolePoolConfigError::NotFound(format!(
            "config file {} does not exist",
            config_path.display()
        )),
        std::io::ErrorKind::PermissionDenied => RolePoolConfigError::ReadOnly(format!(
            "config file {} is not readable: {e}",
            config_path.display()
        )),
        _ => RolePoolConfigError::Io(format!("failed to read {}: {e}", config_path.display())),
    })?;
    let existing: Value = parse_toml_str(&raw).map_err(RolePoolConfigError::Invalid)?;
    let cur_cfg = TaskDispatchConfig::from_config_root(&existing, &resolved)
        .map_err(RolePoolConfigError::Invalid)?;
    let is_default_worker = check_pool(&cur_cfg)?;
    let (rendered, updated_role_model, updated_pool_model, updated_legacy_default) =
        patch_role_pool_toml(&raw, &resolved, &norm_role, is_default_worker, clean_model)?;
    if rendered != raw {
        write_file_atomic(&resolved, rendered.as_bytes())
            .map_err(|e| map_atomic_write_err(parent, e))?;
    }
    Ok(RolePoolModelUpdate {
        role: norm_role,
        model: clean_model.to_string(),
        updated_role_model,
        updated_pool_model,
        updated_legacy_default,
    })
}

/// Read-only mirror of `TaskDispatcher::apply_external_pause_override` so pause, resume, and fresh
/// `reset_circuit: true` state nodes reflect immediately in snapshots without mutating Store.
fn apply_external_pause_snapshot(
    store: &Store,
    owner_principal: &str,
    ledger: &mut DispatchLedger,
) -> Result<(), String> {
    let mut pending_reset_at: Vec<i64> = Vec::new();
    for sid in external_pause_state_ids(owner_principal) {
        let Some(node) = store.node_get(&sid)? else {
            continue;
        };
        if node.deleted {
            continue;
        }
        match node.body.get("paused").and_then(Value::as_bool) {
            Some(true) => {
                if !ledger.circuit_open {
                    ledger.circuit_open = true;
                    ledger.circuit_opened_by_external_pause = true;
                    ledger.circuit_opened_at_ms = Some(node.updated_at);
                    ledger.circuit_reason = Some(
                        opt_trimmed_str(node.body.get("reason").and_then(Value::as_str))
                            .unwrap_or("external pause override")
                            .to_string(),
                    );
                }
                return Ok(());
            }
            Some(false)
                if node.body.get("reset_circuit").and_then(Value::as_bool) == Some(true) =>
            {
                let stamp = (node.updated_at, node.version);
                if ledger.consumed_circuit_resets.get(&sid).is_none_or(|prev| stamp > *prev) {
                    pending_reset_at.push(stamp.0);
                }
            }
            _ => {}
        }
    }
    let opened_at = ledger.circuit_opened_at_ms.unwrap_or(0);
    let has_fresh_reset = pending_reset_at.into_iter().any(|ts| ts >= opened_at);
    if has_fresh_reset || (ledger.circuit_open && ledger.circuit_opened_by_external_pause) {
        ledger.circuit_open = false;
        ledger.circuit_opened_by_external_pause = false;
        ledger.circuit_opened_at_ms = None;
        ledger.circuit_reason = None;
    }
    Ok(())
}

fn read_latest_dispatch_ledger(
    store: &Store,
    dispatcher_principal: Option<&str>,
) -> Result<(DispatchLedger, String), String> {
    if let Some(principal) = opt_trimmed_str(dispatcher_principal) {
        let owner = Caller::new(principal).principal;
        let sid = format_state_node_id(&owner, STATE_TASK_DISPATCH_STATE)?;
        let ledger = match store.node_get(&sid)? {
            Some(n) if !n.deleted && !n.body.is_null() => serde_json::from_value(n.body)
                .map_err(|e| format!("corrupt {STATE_TASK_DISPATCH_STATE}: {e}"))?,
            _ => DispatchLedger::default(),
        };
        return Ok((ledger, owner));
    }
    let state_nodes = store.node_query(NodeQuery {
        tags: vec![TAG_STATE.into()],
        limit: None,
        ..Default::default()
    })?;
    let best = state_nodes
        .into_iter()
        .filter(|n| {
            !n.deleted
                && !n.body.is_null()
                && split_state_node_key(&n.id) == Some(STATE_TASK_DISPATCH_STATE)
        })
        .max_by(|a, b| (a.updated_at, a.version, &a.id).cmp(&(b.updated_at, b.version, &b.id)));
    match best {
        Some(n) => {
            let owner = n.owner.clone();
            let ledger = serde_json::from_value(n.body)
                .map_err(|e| format!("corrupt {STATE_TASK_DISPATCH_STATE}: {e}"))?;
            Ok((ledger, owner))
        }
        None => Ok((DispatchLedger::default(), "agent:lead".to_string())),
    }
}

fn actor_matches_pool(actor: &Actor, pool: &ResolvedRolePool) -> bool {
    if actor.tags.iter().any(|t| t.trim().to_ascii_lowercase().starts_with(TAG_PREFIX_FORK_OF)) {
        return false;
    }
    if let Some(pr) = actor.meta.get("pool_role").and_then(Value::as_str) {
        return pr.trim().eq_ignore_ascii_case(&pool.role);
    }
    let pool_tag = format!("{TAG_PREFIX_POOL}{}", pool.role);
    let role_tag = format!("role:{}", pool.role);
    if actor.tags.iter().any(|t| {
        let low = t.trim().to_ascii_lowercase();
        low == pool_tag || low == role_tag
    }) {
        return true;
    }
    pool.legacy_id_format && is_task_dispatch_worker_id(actor.short_id())
}

fn legacy_latest_run(
    store: &Store,
    ledger: &DispatchLedger,
    role: &str,
) -> Option<RoleRunReceipt> {
    let (task_id, rec) = ledger
        .tasks
        .iter()
        .filter(|(_, r)| r.last_dispatched_ms.is_some() || r.last_worker.is_some())
        .max_by(|(aid, a), (bid, b)| {
            (a.last_dispatched_ms.unwrap_or(0), a.dispatch_attempts, aid.as_str()).cmp(&(
                b.last_dispatched_ms.unwrap_or(0),
                b.dispatch_attempts,
                bid.as_str(),
            ))
        })?;
    let node = store.node_get(task_id).ok().flatten().filter(|n| !n.deleted);
    let scope_title = node
        .as_ref()
        .and_then(|n| opt_trimmed_str(n.body.get("title").and_then(Value::as_str)))
        .map(str::to_string);
    let thread_id = node
        .as_ref()
        .and_then(|n| opt_trimmed_str(n.body.get("thread_id").and_then(Value::as_str)))
        .map(str::to_string);
    let principal = rec.last_worker.clone().unwrap_or_else(|| format!("w-{task_id}"));
    Some(RoleRunReceipt {
        role: role.to_string(),
        scope_kind: PoolScope::Task,
        scope_id: task_id.clone(),
        scope_title,
        thread_id,
        seat: 1,
        principal,
        round: rec.dispatch_attempts.max(1),
        attempt: rec.dispatch_attempts.max(1),
        resumed: false,
        resumed_from: None,
        session_id: None,
        tape_path: None,
        trace_id: String::new(),
        model: None,
        started_at_ms: rec.last_dispatched_ms.unwrap_or(0),
        finished_at_ms: None,
        outcome: if rec.last_error.is_some() { RunOutcome::Failed } else { RunOutcome::Completed },
        summary: rec.last_error.clone(),
    })
}

/// Reads a deterministic `BTreeMap`-ordered snapshot of all configured ephemeral role pools
/// (excluding `lifecycle = "standing"` entries). Returns `enabled = false` with an empty `pools`
/// map when `[swarm.task_dispatch].enabled` is `false`.
pub fn read_role_pools_snapshot(
    store: &Store,
    config_path: Option<&Path>,
    protected_paths: &[PathBuf],
    dispatcher_principal: Option<&str>,
    stale_secs: u64,
    now_ms: i64,
) -> Result<RolePoolsSnapshot, String> {
    let cfg = TaskDispatchConfig::from_config_path(config_path)?;
    let config_writable_reason = role_pool_config_unwritable_reason(config_path, protected_paths);
    let config_writable = config_writable_reason.is_none();
    if !cfg.enabled {
        let disabled_reason = Some(match config_path {
            None => "config_path is not configured on this server".to_string(),
            Some(cp) if !cp.exists() => format!("config file {} does not exist", cp.display()),
            Some(_) => "[swarm.task_dispatch].enabled is false".to_string(),
        });
        return Ok(RolePoolsSnapshot {
            enabled: false,
            disabled_reason,
            pools: BTreeMap::new(),
            paused: false,
            pause_reason: None,
            paused_at_ms: None,
            paused_by_external_override: false,
            config_writable,
            config_writable_reason,
        });
    }

    let eff_dispatcher = dispatcher_principal.or(cfg.dispatcher_principal.as_deref());
    let (mut ledger, owner) = read_latest_dispatch_ledger(store, eff_dispatcher)?;
    apply_external_pause_snapshot(store, &owner, &mut ledger)?;
    let paused = ledger.circuit_open;
    let pause_reason = opt_trimmed_str(ledger.circuit_reason.as_deref()).map(str::to_string);

    let agents = agent_list(store, None, None)?;
    let known_actor_ids: HashSet<String> =
        agents.iter().map(|a| a.short_id().to_string()).collect();
    let active_ephemeral: Vec<&Actor> = agents
        .iter()
        .filter(|a| classify_actor_lifecycle(a, stale_secs, now_ms) == ActorLifecycle::EphemeralActive)
        .collect();

    let default_role = opt_trimmed_str(Some(&cfg.default_worker_role))
        .unwrap_or("worker")
        .to_ascii_lowercase();
    let resolved = resolve_role_pools(&cfg);
    let mut pools = BTreeMap::new();
    for (role, pool) in resolved {
        if !pool.lifecycle.is_ephemeral() {
            continue;
        }
        let mut active_set: BTreeSet<String> = active_ephemeral
            .iter()
            .filter(|a| actor_matches_pool(a, &pool))
            .map(|a| a.short_id().to_string())
            .collect();
        // Also count active local-PID slots that have not yet registered an Actor node (e.g.
        // standalone `SpawnHandle` without `ActorBridge`).
        let all_slots = ledger
            .tasks
            .values()
            .flat_map(|r| r.role_slots.values())
            .chain(ledger.thread_scopes.values().flat_map(|r| r.role_slots.values()));
        for slot in all_slots {
            if slot.active
                && !slot.retired
                && slot.role.eq_ignore_ascii_case(&role)
                && !known_actor_ids.contains(&slot.principal)
                && slot.pid.is_some_and(|pid| is_live_pool_child_pid(pid, slot.trace_id.as_deref()))
            {
                active_set.insert(slot.principal.clone());
            }
        }
        let active_principals: Vec<String> = active_set.into_iter().collect();
        let latest_run = ledger.latest_runs.get(&role).cloned().or_else(|| {
            (pool.binding == PoolBinding::TaskClaim && role == default_role)
                .then(|| legacy_latest_run(store, &ledger, &role))
                .flatten()
        });
        let trace_id = latest_run
            .as_ref()
            .and_then(|r| opt_trimmed_str(Some(&r.trace_id)))
            .map(str::to_string);
        let external_cmd_only = pool.is_custom_cmd() && !pool.has_explicit_model();
        let effective_model = if external_cmd_only { None } else { pool.effective_model(&cfg) };
        let model_readonly_reason = if external_cmd_only {
            Some(format!("role pool '{role}' runs an external command without a configured model"))
        } else {
            config_writable_reason.clone()
        };
        let model_editable = model_readonly_reason.is_none();
        pools.insert(
            role.clone(),
            RolePoolSnapshot {
                role,
                lifecycle: pool.lifecycle,
                scope: pool.scope,
                binding: pool.binding,
                active_count: active_principals.len(),
                max_concurrent: pool.max_concurrent,
                active_principals,
                effective_model,
                command: pool.command_summary(),
                skills: pool.skills,
                tools: pool.tools,
                stack: pool.stack,
                plugins: pool.plugins,
                sandbox: pool.sandbox,
                workspace_mode: pool.workspace_mode,
                read_only: pool.read_only,
                paused,
                pause_reason: pause_reason.clone(),
                latest_run,
                trace_id,
                config_writable,
                config_writable_reason: config_writable_reason.clone(),
                model_editable,
                model_readonly_reason,
            },
        );
    }

    Ok(RolePoolsSnapshot {
        enabled: true,
        disabled_reason: None,
        pools,
        paused,
        pause_reason,
        paused_at_ms: ledger.circuit_opened_at_ms,
        paused_by_external_override: ledger.circuit_opened_by_external_pause,
        config_writable,
        config_writable_reason,
    })
}
