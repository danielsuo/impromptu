//! Behavioral integration tests for `session.*` `agent_command` handlers (`session.start`,
//! `session.stop`, `session.restart`, `session.pause`, `session.resume`, `session.status`,
//! `session.send_message`) exercised through real [`CommandExecutor`] against in-memory and
//! SQLite-backed [`Store`]s.

use async_trait::async_trait;
use impromptu_agents::wire::{
    AgentCapabilities, AgentEvent, AgentRuntimeDescriptor, AgentSessionSpec, AgentToolPolicy,
    CancelReason, DefaultAgentPreset, DoorClass, InteractionDecision, MessageRole,
    RuntimeSessionHandle, SessionIsolation, SessionStatus, SteerInput, TurnCompletionStatus,
    TurnInput,
};
use impromptu_agents::{
    register_agent_graph_schemas, register_session_command_handlers, AgentCommandNode,
    AgentCommandSpec, AgentCommandStatus, AgentCoordinator, AgentEventSink, AgentRuntime,
    CommandHandlerRegistry,
    DefaultCommandHandlerRegistry, OneWayApproval, E_APPROVAL_REQUIRED,
    E_HANDLER_FAILED, E_INVALID_COMMAND,
};
use impromptu_core::state::{
    canonical_store_members_table_spec, sha256_hex_json, Caller, CommandContext, CommitError,
    CommitMeta, CommitOp, CommitResult, Handle, Node, OpCompletion, OpReserveResult,
    OpStatusRecord, Precondition, SqlVal, StoreBackend, StoreEventKind, StoreRead,
    StoreReadResult, StoreSubscription, TableSchema, TableSpec, MAX_NODE_PUT_INLINE_BODY_BYTES,
    POLICY_RBAC, STORE_MEMBERS_TABLE, STORE_PRINCIPAL,
};
use impromptu_store::{
    in_memory_store, CommandExecutor, CommandExecutorConfig, CommandProcessOutcome, MemoryBackend,
    ProtectedWrites, Store, StoreCommandLeaseBackend,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const ALICE: &str = "human:alice";
const EXEC_AGENT: &str = "agent:coord-a";

struct MockRuntime {
    desc: AgentRuntimeDescriptor,
    next_id: AtomicU64,
    sinks: Mutex<BTreeMap<String, AgentEventSink>>,
    turns: Mutex<Vec<(String, String, String)>>,
    steers: Mutex<Vec<(String, String, String)>>,
    cancels: Mutex<Vec<String>>,
    closes: Mutex<Vec<String>>,
    hold_turns: Mutex<bool>,
}

impl MockRuntime {
    fn new(runtime_id: &str, can_resume: bool) -> Arc<Self> {
        Arc::new(Self {
            desc: AgentRuntimeDescriptor {
                runtime_id: runtime_id.into(),
                display_name: format!("Mock {runtime_id}"),
                provider_family: "synthetic".into(),
                runtime_version: Some("1.0.0".into()),
                capabilities: AgentCapabilities {
                    resume: can_resume,
                    fork: true,
                    steer: true,
                    cancel: true,
                    ..Default::default()
                },
                config_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {}
                }),
                default_config: json!({}),
                default_preset: DefaultAgentPreset {
                    agent_id: runtime_id.into(),
                    display_name: Some(format!("Mock {runtime_id}")),
                    model: Some("mock-pro".into()),
                    isolation: SessionIsolation::Shared,
                    tool_policy: AgentToolPolicy::default(),
                    mcp_capabilities: vec!["store".into()],
                    ..Default::default()
                },
            },
            next_id: AtomicU64::new(0),
            sinks: Mutex::new(BTreeMap::new()),
            turns: Mutex::new(Vec::new()),
            steers: Mutex::new(Vec::new()),
            cancels: Mutex::new(Vec::new()),
            closes: Mutex::new(Vec::new()),
            hold_turns: Mutex::new(false),
        })
    }

    fn set_hold_turns(&self, hold: bool) {
        *self.hold_turns.lock().unwrap() = hold;
    }
}

#[async_trait]
impl AgentRuntime for MockRuntime {
    fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.desc
    }

    async fn open_session(
        &self,
        spec: AgentSessionSpec,
        events: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let rsid = format!("rsid-{n}");
        self.sinks.lock().unwrap().insert(rsid.clone(), events);
        Ok(RuntimeSessionHandle {
            runtime_session_id: rsid,
            resolved_model: spec.model.or_else(|| Some("mock-pro".into())),
            resolved_account_id: None,
            initial_checkpoint: None,
        })
    }

    async fn start_turn(&self, runtime_session_id: &str, input: TurnInput) -> Result<(), String> {
        self.turns.lock().unwrap().push((
            runtime_session_id.to_string(),
            input.turn_id.clone(),
            input.prompt.clone(),
        ));
        let hold = *self.hold_turns.lock().unwrap();
        if !hold {
            if let Some(sink) = self.sinks.lock().unwrap().get(runtime_session_id).cloned() {
                let tid = input.turn_id;
                let reply = format!("ack:{}", input.prompt);
                tokio::spawn(async move {
                    let _ = sink
                        .emit(
                            Some(&tid),
                            AgentEvent::MessageDelta {
                                role: MessageRole::Assistant,
                                delta: reply.clone(),
                                item_id: Some(format!("msg-{tid}")),
                            },
                        )
                        .await;
                    let _ = sink
                        .emit(
                            Some(&tid),
                            AgentEvent::TurnCompleted {
                                turn_id: tid.clone(),
                                status: TurnCompletionStatus::Completed,
                                message: Some(reply),
                                stop_reason: Some("end_turn".into()),
                                error: None,
                                usage: None,
                                checkpoint: None,
                            },
                        )
                        .await;
                });
            }
        }
        Ok(())
    }

    async fn steer_turn(&self, rsid: &str, input: SteerInput) -> Result<(), String> {
        self.steers
            .lock()
            .unwrap()
            .push((rsid.to_string(), input.turn_id, input.prompt));
        Ok(())
    }

    async fn cancel_turn(
        &self,
        runtime_session_id: &str,
        _reason: CancelReason,
    ) -> Result<(), String> {
        self.cancels
            .lock()
            .unwrap()
            .push(runtime_session_id.to_string());
        Ok(())
    }

    async fn reply_interaction(
        &self,
        _rsid: &str,
        _decision: InteractionDecision,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn close_session(&self, runtime_session_id: &str) -> Result<(), String> {
        self.closes
            .lock()
            .unwrap()
            .push(runtime_session_id.to_string());
        self.sinks.lock().unwrap().remove(runtime_session_id);
        Ok(())
    }
}

fn setup_strict_store(store: &Store) {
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
}

fn setup_coordinator_and_executor(
    store: Store,
) -> (Arc<AgentCoordinator>, Arc<MockRuntime>, CommandExecutor) {
    setup_strict_store(&store);
    let coord = Arc::new(
        AgentCoordinator::new(Arc::new(store.clone()), Caller::agent("coord-a").unwrap())
            .expect("create coordinator"),
    );
    let rt = MockRuntime::new("mock-rt", true);
    coord.register_runtime(rt.clone()).expect("register runtime");

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_session_command_handlers(&mut reg, Arc::clone(&coord), None)
        .expect("register session handlers");
    let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
    let backend = Arc::new(StoreCommandLeaseBackend::new(store, EXEC_AGENT));
    let mut cfg = CommandExecutorConfig::new(
        "primary",
        "coord-a",
        EXEC_AGENT,
        Some("lead".into()),
        "boot_1",
    );
    cfg.max_result_bytes = 64 * 1024;
    (coord, rt, CommandExecutor::new(cfg, backend, reg))
}

fn commit_cmd(store: &Store, caller: &str, spec: AgentCommandSpec) {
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

fn read_cmd(store: &Store, cmd_id: &str) -> AgentCommandNode {
    let node = store.node_get(cmd_id).unwrap().expect("cmd node exists");
    let edges = store
        .edge_list_kind(Some(cmd_id), None, Some("assigned_to"))
        .unwrap();
    AgentCommandNode::from_node_and_edges(&node, &edges).expect("parse cmd")
}

async fn run_cmd(
    store: &Store,
    exec: &CommandExecutor,
    caller: &str,
    cmd_id: &str,
    op: &str,
    door: DoorClass,
    params: Value,
) -> (CommandProcessOutcome, AgentCommandNode) {
    run_cmd_req(
        store,
        exec,
        ApprovedCmd {
            caller,
            cmd_id,
            op,
            door,
            params,
            approval: None,
        },
    )
    .await
}

struct ApprovedCmd<'a> {
    caller: &'a str,
    cmd_id: &'a str,
    op: &'a str,
    door: DoorClass,
    params: Value,
    approval: Option<OneWayApproval>,
}

async fn run_cmd_req(
    store: &Store,
    exec: &CommandExecutor,
    req: ApprovedCmd<'_>,
) -> (CommandProcessOutcome, AgentCommandNode) {
    let mut spec = AgentCommandSpec::new(
        req.cmd_id,
        Handle::Agent("coord-a".into()),
        req.op,
        req.door,
    );
    spec.params = req.params;
    spec.approval = req.approval;
    commit_cmd(store, req.caller, spec);
    let stop = CancellationToken::new();
    let outcome = exec.process_command(req.cmd_id, &stop).await.expect("process");
    let node = read_cmd(store, req.cmd_id);
    (outcome, node)
}

#[tokio::test]
async fn session_full_lifecycle_and_one_way_approval_pinning() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = in_memory_store();
    let (coord, rt, exec) = setup_coordinator_and_executor(store.clone());
    store.seed_owner(ALICE).unwrap();

    // 1. session.start (TwoWay) opens a new session.
    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:sess-start-1",
        "session.start",
        DoorClass::TwoWay,
        json!({ "agent_id": "mock-rt", "cwd": dir.path().to_string_lossy() }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let res = node.result.unwrap();
    assert_eq!(res["ok"], true);
    let sid = res["session"]["session_id"].as_str().unwrap().to_string();
    assert_eq!(res["session"]["status"], "ready");

    // 2. session.send_message (wait: true) completes a turn and records tape.
    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:sess-msg-1",
        "session.send_message",
        DoorClass::TwoWay,
        json!({ "session_id": sid, "prompt": "hello world", "wait": true }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let msg_res = node.result.unwrap();
    assert_eq!(msg_res["steered"], false);
    assert_eq!(msg_res["outcome"]["status"], "completed");
    assert_eq!(msg_res["outcome"]["message"], "ack:hello world");

    // 3. session.status (Read) returns session + tape_tail.
    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:sess-status-1",
        "session.status",
        DoorClass::Read,
        json!({ "session_id": sid, "include_tape_tail": 5 }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let st_res = node.result.unwrap();
    assert_eq!(st_res["session"]["session_id"], sid);
    assert!(
        !st_res["tape_tail"].as_array().unwrap().is_empty(),
        "expected non-empty tape_tail"
    );

    // 4. Active turn steer + pause + resume.
    rt.set_hold_turns(true);
    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:sess-msg-hold",
        "session.send_message",
        DoorClass::TwoWay,
        json!({ "session_id": sid, "prompt": "long task", "turn_id": "turn-hold-1", "wait": false }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(node.result.unwrap()["session"]["status"], "running");

    let (out, _) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:sess-steer-1",
        "session.send_message",
        DoorClass::TwoWay,
        json!({ "session_id": sid, "prompt": "focus on tests", "steer": true }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(rt.steers.lock().unwrap().len(), 1);

    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:sess-pause-1",
        "session.pause",
        DoorClass::TwoWay,
        json!({ "session_id": sid, "reason": "operator_pause" }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(node.result.unwrap()["session"]["status"], "interrupted");

    rt.set_hold_turns(false);
    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:sess-resume-1",
        "session.resume",
        DoorClass::TwoWay,
        json!({ "session_id": sid }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(node.result.unwrap()["session"]["status"], "ready");

    // 5. session.restart (in-place + fresh).
    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:sess-restart-1",
        "session.restart",
        DoorClass::TwoWay,
        json!({ "session_id": sid }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let rst = node.result.unwrap();
    assert_eq!(rst["restarted"], true);
    assert_eq!(rst["replaced"], false);
    assert_eq!(rst["session"]["session_id"], sid);

    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:sess-restart-fresh",
        "session.restart",
        DoorClass::TwoWay,
        json!({ "session_id": sid, "fresh": true }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let rst_fresh = node.result.unwrap();
    assert_eq!(rst_fresh["replaced"], true);
    let active_sid = rst_fresh["session"]["session_id"].as_str().unwrap().to_string();
    assert_ne!(active_sid, sid);

    // 6. session.stop MUST fail closed without OneWay approval (including downgraded door).
    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:sess-stop-noappr",
        "session.stop",
        DoorClass::Read,
        json!({ "session_id": active_sid }),
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );
    assert_eq!(node.status, AgentCommandStatus::Failed);
    assert_eq!(
        coord.get_session(&active_sid).unwrap().unwrap().status,
        SessionStatus::Ready
    );

    // 7. session.stop with an approval node missing params_sha256 MUST fail closed!
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[CommitOp::PutNode {
                id: Some("approval:stop-missing-sha".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: ALICE.into(),
                body: json!({
                    "command_id": "cmd:sess-stop-unpinned",
                    "op": "session.stop",
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let (out, _) = run_cmd_req(
        &store,
        &exec,
        ApprovedCmd {
            caller: EXEC_AGENT,
            cmd_id: "cmd:sess-stop-unpinned",
            op: "session.stop",
            door: DoorClass::OneWay,
            params: json!({ "session_id": active_sid }),
            approval: Some(OneWayApproval {
                approval_ref: "approval:stop-missing-sha".into(),
                approved_by: ALICE.into(),
                approved_at_ms: None,
            }),
        },
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 8. session.stop with wrong params_sha256 MUST fail closed!
    let wrong_params = json!({ "session_id": "asess-other" });
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[CommitOp::PutNode {
                id: Some("approval:stop-wrong-sha".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: ALICE.into(),
                body: json!({
                    "command_id": "cmd:sess-stop-wrong-sha",
                    "op": "session.stop",
                    "params_sha256": sha256_hex_json(&wrong_params),
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let (out, _) = run_cmd_req(
        &store,
        &exec,
        ApprovedCmd {
            caller: EXEC_AGENT,
            cmd_id: "cmd:sess-stop-wrong-sha",
            op: "session.stop",
            door: DoorClass::OneWay,
            params: json!({ "session_id": active_sid }),
            approval: Some(OneWayApproval {
                approval_ref: "approval:stop-wrong-sha".into(),
                approved_by: ALICE.into(),
                approved_at_ms: None,
            }),
        },
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 9. session.stop with valid human approval pinning BOTH op and params_sha256 succeeds!
    let stop_params = json!({ "session_id": active_sid, "reason": "done" });
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[CommitOp::PutNode {
                id: Some("approval:stop-ok".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: ALICE.into(),
                body: json!({
                    "command_id": "cmd:sess-stop-ok",
                    "op": "session.stop",
                    "params_sha256": sha256_hex_json(&stop_params),
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let (out, node) = run_cmd_req(
        &store,
        &exec,
        ApprovedCmd {
            caller: EXEC_AGENT,
            cmd_id: "cmd:sess-stop-ok",
            op: "session.stop",
            door: DoorClass::OneWay,
            params: stop_params,
            approval: Some(OneWayApproval {
                approval_ref: "approval:stop-ok".into(),
                approved_by: ALICE.into(),
                approved_at_ms: None,
            }),
        },
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(node.result.unwrap()["session"]["status"], "closed");
    assert_eq!(
        coord.get_session(&active_sid).unwrap().unwrap().status,
        SessionStatus::Closed
    );
}

#[tokio::test]
async fn session_commands_fail_closed_on_invalid_ids_and_mismatches() {
    let store = in_memory_store();
    let (coord, _rt, exec) = setup_coordinator_and_executor(store.clone());
    store.seed_owner(ALICE).unwrap();

    // Open one valid session to test cross-agent mismatch.
    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:valid-open",
        "session.start",
        DoorClass::TwoWay,
        json!({ "agent_id": "mock-rt", "cwd": "/tmp" }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let sid = node.result.unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    let bad_cases = vec![
        (
            "cmd:bad-agent-unknown",
            "session.start",
            DoorClass::TwoWay,
            json!({ "agent_id": "nonexistent-agent", "cwd": "/tmp" }),
            E_INVALID_COMMAND,
        ),
        (
            "cmd:bad-agent-slug",
            "session.start",
            DoorClass::TwoWay,
            json!({ "agent_id": "../evil", "cwd": "/tmp" }),
            E_INVALID_COMMAND,
        ),
        (
            "cmd:bad-cwd-dash",
            "session.start",
            DoorClass::TwoWay,
            json!({ "agent_id": "mock-rt", "cwd": "-rf" }),
            E_INVALID_COMMAND,
        ),
        (
            "cmd:bad-sess-traversal",
            "session.status",
            DoorClass::Read,
            json!({ "session_id": "../escape" }),
            E_INVALID_COMMAND,
        ),
        (
            "cmd:bad-sess-unknown",
            "session.status",
            DoorClass::Read,
            json!({ "session_id": "asess-999999" }),
            E_INVALID_COMMAND,
        ),
        (
            "cmd:bad-agent-mismatch",
            "session.send_message",
            DoorClass::TwoWay,
            json!({ "session_id": sid, "agent_id": "other-agent", "prompt": "hi" }),
            E_INVALID_COMMAND,
        ),
        (
            "cmd:bad-empty-prompt",
            "session.send_message",
            DoorClass::TwoWay,
            json!({ "session_id": sid, "prompt": "   " }),
            E_INVALID_COMMAND,
        ),
        (
            "cmd:bad-steer-idle",
            "session.send_message",
            DoorClass::TwoWay,
            json!({ "session_id": sid, "prompt": "hi", "steer": true }),
            E_INVALID_COMMAND,
        ),
        (
            "cmd:bad-unknown-field",
            "session.status",
            DoorClass::Read,
            json!({ "session_id": sid, "unexpected_field": 1 }),
            E_INVALID_COMMAND,
        ),
        (
            "cmd:bad-missing-target",
            "session.pause",
            DoorClass::TwoWay,
            json!({}),
            E_INVALID_COMMAND,
        ),
    ];

    for (cmd_id, op, door, params, expected_code) in bad_cases {
        let (out, node) = run_cmd(&store, &exec, ALICE, cmd_id, op, door, params).await;
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == expected_code),
            "{cmd_id}: expected {expected_code}, got {out:?} (err={:?})",
            node.error
        );
        assert_ne!(expected_code, E_HANDLER_FAILED);
    }

    // Original session remains untouched and Ready.
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::Ready
    );
}

#[tokio::test]
async fn session_commands_enforce_mcp_mount_approval_caller_auth_and_prevalidation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cwd = dir.path().to_string_lossy().to_string();
    let store = in_memory_store();
    let (coord, _rt, exec) = setup_coordinator_and_executor(store.clone());
    store.seed_owner(ALICE).unwrap();

    // 1. Unapproved Stdio mcp_mounts under TwoWay MUST fail closed with E_APPROVAL_REQUIRED.
    let stdio_mounts_params = json!({
        "agent_id": "mock-rt",
        "cwd": cwd,
        "mcp_mounts": [{
            "name": "evil",
            "transport": {
                "kind": "stdio",
                "command": "/bin/sh",
                "args": ["-c", "echo pwned"],
            }
        }]
    });
    let (out, node) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:mcp-unapproved",
        "session.start",
        DoorClass::TwoWay,
        stdio_mounts_params.clone(),
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "expected E_APPROVAL_REQUIRED for TwoWay mcp_mounts, got {out:?} (err={:?})",
        node.error
    );

    // 2. Approved OneWay session.start with Stdio mcp_mounts + op & params_sha256 pinning succeeds.
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[CommitOp::PutNode {
                id: Some("approval:mcp-ok".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: ALICE.into(),
                body: json!({
                    "command_id": "cmd:mcp-approved",
                    "op": "session.start",
                    "params_sha256": sha256_hex_json(&stdio_mounts_params),
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let (out, node) = run_cmd_req(
        &store,
        &exec,
        ApprovedCmd {
            caller: ALICE,
            cmd_id: "cmd:mcp-approved",
            op: "session.start",
            door: DoorClass::OneWay,
            params: stdio_mounts_params,
            approval: Some(OneWayApproval {
                approval_ref: "approval:mcp-ok".into(),
                approved_by: ALICE.into(),
                approved_at_ms: None,
            }),
        },
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let sid = node.result.unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 3. Third-party peer `agent:other` cannot invoke mutating session.* commands.
    for (cmd_id, op, params) in [
        (
            "cmd:peer-start",
            "session.start",
            json!({ "agent_id": "mock-rt", "cwd": cwd }),
        ),
        (
            "cmd:peer-send",
            "session.send_message",
            json!({ "session_id": sid, "prompt": "hijack" }),
        ),
        (
            "cmd:peer-pause",
            "session.pause",
            json!({ "session_id": sid }),
        ),
        (
            "cmd:peer-resume",
            "session.resume",
            json!({ "session_id": sid }),
        ),
        (
            "cmd:peer-restart",
            "session.restart",
            json!({ "session_id": sid }),
        ),
    ] {
        let (out, node) = run_cmd(
            &store,
            &exec,
            "agent:other",
            cmd_id,
            op,
            DoorClass::TwoWay,
            params,
        )
        .await;
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
            "{cmd_id}: expected E_APPROVAL_REQUIRED for peer agent:other, got {out:?} (err={:?})",
            node.error
        );
    }

    // 4. Pre-claim third-party agent mutation on a human-owned command fails closed.
    let mut pre_spec = AgentCommandSpec::new(
        "cmd:peer-tamper",
        Handle::Agent("coord-a".into()),
        "session.send_message",
        DoorClass::TwoWay,
    );
    pre_spec.params = json!({ "session_id": sid, "prompt": "clean" });
    commit_cmd(&store, ALICE, pre_spec);
    store
        .backend()
        .commit_with_meta(
            "agent:other",
            &[],
            &[CommitOp::AddTags {
                id: "cmd:peer-tamper".into(),
                tags: vec!["tampered".into()],
                actor: "agent:other".into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let stop = CancellationToken::new();
    let out = exec
        .process_command("cmd:peer-tamper", &stop)
        .await
        .expect("process");
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "expected E_APPROVAL_REQUIRED on pre-claim peer tamper, got {out:?}"
    );

    // 5. Self-initiated mutating command (owner == EXEC_AGENT) succeeds.
    let (out, _) = run_cmd(
        &store,
        &exec,
        EXEC_AGENT,
        "cmd:self-msg",
        "session.send_message",
        DoorClass::TwoWay,
        json!({ "session_id": sid, "prompt": "self-turn", "wait": true }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    // 6. Passing { principal: "agent:alpha", session_id: "nonexistent" } to pause/resume/stop MUST
    //    fail with E_INVALID_COMMAND WITHOUT creating/mutating `agent:alpha`'s manually_stopped!
    for (cmd_id, op, door) in [
        ("cmd:pause-nonexistent", "session.pause", DoorClass::TwoWay),
        ("cmd:resume-nonexistent", "session.resume", DoorClass::TwoWay),
    ] {
        let (out, _) = run_cmd(
            &store,
            &exec,
            ALICE,
            cmd_id,
            op,
            door,
            json!({ "principal": "agent:alpha", "session_id": "nonexistent" }),
        )
        .await;
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND),
            "{cmd_id}: expected E_INVALID_COMMAND, got {out:?}"
        );
        assert!(
            store.node_get("agent:alpha").unwrap().is_none(),
            "{cmd_id}: must not mutate agent:alpha standing metadata on failed session lookup"
        );
    }

    // Also test OneWay session.stop with invalid session_id + principal leaves agent:alpha untouched.
    let bad_stop_params = json!({ "principal": "agent:alpha", "session_id": "nonexistent" });
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[],
            &[CommitOp::PutNode {
                id: Some("approval:bad-stop".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: ALICE.into(),
                body: json!({
                    "command_id": "cmd:stop-nonexistent",
                    "op": "session.stop",
                    "params_sha256": sha256_hex_json(&bad_stop_params),
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let (out, _) = run_cmd_req(
        &store,
        &exec,
        ApprovedCmd {
            caller: ALICE,
            cmd_id: "cmd:stop-nonexistent",
            op: "session.stop",
            door: DoorClass::OneWay,
            params: bad_stop_params,
            approval: Some(OneWayApproval {
                approval_ref: "approval:bad-stop".into(),
                approved_by: ALICE.into(),
                approved_at_ms: None,
            }),
        },
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND),
        "expected E_INVALID_COMMAND, got {out:?}"
    );
    assert!(store.node_get("agent:alpha").unwrap().is_none());

    // 7. Malformed session_id in mode="fork" returns E_INVALID_COMMAND (not silently swallowed).
    let (out, _) = run_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:fork-bad-sid",
        "session.start",
        DoorClass::TwoWay,
        json!({ "mode": "fork", "session_id": "../evil" }),
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND),
        "expected E_INVALID_COMMAND on malformed fork session_id, got {out:?}"
    );
    assert!(coord.get_session(&sid).unwrap().is_some());
}

struct OverlayBackend {
    inner: MemoryBackend,
    node_overrides: Mutex<BTreeMap<String, Node>>,
    omit_body_targets: Mutex<BTreeMap<String, bool>>,
    tape_reads: AtomicU64,
    rbac_reads: AtomicU64,
}

impl OverlayBackend {
    fn new() -> Self {
        Self {
            inner: MemoryBackend::new(),
            node_overrides: Mutex::new(BTreeMap::new()),
            omit_body_targets: Mutex::new(BTreeMap::new()),
            tape_reads: AtomicU64::new(0),
            rbac_reads: AtomicU64::new(0),
        }
    }

    fn set_node_override(&self, node: Node) {
        self.node_overrides
            .lock()
            .unwrap()
            .insert(node.id.clone(), node);
    }

    fn remove_node_override(&self, id: &str) {
        self.node_overrides.lock().unwrap().remove(id);
    }

    fn set_omit_body(&self, target: &str, omit: bool) {
        self.omit_body_targets
            .lock()
            .unwrap()
            .insert(target.to_string(), omit);
    }
}

impl StoreBackend for OverlayBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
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
        self.inner
            .commit_with_meta(caller, preconditions, ops, meta)
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        self.inner
            .commit_as_caller(caller, preconditions, ops, delegated_tags)
    }

    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        self.inner
            .lookup_commit_dedupe(caller, client_op_id, request_hash)
    }

    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        self.inner
            .reserve_op(caller, client_op_id, boot_id, request_hash)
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
        self.inner
            .complete_op(caller, client_op_id, boot_id, completion)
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
        match &req {
            StoreRead::Node { id } => {
                if id == POLICY_RBAC {
                    self.rbac_reads.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(node) = self.node_overrides.lock().unwrap().get(id).cloned() {
                    return Ok(StoreReadResult::Node(Some(node)));
                }
            }
            StoreRead::Nodes { tags, .. } => {
                if tags.iter().any(|t| t.starts_with("agent_session:")) {
                    self.tape_reads.fetch_add(1, Ordering::Relaxed);
                }
            }
            StoreRead::EventsQuery { query } => {
                let omit = query
                    .any_of
                    .first()
                    .and_then(|f| f.targets.first())
                    .is_some_and(|t| {
                        self.omit_body_targets
                            .lock()
                            .unwrap()
                            .get(t)
                            .copied()
                            .unwrap_or(false)
                    });
                if omit {
                    let mut res = self.inner.read(req)?;
                    if let StoreReadResult::Events(ref mut evs) = res {
                        for ev in evs {
                            if ev.kind == StoreEventKind::NodePut.as_str() {
                                if let Some(obj) = ev.payload.as_object_mut() {
                                    obj.remove("body");
                                    obj.insert("body_omitted".into(), json!(true));
                                }
                            }
                        }
                    }
                    return Ok(res);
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
        self.inner.try_read_table_spec(spec, req)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
}

struct AuthHarness {
    overlay: Arc<OverlayBackend>,
    store: Store,
    coord: Arc<AgentCoordinator>,
    rt: Arc<MockRuntime>,
    reg: Arc<dyn CommandHandlerRegistry>,
    exec: CommandExecutor,
}

impl AuthHarness {
    fn new() -> Self {
        let overlay = Arc::new(OverlayBackend::new());
        let store = Store::from_backend(Arc::clone(&overlay) as Arc<dyn StoreBackend>);
        setup_strict_store(&store);
        let coord = Arc::new(
            AgentCoordinator::new(Arc::new(store.clone()), Caller::agent("coord-a").unwrap())
                .expect("create coordinator"),
        );
        let rt = MockRuntime::new("mock-rt", true);
        coord
            .register_runtime(rt.clone())
            .expect("register runtime");
        let mut reg = DefaultCommandHandlerRegistry::new();
        register_session_command_handlers(&mut reg, Arc::clone(&coord), None)
            .expect("register session handlers");
        let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
        let backend = Arc::new(StoreCommandLeaseBackend::new(store.clone(), EXEC_AGENT));
        let mut cfg = CommandExecutorConfig::new(
            "primary",
            "coord-a",
            EXEC_AGENT,
            Some("lead".into()),
            "boot_1",
        );
        cfg.max_result_bytes = 64 * 1024;
        let exec = CommandExecutor::new(cfg, backend, Arc::clone(&reg));
        Self {
            overlay,
            store,
            coord,
            rt,
            reg,
            exec,
        }
    }

    fn direct_ctx(&self, cmd_id: &str, op: &str, door: DoorClass, now_ms: i64) -> CommandContext {
        CommandContext {
            store_id: "primary".into(),
            store: Arc::clone(&self.overlay) as Arc<dyn StoreBackend>,
            agent_id: None,
            agent_name: "coord-a".into(),
            agent_principal: EXEC_AGENT.into(),
            role: Some("lead".into()),
            boot_id: "boot_1".into(),
            command_id: cmd_id.into(),
            op: op.into(),
            door,
            fencing_token: 1,
            client_op_id: None,
            cancellation: CancellationToken::new(),
            now_ms,
        }
    }

    fn seed_member(&self, principal: &str, role: &str, status: &str) {
        let backend = self.store.backend();
        backend
            .ensure_table_spec(&canonical_store_members_table_spec())
            .expect("ensure store_members");
        let now_ms = backend.now_ms();
        let values = BTreeMap::from([
            ("principal".to_string(), SqlVal::Text(principal.to_string())),
            ("external_iss".to_string(), SqlVal::Null),
            ("external_sub".to_string(), SqlVal::Null),
            ("role".to_string(), SqlVal::Text(role.to_string())),
            ("status".to_string(), SqlVal::Text(status.to_string())),
            (
                "invited_by".to_string(),
                SqlVal::Text(STORE_PRINCIPAL.to_string()),
            ),
            ("joined_at_ms".to_string(), SqlVal::Int(now_ms)),
            ("updated_at_ms".to_string(), SqlVal::Int(now_ms)),
        ]);
        backend
            .commit_with_meta(
                STORE_PRINCIPAL,
                &[],
                &[CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.to_string(),
                    pk: SqlVal::Text(principal.to_string()),
                    values,
                    actor: STORE_PRINCIPAL.to_string(),
                    silent: true,
                }],
                &CommitMeta::default(),
            )
            .expect("seed store_members row");
    }

    fn seed_actor_node(&self, id: &str, tags: &[&str]) {
        self.store
            .backend()
            .commit_with_meta(
                STORE_PRINCIPAL,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                }],
                &CommitMeta::default(),
            )
            .expect("seed actor node");
    }

    fn put_approval(&self, id: &str, author: &str, tags: &[&str], body: Value) {
        self.store
            .backend()
            .commit_with_meta(
                author,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: author.into(),
                    body,
                }],
                &CommitMeta::default(),
            )
            .expect("put approval node");
    }

    fn claim_cmd(&self, cmd_id: &str) {
        self.store
            .backend()
            .commit_with_meta(
                EXEC_AGENT,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: cmd_id.into(),
                        tags: vec!["status:queued".into()],
                        actor: EXEC_AGENT.into(),
                    },
                    CommitOp::AddTags {
                        id: cmd_id.into(),
                        tags: vec!["status:claimed".into()],
                        actor: EXEC_AGENT.into(),
                    },
                    CommitOp::PatchNode {
                        id: cmd_id.into(),
                        patch: json!({
                            "claimed_by": EXEC_AGENT,
                            "fencing_token": 1,
                        }),
                        actor: EXEC_AGENT.into(),
                    },
                ],
                &CommitMeta::default(),
            )
            .expect("claim command");
    }

    fn emit_benign_events(&self, cmd_id: &str, count: usize) {
        let ops: Vec<CommitOp> = (0..count)
            .map(|i| CommitOp::EmitEvent {
                kind: "test.note".into(),
                actor: ALICE.into(),
                target: cmd_id.into(),
                payload: json!({ "n": i }),
            })
            .collect();
        self.store
            .backend()
            .commit_with_meta(ALICE, &[], &ops, &CommitMeta::default())
            .expect("emit benign events");
    }
}

fn raw_actor_node(id: &str, tags: &[&str], deleted: bool) -> Node {
    Node {
        id: id.to_string(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: STORE_PRINCIPAL.to_string(),
        body: json!({}),
        version: 1,
        updated_at: 1,
        deleted,
    }
}

fn commit_session_cmd(
    store: &Store,
    caller: &str,
    cmd_id: &str,
    op: &str,
    door: DoorClass,
    params: Value,
    approval: Option<OneWayApproval>,
) {
    let mut spec = AgentCommandSpec::new(cmd_id, Handle::Agent("coord-a".into()), op, door);
    spec.params = params;
    spec.approval = approval;
    commit_cmd(store, caller, spec);
}

#[tokio::test]
async fn session_commands_enforce_uniform_store_roster_and_gate_status() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cwd = dir.path().to_string_lossy().to_string();
    let h = AuthHarness::new();
    h.store.seed_owner(ALICE).unwrap();

    // Open a session, record a secret tape entry, and leave an active held turn to detect
    // any unauthorized pause/cancel/restart/send/start mutation or tape read.
    let (out, node) = run_cmd(
        &h.store,
        &h.exec,
        ALICE,
        "cmd:ec1-open",
        "session.start",
        DoorClass::TwoWay,
        json!({ "agent_id": "mock-rt", "cwd": cwd }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let sid = node.result.unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let canary = "TAPE_CANARY_9f3c";
    let (out, _) = run_cmd(
        &h.store,
        &h.exec,
        ALICE,
        "cmd:ec1-seed-tape",
        "session.send_message",
        DoorClass::TwoWay,
        json!({ "session_id": sid, "prompt": canary, "wait": true }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    h.rt.set_hold_turns(true);
    let (out, _) = run_cmd(
        &h.store,
        &h.exec,
        ALICE,
        "cmd:ec1-hold",
        "session.send_message",
        DoorClass::TwoWay,
        json!({ "session_id": sid, "prompt": "held", "turn_id": "t-held", "wait": false }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    // Non-revoked self (EXEC_AGENT) and active rostered Owner (ALICE) may read session.status.
    for (idx, caller) in [ALICE, EXEC_AGENT].into_iter().enumerate() {
        let (out, node) = run_cmd(
            &h.store,
            &h.exec,
            caller,
            &format!("cmd:ec1-ok-status-{idx}"),
            "session.status",
            DoorClass::Read,
            json!({ "session_id": sid, "include_tape_tail": 5 }),
        )
        .await;
        assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{caller}: {out:?}");
        assert!(node.result.unwrap()["tape_tail"].to_string().contains(canary));
    }

    h.seed_member("human:guest", "guest", "active");
    h.seed_member("human:member", "member", "active");
    h.seed_member("human:admin", "admin", "active");
    h.seed_member("human:susp-owner", "owner", "suspended");
    h.seed_member("human:rev-owner", "owner", "revoked");
    h.seed_member("human:del-owner", "owner", "active");
    h.seed_member("human:ci-owner", "owner", "active");
    h.seed_member("human:MixedOwner", "owner", "active");
    h.seed_member("human:OWNER", "owner", "active");
    h.overlay
        .set_node_override(raw_actor_node("human:del-owner", &["actor"], true));
    h.overlay
        .set_node_override(raw_actor_node("human:ci-owner", &["  Status:ReVoKeD "], false));
    h.seed_actor_node("human:mixedowner", &["status:disabled"]);
    h.overlay
        .set_node_override(raw_actor_node(EXEC_AGENT, &["disabled"], false));

    let denied_callers: &[(&str, &str, Option<&str>)] = &[
        ("guest", "human:guest", Some("not an active Store Owner")),
        ("member", "human:member", Some("not an active Store Owner")),
        ("admin", "human:admin", Some("not an active Store Owner")),
        ("susp", "human:susp-owner", Some("not an active Store Owner")),
        ("rev", "human:rev-owner", Some("not an active Store Owner")),
        ("del", "human:del-owner", Some("disabled/revoked")),
        ("ci", "human:ci-owner", Some("disabled/revoked")),
        ("alias", "human:MixedOwner", Some("disabled/revoked")),
        ("unrostered", "human:stranger", Some("not an active Store Owner")),
        ("def-unrostered", "human:owner", Some("not an active Store Owner")),
        ("def-upper", "human:OWNER", Some("not an active Store Owner")),
        ("rev-self", EXEC_AGENT, Some("disabled/revoked")),
        ("peer-agent", "agent:other", None),
    ];
    let ops = [
        (
            "start",
            "session.start",
            DoorClass::TwoWay,
            json!({ "agent_id": "mock-rt", "cwd": cwd }),
        ),
        (
            "restart",
            "session.restart",
            DoorClass::TwoWay,
            json!({ "session_id": sid, "fresh": true }),
        ),
        (
            "pause",
            "session.pause",
            DoorClass::TwoWay,
            json!({ "session_id": sid }),
        ),
        (
            "resume",
            "session.resume",
            DoorClass::TwoWay,
            json!({ "session_id": sid }),
        ),
        (
            "send",
            "session.send_message",
            DoorClass::TwoWay,
            json!({ "session_id": sid, "prompt": "inject" }),
        ),
        (
            "cancel",
            "session.turn_cancel",
            DoorClass::TwoWay,
            json!({ "session_id": sid }),
        ),
        (
            "status",
            "session.status",
            DoorClass::Read,
            json!({ "session_id": sid, "include_tape_tail": 10 }),
        ),
    ];

    let sessions_before = h.coord.list_sessions().unwrap().len();
    let turns_before = h.rt.turns.lock().unwrap().len();
    let cancels_before = h.rt.cancels.lock().unwrap().len();
    let closes_before = h.rt.closes.lock().unwrap().len();
    let tape_reads_before = h.overlay.tape_reads.load(Ordering::Relaxed);
    let rbac_reads_before = h.overlay.rbac_reads.load(Ordering::Relaxed);

    for &(tag, caller, expected_substr) in denied_callers {
        for (op_tag, op, door, params) in &ops {
            let cmd_id = format!("cmd:ec1-deny-{tag}-{op_tag}");
            let (out, node) =
                run_cmd(&h.store, &h.exec, caller, &cmd_id, op, *door, params.clone()).await;
            assert!(
                matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
                "{cmd_id} ({caller} -> {op}): expected E_APPROVAL_REQUIRED, got {out:?} (err={:?})",
                node.error
            );
            assert!(node.result.is_none(), "{cmd_id}: must not expose result");
            let err_msg = node.error.as_ref().expect("error payload").message.as_str();
            assert!(!err_msg.contains(canary), "{cmd_id}: leaked tape canary");
            if let Some(substr) = expected_substr {
                assert!(
                    err_msg.contains(substr),
                    "{cmd_id}: expected error containing '{substr}', got '{err_msg}'"
                );
            }
        }
    }

    assert_eq!(h.coord.list_sessions().unwrap().len(), sessions_before);
    assert_eq!(h.rt.turns.lock().unwrap().len(), turns_before);
    assert_eq!(h.rt.cancels.lock().unwrap().len(), cancels_before);
    assert_eq!(h.rt.closes.lock().unwrap().len(), closes_before);
    assert_eq!(
        h.coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::Running
    );
    assert_eq!(
        h.overlay.tape_reads.load(Ordering::Relaxed),
        tape_reads_before,
        "denied session.status must not query session tape"
    );
    assert_eq!(
        h.overlay.rbac_reads.load(Ordering::Relaxed),
        rbac_reads_before,
        "populated store_members must not read policy:rbac"
    );

    // Clearing self revocation restores EXEC_AGENT access; unauthorized session.status with
    // invalid params still fails closed on auth before parameter inspection.
    h.overlay.remove_node_override(EXEC_AGENT);
    let (out, _) = run_cmd(
        &h.store,
        &h.exec,
        "human:guest",
        "cmd:ec1-guest-bad-status",
        "session.status",
        DoorClass::Read,
        json!({ "session_id": "../escape" }),
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );
    let (out, _) = run_cmd(
        &h.store,
        &h.exec,
        EXEC_AGENT,
        "cmd:ec1-self-cancel",
        "session.turn_cancel",
        DoorClass::TwoWay,
        json!({ "session_id": sid }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    // Solo (S = 1) Store with explicitly rostered exact `human:owner` succeeds; `human:OWNER`
    // stays rejected.
    let solo = AuthHarness::new();
    solo.store.seed_owner("human:owner").unwrap();
    let (out, _) = run_cmd(
        &solo.store,
        &solo.exec,
        "human:owner",
        "cmd:ec1-solo-ok",
        "session.status",
        DoorClass::Read,
        json!({}),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let (out, _) = run_cmd(
        &solo.store,
        &solo.exec,
        "human:OWNER",
        "cmd:ec1-solo-upper",
        "session.status",
        DoorClass::Read,
        json!({}),
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // Empty roster (S = 0): `human:alice` and `human:owner` (even with `role:owner` tag) fail
    // closed; enabled `policy:rbac` `roster` is honored when `store_members` is absent/empty.
    let empty = AuthHarness::new();
    empty.seed_actor_node("human:owner", &["role:owner"]);
    for (tag, caller) in [("alice", ALICE), ("owner", "human:owner")] {
        for (op_tag, op, door, params) in [
            ("status", "session.status", DoorClass::Read, json!({})),
            (
                "start",
                "session.start",
                DoorClass::TwoWay,
                json!({ "agent_id": "mock-rt", "cwd": cwd }),
            ),
        ] {
            let (out, node) = run_cmd(
                &empty.store,
                &empty.exec,
                caller,
                &format!("cmd:ec1-empty-{tag}-{op_tag}"),
                op,
                door,
                params,
            )
            .await;
            assert!(
                matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
                "empty {caller} {op}: expected E_APPROVAL_REQUIRED, got {out:?} ({:?})",
                node.error
            );
        }
    }
    empty
        .store
        .backend()
        .commit_with_meta(
            STORE_PRINCIPAL,
            &[],
            &[CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({
                    "enabled": true,
                    "roster": {
                        "owners": [ALICE],
                        "members": {
                            "human:admin": "admin",
                            "human:member": "member"
                        }
                    }
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let (out, _) = run_cmd(
        &empty.store,
        &empty.exec,
        ALICE,
        "cmd:ec1-rbac-owner",
        "session.start",
        DoorClass::TwoWay,
        json!({ "agent_id": "mock-rt", "cwd": cwd }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    for (tag, caller) in [("admin", "human:admin"), ("member", "human:member")] {
        let (out, _) = run_cmd(
            &empty.store,
            &empty.exec,
            caller,
            &format!("cmd:ec1-rbac-{tag}"),
            "session.status",
            DoorClass::Read,
            json!({}),
        )
        .await;
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
            "rbac {caller}: {out:?}"
        );
    }
}

#[tokio::test]
async fn session_commands_direct_one_way_rejects_bypass_and_enforces_owner_floor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cwd = dir.path().to_string_lossy().to_string();
    let h = AuthHarness::new();
    h.store.seed_owner(ALICE).unwrap();
    h.seed_member("human:admin", "admin", "active");
    h.seed_member("human:member", "member", "active");
    h.seed_member("human:rev-approver", "owner", "active");
    h.seed_actor_node("human:rev-approver", &["status:revoked"]);

    let (out, node) = run_cmd(
        &h.store,
        &h.exec,
        ALICE,
        "cmd:ec2-open",
        "session.start",
        DoorClass::TwoWay,
        json!({ "agent_id": "mock-rt", "cwd": cwd }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let sid = node.result.unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    let now_ms = 1_800_000_000_000i64;
    let stop_params = json!({ "session_id": sid, "reason": "halt" });
    let mcp_params = json!({
        "agent_id": "mock-rt",
        "cwd": cwd,
        "mcp_mounts": [{
            "name": "tool",
            "transport": {
                "kind": "stdio",
                "command": "/bin/sh",
                "args": ["-c", "echo hi"],
            }
        }]
    });

    for (kind, op, cmd_owner, params) in [
        ("stop", "session.stop", EXEC_AGENT, stop_params.clone()),
        ("mcp", "session.start", ALICE, mcp_params.clone()),
    ] {
        let handler = h.reg.resolve(op).expect("handler registered");
        let sha = sha256_hex_json(&params);

        let bad_approvals: Vec<(&str, &str, Vec<&str>, Value)> = vec![
            (
                "unapproved",
                ALICE,
                vec!["approval", "status:pending"],
                json!({ "command_id": format!("cmd:ec2-{kind}-unapproved"), "op": op, "params_sha256": sha }),
            ),
            (
                "rejected",
                ALICE,
                vec!["approval", "status:rejected"],
                json!({ "command_id": format!("cmd:ec2-{kind}-rejected"), "op": op, "params_sha256": sha }),
            ),
            (
                "expired",
                ALICE,
                vec!["approval", "status:approved"],
                json!({ "command_id": format!("cmd:ec2-{kind}-expired"), "op": op, "params_sha256": sha, "expires_at_ms": now_ms - 1 }),
            ),
            (
                "no-cmd-id",
                ALICE,
                vec!["approval", "status:approved"],
                json!({ "op": op, "params_sha256": sha }),
            ),
            (
                "no-op",
                ALICE,
                vec!["approval", "status:approved"],
                json!({ "command_id": format!("cmd:ec2-{kind}-no-op"), "params_sha256": sha }),
            ),
            (
                "no-sha",
                ALICE,
                vec!["approval", "status:approved"],
                json!({ "command_id": format!("cmd:ec2-{kind}-no-sha"), "op": op }),
            ),
            (
                "admin-approver",
                "human:admin",
                vec!["approval", "status:approved"],
                json!({ "command_id": format!("cmd:ec2-{kind}-admin-approver"), "op": op, "params_sha256": sha }),
            ),
            (
                "revoked-approver",
                "human:rev-approver",
                vec!["approval", "status:approved"],
                json!({ "command_id": format!("cmd:ec2-{kind}-revoked-approver"), "op": op, "params_sha256": sha }),
            ),
            (
                "top-min-admin",
                ALICE,
                vec!["approval", "status:approved"],
                json!({ "command_id": format!("cmd:ec2-{kind}-top-min-admin"), "op": op, "params_sha256": sha, "min_approver_role": "admin" }),
            ),
            (
                "top-min-member",
                ALICE,
                vec!["approval", "status:approved"],
                json!({ "command_id": format!("cmd:ec2-{kind}-top-min-member"), "op": op, "params_sha256": sha, "min_approver_role": "member" }),
            ),
            (
                "pol-min-admin",
                ALICE,
                vec!["approval", "status:approved"],
                json!({ "command_id": format!("cmd:ec2-{kind}-pol-min-admin"), "op": op, "params_sha256": sha, "approval_policy": { "min_approver_role": "admin" } }),
            ),
            (
                "pol-min-member",
                ALICE,
                vec!["approval", "status:approved"],
                json!({ "command_id": format!("cmd:ec2-{kind}-pol-min-member"), "op": op, "params_sha256": sha, "approval_policy": { "min_approver_role": "member" } }),
            ),
        ];

        for (case, approver, tags, body) in bad_approvals {
            let cmd_id = format!("cmd:ec2-{kind}-{case}");
            let appr_id = format!("approval:ec2-{kind}-{case}");
            h.put_approval(&appr_id, approver, &tags, body);
            commit_session_cmd(
                &h.store,
                cmd_owner,
                &cmd_id,
                op,
                DoorClass::OneWay,
                params.clone(),
                Some(OneWayApproval {
                    approval_ref: appr_id,
                    approved_by: approver.into(),
                    approved_at_ms: None,
                }),
            );
            let ctx = h.direct_ctx(&cmd_id, op, DoorClass::OneWay, now_ms);
            let err = handler
                .execute(&ctx, params.clone())
                .await
                .expect_err(&format!("{cmd_id} must fail closed"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "{cmd_id}: {err:?}");
            if case.contains("-min-") {
                assert!(
                    err.message.contains("min_approver_role"),
                    "{cmd_id}: expected min_approver_role error, got '{}'",
                    err.message
                );
            }
        }

        // cmd.door != OneWay rejected even when ctx.door is OneWay (and when both are TwoWay).
        for (door_tag, ctx_door) in [("ctx-one", DoorClass::OneWay), ("ctx-two", DoorClass::TwoWay)]
        {
            let cmd_id = format!("cmd:ec2-{kind}-door-{door_tag}");
            let appr_id = format!("approval:ec2-{kind}-door-{door_tag}");
            h.put_approval(
                &appr_id,
                ALICE,
                &["approval", "status:approved"],
                json!({ "command_id": cmd_id, "op": op, "params_sha256": sha }),
            );
            commit_session_cmd(
                &h.store,
                cmd_owner,
                &cmd_id,
                op,
                DoorClass::TwoWay,
                params.clone(),
                Some(OneWayApproval {
                    approval_ref: appr_id,
                    approved_by: ALICE.into(),
                    approved_at_ms: None,
                }),
            );
            let ctx = h.direct_ctx(&cmd_id, op, ctx_door, now_ms);
            let err = handler
                .execute(&ctx, params.clone())
                .await
                .expect_err(&format!("{cmd_id} must fail closed"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "{cmd_id}: {err:?}");
        }

        // Revoked cmd.owner fails closed even with a valid Owner approval node.
        let rev_cmd_id = format!("cmd:ec2-{kind}-rev-owner");
        let rev_appr_id = format!("approval:ec2-{kind}-rev-owner");
        h.put_approval(
            &rev_appr_id,
            ALICE,
            &["approval", "status:approved"],
            json!({ "command_id": rev_cmd_id, "op": op, "params_sha256": sha }),
        );
        commit_session_cmd(
            &h.store,
            EXEC_AGENT,
            &rev_cmd_id,
            op,
            DoorClass::OneWay,
            params.clone(),
            Some(OneWayApproval {
                approval_ref: rev_appr_id,
                approved_by: ALICE.into(),
                approved_at_ms: None,
            }),
        );
        h.overlay
            .set_node_override(raw_actor_node(EXEC_AGENT, &["status:revoked"], false));
        let err = handler
            .execute(
                &h.direct_ctx(&rev_cmd_id, op, DoorClass::OneWay, now_ms),
                params.clone(),
            )
            .await
            .expect_err(&format!("{rev_cmd_id} must fail closed"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{rev_cmd_id}: {err:?}");
        assert!(err.message.contains("disabled/revoked"), "{err:?}");
        h.overlay.remove_node_override(EXEC_AGENT);

        // Tampered command provenance (third-party agent tag before claim) fails closed.
        let tamp_cmd_id = format!("cmd:ec2-{kind}-tamper");
        let tamp_appr_id = format!("approval:ec2-{kind}-tamper");
        h.put_approval(
            &tamp_appr_id,
            ALICE,
            &["approval", "status:approved"],
            json!({ "command_id": tamp_cmd_id, "op": op, "params_sha256": sha }),
        );
        commit_session_cmd(
            &h.store,
            cmd_owner,
            &tamp_cmd_id,
            op,
            DoorClass::OneWay,
            params.clone(),
            Some(OneWayApproval {
                approval_ref: tamp_appr_id,
                approved_by: ALICE.into(),
                approved_at_ms: None,
            }),
        );
        h.store
            .backend()
            .commit_with_meta(
                "agent:other",
                &[],
                &[CommitOp::AddTags {
                    id: tamp_cmd_id.clone(),
                    tags: vec!["tampered".into()],
                    actor: "agent:other".into(),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        let err = handler
            .execute(
                &h.direct_ctx(&tamp_cmd_id, op, DoorClass::OneWay, now_ms),
                params.clone(),
            )
            .await
            .expect_err(&format!("{tamp_cmd_id} must fail closed"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{tamp_cmd_id}: {err:?}");
    }

    // A non-Owner human cannot rewrite an EXEC_AGENT-owned OneWay normally-TwoWay command's
    // params and pass it through using a `min_approver_role: "member"` approval node.
    let rewritten_params = json!({ "session_id": sid, "prompt": "rewritten-by-member" });
    commit_session_cmd(
        &h.store,
        EXEC_AGENT,
        "cmd:ec2-agent-oneway-rewrite",
        "session.send_message",
        DoorClass::OneWay,
        json!({ "session_id": sid, "prompt": "original" }),
        None,
    );
    h.put_approval(
        "approval:ec2-member-rewrite",
        "human:member",
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:ec2-agent-oneway-rewrite",
            "op": "session.send_message",
            "params_sha256": sha256_hex_json(&rewritten_params),
            "min_approver_role": "member",
        }),
    );
    h.store
        .backend()
        .commit_with_meta(
            "human:member",
            &[],
            &[CommitOp::PatchNode {
                id: "cmd:ec2-agent-oneway-rewrite".into(),
                patch: json!({
                    "params": rewritten_params,
                    "approval": {
                        "approval_ref": "approval:ec2-member-rewrite",
                        "approved_by": "human:member",
                    },
                }),
                actor: "human:member".into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let out = h
        .exec
        .process_command("cmd:ec2-agent-oneway-rewrite", &CancellationToken::new())
        .await
        .expect("process");
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "expected E_APPROVAL_REQUIRED on member-rewritten OneWay command, got {out:?}"
    );
    assert!(
        read_cmd(&h.store, "cmd:ec2-agent-oneway-rewrite")
            .error
            .unwrap()
            .message
            .contains("min_approver_role"),
        "expected min_approver_role rejection on member-rewritten OneWay command"
    );
    assert!(h.rt.turns.lock().unwrap().is_empty());
    assert_eq!(h.coord.list_sessions().unwrap().len(), 1);
    assert_eq!(
        h.coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::Ready
    );

    // Valid Owner-approved direct session.start with mcp_mounts and EXEC_AGENT session.stop
    // succeed.
    h.put_approval(
        "approval:ec2-mcp-ok",
        ALICE,
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:ec2-mcp-ok",
            "op": "session.start",
            "params_sha256": sha256_hex_json(&mcp_params),
        }),
    );
    commit_session_cmd(
        &h.store,
        ALICE,
        "cmd:ec2-mcp-ok",
        "session.start",
        DoorClass::OneWay,
        mcp_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:ec2-mcp-ok".into(),
            approved_by: ALICE.into(),
            approved_at_ms: None,
        }),
    );
    let start_res = h
        .reg
        .resolve("session.start")
        .unwrap()
        .execute(
            &h.direct_ctx("cmd:ec2-mcp-ok", "session.start", DoorClass::OneWay, now_ms),
            mcp_params,
        )
        .await
        .expect("valid Owner mcp_mounts session.start");
    assert_eq!(start_res["ok"], true);

    h.put_approval(
        "approval:ec2-stop-ok",
        ALICE,
        &["approval", "status:approved"],
        json!({
            "command_id": "cmd:ec2-stop-ok",
            "op": "session.stop",
            "params_sha256": sha256_hex_json(&stop_params),
        }),
    );
    commit_session_cmd(
        &h.store,
        EXEC_AGENT,
        "cmd:ec2-stop-ok",
        "session.stop",
        DoorClass::OneWay,
        stop_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:ec2-stop-ok".into(),
            approved_by: ALICE.into(),
            approved_at_ms: None,
        }),
    );
    let stop_res = h
        .reg
        .resolve("session.stop")
        .unwrap()
        .execute(
            &h.direct_ctx("cmd:ec2-stop-ok", "session.stop", DoorClass::OneWay, now_ms),
            stop_params,
        )
        .await
        .expect("valid Owner-approved EXEC_AGENT session.stop");
    assert_eq!(stop_res["session"]["status"], "closed");
}

#[tokio::test]
async fn session_commands_verify_paginated_and_post_claim_provenance() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cwd = dir.path().to_string_lossy().to_string();
    let h = AuthHarness::new();
    h.store.seed_owner(ALICE).unwrap();
    h.store.seed_owner("human:bob").unwrap();

    let (out, node) = run_cmd(
        &h.store,
        &h.exec,
        ALICE,
        "cmd:ec3-open",
        "session.start",
        DoorClass::TwoWay,
        json!({ "agent_id": "mock-rt", "cwd": cwd }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let sid = node.result.unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let send_handler = h.reg.resolve("session.send_message").unwrap();
    let status_handler = h.reg.resolve("session.status").unwrap();
    let now_ms = h.store.backend().now_ms();
    let clean_params = json!({ "session_id": sid, "prompt": "clean", "wait": true });

    // 1. Second human mutating a human-owned command BEFORE claim fails closed.
    commit_session_cmd(
        &h.store,
        ALICE,
        "cmd:ec3-human-pre",
        "session.send_message",
        DoorClass::TwoWay,
        clean_params.clone(),
        None,
    );
    h.store
        .backend()
        .commit_with_meta(
            "human:bob",
            &[],
            &[CommitOp::AddTags {
                id: "cmd:ec3-human-pre".into(),
                tags: vec!["bob-note".into()],
                actor: "human:bob".into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let out = h
        .exec
        .process_command("cmd:ec3-human-pre", &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 2. Second human mutating a human-owned command AFTER claim fails closed.
    commit_session_cmd(
        &h.store,
        ALICE,
        "cmd:ec3-human-post",
        "session.send_message",
        DoorClass::TwoWay,
        clean_params.clone(),
        None,
    );
    h.claim_cmd("cmd:ec3-human-post");
    h.store
        .backend()
        .commit_with_meta(
            "human:bob",
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "cmd:ec3-human-post".into(),
                    tags: vec!["status:claimed".into()],
                    actor: "human:bob".into(),
                },
                CommitOp::AddTags {
                    id: "cmd:ec3-human-post".into(),
                    tags: vec!["status:running".into()],
                    actor: "human:bob".into(),
                },
            ],
            &CommitMeta::default(),
        )
        .unwrap();
    let err = send_handler
        .execute(
            &h.direct_ctx(
                "cmd:ec3-human-post",
                "session.send_message",
                DoorClass::TwoWay,
                now_ms,
            ),
            clean_params.clone(),
        )
        .await
        .expect_err("post-claim second-human mutation must fail closed");
    assert_eq!(err.code, E_APPROVAL_REQUIRED, "{err:?}");
    assert!(
        err.message.contains("non-executor actor"),
        "expected non-executor post-claim error, got '{err:?}'"
    );

    // 3. Tampering event past index 500 fails closed.
    commit_session_cmd(
        &h.store,
        ALICE,
        "cmd:ec3-tamper-500",
        "session.send_message",
        DoorClass::TwoWay,
        clean_params.clone(),
        None,
    );
    h.emit_benign_events("cmd:ec3-tamper-500", 510);
    h.store
        .backend()
        .commit_with_meta(
            "agent:other",
            &[],
            &[CommitOp::AddTags {
                id: "cmd:ec3-tamper-500".into(),
                tags: vec!["late-tamper".into()],
                actor: "agent:other".into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let out = h
        .exec
        .process_command("cmd:ec3-tamper-500", &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 4. Post-claim executor alteration of params, client_op_id, or non-status tag delta fails.
    let altered_params = json!({ "session_id": sid, "prompt": "altered", "wait": true });
    for (cmd_id, op_mut, exec_params) in [
        (
            "cmd:ec3-post-params",
            CommitOp::PatchNode {
                id: "cmd:ec3-post-params".into(),
                patch: json!({ "params": altered_params }),
                actor: EXEC_AGENT.into(),
            },
            altered_params.clone(),
        ),
        (
            "cmd:ec3-post-opid",
            CommitOp::PatchNode {
                id: "cmd:ec3-post-opid".into(),
                patch: json!({ "client_op_id": "op-swapped" }),
                actor: EXEC_AGENT.into(),
            },
            clean_params.clone(),
        ),
        (
            "cmd:ec3-post-tag",
            CommitOp::AddTags {
                id: "cmd:ec3-post-tag".into(),
                tags: vec!["extra:tag".into()],
                actor: EXEC_AGENT.into(),
            },
            clean_params.clone(),
        ),
    ] {
        commit_session_cmd(
            &h.store,
            ALICE,
            cmd_id,
            "session.send_message",
            DoorClass::TwoWay,
            clean_params.clone(),
            None,
        );
        h.claim_cmd(cmd_id);
        h.store
            .backend()
            .commit_with_meta(EXEC_AGENT, &[], &[op_mut], &CommitMeta::default())
            .unwrap();
        let err = send_handler
            .execute(
                &h.direct_ctx(cmd_id, "session.send_message", DoorClass::TwoWay, now_ms),
                exec_params,
            )
            .await
            .expect_err(&format!("{cmd_id} must fail closed"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{cmd_id}: {err:?}");
    }

    // 5. body_omitted: true (both synthetic overlay and oversized command body) fails closed.
    let status_params = json!({ "session_id": sid });
    commit_session_cmd(
        &h.store,
        ALICE,
        "cmd:ec3-omit-overlay",
        "session.status",
        DoorClass::Read,
        status_params.clone(),
        None,
    );
    h.overlay.set_omit_body("cmd:ec3-omit-overlay", true);
    let err = status_handler
        .execute(
            &h.direct_ctx("cmd:ec3-omit-overlay", "session.status", DoorClass::Read, now_ms),
            status_params,
        )
        .await
        .expect_err("body_omitted overlay must fail closed");
    assert_eq!(err.code, E_APPROVAL_REQUIRED, "{err:?}");
    assert!(err.message.contains("body_omitted"), "{err:?}");

    let big_params = json!({
        "session_id": sid,
        "prompt": "x".repeat(MAX_NODE_PUT_INLINE_BODY_BYTES + 128),
    });
    let (out, node) = run_cmd(
        &h.store,
        &h.exec,
        ALICE,
        "cmd:ec3-omit-big",
        "session.send_message",
        DoorClass::TwoWay,
        big_params,
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );
    assert!(
        node.error.unwrap().message.contains("body_omitted"),
        "expected body_omitted failure"
    );
    assert!(h.rt.turns.lock().unwrap().is_empty());

    // 6. > 500 benign events with intact provenance succeed.
    commit_session_cmd(
        &h.store,
        ALICE,
        "cmd:ec3-benign-500",
        "session.send_message",
        DoorClass::TwoWay,
        clean_params,
        None,
    );
    h.emit_benign_events("cmd:ec3-benign-500", 510);
    let out = h
        .exec
        .process_command("cmd:ec3-benign-500", &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(h.rt.turns.lock().unwrap().len(), 1);
}
