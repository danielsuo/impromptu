//! Role-agnostic agent pool & arbitrary-process lifecycle primitive (`[swarm.pools.<role>]`).
//!
//! Every pooled role — whether a task-claiming implementer, a task-reviewing auditor, a custom
//! `imp` role with bespoke `skills`/`stack`/`config`, or an arbitrary external `command` binary —
//! is configured and executed through the same [`RolePoolConfig`], [`RoleLifecycle`],
//! [`PoolBinding`], [`RoleSlotState`], [`RoleRunReceipt`], snapshot, and model-mutation APIs.

use crate::actors::{
    agent_list, classify_actor_lifecycle, is_task_dispatch_worker_id, Actor, ActorLifecycle,
};
use crate::agent_bundle::BundleResolveOptions;
use crate::agent_types::{
    resolve_agent_and_swarm_models, AgentCatalog, AgentEntryOrigin, AgentRuntime, ExecProtocol,
};
pub use crate::agent_types::{PoolBinding, PoolScope, RoleLifecycle, WorkspaceMode};
use crate::edges::TAG_PREFIX_WL_MODEL;
use crate::process::{ENV_STORE_ADMIN_TOKEN, ENV_STORE_AUTH_TOKEN};
use crate::spare_quota::{
    QuotaAdmissionClass, QuotaScalePhase, QuotaScaleQuery, QuotaScaleState,
};
use crate::spawn::{
    ChildSpec, InprocForkMode, InprocOptions, SpawnWorkspace, INPROC_SCHEME, PROC_SCHEME,
    STDIO_SCHEME,
};
use crate::task_dispatch::{
    bounded_slug_with_hash, external_pause_state_ids, DispatchLedger, TaskDispatchConfig,
    STATE_TASK_DISPATCH_STATE,
};
use crate::local_io::{
    is_bundle_default_config_path, load_config_json, resolve_symlink_target, save_config_json,
    state_dir, write_file_atomic,
};
use impromptu_core::pkg::runtime::{match_role_iter, parse_toml_str};
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    opt_trimmed_str, Caller, CommitOp, Node, NodePutReq, StoreRead, StoreReadResult,
    STORE_PRINCIPAL,
};
use impromptu_core::state::{format_state_node_id, truncate_preview_chars, StoreBackend, StoreBackendExt};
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
const TAG_PREFIX_POOL: &str = "pool:";
const TAG_PREFIX_FORK_OF: &str = "fork_of:";

pub const EVENT_ROLE_DISPATCHED: &str = "role_pool.dispatched";
pub const EVENT_ROLE_COMPLETED: &str = "role_pool.completed";
pub const EVENT_ROLE_FAILED: &str = "role_pool.failed";
pub const EVENT_ROLE_ESCALATED: &str = "role_pool.escalated";
pub const EVENT_ROLE_POOL_STOPPED: &str = "role_pool.stopped";
pub const EVENT_ROLE_POOL_RESUMED: &str = "role_pool.resumed";
/// Canonical Store-scoped policy node storing rollback-safe per-pool operator stop latches and
/// deleted-synthesized-default pool suppressions (ADR 0001 §5.4, tagged `kind:policy`, writable
/// by Store `Owner`/`Admin` or `store`, avoiding new TOML keys).
pub const STATE_ROLE_POOL_STOPPED_NODE_ID: &str = "policy:swarm.pool.stopped";
/// State key and tag of the node [`publish_role_pools`] keeps for the Agents page.
pub const STATE_ROLE_POOLS: &str = "swarm.role_pools";
pub const TAG_ROLE_POOLS: &str = "role_pools";
const ROLE_POOLS_ACTOR_STALE_SECS: u64 = 120;
const ROLE_POOL_CONTROL_CAS_RETRIES: usize = 4;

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

    /// Canonical terminal `role_pool.*` Store event kind for a finished slot invocation, or
    /// `None` while still [`Self::Running`].
    pub fn terminal_event_kind(self) -> Option<&'static str> {
        match self {
            Self::Running => None,
            Self::Completed
            | Self::HandedOff
            | Self::Approved
            | Self::ChangesRequested
            | Self::Retired => Some(EVENT_ROLE_COMPLETED),
            Self::Failed | Self::Interrupted => Some(EVENT_ROLE_FAILED),
        }
    }
}

/// Declarative per-role pool & process specification parsed from `[swarm.pools.<role>]`.
///
/// Inherits `model`, `skills`, `stack`, and `config` metadata from `[roles.<role>]`
/// (case-insensitive, matching `impromptu_core::pkg::runtime::resolve_role_and_swarm_models`).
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
    /// Canonical `AgentTypeId` when parsed from `[deploy.<name>]` (allows multiple deployments of
    /// one agent type, e.g. `worker-local` and `worker-remote`, to launch `--role worker`).
    #[serde(skip)]
    pub agent_type: Option<String>,
    /// Full `[deploy.<name>].target` URI when it includes a host/authority (e.g. `ssh://host-a`).
    #[serde(skip)]
    pub target_uri: Option<String>,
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
        if self.agent_type.is_some() {
            let _ = crate::agent_types::validate_deploy_name(role)?;
        } else {
            let _ = normalize_pool_role(role)?;
        }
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
        if self.binding == PoolBinding::GoalShepherd && self.scope != PoolScope::Goal {
            return Err(format!(
                "swarm.pools.{role}: binding '{}' requires scope = 'goal'",
                self.binding.as_str()
            ));
        }
        if self.binding == PoolBinding::GoalShepherd && self.lifecycle != RoleLifecycle::Scoped {
            return Err(format!(
                "swarm.pools.{role}: binding '{}' requires lifecycle = 'scoped'",
                self.binding.as_str()
            ));
        }
        if self.scope == PoolScope::Goal && self.binding != PoolBinding::GoalShepherd {
            return Err(format!(
                "swarm.pools.{role}: scope 'goal' requires binding = 'goal_shepherd' (got '{}')",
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

/// Canonical `model_by_tag` key used to escalate `TaskClaim` tasks retrying after a
/// `verdict=changes` review (reuses `model_by_tag` so older `deny_unknown_fields` rollback
/// binaries continue to parse persisted configs cleanly).
pub const TAG_MODEL_ROUTE_REWORK: &str = "rework";

/// Fallback high-tier `model_by_tag` key consulted on `TaskClaim` rework when no explicit
/// [`TAG_MODEL_ROUTE_REWORK`] route is configured.
const TAG_MODEL_ROUTE_LARGE: &str = "size:l";

/// Deterministic precedence tier for `model_by_tag` routing (lower variant wins; ties break
/// lexicographically by normalized lowercase tag).
///
/// Prevents routine tags such as `docs` or `size:s` from shadowing high-tier tags such as
/// `size:l`, `core`, `abi`, `security`, or `spec` purely by alphabetical order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModelTagTier {
    Rework,
    Critical,
    Large,
    Custom,
    Medium,
    Small,
    ExtraSmall,
    Routine,
}

impl ModelTagTier {
    /// Classifies a trimmed, ASCII-lowercased routing tag into its precedence tier.
    pub fn classify(norm_tag: &str) -> Self {
        match norm_tag {
            TAG_MODEL_ROUTE_REWORK => Self::Rework,
            "abi" | "core" | "security" | "spec" => Self::Critical,
            TAG_MODEL_ROUTE_LARGE | "size:xl" => Self::Large,
            "size:m" => Self::Medium,
            "size:s" => Self::Small,
            "size:xs" => Self::ExtraSmall,
            "docs" | "ui" => Self::Routine,
            _ => Self::Custom,
        }
    }
}

/// Fully resolved pool entry with defaults and `[roles.<role>]` / `[swarm.task_dispatch]`
/// inheritance applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRolePool {
    pub role: String,
    /// Canonical `AgentTypeId` when backed by `[deploy.<name>]` (`None` for legacy pools).
    pub agent_type: Option<String>,
    /// Explicit `[deploy.<name>].target` URI when it specifies a host/authority.
    pub target_uri: Option<String>,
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
    /// `pool.model_by_tag` (ranked by [`ModelTagTier`], then lexicographically) >
    /// `[roles.<role>].model` > `[swarm.pools.<role>].model` >
    /// `[swarm].model` > `[models].default`.
    pub fn resolve_model_for_node(&self, node: &Node, cfg: &TaskDispatchConfig) -> Option<String> {
        self.resolve_model_for_node_with_rework(node, cfg, false)
    }

    /// Like [`Self::resolve_model_for_node`], and when `is_rework` is `true` on a `TaskClaim`
    /// pool (e.g. retrying after a `verdict=changes` review), escalates via
    /// `model_by_tag["rework"]` (or `model_by_tag["size:l"]` when `rework` is unconfigured)
    /// while preserving explicit per-task model pins above it.
    pub fn resolve_model_for_node_with_rework(
        &self,
        node: &Node,
        cfg: &TaskDispatchConfig,
        is_rework: bool,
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
            let mut node_tags: HashSet<String> = node
                .tags
                .iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect();
            if is_rework && self.binding == PoolBinding::TaskClaim {
                let has_rework_route = self.model_by_tag.iter().any(|(k, v)| {
                    k.trim().eq_ignore_ascii_case(TAG_MODEL_ROUTE_REWORK)
                        && opt_trimmed_str(Some(v)).is_some()
                });
                if has_rework_route {
                    node_tags.insert(TAG_MODEL_ROUTE_REWORK.to_string());
                } else {
                    node_tags.insert(TAG_MODEL_ROUTE_LARGE.to_string());
                }
            }
            let matched = self
                .model_by_tag
                .iter()
                .filter_map(|(k, v)| {
                    let norm_k = k.trim().to_ascii_lowercase();
                    let norm_v = opt_trimmed_str(Some(v))?;
                    node_tags.contains(&norm_k).then(|| {
                        (ModelTagTier::classify(&norm_k), norm_k, norm_v.to_string())
                    })
                })
                .min_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
                .map(|(_, _, model)| model);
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
/// (matching `packages/skills` role discovery).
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

/// Loads inheritable `skills`, `stack`, and `config` template fields from `[agents.<id>]` or
/// legacy `[roles.<role>]` (case-insensitive via `match_role_iter`).
pub(crate) fn parse_role_template_from_root(
    root: &Value,
    cp: &Path,
    raw_role: &str,
) -> Result<RoleTemplateDefaults, String> {
    if root.get("agents").is_some_and(|v| !v.is_null()) {
        let catalog = AgentCatalog::from_config_root(root, cp)?;
        let Some(entry) = catalog.lookup_role(Some(raw_role)) else {
            return Ok(RoleTemplateDefaults::default());
        };
        if entry.origin == AgentEntryOrigin::LegacyPool {
            return Ok(RoleTemplateDefaults::default());
        }
        if entry.origin != AgentEntryOrigin::LegacyRole {
            if entry.config.runtime.as_imp().is_none() {
                return Ok(RoleTemplateDefaults::default());
            }
            let resolved = catalog.resolve_agent(&entry.id, &BundleResolveOptions::default())?;
            let skills = parse_role_skills(
                resolved.config.get("skills"),
                &format!("agents.{}.config.skills", entry.id),
                cp,
            )?;
            let stack =
                resolved.runtime.as_imp().map(|i| i.legacy_stack.clone()).unwrap_or_default();
            return Ok(RoleTemplateDefaults { skills, stack, config: None });
        }
    }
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

fn non_empty_target_uri(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    let (_, rest) = trimmed.split_once("://")?;
    (!rest.trim().is_empty()).then(|| trimmed.to_string())
}

/// Parses `[deploy.<name>]` and legacy `[swarm.pools.<role>]` (via [`AgentCatalog`]) from a loaded
/// root config `Value`, inheriting template fields from `[agents.<id>]` or `[roles.<role>]`.
/// Fails closed on malformed tables, duplicate/conflicting IDs, or unknown fields.
///
/// Externally managed `runtime = "endpoint"` deployments carry zero local process supervision and
/// are omitted from the returned spawn-pool map.
pub fn parse_role_pools_from_root(
    root: &Value,
    cp: &Path,
) -> Result<BTreeMap<String, RolePoolConfig>, String> {
    let has_pools = root.get("swarm").and_then(|s| s.get("pools")).is_some();
    let has_deploy = root.get("deploy").is_some_and(|v| !v.is_null());
    let has_agents = root.get("agents").is_some_and(|v| !v.is_null());
    if !has_pools && !has_deploy && !has_agents {
        return Ok(BTreeMap::new());
    }
    let catalog = AgentCatalog::from_config_root(root, cp)?;
    if catalog.deployments.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut out: BTreeMap<String, RolePoolConfig> = BTreeMap::new();
    for (name, dep) in &catalog.deployments {
        if let Some(ref lp) = dep.legacy_pool {
            let (ws_mode, ws_spec) = dep.resolved_workspace()?;
            let mut parsed = RolePoolConfig {
                lifecycle: dep.lifecycle,
                scope: dep.scope,
                binding: dep.binding,
                on_status: dep.on_status.clone(),
                max_concurrent: dep.max_concurrent,
                max_forks: dep.max_forks,
                supports_fork: dep.supports_fork,
                max_consecutive_failures: dep.max_consecutive_failures,
                id_prefix: dep.id_prefix.clone(),
                target_scheme: dep.target_scheme()?,
                model: lp.model.clone(),
                model_by_tag: dep.model_by_tag.clone(),
                system_prompt: lp.system_prompt.clone(),
                skills: lp.skills.clone(),
                tools: lp.tools.clone(),
                stack: lp.stack.clone(),
                plugins: lp.plugins.clone(),
                config: lp.config_path.clone(),
                env: lp.env.clone(),
                sandbox: dep.sandbox.clone(),
                read_only: dep.read_only,
                workspace_mode: ws_mode,
                workspace: ws_spec,
                command: lp.command.clone(),
                args: lp.args.clone(),
                ..RolePoolConfig::default()
            };
            let (role_m, _) = resolve_agent_and_swarm_models(root, cp, Some(&lp.raw_role_key))?;
            parsed.role_model = role_m;
            let tmpl = parse_role_template_from_root(root, cp, &lp.raw_role_key)?;
            parsed.role_skills = tmpl.skills;
            parsed.role_stack = tmpl.stack;
            parsed.role_config = tmpl.config;
            parsed.validate(name)?;
            out.insert(name.clone(), parsed);
            continue;
        }

        if catalog.is_peer_deployment(name) {
            continue;
        }
        let resolved = catalog.resolve_deployment(name, &BundleResolveOptions::default())?;
        let (ws_mode, ws_spec) = dep.resolved_workspace()?;
        let target_scheme = dep.target_scheme()?;
        let target_uri = non_empty_target_uri(dep.target.as_deref());
        let mut parsed = RolePoolConfig {
            lifecycle: dep.lifecycle,
            scope: dep.scope,
            binding: dep.binding,
            on_status: dep.on_status.clone(),
            max_concurrent: dep.max_concurrent,
            max_forks: dep.max_forks,
            supports_fork: dep.supports_fork,
            max_consecutive_failures: dep.max_consecutive_failures,
            id_prefix: dep.id_prefix.clone(),
            target_scheme,
            model_by_tag: dep.model_by_tag.clone(),
            sandbox: dep.sandbox.clone(),
            read_only: dep.read_only,
            workspace_mode: ws_mode,
            workspace: ws_spec,
            agent_type: Some(dep.agent_type.as_str().to_string()),
            target_uri,
            ..RolePoolConfig::default()
        };
        match &resolved.agent.runtime {
            AgentRuntime::Endpoint(_) => continue,
            AgentRuntime::Exec(ex) => {
                parsed.command = ex.command.clone();
                parsed.args = ex.args.clone();
                parsed.env = ex.env.clone();
                parsed.supports_fork |= ex.supports_fork;
                if parsed.target_scheme.is_none() && ex.protocol == ExecProtocol::StdioV1 {
                    parsed.target_scheme = Some(STDIO_SCHEME.to_string());
                }
            }
            AgentRuntime::Imp(imp) => {
                let dep_model = dep
                    .config
                    .get("model")
                    .and_then(Value::as_str)
                    .and_then(|s| opt_trimmed_str(Some(s)))
                    .map(str::to_string);
                let eff_model = resolved
                    .agent
                    .config
                    .get("model")
                    .and_then(Value::as_str)
                    .and_then(|s| opt_trimmed_str(Some(s)))
                    .map(str::to_string);
                parsed.model = dep_model;
                parsed.role_model = eff_model;
                if dep.config.contains_key("system_prompt")
                    || dep.config.contains_key("system_prompt_path")
                {
                    parsed.system_prompt = resolved.agent.system_prompt.clone();
                }
                if dep.config.contains_key("skills") {
                    parsed.skills = parse_role_skills(
                        dep.config.get("skills"),
                        &format!("deploy.{name}.config.skills"),
                        cp,
                    )?;
                }
                parsed.role_skills = parse_role_skills(
                    resolved.agent.config.get("skills"),
                    &format!("agents.{}.config.skills", dep.agent_type),
                    cp,
                )?;
                parsed.role_stack = imp.legacy_stack.clone();
                if let Some(tools_val) = dep.config.get("tools").filter(|v| v.is_array()) {
                    parsed.tools = parse_string_array(
                        Some(tools_val),
                        &format!("deploy.{name}.config.tools"),
                        cp,
                    )?;
                }
            }
        }
        parsed.validate(name)?;
        out.insert(name.clone(), parsed);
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
    let default_role =
        opt_trimmed_str(Some(&cfg.default_worker_role)).unwrap_or("worker").to_ascii_lowercase();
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
        let stack =
            if !raw.stack.is_empty() { clean_vec(&raw.stack) } else { clean_vec(&raw.role_stack) };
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
                agent_type: raw.agent_type.clone(),
                target_uri: raw.target_uri.clone(),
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
                agent_type: None,
                target_uri: None,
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
    if pool.binding == PoolBinding::GoalShepherd {
        return crate::task_shepherd::task_pm_principal(scope_id);
    }
    if pool.legacy_id_format
        && total_seats <= 1
        && seat == 1
        && pool.lifecycle == RoleLifecycle::Scoped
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
    /// `true` when a `TaskClaim` worker exited cleanly while its task had an open pending
    /// `tool_access_request`, holding failure accounting and re-dispatch until resolution so a
    /// scoped worker resumes under the same principal-bound grant.
    #[serde(default, skip_serializing_if = "is_false")]
    pub awaiting_tool_access: bool,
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

/// Persistent bookkeeping for non-task (`PoolScope::Thread` / `PoolScope::Goal`) role-pool scopes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeDispatchRecord {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_slots: BTreeMap<String, RoleSlotState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<RoleRunReceipt>,
    /// Set once a terminal `goal.pm_receipt` has been emitted for this goal closure (cleared if
    /// the goal reopens and a shepherd is re-dispatched).
    #[serde(default, skip_serializing_if = "is_false")]
    pub receipt_emitted: bool,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReceiptFinalizeState {
    NoTrace,
    TransitionedFromRunning,
    AlreadyTerminal,
    MissingReceipt,
}

fn finalize_receipt_state(
    runs: &mut [RoleRunReceipt],
    latest_runs: &mut BTreeMap<String, RoleRunReceipt>,
    slot: &RoleSlotState,
    outcome: RunOutcome,
    summary: Option<String>,
    now_ms: i64,
) -> ReceiptFinalizeState {
    let Some(ref tid) = slot.trace_id else {
        return ReceiptFinalizeState::NoTrace;
    };
    if let Some(r) = runs.iter_mut().rev().find(|r| &r.trace_id == tid) {
        let was_running = r.outcome == RunOutcome::Running;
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
        if was_running {
            ReceiptFinalizeState::TransitionedFromRunning
        } else {
            ReceiptFinalizeState::AlreadyTerminal
        }
    } else {
        ReceiptFinalizeState::MissingReceipt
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
    let _ = finalize_receipt_state(runs, latest_runs, slot, outcome, summary, now_ms);
}

/// Symmetric terminal `role_pool.completed` / `role_pool.failed` Store event for a scoped or
/// oneshot [`RoleSlotState`] exit (paired 1:1 with [`EVENT_ROLE_DISPATCHED`] by `trace_id`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleSlotTerminalEvent {
    pub kind: &'static str,
    pub target: String,
    pub payload: Value,
}

impl RoleSlotTerminalEvent {
    pub fn emit(&self, store: &dyn StoreBackend, caller: &Caller) -> Result<u64, String> {
        store
            .emit_event(caller, self.kind, &self.target, Some(self.payload.clone()))
            .map(|ev| ev.seq)
    }

    pub fn into_commit_op(self, actor: &str) -> CommitOp {
        CommitOp::EmitEvent {
            kind: self.kind.to_string(),
            target: self.target,
            payload: self.payload,
            actor: actor.to_string(),
        }
    }
}

/// Emits [`EVENT_ROLE_DISPATCHED`] for a newly started scoped or oneshot pool slot invocation.
pub fn emit_role_slot_dispatched(
    store: &dyn StoreBackend,
    caller: &Caller,
    slot: &RoleSlotState,
    scope_kind: PoolScope,
    scope_id: &str,
    resumed: bool,
    model: Option<&str>,
) -> Result<Option<u64>, String> {
    if !matches!(slot.lifecycle, RoleLifecycle::Scoped | RoleLifecycle::Oneshot) {
        return Ok(None);
    }
    let seq = store.emit_event(
        caller,
        EVENT_ROLE_DISPATCHED,
        &format!("node:{scope_id}"),
        Some(json!({
            "role": slot.role,
            "binding": slot.binding.as_str(),
            "lifecycle": slot.lifecycle.as_str(),
            "scope_kind": scope_kind.as_str(),
            "scope_id": scope_id,
            "seat": slot.seat,
            "principal": slot.principal,
            "round": slot.round,
            "attempt": slot.attempt,
            "resumed": resumed,
            "trace_id": slot.trace_id,
            "session_id": slot.session_id,
            "model": model,
        })),
    )?;
    Ok(Some(seq.seq))
}

fn build_slot_terminal_event(
    slot: &RoleSlotState,
    scope_kind: PoolScope,
    scope_id: &str,
    outcome: RunOutcome,
    reason: Option<&str>,
) -> Option<RoleSlotTerminalEvent> {
    if !matches!(slot.lifecycle, RoleLifecycle::Scoped | RoleLifecycle::Oneshot) {
        return None;
    }
    let kind = outcome.terminal_event_kind()?;
    let mut payload = json!({
        "role": slot.role,
        "binding": slot.binding.as_str(),
        "lifecycle": slot.lifecycle.as_str(),
        "scope_kind": scope_kind.as_str(),
        "scope_id": scope_id,
        "seat": slot.seat,
        "principal": slot.principal,
        "round": slot.round,
        "attempt": slot.attempt,
        "outcome": outcome.as_str(),
        "trace_id": slot.trace_id,
        "session_id": slot.session_id,
    });
    if let Some(r) = reason.and_then(|s| opt_trimmed_str(Some(s))) {
        payload["reason"] = json!(r);
    }
    Some(RoleSlotTerminalEvent {
        kind,
        target: format!("node:{scope_id}"),
        payload,
    })
}

/// Inputs for finalizing a scoped or oneshot role-pool slot invocation.
pub struct RoleSlotExit<'a> {
    pub slot: &'a RoleSlotState,
    pub scope_kind: PoolScope,
    pub scope_id: &'a str,
    pub outcome: RunOutcome,
    pub summary: Option<String>,
    pub now_ms: i64,
}

/// Finalizes `exit.slot`'s [`RoleRunReceipt`] and builds the matching terminal
/// [`EVENT_ROLE_COMPLETED`] / [`EVENT_ROLE_FAILED`] event at most once per `trace_id`.
pub fn finalize_role_slot_run(
    runs: &mut [RoleRunReceipt],
    latest_runs: &mut BTreeMap<String, RoleRunReceipt>,
    exit: RoleSlotExit<'_>,
) -> Option<RoleSlotTerminalEvent> {
    let reason = exit.summary.clone();
    let state = finalize_receipt_state(
        runs,
        latest_runs,
        exit.slot,
        exit.outcome,
        exit.summary,
        exit.now_ms,
    );
    match state {
        ReceiptFinalizeState::NoTrace | ReceiptFinalizeState::AlreadyTerminal => None,
        ReceiptFinalizeState::TransitionedFromRunning | ReceiptFinalizeState::MissingReceipt => {
            let eff_reason = reason.as_deref().or(exit.slot.last_error.as_deref());
            build_slot_terminal_event(
                exit.slot,
                exit.scope_kind,
                exit.scope_id,
                exit.outcome,
                eff_reason,
            )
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
        "approved"
            | "done"
            | "shipped"
            | "cancelled"
            | "canceled"
            | "closed"
            | "archived"
            | "blocked"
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
    #[cfg(target_os = "linux")]
    {
        if !crate::local_io::is_pid_alive(raw) {
            return false;
        }
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some((_, after_comm)) = stat.rsplit_once(')') {
                if let Some(state_ch) = after_comm.trim_start().chars().next() {
                    if matches!(state_ch, 'Z' | 'X' | 'x') {
                        return false;
                    }
                }
            }
        }
        true
    }
    #[cfg(not(target_os = "linux"))]
    {
        crate::local_io::is_pid_alive(raw)
    }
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
pub fn terminate_pool_child_pid(
    pid: u32,
    expected_trace_id: &str,
    grace: std::time::Duration,
) -> bool {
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
        let sig_target = if is_pg_leader { nix::unistd::Pid::from_raw(-raw) } else { target_pid };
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

/// Discovers the best non-empty `packages/tape` `.jsonl` trajectory file written by `principal` for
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
        dirs.push(state_dir().join("trajectories"));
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
/// non-empty `.jsonl` tape file on disk so `packages/tape` never fails initialization on a missing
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

pub(crate) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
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
            let tgt =
                pool.target_uri.clone().unwrap_or_else(|| format!("{scheme}://{}", req.principal));
            (tgt, Some(full_cmd), Vec::new())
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
        let tgt =
            pool.target_uri.clone().unwrap_or_else(|| format!("{scheme}://{}", req.principal));
        (tgt, None, ea)
    };

    let tier = pool.sandbox_tier();
    let eff_agent_type = pool.agent_type.as_deref().unwrap_or(&pool.role);
    let mut env = BTreeMap::new();
    for (k, v) in &pool.env {
        if k != ENV_STORE_ADMIN_TOKEN && k != ENV_STORE_AUTH_TOKEN {
            env.insert(k.clone(), v.clone());
        }
    }
    env.insert("IMP_TIER".into(), tier.to_string());
    env.insert("IMP_POOL_ROLE".into(), pool.role.clone());
    env.insert("IMP_AGENT_TYPE".into(), eff_agent_type.to_string());
    env.insert("IMP_POOL_LIFECYCLE".into(), pool.lifecycle.as_str().to_string());
    env.insert("IMP_SCOPE_KIND".into(), req.scope_kind.as_str().to_string());
    env.insert("IMP_SCOPE_ID".into(), req.scope_id.to_string());
    if req.scope_kind == PoolScope::Task {
        env.insert("IMP_TASK_ID".into(), req.scope_id.to_string());
    } else if req.scope_kind == PoolScope::Goal {
        env.insert("IMP_GOAL_ID".into(), req.scope_id.to_string());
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
    if pool.binding == PoolBinding::GoalShepherd {
        tags.push(crate::task_shepherd::TAG_ROLE_PM.to_string());
    }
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
        "pool_trace_id": req.trace_id,
        "session_id": req.session_id,
        "resumed": req.resume_target.is_some(),
        "ephemeral": true,
        "ephemeral_for": req.scope_id,
        "lifecycle": "ephemeral",
    });
    if req.scope_kind == PoolScope::Task {
        meta["task_id"] = json!(req.scope_id);
    } else if req.scope_kind == PoolScope::Goal {
        meta["goal_id"] = json!(req.scope_id);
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

    let inproc = scheme
        .eq_ignore_ascii_case(INPROC_SCHEME)
        .then_some(InprocOptions { fork_mode: InprocForkMode::Cold, ..Default::default() });
    let skills =
        (!is_custom && !pool.explicit_skills.is_empty()).then(|| pool.explicit_skills.clone());
    let tools = (!is_custom && !pool.tools.is_empty()).then(|| pool.tools.clone());

    Ok(ChildSpec {
        target,
        principal: req.principal.to_string(),
        inproc,
        role: Some(eff_agent_type.to_string()),
        model: req.model.map(str::to_string),
        effort: None,
        token_job: None,
        allowed_peers: None,
        system_prompt: if is_custom { None } else { pool.system_prompt.clone() },
        skills,
        tools,
        prompt: Some(req.prompt),
        cmd,
        cwd: req.cwd,
        workspace: req.workspace,
        env,
        extra_args,
        keep_alive: Some(pool.binding == PoolBinding::GoalShepherd),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_max_concurrent: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p0_max_concurrent: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_scale_phase: Option<QuotaScalePhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_scale_reason: Option<String>,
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
    /// True when this pool was explicitly stopped by an operator ([`STATE_ROLE_POOL_STOPPED_NODE_ID`]).
    #[serde(default, skip_serializing_if = "is_false")]
    pub stopped: bool,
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
    /// True when the global canary/promote circuit breaker is open without an active external
    /// operator pause (non-P0 `task_claim` dispatch and non-P0 canary/promote are held while P0
    /// repair dispatch, reviews, and approved submits remain active).
    #[serde(default, skip_serializing_if = "is_false")]
    pub canary_circuit_open: bool,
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

/// Persisted operator stop latch for a single ephemeral role pool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RolePoolStopEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub stopped_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_by: Option<String>,
}

/// Store-backed per-pool lifecycle state stored at [`STATE_ROLE_POOL_STOPPED_NODE_ID`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RolePoolControlState {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub stopped: BTreeMap<String, RolePoolStopEntry>,
    /// Roles whose sole/synthesized `task_claim` pool was deleted while sibling ephemeral pools
    /// remained enabled; hides only `legacy_id_format` synthesized pools so re-adding an explicit
    /// `[deploy.<role>]` or `[swarm.pools.<role>]` immediately restores the pool.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub deleted_legacy: BTreeSet<String>,
}

impl RolePoolControlState {
    pub fn is_suppressed(&self, pool: &ResolvedRolePool) -> bool {
        pool.legacy_id_format && self.deleted_legacy.contains(&pool.role)
    }

    pub fn blocks_pool(&self, pool: &ResolvedRolePool) -> bool {
        self.is_suppressed(pool) || self.stopped.contains_key(&pool.role)
    }
}

/// Request payload for [`set_role_pool_stopped`].
#[derive(Clone, Copy, Debug)]
pub struct RolePoolStopReq<'a> {
    pub config_path: Option<&'a Path>,
    pub role: &'a str,
    pub stopped: bool,
    pub reason: Option<&'a str>,
    pub now_ms: i64,
}

/// Outcome of an idempotent [`set_role_pool_stopped`] transition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolePoolStopUpdate {
    pub role: String,
    pub stopped: bool,
    pub already_in_state: bool,
    pub reason: Option<String>,
}

/// Outcome of deleting an ephemeral role pool definition via [`delete_role_pool`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolePoolDeleteUpdate {
    pub role: String,
    pub removed_deploy: bool,
    pub removed_pool: bool,
    pub disabled_dispatch: bool,
    pub suppressed_legacy_default: bool,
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
        return Some(format!("config target {} is a protected bundle default", resolved.display()));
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
    let mut doc: toml_edit::DocumentMut =
        raw.parse().map_err(|e| RolePoolConfigError::Invalid(format!("invalid TOML: {e}")))?;

    // 1. Patch `[agents.<type>.config].model` (and any `[deploy.<name>.config].model`) when the
    //    config uses `[agents]` / `[deploy]`, avoiding conflicting `[roles.<role>]` insertion.
    //    Otherwise patch any case-insensitively matching legacy `[roles.<Role>].model`.
    let deploy_agent_type = doc
        .get("deploy")
        .and_then(toml_edit::Item::as_table_like)
        .and_then(|d| d.get(role))
        .and_then(toml_edit::Item::as_table_like)
        .and_then(|entry| entry.get("type"))
        .and_then(toml_edit::Item::as_str)
        .map(str::to_string);
    let target_agent = deploy_agent_type.as_deref().unwrap_or(role);
    let has_agent_entry = doc
        .get("agents")
        .and_then(toml_edit::Item::as_table_like)
        .is_some_and(|a| a.contains_key(target_agent));
    let has_legacy_role = doc
        .get("roles")
        .and_then(toml_edit::Item::as_table_like)
        .is_some_and(|r| r.iter().any(|(k, _)| k.eq_ignore_ascii_case(target_agent)));
    let use_agents = has_agent_entry
        || (!has_legacy_role
            && (deploy_agent_type.is_some() || doc.get("agents").is_some_and(|i| !i.is_none())));

    let mut updated_role_model = false;
    if use_agents {
        if doc.get("agents").is_some_and(|item| !item.is_none() && item.as_table_like().is_none()) {
            return Err(RolePoolConfigError::Invalid("[agents] must be a table".into()));
        }
        if doc.get("agents").is_none_or(toml_edit::Item::is_none) {
            let mut tbl = toml_edit::Table::new();
            tbl.set_implicit(true);
            doc.insert("agents", toml_edit::Item::Table(tbl));
        }
        if let Some(agents_tbl) = doc.get_mut("agents").and_then(toml_edit::Item::as_table_like_mut)
        {
            if agents_tbl.get(target_agent).is_none_or(toml_edit::Item::is_none) {
                let mut at = toml_edit::Table::new();
                at.set_implicit(true);
                agents_tbl.insert(target_agent, toml_edit::Item::Table(at));
            }
            let at = agents_tbl
                .get_mut(target_agent)
                .and_then(toml_edit::Item::as_table_like_mut)
                .ok_or_else(|| {
                    RolePoolConfigError::Invalid(format!("[agents.{target_agent}] must be a table"))
                })?;
            if at.get("config").is_none_or(toml_edit::Item::is_none) {
                at.insert("config", toml_edit::Item::Table(toml_edit::Table::new()));
            }
            let ct = at.get_mut("config").and_then(toml_edit::Item::as_table_like_mut).ok_or_else(
                || {
                    RolePoolConfigError::Invalid(format!(
                        "[agents.{target_agent}.config] must be a table"
                    ))
                },
            )?;
            set_toml_string_in_table(ct, "model", clean_model);
            updated_role_model = true;
        }
    } else {
        if doc.get("roles").is_some_and(|item| !item.is_none() && item.as_table_like().is_none()) {
            return Err(RolePoolConfigError::Invalid("[roles] must be a table".into()));
        }
        if doc.get("roles").is_none_or(toml_edit::Item::is_none) {
            let mut tbl = toml_edit::Table::new();
            tbl.set_implicit(true);
            doc.insert("roles", toml_edit::Item::Table(tbl));
        }
        if let Some(roles_tbl) = doc.get_mut("roles").and_then(toml_edit::Item::as_table_like_mut) {
            let matching: Vec<String> = roles_tbl
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(target_agent))
                .map(|(k, _)| k.to_string())
                .collect();
            if matching.is_empty() {
                let mut rt = toml_edit::Table::new();
                rt.insert("model", toml_edit::value(clean_model));
                roles_tbl.insert(target_agent, toml_edit::Item::Table(rt));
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
    }

    // 2. Patch any already-present `[deploy.<name>.config].model` or `[swarm.pools.<Role>].model`
    //    override in lockstep.
    let mut updated_pool_model = false;
    let mut has_explicit_pool = false;
    if let Some(dep_tbl) = doc
        .get_mut("deploy")
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|d| d.get_mut(role))
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        has_explicit_pool = true;
        if let Some(ct) = dep_tbl.get_mut("config").and_then(toml_edit::Item::as_table_like_mut) {
            if ct.get("model").is_some_and(|item| !item.is_none()) {
                set_toml_string_in_table(ct, "model", clean_model);
                updated_pool_model = true;
            }
        }
    }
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
        has_explicit_pool |= !matching.is_empty();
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

    let deploy_agent_type = root
        .get("deploy")
        .and_then(Value::as_object)
        .and_then(|d| d.get(role))
        .and_then(|e| e.get("type"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let target_agent = deploy_agent_type.as_deref().unwrap_or(role);
    let has_agent_entry =
        root.get("agents").and_then(Value::as_object).is_some_and(|a| a.contains_key(target_agent));
    let has_legacy_role = root
        .get("roles")
        .and_then(Value::as_object)
        .is_some_and(|r| r.keys().any(|k| k.eq_ignore_ascii_case(target_agent)));
    let use_agents = has_agent_entry
        || (!has_legacy_role
            && (deploy_agent_type.is_some() || root.get("agents").is_some_and(|v| !v.is_null())));

    let mut updated_role_model = false;
    if use_agents {
        if root.get("agents").is_some_and(|v| !v.is_null() && !v.is_object()) {
            return Err(RolePoolConfigError::Invalid("agents must be an object".into()));
        }
        let agents_entry = root.entry("agents").or_insert_with(|| json!({}));
        if agents_entry.is_null() {
            *agents_entry = json!({});
        }
        let agents_tbl = agents_entry
            .as_object_mut()
            .ok_or_else(|| RolePoolConfigError::Invalid("agents must be an object".into()))?;
        let at_entry = agents_tbl.entry(target_agent.to_string()).or_insert_with(|| json!({}));
        let at = at_entry.as_object_mut().ok_or_else(|| {
            RolePoolConfigError::Invalid(format!("agents.{target_agent} must be an object"))
        })?;
        let ct_entry = at.entry("config").or_insert_with(|| json!({}));
        let ct = ct_entry.as_object_mut().ok_or_else(|| {
            RolePoolConfigError::Invalid(format!("agents.{target_agent}.config must be an object"))
        })?;
        ct.insert("model".into(), Value::String(clean_model.to_string()));
        updated_role_model = true;
    } else {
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
        let mut matched_role = false;
        for (name, val) in roles_tbl.iter_mut() {
            if !name.eq_ignore_ascii_case(target_agent) {
                continue;
            }
            matched_role = true;
            let rt = val.as_object_mut().ok_or_else(|| {
                RolePoolConfigError::Invalid(format!("roles.{name} must be an object"))
            })?;
            rt.insert("model".into(), Value::String(clean_model.to_string()));
            updated_role_model = true;
        }
        if !matched_role {
            roles_tbl.insert(target_agent.to_string(), json!({ "model": clean_model }));
            updated_role_model = true;
        }
    }

    let mut updated_pool_model = false;
    let mut has_explicit_pool = false;
    if let Some(dep_tbl) = root
        .get_mut("deploy")
        .and_then(Value::as_object_mut)
        .and_then(|d| d.get_mut(role))
        .and_then(Value::as_object_mut)
    {
        has_explicit_pool = true;
        if let Some(ct) = dep_tbl.get_mut("config").and_then(Value::as_object_mut) {
            if ct.get("model").is_some_and(|v| !v.is_null()) {
                ct.insert("model".into(), Value::String(clean_model.to_string()));
                updated_pool_model = true;
            }
        }
    }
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
                td_tbl
                    .insert("default_worker_model".into(), Value::String(clean_model.to_string()));
                updated_legacy_default = true;
            }
        }
    }

    let _ = TaskDispatchConfig::from_config_root(&next, resolved)
        .map_err(RolePoolConfigError::Invalid)?;
    Ok((next, updated_role_model, updated_pool_model, updated_legacy_default))
}

fn resolve_writable_role_pool_config(
    config_path: &Path,
    protected_paths: &[PathBuf],
) -> Result<PathBuf, RolePoolConfigError> {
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
    Ok(resolved)
}

fn read_role_pool_config_text(
    config_path: &Path,
    resolved: &Path,
) -> Result<String, RolePoolConfigError> {
    std::fs::read_to_string(resolved).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => RolePoolConfigError::NotFound(format!(
            "config file {} does not exist",
            config_path.display()
        )),
        std::io::ErrorKind::PermissionDenied => RolePoolConfigError::ReadOnly(format!(
            "config file {} is not readable: {e}",
            config_path.display()
        )),
        _ => RolePoolConfigError::Io(format!("failed to read {}: {e}", config_path.display())),
    })
}

/// Atomically updates `[roles.<role>].model` (case-insensitive match mirroring
/// `impromptu_core::pkg::runtime::resolve_role_and_swarm_models`) and any configured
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
    let resolved = resolve_writable_role_pool_config(config_path, protected_paths)?;
    let parent = config_parent_dir(&resolved);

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
        save_config_json(&resolved, &next, &existing)
            .map_err(|e| map_atomic_write_err(parent, e))?;
        return Ok(RolePoolModelUpdate {
            role: norm_role,
            model: clean_model.to_string(),
            updated_role_model,
            updated_pool_model,
            updated_legacy_default,
        });
    }

    let raw = read_role_pool_config_text(config_path, &resolved)?;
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

fn parse_role_pool_control_node(node: Option<&Node>) -> Result<RolePoolControlState, String> {
    let Some(n) = node.filter(|n| !n.deleted && !n.body.is_null()) else {
        return Ok(RolePoolControlState::default());
    };
    serde_json::from_value(n.body.clone())
        .map_err(|e| format!("corrupt {STATE_ROLE_POOL_STOPPED_NODE_ID}: {e}"))
}

/// Reads persisted per-pool stop latches and deleted-synthesized-default suppressions from `store`.
pub fn load_role_pool_control_state(store: &dyn StoreBackend) -> Result<RolePoolControlState, String> {
    let node = store.node_get(STATE_ROLE_POOL_STOPPED_NODE_ID)?;
    parse_role_pool_control_node(node.as_ref())
}

/// Extracts [`RolePoolControlState`] from an already-snapshotted slice of Store nodes.
pub fn role_pool_control_from_nodes(nodes: &[Node]) -> RolePoolControlState {
    let node = nodes.iter().find(|n| !n.deleted && n.id == STATE_ROLE_POOL_STOPPED_NODE_ID);
    match parse_role_pool_control_node(node) {
        Ok(state) => state,
        Err(err) => {
            eprintln!("[role_pool] warning: {err}");
            RolePoolControlState::default()
        }
    }
}

fn mutate_role_pool_control_state<R>(
    store: &dyn StoreBackend,
    caller: &Caller,
    mut apply: impl FnMut(&mut RolePoolControlState) -> (bool, R),
) -> Result<R, String> {
    let mut last_err = String::new();
    for _ in 0..ROLE_POOL_CONTROL_CAS_RETRIES {
        let existing = store.node_get(STATE_ROLE_POOL_STOPPED_NODE_ID)?;
        let expected_version = existing.as_ref().map(|n| n.version);
        let mut state = parse_role_pool_control_node(existing.as_ref())?;
        let (changed, out) = apply(&mut state);
        if !changed {
            return Ok(out);
        }
        let body = serde_json::to_value(&state)
            .map_err(|e| format!("serialize {STATE_ROLE_POOL_STOPPED_NODE_ID}: {e}"))?;
        match store.node_put(
            caller,
            NodePutReq {
                id: Some(STATE_ROLE_POOL_STOPPED_NODE_ID.to_string()),
                tags: vec![crate::task_dispatch::TAG_KIND_POLICY.to_string()],
                body,
                expected_version,
            },
        ) {
            Ok(_) => return Ok(out),
            Err(err) if err.to_ascii_lowercase().contains("version") => last_err = err,
            Err(err) => return Err(err),
        }
    }
    Err(last_err)
}

fn require_ephemeral_pool(
    cfg: &TaskDispatchConfig,
    norm_role: &str,
    ctrl: Option<&RolePoolControlState>,
) -> Result<ResolvedRolePool, RolePoolConfigError> {
    if !cfg.enabled {
        return Err(RolePoolConfigError::Disabled);
    }
    let mut pools = resolve_role_pools(cfg);
    let Some(pool) = pools.remove(norm_role) else {
        return Err(RolePoolConfigError::UnknownRole(norm_role.to_string()));
    };
    if !pool.lifecycle.is_ephemeral() {
        return Err(RolePoolConfigError::Standing(norm_role.to_string()));
    }
    if ctrl.is_some_and(|c| c.is_suppressed(&pool)) {
        return Err(RolePoolConfigError::UnknownRole(norm_role.to_string()));
    }
    Ok(pool)
}

/// Returns `true` when `role` was deleted and only remains as a suppressed synthesized legacy pool.
pub fn is_role_pool_suppressed(
    store: &dyn StoreBackend,
    config_path: &Path,
    role: &str,
) -> Result<bool, RolePoolConfigError> {
    let norm_role = normalize_pool_role(role).map_err(RolePoolConfigError::Invalid)?;
    let ctrl = load_role_pool_control_state(store).map_err(RolePoolConfigError::Io)?;
    if !ctrl.deleted_legacy.contains(&norm_role) {
        return Ok(false);
    }
    let cfg = TaskDispatchConfig::from_config_path(Some(config_path))
        .map_err(RolePoolConfigError::Invalid)?;
    Ok(cfg.enabled && resolve_role_pools(&cfg).get(&norm_role).is_some_and(|p| ctrl.is_suppressed(p)))
}

/// Idempotently sets or clears the operator stop latch for one configured ephemeral role pool in
/// [`STATE_ROLE_POOL_STOPPED_NODE_ID`] (works on read-only configs; zero TOML schema changes).
pub fn set_role_pool_stopped(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: RolePoolStopReq<'_>,
) -> Result<RolePoolStopUpdate, RolePoolConfigError> {
    let norm_role = normalize_pool_role(req.role).map_err(RolePoolConfigError::Invalid)?;
    let clean_reason = opt_trimmed_str(req.reason).map(str::to_string);
    let _guard = lock_or_recover(&ROLE_POOL_CONFIG_LOCK);
    let cfg = TaskDispatchConfig::from_config_path(req.config_path)
        .map_err(RolePoolConfigError::Invalid)?;
    let ctrl = load_role_pool_control_state(store).map_err(RolePoolConfigError::Io)?;
    let _ = require_ephemeral_pool(&cfg, &norm_role, Some(&ctrl))?;
    let (already_in_state, reason) = mutate_role_pool_control_state(store, caller, |st| {
        if req.stopped {
            if let Some(prev) = st.stopped.get(&norm_role) {
                return (false, (true, prev.reason.clone()));
            }
            st.stopped.insert(
                norm_role.clone(),
                RolePoolStopEntry {
                    reason: clean_reason.clone(),
                    stopped_at_ms: req.now_ms,
                    stopped_by: Some(caller.principal.clone()),
                },
            );
            (true, (false, clean_reason.clone()))
        } else {
            let removed = st.stopped.remove(&norm_role).is_some();
            (removed, (!removed, None))
        }
    })
    .map_err(RolePoolConfigError::Io)?;
    if !already_in_state {
        let kind = if req.stopped { EVENT_ROLE_POOL_STOPPED } else { EVENT_ROLE_POOL_RESUMED };
        let _ = store.emit_event(
            caller,
            kind,
            &format!("role:{norm_role}"),
            Some(json!({
                "role": norm_role,
                "stopped": req.stopped,
                "reason": reason,
                "updated_at_ms": req.now_ms,
            })),
        );
    }
    Ok(RolePoolStopUpdate { role: norm_role, stopped: req.stopped, already_in_state, reason })
}

fn remove_ci_toml_keys(tbl: &mut dyn toml_edit::TableLike, role: &str) -> bool {
    let keys: Vec<String> =
        tbl.iter().filter(|(k, _)| k.eq_ignore_ascii_case(role)).map(|(k, _)| k.to_string()).collect();
    let removed = !keys.is_empty();
    for k in keys {
        tbl.remove(&k);
    }
    removed
}

fn remove_ci_json_keys(map: &mut serde_json::Map<String, Value>, role: &str) -> bool {
    let keys: Vec<String> = map.keys().filter(|k| k.eq_ignore_ascii_case(role)).cloned().collect();
    let removed = !keys.is_empty();
    for k in keys {
        map.remove(&k);
    }
    removed
}

fn has_explicit_ephemeral_pool(root: &Value, resolved: &Path) -> Result<bool, RolePoolConfigError> {
    let pools = parse_role_pools_from_root(root, resolved).map_err(RolePoolConfigError::Invalid)?;
    Ok(pools.values().any(|p| p.lifecycle.is_ephemeral()))
}

fn remove_role_pool_toml(
    raw: &str,
    resolved: &Path,
    role: &str,
    disable_if_last: bool,
) -> Result<(String, RolePoolDeleteUpdate), RolePoolConfigError> {
    let mut doc: toml_edit::DocumentMut =
        raw.parse().map_err(|e| RolePoolConfigError::Invalid(format!("invalid TOML: {e}")))?;
    let removed_deploy = doc
        .get_mut("deploy")
        .and_then(toml_edit::Item::as_table_like_mut)
        .is_some_and(|d| remove_ci_toml_keys(d, role));
    let removed_pool = doc
        .get_mut("swarm")
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|s| s.get_mut("pools"))
        .and_then(toml_edit::Item::as_table_like_mut)
        .is_some_and(|p| remove_ci_toml_keys(p, role));
    let mut rendered = doc.to_string();
    let mut parsed: Value = parse_toml_str(&rendered).map_err(RolePoolConfigError::Invalid)?;
    let mut disabled_dispatch = false;
    if disable_if_last && !has_explicit_ephemeral_pool(&parsed, resolved)? {
        if let Some(td) = doc
            .get_mut("swarm")
            .and_then(toml_edit::Item::as_table_like_mut)
            .and_then(|s| s.get_mut("task_dispatch"))
            .and_then(toml_edit::Item::as_table_like_mut)
        {
            if let Some(val) = td.get_mut("enabled").and_then(toml_edit::Item::as_value_mut) {
                let decor = val.decor().clone();
                let mut next = toml_edit::Value::from(false);
                *next.decor_mut() = decor;
                *val = next;
            } else {
                td.insert("enabled", toml_edit::value(false));
            }
            disabled_dispatch = true;
            rendered = doc.to_string();
            parsed = parse_toml_str(&rendered).map_err(RolePoolConfigError::Invalid)?;
        }
    }
    let next_cfg =
        TaskDispatchConfig::from_config_root(&parsed, resolved).map_err(RolePoolConfigError::Invalid)?;
    let suppressed_legacy_default = next_cfg.enabled
        && resolve_role_pools(&next_cfg).get(role).is_some_and(|p| p.legacy_id_format);
    Ok((
        rendered,
        RolePoolDeleteUpdate {
            role: role.to_string(),
            removed_deploy,
            removed_pool,
            disabled_dispatch,
            suppressed_legacy_default,
        },
    ))
}

fn remove_role_pool_json(
    existing: &Value,
    resolved: &Path,
    role: &str,
    disable_if_last: bool,
) -> Result<(Value, RolePoolDeleteUpdate), RolePoolConfigError> {
    let mut next = existing.clone();
    let root = next
        .as_object_mut()
        .ok_or_else(|| RolePoolConfigError::Invalid("config root must be an object".into()))?;
    let removed_deploy =
        root.get_mut("deploy").and_then(Value::as_object_mut).is_some_and(|d| remove_ci_json_keys(d, role));
    let removed_pool = root
        .get_mut("swarm")
        .and_then(Value::as_object_mut)
        .and_then(|s| s.get_mut("pools"))
        .and_then(Value::as_object_mut)
        .is_some_and(|p| remove_ci_json_keys(p, role));
    let mut disabled_dispatch = false;
    if disable_if_last && !has_explicit_ephemeral_pool(&next, resolved)? {
        if let Some(td) = next
            .as_object_mut()
            .and_then(|r| r.get_mut("swarm"))
            .and_then(Value::as_object_mut)
            .and_then(|s| s.get_mut("task_dispatch"))
            .and_then(Value::as_object_mut)
        {
            td.insert("enabled".into(), Value::Bool(false));
            disabled_dispatch = true;
        }
    }
    let next_cfg =
        TaskDispatchConfig::from_config_root(&next, resolved).map_err(RolePoolConfigError::Invalid)?;
    let suppressed_legacy_default = next_cfg.enabled
        && resolve_role_pools(&next_cfg).get(role).is_some_and(|p| p.legacy_id_format);
    Ok((
        next,
        RolePoolDeleteUpdate {
            role: role.to_string(),
            removed_deploy,
            removed_pool,
            disabled_dispatch,
            suppressed_legacy_default,
        },
    ))
}

fn delete_role_pool_locked(
    config_path: &Path,
    protected_paths: &[PathBuf],
    norm_role: &str,
    ctrl: Option<&RolePoolControlState>,
) -> Result<RolePoolDeleteUpdate, RolePoolConfigError> {
    let resolved = resolve_writable_role_pool_config(config_path, protected_paths)?;
    let parent = config_parent_dir(&resolved);
    let check_disable_if_last = |cur_cfg: &TaskDispatchConfig| -> Result<bool, RolePoolConfigError> {
        let pool = require_ephemeral_pool(cur_cfg, norm_role, ctrl)?;
        let def_role = opt_trimmed_str(Some(&cur_cfg.default_worker_role))
            .unwrap_or("worker")
            .to_ascii_lowercase();
        Ok(pool.binding == PoolBinding::TaskClaim
            || def_role == norm_role
            || ctrl.is_some_and(|c| c.deleted_legacy.contains(&def_role)))
    };
    if is_json_config_path(&resolved) {
        let existing = load_config_json(&resolved).map_err(RolePoolConfigError::Invalid)?;
        let cur_cfg = TaskDispatchConfig::from_config_root(&existing, &resolved)
            .map_err(RolePoolConfigError::Invalid)?;
        let disable_if_last = check_disable_if_last(&cur_cfg)?;
        let (next, upd) = remove_role_pool_json(&existing, &resolved, norm_role, disable_if_last)?;
        if next != existing {
            save_config_json(&resolved, &next, &existing)
                .map_err(|e| map_atomic_write_err(parent, e))?;
        }
        return Ok(upd);
    }
    let raw = read_role_pool_config_text(config_path, &resolved)?;
    let existing: Value = parse_toml_str(&raw).map_err(RolePoolConfigError::Invalid)?;
    let cur_cfg = TaskDispatchConfig::from_config_root(&existing, &resolved)
        .map_err(RolePoolConfigError::Invalid)?;
    let disable_if_last = check_disable_if_last(&cur_cfg)?;
    let (rendered, upd) = remove_role_pool_toml(&raw, &resolved, norm_role, disable_if_last)?;
    if rendered != raw {
        write_file_atomic(&resolved, rendered.as_bytes())
            .map_err(|e| map_atomic_write_err(parent, e))?;
    }
    Ok(upd)
}

/// Atomically removes an ephemeral `[deploy.<role>]` or `[swarm.pools.<role>]` definition (and its
/// subtables) without touching `[agents.*]`, `[roles.*]`, or sibling pools, preserving TOML
/// comments, formatting, and symlinks. Sets `[swarm.task_dispatch].enabled = false` when removing
/// the final `task_claim`/default worker pool with no remaining explicit ephemeral pools.
pub fn delete_role_pool(
    config_path: &Path,
    protected_paths: &[PathBuf],
    role: &str,
) -> Result<RolePoolDeleteUpdate, RolePoolConfigError> {
    let norm_role = normalize_pool_role(role).map_err(RolePoolConfigError::Invalid)?;
    let _guard = lock_or_recover(&ROLE_POOL_CONFIG_LOCK);
    delete_role_pool_locked(config_path, protected_paths, &norm_role, None)
}

/// Deletes an ephemeral role pool definition and updates [`STATE_ROLE_POOL_STOPPED_NODE_ID`]
/// (clearing any stale stop latch and suppressing legacy default re-synthesis when needed).
pub fn delete_role_pool_in_store(
    store: &dyn StoreBackend,
    config_path: &Path,
    protected_paths: &[PathBuf],
    role: &str,
) -> Result<RolePoolDeleteUpdate, RolePoolConfigError> {
    let norm_role = normalize_pool_role(role).map_err(RolePoolConfigError::Invalid)?;
    let _guard = lock_or_recover(&ROLE_POOL_CONFIG_LOCK);
    let ctrl = load_role_pool_control_state(store).map_err(RolePoolConfigError::Io)?;
    let upd = delete_role_pool_locked(config_path, protected_paths, &norm_role, Some(&ctrl))?;
    let ctrl_caller = store.explicit_caller().unwrap_or_else(Caller::store);
    mutate_role_pool_control_state(store, &ctrl_caller, |st| {
        let mut changed = st.stopped.remove(&norm_role).is_some();
        if upd.suppressed_legacy_default {
            changed |= st.deleted_legacy.insert(norm_role.clone());
        } else {
            changed |= st.deleted_legacy.remove(&norm_role);
        }
        (changed, ())
    })
    .map_err(RolePoolConfigError::Io)?;
    Ok(upd)
}

/// Formats an honest warning when a resumed pool remains held by a global pause or canary circuit.
pub fn role_pool_resume_warning(
    snap: &RolePoolsSnapshot,
    pool: &RolePoolSnapshot,
) -> Option<String> {
    if !pool.paused {
        return None;
    }
    if snap.paused_by_external_override {
        let reason = snap.pause_reason.as_deref().unwrap_or("operator pause");
        return Some(format!(
            "Global operator pause is active ({reason}). Pool stop latch is cleared; dispatch resumes once the pause is lifted."
        ));
    }
    let reason = snap
        .pause_reason
        .as_deref()
        .or(pool.pause_reason.as_deref())
        .unwrap_or("canary circuit breaker open");
    Some(format!(
        "Global canary circuit breaker is open ({reason}). Pool stop latch is cleared; non-P0 dispatch stays held until it closes."
    ))
}

/// Serializes a [`RolePoolsSnapshot`] into the canonical `/api/roles/pools` JSON envelope.
pub fn role_pools_snapshot_json(store_id: &str, snap: RolePoolsSnapshot) -> Value {
    let pools: Vec<_> = snap.pools.into_values().collect();
    json!({
        "store_id": store_id,
        "enabled": snap.enabled,
        "disabled_reason": snap.disabled_reason,
        "pools": pools,
        "paused": snap.paused,
        "pause_reason": snap.pause_reason,
        "paused_at_ms": snap.paused_at_ms,
        "paused_by_external_override": snap.paused_by_external_override,
        "canary_circuit_open": snap.canary_circuit_open,
        "config_writable": snap.config_writable,
        "config_writable_reason": snap.config_writable_reason,
    })
}

/// Publishes the [`RolePoolsSnapshot`] the Agents page lists, as one state node owned by
/// `caller`, so a pool that is removed or renamed leaves nothing behind. Returns whether it wrote.
///
/// Command lines are cut to the program name: arguments can carry credentials, and everyone who
/// can read the Store can read this node. While dispatch is off it only corrects an earlier node.
pub fn publish_role_pools(
    store: &dyn StoreBackend,
    caller: &Caller,
    config_path: Option<&Path>,
    dispatcher_principal: Option<&str>,
    now_ms: i64,
) -> Result<bool, String> {
    let mut snap = read_role_pools_snapshot(
        store,
        config_path,
        &[],
        dispatcher_principal,
        ROLE_POOLS_ACTOR_STALE_SECS,
        now_ms,
    )?;
    for pool in snap.pools.values_mut() {
        pool.command = pool
            .command
            .take()
            .and_then(|c| c.split_whitespace().next().map(str::to_string));
    }
    let id = format_state_node_id(&caller.principal, STATE_ROLE_POOLS)?;
    let prior = store.node_get(&id)?.filter(|n| !n.deleted);
    if !snap.enabled && prior.is_none() {
        return Ok(false);
    }
    let mut body = role_pools_snapshot_json("", snap);
    if let Some(obj) = body.as_object_mut() {
        obj.remove("store_id");
    }
    if prior.is_some_and(|n| n.body == body) {
        return Ok(false);
    }
    store
        .commit_as(
            caller,
            &[],
            &[CommitOp::PutNode {
                id: Some(id),
                tags: vec!["state".into(), TAG_ROLE_POOLS.into()],
                owner: caller.principal.clone(),
                body,
            }],
        )
        .map_err(|e| e.to_string())?;
    Ok(true)
}

/// True for events that can change what [`publish_role_pools`] writes.
fn affects_role_pools(ev: &impromptu_core::state::StoreEvent) -> bool {
    ev.kind.starts_with("role_pool.")
        || ev.target.ends_with(STATE_TASK_DISPATCH_STATE)
        || crate::dag_reconcile::is_relevant_dispatch_event(ev)
}

/// Keeps the published snapshot current until `stop`. With `enabled` false it publishes at most
/// once, to clear pools left by an earlier run with dispatch on.
pub(crate) fn spawn_role_pools_publisher(
    store: std::sync::Arc<dyn StoreBackend>,
    caller: Caller,
    config_path: Option<PathBuf>,
    dispatcher_principal: Option<String>,
    enabled: bool,
    stop: tokio_util::sync::CancellationToken,
) {
    const TICK: std::time::Duration = std::time::Duration::from_secs(1);
    const REFRESH: std::time::Duration = std::time::Duration::from_secs(30);
    const BATCH: usize = 256;
    tokio::spawn(async move {
        let mut cursor = store.head_seq().unwrap_or(0);
        let mut config_mtime: Option<SystemTime> = None;
        let mut published_at: Option<tokio::time::Instant> = None;
        let mut last_err = String::new();
        loop {
            let (st, who, cfg, disp) =
                (store.clone(), caller.clone(), config_path.clone(), dispatcher_principal.clone());
            let (since, seen_mtime) = (cursor, config_mtime);
            let due = published_at.is_none_or(|t| t.elapsed() >= REFRESH);
            let step = tokio::task::spawn_blocking(move || {
                let batch = st.events_since(since, Some(BATCH)).unwrap_or_default();
                let next = batch.iter().map(|e| e.seq).max().unwrap_or(since).max(since);
                let mtime = cfg
                    .as_deref()
                    .and_then(|p| std::fs::metadata(p).ok())
                    .and_then(|m| m.modified().ok());
                let run = due || mtime != seen_mtime || batch.iter().any(affects_role_pools);
                let res = run.then(|| {
                    publish_role_pools(
                        st.as_ref(),
                        &who,
                        cfg.as_deref(),
                        disp.as_deref(),
                        impromptu_core::state::epoch_now_ms(),
                    )
                });
                (next, mtime, res)
            })
            .await;
            if let Ok((next, mtime, res)) = step {
                cursor = next;
                config_mtime = mtime;
                match res {
                    Some(Ok(_)) => {
                        published_at = Some(tokio::time::Instant::now());
                        last_err.clear();
                    }
                    Some(Err(err)) => {
                        // Retried on the refresh interval, and logged once per distinct error.
                        published_at = Some(tokio::time::Instant::now());
                        if err != last_err {
                            eprintln!("[role_pool] could not publish role pools: {err}");
                            last_err = err;
                        }
                    }
                    None => {}
                }
            }
            if !enabled {
                return;
            }
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(TICK) => {}
            }
        }
    });
}

impl crate::actor_bridge::ActorBridge {
    pub(crate) fn spawn_role_pools_publisher(
        &self,
        td_cfg: &TaskDispatchConfig,
        stop: tokio_util::sync::CancellationToken,
    ) {
        let spawn_cfg = self.cfg.spawn.config();
        let me = opt_trimmed_str(td_cfg.dispatcher_principal.as_deref())
            .map(str::to_string)
            .unwrap_or(spawn_cfg.self_principal);
        spawn_role_pools_publisher(
            self.cfg.store.clone(),
            Caller::new(&me),
            self.cfg.config_path.clone().or(spawn_cfg.config_path),
            Some(me),
            td_cfg.enabled,
            stop,
        );
    }
}

/// Read-only mirror of `TaskDispatcher::apply_external_pause_override` so pause, resume, and fresh
/// `reset_circuit: true` state nodes reflect immediately in snapshots without mutating Store.
pub(crate) fn apply_external_pause_snapshot(
    store: &dyn StoreBackend,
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
                let reason = opt_trimmed_str(node.body.get("reason").and_then(Value::as_str))
                    .unwrap_or("external pause override")
                    .to_string();
                if !ledger.circuit_open {
                    ledger.circuit_open = true;
                    ledger.circuit_opened_by_external_pause = true;
                    ledger.circuit_opened_at_ms = Some(node.updated_at);
                }
                ledger.external_pause_active = true;
                ledger.circuit_reason = Some(reason);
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
        ledger.external_pause_active = false;
        ledger.circuit_opened_at_ms = None;
        ledger.circuit_reason = None;
        if has_fresh_reset {
            ledger.global_canary_failures = 0;
        }
    } else if ledger.external_pause_active {
        ledger.external_pause_active = false;
    }
    Ok(())
}

pub(crate) fn read_latest_dispatch_ledger(
    store: &dyn StoreBackend,
    dispatcher_principal: Option<&str>,
) -> Result<(DispatchLedger, String), String> {
    if let Some(principal) = opt_trimmed_str(dispatcher_principal) {
        let owner = Caller::new(principal).principal;
        let sid = format_state_node_id(&owner, STATE_TASK_DISPATCH_STATE)?;
        let ledger = match store.node_get(&sid)? {
            Some(n) if !n.deleted && !n.body.is_null() => {
                crate::task_dispatch::load_dispatch_ledger_from_node(store, &n, &owner)?
            }
            _ => DispatchLedger::default(),
        };
        return Ok((ledger, owner));
    }
    let candidate_ids = [
        format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE)?,
        format_state_node_id(STORE_PRINCIPAL, STATE_TASK_DISPATCH_STATE)?,
        format!("state:{STATE_TASK_DISPATCH_STATE}"),
    ];
    let reads = candidate_ids.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
    let snap = store.read_snapshot(reads)?;
    let best = snap
        .results
        .into_iter()
        .filter_map(|item| match item {
            StoreReadResult::Node(Some(n)) if !n.deleted && !n.body.is_null() => Some(n),
            _ => None,
        })
        .max_by(|a, b| (a.updated_at, a.version, &a.id).cmp(&(b.updated_at, b.version, &b.id)));
    match best {
        Some(n) => {
            let owner = n.owner.clone();
            let ledger = crate::task_dispatch::load_dispatch_ledger_from_node(store, &n, &owner)?;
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

fn legacy_latest_run(store: &dyn StoreBackend, ledger: &DispatchLedger, role: &str) -> Option<RoleRunReceipt> {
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
    store: &dyn StoreBackend,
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
            canary_circuit_open: false,
            config_writable,
            config_writable_reason,
        });
    }

    let eff_dispatcher = dispatcher_principal.or(cfg.dispatcher_principal.as_deref());
    let (mut ledger, owner) = read_latest_dispatch_ledger(store, eff_dispatcher)?;
    apply_external_pause_snapshot(store, &owner, &mut ledger)?;
    let externally_paused = ledger.is_externally_paused();
    let canary_circuit_open = ledger.is_canary_circuit_open();
    let pause_reason = opt_trimmed_str(ledger.circuit_reason.as_deref()).map(str::to_string);

    let agents = agent_list(store, None, None)?;
    let known_actor_ids: HashSet<String> =
        agents.iter().map(|a| a.short_id().to_string()).collect();
    let active_ephemeral: Vec<&Actor> = agents
        .iter()
        .filter(|a| {
            classify_actor_lifecycle(a, stale_secs, now_ms) == ActorLifecycle::EphemeralActive
        })
        .collect();

    let default_role =
        opt_trimmed_str(Some(&cfg.default_worker_role)).unwrap_or("worker").to_ascii_lowercase();
    let resolved = resolve_role_pools(&cfg);
    let ctrl = load_role_pool_control_state(store)?;
    let quota_scale = QuotaScaleState::load_filtered(
        store,
        !cfg.quota_scale_disabled,
        &cfg.disabled_quota_overlays,
    )?;
    let mut pools = BTreeMap::new();
    for (role, pool) in resolved {
        if !pool.lifecycle.is_ephemeral() || ctrl.is_suppressed(&pool) {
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
            .chain(ledger.thread_scopes.values().flat_map(|r| r.role_slots.values()))
            .chain(ledger.goal_scopes.values().flat_map(|r| r.role_slots.values()));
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
        let stop_entry = ctrl.stopped.get(&role);
        let pool_stopped = stop_entry.is_some();
        let (pool_paused, pool_pause_reason) = if let Some(entry) = stop_entry {
            let reason = entry.reason.clone().unwrap_or_else(|| "Stopped by operator".to_string());
            (true, Some(reason))
        } else if externally_paused {
            (true, pause_reason.clone())
        } else if canary_circuit_open && pool.binding == PoolBinding::TaskClaim {
            let base = pause_reason.as_deref().unwrap_or("global canary circuit breaker open");
            (true, Some(format!("{base} (P0 repair dispatch remains active)")))
        } else {
            (false, None)
        };
        let (effective_max_concurrent, p0_max_concurrent, quota_scale_phase, quota_scale_reason) =
            match quota_scale.as_ref() {
                Some(scale) if !external_cmd_only => {
                    let query = QuotaScaleQuery::for_model(effective_model.as_deref());
                    let base_class = if crate::spare_quota::is_interactive_role_name(&role) {
                        QuotaAdmissionClass::Interactive
                    } else {
                        QuotaAdmissionClass::Background
                    };
                    let p0_class = base_class.min(QuotaAdmissionClass::PriorityZero);
                    let eff = scale.effective_cap(pool.max_concurrent, &query, base_class);
                    if eff.is_scaled() {
                        let p0 = scale.effective_cap(pool.max_concurrent, &query, p0_class);
                        (
                            Some(eff.effective_cap),
                            Some(p0.effective_cap),
                            Some(eff.phase),
                            eff.reason,
                        )
                    } else {
                        (None, None, None, None)
                    }
                }
                _ => (None, None, None, None),
            };
        pools.insert(
            role.clone(),
            RolePoolSnapshot {
                role,
                lifecycle: pool.lifecycle,
                scope: pool.scope,
                binding: pool.binding,
                active_count: active_principals.len(),
                max_concurrent: pool.max_concurrent,
                effective_max_concurrent,
                p0_max_concurrent,
                quota_scale_phase,
                quota_scale_reason,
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
                stopped: pool_stopped,
                paused: pool_paused,
                pause_reason: pool_pause_reason,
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
        paused: externally_paused,
        pause_reason,
        paused_at_ms: ledger.circuit_opened_at_ms,
        paused_by_external_override: externally_paused,
        canary_circuit_open,
        config_writable,
        config_writable_reason,
    })
}
