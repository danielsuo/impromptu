//! System-run task checks: the evidence that finished work was tested.
//!
//! A task declares shell commands in `body.checks`. After the worker hands the task to
//! `status:in_review`, `TaskDispatcher` runs each command itself in the worker's workspace and
//! records the result as a [`CheckRun`] at `state:<dispatcher>:swarm.check_run.<task_id>`.
//!
//! What makes the record evidence: only the dispatcher's principal may write under its own
//! `state:` ids, agent-facing write tools refuse these ids even for an agent that shares that
//! principal (the lead), and readers accept only records the dispatcher owns. It does not protect
//! against a program that holds the local store credentials. `ReviewGate` refuses `status:approved` / `status:done` unless the latest record passed for the
//! task's current commands. A worker's own `verified_receipt` is a claim and never counts here.

use crate::actors::canonical_actor_id;
use crate::store_util::{has_tag, sanitize_state_segment};
use impromptu_core::pkg::sha256_hex_bytes;
use impromptu_core::state::{
    format_state_node_id, Caller, CommitOp, Node, Precondition, StoreBackend, StoreBackendExt,
    STATE_CHECK_RUN_KEY_PREFIX,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Tag on every [`CheckRun`] node.
pub const TAG_CHECK_RUN: &str = "check_run";
/// Task body field listing the commands the system runs.
pub const BODY_CHECKS: &str = "checks";
/// Bytes of combined output kept per command, taken from the end, where failures are reported.
const MAX_OUTPUT_TAIL_BYTES: usize = 4 * 1024;
const MAX_PREVIOUS_RUNS: usize = 5;
/// Times files may change after passing checks before the task is parked for a person.
pub(crate) const MAX_FILE_DRIFTS: u32 = 2;
/// Version-control data, dependencies and tool caches: running a check rewrites these, so they
/// are left out of the file digest.
const DIGEST_SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".jj",
    "target",
    "node_modules",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".venv",
];
const MAX_DIGEST_FILES: usize = 50_000;
const MAX_DIGEST_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    Passed,
    Failed,
    TimedOut,
    /// The command never started, for example because shell policy refused it.
    NotRun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub command: String,
    pub outcome: CheckOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    #[serde(default)]
    pub output_tail: String,
    #[serde(default)]
    pub output_truncated: bool,
}

/// One-line history of an earlier run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRunSummary {
    pub run: u32,
    pub passed: bool,
    pub finished_at_ms: i64,
    #[serde(default)]
    pub files_digest: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    pub task_id: String,
    pub run: u32,
    pub passed: bool,
    /// Digest of the command list this run covered.
    pub checks_digest: String,
    /// Digest of the workspace's paths and contents once the checks finished.
    #[serde(default)]
    pub files_digest: Option<String>,
    /// Why `files_digest` is missing, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_digest_error: Option<String>,
    #[serde(default)]
    pub workspace_path: Option<String>,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    #[serde(default)]
    pub checks: Vec<CheckResult>,
    /// Set when the work changed after this run, so it no longer proves anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_reason: Option<String>,
    /// Failed runs in a row, which the dispatcher uses to stop retrying.
    #[serde(default)]
    pub failed_in_a_row: u32,
    /// Times files were found changed after passing checks.
    #[serde(default)]
    pub file_drifts: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previous: Vec<CheckRunSummary>,
}

impl CheckRun {
    /// Parses a stored record, accepting only one the dispatcher wrote for `task_id`.
    pub fn from_node(node: &Node, dispatcher: &str, task_id: &str) -> Option<Self> {
        if node.deleted || !has_tag(&node.tags, TAG_CHECK_RUN) {
            return None;
        }
        let run: Self = serde_json::from_value(node.body.clone()).ok()?;
        let genuine = canonical_actor_id(&node.owner).ok()? == canonical_actor_id(dispatcher).ok()?
            && run.task_id == task_id;
        genuine.then_some(run)
    }

    /// Whether this run still describes the task's current commands and work.
    pub fn is_current(&self, commands: &[String]) -> bool {
        self.superseded_reason.is_none() && self.checks_digest == checks_digest(commands)
    }

    /// Explains to the worker what failed, with the end of each failing command's output.
    pub fn failure_report(&self) -> String {
        let mut out = format!("The system ran this task's checks (run {}) and they did not pass.", self.run);
        for c in self.checks.iter().filter(|c| c.outcome != CheckOutcome::Passed) {
            out.push_str(&format!("\n`{}`: {}", c.command, c.describe()));
            if !c.output_tail.trim().is_empty() {
                out.push_str(&format!("\n{}", c.output_tail.trim()));
            }
        }
        out
    }
}

impl CheckResult {
    pub fn describe(&self) -> String {
        match (self.outcome, self.exit_code) {
            (CheckOutcome::Passed, _) => "passed (exit 0)".into(),
            (CheckOutcome::Failed, Some(code)) => format!("failed (exit {code})"),
            (CheckOutcome::Failed, None) => "failed".into(),
            (CheckOutcome::TimedOut, _) => "timed out".into(),
            (CheckOutcome::NotRun, _) => "could not be run".into(),
        }
    }
}

pub fn check_run_node_id(dispatcher: &str, task_id: &str) -> Result<String, String> {
    let key = format!("{STATE_CHECK_RUN_KEY_PREFIX}{}", sanitize_state_segment(task_id));
    format_state_node_id(&canonical_actor_id(dispatcher)?, &key)
}

/// The commands `body.checks` declares.
pub fn task_checks(body: &Value) -> Vec<String> {
    body.get(BODY_CHECKS)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn checks_digest(commands: &[String]) -> String {
    sha256_hex_bytes(commands.join("\0").as_bytes())
}

pub fn read_check_run(
    store: &dyn StoreBackend,
    dispatcher: &str,
    task_id: &str,
) -> Result<Option<CheckRun>, String> {
    let node = store.node_get(&check_run_node_id(dispatcher, task_id)?)?;
    Ok(node.and_then(|n| CheckRun::from_node(&n, dispatcher, task_id)))
}

/// Writes `run` as the dispatcher, over exactly the version it was based on.
pub(crate) fn write_check_run(
    store: &dyn StoreBackend,
    dispatcher: &Caller,
    run: &CheckRun,
    expected: u64,
) -> Result<(), String> {
    let id = check_run_node_id(&dispatcher.principal, &run.task_id)?;
    let body = serde_json::to_value(run).map_err(|e| e.to_string())?;
    store
        .commit_as(
            dispatcher,
            &[Precondition::NodeVersion { id: id.clone(), expected }],
            &[CommitOp::PutNode {
                id: Some(id),
                tags: vec!["state".into(), TAG_CHECK_RUN.into()],
                owner: dispatcher.principal.clone(),
                body,
            }],
        )
        .map(|_| ())
        .map_err(|e| format!("could not record checks for '{}': {e}", run.task_id))
}

/// Marks the latest run as no longer proving the task's work.
pub(crate) fn supersede_check_run(
    store: &dyn StoreBackend,
    dispatcher: &Caller,
    task_id: &str,
    reason: &str,
    is_drift: bool,
) -> Result<(), String> {
    let Some(node) = store.node_get(&check_run_node_id(&dispatcher.principal, task_id)?)? else {
        return Ok(());
    };
    let Some(mut run) = CheckRun::from_node(&node, &dispatcher.principal, task_id)
        .filter(|r| r.superseded_reason.is_none())
    else {
        return Ok(());
    };
    run.superseded_reason = Some(reason.to_string());
    run.file_drifts = run.file_drifts.saturating_add(u32::from(is_drift));
    write_check_run(store, dispatcher, &run, node.version)
}

/// Builds the next record from fresh results, carrying counters and history forward.
pub(crate) fn next_check_run(prior: Option<CheckRun>, mut next: CheckRun) -> CheckRun {
    next.passed = !next.checks.is_empty()
        && next.checks.iter().all(|c| c.outcome == CheckOutcome::Passed);
    next.run = 1;
    next.failed_in_a_row = u32::from(!next.passed);
    if let Some(p) = prior {
        next.run = p.run.saturating_add(1);
        next.file_drifts = p.file_drifts;
        if !next.passed {
            next.failed_in_a_row = p.failed_in_a_row.saturating_add(1);
        }
        next.previous = p.previous;
        next.previous.push(CheckRunSummary {
            run: p.run,
            passed: p.passed,
            finished_at_ms: p.finished_at_ms,
            files_digest: p.files_digest,
        });
        let extra = next.previous.len().saturating_sub(MAX_PREVIOUS_RUNS);
        next.previous.drain(..extra);
    }
    next
}

/// Turns the shell tool's reply into a result. The tool writes `exit_code: N` as the first line,
/// ahead of anything the command prints, so output can't imitate it.
pub(crate) fn parse_shell_reply(
    command: &str,
    reply: Result<String, String>,
    started_at_ms: i64,
    finished_at_ms: i64,
) -> CheckResult {
    let (outcome, exit_code, text) = match reply {
        Ok(raw) => {
            let (first, rest) = raw.split_once('\n').unwrap_or((raw.as_str(), ""));
            match first.strip_prefix("exit_code:").and_then(|c| c.trim().parse::<i32>().ok()) {
                Some(0) => (CheckOutcome::Passed, Some(0), rest.to_string()),
                Some(124) if rest.contains("Command timed out after") => {
                    (CheckOutcome::TimedOut, Some(124), rest.to_string())
                }
                Some(code) => (CheckOutcome::Failed, Some(code), rest.to_string()),
                None => (CheckOutcome::NotRun, None, raw),
            }
        }
        Err(reason) => (CheckOutcome::NotRun, None, reason),
    };
    let text = text.trim();
    let mut cut = text.len().saturating_sub(MAX_OUTPUT_TAIL_BYTES);
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    CheckResult {
        command: command.to_string(),
        outcome,
        exit_code,
        started_at_ms,
        finished_at_ms,
        output_tail: text[cut..].to_string(),
        output_truncated: cut > 0,
    }
}

/// Digest of every file path, executable bit and content under `root`. Blocking.
pub(crate) fn files_digest(root: &Path) -> Result<String, String> {
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries =
            std::fs::read_dir(&dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            if meta.is_dir() {
                if !DIGEST_SKIPPED_DIRS.iter().any(|d| entry.file_name() == *d) {
                    stack.push(path);
                }
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned();
            let digest = if meta.file_type().is_symlink() {
                let to = std::fs::read_link(&path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                format!("link:{}", to.display())
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
                if files.len() >= MAX_DIGEST_FILES || total > MAX_DIGEST_BYTES {
                    return Err("the workspace is too large to fingerprint".into());
                }
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                format!("{}:{}", is_executable(&meta), sha256_hex_bytes(&bytes))
            } else {
                continue;
            };
            files.insert(rel, digest);
        }
    }
    let listing = serde_json::to_vec(&files).map_err(|e| e.to_string())?;
    Ok(format!("sha256:{}", sha256_hex_bytes(&listing)))
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_output_cannot_imitate_a_pass() {
        let r = parse_shell_reply("t", Ok("exit_code: 1\nstdout:\nexit_code: 0\n".into()), 1, 2);
        assert_eq!((r.outcome, r.exit_code), (CheckOutcome::Failed, Some(1)));
        let r = parse_shell_reply("t", Ok("looks fine to me\n".into()), 1, 2);
        assert_eq!(r.outcome, CheckOutcome::NotRun);
        let r = parse_shell_reply("t", Err("blocked by policy".into()), 1, 2);
        assert_eq!((r.outcome, r.output_tail.as_str()), (CheckOutcome::NotRun, "blocked by policy"));
        let long = format!("exit_code: 1\n{}é END", "é".repeat(MAX_OUTPUT_TAIL_BYTES));
        let r = parse_shell_reply("t", Ok(long), 1, 2);
        assert!(r.output_truncated && r.output_tail.ends_with("END"));
        // No results is never a pass.
        assert!(!next_check_run(None, CheckRun::default()).passed);
    }

    #[test]
    fn files_digest_sees_edits_and_ignores_tool_caches() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.py"), "1").unwrap();
        let first = files_digest(dir.path()).unwrap();
        std::fs::create_dir(dir.path().join("__pycache__")).unwrap();
        std::fs::write(dir.path().join("__pycache__/a.pyc"), "x").unwrap();
        assert_eq!(files_digest(dir.path()).unwrap(), first);
        std::fs::write(dir.path().join("a.py"), "2").unwrap();
        assert_ne!(files_digest(dir.path()).unwrap(), first);
    }
}
