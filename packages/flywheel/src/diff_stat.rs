//! Portable, fail-closed VCS `diff_stat` collector (`git` and `jj`) and pure frontend diff
//! classifier.
//!
//! Excludes regular generated frontend outputs under `clients/web/dist/**`, `clients/web/*/dist/**`, and
//! `<plugin_root>/*/ui/dist/**` (including `clients/web/dist/asset_manifest.json`) from `non_test_lines`
//! and `total_lines`, reporting them separately in [`DiffStatSummary::generated_dist_lines`] while
//! preserving every changed path in [`DiffStatReport::files`] for downstream allowlist checks.
//! Orphan `dist/`-only diffs (zero changed hand-authored non-test UI source lines) are flagged via
//! [`DiffStatSummary::orphan_dist_only`], counted in `non_test_lines` and `total_lines`, and left
//! un-zeroed in [`DiffStatReport::files`] so hand-edited `dist/` artifacts cannot bypass source
//! tracking.

use crate::ui_assets::{
    is_frontend_test_path, is_safe_plugin_name, is_safe_segment, RepoChangedFile,
    ALLOWED_UI_DIST_FILES, DEFAULT_PLUGIN_ROOT_PREFIXES,
};
use crate::child::ChildProcessGroup;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Default per-command timeout for VCS `diff-stat` invocations.
pub const DEFAULT_DIFF_STAT_CMD_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum non-generated unified diff byte size accepted for fast-track inspection.
pub const MAX_FAST_TRACK_DIFF_BYTES: usize = 256 * 1024;
/// Maximum total raw unified diff byte size (including generated `dist/` outputs).
pub const MAX_FAST_TRACK_TOTAL_DIFF_BYTES: usize = 1024 * 1024;
/// Maximum byte length of any single added/deleted non-generated line (blocks minified payloads).
pub const MAX_FAST_TRACK_DIFF_LINE_BYTES: usize = 4096;
/// Maximum byte length of a single added/deleted line inside a generated frontend output
/// (e.g. minified `clients/web/dist/{boot.js,boot.css,theme.css}`).
pub const MAX_FAST_TRACK_GENERATED_LINE_BYTES: usize = 128 * 1024;
/// `jj log` template yielding `<full_commit_id>\t<empty>\t<conflict>\n`.
pub const JJ_FULL_COMMIT_TEMPLATE: &str =
    "commit_id ++ \"\\t\" ++ empty ++ \"\\t\" ++ conflict ++ \"\\n\"";

const GIT_EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const STDERR_CAP_BYTES: usize = 16 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(15);
const TERM_GRACE: Duration = Duration::from_millis(75);

/// Per-file diff statistics matching `review_fast_track`'s JSON wire schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiffFileStat {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub added: usize,
    pub deleted: usize,
    #[serde(default)]
    pub binary: bool,
    #[serde(default)]
    pub special_mode: bool,
    /// Explicit creation status when known from VCS diff headers (`Some(true)` for newly added,
    /// copied, or untracked files; `Some(false)` for existing-file edits, deletions, or renames;
    /// `None` when omitted/unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_new: Option<bool>,
}

/// Verified VCS diff summary matching `review_fast_track`'s strict wire schema
/// (`{ change_id, snapshot_hash, files }`).
///
/// Regular generated frontend outputs remain listed in `files` so downstream path/mode/rename
/// allowlists inspect every changed file. Their `added`/`deleted` counts are zeroed when at least
/// one hand-authored non-test UI source file changed, and preserved verbatim on orphan `dist/`-only
/// diffs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiffStatReport {
    pub change_id: String,
    pub snapshot_hash: String,
    pub files: Vec<DiffFileStat>,
}

/// Line-count breakdown computed over raw [`DiffFileStat`] entries (before wire zeroing).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStatSummary {
    /// Non-test changed lines (`added + deleted`). Excludes `generated_dist_lines` unless
    /// `orphan_dist_only` is `true`, in which case `generated_dist_lines` is included here.
    pub non_test_lines: usize,
    /// Frontend test changed lines (`added + deleted`).
    pub test_lines: usize,
    /// Regular generated `dist/` and `asset_manifest.json` changed lines (`added + deleted`).
    pub generated_dist_lines: usize,
    /// `non_test_lines + test_lines` (excludes `generated_dist_lines` unless `orphan_dist_only`).
    pub total_lines: usize,
    /// `true` when non-empty and every changed file is a regular-mode, non-binary UI path.
    pub ui_only: bool,
    /// `true` when at least one regular generated frontend artifact changed with zero changed
    /// hand-authored non-test UI source lines.
    pub orphan_dist_only: bool,
}

/// Expanded JSON report combining [`DiffStatReport`] and [`DiffStatSummary`] (including
/// `generated_dist_lines` and `orphan_dist_only`) for CLI and `ui-fast` callers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStatOutput {
    pub change_id: String,
    pub snapshot_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vcs: Option<String>,
    pub files: Vec<DiffFileStat>,
    pub non_test_lines: usize,
    pub test_lines: usize,
    pub generated_dist_lines: usize,
    pub total_lines: usize,
    pub ui_only: bool,
    pub orphan_dist_only: bool,
}

impl DiffStatOutput {
    /// Combines a wire [`DiffStatReport`] and its [`DiffStatSummary`].
    pub fn from_parts(
        report: DiffStatReport,
        summary: DiffStatSummary,
        vcs: Option<&str>,
    ) -> Self {
        Self {
            change_id: report.change_id,
            snapshot_hash: report.snapshot_hash,
            vcs: vcs.map(str::to_string),
            files: report.files,
            non_test_lines: summary.non_test_lines,
            test_lines: summary.test_lines,
            generated_dist_lines: summary.generated_dist_lines,
            total_lines: summary.total_lines,
            ui_only: summary.ui_only,
            orphan_dist_only: summary.orphan_dist_only,
        }
    }
}

/// Detailed result of parsing a unified `--git` diff.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedGitDiff {
    pub files: Vec<DiffFileStat>,
    pub canonical_paths: BTreeSet<String>,
    pub changed_files: Vec<RepoChangedFile>,
    pub non_generated_bytes: usize,
}

/// Supported portable VCS backends for [`collect_vcs_diff_stat`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VcsKind {
    #[default]
    Auto,
    Jj,
    Git,
}

impl VcsKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Jj => "jj",
            Self::Git => "git",
        }
    }
}

/// Options controlling [`collect_vcs_diff_stat`].
#[derive(Debug, Clone)]
pub struct VcsDiffOptions {
    pub vcs: VcsKind,
    /// Optional revision/commit to inspect (`@` for `jj` or working tree vs `HEAD` for `git` when
    /// `None`).
    pub revision: Option<String>,
    /// Plugin root prefixes relative to `repo_root` (defaults to `["packages"]`).
    pub plugin_roots: Vec<String>,
    /// Per-command timeout.
    pub timeout: Duration,
    /// Optional explicit VCS executable path (primarily for hermetic testing).
    pub vcs_bin: Option<PathBuf>,
}

impl Default for VcsDiffOptions {
    fn default() -> Self {
        Self {
            vcs: VcsKind::Auto,
            revision: None,
            plugin_roots: DEFAULT_PLUGIN_ROOT_PREFIXES.iter().map(|s| (*s).to_string()).collect(),
            timeout: DEFAULT_DIFF_STAT_CMD_TIMEOUT,
            vcs_bin: None,
        }
    }
}

/// Complete outcome of [`collect_vcs_diff_stat`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedDiffStat {
    pub vcs: VcsKind,
    pub report: DiffStatReport,
    pub raw_files: Vec<DiffFileStat>,
    pub summary: DiffStatSummary,
    pub changed_files: Vec<RepoChangedFile>,
}

/// Bounded subprocess output captured via temporary files (avoiding pipe-buffer deadlocks).
pub(crate) struct BoundedOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub(crate) fn format_output_tail(stdout: &[u8], stderr: &[u8], max_bytes: usize) -> String {
    let pick = if !stderr.is_empty() { stderr } else { stdout };
    let slice = if pick.len() > max_bytes { &pick[pick.len() - max_bytes..] } else { pick };
    String::from_utf8_lossy(slice).trim().to_string()
}

pub(crate) fn run_bounded_output(
    mut cmd: Command,
    label: &str,
    timeout: Duration,
    max_stdout_bytes: usize,
) -> Result<BoundedOutput, String> {
    let mut out_file =
        tempfile::tempfile().map_err(|e| format!("{label}: create stdout tempfile: {e}"))?;
    let mut err_file =
        tempfile::tempfile().map_err(|e| format!("{label}: create stderr tempfile: {e}"))?;
    let out_fd =
        out_file.try_clone().map_err(|e| format!("{label}: clone stdout tempfile: {e}"))?;
    let err_fd =
        err_file.try_clone().map_err(|e| format!("{label}: clone stderr tempfile: {e}"))?;
    // Scrub inherited secrets and database env at the shared spawn boundary while preserving any
    // explicit `cmd.env(...)` overrides (and `env_remove`s) already attached by the caller.
    let explicit_envs: Vec<(std::ffi::OsString, std::ffi::OsString)> = cmd
        .get_envs()
        .filter_map(|(k, v)| v.map(|val| (k.to_os_string(), val.to_os_string())))
        .collect();
    crate::scrub_flywheel_child_env(&mut cmd);
    for (k, v) in explicit_envs {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::from(out_fd)).stderr(Stdio::from(err_fd));

    let mut group =
        ChildProcessGroup::spawn(cmd, true).map_err(|e| format!("failed spawning {label}: {e}"))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match group.try_wait() {
            Ok(Some(st)) => {
                if group.is_group_alive() {
                    group.kill_group();
                }
                group.disarm();
                break st;
            }
            Ok(None) => {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    group.signal_term();
                    std::thread::sleep(TERM_GRACE);
                    group.kill_group();
                    let _ = group.wait();
                    group.disarm();
                    let stderr = read_file_tail(&mut err_file, 4096);
                    let stdout = read_file_tail(&mut out_file, 4096);
                    let tail = format_output_tail(&stdout, &stderr, 2048);
                    return Err(if tail.is_empty() {
                        format!("{label} timed out after {}s", timeout.as_secs().max(1))
                    } else {
                        format!("{label} timed out after {}s: {tail}", timeout.as_secs().max(1))
                    });
                }
                std::thread::sleep(rem.min(POLL_INTERVAL));
            }
            Err(e) => {
                group.kill_group();
                let _ = group.wait();
                group.disarm();
                return Err(format!("failed waiting on {label}: {e}"));
            }
        }
    };

    out_file.seek(SeekFrom::Start(0)).map_err(|e| format!("{label}: seek stdout: {e}"))?;
    let mut stdout = Vec::new();
    let limit = (max_stdout_bytes as u64).saturating_add(1);
    (&mut out_file)
        .take(limit)
        .read_to_end(&mut stdout)
        .map_err(|e| format!("{label}: read stdout: {e}"))?;
    if stdout.len() > max_stdout_bytes {
        return Err(format!("{label} stdout exceeds max {max_stdout_bytes} bytes"));
    }
    let stderr = read_file_tail(&mut err_file, STDERR_CAP_BYTES);
    Ok(BoundedOutput { status, stdout, stderr })
}

fn read_file_tail(file: &mut fs::File, max_bytes: usize) -> Vec<u8> {
    let Ok(len) = file.seek(SeekFrom::End(0)) else {
        return Vec::new();
    };
    let start = len.saturating_sub(max_bytes as u64);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    let _ = file.read_to_end(&mut buf);
    buf
}

/// Validates a full lowercase-hex VCS commit ID (40..=128 hex characters).
pub fn is_valid_commit_id(raw: &str) -> bool {
    (40..=128).contains(&raw.len()) && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Parses a single `<commit_id>\t<empty>\t<conflict>` line emitted by
/// [`JJ_FULL_COMMIT_TEMPLATE`], failing closed on empty, ambiguous, or malformed output.
pub fn parse_jj_full_commit_line(stdout: &str, rev: &str) -> Result<(String, bool, bool), String> {
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = lines
        .next()
        .ok_or_else(|| format!("empty `jj log -r {rev}` output while inspecting commit_id"))?;
    if lines.next().is_some() {
        return Err(format!("ambiguous `{rev}`: `jj log` returned multiple revisions"));
    }
    let mut parts = line.split('\t');
    let (Some(commit_id), Some(empty_raw), Some(conflict_raw), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!("unexpected `jj log -r {rev}` output: {line}"));
    };
    let cid = commit_id.trim();
    if !is_valid_commit_id(cid) {
        return Err(format!("invalid full jj commit_id '{cid}' for `{rev}`"));
    }
    let empty = parse_strict_bool("empty", empty_raw.trim(), rev)?;
    let conflict = parse_strict_bool("conflict", conflict_raw.trim(), rev)?;
    Ok((cid.to_string(), empty, conflict))
}

fn parse_strict_bool(field: &str, raw: &str, rev: &str) -> Result<bool, String> {
    match raw {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("unexpected `{field}` flag '{raw}' in `jj log -r {rev}`")),
    }
}

/// Returns `true` when `rel` is a non-empty relative POSIX path with no `.`, `..`, empty, `\`, or
/// NUL segments.
pub fn has_clean_diff_segments(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.ends_with('/')
        && rel.split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && !seg.contains('\0')
                && !seg.contains('\\')
        })
}

/// Validates an unquoted, whitespace-free, control-char-free path from a `--git` diff header.
pub fn validate_unquoted_diff_path(raw: &str) -> Result<&str, String> {
    if raw.is_empty()
        || raw.starts_with('"')
        || raw.ends_with('"')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\\')
    {
        return Err(format!("unsupported or quoted path in git diff: '{raw}'"));
    }
    Ok(raw)
}

fn ui_root_tail_segments<'a>(rel_path: &'a str, plugin_roots: &[&str]) -> Option<Vec<&'a str>> {
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.contains('\0')
        || rel_path.contains('\\')
    {
        return None;
    }
    let segs: Vec<&str> = rel_path.split('/').collect();
    if segs.iter().any(|s| !is_safe_segment(s) || matches!(*s, "node_modules" | "target")) {
        return None;
    }
    if segs.len() >= 3
        && ((segs[0] == "clients" && segs[1] == "web")
            || (segs[0] == crate::ui_assets::AGENT_PLUGIN_DIR && segs[1] == "ui"))
    {
        return Some(segs[2..].to_vec());
    }
    for prefix in plugin_roots {
        if prefix.is_empty() || !prefix.split('/').all(is_safe_segment) {
            continue;
        }
        let Some(after) = rel_path.strip_prefix(prefix).and_then(|s| s.strip_prefix('/')) else {
            continue;
        };
        let (plugin, rest) = after.split_once('/')?;
        if !is_safe_plugin_name(plugin) {
            return None;
        }
        let ui_rest = rest.strip_prefix("ui/")?;
        let tail: Vec<&str> = ui_rest.split('/').collect();
        return (!tail.is_empty()).then_some(tail);
    }
    None
}

/// Returns `true` when `rel_path` (repository-relative) is a generated frontend build artifact
/// under `clients/web/` or `packages/<name>/ui/`: `dist/**/*.{js,css,map}`, `asset_manifest.json`, or any
/// exact [`ALLOWED_UI_DIST_FILES`] entry under `clients/web/dist/` (including `clients/web/dist/shell.html`,
/// `clients/web/dist/shell_boot.js`, `clients/web/dist/custom-elements.json`, and `clients/web/dist/llms.txt`), excluding
/// test/src/scripts/tools directories, nested `dist/dist/`, `clients/web/dist/embedded_assets.in`, and
/// hand-authored `.js` outside `dist/`.
pub fn is_generated_frontend_output(rel_path: &str) -> bool {
    is_generated_frontend_output_with_plugin_roots(rel_path, DEFAULT_PLUGIN_ROOT_PREFIXES)
}

/// Like [`is_generated_frontend_output`], parameterized over `plugin_roots`.
pub fn is_generated_frontend_output_with_plugin_roots(
    rel_path: &str,
    plugin_roots: &[&str],
) -> bool {
    let Some(after_ui) = ui_root_tail_segments(rel_path, plugin_roots) else {
        return false;
    };
    let Some((&file_name, dirs)) = after_ui.split_last() else {
        return false;
    };
    if dirs.iter().any(|d| matches!(*d, "tests" | "__tests__" | "src" | "scripts" | "tools")) {
        return false;
    }
    let dist_count = dirs.iter().filter(|d| **d == "dist").count();
    if dist_count > 1 {
        return false;
    }
    if file_name == "asset_manifest.json" {
        return true;
    }
    if rel_path
        .strip_prefix("clients/web/dist/")
        .is_some_and(|name| ALLOWED_UI_DIST_FILES.contains(&name))
    {
        return true;
    }
    if dist_count != 1 {
        return false;
    }
    let Some((stem, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() {
        return false;
    }
    matches!(ext.to_ascii_lowercase().as_str(), "js" | "css" | "map")
}

/// Returns `true` when `rel_path` is an allowlisted frontend source, test, or generated output
/// path under `clients/web/` or `plugin_roots`.
pub fn is_ui_only_diff_path_with_plugin_roots(rel_path: &str, plugin_roots: &[&str]) -> bool {
    if is_generated_frontend_output_with_plugin_roots(rel_path, plugin_roots) {
        return true;
    }
    let Some(after_ui) = ui_root_tail_segments(rel_path, plugin_roots) else {
        return false;
    };
    let Some((&file_name, dirs)) = after_ui.split_last() else {
        return false;
    };
    if dirs.iter().any(|d| matches!(*d, "dist" | "scripts" | "tools")) {
        return false;
    }
    if rel_path.starts_with("clients/web/src/") {
        return false;
    }
    let Some((stem, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() {
        return false;
    }
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "ts" | "tsx" | "mts" | "js" | "mjs" | "css" | "html" | "svg" | "webmanifest"
    )
}

/// Returns `true` when `file` is a regular-mode, non-binary, non-renamed generated frontend
/// artifact under `plugin_roots`.
pub fn is_regular_generated_file_stat(file: &DiffFileStat, plugin_roots: &[&str]) -> bool {
    !file.binary
        && !file.special_mode
        && file.old_path.is_none()
        && is_generated_frontend_output_with_plugin_roots(&file.path, plugin_roots)
}

/// Summarizes raw [`DiffFileStat`] entries using [`DEFAULT_PLUGIN_ROOT_PREFIXES`].
pub fn summarize_diff_stat(files: &[DiffFileStat]) -> DiffStatSummary {
    summarize_diff_stat_with_plugin_roots(files, DEFAULT_PLUGIN_ROOT_PREFIXES)
}

/// Summarizes raw [`DiffFileStat`] entries into `non_test_lines`, `test_lines`,
/// `generated_dist_lines`, `total_lines`, `ui_only`, and `orphan_dist_only`.
///
/// Generated `dist/` lines are excluded from `non_test_lines` and `total_lines` **only** when at
/// least one hand-authored non-test UI source file has changed lines (`added + deleted > 0`).
/// Otherwise `orphan_dist_only` is set to `true` and `generated_dist_lines` is added into
/// `non_test_lines` (and therefore `total_lines`).
pub fn summarize_diff_stat_with_plugin_roots(
    files: &[DiffFileStat],
    plugin_roots: &[&str],
) -> DiffStatSummary {
    let mut summary = DiffStatSummary { ui_only: !files.is_empty(), ..Default::default() };
    let mut has_generated = false;
    let mut has_hand_authored_ui_source = false;

    for file in files {
        let changed = file.added.saturating_add(file.deleted);
        let path_is_ui = is_ui_only_diff_path_with_plugin_roots(&file.path, plugin_roots);
        let old_is_ui = file
            .old_path
            .as_deref()
            .is_none_or(|old| is_ui_only_diff_path_with_plugin_roots(old, plugin_roots));
        if file.binary || file.special_mode || !path_is_ui || !old_is_ui {
            summary.ui_only = false;
        }
        if is_regular_generated_file_stat(file, plugin_roots) {
            has_generated = true;
            summary.generated_dist_lines = summary.generated_dist_lines.saturating_add(changed);
            continue;
        }
        let is_ui_test = ui_root_tail_segments(&file.path, plugin_roots)
            .is_some_and(|tail| is_frontend_test_path(&tail));
        if is_ui_test {
            summary.test_lines = summary.test_lines.saturating_add(changed);
        } else {
            summary.non_test_lines = summary.non_test_lines.saturating_add(changed);
            if path_is_ui
                && !file.binary
                && !file.special_mode
                && !is_generated_frontend_output_with_plugin_roots(&file.path, plugin_roots)
                && changed > 0
            {
                has_hand_authored_ui_source = true;
            }
        }
    }

    if has_generated && !has_hand_authored_ui_source {
        summary.orphan_dist_only = true;
        summary.non_test_lines =
            summary.non_test_lines.saturating_add(summary.generated_dist_lines);
    }
    summary.total_lines = summary.non_test_lines.saturating_add(summary.test_lines);
    summary
}

/// Builds a wire [`DiffStatReport`] and pre-zeroing [`DiffStatSummary`] from raw `files`.
///
/// Every file path is preserved in `report.files`. Regular generated frontend files are zeroed in
/// `report.files` only when `!summary.orphan_dist_only`.
pub fn build_diff_stat_report_with_plugin_roots(
    change_id: String,
    snapshot_hash: String,
    mut files: Vec<DiffFileStat>,
    plugin_roots: &[&str],
) -> (DiffStatReport, DiffStatSummary) {
    let summary = summarize_diff_stat_with_plugin_roots(&files, plugin_roots);
    if !summary.orphan_dist_only {
        for file in &mut files {
            if is_regular_generated_file_stat(file, plugin_roots) {
                file.added = 0;
                file.deleted = 0;
            }
        }
    }
    (DiffStatReport { change_id, snapshot_hash, files }, summary)
}

/// Computes the canonical `sha256:<64 lowercase hex>` fast-track snapshot digest over a change's
/// ID, commit ID, description, sorted canonical file set, and raw diff bytes.
pub fn compute_snapshot_hash(
    change_id: &str,
    commit_id: &str,
    description: &str,
    canonical_files: &BTreeSet<String>,
    raw_diff: &[u8],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"impromptu-fast-track-v1\0");
    hasher.update(change_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(commit_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(description.as_bytes());
    hasher.update(b"\0");
    for f in canonical_files {
        hasher.update(f.as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(b"\0");
    hasher.update(raw_diff);
    format!("sha256:{:x}", hasher.finalize())
}

fn parse_hunk_range_count(token: &str, prefix: char) -> Result<usize, String> {
    let rest = token
        .strip_prefix(prefix)
        .ok_or_else(|| format!("malformed hunk range '{token}': expected '{prefix}'"))?;
    match rest.split_once(',') {
        Some((start, count)) => {
            start.parse::<usize>().map_err(|_| format!("malformed hunk start in '{token}'"))?;
            count.parse::<usize>().map_err(|_| format!("malformed hunk count in '{token}'"))
        }
        None => {
            rest.parse::<usize>().map_err(|_| format!("malformed hunk line in '{token}'"))?;
            Ok(1)
        }
    }
}

fn parse_hunk_header(line: &str) -> Result<(usize, usize), String> {
    let rest =
        line.strip_prefix("@@ ").ok_or_else(|| format!("malformed hunk header: {line}"))?;
    let (ranges, _) = rest
        .split_once(" @@")
        .ok_or_else(|| format!("malformed hunk header (missing closing '@@'): {line}"))?;
    let mut parts = ranges.split_whitespace();
    let (Some(old_tok), Some(new_tok), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(format!("malformed hunk header ranges: {line}"));
    };
    Ok((parse_hunk_range_count(old_tok, '-')?, parse_hunk_range_count(new_tok, '+')?))
}

fn parse_diff_git_header(rest: &str) -> Result<(String, String), String> {
    if rest.contains('"') {
        return Err(format!("quoted path in `diff --git` header is not supported: {rest}"));
    }
    let Some((left, right)) = rest.split_once(" b/") else {
        return Err(format!("malformed `diff --git` header: {rest}"));
    };
    if right.contains(" b/") {
        return Err(format!("ambiguous `diff --git` header: {rest}"));
    }
    let a = left
        .strip_prefix("a/")
        .ok_or_else(|| format!("malformed `diff --git` left path: {rest}"))?;
    Ok((
        validate_unquoted_diff_path(a)?.to_string(),
        validate_unquoted_diff_path(right)?.to_string(),
    ))
}

fn map_repo_rel_with_prefix(raw: &str, tree_prefix: Option<&str>) -> Result<(String, String), String> {
    validate_unquoted_diff_path(raw)?;
    let canonical = raw.trim().trim_start_matches("./");
    if !has_clean_diff_segments(canonical) {
        return Err(format!("unsafe path in git diff: '{raw}'"));
    }
    let rel = match tree_prefix.filter(|p| !p.is_empty()) {
        Some(prefix) => canonical
            .strip_prefix(prefix)
            .and_then(|s| s.strip_prefix('/'))
            .ok_or_else(|| format!("changed file '{raw}' is outside {prefix}/"))?,
        None => canonical,
    };
    if !has_clean_diff_segments(rel) {
        return Err(format!("unsafe relative path in git diff: '{raw}'"));
    }
    Ok((canonical.to_string(), rel.to_string()))
}

struct PendingGitDiffFile {
    header_a: String,
    header_b: String,
    old_path: Option<String>,
    new_path: Option<String>,
    is_rename: bool,
    is_copy: bool,
    is_new_file: bool,
    is_deleted_file: bool,
    saw_existing_old: bool,
    is_generated_path: bool,
    added: usize,
    deleted: usize,
    binary: bool,
    special_mode: bool,
}

impl PendingGitDiffFile {
    fn new<F>(header_a: String, header_b: String, plugin_roots: &[&str], map_path: &F) -> Self
    where
        F: Fn(&str) -> Result<(String, String), String>,
    {
        let is_generated_path = header_a == header_b
            && map_path(&header_b)
                .is_ok_and(|(_, rel)| is_generated_frontend_output_with_plugin_roots(&rel, plugin_roots));
        Self {
            header_a,
            header_b,
            old_path: None,
            new_path: None,
            is_rename: false,
            is_copy: false,
            is_new_file: false,
            is_deleted_file: false,
            saw_existing_old: false,
            is_generated_path,
            added: 0,
            deleted: 0,
            binary: false,
            special_mode: false,
        }
    }

    fn is_regular_generated(&self) -> bool {
        self.is_generated_path
            && !self.binary
            && !self.special_mode
            && !self.is_rename
            && !self.is_copy
    }

    fn finish<F>(
        self,
        canonical_paths: &mut BTreeSet<String>,
        changed_files: &mut Vec<RepoChangedFile>,
        map_path: &F,
    ) -> Result<DiffFileStat, String>
    where
        F: Fn(&str) -> Result<(String, String), String>,
    {
        let raw_path = self.new_path.as_deref().unwrap_or(&self.header_b);
        let (canon_path, rel_path) = map_path(raw_path)?;
        canonical_paths.insert(canon_path);
        let has_old = self.is_rename || self.is_copy || self.header_a != self.header_b;
        let old_path = if has_old {
            let raw_old = self.old_path.as_deref().unwrap_or(&self.header_a);
            let (canon_old, rel_old) = map_path(raw_old)?;
            if !self.is_copy {
                canonical_paths.insert(canon_old);
                changed_files.push(RepoChangedFile::new(rel_old.clone(), true));
            }
            Some(rel_old)
        } else {
            None
        };
        let is_new = if self.is_new_file || self.is_copy {
            (!self.is_deleted_file).then_some(true)
        } else if self.is_deleted_file || self.is_rename || self.saw_existing_old {
            Some(false)
        } else {
            None
        };
        changed_files.push(RepoChangedFile::new(rel_path.clone(), self.is_deleted_file));
        Ok(DiffFileStat {
            path: rel_path,
            old_path,
            added: self.added,
            deleted: self.deleted,
            binary: self.binary,
            special_mode: self.special_mode,
            is_new,
        })
    }
}

/// Strictly parses unified `--git` diff output (from `git diff -U0` or `jj diff --git --context=0`)
/// by hunk line counts using repository-root-relative paths and [`DEFAULT_PLUGIN_ROOT_PREFIXES`].
pub fn parse_git_diff_stats(
    diff_bytes: &[u8],
) -> Result<(Vec<DiffFileStat>, BTreeSet<String>), String> {
    let parsed = parse_git_diff_detailed(diff_bytes, DEFAULT_PLUGIN_ROOT_PREFIXES, |raw| {
        map_repo_rel_with_prefix(raw, None)
    })?;
    Ok((parsed.files, parsed.canonical_paths))
}

/// Strictly parses unified `--git` diff output by hunk line counts (so payload lines starting with
/// `diff --git`, `+++`, or `---` are never misread as headers), mapping each raw header path via
/// `map_path` into `(canonical_vcs_path, repo_relative_path)`.
pub fn parse_git_diff_detailed<F>(
    diff_bytes: &[u8],
    plugin_roots: &[&str],
    map_path: F,
) -> Result<ParsedGitDiff, String>
where
    F: Fn(&str) -> Result<(String, String), String>,
{
    if diff_bytes.len() > MAX_FAST_TRACK_TOTAL_DIFF_BYTES {
        return Err(format!(
            "git diff size ({} bytes) exceeds max {MAX_FAST_TRACK_TOTAL_DIFF_BYTES} bytes",
            diff_bytes.len()
        ));
    }
    if diff_bytes.contains(&0) {
        return Err("git diff contains NUL bytes (binary content)".into());
    }
    let text =
        std::str::from_utf8(diff_bytes).map_err(|e| format!("git diff is not valid UTF-8: {e}"))?;
    let trimmed_trailing = text.strip_suffix('\n').unwrap_or(text);
    if trimmed_trailing.is_empty() {
        return Ok(ParsedGitDiff::default());
    }

    let mut out = ParsedGitDiff::default();
    let mut current: Option<PendingGitDiffFile> = None;
    let mut rem_old: usize = 0;
    let mut rem_new: usize = 0;
    let mut non_generated_bytes: usize = 0;

    for line in trimmed_trailing.split('\n') {
        if rem_old > 0 || rem_new > 0 {
            let cur = current
                .as_mut()
                .ok_or_else(|| "hunk body encountered without file header".to_string())?;
            let is_gen = cur.is_regular_generated();
            if !is_gen {
                non_generated_bytes = non_generated_bytes.saturating_add(line.len() + 1);
                if non_generated_bytes > MAX_FAST_TRACK_DIFF_BYTES {
                    return Err(format!(
                        "non-generated git diff size ({non_generated_bytes} bytes) exceeds max {MAX_FAST_TRACK_DIFF_BYTES} bytes"
                    ));
                }
            }
            let max_line = if is_gen {
                MAX_FAST_TRACK_GENERATED_LINE_BYTES
            } else {
                MAX_FAST_TRACK_DIFF_LINE_BYTES
            };
            if line.starts_with('\\') {
                continue;
            }
            if let Some(body) = line.strip_prefix('+') {
                if rem_new == 0 {
                    return Err("unexpected '+' line exceeding hunk new-line count".into());
                }
                if body.len() > max_line {
                    return Err(format!(
                        "added line in '{}' is {} bytes (exceeds max {max_line})",
                        cur.header_b,
                        body.len()
                    ));
                }
                rem_new -= 1;
                cur.added = cur.added.checked_add(1).ok_or("added line count overflow")?;
            } else if let Some(body) = line.strip_prefix('-') {
                if rem_old == 0 {
                    return Err("unexpected '-' line exceeding hunk old-line count".into());
                }
                if body.len() > max_line {
                    return Err(format!(
                        "deleted line in '{}' is {} bytes (exceeds max {max_line})",
                        cur.header_a,
                        body.len()
                    ));
                }
                rem_old -= 1;
                cur.deleted = cur.deleted.checked_add(1).ok_or("deleted line count overflow")?;
            } else if line.starts_with(' ') {
                if rem_old == 0 || rem_new == 0 {
                    return Err("unexpected context line exceeding hunk counts".into());
                }
                rem_old -= 1;
                rem_new -= 1;
            } else {
                return Err(format!("malformed hunk body line in git diff: {line}"));
            }
            continue;
        }

        non_generated_bytes = non_generated_bytes.saturating_add(line.len() + 1);
        if non_generated_bytes > MAX_FAST_TRACK_DIFF_BYTES {
            return Err(format!(
                "non-generated git diff size ({non_generated_bytes} bytes) exceeds max {MAX_FAST_TRACK_DIFF_BYTES} bytes"
            ));
        }
        if line.contains('\r') {
            return Err("unexpected CR in git diff header line".into());
        }
        if line == "\\ No newline at end of file" && current.is_some() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(prev) = current.take() {
                out.files.push(prev.finish(
                    &mut out.canonical_paths,
                    &mut out.changed_files,
                    &map_path,
                )?);
            }
            let (a, b) = parse_diff_git_header(rest)?;
            current = Some(PendingGitDiffFile::new(a, b, plugin_roots, &map_path));
            continue;
        }
        let cur = current
            .as_mut()
            .ok_or_else(|| format!("unexpected git diff line before `diff --git`: {line}"))?;
        if let Some(mode) = line.strip_prefix("deleted file mode ") {
            cur.is_deleted_file = true;
            if mode.trim() != "100644" {
                cur.special_mode = true;
            }
        } else if let Some(mode) = line.strip_prefix("new file mode ") {
            cur.is_new_file = true;
            if mode.trim() != "100644" {
                cur.special_mode = true;
            }
        } else if let Some(mode) = line.strip_prefix("old mode ") {
            cur.saw_existing_old = true;
            if mode.trim() != "100644" {
                cur.special_mode = true;
            }
        } else if let Some(mode) = line.strip_prefix("new mode ") {
            if mode.trim() != "100644" {
                cur.special_mode = true;
            }
        } else if let Some(p) = line.strip_prefix("rename from ") {
            cur.old_path = Some(validate_unquoted_diff_path(p)?.to_string());
            cur.is_rename = true;
        } else if let Some(p) = line.strip_prefix("rename to ") {
            cur.new_path = Some(validate_unquoted_diff_path(p)?.to_string());
            cur.is_rename = true;
        } else if let Some(p) = line.strip_prefix("copy from ") {
            cur.old_path = Some(validate_unquoted_diff_path(p)?.to_string());
            cur.is_copy = true;
        } else if let Some(p) = line.strip_prefix("copy to ") {
            cur.new_path = Some(validate_unquoted_diff_path(p)?.to_string());
            cur.is_copy = true;
        } else if line.starts_with("similarity index ") || line.starts_with("dissimilarity index ")
        {
            // Informational metadata; rename/copy paths are checked above.
        } else if let Some(rest) = line.strip_prefix("index ") {
            let mut parts = rest.split_whitespace();
            if let Some((old_oid, new_oid)) = parts.next().and_then(|r| r.split_once("..")) {
                let old_is_zero = !old_oid.is_empty() && old_oid.bytes().all(|b| b == b'0');
                let new_is_zero = !new_oid.is_empty() && new_oid.bytes().all(|b| b == b'0');
                if old_is_zero && !new_is_zero {
                    cur.is_new_file = true;
                } else if !old_is_zero
                    && !old_oid.is_empty()
                    && old_oid.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    cur.saw_existing_old = true;
                }
            }
            if let Some(mode) = parts.next() {
                if mode != "100644" {
                    cur.special_mode = true;
                }
            }
        } else if line.starts_with("Binary files ") {
            cur.binary = true;
        } else if line == "GIT binary patch" {
            return Err(format!("GIT binary patch on '{}' requires 1/1 review", cur.header_b));
        } else if let Some(p) = line.strip_prefix("--- ") {
            if p == "/dev/null" {
                cur.is_new_file = true;
            } else {
                let a = p
                    .strip_prefix("a/")
                    .ok_or_else(|| format!("malformed `---` path in git diff: {line}"))?;
                let a = validate_unquoted_diff_path(a)?;
                if a != cur.header_a {
                    return Err(format!(
                        "`---` path '{a}' does not match `diff --git` path '{}'",
                        cur.header_a
                    ));
                }
                cur.saw_existing_old = true;
            }
        } else if let Some(p) = line.strip_prefix("+++ ") {
            if p == "/dev/null" {
                cur.is_deleted_file = true;
            } else {
                let b = p
                    .strip_prefix("b/")
                    .ok_or_else(|| format!("malformed `+++` path in git diff: {line}"))?;
                let b = validate_unquoted_diff_path(b)?;
                if b != cur.header_b {
                    return Err(format!(
                        "`+++` path '{b}' does not match `diff --git` path '{}'",
                        cur.header_b
                    ));
                }
            }
        } else if line.starts_with("@@ ") {
            let (old_cnt, new_cnt) = parse_hunk_header(line)?;
            rem_old = old_cnt;
            rem_new = new_cnt;
        } else {
            return Err(format!("unrecognized line in git diff header: {line}"));
        }
    }

    if rem_old > 0 || rem_new > 0 {
        return Err(format!(
            "truncated hunk in git diff (remaining old={rem_old}, new={rem_new})"
        ));
    }
    if let Some(prev) = current.take() {
        out.files.push(prev.finish(&mut out.canonical_paths, &mut out.changed_files, &map_path)?);
    }
    out.non_generated_bytes = non_generated_bytes;
    Ok(out)
}

/// Detects the nearest enclosing VCS (`jj` preferred over `git` in colocated workspaces).
pub fn detect_vcs(repo_root: &Path) -> Result<(VcsKind, PathBuf), String> {
    let canon = fs::canonicalize(repo_root)
        .map_err(|e| format!("failed canonicalizing {}: {e}", repo_root.display()))?;
    for anc in canon.ancestors() {
        if anc.join(".jj").is_dir() {
            return Ok((VcsKind::Jj, anc.to_path_buf()));
        }
        if anc.join(".git").exists() {
            return Ok((VcsKind::Git, anc.to_path_buf()));
        }
    }
    Err(format!("no .jj or .git repository found at or above {}", repo_root.display()))
}

fn compute_tree_prefix(vcs_root: &Path, canon_repo: &Path) -> Result<Option<String>, String> {
    let canon_vcs = fs::canonicalize(vcs_root)
        .map_err(|e| format!("failed canonicalizing VCS root {}: {e}", vcs_root.display()))?;
    let rel = canon_repo.strip_prefix(&canon_vcs).map_err(|_| {
        format!("repo root {} is outside VCS root {}", canon_repo.display(), canon_vcs.display())
    })?;
    if rel.as_os_str().is_empty() {
        return Ok(None);
    }
    let mut parts = Vec::new();
    for comp in rel.components() {
        let s = comp
            .as_os_str()
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 path component in {}", rel.display()))?;
        parts.push(s);
    }
    Ok(Some(parts.join("/")))
}

fn validate_revision_arg(rev: &str) -> Result<&str, String> {
    let trimmed = rev.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.contains('\0') {
        return Err(format!("invalid VCS revision '{rev}'"));
    }
    Ok(trimmed)
}

fn run_vcs_ok(
    cmd: Command,
    label: &str,
    timeout: Duration,
    max_stdout: usize,
) -> Result<Vec<u8>, String> {
    let out = run_bounded_output(cmd, label, timeout, max_stdout)?;
    if !out.status.success() {
        let tail = format_output_tail(&out.stdout, &out.stderr, 2048);
        return Err(if tail.is_empty() {
            format!("{label} failed with {}", out.status)
        } else {
            format!("{label} failed ({}): {tail}", out.status)
        });
    }
    Ok(out.stdout)
}

fn collect_jj_diff_stat(
    canon_repo: &Path,
    opts: &VcsDiffOptions,
    plugin_roots: &[&str],
) -> Result<CollectedDiffStat, String> {
    let bin = opts.vcs_bin.as_deref().unwrap_or_else(|| Path::new("jj"));
    let rev = match opts.revision.as_deref() {
        Some(r) => validate_revision_arg(r)?,
        None => "@",
    };

    let mut root_cmd = Command::new(bin);
    root_cmd.args(["--no-pager", "--color=never", "root"]).current_dir(canon_repo);
    let root_out = run_vcs_ok(root_cmd, "jj root", opts.timeout, 16 * 1024)?;
    let vcs_root_str = std::str::from_utf8(&root_out)
        .map_err(|e| format!("jj root output is not UTF-8: {e}"))?
        .trim();
    if vcs_root_str.is_empty() {
        return Err("`jj root` returned empty path".into());
    }
    let tree_prefix = compute_tree_prefix(Path::new(vcs_root_str), canon_repo)?;

    let mut log_cmd = Command::new(bin);
    log_cmd
        .args(["--no-pager", "--color=never", "log", "--no-graph", "-r", rev, "-T", JJ_FULL_COMMIT_TEMPLATE])
        .current_dir(canon_repo);
    let log_out = run_vcs_ok(log_cmd, "jj log", opts.timeout, 16 * 1024)?;
    let log_str =
        std::str::from_utf8(&log_out).map_err(|e| format!("jj log output is not UTF-8: {e}"))?;
    let (commit_id, empty, conflict) = parse_jj_full_commit_line(log_str, rev)?;
    if conflict {
        return Err(format!("merge conflict in jj revision `{rev}` ({commit_id})"));
    }

    let raw_diff = if empty {
        Vec::new()
    } else {
        let mut diff_cmd = Command::new(bin);
        diff_cmd
            .args(["--no-pager", "--color=never", "diff", "--git", "--context=0", "-r", &commit_id])
            .current_dir(canon_repo);
        run_vcs_ok(diff_cmd, "jj diff --git", opts.timeout, MAX_FAST_TRACK_TOTAL_DIFF_BYTES)?
    };

    let parsed = parse_git_diff_detailed(&raw_diff, plugin_roots, |raw| {
        map_repo_rel_with_prefix(raw, tree_prefix.as_deref())
    })?;
    let snapshot_hash =
        compute_snapshot_hash(&commit_id, &commit_id, "", &parsed.canonical_paths, &raw_diff);
    let raw_files = parsed.files.clone();
    let (report, summary) = build_diff_stat_report_with_plugin_roots(
        commit_id,
        snapshot_hash,
        parsed.files,
        plugin_roots,
    );
    Ok(CollectedDiffStat {
        vcs: VcsKind::Jj,
        report,
        raw_files,
        summary,
        changed_files: parsed.changed_files,
    })
}

fn inspect_untracked_file(
    vcs_root: &Path,
    raw_rel: &str,
    tree_prefix: Option<&str>,
    plugin_roots: &[&str],
    total_budget: &mut usize,
    non_generated_budget: &mut usize,
) -> Result<(String, DiffFileStat, Vec<u8>), String> {
    let (canon_path, rel_path) = map_repo_rel_with_prefix(raw_rel, tree_prefix)?;
    let full_path = vcs_root.join(raw_rel);
    let meta = fs::symlink_metadata(&full_path)
        .map_err(|e| format!("failed statting untracked file '{raw_rel}': {e}"))?;
    let mut special_mode = !meta.file_type().is_file();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.file_type().is_file() && (meta.permissions().mode() & 0o111) != 0 {
            special_mode = true;
        }
    }
    let mut digest_record = Vec::new();
    digest_record.extend_from_slice(b"\0untracked\0");
    digest_record.extend_from_slice(canon_path.as_bytes());
    digest_record.extend_from_slice(if special_mode { b"\0special\0" } else { b"\x00100644\0" });

    if !meta.file_type().is_file() {
        if meta.file_type().is_symlink() {
            if let Ok(target) = fs::read_link(&full_path) {
                digest_record.extend_from_slice(target.to_string_lossy().as_bytes());
            }
        }
        return Ok((
            canon_path,
            DiffFileStat {
                path: rel_path,
                old_path: None,
                added: 0,
                deleted: 0,
                binary: false,
                special_mode: true,
                is_new: Some(true),
            },
            digest_record,
        ));
    }

    let is_gen = !special_mode
        && is_generated_frontend_output_with_plugin_roots(&rel_path, plugin_roots);
    let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    let next_total = total_budget.saturating_add(len);
    if next_total > MAX_FAST_TRACK_TOTAL_DIFF_BYTES {
        return Err(format!(
            "git diff + untracked size ({next_total} bytes) exceeds max {MAX_FAST_TRACK_TOTAL_DIFF_BYTES} bytes"
        ));
    }
    if !is_gen {
        let next_non_gen = non_generated_budget.saturating_add(len);
        if next_non_gen > MAX_FAST_TRACK_DIFF_BYTES {
            return Err(format!(
                "non-generated git diff + untracked size ({next_non_gen} bytes) exceeds max {MAX_FAST_TRACK_DIFF_BYTES} bytes"
            ));
        }
    }
    let remaining_cap = if is_gen {
        MAX_FAST_TRACK_TOTAL_DIFF_BYTES.saturating_sub(*total_budget)
    } else {
        MAX_FAST_TRACK_TOTAL_DIFF_BYTES
            .saturating_sub(*total_budget)
            .min(MAX_FAST_TRACK_DIFF_BYTES.saturating_sub(*non_generated_budget))
    };
    let file = fs::File::open(&full_path)
        .map_err(|e| format!("failed opening untracked file '{raw_rel}': {e}"))?;
    let mut bytes = Vec::with_capacity(len.min(remaining_cap));
    std::io::Read::take(file, (remaining_cap as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed reading untracked file '{raw_rel}': {e}"))?;
    *total_budget = total_budget.saturating_add(bytes.len());
    if *total_budget > MAX_FAST_TRACK_TOTAL_DIFF_BYTES {
        return Err(format!(
            "git diff + untracked size ({} bytes) exceeds max {MAX_FAST_TRACK_TOTAL_DIFF_BYTES} bytes",
            *total_budget
        ));
    }
    if !is_gen {
        *non_generated_budget = non_generated_budget.saturating_add(bytes.len());
        if *non_generated_budget > MAX_FAST_TRACK_DIFF_BYTES {
            return Err(format!(
                "non-generated git diff + untracked size ({} bytes) exceeds max {MAX_FAST_TRACK_DIFF_BYTES} bytes",
                *non_generated_budget
            ));
        }
    }
    let file_sha = format!("{:x}", Sha256::digest(&bytes));
    digest_record.extend_from_slice(file_sha.as_bytes());

    let (binary, added) = match std::str::from_utf8(&bytes) {
        Ok(text) if !bytes.contains(&0) => {
            let max_line = if is_gen {
                MAX_FAST_TRACK_GENERATED_LINE_BYTES
            } else {
                MAX_FAST_TRACK_DIFF_LINE_BYTES
            };
            let trimmed = text.strip_suffix('\n').unwrap_or(text);
            let mut count = 0usize;
            if !trimmed.is_empty() {
                for line in trimmed.split('\n') {
                    if line.len() > max_line {
                        return Err(format!(
                            "added line in untracked '{rel_path}' is {} bytes (exceeds max {max_line})",
                            line.len()
                        ));
                    }
                    count = count.saturating_add(1);
                }
            }
            (false, count)
        }
        _ => (true, 0),
    };

    Ok((
        canon_path,
        DiffFileStat {
            path: rel_path,
            old_path: None,
            added,
            deleted: 0,
            binary,
            special_mode,
            is_new: Some(true),
        },
        digest_record,
    ))
}

fn collect_git_diff_stat(
    canon_repo: &Path,
    opts: &VcsDiffOptions,
    plugin_roots: &[&str],
) -> Result<CollectedDiffStat, String> {
    let bin = opts.vcs_bin.as_deref().unwrap_or_else(|| Path::new("git"));
    let mut top_cmd = Command::new(bin);
    top_cmd.arg("-C").arg(canon_repo).args(["rev-parse", "--show-toplevel"]);
    let top_out = run_vcs_ok(top_cmd, "git rev-parse --show-toplevel", opts.timeout, 16 * 1024)?;
    let vcs_root = PathBuf::from(
        std::str::from_utf8(&top_out)
            .map_err(|e| format!("git --show-toplevel is not UTF-8: {e}"))?
            .trim(),
    );
    let tree_prefix = compute_tree_prefix(&vcs_root, canon_repo)?;

    if let Some(raw_rev) = opts.revision.as_deref() {
        let rev = validate_revision_arg(raw_rev)?;
        let mut verify_cmd = Command::new(bin);
        verify_cmd
            .arg("-C")
            .arg(&vcs_root)
            .args(["rev-parse", "--verify", &format!("{rev}^{{commit}}")]);
        let cid_out = run_vcs_ok(verify_cmd, "git rev-parse --verify", opts.timeout, 4096)?;
        let commit_id = String::from_utf8_lossy(&cid_out).trim().to_string();
        if !is_valid_commit_id(&commit_id) {
            return Err(format!("invalid git commit id '{commit_id}' for '{rev}'"));
        }
        let mut parents_cmd = Command::new(bin);
        parents_cmd.arg("-C").arg(&vcs_root).args(["rev-list", "--parents", "-n", "1", &commit_id]);
        let parents_out = run_vcs_ok(parents_cmd, "git rev-list --parents", opts.timeout, 8192)?;
        if String::from_utf8_lossy(&parents_out).split_whitespace().count() > 2 {
            return Err(format!("merge commit '{commit_id}' is not supported by diff-stat"));
        }
        let mut diff_cmd = Command::new(bin);
        diff_cmd.arg("-C").arg(&vcs_root).args([
            "diff-tree",
            "--root",
            "-r",
            "-p",
            "-U0",
            "-M",
            "--no-commit-id",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            &commit_id,
        ]);
        let raw_diff =
            run_vcs_ok(diff_cmd, "git diff-tree", opts.timeout, MAX_FAST_TRACK_TOTAL_DIFF_BYTES)?;
        let parsed = parse_git_diff_detailed(&raw_diff, plugin_roots, |raw| {
            map_repo_rel_with_prefix(raw, tree_prefix.as_deref())
        })?;
        let snapshot_hash =
            compute_snapshot_hash(&commit_id, &commit_id, "", &parsed.canonical_paths, &raw_diff);
        let raw_files = parsed.files.clone();
        let (report, summary) = build_diff_stat_report_with_plugin_roots(
            commit_id,
            snapshot_hash,
            parsed.files,
            plugin_roots,
        );
        return Ok(CollectedDiffStat {
            vcs: VcsKind::Git,
            report,
            raw_files,
            summary,
            changed_files: parsed.changed_files,
        });
    }

    let mut unmerged_cmd = Command::new(bin);
    unmerged_cmd.arg("-C").arg(&vcs_root).args(["ls-files", "-u"]);
    let unmerged = run_vcs_ok(unmerged_cmd, "git ls-files -u", opts.timeout, 64 * 1024)?;
    if !unmerged.is_empty() {
        return Err("merge conflict in git working tree (unmerged index entries)".into());
    }

    let mut head_cmd = Command::new(bin);
    head_cmd.arg("-C").arg(&vcs_root).args(["rev-parse", "--verify", "HEAD"]);
    let head_res = run_bounded_output(head_cmd, "git rev-parse HEAD", opts.timeout, 4096)?;
    let (base_ref, commit_id) = if head_res.status.success() {
        let cid = String::from_utf8_lossy(&head_res.stdout).trim().to_string();
        if !is_valid_commit_id(&cid) {
            return Err(format!("invalid git HEAD commit id '{cid}'"));
        }
        (cid.clone(), cid)
    } else {
        (GIT_EMPTY_TREE_SHA1.to_string(), GIT_EMPTY_TREE_SHA1.to_string())
    };

    let mut diff_cmd = Command::new(bin);
    diff_cmd.arg("-C").arg(&vcs_root).args([
        "diff",
        "-U0",
        "-M",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        &base_ref,
    ]);
    let mut raw_diff =
        run_vcs_ok(diff_cmd, "git diff", opts.timeout, MAX_FAST_TRACK_TOTAL_DIFF_BYTES)?;
    let mut parsed = parse_git_diff_detailed(&raw_diff, plugin_roots, |raw| {
        map_repo_rel_with_prefix(raw, tree_prefix.as_deref())
    })?;

    let mut untracked_cmd = Command::new(bin);
    untracked_cmd
        .arg("-C")
        .arg(&vcs_root)
        .args(["ls-files", "-z", "--others", "--exclude-standard"]);
    let untracked_out =
        run_vcs_ok(untracked_cmd, "git ls-files --others", opts.timeout, 256 * 1024)?;
    let mut untracked_paths: Vec<&str> = Vec::new();
    for entry in untracked_out.split(|b| *b == 0) {
        if entry.is_empty() {
            continue;
        }
        let s = std::str::from_utf8(entry)
            .map_err(|e| format!("non-UTF-8 untracked git path: {e}"))?;
        untracked_paths.push(s);
    }
    untracked_paths.sort_unstable();

    let mut total_budget = raw_diff.len();
    let mut non_generated_budget = parsed.non_generated_bytes;
    for raw_rel in untracked_paths {
        let (canon_path, stat, digest_rec) = inspect_untracked_file(
            &vcs_root,
            raw_rel,
            tree_prefix.as_deref(),
            plugin_roots,
            &mut total_budget,
            &mut non_generated_budget,
        )?;
        parsed.canonical_paths.insert(canon_path);
        parsed.changed_files.push(RepoChangedFile::new(stat.path.clone(), false));
        parsed.files.push(stat);
        raw_diff.extend_from_slice(&digest_rec);
    }

    let change_id =
        if parsed.files.is_empty() { commit_id.clone() } else { format!("{commit_id}+worktree") };
    let snapshot_hash =
        compute_snapshot_hash(&change_id, &commit_id, "", &parsed.canonical_paths, &raw_diff);
    let raw_files = parsed.files.clone();
    let (report, summary) = build_diff_stat_report_with_plugin_roots(
        change_id,
        snapshot_hash,
        parsed.files,
        plugin_roots,
    );
    Ok(CollectedDiffStat {
        vcs: VcsKind::Git,
        report,
        raw_files,
        summary,
        changed_files: parsed.changed_files,
    })
}

/// Collects and classifies a working-tree or revision diff from `git` or `jj` at `repo_root`.
pub fn collect_vcs_diff_stat(
    repo_root: &Path,
    opts: &VcsDiffOptions,
) -> Result<CollectedDiffStat, String> {
    let canon_repo = fs::canonicalize(repo_root)
        .map_err(|e| format!("failed canonicalizing {}: {e}", repo_root.display()))?;
    let plugin_roots: Vec<&str> = if opts.plugin_roots.is_empty() {
        DEFAULT_PLUGIN_ROOT_PREFIXES.to_vec()
    } else {
        opts.plugin_roots.iter().map(String::as_str).collect()
    };
    let kind = match opts.vcs {
        VcsKind::Auto => detect_vcs(&canon_repo)?.0,
        other => other,
    };
    match kind {
        VcsKind::Jj => collect_jj_diff_stat(&canon_repo, opts, &plugin_roots),
        VcsKind::Git => collect_git_diff_stat(&canon_repo, opts, &plugin_roots),
        VcsKind::Auto => unreachable!(),
    }
}

/// Formats a compact single-line text summary for CLI output.
pub fn format_diff_stat_text(report: &DiffStatReport, summary: &DiffStatSummary) -> String {
    format!(
        "change={} snapshot={} files={} non_test_lines={} test_lines={} generated_dist_lines={} total_lines={} ui_only={} orphan_dist_only={}",
        report.change_id,
        report.snapshot_hash,
        report.files.len(),
        summary.non_test_lines,
        summary.test_lines,
        summary.generated_dist_lines,
        summary.total_lines,
        summary.ui_only,
        summary.orphan_dist_only,
    )
}
