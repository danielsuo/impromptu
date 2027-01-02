//! Typed flywheel intake, fail-closed human triage state machine, and Store binding ledger.

use crate::channel::query_all_nodes_by_tag;
use crate::config::{FlywheelConfig, TriageMode};
pub use impromptu_core::state::is_human_principal;
use impromptu_core::state::{
    canonical_caller_principal, is_store_principal, normalize_tags, validate_id, Handle, NodeQuery,
};
use impromptu_core::state::{
    Caller, CommitError, CommitOp, Node, Precondition, StoreBackend, StoreBackendExt, epoch_now_ms, format_state_node_id,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

pub type ScopedFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const FLYWHEEL_BINDING_TAG: &str = "flywheel_binding";
pub const FLYWHEEL_BINDING_PREFIX: &str = "flywheel_binding:";
pub const METHOD_FLYWHEEL_TRIAGE: &str = "flywheel/triage";
pub const EVENT_TRACE_FLYWHEEL_TRIAGE: &str = "trace.flywheel_triage";
/// Effective `triage_status` and `triage:*` tag for a non-terminal `Accepted` binding that does
/// not yet carry a live linked `execution_id` (deferred to intake or failed task creation).
pub const TRIAGE_STATUS_QUEUED_FOR_INTAKE: &str = "queued_for_intake";
/// Default intake reason recorded while a local accepted binding awaits executor task creation.
pub const DEFAULT_INTAKE_REASON_PENDING: &str =
    "awaiting executor intake to create a linked task";
/// Default intake reason recorded while an external-executor accepted binding awaits dispatch.
pub const DEFAULT_INTAKE_REASON_EXTERNAL: &str =
    "awaiting external executor intake to link an execution";
/// Metadata key recording a prior local `execution_id` that vanished (missing or deleted) so
/// background `sync_once` does not silently resurrect a deleted task without operator re-accept.
pub const MISSING_EXECUTION_ID_KEY: &str = "missing_execution_id";
const MAX_CONTAINER_DEPTH: usize = 8;
/// Minimum consecutive clean executed runs of a health suite required before auto-resolving an
/// untriaged `Pending` (or expired `Deferred`) health triage binding (`specs/flywheel.md` `OD-5`).
pub const HEALTH_CLEAN_RUNS_TO_AUTO_RESOLVE: usize = 2;
/// Upper bound on indexed bindings scanned when computing un-clamped triage counts past
/// `FAST_NODES_CLAMP` (500).
pub const MAX_TRIAGE_COUNT_SCAN: usize = 10_000;

/// Canonical 4-bucket triage counts shared across `/api/flywheel/dashboard`,
/// `/api/flywheel/health` (health subset), and `/api/flywheel/triage` (`specs/flywheel.md` §2.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriageCounts {
    /// Awaiting human decision right now (non-terminal `Pending` + expired `Deferred`).
    pub pending: usize,
    /// `Accepted` with a non-terminal execution/task.
    pub fixing: usize,
    /// `Deferred` with future `until_ms > now_ms` (or open-ended `until_ms == None`).
    pub snoozed: usize,
    /// Explicitly `Rejected` by a human reviewer.
    pub dismissed: usize,
}

/// Receipt returned by [`reconcile_clean_health_bindings`] for each auto-resolved binding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthBindingAutoResolution {
    pub binding_id: String,
    pub suite_id: String,
    pub clean_runs: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
    pub note: String,
}

/// Normalized kind of an ingested flywheel work item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceItemKind {
    #[default]
    Feedback,
    Issue,
    PullRequest,
    ChangeList,
    Custom(String),
}

impl SourceItemKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Feedback => "feedback",
            Self::Issue => "issue",
            Self::PullRequest => "pull_request",
            Self::ChangeList => "change_list",
            Self::Custom(s) => s.as_str(),
        }
    }
}

/// Normalized work item yielded by a [`crate::source::FlywheelSource`] adapter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceItem {
    pub source_name: String,
    pub source_item_id: String,
    pub dedup_key: String,
    pub item_kind: SourceItemKind,
    pub author: String,
    pub trusted_author: bool,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_scopes: Vec<String>,
    pub revision_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    #[serde(default = "default_priority")]
    pub priority: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub metadata: Value,
}

fn default_priority() -> i64 {
    2
}

/// Human-in-the-loop triage decision state persisted on a [`FlywheelBinding`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TriageState {
    Pending {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        re_triage_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prior_revision: Option<String>,
    },
    Accepted {
        accepted_by: String,
        accepted_at: i64,
        accepted_revision: String,
    },
    Rejected {
        rejected_by: String,
        rejected_at: i64,
        rejected_revision: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Deferred {
        deferred_by: String,
        deferred_at: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deferred_revision: Option<String>,
    },
}

impl Default for TriageState {
    fn default() -> Self {
        Self::Pending {
            re_triage_reason: None,
            prior_revision: None,
        }
    }
}

impl TriageState {
    pub fn status_str(&self) -> &'static str {
        match self {
            Self::Pending { .. } => "pending",
            Self::Accepted { .. } => "accepted",
            Self::Rejected { .. } => "rejected",
            Self::Deferred { .. } => "deferred",
        }
    }

    pub fn is_accepted_for(&self, current_revision: &str) -> bool {
        matches!(
            self,
            Self::Accepted { accepted_revision, .. } if accepted_revision == current_revision
        )
    }

    pub fn triaged_by(&self) -> Option<&str> {
        match self {
            Self::Pending { .. } => None,
            Self::Accepted { accepted_by, .. } => Some(accepted_by.as_str()),
            Self::Rejected { rejected_by, .. } => Some(rejected_by.as_str()),
            Self::Deferred { deferred_by, .. } => Some(deferred_by.as_str()),
        }
    }

    pub fn triaged_at(&self) -> Option<i64> {
        match self {
            Self::Pending { .. } => None,
            Self::Accepted { accepted_at, .. } => Some(*accepted_at),
            Self::Rejected { rejected_at, .. } => Some(*rejected_at),
            Self::Deferred { deferred_at, .. } => Some(*deferred_at),
        }
    }

    pub fn accepted_revision(&self) -> Option<&str> {
        match self {
            Self::Accepted {
                accepted_revision, ..
            } => Some(accepted_revision.as_str()),
            _ => None,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Rejected { reason, .. } | Self::Deferred { reason, .. } => reason.as_deref(),
            _ => None,
        }
    }

    pub fn re_triage_info(&self) -> (Option<&str>, Option<&str>) {
        match self {
            Self::Pending {
                re_triage_reason,
                prior_revision,
            } => (re_triage_reason.as_deref(), prior_revision.as_deref()),
            _ => (None, None),
        }
    }
}

/// Immutable audit entry recorded whenever a human triages a [`FlywheelBinding`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriageAuditEntry {
    pub action: String,
    pub actor: String,
    pub at_ms: i64,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
}

/// Handle returned by [`crate::executor::FlywheelExecutor::dispatch`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionHandle {
    pub executor_name: String,
    pub execution_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub dispatched_at_ms: i64,
}

/// Normalized execution lifecycle phase across executors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPhase {
    #[default]
    AwaitingTriage,
    Queued,
    InProgress,
    InReview,
    Approved,
    Landed,
    Blocked,
    Cancelled,
}

impl ExecutionPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingTriage => "awaiting_triage",
            Self::Queued => "queued",
            Self::InProgress => "in_progress",
            Self::InReview => "in_review",
            Self::Approved => "approved",
            Self::Landed => "landed",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Landed | Self::Cancelled)
    }
}

/// Public or internal landing proof recorded once an execution lands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LandedArtifact {
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oss_commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oss_commit_url: Option<String>,
    #[serde(default)]
    pub oss_commit_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub landed_at_ms: i64,
}

/// Executor poll response describing current phase and any landed artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionUpdate {
    pub phase: ExecutionPhase,
    pub raw_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_artifact: Option<LandedArtifact>,
    pub updated_at_ms: i64,
}

/// Durable Store binding (`flywheel_binding` tag) linking a source item, triage decision, and execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FlywheelBinding {
    pub binding_id: String,
    pub source_name: String,
    pub source_item_id: String,
    pub dedup_key: String,
    pub item_kind: SourceItemKind,
    pub author: String,
    pub trusted_author: bool,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_scopes: Vec<String>,
    #[serde(default = "default_priority")]
    pub priority: i64,
    pub revision_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    pub triage_state: TriageState,
    /// Canonical shared snooze deadline (positive epoch ms), kept synchronized with
    /// [`TriageState::Deferred::until_ms`] on non-terminal bindings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triage_audit: Vec<TriageAuditEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_url: Option<String>,
    /// Reason or error explaining why a non-terminal accepted binding remains `queued_for_intake`
    /// without a linked `execution_id` (cleared atomically once linked or non-accepted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake_error: Option<String>,
    #[serde(default)]
    pub execution_phase: ExecutionPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reported_phase: Option<ExecutionPhase>,
    pub progress_comment_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_ref: Option<LandedArtifact>,
    #[serde(default)]
    pub landed_reported: bool,
    #[serde(default)]
    pub pending_oss_commit: bool,
    #[serde(default)]
    pub metadata: Value,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl FlywheelBinding {
    pub fn from_source_item(
        item: &SourceItem,
        triage_state: TriageState,
        default_executor: Option<&str>,
        now_ms: i64,
    ) -> Self {
        let binding_id = binding_node_id(&item.source_name, &item.source_item_id);
        let progress_comment_key =
            format!("fw-progress:{}:{}", item.source_name, item.source_item_id);
        let mut binding = Self {
            binding_id,
            source_name: item.source_name.clone(),
            source_item_id: item.source_item_id.clone(),
            dedup_key: item.dedup_key.clone(),
            item_kind: item.item_kind.clone(),
            author: item.author.clone(),
            trusted_author: item.trusted_author,
            title: item.title.clone(),
            body: item.body.clone(),
            url: item.url.clone(),
            labels: item.labels.clone(),
            file_scopes: item.file_scopes.clone(),
            priority: item.priority,
            revision_fingerprint: item.revision_fingerprint.clone(),
            head_sha: item.head_sha.clone(),
            snapshot_id: item.snapshot_id.clone(),
            triage_state,
            snoozed_until_ms: None,
            triage_audit: Vec::new(),
            executor_name: default_executor.map(str::to_string),
            execution_id: None,
            execution_url: None,
            intake_error: None,
            execution_phase: ExecutionPhase::AwaitingTriage,
            last_reported_phase: None,
            progress_comment_key,
            landed_ref: None,
            landed_reported: false,
            pending_oss_commit: false,
            metadata: item.metadata.clone(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        binding.normalize_intake_state(None);
        binding
    }

    /// Returns `true` iff `execution_id` is present and non-blank.
    pub fn has_execution_id(&self) -> bool {
        self.execution_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
    }

    /// Returns `true` iff this binding has been accepted (non-terminal) but does not yet carry a
    /// linked `execution_id`, so it must be surfaced as `queued_for_intake` rather than
    /// `accepted` / `Auto-Fixing`.
    pub fn is_queued_for_intake(&self) -> bool {
        matches!(self.triage_state, TriageState::Accepted { .. })
            && !self.execution_phase.is_terminal()
            && !self.has_execution_id()
    }

    /// Returns the human-readable intake deferral/error reason when `queued_for_intake`.
    pub fn effective_intake_reason(&self) -> Option<&str> {
        if !self.is_queued_for_intake() {
            return None;
        }
        self.intake_error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.metadata
                    .get("intake_error")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or(Some(DEFAULT_INTAKE_REASON_PENDING))
    }

    /// Enforces the `accepted => execution_id != null` intake invariant in place, normalizing
    /// blank `execution_id`s to `None`, populating `intake_error` while `queued_for_intake`, and
    /// clearing stale `intake_error` once linked or no longer awaiting intake.
    pub fn normalize_intake_state(&mut self, default_reason: Option<&str>) -> bool {
        let mut changed = false;
        if self
            .execution_id
            .as_deref()
            .is_some_and(|id| id.trim().is_empty())
        {
            self.execution_id = None;
            changed = true;
        }
        if self.is_queued_for_intake() {
            let has_err = self
                .intake_error
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            if !has_err {
                let reason = self
                    .metadata
                    .get("intake_error")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| default_reason.map(str::trim).filter(|s| !s.is_empty()))
                    .unwrap_or(DEFAULT_INTAKE_REASON_PENDING)
                    .to_string();
                self.intake_error = Some(reason);
                changed = true;
            }
        } else {
            if self.intake_error.take().is_some() {
                changed = true;
            }
            let has_exec = self.has_execution_id();
            if let Some(meta) = self.metadata.as_object_mut() {
                if meta.remove("intake_error").is_some() {
                    changed = true;
                }
                if has_exec && meta.remove(MISSING_EXECUTION_ID_KEY).is_some() {
                    changed = true;
                }
            }
        }
        let want_snooze = match &self.triage_state {
            TriageState::Deferred { until_ms, .. } if !self.execution_phase.is_terminal() => {
                until_ms.filter(|&ts| ts > 0)
            }
            _ => None,
        };
        if self.snoozed_until_ms != want_snooze {
            self.snoozed_until_ms = want_snooze;
            changed = true;
        }
        changed
    }

    pub fn node_tags(&self) -> Vec<String> {
        let triage_tag = if self.execution_phase.is_terminal()
            && (matches!(
                self.triage_state,
                TriageState::Pending { .. } | TriageState::Deferred { .. }
            ) || (matches!(self.triage_state, TriageState::Accepted { .. })
                && !self.has_execution_id()))
        {
            "resolved"
        } else if self.is_queued_for_intake() {
            TRIAGE_STATUS_QUEUED_FOR_INTAKE
        } else {
            self.triage_state.status_str()
        };
        let mut tags = vec![
            FLYWHEEL_BINDING_TAG.to_string(),
            format!("source:{}", self.source_name),
            format!("triage:{triage_tag}"),
            format!("phase:{}", self.execution_phase.as_str()),
        ];
        if let Some(ref exec) = self.executor_name {
            if !exec.trim().is_empty() {
                tags.push(format!("executor:{}", exec.trim()));
            }
        }
        if self.pending_oss_commit {
            tags.push("pending_oss_commit".to_string());
        }
        tags
    }

    pub fn execution_handle(&self) -> Option<ExecutionHandle> {
        let execution_id = self.execution_id.as_ref()?.clone();
        let executor_name = self
            .executor_name
            .clone()
            .unwrap_or_else(|| "impromptu".to_string());
        Some(ExecutionHandle {
            executor_name,
            execution_id,
            url: self.execution_url.clone(),
            dispatched_at_ms: self.created_at_ms,
        })
    }
}

/// Computes a deterministic Store node ID for a `(source_name, source_item_id)` pair.
pub fn binding_node_id(source_name: &str, source_item_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(source_name.trim().as_bytes());
    hasher.update(b"\n");
    hasher.update(source_item_id.trim().as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    format!("{FLYWHEEL_BINDING_PREFIX}{}", &hex[..24])
}

/// Canonical revision fingerprint for text/issue items (`sha256(title + "\n" + body)`).
pub fn issue_revision_fingerprint(title: &str, body: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(title.as_bytes());
    hasher.update(b"\n");
    hasher.update(body.as_bytes());
    format!("sha256:{:x}", hasher.finalize())
}

/// Canonical revision fingerprint for pull requests (`head_sha` + title + body).
pub fn pr_revision_fingerprint(head_sha: Option<&str>, title: &str, body: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"pr\n");
    hasher.update(head_sha.unwrap_or("").trim().as_bytes());
    hasher.update(b"\n");
    hasher.update(title.as_bytes());
    hasher.update(b"\n");
    hasher.update(body.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    match head_sha.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sha) => format!("pr:{sha}:{}", &digest[..16]),
        None => format!("pr:{digest}"),
    }
}

/// Canonical revision fingerprint for change lists (`cl:<num>:snap:<snapshot>`).
pub fn cl_revision_fingerprint(change_id: &str, snapshot: &str) -> String {
    format!("cl:{}:snap:{}", change_id.trim(), snapshot.trim())
}

/// Normalizes an author/principal token (`human:alice` / `Human:Alice` -> `alice`, lowercased).
///
/// Only a single leading `human:` principal scheme is stripped; non-human schemes (`agent:*`,
/// `github:*`, `role:*`, `store:*`) are preserved so they never collide with bare human handles.
pub fn normalize_author(raw: &str) -> String {
    let lowered = raw.trim().to_ascii_lowercase();
    lowered
        .strip_prefix("human:")
        .unwrap_or(lowered.as_str())
        .trim()
        .to_string()
}

/// Returns `true` iff `raw` is a valid non-empty human/external author token for `trusted_authors`
/// (rejecting empty, `human:`, `store`, anonymous placeholders, and `agent:*` / non-human
/// namespaced principals).
pub fn is_valid_trusted_author_entry(raw: &str) -> bool {
    let lowered = raw.trim().to_ascii_lowercase();
    let handle = if let Some(h) = lowered.strip_prefix("human:") {
        h.trim()
    } else if lowered.contains(':') {
        return false;
    } else {
        lowered.as_str()
    };
    !handle.is_empty()
        && !handle.contains(':')
        && !matches!(
            handle,
            impromptu_core::state::STORE_PRINCIPAL | "anonymous" | "unknown"
        )
}

/// Returns `true` iff `author` matches a configured entry in `trusted_authors` after
/// case-insensitive `human:` principal normalization, rejecting empty, `store`, and non-human
/// namespaced principals (`agent:*`, `github:*`, etc.).
pub fn author_matches_trusted(author: &str, trusted_authors: &[String]) -> bool {
    if !is_valid_trusted_author_entry(author) {
        return false;
    }
    let author_norm = normalize_author(author);
    !author_norm.is_empty()
        && trusted_authors
            .iter()
            .any(|t| is_valid_trusted_author_entry(t) && normalize_author(t) == author_norm)
}

/// Fail-closed policy engine evaluating initial triage and revision-change re-triage.
pub struct FlywheelTriage;

impl FlywheelTriage {
    /// Evaluates initial [`TriageState`] for a newly discovered [`SourceItem`].
    pub fn evaluate_initial(mode: &TriageMode, item: &SourceItem, now_ms: i64) -> TriageState {
        match mode {
            TriageMode::Manual => TriageState::Pending {
                re_triage_reason: None,
                prior_revision: None,
            },
            TriageMode::TrustedOwners { trusted_authors } => {
                if item.trusted_author && author_matches_trusted(&item.author, trusted_authors) {
                    let author_norm = normalize_author(&item.author);
                    TriageState::Accepted {
                        accepted_by: format!("policy:trusted_owners:{author_norm}"),
                        accepted_at: now_ms,
                        accepted_revision: item.revision_fingerprint.clone(),
                    }
                } else {
                    TriageState::Pending {
                        re_triage_reason: None,
                        prior_revision: None,
                    }
                }
            }
            TriageMode::Auto => {
                // Fail-closed owner safety on `store_channel` feedback: never auto-accept
                // `agent:*`, `store`, anonymous, spoofed external, or untrusted other-human posts
                // even when `triage = "auto"`.
                let untrusted_feedback = item.item_kind == SourceItemKind::Feedback
                    && (!item.trusted_author || !is_valid_trusted_author_entry(&item.author));
                if untrusted_feedback {
                    TriageState::Pending {
                        re_triage_reason: None,
                        prior_revision: None,
                    }
                } else {
                    TriageState::Accepted {
                        accepted_by: "policy:auto".to_string(),
                        accepted_at: now_ms,
                        accepted_revision: item.revision_fingerprint.clone(),
                    }
                }
            }
        }
    }

    /// Reconciles an existing [`FlywheelBinding`] with an updated [`SourceItem`].
    ///
    /// Returns `true` if the binding mutated and should be committed.
    pub fn reconcile_item_update(
        binding: &mut FlywheelBinding,
        item: &SourceItem,
        mode: &TriageMode,
        now_ms: i64,
    ) -> bool {
        let mut changed = false;
        if binding.author != item.author {
            binding.author = item.author.clone();
            changed = true;
        }
        if binding.trusted_author != item.trusted_author {
            binding.trusted_author = item.trusted_author;
            changed = true;
        }
        if binding.title != item.title {
            binding.title = item.title.clone();
            changed = true;
        }
        if binding.body != item.body {
            binding.body = item.body.clone();
            changed = true;
        }
        if binding.url != item.url {
            binding.url = item.url.clone();
            changed = true;
        }
        if binding.labels != item.labels {
            binding.labels = item.labels.clone();
            changed = true;
        }
        if binding.file_scopes != item.file_scopes {
            binding.file_scopes = item.file_scopes.clone();
            changed = true;
        }
        if binding.head_sha != item.head_sha {
            binding.head_sha = item.head_sha.clone();
            changed = true;
        }
        if binding.snapshot_id != item.snapshot_id {
            binding.snapshot_id = item.snapshot_id.clone();
            changed = true;
        }
        if binding.metadata != item.metadata {
            binding.metadata = item.metadata.clone();
            changed = true;
        }

        let rev_changed = binding.revision_fingerprint != item.revision_fingerprint;
        if rev_changed {
            let prev_rev = binding.revision_fingerprint.clone();
            binding.revision_fingerprint = item.revision_fingerprint.clone();
            changed = true;

            if !binding.execution_phase.is_terminal() {
                // Invalidate any in-flight execution from the superseded revision so
                // `FlywheelPipeline` cancels the stale handle and re-dispatches cleanly
                // once the new revision is accepted.
                let reset_execution = |b: &mut FlywheelBinding| {
                    b.execution_id = None;
                    b.execution_url = None;
                    b.intake_error = None;
                    b.last_reported_phase = None;
                    b.execution_phase = ExecutionPhase::AwaitingTriage;
                    b.landed_ref = None;
                    b.landed_reported = false;
                    b.pending_oss_commit = false;
                    if let Some(meta) = b.metadata.as_object_mut() {
                        meta.remove(MISSING_EXECUTION_ID_KEY);
                    }
                    b.normalize_intake_state(None);
                };
                match mode {
                    TriageMode::Auto
                        if item.item_kind != SourceItemKind::Feedback
                            || (item.trusted_author
                                && is_valid_trusted_author_entry(&item.author)) =>
                    {
                        binding.triage_state = TriageState::Accepted {
                            accepted_by: "policy:auto".to_string(),
                            accepted_at: now_ms,
                            accepted_revision: item.revision_fingerprint.clone(),
                        };
                        reset_execution(binding);
                    }
                    TriageMode::Auto => {
                        if !matches!(binding.triage_state, TriageState::Pending { .. }) {
                            binding.triage_state = TriageState::Pending {
                                re_triage_reason: Some("revision_changed".to_string()),
                                prior_revision: Some(prev_rev),
                            };
                        }
                        reset_execution(binding);
                    }
                    TriageMode::TrustedOwners { trusted_authors }
                        if item.trusted_author
                            && author_matches_trusted(&item.author, trusted_authors) =>
                    {
                        let author_norm = normalize_author(&item.author);
                        binding.triage_state = TriageState::Accepted {
                            accepted_by: format!("policy:trusted_owners:{author_norm}"),
                            accepted_at: now_ms,
                            accepted_revision: item.revision_fingerprint.clone(),
                        };
                        reset_execution(binding);
                    }
                    TriageMode::Manual | TriageMode::TrustedOwners { .. } => {
                        // Force re-triage whenever an item's content/head changes after a
                        // previous triage decision, and clear any superseded execution.
                        if !matches!(binding.triage_state, TriageState::Pending { .. }) {
                            binding.triage_state = TriageState::Pending {
                                re_triage_reason: Some("revision_changed".to_string()),
                                prior_revision: Some(prev_rev),
                            };
                        }
                        reset_execution(binding);
                    }
                }
            }
        } else if let TriageState::Deferred {
            until_ms: Some(until),
            ..
        } = &binding.triage_state
        {
            if now_ms >= *until && !binding.execution_phase.is_terminal() {
                binding.triage_state = TriageState::Pending {
                    re_triage_reason: Some("defer_expired".to_string()),
                    prior_revision: None,
                };
                changed = true;
            }
        } else if matches!(
            binding.triage_state,
            TriageState::Pending {
                re_triage_reason: None,
                prior_revision: None,
            }
        ) && binding.triage_audit.is_empty()
            && binding.execution_id.is_none()
            && !binding.execution_phase.is_terminal()
        {
            if let TriageMode::TrustedOwners { trusted_authors } = mode {
                if item.trusted_author && author_matches_trusted(&item.author, trusted_authors) {
                    let author_norm = normalize_author(&item.author);
                    binding.triage_state = TriageState::Accepted {
                        accepted_by: format!("policy:trusted_owners:{author_norm}"),
                        accepted_at: now_ms,
                        accepted_revision: item.revision_fingerprint.clone(),
                    };
                    changed = true;
                }
            }
        }

        if changed {
            binding.updated_at_ms = now_ms;
        }
        changed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TriageAction {
    List,
    Accept,
    Reject,
    Defer,
    Reopen,
}

impl TriageAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Accept => "accept",
            Self::Reject => "reject",
            Self::Defer => "defer",
            Self::Reopen => "reopen",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TriageReq {
    pub action: TriageAction,
    #[serde(default)]
    pub binding_id: Option<String>,
    #[serde(default)]
    pub source_name: Option<String>,
    #[serde(default)]
    pub source_item_id: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<String>,
    #[serde(default)]
    pub executor: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub until_ms: Option<i64>,
    #[serde(default)]
    pub status_filter: Option<String>,
    #[serde(default)]
    pub caller_principal: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TriageResp {
    pub ok: bool,
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<FlywheelBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<FlywheelBinding>,
}

/// Optional M2.1 mutation extensions for [`handle_triage_rpc_ext`] (`specs/flywheel.md` §§3.1–3.4).
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct TriageMutationOpts {
    #[serde(default)]
    pub priority: Option<i64>,
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub client_op_id: Option<String>,
}

/// Extended RPC input for `flywheel/triage` supporting UI-detailed payloads & store targeting.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TriageRpcInput {
    #[serde(flatten)]
    pub base: TriageReq,
    #[serde(default)]
    pub priority: Option<i64>,
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub client_op_id: Option<String>,
    #[serde(default)]
    pub source_filter: Option<String>,
    #[serde(default)]
    pub detailed: bool,
    #[serde(default)]
    pub store_path: Option<String>,
}

/// Extended RPC output for `flywheel/triage` preserving [`TriageResp`] fields plus optional `ui_payload`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TriageRpcOutput {
    #[serde(flatten)]
    pub base: TriageResp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<crate::control::ProofReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_payload: Option<Value>,
}

/// Extra details returned by [`handle_triage_rpc_ext`] to build a [`crate::control::ProofReceipt`].
#[derive(Clone, Debug)]
pub struct TriageExtOutcome {
    pub resp: TriageResp,
    pub actor: String,
    pub store_seq: u64,
    pub touched_ids: Vec<String>,
    pub cancelled_execution_id: Option<String>,
    pub reopen_external_handle: Option<crate::triage::ExecutionHandle>,
    pub door: crate::control::DoorClass,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TriageRpcError {
    PermissionDenied(String),
    InvalidParams(String),
    NotFound(String),
    Conflict(String),
    Internal(String),
}

impl std::fmt::Display for TriageRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PermissionDenied(m)
            | Self::InvalidParams(m)
            | Self::NotFound(m)
            | Self::Conflict(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

/// Fail-closed principal verification: ONLY human principals (`human:<id>`) may accept, reject, or defer.
pub fn verify_human_triage_caller(
    caller: &Caller,
    is_store_host: bool,
    caller_principal: Option<&str>,
) -> Result<String, TriageRpcError> {
    if !caller.is_human() {
        return Err(TriageRpcError::PermissionDenied(format!(
            "permission denied: principal '{}' is not human; only human principals may triage flywheel items",
            caller.principal
        )));
    }
    if is_store_host {
        let Some(raw) = caller_principal else {
            return Err(TriageRpcError::PermissionDenied(
                "permission denied: store-host triage calls require an explicit 'human:<id>' caller_principal"
                    .to_string(),
            ));
        };
        let trimmed = raw.trim();
        if !is_human_principal(trimmed) {
            return Err(TriageRpcError::PermissionDenied(format!(
                "permission denied: caller_principal '{trimmed}' must be 'human:<id>'"
            )));
        }
        return Ok(trimmed.to_string());
    }
    if let Some(raw) = caller_principal.map(str::trim).filter(|s| !s.is_empty()) {
        if !raw.eq_ignore_ascii_case(&caller.principal) {
            return Err(TriageRpcError::PermissionDenied(format!(
                "permission denied: caller '{}' cannot assert mismatched caller_principal '{raw}'",
                caller.principal
            )));
        }
    }
    Ok(caller.principal.clone())
}

pub fn load_all_bindings(store: &dyn StoreBackend) -> Result<Vec<(Node, FlywheelBinding)>, String> {
    let nodes = query_all_nodes_by_tag(store, FLYWHEEL_BINDING_TAG)?;
    let mut out = Vec::new();
    for node in nodes {
        if node.deleted {
            continue;
        }
        if let Ok(binding) = serde_json::from_value::<FlywheelBinding>(node.body.clone()) {
            out.push((node, binding));
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.1.updated_at_ms));
    Ok(out)
}

pub fn load_binding_node(
    store: &dyn StoreBackend,
    binding_id: &str,
) -> Result<Option<(Node, FlywheelBinding)>, String> {
    let Some(node) = store.node_get(binding_id)? else {
        return Ok(None);
    };
    if node.deleted {
        return Ok(None);
    }
    let binding = serde_json::from_value::<FlywheelBinding>(node.body.clone())
        .map_err(|e| format!("decode flywheel_binding '{binding_id}': {e}"))?;
    Ok(Some((node, binding)))
}

pub fn commit_binding_cas(
    store: &dyn StoreBackend,
    caller: &Caller,
    binding: &FlywheelBinding,
    expected_version: Option<u64>,
    trace_event: Option<(&str, Value)>,
) -> Result<(), String> {
    if is_health_triage_binding(binding) {
        let now_ms = if binding.updated_at_ms > 0 {
            binding.updated_at_ms
        } else {
            epoch_now_ms()
        };
        let (extra, foreign) = if binding.execution_phase.is_terminal() {
            let plan = plan_cancel_open_flywheel_decisions_for_target_except(
                store,
                caller,
                &binding.binding_id,
                None,
                "health finding resolved or no longer pending",
                now_ms,
            )?;
            ((plan.preconditions, plan.ops), plan.foreign_owned)
        } else {
            ((Vec::new(), Vec::new()), Vec::new())
        };
        commit_binding_cas_res(
            store,
            caller,
            binding,
            expected_version,
            trace_event,
            extra,
        )
        .map_err(|e| e.to_string())?;
        if !foreign.is_empty() {
            let store_caller = Caller::store();
            for stale in &foreign {
                let _ = cancel_pending_decision_node(
                    store,
                    &store_caller,
                    stale,
                    "health finding resolved or no longer pending",
                    now_ms,
                )?;
            }
        }
        return Ok(());
    }
    let now_ms = if binding.updated_at_ms > 0 {
        binding.updated_at_ms
    } else {
        epoch_now_ms()
    };
    let is_pending = effective_triage_status(binding, now_ms).0 == "pending";
    let had_prior = expected_version.is_some_and(|v| v > 0)
        || (expected_version.is_none() && store.node_get(&binding.binding_id)?.is_some());
    let mut extra_pre = Vec::new();
    let mut extra_ops = Vec::new();
    let mut pending_decision_id: Option<String> = None;
    let mut emitting_decision = false;
    let cancel_reason = if is_pending {
        "superseded by updated triage binding revision"
    } else {
        "triage binding no longer pending"
    };
    if is_pending {
        let key = binding_decision_key(binding);
        let decision_id = flywheel_decision_node_id("triage", &key);
        if store.node_get(&decision_id)?.is_none() {
            let mut spec = build_triage_decision_spec(store, binding)?;
            if let Ok(valid_bid) = validate_id("binding_id", &binding.binding_id) {
                spec.subject_node_id = Some(valid_bid.to_string());
            }
            let (dec_pre, dec_ops) = build_canonical_flywheel_decision_ops(caller, spec, now_ms)?;
            extra_pre.push(dec_pre);
            extra_ops.extend(dec_ops);
            emitting_decision = true;
        }
        pending_decision_id = Some(decision_id);
    }
    let mut foreign_owned = Vec::new();
    let (cancel_pre, cancel_ops) = if had_prior && (!is_pending || emitting_decision) {
        let plan = plan_cancel_open_flywheel_decisions_for_target_except(
            store,
            caller,
            &binding.binding_id,
            pending_decision_id.as_deref(),
            cancel_reason,
            now_ms,
        )?;
        foreign_owned = plan.foreign_owned;
        (plan.preconditions, plan.ops)
    } else {
        (Vec::new(), Vec::new())
    };
    extra_pre.extend(cancel_pre.clone());
    extra_ops.extend(cancel_ops.clone());
    match commit_binding_cas_res(
        store,
        caller,
        binding,
        expected_version,
        trace_event.clone(),
        (extra_pre, extra_ops),
    ) {
        Ok(_) => {}
        Err(CommitError::PreconditionFailed(_))
            if emitting_decision
                && pending_decision_id
                    .as_deref()
                    .is_some_and(|id| store.node_get(id).ok().flatten().is_some()) =>
        {
            commit_binding_cas_res(
                store,
                caller,
                binding,
                expected_version,
                trace_event,
                (cancel_pre, cancel_ops),
            )
            .map_err(|e| e.to_string())?;
        }
        Err(err) => return Err(err.to_string()),
    }
    // If a non-human, non-store caller (e.g. `agent:flywheel`) updated a binding whose prior
    // flywheel-emitted Decision was created by another principal (such as a human `Reopen`),
    // close the superseded stale Decision via store authority so no duplicate stays open.
    if !foreign_owned.is_empty() {
        let store_caller = Caller::store();
        for stale in &foreign_owned {
            let _ = cancel_or_supersede_pending_decision_node(
                store,
                &store_caller,
                stale,
                pending_decision_id.as_deref(),
                cancel_reason,
                now_ms,
            )?;
        }
    }
    Ok(())
}

fn map_triage_commit_err(err: CommitError) -> TriageRpcError {
    match err {
        CommitError::PreconditionFailed(msg) => TriageRpcError::Conflict(msg),
        CommitError::PermissionDenied(msg) => TriageRpcError::PermissionDenied(msg),
        other => TriageRpcError::Internal(other.to_string()),
    }
}

fn commit_triage_with_decision_cancel(
    store: &dyn StoreBackend,
    caller: &Caller,
    binding: &FlywheelBinding,
    expected_version: u64,
    trace_payload: Value,
    cancel_reason: &str,
    now_ms: i64,
) -> Result<u64, TriageRpcError> {
    let plan = plan_cancel_open_flywheel_decisions_for_target_except(
        store,
        caller,
        &binding.binding_id,
        None,
        cancel_reason,
        now_ms,
    )
    .map_err(TriageRpcError::Internal)?;
    commit_binding_cas_res(
        store,
        caller,
        binding,
        Some(expected_version),
        Some((EVENT_TRACE_FLYWHEEL_TRIAGE, trace_payload)),
        (plan.preconditions, plan.ops),
    )
    .map(|(seq, _)| seq)
    .map_err(map_triage_commit_err)
}

fn commit_binding_cas_res(
    store: &dyn StoreBackend,
    caller: &Caller,
    binding: &FlywheelBinding,
    expected_version: Option<u64>,
    trace_event: Option<(&str, Value)>,
    extra: (Vec<Precondition>, Vec<CommitOp>),
) -> Result<(u64, u64), CommitError> {
    let mut normalized = binding.clone();
    normalized.normalize_intake_state(None);
    if normalized.item_kind == SourceItemKind::Feedback
        && !normalized.execution_phase.is_terminal()
        && is_local_store_executor(None, normalized.executor_name.as_deref())
    {
        if let Some(tid) = normalized
            .execution_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        {
            if let Ok(Some(container_id)) = resolve_parent_outcome_container(store, &tid) {
                if container_id != tid {
                    attach_binding_to_container(&mut normalized, &tid, container_id);
                }
            }
        }
    }
    let body = serde_json::to_value(&normalized).map_err(|e| {
        CommitError::Validation(format!(
            "serialize flywheel_binding '{}': {e}",
            normalized.binding_id
        ))
    })?;
    let mut ops = vec![CommitOp::PutNode {
        id: Some(normalized.binding_id.clone()),
        tags: normalized.node_tags(),
        owner: caller.principal.clone(),
        body,
    }];
    if let Some((kind, payload)) = trace_event {
        ops.push(CommitOp::EmitEvent {
            kind: kind.to_string(),
            actor: caller.principal.clone(),
            target: binding.binding_id.clone(),
            payload,
        });
    }
    let mut preconditions: Vec<Precondition> = expected_version
        .into_iter()
        .map(|expected| Precondition::NodeVersion {
            id: binding.binding_id.clone(),
            expected,
        })
        .collect();
    preconditions.extend(extra.0);
    ops.extend(extra.1);
    store.commit_as(caller, &preconditions, &ops).map(|res| {
        let version = res
            .nodes
            .iter()
            .find(|n| n.id == binding.binding_id)
            .map_or(2, |n| n.version);
        (res.head_seq, version)
    })
}

/// Applies a [`TriageReq`] against Store bindings with human authorization + CAS revision check.
pub fn handle_triage_rpc(
    store: &dyn StoreBackend,
    caller: &Caller,
    is_store_host: bool,
    config: &FlywheelConfig,
    req: &TriageReq,
) -> Result<TriageResp, TriageRpcError> {
    handle_triage_rpc_ext(
        store,
        caller,
        is_store_host,
        config,
        req,
        &TriageMutationOpts::default(),
    )
    .map(|o| o.resp)
}

pub(crate) fn executor_is_external(config: &FlywheelConfig, exec_id: Option<&str>) -> bool {
    let Some(id) = exec_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    config
        .executors
        .iter()
        .find(|e| e.id.trim().eq_ignore_ascii_case(id))
        .is_some_and(|e| e.effective_kind().eq_ignore_ascii_case("external"))
}

/// Returns `true` iff `exec_id` executes against the local Store (so a non-empty `execution_id`
/// must resolve to a live Store task node rather than an off-Store external identifier).
pub fn is_local_store_executor(config: Option<&FlywheelConfig>, exec_id: Option<&str>) -> bool {
    let Some(id) = exec_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    if let Some(cfg) = config {
        if let Some(cfg_exec) = cfg
            .executors
            .iter()
            .find(|e| e.id.trim().eq_ignore_ascii_case(id))
        {
            return cfg_exec
                .effective_kind()
                .eq_ignore_ascii_case(crate::config::DEFAULT_IMPROMPTU_EXECUTOR_ID);
        }
    }
    id.eq_ignore_ascii_case(crate::config::DEFAULT_IMPROMPTU_EXECUTOR_ID)
}

fn validate_triage_priority(raw: Option<i64>) -> Result<Option<i64>, TriageRpcError> {
    let Some(p) = raw else {
        return Ok(None);
    };
    if !(0..=4).contains(&p) {
        return Err(TriageRpcError::InvalidParams(format!(
            "priority must be within 0..=4 (got {p})"
        )));
    }
    Ok(Some(p))
}

fn is_store_task_unclaimed(store: &dyn StoreBackend, task: &Node) -> bool {
    let status = task
        .tags
        .iter()
        .find_map(|t| t.strip_prefix("status:"))
        .or_else(|| task.body.get("status").and_then(Value::as_str))
        .unwrap_or("todo")
        .trim()
        .to_ascii_lowercase();
    if !matches!(status.as_str(), "todo" | "queued" | "cancelled" | "canceled") {
        return false;
    }
    let has_owner = task
        .body
        .get("owner")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_worker = task
        .body
        .get("dispatched_worker")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_submitted = task
        .body
        .get("submitted_cl")
        .and_then(Value::as_u64)
        .is_some_and(|cl| cl > 0);
    let has_lock = store
        .node_get(&format!("lock:{}", task.id))
        .ok()
        .flatten()
        .is_some_and(|l| !l.deleted);
    !has_owner && !has_worker && !has_submitted && !has_lock
}

/// Applies a [`TriageReq`] with M2.1 options (`priority`, `expected_version`, `note`,
/// `client_op_id`, `TriageAction::Reopen`) and returns [`TriageExtOutcome`] for receipt building.
pub fn handle_triage_rpc_ext(
    store: &dyn StoreBackend,
    caller: &Caller,
    is_store_host: bool,
    config: &FlywheelConfig,
    req: &TriageReq,
    opts: &TriageMutationOpts,
) -> Result<TriageExtOutcome, TriageRpcError> {
    if req.action == TriageAction::List {
        let all = load_all_bindings(store).map_err(TriageRpcError::Internal)?;
        let filter = req
            .status_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(str::to_ascii_lowercase);
        let src_filter = req
            .source_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let id_filter = req
            .binding_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let now_list_ms = epoch_now_ms();
        let all_bindings: Vec<FlywheelBinding> = all.into_iter().map(|(_, b)| b).collect();
        let terminal_ids = if filter.as_deref() == Some("fixing") {
            inspect_binding_executions(store, &all_bindings, Some(config)).terminal_or_missing
        } else {
            std::collections::HashSet::new()
        };
        let bindings = all_bindings
            .into_iter()
            .filter(|b| {
                let status_ok = filter.as_deref().is_none_or(|f| match f {
                    "fixing" => is_binding_fixing(b, &terminal_ids),
                    "snoozed" => effective_triage_status(b, now_list_ms).0 == "deferred",
                    "dismissed" => effective_triage_status(b, now_list_ms).0 == "rejected",
                    other => effective_triage_status(b, now_list_ms).0 == other,
                });
                let source_ok = src_filter.is_none_or(|s| {
                    if s.eq_ignore_ascii_case("health") {
                        b.source_name.eq_ignore_ascii_case("health")
                            || b.source_name.starts_with("health:")
                    } else if s.eq_ignore_ascii_case("self") {
                        b.source_name.eq_ignore_ascii_case("self")
                            || b.source_name.eq_ignore_ascii_case("health")
                            || b.source_name
                                .eq_ignore_ascii_case(crate::shift_left::SHIFT_LEFT_SOURCE_NAME)
                            || b.source_name.starts_with("health:")
                    } else if s.eq_ignore_ascii_case(crate::config::SOURCE_KIND_FEATURE_MAP) {
                        b.source_name
                            .eq_ignore_ascii_case(crate::config::SOURCE_KIND_FEATURE_MAP)
                            || crate::feature_map::is_feature_map_binding(b)
                    } else {
                        b.source_name == s
                    }
                });
                status_ok && source_ok && id_filter.is_none_or(|id| b.binding_id == id)
            })
            .collect();
        return Ok(TriageExtOutcome {
            resp: TriageResp {
                ok: true,
                changed: false,
                binding: None,
                bindings,
            },
            actor: caller.principal.clone(),
            store_seq: store.head_seq().unwrap_or(0),
            touched_ids: Vec::new(),
            cancelled_execution_id: None,
            reopen_external_handle: None,
            door: crate::control::DoorClass::Read,
        });
    }

    if opts.priority.is_some() && req.action != TriageAction::Accept {
        return Err(TriageRpcError::InvalidParams(
            "priority is only valid for triage action 'accept'".to_string(),
        ));
    }
    let validated_priority = validate_triage_priority(opts.priority)?;

    let actor = verify_human_triage_caller(caller, is_store_host, req.caller_principal.as_deref())?;
    let commit_caller = if is_store_host {
        Caller::from_external(&actor).map_err(TriageRpcError::PermissionDenied)?
    } else {
        caller.clone()
    };
    let binding_id = resolve_target_binding_id(req)?;
    let Some((node, mut binding)) =
        load_binding_node(store, &binding_id).map_err(TriageRpcError::Internal)?
    else {
        return Err(TriageRpcError::NotFound(format!(
            "flywheel binding '{binding_id}' not found"
        )));
    };
    if let Some(expected_ver) = opts.expected_version {
        if node.version != expected_ver {
            return Err(TriageRpcError::Conflict(format!(
                "stale version for '{}': expected {expected_ver}, current {}",
                binding.binding_id, node.version
            )));
        }
    }
    let audit_note = opts
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| req.reason.clone());

    let now_ms = epoch_now_ms();
    match req.action {
        TriageAction::Accept => {
            let expected = req
                .expected_revision
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TriageRpcError::InvalidParams(
                        "accept requires 'expected_revision' matching the item's revision_fingerprint"
                            .to_string(),
                    )
                })?;
            if expected != binding.revision_fingerprint {
                return Err(TriageRpcError::Conflict(format!(
                    "stale revision_fingerprint for '{}': expected '{}', current '{}'",
                    binding.binding_id, expected, binding.revision_fingerprint
                )));
            }
            if binding.execution_phase.is_terminal()
                && matches!(
                    binding.triage_state,
                    TriageState::Pending { .. } | TriageState::Deferred { .. }
                )
            {
                return Err(TriageRpcError::Conflict(format!(
                    "binding '{}' is already {} and no longer awaiting triage",
                    binding.binding_id,
                    binding.execution_phase.as_str()
                )));
            }
            let requested_exec = if let Some(ref exec) = req.executor {
                let exec_trimmed = exec.trim();
                if exec_trimmed.is_empty() {
                    return Err(TriageRpcError::InvalidParams(
                        "executor must not be empty".to_string(),
                    ));
                }
                let matched_id = if let Some(cfg_exec) = config
                    .executors
                    .iter()
                    .find(|e| e.enabled && e.id.trim().eq_ignore_ascii_case(exec_trimmed))
                {
                    cfg_exec.id.trim().to_string()
                } else if exec_trimmed.eq_ignore_ascii_case("impromptu")
                    && !config
                        .executors
                        .iter()
                        .any(|e| !e.enabled && e.id.trim().eq_ignore_ascii_case("impromptu"))
                {
                    "impromptu".to_string()
                } else {
                    return Err(TriageRpcError::InvalidParams(format!(
                        "unknown or disabled flywheel executor '{exec_trimmed}'"
                    )));
                };
                Some(matched_id)
            } else {
                None
            };
            let already_same = binding.triage_state.is_accepted_for(expected)
                && binding.metadata.get(MISSING_EXECUTION_ID_KEY).is_none()
                && validated_priority.is_none_or(|p| binding.priority == p)
                && requested_exec.as_deref().is_none_or(|e| {
                    binding
                        .executor_name
                        .as_deref()
                        .is_some_and(|cur| cur.eq_ignore_ascii_case(e))
                });
            let eff_exec = requested_exec
                .as_deref()
                .or(binding.executor_name.as_deref());
            let door = if executor_is_external(config, eff_exec) {
                crate::control::DoorClass::OneWay
            } else {
                crate::control::DoorClass::TwoWay
            };
            if already_same {
                return Ok(TriageExtOutcome {
                    resp: TriageResp {
                        ok: true,
                        changed: false,
                        binding: Some(binding),
                        bindings: Vec::new(),
                    },
                    actor,
                    store_seq: store.head_seq().unwrap_or(0),
                    touched_ids: Vec::new(),
                    cancelled_execution_id: None,
                    reopen_external_handle: None,
                    door,
                });
            }
            if let Some(exec_id) = requested_exec {
                if binding.execution_id.is_none() {
                    binding.executor_name = Some(exec_id);
                }
            }
            if let Some(prio) = validated_priority {
                binding.priority = prio;
                if let Some(meta) = binding.metadata.as_object_mut() {
                    meta.insert("priority".into(), json!(prio));
                }
            }
            let was_cancelled = binding.execution_phase == ExecutionPhase::Cancelled;
            if was_cancelled {
                binding.execution_phase = ExecutionPhase::AwaitingTriage;
                binding.last_reported_phase = None;
                binding.execution_id = None;
            }
            if let Some(meta) = binding.metadata.as_object_mut() {
                meta.remove(MISSING_EXECUTION_ID_KEY);
            }
            binding.triage_state = TriageState::Accepted {
                accepted_by: actor.clone(),
                accepted_at: now_ms,
                accepted_revision: binding.revision_fingerprint.clone(),
            };
            let intake_default = if executor_is_external(config, binding.executor_name.as_deref()) {
                DEFAULT_INTAKE_REASON_EXTERNAL
            } else {
                DEFAULT_INTAKE_REASON_PENDING
            };
            binding.intake_error = None;
            binding.normalize_intake_state(Some(intake_default));
            binding.triage_audit.push(TriageAuditEntry {
                action: "accept".to_string(),
                actor: actor.clone(),
                at_ms: now_ms,
                revision: binding.revision_fingerprint.clone(),
                executor: binding.executor_name.clone(),
                note: audit_note,
                until_ms: None,
            });
            binding.updated_at_ms = now_ms;
            let store_seq = commit_triage_with_decision_cancel(
                store,
                &commit_caller,
                &binding,
                node.version,
                json!({
                    "action": "accept",
                    "door": door.as_str(),
                    "actor": actor,
                    "source_name": binding.source_name,
                    "source_item_id": binding.source_item_id,
                    "revision_fingerprint": binding.revision_fingerprint,
                    "executor": binding.executor_name,
                    "priority": binding.priority,
                    "op_id": opts.client_op_id,
                }),
                "triage binding accepted",
                now_ms,
            )?;
            let bid = binding.binding_id.clone();
            Ok(TriageExtOutcome {
                resp: TriageResp {
                    ok: true,
                    changed: true,
                    binding: Some(binding),
                    bindings: Vec::new(),
                },
                actor,
                store_seq,
                touched_ids: vec![bid],
                cancelled_execution_id: None,
                reopen_external_handle: None,
                door,
            })
        }
        TriageAction::Reject => {
            if let Some(expected) = req
                .expected_revision
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if expected != binding.revision_fingerprint {
                    return Err(TriageRpcError::Conflict(format!(
                        "stale revision_fingerprint for '{}': expected '{}', current '{}'",
                        binding.binding_id, expected, binding.revision_fingerprint
                    )));
                }
            }
            let door = if binding.execution_id.is_some()
                && executor_is_external(config, binding.executor_name.as_deref())
            {
                crate::control::DoorClass::OneWay
            } else {
                crate::control::DoorClass::TwoWay
            };
            binding.triage_state = TriageState::Rejected {
                rejected_by: actor.clone(),
                rejected_at: now_ms,
                rejected_revision: binding.revision_fingerprint.clone(),
                reason: req.reason.clone(),
            };
            binding.triage_audit.push(TriageAuditEntry {
                action: "reject".to_string(),
                actor: actor.clone(),
                at_ms: now_ms,
                revision: binding.revision_fingerprint.clone(),
                executor: binding.executor_name.clone(),
                note: audit_note.clone(),
                until_ms: None,
            });
            if !binding.execution_phase.is_terminal() {
                binding.execution_phase = ExecutionPhase::Cancelled;
            }
            binding.normalize_intake_state(None);
            binding.updated_at_ms = now_ms;
            let store_seq = commit_triage_with_decision_cancel(
                store,
                &commit_caller,
                &binding,
                node.version,
                json!({
                    "action": "reject",
                    "door": door.as_str(),
                    "actor": actor,
                    "source_name": binding.source_name,
                    "source_item_id": binding.source_item_id,
                    "revision_fingerprint": binding.revision_fingerprint,
                    "reason": req.reason,
                    "note": opts.note,
                    "op_id": opts.client_op_id,
                }),
                "triage binding rejected",
                now_ms,
            )?;
            let bid = binding.binding_id.clone();
            Ok(TriageExtOutcome {
                resp: TriageResp {
                    ok: true,
                    changed: true,
                    binding: Some(binding),
                    bindings: Vec::new(),
                },
                actor,
                store_seq,
                touched_ids: vec![bid],
                cancelled_execution_id: None,
                reopen_external_handle: None,
                door,
            })
        }
        TriageAction::Defer => {
            if let Some(expected) = req
                .expected_revision
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if expected != binding.revision_fingerprint {
                    return Err(TriageRpcError::Conflict(format!(
                        "stale revision_fingerprint for '{}': expected '{}', current '{}'",
                        binding.binding_id, expected, binding.revision_fingerprint
                    )));
                }
            }
            if let Some(ts) = req.until_ms {
                if ts <= 0 {
                    return Err(TriageRpcError::InvalidParams(format!(
                        "defer until_ms must be positive, got {ts}"
                    )));
                }
                if now_ms > 0 {
                    let max_ts = now_ms.saturating_add(MAX_FLYWHEEL_SNOOZE_HORIZON_MS);
                    if ts > max_ts {
                        return Err(TriageRpcError::InvalidParams(format!(
                            "defer until_ms {ts} exceeds maximum 365-day horizon ({max_ts})"
                        )));
                    }
                }
            }
            binding.triage_state = TriageState::Deferred {
                deferred_by: actor.clone(),
                deferred_at: now_ms,
                until_ms: req.until_ms,
                reason: req.reason.clone(),
                deferred_revision: Some(binding.revision_fingerprint.clone()),
            };
            binding.triage_audit.push(TriageAuditEntry {
                action: "defer".to_string(),
                actor: actor.clone(),
                at_ms: now_ms,
                revision: binding.revision_fingerprint.clone(),
                executor: binding.executor_name.clone(),
                note: audit_note,
                until_ms: req.until_ms,
            });
            binding.normalize_intake_state(None);
            binding.updated_at_ms = now_ms;
            let store_seq = commit_triage_with_decision_cancel(
                store,
                &commit_caller,
                &binding,
                node.version,
                json!({
                    "action": "defer",
                    "door": crate::control::DoorClass::TwoWay.as_str(),
                    "actor": actor,
                    "source_name": binding.source_name,
                    "source_item_id": binding.source_item_id,
                    "until_ms": req.until_ms,
                    "reason": req.reason,
                    "op_id": opts.client_op_id,
                }),
                "triage binding deferred",
                now_ms,
            )?;
            let bid = binding.binding_id.clone();
            Ok(TriageExtOutcome {
                resp: TriageResp {
                    ok: true,
                    changed: true,
                    binding: Some(binding),
                    bindings: Vec::new(),
                },
                actor,
                store_seq,
                touched_ids: vec![bid],
                cancelled_execution_id: None,
                reopen_external_handle: None,
                door: crate::control::DoorClass::TwoWay,
            })
        }
        TriageAction::Reopen => {
            let expected = req
                .expected_revision
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TriageRpcError::InvalidParams(
                        "reopen requires 'expected_revision' matching the item's revision_fingerprint"
                            .to_string(),
                    )
                })?;
            if expected != binding.revision_fingerprint {
                return Err(TriageRpcError::Conflict(format!(
                    "stale revision_fingerprint for '{}': expected '{}', current '{}'",
                    binding.binding_id, expected, binding.revision_fingerprint
                )));
            }
            if matches!(binding.triage_state, TriageState::Pending { .. })
                && !binding.execution_phase.is_terminal()
            {
                return Ok(TriageExtOutcome {
                    resp: TriageResp {
                        ok: true,
                        changed: false,
                        binding: Some(binding),
                        bindings: Vec::new(),
                    },
                    actor,
                    store_seq: store.head_seq().unwrap_or(0),
                    touched_ids: Vec::new(),
                    cancelled_execution_id: None,
                    reopen_external_handle: None,
                    door: crate::control::DoorClass::TwoWay,
                });
            }
            let is_auto_resolved =
                binding.metadata.get("health_resolved") == Some(&Value::Bool(true))
                    || binding
                        .metadata
                        .get(crate::feature_map::META_FEATURE_MAP_RESOLVED)
                        == Some(&Value::Bool(true));
            if binding.execution_phase == ExecutionPhase::Landed && !is_auto_resolved {
                return Err(TriageRpcError::Conflict(format!(
                    "binding '{}' has already landed and cannot be reopened",
                    binding.binding_id
                )));
            }

            let mut preconds = vec![Precondition::NodeVersion {
                id: binding.binding_id.clone(),
                expected: node.version,
            }];
            let mut extra_ops: Vec<CommitOp> = Vec::new();
            let mut touched = vec![binding.binding_id.clone()];
            let mut cancelled_execution_id: Option<String> = None;
            let mut reopen_external_handle: Option<ExecutionHandle> = None;

            if matches!(binding.triage_state, TriageState::Accepted { .. }) {
                if let Some(exec_id) = binding.execution_id.clone() {
                    if let Some(task_node) = store
                        .node_get(&exec_id)
                        .map_err(TriageRpcError::Internal)?
                        .filter(|n| !n.deleted)
                    {
                        if !is_store_task_unclaimed(store, &task_node) {
                            return Err(TriageRpcError::Conflict(format!(
                                "cannot reopen accepted binding '{}': execution '{exec_id}' is already claimed or in progress",
                                binding.binding_id
                            )));
                        }
                        let mut task_tags: Vec<String> = task_node
                            .tags
                            .iter()
                            .filter(|t| !t.starts_with("status:"))
                            .cloned()
                            .collect();
                        task_tags.push("status:cancelled".to_string());
                        let mut task_body = task_node.body.clone();
                        if let Some(obj) = task_body.as_object_mut() {
                            obj.insert(
                                "status".into(),
                                Value::String("cancelled".to_string()),
                            );
                            obj.insert(
                                "resolution".into(),
                                Value::String("cancelled".to_string()),
                            );
                            obj.insert(
                                "cancel_reason".into(),
                                Value::String(
                                    req.reason
                                        .as_deref()
                                        .unwrap_or("reopened to pending triage")
                                        .to_string(),
                                ),
                            );
                            obj.insert("updated_at_ms".into(), json!(now_ms));
                        }
                        preconds.push(Precondition::NodeVersion {
                            id: task_node.id.clone(),
                            expected: task_node.version,
                        });
                        extra_ops.push(CommitOp::PutNode {
                            id: Some(task_node.id.clone()),
                            tags: task_tags,
                            owner: crate::channel::preserved_update_owner(
                                &task_node.owner,
                                &caller.principal,
                            ),
                            body: task_body,
                        });
                        touched.push(task_node.id.clone());
                        cancelled_execution_id = Some(task_node.id);
                    } else if matches!(
                        binding.execution_phase,
                        ExecutionPhase::AwaitingTriage
                            | ExecutionPhase::Queued
                            | ExecutionPhase::Cancelled
                    ) {
                        if executor_is_external(config, binding.executor_name.as_deref()) {
                            return Err(TriageRpcError::Conflict(format!(
                                "cannot reopen accepted binding '{}': external execution '{exec_id}' was already dispatched",
                                binding.binding_id
                            )));
                        }
                        reopen_external_handle = binding.execution_handle();
                        cancelled_execution_id = Some(exec_id);
                    } else {
                        return Err(TriageRpcError::Conflict(format!(
                            "cannot reopen accepted binding '{}': execution '{exec_id}' is in phase '{}'",
                            binding.binding_id,
                            binding.execution_phase.as_str()
                        )));
                    }
                }
            }

            let prev_state = match &binding.triage_state {
                TriageState::Pending { .. } => "pending",
                TriageState::Accepted { .. } => "accepted",
                TriageState::Rejected { .. } => "rejected",
                TriageState::Deferred { .. } => "deferred",
            };
            binding.triage_state = TriageState::Pending {
                re_triage_reason: req.reason.clone(),
                prior_revision: None,
            };
            binding.execution_id = None;
            binding.execution_url = None;
            binding.intake_error = None;
            binding.execution_phase = ExecutionPhase::AwaitingTriage;
            binding.last_reported_phase = None;
            binding.landed_reported = false;
            if let Some(meta) = binding.metadata.as_object_mut() {
                meta.remove("health_resolved");
                meta.remove(crate::feature_map::META_FEATURE_MAP_RESOLVED);
                meta.remove("auto_resolve_reason");
                meta.remove("resolved_at_ms");
                meta.remove("resolved_rev");
                meta.remove("resolved_by_trigger");
                meta.remove("intake_error");
                meta.remove(MISSING_EXECUTION_ID_KEY);
            }
            binding.triage_audit.push(TriageAuditEntry {
                action: "reopen".to_string(),
                actor: actor.clone(),
                at_ms: now_ms,
                revision: binding.revision_fingerprint.clone(),
                executor: None,
                note: audit_note,
                until_ms: None,
            });
            binding.normalize_intake_state(None);
            binding.updated_at_ms = now_ms;

            let body = serde_json::to_value(&binding).map_err(|e| {
                TriageRpcError::Internal(format!(
                    "serialize flywheel_binding '{}': {e}",
                    binding.binding_id
                ))
            })?;
            let mut ops = vec![CommitOp::PutNode {
                id: Some(binding.binding_id.clone()),
                tags: binding.node_tags(),
                owner: commit_caller.principal.clone(),
                body,
            }];
            ops.extend(extra_ops);
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_TRACE_FLYWHEEL_TRIAGE.to_string(),
                actor: commit_caller.principal.clone(),
                target: binding.binding_id.clone(),
                payload: json!({
                    "action": "reopen",
                    "prev_state": prev_state,
                    "door": crate::control::DoorClass::TwoWay.as_str(),
                    "actor": actor,
                    "source_name": binding.source_name,
                    "source_item_id": binding.source_item_id,
                    "revision_fingerprint": binding.revision_fingerprint,
                    "cancelled_execution_id": cancelled_execution_id,
                    "reason": req.reason,
                    "op_id": opts.client_op_id,
                }),
            });
            let mut reopen_decision_id: Option<String> = None;
            if !is_health_triage_binding(&binding) {
                let spec = build_triage_decision_spec(store, &binding)
                    .map_err(TriageRpcError::Internal)?;
                let did = spec.decision_id.clone();
                if store
                    .node_get(&did)
                    .map_err(TriageRpcError::Internal)?
                    .is_none()
                {
                    let (dec_pre, dec_ops) =
                        build_canonical_flywheel_decision_ops(&commit_caller, spec, now_ms)
                            .map_err(TriageRpcError::Internal)?;
                    preconds.push(dec_pre);
                    ops.extend(dec_ops);
                }
                reopen_decision_id = Some(did);
            }
            let cancel_plan = plan_cancel_open_flywheel_decisions_for_target_except(
                store,
                &commit_caller,
                &binding.binding_id,
                reopen_decision_id.as_deref(),
                "superseded by reopened triage binding",
                now_ms,
            )
            .map_err(TriageRpcError::Internal)?;
            preconds.extend(cancel_plan.preconditions);
            ops.extend(cancel_plan.ops);
            let committed = store
                .commit_as(&commit_caller, &preconds, &ops)
                .map_err(map_triage_commit_err)?;
            if is_health_triage_binding(&binding) && config.health.enabled {
                let suite_id = binding.source_name.strip_prefix("health:").unwrap_or("");
                let is_active_triage = config.health.suites.iter().any(|s| {
                    s.enabled
                        && s.gate == crate::config::HealthGateMode::Triage
                        && s.id == suite_id
                });
                if is_active_triage {
                    if let Err(e) = crate::health_findings::route_health_finding_with_sla(
                        store,
                        &commit_caller,
                        &binding,
                        now_ms,
                    ) {
                        eprintln!(
                            "[flywheel.triage] reopen health lead-alert error for '{}': {e}",
                            binding.binding_id
                        );
                    }
                }
            }
            Ok(TriageExtOutcome {
                resp: TriageResp {
                    ok: true,
                    changed: true,
                    binding: Some(binding),
                    bindings: Vec::new(),
                },
                actor,
                store_seq: committed.head_seq,
                touched_ids: touched,
                cancelled_execution_id,
                reopen_external_handle,
                door: crate::control::DoorClass::TwoWay,
            })
        }
        TriageAction::List => unreachable!(),
    }
}

fn resolve_target_binding_id(req: &TriageReq) -> Result<String, TriageRpcError> {
    if let Some(id) = req
        .binding_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(id.to_string());
    }
    if let (Some(src), Some(item)) = (
        req.source_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        req.source_item_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        return Ok(binding_node_id(src, item));
    }
    Err(TriageRpcError::InvalidParams(
        "triage action requires 'binding_id' or both 'source_name' and 'source_item_id'"
            .to_string(),
    ))
}

const MAX_TRIAGE_BODY_PREVIEW: usize = 360;

pub(crate) fn title_case_token(raw: &str) -> String {
    raw.split(['_', '-', ' '])
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => {
                    format!(
                        "{}{}",
                        first.to_uppercase(),
                        chars.as_str().to_ascii_lowercase()
                    )
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Rejects any non-`https://` URL, credentialed authority, whitespace, or control chars.
pub fn sanitize_https_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let rest = trimmed.strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.contains('@') {
        return None;
    }
    Some(trimmed.to_string())
}

fn sanitize_execution_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.starts_with("/?view=")
        && !trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Some(trimmed.to_string());
    }
    sanitize_https_url(Some(trimmed))
}

pub fn effective_triage_status(binding: &FlywheelBinding, now_ms: i64) -> (&'static str, Option<String>) {
    match &binding.triage_state {
        TriageState::Pending { .. } | TriageState::Deferred { .. }
            if binding.execution_phase.is_terminal() =>
        {
            ("resolved", None)
        }
        TriageState::Pending {
            re_triage_reason, ..
        } => ("pending", re_triage_reason.clone()),
        TriageState::Accepted { .. } if !binding.has_execution_id() => {
            if binding.execution_phase.is_terminal() {
                ("resolved", None)
            } else {
                (TRIAGE_STATUS_QUEUED_FOR_INTAKE, None)
            }
        }
        TriageState::Accepted { .. } => ("accepted", None),
        TriageState::Rejected { .. } => ("rejected", None),
        TriageState::Deferred {
            until_ms: Some(until),
            ..
        } if now_ms >= *until => ("pending", Some("defer_expired".to_string())),
        TriageState::Deferred { .. } => ("deferred", None),
    }
}

fn classify_triage_kind(binding: &FlywheelBinding) -> (&'static str, &'static str) {
    let src_lc = binding.source_name.to_ascii_lowercase();
    match &binding.item_kind {
        SourceItemKind::PullRequest => ("github_pr", "GitHub PR"),
        SourceItemKind::Issue => ("github_issue", "GitHub Issue"),
        SourceItemKind::ChangeList => ("inbound_cl", "Inbound CL"),
        SourceItemKind::Custom(raw) if raw.eq_ignore_ascii_case("health_finding") => {
            ("health_finding", "Health check")
        }
        SourceItemKind::Custom(raw) if raw.eq_ignore_ascii_case("shift_left_ratchet") => {
            ("shift_left", "Recurring defect")
        }
        SourceItemKind::Custom(raw)
            if raw.eq_ignore_ascii_case(crate::feature_map::FEATURE_MAP_ITEM_KIND) =>
        {
            ("feature_map", "Feature map")
        }
        SourceItemKind::Custom(raw) if raw.eq_ignore_ascii_case("media") => ("media", "Media"),
        SourceItemKind::Feedback => {
            if src_lc.contains("media") {
                ("media", "Media")
            } else if src_lc.contains("github") {
                ("github_issue", "GitHub Issue")
            } else {
                ("channel", "Channel")
            }
        }
        SourceItemKind::Custom(_) => {
            if src_lc.contains("media") {
                ("media", "Media")
            } else {
                ("channel", "Channel")
            }
        }
    }
}

fn body_preview_snippet(body: &str) -> String {
    let mut out = String::with_capacity(body.len().min(MAX_TRIAGE_BODY_PREVIEW + 4));
    let mut count = 0usize;
    let mut truncated = false;
    'words: for word in body.split_whitespace() {
        if !out.is_empty() {
            if count >= MAX_TRIAGE_BODY_PREVIEW {
                truncated = true;
                break;
            }
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count >= MAX_TRIAGE_BODY_PREVIEW {
                truncated = true;
                break 'words;
            }
            out.push(ch);
            count += 1;
        }
    }
    if truncated {
        out.push('…');
    }
    out
}

pub(crate) fn build_source_label_map(config: &FlywheelConfig) -> BTreeMap<String, (String, String)> {
    let mut map = BTreeMap::new();
    for src in &config.sources {
        let id = src.id.trim().to_ascii_lowercase();
        if id.is_empty() {
            continue;
        }
        let label = src
            .label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| title_case_token(&id));
        let kind = src
            .kind
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "external".to_string());
        map.insert(id, (label, kind));
    }
    map
}

pub fn serialize_triage_binding(
    binding: &FlywheelBinding,
    config: &FlywheelConfig,
    now_ms: i64,
) -> Value {
    let source_labels = build_source_label_map(config);
    serialize_triage_binding_with_labels(binding, &source_labels, now_ms, true, Some(config), None)
}

pub(crate) fn serialize_triage_binding_with_store(
    store: &dyn StoreBackend,
    binding: &FlywheelBinding,
    config: &FlywheelConfig,
    now_ms: i64,
) -> Value {
    let source_labels = build_source_label_map(config);
    let hydration = crate::triage_context::load_triage_hydration_for_bindings(store, &[binding]);
    serialize_triage_binding_with_labels(
        binding,
        &source_labels,
        now_ms,
        true,
        Some(config),
        Some(&hydration),
    )
}

pub(crate) fn serialize_triage_binding_with_labels(
    binding: &FlywheelBinding,
    source_labels: &BTreeMap<String, (String, String)>,
    now_ms: i64,
    include_body: bool,
    config: Option<&FlywheelConfig>,
    hydration: Option<&crate::triage_context::TriageHydration>,
) -> Value {
    let (eff_status, re_triage_reason) = effective_triage_status(binding, now_ms);
    let (_, prior_revision) = binding.triage_state.re_triage_info();
    let (kind_badge, kind_label) = classify_triage_kind(binding);
    let source_label = source_labels
        .get(&binding.source_name.to_ascii_lowercase())
        .map(|(l, _)| l.clone())
        .unwrap_or_else(|| crate::triage_context::format_source_display_label(&binding.source_name));
    let safe_url = sanitize_https_url(binding.url.as_deref());
    let safe_exec_url = sanitize_execution_url(binding.execution_url.as_deref()).or_else(|| {
        binding
            .execution_id
            .as_deref()
            .filter(|id| id.starts_with("task-"))
            .map(|id| format!("/?view=tasks&task={id}"))
    });
    let intake_error = binding.effective_intake_reason();
    let (triaged_by, triaged_at, accepted_revision, reason, defer_until_ms) =
        match &binding.triage_state {
            TriageState::Accepted {
                accepted_by,
                accepted_at,
                accepted_revision,
            } => (
                Some(accepted_by.as_str()),
                Some(*accepted_at),
                Some(accepted_revision.as_str()),
                intake_error,
                None,
            ),
            TriageState::Rejected {
                rejected_by,
                rejected_at,
                reason,
                ..
            } => (
                Some(rejected_by.as_str()),
                Some(*rejected_at),
                None,
                reason.as_deref(),
                None,
            ),
            TriageState::Deferred {
                deferred_by,
                deferred_at,
                until_ms,
                reason,
                ..
            } => (
                Some(deferred_by.as_str()),
                Some(*deferred_at),
                None,
                reason.as_deref(),
                *until_ms,
            ),
            TriageState::Pending { .. } => (None, None, None, None, None),
        };

    let ctx = crate::triage_context::build_binding_triage_context(
        binding,
        &source_label,
        re_triage_reason.clone(),
        config,
        hydration,
    );
    let body_preview = if binding
        .item_kind
        .as_str()
        .eq_ignore_ascii_case("shift_left_ratchet")
    {
        crate::triage_context::format_shift_left_body_preview(&ctx)
    } else {
        body_preview_snippet(&binding.body)
    };
    let context = serde_json::to_value(ctx).unwrap_or(Value::Null);
    let mut out = json!({
        "binding_id": binding.binding_id,
        "source_name": binding.source_name,
        "source_label": source_label,
        "source_item_id": binding.source_item_id,
        "dedup_key": binding.dedup_key,
        "item_kind": binding.item_kind.as_str(),
        "kind_badge": kind_badge,
        "kind_label": kind_label,
        "author": binding.author,
        "trusted_author": binding.trusted_author,
        "title": binding.title,
        "body_preview": body_preview,
        "context": context,
        "url": safe_url,
        "labels": binding.labels,
        "file_scopes": binding.file_scopes,
        "priority": binding.priority,
        "revision_fingerprint": binding.revision_fingerprint,
        "head_sha": binding.head_sha,
        "snapshot_id": binding.snapshot_id,
        "triage_status": eff_status,
        "re_triage_reason": re_triage_reason,
        "prior_revision": prior_revision,
        "triaged_by": triaged_by,
        "triaged_at": triaged_at,
        "accepted_revision": accepted_revision,
        "reason": reason,
        "intake_error": intake_error,
        "defer_until_ms": defer_until_ms,
        "executor_name": binding.executor_name,
        "execution_id": binding.execution_id,
        "execution_url": safe_exec_url,
        "execution_phase": binding.execution_phase.as_str(),
        "triage_audit": binding.triage_audit,
        "created_at_ms": binding.created_at_ms,
        "updated_at_ms": binding.updated_at_ms,
    });
    if crate::feature_map::is_feature_map_binding(binding) && binding.metadata.is_object() {
        if let Some(obj) = out.as_object_mut() {
            obj.insert("feature_map".to_string(), binding.metadata.clone());
        }
    }
    if include_body {
        if let Some(obj) = out.as_object_mut() {
            obj.insert("body".to_string(), Value::String(binding.body.clone()));
        }
    }
    out
}

/// Builds a structured 409 CAS conflict JSON payload with the latest refreshed item.
pub fn build_triage_receipt(
    outcome: &TriageExtOutcome,
    action: TriageAction,
    op_id: Option<&str>,
) -> crate::control::ProofReceipt {
    let undo = match (outcome.door, action, outcome.resp.binding.as_ref()) {
        (
            crate::control::DoorClass::TwoWay,
            TriageAction::Accept | TriageAction::Defer | TriageAction::Reject,
            Some(binding),
        ) if outcome.resp.changed => Some(crate::control::UndoHint {
            action: "reopen".to_string(),
            label: "Undo triage".to_string(),
            endpoint: format!("/api/flywheel/triage/{}", binding.binding_id),
            payload: json!({
                "action": "reopen",
                "expected_revision": binding.revision_fingerprint,
            }),
        }),
        _ => None,
    };
    let resolved_op_id = op_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("triage-{}", outcome.store_seq));
    crate::control::ProofReceipt {
        op_id: resolved_op_id,
        store_seq: outcome.store_seq,
        door: outcome.door,
        actor: outcome.actor.clone(),
        touched_ids: outcome.touched_ids.clone(),
        undo,
    }
}

pub fn build_triage_conflict_payload(
    store: &dyn StoreBackend,
    config: &FlywheelConfig,
    binding_id: &str,
    expected_revision: Option<&str>,
    message: &str,
) -> Value {
    let now_ms = epoch_now_ms();
    let latest_pair = load_binding_node(store, binding_id).ok().flatten();
    let current_version = latest_pair.as_ref().map(|(n, _)| n.version);
    let latest = latest_pair.map(|(_, b)| b);
    let current_revision = latest
        .as_ref()
        .map(|b| b.revision_fingerprint.clone())
        .unwrap_or_default();
    let mut item_json = latest
        .as_ref()
        .map(|b| serialize_triage_binding_with_store(store, b, config, now_ms));
    if let (Some(ver), Some(obj)) = (current_version, item_json.as_mut().and_then(Value::as_object_mut))
    {
        obj.insert("version".into(), json!(ver));
    }
    json!({
        "ok": false,
        "error": format!("Item updated since you started reviewing it ({message}). Review the new revision before acting."),
        "code": "revision_conflict",
        "binding_id": binding_id,
        "expected_revision": expected_revision,
        "current_revision": current_revision,
        "current_version": current_version,
        "new_revision": current_revision,
        "diff": {
            "expected_revision": expected_revision,
            "current_revision": current_revision,
            "current_version": current_version,
            "head_sha": latest.as_ref().and_then(|b| b.head_sha.as_deref()),
            "snapshot_id": latest.as_ref().and_then(|b| b.snapshot_id.as_deref()),
            "title": latest.as_ref().map(|b| b.title.as_str()),
            "updated_at_ms": latest.as_ref().map(|b| b.updated_at_ms),
        },
        "item": item_json,
    })
}

const FAST_BINDINGS_PAGE: usize = 500;

fn fetch_live_nodes_chunked(store: &dyn StoreBackend, ids: &[String]) -> Result<Vec<Node>, String> {
    use impromptu_core::state::MAX_SNAPSHOT_READS;
    use impromptu_core::state::{StoreRead, StoreReadResult};
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|id| StoreRead::Node { id: id.clone() })
            .collect();
        if let StoreReadResult::Snapshot(snap) = store.read(StoreRead::Snapshot { reads })? {
            for res in snap.results {
                if let StoreReadResult::Node(Some(node)) = res {
                    if !node.deleted {
                        out.push(node);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Loads up to `max_entries` live [`FlywheelBinding`] records, paginating past the 500-row
/// `NodeQuery` clamp via indexed tag pages so triage counts stay exact on large stores.
pub fn load_bindings_bounded(
    store: &dyn StoreBackend,
    max_entries: usize,
) -> Result<(Vec<FlywheelBinding>, bool), String> {
    use impromptu_core::state::NodeQuery;
    use std::collections::HashSet;
    let first_lim = max_entries.clamp(1, FAST_BINDINGS_PAGE);
    let fast = store.node_query(NodeQuery {
        tags: vec![FLYWHEEL_BINDING_TAG.to_string()],
        limit: Some(first_lim),
        ..Default::default()
    })?;
    let saturated = fast.len() >= first_lim;
    let mut seen = HashSet::with_capacity(fast.len());
    let mut bindings = Vec::with_capacity(fast.len());
    for node in fast {
        let id = node.id;
        let deleted = node.deleted;
        seen.insert(id);
        if !deleted {
            if let Ok(b) = serde_json::from_value::<FlywheelBinding>(node.body) {
                bindings.push(b);
            }
        }
    }
    if !saturated {
        return Ok((bindings, false));
    }
    if max_entries <= FAST_BINDINGS_PAGE {
        return Ok((bindings, true));
    }
    let mut extra_ids = Vec::new();
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    let mut truncated = false;
    loop {
        let page =
            store.tag_entries_page(FLYWHEEL_BINDING_TAG, before_ts, before_id.as_deref(), Some(1_000))?;
        let Some(last) = page.last() else { break };
        let next_ts = last.created_at;
        let next_id = last.node_id.clone();
        let len = page.len();
        for ent in page {
            if seen.insert(ent.node_id.clone()) {
                if bindings.len() + extra_ids.len() >= max_entries {
                    truncated = true;
                    break;
                }
                extra_ids.push(ent.node_id);
            }
        }
        if truncated
            || len < 1_000
            || (before_ts == Some(next_ts) && before_id.as_deref() == Some(next_id.as_str()))
        {
            break;
        }
        before_ts = Some(next_ts);
        before_id = Some(next_id);
    }
    if !extra_ids.is_empty() {
        for node in fetch_live_nodes_chunked(store, &extra_ids)? {
            if node.tags.iter().any(|t| t == FLYWHEEL_BINDING_TAG) {
                if let Ok(b) = serde_json::from_value::<FlywheelBinding>(node.body) {
                    bindings.push(b);
                }
            }
        }
    }
    Ok((bindings, truncated))
}

fn is_task_status_terminal(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "done"
            | "resolved"
            | "closed"
            | "archived"
            | "cancelled"
            | "canceled"
            | "superseded"
            | "wontfix"
            | "duplicate"
    )
}

/// Result of batch-checking non-terminal `Accepted` binding `execution_id`s against the Store.
#[derive(Clone, Debug, Default)]
pub struct ExecutionLookup {
    /// Execution IDs that must not count as actively `fixing` (terminal, deleted, or missing
    /// local-Store task nodes).
    pub terminal_or_missing: std::collections::HashSet<String>,
    /// Local-Store execution IDs whose task node is missing or deleted (phantom bindings).
    pub missing_local: std::collections::HashSet<String>,
}

/// Batch-checks non-terminal `Accepted` binding `execution_id`s against the Store.
///
/// Missing Store nodes are treated as phantom only for local-Store executors (never for external
/// executors whose execution identifiers live outside the local Store).
pub fn inspect_binding_executions(
    store: &dyn StoreBackend,
    bindings: &[FlywheelBinding],
    config: Option<&FlywheelConfig>,
) -> ExecutionLookup {
    use impromptu_core::state::MAX_SNAPSHOT_READS;
    use impromptu_core::state::{StoreRead, StoreReadResult};
    use std::collections::HashSet;
    let mut candidate_ids = Vec::new();
    let mut seen = HashSet::new();
    let mut local_ids = HashSet::new();
    let mut external_ids = HashSet::new();
    for b in bindings {
        if !matches!(b.triage_state, TriageState::Accepted { .. })
            || b.execution_phase.is_terminal()
        {
            continue;
        }
        if let Some(tid) = b
            .execution_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if is_local_store_executor(config, b.executor_name.as_deref()) {
                local_ids.insert(tid.to_string());
            } else {
                external_ids.insert(tid.to_string());
            }
            if seen.insert(tid.to_string()) {
                candidate_ids.push(tid.to_string());
            }
        }
    }
    let mut out = ExecutionLookup::default();
    for chunk in candidate_ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|id| StoreRead::Node { id: id.clone() })
            .collect();
        let Ok(StoreReadResult::Snapshot(snap)) = store.read(StoreRead::Snapshot { reads }) else {
            continue;
        };
        for (id, res) in chunk.iter().zip(snap.results) {
            match res {
                StoreReadResult::Node(Some(node)) => {
                    if node.deleted {
                        out.terminal_or_missing.insert(id.clone());
                        if local_ids.contains(id) {
                            out.missing_local.insert(id.clone());
                        }
                        continue;
                    }
                    let status = node
                        .tag_value("status:")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| node.body.get("status").and_then(Value::as_str));
                    if status.is_some_and(is_task_status_terminal) {
                        out.terminal_or_missing.insert(id.clone());
                    }
                }
                StoreReadResult::Node(None) if local_ids.contains(id) => {
                    out.missing_local.insert(id.clone());
                    if !external_ids.contains(id) {
                        out.terminal_or_missing.insert(id.clone());
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// Resolves which non-terminal `Accepted` binding `execution_id`s point to missing, deleted, or
/// terminal Store task nodes so `triage_counts.fixing` matches `/api/flywheel/dashboard` and
/// `/health` 1:1.
pub fn find_terminal_execution_ids(
    store: &dyn StoreBackend,
    bindings: &[FlywheelBinding],
) -> std::collections::HashSet<String> {
    inspect_binding_executions(store, bindings, None).terminal_or_missing
}

/// Returns `true` iff `binding` is `Accepted` with a real, non-empty, non-terminal linked
/// `execution_id` (never `true` for `execution_id == null` / `queued_for_intake` bindings).
pub fn is_binding_fixing(
    binding: &FlywheelBinding,
    terminal_exec_ids: &std::collections::HashSet<String>,
) -> bool {
    if !matches!(binding.triage_state, TriageState::Accepted { .. })
        || binding.execution_phase.is_terminal()
    {
        return false;
    }
    binding
        .execution_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|id| !terminal_exec_ids.contains(id))
}

/// Returns `true` iff `binding` is `Accepted` with a live linked execution, distinguishing local
/// missing/deleted IDs from off-Store external execution IDs even if two bindings share an ID.
pub fn is_binding_fixing_with_lookup(
    binding: &FlywheelBinding,
    lookup: &ExecutionLookup,
    config: Option<&FlywheelConfig>,
) -> bool {
    if !is_binding_fixing(binding, &lookup.terminal_or_missing) {
        return false;
    }
    let Some(tid) = binding
        .execution_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    !(is_local_store_executor(config, binding.executor_name.as_deref())
        && lookup.missing_local.contains(tid))
}

fn is_live_task_node(node: &Node) -> bool {
    !node.deleted && node.tags.iter().any(|t| t.eq_ignore_ascii_case("task"))
}

fn is_task_node_terminal(node: &Node) -> bool {
    if node.deleted {
        return true;
    }
    node.tag_value("status:")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| node.body.get("status").and_then(Value::as_str))
        .is_some_and(is_task_status_terminal)
}

fn is_container_task_node(node: &Node) -> bool {
    is_live_task_node(node)
        && (node
            .tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("task:container"))
            || node.body.get("rollup").is_some_and(|v| !v.is_null())
            || node.body.get("is_container").and_then(Value::as_bool) == Some(true))
}

fn parent_task_candidates(
    store: &dyn StoreBackend,
    node: &Node,
) -> Result<std::collections::BTreeSet<String>, String> {
    let mut out = std::collections::BTreeSet::new();
    for kind in ["subtask_of", "child_of"] {
        for edge in store.edge_list_kind(Some(&node.id), None, Some(kind))? {
            let dst = edge.dst.strip_prefix("node:").unwrap_or(&edge.dst).trim();
            if !dst.is_empty() && dst != node.id {
                out.insert(dst.to_string());
            }
        }
    }
    for key in ["parent_task_id", "parent_id"] {
        if let Some(raw) = node.body.get(key).and_then(Value::as_str) {
            let pid = raw.strip_prefix("node:").unwrap_or(raw).trim();
            if !pid.is_empty() && pid != node.id {
                out.insert(pid.to_string());
            }
        }
    }
    Ok(out)
}

/// Walks upward from `task_id` (bounded to `MAX_CONTAINER_DEPTH` hops, cycle-safe) and returns the
/// outermost live parent outcome container task ID when `task_id` belongs to a multi-step
/// container, or `None` if no container ancestor exists.
pub fn resolve_parent_outcome_container(
    store: &dyn StoreBackend,
    task_id: &str,
) -> Result<Option<String>, String> {
    let start = task_id.trim();
    if start.is_empty() {
        return Ok(None);
    }
    let Some(mut current) = store.node_get(start)? else {
        return Ok(None);
    };
    if !is_live_task_node(&current) {
        return Ok(None);
    }
    let start_terminal = is_task_node_terminal(&current);
    let mut visited = std::collections::HashSet::new();
    visited.insert(current.id.clone());
    let mut outermost_container: Option<String> = None;
    for _ in 0..MAX_CONTAINER_DEPTH {
        let candidates = parent_task_candidates(store, &current)?;
        let mut next_container: Option<Node> = None;
        let mut next_task: Option<Node> = None;
        for pid in candidates {
            if !visited.insert(pid.clone()) {
                continue;
            }
            let Some(pnode) = store.node_get(&pid)? else {
                continue;
            };
            if !is_live_task_node(&pnode) {
                continue;
            }
            let p_terminal = is_task_node_terminal(&pnode);
            if is_container_task_node(&pnode) && (start_terminal || !p_terminal) {
                let prefer = match &next_container {
                    None => true,
                    Some(prev) => is_task_node_terminal(prev) && !p_terminal,
                };
                if prefer {
                    next_container = Some(pnode);
                }
            } else if next_task.is_none() {
                next_task = Some(pnode);
            }
        }
        if let Some(cnode) = next_container {
            outermost_container = Some(cnode.id.clone());
            current = cnode;
        } else if let Some(tnode) = next_task {
            current = tnode;
        } else {
            break;
        }
    }
    Ok(outermost_container)
}

fn active_container_id(store: &dyn StoreBackend, id: &str) -> Result<Option<String>, String> {
    let Some(node) = store.node_get(id)? else {
        return Ok(None);
    };
    Ok((is_container_task_node(&node) && !is_task_node_terminal(&node)).then_some(node.id))
}

/// Finds an existing active (non-terminal) outcome container task linked to a `Feedback` binding's
/// origin (`metadata.container_task_id` / `parent_task_id`, or `derived_from` edges targeting
/// `origin_message_id` / `origin_thread_id` / `source_item_id`). Terminal (`done`/`cancelled`)
/// containers are skipped so new feedback in a closed thread creates a fresh task.
pub fn find_feedback_origin_container(
    store: &dyn StoreBackend,
    binding: &FlywheelBinding,
) -> Result<Option<String>, String> {
    if binding.item_kind != SourceItemKind::Feedback {
        return Ok(None);
    }
    for key in ["container_task_id", "parent_task_id"] {
        if let Some(raw) = binding.metadata.get(key).and_then(Value::as_str) {
            let cid = raw.strip_prefix("node:").unwrap_or(raw).trim();
            if let Ok(clean) = validate_id(key, cid) {
                if let Some(node) = store.node_get(clean)? {
                    if let Some(anc) = resolve_parent_outcome_container(store, &node.id)? {
                        if let Some(active) = active_container_id(store, &anc)? {
                            return Ok(Some(active));
                        }
                    }
                    if is_container_task_node(&node) && !is_task_node_terminal(&node) {
                        return Ok(Some(node.id));
                    }
                }
            }
        }
    }
    let mut origins = Vec::new();
    for key in ["origin_message_id", "origin_thread_id"] {
        if let Some(raw) = binding.metadata.get(key).and_then(Value::as_str) {
            if let Ok(clean) = validate_id(key, raw.trim()) {
                if !origins.iter().any(|o: &String| o == clean) {
                    origins.push(clean.to_string());
                }
            }
        }
    }
    if let Ok(clean) = validate_id("source_item_id", binding.source_item_id.trim()) {
        if !origins.iter().any(|o| o == clean) {
            origins.push(clean.to_string());
        }
    }
    let mut best: Option<String> = None;
    for origin_id in origins {
        let dst = Handle::Node(origin_id).as_str();
        let mut srcs = std::collections::BTreeSet::new();
        for edge in store.edge_list_kind(None, Some(&dst), Some("derived_from"))? {
            let src = edge.src.trim();
            if !src.is_empty() {
                srcs.insert(src.to_string());
            }
        }
        for src in srcs {
            let Some(node) = store.node_get(&src)? else {
                continue;
            };
            if !is_live_task_node(&node) {
                continue;
            }
            let container_id = match resolve_parent_outcome_container(store, &node.id)? {
                Some(anc) => anc,
                None if is_container_task_node(&node) => node.id.clone(),
                None => continue,
            };
            let Some(active_id) = active_container_id(store, &container_id)? else {
                continue;
            };
            if best.as_ref().is_none_or(|prev_id| active_id < *prev_id) {
                best = Some(active_id);
            }
        }
    }
    Ok(best)
}

fn attach_binding_to_container(
    binding: &mut FlywheelBinding,
    leaf_task_id: &str,
    container_id: String,
) {
    let old_local_url = format!("/?view=tasks&task={leaf_task_id}");
    if binding.execution_url.as_deref() == Some(old_local_url.as_str()) {
        binding.execution_url = Some(format!("/?view=tasks&task={container_id}"));
    }
    binding.execution_id = Some(container_id);
    if !binding.metadata.is_object() {
        binding.metadata = Value::Object(serde_json::Map::new());
    }
    if let Some(meta) = binding.metadata.as_object_mut() {
        meta.entry("origin_leaf_task_id".to_string())
            .or_insert_with(|| Value::String(leaf_task_id.to_string()));
    }
    binding.normalize_intake_state(None);
}

fn binding_has_human_decision(binding: &FlywheelBinding) -> bool {
    binding
        .triage_state
        .triaged_by()
        .is_some_and(is_human_principal)
        || binding
            .triage_audit
            .iter()
            .any(|e| is_human_principal(&e.actor))
}

fn binding_dedup_rank(
    binding: &FlywheelBinding,
    has_live_exec: bool,
) -> (u8, u8, u8, i64, std::cmp::Reverse<&str>) {
    let state_rank = match binding.triage_state {
        TriageState::Accepted { .. } => 3,
        TriageState::Deferred { .. } => 2,
        TriageState::Pending { .. } => 1,
        TriageState::Rejected { .. } => 0,
    };
    (
        u8::from(has_live_exec),
        u8::from(binding_has_human_decision(binding)),
        state_rank,
        binding.updated_at_ms,
        std::cmp::Reverse(binding.binding_id.as_str()),
    )
}

/// Returns `true` iff `binding` was cancelled as a duplicate tombstone by
/// [`reconcile_bindings_integrity`] (`metadata.deduped_into` set and terminal phase).
pub(crate) fn is_dedup_tombstone(binding: &FlywheelBinding) -> bool {
    binding.execution_phase.is_terminal()
        && binding
            .metadata
            .get("deduped_into")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

/// Finds the canonical live (non-terminal, non-`Rejected`) binding matching `(source_name,
/// dedup_key)` so recurring health findings (`:occ-2`, etc.) reuse an open binding instead of
/// minting a duplicate.
///
/// Skips bindings whose linked local Store task is already terminal (non-deleted) so a genuine
/// regression after a completed fix can still open a new occurrence; missing or deleted local
/// tasks remain candidates with `has_live_exec = false` (matching [`reconcile_bindings_integrity`]).
pub fn find_live_binding_by_dedup_key(
    store: &dyn StoreBackend,
    source_name: &str,
    dedup_key: &str,
    config: Option<&FlywheelConfig>,
) -> Result<Option<(Node, FlywheelBinding)>, String> {
    let key = dedup_key.trim();
    if key.is_empty() {
        return Ok(None);
    }
    let src = source_name.trim();
    let mut tags = vec![FLYWHEEL_BINDING_TAG.to_string()];
    if !src.is_empty() {
        tags.push(format!("source:{src}"));
    }
    let nodes = store.node_query(NodeQuery {
        owner: None,
        tags,
        limit: Some(MAX_TRIAGE_COUNT_SCAN),
        ..Default::default()
    })?;
    let mut candidates = Vec::new();
    for node in nodes {
        if node.deleted {
            continue;
        }
        let Ok(binding) = serde_json::from_value::<FlywheelBinding>(node.body.clone()) else {
            continue;
        };
        if binding.dedup_key.trim() != key
            || binding.execution_phase.is_terminal()
            || matches!(binding.triage_state, TriageState::Rejected { .. })
        {
            continue;
        }
        let mut has_live_exec = false;
        if let Some(tid) = binding
            .execution_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if is_local_store_executor(config, binding.executor_name.as_deref()) {
                match store.node_get(tid)? {
                    Some(tnode) if tnode.deleted => {}
                    Some(tnode) if is_task_node_terminal(&tnode) => continue,
                    Some(_) => has_live_exec = true,
                    None => {}
                }
            } else {
                has_live_exec = true;
            }
        }
        candidates.push((has_live_exec, node, binding));
    }
    Ok(candidates
        .into_iter()
        .max_by(|(la, _, a), (lb, _, b)| {
            binding_dedup_rank(a, *la).cmp(&binding_dedup_rank(b, *lb))
        })
        .map(|(_, n, b)| (n, b)))
}

/// Persists a concrete `intake_error` on a non-terminal accepted binding that lacks a linked
/// `execution_id`, keeping it in `queued_for_intake` (`triage:queued_for_intake`).
pub fn record_binding_intake_error(
    store: &dyn StoreBackend,
    caller: &Caller,
    binding_id: &str,
    reason: &str,
    now_ms: i64,
) -> Result<bool, String> {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let Some((node, mut binding)) = load_binding_node(store, binding_id)? else {
        return Ok(false);
    };
    if !binding.is_queued_for_intake() {
        return Ok(false);
    }
    let queued_tag = format!("triage:{TRIAGE_STATUS_QUEUED_FOR_INTAKE}");
    let has_queued_tag = node.tags.iter().any(|t| t == &queued_tag);
    if binding.intake_error.as_deref() == Some(trimmed) && has_queued_tag {
        return Ok(false);
    }
    binding.intake_error = Some(trimmed.to_string());
    binding.updated_at_ms = now_ms;
    commit_binding_cas(store, caller, &binding, Some(node.version), None)?;
    Ok(true)
}

/// Summary of mutations performed by [`reconcile_bindings_integrity`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingIntegrityReport {
    pub queued_for_intake: usize,
    pub missing_or_deleted_reconciled: usize,
    pub deduped: usize,
    pub reparented_feedback: usize,
}

fn repoint_snapshot_binding_ids(
    store: &dyn StoreBackend,
    caller: &Caller,
    suite_id: &str,
    replacements: &BTreeMap<String, (String, Option<u64>)>,
) -> Result<(), String> {
    if replacements.is_empty() {
        return Ok(());
    }
    let snap_id = crate::health::health_snapshot_node_id(suite_id);
    let Some(snap_node) = store.node_get(&snap_id)? else {
        return Ok(());
    };
    if snap_node.deleted {
        return Ok(());
    }
    let mut body = snap_node.body.clone();
    let mut changed = false;
    if let Some(obj) = body.as_object_mut() {
        if let Some((rb, keep_occ)) = obj
            .get("ratchet_binding_id")
            .and_then(Value::as_str)
            .and_then(|id| replacements.get(id))
            .cloned()
        {
            obj.insert("ratchet_binding_id".to_string(), Value::String(rb));
            if let Some(occ) = keep_occ {
                if let Some(rf) = obj
                    .get_mut("resolved_fingerprints")
                    .and_then(Value::as_object_mut)
                {
                    rf.insert(
                        "ratchet_open:__metric_ratchet__".to_string(),
                        json!(occ.max(1)),
                    );
                }
            }
            changed = true;
        }
        if let Some(vs) = obj.get_mut("open_violations").and_then(Value::as_array_mut) {
            for v in vs {
                if let Some(vo) = v.as_object_mut() {
                    if let Some((next, keep_occ)) = vo
                        .get("binding_id")
                        .and_then(Value::as_str)
                        .and_then(|id| replacements.get(id))
                        .cloned()
                    {
                        vo.insert("binding_id".to_string(), Value::String(next));
                        if let Some(occ) = keep_occ {
                            vo.insert("occurrence".to_string(), json!(occ.max(1)));
                        }
                        changed = true;
                    }
                }
            }
        }
    }
    if changed {
        let pre = Precondition::NodeVersion {
            id: snap_id.clone(),
            expected: snap_node.version,
        };
        let op = CommitOp::PutNode {
            id: Some(snap_id),
            tags: snap_node.tags,
            owner: crate::channel::preserved_update_owner(&snap_node.owner, &caller.principal),
            body,
        };
        match store.commit_as(caller, &[pre], &[op]) {
            Ok(_)
            | Err(CommitError::PreconditionFailed(_))
            | Err(CommitError::PermissionDenied(_)) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn is_skippable_reconcile_err(err: &str) -> bool {
    let lc = err.to_ascii_lowercase();
    lc.contains("precondition") || lc.contains("permission denied") || lc.contains("version")
}

/// Idempotently enforces Flywheel binding integrity across the Store:
/// 1. Dedupes live non-terminal, non-`Rejected` bindings sharing the same `dedup_key`
///    (cancelling duplicates and repointing health snapshot `binding_id` references).
/// 2. Reconciles legacy/phantom `Accepted` bindings with `execution_id == null` (or blank) to
///    `triage:queued_for_intake` with a clear `intake_error`, and reconciles local `execution_id`s
///    pointing to missing/deleted tasks without silently resurrecting them.
/// 3. Re-attaches non-terminal `Accepted` `Feedback` bindings whose local task sits under a live
///    parent outcome container to that outermost container.
pub fn reconcile_bindings_integrity(
    store: &dyn StoreBackend,
    caller: &Caller,
    config: &FlywheelConfig,
    now_ms: i64,
) -> Result<BindingIntegrityReport, String> {
    let all = load_all_bindings(store)?;
    if all.is_empty() {
        return Ok(BindingIntegrityReport::default());
    }
    let only_bindings: Vec<FlywheelBinding> = all.iter().map(|(_, b)| b.clone()).collect();
    let lookup = inspect_binding_executions(store, &only_bindings, Some(config));
    let mut report = BindingIntegrityReport::default();

    // 1. Dedupe live non-terminal, non-Rejected bindings by `dedup_key`.
    // Skip bindings whose linked local task is already terminal (e.g. `done` before `poll`
    // flipped `execution_phase` to `Landed`) so a completed `occ-1` never cancels a new `occ-2`
    // regression binding.
    let mut by_dedup: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (idx, (_, b)) in all.iter().enumerate() {
        let key = b.dedup_key.trim();
        if key.is_empty()
            || b.execution_phase.is_terminal()
            || matches!(b.triage_state, TriageState::Rejected { .. })
        {
            continue;
        }
        let has_terminal_local_task =
            is_local_store_executor(Some(config), b.executor_name.as_deref())
                && b.execution_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|tid| {
                        lookup.terminal_or_missing.contains(tid)
                            && !lookup.missing_local.contains(tid)
                    });
        if has_terminal_local_task {
            continue;
        }
        by_dedup
            .entry((b.source_name.trim().to_string(), key.to_string()))
            .or_default()
            .push(idx);
    }
    let mut cancelled_indices = std::collections::HashSet::new();
    let mut repoints_by_suite: BTreeMap<String, BTreeMap<String, (String, Option<u64>)>> =
        BTreeMap::new();
    for idxs in by_dedup.values() {
        if idxs.len() <= 1 {
            continue;
        }
        let Some(&winner_idx) = idxs.iter().max_by(|&&ia, &&ib| {
            let ba = &all[ia].1;
            let bb = &all[ib].1;
            let la = is_binding_fixing_with_lookup(ba, &lookup, Some(config));
            let lb = is_binding_fixing_with_lookup(bb, &lookup, Some(config));
            binding_dedup_rank(ba, la).cmp(&binding_dedup_rank(bb, lb))
        }) else {
            continue;
        };
        let winner_id = all[winner_idx].1.binding_id.clone();
        let winner_occ = all[winner_idx]
            .1
            .metadata
            .get("occurrence")
            .and_then(Value::as_u64);
        for &idx in idxs {
            if idx == winner_idx {
                continue;
            }
            let (ref node, ref orig) = all[idx];
            let mut loser = orig.clone();
            loser.execution_phase = ExecutionPhase::Cancelled;
            loser.intake_error = None;
            if !loser.metadata.is_object() {
                loser.metadata = Value::Object(serde_json::Map::new());
            }
            if let Some(meta) = loser.metadata.as_object_mut() {
                meta.insert("deduped_into".to_string(), Value::String(winner_id.clone()));
                meta.insert(
                    "dedup_reason".to_string(),
                    Value::String("duplicate_dedup_key".to_string()),
                );
            }
            loser.updated_at_ms = now_ms;
            match commit_binding_cas(store, caller, &loser, Some(node.version), None) {
                Ok(()) => {
                    cancelled_indices.insert(idx);
                    report.deduped += 1;
                    // `commit_binding_cas` skips decision cancellation for health triage bindings,
                    // so close any escalated canonical Decision immediately (e.g. Phase A3).
                    if is_health_triage_binding(&loser) {
                        if let Err(e) = cancel_open_flywheel_decisions_for_target(
                            store,
                            caller,
                            &loser.binding_id,
                            "duplicate_dedup_key",
                            now_ms,
                        ) {
                            if !is_skippable_reconcile_err(&e) {
                                return Err(e);
                            }
                        }
                    }
                    if let Some(sid) = loser
                        .source_name
                        .strip_prefix("health:")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        repoints_by_suite
                            .entry(sid.to_string())
                            .or_default()
                            .insert(loser.binding_id.clone(), (winner_id.clone(), winner_occ));
                    }
                }
                Err(e) if is_skippable_reconcile_err(&e) => {}
                Err(e) => return Err(e),
            }
        }
    }
    for (suite_id, repl) in &repoints_by_suite {
        repoint_snapshot_binding_ids(store, caller, suite_id, repl)?;
    }

    // 2 & 3. Reconcile phantom accepted bindings and re-attach feedback bindings to containers.
    let queued_tag = format!("triage:{TRIAGE_STATUS_QUEUED_FOR_INTAKE}");
    for (idx, (node, orig)) in all.into_iter().enumerate() {
        if cancelled_indices.contains(&idx)
            || !matches!(orig.triage_state, TriageState::Accepted { .. })
            || orig.execution_phase.is_terminal()
        {
            continue;
        }
        let is_local = is_local_store_executor(Some(config), orig.executor_name.as_deref());
        let mut binding = orig;
        if !binding.has_execution_id() {
            let default_reason = if executor_is_external(config, binding.executor_name.as_deref())
            {
                DEFAULT_INTAKE_REASON_EXTERNAL
            } else {
                DEFAULT_INTAKE_REASON_PENDING
            };
            let body_changed = binding.normalize_intake_state(Some(default_reason));
            let tag_stale = !node.tags.iter().any(|t| t == &queued_tag)
                || node.tags.iter().any(|t| t == "triage:accepted");
            if body_changed || tag_stale {
                binding.updated_at_ms = now_ms;
                match commit_binding_cas(store, caller, &binding, Some(node.version), None) {
                    Ok(()) => report.queued_for_intake += 1,
                    Err(e) if is_skippable_reconcile_err(&e) => {}
                    Err(e) => return Err(e),
                }
            }
            continue;
        }

        if !is_local {
            continue;
        }
        let tid = binding
            .execution_id
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        if lookup.missing_local.contains(&tid) {
            binding.execution_id = None;
            binding.execution_url = None;
            binding.execution_phase = ExecutionPhase::Queued;
            binding.intake_error = Some(format!(
                "linked task '{tid}' is missing or deleted; re-accept to create a new task"
            ));
            if !binding.metadata.is_object() {
                binding.metadata = Value::Object(serde_json::Map::new());
            }
            if let Some(meta) = binding.metadata.as_object_mut() {
                meta.insert(MISSING_EXECUTION_ID_KEY.to_string(), Value::String(tid));
            }
            binding.updated_at_ms = now_ms;
            match commit_binding_cas(store, caller, &binding, Some(node.version), None) {
                Ok(()) => report.missing_or_deleted_reconciled += 1,
                Err(e) if is_skippable_reconcile_err(&e) => {}
                Err(e) => return Err(e),
            }
            continue;
        }

        if binding.item_kind == SourceItemKind::Feedback {
            if let Some(container_id) = resolve_parent_outcome_container(store, &tid)? {
                if container_id != tid {
                    attach_binding_to_container(&mut binding, &tid, container_id);
                    binding.updated_at_ms = now_ms;
                    match commit_binding_cas(store, caller, &binding, Some(node.version), None) {
                        Ok(()) => report.reparented_feedback += 1,
                        Err(e) if is_skippable_reconcile_err(&e) => {}
                        Err(e) => return Err(e),
                    }
                }
            }
        }
    }

    Ok(report)
}

/// Accumulates `binding` into the canonical 4-bucket [`TriageCounts`] (`specs/flywheel.md` §2.2).
pub fn accumulate_triage_counts(
    counts: &mut TriageCounts,
    binding: &FlywheelBinding,
    terminal_exec_ids: &std::collections::HashSet<String>,
    now_ms: i64,
) {
    match &binding.triage_state {
        TriageState::Pending { .. } => {
            if !binding.execution_phase.is_terminal() {
                counts.pending += 1;
            }
        }
        TriageState::Deferred {
            until_ms: Some(until),
            ..
        } if now_ms >= *until => {
            if !binding.execution_phase.is_terminal() {
                counts.pending += 1;
            }
        }
        TriageState::Deferred { .. } => {
            if !binding.execution_phase.is_terminal() {
                counts.snoozed += 1;
            }
        }
        TriageState::Accepted { .. } => {
            if is_binding_fixing(binding, terminal_exec_ids) {
                counts.fixing += 1;
            }
        }
        TriageState::Rejected { .. } => {
            counts.dismissed += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Canonical Decision emission & lead-first 15-minute SLA escalation
// ---------------------------------------------------------------------------

/// Default SLA window (15 minutes) during which automated lane stops and `gate = "triage"` health
/// findings are routed to `role:lead` before escalating to a canonical human `Decision` node.
pub const LEAD_FIRST_ESCALATION_SLA_MS: i64 = 15 * 60 * 1_000;
/// Consecutive submit-lane errors required to classify the submit lane as halted (matches UI
/// `MERGE_TRAIN_ERROR_THRESHOLD`).
pub const LANE_STOP_ERROR_THRESHOLD: u32 = 3;

/// Maximum canonical `snoozed_until_ms` horizon ahead of `now_ms` (365 days, matching
/// `packages/swarm::MAX_BRIEF_SNOOZE_HORIZON_MS`).
pub const MAX_FLYWHEEL_SNOOZE_HORIZON_MS: i64 = 365 * 24 * 3_600_000;
/// Default snooze duration (24 hours) when a human selects `defer` / `snooze` on a flywheel
/// decision without supplying an explicit `snoozed_until_ms`.
pub const DEFAULT_DECISION_SNOOZE_MS: i64 = 24 * 3_600_000;

pub(crate) const TAG_INBOX: &str = "inbox";
pub(crate) const TAG_DECISION_V1: &str = "decision:v1";
const TAG_STATUS_PENDING: &str = "status:pending";
const TAG_STATUS_CANCELLED: &str = "status:cancelled";
const TAG_ATTENTION_DECISION: &str = "attention:decision";
const EDGE_KIND_INBOX_FOR: &str = "inbox_for";
pub(crate) const EDGE_KIND_RESOLVES: &str = "resolves";
pub(crate) const EDGE_KIND_SUPERSEDED_BY: &str = "superseded_by";
const INBOX_KIND_DECISION_REQUEST: &str = "decision_request";
const EVENT_DECISION_REQUESTED: &str = "decision.requested";
pub(crate) const EVENT_DECISION_ANSWERED: &str = "decision.answered";
pub(crate) const EVENT_DECISION_RESOLVED: &str = "decision.resolved";
pub(crate) const EVENT_DECISION_APPLIED: &str = "decision.applied";
const EVENT_DECISION_CLOSED: &str = "decision.closed";
const MAX_PENDING_DECISION_SCAN: usize = 500;
/// Registered target node kinds that an `inbox_for` edge may reference.
///
/// Kept in lockstep with `packages/services::INBOX_SUBJECT_NODE_KINDS` and
/// `packages/swarm::INBOX_SUBJECT_NODE_KINDS` (no sibling crate dependency).
pub const INBOX_SUBJECT_NODE_KINDS: &[&str] = &[
    "task",
    "goal",
    "message",
    "feedback",
    "knowledge",
    "digest",
    "branch",
    "request",
    "plugin",
    "flywheel_binding",
    "cos.draft",
    "cos.loop_run",
    "cos.commitment",
];

/// Outcome of routing a flywheel triage item, health finding, or automated lane stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EscalationOutcome {
    /// Routed to `role:lead` via a deduped `flywheel:alert` message; still inside the 15-min SLA.
    RoutedToLead {
        alert_id: String,
        newly_emitted: bool,
        routed_at_ms: i64,
        escalate_at_ms: i64,
    },
    /// Escalated to a canonical `decision:v1` `inbox` (`decision_request`) node for a human.
    EscalatedToOwner {
        alert_id: Option<String>,
        decision_id: String,
        newly_emitted: bool,
    },
    /// Condition is resolved or no longer pending; any still-open flywheel decision was cancelled.
    Resolved {
        cancelled_decision_id: Option<String>,
    },
}

/// Automated flywheel lane-stop condition routed to `role:lead` before human escalation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaneStopKind {
    PromoteCulprit {
        culprit_rev: u64,
    },
    SubmitBaselineRed {
        base_rev: Option<u64>,
        failing_check: String,
    },
    SubmitErrors {
        consecutive_errors: u32,
        phase: Option<String>,
    },
    DispatchBreaker {
        parked_count: usize,
    },
}

/// Input describing one automated lane stop for [`route_lane_stop_with_sla`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneStopSpec {
    pub kind: LaneStopKind,
    pub waiting_count: usize,
    pub error: Option<String>,
    pub since_ms: Option<i64>,
    /// Optional stable incident suffix (e.g. batch/control sequence) preventing SLA resets across
    /// retries of the same stuck incident while allowing a fresh alert after recovery/kick.
    pub incident_key: Option<String>,
    pub resolved: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct FlywheelDecisionOption {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) summary: String,
    pub(crate) tradeoff: String,
    pub(crate) what_happens_next: String,
    pub(crate) door: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct FlywheelDecisionEvidence {
    pub(crate) label: String,
    pub(crate) kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) snippet: Option<String>,
}

pub(crate) struct FlywheelDecisionSpec {
    pub(crate) decision_id: String,
    pub(crate) decision_kind: &'static str,
    pub(crate) headline: String,
    pub(crate) context: String,
    pub(crate) if_ignored: Option<String>,
    pub(crate) evidence: Vec<FlywheelDecisionEvidence>,
    pub(crate) technical_details: Option<String>,
    pub(crate) options: Vec<FlywheelDecisionOption>,
    pub(crate) recommended_option_id: &'static str,
    pub(crate) recommendation_rationale: Option<String>,
    pub(crate) target_ref: String,
    pub(crate) subject_node_id: Option<String>,
    pub(crate) thread_id: Option<String>,
    pub(crate) target_handles: Vec<String>,
    pub(crate) metadata: Value,
}

pub(crate) struct LeadFirstSlaSpec {
    pub(crate) scope: &'static str,
    pub(crate) dedup_key: String,
    pub(crate) alert_kind: &'static str,
    pub(crate) alert_text: String,
    pub(crate) alert_metadata: Value,
    pub(crate) resolved: bool,
    pub(crate) resolve_reason: &'static str,
    pub(crate) decision: FlywheelDecisionSpec,
}

fn sha256_hex16(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Deterministic Store node ID for a deduped lead-first alert message.
pub fn lead_alert_node_id(scope: &str, key: &str) -> String {
    format!("fw-lead-alert-{scope}-{}", sha256_hex16(key))
}

fn flywheel_target_tag(target_ref: &str) -> String {
    format!("fw_target:{}", sha256_hex16(target_ref))
}

/// Deterministic Store node ID for a canonical `decision:v1` inbox node emitted by flywheel.
pub fn flywheel_decision_node_id(scope: &str, key: &str) -> String {
    format!("inbox_decision_fw_{scope}_{}", sha256_hex16(key))
}

fn is_uuid_token(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() == 32 {
        return b.iter().all(u8::is_ascii_hexdigit);
    }
    b.len() == 36
        && b.iter().enumerate().all(|(i, ch)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *ch == b'-'
            } else {
                ch.is_ascii_hexdigit()
            }
        })
}

fn is_epoch_ts_token(s: &str) -> bool {
    let mut parts = s.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    first.len() >= 10
        && first.bytes().all(|b| b.is_ascii_digit())
        && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn is_raw_machine_id_token(raw: &str) -> bool {
    let tok = raw.trim_matches('-');
    if tok.len() > 4 && tok[..4].eq_ignore_ascii_case("msg-") {
        let rest = &tok[4..];
        is_uuid_token(rest) || is_epoch_ts_token(rest)
    } else if tok.len() > 5 && tok[..5].eq_ignore_ascii_case("node-") {
        is_epoch_ts_token(&tok[5..])
    } else {
        false
    }
}

/// Replaces raw `msg-<uuid>` / `msg-<ts>` / `node-<ts>` tokens in automated decision `headline`
/// and `context` so canonical write-time hygiene always passes (full raw text stays in
/// `technical_details` and `evidence[]`).
pub(crate) fn scrub_raw_machine_ids(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run_start: Option<usize> = None;
    let flush = |out: &mut String, seg: &str| {
        if is_raw_machine_id_token(seg) {
            out.push_str("[see technical details]");
        } else {
            out.push_str(seg);
        }
    };
    for (idx, ch) in text.char_indices() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            if run_start.is_none() {
                run_start = Some(idx);
            }
        } else {
            if let Some(start) = run_start.take() {
                flush(&mut out, &text[start..idx]);
            }
            out.push(ch);
        }
    }
    if let Some(start) = run_start {
        flush(&mut out, &text[start..]);
    }
    out.trim().to_string()
}

/// Returns `true` when `binding` represents a health-suite finding (`health:*` source or
/// `health_finding` item kind).
pub fn is_health_triage_binding(binding: &FlywheelBinding) -> bool {
    binding.source_name.starts_with("health:")
        || matches!(
            &binding.item_kind,
            SourceItemKind::Custom(raw) if raw.eq_ignore_ascii_case("health_finding")
        )
}

pub(crate) fn binding_decision_key(binding: &FlywheelBinding) -> String {
    format!(
        "{}:{}:{}",
        binding.binding_id,
        binding.revision_fingerprint,
        binding.triage_audit.len()
    )
}

fn build_canonical_flywheel_decision_ops(
    caller: &Caller,
    spec: FlywheelDecisionSpec,
    now_ms: i64,
) -> Result<(Precondition, Vec<CommitOp>), String> {
    let raw_headline = spec.headline.trim();
    let raw_context = spec.context.trim();
    let headline = scrub_raw_machine_ids(raw_headline);
    let context = scrub_raw_machine_ids(raw_context);
    if headline.is_empty() {
        return Err("flywheel decision headline must not be empty".into());
    }
    if context.is_empty() {
        return Err("flywheel decision context must not be empty".into());
    }
    if !spec
        .options
        .iter()
        .any(|o| o.id == spec.recommended_option_id)
    {
        return Err(format!(
            "flywheel recommended_option_id '{}' does not match any declared option id",
            spec.recommended_option_id
        ));
    }
    let requested_by = canonical_caller_principal(&caller.principal)?;
    let mut packet = serde_json::Map::new();
    packet.insert("headline".into(), json!(headline));
    packet.insert("context".into(), json!(context));
    if let Some(v) = spec.if_ignored.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        packet.insert("if_ignored".into(), json!(v));
    }
    if !spec.evidence.is_empty() {
        packet.insert("evidence".into(), json!(spec.evidence));
    }
    let mut detail_parts: Vec<String> = Vec::new();
    if let Some(v) = spec
        .technical_details
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        detail_parts.push(v.to_string());
    }
    if headline != raw_headline {
        detail_parts.push(format!("Raw headline: {raw_headline}"));
    }
    if context != raw_context {
        detail_parts.push(format!("Raw context: {raw_context}"));
    }
    if !detail_parts.is_empty() {
        packet.insert("technical_details".into(), json!(detail_parts.join("\n\n")));
    }
    packet.insert("options".into(), json!(spec.options));
    packet.insert("recommended_option_id".into(), json!(spec.recommended_option_id));
    if let Some(v) = spec
        .recommendation_rationale
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        packet.insert("recommendation_rationale".into(), json!(v));
    }

    let mut body = json!({
        "inbox_kind": INBOX_KIND_DECISION_REQUEST,
        "status": "pending",
        "attention_reason": "decision",
        "blocked_kind": INBOX_KIND_DECISION_REQUEST,
        "request_id": spec.decision_id,
        "decision_kind": spec.decision_kind,
        "title": headline,
        "prompt": headline,
        "context": context,
        "principal": requested_by,
        "requested_by": requested_by,
        "created_at": now_ms,
        "options": spec.options,
        "decision_packet": Value::Object(packet),
        "decision_status": "open",
        "target_ref": spec.target_ref,
        "metadata": spec.metadata,
    });
    if let Some(obj) = body.as_object_mut() {
        if let Some(th) = spec.thread_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            obj.insert("thread_id".into(), json!(th));
        }
        if !spec.target_handles.is_empty() {
            obj.insert("handles".into(), json!(spec.target_handles));
        }
    }
    let mut ev_payload = body.clone();
    if let Some(ev_obj) = ev_payload.as_object_mut() {
        ev_obj.insert("node_id".into(), json!(spec.decision_id));
        if !ev_obj.contains_key("handles") {
            ev_obj.insert(
                "handles".into(),
                json!(["role:human", requested_by, format!("node:{}", spec.decision_id)]),
            );
        }
    }
    let mut ops = vec![CommitOp::PutNode {
        id: Some(spec.decision_id.clone()),
        tags: vec![
            TAG_ATTENTION_DECISION.into(),
            TAG_DECISION_V1.into(),
            flywheel_target_tag(&spec.target_ref),
            TAG_INBOX.into(),
            TAG_STATUS_PENDING.into(),
        ],
        owner: requested_by,
        body,
    }];
    if let Some(subj) = spec.subject_node_id {
        ops.push(CommitOp::PutEdge {
            actor: caller.principal.clone(),
            src: spec.decision_id.clone(),
            dst: Handle::Node(subj),
            kind: Some(EDGE_KIND_INBOX_FOR.into()),
        });
    }
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_DECISION_REQUESTED.into(),
        actor: caller.principal.clone(),
        target: spec.decision_id.clone(),
        payload: ev_payload,
    });
    Ok((
        Precondition::NodeVersion {
            id: spec.decision_id,
            expected: 0,
        },
        ops,
    ))
}

pub(crate) fn emit_canonical_flywheel_decision(
    store: &dyn StoreBackend,
    caller: &Caller,
    spec: FlywheelDecisionSpec,
    now_ms: i64,
) -> Result<bool, String> {
    if store
        .node_get(&spec.decision_id)?
        .is_some_and(|n| !n.deleted)
    {
        return Ok(false);
    }
    let (pre, ops) = build_canonical_flywheel_decision_ops(caller, spec, now_ms)?;
    match store.commit_as(caller, &[pre], &ops) {
        Ok(_) => Ok(true),
        Err(CommitError::PreconditionFailed(_)) => Ok(false),
        Err(err) => Err(err.to_string()),
    }
}

enum CancelCandidate {
    Skip,
    ForeignOwned,
    Ready(Precondition, Vec<CommitOp>),
}

#[derive(Default)]
pub(crate) struct DecisionCancelPlan {
    pub(crate) preconditions: Vec<Precondition>,
    pub(crate) ops: Vec<CommitOp>,
    pub(crate) foreign_owned: Vec<Node>,
}

fn build_cancel_pending_decision_ops(
    caller: &Caller,
    node: &Node,
    replacement_id: Option<&str>,
    reason: &str,
    now_ms: i64,
) -> Result<CancelCandidate, String> {
    if node.deleted
        || !node.tags.iter().any(|t| t == TAG_INBOX)
        || !node.tags.iter().any(|t| t == TAG_DECISION_V1)
    {
        return Ok(CancelCandidate::Skip);
    }
    let is_pending = node
        .body
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("pending"));
    let prev_st = node
        .body
        .get("decision_status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_pending || !matches!(prev_st.as_str(), "open" | "clarifying") {
        return Ok(CancelCandidate::Skip);
    }
    let canon_actor = canonical_caller_principal(&caller.principal)?;
    let is_owner = canonical_caller_principal(&node.owner)
        .is_ok_and(|o| o == canon_actor);
    if !is_human_principal(&canon_actor) && !is_owner && !is_store_principal(&canon_actor) {
        return Ok(CancelCandidate::ForeignOwned);
    }
    let mut next_body = node.body.clone();
    let Some(obj) = next_body.as_object_mut() else {
        return Ok(CancelCandidate::Skip);
    };
    let clean_replacement = replacement_id
        .map(str::trim)
        .map(|r| r.strip_prefix("node:").unwrap_or(r).trim())
        .and_then(|r| validate_id("replacement_id", r).ok())
        .filter(|r| *r != node.id.as_str())
        .map(str::to_string);
    let next_decision_status = if clean_replacement.is_some() {
        "superseded"
    } else {
        "cancelled"
    };
    obj.insert("status".into(), json!("cancelled"));
    obj.insert("decision_status".into(), json!(next_decision_status));
    obj.insert("close_reason".into(), json!(reason));
    if let Some(ref rep) = clean_replacement {
        obj.insert("replacement_id".into(), json!(rep));
    }
    obj.insert("closed_at_ms".into(), json!(now_ms));
    obj.insert("closed_by".into(), json!(canon_actor));
    let mut raw_tags: Vec<String> = node
        .tags
        .iter()
        .filter(|t| !t.starts_with("status:") && !t.starts_with("attention:"))
        .cloned()
        .collect();
    raw_tags.push(TAG_STATUS_CANCELLED.into());
    let next_tags = normalize_tags(&raw_tags)?;
    let mut ev_payload = json!({
        "node_id": node.id,
        "request_id": node.id,
        "status": "cancelled",
        "prev_decision_status": prev_st,
        "decision_status": next_decision_status,
        "close_reason": reason,
        "actor": canon_actor,
        "at_ms": now_ms,
        "handles": [format!("node:{}", node.id)],
    });
    if let Some(ref rep) = clean_replacement {
        ev_payload["replacement_id"] = json!(rep);
    }
    let mut ops = vec![
        CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: next_tags,
            owner: crate::channel::preserved_update_owner(&node.owner, &caller.principal),
            body: next_body,
        },
        CommitOp::EmitEvent {
            kind: EVENT_DECISION_CLOSED.into(),
            actor: caller.principal.clone(),
            target: node.id.clone(),
            payload: ev_payload,
        },
    ];
    if let Some(rep) = clean_replacement {
        ops.push(CommitOp::PutEdge {
            actor: caller.principal.clone(),
            src: node.id.clone(),
            dst: Handle::Node(rep),
            kind: Some(EDGE_KIND_SUPERSEDED_BY.into()),
        });
    }
    Ok(CancelCandidate::Ready(
        Precondition::NodeVersion {
            id: node.id.clone(),
            expected: node.version,
        },
        ops,
    ))
}

fn cancel_or_supersede_pending_decision_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    node: &Node,
    replacement_id: Option<&str>,
    reason: &str,
    now_ms: i64,
) -> Result<bool, String> {
    let CancelCandidate::Ready(pre, ops) =
        build_cancel_pending_decision_ops(caller, node, replacement_id, reason, now_ms)?
    else {
        return Ok(false);
    };
    match store.commit_as(caller, &[pre], &ops) {
        Ok(_) => Ok(true),
        Err(CommitError::PreconditionFailed(_)) => Ok(false),
        Err(err) => Err(err.to_string()),
    }
}

fn cancel_pending_decision_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    node: &Node,
    reason: &str,
    now_ms: i64,
) -> Result<bool, String> {
    cancel_or_supersede_pending_decision_node(store, caller, node, None, reason, now_ms)
}

fn list_pending_flywheel_decisions_for_target(
    store: &dyn StoreBackend,
    target_ref: &str,
) -> Result<Vec<Node>, String> {
    let nodes = store.node_query(NodeQuery {
        tags: vec![
            flywheel_target_tag(target_ref),
            TAG_INBOX.into(),
            TAG_DECISION_V1.into(),
            TAG_STATUS_PENDING.into(),
        ],
        limit: Some(MAX_PENDING_DECISION_SCAN),
        ..Default::default()
    })?;
    Ok(nodes
        .into_iter()
        .filter(|n| {
            !n.deleted
                && n.body.pointer("/metadata/source").and_then(Value::as_str) == Some("flywheel")
                && n.body.get("target_ref").and_then(Value::as_str) == Some(target_ref)
        })
        .collect())
}

/// Plans atomic CAS-pinned cancellation ops for any still-open canonical `Decision` nodes emitted
/// by flywheel for `target_ref` (optionally keeping `keep_id` intact), separating nodes owned by
/// another principal when `caller` is neither human nor `store`.
pub(crate) fn plan_cancel_open_flywheel_decisions_for_target_except(
    store: &dyn StoreBackend,
    caller: &Caller,
    target_ref: &str,
    keep_id: Option<&str>,
    reason: &str,
    now_ms: i64,
) -> Result<DecisionCancelPlan, String> {
    let mut plan = DecisionCancelPlan::default();
    for node in list_pending_flywheel_decisions_for_target(store, target_ref)? {
        if keep_id == Some(node.id.as_str()) {
            continue;
        }
        match build_cancel_pending_decision_ops(caller, &node, keep_id, reason, now_ms)? {
            CancelCandidate::Skip => {}
            CancelCandidate::ForeignOwned => plan.foreign_owned.push(node),
            CancelCandidate::Ready(pre, ops) => {
                plan.preconditions.push(pre);
                plan.ops.extend(ops);
            }
        }
    }
    Ok(plan)
}

/// Cancels any still-open canonical `Decision` nodes emitted by flywheel for `target_ref`
/// (optionally keeping `keep_id` intact), returning the first cancelled decision ID.
pub(crate) fn cancel_open_flywheel_decisions_for_target_except(
    store: &dyn StoreBackend,
    caller: &Caller,
    target_ref: &str,
    keep_id: Option<&str>,
    reason: &str,
    now_ms: i64,
) -> Result<Option<String>, String> {
    let mut first = None;
    for node in list_pending_flywheel_decisions_for_target(store, target_ref)? {
        if keep_id == Some(node.id.as_str()) {
            continue;
        }
        if cancel_or_supersede_pending_decision_node(store, caller, &node, keep_id, reason, now_ms)?
            && first.is_none()
        {
            first = Some(node.id);
        }
    }
    Ok(first)
}

/// Cancels any still-open canonical `Decision` nodes emitted by flywheel for `target_ref`.
pub(crate) fn cancel_open_flywheel_decisions_for_target(
    store: &dyn StoreBackend,
    caller: &Caller,
    target_ref: &str,
    reason: &str,
    now_ms: i64,
) -> Result<Option<String>, String> {
    cancel_open_flywheel_decisions_for_target_except(store, caller, target_ref, None, reason, now_ms)
}

/// Routes an automated flywheel escalation to `role:lead` first via a deduped `flywheel:alert`
/// message, escalating idempotently to a canonical human `Decision` node only once
/// [`LEAD_FIRST_ESCALATION_SLA_MS`] (15 minutes) has elapsed without resolution.
pub(crate) fn route_with_lead_first_sla(
    store: &dyn StoreBackend,
    caller: &Caller,
    mut spec: LeadFirstSlaSpec,
    now_ms: i64,
) -> Result<EscalationOutcome, String> {
    let alert_id = lead_alert_node_id(spec.scope, &spec.dedup_key);
    let decision_id = spec.decision.decision_id.clone();
    if spec.resolved {
        let cancelled = match store.node_get(&decision_id)? {
            Some(node)
                if cancel_pending_decision_node(
                    store,
                    caller,
                    &node,
                    spec.resolve_reason,
                    now_ms,
                )? =>
            {
                Some(decision_id)
            }
            _ => None,
        };
        return Ok(EscalationOutcome::Resolved {
            cancelled_decision_id: cancelled,
        });
    }

    if store.node_get(&decision_id)?.is_some_and(|n| !n.deleted) {
        return Ok(EscalationOutcome::EscalatedToOwner {
            alert_id: Some(alert_id),
            decision_id,
            newly_emitted: false,
        });
    }

    let (routed_at_ms, alert_new) = match store.node_get(&alert_id)?.filter(|n| !n.deleted) {
        Some(existing) => {
            let ts = existing
                .body
                .get("created_at")
                .and_then(Value::as_i64)
                .filter(|&t| t > 0)
                .unwrap_or(existing.updated_at);
            (ts, false)
        }
        None => {
            let mut meta = spec.alert_metadata;
            if let Some(obj) = meta.as_object_mut() {
                obj.insert("dedup_key".into(), json!(spec.dedup_key));
                obj.insert(
                    "escalate_at_ms".into(),
                    json!(now_ms.saturating_add(LEAD_FIRST_ESCALATION_SLA_MS)),
                );
                obj.insert("sla_ms".into(), json!(LEAD_FIRST_ESCALATION_SLA_MS));
            }
            let emitted = crate::promote_train::emit_deduped_lead_alert(
                store,
                caller,
                &alert_id,
                spec.alert_kind,
                &spec.alert_text,
                meta,
                now_ms,
            )?;
            let ts = if emitted {
                now_ms
            } else {
                store
                    .node_get(&alert_id)?
                    .and_then(|n| n.body.get("created_at").and_then(Value::as_i64))
                    .filter(|&t| t > 0)
                    .unwrap_or(now_ms)
            };
            (ts, emitted)
        }
    };

    let escalate_at_ms = routed_at_ms.saturating_add(LEAD_FIRST_ESCALATION_SLA_MS);
    if now_ms.saturating_sub(routed_at_ms) < LEAD_FIRST_ESCALATION_SLA_MS {
        return Ok(EscalationOutcome::RoutedToLead {
            alert_id,
            newly_emitted: alert_new,
            routed_at_ms,
            escalate_at_ms,
        });
    }

    if spec.decision.subject_node_id.is_none() {
        spec.decision.subject_node_id = Some(alert_id.clone());
    }
    spec.decision.thread_id = Some(alert_id.clone());
    if let Some(obj) = spec.decision.metadata.as_object_mut() {
        obj.insert("alert_id".into(), json!(alert_id));
        obj.insert("routed_to_lead_at_ms".into(), json!(routed_at_ms));
        obj.insert("sla_ms".into(), json!(LEAD_FIRST_ESCALATION_SLA_MS));
    }
    let newly_emitted = emit_canonical_flywheel_decision(store, caller, spec.decision, now_ms)?;
    Ok(EscalationOutcome::EscalatedToOwner {
        alert_id: Some(alert_id),
        decision_id,
        newly_emitted,
    })
}

/// Emits (or closes) the canonical `decision:v1` `inbox` node for a [`FlywheelBinding`].
///
/// Health-suite findings (`health:*` / `health_finding`) are routed to `role:lead` first with the
/// 15-minute SLA fallback via [`crate::health_findings::route_health_finding_with_sla`].
pub fn emit_triage_decision_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    binding: &FlywheelBinding,
    now_ms: i64,
) -> Result<EscalationOutcome, String> {
    if is_health_triage_binding(binding) {
        return crate::health_findings::route_health_finding_with_sla(
            store, caller, binding, now_ms,
        );
    }
    let (eff_status, _) = effective_triage_status(binding, now_ms);
    if eff_status != "pending" {
        let cancelled = cancel_open_flywheel_decisions_for_target(
            store,
            caller,
            &binding.binding_id,
            "triage binding no longer pending",
            now_ms,
        )?;
        return Ok(EscalationOutcome::Resolved {
            cancelled_decision_id: cancelled,
        });
    }
    let spec = build_triage_decision_spec(store, binding)?;
    let decision_id = spec.decision_id.clone();
    let newly_emitted = emit_canonical_flywheel_decision(store, caller, spec, now_ms)?;
    if newly_emitted {
        let _ = cancel_open_flywheel_decisions_for_target_except(
            store,
            caller,
            &binding.binding_id,
            Some(&decision_id),
            "superseded by updated triage binding revision",
            now_ms,
        )?;
    }
    Ok(EscalationOutcome::EscalatedToOwner {
        alert_id: None,
        decision_id,
        newly_emitted,
    })
}

pub(crate) fn resolve_inbox_subject_node_id(
    store: &dyn StoreBackend,
    candidate_id: &str,
) -> Result<Option<String>, String> {
    match validate_id("subject_node_id", candidate_id) {
        Ok(valid_id) => Ok(store
            .node_get(valid_id)?
            .filter(|n| {
                !n.deleted
                    && INBOX_SUBJECT_NODE_KINDS
                        .iter()
                        .any(|k| n.tags.iter().any(|t| t == k))
            })
            .map(|n| n.id)),
        Err(_) => Ok(None),
    }
}

fn build_triage_decision_spec(
    store: &dyn StoreBackend,
    binding: &FlywheelBinding,
) -> Result<FlywheelDecisionSpec, String> {
    let key = binding_decision_key(binding);
    let decision_id = flywheel_decision_node_id("triage", &key);
    let (_, kind_label) = classify_triage_kind(binding);
    let raw_title = binding.title.trim();
    let headline = if raw_title.is_empty() {
        format!("Triage incoming {kind_label} item from {}", binding.source_name)
    } else {
        format!("Triage {kind_label}: {raw_title}")
    };
    let preview = body_preview_snippet(&binding.body);
    let context = if preview.is_empty() {
        format!(
            "Incoming {kind_label} item from {} (P{}, author {}) is waiting for triage before dispatch.",
            binding.source_name, binding.priority, binding.author
        )
    } else {
        format!(
            "Incoming {kind_label} item from {} (P{}, author {}): {preview}",
            binding.source_name, binding.priority, binding.author
        )
    };
    let mut evidence = Vec::new();
    if let Some(url) = sanitize_https_url(binding.url.as_deref()) {
        evidence.push(FlywheelDecisionEvidence {
            label: format!("{kind_label} source"),
            kind: "link",
            url: Some(url),
            snippet: None,
        });
    }
    let technical_details = (!binding.body.trim().is_empty()).then(|| binding.body.clone());
    let subject_node_id = resolve_inbox_subject_node_id(store, &binding.binding_id)?
        .or(resolve_inbox_subject_node_id(store, &binding.source_item_id)?);
    let exec_label = binding
        .executor_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("the default executor");
    let accept_door = if is_local_store_executor(None, binding.executor_name.as_deref()) {
        "two_way"
    } else {
        "one_way"
    };
    let options = vec![
        FlywheelDecisionOption {
            id: "accept",
            label: "Accept and create task",
            summary: format!("Approve this {kind_label} item for execution on {exec_label}."),
            tradeoff: "Uses worker capacity on this item ahead of lower-priority backlog.".into(),
            what_happens_next: format!(
                "Marks binding accepted at its current revision and queues dispatch on {exec_label}."
            ),
            door: accept_door,
        },
        FlywheelDecisionOption {
            id: "defer",
            label: "Snooze for later",
            summary: "Keep the item pending without dispatching it right now.".into(),
            tradeoff: "Delays investigation until the snooze expires.".into(),
            what_happens_next: "Defers the binding and hides it until the chosen snooze deadline."
                .into(),
            door: "two_way",
        },
        FlywheelDecisionOption {
            id: "reject",
            label: "Dismiss item",
            summary: "Close this triage item without creating a task.".into(),
            tradeoff: "No fix will be queued unless the item is reopened or revised.".into(),
            what_happens_next: "Marks the binding rejected (reversible via reopen).".into(),
            door: "two_way",
        },
    ];
    Ok(FlywheelDecisionSpec {
        decision_id,
        decision_kind: "choice",
        headline,
        context,
        if_ignored: Some(
            "The binding remains queued in triage and no task is dispatched.".into(),
        ),
        evidence,
        technical_details,
        options,
        recommended_option_id: "accept",
        recommendation_rationale: binding
            .metadata
            .pointer("/triage_context/recommendation")
            .and_then(Value::as_str)
            .map(str::to_string),
        target_ref: binding.binding_id.clone(),
        subject_node_id,
        thread_id: None,
        target_handles: Vec::new(),
        metadata: json!({
            "source": "flywheel",
            "escalation_kind": "triage_binding",
            "binding_id": binding.binding_id,
            "source_name": binding.source_name,
            "revision_fingerprint": binding.revision_fingerprint,
            "dedup_key": key,
        }),
    })
}

fn lane_stop_dedup_key(spec: &LaneStopSpec) -> (String, &'static str) {
    let suffix = spec
        .incident_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (base, target_ref) = match &spec.kind {
        LaneStopKind::PromoteCulprit { culprit_rev } => {
            (format!("promote:culprit:{culprit_rev}"), "lane:promote")
        }
        LaneStopKind::SubmitBaselineRed {
            base_rev,
            failing_check,
        } => (
            format!(
                "submit:baseline_red:{}:{}",
                base_rev.map_or_else(|| "unknown".into(), |r| r.to_string()),
                failing_check.trim()
            ),
            "lane:submit",
        ),
        LaneStopKind::SubmitErrors { .. } => ("submit:errors".to_string(), "lane:submit"),
        LaneStopKind::DispatchBreaker { .. } => {
            ("dispatch:breaker".to_string(), "lane:dispatch:breaker")
        }
    };
    let key = match suffix {
        Some(s) => format!("{base}:{s}"),
        None => base,
    };
    (key, target_ref)
}

/// Routes an automated flywheel lane stop to `role:lead` first, escalating to a canonical human
/// `Decision` node (with the full stored error without further truncation in `technical_details`
/// and `evidence[]`) only if it remains unresolved after [`LEAD_FIRST_ESCALATION_SLA_MS`]
/// (15 minutes).
pub fn route_lane_stop_with_sla(
    store: &dyn StoreBackend,
    caller: &Caller,
    spec: &LaneStopSpec,
    now_ms: i64,
) -> Result<EscalationOutcome, String> {
    let (dedup_key, target_ref) = lane_stop_dedup_key(spec);
    let decision_id = flywheel_decision_node_id("lane", &dedup_key);
    let state_owner = canonical_caller_principal(&caller.principal)?;
    let (headline, context, if_ignored, retry_label, retry_next) = match &spec.kind {
        LaneStopKind::PromoteCulprit { culprit_rev } => (
            format!("Promote lane halted on culprit @{culprit_rev} — how should we proceed?"),
            format!(
                "Automatic promotion stopped at revision @{culprit_rev} with {} change(s) waiting. \
                 Lead was alerted 15+ minutes ago and the halt is still unresolved; the full error is attached below.",
                spec.waiting_count
            ),
            format!(
                "Live serving stays on the last known good revision while {} submitted change(s) wait to promote.",
                spec.waiting_count
            ),
            "Retry promotion now",
            "Re-runs promotion checks with the last known good rollback guard intact.",
        ),
        LaneStopKind::SubmitBaselineRed {
            base_rev,
            failing_check,
        } => {
            let rev_label = base_rev.map_or_else(|| "HEAD".into(), |r| format!("@{r}"));
            (
                format!("Submit lane halted: baseline check '{failing_check}' failed at {rev_label}"),
                format!(
                    "Clean baseline verification failed on '{failing_check}' at {rev_label} with {} approved change(s) waiting. \
                     Lead was alerted 15+ minutes ago and the lane is still halted; the full error is attached below.",
                    spec.waiting_count
                ),
                format!(
                    "No queued batches submit and {} approved change(s) stay waiting until baseline passes.",
                    spec.waiting_count
                ),
                "Retry submit lane now",
                "Re-checks baseline verification before submitting queued approved batches.",
            )
        }
        LaneStopKind::SubmitErrors {
            consecutive_errors,
            phase,
        } => {
            let phase_note = phase
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(String::new, |p| format!(" during '{p}'"));
            (
                format!(
                    "Submit lane halted after {consecutive_errors} consecutive error(s){phase_note}"
                ),
                format!(
                    "Repeated submit-lane errors{phase_note} paused automatic landing with {} approved change(s) waiting. \
                     Lead was alerted 15+ minutes ago and the halt is still unresolved; the full error is attached below.",
                    spec.waiting_count
                ),
                format!(
                    "Automatic landing remains backed off and {} approved change(s) stay queued.",
                    spec.waiting_count
                ),
                "Retry submit lane now",
                "Skips remaining backoff and runs a fresh verified submit attempt.",
            )
        }
        LaneStopKind::DispatchBreaker { parked_count } => (
            "Dispatch circuit breaker is open — how should we proceed?".to_string(),
            format!(
                "New task dispatch halted with {parked_count} parked task(s) and {} ready task(s) waiting. \
                 Lead was alerted 15+ minutes ago and the breaker is still open; details are attached below.",
                spec.waiting_count
            ),
            format!(
                "Active and landing work continues, while {} ready task(s) wait to start.",
                spec.waiting_count
            ),
            "Reset breaker and resume",
            "Clears the open circuit breaker so ready tasks resume while parked tasks stay isolated.",
        ),
    };
    let full_error = spec
        .error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut evidence = Vec::new();
    if let Some(ref err) = full_error {
        evidence.push(FlywheelDecisionEvidence {
            label: format!("{target_ref} error output"),
            kind: "error",
            url: None,
            snippet: Some(err.clone()),
        });
    }
    let alert_text = match full_error.as_deref() {
        Some(err) => format!(
            "[flywheel] lane stop ({target_ref}, {} waiting): {headline} — diagnose/fix or author a canonical Decision within 15m before automatic owner escalation.\nError: {err}",
            spec.waiting_count
        ),
        None => format!(
            "[flywheel] lane stop ({target_ref}, {} waiting): {headline} — diagnose/fix or author a canonical Decision within 15m before automatic owner escalation.",
            spec.waiting_count
        ),
    };
    let options = vec![
        FlywheelDecisionOption {
            id: "ping_lead",
            label: "Ping lead to diagnose",
            summary: "Keep the lane halted and ask lead to diagnose the root cause or land a fix."
                .into(),
            tradeoff: "Queued changes remain paused until lead responds.".into(),
            what_happens_next: "Wakes lead on the alert thread without blindly retrying a failing lane."
                .into(),
            door: "two_way",
        },
        FlywheelDecisionOption {
            id: "retry_lane",
            label: retry_label,
            summary: "Trigger an immediate retry if the failure looks transient or already fixed."
                .into(),
            tradeoff: "If the underlying failure persists, the run will fail again and stay halted."
                .into(),
            what_happens_next: retry_next.into(),
            door: "two_way",
        },
        FlywheelDecisionOption {
            id: "keep_paused",
            label: "Keep lane paused",
            summary: "Acknowledge the halt and intentionally hold this lane until a fix lands."
                .into(),
            tradeoff: "Queued work waits until someone explicitly resumes or fixes the lane."
                .into(),
            what_happens_next: "Leaves the lane halted and records that the hold is intentional."
                .into(),
            door: "two_way",
        },
    ];
    route_with_lead_first_sla(
        store,
        caller,
        LeadFirstSlaSpec {
            scope: "lane",
            dedup_key: dedup_key.clone(),
            alert_kind: "lane_stop_lead_first",
            alert_text,
            alert_metadata: json!({
                "target_ref": target_ref,
                "waiting_count": spec.waiting_count,
                "since_ms": spec.since_ms,
                "state_owner": state_owner,
            }),
            resolved: spec.resolved,
            resolve_reason: "lane stop cleared",
            decision: FlywheelDecisionSpec {
                decision_id,
                decision_kind: "escalation",
                headline,
                context,
                if_ignored: Some(if_ignored),
                evidence,
                technical_details: full_error,
                options,
                recommended_option_id: "ping_lead",
                recommendation_rationale: Some(
                    "Lead has not cleared this halt within the 15-minute SLA; diagnosing first avoids repeating a broken run."
                        .into(),
                ),
                target_ref: target_ref.to_string(),
                subject_node_id: None,
                thread_id: None,
                target_handles: vec!["role:owner".into()],
                metadata: json!({
                    "source": "flywheel",
                    "escalation_kind": "lane_stop",
                    "dedup_key": dedup_key,
                    "state_owner": state_owner,
                    "waiting_count": spec.waiting_count,
                    "since_ms": spec.since_ms,
                }),
            },
        },
        now_ms,
    )
}

/// Inspects persisted promote- and merge-train state nodes for `caller`, routing active automated
/// lane stops to `role:lead` first (with 15-minute SLA escalation to a canonical owner `Decision`)
/// and cancelling any previously escalated open lane-stop decisions that have cleared.
pub fn reconcile_lane_stop_escalations(
    store: &dyn StoreBackend,
    caller: &Caller,
    now_ms: i64,
) -> Result<Vec<EscalationOutcome>, String> {
    use crate::promote_train::{
        MergeTrainState, PromoteTrainState, STATE_MERGE_TRAIN_KEY, STATE_PROMOTE_TRAIN_KEY,
    };
    let state_owner = canonical_caller_principal(&caller.principal)?;
    let store_ns = impromptu_core::state::STORE_PRINCIPAL;
    let promote_id = format_state_node_id(store_ns, STATE_PROMOTE_TRAIN_KEY)
        .unwrap_or_else(|_| format!("state:{store_ns}:{STATE_PROMOTE_TRAIN_KEY}"));
    let merge_id = format_state_node_id(store_ns, STATE_MERGE_TRAIN_KEY)
        .unwrap_or_else(|_| format!("state:{store_ns}:{STATE_MERGE_TRAIN_KEY}"));

    let mut active_specs = Vec::new();
    let mut queue_counts: Option<(usize, usize)> = None;
    let mut count_approved_queues = || -> Result<(usize, usize), String> {
        if let Some(c) = queue_counts {
            return Ok(c);
        }
        let mut unsubmitted = 0usize;
        let mut submitted = 0usize;
        for n in store.node_query(NodeQuery {
            tags: vec!["task".into(), "status:approved".into()],
            limit: Some(MAX_PENDING_DECISION_SCAN),
            ..Default::default()
        })? {
            if n.deleted {
                continue;
            }
            if crate::promote_train::task_has_submitted_field(&n) {
                submitted += 1;
            } else {
                unsubmitted += 1;
            }
        }
        queue_counts = Some((unsubmitted, submitted));
        Ok((unsubmitted, submitted))
    };

    if let Some(node) = store.node_get(&promote_id)?.filter(|n| !n.deleted) {
        let st: PromoteTrainState = serde_json::from_value(node.body)
            .map_err(|e| format!("decode promote train state '{promote_id}': {e}"))?;
        if let Some(culprit_rev) = st.blocked_culprit_cl {
            if st.overridden_culprit_rev != Some(culprit_rev) {
                let (_, submitted_waiting) = count_approved_queues()?;
                active_specs.push(LaneStopSpec {
                    kind: LaneStopKind::PromoteCulprit { culprit_rev },
                    waiting_count: submitted_waiting,
                    error: st.last_error,
                    since_ms: st.blocked_since_ms.or(Some(st.updated_at_ms)),
                    incident_key: st.blocked_since_ms.map(|t| t.to_string()),
                    resolved: false,
                });
            }
        }
    }

    if let Some(node) = store.node_get(&merge_id)?.filter(|n| !n.deleted) {
        let st: MergeTrainState = serde_json::from_value(node.body)
            .map_err(|e| format!("decode merge train state '{merge_id}': {e}"))?;
        if let Some(diag) = st.baseline_red {
            let waiting = if diag.deferred_task_ids.is_empty() {
                count_approved_queues()?.0
            } else {
                diag.deferred_task_ids.len()
            };
            let started_at_ms = st
                .baseline_red_started_at_ms
                .filter(|&t| t > 0)
                .unwrap_or(diag.detected_at_ms);
            active_specs.push(LaneStopSpec {
                kind: LaneStopKind::SubmitBaselineRed {
                    base_rev: diag.base_rev,
                    failing_check: diag.failing_check,
                },
                waiting_count: waiting,
                error: Some(diag.error),
                since_ms: Some(started_at_ms),
                incident_key: Some(started_at_ms.to_string()),
                resolved: false,
            });
        } else if st.consecutive_errors >= LANE_STOP_ERROR_THRESHOLD {
            let started_at_ms = st
                .error_streak_started_at_ms
                .filter(|&t| t > 0)
                .or_else(|| st.last_error_at_ms.filter(|&t| t > 0));
            active_specs.push(LaneStopSpec {
                kind: LaneStopKind::SubmitErrors {
                    consecutive_errors: st.consecutive_errors,
                    phase: st.last_error_phase,
                },
                waiting_count: count_approved_queues()?.0,
                error: st.last_error,
                since_ms: started_at_ms,
                incident_key: started_at_ms.map(|t| t.to_string()),
                resolved: false,
            });
        }
    }

    let mut active_keys = std::collections::BTreeSet::new();
    let mut outcomes = Vec::new();
    for spec in &active_specs {
        active_keys.insert(lane_stop_dedup_key(spec).0);
        outcomes.push(route_lane_stop_with_sla(store, caller, spec, now_ms)?);
    }

    for lane_target in ["lane:promote", "lane:submit"] {
        for node in list_pending_flywheel_decisions_for_target(store, lane_target)? {
            if node.body.pointer("/metadata/escalation_kind").and_then(Value::as_str)
                != Some("lane_stop")
            {
                continue;
            }
            if node.body.pointer("/metadata/state_owner").and_then(Value::as_str)
                != Some(state_owner.as_str())
            {
                continue;
            }
            let Some(dk) = node.body.pointer("/metadata/dedup_key").and_then(Value::as_str) else {
                continue;
            };
            if !active_keys.contains(dk)
                && cancel_pending_decision_node(store, caller, &node, "lane stop cleared", now_ms)?
            {
                outcomes.push(EscalationOutcome::Resolved {
                    cancelled_decision_id: Some(node.id),
                });
            }
        }
    }
    Ok(outcomes)
}

#[path = "triage_reconcile.rs"]
mod triage_reconcile;
pub use triage_reconcile::{
    AUTO_SELF_TASK_MIN_PRIORITY, AUTO_TRIAGE_HOLD_REASON_KEY, AUTO_TRIAGE_POLICY_ACTOR,
    MAX_ACTIVE_AUTO_SELF_TASKS, SelfAutoTriageInput, SelfAutoTriageRisk,
    clamp_auto_self_priority, classify_self_auto_triage_risk,
    is_active_dispatched_auto_self_binding, is_local_impromptu_executor,
    is_policy_auto_self_binding, is_self_source_name,
    promote_untouched_self_auto_triage_bindings, reconcile_after_health_run,
    reconcile_clean_health_bindings,
};

/// Reconciles health-suite triage bindings after a health run, then routes unresolved
/// `gate = "triage"` health findings to `role:lead` first (escalating to a canonical owner
/// `Decision` only after [`LEAD_FIRST_ESCALATION_SLA_MS`]).
pub fn reconcile_health_run_report(
    store: &dyn StoreBackend,
    caller: &Caller,
    cfg: &FlywheelConfig,
    suite_filter: Option<&str>,
    now_ms: i64,
    report: &mut crate::health::HealthRunReport,
) -> Result<Vec<HealthBindingAutoResolution>, String> {
    let resolved = triage_reconcile::reconcile_health_run_report(
        store,
        caller,
        cfg,
        suite_filter,
        now_ms,
        report,
    )?;
    if is_human_principal(&caller.principal) || is_store_principal(&caller.principal) {
        let _ = reconcile_bindings_integrity(store, caller, cfg, now_ms)?;
    }
    let _ = crate::health_findings::reconcile_health_triage_escalations(
        store, caller, cfg, now_ms,
    )?;
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_https_url_allows_only_clean_https() {
        assert_eq!(
            sanitize_https_url(Some("https://github.com/org/repo/pull/42")).as_deref(),
            Some("https://github.com/org/repo/pull/42")
        );
        assert_eq!(sanitize_https_url(Some("http://example.com")), None);
        assert_eq!(sanitize_https_url(Some("javascript:alert(1)")), None);
        assert_eq!(sanitize_https_url(Some("data:text/html,<script>")), None);
        assert_eq!(sanitize_https_url(Some("https://user:pass@github.com")), None);
        assert_eq!(sanitize_https_url(Some("https://github.com/a\nb")), None);
        assert_eq!(sanitize_https_url(Some("")), None);
        assert_eq!(sanitize_https_url(None), None);
    }

    fn sample_item(
        source_name: &str,
        source_item_id: &str,
        dedup_key: &str,
        item_kind: SourceItemKind,
        now_ms: i64,
    ) -> SourceItem {
        SourceItem {
            source_name: source_name.to_string(),
            source_item_id: source_item_id.to_string(),
            dedup_key: dedup_key.to_string(),
            item_kind,
            author: "human:owner".to_string(),
            trusted_author: true,
            title: format!("Item {source_item_id}"),
            body: "body".to_string(),
            url: None,
            labels: Vec::new(),
            file_scopes: Vec::new(),
            revision_fingerprint: format!("rev-{source_item_id}"),
            head_sha: None,
            snapshot_id: None,
            priority: 2,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            metadata: json!({}),
        }
    }

    #[test]
    fn s5a_reconciles_phantom_accepted_dedupes_eff_ui_07_and_reparents_feedback() {
        use impromptu_store::NodePutReq;
        let store = impromptu_store::in_memory_store();
        let caller = Caller::new("flywheel");
        let owner = Caller::new("human:owner");
        let now = 1_750_000_000_000i64;
        let cfg = FlywheelConfig::default();

        // Seed live task for EFF-UI-07 winner, deleted task, and multi-step container + leaf.
        for (id, tags, body) in [
            (
                "task-eff-live",
                vec!["task", "status:in_progress"],
                json!({ "title": "Fix EFF-UI-07", "status": "in_progress" }),
            ),
            (
                "task-deleted",
                vec!["task", "status:todo"],
                json!({ "title": "Gone task", "status": "todo" }),
            ),
            (
                "task-container-1",
                vec!["task", "task:container", "status:in_progress"],
                json!({
                    "title": "Outcome container",
                    "status": "in_progress",
                    "rollup": { "leaf_done": 2, "leaf_total": 11 }
                }),
            ),
            (
                "task-leaf-gate",
                vec!["task", "status:todo"],
                json!({
                    "title": "Final gate leaf",
                    "status": "todo",
                    "parent_task_id": "task-container-1"
                }),
            ),
            (
                "msg-fb-origin",
                vec!["message"],
                json!({ "text": "Please fix checkout flow" }),
            ),
        ] {
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: tags.into_iter().map(str::to_string).collect(),
                        body,
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        store
            .commit_as(
                &owner,
                &[],
                &[
                    CommitOp::DeleteNode {
                        id: "task-deleted".into(),
                        actor: owner.principal.clone(),
                    },
                    CommitOp::PutEdge {
                        src: "task-container-1".into(),
                        dst: Handle::Node("msg-fb-origin".into()),
                        kind: Some("derived_from".into()),
                        actor: owner.principal.clone(),
                    },
                ],
            )
            .unwrap();

        // (a1) New accepted binding without execution_id normalizes to queued_for_intake.
        let fresh_null = FlywheelBinding::from_source_item(
            &sample_item("feedback", "fb-null", "fb:null", SourceItemKind::Feedback, now),
            TriageState::Accepted {
                accepted_by: "policy:auto".into(),
                accepted_at: now,
                accepted_revision: "rev-fb-null".into(),
            },
            Some("impromptu"),
            now,
        );
        assert!(fresh_null.is_queued_for_intake());
        assert!(fresh_null.intake_error.is_some());
        assert!(!is_binding_fixing(&fresh_null, &std::collections::HashSet::new()));
        // Persist a stale legacy row with `triage:accepted` tag and `intake_error: null`.
        let mut legacy_body = serde_json::to_value(&fresh_null).unwrap();
        legacy_body.as_object_mut().unwrap().remove("intake_error");
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(fresh_null.binding_id.clone()),
                    tags: vec![
                        FLYWHEEL_BINDING_TAG.into(),
                        "triage:accepted".into(),
                        "source:feedback".into(),
                    ],
                    body: legacy_body,
                    expected_version: None,
                },
            )
            .unwrap();

        // (a2) Accepted bindings pointing to missing and deleted local tasks.
        let mut b_missing = FlywheelBinding::from_source_item(
            &sample_item("feedback", "fb-miss", "fb:miss", SourceItemKind::Feedback, now),
            TriageState::Accepted {
                accepted_by: "human:owner".into(),
                accepted_at: now,
                accepted_revision: "rev-fb-miss".into(),
            },
            Some("impromptu"),
            now,
        );
        b_missing.execution_id = Some("task-does-not-exist".into());
        b_missing.execution_phase = ExecutionPhase::InProgress;
        b_missing.intake_error = None;
        commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &b_missing, None, None).unwrap();

        let mut b_deleted = FlywheelBinding::from_source_item(
            &sample_item("feedback", "fb-del", "fb:del", SourceItemKind::Feedback, now),
            TriageState::Accepted {
                accepted_by: "human:owner".into(),
                accepted_at: now,
                accepted_revision: "rev-fb-del".into(),
            },
            Some("impromptu"),
            now,
        );
        b_deleted.execution_id = Some("task-deleted".into());
        b_deleted.execution_phase = ExecutionPhase::Queued;
        b_deleted.intake_error = None;
        commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &b_deleted, None, None).unwrap();

        // (a3) External executor binding with non-null execution_id stays linked and fixing.
        let mut b_ext = FlywheelBinding::from_source_item(
            &sample_item("feedback", "fb-ext", "fb:ext", SourceItemKind::Feedback, now),
            TriageState::Accepted {
                accepted_by: "human:owner".into(),
                accepted_at: now,
                accepted_revision: "rev-fb-ext".into(),
            },
            Some("ExternalRunner"),
            now,
        );
        b_ext.execution_id = Some("ext-99".into());
        b_ext.execution_phase = ExecutionPhase::InProgress;
        b_ext.intake_error = None;
        commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &b_ext, None, None).unwrap();

        // (b) Duplicate EFF-UI-07 bindings sharing the same dedup_key (occ-1 linked, occ-2 duplicate).
        let eff_dk = "health:ui-efficiency:rule:EFF-UI-07";
        let mut eff_1 = FlywheelBinding::from_source_item(
            &sample_item(
                "health:ui-efficiency",
                "EFF-UI-07",
                eff_dk,
                SourceItemKind::Custom("health_finding".into()),
                now,
            ),
            TriageState::Accepted {
                accepted_by: "human:owner".into(),
                accepted_at: now,
                accepted_revision: "rev-EFF-UI-07".into(),
            },
            Some("impromptu"),
            now,
        );
        eff_1.execution_id = Some("task-eff-live".into());
        eff_1.execution_phase = ExecutionPhase::InProgress;
        eff_1.intake_error = None;
        commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &eff_1, None, None).unwrap();

        let eff_2 = FlywheelBinding::from_source_item(
            &sample_item(
                "health:ui-efficiency",
                "EFF-UI-07:occ-2",
                eff_dk,
                SourceItemKind::Custom("health_finding".into()),
                now + 100,
            ),
            TriageState::Pending {
                re_triage_reason: None,
                prior_revision: None,
            },
            Some("impromptu"),
            now + 100,
        );
        commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &eff_2, None, None).unwrap();
        // Seed an escalated canonical Decision on the losing health binding (P2.1).
        let eff_2_spec = build_triage_decision_spec(store.as_hooked_backend().as_ref(), &eff_2).unwrap();
        let (dec_pre, dec_ops) =
            build_canonical_flywheel_decision_ops(&caller, eff_2_spec, now + 100).unwrap();
        store.commit_as(&caller, &[dec_pre], &dec_ops).unwrap();
        assert_eq!(
            list_pending_flywheel_decisions_for_target(store.as_hooked_backend().as_ref(), &eff_2.binding_id)
                .unwrap()
                .len(),
            1
        );
        // Deleted local task stays a candidate before reconciliation (P2.4 parity with missing).
        assert_eq!(
            find_live_binding_by_dedup_key(store.as_hooked_backend().as_ref(), "feedback", "fb:del", Some(&cfg))
                .unwrap()
                .map(|(_, b)| b.binding_id),
            Some(b_deleted.binding_id.clone())
        );
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("flywheel_health_snapshot:ui-efficiency".into()),
                    tags: vec!["flywheel_health_snapshot".into()],
                    body: json!({
                        "suite_id": "ui-efficiency",
                        "open_violations": [{
                            "fingerprint": "fp-eff-07",
                            "gate_id": "EFF-UI-07",
                            "binding_id": eff_2.binding_id,
                        }]
                    }),
                    expected_version: None,
                },
            )
            .unwrap();

        // (c) Feedback binding attached to a leaf subtask gets reparented to its outcome container.
        let mut fb_leaf = FlywheelBinding::from_source_item(
            &sample_item("feedback", "fb-leaf", "fb:leaf", SourceItemKind::Feedback, now),
            TriageState::Accepted {
                accepted_by: "human:owner".into(),
                accepted_at: now,
                accepted_revision: "rev-fb-leaf".into(),
            },
            Some("impromptu"),
            now,
        );
        fb_leaf.execution_id = Some("task-leaf-gate".into());
        fb_leaf.execution_phase = ExecutionPhase::Queued;
        fb_leaf.intake_error = None;
        commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &fb_leaf, None, None).unwrap();
        // Write-time invariant: commit_binding_cas immediately attaches to the parent container.
        assert_eq!(
            store.node_get(&fb_leaf.binding_id).unwrap().unwrap().body["execution_id"],
            "task-container-1"
        );
        // Overwrite with a raw legacy leaf-bound row to also verify reconciliation reparenting.
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(fb_leaf.binding_id.clone()),
                    tags: fb_leaf.node_tags(),
                    body: serde_json::to_value(&fb_leaf).unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();

        // Origin lookup finds container via `derived_from` edge.
        let mut fb_origin = FlywheelBinding::from_source_item(
            &sample_item("feedback", "fb-orig", "fb:orig", SourceItemKind::Feedback, now),
            TriageState::Pending {
                re_triage_reason: None,
                prior_revision: None,
            },
            Some("impromptu"),
            now,
        );
        fb_origin.metadata = json!({ "origin_message_id": "msg-fb-origin" });
        assert_eq!(
            find_feedback_origin_container(store.as_hooked_backend().as_ref(), &fb_origin).unwrap().as_deref(),
            Some("task-container-1")
        );

        let report = reconcile_bindings_integrity(store.as_hooked_backend().as_ref(), &caller, &cfg, now + 500).unwrap();
        assert_eq!(report.queued_for_intake, 1);
        assert_eq!(report.missing_or_deleted_reconciled, 2);
        assert_eq!(report.deduped, 1);
        assert_eq!(report.reparented_feedback, 1);

        let null_node = store.node_get(&fresh_null.binding_id).unwrap().unwrap();
        assert!(null_node.tags.contains(&"triage:queued_for_intake".to_string()));
        assert!(!null_node.tags.contains(&"triage:accepted".to_string()));
        assert!(null_node.body["intake_error"].as_str().is_some_and(|s| !s.is_empty()));

        for (bid, gone_tid) in [
            (&b_missing.binding_id, "task-does-not-exist"),
            (&b_deleted.binding_id, "task-deleted"),
        ] {
            let n = store.node_get(bid).unwrap().unwrap();
            assert!(n.tags.contains(&"triage:queued_for_intake".to_string()), "{bid}");
            assert!(n.body.get("execution_id").is_none_or(Value::is_null), "{bid}");
            assert_eq!(n.body["metadata"][MISSING_EXECUTION_ID_KEY], gone_tid);
            assert!(n.body["intake_error"].as_str().unwrap().contains(gone_tid));
        }

        let ext_node = store.node_get(&b_ext.binding_id).unwrap().unwrap();
        assert_eq!(ext_node.body["execution_id"], "ext-99");
        assert!(ext_node.tags.contains(&"triage:accepted".to_string()));

        let (_, eff_winner) =
            find_live_binding_by_dedup_key(store.as_hooked_backend().as_ref(), "health:ui-efficiency", eff_dk, Some(&cfg))
                .unwrap()
                .expect("winner remains live");
        assert_eq!(eff_winner.binding_id, eff_1.binding_id);
        let eff_2_node = store.node_get(&eff_2.binding_id).unwrap().unwrap();
        let eff_2_after: FlywheelBinding = serde_json::from_value(eff_2_node.body).unwrap();
        assert!(eff_2_after.execution_phase.is_terminal());
        assert!(
            list_pending_flywheel_decisions_for_target(store.as_hooked_backend().as_ref(), &eff_2.binding_id)
                .unwrap()
                .is_empty(),
            "dedup-cancelled health loser must close its open canonical Decision"
        );
        let snap_node = store
            .node_get("flywheel_health_snapshot:ui-efficiency")
            .unwrap()
            .unwrap();
        assert_eq!(
            snap_node.body["open_violations"][0]["binding_id"],
            eff_1.binding_id
        );

        let fb_after = store.node_get(&fb_leaf.binding_id).unwrap().unwrap();
        assert_eq!(fb_after.body["execution_id"], "task-container-1");

        // Second pass is strictly idempotent.
        let again = reconcile_bindings_integrity(store.as_hooked_backend().as_ref(), &caller, &cfg, now + 1000).unwrap();
        assert_eq!(
            (
                again.queued_for_intake,
                again.missing_or_deleted_reconciled,
                again.deduped,
                again.reparented_feedback
            ),
            (0, 0, 0, 0)
        );

        // `build_triage_list_payload` counts only the 3 real linked bindings (ext, eff_1, fb_leaf).
        let payload =
            crate::triage_hot::build_triage_list_payload(store.as_hooked_backend().as_ref(), &cfg, Some("fixing"), None)
                .unwrap();
        assert_eq!(payload["triage_counts"]["fixing"], 3);
        assert_eq!(payload["counts"]["queued_for_intake"], 3);
    }

    #[tokio::test]
    async fn s5a_feedback_skips_terminal_containers_on_lookup_reparent_and_dispatch() {
        use crate::executor::{FlywheelExecutor, ImpromptuExecutor};
        use impromptu_store::NodePutReq;

        let store = impromptu_store::in_memory_store();
        let owner = Caller::new("human:owner");
        let caller = Caller::new("flywheel");
        let now = 1_750_000_000_000i64;

        for (id, tags, body) in [
            ("thread-closed", vec!["message"], json!({ "text": "Old thread" })),
            (
                "task-c-done",
                vec!["task", "task:container", "status:done"],
                json!({
                    "title": "Done container",
                    "status": "done",
                    "rollup": { "leaf_done": 4, "leaf_total": 4 }
                }),
            ),
            (
                "task-c-cancelled",
                vec!["task", "task:container", "status:cancelled"],
                json!({
                    "title": "Cancelled container",
                    "status": "cancelled",
                    "rollup": { "leaf_done": 0, "leaf_total": 2 }
                }),
            ),
            (
                "task-leaf-open-under-done",
                vec!["task", "status:todo"],
                json!({
                    "title": "Open follow-up leaf",
                    "status": "todo",
                    "parent_task_id": "task-c-done"
                }),
            ),
        ] {
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: tags.into_iter().map(str::to_string).collect(),
                        body,
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        store
            .commit_as(
                &owner,
                &[],
                &[
                    CommitOp::PutEdge {
                        src: "task-c-done".into(),
                        dst: Handle::Node("thread-closed".into()),
                        kind: Some("derived_from".into()),
                        actor: owner.principal.clone(),
                    },
                    CommitOp::PutEdge {
                        src: "task-c-cancelled".into(),
                        dst: Handle::Node("thread-closed".into()),
                        kind: Some("derived_from".into()),
                        actor: owner.principal.clone(),
                    },
                ],
            )
            .unwrap();

        // Non-terminal leaf must not be reparented onto a terminal container.
        assert_eq!(
            resolve_parent_outcome_container(store.as_hooked_backend().as_ref(), "task-leaf-open-under-done").unwrap(),
            None
        );

        // New feedback referencing a closed container via metadata or thread origin returns None.
        let mut fb_meta = FlywheelBinding::from_source_item(
            &sample_item("feedback", "fb-meta-closed", "fb:meta-closed", SourceItemKind::Feedback, now),
            TriageState::Pending {
                re_triage_reason: None,
                prior_revision: None,
            },
            Some("impromptu"),
            now,
        );
        fb_meta.metadata = json!({ "container_task_id": "task-c-cancelled" });
        assert_eq!(find_feedback_origin_container(store.as_hooked_backend().as_ref(), &fb_meta).unwrap(), None);

        let mut fb_new = FlywheelBinding::from_source_item(
            &sample_item("feedback", "fb-new-in-closed", "fb:new-in-closed", SourceItemKind::Feedback, now),
            TriageState::Accepted {
                accepted_by: "human:owner".into(),
                accepted_at: now,
                accepted_revision: "rev-fb-new-in-closed".into(),
            },
            Some("impromptu"),
            now,
        );
        fb_new.metadata = json!({ "origin_thread_id": "thread-closed" });
        assert_eq!(find_feedback_origin_container(store.as_hooked_backend().as_ref(), &fb_new).unwrap(), None);
        commit_binding_cas(store.as_hooked_backend().as_ref(), &caller, &fb_new, None, None).unwrap();

        // Dispatch creates a fresh task instead of swallowing feedback into the closed container.
        let exec = ImpromptuExecutor::new("impromptu");
        let handle = exec.dispatch(store.as_hooked_backend().as_ref(), &owner, &fb_new).await.unwrap();
        assert_ne!(handle.execution_id, "task-c-done");
        assert_ne!(handle.execution_id, "task-c-cancelled");
        let created = store.node_get(&handle.execution_id).unwrap().expect("fresh task created");
        assert!(!is_task_node_terminal(&created));
    }
}
