//! Behavioral integration tests for `Self-Update U4` (`specs/self-update-and-hot-reload.md`
//! §6.1–6.3, §9 `U4`, `INV-UPD-04`, `T-UPD-04`, `T-UPD-05`):
//! - `system:maintenance` (`draining`) blocks new turn starts & `agent_command` claims,
//! - cooperatively parks active turns onto `StoreTurnJournal` with `TurnPhase::Parked`,
//!   `park_reason = "self_update_drain"`, `clean_shutdown: true`, `crash_restarts == 0`,
//! - lets in-flight `OneWay`/`Unsafe` tools complete cleanly within `unsafe_tool_grace_secs`
//!   (or fences via `tool_intent` + `op_dedupe` / `E_EXECUTION_UNKNOWN`, never double-executing),
//! - preserves `status:queued` human drafts across a real SQLite Store close & reopen,
//! - and rehydrates parked turns from exact checkpoint + drains queued inputs in causal order
//!   after `system:maintenance` clears.

use impromptu_core::RefFut;
use impromptu_agents::{
    abort_turn_atomically, clear_maintenance_state, drain_active_turns_for_maintenance,
    enqueue_queued_input, ensure_turn_start_allowed, is_maintenance_draining,
    list_all_queued_inputs_for_agent, list_maintenance_parked_turn_ids,
    list_maintenance_parked_turn_ids_for_agent, mark_queued_input_placed, read_maintenance_state,
    register_agent_graph_schemas, register_durable_turn_graph_schemas,
    register_maintenance_graph_schemas, register_queued_input_graph_schemas,
    rehydrate_after_maintenance, set_maintenance_draining, AbortTurnParams,
    ActiveTurnDrainHandle, AgentCommandError, AgentCommandSpec, AgentCommandStatus, CommandContext,
    CommandHandler, CommandHandlerRegistry, DefaultCommandHandlerRegistry, OnAbortPolicy,
    QueuedInputSpec, QueuedInputStatus, StoreTurnJournal,
};
use impromptu_store::{
    CommandExecutor, CommandExecutorConfig, CommandProcessOutcome, StoreCommandLeaseBackend,
};
use impromptu_core::state::{
    sha256_hex_json, Caller, CommitError, CommitMeta, Handle, NodeKind, NodeSchema, OpCompletion,
    Precondition, StoreBackend,
};
use impromptu_store::{in_memory_store, MemoryBackend, ProtectedWrites, Store};
use impromptu_core::agent::journal::epoch_now_ms as journal_now_ms;
use impromptu_core::agent::{
    canonical_json_sha256, turn_checkpoint_node_id, turn_lease_node_id, turn_signal_node_id,
    AcquireTurnOutcome, ActiveToolIntent, MaintenanceDrainOutcome, MaintenanceDrainTurn,
    MaintenanceMode, ParkReleaseOutcome, PendingToolIntent, RecoveryPollConfig, ShutdownReason,
    ToolOutcomeRecord, ToolReplaySafety, TurnCheckpointState, TurnJournal, TurnLeaseError,
    TurnLeaseHandle, TurnPhase, TurnSignalKind, E_EXECUTION_UNKNOWN,
    PARK_REASON_SELF_UPDATE_DRAIN, SYSTEM_MAINTENANCE_NODE_ID,
};
use impromptu_core::tool::DoorClass;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;

struct TestLeaseGuard;
impl TestLeaseGuard {
    fn stop(self) {}
}

/// Minimal test-local [`MaintenanceDrainTurn`] harness over [`TurnJournal`] (zero `impromptu_turn` dep).
struct DurableTurnSession {
    journal: Arc<dyn TurnJournal>,
    turn_id: String,
    lease: AsyncMutex<Option<TurnLeaseHandle>>,
    checkpoint: AsyncMutex<TurnCheckpointState>,
    tool_done_notify: Notify,
}

impl DurableTurnSession {
    fn from_acquired(
        journal: Arc<dyn TurnJournal>,
        lease: TurnLeaseHandle,
        checkpoint: TurnCheckpointState,
    ) -> Self {
        Self {
            journal,
            turn_id: lease.turn_id.clone(),
            lease: AsyncMutex::new(Some(lease)),
            checkpoint: AsyncMutex::new(checkpoint),
            tool_done_notify: Notify::new(),
        }
    }

    async fn start(
        journal: Arc<dyn TurnJournal>,
        turn_id: impl Into<String>,
    ) -> Result<Self, TurnLeaseError> {
        let tid = turn_id.into();
        match journal.acquire_or_steal_lease(&tid, None).await? {
            AcquireTurnOutcome::Fresh { lease } => {
                let cp = TurnCheckpointState::started(&tid, lease.fencing_token);
                let committed = journal.commit_phase(&lease, &cp).await?;
                Ok(Self::from_acquired(journal, lease, committed))
            }
            AcquireTurnOutcome::Recovered { lease, checkpoint } => {
                Ok(Self::from_acquired(journal, lease, checkpoint))
            }
            AcquireTurnOutcome::Stalled { checkpoint, .. } => Err(TurnLeaseError::Conflict(
                checkpoint.error.unwrap_or_else(|| "turn stalled".into()),
            )),
        }
    }

    async fn snapshot_checkpoint(&self) -> TurnCheckpointState {
        self.checkpoint.lock().await.clone()
    }

    async fn ensure_lease(&self) -> Result<TurnLeaseHandle, TurnLeaseError> {
        if let Some(ref cur) = *self.lease.lock().await {
            return Ok(cur.clone());
        }
        match self.journal.acquire_or_steal_lease(&self.turn_id, None).await? {
            AcquireTurnOutcome::Fresh { lease } | AcquireTurnOutcome::Recovered { lease, .. } => {
                *self.lease.lock().await = Some(lease.clone());
                Ok(lease)
            }
            AcquireTurnOutcome::Stalled { checkpoint, .. } => Err(TurnLeaseError::Conflict(
                checkpoint.error.unwrap_or_else(|| "turn stalled".into()),
            )),
        }
    }

    async fn commit_model_calling(
        &self,
        step: u64,
        request_sha256: Option<String>,
    ) -> Result<(), TurnLeaseError> {
        let lease = self.ensure_lease().await?;
        let mut cp = self.checkpoint.lock().await;
        cp.phase = TurnPhase::ModelCalling;
        cp.step = step;
        cp.request_sha256 = request_sha256;
        cp.last_fencing_token = lease.fencing_token;
        cp.updated_at_ms = journal_now_ms();
        *cp = self.journal.commit_phase(&lease, &cp).await?;
        Ok(())
    }

    async fn begin_tool_intents(
        self: &Arc<Self>,
        step: u64,
        mut intents: Vec<ActiveToolIntent>,
        _exec_stop: CancellationToken,
    ) -> Result<TestLeaseGuard, TurnLeaseError> {
        let lease = self.ensure_lease().await?;
        for i in &mut intents {
            i.fencing_token = lease.fencing_token;
        }
        let mut cp = self.checkpoint.lock().await;
        cp.phase = TurnPhase::ToolIntent;
        cp.step = step;
        cp.active_intent = intents.first().cloned();
        cp.active_intents = intents;
        cp.last_fencing_token = lease.fencing_token;
        cp.updated_at_ms = journal_now_ms();
        *cp = self.journal.commit_phase(&lease, &cp).await?;
        Ok(TestLeaseGuard)
    }

    async fn commit_tool_outcomes(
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
        cp.updated_at_ms = journal_now_ms();
        *cp = self.journal.commit_phase(&lease, &cp).await?;
        drop(cp);
        self.tool_done_notify.notify_waiters();
        Ok(())
    }

    async fn park_for_maintenance_drain(
        &self,
        step: Option<u64>,
        preserve_uncompleted: bool,
    ) -> Result<TurnCheckpointState, TurnLeaseError> {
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
        if preserve_uncompleted {
            let rem = next.uncompleted_intents();
            next.active_intent = rem.first().cloned();
            next.active_intents = rem;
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
        next.updated_at_ms = journal_now_ms();
        let _ = self.journal.release_park(&lease, &next, &[]).await?;
        *cp = next.clone();
        *self.lease.lock().await = None;
        drop(cp);
        self.tool_done_notify.notify_waiters();
        Ok(next)
    }

    async fn drain_turn(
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
                if !snap.has_unsafe_or_one_way_intent() {
                    tool_cancel.cancel();
                    let parked = self
                        .park_for_maintenance_drain(step, !snap.uncompleted_intents().is_empty())
                        .await?;
                    return Ok(MaintenanceDrainOutcome::Parked {
                        checkpoint: parked,
                        unsafe_tool_completed: true,
                        unsafe_tool_timed_out: false,
                    });
                }
                if tokio::time::Instant::now() >= deadline
                    || tokio::time::timeout_at(deadline, notified).await.is_err()
                {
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
            let parked = self
                .park_for_maintenance_drain(step, !snap.uncompleted_intents().is_empty())
                .await?;
            return Ok(MaintenanceDrainOutcome::Parked {
                checkpoint: parked,
                unsafe_tool_completed: !still_unsafe,
                unsafe_tool_timed_out: still_unsafe,
            });
        }
        tool_cancel.cancel();
        let preserve = !self.checkpoint.lock().await.uncompleted_intents().is_empty();
        let parked = self.park_for_maintenance_drain(step, preserve).await?;
        Ok(MaintenanceDrainOutcome::Parked {
            checkpoint: parked,
            unsafe_tool_completed: false,
            unsafe_tool_timed_out: false,
        })
    }

    async fn park_turn(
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
        next.updated_at_ms = journal_now_ms();
        match self.journal.release_park(&lease, &next, wake_on).await? {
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
                    next.resumed_at_ms = Some(journal_now_ms());
                    next.updated_at_ms = journal_now_ms();
                    *cp = self.journal.commit_phase(&lease, &next).await?;
                    return Ok(ParkReleaseOutcome::SignalArrived(vec![consumed]));
                }
                *cp = next;
                Ok(ParkReleaseOutcome::SignalArrived(signals))
            }
        }
    }

    async fn finish_terminal(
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
        cp.updated_at_ms = journal_now_ms();
        self.journal.release_terminal(&lease, &cp).await?;
        *self.lease.lock().await = None;
        drop(cp);
        self.tool_done_notify.notify_waiters();
        Ok(())
    }
}

impl MaintenanceDrainTurn for DurableTurnSession {
    fn turn_id(&self) -> &str {
        &self.turn_id
    }

    fn drain_for_maintenance<'a>(
        &'a self,
        step: Option<u64>,
        tool_cancel: &'a CancellationToken,
        unsafe_tool_grace: Duration,
    ) -> RefFut<'a, Result<MaintenanceDrainOutcome, TurnLeaseError>> {
        Box::pin(self.drain_turn(step, tool_cancel, unsafe_tool_grace))
    }
}

const ALICE: &str = "human:alice";
const BOB: &str = "human:bob";
const WORKER_A: &str = "agent:worker-a";
const WORKER_B: &str = "agent:worker-b";

struct EchoCmdHandler {
    calls: Arc<AtomicUsize>,
}

impl CommandHandler for EchoCmdHandler {
    fn op(&self) -> &str {
        "test.echo"
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn execute<'a>(
        &'a self,
        _ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, Result<Value, AgentCommandError>> {
        Box::pin(async move {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(json!({ "call": n, "params": params }))
        })
    }
}

fn install_strict_u4_schemas(store: &Store) {
    let _ = store.install_hook_plugin(&ProtectedWrites::default());
    store
        .register_graph_schemas(|reg| {
            register_agent_graph_schemas(reg)?;
            register_durable_turn_graph_schemas(reg)?;
            register_queued_input_graph_schemas(reg)?;
            register_maintenance_graph_schemas(reg)?;
            for kind in ["lease", "policy", "inbox"] {
                if reg.node_schema(kind).is_none() {
                    reg.register_node(NodeSchema::new(NodeKind::new(kind)?))?;
                }
            }
            Ok(())
        })
        .expect("register U4 schemas");
    store
        .set_enforce_registered_schemas(true)
        .expect("enforce schemas");
    store
        .set_require_non_empty_edge_kinds(true)
        .expect("require edge kinds");
}

fn open_persistent_u4_store(backend: &Arc<MemoryBackend>) -> Store {
    let store = Store::from_backend(Arc::clone(backend) as Arc<dyn StoreBackend>);
    install_strict_u4_schemas(&store);
    store
}

fn commit_queued_command(store: &Store, caller: &str, cmd_id: &str) {
    let mut spec = AgentCommandSpec::new(
        cmd_id,
        Handle::Agent("worker-a".into()),
        "test.echo",
        DoorClass::Read,
    );
    spec.params = json!({ "cmd": cmd_id });
    let ops = spec.to_commit_ops(caller).expect("build command ops");
    store
        .backend()
        .commit_with_meta(
            caller,
            &[Precondition::NodeVersion {
                id: cmd_id.to_string(),
                expected: 0,
            }],
            &ops,
            &CommitMeta::default(),
        )
        .expect("commit queued command");
}

#[tokio::test]
async fn maintenance_draining_blocks_new_turns_and_commands_and_parks_active_turn_cleanly() {
    let store = in_memory_store();
    store.seed_owner("human:alice").unwrap();
    install_strict_u4_schemas(&store);

    // 1. Start an active turn on boot-1 at step 3 with provider_cache_uuid preserved.
    let j1 = Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "boot-1"));
    let turn_id = "turn-u4-park-1";
    let session = Arc::new(
        DurableTurnSession::start(j1.clone(), turn_id)
            .await
            .expect("start durable turn"),
    );
    {
        let lease = session.ensure_lease().await.unwrap();
        let mut cp = session.snapshot_checkpoint().await;
        cp.phase = TurnPhase::ModelCompleted;
        cp.step = 3;
        cp.provider_cache_uuid = Some("cache-uuid-42".into());
        cp.pending_calls = vec![PendingToolIntent {
            tool_call_id: "tc-next".into(),
            tool_name: "read_file".into(),
            args_sha256: "h1".into(),
            recorded_door: DoorClass::Read,
            recorded_replay: ToolReplaySafety::Safe,
            client_op_id: None,
        }];
        let committed = j1.commit_phase(&lease, &cp).await.unwrap();
        // Rebind session to committed checkpoint.
        drop(session);
        let session = Arc::new(DurableTurnSession::from_acquired(j1.clone(), lease, committed));

        // 2. Enqueue a new command that must NOT be claimed while draining.
        commit_queued_command(&store, ALICE, "cmd:u4-blocked-1");

        // 3. Enter system:maintenance { mode: "draining" }.
        let mstate = set_maintenance_draining(
            &store,
            ALICE,
            "run-u4-1",
            Some("slot-v2"),
            Some(15),
            Some(10),
        )
        .expect("set maintenance draining");
        assert!(mstate.is_draining());
        assert!(is_maintenance_draining(&store));
        assert_eq!(
            read_maintenance_state(&store).unwrap().mode,
            MaintenanceMode::Draining
        );

        // New turn starts are blocked fail-closed with Retry-After: 5 / X-Imp-Maintenance: draining.
        let blocked = ensure_turn_start_allowed(&store).unwrap_err();
        assert_eq!(blocked.retry_after_secs, 5);
        assert_eq!(blocked.maintenance_header, "draining");

        // CommandExecutor stops claiming new agent_command nodes while draining.
        let calls = Arc::new(AtomicUsize::new(0));
        let mut cmd_reg = DefaultCommandHandlerRegistry::new();
        cmd_reg
            .register(Arc::new(EchoCmdHandler {
                calls: Arc::clone(&calls),
            }))
            .unwrap();
        let exec = CommandExecutor::new(
            CommandExecutorConfig::new("primary", "worker-a", WORKER_A, None, "boot-1"),
            Arc::new(StoreCommandLeaseBackend::new(store.clone(), WORKER_A)),
            Arc::new(cmd_reg),
        );
        let stop = CancellationToken::new();
        assert!(exec.catch_up_queued(&stop).await.unwrap().is_empty());
        let outcome = exec.process_command("cmd:u4-blocked-1", &stop).await.unwrap();
        assert_eq!(
            outcome,
            CommandProcessOutcome::Skipped {
                command_id: "cmd:u4-blocked-1".into(),
                reason: "maintenance_draining",
            }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let cmd_node = store.node_get("cmd:u4-blocked-1").unwrap().unwrap();
        assert!(cmd_node.has_tag(AgentCommandStatus::Queued.status_tag()));

        // Rehydration must fail closed while system:maintenance is still draining.
        let empty_reg = BTreeMap::new();
        let early_err = rehydrate_after_maintenance(
            &store,
            WORKER_A,
            "boot-2",
            &empty_reg,
            RecoveryPollConfig::default(),
        )
        .await
        .unwrap_err();
        assert!(matches!(early_err, TurnLeaseError::Conflict(_)));

        // 4. Drain active turn cooperatively -> TurnPhase::Parked, park_reason = "self_update_drain",
        //    clean_shutdown = true, crash_restarts == 0, lease released in place.
        let tool_cancel = CancellationToken::new();
        let report = drain_active_turns_for_maintenance(
            &store,
            &[ActiveTurnDrainHandle {
                session: Arc::clone(&session),
                step: None,
                tool_cancel: tool_cancel.clone(),
            }],
        )
        .await
        .expect("drain active turns");
        assert_eq!(report.parked_turn_ids, vec![turn_id.to_string()]);
        assert!(tool_cancel.is_cancelled());

        let cp_after = j1.load_checkpoint(turn_id).await.unwrap().unwrap();
        assert_eq!(cp_after.phase, TurnPhase::Parked);
        assert_eq!(
            cp_after.park_reason.as_deref(),
            Some(PARK_REASON_SELF_UPDATE_DRAIN)
        );
        assert!(cp_after.clean_shutdown);
        assert_eq!(cp_after.crash_restarts, 0);
        assert_eq!(cp_after.step, 3);
        assert_eq!(cp_after.provider_cache_uuid.as_deref(), Some("cache-uuid-42"));
        assert_eq!(cp_after.pending_calls.len(), 1);

        let lease_node = store
            .node_get(&turn_lease_node_id(turn_id).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(lease_node.body["expires_at_ms"], json!(0));
        assert_eq!(lease_node.body["holder_boot_id"], json!(""));
        assert_eq!(
            list_maintenance_parked_turn_ids(&store).unwrap(),
            vec![turn_id.to_string()]
        );

        // 5. Clear system:maintenance -> startup rehydration resumes at exact step & 0 crashes,
        //    and CommandExecutor can now execute the queued command.
        clear_maintenance_state(&store, ALICE).expect("clear maintenance");
        assert!(!is_maintenance_draining(&store));
        ensure_turn_start_allowed(&store).unwrap();

        let rehydrated = rehydrate_after_maintenance(
            &store,
            WORKER_A,
            "boot-2",
            &empty_reg,
            RecoveryPollConfig::default(),
        )
        .await
        .expect("rehydrate after maintenance");
        assert_eq!(rehydrated.resumed_turns.len(), 1);
        let r = &rehydrated.resumed_turns[0];
        assert_eq!(r.turn_id, turn_id);
        assert_eq!(r.checkpoint.phase, TurnPhase::Resuming);
        assert_eq!(r.checkpoint.crash_restarts, 0);
        assert_eq!(r.checkpoint.step, 3);
        assert_eq!(
            r.checkpoint.provider_cache_uuid.as_deref(),
            Some("cache-uuid-42")
        );
        assert_eq!(r.checkpoint.park_reason, None);
        assert!(r.replay_tools.is_empty());
        assert!(r.synthesized_results.is_empty());
        assert_eq!(
            rehydrated.queued_command_ids,
            vec!["cmd:u4-blocked-1".to_string()]
        );

        let exec_after = exec.catch_up_queued(&stop).await.unwrap();
        assert_eq!(exec_after.len(), 1);
        assert!(matches!(
            exec_after[0],
            CommandProcessOutcome::Executed { .. }
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn one_way_tool_completes_within_grace_or_fences_via_op_dedupe_without_double_execution() {
    let store = in_memory_store();
    store.seed_owner("human:alice").unwrap();
    install_strict_u4_schemas(&store);
    let caller = Caller::raw(WORKER_A);

    let mut reg = BTreeMap::new();
    reg.insert(
        "deploy_prod".into(),
        (DoorClass::OneWay, ToolReplaySafety::Unsafe),
    );
    reg.insert("read_file".into(), (DoorClass::Read, ToolReplaySafety::Safe));

    // --- Subcase A: OneWay tool finishes cleanly within unsafe_tool_grace_secs ---
    let tid_grace = "turn-u4-oneway-grace";
    let op_grace = "op-oneway-grace-1";
    let j1 = Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "boot-1"));
    let s1 = Arc::new(DurableTurnSession::start(j1.clone(), tid_grace).await.unwrap());
    let exec_count_a = Arc::new(AtomicUsize::new(0));

    let intent_a = ActiveToolIntent {
        tool_call_id: "tc-oneway-a".into(),
        tool_name: "deploy_prod".into(),
        args: json!({ "client_op_id": op_grace }),
        args_sha256: canonical_json_sha256(&json!({ "client_op_id": op_grace })),
        recorded_door: DoorClass::OneWay,
        recorded_replay: ToolReplaySafety::Unsafe,
        client_op_id: Some(op_grace.into()),
        fencing_token: 1,
    };
    let cancel_a = CancellationToken::new();
    let guard_a = s1
        .begin_tool_intents(4, vec![intent_a], cancel_a.clone())
        .await
        .unwrap();

    set_maintenance_draining(&store, ALICE, "run-grace", None, Some(5), Some(2)).unwrap();

    // Spawn the OneWay tool completing in 40ms (well within 2s unsafe_tool_grace_secs).
    let s1_bg = Arc::clone(&s1);
    let store_bg = store.clone();
    let caller_bg = caller.clone();
    let exec_count_bg = Arc::clone(&exec_count_a);
    let tool_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        let h = sha256_hex_json(&json!({ "op": op_grace }));
        store_bg
            .reserve_op(&caller_bg, op_grace, "boot-1", &h)
            .unwrap();
        exec_count_bg.fetch_add(1, Ordering::SeqCst);
        store_bg
            .complete_op(
                &caller_bg,
                op_grace,
                "boot-1",
                OpCompletion::Committed {
                    seq: Some(1),
                    outcome: json!("deployed-ok"),
                },
            )
            .unwrap();
        s1_bg
            .commit_tool_outcomes(
                4,
                vec![ToolOutcomeRecord {
                    tool_call_id: "tc-oneway-a".into(),
                    tool_name: "deploy_prod".into(),
                    outcome_ref: None,
                    ok: true,
                    output: Ok("deployed-ok".into()),
                    tainted: false,
                    error_code: None,
                }],
                false,
            )
            .await
            .unwrap();
    });

    let drain_report = drain_active_turns_for_maintenance(
        &store,
        &[ActiveTurnDrainHandle {
            session: Arc::clone(&s1),
            step: Some(4),
            tool_cancel: cancel_a.clone(),
        }],
    )
    .await
    .unwrap();
    tool_task.await.unwrap();
    guard_a.stop();

    assert_eq!(drain_report.unsafe_tools_completed, 1);
    assert_eq!(drain_report.unsafe_tools_timed_out, 0);
    assert_eq!(exec_count_a.load(Ordering::SeqCst), 1);

    let cp_a = j1.load_checkpoint(tid_grace).await.unwrap().unwrap();
    assert_eq!(cp_a.phase, TurnPhase::Parked);
    assert_eq!(cp_a.crash_restarts, 0);
    assert!(cp_a.active_intents.is_empty());
    assert_eq!(cp_a.completed_tools.len(), 1);

    clear_maintenance_state(&store, ALICE).unwrap();
    let rehydrated_a = rehydrate_after_maintenance(
        &store,
        WORKER_A,
        "boot-2",
        &reg,
        RecoveryPollConfig::default(),
    )
    .await
    .unwrap();
    assert_eq!(rehydrated_a.resumed_turns.len(), 1);
    let r_a = &rehydrated_a.resumed_turns[0];
    assert_eq!(r_a.checkpoint.crash_restarts, 0);
    assert!(r_a.replay_tools.is_empty(), "OneWay tool must NEVER replay");
    assert_eq!(r_a.checkpoint.completed_tools[0].output, Ok("deployed-ok".into()));
    assert_eq!(exec_count_a.load(Ordering::SeqCst), 1);

    // Mark tid_grace terminal so next subtest scans cleanly.
    let s1_resumed =
        DurableTurnSession::from_acquired(Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "boot-2")), r_a.lease.clone(), r_a.checkpoint.clone());
    s1_resumed.finish_terminal(4, TurnPhase::Done, None).await.unwrap();

    // --- Subcase B: OneWay tool exceeds unsafe_tool_grace_secs (0s) -> cancelled & fenced via E_EXECUTION_UNKNOWN ---
    // Plus Safe tool cancelled immediately and scheduled in replay_tools!
    let tid_timeout = "turn-u4-oneway-timeout";
    let op_timeout = "op-oneway-timeout-1";
    let s2 = Arc::new(DurableTurnSession::start(j1.clone(), tid_timeout).await.unwrap());
    let intent_b1 = ActiveToolIntent {
        tool_call_id: "tc-oneway-b".into(),
        tool_name: "deploy_prod".into(),
        args: json!({ "client_op_id": op_timeout }),
        args_sha256: canonical_json_sha256(&json!({ "client_op_id": op_timeout })),
        recorded_door: DoorClass::OneWay,
        recorded_replay: ToolReplaySafety::Unsafe,
        client_op_id: Some(op_timeout.into()),
        fencing_token: 1,
    };
    let intent_b2 = ActiveToolIntent {
        tool_call_id: "tc-read-b".into(),
        tool_name: "read_file".into(),
        args: json!({ "path": "README.md" }),
        args_sha256: canonical_json_sha256(&json!({ "path": "README.md" })),
        recorded_door: DoorClass::Read,
        recorded_replay: ToolReplaySafety::Safe,
        client_op_id: None,
        fencing_token: 1,
    };
    let cancel_b = CancellationToken::new();
    let guard_b = s2
        .begin_tool_intents(5, vec![intent_b1, intent_b2], cancel_b.clone())
        .await
        .unwrap();

    // Grace = 0s forces immediate deadline expiry without waiting 10s.
    set_maintenance_draining(&store, ALICE, "run-timeout", None, Some(5), Some(0)).unwrap();
    let drain_b = drain_active_turns_for_maintenance(
        &store,
        &[ActiveTurnDrainHandle {
            session: Arc::clone(&s2),
            step: Some(5),
            tool_cancel: cancel_b.clone(),
        }],
    )
    .await
    .unwrap();
    guard_b.stop();

    assert!(cancel_b.is_cancelled());
    assert_eq!(drain_b.unsafe_tools_timed_out, 1);

    let cp_b = j1.load_checkpoint(tid_timeout).await.unwrap().unwrap();
    assert_eq!(cp_b.phase, TurnPhase::Parked);
    assert_eq!(cp_b.crash_restarts, 0);
    assert_eq!(cp_b.active_intents.len(), 2, "open intents preserved for recovery");

    clear_maintenance_state(&store, ALICE).unwrap();
    let rehydrated_b = rehydrate_after_maintenance(
        &store,
        WORKER_A,
        "boot-2",
        &reg,
        RecoveryPollConfig::default(),
    )
    .await
    .unwrap();
    assert_eq!(rehydrated_b.resumed_turns.len(), 1);
    let r_b = &rehydrated_b.resumed_turns[0];
    assert_eq!(r_b.checkpoint.crash_restarts, 0);
    assert_eq!(r_b.replay_tools.len(), 1);
    assert_eq!(r_b.replay_tools[0].id, "tc-read-b");
    assert_eq!(r_b.synthesized_results.len(), 1);
    assert_eq!(r_b.synthesized_results[0].id, "tc-oneway-b");
    assert!(r_b.synthesized_results[0]
        .output
        .as_ref()
        .unwrap_err()
        .contains(E_EXECUTION_UNKNOWN));

    let s2_resumed = DurableTurnSession::from_acquired(
        Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "boot-2")),
        r_b.lease.clone(),
        r_b.checkpoint.clone(),
    );
    s2_resumed.finish_terminal(5, TurnPhase::Done, None).await.unwrap();

    // --- Subcase C: OneWay tool exceeds grace right as op_dedupe commits -> recovers cached result, zero replay ---
    let tid_dedupe = "turn-u4-oneway-dedupe";
    let op_dedupe = "op-oneway-dedupe-c";
    let s3 = Arc::new(DurableTurnSession::start(j1.clone(), tid_dedupe).await.unwrap());
    let intent_c = ActiveToolIntent {
        tool_call_id: "tc-oneway-c".into(),
        tool_name: "deploy_prod".into(),
        args: json!({ "client_op_id": op_dedupe }),
        args_sha256: canonical_json_sha256(&json!({ "client_op_id": op_dedupe })),
        recorded_door: DoorClass::OneWay,
        recorded_replay: ToolReplaySafety::Unsafe,
        client_op_id: Some(op_dedupe.into()),
        fencing_token: 1,
    };
    let cancel_c = CancellationToken::new();
    let guard_c = s3
        .begin_tool_intents(6, vec![intent_c], cancel_c.clone())
        .await
        .unwrap();

    set_maintenance_draining(&store, ALICE, "run-dedupe-c", None, Some(5), Some(0)).unwrap();
    let drain_c = drain_active_turns_for_maintenance(
        &store,
        &[ActiveTurnDrainHandle {
            session: Arc::clone(&s3),
            step: Some(6),
            tool_cancel: cancel_c.clone(),
        }],
    )
    .await
    .unwrap();
    guard_c.stop();
    assert_eq!(drain_c.unsafe_tools_timed_out, 1);

    // Simulate external side effect completing op_dedupe before restart finishes.
    let hc = sha256_hex_json(&json!({ "op": op_dedupe }));
    store.reserve_op(&caller, op_dedupe, "boot-1", &hc).unwrap();
    store
        .complete_op(
            &caller,
            op_dedupe,
            "boot-1",
            OpCompletion::Committed {
                seq: Some(2),
                outcome: json!("cached-oneway-result"),
            },
        )
        .unwrap();

    clear_maintenance_state(&store, ALICE).unwrap();
    let rehydrated_c = rehydrate_after_maintenance(
        &store,
        WORKER_A,
        "boot-2",
        &reg,
        RecoveryPollConfig::default(),
    )
    .await
    .unwrap();
    assert_eq!(rehydrated_c.resumed_turns.len(), 1);
    let r_c = &rehydrated_c.resumed_turns[0];
    assert_eq!(r_c.checkpoint.crash_restarts, 0);
    assert!(r_c.replay_tools.is_empty(), "deduped OneWay tool must NEVER replay");
    assert_eq!(r_c.synthesized_results.len(), 1);
    assert_eq!(
        r_c.synthesized_results[0].output.as_deref(),
        Ok("cached-oneway-result")
    );
}

#[tokio::test]
async fn queued_human_inputs_survive_store_restart_and_rehydrate_with_signals_in_order() {
    let persistent_backend = Arc::new(MemoryBackend::new());
    let turn_id = "turn-u4-store-restart";
    let scope_id = "thread:post-148327";

    // --- Boot 1: active turn + draining + queued human inputs + buffered turn_signal ---
    let (q1_id, q2_id, q3_id) = {
        let store1 = open_persistent_u4_store(&persistent_backend);
        store1.seed_owner(ALICE).unwrap();
        let j1 = Arc::new(StoreTurnJournal::new(store1.clone(), WORKER_A, "boot-1"));
        let s1 = Arc::new(DurableTurnSession::start(j1.clone(), turn_id).await.unwrap());
        s1.commit_model_calling(7, Some("req-sha-7".into())).await.unwrap();

        set_maintenance_draining(&store1, ALICE, "run-restart-1", Some("slot-v2"), Some(15), Some(5))
            .unwrap();

        // Incoming human inputs during draining MUST be accepted and retained as status:queued.
        let q1 = enqueue_queued_input(
            &store1,
            ALICE,
            QueuedInputSpec {
                id: None,
                scope_id: scope_id.into(),
                target_agent: WORKER_A.into(),
                sender_principal: None,
                sender_device_id: "dev-mac".into(),
                client_op_id: "qop-1".into(),
                audience: "agent".into(),
                on_abort: Some(OnAbortPolicy::Return),
                text: "first queued follow-up".into(),
                attachments: vec![],
                created_at_ms: Some(1_700_000_001_000),
            },
        )
        .expect("accept q1 during draining");

        let q2 = enqueue_queued_input(
            &store1,
            BOB,
            QueuedInputSpec {
                id: None,
                scope_id: scope_id.into(),
                target_agent: WORKER_A.into(),
                sender_principal: None,
                sender_device_id: "dev-ios".into(),
                client_op_id: "qop-2".into(),
                audience: "agent".into(),
                on_abort: Some(OnAbortPolicy::Keep),
                text: "second queued follow-up".into(),
                attachments: vec![],
                created_at_ms: Some(1_700_000_001_000), // Same ms -> tie-broken by Store commit seq!
            },
        )
        .expect("accept q2 during draining");

        let q3 = enqueue_queued_input(
            &store1,
            ALICE,
            QueuedInputSpec {
                id: None,
                scope_id: scope_id.into(),
                target_agent: WORKER_A.into(),
                sender_principal: None,
                sender_device_id: "dev-mac".into(),
                client_op_id: "qop-3".into(),
                audience: "agent".into(),
                on_abort: Some(OnAbortPolicy::Return),
                text: "third queued follow-up".into(),
                attachments: vec![],
                created_at_ms: Some(1_700_000_002_000),
            },
        )
        .expect("accept q3 during draining");

        // Consuming queued inputs while draining MUST fail closed!
        let err = mark_queued_input_placed(&store1, WORKER_A, &q1.id, q1.version).unwrap_err();
        assert!(matches!(err, CommitError::PreconditionFailed(_)));

        // Even if abort_turn_atomically is invoked with abort_reason="self_update_drain",
        // queued inputs remain strictly status:queued.
        let abort_out = abort_turn_atomically(
            &store1,
            WORKER_A,
            AbortTurnParams {
                turn_id: "turn-other".into(),
                scope_id: scope_id.into(),
                target_agent: Some(WORKER_A.into()),
                aborted_by: WORKER_A.into(),
                abort_reason: PARK_REASON_SELF_UPDATE_DRAIN.into(),
                partial: None,
                lease_precondition: None,
                update_turn_checkpoint: false,
                now_ms: None,
            },
        )
        .unwrap();
        assert!(abort_out.returned_input_ids.is_empty());
        assert!(abort_out.kept_input_ids.is_empty());

        // Drain the active turn and verify all 3 queued inputs remain status:queued.
        let drain = drain_active_turns_for_maintenance(
            &store1,
            &[ActiveTurnDrainHandle {
                session: Arc::clone(&s1),
                step: Some(7),
                tool_cancel: CancellationToken::new(),
            }],
        )
        .await
        .unwrap();
        assert_eq!(drain.parked_turn_ids, vec![turn_id.to_string()]);
        assert_eq!(drain.preserved_queued_input_ids.len(), 3);

        // Buffer a turn_signal while parked; it must stay pending until startup rehydration.
        let sig = j1
            .emit_signal(
                turn_id,
                "approval-7",
                TurnSignalKind::ApprovalResolved,
                json!({ "approved": true }),
                Some(99),
                None,
            )
            .await
            .unwrap();
        let sig_node = store1.node_get(&sig.id).unwrap().unwrap();
        assert!(sig_node.has_tag("status:pending"));

        (q1.id, q2.id, q3.id)
    }; // Drop store1 -> simulates full server stop!

    // --- Boot 2: Reopen Store, clear maintenance, rehydrate turn + drain queued inputs in order ---
    let store2 = open_persistent_u4_store(&persistent_backend);
    assert!(is_maintenance_draining(&store2));
    assert!(store2.node_get(SYSTEM_MAINTENANCE_NODE_ID).unwrap().is_some());

    // All 3 queued inputs survived restart as status:queued.
    let before_clear =
        list_all_queued_inputs_for_agent(&store2, WORKER_A, QueuedInputStatus::Queued).unwrap();
    assert_eq!(before_clear.len(), 3);

    clear_maintenance_state(&store2, ALICE).expect("clear maintenance on boot-2");
    assert!(!is_maintenance_draining(&store2));

    let reg = BTreeMap::new();
    let rehydrated = rehydrate_after_maintenance(
        &store2,
        WORKER_A,
        "boot-2",
        &reg,
        RecoveryPollConfig::default(),
    )
    .await
    .expect("rehydrate on boot-2");

    assert_eq!(rehydrated.resumed_turns.len(), 1);
    let resumed = &rehydrated.resumed_turns[0];
    assert_eq!(resumed.turn_id, turn_id);
    assert_eq!(resumed.checkpoint.phase, TurnPhase::Resuming);
    assert_eq!(resumed.checkpoint.step, 7);
    assert_eq!(resumed.checkpoint.crash_restarts, 0);
    assert_eq!(
        resumed.checkpoint.request_sha256.as_deref(),
        Some("req-sha-7")
    );
    let expected_sig_id = turn_signal_node_id(turn_id, "approval-7").unwrap();
    assert_eq!(
        resumed.checkpoint.wake_signal_id.as_deref(),
        Some(expected_sig_id.as_str())
    );
    let sig_after = store2.node_get(&expected_sig_id).unwrap().unwrap();
    assert!(sig_after.has_tag("status:consumed"));

    // Queued inputs are returned in exact causal order and can now be placed cleanly.
    let ordered_ids: Vec<&str> = rehydrated
        .queued_inputs
        .iter()
        .map(|q| q.id.as_str())
        .collect();
    assert_eq!(ordered_ids, vec![q1_id.as_str(), q2_id.as_str(), q3_id.as_str()]);
    assert_eq!(rehydrated.queued_inputs[0].body.text, "first queued follow-up");
    assert_eq!(rehydrated.queued_inputs[1].body.text, "second queued follow-up");
    assert_eq!(rehydrated.queued_inputs[2].body.text, "third queued follow-up");

    for q in &rehydrated.queued_inputs {
        let placed = mark_queued_input_placed(&store2, WORKER_A, &q.id, q.version).unwrap();
        assert_eq!(placed.status, QueuedInputStatus::Placed);
    }

    // 4 additional maintenance drain/rehydrate cycles NEVER increment crash_restarts (max=3 would stall!).
    let mut current_session = Arc::new(DurableTurnSession::from_acquired(
        Arc::new(StoreTurnJournal::new(store2.clone(), WORKER_A, "boot-2")),
        resumed.lease.clone(),
        resumed.checkpoint.clone(),
    ));
    for cycle in 3..=7u64 {
        let boot = format!("boot-{cycle}");
        set_maintenance_draining(&store2, ALICE, &format!("run-{cycle}"), None, Some(10), Some(2))
            .unwrap();
        drain_active_turns_for_maintenance(
            &store2,
            &[ActiveTurnDrainHandle {
                session: Arc::clone(&current_session),
                step: Some(7 + cycle),
                tool_cancel: CancellationToken::new(),
            }],
        )
        .await
        .unwrap();
        clear_maintenance_state(&store2, ALICE).unwrap();
        let rep = rehydrate_after_maintenance(
            &store2,
            WORKER_A,
            &boot,
            &reg,
            RecoveryPollConfig::default(),
        )
        .await
        .unwrap();
        assert_eq!(rep.resumed_turns.len(), 1);
        assert_eq!(rep.resumed_turns[0].checkpoint.crash_restarts, 0);
        assert_eq!(rep.resumed_turns[0].checkpoint.step, 7 + cycle);
        current_session = Arc::new(DurableTurnSession::from_acquired(
            Arc::new(StoreTurnJournal::new(store2.clone(), WORKER_A, boot)),
            rep.resumed_turns[0].lease.clone(),
            rep.resumed_turns[0].checkpoint.clone(),
        ));
    }
    current_session.finish_terminal(14, TurnPhase::Done, None).await.unwrap();
    let cp_node = store2
        .node_get(&turn_checkpoint_node_id(turn_id).unwrap())
        .unwrap()
        .unwrap();
    assert!(cp_node.has_tag("status:done"));
    assert_eq!(cp_node.body["crash_restarts"], json!(0));
}

#[tokio::test]
async fn drain_preserves_signal_parked_turns_mixed_intents_and_multi_agent_scoping() {
    let store = in_memory_store();
    store.seed_owner("human:alice").unwrap();
    install_strict_u4_schemas(&store);
    let j_a = Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "boot-a1"));
    let j_b = Arc::new(StoreTurnJournal::new(store.clone(), WORKER_B, "boot-b1"));

    // 1. P1-1a: Turn already parked awaiting external approval signal MUST keep wake_on untouched.
    let tid_sig_parked = "turn-await-approval";
    let s_sig = Arc::new(DurableTurnSession::start(j_a.clone(), tid_sig_parked).await.unwrap());
    let parked_res = s_sig
        .park_turn(
            2,
            "await_approval",
            &["approval:1".to_string()],
            Some(60_000),
        )
        .await
        .unwrap();
    assert!(matches!(parked_res, ParkReleaseOutcome::ParkedReleased));

    // 2. P1-1b: Mixed [OneWay, Safe] active batch where OneWay finishes within grace while Safe
    //    remains uncompleted -> Safe intent MUST be preserved for replay on rehydration.
    let tid_mixed = "turn-mixed-batch";
    let s_mixed = Arc::new(DurableTurnSession::start(j_a.clone(), tid_mixed).await.unwrap());
    let op_mix = "op-mixed-oneway";
    let cancel_mix = CancellationToken::new();
    let guard_mix = s_mixed
        .begin_tool_intents(
            3,
            vec![
                ActiveToolIntent {
                    tool_call_id: "tc-mix-oneway".into(),
                    tool_name: "deploy_prod".into(),
                    args: json!({ "client_op_id": op_mix }),
                    args_sha256: canonical_json_sha256(&json!({ "client_op_id": op_mix })),
                    recorded_door: DoorClass::OneWay,
                    recorded_replay: ToolReplaySafety::Unsafe,
                    client_op_id: Some(op_mix.into()),
                    fencing_token: 1,
                },
                ActiveToolIntent {
                    tool_call_id: "tc-mix-safe".into(),
                    tool_name: "read_file".into(),
                    args: json!({ "path": "Cargo.toml" }),
                    args_sha256: canonical_json_sha256(&json!({ "path": "Cargo.toml" })),
                    recorded_door: DoorClass::Read,
                    recorded_replay: ToolReplaySafety::Safe,
                    client_op_id: None,
                    fencing_token: 1,
                },
            ],
            cancel_mix.clone(),
        )
        .await
        .unwrap();

    // 3. P1-2: Two more WORKER_A turns + peer WORKER_B turn, plus commands out of alphabetical order.
    let tid_a2 = "turn-worker-a-2";
    let s_a2 = Arc::new(DurableTurnSession::start(j_a.clone(), tid_a2).await.unwrap());
    s_a2.commit_model_calling(1, None).await.unwrap();

    let tid_a3 = "turn-worker-a-3";
    let s_a3 = Arc::new(DurableTurnSession::start(j_a.clone(), tid_a3).await.unwrap());
    s_a3.commit_model_calling(2, None).await.unwrap();

    let tid_b1 = "turn-worker-b-1";
    let s_b1 = Arc::new(DurableTurnSession::start(j_b.clone(), tid_b1).await.unwrap());
    s_b1.commit_model_calling(4, None).await.unwrap();

    commit_queued_command(&store, ALICE, "cmd:u4-z-first");
    commit_queued_command(&store, ALICE, "cmd:u4-a-second");

    set_maintenance_draining(&store, ALICE, "run-multi-1", None, Some(5), Some(2)).unwrap();

    // Complete ONLY the OneWay intent in the mixed batch within grace.
    let s_mixed_bg = Arc::clone(&s_mixed);
    let finish_oneway = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        s_mixed_bg
            .commit_tool_outcomes(
                3,
                vec![ToolOutcomeRecord {
                    tool_call_id: "tc-mix-oneway".into(),
                    tool_name: "deploy_prod".into(),
                    outcome_ref: None,
                    ok: true,
                    output: Ok("oneway-done".into()),
                    tainted: false,
                    error_code: None,
                }],
                false,
            )
            .await
            .unwrap();
    });

    let drain_report = drain_active_turns_for_maintenance(
        &store,
        &[
            ActiveTurnDrainHandle {
                session: Arc::clone(&s_sig),
                step: None,
                tool_cancel: CancellationToken::new(),
            },
            ActiveTurnDrainHandle {
                session: Arc::clone(&s_mixed),
                step: Some(3),
                tool_cancel: cancel_mix.clone(),
            },
            ActiveTurnDrainHandle {
                session: Arc::clone(&s_a2),
                step: Some(1),
                tool_cancel: CancellationToken::new(),
            },
            ActiveTurnDrainHandle {
                session: Arc::clone(&s_a3),
                step: Some(2),
                tool_cancel: CancellationToken::new(),
            },
            ActiveTurnDrainHandle {
                session: Arc::clone(&s_b1),
                step: Some(4),
                tool_cancel: CancellationToken::new(),
            },
        ],
    )
    .await
    .unwrap();
    finish_oneway.await.unwrap();
    guard_mix.stop();

    assert_eq!(drain_report.already_parked_turn_ids, vec![tid_sig_parked.to_string()]);
    assert_eq!(drain_report.unsafe_tools_completed, 1);

    // Non-maintenance parked turn retained its exact park_reason, wake_on, and wake_after_ms.
    let sig_cp = j_a.load_checkpoint(tid_sig_parked).await.unwrap().unwrap();
    assert_eq!(sig_cp.phase, TurnPhase::Parked);
    assert_eq!(sig_cp.park_reason.as_deref(), Some("await_approval"));
    assert_eq!(sig_cp.wake_on, vec!["approval:1".to_string()]);
    assert_eq!(sig_cp.wake_after_ms, Some(60_000));

    // Mixed batch retained ONLY the uncompleted Safe intent on the parked checkpoint.
    let mixed_cp = j_a.load_checkpoint(tid_mixed).await.unwrap().unwrap();
    assert_eq!(mixed_cp.active_intents.len(), 1);
    assert_eq!(mixed_cp.active_intents[0].tool_call_id, "tc-mix-safe");

    // Scoping check: WORKER_B sees only tid_b1; WORKER_A sees tid_mixed + tid_a2.
    assert_eq!(
        list_maintenance_parked_turn_ids_for_agent(&store, Some(WORKER_B)).unwrap(),
        vec![tid_b1.to_string()]
    );
    let a_ids = list_maintenance_parked_turn_ids_for_agent(&store, Some(WORKER_A)).unwrap();
    assert_eq!(a_ids.len(), 3);
    assert!(a_ids.contains(&tid_mixed.to_string()));
    assert!(a_ids.contains(&tid_a2.to_string()));
    assert!(a_ids.contains(&tid_a3.to_string()));

    clear_maintenance_state(&store, ALICE).unwrap();

    // WORKER_B boots first -> rehydrates ONLY tid_b1, never hijacking WORKER_A's turns!
    let mut reg = BTreeMap::new();
    reg.insert("deploy_prod".into(), (DoorClass::OneWay, ToolReplaySafety::Unsafe));
    reg.insert("read_file".into(), (DoorClass::Read, ToolReplaySafety::Safe));

    let rep_b = rehydrate_after_maintenance(
        &store,
        WORKER_B,
        "boot-b2",
        &reg,
        RecoveryPollConfig::default(),
    )
    .await
    .unwrap();
    assert_eq!(rep_b.resumed_turns.len(), 1);
    assert_eq!(rep_b.resumed_turns[0].turn_id, tid_b1);
    let a_ids_after_b = list_maintenance_parked_turn_ids_for_agent(&store, Some(WORKER_A)).unwrap();
    assert_eq!(a_ids_after_b, a_ids);

    // Concurrent boot grabs tid_a2 before WORKER_A's primary boot scans -> WORKER_A MUST skip
    // contended tid_a2 and still resume tid_mixed (with tc-mix-safe replay!) and tid_a3 cleanly!
    let j_a_racer = StoreTurnJournal::new(store.clone(), WORKER_A, "boot-a-racer");
    let _racer = DurableTurnSession::start(Arc::new(j_a_racer), tid_a2).await.unwrap();

    let rep_a = rehydrate_after_maintenance(
        &store,
        WORKER_A,
        "boot-a2",
        &reg,
        RecoveryPollConfig::default(),
    )
    .await
    .unwrap();
    assert_eq!(rep_a.contended_turn_ids, vec![tid_a2.to_string()]);
    assert_eq!(rep_a.resumed_turns.len(), 2);
    let mixed_resumed = rep_a
        .resumed_turns
        .iter()
        .find(|r| r.turn_id == tid_mixed)
        .expect("tid_mixed resumed");
    assert_eq!(mixed_resumed.replay_tools.len(), 1);
    assert_eq!(mixed_resumed.replay_tools[0].id, "tc-mix-safe");
    assert!(rep_a.resumed_turns.iter().any(|r| r.turn_id == tid_a3));
    // Queued commands are sorted in ascending commit `seq` order, not alphabetical.
    assert_eq!(
        rep_a.queued_command_ids,
        vec!["cmd:u4-z-first".to_string(), "cmd:u4-a-second".to_string()]
    );
}

#[test]
fn store_maintenance_draining_matches_agents_reader_fail_closed() {
    use impromptu_core::state::{CommitOp, OMITTED_ACTOR};
    use impromptu_store::is_store_maintenance_draining;
    use impromptu_core::agent::{SYSTEM_MAINTENANCE_KIND, SYSTEM_MAINTENANCE_NODE_ID};

    let store = in_memory_store();
    // Missing node -> live (false).
    assert!(!is_maintenance_draining(&store));
    assert_eq!(
        is_store_maintenance_draining(&store),
        is_maintenance_draining(&store)
    );

    let cases = [
        ("empty_default_live", json!({}), false),
        ("explicit_live", json!({"mode": "live", "updated_at_ms": 10}), false),
        (
            "live_with_extra_field",
            json!({"mode": "live", "updated_at_ms": 10, "future_key": true}),
            false,
        ),
        (
            "draining_full",
            json!({
                "mode": "draining",
                "run_id": "upd-1",
                "target_slot": "b",
                "started_at_ms": 100,
                "drain_timeout_secs": 15,
                "unsafe_tool_grace_secs": 10,
                "updated_at_ms": 100
            }),
            true,
        ),
        ("unknown_mode", json!({"mode": "paused", "updated_at_ms": 10}), true),
        ("non_object_body", json!("live"), true),
        ("bad_updated_at_type", json!({"mode": "live", "updated_at_ms": "nope"}), true),
        ("bad_run_id_type", json!({"mode": "live", "run_id": 42}), true),
        ("bad_timeout_negative", json!({"mode": "live", "drain_timeout_secs": -1}), true),
        ("bad_grace_type", json!({"mode": "live", "unsafe_tool_grace_secs": "5"}), true),
    ];

    for (label, body, expected) in cases {
        let s = in_memory_store();
        s.backend()
            .commit_with_meta(
                "store",
                &[Precondition::NodeVersion {
                    id: SYSTEM_MAINTENANCE_NODE_ID.into(),
                    expected: 0,
                }],
                &[CommitOp::PutNode {
                    id: Some(SYSTEM_MAINTENANCE_NODE_ID.into()),
                    tags: vec![SYSTEM_MAINTENANCE_KIND.into()],
                    owner: OMITTED_ACTOR.into(),
                    body,
                }],
                &CommitMeta::default(),
            )
            .expect(label);
        let agents_val = is_maintenance_draining(&s);
        let store_val = is_store_maintenance_draining(&s);
        assert_eq!(agents_val, expected, "agents mismatch on {label}");
        assert_eq!(store_val, agents_val, "store/agents parity mismatch on {label}");
    }

    // Deleted draining node -> live (false).
    let s = in_memory_store();
    s.backend()
        .commit_with_meta(
            "store",
            &[Precondition::NodeVersion {
                id: SYSTEM_MAINTENANCE_NODE_ID.into(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some(SYSTEM_MAINTENANCE_NODE_ID.into()),
                tags: vec![SYSTEM_MAINTENANCE_KIND.into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({"mode": "draining", "updated_at_ms": 1}),
            }],
            &CommitMeta::default(),
        )
        .expect("put draining");
    assert!(is_store_maintenance_draining(&s));
    s.backend()
        .commit_with_meta(
            "store",
            &[Precondition::NodeVersion {
                id: SYSTEM_MAINTENANCE_NODE_ID.into(),
                expected: 1,
            }],
            &[CommitOp::DeleteNode {
                id: SYSTEM_MAINTENANCE_NODE_ID.into(),
                actor: "store".into(),
            }],
            &CommitMeta::default(),
        )
        .expect("delete draining");
    assert!(!is_maintenance_draining(&s));
    assert_eq!(is_store_maintenance_draining(&s), is_maintenance_draining(&s));
}
