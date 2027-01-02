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
    sha256_hex_json, Caller, CommitMeta, CommitOp, Handle, Precondition,
};
use impromptu_store::{
    in_memory_store, CommandExecutor, CommandExecutorConfig, CommandProcessOutcome,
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
    store.seed_owner(ALICE).unwrap();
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
    store.seed_owner(ALICE).unwrap();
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
