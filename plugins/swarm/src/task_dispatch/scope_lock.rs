//! Dispatch-time `file_scopes` normalization and conflict serialization for `TaskDispatcher`.
//!
//! Reuses [`crate::path_locks::patterns_overlap`] for bounded, segment-boundary-strict path and
//! glob intersection so isolated-workspace workers do not run concurrently on overlapping explicit
//! scopes while unscoped tasks (`[]` or the synthetic `["**"]` fallback) stay dispatchable.

use crate::path_locks::{normalize_lock_path, patterns_overlap};
use impromptu_store::Node;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

/// Store event kind (and `body.last_dispatch_deferred` reason prefix) emitted when a candidate
/// task is deferred because its explicit `file_scopes` overlap an active task's held scopes.
pub const EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT: &str = "dispatch.deferred_scope_conflict";

/// Synthetic catch-all scope emitted by [`extract_task_file_scopes`] for unscoped tasks.
const UNSCOPED_WILDCARD: &str = "**";

/// Controls how long an unparked task holds its explicit `file_scopes` against concurrent
/// dispatch in isolated-workspace mode. Shared-tree mode (`!isolated`) always serializes strictly
/// via exclusive locks regardless of this setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeHoldPolicy {
    /// Soft preference only: dispatch disjoint tasks first, then allow overlapping tasks to fill
    /// remaining WIP slots.
    Soft,
    /// Hold explicit `file_scopes` only while a task is `in_progress` (releases on `in_review`,
    /// `approved`, terminal, or `parked`).
    InProgress,
    /// Hold explicit `file_scopes` while a task is `in_progress` or `in_review` (default;
    /// releases on `approved`, terminal, or `parked`).
    #[default]
    InReview,
    /// Hold explicit `file_scopes` through `approved` until a submitted change is recorded (or
    /// the task reaches a terminal or `parked` state).
    UntilSubmitted,
}

impl ScopeHoldPolicy {
    /// Returns `true` when equal to the default (`InReview`), used to omit the field when
    /// serializing configs for older `deny_unknown_fields` rollback binaries.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Returns `true` when an unparked, non-superseded task in `status` holds its explicit
    /// `file_scopes` against overlapping candidates in isolated-workspace mode.
    pub fn holds_status(self, status: &str, has_submitted_change: bool) -> bool {
        match self {
            Self::Soft => false,
            Self::InProgress => status == "in_progress",
            Self::InReview => matches!(status, "in_progress" | "in_review"),
            Self::UntilSubmitted => {
                matches!(status, "in_progress" | "in_review")
                    || (status == "approved" && !has_submitted_change)
            }
        }
    }
}

/// Structured metadata explaining why a candidate task was skipped due to an overlapping active
/// `file_scopes` holder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredScopeConflict {
    pub task_id: String,
    pub holder_task_id: String,
    pub holder_status: String,
    pub candidate_scope: String,
    pub holder_scope: String,
}

impl DeferredScopeConflict {
    /// Formats a concise, deterministic `body.last_dispatch_deferred` reason string.
    pub fn format_reason(&self) -> String {
        if self.candidate_scope == self.holder_scope {
            format!(
                "{EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT}: waiting on {} ({}) for scope `{}`",
                self.holder_task_id, self.holder_status, self.candidate_scope
            )
        } else {
            format!(
                "{EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT}: waiting on {} ({}) for scope `{}` (overlaps `{}`)",
                self.holder_task_id, self.holder_status, self.candidate_scope, self.holder_scope
            )
        }
    }
}

/// Returns `true` when a `body.last_dispatch_deferred` string was written by scope-conflict
/// serialization.
pub(super) fn is_scope_conflict_reason(raw: &str) -> bool {
    raw.strip_prefix(EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT)
        .is_some_and(|rest| rest.starts_with(':'))
}

#[derive(Clone, Debug)]
struct ScopeHolder {
    task_id: String,
    status: String,
    scopes: Vec<String>,
}

/// In-memory index of explicit `file_scopes` held by active and same-tick-planned tasks during a
/// single `plan_dispatch_cycle` pass.
#[derive(Clone, Debug, Default)]
pub(super) struct ScopeHoldTable {
    holders: Vec<ScopeHolder>,
    sorted: bool,
}

impl ScopeHoldTable {
    /// Records explicit (non-`"**"`) scopes held by `task_id` in `status`. Unscoped tasks are
    /// ignored so they never deadlock concurrent isolated-workspace dispatch.
    pub(super) fn record(&mut self, task_id: &str, status: &str, scopes: &[String]) {
        let explicit = explicit_serializable_scopes(scopes);
        if explicit.is_empty() {
            return;
        }
        self.holders.push(ScopeHolder {
            task_id: task_id.to_string(),
            status: status.to_string(),
            scopes: explicit,
        });
        self.sorted = false;
    }

    /// Returns the first deterministic conflict (ordered by `holder_task_id`) between `task_id`'s
    /// explicit scopes and any other recorded holder, or `None` when `task_id` is unscoped or
    /// disjoint.
    pub(super) fn find_conflict(
        &mut self,
        task_id: &str,
        candidate_scopes: &[String],
    ) -> Option<DeferredScopeConflict> {
        if self.holders.is_empty() {
            return None;
        }
        let explicit = explicit_serializable_scopes(candidate_scopes);
        if explicit.is_empty() {
            return None;
        }
        if !self.sorted {
            self.holders.sort_by(|a, b| a.task_id.cmp(&b.task_id));
            self.sorted = true;
        }
        for holder in &self.holders {
            if holder.task_id == task_id {
                continue;
            }
            for cand_scope in &explicit {
                for holder_scope in &holder.scopes {
                    if patterns_overlap(cand_scope, holder_scope) {
                        return Some(DeferredScopeConflict {
                            task_id: task_id.to_string(),
                            holder_task_id: holder.task_id.clone(),
                            holder_status: holder.status.clone(),
                            candidate_scope: cand_scope.clone(),
                            holder_scope: holder_scope.clone(),
                        });
                    }
                }
            }
        }
        None
    }
}

fn explicit_serializable_scopes(scopes: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in scopes {
        if let Some(norm) = normalize_scope_token(raw) {
            if !matches!(norm.as_str(), UNSCOPED_WILDCARD | "*" | "**/*") && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

fn is_safe_scope_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('-')
        && seg
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Canonicalizes a component/path token into a file-scope glob suitable for `PathLocks`.
pub(super) fn normalize_scope_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("..") {
        return None;
    }
    let slash_norm = normalize_lock_path(trimmed).ok()?;
    if slash_norm.is_empty() {
        return None;
    }
    let lower = slash_norm.to_ascii_lowercase();
    let normalized = match lower.as_str() {
        "ui" => "ui/**".to_string(),
        "impromptu_demo_tools" | "demo_tools" | "demo-tools" => {
            "impromptu_demo_tools/**".to_string()
        }
        "host" => "host/**".to_string(),
        "core" => "core/**".to_string(),
        "imp" => "imp/**".to_string(),
        "verifiers" | "verifier" => "verifiers/**".to_string(),
        "docs" => "docs/**".to_string(),
        "eval" => "eval/**".to_string(),
        "skills" => "skills/**".to_string(),
        other => match other.strip_prefix("plugins/") {
            Some(seg) if is_safe_scope_segment(seg) => format!("plugins/{seg}/**"),
            _ => slash_norm,
        },
    };
    Some(normalized)
}

pub(super) fn push_scope(out: &mut Vec<String>, raw: &str) {
    if let Some(norm) = normalize_scope_token(raw) {
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
}

/// Extracts disjoint file-scope patterns for a `task` node strictly from explicit
/// `body.{file_scopes,paths,scopes,component}` fields and typed `scope:<pattern>` tags,
/// defaulting conservatively to `["**"]` when unscoped. Bare freeform tags are ignored.
pub fn extract_task_file_scopes(node: &Node) -> Vec<String> {
    let mut scopes = Vec::new();
    for key in ["file_scopes", "paths", "scopes"] {
        match node.body.get(key) {
            Some(Value::Array(arr)) => {
                for v in arr {
                    if let Some(s) = v.as_str() {
                        push_scope(&mut scopes, s);
                    }
                }
            }
            Some(Value::String(s)) => {
                for part in s.split(',') {
                    push_scope(&mut scopes, part);
                }
            }
            _ => {}
        }
    }
    if let Some(comp) = node.body.get("component").and_then(Value::as_str) {
        push_scope(&mut scopes, comp);
    }
    for tag in &node.tags {
        let lower = tag.trim().to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("scope:") {
            push_scope(&mut scopes, rest);
        }
    }
    if scopes.is_empty() {
        scopes.push(UNSCOPED_WILDCARD.into());
    }
    scopes
}

/// Delegates to [`extract_task_file_scopes`]; bare freeform tags never trigger directory
/// discovery under `_repo_root`.
pub fn extract_task_file_scopes_in_repo(node: &Node, _repo_root: Option<&Path>) -> Vec<String> {
    extract_task_file_scopes(node)
}

pub(super) fn scopes_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|pa| b.iter().any(|pb| patterns_overlap(pa, pb)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn prefix_and_directory_overlap_enforces_strict_segment_boundaries() {
        let mut table = ScopeHoldTable::default();
        table.record("task-a", "in_progress", &s(&["plugins/workbench/ui/shell.ts"]));

        for overlapping in [
            "plugins/workbench/ui/shell.ts",
            "./plugins/workbench/ui/shell.ts",
            "././plugins/workbench/./ui//shell.ts",
            "/plugins/workbench/ui/shell.ts",
            "plugins\\workbench\\ui\\shell.ts",
            "plugins/workbench/ui/",
            "plugins/workbench/ui",
            "plugins/workbench/ui/**",
            "plugins/workbench/",
            "plugins/./workbench/",
            "plugins/workbench/ui/*.ts",
        ] {
            let hit = table.find_conflict("task-b", &s(&[overlapping]));
            assert!(hit.is_some(), "expected overlap for {overlapping:?}");
            assert_eq!(hit.unwrap().holder_task_id, "task-a");
        }

        for disjoint in [
            "plugins/workbench/ui/shell_test.ts",
            "plugins/workbench/ui/shell.ts.bak",
            "plugins/workbench/ui_extra/",
            "plugins/workbench/ui_extra/shell.ts",
            "plugins/workbench_extra/ui/shell.ts",
            "plugins/tasks/",
            "plugins/tasks/src/lib.rs",
            "../plugins/workbench/ui/shell.ts",
            "",
            "./",
        ] {
            let hit = table.find_conflict("task-b", &s(&[disjoint]));
            assert!(hit.is_none(), "expected no overlap for {disjoint:?}, got {hit:?}");
        }

        // Reverse direction: directory holder vs sibling directory prefix.
        let mut dir_table = ScopeHoldTable::default();
        dir_table.record("task-dir", "in_review", &s(&["plugins/workbench/ui/"]));
        assert!(dir_table
            .find_conflict("task-b", &s(&["./plugins/workbench/ui/shell.ts"]))
            .is_some());
        assert!(dir_table
            .find_conflict("task-b", &s(&["plugins/workbench/ui_extra/"]))
            .is_none());
        assert!(dir_table
            .find_conflict("task-b", &s(&["plugins/workbench/ui_extra/index.ts"]))
            .is_none());

        // Self-overlap never blocks a task against itself.
        assert!(table
            .find_conflict("task-a", &s(&["plugins/workbench/ui/shell.ts"]))
            .is_none());
    }

    #[test]
    fn unscoped_and_wildcard_fallback_never_hold_or_block_isolated_dispatch() {
        let mut table = ScopeHoldTable::default();
        table.record("task-empty", "in_progress", &[]);
        table.record("task-star", "in_progress", &s(&["**", "**/**", "*", "**/*"]));
        assert!(table.find_conflict("task-b", &s(&["plugins/swarm/src/lib.rs"])).is_none());

        table.record("task-scoped", "in_progress", &s(&["plugins/swarm/src/lib.rs", "**"]));
        assert!(table.find_conflict("task-unscoped", &[]).is_none());
        assert!(table.find_conflict("task-unscoped", &s(&["**"])).is_none());
        assert!(table.find_conflict("task-other", &s(&["plugins/tasks/"])).is_none());
        let hit = table
            .find_conflict("task-dup", &s(&["plugins/swarm/src/lib.rs"]))
            .expect("explicit scope alongside ** still serializes");
        assert_eq!(hit.holder_task_id, "task-scoped");
    }

    #[test]
    fn conflict_holder_ordering_and_reason_format_are_deterministic() {
        let mut table = ScopeHoldTable::default();
        table.record("task-z", "in_review", &s(&["plugins/workbench/ui/"]));
        table.record("task-a", "in_progress", &s(&["plugins/workbench/ui/shell.ts"]));

        let exact = table
            .find_conflict("task-c", &s(&["./plugins/workbench/ui/shell.ts"]))
            .unwrap();
        assert_eq!(exact.holder_task_id, "task-a");
        let exact_reason = exact.format_reason();
        assert_eq!(
            exact_reason,
            "dispatch.deferred_scope_conflict: waiting on task-a (in_progress) for scope `plugins/workbench/ui/shell.ts`"
        );
        assert!(is_scope_conflict_reason(&exact_reason));
        assert!(!is_scope_conflict_reason("supervisor restart recovery; re-queued"));
        assert!(!is_scope_conflict_reason("dispatch.deferred_scope_conflict_other"));

        let diff = table
            .find_conflict("task-c", &s(&["plugins/workbench/ui/"]))
            .unwrap();
        assert_eq!(
            diff.format_reason(),
            "dispatch.deferred_scope_conflict: waiting on task-a (in_progress) for scope `plugins/workbench/ui` (overlaps `plugins/workbench/ui/shell.ts`)"
        );
    }

    #[test]
    fn scope_hold_policy_matrix() {
        assert_eq!(ScopeHoldPolicy::default(), ScopeHoldPolicy::InReview);
        assert!(ScopeHoldPolicy::InReview.is_default());
        assert!(!ScopeHoldPolicy::Soft.is_default());
        assert!(!ScopeHoldPolicy::InProgress.is_default());
        assert!(!ScopeHoldPolicy::UntilSubmitted.is_default());

        assert!(!ScopeHoldPolicy::Soft.holds_status("in_progress", false));
        assert!(!ScopeHoldPolicy::Soft.holds_status("in_review", false));
        assert!(!ScopeHoldPolicy::Soft.holds_status("approved", false));

        assert!(ScopeHoldPolicy::InProgress.holds_status("in_progress", false));
        assert!(!ScopeHoldPolicy::InProgress.holds_status("in_review", false));
        assert!(!ScopeHoldPolicy::InProgress.holds_status("approved", false));

        assert!(ScopeHoldPolicy::InReview.holds_status("in_progress", false));
        assert!(ScopeHoldPolicy::InReview.holds_status("in_review", false));
        assert!(!ScopeHoldPolicy::InReview.holds_status("approved", false));
        assert!(!ScopeHoldPolicy::InReview.holds_status("done", false));
        assert!(!ScopeHoldPolicy::InReview.holds_status("cancelled", false));
        assert!(!ScopeHoldPolicy::InReview.holds_status("blocked", false));
        assert!(!ScopeHoldPolicy::InReview.holds_status("failed", false));

        assert!(ScopeHoldPolicy::UntilSubmitted.holds_status("in_progress", false));
        assert!(ScopeHoldPolicy::UntilSubmitted.holds_status("in_review", false));
        assert!(ScopeHoldPolicy::UntilSubmitted.holds_status("approved", false));
        assert!(!ScopeHoldPolicy::UntilSubmitted.holds_status("approved", true));
        assert!(!ScopeHoldPolicy::UntilSubmitted.holds_status("done", false));
    }
}
