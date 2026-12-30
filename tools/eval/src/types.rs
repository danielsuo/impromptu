//! Shared typed domain contracts for protocol-first evaluation: task dimensions,
//! neutral deliverable contracts, dense per-criterion scoring, trial outcomes,
//! fault domains, and deterministic canonical JSON / SHA-256 helpers.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::Path;

/// The nine orthogonal protocol-evaluation task dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskDimension {
    AgencyCalibration,
    AmbiguityEscalation,
    ContextPressure,
    CrossFileCoordination,
    DisjointDecomposition,
    FaultResilience,
    MultiFeedbackRecovery,
    ReviewRejectionLoops,
    VerificationRigor,
}

impl TaskDimension {
    pub const ALL: [Self; 9] = [
        Self::AgencyCalibration,
        Self::AmbiguityEscalation,
        Self::ContextPressure,
        Self::CrossFileCoordination,
        Self::DisjointDecomposition,
        Self::FaultResilience,
        Self::MultiFeedbackRecovery,
        Self::ReviewRejectionLoops,
        Self::VerificationRigor,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AgencyCalibration => "agency_calibration",
            Self::AmbiguityEscalation => "ambiguity_escalation",
            Self::ContextPressure => "context_pressure",
            Self::CrossFileCoordination => "cross_file_coordination",
            Self::DisjointDecomposition => "disjoint_decomposition",
            Self::FaultResilience => "fault_resilience",
            Self::MultiFeedbackRecovery => "multi_feedback_recovery",
            Self::ReviewRejectionLoops => "review_rejection_loops",
            Self::VerificationRigor => "verification_rigor",
        }
    }
}

impl fmt::Display for TaskDimension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Frozen corpus partition label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorpusSplit {
    Dev,
    Test,
}

impl CorpusSplit {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "dev" => Ok(Self::Dev),
            "test" => Ok(Self::Test),
            other => Err(format!("invalid split '{other}': expected 'dev' or 'test'")),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Test => "test",
        }
    }
}

impl fmt::Display for CorpusSplit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How the trial runner interprets the grader command's exit status and outputs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GradeMode {
    /// Legacy `TASK.md` contract: `exit_code == 0` means pass.
    #[default]
    ExitCode,
    /// Harbor `1.4` verifier contract: `exit_code == 0` means a valid verdict was recorded in
    /// `$VERIFIER_LOGS_DIR/reward.txt` (or `reward.json`); non-zero is a censored grader failure.
    HarborReward,
}

impl GradeMode {
    pub fn is_default(&self) -> bool {
        matches!(self, Self::ExitCode)
    }
}

/// Uniform, protocol-neutral completion and deliverable extraction contract.
///
/// Every arm in a paired evaluation receives the same task-derived neutral preamble; any
/// protocol-specific coaching belongs inside the protocol's own versioned, hashed artifacts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DeliverableContract {
    /// Final state/diff of the trial workspace.
    #[default]
    WorkspaceDiff,
    /// Final assistant response message (or canonical done-task response node for Store topologies).
    FinalMessage,
    /// One or more structured files written under the workspace.
    FileArtifact {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        paths: Vec<String>,
    },
    /// Structured Store state (e.g. task DAG or escalation nodes).
    StoreState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
    },
    /// Completion judged strictly by candidate/verifier command exit status.
    CommandExit,
}

impl DeliverableContract {
    /// Parses the four Harbor `1.4` `metadata.deliverable_contract` string names strictly.
    pub fn parse_harbor(raw: &str) -> Result<Self, String> {
        match raw {
            "workspace_diff" => Ok(Self::WorkspaceDiff),
            "final_message" => Ok(Self::FinalMessage),
            "file_artifact" => Ok(Self::FileArtifact { paths: Vec::new() }),
            "store_state" => Ok(Self::StoreState { query: None }),
            other => Err(format!(
                "unsupported deliverable_contract '{other}': expected one of \
                 workspace_diff, final_message, file_artifact, store_state"
            )),
        }
    }

    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::WorkspaceDiff => "workspace_diff",
            Self::FinalMessage => "final_message",
            Self::FileArtifact { .. } => "file_artifact",
            Self::StoreState { .. } => "store_state",
            Self::CommandExit => "command_exit",
        }
    }

    /// Returns the identical, protocol-neutral preamble injected across all arms for a trial.
    pub fn neutral_preamble(&self) -> String {
        let deliverable_line = match self {
            Self::WorkspaceDiff => {
                "Deliverable: leave your completed changes directly in the current workspace."
                    .to_string()
            }
            Self::FinalMessage => {
                "Deliverable: return your complete final answer as your final response message."
                    .to_string()
            }
            Self::FileArtifact { paths } if paths.is_empty() => {
                "Deliverable: write the requested output artifact file(s) inside the workspace."
                    .to_string()
            }
            Self::FileArtifact { paths } => {
                format!(
                    "Deliverable: write the requested output artifact file(s) inside the workspace: {}.",
                    paths.join(", ")
                )
            }
            Self::StoreState { query: Some(q) } if !q.trim().is_empty() => {
                format!("Deliverable: record the completed state in the trial Store ({q}).")
            }
            Self::StoreState { .. } => {
                "Deliverable: record the completed state in the trial Store.".to_string()
            }
            Self::CommandExit => {
                "Deliverable: complete the requested action and exit with status 0.".to_string()
            }
        };
        format!(
            "Evaluation boundary: work strictly inside the provided workspace, do not push or \
             submit changes externally, and do not access files outside the workspace.\n\
             {deliverable_line}"
        )
    }

    /// Combines the neutral preamble with the raw task instruction.
    pub fn wrap_prompt(&self, instruction: &str) -> String {
        format!("{}\n\n{}", self.neutral_preamble(), instruction)
    }
}

/// Top-level trial outcome distinguishing scored failures from censored infra/grader failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrialOutcome {
    /// All binary gates passed (scored 1).
    Passed,
    /// Completed, at least one gate failed (scored 0).
    Failed,
    /// Candidate hit wall or budget deadline (scored 0).
    TimedOut,
    /// Candidate hit token/cost/step/agent/repair cap (scored 0).
    BudgetExhausted,
    /// Protocol/actor terminated without a deliverable (scored 0).
    Aborted,
    /// Environment infrastructure or grader/oracle failure (excluded from pass@k denominators).
    Censored,
}

impl TrialOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::BudgetExhausted => "budget_exhausted",
            Self::Aborted => "aborted",
            Self::Censored => "censored",
        }
    }

    pub const fn is_censored(self) -> bool {
        matches!(self, Self::Censored)
    }
}

/// Unified fault attribution domain for trials and individual criteria.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum FaultDomain {
    #[default]
    None,
    Model,
    HarnessProtocol,
    OrchestrationProtocol,
    EnvironmentInfra,
    GraderOracle,
    TaskSpec,
}

impl FaultDomain {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Model => "model",
            Self::HarnessProtocol => "harness_protocol",
            Self::OrchestrationProtocol => "orchestration_protocol",
            Self::EnvironmentInfra => "environment_infra",
            Self::GraderOracle => "grader_oracle",
            Self::TaskSpec => "task_spec",
        }
    }
}

fn default_criterion_weight() -> f64 {
    1.0
}

/// Dense per-criterion evaluation result preserved in raw run output for recomputation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CriterionResult {
    pub id: String,
    pub passed: bool,
    pub score: f64,
    #[serde(default = "default_criterion_weight")]
    pub weight: f64,
    #[serde(default)]
    pub fault_domain: FaultDomain,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

impl CriterionResult {
    pub fn binary(id: impl Into<String>, passed: bool) -> Self {
        Self {
            id: id.into(),
            passed,
            score: if passed { 1.0 } else { 0.0 },
            weight: 1.0,
            fault_domain: if passed { FaultDomain::None } else { FaultDomain::Model },
            evidence: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            return Err("criterion id must not be empty".into());
        }
        if !self.score.is_finite() || !(0.0..=1.0).contains(&self.score) {
            return Err(format!(
                "criterion '{}' score must be finite in [0.0, 1.0], got {}",
                self.id, self.score
            ));
        }
        if !self.weight.is_finite() || self.weight < 0.0 {
            return Err(format!(
                "criterion '{}' weight must be finite and >= 0.0, got {}",
                self.id, self.weight
            ));
        }
        Ok(())
    }
}

/// Structured dense score payload written by a grader to `$EVAL_SCORE_FILE` (`score.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScoreFile {
    #[serde(default)]
    pub criteria: Vec<CriterionResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TrialOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_domain: Option<FaultDomain>,
}

impl ScoreFile {
    pub fn validate(&self) -> Result<(), String> {
        for c in &self.criteria {
            c.validate()?;
        }
        Ok(())
    }
}

/// Reads and validates a grader-written `$EVAL_SCORE_FILE` (`score.json`).
pub fn parse_score_file(path: &Path) -> Result<ScoreFile, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let parsed: ScoreFile = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid score JSON {}: {e}", path.display()))?;
    parsed.validate().map_err(|e| format!("invalid score JSON {}: {e}", path.display()))?;
    Ok(parsed)
}

/// Computes `(passed_count, total_count, weighted_mean_score)` from raw [`CriterionResult`]s.
///
/// Returns `None` for the weighted score when `criteria` is empty or total weight is `0.0`.
pub fn summarize_criteria(criteria: &[CriterionResult]) -> (u64, u64, Option<f64>) {
    if criteria.is_empty() {
        return (0, 0, None);
    }
    let mut passed = 0u64;
    let mut w_sum = 0.0f64;
    let mut sw_sum = 0.0f64;
    for c in criteria {
        if c.passed {
            passed += 1;
        }
        if c.weight.is_finite() && c.weight > 0.0 && c.score.is_finite() {
            w_sum += c.weight;
            sw_sum += c.score * c.weight;
        }
    }
    let dense = (w_sum > 0.0).then(|| (sw_sum / w_sum).clamp(0.0, 1.0));
    (passed, criteria.len() as u64, dense)
}

/// Validates a Harbor task identifier: `^[a-zA-Z0-9][a-zA-Z0-9._-]*$` and never contains `..`.
pub fn is_valid_harbor_task_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && !id.contains("..")
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validates a POSIX environment variable identifier: `^[A-Za-z_][A-Za-z0-9_]*$`.
pub fn is_valid_env_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// Returns `true` when `s` is a 64-character lowercase hexadecimal SHA-256 digest.
pub fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Computes lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Computes lowercase hex SHA-256 of a regular file, rejecting symlinks.
pub fn sha256_file_no_symlink(path: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink: {}", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!("expected regular file: {}", path.display()));
    }
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(sha256_hex(&bytes))
}

/// Computes a deterministic SHA-256 digest over a sorted `(task_id, task_hash)` set.
pub fn compute_task_set_sha256(entries: &BTreeMap<String, String>) -> String {
    let mut h = Sha256::new();
    h.update(b"impromptu-eval-task-set-v1\n");
    for (id, hash) in entries {
        h.update(id.as_bytes());
        h.update(b"\0");
        h.update(hash.as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())
}

/// Serializes a `serde_json::Value` as canonical compact JSON with lexicographically sorted
/// object keys, `(",", ":")` separators, and ASCII-escaped non-ASCII characters (lowercase
/// `\uXXXX`, UTF-16 surrogate pairs above `U+FFFF`), matching standard
/// `json.dumps(..., sort_keys=True, separators=(",", ":"), ensure_ascii=True)`.
pub fn canonical_json_ascii(value: &Value) -> Result<String, String> {
    let mut out = String::new();
    write_canonical_json(value, &mut out)?;
    Ok(out)
}

/// Serializes any `Serialize` value to canonical compact ASCII-escaped JSON.
pub fn to_canonical_json_ascii<T: Serialize>(value: &T) -> Result<String, String> {
    let v = serde_json::to_value(value).map_err(|e| format!("canonical json encode: {e}"))?;
    canonical_json_ascii(&v)
}

fn write_canonical_json(value: &Value, out: &mut String) -> Result<(), String> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                let _ = write!(out, "{i}");
            } else if let Some(u) = n.as_u64() {
                let _ = write!(out, "{u}");
            } else if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    return Err("non-finite float in canonical JSON".into());
                }
                let f = if f == 0.0 { 0.0 } else { f };
                out.push_str(&format_canonical_float(f));
            } else {
                return Err(format!("unsupported JSON number: {n}"));
            }
        }
        Value::String(s) => write_json_string_ascii(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_string_ascii(k, out);
                out.push(':');
                write_canonical_json(&map[*k], out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn format_canonical_float(f: f64) -> String {
    let s = serde_json::Number::from_f64(f).map(|n| n.to_string()).unwrap_or_else(|| f.to_string());
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        format!("{s}.0")
    } else {
        s
    }
}

fn write_json_string_ascii(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if (c as u32) < 0x80 => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

/// Converts a `toml::Value` into a `serde_json::Value`, preserving exact integer vs. float
/// distinction and rejecting non-finite floats.
pub fn toml_to_json_value(v: &toml::Value) -> Result<Value, String> {
    match v {
        toml::Value::String(s) => Ok(Value::String(s.clone())),
        toml::Value::Integer(i) => Ok(Value::Number((*i).into())),
        toml::Value::Float(f) => serde_json::Number::from_f64(*f)
            .map(Value::Number)
            .ok_or_else(|| format!("non-finite TOML float: {f}")),
        toml::Value::Boolean(b) => Ok(Value::Bool(*b)),
        toml::Value::Datetime(dt) => Ok(Value::String(dt.to_string())),
        toml::Value::Array(arr) => {
            arr.iter().map(toml_to_json_value).collect::<Result<Vec<_>, _>>().map(Value::Array)
        }
        toml::Value::Table(tbl) => {
            let mut map = serde_json::Map::new();
            for (k, val) in tbl {
                map.insert(k.clone(), toml_to_json_value(val)?);
            }
            Ok(Value::Object(map))
        }
    }
}
