use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use impromptu_store::{opt_trimmed_str, CommitOp, Node, Precondition, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::config::{paths_alias_or_nest, FlywheelConfig};
use crate::landing_gate::is_done_status;
use crate::promote_train::{
    build_submit_rebound_patch, check_touched_doc_hygiene, classify_batch_tier,
    classify_presubmit_scope, extract_task_scopes, parse_json_or_summary, run_batch_subcmd,
    run_task_subcmd_with_extra, scopes_overlap, task_pending_cl_str, task_status,
    task_submitted_cl_num, BatchTier, BoxFuture, PreSubmitCheckScope, PromoteCmdError,
    PromoteTrain, SubmitOutcome, SubmitRunReport,
};
use crate::ui_assets::RepoChangedFile;

fn trim_non_empty(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub const EVENT_BATCH_ASSEMBLED: &str = "flywheel.batch.assembled";
pub const EVENT_BATCH_PEELED: &str = "flywheel.batch.peeled";
pub const EVENT_BATCH_VERIFIED: &str = "flywheel.batch.verified";
pub const EVENT_BATCH_SUBMITTED: &str = "flywheel.batch.submitted";
pub const EVENT_BATCH_PROMOTED: &str = "flywheel.batch.promoted";

/// In-memory handoff describing the Batch K promotion currently running on Lane 2 (`promote_lock`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivePromoteBatch {
    pub batch_id: u64,
    pub target_rev: u64,
    pub started_at_ms: i64,
}

/// Durable preparation checkpoint written to `MergeTrainState.active_prep` so an unclean exit
/// during speculative Batch K+1 assembly/verification resets cleanly on next boot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePrepState {
    pub batch_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<u64>,
    pub phase: String,
    #[serde(default)]
    pub candidate_task_ids: Vec<String>,
    pub pid: u32,
    pub started_at_ms: i64,
}

/// Receipt returned after preparing/resetting the isolated integration workspace.
/// `base_rev` records the actual resolved revision (at least any requested floor, or latest
/// `@HEAD` when the adapter advances past it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationPrepReceipt {
    pub workspace_root: PathBuf,
    pub base_rev: Option<u64>,
}

/// Result of running per-candidate disjoint preparation before sequential stack assembly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidatePrepOutcome {
    Ready,
    Conflict {
        conflict_files: Vec<String>,
        error: String,
    },
    TempFail {
        error: String,
    },
    Fatal {
        error: String,
    },
}

/// Result of speculatively stacking one pending approved change onto the Batch K+1 integration tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StackCandidateOutcome {
    Merged {
        rev_id: String,
        changed_files: Vec<String>,
    },
    AlreadySubmitted {
        submitted_cl: u64,
        receipt: Value,
    },
    Conflict {
        conflict_files: Vec<String>,
        error: String,
    },
    TempFail {
        error: String,
    },
    Fatal {
        error: String,
    },
}

/// Result of running combined parallel pre-submit verification checks against the merged Batch K+1 tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyStackOutcome {
    Passed {
        checks: Vec<String>,
        duration_ms: u64,
    },
    Failed {
        failing_check: String,
        error: String,
    },
    TempFail {
        error: String,
    },
}

/// Result of checking whether external `@HEAD` advanced past `base_rev` and rebasing Batch K+1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadRebaseOutcome {
    FastForward {
        head_rev: u64,
    },
    RebasedCleanNoOverlap {
        head_rev: u64,
        external_files: Vec<String>,
    },
    RebasedNeedsReverify {
        head_rev: u64,
        external_files: Vec<String>,
    },
    Conflict {
        head_rev: u64,
        conflicting_task_ids: Vec<String>,
        conflict_files: Vec<String>,
        error: String,
    },
    TempFail {
        error: String,
    },
}

/// Trait abstracting speculative integration-workspace assembly, parallel verification, and
/// `@HEAD` incremental rebasing for `MergeTrainCoordinator`.
pub trait IntegrationWorkspaceOps: Send + Sync {
    /// Resets and prepares the isolated integration workspace to latest `@HEAD`.
    /// `base_rev` is an optional minimum revision floor (never a ceiling/pin that rewinds behind
    /// newer submitted `@HEAD` revisions); `None` requests latest `@HEAD` without exporting a floor.
    fn reset_and_prepare<'a>(
        &'a self,
        base_rev: Option<u64>,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>>;

    fn prepare_candidate_disjoint<'a>(
        &'a self,
        task: &'a Node,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<CandidatePrepOutcome, String>>;

    fn try_stack_candidate<'a>(
        &'a self,
        task: &'a Node,
        prep: &'a IntegrationPrepReceipt,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>>;

    fn verify_merged_stack<'a>(
        &'a self,
        prep: &'a IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        scope: &'a PreSubmitCheckScope,
        touched_files: &'a [String],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>>;

    fn check_head_and_rebase<'a>(
        &'a self,
        base_rev: Option<u64>,
        stacked: &'a [&'a Node],
        touched_files: &'a [String],
        prep: &'a IntegrationPrepReceipt,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>>;
}

/// Default shell-backed implementation delegating to `[flywheel.landing].integration_*` and
/// `pre_submit_verify_cmds`.
#[derive(Debug, Default)]
pub struct ShellIntegrationWorkspaceOps;

impl ShellIntegrationWorkspaceOps {
    fn resolve_repo_root(cfg: &FlywheelConfig) -> PathBuf {
        cfg.workspace
            .root
            .as_deref()
            .and_then(trim_non_empty)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    fn resolve_workspace_root(cfg: &FlywheelConfig) -> Option<PathBuf> {
        cfg.landing
            .integration_workspace_root
            .as_deref()
            .and_then(trim_non_empty)
            .map(PathBuf::from)
    }

    fn base_env(prep: &IntegrationPrepReceipt, cfg: &FlywheelConfig) -> Vec<(&'static str, String)> {
        let mut env = vec![(
            "FLYWHEEL_REPO_ROOT",
            Self::resolve_repo_root(cfg).display().to_string(),
        )];
        if !prep.workspace_root.as_os_str().is_empty() {
            env.push((
                "FLYWHEEL_INTEGRATION_WORKSPACE",
                prep.workspace_root.display().to_string(),
            ));
        }
        if let Some(rev) = prep.base_rev {
            env.push(("FLYWHEEL_BASE_REV", rev.to_string()));
        }
        env
    }
}

fn parse_string_list_field(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter_map(trim_non_empty)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn looks_like_conflict(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("conflict") || lower.contains("merge failed") || lower.contains("already exists")
}

impl IntegrationWorkspaceOps for ShellIntegrationWorkspaceOps {
    fn reset_and_prepare<'a>(
        &'a self,
        base_rev: Option<u64>,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
        Box::pin(async move {
            let repo_root = Self::resolve_repo_root(cfg);
            let explicit_root = Self::resolve_workspace_root(cfg);
            let mut root = explicit_root.clone().unwrap_or_default();
            let mut resolved_rev = base_rev;
            if let Some(argv) = cfg.landing.integration_prepare_cmd.as_ref() {
                let mut env = vec![(
                    "FLYWHEEL_REPO_ROOT",
                    repo_root.display().to_string(),
                )];
                if let Some(ref ws_root) = explicit_root {
                    env.push((
                        "FLYWHEEL_INTEGRATION_WORKSPACE",
                        ws_root.display().to_string(),
                    ));
                }
                if let Some(rev) = base_rev {
                    env.push(("FLYWHEEL_BASE_REV", rev.to_string()));
                }
                let timeout = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
                let out = run_batch_subcmd(argv, &env, "integration_prepare", timeout)
                    .await
                    .map_err(|e| e.message().to_string())?;
                if let Ok(val) = serde_json::from_str::<Value>(&out) {
                    if let Some(ws) = opt_trimmed_str(val.get("workspace_root").and_then(Value::as_str))
                    {
                        root = PathBuf::from(ws);
                    }
                    if let Some(rev) = val.get("base_rev").and_then(Value::as_u64) {
                        resolved_rev = Some(rev);
                    }
                }
            } else if explicit_root.is_none() {
                return Err(
                    "flywheel.landing.integration_workspace_root or integration_prepare_cmd must be configured"
                        .to_string(),
                );
            }
            if !root.as_os_str().is_empty() {
                if cfg.workspace.root.as_deref().and_then(trim_non_empty).is_some()
                    && paths_alias_or_nest(&root.to_string_lossy(), &repo_root.to_string_lossy())
                {
                    return Err(format!(
                        "refusing to run integration workspace inside live repo root: `{}` overlaps `{}`",
                        root.display(),
                        repo_root.display()
                    ));
                }
                if let Some(prom_root) = cfg.promotion.workspace_root.as_deref().and_then(trim_non_empty) {
                    if paths_alias_or_nest(&root.to_string_lossy(), prom_root) {
                        return Err(format!(
                            "refusing to run integration workspace inside promotion workspace root: `{}` overlaps `{prom_root}`",
                            root.display()
                        ));
                    }
                }
            }
            Ok(IntegrationPrepReceipt {
                workspace_root: root,
                base_rev: resolved_rev,
            })
        })
    }

    fn prepare_candidate_disjoint<'a>(
        &'a self,
        task: &'a Node,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<CandidatePrepOutcome, String>> {
        Box::pin(async move {
            let Some(argv) = cfg.landing.pre_submit_guard_cmd.as_ref() else {
                return Ok(CandidatePrepOutcome::Ready);
            };
            let timeout = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
            let scopes = extract_task_scopes(task).join(",");
            let extra = vec![
                (
                    "FLYWHEEL_REPO_ROOT",
                    Self::resolve_repo_root(cfg).display().to_string(),
                ),
                ("FLYWHEEL_FILE_SCOPES", scopes),
            ];
            match run_task_subcmd_with_extra(argv, task, &extra, "pre_submit_guard", timeout).await
            {
                Ok(_) => Ok(CandidatePrepOutcome::Ready),
                Err(PromoteCmdError::TempFail(error)) => Ok(CandidatePrepOutcome::TempFail { error }),
                Err(PromoteCmdError::Fatal(error)) => {
                    if looks_like_conflict(&error) {
                        Ok(CandidatePrepOutcome::Conflict {
                            conflict_files: extract_task_scopes(task),
                            error,
                        })
                    } else {
                        Ok(CandidatePrepOutcome::Fatal { error })
                    }
                }
            }
        })
    }

    fn try_stack_candidate<'a>(
        &'a self,
        task: &'a Node,
        prep: &'a IntegrationPrepReceipt,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
        Box::pin(async move {
            let Some(argv) = cfg.landing.integration_stack_cmd.as_ref() else {
                let rev_id = task_pending_cl_str(task).unwrap_or_else(|| task.id.clone());
                return Ok(StackCandidateOutcome::Merged {
                    rev_id,
                    changed_files: extract_task_scopes(task),
                });
            };
            let mut env = Self::base_env(prep, cfg);
            env.push(("FLYWHEEL_FILE_SCOPES", extract_task_scopes(task).join(",")));
            let timeout = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
            match run_task_subcmd_with_extra(argv, task, &env, "integration_stack", timeout).await {
                Ok(out) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&out) {
                        if let Some(submitted_cl) =
                            val.get("already_submitted_cl").and_then(Value::as_u64)
                        {
                            return Ok(StackCandidateOutcome::AlreadySubmitted {
                                submitted_cl,
                                receipt: val,
                            });
                        }
                        if val.get("conflict").and_then(Value::as_bool) == Some(true) {
                            let conflict_files = parse_string_list_field(&val, "conflict_files");
                            let error = val
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or("merge conflict")
                                .to_string();
                            return Ok(StackCandidateOutcome::Conflict {
                                conflict_files,
                                error,
                            });
                        }
                        let rev_id = opt_trimmed_str(val.get("rev_id").and_then(Value::as_str))
                            .map(str::to_string)
                            .or_else(|| task_pending_cl_str(task))
                            .unwrap_or_else(|| task.id.clone());
                        let mut changed_files = parse_string_list_field(&val, "changed_files");
                        if changed_files.is_empty() {
                            changed_files = extract_task_scopes(task);
                        }
                        return Ok(StackCandidateOutcome::Merged {
                            rev_id,
                            changed_files,
                        });
                    }
                    Ok(StackCandidateOutcome::Merged {
                        rev_id: task_pending_cl_str(task).unwrap_or_else(|| task.id.clone()),
                        changed_files: extract_task_scopes(task),
                    })
                }
                Err(PromoteCmdError::TempFail(error)) => Ok(StackCandidateOutcome::TempFail { error }),
                Err(PromoteCmdError::Fatal(error)) => {
                    if looks_like_conflict(&error) {
                        Ok(StackCandidateOutcome::Conflict {
                            conflict_files: extract_task_scopes(task),
                            error,
                        })
                    } else {
                        Ok(StackCandidateOutcome::Fatal { error })
                    }
                }
            }
        })
    }

    fn verify_merged_stack<'a>(
        &'a self,
        prep: &'a IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        scope: &'a PreSubmitCheckScope,
        touched_files: &'a [String],
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
        Box::pin(async move {
            let started = std::time::Instant::now();
            let mut checks = Vec::new();
            if scope.needs_doc_hygiene_check {
                if let Err(findings) = check_touched_doc_hygiene(&prep.workspace_root, touched_files)
                {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "doc_hygiene".to_string(),
                        error: findings.join("; "),
                    });
                }
                checks.push("doc_hygiene".to_string());
            }

            let has_blocking_health = crate::health::has_enabled_blocking_health_gates(cfg);
            if cfg.landing.pre_submit_verify_cmds.is_empty() && !has_blocking_health {
                return Ok(VerifyStackOutcome::Passed {
                    checks,
                    duration_ms: started.elapsed().as_millis() as u64,
                });
            }

            let repo_files: Vec<RepoChangedFile> = touched_files
                .iter()
                .map(|p| RepoChangedFile {
                    path: p.clone(),
                    is_deletion: false,
                })
                .collect();
            let plugin_roots: Vec<&str> = cfg
                .promotion
                .plugin_roots
                .iter()
                .map(String::as_str)
                .collect();
            let scope_label = match classify_batch_tier(
                (!prep.workspace_root.as_os_str().is_empty()).then_some(prep.workspace_root.as_path()),
                &repo_files,
                &plugin_roots,
            ) {
                BatchTier::DocsOnly => "docs_only",
                BatchTier::UiOnly => "ui_only",
                BatchTier::Binary => "code",
            };
            let task_ids = stacked
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let pending_cls = stacked
                .iter()
                .filter_map(|t| task_pending_cl_str(t))
                .collect::<Vec<_>>()
                .join(",");
            let touched_joined = touched_files.join(",");

            let mut base_env = Self::base_env(prep, cfg);
            base_env.push(("FLYWHEEL_PRESUBMIT_SCOPE", scope_label.to_string()));
            base_env.push(("FLYWHEEL_TOUCHED_FILES", touched_joined));
            base_env.push(("FLYWHEEL_BATCH_TASKS", task_ids));
            base_env.push(("FLYWHEEL_BATCH_CLS", pending_cls));
            let timeout = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));

            let mut join_set: JoinSet<(String, Result<String, PromoteCmdError>)> = JoinSet::new();
            for (idx, argv) in cfg.landing.pre_submit_verify_cmds.iter().enumerate() {
                let label = argv
                    .first()
                    .map(|p| format!("{p}#{idx}"))
                    .unwrap_or_else(|| format!("verify#{idx}"));
                checks.push(label.clone());
                let argv_c = argv.clone();
                let env_c: Vec<(&'static str, String)> = base_env.clone();
                join_set.spawn(async move {
                    let res = run_batch_subcmd(&argv_c, &env_c, &label, timeout).await;
                    (label, res)
                });
            }

            let mut first_fail: Option<(String, String)> = None;
            let mut first_tempfail: Option<String> = None;
            while let Some(joined) = join_set.join_next().await {
                match joined {
                    Ok((_label, Ok(_))) => {}
                    Ok((label, Err(PromoteCmdError::TempFail(e)))) => {
                        if first_tempfail.is_none() {
                            first_tempfail = Some(format!("{label}: {e}"));
                        }
                    }
                    Ok((label, Err(PromoteCmdError::Fatal(e)))) => {
                        if first_fail.is_none() {
                            first_fail = Some((label, e));
                        }
                    }
                    Err(e) => {
                        if first_fail.is_none() {
                            first_fail = Some(("verify_join".to_string(), e.to_string()));
                        }
                    }
                }
            }

            if let Some((failing_check, error)) = first_fail {
                return Ok(VerifyStackOutcome::Failed {
                    failing_check,
                    error,
                });
            }
            if let Some(error) = first_tempfail {
                return Ok(VerifyStackOutcome::TempFail { error });
            }

            // Enforce `gate = "blocking"` health ratchets pre-submit on the staged integration
            // workspace (strictly outside `StoreHooks::commit_gate`).
            let ws_override =
                (!prep.workspace_root.as_os_str().is_empty()).then_some(prep.workspace_root.as_path());
            match crate::health::run_blocking_health_gates_for_workspace(
                cfg,
                ws_override,
                touched_files,
            )
            .await
            {
                Ok(ran) => {
                    if ran > 0 {
                        checks.push("blocking_health_gates".to_string());
                    }
                }
                Err(error) => {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "blocking_health_gates".to_string(),
                        error,
                    });
                }
            }

            Ok(VerifyStackOutcome::Passed {
                checks,
                duration_ms: started.elapsed().as_millis() as u64,
            })
        })
    }

    fn check_head_and_rebase<'a>(
        &'a self,
        base_rev: Option<u64>,
        stacked: &'a [&'a Node],
        touched_files: &'a [String],
        prep: &'a IntegrationPrepReceipt,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
        Box::pin(async move {
            let Some(argv) = cfg.landing.integration_rebase_cmd.as_ref() else {
                return Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(0),
                });
            };
            let task_ids = stacked
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let mut env = Self::base_env(prep, cfg);
            env.push(("FLYWHEEL_BATCH_TASKS", task_ids));
            env.push(("FLYWHEEL_TOUCHED_FILES", touched_files.join(",")));
            let timeout = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
            match run_batch_subcmd(argv, &env, "integration_rebase", timeout).await {
                Ok(out) => {
                    let val: Value = parse_json_or_summary(&out);
                    let head_rev = val
                        .get("head_rev")
                        .and_then(Value::as_u64)
                        .or(base_rev)
                        .unwrap_or(0);
                    let status = opt_trimmed_str(val.get("status").and_then(Value::as_str))
                        .unwrap_or("fast_forward");
                    let external_files = parse_string_list_field(&val, "external_files");
                    match status {
                        "fast_forward" => Ok(HeadRebaseOutcome::FastForward { head_rev }),
                        "rebased_clean_no_overlap" => Ok(HeadRebaseOutcome::RebasedCleanNoOverlap {
                            head_rev,
                            external_files,
                        }),
                        "rebased_needs_reverify" => Ok(HeadRebaseOutcome::RebasedNeedsReverify {
                            head_rev,
                            external_files,
                        }),
                        "conflict" => {
                            let conflicting_task_ids =
                                parse_string_list_field(&val, "conflicting_task_ids");
                            let conflict_files = parse_string_list_field(&val, "conflict_files");
                            let error = val
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or("rebase conflict against @HEAD")
                                .to_string();
                            Ok(HeadRebaseOutcome::Conflict {
                                head_rev,
                                conflicting_task_ids,
                                conflict_files,
                                error,
                            })
                        }
                        _ => {
                            if base_rev.is_some_and(|b| head_rev > b) {
                                if external_files.is_empty()
                                    || scopes_overlap(touched_files, &external_files)
                                {
                                    Ok(HeadRebaseOutcome::RebasedNeedsReverify {
                                        head_rev,
                                        external_files,
                                    })
                                } else {
                                    Ok(HeadRebaseOutcome::RebasedCleanNoOverlap {
                                        head_rev,
                                        external_files,
                                    })
                                }
                            } else {
                                Ok(HeadRebaseOutcome::FastForward { head_rev })
                            }
                        }
                    }
                }
                Err(PromoteCmdError::TempFail(error)) | Err(PromoteCmdError::Fatal(error)) => {
                    Ok(HeadRebaseOutcome::TempFail { error })
                }
            }
        })
    }
}

#[derive(Clone, Debug)]
enum BisectOutcome {
    Isolated { culprit_idx: usize, reason: String },
    TempFail { error: String },
}

#[derive(Clone, Debug)]
struct StackedCandidate {
    task: Node,
    changed_files: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrepareBase {
    /// Request latest `@HEAD` (`None`), enforcing `min_rev` strictly as a lower bound.
    Head { min_rev: Option<u64> },
    /// Request an already-resolved floor revision directly (e.g. rebuild or bisection).
    AtLeast(Option<u64>),
}

/// Speculative Batch K+1 merge-train coordinator owned by Lane 1 (`submit_lock`).
///
/// While Lane 2 promotes Batch K, Lane 1:
/// 1. Prepares disjoint candidates concurrently.
/// 2. Speculatively stacks candidates onto latest `@HEAD` (at least `tip(Batch K)`) in an isolated
///    integration workspace, immediately peeling merge conflicts without halting the rest of the
///    batch.
/// 3. Runs `pre_submit_verify_cmds` concurrently across separate OS processes and isolates any
///    failing batch via binary search culprit peeling.
/// 4. Preempts for newly arrived higher-priority (`P0`) tasks before submit, checks `@HEAD` once
///    for incremental rebase (fast-forwarding or skipping re-verify when external diffs are
///    disjoint), and submits back-to-back via `SubmitRunner`.
pub struct MergeTrainCoordinator<'a> {
    train: &'a PromoteTrain,
    ops: Arc<dyn IntegrationWorkspaceOps>,
}

impl<'a> MergeTrainCoordinator<'a> {
    pub fn new(train: &'a PromoteTrain, ops: Arc<dyn IntegrationWorkspaceOps>) -> Self {
        Self { train, ops }
    }

    pub async fn run_submit_once(&self, cfg: &FlywheelConfig) -> Result<SubmitRunReport, String> {
        // Boot recovery if a previous run crashed mid-prep (`active_prep` set in Store).
        self.recover_stale_prep_if_needed(cfg).await?;

        let now_ms = self.store().now_ms();
        let initial_candidates = self.load_ready_candidates(cfg, now_ms)?;
        if initial_candidates.is_empty() {
            return Ok(SubmitRunReport::default());
        }

        let prep_start_ms = self.store().now_ms();
        let mut active_promote_snap = self.train.active_promote_snapshot();
        let (state, _) = self.train.load_state()?;
        let pending_promote_max = self
            .train
            .load_approved_flywheel_tasks_pub(cfg)?
            .iter()
            .filter_map(task_submitted_cl_num)
            .max();
        // Known submitted revisions are strictly a lower bound, never a pin: external commits (or
        // a newer submitted batch awaiting promotion) may have advanced `@HEAD` past Lane 2's
        // active or last promoted revision.
        let min_base_rev = [
            active_promote_snap.as_ref().map(|ap| ap.target_rev),
            pending_promote_max,
            Some(state.last_promoted_rev),
        ]
        .into_iter()
        .flatten()
        .filter(|&rev| rev > 0)
        .max();
        let batch_id = self.train.next_batch_seq();

        self.set_active_prep(Some(ActivePrepState {
            batch_id,
            base_rev: min_base_rev,
            phase: "assembling".to_string(),
            candidate_task_ids: initial_candidates.iter().map(|t| t.id.clone()).collect(),
            pid: std::process::id(),
            started_at_ms: prep_start_ms,
        }))?;

        let result = self
            .run_pipeline_inner(
                batch_id,
                min_base_rev,
                prep_start_ms,
                &mut active_promote_snap,
                initial_candidates,
                cfg,
            )
            .await;

        let _ = self.set_active_prep(None);
        result
    }

    fn store(&self) -> &Store {
        self.train.store_ref()
    }

    async fn recover_stale_prep_if_needed(&self, cfg: &FlywheelConfig) -> Result<(), String> {
        if self.train.is_boot_recovered() {
            return Ok(());
        }
        let (mut state, ver) = self.train.load_merge_train_state()?;
        if let Some(stale) = state.active_prep.take() {
            let _ = self.ops.reset_and_prepare(None, cfg).await;
            state.updated_at_ms = self.store().now_ms();
            let _ = self.train.save_merge_train_state(&state, ver);
            let _ = self.train.emit_flywheel_event_pub(
                "trace.flywheel_promote_train",
                &format!("batch:{}", stale.batch_id),
                json!({
                    "action": "boot_reset_stale_prep",
                    "batch_id": stale.batch_id,
                    "stale_phase": stale.phase,
                    "candidate_task_ids": stale.candidate_task_ids,
                }),
            );
        }
        self.train.mark_boot_recovered(state.next_batch_seq);
        Ok(())
    }

    fn set_active_prep(&self, prep: Option<ActivePrepState>) -> Result<(), String> {
        let (mut state, ver) = self.train.load_merge_train_state()?;
        state.active_prep = prep;
        state.next_batch_seq = self.train.current_batch_seq();
        state.updated_at_ms = self.store().now_ms();
        self.train.save_merge_train_state(&state, ver)?;
        Ok(())
    }

    fn load_ready_candidates(
        &self,
        cfg: &FlywheelConfig,
        now_ms: i64,
    ) -> Result<Vec<Node>, String> {
        let tasks = self.train.load_approved_flywheel_tasks_pub(cfg)?;
        Ok(tasks
            .into_iter()
            .filter(|t| {
                if task_submitted_cl_num(t).is_some()
                    || crate::landing_gate::is_exempt_from_landing_gate(&t.tags, &t.body)
                    || task_pending_cl_str(t).is_none()
                {
                    return false;
                }
                let next_retry = t
                    .body
                    .get("submit_next_retry_at_ms")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                next_retry <= now_ms
            })
            .collect())
    }

    async fn run_pipeline_inner(
        &self,
        batch_id: u64,
        min_base_rev: Option<u64>,
        prep_start_ms: i64,
        active_promote_snap: &mut Option<ActivePromoteBatch>,
        initial_candidates: Vec<Node>,
        cfg: &FlywheelConfig,
    ) -> Result<SubmitRunReport, String> {
        let mut report = SubmitRunReport::default();
        let mut peeled_conflicts = 0usize;

        // 1. Disjoint parallel candidate pre-checks (`pre_submit_guard_cmd`).
        let ready_after_prep = self
            .prepare_candidates_disjoint(batch_id, initial_candidates, cfg, &mut report, &mut peeled_conflicts)
            .await?;
        if ready_after_prep.is_empty() {
            return Ok(report);
        }

        // 2. Speculatively stack candidates onto latest `@HEAD` (at least `min_base_rev`) in the
        //    integration workspace, peeling conflicts immediately.
        let (mut prep_receipt, mut stacked) = self
            .assemble_speculative_stack(
                batch_id,
                PrepareBase::Head {
                    min_rev: min_base_rev,
                },
                ready_after_prep,
                cfg,
                &mut report,
                &mut peeled_conflicts,
            )
            .await?;
        if stacked.is_empty() {
            return Ok(report);
        }

        self.refresh_active_promote(active_promote_snap);
        let prep_ms = (self.store().now_ms() - prep_start_ms).max(0) as u64;
        self.emit_batch_event(
            EVENT_BATCH_ASSEMBLED,
            batch_id,
            json!({
                "batch_id": batch_id,
                "base_rev": prep_receipt.base_rev,
                "candidates": stacked.len(),
                "tasks": stacked.iter().map(|s| s.task.id.clone()).collect::<Vec<_>>(),
                "peeled_conflicts": peeled_conflicts,
                "prep_ms": prep_ms,
                "overlap_ms": compute_overlap_ms(
                    prep_start_ms,
                    active_promote_snap.as_ref(),
                    self.train.active_promote_snapshot().is_some(),
                    self.train.last_promote_ended_at_ms(),
                    self.store().now_ms(),
                ),
            }),
        )?;

        // 3. Combined parallel pre-submit verification + binary search culprit peeling.
        let verify_start_ms = self.store().now_ms();
        let _ = self.set_active_prep(Some(ActivePrepState {
            batch_id,
            base_rev: prep_receipt.base_rev,
            phase: "verifying".to_string(),
            candidate_task_ids: stacked.iter().map(|s| s.task.id.clone()).collect(),
            pid: std::process::id(),
            started_at_ms: prep_start_ms,
        }));
        self.verify_and_peel(
            batch_id,
            &mut prep_receipt,
            &mut stacked,
            cfg,
            &mut report,
            &mut peeled_conflicts,
        )
        .await?;
        if stacked.is_empty() {
            return Ok(report);
        }

        // 4. Higher-priority preemption check: if a new P0 (or strictly higher-priority) task
        //    became approved while Batch K+1 was assembling/verifying, prepend it and re-verify
        //    so it lands ahead of lower-priority work.
        if let Some((new_prep, new_stacked)) = self
            .maybe_preempt_for_higher_priority(
                batch_id,
                prep_receipt.base_rev,
                &stacked,
                cfg,
                &mut report,
                &mut peeled_conflicts,
            )
            .await?
        {
            prep_receipt = new_prep;
            stacked = new_stacked;
            if stacked.is_empty() {
                return Ok(report);
            }
            self.verify_and_peel(
                batch_id,
                &mut prep_receipt,
                &mut stacked,
                cfg,
                &mut report,
                &mut peeled_conflicts,
            )
            .await?;
            if stacked.is_empty() {
                return Ok(report);
            }
        }

        // 5. Instant `@HEAD` check & incremental rebase.
        let _ = self.set_active_prep(Some(ActivePrepState {
            batch_id,
            base_rev: prep_receipt.base_rev,
            phase: "rebasing".to_string(),
            candidate_task_ids: stacked.iter().map(|s| s.task.id.clone()).collect(),
            pid: std::process::id(),
            started_at_ms: prep_start_ms,
        }));
        let mut head_rebased = false;
        let touched_before_rebase = collect_touched_files(&stacked);
        let stacked_refs: Vec<&Node> = stacked.iter().map(|s| &s.task).collect();
        match self
            .ops
            .check_head_and_rebase(
                prep_receipt.base_rev,
                &stacked_refs,
                &touched_before_rebase,
                &prep_receipt,
                cfg,
            )
            .await?
        {
            HeadRebaseOutcome::FastForward { head_rev } => {
                if head_rev > 0 && prep_receipt.base_rev.is_none_or(|b| head_rev > b) {
                    prep_receipt.base_rev = Some(head_rev);
                }
            }
            HeadRebaseOutcome::RebasedCleanNoOverlap { head_rev, .. } => {
                prep_receipt.base_rev =
                    Some(prep_receipt.base_rev.map_or(head_rev, |b| b.max(head_rev)));
                head_rebased = true;
            }
            HeadRebaseOutcome::RebasedNeedsReverify { head_rev, .. } => {
                prep_receipt.base_rev =
                    Some(prep_receipt.base_rev.map_or(head_rev, |b| b.max(head_rev)));
                head_rebased = true;
                self.verify_and_peel(
                    batch_id,
                    &mut prep_receipt,
                    &mut stacked,
                    cfg,
                    &mut report,
                    &mut peeled_conflicts,
                )
                .await?;
            }
            HeadRebaseOutcome::Conflict {
                head_rev,
                conflicting_task_ids,
                conflict_files,
                error,
            } => {
                prep_receipt.base_rev =
                    Some(prep_receipt.base_rev.map_or(head_rev, |b| b.max(head_rev)));
                head_rebased = true;
                if !conflicting_task_ids.is_empty() {
                    let peel_ids: BTreeSet<String> = conflicting_task_ids.into_iter().collect();
                    let mut kept = Vec::with_capacity(stacked.len());
                    for item in stacked {
                        if peel_ids.contains(&item.task.id) {
                            self.peel_candidate(
                                batch_id,
                                &item.task,
                                &conflict_files,
                                &format!("@HEAD rebase conflict: {error}"),
                                &mut report,
                                &mut peeled_conflicts,
                            )?;
                        } else {
                            kept.push(item);
                        }
                    }
                    stacked = kept;
                }
                if !stacked.is_empty() {
                    let rebuilt = self
                        .rebuild_stack(
                            batch_id,
                            prep_receipt.base_rev,
                            &stacked,
                            cfg,
                            &mut report,
                            &mut peeled_conflicts,
                        )
                        .await?;
                    prep_receipt = rebuilt.0;
                    stacked = rebuilt.1;
                    if !stacked.is_empty() {
                        self.verify_and_peel(
                            batch_id,
                            &mut prep_receipt,
                            &mut stacked,
                            cfg,
                            &mut report,
                            &mut peeled_conflicts,
                        )
                        .await?;
                    }
                }
            }
            HeadRebaseOutcome::TempFail { error } => {
                for item in &stacked {
                    self.train.apply_submit_outcome(
                        &item.task,
                        SubmitOutcome::TempFail {
                            error: error.clone(),
                        },
                        cfg,
                        &mut report,
                    )?;
                }
                return Ok(report);
            }
        }
        if stacked.is_empty() {
            return Ok(report);
        }

        self.refresh_active_promote(active_promote_snap);
        let verify_ms = (self.store().now_ms() - verify_start_ms).max(0) as u64;
        self.emit_batch_event(
            EVENT_BATCH_VERIFIED,
            batch_id,
            json!({
                "batch_id": batch_id,
                "base_rev": prep_receipt.base_rev,
                "candidates": stacked.len(),
                "tasks": stacked.iter().map(|s| s.task.id.clone()).collect::<Vec<_>>(),
                "peeled_conflicts": peeled_conflicts,
                "prep_ms": prep_ms,
                "verify_ms": verify_ms,
                "head_rebased": head_rebased,
                "overlap_ms": compute_overlap_ms(
                    prep_start_ms,
                    active_promote_snap.as_ref(),
                    self.train.active_promote_snapshot().is_some(),
                    self.train.last_promote_ended_at_ms(),
                    self.store().now_ms(),
                ),
            }),
        )?;

        // 6. Submit green batch back-to-back via `SubmitRunner` (concurrent across disjoint scopes,
        //    serializing overlapping scopes in stack order).
        let submit_start_ms = self.store().now_ms();
        let submitted_cls = self
            .submit_green_batch(stacked, cfg, &mut report)
            .await?;

        self.refresh_active_promote(active_promote_snap);
        let submit_ms = (self.store().now_ms() - submit_start_ms).max(0) as u64;
        let overlap_ms = compute_overlap_ms(
            prep_start_ms,
            active_promote_snap.as_ref(),
            self.train.active_promote_snapshot().is_some(),
            self.train.last_promote_ended_at_ms(),
            self.store().now_ms(),
        );
        let max_cl = submitted_cls.iter().copied().max();
        if !submitted_cls.is_empty() {
            self.emit_batch_event(
                EVENT_BATCH_SUBMITTED,
                batch_id,
                json!({
                    "batch_id": batch_id,
                    "candidates": submitted_cls.len(),
                    "submitted_cls": submitted_cls,
                    "rev": max_cl,
                    "peeled_conflicts": peeled_conflicts,
                    "prep_ms": prep_ms,
                    "verify_ms": verify_ms,
                    "submit_ms": submit_ms,
                    "overlap_ms": overlap_ms,
                }),
            )?;
            self.train.wake_promote_lane();
        }

        Ok(report)
    }

    fn refresh_active_promote(&self, snap: &mut Option<ActivePromoteBatch>) {
        if snap.is_none() {
            *snap = self.train.active_promote_snapshot();
        }
    }

    async fn prepare_candidates_disjoint(
        &self,
        batch_id: u64,
        candidates: Vec<Node>,
        cfg: &FlywheelConfig,
        report: &mut SubmitRunReport,
        peeled_conflicts: &mut usize,
    ) -> Result<Vec<Node>, String> {
        let max_conc = cfg.landing.max_concurrent_submits.clamp(1, 32) as usize;
        let sem = Arc::new(Semaphore::new(max_conc));
        let mut active_scopes: Vec<(String, Vec<String>)> = Vec::new();
        let mut remaining = candidates;
        let mut ready_by_id: BTreeMap<String, Node> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        for n in &remaining {
            order.push(n.id.clone());
        }
        let mut join_set: JoinSet<(Node, Result<CandidatePrepOutcome, String>)> = JoinSet::new();
        let mut first_err: Option<String> = None;

        loop {
            let mut idx = 0;
            while idx < remaining.len() && active_scopes.len() < max_conc {
                let candidate_scopes = extract_task_scopes(&remaining[idx]);
                let overlaps = active_scopes
                    .iter()
                    .any(|(_, active)| scopes_overlap(&candidate_scopes, active));
                if overlaps {
                    idx += 1;
                    continue;
                }
                let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                    break;
                };
                let task = remaining.remove(idx);
                active_scopes.push((task.id.clone(), candidate_scopes));
                let ops = Arc::clone(&self.ops);
                let cfg_c = cfg.clone();
                join_set.spawn(async move {
                    let _permit = permit;
                    let res = ops.prepare_candidate_disjoint(&task, &cfg_c).await;
                    (task, res)
                });
            }

            let Some(res) = join_set.join_next().await else {
                break;
            };
            let (task, outcome_res) = match res {
                Ok(pair) => pair,
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(format!("merge_train prep worker panicked: {err}"));
                    }
                    remaining.clear();
                    continue;
                }
            };
            active_scopes.retain(|(id, _)| id != &task.id);
            match outcome_res {
                Ok(CandidatePrepOutcome::Ready) => {
                    ready_by_id.insert(task.id.clone(), task);
                }
                Ok(CandidatePrepOutcome::Conflict {
                    conflict_files,
                    error,
                }) => {
                    self.peel_candidate(
                        batch_id,
                        &task,
                        &conflict_files,
                        &error,
                        report,
                        peeled_conflicts,
                    )?;
                }
                Ok(CandidatePrepOutcome::TempFail { error }) => {
                    self.train.apply_submit_outcome(
                        &task,
                        SubmitOutcome::TempFail { error },
                        cfg,
                        report,
                    )?;
                }
                Ok(CandidatePrepOutcome::Fatal { error }) => {
                    self.train.apply_submit_outcome(
                        &task,
                        SubmitOutcome::Fatal { error },
                        cfg,
                        report,
                    )?;
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(order
            .into_iter()
            .filter_map(|id| ready_by_id.remove(&id))
            .collect())
    }

    /// Prepares the integration workspace while enforcing any known minimum revision strictly as a
    /// lower bound. If an `@HEAD` prepare reports a revision behind the floor (e.g. replica lag),
    /// retries once with `Some(floor)` and fails closed if the workspace still lags.
    async fn prepare_workspace(
        &self,
        target: PrepareBase,
        cfg: &FlywheelConfig,
    ) -> Result<IntegrationPrepReceipt, String> {
        let (requested, min_rev) = match target {
            PrepareBase::Head { min_rev } => (None, min_rev),
            PrepareBase::AtLeast(rev) => (rev, rev),
        };
        let mut receipt = self.ops.reset_and_prepare(requested, cfg).await?;
        let Some(floor) = min_rev.filter(|&r| r > 0) else {
            return Ok(receipt);
        };
        match receipt.base_rev {
            Some(rev) if rev < floor => {
                if requested != Some(floor) {
                    receipt = self.ops.reset_and_prepare(Some(floor), cfg).await?;
                }
                match receipt.base_rev {
                    Some(r) if r >= floor => Ok(receipt),
                    Some(r) => Err(format!(
                        "integration workspace base_rev {r} lags required minimum revision {floor}"
                    )),
                    None => Err(format!(
                        "integration workspace did not report base_rev after retrying floor {floor} (previous {rev})"
                    )),
                }
            }
            Some(_) => Ok(receipt),
            None => {
                receipt.base_rev = Some(floor);
                Ok(receipt)
            }
        }
    }

    async fn assemble_speculative_stack(
        &self,
        batch_id: u64,
        base: PrepareBase,
        candidates: Vec<Node>,
        cfg: &FlywheelConfig,
        report: &mut SubmitRunReport,
        peeled_conflicts: &mut usize,
    ) -> Result<(IntegrationPrepReceipt, Vec<StackedCandidate>), String> {
        let prep_receipt = self.prepare_workspace(base, cfg).await?;
        let mut stacked = Vec::with_capacity(candidates.len());

        for cand in candidates {
            match self.ops.try_stack_candidate(&cand, &prep_receipt, cfg).await? {
                StackCandidateOutcome::Merged { changed_files, .. } => {
                    let files = if changed_files.is_empty() {
                        extract_task_scopes(&cand)
                    } else {
                        changed_files
                    };
                    stacked.push(StackedCandidate {
                        task: cand,
                        changed_files: files,
                    });
                }
                StackCandidateOutcome::AlreadySubmitted {
                    submitted_cl,
                    receipt,
                } => {
                    self.train.apply_submit_outcome(
                        &cand,
                        SubmitOutcome::Submitted {
                            submitted_cl,
                            receipt,
                        },
                        cfg,
                        report,
                    )?;
                }
                StackCandidateOutcome::Conflict {
                    conflict_files,
                    error,
                } => {
                    self.peel_candidate(
                        batch_id,
                        &cand,
                        &conflict_files,
                        &error,
                        report,
                        peeled_conflicts,
                    )?;
                }
                StackCandidateOutcome::TempFail { error } => {
                    self.train.apply_submit_outcome(
                        &cand,
                        SubmitOutcome::TempFail { error },
                        cfg,
                        report,
                    )?;
                }
                StackCandidateOutcome::Fatal { error } => {
                    self.train.apply_submit_outcome(
                        &cand,
                        SubmitOutcome::Fatal { error },
                        cfg,
                        report,
                    )?;
                }
            }
        }
        Ok((prep_receipt, stacked))
    }

    async fn rebuild_stack(
        &self,
        batch_id: u64,
        base_rev: Option<u64>,
        items: &[StackedCandidate],
        cfg: &FlywheelConfig,
        report: &mut SubmitRunReport,
        peeled_conflicts: &mut usize,
    ) -> Result<(IntegrationPrepReceipt, Vec<StackedCandidate>), String> {
        let nodes: Vec<Node> = items.iter().map(|s| s.task.clone()).collect();
        self.assemble_speculative_stack(
            batch_id,
            PrepareBase::AtLeast(base_rev),
            nodes,
            cfg,
            report,
            peeled_conflicts,
        )
        .await
    }

    async fn verify_and_peel(
        &self,
        batch_id: u64,
        prep: &mut IntegrationPrepReceipt,
        stacked: &mut Vec<StackedCandidate>,
        cfg: &FlywheelConfig,
        report: &mut SubmitRunReport,
        peeled_conflicts: &mut usize,
    ) -> Result<(), String> {
        while !stacked.is_empty() {
            let touched = collect_touched_files(stacked);
            let scope = classify_presubmit_scope(&touched);
            let refs: Vec<&Node> = stacked.iter().map(|s| &s.task).collect();
            match self
                .ops
                .verify_merged_stack(prep, &refs, &scope, &touched, cfg)
                .await?
            {
                VerifyStackOutcome::Passed { .. } => return Ok(()),
                VerifyStackOutcome::TempFail { error } => {
                    for item in stacked.drain(..) {
                        self.train.apply_submit_outcome(
                            &item.task,
                            SubmitOutcome::TempFail {
                                error: error.clone(),
                            },
                            cfg,
                            report,
                        )?;
                    }
                    return Ok(());
                }
                VerifyStackOutcome::Failed {
                    failing_check,
                    error,
                } => {
                    if stacked.len() == 1 {
                        let culprit = stacked.remove(0);
                        self.peel_candidate(
                            batch_id,
                            &culprit.task,
                            &culprit.changed_files,
                            &format!("pre-submit verification `{failing_check}` failed: {error}"),
                            report,
                            peeled_conflicts,
                        )?;
                        return Ok(());
                    }

                    // Binary-search culprit isolation on prefixes `stacked[..=mid]`.
                    let (culprit_idx, culprit_msg) = match self
                        .binary_isolate_culprit(prep, stacked, &failing_check, &error, cfg)
                        .await?
                    {
                        BisectOutcome::Isolated {
                            culprit_idx,
                            reason,
                        } => (culprit_idx, reason),
                        BisectOutcome::TempFail { error } => {
                            for item in stacked.drain(..) {
                                self.train.apply_submit_outcome(
                                    &item.task,
                                    SubmitOutcome::TempFail {
                                        error: error.clone(),
                                    },
                                    cfg,
                                    report,
                                )?;
                            }
                            return Ok(());
                        }
                    };
                    let culprit = stacked.remove(culprit_idx);
                    self.peel_candidate(
                        batch_id,
                        &culprit.task,
                        &culprit.changed_files,
                        &culprit_msg,
                        report,
                        peeled_conflicts,
                    )?;
                    if stacked.is_empty() {
                        return Ok(());
                    }
                    let (rebuilt_prep, rebuilt_stacked) = self
                        .rebuild_stack(
                            batch_id,
                            prep.base_rev,
                            stacked,
                            cfg,
                            report,
                            peeled_conflicts,
                        )
                        .await?;
                    *prep = rebuilt_prep;
                    *stacked = rebuilt_stacked;
                }
            }
        }
        Ok(())
    }

    async fn binary_isolate_culprit(
        &self,
        prep: &IntegrationPrepReceipt,
        stacked: &[StackedCandidate],
        orig_check: &str,
        orig_error: &str,
        cfg: &FlywheelConfig,
    ) -> Result<BisectOutcome, String> {
        let mut lo: usize = 0;
        let mut hi: usize = stacked.len() - 1;
        let mut culprit_msg = format!("pre-submit verification `{orig_check}` failed: {orig_error}");

        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let prefix = &stacked[..=mid];
            let sub_prep = self
                .prepare_workspace(PrepareBase::AtLeast(prep.base_rev), cfg)
                .await?;
            let mut sub_kept = Vec::with_capacity(prefix.len());
            for (i, item) in prefix.iter().enumerate() {
                match self
                    .ops
                    .try_stack_candidate(&item.task, &sub_prep, cfg)
                    .await?
                {
                    StackCandidateOutcome::Merged { changed_files, .. } => {
                        let files = if changed_files.is_empty() {
                            item.changed_files.clone()
                        } else {
                            changed_files
                        };
                        sub_kept.push(StackedCandidate {
                            task: item.task.clone(),
                            changed_files: files,
                        });
                    }
                    StackCandidateOutcome::Conflict { error, .. }
                    | StackCandidateOutcome::Fatal { error } => {
                        culprit_msg = format!("stack build failed during bisection: {error}");
                        hi = i;
                        sub_kept.clear();
                        break;
                    }
                    StackCandidateOutcome::AlreadySubmitted { .. } => {}
                    StackCandidateOutcome::TempFail { error } => {
                        return Ok(BisectOutcome::TempFail { error });
                    }
                }
            }
            if sub_kept.is_empty() {
                continue;
            }
            let touched = collect_touched_files(&sub_kept);
            let scope = classify_presubmit_scope(&touched);
            let refs: Vec<&Node> = sub_kept.iter().map(|s| &s.task).collect();
            match self
                .ops
                .verify_merged_stack(&sub_prep, &refs, &scope, &touched, cfg)
                .await?
            {
                VerifyStackOutcome::Passed { .. } => {
                    lo = mid + 1;
                }
                VerifyStackOutcome::Failed {
                    failing_check,
                    error,
                } => {
                    culprit_msg =
                        format!("isolated by batch bisection (`{failing_check}`): {error}");
                    hi = mid;
                }
                VerifyStackOutcome::TempFail { error } => {
                    return Ok(BisectOutcome::TempFail { error });
                }
            }
        }
        Ok(BisectOutcome::Isolated {
            culprit_idx: lo,
            reason: culprit_msg,
        })
    }

    async fn maybe_preempt_for_higher_priority(
        &self,
        batch_id: u64,
        base_rev: Option<u64>,
        current: &[StackedCandidate],
        cfg: &FlywheelConfig,
        report: &mut SubmitRunReport,
        peeled_conflicts: &mut usize,
    ) -> Result<Option<(IntegrationPrepReceipt, Vec<StackedCandidate>)>, String> {
        let now_ms = self.store().now_ms();
        let current_ids: BTreeSet<&str> = current.iter().map(|s| s.task.id.as_str()).collect();
        let min_existing_prio = current
            .iter()
            .map(|s| task_priority(&s.task))
            .min()
            .unwrap_or(2);
        let latest = self.load_ready_candidates(cfg, now_ms)?;
        let urgent: Vec<Node> = latest
            .into_iter()
            .filter(|t| !current_ids.contains(t.id.as_str()) && task_priority(t) < min_existing_prio)
            .collect();
        if urgent.is_empty() {
            return Ok(None);
        }

        let urgent_prepared = self
            .prepare_candidates_disjoint(batch_id, urgent, cfg, report, peeled_conflicts)
            .await?;
        if urgent_prepared.is_empty() {
            return Ok(None);
        }

        let mut combined = urgent_prepared;
        combined.extend(current.iter().map(|s| s.task.clone()));
        let rebuilt = self
            .assemble_speculative_stack(
                batch_id,
                PrepareBase::Head { min_rev: base_rev },
                combined,
                cfg,
                report,
                peeled_conflicts,
            )
            .await?;
        Ok(Some(rebuilt))
    }

    async fn submit_green_batch(
        &self,
        candidates: Vec<StackedCandidate>,
        cfg: &FlywheelConfig,
        report: &mut SubmitRunReport,
    ) -> Result<Vec<u64>, String> {
        let max_conc = cfg.landing.max_concurrent_submits.clamp(1, 32) as usize;
        let sem = Arc::new(Semaphore::new(max_conc));
        let mut active_scopes: Vec<(String, Vec<String>)> = Vec::new();
        let mut remaining = candidates;
        let mut join_set: JoinSet<(Node, SubmitOutcome)> = JoinSet::new();
        let mut submitted_cls = Vec::new();
        let mut first_err: Option<String> = None;

        loop {
            let mut idx = 0;
            while idx < remaining.len() && active_scopes.len() < max_conc {
                let candidate_scopes = candidate_effective_scopes(&remaining[idx]);
                let overlaps = active_scopes
                    .iter()
                    .any(|(_, active)| scopes_overlap(&candidate_scopes, active));
                if overlaps {
                    idx += 1;
                    continue;
                }
                let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                    break;
                };
                let item = remaining.remove(idx);
                let task = item.task;
                active_scopes.push((task.id.clone(), candidate_scopes));
                let runner = self.train.submit_runner_arc();
                let cfg_c = cfg.clone();
                join_set.spawn(async move {
                    let _permit = permit;
                    let outcome = runner.run_submit(&task, &cfg_c).await;
                    (task, outcome)
                });
            }

            let Some(res) = join_set.join_next().await else {
                break;
            };
            let (task, outcome) = match res {
                Ok(pair) => pair,
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(format!("submit worker panicked: {err}"));
                    }
                    remaining.clear();
                    continue;
                }
            };
            active_scopes.retain(|(id, _)| id != &task.id);
            if let SubmitOutcome::Submitted { submitted_cl, .. } = &outcome {
                submitted_cls.push(*submitted_cl);
            }
            if let Err(err) = self
                .train
                .apply_submit_outcome(&task, outcome, cfg, report)
            {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }

        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(submitted_cls)
    }

    fn peel_candidate(
        &self,
        batch_id: u64,
        task: &Node,
        conflict_files: &[String],
        error: &str,
        report: &mut SubmitRunReport,
        peeled_conflicts: &mut usize,
    ) -> Result<(), String> {
        *peeled_conflicts += 1;
        report.conflicts.push(task.id.clone());
        let Some(latest) = self.store().node_get(&task.id)? else {
            return Ok(());
        };
        if latest.deleted
            || is_done_status(&latest.tags, &latest.body)
            || task_status(&latest).as_deref() != Some("approved")
            || task_submitted_cl_num(&latest).is_some()
        {
            return Ok(());
        }
        let now_ms = self.store().now_ms();
        let mut patch = build_submit_rebound_patch(&latest, error, 0, now_ms);
        if !conflict_files.is_empty() {
            if let Some(obj) = patch.as_object_mut() {
                obj.insert("conflict_files".to_string(), json!(conflict_files));
            }
        }
        let mut ops = vec![
            CommitOp::RemoveTags {
                id: latest.id.clone(),
                tags: vec!["status:approved".to_string()],
                actor: self.train.caller_ref().principal.clone(),
            },
            CommitOp::AddTags {
                id: latest.id.clone(),
                tags: vec!["status:in_progress".to_string()],
                actor: self.train.caller_ref().principal.clone(),
            },
            CommitOp::PatchNode {
                id: latest.id.clone(),
                patch,
                actor: self.train.caller_ref().principal.clone(),
            },
        ];
        self.train.append_task_note_ops_pub(
            &latest,
            &format!(
                "[flywheel] merge-train peeled {} (batch #{batch_id}): {error} (returned to in_progress)",
                latest.id
            ),
            now_ms,
            &mut ops,
        )?;
        self.store()
            .commit_as(
                self.train.caller_ref(),
                &[Precondition::NodeVersion {
                    id: latest.id.clone(),
                    expected: latest.version,
                }],
                &ops,
            )
            .map_err(|e| e.to_string())?;
        self.emit_batch_event(
            EVENT_BATCH_PEELED,
            batch_id,
            json!({
                "batch_id": batch_id,
                "task_id": latest.id,
                "conflict_files": conflict_files,
                "error": error,
            }),
        )?;
        Ok(())
    }

    fn emit_batch_event(&self, kind: &str, batch_id: u64, payload: Value) -> Result<(), String> {
        self.train
            .emit_flywheel_event_pub(kind, &format!("batch:{batch_id}"), payload)
    }
}

fn task_priority(task: &Node) -> i64 {
    task.body
        .get("priority")
        .and_then(Value::as_i64)
        .unwrap_or(2)
}

fn candidate_effective_scopes(item: &StackedCandidate) -> Vec<String> {
    let mut set = BTreeSet::new();
    for f in &item.changed_files {
        if let Some(trimmed) = trim_non_empty(f) {
            set.insert(trimmed.to_string());
        }
    }
    for scope in extract_task_scopes(&item.task) {
        if let Some(trimmed) = trim_non_empty(&scope) {
            set.insert(trimmed.to_string());
        }
    }
    set.into_iter().collect()
}

fn collect_touched_files(stacked: &[StackedCandidate]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in stacked {
        let mut saw_changed = false;
        for f in &item.changed_files {
            if let Some(trimmed) = trim_non_empty(f) {
                set.insert(trimmed.to_string());
                saw_changed = true;
            }
        }
        if !saw_changed {
            for scope in extract_task_scopes(&item.task) {
                if let Some(trimmed) = trim_non_empty(&scope) {
                    set.insert(trimmed.to_string());
                }
            }
        }
    }
    set.into_iter().collect()
}

fn compute_overlap_ms(
    prep_start_ms: i64,
    active_promote: Option<&ActivePromoteBatch>,
    promote_still_active: bool,
    last_promote_ended_at_ms: i64,
    now_ms: i64,
) -> u64 {
    match active_promote {
        Some(ap) => {
            let end_ms = if promote_still_active || last_promote_ended_at_ms < ap.started_at_ms {
                now_ms
            } else {
                now_ms.min(last_promote_ended_at_ms)
            };
            end_ms.saturating_sub(prep_start_ms.max(ap.started_at_ms)).max(0) as u64
        }
        None => 0,
    }
}

/// Helper used by `PromoteTrain::run_promote_once` to clear `active_promote` when leaving Lane 2.
pub(crate) struct ActivePromoteGuard {
    slot: Arc<std::sync::Mutex<Option<ActivePromoteBatch>>>,
    ended_at_ms: Arc<AtomicI64>,
    store: Store,
}

impl ActivePromoteGuard {
    pub fn set(
        slot: &Arc<std::sync::Mutex<Option<ActivePromoteBatch>>>,
        ended_at_ms: &Arc<AtomicI64>,
        store: &Store,
        batch: ActivePromoteBatch,
    ) -> Self {
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(batch);
        }
        Self {
            slot: Arc::clone(slot),
            ended_at_ms: Arc::clone(ended_at_ms),
            store: store.clone(),
        }
    }
}

impl Drop for ActivePromoteGuard {
    fn drop(&mut self) {
        self.ended_at_ms.store(self.store.now_ms(), Ordering::Release);
        if let Ok(mut guard) = self.slot.lock() {
            *guard = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::{in_memory_store, Caller};
    use std::fs;
    use std::path::Path;

    const BROAD_SCOPES: &[&str] = &["ui/**", "plugins/swarm/**", "vendor/plugins/swarm/**"];
    const PLUGIN_ROOTS: &[&str] = &["plugins", "vendor/plugins"];

    fn candidate(id: &str, scopes: &[&str], tags: &[&str], changed: &[&str]) -> StackedCandidate {
        StackedCandidate {
            task: Node {
                id: id.to_string(),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: "agent:lead".to_string(),
                body: json!({
                    "pending_cl": "209",
                    "file_scopes": scopes,
                }),
                version: 1,
                updated_at: 1,
                deleted: false,
            },
            changed_files: changed.iter().map(|f| (*f).to_string()).collect(),
        }
    }

    fn to_repo_files(paths: &[String]) -> Vec<RepoChangedFile> {
        paths
            .iter()
            .map(|p| RepoChangedFile::new(p.clone(), false))
            .collect()
    }

    fn write_fixture(root: &Path, rel: &str, content: &str) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, content).unwrap();
    }

    #[test]
    fn collect_touched_files_preserves_ui_and_docs_tiers_despite_broad_scopes() {
        let tmp = tempfile::tempdir().unwrap();
        write_fixture(tmp.path(), "plugins/swarm/ui/feed.css", ".feed { gap: 4px; }\n");
        write_fixture(tmp.path(), "vendor/plugins/swarm/ui/panel.css", ".panel { gap: 4px; }\n");
        write_fixture(tmp.path(), "README.md", "# Docs\n");

        let ui_item = candidate(
            "t-ui",
            BROAD_SCOPES,
            &["task", "scope:plugins/flywheel/**"],
            &[
                " vendor/plugins/swarm/ui/panel.css ",
                "plugins/swarm/ui/feed.css",
                "",
                "   ",
            ],
        );
        let ui_touched = collect_touched_files(&[ui_item]);
        assert_eq!(
            ui_touched,
            vec!["plugins/swarm/ui/feed.css", "vendor/plugins/swarm/ui/panel.css"]
        );
        let ui_files = to_repo_files(&ui_touched);
        assert_eq!(classify_batch_tier(None, &ui_files, PLUGIN_ROOTS), BatchTier::UiOnly);
        assert_eq!(
            classify_batch_tier(Some(tmp.path()), &ui_files, PLUGIN_ROOTS),
            BatchTier::UiOnly
        );

        let doc_item = candidate("t-doc", BROAD_SCOPES, &["task"], &["README.md"]);
        let doc_touched = collect_touched_files(&[doc_item]);
        assert_eq!(doc_touched, vec!["README.md"]);
        let doc_files = to_repo_files(&doc_touched);
        assert_eq!(classify_batch_tier(None, &doc_files, PLUGIN_ROOTS), BatchTier::DocsOnly);
        assert_eq!(
            classify_batch_tier(Some(tmp.path()), &doc_files, PLUGIN_ROOTS),
            BatchTier::DocsOnly
        );
    }

    #[test]
    fn collect_touched_files_falls_back_to_scopes_only_when_changed_files_empty() {
        let expected_scopes = vec!["plugins/swarm", "ui", "vendor/plugins/swarm"];

        for changed in [&[][..], &["", "   ", "\t"][..]] {
            let item = candidate("t-empty", BROAD_SCOPES, &["task"], changed);
            let touched = collect_touched_files(&[item]);
            assert_eq!(touched, expected_scopes);
            assert_eq!(
                classify_batch_tier(None, &to_repo_files(&touched), PLUGIN_ROOTS),
                BatchTier::Binary
            );
        }

        let ui_item = candidate("t-ui", BROAD_SCOPES, &["task"], &["plugins/swarm/ui/feed.css"]);
        let empty_sibling = candidate("t-fb", &["plugins/feedback/**"], &["task"], &[]);
        assert_eq!(
            collect_touched_files(&[ui_item, empty_sibling]),
            vec!["plugins/feedback", "plugins/swarm/ui/feed.css"]
        );
    }

    #[tokio::test]
    async fn verify_and_peel_emits_exact_scope_and_touched_files_for_broad_scoped_tasks() {
        let tmp = tempfile::tempdir().unwrap();
        let int_ws = tmp.path().join("int_ws");
        let log_path = tmp.path().join("verify.log");
        let script_path = tmp.path().join("verify.sh");
        write_fixture(&int_ws, "plugins/swarm/ui/feed.css", ".feed { gap: 4px; }\n");
        write_fixture(&int_ws, "vendor/plugins/swarm/ui/panel.css", ".panel { gap: 4px; }\n");
        write_fixture(&int_ws, "README.md", "# Docs\n");
        fs::write(
            &script_path,
            format!(
                "#!/bin/sh\nprintf '%s|%s\\n' \"$FLYWHEEL_PRESUBMIT_SCOPE\" \"$FLYWHEEL_TOUCHED_FILES\" > \"{}\"\n",
                log_path.display()
            ),
        )
        .unwrap();

        let mut cfg = FlywheelConfig::default();
        cfg.promotion.plugin_roots = PLUGIN_ROOTS.iter().map(|s| (*s).to_string()).collect();
        cfg.landing.pre_submit_verify_cmds =
            vec![vec!["/bin/sh".to_string(), script_path.display().to_string()]];

        let train = PromoteTrain::new(
            in_memory_store(),
            Caller::new("human:owner"),
            Arc::new(std::sync::RwLock::new(cfg.clone())),
        );
        let coord = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));

        let cases: &[(&str, &[&str], &str)] = &[
            (
                "t-ui",
                &["plugins/swarm/ui/feed.css", "vendor/plugins/swarm/ui/panel.css"],
                "ui_only|plugins/swarm/ui/feed.css,vendor/plugins/swarm/ui/panel.css",
            ),
            ("t-doc", &["README.md"], "docs_only|README.md"),
            ("t-empty", &[], "code|plugins/swarm,ui,vendor/plugins/swarm"),
        ];

        for (id, changed, expected) in cases {
            let mut prep = IntegrationPrepReceipt {
                workspace_root: int_ws.clone(),
                base_rev: Some(100),
            };
            let mut stacked = vec![candidate(id, BROAD_SCOPES, &["task"], changed)];
            let mut report = SubmitRunReport::default();
            let mut peeled = 0;
            coord
                .verify_and_peel(1, &mut prep, &mut stacked, &cfg, &mut report, &mut peeled)
                .await
                .unwrap();
            assert_eq!(peeled, 0, "unexpected peel for {id}: {report:?}");
            assert_eq!(stacked.len(), 1, "expected {id} to remain stacked");
            assert_eq!(fs::read_to_string(&log_path).unwrap().trim(), *expected);
        }
    }
}
