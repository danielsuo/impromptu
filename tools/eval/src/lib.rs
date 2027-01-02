//! Minimal, zero-Google-dependency evaluation runner (`TASK.md` -> isolated trial ->
//! `results.jsonl`) and pure summary/diff reducers.

#![forbid(unsafe_code)]

pub mod ablate;
pub mod analytics;
pub mod analytics_fmt;
pub mod compaction_suite;
pub mod compare;
pub mod harbor;
pub mod protocol_spec;
pub mod report;
pub mod runner;
pub mod skill_suite;
pub mod stats;
mod store;
pub mod store_export;
pub mod types;

pub use ablate::*;
pub use analytics::*;
pub use analytics_fmt::*;
pub use compaction_suite::{
    compaction_eval_workloads, format_compaction_scorecard, run_compaction_eval,
    write_compaction_eval_artifacts, CompactionCaseOutcome, CompactionEvalConfig,
    CompactionScorecard, CompactionStrategyScore,
};
pub use compare::*;
pub use harbor::*;
pub use protocol_spec::*;
pub use report::*;
pub use runner::*;
pub use skill_suite::*;
pub use stats::*;
pub use store::quote_arg as shell_quote;
pub use store::*;
pub use store_export::*;
pub use types::*;

use impromptu_core::agent::wire::UsageCostSource;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;

pub const DEFAULT_TIMEOUT_SECS: u64 = 900;

/// Eval-only `lead` prompt instruction appended when materializing `imp/recipes/store_swarm.toml`
/// for multi-agent evaluation harnesses so production swarm recipes stay free of `final-response`
/// capture prose.
pub const SWARM_EVAL_FINAL_RESPONSE_OVERLAY: &str = "- Eval triad capture: when a task reaches `status:approved` (after `review_gate` quorum is satisfied via `task_review`), read the task thread (`store_conversation(node_id=\"<id>\")`) and copy the verified worker report content verbatim into `node_put(id=\"final-response\", tags=[\"response\"], body={\"task_id\":\"<id>\",\"content\":\"<verbatim worker report>\"})` — NEVER summarize, paraphrase, shorten, or drop cited file paths, exact symbol/field names, line numbers, or sub-question details — before calling `task_update(task_id=\"<id>\", status=\"done\", comment=\"...\")`.";

/// Appends [`SWARM_EVAL_FINAL_RESPONSE_OVERLAY`] idempotently to a swarm `lead` system prompt.
pub fn apply_swarm_eval_final_response_overlay(lead_prompt: &str) -> String {
    if lead_prompt.contains("id=\"final-response\"") {
        return lead_prompt.to_string();
    }
    let trimmed = lead_prompt.trim_end();
    if trimmed.is_empty() {
        format!("{SWARM_EVAL_FINAL_RESPONSE_OVERLAY}\n")
    } else {
        format!("{trimmed}\n{SWARM_EVAL_FINAL_RESPONSE_OVERLAY}\n")
    }
}

macro_rules! deref {
    ($ty:ty => $target:ty, $field:ident) => {
        impl Deref for $ty {
            type Target = $target;
            fn deref(&self) -> &Self::Target {
                &self.$field
            }
        }
    };
    ($ty:ty => mut $target:ty, $field:ident) => {
        deref!($ty => $target, $field);
        impl DerefMut for $ty {
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.$field
            }
        }
    };
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvSpec {
    pub setup: Option<String>,
    pub exec: Option<String>,
    pub teardown: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Code,
    Response,
    Agentic,
    #[serde(untagged)]
    Other(String),
}

impl TaskKind {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "" => Err("task kind must not be empty".into()),
            s => Ok(match s.to_ascii_lowercase().as_str() {
                "code" => Self::Code,
                "response" => Self::Response,
                "agentic" => Self::Agentic,
                _ => Self::Other(s.into()),
            }),
        }
    }
    pub fn as_str(&self) -> &str {
        match self {
            Self::Code => "code",
            Self::Response => "response",
            Self::Agentic => "agentic",
            Self::Other(s) => s,
        }
    }
}

impl fmt::Display for TaskKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskFrontmatter {
    pub id: String,
    pub kind: TaskKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub timeout_secs: Option<u64>,
    pub env: EnvSpec,
    pub grade: String,
    pub rubric: Vec<String>,
    pub source: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "GradeMode::is_default")]
    pub grade_mode: GradeMode,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub verifier_env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env_vars: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<CorpusSplit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliverable_contract: Option<DeliverableContract>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<BTreeMap<TaskDimension, u8>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub fm: TaskFrontmatter,
    pub prompt: String,
    pub task_dir: PathBuf,
}
deref!(Task => mut TaskFrontmatter, fm);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskCategory {
    #[default]
    Coding,
    Ui,
    ArchitectureDocs,
    Review,
    DebuggingTriage,
    Vision,
    #[serde(untagged)]
    Other(String),
}

impl TaskCategory {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("task category must not be empty".into());
        }
        Ok(match s.to_ascii_lowercase().replace('-', "_").as_str() {
            "coding" | "code" | "perf" | "optimization" => Self::Coding,
            "ui" | "frontend" | "ux" | "web_ui" => Self::Ui,
            "architecture_docs" | "architecture" | "arch" | "docs" | "design" | "spec" => {
                Self::ArchitectureDocs
            }
            "review" | "code_review" => Self::Review,
            "debugging_triage" | "debugging" | "debug" | "triage" | "incident" => {
                Self::DebuggingTriage
            }
            "vision" | "multimodal" | "image" | "screenshot" => Self::Vision,
            _ => Self::Other(s.to_ascii_lowercase()),
        })
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Coding => "coding",
            Self::Ui => "ui",
            Self::ArchitectureDocs => "architecture_docs",
            Self::Review => "review",
            Self::DebuggingTriage => "debugging_triage",
            Self::Vision => "vision",
            Self::Other(s) => s,
        }
    }
}

impl fmt::Display for TaskCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub id: String,
    pub cmd: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhaseLatencyBreakdown {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boot_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llm_wait_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ms_sum: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub ttft_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_test_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_rework_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_overhead_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QualityTelemetry {
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub review_rounds: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub changes_requested_rounds: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub defects_p0: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub defects_p1: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub defects_p2: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub defects_p3: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_errors: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cas_errors: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub turn_denied: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub retry_loops: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_thought: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_category: Option<String>,
}

/// Trust provenance for token/cost/turn totals recorded in [`TelemetrySummary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeteringSource {
    /// Authoritative runner-owned ledger stored outside candidate-writable scratch.
    RuntimeLedger,
    /// Parsed from candidate-writable stdout, `$EVAL_TELEMETRY_FILE`, or scratch state.
    SelfReported,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetrySummary {
    pub tokens_in: Option<u64>,
    pub tokens_cached: Option<u64>,
    pub tokens_out: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_thought: Option<u64>,
    pub cost_usd: Option<f64>,
    pub turns: Option<u64>,
    pub tape_path: Option<String>,
    pub trajectory_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phases: Option<PhaseLatencyBreakdown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<QualityTelemetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metering_source: Option<MeteringSource>,
}

fn d_true() -> bool {
    true
}
fn d_one() -> u32 {
    1
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EvalRecord {
    pub run_id: String,
    pub task_id: String,
    pub kind: TaskKind,
    pub candidate_id: String,
    #[serde(default = "d_one")]
    pub trial: u32,
    pub passed: bool,
    #[serde(default = "d_true")]
    pub setup_ok: bool,
    pub candidate_exit_code: Option<i32>,
    pub grade_exit_code: Option<i32>,
    pub timed_out: bool,
    pub wall_ms: u64,
    pub artifact_dir: String,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<CorpusSplit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_spec_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TrialOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_domain: Option<FaultDomain>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<CriterionResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria_passed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dense_score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_source: Option<UsageCostSource>,
    #[serde(flatten)]
    pub telemetry: TelemetrySummary,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CandidateReport {
    pub candidate_id: String,
    pub tasks: usize,
    pub trials: usize,
    pub passed: usize,
    pub pass_at_1: f64,
    pub pass_all_k: f64,
    pub wall_ms_median: u64,
    pub wall_ms_p95: u64,
    pub mean_tokens_in: Option<f64>,
    pub mean_tokens_cached: Option<f64>,
    pub mean_tokens_out: Option<f64>,
    pub mean_cost_usd: Option<f64>,
    /// Trials passed and graded per criterion id, for graders that report named criteria.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub criteria: BTreeMap<String, (usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskCandidateStatus {
    Pass,
    Partial,
    Timeout,
    SetupFail,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KindCandidateReport {
    pub kind: TaskKind,
    #[serde(flatten)]
    pub report: CandidateReport,
}
deref!(KindCandidateReport => CandidateReport, report);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskCandidateReport {
    pub task_id: String,
    #[serde(default)]
    pub kind: TaskKind,
    pub candidate_id: String,
    pub trials: usize,
    pub passed: usize,
    pub status: TaskCandidateStatus,
    pub candidate_exit_code: Option<i32>,
    pub grade_exit_code: Option<i32>,
    pub wall_ms_median: u64,
    pub wall_ms_mean: f64,
    pub mean_tokens_in: Option<f64>,
    pub mean_tokens_cached: Option<f64>,
    pub mean_tokens_out: Option<f64>,
    pub mean_turns: Option<f64>,
    pub mean_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalReport {
    pub candidates: Vec<CandidateReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_kind: Vec<KindCandidateReport>,
    pub per_task: Vec<TaskCandidateReport>,
}

#[derive(Debug, Clone, Default)]
pub struct RunConfig {
    pub tasks_dir: PathBuf,
    pub candidates: Vec<Candidate>,
    pub trials: u32,
    pub jobs: usize,
    pub out_path: PathBuf,
    pub resume: bool,
    pub filter: Option<String>,
    pub task_ids: Vec<String>,
    pub tags: Vec<String>,
    pub kind: Option<TaskKind>,
    pub after_trial_cmd: Option<String>,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CandidateSpec {
    pub id: String,
    pub runner: Option<String>,
    pub model: Option<String>,
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub config: BTreeMap<String, toml::Value>,
    pub cmd: Option<String>,
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, toml::Value>,
    pub spec_hash: Option<String>,
}

impl CandidateSpec {
    pub fn fingerprint(&self) -> String {
        let raw = serde_json::json!({
            "runner": self.runner, "model": self.model, "revision": self.revision, "skills": self.skills,
            "config": self.config, "cmd": self.cmd, "command": self.command, "args": self.args, "env": self.env,
        })
        .to_string();
        hex::encode(Sha256::digest(raw.as_bytes()))
    }
    pub fn with_computed_hash(mut self) -> Self {
        self.spec_hash = Some(self.fingerprint());
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GridCell {
    #[serde(flatten)]
    pub record: EvalRecord,
    pub wall_secs: Option<f64>,
    pub boot_ms: Option<u64>,
    pub ready_ms: Option<u64>,
    pub steps: Option<u64>,
    pub tool_calls: Option<u64>,
    pub tool_errors: Option<u64>,
    pub done_reason: Option<String>,
    #[serde(alias = "experiment_id")]
    pub eval_id: Option<String>,
    pub timestamp: Option<String>,
    pub spec_hash: Option<String>,
}
deref!(GridCell => mut EvalRecord, record);

impl GridCell {
    pub fn from_eval_record(rec: &EvalRecord, timestamp: String) -> Self {
        Self {
            record: rec.clone(),
            wall_secs: Some(rec.wall_ms as f64 / 1000.0),
            timestamp: Some(timestamp),
            ..Self::default()
        }
    }
    pub fn effective_wall_ms(&self) -> u64 {
        if self.wall_ms > 0 {
            self.wall_ms
        } else {
            self.wall_secs.map_or(0, |s| (s * 1000.0).round().max(0.0) as u64)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GridTaskStatus {
    Active,
    Retired,
}

impl GridTaskStatus {
    pub fn as_str(self) -> &'static str {
        ["active", "retired"][self as usize]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridTaskEntry {
    pub task_id: String,
    pub kind: TaskKind,
    pub status: GridTaskStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct EvalGrid {
    pub grid_dir: PathBuf,
    pub candidates: BTreeMap<String, CandidateSpec>,
    pub tasks: BTreeMap<String, GridTaskEntry>,
    pub cells: Vec<GridCell>,
}

#[derive(Debug, Clone, Default)]
pub struct GridSliceQuery {
    pub candidates: Vec<String>,
    pub task_ids: Vec<String>,
    pub tags: Vec<String>,
    pub filter: Option<String>,
    pub runner: Option<String>,
    pub model: Option<String>,
    pub revision: Option<String>,
    pub skills: Vec<String>,
    pub kind: Option<TaskKind>,
    pub since: Option<String>,
    pub active_only: bool,
}

#[derive(Debug, Clone, Default, clap::Args)]
pub struct TaskFilterArgs {
    #[arg(long, alias = "dataset")]
    pub tasks: Option<PathBuf>,
    #[arg(long = "task", value_delimiter = ',')]
    pub task_ids: Vec<String>,
    #[arg(long = "tag", value_delimiter = ',')]
    pub tags: Vec<String>,
    #[arg(long)]
    pub filter: Option<String>,
    #[arg(long, value_parser = TaskKind::parse)]
    pub kind: Option<TaskKind>,
}

#[derive(Debug, Clone, Default, clap::Args)]
pub struct GridFilterArgs {
    #[arg(long, value_delimiter = ',')]
    pub candidates: Vec<String>,
    #[arg(long)]
    pub runner: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub revision: Option<String>,
    #[arg(long, value_delimiter = ',')]
    pub skills: Vec<String>,
    #[arg(long)]
    pub since: Option<String>,
    #[arg(long)]
    pub active_only: bool,
}

impl GridFilterArgs {
    pub fn into_query(
        self,
        task_ids: Vec<String>,
        tags: Vec<String>,
        filter: Option<String>,
        kind: Option<TaskKind>,
    ) -> GridSliceQuery {
        GridSliceQuery {
            candidates: self.candidates,
            task_ids,
            tags,
            filter,
            runner: self.runner,
            model: self.model,
            revision: self.revision,
            skills: self.skills,
            kind,
            since: self.since,
            active_only: self.active_only,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GridCandidateSummary {
    pub candidate_id: String,
    pub runner: Option<String>,
    pub model: Option<String>,
    pub revision: Option<String>,
    pub skills: Vec<String>,
    pub config: BTreeMap<String, toml::Value>,
    pub spec_hash: Option<String>,
    pub completed_cells: usize,
    pub active_tasks: usize,
    pub retired_tasks: usize,
    pub report: CandidateReport,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GridMatrixRow {
    pub task_id: String,
    pub kind: TaskKind,
    pub status: GridTaskStatus,
    pub cells: BTreeMap<String, Option<TaskCandidateReport>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GridReport {
    pub candidates: Vec<String>,
    pub total_tasks: usize,
    pub active_tasks: usize,
    pub retired_tasks: usize,
    pub intersection_task_ids: Vec<String>,
    pub full_summary: Vec<GridCandidateSummary>,
    pub intersection_summary: Vec<CandidateReport>,
    pub matrix: Vec<GridMatrixRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateDelta {
    pub baseline_id: String,
    pub candidate_id: String,
    pub shared_tasks: usize,
    pub baseline_pass_at_1: f64,
    pub candidate_pass_at_1: f64,
    pub delta_pass_at_1: f64,
    pub delta_wall_ms_median: i64,
    pub delta_mean_tokens_in: Option<f64>,
    pub delta_mean_tokens_out: Option<f64>,
    pub improved_tasks: Vec<String>,
    pub regressed_tasks: Vec<String>,
    pub unchanged_tasks: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GridCompareReport {
    pub grid: GridReport,
    pub deltas: Vec<CandidateDelta>,
}

#[derive(Debug, Clone, Default)]
pub struct GridRunConfig {
    pub grid_dir: PathBuf,
    pub tasks_dir: PathBuf,
    pub candidates: Vec<CandidateSpec>,
    pub trials: u32,
    pub jobs: usize,
    pub filter: Option<String>,
    pub task_ids: Vec<String>,
    pub tags: Vec<String>,
    pub kind: Option<TaskKind>,
    pub force: bool,
    pub after_trial_cmd: Option<String>,
    pub timeout_secs: Option<u64>,
    pub external_completed: BTreeMap<(String, String, u32), Option<String>>,
}

#[cfg(test)]
mod overlay_tests {
    use super::*;

    #[test]
    fn apply_swarm_eval_final_response_overlay_is_idempotent() {
        let base = "Role: lead.\n- Complete approved tasks.\n";
        let once = apply_swarm_eval_final_response_overlay(base);
        assert!(once.starts_with("Role: lead.\n- Complete approved tasks.\n"));
        assert_eq!(once.matches("id=\"final-response\"").count(), 1);
        let twice = apply_swarm_eval_final_response_overlay(&once);
        assert_eq!(once, twice);
        assert_eq!(
            apply_swarm_eval_final_response_overlay("  \n"),
            format!("{SWARM_EVAL_FINAL_RESPONSE_OVERLAY}\n")
        );
    }
}
