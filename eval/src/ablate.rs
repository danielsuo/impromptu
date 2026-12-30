//! Three-level protocol ablation engine (`eval ablate`): `ExperimentSpec`, L1/L2/L3 arm
//! expansion, fail-closed confound validation, `test`-split lock, seeded interleaved scheduling,
//! `imp-cli` and `store-topology` drivers, and optional Store-native `eval.*` export.

use crate::compare::{
    compare_records, format_paired_compare_report, CompareOptions, PairedCompareReport,
};
use crate::harbor::{
    enforce_split_lock, is_harbor_corpus_root, load_harbor_corpus_with_options, HarborLoadOptions,
    SplitsFile,
};
use crate::protocol_spec::{
    resolve_protocol, AppliedOverlay, AppliedScopePolicy, DriverSpec, KnobBinding, KnobValue,
    ModelMap, ProtocolSpec, ResolveContext, ResolvedProtocol, RoleFieldKind, StoreTopologyBackend,
};
use crate::runner::{
    is_runner_only_eval_env_key, run_command_async, run_single_trial, scan_telemetry, CommandEnv,
    ProcessOutput, SingleTrialSpec, TrialDriver,
};
use crate::stats::{
    attribute_record_cost, CompareGatePolicy, PriceSchedule, SplitMix64, DEFAULT_STATS_SEED,
};
use crate::store_export::{export_ablation_to_store, open_export_store, StoreExportSummary};
use crate::types::{
    compute_task_set_sha256, sha256_hex, to_canonical_json_ascii, CorpusSplit, DeliverableContract,
    TaskDimension,
};
use crate::{
    read_records, shell_quote, validate_safe_id, write_atomic_file, Candidate, Dataset, EvalRecord,
    Task, TaskKind, TaskQuery,
};
use chrono::Utc;
use impromptu_core::state::wire::{Caller, NodeQuery};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;
use toml_edit::{DocumentMut, Item};

pub const EXPERIMENT_SPEC_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_FACTORIAL_MAX_ARMS: usize = 16;
pub const DEFAULT_ABLATE_TRIALS: u32 = 3;
const ACTOR_GRACE_SECS: u64 = 3;
const FINAL_RESPONSE_NODE_ID: &str = "final-response";
const STATUS_DONE_TAG: &str = "status:done";

/// Three-level protocol ablation tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AblationLevel {
    /// L1: vary only declared knobs within one pinned protocol, binary, and model.
    #[serde(alias = "l1")]
    WithinProtocol,
    /// L2: compare versions/revisions of the same protocol lineage holding model/tasks fixed.
    #[serde(alias = "l2")]
    AcrossVersion,
    /// L3: compare distinct protocol classes/topologies/drivers on identical tasks & contract.
    #[serde(alias = "l3")]
    CrossClass,
}

impl AblationLevel {
    pub const fn short_code(self) -> &'static str {
        match self {
            Self::WithinProtocol => "l1",
            Self::AcrossVersion => "l2",
            Self::CrossClass => "l3",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WithinProtocol => "within_protocol",
            Self::AcrossVersion => "across_version",
            Self::CrossClass => "cross_class",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleMode {
    #[default]
    InterleavedRandomized,
    Sequential,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetMode {
    #[default]
    IsoBudget,
    UnconstrainedPareto,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExperimentBudget {
    pub mode: BudgetMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_micros: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_repairs: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskSelector {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split: Option<CorpusSplit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub task_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<TaskKind>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub require_any_dimension: Vec<TaskDimension>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_tasks: Vec<String>,
    pub negative_control_sample: usize,
}

/// Explicit arm specification for `versions` (L2) and `arms` (L1/L2/L3) designs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArmSpec {
    pub id: String,
    /// Path (relative to experiment spec dir) or registry key for a [`ProtocolSpec`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Inline [`ProtocolSpec`] (mutually exclusive with `protocol`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_protocol: Option<Box<ProtocolSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin_override: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vcs_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, KnobValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_override: Option<ExperimentBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_override: Option<CorpusSplit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_ids_override: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_override: Option<u64>,
}

/// Arm-generation design for an [`ExperimentSpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AblationDesign {
    /// One-factor-at-a-time: baseline + 1 arm per non-default factor value.
    Ofat { base: String, factors: BTreeMap<String, Vec<KnobValue>> },
    /// Leave-one-out subtraction pass: baseline + 1 arm per knob toggled to its off value.
    LeaveOneOut {
        base: String,
        knobs: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        off_values: BTreeMap<String, KnobValue>,
    },
    /// Bounded Cartesian product across `factors` (capped at `max_arms`, default 16).
    Factorial {
        base: String,
        factors: BTreeMap<String, Vec<KnobValue>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_arms: Option<usize>,
    },
    /// Explicit versioned arms for L2 across-version comparison.
    Versions { arms: Vec<ArmSpec> },
    /// Explicit arms for L1/L2/L3 comparison (with optional declared swept factors for L1).
    Arms {
        arms: Vec<ArmSpec>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        declared_factors: Vec<String>,
    },
}

fn default_seed() -> u64 {
    DEFAULT_STATS_SEED
}

fn default_trials() -> u32 {
    DEFAULT_ABLATE_TRIALS
}

/// Declarative experiment manifest compiled and executed by `eval ablate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentSpec {
    pub schema_version: u32,
    pub id: String,
    pub level: AblationLevel,
    #[serde(default)]
    pub hypothesis: String,
    #[serde(default = "default_seed")]
    pub seed: u64,
    #[serde(default = "default_trials")]
    pub trials: u32,
    #[serde(default)]
    pub schedule: ScheduleMode,
    #[serde(default)]
    pub models: ModelMap,
    #[serde(default)]
    pub budget: ExperimentBudget,
    #[serde(default)]
    pub selector: TaskSelector,
    pub design: AblationDesign,
    #[serde(default)]
    pub gate: CompareGatePolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_schedule: Option<PathBuf>,
}

impl ExperimentSpec {
    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let spec: Self = toml::from_str(&raw)
            .map_err(|e| format!("invalid ExperimentSpec TOML {}: {e}", path.display()))?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != EXPERIMENT_SPEC_SCHEMA_VERSION {
            return Err(format!(
                "unsupported ExperimentSpec schema_version {} (expected {EXPERIMENT_SPEC_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        validate_safe_id("experiment", &self.id)?;
        if self.trials == 0 {
            return Err("ExperimentSpec trials must be >= 1".into());
        }
        Ok(())
    }
}

/// Structured confound code emitted by [`validate_confounds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfoundCode {
    ProtocolIdDrift,
    ProtocolClassDrift,
    VcsRevDrift,
    VcsDirty,
    ArtifactDigestDrift,
    ModelDrift,
    ModelCoupled,
    SplitDrift,
    TaskSetDrift,
    SeedDrift,
    BudgetDrift,
    DeliverableContractDrift,
    UndeclaredKnobDrift,
    UnexpectedResolvedDigestDrift,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfoundFinding {
    pub code: ConfoundCode,
    pub baseline_arm: String,
    pub arm_id: String,
    pub field: String,
    pub baseline_value: String,
    pub arm_value: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfoundReport {
    pub findings: Vec<ConfoundFinding>,
    /// Non-baseline arms whose `resolved_digest` matches the baseline verbatim (L2 no-op guard).
    pub identical_digest_arms: Vec<String>,
}

impl ConfoundReport {
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }

    pub fn format_error(&self, level: AblationLevel) -> String {
        let mut out = format!(
            "{} ({}) ablation failed confound check with {} finding(s) \
             (pass --allow-confounded to override and stamp the report):",
            level.short_code().to_uppercase(),
            level.as_str(),
            self.findings.len()
        );
        for f in &self.findings {
            let _ = write!(out, "\n  - [{:?}] arm '{}': {}", f.code, f.arm_id, f.message);
        }
        out
    }
}

/// Fully resolved arm bound to its split, task set, seed, and budget for confound validation.
#[derive(Debug, Clone)]
pub struct ResolvedArm {
    pub id: String,
    pub protocol: ResolvedProtocol,
    pub split: Option<CorpusSplit>,
    pub task_set_sha256: String,
    pub task_ids: Vec<String>,
    pub seed: u64,
    pub budget: ExperimentBudget,
}

/// Validates L1/L2/L3 confound invariants across `arms` (comparing `arms[1..]` vs `arms[0]`).
pub fn validate_confounds(
    level: AblationLevel,
    arms: &[ResolvedArm],
    declared_factors: &BTreeSet<String>,
    budget_mode: BudgetMode,
) -> ConfoundReport {
    let mut report = ConfoundReport::default();
    let Some(base) = arms.first() else {
        return report;
    };
    for arm in &arms[1..] {
        if arm.protocol.resolved_digest == base.protocol.resolved_digest {
            report.identical_digest_arms.push(arm.id.clone());
        }
        check_shared_invariants(level, base, arm, budget_mode, &mut report.findings);
        match level {
            AblationLevel::WithinProtocol => {
                check_l1_invariants(base, arm, declared_factors, &mut report.findings);
            }
            AblationLevel::AcrossVersion => {
                check_l2_invariants(base, arm, &mut report.findings);
            }
            AblationLevel::CrossClass => {
                check_l3_invariants(base, arm, &mut report.findings);
            }
        }
    }
    report
}

fn push_finding(
    out: &mut Vec<ConfoundFinding>,
    code: ConfoundCode,
    base_id: &str,
    arm_id: &str,
    field: &str,
    base_val: String,
    arm_val: String,
) {
    let message = format!("{field} drifted from '{base_val}' (in '{base_id}') to '{arm_val}'");
    out.push(ConfoundFinding {
        code,
        baseline_arm: base_id.to_string(),
        arm_id: arm_id.to_string(),
        field: field.to_string(),
        baseline_value: base_val,
        arm_value: arm_val,
        message,
    });
}

fn check_shared_invariants(
    level: AblationLevel,
    base: &ResolvedArm,
    arm: &ResolvedArm,
    budget_mode: BudgetMode,
    out: &mut Vec<ConfoundFinding>,
) {
    if base.split != arm.split {
        push_finding(
            out,
            ConfoundCode::SplitDrift,
            &base.id,
            &arm.id,
            "split",
            format!("{:?}", base.split),
            format!("{:?}", arm.split),
        );
    }
    if base.task_set_sha256 != arm.task_set_sha256 {
        push_finding(
            out,
            ConfoundCode::TaskSetDrift,
            &base.id,
            &arm.id,
            "task_set_sha256",
            base.task_set_sha256.clone(),
            arm.task_set_sha256.clone(),
        );
    }
    if base.seed != arm.seed {
        push_finding(
            out,
            ConfoundCode::SeedDrift,
            &base.id,
            &arm.id,
            "seed",
            base.seed.to_string(),
            arm.seed.to_string(),
        );
    }
    if base.protocol.spec.prompt_contract != arm.protocol.spec.prompt_contract {
        push_finding(
            out,
            ConfoundCode::DeliverableContractDrift,
            &base.id,
            &arm.id,
            "deliverable_contract",
            format!("{:?}", base.protocol.spec.prompt_contract),
            format!("{:?}", arm.protocol.spec.prompt_contract),
        );
    }
    let enforce_budget = level != AblationLevel::CrossClass || budget_mode == BudgetMode::IsoBudget;
    if enforce_budget && base.budget != arm.budget {
        push_finding(
            out,
            ConfoundCode::BudgetDrift,
            &base.id,
            &arm.id,
            "budget",
            format!("{:?}", base.budget),
            format!("{:?}", arm.budget),
        );
    }
}

fn check_lineage(base: &ResolvedArm, arm: &ResolvedArm, out: &mut Vec<ConfoundFinding>) {
    if base.protocol.spec.version.protocol_id != arm.protocol.spec.version.protocol_id {
        push_finding(
            out,
            ConfoundCode::ProtocolIdDrift,
            &base.id,
            &arm.id,
            "protocol_id",
            base.protocol.spec.version.protocol_id.clone(),
            arm.protocol.spec.version.protocol_id.clone(),
        );
    }
    if base.protocol.spec.class != arm.protocol.spec.class {
        push_finding(
            out,
            ConfoundCode::ProtocolClassDrift,
            &base.id,
            &arm.id,
            "class",
            base.protocol.spec.class.as_label(),
            arm.protocol.spec.class.as_label(),
        );
    }
}

fn check_l1_invariants(
    base: &ResolvedArm,
    arm: &ResolvedArm,
    declared_factors: &BTreeSet<String>,
    out: &mut Vec<ConfoundFinding>,
) {
    check_lineage(base, arm, out);
    let (bv, av) = (&base.protocol.spec.version, &arm.protocol.spec.version);
    if bv.vcs_rev != av.vcs_rev {
        push_finding(
            out,
            ConfoundCode::VcsRevDrift,
            &base.id,
            &arm.id,
            "vcs_rev",
            format!("{:?}", bv.vcs_rev),
            format!("{:?}", av.vcs_rev),
        );
    }
    if bv.vcs_dirty != av.vcs_dirty {
        push_finding(
            out,
            ConfoundCode::VcsDirty,
            &base.id,
            &arm.id,
            "vcs_dirty",
            bv.vcs_dirty.to_string(),
            av.vcs_dirty.to_string(),
        );
    }
    if base.protocol.resolved_models != arm.protocol.resolved_models {
        push_finding(
            out,
            ConfoundCode::ModelDrift,
            &base.id,
            &arm.id,
            "model_id",
            format!("{:?}", base.protocol.resolved_models),
            format!("{:?}", arm.protocol.resolved_models),
        );
    }
    // Roles whose inner harness is explicitly swept by a declared factor may change `inner:<role>`.
    let swept_harness_keys: BTreeSet<String> = declared_factors
        .iter()
        .filter_map(|k| base.protocol.spec.knobs.get(k))
        .filter_map(|knob| match &knob.binding {
            KnobBinding::RoleField { role, field: RoleFieldKind::Harness } => {
                Some(format!("inner:{role}"))
            }
            _ => None,
        })
        .collect();
    let all_art_keys: BTreeSet<&String> = base
        .protocol
        .base_artifact_digests
        .keys()
        .chain(arm.protocol.base_artifact_digests.keys())
        .collect();
    for key in all_art_keys {
        if swept_harness_keys.contains(key) {
            continue;
        }
        let bd = base.protocol.base_artifact_digests.get(key);
        let ad = arm.protocol.base_artifact_digests.get(key);
        if bd != ad {
            push_finding(
                out,
                ConfoundCode::ArtifactDigestDrift,
                &base.id,
                &arm.id,
                &format!("artifact:{key}"),
                bd.cloned().unwrap_or_else(|| "<missing>".into()),
                ad.cloned().unwrap_or_else(|| "<missing>".into()),
            );
        }
    }
    let all_knobs: BTreeSet<&String> =
        base.protocol.effective_knobs.keys().chain(arm.protocol.effective_knobs.keys()).collect();
    let mut any_declared_changed = false;
    for k in all_knobs {
        let bk = base.protocol.effective_knobs.get(k);
        let ak = arm.protocol.effective_knobs.get(k);
        if bk != ak {
            if declared_factors.contains(k) {
                any_declared_changed = true;
            } else {
                push_finding(
                    out,
                    ConfoundCode::UndeclaredKnobDrift,
                    &base.id,
                    &arm.id,
                    &format!("knob:{k}"),
                    format!("{bk:?}"),
                    format!("{ak:?}"),
                );
            }
        }
    }
    if !any_declared_changed && base.protocol.resolved_digest != arm.protocol.resolved_digest {
        push_finding(
            out,
            ConfoundCode::UnexpectedResolvedDigestDrift,
            &base.id,
            &arm.id,
            "resolved_digest",
            base.protocol.resolved_digest.clone(),
            arm.protocol.resolved_digest.clone(),
        );
    }
}

fn check_l2_invariants(base: &ResolvedArm, arm: &ResolvedArm, out: &mut Vec<ConfoundFinding>) {
    check_lineage(base, arm, out);
    if base.protocol.resolved_models != arm.protocol.resolved_models {
        push_finding(
            out,
            ConfoundCode::ModelDrift,
            &base.id,
            &arm.id,
            "model_id",
            format!("{:?}", base.protocol.resolved_models),
            format!("{:?}", arm.protocol.resolved_models),
        );
    }
    for (k, bk) in &base.protocol.effective_knobs {
        if let Some(ak) = arm.protocol.effective_knobs.get(k) {
            if bk != ak {
                push_finding(
                    out,
                    ConfoundCode::UndeclaredKnobDrift,
                    &base.id,
                    &arm.id,
                    &format!("knob:{k}"),
                    format!("{bk:?}"),
                    format!("{ak:?}"),
                );
            }
        }
    }
}

fn check_l3_invariants(base: &ResolvedArm, arm: &ResolvedArm, out: &mut Vec<ConfoundFinding>) {
    let base_models: BTreeSet<&String> = base.protocol.resolved_models.values().collect();
    let arm_models: BTreeSet<&String> = arm.protocol.resolved_models.values().collect();
    if base_models != arm_models {
        push_finding(
            out,
            ConfoundCode::ModelCoupled,
            &base.id,
            &arm.id,
            "models",
            format!("{base_models:?}"),
            format!("{arm_models:?}"),
        );
    }
}

/// One scheduled `(trial, task_id, arm_id)` execution slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledSlot {
    pub trial: u32,
    pub task_id: String,
    pub arm_id: String,
}

/// Builds a deterministic trial execution schedule (`interleaved_randomized` or `sequential`).
pub fn build_schedule(
    task_ids: &[String],
    arm_ids: &[String],
    trials: u32,
    seed: u64,
    mode: ScheduleMode,
) -> Vec<ScheduledSlot> {
    let mut out = Vec::with_capacity(task_ids.len() * arm_ids.len() * (trials as usize));
    match mode {
        ScheduleMode::Sequential => {
            for trial in 1..=trials {
                for task_id in task_ids {
                    for arm_id in arm_ids {
                        out.push(ScheduledSlot {
                            trial,
                            task_id: task_id.clone(),
                            arm_id: arm_id.clone(),
                        });
                    }
                }
            }
        }
        ScheduleMode::InterleavedRandomized => {
            for trial in 1..=trials {
                let mut tasks = task_ids.to_vec();
                SplitMix64::new(seed ^ u64::from(trial).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                    .shuffle(&mut tasks);
                for task_id in tasks {
                    let th = stable_u64(&task_id);
                    let mut arms = arm_ids.to_vec();
                    SplitMix64::new(seed ^ th ^ u64::from(trial)).shuffle(&mut arms);
                    for arm_id in arms {
                        out.push(ScheduledSlot { trial, task_id: task_id.clone(), arm_id });
                    }
                }
            }
        }
    }
    out
}

fn stable_u64(s: &str) -> u64 {
    let hex = sha256_hex(s.as_bytes());
    u64::from_str_radix(&hex[..16], 16).unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArmReportEntry {
    pub id: String,
    pub protocol_id: String,
    pub semver_or_tag: String,
    pub class: String,
    pub driver: String,
    pub vcs_rev: Option<String>,
    pub vcs_dirty: bool,
    pub spec_hash: String,
    pub resolved_digest: String,
    pub knob_applied_sha256: String,
    pub resolved_models: BTreeMap<String, String>,
    pub effective_knobs: BTreeMap<String, KnobValue>,
    pub split: Option<CorpusSplit>,
    pub task_set_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AblationReport {
    pub schema_version: u32,
    pub experiment_id: String,
    pub run_id: String,
    pub level: AblationLevel,
    pub hypothesis: String,
    pub seed: u64,
    pub trials: u32,
    pub schedule_mode: ScheduleMode,
    pub split: Option<CorpusSplit>,
    pub splits_sha256: Option<String>,
    pub task_set_sha256: String,
    pub task_ids: Vec<String>,
    pub dry_run: bool,
    pub no_op: bool,
    pub confounded: bool,
    pub allow_confounded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confound_reason: Option<String>,
    pub confounds: Vec<ConfoundFinding>,
    pub identical_digest_arms: Vec<String>,
    pub arms: Vec<ArmReportEntry>,
    pub scheduled_trials: usize,
    pub executed_trials: usize,
    pub reused_trials: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<PairedCompareReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_export: Option<StoreExportSummary>,
}

/// Shared `clap` arguments for `eval ablate` and downstream ablation CLIs.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct AblateCliArgs {
    /// Path to `ExperimentSpec` TOML file.
    #[arg(long)]
    pub spec: PathBuf,
    /// Path to Harbor `1.4` corpus root or `TASK.md` dataset directory.
    #[arg(long, alias = "dataset")]
    pub tasks: PathBuf,
    /// Output directory for `results.jsonl`, `report.json`, and materialized arm receipts.
    #[arg(long, default_value = "ablate_out")]
    pub out_dir: PathBuf,
    /// Maximum concurrent trials.
    #[arg(long, default_value_t = 1)]
    pub jobs: usize,
    /// Override experiment `trials` count (`k`).
    #[arg(long)]
    pub trials: Option<u32>,
    /// Override corpus split (`dev` or `test`).
    #[arg(long, value_parser = CorpusSplit::parse)]
    pub split: Option<CorpusSplit>,
    /// Explicitly permit running against held-out `test`-split tasks.
    #[arg(long)]
    pub allow_test_split: bool,
    /// Explicitly permit running despite detected confounds (stamped in the report).
    #[arg(long)]
    pub allow_confounded: bool,
    /// Optional reason recorded when `--allow-confounded` is set.
    #[arg(long)]
    pub confound_reason: Option<String>,
    /// Allow `ProtocolSpec`s without `version.vcs_rev`.
    #[arg(long)]
    pub allow_unpinned: bool,
    /// Raise the `factorial` arm cap (default 16).
    #[arg(long)]
    pub max_arms: Option<usize>,
    /// Optional `PriceSchedule` TOML path (overrides `spec.price_schedule`).
    #[arg(long)]
    pub price_schedule: Option<PathBuf>,
    /// Optional driver binary override for `imp_cli` / `store_topology` arms.
    #[arg(long)]
    pub bin: Option<PathBuf>,
    /// Validate specs, splits, confounds, and schedule without executing any trials.
    #[arg(long)]
    pub dry_run: bool,
    /// Reuse completed `(task_id, task_hash, resolved_digest, trial)` rows from `results.jsonl`.
    #[arg(long)]
    pub resume: bool,
    /// Optional credential-free Store target (`path.db`, `memory://`, `postgres://...`) for
    /// exporting `eval.run`, `eval.trial`, and `eval.comparison` nodes.
    #[arg(long)]
    pub export_store: Option<String>,
    /// Optional secret file containing the export Store URL (for remote PostgreSQL credentials).
    #[arg(long)]
    pub export_store_url_file: Option<PathBuf>,
    /// Optional Impromptu config path used when opening `--export-store` (e.g. `[store.postgres]`).
    #[arg(long)]
    pub export_store_config: Option<PathBuf>,
    /// Agent principal used when writing exported `eval.*` Store nodes.
    #[arg(long, default_value = "eval-runner")]
    pub export_store_principal: String,
    /// Emit machine-readable JSON report.
    #[arg(long)]
    pub json: bool,
}

/// Programmatic configuration for [`run_ablation`].
#[derive(Debug, Clone)]
pub struct AblateRunConfig {
    pub spec: ExperimentSpec,
    pub spec_base_dir: PathBuf,
    pub tasks_dir: PathBuf,
    pub out_dir: PathBuf,
    pub jobs: usize,
    pub trials_override: Option<u32>,
    pub split_override: Option<CorpusSplit>,
    pub allow_test_split: bool,
    pub allow_confounded: bool,
    pub confound_reason: Option<String>,
    pub allow_unpinned: bool,
    pub max_arms_override: Option<usize>,
    pub price_schedule_path: Option<PathBuf>,
    pub default_bin_override: Option<PathBuf>,
    pub env_vars: BTreeMap<String, String>,
    pub extra_trial_env: BTreeMap<String, String>,
    pub registry: BTreeMap<String, ProtocolSpec>,
    pub harbor_options: HarborLoadOptions,
    pub dry_run: bool,
    pub resume: bool,
    pub export_store: Option<String>,
    pub export_store_url_file: Option<PathBuf>,
    pub export_store_config: Option<PathBuf>,
    pub export_store_principal: String,
}

impl AblateRunConfig {
    pub fn from_cli(args: &AblateCliArgs) -> Result<Self, String> {
        let spec = ExperimentSpec::load(&args.spec)?;
        let spec_base_dir = args
            .spec
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf();
        Ok(Self {
            spec,
            spec_base_dir,
            tasks_dir: args.tasks.clone(),
            out_dir: args.out_dir.clone(),
            jobs: args.jobs.max(1),
            trials_override: args.trials,
            split_override: args.split,
            allow_test_split: args.allow_test_split,
            allow_confounded: args.allow_confounded,
            confound_reason: args.confound_reason.clone(),
            allow_unpinned: args.allow_unpinned,
            max_arms_override: args.max_arms,
            price_schedule_path: args.price_schedule.clone(),
            default_bin_override: args.bin.clone(),
            env_vars: BTreeMap::new(),
            extra_trial_env: BTreeMap::new(),
            registry: BTreeMap::new(),
            harbor_options: HarborLoadOptions::default(),
            dry_run: args.dry_run,
            resume: args.resume,
            export_store: args.export_store.clone(),
            export_store_url_file: args.export_store_url_file.clone(),
            export_store_config: args.export_store_config.clone(),
            export_store_principal: args.export_store_principal.clone(),
        })
    }
}

struct LoadedTasks {
    all: Vec<Task>,
    splits: Option<SplitsFile>,
    splits_sha256: Option<String>,
}

fn load_ablation_tasks(path: &Path, opts: &HarborLoadOptions) -> Result<LoadedTasks, String> {
    if is_harbor_corpus_root(path) {
        let corpus = load_harbor_corpus_with_options(path, opts)?;
        return Ok(LoadedTasks {
            all: corpus.all_tasks(),
            splits: Some(corpus.splits),
            splits_sha256: Some(corpus.splits_sha256),
        });
    }
    let ds = Dataset::open(path)?;
    Ok(LoadedTasks { all: ds.tasks, splits: None, splits_sha256: None })
}

fn task_hash_for(task: &Task) -> Result<String, String> {
    if let Some(ref h) = task.task_hash {
        return Ok(h.clone());
    }
    let payload = json!({ "fm": task.fm, "prompt": task.prompt });
    Ok(sha256_hex(to_canonical_json_ascii(&payload)?.as_bytes()))
}

fn select_tasks_for_selector(
    loaded: &LoadedTasks,
    selector: &TaskSelector,
    split_override: Option<CorpusSplit>,
    task_ids_override: Option<&[String]>,
    allow_test_split: bool,
    seed: u64,
) -> Result<(Option<CorpusSplit>, Vec<Task>, String), String> {
    let explicit_ids = task_ids_override.unwrap_or(&selector.task_ids);
    let requested_split = split_override.or(selector.split);
    // Reject explicit selection of any test-split task even before filtering by default `dev`.
    if !allow_test_split {
        if requested_split == Some(CorpusSplit::Test) {
            return Err(
                "refusing to run against held-out 'test' split without explicit --allow-test-split"
                    .into(),
            );
        }
        if !explicit_ids.is_empty() {
            let explicit_tasks: Vec<Task> =
                loaded.all.iter().filter(|t| explicit_ids.contains(&t.id)).cloned().collect();
            enforce_split_lock(requested_split, &explicit_tasks, loaded.splits.as_ref(), false)?;
        }
    }

    let effective_split = if requested_split.is_some() {
        requested_split
    } else if loaded.splits.is_some() {
        Some(CorpusSplit::Dev)
    } else {
        // Standalone Harbor bundle(s) without splits.toml still enforce the split lock below.
        None
    };

    let ds = Dataset { root: PathBuf::new(), tasks: loaded.all.clone() };
    let q = TaskQuery {
        filter: selector.filter.as_deref(),
        task_ids: explicit_ids,
        tags: &selector.tags,
        kind: selector.kind.as_ref(),
    };
    let excluded: BTreeSet<&str> = selector.exclude_tasks.iter().map(String::as_str).collect();
    let pool: Vec<Task> = ds
        .filter(&q)
        .into_iter()
        .filter(|t| !excluded.contains(t.id.as_str()))
        .filter(|t| effective_split.is_none_or(|sp| t.split == Some(sp)))
        .collect();

    let mut selected = if selector.require_any_dimension.is_empty() {
        pool
    } else {
        let (mut matched, mut rest) = (Vec::new(), Vec::new());
        for t in pool {
            let hits = t.dimensions.as_ref().is_some_and(|dims| {
                selector.require_any_dimension.iter().any(|d| dims.get(d).copied().unwrap_or(0) > 0)
            });
            if hits {
                matched.push(t);
            } else {
                rest.push(t);
            }
        }
        if selector.negative_control_sample > 0 && !rest.is_empty() {
            SplitMix64::new(seed ^ 0x517c_c1b7_2722_0a95).shuffle(&mut rest);
            matched.extend(rest.into_iter().take(selector.negative_control_sample));
        }
        matched.sort_by(|a, b| a.id.cmp(&b.id));
        matched
    };

    enforce_split_lock(effective_split, &selected, loaded.splits.as_ref(), allow_test_split)?;
    if selected.is_empty() {
        return Err("task selector matched 0 tasks".into());
    }
    let mut hash_map = BTreeMap::new();
    for t in &mut selected {
        let h = task_hash_for(t)?;
        t.fm.task_hash = Some(h.clone());
        hash_map.insert(t.id.clone(), h);
    }
    let task_set_sha = compute_task_set_sha256(&hash_map);
    Ok((effective_split, selected, task_set_sha))
}

fn load_protocol_ref(
    name: &str,
    base_dir: &Path,
    registry: &BTreeMap<String, ProtocolSpec>,
) -> Result<(ProtocolSpec, PathBuf), String> {
    if let Some(spec) = registry.get(name) {
        return Ok((spec.clone(), base_dir.to_path_buf()));
    }
    let p = if Path::new(name).is_absolute() { PathBuf::from(name) } else { base_dir.join(name) };
    let spec = ProtocolSpec::load_from_path(&p)?;
    let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(base_dir).to_path_buf();
    Ok((spec, dir))
}

fn slug_value(v: &KnobValue) -> String {
    let raw = v.as_cli_string();
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "empty".into()
    } else {
        out
    }
}

fn expand_design(cfg: &AblateRunConfig) -> Result<(Vec<ArmSpec>, BTreeSet<String>), String> {
    let make_base_arm = |id: String, base: &str, overrides: BTreeMap<String, KnobValue>| ArmSpec {
        id,
        protocol: Some(base.to_string()),
        inline_protocol: None,
        bin_override: None,
        vcs_rev: None,
        model_override: None,
        overrides,
        budget_override: None,
        split_override: None,
        task_ids_override: None,
        seed_override: None,
    };

    match &cfg.spec.design {
        AblationDesign::Ofat { base, factors } => {
            if factors.is_empty() {
                return Err("ofat design requires at least one factor".into());
            }
            let (base_spec, _) = load_protocol_ref(base, &cfg.spec_base_dir, &cfg.registry)?;
            let defaults = base_spec.effective_knobs()?;
            let mut arms = vec![make_base_arm("baseline".into(), base, BTreeMap::new())];
            for (k, vals) in factors {
                let def = defaults
                    .get(k)
                    .ok_or_else(|| format!("ofat factor '{k}' is not declared in base protocol"))?;
                for v in vals {
                    if v == def {
                        continue;
                    }
                    let id = format!("{}__{}", k.replace('.', "_"), slug_value(v));
                    arms.push(make_base_arm(id, base, BTreeMap::from([(k.clone(), v.clone())])));
                }
            }
            Ok((arms, factors.keys().cloned().collect()))
        }
        AblationDesign::LeaveOneOut { base, knobs, off_values } => {
            if knobs.is_empty() {
                return Err("leave_one_out design requires at least one knob".into());
            }
            let (base_spec, _) = load_protocol_ref(base, &cfg.spec_base_dir, &cfg.registry)?;
            let mut arms = vec![make_base_arm("baseline".into(), base, BTreeMap::new())];
            for k in knobs {
                let knob = base_spec.knobs.get(k).ok_or_else(|| {
                    format!("leave_one_out knob '{k}' is not declared in base protocol")
                })?;
                let off = off_values
                    .get(k)
                    .cloned()
                    .or_else(|| knob.domain.default_off_value())
                    .ok_or_else(|| {
                        format!(
                            "leave_one_out knob '{k}' has no unambiguous off value; set off_values.\"{k}\""
                        )
                    })?;
                let id = format!("drop__{}", k.replace('.', "_"));
                arms.push(make_base_arm(id, base, BTreeMap::from([(k.clone(), off)])));
            }
            Ok((arms, knobs.iter().cloned().collect()))
        }
        AblationDesign::Factorial { base, factors, max_arms } => {
            if factors.is_empty() {
                return Err("factorial design requires at least one factor".into());
            }
            let cap = cfg.max_arms_override.or(*max_arms).unwrap_or(DEFAULT_FACTORIAL_MAX_ARMS);
            let mut total = 1usize;
            for (k, vals) in factors {
                if vals.is_empty() {
                    return Err(format!("factorial factor '{k}' must have >= 1 value"));
                }
                total = total.saturating_mul(vals.len());
                if total > cap {
                    return Err(format!(
                        "factorial design expands to > {cap} arms (raise with --max-arms)"
                    ));
                }
            }
            let mut combos: Vec<BTreeMap<String, KnobValue>> = vec![BTreeMap::new()];
            for (k, vals) in factors {
                let mut next = Vec::with_capacity(combos.len() * vals.len());
                for c in &combos {
                    for v in vals {
                        let mut m = c.clone();
                        m.insert(k.clone(), v.clone());
                        next.push(m);
                    }
                }
                combos = next;
            }
            let arms = combos
                .into_iter()
                .enumerate()
                .map(|(i, ov)| {
                    let id = if i == 0 {
                        "baseline".into()
                    } else {
                        ov.iter()
                            .map(|(k, v)| format!("{}_{}", k.replace('.', "_"), slug_value(v)))
                            .collect::<Vec<_>>()
                            .join("__")
                    };
                    make_base_arm(id, base, ov)
                })
                .collect();
            Ok((arms, factors.keys().cloned().collect()))
        }
        AblationDesign::Versions { arms } => Ok((arms.clone(), BTreeSet::new())),
        AblationDesign::Arms { arms, declared_factors } => {
            Ok((arms.clone(), declared_factors.iter().cloned().collect()))
        }
    }
}

/// Per-actor launch plan for the `store-topology` driver.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ActorPlan {
    pub actor_id: String,
    pub role: String,
    pub is_entry: bool,
    pub model: String,
    pub effort: Option<String>,
    pub config_toml: String,
    pub stack_labels: Vec<String>,
    pub cli_flags: Vec<String>,
    pub env_vars: BTreeMap<String, String>,
}

/// Materialized `store-topology` execution plan executed inside `runner.rs`'s isolated trial.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct StoreTopologyPlan {
    pub bin: PathBuf,
    pub store_backend: StoreTopologyBackend,
    pub store_target: Option<String>,
    pub entry_role: String,
    pub args: Vec<String>,
    pub context_tokens: Option<u64>,
    pub skills: Option<PathBuf>,
    pub post_done_grace_secs: u64,
    pub keep_alive: bool,
    pub deliverable: DeliverableContract,
    pub scope_policies: Vec<AppliedScopePolicy>,
    pub overlays: Vec<AppliedOverlay>,
    pub actors: Vec<ActorPlan>,
}

fn merge_toml_configs(outer: &str, inner: &str) -> Result<String, String> {
    if inner.trim().is_empty() {
        return Ok(outer.to_string());
    }
    let mut doc: DocumentMut = outer.parse().map_err(|e| format!("parse outer config: {e}"))?;
    let inner_doc: DocumentMut = inner.parse().map_err(|e| format!("parse inner config: {e}"))?;
    merge_table_items(doc.as_table_mut(), inner_doc.as_table());
    Ok(doc.to_string())
}

fn merge_table_items(dst: &mut toml_edit::Table, src: &toml_edit::Table) {
    for (k, v) in src.iter() {
        match (dst.get_mut(k), v) {
            (Some(Item::Table(dt)), Item::Table(st)) => merge_table_items(dt, st),
            _ => {
                dst.insert(k, v.clone());
            }
        }
    }
}

fn build_arm_driver(
    arm: &ResolvedArm,
    mat_dir: &Path,
    spec_base_dir: &Path,
    deliverable: &DeliverableContract,
) -> Result<(Candidate, TrialDriver), String> {
    let rp = &arm.protocol;
    let arm_dir = mat_dir.join(&arm.id);
    fs::create_dir_all(&arm_dir).map_err(|e| format!("mkdir {}: {e}", arm_dir.display()))?;
    let cfg_path = arm_dir.join("config.toml");
    fs::write(&cfg_path, &rp.materialized_config)
        .map_err(|e| format!("write {}: {e}", cfg_path.display()))?;

    let mut env = rp.env_vars.clone();
    env.insert("EVAL_ABLATION_ARM".into(), arm.id.clone());
    env.insert("EVAL_SEED".into(), arm.seed.to_string());
    env.insert("EVAL_AGENT_CONFIG".into(), cfg_path.display().to_string());
    if let Some(m) = rp.primary_model_id() {
        env.insert("EVAL_MODEL".into(), m.to_string());
    }

    match &rp.spec.driver {
        DriverSpec::ImpCli { args, context_tokens, skills, .. } => {
            let bin = rp
                .resolved_bin
                .as_ref()
                .ok_or_else(|| format!("arm '{}': missing resolved driver binary", arm.id))?;
            let model = rp
                .primary_model_id()
                .ok_or_else(|| format!("arm '{}': missing resolved model", arm.id))?;
            let mut argv = vec![
                bin.display().to_string(),
                "run".into(),
                "--config".into(),
                cfg_path.display().to_string(),
                "--model".into(),
                model.to_string(),
            ];
            if !rp.active_stack_labels.is_empty() {
                argv.extend(["--stack".into(), rp.active_stack_labels.join(",")]);
            }
            if let Some(ct) = context_tokens {
                if !rp.cli_flags.iter().any(|f| f == "--context-tokens") {
                    argv.extend(["--context-tokens".into(), ct.to_string()]);
                }
            }
            if let Some(sk) = skills {
                let p = if sk.is_absolute() { sk.clone() } else { spec_base_dir.join(sk) };
                argv.extend(["--skills".into(), p.display().to_string()]);
            }
            argv.extend(["--output-format".into(), "jsonl".into()]);
            argv.extend(args.iter().cloned());
            argv.extend(rp.cli_flags.iter().cloned());
            argv.push("-p".into());
            let prefix = argv.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ");
            let cmd = format!("{prefix} \"$(cat \"$EVAL_PROMPT_FILE\")\"");
            Ok((Candidate { id: arm.id.clone(), cmd, env }, TrialDriver::Shell))
        }
        DriverSpec::StoreTopology {
            store_backend,
            store_target,
            args,
            context_tokens,
            skills,
            post_done_grace_secs,
            keep_alive,
            ..
        } => {
            let bin = rp
                .resolved_bin
                .clone()
                .ok_or_else(|| format!("arm '{}': missing resolved driver binary", arm.id))?;
            let entry_role = rp
                .effective_topology
                .entry_role()
                .ok_or_else(|| format!("arm '{}': store_topology requires an entry_role", arm.id))?
                .to_string();
            let mut actors = Vec::new();
            for role in rp.effective_topology.roles() {
                if role.count == 0 {
                    continue;
                }
                let model = rp.resolved_models[&role.role].clone();
                let inner = rp.inner_protocols.get(&role.role);
                let config_toml = match inner {
                    Some(ip) => {
                        merge_toml_configs(&rp.materialized_config, &ip.materialized_config)?
                    }
                    None => rp.materialized_config.clone(),
                };
                let mut stack_labels = rp.active_stack_labels.clone();
                let mut cli_flags = rp.cli_flags.clone();
                let mut actor_env = rp.env_vars.clone();
                if let Some(ip) = inner {
                    for l in &ip.active_stack_labels {
                        if !stack_labels.contains(l) {
                            stack_labels.push(l.clone());
                        }
                    }
                    cli_flags.extend(ip.cli_flags.iter().cloned());
                    for (k, v) in &ip.env_vars {
                        actor_env.insert(k.clone(), v.clone());
                    }
                }
                for idx in 1..=role.count {
                    let actor_id = if role.count == 1 {
                        role.role.clone()
                    } else {
                        format!("{}-{idx}", role.role)
                    };
                    actors.push(ActorPlan {
                        actor_id,
                        role: role.role.clone(),
                        is_entry: role.role == entry_role && idx == 1,
                        model: model.clone(),
                        effort: role.effort.clone(),
                        config_toml: config_toml.clone(),
                        stack_labels: stack_labels.clone(),
                        cli_flags: cli_flags.clone(),
                        env_vars: actor_env.clone(),
                    });
                }
            }
            let plan = StoreTopologyPlan {
                bin,
                store_backend: *store_backend,
                store_target: store_target.clone(),
                entry_role,
                args: args.clone(),
                context_tokens: *context_tokens,
                skills: skills.as_ref().map(|sk| {
                    if sk.is_absolute() {
                        sk.clone()
                    } else {
                        spec_base_dir.join(sk)
                    }
                }),
                post_done_grace_secs: *post_done_grace_secs,
                keep_alive: *keep_alive,
                deliverable: deliverable.clone(),
                scope_policies: rp.scope_policies.clone(),
                overlays: rp.overlays.clone(),
                actors,
            };
            let cand = Candidate {
                id: arm.id.clone(),
                cmd: format!(
                    "store-topology:{} ({} actors)",
                    plan.bin.display(),
                    plan.actors.len()
                ),
                env,
            };
            Ok((cand, TrialDriver::StoreTopology(Arc::new(plan))))
        }
        other => Err(format!(
            "arm '{}': driver '{}' is not enabled in E1 (supported: imp_cli, store_topology)",
            arm.id,
            other.kind_str()
        )),
    }
}

/// Executes an `N`-actor `store-topology` trial inside the caller's isolated scratch sandbox.
pub(crate) async fn execute_store_topology(
    plan: &StoreTopologyPlan,
    wd: &Path,
    scratch: &Path,
    base_env: &BTreeMap<String, String>,
    prompt: &str,
    timeout_secs: u64,
    artifact_dir: &Path,
) -> Result<ProcessOutput, String> {
    let topo_dir = scratch.join("topology");
    let actors_dir = topo_dir.join("actors");
    fs::create_dir_all(&actors_dir).map_err(|e| format!("mkdir {}: {e}", actors_dir.display()))?;
    let store_path = topo_dir.join("store.db");
    let store_arg = match plan.store_backend {
        StoreTopologyBackend::Sqlite => store_path.display().to_string(),
        StoreTopologyBackend::StoreHttp => plan
            .store_target
            .clone()
            .ok_or_else(|| "store_http requires store_target".to_string())?,
    };
    let topo_json = topo_dir.join("topology.json");
    let topo_bytes = serde_json::to_vec_pretty(plan).map_err(|e| e.to_string())?;
    fs::write(&topo_json, topo_bytes).map_err(|e| format!("write topology.json: {e}"))?;

    let mut set = JoinSet::new();
    for actor in &plan.actors {
        let adir = actors_dir.join(&actor.actor_id);
        let xdg = adir.join("xdg_state");
        fs::create_dir_all(&xdg).map_err(|e| format!("mkdir {}: {e}", xdg.display()))?;
        let cfg_path = adir.join("config.toml");
        fs::write(&cfg_path, &actor.config_toml)
            .map_err(|e| format!("write {}: {e}", cfg_path.display()))?;
        let tel_path = adir.join("telemetry.jsonl");

        let mut argv = vec![
            "run".into(),
            "--config".into(),
            cfg_path.display().to_string(),
            "--model".into(),
            actor.model.clone(),
        ];
        if !actor.stack_labels.is_empty() {
            argv.extend(["--stack".into(), actor.stack_labels.join(",")]);
        }
        if let Some(ct) = plan.context_tokens {
            if !actor.cli_flags.iter().any(|f| f == "--context-tokens") {
                argv.extend(["--context-tokens".into(), ct.to_string()]);
            }
        }
        if let Some(ref sk) = plan.skills {
            argv.extend(["--skills".into(), sk.display().to_string()]);
        }
        argv.extend([
            "--state".into(),
            store_arg.clone(),
            "--principal".into(),
            actor.actor_id.clone(),
            "--role".into(),
            actor.role.clone(),
            "--output-format".into(),
            "jsonl".into(),
        ]);
        argv.extend(plan.args.iter().cloned());
        argv.extend(actor.cli_flags.iter().cloned());
        if plan.keep_alive {
            argv.push("--keep-alive".into());
        }
        if actor.is_entry {
            argv.extend(["-p".into(), prompt.to_string()]);
        }

        let mut aenv = base_env.clone();
        for (k, v) in &actor.env_vars {
            if !is_runner_only_eval_env_key(k) {
                aenv.insert(k.clone(), v.clone());
            }
        }
        aenv.insert("XDG_STATE_HOME".into(), xdg.display().to_string());
        aenv.insert("EVAL_MODEL".into(), actor.model.clone());
        aenv.insert("EVAL_TELEMETRY_FILE".into(), tel_path.display().to_string());
        aenv.insert("EVAL_ACTOR_ID".into(), actor.actor_id.clone());
        aenv.insert("EVAL_ACTOR_ROLE".into(), actor.role.clone());
        aenv.insert("EVAL_TOPOLOGY_FILE".into(), topo_json.display().to_string());
        if let Some(ref eff) = actor.effort {
            aenv.insert("EVAL_ACTOR_EFFORT".into(), eff.clone());
        }

        let (bin, cwd, aid, is_entry) =
            (plan.bin.clone(), wd.to_path_buf(), actor.actor_id.clone(), actor.is_entry);
        set.spawn(async move {
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            let opts = CommandEnv { cwd: Some(&cwd), env: Some(&aenv), env_clear: true };
            let out =
                run_command_async(&bin, &refs, opts, timeout_secs, ACTOR_GRACE_SECS, None).await?;
            Ok::<(String, bool, ProcessOutput), String>((aid, is_entry, out))
        });
    }

    let mut results: BTreeMap<String, (bool, ProcessOutput)> = BTreeMap::new();
    let mut done_since: Option<Instant> = None;
    let grace = Duration::from_secs(plan.post_done_grace_secs);
    while !set.is_empty() {
        if plan.keep_alive && plan.store_backend == StoreTopologyBackend::Sqlite {
            tokio::select! {
                Some(res) = set.join_next() => {
                    let (aid, is_entry, out) = res.map_err(|e| format!("actor panicked: {e}"))??;
                    results.insert(aid, (is_entry, out));
                }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    if store_path.is_file() && store_has_done_task(&store_path) {
                        let start = *done_since.get_or_insert_with(Instant::now);
                        if start.elapsed() >= grace {
                            set.abort_all();
                            while set.join_next().await.is_some() {}
                            break;
                        }
                    } else {
                        done_since = None;
                    }
                }
            }
        } else if let Some(res) = set.join_next().await {
            let (aid, is_entry, out) = res.map_err(|e| format!("actor panicked: {e}"))??;
            results.insert(aid, (is_entry, out));
        }
    }

    let mut entry_stdout = String::new();
    let mut combined_stderr = String::new();
    let mut timed_out = false;
    let mut exit_code = Some(0);
    for (aid, (is_entry, out)) in &results {
        let adir = actors_dir.join(aid);
        let _ = fs::write(adir.join("stdout.jsonl"), &out.stdout);
        let _ = fs::write(adir.join("stderr.log"), &out.stderr);
        if *is_entry {
            entry_stdout = out.stdout.clone();
        }
        if !out.stderr.is_empty() {
            let _ = writeln!(combined_stderr, "[{aid}] {}", out.stderr.trim_end());
        }
        if out.timed_out {
            timed_out = true;
        }
        if out.exit_code != Some(0) && exit_code == Some(0) && done_since.is_none() {
            exit_code = out.exit_code;
        }
    }

    aggregate_actor_telemetry(&actors_dir, &scratch.join("self_telemetry.jsonl"))?;

    let stdout = if matches!(plan.deliverable, DeliverableContract::FinalMessage)
        && plan.store_backend == StoreTopologyBackend::Sqlite
        && store_path.is_file()
    {
        extract_store_final_message(&store_path).unwrap_or(entry_stdout)
    } else {
        entry_stdout
    };
    fs::write(artifact_dir.join("candidate.stdout"), &stdout)
        .and_then(|()| fs::write(artifact_dir.join("candidate.stderr"), &combined_stderr))
        .map_err(|e| format!("write candidate logs: {e}"))?;
    Ok(ProcessOutput { exit_code, timed_out, stdout, stderr: combined_stderr })
}

fn store_has_done_task(store_path: &Path) -> bool {
    let Ok(store) = impromptu_store::open_store_path(store_path) else {
        return false;
    };
    store
        .node_query(NodeQuery {
            tags: vec![STATUS_DONE_TAG.into()],
            limit: Some(1),
            ..Default::default()
        })
        .is_ok_and(|nodes| !nodes.is_empty())
}

fn extract_store_final_message(store_path: &Path) -> Option<String> {
    let store = impromptu_store::open_store_path(store_path).ok()?;
    extract_final_message_from_store(&store)
}

/// Extracts a `FinalMessage` deliverable from a [`impromptu_store::Store`] via canonical Store
/// reads (zero raw SQL): checks `final-response` first, then the latest `status:done` node.
pub fn extract_final_message_from_store(store: &impromptu_store::Store) -> Option<String> {
    let pick_text = |body: &Value| {
        ["content", "response", "final_text", "text"]
            .iter()
            .find_map(|k| body.get(*k).and_then(Value::as_str))
            .map(str::to_string)
    };
    if let Ok(Some(node)) = store.node_get(FINAL_RESPONSE_NODE_ID) {
        if let Some(txt) = pick_text(&node.body) {
            return Some(txt);
        }
    }
    let done = store
        .node_query(NodeQuery {
            tags: vec![STATUS_DONE_TAG.into()],
            limit: Some(16),
            ..Default::default()
        })
        .ok()?;
    done.iter().find_map(|n| pick_text(&n.body))
}

fn aggregate_actor_telemetry(actors_dir: &Path, dest: &Path) -> Result<(), String> {
    let (mut ti, mut tc, mut to, mut th, mut turns, mut cost) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0.0f64);
    let (mut has_tok, mut has_cost, mut has_turns, mut has_th) = (false, false, false, false);
    let mut dirs: Vec<PathBuf> = fs::read_dir(actors_dir)
        .map_err(|e| format!("read {}: {e}", actors_dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for adir in dirs {
        let stdout_bytes = fs::read(adir.join("stdout.jsonl")).unwrap_or_default();
        let tel_path = adir.join("telemetry.jsonl");
        let (mut t, _, _) = scan_telemetry(&stdout_bytes, Some(&tel_path));
        let xdg_tel = adir.join("xdg_state/impromptu/telemetry.jsonl");
        if xdg_tel.is_file() {
            let (xt, _, _) = scan_telemetry(b"", Some(&xdg_tel));
            t.tokens_in = t.tokens_in.max(xt.tokens_in);
            t.tokens_cached = t.tokens_cached.max(xt.tokens_cached);
            t.tokens_out = t.tokens_out.max(xt.tokens_out);
            t.tokens_thought = t.tokens_thought.max(xt.tokens_thought);
            t.turns = t.turns.max(xt.turns);
            t.cost_usd = match (t.cost_usd, xt.cost_usd) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
        }
        if t.tokens_in.is_some() || t.tokens_cached.is_some() || t.tokens_out.is_some() {
            has_tok = true;
            ti = ti.saturating_add(t.tokens_in.unwrap_or(0));
            tc = tc.saturating_add(t.tokens_cached.unwrap_or(0));
            to = to.saturating_add(t.tokens_out.unwrap_or(0));
        }
        if let Some(v) = t.tokens_thought {
            has_th = true;
            th = th.saturating_add(v);
        }
        if let Some(v) = t.turns {
            has_turns = true;
            turns = turns.saturating_add(v);
        }
        if let Some(c) = t.cost_usd.filter(|v| v.is_finite() && *v >= 0.0) {
            has_cost = true;
            cost += c;
        }
    }
    if !(has_tok || has_cost || has_turns || has_th) {
        return Ok(());
    }
    let mut obj = serde_json::Map::new();
    obj.insert("event".into(), json!("eval.telemetry"));
    if has_tok {
        obj.insert("tokens_in".into(), json!(ti));
        obj.insert("tokens_cached".into(), json!(tc.min(ti)));
        obj.insert("tokens_out".into(), json!(to));
    }
    if has_th {
        obj.insert("tokens_thought".into(), json!(th));
    }
    if has_turns {
        obj.insert("turns".into(), json!(turns));
    }
    if has_cost {
        obj.insert("cost_usd".into(), json!(cost));
    }
    let line = format!("{}\n", Value::Object(obj));
    fs::write(dest, line).map_err(|e| format!("write {}: {e}", dest.display()))
}

/// Runs (or dry-runs) a full L1/L2/L3 paired ablation experiment.
pub async fn run_ablation(cfg: &AblateRunConfig) -> Result<AblationReport, String> {
    cfg.spec.validate()?;
    let trials = cfg.trials_override.unwrap_or(cfg.spec.trials);
    if trials == 0 {
        return Err("ablation trials must be >= 1".into());
    }
    let loaded = load_ablation_tasks(&cfg.tasks_dir, &cfg.harbor_options)?;
    let (default_split, default_tasks, default_task_set_sha) = select_tasks_for_selector(
        &loaded,
        &cfg.spec.selector,
        cfg.split_override,
        None,
        cfg.allow_test_split,
        cfg.spec.seed,
    )?;

    let (arm_specs, declared_factors) = expand_design(cfg)?;
    if arm_specs.len() < 2 {
        return Err(format!(
            "ablation requires at least 2 arms, but design expanded to {}",
            arm_specs.len()
        ));
    }
    let mut seen_ids = BTreeSet::new();
    let mut resolved_arms = Vec::with_capacity(arm_specs.len());
    let mut arm_base_dirs = BTreeMap::new();
    let mut arm_tasks_map: BTreeMap<String, Vec<Task>> = BTreeMap::new();
    for aspec in &arm_specs {
        validate_safe_id("arm", &aspec.id)?;
        if !seen_ids.insert(aspec.id.clone()) {
            return Err(format!("duplicate arm id '{}'", aspec.id));
        }
        let (pspec, pdir) = match (&aspec.protocol, &aspec.inline_protocol) {
            (Some(_), Some(_)) => {
                return Err(format!(
                    "arm '{}': specify either 'protocol' or 'inline_protocol', not both",
                    aspec.id
                ));
            }
            (Some(r), None) => load_protocol_ref(r, &cfg.spec_base_dir, &cfg.registry)?,
            (None, Some(ip)) => ((**ip).clone(), cfg.spec_base_dir.clone()),
            (None, None) => {
                return Err(format!("arm '{}': missing 'protocol' or 'inline_protocol'", aspec.id));
            }
        };
        let mut models = cfg.spec.models.clone();
        if let Some(ref mo) = aspec.model_override {
            models.default = Some(mo.clone());
        }
        let bin_override = aspec
            .bin_override
            .as_ref()
            .map(|p| if p.is_absolute() { p.clone() } else { cfg.spec_base_dir.join(p) })
            .or_else(|| cfg.default_bin_override.clone());
        let rctx = ResolveContext {
            base_dir: pdir.clone(),
            models,
            allow_unpinned: cfg.allow_unpinned,
            bin_override,
            vcs_rev_override: aspec.vcs_rev.clone(),
            registry: cfg.registry.clone(),
            env_vars: cfg.env_vars.clone(),
            allow_missing_bin: false,
        };
        let protocol = resolve_protocol(&pspec, &aspec.overrides, &rctx)?;
        let (arm_split, arm_tasks, arm_tsha) =
            if aspec.split_override.is_some() || aspec.task_ids_override.is_some() {
                select_tasks_for_selector(
                    &loaded,
                    &cfg.spec.selector,
                    aspec.split_override.or(cfg.split_override),
                    aspec.task_ids_override.as_deref(),
                    cfg.allow_test_split,
                    cfg.spec.seed,
                )?
            } else {
                (default_split, default_tasks.clone(), default_task_set_sha.clone())
            };
        let task_ids = arm_tasks.iter().map(|t| t.id.clone()).collect();
        arm_base_dirs.insert(aspec.id.clone(), pdir);
        arm_tasks_map.insert(aspec.id.clone(), arm_tasks);
        resolved_arms.push(ResolvedArm {
            id: aspec.id.clone(),
            protocol,
            split: arm_split,
            task_set_sha256: arm_tsha,
            task_ids,
            seed: aspec.seed_override.unwrap_or(cfg.spec.seed),
            budget: aspec.budget_override.clone().unwrap_or_else(|| cfg.spec.budget.clone()),
        });
    }

    let confound_report =
        validate_confounds(cfg.spec.level, &resolved_arms, &declared_factors, cfg.spec.budget.mode);
    if !confound_report.is_clean() && !cfg.allow_confounded {
        return Err(confound_report.format_error(cfg.spec.level));
    }

    let price_schedule = match cfg.price_schedule_path.clone().or_else(|| {
        cfg.spec.price_schedule.as_ref().map(|p| {
            if p.is_absolute() {
                p.clone()
            } else {
                cfg.spec_base_dir.join(p)
            }
        })
    }) {
        Some(p) => Some(PriceSchedule::load(&p)?),
        None => None,
    };

    let run_id = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let task_ids: Vec<String> = default_tasks.iter().map(|t| t.id.clone()).collect();
    let arm_ids: Vec<String> = resolved_arms.iter().map(|a| a.id.clone()).collect();
    let schedule = build_schedule(&task_ids, &arm_ids, trials, cfg.spec.seed, cfg.spec.schedule);
    let no_op = cfg.spec.level == AblationLevel::AcrossVersion
        && confound_report.identical_digest_arms.len() == resolved_arms.len() - 1;

    fs::create_dir_all(&cfg.out_dir)
        .map_err(|e| format!("mkdir {}: {e}", cfg.out_dir.display()))?;
    let mut arm_entries = Vec::with_capacity(resolved_arms.len());
    for arm in &resolved_arms {
        let receipt = arm.protocol.knob_applied_receipt()?;
        let audit_dir = cfg.out_dir.join("arms").join(&arm.id);
        write_atomic_file(
            &audit_dir.join("config.toml"),
            arm.protocol.materialized_config.as_bytes(),
        )?;
        write_atomic_file(
            &audit_dir.join("knob_applied.json"),
            format!("{}\n", serde_json::to_string_pretty(&receipt).map_err(|e| e.to_string())?)
                .as_bytes(),
        )?;
        arm_entries.push(ArmReportEntry {
            id: arm.id.clone(),
            protocol_id: arm.protocol.spec.version.protocol_id.clone(),
            semver_or_tag: arm.protocol.spec.version.semver_or_tag.clone(),
            class: arm.protocol.spec.class.as_label(),
            driver: arm.protocol.spec.driver.kind_str().into(),
            vcs_rev: arm.protocol.spec.version.vcs_rev.clone(),
            vcs_dirty: arm.protocol.spec.version.vcs_dirty,
            spec_hash: arm.protocol.spec_hash.clone(),
            resolved_digest: arm.protocol.resolved_digest.clone(),
            knob_applied_sha256: receipt.knob_applied_sha256,
            resolved_models: arm.protocol.resolved_models.clone(),
            effective_knobs: arm.protocol.effective_knobs.clone(),
            split: arm.split,
            task_set_sha256: arm.task_set_sha256.clone(),
        });
    }

    let (records, executed_trials, reused_trials, comparison) = if cfg.dry_run || no_op {
        (Vec::new(), 0, 0, None)
    } else {
        let exec = execute_ablation_schedule(
            cfg,
            &run_id,
            &resolved_arms,
            &arm_base_dirs,
            &arm_tasks_map,
            &schedule,
            price_schedule.as_ref(),
        )
        .await?;
        let mut model_by_candidate = BTreeMap::new();
        for arm in &resolved_arms {
            if let Some(m) = arm.protocol.primary_model_id() {
                model_by_candidate.insert(arm.id.clone(), m.to_string());
            }
        }
        let cmp = compare_records(
            &exec.0,
            &CompareOptions {
                baseline_id: Some(arm_ids[0].clone()),
                candidates: arm_ids.clone(),
                k: trials as usize,
                seed: cfg.spec.seed,
                gate: cfg.spec.gate.clone(),
                price_schedule,
                model_by_candidate,
                recompute_from_artifacts: true,
            },
        )?;
        (exec.0, exec.1, exec.2, Some(cmp))
    };

    let mut report = AblationReport {
        schema_version: EXPERIMENT_SPEC_SCHEMA_VERSION,
        experiment_id: cfg.spec.id.clone(),
        run_id,
        level: cfg.spec.level,
        hypothesis: cfg.spec.hypothesis.clone(),
        seed: cfg.spec.seed,
        trials,
        schedule_mode: cfg.spec.schedule,
        split: default_split,
        splits_sha256: loaded.splits_sha256,
        task_set_sha256: default_task_set_sha,
        task_ids,
        dry_run: cfg.dry_run,
        no_op,
        confounded: !confound_report.is_clean(),
        allow_confounded: cfg.allow_confounded,
        confound_reason: cfg.confound_reason.clone(),
        confounds: confound_report.findings,
        identical_digest_arms: confound_report.identical_digest_arms,
        arms: arm_entries,
        scheduled_trials: schedule.len(),
        executed_trials,
        reused_trials,
        comparison,
        store_export: None,
    };

    if cfg.export_store.is_some() || cfg.export_store_url_file.is_some() {
        let store = open_export_store(
            cfg.export_store.as_deref(),
            cfg.export_store_url_file.as_deref(),
            cfg.export_store_config.as_deref(),
        )?;
        let caller = Caller::agent(&cfg.export_store_principal)?;
        report.store_export =
            Some(export_ablation_to_store(&store, &caller, &report, &records).await?);
    }

    write_atomic_file(
        &cfg.out_dir.join("report.json"),
        format!("{}\n", serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?)
            .as_bytes(),
    )?;
    Ok(report)
}

async fn execute_ablation_schedule(
    cfg: &AblateRunConfig,
    run_id: &str,
    resolved_arms: &[ResolvedArm],
    arm_base_dirs: &BTreeMap<String, PathBuf>,
    arm_tasks_map: &BTreeMap<String, Vec<Task>>,
    schedule: &[ScheduledSlot],
    price_schedule: Option<&PriceSchedule>,
) -> Result<(Vec<EvalRecord>, usize, usize), String> {
    let results_path = cfg.out_dir.join("results.jsonl");
    let mut cached: HashMap<(String, String, String, u32), EvalRecord> = HashMap::new();
    if cfg.resume && results_path.is_file() {
        for r in read_records(&results_path)? {
            if let (Some(th), Some(rd)) = (r.task_hash.clone(), r.resolved_digest.clone()) {
                cached.insert((r.task_id.clone(), th, rd, r.trial), r);
            }
        }
    }
    let out_file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(cfg.resume)
        .truncate(!cfg.resume)
        .open(&results_path)
        .map_err(|e| format!("open {}: {e}", results_path.display()))?;
    let out_lock = Arc::new(Mutex::new(out_file));
    let mat_guard = tempfile::tempdir().map_err(|e| format!("materialize tempdir: {e}"))?;
    let artifacts_root = cfg.out_dir.join("artifacts").join(run_id);
    let arms_by_id: BTreeMap<&str, &ResolvedArm> =
        resolved_arms.iter().map(|a| (a.id.as_str(), a)).collect();

    let sem = Arc::new(Semaphore::new(cfg.jobs.max(1)));
    let mut set = JoinSet::new();
    let mut all_records = Vec::new();
    let mut reused = 0usize;
    let sched_arc = price_schedule.cloned().map(Arc::new);

    for slot in schedule {
        let arm = arms_by_id[slot.arm_id.as_str()];
        let Some(raw_task) = arm_tasks_map[&arm.id].iter().find(|t| t.id == slot.task_id) else {
            continue;
        };
        let th = raw_task.task_hash.clone().unwrap_or_default();
        let cache_key =
            (raw_task.id.clone(), th.clone(), arm.protocol.resolved_digest.clone(), slot.trial);
        if let Some(mut hit) = cached.get(&cache_key).cloned() {
            hit.candidate_id = arm.id.clone();
            all_records.push(hit);
            reused += 1;
            continue;
        }
        let contract = raw_task
            .deliverable_contract
            .clone()
            .unwrap_or_else(|| arm.protocol.spec.prompt_contract.clone());
        let mut task = raw_task.clone();
        task.prompt = contract.wrap_prompt(&raw_task.prompt);
        let (cand, driver) =
            build_arm_driver(arm, mat_guard.path(), &arm_base_dirs[&arm.id], &contract)?;
        let spec = SingleTrialSpec {
            run_id: run_id.to_string(),
            artifacts_root: artifacts_root.clone(),
            timeout_secs: arm.budget.timeout_secs,
            extra_env: cfg.extra_trial_env.clone(),
            task,
            candidate: cand,
            trial: slot.trial,
            driver,
            task_hash: Some(th),
            split: arm.split,
            model_id: arm.protocol.primary_model_id().map(str::to_string),
            protocol_id: Some(arm.protocol.spec.version.protocol_id.clone()),
            protocol_spec_hash: Some(arm.protocol.spec_hash.clone()),
            resolved_digest: Some(arm.protocol.resolved_digest.clone()),
        };
        let (sem, out_lock, sched_arc) = (sem.clone(), out_lock.clone(), sched_arc.clone());
        set.spawn(async move {
            let _permit = sem.acquire_owned().await.map_err(|e| e.to_string())?;
            let mut rec = run_single_trial(spec).await?;
            if let Some(ref ps) = sched_arc {
                let attr = attribute_record_cost(&rec, rec.model_id.as_deref(), Some(ps));
                rec.cost_source = Some(attr.usage_cost_source);
            }
            let line = serde_json::to_string(&rec).map_err(|e| e.to_string())?;
            writeln!(*out_lock.lock().await, "{line}")
                .map_err(|e| format!("write results.jsonl: {e}"))?;
            Ok::<EvalRecord, String>(rec)
        });
    }

    let mut executed = 0usize;
    while let Some(res) = set.join_next().await {
        all_records.push(res.map_err(|e| format!("ablation trial panicked: {e}"))??);
        executed += 1;
    }
    all_records.sort_by(|a, b| {
        (&a.task_id, &a.candidate_id, a.trial).cmp(&(&b.task_id, &b.candidate_id, b.trial))
    });
    Ok((all_records, executed, reused))
}

/// Renders a concise human-readable [`AblationReport`].
pub fn format_ablation_report(rep: &AblationReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Ablation '{}' [{} / {}] run_id={} split={} tasks={} trials={} scheduled={} executed={} reused={}",
        rep.experiment_id,
        rep.level.short_code().to_uppercase(),
        rep.level.as_str(),
        rep.run_id,
        rep.split.map_or("none", CorpusSplit::as_str),
        rep.task_ids.len(),
        rep.trials,
        rep.scheduled_trials,
        rep.executed_trials,
        rep.reused_trials,
    );
    if rep.confounded {
        let reason = rep.confound_reason.as_deref().unwrap_or("no reason provided");
        let _ = writeln!(
            out,
            "WARNING: CONFOUNDED (--allow-confounded; reason: {reason}) — {} finding(s):",
            rep.confounds.len()
        );
        for f in &rep.confounds {
            let _ = writeln!(out, "  - [{:?}] arm '{}': {}", f.code, f.arm_id, f.message);
        }
    }
    if rep.no_op {
        out.push_str("NO-OP: identical resolved protocol — 0 trials needed.\n");
    } else if rep.dry_run {
        out.push_str("DRY-RUN: validation passed — 0 trials executed.\n");
    }
    out.push_str("\nResolved Arms:\n");
    for a in &rep.arms {
        let _ = writeln!(
            out,
            "  {} ({}@{}, class={}, driver={}): spec_hash={} resolved_digest={}",
            a.id,
            a.protocol_id,
            a.semver_or_tag,
            a.class,
            a.driver,
            &a.spec_hash[..12.min(a.spec_hash.len())],
            &a.resolved_digest[..12.min(a.resolved_digest.len())],
        );
    }
    if let Some(ref cmp) = rep.comparison {
        out.push('\n');
        out.push_str(&format_paired_compare_report(cmp));
    }
    if let Some(ref ex) = rep.store_export {
        let _ = writeln!(
            out,
            "\nStore Export: run={} (wrote {} run, {} trial, {} comparison; {} skipped existing)",
            ex.run_node_id,
            ex.runs_written,
            ex.trials_written,
            ex.comparisons_written,
            ex.skipped_existing,
        );
    }
    out
}
