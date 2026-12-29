//! Store-free durable turn journal runtime ([`DurableTurnSession`], [`LeaseRenewalGuard`],
//! [`DurableTurnSlot`], [`InMemoryTurnJournal`]) over canonical
//! [`impromptu_core::agent::journal`] contracts (`specs/multiplayer-and-durable-turns.md` §3).
//!
//! `packages/turn` remains 100% `impromptu_store`-free: concrete Store-backed
//! persistence (`StoreTurnJournal`) lives in `packages/agents/src/command_loop.rs`
//! and plugs into `Context` via [`DurableTurnSlot`].

pub use impromptu_core::agent::journal::*;

use impromptu_core::RefFut;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Active lease-renewal guard created while executing tools outside the Store transaction (`§3.2`).
pub struct LeaseRenewalGuard {
    lost: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

impl LeaseRenewalGuard {
    pub fn was_lease_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    pub fn stop(mut self) {
        if let Some(h) = self.task.take() {
            h.abort();
        }
    }
}

impl Drop for LeaseRenewalGuard {
    fn drop(&mut self) {
        if let Some(h) = self.task.take() {
            h.abort();
        }
    }
}

/// Host/turn runtime session wiring [`TurnJournal`] into `packages/turn` (`Context::extensions`).
pub struct DurableTurnSession {
    journal: Arc<dyn TurnJournal>,
    turn_id: String,
    lease: AsyncMutex<Option<TurnLeaseHandle>>,
    checkpoint: AsyncMutex<TurnCheckpointState>,
    tool_done_notify: Arc<Notify>,
}

impl DurableTurnSession {
    pub fn from_acquired(
        journal: Arc<dyn TurnJournal>,
        lease: TurnLeaseHandle,
        checkpoint: TurnCheckpointState,
    ) -> Self {
        let turn_id = checkpoint.turn_id.clone();
        Self {
            journal,
            turn_id,
            lease: AsyncMutex::new(Some(lease)),
            checkpoint: AsyncMutex::new(checkpoint),
            tool_done_notify: Arc::new(Notify::new()),
        }
    }

    pub async fn start(journal: Arc<dyn TurnJournal>, turn_id: impl Into<String>) -> Result<Self, TurnLeaseError> {
        let tid = validate_turn_id(&turn_id.into()).map_err(TurnLeaseError::Conflict)?;
        match journal.acquire_or_steal_lease(&tid, None).await? {
            AcquireTurnOutcome::Fresh { lease } => {
                let cp = TurnCheckpointState::started(&tid, lease.fencing_token);
                let committed = journal.commit_phase(&lease, &cp).await?;
                Ok(Self::from_acquired(journal, lease, committed))
            }
            AcquireTurnOutcome::Recovered { lease, checkpoint } => {
                Ok(Self::from_acquired(journal, lease, checkpoint))
            }
            AcquireTurnOutcome::Stalled { .. } => Err(TurnLeaseError::Conflict(format!(
                "turn '{tid}' exceeded crash_restarts limit and is stalled"
            ))),
        }
    }

    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    pub fn journal(&self) -> &Arc<dyn TurnJournal> {
        &self.journal
    }

    pub async fn snapshot_checkpoint(&self) -> TurnCheckpointState {
        self.checkpoint.lock().await.clone()
    }

    pub async fn current_fencing_token(&self) -> u64 {
        self.lease.lock().await.as_ref().map_or(0, |l| l.fencing_token)
    }

    pub async fn ensure_lease(&self) -> Result<TurnLeaseHandle, TurnLeaseError> {
        let mut lg = self.lease.lock().await;
        if let Some(ref handle) = *lg {
            return Ok(handle.clone());
        }
        match self.journal.acquire_or_steal_lease(&self.turn_id, None).await? {
            AcquireTurnOutcome::Fresh { lease } => {
                *lg = Some(lease.clone());
                Ok(lease)
            }
            AcquireTurnOutcome::Recovered { lease, checkpoint } => {
                *lg = Some(lease.clone());
                *self.checkpoint.lock().await = checkpoint;
                Ok(lease)
            }
            AcquireTurnOutcome::Stalled { .. } => Err(TurnLeaseError::Conflict(format!(
                "turn '{}' exceeded crash_restarts limit",
                self.turn_id
            ))),
        }
    }

    pub async fn commit_model_calling(&self, step: u64, request_sha256: Option<String>) -> Result<(), TurnLeaseError> {
        let lease = self.ensure_lease().await?;
        let mut cp = self.checkpoint.lock().await;
        cp.phase = TurnPhase::ModelCalling;
        cp.step = step;
        cp.request_sha256 = request_sha256;
        cp.clean_shutdown = false;
        cp.shutdown_reason = None;
        cp.last_fencing_token = lease.fencing_token;
        cp.updated_at_ms = epoch_now_ms();
        *cp = self.journal.commit_phase(&lease, &cp).await?;
        Ok(())
    }

    pub async fn commit_model_completed(
        &self,
        step: u64,
        pending_calls: Vec<PendingToolIntent>,
    ) -> Result<(), TurnLeaseError> {
        let lease = self.ensure_lease().await?;
        let mut cp = self.checkpoint.lock().await;
        cp.phase = TurnPhase::ModelCompleted;
        cp.step = step;
        cp.pending_calls = pending_calls;
        cp.last_fencing_token = lease.fencing_token;
        cp.updated_at_ms = epoch_now_ms();
        *cp = self.journal.commit_phase(&lease, &cp).await?;
        Ok(())
    }

    /// Commits `tool_intent` BEFORE external tool execution and spawns a background lease-renewal
    /// guard at `ttl_ms / 3` that cancels `exec_stop` if lease renewal fails (`§3.2`).
    pub async fn begin_tool_intents(
        self: &Arc<Self>,
        step: u64,
        mut intents: Vec<ActiveToolIntent>,
        exec_stop: CancellationToken,
    ) -> Result<LeaseRenewalGuard, TurnLeaseError> {
        let lease = self.ensure_lease().await?;
        for intent in &mut intents {
            intent.fencing_token = lease.fencing_token;
        }
        {
            let mut cp = self.checkpoint.lock().await;
            cp.phase = TurnPhase::ToolIntent;
            cp.step = step;
            cp.active_intent = intents.first().cloned();
            cp.active_intents = intents;
            cp.clean_shutdown = false;
            cp.shutdown_reason = None;
            cp.last_fencing_token = lease.fencing_token;
            cp.updated_at_ms = epoch_now_ms();
            *cp = self.journal.commit_phase(&lease, &cp).await?;
        }
        let lost = Arc::new(AtomicBool::new(false));
        let lost_flag = Arc::clone(&lost);
        let session = Arc::clone(self);
        let renew_every = Duration::from_millis((lease.ttl_ms / 3).clamp(500, 100_000) as u64);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = exec_stop.cancelled() => break,
                    () = tokio::time::sleep(renew_every) => {
                        let cur = { session.lease.lock().await.clone() };
                        let Some(cur_lease) = cur else {
                            lost_flag.store(true, Ordering::SeqCst);
                            exec_stop.cancel();
                            break;
                        };
                        match session.journal.renew_lease(&cur_lease).await {
                            Ok(next) => {
                                *session.lease.lock().await = Some(next);
                            }
                            Err(_) => {
                                lost_flag.store(true, Ordering::SeqCst);
                                exec_stop.cancel();
                                break;
                            }
                        }
                    }
                }
            }
        });
        Ok(LeaseRenewalGuard { lost, task: Some(task) })
    }

    pub async fn commit_tool_outcomes(
        &self,
        step: u64,
        outcomes: Vec<ToolOutcomeRecord>,
        tainted: bool,
    ) -> Result<(), TurnLeaseError> {
        let lease = self.ensure_lease().await?;
        let mut cp = self.checkpoint.lock().await;
        cp.step = step;
        for mut out in outcomes {
            out.tainted |= tainted;
            cp.completed_tools.retain(|prev| prev.tool_call_id != out.tool_call_id);
            cp.completed_tools.push(out);
        }
        let remaining = cp.uncompleted_intents();
        if remaining.is_empty() {
            cp.phase = TurnPhase::ToolCompleted;
            cp.active_intent = None;
            cp.active_intents.clear();
        } else {
            cp.active_intent = remaining.first().cloned();
            cp.active_intents = remaining;
        }
        cp.last_fencing_token = lease.fencing_token;
        cp.updated_at_ms = epoch_now_ms();
        *cp = self.journal.commit_phase(&lease, &cp).await?;
        drop(cp);
        self.tool_done_notify.notify_waiters();
        Ok(())
    }

    /// Cooperatively checkpoints and parks an active turn onto `TurnPhase::Parked` with
    /// `park_reason = "self_update_drain"`, `clean_shutdown: true`, and `crash_restarts` unchanged,
    /// releasing `lease:turn:<turn_id>` in place (`specs/self-update-and-hot-reload.md` §6.3).
    ///
    /// Preserves turns that are already terminal or already parked (including non-maintenance parks
    /// awaiting external signals) without stealing their lease or overwriting `wake_on`.
    pub async fn park_for_maintenance_drain(
        &self,
        step: Option<u64>,
        preserve_uncompleted_intents: bool,
    ) -> Result<TurnCheckpointState, TurnLeaseError> {
        {
            let cp = self.checkpoint.lock().await;
            if cp.phase.is_terminal() || cp.phase == TurnPhase::Parked {
                return Ok(cp.clone());
            }
        }
        let lease = self.ensure_lease().await?;
        let mut cp = self.checkpoint.lock().await;
        if cp.phase.is_terminal() || cp.phase == TurnPhase::Parked {
            return Ok(cp.clone());
        }
        let mut next = cp.clone();
        next.phase = TurnPhase::Parked;
        if let Some(s) = step {
            next.step = s;
        }
        if preserve_uncompleted_intents {
            let uncompleted = next.uncompleted_intents();
            next.active_intent = uncompleted.first().cloned();
            next.active_intents = uncompleted;
        } else {
            next.active_intent = None;
            next.active_intents.clear();
        }
        next.park_reason = Some(PARK_REASON_SELF_UPDATE_DRAIN.to_string());
        next.wake_on = Vec::new();
        next.wake_after_ms = None;
        next.clean_shutdown = true;
        next.shutdown_reason = Some(ShutdownReason::SelfUpdateDrain.as_str().to_string());
        next.last_fencing_token = lease.fencing_token;
        next.updated_at_ms = epoch_now_ms();

        let _outcome = self.journal.release_park(&lease, &next, &[]).await?;
        *cp = next.clone();
        *self.lease.lock().await = None;
        drop(cp);
        self.tool_done_notify.notify_waiters();
        Ok(next)
    }

    /// Executes the `system:maintenance` cooperative drain protocol (`§6.3`):
    /// - Preserves turns that are already terminal or already `TurnPhase::Parked` (including
    ///   non-maintenance parks waiting on external signals).
    /// - If any active `OneWay` or `Unsafe` tool intent is in flight, waits up to
    ///   `unsafe_tool_grace` for external completion + `commit_tool_outcomes`.
    /// - If completed within grace, parks cleanly while retaining any still-uncompleted `Safe`
    ///   intents from a mixed batch so they replay on rehydration.
    /// - If still running at deadline (or if only `Safe` tools / no tools are active),
    ///   cancels `tool_cancel` and leaves any uncompleted `tool_intent` open on the
    ///   parked checkpoint so recovery probes `op_dedupe` / emits `E_EXECUTION_UNKNOWN`.
    pub async fn drain_for_maintenance(
        &self,
        step: Option<u64>,
        tool_cancel: &CancellationToken,
        unsafe_tool_grace: Duration,
    ) -> Result<MaintenanceDrainOutcome, TurnLeaseError> {
        let initial = self.checkpoint.lock().await.clone();
        if initial.phase.is_terminal() {
            return Ok(MaintenanceDrainOutcome::AlreadyTerminal { checkpoint: initial });
        }
        if initial.phase == TurnPhase::Parked {
            return Ok(MaintenanceDrainOutcome::AlreadyParked { checkpoint: initial });
        }

        if initial.has_unsafe_or_one_way_intent() {
            let deadline = tokio::time::Instant::now() + unsafe_tool_grace;
            loop {
                let notified = self.tool_done_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let snap = self.checkpoint.lock().await.clone();
                if snap.phase.is_terminal() {
                    return Ok(MaintenanceDrainOutcome::AlreadyTerminal { checkpoint: snap });
                }
                if snap.phase == TurnPhase::Parked {
                    return Ok(MaintenanceDrainOutcome::AlreadyParked { checkpoint: snap });
                }
                let still_unsafe = snap.has_unsafe_or_one_way_intent();
                if !still_unsafe {
                    tool_cancel.cancel();
                    let preserve_uncompleted = !snap.uncompleted_intents().is_empty();
                    let parked = self
                        .park_for_maintenance_drain(step, preserve_uncompleted)
                        .await?;
                    return Ok(MaintenanceDrainOutcome::Parked {
                        checkpoint: parked,
                        unsafe_tool_completed: true,
                        unsafe_tool_timed_out: false,
                    });
                }
                if tokio::time::Instant::now() >= deadline {
                    break;
                }
                if tokio::time::timeout_at(deadline, notified).await.is_err() {
                    break;
                }
            }
            tool_cancel.cancel();
            tokio::task::yield_now().await;
            let snap = self.checkpoint.lock().await.clone();
            if snap.phase.is_terminal() {
                return Ok(MaintenanceDrainOutcome::AlreadyTerminal { checkpoint: snap });
            }
            if snap.phase == TurnPhase::Parked {
                return Ok(MaintenanceDrainOutcome::AlreadyParked { checkpoint: snap });
            }
            let still_unsafe = snap.has_unsafe_or_one_way_intent();
            let preserve_uncompleted = !snap.uncompleted_intents().is_empty();
            let parked = self
                .park_for_maintenance_drain(step, preserve_uncompleted)
                .await?;
            return Ok(MaintenanceDrainOutcome::Parked {
                checkpoint: parked,
                unsafe_tool_completed: !still_unsafe,
                unsafe_tool_timed_out: still_unsafe,
            });
        }

        tool_cancel.cancel();
        let preserve_uncompleted = !self.checkpoint.lock().await.uncompleted_intents().is_empty();
        let parked = self
            .park_for_maintenance_drain(step, preserve_uncompleted)
            .await?;
        Ok(MaintenanceDrainOutcome::Parked {
            checkpoint: parked,
            unsafe_tool_completed: false,
            unsafe_tool_timed_out: false,
        })
    }

    pub async fn park_turn(
        &self,
        step: u64,
        reason: &str,
        wake_on: &[String],
        wake_after_ms: Option<u64>,
    ) -> Result<ParkReleaseOutcome, TurnLeaseError> {
        let lease = self.ensure_lease().await?;
        let mut cp = self.checkpoint.lock().await;
        let mut next = cp.clone();
        next.phase = TurnPhase::Parked;
        next.step = step;
        next.park_reason = Some(reason.to_string());
        next.wake_on = wake_on.to_vec();
        next.wake_after_ms = wake_after_ms;
        next.clean_shutdown = true;
        next.shutdown_reason = Some(ShutdownReason::CleanPark.as_str().to_string());
        next.last_fencing_token = lease.fencing_token;
        next.updated_at_ms = epoch_now_ms();
        let outcome = self.journal.release_park(&lease, &next, wake_on).await?;
        match outcome {
            ParkReleaseOutcome::ParkedReleased => {
                *cp = next;
                *self.lease.lock().await = None;
                drop(cp);
                self.tool_done_notify.notify_waiters();
                Ok(ParkReleaseOutcome::ParkedReleased)
            }
            ParkReleaseOutcome::SignalArrived(signals) => {
                if let Some(first) = signals.first() {
                    let consumed = self.journal.consume_signal(&lease, &first.id).await?;
                    next.phase = TurnPhase::Resuming;
                    next.clean_shutdown = false;
                    next.shutdown_reason = None;
                    next.wake_signal_id = Some(consumed.id.clone());
                    next.resumed_at_ms = Some(epoch_now_ms());
                    next.updated_at_ms = epoch_now_ms();
                    *cp = self.journal.commit_phase(&lease, &next).await?;
                    return Ok(ParkReleaseOutcome::SignalArrived(vec![consumed]));
                }
                *cp = next;
                Ok(ParkReleaseOutcome::SignalArrived(signals))
            }
        }
    }

    pub async fn resume_from_park(&self, step: u64, wake_event: Option<&str>) -> Result<(), TurnLeaseError> {
        let lease = self.ensure_lease().await?;
        let mut cp = self.checkpoint.lock().await;
        if cp.phase == TurnPhase::Parked {
            let mut signal_id = None;
            if let Some(ev) = wake_event {
                let sigs = self.journal.check_signal(&self.turn_id, &[ev.to_string()]).await?;
                if let Some(first) = sigs.first() {
                    let consumed = self.journal.consume_signal(&lease, &first.id).await?;
                    signal_id = Some(consumed.id);
                }
            }
            cp.phase = TurnPhase::Resuming;
            cp.step = step;
            cp.clean_shutdown = false;
            cp.shutdown_reason = None;
            cp.wake_signal_id = signal_id;
            cp.resumed_at_ms = Some(epoch_now_ms());
            cp.last_fencing_token = lease.fencing_token;
            cp.updated_at_ms = epoch_now_ms();
            *cp = self.journal.commit_phase(&lease, &cp).await?;
        }
        Ok(())
    }

    pub async fn finish_terminal(
        &self,
        step: u64,
        phase: TurnPhase,
        error: Option<String>,
    ) -> Result<(), TurnLeaseError> {
        let lease = self.ensure_lease().await?;
        let mut cp = self.checkpoint.lock().await;
        cp.phase = if phase.is_terminal() { phase } else { TurnPhase::Done };
        cp.step = step;
        cp.active_intent = None;
        cp.active_intents.clear();
        cp.error = error;
        cp.clean_shutdown = true;
        cp.last_fencing_token = lease.fencing_token;
        cp.updated_at_ms = epoch_now_ms();
        self.journal.release_terminal(&lease, &cp).await?;
        *self.lease.lock().await = None;
        drop(cp);
        self.tool_done_notify.notify_waiters();
        Ok(())
    }
}

/// [`impromptu_core::Context`] extension slot attaching an active [`DurableTurnSession`].
#[derive(Clone)]
pub struct DurableTurnSlot(pub Arc<DurableTurnSession>);

impl MaintenanceDrainTurn for DurableTurnSession {
    fn turn_id(&self) -> &str {
        DurableTurnSession::turn_id(self)
    }

    fn drain_for_maintenance<'a>(
        &'a self,
        step: Option<u64>,
        tool_cancel: &'a CancellationToken,
        unsafe_tool_grace: Duration,
    ) -> RefFut<'a, Result<MaintenanceDrainOutcome, TurnLeaseError>> {
        Box::pin(DurableTurnSession::drain_for_maintenance(
            self,
            step,
            tool_cancel,
            unsafe_tool_grace,
        ))
    }
}

#[derive(Debug, Clone)]
struct MemLeaseRecord {
    holder_boot_id: String,
    fencing_token: u64,
    expires_at_ms: i64,
    ttl_ms: i64,
    completed: bool,
}

#[derive(Default)]
struct InMemoryJournalState {
    clock_ms: i64,
    leases: BTreeMap<String, MemLeaseRecord>,
    checkpoints: BTreeMap<String, TurnCheckpointState>,
    signals: BTreeMap<String, TurnSignalRecord>,
    ops: BTreeMap<String, OpDedupeProbe>,
    stalled_inboxes: Vec<Value>,
}

/// Pure Store-free in-memory [`TurnJournal`] for embedded tests and unit verification inside `packages/turn`.
#[derive(Clone)]
pub struct InMemoryTurnJournal {
    boot_id: String,
    state: Arc<Mutex<InMemoryJournalState>>,
}

impl InMemoryTurnJournal {
    pub fn new(boot_id: impl Into<String>) -> Self {
        Self {
            boot_id: boot_id.into(),
            state: Arc::new(Mutex::new(InMemoryJournalState {
                clock_ms: 1_000_000,
                ..Default::default()
            })),
        }
    }

    pub fn with_boot_id(&self, boot_id: impl Into<String>) -> Self {
        Self { boot_id: boot_id.into(), state: Arc::clone(&self.state) }
    }

    pub fn advance_clock_ms(&self, delta_ms: i64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.clock_ms = st.clock_ms.saturating_add(delta_ms);
    }

    pub fn set_op_probe(&self, client_op_id: impl Into<String>, probe: OpDedupeProbe) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ops.insert(client_op_id.into(), probe);
    }

    pub fn stalled_inboxes(&self) -> Vec<Value> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stalled_inboxes.clone()
    }

    pub fn lease_fencing_token(&self, turn_id: &str) -> Option<u64> {
        let lid = turn_lease_node_id(turn_id).ok()?;
        self.state.lock().unwrap_or_else(|e| e.into_inner()).leases.get(&lid).map(|l| l.fencing_token)
    }

    pub fn list_maintenance_parked_turn_ids(&self) -> Vec<String> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.checkpoints
            .values()
            .filter(|cp| cp.is_maintenance_parked())
            .map(|cp| cp.turn_id.clone())
            .collect()
    }
}


impl TurnJournal for InMemoryTurnJournal {
    fn acquire_or_steal_lease<'a>(
        &'a self,
        turn_id: &'a str,
        ttl_ms: Option<i64>,
    ) -> RefFut<'a, Result<AcquireTurnOutcome, TurnLeaseError>> {
        Box::pin(async move {
            let tid = validate_turn_id(turn_id).map_err(TurnLeaseError::Conflict)?;
            let lid = turn_lease_node_id(&tid).map_err(TurnLeaseError::Conflict)?;
            let ttl = ttl_ms
                .unwrap_or(DEFAULT_TURN_LEASE_TTL_MS)
                .clamp(MIN_TURN_LEASE_TTL_MS, MAX_TURN_LEASE_TTL_MS);
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = st.clock_ms;

            let fence = match st.leases.get(&lid) {
                None => 1,
                Some(prev) => {
                    if prev.completed {
                        return Err(TurnLeaseError::Contended("lease already completed".into()));
                    }
                    let same_holder =
                        !prev.holder_boot_id.is_empty() && prev.holder_boot_id == self.boot_id;
                    if !same_holder && now < prev.expires_at_ms {
                        return Err(TurnLeaseError::Contended("lease currently held".into()));
                    }
                    prev.fencing_token.saturating_add(1)
                }
            };
            let lease_rec = MemLeaseRecord {
                holder_boot_id: self.boot_id.clone(),
                fencing_token: fence,
                expires_at_ms: now.saturating_add(ttl),
                ttl_ms: ttl,
                completed: false,
            };
            st.leases.insert(lid.clone(), lease_rec.clone());
            let handle = TurnLeaseHandle {
                turn_id: tid.clone(),
                lease_id: lid.clone(),
                fencing_token: fence,
                ttl_ms: ttl,
                expires_at_ms: lease_rec.expires_at_ms,
            };

            let Some(mut cp) = st.checkpoints.get(&tid).cloned() else {
                return Ok(AcquireTurnOutcome::Fresh { lease: handle });
            };

            if !cp.clean_shutdown && !cp.phase.is_terminal() {
                cp.crash_restarts = cp.crash_restarts.saturating_add(1);
                let max = clamp_max_crash_restarts(cp.max_crash_restarts);
                if cp.crash_restarts > max {
                    cp.phase = TurnPhase::Failed;
                    cp.error = Some(format!(
                        "turn '{tid}' exceeded max_crash_restarts ({max}) with {} crashes",
                        cp.crash_restarts
                    ));
                    cp.last_fencing_token = fence;
                    cp.updated_at_ms = now;
                    st.checkpoints.insert(tid.clone(), cp.clone());
                    if let Some(l) = st.leases.get_mut(&lid) {
                        l.holder_boot_id.clear();
                        l.expires_at_ms = 0;
                        l.completed = true;
                    }
                    let inbox_id = format!("inbox:turn_stalled:{tid}");
                    st.stalled_inboxes.push(json!({
                        "id": inbox_id,
                        "turn_id": tid,
                        "tags": ["inbox", "status:pending", "attention:stalled"],
                        "crash_restarts": cp.crash_restarts,
                    }));
                    return Ok(AcquireTurnOutcome::Stalled {
                        checkpoint: cp,
                        inbox_node_id: Some(inbox_id),
                    });
                }
            }
            cp.last_fencing_token = fence;
            cp.updated_at_ms = now;
            st.checkpoints.insert(tid, cp.clone());
            Ok(AcquireTurnOutcome::Recovered { lease: handle, checkpoint: cp })
        })
    }

    fn renew_lease<'a>(
        &'a self,
        lease: &'a TurnLeaseHandle,
    ) -> RefFut<'a, Result<TurnLeaseHandle, TurnLeaseError>> {
        Box::pin(async move {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = st.clock_ms;
            let rec = st
                .leases
                .get_mut(&lease.lease_id)
                .ok_or_else(|| TurnLeaseError::LeaseLost("lease missing".into()))?;
            if rec.completed
                || rec.holder_boot_id != self.boot_id
                || rec.fencing_token != lease.fencing_token
                || now >= rec.expires_at_ms
            {
                return Err(TurnLeaseError::LeaseLost("lease fenced or expired".into()));
            }
            rec.expires_at_ms = now.saturating_add(rec.ttl_ms);
            Ok(TurnLeaseHandle { expires_at_ms: rec.expires_at_ms, ..lease.clone() })
        })
    }

    fn commit_phase<'a>(
        &'a self,
        lease: &'a TurnLeaseHandle,
        next: &'a TurnCheckpointState,
    ) -> RefFut<'a, Result<TurnCheckpointState, TurnLeaseError>> {
        Box::pin(async move {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = st.clock_ms;
            let rec = st
                .leases
                .get(&lease.lease_id)
                .ok_or_else(|| TurnLeaseError::LeaseLost("lease missing".into()))?;
            if rec.completed
                || rec.holder_boot_id != self.boot_id
                || rec.fencing_token != lease.fencing_token
                || now >= rec.expires_at_ms
            {
                return Err(TurnLeaseError::LeaseLost("lease fenced or expired".into()));
            }
            if let Some(prev) = st.checkpoints.get(&next.turn_id) {
                if next.last_fencing_token < prev.last_fencing_token {
                    return Err(TurnLeaseError::Conflict("fencing token regression".into()));
                }
            }
            let mut stored = next.clone();
            stored.last_fencing_token = stored.last_fencing_token.max(lease.fencing_token);
            stored.updated_at_ms = now;
            st.checkpoints.insert(next.turn_id.clone(), stored.clone());
            Ok(stored)
        })
    }

    fn emit_signal<'a>(
        &'a self,
        turn_id: &'a str,
        signal_key: &'a str,
        kind: TurnSignalKind,
        payload: Value,
        source_event_seq: Option<u64>,
        expires_at_ms: Option<i64>,
    ) -> RefFut<'a, Result<TurnSignalRecord, TurnLeaseError>> {
        Box::pin(async move {
            let id = turn_signal_node_id(turn_id, signal_key).map_err(TurnLeaseError::Conflict)?;
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = st.signals.get(&id) {
                return Ok(existing.clone());
            }
            let rec = TurnSignalRecord {
                id: id.clone(),
                turn_id: turn_id.to_string(),
                signal_key: signal_key.to_string(),
                signal_kind: kind,
                payload,
                source_event_seq,
                created_at_ms: st.clock_ms,
                expires_at_ms,
                status: TurnSignalStatus::Pending,
            };
            st.signals.insert(id, rec.clone());
            Ok(rec)
        })
    }

    fn check_signal<'a>(
        &'a self,
        turn_id: &'a str,
        wake_on: &'a [String],
    ) -> RefFut<'a, Result<Vec<TurnSignalRecord>, TurnLeaseError>> {
        Box::pin(async move {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = st.clock_ms;
            let matches: Vec<TurnSignalRecord> = st
                .signals
                .values()
                .filter(|s| {
                    s.turn_id == turn_id
                        && s.status == TurnSignalStatus::Pending
                        && s.expires_at_ms.is_none_or(|exp| now < exp)
                        && (wake_on.is_empty()
                            || wake_on
                                .iter()
                                .any(|w| *w == s.signal_key || w == s.signal_kind.as_str()))
                })
                .cloned()
                .collect();
            Ok(matches)
        })
    }

    fn consume_signal<'a>(
        &'a self,
        lease: &'a TurnLeaseHandle,
        signal_id: &'a str,
    ) -> RefFut<'a, Result<TurnSignalRecord, TurnLeaseError>> {
        Box::pin(async move {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = st.clock_ms;
            let lrec = st
                .leases
                .get(&lease.lease_id)
                .ok_or_else(|| TurnLeaseError::LeaseLost("lease missing".into()))?;
            if lrec.completed
                || lrec.holder_boot_id != self.boot_id
                || lrec.fencing_token != lease.fencing_token
                || now >= lrec.expires_at_ms
            {
                return Err(TurnLeaseError::LeaseLost("lease fenced or expired".into()));
            }
            let srec = st
                .signals
                .get_mut(signal_id)
                .ok_or_else(|| TurnLeaseError::Conflict("signal not found".into()))?;
            if srec.status != TurnSignalStatus::Pending {
                return Err(TurnLeaseError::Conflict("signal already consumed".into()));
            }
            srec.status = TurnSignalStatus::Consumed;
            Ok(srec.clone())
        })
    }

    fn release_park<'a>(
        &'a self,
        lease: &'a TurnLeaseHandle,
        checkpoint: &'a TurnCheckpointState,
        awaited_signal_keys: &'a [String],
    ) -> RefFut<'a, Result<ParkReleaseOutcome, TurnLeaseError>> {
        Box::pin(async move {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = st.clock_ms;
            let lrec = st
                .leases
                .get(&lease.lease_id)
                .ok_or_else(|| TurnLeaseError::LeaseLost("lease missing".into()))?;
            if lrec.completed
                || lrec.holder_boot_id != self.boot_id
                || lrec.fencing_token != lease.fencing_token
                || now >= lrec.expires_at_ms
            {
                return Err(TurnLeaseError::LeaseLost("lease fenced or expired".into()));
            }
            let mut cp = checkpoint.clone();
            cp.phase = TurnPhase::Parked;
            cp.clean_shutdown = true;
            cp.last_fencing_token = cp.last_fencing_token.max(lease.fencing_token);
            cp.updated_at_ms = now;
            st.checkpoints.insert(cp.turn_id.clone(), cp);

            let is_maintenance_drain =
                checkpoint.park_reason.as_deref() == Some(PARK_REASON_SELF_UPDATE_DRAIN);
            if !is_maintenance_drain {
                let arrived: Vec<TurnSignalRecord> = st
                    .signals
                    .values()
                    .filter(|s| {
                        s.turn_id == lease.turn_id
                            && s.status == TurnSignalStatus::Pending
                            && s.expires_at_ms.is_none_or(|exp| now < exp)
                            && (awaited_signal_keys.is_empty()
                                || awaited_signal_keys
                                    .iter()
                                    .any(|w| w == &s.signal_key || w == s.signal_kind.as_str()))
                    })
                    .cloned()
                    .collect();
                if !arrived.is_empty() {
                    return Ok(ParkReleaseOutcome::SignalArrived(arrived));
                }
            }

            if let Some(l) = st.leases.get_mut(&lease.lease_id) {
                l.holder_boot_id.clear();
                l.expires_at_ms = 0;
            }
            Ok(ParkReleaseOutcome::ParkedReleased)
        })
    }

    fn release_terminal<'a>(
        &'a self,
        lease: &'a TurnLeaseHandle,
        checkpoint: &'a TurnCheckpointState,
    ) -> RefFut<'a, Result<(), TurnLeaseError>> {
        Box::pin(async move {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = st.clock_ms;
            let lrec = st
                .leases
                .get_mut(&lease.lease_id)
                .ok_or_else(|| TurnLeaseError::LeaseLost("lease missing".into()))?;
            if lrec.holder_boot_id != self.boot_id || lrec.fencing_token != lease.fencing_token {
                return Err(TurnLeaseError::LeaseLost("lease fenced on terminal release".into()));
            }
            let mut cp = checkpoint.clone();
            cp.clean_shutdown = true;
            cp.last_fencing_token = cp.last_fencing_token.max(lease.fencing_token);
            cp.updated_at_ms = now;
            lrec.holder_boot_id.clear();
            lrec.expires_at_ms = 0;
            lrec.completed = true;
            st.checkpoints.insert(cp.turn_id.clone(), cp);
            Ok(())
        })
    }

    fn probe_op<'a>(
        &'a self,
        client_op_id: &'a str,
    ) -> RefFut<'a, Result<OpDedupeProbe, TurnLeaseError>> {
        Box::pin(async move {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            Ok(st.ops.get(client_op_id).cloned().unwrap_or(OpDedupeProbe::Absent))
        })
    }

    fn load_checkpoint<'a>(
        &'a self,
        turn_id: &'a str,
    ) -> RefFut<'a, Result<Option<TurnCheckpointState>, TurnLeaseError>> {
        Box::pin(async move {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            Ok(st.checkpoints.get(turn_id).cloned())
        })
    }
}
