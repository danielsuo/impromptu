//! Typed `[plugins.tasks]` configuration structs matching `plugin.toml` (`specs/tasks.md` §5).

use crate::types::TaskStatus;
use impromptu_store::TagPredicate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_CLUSTER_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
pub const DEFAULT_STALE_AFTER_MS: i64 = 60 * 60 * 1_000;
pub const DEFAULT_COOLDOWN_MS: i64 = 60 * 60 * 1_000;
pub const DEFAULT_SLA_IN_PROGRESS_MS: i64 = 30 * 60 * 1_000;
pub const DEFAULT_SLA_IN_REVIEW_MS: i64 = 30 * 60 * 1_000;
pub const DEFAULT_SLA_APPROVED_MS: i64 = 15 * 60 * 1_000;
pub const DEFAULT_SLA_EXTERNAL_MS: i64 = 0;
pub const DEFAULT_SLA_PEEL_THRESHOLD: u32 = 2;
pub const DEFAULT_SLA_DEFER_MS: i64 = 4 * 60 * 60 * 1_000;

fn default_true() -> bool {
    true
}
fn default_badge_cap() -> usize {
    99
}
fn default_min_cluster_size() -> usize {
    3
}
fn default_cluster_window_ms() -> i64 {
    DEFAULT_CLUSTER_WINDOW_MS
}
fn default_auto_group_threshold() -> f64 {
    0.85
}
fn default_propose_threshold() -> f64 {
    0.55
}
fn default_max_open_proposals() -> usize {
    10
}
fn default_stale_after_ms() -> i64 {
    DEFAULT_STALE_AFTER_MS
}
fn default_cooldown_ms() -> i64 {
    DEFAULT_COOLDOWN_MS
}
fn default_max_nudges_per_sweep() -> usize {
    5
}
fn default_badge_tags() -> TagPredicate {
    TagPredicate { none: vec!["superseded".to_string()], ..TagPredicate::default() }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskDefaultTab {
    Auto,
    Attention,
    #[default]
    Global,
    Explore,
    Pipeline,
}

impl TaskDefaultTab {
    /// Normalizes legacy cutover values (`auto`, `attention`) to `global` (`specs/tasks.md` §5).
    pub const fn normalized(self) -> Self {
        match self {
            Self::Auto | Self::Attention | Self::Global => Self::Global,
            Self::Explore => Self::Explore,
            Self::Pipeline => Self::Pipeline,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BadgePreset {
    #[default]
    InProgress,
    NeedsYou,
    WaitingOnMe,
    NeedsDecision,
    Attention,
    Active,
    Open,
    None,
    Custom,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BadgeScope {
    #[default]
    Leaves,
    Roots,
    All,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BadgeTone {
    #[default]
    Auto,
    Accent,
    Warn,
    Danger,
    Neutral,
    Ok,
}

impl BadgeTone {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Accent => "accent",
            Self::Warn => "warn",
            Self::Danger => "danger",
            Self::Neutral => "neutral",
            Self::Ok => "ok",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrganizeMode {
    #[default]
    Hybrid,
    ProposeOnly,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TaskBadgeConfig {
    pub preset: BadgePreset,
    pub scope: BadgeScope,
    #[serde(default = "default_true")]
    pub include_proposals: bool,
    #[serde(default = "default_true")]
    pub include_owner_blocked: bool,
    pub tone: BadgeTone,
    #[serde(default = "default_badge_cap")]
    pub cap: usize,
    #[serde(default)]
    pub statuses: Vec<TaskStatus>,
    #[serde(default = "default_badge_tags")]
    pub tags: TagPredicate,
}

impl Default for TaskBadgeConfig {
    fn default() -> Self {
        Self {
            preset: BadgePreset::InProgress,
            scope: BadgeScope::Leaves,
            include_proposals: true,
            include_owner_blocked: true,
            tone: BadgeTone::Auto,
            cap: default_badge_cap(),
            statuses: Vec::new(),
            tags: default_badge_tags(),
        }
    }
}

impl TaskBadgeConfig {
    pub fn effective_tone(&self) -> BadgeTone {
        match self.tone {
            BadgeTone::Auto => match self.preset {
                BadgePreset::InProgress | BadgePreset::Active | BadgePreset::Custom => {
                    BadgeTone::Accent
                }
                BadgePreset::NeedsYou
                | BadgePreset::WaitingOnMe
                | BadgePreset::NeedsDecision
                | BadgePreset::Attention => BadgeTone::Warn,
                BadgePreset::Open | BadgePreset::None => BadgeTone::Neutral,
            },
            explicit => explicit,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TaskOrganizeConfig {
    pub mode: OrganizeMode,
    #[serde(default = "default_min_cluster_size")]
    pub min_cluster_size: usize,
    #[serde(default = "default_cluster_window_ms")]
    pub cluster_window_ms: i64,
    #[serde(default = "default_auto_group_threshold")]
    pub auto_group_threshold: f64,
    #[serde(default = "default_propose_threshold")]
    pub propose_threshold: f64,
    #[serde(default = "default_max_open_proposals")]
    pub max_open_proposals: usize,
}

impl Default for TaskOrganizeConfig {
    fn default() -> Self {
        Self {
            mode: OrganizeMode::Hybrid,
            min_cluster_size: default_min_cluster_size(),
            cluster_window_ms: default_cluster_window_ms(),
            auto_group_threshold: default_auto_group_threshold(),
            propose_threshold: default_propose_threshold(),
            max_open_proposals: default_max_open_proposals(),
        }
    }
}

fn default_override_roles() -> Vec<String> {
    DEFAULT_FORCE_OVERRIDE_ROLES
        .iter()
        .map(|r| (*r).to_string())
        .collect()
}

fn default_sla_in_progress_ms() -> i64 {
    DEFAULT_SLA_IN_PROGRESS_MS
}
fn default_sla_in_review_ms() -> i64 {
    DEFAULT_SLA_IN_REVIEW_MS
}
fn default_sla_approved_ms() -> i64 {
    DEFAULT_SLA_APPROVED_MS
}
fn default_sla_external_ms() -> i64 {
    DEFAULT_SLA_EXTERNAL_MS
}
fn default_sla_peel_threshold() -> u32 {
    DEFAULT_SLA_PEEL_THRESHOLD
}
fn default_sla_defer_ms() -> i64 {
    DEFAULT_SLA_DEFER_MS
}

/// Stall/failure SLA thresholds under `[plugins.tasks.sla]` (`specs/tasks.md` §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TaskSlaConfig {
    #[serde(default = "default_sla_in_progress_ms")]
    pub in_progress_ms: i64,
    #[serde(default = "default_sla_in_review_ms")]
    pub in_review_ms: i64,
    #[serde(default = "default_sla_approved_ms")]
    pub approved_ms: i64,
    #[serde(default = "default_sla_external_ms")]
    pub external_ms: i64,
    #[serde(default = "default_sla_peel_threshold")]
    pub peel_threshold: u32,
    #[serde(default = "default_sla_defer_ms")]
    pub default_defer_ms: i64,
}

impl Default for TaskSlaConfig {
    fn default() -> Self {
        Self {
            in_progress_ms: DEFAULT_SLA_IN_PROGRESS_MS,
            in_review_ms: DEFAULT_SLA_IN_REVIEW_MS,
            approved_ms: DEFAULT_SLA_APPROVED_MS,
            external_ms: DEFAULT_SLA_EXTERNAL_MS,
            peel_threshold: DEFAULT_SLA_PEEL_THRESHOLD,
            default_defer_ms: DEFAULT_SLA_DEFER_MS,
        }
    }
}

impl TaskSlaConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.in_progress_ms < 0
            || self.in_review_ms < 0
            || self.approved_ms < 0
            || self.external_ms < 0
        {
            return Err("sla stage durations must be >= 0".into());
        }
        if self.default_defer_ms < 60_000 {
            return Err("sla.default_defer_ms must be >= 60000".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TasksConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub default_tab: TaskDefaultTab,
    #[serde(default = "default_override_roles")]
    pub override_roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    /// Expose canonical `task_create`, `task_update`, `task_get`, and `task_list` CRUD tools from
    /// single-owner `plugins/tasks` (default `true`; set `false` only when bridged to an external
    /// task board plugin providing its own `task_*` CRUD tools).
    #[serde(default = "default_true")]
    pub expose_task_crud: bool,
    #[serde(default)]
    pub badge: TaskBadgeConfig,
    /// Omitted on serialize when equal to defaults so `[plugins.tasks]` stays compact while
    /// `[plugins.tasks.sla]` is exposed as its own `x-section` in `plugin.toml`.
    #[serde(default, skip_serializing_if = "TaskSlaConfig::is_default")]
    pub sla: TaskSlaConfig,
    #[serde(default)]
    pub organize: TaskOrganizeConfig,
}

pub const DEFAULT_FORCE_OVERRIDE_ROLES: &[&str] =
    &["role:lead", "role:pm", "role:program_manager", "role:owner", "role:admin"];

impl Default for TasksConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_tab: TaskDefaultTab::Global,
            override_roles: default_override_roles(),
            store_id: None,
            expose_task_crud: true,
            badge: TaskBadgeConfig::default(),
            sla: TaskSlaConfig::default(),
            organize: TaskOrganizeConfig::default(),
        }
    }
}

impl TasksConfig {
    pub fn from_value(val: &Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        let mut obj = val
            .as_object()
            .cloned()
            .ok_or_else(|| "invalid [plugins.tasks] config: expected table".to_string())?;
        // Normalize omitted optional `tags.prefix` / `store_id` cleanly.
        let cfg: Self = serde_json::from_value(Value::Object(std::mem::take(&mut obj)))
            .map_err(|e| format!("invalid [plugins.tasks] config: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=999).contains(&self.badge.cap) {
            return Err(format!("badge.cap must be in 1..=999, got {}", self.badge.cap));
        }
        if !(2..=50).contains(&self.organize.min_cluster_size) {
            return Err(format!(
                "organize.min_cluster_size must be in 2..=50, got {}",
                self.organize.min_cluster_size
            ));
        }
        if self.organize.cluster_window_ms < 60_000 {
            return Err("organize.cluster_window_ms must be >= 60000".into());
        }
        if !(0.0..=1.0).contains(&self.organize.auto_group_threshold)
            || !(0.0..=1.0).contains(&self.organize.propose_threshold)
            || self.organize.propose_threshold > self.organize.auto_group_threshold
        {
            return Err(
                "organize thresholds must be in 0.0..=1.0 with propose_threshold <= auto_group_threshold"
                    .into(),
            );
        }
        if !(1..=100).contains(&self.organize.max_open_proposals) {
            return Err(format!(
                "organize.max_open_proposals must be in 1..=100, got {}",
                self.organize.max_open_proposals
            ));
        }
        self.sla.validate()?;
        Ok(())
    }

    pub fn caller_can_force(&self, caller: &str, caller_tags: &[String]) -> bool {
        caller_can_force_with_roles(caller, caller_tags, &self.override_roles)
    }
}

pub fn caller_can_force_with_roles(
    caller: &str,
    caller_tags: &[String],
    override_roles: &[String],
) -> bool {
    let c = caller.trim();
    if c.starts_with("human:") || c == "store" {
        return true;
    }
    override_roles.iter().any(|r| {
        let role = r.trim();
        !role.is_empty()
            && (caller_tags.iter().any(|t| t.eq_ignore_ascii_case(role))
                || c.eq_ignore_ascii_case(role))
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TaskFreshnessConfig {
    pub enabled: bool,
    #[serde(default = "default_stale_after_ms")]
    pub stale_after_ms: i64,
    #[serde(default = "default_cooldown_ms")]
    pub cooldown_ms: i64,
    #[serde(default = "default_max_nudges_per_sweep")]
    pub max_nudges_per_sweep: usize,
}

impl Default for TaskFreshnessConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            stale_after_ms: default_stale_after_ms(),
            cooldown_ms: default_cooldown_ms(),
            max_nudges_per_sweep: default_max_nudges_per_sweep(),
        }
    }
}

impl TaskFreshnessConfig {
    pub fn from_value(val: &Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        let cfg: Self = serde_json::from_value(val.clone())
            .map_err(|e| format!("invalid [plugins.task_freshness] config: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.stale_after_ms < 60_000 {
            return Err(format!(
                "task_freshness.stale_after_ms must be >= 60000, got {}",
                self.stale_after_ms
            ));
        }
        if self.cooldown_ms < 60_000 {
            return Err(format!(
                "task_freshness.cooldown_ms must be >= 60000, got {}",
                self.cooldown_ms
            ));
        }
        if !(1..=50).contains(&self.max_nudges_per_sweep) {
            return Err(format!(
                "task_freshness.max_nudges_per_sweep must be in 1..=50, got {}",
                self.max_nudges_per_sweep
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TasksGroupFlags {
    pub tasks_enabled: bool,
    pub dag_enabled: bool,
    pub organize_enabled: bool,
    pub freshness_enabled: bool,
    pub pulse_enabled: bool,
}

impl Default for TasksGroupFlags {
    fn default() -> Self {
        Self {
            tasks_enabled: true,
            dag_enabled: true,
            organize_enabled: true,
            freshness_enabled: false,
            pulse_enabled: false,
        }
    }
}

pub fn resolve_group_flags(
    group_configs: &std::collections::BTreeMap<String, impromptu_core::plugin::GroupConfigEntry>,
) -> TasksGroupFlags {
    let mut flags = TasksGroupFlags::default();
    if let Some(g) = group_configs.get(crate::types::PLUGIN_NAME) {
        flags.tasks_enabled = g.enabled;
    }
    if let Some(g) = group_configs.get(crate::types::TASK_DAG_NAME) {
        flags.dag_enabled = g.enabled;
    }
    if let Some(g) = group_configs.get(crate::types::TASK_ORGANIZE_NAME) {
        flags.organize_enabled = g.enabled;
    }
    if let Some(g) = group_configs.get(crate::types::TASK_FRESHNESS_NAME) {
        flags.freshness_enabled = g.enabled;
    }
    if let Some(g) = group_configs.get(crate::types::TASK_PULSE_NAME) {
        flags.pulse_enabled = g.enabled;
    }
    flags
}

