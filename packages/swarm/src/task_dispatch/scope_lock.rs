//! Dispatch-time `file_scopes` normalization and conflict serialization for `TaskDispatcher`.
//!
//! Reuses [`crate::path_locks::patterns_overlap`] for bounded, segment-boundary-strict path and
//! glob intersection so isolated-workspace workers do not run concurrently on overlapping explicit
//! scopes while unscoped tasks (`[]` or the synthetic `["**"]` fallback) stay dispatchable.

use crate::path_locks::{normalize_lock_path, patterns_overlap};
use crate::spare_quota::QuotaAdmissionClass;
use impromptu_core::state::Node;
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

/// Scheduling rank `(admission, priority)` used to bound deferred `in_progress` resume scope
/// reservations so they never block higher-admission or higher-priority fresh `todo` tasks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct DeferredResumeRank {
    pub(super) admission: QuotaAdmissionClass,
    pub(super) priority: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeHoldKind {
    /// Active or same-tick-dispatched holder: blocks every overlapping candidate except itself.
    Active,
    /// Temporarily deferred `in_progress` resume holder: blocks only fresh `todo` candidates at
    /// equal or lower `(admission, priority)` rank.
    DeferredResume(DeferredResumeRank),
}

#[derive(Clone, Debug)]
struct ScopeHolder {
    task_id: String,
    status: String,
    scopes: Vec<String>,
    kind: ScopeHoldKind,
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
        self.record_with_kind(task_id, status, scopes, ScopeHoldKind::Active);
    }

    /// Records explicit scopes reserved by a temporarily deferred `in_progress` resume candidate.
    /// These reservations apply only to fresh `todo` candidates whose `(admission, priority)` rank
    /// is lower than or equal to `rank`, never to other resumes or higher-priority tasks.
    pub(super) fn record_deferred_resume(
        &mut self,
        task_id: &str,
        status: &str,
        scopes: &[String],
        rank: DeferredResumeRank,
    ) {
        self.record_with_kind(task_id, status, scopes, ScopeHoldKind::DeferredResume(rank));
    }

    fn record_with_kind(
        &mut self,
        task_id: &str,
        status: &str,
        scopes: &[String],
        kind: ScopeHoldKind,
    ) {
        let explicit = explicit_serializable_scopes(scopes);
        if explicit.is_empty() {
            return;
        }
        self.holders.push(ScopeHolder {
            task_id: task_id.to_string(),
            status: status.to_string(),
            scopes: explicit,
            kind,
        });
        self.sorted = false;
    }

    /// Returns the first deterministic conflict (ordered by `holder_task_id`) between `task_id`'s
    /// explicit scopes and any applicable recorded holder, or `None` when `task_id` is unscoped or
    /// disjoint.
    ///
    /// Pass `fresh_todo_rank = Some(rank)` for fresh `todo` candidates so deferred-resume
    /// reservations at equal-or-higher rank apply, or `None` for `in_progress` resume candidates
    /// so deferred-resume reservations never block another resume.
    pub(super) fn find_conflict_for(
        &mut self,
        task_id: &str,
        candidate_scopes: &[String],
        fresh_todo_rank: Option<DeferredResumeRank>,
    ) -> Option<DeferredScopeConflict> {
        if self.holders.is_empty() {
            return None;
        }
        let explicit = explicit_serializable_scopes(candidate_scopes);
        if explicit.is_empty() {
            return None;
        }
        if !self.sorted {
            self.holders.sort_by(|a, b| {
                let a_def = matches!(a.kind, ScopeHoldKind::DeferredResume(_));
                let b_def = matches!(b.kind, ScopeHoldKind::DeferredResume(_));
                (a_def, a.task_id.as_str()).cmp(&(b_def, b.task_id.as_str()))
            });
            self.sorted = true;
        }
        for holder in &self.holders {
            if holder.task_id == task_id {
                continue;
            }
            if let ScopeHoldKind::DeferredResume(holder_rank) = holder.kind {
                let Some(cand_rank) = fresh_todo_rank else {
                    continue;
                };
                if cand_rank < holder_rank {
                    continue;
                }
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

    #[cfg(test)]
    pub(super) fn find_conflict(
        &mut self,
        task_id: &str,
        candidate_scopes: &[String],
    ) -> Option<DeferredScopeConflict> {
        self.find_conflict_for(task_id, candidate_scopes, None)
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
        "clients" => "clients/**".to_string(),
        "ui" | "clients/web" => "clients/web/**".to_string(),
        "mobile" | "clients/mobile" => "clients/mobile/**".to_string(),
        "impromptu_demo_tools" | "demo_tools" | "demo-tools" => {
            "impromptu_demo_tools/**".to_string()
        }
        "host" => "host/**".to_string(),
        "core" => "core/**".to_string(),
        "imp" => "imp/**".to_string(),
        "state" => "state/**".to_string(),
        "agent" => "agent/**".to_string(),
        "tools" => "tools/**".to_string(),
        "verifiers" | "verifier" | "tools/verify" => "tools/verify/**".to_string(),
        "docs" => "docs/**".to_string(),
        "eval" | "tools/eval" => "tools/eval/**".to_string(),
        "skills" => "skills/**".to_string(),
        other => ["packages", "state", "agent"]
            .iter()
            .find_map(|prefix| {
                let seg = other.strip_prefix(prefix)?.strip_prefix('/')?;
                let orig_seg = slash_norm.split_once('/')?.1;
                let is_extless_file =
                    matches!(orig_seg, "BUILD" | "OWNERS" | "METADATA" | "LICENSE");
                (is_safe_scope_segment(seg) && !is_extless_file)
                    .then(|| format!("{prefix}/{seg}/**"))
            })
            .unwrap_or(slash_norm),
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
        table.record("task-a", "in_progress", &s(&["packages/workbench/ui/shell.ts"]));

        for overlapping in [
            "packages/workbench/ui/shell.ts",
            "./packages/workbench/ui/shell.ts",
            "././packages/workbench/./ui//shell.ts",
            "/packages/workbench/ui/shell.ts",
            "packages\\workbench\\ui\\shell.ts",
            "packages/workbench/ui/",
            "packages/workbench/ui",
            "packages/workbench/ui/**",
            "packages/workbench/",
            "packages/./workbench/",
            "packages/workbench/ui/*.ts",
        ] {
            let hit = table.find_conflict("task-b", &s(&[overlapping]));
            assert!(hit.is_some(), "expected overlap for {overlapping:?}");
            assert_eq!(hit.unwrap().holder_task_id, "task-a");
        }

        for disjoint in [
            "packages/workbench/ui/shell_test.ts",
            "packages/workbench/ui/shell.ts.bak",
            "packages/workbench/ui_extra/",
            "packages/workbench/ui_extra/shell.ts",
            "packages/workbench_extra/ui/shell.ts",
            "packages/tasks/",
            "packages/tasks/src/lib.rs",
            "../packages/workbench/ui/shell.ts",
            "",
            "./",
        ] {
            let hit = table.find_conflict("task-b", &s(&[disjoint]));
            assert!(hit.is_none(), "expected no overlap for {disjoint:?}, got {hit:?}");
        }

        // Reverse direction: directory holder vs sibling directory prefix.
        let mut dir_table = ScopeHoldTable::default();
        dir_table.record("task-dir", "in_review", &s(&["packages/workbench/ui/"]));
        assert!(dir_table
            .find_conflict("task-b", &s(&["./packages/workbench/ui/shell.ts"]))
            .is_some());
        assert!(dir_table
            .find_conflict("task-b", &s(&["packages/workbench/ui_extra/"]))
            .is_none());
        assert!(dir_table
            .find_conflict("task-b", &s(&["packages/workbench/ui_extra/index.ts"]))
            .is_none());

        // Self-overlap never blocks a task against itself.
        assert!(table
            .find_conflict("task-a", &s(&["packages/workbench/ui/shell.ts"]))
            .is_none());
    }

    #[test]
    fn unscoped_and_wildcard_fallback_never_hold_or_block_isolated_dispatch() {
        let mut table = ScopeHoldTable::default();
        table.record("task-empty", "in_progress", &[]);
        table.record("task-star", "in_progress", &s(&["**", "**/**", "*", "**/*"]));
        assert!(table.find_conflict("task-b", &s(&["packages/swarm/src/lib.rs"])).is_none());

        table.record("task-scoped", "in_progress", &s(&["packages/swarm/src/lib.rs", "**"]));
        assert!(table.find_conflict("task-unscoped", &[]).is_none());
        assert!(table.find_conflict("task-unscoped", &s(&["**"])).is_none());
        assert!(table.find_conflict("task-other", &s(&["packages/tasks/"])).is_none());
        let hit = table
            .find_conflict("task-dup", &s(&["packages/swarm/src/lib.rs"]))
            .expect("explicit scope alongside ** still serializes");
        assert_eq!(hit.holder_task_id, "task-scoped");
    }

    #[test]
    fn conflict_holder_ordering_and_reason_format_are_deterministic() {
        let mut table = ScopeHoldTable::default();
        table.record("task-z", "in_review", &s(&["packages/workbench/ui/"]));
        table.record("task-a", "in_progress", &s(&["packages/workbench/ui/shell.ts"]));

        let exact = table
            .find_conflict("task-c", &s(&["./packages/workbench/ui/shell.ts"]))
            .unwrap();
        assert_eq!(exact.holder_task_id, "task-a");
        let exact_reason = exact.format_reason();
        assert_eq!(
            exact_reason,
            "dispatch.deferred_scope_conflict: waiting on task-a (in_progress) for scope `packages/workbench/ui/shell.ts`"
        );
        assert!(is_scope_conflict_reason(&exact_reason));
        assert!(!is_scope_conflict_reason("supervisor restart recovery; re-queued"));
        assert!(!is_scope_conflict_reason("dispatch.deferred_scope_conflict_other"));

        let diff = table
            .find_conflict("task-c", &s(&["packages/workbench/ui/"]))
            .unwrap();
        assert_eq!(
            diff.format_reason(),
            "dispatch.deferred_scope_conflict: waiting on task-a (in_progress) for scope `packages/workbench/ui` (overlaps `packages/workbench/ui/shell.ts`)"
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

    #[test]
    fn deferred_resume_hold_blocks_only_lower_or_equal_rank_fresh_todo() {
        let mut table = ScopeHoldTable::default();
        let p1_bg = DeferredResumeRank {
            admission: QuotaAdmissionClass::Background,
            priority: 1,
        };
        table.record_deferred_resume("task-paused", "in_progress", &s(&["src/a.rs"]), p1_bg);

        // Other resume candidates (None) and self never conflict with a deferred-resume hold.
        assert!(table.find_conflict_for("task-other-resume", &s(&["src/a.rs"]), None).is_none());
        assert!(table.find_conflict_for("task-paused", &s(&["src/a.rs"]), Some(p1_bg)).is_none());

        // Higher-priority or higher-admission fresh todo candidates bypass the deferred hold.
        let p0_bg = DeferredResumeRank {
            admission: QuotaAdmissionClass::Background,
            priority: 0,
        };
        let p2_interactive = DeferredResumeRank {
            admission: QuotaAdmissionClass::Interactive,
            priority: 2,
        };
        assert!(table.find_conflict_for("task-p0", &s(&["src/a.rs"]), Some(p0_bg)).is_none());
        assert!(table
            .find_conflict_for("task-interactive", &s(&["src/a.rs"]), Some(p2_interactive))
            .is_none());

        // Equal-or-lower rank fresh todo candidates are held deterministically.
        let p2_bg = DeferredResumeRank {
            admission: QuotaAdmissionClass::Background,
            priority: 2,
        };
        let hit_eq = table
            .find_conflict_for("task-p1-todo", &s(&["src/a.rs"]), Some(p1_bg))
            .expect("equal-rank fresh todo should be held");
        assert_eq!(hit_eq.holder_task_id, "task-paused");
        let hit_lo = table
            .find_conflict_for("task-p2-todo", &s(&["src/a.rs"]), Some(p2_bg))
            .expect("lower-rank fresh todo should be held");
        assert_eq!(hit_lo.holder_task_id, "task-paused");

        // Active holds sort ahead of DeferredResume holds even with a later task_id.
        table.record("task-z-active", "in_progress", &s(&["src/a.rs"]));
        let hit_active = table
            .find_conflict_for("task-p2-todo", &s(&["src/a.rs"]), Some(p2_bg))
            .expect("active holder should take precedence");
        assert_eq!(hit_active.holder_task_id, "task-z-active");
    }

    #[test]
    fn normalize_scope_token_canonicalizes_state_and_agent_roots() {
        assert_eq!(normalize_scope_token("state").as_deref(), Some("state/**"));
        assert_eq!(normalize_scope_token("State").as_deref(), Some("state/**"));
        assert_eq!(normalize_scope_token("State/Store").as_deref(), Some("state/store/**"));
        assert_eq!(normalize_scope_token("state/http").as_deref(), Some("state/http/**"));
        assert_eq!(normalize_scope_token("agent").as_deref(), Some("agent/**"));
        assert_eq!(normalize_scope_token("Agent").as_deref(), Some("agent/**"));
        assert_eq!(normalize_scope_token("Agent/Profiles").as_deref(), Some("agent/profiles/**"));
        assert_eq!(normalize_scope_token("agent/ui").as_deref(), Some("agent/ui/**"));
        assert_eq!(normalize_scope_token("agent/src/lib.rs").as_deref(), Some("agent/src/lib.rs"));
        assert_eq!(normalize_scope_token("agent/BUILD").as_deref(), Some("agent/BUILD"));
        assert_eq!(normalize_scope_token("agent/OWNERS").as_deref(), Some("agent/OWNERS"));
        assert_eq!(normalize_scope_token("agent/METADATA").as_deref(), Some("agent/METADATA"));
        assert_eq!(normalize_scope_token("state/README.md").as_deref(), Some("state/README.md"));
    }
}
