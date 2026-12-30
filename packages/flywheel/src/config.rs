//! Declarative, leaf-mergeable `[flywheel]` configuration schema with strict boundary validation.

use crate::fs_io::{
    merge_config_leaf_keys, parse_stack_entries, resolve_bootstrap_stack, try_load_config_value,
};
use impromptu_core::plugin::manifest::resolve_named_plugin_group;
use impromptu_core::state::DEFAULT_HUMAN_PRINCIPAL;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

pub const SOURCE_KIND_STORE_CHANNEL: &str = "store_channel";
pub const SOURCE_KIND_SELF: &str = "self";
pub const SOURCE_KIND_FEATURE_MAP: &str = "feature_map";
pub const SUPPORTED_SOURCE_KINDS: &[&str] = &[
    SOURCE_KIND_STORE_CHANNEL,
    SOURCE_KIND_SELF,
    SOURCE_KIND_FEATURE_MAP,
    "github_issues",
    "github_prs",
    "command",
    "external",
];
pub const DEFAULT_FEEDBACK_SOURCE_ID: &str = "feedback";
pub const DEFAULT_IMPROMPTU_EXECUTOR_ID: &str = "impromptu";
pub const ROOT_STACK_LAYER_LABEL: &str = "config";

pub const DEFAULT_REQUIRED_APPROVALS: u32 = 1;
pub const DEFAULT_STALE_TTL_SECS: u64 = 86_400;
pub const DEFAULT_TMP_GRACE_SECS: u64 = 300;
pub const DEFAULT_TMP_PREFIXES: &[&str] = &["/tmp/imp-task-", "/tmp/impromptu-task-"];
pub const DEFAULT_MAX_CONCURRENT_SUBMITS: u32 = 4;
pub const MAX_BATCH_SIZE: u32 = 64;
pub const DEFAULT_SUBMIT_TIMEOUT_SECS: u64 = 300;
pub const MAX_VERIFY_TIMEOUT_SECS: u64 = 3_600;
pub const DEFAULT_RETRY_BACKOFF_MS: u64 = 30_000;
pub const DEFAULT_MAX_CONSECUTIVE_FAILURES: u32 = 3;
pub const DEFAULT_CANARY_TIMEOUT_SECS: u64 = 1_200;
pub const DEFAULT_PROMOTE_POLL_INTERVAL_MS: u64 = 2_000;
pub const DEFAULT_MAX_CANARY_FAILURES: u32 = 3;
pub const DEFAULT_BINARY_PROMOTE_COOLDOWN_SECS: u64 = 1_800;
pub const MAX_BINARY_PROMOTE_COOLDOWN_SECS: u64 = 86_400;
pub const DEFAULT_LEAD_TURN_DRAIN_GRACE_SECS: u64 = 300;
pub const MAX_LEAD_TURN_DRAIN_GRACE_SECS: u64 = 3_600;
pub const DEFAULT_PRE_PROMOTE_DRAIN_GRACE_SECS: u64 = 15;
pub const MAX_PRE_PROMOTE_DRAIN_GRACE_SECS: u64 = 600;
pub const DEFAULT_SOURCE_POLL_INTERVAL_SECS: u64 = 60;
pub const DEFAULT_EXECUTOR_TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_HEALTH_RATCHET_WARN_PCT: u8 = 80;
pub const DEFAULT_HEALTH_HISTORY_LIMIT: usize = 40;
pub const DEFAULT_SHIFT_LEFT_MIN_OCCURRENCES: usize = 2;
pub const DEFAULT_SHIFT_LEFT_WINDOW_MS: i64 = 14 * 24 * 60 * 60 * 1000;
pub const DEFAULT_SHIFT_LEFT_COOLDOWN_MS: i64 = 7 * 24 * 60 * 60 * 1000;

fn default_true() -> bool {
    true
}

fn default_required_approvals() -> u32 {
    DEFAULT_REQUIRED_APPROVALS
}

fn default_stale_ttl_secs() -> u64 {
    DEFAULT_STALE_TTL_SECS
}

fn default_tmp_grace_secs() -> u64 {
    DEFAULT_TMP_GRACE_SECS
}

fn default_tmp_prefixes() -> Vec<String> {
    DEFAULT_TMP_PREFIXES
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

fn default_max_concurrent_submits() -> u32 {
    DEFAULT_MAX_CONCURRENT_SUBMITS
}

fn default_submit_timeout_secs() -> u64 {
    DEFAULT_SUBMIT_TIMEOUT_SECS
}

fn default_retry_backoff_ms() -> u64 {
    DEFAULT_RETRY_BACKOFF_MS
}

fn default_max_consecutive_failures() -> u32 {
    DEFAULT_MAX_CONSECUTIVE_FAILURES
}

fn default_canary_timeout_secs() -> u64 {
    DEFAULT_CANARY_TIMEOUT_SECS
}

fn default_poll_interval_ms() -> u64 {
    DEFAULT_PROMOTE_POLL_INTERVAL_MS
}

fn default_max_canary_failures() -> u32 {
    DEFAULT_MAX_CANARY_FAILURES
}

fn default_binary_promote_cooldown_secs() -> u64 {
    DEFAULT_BINARY_PROMOTE_COOLDOWN_SECS
}

fn default_lead_turn_drain_grace_secs() -> u64 {
    DEFAULT_LEAD_TURN_DRAIN_GRACE_SECS
}

fn default_pre_promote_drain_grace_secs() -> u64 {
    DEFAULT_PRE_PROMOTE_DRAIN_GRACE_SECS
}

/// Isolated per-task workspace mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    #[default]
    Worktree,
    Custom,
    None,
}

fn default_prewarm_ttl_secs() -> u64 {
    crate::prewarm::DEFAULT_PREWARM_TTL_SECS
}

/// `[flywheel.workspace]` configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceFlywheelConfig {
    pub mode: WorkspaceMode,
    pub root: Option<String>,
    pub create_cmd: Option<Vec<String>>,
    pub status_cmd: Option<Vec<String>>,
    pub sync_cmd: Option<Vec<String>>,
    pub remove_cmd: Option<Vec<String>>,
    #[serde(default = "default_stale_ttl_secs")]
    pub stale_ttl_secs: u64,
    pub prewarm_root: Option<String>,
    #[serde(default)]
    pub prewarm_pool_size: u32,
    #[serde(default = "default_prewarm_ttl_secs")]
    pub prewarm_ttl_secs: u64,
}

impl Default for WorkspaceFlywheelConfig {
    fn default() -> Self {
        Self {
            mode: WorkspaceMode::Worktree,
            root: None,
            create_cmd: None,
            status_cmd: None,
            sync_cmd: None,
            remove_cmd: None,
            stale_ttl_secs: DEFAULT_STALE_TTL_SECS,
            prewarm_root: None,
            prewarm_pool_size: 0,
            prewarm_ttl_secs: crate::prewarm::DEFAULT_PREWARM_TTL_SECS,
        }
    }
}

fn default_receipt_max_age_secs() -> u64 {
    crate::proof_receipt::DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS
}

/// `[flywheel.verify]` configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct VerifyConfig {
    pub fast_cmd: Option<Vec<String>>,
    pub test_cmd: Option<Vec<String>>,
    /// Optional dedicated absolute directory storing content-addressed `TreeDigest`-bound
    /// `ProofReceipt` JSON files (must not alias or nest inside any workspace root).
    pub receipt_cache_dir: Option<String>,
    /// Maximum age (seconds) for reusing a cached `ProofReceipt` (`0` disables reuse/recording).
    #[serde(default = "default_receipt_max_age_secs")]
    pub receipt_max_age_secs: u64,
    /// Optional workspace-relative subtree roots covered by `TreeDigest` (empty defaults to `["."]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tree_digest_roots: Vec<String>,
    /// Additional environment variable names folded into `tool_env_sha256` (values are never stored).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receipt_env_keys: Vec<String>,
}

impl Default for VerifyConfig {
    fn default() -> Self {
        Self {
            fast_cmd: None,
            test_cmd: None,
            receipt_cache_dir: None,
            receipt_max_age_secs: crate::proof_receipt::DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS,
            tree_digest_roots: Vec::new(),
            receipt_env_keys: Vec::new(),
        }
    }
}

impl VerifyConfig {
    /// OSS-pure fast inner-loop compile/lint command using `sccache` + scoped `-p <crate>`
    /// (`tools/verify/compile.sh --changed-only`).
    pub fn oss_default_fast_cmd() -> Vec<String> {
        vec![
            "./tools/verify/compile.sh".to_string(),
            "--changed-only".to_string(),
        ]
    }

    /// OSS-pure test verification command (`tools/verify/test.sh --fast`).
    pub fn oss_default_test_cmd() -> Vec<String> {
        vec!["./tools/verify/test.sh".to_string(), "--fast".to_string()]
    }

    /// Builds OSS default `[flywheel.verify]` commands (`compile.sh --changed-only` + `test.sh --fast`).
    pub fn oss_default() -> Self {
        Self {
            fast_cmd: Some(Self::oss_default_fast_cmd()),
            test_cmd: Some(Self::oss_default_test_cmd()),
            ..Self::default()
        }
    }
}

/// `[flywheel.landing]` configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LandingConfig {
    pub upload_draft_cmd: Option<Vec<String>>,
    pub pre_submit_guard_cmd: Option<Vec<String>>,
    pub submit_cmd: Option<Vec<String>>,
    pub verify_submitted_cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receipt_writers: Vec<String>,
    pub eval_extract_cmd: Option<Vec<String>>,
    #[serde(default = "default_true")]
    pub merge_train_enabled: bool,
    pub integration_workspace_root: Option<String>,
    pub integration_prepare_cmd: Option<Vec<String>>,
    pub integration_stack_cmd: Option<Vec<String>>,
    pub integration_rebase_cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pre_submit_verify_cmds: Vec<Vec<String>>,
    #[serde(default = "default_max_concurrent_submits")]
    pub max_concurrent_submits: u32,
    pub max_batch_size: Option<u32>,
    #[serde(default = "default_submit_timeout_secs")]
    pub submit_timeout_secs: u64,
    pub verify_timeout_secs: Option<u64>,
    #[serde(default = "default_retry_backoff_ms")]
    pub retry_backoff_ms: u64,
    #[serde(default = "default_max_consecutive_failures")]
    pub max_consecutive_failures: u32,
}

impl Default for LandingConfig {
    fn default() -> Self {
        Self {
            upload_draft_cmd: None,
            pre_submit_guard_cmd: None,
            submit_cmd: None,
            verify_submitted_cmd: None,
            receipt_writers: Vec::new(),
            eval_extract_cmd: None,
            merge_train_enabled: true,
            integration_workspace_root: None,
            integration_prepare_cmd: None,
            integration_stack_cmd: None,
            integration_rebase_cmd: None,
            pre_submit_verify_cmds: Vec::new(),
            max_concurrent_submits: DEFAULT_MAX_CONCURRENT_SUBMITS,
            max_batch_size: None,
            submit_timeout_secs: DEFAULT_SUBMIT_TIMEOUT_SECS,
            verify_timeout_secs: None,
            retry_backoff_ms: DEFAULT_RETRY_BACKOFF_MS,
            max_consecutive_failures: DEFAULT_MAX_CONSECUTIVE_FAILURES,
        }
    }
}

impl LandingConfig {
    /// OSS-pure `pre_submit_verify_cmds` defaults (`tools/verify/compile.sh --changed-only` with
    /// automatic `sccache` + scoped `-p <crate>`, paired with `tools/verify/test.sh --fast`).
    pub fn oss_default_pre_submit_verify_cmds() -> Vec<Vec<String>> {
        vec![
            VerifyConfig::oss_default_fast_cmd(),
            VerifyConfig::oss_default_test_cmd(),
        ]
    }

    /// Returns `true` when explicit speculative integration-workspace or parallel pre-submit
    /// verify commands are configured.
    pub fn has_integration_commands(&self) -> bool {
        self.integration_prepare_cmd.is_some()
            || self.integration_stack_cmd.is_some()
            || self.integration_rebase_cmd.is_some()
            || !self.pre_submit_verify_cmds.is_empty()
    }

    /// Effective per-command wall-clock timeout (seconds) for parallel `pre_submit_verify_cmds`
    /// runs: defaults to `submit_timeout_secs` when `verify_timeout_secs` is unset, and stays
    /// bounded and at least `submit_timeout_secs` when configured.
    pub fn effective_verify_timeout_secs(&self) -> u64 {
        let submit = self.submit_timeout_secs.max(1);
        self.verify_timeout_secs
            .map_or(submit, |secs| secs.clamp(1, MAX_VERIFY_TIMEOUT_SECS).max(submit))
    }

    pub(crate) fn effective_max_batch_size(&self) -> Option<usize> {
        self.max_batch_size
            .map(|limit| limit.clamp(1, MAX_BATCH_SIZE) as usize)
    }
}

fn default_plugin_roots() -> Vec<String> {
    vec!["packages".to_string()]
}

fn default_ui_overlay_ttl_secs() -> u64 {
    crate::ui_overlay::DEFAULT_OVERLAY_TTL.as_secs()
}

fn default_ui_overlay_max_source_lines() -> usize {
    crate::ui_overlay::MAX_OVERLAY_SOURCE_LINES
}

/// UI fast-deploy lane mode under `[flywheel.promotion]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UiFastLaneMode {
    /// Disabled (all approved flywheel tasks use standard Lane 1 / Lane 2).
    #[default]
    Off,
    /// Option A: VCS-first lock-free `ui-fast` + `diff_stat` + `review_fast_track` + express submit.
    Express,
    /// Option B: optimistic live `UiOverlayStack` hot-swap + async VCS draft/review/submit +
    /// auto-reconcile on `@HEAD` and single-patch revert on failure (conflicts fall back to Option A).
    Optimistic,
}

impl UiFastLaneMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Express => "express",
            Self::Optimistic => "optimistic",
        }
    }
}

/// `[flywheel.promotion]` configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PromotionConfig {
    pub dev_url: Option<String>,
    pub main_url: Option<String>,
    pub stage_dev_cmd: Option<Vec<String>>,
    pub promote_main_cmd: Option<Vec<String>>,
    pub serving_rev_cmd: Option<Vec<String>>,
    pub rollback_cmd: Option<Vec<String>>,
    pub diff_range_cmd: Option<Vec<String>>,
    pub docs_verify_cmd: Option<Vec<String>>,
    pub ui_promote_cmd: Option<Vec<String>>,
    #[serde(default)]
    pub ui_fast_lane: UiFastLaneMode,
    pub ui_fast_cmd: Option<Vec<String>>,
    pub ui_overlay_root: Option<String>,
    pub ui_overlay_health_url: Option<String>,
    #[serde(default = "default_ui_overlay_ttl_secs")]
    pub ui_overlay_ttl_secs: u64,
    #[serde(default = "default_ui_overlay_max_source_lines")]
    pub ui_overlay_max_source_lines: usize,
    pub workspace_root: Option<String>,
    #[serde(default = "default_plugin_roots")]
    pub plugin_roots: Vec<String>,
    #[serde(default = "default_canary_timeout_secs")]
    pub canary_timeout_secs: u64,
    #[serde(default = "default_poll_interval_ms")]
    pub poll_interval_ms: u64,
    #[serde(default = "default_max_canary_failures")]
    pub max_canary_failures: u32,
    #[serde(default = "default_binary_promote_cooldown_secs")]
    pub binary_promote_cooldown_secs: u64,
    #[serde(default = "default_lead_turn_drain_grace_secs")]
    pub lead_turn_drain_grace_secs: u64,
    #[serde(default = "default_true")]
    pub auto_bisect: bool,
    #[serde(default = "default_pre_promote_drain_grace_secs")]
    pub pre_promote_drain_grace_secs: u64,
}

impl Default for PromotionConfig {
    fn default() -> Self {
        Self {
            dev_url: None,
            main_url: None,
            stage_dev_cmd: None,
            promote_main_cmd: None,
            serving_rev_cmd: None,
            rollback_cmd: None,
            diff_range_cmd: None,
            docs_verify_cmd: None,
            ui_promote_cmd: None,
            ui_fast_lane: UiFastLaneMode::Off,
            ui_fast_cmd: None,
            ui_overlay_root: None,
            ui_overlay_health_url: None,
            ui_overlay_ttl_secs: crate::ui_overlay::DEFAULT_OVERLAY_TTL.as_secs(),
            ui_overlay_max_source_lines: crate::ui_overlay::MAX_OVERLAY_SOURCE_LINES,
            workspace_root: None,
            plugin_roots: default_plugin_roots(),
            canary_timeout_secs: DEFAULT_CANARY_TIMEOUT_SECS,
            poll_interval_ms: DEFAULT_PROMOTE_POLL_INTERVAL_MS,
            max_canary_failures: DEFAULT_MAX_CANARY_FAILURES,
            binary_promote_cooldown_secs: DEFAULT_BINARY_PROMOTE_COOLDOWN_SECS,
            lead_turn_drain_grace_secs: DEFAULT_LEAD_TURN_DRAIN_GRACE_SECS,
            auto_bisect: true,
            pre_promote_drain_grace_secs: DEFAULT_PRE_PROMOTE_DRAIN_GRACE_SECS,
        }
    }
}

impl PromotionConfig {
    pub fn has_promote_pipeline(&self) -> bool {
        self.stage_dev_cmd.is_some()
            || self.promote_main_cmd.is_some()
            || self.ui_promote_cmd.is_some()
            || self.docs_verify_cmd.is_some()
    }
}

/// `[flywheel.cleanup]` configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CleanupConfig {
    #[serde(default = "default_true")]
    pub reap_ephemeral_workers: bool,
    pub agent_state_root: Option<String>,
    #[serde(default = "default_true")]
    pub remove_clean_workspaces: bool,
    #[serde(default = "default_true")]
    pub prune_tmp_dirs: bool,
    #[serde(default = "default_tmp_prefixes")]
    pub tmp_prefixes: Vec<String>,
    #[serde(default = "default_tmp_grace_secs")]
    pub tmp_grace_secs: u64,
    #[serde(default = "default_true")]
    pub preserve_dirty: bool,
}

impl Default for CleanupConfig {
    fn default() -> Self {
        Self {
            reap_ephemeral_workers: true,
            agent_state_root: None,
            remove_clean_workspaces: true,
            prune_tmp_dirs: true,
            tmp_prefixes: default_tmp_prefixes(),
            tmp_grace_secs: DEFAULT_TMP_GRACE_SECS,
            preserve_dirty: true,
        }
    }
}

fn default_source_poll_interval_secs() -> u64 {
    DEFAULT_SOURCE_POLL_INTERVAL_SECS
}

fn default_executor_timeout_secs() -> u64 {
    DEFAULT_EXECUTOR_TIMEOUT_SECS
}

/// Fail-closed intake triage policy selector in `[[flywheel.sources]]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TriageModeKind {
    #[default]
    Manual,
    TrustedOwners,
    Auto,
}

impl TriageModeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::TrustedOwners => "trusted_owners",
            Self::Auto => "auto",
        }
    }
}

/// Typed triage mode policy evaluated on every ingested source item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TriageMode {
    #[default]
    Manual,
    TrustedOwners {
        #[serde(default)]
        trusted_authors: Vec<String>,
    },
    Auto,
}

/// Projected `[[plugins.flywheel.executors]]` descriptor with `[[stack]]` layer provenance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedExecutorSummary {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_layer: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shadowed_layers: Vec<String>,
}

/// Projected `[[plugins.flywheel.sources]]` descriptor with `[[stack]]` layer provenance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedSourceSummary {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub triage: TriageModeKind,
    pub executor: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_layer: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shadowed_layers: Vec<String>,
}

/// `[[flywheel.executors]]` descriptor for multi-executor dispatch and dashboard aggregation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct FlywheelExecutorConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    #[serde(default = "default_executor_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(skip)]
    pub stack_layer: Option<String>,
    #[serde(skip)]
    pub shadowed_layers: Vec<String>,
}

impl Default for FlywheelExecutorConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: None,
            kind: None,
            enabled: true,
            state_node_id: None,
            command: None,
            timeout_secs: DEFAULT_EXECUTOR_TIMEOUT_SECS,
            stack_layer: None,
            shadowed_layers: Vec::new(),
        }
    }
}

impl FlywheelExecutorConfig {
    /// Generic stock single-user local Store executor (`impromptu`).
    pub fn stock_impromptu() -> Self {
        Self {
            id: DEFAULT_IMPROMPTU_EXECUTOR_ID.to_string(),
            label: Some("Impromptu".to_string()),
            kind: Some(DEFAULT_IMPROMPTU_EXECUTOR_ID.to_string()),
            ..Self::default()
        }
    }

    pub fn effective_kind(&self) -> &str {
        self.kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_IMPROMPTU_EXECUTOR_ID)
    }

    pub fn display_label(&self) -> String {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.id.trim().to_string())
    }

    pub fn validate(&self) -> Result<(), String> {
        let id = sanitize_slug("flywheel.executors[].id", &self.id)?;
        let kind = self.effective_kind().to_ascii_lowercase();
        match kind.as_str() {
            "impromptu" | "external" => {}
            "command" => {
                if self.command.as_ref().is_none_or(Vec::is_empty) {
                    return Err(format!(
                        "invalid flywheel.executors['{id}']: kind 'command' requires a non-empty command argv"
                    ));
                }
            }
            other => {
                return Err(format!(
                    "invalid flywheel.executors['{id}'].kind '{other}': expected impromptu, command, or external"
                ));
            }
        }
        validate_opt_cmd(
            &format!("flywheel.executors['{id}'].command"),
            self.command.as_ref(),
        )?;
        if self.timeout_secs == 0 {
            return Err(format!(
                "invalid flywheel.executors['{id}'].timeout_secs: must be >= 1"
            ));
        }
        Ok(())
    }
}

/// `[[flywheel.sources]]` descriptor for fail-closed intake triage and two-way reporting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct FlywheelSourceConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Fail-closed default: `manual` requires explicit human triage acceptance before dispatch.
    #[serde(default)]
    pub triage: TriageModeKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_authors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oss_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// Optional repository root for `kind = "feature_map"` path-existence checks (defaults to `.`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    /// Optional Feature Map TOML path for `kind = "feature_map"` (defaults to `specs/feature-map.toml`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_path: Option<String>,
    /// Optional additional Feature Map overlay TOML paths layered onto `manifest_path`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay_paths: Vec<String>,
    #[serde(default = "default_source_poll_interval_secs")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_true")]
    pub public_safe: bool,
    #[serde(default)]
    pub await_oss_commit: bool,
    #[serde(default)]
    pub close_on_land: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_api_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_token_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_token_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_unauthenticated_read: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_patterns: Vec<String>,
    #[serde(skip)]
    pub stack_layer: Option<String>,
    #[serde(skip)]
    pub shadowed_layers: Vec<String>,
}

impl Default for FlywheelSourceConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: None,
            kind: None,
            enabled: true,
            triage: TriageModeKind::Manual,
            trusted_authors: Vec::new(),
            executor: None,
            channel: None,
            repo: None,
            oss_repo: None,
            labels: Vec::new(),
            state: None,
            command: None,
            repo_root: None,
            manifest_path: None,
            overlay_paths: Vec::new(),
            poll_interval_secs: DEFAULT_SOURCE_POLL_INTERVAL_SECS,
            public_safe: true,
            await_oss_commit: false,
            close_on_land: false,
            github_api_base: None,
            github_token_env: None,
            github_token_file: None,
            allow_unauthenticated_read: None,
            blocked_hosts: Vec::new(),
            blocked_patterns: Vec::new(),
            stack_layer: None,
            shadowed_layers: Vec::new(),
        }
    }
}

/// Normalizes an optional local instance owner identifier (`human:<id>`, `<id>`, or `<id>@domain`)
/// into a non-generic `human:<id>` principal, rejecting `store`, `agent:*`, system accounts, and
/// generic placeholders.
pub fn normalize_instance_owner_principal(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    let lowered = trimmed.to_ascii_lowercase();
    let without_ns = if let Some(h) = lowered.strip_prefix("human:") {
        h.trim()
    } else if lowered.contains(':') {
        return None;
    } else {
        lowered.as_str()
    };
    let handle = without_ns
        .trim_start_matches('@')
        .split('@')
        .next()
        .unwrap_or("")
        .trim();
    if handle.is_empty()
        || matches!(
            handle,
            "owner"
                | "local"
                | "store"
                | "human"
                | "user"
                | "anonymous"
                | "unknown"
                | "guest"
                | "nobody"
                | "root"
                | "flywheel"
        )
        || impromptu_core::state::validate_id("owner", handle).is_err()
    {
        return None;
    }
    Some(format!("human:{handle}"))
}

impl FlywheelSourceConfig {
    /// Generic stock single-user `feedback` (`store_channel`) source that auto-accepts the local
    /// instance owner's own feedback and routes to `impromptu` (zero hardcoded personal handles).
    pub fn stock_feedback() -> Self {
        Self {
            id: DEFAULT_FEEDBACK_SOURCE_ID.to_string(),
            label: Some("Feedback".to_string()),
            kind: Some(SOURCE_KIND_STORE_CHANNEL.to_string()),
            channel: Some(crate::channel::FLYWHEEL_CHANNEL.to_string()),
            triage: TriageModeKind::TrustedOwners,
            executor: Some(DEFAULT_IMPROMPTU_EXECUTOR_ID.to_string()),
            public_safe: false,
            ..Self::default()
        }
    }

    /// Generic stock `feature_map` source reading `specs/feature-map.toml` with fail-closed
    /// `manual` triage routing to `impromptu`.
    pub fn stock_feature_map() -> Self {
        Self {
            id: crate::feature_map::DEFAULT_FEATURE_MAP_SOURCE_ID.to_string(),
            label: Some("Feature Map".to_string()),
            kind: Some(SOURCE_KIND_FEATURE_MAP.to_string()),
            manifest_path: Some(crate::feature_map::DEFAULT_FEATURE_MAP_MANIFEST.to_string()),
            triage: TriageModeKind::Manual,
            executor: Some(DEFAULT_IMPROMPTU_EXECUTOR_ID.to_string()),
            public_safe: true,
            ..Self::default()
        }
    }

    pub fn effective_kind(&self) -> &str {
        self.kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(SOURCE_KIND_STORE_CHANNEL)
    }

    pub fn is_self_source(&self) -> bool {
        self.effective_kind().eq_ignore_ascii_case(SOURCE_KIND_SELF)
    }

    pub fn display_label(&self) -> String {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.id.trim().to_string())
    }

    /// Resolves effective trusted owner principals for `store_channel` owner-scoped auto-accept
    /// (`triage = "trusted_owners"` or `"auto"`).
    ///
    /// On `store_channel` sources, omitting `trusted_authors` enables owner-scoped auto-accept for
    /// `human:owner` plus any configured/authenticated `instance_owner` principal (`[ui].user_name`
    /// or authenticated local owner identity), with zero hardcoded handles. When `trusted_authors`
    /// explicitly includes `human:owner`, `instance_owner` is also included; explicit non-owner
    /// allowlists (e.g. `["alice"]`) are preserved verbatim. Non-`store_channel` sources never
    /// synthesize implicit trusted authors.
    pub fn effective_trusted_authors(&self, instance_owner: Option<&str>) -> Vec<String> {
        self.effective_trusted_authors_with_mode(instance_owner, false)
    }

    /// Mode-aware variant of [`Self::effective_trusted_authors`]: on `MultiUser` Stores, never
    /// synthesizes an implicit `DEFAULT_HUMAN_PRINCIPAL` (`"human:owner"`) fallback.
    pub fn effective_trusted_authors_with_mode(
        &self,
        instance_owner: Option<&str>,
        multi_user: bool,
    ) -> Vec<String> {
        let is_store_ch = self
            .effective_kind()
            .eq_ignore_ascii_case(SOURCE_KIND_STORE_CHANNEL);
        if !is_store_ch
            || !matches!(
                self.triage,
                TriageModeKind::TrustedOwners | TriageModeKind::Auto
            )
        {
            return self.trusted_authors.clone();
        }
        let mut out = if self.trusted_authors.is_empty() {
            if multi_user {
                normalize_instance_owner_principal(instance_owner).into_iter().collect()
            } else {
                vec![DEFAULT_HUMAN_PRINCIPAL.to_string()]
            }
        } else {
            self.trusted_authors.clone()
        };
        let includes_default_owner = !multi_user
            && out
                .iter()
                .any(|a| crate::triage::normalize_author(a) == "owner");
        if includes_default_owner {
            if let Some(owner_principal) = normalize_instance_owner_principal(instance_owner) {
                let norm = crate::triage::normalize_author(&owner_principal);
                if !out.iter().any(|a| crate::triage::normalize_author(a) == norm) {
                    out.push(owner_principal);
                }
            }
        }
        out
    }

    pub fn triage_mode(&self) -> TriageMode {
        self.triage_mode_for_owner(None)
    }

    pub fn triage_mode_for_owner(&self, instance_owner: Option<&str>) -> TriageMode {
        match self.triage {
            TriageModeKind::Manual => TriageMode::Manual,
            TriageModeKind::TrustedOwners => TriageMode::TrustedOwners {
                trusted_authors: self.effective_trusted_authors(instance_owner),
            },
            TriageModeKind::Auto => TriageMode::Auto,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let id = sanitize_slug("flywheel.sources[].id", &self.id)?;
        let kind = self.effective_kind().to_ascii_lowercase();
        match kind.as_str() {
            SOURCE_KIND_STORE_CHANNEL | "external" => {}
            SOURCE_KIND_SELF => {
                if self.triage == TriageModeKind::TrustedOwners {
                    return Err(format!(
                        "invalid flywheel.sources['{id}']: kind 'self' supports triage 'manual' or 'auto' (not 'trusted_owners')"
                    ));
                }
            }
            SOURCE_KIND_FEATURE_MAP => {
                if self.triage == TriageModeKind::TrustedOwners {
                    return Err(format!(
                        "invalid flywheel.sources['{id}']: kind 'feature_map' supports triage 'manual' or 'auto' (not 'trusted_owners')"
                    ));
                }
                if self.repo_root.as_deref().is_some_and(|p| p.trim().is_empty()) {
                    return Err(format!(
                        "invalid flywheel.sources['{id}'].repo_root: must not be empty"
                    ));
                }
                if self
                    .manifest_path
                    .as_deref()
                    .is_some_and(|p| p.trim().is_empty())
                {
                    return Err(format!(
                        "invalid flywheel.sources['{id}'].manifest_path: must not be empty"
                    ));
                }
                if self.overlay_paths.iter().any(|p| p.trim().is_empty()) {
                    return Err(format!(
                        "invalid flywheel.sources['{id}'].overlay_paths: entries must not be empty"
                    ));
                }
            }
            "github_issues" | "github_prs" => {
                if self
                    .repo
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty)
                {
                    return Err(format!(
                        "invalid flywheel.sources['{id}']: kind '{kind}' requires a non-empty repo ('owner/repo')"
                    ));
                }
            }
            "command" => {
                if self.command.as_ref().is_none_or(Vec::is_empty) {
                    return Err(format!(
                        "invalid flywheel.sources['{id}']: kind 'command' requires a non-empty command argv"
                    ));
                }
            }
            other => {
                return Err(format!(
                    "invalid flywheel.sources['{id}'].kind '{other}': expected store_channel, self, feature_map, github_issues, github_prs, command, or external"
                ));
            }
        }
        if self.triage == TriageModeKind::TrustedOwners {
            let allow_implicit_owner =
                kind == SOURCE_KIND_STORE_CHANNEL && self.trusted_authors.is_empty();
            if !allow_implicit_owner
                && !self
                    .trusted_authors
                    .iter()
                    .any(|a| crate::triage::is_valid_trusted_author_entry(a))
            {
                return Err(format!(
                    "invalid flywheel.sources['{id}']: triage = 'trusted_owners' requires a non-empty trusted_authors list"
                ));
            }
        }
        if let Some(ref exec) = self.executor {
            sanitize_slug(&format!("flywheel.sources['{id}'].executor"), exec)?;
        }
        if self.poll_interval_secs == 0 {
            return Err(format!(
                "invalid flywheel.sources['{id}'].poll_interval_secs: must be >= 1"
            ));
        }
        validate_opt_cmd(
            &format!("flywheel.sources['{id}'].command"),
            self.command.as_ref(),
        )?;
        validate_opt_http_url(
            &format!("flywheel.sources['{id}'].github_api_base"),
            self.github_api_base.as_deref(),
        )?;
        Ok(())
    }
}

/// Kind of a configured `[[flywheel.health.suites]]` check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthSuiteKind {
    #[default]
    Static,
    Semantic,
    Runtime,
}

impl HealthSuiteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Semantic => "semantic",
            Self::Runtime => "runtime",
        }
    }
}

/// Gate semantics applied when a health suite reports violations or a ratchet regression.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthGateMode {
    Blocking,
    #[default]
    Triage,
    Advisory,
}

impl HealthGateMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocking => "blocking",
            Self::Triage => "triage",
            Self::Advisory => "advisory",
        }
    }
}

/// Repo-generic health suite specification (`[[flywheel.health.suites]]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HealthSuiteConfig {
    pub id: String,
    pub label: Option<String>,
    /// Optional concise plain-English description of what this suite checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub kind: HealthSuiteKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub check_cmd: Vec<String>,
    /// Optional `HealthReport.suite_id` emitted on `check_cmd` stdout when it differs from `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_suite_id: Option<String>,
    pub ratchet_file: Option<String>,
    pub gate: HealthGateMode,
    pub schedule_cron: Option<String>,
    #[serde(default)]
    pub trigger_paths: Vec<String>,
    pub timeout_secs: Option<u64>,
    pub working_dir: Option<String>,
}

impl Default for HealthSuiteConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: None,
            description: None,
            kind: HealthSuiteKind::Static,
            enabled: true,
            check_cmd: Vec::new(),
            report_suite_id: None,
            ratchet_file: None,
            gate: HealthGateMode::Triage,
            schedule_cron: None,
            trigger_paths: Vec::new(),
            timeout_secs: None,
            working_dir: None,
        }
    }
}

impl HealthSuiteConfig {
    pub fn display_label(&self) -> &str {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.id.as_str())
    }

    pub fn display_description(&self) -> Option<&str> {
        self.description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn validate(&self) -> Result<(), String> {
        let id = sanitize_slug("flywheel.health.suites[].id", &self.id)?;
        if self.check_cmd.is_empty() {
            return Err(format!(
                "invalid flywheel.health.suites['{id}'].check_cmd: must be non-empty"
            ));
        }
        validate_opt_cmd(
            &format!("flywheel.health.suites['{id}'].check_cmd"),
            Some(&self.check_cmd),
        )?;
        if let Some(cmd) = crate::health::builtin_health_cmd_name(&self.check_cmd) {
            if cmd == crate::ecosystem_audit::BUILTIN_ECOSYSTEM_AUDIT_CMD
                && self.gate != HealthGateMode::Advisory
            {
                return Err(format!(
                    "invalid flywheel.health.suites['{id}'].gate: {cmd} ingests untrusted external data and must use gate = 'advisory' (got '{}')",
                    self.gate.as_str()
                ));
            }
            if cmd == crate::feature_map::BUILTIN_FEATURE_MAP_AUDIT_CMD
                && self.gate != HealthGateMode::Advisory
            {
                return Err(format!(
                    "invalid flywheel.health.suites['{id}'].gate: {cmd} must use gate = 'advisory' (got '{}'); configure a kind = 'feature_map' source in [[flywheel.sources]] for triage bindings",
                    self.gate.as_str()
                ));
            }
            if self.gate == HealthGateMode::Blocking {
                return Err(format!(
                    "invalid flywheel.health.suites['{id}'].gate: {cmd} is a background-only suite and cannot use gate = 'blocking' (use 'triage' or 'advisory')"
                ));
            }
            crate::health::validate_builtin_health_args(cmd, id, &self.check_cmd[1..])
                .map_err(|e| format!("invalid flywheel.health.suites['{id}'].check_cmd: {e}"))?;
        }
        if let Some(ref rf) = self.ratchet_file {
            if rf.trim().is_empty() {
                return Err(format!(
                    "invalid flywheel.health.suites['{id}'].ratchet_file: must not be empty"
                ));
            }
        }
        if let Some(ref rsid) = self.report_suite_id {
            if rsid.trim().is_empty() {
                return Err(format!(
                    "invalid flywheel.health.suites['{id}'].report_suite_id: must not be empty"
                ));
            }
        }
        if let Some(ref cron) = self.schedule_cron {
            crate::health::validate_cron_expr(cron).map_err(|e| {
                format!("invalid flywheel.health.suites['{id}'].schedule_cron: {e}")
            })?;
        }
        for (idx, pat) in self.trigger_paths.iter().enumerate() {
            let trimmed = pat.trim();
            if trimmed.is_empty() {
                return Err(format!(
                    "invalid flywheel.health.suites['{id}'].trigger_paths[{idx}]: must not be empty"
                ));
            }
            globset::Glob::new(trimmed).map_err(|e| {
                format!("invalid flywheel.health.suites['{id}'].trigger_paths[{idx}] '{trimmed}': {e}")
            })?;
        }
        if self.timeout_secs == Some(0) {
            return Err(format!(
                "invalid flywheel.health.suites['{id}'].timeout_secs: must be >= 1"
            ));
        }
        if let Some(ref wd) = self.working_dir {
            if wd.trim().is_empty() {
                return Err(format!(
                    "invalid flywheel.health.suites['{id}'].working_dir: must not be empty"
                ));
            }
        }
        Ok(())
    }
}

fn default_health_ratchet_warn_pct() -> u8 {
    DEFAULT_HEALTH_RATCHET_WARN_PCT
}

fn default_health_history_limit() -> usize {
    DEFAULT_HEALTH_HISTORY_LIMIT
}

/// Top-level `[flywheel.health]` configuration controlling suites, ratchets, and triage emission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HealthConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_health_ratchet_warn_pct")]
    pub ratchet_warn_pct: u8,
    #[serde(default = "default_health_history_limit")]
    pub history_limit: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suites: Vec<HealthSuiteConfig>,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            ratchet_warn_pct: DEFAULT_HEALTH_RATCHET_WARN_PCT,
            history_limit: DEFAULT_HEALTH_HISTORY_LIMIT,
            suites: Vec::new(),
        }
    }
}

impl HealthConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.ratchet_warn_pct == 0 || self.ratchet_warn_pct > 100 {
            return Err(
                "invalid flywheel.health.ratchet_warn_pct: must be in 1..=100".to_string(),
            );
        }
        if self.history_limit == 0 || self.history_limit > 500 {
            return Err(
                "invalid flywheel.health.history_limit: must be in 1..=500".to_string(),
            );
        }
        let mut seen = HashSet::new();
        for suite in &self.suites {
            suite.validate()?;
            let key = suite.id.trim().to_ascii_lowercase();
            if !seen.insert(key) {
                return Err(format!("duplicate flywheel.health.suites id '{}'", suite.id));
            }
        }
        Ok(())
    }
}

fn default_shift_left_min_occurrences() -> usize {
    DEFAULT_SHIFT_LEFT_MIN_OCCURRENCES
}

fn default_shift_left_window_ms() -> i64 {
    DEFAULT_SHIFT_LEFT_WINDOW_MS
}

fn default_shift_left_cooldown_ms() -> i64 {
    DEFAULT_SHIFT_LEFT_COOLDOWN_MS
}

/// `[flywheel.shift_left]` configuration for recurring defect & incident verifier-ratchet proposals.
///
/// Opt-in (`enabled = false` by default) and strictly gated on an enabled `kind = "self"` entry in
/// `[[plugins.flywheel.sources]]` so legacy `[flywheel.shift_left]` sections deserialize cleanly
/// without emitting unsolicited triage items or tasks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ShiftLeftConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Legacy proposal triage field (defaults to `manual`), retained for config compatibility;
    /// effective intake triage (`manual` or `auto`) is governed by the active `kind = "self"` source.
    #[serde(default)]
    pub triage: TriageModeKind,
    #[serde(default = "default_shift_left_min_occurrences")]
    pub min_occurrences: usize,
    #[serde(default = "default_shift_left_window_ms")]
    pub window_ms: i64,
    #[serde(default = "default_shift_left_cooldown_ms")]
    pub cooldown_ms: i64,
}

impl Default for ShiftLeftConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            triage: TriageModeKind::Manual,
            min_occurrences: DEFAULT_SHIFT_LEFT_MIN_OCCURRENCES,
            window_ms: DEFAULT_SHIFT_LEFT_WINDOW_MS,
            cooldown_ms: DEFAULT_SHIFT_LEFT_COOLDOWN_MS,
        }
    }
}

impl ShiftLeftConfig {
    pub fn triage_mode(&self) -> TriageMode {
        match self.triage {
            TriageModeKind::Manual | TriageModeKind::TrustedOwners => TriageMode::Manual,
            TriageModeKind::Auto => TriageMode::Auto,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.min_occurrences < 2 {
            return Err("invalid flywheel.shift_left.min_occurrences: must be >= 2".to_string());
        }
        if self.window_ms <= 0 {
            return Err("invalid flywheel.shift_left.window_ms: must be >= 1".to_string());
        }
        if self.cooldown_ms < 0 {
            return Err("invalid flywheel.shift_left.cooldown_ms: must be >= 0".to_string());
        }
        Ok(())
    }
}

/// Top-level `[flywheel]` configuration (leaf-mergeable across `[[stack]]` layers).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct FlywheelConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub show_in_chat: bool,
    #[serde(default)]
    pub pure_store: bool,
    #[serde(default = "default_true")]
    pub require_submitted_on_done: bool,
    pub require_dev_gate: Option<bool>,
    #[serde(default = "default_required_approvals")]
    pub default_required_approvals: u32,
    #[serde(default)]
    pub scope_channels: Vec<String>,
    #[serde(default)]
    pub scope_repos: Vec<String>,
    #[serde(default)]
    pub scope_tags: Vec<String>,
    pub workspace: WorkspaceFlywheelConfig,
    pub verify: VerifyConfig,
    pub landing: LandingConfig,
    pub promotion: PromotionConfig,
    pub cleanup: CleanupConfig,
    pub media: crate::media_rpc::MediaConfig,
    pub health: HealthConfig,
    pub shift_left: ShiftLeftConfig,
    #[serde(
        default,
        skip_serializing_if = "crate::ecosystem_audit::EcosystemAuditConfig::is_default"
    )]
    pub ecosystem_audit: crate::ecosystem_audit::EcosystemAuditConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub executors: Vec<FlywheelExecutorConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<FlywheelSourceConfig>,
    /// Optional authenticated/configured local instance owner principal (`human:<id>`) resolved
    /// from config/session context for owner-scoped `store_channel` feedback (never hardcoded).
    #[serde(skip)]
    pub instance_owner: Option<String>,
}

impl Default for FlywheelConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            show_in_chat: true,
            pure_store: false,
            require_submitted_on_done: true,
            require_dev_gate: None,
            default_required_approvals: DEFAULT_REQUIRED_APPROVALS,
            scope_channels: Vec::new(),
            scope_repos: Vec::new(),
            scope_tags: Vec::new(),
            workspace: WorkspaceFlywheelConfig::default(),
            verify: VerifyConfig::default(),
            landing: LandingConfig::default(),
            promotion: PromotionConfig::default(),
            cleanup: CleanupConfig::default(),
            media: crate::media_rpc::MediaConfig::default(),
            health: HealthConfig::default(),
            shift_left: ShiftLeftConfig::default(),
            ecosystem_audit: crate::ecosystem_audit::EcosystemAuditConfig::default(),
            executors: Vec::new(),
            sources: Vec::new(),
            instance_owner: None,
        }
    }
}

#[derive(Clone, Debug)]
struct MergedIdEntry {
    obj: Map<String, Value>,
    stack_layer: Option<String>,
    shadowed_layers: Vec<String>,
}

fn merge_id_keyed_array(
    acc: &mut Vec<(String, MergedIdEntry)>,
    index: &mut HashMap<String, usize>,
    field: &str,
    layer_label: Option<&str>,
    raw_arr: &Value,
) -> Result<(), String> {
    let arr = raw_arr.as_array().ok_or_else(|| {
        match layer_label {
            Some(lbl) => format!("invalid flywheel.{field} in stack layer '{lbl}': expected an array"),
            None => format!("invalid flywheel.{field}: expected an array"),
        }
    })?;
    let mut seen_in_layer = HashSet::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or_else(|| match layer_label {
            Some(lbl) => {
                format!("invalid flywheel.{field}[] in stack layer '{lbl}': expected a table/object")
            }
            None => format!("invalid flywheel.{field}[]: expected a table/object"),
        })?;
        let raw_id = obj.get("id").and_then(Value::as_str).unwrap_or("");
        let clean_id = sanitize_slug(&format!("flywheel.{field}[].id"), raw_id)?;
        let key = clean_id.to_ascii_lowercase();
        if !seen_in_layer.insert(key.clone()) {
            return Err(match layer_label {
                Some(lbl) => format!(
                    "duplicate flywheel.{field} id '{clean_id}' in stack layer '{lbl}'"
                ),
                None => format!("duplicate flywheel.{field} id '{clean_id}'"),
            });
        }
        if let Some(&pos) = index.get(&key) {
            let entry = &mut acc[pos].1;
            let mut base_val = Value::Object(std::mem::take(&mut entry.obj));
            merge_config_leaf_keys(&mut base_val, &Value::Object(obj.clone()));
            if let Value::Object(next_obj) = base_val {
                entry.obj = next_obj;
            }
            if let Some(lbl) = layer_label.filter(|s| !s.is_empty()) {
                if let Some(prev) = entry.stack_layer.as_deref() {
                    if prev != lbl && !entry.shadowed_layers.iter().any(|s| s == prev) {
                        entry.shadowed_layers.push(prev.to_string());
                    }
                }
                entry.stack_layer = Some(lbl.to_string());
            }
        } else {
            let pos = acc.len();
            index.insert(key.clone(), pos);
            acc.push((
                key,
                MergedIdEntry {
                    obj: obj.clone(),
                    stack_layer: layer_label
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    shadowed_layers: Vec::new(),
                },
            ));
        }
    }
    Ok(())
}

/// Ordered `(stack_layer_label, config_toml_path)` pairs and watched `config.toml` paths.
pub type ResolvedStackLayerPaths = (Vec<(String, PathBuf)>, Vec<PathBuf>);

/// Ordered `(optional_stack_layer_label, overlay_json)` slices and optional `[ui].human_user`.
pub type ExtractedFlywheelLayers = (Vec<(Option<String>, Value)>, Option<String>);

/// Resolves ordered `[[stack]]` entries and watched `config.toml` paths for `cfg_path`
/// (`[[stack]]` `<layer>/config.toml` bottom -> top, followed by `cfg_path` itself).
pub fn resolve_stack_layer_config_paths(
    cfg_path: &Path,
    env_selector: Option<&str>,
) -> Result<ResolvedStackLayerPaths, String> {
    let root = try_load_config_value(cfg_path)
        .map_err(|e| format!("invalid config in '{}': {e}", cfg_path.display()))?;
    let declared = parse_stack_entries(&root, cfg_path.parent())?;
    let entries = if !declared.is_empty()
        || env_selector.map(str::trim).is_some_and(|s| !s.is_empty())
    {
        resolve_bootstrap_stack(env_selector, &declared)?
    } else {
        Vec::new()
    };
    let root_canon = std::fs::canonicalize(cfg_path).unwrap_or_else(|_| cfg_path.to_path_buf());
    let mut layer_files = Vec::new();
    let mut watch_paths = Vec::with_capacity(entries.len() + 1);
    for entry in entries {
        let Some(dir) = entry.path else { continue };
        let layer_cfg = dir.join("config.toml");
        if layer_cfg.is_file() {
            let lc = std::fs::canonicalize(&layer_cfg).unwrap_or_else(|_| layer_cfg.clone());
            if lc == root_canon {
                continue;
            }
            watch_paths.push(layer_cfg.clone());
            layer_files.push((entry.label, layer_cfg));
        } else {
            watch_paths.push(layer_cfg);
        }
    }
    watch_paths.push(cfg_path.to_path_buf());
    Ok((layer_files, watch_paths))
}

/// Extracts ordered `[flywheel]` / `[plugins.flywheel]` overlay objects + updated enabled bit
/// and optional `[ui].user_name` from a single parsed root `config.toml` object.
pub fn extract_flywheel_layers_from_root(
    root: &Value,
    source_path: &Path,
    label: &str,
    scope: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
    inherited_enabled: &mut bool,
) -> Result<ExtractedFlywheelLayers, String> {
    let Some(root_obj) = root.as_object() else {
        if root.is_null() {
            return Ok((Vec::new(), None));
        }
        return Err(format!(
            "invalid config in '{}': expected a root table/object",
            source_path.display()
        ));
    };
    let ui_owner = root_obj
        .get("ui")
        .and_then(|u| u.get("user_name").or_else(|| u.get("human_user")))
        .and_then(Value::as_str)
        .and_then(|s| normalize_instance_owner_principal(Some(s)));
    let mut out: Vec<(Option<String>, Value)> = Vec::new();
    let mut legacy_enabled = *inherited_enabled;
    let mut has_legacy_enabled = false;
    if let Some(sec) = root_obj.get("flywheel").filter(|v| !v.is_null()) {
        let sec_obj = sec.as_object().ok_or_else(|| {
            format!(
                "invalid [flywheel] config in '{}': expected a table/object",
                source_path.display()
            )
        })?;
        if let Some(en) = sec_obj.get("enabled") {
            legacy_enabled = en.as_bool().ok_or_else(|| {
                format!(
                    "invalid [flywheel].enabled in '{}': expected boolean",
                    source_path.display()
                )
            })?;
            has_legacy_enabled = true;
        }
        if !sec_obj.is_empty() {
            out.push((Some(label.to_string()), sec.clone()));
        }
    }
    let has_plugins_mention = has_legacy_enabled
        || root_obj.contains_key("roles")
        || root_obj.contains_key("stores")
        || root_obj
            .get("plugins")
            .and_then(Value::as_object)
            .is_some_and(|p| p.contains_key("flywheel") || p.contains_key("disabled"));
    let pf_entry = resolve_named_plugin_group(
        Some(root_obj),
        scope,
        "flywheel",
        legacy_enabled,
        role,
        store_alias,
    )
    .map_err(|e| {
        format!(
            "invalid [plugins.flywheel] config in '{}': {e}",
            source_path.display()
        )
    })?;
    if !pf_entry.config.is_null() {
        let pf_obj = pf_entry.config.as_object().ok_or_else(|| {
            format!(
                "invalid [plugins.flywheel] config in '{}': expected a table/object",
                source_path.display()
            )
        })?;
        if !pf_obj.is_empty() {
            out.push((Some(label.to_string()), pf_entry.config));
        }
    }
    *inherited_enabled = pf_entry.enabled;
    if has_plugins_mention {
        out.push((None, serde_json::json!({ "enabled": pf_entry.enabled })));
    }
    Ok((out, ui_owner))
}

impl FlywheelConfig {
    /// Generic stock single-user configuration: `feedback` (`store_channel`, owner-scoped
    /// auto-accept) -> `impromptu` executor, scoped to `imp::flywheel`, with zero GitHub sources
    /// and zero unsolicited self-generated work.
    pub fn stock_single_user() -> Self {
        Self {
            scope_channels: vec![crate::channel::FLYWHEEL_CHANNEL.to_string()],
            executors: vec![FlywheelExecutorConfig::stock_impromptu()],
            sources: vec![FlywheelSourceConfig::stock_feedback()],
            ..Self::default()
        }
    }

    /// Attaches an authenticated/configured local instance owner principal for owner-scoped
    /// `store_channel` feedback evaluation.
    pub fn with_instance_owner(mut self, owner: Option<&str>) -> Self {
        self.instance_owner = normalize_instance_owner_principal(owner);
        self
    }

    /// Parses a single `[flywheel]` JSON/TOML value over [`Self::default`] via leaf-key merging.
    pub fn from_value(v: &Value) -> Result<Self, String> {
        if v.is_null() {
            return Ok(Self::default());
        }
        Self::from_merged_layers(&[v])
    }

    /// Merges ordered `[flywheel]` config layers (base -> downstream overlay -> user) using
    /// [`merge_config_leaf_keys`] for scalar/table leaves and normalized-`id` leaf merging for
    /// `sources` and `executors` (honoring `enabled = false` tombstones and rejecting intra-layer
    /// duplicate `id`s and dangling `source.executor` references).
    pub fn from_merged_layers(layers: &[&Value]) -> Result<Self, String> {
        let unlabeled: Vec<(Option<&str>, &Value)> =
            layers.iter().map(|v| (None, *v)).collect();
        Self::from_optional_labeled_layers(&unlabeled)
    }

    /// Merges ordered `(stack_layer_label, layer_value)` `[plugins.flywheel]` overlays bottom ->
    /// top, recording each resolved source/executor's winning `stack_layer` and `shadowed_layers`.
    pub fn from_labeled_layers(layers: &[(&str, &Value)]) -> Result<Self, String> {
        let wrapped: Vec<(Option<&str>, &Value)> =
            layers.iter().map(|(l, v)| (Some(*l), *v)).collect();
        Self::from_optional_labeled_layers(&wrapped)
    }

    pub(crate) fn from_optional_labeled_layers(
        layers: &[(Option<&str>, &Value)],
    ) -> Result<Self, String> {
        let mut merged = serde_json::to_value(Self::default())
            .map_err(|e| format!("serialize flywheel defaults: {e}"))?;
        let mut exec_acc: Vec<(String, MergedIdEntry)> = Vec::new();
        let mut exec_idx: HashMap<String, usize> = HashMap::new();
        let mut src_acc: Vec<(String, MergedIdEntry)> = Vec::new();
        let mut src_idx: HashMap<String, usize> = HashMap::new();
        let mut eco_src_acc: Vec<(String, MergedIdEntry)> = Vec::new();
        let mut eco_src_idx: HashMap<String, usize> = HashMap::new();
        let mut sl_explicit: Option<bool> = None;

        for &(label, layer) in layers {
            if layer.is_null() {
                continue;
            }
            let obj = layer
                .as_object()
                .ok_or_else(|| "invalid [flywheel] config: expected a table/object".to_string())?;
            if let Some(sl_en) = obj
                .get("shift_left")
                .and_then(Value::as_object)
                .and_then(|sl| sl.get("enabled"))
                .and_then(Value::as_bool)
            {
                sl_explicit = Some(sl_en);
            }
            if let Some(raw_execs) = obj.get("executors") {
                merge_id_keyed_array(&mut exec_acc, &mut exec_idx, "executors", label, raw_execs)?;
            }
            if let Some(raw_srcs) = obj.get("sources") {
                merge_id_keyed_array(&mut src_acc, &mut src_idx, "sources", label, raw_srcs)?;
            }
            let has_eco_srcs = if let Some(raw_eco_srcs) = obj
                .get("ecosystem_audit")
                .and_then(Value::as_object)
                .and_then(|eco| eco.get("sources"))
            {
                merge_id_keyed_array(
                    &mut eco_src_acc,
                    &mut eco_src_idx,
                    "ecosystem_audit.sources",
                    label,
                    raw_eco_srcs,
                )?;
                true
            } else {
                false
            };
            if obj.contains_key("executors") || obj.contains_key("sources") || has_eco_srcs {
                let mut rest = obj.clone();
                rest.remove("executors");
                rest.remove("sources");
                if has_eco_srcs {
                    if let Some(eco_obj) =
                        rest.get_mut("ecosystem_audit").and_then(Value::as_object_mut)
                    {
                        eco_obj.remove("sources");
                    }
                }
                merge_config_leaf_keys(&mut merged, &Value::Object(rest));
            } else {
                merge_config_leaf_keys(&mut merged, layer);
            }
        }
        if let Some(m) = merged.as_object_mut() {
            if !exec_acc.is_empty() {
                m.insert(
                    "executors".to_string(),
                    Value::Array(
                        exec_acc
                            .iter()
                            .map(|(_, e)| Value::Object(e.obj.clone()))
                            .collect(),
                    ),
                );
            }
            if !src_acc.is_empty() {
                m.insert(
                    "sources".to_string(),
                    Value::Array(
                        src_acc
                            .iter()
                            .map(|(_, s)| Value::Object(s.obj.clone()))
                            .collect(),
                    ),
                );
            }
            if !eco_src_acc.is_empty() {
                let eco_entry = m
                    .entry("ecosystem_audit".to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(eco_obj) = eco_entry.as_object_mut() {
                    eco_obj.insert(
                        "sources".to_string(),
                        Value::Array(
                            eco_src_acc
                                .iter()
                                .map(|(_, s)| Value::Object(s.obj.clone()))
                                .collect(),
                        ),
                    );
                }
            }
        }
        let mut cfg: Self = serde_json::from_value(merged)
            .map_err(|e| format!("invalid [flywheel] config: {e}"))?;
        for (exec, (_, entry)) in cfg.executors.iter_mut().zip(exec_acc) {
            exec.stack_layer = entry.stack_layer;
            exec.shadowed_layers = entry.shadowed_layers;
        }
        for (src, (_, entry)) in cfg.sources.iter_mut().zip(src_acc) {
            src.stack_layer = entry.stack_layer;
            src.shadowed_layers = entry.shadowed_layers;
        }
        cfg.validate()?;
        if sl_explicit.is_none() && cfg.active_self_source().is_some() {
            cfg.shift_left.enabled = true;
        }
        Ok(cfg)
    }

    /// Loads and resolves `[plugins.flywheel]` across `[[stack]]` `<layer>/config.toml` layers
    /// (bottom -> top) followed by root `cfg_path`, preserving per-source and per-executor
    /// `stack_layer` / `shadowed_layers` provenance.
    pub fn from_config_path_with_stack(
        cfg_path: &Path,
        env_selector: Option<&str>,
    ) -> Result<Self, String> {
        let (stack_files, _) = resolve_stack_layer_config_paths(cfg_path, env_selector)?;
        let mut layers: Vec<(Option<String>, Value)> = Vec::new();
        let mut owner: Option<String> = None;
        let mut inherited_enabled = false;
        for (label, layer_path) in stack_files {
            let layer_root = try_load_config_value(&layer_path).map_err(|e| {
                format!(
                    "invalid [plugins.flywheel] config in stack layer '{label}' ('{}'): {e}",
                    layer_path.display()
                )
            })?;
            let (extracted, layer_owner) = extract_flywheel_layers_from_root(
                &layer_root,
                &layer_path,
                &label,
                "agent",
                None,
                None,
                &mut inherited_enabled,
            )?;
            if layer_owner.is_some() {
                owner = layer_owner;
            }
            layers.extend(extracted);
        }
        let root = try_load_config_value(cfg_path)
            .map_err(|e| format!("invalid [plugins.flywheel] config in '{}': {e}", cfg_path.display()))?;
        let (root_layers, root_owner) = extract_flywheel_layers_from_root(
            &root,
            cfg_path,
            ROOT_STACK_LAYER_LABEL,
            "agent",
            None,
            None,
            &mut inherited_enabled,
        )?;
        if root_owner.is_some() {
            owner = root_owner;
        }
        layers.extend(root_layers);
        layers.push((None, serde_json::json!({ "enabled": inherited_enabled })));
        let refs: Vec<(Option<&str>, &Value)> =
            layers.iter().map(|(l, v)| (l.as_deref(), v)).collect();
        let mut cfg = Self::from_optional_labeled_layers(&refs)?;
        cfg.instance_owner = owner;
        Ok(cfg)
    }

    /// Returns the active opt-in `kind = "self"` source governing automated health-suite triage
    /// emission and recurring shift-left defect/incident proposals, or `None` when absent/disabled.
    pub fn active_self_source(&self) -> Option<&FlywheelSourceConfig> {
        if !self.enabled {
            return None;
        }
        self.sources
            .iter()
            .find(|s| s.enabled && s.is_self_source() && self.resolve_source_executor(s).is_some())
    }

    /// Returns `true` iff recurring shift-left proposal intake is active: requires `enabled`, an
    /// active `kind = "self"` source routed to an enabled executor, and `shift_left.enabled`
    /// (automatically enabled during config parsing when an active `self` source is declared and
    /// `shift_left.enabled` is omitted; stays `false` when explicitly set to `false`).
    pub fn is_shift_left_intake_enabled(&self) -> bool {
        self.active_self_source().is_some() && self.shift_left.enabled
    }

    /// Returns the default enabled executor ID (`"impromptu"` when `self.executors` is empty, else
    /// the first enabled `impromptu` executor or first enabled executor).
    pub fn default_enabled_executor(&self) -> Option<&str> {
        if self.executors.is_empty() {
            return Some(DEFAULT_IMPROMPTU_EXECUTOR_ID);
        }
        self.executors
            .iter()
            .find(|e| {
                e.enabled
                    && (e.effective_kind().eq_ignore_ascii_case(DEFAULT_IMPROMPTU_EXECUTOR_ID)
                        || e.id.trim().eq_ignore_ascii_case(DEFAULT_IMPROMPTU_EXECUTOR_ID))
            })
            .or_else(|| self.executors.iter().find(|e| e.enabled))
            .map(|e| e.id.trim())
    }

    /// Resolves the effective enabled executor ID for `src`, or `None` if no enabled executor
    /// matches. When `self.executors` is empty, defaults to the built-in `"impromptu"` executor.
    pub fn resolve_source_executor<'a>(&'a self, src: &'a FlywheelSourceConfig) -> Option<&'a str> {
        if let Some(explicit) = src
            .executor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if self.executors.is_empty() {
                return explicit
                    .eq_ignore_ascii_case(DEFAULT_IMPROMPTU_EXECUTOR_ID)
                    .then_some(DEFAULT_IMPROMPTU_EXECUTOR_ID);
            }
            return self
                .executors
                .iter()
                .find(|e| e.enabled && e.id.trim().eq_ignore_ascii_case(explicit))
                .map(|e| e.id.trim());
        }
        self.default_enabled_executor()
    }

    /// Returns resolved `executors` descriptors including winning and shadowed `[[stack]]` labels.
    pub fn resolved_executors(&self) -> Vec<ResolvedExecutorSummary> {
        self.executors
            .iter()
            .map(|e| ResolvedExecutorSummary {
                id: e.id.trim().to_string(),
                label: e.display_label(),
                kind: e.effective_kind().to_ascii_lowercase(),
                enabled: e.enabled,
                stack_layer: e.stack_layer.clone(),
                shadowed_layers: e.shadowed_layers.clone(),
            })
            .collect()
    }

    /// Returns resolved `sources` descriptors including effective `kind`, `triage`, `executor`,
    /// `enabled`, and winning/shadowed `[[stack]]` labels.
    pub fn resolved_sources(&self) -> Vec<ResolvedSourceSummary> {
        self.sources
            .iter()
            .map(|s| {
                let exec = s
                    .executor
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .or_else(|| self.resolve_source_executor(s))
                    .unwrap_or(DEFAULT_IMPROMPTU_EXECUTOR_ID)
                    .to_string();
                ResolvedSourceSummary {
                    id: s.id.trim().to_string(),
                    label: s.display_label(),
                    kind: s.effective_kind().to_ascii_lowercase(),
                    triage: s.triage,
                    executor: exec,
                    enabled: s.enabled,
                    stack_layer: s.stack_layer.clone(),
                    shadowed_layers: s.shadowed_layers.clone(),
                }
            })
            .collect()
    }

    /// Effective `require_dev_gate` boolean: defaults to `true` when `promotion.dev_url` is set,
    /// and `false` in generic single-server mode.
    pub fn effective_require_dev_gate(&self) -> bool {
        self.require_dev_gate
            .unwrap_or(self.promotion.dev_url.is_some())
    }

    /// Returns `true` when the dev gate must be enforced on repo-code tasks.
    pub fn should_enforce_dev_gate(&self) -> bool {
        self.effective_require_dev_gate() && self.promotion.dev_url.is_some()
    }

    /// Returns `true` when `enabled` and at least one landing or promotion command is configured
    /// for the background [`crate::promote_train::PromoteTrain`] engine.
    pub fn has_promote_train_commands(&self) -> bool {
        self.enabled
            && (self.landing.submit_cmd.is_some()
                || self.promotion.has_promote_pipeline()
                || self.promotion.ui_fast_lane != UiFastLaneMode::Off
                || self.workspace.prewarm_pool_size > 0)
    }

    /// Returns `true` when `enabled` and at least one enabled source adapter is configured.
    pub fn has_source_pipeline_configs(&self) -> bool {
        self.enabled && self.sources.iter().any(|s| s.enabled)
    }

    /// Populates OSS-pure `sccache` + scoped `-p` (`tools/verify/compile.sh --changed-only`) and
    /// `tools/verify/test.sh --fast` defaults wherever `verify.{fast_cmd,test_cmd}` or
    /// `landing.pre_submit_verify_cmds` are unset.
    pub fn with_oss_verify_defaults(mut self) -> Self {
        if self.verify.fast_cmd.is_none() {
            self.verify.fast_cmd = Some(VerifyConfig::oss_default_fast_cmd());
        }
        if self.verify.test_cmd.is_none() {
            self.verify.test_cmd = Some(VerifyConfig::oss_default_test_cmd());
        }
        if self.landing.pre_submit_verify_cmds.is_empty() {
            self.landing.pre_submit_verify_cmds = LandingConfig::oss_default_pre_submit_verify_cmds();
        }
        self
    }

    /// Returns configured `[flywheel.health.suites]`, appending the canonical advisory-only
    /// `builtin:ecosystem_audit` suite when `ecosystem_audit.enabled` is `true` and no explicit
    /// `builtin:ecosystem_audit` (or `id = "ecosystem-audit"`) suite is already configured.
    pub fn effective_health_suites(&self) -> Vec<HealthSuiteConfig> {
        let mut suites = self.health.suites.clone();
        if self.ecosystem_audit.enabled
            && !suites.iter().any(|s| {
                s.id.trim()
                    .eq_ignore_ascii_case(crate::ecosystem_audit::ECOSYSTEM_AUDIT_SUITE_ID)
                    || crate::ecosystem_audit::is_builtin_ecosystem_audit_cmd(&s.check_cmd)
            })
        {
            suites.push(crate::ecosystem_audit::ecosystem_audit_suite_config());
        }
        suites
    }

    /// Returns `true` when `enabled`, `health.enabled`, and at least one enabled health suite
    /// (including auto-registered `ecosystem_audit`) is configured.
    pub fn has_health_suites_configured(&self) -> bool {
        self.enabled
            && self.health.enabled
            && self.effective_health_suites().iter().any(|s| s.enabled)
    }

    /// Returns `true` iff `self.enabled` is `true` AND the task belongs strictly to the configured
    /// flywheel workflow (`scope_channels`, `scope_repos`, or `scope_tags`).
    ///
    /// Non-flywheel tasks in the same Store (user coding on other repos, `cos` tasks, research/docs,
    /// or non-flywheel channels) ALWAYS return `false` and remain 100% untouched.
    pub fn is_task_in_scope(&self, tags: &[String], body: &Value) -> bool {
        if !self.enabled {
            return false;
        }
        if body.get("flywheel").and_then(Value::as_bool) == Some(false)
            || tags.iter().any(|t| {
                let low = t.trim().to_ascii_lowercase();
                low == "non_flywheel" || low == "!flywheel"
            })
        {
            return false;
        }

        let explicit_channel = tags
            .iter()
            .find_map(|t| {
                t.strip_prefix("channel:")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                body.get("channel")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });

        let mut explicit_repos: Vec<String> = Vec::new();
        for key in ["repo", "target_repo", "workspace_repo"] {
            if let Some(s) = body
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_repos.push(s.to_string());
            }
        }
        for t in tags {
            if let Some(r) = t
                .strip_prefix("repo:")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_repos.push(r.to_string());
            }
        }

        // If `scope_repos` is configured and the task explicitly names a repo, it MUST match.
        if !self.scope_repos.is_empty()
            && !explicit_repos.is_empty()
            && !explicit_repos
                .iter()
                .any(|r| repo_matches_scope_list(r, &self.scope_repos))
        {
            return false;
        }

        // Explicit channel check:
        // - When `scope_channels` is explicitly populated (e.g. `["imp::flywheel"]`), an explicit
        //   non-matching channel (except `main` when explicitly matched via `scope_repos` or
        //   `scope_tags`/`flywheel`) is out of scope.
        // - When `scope_channels` is empty (default), `imp::flywheel`, `main`, and untagged tasks
        //   stay eligible (unless excluded by `scope_repos` / `non_flywheel`), whereas any other
        //   named channel (such as `cos`, `ops`, `research`) is strictly out of scope.
        let channel_matches = explicit_channel.is_some_and(|ch| {
            if self.scope_channels.is_empty() {
                ch.eq_ignore_ascii_case("imp::flywheel") || ch.eq_ignore_ascii_case("main")
            } else {
                self.scope_channels
                    .iter()
                    .any(|sc| sc.eq_ignore_ascii_case(ch))
            }
        });
        if let Some(ch) = explicit_channel {
            if !channel_matches && !ch.eq_ignore_ascii_case("main") {
                return false;
            }
        }
        if channel_matches {
            return true;
        }
        if explicit_channel.is_none()
            && self.scope_channels.is_empty()
            && self.scope_repos.is_empty()
        {
            return true;
        }

        // Explicit `flywheel` marker or configured `scope_tags`.
        if body.get("flywheel").and_then(Value::as_bool) == Some(true)
            || tags.iter().any(|t| {
                let tr = t.trim();
                tr.eq_ignore_ascii_case("flywheel")
                    || self.scope_tags.iter().any(|st| st.eq_ignore_ascii_case(tr))
            })
        {
            return true;
        }

        // Explicit repo or `file_scopes` prefix match against `scope_repos`.
        if !self.scope_repos.is_empty() {
            if explicit_repos
                .iter()
                .any(|r| repo_matches_scope_list(r, &self.scope_repos))
            {
                return true;
            }
            for key in ["file_scopes", "paths", "scopes"] {
                if let Some(arr) = body.get(key).and_then(Value::as_array) {
                    if arr
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|p| path_matches_scope_list(p, &self.scope_repos))
                    {
                        return true;
                    }
                }
            }
        }

        false
    }

    /// Strictly validates all command arrays, URLs, roots, and scratch prefixes.
    pub fn validate(&self) -> Result<(), String> {
        if self.default_required_approvals > 10 {
            return Err("invalid flywheel.default_required_approvals: must be <= 10".to_string());
        }
        for (field, list) in [
            ("flywheel.scope_channels", &self.scope_channels),
            ("flywheel.scope_repos", &self.scope_repos),
            ("flywheel.scope_tags", &self.scope_tags),
        ] {
            for item in list {
                let tr = item.trim();
                if tr.is_empty() || item.contains('\0') {
                    return Err(format!("invalid {field} entry '{item}': must be non-empty"));
                }
            }
        }
        if let Some(ref root) = self.workspace.root {
            validate_safe_root_path("flywheel.workspace.root", root)?;
        }
        validate_opt_cmd(
            "flywheel.workspace.create_cmd",
            self.workspace.create_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.workspace.status_cmd",
            self.workspace.status_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.workspace.sync_cmd",
            self.workspace.sync_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.workspace.remove_cmd",
            self.workspace.remove_cmd.as_ref(),
        )?;
        if let Some(ref prewarm_root) = self.workspace.prewarm_root {
            validate_safe_root_path("flywheel.workspace.prewarm_root", prewarm_root)?;
            if let Some(ref int_root) = self.landing.integration_workspace_root {
                if paths_alias_or_nest(prewarm_root, int_root) {
                    return Err(format!(
                        "invalid flywheel.workspace.prewarm_root '{prewarm_root}': must not alias or nest inside flywheel.landing.integration_workspace_root '{int_root}'"
                    ));
                }
            }
            if let Some(ref prom_root) = self.promotion.workspace_root {
                if paths_alias_or_nest(prewarm_root, prom_root) {
                    return Err(format!(
                        "invalid flywheel.workspace.prewarm_root '{prewarm_root}': must not alias or nest inside flywheel.promotion.workspace_root '{prom_root}'"
                    ));
                }
            }
        }
        if self.workspace.prewarm_pool_size > crate::prewarm::MAX_PREWARM_POOL_SIZE {
            return Err(format!(
                "invalid flywheel.workspace.prewarm_pool_size: must be in 0..={}",
                crate::prewarm::MAX_PREWARM_POOL_SIZE
            ));
        }
        if self.workspace.prewarm_ttl_secs == 0 {
            return Err("invalid flywheel.workspace.prewarm_ttl_secs: must be >= 1".to_string());
        }
        validate_opt_cmd("flywheel.verify.fast_cmd", self.verify.fast_cmd.as_ref())?;
        validate_opt_cmd("flywheel.verify.test_cmd", self.verify.test_cmd.as_ref())?;
        if let Some(ref cache_dir) = self.verify.receipt_cache_dir {
            validate_safe_root_path("flywheel.verify.receipt_cache_dir", cache_dir)?;
            for (label, other) in [
                ("flywheel.workspace.root", self.workspace.root.as_deref()),
                (
                    "flywheel.workspace.prewarm_root",
                    self.workspace.prewarm_root.as_deref(),
                ),
                (
                    "flywheel.landing.integration_workspace_root",
                    self.landing.integration_workspace_root.as_deref(),
                ),
                (
                    "flywheel.promotion.workspace_root",
                    self.promotion.workspace_root.as_deref(),
                ),
            ] {
                if let Some(root) = other {
                    if paths_alias_or_nest(cache_dir, root) {
                        return Err(format!(
                            "invalid flywheel.verify.receipt_cache_dir '{cache_dir}': must not alias or nest inside {label} '{root}'"
                        ));
                    }
                }
            }
        }
        if self.verify.receipt_max_age_secs > crate::proof_receipt::MAX_PROOF_RECEIPT_MAX_AGE_SECS {
            return Err(format!(
                "invalid flywheel.verify.receipt_max_age_secs: must be in 0..={}",
                crate::proof_receipt::MAX_PROOF_RECEIPT_MAX_AGE_SECS
            ));
        }
        for (idx, root) in self.verify.tree_digest_roots.iter().enumerate() {
            crate::tree_digest::validate_tree_digest_root(root)
                .map_err(|e| format!("invalid flywheel.verify.tree_digest_roots[{idx}]: {e}"))?;
        }
        for (idx, key) in self.verify.receipt_env_keys.iter().enumerate() {
            crate::proof_receipt::validate_env_key(key)
                .map_err(|e| format!("invalid flywheel.verify.receipt_env_keys[{idx}]: {e}"))?;
        }
        validate_opt_cmd(
            "flywheel.landing.upload_draft_cmd",
            self.landing.upload_draft_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.landing.pre_submit_guard_cmd",
            self.landing.pre_submit_guard_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.landing.submit_cmd",
            self.landing.submit_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.landing.verify_submitted_cmd",
            self.landing.verify_submitted_cmd.as_ref(),
        )?;
        crate::pure_store::validate_receipt_writers(&self.landing.receipt_writers)?;
        validate_opt_cmd(
            "flywheel.landing.eval_extract_cmd",
            self.landing.eval_extract_cmd.as_ref(),
        )?;
        if let Some(ref root) = self.landing.integration_workspace_root {
            validate_safe_root_path("flywheel.landing.integration_workspace_root", root)?;
            if let Some(ref ws_root) = self.workspace.root {
                if paths_alias_or_nest(root, ws_root) {
                    return Err(format!(
                        "invalid flywheel.landing.integration_workspace_root '{root}': must not alias or nest inside flywheel.workspace.root '{ws_root}'"
                    ));
                }
            }
            if let Some(ref prom_root) = self.promotion.workspace_root {
                if paths_alias_or_nest(root, prom_root) {
                    return Err(format!(
                        "invalid flywheel.landing.integration_workspace_root '{root}': must not alias or nest inside flywheel.promotion.workspace_root '{prom_root}'"
                    ));
                }
            }
        }
        validate_opt_cmd(
            "flywheel.landing.integration_prepare_cmd",
            self.landing.integration_prepare_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.landing.integration_stack_cmd",
            self.landing.integration_stack_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.landing.integration_rebase_cmd",
            self.landing.integration_rebase_cmd.as_ref(),
        )?;
        for (idx, cmd) in self.landing.pre_submit_verify_cmds.iter().enumerate() {
            validate_opt_cmd(
                &format!("flywheel.landing.pre_submit_verify_cmds[{idx}]"),
                Some(cmd),
            )?;
        }
        if self.landing.max_concurrent_submits == 0 || self.landing.max_concurrent_submits > 32 {
            return Err(
                "invalid flywheel.landing.max_concurrent_submits: must be in 1..=32".to_string(),
            );
        }
        if let Some(max_batch) = self.landing.max_batch_size {
            if !(1..=MAX_BATCH_SIZE).contains(&max_batch) {
                return Err(format!(
                    "invalid flywheel.landing.max_batch_size: must be in 1..={MAX_BATCH_SIZE}"
                ));
            }
        }
        if self.landing.submit_timeout_secs == 0 {
            return Err("invalid flywheel.landing.submit_timeout_secs: must be >= 1".to_string());
        }
        if let Some(verify_timeout) = self.landing.verify_timeout_secs {
            if !(1..=MAX_VERIFY_TIMEOUT_SECS).contains(&verify_timeout) {
                return Err(format!(
                    "invalid flywheel.landing.verify_timeout_secs: must be in 1..={MAX_VERIFY_TIMEOUT_SECS}"
                ));
            }
            if verify_timeout < self.landing.submit_timeout_secs {
                return Err(format!(
                    "invalid flywheel.landing.verify_timeout_secs ({verify_timeout}): must be >= flywheel.landing.submit_timeout_secs ({})",
                    self.landing.submit_timeout_secs
                ));
            }
        }
        if self.landing.max_consecutive_failures == 0 {
            return Err(
                "invalid flywheel.landing.max_consecutive_failures: must be >= 1".to_string(),
            );
        }
        validate_opt_http_url(
            "flywheel.promotion.dev_url",
            self.promotion.dev_url.as_deref(),
        )?;
        validate_opt_http_url(
            "flywheel.promotion.main_url",
            self.promotion.main_url.as_deref(),
        )?;
        validate_opt_cmd(
            "flywheel.promotion.stage_dev_cmd",
            self.promotion.stage_dev_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.promotion.promote_main_cmd",
            self.promotion.promote_main_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.promotion.serving_rev_cmd",
            self.promotion.serving_rev_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.promotion.rollback_cmd",
            self.promotion.rollback_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.promotion.diff_range_cmd",
            self.promotion.diff_range_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.promotion.docs_verify_cmd",
            self.promotion.docs_verify_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.promotion.ui_promote_cmd",
            self.promotion.ui_promote_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.promotion.ui_fast_cmd",
            self.promotion.ui_fast_cmd.as_ref(),
        )?;
        if let Some(ref root) = self.promotion.ui_overlay_root {
            validate_safe_root_path("flywheel.promotion.ui_overlay_root", root)?;
        }
        validate_opt_http_url(
            "flywheel.promotion.ui_overlay_health_url",
            self.promotion.ui_overlay_health_url.as_deref(),
        )?;
        let max_ttl = crate::ui_overlay::MAX_OVERLAY_TTL.as_secs();
        if !(1..=max_ttl).contains(&self.promotion.ui_overlay_ttl_secs) {
            return Err(format!(
                "invalid flywheel.promotion.ui_overlay_ttl_secs: must be in 1..={max_ttl}"
            ));
        }
        let max_lines = crate::ui_overlay::MAX_OVERLAY_SOURCE_LINES;
        if !(1..=max_lines).contains(&self.promotion.ui_overlay_max_source_lines) {
            return Err(format!(
                "invalid flywheel.promotion.ui_overlay_max_source_lines: must be in 1..={max_lines}"
            ));
        }
        if let Some(ref root) = self.promotion.workspace_root {
            validate_safe_root_path("flywheel.promotion.workspace_root", root)?;
        }
        for pr in &self.promotion.plugin_roots {
            if pr.trim().is_empty() {
                return Err(
                    "invalid flywheel.promotion.plugin_roots: entries must be non-empty"
                        .to_string(),
                );
            }
        }
        if self.promotion.canary_timeout_secs == 0 {
            return Err("invalid flywheel.promotion.canary_timeout_secs: must be >= 1".to_string());
        }
        if self.promotion.poll_interval_ms < 50 {
            return Err("invalid flywheel.promotion.poll_interval_ms: must be >= 50".to_string());
        }
        if self.promotion.max_canary_failures == 0 {
            return Err("invalid flywheel.promotion.max_canary_failures: must be >= 1".to_string());
        }
        if self.promotion.binary_promote_cooldown_secs > MAX_BINARY_PROMOTE_COOLDOWN_SECS {
            return Err(format!(
                "invalid flywheel.promotion.binary_promote_cooldown_secs: must be in 0..={MAX_BINARY_PROMOTE_COOLDOWN_SECS}"
            ));
        }
        if self.promotion.lead_turn_drain_grace_secs > MAX_LEAD_TURN_DRAIN_GRACE_SECS {
            return Err(format!(
                "invalid flywheel.promotion.lead_turn_drain_grace_secs: must be in 0..={MAX_LEAD_TURN_DRAIN_GRACE_SECS}"
            ));
        }
        if self.promotion.pre_promote_drain_grace_secs > MAX_PRE_PROMOTE_DRAIN_GRACE_SECS {
            return Err(format!(
                "invalid flywheel.promotion.pre_promote_drain_grace_secs: must be in 0..={MAX_PRE_PROMOTE_DRAIN_GRACE_SECS}"
            ));
        }
        if let Some(ref root) = self.cleanup.agent_state_root {
            validate_safe_root_path("flywheel.cleanup.agent_state_root", root)?;
        }
        for prefix in &self.cleanup.tmp_prefixes {
            validate_tmp_prefix(prefix)?;
        }
        let mut seen_executors: HashMap<String, bool> = HashMap::new();
        for exec in &self.executors {
            exec.validate()?;
            let key = exec.id.trim().to_ascii_lowercase();
            if seen_executors.insert(key, exec.enabled).is_some() {
                return Err(format!("duplicate flywheel.executors id '{}'", exec.id));
            }
        }
        let mut seen_sources = HashSet::new();
        for src in &self.sources {
            src.validate()?;
            let key = src.id.trim().to_ascii_lowercase();
            if !seen_sources.insert(key) {
                return Err(format!("duplicate flywheel.sources id '{}'", src.id));
            }
            if let Some(exec_ref) = src
                .executor
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let exec_key = exec_ref.to_ascii_lowercase();
                if !self.executors.is_empty() {
                    match seen_executors.get(&exec_key).copied() {
                        None => {
                            return Err(format!(
                                "invalid flywheel.sources['{}'].executor '{exec_ref}': unknown executor id (not in flywheel.executors)",
                                src.id.trim()
                            ));
                        }
                        Some(false) if src.enabled => {
                            return Err(format!(
                                "invalid flywheel.sources['{}'].executor '{exec_ref}': referenced executor is disabled",
                                src.id.trim()
                            ));
                        }
                        Some(_) => {}
                    }
                } else if src.enabled && exec_key != DEFAULT_IMPROMPTU_EXECUTOR_ID {
                    return Err(format!(
                        "invalid flywheel.sources['{}'].executor '{exec_ref}': unknown executor id (declare it in flywheel.executors)",
                        src.id.trim()
                    ));
                }
            } else if src.enabled
                && !self.executors.is_empty()
                && !seen_executors.values().any(|&en| en)
            {
                return Err(format!(
                    "invalid flywheel.sources['{}']: no enabled executor in flywheel.executors",
                    src.id.trim()
                ));
            }
        }
        self.media.validate()?;
        self.health.validate()?;
        self.shift_left.validate()?;
        self.ecosystem_audit.validate()?;
        Ok(())
    }
}

fn normalize_lexical_path(raw: &str) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for comp in std::path::Path::new(raw.trim()).components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

pub fn paths_alias_or_nest(a: &str, b: &str) -> bool {
    let pa = normalize_lexical_path(a);
    let pb = normalize_lexical_path(b);
    !pa.as_os_str().is_empty()
        && !pb.as_os_str().is_empty()
        && (pa == pb || pa.starts_with(&pb) || pb.starts_with(&pa))
}

fn normalize_repo_token(raw: &str) -> String {
    raw.trim().trim_matches('/').to_ascii_lowercase()
}

fn repo_matches_scope_list(repo: &str, scope_repos: &[String]) -> bool {
    let norm = normalize_repo_token(repo);
    if norm.is_empty() {
        return false;
    }
    scope_repos.iter().any(|s| {
        let sn = normalize_repo_token(s);
        !sn.is_empty()
            && (norm == sn
                || norm.ends_with(&format!("/{sn}"))
                || sn.ends_with(&format!("/{norm}")))
    })
}

fn path_matches_scope_list(path: &str, scope_repos: &[String]) -> bool {
    let norm = normalize_repo_token(path);
    if norm.is_empty() {
        return false;
    }
    scope_repos.iter().any(|s| {
        let sn = normalize_repo_token(s);
        !sn.is_empty() && (norm == sn || norm.starts_with(&format!("{sn}/")))
    })
}

/// Strictly validates a task or workspace slug to `[A-Za-z0-9._-]+` with no traversal or leading dot.
pub fn sanitize_slug<'a>(field: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('.')
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "invalid {field} '{raw}': expected 1..=128 ASCII [A-Za-z0-9._-] characters without leading '.' or '..'"
        ));
    }
    Ok(trimmed)
}

fn validate_opt_cmd(field: &str, cmd: Option<&Vec<String>>) -> Result<(), String> {
    let Some(argv) = cmd else {
        return Ok(());
    };
    if argv.is_empty() || argv[0].trim().is_empty() {
        return Err(format!(
            "invalid {field}: command argv must have a non-empty program name"
        ));
    }
    for (idx, arg) in argv.iter().enumerate() {
        if arg.contains('\0') {
            return Err(format!(
                "invalid {field}[{idx}]: must not contain NUL bytes"
            ));
        }
    }
    Ok(())
}

fn validate_opt_http_url(field: &str, url: Option<&str>) -> Result<(), String> {
    let Some(raw) = url else {
        return Ok(());
    };
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"));
    let host = rest
        .and_then(|r| r.split(&['/', '?', '#'][..]).next())
        .and_then(|authority| {
            // Strip optional `:port` (supporting bracketed IPv6 like `[::1]:7701`).
            if let Some(after_open) = authority.strip_prefix('[') {
                after_open.split(']').next()
            } else {
                authority.split(':').next()
            }
        })
        .unwrap_or("");
    if trimmed.is_empty()
        || rest.is_none()
        || host.is_empty()
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(format!(
            "invalid {field} '{raw}': expected an http:// or https:// URL with a non-empty host"
        ));
    }
    Ok(())
}

fn validate_safe_root_path(field: &str, raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(format!("invalid {field}: path must not be empty"));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(format!("invalid {field} '{raw}': must be an absolute path"));
    }
    let mut normals = 0usize;
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                return Err(format!("invalid {field} '{raw}': must not contain '..'"));
            }
            Component::Normal(_) => normals += 1,
            _ => {}
        }
    }
    if normals < 2 {
        return Err(format!(
            "invalid {field} '{raw}': must be a dedicated subdirectory (depth >= 2), never '/' or a top-level system root like '/tmp' or '/home'"
        ));
    }
    if let Some(home) = std::env::var_os("HOME") {
        if Path::new(&home) == path {
            return Err(format!(
                "invalid {field} '{raw}': must not be $HOME directly"
            ));
        }
    }
    Ok(())
}

fn validate_tmp_prefix(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.ends_with('/') {
        return Err(format!(
            "invalid flywheel.cleanup.tmp_prefixes entry '{raw}': expected an absolute directory-name prefix (e.g. '/tmp/imp-task-')"
        ));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(format!(
            "invalid flywheel.cleanup.tmp_prefixes entry '{raw}': must be an absolute path"
        ));
    }
    let mut normals = 0usize;
    for comp in path.components() {
        match comp {
            Component::ParentDir | Component::CurDir => {
                return Err(format!(
                    "invalid flywheel.cleanup.tmp_prefixes entry '{raw}': must not contain '.' or '..'"
                ));
            }
            Component::Normal(_) => normals += 1,
            _ => {}
        }
    }
    if normals < 2 {
        return Err(format!(
            "invalid flywheel.cleanup.tmp_prefixes entry '{raw}': must include a parent directory and non-empty name prefix (e.g. '/tmp/imp-task-')"
        ));
    }
    Ok(())
}
