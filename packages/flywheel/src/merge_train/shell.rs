use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use impromptu_core::state::{resolve_store_members_caller_auth, store_members_is_populated};
use impromptu_core::state::{
    controller_of_backend, is_multi_user_backend, owned_agent_namespace_owner, OWNER_HANDLE_DELIM,
};
use impromptu_core::state::{
    is_agent_principal, is_human_principal, normalize_tags, opt_trimmed_str, validate_id,
    CommitPrivilege, CommitProvenance, Node, StoreBackend, StoreBackendExt, DEFAULT_HUMAN_PRINCIPAL, STORE_PRINCIPAL,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::config::{paths_alias_or_nest, FlywheelConfig};
use crate::promote_train::{
    check_touched_doc_hygiene, extract_task_scopes, parse_json_or_summary,
    run_batch_subcmd_cancellable, run_task_subcmd_cancellable, scopes_overlap, task_pending_cl_str,
    BatchTier, BoxFuture, CmdPromoteRunner, PreSubmitCheckScope, PromoteCmdError, PromoteRunner,
    SubcmdError,
};
use crate::proof_receipt::{
    policy_from_config, proof_cache_env_from_config, tasks_in_proof_scope, CheckRunRecord,
    CheckSpec, CheckSuiteSpec, ProofBeginOutcome, ProofRunOutcome,
};
use crate::pure_store::{node_has_any_tag, node_is_revoked};
use impromptu_core::tool::DoorClass;

use super::{
    annotate_transient_retry_exhausted, clamp_to_op_deadline, classify_stack_tier,
    current_op_cancel, is_transient_infra_error, trim_non_empty, CandidatePrepOutcome,
    HeadRebaseOutcome, IntegrationPrepReceipt, IntegrationWorkspaceOps, StackCandidateOutcome,
    VerifyCheckFilter, VerifyStackOutcome, CHECK_BLOCKING_HEALTH_GATES, CHECK_DOC_HYGIENE,
    CHECK_VERIFY_JOIN, TRANSIENT_RETRY_DELAY,
};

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

    pub(super) fn base_env(
        prep: &IntegrationPrepReceipt,
        cfg: &FlywheelConfig,
    ) -> Vec<(&'static str, String)> {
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
    if is_transient_infra_error(msg) {
        return false;
    }
    let lower = msg.to_ascii_lowercase();
    lower.contains("conflict")
        || lower.contains("merge failed")
        || lower.contains("already exists")
}

fn verify_cmd_label(idx: usize, argv: &[String]) -> String {
    argv.first()
        .map(|p| format!("{p}#{idx}"))
        .unwrap_or_else(|| format!("verify#{idx}"))
}

impl ShellIntegrationWorkspaceOps {
    async fn run_reset_and_prepare(
        base_rev: Option<u64>,
        cfg: &FlywheelConfig,
    ) -> Result<IntegrationPrepReceipt, PromoteCmdError> {
        let repo_root = Self::resolve_repo_root(cfg);
        let explicit_root = Self::resolve_workspace_root(cfg);
        let mut root = explicit_root.clone().unwrap_or_default();
        let mut resolved_rev = base_rev;
        if let Some(argv) = cfg.landing.integration_prepare_cmd.as_ref() {
            let mut env = vec![("FLYWHEEL_REPO_ROOT", repo_root.display().to_string())];
            if let Some(ref ws_root) = explicit_root {
                env.push((
                    "FLYWHEEL_INTEGRATION_WORKSPACE",
                    ws_root.display().to_string(),
                ));
            }
            if let Some(rev) = base_rev {
                env.push(("FLYWHEEL_BASE_REV", rev.to_string()));
            }
            let timeout =
                clamp_to_op_deadline(Duration::from_secs(cfg.landing.submit_timeout_secs.max(1)));
            let cancel = current_op_cancel();
            let out = run_batch_subcmd_cancellable(
                argv,
                &env,
                "integration_prepare",
                timeout,
                cancel.as_ref(),
            )
            .await
            .map_err(PromoteCmdError::from)?;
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
            return Err(PromoteCmdError::Fatal(
                "flywheel.landing.integration_workspace_root or integration_prepare_cmd must be configured"
                    .to_string(),
            ));
        }
        if !root.as_os_str().is_empty() {
            if cfg
                .workspace
                .root
                .as_deref()
                .and_then(trim_non_empty)
                .is_some()
                && paths_alias_or_nest(&root.to_string_lossy(), &repo_root.to_string_lossy())
            {
                return Err(PromoteCmdError::Fatal(format!(
                    "refusing to run integration workspace inside live repo root: `{}` overlaps `{}`",
                    root.display(),
                    repo_root.display()
                )));
            }
            if let Some(prom_root) = cfg
                .promotion
                .workspace_root
                .as_deref()
                .and_then(trim_non_empty)
            {
                if paths_alias_or_nest(&root.to_string_lossy(), prom_root) {
                    return Err(PromoteCmdError::Fatal(format!(
                        "refusing to run integration workspace inside promotion workspace root: `{}` overlaps `{prom_root}`",
                        root.display()
                    )));
                }
            }
        }
        Ok(IntegrationPrepReceipt {
            workspace_root: root,
            base_rev: resolved_rev,
        })
    }
}

impl IntegrationWorkspaceOps for ShellIntegrationWorkspaceOps {
    fn reset_and_prepare<'a>(
        &'a self,
        base_rev: Option<u64>,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
        Box::pin(async move {
            Self::run_reset_and_prepare(base_rev, cfg)
                .await
                .map_err(|e| e.message().to_string())
        })
    }

    fn reset_and_prepare_checked<'a>(
        &'a self,
        base_rev: Option<u64>,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, PromoteCmdError>> {
        Box::pin(Self::run_reset_and_prepare(base_rev, cfg))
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
            let timeout =
                clamp_to_op_deadline(Duration::from_secs(cfg.landing.submit_timeout_secs.max(1)));
            let scopes = extract_task_scopes(task).join(",");
            let mut extra = vec![
                (
                    "FLYWHEEL_REPO_ROOT",
                    Self::resolve_repo_root(cfg).display().to_string(),
                ),
                ("FLYWHEEL_FILE_SCOPES", scopes),
            ];
            if tasks_in_proof_scope(cfg, &[task]) {
                extra.extend(proof_cache_env_from_config(cfg));
            }
            let cancel = current_op_cancel();
            match run_task_subcmd_cancellable(
                argv,
                task,
                &extra,
                "pre_submit_guard",
                timeout,
                cancel.as_ref(),
            )
            .await
            .map_err(PromoteCmdError::from)
            {
                Ok(_) => Ok(CandidatePrepOutcome::Ready),
                Err(PromoteCmdError::TempFail(error)) => {
                    Ok(CandidatePrepOutcome::TempFail { error })
                }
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
            let timeout =
                clamp_to_op_deadline(Duration::from_secs(cfg.landing.submit_timeout_secs.max(1)));
            let cancel = current_op_cancel();
            match run_task_subcmd_cancellable(
                argv,
                task,
                &env,
                "integration_stack",
                timeout,
                cancel.as_ref(),
            )
            .await
            {
                Ok(out) => {
                    mark_stack_rollback_state(StackRollbackState::CleanRollback);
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
                            // A candidate that rebases cleanly onto the submitted base and only
                            // collides with an unsubmitted sibling already in this batch stays
                            // approved for the next batch instead of peeling prematurely.
                            if val.get("sibling_only").and_then(Value::as_bool) == Some(true) {
                                let files_note = if conflict_files.is_empty() {
                                    String::new()
                                } else {
                                    format!(" [{}]", conflict_files.join(", "))
                                };
                                return Ok(StackCandidateOutcome::TempFail {
                                    error: format!(
                                        "deferred sibling-only stack conflict (clean on submitted base){files_note}: {error}"
                                    ),
                                });
                            }
                            return Ok(StackCandidateOutcome::Conflict {
                                conflict_files,
                                error,
                            });
                        }
                        let rev_id = opt_trimmed_str(val.get("rev_id").and_then(Value::as_str))
                            .map(str::to_string)
                            .or_else(|| task_pending_cl_str(task))
                            .unwrap_or_else(|| task.id.clone());
                        let (mut changed_files, exact) =
                            parse_exact_string_list_field(&val, "changed_files");
                        if exact {
                            mark_stack_files_exact();
                        } else if changed_files.is_empty() {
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
                Err(SubcmdError::TempFail(error) | SubcmdError::TimedOut(error)) => {
                    mark_stack_rollback_state(StackRollbackState::PotentiallyDirty);
                    Ok(StackCandidateOutcome::TempFail { error })
                }
                Err(SubcmdError::Fatal(error)) => {
                    mark_stack_rollback_state(StackRollbackState::PotentiallyDirty);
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
        Box::pin(run_shell_verify(
            prep,
            stacked,
            scope,
            touched_files,
            VerifyCheckFilter::All,
            cfg,
        ))
    }

    fn verify_stack_check<'a>(
        &'a self,
        prep: &'a IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        scope: &'a PreSubmitCheckScope,
        touched_files: &'a [String],
        check: &'a str,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
        Box::pin(run_shell_verify(
            prep,
            stacked,
            scope,
            touched_files,
            VerifyCheckFilter::Only(check),
            cfg,
        ))
    }

    fn verify_merged_stack_except<'a>(
        &'a self,
        prep: &'a IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        scope: &'a PreSubmitCheckScope,
        touched_files: &'a [String],
        skip_check: &'a str,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
        Box::pin(run_shell_verify(
            prep,
            stacked,
            scope,
            touched_files,
            VerifyCheckFilter::Except(skip_check),
            cfg,
        ))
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
            let timeout =
                clamp_to_op_deadline(Duration::from_secs(cfg.landing.submit_timeout_secs.max(1)));
            let cancel = current_op_cancel();
            match run_batch_subcmd_cancellable(
                argv,
                &env,
                "integration_rebase",
                timeout,
                cancel.as_ref(),
            )
            .await
            .map_err(PromoteCmdError::from)
            {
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
                        "rebased_clean_no_overlap" => {
                            Ok(HeadRebaseOutcome::RebasedCleanNoOverlap {
                                head_rev,
                                external_files,
                            })
                        }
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

    fn diff_rev_range<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        prep: &'a IntegrationPrepReceipt,
        cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Option<Vec<String>>, String>> {
        Box::pin(async move {
            if to_rev <= from_rev {
                return Ok(Some(Vec::new()));
            }
            let has_git_repo = (!prep.workspace_root.as_os_str().is_empty()
                && prep.workspace_root.join(".git").exists())
                || cfg
                    .promotion
                    .workspace_root
                    .as_deref()
                    .and_then(trim_non_empty)
                    .is_some_and(|r| std::path::Path::new(r).join(".git").exists());
            if cfg.promotion.diff_range_cmd.is_none() && !has_git_repo {
                return Ok(None);
            }
            let res = CmdPromoteRunner
                .diff_range(from_rev, to_rev, &[], cfg)
                .await?;
            Ok(Some(res.files.into_iter().map(|f| f.path).collect()))
        })
    }
}

/// Resolves a healthy `sccache` binary on `PATH` when `RUSTC_WRAPPER` is unset, enabling shared
/// compilation caching for OSS Cargo verify commands without overriding explicit caller settings.
pub(super) fn resolve_sccache_wrapper() -> Option<String> {
    if std::env::var_os("RUSTC_WRAPPER").is_some() {
        return None;
    }
    static CACHED_SCCACHE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CACHED_SCCACHE
        .get_or_init(|| {
            let path_env = std::env::var_os("PATH")?;
            for dir in std::env::split_paths(&path_env) {
                if dir.as_os_str().is_empty() {
                    continue;
                }
                let cand = dir.join("sccache");
                if cand.is_file() {
                    if let Ok(out) = std::process::Command::new(&cand).arg("--version").output() {
                        if out.status.success() {
                            return Some(cand.display().to_string());
                        }
                    }
                }
            }
            None
        })
        .clone()
}

async fn run_shell_verify(
    prep: &IntegrationPrepReceipt,
    stacked: &[&Node],
    scope: &PreSubmitCheckScope,
    touched_files: &[String],
    filter: VerifyCheckFilter<'_>,
    cfg: &FlywheelConfig,
) -> Result<VerifyStackOutcome, String> {
    let started = std::time::Instant::now();
    // During single-gate bisection on `doc_hygiene`, a non-empty prefix with zero doc touches
    // trivially satisfies `doc_hygiene` without invoking shell verify commands.
    if filter == VerifyCheckFilter::Only(CHECK_DOC_HYGIENE)
        && !scope.needs_doc_hygiene_check
        && !stacked.is_empty()
    {
        return Ok(VerifyStackOutcome::Passed {
            checks: Vec::new(),
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }

    let run_doc = scope.needs_doc_hygiene_check && filter.includes(CHECK_DOC_HYGIENE);
    let selected_cmds: Vec<(String, &Vec<String>)> = cfg
        .landing
        .pre_submit_verify_cmds
        .iter()
        .enumerate()
        .map(|(idx, argv)| (verify_cmd_label(idx, argv), argv))
        .filter(|(label, _)| filter.includes(label))
        .collect();
    let run_health = crate::health::has_enabled_blocking_health_gates(cfg)
        && filter.includes(CHECK_BLOCKING_HEALTH_GATES);
    if let VerifyCheckFilter::Only(target) = filter {
        if !run_doc && selected_cmds.is_empty() && !run_health {
            return Err(format!(
                "cannot verify unknown or inactive pre-submit check `{target}` on workspace"
            ));
        }
    }

    let mut checks = Vec::new();
    if run_doc {
        if let Err(findings) = check_touched_doc_hygiene(&prep.workspace_root, touched_files) {
            return Ok(VerifyStackOutcome::Failed {
                failing_check: CHECK_DOC_HYGIENE.to_string(),
                error: findings.join("; "),
            });
        }
        checks.push(CHECK_DOC_HYGIENE.to_string());
    }

    let verify_budget = clamp_to_op_deadline(Duration::from_secs(
        cfg.landing.effective_verify_timeout_secs(),
    ));
    let ws_override =
        (!prep.workspace_root.as_os_str().is_empty()).then_some(prep.workspace_root.as_path());
    if !selected_cmds.is_empty() {
        let scope_label = match classify_stack_tier(ws_override, touched_files, cfg) {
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

        let mut sorted_touched: Vec<String> = touched_files
            .iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        sorted_touched.sort();
        sorted_touched.dedup();

        let protected_overrides = current_protected_root_overrides();
        let mut base_env = ShellIntegrationWorkspaceOps::base_env(prep, cfg);
        base_env.push(("FLYWHEEL_PRESUBMIT_SCOPE", scope_label.to_string()));
        base_env.push(("FLYWHEEL_TOUCHED_FILES", touched_files.join(",")));
        if !sorted_touched.is_empty() {
            base_env.push(("IMP_CHANGED_FILES", sorted_touched.join(",")));
        }
        if let Some(wrapper) = resolve_sccache_wrapper() {
            base_env.push(("RUSTC_WRAPPER", wrapper));
        }
        base_env.push(("FLYWHEEL_BATCH_TASKS", task_ids));
        base_env.push(("FLYWHEEL_BATCH_CLS", pending_cls));
        // Always stamp both keys (empty when ungranted) so an ambient daemon-level
        // override can never leak into an unapproved pre-submit verification run.
        base_env.extend(protected_overrides.child_env());
        let in_proof_scope = tasks_in_proof_scope(cfg, stacked);
        if in_proof_scope {
            base_env.extend(proof_cache_env_from_config(cfg));
        }

        let proof_policy = if in_proof_scope {
            policy_from_config(cfg)
        } else {
            None
        };
        let mut cache_hit = false;
        let mut pending_proof = None;
        if let (Some(ref policy), Some(ws)) = (&proof_policy, ws_override) {
            let touched_ctx = sorted_touched.join("\n");
            let specs = selected_cmds
                .iter()
                .map(|(label, argv)| {
                    CheckSpec::new(label.clone(), (*argv).clone())
                        .with_context("scope", scope_label)
                        .with_context("touched_files", touched_ctx.clone())
                })
                .collect();
            let suite = CheckSuiteSpec::new("flywheel.pre_submit", specs);
            let mut overrides = policy.select_env_overrides(&base_env);
            for (key, val) in protected_overrides.active_env() {
                if !overrides.iter().any(|(k, _)| k == key) {
                    overrides.push((key.to_string(), val.to_string()));
                }
            }
            match policy
                .begin_async(ws.to_path_buf(), suite, prep.base_rev, true, overrides)
                .await
            {
                ProofBeginOutcome::Hit(_) => {
                    for (label, _) in &selected_cmds {
                        checks.push(label.clone());
                    }
                    cache_hit = true;
                }
                ProofBeginOutcome::Miss { pending, .. } => {
                    pending_proof = pending;
                }
            }
        }

        if !cache_hit {
            let timeout = if proof_policy.is_some() {
                verify_budget.saturating_sub(started.elapsed())
            } else {
                verify_budget
            };
            if timeout.is_zero() {
                return Ok(VerifyStackOutcome::TempFail {
                    error: format!(
                        "pre_submit_verify timed out after {}s",
                        verify_budget.as_secs().max(1)
                    ),
                    timed_out: true,
                });
            }

            // Cancel in-flight sibling process groups as soon as any gate fails fatally (or if this
            // future is aborted by an outer phase deadline) so a fast failure never blocks on slow
            // sibling test suites and no orphan child PGID outlives workspace teardown.
            struct VerifyCmdResult {
                label: String,
                argv: Vec<String>,
                elapsed_ms: u64,
                result: Result<String, SubcmdError>,
            }
            let cancel =
                current_op_cancel().map_or_else(CancellationToken::new, |p| p.child_token());
            let _cancel_guard = cancel.clone().drop_guard();
            let mut join_set: JoinSet<VerifyCmdResult> = JoinSet::new();
            for (label, argv) in selected_cmds {
                checks.push(label.clone());
                let argv_c = argv.clone();
                let env_c: Vec<(&'static str, String)> = base_env.clone();
                let cancel_c = cancel.clone();
                join_set.spawn(async move {
                    let cmd_started = std::time::Instant::now();
                    let mut result = run_batch_subcmd_cancellable(
                        &argv_c,
                        &env_c,
                        &label,
                        timeout,
                        Some(&cancel_c),
                    )
                    .await;
                    // Retry a single strictly transient exec/lock/infra failure once in place so
                    // healthy sibling verify gates are not cancelled and no false peel runs.
                    if let Err(SubcmdError::Fatal(ref err)) = result {
                        if !cancel_c.is_cancelled() && is_transient_infra_error(err) {
                            let rem = timeout.saturating_sub(cmd_started.elapsed());
                            if rem > Duration::from_millis(2) {
                                let pause = TRANSIENT_RETRY_DELAY.min(rem / 2);
                                tokio::select! {
                                    _ = tokio::time::sleep(pause) => {}
                                    _ = cancel_c.cancelled() => {}
                                }
                            }
                            let retry_rem = timeout.saturating_sub(cmd_started.elapsed());
                            if !retry_rem.is_zero() && !cancel_c.is_cancelled() {
                                result = match run_batch_subcmd_cancellable(
                                    &argv_c,
                                    &env_c,
                                    &label,
                                    retry_rem,
                                    Some(&cancel_c),
                                )
                                .await
                                {
                                    Err(SubcmdError::Fatal(e2)) => Err(SubcmdError::Fatal(
                                        annotate_transient_retry_exhausted(e2),
                                    )),
                                    other => other,
                                };
                            }
                        }
                    }
                    let elapsed_ms =
                        cmd_started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                    VerifyCmdResult {
                        label,
                        argv: argv_c,
                        elapsed_ms,
                        result,
                    }
                });
            }

            let mut first_fail: Option<(String, String)> = None;
            let mut first_tempfail: Option<String> = None;
            let mut first_timeout: Option<String> = None;
            let mut run_records = Vec::new();
            while let Some(joined) = join_set.join_next().await {
                match joined {
                    Ok(VerifyCmdResult {
                        label,
                        argv,
                        elapsed_ms,
                        result: Ok(_),
                    }) => {
                        run_records.push(CheckRunRecord::passed_spec(
                            &CheckSpec::new(label, argv),
                            elapsed_ms,
                        ));
                    }
                    Ok(VerifyCmdResult {
                        label,
                        result: Err(SubcmdError::TempFail(e)),
                        ..
                    }) => {
                        first_tempfail.get_or_insert_with(|| format!("{label}: {e}"));
                    }
                    Ok(VerifyCmdResult {
                        label,
                        result: Err(SubcmdError::TimedOut(e)),
                        ..
                    }) => {
                        first_timeout.get_or_insert_with(|| format!("{label}: {e}"));
                    }
                    Ok(VerifyCmdResult {
                        label,
                        result: Err(SubcmdError::Fatal(e)),
                        ..
                    }) => {
                        first_fail.get_or_insert((label, e));
                        cancel.cancel();
                    }
                    Err(e) => {
                        first_fail
                            .get_or_insert_with(|| (CHECK_VERIFY_JOIN.to_string(), e.to_string()));
                        cancel.cancel();
                    }
                }
            }
            if let Some((failing_check, error)) = first_fail {
                return Ok(VerifyStackOutcome::Failed {
                    failing_check,
                    error,
                });
            }
            // Prefer non-timeout TempFail (e.g. EX_TEMPFAIL infra/lock busy) over a concurrent timeout
            // so the batch defers cleanly instead of shrinking into futile re-runs.
            if let Some(error) = first_tempfail {
                return Ok(VerifyStackOutcome::TempFail {
                    error,
                    timed_out: false,
                });
            }
            if let Some(error) = first_timeout {
                return Ok(VerifyStackOutcome::TempFail {
                    error,
                    timed_out: true,
                });
            }
            if let (Some(policy), Some(pending)) = (proof_policy, pending_proof) {
                let outcome = ProofRunOutcome {
                    checks_run: run_records,
                    checks_skipped: Vec::new(),
                    door_class: DoorClass::Read,
                    touched_paths: sorted_touched,
                    undo_ref: None,
                    tape_seq_range: None,
                };
                if let Err(reason) = policy.commit_async(*pending, outcome).await {
                    eprintln!("[flywheel] skipping pre-submit proof receipt write: {reason}");
                }
            }
        }
    }

    if run_health {
        // Enforce `gate = "blocking"` health ratchets pre-submit on the staged integration
        // workspace (strictly outside `StoreHooks::commit_gate`), bounded by remaining budget.
        let remaining = verify_budget.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(VerifyStackOutcome::TempFail {
                error: format!(
                    "{CHECK_BLOCKING_HEALTH_GATES} timed out after {}s",
                    verify_budget.as_secs().max(1)
                ),
                timed_out: true,
            });
        }
        match tokio::time::timeout(
            remaining,
            crate::health::run_blocking_health_gates_for_workspace(cfg, ws_override, touched_files),
        )
        .await
        {
            Ok(Ok(ran)) if ran > 0 => checks.push(CHECK_BLOCKING_HEALTH_GATES.to_string()),
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                return Ok(VerifyStackOutcome::Failed {
                    failing_check: CHECK_BLOCKING_HEALTH_GATES.to_string(),
                    error,
                });
            }
            Err(_) => {
                return Ok(VerifyStackOutcome::TempFail {
                    error: format!(
                        "{CHECK_BLOCKING_HEALTH_GATES} timed out after {}s",
                        verify_budget.as_secs().max(1)
                    ),
                    timed_out: true,
                });
            }
        }
    }

    Ok(VerifyStackOutcome::Passed {
        checks,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

/// Canonical Store policy node (`kind:policy`) holding RBAC-gated per-task
/// protected-root merge approvals (schema mirrored with `packages/services`
/// `Rbac` to keep plugin crates decoupled).
pub const PROTECTED_ROOT_APPROVALS_NODE_ID: &str = "policy:flywheel.protected_root_approvals";
/// Environment variable unlocking pending `core/` (and `imp/`) edits in `tools/verify/doctor.sh`.
pub const ENV_OWNER_APPROVED_CORE: &str = "IMPROMPTU_OWNER_APPROVED_CORE";
/// Environment variable unlocking strictly pending `imp/` edits in `tools/verify/doctor.sh`.
pub const ENV_OWNER_APPROVED_IMP: &str = "IMPROMPTU_OWNER_APPROVED_IMP";

const POLICY_KIND_TAG: &str = "kind:policy";
/// Provenance tag stamped on artifacts captured from an external Store
/// (mirrored with `packages/swarm` to keep plugin crates decoupled).
const TAG_ORIGIN_EXTERNAL_STORE: &str = "origin:external_store";
const APPROVALS_SCHEMA_VERSION: u32 = 1;
const MAX_APPROVAL_GRANTS: usize = 256;
const MAX_APPROVAL_REASON_BYTES: usize = 512;
const DISALLOWED_LEAD_ROLE_TAGS: &[&str] = &["role:worker", "role:reviewer"];
const RESERVED_PRINCIPAL_TOKENS: &[&str] =
    &["store", "system", "plugin", "agent", "role", "human"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StackRollbackState {
    /// Non-shell or mock adapter did not report explicit subprocess exit status.
    Unspecified,
    /// Subprocess exited 0 (verified clean rollback or clean merge).
    CleanRollback,
    /// Subprocess exited non-zero, timed out, was signalled, or was cancelled and may have left
    /// partial commits/files in the integration workspace.
    PotentiallyDirty,
}

impl StackRollbackState {
    const UNSPECIFIED_RAW: u8 = 0;
    const CLEAN_RAW: u8 = 1;
    const DIRTY_RAW: u8 = 2;

    fn into_u8(self) -> u8 {
        match self {
            Self::Unspecified => Self::UNSPECIFIED_RAW,
            Self::CleanRollback => Self::CLEAN_RAW,
            Self::PotentiallyDirty => Self::DIRTY_RAW,
        }
    }

    fn from_u8(raw: u8) -> Self {
        match raw {
            Self::CLEAN_RAW => Self::CleanRollback,
            Self::DIRTY_RAW => Self::PotentiallyDirty,
            _ => Self::Unspecified,
        }
    }
}

struct StackCallFlags {
    exact_files: AtomicBool,
    rollback: AtomicU8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StackCallMeta {
    pub(super) exact_files: bool,
    pub(super) rollback: StackRollbackState,
}

tokio::task_local! {
    static STACK_CALL_FLAGS: Arc<StackCallFlags>;
    static VERIFY_PROTECTED_ROOT_ENV: ProtectedRootOverrides;
}

/// Verified protected-root override flags authorized for a single stacked
/// `pre_submit_verify_cmds` invocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProtectedRootOverrides {
    pub imp: bool,
    pub core: bool,
}

impl ProtectedRootOverrides {
    pub const NONE: Self = Self {
        imp: false,
        core: false,
    };

    /// Returns both override variables for child subprocess execution, setting
    /// `"1"` strictly when authorized and `""` otherwise to neutralize any
    /// ambient parent-process override.
    pub fn child_env(self) -> [(&'static str, String); 2] {
        [
            (
                ENV_OWNER_APPROVED_CORE,
                if self.core { "1" } else { "" }.to_string(),
            ),
            (
                ENV_OWNER_APPROVED_IMP,
                if self.imp { "1" } else { "" }.to_string(),
            ),
        ]
    }

    /// Returns only active (`"1"`) overrides in sorted key order for
    /// `ProofReceipt` cache-key partitioning.
    pub fn active_env(self) -> Vec<(&'static str, &'static str)> {
        let mut out = Vec::with_capacity(2);
        if self.core {
            out.push((ENV_OWNER_APPROVED_CORE, "1"));
        }
        if self.imp {
            out.push((ENV_OWNER_APPROVED_IMP, "1"));
        }
        out
    }
}

pub(super) async fn capture_stack_call_meta<T>(
    fut: impl Future<Output = T>,
) -> (T, StackCallMeta) {
    let flags = Arc::new(StackCallFlags {
        exact_files: AtomicBool::new(false),
        rollback: AtomicU8::new(StackRollbackState::Unspecified.into_u8()),
    });
    let out = STACK_CALL_FLAGS.scope(Arc::clone(&flags), fut).await;
    let meta = StackCallMeta {
        exact_files: flags.exact_files.load(Ordering::Acquire),
        rollback: StackRollbackState::from_u8(flags.rollback.load(Ordering::Acquire)),
    };
    (out, meta)
}

fn mark_stack_files_exact() {
    let _ = STACK_CALL_FLAGS.try_with(|flags| flags.exact_files.store(true, Ordering::Release));
}

fn mark_stack_rollback_state(state: StackRollbackState) {
    let _ = STACK_CALL_FLAGS
        .try_with(|flags| flags.rollback.store(state.into_u8(), Ordering::Release));
}

pub(super) async fn with_protected_root_overrides<T>(
    overrides: ProtectedRootOverrides,
    fut: impl Future<Output = T>,
) -> T {
    VERIFY_PROTECTED_ROOT_ENV.scope(overrides, fut).await
}

fn current_protected_root_overrides() -> ProtectedRootOverrides {
    VERIFY_PROTECTED_ROOT_ENV
        .try_with(|ov| *ov)
        .unwrap_or(ProtectedRootOverrides::NONE)
}

fn parse_exact_string_list_field(val: &Value, key: &str) -> (Vec<String>, bool) {
    let Some(arr) = val.get(key).and_then(Value::as_array) else {
        return (Vec::new(), false);
    };
    let mut out = Vec::with_capacity(arr.len());
    let mut all_valid = !arr.is_empty();
    for item in arr {
        match item.as_str().and_then(trim_non_empty) {
            Some(s) => out.push(s.to_string()),
            None => all_valid = false,
        }
    }
    (out, all_valid)
}

fn default_approvals_schema_version() -> u32 {
    APPROVALS_SCHEMA_VERSION
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProtectedRoot {
    Core,
    Imp,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalGrant {
    task_id: String,
    origin_message_id: String,
    roots: Vec<ProtectedRoot>,
    granted_by: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    granted_at_ms: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalsDoc {
    #[serde(default = "default_approvals_schema_version")]
    schema_version: u32,
    grants: Vec<ApprovalGrant>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PathRootScan {
    imp: bool,
    core: bool,
    inexact: bool,
}

fn strip_leading_dot_slash(mut s: &str) -> &str {
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s
}

fn scan_rel_path(rel: &str, out: &mut PathRootScan) {
    let clean = strip_leading_dot_slash(rel);
    if clean.is_empty() || clean == "." {
        out.inexact = true;
        return;
    }
    let mut first_seg: Option<&str> = None;
    for seg in clean.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            out.inexact = true;
            return;
        }
        if first_seg.is_none() {
            if seg.bytes().any(|b| matches!(b, b'*' | b'?' | b'[' | b']' | b'{' | b'}')) {
                out.inexact = true;
                return;
            }
            first_seg = Some(seg);
        } else if seg.bytes().any(|b| matches!(b, b'*' | b'?')) {
            out.inexact = true;
        }
    }
    match first_seg {
        Some("imp") => out.imp = true,
        Some("core") => out.core = true,
        Some(_) => {}
        None => out.inexact = true,
    }
}

fn scan_paths(paths: &[String], scope_repos: &[String]) -> PathRootScan {
    let mut out = PathRootScan::default();
    let mut saw_any = false;
    for raw in paths {
        let Some(trimmed) = trim_non_empty(raw) else {
            continue;
        };
        saw_any = true;
        if trimmed.starts_with('/')
            || trimmed.contains('\\')
            || trimmed.chars().any(char::is_control)
        {
            out.inexact = true;
            continue;
        }
        let clean = strip_leading_dot_slash(trimmed);
        scan_rel_path(clean, &mut out);
        for repo in scope_repos {
            let repo_norm = strip_leading_dot_slash(repo.trim()).trim_matches('/');
            if repo_norm.is_empty() {
                continue;
            }
            if clean == repo_norm {
                out.inexact = true;
            } else if let Some(rest) = clean
                .strip_prefix(repo_norm)
                .and_then(|r| r.strip_prefix('/'))
            {
                scan_rel_path(rest, &mut out);
            }
        }
    }
    if !saw_any {
        out.inexact = true;
    }
    out
}

fn is_reserved_token(raw: &str) -> bool {
    raw.eq_ignore_ascii_case(STORE_PRINCIPAL)
        || RESERVED_PRINCIPAL_TOKENS
            .iter()
            .any(|tok| raw.eq_ignore_ascii_case(tok))
}

fn is_canonical_human(principal: &str) -> bool {
    principal == principal.trim()
        && is_human_principal(principal)
        && principal
            .strip_prefix("human:")
            .is_some_and(|bare| !is_reserved_token(bare))
}

fn is_canonical_agent(principal: &str) -> bool {
    principal == principal.trim()
        && is_agent_principal(principal)
        && principal
            .strip_prefix("agent:")
            .is_some_and(|bare| !is_reserved_token(bare))
}

fn validate_exact_id(field: &str, raw: &str) -> Result<(), String> {
    if raw != raw.trim() {
        return Err(format!("{field} '{raw}' has surrounding whitespace"));
    }
    validate_id(field, raw)?;
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '*' | '?' | '[' | ']'))
    {
        return Err(format!(
            "{field} '{raw}' must not contain wildcards or control characters"
        ));
    }
    Ok(())
}

fn is_ephemeral_agent_node(node: &Node) -> bool {
    if node_has_any_tag(node, &["role:standing"]) {
        return false;
    }
    if node.tags.iter().any(|t| {
        let low = t.trim().to_ascii_lowercase();
        low == "ephemeral" || low.starts_with("ephemeral_for:")
    }) {
        return true;
    }
    let meta = node.body.get("meta");
    meta.and_then(|m| m.get("ephemeral")).and_then(Value::as_bool) == Some(true)
        || meta
            .and_then(|m| m.get("lifecycle"))
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("ephemeral"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GrantorTenancy {
    multi_user: bool,
    has_members: bool,
}

impl GrantorTenancy {
    fn probe(store: &dyn StoreBackend) -> Result<Self, String> {
        let has_members = store_members_is_populated(store)?;
        let multi_user = has_members || is_multi_user_backend(store)?;
        Ok(Self {
            multi_user,
            has_members,
        })
    }
}

fn is_valid_human_grantor(
    store: &dyn StoreBackend,
    principal: &str,
    tenancy: GrantorTenancy,
    allow_admin: bool,
) -> bool {
    if !is_canonical_human(principal) {
        return false;
    }
    if tenancy.multi_user && principal.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return false;
    }
    let actor_node = match store.node_get(principal) {
        Ok(None) => None,
        Ok(Some(node)) if !node.deleted && !node_is_revoked(&node) => Some(node),
        Ok(Some(_)) | Err(_) => return false,
    };
    if !tenancy.multi_user {
        return true;
    }
    match resolve_store_members_caller_auth(store, principal) {
        Ok(Some(auth)) => {
            auth.multi_user
                && match (auth.privilege, auth.provenance) {
                    (CommitPrivilege::Owner, Some(CommitProvenance::Directive)) => true,
                    (
                        CommitPrivilege::Admin,
                        Some(CommitProvenance::Directive | CommitProvenance::Request),
                    ) => allow_admin,
                    _ => false,
                }
        }
        Ok(None) => {
            // Admin authority comes strictly from store_members, never a role:admin node tag.
            !tenancy.has_members
                && actor_node.is_some_and(|node| node_has_any_tag(&node, &["role:owner"]))
        }
        Err(_) => false,
    }
}

fn is_valid_imp_grantor(store: &dyn StoreBackend, principal: &str, tenancy: GrantorTenancy) -> bool {
    if is_canonical_human(principal) {
        return is_valid_human_grantor(store, principal, tenancy, true);
    }
    if !is_canonical_agent(principal) {
        return false;
    }
    if tenancy.multi_user
        && (owned_agent_namespace_owner(principal).is_some()
            || principal.contains(OWNER_HANDLE_DELIM))
    {
        return false;
    }
    let standing_lead = match store.node_get(principal) {
        Ok(Some(node)) => {
            !node.deleted
                && node_has_any_tag(&node, &["role:lead"])
                && !node_is_revoked(&node)
                && !node_has_any_tag(&node, DISALLOWED_LEAD_ROLE_TAGS)
                && !is_ephemeral_agent_node(&node)
        }
        Ok(None) | Err(_) => false,
    };
    if !standing_lead {
        return false;
    }
    !tenancy.multi_user || matches!(controller_of_backend(store, principal), Ok(None))
}

fn parse_approvals_node(node: &Node) -> Result<BTreeMap<String, ApprovalGrant>, String> {
    let tags = normalize_tags(&node.tags)?;
    if tags.len() != 1 || tags[0] != POLICY_KIND_TAG {
        return Err(format!("tags must be strictly [\"{POLICY_KIND_TAG}\"]"));
    }
    let doc: ApprovalsDoc =
        serde_json::from_value(node.body.clone()).map_err(|e| format!("invalid body: {e}"))?;
    if doc.schema_version != APPROVALS_SCHEMA_VERSION {
        return Err(format!(
            "unsupported schema_version {} (expected {APPROVALS_SCHEMA_VERSION})",
            doc.schema_version
        ));
    }
    if doc.grants.len() > MAX_APPROVAL_GRANTS {
        return Err(format!("exceeds maximum of {MAX_APPROVAL_GRANTS} grants"));
    }
    let mut by_task = BTreeMap::new();
    for grant in doc.grants {
        validate_exact_id("task_id", &grant.task_id)?;
        validate_exact_id("origin_message_id", &grant.origin_message_id)?;
        validate_exact_id("granted_by", &grant.granted_by)?;
        if grant.roots.is_empty() {
            return Err(format!("grant for '{}' has empty roots", grant.task_id));
        }
        let mut seen = BTreeSet::new();
        for root in &grant.roots {
            if !seen.insert(*root) {
                return Err(format!(
                    "grant for '{}' has duplicate root {root:?}",
                    grant.task_id
                ));
            }
        }
        let valid_gb = if seen.contains(&ProtectedRoot::Core) {
            is_canonical_human(&grant.granted_by)
        } else {
            is_canonical_human(&grant.granted_by) || is_canonical_agent(&grant.granted_by)
        };
        if !valid_gb {
            return Err(format!(
                "grant for '{}' has invalid granted_by '{}'",
                grant.task_id, grant.granted_by
            ));
        }
        if grant
            .reason
            .as_ref()
            .is_some_and(|r| r.len() > MAX_APPROVAL_REASON_BYTES)
        {
            return Err(format!(
                "grant for '{}' reason exceeds {MAX_APPROVAL_REASON_BYTES} bytes",
                grant.task_id
            ));
        }
        if grant.granted_at_ms.is_some_and(|ts| ts < 0) {
            return Err(format!(
                "grant for '{}' has negative granted_at_ms",
                grant.task_id
            ));
        }
        let task_id = grant.task_id.clone();
        if by_task.insert(task_id.clone(), grant).is_some() {
            return Err(format!("duplicate task_id '{task_id}'"));
        }
    }
    Ok(by_task)
}

fn task_origin_matches(task: &Node, expected_origin: &str) -> bool {
    !task.deleted
        && node_has_any_tag(task, &["task"])
        && !node_has_any_tag(task, &[TAG_ORIGIN_EXTERNAL_STORE])
        && opt_trimmed_str(task.body.get("origin_message_id").and_then(Value::as_str))
            == Some(expected_origin)
}

fn verified_grant_roots(
    store: &dyn StoreBackend,
    task: &Node,
    grants: &BTreeMap<String, ApprovalGrant>,
    tenancy: GrantorTenancy,
) -> (bool, bool) {
    let Some(grant) = grants.get(&task.id) else {
        return (false, false);
    };
    let has_core = grant.roots.contains(&ProtectedRoot::Core);
    let has_imp = grant.roots.contains(&ProtectedRoot::Imp);
    let grantor_ok = if has_core {
        is_valid_human_grantor(store, &grant.granted_by, tenancy, false)
    } else {
        is_valid_imp_grantor(store, &grant.granted_by, tenancy)
    };
    if !grantor_ok || !task_origin_matches(task, &grant.origin_message_id) {
        return (false, false);
    }
    let live_task_ok = matches!(
        store.node_get(&task.id),
        Ok(Some(ref live)) if task_origin_matches(live, &grant.origin_message_id)
    );
    if !live_task_ok {
        return (false, false);
    }
    let origin_ok = matches!(
        store.node_get(&grant.origin_message_id),
        Ok(Some(ref msg))
            if !msg.deleted
                && node_has_any_tag(msg, &["message"])
                && !node_has_any_tag(msg, &[TAG_ORIGIN_EXTERNAL_STORE])
                && is_valid_human_grantor(store, msg.owner.trim(), tenancy, !has_core)
    );
    if !origin_ok {
        return (false, false);
    }
    (has_imp, has_core)
}

/// Resolves fail-closed [`ProtectedRootOverrides`] for a stacked verification
/// batch from [`PROTECTED_ROOT_APPROVALS_NODE_ID`].
///
/// Each task with an entry in `exact_files_by_task` (and no globs, `..`,
/// backslashes, or leading `/`) is checked against its own touched protected
/// roots. Any task without exact per-task files must hold every protected root
/// being unlocked (including `imp` whenever `core` is unlocked, because
/// `IMPROMPTU_OWNER_APPROVED_CORE=1` also unlocks `imp/` in `doctor.sh`).
pub fn resolve_protected_root_overrides(
    store: &dyn StoreBackend,
    stacked: &[&Node],
    exact_files_by_task: &BTreeMap<String, Vec<String>>,
    touched_files: &[String],
    scope_repos: &[String],
) -> ProtectedRootOverrides {
    if stacked.is_empty() {
        return ProtectedRootOverrides::NONE;
    }
    let union_scan = scan_paths(touched_files, scope_repos);
    let mut union_imp = union_scan.imp;
    let mut union_core = union_scan.core;
    let mut any_exact_imp = false;
    let mut any_exact_core = false;
    let mut any_inexact = false;
    let mut per_task = Vec::with_capacity(stacked.len());
    for task in stacked {
        let scan = match exact_files_by_task.get(&task.id) {
            Some(files) => scan_paths(files, scope_repos),
            None => PathRootScan {
                imp: false,
                core: false,
                inexact: true,
            },
        };
        union_imp |= scan.imp;
        union_core |= scan.core;
        if scan.inexact {
            any_inexact = true;
        } else {
            any_exact_imp |= scan.imp;
            any_exact_core |= scan.core;
        }
        per_task.push((*task, scan));
    }
    if !union_imp && !union_core {
        return ProtectedRootOverrides::NONE;
    }

    let policy_node = match store.node_get(PROTECTED_ROOT_APPROVALS_NODE_ID) {
        Ok(Some(node)) if !node.deleted => node,
        Ok(_) => return ProtectedRootOverrides::NONE,
        Err(err) => {
            eprintln!(
                "[flywheel] failed reading {PROTECTED_ROOT_APPROVALS_NODE_ID} (fail-closed): {err}"
            );
            return ProtectedRootOverrides::NONE;
        }
    };
    let tenancy = match GrantorTenancy::probe(store) {
        Ok(t) => t,
        Err(err) => {
            eprintln!(
                "[flywheel] failed reading tenancy for {PROTECTED_ROOT_APPROVALS_NODE_ID} (fail-closed): {err}"
            );
            return ProtectedRootOverrides::NONE;
        }
    };
    if !is_valid_imp_grantor(store, policy_node.owner.trim(), tenancy) {
        eprintln!(
            "[flywheel] ignoring {PROTECTED_ROOT_APPROVALS_NODE_ID}: unauthorized owner '{}'",
            policy_node.owner
        );
        return ProtectedRootOverrides::NONE;
    }
    let grants = match parse_approvals_node(&policy_node) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!(
                "[flywheel] ignoring malformed {PROTECTED_ROOT_APPROVALS_NODE_ID}: {err}"
            );
            return ProtectedRootOverrides::NONE;
        }
    };

    // If every task reports exact files yet `touched_files` carries an extra
    // protected or inexact path unclaimed by any stacked task, require every
    // stacked task to hold the matching grant (fail-closed union-only mode).
    let unclaimed_scan = if any_inexact {
        PathRootScan::default()
    } else {
        let unclaimed: Vec<String> = touched_files
            .iter()
            .filter_map(|p| trim_non_empty(p))
            .filter(|p| {
                !stacked.iter().any(|t| {
                    exact_files_by_task
                        .get(&t.id)
                        .is_some_and(|fs| fs.iter().any(|f| f.trim() == *p))
                })
            })
            .map(str::to_string)
            .collect();
        if unclaimed.is_empty() {
            PathRootScan::default()
        } else {
            scan_paths(&unclaimed, scope_repos)
        }
    };
    let require_all_imp = union_imp
        && !any_inexact
        && (!any_exact_imp || unclaimed_scan.imp || unclaimed_scan.inexact);
    let require_all_core = union_core
        && !any_inexact
        && (!any_exact_core || unclaimed_scan.core || unclaimed_scan.inexact);

    let mut allow_imp = union_imp;
    let mut allow_core = union_core;
    for (task, scan) in per_task {
        let needs_imp_for_imp = union_imp && (scan.imp || scan.inexact || require_all_imp);
        let needs_core = union_core && (scan.core || scan.inexact || require_all_core);
        // `IMPROMPTU_OWNER_APPROVED_CORE=1` unlocks both `core/` and `imp/` in
        // `doctor.sh`, so never export it if any task could carry an unapproved
        // `imp/` edit alongside a `core`-granted sibling.
        let needs_imp_for_core =
            union_core && (scan.imp || scan.inexact || require_all_imp || require_all_core);
        if !needs_imp_for_imp && !needs_core && !needs_imp_for_core {
            continue;
        }
        let (has_imp, has_core) = verified_grant_roots(store, task, &grants, tenancy);
        if needs_imp_for_imp && !has_imp {
            allow_imp = false;
        }
        if (needs_core && !has_core) || (needs_imp_for_core && !has_imp) {
            allow_core = false;
        }
        if !allow_imp && !allow_core {
            break;
        }
    }
    ProtectedRootOverrides {
        imp: allow_imp,
        core: allow_core,
    }
}
