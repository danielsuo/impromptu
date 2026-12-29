//! Typed blocker classification and concise single-line reason summarization for tasks.
//!
//! Keeps `packages/tasks` decoupled from `packages/swarm` and `packages/flywheel`: callers
//! pass already-projected wait targets and unresolved prerequisite titles (zero raw
//! wait-tag parsing here).

use crate::types::{
    blocked_kind_of, has_tag, status_of_node, BlockedKind, TaskStatus, TaskView, TAG_CANCELLED,
    TAG_CIRCUIT_OPEN, TAG_PARKED, TAG_TASK,
};
use impromptu_core::state::Node;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum character length of a summarized single-line blocker explanation.
pub const MAX_BLOCKER_SUMMARY_CHARS: usize = 160;
/// Maximum character length of a single prerequisite title embedded in a summary.
const MAX_DEP_TITLE_CHARS: usize = 56;
/// Maximum character length of an expanded blocker detail payload.
pub const MAX_BLOCKER_DETAIL_CHARS: usize = 16_384;

/// High-level reason category explaining why a task cannot currently proceed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlockerCategory {
    /// Waiting on a human, external dependency, role, or (fallback) agent.
    Waiting,
    /// Gated by one or more unresolved prerequisite tasks (or blocked subtasks).
    Dependency,
    /// Intentionally parked, sequenced, stopped, or cancelled.
    Parked,
    /// Halted by a dispatch, submit, canary, or promote failure / open circuit breaker.
    Failure,
    /// Blocked with an explicit uncategorized reason or no recorded reason.
    Other,
}

impl BlockerCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Dependency => "dependency",
            Self::Parked => "parked",
            Self::Failure => "failure",
            Self::Other => "other",
        }
    }
}

/// Already-projected wait target supplied by the host (e.g. from `WaitTargetView`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockerWaitRef<'a> {
    pub kind: &'a str,
    pub id: &'a str,
}

/// Unresolved prerequisite task supplied when resolving a task's blocker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockerDepRef<'a> {
    pub id: &'a str,
    pub title: Option<&'a str>,
}

/// Raw blocker signals collected from a task node or [`TaskView`].
#[derive(Debug, Clone, Default)]
pub struct BlockerInput<'a> {
    pub status: TaskStatus,
    pub awaiting_trust: bool,
    pub is_container: bool,
    pub blocked_subtask_count: usize,
    pub blocked_kind: Option<BlockedKind>,
    pub blocked_reason: Option<&'a str>,
    pub decision_question: Option<&'a str>,
    pub parked_reason: Option<&'a str>,
    pub parked_stage: Option<&'a str>,
    pub circuit_open: bool,
    pub has_parked_tag: bool,
    pub has_cancelled_tag: bool,
    pub last_promote_error: Option<&'a str>,
    pub last_canary_error: Option<&'a str>,
    pub last_submit_error: Option<&'a str>,
    pub last_dispatch_error: Option<&'a str>,
    pub waiting_on: &'a [BlockerWaitRef<'a>],
    pub unresolved_deps: &'a [BlockerDepRef<'a>],
    pub include_detail: bool,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Resolved, UI-ready blocker explanation for a blocked or prerequisite-gated task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskBlocker {
    pub category: BlockerCategory,
    /// Short category chip label (e.g. `Waiting`, `Dependency`, `Parked`, `Promote failed`).
    pub label: String,
    /// Concise single-line human-readable explanation (never a stale `active_form`).
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dependency_count: usize,
    #[serde(default, skip_serializing_if = "is_false")]
    pub circuit_open: bool,
    /// Full error/context text for detail views (omitted on compact list projections).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Formats an aggregate count of blocked tasks with an explicit noun (`1 task blocked`, `3 tasks blocked`).
pub fn format_tasks_blocked(count: usize) -> String {
    if count == 1 {
        "1 task blocked".to_string()
    } else {
        format!("{count} tasks blocked")
    }
}

/// Formats a per-task prerequisite count with an explicit noun (`Blocked by 1 task`, `Blocked by 3 tasks`).
pub fn format_blocked_by_tasks(count: usize) -> String {
    if count == 1 {
        "Blocked by 1 task".to_string()
    } else {
        format!("Blocked by {count} tasks")
    }
}

fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn body_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    non_empty(body.get(key).and_then(Value::as_str))
}

fn collapse_ws(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(512));
    for part in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if max_chars == 0 {
        return String::new();
    }
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    while out.ends_with(char::is_whitespace) {
        out.pop();
    }
    out.push('…');
    out
}

fn one_line(raw: &str, max_chars: usize) -> String {
    truncate_chars(&collapse_ws(raw), max_chars)
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if starts_with_ci(s, prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let n = needle.as_bytes();
    haystack
        .as_bytes()
        .windows(n.len())
        .position(|w| w.eq_ignore_ascii_case(n))
}

fn strip_outer_quotes(s: &str) -> &str {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        &t[1..t.len() - 1]
    } else {
        t.strip_prefix('"').unwrap_or(t)
    }
}

fn short_target_name(tok: &str) -> &str {
    let t = tok.trim().trim_matches(|c| matches!(c, '`' | '"' | '\'' | ',' | ';'));
    if let Some((_, after_colon)) = t.rsplit_once(':') {
        if !after_colon.is_empty() {
            return after_colon;
        }
    }
    if let Some((_, after_slash)) = t.rsplit_once('/') {
        if !after_slash.is_empty() {
            return after_slash;
        }
    }
    t
}

fn strip_stage_prefix(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        let mut next = None;
        for p in [
            "promote failed:",
            "canary failed:",
            "submit failed:",
            "dispatch failed:",
            "error:",
            "caused by:",
        ] {
            if let Some(rest) = strip_prefix_ci(trimmed, p) {
                next = Some(rest);
                break;
            }
        }
        match next {
            Some(rest) => s = strip_outer_quotes(rest),
            None => return trimmed,
        }
    }
}

fn extract_failed_targets(lines: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for &line in lines {
        let t = line.trim();
        let mut parts = t.split_whitespace();
        let Some(first) = parts.next() else { continue };
        let Some(second) = parts.next() else { continue };
        if (second == "FAILED" || second == "TIMEOUT")
            && (first.contains(':') || first.contains('/'))
        {
            let name = short_target_name(first);
            if !name.is_empty() && !out.iter().any(|x| x == name) {
                out.push(name.to_string());
            }
        } else if first == "test" && t.ends_with("... FAILED") {
            let name = short_target_name(second);
            if !name.is_empty() && !out.iter().any(|x| x == name) {
                out.push(name.to_string());
            }
        }
        if out.len() >= 4 {
            break;
        }
    }
    out
}

fn extract_test_summary(lines: &[&str]) -> Option<String> {
    let targets = extract_failed_targets(lines);
    let count_line = lines.iter().rev().find_map(|&line| {
        let t = line.trim().trim_end_matches('"');
        if starts_with_ci(t, "executed ") && find_ci(t, "tests:").is_some() {
            let (_, after) = t.split_once(':')?;
            let clean = after.trim().trim_end_matches('.');
            (!clean.is_empty()).then(|| clean.to_string())
        } else if let Some(rest) = strip_prefix_ci(t, "test result: failed.") {
            let parts: Vec<&str> = rest
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(2)
                .collect();
            (!parts.is_empty()).then(|| parts.join(", "))
        } else {
            None
        }
    });
    if !targets.is_empty() {
        let shown = if targets.len() == 1 {
            format!("{} failed", targets[0])
        } else if targets.len() == 2 {
            format!("{}, {} failed", targets[0], targets[1])
        } else {
            format!("{} (+{} more) failed", targets[0], targets.len() - 1)
        };
        return Some(match count_line {
            Some(c) => format!("{shown} ({c})"),
            None => shown,
        });
    }
    count_line
}

fn extract_merge_conflict(line: &str) -> Option<String> {
    let idx = find_ci(line, "merge conflict")?;
    let tail = &line[idx..];
    let clause = tail.split(';').next().unwrap_or(tail).trim();
    if let Some((_, files_raw)) = clause.split_once(':') {
        let files: Vec<&str> = files_raw
            .split(',')
            .map(short_target_name)
            .filter(|s| !s.is_empty())
            .collect();
        if !files.is_empty() {
            let shown = match files.len() {
                1 => files[0].to_string(),
                2 => format!("{}, {}", files[0], files[1]),
                n => format!("{}, {} (+{} more)", files[0], files[1], n - 2),
            };
            return Some(format!("merge conflict in {shown}"));
        }
    }
    Some(clause.to_string())
}

fn extract_health_probe_cause(line: &str) -> Option<String> {
    let idx = find_ci(line, "failed health probe")?;
    let tail = &line[idx..];
    let clause = tail.split(';').next().unwrap_or(tail);
    let (_, after_colon) = clause.split_once(':')?;
    let cause = after_colon.trim().trim_end_matches([')', '"']);
    if cause.is_empty() {
        None
    } else {
        Some(cause.to_string())
    }
}

fn extract_step_cap(line: &str) -> Option<String> {
    let idx = find_ci(line, "turn step cap reached")?;
    let tail = &line[idx..];
    let end = tail.find(']').unwrap_or(tail.len());
    let clean = tail[..end].trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

fn extract_handoff_exit_cause(line: &str) -> Option<String> {
    const MARKER: &str = "exited without completing review handoff:";
    let idx = find_ci(line, MARKER)?;
    let rest = line[idx + MARKER.len()..].trim();
    let unwrapped = match rest.strip_prefix('[') {
        Some(inner) => inner.rsplit_once(']').map_or(inner, |(head, _)| head),
        None => rest,
    };
    let clean = trim_trailing_log_noise(unwrapped);
    (!clean.is_empty()).then(|| clean.to_string())
}

fn trim_trailing_log_noise(s: &str) -> &str {
    let mut out = s.trim();
    for marker in ["; server log tail:", "; run `", "; dev LKG rollback:", " (initial submit error:"] {
        if let Some(idx) = find_ci(out, marker) {
            if idx > 0 {
                out = out[..idx].trim();
            }
        }
    }
    out.trim_end_matches('"').trim()
}

/// Condenses a potentially multi-line, escaped execution/submit/promote error log into
/// a plain, human-readable single-line cause (without a leading stage label).
pub fn summarize_error_line(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Prefer the first explicit `Error:` line in multi-line logs so build/sync preamble
    // does not crowd out the actual failure reason.
    let raw_lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let focus_raw = raw_lines
        .iter()
        .copied()
        .find(|l| starts_with_ci(l, "error:"))
        .or_else(|| {
            raw_lines
                .iter()
                .copied()
                .find(|l| find_ci(l, ": error:").is_some())
        })
        .unwrap_or_else(|| raw_lines.first().copied().unwrap_or(trimmed));

    let unescaped = if focus_raw.contains("\\n") || focus_raw.contains("\\\"") {
        focus_raw.replace("\\n", "\n").replace("\\\"", "\"")
    } else {
        focus_raw.to_string()
    };
    let mut lines: Vec<&str> = unescaped
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() <= 1 && raw_lines.len() > 1 {
        // Also scan remaining raw lines for test-failure summaries when not escaped on one line.
        lines = raw_lines.clone();
    }

    let first_focus = unescaped
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(focus_raw);
    let after_err = if let Some(idx) = find_ci(first_focus, ": error:") {
        strip_stage_prefix(&first_focus[idx + 2..])
    } else {
        strip_stage_prefix(first_focus)
    };

    if let Some(conflict) = extract_merge_conflict(after_err) {
        return one_line(&conflict, max_chars);
    }
    if let Some(probe) = extract_health_probe_cause(after_err) {
        return one_line(&probe, max_chars);
    }
    if let Some(cap) = extract_step_cap(after_err) {
        return one_line(&cap, max_chars);
    }
    if let Some(handoff) = extract_handoff_exit_cause(after_err) {
        return one_line(&handoff, max_chars);
    }
    if let Some(tests) = extract_test_summary(&lines) {
        return one_line(&tests, max_chars);
    }
    if let Some(inv) = lines.iter().rev().find_map(|&l| {
        let rest = strip_prefix_ci(l, "invocation failed with message:")?;
        let clean = trim_trailing_log_noise(rest);
        (!clean.is_empty()).then_some(clean)
    }) {
        return one_line(inv, max_chars);
    }

    // If a long command invocation precedes `failed (exit ...): <msg>`, keep the exit cause.
    let candidate = if let Some(idx) = find_ci(after_err, "failed (exit") {
        let tail = &after_err[idx..];
        let cmd_head = after_err[..idx].split_whitespace().next().unwrap_or("");
        if let Some((exit_part, rest)) = tail.split_once("):") {
            let rest_clean = trim_trailing_log_noise(rest);
            if !rest_clean.is_empty() && !rest_clean.contains("PASSED in") {
                rest_clean.to_string()
            } else if !cmd_head.is_empty() {
                format!("{cmd_head} {exit_part})")
            } else {
                format!("{exit_part})")
            }
        } else if !cmd_head.is_empty() && idx > 48 {
            format!("{cmd_head} {}", trim_trailing_log_noise(tail))
        } else {
            trim_trailing_log_noise(after_err).to_string()
        }
    } else {
        trim_trailing_log_noise(after_err).to_string()
    };

    let cleaned = strip_stage_prefix(&candidate);
    if cleaned.is_empty() {
        one_line(trimmed, max_chars)
    } else {
        one_line(cleaned, max_chars)
    }
}

fn format_wait_target(w: BlockerWaitRef<'_>) -> String {
    let id = w.id.trim().trim_start_matches('@');
    match w.kind.trim().to_ascii_lowercase().as_str() {
        "human" => {
            let bare = strip_prefix_ci(id, "human:").unwrap_or(id);
            if bare.is_empty() || bare.eq_ignore_ascii_case("owner") || bare.eq_ignore_ascii_case("human") {
                "owner".to_string()
            } else {
                format!("@{bare}")
            }
        }
        "agent" => {
            let bare = strip_prefix_ci(id, "agent:").unwrap_or(id);
            format!("@{bare}")
        }
        "role" => {
            let bare = strip_prefix_ci(id, "role:").unwrap_or(id);
            format!("role:{bare}")
        }
        _ => strip_prefix_ci(id, "external:").unwrap_or(id).to_string(),
    }
}

fn wait_priority(kind: &str) -> u8 {
    match kind.trim().to_ascii_lowercase().as_str() {
        "human" => 0,
        "external" => 1,
        "role" => 2,
        "agent" => 3,
        _ => 4,
    }
}

fn pick_wait_targets<'a>(
    waits: &'a [BlockerWaitRef<'a>],
    include_agents: bool,
) -> Vec<BlockerWaitRef<'a>> {
    let mut picked: Vec<BlockerWaitRef<'a>> = waits
        .iter()
        .copied()
        .filter(|w| !w.id.trim().is_empty())
        .filter(|w| include_agents || !w.kind.trim().eq_ignore_ascii_case("agent"))
        .collect();
    picked.sort_by_key(|w| wait_priority(w.kind));
    picked
}

fn format_wait_target_list(waits: &[BlockerWaitRef<'_>]) -> String {
    let first = format_wait_target(waits[0]);
    if waits.len() == 1 {
        first
    } else if waits.len() == 2 {
        format!("{first}, {}", format_wait_target(waits[1]))
    } else {
        format!("{first} (+{} more)", waits.len() - 1)
    }
}

fn format_prefixed(prefix: &str, body: &str) -> String {
    let clean = body.trim();
    if clean.is_empty() {
        return truncate_chars(prefix, MAX_BLOCKER_SUMMARY_CHARS);
    }
    let head = format!("{prefix}: ");
    let rem = MAX_BLOCKER_SUMMARY_CHARS.saturating_sub(head.chars().count());
    if rem < 12 {
        truncate_chars(&format!("{head}{clean}"), MAX_BLOCKER_SUMMARY_CHARS)
    } else {
        format!("{head}{}", one_line(clean, rem))
    }
}

fn format_waiting_summary(target: &str, ask: Option<&str>) -> String {
    let prefix = format!("Waiting on {target}");
    let Some(ask) = non_empty(ask) else {
        return truncate_chars(&prefix, MAX_BLOCKER_SUMMARY_CHARS);
    };
    if starts_with_ci(ask, &prefix) {
        return one_line(ask, MAX_BLOCKER_SUMMARY_CHARS);
    }
    if (target == "owner" || target == "external") && starts_with_ci(ask, "waiting on ") {
        return one_line(ask, MAX_BLOCKER_SUMMARY_CHARS);
    }
    format_prefixed(&prefix, ask)
}

fn format_dependency_summary(deps: &[BlockerDepRef<'_>]) -> String {
    let head = format_blocked_by_tasks(deps.len());
    let mut shown = Vec::new();
    for dep in deps.iter().take(2) {
        let raw = non_empty(dep.title).unwrap_or_else(|| dep.id.trim());
        if !raw.is_empty() {
            shown.push(one_line(raw, MAX_DEP_TITLE_CHARS));
        }
    }
    if shown.is_empty() {
        return head;
    }
    let mut list = shown.join(", ");
    if deps.len() > shown.len() {
        list.push_str(&format!(" (+{} more)", deps.len() - shown.len()));
    }
    format_prefixed(&head, &list)
}

#[derive(Clone, Copy)]
struct FailurePick<'a> {
    stage: &'static str,
    label: &'static str,
    raw_error: Option<&'a str>,
}

fn stage_label(stage: &str) -> Option<(&'static str, &'static str)> {
    match stage.trim().to_ascii_lowercase().as_str() {
        "promote" => Some(("promote", "Promote failed")),
        "canary" => Some(("canary", "Promote failed")),
        "submit" => Some(("submit", "Submit failed")),
        "dispatch" => Some(("dispatch", "Dispatch failed")),
        _ => None,
    }
}

fn pick_failure<'a>(
    input: &BlockerInput<'a>,
    parked_reason: Option<&'a str>,
) -> Option<FailurePick<'a>> {
    let promote = non_empty(input.last_promote_error);
    let canary = non_empty(input.last_canary_error);
    let submit = non_empty(input.last_submit_error);
    let dispatch = non_empty(input.last_dispatch_error);
    let stage = non_empty(input.parked_stage).and_then(stage_label);

    if let Some((st, label)) = stage {
        let matched = match st {
            "promote" => promote.or(canary),
            "canary" => canary.or(promote),
            "submit" => submit,
            "dispatch" => dispatch,
            _ => None,
        };
        if matched.is_some() {
            return Some(FailurePick { stage: st, label, raw_error: matched });
        }
    }

    if let Some(err) = promote {
        return Some(FailurePick { stage: "promote", label: "Promote failed", raw_error: Some(err) });
    }
    if let Some(err) = canary {
        return Some(FailurePick { stage: "canary", label: "Promote failed", raw_error: Some(err) });
    }
    if let Some(err) = submit {
        return Some(FailurePick { stage: "submit", label: "Submit failed", raw_error: Some(err) });
    }
    if let Some(err) = dispatch {
        return Some(FailurePick { stage: "dispatch", label: "Dispatch failed", raw_error: Some(err) });
    }

    if let Some((st, label)) = stage {
        let fallback_err = if input.circuit_open && !input.has_cancelled_tag {
            parked_reason
        } else {
            None
        };
        return Some(FailurePick { stage: st, label, raw_error: fallback_err });
    }
    if input.circuit_open {
        return Some(FailurePick { stage: "dispatch", label: "Dispatch failed", raw_error: None });
    }
    None
}

fn format_failure_summary(pick: FailurePick<'_>, circuit_open: bool) -> String {
    let head_len = pick.label.chars().count() + 2;
    let rem = MAX_BLOCKER_SUMMARY_CHARS.saturating_sub(head_len);
    let cause = match pick.raw_error {
        Some(err) => {
            let short = summarize_error_line(err, rem);
            if pick.stage == "canary" && find_ci(&short, "canary").is_none() && !short.is_empty() {
                format!("canary — {short}")
            } else {
                short
            }
        }
        None if circuit_open => "retry limit reached (circuit open)".to_string(),
        None if pick.stage == "canary" => "canary check failed".to_string(),
        None => "stopped after stage error".to_string(),
    };
    format_prefixed(pick.label, &cause)
}

fn push_unique_detail_section<'a>(
    sections: &mut Vec<String>,
    seen: &mut Vec<&'a str>,
    heading: &str,
    raw: Option<&'a str>,
) {
    let Some(val) = non_empty(raw) else { return };
    if seen.contains(&val) {
        return;
    }
    seen.push(val);
    let formatted = if val.contains("\\n") {
        val.replace("\\n", "\n").replace("\\\"", "\"")
    } else {
        val.to_string()
    };
    sections.push(format!("{heading}:\n{formatted}"));
}

fn build_detail(input: &BlockerInput<'_>, summary: &str) -> Option<String> {
    if !input.include_detail {
        return None;
    }
    let mut sections: Vec<String> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();

    let raw_errors = [
        non_empty(input.last_promote_error),
        non_empty(input.last_canary_error),
        non_empty(input.last_submit_error),
        non_empty(input.last_dispatch_error),
    ];
    let is_raw_err = |raw: Option<&str>| {
        non_empty(raw).is_some_and(|v| raw_errors.iter().flatten().any(|e| *e == v))
    };
    if !is_raw_err(input.blocked_reason) {
        push_unique_detail_section(&mut sections, &mut seen, "Blocked reason", input.blocked_reason);
    }
    if !is_raw_err(input.parked_reason) {
        push_unique_detail_section(&mut sections, &mut seen, "Parked reason", input.parked_reason);
    }
    if !input.unresolved_deps.is_empty() {
        let list: Vec<String> = input
            .unresolved_deps
            .iter()
            .map(|d| match non_empty(d.title) {
                Some(t) if t != d.id => format!("- {}: {t}", d.id),
                _ => format!("- {}", d.id),
            })
            .collect();
        sections.push(format!(
            "Unresolved prerequisites ({}):\n{}",
            input.unresolved_deps.len(),
            list.join("\n")
        ));
    }
    push_unique_detail_section(
        &mut sections,
        &mut seen,
        "Last promote error",
        input.last_promote_error,
    );
    push_unique_detail_section(
        &mut sections,
        &mut seen,
        "Last canary error",
        input.last_canary_error,
    );
    push_unique_detail_section(
        &mut sections,
        &mut seen,
        "Last submit error",
        input.last_submit_error,
    );
    push_unique_detail_section(
        &mut sections,
        &mut seen,
        "Last dispatch error",
        input.last_dispatch_error,
    );

    let mut flags = Vec::new();
    if let Some(st) = non_empty(input.parked_stage) {
        flags.push(format!("stage={st}"));
    }
    if input.circuit_open {
        flags.push("circuit_open=true (retry limit reached)".to_string());
    }
    if !flags.is_empty() {
        sections.push(format!("State: {}", flags.join(", ")));
    }

    if sections.is_empty() {
        return None;
    }
    let joined = sections.join("\n\n");
    if sections.len() == 1 {
        if let Some((_, body)) = joined.split_once(":\n") {
            if !body.contains('\n') && summary.contains(body.trim()) {
                return None;
            }
        }
    }
    Some(truncate_chars(&joined, MAX_BLOCKER_DETAIL_CHARS))
}

/// Resolves the canonical typed [`TaskBlocker`] for a blocked or prerequisite-gated task.
///
/// Returns `None` for terminal tasks (`done`/`archived`) and for non-blocked tasks with
/// zero unresolved prerequisites. Never falls back to `active_form`.
pub fn resolve_task_blocker(input: &BlockerInput<'_>) -> Option<TaskBlocker> {
    if input.status.is_terminal() {
        return None;
    }
    let is_blocked = input.status == TaskStatus::Blocked || input.awaiting_trust;
    let dep_count = input.unresolved_deps.len();
    if !is_blocked {
        if dep_count == 0 {
            return None;
        }
        let summary = format_dependency_summary(input.unresolved_deps);
        let detail = if input.include_detail && dep_count > 2 {
            build_detail(input, &summary)
        } else {
            None
        };
        return Some(TaskBlocker {
            category: BlockerCategory::Dependency,
            label: "Dependency".to_string(),
            summary,
            stage: None,
            target: None,
            dependency_count: dep_count,
            circuit_open: false,
            detail,
        });
    }

    let raw_errors = [
        non_empty(input.last_promote_error),
        non_empty(input.last_canary_error),
        non_empty(input.last_submit_error),
        non_empty(input.last_dispatch_error),
    ];
    let has_any_error = raw_errors.iter().any(Option::is_some);
    let matches_raw_error = |s: &str| raw_errors.iter().flatten().any(|e| *e == s);

    let parked_stage_raw = non_empty(input.parked_stage);
    let is_stopped = parked_stage_raw.is_some_and(|s| s.eq_ignore_ascii_case("stopped"));
    let is_failure_stage = parked_stage_raw.and_then(stage_label).is_some();
    let parked_reason_raw = non_empty(input.parked_reason);
    // Auto-parked failures copy the raw error into `parked_reason`; treat `parked_reason`
    // as an intentional park only when it is distinct from the recorded failure output.
    let explicit_parked = parked_reason_raw.filter(|r| {
        if is_stopped || input.has_cancelled_tag {
            return true;
        }
        if matches_raw_error(r) {
            return false;
        }
        !(input.circuit_open && is_failure_stage && !has_any_error)
    });
    let explicit_blocked = non_empty(input.blocked_reason).filter(|r| !matches_raw_error(r));
    let decision_q = non_empty(input.decision_question);
    let failure = pick_failure(input, parked_reason_raw);
    let failure_summary = failure.map(|f| format_failure_summary(f, input.circuit_open));

    let finish = |category: BlockerCategory,
                  label: &str,
                  summary: String,
                  stage: Option<String>,
                  target: Option<String>| {
        let detail = build_detail(input, &summary);
        Some(TaskBlocker {
            category,
            label: label.to_string(),
            summary,
            stage,
            target,
            dependency_count: dep_count,
            circuit_open: input.circuit_open,
            detail,
        })
    };

    // 1. Explicit non-agent wait target (human / external / role), carrying the clearest ask.
    let waits = pick_wait_targets(input.waiting_on, false);
    if !waits.is_empty() {
        let target = format_wait_target_list(&waits);
        let ask = decision_q
            .or(explicit_blocked)
            .or(explicit_parked)
            .or(failure_summary.as_deref());
        let summary = format_waiting_summary(&target, ask);
        return finish(BlockerCategory::Waiting, "Waiting", summary, None, Some(target));
    }

    // 2. Open decision question on a blocked task.
    if let Some(q) = decision_q {
        let summary = format_waiting_summary("owner", Some(q));
        return finish(
            BlockerCategory::Waiting,
            "Waiting",
            summary,
            None,
            Some("owner".to_string()),
        );
    }

    // 3. Explicit `blocked_reason` (distinct from raw automated error logs).
    if let Some(reason) = explicit_blocked {
        return match input.blocked_kind {
            Some(BlockedKind::Owner) => finish(
                BlockerCategory::Waiting,
                "Waiting",
                format_waiting_summary("owner", Some(reason)),
                None,
                Some("owner".to_string()),
            ),
            Some(BlockedKind::External) => finish(
                BlockerCategory::Waiting,
                "Waiting",
                format_waiting_summary("external", Some(reason)),
                None,
                Some("external".to_string()),
            ),
            Some(BlockedKind::Parked) => finish(
                BlockerCategory::Parked,
                "Parked",
                format_prefixed("Parked", strip_prefix_ci(reason, "parked:").unwrap_or(reason)),
                parked_stage_raw.map(str::to_string),
                None,
            ),
            Some(BlockedKind::Dependency) => {
                let summary = if dep_count > 0 {
                    format_dependency_summary(input.unresolved_deps)
                } else {
                    format_prefixed("Blocked by dependency", reason)
                };
                finish(BlockerCategory::Dependency, "Dependency", summary, None, None)
            }
            None => finish(
                BlockerCategory::Other,
                "Blocked",
                one_line(reason, MAX_BLOCKER_SUMMARY_CHARS),
                None,
                None,
            ),
        };
    }

    // 4. Operator-stopped or cancelled park takes precedence over dependencies/failures.
    if is_stopped || input.has_cancelled_tag {
        let reason = explicit_parked.unwrap_or(if is_stopped {
            "stopped by operator"
        } else {
            "cancelled"
        });
        let clean = strip_prefix_ci(reason, "parked:").unwrap_or(reason);
        return finish(
            BlockerCategory::Parked,
            "Parked",
            format_prefixed("Parked", clean),
            is_stopped.then(|| "stopped".to_string()),
            None,
        );
    }

    // 5. Unresolved prerequisite dependencies.
    if dep_count > 0 {
        return finish(
            BlockerCategory::Dependency,
            "Dependency",
            format_dependency_summary(input.unresolved_deps),
            None,
            None,
        );
    }

    // 6. Intentionally parked/sequenced with an explicit reason distinct from raw errors.
    if let Some(reason) = explicit_parked {
        let clean = strip_prefix_ci(reason, "parked:").unwrap_or(reason);
        return finish(
            BlockerCategory::Parked,
            "Parked",
            format_prefixed("Parked", clean),
            parked_stage_raw.map(str::to_string),
            None,
        );
    }

    // 7. Automated execution/submit/canary/promote failure or open circuit breaker.
    if let (Some(pick), Some(summary)) = (failure, failure_summary) {
        return finish(
            BlockerCategory::Failure,
            pick.label,
            summary,
            Some(pick.stage.to_string()),
            None,
        );
    }

    // 8. Fallback agent wait target when no stronger blocker is recorded.
    let agent_waits = pick_wait_targets(input.waiting_on, true);
    if !agent_waits.is_empty() {
        let target = format_wait_target_list(&agent_waits);
        return finish(
            BlockerCategory::Waiting,
            "Waiting",
            format_waiting_summary(&target, None),
            None,
            Some(target),
        );
    }

    // 9. Tag / blocked_kind / container / generic fallbacks (never stale `active_form`).
    if input.has_parked_tag || input.blocked_kind == Some(BlockedKind::Parked) {
        return finish(
            BlockerCategory::Parked,
            "Parked",
            "Parked: no reason recorded".to_string(),
            parked_stage_raw.map(str::to_string),
            None,
        );
    }
    if input.awaiting_trust {
        return finish(
            BlockerCategory::Waiting,
            "Waiting",
            "Waiting on owner: trust approval needed".to_string(),
            None,
            Some("owner".to_string()),
        );
    }
    match input.blocked_kind {
        Some(BlockedKind::Owner) => finish(
            BlockerCategory::Waiting,
            "Waiting",
            "Waiting on owner: decision or input needed".to_string(),
            None,
            Some("owner".to_string()),
        ),
        Some(BlockedKind::External) => finish(
            BlockerCategory::Waiting,
            "Waiting",
            "Waiting on external input".to_string(),
            None,
            Some("external".to_string()),
        ),
        Some(BlockedKind::Dependency) => finish(
            BlockerCategory::Dependency,
            "Dependency",
            "Blocked by prerequisite task".to_string(),
            None,
            None,
        ),
        Some(BlockedKind::Parked) => finish(
            BlockerCategory::Parked,
            "Parked",
            "Parked: no reason recorded".to_string(),
            parked_stage_raw.map(str::to_string),
            None,
        ),
        None if input.is_container && input.blocked_subtask_count > 0 => {
            let n = input.blocked_subtask_count;
            let summary = if n == 1 {
                "1 subtask blocked".to_string()
            } else {
                format!("{n} subtasks blocked")
            };
            finish(BlockerCategory::Dependency, "Dependency", summary, None, None)
        }
        None => finish(
            BlockerCategory::Other,
            "Blocked",
            "Blocked — no reason recorded".to_string(),
            None,
            None,
        ),
    }
}

/// Resolves a [`TaskBlocker`] directly from a [`TaskView`] and caller-supplied wait/dep refs.
pub fn resolve_blocker_for_view(
    view: &TaskView,
    waiting_on: &[BlockerWaitRef<'_>],
    unresolved_deps: &[BlockerDepRef<'_>],
    include_detail: bool,
) -> Option<TaskBlocker> {
    let blocked_subtask_count = view
        .rollup
        .as_ref()
        .and_then(|r| r.leaf_counts.get(TaskStatus::Blocked.as_str()))
        .copied()
        .unwrap_or(0) as usize;
    let input = BlockerInput {
        status: view.status,
        awaiting_trust: false,
        is_container: view.is_container,
        blocked_subtask_count,
        blocked_kind: view.blocked_kind,
        blocked_reason: view.blocked_reason.as_deref(),
        decision_question: view.decision.as_ref().map(|d| d.question.as_str()),
        parked_reason: view.parked_reason.as_deref(),
        parked_stage: view.parked_stage.as_deref(),
        circuit_open: view.circuit_open || has_tag(&view.tags, TAG_CIRCUIT_OPEN),
        has_parked_tag: has_tag(&view.tags, TAG_PARKED),
        has_cancelled_tag: has_tag(&view.tags, TAG_CANCELLED) || has_tag(&view.tags, "canceled"),
        last_promote_error: view.last_promote_error.as_deref(),
        last_canary_error: view.last_canary_error.as_deref(),
        last_submit_error: view.last_submit_error.as_deref(),
        last_dispatch_error: view.last_dispatch_error.as_deref(),
        waiting_on,
        unresolved_deps,
        include_detail,
    };
    resolve_task_blocker(&input)
}

/// Resolves a [`TaskBlocker`] directly from a raw Store task [`Node`].
pub fn resolve_blocker_for_node(
    node: &Node,
    awaiting_trust: bool,
    waiting_on: &[BlockerWaitRef<'_>],
    unresolved_deps: &[BlockerDepRef<'_>],
    include_detail: bool,
) -> Option<TaskBlocker> {
    let body = &node.body;
    let blocked_subtask_count = body
        .get("rollup")
        .and_then(|r| r.get("leaf_counts"))
        .and_then(|c| c.get(TaskStatus::Blocked.as_str()))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let decision_question = body
        .get("decision")
        .and_then(|d| d.get("question"))
        .and_then(Value::as_str);
    let circuit_open = body
        .get("circuit_open")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || has_tag(&node.tags, TAG_CIRCUIT_OPEN);
    let input = BlockerInput {
        status: status_of_node(node),
        awaiting_trust,
        is_container: crate::types::is_container_node(node),
        blocked_subtask_count,
        blocked_kind: blocked_kind_of(node),
        blocked_reason: body_str(body, "blocked_reason"),
        decision_question,
        parked_reason: body_str(body, "parked_reason"),
        parked_stage: body_str(body, "parked_stage"),
        circuit_open,
        has_parked_tag: has_tag(&node.tags, TAG_PARKED),
        has_cancelled_tag: has_tag(&node.tags, TAG_CANCELLED) || has_tag(&node.tags, "canceled"),
        last_promote_error: body_str(body, "last_promote_error"),
        last_canary_error: body_str(body, "last_canary_error"),
        last_submit_error: body_str(body, "last_submit_error"),
        last_dispatch_error: body_str(body, "last_dispatch_error"),
        waiting_on,
        unresolved_deps,
        include_detail,
    };
    resolve_task_blocker(&input)
}

/// Compact stage/label/cause extracted from a task node's recorded failure fields,
/// independent of whether `status == blocked` (used for stalled attention projections).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeFailureSummary {
    pub stage: &'static str,
    pub label: &'static str,
    pub cause: Option<String>,
}

/// Extracts the highest-precedence recorded failure stage and single-line cause from `node`.
/// Pass `include_dispatch = false` on post-handoff stages so stale pre-handoff worker errors
/// do not mask merge/submit/promote stalls.
pub(crate) fn summarize_node_failure(
    node: &Node,
    include_dispatch: bool,
    max_chars: usize,
) -> Option<NodeFailureSummary> {
    let body = &node.body;
    let circuit_open = body
        .get("circuit_open")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || has_tag(&node.tags, TAG_CIRCUIT_OPEN);
    let input = BlockerInput {
        parked_stage: body_str(body, "parked_stage"),
        circuit_open,
        has_cancelled_tag: has_tag(&node.tags, TAG_CANCELLED) || has_tag(&node.tags, "canceled"),
        last_promote_error: body_str(body, "last_promote_error"),
        last_canary_error: body_str(body, "last_canary_error"),
        last_submit_error: body_str(body, "last_submit_error"),
        last_dispatch_error: include_dispatch.then(|| body_str(body, "last_dispatch_error")).flatten(),
        ..Default::default()
    };
    let pick = pick_failure(&input, body_str(body, "parked_reason"))?;
    if !include_dispatch && pick.stage == "dispatch" {
        return None;
    }
    let cause = pick
        .raw_error
        .map(|err| summarize_error_line(err, max_chars))
        .filter(|s| !s.is_empty());
    Some(NodeFailureSummary { stage: pick.stage, label: pick.label, cause })
}

/// Collects deduplicated unresolved prerequisite references for `dep_ids` against `nodes`.
pub fn collect_unresolved_dep_refs<'a>(
    dep_ids: &'a [String],
    nodes: &'a BTreeMap<String, Node>,
) -> Vec<BlockerDepRef<'a>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for dep_id in dep_ids {
        let id = dep_id.trim();
        if id.is_empty() || !seen.insert(id) {
            continue;
        }
        match nodes.get(id) {
            Some(node) if !node.deleted && has_tag(&node.tags, TAG_TASK) => {
                if status_of_node(node) != TaskStatus::Done {
                    let title = node.body.get("title").and_then(Value::as_str);
                    out.push(BlockerDepRef { id, title });
                }
            }
            _ => out.push(BlockerDepRef { id, title: None }),
        }
    }
    out
}

const RAW_BLOCKER_ERROR_KEYS: &[&str] = &[
    "last_promote_error",
    "last_canary_error",
    "last_submit_error",
    "last_dispatch_error",
];

/// Strips bulky raw `last_*_error` logs (and an auto-copied identical `parked_reason`) from a
/// compact serialized `TaskView` JSON object while leaving `blocker` intact.
pub fn strip_raw_blocker_errors(obj: &mut Map<String, Value>, view: &TaskView) {
    let parked_is_raw_err = view.parked_reason.as_deref().is_some_and(|pr| {
        [
            view.last_promote_error.as_deref(),
            view.last_canary_error.as_deref(),
            view.last_submit_error.as_deref(),
            view.last_dispatch_error.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|e| e.trim() == pr.trim())
    });
    if parked_is_raw_err {
        obj.remove("parked_reason");
    }
    for key in RAW_BLOCKER_ERROR_KEYS {
        obj.remove(*key);
    }
}
