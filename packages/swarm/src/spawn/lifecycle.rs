//! Exit finalization, respawn scheduling, `agent_stop`, rolling `agent_reload`, and `shutdown_all`.

use super::launch::clean_opt_list;
use super::types::{
    AfterExitReport, AgentReloadArgs, AgentReloadReport, ChildExitInfo, ChildSpec,
    ReloadAgentOutcome, ReloadItemStatus, SpawnConfig,
};
use super::{
    resolve_checkpoint_scope, ActiveRuntime, CheckpointScope, ManagedEntry, SavedSpecEntry,
    SpawnHandle, AGENT_SCHEME, EVENT_AGENT_EXIT, EVENT_SPAWN_EXITED, EVENT_SPAWN_RELOADED,
    INPROC_SCHEME, PROC_SCHEME, STDIO_SCHEME,
};
use crate::process::{
    describe_exit, now_epoch_ms, opt_trimmed, reap_process_groups, terminate_process_group,
    ProcessChild, TerminateOutcome, DEFAULT_RELOAD_KILL_GRACE_MS, DEFAULT_STOP_GRACE_MS,
    MAX_RELOAD_DRAIN_TIMEOUT_SECS,
};
use impromptu_core::{lock_or_recover, Event};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub(super) struct ExitContext {
    pub(super) checkpoint_scope: CheckpointScope,
    pub(super) pinned_token: Option<u64>,
}

fn schedule_respawn(
    h: SpawnHandle,
    p: String,
    delay_ms: u64,
    stop: CancellationToken,
    binding_token: Option<u64>,
) {
    tokio::spawn(async move {
        tokio::select! {
            _ = stop.cancelled() => {
                if let Some(tok) = binding_token {
                    let cfg = h.config();
                    if cfg.extension.as_ref().and_then(|e| e.pinned_child_token(&p)) == Some(tok) {
                        h.release_pinned_child(&cfg, &p, tok);
                    }
                }
                return;
            }
            _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
        }
        if let Some(tok) = binding_token {
            let cur = h.config().extension.as_ref().and_then(|e| e.pinned_child_token(&p));
            if cur != Some(tok) {
                return;
            }
        }
        if !h.is_running(&p) {
            let saved = h
                .saved_spec_entry(&p)
                .filter(|e| binding_token.is_none_or(|tok| e.pinned_token == Some(tok)))
                .map(|e| e.spec);
            if let Some(sp) = saved {
                let role = sp.role.clone().unwrap_or_else(|| "worker".into());
                let h_run = h.clone();
                let fut: std::pin::Pin<
                    Box<dyn std::future::Future<Output = Result<Value, String>> + Send>,
                > = Box::pin(async move { h_run.spawn_restart_spec(sp, false, binding_token).await });
                if let Err(err) = fut.await {
                    let cfg = h.config();
                    if let Some(tok) = binding_token {
                        h.release_pinned_child(&cfg, &p, tok);
                    }
                    if let Some(ref sink) = cfg.parent_sink {
                        h.shared.expected_turns.fetch_add(1, Ordering::Release);
                        sink.push(Event::new(
                            EVENT_AGENT_EXIT,
                            json!({
                                "source": format!("supervisor:{p}"),
                                "text": format!("Child agent '{p}' (role={role}) failed to respawn: {err}."),
                                "turn": true,
                                "principal": p,
                                "role": role,
                                "ok": false,
                                "will_respawn": false,
                                "error": err,
                            }),
                        ));
                    }
                }
            } else if let Some(tok) = binding_token {
                let cfg = h.config();
                h.release_pinned_child(&cfg, &p, tok);
            }
        }
    });
}

impl SpawnHandle {
    #[cfg(feature = "store")]
    pub(crate) fn last_exit(&self, principal: &str) -> Option<super::RecordedExit> {
        self.shared
            .last_exits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(principal)
            .cloned()
    }

    #[cfg(feature = "store")]
    pub(crate) fn clear_last_exit(&self, principal: &str) {
        self.shared.last_exits.lock().unwrap_or_else(|e| e.into_inner()).remove(principal);
    }

    pub(super) fn release_pinned_child(&self, cfg: &SpawnConfig, principal: &str, token: u64) {
        let Some(ref ext) = cfg.extension else {
            return;
        };
        if !self.is_running(principal) {
            self.take_saved_spec_for_token(principal, token);
        }
        ext.release_child_binding(principal, Some(token));
        if !self.is_running(principal) && ext.pinned_child_token(principal).is_none() {
            self.take_saved_spec_for_token(principal, token);
        }
    }

    fn restore_saved_spec_if_pinned(
        &self,
        cfg: &SpawnConfig,
        principal: &str,
        token: u64,
        entry: SavedSpecEntry,
    ) {
        let Some(ref ext) = cfg.extension else {
            return;
        };
        if ext.pinned_child_token(principal) != Some(token) {
            return;
        }
        let inserted = {
            let mut saved = lock_or_recover(&self.shared.saved_specs);
            match saved.entry(principal.to_string()) {
                std::collections::btree_map::Entry::Vacant(v) => {
                    v.insert(entry);
                    true
                }
                std::collections::btree_map::Entry::Occupied(_) => false,
            }
        };
        // Re-check outside the lock in case a concurrent stop or overlapping spawn
        // released or replaced `token` while we inserted.
        if inserted && ext.pinned_child_token(principal) != Some(token) {
            self.take_saved_spec_for_token(principal, token);
        }
    }

    fn release_after_aborted_transition(
        &self,
        cfg: &SpawnConfig,
        principal: &str,
        token: Option<u64>,
    ) {
        if let Some(tok) = token {
            self.release_pinned_child(cfg, principal, tok);
        } else if !self.is_running(principal) {
            if let Some(ref ext) = cfg.extension {
                if ext.pinned_child_token(principal).is_none() {
                    ext.release_child_binding(principal, None);
                }
            }
        }
    }

    pub(super) async fn finalize_exit(&self, info: ChildExitInfo) {
        let cfg = self.config();
        let live_token =
            cfg.extension.as_ref().and_then(|e| e.pinned_child_token(&info.principal));
        let saved = self.saved_spec_entry(&info.principal);
        let checkpoint_scope = resolve_checkpoint_scope(None, saved.as_ref(), live_token);
        let pinned_token = live_token.or_else(|| saved.and_then(|s| s.pinned_token));
        self.finalize_exit_with_ctx(info, ExitContext { checkpoint_scope, pinned_token }).await;
    }

    pub(super) async fn finalize_exit_with_ctx(&self, info: ChildExitInfo, exit_ctx: ExitContext) {
        self.shared.in_flight_exits.fetch_add(1, Ordering::AcqRel);
        #[cfg(feature = "store")]
        {
            const MAX_RECORDED_EXITS: usize = 256;
            let mut exits = self.shared.last_exits.lock().unwrap_or_else(|e| e.into_inner());
            if exits.len() >= MAX_RECORDED_EXITS && !exits.contains_key(&info.principal) {
                if let Some(oldest_key) = exits.keys().next().cloned() {
                    exits.remove(&oldest_key);
                }
            }
            exits.insert(
                info.principal.clone(),
                super::RecordedExit {
                    clean: info.clean,
                    exit_code: info.exit_code,
                    summary: info.summary.clone(),
                    stopped_by_parent: info.stopped_by_parent,
                    stop_reason: info.stop_reason.clone(),
                },
            );
        }
        let cfg = self.config();
        // Explicit non-resumable parent stops (`agent_stop`, cancellation, etc.) must never leave
        // a resumable pause checkpoint behind, even if the child wrote one while handling SIGTERM.
        // Shutdown, idle page-out, and intentional `supervisor_control_stop` keep it for resume.
        if info.stopped_by_parent
            && (info.delete_actor
                || !super::stop_reason_preserves_checkpoint(info.stop_reason.as_deref()))
        {
            let live_pinned = cfg
                .extension
                .as_ref()
                .and_then(|e| e.pinned_child_token(&info.principal))
                .is_some();
            let scope = if live_pinned
                && matches!(
                    exit_ctx.checkpoint_scope,
                    CheckpointScope::Primary | CheckpointScope::PrimaryDir(_)
                )
            {
                CheckpointScope::Skip
            } else {
                exit_ctx.checkpoint_scope
            };
            scope.remove(cfg.state_dir.as_deref(), &info.principal);
        }
        let exit_token = exit_ctx.pinned_token;
        // Take a pinned child's saved_spec before `after_exit` can release its binding (and before
        // `EVENT_SPAWN_EXITED` runs) so a concurrent `agent_start` cannot revive a stale
        // non-primary spec; restore it below only when the exit is respawnable under the same token.
        let mut taken_pinned_saved =
            exit_token.and_then(|tok| self.take_saved_spec_for_token(&info.principal, tok));
        let ext_rep = match &cfg.extension {
            Some(ext) => ext.after_exit(&cfg.self_principal, &info).await,
            None => AfterExitReport::default(),
        };
        if taken_pinned_saved.is_none() {
            taken_pinned_saved =
                exit_token.and_then(|tok| self.take_saved_spec_for_token(&info.principal, tok));
        }
        let interrupted = !ext_rep.active_work.is_empty();
        let _ = self
            .dispatch_lifecycle(Event::new(
                EVENT_SPAWN_EXITED,
                json!({
                    "parent": cfg.self_principal,
                    "principal": info.principal,
                    "child_id": info.principal,
                    "scheme": info.scheme,
                    "endpoint": info.endpoint,
                    "pid": info.pid,
                    "exit_code": info.exit_code,
                    "summary": info.summary,
                    "clean": info.clean && !interrupted,
                    "stopped_by_parent": info.stopped_by_parent,
                    "delete": info.delete_actor,
                    "uptime_ms": info.uptime_ms,
                    "active_work": ext_rep.active_work,
                    "log_tail": info.log_tail,
                    "now_ms": now_epoch_ms(),
                }),
            ))
            .await;

        let saved = match exit_token {
            Some(_) => taken_pinned_saved.as_ref().map(|e| e.spec.clone()),
            None => self.saved_spec(&info.principal),
        };
        let keep_alive = saved.as_ref().and_then(|s| s.keep_alive).unwrap_or(cfg.persistent);
        let role = saved.as_ref().and_then(|s| s.role.clone()).unwrap_or_else(|| "worker".into());
        let rst = self
            .hook_state_get(&crate::limits::SpawnLimits::restart_key(&info.principal))
            .and_then(|v| serde_json::from_value::<crate::limits::SpawnRestartState>(v).ok())
            .unwrap_or_default();
        // `TaskShepherd` children run with `keep_alive = true` so they sleep at zero tokens
        // between Store wakes, while `TaskDispatcher` owns their bounded crash/restart recovery
        // and terminal-goal retirement (avoiding duplicate un-tracked respawns here).
        let dispatcher_managed_shepherd = saved.as_ref().is_some_and(|s| {
            s.meta.get("pool_binding").and_then(Value::as_str)
                == Some(crate::agent_types::PoolBinding::GoalShepherd.as_str())
        });
        let will_respawn = keep_alive
            && !dispatcher_managed_shepherd
            && !ext_rep.suppress_respawn
            && matches!(info.scheme.as_str(), PROC_SCHEME | STDIO_SCHEME)
            && !info.stopped_by_parent
            && !info.delete_actor
            && !info.clean
            && !rst.circuit_open;
        if let Some(tok) = exit_token {
            if will_respawn {
                if let Some(entry) = taken_pinned_saved {
                    self.restore_saved_spec_if_pinned(&cfg, &info.principal, tok, entry);
                }
            } else {
                self.release_pinned_child(&cfg, &info.principal, tok);
            }
        }
        let should_wake = !info.stopped_by_parent
            && !ext_rep.suppress_wake
            && (!info.clean || interrupted || !keep_alive);
        if should_wake {
            if let Some(ref sink) = cfg.parent_sink {
                self.shared.expected_turns.fetch_add(1, Ordering::Release);
                let mut msg = format!("Child agent '{}' exited ({})", info.principal, info.summary);
                if interrupted {
                    msg.push_str(&format!(" with active work: {}", ext_rep.active_work.join(", ")));
                }
                if let Some(ref tail) = info.log_tail {
                    msg.push_str(&format!("\nlog tail:\n{tail}"));
                }
                sink.push(Event::new(
                    EVENT_AGENT_EXIT,
                    json!({
                        "source": format!("supervisor:{}", info.principal),
                        "principal": info.principal,
                        "scheme": info.scheme,
                        "role": role,
                        "pid": info.pid,
                        "exit_code": info.exit_code,
                        "ok": info.clean,
                        "rapid_crashes": rst.consecutive_crashes,
                        "will_respawn": will_respawn,
                        "summary": info.summary,
                        "task_id": ext_rep.active_work.first(),
                        "active_work": ext_rep.active_work,
                        "log_tail": info.log_tail,
                        "text": msg,
                        "turn": true,
                    }),
                ));
            }
        }
        if will_respawn {
            let delay_ms = rst.next_allowed_ms.saturating_sub(now_epoch_ms()).max(50) as u64;
            schedule_respawn(
                self.clone(),
                info.principal.clone(),
                delay_ms,
                cfg.shutdown,
                exit_token,
            );
        }
        self.shared.in_flight_exits.fetch_sub(1, Ordering::AcqRel);
    }

    pub(super) async fn stop_internal(
        &self,
        principal: &str,
        delete: bool,
        reason: &str,
        suppress_exit: bool,
    ) -> Result<Value, String> {
        self.stop_internal_scoped(principal, delete, reason, suppress_exit)
            .await
            .map(|(val, _)| val)
    }

    pub(super) async fn stop_internal_scoped(
        &self,
        principal: &str,
        delete: bool,
        reason: &str,
        suppress_exit: bool,
    ) -> Result<(Value, CheckpointScope), String> {
        let cfg = self.config();
        if principal == cfg.self_principal {
            return Err(format!("cannot stop self principal '{}'", cfg.self_principal));
        }
        let pre_pinned_token =
            cfg.extension.as_ref().and_then(|e| e.pinned_child_token(principal));
        let (entry, checkpoint_scope, entry_pinned_token) = {
            let mut active = lock_or_recover(&self.shared.active);
            let entry = active.remove(principal);
            let mut saved = lock_or_recover(&self.shared.saved_specs);
            let saved_entry =
                if delete { saved.remove(principal) } else { saved.get(principal).cloned() };
            let scope = resolve_checkpoint_scope(
                entry.as_ref().map(|e| &e.runtime),
                saved_entry.as_ref(),
                pre_pinned_token,
            );
            let tok = match entry.as_ref().map(|e| &e.runtime) {
                Some(ActiveRuntime::Process { pinned_token, .. }) => {
                    pinned_token.or(pre_pinned_token)
                }
                _ => pre_pinned_token.or_else(|| saved_entry.as_ref().and_then(|s| s.pinned_token)),
            };
            (entry, scope, tok)
        };
        let Some(entry) = entry else {
            let (val, saw_pinned) = self
                .stop_unmanaged_or_external(&cfg, principal, delete, reason, pre_pinned_token)
                .await?;
            let scope = if saw_pinned
                && matches!(
                    checkpoint_scope,
                    CheckpointScope::Primary | CheckpointScope::PrimaryDir(_)
                )
            {
                CheckpointScope::Skip
            } else {
                checkpoint_scope
            };
            return Ok((val, scope));
        };

        let spec = entry.spec;
        let exit_ctx = ExitContext {
            checkpoint_scope: checkpoint_scope.clone(),
            pinned_token: entry_pinned_token,
        };
        let val = match entry.runtime {
            ActiveRuntime::Inproc { cancel, started_at, .. } => {
                cancel.cancel();
                if !suppress_exit {
                    self.finalize_exit_with_ctx(
                        ChildExitInfo {
                            principal: principal.to_string(),
                            scheme: INPROC_SCHEME.into(),
                            endpoint: format!("{INPROC_SCHEME}://{principal}"),
                            pid: None,
                            exit_code: Some(0),
                            summary: "stopped".into(),
                            clean: true,
                            stopped_by_parent: true,
                            stop_reason: Some(reason.to_string()),
                            delete_actor: delete,
                            uptime_ms: started_at.elapsed().as_millis() as i64,
                            log_tail: None,
                            spec,
                        },
                        exit_ctx,
                    )
                    .await;
                }
                json!({
                    "ok": true,
                    "principal": principal,
                    "scheme": INPROC_SCHEME,
                    "status": "stopped",
                    "deleted": delete,
                })
            }
            ActiveRuntime::Process {
                scheme,
                endpoint,
                child,
                stdin,
                pid,
                started_at,
                stop_flag,
                delete_flag,
                suppress_exit_hook,
                ..
            } => {
                self.stop_process_runtime(
                    &cfg,
                    spec,
                    StopProcessArgs {
                        principal,
                        scheme,
                        endpoint,
                        child,
                        stdin,
                        pid,
                        started_at,
                        stop_flag,
                        delete_flag,
                        suppress_exit_hook,
                        exit_ctx,
                        delete,
                        reason,
                        suppress_exit,
                    },
                )
                .await?
            }
            ActiveRuntime::Remote { scheme, transport, handle, started_at } => {
                let endpoint = handle.endpoint.clone();
                if let Err(e) = transport.stop(principal, &handle, cfg.stop_grace).await {
                    self.release_after_aborted_transition(&cfg, principal, entry_pinned_token);
                    return Err(e);
                }
                if !suppress_exit {
                    self.finalize_exit_with_ctx(
                        ChildExitInfo {
                            principal: principal.to_string(),
                            scheme: scheme.clone(),
                            endpoint,
                            pid: None,
                            exit_code: Some(0),
                            summary: "stopped".into(),
                            clean: true,
                            stopped_by_parent: true,
                            stop_reason: Some(reason.to_string()),
                            delete_actor: delete,
                            uptime_ms: started_at.elapsed().as_millis() as i64,
                            log_tail: None,
                            spec,
                        },
                        exit_ctx,
                    )
                    .await;
                }
                json!({
                    "ok": true,
                    "principal": principal,
                    "scheme": scheme,
                    "status": "stopped",
                    "deleted": delete,
                })
            }
        };
        Ok((val, checkpoint_scope))
    }

    async fn stop_unmanaged_or_external(
        &self,
        cfg: &SpawnConfig,
        principal: &str,
        delete: bool,
        reason: &str,
        pre_pinned_token: Option<u64>,
    ) -> Result<(Value, bool), String> {
        let ext_entry = if delete {
            lock_or_recover(&self.shared.externals).remove(principal)
        } else {
            lock_or_recover(&self.shared.externals).get(principal).cloned()
        };
        if let Some(ext_actor) = ext_entry {
            let saw_pinned = pre_pinned_token.is_some()
                || cfg
                    .extension
                    .as_ref()
                    .and_then(|e| e.pinned_child_token(principal))
                    .is_some();
            if delete {
                if let Some(ref ext) = cfg.extension {
                    ext.after_exit(
                        &cfg.self_principal,
                        &ChildExitInfo {
                            principal: principal.to_string(),
                            scheme: ext_actor.scheme.clone(),
                            endpoint: ext_actor.endpoint.clone(),
                            pid: None,
                            exit_code: None,
                            summary: "unregistered".into(),
                            clean: true,
                            stopped_by_parent: true,
                            stop_reason: Some(reason.to_string()),
                            delete_actor: true,
                            uptime_ms: 0,
                            log_tail: None,
                            spec: ext_actor.spec,
                        },
                    )
                    .await;
                }
            }
            return Ok((
                json!({
                    "ok": true,
                    "principal": principal,
                    "scheme": ext_actor.scheme,
                    "supervised": false,
                    "status": if delete { "unregistered" } else { "unmanaged_external" },
                    "deleted": delete,
                }),
                saw_pinned,
            ));
        }
        let mut saw_pinned = pre_pinned_token.is_some();
        if let Some(ref ext) = cfg.extension {
            let pinned_tok = ext.pinned_child_token(principal);
            saw_pinned |= pinned_tok.is_some();
            let requested =
                ext.request_graceful_stop(&cfg.self_principal, principal, reason).await?;
            let terminated_pid = ext
                .terminate_detached_child(&cfg.self_principal, principal, cfg.stop_grace)
                .await?;
            if requested || terminated_pid.is_some() {
                if let Some(tok) = pinned_tok {
                    if !self.is_running(principal) {
                        self.take_saved_spec_for_token(principal, tok);
                    }
                }
                ext.after_exit(
                    &cfg.self_principal,
                    &ChildExitInfo {
                        principal: principal.to_string(),
                        scheme: cfg.default_scheme.clone(),
                        endpoint: format!("{AGENT_SCHEME}://{principal}"),
                        pid: terminated_pid,
                        exit_code: None,
                        summary: "stopped".into(),
                        clean: true,
                        stopped_by_parent: true,
                        stop_reason: Some(reason.to_string()),
                        delete_actor: delete,
                        uptime_ms: 0,
                        log_tail: None,
                        spec: ChildSpec { principal: principal.to_string(), ..Default::default() },
                    },
                )
                .await;
                if let Some(tok) = pinned_tok {
                    self.release_pinned_child(cfg, principal, tok);
                }
                return Ok((
                    json!({
                        "ok": true,
                        "principal": principal,
                        "status": if terminated_pid.is_some() { "stopped" } else { "shutdown_requested" },
                        "pid": terminated_pid,
                        "deleted": delete,
                    }),
                    saw_pinned,
                ));
            }
            if delete {
                if let Some(tok) = pinned_tok {
                    self.release_pinned_child(cfg, principal, tok);
                }
            }
        }
        Ok((
            json!({
                "ok": true,
                "principal": principal,
                "status": "not_running",
                "deleted": delete,
            }),
            saw_pinned,
        ))
    }

    async fn stop_process_runtime(
        &self,
        cfg: &SpawnConfig,
        spec: ChildSpec,
        a: StopProcessArgs<'_>,
    ) -> Result<Value, String> {
        a.stop_flag.store(true, Ordering::Release);
        a.delete_flag.store(a.delete, Ordering::Release);
        if a.suppress_exit {
            a.suppress_exit_hook.store(true, Ordering::Release);
        }
        lock_or_recover(&a.stdin).take();
        // Claim `child` before requesting cooperative shutdown so the background exit watcher
        // cannot race `finalize_exit` with `stop_reason: None` and drop a preserved checkpoint.
        let taken = lock_or_recover(&a.child).take();
        if let Some(ref ext) = cfg.extension {
            let _ = ext.request_graceful_stop(&cfg.self_principal, a.principal, a.reason).await;
        }
        let grace = cfg.stop_grace;
        let (term_out, uptime_ms) = match taken {
            Some(mut proc_child) => {
                let coop_budget = grace.min(Duration::from_millis(400));
                let coop_deadline = Instant::now() + coop_budget;
                let mut coop_status = None;
                if cfg.extension.is_some() || a.scheme == STDIO_SCHEME {
                    while Instant::now() < coop_deadline {
                        if let Ok(Some(st)) = proc_child.try_wait() {
                            coop_status = Some(st);
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
                let rem = grace.saturating_sub(coop_budget);
                let res = match coop_status {
                    Some(st) => TerminateOutcome { status: Some(st), escalated_sigkill: false },
                    None => tokio::task::spawn_blocking(move || {
                        terminate_process_group(&mut proc_child, rem.max(Duration::from_millis(250)))
                    })
                    .await
                    .unwrap_or(TerminateOutcome { status: None, escalated_sigkill: true }),
                };
                (res, a.started_at.elapsed().as_millis() as i64)
            }
            None => (
                TerminateOutcome { status: None, escalated_sigkill: false },
                a.started_at.elapsed().as_millis() as i64,
            ),
        };
        let (exit_code, summary, clean) = describe_exit(term_out.status);
        if !a.suppress_exit {
            self.finalize_exit_with_ctx(
                ChildExitInfo {
                    principal: a.principal.to_string(),
                    scheme: a.scheme.clone(),
                    endpoint: a.endpoint,
                    pid: Some(a.pid),
                    exit_code,
                    summary,
                    clean,
                    stopped_by_parent: true,
                    stop_reason: Some(a.reason.to_string()),
                    delete_actor: a.delete,
                    uptime_ms,
                    log_tail: None,
                    spec,
                },
                a.exit_ctx,
            )
            .await;
        }
        Ok(json!({
            "ok": true,
            "principal": a.principal,
            "scheme": a.scheme,
            "pid": a.pid,
            "status": "stopped",
            "escalated_sigkill": term_out.escalated_sigkill,
            "deleted": a.delete,
        }))
    }

    /// Performs a rolling graceful drain + restart across matching child agents.
    pub async fn reload(&self, args: AgentReloadArgs) -> Result<AgentReloadReport, String> {
        if matches!(args.max_concurrent, Some(0)) {
            return Err("max_concurrent must be >= 1".into());
        }
        let cfg = self.config();
        let drain_secs = match args.drain_timeout_secs {
            Some(0) => return Err("drain_timeout_secs must be >= 1".into()),
            Some(s) if s > MAX_RELOAD_DRAIN_TIMEOUT_SECS => {
                return Err(format!(
                    "drain_timeout_secs ({s}) exceeds max ({MAX_RELOAD_DRAIN_TIMEOUT_SECS})"
                ));
            }
            Some(s) => s,
            None => cfg.reload_drain_timeout_secs.clamp(1, MAX_RELOAD_DRAIN_TIMEOUT_SECS),
        };
        let drain_dur = Duration::from_secs(drain_secs);
        let reason = opt_trimmed(args.reason.as_deref()).unwrap_or_else(|| "agent_reload".into());
        let _guard = self
            .shared
            .reload_lock
            .try_lock()
            .map_err(|_| "agent_reload already in progress".to_string())?;

        let role_filter: BTreeSet<String> = args
            .roles
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| opt_trimmed(Some(&r)))
            .collect();
        let targets = self.collect_reload_targets(&cfg, args.principals)?;
        let ext_meta: BTreeMap<String, (Option<String>, bool)> = match &cfg.extension {
            Some(ext) => ext
                .reload_candidates(&cfg.self_principal)?
                .into_iter()
                .map(|(id, r, off)| (id, (r, off)))
                .collect(),
            None => BTreeMap::new(),
        };

        let mut results = Vec::with_capacity(targets.len());
        let mut cancelled = false;
        for principal in targets {
            if cfg.shutdown.is_cancelled() {
                cancelled = true;
                results.push(reload_outcome_simple(
                    principal,
                    ReloadItemStatus::Cancelled,
                    0,
                    Some("supervisor shutting down".into()),
                ));
                continue;
            }
            if principal == cfg.self_principal {
                results.push(reload_outcome_simple(
                    principal,
                    ReloadItemStatus::Skipped,
                    0,
                    Some("cannot reload self".into()),
                ));
                continue;
            }
            let step_start = Instant::now();
            let active_role = {
                let g = lock_or_recover(&self.shared.active);
                g.get(&principal).map(|e| e.spec.role.clone())
            };
            let Some(active_role) = active_role else {
                if let Some(outcome) =
                    self.skipped_reload_outcome(&principal, &ext_meta, &role_filter, step_start)
                {
                    results.push(outcome);
                }
                continue;
            };
            if !role_filter.is_empty()
                && active_role.as_deref().is_none_or(|r| !role_filter.contains(r))
            {
                continue;
            }
            let outcome = self.reload_single(&cfg, &principal, drain_dur, &reason, step_start).await;
            if outcome.status == ReloadItemStatus::Cancelled {
                cancelled = true;
            }
            results.push(outcome);
        }
        if cancelled {
            return Err("agent_reload cancelled: supervisor shutting down".into());
        }
        let reloaded = results.iter().filter(|r| r.status == ReloadItemStatus::Reloaded).count();
        let skipped = results.iter().filter(|r| r.status == ReloadItemStatus::Skipped).count();
        let failed = results.iter().filter(|r| r.status == ReloadItemStatus::Failed).count();
        Ok(AgentReloadReport {
            ok: failed == 0 && !cancelled,
            cancelled,
            drain_timeout_secs: drain_secs,
            reloaded,
            skipped,
            failed,
            results,
        })
    }

    fn collect_reload_targets(
        &self,
        cfg: &SpawnConfig,
        principals: Option<Vec<String>>,
    ) -> Result<Vec<String>, String> {
        match principals {
            Some(raw_list) => {
                let explicit = clean_opt_list(Some(raw_list)).unwrap_or_default();
                if explicit.is_empty() {
                    return Err("principals must not be empty when specified".into());
                }
                let mut seen = BTreeSet::new();
                Ok(explicit.into_iter().filter(|p| seen.insert(p.clone())).collect())
            }
            None => {
                let mut set: BTreeSet<String> =
                    lock_or_recover(&self.shared.active).keys().cloned().collect();
                if let Some(ref ext) = cfg.extension {
                    for (id, _, _) in ext.reload_candidates(&cfg.self_principal)? {
                        set.insert(id);
                    }
                }
                set.remove(&cfg.self_principal);
                Ok(set.into_iter().collect())
            }
        }
    }

    fn skipped_reload_outcome(
        &self,
        principal: &str,
        ext_meta: &BTreeMap<String, (Option<String>, bool)>,
        role_filter: &BTreeSet<String>,
        step_start: Instant,
    ) -> Option<ReloadAgentOutcome> {
        if !role_filter.is_empty() {
            let r = ext_meta.get(principal).and_then(|(r, _)| r.as_deref());
            if r.is_none_or(|rv| !role_filter.contains(rv)) {
                return None;
            }
        }
        let (item_status, skip_reason) = match ext_meta.get(principal) {
            Some((_, true)) => (ReloadItemStatus::Skipped, "offline"),
            Some((_, false)) => (
                ReloadItemStatus::Skipped,
                "unmanaged (not a live child of this supervisor)",
            ),
            None if self.saved_spec(principal).is_some() => (ReloadItemStatus::Skipped, "not running"),
            None => (ReloadItemStatus::Failed, "agent not found"),
        };
        Some(reload_outcome_simple(
            principal.to_string(),
            item_status,
            step_start.elapsed().as_millis() as u64,
            Some(skip_reason.into()),
        ))
    }

    async fn reload_single(
        &self,
        cfg: &SpawnConfig,
        principal: &str,
        drain_dur: Duration,
        reason: &str,
        step_start: Instant,
    ) -> ReloadAgentOutcome {
        // Capture the pinned binding token before `active.remove` so a concurrent release after
        // removal fails closed in `spawn_restart_spec` instead of reloading onto primary.
        let pre_reload_token = cfg.extension.as_ref().and_then(|e| e.pinned_child_token(principal));
        let pre_pinned = pre_reload_token.is_some();
        let restart_spec = self.resolve_reload_spec(cfg, principal, pre_pinned);
        let (entry, saved_token) = {
            let mut active = lock_or_recover(&self.shared.active);
            let entry = active.remove(principal);
            let saved_token = entry.as_ref().and_then(|_| {
                lock_or_recover(&self.shared.saved_specs)
                    .get(principal)
                    .and_then(|s| s.pinned_token)
            });
            (entry, saved_token)
        };
        let Some(entry) = entry else {
            return reload_outcome_simple(
                principal.to_string(),
                ReloadItemStatus::Skipped,
                step_start.elapsed().as_millis() as u64,
                Some("exited before reload".into()),
            );
        };
        let reload_token = match &entry.runtime {
            ActiveRuntime::Process { pinned_token, .. } => {
                pinned_token.or(saved_token).or(pre_reload_token)
            }
            _ => saved_token.or(pre_reload_token),
        };
        let mut spec = if reload_token != pre_reload_token {
            entry.spec.clone()
        } else {
            restart_spec.unwrap_or_else(|| entry.spec.clone())
        };
        spec.workspace = None;
        let mut old_pid = None;
        let drained_gracefully;
        let mut escalated_sigterm = false;
        let mut escalated_sigkill = false;

        match entry.runtime {
            ActiveRuntime::Inproc { cancel, .. } => {
                cancel.cancel();
                drained_gracefully = true;
            }
            ActiveRuntime::Remote { transport, handle, .. } => {
                if let Err(e) = transport.stop(principal, &handle, drain_dur).await {
                    self.release_after_aborted_transition(cfg, principal, reload_token);
                    return reload_outcome_simple(
                        principal.to_string(),
                        ReloadItemStatus::Failed,
                        step_start.elapsed().as_millis() as u64,
                        Some(e),
                    );
                }
                drained_gracefully = true;
            }
            ActiveRuntime::Process {
                child,
                stdin,
                pid,
                stop_flag,
                suppress_exit_hook,
                ..
            } => {
                old_pid = Some(pid);
                stop_flag.store(true, Ordering::Release);
                suppress_exit_hook.store(true, Ordering::Release);
                lock_or_recover(&stdin).take();
                if let Some(ref ext) = cfg.extension {
                    let _ = ext.request_graceful_stop(&cfg.self_principal, principal, reason).await;
                }
                let drain = drain_process_for_reload(cfg, child, drain_dur).await;
                if drain.cancelled {
                    self.release_after_aborted_transition(cfg, principal, reload_token);
                    return ReloadAgentOutcome {
                        principal: principal.to_string(),
                        status: ReloadItemStatus::Cancelled,
                        old_pid,
                        new_pid: None,
                        drained_gracefully: false,
                        escalated_sigterm: false,
                        escalated_sigkill: false,
                        duration_ms: step_start.elapsed().as_millis() as u64,
                        reason: Some("supervisor shutting down".into()),
                    };
                }
                drained_gracefully = drain.drained_gracefully;
                escalated_sigterm = drain.escalated_sigterm;
                escalated_sigkill = drain.escalated_sigkill;
            }
        }

        if cfg.shutdown.is_cancelled() {
            self.release_after_aborted_transition(cfg, principal, reload_token);
            return ReloadAgentOutcome {
                principal: principal.to_string(),
                status: ReloadItemStatus::Cancelled,
                old_pid,
                new_pid: None,
                drained_gracefully,
                escalated_sigterm,
                escalated_sigkill,
                duration_ms: step_start.elapsed().as_millis() as u64,
                reason: Some("supervisor shutting down".into()),
            };
        }

        match self.spawn_restart_spec(spec, true, reload_token).await {
            Ok(val) => {
                let new_pid = val.get("pid").and_then(Value::as_u64).map(|n| n as u32);
                let _ = self
                    .dispatch_lifecycle(Event::new(
                        EVENT_SPAWN_RELOADED,
                        json!({
                            "parent": cfg.self_principal,
                            "principal": principal,
                            "old_pid": old_pid,
                            "new_pid": new_pid,
                            "drained_gracefully": drained_gracefully,
                            "escalated_sigterm": escalated_sigterm,
                            "escalated_sigkill": escalated_sigkill,
                            "reason": reason,
                            "now_ms": now_epoch_ms(),
                        }),
                    ))
                    .await;
                ReloadAgentOutcome {
                    principal: principal.to_string(),
                    status: ReloadItemStatus::Reloaded,
                    old_pid,
                    new_pid,
                    drained_gracefully,
                    escalated_sigterm,
                    escalated_sigkill,
                    duration_ms: step_start.elapsed().as_millis() as u64,
                    reason: None,
                }
            }
            Err(e) => {
                self.release_after_aborted_transition(cfg, principal, reload_token);
                ReloadAgentOutcome {
                    principal: principal.to_string(),
                    status: ReloadItemStatus::Failed,
                    old_pid,
                    new_pid: None,
                    drained_gracefully,
                    escalated_sigterm,
                    escalated_sigkill,
                    duration_ms: step_start.elapsed().as_millis() as u64,
                    reason: Some(e),
                }
            }
        }
    }

    fn resolve_reload_spec(
        &self,
        cfg: &SpawnConfig,
        principal: &str,
        is_pinned: bool,
    ) -> Option<ChildSpec> {
        let ext = cfg.extension.as_ref()?;
        if is_pinned {
            return self.saved_spec(principal);
        }
        let mut s = ext.load_saved_spec(principal).ok().flatten()?;
        if let Some(prev) = self.saved_spec(principal) {
            if s.cmd.is_none() {
                s.cmd = prev.cmd;
            }
            if s.cwd.is_none() {
                s.cwd = prev.cwd;
            }
            for (k, v) in prev.env {
                s.env.entry(k).or_insert(v);
            }
            if s.keep_alive.is_none() {
                s.keep_alive = prev.keep_alive;
            }
            if s.inproc.is_none() {
                s.inproc = prev.inproc;
            }
            if !prev.target.is_empty() {
                s.target = prev.target;
            }
        }
        Some(s)
    }

    /// Terminates and reaps all parent-scoped `inproc://` actors, supervised local process groups
    /// (`proc://`, `stdio://`, including `detach_on_shutdown` pool children), and remote children.
    /// `Detached` `inproc://` actors and zero-supervision external actors intentionally outlive
    /// parent shutdown.
    pub async fn shutdown_all(&self) {
        self.shutdown_inner(false).await;
    }

    /// Graceful supervisor shutdown used on `app.shutdown` (e.g. rolling restart / promote):
    /// preserves `proc://` children spawned with [`ChildSpec::detach_on_shutdown`] without killing
    /// them or marking their Store actors offline so the next supervisor can re-adopt their live
    /// PIDs. All other supervised children are terminated and reaped identically to
    /// [`Self::shutdown_all`].
    pub async fn shutdown_for_restart(&self) {
        self.shutdown_inner(true).await;
    }

    async fn shutdown_inner(&self, preserve_detached_procs: bool) {
        let cfg = self.config();
        let entries: Vec<(String, ManagedEntry)> = {
            let mut g = lock_or_recover(&self.shared.active);
            let all = std::mem::take(&mut *g);
            let mut to_stop = Vec::new();
            for (id, entry) in all {
                if entry.runtime.is_detached_inproc() {
                    g.insert(id, entry);
                } else if preserve_detached_procs && entry.spec.detach_on_shutdown {
                    if let ActiveRuntime::Process { ref scheme, ref suppress_exit_hook, .. } =
                        entry.runtime
                    {
                        if scheme.eq_ignore_ascii_case(PROC_SCHEME) {
                            // Keep the entry registered so an explicit subsequent `shutdown_all()`
                            // still reaps it, while preventing a dying supervisor from racing the
                            // replacement supervisor's exit reconciliation.
                            suppress_exit_hook.store(true, Ordering::Release);
                            g.insert(id, entry);
                            continue;
                        }
                    }
                    to_stop.push((id, entry));
                } else {
                    to_stop.push((id, entry));
                }
            }
            to_stop
        };
        let mut procs = Vec::new();
        let mut remotes = Vec::new();
        for (id, entry) in entries {
            match entry.runtime {
                ActiveRuntime::Inproc { cancel, started_at, .. } => {
                    cancel.cancel();
                    let ep = format!("{INPROC_SCHEME}://{id}");
                    notify_shutdown_exit(self, &cfg, id, INPROC_SCHEME.into(), ep, started_at, entry.spec)
                        .await;
                }
                ActiveRuntime::Process {
                    scheme,
                    endpoint,
                    child,
                    stdin,
                    started_at,
                    stop_flag,
                    suppress_exit_hook,
                    ..
                } => {
                    stop_flag.store(true, Ordering::Release);
                    suppress_exit_hook.store(true, Ordering::Release);
                    lock_or_recover(&stdin).take();
                    if let Some(pc) = lock_or_recover(&child).take() {
                        procs.push(pc);
                    }
                    notify_shutdown_exit(self, &cfg, id, scheme, endpoint, started_at, entry.spec).await;
                }
                ActiveRuntime::Remote { scheme, transport, handle, started_at } => {
                    remotes.push((id, scheme, transport, handle, started_at, entry.spec));
                }
            }
        }
        if !procs.is_empty() {
            let grace = cfg.stop_grace;
            let _ = tokio::task::spawn_blocking(move || reap_process_groups(&mut procs, grace)).await;
        }
        for (id, scheme, transport, rh, started_at, spec) in remotes {
            let endpoint = rh.endpoint.clone();
            let _ = transport.stop(&id, &rh, cfg.stop_grace).await;
            notify_shutdown_exit(self, &cfg, id, scheme, endpoint, started_at, spec).await;
        }
    }
}

struct StopProcessArgs<'a> {
    principal: &'a str,
    scheme: String,
    endpoint: String,
    child: Arc<Mutex<Option<ProcessChild>>>,
    stdin: Arc<Mutex<Option<std::process::ChildStdin>>>,
    pid: u32,
    started_at: Instant,
    stop_flag: Arc<AtomicBool>,
    delete_flag: Arc<AtomicBool>,
    suppress_exit_hook: Arc<AtomicBool>,
    exit_ctx: ExitContext,
    delete: bool,
    reason: &'a str,
    suppress_exit: bool,
}

struct DrainOutcome {
    cancelled: bool,
    drained_gracefully: bool,
    escalated_sigterm: bool,
    escalated_sigkill: bool,
}

async fn drain_process_for_reload(
    cfg: &SpawnConfig,
    child: Arc<Mutex<Option<ProcessChild>>>,
    drain_dur: Duration,
) -> DrainOutcome {
    let deadline = Instant::now() + drain_dur;
    let mut drained_gracefully = false;
    loop {
        if cfg.shutdown.is_cancelled() {
            let taken = lock_or_recover(&child).take();
            if let Some(mut pc) = taken {
                let _ = tokio::task::spawn_blocking(move || {
                    terminate_process_group(&mut pc, Duration::from_millis(DEFAULT_STOP_GRACE_MS))
                })
                .await;
            }
            return DrainOutcome {
                cancelled: true,
                drained_gracefully: false,
                escalated_sigterm: false,
                escalated_sigkill: false,
            };
        }
        let exited = {
            let mut g = lock_or_recover(&child);
            match g.as_mut() {
                Some(c) => match c.try_wait() {
                    Ok(Some(_)) | Err(_) => {
                        g.take();
                        true
                    }
                    Ok(None) => false,
                },
                None => true,
            }
        };
        if exited {
            drained_gracefully = true;
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        tokio::select! {
            _ = cfg.shutdown.cancelled() => {}
            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
    }

    let mut escalated_sigterm = false;
    let mut escalated_sigkill = false;
    if !drained_gracefully {
        let taken = lock_or_recover(&child).take();
        if let Some(mut pc) = taken {
            escalated_sigterm = true;
            let out = tokio::task::spawn_blocking(move || {
                terminate_process_group(&mut pc, Duration::from_millis(DEFAULT_RELOAD_KILL_GRACE_MS))
            })
            .await
            .unwrap_or(TerminateOutcome { status: None, escalated_sigkill: true });
            escalated_sigkill = out.escalated_sigkill;
        }
    }
    DrainOutcome {
        cancelled: false,
        drained_gracefully,
        escalated_sigterm,
        escalated_sigkill,
    }
}

async fn notify_shutdown_exit(
    handle: &SpawnHandle,
    cfg: &SpawnConfig,
    principal: String,
    scheme: String,
    endpoint: String,
    started_at: Instant,
    spec: ChildSpec,
) {
    if let Some(ref ext) = cfg.extension {
        let pinned_tok = ext.pinned_child_token(&principal);
        if let Some(tok) = pinned_tok {
            if !handle.is_running(&principal) {
                handle.take_saved_spec_for_token(&principal, tok);
            }
        }
        ext.after_exit(
            &cfg.self_principal,
            &ChildExitInfo {
                principal: principal.clone(),
                scheme,
                endpoint,
                pid: None,
                exit_code: None,
                summary: "parent_shutdown".into(),
                clean: true,
                stopped_by_parent: true,
                stop_reason: Some("parent_shutdown".into()),
                delete_actor: false,
                uptime_ms: started_at.elapsed().as_millis() as i64,
                log_tail: None,
                spec,
            },
        )
        .await;
        if let Some(tok) = pinned_tok {
            handle.release_pinned_child(cfg, &principal, tok);
        }
    }
}

fn reload_outcome_simple(
    principal: String,
    status: ReloadItemStatus,
    duration_ms: u64,
    reason: Option<String>,
) -> ReloadAgentOutcome {
    ReloadAgentOutcome {
        principal,
        status,
        old_pid: None,
        new_pid: None,
        drained_gracefully: false,
        escalated_sigterm: false,
        escalated_sigkill: false,
        duration_ms,
        reason,
    }
}
