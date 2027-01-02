//! Runs a task's declared checks between the worker's hand-off and review. See
//! [`crate::task_checks`] for the record and why it can be trusted.

use super::*;
use crate::review_gate::EVENT_TASK_APPROVED;
use crate::spawn::invoke_checked_tool;
use crate::task_checks::{
    check_run_node_id, checks_digest, files_digest, next_check_run, parse_shell_reply,
    read_check_run, supersede_check_run, task_checks, write_check_run, CheckRun,
    MAX_FILE_DRIFTS,
};
use impromptu_core::tool::{ContextToolExt, ToolInvocation};
use impromptu_core::EventQueue;
use std::time::Duration;

const SHELL_TOOL: &str = "run_shell_command";
/// Longest a single check may run. Real test suites often need several minutes.
const CHECK_TIMEOUT_SECS: u64 = 900;
/// Extra wait for the shell tool to report its own timeout before the check is given up on, for
/// example because it is waiting for an approval nobody is there to give.
const CHECK_REPLY_GRACE_SECS: u64 = 30;
/// How long to wait for a worker that handed off but has not exited yet.
const WORKER_EXIT_GRACE_MS: i64 = 30_000;

pub(super) type ChecksInFlight = Arc<std::sync::Mutex<HashSet<String>>>;

/// Clears the in-flight mark even when the run panics or is dropped.
struct InFlightGuard {
    set: ChecksInFlight,
    task_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        lock_or_recover(&self.set).remove(&self.task_id);
    }
}

impl TaskDispatcher {
    fn check_run(&self, task_id: &str) -> Result<Option<CheckRun>, String> {
        read_check_run(self.store.as_ref(), &self.caller().principal, task_id)
    }

    /// Whether `task` may be reviewed or completed: it declares no checks, or the system's latest
    /// run passed for its current commands. A read failure counts as not ready.
    pub(super) fn checks_ready(&self, task: &Node) -> bool {
        let commands = task_checks(&task.body);
        commands.is_empty()
            || self.check_run(&task.id)
                .unwrap_or_else(|err| {
                    eprintln!("[task_dispatch] could not read checks for '{}': {err}", task.id);
                    None
                })
                .is_some_and(|run| run.passed && run.is_current(&commands))
    }

    /// What the system itself observed, for the reviewer's prompt.
    pub(super) fn check_evidence(&self, task: &Node) -> String {
        let commands = task_checks(&task.body);
        if commands.is_empty() {
            return "System-run checks: none were declared for this task, so nothing has been \
                    tested independently. Verify the result yourself."
                .into();
        }
        let run = self.check_run(&task.id).ok().flatten();
        let Some(run) = run.filter(|r| r.is_current(&commands)) else {
            return "System-run checks: declared, but no current run is recorded.".into();
        };
        let mut lines = vec![format!(
            "System-run checks (run {}, run by Impromptu in the worker's workspace, not reported by the worker):",
            run.run
        )];
        lines.extend(run.checks.iter().map(|c| format!("- `{}`: {}", c.command, c.describe())));
        lines.push("Judge whether these checks really cover the request.".into());
        lines.join("\n")
    }

    /// Starts, and acts on the results of, system-run checks. Returns whether any task changed
    /// status, in which case the caller must plan again.
    pub(super) fn reconcile_task_checks(
        &self,
        caller: &Caller,
        cfg: &TaskDispatchConfig,
        nodes: &[Node],
        now_ms: i64,
        report: &mut DispatchSweepReport,
    ) -> Result<bool, String> {
        let mut changed = false;
        for task in nodes {
            if task.deleted || !has_tag(&task.tags, TAG_TASK) {
                continue;
            }
            let commands = task_checks(&task.body);
            if commands.is_empty() {
                continue;
            }
            let status = status_of(&task.tags, &task.body).unwrap_or_else(|| "todo".into());
            if matches!(status.as_str(), "todo" | "in_progress") {
                // The work is open again, so an earlier result no longer describes it.
                supersede_check_run(
                    self.store.as_ref(),
                    caller,
                    &task.id,
                    "The task went back to work after this run.",
                    false,
                )?;
                continue;
            }
            if !matches!(status.as_str(), "in_review" | "approved")
                || task_is_terminal_done_resolved(&task.body)
                || !self.runner_allows_task(task, now_ms)
            {
                continue;
            }
            let _lg = lock_or_recover(&self.ledger_lock);
            let mut ledger = self.load_ledger()?;
            if task_is_parked(task, &ledger) || ledger.is_externally_paused() {
                continue;
            }
            let record = self.check_run(&task.id)?
                .filter(|run| run.is_current(&commands));
            match record {
                Some(run) if run.passed => {
                    if status == "in_review" {
                        changed |= self.approve_if_already_reviewed(cfg, task, &ledger)?;
                    }
                }
                Some(run) => {
                    let mut saved = Some(ledger.clone());
                    // A hand-off resets the dispatcher's own counter, so count from the record.
                    ledger.tasks.entry(task.id.clone()).or_default().consecutive_failures =
                        run.failed_in_a_row.saturating_sub(1);
                    self.handle_task_failure(
                        caller,
                        &mut ledger,
                        &mut saved,
                        TaskFailure {
                            now_ms,
                            task_id: &task.id,
                            reason: &run.failure_report(),
                            kind: FailureKind::Submit,
                            apply_backoff: false,
                            release_lock: true,
                            best_effort_node_update: false,
                            stale_worker_id: None,
                        },
                        report,
                    )?;
                    // An approval given before this failure was for work that turned out broken.
                    self.retract_approvals(task, &ledger)?;
                    supersede_check_run(
                        self.store.as_ref(),
                        caller,
                        &task.id,
                        "The task went back to work after this run.",
                        false,
                    )?;
                    changed = true;
                }
                None => {
                    let worker =
                        opt_trimmed_str(task.body.get("dispatched_worker").and_then(Value::as_str));
                    let still_exiting = worker
                        .is_some_and(|w| self.spawn.is_running(strip_agent_prefix(w)))
                        && now_ms.saturating_sub(task_updated_ms(task)) < WORKER_EXIT_GRACE_MS;
                    if !still_exiting {
                        let workspace = ledger
                            .tasks
                            .get(&task.id)
                            .and_then(|r| r.last_workspace_path.clone());
                        self.start_checks(task.id.clone(), commands, workspace);
                    }
                }
            }
        }
        Ok(changed)
    }

    fn retract_approvals(&self, task: &Node, ledger: &DispatchLedger) -> Result<(), String> {
        let review = self.collect_task_review_context(task, ledger.tasks.get(&task.id))?;
        for actor in review.approvers.keys() {
            self.retract_actor_verdict_edges(&task.id, actor, &[EDGE_APPROVES]);
        }
        Ok(())
    }

    /// `ReviewGate` leaves a task in review when it is approved before its checks pass. Once they
    /// do, this finishes the move.
    fn approve_if_already_reviewed(
        &self,
        cfg: &TaskDispatchConfig,
        task: &Node,
        ledger: &DispatchLedger,
    ) -> Result<bool, String> {
        let required = task
            .body
            .get("required_approvals")
            .and_then(Value::as_u64)
            .map_or(cfg.default_required_approvals, |n| n as usize);
        let review = self.collect_task_review_context(task, ledger.tasks.get(&task.id))?;
        if required == 0 || !review.changes_by.is_empty() || review.approvers.len() < required {
            return Ok(false);
        }
        let caller = self.caller();
        match self.transition_task_status_cas(&caller, task, "approved", &[], |_| {}) {
            Ok(()) => {}
            Err(CommitError::PreconditionFailed(_)) => return Ok(false),
            Err(err) => return Err(format!("could not approve '{}': {err}", task.id)),
        }
        let approvers: Vec<&String> = review.approvers.keys().collect();
        let _ = self.store.emit_event(
            &caller,
            EVENT_TASK_APPROVED,
            &task.id,
            Some(json!({
                "task_id": task.id,
                "owner": task.owner,
                "approvers": approvers,
                "required_approvals": required,
            })),
        );
        Ok(true)
    }

    fn start_checks(&self, task_id: String, commands: Vec<String>, workspace: Option<String>) {
        if !lock_or_recover(&self.checks_in_flight).insert(task_id.clone()) {
            return;
        }
        let guard =
            InFlightGuard { set: Arc::clone(&self.checks_in_flight), task_id: task_id.clone() };
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(err) = this.run_checks(&task_id, &commands, workspace).await {
                eprintln!("[task_dispatch] checks for '{task_id}' were not recorded: {err}");
            }
            drop(guard);
            this.bg_wake.notify_one();
        });
    }

    async fn run_checks(
        &self,
        task_id: &str,
        commands: &[String],
        workspace: Option<String>,
    ) -> Result<(), String> {
        let started_at_ms = now_epoch_ms();
        let base = self.spawn.base_context();
        let workspace = workspace.or_else(|| {
            let trusted = base.as_ref()?.trusted();
            ["workspace_cwd", "cwd"].iter().find_map(|k| {
                opt_trimmed_str(trusted.get(*k).and_then(Value::as_str)).map(str::to_string)
            })
        });
        let root = workspace.as_ref().map(PathBuf::from);
        let mut checks = Vec::with_capacity(commands.len());
        for command in commands {
            let started = now_epoch_ms();
            let reply = match (&base, &root) {
                (Some(base), Some(root)) if root.is_dir() => {
                    self.run_one_check(base, root, command).await
                }
                (None, _) => Err("this runner has no shell to run checks with".into()),
                (_, Some(root)) => Err(format!("workspace {} no longer exists", root.display())),
                (_, None) => Err("the task has no workspace to run checks in".into()),
            };
            checks.push(parse_shell_reply(command, reply, started, now_epoch_ms()));
        }
        // A shutdown cuts commands short. Record nothing, so the next start runs them properly.
        if self.shutting_down.load(std::sync::atomic::Ordering::Acquire)
            || self.spawn.config().shutdown.is_cancelled()
        {
            return Ok(());
        }
        let digest = match root {
            Some(root) => tokio::task::spawn_blocking(move || files_digest(&root))
                .await
                .map_err(|e| e.to_string())?,
            None => Err("the task has no workspace".into()),
        };
        let caller = self.caller();
        let prior = self.store.node_get(&check_run_node_id(&caller.principal, task_id)?)?;
        let run = next_check_run(
            prior.as_ref().and_then(|n| CheckRun::from_node(n, &caller.principal, task_id)),
            CheckRun {
                task_id: task_id.to_string(),
                checks_digest: checks_digest(commands),
                files_digest: digest.as_ref().ok().cloned(),
                files_digest_error: digest.err(),
                workspace_path: workspace,
                started_at_ms,
                finished_at_ms: now_epoch_ms(),
                checks,
                ..Default::default()
            },
        );
        write_check_run(self.store.as_ref(), &caller, &run, prior.map_or(0, |n| n.version))
    }

    /// Runs one command through the shell tool, so the same sandbox, jail and command policy that
    /// bind a worker bind the check too.
    async fn run_one_check(
        &self,
        base: &impromptu_core::Context,
        root: &Path,
        command: &str,
    ) -> Result<String, String> {
        let mut ctx = base.fork();
        if !ctx.funcs.iter().any(|f| f.is_tool() && f.name == SHELL_TOOL) {
            return Err("this runner has no shell to run checks with".into());
        }
        let cwd = root.to_string_lossy().into_owned();
        let canon = std::fs::canonicalize(root)
            .unwrap_or_else(|_| root.to_path_buf())
            .to_string_lossy()
            .into_owned();
        let trusted = base.trusted();
        ctx.set_trusted("role", json!(self.cfg.default_worker_role));
        ctx.set_trusted("cwd", json!(cwd));
        ctx.set_trusted("workspace_cwd", json!(cwd));
        ctx.set_trusted("spawn_cwd", Value::Null);
        if trusted.get("fs_jail_roots").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
            ctx.set_trusted("fs_jail_roots", json!([canon]));
        }
        if opt_trimmed_str(trusted.get("shell_jail_root").and_then(Value::as_str)).is_some() {
            ctx.set_trusted("shell_jail_root", json!(canon));
        }
        let stop = self.spawn.config().shutdown.child_token();
        ctx.cancel = stop.clone();
        let call = ToolInvocation {
            id: format!("check-{}", now_epoch_ms()),
            name: SHELL_TOOL.into(),
            args: json!({ "command": command, "timeout_seconds": CHECK_TIMEOUT_SECS }),
        };
        let queue = EventQueue::default();
        let limit = Duration::from_secs(CHECK_TIMEOUT_SECS + CHECK_REPLY_GRACE_SECS);
        match tokio::time::timeout(limit, invoke_checked_tool(&mut ctx, call, &queue, &stop)).await
        {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err("the run was interrupted".into()),
            Err(_) => {
                stop.cancel();
                Err("the command never started or never returned".into())
            }
        }
    }

    /// Last look before a task is marked done: it must still be ready, and its files must be the
    /// ones the checks ran on. Returns whether completion may go ahead.
    pub(super) async fn confirm_checks_before_done(
        &self,
        task: &Node,
        caller: &Caller,
        ledger: &mut DispatchLedger,
        saved_snapshot: &mut Option<DispatchLedger>,
        now_ms: i64,
        report: &mut DispatchSweepReport,
    ) -> Result<bool, String> {
        if task_checks(&task.body).is_empty() {
            return Ok(true);
        }
        if !self.checks_ready(task) {
            report.deferred_promotions.push(task.id.clone());
            return Ok(false);
        }
        let Some(run) = self.check_run(&task.id)? else {
            return Ok(false);
        };
        let (Some(expected), Some(path)) = (&run.files_digest, &run.workspace_path) else {
            return Ok(true);
        };
        // Once a change is submitted, the workspace is no longer what ships.
        if task_has_submitted_change(&task.body) || task_submitted_cl(&task.body).is_some() {
            return Ok(true);
        }
        let root = PathBuf::from(path);
        let now_digest = tokio::task::spawn_blocking(move || files_digest(&root))
            .await
            .map_err(|e| e.to_string())?;
        if now_digest.as_ref().ok() == Some(expected) {
            return Ok(true);
        }
        let reason = "The files changed after the checks passed, so they no longer prove this work.";
        let _lg = lock_or_recover(&self.ledger_lock);
        supersede_check_run(self.store.as_ref(), caller, &task.id, reason, true)?;
        report.deferred_promotions.push(task.id.clone());
        if run.file_drifts.saturating_add(1) > MAX_FILE_DRIFTS {
            // Something keeps rewriting the files. Park it for a person instead of looping.
            let pools = self.cfg.resolved_pools();
            let role = self.cfg.default_worker_role.trim().to_ascii_lowercase();
            let limit = default_claim_pool(&pools, &role)
                .map_or(self.cfg.max_consecutive_failures, |p| p.max_consecutive_failures);
            ledger.tasks.entry(task.id.clone()).or_default().consecutive_failures =
                limit.saturating_sub(1);
            self.handle_task_failure(
                caller,
                ledger,
                saved_snapshot,
                TaskFailure {
                    now_ms,
                    task_id: &task.id,
                    reason,
                    kind: FailureKind::Submit,
                    apply_backoff: false,
                    release_lock: true,
                    best_effort_node_update: false,
                    stale_worker_id: None,
                },
                report,
            )?;
            return Ok(false);
        }
        // The approval was for the earlier files too, so both the checks and the review repeat.
        self.retract_approvals(task, ledger)?;
        if let Some(fresh) = self.store.node_get(&task.id)? {
            if status_of(&fresh.tags, &fresh.body).as_deref() == Some("approved") {
                self.transition_task_status(caller, &fresh, "in_review", &[], |_| {})?;
            }
        }
        self.bg_wake.notify_one();
        Ok(false)
    }
}
