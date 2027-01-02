//! Checkpoint/revert, durable `cron_trigger` & `quota_reset` auto-resume execution, and
//! dynamic `[contracts] agent_runtime = 1` RPC runtime sync on [`AgentCoordinator`].

use super::*;

pub(super) fn register_shared_edge_schemas(sink: &mut dyn GraphSchemaSink) -> Result<(), String> {
    // Match canonical edge schemas in `packages/tasks` and `packages/swarm` regardless of plugin
    // registration order on a shared `Store`.
    sink.register_edge(
        EdgeSchema::any(EdgeKind::new(EDGE_ASSIGNED_TO).expect("valid edge")).with_to_actors([
            ActorHandleKind::Human,
            ActorHandleKind::Agent,
            ActorHandleKind::Role,
        ]),
    )?;
    sink.register_edge(
        EdgeSchema::new(
            EdgeKind::new(EDGE_LEADS).expect("valid edge"),
            std::iter::empty(),
            std::iter::empty(),
        )
        .with_from_actors([ActorHandleKind::Human, ActorHandleKind::Agent]),
    )?;
    let task_kind = NodeKind::new(NODE_KIND_TASK).expect("valid kind");
    sink.register_edge(EdgeSchema::new(
        EdgeKind::new(EDGE_SUBTASK_OF).expect("valid edge"),
        [task_kind.clone()],
        [task_kind],
    ))?;
    for ek in [
        EDGE_ABOUT,
        EDGE_DEPENDS_ON,
        EDGE_DERIVED_FROM,
        EDGE_RELATES_TO,
        EDGE_REPLIES_TO,
        EDGE_WORKING_ON,
    ] {
        sink.register_edge(EdgeSchema::any(EdgeKind::new(ek).expect("valid edge")))?;
    }
    Ok(())
}

fn should_skip_auto_checkpoint(ws: &std::path::Path) -> bool {
    if !ws.is_dir() {
        return true;
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let tmp = std::env::temp_dir();
    crate::checkpoints::is_unscoped_checkpoint_root(ws, home.as_deref(), Some(&tmp))
}

impl AgentCoordinator {
    pub(super) async fn capture_baseline_checkpoint(
        &self,
        sid: &str,
        ready: &AgentSessionRecord,
        ck: Option<&SessionCheckpoint>,
    ) {
        let ws = PathBuf::from(&ready.cwd);
        let mgr = self.inner.checkpoints.clone();
        let store = Arc::clone(&self.inner.store);
        let caller = self.inner.caller.clone();
        let session_id = sid.to_string();
        let checkpoint_id = ck
            .map_or(BASELINE_CHECKPOINT_ID, |c| c.checkpoint_id.as_str())
            .to_string();
        let runtime_ref = ck.and_then(|c| c.runtime_ref.clone());
        let created_at_ms = ready.updated_at_ms;
        let _ = tokio::task::spawn_blocking(move || {
            if should_skip_auto_checkpoint(&ws) {
                return;
            }
            let _ = mgr.capture(
                store.as_ref(),
                &caller,
                CaptureCheckpointParams {
                    session_id: &session_id,
                    checkpoint_id: &checkpoint_id,
                    turn_seq: 0,
                    turn_id: "init",
                    runtime_ref: runtime_ref.as_deref(),
                    label: Some("Initial workspace baseline"),
                    workspace_root: &ws,
                    tracked_paths: &[],
                    created_at_ms,
                },
            );
        })
        .await;
    }

    pub(super) async fn capture_turn_checkpoint(
        &self,
        sid: &str,
        cwd: &str,
        turn_id: &str,
        c: &mut SessionCheckpoint,
    ) {
        let ws = PathBuf::from(cwd);
        let mgr = self.inner.checkpoints.clone();
        let store = Arc::clone(&self.inner.store);
        let caller = self.inner.caller.clone();
        let session_id = sid.to_string();
        let checkpoint_id = c.checkpoint_id.clone();
        let turn_seq = c.turn_seq;
        let tid = turn_id.to_string();
        let runtime_ref = c.runtime_ref.clone();
        let label = c.label.clone();
        let created_at_ms = c.created_at_ms;
        let captured = tokio::task::spawn_blocking(move || {
            if should_skip_auto_checkpoint(&ws) {
                return None;
            }
            mgr.capture(
                store.as_ref(),
                &caller,
                CaptureCheckpointParams {
                    session_id: &session_id,
                    checkpoint_id: &checkpoint_id,
                    turn_seq,
                    turn_id: &tid,
                    runtime_ref: runtime_ref.as_deref(),
                    label: label.as_deref(),
                    workspace_root: &ws,
                    tracked_paths: &[],
                    created_at_ms,
                },
            )
            .ok()
        })
        .await
        .ok()
        .flatten();
        if let Some(manifest) = captured {
            if c.workspace_ref.is_none() {
                c.workspace_ref = Some(manifest.workspace_ref.clone());
                let cid = c.checkpoint_id.clone();
                let wref = manifest.workspace_ref;
                let _ = self
                    .update_session_async(sid, move |r| {
                        if let Some(slot) = r.checkpoints.iter_mut().find(|x| x.checkpoint_id == cid)
                        {
                            slot.workspace_ref = Some(wref.clone());
                        }
                    })
                    .await;
            }
        }
    }

    pub fn list_file_checkpoints(
        &self,
        session_id: &str,
    ) -> Result<Vec<FileCheckpointManifest>, CheckpointError> {
        let sid = req_str("session_id", session_id)
            .map_err(|m| CheckpointError::new(CheckpointErrorCode::NotFound, m))?;
        self.require_session(&sid)
            .map_err(|m| CheckpointError::new(CheckpointErrorCode::NotFound, m))?;
        self.inner
            .checkpoints
            .list_for_session(self.inner.store.as_ref(), &sid)
    }
    pub fn list_quota_auto_resumes(
        &self,
        session_id: Option<&str>,
        active_only: bool,
    ) -> Result<Vec<QuotaAutoResumeRecord>, String> {
        list_quota_auto_resumes(self.inner.store.as_ref(), session_id, active_only)
    }
    pub fn cancel_quota_auto_resume(&self, session_id: &str) -> Result<usize, String> {
        let sid = req_str("session_id", session_id)?;
        cancel_session_quota_wakes(
            self.inner.store.as_ref(),
            &self.inner.caller,
            &sid,
            "user_cancelled",
            true,
            epoch_now_ms(),
        )
    }
    pub fn schedule_quota_auto_resume(
        &self,
        session_id: &str,
        effective_bucket_key: &str,
        constraint_id: Option<&str>,
        reset_at_ms: i64,
        prompt_override: Option<&str>,
        now_ms: i64,
    ) -> Result<Option<QuotaAutoResumeRecord>, String> {
        let sid = req_str("session_id", session_id)?;
        let cur = self.require_session(&sid)?;
        if cur.status == SessionStatus::Closed {
            return Ok(None);
        }
        if cur
            .last_error
            .as_ref()
            .is_some_and(|e| !can_wake_failure_for_quota_reset(e.code))
        {
            return Ok(None);
        }
        let policy = self.quota_auto_resume_policy();
        schedule_quota_reset_wake(
            self.inner.store.as_ref(),
            &self.inner.caller,
            &policy,
            ScheduleQuotaWakeInput {
                session_id: &sid,
                agent_id: &cur.agent_id,
                runtime_id: &cur.runtime_id,
                signal: QuotaResetSignal {
                    effective_bucket_key: effective_bucket_key.to_string(),
                    constraint_id: constraint_id.map(ToString::to_string),
                    reset_at_ms,
                },
                prompt_override,
                now_ms,
            },
        )
    }
    /// Synchronizes all enabled `[contracts] agent_runtime = 1` plugins over `core::rpc` v1 with
    /// zero vendor coupling, returning any per-plugin discovery warnings while keeping every
    /// healthy runtime registered and pruning disabled/removed plugins.
    pub async fn sync_rpc_runtimes(
        &self,
        plugin_ids: &[String],
        caller: Arc<dyn RpcAgentRuntimeCaller>,
    ) -> Vec<String> {
        self.sync_rpc_runtimes_with_generations(plugin_ids, None, caller)
            .await
    }

    /// Like [`Self::sync_rpc_runtimes`], additionally disconnecting live sessions owned by any
    /// runtime plugin whose running generation changed or disappeared from `runtime_generations`.
    pub async fn sync_rpc_runtimes_with_generations(
        &self,
        plugin_ids: &[String],
        runtime_generations: Option<&BTreeMap<String, String>>,
        caller: Arc<dyn RpcAgentRuntimeCaller>,
    ) -> Vec<String> {
        let desired: BTreeSet<String> = plugin_ids
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let stale: Vec<(String, String)> = {
            let mut g = lock_or_recover(&self.inner.rpc_runtimes);
            let removed: Vec<(String, String)> = g
                .iter()
                .filter(|(pid, _)| !desired.contains(pid.as_str()))
                .map(|(pid, rid)| (pid.clone(), rid.clone()))
                .collect();
            for (pid, _) in &removed {
                g.remove(pid);
            }
            removed
        };
        let mut warnings = Vec::new();
        for (pid, rid) in stale {
            lock_or_recover(&self.inner.rpc_runtime_generations).remove(&pid);
            self.disconnect_runtime_sessions_async(&rid, "agent_runtime_removed")
                .await;
            match self
                .inner
                .registry
                .unregister_runtime_deferring_dependents(&rid)
            {
                Ok(ws) => warnings.extend(ws),
                Err(e) => warnings.push(format!("unregister '{pid}': {e}")),
            }
        }
        for pid in desired {
            if let Some(gens) = runtime_generations {
                let next_gen = gens.get(&pid).map(String::as_str);
                let prev_gen = lock_or_recover(&self.inner.rpc_runtime_generations)
                    .get(&pid)
                    .cloned();
                if let Some(prev) = prev_gen {
                    if next_gen != Some(prev.as_str()) {
                        lock_or_recover(&self.inner.rpc_runtime_generations).remove(&pid);
                        let reason = if next_gen.is_some() {
                            "agent_runtime_restarted"
                        } else {
                            "agent_runtime_exited"
                        };
                        self.disconnect_runtime_sessions_async(&pid, reason).await;
                    }
                }
            }
            match RpcAgentRuntime::connect(
                pid.clone(),
                Arc::clone(&caller),
                self.inner.event_router.clone(),
            )
            .await
            {
                Ok(rt) => {
                    let rid = rt.descriptor().runtime_id.clone();
                    if rid != pid {
                        warnings.push(format!(
                            "register '{pid}': runtime_id '{rid}' must match plugin id '{pid}'"
                        ));
                        continue;
                    }
                    match self.register_runtime(Arc::new(rt)) {
                        Ok(()) => {
                            lock_or_recover(&self.inner.rpc_runtimes).insert(pid.clone(), rid);
                            if let Some(gen_id) =
                                runtime_generations.and_then(|m| m.get(&pid)).cloned()
                            {
                                lock_or_recover(&self.inner.rpc_runtime_generations)
                                    .insert(pid, gen_id);
                            }
                        }
                        Err(e) => warnings.push(format!("register '{pid}': {e}")),
                    }
                }
                Err(e) => {
                    if lock_or_recover(&self.inner.rpc_runtime_generations)
                        .remove(&pid)
                        .is_some()
                    {
                        self.disconnect_runtime_sessions_async(&pid, "agent_runtime_unavailable")
                            .await;
                    }
                    warnings.push(format!("describe '{pid}': {e}"));
                }
            }
        }
        self.inner
            .rpc_runtimes_synced
            .store(true, Ordering::Release);
        warnings
    }

    /// Marks every live session owned by `runtime_id` as `Disconnected` and cancels pending
    /// interactions/turns so standing supervisors and callers can cleanly resume.
    pub fn disconnect_runtime_sessions(&self, runtime_id: &str, reason: &str) -> Vec<String> {
        let sids: Vec<String> = lock_or_recover(&self.inner.live)
            .iter()
            .filter(|(_, l)| l.runtime.descriptor().runtime_id == runtime_id)
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in &sids {
            self.on_disconnect(sid, reason);
        }
        sids
    }

    async fn disconnect_runtime_sessions_async(
        &self,
        runtime_id: &str,
        reason: &str,
    ) -> Vec<String> {
        let rid = runtime_id.to_string();
        let why = reason.to_string();
        self.store_op(move |c| Ok(c.disconnect_runtime_sessions(&rid, &why)))
            .await
            .unwrap_or_default()
    }

    pub(crate) async fn disconnect_session_async(&self, session_id: &str, reason: &str) {
        self.on_disconnect_async(session_id, reason).await;
    }

    pub(crate) async fn create_standing_session(
        &self,
        req: CreateSessionRequest,
        deploy_name: &str,
    ) -> Result<AgentSessionRecord, String> {
        self.create_session_inner(req, None, Some(deploy_name.to_string()), true)
            .await
    }

    /// Opens an ephemeral overflow session sharing the primary standing deployment's
    /// byte-identical system prompt while leaving `standing_deploy = None` so closing it never
    /// pauses or replaces the primary standing session.
    pub(crate) async fn create_standing_overflow_session(
        &self,
        req: CreateSessionRequest,
        parent_session_id: Option<String>,
    ) -> Result<AgentSessionRecord, String> {
        self.create_session_inner(req, parent_session_id, None, true)
            .await
    }

    pub(crate) async fn resume_standing_session(
        &self,
        req: ResumeSessionRequest,
        preserve_quota_wakes: bool,
    ) -> Result<AgentSessionRecord, String> {
        self.resume_session_inner(req, preserve_quota_wakes, true)
            .await
    }

    pub(crate) fn is_session_live(&self, session_id: &str) -> bool {
        lock_or_recover(&self.inner.live).contains_key(session_id)
    }

    pub(crate) fn set_standing_guard(&self, session_id: &str, deploy_name: &str) {
        lock_or_recover(&self.inner.standing_guards)
            .insert(session_id.to_string(), deploy_name.to_string());
    }

    pub(crate) fn clear_standing_guard(&self, session_id: &str, deploy_name: &str) {
        let mut g = lock_or_recover(&self.inner.standing_guards);
        if g.get(session_id).is_some_and(|d| d == deploy_name) {
            g.remove(session_id);
        }
    }

    pub(crate) fn is_standing_guarded(&self, session_id: &str) -> bool {
        lock_or_recover(&self.inner.standing_guards).contains_key(session_id)
    }

    pub(crate) fn prepare_standing_resume(
        &self,
        session_id: &str,
        principal: &str,
        deploy_name: &str,
        reason: &str,
    ) -> Result<AgentSessionRecord, String> {
        let cur = self.require_session(session_id)?;
        if let Some(ref existing_p) = cur.principal {
            if existing_p != principal {
                return Err(format!(
                    "standing session '{session_id}' belongs to principal '{existing_p}', expected '{principal}'"
                ));
            }
        }
        let is_live = self.is_session_live(session_id);
        let orphan_active =
            !is_live && (cur.status.is_turn_active() || cur.status == SessionStatus::Creating);
        let needs_meta = cur.principal.as_deref() != Some(principal)
            || cur.standing_deploy.as_deref() != Some(deploy_name);
        if !orphan_active && !needs_meta {
            return Ok(cur);
        }
        let fail = TurnFailure::new(TurnFailureCode::Disconnected, redact_secrets(reason));
        self.update_session(session_id, |r| {
            r.principal = Some(principal.to_string());
            r.standing_deploy = Some(deploy_name.to_string());
            if orphan_active && (r.status.is_turn_active() || r.status == SessionStatus::Creating) {
                r.status = SessionStatus::Disconnected;
                r.active_turn_id = None;
                r.last_error = Some(fail.clone());
            }
            r.updated_at_ms = epoch_now_ms();
        })
    }

    /// Cleanly cancels and releases the live runtime connection for `session_id` after a resumable
    /// permission Decision Card suspends (`delivery_mode = "paused"`), preserving session-scoped
    /// `AlwaysAllow` grants and the persisted `runtime_session_id` for a later fresh-connection
    /// `Resume`, without sending a denial reply or posting a timeout message.
    pub(crate) async fn suspend_turn_for_approval(
        &self,
        session_id: &str,
        expected_turn: Option<&str>,
        reason: &str,
    ) {
        let Ok(sid) = req_str("session_id", session_id) else {
            return;
        };
        let removed = {
            let mut g = lock_or_recover(&self.inner.live);
            let matches = g.get(&sid).is_some_and(|l| match expected_turn {
                Some(tid) => l.active_turn.as_ref().map(|a| a.turn_id.as_str()) == Some(tid),
                None => true,
            });
            if matches {
                g.remove(&sid)
            } else {
                None
            }
        };
        let Some(mut l) = removed else {
            return;
        };
        let popped = l.active_turn.take();
        self.inner
            .inbox
            .clear_session_turn_context(&sid, popped.as_ref().map(|t| t.turn_id.as_str()));
        {
            let susp_sid = sid.clone();
            let susp_reason = reason.to_string();
            let _ = self
                .store_op(move |c| {
                    let _ = c.inner.inbox.suspend_or_cancel_session(
                        &susp_sid,
                        &susp_reason,
                        false,
                    );
                    Ok(())
                })
                .await;
        }
        l.session_cancel.cancel();
        l.revoke_bridges();
        self.inner.event_router.unbind(&sid);
        self.inner.inbox.wait_for_session_drained(&sid).await;
        if !l.runtime_session_id.is_empty() {
            // Close directly (matching `close_session_with_timeout`) rather than calling
            // `cancel_turn` first, so peer runtimes do not write a synthetic `timeout`
            // denial response into the native session transcript before shutdown.
            let _ = tokio::time::timeout(
                DEFAULT_RUNTIME_CANCEL_TIMEOUT,
                l.runtime.close_session(&l.runtime_session_id),
            )
            .await;
        }
        l.shutdown_bridges().await;
        let now = epoch_now_ms();
        let _ = self
            .update_session_async(&sid, move |r| {
                if r.status != SessionStatus::Closed {
                    r.status = SessionStatus::Interrupted;
                    r.last_error = None;
                }
                r.active_turn_id = None;
                r.updated_at_ms = now;
            })
            .await;
        finish_active(popped, &sid, STOP_REASON_APPROVAL_PAUSED, None);
    }

    pub(crate) async fn close_session_internal(
        &self,
        session_id: &str,
        preserve_quota_wakes: bool,
    ) -> Result<AgentSessionRecord, String> {
        self.close_session_with_timeout(session_id, preserve_quota_wakes, None)
            .await
    }

    pub(crate) async fn close_session_with_timeout(
        &self,
        session_id: &str,
        preserve_quota_wakes: bool,
        close_timeout: Option<Duration>,
    ) -> Result<AgentSessionRecord, String> {
        let sid = req_str("session_id", session_id)?;
        let cur = self.require_session_async(&sid).await?;
        let removed = lock_or_recover(&self.inner.live).remove(&sid);
        {
            let cancel_sid = sid.clone();
            let drain_res = self
                .store_op(move |c| {
                    let _ = c
                        .inner
                        .inbox
                        .suspend_or_cancel_session(&cancel_sid, "session_closed", true)?;
                    Ok(())
                })
                .await;
            if let Some(ref l) = removed {
                l.session_cancel.cancel();
                l.revoke_bridges();
                self.inner.event_router.unbind(&sid);
            }
            drain_res?;
            self.inner.inbox.wait_for_session_drained(&sid).await;
        }
        if cur.status == SessionStatus::Closed && removed.is_none() {
            if !preserve_quota_wakes {
                self.cancel_quota_wakes_async(&sid, "session_closed", false, epoch_now_ms())
                    .await;
            }
            return Ok(cur);
        }
        let close_err = match removed {
            Some(mut l) => {
                finish_active(l.active_turn.take(), &sid, "session_closed", None);
                let err = if l.runtime_session_id.is_empty() {
                    None
                } else if let Some(limit) = close_timeout {
                    match tokio::time::timeout(
                        limit,
                        l.runtime.close_session(&l.runtime_session_id),
                    )
                    .await
                    {
                        Ok(res) => res.err(),
                        Err(_) => Some(format!("runtime close timed out after {limit:?}")),
                    }
                } else {
                    l.runtime.close_session(&l.runtime_session_id).await.err()
                };
                l.shutdown_bridges().await;
                err
            }
            None => None,
        };
        let now = epoch_now_ms();
        if !preserve_quota_wakes {
            self.cancel_quota_wakes_async(&sid, "session_closed", false, now)
                .await;
        }
        let closed = self
            .update_session_async(&sid, move |r| {
                r.status = SessionStatus::Closed;
                r.active_turn_id = None;
                r.updated_at_ms = now;
                r.closed_at_ms = Some(now);
            })
            .await?;
        close_err.map_or(Ok(closed), |e| {
            Err(format!("close_session failed for '{sid}': {e}"))
        })
    }

    pub async fn usage_snapshot(&self, session_id: &str) -> Result<RuntimeUsageSnapshot, String> {
        let sid = req_str("session_id", session_id)?;
        let rec = self.require_session_async(&sid).await?;
        let live_rt = lock_or_recover(&self.inner.live)
            .get(&sid)
            .map(|l| (l.runtime.clone(), l.runtime_session_id.clone()));
        if let Some((rt, rsid)) = live_rt {
            let pulled = rt.usage_snapshot(&rsid).await?;
            for mut ev in pulled.events {
                ev.provenance.session_id.get_or_insert_with(|| sid.clone());
                if ev.provenance.agent_id.is_empty() {
                    ev.provenance.agent_id = rec.agent_id.clone();
                }
                self.inner.usage.ingest_event(&rec.origin, ev)?;
            }
            for p in pulled.quota_profiles {
                self.inner.usage.ingest_quota_profile(p)?;
            }
            for s in pulled.quota_snapshots {
                self.inner.usage.ingest_quota_snapshot(s)?;
            }
        }
        Ok(self.inner.usage.session_snapshot(&sid))
    }

    pub async fn revert_session(
        &self,
        session_id: &str,
        checkpoint_id: &str,
    ) -> Result<AgentSessionRecord, String> {
        self.revert_session_detailed(session_id, checkpoint_id)
            .await
            .map(|r| r.session)
            .map_err(|e| e.to_string())
    }

    /// Reverts `session_id` to `checkpoint_id`, validating session ownership, non-superseded
    /// status, workspace path confinement, and blob integrity before rewinding runtime history and
    /// atomically restoring workspace files (removing files added after `checkpoint_id`).
    pub async fn revert_session_detailed(
        &self,
        session_id: &str,
        checkpoint_id: &str,
    ) -> Result<RevertSessionResult, CheckpointError> {
        let sid = req_str("session_id", session_id)
            .map_err(|m| CheckpointError::new(CheckpointErrorCode::NotFound, m))?;
        let cid = req_str("checkpoint_id", checkpoint_id)
            .map_err(|m| CheckpointError::new(CheckpointErrorCode::NotFound, m))?;
        let cur = self
            .require_session_async(&sid)
            .await
            .map_err(|m| CheckpointError::new(CheckpointErrorCode::NotFound, m))?;
        if cur.status == SessionStatus::Closed || cur.status.is_turn_active() {
            return Err(CheckpointError::new(
                CheckpointErrorCode::InvalidSessionState,
                format!("cannot revert '{sid}' in status '{}'", cur.status.as_str()),
            ));
        }

        let in_session_checkpoints = cur.checkpoints.iter().any(|c| c.checkpoint_id == cid);
        let manifest = {
            let m_coord = self.clone();
            let m_sid = sid.clone();
            let m_cid = cid.clone();
            tokio::task::spawn_blocking(move || {
                m_coord.inner.checkpoints.find_for_session_scoped(
                    m_coord.inner.store.as_ref(),
                    &m_sid,
                    &m_cid,
                    !in_session_checkpoints,
                )
            })
            .await
            .map_err(|e| {
                CheckpointError::new(
                    CheckpointErrorCode::IoError,
                    format!("find checkpoint task failed: {e}"),
                )
            })??
        };
        if let Some(ref m) = manifest {
            if let Some(ref by) = m.superseded_by {
                return Err(CheckpointError::new(
                    CheckpointErrorCode::Superseded,
                    format!("checkpoint '{cid}' on '{sid}' was superseded by '{by}'"),
                ));
            }
        }

        let target = match cur.checkpoints.iter().find(|c| c.checkpoint_id == cid) {
            Some(c) => c.clone(),
            None => match &manifest {
                Some(m) => SessionCheckpoint {
                    checkpoint_id: m.checkpoint_id.clone(),
                    session_id: sid.clone(),
                    turn_seq: m.turn_seq,
                    turn_id: m.turn_id.clone(),
                    runtime_ref: m.runtime_ref.clone(),
                    workspace_ref: Some(m.workspace_ref.clone()),
                    tape_seq: 0,
                    created_at_ms: m.created_at_ms,
                    label: m.label.clone(),
                },
                None => {
                    if let Ok(all) = self.store_op(|c| c.list_sessions()).await {
                        if all.iter().any(|other| {
                            other.session_id != sid
                                && other.checkpoints.iter().any(|c| c.checkpoint_id == cid)
                        }) {
                            return Err(CheckpointError::new(
                                CheckpointErrorCode::OwnershipMismatch,
                                format!(
                                    "checkpoint '{cid}' belongs to another session, not '{sid}'"
                                ),
                            ));
                        }
                    }
                    return Err(CheckpointError::new(
                        CheckpointErrorCode::NotFound,
                        format!("unknown checkpoint '{cid}' on '{sid}'"),
                    ));
                }
            },
        };

        let (rt, rsid) = {
            let g = lock_or_recover(&self.inner.live);
            let l = g.get(&sid).ok_or_else(|| {
                CheckpointError::new(
                    CheckpointErrorCode::InvalidSessionState,
                    format!("agent_session '{sid}' is not open"),
                )
            })?;
            require_cap(&l.runtime, "revert", |c| c.revert)
                .map_err(|m| CheckpointError::new(CheckpointErrorCode::CapabilityUnsupported, m))?;
            (l.runtime.clone(), l.runtime_session_id.clone())
        };

        // Preflight path confinement + blob SHA-256 verification before mutating runtime or disk.
        let prepared = match manifest {
            Some(m) => {
                let mgr = self.inner.checkpoints.clone();
                let store = Arc::clone(&self.inner.store);
                let sid_c = sid.clone();
                let cwd = PathBuf::from(&cur.cwd);
                Some(
                    tokio::task::spawn_blocking(move || {
                        mgr.prepare_revert(store.as_ref(), &sid_c, &cwd, m)
                    })
                    .await
                    .map_err(|e| {
                        CheckpointError::new(
                            CheckpointErrorCode::IoError,
                            format!("prepare revert task failed: {e}"),
                        )
                    })??,
                )
            }
            None => None,
        };

        let mut ok = rt
            .revert_session(&rsid, &target)
            .await
            .map_err(|m| CheckpointError::new(CheckpointErrorCode::RuntimeFailed, m))?;
        ok.session_id = sid.clone();
        if ok.workspace_ref.is_none() {
            ok.workspace_ref.clone_from(&target.workspace_ref);
        }

        let file_revert = match prepared {
            Some(p) => {
                let alias_manifest = (ok.checkpoint_id != p.manifest.checkpoint_id).then(|| {
                    let mut copy = p.manifest.clone();
                    copy.checkpoint_id.clone_from(&ok.checkpoint_id);
                    copy.turn_seq = ok.turn_seq;
                    copy.superseded_by = None;
                    copy
                });
                let outcome = tokio::task::spawn_blocking(move || p.apply())
                    .await
                    .map_err(|e| {
                        CheckpointError::new(
                            CheckpointErrorCode::IoError,
                            format!("apply revert task failed: {e}"),
                        )
                    })??;
                {
                    let sup_coord = self.clone();
                    let sup_sid = sid.clone();
                    let sup_seq = ok.turn_seq;
                    let sup_cid = ok.checkpoint_id.clone();
                    let sup_alias = alias_manifest;
                    tokio::task::spawn_blocking(move || {
                        if let Some(ref alias) = sup_alias {
                            let _ = sup_coord.inner.checkpoints.persist_manifest(
                                sup_coord.inner.store.as_ref(),
                                &sup_coord.inner.caller,
                                alias,
                            );
                        }
                        sup_coord.inner.checkpoints.mark_superseded_after(
                            sup_coord.inner.store.as_ref(),
                            &sup_coord.inner.caller,
                            &sup_sid,
                            sup_seq,
                            &sup_cid,
                            &sup_cid,
                        )
                    })
                    .await
                    .map_err(|e| {
                        CheckpointError::new(
                            CheckpointErrorCode::IoError,
                            format!("supersede checkpoint task failed: {e}"),
                        )
                    })??;
                }
                Some(outcome)
            }
            None => None,
        };

        let now = epoch_now_ms();
        self.cancel_quota_wakes_async(&sid, "session_reverted", true, now)
            .await;
        let is_baseline = ok.checkpoint_id == BASELINE_CHECKPOINT_ID && ok.turn_seq == 0;
        let session = {
            let ok_c = ok.clone();
            self.update_session_async(&sid, move |r| {
                r.checkpoints.retain(|c| {
                    c.turn_seq <= ok_c.turn_seq && c.checkpoint_id != ok_c.checkpoint_id
                });
                if !is_baseline {
                    r.checkpoints.push(ok_c.clone());
                }
                r.turn_count = ok_c.turn_seq;
                r.reverted_to_checkpoint = Some(ok_c.checkpoint_id.clone());
                r.status = SessionStatus::Ready;
                r.active_turn_id = None;
                r.last_error = None;
                r.updated_at_ms = now;
            })
            .await
            .map_err(|m| CheckpointError::new(CheckpointErrorCode::IoError, m))?
        };
        Ok(RevertSessionResult {
            session,
            checkpoint: ok,
            file_revert,
        })
    }

    pub fn list_cron_triggers(
        &self,
        tenant_id: Option<&str>,
        status: Option<CronTriggerStatus>,
        session_id: Option<&str>,
    ) -> Result<Vec<CronTriggerRecord>, String> {
        list_cron_triggers(self.inner.store.as_ref(), tenant_id, status, session_id)
    }

    /// Fires a single durable `cron_trigger` node by ID (at `now_ms`), cleanly resuming its closed
    /// or disconnected target `agent_session` via `Resume` before dispatching `start_turn` and
    /// advancing the trigger's durable `fire_count`, `last_fired_at_ms`, `next_fire_at_ms`, and
    /// auto-pause (`max_ticks`) state in Store.
    pub async fn fire_cron_trigger(
        &self,
        trigger_id: &str,
        now_ms: i64,
    ) -> Result<CronWakeOutcome, String> {
        let id = req_str("trigger_id", trigger_id)?;
        let node = {
            let load_id = id.clone();
            self.store_op(move |c| {
                c.inner
                    .store
                    .node_get(&load_id)?
                    .filter(|n| n.tags.iter().any(|t| t == NODE_KIND_CRON_TRIGGER))
                    .ok_or_else(|| format!("unknown cron_trigger '{load_id}'"))
            })
            .await?
        };
        let mut trig = CronTriggerRecord::from_node(&node)?;
        if trig.status != CronTriggerStatus::Active {
            return Err(format!(
                "cron_trigger '{id}' is '{}' (must be active)",
                trig.status.as_str()
            ));
        }
        if let Some(max) = trig.max_ticks {
            if trig.fire_count >= max {
                trig.status = CronTriggerStatus::Paused;
                trig.next_fire_at_ms = None;
                let owner = node.owner.clone();
                let ver = node.version;
                let _ = self
                    .store_op(move |c| {
                        let _ = persist_cron_trigger(
                            c.inner.store.as_ref(),
                            &c.inner.caller,
                            &trig,
                            &owner,
                            ver,
                            false,
                        );
                        Ok(())
                    })
                    .await;
                return Err(format!(
                    "cron_trigger '{id}' already exhausted max_ticks ({max})"
                ));
            }
        }
        let sid = trig
            .target_session_id
            .clone()
            .ok_or_else(|| format!("cron_trigger '{id}' has no target_session_id"))?;
        let quota_wake = is_quota_reset_trigger(&trig);
        let cur = self.require_session_async(&sid).await?;
        if cur.status.is_turn_active() {
            return Err(format!(
                "target agent_session '{sid}' is busy ({}) for cron_trigger '{id}'",
                cur.status.as_str()
            ));
        }
        if quota_wake && cur.status == SessionStatus::Closed && !self.is_standing_guarded(&sid) {
            if cur.standing_deploy.is_some() {
                return Err(format!(
                    "target standing agent_session '{sid}' is closed pending supervisor resume"
                ));
            }
            trig.status = CronTriggerStatus::Paused;
            trig.next_fire_at_ms = None;
            let owner = node.owner.clone();
            let ver = node.version;
            let _ = self
                .store_op(move |c| {
                    let _ = persist_cron_trigger(
                        c.inner.store.as_ref(),
                        &c.inner.caller,
                        &trig,
                        &owner,
                        ver,
                        false,
                    );
                    Ok(())
                })
                .await;
            return Err(format!(
                "target agent_session '{sid}' is closed; quota_reset wake cancelled"
            ));
        }
        let non_retryable = cur.last_error.as_ref().is_some_and(|e| {
            if quota_wake {
                !can_wake_failure_for_quota_reset(e.code)
            } else {
                e.code.never_auto_retry()
            }
        });
        if non_retryable {
            return Err(format!(
                "target agent_session '{sid}' is in non-retryable failure state"
            ));
        }

        // Optimistically claim this tick in Store before waking the session so concurrent tick
        // loops never double-fire the same trigger generation.
        let prev_snapshot = trig.clone();
        let next_count = trig.fire_count.saturating_add(1);
        let reached_cap = trig.max_ticks.is_some_and(|max| next_count >= max);
        trig.fire_count = next_count;
        trig.last_fired_at_ms = Some(now_ms);
        trig.last_wake_error = None;
        if quota_wake {
            advance_quota_reset_claim(&mut trig);
        } else if reached_cap {
            trig.status = CronTriggerStatus::Paused;
            trig.next_fire_at_ms = None;
        } else {
            trig.next_fire_at_ms = compute_next_fire_ms(
                trig.status,
                trig.every_secs,
                trig.cron.as_deref(),
                trig.signal_only,
                now_ms,
            );
        }
        let claimed = {
            let claim_trig = trig.clone();
            let claim_owner = node.owner.clone();
            let claim_ver = node.version;
            let claim_id = id.clone();
            self.store_op(move |c| {
                persist_cron_trigger(
                    c.inner.store.as_ref(),
                    &c.inner.caller,
                    &claim_trig,
                    &claim_owner,
                    claim_ver,
                    false,
                )
                .map_err(|e| format!("claim cron_trigger '{claim_id}': {e}"))
            })
            .await?
        };

        let is_live = lock_or_recover(&self.inner.live).contains_key(&sid);
        let needs_resume = if quota_wake {
            !is_live || matches!(cur.status, SessionStatus::Disconnected | SessionStatus::Closed)
        } else {
            !is_live
                || matches!(
                    cur.status,
                    SessionStatus::Closed | SessionStatus::Disconnected | SessionStatus::Failed
                )
        };
        let resumed = if needs_resume {
            if let Err(err) = self
                .resume_session_inner(ResumeSessionRequest::new(&sid), quota_wake, false)
                .await
            {
                self.record_cron_wake_error(
                    if quota_wake { &claimed } else { &prev_snapshot },
                    &node.owner,
                    claimed.version,
                    &err,
                )
                .await;
                return Err(format!(
                    "cron_trigger '{id}' failed to resume '{sid}': {err}"
                ));
            }
            true
        } else {
            false
        };

        let wake_uid = generate_store_uid()?;
        let turn_id = if quota_wake {
            format!("qresume-{}-{next_count}", &wake_uid[..12])
        } else {
            format!("cron-{}-{next_count}", &wake_uid[..12])
        };
        let prompt = trig
            .prompt
            .clone()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| {
                format!(
                    "[cron_trigger {}:{}] scheduled wake #{next_count}",
                    trig.tenant_id, trig.name
                )
            });
        let input = TurnInput::new(turn_id.clone(), prompt);
        let handle = match self
            .start_turn_inner(&sid, input, quota_wake, TurnContext::default())
            .await
        {
            Ok(h) => h,
            Err(err) => {
                self.record_cron_wake_error(
                    if quota_wake { &claimed } else { &prev_snapshot },
                    &node.owner,
                    claimed.version,
                    &err,
                )
                .await;
                return Err(format!(
                    "cron_trigger '{id}' failed to start turn on '{sid}': {err}"
                ));
            }
        };
        let turn_outcome = handle.wait().await?;
        let fail_msg = turn_outcome
            .error
            .as_ref()
            .map(|fail| redact_secrets(&fail.message));
        let claimed = if quota_wake || fail_msg.is_some() {
            let post_owner = node.owner.clone();
            let post_claimed = claimed.clone();
            self.store_op(move |c| {
                let mut out = post_claimed;
                if quota_wake {
                    if let Ok(Some(fresh_node)) = c.inner.store.node_get(&out.id) {
                        if let Ok(mut fresh) = CronTriggerRecord::from_node(&fresh_node) {
                            if let Some(msg) = fail_msg {
                                fresh.last_wake_error = Some(msg);
                                if let Ok(saved) = persist_cron_trigger(
                                    c.inner.store.as_ref(),
                                    &c.inner.caller,
                                    &fresh,
                                    &fresh_node.owner,
                                    fresh_node.version,
                                    false,
                                ) {
                                    fresh = saved;
                                }
                            }
                            out = fresh;
                        }
                    }
                } else if let Some(msg) = fail_msg {
                    out.last_wake_error = Some(msg);
                    if let Ok(updated) = persist_cron_trigger(
                        c.inner.store.as_ref(),
                        &c.inner.caller,
                        &out,
                        &post_owner,
                        out.version,
                        false,
                    ) {
                        out = updated;
                    }
                }
                Ok(out)
            })
            .await
            .unwrap_or(claimed)
        } else {
            claimed
        };
        Ok(CronWakeOutcome {
            trigger_id: claimed.id,
            session_id: sid,
            resumed,
            turn_id,
            fire_count: claimed.fire_count,
            next_fire_at_ms: claimed.next_fire_at_ms,
            status: claimed.status,
            turn_outcome,
        })
    }

    async fn record_cron_wake_error(
        &self,
        base: &CronTriggerRecord,
        owner: &str,
        claimed_version: u64,
        err: &str,
    ) {
        let mut updated = base.clone();
        if is_quota_reset_trigger(&updated) {
            mark_quota_reset_wake_failed(&mut updated);
        }
        updated.last_wake_error = Some(redact_secrets(err));
        let owner_owned = owner.to_string();
        let _ = self
            .store_op(move |c| {
                let _ = persist_cron_trigger(
                    c.inner.store.as_ref(),
                    &c.inner.caller,
                    &updated,
                    &owner_owned,
                    claimed_version,
                    false,
                );
                Ok(())
            })
            .await;
    }

    /// Evaluates all enabled, due durable `cron_trigger` nodes (`next_fire_at_ms <= now_ms`) that
    /// target an `agent_session` and wakes/resumes each due session.
    pub async fn tick_due_cron_triggers(
        &self,
        now_ms: i64,
    ) -> Result<Vec<Result<CronWakeOutcome, String>>, String> {
        let store = Arc::clone(&self.inner.store);
        let due: Vec<CronTriggerRecord> = tokio::task::spawn_blocking(move || {
            list_cron_triggers(store.as_ref(), None, Some(CronTriggerStatus::Active), None)
        })
        .await
        .map_err(|e| format!("list_cron_triggers task failed: {e}"))??
        .into_iter()
        .filter(|t| {
            !t.signal_only
                && t.target_session_id.is_some()
                && t.next_fire_at_ms.is_some_and(|nf| nf <= now_ms)
        })
        .collect();
        let synced = self.inner.rpc_runtimes_synced.load(Ordering::Acquire);
        let mut out = Vec::with_capacity(due.len());
        for trig in due {
            // Defer quota_reset wakes quietly until the target runtime is registered or the first
            // `sync_rpc_runtimes` pass completes (and while a closed standing session awaits its
            // supervisor), avoiding startup spin or premature attempt burn.
            if is_quota_reset_trigger(&trig) {
                if let Some(ref sid) = trig.target_session_id {
                    let is_live = lock_or_recover(&self.inner.live).contains_key(sid);
                    if !is_live {
                        if let Ok(rec) = self.require_session_async(sid).await {
                            if (!synced && self.inner.registry.runtime(&rec.runtime_id).is_none())
                                || (rec.standing_deploy.is_some()
                                    && rec.status == SessionStatus::Closed
                                    && !self.is_standing_guarded(sid))
                            {
                                continue;
                            }
                        }
                    }
                }
            }
            out.push(self.fire_cron_trigger(&trig.id, now_ms).await);
        }
        Ok(out)
    }

    /// Spawns a cancellable background loop ticking due durable `cron_trigger` nodes every
    /// `poll_interval` (uses a `Weak` reference so dropping [`AgentCoordinator`] stops it cleanly).
    pub fn spawn_cron_wake_loop(&self, poll_interval: Duration) -> CronWakeLoopHandle {
        let cancel = CancellationToken::new();
        let loop_cancel = cancel.clone();
        let weak = Arc::downgrade(&self.inner);
        let period = poll_interval.max(Duration::from_millis(10));
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    _ = loop_cancel.cancelled() => break,
                    _ = ticker.tick() => {
                        let Some(coord) = AgentCoordinator::from_weak(&weak) else {
                            break;
                        };
                        tokio::select! {
                            biased;
                            _ = loop_cancel.cancelled() => break,
                            _ = coord.tick_due_cron_triggers(epoch_now_ms()) => {}
                        }
                    }
                }
            }
        });
        CronWakeLoopHandle {
            cancel,
            task: Some(task),
        }
    }
}
