use impromptu_core::RefFut;
use impromptu_agents::{
    register_agent_graph_schemas, register_builtin_agent_command_handlers,
    register_durable_turn_graph_schemas, AfterCommitContext, AfterCommitHandler, AfterCommitRegistry,
    AgentCommandError, AgentCommandNode, AgentCommandSpec, AgentCommandStatus, CommandContext,
    CommandHandler, CommandHandlerRegistry, CommandLeaseBackend, CommandLeaseOutcome,
    DefaultCommandHandlerRegistry, OneWayApproval, StoreTurnJournal,
    E_APPROVAL_REQUIRED, E_EXECUTION_UNKNOWN, E_EXPIRED, E_LEASE_LOST, E_PAYLOAD_TOO_LARGE,
    E_TIMEOUT, E_UNKNOWN_OP, LOCK_NODE_KIND,
};
use impromptu_core::state::{
    sha256_hex_json, Caller, CommitMeta, CommitOp, CommitProvenance, Handle, OpCompletion,
    Precondition, StoreEvent,
};
use impromptu_store::policy::CompiledPolicyBundle;
use impromptu_store::{
    in_memory_store, CommandExecutor, CommandExecutorConfig, CommandProcessOutcome, MemoryBackend,
    ProtectedWrites, Store, StoreCommandLeaseBackend, TtlSweepAfterCommitHandler,
};
use impromptu_core::agent::journal::epoch_now_ms as journal_now_ms;
use impromptu_core::agent::{
    canonical_json_sha256, reconstruct_and_resume, turn_checkpoint_node_id, turn_lease_node_id,
    turn_signal_node_id, AcquireTurnOutcome, ActiveToolIntent, OpDedupeProbe, ParkReleaseOutcome,
    RecoveryDecision, RecoveryPollConfig, ShutdownReason, ToolReplaySafety, TurnCheckpointState,
    TurnJournal, TurnLeaseError, TurnLeaseHandle, TurnPhase, TurnSignalKind,
};
use impromptu_core::tool::DoorClass;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

struct TestLeaseGuard;
impl TestLeaseGuard {
    fn stop(self) {}
}

/// Minimal test-local turn session driving [`TurnJournal`] without a sibling `impromptu_turn` edge.
struct DurableTurnSession {
    journal: Arc<dyn TurnJournal>,
    turn_id: String,
    lease: AsyncMutex<Option<TurnLeaseHandle>>,
    checkpoint: AsyncMutex<TurnCheckpointState>,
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
        Ok(())
    }
}

const ALICE: &str = "human:alice";
const WORKER_A: &str = "agent:worker-a";
const WORKER_B: &str = "agent:worker-b";

fn strict_command_store() -> Store {
    let store = in_memory_store();
    store
        .install_hook_plugin(&ProtectedWrites::default())
        .expect("install ProtectedWrites");
    store
        .register_graph_schemas(register_agent_graph_schemas)
        .expect("register agent schemas");
    store
        .set_enforce_registered_schemas(true)
        .expect("enforce schemas");
    store
        .set_require_non_empty_edge_kinds(true)
        .expect("require edge kinds");
    store
}

struct CountingHandler {
    op: &'static str,
    min_door: DoorClass,
    delay: Duration,
    payload: Value,
    calls: Arc<AtomicUsize>,
}

impl CommandHandler for CountingHandler {
    fn op(&self) -> &str {
        self.op
    }

    fn min_door(&self) -> DoorClass {
        self.min_door
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, Result<Value, AgentCommandError>> {
        Box::pin(async move {
            if !self.delay.is_zero() {
                tokio::select! {
                    () = ctx.cancellation.cancelled() => {
                        return Err(AgentCommandError::new("E_CANCELLED", "cancelled"));
                    }
                    () = tokio::time::sleep(self.delay) => {}
                }
            }
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(json!({
                "call_num": n,
                "agent": ctx.agent_principal,
                "command_id": ctx.command_id,
                "fencing_token": ctx.fencing_token,
                "payload": self.payload,
                "params": params,
            }))
        })
    }
}

fn commit_command(store: &Store, caller: &str, spec: AgentCommandSpec) {
    let ops = spec.to_commit_ops(caller).expect("build command ops");
    store
        .backend()
        .commit_with_meta(
            caller,
            &[Precondition::NodeVersion {
                id: spec.id.clone(),
                expected: 0,
            }],
            &ops,
            &CommitMeta::default(),
        )
        .expect("commit command");
}

fn read_command(store: &Store, cmd_id: &str) -> AgentCommandNode {
    let node = store.node_get(cmd_id).unwrap().expect("command node exists");
    let edges = store
        .edge_list_kind(Some(cmd_id), None, Some("assigned_to"))
        .unwrap();
    AgentCommandNode::from_node_and_edges(&node, &edges).expect("parse AgentCommandNode")
}

fn make_executor(
    store: &Store,
    agent_name: &str,
    principal: &str,
    role: Option<&str>,
    boot_id: &str,
    registry: Arc<dyn CommandHandlerRegistry>,
) -> CommandExecutor {
    let backend = Arc::new(StoreCommandLeaseBackend::new(store.clone(), principal));
    let mut cfg = CommandExecutorConfig::new(
        "primary",
        agent_name,
        principal,
        role.map(str::to_string),
        boot_id,
    );
    cfg.max_result_bytes = 512;
    CommandExecutor::new(cfg, backend, registry)
}

#[tokio::test]
async fn strict_schema_roundtrip_and_competing_agents_single_winner() {
    let store = strict_command_store();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = DefaultCommandHandlerRegistry::new();
    register_builtin_agent_command_handlers(&mut reg).unwrap();
    reg.register(Arc::new(CountingHandler {
        op: "test.count",
        min_door: DoorClass::TwoWay,
        delay: Duration::from_millis(20),
        payload: json!({"ok": true}),
        calls: Arc::clone(&calls),
    }))
    .unwrap();
    let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);

    let mut spec = AgentCommandSpec::new(
        "cmd:race-unit-1",
        Handle::Role("worker".into()),
        "test.count",
        DoorClass::TwoWay,
    );
    spec.params = json!({"x": 42});
    commit_command(&store, ALICE, spec);

    let exec_a = Arc::new(make_executor(
        &store,
        "worker-a",
        WORKER_A,
        Some("worker"),
        "boot_a_1",
        Arc::clone(&reg),
    ));
    let exec_b = Arc::new(make_executor(
        &store,
        "worker-b",
        WORKER_B,
        Some("worker"),
        "boot_b_1",
        Arc::clone(&reg),
    ));
    let stop = CancellationToken::new();

    let (res_a, res_b) = tokio::join!(
        exec_a.process_command("cmd:race-unit-1", &stop),
        exec_b.process_command("cmd:race-unit-1", &stop)
    );
    let out_a = res_a.unwrap();
    let out_b = res_b.unwrap();
    let executed_count = [&out_a, &out_b]
        .iter()
        .filter(|o| matches!(o, CommandProcessOutcome::Executed { .. }))
        .count();
    assert_eq!(executed_count, 1, "outcomes: {out_a:?} vs {out_b:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let cmd = read_command(&store, "cmd:race-unit-1");
    assert_eq!(cmd.status, AgentCommandStatus::Succeeded);
    assert_eq!(cmd.fencing_token, Some(1));
    assert_eq!(cmd.result.as_ref().unwrap()["call_num"], 1);
}

#[tokio::test]
async fn fail_closed_ttl_unknown_op_and_one_way_approval_gates() {
    let store = strict_command_store();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = DefaultCommandHandlerRegistry::new();
    reg.register(Arc::new(CountingHandler {
        op: "test.one_way",
        min_door: DoorClass::OneWay,
        delay: Duration::ZERO,
        payload: json!({}),
        calls: Arc::clone(&calls),
    }))
    .unwrap();
    let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
    let exec = make_executor(
        &store,
        "worker-a",
        WORKER_A,
        Some("worker"),
        "boot_a_2",
        reg,
    );
    let stop = CancellationToken::new();

    // 1. Expired TTL fails closed without calling handler.
    let mut expired = AgentCommandSpec::new(
        "cmd:exp-1",
        Handle::Agent("worker-a".into()),
        "test.one_way",
        DoorClass::OneWay,
    );
    expired.expires_at_ms = Some(1_000);
    commit_command(&store, ALICE, expired);
    let out = exec.process_command("cmd:exp-1", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Expired { .. }), "{out:?}");
    assert_eq!(read_command(&store, "cmd:exp-1").status, AgentCommandStatus::Expired);
    assert_eq!(
        read_command(&store, "cmd:exp-1").error.unwrap().code,
        E_EXPIRED
    );

    // 2. Unknown op fails closed with E_UNKNOWN_OP.
    commit_command(
        &store,
        ALICE,
        AgentCommandSpec::new(
            "cmd:unk-1",
            Handle::Agent("worker-a".into()),
            "missing.op",
            DoorClass::Read,
        ),
    );
    let out = exec.process_command("cmd:unk-1", &stop).await.unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_UNKNOWN_OP),
        "{out:?}"
    );
    assert_eq!(read_command(&store, "cmd:unk-1").status, AgentCommandStatus::Failed);

    // 3. OneWay without approval fails closed.
    store.seed_owner(ALICE).unwrap();
    commit_command(
        &store,
        ALICE,
        AgentCommandSpec::new(
            "cmd:ow-none",
            Handle::Agent("worker-a".into()),
            "test.one_way",
            DoorClass::OneWay,
        ),
    );
    let out = exec.process_command("cmd:ow-none", &stop).await.unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 4. Caller trying to downgrade OneWay handler to `door: Read` STILL fails closed!
    commit_command(
        &store,
        ALICE,
        AgentCommandSpec::new(
            "cmd:ow-downgrade",
            Handle::Agent("worker-a".into()),
            "test.one_way",
            DoorClass::Read,
        ),
    );
    let out = exec.process_command("cmd:ow-downgrade", &stop).await.unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 5. Agent forging `approved_by: human:alice` without a real human approval node fails closed!
    let mut forged = AgentCommandSpec::new(
        "cmd:ow-forged",
        Handle::Agent("worker-a".into()),
        "test.one_way",
        DoorClass::OneWay,
    );
    forged.approval = Some(OneWayApproval {
        approval_ref: "forged-ref".into(),
        approved_by: ALICE.into(),
        approved_at_ms: Some(12345),
    });
    commit_command(&store, WORKER_A, forged);
    let out = exec.process_command("cmd:ow-forged", &stop).await.unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 6. Human-owned OneWay command with valid human approval succeeds.
    let mut ok_ow = AgentCommandSpec::new(
        "cmd:ow-ok",
        Handle::Agent("worker-a".into()),
        "test.one_way",
        DoorClass::OneWay,
    );
    ok_ow.approval = Some(OneWayApproval {
        approval_ref: "confirm-1".into(),
        approved_by: ALICE.into(),
        approved_at_ms: Some(12345),
    });
    commit_command(&store, ALICE, ok_ow);
    let out = exec.process_command("cmd:ow-ok", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn two_phase_client_op_id_dedupe_timeout_and_payload_bounds() {
    let store = strict_command_store();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = DefaultCommandHandlerRegistry::new();
    reg.register(Arc::new(CountingHandler {
        op: "test.fast",
        min_door: DoorClass::TwoWay,
        delay: Duration::ZERO,
        payload: json!({"ok": true}),
        calls: Arc::clone(&calls),
    }))
    .unwrap();
    reg.register(Arc::new(CountingHandler {
        op: "test.slow",
        min_door: DoorClass::TwoWay,
        delay: Duration::from_millis(250),
        payload: json!({}),
        calls: Arc::clone(&calls),
    }))
    .unwrap();
    reg.register(Arc::new(CountingHandler {
        op: "test.huge",
        min_door: DoorClass::TwoWay,
        delay: Duration::ZERO,
        payload: json!({"blob": "x".repeat(2048)}),
        calls: Arc::clone(&calls),
    }))
    .unwrap();
    let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
    let exec = make_executor(
        &store,
        "worker-a",
        WORKER_A,
        Some("worker"),
        "boot_a_3",
        reg,
    );
    let stop = CancellationToken::new();

    // 1. Two commands sharing client_op_id execute handler only once.
    let mut d1 = AgentCommandSpec::new(
        "cmd:ded-1",
        Handle::Agent("worker-a".into()),
        "test.fast",
        DoorClass::TwoWay,
    );
    d1.client_op_id = Some("shared-op-1".into());
    commit_command(&store, ALICE, d1);
    let out1 = exec.process_command("cmd:ded-1", &stop).await.unwrap();
    assert!(
        matches!(out1, CommandProcessOutcome::Executed { deduped: false, .. }),
        "{out1:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let mut d2 = AgentCommandSpec::new(
        "cmd:ded-2",
        Handle::Agent("worker-a".into()),
        "test.fast",
        DoorClass::TwoWay,
    );
    d2.client_op_id = Some("shared-op-1".into());
    commit_command(&store, ALICE, d2);
    let out2 = exec.process_command("cmd:ded-2", &stop).await.unwrap();
    assert!(
        matches!(out2, CommandProcessOutcome::Executed { deduped: true, .. }),
        "{out2:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let n2 = read_command(&store, "cmd:ded-2");
    assert_eq!(n2.status, AgentCommandStatus::Succeeded);
    assert_eq!(n2.result.as_ref().unwrap()["command_id"], "cmd:ded-1");

    // 2. OpStatusKind::Unknown fails closed with E_EXECUTION_UNKNOWN.
    let unknown_op_key = "cmdexec:op-unknown-1:0";
    let req_hash = impromptu_store::sha256_hex_json(&json!({
        "op": "test.fast",
        "door": "two_way",
        "params": {},
        "client_op_id": "op-unknown-1",
    }));
    store
        .backend()
        .reserve_op(WORKER_A, unknown_op_key, "boot_crashed", &req_hash)
        .unwrap();
    store
        .backend()
        .fail_op_unknown(WORKER_A, unknown_op_key, "boot_crashed")
        .unwrap();
    let mut u_cmd = AgentCommandSpec::new(
        "cmd:unk-exec-1",
        Handle::Agent("worker-a".into()),
        "test.fast",
        DoorClass::TwoWay,
    );
    u_cmd.client_op_id = Some("op-unknown-1".into());
    commit_command(&store, ALICE, u_cmd);
    let out_unk = exec.process_command("cmd:unk-exec-1", &stop).await.unwrap();
    assert!(
        matches!(out_unk, CommandProcessOutcome::Failed { ref code, .. } if code == E_EXECUTION_UNKNOWN),
        "{out_unk:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 3. Per-command timeout fails with E_TIMEOUT.
    let mut slow = AgentCommandSpec::new(
        "cmd:slow-1",
        Handle::Agent("worker-a".into()),
        "test.slow",
        DoorClass::TwoWay,
    );
    slow.timeout_ms = Some(30);
    commit_command(&store, ALICE, slow);
    let out_slow = exec.process_command("cmd:slow-1", &stop).await.unwrap();
    assert!(
        matches!(out_slow, CommandProcessOutcome::Failed { ref code, .. } if code == E_TIMEOUT),
        "{out_slow:?}"
    );

    // 4. Oversized result fails with E_PAYLOAD_TOO_LARGE.
    commit_command(
        &store,
        ALICE,
        AgentCommandSpec::new(
            "cmd:huge-1",
            Handle::Agent("worker-a".into()),
            "test.huge",
            DoorClass::TwoWay,
        ),
    );
    let out_huge = exec.process_command("cmd:huge-1", &stop).await.unwrap();
    assert!(
        matches!(out_huge, CommandProcessOutcome::Failed { ref code, .. } if code == E_PAYLOAD_TOO_LARGE),
        "{out_huge:?}"
    );
}

struct RecordingAfterHandler {
    seen_targets: Arc<Mutex<Vec<String>>>,
}

impl AfterCommitHandler for RecordingAfterHandler {
    fn name(&self) -> &str {
        "test.recorder"
    }

    fn on_event<'a>(
        &'a self,
        _ctx: &'a AfterCommitContext,
        event: &'a StoreEvent,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.seen_targets.lock().unwrap().push(event.target.clone());
            Ok(())
        })
    }
}

#[tokio::test]
async fn after_commit_registry_and_ttl_sweep_work() {
    let store = in_memory_store();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reg = AfterCommitRegistry::new()
        .with_handler(Arc::new(TtlSweepAfterCommitHandler))
        .unwrap()
        .with_handler(Arc::new(RecordingAfterHandler {
            seen_targets: Arc::clone(&seen),
        }))
        .unwrap();

    // Seed an expired queued command and an expired lock node.
    let mut expired = AgentCommandSpec::new(
        "cmd:sweep-1",
        Handle::Agent("worker-a".into()),
        "agent.ping",
        DoorClass::Read,
    );
    expired.expires_at_ms = Some(100);
    commit_command(&store, ALICE, expired);

    store
        .backend()
        .commit_with_meta(
            WORKER_A,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("lock:sweep-1".into()),
                tags: vec![LOCK_NODE_KIND.into()],
                owner: WORKER_A.into(),
                body: json!({ "path": "foo.rs", "expires_at_ms": 100 }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();

    let backend = Arc::new(StoreCommandLeaseBackend::new(store.clone(), WORKER_A));
    let ctx = AfterCommitContext {
        store_id: "primary".into(),
        backend,
        agent_principal: WORKER_A.into(),
        boot_id: "boot_sweep".into(),
        now_ms: 999_999,
    };

    let tick_res = reg.dispatch_tick(&ctx).await;
    assert!(tick_res.iter().all(|(_, r)| r.is_ok()), "{tick_res:?}");

    assert_eq!(
        read_command(&store, "cmd:sweep-1").status,
        AgentCommandStatus::Expired
    );
    assert!(store.node_get("lock:sweep-1").unwrap().is_none());

    let ev = StoreEvent {
        seq: 1,
        kind: "node.put".into(),
        actor: ALICE.into(),
        target: "task-1".into(),
        payload: json!({}),
        created_at: 1,
        client_op_id: None,
    };
    let ev_res = reg.dispatch_event(&ctx, &ev).await;
    assert!(ev_res.iter().all(|(_, r)| r.is_ok()));
    assert_eq!(seen.lock().unwrap().as_slice(), &["task-1"]);
}

#[tokio::test]
async fn one_way_approval_rejects_forged_nodes_arbitrary_human_nodes_replay_and_patch_tampering() {
    let store = in_memory_store();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = DefaultCommandHandlerRegistry::new();
    reg.register(Arc::new(CountingHandler {
        op: "test.one_way",
        min_door: DoorClass::OneWay,
        delay: Duration::ZERO,
        payload: json!({ "ok": true }),
        calls: Arc::clone(&calls),
    }))
    .unwrap();
    let exec = make_executor(
        &store,
        "worker-a",
        WORKER_A,
        Some("worker"),
        "boot_sec_1",
        Arc::new(reg),
    );
    let stop = CancellationToken::new();

    // 1. Agent-forged `approval:forged` node claiming `approved_by: human:alice` -> rejected.
    store
        .backend()
        .commit_with_meta(
            WORKER_A,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("approval:forged".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: WORKER_A.into(),
                body: json!({
                    "approved_by": ALICE,
                    "command_id": "cmd:ow-forge-node",
                    "op": "test.one_way",
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let mut c1 = AgentCommandSpec::new(
        "cmd:ow-forge-node",
        Handle::Agent("worker-a".into()),
        "test.one_way",
        DoorClass::OneWay,
    );
    c1.approval = Some(OneWayApproval {
        approval_ref: "approval:forged".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });
    commit_command(&store, WORKER_A, c1);
    let out1 = exec.process_command("cmd:ow-forge-node", &stop).await.unwrap();
    assert!(
        matches!(out1, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out1:?}"
    );

    // 2. Arbitrary human-owned node (`note:1`) -> rejected.
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("note:1".into()),
                tags: vec!["note".into()],
                owner: ALICE.into(),
                body: json!({ "text": "hello", "command_id": "cmd:ow-note-ref" }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let mut c2 = AgentCommandSpec::new(
        "cmd:ow-note-ref",
        Handle::Agent("worker-a".into()),
        "test.one_way",
        DoorClass::OneWay,
    );
    c2.approval = Some(OneWayApproval {
        approval_ref: "note:1".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });
    commit_command(&store, WORKER_A, c2);
    let out2 = exec.process_command("cmd:ow-note-ref", &stop).await.unwrap();
    assert!(
        matches!(out2, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out2:?}"
    );

    // 3. Cross-command replay (missing command_id and mismatched command_id) -> rejected.
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[
                impromptu_store::CommitOp::PutNode {
                    id: Some("approval:no-cmd".into()),
                    tags: vec!["approval".into(), "status:approved".into()],
                    owner: ALICE.into(),
                    body: json!({ "op": "test.one_way" }),
                },
                impromptu_store::CommitOp::PutNode {
                    id: Some("approval:other-cmd".into()),
                    tags: vec!["approval".into(), "status:approved".into()],
                    owner: ALICE.into(),
                    body: json!({ "command_id": "cmd:different", "op": "test.one_way" }),
                },
                impromptu_store::CommitOp::PutNode {
                    id: Some("approval:expired".into()),
                    tags: vec!["approval".into(), "status:approved".into()],
                    owner: ALICE.into(),
                    body: json!({
                        "command_id": "cmd:ow-appr-exp",
                        "op": "test.one_way",
                        "expires_at_ms": 1,
                    }),
                },
            ],
            &CommitMeta::default(),
        )
        .unwrap();
    for (cid, aref) in [
        ("cmd:ow-no-cmd", "approval:no-cmd"),
        ("cmd:ow-replay", "approval:other-cmd"),
        ("cmd:ow-appr-exp", "approval:expired"),
    ] {
        let mut c = AgentCommandSpec::new(
            cid,
            Handle::Agent("worker-a".into()),
            "test.one_way",
            DoorClass::OneWay,
        );
        c.approval = Some(OneWayApproval {
            approval_ref: aref.into(),
            approved_by: ALICE.into(),
            approved_at_ms: None,
        });
        commit_command(&store, WORKER_A, c);
        let out = exec.process_command(cid, &stop).await.unwrap();
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
            "{cid}: {out:?}"
        );
    }

    // 4. Agent PatchNode tampering on human approval node and inline human command -> rejected.
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("approval:tampered".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: ALICE.into(),
                body: json!({ "command_id": "cmd:ow-tamper-appr", "op": "test.one_way" }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    store
        .backend()
        .commit_with_meta(
            WORKER_A,
            &[],
            &[impromptu_store::CommitOp::PatchNode {
                id: "approval:tampered".into(),
                patch: json!({ "note": "agent patched" }),
                actor: WORKER_A.into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let mut c4 = AgentCommandSpec::new(
        "cmd:ow-tamper-appr",
        Handle::Agent("worker-a".into()),
        "test.one_way",
        DoorClass::OneWay,
    );
    c4.approval = Some(OneWayApproval {
        approval_ref: "approval:tampered".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });
    commit_command(&store, WORKER_A, c4);
    let out4 = exec.process_command("cmd:ow-tamper-appr", &stop).await.unwrap();
    assert!(
        matches!(out4, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out4:?}"
    );

    let mut c5 = AgentCommandSpec::new(
        "cmd:ow-tamper-inline",
        Handle::Agent("worker-a".into()),
        "test.one_way",
        DoorClass::OneWay,
    );
    c5.approval = Some(OneWayApproval {
        approval_ref: "confirm-inline".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });
    commit_command(&store, ALICE, c5);
    store
        .backend()
        .commit_with_meta(
            WORKER_A,
            &[],
            &[impromptu_store::CommitOp::PatchNode {
                id: "cmd:ow-tamper-inline".into(),
                patch: json!({ "params": { "hijacked": true } }),
                actor: WORKER_A.into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let out5 = exec
        .process_command("cmd:ow-tamper-inline", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out5, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out5:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 5. Positive controls: valid human `approval:*` and valid human-resolved `inbox:*` execute.
    store.seed_owner(ALICE).unwrap();
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("approval:valid-1".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: ALICE.into(),
                body: json!({
                    "command_id": "cmd:ow-valid-appr",
                    "op": "test.one_way",
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let mut ok1 = AgentCommandSpec::new(
        "cmd:ow-valid-appr",
        Handle::Agent("worker-a".into()),
        "test.one_way",
        DoorClass::OneWay,
    );
    ok1.approval = Some(OneWayApproval {
        approval_ref: "approval:valid-1".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });
    commit_command(&store, WORKER_A, ok1);
    let res_ok1 = exec.process_command("cmd:ow-valid-appr", &stop).await.unwrap();
    assert!(matches!(res_ok1, CommandProcessOutcome::Executed { .. }), "{res_ok1:?}");

    // Agent opens pending inbox item; human Alice resolves it with verdict="approve".
    store
        .backend()
        .commit_with_meta(
            WORKER_A,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("inbox:req-1".into()),
                tags: vec!["inbox".into(), "status:pending".into()],
                owner: WORKER_A.into(),
                body: json!({ "command_id": "cmd:ow-valid-inbox", "op": "test.one_way" }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[
                impromptu_store::CommitOp::RemoveTags {
                    id: "inbox:req-1".into(),
                    tags: vec!["status:pending".into()],
                    actor: ALICE.into(),
                },
                impromptu_store::CommitOp::AddTags {
                    id: "inbox:req-1".into(),
                    tags: vec!["status:resolved".into()],
                    actor: ALICE.into(),
                },
                impromptu_store::CommitOp::PatchNode {
                    id: "inbox:req-1".into(),
                    patch: json!({ "verdict": "approve", "resolved_by": ALICE }),
                    actor: ALICE.into(),
                },
            ],
            &CommitMeta::default(),
        )
        .unwrap();
    let mut ok2 = AgentCommandSpec::new(
        "cmd:ow-valid-inbox",
        Handle::Agent("worker-a".into()),
        "test.one_way",
        DoorClass::OneWay,
    );
    ok2.approval = Some(OneWayApproval {
        approval_ref: "inbox:req-1".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });
    commit_command(&store, WORKER_A, ok2);
    let res_ok2 = exec.process_command("cmd:ow-valid-inbox", &stop).await.unwrap();
    assert!(matches!(res_ok2, CommandProcessOutcome::Executed { .. }), "{res_ok2:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

struct ContendedRenewBackend {
    inner: StoreCommandLeaseBackend,
    renew_calls: AtomicUsize,
    /// Commits left to fail as if a node read by a commit hook had changed.
    unrelated_conflicts: AtomicUsize,
}

impl CommandLeaseBackend for ContendedRenewBackend {
    fn backend(&self) -> &Arc<dyn impromptu_store::StoreBackend> {
        self.inner.backend()
    }

    fn caller_principal(&self) -> &str {
        self.inner.caller_principal()
    }

    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }

    fn acquire_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        ttl_ms: i64,
    ) -> RefFut<'a, Result<CommandLeaseOutcome, String>> {
        self.inner.acquire_command_lease(cmd_key, boot_id, ttl_ms)
    }

    fn renew_command_lease<'a>(
        &'a self,
        _cmd_key: &'a str,
        _boot_id: &'a str,
        _fencing_token: u64,
        _ttl_ms: i64,
    ) -> RefFut<'a, Result<CommandLeaseOutcome, String>> {
        Box::pin(async move {
            self.renew_calls.fetch_add(1, Ordering::SeqCst);
            Ok(CommandLeaseOutcome::Contended("lease superseded in test".into()))
        })
    }

    fn release_command_lease<'a>(
        &'a self,
        cmd_key: &'a str,
        boot_id: &'a str,
        fencing_token: u64,
        complete: bool,
    ) -> RefFut<'a, Result<(), String>> {
        self.inner
            .release_command_lease(cmd_key, boot_id, fencing_token, complete)
    }

    fn commit_with_retry<'a>(
        &'a self,
        preconditions: &'a [impromptu_store::Precondition],
        ops: &'a [impromptu_store::CommitOp],
        meta: &'a impromptu_store::CommitMeta,
    ) -> RefFut<'a, Result<impromptu_store::CommitResult, impromptu_store::CommitError>> {
        let conflict = self
            .unrelated_conflicts
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if conflict {
            return Box::pin(async {
                Err(impromptu_store::CommitError::PreconditionFailed(
                    "hook-read node changed in test".into(),
                ))
            });
        }
        self.inner.commit_with_retry(preconditions, ops, meta)
    }
}

struct CancelAwareSlowHandler {
    observed_cancel: Arc<AtomicBool>,
}

struct DropCancelGuard {
    cancel: CancellationToken,
    observed: Arc<AtomicBool>,
}

impl Drop for DropCancelGuard {
    fn drop(&mut self) {
        if self.cancel.is_cancelled() {
            self.observed.store(true, Ordering::SeqCst);
        }
    }
}

impl CommandHandler for CancelAwareSlowHandler {
    fn op(&self) -> &str {
        "test.cancel_aware"
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        _params: Value,
    ) -> RefFut<'a, Result<Value, AgentCommandError>> {
        Box::pin(async move {
            let _guard = DropCancelGuard {
                cancel: ctx.cancellation.clone(),
                observed: Arc::clone(&self.observed_cancel),
            };
            tokio::select! {
                () = ctx.cancellation.cancelled() => {
                    self.observed_cancel.store(true, Ordering::SeqCst);
                    Err(AgentCommandError::new("E_CANCELLED", "handler cancelled"))
                }
                () = tokio::time::sleep(Duration::from_secs(10)) => {
                    Ok(json!({ "completed": true }))
                }
            }
        })
    }
}

#[tokio::test]
async fn status_transition_retries_conflict_on_unrelated_node() {
    let store = strict_command_store();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = DefaultCommandHandlerRegistry::new();
    reg.register(Arc::new(CountingHandler {
        op: "test.count",
        min_door: DoorClass::TwoWay,
        delay: Duration::ZERO,
        payload: json!({"ok": true}),
        calls: Arc::clone(&calls),
    }))
    .unwrap();
    let backend = Arc::new(ContendedRenewBackend {
        inner: StoreCommandLeaseBackend::new(store.clone(), WORKER_A),
        renew_calls: AtomicUsize::new(0),
        unrelated_conflicts: AtomicUsize::new(2),
    });
    let cfg = CommandExecutorConfig::new("primary", "worker-a", WORKER_A, None, "boot_conflict");
    let exec = CommandExecutor::new(cfg, Arc::clone(&backend) as _, Arc::new(reg));
    let spec = |id: &str| {
        AgentCommandSpec::new(
            id,
            Handle::Agent("worker-a".into()),
            "test.count",
            DoorClass::TwoWay,
        )
    };
    commit_command(&store, ALICE, spec("cmd:conflict-1"));

    let stop = CancellationToken::new();
    let out = exec.process_command("cmd:conflict-1", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        read_command(&store, "cmd:conflict-1").status,
        AgentCommandStatus::Succeeded
    );

    // Retries are bounded: a conflict that never clears leaves the command queued.
    commit_command(&store, ALICE, spec("cmd:conflict-2"));
    backend.unrelated_conflicts.store(usize::MAX, Ordering::SeqCst);
    let out = exec.process_command("cmd:conflict-2", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Contended { .. }), "{out:?}");
    assert_eq!(usize::MAX - backend.unrelated_conflicts.load(Ordering::SeqCst), 6);
    assert_eq!(
        read_command(&store, "cmd:conflict-2").status,
        AgentCommandStatus::Queued
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn fenced_lease_loss_cancels_handler_and_marks_op_dedupe_unknown() {
    let store = strict_command_store();
    let observed_cancel = Arc::new(AtomicBool::new(false));
    let mut reg = DefaultCommandHandlerRegistry::new();
    reg.register(Arc::new(CancelAwareSlowHandler {
        observed_cancel: Arc::clone(&observed_cancel),
    }))
    .unwrap();
    let backend = Arc::new(ContendedRenewBackend {
        inner: StoreCommandLeaseBackend::new(store.clone(), WORKER_A),
        renew_calls: AtomicUsize::new(0),
        unrelated_conflicts: AtomicUsize::new(0),
    });
    let mut cfg = CommandExecutorConfig::new(
        "primary",
        "worker-a",
        WORKER_A,
        Some("worker".into()),
        "boot_fence_loss",
    );
    // Minimum renewal period is 500ms; command timeout 5s so renewal triggers well before timeout.
    cfg.lease_ttl_ms = 1_500;
    let exec = CommandExecutor::new(cfg, backend, Arc::new(reg));

    let mut spec = AgentCommandSpec::new(
        "cmd:lease-lost-1",
        Handle::Agent("worker-a".into()),
        "test.cancel_aware",
        DoorClass::TwoWay,
    );
    spec.client_op_id = Some("lease-lost-op-1".into());
    commit_command(&store, ALICE, spec);

    let stop = CancellationToken::new();
    let started = std::time::Instant::now();
    let out = exec.process_command("cmd:lease-lost-1", &stop).await.unwrap();
    let elapsed = started.elapsed();

    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_LEASE_LOST),
        "{out:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "expected prompt cancellation on lease loss, took {elapsed:?}"
    );
    assert!(observed_cancel.load(Ordering::SeqCst));

    // Verify 2-phase client_op_id transitioned to Unknown (not Committed/Rejected).
    let op_rec = store
        .backend()
        .op_status(WORKER_A, "cmdexec:lease-lost-op-1:0", "boot_fence_loss")
        .unwrap()
        .expect("op_status record");
    assert_eq!(op_rec.status, impromptu_store::OpStatusKind::Unknown);
}

fn durable_turn_store_with_clock(initial_ms: i64) -> (Store, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(initial_ms));
    let clk_ref = Arc::clone(&clock);
    let backend = Arc::new(MemoryBackend::new().with_clock(Arc::new(move || {
        clk_ref.load(Ordering::SeqCst)
    })));
    let store = Store::from_backend(backend);
    store
        .install_hook_plugin(&ProtectedWrites::default())
        .expect("install ProtectedWrites");
    store
        .register_graph_schemas(|reg| {
            register_agent_graph_schemas(reg)?;
            register_durable_turn_graph_schemas(reg)?;
            for kind in ["lease", "policy", "inbox"] {
                if reg.node_schema(kind).is_none() {
                    reg.register_node(impromptu_store::NodeSchema::new(
                        impromptu_store::NodeKind::new(kind)?,
                    ))?;
                }
            }
            Ok(())
        })
        .expect("register durable turn schemas");
    store
        .set_enforce_registered_schemas(true)
        .expect("enforce schemas");
    (store, clock)
}

const DURABLE_TURN_POLICY_OVERLAY_JSON: &str = r#"{
  "policy:graph_schema": {
    "nodes": [
      {
        "kind": "turn_checkpoint",
        "id_prefix": "turn_checkpoint:",
        "required_fields": [
          "turn_id",
          "phase",
          "step",
          "last_fencing_token",
          "crash_restarts",
          "max_crash_restarts"
        ],
        "field_types": {
          "turn_id": "non_empty_string",
          "phase": "non_empty_string",
          "step": "integer",
          "last_fencing_token": "integer",
          "crash_restarts": "integer",
          "max_crash_restarts": "integer",
          "clean_shutdown": "boolean",
          "updated_at_ms": "integer"
        },
        "field_equals_id_suffix": [
          {
            "field": "turn_id",
            "strip_prefix": "turn_checkpoint:"
          }
        ],
        "allowed_status_tags": [
          "status:running",
          "status:parked",
          "status:resuming",
          "status:done",
          "status:aborted",
          "status:failed"
        ],
        "require_status_tag": true
      },
      {
        "kind": "turn_signal",
        "id_prefix": "sig:",
        "required_fields": [
          "turn_id",
          "signal_key",
          "signal_kind",
          "created_at_ms"
        ],
        "field_types": {
          "turn_id": "non_empty_string",
          "signal_key": "non_empty_string",
          "signal_kind": "non_empty_string",
          "created_at_ms": "integer",
          "expires_at_ms": "integer"
        },
        "allowed_status_tags": [
          "status:pending",
          "status:consumed",
          "status:expired"
        ],
        "require_status_tag": true
      }
    ]
  },
  "policy:state_machine": {
    "machines": [
      {
        "kind": "turn_checkpoint",
        "tag_prefix": "status:",
        "single_value": true,
        "allowed_values": [
          "running",
          "parked",
          "resuming",
          "done",
          "aborted",
          "failed"
        ]
      },
      {
        "kind": "turn_signal",
        "tag_prefix": "status:",
        "single_value": true,
        "allowed_values": [
          "pending",
          "consumed",
          "expired"
        ]
      }
    ]
  },
  "policy:node_rules": {
    "rules": [
      {
        "selector": {
          "kinds": [
            "turn_checkpoint",
            "turn_signal"
          ]
        },
        "reject_provenance": [
          "untrusted_data"
        ],
        "forbid_tags": [
          "message",
          "comment",
          "thread",
          "chat",
          "post"
        ]
      }
    ]
  }
}"#;

#[tokio::test]
async fn policy_overlay_durable_turns_compiles_with_head_policy_model_and_enforces_schemas() {
    let docs: BTreeMap<String, Value> =
        serde_json::from_str(DURABLE_TURN_POLICY_OVERLAY_JSON).expect("valid overlay json");
    let bundle = CompiledPolicyBundle::from_raw_docs(&docs)
        .expect("durable turns policy must compile cleanly on HEAD model.rs");
    assert!(bundle.has_any);
    assert!(bundle.graph_schema_doc.is_some());
    assert_eq!(bundle.state_machines.machines.len(), 2);
    assert_eq!(bundle.node_rules.len(), 1);

    let (store, _) = durable_turn_store_with_clock(1_700_000_000_000);
    store.seed_owner(ALICE).unwrap();
    for (id, body) in &docs {
        store
            .commit_with_meta(
                &Caller::raw(ALICE),
                &[Precondition::NodeVersion {
                    id: id.clone(),
                    expected: 0,
                }],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: vec!["policy".into()],
                    owner: impromptu_store::OMITTED_ACTOR.into(),
                    body: body.clone(),
                }],
                CommitMeta::default(),
            )
            .expect("seed policy overlay node");
    }

    // Malformed turn_checkpoint (missing required fields) must be rejected by strict schema.
    let bad = store.commit_with_meta(
        &Caller::raw(WORKER_A),
        &[Precondition::NodeVersion {
            id: "turn_checkpoint:bad".into(),
            expected: 0,
        }],
        &[CommitOp::PutNode {
            id: Some("turn_checkpoint:bad".into()),
            tags: vec!["turn_checkpoint".into(), "status:running".into()],
            owner: impromptu_store::OMITTED_ACTOR.into(),
            body: json!({ "turn_id": "bad" }),
        }],
        CommitMeta::default(),
    );
    assert!(bad.is_err(), "malformed turn_checkpoint must fail validation");

    // Verify StoreTurnJournal works end-to-end WITH the seeded declarative policy overlay active!
    let j = Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "boot_pol_1"));
    let s = DurableTurnSession::start(j.clone(), "turn-policy-e2e")
        .await
        .expect("start under active policy overlay");
    s.commit_model_calling(1, None).await.unwrap();
    j.emit_signal(
        "turn-policy-e2e",
        "sig-pol",
        TurnSignalKind::CmdCompleted,
        json!({ "ok": true }),
        Some(1),
        None,
    )
    .await
    .unwrap();
    s.park_turn(1, "wait", &["sig-pol".into()], None)
        .await
        .unwrap();
    s.finish_terminal(2, TurnPhase::Done, None).await.unwrap();

    // Declarative policy overlay rules reject status:bogus, forbidden tag 'message', and UntrustedData provenance.
    let cp_id = turn_checkpoint_node_id("turn-policy-e2e").unwrap();
    let cp_node = store.node_get(&cp_id).unwrap().unwrap();
    let bogus_status = store.commit_with_meta(
        &Caller::raw(WORKER_A),
        &[Precondition::NodeVersion {
            id: cp_id.clone(),
            expected: cp_node.version,
        }],
        &[CommitOp::AddTags {
            id: cp_id.clone(),
            tags: vec!["status:bogus".into()],
            actor: WORKER_A.into(),
        }],
        CommitMeta::default(),
    );
    assert!(bogus_status.is_err(), "disallowed status:bogus must be rejected");

    let forbidden_tag = store.commit_with_meta(
        &Caller::raw(WORKER_A),
        &[Precondition::NodeVersion {
            id: cp_id.clone(),
            expected: cp_node.version,
        }],
        &[CommitOp::AddTags {
            id: cp_id,
            tags: vec!["message".into()],
            actor: WORKER_A.into(),
        }],
        CommitMeta::default(),
    );
    assert!(forbidden_tag.is_err(), "forbidden tag 'message' must be rejected");

    let untrusted = store.commit_with_meta(
        &Caller::raw(WORKER_A),
        &[Precondition::NodeVersion {
            id: "sig:turn-policy-e2e:untrusted".into(),
            expected: 0,
        }],
        &[CommitOp::PutNode {
            id: Some("sig:turn-policy-e2e:untrusted".into()),
            tags: vec!["turn_signal".into(), "status:pending".into()],
            owner: impromptu_store::OMITTED_ACTOR.into(),
            body: json!({
                "turn_id": "turn-policy-e2e",
                "signal_key": "untrusted",
                "signal_kind": "timer",
                "created_at_ms": 1_700_000_000_000i64,
            }),
        }],
        CommitMeta {
            provenance: Some(CommitProvenance::UntrustedData),
            ..Default::default()
        },
    );
    assert!(untrusted.is_err(), "untrusted_data provenance must be rejected on turn_signal");
}

#[tokio::test]
async fn store_turn_journal_crash_during_unsafe_tool_never_doubles_and_dual_check_blocks_downgrade() {
    let (store, clock) = durable_turn_store_with_clock(1_700_000_000_000);
    let journal_a = Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "boot_a_1"));
    let turn_id = "turn-store-crash-1";
    let side_effects = Arc::new(AtomicUsize::new(0));

    let session = Arc::new(
        DurableTurnSession::start(journal_a.clone(), turn_id)
            .await
            .expect("start durable turn"),
    );
    session
        .commit_model_calling(1, Some("req-sha".into()))
        .await
        .unwrap();

    // Commit tool_intent with replay=unsafe (`TwoWay`), execute external effect once, then SIGKILL.
    let intent = ActiveToolIntent {
        tool_call_id: "tc-store-1".into(),
        tool_name: "deploy_preview".into(),
        args: json!({ "env": "staging" }),
        args_sha256: canonical_json_sha256(&json!({ "env": "staging" })),
        recorded_door: DoorClass::TwoWay,
        recorded_replay: ToolReplaySafety::Unsafe,
        client_op_id: None,
        fencing_token: 1,
    };
    let guard = session
        .begin_tool_intents(1, vec![intent], CancellationToken::new())
        .await
        .unwrap();
    side_effects.fetch_add(1, Ordering::SeqCst);
    guard.stop();
    drop(session);

    // Advance past lease TTL (30s) so WORKER_B steals expired lease:turn:<id>.
    clock.fetch_add(35_000, Ordering::SeqCst);
    let journal_b = StoreTurnJournal::new(store.clone(), WORKER_B, "boot_b_2");
    let mut reg = BTreeMap::new();
    reg.insert("deploy_preview".into(), (DoorClass::TwoWay, ToolReplaySafety::Unsafe));
    reg.insert("read_status".into(), (DoorClass::Read, ToolReplaySafety::Safe));

    let dec = reconstruct_and_resume(&journal_b, turn_id, &reg, RecoveryPollConfig::default())
        .await
        .expect("reconstruct_and_resume");
    match dec {
        RecoveryDecision::Resume {
            lease,
            checkpoint,
            replay_tools,
            synthesized_results,
        } => {
            assert_eq!(lease.fencing_token, 2);
            assert_eq!(checkpoint.crash_restarts, 1);
            assert!(replay_tools.is_empty(), "unsafe tool must never auto-replay");
            assert_eq!(synthesized_results.len(), 1);
            let err = synthesized_results[0].output.as_ref().unwrap_err();
            assert!(err.contains(E_EXECUTION_UNKNOWN), "got {err}");
        }
        other => panic!("unexpected recovery decision: {other:?}"),
    }
    assert_eq!(side_effects.load(Ordering::SeqCst), 1);

    // Stale WORKER_A with fencing_token=1 cannot commit after WORKER_B stole the lease.
    let stale_lease = TurnLeaseHandle {
        turn_id: turn_id.into(),
        lease_id: turn_lease_node_id(turn_id).unwrap(),
        fencing_token: 1,
        ttl_ms: 30_000,
        expires_at_ms: 1_700_000_030_000,
    };
    let stale_cp = journal_a.load_checkpoint(turn_id).await.unwrap().unwrap();
    let stale_err = journal_a.commit_phase(&stale_lease, &stale_cp).await.unwrap_err();
    assert!(matches!(stale_err, TurnLeaseError::LeaseLost(_)), "{stale_err:?}");

    // Dual-check: recorded_replay=Safe downgraded to current_replay=Unsafe blocks replay!
    let turn_down = "turn-store-downgrade";
    let s_down = Arc::new(
        DurableTurnSession::start(journal_a.clone(), turn_down)
            .await
            .unwrap(),
    );
    let safe_intent = ActiveToolIntent {
        tool_call_id: "tc-down".into(),
        tool_name: "read_status".into(),
        args: json!({}),
        args_sha256: canonical_json_sha256(&json!({})),
        recorded_door: DoorClass::TwoWay,
        recorded_replay: ToolReplaySafety::Safe,
        client_op_id: None,
        fencing_token: 1,
    };
    s_down
        .begin_tool_intents(1, vec![safe_intent], CancellationToken::new())
        .await
        .unwrap()
        .stop();
    drop(s_down);

    clock.fetch_add(35_000, Ordering::SeqCst);
    let mut down_reg = BTreeMap::new();
    down_reg.insert("read_status".into(), (DoorClass::TwoWay, ToolReplaySafety::Unsafe));
    match reconstruct_and_resume(&journal_b, turn_down, &down_reg, RecoveryPollConfig::default())
        .await
        .unwrap()
    {
        RecoveryDecision::Resume { replay_tools, synthesized_results, .. } => {
            assert!(replay_tools.is_empty());
            assert!(synthesized_results[0]
                .output
                .as_ref()
                .unwrap_err()
                .contains(E_EXECUTION_UNKNOWN));
        }
        other => panic!("expected Resume with E_EXECUTION_UNKNOWN, got {other:?}"),
    }
}

#[tokio::test]
async fn store_turn_journal_op_dedupe_committed_pending_rejected_unknown() {
    let (store, clock) = durable_turn_store_with_clock(1_700_000_000_000);
    let caller = Caller::raw(WORKER_A);
    let mut reg = BTreeMap::new();
    reg.insert("idemp_two_way".into(), (DoorClass::TwoWay, ToolReplaySafety::Safe));

    // 1. Committed op_dedupe -> returns cached outcome without replay.
    let op_committed = "turnop-committed-1";
    let h1 = sha256_hex_json(&json!({ "op": 1 }));
    store
        .reserve_op(&caller, op_committed, "boot_op_1", &h1)
        .unwrap();
    store
        .complete_op(
            &caller,
            op_committed,
            "boot_op_1",
            OpCompletion::Committed {
                seq: Some(10),
                outcome: json!("cached-store-result"),
            },
        )
        .unwrap();

    // 2. Rejected op_dedupe -> returns stored rejection without replay.
    let op_rejected = "turnop-rejected-1";
    let h2 = sha256_hex_json(&json!({ "op": 2 }));
    store
        .reserve_op(&caller, op_rejected, "boot_op_1", &h2)
        .unwrap();
    store
        .complete_op(
            &caller,
            op_rejected,
            "boot_op_1",
            OpCompletion::Rejected {
                error: "rejected-by-store".into(),
                outcome: None,
            },
        )
        .unwrap();

    // 3. Unknown op_dedupe -> surfaces E_EXECUTION_UNKNOWN without replay.
    let op_unknown = "turnop-unknown-1";
    let h3 = sha256_hex_json(&json!({ "op": 3 }));
    store
        .reserve_op(&caller, op_unknown, "boot_op_1", &h3)
        .unwrap();
    store
        .fail_op_unknown(&caller, op_unknown, "boot_op_1")
        .unwrap();

    // 4. Pending op_dedupe (same boot still in flight within op lease) -> polls & fails cleanly.
    let op_pending = "turnop-pending-1";
    let h4 = sha256_hex_json(&json!({ "op": 4 }));
    store
        .reserve_op(&caller, op_pending, "boot_op_same", &h4)
        .unwrap();

    for (suffix, op_id, boot, expect_ok, expect_str) in [
        ("committed", op_committed, "boot_op_2", true, "cached-store-result"),
        ("rejected", op_rejected, "boot_op_2", false, "rejected-by-store"),
        ("unknown", op_unknown, "boot_op_2", false, E_EXECUTION_UNKNOWN),
        ("pending", op_pending, "boot_op_same", false, E_EXECUTION_UNKNOWN),
    ] {
        let tid = format!("turn-store-op-{suffix}");
        let j1 = Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "boot_op_1"));
        let s = Arc::new(DurableTurnSession::start(j1, &tid).await.unwrap());
        let intent = ActiveToolIntent {
            tool_call_id: format!("tc-{suffix}"),
            tool_name: "idemp_two_way".into(),
            args: json!({ "client_op_id": op_id }),
            args_sha256: "h".into(),
            recorded_door: DoorClass::TwoWay,
            recorded_replay: ToolReplaySafety::Safe,
            client_op_id: Some(op_id.into()),
            fencing_token: 1,
        };
        s.begin_tool_intents(1, vec![intent], CancellationToken::new())
            .await
            .unwrap()
            .stop();
        drop(s);

        clock.fetch_add(35_000, Ordering::SeqCst);
        let j2 = StoreTurnJournal::new(store.clone(), WORKER_A, boot);
        assert!(matches!(
            j2.probe_op(op_id).await.unwrap(),
            OpDedupeProbe::Committed { .. }
                | OpDedupeProbe::Rejected { .. }
                | OpDedupeProbe::Unknown
                | OpDedupeProbe::Pending
        ));
        let poll = RecoveryPollConfig {
            pending_attempts: 1,
            pending_interval: Duration::from_millis(1),
        };
        match reconstruct_and_resume(&j2, &tid, &reg, poll).await.unwrap() {
            RecoveryDecision::Resume {
                replay_tools,
                synthesized_results,
                ..
            } => {
                assert!(replay_tools.is_empty(), "{suffix} must not replay");
                assert_eq!(synthesized_results.len(), 1);
                if expect_ok {
                    assert_eq!(synthesized_results[0].output.as_deref(), Ok(expect_str));
                } else {
                    let err = synthesized_results[0].output.as_ref().unwrap_err();
                    assert!(err.contains(expect_str), "{suffix}: {err}");
                }
            }
            other => panic!("unexpected {suffix}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn store_turn_journal_clean_hibernate_does_not_trip_crash_limit_and_4_crashes_stall() {
    let (store, clock) = durable_turn_store_with_clock(1_700_000_000_000);
    let reg = BTreeMap::new();
    let clean_tid = "turn-store-hib-10";
    let mut session = DurableTurnSession::start(
        Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "hib-boot-0")),
        clean_tid,
    )
    .await
    .unwrap();

    for cycle in 1..=10u64 {
        let key = format!("hib-key-{cycle}");
        let res = session
            .park_turn(cycle, "awaiting human", std::slice::from_ref(&key), None)
            .await
            .unwrap();
        assert!(matches!(res, ParkReleaseOutcome::ParkedReleased));

        // Verify lease:turn:<id> was released IN PLACE (never DeleteNode) and clean_shutdown=true.
        let lease_node = store
            .node_get(&turn_lease_node_id(clean_tid).unwrap())
            .unwrap()
            .expect("lease node retained in place");
        assert!(!lease_node.deleted);
        assert_eq!(lease_node.body["expires_at_ms"], json!(0));
        assert_eq!(lease_node.body["holder_boot_id"], json!(""));

        let j_wake = Arc::new(StoreTurnJournal::new(
            store.clone(),
            WORKER_A,
            format!("hib-boot-{cycle}"),
        ));
        j_wake
            .emit_signal(
                clean_tid,
                &key,
                TurnSignalKind::ToolAccessResolved,
                json!({ "cycle": cycle }),
                Some(cycle),
                None,
            )
            .await
            .unwrap();
        match reconstruct_and_resume(&*j_wake, clean_tid, &reg, RecoveryPollConfig::default())
            .await
            .unwrap()
        {
            RecoveryDecision::ResumedFromPark {
                lease, checkpoint, ..
            } => {
                assert_eq!(checkpoint.crash_restarts, 0);
                session = DurableTurnSession::from_acquired(j_wake, lease, checkpoint);
            }
            other => panic!("expected ResumedFromPark at cycle {cycle}, got {other:?}"),
        }
    }
    session
        .finish_terminal(10, TurnPhase::Done, None)
        .await
        .unwrap();
    let final_cp = StoreTurnJournal::new(store.clone(), WORKER_A, "hib-read")
        .load_checkpoint(clean_tid)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_cp.phase, TurnPhase::Done);
    assert_eq!(final_cp.crash_restarts, 0);
    let completed_lease = store
        .node_get(&turn_lease_node_id(clean_tid).unwrap())
        .unwrap()
        .unwrap();
    assert!(completed_lease.has_tag("status:completed"));

    // 4 consecutive SIGKILL crashes trip MAX_TURN_CRASH_RESTARTS=3 and emit attention:stalled InboxNode.
    let crash_tid = "turn-store-4-crashes";
    let s_crash = DurableTurnSession::start(
        Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "c-boot-0")),
        crash_tid,
    )
    .await
    .unwrap();
    s_crash.commit_model_calling(1, None).await.unwrap();
    drop(s_crash);

    for crash_num in 1..=4u32 {
        clock.fetch_add(35_000, Ordering::SeqCst);
        let j = StoreTurnJournal::new(store.clone(), WORKER_A, format!("c-boot-{crash_num}"));
        let dec = reconstruct_and_resume(&j, crash_tid, &reg, RecoveryPollConfig::default())
            .await
            .unwrap();
        if crash_num <= 3 {
            assert!(matches!(
                dec,
                RecoveryDecision::Resume { ref checkpoint, .. } if checkpoint.crash_restarts == crash_num
            ));
        } else {
            match dec {
                RecoveryDecision::Stalled {
                    checkpoint,
                    inbox_node_id,
                } => {
                    assert_eq!(checkpoint.phase, TurnPhase::Failed);
                    assert_eq!(checkpoint.crash_restarts, 4);
                    let iid = inbox_node_id.expect("stalled inbox node id");
                    let inbox_node = store.node_get(&iid).unwrap().expect("stalled InboxNode");
                    assert!(inbox_node.has_tag("inbox"));
                    assert!(inbox_node.has_tag("status:pending"));
                    assert!(inbox_node.has_tag("attention:stalled"));
                    assert_eq!(inbox_node.body["attention_reason"], json!("stalled"));
                }
                other => panic!("expected Stalled on crash 4, got {other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn store_turn_journal_early_and_concurrent_signal_never_lost_on_park_release() {
    let (store, _) = durable_turn_store_with_clock(1_700_000_000_000);
    let journal = Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "boot_sig_1"));
    let turn_id = "turn-sig-race";
    let session = DurableTurnSession::start(journal.clone(), turn_id)
        .await
        .unwrap();

    // Emit signal BEFORE park_turn enters Parked/release: park_turn consumes it & keeps lease!
    journal
        .emit_signal(
            turn_id,
            "sig-early",
            TurnSignalKind::ToolAccessResolved,
            json!({ "granted": true }),
            Some(42),
            None,
        )
        .await
        .unwrap();
    let res = session
        .park_turn(1, "waiting", &["sig-early".to_string()], None)
        .await
        .unwrap();
    assert!(matches!(res, ParkReleaseOutcome::SignalArrived(ref v) if v.len() == 1));
    let cp = journal.load_checkpoint(turn_id).await.unwrap().unwrap();
    assert_eq!(cp.phase, TurnPhase::Resuming);
    let sig_node = store
        .node_get(&turn_signal_node_id(turn_id, "sig-early").unwrap())
        .unwrap()
        .unwrap();
    assert!(sig_node.has_tag("status:consumed"));

    // Directly test atomic Precondition::NodeVersion { id: sig:<turn>:<key>, expected: 0 }
    // on lease release when a signal is written right before release commit:
    let turn_id_2 = "turn-sig-atomic-pre";
    let session2 = DurableTurnSession::start(journal.clone(), turn_id_2)
        .await
        .unwrap();
    session2.commit_model_calling(1, None).await.unwrap();
    let lease2 = session2.ensure_lease().await.unwrap();
    let cp2 = session2.snapshot_checkpoint().await;
    journal
        .emit_signal(
            turn_id_2,
            "sig-race",
            TurnSignalKind::ApprovalResolved,
            json!({ "approved": true }),
            Some(43),
            None,
        )
        .await
        .unwrap();
    let outcome = journal
        .release_park(&lease2, &cp2, &["sig-race".to_string()])
        .await
        .unwrap();
    assert!(matches!(outcome, ParkReleaseOutcome::SignalArrived(ref v) if v.len() == 1));
    // Lease MUST still be held (expires_at_ms > 0, holder_boot_id non-empty)!
    let lease_node = store
        .node_get(&turn_lease_node_id(turn_id_2).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(lease_node.body["holder_boot_id"], json!("boot_sig_1"));
    assert!(lease_node.body["expires_at_ms"].as_i64().unwrap() > 0);
    // And checkpoint node ID follows turn_checkpoint:<turn_id>
    assert!(store
        .node_get(&turn_checkpoint_node_id(turn_id_2).unwrap())
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn one_way_quorum_requires_m_distinct_verified_human_events() {
    let store = strict_command_store();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = DefaultCommandHandlerRegistry::new();
    reg.register(Arc::new(CountingHandler {
        op: "test.one_way_quorum",
        min_door: DoorClass::OneWay,
        delay: Duration::ZERO,
        payload: json!({ "ok": true }),
        calls: Arc::clone(&calls),
    }))
    .unwrap();

    let mut cfg = CommandExecutorConfig::new("primary", "worker-a", WORKER_A, Some("worker".into()), "boot_quorum");
    cfg.lease_ttl_ms = 5_000;
    let exec = CommandExecutor::new(cfg, Arc::new(StoreCommandLeaseBackend::new(store.clone(), WORKER_A)), Arc::new(reg));

    // Commit a one_way command referencing approval:q1 with required_approvals = 2.
    let mut spec = AgentCommandSpec::new(
        "cmd:quorum-1",
        Handle::Agent("worker-a".into()),
        "test.one_way_quorum",
        DoorClass::OneWay,
    );
    spec.approval = Some(OneWayApproval {
        approval_ref: "approval:q1".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });

    // Only Alice approves, but claims Alice + Bob in `approvals` without Bob's StoreEvent -> MUST FAIL!
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("approval:q1".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: ALICE.into(),
                body: json!({
                    "command_id": "cmd:quorum-1",
                    "op": "test.one_way_quorum",
                    "required_approvals": 2,
                    "approvals": [ALICE, "human:bob"]
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    commit_command(&store, ALICE, spec);

    let stop = CancellationToken::new();
    let out1 = exec.process_command("cmd:quorum-1", &stop).await.unwrap();
    assert!(
        matches!(out1, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "forged second approver without StoreEvent must fail: {out1:?}"
    );

    // Now have Bob and Alice both commit server-stamped NodePut events on approval:q2 and run cmd:quorum-2!
    store.seed_owner(ALICE).unwrap();
    store.seed_owner("human:bob").unwrap();
    store
        .backend()
        .commit_with_meta(
            "human:bob",
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("approval:q2".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: "human:bob".into(),
                body: json!({
                    "command_id": "cmd:quorum-2",
                    "op": "test.one_way_quorum",
                    "required_approvals": 2,
                    "approvals": ["human:bob"]
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("approval:q2".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: ALICE.into(),
                body: json!({
                    "command_id": "cmd:quorum-2",
                    "op": "test.one_way_quorum",
                    "required_approvals": 2,
                    "approvals": ["human:bob", ALICE]
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let mut spec2 = AgentCommandSpec::new(
        "cmd:quorum-2",
        Handle::Agent("worker-a".into()),
        "test.one_way_quorum",
        DoorClass::OneWay,
    );
    spec2.approval = Some(OneWayApproval {
        approval_ref: "approval:q2".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });
    commit_command(&store, ALICE, spec2);
    let out2 = exec.process_command("cmd:quorum-2", &stop).await.unwrap();
    assert!(matches!(out2, CommandProcessOutcome::Executed { .. }), "2/2 verified quorum must succeed: {out2:?}");
}

#[test]
fn core_state_command_single_type_parity() {
    use std::any::TypeId;

    assert_eq!(
        TypeId::of::<AgentCommandStatus>(),
        TypeId::of::<impromptu_core::state::AgentCommandStatus>()
    );
    assert_eq!(
        TypeId::of::<AgentCommandError>(),
        TypeId::of::<impromptu_core::state::AgentCommandError>()
    );
    assert_eq!(
        TypeId::of::<impromptu_agents::AgentCommandResult>(),
        TypeId::of::<impromptu_core::state::AgentCommandResult>()
    );
    assert_eq!(
        TypeId::of::<OneWayApproval>(),
        TypeId::of::<impromptu_core::state::OneWayApproval>()
    );
    assert_eq!(
        TypeId::of::<impromptu_agents::AgentCommandBody>(),
        TypeId::of::<impromptu_core::state::AgentCommandBody>()
    );
    assert_eq!(
        TypeId::of::<impromptu_agents::CommandLeaseInfo>(),
        TypeId::of::<impromptu_core::state::CommandLeaseInfo>()
    );
    assert_eq!(
        TypeId::of::<CommandLeaseOutcome>(),
        TypeId::of::<impromptu_core::state::CommandLeaseOutcome>()
    );
    assert_eq!(
        TypeId::of::<AgentCommandNode>(),
        TypeId::of::<impromptu_core::state::AgentCommandNode>()
    );
    assert_eq!(
        TypeId::of::<AgentCommandSpec>(),
        TypeId::of::<impromptu_core::state::AgentCommandSpec>()
    );
    assert_eq!(
        TypeId::of::<CommandContext>(),
        TypeId::of::<impromptu_core::state::CommandContext>()
    );
    assert_eq!(
        TypeId::of::<AfterCommitContext>(),
        TypeId::of::<impromptu_core::state::AfterCommitContext>()
    );
    assert_eq!(
        TypeId::of::<DefaultCommandHandlerRegistry>(),
        TypeId::of::<impromptu_core::state::DefaultCommandHandlerRegistry>()
    );
    assert_eq!(
        TypeId::of::<AfterCommitRegistry>(),
        TypeId::of::<impromptu_core::state::AfterCommitRegistry>()
    );
    assert_eq!(
        TypeId::of::<impromptu_agents::AgentPingHandler>(),
        TypeId::of::<impromptu_core::state::AgentPingHandler>()
    );
    assert_eq!(
        TypeId::of::<dyn CommandHandler>(),
        TypeId::of::<dyn impromptu_core::state::CommandHandler>()
    );
    assert_eq!(
        TypeId::of::<dyn CommandHandlerRegistry>(),
        TypeId::of::<dyn impromptu_core::state::CommandHandlerRegistry>()
    );
    assert_eq!(
        TypeId::of::<dyn CommandLeaseBackend>(),
        TypeId::of::<dyn impromptu_core::state::CommandLeaseBackend>()
    );
    assert_eq!(
        TypeId::of::<dyn AfterCommitHandler>(),
        TypeId::of::<dyn impromptu_core::state::AfterCommitHandler>()
    );
    assert_eq!(
        TypeId::of::<impromptu_store::command_loop::CommandContext>(),
        TypeId::of::<impromptu_core::state::CommandContext>()
    );
    assert_eq!(
        TypeId::of::<CommandExecutor>(),
        TypeId::of::<impromptu_store::CommandExecutor>()
    );
    assert_eq!(
        TypeId::of::<StoreCommandLeaseBackend>(),
        TypeId::of::<impromptu_store::StoreCommandLeaseBackend>()
    );
    assert_eq!(
        impromptu_agents::format_agent_command_id("abc-1").unwrap(),
        impromptu_core::state::format_agent_command_id("abc-1").unwrap()
    );
    assert_eq!(
        impromptu_agents::validate_command_id("cmd:abc-1").unwrap(),
        impromptu_core::state::validate_command_id("cmd:abc-1").unwrap()
    );
    assert_eq!(
        impromptu_agents::command_lease_key("cmd:abc-1").unwrap(),
        impromptu_core::state::command_lease_key("cmd:abc-1").unwrap()
    );
}

mod approval_hardening_helpers {
    use super::*;
    use impromptu_store::verify_one_way_approval;
    use impromptu_store::policy::{
        approval_vote_node_id, ApprovalVerdict, ApprovalVoteBody, POLICY_RBAC, STORE_META_NODE_ID,
    };
    use impromptu_store::{
        ColSpec, ColType, CommitError, CommitResult, EventQuery, FilterOp, Node, OpReserveResult,
        OpStatusRecord, RowData, SqlVal, StoreBackend, StoreRead, StoreReadResult,
        StoreSubscription, TableQuery, TableSchema, TableSpec, STORE_PRINCIPAL,
    };

    pub const OP: &str = "test.one_way_harden";
    pub const BOB: &str = "human:bob";
    pub const CAROL: &str = "human:carol";

    pub fn members_spec() -> TableSpec {
        TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: Vec::new(),
            versioned: true,
        }
    }

    pub fn make_row(
        principal: Option<SqlVal>,
        role: Option<SqlVal>,
        status: Option<SqlVal>,
    ) -> RowData {
        let mut columns = BTreeMap::new();
        if let Some(v) = principal {
            columns.insert("principal".into(), v);
        }
        if let Some(v) = role {
            columns.insert("role".into(), v);
        }
        if let Some(v) = status {
            columns.insert("status".into(), v);
        }
        RowData {
            columns,
            version: Some(1),
            updated_at: Some(1_000),
        }
    }

    pub fn text_row(principal: &str, role: &str, status: &str) -> RowData {
        make_row(
            Some(SqlVal::Text(principal.into())),
            Some(SqlVal::Text(role.into())),
            Some(SqlVal::Text(status.into())),
        )
    }

    pub fn raw_node(id: &str, tags: &[&str], deleted: bool) -> Node {
        Node {
            id: id.into(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1_000,
            deleted,
        }
    }

    pub fn set_multi_user_meta(store: &Store) {
        put_node(store, STORE_PRINCIPAL, STORE_META_NODE_ID, &["meta"], json!({ "tenancy": "multi_user" }));
    }

    pub fn put_node(store: &Store, caller: &str, id: &str, tags: &[&str], body: Value) {
        store
            .backend()
            .commit_with_meta(
                caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: caller.into(),
                    body,
                }],
                &CommitMeta::default(),
            )
            .expect("put node");
    }

    pub fn put_rbac(store: &Store, body: Value) {
        put_node(store, STORE_PRINCIPAL, POLICY_RBAC, &["policy"], body);
    }

    pub fn seed_members(store: &Store, rows: &[(&str, &str, &str)]) {
        store.ensure_table_spec(&members_spec()).expect("ensure store_members");
        if rows.is_empty() {
            return;
        }
        let ops: Vec<CommitOp> = rows
            .iter()
            .map(|(p, r, s)| CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text((*p).into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text((*p).into())),
                    ("role".into(), SqlVal::Text((*r).into())),
                    ("status".into(), SqlVal::Text((*s).into())),
                ]),
                actor: STORE_PRINCIPAL.into(),
                silent: true,
            })
            .collect();
        store
            .backend()
            .commit_with_meta(STORE_PRINCIPAL, &[], &ops, &CommitMeta::default())
            .expect("seed store_members");
    }

    pub fn commit_one_way(
        store: &Store,
        cmd_id: &str,
        owner: &str,
        approval_ref: &str,
        approved_by: &str,
    ) -> AgentCommandNode {
        let mut spec = AgentCommandSpec::new(
            cmd_id,
            Handle::Agent("worker-a".into()),
            OP,
            DoorClass::OneWay,
        );
        spec.params = json!({ "target": cmd_id });
        spec.approval = Some(OneWayApproval {
            approval_ref: approval_ref.into(),
            approved_by: approved_by.into(),
            approved_at_ms: Some(store.now_ms()),
        });
        commit_command(store, owner, spec);
        read_command(store, cmd_id)
    }

    pub fn commit_vote(
        store: &Store,
        approval_id: &str,
        voter: &str,
        cmd: &AgentCommandNode,
        verdict: ApprovalVerdict,
    ) {
        let vote_id = approval_vote_node_id(approval_id, voter);
        let body = ApprovalVoteBody {
            approval_id: approval_id.into(),
            voter: voter.into(),
            verdict,
            op: cmd.op.clone(),
            params_sha256: sha256_hex_json(&cmd.params),
            voted_at_ms: store.now_ms(),
        };
        store
            .backend()
            .commit_with_meta(
                voter,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(vote_id),
                        tags: vec!["approval_vote".into(), verdict.tag_str().into()],
                        owner: voter.into(),
                        body: serde_json::to_value(body).expect("serialize vote"),
                    },
                    CommitOp::PutEdge {
                        actor: voter.into(),
                        src: voter.into(),
                        dst: Handle::Node(approval_id.into()),
                        kind: Some(verdict.edge_kind().into()),
                    },
                ],
                &CommitMeta::default(),
            )
            .expect("commit vote");
    }

    pub fn assert_denied(store: &Store, cmd: &AgentCommandNode, label: &str) -> String {
        let err = verify_one_way_approval(store, cmd, store.now_ms())
            .expect_err(&format!("{label}: expected E_APPROVAL_REQUIRED"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{label}: wrong code: {err:?}");
        err.message
    }

    pub fn assert_allowed(store: &Store, cmd: &AgentCommandNode, label: &str) {
        verify_one_way_approval(store, cmd, store.now_ms())
            .unwrap_or_else(|e| panic!("{label}: expected Ok, got {e:?}"));
    }

    pub fn make_one_way_exec(store: &Store, boot_id: &str) -> (CommandExecutor, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut reg = DefaultCommandHandlerRegistry::new();
        reg.register(Arc::new(CountingHandler {
            op: OP,
            min_door: DoorClass::OneWay,
            delay: Duration::ZERO,
            payload: json!({ "ok": true }),
            calls: Arc::clone(&calls),
        }))
        .unwrap();
        let exec = make_executor(store, "worker-a", WORKER_A, Some("worker"), boot_id, Arc::new(reg));
        (exec, calls)
    }

    pub enum MembersOverride {
        Passthrough,
        FailTryRead(String),
        Rows(Vec<RowData>),
        ScriptedPages {
            pages: Vec<Option<StoreReadResult>>,
            get_rows: Vec<RowData>,
        },
        InfinitePages {
            owner: String,
        },
    }

    pub struct ScriptedEventPages {
        pub pages: Vec<Vec<StoreEvent>>,
        pub repeat_last: bool,
        next_idx: usize,
    }

    type NodeReadSeq = Vec<Result<Option<Node>, String>>;

    pub struct OverrideBackend {
        inner: Arc<dyn StoreBackend>,
        pub node_overrides: Mutex<BTreeMap<String, Option<Node>>>,
        pub node_sequences: Mutex<BTreeMap<String, NodeReadSeq>>,
        pub members: Mutex<MembersOverride>,
        pub event_overrides: Mutex<BTreeMap<String, ScriptedEventPages>>,
        pub event_queries: Mutex<Vec<EventQuery>>,
        pub node_reads: Mutex<BTreeMap<String, usize>>,
        pub try_read_gets: AtomicUsize,
        pub try_read_queries: Mutex<Vec<TableQuery>>,
        pub raw_member_reads: AtomicUsize,
        pub ddl_calls: AtomicUsize,
        page_idx: AtomicUsize,
    }

    impl OverrideBackend {
        pub fn wrap(store: &Store) -> (Arc<Self>, Store) {
            let backend = Arc::new(Self {
                inner: Arc::clone(store.backend()),
                node_overrides: Mutex::new(BTreeMap::new()),
                node_sequences: Mutex::new(BTreeMap::new()),
                members: Mutex::new(MembersOverride::Passthrough),
                event_overrides: Mutex::new(BTreeMap::new()),
                event_queries: Mutex::new(Vec::new()),
                node_reads: Mutex::new(BTreeMap::new()),
                try_read_gets: AtomicUsize::new(0),
                try_read_queries: Mutex::new(Vec::new()),
                raw_member_reads: AtomicUsize::new(0),
                ddl_calls: AtomicUsize::new(0),
                page_idx: AtomicUsize::new(0),
            });
            let dyn_be: Arc<dyn StoreBackend> = Arc::clone(&backend) as Arc<dyn StoreBackend>;
            (backend, Store::from_backend(dyn_be))
        }

        pub fn reset_counts(&self) {
            self.node_reads.lock().unwrap().clear();
            self.event_queries.lock().unwrap().clear();
            self.try_read_gets.store(0, Ordering::SeqCst);
            self.try_read_queries.lock().unwrap().clear();
            self.raw_member_reads.store(0, Ordering::SeqCst);
            self.ddl_calls.store(0, Ordering::SeqCst);
            self.page_idx.store(0, Ordering::SeqCst);
        }

        pub fn node_read_count(&self, id: &str) -> usize {
            self.node_reads.lock().unwrap().get(id).copied().unwrap_or(0)
        }

        pub fn set_node(&self, id: &str, node: Option<Node>) {
            self.node_overrides.lock().unwrap().insert(id.into(), node);
        }

        pub fn set_node_sequence(&self, id: &str, seq: Vec<Result<Option<Node>, String>>) {
            self.node_sequences.lock().unwrap().insert(id.into(), seq);
        }

        pub fn clear_nodes(&self) {
            self.node_overrides.lock().unwrap().clear();
            self.node_sequences.lock().unwrap().clear();
        }

        pub fn set_members(&self, mode: MembersOverride) {
            *self.members.lock().unwrap() = mode;
            self.page_idx.store(0, Ordering::SeqCst);
        }

        pub fn set_event_pages(
            &self,
            target: &str,
            pages: Vec<Vec<StoreEvent>>,
            repeat_last: bool,
        ) {
            self.event_overrides.lock().unwrap().insert(
                target.into(),
                ScriptedEventPages { pages, repeat_last, next_idx: 0 },
            );
        }

        pub fn clear_events(&self) {
            self.event_overrides.lock().unwrap().clear();
        }

        pub fn event_queries_for(&self, target: &str) -> Vec<EventQuery> {
            self.event_queries
                .lock()
                .unwrap()
                .iter()
                .filter(|q| {
                    q.any_of
                        .first()
                        .and_then(|f| f.targets.first())
                        .is_some_and(|t| t == target)
                })
                .cloned()
                .collect()
        }

        fn find_row(rows: &[RowData], pk: &SqlVal) -> Option<RowData> {
            rows.iter()
                .find(|r| r.columns.get("principal") == Some(pk))
                .cloned()
        }

        fn query_rows(rows: &[RowData], query: &TableQuery) -> Vec<RowData> {
            let lim = query.limit.unwrap_or(500);
            let gt = query.filters.iter().find_map(|f| match &f.op {
                FilterOp::Gt(SqlVal::Text(s)) if f.column == "principal" => Some(s.as_str()),
                _ => None,
            });
            rows.iter()
                .filter(|r| match gt {
                    None => true,
                    Some(cur) => matches!(r.columns.get("principal"), Some(SqlVal::Text(p)) if p.as_str() > cur),
                })
                .take(lim)
                .cloned()
                .collect()
        }
    }

    impl StoreBackend for OverrideBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.ddl_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.ddl_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table_spec(spec)
        }

        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(preconditions, ops)
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            preconditions: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, preconditions, ops, meta)
        }

        fn reserve_op(
            &self,
            caller: &str,
            client_op_id: &str,
            boot_id: &str,
            request_hash: &str,
        ) -> Result<OpReserveResult, CommitError> {
            self.inner.reserve_op(caller, client_op_id, boot_id, request_hash)
        }

        fn renew_op(
            &self,
            caller: &str,
            client_op_id: &str,
            boot_id: &str,
        ) -> Result<OpStatusRecord, CommitError> {
            self.inner.renew_op(caller, client_op_id, boot_id)
        }

        fn complete_op(
            &self,
            caller: &str,
            client_op_id: &str,
            boot_id: &str,
            completion: OpCompletion,
        ) -> Result<OpStatusRecord, CommitError> {
            self.inner.complete_op(caller, client_op_id, boot_id, completion)
        }

        fn fail_op_unknown(
            &self,
            caller: &str,
            client_op_id: &str,
            boot_id: &str,
        ) -> Result<Option<OpStatusRecord>, CommitError> {
            self.inner.fail_op_unknown(caller, client_op_id, boot_id)
        }

        fn op_status(
            &self,
            caller: &str,
            client_op_id: &str,
            current_boot_id: &str,
        ) -> Result<Option<OpStatusRecord>, String> {
            self.inner.op_status(caller, client_op_id, current_boot_id)
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = req {
                *self.node_reads.lock().unwrap().entry(id.clone()).or_insert(0) += 1;
                if let Some(seq) = self.node_sequences.lock().unwrap().get_mut(id) {
                    if !seq.is_empty() {
                        return seq.remove(0).map(StoreReadResult::Node);
                    }
                }
                if let Some(ov) = self.node_overrides.lock().unwrap().get(id) {
                    return Ok(StoreReadResult::Node(ov.clone()));
                }
            }
            if let StoreRead::EventsQuery { ref query } = req {
                self.event_queries.lock().unwrap().push(query.clone());
                if let Some(target) = query.any_of.first().and_then(|f| f.targets.first()) {
                    let mut overrides = self.event_overrides.lock().unwrap();
                    if let Some(script) = overrides.get_mut(target) {
                        let idx = script.next_idx;
                        script.next_idx += 1;
                        let batch = script
                            .pages
                            .get(idx)
                            .or_else(|| script.repeat_last.then(|| script.pages.last()).flatten())
                            .cloned()
                            .unwrap_or_default();
                        return Ok(StoreReadResult::Events(batch));
                    }
                }
            }
            match &req {
                StoreRead::TableGet { table, pk } if table == "store_members" => {
                    self.raw_member_reads.fetch_add(1, Ordering::SeqCst);
                    if let MembersOverride::Rows(rows) = &*self.members.lock().unwrap() {
                        return Ok(StoreReadResult::TableRow(Self::find_row(rows, pk)));
                    }
                }
                StoreRead::TableQuery { table, query } if table == "store_members" => {
                    self.raw_member_reads.fetch_add(1, Ordering::SeqCst);
                    if let MembersOverride::Rows(rows) = &*self.members.lock().unwrap() {
                        return Ok(StoreReadResult::TableRows(Self::query_rows(rows, query)));
                    }
                }
                _ => {}
            }
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name == "store_members" {
                assert_eq!(spec, &members_spec(), "unexpected store_members TableSpec");
                match &req {
                    StoreRead::TableGet { .. } => {
                        self.try_read_gets.fetch_add(1, Ordering::SeqCst);
                    }
                    StoreRead::TableQuery { query, .. } => {
                        self.try_read_queries.lock().unwrap().push(query.clone());
                    }
                    _ => {}
                }
                let mode = self.members.lock().unwrap();
                match &*mode {
                    MembersOverride::Passthrough => {}
                    MembersOverride::FailTryRead(msg) => return Err(msg.clone()),
                    MembersOverride::Rows(rows) => {
                        return Ok(Some(match &req {
                            StoreRead::TableGet { pk, .. } => {
                                StoreReadResult::TableRow(Self::find_row(rows, pk))
                            }
                            StoreRead::TableQuery { query, .. } => {
                                StoreReadResult::TableRows(Self::query_rows(rows, query))
                            }
                            _ => return Err("unexpected store_members request".into()),
                        }));
                    }
                    MembersOverride::ScriptedPages { pages, get_rows } => {
                        return match &req {
                            StoreRead::TableGet { pk, .. } => {
                                Ok(Some(StoreReadResult::TableRow(Self::find_row(get_rows, pk))))
                            }
                            StoreRead::TableQuery { query, .. } if query.limit != Some(500) => {
                                Ok(Some(StoreReadResult::TableRows(
                                    get_rows.iter().take(1).cloned().collect(),
                                )))
                            }
                            StoreRead::TableQuery { .. } => {
                                let idx = self.page_idx.fetch_add(1, Ordering::SeqCst);
                                Ok(pages
                                    .get(idx)
                                    .cloned()
                                    .unwrap_or(Some(StoreReadResult::TableRows(Vec::new()))))
                            }
                            _ => Err("unexpected store_members request".into()),
                        };
                    }
                    MembersOverride::InfinitePages { owner } => {
                        return match &req {
                            StoreRead::TableGet { pk, .. } => {
                                let row = (pk == &SqlVal::Text(owner.clone()))
                                    .then(|| text_row(owner, "owner", "active"));
                                Ok(Some(StoreReadResult::TableRow(row)))
                            }
                            StoreRead::TableQuery { query, .. } if query.limit != Some(500) => {
                                Ok(Some(StoreReadResult::TableRows(vec![text_row(
                                    owner, "owner", "active",
                                )])))
                            }
                            StoreRead::TableQuery { .. } => {
                                let page = self.page_idx.fetch_add(1, Ordering::SeqCst);
                                let rows = (0..500)
                                    .map(|i| {
                                        if page == 0 && i == 0 {
                                            text_row(owner, "owner", "active")
                                        } else {
                                            text_row(
                                                &format!("human:p{page:02}-{i:03}"),
                                                "member",
                                                "active",
                                            )
                                        }
                                    })
                                    .collect();
                                Ok(Some(StoreReadResult::TableRows(rows)))
                            }
                            _ => Err("unexpected store_members request".into()),
                        };
                    }
                }
            }
            self.inner.try_read_table_spec(spec, req)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }

        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }
}

#[tokio::test]
async fn m2_2a11_inline_one_way_requires_active_owner_and_preserves_single_user() {
    use approval_hardening_helpers::*;

    let stop = CancellationToken::new();

    // 1. Populated store_members, both without and with store:meta.
    // Queue commands before enabling store:meta so default human:owner / human:OWNER commands
    // carry real server-stamped v1 provenance (as if queued before switching to MultiUser).
    for with_meta in [false, true] {
        let store = in_memory_store();
        let denied_actors = [
            "human:admin",
            "human:member",
            "human:guest",
            "human:unlisted",
            "human:susp",
            "human:rev",
            "human:tagrev",
            "human:OWNER",
        ];
        let denied_cmds: Vec<_> = denied_actors
            .into_iter()
            .enumerate()
            .map(|(idx, actor)| {
                let cid = format!("cmd:ec1-m-{with_meta}-{idx}");
                let cmd = commit_one_way(&store, &cid, actor, "inline-confirmed", actor);
                (actor, cid, cmd)
            })
            .collect();
        if with_meta {
            set_multi_user_meta(&store);
        }
        seed_members(
            &store,
            &[
                (ALICE, "owner", "active"),
                ("human:admin", "admin", "active"),
                ("human:member", "member", "active"),
                ("human:guest", "guest", "active"),
                ("human:susp", "owner", "suspended"),
                ("human:rev", "owner", "revoked"),
                ("human:tagrev", "owner", "active"),
                ("human:owner", "owner", "active"),
                ("human:OWNER", "owner", "active"),
            ],
        );
        put_node(&store, impromptu_store::STORE_PRINCIPAL, "human:tagrev", &["human", "role:revoked"], json!({}));

        let (exec, calls) = make_one_way_exec(&store, &format!("boot_ec1_m_{with_meta}"));
        for (actor, cid, cmd) in denied_cmds {
            let msg = assert_denied(&store, &cmd, &format!("members(meta={with_meta}) {actor}"));
            assert!(msg.contains("is revoked or lacks role owner"), "{actor}: {msg}");
            let out = exec.process_command(&cid, &stop).await.unwrap();
            assert!(
                matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
                "members(meta={with_meta}) {actor}: expected E_APPROVAL_REQUIRED, got {out:?}"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let ok_id = format!("cmd:ec1-m-{with_meta}-ok");
        let ok_cmd = commit_one_way(&store, &ok_id, ALICE, "inline-confirmed", ALICE);
        assert_allowed(&store, &ok_cmd, &format!("members(meta={with_meta}) owner"));
        let out = exec.process_command(&ok_id, &stop).await.unwrap();
        assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    // 2. store:meta-only MultiUser (absent store_members, no policy:rbac).
    let meta_store = in_memory_store();
    let meta_denied: Vec<_> = [
        "human:admin",
        "human:member",
        "human:guest",
        "human:unlisted",
        "human:susp",
        "human:rev",
        "human:owner",
        "human:OWNER",
    ]
    .into_iter()
    .enumerate()
    .map(|(idx, actor)| {
        let cmd = commit_one_way(
            &meta_store,
            &format!("cmd:ec1-meta-{idx}"),
            actor,
            "inline-confirmed",
            actor,
        );
        (actor, cmd)
    })
    .collect();
    set_multi_user_meta(&meta_store);
    for (id, tags) in [
        (ALICE, &["human", "role:owner"][..]),
        ("human:admin", &["human", "role:admin"][..]),
        ("human:member", &["human", "role:member"][..]),
        ("human:guest", &["human", "role:guest"][..]),
        ("human:susp", &["human", "role:owner", "status:suspended"][..]),
        ("human:rev", &["human", "role:owner", "role:revoked"][..]),
        ("human:owner", &["human", "role:owner"][..]),
        ("human:OWNER", &["human", "role:owner"][..]),
    ] {
        put_node(&meta_store, impromptu_store::STORE_PRINCIPAL, id, tags, json!({}));
    }
    for (actor, cmd) in meta_denied {
        let msg = assert_denied(&meta_store, &cmd, &format!("meta-only {actor}"));
        assert!(msg.contains("is revoked or lacks role owner"), "{actor}: {msg}");
    }
    let meta_ok = commit_one_way(&meta_store, "cmd:ec1-meta-ok", ALICE, "inline-confirmed", ALICE);
    assert_allowed(&meta_store, &meta_ok, "meta-only owner");

    // 3. SingleUser parity (absent store_members, no store:meta, no policy:rbac).
    // MemoryBackend filters deleted rows from StoreRead::Node, so inject a tombstone via wrapper.
    let su_base = in_memory_store();
    let (su_ov, su_store) = OverrideBackend::wrap(&su_base);
    let su_alice = commit_one_way(&su_base, "cmd:ec1-su-alice", ALICE, "inline-confirmed", ALICE);
    let su_default = commit_one_way(
        &su_base,
        "cmd:ec1-su-default",
        "human:owner",
        "inline-confirmed",
        "human:owner",
    );
    assert_denied(&su_store, &su_alice, "S=0 unrostered human:alice");
    assert_denied(&su_store, &su_default, "S=0 unrostered human:owner");

    su_ov.set_node(ALICE, Some(raw_node(ALICE, &["human", "role:revoked"], false)));
    assert_denied(&su_store, &su_alice, "SingleUser revoked human:alice");
    su_ov.set_node(ALICE, Some(raw_node(ALICE, &["human", "role:owner"], true)));
    assert_denied(&su_store, &su_alice, "SingleUser deleted human:alice");
}

#[test]
fn m2_2a11_revocation_tags_raw_tags_deleted_and_mixed_case_voters_fail_closed() {
    use approval_hardening_helpers::*;
    use impromptu_store::policy::ApprovalVerdict;

    let bad_states: &[(&str, &[&str], bool)] = &[
        ("role:revoked", &["human", "role:owner", "role:revoked"], false),
        ("disabled", &["human", "role:owner", "disabled"], false),
        ("status:suspended", &["human", "role:owner", "status:suspended"], false),
        ("rbac:denied", &["human", "role:owner", "rbac:denied"], false),
        ("status:revoked", &["human", "role:owner", "status:revoked"], false),
        ("revoked", &["human", "role:owner", "revoked"], false),
        ("status:disabled", &["human", "role:owner", "status:disabled"], false),
        ("raw ROLE:REVOKED", &["human", "role:owner", " ROLE:REVOKED "], false),
        ("raw disabled", &["human", "role:owner", " disabled "], false),
        ("deleted tombstone", &["human", "role:owner"], true),
    ];

    for is_mu in [false, true] {
        for voter in [ALICE, "human:ALICE"] {
            let base = in_memory_store();
            if is_mu {
                set_multi_user_meta(&base);
                seed_members(&base, &[(voter, "owner", "active"), (BOB, "owner", "active")]);
            } else {
                put_node(&base, "store", voter, &["human", "role:owner"], json!({}));
                put_node(&base, "store", BOB, &["human", "role:owner"], json!({}));
            }

            // (a) Inline approval by `voter`.
            let inline_cmd = commit_one_way(&base, "cmd:ec2-inline", voter, "inline-confirmed", voter);

            // (b) Legacy single approval node by `voter`.
            put_node(
                &base,
                voter,
                "approval:ec2-single",
                &["approval", "status:approved"],
                json!({ "command_id": "cmd:ec2-single", "op": OP }),
            );
            let single_cmd =
                commit_one_way(&base, "cmd:ec2-single", WORKER_A, "approval:ec2-single", voter);

            // (c) Legacy req_quorum = 2 where clean `human:bob` is approved_by and `voter` co-votes.
            put_node(
                &base,
                voter,
                "approval:ec2-legacy-q",
                &["approval", "status:approved"],
                json!({
                    "command_id": "cmd:ec2-legacy-q",
                    "op": OP,
                    "required_approvals": 2,
                    "approvals": [voter],
                }),
            );
            put_node(
                &base,
                BOB,
                "approval:ec2-legacy-q",
                &["approval", "status:approved"],
                json!({
                    "command_id": "cmd:ec2-legacy-q",
                    "op": OP,
                    "required_approvals": 2,
                    "approvals": [voter, BOB],
                }),
            );
            let legacy_q_cmd =
                commit_one_way(&base, "cmd:ec2-legacy-q", WORKER_A, "approval:ec2-legacy-q", BOB);

            // (d) Quorum vote node with explicit candidate_approvers.
            put_node(
                &base,
                BOB,
                "approval:ec2-vote",
                &["approval", "status:approved"],
                json!({
                    "command_id": "cmd:ec2-vote",
                    "op": OP,
                    "approval_policy": {
                        "rule": "first",
                        "candidate_approvers": [ALICE, BOB],
                    },
                }),
            );
            let vote_cmd =
                commit_one_way(&base, "cmd:ec2-vote", WORKER_A, "approval:ec2-vote", voter);
            commit_vote(&base, "approval:ec2-vote", voter, &vote_cmd, ApprovalVerdict::Approve);

            let (ov, store) = OverrideBackend::wrap(&base);
            // Positive control when unrevoked.
            for (kind, cmd) in [
                ("inline", &inline_cmd),
                ("legacy-single", &single_cmd),
                ("legacy-quorum", &legacy_q_cmd),
                ("vote-node", &vote_cmd),
            ] {
                assert_allowed(&store, cmd, &format!("mu={is_mu} voter={voter} {kind} clean"));
            }

            // Always place revocation/tombstone on lowercase `human:alice` (so `human:ALICE`
            // exercises the lowercase fallback lookup).
            for (label, tags, deleted) in bad_states {
                ov.clear_nodes();
                ov.set_node(ALICE, Some(raw_node(ALICE, tags, *deleted)));
                for (kind, cmd) in [
                    ("inline", &inline_cmd),
                    ("legacy-single", &single_cmd),
                    ("legacy-quorum", &legacy_q_cmd),
                    ("vote-node", &vote_cmd),
                ] {
                    assert_denied(
                        &store,
                        cmd,
                        &format!("mu={is_mu} voter={voter} {kind} {label}"),
                    );
                }
            }
        }
    }
}

#[test]
fn m2_2a11_dynamic_multi_user_veto_strict_member_rows_and_o1_lookup() {
    use approval_hardening_helpers::*;
    use impromptu_store::policy::{ApprovalVerdict, POLICY_RBAC};
    use impromptu_store::SqlVal;

    // 1. Populated store_members WITHOUT store:meta enforces controller self-approval veto.
    let base = in_memory_store();
    seed_members(&base, &[(ALICE, "owner", "active"), (BOB, "owner", "active")]);
    let alice_agent = "agent:alice--w1";

    put_node(
        &base,
        ALICE,
        "approval:ec3-self",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec3-self", "op": OP }),
    );
    let self_cmd = commit_one_way(&base, "cmd:ec3-self", alice_agent, "approval:ec3-self", ALICE);
    let msg = assert_denied(&base, &self_cmd, "self-approval veto without store:meta");
    assert!(msg.contains("self-approval veto"), "unexpected msg: {msg}");

    put_node(
        &base,
        BOB,
        "approval:ec3-indep",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec3-indep", "op": OP }),
    );
    let indep_cmd = commit_one_way(&base, "cmd:ec3-indep", alice_agent, "approval:ec3-indep", BOB);
    assert_allowed(&base, &indep_cmd, "independent owner bob without store:meta");

    // Legacy quorum co-voter veto without store:meta.
    put_node(
        &base,
        ALICE,
        "approval:ec3-q-self",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec3-q-self", "op": OP, "required_approvals": 2, "approvals": [ALICE] }),
    );
    put_node(
        &base,
        BOB,
        "approval:ec3-q-self",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec3-q-self", "op": OP, "required_approvals": 2, "approvals": [ALICE, BOB] }),
    );
    let q_self_cmd =
        commit_one_way(&base, "cmd:ec3-q-self", alice_agent, "approval:ec3-q-self", BOB);
    let q_msg = assert_denied(&base, &q_self_cmd, "legacy quorum co-voter veto without store:meta");
    assert!(q_msg.contains("self-approval veto"), "unexpected msg: {q_msg}");

    // Quorum vote node veto without store:meta (alice vote excluded; approved_by must be bob).
    put_node(
        &base,
        BOB,
        "approval:ec3-v-self",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:ec3-v-self",
            "op": OP,
            "approval_policy": { "rule": "first" },
        }),
    );
    let v_cmd = commit_one_way(&base, "cmd:ec3-v-self", alice_agent, "approval:ec3-v-self", ALICE);
    commit_vote(&base, "approval:ec3-v-self", ALICE, &v_cmd, ApprovalVerdict::Approve);
    assert_denied(&base, &v_cmd, "quorum vote self-approval veto without store:meta");
    commit_vote(&base, "approval:ec3-v-self", BOB, &v_cmd, ApprovalVerdict::Approve);
    let v_self_after = assert_denied(
        &base,
        &v_cmd,
        "quorum vote naming vetoed controller alice stays denied after bob votes",
    );
    assert!(v_self_after.contains(ALICE), "expected {ALICE} in '{v_self_after}'");

    put_node(
        &base,
        BOB,
        "approval:ec3-v-indep",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:ec3-v-indep",
            "op": OP,
            "approval_policy": { "rule": "first" },
        }),
    );
    let v_bob_cmd =
        commit_one_way(&base, "cmd:ec3-v-indep", alice_agent, "approval:ec3-v-indep", BOB);
    commit_vote(&base, "approval:ec3-v-indep", ALICE, &v_bob_cmd, ApprovalVerdict::Approve);
    let v_bob_before = assert_denied(
        &base,
        &v_bob_cmd,
        "quorum vote naming bob fails while only vetoed alice voted",
    );
    assert!(v_bob_before.contains("0/1"), "expected 0/1 pending, got: {v_bob_before}");
    commit_vote(&base, "approval:ec3-v-indep", BOB, &v_bob_cmd, ApprovalVerdict::Approve);
    assert_allowed(&base, &v_bob_cmd, "quorum vote independent owner bob without store:meta");

    // 2. Strict store_members role/status validation & role mapping (Owner/Admin/Member/Guest).
    let strict_base = in_memory_store();
    put_node(
        &strict_base,
        ALICE,
        "approval:ec3-min-guest",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec3-min-guest", "op": OP, "min_approver_role": "guest" }),
    );
    let min_guest_cmd = commit_one_way(
        &strict_base,
        "cmd:ec3-min-guest",
        WORKER_A,
        "approval:ec3-min-guest",
        ALICE,
    );
    let (ov, strict_store) = OverrideBackend::wrap(&strict_base);
    let bad_rows: Vec<(&str, Option<SqlVal>, Option<SqlVal>, &str)> = vec![
        ("missing status", Some(SqlVal::Text("owner".into())), None, "invalid store_members status"),
        ("null status", Some(SqlVal::Text("owner".into())), Some(SqlVal::Null), "invalid store_members status"),
        ("int status", Some(SqlVal::Text("owner".into())), Some(SqlVal::Int(1)), "invalid store_members status"),
        ("pending status", Some(SqlVal::Text("owner".into())), Some(SqlVal::Text("pending".into())), "invalid store_members status"),
        ("missing role", None, Some(SqlVal::Text("active".into())), "invalid store_members role"),
        ("null role", Some(SqlVal::Null), Some(SqlVal::Text("active".into())), "invalid store_members role"),
        ("int role", Some(SqlVal::Int(1)), Some(SqlVal::Text("active".into())), "invalid store_members role"),
        ("agent role", Some(SqlVal::Text("agent".into())), Some(SqlVal::Text("active".into())), "invalid store_members role"),
        ("bogus role", Some(SqlVal::Text("bogus".into())), Some(SqlVal::Text("active".into())), "invalid store_members role"),
    ];
    for (label, role, status, want_substr) in bad_rows {
        ov.set_members(MembersOverride::Rows(vec![make_row(
            Some(SqlVal::Text(ALICE.into())),
            role,
            status,
        )]));
        let err_msg = assert_denied(&strict_store, &min_guest_cmd, label);
        assert!(
            err_msg.contains(want_substr),
            "{label}: expected '{want_substr}' in '{err_msg}'"
        );
    }

    for (min_role, role, expected_ok) in [
        ("owner", "owner", true),
        ("owner", "admin", false),
        ("admin", "admin", true),
        ("admin", "member", false),
        ("member", "member", true),
        ("guest", "guest", false),
    ] {
        let aid = format!("approval:ec3-map-{min_role}-{role}");
        let cid = format!("cmd:ec3-map-{min_role}-{role}");
        put_node(
            &strict_base,
            ALICE,
            &aid,
            &["approval", "status:approved"],
            json!({ "command_id": cid, "op": OP, "min_approver_role": min_role }),
        );
        let cmd = commit_one_way(&strict_base, &cid, WORKER_A, &aid, ALICE);
        ov.set_members(MembersOverride::Rows(vec![text_row(ALICE, role, "active")]));
        if expected_ok {
            assert_allowed(&strict_store, &cmd, &format!("map {role} >= {min_role}"));
        } else {
            assert_denied(&strict_store, &cmd, &format!("map {role} < {min_role}"));
        }
    }

    // 3. Voter at row > 500 resolves in O(1) via resolve_store_members_caller_auth (0 full scans,
    // 0 raw_table_query reads, 0 policy:rbac reads).
    let big_base = in_memory_store();
    let names: Vec<String> = (0..505).map(|i| format!("human:m-{i:03}")).collect();
    let mut seed: Vec<(&str, &str, &str)> =
        names.iter().map(|n| (n.as_str(), "member", "active")).collect();
    let late_owner = "human:z-owner";
    seed.push((late_owner, "owner", "active"));
    seed_members(&big_base, &seed);
    put_rbac(&big_base, json!({ "not_a_valid_field": true }));
    let inline_late =
        commit_one_way(&big_base, "cmd:ec3-late-inline", late_owner, "inline-confirmed", late_owner);
    put_node(
        &big_base,
        late_owner,
        "approval:ec3-late",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec3-late", "op": OP }),
    );
    let legacy_late =
        commit_one_way(&big_base, "cmd:ec3-late", WORKER_A, "approval:ec3-late", late_owner);
    let (big_ov, big_store) = OverrideBackend::wrap(&big_base);
    for (label, cmd) in [("inline row >500", &inline_late), ("legacy row >500", &legacy_late)] {
        big_ov.reset_counts();
        assert_allowed(&big_store, cmd, label);
        assert_eq!(big_ov.raw_member_reads.load(Ordering::SeqCst), 0, "{label}: no raw scan");
        assert_eq!(big_ov.try_read_gets.load(Ordering::SeqCst), 1, "{label}: single TableGet");
        let queries = big_ov.try_read_queries.lock().unwrap();
        assert!(
            queries.iter().all(|q| q.limit == Some(1) || q.limit == Some(64)),
            "{label}: expected only bounded limit(1|64) probe, got {queries:?}"
        );
        assert_eq!(big_ov.node_read_count(POLICY_RBAC), 0, "{label}: no policy:rbac read");
    }

    // 4. try_read_table_spec Err fails closed (both without and with store:meta) even when
    // underlying StoreBackend::read succeeds.
    for with_meta in [false, true] {
        let err_base = in_memory_store();
        if with_meta {
            set_multi_user_meta(&err_base);
            put_node(&err_base, impromptu_store::STORE_PRINCIPAL, ALICE, &["human", "role:owner"], json!({}));
        }
        let inline_cmd = commit_one_way(&err_base, "cmd:ec3-err-in", ALICE, "inline-confirmed", ALICE);
        put_node(
            &err_base,
            ALICE,
            "approval:ec3-err",
            &["approval", "status:approved"],
            json!({ "command_id": "cmd:ec3-err", "op": OP }),
        );
        let appr_cmd = commit_one_way(&err_base, "cmd:ec3-err", WORKER_A, "approval:ec3-err", ALICE);
        let (err_ov, err_store) = OverrideBackend::wrap(&err_base);
        err_ov.set_members(MembersOverride::FailTryRead("boom: table read failed".into()));
        for (kind, cmd) in [("inline", &inline_cmd), ("legacy", &appr_cmd)] {
            let m = assert_denied(&err_store, cmd, &format!("try_read Err meta={with_meta} {kind}"));
            assert!(m.contains("boom: table read failed"), "unexpected msg: {m}");
        }
    }
}

#[test]
fn m2_2a11_policy_rbac_strict_parsing_flags_and_tag_fallback() {
    use approval_hardening_helpers::*;
    use impromptu_store::policy::ApprovalVerdict;
    use impromptu_store::STORE_PRINCIPAL;

    // 1. Malformed policy:rbac JSON fails closed (never falls through to Owner).
    for is_mu in [false, true] {
        for bad_body in [
            json!({ "tenancy": "not-an-object" }),
            json!({ "unknown_key": 123 }),
            json!({ "enabled": false, "unknown_key": 123 }),
        ] {
            let store = in_memory_store();
            if is_mu {
                set_multi_user_meta(&store);
                put_node(&store, STORE_PRINCIPAL, ALICE, &["human", "role:owner"], json!({}));
            }
            put_rbac(&store, bad_body.clone());
            let cmd = commit_one_way(&store, "cmd:ec4-bad", ALICE, "inline-confirmed", ALICE);
            let msg = assert_denied(&store, &cmd, &format!("malformed rbac mu={is_mu} {bad_body}"));
            assert!(msg.contains("invalid policy:rbac"), "unexpected msg: {msg}");
        }
    }

    // 2. rbac.enabled == false skips rbac.tenancy (and custom revoked_tags) while still
    // enforcing baseline REVOKED_TAGS and is_mu baseline.
    let su_off = in_memory_store();
    put_rbac(
        &su_off,
        json!({
            "enabled": false,
            "revoked_tags": ["custom:hold"],
            "tenancy": { "mode": "single_user", "owner": BOB },
        }),
    );
    put_node(&su_off, STORE_PRINCIPAL, ALICE, &["human", "role:owner", "custom:hold"], json!({}));
    let su_off_cmd = commit_one_way(&su_off, "cmd:ec4-su-off", ALICE, "inline-confirmed", ALICE);
    assert_allowed(&su_off, &su_off_cmd, "SingleUser rbac.enabled=false skips tenancy");
    put_node(&su_off, STORE_PRINCIPAL, ALICE, &["human", "role:revoked"], json!({}));
    assert_denied(&su_off, &su_off_cmd, "SingleUser rbac.enabled=false keeps baseline revocation");

    let mu_off = in_memory_store();
    let mu_off_def =
        commit_one_way(&mu_off, "cmd:ec4-mu-off-d", "human:owner", "inline-confirmed", "human:owner");
    set_multi_user_meta(&mu_off);
    put_rbac(
        &mu_off,
        json!({
            "enabled": false,
            "tenancy": { "mode": "multi_user", "owners": [ALICE] },
        }),
    );
    put_node(&mu_off, STORE_PRINCIPAL, BOB, &["human", "role:owner"], json!({}));
    put_node(&mu_off, STORE_PRINCIPAL, "human:owner", &["human", "role:owner"], json!({}));
    let mu_off_alice = commit_one_way(&mu_off, "cmd:ec4-mu-off-a", ALICE, "inline-confirmed", ALICE);
    let mu_off_bob = commit_one_way(&mu_off, "cmd:ec4-mu-off-b", BOB, "inline-confirmed", BOB);
    assert_denied(&mu_off, &mu_off_alice, "MultiUser rbac.enabled=false rejects untagged alice");
    assert_allowed(&mu_off, &mu_off_bob, "MultiUser rbac.enabled=false allows tagged owner bob");
    let mu_off_def_err =
        assert_denied(&mu_off, &mu_off_def, "MultiUser rbac.enabled=false rejects human:owner");
    assert!(mu_off_def_err.contains("is revoked or lacks role owner"), "{mu_off_def_err}");
    put_node(
        &mu_off,
        BOB,
        "approval:ec4-mu-off-v",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec4-mu-off-v", "op": OP, "approval_policy": { "rule": "first" } }),
    );
    let mu_off_v = commit_one_way(&mu_off, "cmd:ec4-mu-off-v", WORKER_A, "approval:ec4-mu-off-v", BOB);
    let off_v_err = assert_denied(&mu_off, &mu_off_v, "rbac.enabled=false skips candidate tenancy");
    assert!(off_v_err.contains("0/1 verified votes") || off_v_err.contains("no independent eligible approver"), "got: {off_v_err}");
    put_rbac(&mu_off, json!({ "tenancy": 42 }));
    let bad_v_err = assert_denied(&mu_off, &mu_off_v, "malformed rbac fails candidate lookup");
    assert!(bad_v_err.contains("invalid policy:rbac"), "got: {bad_v_err}");

    // 3. rbac.enabled == true enforces rbac.revoked_tags (with and without tenancy), trims
    // owner/keys, rejects PolicyRole::{Agent, Guest}, and rejects duplicate-key escalation.
    let su_trim = in_memory_store();
    put_rbac(
        &su_trim,
        json!({
            "enabled": true,
            "revoked_tags": [" custom:hold "],
            "tenancy": { "mode": "single_user", "owner": " human:alice " },
        }),
    );
    let (su_trim_ov, su_trim_store) = OverrideBackend::wrap(&su_trim);
    let trim_a = commit_one_way(&su_trim, "cmd:ec4-trim-a", ALICE, "inline-confirmed", ALICE);
    let trim_upper =
        commit_one_way(&su_trim, "cmd:ec4-trim-au", "human:ALICE", "inline-confirmed", "human:ALICE");
    let trim_b = commit_one_way(&su_trim, "cmd:ec4-trim-b", BOB, "inline-confirmed", BOB);
    assert_allowed(&su_trim_store, &trim_a, "trimmed SingleUser owner");
    assert_denied(&su_trim_store, &trim_b, "non-owner under SingleUser tenancy");
    su_trim_ov.set_node(ALICE, Some(raw_node(ALICE, &["human", " CUSTOM:HOLD "], false)));
    assert_denied(&su_trim_store, &trim_a, "rbac.revoked_tags blocks alice");
    assert_denied(&su_trim_store, &trim_upper, "rbac.revoked_tags blocks mixed-case human:ALICE");
    put_rbac(&su_trim, json!({ "enabled": true, "revoked_tags": ["custom:hold"] }));
    assert_denied(&su_trim_store, &trim_a, "rbac.revoked_tags enforced when tenancy is None");

    let mu_rbac = in_memory_store();
    // Commit default-owner approval fixtures before enabling store:meta so they have real
    // server-stamped provenance and reach verify_one_way_approval's role gate.
    let rbac_cases: Vec<_> = [
        (BOB, "member", true),
        (BOB, "owner", false),
        ("human:ag", "agent", false),
        ("human:ag", "guest", false),
        ("human:gu", "guest", false),
        ("human:dup", "member", false),
        ("human:owner", "guest", true),
        ("human:OWNER", "guest", false),
        ("human:rev", "owner", false),
    ]
    .into_iter()
    .enumerate()
    .map(|(idx, (actor, min_role, want_ok))| {
        let aid = format!("approval:ec4-r-{idx}");
        let cid = format!("cmd:ec4-r-{idx}");
        put_node(
            &mu_rbac,
            actor,
            &aid,
            &["approval", "status:approved"],
            json!({ "command_id": cid, "op": OP, "min_approver_role": min_role }),
        );
        let cmd = commit_one_way(&mu_rbac, &cid, WORKER_A, &aid, actor);
        (actor, min_role, want_ok, cmd)
    })
    .collect();
    set_multi_user_meta(&mu_rbac);
    put_rbac(
        &mu_rbac,
        json!({
            "enabled": true,
            "revoked_tags": ["custom:hold"],
            "tenancy": {
                "mode": "multi_user",
                "owners": [" human:alice ", "human:owner", "human:OWNER", "human:rev", "human:del"],
                "members": {
                    " human:bob ": "member",
                    " human:ag ": "agent",
                    " human:gu ": "guest",
                    " human:dup ": "admin",
                    "human:dup": "guest"
                }
            }
        }),
    );
    let (mu_ov, mu_store) = OverrideBackend::wrap(&mu_rbac);
    mu_ov.set_node("human:rev", Some(raw_node("human:rev", &[" CUSTOM:HOLD "], false)));
    mu_ov.set_node("human:del", Some(raw_node("human:del", &["human"], true)));
    let mu_a = commit_one_way(&mu_rbac, "cmd:ec4-mu-a", ALICE, "inline-confirmed", ALICE);
    assert_allowed(&mu_store, &mu_a, "trimmed MultiUser owner");
    for (actor, min_role, want_ok, cmd) in rbac_cases {
        if want_ok {
            assert_allowed(&mu_store, &cmd, &format!("rbac {actor} {min_role}"));
        } else {
            let msg = assert_denied(&mu_store, &cmd, &format!("rbac {actor} {min_role}"));
            assert!(msg.contains("is revoked or lacks role"), "{actor} {min_role}: {msg}");
        }
    }

    // Default candidates from policy:rbac exclude human:owner, revoked/deleted, Agent, and Guest.
    put_node(
        &mu_rbac,
        ALICE,
        "approval:ec4-cand",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:ec4-cand",
            "op": OP,
            "approval_policy": { "rule": "everyone", "min_approver_role": "guest" },
        }),
    );
    let cand_cmd = commit_one_way(&mu_rbac, "cmd:ec4-cand", WORKER_A, "approval:ec4-cand", ALICE);
    commit_vote(&mu_rbac, "approval:ec4-cand", ALICE, &cand_cmd, ApprovalVerdict::Approve);
    assert_denied(&mu_store, &cand_cmd, "rbac candidates everyone needs alice + bob (1/2)");
    commit_vote(&mu_rbac, "approval:ec4-cand", BOB, &cand_cmd, ApprovalVerdict::Approve);
    commit_vote(&mu_rbac, "approval:ec4-cand", "human:owner", &cand_cmd, ApprovalVerdict::Approve);
    assert_allowed(&mu_store, &cand_cmd, "rbac candidates everyone satisfied by alice + bob + rostered human:owner (3/3)");

    // 4. DEFAULT_HUMAN_PRINCIPAL rejected case-insensitively when is_mu even under
    // SingleUser { owner: "human:owner" } or MultiUser { owners: ["human:owner"] },
    // while allowed when !is_mu.
    for tenancy in [
        json!({ "mode": "single_user", "owner": "human:owner" }),
        json!({ "mode": "multi_user", "owners": ["human:owner"] }),
    ] {
        let mu_def = in_memory_store();
        let def_cmds: Vec<_> = ["human:owner", "human:OWNER"]
            .into_iter()
            .enumerate()
            .map(|(idx, def_p)| {
                let cmd = commit_one_way(
                    &mu_def,
                    &format!("cmd:ec4-def-{idx}"),
                    def_p,
                    "inline-confirmed",
                    def_p,
                );
                (def_p, cmd)
            })
            .collect();
        set_multi_user_meta(&mu_def);
        put_rbac(&mu_def, json!({ "enabled": true, "tenancy": tenancy }));
        for (def_p, cmd) in def_cmds {
            if def_p == "human:owner" {
                assert_allowed(&mu_def, &cmd, &format!("rostered {def_p} allowed under {tenancy}"));
            } else {
                let msg = assert_denied(&mu_def, &cmd, &format!("rejects non-canonical {def_p} under {tenancy}"));
                assert!(msg.contains("is revoked or lacks role owner"), "{def_p}: {msg}");
            }
        }
    }
    let su_def = in_memory_store();
    put_rbac(
        &su_def,
        json!({ "enabled": true, "tenancy": { "mode": "single_user", "owner": "human:owner" } }),
    );
    let su_def_ok =
        commit_one_way(&su_def, "cmd:ec4-su-def", "human:owner", "inline-confirmed", "human:owner");
    assert_allowed(&su_def, &su_def_ok, "!is_mu allows SingleUser owner human:owner");

    // 5. is_mu without policy:rbac: role:guest beats role:member, untagged stays Guest,
    // role:admin still precedes role:guest, and loaded voter node is reused (1 read).
    let tag_base = in_memory_store();
    set_multi_user_meta(&tag_base);
    put_node(&tag_base, STORE_PRINCIPAL, "human:both", &["role:guest", "role:member"], json!({}));
    put_node(&tag_base, STORE_PRINCIPAL, "human:mem", &["role:member"], json!({}));
    put_node(&tag_base, STORE_PRINCIPAL, "human:admg", &["role:admin", "role:guest"], json!({}));
    put_node(&tag_base, STORE_PRINCIPAL, "human:untagged", &["human"], json!({}));
    let (tag_ov, tag_store) = OverrideBackend::wrap(&tag_base);
    for (idx, (actor, min_role, want_ok)) in [
        ("human:both", "member", false),
        ("human:both", "guest", false),
        ("human:mem", "member", true),
        ("human:mem", "admin", false),
        ("human:admg", "admin", true),
        ("human:untagged", "guest", false),
    ]
    .into_iter()
    .enumerate()
    {
        let aid = format!("approval:ec4-t-{idx}");
        let cid = format!("cmd:ec4-t-{idx}");
        put_node(
            &tag_base,
            actor,
            &aid,
            &["approval", "status:approved"],
            json!({ "command_id": cid, "op": OP, "min_approver_role": min_role }),
        );
        let cmd = commit_one_way(&tag_base, &cid, WORKER_A, &aid, actor);
        tag_ov.reset_counts();
        if want_ok {
            assert_allowed(&tag_store, &cmd, &format!("tag {actor} {min_role}"));
        } else {
            assert_denied(&tag_store, &cmd, &format!("tag {actor} {min_role}"));
        }
        assert_eq!(tag_ov.node_read_count(actor), 1, "{actor}: reuse loaded voter node");
    }
}

#[test]
fn m2_2a11_default_candidates_paginate_strictly_without_rbac_fallback() {
    use approval_hardening_helpers::*;
    use impromptu_store::policy::{ApprovalVerdict, POLICY_RBAC};
    use impromptu_store::{Filter, OrderBy, RowData, SqlVal, StoreReadResult};

    // 1. > 500 store_members rows: page-2 owners are included for everyone & majority, while
    // revoked/deleted owners and human:owner / human:OWNER are excluded.
    let base = in_memory_store();
    let filler: Vec<String> = (0..505).map(|i| format!("human:m-{i:03}")).collect();
    let mut rows: Vec<(&str, &str, &str)> = vec![
        ("human:a-owner", "owner", "active"),
        ("human:a-rev", "owner", "active"),
        ("human:a-del", "owner", "active"),
        ("human:a-susp", "owner", "suspended"),
        ("human:owner", "owner", "active"),
        ("human:OWNER", "owner", "active"),
    ];
    rows.extend(filler.iter().map(|n| (n.as_str(), "member", "active")));
    rows.push(("human:z-owner-1", "owner", "active"));
    rows.push(("human:z-owner-2", "owner", "active"));
    seed_members(&base, &rows);

    let (ov, store) = OverrideBackend::wrap(&base);
    ov.set_node("human:a-rev", Some(raw_node("human:a-rev", &[" ROLE:REVOKED "], false)));
    ov.set_node("human:a-del", Some(raw_node("human:a-del", &["role:owner"], true)));

    // Eligible owners are strictly [human:a-owner, human:z-owner-1, human:z-owner-2] (3 total).
    put_node(
        &base,
        "human:a-owner",
        "approval:ec5-maj",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec5-maj", "op": OP, "approval_policy": { "rule": "majority" } }),
    );
    let maj_cmd =
        commit_one_way(&base, "cmd:ec5-maj", WORKER_A, "approval:ec5-maj", "human:a-owner");
    commit_vote(&base, "approval:ec5-maj", "human:a-owner", &maj_cmd, ApprovalVerdict::Approve);
    ov.reset_counts();
    let maj_err = assert_denied(&store, &maj_cmd, "majority with 1/3 must fail");
    assert!(maj_err.contains("1/3"), "expected 1/3 required for 4 eligible (incl. rostered human:owner), got: {maj_err}");
    {
        let page_qs: Vec<_> = ov
            .try_read_queries
            .lock()
            .unwrap()
            .iter()
            .filter(|q| q.limit == Some(500))
            .cloned()
            .collect();
        assert_eq!(page_qs.len(), 2, "expected 2 pages of limit(500), got {page_qs:?}");
        assert_eq!(page_qs[0].order_by, vec![OrderBy::asc("principal")]);
        assert!(page_qs[0].filters.is_empty());
        assert_eq!(page_qs[1].order_by, vec![OrderBy::asc("principal")]);
        assert_eq!(page_qs[1].filters.len(), 1);
        assert_eq!(ov.raw_member_reads.load(Ordering::SeqCst), 0);
        assert_eq!(ov.node_read_count(POLICY_RBAC), 0);
    }
    commit_vote(&base, "approval:ec5-maj", "human:z-owner-1", &maj_cmd, ApprovalVerdict::Approve);
    commit_vote(&base, "approval:ec5-maj", "human:z-owner-2", &maj_cmd, ApprovalVerdict::Approve);
    assert_allowed(&store, &maj_cmd, "majority with 3/4 passes");

    put_node(
        &base,
        "human:a-owner",
        "approval:ec5-all",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec5-all", "op": OP, "approval_policy": { "rule": "everyone" } }),
    );
    let all_cmd =
        commit_one_way(&base, "cmd:ec5-all", WORKER_A, "approval:ec5-all", "human:a-owner");
    commit_vote(&base, "approval:ec5-all", "human:a-owner", &all_cmd, ApprovalVerdict::Approve);
    let all_err = assert_denied(&store, &all_cmd, "everyone with 1/4 must fail");
    assert!(all_err.contains("1/4"), "expected 1/4 required, got: {all_err}");
    commit_vote(&base, "approval:ec5-all", "human:z-owner-1", &all_cmd, ApprovalVerdict::Approve);
    assert_denied(&store, &all_cmd, "everyone with 2/4 must fail");
    commit_vote(&base, "approval:ec5-all", "human:z-owner-2", &all_cmd, ApprovalVerdict::Approve);
    assert_denied(&store, &all_cmd, "everyone with 3/4 must fail");
    commit_vote(&base, "approval:ec5-all", "human:owner", &all_cmd, ApprovalVerdict::Approve);
    assert_allowed(&store, &all_cmd, "everyone with 4/4 passes (rostered human:owner included)");

    // 2. Populated store_members with 0 active Owners returns empty and NEVER falls back to
    // policy:rbac owners (0 policy:rbac reads).
    let no_owner = in_memory_store();
    set_multi_user_meta(&no_owner);
    seed_members(
        &no_owner,
        &[
            (BOB, "member", "active"),
            ("human:susp", "owner", "suspended"),
            ("human:rev", "owner", "active"),
        ],
    );
    put_rbac(
        &no_owner,
        json!({ "enabled": true, "tenancy": { "mode": "multi_user", "owners": [ALICE] } }),
    );
    put_node(
        &no_owner,
        ALICE,
        "approval:ec5-nofb",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec5-nofb", "op": OP, "approval_policy": { "rule": "first" } }),
    );
    let nofb_cmd = commit_one_way(&no_owner, "cmd:ec5-nofb", WORKER_A, "approval:ec5-nofb", ALICE);
    let (nofb_ov, nofb_store) = OverrideBackend::wrap(&no_owner);
    nofb_ov.set_node("human:rev", Some(raw_node("human:rev", &["role:revoked"], false)));
    nofb_ov.reset_counts();
    let nofb_err = assert_denied(&nofb_store, &nofb_cmd, "0 active owners must not fall back");
    assert!(
        nofb_err.contains("no independent eligible approver"),
        "expected empty eligible set (no policy:rbac fallback), got: {nofb_err}"
    );
    assert_eq!(nofb_ov.node_read_count(POLICY_RBAC), 0, "must not read policy:rbac");

    // 3. Fail closed on malformed principal/role/status, non-advancing cursor, raw cursor
    // preservation, mid-scan table disappearance, unexpected result, and > 20 full pages.
    let q_base = in_memory_store();
    set_multi_user_meta(&q_base);
    put_node(
        &q_base,
        ALICE,
        "approval:ec5-q",
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:ec5-q", "op": OP, "approval_policy": { "rule": "first" } }),
    );
    let q_cmd = commit_one_way(&q_base, "cmd:ec5-q", WORKER_A, "approval:ec5-q", ALICE);
    commit_vote(&q_base, "approval:ec5-q", ALICE, &q_cmd, ApprovalVerdict::Approve);
    let (q_ov, q_store) = OverrideBackend::wrap(&q_base);

    let bad_extra_rows: Vec<(&str, RowData, &str)> = vec![
        ("missing principal", make_row(None, Some(SqlVal::Text("member".into())), Some(SqlVal::Text("active".into()))), "principal"),
        ("null principal", make_row(Some(SqlVal::Null), Some(SqlVal::Text("member".into())), Some(SqlVal::Text("active".into()))), "principal"),
        ("int principal", make_row(Some(SqlVal::Int(7)), Some(SqlVal::Text("member".into())), Some(SqlVal::Text("active".into()))), "principal"),
        ("empty principal", text_row("", "member", "active"), "principal"),
        ("blank principal", text_row("   ", "member", "active"), "principal"),
        ("missing role", make_row(Some(SqlVal::Text(BOB.into())), None, Some(SqlVal::Text("active".into()))), "role"),
        ("agent role", text_row(BOB, "agent", "active"), "invalid store_members role"),
        ("bogus role", text_row(BOB, "bogus", "active"), "invalid store_members role"),
        ("null status", make_row(Some(SqlVal::Text(BOB.into())), Some(SqlVal::Text("owner".into())), Some(SqlVal::Null)), "status"),
        ("pending status", text_row(BOB, "owner", "pending"), "invalid store_members status"),
    ];
    for (label, bad, want) in bad_extra_rows {
        q_ov.set_members(MembersOverride::Rows(vec![
            text_row(ALICE, "owner", "active"),
            bad,
        ]));
        let err = assert_denied(&q_store, &q_cmd, &format!("candidates {label}"));
        assert!(err.contains(want), "{label}: expected '{want}' in '{err}'");
    }

    let mut page1: Vec<RowData> = (0..499)
        .map(|i| {
            if i == 0 {
                text_row(ALICE, "owner", "active")
            } else {
                text_row(&format!("human:m-{i:03}"), "member", "active")
            }
        })
        .collect();
    page1.push(text_row("human:m-499 ", "member", "active"));
    let get_rows = vec![text_row(ALICE, "owner", "active")];

    for (label, last_p2) in [("equal cursor", "human:m-499 "), ("backward cursor", "human:m-100")] {
        q_ov.set_members(MembersOverride::ScriptedPages {
            pages: vec![
                Some(StoreReadResult::TableRows(page1.clone())),
                Some(StoreReadResult::TableRows(vec![text_row(last_p2, "member", "active")])),
            ],
            get_rows: get_rows.clone(),
        });
        q_ov.reset_counts();
        let err = assert_denied(&q_store, &q_cmd, label);
        assert!(err.contains("cursor did not advance"), "{label}: got '{err}'");
        let qs: Vec<_> = q_ov
            .try_read_queries
            .lock()
            .unwrap()
            .iter()
            .filter(|q| q.limit == Some(500))
            .cloned()
            .collect();
        assert_eq!(qs[1].filters, vec![Filter::gt("principal", "human:m-499 ")]);
    }

    q_ov.set_members(MembersOverride::ScriptedPages {
        pages: vec![Some(StoreReadResult::TableRows(page1)), None],
        get_rows: get_rows.clone(),
    });
    assert_denied(&q_store, &q_cmd, "table disappeared mid-pagination");

    q_ov.set_members(MembersOverride::ScriptedPages {
        pages: vec![Some(StoreReadResult::HeadSeq(1))],
        get_rows,
    });
    assert_denied(&q_store, &q_cmd, "unexpected StoreReadResult variant");

    q_ov.set_members(MembersOverride::InfinitePages {
        owner: ALICE.into(),
    });
    q_ov.reset_counts();
    let ov_err = assert_denied(&q_store, &q_cmd, "> 20 full pages");
    assert!(ov_err.contains("exceeded maximum bounded pages"), "got: {ov_err}");
    let page_count = q_ov
        .try_read_queries
        .lock()
        .unwrap()
        .iter()
        .filter(|q| q.limit == Some(500))
        .count();
    assert_eq!(page_count, 20, "must stop after MAX_PAGES = 20");

    // 4. Active Guest in store_members is excluded from default candidates even when
    // min_approver_role is "guest".
    put_node(
        &q_base,
        ALICE,
        "approval:ec5-guest",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:ec5-guest",
            "op": OP,
            "approval_policy": { "rule": "everyone", "min_approver_role": "guest" },
        }),
    );
    let guest_cmd = commit_one_way(&q_base, "cmd:ec5-guest", WORKER_A, "approval:ec5-guest", ALICE);
    commit_vote(&q_base, "approval:ec5-guest", ALICE, &guest_cmd, ApprovalVerdict::Approve);
    q_ov.set_members(MembersOverride::Rows(vec![
        text_row(ALICE, "owner", "active"),
        text_row("human:guest", "guest", "active"),
    ]));
    assert_allowed(&q_store, &guest_cmd, "guest excluded from everyone denominator");
}

#[test]
fn m2_2a30_vote_node_quorum_requires_verified_approved_by() {
    use approval_hardening_helpers::*;
    use impromptu_store::policy::ApprovalVerdict;

    let base = in_memory_store();
    seed_members(
        &base,
        &[
            (ALICE, "owner", "active"),
            (BOB, "member", "active"),
            (CAROL, "member", "active"),
            ("human:rev", "owner", "revoked"),
        ],
    );

    // 1. rule=first, min_approver_role=member: Member bob votes Approve; spoofing non-voting
    // Owner alice fails until alice casts a verified Approve vote, while bob passes immediately.
    let first_policy = json!({
        "rule": "first",
        "min_approver_role": "member",
        "candidate_approvers": [BOB, ALICE],
    });
    put_node(
        &base,
        BOB,
        "approval:a30-v-spoof",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:a30-v-spoof",
            "op": OP,
            "approval_policy": first_policy,
        }),
    );
    let spoof_cmd = commit_one_way(&base, "cmd:a30-v-spoof", BOB, "approval:a30-v-spoof", ALICE);
    commit_vote(&base, "approval:a30-v-spoof", BOB, &spoof_cmd, ApprovalVerdict::Approve);
    let spoof_err = assert_denied(&base, &spoof_cmd, "non-voting owner alice spoofed on first");
    assert!(spoof_err.contains(ALICE), "expected {ALICE} in '{spoof_err}'");
    commit_vote(&base, "approval:a30-v-spoof", ALICE, &spoof_cmd, ApprovalVerdict::Approve);
    assert_allowed(&base, &spoof_cmd, "alice allowed once she casts verified Approve vote");

    put_node(
        &base,
        BOB,
        "approval:a30-v-bob",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:a30-v-bob",
            "op": OP,
            "approval_policy": first_policy,
        }),
    );
    let bob_cmd = commit_one_way(&base, "cmd:a30-v-bob", BOB, "approval:a30-v-bob", BOB);
    commit_vote(&base, "approval:a30-v-bob", BOB, &bob_cmd, ApprovalVerdict::Approve);
    assert_allowed(&base, &bob_cmd, "voting member bob allowed on first");

    // 2. Passing 2/3 majority where alice cast Reject: Pending (1/2) fires before approved_by,
    // duplicate vote from bob stays 1/2, and once bob + carol approve, approved_by=alice is
    // still denied while approved_by=bob passes.
    let maj_policy = json!({
        "rule": "majority",
        "min_approver_role": "member",
        "candidate_approvers": [ALICE, BOB, CAROL],
    });
    put_node(
        &base,
        BOB,
        "approval:a30-v-maj-rej",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:a30-v-maj-rej",
            "op": OP,
            "approval_policy": maj_policy,
        }),
    );
    let maj_alice =
        commit_one_way(&base, "cmd:a30-v-maj-rej", BOB, "approval:a30-v-maj-rej", ALICE);
    commit_vote(&base, "approval:a30-v-maj-rej", BOB, &maj_alice, ApprovalVerdict::Approve);
    commit_vote(&base, "approval:a30-v-maj-rej", BOB, &maj_alice, ApprovalVerdict::Approve);
    let pending_maj = assert_denied(&base, &maj_alice, "majority duplicate bob stays 1/2");
    assert!(pending_maj.contains("1/2"), "expected 1/2, got: {pending_maj}");
    commit_vote(&base, "approval:a30-v-maj-rej", ALICE, &maj_alice, ApprovalVerdict::Reject);
    commit_vote(&base, "approval:a30-v-maj-rej", CAROL, &maj_alice, ApprovalVerdict::Approve);
    let rej_voter_err = assert_denied(
        &base,
        &maj_alice,
        "rejecting owner alice denied on passing 2/3 majority",
    );
    assert!(rej_voter_err.contains(ALICE), "expected {ALICE} in '{rej_voter_err}'");

    put_node(
        &base,
        BOB,
        "approval:a30-v-maj-ok",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:a30-v-maj-ok",
            "op": OP,
            "approval_policy": maj_policy,
        }),
    );
    let maj_bob = commit_one_way(&base, "cmd:a30-v-maj-ok", BOB, "approval:a30-v-maj-ok", BOB);
    commit_vote(&base, "approval:a30-v-maj-ok", BOB, &maj_bob, ApprovalVerdict::Approve);
    commit_vote(&base, "approval:a30-v-maj-ok", ALICE, &maj_bob, ApprovalVerdict::Reject);
    commit_vote(&base, "approval:a30-v-maj-ok", CAROL, &maj_bob, ApprovalVerdict::Approve);
    assert_allowed(&base, &maj_bob, "approving member bob passes 2/3 majority");

    // 3. Unrostered and revoked voters cannot satisfy a 2-of-2 vote-node quorum.
    for (tag, bad_voter) in [("unrostered", "human:eve"), ("revoked", "human:rev")] {
        let aid = format!("approval:a30-v-{tag}");
        let cid = format!("cmd:a30-v-{tag}");
        put_node(
            &base,
            BOB,
            &aid,
            &["approval", "status:approved"],
            json!({
                "command_id": cid,
                "op": OP,
                "approval_policy": {
                    "rule": "quorum",
                    "quorum_count": 2,
                    "min_approver_role": "member",
                    "candidate_approvers": [BOB, bad_voter],
                },
            }),
        );
        let cmd = commit_one_way(&base, &cid, WORKER_A, &aid, BOB);
        commit_vote(&base, &aid, BOB, &cmd, ApprovalVerdict::Approve);
        commit_vote(&base, &aid, bad_voter, &cmd, ApprovalVerdict::Approve);
        let err = assert_denied(&base, &cmd, &format!("vote-node quorum rejects {tag} voter"));
        assert!(err.contains("inactive or lacks role"), "{tag}: got '{err}'");
    }

    // 4. Pending (1/3) and Rejected tally diagnostics fire before approved_by check.
    put_node(
        &base,
        BOB,
        "approval:a30-v-all",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:a30-v-all",
            "op": OP,
            "approval_policy": {
                "rule": "everyone",
                "min_approver_role": "member",
                "candidate_approvers": [ALICE, BOB, CAROL],
            },
        }),
    );
    let all_alice = commit_one_way(&base, "cmd:a30-v-all", BOB, "approval:a30-v-all", ALICE);
    commit_vote(&base, "approval:a30-v-all", BOB, &all_alice, ApprovalVerdict::Approve);
    let pending_all = assert_denied(&base, &all_alice, "everyone 1/3 pending fires first");
    assert!(pending_all.contains("1/3"), "expected 1/3, got: {pending_all}");
    commit_vote(&base, "approval:a30-v-all", CAROL, &all_alice, ApprovalVerdict::Reject);
    let rejected_all = assert_denied(&base, &all_alice, "everyone rejected fires first");
    assert!(rejected_all.contains("rejected:"), "expected rejected:, got: {rejected_all}");

    // 5. Mixed-case approved_by matches verified lowercase non-default voter after voting.
    put_node(
        &base,
        BOB,
        "approval:a30-v-case",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:a30-v-case",
            "op": OP,
            "approval_policy": first_policy,
        }),
    );
    let case_cmd =
        commit_one_way(&base, "cmd:a30-v-case", WORKER_A, "approval:a30-v-case", "human:ALICE");
    commit_vote(&base, "approval:a30-v-case", BOB, &case_cmd, ApprovalVerdict::Approve);
    assert_denied(&base, &case_cmd, "mixed-case non-voting human:ALICE denied");
    commit_vote(&base, "approval:a30-v-case", ALICE, &case_cmd, ApprovalVerdict::Approve);
    assert_allowed(&base, &case_cmd, "mixed-case human:ALICE matches verified alice vote");

    // 6. Exact rostered human:owner passes; non-canonical human:OWNER stays denied even after
    // exact human:owner casts a verified Approve vote.
    let def_base = in_memory_store();
    seed_members(&def_base, &[("human:owner", "owner", "active")]);
    for (tag, approved_by, want_ok) in [
        ("exact", "human:owner", true),
        ("upper", "human:OWNER", false),
    ] {
        let aid = format!("approval:a30-v-def-{tag}");
        let cid = format!("cmd:a30-v-def-{tag}");
        put_node(
            &def_base,
            "human:owner",
            &aid,
            &["approval", "status:approved"],
            json!({
                "command_id": cid,
                "op": OP,
                "approval_policy": {
                    "rule": "first",
                    "candidate_approvers": ["human:owner"],
                },
            }),
        );
        let cmd = commit_one_way(&def_base, &cid, WORKER_A, &aid, approved_by);
        commit_vote(&def_base, &aid, "human:owner", &cmd, ApprovalVerdict::Approve);
        if want_ok {
            assert_allowed(&def_base, &cmd, "exact rostered human:owner vote-node passes");
        } else {
            let err = assert_denied(&def_base, &cmd, "non-canonical human:OWNER denied");
            assert!(err.contains("human:OWNER"), "got '{err}'");
        }
    }
}

#[test]
fn m2_2a30_legacy_quorum_requires_verified_approved_by() {
    use approval_hardening_helpers::*;

    let base = in_memory_store();
    seed_members(
        &base,
        &[
            (ALICE, "owner", "active"),
            (BOB, "member", "active"),
            (CAROL, "member", "active"),
            ("human:rev", "owner", "revoked"),
        ],
    );

    // 1. Duplicate events from bob stay at 1/2 (count error fires first); with bob + carol,
    // spoofing non-voting owner alice fails; once alice also commits, alice passes.
    let body_spoof = json!({
        "command_id": "cmd:a30-lq-spoof",
        "op": OP,
        "required_approvals": 2,
        "min_approver_role": "member",
        "approvals": [BOB, CAROL],
    });
    put_node(
        &base,
        BOB,
        "approval:a30-lq-spoof",
        &["approval", "status:approved"],
        body_spoof.clone(),
    );
    put_node(
        &base,
        BOB,
        "approval:a30-lq-spoof",
        &["approval", "status:approved"],
        body_spoof.clone(),
    );
    let spoof_cmd = commit_one_way(&base, "cmd:a30-lq-spoof", BOB, "approval:a30-lq-spoof", ALICE);
    let count_err = assert_denied(&base, &spoof_cmd, "legacy quorum duplicate bob stays 1/2");
    assert!(count_err.contains("1/2"), "expected 1/2, got: {count_err}");

    put_node(
        &base,
        CAROL,
        "approval:a30-lq-spoof",
        &["approval", "status:approved"],
        body_spoof.clone(),
    );
    let spoof_err =
        assert_denied(&base, &spoof_cmd, "legacy quorum non-voting owner alice denied");
    assert!(spoof_err.contains(ALICE), "expected {ALICE} in '{spoof_err}'");

    put_node(&base, ALICE, "approval:a30-lq-spoof", &["approval", "status:approved"], body_spoof);
    assert_allowed(&base, &spoof_cmd, "legacy quorum alice passes once she commits");

    // 2. approved_by=bob passes with bob + carol events; unrostered/revoked co-voters fail closed.
    let body_bob = json!({
        "command_id": "cmd:a30-lq-bob",
        "op": OP,
        "required_approvals": 2,
        "min_approver_role": "member",
        "approvals": [BOB, CAROL],
    });
    put_node(&base, BOB, "approval:a30-lq-bob", &["approval", "status:approved"], body_bob.clone());
    put_node(&base, CAROL, "approval:a30-lq-bob", &["approval", "status:approved"], body_bob);
    let bob_cmd = commit_one_way(&base, "cmd:a30-lq-bob", BOB, "approval:a30-lq-bob", BOB);
    assert_allowed(&base, &bob_cmd, "legacy quorum voting member bob passes");

    for (tag, bad_voter) in [("unrostered", "human:eve"), ("revoked", "human:rev")] {
        let aid = format!("approval:a30-lq-{tag}");
        let cid = format!("cmd:a30-lq-{tag}");
        let body = json!({
            "command_id": cid,
            "op": OP,
            "required_approvals": 2,
            "min_approver_role": "member",
            "approvals": [BOB, bad_voter],
        });
        put_node(&base, BOB, &aid, &["approval", "status:approved"], body.clone());
        put_node(&base, bad_voter, &aid, &["approval", "status:approved"], body);
        let cmd = commit_one_way(&base, &cid, WORKER_A, &aid, BOB);
        let err = assert_denied(&base, &cmd, &format!("legacy quorum rejects {tag} co-voter"));
        assert!(err.contains("revoked or lacks role"), "{tag}: got '{err}'");
    }

    // 3. Mixed-case approved_by="human:ALICE" fails before alice commits and passes once alice
    // commits (exact-PK store_members row, and cross-case via policy:rbac StoreRoster).
    let case_base = in_memory_store();
    seed_members(
        &case_base,
        &[
            ("human:ALICE", "owner", "active"),
            (BOB, "member", "active"),
            (CAROL, "member", "active"),
        ],
    );
    let body_case = json!({
        "command_id": "cmd:a30-lq-case",
        "op": OP,
        "required_approvals": 2,
        "min_approver_role": "member",
        "approvals": [BOB, CAROL],
    });
    put_node(
        &case_base,
        BOB,
        "approval:a30-lq-case",
        &["approval", "status:approved"],
        body_case.clone(),
    );
    put_node(
        &case_base,
        CAROL,
        "approval:a30-lq-case",
        &["approval", "status:approved"],
        body_case.clone(),
    );
    let case_cmd =
        commit_one_way(&case_base, "cmd:a30-lq-case", BOB, "approval:a30-lq-case", "human:ALICE");
    assert_denied(&case_base, &case_cmd, "legacy quorum mixed-case non-voting human:ALICE denied");
    put_node(
        &case_base,
        "human:ALICE",
        "approval:a30-lq-case",
        &["approval", "status:approved"],
        body_case,
    );
    assert_allowed(&case_base, &case_cmd, "legacy quorum mixed-case human:ALICE passes");

    let roster_case = in_memory_store();
    put_rbac(
        &roster_case,
        json!({
            "enabled": true,
            "roster": {
                "owners": [ALICE, "human:owner"],
                "members": { BOB: "member", CAROL: "member" },
            },
        }),
    );
    let body_cross = json!({
        "command_id": "cmd:a30-lq-cross",
        "op": OP,
        "required_approvals": 2,
        "min_approver_role": "member",
        "approvals": [BOB, CAROL],
    });
    put_node(
        &roster_case,
        BOB,
        "approval:a30-lq-cross",
        &["approval", "status:approved"],
        body_cross.clone(),
    );
    put_node(
        &roster_case,
        CAROL,
        "approval:a30-lq-cross",
        &["approval", "status:approved"],
        body_cross.clone(),
    );
    let cross_cmd =
        commit_one_way(&roster_case, "cmd:a30-lq-cross", BOB, "approval:a30-lq-cross", "human:ALICE");
    assert_denied(&roster_case, &cross_cmd, "legacy quorum cross-case non-voting denied");
    put_node(
        &roster_case,
        ALICE,
        "approval:a30-lq-cross",
        &["approval", "status:approved"],
        body_cross,
    );
    assert_allowed(&roster_case, &cross_cmd, "legacy quorum human:ALICE matches alice commit");

    // Duplicate cross-case commits from the same principal still count as 1/2.
    let body_dup = json!({
        "command_id": "cmd:a30-lq-dup",
        "op": OP,
        "required_approvals": 2,
        "min_approver_role": "member",
        "approvals": [ALICE, "human:ALICE", BOB],
    });
    put_node(
        &roster_case,
        ALICE,
        "approval:a30-lq-dup",
        &["approval", "status:approved"],
        body_dup.clone(),
    );
    put_node(
        &roster_case,
        "human:ALICE",
        "approval:a30-lq-dup",
        &["approval", "status:approved"],
        body_dup,
    );
    let dup_cmd = commit_one_way(&roster_case, "cmd:a30-lq-dup", WORKER_A, "approval:a30-lq-dup", ALICE);
    let dup_err = assert_denied(&roster_case, &dup_cmd, "cross-case duplicate stays 1/2");
    assert!(dup_err.contains("1/2"), "expected 1/2, got: {dup_err}");

    // Exact rostered human:owner passes legacy quorum; non-canonical human:OWNER fails closed.
    for (tag, approved_by, want_ok) in [
        ("exact", "human:owner", true),
        ("upper", "human:OWNER", false),
    ] {
        let aid = format!("approval:a30-lq-def-{tag}");
        let cid = format!("cmd:a30-lq-def-{tag}");
        let body = json!({
            "command_id": cid,
            "op": OP,
            "required_approvals": 2,
            "approvals": [ALICE, "human:owner"],
        });
        put_node(&roster_case, ALICE, &aid, &["approval", "status:approved"], body.clone());
        put_node(&roster_case, "human:owner", &aid, &["approval", "status:approved"], body);
        let cmd = commit_one_way(&roster_case, &cid, WORKER_A, &aid, approved_by);
        if want_ok {
            assert_allowed(&roster_case, &cmd, "legacy quorum exact human:owner passes");
        } else {
            assert_denied(&roster_case, &cmd, "legacy quorum non-canonical human:OWNER denied");
        }
    }
}

#[test]
fn m2_2a30_event_pagination_cursor_must_strictly_advance() {
    use approval_hardening_helpers::*;
    use impromptu_store::StoreEventKind;

    let base = in_memory_store();
    seed_members(&base, &[(ALICE, "owner", "active")]);
    let aid = "approval:a30-ev";
    put_node(
        &base,
        ALICE,
        aid,
        &["approval", "status:approved"],
        json!({ "command_id": "cmd:a30-ev", "op": OP }),
    );
    let cmd = commit_one_way(&base, "cmd:a30-ev", WORKER_A, aid, ALICE);
    let (ov, store) = OverrideBackend::wrap(&base);

    let make_ev = |seq: u64, kind: &str, actor: &str| StoreEvent {
        seq,
        kind: kind.into(),
        actor: actor.into(),
        target: aid.into(),
        payload: json!({ "version": 1 }),
        created_at: 1_000,
        client_op_id: None,
    };
    let node_put = StoreEventKind::NodePut.as_str();

    // 0. Empty page 1 stops immediately without advancing and reports missing commit events.
    ov.set_event_pages(aid, vec![Vec::new()], true);
    ov.reset_counts();
    let empty_err = assert_denied(&store, &cmd, "empty page 1");
    assert!(empty_err.contains("lacks server-stamped commit events"), "got '{empty_err}'");
    assert_eq!(ov.event_queries_for(aid).len(), 1);

    // 1. Page 1 ending at seq == 0 (== initial since_seq) fails immediately on page 1,
    // for both a short batch and a full repeating 500-event batch.
    for (label, len) in [("page1 short seq=0", 1usize), ("page1 full seq=0", 500usize)] {
        let page1: Vec<StoreEvent> = (0..len).map(|_| make_ev(0, node_put, ALICE)).collect();
        ov.set_event_pages(aid, vec![page1], true);
        ov.reset_counts();
        let err = assert_denied(&store, &cmd, label);
        assert!(err.contains("did not advance past 0"), "{label}: got '{err}'");
        let qs = ov.event_queries_for(aid);
        assert_eq!(qs.len(), 1, "{label}: must stop on page 1, got {}", qs.len());
        assert_eq!(qs[0].since_seq, 0);
    }

    // 2. Page 2 ending at last.seq == since_seq (500) or last.seq < since_seq (499) fails
    // immediately on page 2 without spinning to MAX_PAGES (20).
    let valid_page1: Vec<StoreEvent> =
        (1..=500).map(|seq| make_ev(seq, "custom.note", ALICE)).collect();
    for (label, len, last_seq) in [
        ("page2 full equal seq=500", 500usize, 500u64),
        ("page2 short equal seq=500", 1usize, 500u64),
        ("page2 full backward seq=499", 500usize, 499u64),
        ("page2 short backward seq=499", 1usize, 499u64),
    ] {
        let mut page2: Vec<StoreEvent> =
            (0..len.saturating_sub(1)).map(|i| make_ev(i as u64 + 1, "custom.note", ALICE)).collect();
        page2.push(make_ev(last_seq, node_put, ALICE));
        ov.set_event_pages(aid, vec![valid_page1.clone(), page2], true);
        ov.reset_counts();
        let err = assert_denied(&store, &cmd, label);
        assert!(err.contains("did not advance past 500"), "{label}: got '{err}'");
        let qs = ov.event_queries_for(aid);
        assert_eq!(qs.len(), 2, "{label}: must stop on page 2, got {}", qs.len());
        assert_eq!(qs[0].since_seq, 0);
        assert_eq!(qs[1].since_seq, 500);
    }

    // 3. Valid full 500-event page 1 followed by empty page 2 terminates cleanly and passes.
    let mut exact_page1 = valid_page1.clone();
    exact_page1[499] = make_ev(500, node_put, ALICE);
    ov.set_event_pages(aid, vec![exact_page1, Vec::new()], false);
    ov.reset_counts();
    assert_allowed(&store, &cmd, "exact 500-event page 1 + empty page 2 passes");
    let qs = ov.event_queries_for(aid);
    assert_eq!(qs.len(), 2);
    assert_eq!((qs[0].since_seq, qs[1].since_seq), (0, 500));

    // 4. Valid multi-page (> 500 events) strictly advancing history passes and finds the
    // server-stamped NodePut on page 2.
    let valid_page2 = vec![make_ev(501, "custom.note", ALICE), make_ev(502, node_put, ALICE)];
    ov.set_event_pages(aid, vec![valid_page1, valid_page2], false);
    ov.reset_counts();
    assert_allowed(&store, &cmd, "strictly advancing >500-event history passes");
    let qs = ov.event_queries_for(aid);
    assert_eq!(qs.len(), 2, "expected 2 event pages, got {}", qs.len());
    assert_eq!((qs[0].since_seq, qs[1].since_seq), (0, 500));
}

fn make_prov_ctx(
    store: &Store,
    command_id: &str,
    op: &str,
    door: DoorClass,
    agent_principal: &str,
) -> CommandContext {
    CommandContext {
        store_id: "test-store".into(),
        store: Arc::clone(store.backend()),
        agent_id: None,
        agent_name: "worker-a".into(),
        agent_principal: agent_principal.into(),
        role: Some("worker".into()),
        boot_id: "boot-prov".into(),
        command_id: command_id.into(),
        op: op.into(),
        door,
        fencing_token: 1,
        client_op_id: None,
        cancellation: CancellationToken::new(),
        now_ms: store.now_ms(),
    }
}

#[test]
fn m2_2a33a_verify_principal_not_revoked_and_active_human_owner() {
    use approval_hardening_helpers::*;
    use impromptu_core::redact::REDACTED;
    use impromptu_core::state::{
        verify_active_human_owner, verify_principal_not_revoked, POLICY_RBAC, STORE_PRINCIPAL,
    };

    const ALL_REVOKED: [&str; 7] = [
        "status:suspended",
        "role:revoked",
        "rbac:denied",
        "status:revoked",
        "revoked",
        "disabled",
        "status:disabled",
    ];

    let secret = format!("pw_{}", "q".repeat(16));
    let secret_err = format!("E_PERMISSION_DENIED postgres://u:{secret}@localhost/db");

    // 1. verify_principal_not_revoked: empty, clean, all 7 CI tags + tombstone on exact & alias.
    let base = in_memory_store();
    let (ov, store) = OverrideBackend::wrap(&base);
    let be = store.backend().as_ref();

    for empty in ["", "   "] {
        let err = verify_principal_not_revoked(be, empty).unwrap_err();
        assert_eq!(err.code, E_APPROVAL_REQUIRED);
    }
    ov.reset_counts();
    verify_principal_not_revoked(be, ALICE).expect("absent lowercase node ok");
    assert_eq!(ov.node_read_count(ALICE), 1);

    ov.reset_counts();
    verify_principal_not_revoked(be, " human:ALICE ").expect("absent mixed-case node ok");
    assert_eq!(ov.node_read_count("human:ALICE"), 1);
    assert_eq!(ov.node_read_count(ALICE), 1);

    for tag in ALL_REVOKED {
        let padded_upper = format!(" {} ", tag.to_ascii_uppercase());
        for variant in [tag.to_string(), padded_upper] {
            for (target_node, query_p) in [
                (ALICE, ALICE),
                (ALICE, "human:ALICE"),
                ("human:ALICE", "human:ALICE"),
            ] {
                ov.clear_nodes();
                ov.set_node(target_node, Some(raw_node(target_node, &[&variant], false)));
                let err = verify_principal_not_revoked(be, query_p)
                    .expect_err(&format!("tag={variant:?} node={target_node} q={query_p}"));
                assert_eq!(err.code, E_APPROVAL_REQUIRED);
                assert!(err.message.contains("disabled/revoked"), "{}", err.message);
            }
        }
    }
    for (target_node, query_p) in [
        (ALICE, ALICE),
        (ALICE, "human:ALICE"),
        ("human:ALICE", "human:ALICE"),
    ] {
        ov.clear_nodes();
        ov.set_node(target_node, Some(raw_node(target_node, &["human"], true)));
        let err = verify_principal_not_revoked(be, query_p).unwrap_err();
        assert_eq!(err.code, E_APPROVAL_REQUIRED);
        assert!(err.message.contains("disabled/revoked"), "{}", err.message);
    }
    ov.clear_nodes();
    ov.set_node_sequence(ALICE, vec![Err(secret_err.clone())]);
    let err = verify_principal_not_revoked(be, ALICE).unwrap_err();
    assert_eq!(err.code, E_APPROVAL_REQUIRED);
    assert!(err.message.contains("E_PERMISSION_DENIED"), "{}", err.message);
    assert!(err.message.contains(REDACTED) && !err.message.contains(&secret), "{}", err.message);

    // 2. verify_active_human_owner: S = 0 (absent and empty store_members) fails closed, 0 DDL.
    ov.clear_nodes();
    put_node(&base, STORE_PRINCIPAL, "human:owner", &["human", "role:owner"], json!({}));
    put_node(&base, STORE_PRINCIPAL, "human:OWNER", &["human", "role:owner"], json!({}));
    for mode in [MembersOverride::Passthrough, MembersOverride::Rows(Vec::new())] {
        ov.set_members(mode);
        ov.reset_counts();
        for p in ["", "human", WORKER_A, STORE_PRINCIPAL, ALICE, "human:owner", "human:OWNER"] {
            let err = verify_active_human_owner(be, p).expect_err(&format!("S=0 must deny {p}"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED);
        }
        assert_eq!(ov.ddl_calls.load(Ordering::SeqCst), 0);
    }

    // 3. Populated store_members: exact rostered human:owner & alice accepted; non-canonical
    // casing, non-owners, suspended/revoked, unrostered denied; 0 policy:rbac reads, 0 DDL.
    ov.set_members(MembersOverride::Rows(vec![
        text_row(ALICE, "owner", "active"),
        text_row("human:owner", "owner", "active"),
        text_row("human:OWNER", "owner", "active"),
        text_row("human:admin", "admin", "active"),
        text_row(BOB, "member", "active"),
        text_row("human:guest", "guest", "active"),
        text_row("human:susp", "owner", "suspended"),
        text_row("human:rev", "owner", "revoked"),
    ]));
    ov.reset_counts();
    verify_active_human_owner(be, ALICE).expect("rostered active owner alice");
    verify_active_human_owner(be, "human:owner").expect("exact rostered human:owner");
    for denied in [
        "human:OWNER",
        "human:Owner",
        "human:ALICE",
        "human:admin",
        BOB,
        "human:guest",
        "human:susp",
        "human:rev",
        "human:eve",
    ] {
        let err = verify_active_human_owner(be, denied).expect_err(&format!("deny {denied}"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED);
        assert!(err.message.contains("not an active Store Owner"), "{denied}: {}", err.message);
    }
    assert_eq!(ov.node_read_count(POLICY_RBAC), 0, "0 policy:rbac reads when populated");
    assert_eq!(ov.ddl_calls.load(Ordering::SeqCst), 0);

    // Revoked actor node overrides active store_members owner row with disabled/revoked.
    ov.set_node(ALICE, Some(raw_node(ALICE, &["STATUS:SUSPENDED"], false)));
    let rev_err = verify_active_human_owner(be, ALICE).unwrap_err();
    assert!(rev_err.message.contains("disabled/revoked"), "{}", rev_err.message);
    ov.clear_nodes();

    // Even when store_members holds only revoked rows, policy:rbac is never read.
    put_rbac(&base, json!({ "enabled": true, "roster": { "owners": [ALICE] } }));
    ov.set_members(MembersOverride::Rows(vec![text_row("human:rev", "owner", "revoked")]));
    ov.reset_counts();
    assert!(verify_active_human_owner(be, ALICE).is_err());
    assert_eq!(ov.node_read_count(POLICY_RBAC), 0);

    // 4. policy:rbac StoreRoster when store_members is absent: empty roster fails closed even
    // with role:owner tag; populated roster enforces exact human:owner and revoked_tags.
    ov.set_members(MembersOverride::Passthrough);
    put_node(&base, STORE_PRINCIPAL, ALICE, &["human", "role:owner"], json!({}));
    put_rbac(&base, json!({ "enabled": true, "roster": { "owners": [], "members": {} } }));
    assert!(verify_active_human_owner(be, ALICE).is_err(), "empty StoreRoster fails closed");
    assert!(verify_active_human_owner(be, "human:owner").is_err());

    put_rbac(
        &base,
        json!({
            "enabled": true,
            "revoked_tags": ["custom:hold"],
            "roster": {
                "owners": [ALICE, "human:owner", "human:OWNER", "human:held"],
                "members": { BOB: "member", "human:admin": "admin" },
            },
        }),
    );
    put_node(&base, STORE_PRINCIPAL, "human:held", &["human", "custom:hold"], json!({}));
    verify_active_human_owner(be, ALICE).expect("roster owner alice");
    verify_active_human_owner(be, "human:owner").expect("roster exact human:owner");
    for denied in ["human:OWNER", "human:Owner", BOB, "human:admin", "human:eve"] {
        assert!(verify_active_human_owner(be, denied).is_err(), "roster deny {denied}");
    }
    let held_err = verify_active_human_owner(be, "human:held").unwrap_err();
    assert!(held_err.message.contains("disabled/revoked"), "{}", held_err.message);

    // 5. Backend error preserves E_PERMISSION_DENIED and scrubs secrets.
    ov.set_members(MembersOverride::FailTryRead(secret_err));
    let err = verify_active_human_owner(be, ALICE).unwrap_err();
    assert_eq!(err.code, E_APPROVAL_REQUIRED);
    assert!(err.message.contains("E_PERMISSION_DENIED"), "{}", err.message);
    assert!(err.message.contains(REDACTED) && !err.message.contains(&secret), "{}", err.message);
}

#[test]
fn m2_2a33a_load_and_verify_command_provenance_enforces_contract() {
    use approval_hardening_helpers::*;
    use impromptu_core::redact::REDACTED;
    use impromptu_core::state::{
        load_and_verify_command_provenance, StoreBackendExt, STORE_PRINCIPAL,
    };
    use impromptu_store::StoreEventKind;

    let base = in_memory_store();
    let (ov, store) = OverrideBackend::wrap(&base);
    let be = store.backend().as_ref();
    let put_k = StoreEventKind::NodePut.as_str();
    let add_k = StoreEventKind::NodeTagsAdded.as_str();
    let rem_k = StoreEventKind::NodeTagsRemoved.as_str();
    let del_k = StoreEventKind::NodeDeleted.as_str();

    let mk_ev = |seq: u64, kind: &str, actor: &str, target: &str, payload: Value| StoreEvent {
        seq,
        kind: kind.into(),
        actor: actor.into(),
        target: target.into(),
        payload,
        created_at: 1_000,
        client_op_id: None,
    };

    // 1. Valid unclaimed command performs 0 node_get reads on cmd.owner (even if revoked).
    let cid = "cmd:prov-1";
    let params = json!({ "k": "v" });
    let mut spec =
        AgentCommandSpec::new(cid, Handle::Agent("worker-a".into()), OP, DoorClass::TwoWay);
    spec.params = params.clone();
    spec.client_op_id = Some("op-1".into());
    commit_command(&base, ALICE, spec);
    ov.set_node(ALICE, Some(raw_node(ALICE, &["role:revoked"], false)));
    let ctx = make_prov_ctx(&store, cid, OP, DoorClass::TwoWay, WORKER_A);
    ov.reset_counts();
    let loaded = load_and_verify_command_provenance(be, &ctx, OP, &params).expect("valid v1");
    assert_eq!(loaded.version, 1);
    assert_eq!(ov.node_read_count(ALICE), 0, "must not read cmd.owner node");

    // Door, op, params, missing/deleted checks.
    let bad_door = make_prov_ctx(&store, cid, OP, DoorClass::OneWay, WORKER_A);
    let err = load_and_verify_command_provenance(be, &bad_door, OP, &params).unwrap_err();
    assert!(err.message.contains("does not match context door"), "{}", err.message);
    assert!(load_and_verify_command_provenance(be, &ctx, "other.op", &params).is_err());
    assert!(load_and_verify_command_provenance(be, &ctx, OP, &json!({ "k": "x" })).is_err());
    let missing_ctx = make_prov_ctx(&store, "cmd:missing", OP, DoorClass::TwoWay, WORKER_A);
    assert!(load_and_verify_command_provenance(be, &missing_ctx, OP, &params).is_err());

    let v1_node = base.backend().node_get(cid).unwrap().unwrap();
    let mut del_node = v1_node.clone();
    del_node.deleted = true;
    ov.set_node(cid, Some(del_node));
    assert!(load_and_verify_command_provenance(be, &ctx, OP, &params).is_err());

    // 2. Valid claimed history (v1 put -> v2 claim put -> v3 status tag remove -> v4 status tag add)
    // normalizes cmd.version back to pre_claim_version = 1 and keeps 0 owner reads.
    let base_tags = v1_node.tags.clone();
    let mut claim_body = v1_node.body.clone();
    claim_body["claimed_by"] = json!(WORKER_A);
    let mut running_tags: Vec<String> =
        base_tags.iter().filter(|t| !t.starts_with("status:")).cloned().collect();
    running_tags.push("status:running".into());
    let mut live_v4 = v1_node.clone();
    live_v4.version = 4;
    live_v4.body = claim_body.clone();
    live_v4.tags = running_tags.clone();

    let ev1 = mk_ev(
        1,
        put_k,
        ALICE,
        cid,
        json!({ "version": 1, "owner": ALICE, "tags": base_tags, "body": v1_node.body }),
    );
    let ev2 = mk_ev(
        2,
        put_k,
        WORKER_A,
        cid,
        json!({ "version": 2, "owner": ALICE, "tags": base_tags, "body": claim_body }),
    );
    let ev3 = mk_ev(
        3,
        rem_k,
        WORKER_A,
        cid,
        json!({ "version": 3, "delta": ["status:queued"], "tags": running_tags }),
    );
    let ev4 = mk_ev(
        4,
        add_k,
        WORKER_A,
        cid,
        json!({ "version": 4, "delta": ["status:running"], "tags": running_tags }),
    );
    ov.set_node(cid, Some(live_v4.clone()));
    ov.set_event_pages(cid, vec![vec![ev1.clone(), ev2.clone(), ev3.clone(), ev4.clone()]], false);
    ov.reset_counts();
    let claimed = load_and_verify_command_provenance(be, &ctx, OP, &params).expect("valid v4");
    assert_eq!(claimed.version, 1);
    assert_eq!(ov.node_read_count(ALICE), 0);

    // 3. Post-claim tag delta rejections (legacy added/removed, empty, non-status, lying tags).
    let mut extra_tags = running_tags.clone();
    extra_tags.push("tampered".into());
    for (label, bad_payload) in [
        ("legacy added", json!({ "version": 4, "added": ["status:running"], "tags": running_tags })),
        ("legacy removed", json!({ "version": 4, "removed": ["status:queued"], "tags": running_tags })),
        ("empty delta", json!({ "version": 4, "delta": [], "tags": running_tags })),
        ("non-status delta", json!({ "version": 4, "delta": ["status:running", "x"], "tags": running_tags })),
        ("lying tags", json!({ "version": 4, "delta": ["status:running"], "tags": extra_tags })),
    ] {
        let bad_ev4 = mk_ev(4, add_k, WORKER_A, cid, bad_payload);
        ov.set_event_pages(cid, vec![vec![ev1.clone(), ev2.clone(), ev3.clone(), bad_ev4]], false);
        assert!(
            load_and_verify_command_provenance(be, &ctx, OP, &params).is_err(),
            "must reject {label}"
        );
    }

    // Executor status tag without claim NodePut is rejected.
    let mut live_v2_tag = v1_node.clone();
    live_v2_tag.version = 2;
    live_v2_tag.tags = running_tags.clone();
    ov.set_node(cid, Some(live_v2_tag));
    let tag_only = mk_ev(
        2,
        add_k,
        WORKER_A,
        cid,
        json!({ "version": 2, "delta": ["status:running"], "tags": running_tags }),
    );
    ov.set_event_pages(cid, vec![vec![ev1.clone(), tag_only]], false);
    assert!(load_and_verify_command_provenance(be, &ctx, OP, &params).is_err());

    // 4. Pinned fields (including client_op_id), body_omitted, tags, owner, claimed_by,
    // whitespace-padded actors, NodeDeleted, unversioned, gap, and past-version events.
    let mut live_v2 = v1_node.clone();
    live_v2.version = 2;
    live_v2.body = claim_body.clone();
    ov.set_node(cid, Some(live_v2.clone()));

    for (field, val) in [
        ("op", json!("other.op")),
        ("door", json!("one_way")),
        ("params", json!({ "k": "tampered" })),
        ("approval", json!({ "approval_ref": "x", "approved_by": ALICE })),
        ("client_op_id", json!("op-2")),
        ("client_op_id", Value::Null),
    ] {
        let mut b = claim_body.clone();
        b[field] = val;
        let bad_ev2 = mk_ev(
            2,
            put_k,
            WORKER_A,
            cid,
            json!({ "version": 2, "owner": ALICE, "tags": base_tags, "body": b }),
        );
        ov.set_event_pages(cid, vec![vec![ev1.clone(), bad_ev2]], false);
        let err = load_and_verify_command_provenance(be, &ctx, OP, &params)
            .expect_err(&format!("must reject altered {field}"));
        assert!(err.message.contains("pinned command fields"), "{field}: {}", err.message);
    }

    let mut wrong_claim = claim_body.clone();
    wrong_claim["claimed_by"] = json!(WORKER_B);
    let bad_histories: Vec<(&str, Vec<StoreEvent>)> = vec![
        (
            "v1 body_omitted",
            vec![
                mk_ev(
                    1,
                    put_k,
                    ALICE,
                    cid,
                    json!({ "version": 1, "owner": ALICE, "tags": base_tags, "body_omitted": true }),
                ),
                ev2.clone(),
            ],
        ),
        (
            "v2 body_omitted",
            vec![
                ev1.clone(),
                mk_ev(
                    2,
                    put_k,
                    WORKER_A,
                    cid,
                    json!({ "version": 2, "owner": ALICE, "tags": base_tags, "body_omitted": true, "body": claim_body }),
                ),
            ],
        ),
        (
            "v1 pre-claimed",
            vec![
                mk_ev(
                    1,
                    put_k,
                    ALICE,
                    cid,
                    json!({ "version": 1, "owner": ALICE, "tags": base_tags, "body": claim_body }),
                ),
                ev2.clone(),
            ],
        ),
        (
            "v2 missing tags",
            vec![
                ev1.clone(),
                mk_ev(2, put_k, WORKER_A, cid, json!({ "version": 2, "owner": ALICE, "body": claim_body })),
            ],
        ),
        (
            "v2 altered tags",
            vec![
                ev1.clone(),
                mk_ev(
                    2,
                    put_k,
                    WORKER_A,
                    cid,
                    json!({ "version": 2, "owner": ALICE, "tags": extra_tags, "body": claim_body }),
                ),
            ],
        ),
        (
            "v2 altered owner",
            vec![
                ev1.clone(),
                mk_ev(
                    2,
                    put_k,
                    WORKER_A,
                    cid,
                    json!({ "version": 2, "owner": BOB, "tags": base_tags, "body": claim_body }),
                ),
            ],
        ),
        (
            "v2 altered claimed_by",
            vec![
                ev1.clone(),
                mk_ev(
                    2,
                    put_k,
                    WORKER_A,
                    cid,
                    json!({ "version": 2, "owner": ALICE, "tags": base_tags, "body": wrong_claim }),
                ),
            ],
        ),
        ("v1 padded actor", vec![mk_ev(1, put_k, " human:alice ", cid, ev1.payload.clone()), ev2.clone()]),
        ("v2 padded actor", vec![ev1.clone(), mk_ev(2, put_k, "agent:worker-a ", cid, ev2.payload.clone())]),
        ("NodeDeleted", vec![ev1.clone(), mk_ev(2, del_k, ALICE, cid, json!({ "version": 2 }))]),
        ("unversioned", vec![ev1.clone(), mk_ev(2, put_k, WORKER_A, cid, json!({}))]),
        ("duplicate v1", vec![ev1.clone(), ev1.clone()]),
        ("past loaded version", vec![ev1.clone(), ev2.clone(), ev3.clone()]),
    ];
    for (label, hist) in bad_histories {
        ov.set_event_pages(cid, vec![hist], false);
        assert!(
            load_and_verify_command_provenance(be, &ctx, OP, &params).is_err(),
            "must reject {label}"
        );
    }

    // 5. Live body/tags/claimed_by drift rejected.
    let mut drift_body = live_v2.clone();
    drift_body.body["client_op_id"] = json!("op-drift");
    let mut drift_tags = live_v2.clone();
    drift_tags.tags.push("drift".into());
    let mut drift_claim = live_v2.clone();
    drift_claim.body["claimed_by"] = Value::Null;
    for (label, node) in [
        ("live body", drift_body),
        ("live tags", drift_tags),
        ("live claimed_by", drift_claim),
    ] {
        ov.set_node(cid, Some(node));
        ov.set_event_pages(cid, vec![vec![ev1.clone(), ev2.clone()]], false);
        assert!(
            load_and_verify_command_provenance(be, &ctx, OP, &params).is_err(),
            "must reject {label}"
        );
    }

    // 6. Tightened pre-claim actor rule: non-owner human:* allowed ONLY for non-human,
    // non-store owner with DoorClass::OneWay (and never whitespace-padded).
    for (idx, (owner, door, actor, want_ok)) in [
        (WORKER_B, DoorClass::OneWay, ALICE, true),
        (WORKER_B, DoorClass::OneWay, " human:alice ", false),
        (WORKER_B, DoorClass::TwoWay, ALICE, false),
        (WORKER_B, DoorClass::OneWay, "agent:other", false),
        (STORE_PRINCIPAL, DoorClass::OneWay, ALICE, false),
        (ALICE, DoorClass::OneWay, BOB, false),
    ]
    .into_iter()
    .enumerate()
    {
        let pcid = format!("cmd:prov-pre-{idx}");
        let mut pspec = AgentCommandSpec::new(&pcid, Handle::Agent("worker-a".into()), OP, door);
        pspec.params = params.clone();
        commit_command(&base, owner, pspec);
        let pnode = base.backend().node_get(&pcid).unwrap().unwrap();
        let mut pnode_v2 = pnode.clone();
        pnode_v2.version = 2;
        let pe1 = mk_ev(
            1,
            put_k,
            owner,
            &pcid,
            json!({ "version": 1, "owner": owner, "tags": pnode.tags, "body": pnode.body }),
        );
        let pe2 = mk_ev(
            2,
            put_k,
            actor,
            &pcid,
            json!({ "version": 2, "owner": owner, "tags": pnode.tags, "body": pnode.body }),
        );
        ov.set_node(&pcid, Some(pnode_v2));
        ov.set_event_pages(&pcid, vec![vec![pe1, pe2]], false);
        let pctx = make_prov_ctx(&store, &pcid, OP, door, WORKER_A);
        let res = load_and_verify_command_provenance(be, &pctx, OP, &params);
        if want_ok {
            assert_eq!(res.expect("allowed pre-claim").version, 2);
        } else {
            assert!(res.is_err(), "must reject owner={owner} door={door:?} actor={actor:?}");
        }
    }

    // 7. Pagination (>500 events ok; stalled cursor fails closed) and secret redaction.
    ov.set_node(cid, Some(live_v2));
    let mut page1: Vec<StoreEvent> =
        (1..=500).map(|s| mk_ev(s, "custom.note", ALICE, cid, json!({}))).collect();
    page1[0] = ev1;
    let ev2_501 = mk_ev(501, put_k, WORKER_A, cid, ev2.payload.clone());
    ov.set_event_pages(cid, vec![page1.clone(), vec![ev2_501]], false);
    assert_eq!(load_and_verify_command_provenance(be, &ctx, OP, &params).unwrap().version, 1);

    let ev2_stall = mk_ev(500, put_k, WORKER_A, cid, ev2.payload);
    ov.set_event_pages(cid, vec![page1, vec![ev2_stall]], true);
    let stall_err = load_and_verify_command_provenance(be, &ctx, OP, &params).unwrap_err();
    assert!(stall_err.message.contains("did not advance past 500"), "{}", stall_err.message);

    ov.clear_events();
    let secret = format!("pw_{}", "r".repeat(16));
    ov.set_node_sequence(
        cid,
        vec![Err(format!("E_PERMISSION_DENIED postgres://u:{secret}@localhost/db"))],
    );
    let red_err = load_and_verify_command_provenance(be, &ctx, OP, &params).unwrap_err();
    assert!(red_err.message.contains("E_PERMISSION_DENIED"), "{}", red_err.message);
    assert!(red_err.message.contains(REDACTED) && !red_err.message.contains(&secret));
}

#[test]
fn m2_2a33a_verify_pinned_one_way_approval_single_read_and_floor() {
    use approval_hardening_helpers::*;
    use impromptu_core::redact::REDACTED;
    use impromptu_core::state::{
        verify_pinned_one_way_approval, PolicyRole, StoreBackendExt,
    };
    use impromptu_store::policy::ApprovalVerdict;

    let base = in_memory_store();
    seed_members(
        &base,
        &[
            (ALICE, "owner", "active"),
            ("human:owner", "owner", "active"),
            ("human:admin", "admin", "active"),
            (BOB, "member", "active"),
        ],
    );

    let cid = "cmd:pin-1";
    let aid = "approval:pin-1";
    let cmd = commit_one_way(&base, cid, WORKER_B, &format!("node:{aid}"), " human:alice ");
    let sha = sha256_hex_json(&cmd.params);
    put_node(
        &base,
        ALICE,
        aid,
        &["approval", "status:approved"],
        json!({
            "command_id": cid,
            "op": OP,
            "params_sha256": sha,
        }),
    );
    let valid_anode = base.backend().node_get(aid).unwrap().unwrap();
    let (ov, store) = OverrideBackend::wrap(&base);
    let be = store.backend().as_ref();
    let ctx = make_prov_ctx(&store, cid, &format!(" {OP} "), DoorClass::OneWay, WORKER_A);

    // 1. Single-read TOCTOU: read #1 valid + read #2 error -> passes with exactly 1 node_get,
    // returning trimmed approved_by. Read #1 unpinned + read #2 valid -> fails with 1 node_get.
    ov.set_node_sequence(
        aid,
        vec![Ok(Some(valid_anode.clone())), Err("second read forbidden".into())],
    );
    ov.reset_counts();
    let who = verify_pinned_one_way_approval(be, &ctx, &cmd, OP, &cmd.params, PolicyRole::Owner)
        .expect("single-read valid");
    assert_eq!(who, ALICE);
    assert_eq!(ov.node_read_count(aid), 1, "approval node must be read exactly once");

    let mut unpinned = valid_anode.clone();
    unpinned.body.as_object_mut().unwrap().remove("params_sha256");
    ov.set_node_sequence(aid, vec![Ok(Some(unpinned)), Ok(Some(valid_anode.clone()))]);
    ov.reset_counts();
    let err = verify_pinned_one_way_approval(be, &ctx, &cmd, OP, &cmd.params, PolicyRole::Owner)
        .unwrap_err();
    assert!(err.message.contains("missing mandatory params_sha256"), "{}", err.message);
    assert_eq!(ov.node_read_count(aid), 1, "must not re-read approval node");
    ov.clear_nodes();

    // 2. Context/command door, id, op, and params checks.
    assert!(verify_pinned_one_way_approval(
        be,
        &make_prov_ctx(&store, cid, OP, DoorClass::TwoWay, WORKER_A),
        &cmd,
        OP,
        &cmd.params,
        PolicyRole::Owner,
    )
    .is_err());
    let mut tw_cmd = cmd.clone();
    tw_cmd.door = DoorClass::TwoWay;
    assert!(
        verify_pinned_one_way_approval(be, &ctx, &tw_cmd, OP, &cmd.params, PolicyRole::Owner)
            .is_err()
    );
    assert!(verify_pinned_one_way_approval(
        be,
        &make_prov_ctx(&store, "cmd:other", OP, DoorClass::OneWay, WORKER_A),
        &cmd,
        OP,
        &cmd.params,
        PolicyRole::Owner,
    )
    .is_err());
    assert!(verify_pinned_one_way_approval(
        be,
        &make_prov_ctx(&store, cid, "other.op", DoorClass::OneWay, WORKER_A),
        &cmd,
        OP,
        &cmd.params,
        PolicyRole::Owner,
    )
    .is_err());
    assert!(
        verify_pinned_one_way_approval(be, &ctx, &cmd, "other.op", &cmd.params, PolicyRole::Owner)
            .is_err()
    );
    assert!(
        verify_pinned_one_way_approval(be, &ctx, &cmd, OP, &json!({}), PolicyRole::Owner).is_err()
    );

    // 3. Mandatory command_id/cmd_id, non-empty op, non-empty params_sha256, and min_role_floor
    // (including shadowed raw body.min_approver_role and null handling).
    let mut cmd_id_alias = valid_anode.clone();
    cmd_id_alias.body = json!({
        "cmd_id": cid,
        "op": OP,
        "params_sha256": sha,
        "min_approver_role": null,
        "approval_policy": null,
    });
    ov.set_node(aid, Some(cmd_id_alias));
    assert_eq!(
        verify_pinned_one_way_approval(be, &ctx, &cmd, OP, &cmd.params, PolicyRole::Owner).unwrap(),
        ALICE
    );

    for (label, body) in [
        ("missing cmd_id", json!({ "op": OP, "params_sha256": sha })),
        ("wrong cmd_id", json!({ "cmd_id": "cmd:other", "op": OP, "params_sha256": sha })),
        ("missing op", json!({ "command_id": cid, "params_sha256": sha })),
        ("empty op", json!({ "command_id": cid, "op": "  ", "params_sha256": sha })),
        ("non-string op", json!({ "command_id": cid, "op": 9, "params_sha256": sha })),
        ("wrong op", json!({ "command_id": cid, "op": "other.op", "params_sha256": sha })),
        ("empty sha", json!({ "command_id": cid, "op": OP, "params_sha256": " " })),
        ("non-string sha", json!({ "command_id": cid, "op": OP, "params_sha256": true })),
        ("wrong sha", json!({ "command_id": cid, "op": OP, "params_sha256": "00" })),
        (
            "top admin < owner",
            json!({ "command_id": cid, "op": OP, "params_sha256": sha, "min_approver_role": "admin" }),
        ),
        (
            "top non-string",
            json!({ "command_id": cid, "op": OP, "params_sha256": sha, "min_approver_role": 123 }),
        ),
        (
            "top invalid",
            json!({ "command_id": cid, "op": OP, "params_sha256": sha, "min_approver_role": "bogus" }),
        ),
        (
            "nested member < owner",
            json!({ "command_id": cid, "op": OP, "params_sha256": sha, "approval_policy": { "min_approver_role": "member" } }),
        ),
        (
            "shadowed top member",
            json!({ "command_id": cid, "op": OP, "params_sha256": sha, "min_approver_role": "member", "approval_policy": { "min_approver_role": "owner" } }),
        ),
        (
            "shadowed top non-string",
            json!({ "command_id": cid, "op": OP, "params_sha256": sha, "min_approver_role": 123, "approval_policy": { "min_approver_role": "owner" } }),
        ),
        (
            "shadowed top invalid",
            json!({ "command_id": cid, "op": OP, "params_sha256": sha, "min_approver_role": "bogus", "approval_policy": { "min_approver_role": "owner" } }),
        ),
    ] {
        let mut n = valid_anode.clone();
        n.body = body;
        ov.set_node(aid, Some(n));
        ov.reset_counts();
        let err = verify_pinned_one_way_approval(be, &ctx, &cmd, OP, &cmd.params, PolicyRole::Owner)
            .expect_err(&format!("must reject {label}"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{label}");
        if label.starts_with("top ") || label.starts_with("nested ") || label.starts_with("shadowed ") {
            assert!(
                err.message.contains("min_approver_role")
                    || err.message.contains("invalid policy role"),
                "{label}: expected min_approver_role error, got '{}'",
                err.message
            );
        }
        assert_eq!(ov.node_read_count(aid), 1, "{label}: single read");
    }
    ov.clear_nodes();

    // 4. Lower floor (Admin): accepts active Admin on pinned node with min_approver_role=admin,
    // rejects Member and min_approver_role=member, and STILL requires Owner on inline approval.
    let adm_cmd =
        commit_one_way(&base, "cmd:pin-adm", WORKER_B, "approval:pin-adm", "human:admin");
    put_node(
        &base,
        "human:admin",
        "approval:pin-adm",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:pin-adm",
            "op": OP,
            "params_sha256": sha256_hex_json(&adm_cmd.params),
            "min_approver_role": "admin",
        }),
    );
    let adm_ctx = make_prov_ctx(&store, "cmd:pin-adm", OP, DoorClass::OneWay, WORKER_A);
    assert_eq!(
        verify_pinned_one_way_approval(
            be,
            &adm_ctx,
            &adm_cmd,
            OP,
            &adm_cmd.params,
            PolicyRole::Admin,
        )
        .unwrap(),
        "human:admin"
    );
    assert!(verify_pinned_one_way_approval(
        be,
        &adm_ctx,
        &adm_cmd,
        OP,
        &adm_cmd.params,
        PolicyRole::Owner,
    )
    .is_err());

    let mem_cmd = commit_one_way(&base, "cmd:pin-mem", WORKER_B, "approval:pin-mem", BOB);
    put_node(
        &base,
        BOB,
        "approval:pin-mem",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:pin-mem",
            "op": OP,
            "params_sha256": sha256_hex_json(&mem_cmd.params),
            "min_approver_role": "member",
        }),
    );
    let mem_ctx = make_prov_ctx(&store, "cmd:pin-mem", OP, DoorClass::OneWay, WORKER_A);
    assert!(verify_pinned_one_way_approval(
        be,
        &mem_ctx,
        &mem_cmd,
        OP,
        &mem_cmd.params,
        PolicyRole::Admin,
    )
    .is_err());

    let inline_adm =
        commit_one_way(&base, "cmd:pin-in-adm", "human:admin", "inline-ok", "human:admin");
    let inline_adm_ctx = make_prov_ctx(&store, "cmd:pin-in-adm", OP, DoorClass::OneWay, WORKER_A);
    let in_err = verify_pinned_one_way_approval(
        be,
        &inline_adm_ctx,
        &inline_adm,
        OP,
        &inline_adm.params,
        PolicyRole::Admin,
    )
    .unwrap_err();
    assert!(in_err.message.contains("lacks role owner"), "{}", in_err.message);

    let inline_own = commit_one_way(&base, "cmd:pin-in-own", ALICE, "inline-ok", ALICE);
    let inline_own_ctx = make_prov_ctx(&store, "cmd:pin-in-own", OP, DoorClass::OneWay, WORKER_A);
    ov.reset_counts();
    assert_eq!(
        verify_pinned_one_way_approval(
            be,
            &inline_own_ctx,
            &inline_own,
            OP,
            &inline_own.params,
            PolicyRole::Admin,
        )
        .unwrap(),
        ALICE
    );
    assert_eq!(ov.node_read_count("inline-ok"), 1);

    // 5. Vote-node pinned path: exact approved_by passes (1 read); non-canonical casing
    // (human:ALICE unrostered in exact-PK store_members, and human:OWNER) fails closed.
    for (tag, voter, approved_by, want_ok) in [
        ("alice-ok", ALICE, ALICE, true),
        ("alice-upper", ALICE, "human:ALICE", false),
        ("owner-ok", "human:owner", "human:owner", true),
        ("owner-upper", "human:owner", "human:OWNER", false),
    ] {
        let vcid = format!("cmd:pin-v-{tag}");
        let vaid = format!("approval:pin-v-{tag}");
        let vcmd = commit_one_way(&base, &vcid, WORKER_B, &vaid, approved_by);
        put_node(
            &base,
            voter,
            &vaid,
            &["approval", "status:approved"],
            json!({
                "command_id": vcid,
                "op": OP,
                "params_sha256": sha256_hex_json(&vcmd.params),
                "approval_policy": {
                    "rule": "first",
                    "min_approver_role": "owner",
                    "candidate_approvers": [voter],
                },
            }),
        );
        commit_vote(&base, &vaid, voter, &vcmd, ApprovalVerdict::Approve);
        let vctx = make_prov_ctx(&store, &vcid, OP, DoorClass::OneWay, WORKER_A);
        ov.reset_counts();
        let res =
            verify_pinned_one_way_approval(be, &vctx, &vcmd, OP, &vcmd.params, PolicyRole::Owner);
        assert_eq!(ov.node_read_count(&vaid), 1, "{tag}: single read");
        if want_ok {
            assert_eq!(res.expect(tag), approved_by);
        } else {
            assert!(res.is_err(), "must reject {tag}");
        }
    }

    // 6. Error redaction preserves E_PERMISSION_DENIED and scrubs secrets.
    let secret = format!("pw_{}", "s".repeat(16));
    ov.set_node_sequence(
        aid,
        vec![Err(format!("E_PERMISSION_DENIED postgres://u:{secret}@localhost/db"))],
    );
    let red_err =
        verify_pinned_one_way_approval(be, &ctx, &cmd, OP, &cmd.params, PolicyRole::Owner)
            .unwrap_err();
    assert!(red_err.message.contains("E_PERMISSION_DENIED"), "{}", red_err.message);
    assert!(red_err.message.contains(REDACTED) && !red_err.message.contains(&secret));
}

#[tokio::test]
async fn m2_2a33a_command_executor_e2e_provenance_and_pinned_approval() {
    use approval_hardening_helpers::*;
    use impromptu_core::state::{
        load_and_verify_command_provenance, resolve_command_backend,
        verify_pinned_one_way_approval, verify_principal_not_revoked, PolicyRole,
    };

    struct VerifiedHandler {
        seen: Arc<Mutex<Option<(u64, String)>>>,
    }

    impl CommandHandler for VerifiedHandler {
        fn op(&self) -> &str {
            OP
        }
        fn min_door(&self) -> DoorClass {
            DoorClass::OneWay
        }
        fn execute<'a>(
            &'a self,
            ctx: &'a CommandContext,
            params: Value,
        ) -> RefFut<'a, Result<Value, AgentCommandError>> {
            Box::pin(async move {
                let be = resolve_command_backend(&ctx.store);
                let cmd = load_and_verify_command_provenance(be.as_ref(), ctx, OP, &params)?;
                verify_principal_not_revoked(be.as_ref(), &cmd.owner)?;
                let approved_by = verify_pinned_one_way_approval(
                    be.as_ref(),
                    ctx,
                    &cmd,
                    OP,
                    &params,
                    PolicyRole::Owner,
                )?;
                *self.seen.lock().unwrap() = Some((cmd.version, approved_by.clone()));
                Ok(json!({ "approved_by": approved_by }))
            })
        }
    }

    let store = in_memory_store();
    seed_members(&store, &[("human:owner", "owner", "active")]);
    let cmd = commit_one_way(
        &store,
        "cmd:pin-e2e",
        "human:owner",
        "approval:pin-e2e",
        " human:owner ",
    );
    put_node(
        &store,
        "human:owner",
        "approval:pin-e2e",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:pin-e2e",
            "op": OP,
            "params_sha256": sha256_hex_json(&cmd.params),
        }),
    );

    let seen = Arc::new(Mutex::new(None));
    let mut reg = DefaultCommandHandlerRegistry::new();
    reg.register(Arc::new(VerifiedHandler { seen: Arc::clone(&seen) })).unwrap();
    let exec = make_executor(&store, "worker-a", WORKER_A, Some("worker"), "boot-e2e", Arc::new(reg));
    let stop = CancellationToken::new();
    let out = exec.process_command("cmd:pin-e2e", &stop).await.unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        Some((1, "human:owner".to_string())),
        "outcome={out:?}"
    );
    let done = read_command(&store, "cmd:pin-e2e");
    assert_eq!(done.status, AgentCommandStatus::Succeeded);
}
