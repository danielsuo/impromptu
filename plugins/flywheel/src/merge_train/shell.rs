use std::path::PathBuf;
use std::time::Duration;

use impromptu_store::{opt_trimmed_str, Node};
use serde_json::Value;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::config::{paths_alias_or_nest, FlywheelConfig};
use crate::promote_train::{
    check_touched_doc_hygiene, extract_task_scopes, parse_json_or_summary, run_batch_subcmd,
    run_batch_subcmd_cancellable, run_task_subcmd_with_extra, scopes_overlap, task_pending_cl_str,
    BatchTier, BoxFuture, PreSubmitCheckScope, PromoteCmdError, SubcmdError,
};
use crate::proof_receipt::{
    policy_from_config, proof_cache_env_from_config, tasks_in_proof_scope, CheckRunRecord,
    CheckSpec, CheckSuiteSpec, ProofBeginOutcome, ProofRunOutcome,
};
use impromptu_turn::DoorClass;

use super::{
    clamp_to_op_deadline, classify_stack_tier, trim_non_empty, CandidatePrepOutcome,
    HeadRebaseOutcome, IntegrationPrepReceipt, IntegrationWorkspaceOps, StackCandidateOutcome,
    VerifyStackOutcome, CHECK_BLOCKING_HEALTH_GATES, CHECK_DOC_HYGIENE, CHECK_VERIFY_JOIN,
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
            let out = run_batch_subcmd(argv, &env, "integration_prepare", timeout).await?;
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
            match run_task_subcmd_with_extra(argv, task, &extra, "pre_submit_guard", timeout).await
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
                Err(PromoteCmdError::TempFail(error)) => {
                    Ok(StackCandidateOutcome::TempFail { error })
                }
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
        Box::pin(run_shell_verify(
            prep,
            stacked,
            scope,
            touched_files,
            None,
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
            Some(check),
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
}

async fn run_shell_verify(
    prep: &IntegrationPrepReceipt,
    stacked: &[&Node],
    scope: &PreSubmitCheckScope,
    touched_files: &[String],
    only_check: Option<&str>,
    cfg: &FlywheelConfig,
) -> Result<VerifyStackOutcome, String> {
    let started = std::time::Instant::now();
    // During single-gate bisection on `doc_hygiene`, a non-empty prefix with zero doc touches
    // trivially satisfies `doc_hygiene` without invoking shell verify commands.
    if only_check == Some(CHECK_DOC_HYGIENE)
        && !scope.needs_doc_hygiene_check
        && !stacked.is_empty()
    {
        return Ok(VerifyStackOutcome::Passed {
            checks: Vec::new(),
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }

    let run_doc =
        scope.needs_doc_hygiene_check && only_check.is_none_or(|c| c == CHECK_DOC_HYGIENE);
    let selected_cmds: Vec<(String, &Vec<String>)> = cfg
        .landing
        .pre_submit_verify_cmds
        .iter()
        .enumerate()
        .map(|(idx, argv)| (verify_cmd_label(idx, argv), argv))
        .filter(|(label, _)| only_check.is_none_or(|c| c == label))
        .collect();
    let run_health = crate::health::has_enabled_blocking_health_gates(cfg)
        && only_check.is_none_or(|c| c == CHECK_BLOCKING_HEALTH_GATES);
    if let Some(target) = only_check {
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

        let mut base_env = ShellIntegrationWorkspaceOps::base_env(prep, cfg);
        base_env.push(("FLYWHEEL_PRESUBMIT_SCOPE", scope_label.to_string()));
        base_env.push(("FLYWHEEL_TOUCHED_FILES", touched_files.join(",")));
        base_env.push(("FLYWHEEL_BATCH_TASKS", task_ids));
        base_env.push(("FLYWHEEL_BATCH_CLS", pending_cls));
        let in_proof_scope = tasks_in_proof_scope(cfg, stacked);
        if in_proof_scope {
            base_env.extend(proof_cache_env_from_config(cfg));
        }

        let mut sorted_touched: Vec<String> = touched_files
            .iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        sorted_touched.sort();
        sorted_touched.dedup();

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
            let overrides = policy.select_env_overrides(&base_env);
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
            let cancel = CancellationToken::new();
            let _cancel_guard = cancel.clone().drop_guard();
            let mut join_set: JoinSet<VerifyCmdResult> = JoinSet::new();
            for (label, argv) in selected_cmds {
                checks.push(label.clone());
                let argv_c = argv.clone();
                let env_c: Vec<(&'static str, String)> = base_env.clone();
                let cancel_c = cancel.clone();
                join_set.spawn(async move {
                    let cmd_started = std::time::Instant::now();
                    let result = run_batch_subcmd_cancellable(
                        &argv_c,
                        &env_c,
                        &label,
                        timeout,
                        Some(&cancel_c),
                    )
                    .await;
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
