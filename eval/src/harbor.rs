//! Strict, OSS-pure Harbor `schema_version = "1.4"` task bundle and `splits.toml` reader,
//! validator, canonical `task_hash` verifier, split-lock guard, and reward-output parser.

use crate::types::{
    canonical_json_ascii, is_sha256_hex, is_valid_env_key, is_valid_harbor_task_id, sha256_hex,
    summarize_criteria, toml_to_json_value, CorpusSplit, CriterionResult, DeliverableContract,
    FaultDomain, GradeMode, TaskDimension, TrialOutcome,
};
use crate::{shell_quote, EnvSpec, Task, TaskFrontmatter, TaskKind};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const HARBOR_SCHEMA_VERSION: &str = "1.4";
pub const SPLITS_SCHEMA_VERSION: &str = "1.0";
const TASK_HASH_PREFIX: &[u8] = b"impromptu-standard-v2-task-hash\n";

/// OSS-safe oracle/solution leak substrings rejected inside active `instruction.md` prompts.
const ORACLE_LEAK_SUBSTRINGS: &[&str] = &[
    "held_out.patch",
    "solution.patch",
    "solution/solve.sh",
    "tests/defects.md",
    "tests/calibration.json",
    "tests/oracle_meta.json",
    "tests/test.sh",
    "tests/rubric.json",
];

/// OSS-safe runner-only identifier tokens rejected on word boundaries inside active prompts.
const ORACLE_LEAK_TOKENS: &[&str] = &["EVAL_TASK_DIR", "EVAL_GRID_DB", "EVAL_SCORE_FILE"];

/// Oracle filenames forbidden anywhere under `environment/`.
const FORBIDDEN_ENV_FILES: &[&str] = &[
    "held_out.patch",
    "solution.patch",
    "solve.sh",
    "oracle_meta.json",
    "defects.md",
    "calibration.json",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarborTaskStatus {
    Active,
    Quarantined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarborTaskKind {
    Code,
    Response,
    Agentic,
}

impl HarborTaskKind {
    pub fn to_task_kind(self) -> TaskKind {
        match self {
            Self::Code => TaskKind::Code,
            Self::Response => TaskKind::Response,
            Self::Agentic => TaskKind::Agentic,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarborCategory {
    Coding,
    Ui,
    ArchitectureDocs,
    Review,
    DebuggingTriage,
    Vision,
}

impl HarborCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coding => "coding",
            Self::Ui => "ui",
            Self::ArchitectureDocs => "architecture_docs",
            Self::Review => "review",
            Self::DebuggingTriage => "debugging_triage",
            Self::Vision => "vision",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarborDifficulty {
    Easy,
    Medium,
    Hard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarborSizeBucket {
    Small,
    Medium,
    Large,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HarborNetworkMode {
    #[serde(rename = "no-network")]
    NoNetwork,
    #[serde(rename = "public")]
    Public,
    #[serde(rename = "allowlist")]
    Allowlist,
}

/// Strict `[metadata.dimensions]` table: all 9 keys required, each in `{0, 1, 2}`, `>= 1` non-zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarborDimensions {
    pub agency_calibration: u8,
    pub ambiguity_escalation: u8,
    pub context_pressure: u8,
    pub cross_file_coordination: u8,
    pub disjoint_decomposition: u8,
    pub fault_resilience: u8,
    pub multi_feedback_recovery: u8,
    pub review_rejection_loops: u8,
    pub verification_rigor: u8,
}

impl HarborDimensions {
    pub fn to_map(self) -> BTreeMap<TaskDimension, u8> {
        BTreeMap::from([
            (TaskDimension::AgencyCalibration, self.agency_calibration),
            (TaskDimension::AmbiguityEscalation, self.ambiguity_escalation),
            (TaskDimension::ContextPressure, self.context_pressure),
            (TaskDimension::CrossFileCoordination, self.cross_file_coordination),
            (TaskDimension::DisjointDecomposition, self.disjoint_decomposition),
            (TaskDimension::FaultResilience, self.fault_resilience),
            (TaskDimension::MultiFeedbackRecovery, self.multi_feedback_recovery),
            (TaskDimension::ReviewRejectionLoops, self.review_rejection_loops),
            (TaskDimension::VerificationRigor, self.verification_rigor),
        ])
    }

    pub fn validate(&self, task_id: &str) -> Result<(), String> {
        let mut any_nonzero = false;
        for (dim, val) in self.to_map() {
            if val > 2 {
                return Err(format!(
                    "task '{task_id}': metadata.dimensions.{dim} must be in {{0, 1, 2}}, got {val}"
                ));
            }
            if val > 0 {
                any_nonzero = true;
            }
        }
        if !any_nonzero {
            return Err(format!(
                "task '{task_id}': metadata.dimensions must have at least one non-zero value"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarborTaskSection {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub authors: Vec<toml::Value>,
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// `[metadata]` table: typed required Impromptu fields plus opaque downstream keys preserved
/// verbatim in `extra` (matching Harbor `1.4`'s open metadata map).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarborMetadata {
    pub id: String,
    pub status: HarborTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<CorpusSplit>,
    pub source_corpus: String,
    pub source_origin: String,
    pub source_suite: String,
    pub kind: HarborTaskKind,
    pub category: HarborCategory,
    pub difficulty: HarborDifficulty,
    pub language: String,
    pub base_rev: String,
    pub deliverable_contract: String,
    pub grader_kind: String,
    pub has_held_out_patch: bool,
    pub has_solution: bool,
    pub has_calibration: bool,
    pub has_rubric: bool,
    pub rubric_count: usize,
    pub source_timeout_secs: u64,
    pub timeout_sec: f64,
    pub size_bucket: HarborSizeBucket,
    pub primary_dimension: TaskDimension,
    pub tags: Vec<String>,
    pub task_hash: String,
    pub dimensions: HarborDimensions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution_files_touched: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution_dirs_touched: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarborVerifierSection {
    pub timeout_sec: f64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarborAgentSection {
    pub timeout_sec: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarborEnvironmentSection {
    pub build_timeout_sec: f64,
    pub os: String,
    pub cpus: u32,
    pub memory_mb: u64,
    pub storage_mb: u64,
    pub gpus: u32,
    pub network_mode: HarborNetworkMode,
    #[serde(default)]
    pub mcp_servers: Vec<toml::Value>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarborSolutionSection {
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Strict Harbor `1.4` `task.toml` root configuration (rejects unknown root/section keys).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarborTaskConfig {
    pub schema_version: String,
    pub source: String,
    pub task: HarborTaskSection,
    pub metadata: HarborMetadata,
    pub verifier: HarborVerifierSection,
    pub agent: HarborAgentSection,
    pub environment: HarborEnvironmentSection,
    #[serde(default)]
    pub solution: HarborSolutionSection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RubricFile {
    rubric: Vec<String>,
}

/// Validation options for loading Harbor `1.4` bundles and corpora.
#[derive(Debug, Clone)]
pub struct HarborLoadOptions {
    pub verify_task_hash: bool,
    pub check_instruction_leaks: bool,
    /// Additional downstream-supplied substring leak markers (kept empty in OSS defaults).
    pub extra_leak_patterns: Vec<String>,
    /// Allow loading a bundle whose `metadata.status == "quarantined"`.
    pub allow_quarantined: bool,
}

impl Default for HarborLoadOptions {
    fn default() -> Self {
        Self {
            verify_task_hash: true,
            check_instruction_leaks: true,
            extra_leak_patterns: Vec::new(),
            allow_quarantined: false,
        }
    }
}

/// Validated Harbor `1.4` task bundle on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct HarborTaskBundle {
    pub id: String,
    pub task_dir: PathBuf,
    pub config: HarborTaskConfig,
    pub instruction: String,
    pub deliverable_contract: DeliverableContract,
    pub rubric: Vec<String>,
    pub has_setup: bool,
    pub has_teardown: bool,
    pub has_test_sh: bool,
    pub computed_task_hash: String,
}

impl HarborTaskBundle {
    /// Converts this validated Harbor `1.4` bundle into a native [`Task`] with
    /// [`GradeMode::HarborReward`] and zero legacy `TASK.md` shim files.
    pub fn to_task(&self) -> Task {
        let env_dir = self.task_dir.join("environment");
        let setup = self
            .has_setup
            .then(|| format!("bash {}", shell_quote(&env_dir.join("setup.sh").to_string_lossy())));
        let teardown = self.has_teardown.then(|| {
            format!("bash {}", shell_quote(&env_dir.join("teardown.sh").to_string_lossy()))
        });
        let grade = "bash \"$TEST_DIR/test.sh\"".to_string();
        let agent_timeout = ceil_timeout_secs(self.config.agent.timeout_sec);
        let verifier_timeout = ceil_timeout_secs(self.config.verifier.timeout_sec);
        let source = serde_json::json!({
            "format": "harbor",
            "schema_version": self.config.schema_version,
            "source": self.config.source,
            "source_corpus": self.config.metadata.source_corpus,
            "source_origin": self.config.metadata.source_origin,
            "source_suite": self.config.metadata.source_suite,
            "base_rev": self.config.metadata.base_rev,
            "grader_kind": self.config.metadata.grader_kind,
            "primary_dimension": self.config.metadata.primary_dimension,
        });
        Task {
            fm: TaskFrontmatter {
                id: self.id.clone(),
                kind: self.config.metadata.kind.to_task_kind(),
                category: Some(self.config.metadata.category.as_str().to_string()),
                tags: self.config.metadata.tags.clone(),
                timeout_secs: Some(agent_timeout),
                env: EnvSpec { setup, exec: None, teardown },
                grade,
                rubric: self.rubric.clone(),
                source: Some(source),
                grade_timeout_secs: Some(verifier_timeout),
                grade_mode: GradeMode::HarborReward,
                verifier_env: self.config.verifier.env.clone(),
                env_vars: self.config.environment.env.clone(),
                task_hash: Some(self.computed_task_hash.clone()),
                split: self.config.metadata.split,
                deliverable_contract: Some(self.deliverable_contract.clone()),
                dimensions: Some(self.config.metadata.dimensions.to_map()),
            },
            prompt: self.instruction.trim().to_string(),
            task_dir: self.task_dir.clone(),
        }
    }
}

fn ceil_timeout_secs(secs: f64) -> u64 {
    let c = secs.ceil();
    if c >= u64::MAX as f64 {
        u64::MAX
    } else {
        (c as u64).max(1)
    }
}

/// `[meta]` section of `splits.toml`. Required keys are strictly checked; opaque downstream
/// provenance keys are preserved in `extra`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitsMeta {
    pub schema_version: String,
    pub corpus_version: String,
    pub seed: String,
    pub algorithm: String,
    pub total_active: usize,
    pub dev_count: usize,
    pub test_count: usize,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitsLists {
    pub dev: Vec<String>,
    pub test: Vec<String>,
}

/// Frozen `splits.toml` partition manifest (rejects unknown root and `[splits]` keys).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitsFile {
    pub meta: SplitsMeta,
    pub splits: SplitsLists,
}

impl SplitsFile {
    pub fn parse_str(raw: &str, label: &str) -> Result<Self, String> {
        let parsed: Self =
            toml::from_str(raw).map_err(|e| format!("invalid splits.toml in {label}: {e}"))?;
        parsed.validate(label)?;
        Ok(parsed)
    }

    pub fn load(path: &Path) -> Result<(Self, String), String> {
        let meta =
            fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlink splits.toml: {}", path.display()));
        }
        let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let raw = std::str::from_utf8(&bytes)
            .map_err(|e| format!("splits.toml {} is not valid UTF-8: {e}", path.display()))?;
        let parsed = Self::parse_str(raw, &path.display().to_string())?;
        Ok((parsed, sha256_hex(&bytes)))
    }

    pub fn validate(&self, label: &str) -> Result<(), String> {
        if self.meta.schema_version != SPLITS_SCHEMA_VERSION {
            return Err(format!(
                "{label}: unsupported splits.toml schema_version '{}' (expected '{SPLITS_SCHEMA_VERSION}')",
                self.meta.schema_version
            ));
        }
        let dev_set = check_split_list(label, "dev", &self.splits.dev)?;
        let test_set = check_split_list(label, "test", &self.splits.test)?;
        let overlap: Vec<&str> = dev_set.intersection(&test_set).copied().collect();
        if !overlap.is_empty() {
            return Err(format!(
                "{label}: dev and test splits overlap on {} task(s): [{}]",
                overlap.len(),
                overlap.join(", ")
            ));
        }
        if self.splits.dev.len() != self.meta.dev_count {
            return Err(format!(
                "{label}: meta.dev_count ({}) != splits.dev length ({})",
                self.meta.dev_count,
                self.splits.dev.len()
            ));
        }
        if self.splits.test.len() != self.meta.test_count {
            return Err(format!(
                "{label}: meta.test_count ({}) != splits.test length ({})",
                self.meta.test_count,
                self.splits.test.len()
            ));
        }
        let sum = self.meta.dev_count.saturating_add(self.meta.test_count);
        if sum != self.meta.total_active {
            return Err(format!(
                "{label}: meta.total_active ({}) != dev_count + test_count ({sum})",
                self.meta.total_active
            ));
        }
        Ok(())
    }

    pub fn split_of(&self, task_id: &str) -> Option<CorpusSplit> {
        if self.splits.dev.iter().any(|id| id == task_id) {
            Some(CorpusSplit::Dev)
        } else if self.splits.test.iter().any(|id| id == task_id) {
            Some(CorpusSplit::Test)
        } else {
            None
        }
    }

    pub fn to_map(&self) -> BTreeMap<String, CorpusSplit> {
        let mut out = BTreeMap::new();
        for id in &self.splits.dev {
            out.insert(id.clone(), CorpusSplit::Dev);
        }
        for id in &self.splits.test {
            out.insert(id.clone(), CorpusSplit::Test);
        }
        out
    }
}

fn check_split_list<'a>(
    label: &str,
    name: &str,
    ids: &'a [String],
) -> Result<BTreeSet<&'a str>, String> {
    let mut seen = BTreeSet::new();
    let mut dups = Vec::new();
    for id in ids {
        if !is_valid_harbor_task_id(id) {
            return Err(format!("{label}: invalid task id '{id}' in splits.{name}"));
        }
        if !seen.insert(id.as_str()) {
            dups.push(id.as_str());
        }
    }
    if !dups.is_empty() {
        return Err(format!(
            "{label}: duplicate task id(s) in splits.{name}: [{}]",
            dups.join(", ")
        ));
    }
    Ok(seen)
}

/// Enforces the fail-closed `test`-split guard unless `allow_test_split` is explicitly `true`.
pub fn enforce_split_lock(
    requested_split: Option<CorpusSplit>,
    tasks: &[Task],
    splits: Option<&SplitsFile>,
    allow_test_split: bool,
) -> Result<(), String> {
    if allow_test_split {
        return Ok(());
    }
    if requested_split == Some(CorpusSplit::Test) {
        return Err(
            "refusing to run against held-out 'test' split without explicit --allow-test-split"
                .into(),
        );
    }
    let split_map = splits.map(SplitsFile::to_map);
    let mut blocked = Vec::new();
    for t in tasks {
        let in_test = t.split == Some(CorpusSplit::Test)
            || split_map.as_ref().and_then(|m| m.get(&t.id)).copied() == Some(CorpusSplit::Test);
        if in_test {
            blocked.push(t.id.clone());
        }
    }
    if !blocked.is_empty() {
        blocked.sort();
        let preview: Vec<&str> = blocked.iter().take(8).map(String::as_str).collect();
        let suffix = if blocked.len() > 8 { ", ..." } else { "" };
        return Err(format!(
            "refusing to run {} held-out 'test'-split task(s) [{}{suffix}] without explicit \
             --allow-test-split",
            blocked.len(),
            preview.join(", ")
        ));
    }
    Ok(())
}

/// Validated Harbor `1.4` corpus (`splits.toml` + `tasks/<task_id>/`).
#[derive(Debug, Clone, PartialEq)]
pub struct HarborCorpus {
    pub root: PathBuf,
    pub splits: SplitsFile,
    pub splits_sha256: String,
    pub tasks: Vec<HarborTaskBundle>,
}

impl HarborCorpus {
    /// Returns native [`Task`]s for `split` (defaulting to `dev` when `None`), enforcing the
    /// `test`-split lock unless `allow_test_split` is `true`.
    pub fn select_tasks(
        &self,
        split: Option<CorpusSplit>,
        allow_test_split: bool,
    ) -> Result<Vec<Task>, String> {
        let target = split.unwrap_or(CorpusSplit::Dev);
        if target == CorpusSplit::Test && !allow_test_split {
            return Err(
                "refusing to select held-out 'test' split without explicit --allow-test-split"
                    .into(),
            );
        }
        let tasks: Vec<Task> = self
            .tasks
            .iter()
            .filter(|b| b.config.metadata.split == Some(target))
            .map(HarborTaskBundle::to_task)
            .collect();
        enforce_split_lock(Some(target), &tasks, Some(&self.splits), allow_test_split)?;
        Ok(tasks)
    }

    pub fn all_tasks(&self) -> Vec<Task> {
        self.tasks.iter().map(HarborTaskBundle::to_task).collect()
    }
}

/// Returns `true` when `path` looks like a Harbor `1.4` corpus root (`splits.toml` + `tasks/`).
pub fn is_harbor_corpus_root(path: &Path) -> bool {
    path.is_dir() && path.join("splits.toml").is_file() && path.join("tasks").is_dir()
}

/// Loads and validates a single Harbor `1.4` bundle directory with default strict options.
pub fn load_harbor_task(task_dir: &Path) -> Result<HarborTaskBundle, String> {
    load_harbor_task_with_options(task_dir, &HarborLoadOptions::default())
}

/// Loads and validates a single Harbor `1.4` bundle directory (`<task_id>/task.toml`).
pub fn load_harbor_task_with_options(
    task_dir: &Path,
    opts: &HarborLoadOptions,
) -> Result<HarborTaskBundle, String> {
    let dir_name = task_dir.file_name().and_then(|s| s.to_str()).ok_or_else(|| {
        format!("cannot determine task directory name for {}", task_dir.display())
    })?;
    if !is_valid_harbor_task_id(dir_name) {
        return Err(format!(
            "invalid Harbor task directory id '{dir_name}' at {} \
             (must match ^[a-zA-Z0-9][a-zA-Z0-9._-]*$ without '..')",
            task_dir.display()
        ));
    }
    let toml_path = task_dir.join("task.toml");
    let raw_str = read_utf8_no_symlink(&toml_path)?;
    let raw_toml: toml::Value = toml::from_str(&raw_str)
        .map_err(|e| format!("task '{dir_name}': invalid TOML in {}: {e}", toml_path.display()))?;
    let config: HarborTaskConfig = toml::from_str(&raw_str).map_err(|e| {
        format!("task '{dir_name}': invalid Harbor 1.4 task.toml {}: {e}", toml_path.display())
    })?;

    let deliverable_contract = validate_task_config(dir_name, &config, opts.allow_quarantined)?;
    let instruction = read_utf8_no_symlink(&task_dir.join("instruction.md"))?;
    if instruction.trim().is_empty() {
        return Err(format!("task '{dir_name}': instruction.md must not be empty"));
    }
    if opts.check_instruction_leaks && config.metadata.status == HarborTaskStatus::Active {
        let hits = scan_instruction_leaks(&instruction, &opts.extra_leak_patterns);
        if !hits.is_empty() {
            return Err(format!(
                "task '{dir_name}': instruction.md contains oracle/leak marker(s): [{}]",
                hits.join(", ")
            ));
        }
    }

    let (has_setup, has_teardown) =
        validate_environment_dir(dir_name, &task_dir.join("environment"))?;
    let (has_test_sh, rubric) = validate_tests_and_solution(dir_name, task_dir, &config.metadata)?;

    let computed_task_hash = compute_harbor_task_hash(task_dir, &raw_toml)?;
    if opts.verify_task_hash && computed_task_hash != config.metadata.task_hash {
        return Err(format!(
            "task '{dir_name}': task_hash mismatch (declared {}, computed {computed_task_hash})",
            config.metadata.task_hash
        ));
    }

    Ok(HarborTaskBundle {
        id: dir_name.to_string(),
        task_dir: task_dir.to_path_buf(),
        config,
        instruction,
        deliverable_contract,
        rubric,
        has_setup,
        has_teardown,
        has_test_sh,
        computed_task_hash,
    })
}

/// Loads and validates a full Harbor `1.4` corpus (`splits.toml` + `tasks/<id>/`).
pub fn load_harbor_corpus(root: &Path) -> Result<HarborCorpus, String> {
    load_harbor_corpus_with_options(root, &HarborLoadOptions::default())
}

/// Loads and validates a full Harbor `1.4` corpus with custom [`HarborLoadOptions`].
pub fn load_harbor_corpus_with_options(
    root: &Path,
    opts: &HarborLoadOptions,
) -> Result<HarborCorpus, String> {
    let splits_path = root.join("splits.toml");
    let (splits, splits_sha256) = SplitsFile::load(&splits_path)?;
    let tasks_dir = root.join("tasks");
    if !tasks_dir.is_dir() {
        return Err(format!("Harbor corpus missing tasks/ directory: {}", tasks_dir.display()));
    }
    let mut dirs = Vec::new();
    for entry in
        fs::read_dir(&tasks_dir).map_err(|e| format!("read {}: {e}", tasks_dir.display()))?
    {
        let p = entry.map_err(|e| e.to_string())?.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| format!("stat {}: {e}", p.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlink task directory: {}", p.display()));
        }
        if meta.file_type().is_dir() {
            dirs.push(p);
        }
    }
    dirs.sort();

    let split_map = splits.to_map();
    let mut tasks = Vec::with_capacity(dirs.len());
    let mut active_ids = BTreeSet::new();
    let mut pair_splits: BTreeMap<String, (CorpusSplit, String)> = BTreeMap::new();
    for dir in dirs {
        let bundle = load_harbor_task_with_options(&dir, opts)?;
        if bundle.config.metadata.status != HarborTaskStatus::Active {
            continue;
        }
        let meta_split =
            bundle.config.metadata.split.ok_or_else(|| {
                format!("task '{}': active task missing metadata.split", bundle.id)
            })?;
        if let Some(&expected) = split_map.get(&bundle.id) {
            if expected != meta_split {
                return Err(format!(
                    "task '{}': metadata.split ('{meta_split}') mismatches splits.toml ('{expected}')",
                    bundle.id
                ));
            }
        }
        if let Some(ref pair_id) = bundle.config.metadata.pair_id {
            if !pair_id.trim().is_empty() {
                if let Some((prev_split, prev_id)) = pair_splits.get(pair_id) {
                    if *prev_split != meta_split {
                        return Err(format!(
                            "pair_id '{pair_id}' split across dev/test: '{prev_id}' ({prev_split}) vs '{}' ({meta_split})",
                            bundle.id
                        ));
                    }
                } else {
                    pair_splits.insert(pair_id.clone(), (meta_split, bundle.id.clone()));
                }
            }
        }
        active_ids.insert(bundle.id.clone());
        tasks.push(bundle);
    }

    let split_ids: BTreeSet<String> = split_map.keys().cloned().collect();
    let missing_on_disk: Vec<&str> =
        split_ids.difference(&active_ids).map(String::as_str).collect();
    let unlisted_on_disk: Vec<&str> =
        active_ids.difference(&split_ids).map(String::as_str).collect();
    if !missing_on_disk.is_empty() || !unlisted_on_disk.is_empty() {
        return Err(format!(
            "{}: splits.toml (dev U test) does not match active tasks/ directories \
             (missing_on_disk=[{}], unlisted_on_disk=[{}])",
            splits_path.display(),
            missing_on_disk.join(", "),
            unlisted_on_disk.join(", ")
        ));
    }

    Ok(HarborCorpus { root: root.to_path_buf(), splits, splits_sha256, tasks })
}

fn validate_task_config(
    dir_name: &str,
    cfg: &HarborTaskConfig,
    allow_quarantined: bool,
) -> Result<DeliverableContract, String> {
    if cfg.schema_version != HARBOR_SCHEMA_VERSION {
        return Err(format!(
            "task '{dir_name}': unsupported schema_version '{}' (expected '{HARBOR_SCHEMA_VERSION}')",
            cfg.schema_version
        ));
    }
    let Some((org, short)) = cfg.task.name.split_once('/') else {
        return Err(format!(
            "task '{dir_name}': task.name '{}' must have 'org/<task_id>' form",
            cfg.task.name
        ));
    };
    if org.trim().is_empty() || short != dir_name {
        return Err(format!(
            "task '{dir_name}': task.name '{}' short_name must equal directory '{dir_name}'",
            cfg.task.name
        ));
    }
    if cfg.task.version.trim().is_empty() {
        return Err(format!("task '{dir_name}': task.version must not be empty"));
    }
    let m = &cfg.metadata;
    if m.id != dir_name {
        return Err(format!(
            "task '{dir_name}': metadata.id '{}' must equal directory '{dir_name}'",
            m.id
        ));
    }
    if m.status == HarborTaskStatus::Quarantined && !allow_quarantined {
        return Err(format!("task '{dir_name}': task is quarantined"));
    }
    if m.status == HarborTaskStatus::Active && m.split.is_none() {
        return Err(format!("task '{dir_name}': active task must set metadata.split"));
    }
    let contract = DeliverableContract::parse_harbor(&m.deliverable_contract)
        .map_err(|e| format!("task '{dir_name}': {e}"))?;
    if !is_sha256_hex(&m.task_hash) {
        return Err(format!(
            "task '{dir_name}': metadata.task_hash must be 64-char lowercase hex SHA-256"
        ));
    }
    m.dimensions.validate(dir_name)?;
    for (field, val) in [
        ("verifier.timeout_sec", cfg.verifier.timeout_sec),
        ("agent.timeout_sec", cfg.agent.timeout_sec),
        ("environment.build_timeout_sec", cfg.environment.build_timeout_sec),
        ("metadata.timeout_sec", m.timeout_sec),
    ] {
        if !val.is_finite() || val <= 0.0 {
            return Err(format!("task '{dir_name}': {field} must be finite and > 0, got {val}"));
        }
    }
    if (m.timeout_sec - cfg.agent.timeout_sec).abs() > 1e-9 {
        return Err(format!(
            "task '{dir_name}': metadata.timeout_sec ({}) must mirror agent.timeout_sec ({})",
            m.timeout_sec, cfg.agent.timeout_sec
        ));
    }
    for (sec, env) in [
        ("verifier.env", &cfg.verifier.env),
        ("environment.env", &cfg.environment.env),
        ("solution.env", &cfg.solution.env),
    ] {
        for k in env.keys() {
            if !is_valid_env_key(k) {
                return Err(format!("task '{dir_name}': invalid env key '{k}' in [{sec}]"));
            }
        }
    }
    Ok(contract)
}

fn validate_environment_dir(task_id: &str, env_dir: &Path) -> Result<(bool, bool), String> {
    if !env_dir.exists() {
        return Ok((false, false));
    }
    let mut files = Vec::new();
    collect_bundle_files(env_dir, env_dir, &mut files)?;
    for (rel, full) in &files {
        if let Some(name) = full.file_name().and_then(|s| s.to_str()) {
            if FORBIDDEN_ENV_FILES.contains(&name) {
                return Err(format!(
                    "task '{task_id}': oracle file 'environment/{rel}' is forbidden in environment/"
                ));
            }
        }
    }
    let has_setup = is_regular_no_symlink(&env_dir.join("setup.sh"))?;
    let has_teardown = is_regular_no_symlink(&env_dir.join("teardown.sh"))?;
    Ok((has_setup, has_teardown))
}

fn validate_tests_and_solution(
    task_id: &str,
    task_dir: &Path,
    meta: &HarborMetadata,
) -> Result<(bool, Vec<String>), String> {
    let tests_dir = task_dir.join("tests");
    let tmeta = fs::symlink_metadata(&tests_dir)
        .map_err(|_| format!("task '{task_id}': missing required tests/ directory"))?;
    if tmeta.file_type().is_symlink() || !tmeta.file_type().is_dir() {
        return Err(format!("task '{task_id}': tests/ must be a non-symlink directory"));
    }
    let has_test_sh = is_regular_no_symlink(&tests_dir.join("test.sh"))?;
    if !has_test_sh {
        return Err(format!("task '{task_id}': missing required tests/test.sh"));
    }
    let has_held_out = is_regular_no_symlink(&tests_dir.join("held_out.patch"))?;
    if meta.has_held_out_patch != has_held_out {
        return Err(format!(
            "task '{task_id}': metadata.has_held_out_patch ({}) mismatches tests/held_out.patch ({has_held_out})",
            meta.has_held_out_patch
        ));
    }
    let has_cal = is_regular_no_symlink(&tests_dir.join("calibration.json"))?;
    if meta.has_calibration != has_cal {
        return Err(format!(
            "task '{task_id}': metadata.has_calibration ({}) mismatches tests/calibration.json ({has_cal})",
            meta.has_calibration
        ));
    }
    let has_sol = is_regular_no_symlink(&task_dir.join("solution/solve.sh"))?;
    if meta.has_solution != has_sol {
        return Err(format!(
            "task '{task_id}': metadata.has_solution ({}) mismatches solution/solve.sh ({has_sol})",
            meta.has_solution
        ));
    }
    let rubric_path = tests_dir.join("rubric.json");
    let has_rubric = is_regular_no_symlink(&rubric_path)?;
    if meta.has_rubric != has_rubric {
        return Err(format!(
            "task '{task_id}': metadata.has_rubric ({}) mismatches tests/rubric.json ({has_rubric})",
            meta.has_rubric
        ));
    }
    let rubric = if has_rubric {
        let raw = read_utf8_no_symlink(&rubric_path)?;
        let parsed: RubricFile = serde_json::from_str(&raw)
            .map_err(|e| format!("task '{task_id}': invalid tests/rubric.json: {e}"))?;
        parsed.rubric
    } else {
        Vec::new()
    };
    if rubric.len() != meta.rubric_count {
        return Err(format!(
            "task '{task_id}': metadata.rubric_count ({}) != tests/rubric.json count ({})",
            meta.rubric_count,
            rubric.len()
        ));
    }
    Ok((has_test_sh, rubric))
}

/// Scans candidate-facing `instruction.md` text for oracle/solution leak markers.
pub fn scan_instruction_leaks(instruction: &str, extra_patterns: &[String]) -> Vec<String> {
    let mut hits = Vec::new();
    for pat in ORACLE_LEAK_SUBSTRINGS {
        if instruction.contains(pat) {
            hits.push((*pat).to_string());
        }
    }
    for tok in ORACLE_LEAK_TOKENS {
        if contains_word_token(instruction, tok) {
            hits.push((*tok).to_string());
        }
    }
    for pat in extra_patterns {
        if !pat.is_empty() && instruction.contains(pat.as_str()) && !hits.contains(pat) {
            hits.push(pat.clone());
        }
    }
    hits
}

fn contains_word_token(haystack: &str, needle: &str) -> bool {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = haystack.as_bytes();
    for (idx, _) in haystack.match_indices(needle) {
        let before_ok = idx == 0 || !is_word(bytes[idx - 1]);
        let end = idx + needle.len();
        let after_ok = end == bytes.len() || !is_word(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

/// Computes the canonical Harbor `1.4` `standard_v2` SHA-256 `task_hash` over `task.toml`
/// (excluding `metadata.task_hash` and `solution`) and sorted
/// `{"instruction.md"} U environment/**/* U (tests/**/* \ {"tests/defects.md"})`.
pub fn compute_harbor_task_hash(task_dir: &Path, raw_toml: &toml::Value) -> Result<String, String> {
    let tbl = raw_toml
        .as_table()
        .ok_or_else(|| format!("{}: task.toml root must be a table", task_dir.display()))?;
    let mut meta_json = match tbl.get("metadata") {
        Some(v) => match toml_to_json_value(v)? {
            Value::Object(m) => m,
            _ => return Err("task.toml [metadata] must be a table".into()),
        },
        None => Map::new(),
    };
    meta_json.remove("task_hash");

    let mut cfg_core = Map::new();
    for key in ["schema_version", "source", "task", "agent", "verifier", "environment"] {
        let val = match tbl.get(key) {
            Some(v) => toml_to_json_value(v)?,
            None => Value::Null,
        };
        cfg_core.insert(key.into(), val);
    }
    cfg_core.insert("metadata".into(), Value::Object(meta_json));
    let cfg_json = canonical_json_ascii(&Value::Object(cfg_core))?;

    let mut rel_files: BTreeSet<String> = BTreeSet::new();
    rel_files.insert("instruction.md".into());
    for sub in ["environment", "tests"] {
        let sd = task_dir.join(sub);
        if sd.exists() {
            let mut found = Vec::new();
            collect_bundle_files(task_dir, &sd, &mut found)?;
            for (rel, _) in found {
                if rel != "tests/defects.md" {
                    rel_files.insert(rel);
                }
            }
        }
    }

    let mut h = Sha256::new();
    h.update(TASK_HASH_PREFIX);
    h.update(b"config\0");
    h.update(cfg_json.as_bytes());
    h.update(b"\n");
    for rel in rel_files {
        let p = task_dir.join(&rel);
        let data = read_bytes_no_symlink(&p)?;
        h.update(format!("file:{rel}:{}\0", data.len()).as_bytes());
        h.update(&data);
        h.update(b"\n");
    }
    Ok(hex::encode(h.finalize()))
}

fn read_bytes_no_symlink(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink in Harbor bundle: {}", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!("expected regular file: {}", path.display()));
    }
    fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))
}

fn read_utf8_no_symlink(path: &Path) -> Result<String, String> {
    let bytes = read_bytes_no_symlink(path)?;
    String::from_utf8(bytes).map_err(|e| format!("{} is not valid UTF-8: {e}", path.display()))
}

fn is_regular_no_symlink(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            Err(format!("refusing symlink in Harbor bundle: {}", path.display()))
        }
        Ok(m) => Ok(m.file_type().is_file()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("stat {}: {e}", path.display())),
    }
}

fn collect_bundle_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let dmeta = fs::symlink_metadata(dir).map_err(|e| format!("stat {}: {e}", dir.display()))?;
    if dmeta.file_type().is_symlink() {
        return Err(format!("refusing symlink directory in Harbor bundle: {}", dir.display()));
    }
    if !dmeta.file_type().is_dir() {
        return Err(format!("expected directory: {}", dir.display()));
    }
    for entry in fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
        let p = entry.map_err(|e| e.to_string())?.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| format!("stat {}: {e}", p.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlink in Harbor bundle: {}", p.display()));
        }
        if meta.file_type().is_dir() {
            collect_bundle_files(root, &p, out)?;
        } else if meta.file_type().is_file() {
            let rel = p
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel, p));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(())
}

/// Parsed verdict from a Harbor `1.4` `$VERIFIER_LOGS_DIR` (`reward.txt`, `reward.json`,
/// optional `verifier_details.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarborVerifierVerdict {
    pub passed: bool,
    pub outcome: TrialOutcome,
    pub fault_domain: FaultDomain,
    pub rewards: BTreeMap<String, f64>,
    pub criteria: Vec<CriterionResult>,
    pub criteria_passed: Option<u64>,
    pub criteria_total: Option<u64>,
    pub dense_score: Option<f64>,
    pub error: Option<String>,
}

impl HarborVerifierVerdict {
    fn censored(msg: impl Into<String>) -> Self {
        Self {
            passed: false,
            outcome: TrialOutcome::Censored,
            fault_domain: FaultDomain::GraderOracle,
            rewards: BTreeMap::new(),
            criteria: Vec::new(),
            criteria_passed: None,
            criteria_total: None,
            dense_score: None,
            error: Some(msg.into()),
        }
    }
}

/// Parses Harbor `1.4` verifier outputs according to the reward & exit-code contract:
/// - `test.sh` exiting non-zero or timing out is `Censored` / `GraderOracle`.
/// - `reward.json` (when present) must be a strictly numeric JSON object (no booleans/strings).
/// - `passed = true` iff `exit_code == Some(0)` and `reward.txt` trims to `1` / `1.0` (or
///   `reward.json["reward"] == 1.0`). Disagreement between `reward.txt` and `reward.json` is
///   classified as `Censored` / `GraderOracle`.
pub fn parse_harbor_reward(
    verifier_logs_dir: &Path,
    exit_code: Option<i32>,
    timed_out: bool,
) -> HarborVerifierVerdict {
    if timed_out {
        return HarborVerifierVerdict::censored("harbor verifier timed out");
    }
    if exit_code != Some(0) {
        return HarborVerifierVerdict::censored(format!(
            "harbor verifier failed with exit {exit_code:?}"
        ));
    }
    let txt_path = verifier_logs_dir.join("reward.txt");
    let txt_pass = match fs::read_to_string(&txt_path) {
        Ok(raw) => match raw.trim() {
            "1" | "1.0" => Some(true),
            "0" | "0.0" => Some(false),
            other => {
                return HarborVerifierVerdict::censored(format!(
                    "invalid reward.txt value '{other}' (expected 1, 1.0, 0, or 0.0)"
                ));
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return HarborVerifierVerdict::censored(format!("read reward.txt: {e}")),
    };

    let json_path = verifier_logs_dir.join("reward.json");
    let (rewards, json_pass) = match fs::read_to_string(&json_path) {
        Ok(raw) => match parse_numeric_reward_json(&raw) {
            Ok(map) => {
                let jp = map.get("reward").map(|&r| (r - 1.0).abs() <= 1e-12);
                (map, jp)
            }
            Err(e) => return HarborVerifierVerdict::censored(e),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (BTreeMap::new(), None),
        Err(e) => return HarborVerifierVerdict::censored(format!("read reward.json: {e}")),
    };

    let passed = match (txt_pass, json_pass) {
        (Some(a), Some(b)) if a != b => {
            return HarborVerifierVerdict::censored(format!(
                "reward.txt ({a}) disagrees with reward.json reward ({b})"
            ));
        }
        (Some(a), _) => a,
        (None, Some(b)) => b,
        (None, None) => {
            return HarborVerifierVerdict::censored(
                "harbor verifier exited 0 without writing reward.txt or reward.json['reward']",
            );
        }
    };

    let criteria =
        parse_verifier_details_criteria(&verifier_logs_dir.join("verifier_details.json"));
    let (cp, ct, dense) = if !criteria.is_empty() {
        let (p, t, d) = summarize_criteria(&criteria);
        (Some(p), Some(t), d)
    } else {
        let cp = rewards
            .get("criteria_passed")
            .and_then(|&v| (v >= 0.0 && v.fract() == 0.0).then_some(v as u64));
        let ct = rewards
            .get("criteria_total")
            .and_then(|&v| (v >= 0.0 && v.fract() == 0.0).then_some(v as u64));
        let dense =
            rewards.get("score").copied().filter(|v| (0.0..=1.0).contains(v)).or_else(|| {
                match (cp, ct) {
                    (Some(p), Some(t)) if t > 0 => Some((p as f64 / t as f64).clamp(0.0, 1.0)),
                    _ => None,
                }
            });
        (cp, ct, dense)
    };

    HarborVerifierVerdict {
        passed,
        outcome: if passed { TrialOutcome::Passed } else { TrialOutcome::Failed },
        fault_domain: if passed { FaultDomain::None } else { FaultDomain::Model },
        rewards,
        criteria,
        criteria_passed: cp,
        criteria_total: ct,
        dense_score: dense,
        error: None,
    }
}

fn parse_numeric_reward_json(raw: &str) -> Result<BTreeMap<String, f64>, String> {
    let val: Value = serde_json::from_str(raw).map_err(|e| format!("invalid reward.json: {e}"))?;
    let Value::Object(map) = val else {
        return Err("reward.json must be a JSON object".into());
    };
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let Some(num) = v.as_number().and_then(serde_json::Number::as_f64) else {
            return Err(format!(
                "reward.json key '{k}' must be strictly numeric (int or float), got {v}"
            ));
        };
        if !num.is_finite() {
            return Err(format!("reward.json key '{k}' must be finite"));
        }
        out.insert(k, num);
    }
    Ok(out)
}

/// Extracts [`CriterionResult`]s from an optional Harbor `verifier_details.json`, accepting either
/// canonical `CriterionResult` objects or `{ "criterion", "pass", "evidence" }` rubric entries.
pub fn parse_verifier_details_criteria(path: &Path) -> Vec<CriterionResult> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(Value::Array(items)) = root.get("criteria") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if let Ok(c) = serde_json::from_value::<CriterionResult>(item.clone()) {
            if c.validate().is_ok() {
                out.push(c);
                continue;
            }
        }
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(passed) = obj.get("passed").or_else(|| obj.get("pass")).and_then(Value::as_bool)
        else {
            continue;
        };
        let id = obj
            .get("id")
            .or_else(|| obj.get("criterion"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("c{}", idx + 1));
        let score = obj
            .get("score")
            .and_then(Value::as_f64)
            .filter(|s| s.is_finite() && (0.0..=1.0).contains(s))
            .unwrap_or(if passed { 1.0 } else { 0.0 });
        let weight = obj
            .get("weight")
            .and_then(Value::as_f64)
            .filter(|w| w.is_finite() && *w >= 0.0)
            .unwrap_or(1.0);
        let fault_domain = obj
            .get("fault_domain")
            .and_then(|v| serde_json::from_value::<FaultDomain>(v.clone()).ok())
            .unwrap_or(if passed { FaultDomain::None } else { FaultDomain::Model });
        let evidence = obj.get("evidence").and_then(Value::as_str).map(str::to_string);
        out.push(CriterionResult { id, passed, score, weight, fault_domain, evidence });
    }
    out
}
