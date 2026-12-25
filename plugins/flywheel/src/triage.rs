//! Typed flywheel intake, fail-closed human triage state machine, and Store binding ledger.

use crate::channel::query_all_nodes_by_tag;
use crate::config::{FlywheelConfig, TriageMode};
pub use impromptu_store::is_human_principal;
use impromptu_store::{Caller, CommitError, CommitOp, Node, Precondition, Store, epoch_now_ms};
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triage_audit: Vec<TriageAuditEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_url: Option<String>,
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
        Self {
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
            triage_audit: Vec::new(),
            executor_name: default_executor.map(str::to_string),
            execution_id: None,
            execution_url: None,
            execution_phase: ExecutionPhase::AwaitingTriage,
            last_reported_phase: None,
            progress_comment_key,
            landed_ref: None,
            landed_reported: false,
            pending_oss_commit: false,
            metadata: item.metadata.clone(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        }
    }

    pub fn node_tags(&self) -> Vec<String> {
        let triage_tag = if self.execution_phase.is_terminal()
            && matches!(
                self.triage_state,
                TriageState::Pending { .. } | TriageState::Deferred { .. }
            ) {
            "resolved"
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
            impromptu_store::backend::STORE_PRINCIPAL | "anonymous" | "unknown"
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
                    b.last_reported_phase = None;
                    b.execution_phase = ExecutionPhase::AwaitingTriage;
                    b.landed_ref = None;
                    b.landed_reported = false;
                    b.pending_oss_commit = false;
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

pub fn load_all_bindings(store: &Store) -> Result<Vec<(Node, FlywheelBinding)>, String> {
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
    store: &Store,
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
    store: &Store,
    caller: &Caller,
    binding: &FlywheelBinding,
    expected_version: Option<u64>,
    trace_event: Option<(&str, Value)>,
) -> Result<(), String> {
    commit_binding_cas_seq(store, caller, binding, expected_version, trace_event).map(|_| ())
}

pub(crate) fn commit_binding_cas_seq(
    store: &Store,
    caller: &Caller,
    binding: &FlywheelBinding,
    expected_version: Option<u64>,
    trace_event: Option<(&str, Value)>,
) -> Result<u64, String> {
    let body = serde_json::to_value(binding)
        .map_err(|e| format!("serialize flywheel_binding '{}': {e}", binding.binding_id))?;
    let mut ops = vec![CommitOp::PutNode {
        id: Some(binding.binding_id.clone()),
        tags: binding.node_tags(),
        owner: caller.principal.clone(),
        body,
    }];
    if let Some((kind, payload)) = trace_event {
        let event_actor = payload
            .get("actor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&caller.principal)
            .to_string();
        ops.push(CommitOp::EmitEvent {
            kind: kind.to_string(),
            actor: event_actor,
            target: binding.binding_id.clone(),
            payload,
        });
    }
    let preconditions: Vec<Precondition> = expected_version
        .into_iter()
        .map(|expected| Precondition::NodeVersion {
            id: binding.binding_id.clone(),
            expected,
        })
        .collect();
    store
        .commit_as(caller, &preconditions, &ops)
        .map(|res| res.head_seq)
        .map_err(|e| e.to_string())
}

/// Applies a [`TriageReq`] against Store bindings with human authorization + CAS revision check.
pub fn handle_triage_rpc(
    store: &Store,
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

fn executor_is_external(config: &FlywheelConfig, exec_id: Option<&str>) -> bool {
    let Some(id) = exec_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    config
        .executors
        .iter()
        .find(|e| e.id.trim().eq_ignore_ascii_case(id))
        .is_some_and(|e| e.effective_kind().eq_ignore_ascii_case("external"))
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

fn is_store_task_unclaimed(store: &Store, task: &Node) -> bool {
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
    store: &Store,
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
            find_terminal_execution_ids(store, &all_bindings)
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
            binding.triage_state = TriageState::Accepted {
                accepted_by: actor.clone(),
                accepted_at: now_ms,
                accepted_revision: binding.revision_fingerprint.clone(),
            };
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
            let store_seq = commit_binding_cas_seq(
                store,
                &commit_caller,
                &binding,
                Some(node.version),
                Some((
                    EVENT_TRACE_FLYWHEEL_TRIAGE,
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
                )),
            )
            .map_err(|e| {
                if e.contains("precondition") || e.contains("version") {
                    TriageRpcError::Conflict(e)
                } else {
                    TriageRpcError::Internal(e)
                }
            })?;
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
            binding.updated_at_ms = now_ms;
            let store_seq = commit_binding_cas_seq(
                store,
                &commit_caller,
                &binding,
                Some(node.version),
                Some((
                    EVENT_TRACE_FLYWHEEL_TRIAGE,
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
                )),
            )
            .map_err(|e| {
                if e.contains("precondition") || e.contains("version") {
                    TriageRpcError::Conflict(e)
                } else {
                    TriageRpcError::Internal(e)
                }
            })?;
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
            binding.updated_at_ms = now_ms;
            let store_seq = commit_binding_cas_seq(
                store,
                &commit_caller,
                &binding,
                Some(node.version),
                Some((
                    EVENT_TRACE_FLYWHEEL_TRIAGE,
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
                )),
            )
            .map_err(|e| {
                if e.contains("precondition") || e.contains("version") {
                    TriageRpcError::Conflict(e)
                } else {
                    TriageRpcError::Internal(e)
                }
            })?;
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
                binding.metadata.get("health_resolved") == Some(&Value::Bool(true));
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
                            owner: task_node.owner.clone(),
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
            binding.execution_phase = ExecutionPhase::AwaitingTriage;
            binding.last_reported_phase = None;
            if let Some(meta) = binding.metadata.as_object_mut() {
                meta.remove("health_resolved");
                meta.remove("resolved_at_ms");
                meta.remove("resolved_rev");
                meta.remove("resolved_by_trigger");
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
            let committed = store
                .commit_as(&commit_caller, &preconds, &ops)
                .map_err(|e| {
                    let msg = e.to_string();
                    if msg.contains("precondition") || msg.contains("version") {
                        TriageRpcError::Conflict(msg)
                    } else {
                        TriageRpcError::Internal(msg)
                    }
                })?;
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

pub(crate) fn serialize_triage_binding_with_labels(
    binding: &FlywheelBinding,
    source_labels: &BTreeMap<String, (String, String)>,
    now_ms: i64,
    include_body: bool,
    config: Option<&FlywheelConfig>,
    health_snapshot: Option<&Value>,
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
                None,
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

    let context = crate::triage_context::build_binding_triage_context(
        binding,
        &source_label,
        re_triage_reason.clone(),
        config,
        health_snapshot,
    );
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
        "body_preview": body_preview_snippet(&binding.body),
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
        "defer_until_ms": defer_until_ms,
        "executor_name": binding.executor_name,
        "execution_id": binding.execution_id,
        "execution_url": safe_exec_url,
        "execution_phase": binding.execution_phase.as_str(),
        "triage_audit": binding.triage_audit,
        "created_at_ms": binding.created_at_ms,
        "updated_at_ms": binding.updated_at_ms,
    });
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
    store: &Store,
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
        .map(|b| serialize_triage_binding(b, config, now_ms));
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

fn fetch_live_nodes_chunked(store: &Store, ids: &[String]) -> Result<Vec<Node>, String> {
    use impromptu_store::backend::MAX_SNAPSHOT_READS;
    use impromptu_store::{StoreRead, StoreReadResult};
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
    store: &Store,
    max_entries: usize,
) -> Result<(Vec<FlywheelBinding>, bool), String> {
    use impromptu_store::NodeQuery;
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

/// Resolves which non-terminal `Accepted` binding `execution_id`s point to deleted or terminal
/// Store task nodes so `triage_counts.fixing` matches `/api/flywheel/dashboard` and `/health` 1:1.
pub fn find_terminal_execution_ids(
    store: &Store,
    bindings: &[FlywheelBinding],
) -> std::collections::HashSet<String> {
    use impromptu_store::backend::MAX_SNAPSHOT_READS;
    use impromptu_store::{StoreRead, StoreReadResult};
    use std::collections::HashSet;
    let mut candidate_ids = Vec::new();
    let mut seen = HashSet::new();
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
            if seen.insert(tid.to_string()) {
                candidate_ids.push(tid.to_string());
            }
        }
    }
    let mut terminal = HashSet::new();
    for chunk in candidate_ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|id| StoreRead::Node { id: id.clone() })
            .collect();
        let Ok(StoreReadResult::Snapshot(snap)) = store.read(StoreRead::Snapshot { reads }) else {
            continue;
        };
        for (id, res) in chunk.iter().zip(snap.results) {
            if let StoreReadResult::Node(Some(node)) = res {
                if node.deleted {
                    terminal.insert(id.clone());
                    continue;
                }
                let status = node
                    .tag_value("status:")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| node.body.get("status").and_then(Value::as_str));
                if status.is_some_and(is_task_status_terminal) {
                    terminal.insert(id.clone());
                }
            }
        }
    }
    terminal
}

/// Returns `true` iff `binding` is `Accepted` with a non-terminal execution/task.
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
        .is_none_or(|id| !terminal_exec_ids.contains(id))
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

#[path = "triage_reconcile.rs"]
mod triage_reconcile;
pub use triage_reconcile::{
    reconcile_after_health_run, reconcile_clean_health_bindings, reconcile_health_run_report,
};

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
}
