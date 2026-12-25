//! Paired `SKILL.md` / `AGENT.md` ablation runner, zero-regression scorer, and deterministic
//! repo-wide instruction frontmatter & size-budget checker (OSS-pure).

use crate::{
    build_report, load_tasks_filtered, run_eval, write_atomic_file, Candidate, EvalRecord,
    RunConfig, TaskCandidateReport, TaskKind, TaskQuery,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Warning line threshold for `SKILL.md` files (parsed as single source of truth by `doctor.sh`).
pub const DEFAULT_SKILL_WARN_LINES: usize = 250;
/// Hard maximum line budget for `SKILL.md` files.
pub const DEFAULT_SKILL_MAX_LINES: usize = 300;
/// Warning UTF-8 byte threshold for `SKILL.md` files (16 KiB).
pub const DEFAULT_SKILL_WARN_BYTES: usize = 16_384;
/// Hard maximum UTF-8 byte budget for `SKILL.md` files (20 KiB).
pub const DEFAULT_SKILL_MAX_BYTES: usize = 20_480;
/// Warning line threshold for `AGENT.md` files.
pub const DEFAULT_AGENT_WARN_LINES: usize = 120;
/// Hard maximum line budget for `AGENT.md` files.
pub const DEFAULT_AGENT_MAX_LINES: usize = 150;
/// Warning UTF-8 byte threshold for `AGENT.md` files (8 KiB).
pub const DEFAULT_AGENT_WARN_BYTES: usize = 8_192;
/// Hard maximum UTF-8 byte budget for `AGENT.md` files (12 KiB).
pub const DEFAULT_AGENT_MAX_BYTES: usize = 12_288;
/// Warning UTF-8 byte threshold for Tier-0 YAML frontmatter `description`.
pub const DEFAULT_DESCRIPTION_WARN_BYTES: usize = 512;
/// Hard maximum UTF-8 byte budget for Tier-0 YAML frontmatter `description`.
pub const DEFAULT_DESCRIPTION_MAX_BYTES: usize = 768;

pub const ABLATION_BASELINE_ID: &str = "baseline";
pub const ABLATION_CANDIDATE_ID: &str = "candidate";

const RESERVED_TOP_LEVEL_DIRS: &[&str] = &[
    "agents",
    "core",
    "dist",
    "docs",
    "eval",
    "imp",
    "node_modules",
    "plugins",
    "skills",
    "specs",
    "target",
    "todo",
    "ui",
    "verifiers",
];

const SKIP_WALK_DIRS: &[&str] = &[".git", ".jj", "dist", "node_modules", "target"];

const RATE_EPS: f64 = 1e-9;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionDocKind {
    Skill,
    Agent,
}

impl InstructionDocKind {
    pub fn from_file_name(name: &str) -> Option<Self> {
        match name {
            "SKILL.md" => Some(Self::Skill),
            "AGENT.md" => Some(Self::Agent),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Agent => "agent",
        }
    }

    pub fn file_name(self) -> &'static str {
        match self {
            Self::Skill => "SKILL.md",
            Self::Agent => "AGENT.md",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct InstructionRoot {
    /// Repo-relative POSIX path (e.g. `skills`, `ui/skills`, `plugins/flywheel/skills`, `agents`).
    pub rel_path: String,
    pub path: PathBuf,
    pub kind: InstructionDocKind,
    pub downstream: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionFrontmatter {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_generation: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InstructionBudgets {
    pub skill_warn_lines: usize,
    pub skill_max_lines: usize,
    pub skill_warn_bytes: usize,
    pub skill_max_bytes: usize,
    pub agent_warn_lines: usize,
    pub agent_max_lines: usize,
    pub agent_warn_bytes: usize,
    pub agent_max_bytes: usize,
    pub description_warn_bytes: usize,
    pub description_max_bytes: usize,
}

impl Default for InstructionBudgets {
    fn default() -> Self {
        Self {
            skill_warn_lines: DEFAULT_SKILL_WARN_LINES,
            skill_max_lines: DEFAULT_SKILL_MAX_LINES,
            skill_warn_bytes: DEFAULT_SKILL_WARN_BYTES,
            skill_max_bytes: DEFAULT_SKILL_MAX_BYTES,
            agent_warn_lines: DEFAULT_AGENT_WARN_LINES,
            agent_max_lines: DEFAULT_AGENT_MAX_LINES,
            agent_warn_bytes: DEFAULT_AGENT_WARN_BYTES,
            agent_max_bytes: DEFAULT_AGENT_MAX_BYTES,
            description_warn_bytes: DEFAULT_DESCRIPTION_WARN_BYTES,
            description_max_bytes: DEFAULT_DESCRIPTION_MAX_BYTES,
        }
    }
}

impl InstructionBudgets {
    pub fn limits_for(&self, kind: InstructionDocKind) -> (usize, usize, usize, usize) {
        match kind {
            InstructionDocKind::Skill => (
                self.skill_warn_lines,
                self.skill_max_lines,
                self.skill_warn_bytes,
                self.skill_max_bytes,
            ),
            InstructionDocKind::Agent => (
                self.agent_warn_lines,
                self.agent_max_lines,
                self.agent_warn_bytes,
                self.agent_max_bytes,
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetSeverity {
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetFindingKind {
    UnreadableFile,
    InvalidFrontmatter,
    LinesExceeded,
    BytesExceeded,
    DescriptionBytesExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetFinding {
    pub rel_path: String,
    pub doc_kind: InstructionDocKind,
    pub severity: BudgetSeverity,
    pub kind: BudgetFindingKind,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionDocStat {
    pub rel_path: String,
    pub kind: InstructionDocKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_generation: Option<String>,
    pub lines: usize,
    pub bytes: usize,
    pub description_bytes: usize,
    pub frontmatter_ok: bool,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetCheckReport {
    pub budgets: InstructionBudgets,
    pub roots_scanned: Vec<String>,
    pub docs: Vec<InstructionDocStat>,
    pub findings: Vec<BudgetFinding>,
    pub error_count: usize,
    pub warning_count: usize,
    pub passed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayDocChange {
    pub rel_path: String,
    pub kind: String,
    pub baseline_lines: usize,
    pub candidate_lines: usize,
    pub baseline_bytes: usize,
    pub candidate_bytes: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayDiff {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub removed: Vec<String>,
    pub unchanged_count: usize,
    pub delta_lines: i64,
    pub delta_bytes: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<OverlayDocChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedOverlay {
    pub root: PathBuf,
    pub skills_manifest: PathBuf,
    pub agents_manifest: PathBuf,
    pub skill_roots: Vec<PathBuf>,
    pub agent_roots: Vec<PathBuf>,
    pub manifest_sha256: String,
    pub budget: BudgetCheckReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskAblationOutcome {
    Improved,
    Regressed,
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AblationVerdict {
    Promote,
    Neutral,
    Reject,
}

impl AblationVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Promote => "PROMOTE",
            Self::Neutral => "NEUTRAL",
            Self::Reject => "REJECT",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AblationGatePolicy {
    /// Maximum allowed regressed held-out tasks (default `0`: strict zero-regression gate).
    pub max_regressed_tasks: usize,
    /// Minimum allowed `candidate_pass_at_1 - baseline_pass_at_1` (default `0.0`).
    pub min_delta_pass_at_1: f64,
    /// Optional ceiling on mean paired `tokens_in + tokens_out` overhead percentage.
    pub max_token_overhead_pct: Option<f64>,
    /// Optional ceiling on mean paired step overhead percentage (falls back to turns when steps
    /// are uninstrumented on both arms).
    pub max_step_overhead_pct: Option<f64>,
    /// Reject when zero paired tasks exist or either arm is missing a task present in the other.
    pub require_paired_complete: bool,
    /// Reject when the staged candidate overlay fails `InstructionBudgets`.
    pub enforce_budgets: bool,
}

impl Default for AblationGatePolicy {
    fn default() -> Self {
        Self {
            max_regressed_tasks: 0,
            min_delta_pass_at_1: 0.0,
            max_token_overhead_pct: None,
            max_step_overhead_pct: None,
            require_paired_complete: true,
            enforce_budgets: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskAblationDelta {
    pub task_id: String,
    pub kind: TaskKind,
    pub baseline_trials: usize,
    pub baseline_passed: usize,
    pub baseline_pass_rate: f64,
    pub candidate_trials: usize,
    pub candidate_passed: usize,
    pub candidate_pass_rate: f64,
    pub delta_pass_rate: f64,
    pub outcome: TaskAblationOutcome,
    pub baseline_mean_tokens_in: Option<f64>,
    pub candidate_mean_tokens_in: Option<f64>,
    pub delta_mean_tokens_in: Option<f64>,
    pub baseline_mean_tokens_cached: Option<f64>,
    pub candidate_mean_tokens_cached: Option<f64>,
    pub delta_mean_tokens_cached: Option<f64>,
    pub baseline_mean_tokens_out: Option<f64>,
    pub candidate_mean_tokens_out: Option<f64>,
    pub delta_mean_tokens_out: Option<f64>,
    pub baseline_mean_total_tokens: Option<f64>,
    pub candidate_mean_total_tokens: Option<f64>,
    pub delta_mean_total_tokens: Option<f64>,
    pub delta_total_tokens_pct: Option<f64>,
    pub baseline_mean_steps: Option<f64>,
    pub candidate_mean_steps: Option<f64>,
    pub delta_mean_steps: Option<f64>,
    pub delta_steps_pct: Option<f64>,
    pub baseline_mean_turns: Option<f64>,
    pub candidate_mean_turns: Option<f64>,
    pub delta_mean_turns: Option<f64>,
    pub delta_mean_tool_calls: Option<f64>,
    pub baseline_wall_ms_median: u64,
    pub candidate_wall_ms_median: u64,
    pub delta_wall_ms_median: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AblationOverheadSummary {
    pub baseline_mean_tokens_in: Option<f64>,
    pub candidate_mean_tokens_in: Option<f64>,
    pub delta_mean_tokens_in: Option<f64>,
    pub baseline_mean_tokens_cached: Option<f64>,
    pub candidate_mean_tokens_cached: Option<f64>,
    pub delta_mean_tokens_cached: Option<f64>,
    pub baseline_mean_tokens_out: Option<f64>,
    pub candidate_mean_tokens_out: Option<f64>,
    pub delta_mean_tokens_out: Option<f64>,
    /// Paired mean of `tokens_in + tokens_out` across tasks reporting tokens on both arms.
    pub baseline_mean_total_tokens: Option<f64>,
    pub candidate_mean_total_tokens: Option<f64>,
    pub delta_mean_total_tokens: Option<f64>,
    pub delta_total_tokens_pct: Option<f64>,
    /// Paired mean of `quality.steps` across tasks reporting steps on both arms.
    pub baseline_mean_steps: Option<f64>,
    pub candidate_mean_steps: Option<f64>,
    pub delta_mean_steps: Option<f64>,
    pub delta_steps_pct: Option<f64>,
    /// Paired mean of `telemetry.turns` across tasks reporting turns on both arms.
    pub baseline_mean_turns: Option<f64>,
    pub candidate_mean_turns: Option<f64>,
    pub delta_mean_turns: Option<f64>,
    pub delta_turns_pct: Option<f64>,
    pub delta_mean_tool_calls: Option<f64>,
    pub delta_wall_ms_median: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillAblationReport {
    pub baseline_id: String,
    pub candidate_id: String,
    pub paired_tasks: usize,
    pub baseline_pass_at_1: f64,
    pub candidate_pass_at_1: f64,
    pub delta_pass_at_1: f64,
    pub improved_tasks: Vec<String>,
    pub regressed_tasks: Vec<String>,
    pub unchanged_tasks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_in_baseline: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_in_candidate: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_task_ids: Vec<String>,
    /// True when the candidate improves at least one task while regressing another held-out task.
    pub overfit_suspected: bool,
    pub overhead: AblationOverheadSummary,
    pub per_task: Vec<TaskAblationDelta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_diff: Option<OverlayDiff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_manifest_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_manifest_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_budget: Option<BudgetCheckReport>,
    pub gate: AblationGatePolicy,
    pub gate_passed: bool,
    pub verdict: AblationVerdict,
    pub gate_reasons: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SkillAblationConfig {
    pub repo_root: PathBuf,
    pub tasks_dir: PathBuf,
    pub cmd: String,
    pub env: BTreeMap<String, String>,
    pub baseline_overlay: Option<PathBuf>,
    pub candidate_overlay: Option<PathBuf>,
    pub baseline_remove: Vec<PathBuf>,
    pub candidate_remove: Vec<PathBuf>,
    pub extra_roots: Vec<PathBuf>,
    pub include_downstream_layers: bool,
    pub budgets: InstructionBudgets,
    pub gate: AblationGatePolicy,
    pub trials: u32,
    pub jobs: usize,
    pub out_dir: PathBuf,
    pub resume: bool,
    pub filter: Option<String>,
    pub task_ids: Vec<String>,
    /// Tasks excluded from the held-out pack (e.g. the single bug task that motivated a rule edit).
    pub exclude_task_ids: Vec<String>,
    pub tags: Vec<String>,
    pub kind: Option<TaskKind>,
    pub timeout_secs: Option<u64>,
}

impl Default for SkillAblationConfig {
    fn default() -> Self {
        Self {
            repo_root: PathBuf::from("."),
            tasks_dir: PathBuf::new(),
            cmd: String::new(),
            env: BTreeMap::new(),
            baseline_overlay: None,
            candidate_overlay: None,
            baseline_remove: Vec::new(),
            candidate_remove: Vec::new(),
            extra_roots: Vec::new(),
            include_downstream_layers: true,
            budgets: InstructionBudgets::default(),
            gate: AblationGatePolicy::default(),
            trials: 1,
            jobs: 1,
            out_dir: PathBuf::from("skill_ablation_out"),
            resume: false,
            filter: None,
            task_ids: Vec::new(),
            exclude_task_ids: Vec::new(),
            tags: Vec::new(),
            kind: None,
            timeout_secs: None,
        }
    }
}

fn to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn validate_rel_subpath(label: &str, p: &Path) -> Result<PathBuf, String> {
    if p.as_os_str().is_empty() || p.is_absolute() {
        return Err(format!("{label} must be a non-empty relative path: {}", p.display()));
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => clean.push(seg),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("{label} must not traverse outside root: {}", p.display()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(format!("{label} must not resolve to root: {}", p.display()));
    }
    Ok(clean)
}

fn is_valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else { return false };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn is_valid_doc_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else { return false };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn parse_yaml_scalar(raw: &str, line_no: usize) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(String::new());
    }
    if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        let mut closed = false;
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => out.push(other),
                    None => {
                        return Err(format!("line {line_no}: trailing escape in quoted scalar"));
                    }
                },
                '"' => {
                    closed = true;
                    break;
                }
                other => out.push(other),
            }
        }
        if !closed {
            return Err(format!("line {line_no}: unclosed double-quoted scalar"));
        }
        let trailing = chars.as_str().trim();
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return Err(format!("line {line_no}: unexpected trailing text after closing quote"));
        }
        return Ok(out);
    }
    if let Some(rest) = s.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        let mut closed = false;
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    closed = true;
                    break;
                }
            } else {
                out.push(c);
            }
        }
        if !closed {
            return Err(format!("line {line_no}: unclosed single-quoted scalar"));
        }
        let trailing: String = chars.collect();
        let trailing = trailing.trim();
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return Err(format!("line {line_no}: unexpected trailing text after closing quote"));
        }
        return Ok(out);
    }
    // Strip inline YAML comments preceded by whitespace on unquoted scalars.
    let mut end = s.len();
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'#' && i > 0 && bytes[i - 1].is_ascii_whitespace() {
            end = i;
            break;
        }
    }
    Ok(s[..end].trim_end().to_string())
}

/// Strictly parses required YAML frontmatter (`name`, `description`, optional `model_generation`)
/// from a `SKILL.md` or `AGENT.md` document.
pub fn parse_instruction_frontmatter(raw: &str) -> Result<InstructionFrontmatter, String> {
    let lines: Vec<&str> = raw.lines().collect();
    if lines.first().map(|l| l.trim_end()) != Some("---") {
        return Err("missing opening `---` YAML frontmatter delimiter".into());
    }
    let Some(close_rel) = lines[1..].iter().position(|l| l.trim_end() == "---") else {
        return Err("unclosed YAML frontmatter (missing closing `---`)".into());
    };
    let fm_lines = &lines[1..1 + close_rel];
    if fm_lines.iter().all(|l| l.trim().is_empty() || l.trim_start().starts_with('#')) {
        return Err("empty YAML frontmatter".into());
    }

    let mut seen_keys = BTreeSet::new();
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut model_generation: Option<String> = None;

    let mut i = 0usize;
    while i < fm_lines.len() {
        let line_no = i + 2;
        let line = fm_lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if line.starts_with('\t') {
            return Err(format!("line {line_no}: tab indentation is invalid in YAML frontmatter"));
        }
        if line.starts_with(' ') {
            return Err(format!("line {line_no}: unexpected indented line in YAML frontmatter"));
        }
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            return Err(format!("line {line_no}: expected `key: value` in YAML frontmatter"));
        };
        let key = raw_key.trim();
        if !is_valid_key(key) {
            return Err(format!("line {line_no}: invalid YAML frontmatter key `{key}`"));
        }
        if !seen_keys.insert(key.to_string()) {
            return Err(format!("line {line_no}: duplicate YAML frontmatter key `{key}`"));
        }
        let val_trim = raw_val.trim();
        let is_block = matches!(val_trim, ">" | ">-" | ">+" | "|" | "|-" | "|+");
        let parsed_val = if is_block || val_trim.is_empty() {
            let folded = val_trim.starts_with('>');
            let mut parts = Vec::new();
            i += 1;
            while i < fm_lines.len() {
                let next = fm_lines[i];
                if next.starts_with('\t') {
                    return Err(format!(
                        "line {}: tab indentation is invalid in YAML frontmatter",
                        i + 2
                    ));
                }
                if next.trim().is_empty() {
                    if is_block {
                        parts.push(String::new());
                    }
                    i += 1;
                    continue;
                }
                if next.starts_with(' ') {
                    parts.push(next.trim().to_string());
                    i += 1;
                } else {
                    break;
                }
            }
            if !is_block {
                if matches!(key, "name" | "description" | "model_generation") && !parts.is_empty() {
                    return Err(format!("line {line_no}: `{key}` must be a scalar string"));
                }
                String::new()
            } else if folded {
                parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
            } else {
                while parts.last().is_some_and(String::is_empty) {
                    parts.pop();
                }
                parts.join("\n")
            }
        } else {
            let v = parse_yaml_scalar(val_trim, line_no)?;
            i += 1;
            // Reject inline flow collections for required scalar fields.
            if matches!(key, "name" | "description" | "model_generation")
                && !val_trim.starts_with(['"', '\''])
                && (val_trim.starts_with('[') || val_trim.starts_with('{'))
            {
                return Err(format!("line {line_no}: `{key}` must be a scalar string"));
            }
            v
        };

        match key {
            "name" => name = Some(parsed_val.trim().to_string()),
            "description" => description = Some(parsed_val.trim().to_string()),
            "model_generation" => {
                let g = parsed_val.trim();
                if !g.is_empty() {
                    model_generation = Some(g.to_string());
                }
            }
            _ => {}
        }
    }

    let name = name.filter(|s| !s.is_empty()).ok_or("missing or empty frontmatter `name`")?;
    if !is_valid_doc_name(&name) {
        return Err(format!("invalid frontmatter `name` `{name}`"));
    }
    let description = description
        .filter(|s| !s.is_empty())
        .ok_or("missing or empty frontmatter `description`")?;
    Ok(InstructionFrontmatter { name, description, model_generation })
}

fn sorted_subdirs(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if name.starts_with('.') || SKIP_WALK_DIRS.contains(&name.as_str()) {
            continue;
        }
        out.push((name, path));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn push_root_if_dir(
    map: &mut BTreeMap<String, InstructionRoot>,
    repo_root: &Path,
    rel: &str,
    kind: InstructionDocKind,
    downstream: bool,
) {
    let abs = repo_root.join(rel);
    if abs.is_dir() {
        map.entry(rel.to_string()).or_insert_with(|| InstructionRoot {
            rel_path: rel.to_string(),
            path: abs,
            kind,
            downstream,
        });
    }
}

fn collect_layer_roots(
    map: &mut BTreeMap<String, InstructionRoot>,
    repo_root: &Path,
    prefix: &str,
    downstream: bool,
) {
    let join_rel = |sub: &str| {
        if prefix.is_empty() {
            sub.to_string()
        } else {
            format!("{prefix}/{sub}")
        }
    };
    push_root_if_dir(map, repo_root, &join_rel("skills"), InstructionDocKind::Skill, downstream);
    push_root_if_dir(map, repo_root, &join_rel("agents"), InstructionDocKind::Agent, downstream);
    let plugins_dir = repo_root.join(join_rel("plugins"));
    for (pname, _) in sorted_subdirs(&plugins_dir) {
        push_root_if_dir(
            map,
            repo_root,
            &join_rel(&format!("plugins/{pname}/skills")),
            InstructionDocKind::Skill,
            downstream,
        );
        push_root_if_dir(
            map,
            repo_root,
            &join_rel(&format!("plugins/{pname}/agents")),
            InstructionDocKind::Agent,
            downstream,
        );
    }
}

fn infer_root_kind(path: &Path) -> InstructionDocKind {
    match path.file_name().and_then(|s| s.to_str()) {
        Some("agents") => InstructionDocKind::Agent,
        _ => InstructionDocKind::Skill,
    }
}

/// Discovers all existing `SKILL.md` and `AGENT.md` roots under `repo_root`:
/// `skills/`, `ui/skills/`, `plugins/*/skills/`, `agents/`, `plugins/*/agents/`, optional
/// downstream layer trees (`<layer>/{skills,agents,plugins/*/skills,plugins/*/agents}`), and any
/// explicit `extra_roots` (relative to `repo_root` or absolute).
pub fn discover_instruction_roots(
    repo_root: &Path,
    extra_roots: &[PathBuf],
    include_downstream_layers: bool,
) -> Vec<InstructionRoot> {
    let mut map = BTreeMap::new();
    collect_layer_roots(&mut map, repo_root, "", false);
    push_root_if_dir(&mut map, repo_root, "ui/skills", InstructionDocKind::Skill, false);
    push_root_if_dir(&mut map, repo_root, "ui/agents", InstructionDocKind::Agent, false);

    if include_downstream_layers {
        for (name, _) in sorted_subdirs(repo_root) {
            if RESERVED_TOP_LEVEL_DIRS.contains(&name.as_str()) || name.starts_with("bazel-") {
                continue;
            }
            collect_layer_roots(&mut map, repo_root, &name, true);
        }
    }

    for extra in extra_roots {
        let (rel, abs) = if extra.is_absolute() {
            let rel = extra
                .strip_prefix(repo_root)
                .map(to_posix)
                .unwrap_or_else(|_| extra.display().to_string());
            (rel, extra.clone())
        } else {
            let Ok(clean) = validate_rel_subpath("extra_root", extra) else { continue };
            (to_posix(&clean), repo_root.join(clean))
        };
        if abs.is_dir() && !rel.is_empty() {
            let kind = infer_root_kind(&abs);
            map.entry(rel.clone()).or_insert(InstructionRoot {
                rel_path: rel,
                path: abs,
                kind,
                downstream: true,
            });
        }
    }

    map.into_values().collect()
}

fn walk_instruction_docs(dir: &Path, rel_prefix: &str, out: &mut Vec<(String, PathBuf, InstructionDocKind)>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        let rel = if rel_prefix.is_empty() { name.clone() } else { format!("{rel_prefix}/{name}") };
        if meta.file_type().is_symlink() {
            if path.is_file() {
                if let Some(kind) = InstructionDocKind::from_file_name(&name) {
                    out.push((rel, path, kind));
                }
            }
            continue;
        }
        if meta.is_dir() {
            if SKIP_WALK_DIRS.contains(&name.as_str()) {
                continue;
            }
            walk_instruction_docs(&path, &rel, out);
        } else if meta.is_file() {
            if let Some(kind) = InstructionDocKind::from_file_name(&name) {
                out.push((rel, path, kind));
            }
        }
    }
}

struct ThresholdSpec<'a> {
    kind: BudgetFindingKind,
    label: &'a str,
    actual: usize,
    warn: usize,
    max: usize,
}

fn check_threshold(
    findings: &mut Vec<BudgetFinding>,
    rel_path: &str,
    doc_kind: InstructionDocKind,
    spec: ThresholdSpec<'_>,
) {
    if spec.actual > spec.max {
        findings.push(BudgetFinding {
            rel_path: rel_path.to_string(),
            doc_kind,
            severity: BudgetSeverity::Error,
            kind: spec.kind,
            message: format!("{} {} exceeds hard budget {}", spec.label, spec.actual, spec.max),
        });
    } else if spec.actual > spec.warn {
        findings.push(BudgetFinding {
            rel_path: rel_path.to_string(),
            doc_kind,
            severity: BudgetSeverity::Warning,
            kind: spec.kind,
            message: format!(
                "{} {} exceeds warning threshold {} (hard cap {})",
                spec.label, spec.actual, spec.warn, spec.max
            ),
        });
    }
}

/// Deterministically checks frontmatter validity and line/byte/description budgets for every
/// `SKILL.md` and `AGENT.md` across all discovered instruction roots.
pub fn check_instruction_budgets(
    repo_root: &Path,
    extra_roots: &[PathBuf],
    include_downstream_layers: bool,
    budgets: &InstructionBudgets,
) -> Result<BudgetCheckReport, String> {
    if !repo_root.is_dir() {
        return Err(format!("repo root is not a directory: {}", repo_root.display()));
    }
    let roots = discover_instruction_roots(repo_root, extra_roots, include_downstream_layers);
    let mut seen_docs: BTreeMap<String, (PathBuf, InstructionDocKind)> = BTreeMap::new();
    for root in &roots {
        let mut found = Vec::new();
        walk_instruction_docs(&root.path, &root.rel_path, &mut found);
        for (rel, abs, kind) in found {
            seen_docs.entry(rel).or_insert((abs, kind));
        }
    }

    let mut docs = Vec::with_capacity(seen_docs.len());
    let mut findings = Vec::new();
    for (rel, (abs, kind)) in seen_docs {
        let raw_bytes = match fs::read(&abs) {
            Ok(b) => b,
            Err(e) => {
                findings.push(BudgetFinding {
                    rel_path: rel.clone(),
                    doc_kind: kind,
                    severity: BudgetSeverity::Error,
                    kind: BudgetFindingKind::UnreadableFile,
                    message: format!("failed to read file: {e}"),
                });
                continue;
            }
        };
        let sha256 = hex::encode(Sha256::digest(&raw_bytes));
        let bytes = raw_bytes.len();
        let raw = match String::from_utf8(raw_bytes) {
            Ok(s) => s,
            Err(e) => {
                findings.push(BudgetFinding {
                    rel_path: rel.clone(),
                    doc_kind: kind,
                    severity: BudgetSeverity::Error,
                    kind: BudgetFindingKind::UnreadableFile,
                    message: format!("invalid UTF-8: {e}"),
                });
                continue;
            }
        };
        let lines = raw.lines().count();
        let (warn_lines, max_lines, warn_bytes, max_bytes) = budgets.limits_for(kind);
        check_threshold(
            &mut findings,
            &rel,
            kind,
            ThresholdSpec {
                kind: BudgetFindingKind::LinesExceeded,
                label: "lines",
                actual: lines,
                warn: warn_lines,
                max: max_lines,
            },
        );
        check_threshold(
            &mut findings,
            &rel,
            kind,
            ThresholdSpec {
                kind: BudgetFindingKind::BytesExceeded,
                label: "bytes",
                actual: bytes,
                warn: warn_bytes,
                max: max_bytes,
            },
        );

        let (name, model_generation, description_bytes, frontmatter_ok) =
            match parse_instruction_frontmatter(&raw) {
                Ok(fm) => {
                    let dlen = fm.description.len();
                    check_threshold(
                        &mut findings,
                        &rel,
                        kind,
                        ThresholdSpec {
                            kind: BudgetFindingKind::DescriptionBytesExceeded,
                            label: "frontmatter description bytes",
                            actual: dlen,
                            warn: budgets.description_warn_bytes,
                            max: budgets.description_max_bytes,
                        },
                    );
                    (Some(fm.name), fm.model_generation, dlen, true)
                }
                Err(err) => {
                    findings.push(BudgetFinding {
                        rel_path: rel.clone(),
                        doc_kind: kind,
                        severity: BudgetSeverity::Error,
                        kind: BudgetFindingKind::InvalidFrontmatter,
                        message: err,
                    });
                    (None, None, 0, false)
                }
            };

        docs.push(InstructionDocStat {
            rel_path: rel,
            kind,
            name,
            model_generation,
            lines,
            bytes,
            description_bytes,
            frontmatter_ok,
            sha256,
        });
    }

    findings.sort_by(|a, b| {
        (&a.rel_path, a.severity, a.kind, &a.message).cmp(&(
            &b.rel_path,
            b.severity,
            b.kind,
            &b.message,
        ))
    });
    let error_count = findings.iter().filter(|f| f.severity == BudgetSeverity::Error).count();
    let warning_count = findings.iter().filter(|f| f.severity == BudgetSeverity::Warning).count();
    Ok(BudgetCheckReport {
        budgets: *budgets,
        roots_scanned: roots.into_iter().map(|r| r.rel_path).collect(),
        docs,
        findings,
        error_count,
        warning_count,
        passed: error_count == 0,
    })
}

fn copy_tree_no_escape(src: &Path, dst: &Path, canon_bound: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    let mut entries: Vec<_> = fs::read_dir(src)
        .map_err(|e| format!("readdir {}: {e}", src.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("readdir {}: {e}", src.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let sp = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let meta = fs::symlink_metadata(&sp)
            .map_err(|e| format!("stat {}: {e}", sp.display()))?;
        let dp = dst.join(&name);
        if meta.file_type().is_symlink() {
            let resolved = fs::canonicalize(&sp)
                .map_err(|e| format!("resolve symlink {}: {e}", sp.display()))?;
            if !resolved.starts_with(canon_bound) {
                return Err(format!(
                    "symlink escapes allowed root {}: {}",
                    canon_bound.display(),
                    sp.display()
                ));
            }
            if resolved.is_file() {
                fs::copy(&resolved, &dp)
                    .map_err(|e| format!("copy {} -> {}: {e}", sp.display(), dp.display()))?;
            } else {
                return Err(format!("directory symlink not allowed in overlay: {}", sp.display()));
            }
        } else if meta.is_dir() {
            if SKIP_WALK_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            copy_tree_no_escape(&sp, &dp, canon_bound)?;
        } else if meta.is_file() {
            fs::copy(&sp, &dp)
                .map_err(|e| format!("copy {} -> {}: {e}", sp.display(), dp.display()))?;
        }
    }
    Ok(())
}

fn ensure_no_stray_overlay_docs(overlay_dir: &Path, roots: &[InstructionRoot]) -> Result<(), String> {
    let mut all_docs = Vec::new();
    walk_instruction_docs(overlay_dir, "", &mut all_docs);
    for (rel, _, _) in all_docs {
        let covered = roots
            .iter()
            .any(|r| rel == r.rel_path || rel.starts_with(&format!("{}/", r.rel_path)));
        if !covered {
            return Err(format!(
                "overlay document `{rel}` is outside recognized instruction roots \
                 (mirror repo-relative paths such as `skills/<name>/SKILL.md`, \
                 `ui/skills/<name>/SKILL.md`, `plugins/<plugin>/skills/<name>/SKILL.md`, \
                 `agents/<name>/AGENT.md`, or `<layer>/skills/<name>/SKILL.md`)"
            ));
        }
    }
    Ok(())
}

/// Stages an isolated instruction tree by copying all discovered `SKILL.md`/`AGENT.md` roots from
/// `repo_root`, layering `overlay_dir` on top, removing `remove_paths`, and writing
/// `skills.json` / `agents.json` manifests compatible with `impromptu_skills` discovery.
pub fn stage_instruction_overlay(
    repo_root: &Path,
    overlay_dir: Option<&Path>,
    remove_paths: &[PathBuf],
    extra_roots: &[PathBuf],
    include_downstream_layers: bool,
    budgets: &InstructionBudgets,
    dest_dir: &Path,
) -> Result<StagedOverlay, String> {
    let canon_repo = fs::canonicalize(repo_root)
        .map_err(|e| format!("canonicalize repo root {}: {e}", repo_root.display()))?;
    if !canon_repo.is_dir() {
        return Err(format!("repo root is not a directory: {}", repo_root.display()));
    }
    if dest_dir.exists() {
        fs::remove_dir_all(dest_dir)
            .map_err(|e| format!("clean stage dir {}: {e}", dest_dir.display()))?;
    }
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("mkdir stage dir {}: {e}", dest_dir.display()))?;
    let canon_dest = fs::canonicalize(dest_dir)
        .map_err(|e| format!("canonicalize stage dir {}: {e}", dest_dir.display()))?;

    let mut rel_extra_roots = Vec::new();
    for er in extra_roots {
        let rel = if er.is_absolute() {
            er.strip_prefix(repo_root)
                .or_else(|_| er.strip_prefix(&canon_repo))
                .map_err(|_| {
                    format!(
                        "extra_root must reside inside repo_root when staging overlays: {}",
                        er.display()
                    )
                })?
                .to_path_buf()
        } else {
            validate_rel_subpath("extra_root", er)?
        };
        rel_extra_roots.push(rel);
    }

    let base_roots =
        discover_instruction_roots(&canon_repo, &rel_extra_roots, include_downstream_layers);
    for root in &base_roots {
        copy_tree_no_escape(&root.path, &canon_dest.join(&root.rel_path), &canon_repo)?;
    }

    if let Some(ov) = overlay_dir {
        let canon_ov = fs::canonicalize(ov)
            .map_err(|e| format!("canonicalize overlay dir {}: {e}", ov.display()))?;
        if !canon_ov.is_dir() {
            return Err(format!("overlay path is not a directory: {}", ov.display()));
        }
        let ov_roots =
            discover_instruction_roots(&canon_ov, &rel_extra_roots, include_downstream_layers);
        ensure_no_stray_overlay_docs(&canon_ov, &ov_roots)?;
        for root in &ov_roots {
            copy_tree_no_escape(&root.path, &canon_dest.join(&root.rel_path), &canon_ov)?;
        }
    }

    for raw_rm in remove_paths {
        let clean = validate_rel_subpath("remove path", raw_rm)?;
        let target = canon_dest.join(&clean);
        if !target.exists() {
            return Err(format!(
                "remove path does not exist in staged instruction tree: {}",
                to_posix(&clean)
            ));
        }
        if target.is_dir() {
            fs::remove_dir_all(&target)
                .map_err(|e| format!("remove {}: {e}", target.display()))?;
        } else {
            fs::remove_file(&target).map_err(|e| format!("remove {}: {e}", target.display()))?;
        }
    }

    let staged_roots =
        discover_instruction_roots(&canon_dest, &rel_extra_roots, include_downstream_layers);
    let skill_roots: Vec<PathBuf> = staged_roots
        .iter()
        .filter(|r| r.kind == InstructionDocKind::Skill)
        .map(|r| r.path.clone())
        .collect();
    let agent_roots: Vec<PathBuf> = staged_roots
        .iter()
        .filter(|r| r.kind == InstructionDocKind::Agent)
        .map(|r| r.path.clone())
        .collect();

    let skills_manifest = canon_dest.join("skills.json");
    let agents_manifest = canon_dest.join("agents.json");
    let skills_json = serde_json::to_vec_pretty(&serde_json::json!({ "skills": skill_roots }))
        .map_err(|e| e.to_string())?;
    let agents_json = serde_json::to_vec_pretty(&serde_json::json!({ "agents": agent_roots }))
        .map_err(|e| e.to_string())?;
    write_atomic_file(&skills_manifest, &skills_json)?;
    write_atomic_file(&agents_manifest, &agents_json)?;

    let budget =
        check_instruction_budgets(&canon_dest, &rel_extra_roots, include_downstream_layers, budgets)?;
    let mut hasher = Sha256::new();
    for doc in &budget.docs {
        hasher.update(doc.rel_path.as_bytes());
        hasher.update(b"\0");
        hasher.update(doc.sha256.as_bytes());
        hasher.update(b"\n");
    }
    let manifest_sha256 = hex::encode(hasher.finalize());

    Ok(StagedOverlay {
        root: canon_dest,
        skills_manifest,
        agents_manifest,
        skill_roots,
        agent_roots,
        manifest_sha256,
        budget,
    })
}

/// Computes the deterministic document-level diff between two staged instruction trees.
pub fn diff_instruction_budgets(base: &BudgetCheckReport, cand: &BudgetCheckReport) -> OverlayDiff {
    let bm: BTreeMap<&str, &InstructionDocStat> =
        base.docs.iter().map(|d| (d.rel_path.as_str(), d)).collect();
    let cm: BTreeMap<&str, &InstructionDocStat> =
        cand.docs.iter().map(|d| (d.rel_path.as_str(), d)).collect();
    let all_keys: BTreeSet<&str> = bm.keys().chain(cm.keys()).copied().collect();
    let mut diff = OverlayDiff::default();
    for key in all_keys {
        match (bm.get(key), cm.get(key)) {
            (None, Some(c)) => {
                diff.added.push(key.to_string());
                diff.delta_lines += c.lines as i64;
                diff.delta_bytes += c.bytes as i64;
                diff.changes.push(OverlayDocChange {
                    rel_path: key.to_string(),
                    kind: "added".into(),
                    baseline_lines: 0,
                    candidate_lines: c.lines,
                    baseline_bytes: 0,
                    candidate_bytes: c.bytes,
                });
            }
            (Some(b), None) => {
                diff.removed.push(key.to_string());
                diff.delta_lines -= b.lines as i64;
                diff.delta_bytes -= b.bytes as i64;
                diff.changes.push(OverlayDocChange {
                    rel_path: key.to_string(),
                    kind: "removed".into(),
                    baseline_lines: b.lines,
                    candidate_lines: 0,
                    baseline_bytes: b.bytes,
                    candidate_bytes: 0,
                });
            }
            (Some(b), Some(c)) if b.sha256 != c.sha256 => {
                diff.modified.push(key.to_string());
                diff.delta_lines += c.lines as i64 - b.lines as i64;
                diff.delta_bytes += c.bytes as i64 - b.bytes as i64;
                diff.changes.push(OverlayDocChange {
                    rel_path: key.to_string(),
                    kind: "modified".into(),
                    baseline_lines: b.lines,
                    candidate_lines: c.lines,
                    baseline_bytes: b.bytes,
                    candidate_bytes: c.bytes,
                });
            }
            (Some(_), Some(_)) => diff.unchanged_count += 1,
            (None, None) => {}
        }
    }
    diff
}

fn mean_opt(vals: impl Iterator<Item = f64>) -> Option<f64> {
    let (mut sum, mut n) = (0.0, 0usize);
    for v in vals {
        sum += v;
        n += 1;
    }
    (n > 0).then_some(sum / n as f64)
}

fn pct_delta(base: Option<f64>, cand: Option<f64>) -> Option<f64> {
    let (b, c) = (base?, cand?);
    if b.abs() <= RATE_EPS {
        if c.abs() <= RATE_EPS {
            Some(0.0)
        } else {
            None
        }
    } else {
        Some(((c - b) / b) * 100.0)
    }
}

fn paired_mean(pairs: impl Iterator<Item = (Option<f64>, Option<f64>)>) -> (Option<f64>, Option<f64>, Option<f64>) {
    let (mut bs, mut cs, mut n) = (0.0, 0.0, 0usize);
    for (b, c) in pairs {
        if let (Some(bv), Some(cv)) = (b, c) {
            bs += bv;
            cs += cv;
            n += 1;
        }
    }
    if n == 0 {
        (None, None, None)
    } else {
        let (bm, cm) = (bs / n as f64, cs / n as f64);
        (Some(bm), Some(cm), Some(cm - bm))
    }
}

fn record_total_tokens(r: &EvalRecord) -> Option<f64> {
    match (r.telemetry.tokens_in, r.telemetry.tokens_out) {
        (None, None) => None,
        (i, o) => Some(i.unwrap_or(0).saturating_add(o.unwrap_or(0)) as f64),
    }
}

fn median_u64(mut vals: Vec<u64>) -> u64 {
    if vals.is_empty() {
        return 0;
    }
    vals.sort_unstable();
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        vals[mid]
    } else {
        vals[mid - 1] + (vals[mid] - vals[mid - 1]) / 2
    }
}

fn evaluate_gate(report: &mut SkillAblationReport) {
    let mut reasons = Vec::new();
    let g = &report.gate;
    if g.require_paired_complete {
        if report.paired_tasks == 0 {
            reasons.push("no paired held-out tasks were evaluated".into());
        }
        if !report.missing_in_baseline.is_empty() {
            reasons.push(format!(
                "missing baseline results for task(s): {}",
                report.missing_in_baseline.join(", ")
            ));
        }
        if !report.missing_in_candidate.is_empty() {
            reasons.push(format!(
                "missing candidate results for task(s): {}",
                report.missing_in_candidate.join(", ")
            ));
        }
    }
    if report.regressed_tasks.len() > g.max_regressed_tasks {
        let suffix = if report.overfit_suspected {
            format!(
                " (possible single-bug overfitting: improved {} while regressing {})",
                report.improved_tasks.join(", "),
                report.regressed_tasks.join(", ")
            )
        } else {
            String::new()
        };
        reasons.push(format!(
            "{} regressed held-out task(s) [{}] exceeds max_regressed_tasks={}{suffix}",
            report.regressed_tasks.len(),
            report.regressed_tasks.join(", "),
            g.max_regressed_tasks
        ));
    }
    if report.delta_pass_at_1 + RATE_EPS < g.min_delta_pass_at_1 {
        reasons.push(format!(
            "delta pass@1 {:+.2}% is below min_delta_pass_at_1 {:+.2}%",
            report.delta_pass_at_1 * 100.0,
            g.min_delta_pass_at_1 * 100.0
        ));
    }
    if let (Some(cap), Some(actual)) = (g.max_token_overhead_pct, report.overhead.delta_total_tokens_pct)
    {
        if actual > cap + RATE_EPS {
            reasons.push(format!(
                "token overhead {actual:+.2}% exceeds max_token_overhead_pct {cap:+.2}%"
            ));
        }
    }
    let eff_step_pct = report.overhead.delta_steps_pct.or(report.overhead.delta_turns_pct);
    if let (Some(cap), Some(actual)) = (g.max_step_overhead_pct, eff_step_pct) {
        if actual > cap + RATE_EPS {
            reasons.push(format!(
                "step overhead {actual:+.2}% exceeds max_step_overhead_pct {cap:+.2}%"
            ));
        }
    }
    if g.enforce_budgets {
        if let Some(ref b) = report.candidate_budget {
            if !b.passed {
                reasons.push(format!(
                    "candidate instruction overlay failed budget/frontmatter check ({} error(s))",
                    b.error_count
                ));
            }
        }
    }

    report.gate_passed = reasons.is_empty();
    report.verdict = if !report.gate_passed {
        AblationVerdict::Reject
    } else if !report.improved_tasks.is_empty()
        || report.overhead.delta_mean_total_tokens.is_some_and(|d| d < -RATE_EPS)
        || report.overlay_diff.as_ref().is_some_and(|d| d.delta_bytes < 0)
    {
        AblationVerdict::Promote
    } else {
        AblationVerdict::Neutral
    };
    report.gate_reasons = reasons;
}

/// Scores paired `baseline_id` vs `candidate_id` [`EvalRecord`]s, reusing [`build_report`], and
/// evaluates the zero-regression [`AblationGatePolicy`].
pub fn score_skill_ablation(
    records: &[EvalRecord],
    baseline_id: &str,
    candidate_id: &str,
    gate: &AblationGatePolicy,
) -> Result<SkillAblationReport, String> {
    if baseline_id.trim().is_empty() || candidate_id.trim().is_empty() {
        return Err("baseline_id and candidate_id must be non-empty".into());
    }
    if baseline_id == candidate_id {
        return Err("baseline_id and candidate_id must differ".into());
    }
    let relevant: Vec<EvalRecord> = records
        .iter()
        .filter(|r| r.candidate_id == baseline_id || r.candidate_id == candidate_id)
        .cloned()
        .collect();
    let summary = build_report(&relevant);
    let mut by_key: BTreeMap<(&str, &str), &TaskCandidateReport> = BTreeMap::new();
    for tr in &summary.per_task {
        by_key.insert((tr.task_id.as_str(), tr.candidate_id.as_str()), tr);
    }
    let mut recs_by_key: BTreeMap<(&str, &str), Vec<&EvalRecord>> = BTreeMap::new();
    let mut all_tasks = BTreeSet::new();
    for r in &relevant {
        all_tasks.insert(r.task_id.as_str());
        recs_by_key.entry((r.task_id.as_str(), r.candidate_id.as_str())).or_default().push(r);
    }

    let mut per_task = Vec::new();
    let mut improved_tasks = Vec::new();
    let mut regressed_tasks = Vec::new();
    let mut unchanged_tasks = Vec::new();
    let mut missing_in_baseline = Vec::new();
    let mut missing_in_candidate = Vec::new();
    let mut base_walls = Vec::new();
    let mut cand_walls = Vec::new();

    for tid in all_tasks {
        let (Some(bt), Some(ct)) = (by_key.get(&(tid, baseline_id)), by_key.get(&(tid, candidate_id)))
        else {
            if by_key.contains_key(&(tid, baseline_id)) {
                missing_in_candidate.push(tid.to_string());
            } else {
                missing_in_baseline.push(tid.to_string());
            }
            continue;
        };
        let b_recs = &recs_by_key[&(tid, baseline_id)];
        let c_recs = &recs_by_key[&(tid, candidate_id)];
        let b_rate = bt.passed as f64 / bt.trials.max(1) as f64;
        let c_rate = ct.passed as f64 / ct.trials.max(1) as f64;
        let d_rate = c_rate - b_rate;
        let outcome = if d_rate > RATE_EPS {
            improved_tasks.push(tid.to_string());
            TaskAblationOutcome::Improved
        } else if d_rate < -RATE_EPS {
            regressed_tasks.push(tid.to_string());
            TaskAblationOutcome::Regressed
        } else {
            unchanged_tasks.push(tid.to_string());
            TaskAblationOutcome::Unchanged
        };

        let b_tot = mean_opt(b_recs.iter().filter_map(|r| record_total_tokens(r)));
        let c_tot = mean_opt(c_recs.iter().filter_map(|r| record_total_tokens(r)));
        let b_steps = mean_opt(
            b_recs.iter().filter_map(|r| r.telemetry.quality.as_ref()?.steps.map(|s| s as f64)),
        );
        let c_steps = mean_opt(
            c_recs.iter().filter_map(|r| r.telemetry.quality.as_ref()?.steps.map(|s| s as f64)),
        );
        let b_tools = mean_opt(
            b_recs.iter().filter_map(|r| r.telemetry.quality.as_ref().map(|q| q.tool_calls as f64)),
        );
        let c_tools = mean_opt(
            c_recs.iter().filter_map(|r| r.telemetry.quality.as_ref().map(|q| q.tool_calls as f64)),
        );
        base_walls.push(bt.wall_ms_median);
        cand_walls.push(ct.wall_ms_median);

        per_task.push(TaskAblationDelta {
            task_id: tid.to_string(),
            kind: bt.kind.clone(),
            baseline_trials: bt.trials,
            baseline_passed: bt.passed,
            baseline_pass_rate: b_rate,
            candidate_trials: ct.trials,
            candidate_passed: ct.passed,
            candidate_pass_rate: c_rate,
            delta_pass_rate: d_rate,
            outcome,
            baseline_mean_tokens_in: bt.mean_tokens_in,
            candidate_mean_tokens_in: ct.mean_tokens_in,
            delta_mean_tokens_in: bt.mean_tokens_in.zip(ct.mean_tokens_in).map(|(b, c)| c - b),
            baseline_mean_tokens_cached: bt.mean_tokens_cached,
            candidate_mean_tokens_cached: ct.mean_tokens_cached,
            delta_mean_tokens_cached: bt
                .mean_tokens_cached
                .zip(ct.mean_tokens_cached)
                .map(|(b, c)| c - b),
            baseline_mean_tokens_out: bt.mean_tokens_out,
            candidate_mean_tokens_out: ct.mean_tokens_out,
            delta_mean_tokens_out: bt.mean_tokens_out.zip(ct.mean_tokens_out).map(|(b, c)| c - b),
            baseline_mean_total_tokens: b_tot,
            candidate_mean_total_tokens: c_tot,
            delta_mean_total_tokens: b_tot.zip(c_tot).map(|(b, c)| c - b),
            delta_total_tokens_pct: pct_delta(b_tot, c_tot),
            baseline_mean_steps: b_steps,
            candidate_mean_steps: c_steps,
            delta_mean_steps: b_steps.zip(c_steps).map(|(b, c)| c - b),
            delta_steps_pct: pct_delta(b_steps, c_steps),
            baseline_mean_turns: bt.mean_turns,
            candidate_mean_turns: ct.mean_turns,
            delta_mean_turns: bt.mean_turns.zip(ct.mean_turns).map(|(b, c)| c - b),
            delta_mean_tool_calls: b_tools.zip(c_tools).map(|(b, c)| c - b),
            baseline_wall_ms_median: bt.wall_ms_median,
            candidate_wall_ms_median: ct.wall_ms_median,
            delta_wall_ms_median: ct.wall_ms_median as i64 - bt.wall_ms_median as i64,
        });
    }

    let paired_tasks = per_task.len();
    let baseline_pass_at_1 =
        mean_opt(per_task.iter().map(|t| t.baseline_pass_rate)).unwrap_or(0.0);
    let candidate_pass_at_1 =
        mean_opt(per_task.iter().map(|t| t.candidate_pass_rate)).unwrap_or(0.0);

    let (b_in, c_in, d_in) =
        paired_mean(per_task.iter().map(|t| (t.baseline_mean_tokens_in, t.candidate_mean_tokens_in)));
    let (b_ca, c_ca, d_ca) = paired_mean(
        per_task.iter().map(|t| (t.baseline_mean_tokens_cached, t.candidate_mean_tokens_cached)),
    );
    let (b_out, c_out, d_out) = paired_mean(
        per_task.iter().map(|t| (t.baseline_mean_tokens_out, t.candidate_mean_tokens_out)),
    );
    let (b_tot, c_tot, d_tot) = paired_mean(
        per_task.iter().map(|t| (t.baseline_mean_total_tokens, t.candidate_mean_total_tokens)),
    );
    let (b_st, c_st, d_st) =
        paired_mean(per_task.iter().map(|t| (t.baseline_mean_steps, t.candidate_mean_steps)));
    let (b_tu, c_tu, d_tu) =
        paired_mean(per_task.iter().map(|t| (t.baseline_mean_turns, t.candidate_mean_turns)));
    let d_tools = mean_opt(per_task.iter().filter_map(|t| t.delta_mean_tool_calls));

    let overhead = AblationOverheadSummary {
        baseline_mean_tokens_in: b_in,
        candidate_mean_tokens_in: c_in,
        delta_mean_tokens_in: d_in,
        baseline_mean_tokens_cached: b_ca,
        candidate_mean_tokens_cached: c_ca,
        delta_mean_tokens_cached: d_ca,
        baseline_mean_tokens_out: b_out,
        candidate_mean_tokens_out: c_out,
        delta_mean_tokens_out: d_out,
        baseline_mean_total_tokens: b_tot,
        candidate_mean_total_tokens: c_tot,
        delta_mean_total_tokens: d_tot,
        delta_total_tokens_pct: pct_delta(b_tot, c_tot),
        baseline_mean_steps: b_st,
        candidate_mean_steps: c_st,
        delta_mean_steps: d_st,
        delta_steps_pct: pct_delta(b_st, c_st),
        baseline_mean_turns: b_tu,
        candidate_mean_turns: c_tu,
        delta_mean_turns: d_tu,
        delta_turns_pct: pct_delta(b_tu, c_tu),
        delta_mean_tool_calls: d_tools,
        delta_wall_ms_median: median_u64(cand_walls) as i64 - median_u64(base_walls) as i64,
    };

    let overfit_suspected = !improved_tasks.is_empty() && !regressed_tasks.is_empty();
    let mut report = SkillAblationReport {
        baseline_id: baseline_id.to_string(),
        candidate_id: candidate_id.to_string(),
        paired_tasks,
        baseline_pass_at_1,
        candidate_pass_at_1,
        delta_pass_at_1: candidate_pass_at_1 - baseline_pass_at_1,
        improved_tasks,
        regressed_tasks,
        unchanged_tasks,
        missing_in_baseline,
        missing_in_candidate,
        excluded_task_ids: Vec::new(),
        overfit_suspected,
        overhead,
        per_task,
        overlay_diff: None,
        baseline_manifest_sha256: None,
        candidate_manifest_sha256: None,
        candidate_budget: None,
        gate: gate.clone(),
        gate_passed: false,
        verdict: AblationVerdict::Reject,
        gate_reasons: Vec::new(),
    };
    evaluate_gate(&mut report);
    Ok(report)
}

fn arm_candidate(
    id: &str,
    cmd: &str,
    base_env: &BTreeMap<String, String>,
    staged: &StagedOverlay,
) -> Result<Candidate, String> {
    let mut env = base_env.clone();
    let skill_roots_json =
        serde_json::to_string(&staged.skill_roots).map_err(|e| e.to_string())?;
    let agent_roots_json =
        serde_json::to_string(&staged.agent_roots).map_err(|e| e.to_string())?;
    env.insert("EVAL_ABLATION_ARM".into(), id.to_string());
    env.insert("EVAL_OVERLAY_ROOT".into(), staged.root.display().to_string());
    env.insert("EVAL_SKILLS_MANIFEST".into(), staged.skills_manifest.display().to_string());
    env.insert("EVAL_AGENTS_MANIFEST".into(), staged.agents_manifest.display().to_string());
    env.insert("EVAL_SKILL_ROOTS".into(), skill_roots_json);
    env.insert("EVAL_AGENT_ROOTS".into(), agent_roots_json);
    env.insert("EVAL_OVERLAY_SHA256".into(), staged.manifest_sha256.clone());
    env.insert("IMP_SKILLS_CLI".into(), staged.skills_manifest.display().to_string());
    Ok(Candidate { id: id.to_string(), cmd: cmd.to_string(), env })
}

fn frontmatter_errors(arm: &str, budget: &BudgetCheckReport) -> Option<String> {
    let errs: Vec<String> = budget
        .findings
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                BudgetFindingKind::InvalidFrontmatter | BudgetFindingKind::UnreadableFile
            )
        })
        .map(|f| format!("{}: {}", f.rel_path, f.message))
        .collect();
    (!errs.is_empty())
        .then(|| format!("{arm} overlay contains invalid instruction file(s): {}", errs.join("; ")))
}

/// Stages `baseline` and `candidate` instruction overlays across all repo roots, executes paired
/// held-out trials via [`run_eval`], writes `results.jsonl`, `ablation_report.json`, and
/// `ablation_report.md` into `cfg.out_dir`, and returns the gated [`SkillAblationReport`].
pub async fn run_skill_ablation(cfg: &SkillAblationConfig) -> Result<SkillAblationReport, String> {
    if cfg.cmd.trim().is_empty() {
        return Err("ablation candidate command (--cmd) must not be empty".into());
    }
    fs::create_dir_all(&cfg.out_dir)
        .map_err(|e| format!("mkdir {}: {e}", cfg.out_dir.display()))?;
    let stage_root = cfg.out_dir.join("overlays");
    let baseline = stage_instruction_overlay(
        &cfg.repo_root,
        cfg.baseline_overlay.as_deref(),
        &cfg.baseline_remove,
        &cfg.extra_roots,
        cfg.include_downstream_layers,
        &cfg.budgets,
        &stage_root.join(ABLATION_BASELINE_ID),
    )?;
    let candidate = stage_instruction_overlay(
        &cfg.repo_root,
        cfg.candidate_overlay.as_deref(),
        &cfg.candidate_remove,
        &cfg.extra_roots,
        cfg.include_downstream_layers,
        &cfg.budgets,
        &stage_root.join(ABLATION_CANDIDATE_ID),
    )?;
    if let Some(err) = frontmatter_errors(ABLATION_BASELINE_ID, &baseline.budget) {
        return Err(err);
    }
    if let Some(err) = frontmatter_errors(ABLATION_CANDIDATE_ID, &candidate.budget) {
        return Err(err);
    }

    let query = TaskQuery {
        filter: cfg.filter.as_deref(),
        task_ids: &cfg.task_ids,
        tags: &cfg.tags,
        kind: cfg.kind.as_ref(),
    };
    let excluded: BTreeSet<&str> = cfg.exclude_task_ids.iter().map(String::as_str).collect();
    let mut selected_ids = Vec::new();
    let mut excluded_found = Vec::new();
    for task in load_tasks_filtered(&cfg.tasks_dir, &query)? {
        if excluded.contains(task.id.as_str()) {
            excluded_found.push(task.id.clone());
        } else {
            selected_ids.push(task.id.clone());
        }
    }
    if selected_ids.is_empty() {
        return Err("no held-out tasks remain after applying filters and --exclude-task".into());
    }

    let selected_set: BTreeSet<String> = selected_ids.iter().cloned().collect();
    let results_path = cfg.out_dir.join("results.jsonl");
    let run_cfg = RunConfig {
        tasks_dir: cfg.tasks_dir.clone(),
        candidates: vec![
            arm_candidate(ABLATION_BASELINE_ID, &cfg.cmd, &cfg.env, &baseline)?,
            arm_candidate(ABLATION_CANDIDATE_ID, &cfg.cmd, &cfg.env, &candidate)?,
        ],
        trials: cfg.trials.max(1),
        jobs: cfg.jobs.max(1),
        out_path: results_path.clone(),
        resume: cfg.resume,
        task_ids: selected_ids,
        timeout_secs: cfg.timeout_secs,
        ..RunConfig::default()
    };
    let _ = run_eval(&run_cfg).await?;
    let all_records: Vec<EvalRecord> = crate::read_records(&results_path)?
        .into_iter()
        .filter(|r| selected_set.contains(&r.task_id))
        .collect();
    let mut report =
        score_skill_ablation(&all_records, ABLATION_BASELINE_ID, ABLATION_CANDIDATE_ID, &cfg.gate)?;
    report.excluded_task_ids = excluded_found;
    report.overlay_diff = Some(diff_instruction_budgets(&baseline.budget, &candidate.budget));
    report.baseline_manifest_sha256 = Some(baseline.manifest_sha256);
    report.candidate_manifest_sha256 = Some(candidate.manifest_sha256);
    report.candidate_budget = Some(candidate.budget);
    evaluate_gate(&mut report);

    let json_bytes = serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?;
    write_atomic_file(&cfg.out_dir.join("ablation_report.json"), &json_bytes)?;
    write_atomic_file(
        &cfg.out_dir.join("ablation_report.md"),
        format_skill_ablation_report(&report).as_bytes(),
    )?;
    Ok(report)
}

fn fmt_signed(v: Option<f64>, prec: usize) -> String {
    v.map_or_else(|| "-".into(), |x| format!("{x:+.prec$}"))
}

fn fmt_pct(v: Option<f64>) -> String {
    v.map_or_else(|| "-".into(), |x| format!("{x:+.1}%"))
}

pub fn format_skill_ablation_report(r: &SkillAblationReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "## Skill Ablation Report: `{}` vs `{}` — **{}**",
        r.baseline_id,
        r.candidate_id,
        r.verdict.as_str()
    );
    let _ = writeln!(
        out,
        "- Paired tasks: {} | pass@1: {:.1}% -> {:.1}% ({:+.1}%) | improved: {} | regressed: {} | unchanged: {}",
        r.paired_tasks,
        r.baseline_pass_at_1 * 100.0,
        r.candidate_pass_at_1 * 100.0,
        r.delta_pass_at_1 * 100.0,
        r.improved_tasks.len(),
        r.regressed_tasks.len(),
        r.unchanged_tasks.len()
    );
    let _ = writeln!(
        out,
        "- Overhead (paired mean): tokens_in {} | tokens_out {} | total {} ({}) | steps {} ({}) | turns {} ({}) | wall_ms_median {:+}",
        fmt_signed(r.overhead.delta_mean_tokens_in, 1),
        fmt_signed(r.overhead.delta_mean_tokens_out, 1),
        fmt_signed(r.overhead.delta_mean_total_tokens, 1),
        fmt_pct(r.overhead.delta_total_tokens_pct),
        fmt_signed(r.overhead.delta_mean_steps, 2),
        fmt_pct(r.overhead.delta_steps_pct),
        fmt_signed(r.overhead.delta_mean_turns, 2),
        fmt_pct(r.overhead.delta_turns_pct),
        r.overhead.delta_wall_ms_median
    );
    if let Some(ref d) = r.overlay_diff {
        let _ = writeln!(
            out,
            "- Overlay diff: +{} added, ~{} modified, -{} removed, {} unchanged ({:+} lines, {:+} bytes)",
            d.added.len(),
            d.modified.len(),
            d.removed.len(),
            d.unchanged_count,
            d.delta_lines,
            d.delta_bytes
        );
    }
    if !r.excluded_task_ids.is_empty() {
        let _ = writeln!(out, "- Excluded task(s): {}", r.excluded_task_ids.join(", "));
    }
    if !r.gate_reasons.is_empty() {
        let _ = writeln!(out, "- Gate failures:");
        for reason in &r.gate_reasons {
            let _ = writeln!(out, "  - {reason}");
        }
    }
    if !r.per_task.is_empty() {
        let _ = writeln!(
            out,
            "\n| Task | Outcome | Base | Cand | Δ pass | Δ tokens | Δ steps | Δ turns | Δ wall ms |"
        );
        let _ = writeln!(out, "|---|---|---:|---:|---:|---:|---:|---:|---:|");
        for t in &r.per_task {
            let outcome = match t.outcome {
                TaskAblationOutcome::Improved => "IMPROVED",
                TaskAblationOutcome::Regressed => "REGRESSED",
                TaskAblationOutcome::Unchanged => "UNCHANGED",
            };
            let _ = writeln!(
                out,
                "| {} | {} | {}/{} | {}/{} | {:+.1}% | {} | {} | {} | {:+} |",
                t.task_id,
                outcome,
                t.baseline_passed,
                t.baseline_trials,
                t.candidate_passed,
                t.candidate_trials,
                t.delta_pass_rate * 100.0,
                fmt_signed(t.delta_mean_total_tokens, 1),
                fmt_signed(t.delta_mean_steps, 2),
                fmt_signed(t.delta_mean_turns, 2),
                t.delta_wall_ms_median
            );
        }
    }
    out
}

pub fn format_budget_check_report(r: &BudgetCheckReport) -> String {
    let mut out = String::new();
    let status = if r.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "Skill/Agent budget check: {status} ({} doc(s) across {} root(s), {} error(s), {} warning(s))",
        r.docs.len(),
        r.roots_scanned.len(),
        r.error_count,
        r.warning_count
    );
    for f in &r.findings {
        let sev = match f.severity {
            BudgetSeverity::Error => "ERROR",
            BudgetSeverity::Warning => "WARN",
        };
        let _ = writeln!(out, "  [{sev}] {}: {}", f.rel_path, f.message);
    }
    out
}
